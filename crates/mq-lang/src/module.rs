pub mod error;
pub mod resolver;

use crate::{
    Arena, Program, Shared, SharedCell, TokenArena,
    ast::{
        node::{self as ast, Node},
        parser::Parser,
    },
    lexer::{self, Lexer},
    module::{
        error::ModuleError,
        resolver::{DefaultModuleResolver, ModuleResolver},
    },
    root_token_arena,
};
use rustc_hash::{FxHashMap, FxHashSet};
use smol_str::SmolStr;
use std::{borrow::Cow, cell::RefCell, path::PathBuf, sync::LazyLock};

use crate::Token;

struct BuiltinCache {
    /// Every token of the pristine arena, starting with its dummy EOF token.
    tokens: Shared<Vec<Token>>,
    module: Module,
}

thread_local! {
    static BUILTIN_CACHE: RefCell<Option<BuiltinCache>> = const { RefCell::new(None) };
}

pub use mq_syntax::ModuleId;
use mq_syntax::ModuleName;

/// Marks module names registered from `.mqc` programs; never part of a real module name.
const PRECOMPILED_NAME_PREFIX: char = '\0';
type StandardModules = FxHashMap<SmolStr, fn() -> &'static str>;

impl<T: ModuleResolver> Default for ModuleLoader<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

fn get_module_name(name: &str) -> Cow<'static, str> {
    // For common module names, use static strings to avoid allocation
    match name {
        "cbor" => Cow::Borrowed("cbor.mq"),
        "csv" => Cow::Borrowed("csv.mq"),
        "fuzzy" => Cow::Borrowed("fuzzy.mq"),
        "gron" => Cow::Borrowed("gron.mq"),
        "html" => Cow::Borrowed("html.mq"),
        "json" => Cow::Borrowed("json.mq"),
        "md" => Cow::Borrowed("md.mq"),
        "section" => Cow::Borrowed("section.mq"),
        "semver" => Cow::Borrowed("semver.mq"),
        "test" => Cow::Borrowed("test.mq"),
        "table" => Cow::Borrowed("table.mq"),
        "toml" => Cow::Borrowed("toml.mq"),
        "toon" => Cow::Borrowed("toon.mq"),
        "xml" => Cow::Borrowed("xml.mq"),
        "yaml" => Cow::Borrowed("yaml.mq"),
        _ => Cow::Owned(format!("{}.mq", name)),
    }
}

#[derive(Debug, Clone, Default)]
struct PersistentModules(Shared<SharedCell<FxHashMap<ModuleId, Module>>>);

impl PersistentModules {
    fn get(&self, module_id: ModuleId) -> Option<Module> {
        #[cfg(not(feature = "sync"))]
        let modules = self.0.borrow();
        #[cfg(feature = "sync")]
        let modules = self.0.read().unwrap();
        modules.get(&module_id).cloned()
    }

    fn insert(&self, module_id: ModuleId, module: &Module) {
        #[cfg(not(feature = "sync"))]
        let mut modules = self.0.borrow_mut();
        #[cfg(feature = "sync")]
        let mut modules = self.0.write().unwrap();
        modules.insert(module_id, module.clone());
    }

    fn clear(&self) {
        #[cfg(not(feature = "sync"))]
        let mut modules = self.0.borrow_mut();
        #[cfg(feature = "sync")]
        let mut modules = self.0.write().unwrap();
        modules.clear();
    }
}

/// Loads, caches and tracks the source of modules through a [`ModuleResolver`].
#[derive(Debug, Clone)]
pub struct ModuleLoader<T: ModuleResolver = DefaultModuleResolver> {
    /// Ids of the modules this loader has loaded.
    pub(crate) loaded_modules: FxHashSet<ModuleId>,
    /// Maps module ids to the specifiers they were loaded by. Shared with every loader derived from this one (`clone`,
    /// `with_same_resolver`), so a token's `module_id` means the same module in all of them.
    module_names: Shared<SharedCell<Arena<ModuleName>>>,
    #[cfg(feature = "debugger")]
    pub(crate) source_code: Option<String>,
    source_cache: FxHashMap<ModuleId, String>,
    /// Sources of modules registered from `.mqc` programs, keyed by the id their tokens carry.
    #[cfg(feature = "mqc")]
    precompiled_sources: FxHashMap<ModuleId, Shared<str>>,
    /// The id registered for each `.mqc` module name and source.
    #[cfg(feature = "mqc")]
    precompiled_ids: FxHashMap<(SmolStr, Shared<str>), ModuleId>,
    /// Parsed builtin AST tied to the token arena it was created in, shared by derived loaders.
    builtin_module_cache: Option<(TokenArena, Shared<Module>)>,
    /// Replaces `builtin.mq` when set; parsed per loader and never cached across loaders.
    #[cfg(feature = "custom-builtin")]
    builtin_source: Option<Shared<str>>,
    /// Parsed `Module`s, so `reload_cached` can reuse an AST already parsed by this loader
    /// instead of reparsing its cached source.
    module_ast_cache: FxHashMap<ModuleId, Module>,
    /// Set only for sessions, whose queries share one arena and would otherwise reparse every module.
    persistent_modules: Option<PersistentModules>,
    resolver: T,
    /// Tracks sub-module loading depth; HTTP imports are blocked when this is greater than zero.
    #[cfg(feature = "http-import")]
    http_depth: usize,
}

/// A file module a [`ModuleLoader`] resolved.
#[cfg(feature = "mqc")]
pub(crate) struct ResolvedModule<'a> {
    /// The display name, which is also the default import alias (e.g. `csv`).
    pub(crate) name: String,
    /// The path given to `import`/`include`, which identifies the module.
    pub(crate) specifier: String,
    pub(crate) source: &'a str,
}

