//! Grammar-based generation of well-formed mq programs and Markdown documents.
//!
//! Unlike the token-soup inputs in the crate root, every value built here parses, so the
//! fuzzer spends its time in the compiler, the VM and the renderers instead of the parser's
//! error paths.

use arbitrary::{Arbitrary, Result, Unstructured};

use crate::markdown_tree::Document;

const MAX_DEPTH: u32 = 5;
const MAX_WIDTH: usize = 4;
/// Levels one `Expr::Nest` adds. Dropping a value still recurses, which bounds this.
const MAX_NEST: u16 = 2000;
const VARS: &[&str] = &["a", "b", "c", "xs", "d"];
const BINARY_OPS: &[&str] = &[
    "+", "-", "*", "/", "%", "==", "!=", "<", "<=", ">", ">=", "&&", "||", "??",
];
/// Builtins with their arity. Only pure ones, so that a result is comparable across engines.
/// `range` takes one argument: two strings expand to millions of values.
const CALLS: &[(&str, usize)] = &[
    ("len", 1),
    ("upcase", 1),
    ("downcase", 1),
    ("to_string", 1),
    ("to_number", 1),
    ("first", 1),
    ("last", 1),
    ("reverse", 1),
    ("sort", 1),
    ("abs", 1),
    ("keys", 1),
    ("values", 1),
    ("flatten", 1),
    ("compact", 1),
    ("get", 2),
    ("add", 2),
    ("join", 2),
    ("split", 2),
    ("contains", 2),
    ("range", 1),
    ("slice", 3),
    ("replace", 3),
];
const MATCH_TYPES: &[&str] = &["string", "number", "array", "dict", "bool", "none"];
const SELECTORS: &[&str] = &[
    ".h",
    ".h1",
    ".h2",
    ".h6",
    ".text",
    ".code",
    ".inline_code",
    ".link",
    ".image",
    ".list",
    ".[]",
    ".[0]",
    ".[1]",
    ".[0][0]",
    ".[1][]",
    ".[][0]",
    ".[][]",
    ".table",
    ".strong",
    ".emphasis",
    ".delete",
    ".blockquote",
    ".break",
    ".html",
    ".hr",
    ".task",
    ".todo",
    ".done",
    "..",
];
const ATTRS: &[&str] = &[
    ".value",
    ".url",
    ".alt",
    ".title",
    ".depth",
    ".lang",
    ".children",
    ".ordered",
    ".checked",
    ".row",
    ".column",
    ".kind",
    ".line",
];

/// A generated mq expression.
#[derive(Debug, Clone)]
pub enum Expr {
    Num(i16),
    Str(String),
    Bool(bool),
    Null,
    Var(usize),
    Array(Vec<Expr>),
    Dict(Vec<(String, Expr)>),
    Unary(bool, Box<Expr>),
    Binary(usize, Box<Expr>, Box<Expr>),
    Call(usize, Vec<Expr>),
    If(Box<Expr>, Box<Expr>, Box<Expr>),
    /// `let v = value | body`
    Let(usize, Box<Expr>, Box<Expr>),
    /// `def f(a, b): body; | rest`, then `f` is called in `rest`.
    Def(Box<Expr>, Box<Expr>),
    Lambda(Box<Expr>, Box<Expr>),
    Foreach(Box<Expr>, Box<Expr>),
    Match(Box<Expr>, Vec<(usize, Expr)>, Box<Expr>),
    Try(Box<Expr>, Box<Expr>),
    Pipe(Box<Expr>, Box<Expr>),
    /// A selector, then the descendant selectors and the attribute that narrow it.
    Select(usize, Vec<usize>, Option<usize>),
    /// `.h(from..to)`
    HeadingRange(u8, u8),
    /// A value wrapped in that many arrays, or dicts when the flag is set.
    Nest(bool, u16, Box<Expr>),
}

fn ident(u: &mut Unstructured) -> Result<usize> {
    u.choose_index(VARS.len())
}

/// Strings stay printable so the escape sequences that the lexer handles are exercised
/// without making most programs invalid.
fn string(u: &mut Unstructured) -> Result<String> {
    const CHARS: &[char] = &['a', 'b', 'Z', '0', ' ', ',', '\\', '"', '\n', '$', '{', '日'];
    let len = u.int_in_range(0..=6)?;
    (0..len).map(|_| Ok(*u.choose(CHARS)?)).collect()
}

