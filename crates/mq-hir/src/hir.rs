use rustc_hash::{FxHashMap, FxHashSet};
use slotmap::SlotMap;
use smol_str::SmolStr;
use url::Url;

use crate::{
    builtin::Builtin,
    scope::{Scope, ScopeId, ScopeKind},
    source::{Source, SourceId, SourceInfo},
    symbol::{Symbol, SymbolId, SymbolKind},
};

mod lower;
mod query;

/// High-level intermediate representation of mq sources: their symbols, scopes and references.
#[derive(Debug)]
pub struct Hir {
    /// Builtin module state.
    pub builtin: Builtin,
    pub(crate) module_loader: mq_lang::ModuleLoader,
    pub(crate) scopes: SlotMap<ScopeId, Scope>,
    pub(crate) symbols: SlotMap<SymbolId, Symbol>,
    pub(crate) sources: SlotMap<SourceId, Source>,
    pub(crate) source_scopes: FxHashMap<SourceId, ScopeId>,
    pub(crate) references: FxHashMap<SymbolId, SymbolId>,
    /// Refs resolved via included sources rather than their own scope chain.
    pub(crate) fallback_references: FxHashSet<SymbolId>,
    pub(crate) source_symbols: FxHashMap<SourceId, Vec<SymbolId>>,
    /// Sources loaded by `include` and `import`, unless opened explicitly.
    pub(crate) module_sources: FxHashSet<SourceId>,
    /// Sources added through `add_nodes`. They are never module sources, even when included.
    pub(crate) opened_sources: FxHashSet<SourceId>,
    /// URLs of the sources being loaded, outermost first.
    pub(crate) loading_sources: Vec<Url>,
    /// `include` and `import` symbols whose module is already being loaded.
    pub(crate) circular_modules: FxHashSet<SymbolId>,
    /// The alias of each `import "path" as alias` symbol.
    pub(crate) import_aliases: FxHashMap<SymbolId, SmolStr>,
    pub(crate) symbol_insertion_counter: u32,
    /// Declarations a reference can resolve to, by name.
    pub(crate) name_index: FxHashMap<SmolStr, Vec<SymbolId>>,
    /// Same ids as `name_index`, grouped by the scope that declares them.
    /// Child scopes of each scope that leave their `let` bindings visible after the construct.
    pub(crate) leaking_scopes: FxHashMap<ScopeId, Vec<ScopeId>>,
    /// For each call `f(x)[k]`, how many of its trailing arguments are bracket-access keys.
    pub(crate) bracket_key_counts: FxHashMap<SymbolId, usize>,
    /// For each `a::b::c` access, its path segments after the first, in order.
    pub(crate) qualified_segments: FxHashMap<SymbolId, Vec<SymbolId>>,
    /// For each call `a[0][1]`, how many bracket groups it has. A slice `a[0:1]` is one group.
    pub(crate) bracket_group_counts: FxHashMap<SymbolId, usize>,
    /// `Variable` symbols declared with `var`.
    pub(crate) mutable_variables: FxHashSet<SymbolId>,
    /// The condition of each `if`, `elif`, `unless`, `while` and `until` whose condition lowers
    /// to a symbol. For a `let` or `var` condition it is the binding.
    pub(crate) conditions: FxHashMap<SymbolId, SymbolId>,
    /// The construct whose condition is being lowered.
    pub(crate) lowering_condition_of: Option<SymbolId>,
    pub(crate) scope_name_index: FxHashMap<ScopeId, FxHashMap<SmolStr, Vec<SymbolId>>>,
}

impl Default for Hir {
    fn default() -> Self {
        Self::new(mq_lang::ModuleLoader::default())
    }
}

/// Whether an mq-hir feature declares builtins that the runtime build may lack.
fn declared_by_feature(capability: Option<&str>) -> bool {
    (cfg!(feature = "http") && capability == Some("http"))
        || (cfg!(feature = "html-parse") && capability == Some("html-parse"))
}

impl Hir {
    /// Creates a new `Hir` instance.
    ///
    /// # Parameters
    /// - `module_loader`: The module loader used to resolve and load external modules during compilation.
    pub fn new(module_loader: mq_lang::ModuleLoader) -> Self {
        let mut sources = SlotMap::default();
        let mut scopes = SlotMap::default();

        let source = Source::new(None);
        let builtin_source_id = sources.insert(source);
        let builtin_scope_id = scopes.insert(Scope::new(
            SourceInfo::new(Some(builtin_source_id), None),
            ScopeKind::Module(builtin_source_id),
            None,
        ));
        let mut source_scopes = FxHashMap::default();
        source_scopes.insert(builtin_source_id, builtin_scope_id);

        Self {
            builtin: Builtin::new(builtin_source_id, builtin_scope_id),
            symbols: SlotMap::default(),
            sources,
            scopes,
            module_loader,
            source_scopes,
            references: FxHashMap::default(),
            fallback_references: FxHashSet::default(),
            source_symbols: FxHashMap::default(),
            module_sources: FxHashSet::default(),
            opened_sources: FxHashSet::default(),
            loading_sources: Vec::new(),
            circular_modules: FxHashSet::default(),
            import_aliases: FxHashMap::default(),
            symbol_insertion_counter: 0,
            name_index: FxHashMap::default(),
            leaking_scopes: FxHashMap::default(),
            bracket_key_counts: FxHashMap::default(),
            qualified_segments: FxHashMap::default(),
            bracket_group_counts: FxHashMap::default(),
            mutable_variables: FxHashSet::default(),
            conditions: FxHashMap::default(),
            lowering_condition_of: None,
            scope_name_index: FxHashMap::default(),
        }
    }

    /// Registers an empty source and its module scope.
    pub fn add_new_source(&mut self, url: Option<Url>) -> (SourceId, ScopeId) {
        let source_id = self.add_source(Source::new(url));
        let scope_id = self.add_scope(Scope::new(
            SourceInfo::new(Some(source_id), None),
            ScopeKind::Module(source_id),
            None,
        ));
        self.source_scopes.insert(source_id, scope_id);

        (source_id, scope_id)
    }

    /// Adds `code` to an existing source and scope.
    pub fn add_line_of_code(&mut self, source_id: SourceId, scope_id: ScopeId, code: &str) {
        let (nodes, _) = mq_syntax::parse_recovery(code);

        self.source_scopes.insert(source_id, scope_id);

        nodes.iter().for_each(|node| {
            self.add_expr(node, source_id, scope_id, None);
        });
    }

    /// Parses `code` and adds it as a source, returning its ids and the syntax errors.
    ///
    /// The HIR is built from the recovered tree even when there are errors. Empty and
    /// comment-only code reports none.
    pub fn add_code(&mut self, url: Option<Url>, code: &str) -> (SourceId, ScopeId, Vec<mq_syntax::Diagnostic>) {
        let (nodes, errors) = mq_syntax::parse_recovery(code);
        let (source_id, scope_id) = self.add_nodes(url.unwrap_or(Url::parse("file:///").unwrap()), &nodes);
        let errors = if is_expression_free(code) {
            Vec::new()
        } else {
            errors.diagnostics(code)
        };

        (source_id, scope_id, errors)
    }

    /// Declares a value the host defines at runtime (like `Engine::define_string_value` or
    /// `register_fn`), so references to `name` resolve. Does nothing when builtins are disabled.
    pub fn declare_global(&mut self, name: &str) {
        self.add_builtin();
        if self.builtin.disabled {
            return;
        }
        self.add_symbol(Symbol {
            value: Some(name.into()),
            kind: SymbolKind::Variable,
            source: SourceInfo::new(Some(self.builtin.source_id), None),
            scope: self.builtin.scope_id,
            doc: Vec::new(),
            parent: None,
            insertion_order: 0,
        });
        self.resolve();
    }

    /// Loads the builtin module and declares the native builtins into the HIR once, unless builtins are
    /// disabled. A self hosted HIR (`builtin.mq` is the source) skips the module.
    pub fn add_builtin(&mut self) {
        if self.builtin.loaded || self.builtin.disabled {
            return;
        }

        self.builtin.loaded = true;

        if !self.builtin.self_hosted {
            let (nodes, _) = mq_syntax::parse_recovery(mq_lang::BUILTIN_MODULE_FILE);

            nodes.iter().for_each(|node| {
                self.add_expr(node, self.builtin.source_id, self.builtin.scope_id, None);
            });
        }

        let source_id = self.builtin.source_id;
        let scope_id = self.builtin.scope_id;

        for doc in self.builtin.docs.iter().filter(|doc| {
            doc.is_available(|name| mq_lang::is_builtin_function(name) || declared_by_feature(doc.capability))
        }) {
            for name in doc.names() {
                let kind = match doc.kind {
                    mq_help::DocKind::Function | mq_help::DocKind::Internal => {
                        SymbolKind::Function(doc.params.iter().map(|p| (*p).into()).collect::<Vec<_>>())
                    }
                    mq_help::DocKind::Selector => {
                        let token = mq_syntax::Token::new(mq_syntax::TokenKind::Selector(name.into()));
                        match mq_syntax::Selector::try_from(&token) {
                            Ok(selector) => SymbolKind::Selector(selector),
                            Err(_) => continue,
                        }
                    }
                };
                self.add_symbol(Symbol {
                    value: Some(name.into()),
                    kind,
                    source: SourceInfo::new(Some(source_id), None),
                    scope: scope_id,
                    doc: vec![(mq_syntax::Range::default(), doc.description.to_string())],
                    parent: None,
                    insertion_order: 0,
                });
            }
        }
    }

    /// Adds an already parsed source, replacing the contents of any source with the same URL.
    pub fn add_nodes(&mut self, url: Url, nodes: &[mq_syntax::Shared<mq_syntax::CstNode>]) -> (SourceId, ScopeId) {
        let (source_id, scope_id) = self.load_nodes(url, nodes);
        self.opened_sources.insert(source_id);
        self.module_sources.remove(&source_id);
        (source_id, scope_id)
    }

