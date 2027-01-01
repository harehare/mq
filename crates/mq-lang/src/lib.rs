//! `mq-lang` provides a parser and evaluator for [mq](https://github.com/harehare/mq).
//!
//! ## Examples
//!
//! ```rust
//! use mq_lang::DefaultEngine;
//!
//! let mut engine = DefaultEngine::default();
//! engine.load_builtin_module();
//!
//! let input = mq_lang::parse_markdown_input("Hello,").unwrap();
//! let output = engine.eval(r#"add("world!")"#, input.into_iter()).unwrap();
//! assert_eq!(output.into_markdown_nodes()[0].value(), "Hello,world!");
//!
//! // Parse code into AST nodes
//! use mq_lang::{Arena, Shared, SharedCell};
//!
//! let token_arena = Shared::new(SharedCell::new(Arena::new(16)));
//! let program = mq_lang::parse("1 + 2", token_arena).unwrap();
//! assert_eq!(program.len(), 1);
//! ```
//!
//! ## Features
//!
//! - `ast-json`: Enables serialization and deserialization of the AST (Abstract Syntax Tree)
//!   to/from JSON format (`ast_to_json` / `ast_from_json`). Use `Engine::compile` and
//!   `Engine::eval_compiled` to execute programs constructed from deserialized ASTs.
//!   When this feature is enabled, `serde` and `serde_json` dependencies are included.
#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(test, allow(clippy::disallowed_methods))]

mod engine;
mod error;
mod io;
mod module;
#[cfg(feature = "mqc")]
pub mod mqc;
mod runtime;
pub mod suggest;
mod tarn;
#[doc(hidden)]
pub mod text_diff;
#[cfg(feature = "vm-profile")]
pub mod vm_profile;

use lexer::Lexer;
use mq_syntax::{arena, ident, number, range, selector};
use mq_syntax::{ast, lexer};

pub use ast::Program;
pub use ast::constants::identifiers::IMPLICIT_FN_ARG;
pub use ast::node::BinaryOp as AstBinaryOp;
pub use ast::node::Expr as AstExpr;
pub use ast::node::IdentWithToken;
pub use ast::node::Literal as AstLiteral;
pub use ast::node::Node as AstNode;
pub use ast::node::Params as AstParams;
pub use ast::node::Pattern as AstPattern;
pub use ast::node::UnaryOp as AstUnaryOp;
pub use ast::parser::Parser as AstParser;
#[cfg(feature = "ast-json")]
pub use ast::{ast_from_json, ast_to_json};
pub use engine::{CompiledProgram, DefineValueError, Engine, Session};
pub use error::Error;
#[cfg(feature = "mock-io")]
pub use io::MemIo;
pub use io::{
    DEFAULT_MAX_READ_SIZE, EnvAccess, HttpResponse, Io, IoError, IoReader, NativeIo, NetAccess, PathAccess,
    SandboxedIo, StdStream,
};
pub use lexer::Options as LexerOptions;
pub use lexer::token::{StringSegment, Token, TokenKind};
pub use lexer::{BOOLEAN_LITERALS, KEYWORDS};
#[cfg(feature = "http-import")]
pub use module::resolver::http_import;
#[cfg(feature = "http-import-ureq")]
pub use module::resolver::http_resolver::UreqFetcher;
#[cfg(feature = "http-import")]
pub use module::resolver::http_resolver::{HttpFetcher, HttpModuleResolver};
#[cfg(feature = "http-import")]
pub use module::resolver::lockfile::{LOCKFILE_NAME, LockCheck, ModuleLock, compute_hash};
#[cfg(feature = "http-import")]
pub use module::resolver::ssrf;
pub use module::{
    BUILTIN_FILE as BUILTIN_MODULE_FILE, Module, ModuleId, ModuleLoader, STANDARD_MODULES, error::ModuleError,
    resolver::DefaultModuleResolver, resolver::ModuleResolver,
};
pub use mq_syntax::Diagnostic;
pub use mq_syntax::Ident;
pub use mq_syntax::diagnostic;
pub use mq_syntax::{Arena, ArenaId, Shared, SharedCell};
#[cfg(feature = "mqc")]
pub use mqc::{Mqc, MqcDependency, MqcError};
pub use range::{Position, Range};
pub use runtime::builtin::{BUILTIN_FUNCTION_NAMES, INTERNAL_FUNCTION_NAMES};
pub use runtime::dict::{AsDictKey, DictIntoIter, DictIter, DictIterMut, DictKey};
pub use runtime::host::{HostFnResult, HostFunction, HostFunctionError, HostFunctions, IntoHostFunction, ValueAdapter};
pub use runtime::runtime_value::{DictMap, FromValueError, RuntimeValue, RuntimeValues, from_value};
pub use selector::{AttrKind, SELECTOR_NAMES, Selector};
#[cfg(feature = "debug-trace")]
pub use tarn::{BytecodeChunk, BytecodeDump, BytecodeInstruction, BytecodeLocation, BytecodePhase};

