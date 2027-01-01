use super::bytecode::Chunk;
use super::cycle;
use super::index::{ChunkIdx, Slot};
use crate::number::Number;
use crate::runtime::builtin;
use crate::runtime::runtime_value::{RuntimeValue, array_mut, dict_mut};
use crate::tarn::interpreter::coroutine::{
    CoroutineHandle, CoroutineWeakHandle, coroutine_created, downgrade_handle, downgrade_self_references_before_resume,
    same_handle, upgrade_handle,
};
use crate::{Shared, SharedCell};

/// A shared VM value cell.
pub(crate) type Cell = Shared<SharedCell<StackValue>>;

/// A non-owning reference to a [`Cell`], used to resync a suspended coroutine's own downgraded
/// copy of a captured variable with the (still strongly-owned) original cell on next resume.
#[cfg(not(feature = "sync"))]
pub(crate) type WeakCell = std::rc::Weak<SharedCell<StackValue>>;
#[cfg(feature = "sync")]
pub(crate) type WeakCell = std::sync::Weak<SharedCell<StackValue>>;

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<StackValue>() <= 16);

#[derive(Clone)]
/// A value held on the VM operand stack.
pub(crate) enum StackValue {
    Value(RuntimeValue),
    Closure(Shared<Closure>),
    WeakCoroutine(CoroutineWeakHandle),
    /// Like `WeakCoroutine`, but for a self-reference nested inside a captured array/dict: the
    /// container, with `RuntimeValue::WeakCoroutine` markers standing in for cleared entries.
    NestedWeakCoroutine(Box<RuntimeValue>),
}

/// Drops a value, skipping the out-of-line drop glue for variants that own nothing.
#[inline(always)]
pub(crate) fn release_value(value: RuntimeValue) {
    if matches!(
        value,
        RuntimeValue::Number(_) | RuntimeValue::Boolean(_) | RuntimeValue::None
    ) {
        std::mem::forget(value);
    }
}

impl StackValue {
    /// Drops the value, skipping the out-of-line drop glue for variants that own nothing.
    #[inline(always)]
    pub(crate) fn release(self) {
        if matches!(
            self,
            StackValue::Value(RuntimeValue::Number(_) | RuntimeValue::Boolean(_) | RuntimeValue::None)
        ) {
            std::mem::forget(self);
        }
    }

    /// Overwrites the slot, releasing the previous value.
    #[inline(always)]
    fn overwrite(slot: &mut StackValue, value: StackValue) {
        std::mem::replace(slot, value).release();
    }

    pub(crate) fn upgraded(&self) -> Self {
        match self {
            StackValue::WeakCoroutine(handle) => upgrade_handle(handle)
                .map(|handle| StackValue::Value(RuntimeValue::Coroutine(handle)))
                .unwrap_or(StackValue::Value(RuntimeValue::None)),
            StackValue::NestedWeakCoroutine(value) => StackValue::Value(resolve_weak_coroutines(value)),
            value => value.clone(),
        }
    }

    pub(crate) fn downgrade_coroutine_reference(&mut self, handle: &CoroutineHandle) {
        match self {
            StackValue::Value(RuntimeValue::Coroutine(value)) if same_handle(value, handle) => {
                *self = StackValue::WeakCoroutine(downgrade_handle(handle));
            }
            StackValue::Value(value) if value_contains_self_reference(value, handle) => {
                let mut value = std::mem::take(value);
                clear_self_reference(&mut value, handle);
                *self = StackValue::NestedWeakCoroutine(Box::new(value));
            }
            _ => {}
        }
    }
}

/// Whether `value` holds `handle`'s own coroutine, directly or nested in an array/dict.
fn value_contains_self_reference(value: &RuntimeValue, handle: &CoroutineHandle) -> bool {
    match value {
        RuntimeValue::Coroutine(v) => same_handle(v, handle),
        RuntimeValue::Array(array) => array.iter().any(|item| value_contains_self_reference(item, handle)),
        RuntimeValue::Dict(map) => map.values().any(|item| value_contains_self_reference(item, handle)),
        _ => false,
    }
}

