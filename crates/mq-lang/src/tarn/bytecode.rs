#[cfg(feature = "debugger")]
use super::debug_symbols::DebugSymbolTable;
use super::index::{ArgCount, ChunkIdx, ConstIdx, Slot, StaticClosureIdx, UpvalueIdx};
use super::value::Closure;
use crate::Ident;
use crate::Shared;
use crate::ast::TokenId;
#[cfg(feature = "debugger")]
use crate::ast::node::Node;
use crate::runtime::builtin::BuiltinFunction;
use crate::runtime::dict::DictKey;
use crate::runtime::runtime_value::RuntimeValue;
use crate::selector::Selector;
use rustc_hash::{FxHashMap, FxHasher};
use std::fmt;
use std::hash::{Hash, Hasher};

/// Compile-time frame metadata for a capture-free static call with a common exact arity.
///
/// The dedicated call opcodes carrying this target avoid indexing the chunk table before a
/// callee frame starts. Chunks whose locals are captured retain the generic call path, because
/// their per-slot cell layout cannot be represented by this compact payload.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StaticExactCallTarget {
    pub(crate) chunk_index: ChunkIdx,
    pub(crate) local_count: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// A captured value's source slot.
pub(crate) enum UpvalueSource {
    Local(Slot),
    Upvalue(UpvalueIdx),
    /// A fresh cell holding the closure that is executing. A named function captures itself this
    /// way instead of through its defining slot, which would form a reference cycle.
    SelfClosure,
}

/// Binary operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// A binary operation.
pub(crate) enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl BinaryOp {
    /// Whether this op yields a boolean, making it eligible for compare-and-jump fusion.
    pub(crate) fn is_comparison(self) -> bool {
        matches!(self, Self::Eq | Self::Ne | Self::Lt | Self::Le | Self::Gt | Self::Ge)
    }
}

/// Compact argument-free node selector.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NodeSelectorKind {
    Blockquote,
    Footnote,
    Toml,
    Yaml,
    Break,
    InlineCode,
    InlineMath,
    Delete,
    Emphasis,
    FootnoteRef,
    Html,
    Image,
    ImageRef,
    MdxJsxTextElement,
    Link,
    LinkRef,
    WikiLink,
    Callout,
    Embed,
    Strong,
    Code,
    Math,
    TableAlign,
    Text,
    HorizontalRule,
    Definition,
    MdxFlowExpression,
    MdxTextExpression,
    MdxJsEsm,
    MdxJsxFlowElement,
    Task,
    Todo,
    Done,
}

impl NodeSelectorKind {
    /// Returns the compact form for an eligible selector.
    pub(crate) fn from_selector(selector: &Selector) -> Option<Self> {
        Some(match selector {
            Selector::Blockquote => Self::Blockquote,
            Selector::Footnote => Self::Footnote,
            Selector::Toml => Self::Toml,
            Selector::Yaml => Self::Yaml,
            Selector::Break => Self::Break,
            Selector::InlineCode => Self::InlineCode,
            Selector::InlineMath => Self::InlineMath,
            Selector::Delete => Self::Delete,
            Selector::Emphasis => Self::Emphasis,
            Selector::FootnoteRef => Self::FootnoteRef,
            Selector::Html => Self::Html,
            Selector::Image => Self::Image,
            Selector::ImageRef => Self::ImageRef,
            Selector::MdxJsxTextElement => Self::MdxJsxTextElement,
            Selector::Link => Self::Link,
            Selector::LinkRef => Self::LinkRef,
            Selector::WikiLink => Self::WikiLink,
            Selector::Callout => Self::Callout,
            Selector::Embed => Self::Embed,
            Selector::Strong => Self::Strong,
            Selector::Code => Self::Code,
            Selector::Math => Self::Math,
            Selector::TableAlign => Self::TableAlign,
            Selector::Text => Self::Text,
            Selector::HorizontalRule => Self::HorizontalRule,
            Selector::Definition => Self::Definition,
            Selector::MdxFlowExpression => Self::MdxFlowExpression,
            Selector::MdxTextExpression => Self::MdxTextExpression,
            Selector::MdxJsEsm => Self::MdxJsEsm,
            Selector::MdxJsxFlowElement => Self::MdxJsxFlowElement,
            Selector::Task => Self::Task,
            Selector::Todo => Self::Todo,
            Selector::Done => Self::Done,
            _ => return None,
        })
    }

    /// Converts the compact selector to its generic form.
    pub(crate) fn as_selector(self) -> Selector {
        match self {
            Self::Blockquote => Selector::Blockquote,
            Self::Footnote => Selector::Footnote,
            Self::Toml => Selector::Toml,
            Self::Yaml => Selector::Yaml,
            Self::Break => Selector::Break,
            Self::InlineCode => Selector::InlineCode,
            Self::InlineMath => Selector::InlineMath,
            Self::Delete => Selector::Delete,
            Self::Emphasis => Selector::Emphasis,
            Self::FootnoteRef => Selector::FootnoteRef,
            Self::Html => Selector::Html,
            Self::Image => Selector::Image,
            Self::ImageRef => Selector::ImageRef,
            Self::MdxJsxTextElement => Selector::MdxJsxTextElement,
            Self::Link => Selector::Link,
            Self::LinkRef => Selector::LinkRef,
            Self::WikiLink => Selector::WikiLink,
            Self::Callout => Selector::Callout,
            Self::Embed => Selector::Embed,
            Self::Strong => Selector::Strong,
            Self::Code => Selector::Code,
            Self::Math => Selector::Math,
            Self::TableAlign => Selector::TableAlign,
            Self::Text => Selector::Text,
            Self::HorizontalRule => Selector::HorizontalRule,
            Self::Definition => Selector::Definition,
            Self::MdxFlowExpression => Selector::MdxFlowExpression,
            Self::MdxTextExpression => Selector::MdxTextExpression,
            Self::MdxJsEsm => Selector::MdxJsEsm,
            Self::MdxJsxFlowElement => Selector::MdxJsxFlowElement,
            Self::Task => Selector::Task,
            Self::Todo => Selector::Todo,
            Self::Done => Selector::Done,
        }
    }
}

/// Parameter binding.
#[derive(Debug, Clone)]
/// Parameter binding metadata.
pub(crate) enum ParamBinding {
    Required(Slot),
    Optional(Slot, ChunkIdx, Vec<UpvalueSource>),
    Variadic(Slot),
}

impl ParamBinding {
    /// Returns the binding's local slot.
    pub(crate) fn slot(&self) -> Slot {
        match self {
            ParamBinding::Required(slot) | ParamBinding::Optional(slot, ..) | ParamBinding::Variadic(slot) => *slot,
        }
    }
}

impl ParamShape {
    /// Returns the arity for an all-required parameter list.
    pub(crate) fn fixed_required_arity(&self) -> Option<usize> {
        (!self.has_variadic && self.required == self.bindings.len()).then_some(self.required)
    }
}

#[derive(Debug, Clone, Default)]
/// Parameter metadata for a compiled function.
pub(crate) struct ParamShape {
    pub(crate) bindings: Vec<ParamBinding>,
    pub(crate) required: usize,
    pub(crate) has_variadic: bool,
}