/// An [`Engine`] using the default module resolver.
pub type DefaultEngine = Engine<DefaultModuleResolver>;
/// A [`ModuleLoader`] using the default module resolver.
pub type DefaultModuleLoader = ModuleLoader<DefaultModuleResolver>;
pub use suggest::{suggest_name, suggest_selector};

#[cfg(feature = "debugger")]
pub use runtime::debugger::{
    Breakpoint, DebugContext, Debugger, DebuggerAction, DebuggerCommand, DebuggerHandler, Source,
};

use crate::ast::TokenId;

/// The result of evaluating a query.
pub type MqResult = Result<RuntimeValues, Box<Error>>;

pub(crate) use mq_syntax::TokenArena;

/// Parses `code` into an AST program, allocating tokens in `token_arena`.
pub fn parse(code: &str, token_arena: TokenArena) -> Result<Program, Box<error::Error>> {
    parse_in_module(code, token_arena, Module::TOP_LEVEL_MODULE_ID)
        .map_err(|e| Box::new(error::Error::from_error(code, e, DefaultModuleLoader::default())))
}

/// Parses `prelude` and `code` separately and joins them, so diagnostics only ever
/// point into `code`.
pub(crate) fn parse_with_prelude(
    prelude: &str,
    code: &str,
    token_arena: TokenArena,
) -> Result<Program, Box<error::Error>> {
    if prelude.is_empty() {
        return parse(code, token_arena);
    }
    let mut program = parse(prelude, Shared::clone(&token_arena))?;
    program.extend(parse(code, token_arena)?);
    Ok(program)
}

/// Parses `code` as the source of `module_id`.
pub(crate) fn parse_in_module(
    code: &str,
    token_arena: TokenArena,
    module_id: ModuleId,
) -> Result<Program, error::InnerError> {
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

    Ok(AstParser::new(tokens.iter(), &mut token_arena, module_id).parse()?)
}

/// Parses an MDX string and returns an iterator over `Value` nodes.
pub fn parse_mdx_input(input: &str) -> miette::Result<Vec<RuntimeValue>> {
    parse_mdx_input_with(input, mq_markdown::ParseOptions::default())
}

/// Parses an MDX string with the given options and returns an iterator over `Value` nodes.
pub fn parse_mdx_input_with(input: &str, options: mq_markdown::ParseOptions) -> miette::Result<Vec<RuntimeValue>> {
    let mut values = Vec::new();
    mq_markdown::Markdown::for_each_mdx_node(input, options, |node| values.push(node.into()))?;
    values.shrink_to_fit();
    Ok(values)
}

#[cfg(feature = "html-to-markdown")]
fn node_values(nodes: Vec<mq_markdown::Node>) -> Vec<RuntimeValue> {
    let mut values: Vec<RuntimeValue> = nodes.into_iter().map(RuntimeValue::from).collect();
    // `collect` reuses the allocation of the nodes, which are four times larger.
    values.shrink_to_fit();
    values
}

/// Parses an HTML string, converting it to Markdown nodes.
#[cfg(feature = "html-to-markdown")]
pub fn parse_html_input(input: &str) -> miette::Result<Vec<RuntimeValue>> {
    let html = mq_markdown::Markdown::from_html_str(input)?;
    Ok(node_values(html.nodes))
}

/// Parses an HTML string with the given conversion options, converting it to Markdown nodes.
#[cfg(feature = "html-to-markdown")]
pub fn parse_html_input_with_options(
    input: &str,
    options: mq_markdown::ConversionOptions,
) -> miette::Result<Vec<RuntimeValue>> {
    let html = mq_markdown::Markdown::from_html_str_with_options(input, options)?;
    Ok(node_values(html.nodes))
}

/// Parses a Markdown string and returns an iterator over `Value` nodes.
pub fn parse_markdown_input(input: &str) -> miette::Result<Vec<RuntimeValue>> {
    parse_markdown_input_with(input, mq_markdown::ParseOptions::default())
}

/// Parses a Markdown string with the given options and returns an iterator over `Value` nodes.
pub fn parse_markdown_input_with(input: &str, options: mq_markdown::ParseOptions) -> miette::Result<Vec<RuntimeValue>> {
    let mut values = Vec::new();
    mq_markdown::Markdown::for_each_node(input, options, |node| values.push(node.into()))?;
    values.shrink_to_fit();
    Ok(values)
}