    /// Releases a source opened with `add_nodes`, e.g. when its document closes.
    ///
    /// A source that other sources still resolve references into, or import or include, is kept as a module source
    /// and reloaded through the module loader.
    pub fn remove_source(&mut self, url: &Url) {
        let Some(source_id) = self.source_by_url(url) else {
            return;
        };
        if !self.opened_sources.remove(&source_id) {
            return;
        }

        let referenced_elsewhere = self.references.iter().any(|(ref_id, def_id)| {
            let in_source = |id: &SymbolId| {
                self.symbols
                    .get(*id)
                    .is_some_and(|s| s.source.source_id == Some(source_id))
            };
            in_source(def_id) && !in_source(ref_id)
        });
        let directives = self.directives_into(source_id);
        if referenced_elsewhere || !directives.is_empty() {
            // The import may now resolve to another file, so contents are never attached to the old URL.
            let (same, moved): (Vec<_>, Vec<_>) = directives
                .into_iter()
                .partition(|(_, name)| self.module_url(name).is_none_or(|u| u == *url));

            if same.is_empty() && !moved.is_empty() {
                // Nothing resolved here before, but a replacement may now depend on this file.
                self.rebind_directives(&moved);
                self.resolve();
                if !self.directives_into(source_id).is_empty() {
                    return;
                }
            } else {
                // Reload the saved module so discarded editor edits do not linger.
                let code = same.first().and_then(|(_, name)| self.module_loader.resolve(name).ok());
                self.add_module_code(url.clone(), &code.unwrap_or_default());
                self.rebind_directives(&moved);
                self.resolve();
                return;
            }
        }

        self.remove_source_contents(source_id);
        if let Some(scope_id) = self.source_scopes.remove(&source_id) {
            self.scopes.remove(scope_id);
            self.leaking_scopes.remove(&scope_id);
            self.scope_name_index.remove(&scope_id);
        }
        self.module_sources.remove(&source_id);
        self.sources.remove(source_id);
        self.resolve();
    }

    /// Imports and includes in other sources that point at `source_id`, with their module names.
    fn directives_into(&self, source_id: SourceId) -> Vec<(SymbolId, SmolStr)> {
        self.symbols
            .iter()
            .filter_map(|(id, s)| match (&s.kind, &s.value) {
                (SymbolKind::Import(m) | SymbolKind::Include(m), Some(name))
                    if *m == source_id && s.source.source_id != Some(source_id) =>
                {
                    Some((id, name.clone()))
                }
                _ => None,
            })
            .collect()
    }

    /// Whether `source_id` imports or includes, directly or not, a source that is being loaded.
    pub(crate) fn reaches_loading_source(&self, source_id: SourceId) -> bool {
        let mut visited = FxHashSet::default();
        let mut stack = vec![source_id];
        while let Some(current) = stack.pop() {
            if !visited.insert(current) {
                continue;
            }
            for (_, symbol) in self.symbols_for_source(current) {
                if let SymbolKind::Import(target) | SymbolKind::Include(target) = symbol.kind {
                    if self
                        .url_by_source(&target)
                        .is_some_and(|u| self.loading_sources.contains(u))
                    {
                        return true;
                    }
                    stack.push(target);
                }
            }
        }
        false
    }

    /// Whether `from` is `to` or imports or includes it, directly or not.
    pub(crate) fn source_reaches(&self, from: SourceId, to: SourceId) -> bool {
        let mut visited = FxHashSet::default();
        let mut stack = vec![from];
        while let Some(current) = stack.pop() {
            if current == to {
                return true;
            }
            if !visited.insert(current) {
                continue;
            }
            for (_, symbol) in self.symbols_for_source(current) {
                if let SymbolKind::Import(target) | SymbolKind::Include(target) = symbol.kind {
                    stack.push(target);
                }
            }
        }
        false
    }

    /// Whether a directive flagged as circular still has a path back to its own source.
    pub(crate) fn is_circular_directive(&self, symbol_id: SymbolId, symbol: &Symbol) -> bool {
        match (&symbol.kind, symbol.source.source_id) {
            (SymbolKind::Import(target) | SymbolKind::Include(target), Some(source_id)) => {
                self.circular_modules.contains(&symbol_id) && self.source_reaches(*target, source_id)
            }
            _ => false,
        }
    }

    /// Points directives at the source their module name resolves to now.
    fn rebind_directives(&mut self, directives: &[(SymbolId, SmolStr)]) {
        for (symbol_id, name) in directives {
            let Some(url) = self.module_url(name) else {
                continue;
            };
            let (new_id, _) = self.load_directive_source(name, url);
            if let Some(symbol) = self.symbols.get_mut(*symbol_id) {
                match &mut symbol.kind {
                    SymbolKind::Import(id) | SymbolKind::Include(id) => *id = new_id,
                    _ => {}
                }
            }
        }
    }

    /// Loads the source of an `include` or `import`.
    pub(crate) fn add_module_code(&mut self, url: Url, code: &str) -> SourceId {
        let (nodes, _) = mq_syntax::parse_recovery(code);
        let (source_id, _) = self.load_nodes(url, &nodes);
        if !self.opened_sources.contains(&source_id) {
            self.module_sources.insert(source_id);
        }
        source_id
    }

    fn load_nodes(&mut self, url: Url, nodes: &[mq_syntax::Shared<mq_syntax::CstNode>]) -> (SourceId, ScopeId) {
        self.add_builtin();

        let source_id = self
            .source_by_url(&url)
            .inspect(|source_id| self.remove_source_contents(*source_id))
            .unwrap_or_else(|| self.add_source(Source::new(Some(url.clone()))));

        let scope_id = self.scope_by_source(&source_id).unwrap_or_else(|| {
            self.add_scope(Scope::new(
                SourceInfo::new(Some(source_id), None),
                ScopeKind::Module(source_id),
                None,
            ))
        });

        self.source_scopes.insert(source_id, scope_id);

        self.loading_sources.push(url);
        nodes.iter().for_each(|node| {
            self.add_expr(node, source_id, scope_id, None);
        });
        self.loading_sources.pop();
        self.resolve();

        (source_id, scope_id)
    }

    /// Returns the source registered under `url`.
    pub fn source_by_url(&self, url: &Url) -> Option<SourceId> {
        self.sources
            .iter()
            .find_map(|(s, data)| data.url.as_ref().and_then(|u| if *u == *url { Some(s) } else { None }))
    }

    /// Returns the URL associated with a given source_id.
    /// Returns None if the source_id doesn't exist or has no associated URL.
    pub fn url_by_source(&self, source_id: &SourceId) -> Option<&Url> {
        self.sources.get(*source_id).and_then(|source| source.url.as_ref())
    }

    fn scope_by_source(&self, source_id: &SourceId) -> Option<ScopeId> {
        self.source_scopes.get(source_id).copied()
    }

    /// Removes a source's symbols and nested scopes, keeping its module scope for reuse.
    fn remove_source_contents(&mut self, source_id: SourceId) {
        self.symbols
            .retain(|_, symbol| symbol.source.source_id != Some(source_id));
        self.source_symbols.remove(&source_id);

        let module_scope_id = self.scope_by_source(&source_id);
        self.scopes
            .retain(|scope_id, scope| scope.source.source_id != Some(source_id) || Some(scope_id) == module_scope_id);
        if let Some(scope) = module_scope_id.and_then(|id| self.scopes.get_mut(id)) {
            scope.children.clear();
        }
        let scopes = &self.scopes;
        self.leaking_scopes.retain(|parent, children| {
            children.retain(|child| scopes.contains_key(*child));
            scopes.contains_key(*parent) && !children.is_empty()
        });

        let symbols = &self.symbols;
        self.circular_modules
            .retain(|symbol_id| symbols.contains_key(*symbol_id));
        self.import_aliases.retain(|import, _| symbols.contains_key(*import));
        self.bracket_key_counts.retain(|call, _| symbols.contains_key(*call));
        self.qualified_segments
            .retain(|access, _| symbols.contains_key(*access));
        self.bracket_group_counts.retain(|call, _| symbols.contains_key(*call));
        self.mutable_variables.retain(|id| symbols.contains_key(*id));
        self.conditions
            .retain(|construct, cond| symbols.contains_key(*construct) && symbols.contains_key(*cond));
        self.references
            .retain(|ref_id, def_id| symbols.contains_key(*ref_id) && symbols.contains_key(*def_id));
        let references = &self.references;
        self.fallback_references
            .retain(|ref_id| references.contains_key(ref_id));
        self.name_index.retain(|_, ids| {
            ids.retain(|id| symbols.contains_key(*id));
            !ids.is_empty()
        });
        self.scope_name_index.retain(|_, names| {
            names.retain(|_, ids| {
                ids.retain(|id| symbols.contains_key(*id));
                !ids.is_empty()
            });
            !names.is_empty()
        });
    }

    /// Whether a `let` in this scope stays visible to the pipe steps after its construct:
    /// the bodies of `if`/`elif`/`else`/`unless` and loops, but not `match` arms or functions.
    fn scope_leaks_bindings(&self, kind: &ScopeKind) -> bool {
        let (ScopeKind::Block(owner) | ScopeKind::Loop(owner)) = kind else {
            return false;
        };
        self.symbols.get(*owner).is_some_and(|owner| {
            matches!(
                owner.kind,
                SymbolKind::If
                    | SymbolKind::Elif
                    | SymbolKind::Else
                    | SymbolKind::Unless
                    | SymbolKind::While
                    | SymbolKind::Until
                    | SymbolKind::Loop
                    | SymbolKind::Foreach
            )
        })
    }

    fn add_scope(&mut self, scope: Scope) -> ScopeId {
        let parent_scope_id = scope.parent_id;
        let leaks = self.scope_leaks_bindings(&scope.kind);
        let scope_id = self.scopes.insert(scope);
        if let Some(parent_scope_id) = parent_scope_id.filter(|_| leaks) {
            self.leaking_scopes.entry(parent_scope_id).or_default().push(scope_id);
        }

        if let Some(parent_scope_id) = parent_scope_id
            && let Some(parent) = self.scopes.get_mut(parent_scope_id)
        {
            parent.add_child(scope_id);
        }

        scope_id
    }

    /// Inserts a symbol into the SlotMap and stamps its `insertion_order` field.
    ///
    /// This is the low-level primitive used by both `add_symbol` (which also
    /// registers the symbol in `source_symbols`) and by the handful of call
    /// sites that insert symbols without source tracking.  Every symbol must
    /// go through this method so that `insertion_order` is set for all symbols,
    /// enabling stable ordering in the type-checker.
    fn insert_symbol(&mut self, symbol: Symbol) -> SymbolId {
        let symbol_id = self.symbols.insert(symbol);
        self.symbols[symbol_id].insertion_order = self.symbol_insertion_counter;
        self.symbol_insertion_counter += 1;
        let symbol = &self.symbols[symbol_id];
        // The last child a condition lowers to is the condition: the binding of `let x = v`
        // comes after its keyword.
        if let Some(construct) = self.lowering_condition_of
            && symbol.parent == Some(construct)
        {
            self.conditions.insert(construct, symbol_id);
        }
        // The raw text of a `${...}` embed is not a declaration; its parsed children are the references.
        let is_embed = symbol.is_variable()
            && symbol
                .parent
                .and_then(|id| self.symbols.get(id))
                .is_some_and(|p| matches!(p.kind, SymbolKind::InterpolatedString));
        if let Some(name) = symbol
            .value
            .as_ref()
            .filter(|_| Self::is_resolvable_target(symbol) && !is_embed)
        {
            self.name_index.entry(name.clone()).or_default().push(symbol_id);
            self.scope_name_index
                .entry(symbol.scope)
                .or_default()
                .entry(name.clone())
                .or_default()
                .push(symbol_id);
        }
        symbol_id
    }

