use std::{ops::Range, sync::LazyLock};

use rustc_hash::{FxHashMap, FxHashSet};
use thin_vec::ThinVec;

use super::{BUILTIN_FILE, Module, ModuleError, ModuleLoader};
use crate::{
    Ident, ModuleResolver, Position, Program, Shared, SharedCell, TokenArena,
    ast::node::Node,
    lexer::{self, Lexer},
    root_token_arena,
};

/// Where one `def` of `builtin.mq` is.
pub(crate) struct DefinitionSpan {
    pub(crate) name: &'static str,
    /// The bytes of the `def`, up to the next one.
    range: Range<usize>,
    line: u32,
}

pub(crate) const BUILTIN_DEFINITIONS: &[DefinitionSpan] = mq_macros::definition_spans!(DefinitionSpan, "builtin.mq");

static BUILTIN_DEFINITIONS_BY_NAME: LazyLock<FxHashMap<Ident, &DefinitionSpan>> = LazyLock::new(|| {
    BUILTIN_DEFINITIONS
        .iter()
        .map(|span| (Ident::new(span.name), span))
        .collect()
});

/// The definitions of the builtin module parsed so far.
#[derive(Debug)]
pub(super) struct BuiltinStore {
    /// The arena holding the tokens of `definitions`.
    token_arena: TokenArena,
    definitions: FxHashMap<Ident, Shared<Node>>,
    /// Set when `definitions` is the whole module, so a missing name is not a builtin.
    complete: bool,
}

impl BuiltinStore {
    fn new(token_arena: TokenArena) -> Self {
        Self {
            token_arena,
            definitions: FxHashMap::default(),
            complete: false,
        }
    }
}

macro_rules! read {
    ($cell:expr) => {{
        #[cfg(not(feature = "sync"))]
        let guard = $cell.borrow();
        #[cfg(feature = "sync")]
        let guard = $cell.read().unwrap();
        guard
    }};
}

macro_rules! write {
    ($cell:expr) => {{
        #[cfg(not(feature = "sync"))]
        let guard = $cell.borrow_mut();
        #[cfg(feature = "sync")]
        let guard = $cell.write().unwrap();
        guard
    }};
}

impl<T: ModuleResolver> ModuleLoader<T> {
    /// Makes the builtin module available. Its functions are parsed when first asked for.
    pub(crate) fn load_builtin(&mut self, token_arena: TokenArena) -> Result<(), ModuleError> {
        // The builtin module outlives any one query, so its tokens stay in the engine's arena.
        let token_arena = root_token_arena(&token_arena);
        // Not `is_loaded`: a local `builtin.mq` goes by the same name.
        if self.builtin_loaded {
            return Err(ModuleError::AlreadyLoaded(Module::BUILTIN_MODULE.into()));
        }

        let module_id = self.module_id_of(Module::BUILTIN_MODULE);
        let is_reusable = self
            .builtins
            .as_ref()
            .is_some_and(|store| Shared::ptr_eq(&read!(store).token_arena, &token_arena));

        if !is_reusable {
            #[allow(unused_mut)]
            let mut store = BuiltinStore::new(token_arena.clone());

            #[cfg(feature = "custom-builtin")]
            if let Some(source) = &self.builtin_source {
                let program = Self::parse_program(source, module_id, token_arena)?;
                store.definitions = program
                    .iter()
                    .map(|node| match &node.expr {
                        crate::ast::node::Expr::Def(ident, _, _) => Ok((ident.name, Shared::clone(node))),
                        _ => Err(ModuleError::InvalidModule),
                    })
                    .collect::<Result<_, _>>()?;
                store.complete = true;
            }

            self.builtins = Some(Shared::new(SharedCell::new(store)));
        }

        self.loaded_modules.insert(module_id);
        self.builtin_loaded = true;
        Ok(())
    }

    /// The builtin function `name`, or `None` when the builtin module does not define it.
    pub(crate) fn builtin_function(&mut self, name: Ident) -> Result<Option<Shared<Node>>, ModuleError> {
        let Some(store) = self.builtins.as_ref().map(Shared::clone) else {
            return Ok(None);
        };

        let token_arena = {
            let store = read!(store);
            if let Some(node) = store.definitions.get(&name) {
                return Ok(Some(Shared::clone(node)));
            }
            if store.complete {
                return Ok(None);
            }
            Shared::clone(&store.token_arena)
        };
        let Some(&span) = BUILTIN_DEFINITIONS_BY_NAME.get(&name) else {
            return Ok(None);
        };

        let module_id = self.module_id_of(Module::BUILTIN_MODULE);
        let tokens = Lexer::new(lexer::Options::default()).tokenize_from(
            &BUILTIN_FILE[span.range.clone()],
            module_id,
            Position {
                line: span.line,
                column: 1,
            },
        )?;
        let program: Program = {
            let mut arena = write!(token_arena);
            crate::AstParser::new(tokens.iter(), &mut arena, module_id).parse()?
        };
        let node = program.into_iter().next();

        if let Some(node) = &node {
            write!(store).definitions.insert(name, Shared::clone(node));
        }
        Ok(node)
    }