#[derive(Debug, Clone)]
/// A VM instruction.
pub(crate) enum OpCode {
    /// Debugger stop point.
    #[cfg(feature = "debugger")]
    StmtBoundary(TokenId),
    /// Re-syncs the debugger's current node after a call's arguments compile, without
    /// triggering breakpoint/hit-count handling like `StmtBoundary`.
    #[cfg(feature = "debugger")]
    SyncCallNode(TokenId),
    /// Unconditional debugger stop for `breakpoint()`.
    #[cfg(feature = "debugger")]
    Breakpoint(TokenId),
    Const(ConstIdx),
    PushNone,
    GetLocal(Slot),
    /// Moves a local onto the stack and leaves `None` behind.
    ///
    /// Replaces the `GetLocal` that is the slot's last use, so a callee or in-place builtin
    /// can take sole ownership of the value instead of copying it.
    TakeLocal(Slot),
    SetLocal(Slot),
    /// Pops a value and a key, then applies `set(local, key, value)` to the local in place.
    SetIndexLocal(Slot),
    /// Reads the top `depth` keys as a path into the local and raises the error `get` would,
    /// leaving the stack unchanged. Runs before an operand that could have side effects, so a
    /// path that cannot be read fails first.
    CheckPathLocal {
        slot: Slot,
        depth: u8,
    },
    /// Pops a value and `depth` keys, then applies `local[k1]...[kn] = value` in place without
    /// copying the containers along the path.
    SetPathLocal {
        slot: Slot,
        depth: u8,
    },
    /// Pops an operand and `depth` keys, then applies `local[k1]...[kn] + operand` to that
    /// element in place where possible.
    AddAssignPathLocal {
        slot: Slot,
        depth: u8,
    },
    /// Pops an operand and applies `local + operand` to the local in place where possible.
    AddAssignLocal(Slot),
    /// Pops an operand and applies `upvalue + operand` to the captured variable in place where
    /// possible, so appending to a variable of an enclosing function does not copy it.
    AddAssignUpvalue(UpvalueIdx),
    /// Clones the top operand into one local, then pops it into another local.
    SetLocalAndCopy {
        source: Slot,
        destination: Slot,
    },
    /// Clones the top operand into one local, then pops it into another local and jumps.
    ///
    /// Conditional-loop bodies end with this store/copy sequence followed by their backedge.
    /// Keeping the backedge in the same instruction removes one dispatch per completed
    /// iteration without changing the operand-stack transition.
    SetLocalAndCopyAndJump {
        source: Slot,
        destination: Slot,
        offset: i32,
    },
    /// Stores a constant directly in a local without using the operand stack.
    SetLocalConst {
        local: Slot,
        constant: ConstIdx,
    },
    /// Stores the top stack value without popping it.
    TeeLocal(Slot),
    /// Copies one local slot to another without using the operand stack.
    CopyLocal {
        source: Slot,
        destination: Slot,
    },
    /// Like `CopyLocal`, but leaves `None` in the source: its last use.
    MoveLocal {
        source: Slot,
        destination: Slot,
    },
    GetUpvalue(UpvalueIdx),
    SetUpvalue(UpvalueIdx),
    MakeClosure(Box<(ChunkIdx, Vec<UpvalueSource>)>),
    MakeStaticClosure(StaticClosureIdx),
    Pop,
    Dup,
    Jump(i32),
    JumpIfFalse(i32),
    /// Pops a value and jumps when it is truthy.
    JumpIfTrue(i32),
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    BinaryLocalLocal {
        op: BinaryOp,
        left: Slot,
        right: Slot,
    },
    BinaryLocalConst {
        op: BinaryOp,
        local: Slot,
        constant: ConstIdx,
    },
    /// Evaluates a local/small-integer binary expression without a constant-table lookup.
    BinaryLocalNumberConst {
        op: BinaryOp,
        local: Slot,
        constant: i32,
    },
    /// Applies a binary operation between a local and a constant, then stores the result back
    /// into that same local without materializing the value on the operand stack.
    UpdateLocalConst {
        op: BinaryOp,
        local: Slot,
        constant: ConstIdx,
    },
    /// Updates a local from an inline small integer, retaining the generic fallback when
    /// the local is not numeric.
    UpdateLocalNumberConst {
        op: BinaryOp,
        local: Slot,
        constant: i32,
    },
    /// Updates a local from another local without using the operand stack.
    UpdateLocalLocal {
        op: BinaryOp,
        local: Slot,
        value: Slot,
    },
    /// Fuses a local/local comparison directly into its branch: computes `left op right` and
    /// jumps without ever materializing the boolean on the operand stack. Produced by the
    /// bytecode optimizer from a `BinaryLocalLocal` comparison immediately followed by
    /// `JumpIfFalse`, the shape every `if`/`while`/`until` condition compiles to.
    JumpIfFalseLocalLocal {
        op: BinaryOp,
        left: Slot,
        right: Slot,
        offset: i32,
    },
    /// Same fusion as [`Self::JumpIfFalseLocalLocal`] for a local/constant comparison.
    JumpIfFalseLocalConst {
        op: BinaryOp,
        local: Slot,
        constant: ConstIdx,
        offset: i32,
    },
    /// Branches on a local/small-integer comparison without loading the constant pool.
    JumpIfFalseLocalNumberConst {
        op: BinaryOp,
        local: Slot,
        constant: i32,
        offset: i32,
    },
    Neg,
    Not,
    /// Pops a key and a target and pushes `target[key]`.
    Index,
    ArrayNew,
    /// Creates an empty array with capacity taken from an array-valued local.
    ArrayNewWithCapacityLocal(Slot),
    ArrayPush,
    ArraySpread,
    /// Creates an empty dictionary for a dictionary literal.
    DictNew,
    /// Inserts a key/value pair into a dictionary literal.
    DictInsert,
    /// Pops a value and inserts it into a dictionary literal under a constant key.
    DictInsertKey(Box<LiteralDictKey>),
    DictSpread,
    ToForeachIterable,
    ArrayLen,
    ArrayGetAt,
    ArrayLenLocal(Slot),
    ArrayGetLocalAt {
        array_slot: Slot,
        index_slot: Slot,
    },
    /// Advances a `foreach` iteration or exits the loop.
    ForeachNext {
        array_slot: Slot,
        index_slot: Slot,
        value_slot: Slot,
        exit_offset: i32,
    },
    ForeachCollect(Slot),
    /// Appends the top operand to a foreach accumulator, then takes the loop backedge.
    ForeachCollectAndJump {
        slot: Slot,
        offset: i32,
    },
    /// Evaluates a local/numeric-constant expression, collects it, then takes the loop backedge.
    ForeachBinaryLocalNumberConstAndJump {
        op: BinaryOp,
        local: Slot,
        constant: i32,
        accumulator_slot: Slot,
        offset: i32,
    },
    ArraySliceFrom,
    /// Dict-pattern key test: if present, stores the value in `value_slot` and pushes `true`;
    /// else pushes `false`. Fuses what used to be separate `has` + `get` builtin calls.
    DictGetLocalOrFail {
        subject_slot: Slot,
        key: Ident,
        value_slot: Slot,
    },
    TypeCheck(Ident),
    GetEnvVar(ConstIdx),
    /// Looks up an Engine-defined global by name.
    GetExternalGlobal(Ident),
    InterpString(u16),
    SelectorMatch(Box<Selector>),
    SelectorMatchKind(NodeSelectorKind),
    SelectorMatchHeading(u8),
    SelectorMatchWithArgs(Box<(Selector, ArgCount)>),
    /// Calls a native unary builtin with a local argument without stack materialization.
    CallBuiltinLocal {
        func: &'static BuiltinFunction,
        builtin: Ident,
        local: Slot,
    },
    /// Calls a native builtin resolved when the bytecode was built or decoded.
    CallNative {
        func: &'static BuiltinFunction,
        ident: Ident,
        argc: ArgCount,
    },
    /// Calls a name that is not a native builtin, resolved against host functions at run time.
    CallBuiltin(Ident, ArgCount),
    /// Calls a capture-free fixed-arity chunk through the checked fallback path.
    CallStatic(ChunkIdx, ArgCount),
    /// Calls a capture-free fixed-arity chunk with exactly its declared arguments.
    CallStaticExact(ChunkIdx, ArgCount),
    /// Calls a capture-free zero-argument chunk with its frame metadata embedded.
    CallStaticExact0(StaticExactCallTarget),
    /// Calls a capture-free one-argument chunk with its frame metadata embedded.
    CallStaticExact1(StaticExactCallTarget),
    /// Calls a capture-free two-argument chunk with its frame metadata embedded.
    CallStaticExact2(StaticExactCallTarget),
    /// Calls a capture-free fixed-arity chunk with the pipeline value as its first argument.
    CallStaticImplicitSelf(ChunkIdx, ArgCount),
    /// Recursively calls the current fixed-arity chunk through the checked fallback path.
    CallSelf(ArgCount),
    /// Recursively calls the current chunk with exactly its declared arguments.
    CallSelfExact(ArgCount),
    /// Recursively calls the current zero-argument chunk.
    CallSelfExact0,
    /// Recursively calls the current one-argument chunk.
    CallSelfExact1,
    /// Recursively calls the current two-argument chunk.
    CallSelfExact2,
    /// Recursively calls the current chunk with the pipeline value as its first argument.
    CallSelfImplicitSelf(ArgCount),
    CallLocal(Slot, ArgCount),
    /// Calls an immutable upvalue without first placing its closure on the operand stack.
    CallUpvalue(UpvalueIdx, ArgCount),
    /// Calls an immutable upvalue with one local argument without a separate GetLocal.
    CallUpvalueLocal {
        index: UpvalueIdx,
        local: Slot,
        /// Moves the argument out of `local` (its last use) instead of cloning it.
        take: bool,
    },
    CallValue(ArgCount),
    /// Invokes a pipeline value only when it is callable without explicit arguments.
    MaybeAutoCall,
    /// Executes a `try` closure and invokes its catch closure on errors.
    TryCatch(Box<TryCatchInfo>),
    /// Propagates `break` from a nested `try` closure.
    FlowBreak(bool),
    /// Propagates `continue` from a nested `try` closure.
    FlowContinue,
    RaiseDestructuringFailed,
    /// Returns a local directly, without materializing it on the operand stack first.
    ReturnLocal(Slot),
    /// Evaluates a local/local binary expression and returns it without using the operand stack.
    ReturnBinaryLocalLocal {
        op: BinaryOp,
        left: Slot,
        right: Slot,
    },
    /// Evaluates a local/constant binary expression and returns it without using the operand stack.
    ReturnBinaryLocalConst {
        op: BinaryOp,
        local: Slot,
        constant: ConstIdx,
    },
    /// Evaluates a local/numeric-constant binary expression and returns it without a constant lookup.
    ReturnBinaryLocalNumberConst {
        op: BinaryOp,
        local: Slot,
        constant: i32,
    },
    Return,
    /// Suspends the current chunk. Handled as `FrameOutcome::Suspend`, not the unwind path.
    Yield,
    Resume(u8),
    /// Pops a value and a key and applies `upvalue[key] = value` to the captured variable in
    /// place where possible, so updating a collection of an enclosing function does not copy it.
    SetIndexUpvalue(UpvalueIdx),
    /// Path update on a captured variable of an enclosing function, with the stack effect of
    /// [`OpCode::CheckPathLocal`], [`OpCode::SetPathLocal`] or [`OpCode::AddAssignPathLocal`]
    /// according to `op`.
    PathUpvalue {
        index: UpvalueIdx,
        depth: u8,
        op: PathOp,
    },
    /// Inserts a local below the top `below` stack values, so a call that must read the local
    /// last still receives it first. `take` moves the value out instead of cloning it.
    GetLocalBelow {
        slot: Slot,
        below: u8,
        take: bool,
    },
}

/// The update a [`OpCode::PathUpvalue`] performs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathOp {
    Check,
    Set,
    Add,
}

