//! Lets a loop's value stop pinning the local it was read from.
//!
//! A loop body's value is stored in `self` for the next iteration, so a trailing `acc` leaves
//! `self` sharing the array `acc` holds, and the next `acc += [x]` has to copy it. Two rewrites
//! remove that:
//!
//! - `MaybeAutoCall` right after a read of a local that never holds a callable does nothing, so it
//!   goes. It would otherwise count as a read of `self`.
//! - Where `self` is dead on a loop edge (no instruction can read it before it is overwritten),
//!   `self` is cleared, so the stored value no longer shares the local's array. Only loops that
//!   also update that local in place get this.

use crate::runtime::runtime_value::RuntimeValue;
use crate::tarn::bytecode::{Chunk, LineEntry, OpCode, jump_target};
use crate::tarn::index::Slot;
use crate::tarn::last_use::{BitRows, liveness, successors_of};
use crate::tarn::peephole::{compact, jump_targets, rewrite_targets, token_at};
use std::collections::BTreeMap;

/// Applies both rewrites to every chunk. `seeded` is the number of slots the host fills in
/// before the entry chunk runs.
pub(crate) fn release_dead_self(chunks: &mut [Chunk], seeded: usize) {
    for (index, chunk) in chunks.iter_mut().enumerate() {
        remove_noop_auto_calls(chunk, if index == 0 { seeded } else { 0 });
        clear_dead_self_in_loops(chunk);
    }
}

/// Drops `MaybeAutoCall` after a read of a local whose every write stores a non-callable value.
fn remove_noop_auto_calls(chunk: &mut Chunk, seeded: usize) {
    if !chunk.code.iter().any(|op| matches!(op, OpCode::MaybeAutoCall)) {
        return;
    }

    let plain = never_callable_slots(chunk, seeded);
    let targets = jump_targets(&chunk.code);
    let keep: Vec<bool> = (0..chunk.code.len())
        .map(|pc| {
            !(pc > 0
                && matches!(chunk.code[pc], OpCode::MaybeAutoCall)
                && !targets.contains(&pc)
                && matches!(chunk.code[pc - 1], OpCode::GetLocal(slot) | OpCode::TakeLocal(slot) if plain[usize::from(slot)]))
        })
        .collect();

    if keep.iter().all(|keep| *keep) {
        return;
    }

    let old_code = std::mem::take(&mut chunk.code);
    let old_lines = std::mem::take(&mut chunk.lines);

    compact(chunk, old_code, &old_lines, &keep);
}

/// Slots that can only hold an array or a plain constant, so reading one never yields a callable.
///
/// A slot qualifies when every instruction naming it is a read, an in-place update, an add of a
/// fresh array, or a store of a fresh array or a plain constant. Parameters, host-seeded slots and captured slots never
/// qualify.
fn never_callable_slots(chunk: &Chunk, seeded: usize) -> Vec<bool> {
    let mut plain = vec![true; usize::from(chunk.local_count)];
    let mut exclude = |slot: Slot| {
        if let Some(entry) = plain.get_mut(usize::from(slot)) {
            *entry = false;
        }
    };

    for slot in 0..=seeded {
        exclude(Slot::saturating_from_position(slot));
    }

    for binding in &chunk.param_shape.bindings {
        exclude(binding.slot());
    }

    for slot in chunk.captured_local_slots() {
        exclude(*slot);
    }

    let targets = jump_targets(&chunk.code);

    for (pc, op) in chunk.code.iter().enumerate() {
        match op {
            OpCode::GetLocal(_)
            | OpCode::TakeLocal(_)
            | OpCode::SetIndexLocal(_)
            | OpCode::ArrayLenLocal(_)
            | OpCode::UpdateLocalNumberConst { .. }
            | OpCode::BinaryLocalNumberConst { .. }
            | OpCode::JumpIfFalseLocalNumberConst { .. } => {}
            // `None + fn` is the function, so only adding a fresh array keeps the local plain.
            OpCode::AddAssignLocal(_)
                if pc > 0
                    && !targets.contains(&pc)
                    && matches!(chunk.code[pc - 1], OpCode::ArrayNew | OpCode::ArrayPush) => {}
            OpCode::SetLocal(_)
                if pc > 0
                    && !targets.contains(&pc)
                    && matches!(chunk.code[pc - 1], OpCode::ArrayNew | OpCode::ArrayPush) => {}
            OpCode::SetLocalConst { constant, .. }
                if matches!(
                    chunk.constants.get(usize::from(*constant)),
                    Some(
                        RuntimeValue::Number(_)
                            | RuntimeValue::String(_)
                            | RuntimeValue::Boolean(_)
                            | RuntimeValue::None
                    )
                ) => {}
            other => other.clone().for_each_local_slot_mut(|slot| exclude(*slot)),
        }
    }
    plain
}

