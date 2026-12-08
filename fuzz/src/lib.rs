//! Shared input generation for the fuzz targets: `interpreter` feeds generated scripts
//! through [`mq_lang::DefaultEngine`], `mqc` loads corrupted `.mqc` files, and `markdown` and
//! `markdown_scaling` read and render generated Markdown and MDX. `grammar` and `markdown_roundtrip`
//! build well-formed programs and documents from a grammar instead, and `formatter` formats those
//! programs. `html_to_markdown` converts generated HTML.

use arbitrary::Arbitrary;
use itertools::Itertools;

mod grammar;
mod html;
mod markdown_tree;

pub use grammar::{FormatInput, Program, check_format, run_program};
pub use html::{HtmlInput, convert_html};
pub use markdown_tree::{Document, check_round_trip};

#[derive(Debug, Clone, Arbitrary)]
pub enum Expr {
    Let(String, String),
    Def(String, Vec<String>, String),
    Call(String, Vec<String>),
    Raw(String),
}

#[derive(Debug, Clone, Arbitrary)]
pub struct ArbitraryScript {
    exprs: Vec<Expr>,
}

impl ArbitraryScript {
    fn to_script(&self) -> String {
        let mut script = String::new();
        for stmt in &self.exprs {
            match stmt {
                Expr::Let(name, value) => {
                    script.push_str(&format!("let {} = {}\n", name, value));
                }
                Expr::Call(name, args) => {
                    let args_str = args.join(", ");
                    script.push_str(&format!("{}({})", name, args_str));
                }
                Expr::Def(name, args, body) => {
                    let args_str = args.join(", ");
                    script.push_str(&format!("def {}({}) {{ {} }};\n", name, args_str, body));
                }
                Expr::Raw(code) => {
                    script.push_str(code);
                    script.push('\n');
                }
            }
        }
        script
    }
}

#[derive(Debug, Clone, Arbitrary)]
pub struct Context {
    raw_script: Option<String>,
    generated_script: Option<Vec<ArbitraryScript>>,
}

impl Context {
    pub fn to_script(&self) -> String {
        match (&self.raw_script, &self.generated_script) {
            (Some(raw), _) => raw.clone(),
            (_, Some(generated)) => generated.iter().map(|g| g.to_script()).join(" | "),
            _ => "".to_string(),
        }
    }
}

/// Evaluates `context`'s script under a `catch_unwind`, panicking (with the context printed)
/// if the engine panics instead of returning a `Result`.
pub fn eval_and_check(context: &Context) {
    let script = context.to_script();

    let result = std::panic::catch_unwind(|| {
        let mut engine = mq_lang::DefaultEngine::default();
        engine.set_timeout(std::time::Duration::from_millis(100));
        let _ = engine.eval(&script, mq_lang::null_input().into_iter());
    });

    if let Err(err) = result {
        println!("Fuzzing with context: {:?}", context);
        std::panic::resume_unwind(err);
    }
}