impl OpCode {
    /// Visits explicit local slot operands (not the implicit `self` slot).
    pub(crate) fn for_each_local_slot_mut(&mut self, mut visit: impl FnMut(&mut Slot)) {
        match self {
            Self::GetLocal(slot)
            | Self::TakeLocal(slot)
            | Self::SetLocal(slot)
            | Self::SetIndexLocal(slot)
            | Self::CheckPathLocal { slot, .. }
            | Self::SetPathLocal { slot, .. }
            | Self::AddAssignPathLocal { slot, .. }
            | Self::AddAssignLocal(slot)
            | Self::TeeLocal(slot)
            | Self::ArrayNewWithCapacityLocal(slot)
            | Self::ArrayLenLocal(slot)
            | Self::ForeachCollect(slot)
            | Self::ForeachCollectAndJump { slot, .. }
            | Self::CallBuiltinLocal { local: slot, .. }
            | Self::CallLocal(slot, _)
            | Self::CallUpvalueLocal { local: slot, .. }
            | Self::GetLocalBelow { slot, .. }
            | Self::ReturnLocal(slot)
            | Self::SetLocalConst { local: slot, .. }
            | Self::BinaryLocalConst { local: slot, .. }
            | Self::BinaryLocalNumberConst { local: slot, .. }
            | Self::UpdateLocalConst { local: slot, .. }
            | Self::UpdateLocalNumberConst { local: slot, .. }
            | Self::JumpIfFalseLocalConst { local: slot, .. }
            | Self::JumpIfFalseLocalNumberConst { local: slot, .. }
            | Self::ReturnBinaryLocalConst { local: slot, .. }
            | Self::ReturnBinaryLocalNumberConst { local: slot, .. } => visit(slot),
            Self::SetLocalAndCopy { source, destination }
            | Self::SetLocalAndCopyAndJump {
                source, destination, ..
            }
            | Self::CopyLocal { source, destination }
            | Self::MoveLocal { source, destination } => {
                visit(source);
                visit(destination);
            }
            Self::BinaryLocalLocal { left, right, .. }
            | Self::JumpIfFalseLocalLocal { left, right, .. }
            | Self::ReturnBinaryLocalLocal { left, right, .. }
            | Self::UpdateLocalLocal {
                local: left,
                value: right,
                ..
            }
            | Self::ArrayGetLocalAt {
                array_slot: left,
                index_slot: right,
            }
            | Self::DictGetLocalOrFail {
                subject_slot: left,
                value_slot: right,
                ..
            }
            | Self::ForeachBinaryLocalNumberConstAndJump {
                local: left,
                accumulator_slot: right,
                ..
            } => {
                visit(left);
                visit(right);
            }
            Self::ForeachNext {
                array_slot,
                index_slot,
                value_slot,
                ..
            } => {
                visit(array_slot);
                visit(index_slot);
                visit(value_slot);
            }
            Self::MakeClosure(payload) => {
                for source in &mut payload.1 {
                    if let UpvalueSource::Local(slot) = source {
                        visit(slot);
                    }
                }
            }
            Self::TryCatch(info) => {
                if let Some(slot) = &mut info.break_acc_slot {
                    visit(slot);
                }
                if let Some(slot) = &mut info.break_completed_iteration_slot {
                    visit(slot);
                }
            }
            #[cfg(feature = "debugger")]
            Self::StmtBoundary(_) | Self::SyncCallNode(_) | Self::Breakpoint(_) => {}
            Self::Const(_)
            | Self::PushNone
            | Self::GetUpvalue(_)
            | Self::SetUpvalue(_)
            | Self::AddAssignUpvalue(_)
            | Self::SetIndexUpvalue(_)
            | Self::PathUpvalue { .. }
            | Self::MakeStaticClosure(_)
            | Self::Pop
            | Self::Dup
            | Self::Jump(_)
            | Self::JumpIfFalse(_)
            | Self::JumpIfTrue(_)
            | Self::Add
            | Self::Sub
            | Self::Mul
            | Self::Div
            | Self::Mod
            | Self::Eq
            | Self::Ne
            | Self::Lt
            | Self::Le
            | Self::Gt
            | Self::Ge
            | Self::Neg
            | Self::Not
            | Self::Index
            | Self::ArrayNew
            | Self::ArrayPush
            | Self::ArraySpread
            | Self::DictNew
            | Self::DictInsert
            | Self::DictInsertKey(_)
            | Self::DictSpread
            | Self::ToForeachIterable
            | Self::ArrayLen
            | Self::ArrayGetAt
            | Self::ArraySliceFrom
            | Self::TypeCheck(_)
            | Self::GetEnvVar(_)
            | Self::GetExternalGlobal(_)
            | Self::InterpString(_)
            | Self::SelectorMatch(_)
            | Self::SelectorMatchKind(_)
            | Self::SelectorMatchHeading(_)
            | Self::SelectorMatchWithArgs(_)
            | Self::CallBuiltin(..)
            | Self::CallNative { .. }
            | Self::CallStatic(..)
            | Self::CallStaticExact(..)
            | Self::CallStaticExact0(_)
            | Self::CallStaticExact1(_)
            | Self::CallStaticExact2(_)
            | Self::CallStaticImplicitSelf(..)
            | Self::CallSelf(_)
            | Self::CallSelfExact(_)
            | Self::CallSelfExact0
            | Self::CallSelfExact1
            | Self::CallSelfExact2
            | Self::CallSelfImplicitSelf(_)
            | Self::CallUpvalue(..)
            | Self::CallValue(_)
            | Self::MaybeAutoCall
            | Self::FlowBreak(_)
            | Self::FlowContinue
            | Self::RaiseDestructuringFailed
            | Self::Return
            | Self::Yield
            | Self::Resume(_) => {}
        }
    }
}

#[cfg(feature = "vm-profile")]
impl OpCode {
    /// Returns a stable opcode name for execution-count profiling.
    pub(crate) fn profile_name(&self) -> &'static str {
        match self {
            #[cfg(feature = "debugger")]
            Self::StmtBoundary(_) => "StmtBoundary",
            #[cfg(feature = "debugger")]
            Self::SyncCallNode(_) => "SyncCallNode",
            #[cfg(feature = "debugger")]
            Self::Breakpoint(_) => "Breakpoint",
            Self::Const(_) => "Const",
            Self::PushNone => "PushNone",
            Self::GetLocal(_) => "GetLocal",
            Self::TakeLocal(_) => "TakeLocal",
            Self::SetLocal(_) => "SetLocal",
            Self::SetIndexLocal(_) => "SetIndexLocal",
            Self::CheckPathLocal { .. } => "CheckPathLocal",
            Self::SetPathLocal { .. } => "SetPathLocal",
            Self::AddAssignPathLocal { .. } => "AddAssignPathLocal",
            Self::AddAssignLocal(_) => "AddAssignLocal",
            Self::AddAssignUpvalue(_) => "AddAssignUpvalue",
            Self::SetIndexUpvalue(_) => "SetIndexUpvalue",
            Self::PathUpvalue { .. } => "PathUpvalue",
            Self::GetLocalBelow { .. } => "GetLocalBelow",
            Self::SetLocalAndCopy { .. } => "SetLocalAndCopy",
            Self::SetLocalAndCopyAndJump { .. } => "SetLocalAndCopyAndJump",
            Self::SetLocalConst { .. } => "SetLocalConst",
            Self::TeeLocal(_) => "TeeLocal",
            Self::CopyLocal { .. } => "CopyLocal",
            Self::MoveLocal { .. } => "MoveLocal",
            Self::GetUpvalue(_) => "GetUpvalue",
            Self::SetUpvalue(_) => "SetUpvalue",
            Self::MakeClosure(_) => "MakeClosure",
            Self::MakeStaticClosure(_) => "MakeStaticClosure",
            Self::Pop => "Pop",
            Self::Dup => "Dup",
            Self::Jump(_) => "Jump",
            Self::JumpIfFalse(_) => "JumpIfFalse",
            Self::JumpIfTrue(_) => "JumpIfTrue",
            Self::Add => "Add",
            Self::Sub => "Sub",
            Self::Mul => "Mul",
            Self::Div => "Div",
            Self::Mod => "Mod",
            Self::Eq => "Eq",
            Self::Ne => "Ne",
            Self::Lt => "Lt",
            Self::Le => "Le",
            Self::Gt => "Gt",
            Self::Ge => "Ge",
            Self::BinaryLocalLocal { .. } => "BinaryLocalLocal",
            Self::BinaryLocalConst { .. } => "BinaryLocalConst",
            Self::BinaryLocalNumberConst { .. } => "BinaryLocalNumberConst",
            Self::UpdateLocalConst { .. } => "UpdateLocalConst",
            Self::UpdateLocalNumberConst { .. } => "UpdateLocalNumberConst",
            Self::UpdateLocalLocal { .. } => "UpdateLocalLocal",
            Self::JumpIfFalseLocalLocal { .. } => "JumpIfFalseLocalLocal",
            Self::JumpIfFalseLocalConst { .. } => "JumpIfFalseLocalConst",
            Self::JumpIfFalseLocalNumberConst { .. } => "JumpIfFalseLocalNumberConst",
            Self::Neg => "Neg",
            Self::Not => "Not",
            Self::Index => "Index",
            Self::ArrayNew => "ArrayNew",
            Self::ArrayNewWithCapacityLocal(_) => "ArrayNewWithCapacityLocal",
            Self::ArrayPush => "ArrayPush",
            Self::ArraySpread => "ArraySpread",
            Self::DictNew => "DictNew",
            Self::DictInsert => "DictInsert",
            Self::DictInsertKey(_) => "DictInsertKey",
            Self::DictSpread => "DictSpread",
            Self::ToForeachIterable => "ToForeachIterable",
            Self::ArrayLen => "ArrayLen",
            Self::ArrayGetAt => "ArrayGetAt",
            Self::ArrayLenLocal(_) => "ArrayLenLocal",
            Self::ArrayGetLocalAt { .. } => "ArrayGetLocalAt",
            Self::ForeachNext { .. } => "ForeachNext",
            Self::ForeachCollect(_) => "ForeachCollect",
            Self::ForeachCollectAndJump { .. } => "ForeachCollectAndJump",
            Self::ForeachBinaryLocalNumberConstAndJump { .. } => "ForeachBinaryLocalNumberConstAndJump",
            Self::ArraySliceFrom => "ArraySliceFrom",
            Self::DictGetLocalOrFail { .. } => "DictGetLocalOrFail",
            Self::TypeCheck(_) => "TypeCheck",
            Self::GetEnvVar(_) => "GetEnvVar",
            Self::GetExternalGlobal(_) => "GetExternalGlobal",
            Self::InterpString(_) => "InterpString",
            Self::SelectorMatch(_) => "SelectorMatch",
            Self::SelectorMatchKind(_) => "SelectorMatchKind",
            Self::SelectorMatchHeading(_) => "SelectorMatchHeading",
            Self::SelectorMatchWithArgs(_) => "SelectorMatchWithArgs",
            Self::CallBuiltinLocal { .. } => "CallBuiltinLocal",
            Self::CallBuiltin(_, _) => "CallBuiltin",
            Self::CallNative { .. } => "CallNative",
            Self::CallStatic(_, _) => "CallStatic",
            Self::CallStaticExact(_, _) => "CallStaticExact",
            Self::CallStaticExact0(_) => "CallStaticExact0",
            Self::CallStaticExact1(_) => "CallStaticExact1",
            Self::CallStaticExact2(_) => "CallStaticExact2",
            Self::CallStaticImplicitSelf(_, _) => "CallStaticImplicitSelf",
            Self::CallSelf(_) => "CallSelf",
            Self::CallSelfExact(_) => "CallSelfExact",
            Self::CallSelfExact0 => "CallSelfExact0",
            Self::CallSelfExact1 => "CallSelfExact1",
            Self::CallSelfExact2 => "CallSelfExact2",
            Self::CallSelfImplicitSelf(_) => "CallSelfImplicitSelf",
            Self::CallLocal(_, _) => "CallLocal",
            Self::CallUpvalue(_, _) => "CallUpvalue",
            Self::CallUpvalueLocal { .. } => "CallUpvalueLocal",
            Self::CallValue(_) => "CallValue",
            Self::MaybeAutoCall => "MaybeAutoCall",
            Self::TryCatch(_) => "TryCatch",
            Self::FlowBreak(_) => "FlowBreak",
            Self::FlowContinue => "FlowContinue",
            Self::RaiseDestructuringFailed => "RaiseDestructuringFailed",
            Self::ReturnLocal(_) => "ReturnLocal",
            Self::ReturnBinaryLocalLocal { .. } => "ReturnBinaryLocalLocal",
            Self::ReturnBinaryLocalConst { .. } => "ReturnBinaryLocalConst",
            Self::ReturnBinaryLocalNumberConst { .. } => "ReturnBinaryLocalNumberConst",
            Self::Return => "Return",
            Self::Yield => "Yield",
            Self::Resume(_) => "Resume",
        }
    }

    /// Returns whether this instruction represents user-program execution rather than a
    /// debugger-only boundary. Debugger builds inject boundaries that normal mq builds do not
    /// execute, so profiling excludes them to keep opcode proportions actionable.
    pub(crate) fn is_profiled_instruction(&self) -> bool {
        #[cfg(feature = "debugger")]
        {
            !matches!(
                self,
                Self::StmtBoundary(_) | Self::SyncCallNode(_) | Self::Breakpoint(_)
            )
        }
        #[cfg(not(feature = "debugger"))]
        {
            true
        }
    }
}

