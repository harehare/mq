//! Regression benchmarks for the parser and compiled Tarn VM.
//!
//! Each benchmark protects a distinct execution path. Exploratory, cold-start, and overlapping
//! microbenchmarks belong in ad-hoc profiling rather than this always-run suite.

use mq_lang::{Shared, SharedCell};
use std::sync::LazyLock;

// Keep allocator behavior consistent with the `mq` CLI. This is deliberately
// defined in the benchmark binary so library consumers retain control of their
// allocator choice.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() {
    divan::main();
}

/// Measures steady-state execution after parsing on the selected engine.
fn bench_compiled<F>(bencher: divan::Bencher, engine: &mut mq_lang::DefaultEngine, code: &str, mut input: F)
where
    F: FnMut() -> Vec<mq_lang::RuntimeValue>,
{
    let compiled = engine.compile(code).unwrap();
    engine.eval_compiled(&compiled, input().into_iter()).unwrap();
    bencher.bench_local(|| engine.eval_compiled(&compiled, input().into_iter()).unwrap());
}

#[divan::bench]
fn eval_compiled_fibonacci(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        "
     def fibonacci(x):
      if (x < 2):
        x
      else:
        fibonacci(x - 1) + fibonacci(x - 2); | fibonacci(20)",
        || vec![mq_lang::RuntimeValue::Number(20.into())],
    );
}

#[divan::bench]
fn eval_compiled_while(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        "var i = 10000 | while(i > 0): i -= 1; | i",
        || vec![mq_lang::RuntimeValue::Number(1.into())],
    );
}

/// Measures a local/numeric-constant expression whose result is stored in another local.
#[divan::bench]
fn eval_compiled_local_numeric_expression(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        "var source = 0 | var destination = 0 | while(source < 10000): destination = source + 1 | source += 1; | destination",
        || vec![mq_lang::RuntimeValue::Number(1.into())],
    );
}

/// Measures the VM's specialized `foreach` control path with per-iteration arithmetic.
///
/// Keep this workload aligned with the long-standing regression benchmark so historical
/// measurements remain comparable.
#[divan::bench]
fn eval_compiled_foreach(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    engine.load_builtin_module();
    bench_compiled(bencher, &mut engine, "foreach(x, range(0, 1000, 1)): x + 1;", || {
        vec![mq_lang::RuntimeValue::String(Shared::new(String::new()))]
    });
}

/// Measures the API pattern used by line-oriented callers: one compiled query evaluated once
/// per input value while file globals remain stable.
#[divan::bench]
fn eval_compiled_reused_single_input_with_globals(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    engine.define_string_value("__FILE__", "input.md");
    engine.define_string_value("__FILE_NAME__", "input.md");
    engine.define_string_value("__FILE_STEM__", "input");
    let compiled = engine.compile("__FILE__").unwrap();
    engine
        .eval_compiled(&compiled, std::iter::once(mq_lang::RuntimeValue::None))
        .unwrap();

    bencher.bench_local(|| {
        engine
            .eval_compiled(&compiled, std::iter::once(mq_lang::RuntimeValue::None))
            .unwrap()
    });
}

