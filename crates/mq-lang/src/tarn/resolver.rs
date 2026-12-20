use super::bytecode::UpvalueSource;
use super::index::{ChunkIdx, Slot, UpvalueIdx};
use crate::Ident;
use crate::Shared;
use crate::ast::{Program, node::Node};
use rustc_hash::FxHashSet;

/// Identifies a lexical block of a function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BlockId(u32);

/// Always-active root lexical block.
const ROOT_BLOCK: BlockId = BlockId(0);

/// A local slot's declaration.
struct Local {
    name: Ident,
    /// Block that declared the slot.
    block: BlockId,
    immutable: bool,
    /// Capture-free, fixed-arity function chunk bound to this slot.
    ///
    /// Calls through the slot can bypass materializing and loading a closure.
    static_function: Option<ChunkIdx>,
}

/// The names that functions nested in a scope's body use.
enum NestedNames {
    /// No body was recorded, so every name may be used.
    Unknown,
    /// The body is recorded and not scanned yet.
    Pending(Program),
    Ready(FxHashSet<Ident>),
}

pub(crate) struct FunctionScope {
    locals: Vec<Local>,
    /// Currently open blocks, innermost last.
    active_blocks: Vec<BlockId>,
    next_block: BlockId,
    upvalues: Vec<(Ident, UpvalueSource)>,
    pub(crate) shadowed_builtin: Option<Ident>,
    nested_names: NestedNames,
}

impl Default for FunctionScope {
    fn default() -> Self {
        Self {
            locals: Vec::new(),
            active_blocks: vec![ROOT_BLOCK],
            next_block: BlockId(ROOT_BLOCK.0 + 1),
            upvalues: Vec::new(),
            shadowed_builtin: None,
            nested_names: NestedNames::Unknown,
        }
    }
}

impl FunctionScope {
    /// Records the body compiled in this scope.
    pub(crate) fn set_body(&mut self, body: &[Shared<Node>]) {
        self.nested_names = NestedNames::Pending(body.into());
    }

    /// Returns whether a function nested in this scope's body uses `name`, so it may read or
    /// write the local while the enclosing code is still running.
    ///
    /// `collect` runs once, on first use. Without a recorded body the answer is always `true`.
    pub(crate) fn is_used_by_nested_function(
        &mut self,
        name: Ident,
        collect: impl FnOnce(&[Shared<Node>]) -> FxHashSet<Ident>,
    ) -> bool {
        if let NestedNames::Pending(body) = &self.nested_names {
            self.nested_names = NestedNames::Ready(collect(body));
        }
        match &self.nested_names {
            NestedNames::Unknown => true,
            NestedNames::Ready(names) => names.contains(&name),
            NestedNames::Pending(_) => unreachable!("a pending body is scanned above"),
        }
    }

    /// Opens a lexical block (match arm, loop body); its names resolve only until `pop_scope`.
    pub(crate) fn push_scope(&mut self) {
        let block = self.next_block;
        self.next_block = BlockId(block.0 + 1);
        self.active_blocks.push(block);
    }

    /// Closes the innermost block; its slots keep their indices but stop resolving by name.
    pub(crate) fn pop_scope(&mut self) {
        debug_assert!(self.active_blocks.len() > 1, "pop_scope without matching push_scope");
        self.active_blocks.pop();
    }

    fn current_block(&self) -> BlockId {
        *self.active_blocks.last().expect("root block is always active")
    }

    pub(crate) fn declare(&mut self, name: Ident) -> Slot {
        let slot = self.next_slot();
        self.locals.push(Local {
            name,
            block: self.current_block(),
            immutable: false,
            static_function: None,
        });
        slot
    }

    /// Returns the slot the next `declare` assigns.
    pub(crate) fn next_slot(&self) -> Slot {
        Slot::saturating_from_position(self.locals.len())
    }

    pub(crate) fn mark_immutable(&mut self, slot: Slot) {
        self.locals[slot.index()].immutable = true;
    }

    pub(crate) fn is_immutable(&self, slot: Slot) -> bool {
        self.locals[slot.index()].immutable
    }

    pub(crate) fn unmark_immutable(&mut self, slot: Slot) {
        let local = &mut self.locals[slot.index()];
        local.immutable = false;
        local.static_function = None;
    }