/// Payload for [`OpCode::TryCatch`].
#[derive(Debug, Clone)]
/// `try`/`catch` instruction metadata.
pub(crate) struct TryCatchInfo {
    pub(crate) has_binder: bool,
    pub(crate) break_acc_slot: Option<Slot>,
    /// Set only for conditional loops. It is true after a normal iteration or `break: value`,
    /// both of which preserve the accumulator as the loop result.
    pub(crate) break_completed_iteration_slot: Option<Slot>,
    pub(crate) break_offset: Option<i32>,
    pub(crate) continue_offset: Option<i32>,
}

/// A run of instructions attributed to one source token.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LineEntry {
    pub(crate) pc_start: usize,
    pub(crate) token_id: TokenId,
}

#[derive(Debug, Default)]
/// A compiled bytecode chunk.
pub(crate) struct Chunk {
    pub(crate) code: Vec<OpCode>,
    pub(crate) constants: Vec<RuntimeValue>,
    pub(crate) static_closures: Vec<Shared<Closure>>,
    pub(crate) local_count: u16,
    pub(crate) local_names: Vec<Ident>,
    pub(crate) local_mutable: Vec<bool>,
    pub(crate) upvalue_names: Vec<Ident>,
    pub(crate) lines: Vec<LineEntry>,
    #[cfg(feature = "debugger")]
    pub(crate) debug_nodes: Vec<(TokenId, Shared<Node>)>,
    #[cfg(feature = "debugger")]
    pub(crate) debug_symbols: DebugSymbolTable,
    pub(crate) param_shape: ParamShape,
    /// Source-level name for stack traces.
    pub(crate) function_name: Option<Ident>,
    /// Sorted local slots whose cells are captured by a nested closure or default expression.
    /// All remaining slots can stay as direct values in the interpreter frame.
    pub(crate) captured_local_slots: Vec<Slot>,
    /// Whether this chunk's body directly contains a `yield`. Calling it binds arguments as
    /// usual but wraps the resulting frame as a `RuntimeValue::Coroutine` instead of entering it.
    pub(crate) is_generator: bool,
    /// Shared `SelfClosure` capture for a capture-free function, built on first use.
    pub(crate) self_cell: SelfCell,
}

/// A cell holding a capture-free function's own closure. It is never written, so every closure
/// that captures the function can share it.
#[derive(Default)]
pub(crate) struct SelfCell(std::sync::OnceLock<super::value::Cell>);

impl SelfCell {
    pub(crate) fn get_or_init(&self, init: impl FnOnce() -> super::value::Cell) -> &super::value::Cell {
        self.0.get_or_init(init)
    }
}

impl fmt::Debug for SelfCell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SelfCell")
    }
}

/// A string key of a dictionary literal.
///
/// It is resolved on the first insertion rather than at compile time, because interning it is
/// observable through `all_symbols`.
#[derive(Debug, Clone)]
pub(crate) struct LiteralDictKey {
    name: Box<str>,
    resolved: std::sync::OnceLock<DictKey>,
}

impl LiteralDictKey {
    pub(crate) fn new(name: impl Into<Box<str>>) -> Self {
        Self {
            name: name.into(),
            resolved: std::sync::OnceLock::new(),
        }
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn resolve(&self) -> &DictKey {
        self.resolved.get_or_init(|| DictKey::from(self.name()))
    }
}

/// Hashes values that can safely share one constant-pool entry.
///
/// Runtime objects such as arrays, nodes, and closures are deliberately excluded. Numbers use
/// their bit pattern so signed zero and distinct NaN representations are preserved.
fn constant_hash(value: &RuntimeValue) -> Option<u64> {
    let mut hasher = FxHasher::default();
    std::mem::discriminant(value).hash(&mut hasher);
    match value {
        RuntimeValue::Number(number) => number.value().to_bits().hash(&mut hasher),
        RuntimeValue::Boolean(value) => value.hash(&mut hasher),
        RuntimeValue::String(value) => value.hash(&mut hasher),
        RuntimeValue::Symbol(value) => value.hash(&mut hasher),
        RuntimeValue::Bytes(value) => value.hash(&mut hasher),
        RuntimeValue::None => {}
        _ => return None,
    }
    Some(hasher.finish())
}

/// Compares two constants with the same equality used by [`constant_hash`].
fn same_constant(left: &RuntimeValue, right: &RuntimeValue) -> bool {
    match (left, right) {
        (RuntimeValue::Number(left), RuntimeValue::Number(right)) => left.value().to_bits() == right.value().to_bits(),
        (RuntimeValue::Boolean(left), RuntimeValue::Boolean(right)) => left == right,
        (RuntimeValue::String(left), RuntimeValue::String(right)) => left == right,
        (RuntimeValue::Symbol(left), RuntimeValue::Symbol(right)) => left == right,
        (RuntimeValue::Bytes(left), RuntimeValue::Bytes(right)) => left == right,
        (RuntimeValue::None, RuntimeValue::None) => true,
        _ => false,
    }
}

/// Compile-time lookup that lets one chunk share equal scalar constants.
///
/// It lives in the compiler rather than in [`Chunk`], so nothing is retained at run time.
#[derive(Default)]
pub(crate) struct ConstantIndex(FxHashMap<u64, ConstIdx>);

impl ConstantIndex {
    /// Adds `value` to `chunk` and returns its index, reusing an equal scalar constant if present.
    pub(crate) fn push(&mut self, chunk: &mut Chunk, value: RuntimeValue) -> ConstIdx {
        let Some(hash) = constant_hash(&value) else {
            return chunk.push_const(value);
        };
        if let Some(&index) = self.0.get(&hash)
            && same_constant(&chunk.constants[index.index()], &value)
        {
            return index;
        }
        let index = chunk.push_const(value);
        // On a hash collision the first entry keeps the slot; the new value is simply not deduplicated.
        self.0.entry(hash).or_insert(index);
        index
    }
}

impl Chunk {
    /// Adds a reusable non-capturing closure.
    pub(crate) fn push_static_closure(&mut self, target_chunk: ChunkIdx) -> StaticClosureIdx {
        self.static_closures.push(Shared::new(Closure {
            chunk_index: target_chunk,
            upvalues: None,
        }));
        StaticClosureIdx::saturating_from_position(self.static_closures.len() - 1)
    }

    /// Computes the local slots that a closure or default expression captures.
    ///
    /// This runs after bytecode optimization, so the interpreter can choose its local storage
    /// layout without rescanning instructions each time a frame is entered.
    pub(crate) fn refresh_captured_local_slots(&mut self) {
        let mut captured = vec![false; usize::from(self.local_count)];
        let mut mark_sources = |sources: &[UpvalueSource]| {
            for source in sources {
                if let UpvalueSource::Local(slot) = source
                    && let Some(captured) = captured.get_mut(slot.index())
                {
                    *captured = true;
                }
            }
        };
        for opcode in &self.code {
            if let OpCode::MakeClosure(payload) = opcode {
                mark_sources(&payload.1);
            }
        }
        for binding in &self.param_shape.bindings {
            if let ParamBinding::Optional(_, _, sources) = binding {
                mark_sources(sources);
            }
        }
        self.captured_local_slots = captured
            .into_iter()
            .enumerate()
            .filter_map(|(slot, is_captured)| is_captured.then(|| Slot::from_position(slot)).flatten())
            .collect();
    }

    /// Returns whether any local can outlive the current frame.
    pub(crate) fn captures_local_slots(&self) -> bool {
        !self.captured_local_slots.is_empty()
    }

    /// Returns the finalized list of local slots that need independently shared cells.
    pub(crate) fn captured_local_slots(&self) -> &[Slot] {
        &self.captured_local_slots
    }

    /// Adds a constant and returns its index without deduplication.
    pub(crate) fn push_const(&mut self, value: RuntimeValue) -> ConstIdx {
        self.constants.push(value);
        ConstIdx::saturating_from_position(self.constants.len() - 1)
    }

    /// Appends an instruction and its source token.
    pub(crate) fn emit(&mut self, op: OpCode, token_id: TokenId) -> usize {
        let pc = self.code.len();
        if self.lines.last().map(|entry| entry.token_id) != Some(token_id) {
            self.lines.push(LineEntry { pc_start: pc, token_id });
        }
        self.code.push(op);
        pc
    }

    /// Returns the source token for an instruction.
    pub(crate) fn token_at(&self, pc: usize) -> Option<TokenId> {
        self.lines
            .partition_point(|entry| entry.pc_start <= pc)
            .checked_sub(1)
            .map(|i| self.lines[i].token_id)
    }

    /// Patches a jump to the current instruction.
    pub(crate) fn patch_jump(&mut self, at: usize) {
        let offset = (self.code.len() - at - 1) as i32;
        match &mut self.code[at] {
            OpCode::Jump(o) | OpCode::JumpIfFalse(o) | OpCode::JumpIfTrue(o) => *o = offset,
            OpCode::ForeachNext { exit_offset, .. } => *exit_offset = offset,
            _ => unreachable!("patch_jump target is not a jump instruction"),
        }
    }

    /// Patches a `try` break target to the current instruction.
    pub(crate) fn patch_try_break(&mut self, at: usize) {
        let offset = (self.code.len() - at - 1) as i32;
        match &mut self.code[at] {
            OpCode::TryCatch(info) => info.break_offset = Some(offset),
            _ => unreachable!("flow-break target is not a TryCatch instruction"),
        }
    }

