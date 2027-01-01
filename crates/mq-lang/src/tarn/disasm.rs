//! Builds a structured listing of compiled Tarn bytecode for `mq --dump-bytecode` and tests.
use super::index::{Slot, UpvalueIdx};
use super::nodes_split::{program_after_nodes, split_at_nodes};
#[cfg(feature = "mqc")]
use super::split_program::SplitProgram;
use super::{Error, bytecode, compiler};
use crate::Shared;
use crate::TokenArena;
use crate::ast::node::Node;
use crate::runtime::runtime_value::RuntimeValue;
use crate::token_location;
use crate::{ModuleLoader, ModuleResolver};
use serde::Serialize;

/// Compiled Tarn bytecode, one [`BytecodePhase`] per compiled program.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BytecodeDump {
    /// `main`, or `per-input` and `nodes aggregate` for a query that uses `nodes`.
    pub phases: Vec<BytecodePhase>,
}

/// The bytecode of one phase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BytecodePhase {
    /// Phase name.
    pub name: String,
    /// Chunk 0 is the entry point.
    pub chunks: Vec<BytecodeChunk>,
}

/// A function body or the entry point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BytecodeChunk {
    /// Position of the chunk in its phase.
    pub index: usize,
    /// Includes the implicit `self` slot.
    pub local_count: usize,
    /// Slot names by index.
    pub locals: Vec<String>,
    /// Upvalue names by index.
    pub upvalues: Vec<String>,
    /// Instructions in execution order.
    pub instructions: Vec<BytecodeInstruction>,
    /// Rendered as text and truncated when long.
    pub constants: Vec<String>,
}

/// One VM instruction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BytecodeInstruction {
    /// Instruction index within the chunk.
    pub pc: usize,
    /// Opcode name.
    pub opcode: String,
    /// Empty when the opcode has none.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub operands: String,
    /// Source position the instruction came from, if known.
    pub location: Option<BytecodeLocation>,
}

/// A one-based source position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BytecodeLocation {
    /// One-based line.
    pub line: usize,
    /// One-based column.
    pub column: usize,
}

/// Lists already-compiled bytecode, such as a loaded `.mqc` program.
#[cfg(feature = "mqc")]
pub(crate) fn dump_compiled_program(compiled: &SplitProgram, token_arena: &TokenArena) -> BytecodeDump {
    let phases = match &compiled.after {
        None => vec![build_phase("main", &compiled.program, token_arena)],
        Some(after) => vec![
            build_phase("per-input", &compiled.program, token_arena),
            build_phase("nodes aggregate", after, token_arena),
        ],
    };
    BytecodeDump { phases }
}

/// Compiles a program as the Engine VM path would and lists its bytecode.
pub(crate) fn dump_bytecode<R: ModuleResolver>(
    program: &[Shared<Node>],
    token_arena: TokenArena,
    module_loader: ModuleLoader<R>,
    global_bindings: &[(crate::Ident, RuntimeValue)],
) -> Result<BytecodeDump, Error> {
    let global_names: Vec<crate::Ident> = global_bindings.iter().map(|(ident, _)| *ident).collect();

    let Some((before, after)) = split_at_nodes(program) else {
        let compiled = compiler::compile_program_for_engine(
            program,
            token_arena.clone(),
            module_loader,
            &global_names,
            &compiler::ResolvedModuleVars::default(),
        )?;
        return Ok(BytecodeDump {
            phases: vec![build_phase("main", &compiled, &token_arena)],
        });
    };

    let input_compiled = compiler::compile_program_for_engine(
        before,
        token_arena.clone(),
        module_loader.clone(),
        &global_names,
        &compiler::ResolvedModuleVars::default(),
    )?;
    let aggregate_compiled = compiler::compile_program_for_engine(
        &program_after_nodes(before, after),
        token_arena.clone(),
        module_loader,
        &global_names,
        &compiler::ResolvedModuleVars::default(),
    )?;
    Ok(BytecodeDump {
        phases: vec![
            build_phase("per-input", &input_compiled, &token_arena),
            build_phase("nodes aggregate", &aggregate_compiled, &token_arena),
        ],
    })
}

