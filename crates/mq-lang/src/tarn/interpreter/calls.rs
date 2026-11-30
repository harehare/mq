//! Invoking a callee: binding arguments and producing the `Frame` for the trampoline to push,
//! instead of calling back into the dispatch loop directly.
use super::errors::{VmError, VmResult, locate};
use super::frame::{Continuation, DeferredContinuation, ExecutionContext, Frame, PendingCall};
use super::{current_self, into_runtime_value};
use crate::ast::constants::builtins;
use crate::runtime::builtin::{self, Args};
use crate::runtime::host::{HostFunctionError, HostFunctions, panic_message};
use crate::runtime::runtime_value::{ResumeBuiltin, RuntimeValue};
use crate::tarn::VmEnv;
use crate::tarn::bytecode::{Chunk, ParamBinding, ParamShape, SELF_SLOT, UpvalueSource};
use crate::tarn::value::new_cell;
use crate::tarn::value::{Cell, Closure, Locals, StackValue};
use crate::{Ident, Shared, TokenArena};
use std::collections::VecDeque;

pub(super) struct CallSite<'a> {
    pub(super) locals: &'a Locals,
    pub(super) chunk: &'a Chunk,
    pub(super) ip: usize,
    /// `None` represents the root chunk pool held by the active trampoline.
    pub(super) frame_chunks: &'a Option<Shared<Vec<Chunk>>>,
}

/// Static properties of a direct fixed-arity closure call.
pub(super) struct FixedClosureCall<'a> {
    pub(super) closure: &'a Closure,
    pub(super) argc: u16,
    pub(super) remove_callee: bool,
}

/// Resolved target metadata shared by closure and static fixed-arity calls.
struct FixedChunkCall {
    chunk_index: u16,
    upvalues: Option<Shared<Vec<Cell>>>,
    argc: u16,
    remove_callee: bool,
}

/// Metadata embedded in an exact or implicit-self direct-call opcode.
pub(super) struct KnownFixedChunkCall {
    pub(super) chunk_index: u16,
    pub(super) upvalues: Option<Shared<Vec<Cell>>>,
    pub(super) argc: u16,
    pub(super) uses_implicit_self: bool,
    pub(super) remove_callee: bool,
}

/// Metadata already available to a direct exact-call opcode or its active self frame.
pub(super) struct ExactCallTarget<'a> {
    pub(super) chunk_index: u16,
    pub(super) local_count: u16,
    pub(super) captured_local_slots: &'a [u16],
}

/// Chunk/pool access shared by parameter binding and default-value evaluation.
struct ParameterContext<'chunks, 'execution> {
    chunks: &'chunks Shared<Vec<Chunk>>,
    frame_chunks: Option<Shared<Vec<Chunk>>>,
    limits: &'execution mut super::frame::ExecutionLimits,
}

/// The closure a frame is executing: its chunk and captured cells.
pub(super) struct SelfClosure<'a> {
    pub(super) chunk_index: u16,
    pub(super) chunk: &'a Chunk,
    pub(super) upvalues: &'a Option<Shared<Vec<Cell>>>,
}

pub(super) fn capture_upvalues(sources: &[UpvalueSource], locals: &Locals, current: SelfClosure<'_>) -> Vec<Cell> {
    let upvalues = current.upvalues.as_deref().map_or_else(|| &[][..], Vec::as_slice);
    sources
        .iter()
        .map(|source| match source {
            UpvalueSource::Local(slot) => Shared::clone(locals.cell(*slot)),
            UpvalueSource::Upvalue(idx) => Shared::clone(&upvalues[*idx as usize]),
            UpvalueSource::SelfClosure => match current.upvalues {
                Some(_) => new_cell(StackValue::Closure(Shared::new(Closure {
                    chunk_index: current.chunk_index,
                    upvalues: current.upvalues.clone(),
                }))),
                None => Shared::clone(current.chunk.self_cell.get_or_init(|| {
                    new_cell(StackValue::Closure(Shared::new(Closure {
                        chunk_index: current.chunk_index,
                        upvalues: None,
                    })))
                })),
            },
        })
        .collect()
}

/// A resolved call: an already-computed value (a native builtin, or a generator's coroutine), or
/// a `Frame` to push.
pub(super) enum CallStep {
    Value(StackValue),
    Enter(Frame),
}

/// A generator call binds arguments like any other call but never executes the body.
pub(super) fn frame_or_coroutine(frame: Frame, chunk_pool: &Shared<Vec<Chunk>>, token_arena: &TokenArena) -> CallStep {
    if chunk_pool[frame.chunk_index as usize].is_generator {
        CallStep::Value(generator_coroutine(frame, chunk_pool, token_arena))
    } else {
        CallStep::Enter(frame)
    }
}