/// Programs that together compile to every VM instruction (the same set as mq-lang's
/// `mqc::fuzz_tests`), then closure reference cycles for the leak detector. Each is compiled to
/// `.mqc` and then corrupted.
const MQC_PROGRAMS: &[&str] = &[
    r#"def f(x): x + 1; | [f(1), .h1, s"${self}"]"#,
    "let add = fn(a): fn(b): a + b;; | let inc = add(1) | inc(2)",
    "def fact(n): if (n <= 1): 1 else: n * fact(n - 1); | fact(5)",
    "var s = 0 | foreach(x, range(1, 10)): s += x; | s",
    r#"try: error("boom") catch(e): s"caught ${e}""#,
    "def gen(): yield: 1 | yield: 2; | let g = gen() | [next(g), next(g)]",
    r#"def greet(name, greeting = "hi"): s"${greeting} ${name}"; | greet("mq")"#,
    r#"{"a": 1, "b": [1, 2, {"c": true}]}"#,
    ".h | let last = to_text() | nodes | last",
    "def f(a, b): [a - b, a / b, a % b, a == b, a != b, a < b, a <= b, a > b, a >= b, -a, !a]; | f(7, 2)",
    r#"[len("abc") - 1, len("abcd") / 2, len("abc") % 2, len("a") != 1, len("a") < 2, len("a") <= 2, len("ab") >= 2]"#,
    r#"[unless (len("a") == 0): "x", do var n = 0 | until (n >= 2): n += 1; | n end]"#,
    r#"let t = true | [t && len("a") > 0, t || len("") > 0]"#,
    r#"def add(a, b): a + b; | def suffix(a): a + "!"; | [add(1, 2), suffix("x")]"#,
    r#"def f(a): [a + "x"]; | f("y")"#,
    r#"def eqs(s): if (s == "a"): 1 else: 2; | [eqs("a"), eqs("b")]"#,
    r#"var i = 0 | var s = "" | while (i < 5): i += 2 | s += "x"; | [i, s]"#,
    "def lt(a, b): var n = 0 | while (a < b): a += 1 | n += 1; | n; | lt(1, 4)",
    "var c = 0 | let inc = fn(): c += 1; | inc() | inc() | c",
    r#"let a = [1, 2] | let b = [3] | let d = {"x": 1} | [[...a, ...b, 0], {...d, "y": 2}]"#,
    r#"let [x, y] = [1, 2] | let {name} = {"name": "n"} | [x, y, name]"#,
    "let [p, q] = [1] | p",
    "let arr = [1, 2, 3] | [len(arr), arr[1], arr[0:2]]",
    "def at(xs, i): get(xs, i); | at([1, 2], 0)",
    "let xs = [1, 2, 3] | foreach(x, xs): x * 2;",
    "var total = 0 | foreach(x, [1, 2, 3]): total += x; | total",
    "foreach(x, [1, 2, 3]): if (x > 1): x else: 0;",
    r#"let v = 1 | match (v): | :string: "s" | :number: "n" | _: "o" end"#,
    "match ([1, 2]): | [a, b]: a + b | _: 0 end",
    "match ([1, 2, 3]): | [first, ..rest]: rest | _: [] end",
    r#"let e = s"${$HOME}" | e"#,
    "some_unknown_global",
    r#"[.h, .code("rust"), .[0], .link.url, .h(2), .list]"#,
    "def z(): 1; | def two(a, b): a; | def three(a, b, c): c; | [z(), two(1, 2), three(1, 2, 3)]",
    r#"def two(a, b): a; | if (len("") > 0): two(1, 2, 3) else: 0"#,
    "def opt(a, b = 1): a + b; | opt(1, 2)",
    r#"def up(s): upcase(s); | "a" | up()"#,
    r#"def g(x): upcase(x); | g("a")"#,
    "def countdown(n): if (n <= 0): 0 else: countdown(n - 1); | def pair(a, b): if (a <= 0): b else: pair(a - 1, b + 1); | def zero(): 0; | [countdown(3), pair(2, 0), zero()]",
    "def r(n, acc = 0): if (n <= 0): acc else: r(n - 1, acc + n); | r(3)",
    "def r(n): if (n <= 0): 0 else: r(n - 1, 1); | r(0)",
    "def r3(a, b, c): if (a <= 0): c else: r3(a - 1, b, c + 1); | r3(2, 0, 0)",
    "def dec(n): if (n <= 0): 0 else: do n - 1 | dec() end; | dec(2)",
    r#"def self_call(): len(); | "abc" | self_call()"#,
    r#"def rec(): if (len() > 0): 1 else: rec(); | "a" | rec()"#,
    "let h = fn(x): x + 1; | let apply = fn(v): h(v); | apply(1)",
    "def outer(): let k = fn(): 1; | fn(): k();; | let m = outer() | m()",
    "var g = fn(x): x; | g(1)",
    "module m: let a = 1 | def f(): a; end | m::f()",
    "var n = 0 | while (n < 5): n += 1 | if (n == 2): continue | if (n == 4): break;",
    "var n = 0 | while (n < 5): n += 1 | try: continue catch: 0; | n",
    "var n = 0 | while (true): n += 1 | try: break catch: 0; | n",
    "foreach(x, [1, 2, 3]): try: do if (x == 2): continue else: x end catch: 0;",
    "foreach(x, [1, 2, 3]): try: do if (x == 2): break else: x end catch: 0;",
    "var a = 0 | a = fn(x): a; | 1",
    "var a = 0 | let g = fn(x): a; | let h = fn(x): g(x); | a = h | 1",
    "var a = 0 | var b = 0 | a = fn(x): b; | b = fn(x): a; | 1",
    r#"var a = [] | let g = fn(x): len(a); | a = [g] | 1"#,
    r#"var a = {} | let g = fn(x): len(a); | a = {"f": g} | 1"#,
    "var a = [] | let g = fn(x): len(a); | a += [g] | 1",
    "def mk(): var a = [] | let g = fn(x): len(a); | a = [g, 5] | [g]; | let f = first(mk()) | f(0)",
    "def gen(): yield: 1 | yield: 2; | var c = gen() | let f = fn(x): next(c); | c = [c, f] | 1",
    "var i = 0 | while (i < 3): var a = [] | let g = fn(x): len(a); | a = [g] | i += 1; | 1",
];