/// Whether `op` can depend on the value of `self` without naming slot 0: a call hands `self` to
/// its callee, and a builtin takes it as a missing first argument. Anything not listed counts.
fn may_read_self_implicitly(op: &OpCode) -> bool {
    !matches!(
        op,
        OpCode::Const(_)
            | OpCode::PushNone
            | OpCode::GetLocal(_)
            | OpCode::TakeLocal(_)
            | OpCode::SetLocal(_)
            | OpCode::SetLocalConst { .. }
            | OpCode::CopyLocal { .. }
            | OpCode::MoveLocal { .. }
            | OpCode::Pop
            | OpCode::Dup
            | OpCode::Jump(_)
            | OpCode::JumpIfFalse(_)
            | OpCode::JumpIfTrue(_)
            | OpCode::Add
            | OpCode::Sub
            | OpCode::Mul
            | OpCode::Div
            | OpCode::Mod
            | OpCode::Eq
            | OpCode::Ne
            | OpCode::Lt
            | OpCode::Le
            | OpCode::Gt
            | OpCode::Ge
            | OpCode::BinaryLocalLocal { .. }
            | OpCode::BinaryLocalConst { .. }
            | OpCode::BinaryLocalNumberConst { .. }
            | OpCode::UpdateLocalConst { .. }
            | OpCode::UpdateLocalNumberConst { .. }
            | OpCode::UpdateLocalLocal { .. }
            | OpCode::JumpIfFalseLocalLocal { .. }
            | OpCode::JumpIfFalseLocalConst { .. }
            | OpCode::JumpIfFalseLocalNumberConst { .. }
            | OpCode::ArrayNew
            | OpCode::ArrayNewWithCapacityLocal(_)
            | OpCode::ArrayPush
            | OpCode::AddAssignLocal(_)
            | OpCode::SetIndexLocal(_)
            | OpCode::ArrayLen
            | OpCode::ArrayGetAt
            | OpCode::ArrayLenLocal(_)
            | OpCode::ArrayGetLocalAt { .. }
            | OpCode::Return
            | OpCode::ReturnLocal(_)
            | OpCode::ReturnBinaryLocalLocal { .. }
            | OpCode::ReturnBinaryLocalConst { .. }
            | OpCode::ReturnBinaryLocalNumberConst { .. }
    ) && !is_debug_marker(op)
}

#[cfg(feature = "debugger")]
fn is_debug_marker(op: &OpCode) -> bool {
    matches!(
        op,
        OpCode::StmtBoundary(_) | OpCode::SyncCallNode(_) | OpCode::Breakpoint(_)
    )
}

#[cfg(not(feature = "debugger"))]
fn is_debug_marker(_: &OpCode) -> bool {
    false
}

/// Inserts `PushNone; SetLocal(self)` on loop edges where `self` is dead, for loops that store a
/// local's value into `self`.
fn clear_dead_self_in_loops(chunk: &mut Chunk) {
    if chunk.captured_local_slots().contains(&Slot::SELF) {
        return;
    }

    let loops = aliasing_loops(chunk);

    if loops.is_empty() {
        return;
    }

    let len = chunk.code.len();
    let mut reads = BitRows::new(len, 1);
    let mut writes = BitRows::new(len, 1);
    let mut operands = Vec::new();

    for (pc, op) in chunk.code.iter().enumerate() {
        match op {
            OpCode::SetLocal(Slot::SELF) | OpCode::SetLocalConst { local: Slot::SELF, .. } => writes.insert(pc, 0),
            _ => {
                operands.clear();
                op.clone().for_each_local_slot_mut(|slot| operands.push(*slot));
                if may_read_self_implicitly(op) || operands.contains(&Slot::SELF) {
                    reads.insert(pc, 0);
                }
            }
        }
    }

    let live_in = liveness(chunk, &reads, &writes);

    let mut inserts: BTreeMap<usize, Vec<OpCode>> = BTreeMap::new();
    let mut successors = Vec::new();

    for (pc, op) in chunk.code.iter().enumerate() {
        if !live_in.contains(pc, 0) {
            continue;
        }
        successors.clear();
        successors_of(pc, op, len, &mut successors);
        for &next in &successors {
            if !live_in.contains(next, 0) && loops.iter().any(|range| range.contains(&next)) {
                inserts.insert(next, vec![OpCode::PushNone, OpCode::SetLocal(Slot::SELF)]);
            }
        }
    }

    if !inserts.is_empty() {
        insert_before(chunk, &inserts);
    }
}