/// Collects distinct coroutine handles nested in a value.
fn collect_coroutine_handles(value: &RuntimeValue, handles: &mut Vec<CoroutineHandle>) {
    if !coroutine_created() {
        return;
    }
    match value {
        RuntimeValue::Coroutine(handle) => {
            if !handles.iter().any(|existing| same_handle(existing, handle)) {
                handles.push(Shared::clone(handle));
            }
        }
        RuntimeValue::Array(array) => {
            for item in array.iter() {
                collect_coroutine_handles(item, handles);
            }
        }
        RuntimeValue::Dict(map) => {
            for item in map.values() {
                collect_coroutine_handles(item, handles);
            }
        }
        _ => {}
    }
}

/// Collects coroutine handles `value` strongly holds (a bare `WeakCoroutine`/`NestedWeakCoroutine`
/// doesn't count; it isn't an owning edge).
pub(crate) fn collect_coroutine_handles_in_stack_value(value: &StackValue, handles: &mut Vec<CoroutineHandle>) {
    if let StackValue::Value(value) = value {
        collect_coroutine_handles(value, handles);
    }
}

/// Like [`collect_coroutine_handles_in_stack_value`], reading `cell`'s raw content directly.
pub(crate) fn collect_coroutine_handles_in_cell(cell: &Cell, handles: &mut Vec<CoroutineHandle>) {
    #[cfg(not(feature = "sync"))]
    collect_coroutine_handles_in_stack_value(&cell.borrow(), handles);
    #[cfg(feature = "sync")]
    collect_coroutine_handles_in_stack_value(&cell.read().unwrap(), handles);
}

/// Cleans up coroutine cycles after their value is stored.
fn downgrade_coroutine_handles(handles: Vec<CoroutineHandle>) {
    for handle in handles {
        downgrade_self_references_before_resume(&handle);
    }
}

/// Downgrades `handle`'s own coroutine, wherever `value` holds it nested in an array/dict, to a
/// resolvable `RuntimeValue::WeakCoroutine`, breaking the reference cycle a suspended coroutine
/// would otherwise form through a captured container. Direct `RuntimeValue::Coroutine` matches
/// are handled separately (see [`StackValue::downgrade_coroutine_reference`] and
/// [`weak_coroutine_cell`]).
fn clear_self_reference(value: &mut RuntimeValue, handle: &CoroutineHandle) {
    match value {
        RuntimeValue::Array(array) if array.iter().any(|item| value_contains_self_reference(item, handle)) => {
            for item in array_mut(array) {
                clear_self_reference(item, handle);
            }
        }
        RuntimeValue::Dict(map) if map.values().any(|item| value_contains_self_reference(item, handle)) => {
            for item in dict_mut(map).values_mut() {
                clear_self_reference(item, handle);
            }
        }
        RuntimeValue::Coroutine(v) if same_handle(v, handle) => {
            *value = RuntimeValue::WeakCoroutine(downgrade_handle(v));
        }
        _ => {}
    }
}

/// Whether `value` holds a `WeakCoroutine` marker, directly or nested in an array/dict.
fn contains_weak_coroutine(value: &RuntimeValue) -> bool {
    match value {
        RuntimeValue::WeakCoroutine(_) => true,
        RuntimeValue::Array(array) => array.iter().any(contains_weak_coroutine),
        RuntimeValue::Dict(map) => map.values().any(contains_weak_coroutine),
        _ => false,
    }
}

/// Resolves every `WeakCoroutine` marker in `value` back to `Coroutine` (or `None`, if the
/// coroutine is truly gone), rebuilding containers only where a marker was actually found.
pub(crate) fn resolve_weak_coroutines(value: &RuntimeValue) -> RuntimeValue {
    match value {
        RuntimeValue::WeakCoroutine(weak) => upgrade_handle(weak)
            .map(RuntimeValue::Coroutine)
            .unwrap_or(RuntimeValue::None),
        RuntimeValue::Array(array) if array.iter().any(contains_weak_coroutine) => {
            RuntimeValue::Array(Shared::new(array.iter().map(resolve_weak_coroutines).collect()))
        }
        RuntimeValue::Dict(map) if map.values().any(contains_weak_coroutine) => RuntimeValue::Dict(Shared::new(
            map.iter()
                .map(|(k, v)| (k.clone(), resolve_weak_coroutines(v)))
                .collect(),
        )),
        _ => value.clone(),
    }
}