    /// Patches a `try` continue target.
    pub(crate) fn patch_try_continue_to(&mut self, at: usize, target: usize) {
        let offset = target as i32 - at as i32 - 1;
        match &mut self.code[at] {
            OpCode::TryCatch(info) => info.continue_offset = Some(offset),
            _ => unreachable!("flow-continue target is not a TryCatch instruction"),
        }
    }

    /// Returns an offset from the next instruction to `target`.
    pub(crate) fn backward_offset(&self, target: usize) -> i32 {
        (target as i32) - (self.code.len() as i32) - 1
    }
}

/// A structural bytecode error emitted by the compiler's post-generation verifier.
#[derive(Debug, Clone, PartialEq, Eq)]
/// A bytecode verification failure.
pub(crate) enum BytecodeError {
    EmptyChunk(usize),
    MissingReturn(usize),
    TooManyChunks(usize),
    TooManyInstructions {
        chunk: usize,
        count: usize,
    },
    TooManyConstants {
        chunk: usize,
        count: usize,
    },
    TooManyLocals {
        chunk: usize,
        count: usize,
    },
    TooManyUpvalues {
        chunk: usize,
        count: usize,
    },
    TooManyStaticClosures {
        chunk: usize,
        count: usize,
    },
    ConstantOutOfBounds {
        chunk: usize,
        pc: usize,
        index: ConstIdx,
    },
    EnvNameNotString {
        chunk: usize,
        pc: usize,
        index: ConstIdx,
    },
    InvalidResumeArity {
        chunk: usize,
        pc: usize,
        argc: u8,
    },
    LocalOutOfBounds {
        chunk: usize,
        pc: usize,
        slot: Slot,
    },
    UpvalueOutOfBounds {
        chunk: usize,
        pc: usize,
        index: UpvalueIdx,
    },
    ChunkOutOfBounds {
        chunk: usize,
        pc: usize,
        target: ChunkIdx,
    },
    StaticClosureOutOfBounds {
        chunk: usize,
        pc: usize,
        index: StaticClosureIdx,
    },
    JumpOutOfBounds {
        chunk: usize,
        pc: usize,
        target: isize,
    },
    ClosureCaptureMismatch {
        chunk: usize,
        pc: usize,
        target: ChunkIdx,
        expected: usize,
        actual: usize,
    },
    StaticCallTargetInvalid {
        chunk: usize,
        pc: usize,
        target: ChunkIdx,
    },
    StackUnderflow {
        chunk: usize,
        pc: usize,
        required: usize,
        available: usize,
    },
    StackOverflow {
        chunk: usize,
        pc: usize,
        height: usize,
    },
    VerificationWorkLimit {
        chunk: usize,
    },
    #[cfg(feature = "mqc")]
    MissingSelfSlot(usize),
    #[cfg(feature = "mqc")]
    EntryChunkCaptures,
    #[cfg(feature = "mqc")]
    FixedParamSlotInvalid {
        chunk: usize,
        param: usize,
    },
}

impl fmt::Display for BytecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyChunk(chunk) => write!(f, "chunk {chunk} has no instructions"),
            Self::MissingReturn(chunk) => write!(f, "chunk {chunk} does not end in a return instruction"),
            Self::TooManyChunks(count) => write!(f, "bytecode has {count} chunks; the VM limit is 65536"),
            Self::TooManyInstructions { chunk, count } => {
                write!(f, "chunk {chunk} has {count} instructions; the VM limit is 2147483647")
            }
            Self::TooManyConstants { chunk, count } => {
                write!(f, "chunk {chunk} has {count} constants; the VM limit is 65536")
            }
            Self::TooManyLocals { chunk, count } => {
                write!(f, "chunk {chunk} has {count} local slots; the VM limit is 65535")
            }
            Self::TooManyUpvalues { chunk, count } => {
                write!(f, "chunk {chunk} has {count} upvalues; the VM limit is 65536")
            }
            Self::TooManyStaticClosures { chunk, count } => {
                write!(f, "chunk {chunk} has {count} static closures; the VM limit is 65536")
            }
            Self::ConstantOutOfBounds { chunk, pc, index } => {
                write!(f, "chunk {chunk} pc {pc} references constant {index} out of bounds")
            }
            Self::EnvNameNotString { chunk, pc, index } => {
                write!(
                    f,
                    "chunk {chunk} pc {pc} uses non-string constant {index} as an environment variable name"
                )
            }
            Self::InvalidResumeArity { chunk, pc, argc } => {
                write!(f, "chunk {chunk} pc {pc} resumes with invalid argument count {argc}")
            }
            Self::LocalOutOfBounds { chunk, pc, slot } => {
                write!(f, "chunk {chunk} pc {pc} references local slot {slot} out of bounds")
            }
            Self::UpvalueOutOfBounds { chunk, pc, index } => {
                write!(f, "chunk {chunk} pc {pc} references upvalue {index} out of bounds")
            }
            Self::ChunkOutOfBounds { chunk, pc, target } => {
                write!(f, "chunk {chunk} pc {pc} references chunk {target} out of bounds")
            }
            Self::StaticClosureOutOfBounds { chunk, pc, index } => {
                write!(
                    f,
                    "chunk {chunk} pc {pc} references static closure {index} out of bounds"
                )
            }
            Self::JumpOutOfBounds { chunk, pc, target } => {
                write!(f, "chunk {chunk} pc {pc} jumps to {target} out of bounds")
            }
            Self::ClosureCaptureMismatch {
                chunk,
                pc,
                target,
                expected,
                actual,
            } => {
                write!(
                    f,
                    "chunk {chunk} pc {pc} makes a closure over chunk {target} with {actual} captures, but it expects {expected}"
                )
            }
            Self::StaticCallTargetInvalid { chunk, pc, target } => {
                write!(f, "chunk {chunk} pc {pc} directly calls invalid static chunk {target}")
            }
            Self::StackUnderflow {
                chunk,
                pc,
                required,
                available,
            } => {
                write!(
                    f,
                    "chunk {chunk} pc {pc} needs {required} stack value(s), but only {available} are available"
                )
            }
            Self::StackOverflow { chunk, pc, height } => {
                write!(
                    f,
                    "chunk {chunk} pc {pc} grows the stack to {height} value(s) in a loop"
                )
            }
            Self::VerificationWorkLimit { chunk } => {
                write!(f, "bytecode verification work limit exceeded in chunk {chunk}")
            }
            #[cfg(feature = "mqc")]
            Self::MissingSelfSlot(chunk) => write!(f, "chunk {chunk} has no local slot for self"),
            #[cfg(feature = "mqc")]
            Self::EntryChunkCaptures => write!(f, "the entry chunk captures values, but nothing can supply them"),
            #[cfg(feature = "mqc")]
            Self::FixedParamSlotInvalid { chunk, param } => {
                write!(f, "chunk {chunk} binds parameter {param} outside its fixed-arity slot")
            }
        }
    }
}

impl std::error::Error for BytecodeError {}

pub(crate) fn jump_target(pc: usize, offset: i32) -> Option<usize> {
    pc.checked_add(1)?.checked_add_signed(offset as isize)
}

/// Verifies generated bytecode.
/// Rejects chunks whose local names exceed what the `u16` `local_count` can hold.
/// Must run before optimizations that trust `local_count`, which saturates at the limit.
pub(crate) fn check_local_limit(chunks: &[Chunk]) -> Result<(), BytecodeError> {
    for (chunk_index, chunk) in chunks.iter().enumerate() {
        if chunk.local_names.len() > usize::from(u16::MAX) {
            return Err(BytecodeError::TooManyLocals {
                chunk: chunk_index,
                count: chunk.local_names.len(),
            });
        }
    }
    Ok(())
}