/// A loaded module and its top-level definitions.
#[derive(Debug, Clone, PartialEq)]
pub struct Module {
    /// The module name.
    pub name: String,
    /// `def` nodes in the module.
    pub functions: Program,
    /// Nested `module` nodes.
    pub modules: Program,
    /// `let` and `var` nodes in the module.
    pub vars: Program,
}

impl Module {
    /// Name of the builtin module.
    pub const BUILTIN_MODULE: &str = "builtin";
    /// Name of the top-level (query) module.
    pub const TOP_LEVEL_MODULE: &str = "top-level";
    /// Id of the top-level module.
    pub const TOP_LEVEL_MODULE_ID: ModuleId = mq_syntax::TOP_LEVEL_MODULE_ID;
    /// Id of the builtin module, reserved by every loader.
    pub(crate) const BUILTIN_MODULE_ID: ModuleId = ModuleId::new(1);
}

/// Source of the modules bundled with mq, by name.
pub static STANDARD_MODULES: LazyLock<StandardModules> = LazyLock::new(|| {
    let mut map = FxHashMap::default();

    macro_rules! std_module {
        ($name:ident) => {
            std_module!($name, stringify!($name));
        };
        ($name:ident, $key:expr) => {
            fn $name() -> &'static str {
                include_str!(concat!("../modules/", $key, ".mq"))
            }
            map.insert(SmolStr::new($key), $name as fn() -> &'static str);
        };
    }

    std_module!(cbor);
    std_module!(csv);
    std_module!(fuzzy);
    std_module!(gron);
    std_module!(html);
    std_module!(json);
    std_module!(md);
    std_module!(section);
    std_module!(semver);
    std_module!(test);
    std_module!(table);
    std_module!(toml);
    std_module!(toon);
    std_module!(xml);
    std_module!(yaml);

    map
});

/// Source of the builtin module.
pub const BUILTIN_FILE: &str = include_str!("../builtin.mq");

impl<T: ModuleResolver> ModuleLoader<T> {
    /// Creates a loader that resolves modules with `resolver`.
    pub fn new(resolver: T) -> Self {
        let mut loaded_modules = FxHashSet::default();
        loaded_modules.insert(Module::TOP_LEVEL_MODULE_ID);
        let mut module_names = Arena::new(10);
        module_names.alloc(Module::TOP_LEVEL_MODULE.into());
        let builtin_id = module_names.alloc(Module::BUILTIN_MODULE.into());
        debug_assert_eq!(builtin_id, Module::BUILTIN_MODULE_ID);

        Self {
            loaded_modules,
            module_names: Shared::new(SharedCell::new(module_names)),
            #[cfg(feature = "debugger")]
            source_code: None,
            source_cache: FxHashMap::default(),
            #[cfg(feature = "mqc")]
            precompiled_sources: FxHashMap::default(),
            #[cfg(feature = "mqc")]
            precompiled_ids: FxHashMap::default(),
            builtin_module_cache: None,
            #[cfg(feature = "custom-builtin")]
            builtin_source: None,
            module_ast_cache: FxHashMap::default(),
            persistent_modules: None,
            resolver,
            #[cfg(feature = "http-import")]
            http_depth: 0,
        }
    }

    /// Parses each file module once for this loader and every loader derived from it.
    pub(crate) fn persist_modules(&mut self) {
        self.persistent_modules.get_or_insert_with(PersistentModules::default);
    }

    pub(crate) fn with_same_resolver(&self) -> Self {
        // Built directly: `new` would allocate a module-name arena only to replace it.
        let mut loaded_modules = FxHashSet::default();
        loaded_modules.insert(Module::TOP_LEVEL_MODULE_ID);
        Self {
            loaded_modules,
            module_names: Shared::clone(&self.module_names),
            #[cfg(feature = "debugger")]
            source_code: None,
            source_cache: FxHashMap::default(),
            #[cfg(feature = "mqc")]
            precompiled_sources: FxHashMap::default(),
            #[cfg(feature = "mqc")]
            precompiled_ids: FxHashMap::default(),
            builtin_module_cache: self.builtin_module_cache.clone(),
            #[cfg(feature = "custom-builtin")]
            builtin_source: self.builtin_source.clone(),
            module_ast_cache: FxHashMap::default(),
            persistent_modules: self.persistent_modules.clone(),
            resolver: self.resolver.clone(),
            #[cfg(feature = "http-import")]
            http_depth: 0,
        }
    }

    /// Returns the id of `name`, registering it first if it has none yet.
    fn module_id_of(&self, name: &str) -> ModuleId {
        #[cfg(not(feature = "sync"))]
        let mut names = self.module_names.borrow_mut();
        #[cfg(feature = "sync")]
        let mut names = self.module_names.write().unwrap();

        let position = names.iter().position(|n| n == name);
        match position {
            Some(id) => id.into(),
            None => names.alloc(SmolStr::new(name)),
        }
    }

    /// Returns the id `name` has, or would get if registered now.
    fn peek_module_id_of(&self, name: &str) -> ModuleId {
        #[cfg(not(feature = "sync"))]
        let names = self.module_names.borrow();
        #[cfg(feature = "sync")]
        let names = self.module_names.read().unwrap();

        names.iter().position(|n| n == name).unwrap_or(names.len()).into()
    }

    fn is_loaded(&self, key: &str) -> bool {
        self.loaded_modules.contains(&self.peek_module_id_of(key))
    }