/// A `.mqc` file compiled from one of the fuzz programs, then corrupted.
#[derive(Debug, Clone, Arbitrary)]
pub struct MqcInput {
    program: u8,
    /// Byte overwrites, placed by position modulo the file's content length.
    edits: Vec<(u32, u8)>,
}

/// Loads the corrupted `.mqc` file and, when it still loads, runs it.
///
/// The checksum is recomputed after the edits, so the input reaches the decoder and the
/// bytecode verifier. Anything that passes verification must run without panicking.
pub fn load_and_run_mqc(input: &MqcInput) {
    use sha2::{Digest, Sha256};
    const CHECKSUM_LEN: usize = 32;

    let program = MQC_PROGRAMS[usize::from(input.program) % MQC_PROGRAMS.len()];
    let mut engine = mq_lang::DefaultEngine::default();
    engine.load_builtin_module();
    let mut bytes = engine
        .precompile(program, &[])
        .expect("fuzz programs compile")
        .into_bytes();
    let content_len = bytes.len() - CHECKSUM_LEN;
    for (position, value) in &input.edits {
        bytes[*position as usize % content_len] = *value;
    }
    let checksum = Sha256::digest(&bytes[..content_len]);
    bytes[content_len..].copy_from_slice(&checksum);

    let Ok(mqc) = mq_lang::Mqc::try_from(bytes) else {
        return;
    };
    let mut engine = mq_lang::DefaultEngine::default();
    engine.load_builtin_module();
    engine.set_timeout(std::time::Duration::from_millis(100));
    engine.set_max_call_stack_depth(64);
    if let Ok(program) = engine.load(&mqc) {
        let input = mq_lang::parse_markdown_input("# a\n\n## b\n").unwrap();
        let _ = engine.eval_compiled(&program, input.into_iter());
    }
}