/// Parses a plain text string and returns an iterator over `Value` node.
pub fn parse_text_input(input: &str) -> miette::Result<Vec<RuntimeValue>> {
    Ok(input.lines().map(|line| line.to_string().into()).collect())
}

/// Returns whether `name` is a function implemented natively by mq (e.g. `len`, `upcase`).
///
/// Functions written in mq itself, such as those in the builtin module, are not included.
///
/// ```rust
/// assert!(mq_lang::is_builtin_function("len"));
/// assert!(!mq_lang::is_builtin_function("my_function"));
/// ```
pub fn is_builtin_function(name: &str) -> bool {
    use ast::constants::builtins::{NEXT, SEND};
    name == NEXT || name == SEND || runtime::builtin::get_builtin_functions(&Ident::new(name)).is_some()
}

/// Returns whether `name` is a function of the builtin module, which is written in mq (e.g. `map`).
///
/// ```rust
/// assert!(mq_lang::is_builtin_module_function("map"));
/// assert!(!mq_lang::is_builtin_module_function("len"));
/// ```
pub fn is_builtin_module_function(name: &str) -> bool {
    tarn::compiler::is_soft_builtin(name)
}

/// Returns whether a call of the native builtin `name` with `num_args` arguments takes the piped
/// value as one more argument, or `None` when `name` is no native builtin.
///
/// ```rust
/// assert_eq!(mq_lang::builtin_takes_piped_input("split", 1), Some(true));
/// assert_eq!(mq_lang::builtin_takes_piped_input("range", 1), Some(false));
/// ```
pub fn builtin_takes_piped_input(name: &str, num_args: usize) -> Option<bool> {
    let num_args = u8::try_from(num_args).ok()?;
    runtime::builtin::get_builtin_functions(&Ident::new(name)).map(|f| f.num_params.is_missing_one_params(num_args))
}

/// Returns whether `name` lexes as a single identifier, so keywords, literals and operators are rejected.
///
/// ```rust
/// assert!(mq_lang::is_valid_ident("my_function"));
/// assert!(!mq_lang::is_valid_ident("def"));
/// assert!(!mq_lang::is_valid_ident("a-b"));
/// assert!(!mq_lang::is_valid_ident(" a "));
/// assert!(!mq_lang::is_valid_ident("a#comment"));
/// ```
pub fn is_valid_ident(name: &str) -> bool {
    Lexer::new(lexer::Options::default())
        .tokenize(name, Module::TOP_LEVEL_MODULE_ID)
        .is_ok_and(
            // The text must equal `name` so skipped whitespace, comments and a BOM are rejected.
            |tokens| {
                matches!(tokens.as_slice(), [token] | [token, _]
                    if matches!(&token.kind, TokenKind::Ident(ident) if ident.as_str() == name))
            },
        )
}

/// Returns a vector containing a single `Value` representing an empty input.
pub fn null_input() -> Vec<RuntimeValue> {
    vec!["".to_string().into()]
}

/// Parses a raw input string and returns a vector containing a single `Value` node.
pub fn raw_input(input: &str) -> Vec<RuntimeValue> {
    vec![input.to_string().into()]
}

/// Returns a vector containing a single `RuntimeValue::Bytes` for raw binary input.
pub fn bytes_input(bytes: &[u8]) -> Vec<RuntimeValue> {
    vec![RuntimeValue::Bytes(Shared::new(bytes.to_vec()))]
}

#[inline(always)]
pub(crate) fn token_alloc(arena: &TokenArena, token: Token) -> TokenId {
    #[cfg(not(feature = "sync"))]
    {
        arena.borrow_mut().alloc(token)
    }

    #[cfg(feature = "sync")]
    {
        arena.write().unwrap().alloc(token)
    }
}

/// Applies `f` to the token `token_id` resolves to, without cloning it. A token that is gone,
/// e.g. from an `eval` arena that was dropped, resolves to an EOF token at the start of the
/// top-level query.
#[inline(always)]
pub(crate) fn with_token<R>(arena: &TokenArena, token_id: TokenId, f: impl FnOnce(&Token) -> R) -> R {
    #[cfg(not(feature = "sync"))]
    let arena = arena.borrow();
    #[cfg(feature = "sync")]
    let arena = arena.read().unwrap();

    arena.with(token_id, |token| match token {
        Some(token) => f(token),
        None => f(&Token {
            range: Range::default(),
            kind: TokenKind::Eof,
            module_id: Module::TOP_LEVEL_MODULE_ID,
        }),
    })
}

