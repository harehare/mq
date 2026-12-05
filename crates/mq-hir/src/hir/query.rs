//! Query methods for the HIR: read-only accessors over symbols, scopes, and sources.

use rustc_hash::FxHashMap;
use smol_str::SmolStr;

use crate::{
    Hir, Symbol, SymbolKind,
    scope::{Scope, ScopeId},
    source::SourceId,
    symbol::SymbolId,
};

impl Hir {
    /// Returns `true` if the symbol belongs to the built-in source.
    pub fn is_builtin_symbol(&self, symbol: &Symbol) -> bool {
        symbol.source.source_id == Some(self.builtin.source_id)
    }

    /// Returns `true` if the source was loaded by an `include` or `import`.
    pub fn is_module_source(&self, source_id: SourceId) -> bool {
        self.module_sources.contains(&source_id)
    }

    /// Returns `true` if any `include` or `import` loaded a source.
    pub fn has_module_sources(&self) -> bool {
        !self.module_sources.is_empty()
    }

    /// Returns an iterator over symbols for a specific source using the index.
    /// This is much faster than iterating over all symbols and filtering.
    pub fn symbols_for_source(&self, source_id: SourceId) -> impl Iterator<Item = (SymbolId, &Symbol)> + '_ {
        self.source_symbols
            .get(&source_id)
            .into_iter()
            .flat_map(move |symbol_ids| {
                symbol_ids
                    .iter()
                    .filter_map(move |&symbol_id| self.symbols.get(symbol_id).map(|symbol| (symbol_id, symbol)))
            })
    }

    /// Returns a list of unused user-defined functions for a given source
    pub fn unused_functions(&self, source_id: SourceId) -> Vec<(SymbolId, &Symbol)> {
        // Build usage map and collect functions using the index for fast lookup
        // This only iterates over symbols from the specific source, not all symbols
        let mut usage_map: FxHashMap<&SmolStr, bool> = FxHashMap::default();
        let mut user_functions = Vec::new();

        for (symbol_id, symbol) in self.symbols_for_source(source_id) {
            // Collect user-defined functions from this source
            if symbol.is_function() && !self.is_builtin_symbol(symbol) && !symbol.is_internal_function() {
                if let Some(ref name) = symbol.value {
                    usage_map.entry(name).or_insert(false);
                    user_functions.push((symbol_id, symbol));
                }
            }
            // Mark functions as used if they're referenced
            else if let Some(ref name) = symbol.value
                && matches!(symbol.kind, SymbolKind::Call | SymbolKind::Ref | SymbolKind::Argument)
            {
                usage_map.entry(name).and_modify(|used| *used = true).or_insert(true);
            }
        }

        // Filter out used functions (O(m) where m = number of user functions in this source)
        user_functions
            .into_iter()
            .filter(|(_, symbol)| {
                symbol
                    .value
                    .as_ref()
                    .and_then(|name| usage_map.get(name))
                    .is_none_or(|&used| !used)
            })
            .collect()
    }

    /// Returns the documentation of builtin functions.
    #[inline(always)]
    pub fn builtins(&self) -> impl Iterator<Item = &'static mq_help::BuiltinDoc> {
        self.builtin.docs.functions()
    }

    #[inline(always)]
    /// How many trailing arguments of the call `call` are bracket-access keys: the `"k"` of
    /// `f(x)["k"]`, which the HIR lists as a further argument of `f`.
    pub fn bracket_key_count(&self, call: SymbolId) -> usize {
        self.bracket_key_counts.get(&call).copied().unwrap_or(0)
    }

    /// How many `[...]` groups the call has: `a[0][1]` has two, the slice `a[0:1]` one.
    pub fn bracket_group_count(&self, call: SymbolId) -> usize {
        self.bracket_group_counts.get(&call).copied().unwrap_or(0)
    }

    /// The condition of the `if`, `elif`, `unless`, `while` or `until` `construct`, if it lowers
    /// to a symbol. A bare environment read such as `$FLAG` does not.
    pub fn condition(&self, construct: SymbolId) -> Option<SymbolId> {
        self.conditions.get(&construct).copied()
    }

    /// Whether `symbol_id` is a `var` binding. `let` and `as` bindings are not.
    pub fn is_mutable_variable(&self, symbol_id: SymbolId) -> bool {
        self.mutable_variables.contains(&symbol_id)
    }

    /// Returns the symbol with the given id.
    pub fn symbol(&self, symbol_id: SymbolId) -> Option<&Symbol> {
        self.symbols.get(symbol_id)
    }

    /// Iterates over all symbols.
    #[inline(always)]
    pub fn symbols(&self) -> impl Iterator<Item = (SymbolId, &Symbol)> {
        self.symbols.iter()
    }

    /// Returns the scope with the given id.
    #[inline(always)]
    pub fn scope(&self, scope_id: ScopeId) -> Option<&Scope> {
        self.scopes.get(scope_id)
    }

    /// Iterates over all scopes.
    #[inline(always)]
    pub fn scopes(&self) -> impl Iterator<Item = (ScopeId, &Scope)> {
        self.scopes.iter()
    }
}