    pub(crate) fn set_static_function(&mut self, slot: Slot, chunk: ChunkIdx) {
        self.locals[slot.index()].static_function = Some(chunk);
    }

    pub(crate) fn clear_static_function(&mut self, slot: Slot) {
        self.locals[slot.index()].static_function = None;
    }

    pub(crate) fn static_function(&self, slot: Slot) -> Option<ChunkIdx> {
        self.locals[slot.index()].static_function
    }

    /// Reuses `name`'s slot if one is currently visible (an existing loop counter, e.g.
    /// `let x = x + 1` inside a loop, must keep mutating the same slot every iteration),
    /// else declares fresh in the current block.
    pub(crate) fn declare_or_reuse(&mut self, name: Ident) -> Slot {
        self.resolve_local(name).unwrap_or_else(|| self.declare(name))
    }

    pub(crate) fn declare_synthetic(&mut self) -> Slot {
        self.declare(Ident::default())
    }

    pub(crate) fn set_local_name(&mut self, slot: Slot, name: Ident) {
        self.locals[slot.index()].name = name;
    }

    pub(crate) fn resolve_local(&self, name: Ident) -> Option<Slot> {
        self.resolve_local_where(name, |_| true)
    }

    /// Like [`Self::resolve_local`], among the slots `visible` accepts.
    pub(crate) fn resolve_local_where(&self, name: Ident, visible: impl Fn(Slot) -> bool) -> Option<Slot> {
        self.locals
            .iter()
            .enumerate()
            .rev()
            .find(|&(i, local)| {
                local.name == name
                    && self.active_blocks.contains(&local.block)
                    && visible(Slot::saturating_from_position(i))
            })
            .map(|(i, _)| Slot::saturating_from_position(i))
    }

    pub(crate) fn resolve_upvalue(&self, name: Ident) -> Option<UpvalueIdx> {
        self.upvalues
            .iter()
            .position(|(n, _)| *n == name)
            .map(UpvalueIdx::saturating_from_position)
    }

    pub(crate) fn add_upvalue(&mut self, name: Ident, source: UpvalueSource) -> UpvalueIdx {
        if let Some(idx) = self.resolve_upvalue(name) {
            return idx;
        }
        self.upvalues.push((name, source));
        UpvalueIdx::saturating_from_position(self.upvalues.len() - 1)
    }

    /// Captures a synthetic slot, deduplicated by source.
    pub(crate) fn add_upvalue_for_source(&mut self, source: UpvalueSource) -> UpvalueIdx {
        if let Some(idx) = self.upvalues.iter().position(|(_, s)| *s == source) {
            return UpvalueIdx::saturating_from_position(idx);
        }
        self.upvalues.push((Ident::default(), source));
        UpvalueIdx::saturating_from_position(self.upvalues.len() - 1)
    }

    pub(crate) fn local_count(&self) -> u16 {
        self.next_slot().raw()
    }

    pub(crate) fn local_names(&self) -> Vec<Ident> {
        self.locals.iter().map(|local| local.name).collect()
    }

    pub(crate) fn local_mutable(&self) -> Vec<bool> {
        self.locals.iter().map(|local| !local.immutable).collect()
    }

    pub(crate) fn upvalue_names(&self) -> Vec<Ident> {
        self.upvalues.iter().map(|(name, _)| *name).collect()
    }

    pub(crate) fn upvalue_sources(&self) -> Vec<UpvalueSource> {
        self.upvalues.iter().map(|(_, s)| *s).collect()
    }

    #[cfg(feature = "debugger")]
    pub(crate) fn debug_locals(&self) -> Vec<(Ident, super::debug_symbols::DebugSlot)> {
        self.locals
            .iter()
            .enumerate()
            .filter(|(_, local)| local.name != Ident::default())
            .map(|(slot, local)| {
                (
                    local.name,
                    super::debug_symbols::DebugSlot::Local(Slot::saturating_from_position(slot)),
                )
            })
            .collect()
    }

    #[cfg(feature = "debugger")]
    pub(crate) fn debug_upvalues(&self) -> Vec<(Ident, super::debug_symbols::DebugSlot)> {
        self.upvalues
            .iter()
            .enumerate()
            .map(|(slot, (name, _))| {
                (
                    *name,
                    super::debug_symbols::DebugSlot::Upvalue(UpvalueIdx::saturating_from_position(slot)),
                )
            })
            .collect()
    }
}
