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
    CallSite, CallStep, ExactCallTarget, FixedClosureCall, KnownFixedChunkCall, SelfClosure, apply_pending,
    call_builtin, call_builtin_args, call_exact_fixed_chunk_0, call_exact_fixed_chunk_1, call_exact_fixed_chunk_2,
    call_fixed_closure_from_local, call_fixed_closure_from_stack, call_known_fixed_chunk_from_stack,
    call_self_chunk_from_stack, call_stack_value, call_static_chunk_from_stack, call_with_stack_args,
    call_with_stack_args_inline, capture_upvalues, frame_or_coroutine, generator_coroutine, negate_ident,
};
use self::selectors::{eval_compact_selector_expr, eval_selector_expr, eval_selector_expr_with_args, type_check};
#[cfg(debug_assertions)]
use super::bytecode::stack_effect;
use super::bytecode::{BinaryOp, Chunk, OpCode, PathOp, SELF_SLOT, TryCatchInfo};
use super::compiler::CompiledProgram;
use super::value::ClosureValue;
use super::value::{
    Cell, Closure, Locals, StackValue, add_number_to_cell, add_path_in_cell, add_to_cell_in_place, path_exists_in_cell,
    read_cell, resolve_weak_coroutines, set_index_in_cell, set_path_in_cell, write_cell,
};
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
pub(crate) type CaptureSlot = (Ident, u16);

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
                .map(|slot| (*name, slot as u16))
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
    #[cfg(feature = "debugger")]
    let mut debug = DebugRuntime {
        hook: None,
        call_stack: Vec::new(),
        current_node: None,
    };
    run_impl_with_env(
        compiled,
        input,
        options,
        env,
        pools,
        #[cfg(feature = "debugger")]
        &mut debug,
    )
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
    run_impl_with_env(
        compiled,
        input,
        options,
        &env,
        pools,
        #[cfg(feature = "debugger")]
        debug,
    )
}