    /// Returns the display name of a module, which is also its default import alias.
    #[cold]
    pub fn module_name(&self, module_id: ModuleId) -> Cow<'static, str> {
        match self.module_key(module_id) {
            Cow::Owned(key) => Cow::Owned(self.resolver.canonical_name(&key).to_string()),
            name => name,
        }
    }

    /// Returns the specifier a module was loaded by, which identifies it within this loader.
    #[cold]
    fn module_key(&self, module_id: ModuleId) -> Cow<'static, str> {
        match module_id {
            Module::TOP_LEVEL_MODULE_ID => Cow::Borrowed(Module::TOP_LEVEL_MODULE),
            _ => {
                #[cfg(not(feature = "sync"))]
                let names = self.module_names.borrow();
                #[cfg(feature = "sync")]
                let names = self.module_names.read().unwrap();

                names
                    .get(module_id)
                    .map(|s| Cow::Owned(s.strip_prefix(PRECOMPILED_NAME_PREFIX).unwrap_or(s).to_string()))
                    .unwrap_or_else(|| Cow::Borrowed("<unknown>"))
            }
        }
    }

    /// Resolves `module_name` to the path it would be loaded from.
    pub fn get_module_path(&self, module_name: &str) -> Result<String, ModuleError> {
        self.resolver.get_path(module_name)
    }

    /// Resolves the module `module_id` to the path it was loaded from.
    pub fn module_path(&self, module_id: ModuleId) -> Result<String, ModuleError> {
        self.resolver.get_path(&self.module_key(module_id))
    }

    /// Sets the top-level source returned for debugging.
    #[cfg(feature = "debugger")]
    pub fn set_source_code(&mut self, source_code: String) {
        self.source_code = Some(source_code);
    }

    /// The resolver search paths.
    pub fn search_paths(&self) -> Vec<PathBuf> {
        self.resolver.search_paths()
    }

    /// Replaces the resolver search paths.
    pub fn set_search_paths(&mut self, paths: Vec<PathBuf>) {
        self.resolver.set_search_paths(paths);
        self.forget_parsed_modules();
    }

    /// Makes persisted modules be parsed again on their next load.
    pub(crate) fn forget_parsed_modules(&self) {
        if let Some(modules) = &self.persistent_modules {
            modules.clear();
        }
    }

    /// Parses `code` and registers it as module `module_name`.
    pub fn load(&mut self, module_name: &str, code: &str, token_arena: TokenArena) -> Result<Module, ModuleError> {
        self.load_keyed(module_name, module_name, code, token_arena)
    }

    /// Loads `code` as the module identified by `key`, named `module_name`.
    fn load_keyed(
        &mut self,
        key: &str,
        module_name: &str,
        code: &str,
        token_arena: TokenArena,
    ) -> Result<Module, ModuleError> {
        if self.is_loaded(key) {
            return Err(ModuleError::AlreadyLoaded(Cow::Owned(key.to_string())));
        }

        // Registered before parsing so an error inside this module can still name its file.
        let module_id = self.module_id_of(key);
        let program = Self::parse_program(code, module_id, token_arena)?;

        self.register_loaded(module_id, module_name, &program)
    }

    /// Registers an already parsed program as module `module_name`.
    pub fn load_from_ast(&mut self, module_name: &str, program: &mut Program) -> Result<Module, ModuleError> {
        if self.is_loaded(module_name) {
            return Err(ModuleError::AlreadyLoaded(Cow::Owned(module_name.to_string())));
        }
        let module_id = self.module_id_of(module_name);
        self.register_loaded(module_id, module_name, program)
    }

    fn register_loaded(
        &mut self,
        module_id: ModuleId,
        module_name: &str,
        program: &[Shared<Node>],
    ) -> Result<Module, ModuleError> {
        let module = Self::classify_module(module_name, program)?;
        self.loaded_modules.insert(module_id);
        self.module_ast_cache.insert(module_id, module.clone());
        Ok(module)
    }

    fn classify_module(module_name: &str, program: &[Shared<Node>]) -> Result<Module, ModuleError> {
        let modules = program
            .iter()
            .filter(|node| {
                matches!(
                    &node.expr,
                    ast::Expr::Include(_) | ast::Expr::Module(_, _) | ast::Expr::Import(_, _)
                )
            })
            .cloned()
            .collect::<Program>();

        let functions = program
            .iter()
            .filter(|node| matches!(&node.expr, ast::Expr::Def(..)))
            .cloned()
            .collect::<Program>();

        let vars = program
            .iter()
            .filter(|node| matches!(&node.expr, ast::Expr::Let(..)))
            .cloned()
            .collect::<Program>();

        let expected_len = functions.len() + modules.len() + vars.len();

        if program.len() != expected_len {
            return Err(ModuleError::InvalidModule);
        }

        Ok(Module {
            name: module_name.to_string(),
            functions,
            modules,
            vars,
        })
    }

    pub(crate) fn reload_cached(&mut self, module_path: &str, token_arena: TokenArena) -> Result<Module, ModuleError> {
        // Already parsed by this same loader (e.g. a prelude pre-pass ran ahead of the real
        // compile): reuse that AST instead of reparsing the cached source from scratch.
        let module_id = self.peek_module_id_of(module_path);
        if let Some(module) = self.module_ast_cache.get(&module_id) {
            return Ok(module.clone());
        }
        let code = self
            .source_cache
            .get(&module_id)
            .cloned()
            .ok_or_else(|| ModuleError::NotFound(Cow::Owned(module_path.to_string())))?;
        let program = Self::parse_program(&code, module_id, token_arena)?;
        self.register_loaded(module_id, self.resolver.canonical_name(module_path), &program)
    }

    /// The short name a module path is registered under.
    pub fn canonical_name<'a>(&self, module_path: &'a str) -> &'a str {
        self.resolver.canonical_name(module_path)
    }

    /// Resolves, parses and registers the module at `module_path`.
    pub fn load_from_file(&mut self, module_path: &str, token_arena: TokenArena) -> Result<Module, ModuleError> {
        // Check before resolving to avoid unnecessary I/O (disk read or network fetch)
        // when the same module is imported more than once. Modules are keyed by the full
        // specifier: remote modules sharing a short name are still different modules.
        if self.is_loaded(module_path) {
            return Err(ModuleError::AlreadyLoaded(Cow::Owned(module_path.to_string())));
        }
        let module_id = self.module_id_of(module_path);
        if let Some(module) = self
            .persistent_modules
            .as_ref()
            .and_then(|modules| modules.get(module_id))
        {
            self.loaded_modules.insert(module_id);
            self.module_ast_cache.insert(module_id, module.clone());
            return Ok(module);
        }
        let program = self.resolve(module_path)?;
        self.source_cache.insert(module_id, program.clone());
        let name = self.resolver.canonical_name(module_path).to_owned();
        let module = self.load_keyed(module_path, &name, &program, token_arena)?;
        if let Some(modules) = &self.persistent_modules {
            modules.insert(module_id, &module);
        }
        Ok(module)
    }

    /// Returns every file module this loader resolved, sorted by specifier.
    #[cfg(feature = "mqc")]
    pub(crate) fn resolved_modules(&self) -> Vec<ResolvedModule<'_>> {
        let mut modules: Vec<_> = self
            .source_cache
            .iter()
            .map(|(id, source)| {
                let specifier = self.module_key(*id).into_owned();
                ResolvedModule {
                    name: self.resolver.canonical_name(&specifier).to_string(),
                    specifier,
                    source,
                }
            })
            .collect();
        modules.sort_unstable_by(|a, b| a.specifier.cmp(&b.specifier));
        modules
    }

    /// Registers a module's source for diagnostics without loading it.
    #[cfg(feature = "mqc")]
    pub(crate) fn register_module_source(&mut self, name: &str, source: String) -> ModuleId {
        match name {
            Module::TOP_LEVEL_MODULE => Module::TOP_LEVEL_MODULE_ID,
            Module::BUILTIN_MODULE => self.module_id_of(name),
            _ => {
                // Each distinct source gets its own id, so programs loaded earlier keep
                // their own text. The prefix keeps name lookups from ever resolving to it.
                let key = SmolStr::new(format!("{PRECOMPILED_NAME_PREFIX}{name}"));
                let source: Shared<str> = Shared::from(source);
                if let Some(id) = self.precompiled_ids.get(&(key.clone(), Shared::clone(&source))) {
                    return *id;
                }
                #[cfg(not(feature = "sync"))]
                let id = self.module_names.borrow_mut().alloc(key.clone());
                #[cfg(feature = "sync")]
                let id = self.module_names.write().unwrap().alloc(key.clone());
                self.precompiled_sources.insert(id, Shared::clone(&source));
                self.precompiled_ids.insert((key, source), id);
                id
            }
        }
    }

    /// Returns the source code of `module_name` from the resolver.
    pub fn resolve(&self, module_name: &str) -> Result<String, ModuleError> {
        #[cfg(feature = "http-import")]
        if self.http_depth > 0
            && (resolver::http_import::is_remote_url(module_name) || resolver::http_import::is_github_url(module_name))
        {
            return Err(ModuleError::HttpImportNotAllowed(std::borrow::Cow::Owned(
                module_name.to_string(),
            )));
        }
        self.resolver.resolve(module_name)
    }

    /// Signals that sub-module loading has begun; HTTP imports are blocked while depth > 0.
    #[cfg(feature = "http-import")]
    pub fn push_http_boundary(&mut self) {
        self.http_depth = self.http_depth.saturating_add(1);
    }

    /// Signals that sub-module loading has ended.
    #[cfg(feature = "http-import")]
    pub fn pop_http_boundary(&mut self) {
        self.http_depth = self.http_depth.saturating_sub(1);
    }

    /// Uses `source` instead of the bundled `builtin.mq` the next time the builtin module loads.
    #[cfg(feature = "custom-builtin")]
    pub fn set_builtin_source(&mut self, source: impl Into<Shared<str>>) {
        self.builtin_source = Some(source.into());
    }

    pub(crate) fn load_builtin(&mut self, token_arena: TokenArena) -> Result<Module, ModuleError> {
        // The builtin module outlives any one query, so its tokens stay in the engine's arena.
        let token_arena = root_token_arena(&token_arena);
        if self.is_loaded(Module::BUILTIN_MODULE) {
            return Err(ModuleError::AlreadyLoaded(Cow::Borrowed(Module::BUILTIN_MODULE)));
        }

        if let Some((cached_arena, module)) = &self.builtin_module_cache
            && Shared::ptr_eq(cached_arena, &token_arena)
        {
            let module_id = self.module_id_of(Module::BUILTIN_MODULE);
            self.loaded_modules.insert(module_id);
            return Ok(Module::clone(module));
        }

        #[cfg(feature = "custom-builtin")]
        if let Some(source) = self.builtin_source.clone() {
            let module = self.load(Module::BUILTIN_MODULE, &source, Shared::clone(&token_arena))?;
            self.builtin_module_cache = Some((token_arena, Shared::new(module.clone())));
            return Ok(module);
        }

        // Cache is only valid when the token arena is in its initial state and its only token is
        // the cache's first token. Fall back to full parse otherwise.
        let pristine = self.loaded_modules.len() == 1 && {
            #[cfg(not(feature = "sync"))]
            {
                token_arena.borrow().len() == 1
            }
            #[cfg(feature = "sync")]
            {
                token_arena.read().unwrap().len() == 1
            }
        };

        if pristine {
            let cached = BUILTIN_CACHE.with(|cache| {
                cache
                    .borrow()
                    .as_ref()
                    .map(|cache| (Shared::clone(&cache.tokens), cache.module.clone()))
            });

            let cached = cached.filter(|(tokens, _)| {
                #[cfg(not(feature = "sync"))]
                let arena = token_arena.borrow();
                #[cfg(feature = "sync")]
                let arena = token_arena.read().unwrap();
                arena.iter().eq(tokens.first())
            });

            if let Some((tokens, module)) = cached {
                {
                    #[cfg(not(feature = "sync"))]
                    let mut arena = token_arena.borrow_mut();
                    #[cfg(feature = "sync")]
                    let mut arena = token_arena.write().unwrap();
                    *arena = Arena::with_base(Shared::clone(&tokens));
                }
                let module_id = self.module_id_of(Module::BUILTIN_MODULE);
                self.loaded_modules.insert(module_id);
                self.builtin_module_cache = Some((token_arena, Shared::new(module.clone())));
                return Ok(module);
            }
        }

        let module = self.load(Module::BUILTIN_MODULE, BUILTIN_FILE, Shared::clone(&token_arena))?;
        self.builtin_module_cache = Some((Shared::clone(&token_arena), Shared::new(module.clone())));

        if pristine {
            let tokens = {
                #[cfg(not(feature = "sync"))]
                let arena = token_arena.borrow();
                #[cfg(feature = "sync")]
                let arena = token_arena.read().unwrap();
                Shared::new(arena.to_vec())
            };

            BUILTIN_CACHE.with(|cache| {
                *cache.borrow_mut() = Some(BuiltinCache {
                    tokens,
                    module: module.clone(),
                });
            });
        }

        Ok(module)
    }

    /// Source code of the module, using the stored top-level source for the top-level module.
    #[cfg(feature = "debugger")]
    pub fn get_source_code_for_debug(&self, module_id: ModuleId) -> Result<String, ModuleError> {
        #[cfg(feature = "mqc")]
        if let Some(source) = self.precompiled_sources.get(&module_id) {
            return Ok(source.to_string());
        }
        let name = self.module_key(module_id);
        match name.as_ref() {
            Module::TOP_LEVEL_MODULE => Ok(self.source_code.clone().unwrap_or_default()),
            Module::BUILTIN_MODULE => Ok(BUILTIN_FILE.to_string()),
            module_name => {
                if let Some(cached) = self.source_cache.get(&module_id) {
                    return Ok(cached.clone());
                }
                self.resolve(module_name)
            }
        }
    }

    /// Source code of the module, using `source_code` for the top-level module.
    #[cold]
    pub fn get_source_code(&self, module_id: ModuleId, source_code: String) -> Result<String, ModuleError> {
        #[cfg(feature = "mqc")]
        if let Some(source) = self.precompiled_sources.get(&module_id) {
            return Ok(source.to_string());
        }
        let name = self.module_key(module_id);
        match name.as_ref() {
            Module::TOP_LEVEL_MODULE => Ok(source_code),
            Module::BUILTIN_MODULE => Ok(BUILTIN_FILE.to_string()),
            module_name => {
                if let Some(cached) = self.source_cache.get(&module_id) {
                    return Ok(cached.clone());
                }
                self.resolve(module_name)
            }
        }
    }

    /// Returns the display filename for a module (e.g. `"builtin.mq"`, `"csv.mq"`, `""` for top-level).
    #[cold]
    pub fn module_file_name(&self, module_id: ModuleId) -> String {
        let name = self.module_name(module_id);
        match name.as_ref() {
            Module::TOP_LEVEL_MODULE => String::new(),
            other => get_module_name(other).to_string(),
        }
    }

    fn parse_program(code: &str, module_id: ModuleId, token_arena: TokenArena) -> Result<Program, ModuleError> {
        let tokens = Lexer::new(lexer::Options::default()).tokenize(code, module_id)?;
        let mut token_arena = {
            #[cfg(not(feature = "sync"))]
            {
                token_arena.borrow_mut()
            }

            #[cfg(feature = "sync")]
            {
                token_arena.write().unwrap()
            }
        };

        let program = Parser::new(tokens.iter(), &mut token_arena, module_id).parse()?;

        Ok(program)
    }
}