/// Pc ranges of loops whose body stores a local's value into `self` and updates that local in place.
fn aliasing_loops(chunk: &Chunk) -> Vec<std::ops::RangeInclusive<usize>> {
    let mut loops = Vec::new();

    for (pc, op) in chunk.code.iter().enumerate() {
        let mut backward_target = None;
        let mut single = |offset: &i32| {
            backward_target = jump_target(pc, *offset).filter(|target| *target <= pc);
        };

        match op {
            OpCode::Jump(offset)
            | OpCode::JumpIfFalse(offset)
            | OpCode::JumpIfTrue(offset)
            | OpCode::JumpIfFalseLocalLocal { offset, .. }
            | OpCode::JumpIfFalseLocalConst { offset, .. }
            | OpCode::JumpIfFalseLocalNumberConst { offset, .. } => single(offset),
            _ => {}
        }

        if let Some(start) = backward_target {
            let range = start..=pc;

            if range.clone().any(|at| is_updated_alias_store(chunk, at, &range)) {
                loops.push(range);
            }
        }
    }
    loops
}

/// `GetLocal(x)` immediately followed by a store to `self`, where the loop also updates `x` in
/// place. Without such an update there is nothing to copy, so clearing `self` would only cost.
fn is_updated_alias_store(chunk: &Chunk, pc: usize, range: &std::ops::RangeInclusive<usize>) -> bool {
    if pc == 0 || !matches!(chunk.code[pc], OpCode::SetLocal(Slot::SELF)) {
        return false;
    }

    let OpCode::GetLocal(aliased) = chunk.code[pc - 1] else {
        return false;
    };

    aliased != Slot::SELF
        && range.clone().any(|at| {
            matches!(
                &chunk.code[at],
                OpCode::AddAssignLocal(slot)
                    | OpCode::SetIndexLocal(slot)
                    | OpCode::TakeLocal(slot)
                    | OpCode::SetPathLocal { slot, .. }
                    | OpCode::AddAssignPathLocal { slot, .. } if *slot == aliased
            )
        })
}

/// Inserts `ops` before the instruction at each key, so jumps to that instruction run them too.
fn insert_before(chunk: &mut Chunk, inserts: &BTreeMap<usize, Vec<OpCode>>) {
    let old_code = std::mem::take(&mut chunk.code);
    let old_lines = std::mem::take(&mut chunk.lines);
    let mut map = Vec::with_capacity(old_code.len() + 1);
    let mut new_len = 0;

    for pc in 0..old_code.len() {
        map.push(new_len);
        new_len += inserts.get(&pc).map_or(0, Vec::len) + 1;
    }

    map.push(new_len);

    let mut code = Vec::with_capacity(new_len);
    let mut lines: Vec<LineEntry> = Vec::with_capacity(old_lines.len());
    let mut push = |code: &mut Vec<OpCode>, op: OpCode, token_id| {
        if lines.last().map(|entry| entry.token_id) != Some(token_id) {
            lines.push(LineEntry {
                pc_start: code.len(),
                token_id,
            });
        }
        code.push(op);
    };

    for (old_pc, op) in old_code.into_iter().enumerate() {
        let token_id = token_at(&old_lines, old_pc);
        for inserted in inserts.get(&old_pc).into_iter().flatten() {
            push(&mut code, inserted.clone(), token_id);
        }
        let new_pc = code.len();
        push(&mut code, rewrite_targets(op, old_pc, new_pc, &map), token_id);
    }

    chunk.code = code;
    chunk.lines = lines;
}