impl Expr {
    fn generate(u: &mut Unstructured, depth: u32) -> Result<Self> {
        let sub = |u: &mut Unstructured| Ok(Box::new(Expr::generate(u, depth + 1)?));
        let list = |u: &mut Unstructured, len: usize| {
            (0..len)
                .map(|_| Expr::generate(u, depth + 1))
                .collect::<Result<Vec<_>>>()
        };
        let leaf = depth >= MAX_DEPTH || u.ratio(1, 4)?;
        if leaf {
            return Ok(match u.int_in_range(0..=6)? {
                0 => Expr::Num(u.int_in_range(-100..=100)?),
                1 => Expr::Str(string(u)?),
                2 => Expr::Bool(u.arbitrary()?),
                3 => Expr::Null,
                4 => Expr::Var(ident(u)?),
                5 => {
                    let len = u.int_in_range(0..=2)?;
                    let chain = (0..len)
                        .map(|_| u.choose_index(SELECTORS.len()))
                        .collect::<Result<_>>()?;
                    let attr = u
                        .arbitrary::<bool>()?
                        .then(|| u.choose_index(ATTRS.len()))
                        .transpose()?;
                    Expr::Select(u.choose_index(SELECTORS.len())?, chain, attr)
                }
                _ => Expr::HeadingRange(u.int_in_range(1..=6)?, u.int_in_range(1..=6)?),
            });
        }
        Ok(match u.int_in_range(0..=14)? {
            0 => {
                let len = u.int_in_range(0..=MAX_WIDTH)?;
                Expr::Array(list(u, len)?)
            }
            1 => {
                let len = u.int_in_range(0..=MAX_WIDTH)?;
                let mut entries = Vec::with_capacity(len);
                for _ in 0..len {
                    entries.push((string(u)?, Expr::generate(u, depth + 1)?));
                }
                Expr::Dict(entries)
            }
            2 => Expr::Unary(u.arbitrary()?, sub(u)?),
            3 | 4 => Expr::Binary(u.choose_index(BINARY_OPS.len())?, sub(u)?, sub(u)?),
            5 => {
                let call = u.choose_index(CALLS.len())?;
                Expr::Call(call, list(u, CALLS[call].1)?)
            }
            6 => Expr::If(sub(u)?, sub(u)?, sub(u)?),
            7 => Expr::Let(ident(u)?, sub(u)?, sub(u)?),
            8 => Expr::Def(sub(u)?, sub(u)?),
            9 => Expr::Lambda(sub(u)?, sub(u)?),
            10 => Expr::Foreach(sub(u)?, sub(u)?),
            11 => {
                let len = u.int_in_range(1..=3)?;
                let mut arms = Vec::with_capacity(len);
                for _ in 0..len {
                    arms.push((u.choose_index(MATCH_TYPES.len())?, Expr::generate(u, depth + 1)?));
                }
                Expr::Match(sub(u)?, arms, sub(u)?)
            }
            12 => Expr::Try(sub(u)?, sub(u)?),
            13 => Expr::Nest(u.arbitrary()?, u.int_in_range(1..=MAX_NEST)?, sub(u)?),
            _ => Expr::Pipe(sub(u)?, sub(u)?),
        })
    }