/// Evaluates a short query once per line with builtins loaded, as `mq --stream` does.
#[divan::bench]
fn eval_compiled_per_line_with_builtins(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    engine.load_builtin_module();
    let compiled = engine.compile(r#"select(contains("ERROR"))"#).unwrap();
    let line = || {
        std::iter::once(mq_lang::RuntimeValue::String(Shared::new(
            "2026 ERROR disk full".to_string(),
        )))
    };
    engine.eval_compiled(&compiled, line()).unwrap();

    bencher.bench_local(|| engine.eval_compiled(&compiled, line()).unwrap());
}

/// Measures repeated file-global updates and evaluation of one compiled query.
#[divan::bench]
fn eval_compiled_changing_file_globals(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    engine.define_string_values(&[
        ("__FILE__", "input-0.md"),
        ("__FILE_NAME__", "input-0.md"),
        ("__FILE_STEM__", "input-0"),
    ]);
    let compiled = engine.compile("__FILE__").unwrap();
    engine
        .eval_compiled(&compiled, std::iter::once(mq_lang::RuntimeValue::None))
        .unwrap();

    let mut index = 0;
    bencher.bench_local(|| {
        index += 1;
        let path = format!("input-{index}.md");
        let stem = format!("input-{index}");
        engine.define_string_values(&[("__FILE__", &path), ("__FILE_NAME__", &path), ("__FILE_STEM__", &stem)]);
        engine
            .eval_compiled(&compiled, std::iter::once(mq_lang::RuntimeValue::None))
            .unwrap()
    });
}

#[divan::bench]
fn eval_compiled_array_map(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    engine.load_builtin_module();
    bench_compiled(
        bencher,
        &mut engine,
        r#"range(0, 1000, 1) | map(fn(x): x * 2;)"#,
        || vec![mq_lang::RuntimeValue::String(Shared::new(String::new()))],
    );
}

#[divan::bench]
fn eval_compiled_array_filter(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    engine.load_builtin_module();
    bench_compiled(
        bencher,
        &mut engine,
        r#"range(0, 1000, 1) | filter(fn(x): x % 2 == 0;)"#,
        || vec![mq_lang::RuntimeValue::String(Shared::new(String::new()))],
    );
}

#[divan::bench]
fn eval_compiled_array_fold(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    engine.load_builtin_module();
    bench_compiled(
        bencher,
        &mut engine,
        r#"def sum(acc, x): add(acc, x); | fold(range(0, 100, 1), 0, sum)"#,
        || vec![mq_lang::RuntimeValue::String(Shared::new(String::new()))],
    );
}

#[divan::bench]
fn eval_compiled_array_chained_operations(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    engine.load_builtin_module();
    bench_compiled(
        bencher,
        &mut engine,
        r#"range(0, 500, 1) | filter(fn(x): x % 2 == 0;) | map(fn(x): x * 3;) | filter(fn(x): x > 100;)"#,
        || vec![mq_lang::RuntimeValue::String(Shared::new(String::new()))],
    );
}

/// Isolates repeated non-capturing user-function calls after bytecode compilation.
#[divan::bench]
fn eval_compiled_function_call_overhead(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        r#"def identity(x): x; | foreach(i, range(0, 1000, 1)): identity(i);"#,
        || vec![mq_lang::RuntimeValue::String(Shared::new(String::new()))],
    );
}

/// Covers nested helpers that capture a capture-free function from their defining scope.
#[divan::bench]
fn eval_compiled_captured_static_function_call(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        r#"let normalize = fn(value): trim(value); | let apply = fn(value): normalize(upcase(value));
            | foreach(i, range(0, 1000, 1)): apply(" value ");"#,
        || vec![mq_lang::RuntimeValue::String(Shared::new(String::new()))],
    );
}

/// Branches on `&&`/`||` conditions in a loop, which compile to direct jumps rather than values.
#[divan::bench]
fn eval_compiled_logical_condition_loop(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        "var i = 0 | var c = 0 | while (i < 10000): i += 1 | (if (i > 5 && i < 9000 || i == 3): c += 1 else: c); | c",
        || vec![mq_lang::RuntimeValue::None],
    );
}

/// Branches on a negated condition and an `||` chain of string comparisons, whose comparisons
/// must stay fused with their jumps.
#[divan::bench]
fn eval_compiled_negated_or_chain_loop(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        r#"var i = 0 | var c = 0 | var s = "d" | while (i < 10000): i += 1 | (if (!(i < 3) && (s == "a" || s == "b" || s == "d")): c += 1 else: c); | c"#,
        || vec![mq_lang::RuntimeValue::None],
    );
}

/// Appends to a string local in a loop, which must stay linear in the number of appends.
#[divan::bench]
fn eval_compiled_string_append_loop(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        r#"var s = "" | var i = 0 | while(i < 20000): s += "a" | i += 1; | len(s)"#,
        || vec![mq_lang::RuntimeValue::None],
    );
}

/// Appends two operands at once with `s = s + a + b`, which must stay linear too.
#[divan::bench]
fn eval_compiled_string_chain_append_loop(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        r#"var s = "" | var i = 0 | while(i < 20000): s = s + "a" + "," | i += 1; | len(s)"#,
        || vec![mq_lang::RuntimeValue::None],
    );
}

/// Takes the length of a long string on every iteration, which must not rescan it each time.
#[divan::bench]
fn eval_compiled_string_len_loop(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        r#"var s = "" | var i = 0 | while(i < 20000): s += "é" | i += 1; | var n = 0 | while(n < len(s)): n += 1; | n"#,
        || vec![mq_lang::RuntimeValue::None],
    );
}

/// Appends to an array local in a loop, which must stay linear in the number of appends.
#[divan::bench]
fn eval_compiled_array_append_loop(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        r#"var a = [] | var i = 0 | while(i < 20000): a += [i] | i += 1; | len(a)"#,
        || vec![mq_lang::RuntimeValue::None],
    );
}