/// Compiles `context`'s script to `.mqc`, then checks that running the loaded file gives the
/// result of evaluating the source. Scripts that do not compile are skipped.
pub fn roundtrip_mqc(context: &Context) {
    let script = context.to_script();
    let new_engine = || {
        let mut engine = mq_lang::DefaultEngine::default();
        engine.load_builtin_module();
        engine.set_timeout(std::time::Duration::from_millis(100));
        engine.set_max_call_stack_depth(64);
        engine
    };
    let input = || mq_lang::parse_markdown_input("# a\n\n## b\n").unwrap().into_iter();
    let outcome = |result: mq_lang::MqResult| match result {
        Ok(values) => format!("{values:?}"),
        Err(error) => format!("error: {error}"),
    };

    let Ok(mqc) = new_engine().precompile(&script, &[]) else {
        return;
    };
    let expected = outcome(new_engine().eval(&script, input()));
    let mut engine = new_engine();
    let program = engine.load(&mqc).expect("a freshly compiled .mqc loads");
    let actual = outcome(engine.eval_compiled(&program, input()));
    // A timeout depends on where the run was when time ran out.
    if expected.contains("timed out") || actual.contains("timed out") {
        return;
    }
    assert_eq!(actual, expected, "script: {script}");
}

/// Markup that the `markdown` targets join into documents, so that they reach the block and inline
/// rules that random bytes seldom do.
const MARKDOWN_TOKENS: &[&str] = &[
    "\n",
    "\n\n",
    "\r\n",
    "\r",
    " ",
    "  ",
    "    ",
    "\t",
    "  \n",
    "\\",
    "\0",
    "\u{feff}",
    "# ",
    "###### ",
    "> ",
    ">",
    "- ",
    "* ",
    "+ ",
    "1. ",
    "1) ",
    "- [ ] ",
    "- [x] ",
    "---",
    "***",
    "___",
    "===",
    "+++\n",
    "---\n",
    "```",
    "~~~",
    "``",
    "`",
    "*",
    "**",
    "_",
    "__",
    "~",
    "~~",
    "[",
    "]",
    "](",
    ")",
    "![",
    "[^1]",
    "[^1]: ",
    "[a]: ",
    "<",
    ">",
    "</",
    "/>",
    "<div>",
    "</div>",
    "<!--",
    "-->",
    "<?",
    "<![CDATA[",
    "<script>",
    "<a href=\"",
    "\"",
    "'",
    "<https://a.b>",
    "https://a.b",
    "www.a.b",
    "a@b.c",
    "|",
    "| --- |",
    "| :-: |",
    "&amp;",
    "&#35;",
    "&#x0;",
    "&bogus;",
    "$",
    "$$",
    "{",
    "}",
    "{...a}",
    "<Foo bar={",
    "import a from \"b\"\n",
    "export const a = 1\n",
    "[[",
    "]]",
    "![[",
    "|",
    "> [!NOTE]\n",
    "> [!",
    "#tag",
    "^id",
    "%%",
    "a",
    "b",
    "0",
    "é",
    "日本語",
];

/// The longest source a generated input makes, so that repeats do not slow each run down.
const MARKDOWN_MAX_LEN: usize = 64 * 1024;

/// The longest source that is written as JSON. The output is pretty printed, so nested nodes make it a
/// few thousand times the source (165 MB for 64 KiB of `[^1]: `), which fills the memory of a run.
const JSON_MAX_LEN: usize = 8 * 1024;

#[derive(Debug, Clone, Arbitrary)]
enum MarkdownPart {
    Token(u8),
    Repeat(u8, u8),
    Text(String),
}

/// A Markdown or MDX document put together from markup tokens, repeats of one token and free text.
#[derive(Debug, Clone, Arbitrary)]
pub struct MarkdownInput {
    mdx: bool,
    frontmatter: bool,
    parts: Vec<MarkdownPart>,
}

impl MarkdownInput {
    fn source(&self) -> String {
        let token = |index: u8| MARKDOWN_TOKENS[usize::from(index) % MARKDOWN_TOKENS.len()];
        let mut source = String::new();
        for part in &self.parts {
            match part {
                MarkdownPart::Token(index) => source.push_str(token(*index)),
                MarkdownPart::Repeat(index, count) => {
                    for _ in 0..*count {
                        source.push_str(token(*index));
                    }
                }
                MarkdownPart::Text(text) => source.push_str(text),
            }
            if source.len() >= MARKDOWN_MAX_LEN {
                break;
            }
        }
        source
    }
}