/// Wraps an already-bound generator frame without entering its body.
pub(super) fn generator_coroutine(
    frame: Frame,
    chunk_pool: &Shared<Vec<Chunk>>,
    token_arena: &TokenArena,
) -> StackValue {
    let handle =
        super::coroutine::CoroutineState::new_handle(frame, Shared::clone(chunk_pool), Shared::clone(token_arena));
    StackValue::Value(RuntimeValue::Coroutine(handle))
}

#[inline(always)]
pub(super) fn call_with_stack_args_inline<const CHECK_TIMEOUT: bool>(
    callee: Option<StackValue>,
    argc: u16,
    stack: &mut Vec<StackValue>,
    call_site: CallSite<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut super::DebugRuntime<'_>,
) -> VmResult<Option<Frame>> {
    let Some(start) = stack.len().checked_sub(argc as usize) else {
        return Err(locate(
            call_site.chunk,
            call_site.ip,
            VmError::Corrupt("stack underflow in call"),
        ));
    };
    let mut args = execution.limits.take_stack();
    args.extend(stack.drain(start..));
    let Some(callee) = callee.or_else(|| stack.pop()) else {
        execution.limits.recycle_stack(args);
        return Err(locate(
            call_site.chunk,
            call_site.ip,
            VmError::Corrupt("stack underflow in call"),
        ));
    };
    let step = call_stack_value::<CHECK_TIMEOUT>(
        callee,
        &mut args,
        call_site,
        chunks,
        execution,
        #[cfg(feature = "debugger")]
        debug,
    );
    execution.limits.recycle_stack(args);
    match step? {
        CallStep::Value(value) => {
            stack.push(value);
            Ok(None)
        }
        CallStep::Enter(frame) => Ok(Some(frame)),
    }
}