/// Detaches a frame-local reference to `cell` from `handle`'s own coroutine nested inside a
/// captured array/dict, without mutating `cell` itself: `cell` may still be the caller's own
/// binding, and downgrading the self-reference there would corrupt data the caller reads later.
/// Returns a new, privately-owned cell holding a sanitized copy for the frame to use instead, or
/// `None` if `cell` holds no such self-reference. Callers must downgrade a reference to the
/// original `cell` before installing the replacement, so `resume`'s `pending_resyncs` handling
/// can restore whatever the caller later writes.
pub(crate) fn sanitize_nested_self_reference(cell: &Cell, handle: &CoroutineHandle) -> Option<Cell> {
    // `read_cell` upgrades a `WeakCoroutine` back into a literal `Coroutine` for ordinary reads,
    // which would make an already-downgraded cell look like a fresh nested self-reference here
    // and spawn a redundant hop that `weak_coroutine_cell` (checked first, on the raw content)
    // already made unnecessary.
    if is_weak_coroutine(cell) {
        return None;
    }
    let StackValue::Value(mut value) = read_cell(cell) else {
        return None;
    };
    if !value_contains_self_reference(&value, handle) {
        return None;
    }
    clear_self_reference(&mut value, handle);
    Some(new_cell(StackValue::NestedWeakCoroutine(Box::new(value))))
}

/// A closure on the VM operand stack.
pub(crate) struct Closure {
    pub(crate) chunk_index: ChunkIdx,
    /// Absent for the common capture-free closure. Capturing closures share their cells with
    /// call frames, avoiding a deep copy on every call.
    pub(crate) upvalues: Option<Shared<Vec<Cell>>>,
}

impl std::fmt::Debug for Closure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Closure")
            .field("chunk_index", &self.chunk_index)
            .field(
                "upvalue_count",
                &self.upvalues.as_ref().map_or(0, |upvalues| upvalues.len()),
            )
            .finish()
    }
}

/// A VM closure stored as a runtime value.
#[derive(Clone)]
pub(crate) struct ClosureValue {
    pub(crate) chunks: Shared<Vec<Chunk>>,
    pub(crate) chunk_index: ChunkIdx,
    pub(crate) upvalues: Option<Shared<Vec<Cell>>>,
    pub(crate) bound_args: Vec<RuntimeValue>,
}

impl ClosureValue {
    /// Converts a stack closure to a runtime closure.
    pub(crate) fn from_closure(chunks: &Shared<Vec<Chunk>>, closure: &Closure) -> Self {
        Self {
            chunks: Shared::clone(chunks),
            chunk_index: closure.chunk_index,
            upvalues: closure.upvalues.clone(),
            bound_args: Vec::new(),
        }
    }
}

/// Creates a shared VM cell.
pub(crate) fn new_cell(value: StackValue) -> Cell {
    Shared::new(SharedCell::new(value))
}

/// One frame's local slots.
///
/// A capturing frame only allocates shared cells for slots a nested closure actually captures;
/// its other slots retain the direct-value representation used by non-capturing frames.
/// Slot counts are fixed by the compiler, so boxed slices avoid carrying unused capacity in
/// every frame without adding an allocation or another indirection to local accesses.
pub(crate) enum Locals {
    /// A contiguous, exclusively owned local region for a non-capturing frame.
    Flat(Box<[StackValue]>),
    /// Direct slots plus cells at the sparse set of captured slot positions.
    ///
    /// Boxed so this rarer variant doesn't widen `Locals`, and thus every pushed `Frame`.
    Capturing(Box<CapturingLocals>),
}

pub(crate) struct CapturingLocals {
    slots: Box<[StackValue]>,
    cells: Box<[Option<Cell>]>,
}

/// Receives the shared objects a value or a suspended frame holds, for the cycle collector.
pub(crate) trait ReferenceVisitor {
    fn cell(&mut self, cell: &Cell);
    fn upvalues(&mut self, upvalues: &Shared<Vec<Cell>>);
    fn weak_cell(&mut self, cell: &WeakCell);
    fn stack_value(&mut self, value: &StackValue);
}

fn empty_slots(count: usize) -> Box<[StackValue]> {
    (0..count).map(|_| StackValue::Value(RuntimeValue::None)).collect()
}

impl Locals {
    /// Creates a non-capturing frame.
    pub(crate) fn flat(count: usize) -> Self {
        Locals::Flat(empty_slots(count))
    }