fn build_phase(name: &str, compiled: &compiler::CompiledProgram, token_arena: &TokenArena) -> BytecodePhase {
    let chunks = compiled
        .chunks
        .iter()
        .enumerate()
        .map(|(index, chunk)| BytecodeChunk {
            index,
            local_count: usize::from(chunk.local_count),
            locals: slot_names(&chunk.local_names),
            upvalues: slot_names(&chunk.upvalue_names),
            instructions: chunk
                .code
                .iter()
                .enumerate()
                .map(|(pc, opcode)| {
                    let text = format_opcode(opcode, chunk, pc);
                    let (opcode, operands) = text.split_once(' ').unwrap_or((&text, ""));
                    BytecodeInstruction {
                        pc,
                        opcode: opcode.to_string(),
                        operands: operands.to_string(),
                        location: chunk.token_at(pc).map(|token_id| {
                            let (range, _) = token_location(token_arena, token_id);
                            BytecodeLocation {
                                line: range.start.line as usize + 1,
                                column: range.start.column as usize + 1,
                            }
                        }),
                    }
                })
                .collect(),
            constants: chunk.constants.iter().map(format_value).collect(),
        })
        .collect();

    BytecodePhase {
        name: name.to_string(),
        chunks,
    }
}

fn slot_names(names: &[crate::Ident]) -> Vec<String> {
    names
        .iter()
        .map(|name| {
            let name = name.to_string();
            if name.is_empty() { "self".to_string() } else { name }
        })
        .collect()
}

fn slot_ref(names: &[crate::Ident], slot: u16) -> String {
    match names.get(slot as usize) {
        Some(name) => {
            let name = name.to_string();
            if name.is_empty() {
                format!("{slot} (self)")
            } else {
                format!("{slot} ({name})")
            }
        }
        None => slot.to_string(),
    }
}

/// Renders a relative jump offset alongside the absolute instruction it targets.
fn jump_ref(pc: usize, offset: i32) -> String {
    match bytecode::jump_target(pc, offset) {
        Some(target) => format!("{offset:+} -> {target:04}"),
        None => format!("{offset:+} -> ??"),
    }
}