/// Out-of-line form of [`call_with_stack_args_inline`] for call sites that are not hot.
#[inline(never)]
pub(super) fn call_with_stack_args<const CHECK_TIMEOUT: bool>(
    callee: Option<StackValue>,
    argc: u16,
    stack: &mut Vec<StackValue>,
    call_site: CallSite<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut super::DebugRuntime<'_>,
) -> VmResult<Option<Frame>> {
    call_with_stack_args_inline::<CHECK_TIMEOUT>(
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

pub(super) fn call_stack_value<const CHECK_TIMEOUT: bool>(
    callee: StackValue,
    args: &mut Vec<StackValue>,
    call_site: CallSite<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &mut ExecutionContext<'_>,
    #[cfg(feature = "debugger")] debug: &mut super::DebugRuntime<'_>,
) -> VmResult<CallStep> {
    if let StackValue::Value(RuntimeValue::NativeFunction(ident)) = callee {
        // `drain` (rather than `into_iter`) leaves `args`'s allocation intact for the
        // caller to recycle, same as every other exit path below.
        // `Args` stores the common one- and two-argument cases inline, unlike `Vec`.
        let arg_values: Args = args.drain(..).map(|a| into_runtime_value(a, chunks)).collect();
        let self_value = current_self(call_site.locals, chunks);
        let result = call_builtin_args(&ident, arg_values, &self_value, execution.env, execution.host_functions)
            .map_err(|e| locate(call_site.chunk, call_site.ip, e))?;
        return Ok(CallStep::Value(StackValue::Value(result)));
    }

    if let StackValue::Value(RuntimeValue::CoroutineBuiltin(builtin)) = callee {
        let (stream, resume_value) = match builtin {
            ResumeBuiltin::Next => match args.len() {
                0 => (current_self(call_site.locals, chunks), None),
                1 => {
                    let Some(stream) = args.pop() else {
                        return Err(locate(
                            call_site.chunk,
                            call_site.ip,
                            VmError::Corrupt("missing next argument after argument-count check"),
                        ));
                    };
                    (into_runtime_value(stream, chunks), None)
                }
                actual => {
                    return Err(locate(
                        call_site.chunk,
                        call_site.ip,
                        resume_arity_mismatch(builtins::NEXT, 1, actual),
                    ));
                }
            },
            ResumeBuiltin::Send => match args.len() {
                1 => {
                    let Some(value) = args.pop() else {
                        return Err(locate(
                            call_site.chunk,
                            call_site.ip,
                            VmError::Corrupt("missing send value after argument-count check"),
                        ));
                    };
                    (
                        current_self(call_site.locals, chunks),
                        Some(into_runtime_value(value, chunks)),
                    )
                }
                2 => {
                    let Some(value) = args.pop() else {
                        return Err(locate(
                            call_site.chunk,
                            call_site.ip,
                            VmError::Corrupt("missing send value after argument-count check"),
                        ));
                    };
                    let Some(stream) = args.pop() else {
                        return Err(locate(
                            call_site.chunk,
                            call_site.ip,
                            VmError::Corrupt("missing send stream after argument-count check"),
                        ));
                    };
                    let value = into_runtime_value(value, chunks);
                    let stream = into_runtime_value(stream, chunks);
                    (stream, Some(value))
                }
                actual => {
                    return Err(locate(
                        call_site.chunk,
                        call_site.ip,
                        resume_arity_mismatch(builtins::SEND, 2, actual),
                    ));
                }
            },
        };
        let RuntimeValue::Coroutine(handle) = stream else {
            return Err(locate(
                call_site.chunk,
                call_site.ip,
                VmError::invalid_resume_target(matches!(builtin, ResumeBuiltin::Send), &stream),
            ));
        };
        let result = super::coroutine::resume::<CHECK_TIMEOUT>(
            &handle,
            resume_value,
            execution,
            #[cfg(feature = "debugger")]
            debug,
        )
        .map_err(|e| locate(call_site.chunk, call_site.ip, e))?;
        return Ok(CallStep::Value(StackValue::Value(result)));
    }

    let (callee_chunks, callee_chunk_index, callee_upvalues, callee_frame_chunks) = match &callee {
        StackValue::Closure(closure) => (
            chunks,
            closure.chunk_index,
            closure.upvalues.clone(),
            call_site.frame_chunks.clone(),
        ),
        StackValue::Value(RuntimeValue::Closure(vc)) => {
            if !vc.bound_args.is_empty() {
                // `args` is a caller-owned pooled buffer. Prepend into a second pooled buffer,
                // then immediately return the emptied original one instead of dropping its
                // allocation on every `partial` call.
                let mut combined = execution.limits.take_stack();
                combined.extend(vc.bound_args.iter().cloned().map(StackValue::Value));
                combined.append(args);
                std::mem::swap(args, &mut combined);
                execution.limits.recycle_stack(combined);
            }
            if !Shared::ptr_eq(&vc.chunks, chunks) {
                // A closure from another chunk pool (e.g. an earlier session query) is indexed
                // against its own chunks, so the callee cannot resolve a bare stack closure.
                for arg in args.iter_mut() {
                    if let StackValue::Closure(closure) = arg {
                        *arg = StackValue::Value(into_runtime_value(StackValue::Closure(closure.clone()), chunks));
                    }
                }
            }
            (
                &vc.chunks,
                vc.chunk_index,
                vc.upvalues.clone(),
                Some(Shared::clone(&vc.chunks)),
            )
        }
        other => {
            let value = into_runtime_value(other.clone(), chunks);
            return Err(locate(call_site.chunk, call_site.ip, VmError::not_callable(&value)));
        }
    };
    let callee_chunk = &callee_chunks[callee_chunk_index as usize];
    let mut callee_locals = execution
        .limits
        .take_locals(callee_chunk.local_count, callee_chunk.captured_local_slots());
    let mut self_value = call_site.locals.get(SELF_SLOT);
    if !Shared::ptr_eq(callee_chunks, chunks)
        && let StackValue::Closure(closure) = self_value
    {
        self_value = StackValue::Value(into_runtime_value(StackValue::Closure(closure), chunks));
    }
    callee_locals.set(SELF_SLOT, self_value);

    let frame = bind_params(
        &callee_chunk.param_shape,
        args,
        callee_locals,
        callee_upvalues,
        callee_chunk_index,
        &mut ParameterContext {
            chunks: callee_chunks,
            frame_chunks: callee_frame_chunks,
            limits: execution.limits,
        },
    )
    .map_err(|e| locate(call_site.chunk, call_site.ip, e))?;
    Ok(frame_or_coroutine(frame, callee_chunks, &execution.token_arena))
}

fn resume_arity_mismatch(name: &str, expected: u8, actual: usize) -> VmError {
    builtin::Error::InvalidNumberOfArguments(name.to_string(), expected, actual.try_into().unwrap_or(u8::MAX)).into()
}

pub(super) fn call_fixed_closure_from_stack(
    call: FixedClosureCall<'_>,
    stack: &mut Vec<StackValue>,
    call_site: CallSite<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &mut ExecutionContext<'_>,
) -> VmResult<Frame> {
    call_fixed_chunk_from_stack(
        FixedChunkCall {
            chunk_index: call.closure.chunk_index,
            upvalues: call.closure.upvalues.clone(),
            argc: call.argc,
            remove_callee: call.remove_callee,
        },
        stack,
        call_site,
        chunks,
        execution,
    )
}

/// Builds a fixed-arity closure frame from one local argument without using the operand stack.
pub(super) fn call_fixed_closure_from_local(
    closure: &Closure,
    argument: StackValue,
    call_site: CallSite<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &mut ExecutionContext<'_>,
) -> VmResult<Frame> {
    let callee_chunk = &chunks[closure.chunk_index as usize];
    let Some(arity) = callee_chunk.param_shape.fixed_required_arity() else {
        return Err(locate(
            call_site.chunk,
            call_site.ip,
            VmError::Corrupt("fixed call has non-fixed parameters"),
        ));
    };
    if arity != 1 && arity != 2 {
        return Err(locate(
            call_site.chunk,
            call_site.ip,
            VmError::arity_mismatch(callee_chunk.function_name, arity, 1),
        ));
    }
    let mut callee_locals = execution
        .limits
        .take_locals(callee_chunk.local_count, callee_chunk.captured_local_slots());
    let self_value = call_site.locals.get(SELF_SLOT);
    callee_locals.set(SELF_SLOT, self_value.clone());
    if arity == 2 {
        callee_locals.set(SELF_SLOT + 1, self_value);
        callee_locals.set(SELF_SLOT + 2, argument);
    } else {
        callee_locals.set(SELF_SLOT + 1, argument);
    }
    Ok(Frame::new(
        closure.chunk_index,
        call_site.frame_chunks.clone(),
        callee_locals,
        closure.upvalues.clone(),
        !callee_chunk.captures_local_slots(),
        Continuation::Push,
    ))
}

/// Builds a frame for a capture-free fixed-arity chunk. `CallStatic` uses this path so it does
/// not need to load or clone the closure stored in the defining local slot.
pub(super) fn call_static_chunk_from_stack(
    chunk_index: u16,
    argc: u16,
    stack: &mut Vec<StackValue>,
    call_site: CallSite<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &mut ExecutionContext<'_>,
) -> VmResult<Frame> {
    call_fixed_chunk_from_stack(
        FixedChunkCall {
            chunk_index,
            upvalues: None,
            argc,
            remove_callee: false,
        },
        stack,
        call_site,
        chunks,
        execution,
    )
}

/// Builds a recursive frame using the current frame's captured environment directly.
pub(super) fn call_self_chunk_from_stack(
    chunk_index: u16,
    upvalues: Option<Shared<Vec<Cell>>>,
    argc: u16,
    stack: &mut Vec<StackValue>,
    call_site: CallSite<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &mut ExecutionContext<'_>,
) -> VmResult<CallStep> {
    let frame = call_fixed_chunk_from_stack(
        FixedChunkCall {
            chunk_index,
            upvalues,
            argc,
            remove_callee: false,
        },
        stack,
        call_site,
        chunks,
        execution,
    )?;
    Ok(frame_or_coroutine(frame, chunks, &execution.token_arena))
}

fn call_fixed_chunk_from_stack(
    call: FixedChunkCall,
    stack: &mut Vec<StackValue>,
    call_site: CallSite<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &mut ExecutionContext<'_>,
) -> VmResult<Frame> {
    let callee_chunk = &chunks[call.chunk_index as usize];
    let Some(arity) = callee_chunk.param_shape.fixed_required_arity() else {
        return Err(locate(
            call_site.chunk,
            call_site.ip,
            VmError::Corrupt("fixed call has non-fixed parameters"),
        ));
    };
    let argc = call.argc as usize;
    let uses_implicit_self = arity > 0 && argc + 1 == arity;
    if argc != arity && !uses_implicit_self {
        return Err(locate(
            call_site.chunk,
            call_site.ip,
            VmError::arity_mismatch(callee_chunk.function_name, arity, argc),
        ));
    }
    if stack.len() < argc + usize::from(call.remove_callee) {
        return Err(locate(
            call_site.chunk,
            call_site.ip,
            VmError::Corrupt("stack underflow in fixed closure call"),
        ));
    }

    call_known_fixed_chunk_from_stack(
        KnownFixedChunkCall {
            chunk_index: call.chunk_index,
            upvalues: call.upvalues,
            argc: call.argc,
            uses_implicit_self,
            remove_callee: call.remove_callee,
        },
        stack,
        call_site,
        chunks,
        execution,
    )
}

/// Builds a frame for a direct fixed-arity call whose parameter form was established while
/// compiling bytecode. The verifier ensures the opcode agrees with the target chunk.
pub(super) fn call_known_fixed_chunk_from_stack(
    call: KnownFixedChunkCall,
    stack: &mut Vec<StackValue>,
    call_site: CallSite<'_>,
    chunks: &Shared<Vec<Chunk>>,
    execution: &mut ExecutionContext<'_>,
) -> VmResult<Frame> {
    let callee_chunk = &chunks[call.chunk_index as usize];
    let argc = call.argc as usize;
    if stack.len() < argc + usize::from(call.remove_callee) {
        return Err(locate(
            call_site.chunk,
            call_site.ip,
            VmError::Corrupt("stack underflow in fixed closure call"),
        ));
    }

    let mut callee_locals = execution
        .limits
        .take_locals(callee_chunk.local_count, callee_chunk.captured_local_slots());
    let self_value = call_site.locals.get(SELF_SLOT);
    let first_arg_slot = if call.uses_implicit_self {
        callee_locals.set(SELF_SLOT, self_value.clone());
        callee_locals.set(SELF_SLOT + 1, self_value);
        SELF_SLOT as usize + 2
    } else {
        callee_locals.set(SELF_SLOT, self_value);
        SELF_SLOT as usize + 1
    };
    for offset in (0..argc).rev() {
        let Some(value) = stack.pop() else {
            recycle_locals_if_possible(execution.limits, callee_locals, callee_chunk.captures_local_slots());
            return Err(locate(
                call_site.chunk,
                call_site.ip,
                VmError::Corrupt("stack underflow while binding fixed-call arguments"),
            ));
        };
        callee_locals.set((first_arg_slot + offset) as u16, value);
    }
    if call.remove_callee && stack.pop().is_none() {
        recycle_locals_if_possible(execution.limits, callee_locals, callee_chunk.captures_local_slots());
        return Err(locate(
            call_site.chunk,
            call_site.ip,
            VmError::Corrupt("stack underflow while removing fixed-call callee"),
        ));
    }
    Ok(Frame::new(
        call.chunk_index,
        call_site.frame_chunks.clone(),
        callee_locals,
        call.upvalues,
        !callee_chunk.captures_local_slots(),
        Continuation::Push,
    ))
}

/// Builds a frame for a verified zero-argument direct call without entering the generic
/// fixed-call binder.
pub(super) fn call_exact_fixed_chunk_0(
    target: ExactCallTarget<'_>,
    upvalues: Option<Shared<Vec<Cell>>>,
    call_site: CallSite<'_>,
    execution: &mut ExecutionContext<'_>,
) -> Frame {
    let mut callee_locals = execution
        .limits
        .take_locals(target.local_count, target.captured_local_slots);
    callee_locals.set(SELF_SLOT, call_site.locals.get(SELF_SLOT));
    exact_fixed_frame(target, call_site.frame_chunks.clone(), callee_locals, upvalues)
}

/// Builds a frame for a verified one-argument direct call without a parameter-binding loop.
pub(super) fn call_exact_fixed_chunk_1(
    target: ExactCallTarget<'_>,
    upvalues: Option<Shared<Vec<Cell>>>,
    stack: &mut Vec<StackValue>,
    call_site: CallSite<'_>,
    execution: &mut ExecutionContext<'_>,
) -> VmResult<Frame> {
    let Some(argument) = stack.pop() else {
        return Err(locate(
            call_site.chunk,
            call_site.ip,
            VmError::Corrupt("stack underflow in one-argument exact fixed call"),
        ));
    };
    let mut callee_locals = execution
        .limits
        .take_locals(target.local_count, target.captured_local_slots);
    callee_locals.set(SELF_SLOT, call_site.locals.get(SELF_SLOT));
    callee_locals.set(SELF_SLOT + 1, argument);
    Ok(exact_fixed_frame(
        target,
        call_site.frame_chunks.clone(),
        callee_locals,
        upvalues,
    ))
}

/// Builds a frame for a verified two-argument direct call without a parameter-binding loop.
pub(super) fn call_exact_fixed_chunk_2(
    target: ExactCallTarget<'_>,
    upvalues: Option<Shared<Vec<Cell>>>,
    stack: &mut Vec<StackValue>,
    call_site: CallSite<'_>,
    execution: &mut ExecutionContext<'_>,
) -> VmResult<Frame> {
    let Some(second_argument) = stack.pop() else {
        return Err(locate(
            call_site.chunk,
            call_site.ip,
            VmError::Corrupt("stack underflow in two-argument exact fixed call"),
        ));
    };
    let Some(first_argument) = stack.pop() else {
        stack.push(second_argument);
        return Err(locate(
            call_site.chunk,
            call_site.ip,
            VmError::Corrupt("stack underflow in two-argument exact fixed call"),
        ));
    };
    let mut callee_locals = execution
        .limits
        .take_locals(target.local_count, target.captured_local_slots);
    callee_locals.set(SELF_SLOT, call_site.locals.get(SELF_SLOT));
    callee_locals.set(SELF_SLOT + 1, first_argument);
    callee_locals.set(SELF_SLOT + 2, second_argument);
    Ok(exact_fixed_frame(
        target,
        call_site.frame_chunks.clone(),
        callee_locals,
        upvalues,
    ))
}

fn exact_fixed_frame(
    target: ExactCallTarget<'_>,
    frame_chunks: Option<Shared<Vec<Chunk>>>,
    callee_locals: Locals,
    upvalues: Option<Shared<Vec<Cell>>>,
) -> Frame {
    Frame::new(
        target.chunk_index,
        frame_chunks,
        callee_locals,
        upvalues,
        target.captured_local_slots.is_empty(),
        Continuation::Push,
    )
}

/// Binds `args` and returns the next `Frame` to push: the callee's body, or (if a missing
/// argument needs its default) the default-value expression to run first.
fn bind_params(
    shape: &ParamShape,
    args: &mut Vec<StackValue>,
    mut callee_locals: Locals,
    callee_upvalues: Option<Shared<Vec<Cell>>>,
    callee_chunk_index: u16,
    context: &mut ParameterContext<'_, '_>,
) -> VmResult<Frame> {
    if let Some(arity) = shape.fixed_required_arity() {
        bind_fixed_required_params(
            arity,
            args,
            &mut callee_locals,
            context.chunks,
            context.chunks[callee_chunk_index as usize].function_name,
        )?;
        return Ok(build_callee_frame(
            callee_locals,
            callee_upvalues,
            callee_chunk_index,
            context,
        ));
    }

    let arg_count = args.len();
    let param_count = shape.bindings.len();
    let use_self_param = parameter_uses_implicit_self(shape, arg_count)
        .map_err(|e| e.with_arity_name(context.chunks[callee_chunk_index as usize].function_name))?;

    // `VecDeque::from(Vec)` transfers the caller's pooled allocation without reallocating.
    let remaining_args = VecDeque::from(std::mem::take(args));
    let mut start_index = 0;
    if use_self_param && let Some(binding) = shape.bindings.first() {
        let self_value = current_self(&callee_locals, context.chunks);
        callee_locals.set(binding.slot(), StackValue::Value(self_value));
        start_index = 1;
    }

    resume_bind_params(
        shape,
        BindingState {
            remaining_args,
            callee_locals,
            callee_upvalues,
            callee_chunk_index,
            next_index: start_index,
            arg_count,
            param_count,
        },
        context,
    )
}

/// Stores a completed default-value expression's result and resumes binding.
pub(super) fn apply_pending(
    mut pending: PendingCall,
    value: StackValue,
    execution: &mut ExecutionContext<'_>,
) -> VmResult<Frame> {
    pending.callee_locals.set(pending.target_slot, value);
    let PendingCall {
        callee_locals,
        callee_locals_reusable: _,
        callee_upvalues,
        callee_chunk_index,
        callee_chunks,
        remaining_args,
        target_slot: _,
        next_index,
        arg_count,
        param_count,
    } = pending;
    let shape = &callee_chunks[callee_chunk_index as usize].param_shape;
    let mut context = ParameterContext {
        chunks: &callee_chunks,
        frame_chunks: Some(Shared::clone(&callee_chunks)),
        limits: execution.limits,
    };
    resume_bind_params(
        shape,
        BindingState {
            remaining_args,
            callee_locals,
            callee_upvalues,
            callee_chunk_index,
            next_index,
            arg_count,
            param_count,
        },
        &mut context,
    )
}

/// A callee part-way through binding its parameters.
struct BindingState {
    remaining_args: VecDeque<StackValue>,
    callee_locals: Locals,
    callee_upvalues: Option<Shared<Vec<Cell>>>,
    callee_chunk_index: u16,
    /// Index into `shape.bindings` of the next parameter to bind.
    next_index: usize,
    arg_count: usize,
    param_count: usize,
}

/// Resumes binding `shape.bindings[state.next_index..]`.
fn resume_bind_params(
    shape: &ParamShape,
    state: BindingState,
    context: &mut ParameterContext<'_, '_>,
) -> VmResult<Frame> {
    let BindingState {
        mut remaining_args,
        mut callee_locals,
        callee_upvalues,
        callee_chunk_index,
        next_index,
        arg_count,
        param_count,
    } = state;
    for (index, binding) in shape.bindings.iter().enumerate().skip(next_index) {
        match binding {
            ParamBinding::Variadic(slot) => {
                let collected: Vec<RuntimeValue> = remaining_args
                    .drain(..)
                    .map(|arg| into_runtime_value(arg, context.chunks))
                    .collect();
                callee_locals.set(*slot, StackValue::Value(RuntimeValue::Array(Shared::new(collected))));
            }
            ParamBinding::Required(slot) => {
                let Some(value) = remaining_args.pop_front() else {
                    return Err(VmError::arity_mismatch(
                        context.chunks[callee_chunk_index as usize].function_name,
                        param_count,
                        arg_count,
                    ));
                };
                callee_locals.set(*slot, value);
            }
            ParamBinding::Optional(slot, default_chunk, default_upvalues) => {
                if let Some(value) = remaining_args.pop_front() {
                    callee_locals.set(*slot, value);
                } else {
                    let captured = capture_upvalues(
                        default_upvalues,
                        &callee_locals,
                        SelfClosure {
                            chunk_index: callee_chunk_index,
                            chunk: &context.chunks[callee_chunk_index as usize],
                            upvalues: &callee_upvalues,
                        },
                    );
                    let default_chunk_ref = &context.chunks[*default_chunk as usize];
                    let mut default_locals = context
                        .limits
                        .take_locals(default_chunk_ref.local_count, default_chunk_ref.captured_local_slots());
                    default_locals.set(SELF_SLOT, callee_locals.get(SELF_SLOT));
                    let callee_locals_reusable = !context.chunks[callee_chunk_index as usize].captures_local_slots();
                    let pending = PendingCall {
                        callee_locals,
                        callee_locals_reusable,
                        callee_upvalues,
                        callee_chunk_index,
                        callee_chunks: Shared::clone(context.chunks),
                        remaining_args,
                        target_slot: *slot,
                        next_index: index + 1,
                        arg_count,
                        param_count,
                    };
                    return Ok(Frame::new(
                        *default_chunk,
                        Some(Shared::clone(context.chunks)),
                        default_locals,
                        (!captured.is_empty()).then(|| Shared::new(captured)),
                        !default_chunk_ref.captures_local_slots(),
                        Continuation::Deferred(Box::new(DeferredContinuation::ResumeBindParams(pending))),
                    ));
                }
            }
        }
    }
    let frame = build_callee_frame(callee_locals, callee_upvalues, callee_chunk_index, context);
    // Convert back without reallocating so the dynamic-call argument buffer is reusable.
    context.limits.recycle_stack(remaining_args.into());
    Ok(frame)
}

fn build_callee_frame(
    callee_locals: Locals,
    callee_upvalues: Option<Shared<Vec<Cell>>>,
    callee_chunk_index: u16,
    context: &mut ParameterContext<'_, '_>,
) -> Frame {
    let reusable = !context.chunks[callee_chunk_index as usize].captures_local_slots();
    Frame::new(
        callee_chunk_index,
        context.frame_chunks.take(),
        callee_locals,
        callee_upvalues,
        reusable,
        Continuation::Push,
    )
}

/// Returns a frame to the allocation pool when no closure can retain its local cells.
fn recycle_locals_if_possible(limits: &mut super::frame::ExecutionLimits, locals: Locals, captures_local_slots: bool) {
    if !captures_local_slots {
        limits.recycle_locals(locals);
    }
}

fn fixed_first_arg_slot(arity: usize, arg_count: usize) -> Option<usize> {
    if arg_count == arity {
        Some(SELF_SLOT as usize + 1)
    } else if arity > 0 && arg_count == arity - 1 {
        Some(SELF_SLOT as usize + 2)
    } else {
        None
    }
}

fn bind_fixed_required_params(
    arity: usize,
    args: &mut Vec<StackValue>,
    callee_locals: &mut Locals,
    chunks: &Shared<Vec<Chunk>>,
    name: Option<Ident>,
) -> VmResult<()> {
    let arg_count = args.len();
    let Some(first_arg_slot) = fixed_first_arg_slot(arity, arg_count) else {
        return Err(VmError::arity_mismatch(name, arity, arg_count));
    };
    if arg_count != arity {
        callee_locals.set(SELF_SLOT + 1, StackValue::Value(current_self(callee_locals, chunks)));
    }

    // `drain` (rather than `into_iter`) leaves `args`'s allocation for the caller to recycle.
    for (offset, value) in args.drain(..).enumerate() {
        callee_locals.set((first_arg_slot + offset) as u16, value);
    }
    Ok(())
}

fn parameter_uses_implicit_self(shape: &ParamShape, arg_count: usize) -> VmResult<bool> {
    let parameter_count = shape.bindings.len();
    implicit_self_decision(parameter_count, shape.required, shape.has_variadic, arg_count).ok_or_else(|| {
        VmError::arity_mismatch(
            None,
            if shape.has_variadic {
                shape.required
            } else {
                parameter_count
            },
            arg_count,
        )
    })
}

fn implicit_self_decision(
    parameter_count: usize,
    required: usize,
    has_variadic: bool,
    arg_count: usize,
) -> Option<bool> {
    if arg_count >= required && (has_variadic || arg_count <= parameter_count) {
        Some(false)
    } else if arg_count.saturating_add(1) >= required && arg_count < parameter_count {
        Some(true)
    } else {
        None
    }
}

// Keep out of the dispatch loop to avoid code bloat.
#[inline(never)]
pub(super) fn call_builtin(
    ident: &Ident,
    args: &[RuntimeValue],
    self_value: &RuntimeValue,
    env: &VmEnv,
    host_functions: &HostFunctions,
) -> VmResult<RuntimeValue> {
    call_builtin_args(ident, args.iter().cloned().collect(), self_value, env, host_functions)
}

pub(super) fn call_builtin_args(
    ident: &Ident,
    args: Args,
    self_value: &RuntimeValue,
    env: &VmEnv,
    host_functions: &HostFunctions,
) -> VmResult<RuntimeValue> {
    #[cfg(feature = "profile")]
    crate::profile::enter(*ident);
    let result = call_builtin_args_inner(ident, args, self_value, env, host_functions);
    #[cfg(feature = "profile")]
    crate::profile::exit();
    result
}

fn call_builtin_args_inner(
    ident: &Ident,
    args: Args,
    self_value: &RuntimeValue,
    env: &VmEnv,
    host_functions: &HostFunctions,
) -> VmResult<RuntimeValue> {
    // Builtins keep precedence over host functions of the same name.
    let Some(builtin_fn) = builtin::get_builtin_functions(ident) else {
        if let Some(host_fn) = host_functions.get(ident) {
            return std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| host_fn.call(&args)))
                .unwrap_or_else(|payload| Err(HostFunctionError::new(format!("panic: {}", panic_message(&*payload)))))
                .map_err(|e| VmError::Host(*ident, e.message().into()));
        }
        // Keep the VM's existing error shape for unknown function names.
        return Err(builtin::Error::NotDefined(ident.to_string(), Vec::new()).into());
    };
    builtin::eval_resolved_builtin(builtin_fn, self_value, ident, args, env).map_err(VmError::from)
}