fn run_impl_with_env(
    compiled: &CompiledProgram,
    input: RuntimeValue,
    options: RunOptions<'_>,
    env: &VmEnv,
    pools: ExecutionPools,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> (VmResult<RuntimeValue>, ExecutionPools) {
    run_impl_with_bindings(
        compiled,
        input,
        &[],
        options,
        env,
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
    locals.set(SELF_SLOT, StackValue::Value(input));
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
        locals.set(slot as u16 + 1, StackValue::Value(value));
    }
    let mut execution = ExecutionContext {
        env,
        token_arena: Shared::clone(&env.token_arena),
        limits: &mut limits,
        host_functions: options.host_functions,
        capture_stack_trace: options.capture_stack_trace,
    };
    let result = run_chunk(
        0,
        &compiled.chunks,
        locals,
        &mut execution,
        #[cfg(feature = "debugger")]
        debug,
    )
    .map(|result| into_runtime_value(result, &compiled.chunks));
    (result, limits.into_pools())
}

/// Like [`run_impl_with_bindings`], but captures precomputed local slots' final values. Bypasses
/// `run_chunk`'s pooling wrapper to keep `locals` readable.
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
    locals.set(SELF_SLOT, StackValue::Value(input));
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
        locals.set(slot as u16 + 1, StackValue::Value(value));
    }

    let mut execution = ExecutionContext {
        env,
        token_arena: Shared::clone(&env.token_arena),
        limits: &mut limits,
        host_functions: options.host_functions,
        capture_stack_trace: options.capture_stack_trace,
    };
    let initial = Frame::new(0, None, locals, None, reusable_locals, Continuation::Push);
    let (raw_result, locals) = run_frames(
        initial,
        chunks,
        &mut execution,
        #[cfg(feature = "debugger")]
        debug,
    );
    let captured = capture_slots
        .iter()
        .filter_map(|(name, slot)| {
            locals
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

/// Appends `rhs` to a directly stored string local in place.
#[inline(always)]
fn append_to_string_local(locals: &mut Locals, local: u16, rhs: &RuntimeValue) -> bool {
    let Some(RuntimeValue::String(target)) = locals.direct_runtime_value_mut(local) else {
        return false;
    };
    match rhs {
        RuntimeValue::String(suffix) => runtime_value::string_mut(target).push_str(suffix),
        RuntimeValue::Number(n) => runtime_value::string_mut(target).push_str(&n.to_string()),
        _ => return false,
    }
    true
}

/// Applies `local + rhs` to a directly stored string or array local in place.
///
/// Kept out of line and off the numeric update paths, which only reach it after their own fast
/// paths decline.
#[inline(never)]
fn add_to_local_in_place(locals: &mut Locals, local: u16, rhs: &RuntimeValue) -> VmResult<bool> {
    if let Some(cell) = locals.captured_cell(local) {
        if let RuntimeValue::Number(number) = rhs
            && add_number_to_cell(cell, *number)
        {
            return Ok(true);
        }
        return add_to_cell_in_place(cell, rhs).map_err(VmError::from);
    }
    match locals.direct_runtime_value_mut(local) {
        Some(target @ (RuntimeValue::String(_) | RuntimeValue::Array(_))) => {
            builtin::add_in_place(target, rhs).map_err(VmError::from)
        }
        _ => Ok(false),
    }
}

/// Runs `SetIndexLocal`: `local[key] = value`, in place when the local is stored directly.
///
/// Kept out of line so the dispatch loop does not carry this cold-ish body.
#[inline(never)]
fn set_index_local(
    locals: &mut Locals,
    slot: u16,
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

/// Runs `SetIndexUpvalue`: `upvalue[key] = value`, in place when the variable is a dict or array.
#[inline(never)]
fn set_index_upvalue(cell: &Cell, stack: &mut Vec<StackValue>, chunks: &Shared<Vec<Chunk>>) -> VmResult<()> {
    let mut value = into_runtime_value(stack.pop().expect("verified bytecode keeps an operand"), chunks);
    let key = into_runtime_value(stack.pop().expect("verified bytecode keeps an operand"), chunks);
    if set_index_in_cell(cell, &key, &mut value).map_err(VmError::from)? {
        return Ok(());
    }
    // The cell may hold a sanitized self-reference form that only `read_cell` upgrades.
    let mut target = into_runtime_value(read_cell(cell), chunks);
    if !builtin::set_in_place(&mut target, &key, &mut value).map_err(VmError::from)? {
        return Err(builtin::Error::InvalidTypes(builtins::SET.to_string(), vec![target, key, value]).into());
    }
    write_cell(cell, StackValue::Value(target));
    Ok(())
}

/// Pops the operand and the `depth` keys pushed before it.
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

/// Runs `CheckPathLocal`: reads `local[k1]...[kn]` for its error only.
#[inline(never)]
fn check_path_local(
    stack: &[StackValue],
    locals: &Locals,
    slot: u16,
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

/// Runs `GetLocalBelow`: pushes the local below the top `below` stack values.
#[inline(never)]
fn get_local_below(stack: &mut Vec<StackValue>, locals: &mut Locals, slot: u16, below: u8, take: bool) {
    let value = if take { locals.take(slot) } else { locals.get(slot) };
    let at = stack.len() - below as usize;
    stack.insert(at, value);
}

/// Runs `SetIndexUpvalue` or `PathUpvalue`, so the dispatch loop carries a single arm for both.
#[inline(never)]
fn upvalue_update(
    stack: &mut Vec<StackValue>,
    upvalues: &[Cell],
    opcode: &OpCode,
    locals: &mut Locals,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<()> {
    match *opcode {
        OpCode::SetIndexUpvalue(index) => set_index_upvalue(&upvalues[index as usize], stack, chunks),
        OpCode::PathUpvalue { index, depth, op } => {
            path_upvalue(stack, &upvalues[index as usize], depth, op, locals, chunks, execution)
        }
        _ => Err(VmError::Corrupt("non-upvalue-update opcode in upvalue_update")),
    }
}

/// Runs `PathUpvalue`: a path check, store or add on a variable of an enclosing function.
#[inline(never)]
fn path_upvalue(
    stack: &mut Vec<StackValue>,
    cell: &Cell,
    depth: u8,
    op: PathOp,
    locals: &mut Locals,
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

/// `cell[k1]...[kn] = value`, in place when the cell holds a plain value.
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
    locals: &mut Locals,
    slot: u16,
    depth: u8,
    chunks: &Shared<Vec<Chunk>>,
) -> VmResult<()> {
    let (value, keys) = pop_path_operands(stack, depth, chunks);
    set_path_local(locals, slot, &keys, value, chunks)
}

#[inline(never)]
fn add_assign_path_from_stack(
    stack: &mut Vec<StackValue>,
    locals: &mut Locals,
    slot: u16,
    depth: u8,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<()> {
    let (rhs, keys) = pop_path_operands(stack, depth, chunks);
    add_assign_path_local(locals, slot, &keys, rhs, chunks, execution)
}

/// Runs `SetPathLocal`: `local[k1]...[kn] = value`, in place when the local is stored directly.
#[inline(never)]
fn set_path_local(
    locals: &mut Locals,
    slot: u16,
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

/// Runs `AddAssignPathLocal`: `local[k1]...[kn] = local[k1]...[kn] + rhs`, appending to the
/// element in place when it is a string or array reached through existing entries.
#[inline(never)]
fn add_assign_path_local(
    locals: &mut Locals,
    slot: u16,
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

/// Runs `AddAssignLocal` for everything but a number added to a directly stored number:
/// `local = local + rhs`, in place when the local is a directly stored string or array.
#[inline(never)]
fn add_assign_local(
    locals: &mut Locals,
    slot: u16,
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

/// Runs `AddAssignUpvalue`: `upvalue = upvalue + rhs`, in place when the variable is a string or
/// array.
#[inline(never)]
fn add_assign_upvalue(
    cell: &Cell,
    rhs: RuntimeValue,
    locals: &mut Locals,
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

fn current_self(locals: &Locals, chunks: &Shared<Vec<Chunk>>) -> RuntimeValue {
    into_runtime_value(locals.get(SELF_SLOT), chunks)
}

#[inline(always)]
fn borrow_self<'a>(locals: &'a Locals, chunks: &Shared<Vec<Chunk>>) -> std::borrow::Cow<'a, RuntimeValue> {
    locals.direct_runtime_value(SELF_SLOT).map_or_else(
        || std::borrow::Cow::Owned(current_self(locals, chunks)),
        std::borrow::Cow::Borrowed,
    )
}

#[cfg(feature = "debugger")]
fn debug_bindings(
    chunk: &Chunk,
    locals: &Locals,
    upvalues: &[Cell],
    chunks: &Shared<Vec<Chunk>>,
) -> Option<DebugBindings> {
    let mut bindings = Vec::with_capacity(chunk.debug_symbols.bindings().len());
    let mut local_slots = Vec::new();
    let mut upvalue_slots = Vec::new();
    for (name, slot) in chunk.debug_symbols.bindings() {
        let value = match slot {
            DebugSlot::Local(slot) => locals.get_checked(*slot),
            DebugSlot::Upvalue(slot) => upvalues.get(*slot as usize).map(read_cell),
        }?;
        let binding = (*name, into_runtime_value(value, chunks));
        match slot {
            DebugSlot::Local(slot) => {
                local_slots.push(VmDebugBinding::new(*name, *slot, binding.1.clone()));
            }
            DebugSlot::Upvalue(slot) => {
                upvalue_slots.push(VmDebugBinding::new(*name, *slot, binding.1.clone()));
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
fn apply_debug_updates(frame: &VmDebugFrame, locals: &mut Locals, upvalues: &[Cell]) {
    for update in frame.take_pending_updates() {
        if update.is_upvalue {
            if let Some(cell) = upvalues.get(update.slot as usize) {
                write_cell(cell, StackValue::Value(update.value));
            }
        } else if (update.slot as usize) < locals.len() {
            locals.set(update.slot, StackValue::Value(update.value));
        }
    }
}

/// For callers that don't need the bottom frame's `Locals` back afterward.
fn run_chunk(
    chunk_index: u16,
    chunks: &Shared<Vec<Chunk>>,
    locals: Locals,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> VmResult<StackValue> {
    let reusable_locals = !chunks[chunk_index as usize].captures_local_slots();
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
    Complete(StackValue),
    /// `OpCode::Yield`. Unlike `Complete`, nothing is popped; frames are left as-is for the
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

/// The trampoline: an explicit `Vec<Frame>` replaces Rust's own call stack, so mq call depth is
/// decoupled from Rust stack depth. Returns the bottom frame's `Locals` unrecycled.
fn run_frames(
    initial: Frame,
    root_chunks: &Shared<Vec<Chunk>>,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> (VmResult<StackValue>, Locals) {
    let mut operand_stack = execution.limits.take_stack();
    let mut frames = execution.limits.take_frame_stack();
    let result = if execution.limits.has_deadline() {
        drive_initial_frame::<true>(
            initial,
            root_chunks,
            &mut frames,
            &mut operand_stack,
            execution,
            #[cfg(feature = "debugger")]
            debug,
        )
    } else {
        drive_initial_frame::<false>(
            initial,
            root_chunks,
            &mut frames,
            &mut operand_stack,
            execution,
            #[cfg(feature = "debugger")]
            debug,
        )
    };
    execution.limits.recycle_frame_stack(frames);
    execution.limits.recycle_stack(operand_stack);
    result
}

/// Pushes `initial` and drives it to completion. A generator call constructs a
/// `RuntimeValue::Coroutine` instead of entering the generator's frame, so top-level evaluation
/// never observes `DriveOutcome::Suspended`; only `OpCode::Resume`'s direct `drive_frames` call
/// does.
fn drive_initial_frame<const CHECK_TIMEOUT: bool>(
    initial: Frame,
    root_chunks: &Shared<Vec<Chunk>>,
    frames: &mut Vec<Frame>,
    operand_stack: &mut Vec<StackValue>,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> (VmResult<StackValue>, Locals) {
    frames.push(initial);
    match drive_frames::<CHECK_TIMEOUT>(
        root_chunks,
        frames,
        operand_stack,
        execution,
        #[cfg(feature = "debugger")]
        debug,
    ) {
        DriveOutcome::Completed(value, locals) => (Ok(value), locals),
        DriveOutcome::Suspended(_) => yield_outside_generator(
            frames,
            execution,
            #[cfg(feature = "debugger")]
            debug,
        ),
        DriveOutcome::Failed(e, locals) => (Err(e), locals),
    }
}

/// Only a corrupted `.mqc` file yields at the top level.
#[cold]
#[inline(never)]
fn yield_outside_generator(
    frames: &mut Vec<Frame>,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> (VmResult<StackValue>, Locals) {
    while frames.len() > 1 {
        execution.limits.pop_frame(
            frames,
            #[cfg(feature = "debugger")]
            debug,
        );
    }
    let locals = frames.pop().map_or_else(|| Locals::flat(0), |finished| finished.locals);
    (Err(VmError::Corrupt("yield outside a generator")), locals)
}

/// Shared by `drive_initial_frame` (seeds a single fresh frame) and `OpCode::Resume` (restores a
/// coroutine's saved, possibly multi-frame, stack).
fn drive_frames<const CHECK_TIMEOUT: bool>(
    root_chunks: &Shared<Vec<Chunk>>,
    frames: &mut Vec<Frame>,
    operand_stack: &mut Vec<StackValue>,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> DriveOutcome {
    'frames: loop {
        let outcome = run_frame_slice::<CHECK_TIMEOUT>(
            frames,
            root_chunks,
            operand_stack,
            execution,
            #[cfg(feature = "debugger")]
            debug,
        );

        let value = match outcome {
            Ok(FrameSliceOutcome::TailEnter(mut new_frame)) => {
                let Some(caller) = frames.last() else {
                    break 'frames empty_frame_stack();
                };
                new_frame.stack_base = caller.stack_base;
                if let Err(e) = execution.limits.replace_top_frame(
                    frames,
                    new_frame,
                    #[cfg(feature = "debugger")]
                    debug,
                ) {
                    let e = locate_at_top(frames, root_chunks, e);
                    match unwind_frames(
                        e,
                        frames,
                        root_chunks,
                        operand_stack,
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
                let e = relocate_builtin_call_error(e, frames, root_chunks, &execution.token_arena);
                match unwind_frames(
                    e,
                    frames,
                    root_chunks,
                    operand_stack,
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
            break 'frames DriveOutcome::Completed(value, finished.locals);
        }
        let Some(continuation) = execution.limits.pop_frame(
            frames,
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
    locate(&chunks[caller.chunk_index as usize], caller.ip as usize, e)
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
        chunks[frame.chunk_index as usize].function_name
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

    locate(&chunks[caller.chunk_index as usize], caller.ip as usize, *inner)
}

/// Reports a non-function called inside the builtin module at the user code that passed it.
#[cold]
fn relocate_builtin_call_error(
    e: VmError,
    frames: &[Frame],
    root_chunks: &Shared<Vec<Chunk>>,
    token_arena: &crate::TokenArena,
) -> VmError {
    let VmError::Located(inner, token_id) = &e else {
        return e;
    };
    let VmError::NotCallable(actual) = &**inner else {
        return e;
    };
    let in_builtin = |token_id| crate::token_location(token_arena, token_id).1 == crate::Module::BUILTIN_MODULE_ID;
    if !in_builtin(*token_id) {
        return e;
    }

    for (at, caller) in frames.iter().enumerate().rev().skip(1) {
        let chunk = &caller.chunks.as_ref().unwrap_or(root_chunks)[caller.chunk_index as usize];
        let ip = caller.ip as usize;
        if chunk.token_at(ip.saturating_sub(1)).is_none_or(in_builtin) {
            continue;
        }
        let Some(function) = called_builtin(&frames[at + 1..], root_chunks) else {
            return e;
        };
        let actual = actual.clone();
        return locate(chunk, ip, VmError::NotCallableArgument { function, actual });
    }

    e
}

/// The builtin the user called, given the builtin frames above that call.
///
/// `None` if any frame runs code written in a builtin that is not among them, such as the closure
/// returned by `complement`: the non-function it calls was not an argument of this call.
fn called_builtin(frames: &[Frame], root_chunks: &Shared<Vec<Chunk>>) -> Option<Ident> {
    fn chunk<'a>(frame: &'a Frame, root_chunks: &'a [Chunk]) -> &'a Chunk {
        &frame.chunks.as_deref().map_or(root_chunks, Vec::as_slice)[frame.chunk_index as usize]
    }
    let is_running = |name| {
        frames
            .iter()
            .any(|frame| chunk(frame, root_chunks).function_name == Some(name))
    };

    frames
        .iter()
        .all(|frame| chunk(frame, root_chunks).owner_name.is_some_and(is_running))
        .then(|| chunk(frames.first()?, root_chunks).function_name)
        .flatten()
}

fn land_loop_flow(e: &VmError, flow: LoopFlow, frames: &mut [Frame]) -> Result<Option<bool>, (VmError, Locals)> {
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
        if let Some(value) = value {
            parent.locals.set(acc_slot, StackValue::Value(value));
            if let Some(slot) = flow.break_completed_iteration_slot {
                parent.locals.set(slot, StackValue::Value(RuntimeValue::Boolean(true)));
            }
        } else if let Some(slot) = flow.break_completed_iteration_slot
            && !matches!(parent.locals.get(slot), StackValue::Value(RuntimeValue::Boolean(true)))
        {
            parent.locals.set(acc_slot, StackValue::Value(RuntimeValue::None));
        }
    }
    parent.ip = (parent.ip as i64 + offset as i64) as u32;
    Ok(Some(true))
}

/// Pops frames until a `try` body catches `e` (`Ok(())`) or the stack empties (`Err`).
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
            return Err((e, finished.locals));
        }
        let Some(failed_stack_base) = frames.last().map(|frame| frame.stack_base as usize) else {
            return Err(empty_frame_stack_error());
        };
        let Some(continuation) = execution.limits.pop_frame(
            frames,
            #[cfg(feature = "debugger")]
            debug,
        ) else {
            return Err(empty_frame_stack_error());
        };
        // Discard partial operands the failed frame left above its own stack_base (e.g. an
        // in-progress array/dict literal), matching the truncation `run_frame_slice` does
        // on success so a catch frame, or the next frame up the chain, starts clean.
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
            DeferredContinuation::CatchBody(flow) => match land_loop_flow(&e, flow, frames)? {
                Some(true) => return Ok(()),
                Some(false) | None => continue,
            },
            DeferredContinuation::TryBody(body) => {
                let TryBody {
                    catch_closure,
                    has_binder,
                    flow,
                } = body;
                match land_loop_flow(&e, flow, frames)? {
                    Some(true) => return Ok(()),
                    Some(false) => continue,
                    None => {}
                }
                let Some(parent) = frames.last() else {
                    return Err(empty_frame_stack_error());
                };
                let catch_chunks = parent.chunks.as_ref().unwrap_or(root_chunks);
                let catch_chunk = &catch_chunks[catch_closure.chunk_index as usize];
                let mut catch_locals = execution
                    .limits
                    .take_locals(catch_chunk.local_count, catch_chunk.captured_local_slots());
                catch_locals.set(SELF_SLOT, parent.locals.get(SELF_SLOT));
                if has_binder {
                    catch_locals.set(1, StackValue::Value(error_dict(&e)));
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

/// Captures active frames for an uncaught-error trace.
#[cold]
fn capture_stack_trace(frames: &[Frame], root_chunks: &Shared<Vec<Chunk>>) -> Box<[StackTraceFrame]> {
    frames
        .iter()
        .rev()
        .map(|frame| {
            let chunks = frame.chunks.as_ref().unwrap_or(root_chunks);
            let chunk = &chunks[frame.chunk_index as usize];
            StackTraceFrame {
                function_name: chunk.function_name,
                token_id: chunk.token_at(frame.ip.saturating_sub(1) as usize),
            }
        })
        .collect()
}

// Keep the opcode loop separate from the trampoline's continuation and unwinding paths.
// Inlining it into `drive_frames` also merges their native stack frames and code footprint.
#[inline(never)]
fn run_frame_slice<const CHECK_TIMEOUT: bool>(
    frames: &mut Vec<Frame>,
    root_chunks: &Shared<Vec<Chunk>>,
    stack: &mut Vec<StackValue>,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut DebugRuntime<'_>,
) -> VmResult<FrameSliceOutcome> {
    loop {
        let frame = frames.last_mut().expect("the frame stack is never empty here");
        let chunks = frame.chunks.as_ref().unwrap_or(root_chunks);
        let chunk = &chunks[frame.chunk_index as usize];
        let locals = &mut frame.locals;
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
        // Most direct builtin calls have at most two arguments, which fit in `Args`' inline
        // storage. Construct those in evaluation order directly; larger calls retain the compact
        // generic pop-and-reverse path.
        macro_rules! pop_call_args {
            ($argc:expr) => {{
                match $argc {
                    0 => Args::new(),
                    1 => {
                        let mut args = Args::new();
                        args.push(pop_value!());
                        args
                    }
                    2 => {
                        let second = pop_value!();
                        let first = pop_value!();
                        let mut args = Args::new();
                        args.push(first);
                        args.push(second);
                        args
                    }
                    argc => {
                        let mut args = Args::with_capacity(argc as usize);
                        for _ in 0..argc {
                            args.push(pop_value!());
                        }
                        args.reverse();
                        args
                    }
                }
            }};
        }
        macro_rules! bail {
            ($e:expr) => {
                return Err(locate(chunk, ip, $e))
            };
        }
        macro_rules! call_upvalue {
        ($label:lifetime, $index:expr, $argc:expr) => {{
            let callee = read_cell(&upvalues[$index as usize]);
            if let StackValue::Closure(closure) = &callee
                && chunks[closure.chunk_index as usize]
                    .param_shape
                    .fixed_required_arity()
                    .is_some()
                && !chunks[closure.chunk_index as usize].is_generator
            {
                let new_frame = call_fixed_closure_from_stack(
                    FixedClosureCall {
                        closure,
                        argc: $argc,
                        remove_callee: false,
                    },
                    stack,
                    CallSite {
                        locals,
                        chunk,
                        ip,
                        frame_chunks: &frame.chunks,
                    },
                    chunks,
                    execution,
                )?;
                break $label FrameOutcome::Enter(new_frame);
            } else {
                if let Some(new_frame) = call_with_stack_args::<CHECK_TIMEOUT>(
                    Some(callee),
                    $argc,
                    stack,
                    CallSite {
                        locals,
                        chunk,
                        ip,
                        frame_chunks: &frame.chunks,
                    },
                    chunks,
                    execution,
                    #[cfg(feature = "debugger")]
                    debug,
                )? {
 break $label FrameOutcome::Enter(new_frame);
 }
            }
        }};
    }

        // The instruction just run and the stack length before it.
        #[cfg(debug_assertions)]
        let mut effect_probe = frame.effect_probe.take();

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
                break 'dispatch FrameOutcome::Complete(value);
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

                    let DebugBindings { bindings, vm_frame } = debug_bindings(chunk, locals, upvalues, chunks)
                        .ok_or_else(|| locate(chunk, ip, VmError::Corrupt("debug slot out of bounds")))?;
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

                    let DebugBindings { bindings, vm_frame } = debug_bindings(chunk, locals, upvalues, chunks)
                        .ok_or_else(|| locate(chunk, ip, VmError::Corrupt("debug slot out of bounds")))?;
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
                    let value = chunk.constants[*idx as usize].clone();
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
                    check_path_local(stack, locals, *slot, *depth, chunks).map_err(|e| locate(chunk, ip, e))?;
                }
                OpCode::SetPathLocal { slot, depth } => {
                    set_path_from_stack(stack, locals, *slot, *depth, chunks).map_err(|e| locate(chunk, ip, e))?;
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
                    } else {
                        add_assign_local(locals, *slot, rhs, chunks, execution).map_err(|e| locate(chunk, ip, e))?;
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
                    let value = chunk.constants[*constant as usize].clone();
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
                OpCode::GetUpvalue(idx) => stack.push(read_cell(&upvalues[*idx as usize])),
                OpCode::AddAssignUpvalue(idx) => {
                    let rhs = pop_value!();
                    add_assign_upvalue(&upvalues[*idx as usize], rhs, locals, chunks, execution)
                        .map_err(|e| locate(chunk, ip, e))?;
                }
                OpCode::SetUpvalue(idx) => {
                    let v = pop!();
                    write_cell(&upvalues[*idx as usize], v);
                }
                OpCode::MakeClosure(payload) => {
                    let (target_chunk, sources) = payload.as_ref();
                    let captured = capture_upvalues(
                        sources,
                        locals,
                        SelfClosure {
                            chunk_index: frame.chunk_index,
                            chunk,
                            upvalues: &frame.upvalues,
                        },
                    );
                    stack.push(StackValue::Closure(Shared::new(Closure {
                        chunk_index: *target_chunk,
                        upvalues: (!captured.is_empty()).then(|| Shared::new(captured)),
                    })));
                }
                OpCode::MakeStaticClosure(index) => {
                    let closure = chunk
                        .static_closures
                        .get(*index as usize)
                        .ok_or_else(|| locate(chunk, ip, VmError::Corrupt("static closure index out of bounds")))?;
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
                }
                OpCode::JumpIfTrue(offset) => {
                    let cond = pop_value!();
                    if cond.is_truthy() {
                        ip = (ip as i64 + *offset as i64) as usize;
                    }
                }
                OpCode::Add | OpCode::Sub | OpCode::Mul | OpCode::Div | OpCode::Mod => {
                    if let Some(operation) = binary_op_from_opcode(op)
                        && number_binop_on_stack(stack, operation)
                    {
                        continue 'dispatch;
                    }
                    let b = pop_value!();
                    let a = pop_value!();
                    let Some(operation) = binary_op_from_opcode(op) else {
                        bail!(VmError::Corrupt("missing arithmetic binary operation"));
                    };
                    stack.push(StackValue::Value(
                        binop(operation, a, b, locals, chunks, execution.env, execution.host_functions)
                            .map_err(|e| locate(chunk, ip, e))?,
                    ));
                }
                OpCode::Eq | OpCode::Ne | OpCode::Lt | OpCode::Le | OpCode::Gt | OpCode::Ge => {
                    if let Some(operation) = binary_op_from_opcode(op)
                        && number_binop_on_stack(stack, operation)
                    {
                        continue 'dispatch;
                    }
                    let b = pop_value!();
                    let a = pop_value!();
                    let Some(operation) = binary_op_from_opcode(op) else {
                        bail!(VmError::Corrupt("missing comparison binary operation"));
                    };
                    stack.push(StackValue::Value(cmp_op(operation, &a, &b)));
                }
                OpCode::BinaryLocalLocal { op, left, right } => {
                    stack.push(StackValue::Value(
                        eval_local_local_binary_op(*op, locals, *left, *right, chunks, execution)
                            .map_err(|e| locate(chunk, ip, e))?,
                    ));
                }
                OpCode::BinaryLocalConst { op, local, constant } => {
                    stack.push(StackValue::Value(
                        eval_local_const_binary_op(*op, locals, *local, chunk, *constant, chunks, execution)
                            .map_err(|e| locate(chunk, ip, e))?,
                    ));
                }
                OpCode::UpdateLocalConst { op, local, constant } => {
                    let appended = *op == BinaryOp::Add
                        && append_to_string_local(locals, *local, &chunk.constants[*constant as usize]);
                    if !appended
                        && !(*op == BinaryOp::Add
                            && add_to_local_in_place(locals, *local, &chunk.constants[*constant as usize])
                                .map_err(|e| locate(chunk, ip, e))?)
                    {
                        let a = local_runtime_value(locals, *local, chunks)?;
                        let b = chunk.constants[*constant as usize].clone();
                        let value = eval_binary_op(*op, a, b, locals, chunks, execution.env, execution.host_functions)
                            .map_err(|e| locate(chunk, ip, e))?;
                        locals.set(*local, StackValue::Value(value));
                    }
                }
                OpCode::UpdateLocalNumberConst { op, local, constant } => {
                    let rhs = Number::new(*constant as f64);
                    let updated = if let Some(number) = locals.direct_number_mut(*local)
                        && let Some(result) = number_arithmetic(*op, *number, rhs)
                    {
                        *number = result;
                        true
                    } else {
                        *op == BinaryOp::Add && append_to_string_local(locals, *local, &RuntimeValue::Number(rhs))
                    };
                    if !updated
                        && !(*op == BinaryOp::Add
                            && add_to_local_in_place(locals, *local, &RuntimeValue::Number(rhs))
                                .map_err(|e| locate(chunk, ip, e))?)
                    {
                        let value =
                            eval_local_number_const_binary_op(*op, locals, *local, *constant, chunks, execution)
                                .map_err(|e| locate(chunk, ip, e))?;
                        locals.set(*local, StackValue::Value(value));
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
                    let cond = eval_local_local_binary_op(*op, locals, *left, *right, chunks, execution)
                        .map_err(|e| locate(chunk, ip, e))?;
                    if !cond.is_truthy() {
                        ip = (ip as i64 + *offset as i64) as usize;
                    }
                }
                OpCode::JumpIfFalseLocalConst {
                    op,
                    local,
                    constant,
                    offset,
                } => {
                    let cond = eval_local_const_binary_op(*op, locals, *local, chunk, *constant, chunks, execution)
                        .map_err(|e| locate(chunk, ip, e))?;
                    if !cond.is_truthy() {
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
                        None => eval_local_number_const_binary_op(*op, locals, *local, *constant, chunks, execution)
                            .map_err(|e| locate(chunk, ip, e))?
                            .is_truthy(),
                    };
                    if !truthy {
                        ip = (ip as i64 + *offset as i64) as usize;
                    }
                }
                OpCode::Neg => {
                    let a = pop_value!();
                    stack.push(StackValue::Value(match a {
                        RuntimeValue::Number(n) => RuntimeValue::Number(Number::new(-n.value())),
                        other => call_builtin(
                            negate_ident(),
                            &[other],
                            &current_self(locals, chunks),
                            execution.env,
                            execution.host_functions,
                        )
                        .map_err(|e| locate(chunk, ip, e))?,
                    }));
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
                OpCode::DictInsert => {
                    let value = pop_value!();
                    let key = pop_value!();
                    let dict = pop_value!();
                    stack.push(StackValue::Value(dict_insert(dict, key, value, chunk, ip)?));
                }
                OpCode::DictSpread => {
                    let source = pop_value!();
                    let arr = pop_value!();
                    stack.push(StackValue::Value(dict_spread(arr, source, chunk, ip)?));
                }
                OpCode::ArrayLenLocal(slot) => {
                    let result = array_len_local(*slot, locals, chunks, execution).map_err(|e| locate(chunk, ip, e))?;
                    stack.push(StackValue::Value(result));
                }
                OpCode::BinaryLocalNumberConst { op, local, constant } => {
                    let result = eval_local_number_const_binary_op(*op, locals, *local, *constant, chunks, execution)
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
                    let subject = local_runtime_value(locals, *subject_slot, chunks)?;
                    let found = match subject {
                        RuntimeValue::Dict(map) => map.get(key).cloned(),
                        _ => None,
                    };
                    match found {
                        Some(value) => {
                            locals.set(*value_slot, StackValue::Value(value));
                            stack.push(StackValue::Value(RuntimeValue::Boolean(true)));
                        }
                        None => stack.push(StackValue::Value(RuntimeValue::Boolean(false))),
                    }
                }
                OpCode::ForeachNext {
                    array_slot,
                    index_slot,
                    value_slot,
                    exit_offset,
                } => {
                    let advanced = locals
                        .advance_foreach(*array_slot, *index_slot, *value_slot, SELF_SLOT)
                        .map_err(|e| locate(chunk, ip, VmError::Corrupt(e)))?;
                    if !advanced {
                        ip = (ip as i64 + *exit_offset as i64) as usize;
                        continue;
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
                    let value = eval_local_number_const_binary_op(*op, locals, *local, *constant, chunks, execution)
                        .map_err(|e| locate(chunk, ip, e))?;
                    locals
                        .append_to_array_at(*accumulator_slot, value)
                        .map_err(|e| locate(chunk, ip, VmError::Corrupt(e)))?;
                    ip = (ip as i64 + *offset as i64) as usize;
                }
                OpCode::ArraySliceFrom => {
                    array_misc_op(op, stack, chunks, chunk, ip)?;
                }
                OpCode::TypeCheck(type_name) => {
                    let v = pop_value!();
                    let matches = type_name.resolve_with(|type_str| type_check(&v, type_str));
                    stack.push(StackValue::Value(RuntimeValue::Boolean(matches)));
                }
                OpCode::SelectorMatch(_) | OpCode::SelectorMatchWithArgs(_) => {
                    selector_op(op, stack, chunks, chunk, ip)?;
                }
                OpCode::SelectorMatchKind(kind) => {
                    let subject = pop_value!();
                    stack.push(StackValue::Value(eval_compact_selector_expr(
                        &subject,
                        kind.as_selector(),
                    )));
                }
                OpCode::SelectorMatchHeading(level) => {
                    let subject = pop_value!();
                    stack.push(StackValue::Value(eval_compact_selector_expr(
                        &subject,
                        Selector::Heading((*level != 0).then_some(*level)),
                    )));
                }
                OpCode::CallBuiltinLocal { func, builtin, local } => {
                    let value = local_runtime_value(locals, *local, chunks)?;
                    let mut args = Args::new();
                    args.push(value);
                    let result = builtin::eval_resolved_builtin(
                        func,
                        &borrow_self(locals, chunks),
                        builtin,
                        args,
                        execution.env,
                    )
                    .map_err(|e| locate(chunk, ip, VmError::from(e)))?;
                    stack.push(StackValue::Value(result));
                }
                OpCode::GetEnvVar(name_idx) => {
                    let value = get_env_var(*name_idx, chunk, ip)?;
                    stack.push(StackValue::Value(value));
                }
                OpCode::GetExternalGlobal(ident) => {
                    stack.push(StackValue::Value(get_external_global(
                        *ident,
                        chunk,
                        ip,
                        execution.env,
                    )?));
                }
                OpCode::InterpString(n) => {
                    let start = stack
                        .len()
                        .checked_sub(*n as usize)
                        .ok_or_else(|| locate(chunk, ip, VmError::Corrupt("stack underflow in InterpString")))?;
                    if start < frame.stack_base as usize {
                        bail!(VmError::Corrupt("stack underflow in InterpString"));
                    }
                    let value = interp_string(&stack[start..], chunks);
                    stack.truncate(start);
                    stack.push(StackValue::Value(value));
                }
                OpCode::CallNative { func, ident, argc } => {
                    if *argc == 2
                        && *ident == *GET_IDENT
                        && get_on_stack(stack).map_err(|e| locate(chunk, ip, VmError::from(e)))?
                    {
                        continue 'dispatch;
                    }
                    let args = pop_call_args!(*argc);
                    let result =
                        builtin::eval_resolved_builtin(func, &borrow_self(locals, chunks), ident, args, execution.env)
                            .map_err(|e| locate(chunk, ip, VmError::from(e)))?;
                    stack.push(StackValue::Value(result));
                }
                OpCode::CallBuiltin(ident, argc) => {
                    let args = pop_call_args!(*argc);
                    let result = call_builtin_args(
                        ident,
                        args,
                        &borrow_self(locals, chunks),
                        execution.env,
                        execution.host_functions,
                    )
                    .map_err(|e| locate(chunk, ip, e))?;
                    stack.push(StackValue::Value(result));
                }
                OpCode::CallStatic(chunk_index, argc) => {
                    let new_frame = call_static_chunk_from_stack(
                        *chunk_index,
                        *argc,
                        stack,
                        CallSite {
                            locals,
                            chunk,
                            ip,
                            frame_chunks: &frame.chunks,
                        },
                        chunks,
                        execution,
                    )?;
                    if chunks[*chunk_index as usize].is_generator {
                        stack.push(generator_coroutine(new_frame, chunks, &execution.token_arena));
                    } else {
                        break 'dispatch FrameOutcome::Enter(new_frame);
                    }
                }
                OpCode::CallStaticExact0(target) => {
                    let new_frame = call_exact_fixed_chunk_0(
                        ExactCallTarget {
                            chunk_index: target.chunk_index,
                            local_count: target.local_count,
                            captured_local_slots: &[],
                        },
                        None,
                        CallSite {
                            locals,
                            chunk,
                            ip,
                            frame_chunks: &frame.chunks,
                        },
                        execution,
                    );
                    break 'dispatch FrameOutcome::Enter(new_frame);
                }
                OpCode::CallStaticExact1(target) => {
                    let new_frame = call_exact_fixed_chunk_1(
                        ExactCallTarget {
                            chunk_index: target.chunk_index,
                            local_count: target.local_count,
                            captured_local_slots: &[],
                        },
                        None,
                        stack,
                        CallSite {
                            locals,
                            chunk,
                            ip,
                            frame_chunks: &frame.chunks,
                        },
                        execution,
                    )?;
                    break 'dispatch FrameOutcome::Enter(new_frame);
                }
                OpCode::CallStaticExact2(target) => {
                    let new_frame = call_exact_fixed_chunk_2(
                        ExactCallTarget {
                            chunk_index: target.chunk_index,
                            local_count: target.local_count,
                            captured_local_slots: &[],
                        },
                        None,
                        stack,
                        CallSite {
                            locals,
                            chunk,
                            ip,
                            frame_chunks: &frame.chunks,
                        },
                        execution,
                    )?;
                    break 'dispatch FrameOutcome::Enter(new_frame);
                }
                OpCode::CallStaticExact(chunk_index, argc) | OpCode::CallStaticImplicitSelf(chunk_index, argc) => {
                    let new_frame = call_known_fixed_chunk_from_stack(
                        KnownFixedChunkCall {
                            chunk_index: *chunk_index,
                            upvalues: None,
                            argc: *argc,
                            uses_implicit_self: matches!(op, OpCode::CallStaticImplicitSelf(..)),
                            remove_callee: false,
                        },
                        stack,
                        CallSite {
                            locals,
                            chunk,
                            ip,
                            frame_chunks: &frame.chunks,
                        },
                        chunks,
                        execution,
                    )?;
                    break 'dispatch FrameOutcome::Enter(new_frame);
                }
                OpCode::CallSelf(argc)
                    if chunks[frame.chunk_index as usize]
                        .param_shape
                        .fixed_required_arity()
                        .is_none() =>
                {
                    // Defaults and variadics need the general binder. The closure is rebuilt from
                    // the running frame rather than loaded from a defining cell that would cycle.
                    let callee = StackValue::Closure(Shared::new(Closure {
                        chunk_index: frame.chunk_index,
                        upvalues: frame.upvalues.clone(),
                    }));
                    if let Some(new_frame) = call_with_stack_args::<CHECK_TIMEOUT>(
                        Some(callee),
                        *argc,
                        stack,
                        CallSite {
                            locals,
                            chunk,
                            ip,
                            frame_chunks: &frame.chunks,
                        },
                        chunks,
                        execution,
                        #[cfg(feature = "debugger")]
                        debug,
                    )? {
                        break 'dispatch tail_call_outcome(chunk, ip, new_frame);
                    }
                }
                OpCode::CallSelf(argc) => {
                    let step = call_self_chunk_from_stack(
                        frame.chunk_index,
                        frame.upvalues.clone(),
                        *argc,
                        stack,
                        CallSite {
                            locals,
                            chunk,
                            ip,
                            frame_chunks: &frame.chunks,
                        },
                        chunks,
                        execution,
                    )?;
                    match step {
                        CallStep::Enter(new_frame) => break 'dispatch tail_call_outcome(chunk, ip, new_frame),
                        CallStep::Value(v) => stack.push(v),
                    }
                }
                OpCode::CallSelfExact0 => {
                    let new_frame = call_exact_fixed_chunk_0(
                        ExactCallTarget {
                            chunk_index: frame.chunk_index,
                            local_count: chunk.local_count,
                            captured_local_slots: chunk.captured_local_slots(),
                        },
                        frame.upvalues.clone(),
                        CallSite {
                            locals,
                            chunk,
                            ip,
                            frame_chunks: &frame.chunks,
                        },
                        execution,
                    );
                    break 'dispatch tail_call_outcome(chunk, ip, new_frame);
                }
                OpCode::CallSelfExact1 => {
                    let new_frame = call_exact_fixed_chunk_1(
                        ExactCallTarget {
                            chunk_index: frame.chunk_index,
                            local_count: chunk.local_count,
                            captured_local_slots: chunk.captured_local_slots(),
                        },
                        frame.upvalues.clone(),
                        stack,
                        CallSite {
                            locals,
                            chunk,
                            ip,
                            frame_chunks: &frame.chunks,
                        },
                        execution,
                    )?;
                    break 'dispatch tail_call_outcome(chunk, ip, new_frame);
                }
                OpCode::CallSelfExact2 => {
                    let new_frame = call_exact_fixed_chunk_2(
                        ExactCallTarget {
                            chunk_index: frame.chunk_index,
                            local_count: chunk.local_count,
                            captured_local_slots: chunk.captured_local_slots(),
                        },
                        frame.upvalues.clone(),
                        stack,
                        CallSite {
                            locals,
                            chunk,
                            ip,
                            frame_chunks: &frame.chunks,
                        },
                        execution,
                    )?;
                    break 'dispatch tail_call_outcome(chunk, ip, new_frame);
                }
                OpCode::CallSelfExact(argc) | OpCode::CallSelfImplicitSelf(argc) => {
                    let new_frame = call_known_fixed_chunk_from_stack(
                        KnownFixedChunkCall {
                            chunk_index: frame.chunk_index,
                            upvalues: frame.upvalues.clone(),
                            argc: *argc,
                            uses_implicit_self: matches!(op, OpCode::CallSelfImplicitSelf(..)),
                            remove_callee: false,
                        },
                        stack,
                        CallSite {
                            locals,
                            chunk,
                            ip,
                            frame_chunks: &frame.chunks,
                        },
                        chunks,
                        execution,
                    )?;
                    break 'dispatch tail_call_outcome(chunk, ip, new_frame);
                }
                OpCode::CallLocal(slot, argc) => {
                    let callee = locals.get(*slot);
                    if let StackValue::Closure(closure) = &callee
                        && chunks[closure.chunk_index as usize]
                            .param_shape
                            .fixed_required_arity()
                            .is_some()
                        && !chunks[closure.chunk_index as usize].is_generator
                    {
                        let new_frame = call_fixed_closure_from_stack(
                            FixedClosureCall {
                                closure,
                                argc: *argc,
                                remove_callee: false,
                            },
                            stack,
                            CallSite {
                                locals,
                                chunk,
                                ip,
                                frame_chunks: &frame.chunks,
                            },
                            chunks,
                            execution,
                        )?;
                        break 'dispatch FrameOutcome::Enter(new_frame);
                    } else {
                        // Pooled, not `Vec::with_capacity`: this path (non-fixed-arity callees,
                        // variadic/optional params, `partial`-bound closures) runs often enough in
                        // higher-order builtins that a fresh heap allocation per call is worth
                        // avoiding.
                        if let Some(new_frame) = call_with_stack_args::<CHECK_TIMEOUT>(
                            Some(callee),
                            *argc,
                            stack,
                            CallSite {
                                locals,
                                chunk,
                                ip,
                                frame_chunks: &frame.chunks,
                            },
                            chunks,
                            execution,
                            #[cfg(feature = "debugger")]
                            debug,
                        )? {
                            break 'dispatch FrameOutcome::Enter(new_frame);
                        }
                    }
                }
                OpCode::CallUpvalue(index, argc) => {
                    call_upvalue!('dispatch, *index, *argc);
                }
                OpCode::CallUpvalueLocal { index, local, take } => {
                    let argument = if *take { locals.take(*local) } else { locals.get(*local) };
                    let callee = read_cell(&upvalues[*index as usize]);
                    if let StackValue::Closure(closure) = &callee
                        && chunks[closure.chunk_index as usize]
                            .param_shape
                            .fixed_required_arity()
                            .is_some()
                        && !chunks[closure.chunk_index as usize].is_generator
                    {
                        let new_frame = call_fixed_closure_from_local(
                            closure,
                            argument,
                            CallSite {
                                locals,
                                chunk,
                                ip,
                                frame_chunks: &frame.chunks,
                            },
                            chunks,
                            execution,
                        )?;
                        break 'dispatch FrameOutcome::Enter(new_frame);
                    }
                    stack.push(argument);
                    call_upvalue!('dispatch, *index, 1);
                }
                OpCode::CallValue(argc) => {
                    let callee_index = stack
                        .len()
                        .checked_sub(*argc as usize + 1)
                        .ok_or_else(|| locate(chunk, ip, VmError::Corrupt("stack underflow in CallValue")))?;
                    if callee_index < frame.stack_base as usize {
                        bail!(VmError::Corrupt("stack underflow in CallValue"));
                    }
                    if let StackValue::Closure(closure) = &stack[callee_index]
                        && chunks[closure.chunk_index as usize]
                            .param_shape
                            .fixed_required_arity()
                            .is_some()
                        && !chunks[closure.chunk_index as usize].is_generator
                    {
                        // Keep the callee below its arguments until the fixed-call binder has
                        // popped them. This avoids `Vec::remove(callee_index)`, which shifts
                        // every argument and is especially costly for large calls.
                        let closure = Shared::clone(closure);
                        let new_frame = call_fixed_closure_from_stack(
                            FixedClosureCall {
                                closure: &closure,
                                argc: *argc,
                                remove_callee: true,
                            },
                            stack,
                            CallSite {
                                locals,
                                chunk,
                                ip,
                                frame_chunks: &frame.chunks,
                            },
                            chunks,
                            execution,
                        )?;
                        break 'dispatch FrameOutcome::Enter(new_frame);
                    } else {
                        // See the `CallLocal` non-fixed-arity path above for why this is pooled.
                        if let Some(new_frame) = call_with_stack_args_inline::<CHECK_TIMEOUT>(
                            None,
                            *argc,
                            stack,
                            CallSite {
                                locals,
                                chunk,
                                ip,
                                frame_chunks: &frame.chunks,
                            },
                            chunks,
                            execution,
                            #[cfg(feature = "debugger")]
                            debug,
                        )? {
                            break 'dispatch FrameOutcome::Enter(new_frame);
                        }
                    }
                }
                OpCode::MaybeAutoCall => {
                    let value = pop!();
                    let eligible = match &value {
                        StackValue::Closure(closure) => chunks[closure.chunk_index as usize].param_shape.required <= 1,
                        StackValue::Value(RuntimeValue::Closure(vc)) => {
                            vc.chunks[vc.chunk_index as usize]
                                .param_shape
                                .required
                                .saturating_sub(vc.bound_args.len())
                                <= 1
                        }
                        StackValue::Value(RuntimeValue::NativeFunction(ident)) => builtin::get_builtin_functions(ident)
                            .is_some_and(|f| f.num_params.is_valid(0) || f.num_params.is_missing_one_params(0)),
                        StackValue::Value(RuntimeValue::CoroutineBuiltin(ResumeBuiltin::Next)) => true,
                        _ => false,
                    };
                    if eligible {
                        match call_stack_value::<CHECK_TIMEOUT>(
                            value,
                            &mut Vec::new(),
                            CallSite {
                                locals,
                                chunk,
                                ip,
                                frame_chunks: &frame.chunks,
                            },
                            chunks,
                            execution,
                            #[cfg(feature = "debugger")]
                            debug,
                        )? {
                            CallStep::Value(v) => stack.push(v),
                            CallStep::Enter(new_frame) => break 'dispatch FrameOutcome::Enter(new_frame),
                        }
                    } else {
                        stack.push(value);
                    }
                }
                OpCode::TryCatch(info) => {
                    let new_frame = try_catch_from_stack(
                        info,
                        stack,
                        CallSite {
                            locals,
                            chunk,
                            ip,
                            frame_chunks: &frame.chunks,
                        },
                        chunks,
                        execution,
                    )?;
                    break 'dispatch FrameOutcome::Enter(new_frame);
                }
                OpCode::FlowBreak(has_value) => {
                    return flow_break_from_stack(*has_value, stack, chunks, chunk, ip);
                }
                OpCode::FlowContinue => return flow_continue_from(chunk, ip),
                OpCode::RaiseDestructuringFailed => {
                    return destructuring_failed_from(chunk, ip);
                }
                OpCode::ReturnLocal(slot) => {
                    break 'dispatch FrameOutcome::Complete(locals.get(*slot));
                }
                OpCode::ReturnBinaryLocalLocal { op, left, right } => {
                    let value = eval_local_local_binary_op(*op, locals, *left, *right, chunks, execution)
                        .map_err(|e| locate(chunk, ip, e))?;
                    break 'dispatch FrameOutcome::Complete(StackValue::Value(value));
                }
                OpCode::ReturnBinaryLocalConst { op, local, constant } => {
                    let value = eval_local_const_binary_op(*op, locals, *local, chunk, *constant, chunks, execution)
                        .map_err(|e| locate(chunk, ip, e))?;
                    break 'dispatch FrameOutcome::Complete(StackValue::Value(value));
                }
                OpCode::ReturnBinaryLocalNumberConst { op, local, constant } => {
                    let value = eval_local_number_const_binary_op(*op, locals, *local, *constant, chunks, execution)
                        .map_err(|e| locate(chunk, ip, e))?;
                    break 'dispatch FrameOutcome::Complete(StackValue::Value(value));
                }
                OpCode::Return => {
                    let v = pop!();
                    break 'dispatch FrameOutcome::Complete(v);
                }
                OpCode::Yield => {
                    let v = pop!();
                    break 'dispatch FrameOutcome::Suspend(v);
                }
                OpCode::Resume(argc) => {
                    // argc=2 is `send(stream, value)`; argc=1 is `next(stream)`.
                    let resume_value = if *argc == 2 { Some(pop_value!()) } else { None };
                    let arg = pop!();
                    let handle = match into_runtime_value(arg, chunks) {
                        RuntimeValue::Coroutine(handle) => handle,
                        other => bail!(VmError::invalid_resume_target(*argc == 2, &other)),
                    };
                    let result = coroutine::resume::<CHECK_TIMEOUT>(
                        &handle,
                        resume_value,
                        execution,
                        #[cfg(feature = "debugger")]
                        debug,
                    )
                    .map_err(|e| locate(chunk, ip, e))?;
                    stack.push(StackValue::Value(result));
                }
                OpCode::GetLocalBelow { slot, below, take } => get_local_below(stack, locals, *slot, *below, *take),
                OpCode::SetIndexUpvalue(_) | OpCode::PathUpvalue { .. } => {
                    upvalue_update(stack, upvalues, op, locals, chunks, execution).map_err(|e| locate(chunk, ip, e))?;
                }
            }
        };
        // `verify_chunks` rejects chunks longer than i32::MAX and verifies all jump targets.
        debug_assert!(u32::try_from(ip).is_ok());
        frame.ip = ip as u32;
        #[cfg(debug_assertions)]
        {
            frame.effect_probe = effect_probe.filter(|_| matches!(outcome, FrameOutcome::Enter(_)));
        }
        if let FrameOutcome::Complete(_) = &outcome {
            stack.truncate(frame.stack_base as usize);
        }
        // Plain calls and returns switch frames here instead of leaving the opcode loop.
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
            FrameOutcome::Complete(value)
                if frames.len() > 1
                    && frames
                        .last()
                        .is_some_and(|frame| matches!(frame.on_complete, Continuation::Push)) =>
            {
                let value = rebase_returned_closure(value, frames, root_chunks);
                execution.limits.pop_frame(
                    frames,
                    #[cfg(feature = "debugger")]
                    debug,
                );
                stack.push(value);
            }
            FrameOutcome::Complete(value) => return Ok(FrameSliceOutcome::Complete(value)),
            FrameOutcome::TailEnter(frame) => return Ok(FrameSliceOutcome::TailEnter(frame)),
            FrameOutcome::Suspend(value) => return Ok(FrameSliceOutcome::Suspend(value)),
        }
    }
}

/// Makes a bare closure returned by the top frame self-contained when the caller uses another
/// chunk pool, since the caller would index it against its own pool.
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

/// Marks a self call immediately followed by `Return` as a tail call.
///
/// Only self calls use the frame-replacement path: other calls can require parameter binding
/// or preserve observable call-depth behavior. Keeping this check at self-call dispatch avoids
/// reclassifying every ordinary VM instruction in the hot loop.
#[inline(always)]
fn tail_call_outcome(chunk: &Chunk, next_ip: usize, frame: Frame) -> FrameOutcome {
    if matches!(chunk.code.get(next_ip), Some(OpCode::Return)) {
        FrameOutcome::TailEnter(frame)
    } else {
        FrameOutcome::Enter(frame)
    }
}

/// Builds a `try` body's frame from its closures on the operand stack.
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
    if info.has_binder && chunks[catch_closure.chunk_index as usize].local_count <= SELF_SLOT + 1 {
        return Err(locate(
            chunk,
            ip,
            VmError::Corrupt("TryCatch catch closure has no slot for its error"),
        ));
    }
    let try_chunk = &chunks[try_closure.chunk_index as usize];
    let mut try_locals = execution
        .limits
        .take_locals(try_chunk.local_count, try_chunk.captured_local_slots());
    try_locals.set(SELF_SLOT, locals.get(SELF_SLOT));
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
fn get_env_var(name_idx: u16, chunk: &Chunk, ip: usize) -> VmResult<RuntimeValue> {
    let RuntimeValue::String(name) = &chunk.constants[name_idx as usize] else {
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
                    .map(|(k, v)| RuntimeValue::Array(Shared::new(vec![RuntimeValue::Symbol(k), v]))),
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
    key: RuntimeValue,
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
    let key = match key {
        RuntimeValue::Symbol(key) => key,
        other => Ident::new(&other.to_string()),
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

fn selector_op(
    op: &OpCode,
    stack: &mut Vec<StackValue>,
    chunks: &Shared<Vec<Chunk>>,
    chunk: &Chunk,
    ip: usize,
) -> VmResult<()> {
    match op {
        OpCode::SelectorMatch(selector) => {
            let subject = pop_value_from(stack, chunks, chunk, ip)?;
            stack.push(StackValue::Value(eval_selector_expr(&subject, selector)));
        }
        OpCode::SelectorMatchWithArgs(payload) => {
            let (selector, argc) = payload.as_ref();
            // Selector arguments are usually one or two values. `Args` keeps those inline,
            // avoiding a heap allocation for every parameterized selector evaluation.
            let mut args = Args::with_capacity(*argc as usize);
            for _ in 0..*argc {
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

fn local_runtime_value(locals: &Locals, slot: u16, chunks: &Shared<Vec<Chunk>>) -> VmResult<RuntimeValue> {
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
fn eval_local_local_binary_op(
    op: BinaryOp,
    locals: &Locals,
    left: u16,
    right: u16,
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

#[inline(always)]
fn eval_local_local_general(
    op: BinaryOp,
    locals: &Locals,
    left: u16,
    right: u16,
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
    locals: &Locals,
    local: u16,
    chunk: &Chunk,
    constant: u16,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<RuntimeValue> {
    let constant_value = &chunk.constants[constant as usize];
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
    locals: &Locals,
    local: u16,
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
    locals: &Locals,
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
    locals: &Locals,
    local: u16,
    constant: i32,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<RuntimeValue> {
    let constant = Number::new(constant as f64);
    if let Some(RuntimeValue::Number(value)) = locals.direct_runtime_value(local) {
        return eval_number_binary_op(op, *value, constant);
    }

    eval_binary_op(
        op,
        local_runtime_value(locals, local, chunks)?,
        RuntimeValue::Number(constant),
        locals,
        chunks,
        execution.env,
        execution.host_functions,
    )
}

/// `left op right` for an arithmetic `op`, or `None` when it fails or is not arithmetic.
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

/// Replaces a target and key on top of the stack with `get(target, key)`, skipping the builtin
/// call's argument packing. Returns `false`, leaving the stack alone, when either is not a plain value.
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

/// Runs `local op= value` in place when both locals directly hold numbers. Returns `false`, leaving
/// the locals alone, for every other operand shape and for a division by zero.
#[inline(always)]
fn update_number_local(locals: &mut Locals, op: BinaryOp, local: u16, value: u16) -> bool {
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

/// General route of `UpdateLocalLocal`: string and array appends, captured locals, errors.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn update_local_local(
    op: BinaryOp,
    local: u16,
    value: u16,
    locals: &mut Locals,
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

/// `len` of a local, reading a directly stored array without cloning it.
#[inline(never)]
fn array_len_local(
    slot: u16,
    locals: &Locals,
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

/// `get(array, index)` of two locals, reading directly stored operands without cloning them.
#[inline(never)]
fn array_get_local_at(
    array_slot: u16,
    index_slot: u16,
    locals: &Locals,
    chunks: &Shared<Vec<Chunk>>,
    execution: &ExecutionContext<'_>,
) -> VmResult<RuntimeValue> {
    if let (Some(RuntimeValue::Array(array)), Some(RuntimeValue::Number(index))) = (
        locals.direct_runtime_value(array_slot),
        locals.direct_runtime_value(index_slot),
    ) {
        return Ok(resolve_index(*index, array.len())
            .and_then(|i| array.get(i))
            .cloned()
            .unwrap_or(RuntimeValue::None));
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

/// Replaces the two numbers on top of the stack with the result of `op`, returning `false` and
/// leaving the stack alone when they are not both numbers or the operation needs the general route
/// (a division by zero reports its error there).
///
/// Numbers own no heap data, so the consumed slots are overwritten without running drop glue.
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

/// `left op right` for a comparison `op`, or `None` for any other `op`.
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
    locals: &Locals,
    chunks: &Shared<Vec<Chunk>>,
    env: &VmEnv,
    host_functions: &HostFunctions,
) -> VmResult<RuntimeValue> {
    if let (RuntimeValue::Number(n1), RuntimeValue::Number(n2)) = (&a, &b) {
        return eval_number_binary_op(op, *n1, *n2);
    }

    if op == BinaryOp::Add
        && matches!(a, RuntimeValue::Array(_) | RuntimeValue::String(_))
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