    /// Creates a capture-capable frame.
    pub(crate) fn for_captured_slots(count: usize, captured_slots: &[Slot]) -> Self {
        let mut cells: Box<[Option<Cell>]> = vec![None; count].into();
        for &slot in captured_slots {
            if let Some(cell) = cells.get_mut(slot.index()) {
                *cell = Some(new_cell(StackValue::Value(RuntimeValue::None)));
            }
        }
        Locals::Capturing(Box::new(CapturingLocals {
            slots: empty_slots(count),
            cells,
        }))
    }

    fn slots(&self) -> &[StackValue] {
        match self {
            Locals::Flat(slots) => slots,
            Locals::Capturing(locals) => &locals.slots,
        }
    }

    fn cells(&self) -> impl Iterator<Item = &Cell> {
        match self {
            Locals::Flat(_) => [].iter(),
            Locals::Capturing(locals) => locals.cells.iter(),
        }
        .flatten()
    }

    /// Returns the number of local slots.
    pub(crate) fn len(&self) -> usize {
        self.slots().len()
    }

    #[inline(always)]
    pub(crate) fn locals_mut(&mut self) -> LocalsMut<'_> {
        match self {
            Locals::Flat(slots) => LocalsMut::flat(slots),
            Locals::Capturing(locals) => LocalsMut {
                slots: &mut locals.slots,
                cells: &locals.cells,
            },
        }
    }

    #[inline(always)]
    pub(crate) fn set(&mut self, slot: Slot, value: StackValue) {
        self.locals_mut().set(slot, value);
    }

    /// Reports every shared cell and every directly stored slot to `visitor`.
    pub(crate) fn visit_references(&self, visitor: &mut dyn ReferenceVisitor) {
        self.slots().iter().for_each(|value| visitor.stack_value(value));
        self.cells().for_each(|cell| visitor.cell(cell));
    }

    /// Breaks self-reference cycles in every captured cell this frame's locals hold, returning
    /// `(replacement_cell, weak_original)` pairs for `resume` to resync on next entry (see
    /// [`sanitize_nested_self_reference`] and [`weak_coroutine_cell`]).
    pub(crate) fn downgrade_coroutine_references(&mut self, handle: &CoroutineHandle) -> Vec<(Cell, WeakCell)> {
        let (slots, cells): (_, &mut [Option<Cell>]) = match self {
            Locals::Flat(slots) => (slots, &mut []),
            Locals::Capturing(locals) => (&mut locals.slots, &mut locals.cells),
        };
        for slot in slots.iter_mut() {
            slot.downgrade_coroutine_reference(handle);
        }
        cells
            .iter_mut()
            .flatten()
            .filter_map(|cell| downgrade_captured_cell(cell, handle))
            .collect()
    }

    pub(crate) fn collect_coroutine_handles(&self, handles: &mut Vec<CoroutineHandle>) {
        for slot in self.slots() {
            collect_coroutine_handles_in_stack_value(slot, handles);
        }
        for cell in self.cells() {
            collect_coroutine_handles_in_cell(cell, handles);
        }
    }
}

pub(crate) struct LocalsMut<'a> {
    slots: &'a mut [StackValue],
    cells: &'a [Option<Cell>],
}

impl<'a> LocalsMut<'a> {
    #[inline(always)]
    pub(crate) fn flat(slots: &'a mut [StackValue]) -> Self {
        Self { slots, cells: &[] }
    }

    #[cfg(feature = "debugger")]
    pub(crate) fn len(&self) -> usize {
        self.slots.len()
    }

    /// Clears slots from `from` onward.
    pub(crate) fn reset_from(&mut self, from: usize) {
        for slot in self.slots.iter_mut().skip(from) {
            StackValue::overwrite(slot, StackValue::Value(RuntimeValue::None));
        }
        for cell in self.cells.iter().skip(from).flatten() {
            write_cell(cell, StackValue::Value(RuntimeValue::None));
        }
    }

    /// The cell behind a local that a closure captures, or `None` for a directly stored slot.
    #[inline(always)]
    pub(crate) fn captured_cell(&self, slot: Slot) -> Option<&Cell> {
        self.cells.get(slot.index()).and_then(Option::as_ref)
    }

    /// Reads a local slot.
    #[inline(always)]
    pub(crate) fn get(&self, slot: Slot) -> StackValue {
        match self.captured_cell(slot) {
            Some(cell) => read_cell(cell),
            None => self.slots[slot.index()].upgraded(),
        }
    }

    /// Reads a local slot when it is in range.
    pub(crate) fn get_checked(&self, slot: Slot) -> Option<StackValue> {
        (slot.index() < self.slots.len()).then(|| self.get(slot))
    }

