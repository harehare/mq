//! Tarn's bytecode dispatch loop: `run_frame_slice` and its opcode handlers, `run_frames`'s
//! explicit-frame-stack trampoline driving it, and the public `run_*` entry points.
//!
//! `errors` (the `VmError` type), `frame` (deadline/call-depth tracking and the `Locals`/stack
//! pools), `calls` (binding arguments and invoking a callee), and `selectors` (applying a
//! `Selector` to a value) hold the parts that split out cleanly; this file is what remains.
mod calls;
pub(crate) mod coroutine;
mod errors;
mod frame;
mod selectors;

use self::calls::{
    CallSite, CallStep, DirectCall, FixedClosureCall, KnownFixedChunkCall, SelfClosure, apply_pending, call_builtin,
    call_builtin_args, call_fixed_closure_from_stack, call_known_fixed_chunk_from_stack, call_self_chunk_from_stack,
    call_static_chunk_from_stack, call_with_stack_args, capture_upvalues, frame_or_coroutine, generator_coroutine,
    negate_ident,
};
use self::selectors::{eval_compact_selector_expr, eval_selector_expr, eval_selector_expr_with_args, type_check};
#[cfg(debug_assertions)]
use super::bytecode::stack_effect;
use super::bytecode::{BinaryOp, Chunk, OpCode, PathOp, TryCatchInfo, UpvalueSource};
use super::compiler::CompiledProgram;
use super::index::{ArgCount, ChunkIdx, ConstIdx, Slot, UpvalueIdx};
use super::value::{
    Cell, Closure, Locals, LocalsMut, StackValue, add_number_to_cell, add_path_in_cell, add_to_cell_in_place,
    path_exists_in_cell, read_cell, resolve_weak_coroutines, set_index_in_cell, set_path_in_cell, write_cell,
};
use super::value::{ClosureValue, release_value};
use crate::DictKey;
#[cfg(feature = "debugger")]
use crate::ast::TokenId;
use crate::ast::constants::builtins;
use crate::number::Number;
use crate::runtime::builtin::{self, Args, resolve_index};
use crate::runtime::host::HostFunctions;
use crate::runtime::runtime_value::{self, ResumeBuiltin, RuntimeValue};
use crate::selector::Selector;
#[cfg(feature = "debugger")]
use crate::tarn::Options;
use crate::tarn::VmEnv;
#[cfg(feature = "vm-profile")]
use crate::vm_profile;
use crate::{Ident, Shared};
pub(crate) use errors::VmError;
use errors::{StackTraceFrame, TracedError};
use errors::{VmResult, error_dict, flow_break_value, flow_continue, is_uncatchable, locate};
pub(crate) use frame::ExecutionPools;
#[cfg(test)]
pub(crate) use frame::MAX_NESTED_RESUMES;
use frame::{Continuation, DeferredContinuation, ExecutionContext, ExecutionLimits, Frame, LoopFlow, TryBody};
use std::sync::LazyLock;
use std::time::Duration;

static LEN_IDENT: LazyLock<Ident> = LazyLock::new(|| Ident::new(builtins::LEN));
static GET_IDENT: LazyLock<Ident> = LazyLock::new(|| Ident::new(builtins::GET));
static ADD_IDENT: LazyLock<Ident> = LazyLock::new(|| Ident::new(builtins::ADD));
static SUB_IDENT: LazyLock<Ident> = LazyLock::new(|| Ident::new(builtins::SUB));
static MUL_IDENT: LazyLock<Ident> = LazyLock::new(|| Ident::new(builtins::MUL));
static DIV_IDENT: LazyLock<Ident> = LazyLock::new(|| Ident::new(builtins::DIV));
static MOD_IDENT: LazyLock<Ident> = LazyLock::new(|| Ident::new(builtins::MOD));

#[cfg(feature = "debugger")]
use super::debug_symbols::DebugSlot;
#[cfg(feature = "debugger")]
use crate::ast::node::Node;
#[cfg(feature = "debugger")]
use crate::runtime::debugger::{VmDebugBinding, VmDebugFrame};

/// A snapshot of a VM frame at a source evaluation boundary, with a shared queue for writes
/// requested while execution is paused.
#[cfg(feature = "debugger")]
#[derive(Debug, Clone)]
pub(crate) struct DebugEvent {
    pub(crate) token_id: TokenId,
    pub(crate) node: Shared<Node>,
    pub(crate) current_value: RuntimeValue,
    pub(crate) bindings: Vec<(Ident, RuntimeValue)>,
    pub(crate) vm_frame: VmDebugFrame,
    pub(crate) call_stack: Vec<Shared<Node>>,
    #[cfg(feature = "debug-trace")]
    pub(crate) operand_stack: Vec<RuntimeValue>,
}

/// Receives VM debug boundaries. Implementations can queue frame writes while the VM is paused.
#[cfg(feature = "debugger")]
pub(crate) trait DebugHook {
    fn on_boundary(&mut self, event: DebugEvent) -> VmResult<()>;

    fn on_explicit_breakpoint(&mut self, event: DebugEvent) -> VmResult<()>;
}

#[cfg(feature = "debugger")]
struct DebugRuntime<'a> {
    hook: Option<&'a mut dyn DebugHook>,
    call_stack: Vec<Shared<Node>>,
    current_node: Option<Shared<Node>>,
}

pub(crate) struct RunOptions<'a> {
    pub(crate) host_functions: &'a HostFunctions,
    pub(crate) timeout: Option<Duration>,
    pub(crate) max_call_stack_depth: u32,
    pub(crate) capture_stack_trace: bool,
    pub(crate) global_bindings: &'a [(Ident, RuntimeValue)],
}

/// A top-level local selected for capture after execution.
///
/// The compiler may retain multiple source declarations for the same name. The slot is resolved
/// when bytecode is compiled so repeated evaluations can read it directly.
pub(crate) type CaptureSlot = (Ident, Slot);

struct CapturingRun<'a> {
    input: RuntimeValue,
    bindings: &'a [RuntimeValue],
    slots: &'a [CaptureSlot],
}

/// Resolves names to their final top-level slots, preserving the compiler's last-declaration
/// lookup semantics.
pub(crate) fn capture_slots(chunk: &Chunk, names: &[Ident]) -> Vec<CaptureSlot> {
    names
        .iter()
        .filter_map(|name| {
            chunk
                .local_names
                .iter()
                .rposition(|local| local == name)
                .map(|slot| (*name, Slot::saturating_from_position(slot)))
        })
        .collect()
}

/// Runs a compiled program with Engine-defined globals.
pub(crate) fn run_with_globals(
    compiled: &CompiledProgram,
    input: RuntimeValue,
    host_functions: &HostFunctions,
    timeout: Option<Duration>,
    max_call_stack_depth: u32,
    global_bindings: &[(Ident, RuntimeValue)],
) -> VmResult<RuntimeValue> {
    run_with_globals_and_pools(
        compiled,
        input,
        host_functions,
        timeout,
        max_call_stack_depth,
        global_bindings,
        ExecutionPools::default(),
    )
    .0
}

/// Runs a compiled program and returns reusable execution pools.
pub(crate) fn run_with_globals_and_pools(
    compiled: &CompiledProgram,
    input: RuntimeValue,
    host_functions: &HostFunctions,
    timeout: Option<Duration>,
    max_call_stack_depth: u32,
    global_bindings: &[(Ident, RuntimeValue)],
    pools: ExecutionPools,
) -> (VmResult<RuntimeValue>, ExecutionPools) {
    let env = VmEnv::from_bindings(global_bindings, Shared::clone(&compiled.token_arena));
    run_with_env_and_pools(
        compiled,
        input,
        RunOptions {
            host_functions,
            timeout,
            max_call_stack_depth,
            capture_stack_trace: false,
            global_bindings: &[],
        },
        &env,
        pools,
    )
}

/// Runs a compiled program with a prebuilt external environment and reusable execution pools.
///
/// Callers that evaluate multiple inputs with the same globals should construct the environment
/// once and use this entry point to avoid rebuilding its lookup table per input.
pub(crate) fn run_with_env_and_pools(
    compiled: &CompiledProgram,
    input: RuntimeValue,
    options: RunOptions<'_>,
    env: &VmEnv,
    pools: ExecutionPools,
) -> (VmResult<RuntimeValue>, ExecutionPools) {
    let mut runner = InputRunner::new(compiled, options, env, pools);
    let result = runner.run(input);
    (result, runner.into_pools())
}

/// Runs one program over many inputs, setting up the execution state only once.
pub(crate) struct InputRunner<'a> {
    compiled: &'a CompiledProgram,
    env: &'a VmEnv,
    host_functions: &'a HostFunctions,
    capture_stack_trace: bool,
    limits: ExecutionLimits,
    stack: Vec<StackValue>,
    windows: Vec<StackValue>,
    frames: Vec<Frame>,
    /// The top-level locals, kept when no closure captures them.
    locals: Option<Locals>,
}

impl<'a> InputRunner<'a> {
    pub(crate) fn new(
        compiled: &'a CompiledProgram,
        options: RunOptions<'a>,
        env: &'a VmEnv,
        pools: ExecutionPools,
    ) -> Self {
        let mut limits = ExecutionLimits::new(options.timeout, options.max_call_stack_depth, pools);
        Self {
            compiled,
            env,
            host_functions: options.host_functions,
            capture_stack_trace: options.capture_stack_trace,
            stack: limits.take_stack(),
            windows: limits.take_windows(),
            frames: limits.take_frame_stack(),
            limits,
            locals: None,
        }
    }

    pub(crate) fn run(&mut self, input: RuntimeValue) -> VmResult<RuntimeValue> {
        #[cfg(feature = "debugger")]
        let mut debug = DebugRuntime {
            hook: None,
            call_stack: Vec::new(),
            current_node: None,
        };
        let chunks = &self.compiled.chunks;
        let top_level_chunk = &chunks[0];
        let reusable_locals = !top_level_chunk.captures_local_slots();
        self.limits.reset();
        let mut locals = match self.locals.take() {
            Some(locals) => locals,
            None => self
                .limits
                .take_locals(top_level_chunk.local_count, top_level_chunk.captured_local_slots()),
        };
        locals.set(Slot::SELF, StackValue::Value(input));
        let initial = Frame::new(ChunkIdx::ENTRY, None, locals, None, reusable_locals, Continuation::Push);
        let mut execution = ExecutionContext {
            env: self.env,
            token_arena: Shared::clone(&self.env.token_arena),
            limits: &mut self.limits,
            host_functions: self.host_functions,
            capture_stack_trace: self.capture_stack_trace,
        };
        let (result, mut locals) = drive(
            initial,
            chunks,
            &mut self.frames,
            &mut self.stack,
            &mut self.windows,
            &mut execution,
            #[cfg(feature = "debugger")]
            &mut debug,
        );
        if reusable_locals {
            locals.locals_mut().reset_from(0);
            self.locals = Some(locals);
        }
        // A failed run can leave operands behind.
        self.stack.clear();
        self.windows.clear();
        result.map(|value| into_runtime_value(value, chunks))
    }

    pub(crate) fn into_pools(mut self) -> ExecutionPools {
        if let Some(locals) = self.locals {
            self.limits.recycle_locals(locals);
        }
        self.limits.recycle_frame_stack(self.frames);
        self.limits.recycle_windows(self.windows);
        self.limits.recycle_stack(self.stack);
        self.limits.into_pools()
    }
}

/// Runs with predeclared bindings and captures selected locals.
pub(crate) fn run_with_globals_capturing_locals(
    compiled: &CompiledProgram,
    input: RuntimeValue,
    bindings: &[RuntimeValue],
    options: RunOptions<'_>,
    capture_names: &[Ident],
    pools: ExecutionPools,
) -> (VmResult<RuntimeValue>, Vec<(Ident, RuntimeValue)>, ExecutionPools) {
    let env = VmEnv::from_bindings(options.global_bindings, Shared::clone(&compiled.token_arena));
    run_with_env_capturing_locals(compiled, input, bindings, options, &env, capture_names, pools)
}

/// Runs with a prebuilt external environment and captures selected locals.
pub(crate) fn run_with_env_capturing_locals(
    compiled: &CompiledProgram,
    input: RuntimeValue,
    bindings: &[RuntimeValue],
    options: RunOptions<'_>,
    env: &VmEnv,
    capture_names: &[Ident],
    pools: ExecutionPools,
) -> (VmResult<RuntimeValue>, Vec<(Ident, RuntimeValue)>, ExecutionPools) {
    let capture_slots = capture_slots(&compiled.chunks[0], capture_names);
    run_with_env_capturing_slots(compiled, input, bindings, options, env, &capture_slots, pools)
}

/// Runs with precomputed top-level local slots and captures their final values.
///
/// [`capture_slots`] lets cached callers resolve names once at compilation time rather than
/// scanning the chunk's local names for every input value.
pub(crate) fn run_with_env_capturing_slots(
    compiled: &CompiledProgram,
    input: RuntimeValue,
    bindings: &[RuntimeValue],
    options: RunOptions<'_>,
    env: &VmEnv,
    capture_slots: &[CaptureSlot],
    pools: ExecutionPools,
) -> (VmResult<RuntimeValue>, Vec<(Ident, RuntimeValue)>, ExecutionPools) {
    #[cfg(feature = "debugger")]
    let mut debug = DebugRuntime {
        hook: None,
        call_stack: Vec::new(),
        current_node: None,
    };
    run_impl_capturing_locals_with_env(
        compiled,
        CapturingRun {
            input,
            bindings,
            slots: capture_slots,
        },
        options,
        env,
        pools,
        #[cfg(feature = "debugger")]
        &mut debug,
    )
}

#[cfg(feature = "debugger")]
/// Runs a program with debugger callbacks.
pub(crate) fn run_with_debug_hook_and_globals(
    compiled: &CompiledProgram,
    input: RuntimeValue,
    options: RunOptions<'_>,
    hook: &mut dyn DebugHook,
) -> VmResult<RuntimeValue> {
    let mut debug = DebugRuntime {
        hook: Some(hook),
        call_stack: Vec::new(),
        current_node: None,
    };
    run_impl(compiled, input, options, ExecutionPools::default(), &mut debug).0
}

/// Captures locals while reporting debugger events.
#[cfg(feature = "debugger")]
pub(crate) fn run_with_debug_hook_and_globals_capturing_locals(
    compiled: &CompiledProgram,
    input: RuntimeValue,
    bindings: &[RuntimeValue],
    options: RunOptions<'_>,
    capture_names: &[Ident],
    hook: &mut dyn DebugHook,
) -> (VmResult<RuntimeValue>, Vec<(Ident, RuntimeValue)>) {
    let mut debug = DebugRuntime {
        hook: Some(hook),
        call_stack: Vec::new(),
        current_node: None,
    };
    let env = VmEnv::from_bindings(options.global_bindings, Shared::clone(&compiled.token_arena));
    let capture_slots = capture_slots(&compiled.chunks[0], capture_names);
    let (result, captured, _) = run_impl_capturing_locals_with_env(
        compiled,
        CapturingRun {
            input,
            bindings,
            slots: &capture_slots,
        },
        options,
        &env,
        ExecutionPools::default(),
        &mut debug,
    );
    (result, captured)
}