#[cfg(feature = "http-import-ureq")]
impl ModuleLoader<DefaultModuleResolver> {
    /// Replaces the HTTP resolver's domain allowlist.
    pub fn set_http_allowed_domains(&mut self, domains: Vec<String>) {
        self.resolver.set_allowed_domains(domains);
    }

    /// Enables or disables HTTP module imports outright, independent of the domain allowlist.
    pub fn set_http_import_enabled(&mut self, enabled: bool) {
        self.resolver.set_http_import_enabled(enabled);
    }

    /// Clears all locally-cached HTTP module files.
    ///
    /// Call this once before processing to force a re-fetch of all cached modules.
    pub fn clear_http_cache(&self) -> Result<(), error::ModuleError> {
        self.resolver.clear_http_cache()
    }

    /// Clears all HTTP module cache including versioned modules and lock files.
    pub fn clear_http_cache_all(&self) -> Result<(), error::ModuleError> {
        self.resolver.clear_http_cache_all()
    }

    /// Enables or disables the `mq.lock` integrity check/update for HTTP imports.
    pub fn set_lockfile_enabled(&mut self, enabled: bool) {
        self.resolver.set_lockfile_enabled(enabled);
    }

    /// When `true`, a URL with no existing `mq.lock` entry is a hard error instead of being
    /// recorded as a new entry.
    pub fn set_lockfile_frozen(&mut self, frozen: bool) {
        self.resolver.set_lockfile_frozen(frozen);
    }