pub(crate) fn verify_chunks(chunks: &[Chunk]) -> Result<(), BytecodeError> {
    check_local_limit(chunks)?;
    if chunks.len() > usize::from(u16::MAX) + 1 {
        return Err(BytecodeError::TooManyChunks(chunks.len()));
    }
    // A crafted control-flow graph can lower the inferred stack height at the same
    // instruction many times. Bound the total work across all chunks before running
    // untrusted bytecode. Normal compiler output visits each instruction only a few times.
    let instruction_count = chunks
        .iter()
        .fold(0usize, |total, chunk| total.saturating_add(chunk.code.len()));
    let mut remaining_work = instruction_count.saturating_mul(64).clamp(1_000_000, 16_000_000);
    for (chunk_index, chunk) in chunks.iter().enumerate() {
        let this_chunk = ChunkIdx::from_position(chunk_index).expect("chunk count is limited above");
        // Jump offsets are `i32`, so a longer chunk could wrap one onto a valid target.
        if chunk.code.len() > i32::MAX as usize {
            return Err(BytecodeError::TooManyInstructions {
                chunk: chunk_index,
                count: chunk.code.len(),
            });
        }
        if chunk.code.is_empty() {
            return Err(BytecodeError::EmptyChunk(chunk_index));
        }
        if !matches!(
            chunk.code.last(),
            Some(
                OpCode::Return
                    | OpCode::ReturnLocal(_)
                    | OpCode::ReturnBinaryLocalLocal { .. }
                    | OpCode::ReturnBinaryLocalConst { .. }
                    | OpCode::ReturnBinaryLocalNumberConst { .. }
            )
        ) {
            return Err(BytecodeError::MissingReturn(chunk_index));
        }
        let max_entries = usize::from(u16::MAX) + 1;
        if chunk.constants.len() > max_entries {
            return Err(BytecodeError::TooManyConstants {
                chunk: chunk_index,
                count: chunk.constants.len(),
            });
        }
        if chunk.upvalue_names.len() > max_entries {
            return Err(BytecodeError::TooManyUpvalues {
                chunk: chunk_index,
                count: chunk.upvalue_names.len(),
            });
        }
        if chunk.static_closures.len() > max_entries {
            return Err(BytecodeError::TooManyStaticClosures {
                chunk: chunk_index,
                count: chunk.static_closures.len(),
            });
        }
        for (pc, op) in chunk.code.iter().enumerate() {
            match op {
                OpCode::Const(index) | OpCode::GetEnvVar(index) => {
                    if index.index() >= chunk.constants.len() {
                        return Err(BytecodeError::ConstantOutOfBounds {
                            chunk: chunk_index,
                            pc,
                            index: *index,
                        });
                    }
                    if matches!(op, OpCode::GetEnvVar(_))
                        && !matches!(&chunk.constants[index.index()], RuntimeValue::String(_))
                    {
                        return Err(BytecodeError::EnvNameNotString {
                            chunk: chunk_index,
                            pc,
                            index: *index,
                        });
                    }
                }
                OpCode::GetLocal(slot)
                | OpCode::TakeLocal(slot)
                | OpCode::SetLocal(slot)
                | OpCode::GetLocalBelow { slot, .. }
                | OpCode::SetIndexLocal(slot)
                | OpCode::CheckPathLocal { slot, .. }
                | OpCode::SetPathLocal { slot, .. }
                | OpCode::AddAssignPathLocal { slot, .. }
                | OpCode::AddAssignLocal(slot)
                | OpCode::TeeLocal(slot)
                | OpCode::ReturnLocal(slot)
                | OpCode::CallLocal(slot, _)
                | OpCode::CallBuiltinLocal { local: slot, .. }
                | OpCode::ForeachCollect(slot)
                | OpCode::ArrayLenLocal(slot)
                | OpCode::ArrayNewWithCapacityLocal(slot) => {
                    if slot.raw() >= chunk.local_count {
                        return Err(BytecodeError::LocalOutOfBounds {
                            chunk: chunk_index,
                            pc,
                            slot: *slot,
                        });
                    }
                }
                OpCode::SetLocalAndCopy { source, destination } => {
                    for slot in [source, destination] {
                        if slot.raw() >= chunk.local_count {
                            return Err(BytecodeError::LocalOutOfBounds {
                                chunk: chunk_index,
                                pc,
                                slot: *slot,
                            });
                        }
                    }
                }
                OpCode::SetLocalAndCopyAndJump {
                    source,
                    destination,
                    offset,
                } => {
                    for slot in [source, destination] {
                        if slot.raw() >= chunk.local_count {
                            return Err(BytecodeError::LocalOutOfBounds {
                                chunk: chunk_index,
                                pc,
                                slot: *slot,
                            });
                        }
                    }
                    verify_jump_target(chunk.code.len(), chunk_index, pc, *offset)?;
                }
                OpCode::ForeachCollectAndJump { slot, offset } => {
                    if slot.raw() >= chunk.local_count {
                        return Err(BytecodeError::LocalOutOfBounds {
                            chunk: chunk_index,
                            pc,
                            slot: *slot,
                        });
                    }
                    verify_jump_target(chunk.code.len(), chunk_index, pc, *offset)?;
                }
                OpCode::ForeachBinaryLocalNumberConstAndJump {
                    local,
                    accumulator_slot,
                    offset,
                    ..
                } => {
                    for slot in [local, accumulator_slot] {
                        if slot.raw() >= chunk.local_count {
                            return Err(BytecodeError::LocalOutOfBounds {
                                chunk: chunk_index,
                                pc,
                                slot: *slot,
                            });
                        }
                    }
                    verify_jump_target(chunk.code.len(), chunk_index, pc, *offset)?;
                }
                OpCode::CopyLocal { source, destination } | OpCode::MoveLocal { source, destination } => {
                    for slot in [source, destination] {
                        if slot.raw() >= chunk.local_count {
                            return Err(BytecodeError::LocalOutOfBounds {
                                chunk: chunk_index,
                                pc,
                                slot: *slot,
                            });
                        }
                    }
                }
                OpCode::BinaryLocalLocal { left, right, .. } | OpCode::ReturnBinaryLocalLocal { left, right, .. } => {
                    for slot in [left, right] {
                        if slot.raw() >= chunk.local_count {
                            return Err(BytecodeError::LocalOutOfBounds {
                                chunk: chunk_index,
                                pc,
                                slot: *slot,
                            });
                        }
                    }
                }
                OpCode::UpdateLocalLocal { local, value, .. } => {
                    for slot in [local, value] {
                        if slot.raw() >= chunk.local_count {
                            return Err(BytecodeError::LocalOutOfBounds {
                                chunk: chunk_index,
                                pc,
                                slot: *slot,
                            });
                        }
                    }
                }
                OpCode::SetLocalConst { local, constant }
                | OpCode::BinaryLocalConst { local, constant, .. }
                | OpCode::UpdateLocalConst { local, constant, .. }
                | OpCode::ReturnBinaryLocalConst { local, constant, .. } => {
                    if local.raw() >= chunk.local_count {
                        return Err(BytecodeError::LocalOutOfBounds {
                            chunk: chunk_index,
                            pc,
                            slot: *local,
                        });
                    }
                    if constant.index() >= chunk.constants.len() {
                        return Err(BytecodeError::ConstantOutOfBounds {
                            chunk: chunk_index,
                            pc,
                            index: *constant,
                        });
                    }
                }
                OpCode::BinaryLocalNumberConst { local, .. }
                | OpCode::UpdateLocalNumberConst { local, .. }
                | OpCode::ReturnBinaryLocalNumberConst { local, .. } => {
                    if local.raw() >= chunk.local_count {
                        return Err(BytecodeError::LocalOutOfBounds {
                            chunk: chunk_index,
                            pc,
                            slot: *local,
                        });
                    }
                }
                OpCode::JumpIfFalseLocalLocal {
                    left, right, offset, ..
                } => {
                    for slot in [left, right] {
                        if slot.raw() >= chunk.local_count {
                            return Err(BytecodeError::LocalOutOfBounds {
                                chunk: chunk_index,
                                pc,
                                slot: *slot,
                            });
                        }
                    }
                    verify_jump_target(chunk.code.len(), chunk_index, pc, *offset)?;
                }
                OpCode::JumpIfFalseLocalConst {
                    local,
                    constant,
                    offset,
                    ..
                } => {
                    if local.raw() >= chunk.local_count {
                        return Err(BytecodeError::LocalOutOfBounds {
                            chunk: chunk_index,
                            pc,
                            slot: *local,
                        });
                    }
                    if constant.index() >= chunk.constants.len() {
                        return Err(BytecodeError::ConstantOutOfBounds {
                            chunk: chunk_index,
                            pc,
                            index: *constant,
                        });
                    }
                    verify_jump_target(chunk.code.len(), chunk_index, pc, *offset)?;
                }
                OpCode::JumpIfFalseLocalNumberConst { local, offset, .. } => {
                    if local.raw() >= chunk.local_count {
                        return Err(BytecodeError::LocalOutOfBounds {
                            chunk: chunk_index,
                            pc,
                            slot: *local,
                        });
                    }
                    verify_jump_target(chunk.code.len(), chunk_index, pc, *offset)?;
                }
                OpCode::ArrayGetLocalAt { array_slot, index_slot } => {
                    for slot in [array_slot, index_slot] {
                        if slot.raw() >= chunk.local_count {
                            return Err(BytecodeError::LocalOutOfBounds {
                                chunk: chunk_index,
                                pc,
                                slot: *slot,
                            });
                        }
                    }
                }
                OpCode::DictGetLocalOrFail {
                    subject_slot,
                    value_slot,
                    ..
                } => {
                    for slot in [subject_slot, value_slot] {
                        if slot.raw() >= chunk.local_count {
                            return Err(BytecodeError::LocalOutOfBounds {
                                chunk: chunk_index,
                                pc,
                                slot: *slot,
                            });
                        }
                    }
                }
                OpCode::ForeachNext {
                    array_slot,
                    index_slot,
                    value_slot,
                    exit_offset,
                } => {
                    for slot in [array_slot, index_slot, value_slot] {
                        if slot.raw() >= chunk.local_count {
                            return Err(BytecodeError::LocalOutOfBounds {
                                chunk: chunk_index,
                                pc,
                                slot: *slot,
                            });
                        }
                    }
                    verify_jump_target(chunk.code.len(), chunk_index, pc, *exit_offset)?;
                }
                OpCode::GetUpvalue(index)
                | OpCode::SetUpvalue(index)
                | OpCode::AddAssignUpvalue(index)
                | OpCode::SetIndexUpvalue(index)
                | OpCode::PathUpvalue { index, .. } => {
                    if index.index() >= chunk.upvalue_names.len() {
                        return Err(BytecodeError::UpvalueOutOfBounds {
                            chunk: chunk_index,
                            pc,
                            index: *index,
                        });
                    }
                }
                OpCode::CallUpvalue(index, _) => {
                    if index.index() >= chunk.upvalue_names.len() {
                        return Err(BytecodeError::UpvalueOutOfBounds {
                            chunk: chunk_index,
                            pc,
                            index: *index,
                        });
                    }
                }
                OpCode::CallUpvalueLocal { index, local, .. } => {
                    if index.index() >= chunk.upvalue_names.len() {
                        return Err(BytecodeError::UpvalueOutOfBounds {
                            chunk: chunk_index,
                            pc,
                            index: *index,
                        });
                    }
                    if local.raw() >= chunk.local_count {
                        return Err(BytecodeError::LocalOutOfBounds {
                            chunk: chunk_index,
                            pc,
                            slot: *local,
                        });
                    }
                }
                OpCode::MakeClosure(payload) => {
                    let (target, sources) = payload.as_ref();
                    verify_chunk_target(chunks, chunk_index, pc, *target)?;
                    verify_upvalue_sources(chunk, chunk_index, pc, sources)?;
                    verify_closure_capture_count(chunks, chunk_index, pc, *target, sources.len())?;
                }
                OpCode::MakeStaticClosure(index) => {
                    let Some(closure) = chunk.static_closures.get(index.index()) else {
                        return Err(BytecodeError::StaticClosureOutOfBounds {
                            chunk: chunk_index,
                            pc,
                            index: *index,
                        });
                    };
                    verify_chunk_target(chunks, chunk_index, pc, closure.chunk_index)?;
                    verify_closure_capture_count(
                        chunks,
                        chunk_index,
                        pc,
                        closure.chunk_index,
                        closure.upvalues.as_ref().map_or(0, |upvalues| upvalues.len()),
                    )?;
                }
                OpCode::CallStatic(target, _)
                | OpCode::CallStaticExact(target, _)
                | OpCode::CallStaticImplicitSelf(target, _) => {
                    verify_chunk_target(chunks, chunk_index, pc, *target)?;
                    let callee = &chunks[target.index()];
                    if !callee.upvalue_names.is_empty()
                        || callee.param_shape.fixed_required_arity().is_none()
                        || (callee.is_generator && !matches!(op, OpCode::CallStatic(..)))
                    {
                        return Err(BytecodeError::StaticCallTargetInvalid {
                            chunk: chunk_index,
                            pc,
                            target: *target,
                        });
                    }
                    let arity = callee.param_shape.required;
                    match op {
                        OpCode::CallStaticExact(_, argc) if arity != argc.index() => {
                            return Err(BytecodeError::StaticCallTargetInvalid {
                                chunk: chunk_index,
                                pc,
                                target: *target,
                            });
                        }
                        OpCode::CallStaticImplicitSelf(_, argc) if arity == 0 || arity != argc.index() + 1 => {
                            return Err(BytecodeError::StaticCallTargetInvalid {
                                chunk: chunk_index,
                                pc,
                                target: *target,
                            });
                        }
                        _ => {}
                    }
                }
                OpCode::CallStaticExact0(target)
                | OpCode::CallStaticExact1(target)
                | OpCode::CallStaticExact2(target) => {
                    verify_chunk_target(chunks, chunk_index, pc, target.chunk_index)?;
                    let callee = &chunks[target.chunk_index.index()];
                    let expected_arity = match op {
                        OpCode::CallStaticExact0(_) => 0,
                        OpCode::CallStaticExact1(_) => 1,
                        OpCode::CallStaticExact2(_) => 2,
                        _ => unreachable!("the outer match limits the opcode variants"),
                    };
                    if !callee.upvalue_names.is_empty()
                        || callee.param_shape.fixed_required_arity() != Some(expected_arity)
                        || callee.captures_local_slots()
                        || callee.local_count != target.local_count
                        || callee.is_generator
                    {
                        return Err(BytecodeError::StaticCallTargetInvalid {
                            chunk: chunk_index,
                            pc,
                            target: target.chunk_index,
                        });
                    }
                }
                // The checked fallback also serves non-fixed chunks (defaults or variadics).
                OpCode::CallSelf(_) if chunk.param_shape.fixed_required_arity().is_none() => {}
                OpCode::CallSelf(_)
                | OpCode::CallSelfExact(_)
                | OpCode::CallSelfExact0
                | OpCode::CallSelfExact1
                | OpCode::CallSelfExact2
                | OpCode::CallSelfImplicitSelf(_) => {
                    let Some(arity) = chunk.param_shape.fixed_required_arity() else {
                        return Err(BytecodeError::StaticCallTargetInvalid {
                            chunk: chunk_index,
                            pc,
                            target: this_chunk,
                        });
                    };
                    // Same reasoning as `CallStaticExact0/1/2` above, for self-recursion.
                    if chunk.is_generator
                        && matches!(
                            op,
                            OpCode::CallSelfExact0 | OpCode::CallSelfExact1 | OpCode::CallSelfExact2
                        )
                    {
                        return Err(BytecodeError::StaticCallTargetInvalid {
                            chunk: chunk_index,
                            pc,
                            target: this_chunk,
                        });
                    }
                    match op {
                        OpCode::CallSelfExact(argc) if arity != argc.index() => {
                            return Err(BytecodeError::StaticCallTargetInvalid {
                                chunk: chunk_index,
                                pc,
                                target: this_chunk,
                            });
                        }
                        OpCode::CallSelfImplicitSelf(argc) if arity == 0 || arity != argc.index() + 1 => {
                            return Err(BytecodeError::StaticCallTargetInvalid {
                                chunk: chunk_index,
                                pc,
                                target: this_chunk,
                            });
                        }
                        OpCode::CallSelfExact0 if arity != 0 => {
                            return Err(BytecodeError::StaticCallTargetInvalid {
                                chunk: chunk_index,
                                pc,
                                target: this_chunk,
                            });
                        }
                        OpCode::CallSelfExact1 if arity != 1 => {
                            return Err(BytecodeError::StaticCallTargetInvalid {
                                chunk: chunk_index,
                                pc,
                                target: this_chunk,
                            });
                        }
                        OpCode::CallSelfExact2 if arity != 2 => {
                            return Err(BytecodeError::StaticCallTargetInvalid {
                                chunk: chunk_index,
                                pc,
                                target: this_chunk,
                            });
                        }
                        _ => {}
                    }
                }
                OpCode::Jump(offset) | OpCode::JumpIfFalse(offset) | OpCode::JumpIfTrue(offset) => {
                    verify_jump_target(chunk.code.len(), chunk_index, pc, *offset)?;
                }
                OpCode::TryCatch(info) => {
                    if let Some(slot) = info.break_acc_slot
                        && slot.raw() >= chunk.local_count
                    {
                        return Err(BytecodeError::LocalOutOfBounds {
                            chunk: chunk_index,
                            pc,
                            slot,
                        });
                    }
                    if let Some(slot) = info.break_completed_iteration_slot
                        && slot.raw() >= chunk.local_count
                    {
                        return Err(BytecodeError::LocalOutOfBounds {
                            chunk: chunk_index,
                            pc,
                            slot,
                        });
                    }
                    if let Some(offset) = info.break_offset {
                        verify_jump_target(chunk.code.len(), chunk_index, pc, offset)?;
                    }
                    if let Some(offset) = info.continue_offset {
                        verify_jump_target(chunk.code.len(), chunk_index, pc, offset)?;
                    }
                }
                OpCode::Resume(argc) if !matches!(*argc, 1 | 2) => {
                    return Err(BytecodeError::InvalidResumeArity {
                        chunk: chunk_index,
                        pc,
                        argc: *argc,
                    });
                }
                // Neither carries a checkable index; listed explicitly so a real operand added
                // later doesn't silently skip verification via the wildcard below.
                OpCode::Yield | OpCode::Resume(_) => {}
                _ => {}
            }
        }
        for binding in &chunk.param_shape.bindings {
            if binding.slot().raw() >= chunk.local_count {
                return Err(BytecodeError::LocalOutOfBounds {
                    chunk: chunk_index,
                    pc: chunk.code.len() - 1,
                    slot: binding.slot(),
                });
            }
            if let ParamBinding::Optional(_, default_chunk, sources) = binding {
                let pc = chunk.code.len() - 1;
                verify_chunk_target(chunks, chunk_index, pc, *default_chunk)?;
                verify_upvalue_sources(chunk, chunk_index, pc, sources)?;
                verify_closure_capture_count(chunks, chunk_index, pc, *default_chunk, sources.len())?;
            }
        }
        verify_stack_effects(chunk, chunk_index, &mut remaining_work)?;
        #[cfg(feature = "mqc")]
        verify_frame_layout(chunk, chunk_index)?;
    }
    Ok(())
}