    /// Moves a local out of its slot, leaving `None`.
    ///
    /// Only for slots no closure captures. The compiler guarantees that, so a captured cell
    /// is read instead of cleared.
    #[inline(always)]
    pub(crate) fn take(&mut self, slot: Slot) -> StackValue {
        if let Some(cell) = self.captured_cell(slot) {
            return read_cell(cell);
        }
        match std::mem::replace(&mut self.slots[slot.index()], StackValue::Value(RuntimeValue::None)) {
            taken @ StackValue::Value(_) => taken,
            other => other.upgraded(),
        }
    }

    /// Writes a local slot.
    #[inline(always)]
    pub(crate) fn set(&mut self, slot: Slot, value: StackValue) {
        match self.captured_cell(slot) {
            Some(cell) => write_cell(cell, value),
            None => StackValue::overwrite(&mut self.slots[slot.index()], value),
        }
    }

    /// The number a local holds directly, to update it in place.
    #[inline(always)]
    pub(crate) fn direct_number_mut(&mut self, slot: Slot) -> Option<&mut Number> {
        match self.direct_runtime_value_mut(slot) {
            Some(RuntimeValue::Number(number)) => Some(number),
            _ => None,
        }
    }

    /// Mutably borrows a directly stored runtime value, like [`Self::direct_runtime_value`].
    #[inline(always)]
    pub(crate) fn direct_runtime_value_mut(&mut self, slot: Slot) -> Option<&mut RuntimeValue> {
        if self.captured_cell(slot).is_some() {
            return None;
        }
        match &mut self.slots[slot.index()] {
            StackValue::Value(value) => Some(value),
            _ => None,
        }
    }

    /// Borrows a directly stored runtime value without cloning it.
    ///
    /// Returns `None` for captured slots and internal coroutine markers, whose reads need
    /// the normal upgrade path in [`Self::get`].
    #[inline(always)]
    pub(crate) fn direct_runtime_value(&self, slot: Slot) -> Option<&RuntimeValue> {
        if self.captured_cell(slot).is_some() {
            return None;
        }
        match &self.slots[slot.index()] {
            StackValue::Value(value) => Some(value),
            _ => None,
        }
    }

    /// Returns a captured cell.
    pub(crate) fn cell(&self, slot: Slot) -> &Cell {
        self.captured_cell(slot)
            .expect("bytecode attempted to capture a local slot without a cell")
    }

    #[inline(always)]
    fn restore_downgraded(&mut self, slot: Slot) {
        let stored = &mut self.slots[slot.index()];
        if matches!(stored, StackValue::NestedWeakCoroutine(_)) {
            *stored = stored.upgraded();
        }
    }

    pub(crate) fn append_to_array_at(&mut self, slot: Slot, value: RuntimeValue) -> Result<(), &'static str> {
        if let Some(cell) = self.captured_cell(slot) {
            return append_to_array_cell(cell, value);
        }
        self.restore_downgraded(slot);
        let StackValue::Value(RuntimeValue::Array(array)) = &mut self.slots[slot.index()] else {
            return Err("ForeachCollect accumulator is not an array");
        };
        array_mut(array).push(value);
        Ok(())
    }

    #[inline(always)]
    pub(crate) fn advance_foreach(
        &mut self,
        array_slot: Slot,
        index_slot: Slot,
        value_slot: Slot,
        self_slot: Slot,
    ) -> Result<bool, &'static str> {
        if !self.cells.is_empty()
            && [array_slot, index_slot, value_slot, self_slot]
                .iter()
                .any(|&slot| self.captured_cell(slot).is_some())
        {
            return self.advance_captured_foreach(array_slot, index_slot, value_slot, self_slot);
        }
        self.restore_downgraded(array_slot);
        let slots = &mut *self.slots;
        let StackValue::Value(RuntimeValue::Number(index)) = &slots[index_slot.index()] else {
            return Err("ForeachNext has invalid loop state");
        };
        let index_value = index.value();
        let StackValue::Value(RuntimeValue::Array(array)) = &slots[array_slot.index()] else {
            return Err("ForeachNext array slot is not an array");
        };
        if index_value >= array.len() as f64 {
            return Ok(false);
        }
        let value = array.get(index_value as usize).cloned().unwrap_or(RuntimeValue::None);

        // The loop index was checked above. Update its payload directly so each
        // iteration does not run `StackValue`'s drop path for the old number.
        let StackValue::Value(RuntimeValue::Number(index)) = &mut slots[index_slot.index()] else {
            return Err("ForeachNext has invalid loop state");
        };
        *index = Number::new(index_value + 1.0);
        StackValue::overwrite(&mut slots[value_slot.index()], StackValue::Value(value.clone()));
        StackValue::overwrite(&mut slots[self_slot.index()], StackValue::Value(value));
        Ok(true)
    }

    fn advance_captured_foreach(
        &mut self,
        array_slot: Slot,
        index_slot: Slot,
        value_slot: Slot,
        self_slot: Slot,
    ) -> Result<bool, &'static str> {
        let StackValue::Value(RuntimeValue::Number(index)) = self.get(index_slot) else {
            return Err("ForeachNext has invalid loop state");
        };
        let index_value = index.value();
        let StackValue::Value(RuntimeValue::Array(array)) = self.get(array_slot) else {
            return Err("ForeachNext array slot is not an array");
        };
        if index_value >= array.len() as f64 {
            return Ok(false);
        }
        let value = array.get(index_value as usize).cloned().unwrap_or(RuntimeValue::None);
        self.set(
            index_slot,
            StackValue::Value(RuntimeValue::Number(Number::new(index_value + 1.0))),
        );
        self.set(value_slot, StackValue::Value(value.clone()));
        self.set(self_slot, StackValue::Value(value));
        Ok(true)
    }
}