    /// Sets the path used for `mq.lock`.
    pub fn set_lockfile_path(&mut self, path: std::path::PathBuf) {
        self.resolver.set_lockfile_path(path);
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        Range, Shared, SharedCell, Token, TokenKind,
        ast::node::{self as ast, IdentWithToken, Param},
        module::resolver::DefaultModuleResolver,
        token_alloc,
    };
    use rstest::{fixture, rstest};
    use smallvec::smallvec;
    use thin_vec::{ThinVec, thin_vec};

    use super::{Module, ModuleError, ModuleLoader};

    #[fixture]
    fn token_arena() -> Shared<SharedCell<crate::arena::Arena<Token>>> {
        Shared::new(SharedCell::new(crate::arena::Arena::new(10)))
    }

    /// Arena that mirrors the engine's initial state: one dummy EOF token at index 0.
    /// Required to exercise the "pristine" cache path in `load_builtin`.
    #[fixture]
    fn pristine_token_arena() -> Shared<SharedCell<crate::arena::Arena<Token>>> {
        let arena = Shared::new(SharedCell::new(crate::arena::Arena::new(2048)));
        token_alloc(
            &arena,
            Token {
                kind: TokenKind::Eof,
                range: Range::default(),
                module_id: Module::TOP_LEVEL_MODULE_ID,
            },
        );
        arena
    }