/// Calls write `self` to slot 0 and fixed-arity arguments to slots `1..=arity` directly.
#[cfg(feature = "mqc")]
fn verify_frame_layout(chunk: &Chunk, chunk_index: usize) -> Result<(), BytecodeError> {
    if usize::from(chunk.local_count) <= Slot::SELF.index() {
        return Err(BytecodeError::MissingSelfSlot(chunk_index));
    }
    // The entry chunk runs without a closure, so it has no captured values.
    if chunk_index == 0 && !chunk.upvalue_names.is_empty() {
        return Err(BytecodeError::EntryChunkCaptures);
    }
    if chunk.param_shape.fixed_required_arity().is_some() {
        for (param, binding) in chunk.param_shape.bindings.iter().enumerate() {
            if !matches!(binding, ParamBinding::Required(slot) if slot.index() == Slot::SELF.index() + 1 + param) {
                return Err(BytecodeError::FixedParamSlotInvalid {
                    chunk: chunk_index,
                    param,
                });
            }
        }
    }
    Ok(())
}

/// Verifies stack depth through a chunk's control-flow graph.
fn verify_stack_effects(chunk: &Chunk, chunk_index: usize, remaining_work: &mut usize) -> Result<(), BytecodeError> {
    let mut heights: Vec<Option<(usize, usize)>> = vec![None; chunk.code.len()];
    let mut pending = std::collections::VecDeque::from([(0usize, 0usize)]);

    while let Some((pc, height)) = pending.pop_front() {
        *remaining_work = remaining_work
            .checked_sub(1)
            .ok_or(BytecodeError::VerificationWorkLimit { chunk: chunk_index })?;
        // Stack-polymorphic branches are safe when their minimum height is safe. The maximum
        // keeps growing around a cycle that pushes without popping, until the bound below.
        match heights[pc] {
            Some((low, high)) if low <= height && height <= high => continue,
            Some((low, high)) => heights[pc] = Some((low.min(height), high.max(height))),
            None => heights[pc] = Some((height, height)),
        }
        // No opcode grows the stack by more than one value, so only a cycle can exceed this.
        if height > chunk.code.len() {
            return Err(BytecodeError::StackOverflow {
                chunk: chunk_index,
                pc,
                height,
            });
        }

        let op = &chunk.code[pc];
        let (required, produced) = stack_effect(op);
        if height < required {
            return Err(BytecodeError::StackUnderflow {
                chunk: chunk_index,
                pc,
                required,
                available: height,
            });
        }
        let next_height = height - required + produced;

        let mut enqueue = |target: usize, stack_height: usize| {
            pending.push_back((target, stack_height));
        };
        match op {
            OpCode::Return
            | OpCode::ReturnLocal(_)
            | OpCode::ReturnBinaryLocalLocal { .. }
            | OpCode::ReturnBinaryLocalConst { .. }
            | OpCode::ReturnBinaryLocalNumberConst { .. }
            | OpCode::FlowBreak(_)
            | OpCode::FlowContinue
            | OpCode::RaiseDestructuringFailed => {}
            OpCode::Jump(offset) => enqueue(jump_target(pc, *offset).expect("verified jump target"), next_height),
            OpCode::SetLocalAndCopyAndJump { offset, .. }
            | OpCode::ForeachCollectAndJump { offset, .. }
            | OpCode::ForeachBinaryLocalNumberConstAndJump { offset, .. } => {
                enqueue(
                    jump_target(pc, *offset).expect("verified foreach collect target"),
                    next_height,
                );
            }
            OpCode::JumpIfFalse(offset)
            | OpCode::JumpIfTrue(offset)
            | OpCode::JumpIfFalseLocalLocal { offset, .. }
            | OpCode::JumpIfFalseLocalConst { offset, .. }
            | OpCode::JumpIfFalseLocalNumberConst { offset, .. } => {
                enqueue(pc + 1, next_height);
                enqueue(jump_target(pc, *offset).expect("verified jump target"), next_height);
            }
            OpCode::ForeachNext { exit_offset, .. } => {
                enqueue(pc + 1, next_height);
                enqueue(
                    jump_target(pc, *exit_offset).expect("verified foreach exit target"),
                    next_height,
                );
            }
            OpCode::TryCatch(info) => {
                enqueue(pc + 1, next_height);
                let unwind_height = height - 2;
                if let Some(offset) = info.break_offset {
                    enqueue(
                        jump_target(pc, offset).expect("verified try break target"),
                        unwind_height,
                    );
                }
                if let Some(offset) = info.continue_offset {
                    enqueue(
                        jump_target(pc, offset).expect("verified try continue target"),
                        unwind_height,
                    );
                }
            }
            _ => enqueue(pc + 1, next_height),
        }
        if pending.len() > 1_000_000 {
            return Err(BytecodeError::VerificationWorkLimit { chunk: chunk_index });
        }
    }
    Ok(())
}