    /// The builtin functions among `names`, or all of them, in the order they are defined.
    pub(crate) fn builtin_functions(&mut self, names: Option<&FxHashSet<Ident>>) -> Result<Program, ModuleError> {
        let Some(store) = self.builtins.as_ref().map(Shared::clone) else {
            return Ok(ThinVec::new());
        };
        let names = match names {
            Some(names) => names.iter().copied().collect::<Vec<_>>(),
            None if read!(store).complete => read!(store).definitions.keys().copied().collect(),
            None => BUILTIN_DEFINITIONS_BY_NAME.keys().copied().collect(),
        };

        let mut functions = Vec::with_capacity(names.len());
        for name in names {
            if let Some(node) = self.builtin_function(name)? {
                functions.push(node);
            }
        }

        let token_arena = Shared::clone(&read!(store).token_arena);
        let arena = read!(token_arena);
        functions.sort_unstable_by_key(|node| {
            let range = arena[node.token_id].range;
            (range.start.line, range.start.column)
        });
        Ok(functions.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::node as ast;
    use crate::{Arena, module::resolver::DefaultModuleResolver};

    fn loader() -> (ModuleLoader<DefaultModuleResolver>, TokenArena) {
        let token_arena = Shared::new(SharedCell::new(Arena::new(2048)));
        let mut loader = ModuleLoader::new(DefaultModuleResolver::default());
        loader.load_builtin(Shared::clone(&token_arena)).unwrap();
        (loader, token_arena)
    }

    fn token_count(token_arena: &TokenArena) -> usize {
        read!(token_arena).len()
    }

    #[test]
    fn test_parsing_one_by_one_matches_parsing_the_whole_file() {
        let (mut lazy, lazy_arena) = loader();
        let lazy_functions = lazy.builtin_functions(None).unwrap();

        let eager_arena = Shared::new(SharedCell::new(Arena::new(2048)));
        let eager = ModuleLoader::new(DefaultModuleResolver::default());
        let module_id = eager.module_id_of(Module::BUILTIN_MODULE);
        let eager_functions =
            ModuleLoader::<DefaultModuleResolver>::parse_program(BUILTIN_FILE, module_id, Shared::clone(&eager_arena))
                .unwrap();

        assert_eq!(lazy_functions.len(), eager_functions.len());
        for (lazy_node, eager_node) in lazy_functions.iter().zip(&eager_functions) {
            let (ast::Expr::Def(lazy_name, _, _), ast::Expr::Def(eager_name, _, _)) =
                (&lazy_node.expr, &eager_node.expr)
            else {
                panic!("builtin.mq has a top level that is not a def");
            };
            assert_eq!(lazy_name.name, eager_name.name);
            assert_eq!(lazy_node.to_code(), eager_node.to_code());
            let lazy_range = read!(lazy_arena)[lazy_node.token_id].range;
            let eager_range = read!(eager_arena)[eager_node.token_id].range;
            assert_eq!(lazy_range, eager_range, "{}", lazy_name.name);
        }
    }

    #[test]
    fn test_parses_only_what_is_asked_for_and_only_once() {
        let (mut loader, token_arena) = loader();
        assert_eq!(token_count(&token_arena), 0);

        let map = loader.builtin_function(Ident::new("map")).unwrap().unwrap();
        let parsed = token_count(&token_arena);
        assert!(parsed > 0);

        let mut derived = loader.with_same_resolver();
        derived.load_builtin(Shared::clone(&token_arena)).unwrap();
        let again = derived.builtin_function(Ident::new("map")).unwrap().unwrap();

        assert!(Shared::ptr_eq(&map, &again));
        assert_eq!(token_count(&token_arena), parsed);
    }

    #[test]
    fn test_unknown_name_is_not_a_builtin() {
        let (mut loader, _) = loader();
        assert!(
            loader
                .builtin_function(Ident::new("no_such_function"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn test_loading_twice_fails() {
        let (mut loader, token_arena) = loader();
        assert!(matches!(
            loader.load_builtin(token_arena),
            Err(ModuleError::AlreadyLoaded(_))
        ));
    }
}
