//! Typed `u16` operands of the bytecode, so a slot cannot be passed where a constant or chunk index is expected.

macro_rules! define_index {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
        #[repr(transparent)]
        pub(crate) struct $name(pub(crate) u16);

        // The index types share one surface, so some types leave parts of it unused.
        #[allow(dead_code)]
        impl $name {
            /// Wraps a raw operand.
            pub(crate) const fn new(raw: u16) -> Self {
                Self(raw)
            }

            /// Returns the raw operand.
            pub(crate) const fn raw(self) -> u16 {
                self.0
            }

            /// Returns the position in the table this index addresses.
            pub(crate) const fn index(self) -> usize {
                self.0 as usize
            }

            /// Returns the index of the entry at `position`, clamped to the largest index when it does
            /// not fit. `verify_chunks` rejects a table that long, so the clamped value never runs.
            pub(crate) fn saturating_from_position(position: usize) -> Self {
                Self(u16::try_from(position).unwrap_or(u16::MAX))
            }

            /// Returns the index of the entry at position `position`, or `None` if it does not fit.
            pub(crate) fn from_position(position: usize) -> Option<Self> {
                u16::try_from(position).ok().map(Self)
            }
        }

        impl From<u16> for $name {
            fn from(raw: u16) -> Self {
                Self(raw)
            }
        }

        impl From<$name> for usize {
            fn from(value: $name) -> Self {
                Self::from(value.0)
            }
        }

        impl From<$name> for u16 {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

define_index!(
    /// A local variable slot of a frame.
    Slot
);
define_index!(
    /// A captured variable of a closure.
    UpvalueIdx
);
define_index!(
    /// An entry of a chunk's constant table.
    ConstIdx
);
define_index!(
    /// A compiled chunk (function body).
    ChunkIdx
);
define_index!(
    /// An entry of a chunk's static closure table.
    StaticClosureIdx
);
define_index!(
    /// A number of call arguments.
    ArgCount
);

impl Slot {
    /// The slot holding the pipeline value (`.` / `self`).
    pub(crate) const SELF: Slot = Slot(0);

    /// Returns the slot after this one.
    pub(crate) fn next(self) -> Slot {
        self.offset(1)
    }

    /// Returns the slot `count` places after this one.
    pub(crate) fn offset(self, count: usize) -> Slot {
        Slot::saturating_from_position(self.index() + count)
    }
}

impl ChunkIdx {
    /// The entry chunk of a program.
    pub(crate) const ENTRY: ChunkIdx = ChunkIdx(0);
}