    fn add_symbol(&mut self, symbol: Symbol) -> SymbolId {
        let source_id = symbol.source.source_id;
        let symbol_id = self.insert_symbol(symbol);

        if let Some(source_id) = source_id {
            self.source_symbols.entry(source_id).or_default().push(symbol_id);
        }

        symbol_id
    }

    /// Returns the insertion-order sequence number for a symbol.
    ///
    /// Parent symbols are always assigned a lower sequence number than their
    /// children because `add_expr` inserts parents before recursing into child
    /// nodes.  This ordering is stable across multiple `add_nodes` calls because
    /// the counter is monotonically increasing and never reset.
    #[inline(always)]
    pub fn symbol_insertion_order(&self, symbol_id: SymbolId) -> u32 {
        self.symbols.get(symbol_id).map_or(0, |s| s.insertion_order)
    }

    fn add_source(&mut self, source: Source) -> SourceId {
        self.sources.insert(source)
    }
}

/// Whether `code` holds only blank lines and comments.
fn is_expression_free(code: &str) -> bool {
    code.lines().all(|line| {
        let line = line.trim_start_matches([' ', '\t', '\r']);
        line.is_empty() || line.starts_with('#')
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HirError;
    use itertools::Itertools;
    use rstest::rstest;

    #[test]
    fn test_remove_source_releases_everything() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;
        let (baseline_sources, baseline_scopes) = (hir.sources.len(), hir.scopes.len());
        let url = Url::parse("file:///a.mq").unwrap();
        let (nodes, _) = mq_syntax::parse_recovery("def f(x): x; | f(1)");
        hir.add_nodes(url.clone(), &nodes);
        assert!(hir.source_by_url(&url).is_some());

        hir.remove_source(&url);

        assert!(hir.source_by_url(&url).is_none());
        assert_eq!(hir.sources.len(), baseline_sources);
        assert_eq!(hir.scopes.len(), baseline_scopes);
        assert!(hir.symbols.is_empty());
        assert!(hir.opened_sources.is_empty());
    }

    #[test]
    fn test_remove_source_keeps_source_imported_by_open_document() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;
        let main = Url::parse("file:///main.mq").unwrap();
        let (nodes, _) = mq_syntax::parse_recovery(r#"import "lib";"#);
        hir.add_nodes(main.clone(), &nodes);
        let (module_id, directive) = hir
            .symbols()
            .find_map(|(_, s)| match s.kind {
                SymbolKind::Import(id) => Some((id, s.clone())),
                _ => None,
            })
            .unwrap();
        let lib = hir.url_by_source(&module_id).unwrap().clone();

        let (nodes, _) = mq_syntax::parse_recovery("def f(): 1;");
        hir.add_nodes(lib.clone(), &nodes);
        assert_eq!(hir.source_by_url(&lib), Some(module_id));
        hir.remove_source(&lib);

        assert_eq!(hir.source_by_url(&lib), Some(module_id));
        assert!(matches!(directive.kind, SymbolKind::Import(id) if hir.url_by_source(&id).is_some()));
        hir.remove_source(&main);
    }

    #[test]
    fn test_remove_source_reloads_saved_module_over_discarded_edits() {
        let dir = std::env::temp_dir().join(format!(
            "mq_hir_reload_{}_{}",
            std::env::var("MARQ_SESSION_ID").unwrap_or_default(),
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("lib.mq"), "def saved(): 1;").unwrap();

        let mut loader = mq_lang::ModuleLoader::default();
        loader.set_search_paths(vec![dir.clone()]);
        let mut hir = Hir::new(loader);
        hir.builtin.disabled = true;

        let main = Url::parse("file:///main.mq").unwrap();
        let (nodes, _) = mq_syntax::parse_recovery(r#"import "lib";"#);
        hir.add_nodes(main.clone(), &nodes);
        let module_id = hir
            .symbols()
            .find_map(|(_, s)| match s.kind {
                SymbolKind::Import(id) => Some(id),
                _ => None,
            })
            .unwrap();
        let lib = hir.url_by_source(&module_id).unwrap().clone();

        let (nodes, _) = mq_syntax::parse_recovery("def temporary(): 1;");
        hir.add_nodes(lib.clone(), &nodes);
        hir.remove_source(&lib);

        let names = hir
            .symbols_for_source(module_id)
            .filter(|(_, s)| matches!(s.kind, SymbolKind::Function(_)))
            .filter_map(|(_, s)| s.value.as_ref().map(|v| v.to_string()))
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["saved".to_string()]);
        assert!(hir.is_module_source(module_id));
        std::fs::remove_dir_all(&dir).ok();
    }

    fn nested_module_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mq_hir_{tag}_{}_{}",
            std::env::var("MARQ_SESSION_ID").unwrap_or_default(),
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Forward-slash form of a path, valid inside an mq string literal and comparable with URL paths.
    fn slash_path(path: &std::path::Path) -> String {
        path.to_string_lossy().replace('\\', "/")
    }

    fn module_ranges(hir: &Hir, id: SourceId, name: &str) -> Vec<mq_lang::Range> {
        hir.symbols_for_source(id)
            .filter(|(_, s)| matches!(s.kind, SymbolKind::Function(_)) && s.value.as_deref() == Some(name))
            .filter_map(|(_, s)| s.source.text_range)
            .collect()
    }

    #[test]
    fn test_cycle_broken_by_editing_other_source_is_not_circular() {
        let mut hir = hir_with_modules("cycle-broken", &[("a", "import \"b\""), ("b", "")]);
        let a = hir.module_url("a").unwrap();
        let b = hir.module_url("b").unwrap();

        let (nodes, _) = mq_syntax::parse_recovery("import \"b\"");
        hir.add_nodes(a.clone(), &nodes);
        let (nodes, _) = mq_syntax::parse_recovery("import \"a\"");
        hir.add_nodes(b, &nodes);
        assert!(matches!(&hir.errors()[..], [HirError::CircularModule { module_name, .. }] if module_name == "a"));

        let (nodes, _) = mq_syntax::parse_recovery("def fa(): 1;");
        hir.add_nodes(a, &nodes);
        assert!(hir.errors().is_empty(), "{:?}", hir.errors());
    }

    #[test]
    fn test_remove_source_keeps_open_nested_dependency_buffer() {
        let dir = nested_module_dir("nested");
        std::fs::write(dir.join("a.mq"), r#"include "b";"#).unwrap();
        std::fs::write(dir.join("b.mq"), "def helper(): 1;").unwrap();

        let mut loader = mq_lang::ModuleLoader::default();
        loader.set_search_paths(vec![dir.clone()]);
        let mut hir = Hir::new(loader);
        hir.builtin.disabled = true;

        let main = Url::parse("file:///main.mq").unwrap();
        let (nodes, _) = mq_syntax::parse_recovery(r#"include "a" | helper()"#);
        hir.add_nodes(main, &nodes);
        let id_of = |hir: &Hir, name: &str| {
            hir.symbols()
                .find_map(|(_, s)| match s.kind {
                    SymbolKind::Include(id) if s.value.as_deref() == Some(name) => Some(id),
                    _ => None,
                })
                .unwrap()
        };
        let a = hir.url_by_source(&id_of(&hir, "a")).unwrap().clone();
        let b = hir.url_by_source(&id_of(&hir, "b")).unwrap().clone();

        let (nodes, _) = mq_syntax::parse_recovery(r#"include "b";"#);
        hir.add_nodes(a.clone(), &nodes);
        let (nodes, _) = mq_syntax::parse_recovery("def otherx(): 2;\ndef helper(): 1;");
        let (b_id, _) = hir.add_nodes(b, &nodes);
        let before = module_ranges(&hir, b_id, "helper");

        hir.remove_source(&a);

        assert_eq!(module_ranges(&hir, b_id, "helper"), before);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_remove_source_never_attaches_other_file_to_old_url() {
        let global = nested_module_dir("global");
        let vendor = nested_module_dir("vendor");
        std::fs::write(global.join("lib.mq"), "def f(): 1;").unwrap();

        let mut loader = mq_lang::ModuleLoader::default();
        loader.set_search_paths(vec![vendor.clone(), global.clone()]);
        let mut hir = Hir::new(loader);
        hir.builtin.disabled = true;

        let main = Url::parse("file:///main.mq").unwrap();
        let (nodes, _) = mq_syntax::parse_recovery(r#"include "lib" | f()"#);
        hir.add_nodes(main, &nodes);
        let old_id = hir
            .symbols()
            .find_map(|(_, s)| match s.kind {
                SymbolKind::Include(id) => Some(id),
                _ => None,
            })
            .unwrap();
        let old_url = hir.url_by_source(&old_id).unwrap().clone();
        let (nodes, _) = mq_syntax::parse_recovery("def f(): 1;");
        hir.add_nodes(old_url.clone(), &nodes);

        std::fs::write(vendor.join("lib.mq"), "\n\ndef f(): 2;").unwrap();
        hir.remove_source(&old_url);

        let new_id = hir
            .symbols()
            .find_map(|(_, s)| match s.kind {
                SymbolKind::Include(id) => Some(id),
                _ => None,
            })
            .unwrap();
        assert_ne!(new_id, old_id);
        assert_ne!(hir.url_by_source(&new_id), Some(&old_url));
        assert!(hir.source_by_url(&old_url).is_none());
        let (call_id, _) = hir
            .symbols()
            .find(|(_, s)| s.kind == SymbolKind::Call && s.value.as_deref() == Some("f"))
            .unwrap();
        let def = hir.resolve_reference_symbol(call_id).unwrap();
        assert_eq!(hir.symbol(def).unwrap().source.source_id, Some(new_id));
        std::fs::remove_dir_all(&global).ok();
        std::fs::remove_dir_all(&vendor).ok();
    }

    fn shadowed_lib_hir(global: &std::path::Path, vendor: &std::path::Path) -> Hir {
        let mut loader = mq_lang::ModuleLoader::default();
        loader.set_search_paths(vec![vendor.to_path_buf(), global.to_path_buf()]);
        let mut hir = Hir::new(loader);
        hir.builtin.disabled = true;
        hir
    }

    fn open_global_lib(hir: &mut Hir, code: &str) -> Url {
        let id = hir
            .symbols()
            .find_map(|(_, s)| match s.kind {
                SymbolKind::Import(id) | SymbolKind::Include(id) => Some(id),
                _ => None,
            })
            .unwrap();
        let url = hir.url_by_source(&id).unwrap().clone();
        let (nodes, _) = mq_syntax::parse_recovery(code);
        hir.add_nodes(url.clone(), &nodes);
        url
    }

    #[test]
    fn test_remove_source_rebinds_references_when_only_some_imports_move() {
        let global = nested_module_dir("mixed_global");
        let vendor = nested_module_dir("mixed_vendor");
        std::fs::write(global.join("lib.mq"), "def f(): 1;").unwrap();
        let mut hir = shadowed_lib_hir(&global, &vendor);

        let main = Url::parse("file:///main.mq").unwrap();
        let code = format!(
            "import \"lib\" as active | import \"{}/lib\" as shared | active::f()",
            slash_path(&global)
        );
        let (nodes, _) = mq_syntax::parse_recovery(&code);
        hir.add_nodes(main, &nodes);
        let lib = open_global_lib(&mut hir, "def f(): 1;");

        std::fs::write(vendor.join("lib.mq"), "def f(): 2;").unwrap();
        hir.remove_source(&lib);

        let (url, _) = qualified_target(&hir, "f").expect("member resolves");
        assert_eq!(url.as_deref(), Some("lib.mq"));
        let (call_id, _) = hir
            .symbols()
            .find(|(_, s)| matches!(s.kind, SymbolKind::Call | SymbolKind::Ref) && s.value.as_deref() == Some("f"))
            .unwrap();
        let def = hir.resolve_reference_symbol(call_id).unwrap();
        let def_url = hir
            .symbol(def)
            .and_then(|s| s.source.source_id)
            .and_then(|id| hir.url_by_source(&id))
            .unwrap();
        assert!(def_url.path().contains(&slash_path(&vendor)), "{def_url}");
        std::fs::remove_dir_all(&global).ok();
        std::fs::remove_dir_all(&vendor).ok();
    }

    #[test]
    fn test_remove_source_keeps_dependency_loaded_by_replacement() {
        let global = nested_module_dir("dep_global");
        let vendor = nested_module_dir("dep_vendor");
        std::fs::write(global.join("lib.mq"), "def helper(): 1;").unwrap();
        let mut hir = shadowed_lib_hir(&global, &vendor);

        let main = Url::parse("file:///main.mq").unwrap();
        let (nodes, _) = mq_syntax::parse_recovery(r#"import "lib";"#);
        hir.add_nodes(main, &nodes);
        let lib = open_global_lib(&mut hir, "def helper(): 1;");

        std::fs::write(
            vendor.join("lib.mq"),
            format!("include \"{}/lib\"", slash_path(&global)),
        )
        .unwrap();
        hir.remove_source(&lib);

        let source_id = hir.source_by_url(&lib).expect("dependency stays loaded");
        for (_, s) in hir.symbols() {
            if let SymbolKind::Import(id) | SymbolKind::Include(id) = s.kind {
                assert!(hir.url_by_source(&id).is_some());
            }
        }
        assert!(hir.is_module_source(source_id));
        std::fs::remove_dir_all(&global).ok();
        std::fs::remove_dir_all(&vendor).ok();
    }

    #[test]
    fn test_open_modules_keep_reporting_dependency_cycle() {
        let mut hir = hir_with_modules(
            "open-cycle",
            &[("a", "import \"b\"\ndef fa(): 1;"), ("b", "import \"a\"\ndef fb(): 2;")],
        );
        let url_a = hir.module_url("a").unwrap();
        let url_b = hir.module_url("b").unwrap();
        let open = |hir: &mut Hir, url: &Url, code: &str| {
            let (nodes, _) = mq_syntax::parse_recovery(code);
            hir.add_nodes(url.clone(), &nodes);
        };

        open(&mut hir, &url_a, "import \"b\"\ndef fa(): 1;");
        assert!(!hir.errors().is_empty());
        open(&mut hir, &url_b, "import \"a\"\ndef fb(): 2;");
        assert!(!hir.errors().is_empty());
        open(&mut hir, &url_a, "import \"b\"\ndef fa(): 1;");
        assert!(!hir.errors().is_empty());
    }

    #[rstest]
    #[case::undefined(r#"s"${missing}""#, 1)]
    #[case::later_use_not_shadowed(r#"let x = 1 | s"${x}" | missing"#, 1)]
    #[case::defined("let x = 1\n| s\"${x}\"", 0)]
    #[case::backslash_paren_undefined(r#""a\(missing)""#, 1)]
    #[case::backslash_paren_later_use_not_shadowed(r#"let x = 1 | "\(x)" | missing"#, 1)]
    #[case::backslash_paren_defined("let x = 1\n| \"\\(x)\"", 0)]
    #[case::backslash_paren_nested_defined("let x = 1\n| \"\\(\"a\\(x)\")\"", 0)]
    #[case::backslash_paren_after_newline("let x = 1\n| \"a\\(\n  x\n)\"", 0)]
    fn test_interpolation_embed_is_not_a_declaration(#[case] code: &str, #[case] expected: usize) {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;
        hir.add_code(None, code);
        assert_eq!(hir.errors().len(), expected, "{:?}", hir.errors());
    }

    #[rstest]
    #[case::none("first(xs)", 0)]
    #[case::extra_argument("first(xs, 1)", 0)]
    #[case::string_key(r#"first(xs)["k"]"#, 1)]
    #[case::symbol_key("first(xs)[:k]", 1)]
    #[case::index("first(xs)[0]", 1)]
    #[case::chained(r#"f(xs)["a"]["b"]"#, 2)]
    fn test_bracket_key_count_tells_keys_from_arguments(#[case] code: &str, #[case] expected: usize) {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;
        hir.add_code(None, code);
        let (call, _) = hir
            .symbols()
            .find(|(_, symbol)| symbol.kind == SymbolKind::Call)
            .unwrap();
        assert_eq!(hir.bracket_key_count(call), expected);
    }

    #[rstest]
    #[case::index("a[0]", 1)]
    #[case::slice("a[0:1]", 1)]
    #[case::chained("a[0][1]", 2)]
    #[case::chained_slice("a[0:1][1]", 2)]
    fn test_bracket_group_count_tells_chains_from_slices(#[case] code: &str, #[case] expected: usize) {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;
        hir.add_code(None, code);
        let (call, _) = hir
            .symbols()
            .find(|(_, symbol)| symbol.kind == SymbolKind::Call)
            .unwrap();
        assert_eq!(hir.bracket_group_count(call), expected);
    }

    #[rstest]
    #[case::index_on_a_dict_literal_in_a_dict_value(r#"{"a": {"a": 1}["a"]}"#)]
    #[case::unclosed_dict(r#"{"a": 1, "b": "#)]
    #[case::stray_token_in_a_dict(r#"{"a": 1 ] "b": 2}"#)]
    fn test_syntax_errors_inside_a_dict_do_not_panic(#[case] code: &str) {
        let mut hir = Hir::default();
        hir.add_code(None, code);
    }

    #[test]
    fn test_feature_gated_builtins_are_defined_only_when_enabled() {
        let mut hir = Hir::default();
        hir.add_builtin();
        let defined: std::collections::BTreeSet<&str> = hir
            .symbols()
            .filter(|(_, symbol)| matches!(symbol.kind, SymbolKind::Function(_)))
            .filter_map(|(_, symbol)| symbol.value.as_deref())
            .collect();

        for doc in mq_help::BUILTIN_DOC.iter().filter(|doc| doc.capability.is_some()) {
            assert_eq!(
                defined.contains(doc.name),
                mq_lang::is_builtin_function(doc.name),
                "{} is defined iff its feature is on",
                doc.name
            );
        }
    }

    #[test]
    fn test_selector_aliases_and_attributes_are_defined() {
        let mut hir = Hir::default();
        hir.add_builtin();
        let defined: std::collections::BTreeSet<&str> = hir
            .symbols()
            .filter(|(_, symbol)| matches!(symbol.kind, SymbolKind::Selector(_)))
            .filter_map(|(_, symbol)| symbol.value.as_deref())
            .collect();

        for name in mq_syntax::SELECTOR_NAMES {
            assert!(defined.contains(name), "{name} is not defined as a selector");
        }
    }

    #[test]
    fn test_declare_global_resolves_host_defined_names() {
        let mut hir = Hir::default();
        hir.declare_global("GLOBAL_NAME");
        hir.add_code(None, "GLOBAL_NAME | to_string()");
        assert!(hir.errors().is_empty());

        let mut hir = Hir::default();
        hir.add_code(None, "GLOBAL_NAME");
        assert_eq!(hir.errors().len(), 1);
        hir.declare_global("GLOBAL_NAME");
        assert!(hir.errors().is_empty());
    }

    #[test]
    fn test_declare_global_is_ignored_when_builtins_are_disabled() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;
        hir.declare_global("GLOBAL_NAME");
        hir.add_code(None, "GLOBAL_NAME");
        assert_eq!(hir.errors().len(), 1);
    }

    #[rstest]
    #[case::def("# test
def foo(): 1", vec![" test".to_owned(), " test".to_owned(), "".to_owned()], vec![SymbolKind::Keyword, SymbolKind::Function(Vec::new()), SymbolKind::Number])]
    fn test_symbols(#[case] code: &str, #[case] expected_doc: Vec<String>, #[case] expected_kind: Vec<SymbolKind>) {
        let mut hir = Hir::default();

        hir.builtin.disabled = true;
        hir.add_code(None, code);

        let symbols = hir.symbols().map(|(_, symbol)| symbol.clone()).collect::<Vec<_>>();

        assert_eq!(
            symbols.iter().map(|symbol| symbol.clone().kind).collect::<Vec<_>>(),
            expected_kind
        );

        assert_eq!(
            symbols
                .iter()
                .map(|symbol| symbol.doc.iter().map(|(_, doc)| doc.clone()).join("\n"))
                .collect::<Vec<_>>(),
            expected_doc
        );
    }

    #[rstest]
    #[case::let_("let x = 1;", "x", SymbolKind::Variable)]
    #[case::def("def foo(): 1", "foo", SymbolKind::Function(Vec::new()))]
    #[case::if_("if (true): 1 else: 2;", "if", SymbolKind::If)]
    #[case::while_("while (true): 1;", "while", SymbolKind::While)]
    #[case::until_("until (true): 1;", "until", SymbolKind::Until)]
    #[case::unless_("unless (true): 1;", "unless", SymbolKind::Unless)]
    #[case::foreach("foreach(x, y): 1;", "foreach", SymbolKind::Foreach)]
    #[case::call("foo()", "foo", SymbolKind::Call)]
    #[case::elif_("if (true): 1 elif (false): 2 else: 3;", "elif", SymbolKind::Elif)]
    #[case::else_("if (true): 1 else: 2;", "else", SymbolKind::Else)]
    #[case::literal("42", "42", SymbolKind::Number)]
    #[case::selector(".h", ".h", SymbolKind::Selector(mq_syntax::Selector::Heading(None)))]
    #[case::selector(".code.lang", ".code", SymbolKind::Selector(mq_syntax::Selector::Code))]
    #[case::standalone_attr_selector(
        ".lang",
        ".lang",
        SymbolKind::Selector(mq_syntax::Selector::Attr(mq_syntax::AttrKind::Lang))
    )]
    // Bracket selectors: .[n] → List, .[n][m] → Table
    #[case::selector_list_any(".[]", ".", SymbolKind::Selector(mq_syntax::Selector::List(None, None)))]
    #[case::selector_list_index(".[1]", ".", SymbolKind::Selector(mq_syntax::Selector::List(Some(1), None)))]
    #[case::selector_table_any(".[][]", ".", SymbolKind::Selector(mq_syntax::Selector::Table(None, None)))]
    #[case::selector_table_row_any(".[1][]", ".", SymbolKind::Selector(mq_syntax::Selector::Table(Some(1), None)))]
    #[case::selector_table_row_col(".[1][2]", ".", SymbolKind::Selector(mq_syntax::Selector::Table(Some(1), Some(2))))]
    #[case::selector_table_any_col(".[][2]", ".", SymbolKind::Selector(mq_syntax::Selector::Table(None, Some(2))))]
    #[case::interpolated_string("s\"hello ${world}\"", "world", SymbolKind::Variable)]
    #[case::backslash_paren_string("\"hello \\(world)\"", "world", SymbolKind::Variable)]
    #[case::include("include \"foo\"", "foo", SymbolKind::Include(SourceId::default()))]
    #[case::fn_expr("fn(): 42", "fn", SymbolKind::Keyword)]
    #[case::fn_with_params("fn(x, y): add(x, y);", "x", SymbolKind::Parameter)]
    #[case::fn_with_body("fn(): let x = 1 | x;", "x", SymbolKind::Variable)]
    #[case::fn_anonymous("let f = fn(): 42;", "fn", SymbolKind::Keyword)]
    #[case::eq("1 == 2", "==", SymbolKind::BinaryOp)]
    #[case::neq("1 != 2", "!=", SymbolKind::BinaryOp)]
    #[case::plus("1 + 2", "+", SymbolKind::BinaryOp)]
    #[case::minus("1 - 2", "-", SymbolKind::BinaryOp)]
    #[case::mul("1 * 2", "*", SymbolKind::BinaryOp)]
    #[case::div("1 / 2", "/", SymbolKind::BinaryOp)]
    #[case::mod_("1 % 2", "%", SymbolKind::BinaryOp)]
    #[case::lt("1 < 2", "<", SymbolKind::BinaryOp)]
    #[case::lte("1 <= 2", "<=", SymbolKind::BinaryOp)]
    #[case::gt("1 > 2", ">", SymbolKind::BinaryOp)]
    #[case::gte("1 >= 2", ">=", SymbolKind::BinaryOp)]
    #[case::and("true && true", "&&", SymbolKind::BinaryOp)]
    #[case::or("true || false", "||", SymbolKind::BinaryOp)]
    #[case::range_op("1..2", "..", SymbolKind::BinaryOp)]
    #[case::array_with_numbers("[1, 2, 3]", "1", SymbolKind::Number)]
    #[case::array_with_strings("[\"a\", \"b\"]", "a", SymbolKind::String)]
    #[case::array_nested("[[1], [2]]", "1", SymbolKind::Number)]
    #[case::dict_simple("{\"a\": 1, \"b\": 2}", "a", SymbolKind::String)]
    #[case::dict_nested("{\"a\": {\"b\": 2}}", "b", SymbolKind::String)]
    #[case::not_unary("!true", "!", SymbolKind::UnaryOp)]
    #[case::not_variable("!x", "!", SymbolKind::UnaryOp)]
    #[case::not_variable("nodes", "nodes", SymbolKind::Keyword)]
    #[case::not_variable("self", "self", SymbolKind::Keyword)]
    #[case::break_("while (true): break;", "break", SymbolKind::Keyword)]
    #[case::continue_("while (true): continue;", "continue", SymbolKind::Keyword)]
    #[case::break_in_until("until (true): break;", "break", SymbolKind::Keyword)]
    #[case::continue_in_until("until (true): continue;", "continue", SymbolKind::Keyword)]
    #[case::block("do \"hello\" end", "hello", SymbolKind::String)]
    #[case::try_("try: 1 catch: 2", "try", SymbolKind::Try)]
    #[case::catch_("try: 1 catch: 2", "catch", SymbolKind::Catch)]
    #[case::catch_with_binder("try: 1 catch(e): e", "catch", SymbolKind::Catch)]
    #[case::catch_error_binder_param("try: 1 catch(e): e", "e", SymbolKind::Parameter)]
    #[case::symbol_ident(":foo", "foo", SymbolKind::Symbol)]
    #[case::symbol_string(":\"hello\"", "hello", SymbolKind::Symbol)]
    #[case::pattern_match("match (v): | [1,2,3]: 1 end", "match", SymbolKind::Match)]
    #[case::pattern_match_arm("match (v): | 1: \"one\" end", "1", SymbolKind::Pattern { is_dict: false, is_or: false })]
    #[case::import("import \"foo\"", "foo", SymbolKind::Import(SourceId::default()))]
    #[case::import_as("import \"foo\" as bar", "foo", SymbolKind::Import(SourceId::default()))]
    #[case::import_as_alias_ident("import \"foo\" as bar", "bar", SymbolKind::Ident)]
    #[case::module("module a: def b(): 1; end", "a", SymbolKind::Module(SourceId::default()))]
    #[case::module_name_ident("module math: def add(): 1; end", "math", SymbolKind::Ident)]
    fn test_add_code(#[case] code: &str, #[case] expected_name: &str, #[case] expected_kind: SymbolKind) {
        let mut hir = Hir::default();
        hir.builtin.loaded = true;
        hir.add_code(None, code);

        let symbol = hir
            .symbols
            .iter()
            .find(|(_, symbol)| {
                symbol.value == Some(expected_name.into())
                    && match (&symbol.kind, &expected_kind) {
                        (SymbolKind::Function(_), SymbolKind::Function(_)) => true,
                        (SymbolKind::Include(_), SymbolKind::Include(_)) => true,
                        (SymbolKind::Module(_), SymbolKind::Module(_)) => true,
                        (SymbolKind::Import(_), SymbolKind::Import(_)) => true,
                        (kind, expected) => kind == expected,
                    }
            })
            .unwrap()
            .1;

        match (&symbol.kind, &expected_kind) {
            (SymbolKind::Function(_), SymbolKind::Function(_)) => {}
            (SymbolKind::Include(_), SymbolKind::Include(_)) => {}
            (SymbolKind::Module(_), SymbolKind::Module(_)) => {}
            (SymbolKind::Import(_), SymbolKind::Import(_)) => {}
            _ => assert_eq!(symbol.kind, expected_kind),
        }
    }

    #[rstest]
    #[case::let_("let x = 1;", mq_syntax::Position::new(1, 5), "x", SymbolKind::Variable)]
    #[case::def(
        "def foo(): 1",
        mq_syntax::Position::new(1, 6),
        "foo",
        SymbolKind::Function(Vec::new())
    )]
    #[case::if_("if (true): 1 else: 2;", mq_syntax::Position::new(1, 1), "if", SymbolKind::If)]
    #[case::while_("while (true): 1;", mq_syntax::Position::new(1, 1), "while", SymbolKind::While)]
    #[case::until_("until (true): 1;", mq_syntax::Position::new(1, 1), "until", SymbolKind::Until)]
    #[case::unless_("unless (true): 1;", mq_syntax::Position::new(1, 1), "unless", SymbolKind::Unless)]
    #[case::foreach_("foreach(x, y): 1", mq_syntax::Position::new(1, 1), "foreach", SymbolKind::Foreach)]
    #[case::call(
        "def foo():1; | foo()",
        mq_syntax::Position::new(1, 16),
        "foo",
        SymbolKind::Function(Vec::new())
    )]
    fn test_find_symbol_in_position(
        #[case] code: &str,
        #[case] pos: mq_syntax::Position,
        #[case] expected_name: &str,
        #[case] expected_kind: SymbolKind,
    ) {
        let mut hir = Hir::default();
        let (source_id, _, _) = hir.add_code(None, code);

        let (_, symbol) = hir.find_symbol_in_position(source_id, pos).unwrap();
        assert_eq!(symbol.value, Some(expected_name.into()));
        assert_eq!(symbol.kind, expected_kind);
    }

    #[test]
    fn test_builtin() {
        let mut hir = Hir::default();
        hir.add_builtin();
        assert!(hir.builtin.loaded);
    }

    /// The names of `code` that the self hosted HIR cannot resolve. Modules that `code` includes are not
    /// counted: they call functions of the builtin module, which is not loaded in a self hosted HIR.
    fn self_hosted_unresolved(code: &str) -> Vec<String> {
        let mut hir = Hir::default();
        hir.builtin.self_hosted = true;
        let (source_id, _, _) = hir.add_code(None, code);
        hir.errors()
            .iter()
            .filter_map(|error| match error {
                HirError::UnresolvedSymbol { symbol, .. } if symbol.source.source_id == Some(source_id) => {
                    symbol.value.as_deref().map(str::to_owned)
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn test_self_hosted_declares_native_builtins_without_the_module() {
        // `len` is native; `is_empty` is defined by the builtin module, which is not loaded.
        assert_eq!(
            self_hosted_unresolved("len(\"a\") | is_empty()"),
            vec!["is_empty".to_owned()]
        );
    }

    /// Every name `builtin.mq` calls is a function it defines or a documented native builtin. A native
    /// builtin that the enabled features leave out (like `open_http` without `http`) is documented but
    /// not declared, so it is the one kind of name that may be reported.
    #[test]
    fn test_self_hosted_builtin_module_only_misses_native_builtins_of_disabled_features() {
        let documented = |name: &str| mq_help::BUILTIN_DOC.iter().any(|doc| doc.names().any(|n| n == name));
        let missing = self_hosted_unresolved(mq_lang::BUILTIN_MODULE_FILE)
            .into_iter()
            .filter(|name| !documented(name))
            .collect::<Vec<_>>();
        assert_eq!(missing, Vec::<String>::new());
    }

    #[test]
    fn test_self_hosted_builtin_module_still_reports_an_unknown_name() {
        let code = format!("{}\nnosuch_function(1) | also_missing()", mq_lang::BUILTIN_MODULE_FILE);
        let unresolved = self_hosted_unresolved(&code);
        for name in ["nosuch_function", "also_missing"] {
            assert!(unresolved.iter().any(|n| n == name), "{name} in {unresolved:?}");
        }
        // The functions the module defines resolve.
        for name in ["map", "filter", "is_empty", "first"] {
            assert!(!unresolved.iter().any(|n| n == name), "{name} in {unresolved:?}");
        }
    }

    #[test]
    fn test_include_function_resolves() {
        let mut hir = Hir::default();
        hir.builtin.loaded = false; // Ensure builtins are loaded by add_code
        let code = r#"include "csv"
| def test_csv():
  csv_parse("a,b,c\na,b,c", true)
end"#;
        let (_, _, _) = hir.add_code(None, code);

        // Find the symbol for "csv_parse"
        let symbol = hir
            .symbols()
            .find(|(_, symbol)| symbol.value.as_deref() == Some("csv_parse"))
            .map(|(_, symbol)| symbol)
            .expect("csv_parse symbol should be present");

        // It should be a function
        match &symbol.kind {
            SymbolKind::Function(params) => {
                assert!(!params.is_empty(), "csv_parse should have parameters");
            }
            _ => panic!("csv_parse should be a function"),
        }

        assert!(hir.errors().is_empty());
    }

    fn hir_with_modules(dir: &str, modules: &[(&str, &str)]) -> Hir {
        let dir = std::env::temp_dir().join(format!("mq-hir-{dir}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, code) in modules {
            std::fs::write(dir.join(format!("{name}.mq")), code).unwrap();
        }
        let mut loader = mq_lang::ModuleLoader::default();
        loader.set_search_paths(vec![dir]);
        let mut hir = Hir::new(loader);
        hir.builtin.disabled = true;
        hir
    }

    #[rstest]
    #[case::include("include")]
    #[case::import("import")]
    fn test_circular_module_is_an_error(#[case] directive: &str) {
        let a = format!("{directive} \"b\"\ndef fa(): 1;");
        let b = format!("{directive} \"a\"\ndef fb(): 2;");
        let mut hir = hir_with_modules(&format!("circular-{directive}"), &[("a", &a), ("b", &b)]);
        hir.add_code(None, &format!("{directive} \"a\""));

        let errors = hir.errors();
        assert_eq!(errors.len(), 1);
        assert!(matches!(&errors[0], HirError::CircularModule { module_name, .. } if module_name == "a"));
    }

    #[rstest]
    #[case::include("include", "")]
    #[case::import("import", "")]
    #[case::import_as("import", " as m")]
    fn test_missing_module_is_an_error(#[case] directive: &str, #[case] suffix: &str) {
        let mut hir = hir_with_modules("missing", &[("present", "def f(): 1;")]);
        hir.add_code(None, &format!("{directive} \"present\"{suffix}"));
        assert!(hir.errors().is_empty(), "{:?}", hir.errors());

        hir.add_code(None, &format!("{directive} \"nope\"{suffix}"));
        assert!(matches!(&hir.errors()[..], [HirError::ModuleNotFound { module_name, .. }] if module_name == "nope"));

        // The diagnostic covers the path string, not only the keyword.
        let end = hir.error_ranges()[0].1.end.column;
        assert_eq!(end as usize, directive.len() + " \"nope\"".len() + 1);
    }

    #[test]
    fn test_self_including_module_is_an_error() {
        let mut hir = hir_with_modules("self-include", &[("loop", "include \"loop\"\ndef fl(): 1;")]);
        hir.add_code(None, "include \"loop\"");

        assert!(matches!(hir.errors()[..], [HirError::CircularModule { .. }]));
    }

    #[test]
    fn test_module_reached_twice_is_not_circular() {
        let mut hir = hir_with_modules(
            "diamond",
            &[
                ("left", "include \"leaf\"\ndef fleft(): fleaf();"),
                ("right", "include \"leaf\"\ndef fright(): fleaf();"),
                ("leaf", "def fleaf(): 1;"),
            ],
        );
        hir.add_code(None, "include \"left\" | include \"right\" | fleft() + fright()");

        assert!(hir.errors().is_empty());
    }

    /// The declaration that the member of `module::member` resolves to, as (source url, name).
    fn qualified_target(hir: &Hir, member: &str) -> Option<(Option<String>, SymbolKind)> {
        let (ref_id, _) = hir.symbols().find(|(id, symbol)| {
            symbol.value.as_deref() == Some(member)
                && matches!(symbol.kind, SymbolKind::Call | SymbolKind::Ref)
                && hir.symbol(*id).and_then(|s| s.parent).is_some_and(|parent| {
                    hir.symbol(parent)
                        .is_some_and(|p| matches!(p.kind, SymbolKind::QualifiedAccess))
                })
        })?;
        let target = hir.symbol(hir.resolve_reference_symbol(ref_id)?)?;
        let url = target
            .source
            .source_id
            .and_then(|source_id| hir.url_by_source(&source_id))
            .map(|url| url.path().rsplit('/').next().unwrap_or_default().to_string());
        Some((url, target.kind.clone()))
    }

    #[rstest]
    #[case::function_shadowing_builtin("import \"lib\" | lib::add(1, 2)", "add")]
    #[case::alias("import \"lib\" as l | l::add(1, 2)", "add")]
    #[case::variable("import \"lib\" | lib::exported", "exported")]
    fn test_qualified_member_resolves_in_its_module(#[case] code: &str, #[case] member: &str) {
        let mut hir = hir_with_modules("qualified", &[("lib", "def add(a, b): a + b;\nlet exported = 5")]);
        hir.builtin.disabled = false;
        hir.add_builtin();
        hir.add_code(None, code);

        let (url, _) = qualified_target(&hir, member).expect("member resolves");
        assert_eq!(url.as_deref(), Some("lib.mq"));
    }

    #[test]
    fn test_qualified_member_of_inline_module_shadowing_builtin() {
        let mut hir = Hir::default();
        hir.add_builtin();
        hir.add_code(None, "module m: def len(): 1; end | m::len()");

        let (_, kind) = qualified_target(&hir, "len").expect("member resolves");
        assert!(matches!(kind, SymbolKind::Function(params) if params.is_empty()));
    }

    #[rstest]
    #[case::not_imported("lib::add(1, 2)")]
    #[case::missing_member("import \"lib\" | lib::len(\"a\")")]
    #[case::other_module("import \"lib\" | other::add(1, 2)")]
    fn test_qualified_member_does_not_fall_back_to_builtin(#[case] code: &str) {
        let mut hir = hir_with_modules("qualified-none", &[("lib", "def add(a, b): a + b;")]);
        hir.builtin.disabled = false;
        hir.add_builtin();
        hir.add_code(None, code);

        let member = code.rsplit("::").next().unwrap().split('(').next().unwrap();
        assert_eq!(qualified_target(&hir, member), None);
    }

    #[test]
    fn test_qualified_member_of_included_module() {
        let mut hir = hir_with_modules(
            "qualified-include",
            &[
                ("outer", "include \"leaf\"\ndef top(): 1;"),
                ("leaf", "module tree: def flatten(n): n; end"),
                ("unrelated", "module tree: def flatten(n): n; end"),
            ],
        );
        hir.add_code(None, "include \"outer\" | tree::flatten(1)");

        let (url, _) = qualified_target(&hir, "flatten").expect("member resolves");
        assert_eq!(url.as_deref(), Some("leaf.mq"));
    }

    #[test]
    fn test_qualified_member_of_stdlib_section_tree() {
        let mut hir = Hir::default();
        hir.add_builtin();
        hir.add_code(None, "include \"section\" | nodes | tree(.) | tree::flatten(.) | len()");

        assert!(qualified_target(&hir, "flatten").is_some());
    }

    #[test]
    fn test_qualified_member_ignores_unincluded_module() {
        let mut hir = hir_with_modules(
            "qualified-isolated",
            &[
                ("a", "def top(): 1;"),
                ("unrelated", "module tree: def flatten(n): n; end"),
            ],
        );
        hir.add_code(None, "include \"a\" | tree::flatten(1)");

        assert_eq!(qualified_target(&hir, "flatten"), None);
    }

    #[rstest]
    #[case::array("module m: let [x, y] = [1, 2] end | m::y", "y")]
    #[case::rest("module m: let [x, ..rest] = [1, 2] end | m::rest", "rest")]
    #[case::dict("module m: let {a, b: c} = {a: 1, b: 2} end | m::c", "c")]
    #[case::nested("module m: let [[x], y] = [[1], 2] end | m::x", "x")]
    fn test_qualified_destructured_export(#[case] code: &str, #[case] member: &str) {
        let mut hir = Hir::default();
        hir.add_code(None, code);

        let (_, kind) = qualified_target(&hir, member).expect("member resolves");
        assert!(matches!(kind, SymbolKind::PatternVariable { .. }));
    }

    #[test]
    fn test_qualified_member_ignores_local_pattern_variable() {
        let mut hir = Hir::default();
        hir.add_code(None, "module m: def f(v): let [x] = v | x; end | m::x");

        assert_eq!(qualified_target(&hir, "x"), None);
    }

    #[rstest]
    #[case::grouped("module m: def f(v): v; end | let x = 1 | m::f((x))")]
    #[case::space("module m: def f(v): v; end | let x = 1 | m::f( x)")]
    #[case::nested_group("module m: def f(v): v; end | let x = 1 | m::f(((x)))")]
    fn test_qualified_call_argument_is_not_a_path_segment(#[case] code: &str) {
        let mut hir = Hir::default();
        hir.add_code(None, code);

        let (_, kind) = qualified_target(&hir, "f").expect("member resolves");
        assert!(matches!(kind, SymbolKind::Function(_)));
        let (_, kind) = qualified_target(&hir, "x").expect("argument resolves");
        assert!(matches!(kind, SymbolKind::Variable));
    }

    #[test]
    fn test_unused_functions() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true; // Disable builtins for cleaner test

        let code = "def used_function(): 1; def unused_function(): 2; def another_unused(): 3; | used_function()";

        let (source_id, _, _) = hir.add_code(None, code);
        let unused = hir.unused_functions(source_id);

        // Should find 2 unused functions
        assert_eq!(unused.len(), 2);

        let unused_names: Vec<_> = unused
            .iter()
            .map(|(_, symbol)| symbol.value.as_ref().unwrap().as_str())
            .collect();

        assert!(unused_names.contains(&"unused_function"));
        assert!(unused_names.contains(&"another_unused"));
        assert!(!unused_names.contains(&"used_function"));
    }

    #[test]
    fn test_unused_functions_empty_when_all_used() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        let code = "def func1(): 1; def func2(): 2; | func1() | func2()";

        let (source_id, _, _) = hir.add_code(None, code);
        let unused = hir.unused_functions(source_id);

        assert_eq!(unused.len(), 0);
    }

    #[test]
    fn test_block_symbol() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        let code = r#"do "hello" end"#;
        let _ = mq_syntax::parse_recovery(code);
        let _ = hir.add_code(None, code);
        let block_symbol = hir
            .symbols
            .iter()
            .find(|(_, symbol)| matches!(symbol.kind, SymbolKind::Block))
            .map(|(_, symbol)| symbol);

        assert!(block_symbol.is_some(), "Block symbol should exist");

        let string_symbol = hir
            .symbols
            .iter()
            .find(|(_, symbol)| symbol.value == Some("hello".into()))
            .map(|(_, symbol)| symbol);

        assert!(string_symbol.is_some(), "String literal symbol should exist");

        if let Some(string_sym) = string_symbol {
            assert!(matches!(string_sym.kind, SymbolKind::String));
        }
    }

    #[test]
    fn test_fn_param_resolution() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        let code = "fn(x): x";
        hir.add_code(None, code);

        // Find the Ref symbol for the second 'x'
        let ref_symbol = hir
            .symbols()
            .find(|(_, s)| s.kind == SymbolKind::Ref && s.value.as_deref() == Some("x"));

        assert!(ref_symbol.is_some(), "Should have a Ref symbol for x");

        let (ref_id, _) = ref_symbol.unwrap();
        let resolved = hir.resolve_reference_symbol(ref_id);

        assert!(resolved.is_some(), "x Ref should resolve to Parameter");

        let resolved_symbol = &hir.symbols[resolved.unwrap()];
        assert_eq!(resolved_symbol.kind, SymbolKind::Parameter);
        assert_eq!(resolved_symbol.value.as_deref(), Some("x"));

        assert!(hir.errors().is_empty(), "Should have no unresolved symbols");
    }

    #[rstest]
    #[case::bare("fn: self")]
    #[case::call_arg("map([1], fn: self + 1)")]
    #[case::nested("map([[1]], fn: map(fn: self + 1))")]
    fn test_fn_without_params_takes_one_argument(#[case] code: &str) {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;
        hir.add_code(None, code);

        assert!(
            hir.symbols()
                .any(|(_, s)| matches!(&s.kind, SymbolKind::Function(params) if params.len() == 1))
        );

        let is_arg = |s: &Symbol| s.value.as_deref() == Some(mq_syntax::IMPLICIT_FN_ARG);
        let param = hir
            .symbols()
            .find(|(_, s)| s.kind == SymbolKind::Parameter && is_arg(s));
        let arg_ref = hir.symbols().find(|(_, s)| s.kind == SymbolKind::Ref && is_arg(s));
        let (param_id, _) = param.expect("hidden parameter");
        let (ref_id, _) = arg_ref.expect("leading reference");
        assert_eq!(hir.resolve_reference_symbol(ref_id), Some(param_id));
    }

    #[test]
    fn test_fn_with_empty_params_takes_no_argument() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;
        hir.add_code(None, "fn(): 1");

        assert!(
            hir.symbols()
                .any(|(_, s)| matches!(&s.kind, SymbolKind::Function(params) if params.is_empty()))
        );
    }

    #[test]
    fn test_catch_error_binder_resolution() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        let code = "try: 1 catch(e): e";
        hir.add_code(None, code);

        let binder_symbol = hir
            .symbols()
            .find(|(_, s)| s.kind == SymbolKind::Parameter && s.value.as_deref() == Some("e"));
        assert!(binder_symbol.is_some(), "catch(e) should declare e as a Parameter");

        let ref_symbol = hir
            .symbols()
            .find(|(_, s)| s.kind == SymbolKind::Ref && s.value.as_deref() == Some("e"));
        assert!(ref_symbol.is_some(), "Should have a Ref symbol for e in the catch body");

        let (ref_id, _) = ref_symbol.unwrap();
        let resolved = hir.resolve_reference_symbol(ref_id);

        assert_eq!(
            resolved,
            Some(binder_symbol.unwrap().0),
            "e in the catch body should resolve to the catch(e) binder"
        );
        assert!(hir.errors().is_empty(), "Should have no unresolved symbols");
    }

    #[test]
    fn test_catch_error_binder_shadows_outer_variable() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        let code = "let e = \"hello\" | try: 1 catch(e): e";
        hir.add_code(None, code);

        let outer_e = hir
            .symbols()
            .find(|(_, s)| s.kind == SymbolKind::Variable && s.value.as_deref() == Some("e"))
            .unwrap()
            .0;
        let binder_e = hir
            .symbols()
            .find(|(_, s)| s.kind == SymbolKind::Parameter && s.value.as_deref() == Some("e"))
            .unwrap()
            .0;

        let ref_symbol = hir
            .symbols()
            .find(|(_, s)| s.kind == SymbolKind::Ref && s.value.as_deref() == Some("e"));
        let (ref_id, _) = ref_symbol.unwrap();
        let resolved = hir.resolve_reference_symbol(ref_id);

        assert_eq!(
            resolved,
            Some(binder_e),
            "e inside the catch body should resolve to the catch(e) binder, not the outer `let e`"
        );
        assert_ne!(resolved, Some(outer_e));
    }

    #[test]
    fn test_match_expression_basic() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        let code = r#"match (1): | 1: "one" | _: "other" end"#;
        hir.add_code(None, code);

        // Check for Match symbol
        let match_symbol = hir
            .symbols()
            .find(|(_, symbol)| matches!(symbol.kind, SymbolKind::Match));
        assert!(match_symbol.is_some(), "Should have a Match symbol");

        // Check for MatchArm symbols
        let match_arms: Vec<_> = hir
            .symbols()
            .filter(|(_, symbol)| matches!(symbol.kind, SymbolKind::MatchArm { .. }))
            .collect();
        assert_eq!(match_arms.len(), 2, "Should have 2 MatchArm symbols");

        // Check for Pattern symbols
        let patterns: Vec<_> = hir
            .symbols()
            .filter(|(_, symbol)| matches!(symbol.kind, SymbolKind::Pattern { .. }))
            .collect();
        assert_eq!(patterns.len(), 2, "Should have 2 Pattern symbols");
    }

    #[test]
    fn test_match_pattern_variable_scope() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        let code = r#"match (10): | x: x + 1 end"#;
        hir.add_code(None, code);

        // Check for PatternVariable
        let pattern_var = hir.symbols().find(|(_, symbol)| {
            matches!(symbol.kind, SymbolKind::PatternVariable { .. }) && symbol.value.as_deref() == Some("x")
        });
        assert!(pattern_var.is_some(), "Should have a PatternVariable 'x'");

        // Check for Ref to 'x' in the body
        let x_ref = hir
            .symbols()
            .find(|(_, symbol)| symbol.kind == SymbolKind::Ref && symbol.value.as_deref() == Some("x"));
        assert!(x_ref.is_some(), "Should have a Ref to 'x'");

        // Check that MatchArm has its own scope
        let match_arm_scopes: Vec<_> = hir
            .scopes()
            .filter(|(_, scope)| matches!(scope.kind, ScopeKind::MatchArm(_)))
            .collect();
        assert_eq!(match_arm_scopes.len(), 1, "Should have 1 MatchArm scope");
    }

    #[test]
    fn test_match_array_pattern() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        let code = r#"match ([1,2,3]): | [a, b, c]: a + b + c end"#;
        hir.add_code(None, code);

        // Check for PatternVariables
        let pattern_vars: Vec<_> = hir
            .symbols()
            .filter(|(_, symbol)| matches!(symbol.kind, SymbolKind::PatternVariable { .. }))
            .collect();
        assert_eq!(pattern_vars.len(), 3, "Should have 3 PatternVariables (a, b, c)");

        // Verify the names
        let names: Vec<_> = pattern_vars
            .iter()
            .map(|(_, symbol)| symbol.value.as_ref().unwrap().as_str())
            .collect();
        assert!(names.contains(&"a"));
        assert!(names.contains(&"b"));
        assert!(names.contains(&"c"));
    }

    #[test]
    fn test_match_wildcard_pattern() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        let code = r#"match (5): | _: "anything" end"#;
        hir.add_code(None, code);

        // Wildcard should NOT create a PatternVariable
        let pattern_vars: Vec<_> = hir
            .symbols()
            .filter(|(_, symbol)| matches!(symbol.kind, SymbolKind::PatternVariable { .. }))
            .collect();
        assert_eq!(pattern_vars.len(), 0, "Wildcard should not create PatternVariables");

        // But should still have a Pattern symbol
        let patterns: Vec<_> = hir
            .symbols()
            .filter(|(_, symbol)| matches!(symbol.kind, SymbolKind::Pattern { .. }))
            .collect();
        assert!(!patterns.is_empty(), "Should have Pattern symbols");
    }

    #[test]
    fn test_match_pattern_variable_resolution() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        let code = r#"match (10): | x: x + 1 end"#;
        hir.add_code(None, code);

        // Find the PatternVariable 'x'
        let pattern_var = hir
            .symbols()
            .find(|(_, symbol)| {
                matches!(symbol.kind, SymbolKind::PatternVariable { .. }) && symbol.value.as_deref() == Some("x")
            })
            .map(|(id, _)| id);
        assert!(pattern_var.is_some(), "Should have a PatternVariable 'x'");

        // Find the Ref to 'x' in the body
        let x_ref = hir
            .symbols()
            .find(|(_, symbol)| symbol.kind == SymbolKind::Ref && symbol.value.as_deref() == Some("x"))
            .map(|(id, _)| id);
        assert!(x_ref.is_some(), "Should have a Ref to 'x'");

        // Verify that the Ref resolves to the PatternVariable
        let resolved = hir.resolve_reference_symbol(x_ref.unwrap());
        assert!(resolved.is_some(), "Ref 'x' should resolve");
        assert_eq!(
            resolved.unwrap(),
            pattern_var.unwrap(),
            "Ref 'x' should resolve to PatternVariable 'x'"
        );

        // Verify no unresolved errors
        assert!(hir.errors().is_empty(), "Should have no unresolved symbols");
    }

    #[test]
    fn test_match_array_pattern_variable_resolution() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        let code = r#"match ([1,2,3]): | [a, b, c]: a + b + c end"#;
        hir.add_code(None, code);

        // Find all PatternVariables
        let pattern_vars: Vec<_> = hir
            .symbols()
            .filter(|(_, symbol)| matches!(symbol.kind, SymbolKind::PatternVariable { .. }))
            .map(|(id, symbol)| (id, symbol.value.clone()))
            .collect();
        assert_eq!(pattern_vars.len(), 3, "Should have 3 PatternVariables");

        // Find all Refs in the body
        let refs: Vec<_> = hir
            .symbols()
            .filter(|(_, symbol)| symbol.kind == SymbolKind::Ref)
            .map(|(id, symbol)| (id, symbol.value.clone()))
            .collect();

        // Each Ref should resolve to a PatternVariable
        for (ref_id, ref_name) in refs {
            let resolved = hir.resolve_reference_symbol(ref_id);
            assert!(resolved.is_some(), "Ref should resolve");

            let resolved_symbol = &hir.symbols[resolved.unwrap()];
            assert!(
                matches!(resolved_symbol.kind, SymbolKind::PatternVariable { .. }),
                "Should resolve to PatternVariable"
            );
            assert_eq!(resolved_symbol.value, ref_name, "Resolved variable name should match");
        }

        // Verify no unresolved errors
        assert!(hir.errors().is_empty(), "Should have no unresolved symbols");
    }

    #[test]
    fn test_match_array_pattern_with_symbols() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        let code = r#"match ([:foo, :bar]): | [:foo, :bar]: "matched" end"#;
        hir.add_code(None, code);

        // Check for Symbol literals
        let symbols: Vec<_> = hir
            .symbols()
            .filter(|(_, symbol)| matches!(symbol.kind, SymbolKind::Symbol))
            .collect();

        // Should have 4 symbol literals (2 in match value, 2 in pattern)
        assert_eq!(symbols.len(), 4, "Should have 4 Symbol literals");

        // Verify no unresolved errors
        assert!(hir.errors().is_empty(), "Should have no unresolved symbols");
    }

    #[test]
    fn test_destructuring_let_creates_destructuring_binding() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        let code = r#"let [a, b] = [1, 2]"#;
        hir.add_code(None, code);

        // Should have a DestructuringBinding symbol (sibling to Keyword, same as Variable)
        let binding = hir
            .symbols()
            .find(|(_, symbol)| matches!(symbol.kind, SymbolKind::DestructuringBinding));
        assert!(binding.is_some(), "Should have a DestructuringBinding symbol");

        let (binding_id, _) = binding.unwrap();

        // The outer Pattern node should be a direct child of DestructuringBinding
        let outer_pattern = hir
            .symbols()
            .find(|(_, symbol)| matches!(symbol.kind, SymbolKind::Pattern { .. }) && symbol.parent == Some(binding_id));
        assert!(
            outer_pattern.is_some(),
            "Should have a Pattern child under DestructuringBinding"
        );

        // PatternVariables (a, b) should exist anywhere in the HIR for this let
        let pattern_vars: Vec<_> = hir
            .symbols()
            .filter(|(_, symbol)| matches!(symbol.kind, SymbolKind::PatternVariable { .. }))
            .collect();
        assert_eq!(pattern_vars.len(), 2, "Should have 2 PatternVariables");

        let names: Vec<_> = pattern_vars.iter().map(|(_, s)| s.value.as_deref().unwrap()).collect();
        assert!(names.contains(&"a"));
        assert!(names.contains(&"b"));

        // Should have no unresolved errors
        assert!(hir.errors().is_empty(), "Should have no unresolved symbols");
    }

    #[test]
    fn test_function_single_default_param() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        hir.add_code(None, "def add(x = 5): x + 1");

        let func_symbols: Vec<_> = hir
            .symbols()
            .filter(|(_, s)| matches!(s.kind, SymbolKind::Function(_)))
            .collect();

        assert_eq!(func_symbols.len(), 1);

        if let SymbolKind::Function(params) = &func_symbols[0].1.kind {
            assert_eq!(params.len(), 1);
            assert_eq!(params[0].name.as_str(), "x");
            assert!(params[0].has_default, "Parameter 'x' should have default value");
        }

        assert!(hir.errors().is_empty());
    }

    #[test]
    fn test_function_mixed_parameters() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        hir.add_code(None, "def foo(a, b = 2, c = 3): a + b + c");

        let func_symbols: Vec<_> = hir
            .symbols()
            .filter(|(_, s)| matches!(s.kind, SymbolKind::Function(_)))
            .collect();

        if let SymbolKind::Function(params) = &func_symbols[0].1.kind {
            assert_eq!(params.len(), 3);
            assert_eq!(params[0].name.as_str(), "a");
            assert!(!params[0].has_default, "Parameter 'a' should NOT have default");
            assert_eq!(params[1].name.as_str(), "b");
            assert!(params[1].has_default, "Parameter 'b' should have default");
            assert_eq!(params[2].name.as_str(), "c");
            assert!(params[2].has_default, "Parameter 'c' should have default");
        }

        assert!(hir.errors().is_empty());
    }

    #[test]
    fn test_all_parameters_with_defaults() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        hir.add_code(None, "def calc(a = 1, b = 2, c = 3): a + b + c");

        let func_symbols: Vec<_> = hir
            .symbols()
            .filter(|(_, s)| matches!(s.kind, SymbolKind::Function(_)))
            .collect();

        if let SymbolKind::Function(params) = &func_symbols[0].1.kind {
            assert_eq!(params.len(), 3);
            for param in params {
                assert!(param.has_default, "All parameters should have defaults");
            }
        }

        assert!(hir.errors().is_empty());
    }

    #[test]
    fn test_function_default_with_array_literal() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        hir.add_code(None, "def test(x = [1, 2, 3]): x;");

        let func_symbols: Vec<_> = hir
            .symbols()
            .filter(|(_, s)| matches!(s.kind, SymbolKind::Function(_)))
            .collect();

        if let SymbolKind::Function(params) = &func_symbols[0].1.kind {
            assert_eq!(params.len(), 1);
            assert!(params[0].has_default);
        }

        assert!(hir.errors().is_empty());
    }

    #[test]
    fn test_function_default_with_string_literal() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        hir.add_code(None, "def calc(x = \"test\"): x;");

        let func_symbols: Vec<_> = hir
            .symbols()
            .filter(|(_, s)| matches!(s.kind, SymbolKind::Function(_)))
            .collect();

        if let SymbolKind::Function(params) = &func_symbols[0].1.kind {
            assert_eq!(params.len(), 1);
            assert!(params[0].has_default);
        }

        assert!(hir.errors().is_empty());
    }

    #[test]
    fn test_function_default_with_boolean_literal() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        hir.add_code(None, "def greet(enabled = true): enabled;");

        let func_symbols: Vec<_> = hir
            .symbols()
            .filter(|(_, s)| matches!(s.kind, SymbolKind::Function(_)))
            .collect();

        if let SymbolKind::Function(params) = &func_symbols[0].1.kind {
            assert_eq!(params.len(), 1);
            assert!(params[0].has_default);
        }

        assert!(hir.errors().is_empty());
    }

    #[test]
    fn test_url_by_source() {
        let mut hir = Hir::default();
        let url = Url::parse("file:///test.mq").unwrap();
        let (source_id, _, _) = hir.add_code(Some(url.clone()), "let x = 1");

        assert_eq!(hir.url_by_source(&source_id), Some(&url));
    }

    #[test]
    fn test_url_by_source_builtin_returns_none() {
        let hir = Hir::default();
        // Builtin source has no URL
        assert!(hir.url_by_source(&hir.builtin.source_id).is_none());
    }

    #[test]
    fn test_var_index_assign() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        let code = "var arr = [1, 2, 3] | arr[0] = 10 | arr";
        hir.add_code(None, code);

        let var_symbol = hir
            .symbols()
            .find(|(_, s)| s.kind == SymbolKind::Variable && s.value.as_deref() == Some("arr"));
        assert!(var_symbol.is_some(), "Should have a Variable symbol for arr");

        let ref_symbols: Vec<_> = hir
            .symbols()
            .filter(|(_, s)| s.kind == SymbolKind::Ref && s.value.as_deref() == Some("arr"))
            .collect();
        assert!(!ref_symbols.is_empty(), "Should have Ref symbols for arr usage");

        assert!(hir.errors().is_empty(), "Should have no errors");
    }

    #[test]
    fn test_var_index_compound_assign() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        let code = "var arr = [1, 2, 3] | arr[0] += 1 | arr";
        hir.add_code(None, code);

        let var_symbol = hir
            .symbols()
            .find(|(_, s)| s.kind == SymbolKind::Variable && s.value.as_deref() == Some("arr"));
        assert!(var_symbol.is_some(), "Should have a Variable symbol for arr");

        assert!(hir.errors().is_empty(), "Should have no errors");
    }

    #[test]
    fn test_dict_index_assign() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        let code = r#"var d = {"a": 1} | d["a"] = 2 | d"#;
        hir.add_code(None, code);

        let var_symbol = hir
            .symbols()
            .find(|(_, s)| s.kind == SymbolKind::Variable && s.value.as_deref() == Some("d"));
        assert!(var_symbol.is_some(), "Should have a Variable symbol for d");

        assert!(hir.errors().is_empty(), "Should have no errors");
    }

    #[test]
    fn test_assign_creates_symbol() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        let code = "var x = 10 | x = 20";
        hir.add_code(None, code);

        let assign_symbol = hir
            .symbols()
            .find(|(_, s)| s.kind == SymbolKind::Assign && s.value.as_deref() == Some("="));
        assert!(assign_symbol.is_some(), "Should have an Assign symbol for =");

        assert!(hir.errors().is_empty(), "Should have no errors");
    }

    #[test]
    fn test_compound_assign_creates_symbol() {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;

        let code = "var x = 10 | x += 1";
        hir.add_code(None, code);

        let assign_symbol = hir
            .symbols()
            .find(|(_, s)| s.kind == SymbolKind::Assign && s.value.as_deref() == Some("+="));
        assert!(assign_symbol.is_some(), "Should have an Assign symbol for +=");

        assert!(hir.errors().is_empty(), "Should have no errors");
    }

    /// (ref name, ref line, target name, target line), independent of slot ids.
    type ResolvedPair = (Option<SmolStr>, Option<u32>, Option<SmolStr>, Option<u32>);

    fn resolved_pairs(hir: &Hir) -> Vec<ResolvedPair> {
        let line = |symbol: &Symbol| symbol.source.text_range.map(|r| r.start.line);
        hir.references
            .iter()
            .map(|(ref_id, def_id)| {
                let (r, d) = (&hir.symbols[*ref_id], &hir.symbols[*def_id]);
                (r.value.clone(), line(r), d.value.clone(), line(d))
            })
            .sorted()
            .collect()
    }

    #[rstest]
    #[case::def("def f(x): let y = x + 1 | y; | f(1)")]
    #[case::nested("def f(x): fn(y): do let z = x + y | z end; end | f(1)")]
    #[case::match_arm("match (1): | [a, b]: a + b | _: upcase(\"a\") end")]
    #[case::builtin_calls("map([1, 2], fn(v): add(v, 1);) | to_string()")]
    fn test_re_adding_source_matches_fresh_hir(#[case] code: &str) {
        let url = Url::parse("file:///test.mq").unwrap();
        let (nodes, _) = mq_syntax::parse_recovery(code);

        let mut fresh = Hir::default();
        fresh.add_nodes(url.clone(), &nodes);

        let mut reused = Hir::default();
        reused.add_nodes(url.clone(), &nodes);
        reused.add_nodes(url.clone(), &nodes);
        reused.add_nodes(url, &nodes);

        assert_eq!(
            reused.scopes.len(),
            fresh.scopes.len(),
            "scopes must not leak on re-add"
        );
        assert_eq!(reused.symbols.len(), fresh.symbols.len());
        assert_eq!(resolved_pairs(&reused), resolved_pairs(&fresh));
    }

    #[test]
    fn test_find_scope_in_position_after_re_adding_source() {
        let url = Url::parse("file:///test.mq").unwrap();
        let mut hir = Hir::default();
        hir.builtin.disabled = true;
        hir.add_nodes(url.clone(), &mq_syntax::parse_recovery("def a(): 1; | def b(): 2;").0);
        let (source_id, _) = hir.add_nodes(url, &mq_syntax::parse_recovery("def f(x):\n  fn(y): x + y;;").0);

        let (_, scope) = hir
            .find_scope_in_position(source_id, mq_syntax::Position { line: 2, column: 12 })
            .unwrap();
        // Innermost is the `fn`, nested inside `def f`.
        assert!(matches!(scope.kind, ScopeKind::Function(_)));
        assert!(matches!(
            hir.scopes[scope.parent_id.unwrap()].kind,
            ScopeKind::Function(_)
        ));
    }
}