    /// Writes the expression as mq source. Operands are parenthesized, and the program shapes
    /// that need `;` or `end` are closed, so precedence never decides what the program means.
    pub fn render(&self, out: &mut String) {
        match self {
            Expr::Num(n) => out.push_str(&n.to_string()),
            Expr::Str(s) => {
                out.push('"');
                for c in s.chars() {
                    match c {
                        '\\' => out.push_str("\\\\"),
                        '"' => out.push_str("\\\""),
                        '\n' => out.push_str("\\n"),
                        '$' => out.push_str("\\$"),
                        c => out.push(c),
                    }
                }
                out.push('"');
            }
            Expr::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Expr::Null => out.push_str("null"),
            Expr::Var(i) => out.push_str(VARS[*i]),
            Expr::Array(items) => {
                out.push('[');
                Self::render_list(items, out);
                out.push(']');
            }
            Expr::Dict(entries) => {
                out.push('{');
                for (i, (key, value)) in entries.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    Expr::Str(key.clone()).render(out);
                    out.push_str(": ");
                    value.render(out);
                }
                out.push('}');
            }
            Expr::Unary(negate, e) => {
                out.push_str(if *negate { "-(" } else { "!(" });
                e.render(out);
                out.push(')');
            }
            Expr::Binary(op, l, r) => {
                out.push('(');
                l.render(out);
                out.push(' ');
                out.push_str(BINARY_OPS[*op]);
                out.push(' ');
                r.render(out);
                out.push(')');
            }
            Expr::Call(call, args) => {
                out.push_str(CALLS[*call].0);
                out.push('(');
                Self::render_list(args, out);
                out.push(')');
            }
            Expr::If(c, t, e) => {
                out.push_str("if (");
                c.render(out);
                out.push_str("): (");
                t.render(out);
                out.push_str(") else: (");
                e.render(out);
                out.push(')');
            }
            Expr::Let(v, value, body) => {
                out.push_str("do let ");
                out.push_str(VARS[*v]);
                out.push_str(" = (");
                value.render(out);
                out.push_str(") | ");
                body.render(out);
                out.push_str(" end");
            }
            Expr::Def(body, rest) => {
                out.push_str("do def f(a, b): ");
                body.render(out);
                out.push_str("; | ");
                rest.render(out);
                out.push_str(" | f(1, 2) end");
            }
            Expr::Lambda(body, arg) => {
                out.push_str("do let g = fn(a): ");
                body.render(out);
                out.push_str("; | g(");
                arg.render(out);
                out.push_str(") end");
            }
            Expr::Foreach(items, body) => {
                out.push_str("foreach(a, [");
                items.render(out);
                out.push_str("]): ");
                body.render(out);
                out.push(';');
            }
            Expr::Match(value, arms, default) => {
                out.push_str("match (");
                value.render(out);
                out.push_str("): ");
                for (ty, body) in arms {
                    out.push_str(&format!("| :{}: (", MATCH_TYPES[*ty]));
                    body.render(out);
                    out.push_str(") ");
                }
                out.push_str("| _: (");
                default.render(out);
                out.push_str(") end");
            }
            Expr::Try(body, handler) => {
                out.push_str("try: (");
                body.render(out);
                out.push_str(") catch: (");
                handler.render(out);
                out.push(')');
            }
            Expr::Pipe(l, r) => {
                out.push_str("(do (");
                l.render(out);
                out.push_str(") | (");
                r.render(out);
                out.push_str(") end)");
            }
            Expr::Select(first, chain, attr) => {
                let named = |i: usize| SELECTORS[i][1..].starts_with(|c: char| c.is_ascii_alphabetic());
                out.push('(');
                out.push_str(SELECTORS[*first]);
                let mut last = *first;
                if named(*first) || SELECTORS[*first] == ".." {
                    for &selector in chain.iter().filter(|&&i| named(i)) {
                        out.push(' ');
                        out.push_str(SELECTORS[selector]);
                        last = selector;
                    }
                }
                if let Some(attr) = attr
                    && named(last)
                {
                    out.push_str(ATTRS[*attr]);
                }
                out.push(')');
            }
            Expr::HeadingRange(from, to) => out.push_str(&format!("(.h({from}..{to}))")),
            Expr::Nest(dict, levels, seed) => {
                out.push_str("do var deep = (");
                seed.render(out);
                let wrapped = if *dict { "{\"k\": deep}" } else { "[deep]" };
                out.push_str(&format!(
                    ") | var n = 0 | while (n < {levels}): deep = {wrapped} | n += 1 end | deep end"
                ));
            }
        }
    }

    fn render_list(items: &[Expr], out: &mut String) {
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            item.render(out);
        }
    }
}

/// A well-formed mq program: bindings for the variable pool, then one generated expression, and
/// the generated document it runs on.
#[derive(Debug, Clone)]
pub struct Program {
    expr: Expr,
    document: Document,
}

impl Arbitrary<'_> for Program {
    fn arbitrary(u: &mut Unstructured<'_>) -> Result<Self> {
        Ok(Self {
            expr: Expr::generate(u, 0)?,
            document: u.arbitrary()?,
        })
    }
}