#[cfg(all(test, any(feature = "mqc", not(feature = "debugger"))))]
mod tests {
    use crate::arena::Arena;
    use crate::module::resolver::std_resolver::StdModuleResolver;
    use crate::runtime::host::HostFunctions;
    use crate::runtime::runtime_value::RuntimeValue;
    use crate::tarn::bytecode::OpCode;
    use crate::tarn::compiler::{
        CompileSeeds, CompiledProgram, ResolvedModuleVars, compile_uninstrumented_program_for_engine,
    };
    use crate::tarn::index::Slot;
    use crate::tarn::interpreter::run_with_globals;
    use crate::tarn::{Options, TokenArena};
    use crate::{ModuleLoader, Shared, SharedCell};
    use rstest::rstest;

    fn compile(source: &str) -> CompiledProgram {
        let token_arena: TokenArena = Shared::new(SharedCell::new(Arena::new(100)));
        let program = crate::parse(source, Shared::clone(&token_arena)).unwrap();
        compile_uninstrumented_program_for_engine(
            &program,
            token_arena,
            ModuleLoader::new(StdModuleResolver),
            CompileSeeds {
                seed_bindings: &[],
                seed_immutable: &[],
                external_globals: &[],
                preresolved_module_vars: &ResolvedModuleVars::default(),
                retained_bindings: &[],
            },
        )
        .unwrap()
    }

    fn run(source: &str) -> String {
        let compiled = compile(source);
        let value = run_with_globals(
            &compiled,
            RuntimeValue::None,
            &HostFunctions::default(),
            None,
            Options::default().max_call_stack_depth,
            &[],
        )
        .unwrap();
        value.to_string()
    }

    /// Stores of `None` into `self`. A loop that may not run has one on its skip path already.
    fn self_clears(compiled: &CompiledProgram) -> usize {
        compiled.chunks[0]
            .code
            .windows(2)
            .filter(|pair| matches!(pair, [OpCode::PushNone, OpCode::SetLocal(Slot::SELF)]))
            .count()
    }

    fn auto_calls(compiled: &CompiledProgram) -> usize {
        compiled
            .chunks
            .iter()
            .flat_map(|chunk| chunk.code.iter())
            .filter(|op| matches!(op, OpCode::MaybeAutoCall))
            .count()
    }

    #[rstest]
    #[case::trailing_local("var r = [] | var i = 0 | while (i < 3): r += [i] | i += 1 | r end | len(r)")]
    #[case::until("var r = [] | var i = 0 | until (i >= 3): r += [i] | i += 1 | r end | len(r)")]
    fn trailing_local_releases_self(#[case] source: &str) {
        assert_eq!(self_clears(&compile(source)), 2, "{source}");
        assert_eq!(run(source), "3");
    }

    #[rstest]
    #[case::value_of_loop("var r = [] | var i = 0 | while (i < 3): r += [i] | i += 1 | r end", "[0, 1, 2]")]
    #[case::value_after_loop_is_kept(
        "var r = [] | var i = 0 | var x = while (i < 3): r += [i] | i += 1 | r end | len(x) + len(r)",
        "6"
    )]
    #[case::zero_iterations("var r = [] | var i = 5 | while (i < 3): r += [i] | i += 1 | r end", "")]
    #[case::self_read_in_body(
        "var r = [] | var i = 0 | while (i < 3): r += [len(r)] | i += 1 | r end | r",
        "[0, 1, 2]"
    )]
    fn loop_value_is_unchanged(#[case] source: &str, #[case] expected: &str) {
        assert_eq!(run(source), expected, "{source}");
    }

    #[test]
    fn loop_that_never_updates_the_local_keeps_self() {
        let source = "var r = [] | var i = 0 | while (i < 3): i += 1 | r end | len(r)";
        assert_eq!(self_clears(&compile(source)), 1);
        assert_eq!(run(source), "0");
    }

    #[test]
    fn self_read_in_body_sees_the_previous_value() {
        let source = "var r = [] | var i = 0 | while (i < 3): i += 1 | r += [self] | r end | r";
        assert_eq!(run(source), "[, [], [, []]]");
    }

    #[test]
    fn auto_call_of_a_function_value_stays() {
        let source = "def f(): 7; | var g = f | var i = 0 | while (i < 2): i += 1 | g end";
        assert!(auto_calls(&compile(source)) > 0);
        assert_eq!(run(source), "7");
    }

    #[test]
    fn auto_call_of_an_array_local_is_removed() {
        let source = "var r = [] | var i = 0 | while (i < 3): r += [i] | i += 1 | r end";
        assert_eq!(auto_calls(&compile(source)), 0);
    }
}