fn format_opcode(opcode: &bytecode::OpCode, chunk: &bytecode::Chunk, pc: usize) -> String {
    let local = |slot: Slot| slot_ref(&chunk.local_names, slot.raw());
    let upvalue = |index: UpvalueIdx| slot_ref(&chunk.upvalue_names, index.raw());
    match opcode {
        #[cfg(feature = "debugger")]
        bytecode::OpCode::StmtBoundary(_) => "StmtBoundary".to_string(),
        #[cfg(feature = "debugger")]
        bytecode::OpCode::SyncCallNode(_) => "SyncCallNode".to_string(),
        #[cfg(feature = "debugger")]
        bytecode::OpCode::Breakpoint(_) => "Breakpoint".to_string(),
        bytecode::OpCode::Const(index) => format!("Const {index}"),
        bytecode::OpCode::PushNone => "PushNone".to_string(),
        bytecode::OpCode::GetLocal(slot) => format!("GetLocal {}", local(*slot)),
        bytecode::OpCode::TakeLocal(slot) => format!("TakeLocal {}", local(*slot)),
        bytecode::OpCode::SetLocal(slot) => format!("SetLocal {}", local(*slot)),
        bytecode::OpCode::SetIndexLocal(slot) => format!("SetIndexLocal {}", local(*slot)),
        bytecode::OpCode::CheckPathLocal { slot, depth } => format!("CheckPathLocal {} depth={depth}", local(*slot)),
        bytecode::OpCode::SetPathLocal { slot, depth } => format!("SetPathLocal {} depth={depth}", local(*slot)),
        bytecode::OpCode::AddAssignPathLocal { slot, depth } => {
            format!("AddAssignPathLocal {} depth={depth}", local(*slot))
        }
        bytecode::OpCode::AddAssignLocal(slot) => format!("AddAssignLocal {}", local(*slot)),
        bytecode::OpCode::SetLocalAndCopy { source, destination } => {
            format!("SetLocalAndCopy {} -> {}", local(*source), local(*destination))
        }
        bytecode::OpCode::SetLocalAndCopyAndJump {
            source,
            destination,
            offset,
        } => format!(
            "SetLocalAndCopyAndJump {} -> {} {}",
            local(*source),
            local(*destination),
            jump_ref(pc, *offset)
        ),
        bytecode::OpCode::SetLocalConst { local: slot, constant } => {
            format!("SetLocalConst {} {constant}", local(*slot))
        }
        bytecode::OpCode::TeeLocal(slot) => format!("TeeLocal {}", local(*slot)),
        bytecode::OpCode::MoveLocal { source, destination } => {
            format!("MoveLocal {} -> {}", local(*source), local(*destination))
        }
        bytecode::OpCode::CopyLocal { source, destination } => {
            format!("CopyLocal {} -> {}", local(*source), local(*destination))
        }
        bytecode::OpCode::GetUpvalue(slot) => format!("GetUpvalue {}", upvalue(*slot)),
        bytecode::OpCode::SetUpvalue(slot) => format!("SetUpvalue {}", upvalue(*slot)),
        bytecode::OpCode::AddAssignUpvalue(slot) => format!("AddAssignUpvalue {}", upvalue(*slot)),
        bytecode::OpCode::PathUpvalue { index, depth, op } => {
            format!("PathUpvalue {} depth={depth} {op:?}", upvalue(*index))
        }
        bytecode::OpCode::GetLocalBelow { slot, below, take } => {
            let take = if *take { " take" } else { "" };
            format!("GetLocalBelow {}, below={below}{take}", local(*slot))
        }
        bytecode::OpCode::SetIndexUpvalue(slot) => format!("SetIndexUpvalue {}", upvalue(*slot)),
        bytecode::OpCode::MakeClosure(payload) => {
            format!("MakeClosure chunk {}, upvalues {}", payload.0, payload.1.len())
        }
        bytecode::OpCode::MakeStaticClosure(chunk) => format!("MakeStaticClosure chunk {chunk}"),
        bytecode::OpCode::Pop => "Pop".to_string(),
        bytecode::OpCode::Dup => "Dup".to_string(),
        bytecode::OpCode::Jump(offset) => format!("Jump {}", jump_ref(pc, *offset)),
        bytecode::OpCode::JumpIfFalse(offset) => format!("JumpIfFalse {}", jump_ref(pc, *offset)),
        bytecode::OpCode::JumpIfTrue(offset) => format!("JumpIfTrue {}", jump_ref(pc, *offset)),
        bytecode::OpCode::Add => "Add".to_string(),
        bytecode::OpCode::Sub => "Sub".to_string(),
        bytecode::OpCode::Mul => "Mul".to_string(),
        bytecode::OpCode::Div => "Div".to_string(),
        bytecode::OpCode::Mod => "Mod".to_string(),
        bytecode::OpCode::Eq => "Eq".to_string(),
        bytecode::OpCode::Ne => "Ne".to_string(),
        bytecode::OpCode::Lt => "Lt".to_string(),
        bytecode::OpCode::Le => "Le".to_string(),
        bytecode::OpCode::Gt => "Gt".to_string(),
        bytecode::OpCode::Ge => "Ge".to_string(),
        bytecode::OpCode::BinaryLocalLocal { op, left, right } => {
            format!("BinaryLocalLocal {op:?} {}, {}", local(*left), local(*right))
        }
        bytecode::OpCode::BinaryLocalConst {
            op,
            local: slot,
            constant,
        } => {
            format!("BinaryLocalConst {op:?} {}, const {constant}", local(*slot))
        }
        bytecode::OpCode::BinaryLocalNumberConst {
            op,
            local: slot,
            constant,
        } => format!("BinaryLocalNumberConst {op:?} {}, {constant}", local(*slot)),
        bytecode::OpCode::UpdateLocalConst {
            op,
            local: slot,
            constant,
        } => {
            format!("UpdateLocalConst {op:?} {}, const {constant}", local(*slot))
        }
        bytecode::OpCode::UpdateLocalNumberConst {
            op,
            local: slot,
            constant,
        } => format!("UpdateLocalNumberConst {op:?} {}, {constant}", local(*slot)),
        bytecode::OpCode::UpdateLocalLocal {
            op,
            local: destination,
            value,
        } => {
            format!("UpdateLocalLocal {op:?} {}, {}", local(*destination), local(*value))
        }
        bytecode::OpCode::JumpIfFalseLocalLocal {
            op,
            left,
            right,
            offset,
        } => {
            format!(
                "JumpIfFalseLocalLocal {op:?} {}, {} -> {}",
                local(*left),
                local(*right),
                jump_ref(pc, *offset)
            )
        }
        bytecode::OpCode::JumpIfFalseLocalConst {
            op,
            local: slot,
            constant,
            offset,
        } => {
            format!(
                "JumpIfFalseLocalConst {op:?} {}, const {constant} -> {}",
                local(*slot),
                jump_ref(pc, *offset)
            )
        }
        bytecode::OpCode::JumpIfFalseLocalNumberConst {
            op,
            local: slot,
            constant,
            offset,
        } => {
            format!(
                "JumpIfFalseLocalNumberConst {op:?} {}, {constant} -> {}",
                local(*slot),
                jump_ref(pc, *offset)
            )
        }
        bytecode::OpCode::Neg => "Neg".to_string(),
        bytecode::OpCode::Not => "Not".to_string(),
        bytecode::OpCode::Index => "Index".to_string(),
        bytecode::OpCode::ArrayNew => "ArrayNew".to_string(),
        bytecode::OpCode::ArrayNewWithCapacityLocal(slot) => {
            format!("ArrayNewWithCapacityLocal {}", local(*slot))
        }
        bytecode::OpCode::ArrayPush => "ArrayPush".to_string(),
        bytecode::OpCode::ArraySpread => "ArraySpread".to_string(),
        bytecode::OpCode::DictNew => "DictNew".to_string(),
        bytecode::OpCode::DictInsert => "DictInsert".to_string(),
        bytecode::OpCode::DictInsertKey(key) => format!("DictInsertKey {:?}", key.name()),
        bytecode::OpCode::DictSpread => "DictSpread".to_string(),
        bytecode::OpCode::ToForeachIterable => "ToForeachIterable".to_string(),
        bytecode::OpCode::ArrayLen => "ArrayLen".to_string(),
        bytecode::OpCode::ArrayGetAt => "ArrayGetAt".to_string(),
        bytecode::OpCode::ArrayLenLocal(slot) => format!("ArrayLenLocal {}", local(*slot)),
        bytecode::OpCode::ArrayGetLocalAt { array_slot, index_slot } => {
            format!("ArrayGetLocalAt {}, {}", local(*array_slot), local(*index_slot))
        }
        bytecode::OpCode::ForeachNext {
            array_slot,
            index_slot,
            value_slot,
            exit_offset,
        } => format!(
            "ForeachNext array {}, index {}, value {}, exit {}",
            local(*array_slot),
            local(*index_slot),
            local(*value_slot),
            jump_ref(pc, *exit_offset)
        ),
        bytecode::OpCode::ForeachCollect(slot) => format!("ForeachCollect {}", local(*slot)),
        bytecode::OpCode::ForeachCollectAndJump { slot, offset } => {
            format!("ForeachCollectAndJump {} -> {}", local(*slot), jump_ref(pc, *offset))
        }
        bytecode::OpCode::ForeachBinaryLocalNumberConstAndJump {
            op,
            local: value_slot,
            constant,
            accumulator_slot,
            offset,
        } => format!(
            "ForeachBinaryLocalNumberConstAndJump {op:?} {}, {constant}, collect {} -> {}",
            local(*value_slot),
            local(*accumulator_slot),
            jump_ref(pc, *offset)
        ),
        bytecode::OpCode::ArraySliceFrom => "ArraySliceFrom".to_string(),
        bytecode::OpCode::DictGetLocalOrFail {
            subject_slot,
            key,
            value_slot,
        } => format!(
            "DictGetLocalOrFail {}, {key} -> {}",
            local(*subject_slot),
            local(*value_slot)
        ),
        bytecode::OpCode::TypeCheck(name) => format!("TypeCheck {name}"),
        bytecode::OpCode::GetEnvVar(index) => format!("GetEnvVar const {index}"),
        bytecode::OpCode::GetExternalGlobal(name) => format!("GetExternalGlobal {name}"),
        bytecode::OpCode::InterpString(count) => format!("InterpString {count}"),
        bytecode::OpCode::SelectorMatch(selector) => format!("SelectorMatch {selector:?}"),
        bytecode::OpCode::SelectorMatchKind(kind) => format!("SelectorMatchKind {kind:?}"),
        bytecode::OpCode::SelectorMatchHeading(level) => format!("SelectorMatchHeading {level}"),
        bytecode::OpCode::SelectorMatchWithArgs(payload) => {
            format!("SelectorMatchWithArgs {:?}, argc={}", payload.0, payload.1)
        }
        bytecode::OpCode::CallBuiltinLocal {
            builtin, local: slot, ..
        } => {
            format!("CallBuiltinLocal {builtin}, local={}", local(*slot))
        }
        bytecode::OpCode::CallNative { ident: name, argc, .. } | bytecode::OpCode::CallBuiltin(name, argc) => {
            format!("CallBuiltin {name}, argc={argc}")
        }
        bytecode::OpCode::CallStatic(chunk, argc) => format!("CallStatic chunk {chunk}, argc={argc}"),
        bytecode::OpCode::CallStaticExact(chunk, argc) => {
            format!("CallStaticExact chunk {chunk}, argc={argc}")
        }
        bytecode::OpCode::CallStaticExact0(target) => {
            format!("CallStaticExact0 chunk {}", target.chunk_index)
        }
        bytecode::OpCode::CallStaticExact1(target) => {
            format!("CallStaticExact1 chunk {}", target.chunk_index)
        }
        bytecode::OpCode::CallStaticExact2(target) => {
            format!("CallStaticExact2 chunk {}", target.chunk_index)
        }
        bytecode::OpCode::CallStaticImplicitSelf(chunk, argc) => {
            format!("CallStaticImplicitSelf chunk {chunk}, argc={argc}")
        }
        bytecode::OpCode::CallSelf(argc) => format!("CallSelf argc={argc}"),
        bytecode::OpCode::CallSelfExact(argc) => format!("CallSelfExact argc={argc}"),
        bytecode::OpCode::CallSelfExact0 => "CallSelfExact0".to_string(),
        bytecode::OpCode::CallSelfExact1 => "CallSelfExact1".to_string(),
        bytecode::OpCode::CallSelfExact2 => "CallSelfExact2".to_string(),
        bytecode::OpCode::CallSelfImplicitSelf(argc) => format!("CallSelfImplicitSelf argc={argc}"),
        bytecode::OpCode::CallLocal(slot, argc) => format!("CallLocal {}, argc={argc}", local(*slot)),
        bytecode::OpCode::CallUpvalue(slot, argc) => format!("CallUpvalue {}, argc={argc}", upvalue(*slot)),
        bytecode::OpCode::CallUpvalueLocal { index, local, take } => {
            let take = if *take { ", take" } else { "" };
            format!("CallUpvalueLocal {}, local={local}{take}", upvalue(*index))
        }
        bytecode::OpCode::CallValue(argc) => format!("CallValue argc={argc}"),
        bytecode::OpCode::MaybeAutoCall => "MaybeAutoCall".to_string(),
        bytecode::OpCode::TryCatch(info) => {
            let break_acc = info.break_acc_slot.map(local).unwrap_or_else(|| "-".to_string());
            let break_completed = info
                .break_completed_iteration_slot
                .map(local)
                .unwrap_or_else(|| "-".to_string());
            let break_target = info
                .break_offset
                .map(|offset| jump_ref(pc, offset))
                .unwrap_or_else(|| "-".to_string());
            let continue_target = info
                .continue_offset
                .map(|offset| jump_ref(pc, offset))
                .unwrap_or_else(|| "-".to_string());
            format!(
                "TryCatch has_binder={}, break_acc={break_acc}, break_completed={break_completed}, break={break_target}, continue={continue_target}",
                info.has_binder
            )
        }
        bytecode::OpCode::FlowBreak(has_value) => format!("FlowBreak has_value={has_value}"),
        bytecode::OpCode::FlowContinue => "FlowContinue".to_string(),
        bytecode::OpCode::RaiseDestructuringFailed => "RaiseDestructuringFailed".to_string(),
        bytecode::OpCode::ReturnLocal(slot) => format!("ReturnLocal {}", local(*slot)),
        bytecode::OpCode::ReturnBinaryLocalLocal { op, left, right } => {
            format!("ReturnBinaryLocalLocal {op:?} {} {}", local(*left), local(*right))
        }
        bytecode::OpCode::ReturnBinaryLocalConst {
            op,
            local: slot,
            constant,
        } => {
            format!("ReturnBinaryLocalConst {op:?} {} {constant}", local(*slot))
        }
        bytecode::OpCode::ReturnBinaryLocalNumberConst {
            op,
            local: slot,
            constant,
        } => format!("ReturnBinaryLocalNumberConst {op:?} {} {constant}", local(*slot)),
        bytecode::OpCode::Return => "Return".to_string(),
        bytecode::OpCode::Yield => "Yield".to_string(),
        bytecode::OpCode::Resume(argc) => format!("Resume argc={argc}"),
    }
}

fn format_value(value: &RuntimeValue) -> String {
    const MAX_CHARS: usize = 96;

    let rendered = value.to_string();
    let mut chars = rendered.chars();
    let preview: String = chars.by_ref().take(MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("{preview}…")
    } else {
        preview
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yield_and_resume_render() {
        let chunk = bytecode::Chunk::default();
        assert_eq!(format_opcode(&bytecode::OpCode::Yield, &chunk, 0), "Yield");
        assert_eq!(format_opcode(&bytecode::OpCode::Resume(1), &chunk, 0), "Resume argc=1");
    }
}