/// Returns `(required, produced)` for an opcode's operand-stack transition.
pub(crate) fn stack_effect(op: &OpCode) -> (usize, usize) {
    match op {
        #[cfg(feature = "debugger")]
        OpCode::StmtBoundary(_) | OpCode::SyncCallNode(_) | OpCode::Breakpoint(_) => (0, 0),
        OpCode::Const(_)
        | OpCode::PushNone
        | OpCode::GetLocal(_)
        | OpCode::TakeLocal(_)
        | OpCode::GetUpvalue(_)
        | OpCode::MakeClosure(_)
        | OpCode::MakeStaticClosure(_)
        | OpCode::ArrayNew
        | OpCode::DictNew
        | OpCode::ArrayNewWithCapacityLocal(_)
        | OpCode::ArrayLenLocal(_)
        | OpCode::ArrayGetLocalAt { .. }
        | OpCode::DictGetLocalOrFail { .. }
        | OpCode::GetEnvVar(_)
        | OpCode::GetExternalGlobal(_) => (0, 1),
        OpCode::SetLocal(_)
        | OpCode::SetLocalAndCopy { .. }
        | OpCode::SetLocalAndCopyAndJump { .. }
        | OpCode::SetUpvalue(_)
        | OpCode::AddAssignUpvalue(_)
        | OpCode::Pop
        | OpCode::ForeachCollect(_)
        | OpCode::ForeachCollectAndJump { .. } => (1, 0),
        OpCode::TeeLocal(_) => (1, 1),
        OpCode::AddAssignLocal(_) => (1, 0),
        OpCode::SetIndexLocal(_) | OpCode::SetIndexUpvalue(_) => (2, 0),
        OpCode::PathUpvalue {
            depth,
            op: PathOp::Check,
            ..
        } => (*depth as usize, *depth as usize),
        OpCode::PathUpvalue { depth, .. } => (*depth as usize + 1, 0),
        OpCode::GetLocalBelow { below, .. } => (*below as usize, *below as usize + 1),
        OpCode::CheckPathLocal { depth, .. } => (*depth as usize, *depth as usize),
        OpCode::SetPathLocal { depth, .. } | OpCode::AddAssignPathLocal { depth, .. } => (*depth as usize + 1, 0),
        OpCode::Dup => (1, 2),
        OpCode::SetLocalConst { .. }
        | OpCode::CopyLocal { .. }
        | OpCode::MoveLocal { .. }
        | OpCode::Jump(_)
        | OpCode::ForeachNext { .. }
        | OpCode::UpdateLocalConst { .. }
        | OpCode::UpdateLocalNumberConst { .. }
        | OpCode::UpdateLocalLocal { .. }
        | OpCode::JumpIfFalseLocalLocal { .. }
        | OpCode::JumpIfFalseLocalConst { .. }
        | OpCode::JumpIfFalseLocalNumberConst { .. }
        | OpCode::ForeachBinaryLocalNumberConstAndJump { .. } => (0, 0),
        OpCode::JumpIfFalse(_) | OpCode::JumpIfTrue(_) => (1, 0),
        OpCode::Add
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
        | OpCode::ArrayPush
        | OpCode::ArraySpread
        | OpCode::DictInsertKey(_)
        | OpCode::DictSpread
        | OpCode::ArrayGetAt
        | OpCode::Index
        | OpCode::ArraySliceFrom => (2, 1),
        OpCode::DictInsert => (3, 1),
        OpCode::BinaryLocalLocal { .. } | OpCode::BinaryLocalConst { .. } | OpCode::BinaryLocalNumberConst { .. } => {
            (0, 1)
        }
        OpCode::Neg
        | OpCode::Not
        | OpCode::ToForeachIterable
        | OpCode::ArrayLen
        | OpCode::TypeCheck(_)
        | OpCode::SelectorMatch(_)
        | OpCode::SelectorMatchKind(_)
        | OpCode::SelectorMatchHeading(_)
        | OpCode::MaybeAutoCall
        | OpCode::Yield => (1, 1),
        OpCode::CallBuiltinLocal { .. } => (0, 1),
        OpCode::InterpString(count) => (*count as usize, 1),
        OpCode::SelectorMatchWithArgs(payload) => (payload.1.index() + 1, 1),
        OpCode::CallNative { argc: count, .. }
        | OpCode::CallBuiltin(_, count)
        | OpCode::CallStatic(_, count)
        | OpCode::CallStaticExact(_, count)
        | OpCode::CallStaticImplicitSelf(_, count)
        | OpCode::CallSelf(count)
        | OpCode::CallSelfExact(count)
        | OpCode::CallSelfImplicitSelf(count)
        | OpCode::CallLocal(_, count)
        | OpCode::CallUpvalue(_, count) => (count.index(), 1),
        OpCode::CallUpvalueLocal { .. } => (0, 1),
        // The verifier permits only 1 (`next`) or 2 (`send`).
        OpCode::Resume(count) => (if *count == 2 { 2 } else { 1 }, 1),
        OpCode::CallStaticExact0(_) | OpCode::CallSelfExact0 => (0, 1),
        OpCode::CallStaticExact1(_) | OpCode::CallSelfExact1 => (1, 1),
        OpCode::CallStaticExact2(_) | OpCode::CallSelfExact2 => (2, 1),
        OpCode::CallValue(count) => (count.index() + 1, 1),
        OpCode::TryCatch(_) => (2, 1),
        OpCode::FlowBreak(has_value) => (usize::from(*has_value), 0),
        OpCode::FlowContinue | OpCode::RaiseDestructuringFailed => (0, 0),
        OpCode::Return => (1, 0),
        OpCode::ReturnLocal(_)
        | OpCode::ReturnBinaryLocalLocal { .. }
        | OpCode::ReturnBinaryLocalConst { .. }
        | OpCode::ReturnBinaryLocalNumberConst { .. } => (0, 0),
    }
}

fn verify_upvalue_sources(
    chunk: &Chunk,
    chunk_index: usize,
    pc: usize,
    sources: &[UpvalueSource],
) -> Result<(), BytecodeError> {
    for source in sources {
        match source {
            UpvalueSource::Local(slot) if slot.raw() >= chunk.local_count => {
                return Err(BytecodeError::LocalOutOfBounds {
                    chunk: chunk_index,
                    pc,
                    slot: *slot,
                });
            }
            UpvalueSource::Upvalue(index) if index.index() >= chunk.upvalue_names.len() => {
                return Err(BytecodeError::UpvalueOutOfBounds {
                    chunk: chunk_index,
                    pc,
                    index: *index,
                });
            }
            _ => {}
        }
    }
    Ok(())
}

/// Ensures a closure's capture count matches the target chunk's upvalue count, since
/// `GetUpvalue`/`SetUpvalue` index the runtime `upvalues` array unchecked. Call only after
/// `verify_chunk_target` confirms `target` is in bounds.
fn verify_closure_capture_count(
    chunks: &[Chunk],
    chunk_index: usize,
    pc: usize,
    target: ChunkIdx,
    capture_count: usize,
) -> Result<(), BytecodeError> {
    let expected = chunks[target.index()].upvalue_names.len();
    if capture_count != expected {
        return Err(BytecodeError::ClosureCaptureMismatch {
            chunk: chunk_index,
            pc,
            target,
            expected,
            actual: capture_count,
        });
    }
    Ok(())
}

fn verify_chunk_target(chunks: &[Chunk], chunk: usize, pc: usize, target: ChunkIdx) -> Result<(), BytecodeError> {
    if target.index() >= chunks.len() {
        return Err(BytecodeError::ChunkOutOfBounds { chunk, pc, target });
    }
    Ok(())
}

fn verify_jump_target(code_len: usize, chunk_index: usize, pc: usize, offset: i32) -> Result<(), BytecodeError> {
    let Some(target) = jump_target(pc, offset) else {
        return Err(BytecodeError::JumpOutOfBounds {
            chunk: chunk_index,
            pc,
            target: -1,
        });
    };
    if target >= code_len {
        return Err(BytecodeError::JumpOutOfBounds {
            chunk: chunk_index,
            pc,
            target: target as isize,
        });
    }
    Ok(())
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// Forgets the error: its drop glue is too large to unwind.
    fn is_ok(result: Result<(), BytecodeError>) -> bool {
        let ok = result.is_ok();
        std::mem::forget(result);
        ok
    }

    #[kani::proof]
    fn jump_target_is_next_pc_plus_offset() {
        // `pc` indexes a `Vec`, so it never exceeds `isize::MAX`.
        let pc: usize = kani::any_where(|pc: &usize| *pc <= isize::MAX as usize);
        let offset: i32 = kani::any();
        let expected = pc as i128 + 1 + offset as i128;
        match jump_target(pc, offset) {
            Some(target) => assert_eq!(target as i128, expected),
            None => assert!(expected < 0 || expected > usize::MAX as i128),
        }
    }

    /// `verify_stack_effects` unwraps `jump_target` and indexes its height table with the result.
    #[kani::proof]
    fn verified_jump_target_is_in_bounds() {
        let code_len: usize = kani::any();
        let pc: usize = kani::any_where(|pc: &usize| *pc < code_len);
        let offset: i32 = kani::any();
        if is_ok(verify_jump_target(code_len, 0, pc, offset)) {
            let target = jump_target(pc, offset);
            assert!(target.is_some_and(|t| t < code_len));
        }
    }

    /// The interpreter takes jumps from the already incremented instruction pointer and stores the
    /// result as a `u32`. `verify_chunks` caps a chunk at `i32::MAX` instructions and checks that
    /// every jump target is inside it, so the cast keeps the target.
    #[kani::proof]
    fn interpreter_jump_agrees_with_verifier() {
        let code_len: usize = kani::any_where(|len: &usize| *len <= i32::MAX as usize);
        let pc: usize = kani::any_where(|pc: &usize| *pc < code_len);
        let offset: i32 = kani::any();
        if is_ok(verify_jump_target(code_len, 0, pc, offset)) {
            let target = jump_target(pc, offset).unwrap_or(0);
            let ip = (pc + 1) as u32;
            assert_eq!(((ip as i64 + offset as i64) as u32) as usize, target);
            assert_eq!((ip as i64 + offset as i64) as usize, target);
        }
    }
}

#[cfg(test)]
mod tests;
