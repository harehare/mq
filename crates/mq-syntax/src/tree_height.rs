//! Height of the syntax tree under construction.
//!
//! `depth` only counts recursion. Left-nested chains such as `1 + 1 + ...` or `f()()()` are
//! parsed in a loop, yet each link still adds a level that later recursive tree walks pay for.
//! Parsers therefore track the height separately and reject trees above `MAX_PARSE_DEPTH`.

use crate::ast::parser::MAX_PARSE_DEPTH;

/// Height of the subtree being parsed.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TreeHeight(usize);

/// The height of the enclosing expression, set aside by [`TreeHeight::begin`].
#[derive(Debug, Clone, Copy)]
#[must_use = "pass it to `TreeHeight::end` or `TreeHeight::wrap`"]
pub(crate) struct Enclosing(usize);

impl TreeHeight {
    /// A subtree whose root sits at nesting `depth`.
    pub(crate) fn new(depth: usize) -> Self {
        Self(depth)
    }

    /// Starts measuring a new subtree rooted at `depth`.
    pub(crate) fn begin(&mut self, depth: usize) -> Enclosing {
        Enclosing(std::mem::replace(&mut self.0, depth))
    }

    /// Finishes the subtree and folds it into the enclosing expression.
    pub(crate) fn end(&mut self, enclosing: Enclosing) {
        self.0 = self.0.max(enclosing.0);
    }

    /// Folds in a subtree measured separately, such as one parsed by a nested parser.
    pub(crate) fn absorb(&mut self, other: TreeHeight) {
        self.0 = self.0.max(other.0);
    }

    /// Puts a new node above the subtree and `sibling`, the expression set aside by
    /// [`begin`](Self::begin). Returns `false` when the tree is now too high.
    #[must_use]
    pub(crate) fn wrap(&mut self, sibling: Enclosing) -> bool {
        self.0 = self.0.max(sibling.0) + 1;
        self.0 <= MAX_PARSE_DEPTH
    }

    /// Puts a new node above `child`, the expression set aside by [`begin`](Self::begin). The
    /// subtrees measured since then are its other children, whose height already counts the node.
    #[must_use]
    pub(crate) fn wrap_over(&mut self, child: Enclosing) -> bool {
        self.0 = self.0.max(child.0 + 1);
        self.0 <= MAX_PARSE_DEPTH
    }

    /// Puts a new node above the subtree, with no sibling beyond the current `depth`.
    #[must_use]
    pub(crate) fn wrap_at(&mut self, depth: usize) -> bool {
        self.wrap(Enclosing(depth))
    }
}