#[cfg(feature = "debugger")]
fn run_impl(
    compiled: &CompiledProgram,
    input: RuntimeValue,
    options: RunOptions<'_>,
    pools: ExecutionPools,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> (VmResult<RuntimeValue>, ExecutionPools) {
    let env = VmEnv::from_bindings(options.global_bindings, Shared::clone(&compiled.token_arena));
    run_impl_with_bindings(
        compiled,
        input,
        &[],
        options,
        &env,
        pools,
        #[cfg(feature = "debugger")]
        debug,
    )
}

#[cfg(feature = "debugger")]
/// Evaluates a debugger expression.
pub(crate) fn run_debug_expression(
    compiled: &CompiledProgram,
    input: RuntimeValue,
    bindings: &[RuntimeValue],
    host_functions: &HostFunctions,
) -> VmResult<RuntimeValue> {
    let mut debug = DebugRuntime {
        hook: None,
        call_stack: Vec::new(),
        current_node: None,
    };
    let env = VmEnv::from_bindings(&[], Shared::clone(&compiled.token_arena));
    run_impl_with_bindings(
        compiled,
        input,
        bindings,
        RunOptions {
            host_functions,
            timeout: None,
            max_call_stack_depth: Options::default().max_call_stack_depth,
            capture_stack_trace: false,
            global_bindings: &[],
        },
        &env,
        ExecutionPools::default(),
        &mut debug,
    )
    .0
}

#[cfg(feature = "debugger")]
fn run_impl_with_bindings(
    compiled: &CompiledProgram,
    input: RuntimeValue,
    initial_bindings: &[RuntimeValue],
    options: RunOptions<'_>,
    env: &VmEnv,
    pools: ExecutionPools,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> (VmResult<RuntimeValue>, ExecutionPools) {
    let mut limits = ExecutionLimits::new(options.timeout, options.max_call_stack_depth, pools);
    let top_level_chunk = &compiled.chunks[0];
    let captures_local_slots = top_level_chunk.captures_local_slots();
    let mut locals = limits.take_locals(top_level_chunk.local_count, top_level_chunk.captured_local_slots());
    locals.set(Slot::SELF, StackValue::Value(input));
    if initial_bindings.len() + 1 > locals.len() {
        if !captures_local_slots {
            limits.recycle_locals(locals);
        }
        return (
            Err(VmError::Corrupt("too many initial debug bindings")),
            limits.into_pools(),
        );
    }
    for (slot, value) in initial_bindings.iter().cloned().enumerate() {
        locals.set(Slot::SELF.offset(slot + 1), StackValue::Value(value));
    }
    let mut execution = ExecutionContext {
        env,
        token_arena: Shared::clone(&env.token_arena),
        limits: &mut limits,
        host_functions: options.host_functions,
        capture_stack_trace: options.capture_stack_trace,
    };
    let result = run_chunk(
        ChunkIdx::ENTRY,
        &compiled.chunks,
        locals,
        &mut execution,
        #[cfg(feature = "debugger")]
        debug,
    )
    .map(|result| into_runtime_value(result, &compiled.chunks));
    (result, limits.into_pools())
}

/// Runs with `bindings` and captures precomputed local slots' final values.
fn run_impl_capturing_locals_with_env(
    compiled: &CompiledProgram,
    capture: CapturingRun<'_>,
    options: RunOptions<'_>,
    env: &VmEnv,
    pools: ExecutionPools,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> (VmResult<RuntimeValue>, Vec<(Ident, RuntimeValue)>, ExecutionPools) {
    let CapturingRun {
        input,
        bindings,
        slots: capture_slots,
    } = capture;
    let mut limits = ExecutionLimits::new(options.timeout, options.max_call_stack_depth, pools);
    let chunks = &compiled.chunks;
    let top_level_chunk = &chunks[0];
    let reusable_locals = !top_level_chunk.captures_local_slots();
    let mut locals = limits.take_locals(top_level_chunk.local_count, top_level_chunk.captured_local_slots());

    locals.set(Slot::SELF, StackValue::Value(input));

    if bindings.len() + 1 > locals.len() {
        if reusable_locals {
            limits.recycle_locals(locals);
        }
        return (
            Err(VmError::Corrupt("too many initial bindings")),
            Vec::new(),
            limits.into_pools(),
        );
    }

    for (slot, value) in bindings.iter().cloned().enumerate() {
        locals.set(Slot::SELF.offset(slot + 1), StackValue::Value(value));
    }

    let mut execution = ExecutionContext {
        env,
        token_arena: Shared::clone(&env.token_arena),
        limits: &mut limits,
        host_functions: options.host_functions,
        capture_stack_trace: options.capture_stack_trace,
    };
    let initial = Frame::new(ChunkIdx::ENTRY, None, locals, None, reusable_locals, Continuation::Push);
    let (raw_result, mut locals) = run_frames(
        initial,
        chunks,
        &mut execution,
        #[cfg(feature = "debugger")]
        debug,
    );
    let captured_locals = locals.locals_mut();
    let captured = capture_slots
        .iter()
        .filter_map(|(name, slot)| {
            captured_locals
                .get_checked(*slot)
                .map(|value| (*name, into_runtime_value(value, chunks)))
        })
        .collect();

    if reusable_locals {
        execution.limits.recycle_locals(locals);
    }

    let result = raw_result.map(|result| into_runtime_value(result, chunks));

    (result, captured, limits.into_pools())
}

fn into_runtime_value(v: StackValue, chunks: &Shared<Vec<Chunk>>) -> RuntimeValue {
    match v {
        StackValue::Value(rv) => rv,
        StackValue::Closure(closure) => {
            RuntimeValue::Closure(Shared::new(ClosureValue::from_closure(chunks, &closure)))
        }
        StackValue::WeakCoroutine(handle) => coroutine::upgrade_handle(&handle)
            .map(RuntimeValue::Coroutine)
            .unwrap_or(RuntimeValue::None),
        StackValue::NestedWeakCoroutine(value) => resolve_weak_coroutines(&value),
    }
}

#[inline(always)]
fn append_to_string_local(locals: &mut LocalsMut<'_>, local: Slot, rhs: &RuntimeValue) -> bool {
    let Some(RuntimeValue::String(target)) = locals.direct_runtime_value_mut(local) else {
        return false;
    };

    let RuntimeValue::String(suffix) = rhs else {
        return false;
    };
    runtime_value::string_mut(target).push_str(suffix);
    true
}

#[inline(never)]
fn add_to_local_in_place(locals: &mut LocalsMut<'_>, local: Slot, rhs: &RuntimeValue) -> VmResult<bool> {
    if let Some(cell) = locals.captured_cell(local) {
        if let RuntimeValue::Number(number) = rhs
            && add_number_to_cell(cell, *number)
        {
            return Ok(true);
        }

        return add_to_cell_in_place(cell, rhs).map_err(VmError::from);
    }

    match locals.direct_runtime_value_mut(local) {
        Some(target) if builtin::can_add_in_place(target) => builtin::add_in_place(target, rhs).map_err(VmError::from),
        _ => Ok(false),
    }
}

#[inline(never)]
fn set_index_local(
    locals: &mut LocalsMut<'_>,
    slot: Slot,
    key: RuntimeValue,
    mut value: RuntimeValue,
    chunks: &Shared<Vec<Chunk>>,
) -> VmResult<()> {
    let updated = if let Some(cell) = locals.captured_cell(slot) {
        set_index_in_cell(cell, &key, &mut value).map_err(VmError::from)?
    } else if let Some(target) = locals.direct_runtime_value_mut(slot) {
        builtin::set_in_place(target, &key, &mut value).map_err(VmError::from)?
    } else {
        false
    };

    if !updated {
        // A captured local, or operands `set` does not accept.
        let mut target = local_runtime_value(locals, slot, chunks)?;
        if !builtin::set_in_place(&mut target, &key, &mut value).map_err(VmError::from)? {
            return Err(builtin::Error::InvalidTypes(builtins::SET.to_string(), vec![target, key, value]).into());
        }
        locals.set(slot, StackValue::Value(target));
    }

    Ok(())
}

#[inline(never)]
fn set_index_upvalue(cell: &Cell, stack: &mut Vec<StackValue>, chunks: &Shared<Vec<Chunk>>) -> VmResult<()> {
    let mut value = into_runtime_value(stack.pop().expect("verified bytecode keeps an operand"), chunks);
    let key = into_runtime_value(stack.pop().expect("verified bytecode keeps an operand"), chunks);

    if set_index_in_cell(cell, &key, &mut value).map_err(VmError::from)? {
        return Ok(());
    }

    let mut target = into_runtime_value(read_cell(cell), chunks);

    if !builtin::set_in_place(&mut target, &key, &mut value).map_err(VmError::from)? {
        return Err(builtin::Error::InvalidTypes(builtins::SET.to_string(), vec![target, key, value]).into());
    }

    write_cell(cell, StackValue::Value(target));
    Ok(())
}

fn pop_path_operands(
    stack: &mut Vec<StackValue>,
    depth: u8,
    chunks: &Shared<Vec<Chunk>>,
) -> (RuntimeValue, smallvec::SmallVec<[RuntimeValue; 4]>) {
    let operand = into_runtime_value(stack.pop().expect("verified bytecode keeps an operand"), chunks);
    let keys = stack
        .drain(stack.len() - usize::from(depth)..)
        .map(|key| into_runtime_value(key, chunks))
        .collect();
    (operand, keys)
}

#[inline(never)]
fn check_path_local(
    stack: &[StackValue],
    locals: &LocalsMut<'_>,
    slot: Slot,
    depth: u8,
    chunks: &Shared<Vec<Chunk>>,
) -> VmResult<()> {
    let keys: smallvec::SmallVec<[RuntimeValue; 4]> = stack[stack.len() - usize::from(depth)..]
        .iter()
        .map(|key| into_runtime_value(key.clone(), chunks))
        .collect();
    let target = match locals.direct_runtime_value(slot) {
        Some(target) => std::borrow::Cow::Borrowed(target),
        None => {
            if locals
                .captured_cell(slot)
                .is_some_and(|cell| path_exists_in_cell(cell, &keys))
            {
                return Ok(());
            }
            std::borrow::Cow::Owned(local_runtime_value(locals, slot, chunks)?)
        }
    };

    if builtin::path_exists(&target, &keys) {
        return Ok(());
    }

    builtin::get_path(&target, &keys).map(drop).map_err(VmError::from)
}

#[inline(never)]
fn get_local_below(stack: &mut Vec<StackValue>, locals: &mut LocalsMut<'_>, slot: Slot, below: u8, take: bool) {
    let value = if take { locals.take(slot) } else { locals.get(slot) };
    let at = stack.len() - below as usize;
    stack.insert(at, value);
}

#[inline(never)]
fn upvalue_update(
    stack: &mut Vec<StackValue>,
    upvalues: &[Cell],
    opcode: &OpCode,
    locals: &mut LocalsMut<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<()> {
    match *opcode {
        OpCode::SetIndexUpvalue(index) => set_index_upvalue(&upvalues[index.index()], stack, chunks),
        OpCode::PathUpvalue { index, depth, op } => {
            path_upvalue(stack, &upvalues[index.index()], depth, op, locals, chunks, execution)
        }
        _ => Err(VmError::Corrupt("non-upvalue-update opcode in upvalue_update")),
    }
}

#[inline(never)]
fn path_upvalue(
    stack: &mut Vec<StackValue>,
    cell: &Cell,
    depth: u8,
    op: PathOp,
    locals: &mut LocalsMut<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<()> {
    if op == PathOp::Check {
        let keys: smallvec::SmallVec<[RuntimeValue; 4]> = stack[stack.len() - usize::from(depth)..]
            .iter()
            .map(|key| into_runtime_value(key.clone(), chunks))
            .collect();
        if path_exists_in_cell(cell, &keys) {
            return Ok(());
        }
        let target = into_runtime_value(read_cell(cell), chunks);
        return builtin::get_path(&target, &keys).map(drop).map_err(VmError::from);
    }

    let (operand, keys) = pop_path_operands(stack, depth, chunks);

    if op == PathOp::Set {
        return set_path_cell(cell, &keys, operand, chunks);
    }

    if add_path_in_cell(cell, &keys, &operand).map_err(VmError::from)? {
        return Ok(());
    }

    let lhs = builtin::get_path(&into_runtime_value(read_cell(cell), chunks), &keys).map_err(VmError::from)?;
    let result = eval_binary_op(
        BinaryOp::Add,
        lhs,
        operand,
        locals,
        chunks,
        execution.env,
        execution.host_functions,
    )?;

    set_path_cell(cell, &keys, result, chunks)
}

fn set_path_cell(
    cell: &Cell,
    keys: &[RuntimeValue],
    mut value: RuntimeValue,
    chunks: &Shared<Vec<Chunk>>,
) -> VmResult<()> {
    if set_path_in_cell(cell, keys, &mut value).map_err(VmError::from)? {
        return Ok(());
    }

    let mut target = into_runtime_value(read_cell(cell), chunks);

    builtin::set_path_in_place(&mut target, keys, &mut value).map_err(VmError::from)?;
    write_cell(cell, StackValue::Value(target));
    Ok(())
}

#[inline(never)]
fn set_path_from_stack(
    stack: &mut Vec<StackValue>,
    locals: &mut LocalsMut<'_>,
    slot: Slot,
    depth: u8,
    chunks: &Shared<Vec<Chunk>>,
) -> VmResult<()> {
    let (value, keys) = pop_path_operands(stack, depth, chunks);
    set_path_local(locals, slot, &keys, value, chunks)
}

#[inline(never)]
fn add_assign_path_from_stack(
    stack: &mut Vec<StackValue>,
    locals: &mut LocalsMut<'_>,
    slot: Slot,
    depth: u8,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<()> {
    let (rhs, keys) = pop_path_operands(stack, depth, chunks);
    add_assign_path_local(locals, slot, &keys, rhs, chunks, execution)
}

#[inline(never)]
fn set_path_local(
    locals: &mut LocalsMut<'_>,
    slot: Slot,
    keys: &[RuntimeValue],
    mut value: RuntimeValue,
    chunks: &Shared<Vec<Chunk>>,
) -> VmResult<()> {
    if let Some(target) = locals.direct_runtime_value_mut(slot) {
        return builtin::set_path_in_place(target, keys, &mut value).map_err(VmError::from);
    }

    if let Some(cell) = locals.captured_cell(slot)
        && set_path_in_cell(cell, keys, &mut value).map_err(VmError::from)?
    {
        return Ok(());
    }

    let mut target = local_runtime_value(locals, slot, chunks)?;
    builtin::set_path_in_place(&mut target, keys, &mut value).map_err(VmError::from)?;
    locals.set(slot, StackValue::Value(target));
    Ok(())
}

#[inline(never)]
fn add_assign_path_local(
    locals: &mut LocalsMut<'_>,
    slot: Slot,
    keys: &[RuntimeValue],
    rhs: RuntimeValue,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<()> {
    let lhs = match locals.direct_runtime_value_mut(slot) {
        Some(target) => {
            if let Some(element) = builtin::path_element_mut(target, keys) {
                if let (RuntimeValue::Number(number), RuntimeValue::Number(n)) = (&mut *element, &rhs)
                    && let Some(result) = number_arithmetic(BinaryOp::Add, *number, *n)
                {
                    *number = result;
                    return Ok(());
                }

                if builtin::add_in_place(element, &rhs).map_err(VmError::from)? {
                    return Ok(());
                }
            }
            builtin::get_path(target, keys)
        }
        None => {
            if let Some(cell) = locals.captured_cell(slot)
                && add_path_in_cell(cell, keys, &rhs).map_err(VmError::from)?
            {
                return Ok(());
            }
            builtin::get_path(&local_runtime_value(locals, slot, chunks)?, keys)
        }
    }
    .map_err(VmError::from)?;

    let result = eval_binary_op(
        BinaryOp::Add,
        lhs,
        rhs,
        locals,
        chunks,
        execution.env,
        execution.host_functions,
    )?;
    set_path_local(locals, slot, keys, result, chunks)
}

#[inline(never)]
fn add_assign_local(
    locals: &mut LocalsMut<'_>,
    slot: Slot,
    rhs: RuntimeValue,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<()> {
    if !add_to_local_in_place(locals, slot, &rhs)? {
        let lhs = local_runtime_value(locals, slot, chunks)?;
        let result = eval_binary_op(
            BinaryOp::Add,
            lhs,
            rhs,
            locals,
            chunks,
            execution.env,
            execution.host_functions,
        )?;
        locals.set(slot, StackValue::Value(result));
    }
    Ok(())
}

#[inline(never)]
fn add_assign_upvalue(
    cell: &Cell,
    rhs: RuntimeValue,
    locals: &mut LocalsMut<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<()> {
    if let RuntimeValue::Number(number) = &rhs
        && add_number_to_cell(cell, *number)
    {
        return Ok(());
    }
    if !add_to_cell_in_place(cell, &rhs).map_err(VmError::from)? {
        let lhs = into_runtime_value(read_cell(cell), chunks);
        let result = eval_binary_op(
            BinaryOp::Add,
            lhs,
            rhs,
            locals,
            chunks,
            execution.env,
            execution.host_functions,
        )?;
        write_cell(cell, StackValue::Value(result));
    }
    Ok(())
}

fn current_self(locals: &LocalsMut<'_>, chunks: &Shared<Vec<Chunk>>) -> RuntimeValue {
    into_runtime_value(locals.get(Slot::SELF), chunks)
}

#[inline(always)]
fn borrow_self<'a>(locals: &'a LocalsMut<'_>, chunks: &Shared<Vec<Chunk>>) -> std::borrow::Cow<'a, RuntimeValue> {
    locals.direct_runtime_value(Slot::SELF).map_or_else(
        || std::borrow::Cow::Owned(current_self(locals, chunks)),
        std::borrow::Cow::Borrowed,
    )
}

#[cfg(feature = "debugger")]
fn debug_bindings(
    chunk: &Chunk,
    locals: &LocalsMut<'_>,
    upvalues: &[Cell],
    chunks: &Shared<Vec<Chunk>>,
) -> Option<DebugBindings> {
    let mut bindings = Vec::with_capacity(chunk.debug_symbols.bindings().len());
    let mut local_slots = Vec::new();
    let mut upvalue_slots = Vec::new();

    for (name, slot) in chunk.debug_symbols.bindings() {
        let value = match slot {
            DebugSlot::Local(slot) => locals.get_checked(*slot),
            DebugSlot::Upvalue(slot) => upvalues.get(slot.index()).map(read_cell),
        }?;
        let binding = (*name, into_runtime_value(value, chunks));
        match slot {
            DebugSlot::Local(slot) => {
                local_slots.push(VmDebugBinding::new(*name, slot.raw(), binding.1.clone()));
            }
            DebugSlot::Upvalue(slot) => {
                upvalue_slots.push(VmDebugBinding::new(*name, slot.raw(), binding.1.clone()));
            }
        }
        bindings.push(binding);
    }
    Some(DebugBindings {
        bindings,
        vm_frame: VmDebugFrame::new(local_slots, upvalue_slots),
    })
}

#[cfg(feature = "debugger")]
struct DebugBindings {
    bindings: Vec<(Ident, RuntimeValue)>,
    vm_frame: VmDebugFrame,
}

#[cfg(feature = "debugger")]
fn apply_debug_updates(frame: &VmDebugFrame, locals: &mut LocalsMut<'_>, upvalues: &[Cell]) {
    for update in frame.take_pending_updates() {
        if update.is_upvalue {
            if let Some(cell) = upvalues.get(usize::from(update.slot)) {
                write_cell(cell, StackValue::Value(update.value));
            }
        } else if usize::from(update.slot) < locals.len() {
            locals.set(Slot::new(update.slot), StackValue::Value(update.value));
        }
    }
}

/// For callers that don't need the bottom frame's `Locals` back afterward.
#[cfg(feature = "debugger")]
fn run_chunk(
    chunk_index: ChunkIdx,
    chunks: &Shared<Vec<Chunk>>,
    locals: Locals,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> VmResult<StackValue> {
    let reusable_locals = !chunks[chunk_index.index()].captures_local_slots();
    let initial = Frame::new(chunk_index, None, locals, None, reusable_locals, Continuation::Push);
    let (result, locals) = run_frames(
        initial,
        chunks,
        execution,
        #[cfg(feature = "debugger")]
        debug,
    );

    if reusable_locals {
        execution.limits.recycle_locals(locals);
    }

    result
}

/// Result of one dispatched step inside `run_frame_slice`.
enum FrameOutcome {
    Enter(Frame),
    /// A call followed immediately by `Return`; the callee can replace this frame.
    TailEnter(Frame),
    /// `OpCode::Yield`. Unlike a return, nothing is popped; frames are left as-is for the
    /// caller to detach into a `CoroutineState`.
    Suspend(StackValue),
}

/// What `run_frame_slice` hands back to `drive_frames`. Plain calls and returns are handled
/// inside its opcode loop, so `Enter` never leaves it.
enum FrameSliceOutcome {
    /// A call followed immediately by `Return`; the callee can replace this frame.
    TailEnter(Frame),
    Complete(StackValue),
    /// `OpCode::Yield`. Unlike `Complete`, nothing is popped; frames are left as-is for the
    /// caller to detach into a `CoroutineState`.
    Suspend(StackValue),
}

/// Outcome of driving a frame stack until it suspends, completes, or fails.
enum DriveOutcome {
    Completed(StackValue, Locals),
    Suspended(StackValue),
    Failed(VmError, Locals),
}

fn run_frames(
    initial: Frame,
    root_chunks: &Shared<Vec<Chunk>>,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> (VmResult<StackValue>, Locals) {
    let mut operand_stack = execution.limits.take_stack();
    let mut windows = execution.limits.take_windows();
    let mut frames = execution.limits.take_frame_stack();
    let result = drive(
        initial,
        root_chunks,
        &mut frames,
        &mut operand_stack,
        &mut windows,
        execution,
        #[cfg(feature = "debugger")]
        debug,
    );
    execution.limits.recycle_frame_stack(frames);
    execution.limits.recycle_windows(windows);
    execution.limits.recycle_stack(operand_stack);
    result
}

#[inline(always)]
fn drive(
    initial: Frame,
    root_chunks: &Shared<Vec<Chunk>>,
    frames: &mut Vec<Frame>,
    operand_stack: &mut Vec<StackValue>,
    windows: &mut Vec<StackValue>,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> (VmResult<StackValue>, Locals) {
    if execution.limits.has_deadline() {
        drive_initial_frame::<true>(
            initial,
            root_chunks,
            frames,
            operand_stack,
            windows,
            execution,
            #[cfg(feature = "debugger")]
            debug,
        )
    } else {
        drive_initial_frame::<false>(
            initial,
            root_chunks,
            frames,
            operand_stack,
            windows,
            execution,
            #[cfg(feature = "debugger")]
            debug,
        )
    }
}

fn drive_initial_frame<const CHECK_TIMEOUT: bool>(
    initial: Frame,
    root_chunks: &Shared<Vec<Chunk>>,
    frames: &mut Vec<Frame>,
    operand_stack: &mut Vec<StackValue>,
    windows: &mut Vec<StackValue>,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> (VmResult<StackValue>, Locals) {
    frames.push(initial);
    match drive_frames::<CHECK_TIMEOUT>(
        root_chunks,
        frames,
        operand_stack,
        windows,
        execution,
        #[cfg(feature = "debugger")]
        debug,
    ) {
        DriveOutcome::Completed(value, locals) => (Ok(value), locals),
        DriveOutcome::Suspended(_) => yield_outside_generator(
            frames,
            windows,
            execution,
            #[cfg(feature = "debugger")]
            debug,
        ),
        DriveOutcome::Failed(e, locals) => (Err(e), locals),
    }
}

#[cold]
#[inline(never)]
fn yield_outside_generator(
    frames: &mut Vec<Frame>,
    windows: &mut Vec<StackValue>,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> (VmResult<StackValue>, Locals) {
    while frames.len() > 1 {
        execution.limits.pop_frame(
            frames,
            windows,
            #[cfg(feature = "debugger")]
            debug,
        );
    }
    let locals = frames
        .pop()
        .map_or_else(|| Locals::flat(0), |finished| finished.locals.into_owned());
    (Err(VmError::Corrupt("yield outside a generator")), locals)
}

fn drive_frames<const CHECK_TIMEOUT: bool>(
    root_chunks: &Shared<Vec<Chunk>>,
    frames: &mut Vec<Frame>,
    operand_stack: &mut Vec<StackValue>,
    windows: &mut Vec<StackValue>,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> DriveOutcome {
    'frames: loop {
        let outcome = run_frame_slice::<CHECK_TIMEOUT>(
            frames,
            root_chunks,
            operand_stack,
            windows,
            execution,
            #[cfg(feature = "debugger")]
            debug,
        );

        let outcome = match outcome {
            Ok(FrameSliceOutcome::Suspend(_)) if frames.iter().any(|frame| frame.locals.owned().is_none()) => {
                Err(VmError::Corrupt("yield below a direct call"))
            }
            outcome => outcome,
        };
        let value = match outcome {
            Ok(FrameSliceOutcome::TailEnter(mut new_frame)) => {
                let Some(caller) = frames.last() else {
                    break 'frames empty_frame_stack();
                };
                new_frame.stack_base = caller.stack_base;
                if let Err(e) = execution.limits.replace_top_frame(
                    frames,
                    new_frame,
                    windows,
                    #[cfg(feature = "debugger")]
                    debug,
                ) {
                    let e = locate_at_top(frames, root_chunks, e);
                    match unwind_frames(
                        e,
                        frames,
                        root_chunks,
                        operand_stack,
                        windows,
                        execution,
                        #[cfg(feature = "debugger")]
                        debug,
                    ) {
                        Ok(()) => continue 'frames,
                        Err((e, locals)) => break 'frames DriveOutcome::Failed(e, locals),
                    }
                }
                continue 'frames;
            }
            Ok(FrameSliceOutcome::Suspend(value)) => break 'frames DriveOutcome::Suspended(value),
            Ok(FrameSliceOutcome::Complete(value)) => value,
            Err(e) => {
                let e = relocate_user_error_to_caller(e, frames, root_chunks);
                match unwind_frames(
                    e,
                    frames,
                    root_chunks,
                    operand_stack,
                    windows,
                    execution,
                    #[cfg(feature = "debugger")]
                    debug,
                ) {
                    Ok(()) => continue 'frames,
                    Err((e, locals)) => break 'frames DriveOutcome::Failed(e, locals),
                }
            }
        };

        if frames.len() == 1 {
            let Some(finished) = frames.pop() else {
                break 'frames empty_frame_stack();
            };
            break 'frames DriveOutcome::Completed(value, finished.locals.into_owned());
        }
        let Some(continuation) = execution.limits.pop_frame(
            frames,
            windows,
            #[cfg(feature = "debugger")]
            debug,
        ) else {
            break 'frames empty_frame_stack();
        };
        let pending = match continuation {
            Continuation::Deferred(deferred) => match *deferred {
                DeferredContinuation::ResumeBindParams(pending) => Some(pending),
                DeferredContinuation::TryBody(_) | DeferredContinuation::CatchBody(_) => None,
            },
            Continuation::Push => None,
        };
        let Some(pending) = pending else {
            operand_stack.push(value);
            continue 'frames;
        };
        let next = match apply_pending(pending, value, execution) {
            Ok(next) => next,
            Err(e) => {
                let e = locate_at_top(frames, root_chunks, e);
                match unwind_frames(
                    e,
                    frames,
                    root_chunks,
                    operand_stack,
                    windows,
                    execution,
                    #[cfg(feature = "debugger")]
                    debug,
                ) {
                    Ok(()) => continue 'frames,
                    Err((e, locals)) => break 'frames DriveOutcome::Failed(e, locals),
                }
            }
        };
        // May be the callee's own now-fully-bound frame; needs generator detection too.
        let next_chunks = next.chunks.as_ref().unwrap_or(root_chunks).clone();
        match frame_or_coroutine(next, &next_chunks, &execution.token_arena) {
            CallStep::Value(coroutine) => {
                operand_stack.push(coroutine);
            }
            CallStep::Enter(next) => {
                if let Err(e) = execution.limits.push_frame(
                    frames,
                    next,
                    operand_stack.len(),
                    #[cfg(feature = "debugger")]
                    debug,
                ) {
                    let e = locate_at_top(frames, root_chunks, e);
                    match unwind_frames(
                        e,
                        frames,
                        root_chunks,
                        operand_stack,
                        windows,
                        execution,
                        #[cfg(feature = "debugger")]
                        debug,
                    ) {
                        Ok(()) => continue 'frames,
                        Err((e, locals)) => break 'frames DriveOutcome::Failed(e, locals),
                    }
                }
            }
        }
    }
}

#[cold]
fn empty_frame_stack_error() -> (VmError, Locals) {
    (VmError::Corrupt("frame stack is empty"), Locals::flat(0))
}

#[cold]
fn empty_frame_stack() -> DriveOutcome {
    let (e, locals) = empty_frame_stack_error();
    DriveOutcome::Failed(e, locals)
}

/// `locate`s `e` at the still-suspended calling frame's own chunk/`ip`.
fn locate_at_top(frames: &[Frame], root_chunks: &Shared<Vec<Chunk>>, e: VmError) -> VmError {
    let Some(caller) = frames.last() else {
        return e;
    };
    let chunks = caller.chunks.as_ref().unwrap_or(root_chunks);
    locate(&chunks[caller.chunk_index.index()], caller.ip as usize, e)
}

fn relocate_user_error_to_caller(e: VmError, frames: &[Frame], root_chunks: &Shared<Vec<Chunk>>) -> VmError {
    let VmError::Located(inner, _) = &e else {
        return e;
    };

    if !matches!(
        &**inner,
        VmError::Builtin(b) if matches!(**b, builtin::Error::UserDefined(_) | builtin::Error::Thrown(_))
    ) {
        return e;
    }

    let function_name = |frame: &Frame| {
        let chunks = frame.chunks.as_ref().unwrap_or(root_chunks);
        chunks[frame.chunk_index.index()].function_name
    };
    let is_private = |name: Ident| name.resolve_with(|name| name.starts_with('_'));
    let Some(failed) = frames.len().checked_sub(1).filter(|&i| i > 0) else {
        return e;
    };
    let Some(mut name) = function_name(&frames[failed]) else {
        return e;
    };
    let mut at = failed;

    while is_private(name) && at > 1 {
        let Some(caller_name) = function_name(&frames[at - 1]) else {
            break;
        };
        at -= 1;
        name = caller_name;
    }

    let VmError::Located(inner, _) = e else {
        return e;
    };
    let caller = &frames[at - 1];
    let chunks = caller.chunks.as_ref().unwrap_or(root_chunks);

    locate(&chunks[caller.chunk_index.index()], caller.ip as usize, *inner)
}

fn land_loop_flow(
    e: &VmError,
    flow: LoopFlow,
    frames: &mut [Frame],
    windows: &mut [StackValue],
) -> Result<Option<bool>, (VmError, Locals)> {
    let (offset, value) = if let Some(value) = flow_break_value(e) {
        let (Some(_), Some(offset)) = (flow.break_acc_slot, flow.break_offset) else {
            return Ok(Some(false));
        };
        (offset, Some(value))
    } else if flow_continue(e) {
        let Some(offset) = flow.continue_offset else {
            return Ok(Some(false));
        };
        (offset, None)
    } else {
        return Ok(None);
    };
    let Some(parent) = frames.last_mut() else {
        return Err(empty_frame_stack_error());
    };
    if let (Some(value), Some(acc_slot)) = (value, flow.break_acc_slot) {
        let mut locals = parent.locals.locals_mut(windows);
        if let Some(value) = value {
            locals.set(acc_slot, StackValue::Value(value));
            if let Some(slot) = flow.break_completed_iteration_slot {
                locals.set(slot, StackValue::Value(RuntimeValue::Boolean(true)));
            }
        } else if let Some(slot) = flow.break_completed_iteration_slot
            && !matches!(locals.get(slot), StackValue::Value(RuntimeValue::Boolean(true)))
        {
            locals.set(acc_slot, StackValue::Value(RuntimeValue::None));
        }
    }
    parent.ip = (parent.ip as i64 + offset as i64) as u32;
    Ok(Some(true))
}

#[cold]
#[allow(
    clippy::ptr_arg,
    reason = "unwinding may truncate and push onto the shared operand stack"
)]
fn unwind_frames(
    mut e: VmError,
    frames: &mut Vec<Frame>,
    root_chunks: &Shared<Vec<Chunk>>,
    operand_stack: &mut Vec<StackValue>,
    windows: &mut Vec<StackValue>,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> Result<(), (VmError, Locals)> {
    let capture_trace = execution.capture_stack_trace && !frames.iter().any(|frame| frame.on_complete.is_try_body());
    let mut stack_trace = capture_trace.then(|| capture_stack_trace(frames, root_chunks));

    loop {
        if frames.len() == 1 {
            if let Some(stack_trace) = stack_trace.take() {
                e = VmError::StackTrace(Box::new(TracedError {
                    error: e,
                    frames: stack_trace,
                }));
            }
            let Some(finished) = frames.pop() else {
                return Err(empty_frame_stack_error());
            };
            return Err((e, finished.locals.into_owned()));
        }
        let Some(failed_stack_base) = frames.last().map(|frame| frame.stack_base as usize) else {
            return Err(empty_frame_stack_error());
        };
        let Some(continuation) = execution.limits.pop_frame(
            frames,
            windows,
            #[cfg(feature = "debugger")]
            debug,
        ) else {
            return Err(empty_frame_stack_error());
        };

        operand_stack.truncate(failed_stack_base);

        let Continuation::Deferred(deferred) = continuation else {
            continue;
        };

        match *deferred {
            DeferredContinuation::ResumeBindParams(pending) => {
                execution.limits.recycle_pending_locals(pending);
                continue;
            }
            DeferredContinuation::TryBody(_) if is_uncatchable(&e) => continue,
            DeferredContinuation::CatchBody(flow) => match land_loop_flow(&e, flow, frames, windows)? {
                Some(true) => return Ok(()),
                Some(false) | None => continue,
            },
            DeferredContinuation::TryBody(body) => {
                let TryBody {
                    catch_closure,
                    has_binder,
                    flow,
                } = body;
                match land_loop_flow(&e, flow, frames, windows)? {
                    Some(true) => return Ok(()),
                    Some(false) => continue,
                    None => {}
                }
                let Some(parent) = frames.last_mut() else {
                    return Err(empty_frame_stack_error());
                };
                let catch_chunks = parent.chunks.as_ref().unwrap_or(root_chunks);
                let catch_chunk = &catch_chunks[catch_closure.chunk_index.index()];
                let mut catch_locals = execution
                    .limits
                    .take_locals(catch_chunk.local_count, catch_chunk.captured_local_slots());
                catch_locals.set(Slot::SELF, parent.locals.locals_mut(windows).get(Slot::SELF));
                if has_binder {
                    catch_locals.set(Slot::SELF.next(), StackValue::Value(error_dict(&e)));
                }
                let catch_frame = Frame::new(
                    catch_closure.chunk_index,
                    parent.chunks.clone(),
                    catch_locals,
                    catch_closure.upvalues.clone(),
                    !catch_chunk.captures_local_slots(),
                    if flow.break_offset.is_some() || flow.continue_offset.is_some() {
                        Continuation::Deferred(Box::new(DeferredContinuation::CatchBody(flow)))
                    } else {
                        Continuation::Push
                    },
                );
                match execution.limits.push_frame(
                    frames,
                    catch_frame,
                    operand_stack.len(),
                    #[cfg(feature = "debugger")]
                    debug,
                ) {
                    Ok(()) => return Ok(()),
                    Err(new_e) => {
                        e = locate_at_top(&*frames, root_chunks, new_e);
                        continue;
                    }
                }
            }
        }
    }
}

#[cold]
fn capture_stack_trace(frames: &[Frame], root_chunks: &Shared<Vec<Chunk>>) -> Box<[StackTraceFrame]> {
    frames
        .iter()
        .rev()
        .map(|frame| {
            let chunks = frame.chunks.as_ref().unwrap_or(root_chunks);
            let chunk = &chunks[frame.chunk_index.index()];
            StackTraceFrame {
                function_name: chunk.function_name,
                token_id: chunk.token_at(frame.ip.saturating_sub(1) as usize),
            }
        })
        .collect()
}

#[inline(never)]
fn run_frame_slice<const CHECK_TIMEOUT: bool>(
    frames: &mut Vec<Frame>,
    root_chunks: &Shared<Vec<Chunk>>,
    stack: &mut Vec<StackValue>,
    windows: &mut Vec<StackValue>,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> VmResult<FrameSliceOutcome> {
    'frames: loop {
        let frame = frames.last_mut().expect("the frame stack is never empty here");
        let chunks = frame.chunks.as_ref().unwrap_or(root_chunks);
        let chunk = &chunks[frame.chunk_index.index()];
        let locals = &mut frame.locals.locals_mut(windows);
        let upvalues = frame.upvalues.as_deref().map_or_else(|| &[][..], Vec::as_slice);
        let mut ip = frame.ip as usize;

        macro_rules! pop {
            () => {{
                debug_assert!(
                    stack.len() > frame.stack_base as usize,
                    "verified bytecode underflowed the stack"
                );
                stack.pop().expect("verified bytecode keeps an operand")
            }};
        }

        macro_rules! pop_value {
            () => {{ into_runtime_value(pop!(), chunks) }};
        }

        // The instruction just run and the stack length before it.
        #[cfg(debug_assertions)]
        let mut effect_probe = frame.effect_probe.take();

        macro_rules! save_frame_state {
            ($waits_for_call:expr) => {
                // `verify_chunks` rejects chunks longer than i32::MAX and verifies all jump targets.
                debug_assert!(u32::try_from(ip).is_ok());
                frame.ip = ip as u32;
                #[cfg(debug_assertions)]
                {
                    frame.effect_probe = effect_probe.filter(|_| $waits_for_call);
                }
            };
        }

        // Calls and returns leave through their own labels, so their payload stays in registers
        // instead of being written to a shared outcome value and read back.
        let value = 'complete: {
            let call = 'direct: {
                let outcome = 'dispatch: loop {
                    #[cfg(debug_assertions)]
                    if let Some((pc, before)) = effect_probe.take() {
                        check_stack_effect(&chunk.code[pc], before, stack.len());
                    }

                    if ip >= chunk.code.len() {
                        let value = if stack.len() > frame.stack_base as usize {
                            stack.pop().expect("verified bytecode keeps an operand")
                        } else {
                            StackValue::Value(RuntimeValue::None)
                        };
                        break 'complete value;
                    }

                    if CHECK_TIMEOUT {
                        execution.limits.check().map_err(|e| locate(chunk, ip, e))?;
                    }

                    let op = &chunk.code[ip];
                    #[cfg(debug_assertions)]
                    {
                        effect_probe = Some((ip, stack.len()));
                    }
                    ip += 1;
                    #[cfg(feature = "vm-profile")]
                    if op.is_profiled_instruction() {
                        vm_profile::record_opcode(op.profile_name());
                    }

                    'general_call: {
                        match op {
                            #[cfg(feature = "debugger")]
                            OpCode::StmtBoundary(token_id) => {
                                let node = chunk
                                    .debug_nodes
                                    .iter()
                                    .rfind(|(candidate, _)| *candidate == *token_id)
                                    .map(|(_, node)| Shared::clone(node))
                                    .ok_or_else(|| locate(chunk, ip, VmError::Corrupt("missing debug node")))?;
                                debug.current_node = Some(Shared::clone(&node));

                                let DebugBindings { bindings, vm_frame } =
                                    debug_bindings(chunk, locals, upvalues, chunks).ok_or_else(|| {
                                        locate(chunk, ip, VmError::Corrupt("debug slot out of bounds"))
                                    })?;
                                if let Some(hook) = debug.hook.as_deref_mut() {
                                    hook.on_boundary(DebugEvent {
                                        token_id: *token_id,
                                        node,
                                        current_value: current_self(locals, chunks),
                                        bindings,
                                        vm_frame: vm_frame.clone(),
                                        call_stack: debug.call_stack.clone(),
                                        #[cfg(feature = "debug-trace")]
                                        operand_stack: stack
                                            .iter()
                                            .cloned()
                                            .map(|value| into_runtime_value(value, chunks))
                                            .collect(),
                                    })
                                    .map_err(|error| locate(chunk, ip, error))?;
                                }
                                apply_debug_updates(&vm_frame, locals, upvalues);
                            }
                            #[cfg(feature = "debugger")]
                            OpCode::SyncCallNode(token_id) => {
                                let node = chunk
                                    .debug_nodes
                                    .iter()
                                    .rfind(|(candidate, _)| *candidate == *token_id)
                                    .map(|(_, node)| Shared::clone(node))
                                    .ok_or_else(|| locate(chunk, ip, VmError::Corrupt("missing debug node")))?;
                                debug.current_node = Some(node);
                            }
                            #[cfg(feature = "debugger")]
                            OpCode::Breakpoint(token_id) => {
                                let node = chunk
                                    .debug_nodes
                                    .iter()
                                    .rfind(|(candidate, _)| *candidate == *token_id)
                                    .map(|(_, node)| Shared::clone(node))
                                    .ok_or_else(|| locate(chunk, ip, VmError::Corrupt("missing debug node")))?;
                                debug.current_node = Some(Shared::clone(&node));

                                let DebugBindings { bindings, vm_frame } =
                                    debug_bindings(chunk, locals, upvalues, chunks).ok_or_else(|| {
                                        locate(chunk, ip, VmError::Corrupt("debug slot out of bounds"))
                                    })?;
                                if let Some(hook) = debug.hook.as_deref_mut() {
                                    hook.on_explicit_breakpoint(DebugEvent {
                                        token_id: *token_id,
                                        node,
                                        current_value: current_self(locals, chunks),
                                        bindings,
                                        vm_frame: vm_frame.clone(),
                                        call_stack: debug.call_stack.clone(),
                                        #[cfg(feature = "debug-trace")]
                                        operand_stack: stack
                                            .iter()
                                            .cloned()
                                            .map(|value| into_runtime_value(value, chunks))
                                            .collect(),
                                    })
                                    .map_err(|error| locate(chunk, ip, error))?;
                                }
                                apply_debug_updates(&vm_frame, locals, upvalues);
                            }
                            OpCode::Const(idx) => {
                                let value = chunk.constants[idx.index()].clone();
                                stack.push(StackValue::Value(value));
                            }
                            OpCode::PushNone => stack.push(StackValue::Value(RuntimeValue::None)),
                            OpCode::GetLocal(slot) => {
                                stack.push(locals.get(*slot));
                            }
                            OpCode::TakeLocal(slot) => {
                                stack.push(locals.take(*slot));
                            }
                            OpCode::SetLocal(slot) => {
                                let v = pop!();
                                locals.set(*slot, v);
                            }
                            OpCode::SetIndexLocal(slot) => {
                                let value = pop_value!();
                                let key = pop_value!();
                                set_index_local(locals, *slot, key, value, chunks).map_err(|e| locate(chunk, ip, e))?;
                            }
                            OpCode::CheckPathLocal { slot, depth } => {
                                check_path_local(stack, locals, *slot, *depth, chunks)
                                    .map_err(|e| locate(chunk, ip, e))?;
                            }
                            OpCode::SetPathLocal { slot, depth } => {
                                set_path_from_stack(stack, locals, *slot, *depth, chunks)
                                    .map_err(|e| locate(chunk, ip, e))?;
                            }
                            OpCode::AddAssignPathLocal { slot, depth } => {
                                add_assign_path_from_stack(stack, locals, *slot, *depth, chunks, execution)
                                    .map_err(|e| locate(chunk, ip, e))?;
                            }
                            OpCode::AddAssignLocal(slot) => {
                                let rhs = pop_value!();
                                if let RuntimeValue::Number(n) = &rhs
                                    && let Some(number) = locals.direct_number_mut(*slot)
                                    && let Some(result) = number_arithmetic(BinaryOp::Add, *number, *n)
                                {
                                    *number = result;
                                    release_value(rhs);
                                } else {
                                    add_assign_local(locals, *slot, rhs, chunks, execution)
                                        .map_err(|e| locate(chunk, ip, e))?;
                                }
                            }
                            OpCode::SetLocalAndCopy { source, destination } => {
                                debug_assert!(
                                    stack.len() > frame.stack_base as usize,
                                    "verified bytecode underflowed the stack"
                                );
                                let copied = stack.last().expect("verified bytecode keeps an operand").clone();
                                locals.set(*source, copied);
                                let value = stack.pop().expect("verified bytecode keeps an operand");
                                locals.set(*destination, value);
                            }
                            OpCode::SetLocalAndCopyAndJump {
                                source,
                                destination,
                                offset,
                            } => {
                                debug_assert!(
                                    stack.len() > frame.stack_base as usize,
                                    "verified bytecode underflowed the stack"
                                );
                                let copied = stack.last().expect("verified bytecode keeps an operand").clone();
                                locals.set(*source, copied);
                                let value = stack.pop().expect("verified bytecode keeps an operand");
                                locals.set(*destination, value);
                                ip = (ip as i64 + *offset as i64) as usize;
                            }
                            OpCode::SetLocalConst { local, constant } => {
                                let value = chunk.constants[constant.index()].clone();
                                locals.set(*local, StackValue::Value(value));
                            }
                            OpCode::TeeLocal(slot) => {
                                debug_assert!(
                                    stack.len() > frame.stack_base as usize,
                                    "verified bytecode underflowed the stack"
                                );
                                let top = stack.last().expect("verified bytecode keeps an operand").clone();
                                locals.set(*slot, top);
                            }
                            OpCode::CopyLocal { source, destination } => {
                                let value = locals.get(*source);
                                locals.set(*destination, value);
                            }
                            OpCode::MoveLocal { source, destination } => {
                                let value = locals.take(*source);
                                locals.set(*destination, value);
                            }
                            OpCode::GetUpvalue(idx) => stack.push(read_cell(&upvalues[idx.index()])),
                            OpCode::AddAssignUpvalue(idx) => {
                                let rhs = pop_value!();
                                add_assign_upvalue(&upvalues[idx.index()], rhs, locals, chunks, execution)
                                    .map_err(|e| locate(chunk, ip, e))?;
                            }
                            OpCode::SetUpvalue(idx) => {
                                let v = pop!();
                                write_cell(&upvalues[idx.index()], v);
                            }
                            OpCode::MakeClosure(payload) => {
                                let current = SelfClosure {
                                    chunk_index: frame.chunk_index,
                                    chunk,
                                    upvalues: &frame.upvalues,
                                };
                                make_closure(payload, stack, locals, current);
                            }
                            OpCode::MakeStaticClosure(index) => {
                                let closure = chunk.static_closures.get(index.index()).ok_or_else(|| {
                                    locate(chunk, ip, VmError::Corrupt("static closure index out of bounds"))
                                })?;
                                stack.push(StackValue::Closure(Shared::clone(closure)));
                            }
                            OpCode::Pop => {
                                pop!();
                            }
                            OpCode::Dup => {
                                debug_assert!(
                                    stack.len() > frame.stack_base as usize,
                                    "verified bytecode underflowed the stack"
                                );
                                let top = stack.last().expect("verified bytecode keeps an operand").clone();
                                stack.push(top);
                            }
                            OpCode::Jump(offset) => {
                                ip = (ip as i64 + *offset as i64) as usize;
                            }
                            OpCode::JumpIfFalse(offset) => {
                                let cond = pop_value!();
                                if !cond.is_truthy() {
                                    ip = (ip as i64 + *offset as i64) as usize;
                                }
                                release_value(cond);
                            }
                            OpCode::JumpIfTrue(offset) => {
                                let cond = pop_value!();
                                if cond.is_truthy() {
                                    ip = (ip as i64 + *offset as i64) as usize;
                                }
                                release_value(cond);
                            }
                            OpCode::Add | OpCode::Sub | OpCode::Mul | OpCode::Div | OpCode::Mod => {
                                if let Some(operation) = binary_op_from_opcode(op)
                                    && number_binop_on_stack(stack, operation)
                                {
                                    continue 'dispatch;
                                }
                                binary_op_from_stack(op, stack, locals, chunks, execution)
                                    .map_err(|e| locate(chunk, ip, e))?;
                            }
                            OpCode::Eq | OpCode::Ne | OpCode::Lt | OpCode::Le | OpCode::Gt | OpCode::Ge => {
                                if let Some(operation) = binary_op_from_opcode(op)
                                    && number_binop_on_stack(stack, operation)
                                {
                                    continue 'dispatch;
                                }
                                binary_op_from_stack(op, stack, locals, chunks, execution)
                                    .map_err(|e| locate(chunk, ip, e))?;
                            }
                            OpCode::BinaryLocalLocal { op, left, right } => {
                                if let (Some(RuntimeValue::Number(a)), Some(RuntimeValue::Number(b))) =
                                    (locals.direct_runtime_value(*left), locals.direct_runtime_value(*right))
                                    && let Some(result) = number_arithmetic(*op, *a, *b)
                                {
                                    stack.push(StackValue::Value(RuntimeValue::Number(result)));
                                    continue 'dispatch;
                                }
                                stack.push(StackValue::Value(
                                    eval_local_local_binary_op(*op, locals, *left, *right, chunks, execution)
                                        .map_err(|e| locate(chunk, ip, e))?,
                                ));
                            }
                            OpCode::BinaryLocalConst { op, local, constant } => {
                                stack.push(StackValue::Value(
                                    eval_local_const_binary_op(
                                        *op, locals, *local, chunk, *constant, chunks, execution,
                                    )
                                    .map_err(|e| locate(chunk, ip, e))?,
                                ));
                            }
                            OpCode::UpdateLocalConst { op, local, constant } => {
                                let rhs = &chunk.constants[constant.index()];
                                // Appending in a loop is common enough to skip the call below.
                                if !(*op == BinaryOp::Add && append_to_string_local(locals, *local, rhs)) {
                                    update_local_const(*op, *local, rhs, locals, chunks, execution)
                                        .map_err(|e| locate(chunk, ip, e))?;
                                }
                            }
                            OpCode::UpdateLocalNumberConst { op, local, constant } => {
                                let rhs = Number::new(*constant as f64);
                                if let Some(number) = locals.direct_number_mut(*local)
                                    && let Some(result) = number_arithmetic(*op, *number, rhs)
                                {
                                    *number = result;
                                } else {
                                    update_local_const(
                                        *op,
                                        *local,
                                        &RuntimeValue::Number(rhs),
                                        locals,
                                        chunks,
                                        execution,
                                    )
                                    .map_err(|e| locate(chunk, ip, e))?;
                                }
                            }
                            OpCode::UpdateLocalLocal { op, local, value } => {
                                if !update_number_local(locals, *op, *local, *value) {
                                    update_local_local(*op, *local, *value, locals, chunks, execution, chunk, ip)?;
                                }
                            }
                            OpCode::JumpIfFalseLocalLocal {
                                op,
                                left,
                                right,
                                offset,
                            } => {
                                let compared =
                                    match (locals.direct_runtime_value(*left), locals.direct_runtime_value(*right)) {
                                        (Some(RuntimeValue::Number(a)), Some(RuntimeValue::Number(b))) => {
                                            compare_numbers(*op, *a, *b)
                                        }
                                        _ => None,
                                    };
                                let truthy = match compared {
                                    Some(truthy) => truthy,
                                    None => {
                                        let cond =
                                            eval_local_local_binary_op(*op, locals, *left, *right, chunks, execution)
                                                .map_err(|e| locate(chunk, ip, e))?;
                                        let truthy = cond.is_truthy();
                                        release_value(cond);
                                        truthy
                                    }
                                };
                                if !truthy {
                                    ip = (ip as i64 + *offset as i64) as usize;
                                }
                            }
                            OpCode::JumpIfFalseLocalConst {
                                op,
                                local,
                                constant,
                                offset,
                            } => {
                                let compared =
                                    match (locals.direct_runtime_value(*local), &chunk.constants[constant.index()]) {
                                        (Some(RuntimeValue::Number(a)), RuntimeValue::Number(b)) => {
                                            compare_numbers(*op, *a, *b)
                                        }
                                        _ => None,
                                    };
                                let truthy = match compared {
                                    Some(truthy) => truthy,
                                    None => {
                                        let cond = eval_local_const_binary_op(
                                            *op, locals, *local, chunk, *constant, chunks, execution,
                                        )
                                        .map_err(|e| locate(chunk, ip, e))?;
                                        let truthy = cond.is_truthy();
                                        release_value(cond);
                                        truthy
                                    }
                                };
                                if !truthy {
                                    ip = (ip as i64 + *offset as i64) as usize;
                                }
                            }
                            OpCode::JumpIfFalseLocalNumberConst {
                                op,
                                local,
                                constant,
                                offset,
                            } => {
                                let compared = match locals.direct_runtime_value(*local) {
                                    Some(RuntimeValue::Number(value)) => {
                                        compare_numbers(*op, *value, Number::new(*constant as f64))
                                    }
                                    _ => None,
                                };
                                let truthy = match compared {
                                    Some(truthy) => truthy,
                                    None => eval_local_number_const_binary_op(
                                        *op, locals, *local, *constant, chunks, execution,
                                    )
                                    .map_err(|e| locate(chunk, ip, e))?
                                    .is_truthy(),
                                };
                                if !truthy {
                                    ip = (ip as i64 + *offset as i64) as usize;
                                }
                            }
                            OpCode::Neg => {
                                negate_on_stack(stack, locals, chunks, execution).map_err(|e| locate(chunk, ip, e))?
                            }
                            OpCode::Not => {
                                let value = pop_value!();
                                stack.push(StackValue::Value(RuntimeValue::Boolean(!value.is_truthy())));
                            }
                            OpCode::ArrayNew => {
                                stack.push(StackValue::Value(RuntimeValue::empty_array()));
                            }
                            OpCode::ArrayNewWithCapacityLocal(slot) => {
                                let capacity = match local_runtime_value(locals, *slot, chunks)? {
                                    RuntimeValue::Array(array) => array.len(),
                                    _ => 0,
                                };
                                stack.push(StackValue::Value(RuntimeValue::array_with_capacity(capacity)));
                            }
                            OpCode::ArrayPush | OpCode::ToForeachIterable | OpCode::ArrayLen | OpCode::ArrayGetAt => {
                                array_misc_op(op, stack, chunks, chunk, ip)?;
                            }
                            OpCode::ArraySpread => {
                                let source = pop_value!();
                                let arr = pop_value!();
                                stack.push(StackValue::Value(array_spread(arr, source, chunk, ip)?));
                            }
                            OpCode::DictNew => {
                                stack.push(StackValue::Value(RuntimeValue::new_dict()));
                            }
                            OpCode::DictInsert | OpCode::DictInsertKey(_) => {
                                dict_insert_from_stack(op, stack, chunks, chunk, ip)?;
                            }
                            OpCode::DictSpread => {
                                let source = pop_value!();
                                let arr = pop_value!();
                                stack.push(StackValue::Value(dict_spread(arr, source, chunk, ip)?));
                            }
                            OpCode::ArrayLenLocal(slot) => {
                                let result = array_len_local(*slot, locals, chunks, execution)
                                    .map_err(|e| locate(chunk, ip, e))?;
                                stack.push(StackValue::Value(result));
                            }
                            OpCode::BinaryLocalNumberConst { op, local, constant } => {
                                if let Some(RuntimeValue::Number(value)) = locals.direct_runtime_value(*local)
                                    && let Some(result) = number_arithmetic(*op, *value, Number::new(*constant as f64))
                                {
                                    stack.push(StackValue::Value(RuntimeValue::Number(result)));
                                    continue 'dispatch;
                                }
                                let result = eval_local_number_const_binary_op(
                                    *op, locals, *local, *constant, chunks, execution,
                                )
                                .map_err(|e| locate(chunk, ip, e))?;
                                stack.push(StackValue::Value(result));
                            }
                            OpCode::ArrayGetLocalAt { array_slot, index_slot } => {
                                let result = array_get_local_at(*array_slot, *index_slot, locals, chunks, execution)
                                    .map_err(|e| locate(chunk, ip, e))?;
                                stack.push(StackValue::Value(result));
                            }
                            OpCode::DictGetLocalOrFail {
                                subject_slot,
                                key,
                                value_slot,
                            } => {
                                let found = dict_get_local(locals, *subject_slot, key, *value_slot, chunks)?;
                                stack.push(StackValue::Value(RuntimeValue::Boolean(found)));
                            }
                            OpCode::ForeachNext {
                                array_slot,
                                index_slot,
                                value_slot,
                                exit_offset,
                            } => {
                                let advanced = locals
                                    .advance_foreach(*array_slot, *index_slot, *value_slot, Slot::SELF)
                                    .map_err(|e| locate(chunk, ip, VmError::Corrupt(e)))?;
                                if !advanced {
                                    ip = (ip as i64 + *exit_offset as i64) as usize;
                                }
                            }
                            OpCode::ForeachCollect(slot) => {
                                let value = pop_value!();
                                locals
                                    .append_to_array_at(*slot, value)
                                    .map_err(|e| locate(chunk, ip, VmError::Corrupt(e)))?;
                            }
                            OpCode::ForeachCollectAndJump { slot, offset } => {
                                let value = pop_value!();
                                locals
                                    .append_to_array_at(*slot, value)
                                    .map_err(|e| locate(chunk, ip, VmError::Corrupt(e)))?;
                                ip = (ip as i64 + *offset as i64) as usize;
                            }
                            OpCode::ForeachBinaryLocalNumberConstAndJump {
                                op,
                                local,
                                constant,
                                accumulator_slot,
                                offset,
                            } => {
                                let value = eval_local_number_const_binary_op(
                                    *op, locals, *local, *constant, chunks, execution,
                                )
                                .map_err(|e| locate(chunk, ip, e))?;
                                locals
                                    .append_to_array_at(*accumulator_slot, value)
                                    .map_err(|e| locate(chunk, ip, VmError::Corrupt(e)))?;
                                ip = (ip as i64 + *offset as i64) as usize;
                            }
                            OpCode::ArraySliceFrom => {
                                array_misc_op(op, stack, chunks, chunk, ip)?;
                            }
                            OpCode::TypeCheck(_)
                            | OpCode::SelectorMatch(_)
                            | OpCode::SelectorMatchWithArgs(_)
                            | OpCode::SelectorMatchKind(_)
                            | OpCode::SelectorMatchHeading(_) => {
                                selector_op(op, stack, chunks, chunk, ip)?;
                            }
                            OpCode::CallBuiltinLocal { func, builtin, local } => {
                                call_native_local(func, builtin, *local, stack, locals, chunks, execution)
                                    .map_err(|e| locate(chunk, ip, e))?;
                            }
                            OpCode::GetEnvVar(name_idx) => {
                                let value = get_env_var(*name_idx, chunk, ip)?;
                                stack.push(StackValue::Value(value));
                            }
                            OpCode::GetExternalGlobal(ident) => {
                                let value = match get_external_global(*ident, chunk, ip, execution.env) {
                                    Err(_) if execution.host_functions.contains(ident) => {
                                        RuntimeValue::NativeFunction(*ident)
                                    }
                                    result => result?,
                                };
                                stack.push(StackValue::Value(value));
                            }
                            OpCode::InterpString(n) => {
                                interp_string_on_stack(usize::from(*n), frame.stack_base as usize, stack, chunks)
                                    .map_err(|e| locate(chunk, ip, e))?;
                            }
                            OpCode::CallNative { func, ident, argc } => {
                                call_native_from_stack(func, ident, *argc, stack, locals, chunks, execution)
                                    .map_err(|e| locate(chunk, ip, e))?;
                            }
                            OpCode::Index => {
                                if !get_on_stack(stack).map_err(|e| locate(chunk, ip, VmError::from(e)))? {
                                    let key = pop_value!();
                                    let target = pop_value!();
                                    let result = index_slow(target, key, &borrow_self(locals, chunks), execution)
                                        .map_err(|e| locate(chunk, ip, e))?;
                                    stack.push(StackValue::Value(result));
                                }
                            }
                            OpCode::CallBuiltin(ident, argc) => {
                                call_builtin_from_stack(ident, *argc, stack, locals, chunks, execution)
                                    .map_err(|e| locate(chunk, ip, e))?;
                            }
                            OpCode::CallStaticExact0(target) => {
                                break 'direct DirectCall::from_static_target(*target, 0);
                            }
                            OpCode::CallStaticExact1(target) => {
                                break 'direct DirectCall::from_static_target(*target, 1);
                            }
                            OpCode::CallStaticExact2(target) => {
                                break 'direct DirectCall::from_static_target(*target, 2);
                            }
                            OpCode::CallStaticExact(chunk_index, argc)
                            | OpCode::CallStaticImplicitSelf(chunk_index, argc) => {
                                if let Some(call) = DirectCall::new(*chunk_index, &None, *argc, false, chunks) {
                                    break 'direct call;
                                }
                                break 'general_call;
                            }
                            OpCode::CallSelfExact0
                            | OpCode::CallSelfExact1
                            | OpCode::CallSelfExact2
                            | OpCode::CallSelfExact(_)
                            | OpCode::CallSelfImplicitSelf(_) => {
                                let argc = self_call_argc(op);
                                if is_tail_call(chunk, ip) {
                                    if DirectCall::accepts(chunk, argc) {
                                        execution
                                            .limits
                                            .restart_top_frame(
                                                frames,
                                                argc,
                                                stack,
                                                windows,
                                                #[cfg(feature = "debugger")]
                                                debug,
                                            )
                                            .map_err(|e| locate_at_top(frames, root_chunks, e))?;
                                        continue 'frames;
                                    }
                                } else if let Some(call) =
                                    DirectCall::new(frame.chunk_index, &frame.upvalues, argc, false, chunks)
                                {
                                    break 'direct call;
                                }
                                break 'general_call;
                            }
                            OpCode::CallLocal(slot, argc) => {
                                if let StackValue::Closure(closure) = &locals.get(*slot)
                                    && let Some(call) =
                                        DirectCall::new(closure.chunk_index, &closure.upvalues, *argc, false, chunks)
                                {
                                    break 'direct call;
                                }
                                break 'general_call;
                            }
                            OpCode::CallUpvalue(index, argc) => {
                                if let StackValue::Closure(closure) = &read_cell(&upvalues[index.index()])
                                    && let Some(call) =
                                        DirectCall::new(closure.chunk_index, &closure.upvalues, *argc, false, chunks)
                                {
                                    break 'direct call;
                                }
                                break 'general_call;
                            }
                            OpCode::CallUpvalueLocal { index, local, take } => {
                                stack.push(if *take { locals.take(*local) } else { locals.get(*local) });
                                if let StackValue::Closure(closure) = &read_cell(&upvalues[index.index()])
                                    && let Some(call) = DirectCall::new(
                                        closure.chunk_index,
                                        &closure.upvalues,
                                        ArgCount::new(1),
                                        false,
                                        chunks,
                                    )
                                {
                                    break 'direct call;
                                }
                                break 'general_call;
                            }
                            OpCode::CallValue(argc) => {
                                let callee_index = stack
                                    .len()
                                    .checked_sub(argc.index() + 1)
                                    .filter(|index| *index >= frame.stack_base as usize)
                                    .ok_or_else(|| {
                                        locate(chunk, ip, VmError::Corrupt("stack underflow in CallValue"))
                                    })?;
                                if let StackValue::Closure(closure) = &stack[callee_index]
                                    && let Some(call) =
                                        DirectCall::new(closure.chunk_index, &closure.upvalues, *argc, true, chunks)
                                {
                                    break 'direct call;
                                }
                                break 'general_call;
                            }
                            OpCode::CallStatic(..)
                            | OpCode::CallSelf(_)
                            | OpCode::MaybeAutoCall
                            | OpCode::TryCatch(_) => {
                                break 'general_call;
                            }
                            OpCode::FlowBreak(has_value) => {
                                return flow_break_from_stack(*has_value, stack, chunks, chunk, ip);
                            }
                            OpCode::FlowContinue => return flow_continue_from(chunk, ip),
                            OpCode::RaiseDestructuringFailed => {
                                return destructuring_failed_from(chunk, ip);
                            }
                            OpCode::ReturnLocal(slot) => {
                                break 'complete locals.get(*slot);
                            }
                            OpCode::ReturnBinaryLocalLocal { op, left, right } => {
                                let value = if can_take_for_add(*op, locals, *left, frame.chunk_index) {
                                    add_local_to_taken_local(locals, *left, *right, chunks, execution)
                                } else {
                                    eval_local_local_binary_op(*op, locals, *left, *right, chunks, execution)
                                }
                                .map_err(|e| locate(chunk, ip, e))?;
                                break 'complete StackValue::Value(value);
                            }
                            OpCode::ReturnBinaryLocalConst { op, local, constant } => {
                                let value = if can_take_for_add(*op, locals, *local, frame.chunk_index) {
                                    let rhs = chunk.constants[constant.index()].clone();
                                    add_to_taken_local(locals, *local, rhs, chunks, execution)
                                } else {
                                    eval_local_const_binary_op(*op, locals, *local, chunk, *constant, chunks, execution)
                                }
                                .map_err(|e| locate(chunk, ip, e))?;
                                break 'complete StackValue::Value(value);
                            }
                            OpCode::ReturnBinaryLocalNumberConst { op, local, constant } => {
                                let value = if can_take_for_add(*op, locals, *local, frame.chunk_index) {
                                    let rhs = RuntimeValue::Number(Number::new(*constant as f64));
                                    add_to_taken_local(locals, *local, rhs, chunks, execution)
                                } else {
                                    eval_local_number_const_binary_op(*op, locals, *local, *constant, chunks, execution)
                                }
                                .map_err(|e| locate(chunk, ip, e))?;
                                break 'complete StackValue::Value(value);
                            }
                            OpCode::Return => {
                                let v = pop!();
                                break 'complete v;
                            }
                            OpCode::Yield => {
                                let v = pop!();
                                break 'dispatch FrameOutcome::Suspend(v);
                            }
                            OpCode::Resume(argc) => {
                                resume_from_stack::<CHECK_TIMEOUT>(
                                    *argc,
                                    stack,
                                    chunks,
                                    execution,
                                    #[cfg(feature = "debugger")]
                                    debug,
                                )
                                .map_err(|e| locate(chunk, ip, e))?;
                            }
                            OpCode::GetLocalBelow { slot, below, take } => {
                                get_local_below(stack, locals, *slot, *below, *take)
                            }
                            OpCode::SetIndexUpvalue(_) | OpCode::PathUpvalue { .. } => {
                                upvalue_update(stack, upvalues, op, locals, chunks, execution)
                                    .map_err(|e| locate(chunk, ip, e))?;
                            }
                        }
                        continue 'dispatch;
                    }
                    let entered = general_call_from_stack::<CHECK_TIMEOUT>(
                        op,
                        stack,
                        CallSite {
                            locals,
                            chunk,
                            ip,
                            frame_chunks: &frame.chunks,
                        },
                        SelfClosure {
                            chunk_index: frame.chunk_index,
                            chunk,
                            upvalues: &frame.upvalues,
                        },
                        chunks,
                        execution,
                        #[cfg(feature = "debugger")]
                        debug,
                    )?;
                    if let Some(outcome) = entered {
                        break 'dispatch outcome;
                    }
                };
                save_frame_state!(matches!(outcome, FrameOutcome::Enter(_)));
                match outcome {
                    FrameOutcome::Enter(new_frame) => {
                        enter_frame(
                            new_frame,
                            frames,
                            root_chunks,
                            stack.len(),
                            execution,
                            #[cfg(feature = "debugger")]
                            debug,
                        )?;
                    }
                    FrameOutcome::TailEnter(frame) => return Ok(FrameSliceOutcome::TailEnter(frame)),
                    FrameOutcome::Suspend(value) => return Ok(FrameSliceOutcome::Suspend(value)),
                }
                continue 'frames;
            };
            save_frame_state!(true);
            execution
                .limits
                .push_direct_frame(
                    frames,
                    call,
                    stack,
                    windows,
                    #[cfg(feature = "debugger")]
                    debug,
                )
                .map_err(|e| locate_at_top(frames, root_chunks, e))?;
            continue 'frames;
        };
        save_frame_state!(false);
        stack.truncate(frame.stack_base as usize);
        let returns_to_caller = frame.on_complete.pushes_result();
        if frames.len() == 1 || !returns_to_caller {
            return Ok(FrameSliceOutcome::Complete(value));
        }
        let value = match value {
            StackValue::Closure(_) => rebase_returned_closure(value, frames, root_chunks),
            value => value,
        };
        execution.limits.discard_frame(
            frames,
            windows,
            #[cfg(feature = "debugger")]
            debug,
        );
        stack.push(value);
    }
}

fn rebase_returned_closure(value: StackValue, frames: &[Frame], root_chunks: &Shared<Vec<Chunk>>) -> StackValue {
    let StackValue::Closure(_) = value else {
        return value;
    };
    let pool = |frame: &Frame| frame.chunks.clone().unwrap_or_else(|| Shared::clone(root_chunks));
    match frames {
        [.., caller, finished] if !Shared::ptr_eq(&pool(caller), &pool(finished)) => {
            StackValue::Value(into_runtime_value(value, &pool(finished)))
        }
        _ => value,
    }
}

/// Pushes a callee frame, locating a push failure at the caller.
#[inline(never)]
fn enter_frame(
    new_frame: Frame,
    frames: &mut Vec<Frame>,
    root_chunks: &Shared<Vec<Chunk>>,
    stack_len: usize,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> VmResult<()> {
    execution
        .limits
        .push_frame(
            frames,
            new_frame,
            stack_len,
            #[cfg(feature = "debugger")]
            debug,
        )
        .map_err(|e| locate_at_top(frames, root_chunks, e))
}

#[inline(always)]
fn is_tail_call(chunk: &Chunk, next_ip: usize) -> bool {
    matches!(chunk.code.get(next_ip), Some(OpCode::Return))
}

#[inline(always)]
fn tail_call_outcome(chunk: &Chunk, next_ip: usize, frame: Frame) -> FrameOutcome {
    if is_tail_call(chunk, next_ip) {
        FrameOutcome::TailEnter(frame)
    } else {
        FrameOutcome::Enter(frame)
    }
}

#[inline(never)]
fn try_catch_from_stack(
    info: &TryCatchInfo,
    stack: &mut Vec<StackValue>,
    call_site: CallSite<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &mut ExecutionContext<'_>,
) -> VmResult<Frame> {
    let CallSite { chunk, ip, .. } = &call_site;
    let catch_closure = stack
        .pop()
        .ok_or_else(|| locate(chunk, *ip, VmError::Corrupt("stack underflow in TryCatch")))?;
    let try_closure = stack
        .pop()
        .ok_or_else(|| locate(chunk, *ip, VmError::Corrupt("stack underflow in TryCatch")))?;
    let CallSite {
        locals,
        chunk,
        ip,
        frame_chunks,
    } = call_site;
    let StackValue::Closure(catch_closure) = catch_closure else {
        return Err(locate(
            chunk,
            ip,
            VmError::Corrupt("TryCatch catch operand is not a closure"),
        ));
    };
    let StackValue::Closure(try_closure) = try_closure else {
        return Err(locate(
            chunk,
            ip,
            VmError::Corrupt("TryCatch try operand is not a closure"),
        ));
    };

    // A corrupted `.mqc` file can pass a catch closure without the error slot.
    if info.has_binder && chunks[catch_closure.chunk_index.index()].local_count <= Slot::SELF.next().raw() {
        return Err(locate(
            chunk,
            ip,
            VmError::Corrupt("TryCatch catch closure has no slot for its error"),
        ));
    }

    let try_chunk = &chunks[try_closure.chunk_index.index()];
    let mut try_locals = execution
        .limits
        .take_locals(try_chunk.local_count, try_chunk.captured_local_slots());
    try_locals.set(Slot::SELF, locals.get(Slot::SELF));
    Ok(Frame::new(
        try_closure.chunk_index,
        frame_chunks.clone(),
        try_locals,
        try_closure.upvalues.clone(),
        !try_chunk.captures_local_slots(),
        Continuation::Deferred(Box::new(DeferredContinuation::TryBody(TryBody {
            catch_closure,
            has_binder: info.has_binder,
            flow: LoopFlow {
                break_acc_slot: info.break_acc_slot,
                break_completed_iteration_slot: info.break_completed_iteration_slot,
                break_offset: info.break_offset,
                continue_offset: info.continue_offset,
            },
        }))),
    ))
}

/// Returns the value of an environment variable named by a verified constant-pool entry.
#[inline(never)]
fn get_env_var(name_idx: ConstIdx, chunk: &Chunk, ip: usize) -> VmResult<RuntimeValue> {
    let RuntimeValue::String(name) = &chunk.constants[name_idx.index()] else {
        return Err(locate(
            chunk,
            ip,
            VmError::Corrupt("GetEnvVar constant is not a string"),
        ));
    };
    let value = builtin::io_context::current().env_var(name).map_err(|e| {
        let name = name.to_string();
        locate(
            chunk,
            ip,
            match e {
                crate::io::IoError::PermissionDenied(_) => VmError::EnvNotAllowed(name.into()),
                _ => VmError::EnvNotFound(name.into()),
            },
        )
    })?;
    Ok(RuntimeValue::String(value.into()))
}

/// Produces the control-flow error used to propagate a `break` through a nested `try` body.
#[cold]
#[inline(never)]
fn flow_break_from_stack(
    has_value: bool,
    stack: &mut Vec<StackValue>,
    chunks: &Shared<Vec<Chunk>>,
    chunk: &Chunk,
    ip: usize,
) -> VmResult<FrameSliceOutcome> {
    let value = if has_value {
        Some(pop_value_from(stack, chunks, chunk, ip)?)
    } else {
        None
    };
    Err(locate(chunk, ip, VmError::FlowBreak(value)))
}

/// Produces the control-flow error used to propagate a `continue` through a nested `try` body.
#[cold]
#[inline(never)]
fn flow_continue_from(chunk: &Chunk, ip: usize) -> VmResult<FrameSliceOutcome> {
    Err(locate(chunk, ip, VmError::FlowContinue))
}

/// Produces the internal error that drives destructuring-pattern fallback.
#[cold]
#[inline(never)]
fn destructuring_failed_from(chunk: &Chunk, ip: usize) -> VmResult<FrameSliceOutcome> {
    Err(locate(chunk, ip, VmError::DestructuringFailed))
}

/// Rare spread-syntax opcodes, kept out of `run_frame_slice`.
#[cold]
#[inline(never)]
fn array_spread(mut arr: RuntimeValue, source: RuntimeValue, chunk: &Chunk, ip: usize) -> VmResult<RuntimeValue> {
    match source {
        RuntimeValue::Array(source) => {
            let RuntimeValue::Array(array) = &mut arr else {
                return Err(locate(
                    chunk,
                    ip,
                    VmError::Corrupt("ArraySpread accumulator is not an array"),
                ));
            };
            runtime_value::array_mut(array).extend(Shared::unwrap_or_clone(source));
        }
        RuntimeValue::None => {}
        other => {
            return Err(locate(
                chunk,
                ip,
                builtin::Error::InvalidTypes(builtins::ARRAY.to_string(), vec![other]).into(),
            ));
        }
    }
    Ok(arr)
}

#[cold]
#[inline(never)]
fn dict_spread(mut arr: RuntimeValue, source: RuntimeValue, chunk: &Chunk, ip: usize) -> VmResult<RuntimeValue> {
    match source {
        RuntimeValue::Dict(map) => match &mut arr {
            RuntimeValue::Dict(dict) => runtime_value::dict_mut(dict).extend(Shared::unwrap_or_clone(map)),
            RuntimeValue::Array(array) => runtime_value::array_mut(array).extend(
                Shared::unwrap_or_clone(map)
                    .into_iter()
                    .map(|(k, v)| RuntimeValue::Array(Shared::new(vec![RuntimeValue::Symbol(k.to_ident()), v]))),
            ),
            _ => {
                return Err(locate(
                    chunk,
                    ip,
                    VmError::Corrupt("DictSpread accumulator is not a collection"),
                ));
            }
        },
        RuntimeValue::None => {}
        other => {
            return Err(locate(
                chunk,
                ip,
                builtin::Error::InvalidTypes(builtins::DICT.to_string(), vec![other]).into(),
            ));
        }
    }
    Ok(arr)
}

#[inline(never)]
fn dict_insert(
    mut dict: RuntimeValue,
    key: DictKey,
    value: RuntimeValue,
    chunk: &Chunk,
    ip: usize,
) -> VmResult<RuntimeValue> {
    let RuntimeValue::Dict(map) = &mut dict else {
        return Err(locate(
            chunk,
            ip,
            VmError::Corrupt("DictInsert accumulator is not a dictionary"),
        ));
    };
    runtime_value::dict_mut(map).insert(key, value);
    Ok(dict)
}

/// Checks the verifier's stack model against what an instruction did.
///
/// A `TryCatch` that unwinds to a `break` or `continue` target drops both operands.
#[cfg(debug_assertions)]
fn check_stack_effect(op: &OpCode, before: usize, after: usize) {
    let (required, produced) = stack_effect(op);
    let expected = before - required + produced;
    let unwound = matches!(op, OpCode::TryCatch(_)) && after == before - required;
    assert!(
        after == expected || unwound,
        "stack model mismatch for {op:?}: {before} -> {after}, expected {expected}"
    );
}

#[inline(always)]
fn pop_verified(stack: &mut Vec<StackValue>, chunks: &Shared<Vec<Chunk>>) -> RuntimeValue {
    into_runtime_value(stack.pop().expect("verified bytecode keeps an operand"), chunks)
}

#[inline(always)]
fn pop_call_args(stack: &mut Vec<StackValue>, argc: ArgCount, chunks: &Shared<Vec<Chunk>>) -> Args {
    let mut args = Args::new();
    match argc.raw() {
        0 => {}
        1 => args.push(pop_verified(stack, chunks)),
        2 => {
            let second = pop_verified(stack, chunks);
            args.push(pop_verified(stack, chunks));
            args.push(second);
        }
        _ => {
            let start = stack
                .len()
                .checked_sub(argc.index())
                .expect("verified bytecode keeps call arguments");
            args.extend(stack.drain(start..).map(|value| into_runtime_value(value, chunks)));
        }
    }
    args
}

#[inline(never)]
fn call_native_from_stack(
    func: &builtin::BuiltinFunction,
    ident: &Ident,
    argc: ArgCount,
    stack: &mut Vec<StackValue>,
    locals: &LocalsMut<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<()> {
    let args = pop_call_args(stack, argc, chunks);
    let result = call_native(func, ident, args, locals, chunks, execution)?;
    stack.push(StackValue::Value(result));
    Ok(())
}

#[inline(never)]
fn call_native_local(
    func: &builtin::BuiltinFunction,
    ident: &Ident,
    local: Slot,
    stack: &mut Vec<StackValue>,
    locals: &LocalsMut<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<()> {
    let mut args = Args::new();
    args.push(local_runtime_value(locals, local, chunks)?);
    let result = call_native(func, ident, args, locals, chunks, execution)?;
    stack.push(StackValue::Value(result));
    Ok(())
}

#[inline(always)]
fn call_native(
    func: &builtin::BuiltinFunction,
    ident: &Ident,
    args: Args,
    locals: &LocalsMut<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<RuntimeValue> {
    // An exact argument count skips the arity handling, which would copy `args` once more.
    let result = match locals.direct_runtime_value(Slot::SELF) {
        Some(self_value) if func.num_params.is_valid(args.len() as u8) => {
            (func.func)(ident, self_value, args, execution.env)
        }
        _ => builtin::eval_resolved_builtin(func, &borrow_self(locals, chunks), ident, args, execution.env),
    };
    result.map_err(VmError::from)
}

#[inline(never)]
fn call_builtin_from_stack(
    ident: &Ident,
    argc: ArgCount,
    stack: &mut Vec<StackValue>,
    locals: &LocalsMut<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<()> {
    let args = pop_call_args(stack, argc, chunks);
    let self_value = borrow_self(locals, chunks);
    let result = call_builtin_args(ident, args, &self_value, execution.env, execution.host_functions)?;
    stack.push(StackValue::Value(result));
    Ok(())
}

#[inline(never)]
fn make_closure(
    payload: &(ChunkIdx, Vec<UpvalueSource>),
    stack: &mut Vec<StackValue>,
    locals: &LocalsMut<'_>,
    current: SelfClosure<'_>,
) {
    let (chunk_index, sources) = payload;
    let captured = capture_upvalues(sources, locals, current);
    stack.push(StackValue::Closure(Shared::new(Closure {
        chunk_index: *chunk_index,
        upvalues: (!captured.is_empty()).then(|| Shared::new(captured)),
    })));
}

#[inline(never)]
fn binary_op_from_stack(
    op: &OpCode,
    stack: &mut Vec<StackValue>,
    locals: &LocalsMut<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<()> {
    let operation = binary_op_from_opcode(op).ok_or(VmError::Corrupt("missing binary operation"))?;
    let b = pop_verified(stack, chunks);
    let a = pop_verified(stack, chunks);
    let result = eval_binary_op(operation, a, b, locals, chunks, execution.env, execution.host_functions)?;
    stack.push(StackValue::Value(result));
    Ok(())
}

#[inline(never)]
fn negate_on_stack(
    stack: &mut Vec<StackValue>,
    locals: &LocalsMut<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<()> {
    let result = match pop_verified(stack, chunks) {
        RuntimeValue::Number(n) => RuntimeValue::Number(Number::new(-n.value())),
        other => call_builtin(
            negate_ident(),
            &[other],
            &current_self(locals, chunks),
            execution.env,
            execution.host_functions,
        )?,
    };
    stack.push(StackValue::Value(result));
    Ok(())
}

#[inline(never)]
fn update_local_const(
    op: BinaryOp,
    local: Slot,
    constant: &RuntimeValue,
    locals: &mut LocalsMut<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<()> {
    if op == BinaryOp::Add && add_to_local_in_place(locals, local, constant)? {
        return Ok(());
    }
    let value = eval_local_const_general(op, locals, local, constant, chunks, execution)?;
    locals.set(local, StackValue::Value(value));
    Ok(())
}

#[inline(never)]
fn dict_insert_from_stack(
    op: &OpCode,
    stack: &mut Vec<StackValue>,
    chunks: &Shared<Vec<Chunk>>,
    chunk: &Chunk,
    ip: usize,
) -> VmResult<()> {
    let value = pop_verified(stack, chunks);
    let key = match op {
        OpCode::DictInsertKey(key) => key.resolve().clone(),
        _ => match pop_verified(stack, chunks) {
            RuntimeValue::Symbol(key) => key.into(),
            RuntimeValue::String(key) => DictKey::from(key.as_str()),
            other => DictKey::from(other.to_string()),
        },
    };
    let dict = pop_verified(stack, chunks);
    stack.push(StackValue::Value(dict_insert(dict, key, value, chunk, ip)?));
    Ok(())
}

/// Copies `subject[key]` into `value_slot` and returns whether the key exists.
#[inline(never)]
fn dict_get_local(
    locals: &mut LocalsMut<'_>,
    subject: Slot,
    key: &Ident,
    value_slot: Slot,
    chunks: &Shared<Vec<Chunk>>,
) -> VmResult<bool> {
    let found = match local_runtime_value(locals, subject, chunks)? {
        RuntimeValue::Dict(map) => map.get(key).cloned(),
        _ => None,
    };
    let Some(value) = found else {
        return Ok(false);
    };
    locals.set(value_slot, StackValue::Value(value));
    Ok(true)
}

#[inline(never)]
fn interp_string_on_stack(
    parts: usize,
    stack_base: usize,
    stack: &mut Vec<StackValue>,
    chunks: &Shared<Vec<Chunk>>,
) -> VmResult<()> {
    let start = stack
        .len()
        .checked_sub(parts)
        .filter(|start| *start >= stack_base)
        .ok_or(VmError::Corrupt("stack underflow in InterpString"))?;
    let value = interp_string(&stack[start..], chunks);
    stack.truncate(start);
    stack.push(StackValue::Value(value));
    Ok(())
}

/// Runs `next`/`send`: `argc` 2 is `send(stream, value)`, 1 is `next(stream)`.
#[inline(never)]
fn resume_from_stack<const CHECK_TIMEOUT: bool>(
    argc: u8,
    stack: &mut Vec<StackValue>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> VmResult<()> {
    let resume_value = (argc == 2).then(|| pop_verified(stack, chunks));
    let handle = match pop_verified(stack, chunks) {
        RuntimeValue::Coroutine(handle) => handle,
        other => return Err(VmError::invalid_resume_target(argc == 2, &other)),
    };
    let result = coroutine::resume::<CHECK_TIMEOUT>(
        &handle,
        resume_value,
        execution,
        #[cfg(feature = "debugger")]
        debug,
    )?;
    stack.push(StackValue::Value(result));
    Ok(())
}

#[inline(always)]
fn self_call_argc(op: &OpCode) -> ArgCount {
    match op {
        OpCode::CallSelfExact0 => ArgCount::new(0),
        OpCode::CallSelfExact1 => ArgCount::new(1),
        OpCode::CallSelfExact2 => ArgCount::new(2),
        OpCode::CallSelfExact(argc) | OpCode::CallSelfImplicitSelf(argc) | OpCode::CallSelf(argc) => *argc,
        _ => unreachable!("not a self call"),
    }
}

/// Runs a call instruction that does not qualify for [`DirectCall`]. Returns `None` when the
/// result is already on the stack.
#[inline(never)]
fn general_call_from_stack<const CHECK_TIMEOUT: bool>(
    op: &OpCode,
    stack: &mut Vec<StackValue>,
    call_site: CallSite<'_>,
    current: SelfClosure<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> VmResult<Option<FrameOutcome>> {
    let (chunk, ip) = (call_site.chunk, call_site.ip);
    let mut tail_position = false;
    let (callee, argc) = match op {
        OpCode::CallStatic(chunk_index, argc) => {
            let frame = call_static_chunk_from_stack(*chunk_index, *argc, stack, call_site, chunks, execution)?;
            if chunks[chunk_index.index()].is_generator {
                stack.push(generator_coroutine(frame, chunks, &execution.token_arena));
                return Ok(None);
            }
            return Ok(Some(FrameOutcome::Enter(frame)));
        }
        OpCode::CallStaticExact(chunk_index, argc) | OpCode::CallStaticImplicitSelf(chunk_index, argc) => {
            let call = KnownFixedChunkCall {
                chunk_index: *chunk_index,
                upvalues: None,
                argc: *argc,
                uses_implicit_self: matches!(op, OpCode::CallStaticImplicitSelf(..)),
                remove_callee: false,
            };
            let frame = call_known_fixed_chunk_from_stack(call, stack, call_site, chunks, execution)?;
            return Ok(Some(FrameOutcome::Enter(frame)));
        }
        OpCode::CallSelfExact0
        | OpCode::CallSelfExact1
        | OpCode::CallSelfExact2
        | OpCode::CallSelfExact(_)
        | OpCode::CallSelfImplicitSelf(_) => {
            let call = KnownFixedChunkCall {
                chunk_index: current.chunk_index,
                upvalues: current.upvalues.clone(),
                argc: self_call_argc(op),
                uses_implicit_self: matches!(op, OpCode::CallSelfImplicitSelf(..)),
                remove_callee: false,
            };
            let frame = call_known_fixed_chunk_from_stack(call, stack, call_site, chunks, execution)?;
            return Ok(Some(tail_call_outcome(chunk, ip, frame)));
        }
        OpCode::CallSelf(argc) if chunk.param_shape.fixed_required_arity().is_some() => {
            let upvalues = current.upvalues.clone();
            let step = call_self_chunk_from_stack(
                current.chunk_index,
                upvalues,
                *argc,
                stack,
                call_site,
                chunks,
                execution,
            )?;
            return Ok(match step {
                CallStep::Enter(frame) => Some(tail_call_outcome(chunk, ip, frame)),
                CallStep::Value(value) => {
                    stack.push(value);
                    None
                }
            });
        }
        OpCode::TryCatch(info) => {
            let frame = try_catch_from_stack(info, stack, call_site, chunks, execution)?;
            return Ok(Some(FrameOutcome::Enter(frame)));
        }
        // Defaults and variadics need the general binder. The closure is rebuilt from the
        // running frame rather than loaded from a defining cell that would cycle.
        OpCode::CallSelf(argc) => {
            tail_position = true;
            let closure = Closure {
                chunk_index: current.chunk_index,
                upvalues: current.upvalues.clone(),
            };
            (Some(StackValue::Closure(Shared::new(closure))), *argc)
        }
        OpCode::CallLocal(slot, argc) => (Some(call_site.locals.get(*slot)), *argc),
        OpCode::CallUpvalue(index, argc) => (Some(captured_callee(&current, *index)?), *argc),
        OpCode::CallUpvalueLocal { index, .. } => (Some(captured_callee(&current, *index)?), ArgCount::new(1)),
        OpCode::CallValue(argc) => (None, *argc),
        OpCode::MaybeAutoCall if accepts_auto_call(stack, chunks, execution) => (None, ArgCount::new(0)),
        OpCode::MaybeAutoCall => return Ok(None),
        _ => return Err(locate(chunk, ip, VmError::Corrupt("not a call instruction"))),
    };
    let frame = call_closure_from_stack::<CHECK_TIMEOUT>(
        callee,
        argc,
        stack,
        call_site,
        chunks,
        execution,
        #[cfg(feature = "debugger")]
        debug,
    )?;
    Ok(frame.map(|frame| {
        if tail_position {
            tail_call_outcome(chunk, ip, frame)
        } else {
            FrameOutcome::Enter(frame)
        }
    }))
}

fn captured_callee(current: &SelfClosure<'_>, index: UpvalueIdx) -> VmResult<StackValue> {
    current
        .upvalues
        .as_ref()
        .and_then(|upvalues| upvalues.get(index.index()))
        .map(read_cell)
        .ok_or(VmError::Corrupt("upvalue index out of bounds"))
}

/// Whether the top operand accepts zero or one argument, so a pipeline value can call it.
fn accepts_auto_call(stack: &[StackValue], chunks: &Shared<Vec<Chunk>>, execution: &ExecutionContext<'_>) -> bool {
    match stack.last().expect("verified bytecode keeps an operand") {
        StackValue::Closure(closure) => chunks[closure.chunk_index.index()].param_shape.required <= 1,
        StackValue::Value(RuntimeValue::Closure(vc)) => {
            vc.chunks[vc.chunk_index.index()]
                .param_shape
                .required
                .saturating_sub(vc.bound_args.len())
                <= 1
        }
        StackValue::Value(RuntimeValue::NativeFunction(ident)) => builtin::get_builtin_functions(ident).map_or_else(
            || {
                let host_fn = execution.host_functions.get(ident);
                host_fn.is_some_and(|f| f.arity().is_none_or(|arity| arity <= 1))
            },
            |f| f.num_params.is_valid(0) || f.num_params.is_missing_one_params(0),
        ),
        StackValue::Value(RuntimeValue::CoroutineBuiltin(ResumeBuiltin::Next)) => true,
        _ => false,
    }
}

/// Calls a callee that does not qualify for [`DirectCall`]. `None` takes the callee from below
/// the arguments. Returns the frame to enter, or `None` when the result is already pushed.
fn call_closure_from_stack<const CHECK_TIMEOUT: bool>(
    callee: Option<StackValue>,
    argc: ArgCount,
    stack: &mut Vec<StackValue>,
    call_site: CallSite<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> VmResult<Option<Frame>> {
    let target = match &callee {
        Some(callee) => Some(callee),
        None => stack.iter().rev().nth(argc.index()),
    };
    if let Some(StackValue::Closure(closure)) = target {
        let chunk = &chunks[closure.chunk_index.index()];
        if chunk.param_shape.fixed_required_arity().is_some() && !chunk.is_generator {
            let closure = Shared::clone(closure);
            let call = FixedClosureCall {
                closure: &closure,
                argc,
                remove_callee: callee.is_none(),
            };
            return call_fixed_closure_from_stack(call, stack, call_site, chunks, execution).map(Some);
        }
    }
    if let Some(StackValue::Value(RuntimeValue::NativeFunction(ident))) = target
        && let Some(func) = builtin::get_builtin_functions(ident)
    {
        // Host functions have no builtin entry and take the general path.
        let ident = *ident;
        let args = pop_call_args(stack, argc, chunks);
        if callee.is_none() {
            stack.pop();
        }
        let result = call_native(func, &ident, args, call_site.locals, chunks, execution)
            .map_err(|e| locate(call_site.chunk, call_site.ip, e))?;
        stack.push(StackValue::Value(result));
        return Ok(None);
    }
    call_with_stack_args::<CHECK_TIMEOUT>(
        callee,
        argc,
        stack,
        call_site,
        chunks,
        execution,
        #[cfg(feature = "debugger")]
        debug,
    )
}

/// Standalone equivalent of the `pop_value!` macro, for the cold handlers below.
fn pop_value_from(
    stack: &mut Vec<StackValue>,
    chunks: &Shared<Vec<Chunk>>,
    chunk: &Chunk,
    ip: usize,
) -> VmResult<RuntimeValue> {
    let v = stack
        .pop()
        .ok_or_else(|| locate(chunk, ip, VmError::Corrupt("stack underflow")))?;
    Ok(into_runtime_value(v, chunks))
}

/// Rare array opcodes, kept out of `run_frame_slice`.
#[cold]
#[inline(never)]
fn array_misc_op(
    op: &OpCode,
    stack: &mut Vec<StackValue>,
    chunks: &Shared<Vec<Chunk>>,
    chunk: &Chunk,
    ip: usize,
) -> VmResult<()> {
    match op {
        OpCode::ArrayPush => {
            let elem = pop_value_from(stack, chunks, chunk, ip)?;
            let mut arr = pop_value_from(stack, chunks, chunk, ip)?;
            let RuntimeValue::Array(array) = &mut arr else {
                return Err(locate(chunk, ip, VmError::Corrupt("ArrayPush on a non-array")));
            };
            runtime_value::array_mut(array).push(elem);
            stack.push(StackValue::Value(arr));
        }
        OpCode::ToForeachIterable => {
            let v = pop_value_from(stack, chunks, chunk, ip)?;
            let normalized = match v {
                array @ RuntimeValue::Array(_) => array,
                RuntimeValue::String(s) => RuntimeValue::Array(Shared::new(
                    s.chars()
                        .map(|c| RuntimeValue::String(Shared::new(c.to_string())))
                        .collect(),
                )),
                other => {
                    return Err(locate(
                        chunk,
                        ip,
                        VmError::InvalidForeachTarget(other.to_string().into()),
                    ));
                }
            };
            stack.push(StackValue::Value(normalized));
        }
        OpCode::ArrayLen => {
            let v = pop_value_from(stack, chunks, chunk, ip)?;
            let RuntimeValue::Array(arr) = v else {
                return Err(locate(chunk, ip, VmError::Corrupt("ArrayLen on a non-array")));
            };
            stack.push(StackValue::Value(RuntimeValue::Number(Number::new(arr.len() as f64))));
        }
        OpCode::ArrayGetAt => {
            let idx = pop_value_from(stack, chunks, chunk, ip)?;
            let v = pop_value_from(stack, chunks, chunk, ip)?;
            let (RuntimeValue::Array(arr), RuntimeValue::Number(idx)) = (v, idx) else {
                return Err(locate(
                    chunk,
                    ip,
                    VmError::Corrupt("ArrayGetAt on a non-array/non-number"),
                ));
            };
            let elem = arr.get(idx.value() as usize).cloned().unwrap_or(RuntimeValue::None);
            stack.push(StackValue::Value(elem));
        }
        OpCode::ArraySliceFrom => {
            let idx = pop_value_from(stack, chunks, chunk, ip)?;
            let v = pop_value_from(stack, chunks, chunk, ip)?;
            let (RuntimeValue::Array(arr), RuntimeValue::Number(idx)) = (v, idx) else {
                return Err(locate(
                    chunk,
                    ip,
                    VmError::Corrupt("ArraySliceFrom on a non-array/non-number"),
                ));
            };
            let start = (idx.value() as usize).min(arr.len());
            stack.push(StackValue::Value(RuntimeValue::Array(Shared::new(
                arr[start..].to_vec(),
            ))));
        }
        _ => return Err(locate(chunk, ip, VmError::Corrupt("non-array opcode in array_misc_op"))),
    }
    Ok(())
}

#[inline(never)]
fn selector_op(
    op: &OpCode,
    stack: &mut Vec<StackValue>,
    chunks: &Shared<Vec<Chunk>>,
    chunk: &Chunk,
    ip: usize,
) -> VmResult<()> {
    match op {
        OpCode::TypeCheck(type_name) => {
            let value = pop_verified(stack, chunks);
            let matches = type_name.resolve_with(|name| type_check(&value, name));
            stack.push(StackValue::Value(RuntimeValue::Boolean(matches)));
        }
        OpCode::SelectorMatchKind(kind) => {
            let subject = pop_verified(stack, chunks);
            stack.push(StackValue::Value(eval_compact_selector_expr(
                &subject,
                kind.as_selector(),
            )));
        }
        OpCode::SelectorMatchHeading(level) => {
            let subject = pop_verified(stack, chunks);
            let selector = Selector::Heading((*level != 0).then_some(*level));
            stack.push(StackValue::Value(eval_compact_selector_expr(&subject, selector)));
        }
        OpCode::SelectorMatch(selector) => {
            let subject = pop_value_from(stack, chunks, chunk, ip)?;
            stack.push(StackValue::Value(eval_selector_expr(&subject, selector)));
        }
        OpCode::SelectorMatchWithArgs(payload) => {
            let (selector, argc) = payload.as_ref();
            // Selector arguments are usually one or two values. `Args` keeps those inline,
            // avoiding a heap allocation for every parameterized selector evaluation.
            let mut args = Args::with_capacity(argc.index());
            for _ in 0..usize::from(*argc) {
                args.push(pop_value_from(stack, chunks, chunk, ip)?);
            }
            args.reverse();
            let subject = pop_value_from(stack, chunks, chunk, ip)?;
            stack.push(StackValue::Value(eval_selector_expr_with_args(
                &subject, selector, &args,
            )));
        }
        _ => {
            return Err(locate(
                chunk,
                ip,
                VmError::Corrupt("non-selector opcode in selector_op"),
            ));
        }
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn get_external_global(ident: Ident, chunk: &Chunk, ip: usize, env: &VmEnv) -> VmResult<RuntimeValue> {
    env.get(ident)
        .ok_or_else(|| locate(chunk, ip, VmError::UndefinedGlobal(ident.to_string().into())))
}

fn interp_string(parts: &[StackValue], chunks: &Shared<Vec<Chunk>>) -> RuntimeValue {
    use std::fmt::Write;
    let capacity = parts
        .iter()
        .map(|part| match part {
            StackValue::Value(RuntimeValue::String(value)) => value.len(),
            _ => 32,
        })
        .sum();
    let mut result = String::with_capacity(capacity);
    for part in parts.iter() {
        match part {
            // Skips the Display/Formatter machinery for the most common part shape (a
            // literal text fragment between `${...}`s).
            StackValue::Value(RuntimeValue::String(s)) => result.push_str(s),
            StackValue::Value(value) => {
                let _ = write!(result, "{value}");
            }
            StackValue::Closure(closure) => {
                let value = into_runtime_value(StackValue::Closure(Shared::clone(closure)), chunks);
                let _ = write!(result, "{value}");
            }
            StackValue::WeakCoroutine(_) | StackValue::NestedWeakCoroutine(_) => {
                let value = into_runtime_value(part.upgraded(), chunks);
                let _ = write!(result, "{value}");
            }
        }
    }
    RuntimeValue::String(result.into())
}

fn binary_op_from_opcode(op: &OpCode) -> Option<BinaryOp> {
    match op {
        OpCode::Add => Some(BinaryOp::Add),
        OpCode::Sub => Some(BinaryOp::Sub),
        OpCode::Mul => Some(BinaryOp::Mul),
        OpCode::Div => Some(BinaryOp::Div),
        OpCode::Mod => Some(BinaryOp::Mod),
        OpCode::Eq => Some(BinaryOp::Eq),
        OpCode::Ne => Some(BinaryOp::Ne),
        OpCode::Lt => Some(BinaryOp::Lt),
        OpCode::Le => Some(BinaryOp::Le),
        OpCode::Gt => Some(BinaryOp::Gt),
        OpCode::Ge => Some(BinaryOp::Ge),
        _ => None,
    }
}

fn local_runtime_value(locals: &LocalsMut<'_>, slot: Slot, chunks: &Shared<Vec<Chunk>>) -> VmResult<RuntimeValue> {
    let value = locals.get(slot);
    Ok(into_runtime_value(value, chunks))
}

#[inline(always)]
fn is_comparison(op: BinaryOp) -> bool {
    matches!(
        op,
        BinaryOp::Eq | BinaryOp::Ne | BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge
    )
}

#[inline(always)]
fn can_take_for_add(op: BinaryOp, locals: &LocalsMut<'_>, slot: Slot, chunk_index: ChunkIdx) -> bool {
    // Entry chunk locals can be read after the program finishes.
    op == BinaryOp::Add
        && chunk_index != ChunkIdx::ENTRY
        && slot != Slot::SELF
        && locals.direct_runtime_value(slot).is_some_and(builtin::can_add_in_place)
}

#[inline(never)]
fn add_local_to_taken_local(
    locals: &mut LocalsMut<'_>,
    left: Slot,
    right: Slot,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<RuntimeValue> {
    // Read before the take, for `a + a`.
    let rhs = local_runtime_value(locals, right, chunks)?;
    add_to_taken_local(locals, left, rhs, chunks, execution)
}

#[inline(never)]
fn add_to_taken_local(
    locals: &mut LocalsMut<'_>,
    slot: Slot,
    rhs: RuntimeValue,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<RuntimeValue> {
    let lhs = locals
        .direct_runtime_value_mut(slot)
        .map(std::mem::take)
        .ok_or(VmError::Corrupt("returning add on an indirect local"))?;
    binop(
        BinaryOp::Add,
        lhs,
        rhs,
        locals,
        chunks,
        execution.env,
        execution.host_functions,
    )
}

#[inline(always)]
fn eval_local_local_binary_op(
    op: BinaryOp,
    locals: &LocalsMut<'_>,
    left: Slot,
    right: Slot,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<RuntimeValue> {
    let direct = locals
        .direct_runtime_value(left)
        .zip(locals.direct_runtime_value(right));
    if let Some((left, right)) = direct {
        if let (RuntimeValue::Number(left), RuntimeValue::Number(right)) = (left, right) {
            return eval_number_binary_op(op, *left, *right);
        }
        if is_comparison(op) {
            return Ok(cmp_op(op, left, right));
        }
    }

    eval_local_local_general(op, locals, left, right, chunks, execution)
}

#[inline(never)]
fn eval_local_local_general(
    op: BinaryOp,
    locals: &LocalsMut<'_>,
    left: Slot,
    right: Slot,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<RuntimeValue> {
    let left = local_runtime_value(locals, left, chunks)?;
    let right = local_runtime_value(locals, right, chunks)?;
    eval_binary_op(op, left, right, locals, chunks, execution.env, execution.host_functions)
}

#[inline(always)]
fn eval_local_const_binary_op(
    op: BinaryOp,
    locals: &LocalsMut<'_>,
    local: Slot,
    chunk: &Chunk,
    constant: ConstIdx,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<RuntimeValue> {
    let constant_value = &chunk.constants[constant.index()];
    if let Some(local_value) = locals.direct_runtime_value(local) {
        if let (RuntimeValue::Number(left), RuntimeValue::Number(right)) = (local_value, constant_value) {
            return eval_number_binary_op(op, *left, *right);
        }
        if is_comparison(op) {
            return Ok(cmp_op(op, local_value, constant_value));
        }
    }

    eval_local_const_general(op, locals, local, constant_value, chunks, execution)
}

#[inline(never)]
fn eval_local_const_general(
    op: BinaryOp,
    locals: &LocalsMut<'_>,
    local: Slot,
    constant_value: &RuntimeValue,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<RuntimeValue> {
    let local_value = local_runtime_value(locals, local, chunks)?;
    eval_binary_op(
        op,
        local_value,
        constant_value.clone(),
        locals,
        chunks,
        execution.env,
        execution.host_functions,
    )
}

fn eval_binary_op(
    op: BinaryOp,
    a: RuntimeValue,
    b: RuntimeValue,
    locals: &LocalsMut<'_>,
    chunks: &Shared<Vec<Chunk>>,
    env: &VmEnv,
    host_functions: &HostFunctions,
) -> VmResult<RuntimeValue> {
    if is_comparison(op) {
        return Ok(cmp_op(op, &a, &b));
    }
    binop(op, a, b, locals, chunks, env, host_functions)
}

#[inline(always)]
fn eval_local_number_const_binary_op(
    op: BinaryOp,
    locals: &LocalsMut<'_>,
    local: Slot,
    constant: i32,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<RuntimeValue> {
    let constant = Number::new(constant as f64);
    if let Some(RuntimeValue::Number(value)) = locals.direct_runtime_value(local) {
        return eval_number_binary_op(op, *value, constant);
    }

    eval_local_const_general(op, locals, local, &RuntimeValue::Number(constant), chunks, execution)
}

#[inline(always)]
pub(super) fn number_arithmetic(op: BinaryOp, left: Number, right: Number) -> Option<Number> {
    match op {
        BinaryOp::Add => Some(left + right),
        BinaryOp::Sub => Some(left - right),
        BinaryOp::Mul => Some(left * right),
        BinaryOp::Div if !right.is_zero() => Some(left / right),
        BinaryOp::Mod if !right.is_zero() => Some(left % right),
        _ => None,
    }
}

#[inline(never)]
fn get_on_stack(stack: &mut Vec<StackValue>) -> Result<bool, builtin::Error> {
    let [.., StackValue::Value(_), StackValue::Value(_)] = stack.as_slice() else {
        return Ok(false);
    };
    let Some(StackValue::Value(key)) = stack.pop() else {
        return Ok(false);
    };
    if let Some(StackValue::Value(target)) = stack.last_mut() {
        *target = builtin::get_value(target, &key)?;
    }
    Ok(true)
}

#[cold]
#[inline(never)]
fn index_slow(
    target: RuntimeValue,
    key: RuntimeValue,
    self_value: &RuntimeValue,
    execution: &ExecutionContext<'_>,
) -> VmResult<RuntimeValue> {
    let mut args = Args::new();
    args.push(target);
    args.push(key);

    call_builtin_args(&GET_IDENT, args, self_value, execution.env, execution.host_functions)
}

#[inline(always)]
fn update_number_local(locals: &mut LocalsMut<'_>, op: BinaryOp, local: Slot, value: Slot) -> bool {
    let Some(&RuntimeValue::Number(rhs)) = locals.direct_runtime_value(value) else {
        return false;
    };
    let Some(number) = locals.direct_number_mut(local) else {
        return false;
    };
    let Some(result) = number_arithmetic(op, *number, rhs) else {
        return false;
    };
    *number = result;
    true
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn update_local_local(
    op: BinaryOp,
    local: Slot,
    value: Slot,
    locals: &mut LocalsMut<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
    chunk: &Chunk,
    ip: usize,
) -> VmResult<()> {
    let b = local_runtime_value(locals, value, chunks)?;
    if op == BinaryOp::Add
        && (append_to_string_local(locals, local, &b)
            || add_to_local_in_place(locals, local, &b).map_err(|e| locate(chunk, ip, e))?)
    {
        return Ok(());
    }
    let a = local_runtime_value(locals, local, chunks)?;
    let result = eval_binary_op(op, a, b, locals, chunks, execution.env, execution.host_functions)
        .map_err(|e| locate(chunk, ip, e))?;
    locals.set(local, StackValue::Value(result));
    Ok(())
}

#[inline(never)]
fn array_len_local(
    slot: Slot,
    locals: &LocalsMut<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<RuntimeValue> {
    if let Some(RuntimeValue::Array(array)) = locals.direct_runtime_value(slot) {
        return Ok(RuntimeValue::Number(Number::new(array.len() as f64)));
    }
    let value = local_runtime_value(locals, slot, chunks)?;
    call_builtin(
        &LEN_IDENT,
        &[value],
        &current_self(locals, chunks),
        execution.env,
        execution.host_functions,
    )
}

#[inline(never)]
fn array_get_local_at(
    array_slot: Slot,
    index_slot: Slot,
    locals: &LocalsMut<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<RuntimeValue> {
    // Reads in place, without cloning the operands into a builtin call.
    match (
        locals.direct_runtime_value(array_slot),
        locals.direct_runtime_value(index_slot),
    ) {
        (Some(RuntimeValue::Array(array)), Some(RuntimeValue::Number(index))) => {
            return Ok(resolve_index(*index, array.len())
                .and_then(|i| array.get(i))
                .cloned()
                .unwrap_or(RuntimeValue::None));
        }
        (Some(RuntimeValue::Dict(map)), Some(RuntimeValue::String(key))) => {
            return Ok(map.get(key.as_str()).cloned().unwrap_or(RuntimeValue::None));
        }
        (Some(RuntimeValue::Dict(map)), Some(RuntimeValue::Symbol(key))) => {
            return Ok(map.get(key).cloned().unwrap_or(RuntimeValue::None));
        }
        _ => {}
    }
    let array = local_runtime_value(locals, array_slot, chunks)?;
    let index = local_runtime_value(locals, index_slot, chunks)?;
    call_builtin(
        &GET_IDENT,
        &[array, index],
        &current_self(locals, chunks),
        execution.env,
        execution.host_functions,
    )
}

#[inline(always)]
fn number_binop_on_stack(stack: &mut Vec<StackValue>, op: BinaryOp) -> bool {
    let [
        ..,
        StackValue::Value(RuntimeValue::Number(left)),
        StackValue::Value(RuntimeValue::Number(right)),
    ] = stack.as_slice()
    else {
        return false;
    };
    let result = match number_arithmetic(op, *left, *right) {
        Some(number) => RuntimeValue::Number(number),
        None => match compare_numbers(op, *left, *right) {
            Some(truth) => RuntimeValue::Boolean(truth),
            None => return false,
        },
    };
    std::mem::forget(stack.pop());
    if let Some(slot) = stack.last_mut() {
        std::mem::forget(std::mem::replace(slot, StackValue::Value(result)));
    }
    true
}

#[inline(always)]
pub(super) fn compare_numbers(op: BinaryOp, left: Number, right: Number) -> Option<bool> {
    match op {
        BinaryOp::Eq => Some(left == right),
        BinaryOp::Ne => Some(left != right),
        BinaryOp::Lt => Some(left < right),
        BinaryOp::Le => Some(left <= right),
        BinaryOp::Gt => Some(left > right),
        BinaryOp::Ge => Some(left >= right),
        _ => None,
    }
}

#[inline(always)]
fn eval_number_binary_op(op: BinaryOp, left: Number, right: Number) -> VmResult<RuntimeValue> {
    let value = match op {
        BinaryOp::Add => RuntimeValue::Number(left + right),
        BinaryOp::Sub => RuntimeValue::Number(left - right),
        BinaryOp::Mul => RuntimeValue::Number(left * right),
        BinaryOp::Div => {
            if right.is_zero() {
                return Err(VmError::ZeroDivision);
            }
            RuntimeValue::Number(left / right)
        }
        BinaryOp::Mod => {
            if right.is_zero() {
                return Err(VmError::ZeroDivision);
            }
            RuntimeValue::Number(left % right)
        }
        BinaryOp::Eq => RuntimeValue::Boolean(left == right),
        BinaryOp::Ne => RuntimeValue::Boolean(left != right),
        BinaryOp::Lt => RuntimeValue::Boolean(left < right),
        BinaryOp::Le => RuntimeValue::Boolean(left <= right),
        BinaryOp::Gt => RuntimeValue::Boolean(left > right),
        BinaryOp::Ge => RuntimeValue::Boolean(left >= right),
    };
    Ok(value)
}

fn binop(
    op: BinaryOp,
    mut a: RuntimeValue,
    b: RuntimeValue,
    locals: &LocalsMut<'_>,
    chunks: &Shared<Vec<Chunk>>,
    env: &VmEnv,
    host_functions: &HostFunctions,
) -> VmResult<RuntimeValue> {
    if let (RuntimeValue::Number(n1), RuntimeValue::Number(n2)) = (&a, &b) {
        return eval_number_binary_op(op, *n1, *n2);
    }

    if op == BinaryOp::Add
        && builtin::can_add_in_place(&a)
        && builtin::add_in_place(&mut a, &b).map_err(VmError::from)?
    {
        return Ok(a);
    }

    let ident = match op {
        BinaryOp::Add => &ADD_IDENT,
        BinaryOp::Sub => &SUB_IDENT,
        BinaryOp::Mul => &MUL_IDENT,
        BinaryOp::Div => &DIV_IDENT,
        BinaryOp::Mod => &MOD_IDENT,
        _ => return Err(VmError::Corrupt("non-arithmetic opcode in binop")),
    };
    call_builtin(ident, &[a, b], &borrow_self(locals, chunks), env, host_functions)
}

#[inline(always)]
fn cmp_op(op: BinaryOp, left: &RuntimeValue, right: &RuntimeValue) -> RuntimeValue {
    RuntimeValue::Boolean(match op {
        BinaryOp::Eq => left == right,
        BinaryOp::Ne => left != right,
        BinaryOp::Lt => left < right,
        BinaryOp::Le => left <= right,
        BinaryOp::Gt => left > right,
        BinaryOp::Ge => left >= right,
        _ => false,
    })
}