pub(crate) fn read_cell(cell: &Cell) -> StackValue {
    #[cfg(not(feature = "sync"))]
    {
        cell.borrow().upgraded()
    }
    #[cfg(feature = "sync")]
    {
        cell.read().unwrap().upgraded()
    }
}

fn is_weak_coroutine(cell: &Cell) -> bool {
    #[cfg(not(feature = "sync"))]
    {
        matches!(&*cell.borrow(), StackValue::WeakCoroutine(_))
    }
    #[cfg(feature = "sync")]
    {
        matches!(&*cell.read().unwrap(), StackValue::WeakCoroutine(_))
    }
}

pub(crate) fn is_weak_self_reference(cell: &Cell, handle: &CoroutineHandle) -> bool {
    #[cfg(not(feature = "sync"))]
    {
        matches!(
            &*cell.borrow(),
            StackValue::WeakCoroutine(value) if upgrade_handle(value).is_some_and(|value| same_handle(&value, handle))
        )
    }
    #[cfg(feature = "sync")]
    {
        matches!(
            &*cell.read().unwrap(),
            StackValue::WeakCoroutine(value) if upgrade_handle(value).is_some_and(|value| same_handle(&value, handle))
        )
    }
}

pub(crate) fn downgrade_captured_cell(cell: &mut Cell, handle: &CoroutineHandle) -> Option<(Cell, WeakCell)> {
    let downgraded = weak_coroutine_cell(cell, handle).or_else(|| sanitize_nested_self_reference(cell, handle))?;
    let resync = (Shared::clone(&downgraded), Shared::downgrade(cell));
    // The copy still holds the other generators strongly, and they may hold it in turn.
    cycle::register(&downgraded);
    *cell = downgraded;
    Some(resync)
}

pub(crate) fn weak_coroutine_cell(cell: &Cell, handle: &CoroutineHandle) -> Option<Cell> {
    #[cfg(not(feature = "sync"))]
    {
        let value = cell.borrow();
        matches!(&*value, StackValue::Value(RuntimeValue::Coroutine(value)) if same_handle(value, handle))
            .then(|| new_cell(StackValue::WeakCoroutine(downgrade_handle(handle))))
    }
    #[cfg(feature = "sync")]
    {
        let value = cell.read().unwrap();
        matches!(&*value, StackValue::Value(RuntimeValue::Coroutine(value)) if same_handle(value, handle))
            .then(|| new_cell(StackValue::WeakCoroutine(downgrade_handle(handle))))
    }
}

pub(crate) fn add_number_to_cell(cell: &Cell, rhs: Number) -> bool {
    with_cell_mut(cell, |stored| match stored {
        StackValue::Value(RuntimeValue::Number(number)) => {
            *number = *number + rhs;
            true
        }
        _ => false,
    })
}