pub(super) fn negate_ident() -> &'static Ident {
    use std::sync::LazyLock;
    static NEGATE: LazyLock<Ident> = LazyLock::new(|| Ident::new(builtins::NEGATE));
    &NEGATE
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    fn implicit_self_needs_a_parameter_to_take() {
        let (parameter_count, required, arg_count): (usize, usize, usize) = (kani::any(), kani::any(), kani::any());
        let has_variadic: bool = kani::any();
        if implicit_self_decision(parameter_count, required, has_variadic, arg_count) == Some(true) {
            assert!(arg_count < parameter_count);
            assert!(arg_count.saturating_add(1) >= required);
            assert!(!(arg_count >= required && (has_variadic || arg_count <= parameter_count)));
        }
    }

    /// For a fixed-arity shape, `bind_params` takes the fixed path, and both paths accept the same
    /// argument counts and agree on whether `self` is implicit.
    #[kani::proof]
    fn fixed_binder_agrees_with_implicit_self_decision() {
        let arity: usize = kani::any();
        let arg_count: usize = kani::any();
        let decision = implicit_self_decision(arity, arity, false, arg_count);
        let slot = fixed_first_arg_slot(arity, arg_count);
        assert_eq!(decision.is_some(), slot.is_some());
        if let Some(uses_self) = decision {
            assert_eq!(uses_self, arg_count != arity);
        }
    }

    /// Every slot `bind_fixed_required_params` writes is below `local_count` and fits a `u16`.
    #[kani::proof]
    fn fixed_param_slots_stay_in_the_frame() {
        let local_count: u16 = kani::any();
        let arity: usize = kani::any();
        let arg_count: usize = kani::any();
        // `verify_frame_layout` puts the last parameter in slot `SELF_SLOT + arity`, and every binding
        // slot is checked against `local_count`.
        kani::assume(arity == 0 || usize::from(local_count) > usize::from(SELF_SLOT) + arity);
        kani::assume(usize::from(local_count) > usize::from(SELF_SLOT));
        let Some(first) = fixed_first_arg_slot(arity, arg_count) else {
            return;
        };
        if arg_count != arity {
            assert!(usize::from(SELF_SLOT) + 1 < usize::from(local_count));
        }
        let offset: usize = kani::any_where(|offset: &usize| *offset < arg_count);
        let slot = first + offset;
        assert!(slot < usize::from(local_count));
        assert_eq!(slot as u16 as usize, slot);
    }
}