impl Program {
    /// The program source. The variables are bound first so that they are defined.
    pub fn source(&self) -> String {
        let mut source =
            String::from("let a = 1 | let b = \"s\" | let c = [1, 2] | let xs = [3, 1, 2] | let d = {\"k\": 1} | ");
        self.expr.render(&mut source);
        source
    }

    fn run(&self, source: &str, compiled: bool) -> Outcome {
        let input = self.document.source();
        let Ok(input) = mq_lang::parse_markdown_input(&input) else {
            return Outcome::Failed;
        };
        let mut engine = new_engine();
        let result = if compiled {
            let mqc = engine
                .precompile(source, &[])
                .unwrap_or_else(|err| panic!("program is not compiled: {source}\n{err:?}"));
            let again = new_engine()
                .precompile(source, &[])
                .expect("a program that compiled compiles again");
            assert!(
                mqc.as_bytes() == again.as_bytes(),
                ".mqc output is not deterministic for {source}"
            );
            let Ok(loaded) = engine.load(&mqc) else {
                return Outcome::Failed;
            };
            engine.eval_compiled(&loaded, input.into_iter())
        } else {
            engine.eval(source, input.into_iter())
        };

        match result {
            Ok(values) => Outcome::Done(values.into_iter().map(|v| v.to_string()).collect()),
            Err(err) => {
                assert!(!err.is_compile_error(), "program is rejected: {source}\n{err:?}");
                if err.is_timeout() {
                    Outcome::TimedOut
                } else {
                    Outcome::Failed
                }
            }
        }
    }
}

fn new_engine() -> mq_lang::DefaultEngine {
    let mut engine = mq_lang::DefaultEngine::default();
    engine.load_builtin_module();
    engine.set_timeout(std::time::Duration::from_millis(100));
    engine.set_max_call_stack_depth(64);
    engine
}

/// Reads `source` as an mq program and runs it on the generated document, once directly and once
/// through the `.mqc` path.
///
/// A generated program is well-formed, so any lexer, parser or `.mqc` compile error is a finding. Compiling the
/// same program twice must give the same `.mqc` bytes. When both runs finish, they must print the
/// same result.
pub fn run_program(program: &Program) {
    let source = program.source();
    let direct = program.run(&source, false);
    let compiled = program.run(&source, true);
    if let (Outcome::Done(direct), Outcome::Done(compiled)) = (&direct, &compiled) {
        assert_eq!(direct, compiled, "direct and compiled runs differ for {source}");
    }
}

enum Outcome {
    Done(Vec<String>),
    Failed,
    TimedOut,
}

/// A generated program and the formatter settings to format it with.
#[derive(Debug, Clone, Arbitrary)]
pub struct FormatInput {
    program: Program,
    wide_indent: bool,
    max_width: Option<u8>,
}

/// Formats a generated program and checks the output.
///
/// The output must parse, formatting it again must not change it, and when both the program
/// and the output finish, they must print the same result.
pub fn check_format(input: &FormatInput) {
    let source = input.program.source();
    let config = mq_formatter::FormatterConfig {
        indent_width: if input.wide_indent { 4 } else { 2 },
        max_width: input.max_width.map(|width| usize::from(width).max(20)),
        ..Default::default()
    };
    let format = |code: &str| mq_formatter::Formatter::new(Some(config.clone())).format(code);

    let formatted = format(&source).unwrap_or_else(|err| panic!("program is not formatted: {source}\n{err:?}"));
    let again =
        format(&formatted).unwrap_or_else(|err| panic!("formatted program does not parse: {formatted}\n{err:?}"));
    assert_eq!(formatted, again, "format is not idempotent for {source}");

    let before = input.program.run(&source, false);
    let after = input.program.run(&formatted, false);
    match (&before, &after) {
        (Outcome::Done(before), Outcome::Done(after)) => {
            assert_eq!(
                before, after,
                "formatting changed the result of {source}\nformatted: {formatted}"
            );
        }
        (Outcome::Done(_), Outcome::Failed) | (Outcome::Failed, Outcome::Done(_)) => {
            panic!("formatting changed whether {source} fails\nformatted: {formatted}");
        }
        _ => {}
    }
}