    #[rstest]
    #[case::load1("test".to_string(), Err(ModuleError::InvalidModule))]
    #[case::load2("let test = \"value\"".to_string(), Ok(Module{
        name: "test".to_string(),
        functions: ThinVec::new(),
        modules: ThinVec::new(),
        vars: thin_vec![
            Shared::new(ast::Node{token_id: 0.into(), expr: ast::Expr::Let(
                ast::Pattern::Ident(IdentWithToken::new_with_token("test", Some(1.into()))),
                Shared::new(ast::Node{token_id: 3.into(), expr: ast::Expr::Literal(ast::Literal::String("value".into()))})
            )})],
    }))]
    #[case::load3("def test(): 1;".to_string(), Ok(Module{
        name: "test".to_string(),
        modules: ThinVec::new(),
        functions: thin_vec![
            Shared::new(ast::Node{token_id: 0.into(), expr: ast::Expr::Def(
            IdentWithToken::new_with_token("test", Some(3.into())),
            ThinVec::new(),
            thin_vec![
                Shared::new(ast::Node{token_id: 2.into(), expr: ast::Expr::Literal(ast::Literal::Number(1.into()))})
            ]
            )})],
        vars: ThinVec::new(),
    }))]
    #[case::load4("def test(a, b): add(a, b);".to_string(), Ok(Module{
        name: "test".to_string(),
        modules: ThinVec::new(),
        functions: thin_vec![
            Shared::new(ast::Node{token_id: 0.into(), expr: ast::Expr::Def(
                IdentWithToken::new_with_token("test", Some(7.into())),
                thin_vec![
                    Param::new(IdentWithToken::new_with_token("a", Some(1.into()))),
                    Param::new(IdentWithToken::new_with_token("b", Some(2.into()))),
                ],
                thin_vec![
                    Shared::new(ast::Node{token_id: 6.into(), expr: ast::Expr::Call(
                    IdentWithToken::new_with_token("add", Some(6.into())),
                    smallvec![
                        Shared::new(ast::Node{token_id: 4.into(),
                            expr:
                                ast::Expr::Ident(IdentWithToken::new_with_token("a", Some(4.into())))
                                }),
                        Shared::new(ast::Node{token_id: 5.into(),
                            expr:
                                ast::Expr::Ident(IdentWithToken::new_with_token("b", Some(5.into())))
                            })
                    ],
                )})]
            )})],
        vars: ThinVec::new(),
    }))]
    fn test_load(
        token_arena: Shared<SharedCell<crate::arena::Arena<Token>>>,
        #[case] program: String,
        #[case] expected: Result<Module, ModuleError>,
    ) {
        assert_eq!(
            ModuleLoader::new(DefaultModuleResolver::default()).load("test", &program, token_arena),
            expected
        );
    }

    #[rstest]
    #[case::load_standard_csv("csv", Ok(Module {
        name: "csv".to_string(),
        functions: ThinVec::new(),
        modules: ThinVec::new(), // Assuming the csv.mq only contains definitions or is empty for this test
        vars: ThinVec::new(),
    }))]
    fn test_load_standard_module(
        token_arena: Shared<SharedCell<crate::arena::Arena<Token>>>,
        #[case] module_name: &str,
        #[case] expected: Result<Module, ModuleError>,
    ) {
        let mut loader = ModuleLoader::new(DefaultModuleResolver::default());
        let result = loader.load_from_file(module_name, token_arena.clone());
        // Only check that loading does not return NotFound error and returns Some(Module)
        match expected {
            Ok(_) => {
                assert!(result.is_ok(), "Expected Ok, got {:?}", result);
                assert_eq!(result.unwrap().name, module_name);
            }
            Err(ref e) => {
                assert_eq!(result.unwrap_err(), *e);
            }
        }
    }

    #[test]
    fn test_standard_modules_contains_csv() {
        assert!(super::STANDARD_MODULES.contains_key("csv"));
        let csv_content = super::STANDARD_MODULES.get("csv").unwrap()();
        assert!(csv_content.contains("")); // Just check it's a string, optionally check for expected content
    }

    #[test]
    fn test_standard_modules_contains_md() {
        assert!(super::STANDARD_MODULES.contains_key("md"));
        let md_content = super::STANDARD_MODULES.get("md").unwrap()();
        assert!(md_content.contains("def doc("));
    }

    #[test]
    fn test_load_builtin_idempotent() {
        let token_arena = token_arena();
        let mut loader = ModuleLoader::new(DefaultModuleResolver::default());
        assert!(loader.load_builtin(Shared::clone(&token_arena)).is_ok());
        // Second call on the same loader must return AlreadyLoaded, not corrupt state.
        assert!(matches!(
            loader.load_builtin(Shared::clone(&token_arena)),
            Err(ModuleError::AlreadyLoaded(_))
        ));
    }

    #[test]
    fn test_load_builtin_reuses_ast_for_the_same_token_arena() {
        let token_arena = token_arena();
        let mut loader = ModuleLoader::new(DefaultModuleResolver::default());
        let original = loader.load_builtin(Shared::clone(&token_arena)).unwrap();
        #[cfg(not(feature = "sync"))]
        let token_count = token_arena.borrow().len();
        #[cfg(feature = "sync")]
        let token_count = token_arena.read().unwrap().len();

        let mut reused_loader = loader.with_same_resolver();
        let reused = reused_loader.load_builtin(Shared::clone(&token_arena)).unwrap();

        #[cfg(not(feature = "sync"))]
        assert_eq!(token_arena.borrow().len(), token_count);
        #[cfg(feature = "sync")]
        assert_eq!(token_arena.read().unwrap().len(), token_count);
        assert_eq!(reused, original);
    }

    #[test]
    fn test_load_builtin_non_pristine_falls_back_to_parse() {
        // Load another module first so the arenas are no longer in their initial state.
        let token_arena = token_arena();
        let mut loader = ModuleLoader::new(DefaultModuleResolver::default());
        loader
            .load("other", "def dummy(): 1;", Shared::clone(&token_arena))
            .expect("should load other module");

        // load_builtin must still succeed even though the arenas are non-pristine.
        let result = loader.load_builtin(Shared::clone(&token_arena));
        assert!(result.is_ok(), "load_builtin failed on non-pristine state: {result:?}");

        let module = result.unwrap();
        assert_eq!(module.name, Module::BUILTIN_MODULE);
    }

    /// Token arena size must be the same whether the builtin module was loaded from a fresh
    /// parse or replayed from the thread-local cache.
    #[rstest]
    fn test_load_builtin_cache_arena_size_consistent(
        pristine_token_arena: Shared<SharedCell<crate::arena::Arena<Token>>>,
    ) {
        let arena1 = pristine_token_arena;
        let mut loader1 = ModuleLoader::new(DefaultModuleResolver::default());
        loader1.load_builtin(Shared::clone(&arena1)).unwrap();
        #[cfg(not(feature = "sync"))]
        let size1 = arena1.borrow().len();
        #[cfg(feature = "sync")]
        let size1 = arena1.read().unwrap().len();

        let arena2 = Shared::new(SharedCell::new(crate::arena::Arena::new(2048)));
        token_alloc(
            &arena2,
            Token {
                kind: TokenKind::Eof,
                range: Range::default(),
                module_id: Module::TOP_LEVEL_MODULE_ID,
            },
        );
        let mut loader2 = ModuleLoader::new(DefaultModuleResolver::default());
        loader2.load_builtin(Shared::clone(&arena2)).unwrap();
        #[cfg(not(feature = "sync"))]
        let size2 = arena2.borrow().len();
        #[cfg(feature = "sync")]
        let size2 = arena2.read().unwrap().len();

        assert_eq!(size1, size2, "arena size must match between cache and fresh parse");
        assert!(size1 > 1, "builtin tokens must be added to the arena");
    }

    /// An arena whose only token differs from the cached first token must keep that token.
    #[rstest]
    fn test_load_builtin_cache_skipped_when_first_token_differs(
        pristine_token_arena: Shared<SharedCell<crate::arena::Arena<Token>>>,
    ) {
        let mut loader1 = ModuleLoader::new(DefaultModuleResolver::default());
        loader1.load_builtin(pristine_token_arena).unwrap();

        let custom = Token {
            kind: TokenKind::Eof,
            range: Range {
                start: crate::Position { line: 7, column: 3 },
                end: crate::Position { line: 7, column: 3 },
            },
            module_id: Module::TOP_LEVEL_MODULE_ID,
        };
        let arena = Shared::new(SharedCell::new(crate::arena::Arena::new(2048)));
        token_alloc(&arena, custom.clone());
        let mut loader2 = ModuleLoader::new(DefaultModuleResolver::default());
        loader2.load_builtin(Shared::clone(&arena)).unwrap();

        #[cfg(not(feature = "sync"))]
        let arena = arena.borrow();
        #[cfg(feature = "sync")]
        let arena = arena.read().unwrap();
        assert_eq!(arena.iter().next(), Some(&custom));
        assert!(arena.len() > 1, "builtin tokens must be added to the arena");
    }

    /// The module returned from cache must have the same function/var counts as a fresh parse.
    #[rstest]
    fn test_load_builtin_cache_module_counts_consistent(
        pristine_token_arena: Shared<SharedCell<crate::arena::Arena<Token>>>,
    ) {
        let mut loader1 = ModuleLoader::new(DefaultModuleResolver::default());
        let module1 = loader1.load_builtin(pristine_token_arena).unwrap();

        let arena2 = Shared::new(SharedCell::new(crate::arena::Arena::new(2048)));
        token_alloc(
            &arena2,
            Token {
                kind: TokenKind::Eof,
                range: Range::default(),
                module_id: Module::TOP_LEVEL_MODULE_ID,
            },
        );
        let mut loader2 = ModuleLoader::new(DefaultModuleResolver::default());
        let module2 = loader2.load_builtin(arena2).unwrap();

        assert_eq!(module1.name, module2.name);
        assert_eq!(module1.functions.len(), module2.functions.len());
        assert_eq!(module1.vars.len(), module2.vars.len());
        assert_eq!(module1.modules.len(), module2.modules.len());
    }

    #[rstest]
    fn test_module_ids_are_shared_with_derived_loaders(
        pristine_token_arena: Shared<SharedCell<crate::arena::Arena<Token>>>,
    ) {
        let parent = ModuleLoader::new(DefaultModuleResolver::default());
        let mut first = parent.with_same_resolver();
        let mut second = parent.with_same_resolver();

        // Loaded in a different order in each derived loader.
        first
            .load("a", "def f(): 1;", Shared::clone(&pristine_token_arena))
            .unwrap();
        first
            .load("b", "def f(): 1;", Shared::clone(&pristine_token_arena))
            .unwrap();
        second
            .load("b", "def f(): 1;", Shared::clone(&pristine_token_arena))
            .unwrap();
        second
            .load("a", "def f(): 1;", Shared::clone(&pristine_token_arena))
            .unwrap();

        let a = first.module_id_of("a");
        let b = first.module_id_of("b");
        assert_ne!(a, b);
        assert_eq!(second.module_id_of("a"), a);
        assert_eq!(second.module_id_of("b"), b);
        assert_eq!(parent.module_name(a), "a");
        assert_eq!(parent.module_name(b), "b");
    }

    #[rstest]
    fn test_failed_load_still_registers_module_name(
        pristine_token_arena: Shared<SharedCell<crate::arena::Arena<Token>>>,
    ) {
        let parent = ModuleLoader::new(DefaultModuleResolver::default());
        let mut child = parent.with_same_resolver();

        assert!(child.load("broken", "def f(:", pristine_token_arena).is_err());

        let id = child.peek_module_id_of("broken");
        assert_eq!(parent.module_name(id), "broken");
        assert_eq!(parent.module_file_name(id), "broken.mq");
    }

    /// After load_builtin, the builtin module must be registered at loaded_modules index 1
    /// (TOP_LEVEL_MODULE is always 0).
    #[rstest]
    fn test_load_builtin_module_registered_at_id_one(
        pristine_token_arena: Shared<SharedCell<crate::arena::Arena<Token>>>,
    ) {
        let mut loader = ModuleLoader::new(DefaultModuleResolver::default());
        loader.load_builtin(pristine_token_arena).unwrap();

        assert_eq!(loader.loaded_modules.len(), 2);
        assert!(loader.is_loaded(Module::BUILTIN_MODULE));
    }

    /// All tokens injected from cache must carry module_id == 1 (BUILTIN_MODULE_ID),
    /// so that error diagnostics resolve to the builtin source file rather than garbage.
    #[rstest]
    fn test_load_builtin_cache_tokens_have_builtin_module_id(
        pristine_token_arena: Shared<SharedCell<crate::arena::Arena<Token>>>,
    ) {
        let mut loader1 = ModuleLoader::new(DefaultModuleResolver::default());
        loader1.load_builtin(pristine_token_arena).unwrap();

        // Second pristine load: this is the cache-hit path.
        let arena2 = Shared::new(SharedCell::new(crate::arena::Arena::new(2048)));
        token_alloc(
            &arena2,
            Token {
                kind: TokenKind::Eof,
                range: Range::default(),
                module_id: Module::TOP_LEVEL_MODULE_ID,
            },
        );
        let mut loader2 = ModuleLoader::new(DefaultModuleResolver::default());
        loader2.load_builtin(Shared::clone(&arena2)).unwrap();

        let builtin_module_id: crate::ModuleId = 1.into();
        #[cfg(not(feature = "sync"))]
        let arena = arena2.borrow();
        #[cfg(feature = "sync")]
        let arena = arena2.read().unwrap();
        for token in arena.iter().skip(1) {
            assert_eq!(
                token.module_id, builtin_module_id,
                "cached builtin token must have BUILTIN_MODULE_ID"
            );
        }
    }

    #[cfg(feature = "http-import")]
    #[rstest]
    #[case("https://example.com/foo.mq")]
    #[case("http://example.com/foo.mq")]
    #[case("github.com/alice/mymod")]
    fn test_resolve_http_blocked_inside_module(#[case] url: &str) {
        let mut loader = ModuleLoader::new(DefaultModuleResolver::new(vec![]));
        loader.push_http_boundary();
        assert!(matches!(loader.resolve(url), Err(ModuleError::HttpImportNotAllowed(_))));
    }

    #[cfg(feature = "http-import")]
    #[rstest]
    #[case("csv")]
    #[case("local_module")]
    fn test_resolve_non_http_not_blocked_inside_module(#[case] name: &str) {
        let mut loader = ModuleLoader::new(DefaultModuleResolver::new(vec![]));
        loader.push_http_boundary();
        assert!(!matches!(
            loader.resolve(name),
            Err(ModuleError::HttpImportNotAllowed(_))
        ));
    }

    #[cfg(feature = "http-import")]
    #[rstest]
    #[case("https://example.com/foo.mq")]
    #[case("github.com/alice/mod")]
    fn test_pop_http_boundary_restores_access(#[case] url: &str) {
        let mut loader = ModuleLoader::new(DefaultModuleResolver::new(vec![]));
        loader.push_http_boundary();
        assert!(matches!(loader.resolve(url), Err(ModuleError::HttpImportNotAllowed(_))));
        loader.pop_http_boundary();
        assert!(!matches!(
            loader.resolve(url),
            Err(ModuleError::HttpImportNotAllowed(_))
        ));
    }

    #[cfg(feature = "http-import")]
    #[rstest]
    #[case("github.com/alice/mod", 2)]
    #[case("https://example.com/foo.mq", 3)]
    fn test_nested_boundaries_block_until_all_popped(#[case] url: &str, #[case] depth: usize) {
        let mut loader = ModuleLoader::new(DefaultModuleResolver::new(vec![]));
        for _ in 0..depth {
            loader.push_http_boundary();
        }
        assert!(matches!(loader.resolve(url), Err(ModuleError::HttpImportNotAllowed(_))));
        for _ in 0..depth - 1 {
            loader.pop_http_boundary();
            assert!(matches!(loader.resolve(url), Err(ModuleError::HttpImportNotAllowed(_))));
        }
        loader.pop_http_boundary();
        assert!(!matches!(
            loader.resolve(url),
            Err(ModuleError::HttpImportNotAllowed(_))
        ));
    }

    #[cfg(feature = "http-import")]
    #[rstest]
    #[case("https://example.com/foo.mq")]
    fn test_pop_at_zero_does_not_underflow(#[case] url: &str) {
        let mut loader = ModuleLoader::new(DefaultModuleResolver::new(vec![]));
        loader.pop_http_boundary();
        assert!(!matches!(
            loader.resolve(url),
            Err(ModuleError::HttpImportNotAllowed(_))
        ));
    }
}