pub(crate) fn add_to_cell_in_place(cell: &Cell, rhs: &RuntimeValue) -> Result<bool, builtin::Error> {
    let mut appended_handles = Vec::new();
    collect_coroutine_handles(rhs, &mut appended_handles);
    let appended = {
        #[cfg(not(feature = "sync"))]
        let mut guard = cell.borrow_mut();
        #[cfg(feature = "sync")]
        let mut guard = cell.write().unwrap();
        match &mut *guard {
            StackValue::Value(target) if builtin::can_add_in_place(target) => builtin::add_in_place(target, rhs)?,
            _ => false,
        }
    };
    // The cell guard is released first; only the appended operand is scanned.
    if appended {
        downgrade_coroutine_handles(appended_handles);
        if cycle::runtime_value_may_hold_closure(rhs) {
            cycle::register(cell);
        }
    }
    Ok(appended)
}

/// Applies `cell[key] = value` to a dict or array held directly in `cell`, without copying it
/// when the cell is its only owner. Returns `false`, leaving the cell and `value` untouched, for
/// any other combination.
pub(crate) fn set_index_in_cell(
    cell: &Cell,
    key: &RuntimeValue,
    value: &mut RuntimeValue,
) -> Result<bool, builtin::Error> {
    let mut stored_handles = Vec::new();
    collect_coroutine_handles(value, &mut stored_handles);
    let candidate = cycle::runtime_value_may_hold_closure(value);
    let updated = {
        #[cfg(not(feature = "sync"))]
        let mut guard = cell.borrow_mut();
        #[cfg(feature = "sync")]
        let mut guard = cell.write().unwrap();
        match &mut *guard {
            StackValue::Value(target) => builtin::set_in_place(target, key, value)?,
            _ => false,
        }
    };
    if updated {
        downgrade_coroutine_handles(stored_handles);
        if candidate {
            cycle::register(cell);
        }
    }
    Ok(updated)
}

/// Runs `f` on the value held in `cell`, with the cell exclusively borrowed.
fn with_cell_mut<R>(cell: &Cell, f: impl FnOnce(&mut StackValue) -> R) -> R {
    #[cfg(not(feature = "sync"))]
    let mut guard = cell.borrow_mut();
    #[cfg(feature = "sync")]
    let mut guard = cell.write().unwrap();
    f(&mut guard)
}

/// Applies `cell[k1]...[kn] = value` to a value held directly in `cell`, without copying the
/// containers along the path when the cell is its only owner. Returns `false`, leaving the cell
/// and `value` untouched, when the cell holds anything else.
pub(crate) fn set_path_in_cell(
    cell: &Cell,
    keys: &[RuntimeValue],
    value: &mut RuntimeValue,
) -> Result<bool, builtin::Error> {
    let mut stored_handles = Vec::new();
    collect_coroutine_handles(value, &mut stored_handles);
    let candidate = cycle::runtime_value_may_hold_closure(value);
    let updated = with_cell_mut(cell, |stored| match stored {
        StackValue::Value(target) => builtin::set_path_in_place(target, keys, value).map(|()| true),
        _ => Ok(false),
    })?;
    if updated {
        downgrade_coroutine_handles(stored_handles);
        if candidate {
            cycle::register(cell);
        }
    }
    Ok(updated)
}

/// Applies `cell[k1]...[kn] + rhs` to the number, string or array at that path of a value held
/// directly in `cell`, in place. Returns `false`, leaving the cell untouched, for any other
/// combination.
pub(crate) fn add_path_in_cell(cell: &Cell, keys: &[RuntimeValue], rhs: &RuntimeValue) -> Result<bool, builtin::Error> {
    let mut appended_handles = Vec::new();
    collect_coroutine_handles(rhs, &mut appended_handles);
    let appended = with_cell_mut(cell, |stored| {
        let StackValue::Value(target) = stored else {
            return Ok(false);
        };
        let Some(element) = builtin::path_element_mut(target, keys) else {
            return Ok(false);
        };
        if let (RuntimeValue::Number(number), RuntimeValue::Number(n)) = (&mut *element, rhs) {
            *number = *number + *n;
            return Ok(true);
        }
        builtin::add_in_place(element, rhs)
    })?;
    if appended {
        downgrade_coroutine_handles(appended_handles);
        if cycle::runtime_value_may_hold_closure(rhs) {
            cycle::register(cell);
        }
    }
    Ok(appended)
}