/// Assigns array elements by index in a loop, which must stay linear in the number of writes.
#[divan::bench]
fn eval_compiled_array_index_assign_loop(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        r#"var a = range(0, 20000) | var i = 0 | while(i < 20000): a[i] = i + 1 | i += 1; | len(a)"#,
        || vec![mq_lang::RuntimeValue::None],
    );
}

/// Measures calls through a local holding a native function, which use the VM's generic call
/// path instead of the fixed-arity closure fast path.
#[divan::bench]
fn eval_compiled_dynamic_builtin_call(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        r#"let transform = upcase | foreach(i, range(0, 1000, 1)): transform("value");"#,
        || vec![mq_lang::RuntimeValue::String(Shared::new(String::new()))],
    );
}

/// Tracks the direct `CallBuiltin` path for the one- and two-argument forms used in tight loops.
#[divan::bench]
fn eval_compiled_direct_builtin_calls(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        r#"foreach(i, range(0, 1000, 1)): contains(upcase("value"), "A");"#,
        || vec![mq_lang::RuntimeValue::String(Shared::new(String::new()))],
    );
}

/// Measures repeated host calls without a builtin of the same name.
#[divan::bench]
fn eval_compiled_registered_host_calls(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    engine.register_fn("host_identity", |args: &[mq_lang::RuntimeValue]| {
        Ok(args.first().cloned().unwrap_or(mq_lang::RuntimeValue::NONE))
    });
    bench_compiled(
        bencher,
        &mut engine,
        "foreach(i, range(0, 1000, 1)): host_identity(i);",
        || vec![mq_lang::RuntimeValue::None],
    );
}

/// Measures builtin calls when the engine also has registered host functions.
#[divan::bench]
fn eval_compiled_builtin_calls_with_registered_host(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    engine.register_fn("unused_host", |_args: &[mq_lang::RuntimeValue]| {
        Ok(mq_lang::RuntimeValue::NONE)
    });
    bench_compiled(
        bencher,
        &mut engine,
        r#"foreach(i, range(0, 1000, 1)): contains(upcase("value"), "A");"#,
        || vec![mq_lang::RuntimeValue::String(Shared::new(String::new()))],
    );
}

/// Exercises the local/string comparison-and-branch shape used by filters and section helpers.
#[divan::bench]
fn eval_compiled_string_comparison_branch(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    engine.load_builtin_module();
    bench_compiled(
        bencher,
        &mut engine,
        r#"foreach(i, range(0, 1000, 1)): let name = "heading" | if (name == "heading"): name else: "";"#,
        || vec![mq_lang::RuntimeValue::String(Shared::new(String::new()))],
    );
}

/// Isolates nested call-frame setup and teardown after bytecode compilation.
#[divan::bench]
fn eval_compiled_nested_function_calls(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        r#"def add1(x): x + 1; | def add2(x): add1(add1(x)); | def add4(x): add2(add2(x));
            | foreach(i, range(0, 100, 1)): add4(i);"#,
        || vec![mq_lang::RuntimeValue::String(Shared::new(String::new()))],
    );
}

/// Isolates repeated `get()` lookups on a small dict, the common `set()`/`get()` shape.
#[divan::bench]
fn eval_compiled_dict_field_access(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        r#"let obj = dict()
        | let obj = set(obj, "a", 1) | let obj = set(obj, "b", 2) | let obj = set(obj, "c", 3)
        | let obj = set(obj, "d", 4) | let obj = set(obj, "e", 5)
        | foreach(i, range(0, 1000, 1)): add(add(add(add(get(obj, "a"), get(obj, "b")), get(obj, "c")), get(obj, "d")), get(obj, "e"));"#,
        || vec![mq_lang::RuntimeValue::String(Shared::new(String::new()))],
    );
}

/// Measures repeated construction of a dictionary literal without spread.
#[divan::bench]
fn eval_compiled_dict_literal(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        "var i = 0 | while(i < 1000): let d = {a: i, b: i + 1, c: i + 2} | i += 1; | i",
        || vec![mq_lang::RuntimeValue::None],
    );
}

/// Measures repeated construction of a dictionary literal with spread.
#[divan::bench]
fn eval_compiled_dict_literal_spread(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        "let base = {a: 1, b: 2} | var i = 0 | while(i < 1000): let d = {...base, c: i} | i += 1; | i",
        || vec![mq_lang::RuntimeValue::None],
    );
}

#[divan::bench]
fn eval_compiled_large_dict_field_access(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    engine.load_builtin_module();
    bench_compiled(
        bencher,
        &mut engine,
        r#"let d = fold(range(0, 100, 1), dict(), fn(acc, i): set(acc, to_string(i), i);)
        | foreach(i, range(0, 2000, 1)): get(d, to_string(i % 100));"#,
        || vec![mq_lang::RuntimeValue::String(Shared::new(String::new()))],
    );
}