/// Reads `source` and writes it as Markdown, HTML, text and JSON. A `Result::Err` from the reader is
/// fine (MDX reports unclosed expressions and elements); a panic, an abort or a stack overflow is not.
fn read_and_render(source: &str, mdx: bool, frontmatter: bool) {
    use mq_markdown::{Markdown, ParseOptions};

    let options = ParseOptions::default().with_frontmatter(frontmatter);
    let _ = mq_markdown::to_html(source);
    let parsed = if mdx {
        Markdown::from_mdx_str_with(source, options)
    } else {
        Markdown::from_markdown_str_with(source, options)
    };
    if let Ok(markdown) = parsed {
        let _ = markdown.to_string();
        let _ = markdown.to_html();
        let _ = markdown.to_text();
        if source.len() <= JSON_MAX_LEN {
            let _ = markdown.to_json();
        }
    }
}

/// Reads and renders the generated document.
pub fn read_markdown(input: &MarkdownInput) {
    read_and_render(&input.source(), input.mdx, input.frontmatter);
}

/// Fails when the time to read and render a document grows faster than its size.
///
/// The document, cut at `BASE_LEN` bytes, is repeated up to that length and again to four times that. Work that is linear
/// takes four times as long, quadratic work sixteen times; the check allows `MAX_RATIO`. A run that
/// is over is measured once more, as a single run can hit a pause.
pub fn check_markdown_scaling(input: &MarkdownInput) {
    use std::time::{Duration, Instant};

    const BASE_LEN: usize = 16 * 1024;
    const MAX_RATIO: u32 = 12;
    const FLOOR: Duration = Duration::from_millis(1);

    let source = input.source();
    let end = (0..=BASE_LEN.min(source.len()))
        .rev()
        .find(|&end| source.is_char_boundary(end))
        .unwrap_or(0);
    let source = &source[..end];
    if source.is_empty() {
        return;
    }
    let base = source.repeat(BASE_LEN.div_ceil(source.len()));
    let large = base.repeat(4);
    let time = |text: &str| {
        let start = Instant::now();
        read_and_render(text, input.mdx, input.frontmatter);
        start.elapsed()
    };

    let base_time = time(&base).min(time(&base)).max(FLOOR);
    let allowed = base_time * MAX_RATIO;
    if time(&large) > allowed && time(&large) > allowed {
        panic!(
            "time grows faster than the size: {base_time:?} for {} bytes, more than {allowed:?} for {} bytes",
            base.len(),
            large.len()
        );
    }
}

/// Standard library calls on the generated text `self`, as `(module, expression)`. A fuzz input
/// picks one, so each parser, stringifier and scorer sees arbitrary input.
const STDLIB_CALLS: &[(&str, &str)] = &[
    ("json", "json::json_parse(self)"),
    ("json", "json::json_parse(self) | json::json_stringify(self)"),
    ("yaml", "yaml::yaml_parse(self)"),
    ("yaml", "yaml::yaml_parse(self) | yaml::yaml_stringify(self)"),
    ("toml", "toml::toml_parse(self)"),
    ("toml", "toml::toml_parse(self) | toml::toml_stringify(self)"),
    ("xml", "xml::xml_parse(self)"),
    ("xml", "xml::xml_parse(self) | xml::xml_stringify(self)"),
    ("gron", "gron::gron_parse(self)"),
    ("toon", "toon::toon_parse(self)"),
    ("csv", "csv::csv_parse(self, true)"),
    ("csv", "csv::tsv_parse(self, false)"),
    ("csv", "csv::csv_parse(self, true) | csv::csv_stringify(self, \",\")"),
    ("semver", "semver::semver_parse(self)"),
    (
        "fuzzy",
        "let p = split(self, \"\\n\") | fuzzy::levenshtein(first(p), last(p))",
    ),
    (
        "fuzzy",
        "let p = split(self, \"\\n\") | fuzzy::jaro_winkler(first(p), last(p))",
    ),
    (
        "fuzzy",
        "let p = split(self, \"\\n\") | fuzzy::fuzzy_match(p, first(p))",
    ),
    ("section", "section::sections(to_markdown(self))"),
    ("section", "section::tree(to_markdown(self))"),
    ("table", "table::tables(to_markdown(self))"),
];