/// The range and module of the token `token_id` resolves to.
pub(crate) fn token_location(arena: &TokenArena, token_id: TokenId) -> (Range, ModuleId) {
    with_token(arena, token_id, |token| (token.range, token.module_id))
}

/// An owned copy of the token `token_id` resolves to. Prefer [`with_token`] unless the token
/// has to outlive the arena borrow, as in error values.
pub(crate) fn get_token(arena: &TokenArena, token_id: TokenId) -> Token {
    with_token(arena, token_id, Token::clone)
}

/// The arena `arena` is layered on, or `arena` itself.
pub(crate) fn root_token_arena(arena: &TokenArena) -> TokenArena {
    #[cfg(not(feature = "sync"))]
    let parent = arena.borrow().parent().cloned();
    #[cfg(feature = "sync")]
    let parent = arena.read().unwrap().parent().cloned();

    parent.unwrap_or_else(|| Shared::clone(arena))
}

/// A token arena layered on `parent`, freed with its last reference.
pub(crate) fn layered_token_arena(parent: &TokenArena) -> TokenArena {
    Shared::new(SharedCell::new(Arena::layered(Shared::clone(parent))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_eval_basic() {
        let code = "add(\"world!\")";
        let input = mq_markdown::Markdown::from_markdown_str("Hello,").unwrap();
        let mut engine = DefaultEngine::default();

        assert_eq!(
            engine
                .eval(
                    code,
                    input
                        .nodes
                        .into_iter()
                        .map(RuntimeValue::from)
                        .collect::<Vec<_>>()
                        .into_iter()
                )
                .unwrap(),
            vec![RuntimeValue::Markdown(
                Shared::new(mq_markdown::Node::Text(mq_markdown::Text {
                    value: "Hello,world!".to_string(),
                    position: None,
                    escaped: false
                },)),
                None
            )]
            .into()
        );
    }

    #[test]
    fn test_parse_error_syntax() {
        let code = "add(1,";
        let token_arena = Shared::new(SharedCell::new(Arena::new(10)));
        let result = parse(code, token_arena);

        assert!(result.is_err());
    }

    #[test]
    fn test_parse_error_lexer() {
        let code = "add(1, `unclosed string)";
        let token_arena = Shared::new(SharedCell::new(Arena::new(10)));
        let result = parse(code, token_arena);

        assert!(result.is_err());
    }

    #[test]
    fn test_parse_markdown_input() {
        let input = "# Heading\n\nSome text.";
        let result = parse_markdown_input(input);
        assert!(result.is_ok());
        let values: Vec<RuntimeValue> = result.unwrap();
        assert!(!values.is_empty());
    }

    #[test]
    fn test_parse_mdx_input() {
        let input = "# Heading\n\nSome text.";
        let result = parse_mdx_input(input);
        assert!(result.is_ok());
        let values: Vec<RuntimeValue> = result.unwrap();
        assert!(!values.is_empty());
    }

    #[test]
    fn test_parse_text_input() {
        let input = "line1\nline2\nline3";
        let result = parse_text_input(input);
        assert!(result.is_ok());
        let values: Vec<RuntimeValue> = result.unwrap();
        assert_eq!(values.len(), 3);
    }

    #[cfg(feature = "html-to-markdown")]
    #[test]
    fn test_parse_html_input() {
        let input = "<h1>Heading</h1><p>Some text.</p>";
        let result = parse_html_input(input);
        assert!(result.is_ok());
        let values: Vec<RuntimeValue> = result.unwrap();
        assert!(!values.is_empty());
    }

    #[cfg(feature = "html-to-markdown")]
    #[test]
    fn test_parse_html_input_with_options() {
        let input = r#"<html>
      <head>
        <title>Title</title>
        <meta name="description" content="This is a test meta description.">
        <script>let foo = 'bar'</script>
      </head>
      <body>
        <p>Some text.</p>
      </body>
    </html>"#;
        let result = parse_html_input_with_options(
            input,
            mq_markdown::ConversionOptions {
                extract_scripts_as_code_blocks: true,
                generate_front_matter: true,
                use_title_as_h1: true,
                base_url: None,
            },
        );
        assert!(result.is_ok());
        assert_eq!(
            mq_markdown::Markdown::new(
                result
                    .unwrap()
                    .iter()
                    .map(|value| match value {
                        RuntimeValue::Markdown(node, _) => (**node).clone(),
                        _ => value.to_string().into(),
                    })
                    .collect()
            )
            .to_string(),
            "---
description: This is a test meta description.
title: Title
---

# Title

```
let foo = 'bar'
```

Some text.
"
        );
    }
}