/// Type patterns compile to `TypeCheck`, so this isolates its per-op cost.
#[divan::bench]
fn eval_compiled_type_pattern_match(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        r#"foreach(i, range(0, 1000, 1)): match (i): | :string: 1 | :array: 2 | :dict: 3 | :number: 4 | _: 5 end;"#,
        || vec![mq_lang::RuntimeValue::String(Shared::new(String::new()))],
    );
}

/// Isolates the `yield`/`next()` suspend-resume path with no captured container state.
#[divan::bench]
fn eval_compiled_generator_yield_loop(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    bench_compiled(
        bencher,
        &mut engine,
        r#"def g(n): var i = 0 | while (i < n): yield: i | i += 1;; | let s = g(1000)
        | var count = 0 | while (count < 1000): next(s) | count += 1; | count"#,
        || vec![mq_lang::RuntimeValue::String(Shared::new(String::new()))],
    );
}

/// Holds a fixed array across yields, separating suspend-time traversal from array rebuilding.
#[divan::bench(args = [0, 100, 1000])]
fn eval_compiled_generator_yield_with_fixed_array(bencher: divan::Bencher, size: usize) {
    let mut engine = mq_lang::DefaultEngine::default();
    let code = format!(
        r#"def g(n): let acc = range(0, {size}, 1) | var i = 0 | while (i < n): yield: i | i += 1; | len(acc); | let s = g(1000)
        | var count = 0 | while (count < 1000): next(s) | count += 1; | count"#
    );
    bench_compiled(bencher, &mut engine, &code, || {
        vec![mq_lang::RuntimeValue::String(Shared::new(String::new()))]
    });
}

/// Same as above, but rebuilds a growing local array each iteration, which `downgrade_self_references` now scans per suspend.
#[divan::bench]
fn eval_compiled_generator_yield_with_growing_array(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    engine.load_builtin_module();
    bench_compiled(
        bencher,
        &mut engine,
        r#"def g(n): var acc = [] | var i = 0 | while (i < n): acc = [...acc, i] | yield: len(acc) | i += 1;; | let s = g(1000)
        | var count = 0 | while (count < 1000): next(s) | count += 1; | count"#,
        || vec![mq_lang::RuntimeValue::String(Shared::new(String::new()))],
    );
}

fn owned_markdown_tree() -> mq_lang::RuntimeValue {
    mq_lang::RuntimeValue::new_markdown(mq_markdown::Node::Fragment(mq_markdown::Fragment {
        values: (0..1_000)
            .map(|index| {
                mq_markdown::Node::Text(mq_markdown::Text {
                    value: index.to_string(),
                    position: None,
                    escaped: false,
                })
            })
            .collect(),
    }))
}

/// A matching tree walk catches unnecessary copies when the VM returns each source node.
#[divan::bench]
fn eval_compiled_owned_markdown_tree(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    let compiled = engine.compile(".").unwrap();
    engine
        .eval_compiled(&compiled, std::iter::once(owned_markdown_tree()))
        .unwrap();

    bencher.bench_local(|| {
        engine
            .eval_compiled(&compiled, std::iter::once(owned_markdown_tree()))
            .unwrap()
    });
}

/// A rejecting tree walk catches copies in the child-preserving fallback path.
#[divan::bench]
fn eval_compiled_owned_markdown_tree_without_matches(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    let compiled = engine.compile(".h1").unwrap();
    engine
        .eval_compiled(&compiled, std::iter::once(owned_markdown_tree()))
        .unwrap();

    bencher.bench_local(|| {
        engine
            .eval_compiled(&compiled, std::iter::once(owned_markdown_tree()))
            .unwrap()
    });
}

/// Parsed once; `bench_compiled`'s `input` closure runs inside the timed loop, so rebuilding
/// and reparsing Markdown text there would measure parsing, not VM execution. Holds
/// `mq_markdown::Node` rather than `RuntimeValue` because the latter's `Rc`-based variants
/// aren't `Sync`, which a `LazyLock` static requires.
static NODES_MARKDOWN_INPUT: LazyLock<Vec<mq_markdown::Node>> = LazyLock::new(|| {
    mq_markdown::Markdown::from_markdown_str("# heading\n- item1\n- item2\n## heading2\n- item1\n- item2\n")
        .unwrap()
        .nodes
});