/// Text and the stdlib call to run on it.
#[derive(Debug, Clone, Arbitrary)]
pub struct StdlibInput {
    call: u8,
    text: String,
}

/// Runs one stdlib call on the text under a `catch_unwind`, panicking (with the input printed) if
/// the engine panics. An error result is fine: only a panic or an abort is a finding.
pub fn run_stdlib(input: &StdlibInput) {
    let (module, call) = STDLIB_CALLS[usize::from(input.call) % STDLIB_CALLS.len()];
    let query = format!("import \"{module}\" | {call}");

    let result = std::panic::catch_unwind(|| {
        let mut engine = mq_lang::DefaultEngine::default();
        engine.load_builtin_module();
        engine.set_timeout(std::time::Duration::from_millis(200));
        engine.set_max_call_stack_depth(256);
        let _ = engine.eval(&query, mq_lang::raw_input(&input.text).into_iter());
    });

    if let Err(err) = result {
        println!("Fuzzing {query:?} with input: {input:?}");
        std::panic::resume_unwind(err);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fills a buffer from a fixed seed, so that the generated inputs are the same on every run.
    fn bytes(seed: u64) -> Vec<u8> {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        (0..4096)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 24) as u8
            })
            .collect()
    }

    /// Generated programs must parse and agree between the direct and compiled paths.
    #[test]
    fn test_generated_programs_parse_and_agree() {
        for seed in 0..300 {
            let data = bytes(seed);
            let program = Program::arbitrary(&mut arbitrary::Unstructured::new(&data)).unwrap();
            run_program(&program);
        }
    }

    /// Generated documents must read and write to a fixed point.
    #[test]
    fn test_generated_documents_round_trip() {
        for seed in 0..300 {
            let data = bytes(seed);
            let document = Document::arbitrary(&mut arbitrary::Unstructured::new(&data)).unwrap();
            check_round_trip(&document);
        }
    }

    /// Every call must compile and run on ordinary and hostile text without panicking.
    #[test]
    fn test_every_stdlib_call_runs_without_panicking() {
        let texts = [
            "",
            "a\nb",
            "{\"a\": [1, 2]}",
            "a: 1\nb:\n  - x",
            "<a b=\"1\">t</a>",
            "# h\n\n| a | b |\n|---|---|\n| 1 | 2 |",
            "\u{0}\u{1f600}\\\"[{",
        ];
        for call in 0..STDLIB_CALLS.len() {
            for text in texts {
                run_stdlib(&StdlibInput {
                    call: call as u8,
                    text: text.to_string(),
                });
            }
        }
    }

    /// A call that cannot compile would only ever return an error, hiding the stdlib from the fuzzer.
    #[test]
    fn test_every_stdlib_call_compiles() {
        for (module, call) in STDLIB_CALLS {
            let mut engine = mq_lang::DefaultEngine::default();
            engine.load_builtin_module();
            let query = format!("import \"{module}\" | {call}");
            let sample = "a\nb";
            if let Err(err) = engine.eval(&query, mq_lang::raw_input(sample).into_iter()) {
                let message = format!("{err:?}");
                let compile_error = ["cause: Module(", "cause: Parse", "cause: Lexer", "UndefinedReference"]
                    .iter()
                    .any(|marker| message.contains(marker));
                assert!(!compile_error, "{query}: {message}");
            }
        }
    }
}