/// Whether every step of `keys` names an existing entry of a value held directly in `cell`.
pub(crate) fn path_exists_in_cell(cell: &Cell, keys: &[RuntimeValue]) -> bool {
    with_cell_mut(cell, |stored| match stored {
        StackValue::Value(target) => builtin::path_exists(target, keys),
        _ => false,
    })
}

/// Writes a VM cell and cleans up nested coroutine cycles.
pub(crate) fn write_cell(cell: &Cell, value: StackValue) {
    let mut written_handles = Vec::new();
    if let StackValue::Value(value) = &value {
        collect_coroutine_handles(value, &mut written_handles);
    }
    let candidate = cycle::may_hold_closure(&value);
    #[cfg(not(feature = "sync"))]
    {
        *cell.borrow_mut() = value;
    }
    #[cfg(feature = "sync")]
    {
        *cell.write().unwrap() = value;
    }
    downgrade_coroutine_handles(written_handles);
    if candidate {
        cycle::register(cell);
    }
}

/// Appends to an array cell.
pub(crate) fn append_to_array_cell(cell: &Cell, value: RuntimeValue) -> Result<(), &'static str> {
    let mut appended_handles = Vec::new();
    collect_coroutine_handles(&value, &mut appended_handles);
    let candidate = cycle::runtime_value_may_hold_closure(&value);
    #[cfg(not(feature = "sync"))]
    {
        let mut stored = cell.borrow_mut();
        let StackValue::Value(RuntimeValue::Array(array)) = &mut *stored else {
            return Err("ForeachCollect accumulator is not an array");
        };
        array_mut(array).push(value);
    }
    #[cfg(feature = "sync")]
    {
        let mut stored = cell.write().unwrap();
        let StackValue::Value(RuntimeValue::Array(array)) = &mut *stored else {
            return Err("ForeachCollect accumulator is not an array");
        };
        array_mut(array).push(value);
    }
    // Scan only the new value to keep `foreach` collection linear.
    downgrade_coroutine_handles(appended_handles);
    if candidate {
        cycle::register(cell);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advance_foreach_reports_progress_and_updates_loop_slots() {
        let mut locals = Locals::flat(4);
        assert_advance_foreach(locals.locals_mut());
    }

    #[test]
    fn advance_foreach_preserves_captured_loop_slots() {
        let mut locals = Locals::for_captured_slots(4, &[Slot::new(0), Slot::new(3)]);
        assert_advance_foreach(locals.locals_mut());
    }

    fn assert_advance_foreach(mut locals: LocalsMut<'_>) {
        let values = RuntimeValue::Array(Shared::new(vec![
            RuntimeValue::Number(10.into()),
            RuntimeValue::Number(20.into()),
        ]));
        locals.set(Slot::new(0), StackValue::Value(RuntimeValue::None));
        locals.set(Slot::new(1), StackValue::Value(values));
        locals.set(Slot::new(2), StackValue::Value(RuntimeValue::Number(0.into())));

        assert!(
            locals
                .advance_foreach(Slot::new(1), Slot::new(2), Slot::new(3), Slot::new(0))
                .unwrap()
        );
        assert_eq!(
            into_value(locals.get(Slot::new(2))),
            RuntimeValue::Number(1.into()),
            "the loop index advances after loading an element"
        );
        assert_eq!(into_value(locals.get(Slot::new(3))), RuntimeValue::Number(10.into()));
        assert_eq!(into_value(locals.get(Slot::new(0))), RuntimeValue::Number(10.into()));

        assert!(
            locals
                .advance_foreach(Slot::new(1), Slot::new(2), Slot::new(3), Slot::new(0))
                .unwrap()
        );
        assert!(
            !locals
                .advance_foreach(Slot::new(1), Slot::new(2), Slot::new(3), Slot::new(0))
                .unwrap()
        );
        assert_eq!(into_value(locals.get(Slot::new(3))), RuntimeValue::Number(20.into()));
        assert_eq!(into_value(locals.get(Slot::new(0))), RuntimeValue::Number(20.into()));
    }

    fn into_value(value: StackValue) -> RuntimeValue {
        match value {
            StackValue::Value(value) => value,
            StackValue::Closure(_) => panic!("test locals only contain runtime values"),
            StackValue::WeakCoroutine(_) | StackValue::NestedWeakCoroutine(_) => {
                panic!("test locals only contain runtime values")
            }
        }
    }
}