/// Covers selector dispatch plus the `nodes` module's tree traversal and a native builtin.
#[divan::bench]
fn eval_compiled_nodes(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    engine.load_builtin_module();
    bench_compiled(bencher, &mut engine, ".h | nodes | map(upcase)", || {
        NODES_MARKDOWN_INPUT
            .iter()
            .cloned()
            .map(mq_lang::RuntimeValue::from)
            .collect()
    });
}

const CSV_PARSE_INPUT: &str =
    "a,b,c\n\"1,2\",\"2,3\",\"3,4\"\n4,5,6\n\"multi\nline\",7,8\n9,10,\"quoted,comma\"\n\"\",11,12\n13,14,15\n";

/// Reuses optimized bytecode and the standard CSV module for one input record.
#[divan::bench]
fn eval_compiled_csv_parse(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    engine.load_builtin_module();
    engine.load_module("csv").unwrap();
    bench_compiled(bencher, &mut engine, "csv_parse(true)", || {
        vec![mq_lang::RuntimeValue::String(Shared::new(CSV_PARSE_INPUT.to_string()))]
    });
}

/// Parsed once; `bench_compiled`'s `input` closure runs inside the timed loop, so rebuilding
/// and reparsing Markdown text there would measure parsing, not VM execution. Holds
/// `mq_markdown::Node` rather than `RuntimeValue` because the latter's `Rc`-based variants
/// aren't `Sync`, which a `LazyLock` static requires.
static SECTION_MARKDOWN_INPUT: LazyLock<Vec<mq_markdown::Node>> = LazyLock::new(|| {
    let markdown_content = (0..30)
        .map(|i| {
            format!(
                "# Section {i}\n\nIntro paragraph for section {i}.\n\n## Subsection {i}\n\nSome detail text.\n\n- point a\n- point b\n\n"
            )
        })
        .collect::<String>();
    mq_markdown::Markdown::from_markdown_str(&markdown_content)
        .unwrap()
        .nodes
});

fn section_markdown_input() -> Vec<mq_lang::RuntimeValue> {
    SECTION_MARKDOWN_INPUT
        .iter()
        .cloned()
        .map(mq_lang::RuntimeValue::from)
        .collect()
}

/// Covers a document-scale Markdown query through the cached standard `section` module.
#[divan::bench]
fn eval_compiled_section_sections(bencher: divan::Bencher) {
    let mut engine = mq_lang::DefaultEngine::default();
    engine.load_builtin_module();
    engine.load_module("section").unwrap();
    bench_compiled(
        bencher,
        &mut engine,
        "nodes | sections() | len()",
        section_markdown_input,
    );
}

#[divan::bench]
fn parse_fibonacci() -> mq_lang::Program {
    let token_arena = Shared::new(SharedCell::new(mq_lang::Arena::new(100)));
    mq_lang::parse(
        "
     def fibonacci(x):
      if (x == 0):
        0
      elif (x == 1):
        1
      else:
        fibonacci(sub(x, 1)) + fibonacci(sub(x, 2)); | fibonacci(20)",
        Shared::clone(&token_arena),
    )
    .unwrap()
}

/// Parses the embedded `builtin.mq`, which every engine start pays for.
#[divan::bench]
fn parse_builtin_module() -> mq_lang::Program {
    let token_arena = Shared::new(SharedCell::new(mq_lang::Arena::new(65_536)));
    mq_lang::parse(mq_lang::BUILTIN_MODULE_FILE, token_arena).unwrap()
}

/// Exercises byte-string lexing without charging construction of the input to the parser.
#[divan::bench]
fn parse_large_byte_string() -> mq_lang::Program {
    static CODE: LazyLock<String> = LazyLock::new(|| format!(r#"b"{}""#, "a".repeat(16 * 1024)));
    let token_arena = Shared::new(SharedCell::new(mq_lang::Arena::new(4)));
    mq_lang::parse(&CODE, token_arena).unwrap()
}

/// Exercises flattening of a long logical-expression chain during AST construction.
#[divan::bench]
fn parse_long_and_chain() -> mq_lang::Program {
    static CODE: LazyLock<String> = LazyLock::new(|| std::iter::repeat_n("true", 500).collect::<Vec<_>>().join(" && "));
    let token_arena = Shared::new(SharedCell::new(mq_lang::Arena::new(8_192)));
    mq_lang::parse(&CODE, token_arena).unwrap()
}

/// Lexes and parses the embedded `builtin.mq` into a lossless CST, as the language server does.
#[divan::bench]
fn cst_parse_recovery_builtin_module() -> usize {
    mq_syntax::parse_recovery(mq_lang::BUILTIN_MODULE_FILE).0.len()
}
