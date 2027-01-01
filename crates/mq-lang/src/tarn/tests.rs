use super::interpreter::ExecutionPools;
use super::*;
use crate::module::resolver::std_resolver::StdModuleResolver;
use crate::parse;
use crate::range::Range;
use crate::tarn::index::{ArgCount, ChunkIdx, ConstIdx, Slot, StaticClosureIdx, UpvalueIdx};
use crate::{DictMap, Shared, SharedCell};
use crate::{Token, TokenKind, arena::Arena, token_alloc};
use proptest::prelude::*;
use rstest::rstest;

fn compile_and_run(program: &[Shared<Node>], token_arena: TokenArena) -> Result<RuntimeValue, Error> {
    compile_and_run_full(
        program,
        RuntimeValue::None,
        &HostFunctions::default(),
        None,
        token_arena,
    )
}

fn compile_and_run_with_input(
    program: &[Shared<Node>],
    input: RuntimeValue,
    token_arena: TokenArena,
) -> Result<RuntimeValue, Error> {
    compile_and_run_full(program, input, &HostFunctions::default(), None, token_arena)
}

fn compile_and_run_full(
    program: &[Shared<Node>],
    input: RuntimeValue,
    host_functions: &HostFunctions,
    timeout: Option<Duration>,
    token_arena: TokenArena,
) -> Result<RuntimeValue, Error> {
    let compiled = compiler::compile_program(program, token_arena, ModuleLoader::new(StdModuleResolver))?;
    Ok(interpreter::run_with_globals(
        &compiled,
        input,
        host_functions,
        timeout,
        Options::default().max_call_stack_depth,
        &[],
    )?)
}

/// Runs opcodes that few programs emit, so the debug-build stack model check in the interpreter
/// sees them. Release builds only check the result.
#[rstest]
#[case::self_call_without_arguments(
    "var n = 3 | def f(): if (n <= 0): 0 else: do n -= 1 | let r = f() | r + 1 end; | f()",
    3
)]
#[case::self_call_with_two_arguments("def f(n, m): if (n <= 0): m else: 1 + f(n - 1, m); | f(3, 0)", 3)]
#[case::self_call_with_implicit_self(
    "var n = 3 | def f(x): if (n <= 0): 0 else: do n -= 1 | let r = f() | r + 1 end; | 0 | f()",
    3
)]
fn rarely_emitted_calls_return_their_value(#[case] query: &str, #[case] expected: i64) {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(query, Shared::clone(&token_arena)).unwrap();

    assert_eq!(
        compile_and_run(&program, token_arena).unwrap(),
        RuntimeValue::Number(expected.into())
    );
}

#[test]
fn selector_with_arguments_matches_the_requested_heading_depth() {
    let heading = |depth, text| {
        RuntimeValue::new_markdown(mq_markdown::Node::Heading(mq_markdown::Heading {
            values: vec![text_node(text)],
            position: None,
            depth,
        }))
    };
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(".h(1)", Shared::clone(&token_arena)).unwrap();

    let matched = compile_and_run_with_input(
        &program,
        heading(mq_markdown::HeadingDepth::H1, "a"),
        Shared::clone(&token_arena),
    )
    .unwrap();
    let skipped =
        compile_and_run_with_input(&program, heading(mq_markdown::HeadingDepth::H2, "b"), token_arena).unwrap();

    assert_eq!(matched.to_string(), "# a");
    assert!(skipped.is_none());
}

#[test]
fn default_call_stack_depth_matches_the_build_profile() {
    assert_eq!(
        Options::default().max_call_stack_depth,
        if cfg!(debug_assertions) { 256 } else { 100_000 }
    );
}

/// Runs `code` on an engine (so `builtin.mq` is available) with the given call depth limit.
fn run_with_call_depth_limit(code: &str, limit: u32) -> Result<RuntimeValue, Box<crate::Error>> {
    let mut engine = crate::DefaultEngine::default();
    engine.set_max_call_stack_depth(limit);
    let values = engine.eval(code, crate::null_input().into_iter())?;
    Ok(values.values().first().cloned().unwrap_or(RuntimeValue::None))
}

#[rstest]
#[case::string_const(r#"let f = fn(a): a + "y"; | let s = "x" | [f(s), s]"#, r#"["xy", "x"]"#)]
#[case::array_local("let f = fn(a, b): a + b; | let t = [1] | [f(t, [2]), t]", "[[1, 2], [1]]")]
#[case::same_local_twice("let f = fn(a): a + a; | f([1])", "[1, 1]")]
#[case::array_const("let f = fn(a): a + [2]; | let t = [1] | [f(t), t]", "[[1, 2], [1]]")]
#[case::dict(
    r#"let f = fn(a, b): a + b; | let t = {"a": 1} | [f(t, {"b": 2}), t]"#,
    r#"[{"a": 1, "b": 2}, {"a": 1}]"#
)]
#[case::bytes(r#"let f = fn(a): a + b"y"; | let t = b"x" | [f(t), t]"#, r#"[b"xy", b"x"]"#)]
#[case::captured_local(r#"let f = fn(a): let g = fn(): a; | a + "z"; | f("q")"#, r#""qz""#)]
#[case::entry_chunk("let a = [1] | let b = [2] | a + b", "[1, 2]")]
fn returning_add_leaves_the_caller_value_untouched(#[case] code: &str, #[case] expected: &str) {
    assert_eq!(
        run_with_call_depth_limit(code, 1_000).unwrap(),
        run_with_call_depth_limit(expected, 1_000).unwrap()
    );
}

#[rstest]
#[case::strings("var r = \"a\" | r = r + \"b\" + \"c\" | r", "abc")]
#[case::arrays("var r = [1] | let x = 2 | r = r + [x] + [3] | r", "[1, 2, 3]")]
#[case::numbers("var r = 1 | r = r + 2 * 3 + 4 | r", "11")]
#[case::operand_reads_target("var r = \"a\" | r = r + \"b\" + r | r", "aba")]
#[case::operand_indexes_target("var r = [1] | r = r + [2] + [r[0]] | r", "[1, 2, 1]")]
#[case::operand_breaks(
    "var r = \"a\" | var i = 0 | while (i < 1): i += 1 | r = r + \"b\" + (if (true): break else: \"c\"); | r",
    "a"
)]
#[case::failing_add_in_try("var r = 1 | try: r = r + 2 + [] catch: 0 | r", "1")]
fn chained_add_assign_matches_left_associative_add(#[case] code: &str, #[case] expected: &str) {
    assert_eq!(run_with_call_depth_limit(code, 100).unwrap().to_string(), expected);
}

#[rstest]
#[case::literal_keys("{\"b\": 1, \"a\": 2}", "{\"b\": 1, \"a\": 2}")]
#[case::repeated_key("{\"a\": 1, \"a\": 2}", "{\"a\": 2}")]
#[case::same_as_runtime_key("{\"a\": 1} == set(dict(), \"a\", 1)", "true")]
#[case::string_lookup("{\"a\": 1}[\"a\"]", "1")]
#[case::keys_stay_strings("type(first(keys({\"a\": 1})))", "string")]
#[case::reused_in_loop("foreach (i, [1, 2, 3]): {\"a\": i};", "[{\"a\": 1}, {\"a\": 2}, {\"a\": 3}]")]
#[case::reused_across_calls("def f(x): {\"a\": x}; | [f(1), f(2)]", "[{\"a\": 1}, {\"a\": 2}]")]
#[case::nested("{\"a\": {\"a\": 1}}", "{\"a\": {\"a\": 1}}")]
#[case::spread_before("{...{\"a\": 1}, \"a\": 2}", "{\"a\": 2}")]
#[case::spread_after("{\"a\": 1, ...{\"a\": 2}}", "{\"a\": 2}")]
#[case::empty_and_unicode_keys("{\"\": 1, \"日本\": 2}", "{\"\": 1, \"日本\": 2}")]
#[case::continue_in_value(
    "foreach (i, [1, 2, 3]): {\"a\": if (i == 2): continue else: i};",
    "[{\"a\": 1}, {\"a\": 3}]"
)]
#[case::break_in_value("foreach (i, [1, 2, 3]): {\"a\": if (i == 2): break else: i};", "[{\"a\": 1}]")]
fn dict_literal_with_constant_keys(#[case] code: &str, #[case] expected: &str) {
    assert_eq!(run_with_call_depth_limit(code, 100).unwrap().to_string(), expected);
}

#[test]
fn literal_dict_key_is_not_a_symbol_until_inserted() {
    let key = "fresh quoted key";
    let RuntimeValue::Array(snapshots) = run(
        r#"let before = all_symbols() | let d = {"fresh quoted key": all_symbols()} | [before, values(d)[0], all_symbols()]"#,
    ) else {
        panic!("expected an array");
    };
    let seen: Vec<bool> = snapshots
        .iter()
        .map(|snapshot| {
            let RuntimeValue::Array(symbols) = snapshot else {
                panic!("expected an array of symbols, got {snapshot:?}");
            };
            symbols
                .iter()
                .any(|symbol| matches!(symbol, RuntimeValue::Symbol(name) if name.resolve_with(|s| s == key)))
        })
        .collect();
    // Owned keys are never interned.
    assert_eq!(seen, [false, false, cfg!(not(feature = "owned-dict-keys"))]);
}

#[rstest]
#[case::untaken_branch("if (false): {\"untaken literal key\": 1} else: 0", "untaken literal key")]
#[case::failed_value("try: {\"failed literal key\": error(\"x\")} catch: 0", "failed literal key")]
fn literal_dict_key_is_not_interned_without_insertion(#[case] code: &str, #[case] key: &str) {
    assert_eq!(run(code), RuntimeValue::Number(0.into()));
    assert_eq!(crate::Ident::lookup(key), None);
}

#[cfg(feature = "debugger")]
#[test]
fn breakpoint_on_a_line_with_only_a_quoted_dict_key_is_hit() {
    use crate::{DebugContext, DebuggerAction, DebuggerHandler, Source};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[derive(Debug)]
    struct CountingHandler(Arc<AtomicUsize>);

    impl DebuggerHandler for CountingHandler {
        fn on_breakpoint_hit(&self, _breakpoint: &crate::Breakpoint, _context: &DebugContext) -> DebuggerAction {
            self.0.fetch_add(1, Ordering::Relaxed);
            DebuggerAction::Continue
        }
    }

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("{\n\"key\":\n1\n}", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(
        &program,
        Shared::clone(&token_arena),
        ModuleLoader::new(StdModuleResolver),
    )
    .unwrap();

    let debugger = Shared::new(SharedCell::new(crate::Debugger::new()));
    debugger.write().unwrap().activate();
    debugger
        .write()
        .unwrap()
        .add_breakpoint_with_options(2, None, None, None, None, None);
    let hits = Arc::new(AtomicUsize::new(0));
    let handler: Shared<SharedCell<Box<dyn DebuggerHandler>>> =
        Shared::new(SharedCell::new(Box::new(CountingHandler(Arc::clone(&hits)))));
    let mut hook = debugger::VmDebuggerHook::new(
        debugger,
        handler,
        token_arena,
        Source {
            name: None,
            code: String::new(),
        },
        Default::default(),
        ModuleLoader::new(StdModuleResolver),
        HostFunctions::default(),
    );

    interpreter::run_with_debug_hook_and_globals(
        &compiled,
        RuntimeValue::None,
        interpreter::RunOptions {
            host_functions: &HostFunctions::default(),
            timeout: None,
            max_call_stack_depth: Options::default().max_call_stack_depth,
            capture_stack_trace: false,
            global_bindings: &[],
        },
        &mut hook,
    )
    .unwrap();

    assert_eq!(hits.load(Ordering::Relaxed), 1);
}

/// Calls live on the heap, so recursion deeper than the debug default needs only the limit.
///
/// The depths stay small because the `debugger` feature makes each call cost time proportional
/// to the depth; the scale of the release default is covered by the next tests.
#[rstest]
#[case::linear("def f(n): if (n == 0): 0 else: 1 + f(n - 1); | f(3000)")]
#[case::mutual("def a(n): if (n == 0): 0 else: 1 + b(n - 1); | def b(n): if (n == 0): 0 else: 1 + a(n - 1); | a(3000)")]
#[case::try_body("def f(n): if (n == 0): 0 else: try: 1 + f(n - 1) catch: 0; | f(3000)")]
#[case::closure("def f(n): if (n == 0): 0 else: do let g = fn(): f(n - 1); | 1 + g() end; | f(3000)")]
#[case::builtin_callback("def f(n): if (n == 0): 0 else: len(map([1], fn(x): f(n - 1);)) + n; | f(1500)")]
fn deep_recursion_runs_within_a_large_limit(#[case] code: &str) {
    let result = run_with_call_depth_limit(code, 1_000_000);
    assert!(result.is_ok(), "{code}: {result:?}");
}

#[test]
fn deep_recursion_returns_the_right_value() {
    assert_eq!(
        run_with_call_depth_limit("def f(n): if (n == 0): 0 else: 1 + f(n - 1); | f(3000)", 1_000_000).unwrap(),
        RuntimeValue::from(3000)
    );
}

#[test]
fn deep_tail_recursion_runs_within_a_large_limit() {
    assert_eq!(
        run_with_call_depth_limit(
            "def f(n, acc): if (n == 0): acc else: f(n - 1, acc + 1); | f(3000, 0)",
            1_000_000
        )
        .unwrap(),
        RuntimeValue::from(3000)
    );
}

#[rstest]
#[case::swapped_arguments("def f(n, a, b): if (n == 0): a - b else: f(n - 1, b, a); | f(3, 10, 4)", -6)]
#[case::keeps_self("def f(n): if (n == 0): . else: f(n - 1); | 7 | f(3)", 7)]
#[case::local_declared_each_time(
    "def f(n, acc): let m = n * 2 | if (n == 0): acc + m else: f(n - 1, acc + m); | f(4, 0)",
    20
)]
#[case::callee_error_in_try("def f(n): if (n == 0): error(\"x\") else: f(n - 1); | 1 + (try: f(3) catch: 8)", 9)]
fn tail_self_call_rebinds_its_frame(#[case] code: &str, #[case] expected: i64) {
    assert_eq!(
        run_with_call_depth_limit(code, 1_000).unwrap(),
        RuntimeValue::Number(expected.into())
    );
}

#[cfg(not(feature = "debugger"))]
#[rstest]
#[case::non_tail("def f(n): if (n == 0): 0 else: 1 + f(n - 1); | f(200000)", 200_000)]
#[case::tail("def f(n, acc): if (n == 0): acc else: f(n - 1, acc + 1); | f(300000, 0)", 300_000)]
fn recursion_hundreds_of_thousands_deep_returns_the_right_value(#[case] code: &str, #[case] expected: usize) {
    assert_eq!(
        run_with_call_depth_limit(code, 1_000_000).unwrap(),
        RuntimeValue::from(expected)
    );
}

#[rstest]
#[case::linear("def f(): 1 + f(); | f()")]
#[case::closure("def f(): do let g = fn(): f(); | 1 + g() end; | f()")]
#[case::builtin_callback("def f(): len(map([1], fn(x): f();)); | f()")]
#[case::tail("def f(n): f(n + 1); | f(0)")]
fn runaway_recursion_stops_at_the_limit(#[case] code: &str) {
    let error = format!("{:?}", run_with_call_depth_limit(code, 2_000).unwrap_err());
    assert!(error.contains("RecursionError(2000)"), "{code}: {error}");
}

/// A `try` inside the recursion catches the limit error at the deepest level, so the program
/// finishes with a value instead of failing.
#[test]
fn runaway_recursion_inside_try_ends_at_the_limit() {
    assert!(run_with_call_depth_limit("def f(): try: 1 + f() catch: 0; | f()", 2_000).is_ok());
}

/// A chain in which every generator resumes the next one from inside its own body, so every
/// level adds a native resume on top of the previous.
fn nested_resume_chain(depth: u32) -> String {
    format!(
        "def g(n): if (n == 0): yield: 0 else: do let c = g(n - 1) | yield: get(next(c), \"value\") + 1 end; | get(next(g({depth})), \"value\")"
    )
}

#[test]
fn nested_coroutine_resumes_work_up_to_the_limit() {
    let depth = interpreter::MAX_NESTED_RESUMES - 2;
    assert_eq!(
        run_with_call_depth_limit(&nested_resume_chain(depth), 1_000_000).unwrap(),
        RuntimeValue::Number(i64::from(depth).into())
    );
}

/// The native stack, not the call-depth limit, bounds nested resumes, so exceeding them has to
/// be an error rather than a stack overflow.
#[test]
fn nested_coroutine_resumes_beyond_the_limit_are_an_error() {
    let max = interpreter::MAX_NESTED_RESUMES;
    let error = format!(
        "{:?}",
        run_with_call_depth_limit(&nested_resume_chain(max + 5), 1_000_000).unwrap_err()
    );
    assert!(error.contains(&format!("RecursionError({max})")), "{error}");
}

#[test]
fn nested_coroutine_resume_error_can_be_caught_and_the_engine_keeps_working() {
    let max = interpreter::MAX_NESTED_RESUMES;
    let code = format!("try: do {} end catch: -1", nested_resume_chain(max + 5));
    assert_eq!(
        run_with_call_depth_limit(&code, 1_000_000).unwrap(),
        RuntimeValue::Number((-1_i64).into())
    );
    assert_eq!(
        run_with_call_depth_limit(&nested_resume_chain(3), 1_000_000).unwrap(),
        RuntimeValue::Number(3.into())
    );
}

#[test]
fn compiler_reuses_repeated_literal_in_one_chunk() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(r#"["same", "same"]"#, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert_eq!(compiled.chunks[0].constants, [RuntimeValue::from("same")]);
    assert_eq!(
        run(r#"["same", "same"]"#),
        RuntimeValue::from(vec![RuntimeValue::from("same"); 2])
    );
}

#[rstest]
#[case::selector_chain(".h1 | .text")]
#[case::builtin_calls("upcase(.) | trim(.)")]
#[cfg(not(feature = "debugger"))]
fn non_tail_pipe_stage_fuses_into_tee_local(#[case] code: &str) {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::TeeLocal(_))),
        "{code:?} should fuse into TeeLocal, got {:?}",
        compiled.chunks[0].code
    );
    assert!(
        !compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::SetLocal(_)))
    );
}

#[test]
fn tee_local_fusion_preserves_pipe_result() {
    assert_eq!(
        run_with_prelude(r#""  hello  " | trim() | upcase()"#),
        RuntimeValue::String(Shared::new("HELLO".to_string()))
    );
}

#[test]
fn node_selectors_use_compact_bytecode_instructions() {
    use super::bytecode::{NodeSelectorKind, OpCode};

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(".h1 | .code | .[0]", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::SelectorMatchHeading(1)))
    );
    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::SelectorMatchKind(NodeSelectorKind::Code)))
    );
    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::SelectorMatch(_)))
    );
}

#[test]
fn unary_builtin_calls_with_local_arguments_use_compact_bytecode() {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        "def name(node): to_md_name(node); name(to_h(\"title\", 2))",
        Shared::clone(&token_arena),
    )
    .unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled
            .chunks
            .iter()
            .flat_map(|chunk| chunk.code.iter())
            .any(|op| matches!(op, OpCode::CallBuiltinLocal { .. })),
        "unary builtin local calls should use compact bytecode: {:?}",
        compiled.chunks
    );
    assert_eq!(
        run_with_prelude("def name(node): to_md_name(node); name(to_h(\"title\", 2))"),
        "h2".into()
    );
}

#[rstest]
#[case::native_builtin("upcase(\"a\", 1)", true)]
#[case::non_native_name("no_such_builtin(1)", false)]
fn direct_calls_bind_native_builtins_at_compile_time(#[case] code: &str, #[case] native: bool) {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();
    let ops = || compiled.chunks.iter().flat_map(|chunk| chunk.code.iter());

    assert_eq!(
        ops().any(|op| matches!(op, OpCode::CallNative { .. })),
        native,
        "{:?}",
        compiled.chunks
    );
    assert_eq!(ops().any(|op| matches!(op, OpCode::CallBuiltin(..))), !native);
}

#[rstest]
#[case::or_in_and("var s = \"d\" | var i = 5 | if (i > 3 && (s == \"a\" || s == \"d\")): 1 else: 2", 1)]
#[case::or_in_and_none_match("var s = \"z\" | var i = 5 | if (i > 3 && (s == \"a\" || s == \"d\")): 1 else: 2", 2)]
#[case::or_in_and_first_false("var s = \"d\" | var i = 1 | if (i > 3 && (s == \"a\" || s == \"d\")): 1 else: 2", 2)]
#[case::and_in_or(
    "var s = \"d\" | var i = 1 | if ((i > 3 && s == \"d\") || (i < 3 && s == \"d\")): 1 else: 2",
    1
)]
#[case::negated_group("var s = \"d\" | if (!(s == \"a\" || s == \"b\")): 1 else: 2", 1)]
#[case::nested_groups("var s = \"b\" | if (((s == \"a\") || ((s == \"b\")))): 1 else: 2", 1)]
#[case::unless_group(
    "var s = \"d\" | var i = 5 | unless (i > 3 && (s == \"a\" || s == \"d\")): 1",
    RuntimeValue::NONE
)]
#[case::while_group(
    "var i = 0 | var s = \"d\" | while (i < 3 && (s == \"a\" || s == \"d\")): i += 1; | i",
    3
)]
fn grouped_conditions_evaluate_like_ungrouped_ones(#[case] code: &str, #[case] expected: impl Into<RuntimeValue>) {
    assert_eq!(run(code), expected.into());
}

#[rstest]
#[case::or_in_and("var s = \"d\" | var i = 5 | if (i > 3 && (s == \"a\" || s == \"d\")): 1 else: 2")]
#[case::negated_or("var s = \"d\" | if (!(s == \"a\" || s == \"b\")): 1 else: 2")]
#[case::while_group("var i = 0 | var s = \"d\" | while (i < 3 && (s == \"a\" || s == \"d\")): i += 1; | i")]
fn grouped_conditions_branch_without_materializing_a_value(#[case] code: &str) {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        !compiled
            .chunks
            .iter()
            .flat_map(|chunk| chunk.code.iter())
            .any(|op| matches!(op, OpCode::Dup)),
        "{:?}",
        compiled.chunks
    );
}

#[rstest]
#[case::not_operator("let a = true | let b = !a | b")]
#[case::not_in_array("let a = true | [!a, !!a]")]
#[case::negate_operator("let a = 1 | let b = -a | b")]
fn prefix_operators_compile_to_opcodes_not_builtin_calls(#[case] code: &str) {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();
    let ops = || compiled.chunks.iter().flat_map(|chunk| chunk.code.iter());

    assert!(
        ops().any(|op| matches!(op, OpCode::Not | OpCode::Neg)),
        "expected Not/Neg: {:?}",
        compiled.chunks
    );
    assert!(
        !ops().any(|op| matches!(
            op,
            OpCode::CallBuiltin(..) | OpCode::CallNative { .. } | OpCode::CallBuiltinLocal { .. }
        )),
        "unexpected builtin call: {:?}",
        compiled.chunks
    );
}

#[rstest]
#[case::not_true("!true", RuntimeValue::Boolean(false))]
#[case::not_none("!None", RuntimeValue::Boolean(true))]
#[case::not_zero("!0", RuntimeValue::Boolean(true))]
#[case::double_not("!!\"x\"", RuntimeValue::Boolean(true))]
#[case::not_of_group("!(1 > 2)", RuntimeValue::Boolean(true))]
#[case::negate_number("let a = 3 | -a", RuntimeValue::Number((-3).into()))]
#[case::negate_group("-(1 + 1)", RuntimeValue::Number((-2).into()))]
#[case::negate_group_of_negate("-(-3)", RuntimeValue::Number(3.into()))]
#[case::negate_group_with_local("let a = 2 | -(a * a)", RuntimeValue::Number((-4).into()))]
#[case::unless_negated("unless (!true): 1", RuntimeValue::Number(1.into()))]
#[case::unless_and("unless (true && false): 1", RuntimeValue::Number(1.into()))]
#[case::unless_skipped("unless (true): 1", RuntimeValue::None)]
#[case::until_negated("var i = 0 | until (!(i < 3)): i += 1; | i", RuntimeValue::Number(3.into()))]
#[case::not_operator_ignores_user_not("def not(x): 42; | !true", RuntimeValue::Boolean(false))]
#[case::not_call_uses_user_not("def not(x): 42; | not(true)", RuntimeValue::Number(42.into()))]
fn prefix_operators_evaluate(#[case] code: &str, #[case] expected: RuntimeValue) {
    assert_eq!(run(code), expected);
}

fn main_chunk_ops(code: &str) -> Vec<bytecode::OpCode> {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();
    compiled.chunks[0].code.to_vec()
}

fn is_computation_or_branch(op: &bytecode::OpCode) -> bool {
    use bytecode::OpCode;
    matches!(
        op,
        OpCode::Add
            | OpCode::Sub
            | OpCode::Mul
            | OpCode::Div
            | OpCode::Mod
            | OpCode::Eq
            | OpCode::Ne
            | OpCode::Lt
            | OpCode::Le
            | OpCode::Gt
            | OpCode::Ge
            | OpCode::Not
            | OpCode::Neg
            | OpCode::Jump(_)
            | OpCode::JumpIfFalse(_)
            | OpCode::JumpIfTrue(_)
            | OpCode::BinaryLocalLocal { .. }
            | OpCode::BinaryLocalConst { .. }
            | OpCode::BinaryLocalNumberConst { .. }
            | OpCode::ReturnBinaryLocalNumberConst { .. }
            | OpCode::JumpIfFalseLocalLocal { .. }
            | OpCode::JumpIfFalseLocalConst { .. }
            | OpCode::JumpIfFalseLocalNumberConst { .. }
    )
}

#[rstest]
#[case::arithmetic("1 + 2 * 3", RuntimeValue::Number(7.into()))]
#[case::group("(1 + 2) * 3", RuntimeValue::Number(9.into()))]
#[case::negate("-(2 + 1)", RuntimeValue::Number((-3).into()))]
#[case::not("!0", RuntimeValue::Boolean(true))]
#[case::compare_numbers("1 < 2", RuntimeValue::Boolean(true))]
#[case::compare_strings("\"a\" == \"b\"", RuntimeValue::Boolean(false))]
#[case::concat("\"a\" + \"b\"", RuntimeValue::from("ab"))]
#[case::and_falsy("1 && 0 && 2", RuntimeValue::Boolean(false))]
#[case::and_truthy("1 && 2", RuntimeValue::Number(2.into()))]
#[case::or_first_truthy("0 || 3 || 4", RuntimeValue::Number(3.into()))]
#[case::or_none_truthy("0 || None", RuntimeValue::Boolean(false))]
#[case::constant_if("if (1 < 2): 10 else: 20", RuntimeValue::Number(10.into()))]
#[case::constant_if_else("if (1 > 2): 10 else: 20", RuntimeValue::Number(20.into()))]
#[case::constant_elif("if (false): 1 elif (true): 2 else: 3", RuntimeValue::Number(2.into()))]
#[case::constant_if_no_else("if (false): 1", RuntimeValue::None)]
fn constant_expressions_fold_to_a_single_value(#[case] code: &str, #[case] expected: RuntimeValue) {
    let ops = main_chunk_ops(code);
    assert!(
        !ops.iter().any(is_computation_or_branch),
        "{code:?} should fold: {ops:?}"
    );
    assert_eq!(run(code), expected);
}

#[rstest]
#[case::plain(r#"var s = "d" | if (s == "a" || s == "d"): 1 else: 2"#)]
#[case::parenthesized(r#"var s = "d" | if ((s == "a" || s == "d")): 1 else: 2"#)]
#[case::in_and_chain(r#"var s = "d" | if (!(s == "x") && (s == "a" || s == "d")): 1 else: 2"#)]
fn branch_conditions_fuse_comparisons_with_jumps(#[case] code: &str) {
    let ops = main_chunk_ops(code);
    assert!(
        !ops.iter().any(|op| matches!(op, bytecode::OpCode::Dup)),
        "{code:?} should branch without materializing `||`: {ops:?}"
    );
}

#[rstest]
#[case::dead_branch_with_division("if (true): 1 else: 1 / 0", RuntimeValue::Number(1.into()))]
#[case::dead_else_with_type_error("if (false): \"a\" - 1 else: 2", RuntimeValue::Number(2.into()))]
fn dead_branches_are_not_compiled(#[case] code: &str, #[case] expected: RuntimeValue) {
    assert_eq!(run(code), expected);
}

#[rstest]
#[case::division_by_zero("1 / 0")]
#[case::modulo_by_zero("1 % 0")]
#[case::string_minus_number("\"a\" - 1")]
#[case::negate_string("-\"a\"")]
#[case::number_plus_string_runs_at_runtime("1 + \"a\" + 1")]
fn unsafe_constant_expressions_are_not_folded(#[case] code: &str) {
    let ops = main_chunk_ops(code);
    assert!(
        ops.iter().any(is_computation_or_branch),
        "{code:?} must keep its operation: {ops:?}"
    );
}

#[rstest]
#[case::division_by_zero("1 / 0")]
#[case::string_minus_number("\"a\" - 1")]
#[case::folded_condition_with_failing_body("if (true): 1 / 0")]
fn unfolded_constant_errors_surface_at_runtime(#[case] code: &str) {
    assert!(run_result(code).is_err(), "{code:?} should fail at runtime");
}

#[rstest]
#[case::variable_operand("let a = 1 | let b = a + 2 | b")]
#[case::variable_condition("let a = true | if (a): 1 else: 2")]
fn non_constant_expressions_keep_their_operations(#[case] code: &str) {
    let ops = main_chunk_ops(code);
    assert!(ops.iter().any(is_computation_or_branch), "{code:?}: {ops:?}");
}

// The compiler walks the AST to prune unread defs, find prelude builtins and detect generators.
// Each walk must look through a prefix operator.
#[rstest]
#[case::user_def_under_not("def helper(): true; | !helper()", RuntimeValue::Boolean(false))]
#[case::user_def_under_negate("def helper(): 2; | -helper()", RuntimeValue::Number((-2).into()))]
#[case::user_def_nested_in_not("def helper(): 1; | !(helper() == 2)", RuntimeValue::Boolean(true))]
#[case::user_def_in_function_body("def helper(): true; | def f(): !helper(); | f()", RuntimeValue::Boolean(false))]
fn prefix_operator_operands_keep_referenced_defs(#[case] code: &str, #[case] expected: RuntimeValue) {
    assert_eq!(run(code), expected);
}

#[rstest]
#[case::not_prelude_call("!is_empty(\"\")", RuntimeValue::Boolean(false))]
#[case::not_prelude_call_in_function("def f(s): !is_empty(s); | f(\"x\")", RuntimeValue::Boolean(true))]
#[case::negate_prelude_call("-first([4, 5])", RuntimeValue::Number((-4).into()))]
fn prefix_operator_operands_resolve_prelude_builtins(#[case] code: &str, #[case] expected: RuntimeValue) {
    assert_eq!(run_with_prelude(code), expected);
}

#[test]
fn yield_inside_prefix_operator_makes_a_generator() {
    assert_eq!(
        run(r#"def g(): !(yield: 1); | let stream = g() | get(next(stream), "value")"#),
        RuntimeValue::Number(1.into())
    );
}

#[test]
fn negating_a_non_number_reports_an_error() {
    assert!(run_result(r#"let a = "a" | -a"#).is_err());
    assert!(run_result(r#"-"a""#).is_err());
    assert!(run_result(r#"-(None)"#).is_err());
}

#[rstest::fixture]
fn token_arena() -> Shared<SharedCell<Arena<Token>>> {
    let token_arena = Shared::new(SharedCell::new(Arena::new(10)));
    token_alloc(
        &token_arena,
        Token {
            kind: TokenKind::Eof,
            range: Range::default(),
            module_id: 1.into(),
        },
    );
    token_arena
}

fn run(code: &str) -> RuntimeValue {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    compile_and_run(&program, token_arena).unwrap()
}

fn run_result(code: &str) -> Result<RuntimeValue, Error> {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    compile_and_run(&program, token_arena)
}

fn run_with_input(code: &str, input: RuntimeValue) -> RuntimeValue {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    compile_and_run_with_input(&program, input, token_arena).unwrap()
}

fn run_with_max_depth(code: &str, max_call_stack_depth: u32) -> Result<RuntimeValue, interpreter::VmError> {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();
    interpreter::run_with_globals(
        &compiled,
        RuntimeValue::None,
        &HostFunctions::default(),
        None,
        max_call_stack_depth,
        &[],
    )
}

#[rstest]
#[case::random_string(r#"random_string(16777217, "x")"#)]
#[case::set_array("set([], 16777216, 1)")]
#[case::insert_array("insert([], 16777216, 1)")]
#[case::insert_string(r#"insert("", 16777216, "x")"#)]
#[case::del_array("del([], 1000000)")]
#[case::del_string(r#"del("", 1000000)"#)]
fn vm_rejects_unbounded_builtin_allocations(#[case] code: &str) {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();

    assert!(
        compile_and_run(&program, token_arena).is_err(),
        "{code} should return a VM error"
    );
}

#[test]
fn vm_set_counts_negative_indices_from_the_end_and_insert_saturates_to_zero() {
    assert_eq!(
        run(r#"set(["a", "b"], -1, "z")"#),
        RuntimeValue::Array(Shared::new(vec!["a".into(), "z".into()]))
    );
    assert_eq!(
        run(r#"insert(["a", "b"], -1, "z")"#),
        RuntimeValue::Array(Shared::new(vec!["z".into(), "a".into(), "b".into()]))
    );
}

#[test]
fn try_catch_body_counts_toward_call_stack_depth() {
    // Each recursive level wraps its call in `try`/`catch`, so entering the try body is an
    // extra native call frame per level on top of the recursive call itself. With a call-stack
    // limit of 5, recursion through this native frame reaches the limit after only 2 levels
    // (it's caught by the nearest `catch`, producing `1 + (1 + (-1))` = 0) instead of behaving
    // just like the untracked, plain-recursion case below (which reaches `f(4)` = 4 uncapped).
    let code = "def f(n): if (n <= 0): 0 else: try: 1 + f(n - 1) catch(e): -1; | f(4)";
    assert_eq!(run_with_max_depth(code, 5).unwrap(), RuntimeValue::Number(0.into()));

    // Plain recursion (no try/catch) only costs one call-stack unit per level, so the same
    // limit comfortably completes all 4 levels.
    let no_try = "def f(n): if (n <= 0): 0 else: 1 + f(n - 1); | f(4)";
    assert_eq!(run_with_max_depth(no_try, 5).unwrap(), RuntimeValue::Number(4.into()));
}

#[test]
fn caught_error_from_an_array_literal_does_not_corrupt_the_enclosing_array() {
    // The try body starts (and abandons) its own array before erroring, so unwinding must
    // discard those partial operands or the outer array's accumulator gets clobbered.
    assert_eq!(
        run("[1, (try: [2, 3, 1 / 0] catch: 99), 4]"),
        RuntimeValue::Array(Shared::new(vec![
            RuntimeValue::Number(1.into()),
            RuntimeValue::Number(99.into()),
            RuntimeValue::Number(4.into()),
        ]))
    );
}

#[test]
fn caught_error_from_a_dict_literal_does_not_corrupt_the_enclosing_dict() {
    assert_eq!(
        run(r#"{"a": 1, "b": (try: {"x": 1, "y": 1 / 0} catch: 99), "c": 4}"#),
        RuntimeValue::Dict(Shared::new(DictMap::from_iter([
            (crate::Ident::new("a"), RuntimeValue::Number(1.into())),
            (crate::Ident::new("b"), RuntimeValue::Number(99.into())),
            (crate::Ident::new("c"), RuntimeValue::Number(4.into())),
        ])))
    );
}

#[rstest]
#[case::array_break_value(r#"loop [...(break: "s")] end"#, "s")]
#[case::dict_break_value(r#"loop {...(break: "s")} end"#, "s")]
#[case::array_break_with_later_element(
    r#"var n = 0 | while (n < 3): n += 1 | [...(if (n == 2): break: "s" else: [n]), 1] end"#,
    "s"
)]
#[case::array_continue(
    "var n = 0 | while (n < 3): n += 1 | [...(if (n == 3): continue else: [n]), 1] end",
    "[2, 1]"
)]
#[case::spread_error_before_later_break(r#"loop try: [...1, break: "s"] catch: break: "caught" end"#, "caught")]
fn loop_flow_inside_a_spread(#[case] code: &str, #[case] expected: &str) {
    assert_eq!(run(code).to_string(), expected);
}

fn run_with_prelude(code: &str) -> RuntimeValue {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let compiled =
        compiler::compile_program_with_builtin_prelude(&program, token_arena, ModuleLoader::new(StdModuleResolver))
            .unwrap();
    match interpreter::run_with_globals(
        &compiled,
        RuntimeValue::None,
        &HostFunctions::default(),
        None,
        Options::default().max_call_stack_depth,
        &[],
    ) {
        Ok(v) => v,
        Err(e) => panic!("{e}"),
    }
}

/// A named function reaches itself from a nested closure without capturing its own defining
/// cell, which would be a reference cycle that is never freed.
#[test]
fn recursive_def_does_not_capture_its_own_cell() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("def f(n): fn(): f(n);; | 1", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert_eq!(compiled.chunks[0].static_closures.len(), 1);
    assert!(compiled.chunks[0].static_closures[0].upvalues.is_none());
    assert!(
        compiled.chunks[2]
            .upvalue_names
            .iter()
            .any(|name| *name == crate::Ident::new("f"))
    );
}

#[rstest]
#[case::nested("def f(n): if (n == 0): 0 else: do let g = fn(): f(n - 1); | 1 + g() end; | f(5)", 5)]
#[case::two_levels(
    "def f(n): if (n == 0): 0 else: do let g = fn(): fn(): f(n - 1);; | let h = g() | 1 + h() end; | f(4)",
    4
)]
#[case::escaped("def f(n): fn(): n + 1;; | let g = f(1) | g()", 2)]
#[case::escaped_recursion(
    "def f(n): fn(): if (n == 0): 0 else: do let g = f(n - 1) | 1 + g() end;; | let g = f(3) | g()",
    3
)]
#[case::in_default("def f(n, g = fn(): f;): if (n == 0): 0 else: 1 + f(n - 1); | f(3)", 3)]
#[case::in_try(
    "def f(n): if (n == 0): 0 else: try: do let g = fn(): f(n - 1); | 1 + g() end catch: -1; | f(3)",
    3
)]
fn recursion_through_nested_closure(#[case] code: &str, #[case] expected: usize) {
    assert_eq!(
        run_with_call_depth_limit(code, 1_000).unwrap(),
        RuntimeValue::from(expected)
    );
}

/// Defaults and variadics rule out the fixed-call opcodes, but a self call must still not
/// capture the function's own defining cell.
#[test]
fn recursive_def_with_defaults_does_not_capture_its_own_cell() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        "def f(n, acc = 0): if (n <= 0): acc else: f(n - 1, acc + n); | f(3)",
        Shared::clone(&token_arena),
    )
    .unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(compiled.chunks[1].upvalue_names.is_empty());
}

#[rstest]
#[case::default("def f(n, acc = 0): if (n <= 0): acc else: f(n - 1, acc + n); | f(4)", 10)]
#[case::default_omitted("def f(n, acc = 5): if (n <= 0): acc else: f(n - 1); | f(3)", 5)]
#[case::variadic("def f(n, *rest): if (n <= 0): len(rest) else: f(n - 1, 1, 2); | f(3)", 2)]
fn recursion_with_non_fixed_arity(#[case] code: &str, #[case] expected: usize) {
    assert_eq!(
        run_with_call_depth_limit(code, 1_000).unwrap(),
        RuntimeValue::from(expected)
    );
}

#[test]
fn non_capturing_closures_use_chunk_static_storage() {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("let f = fn(x): x + 1; | f(2)", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert_eq!(compiled.chunks[0].static_closures.len(), 1);
    assert!(compiled.chunks[0].static_closures[0].upvalues.is_none());
    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::MakeStaticClosure(StaticClosureIdx(0))))
    );
    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::CallStaticExact1(_)))
    );
    assert_eq!(compiled.chunks[1].param_shape.fixed_required_arity(), Some(1));
}

#[test]
fn local_binary_expressions_use_compact_bytecode() {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("let f = fn(x): x * 2; | f(2)", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[1]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::ReturnBinaryLocalNumberConst { .. }))
    );
}

#[test]
fn loop_header_comparisons_use_a_compact_branch_opcode() {
    use super::bytecode::{BinaryOp, OpCode};

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("var i = 3 | while(i > 0): i -= 1; | i", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::JumpIfFalseLocalNumberConst { op: BinaryOp::Gt, .. }))
    );
    // A loop that only ends through its condition keeps no accumulator slot.
    assert!(
        !compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::SetLocalAndCopyAndJump { .. }))
    );
    assert_eq!(
        run("var i = 3 | while(i > 0): i -= 1; | i"),
        RuntimeValue::Number(0.into())
    );
}

#[test]
fn loop_with_break_keeps_its_accumulator() {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        "var i = 3 | while(i > 0): i -= 1 | if (i == 1): break else: None; | i",
        Shared::clone(&token_arena),
    )
    .unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::SetLocalAndCopyAndJump { .. }))
    );
}

/// The expected values are what the loop evaluated to before loops without `break` or `continue`
/// stopped keeping an accumulator.
#[rstest]
#[case::while_value_is_the_last_body_value(
    "def f(): var i = 0 | let r = while (i < 3): i = i + 1 | i * 7 end | r; | f()",
    "21"
)]
#[case::until_value_is_the_last_body_value(
    "def f(): var i = 0 | let r = until (i > 2): i = i + 1 | i * 7 end | r; | f()",
    "21"
)]
#[case::while_that_never_runs_is_none("var i = 5 | var r = while (i < 3): i = i + 1; | r == None", "true")]
#[case::until_that_never_runs_is_none("var i = 9 | var r = until (i >= 3): i = i + 1; | r == None", "true")]
#[case::body_sees_the_previous_value(
    "def f(): var n = 0 | 1 | let r = while (n < 3): n = n + 1 | . + 1 end | r; | f()",
    "4"
)]
#[case::condition_sees_the_previous_value(
    "def f(): var n = 0 | 0 | let r = while (. < 3): n = n + 1 | n end | r; | f()",
    "3"
)]
#[case::first_body_sees_the_input("def f(): var n = 0 | 0 | let r = while (n < 3): n = n + 1 | . end | r; | f()", "0")]
#[case::condition_declaring_a_binding(
    "def f(): var i = 0 | let r = while (let x = i | x < 3): i = i + 1 | i end | r; | f()",
    "3"
)]
#[case::nested_while(
    "def f(): var i = 0 | var s = 0 | while (i < 3): var j = 0 | while (j < 3): s += 1 | j += 1 end | i += 1 end | s; | f()",
    "9"
)]
#[case::condition_with_side_effect(
    "def f(): var n = 0 | var i = 0 | def tick(): n += 1 | n; | while (tick() < 4): i += 1 end | [i, n]; | f()",
    "[3, 4]"
)]
#[case::empty_range_result_is_input("def f(): var i = 10 | while (i < 3): i += 1 end | i; | f()", "10")]
#[case::until_with_pipe_value("def f(): var i = 0 | until (i == 3): i += 1 | i * 2 end; | f()", "6")]
#[case::condition_reads_self_and_a_variable(
    "def f(): var i = 0 | 0 | let r = while (i < 3 && . < 100): i += 1 | . + 50 end | [i, r]; | f()",
    "[2, 100]"
)]
#[case::condition_or_with_a_string_body(
    "def f(): var i = 0 | 0 | let r = while (i < 3 || false): i += 1 | \"x\" end | [i, r]; | f()",
    "[3, \"x\"]"
)]
#[case::condition_builds_an_array(
    "def f(): var i = 0 | 0 | let r = while (len([i, .]) < 3 && i < 3): i += 1 | i end | [i, r]; | f()",
    "[3, 3]"
)]
#[case::condition_is_an_if(
    "def f(): var i = 0 | 0 | let r = while (if (. == 0): i < 3 else: i < 3): i += 1 | i + 1 end | [i, r]; | f()",
    "[3, 4]"
)]
#[case::condition_calls_a_builtin(
    "def f(): var i = 0 | 0 | let r = while (to_number(i) < 3): i += 1 | i end | [i, r]; | f()",
    "[3, 3]"
)]
#[case::body_nests_the_previous_value(
    "def f(): var i = 0 | 0 | let r = while (i < 3): i += 1 | [i, .] end | [i, r]; | f()",
    "[3, [3, [2, [1, 0]]]]"
)]
#[case::condition_compares_self(
    "def f(): var i = 0 | 0 | let r = while (. < 10): i += 1 | . + 3 end | [i, r]; | f()",
    "[4, 12]"
)]
#[case::body_branches_on_self(
    "def f(): var i = 0 | 0 | let r = while (i < 3 && . < 100): i += 1 | if (. == 0): 7 else: . * 2 end | [i, r]; | f()",
    "[3, 28]"
)]
#[case::body_wraps_self_each_time(
    "def f(): var i = 0 | 0 | let r = while (i < 4): i += 1 | [.] end | [i, r]; | f()",
    "[4, [[[[0]]]]]"
)]
#[case::if_in_the_body(
    "def f(): var i = 0 | var s = 0 | let r = while (i < 5): (if (i % 2 == 0): s += i) | i = i + 1 | [s, i] end | r; | f()",
    "[6, 5]"
)]
fn loops_without_break_keep_their_value(#[case] code: &str, #[case] expected: &str) {
    let value = run_result(code).unwrap_or_else(|error| panic!("{code}: {error:?}"));
    assert_eq!(value.to_string(), expected, "{code}");
}

#[rstest]
#[case::add("1 + 2", "3")]
#[case::fraction("0.5 * 3", "1.5")]
#[case::negative_mod("-7 % 3", "-1")]
#[case::lt("1 < 2", "true")]
#[case::ge_equal("2 >= 2", "true")]
#[case::int_float_eq("1 == 1.0", "true")]
#[case::nested_operands("(1 + 2) * (3 - 1)", "6")]
#[case::number_plus_none("1 + None", "1")]
#[case::none_plus_number("None + 1", "1")]
#[case::none_operand("None < 1", "false")]
fn number_operands_on_the_stack(#[case] code: &str, #[case] expected: &str) {
    let value = run_result(code).unwrap_or_else(|error| panic!("{code}: {error:?}"));
    assert_eq!(value.to_string(), expected, "{code}");
}

#[rstest]
#[case::div("1 / (2 - 2)")]
#[case::modulo("5 % (1 - 1)")]
fn number_operands_on_the_stack_report_division_by_zero(#[case] code: &str) {
    assert!(run_result(code).is_err(), "{code}");
}

#[test]
fn local_return_preserves_auto_call_semantics() {
    // A function parameter can itself be callable, so its final expression carries
    // `MaybeAutoCall` before returning. The bytecode optimizer's direct `ReturnLocal`
    // coverage belongs in `bytecode::tests`, where the instruction shape is explicit.
    assert_eq!(
        run("let identity = fn(x): x; | identity(42)"),
        RuntimeValue::Number(42.into())
    );
}

#[test]
fn adding_a_function_to_a_none_local_keeps_the_auto_call() {
    assert_eq!(run("var g = None | g += fn(): 7; | g"), RuntimeValue::Number(7.into()));
}

#[test]
fn local_constant_assignment_uses_update_opcode() {
    use super::bytecode::{BinaryOp, OpCode};

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("var x = 1 | x += 2 | x", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::UpdateLocalNumberConst { op: BinaryOp::Add, .. }))
    );
    assert_eq!(run("var x = 1 | x += 2 | x"), RuntimeValue::Number(3.into()));
}

#[rstest]
#[case::add("+=", 9.0)]
#[case::subtract("-=", 3.0)]
#[case::multiply("*=", 18.0)]
#[case::divide("/=", 2.0)]
#[case::modulo("%=", 0.0)]
fn numeric_local_constant_updates_preserve_results(#[case] operator: &str, #[case] expected: f64) {
    assert_eq!(
        run(&format!("var value = 6 | value {operator} 3 | value")),
        RuntimeValue::Number(expected.into())
    );
}

#[rstest]
#[case::const_suffix(r#"var s = "a" | s += "b" | s"#, "ab")]
#[case::local_suffix(r#"var s = "a" | var t = "b" | s += t | s"#, "ab")]
#[case::number_suffix(r#"var s = "a" | s += to_string(1) | s"#, "a1")]
#[case::self_suffix(r#"var s = "ab" | s += s | s"#, "abab")]
#[case::repeated(r#"var s = "" | var i = 0 | while(i < 3): s += "x" | i += 1; | s"#, "xxx")]
#[case::repeated_number_suffix(r#"var s = "" | var i = 0 | while(i < 3): s += to_string(1) | i += 1; | s"#, "111")]
#[case::alias_keeps_original(r#"var a = "x" | var b = a | b += "y" | a"#, "x")]
#[case::alias_receives_suffix(r#"var a = "x" | var b = a | b += "y" | b"#, "xy")]
#[case::array_element_unchanged(r#"var a = "x" | var xs = [a] | a += "y" | xs[0]"#, "x")]
#[case::captured_local(r#"var s = "a" | def f(): s += "b"; | f() | s"#, "ab")]
fn string_local_append_preserves_value_semantics(#[case] code: &str, #[case] expected: &str) {
    assert_eq!(run(code), RuntimeValue::from(expected));
}

#[rstest]
#[case::const_number(r#"var s = "a" | s += 1 | s"#)]
#[case::local_number(r#"var s = "a" | var n = 1 | s += n | s"#)]
fn string_local_rejects_number_operand(#[case] code: &str) {
    assert!(run_result(code).is_err(), "{code}");
}

#[rstest]
#[case::set_element("var a = [1, 2] | a[0] = 9 | a == [9, 2]")]
#[case::grows_with_none("var a = [1] | a[2] = 9 | a == [1, None, 9]")]
#[case::dict_string_key(r#"var d = {"a": 1} | d["b"] = 2 | d == {"a": 1, "b": 2}"#)]
#[case::dict_overwrite(r#"var d = {"a": 1} | d["a"] = 2 | d == {"a": 2}"#)]
#[case::compound_assign("var a = [1, 2] | a[1] += 5 | a == [1, 7]")]
#[case::repeated("var a = [0, 0, 0] | var i = 0 | while(i < 3): a[i] = i + 1 | i += 1; | a == [1, 2, 3]")]
#[case::value_reads_target("var a = [1, 2] | a[0] = a[1] + 1 | a == [3, 2]")]
#[case::value_is_target("var a = [1] | a[0] = a | a == [[1]]")]
#[case::alias_keeps_original("var a = [1, 2] | var b = a | b[0] = 9 | a == [1, 2]")]
#[case::alias_receives_update("var a = [1, 2] | var b = a | b[0] = 9 | b == [9, 2]")]
#[case::nested_copy_unchanged("var a = [1] | var xs = [a] | a[0] = 2 | xs == [[1]]")]
#[case::captured_local("var a = [1, 2] | def f(): a[0] = 9; | f() | a == [9, 2]")]
#[case::captured_by_closure_then_set("var a = [1, 2] | def f(): a; | a[0] = 9 | f() == [9, 2]")]
#[case::captured_local_sees_update("var a = [1, 2] | var g = fn(): a; | a[1] = 7 | g() == [1, 7]")]
#[case::captured_local_alias_keeps_original(
    "var a = [1, 2] | var b = a | var g = fn(): a; | a[0] = 9 | b == [1, 2] && g() == [9, 2]"
)]
#[case::upvalue_dict_set(r#"var d = {} | def f(i): d[to_string(i)] = i; | f(1) | f(2) | d == {"1": 1, "2": 2}"#)]
#[case::captured_nested_set("var a = [[1, 2], [3]] | var g = fn(): a; | a[0][1] = 9 | g() == [[1, 9], [3]]")]
#[case::captured_nested_alias_keeps_original(
    "var a = [[1]] | var b = a | var g = fn(): a; | a[0][0] = 9 | b == [[1]] && a == [[9]]"
)]
#[case::captured_path_add(r#"var d = {"k": [1]} | var g = fn(): d; | d["k"] += [2] | g() == {"k": [1, 2]}"#)]
#[case::captured_path_add_number(r#"var d = {"k": 1} | var g = fn(): d; | d["k"] += 2 | g() == {"k": 3}"#)]
#[case::upvalue_nested_set(r#"var d = {"k": [0, 0]} | def f(i): d["k"][i] = 5; | f(1) | d == {"k": [0, 5]}"#)]
#[case::upvalue_path_add(
    r#"var d = {"k": []} | def f(i): d["k"] += [to_string(i)]; | f(1) | f(2) | d == {"k": ["1", "2"]}"#
)]
#[case::upvalue_path_add_number(r#"var d = {"k": 1} | def f(): d["k"] += 2; | f() | f() | d == {"k": 5}"#)]
#[case::upvalue_nested_alias_keeps_original(
    "var a = [[0]] | var b = a | def f(): a[0][0] = 5; | f() | b == [[0]] && a == [[5]]"
)]
#[case::upvalue_array_set("var a = [0, 0] | def f(i): a[i] = 5; | f(1) | a == [0, 5]")]
#[case::upvalue_alias_keeps_original(
    "var a = [0, 0] | var b = a | def f(): a[0] = 5; | f() | b == [0, 0] && a == [5, 0]"
)]
#[case::upvalue_index_evaluated_before_target_read(
    "var a = [0] | def k(): do a[0] = 9 | 0 end; | def f(): a[k()] = a[0] + 1; | f() | a == [10]"
)]
#[case::upvalue_grows_array("var a = [1] | def f(): a[3] = 9; | f() | a == [1, None, None, 9]")]
#[case::generator_self_reference_upvalue_set(
    "var a = [0] | def g(): yield: 1 | a[0] = 5; | let s = g() | a[0] = s | next(s) | get(next(s), \"done\") == true"
)]
#[case::generator_self_reference_upvalue_path_set(
    "var d = {\"k\": [0]} | def g(): yield: 1 | d[\"k\"][0] = 5; | let s = g() | d[\"k\"] = [s] | next(s) | get(next(s), \"done\") == true"
)]
#[case::generator_self_reference_upvalue_path_add(
    "var d = {\"k\": 1} | def g(): yield: 1 | d[\"k\"] += 2; | let s = g() | d[\"j\"] = s | next(s) | get(next(s), \"done\") == true"
)]
#[case::ignores_user_defined_set("def set(x, k, v): 0; | var a = [1] | a[0] = 2 | a == [2]")]
#[case::explicit_set_call("var a = [1, 2] | a = set(a, 0, 9) | a == [9, 2]")]
#[case::set_assign_dict(r#"var d = {"a": 1} | d = set(d, "b", 2) | d == {"a": 1, "b": 2}"#)]
#[case::set_assign_alias_keeps_original("var a = [1, 2] | var b = a | a = set(a, 0, 9) | b == [1, 2] && a == [9, 2]")]
#[case::set_assign_other_target("var a = [1] | var b = [5] | a = set(b, 0, 2) | a == [2] && b == [5]")]
#[case::set_assign_value_reads_target("var a = [1, 2] | a = set(a, 0, a[1] + 1) | a == [3, 2]")]
#[case::set_assign_user_defined_set("def set(x, k, v): 0; | var a = [1] | a = set(a, 0, 2) | a == 0")]
fn index_assignment_updates_local_in_place_preserving_value_semantics(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::from(true));
}

#[rstest]
#[case::upvalue_array_string_key(r#"var a = [1] | def f(): a["x"] = 1; | f()"#)]
#[case::upvalue_dict_number_key("var d = {} | def f(): d[1] = 2; | f()")]
#[case::upvalue_number_target("var a = 1 | def f(): a[0] = 1; | f()")]
#[case::upvalue_string_target(r#"var a = "ab" | def f(): a[0] = "c"; | f()"#)]
#[case::captured_local_string_key(r#"var a = [1] | var g = fn(): a; | a["x"] = 1"#)]
fn index_assignment_to_captured_variable_rejects_invalid_operands(#[case] code: &str) {
    assert!(run_result(code).is_err(), "{code}");
}

#[test]
fn index_assignment_yields_pipeline_input() {
    assert_eq!(run(r#""x" | var a = [1, 2] | a[0] = 9"#), RuntimeValue::from("x"));
}

#[rstest]
#[case::array_in_array("var a = [[1, 2], [3]] | a[0][1] = 9 | a == [[1, 9], [3]]")]
#[case::dict_in_array(r#"var a = [{"k": 1}] | a[0]["k"] = 2 | a == [{"k": 2}]"#)]
#[case::array_in_dict(r#"var d = {"xs": [1, 2]} | d["xs"][0] = 9 | d == {"xs": [9, 2]}"#)]
#[case::three_levels("var a = [[[1]]] | a[0][0][0] = 2 | a == [[[2]]]")]
#[case::grows_inner("var a = [[1]] | a[0][2] = 9 | a == [[1, None, 9]]")]
#[case::compound_assign("var a = [[1, 2]] | a[0][1] += 5 | a == [[1, 7]]")]
#[case::alias_keeps_original("var a = [[1, 2]] | var b = a | b[0][0] = 9 | a == [[1, 2]]")]
#[case::inner_alias_keeps_original("var a = [[1, 2]] | var r = a[0] | a[0][0] = 9 | r == [1, 2]")]
fn nested_index_assignment_updates_inner_collection(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::from(true), "{code}");
}

#[test]
fn nested_assignment_calls_a_user_defined_set() {
    assert_eq!(
        run("def set(container, key, value): 42; | var a = [[1]] | a[0][0] = 7 | a"),
        run("[42]")
    );
}

#[rstest]
#[case::at_limit(255, true)]
#[case::over_limit(256, false)]
fn assignment_path_depth_limit(#[case] depth: usize, #[case] ok: bool) {
    // The innermost containers are missing, so a valid path fails at runtime too; only the
    // compile-time rejection differs, so compare against the message.
    let code = format!("var a = 0 | a{} = 1", "[0]".repeat(depth));
    let message = format!("{:?}", run_result(&code));
    assert_eq!(message.contains("deeper than 255"), !ok, "depth {depth}");
}

#[rstest]
#[case::call_base("def f(): [1]; | f()[0] = 2")]
#[case::literal_base("[[1]][0][0] = 2")]
fn nested_index_assignment_rejects_non_variable_roots(#[case] code: &str) {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    assert!(crate::parse(code, token_arena).is_err(), "{code}");
}

#[rstest]
#[case::non_collection("var a = 1 | a[0] = 2")]
#[case::string_target(r#"var a = "ab" | a[0] = "x""#)]
#[case::array_with_string_key(r#"var a = [1] | a["k"] = 2"#)]
#[case::fractional_index("var a = [1] | a[0.5] = 2")]
#[case::index_over_limit("var a = [1] | a[16777216] = 2")]
#[case::immutable("let a = [1] | a[0] = 2")]
fn index_assignment_rejects_invalid_targets(#[case] code: &str) {
    assert!(run_result(code).is_err(), "{code}");
}

#[rstest]
#[case::index_assignment(
    "var a = range(0, 999999) + range(0, 999999) | a[1500000] = 7 | a[1500000] == 7 && len(a) == 2000000"
)]
#[case::set_builtin("let a = range(0, 999999) + range(0, 999999) | set(a, 1500000, 7)[1500000] == 7")]
#[case::insert_builtin("let a = range(0, 999999) + range(0, 999999) | len(insert(a, 1500000, 7)) == 2000001")]
#[case::concatenation("len(range(0, 999999) + range(0, 999999) + [1]) == 2000001")]
fn arrays_longer_than_the_allocation_limit_can_be_updated_in_place(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::from(true), "{code}");
}

#[test]
fn failed_index_assignment_keeps_local_intact() {
    assert_eq!(
        run("var a = [1, 2] | (try: a[16777216] = 9 catch: None) | a == [1, 2]"),
        RuntimeValue::from(true)
    );
}

#[rstest]
#[case::nested_array_element("var a = [1] | a += [[2]] | a == [1, [2]]")]
#[case::array_literal_spread("var a = [1] | a += [2, 3] | a == [1, 2, 3]")]
#[case::computed_array("var a = [1] | var i = 2 | a += [i, i + 1] | a == [1, 2, 3]")]
#[case::scalar_element("var a = [1] | a += [2] | a == [1, 2]")]
#[case::none_element("var a = [1] | a += None | a == [1]")]
#[case::repeated("var a = [] | var i = 0 | while(i < 4): a += [i] | i += 1; | a == [0, 1, 2, 3]")]
#[case::self_append("var a = [1, 2] | a += a | a == [1, 2, 1, 2]")]
#[case::alias_keeps_original("var a = [1] | var b = a | b += [2] | a == [1]")]
#[case::alias_receives_suffix("var a = [1] | var b = a | b += [2] | b == [1, 2]")]
#[case::nested_copy_unchanged("var a = [1] | var xs = [a] | a += [2] | xs == [[1]]")]
#[case::captured_local("var a = [1] | def f(): a += [2]; | f() | a == [1, 2]")]
#[case::dict(r#"var a = {"x": 1} | var b = a | b += {"y": 2} | a == {"x": 1} && b == {"x": 1, "y": 2}"#)]
#[case::bytes(r#"var a = b"x" | var b = a | b += b"y" | a == b"x" && b == b"xy""#)]
#[case::captured_dict(r#"var a = {"x": 1} | def f(): a += {"y": 2}; | f() | a == {"x": 1, "y": 2}"#)]
#[case::string_from_expression(r#"var s = "a" | s += upcase("b") | s == "aB""#)]
#[case::number_from_expression("var n = 1 | n += 2 * 3 | n == 7")]
#[case::string_number_expression(r#"var s = "a" | s += to_string(1 + 2) | s == "a3""#)]
#[case::unsupported_operands_fall_back("var n = None | n += 1 | n == 1")]
fn add_assignment_appends_to_local_in_place_preserving_value_semantics(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::from(true), "{code}");
}

#[rstest]
#[case::fold_array(
    "def fold(xs, init, f): var acc = init | var i = 0 | while (i < len(xs)): acc = f(acc, xs[i]) | i += 1; | acc; | fold([1, 2, 3], [], fn(acc, x): acc + [x * 2];) == [2, 4, 6]"
)]
#[case::fold_string(r#"def fold(xs, init, f): var acc = init | var i = 0 | while (i < len(xs)): acc = f(acc, xs[i]) | i += 1; | acc; | fold(["a", "b"], "", fn(acc, x): acc + x;) == "ab""#)]
#[case::fold_dict_field(r#"def fold(xs, init, f): var acc = init | var i = 0 | while (i < len(xs)): acc = f(acc, xs[i]) | i += 1; | acc; | fold([1, 2], {"xs": []}, fn(st, x): {"xs": st["xs"] + [x]};) == {"xs": [1, 2]}"#)]
#[case::fold_keeps_shared_init(
    "def fold(xs, init, f): var acc = init | var i = 0 | while (i < len(xs)): acc = f(acc, xs[i]) | i += 1; | acc; | let init = [0] | let r = fold([1, 2], init, fn(acc, x): acc + [x];) | init == [0] && r == [0, 1, 2]"
)]
#[case::let_alias_keeps_original("let a = [1] | let b = a + [2] | a == [1] && b == [1, 2]")]
#[case::argument_keeps_original("let a = [1] | def f(v): v + [9]; | let b = f(a) | a == [1] && b == [1, 9]")]
#[case::closure_keeps_captured("let a = [1] | let f = fn(x): a + [x]; | f(2) == [1, 2] && f(3) == [1, 3] && a == [1]")]
#[case::nested_keeps_original("let a = [1] | let xs = [a] | let b = xs[0] + [2] | xs == [[1]] && b == [1, 2]")]
#[case::scalar_element("let a = [1] | a + [2] == [1, 2] && a == [1]")]
#[case::none_element("[1] + None == [1]")]
#[case::string_number(r#""n" + to_string(1) == "n1""#)]
#[case::self_append("let a = [1] | a + a == [1, 1]")]
#[case::unsupported_falls_back("None + 1 == 1")]
fn binary_add_reuses_unshared_left_side_preserving_value_semantics(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::from(true), "{code}");
}

#[rstest]
#[case::array("var a = [] | def f(x): a += [x]; | f(1) | f(2) | a == [1, 2]")]
#[case::string(r#"var s = "a" | def f(x): s += x; | f("b") | f("c") | s == "abc""#)]
#[case::number("var n = 1 | def f(x): n += x; | f(2) | f(3) | n == 6")]
#[case::fn_literal("var a = [] | var f = fn(x): a += [x]; | f(1) | f(2) | a == [1, 2]")]
#[case::self_append("var a = [1, 2] | def f(): a += a; | f() | a == [1, 2, 1, 2]")]
#[case::rhs_reads_variable("var a = [1] | def f(): a += [len(a)]; | f() | f() | a == [1, 1, 2]")]
#[case::alias_keeps_original("var a = [1] | var b = a | def f(): a += [2]; | f() | b == [1] && a == [1, 2]")]
#[case::alias_taken_inside(
    "var a = [1] | var seen = [] | def f(): seen += [a] | a += [2]; | f() | f() | seen == [[1], [1, 2]]"
)]
#[case::unsupported_operands_fall_back("var n = None | def f(): n += 1; | f() | n == 1")]
#[case::two_levels("var a = [] | def f(): def g(x): a += [x]; | g(1) | g(2); | f() | a == [1, 2]")]
#[case::try_body("var a = [] | (try: do a += [1] | error(\"x\") end catch: a += [2]) | a == [1, 2]")]
#[case::loop_in_closure(
    "var a = [] | def f(n): var i = 0 | while (i < n): a += [i] | i += 1 end; | f(3) | a == [0, 1, 2]"
)]
fn add_assignment_appends_to_captured_variable_preserving_value_semantics(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::from(true), "{code}");
}

#[rstest]
#[case::array_array("var a = range(0, 999999) | def f(): a += [1, 2]; | f() | len(a) == 1000002")]
#[case::array_element("var a = range(0, 999999) | def f(): a += [1]; | f() | len(a) == 1000001")]
fn add_assignment_to_captured_variable_grows_past_the_allocation_limit(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::from(true), "{code}");
}

#[test]
fn failed_add_assignment_keeps_captured_variable_intact() {
    assert_eq!(
        run(r#"var s = "ab" | def f(): s += {}; | (try: f() catch: None) | s == "ab""#),
        RuntimeValue::from(true)
    );
}

#[rstest]
#[case::add_assign_array("var a = [1] | def g(): a = [9] | [0]; | def f(): a = a + g(); | f() | a == [1, 0]")]
#[case::compound_array("var a = [1] | def g(): a = [9] | [0]; | def f(): a += g(); | f() | a == [1, 0]")]
#[case::number("var x = 1 | def g(): x = 10 | 0; | def f(): x += g(); | f() | x == 1")]
#[case::through_builtin_argument("var a = [1] | def g(): a = [9] | 0; | def f(): a += [g()]; | f() | a == [1, 0]")]
#[case::through_fn_literal("var a = [1] | var g = fn(): a = [9] | [0]; | def f(): a += g(); | f() | a == [1, 0]")]
fn captured_variable_is_read_before_operands_that_call_user_code_run(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::from(true), "{code}");
}

#[rstest]
#[case::array("var a = [] | def f(x): a += [x]; | f(1)", true)]
#[case::compound_with_builtin_call(r#"var s = "" | def f(x): s += upcase(x); | f("a")"#, true)]
#[case::user_function_in_operand("var a = [] | def g(): [1]; | def f(): a += g(); | f()", false)]
#[case::closure_call_in_operand("var a = [] | def f(g): a += g(); | f(fn(): [1];)", false)]
#[case::immutable_binding_untouched("let a = [] | def f(): a; | f()", false)]
fn add_assignment_to_captured_variable_compiles_to_in_place_opcode(#[case] code: &str, #[case] expected: bool) {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = parse(code, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert_eq!(
        compiled
            .chunks
            .iter()
            .flat_map(|chunk| chunk.code.iter())
            .any(|op| matches!(op, super::bytecode::OpCode::AddAssignUpvalue(_))),
        expected,
        "{:?}",
        compiled.chunks
    );
}

#[rstest]
#[case::closure_sees_appended_value("var a = [] | def n(): len(a); | a += [1] | a += [2] | n() == 2")]
#[case::closure_appends_too("var a = [] | def f(x): a += [x]; | a += [1] | f(2) | a += [3] | a == [1, 2, 3]")]
#[case::alias_keeps_original("var a = [1] | var b = a | def n(): len(a); | a += [2] | b == [1] && n() == 2")]
#[case::string(r#"var s = "a" | def n(): len(s); | s += "b" | s += "c" | n() == 3"#)]
#[case::self_append("var a = [1] | def n(): len(a); | a += a | n() == 2")]
#[case::unsupported_operands_fall_back("var x = None | def n(): x; | x += 1 | n() == 1")]
#[case::while_loop("var a = [] | var i = 0 | def n(): len(a); | while (i < 3): a += [i] | i += 1 end | n() == 3")]
fn add_assignment_appends_to_local_captured_by_a_closure_preserving_value_semantics(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::from(true), "{code}");
}

#[rstest]
#[case::div_literal("1 / 1e-17 == 1e17")]
#[case::div_decimal_literal("1 / 0.000000000000000001 > 9.9e17")]
#[case::div_locals("let a = 1 | let b = 1e-17 | a / b == 1e17")]
#[case::div_local_const("let a = 1 | a / 1e-17 == 1e17")]
#[case::div_const_local("let b = 1e-17 | 1 / b == 1e17")]
#[case::div_assign("var a = 1 | a /= 1e-17 | a == 1e17")]
#[case::div_builtin("div(1, 1e-17) == 1e17")]
#[case::div_by_rounding_error("1 / (0.1 + 0.2 - 0.3) > 1e15")]
#[case::div_negative("1 / -1e-17 == -1e17")]
#[case::div_smallest_normal("1 / 2.2250738585072014e-308 > 1e307")]
#[case::div_overflows_to_infinity("1e300 / 1e-300 == infinite()")]
#[case::mod_literal("5 % 1e-17 < 1e-17")]
#[case::mod_locals("let a = 5 | let b = 1e-17 | a % b < 1e-17")]
#[case::mod_assign("var a = 5 | a %= 1e-17 | a < 1e-17")]
#[case::mod_builtin("mod(5, 1e-17) < 1e-17")]
fn dividing_by_a_tiny_non_zero_number_is_not_a_zero_division(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::from(true), "{code}");
}

#[rstest]
#[case::sub_numeric_string(r#""5" - 1"#)]
#[case::sub_dict(r#"3 - {"a": 1}"#)]
#[case::sub_bool("true - 1")]
#[case::sub_string_none(r#""a" - None"#)]
#[case::sub_assign(r#"var a = "5" | a -= 1"#)]
#[case::mul_strings(r#""5" * "2""#)]
#[case::mul_array_dict(r#"[1] * {"a": 1}"#)]
#[case::div_numeric_strings(r#""6" / "2""#)]
#[case::div_bool("true / 1")]
#[case::mod_numeric_string(r#""7" % 2"#)]
fn arithmetic_does_not_convert_operands(#[case] code: &str) {
    assert!(run_result(code).is_err(), "{code}");
}

#[rstest]
#[case::sub_right_none("3 - None == 3")]
#[case::sub_left_none("None - 1 == -1")]
#[case::sub_both_none("is_none(None - None)")]
#[case::mul_right_none("is_none(2 * None)")]
#[case::mul_left_none("is_none(None * -1)")]
#[case::div_none("is_none(None / 0)")]
#[case::mod_none("is_none(5 % None)")]
#[case::mul_repeat(r#"2 * "ab" == "abab""#)]
#[case::repeat_none("is_none(repeat(None, 3))")]
fn arithmetic_with_none_and_repetition(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::from(true), "{code}");
}

#[rstest]
#[case::huge("to_string(1e300) == \"1e300\"")]
#[case::huge_fraction("to_string(1.5e22) == \"1.5e22\"")]
#[case::just_below_the_cut_off("to_string(1e20) == \"100000000000000000000\"")]
#[case::at_the_cut_off("to_string(1e21) == \"1e21\"")]
#[case::computed("to_string(2 * 1e21) == \"2e21\"")]
#[case::tiny("to_string(1e-7) == \"1e-7\"")]
#[case::tiny_is_not_zero("to_string(1e-17) == \"1e-17\"")]
#[case::smallest("to_string(5e-324) == \"5e-324\"")]
#[case::just_above_the_cut_off("to_string(0.000001) == \"0.000001\"")]
#[case::negative("to_string(-1.5e-10) == \"-1.5e-10\"")]
#[case::interpolated_in_a_string("\"v=\" + to_string(1.5e22) == \"v=1.5e22\"")]
#[case::tiny_remainder_is_kept("5 % 3e-17 > 0")]
#[case::tiny_remainder_matches_fmod("5 % 1e-17 < 1e-17 && 5 % 1e-17 > 0")]
fn numbers_with_a_large_or_small_exponent_print_in_exponent_notation(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::from(true), "{code}");
}

#[rstest]
#[case::huge("1e300")]
#[case::huge_fraction("1.7976931348623157e308")]
#[case::tiny("1e-7")]
#[case::tiny_fraction("1.5e-10")]
#[case::smallest("5e-324")]
#[case::rounding_error("0.1 + 0.2 - 0.3")]
#[case::negative("-2.5e-12")]
fn printed_numbers_parse_back_to_the_same_value(#[case] code: &str) {
    assert_eq!(
        run(&format!("let x = {code} | to_number(to_string(x)) == x")),
        RuntimeValue::from(true),
        "{code}"
    );
}

#[rstest]
#[case::array_array("var a = range(0, 999999) | a += [1, 2] | len(a) == 1000002")]
#[case::array_element("var a = range(0, 999999) | a += [1] | len(a) == 1000001")]
fn add_assignment_grows_past_the_allocation_limit(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::from(true), "{code}");
}

#[rstest]
#[case::array_row("var m = [[1, 2], [3, 4]] | m[1][0] = 9 | m == [[1, 2], [9, 4]]")]
#[case::three_levels("var m = {\"a\": [[1]]} | m[\"a\"][0][0] = 2 | m == {\"a\": [[2]]}")]
#[case::dict_in_array("var m = [{\"k\": 1}] | m[0][\"k\"] = 2 | m[0][\"j\"] = 3 | m == [{\"k\": 2, \"j\": 3}]")]
#[case::variable_keys("var m = [[1, 2]] | var i = 0 | var j = 1 | m[i][j] = 5 | m == [[1, 5]]")]
#[case::negative_outer_index_counts_from_the_end("var m = [[1, 2], [3, 4]] | m[-1][0] = 9 | m == [[1, 2], [9, 4]]")]
#[case::grows_inner_array("var m = [[1]] | m[0][2] = 5 | len(m[0]) == 3")]
#[case::append_to_dict_array(
    "var d = {\"a\": []} | d[\"a\"] = d[\"a\"] + [1] | d[\"a\"] += [2, 3] | d == {\"a\": [1, 2, 3]}"
)]
#[case::append_to_nested_array("var m = [[1]] | m[0][0] = [1] | m[0][0] += [2] | m == [[[1, 2]]]")]
#[case::append_string("var d = {\"s\": \"a\"} | d[\"s\"] += \"b\" | d == {\"s\": \"ab\"}")]
#[case::add_number("var d = {\"n\": 1} | d[\"n\"] = d[\"n\"] + 2 | d == {\"n\": 3}")]
#[case::add_to_missing_key("var d = {} | d[\"n\"] += 2 | d == {\"n\": 2}")]
#[case::add_nested_number("var m = [[1]] | m[0][0] += 4 | m == [[5]]")]
#[case::shared_copy_is_not_changed("var a = [[1]] | var b = a | a[0][0] = 7 | b == [[1]] && a == [[7]]")]
#[case::shared_element_is_not_changed(
    "var d = {\"k\": [1]} | var e = d[\"k\"] | d[\"k\"] += [2] | e == [1] && d == {\"k\": [1, 2]}"
)]
#[case::value_reads_target("var m = [[1, 2]] | m[0][0] = len(m[0]) | m == [[2, 2]]")]
#[case::rhs_is_the_element("var d = {\"k\": [1]} | d[\"k\"] += d[\"k\"] | d == {\"k\": [1, 1]}")]
#[case::add_number_at_computed_index("var a = [1, 2, 3] | var r = 1 | var c = 1 | a[r + c] += 5 | a == [1, 2, 8]")]
#[case::add_fraction_at_computed_index("var a = [0.5, 1] | var i = 0 | a[i * 1] += 0.25 | a == [0.75, 1]")]
#[case::computed_index_is_evaluated_once(
    "var a = [0, 0, 0] | var k = 0 | a[k + 1] += 2 | a[k + 1] += 3 | a == [0, 5, 0]"
)]
#[case::computed_index_set_deep("var m = [[1, 2], [3, 4]] | var i = 1 | m[i - 1][i] = 9 | m == [[1, 9], [3, 4]]")]
#[case::computed_index_with_effectful_operand(
    "var a = [1, 1] | var b = [5, 6] | var i = 0 | a[i + 1] += b[i + 1] | a == [1, 7]"
)]
#[case::computed_index_past_the_end_extends("var a = [1] | var i = 0 | a[i + 2] += 1 | len(a) == 3 && a[2] == 1")]
#[case::computed_index_string_plus_string("var a = [\"1\"] | var i = 0 | a[i + 0] += \"x\" | a == [\"1x\"]")]
#[case::add_number_to_a_shared_copy_is_not_changed(
    "var a = [1, 2] | var b = a | var i = 0 | a[i + 1] += 1 | b == [1, 2] && a == [1, 3]"
)]
#[case::computed_negative_index("var a = [1, 2, 3] | var i = -1 | a[i + 0] += 1 | a == [1, 2, 4]")]
#[case::computed_string_key("var d = {\"ab\": 1} | var s = \"a\" | d[s + \"b\"] += 2 | d == {\"ab\": 3}")]
#[case::computed_missing_key_is_created(
    "var d = {\"ab\": 1} | var s = \"a\" | d[s + \"z\"] += 2 | d == {\"ab\": 1, \"az\": 2}"
)]
#[case::computed_key_nested_dict(
    "var d = {\"a\": {\"b\": 1}} | var k = \"a\" | d[k][\"b\"] += 1.5 | d == {\"a\": {\"b\": 2.5}}"
)]
#[case::in_function(
    "def f(n): var d = {\"a\": []} | var i = 0 | while (i < n): d[\"a\"] += [i] | i = i + 1 end | d; | f(3) == {\"a\": [0, 1, 2]}"
)]
fn nested_updates_change_only_the_target_path(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::from(true), "{code}");
}

#[rstest]
#[case::set_operand_not_run_after_failed_read("var m = 1 | m[0][0] = error(\"rhs\")", "cannot index")]
#[case::add_operand_not_run_after_failed_read("var m = 1 | m[0] += error(\"rhs\")", "cannot index")]
#[case::nested_add_operand_not_run_after_failed_read(
    "var m = {\"a\": 1} | m[\"a\"][0] += error(\"rhs\")",
    "cannot index"
)]
#[case::operand_error_surfaces_on_a_valid_path("var m = [[1]] | m[0][0] = error(\"rhs\")", "rhs")]
fn failed_path_read_comes_before_the_operand(#[case] code: &str, #[case] message: &str) {
    let error = format!("{:?}", run_result(code).unwrap_err());
    assert!(error.contains(message), "{code}: {error}");
}

#[test]
fn failed_path_read_does_not_run_the_operand() {
    assert_eq!(
        run("var log = [] | var m = 1 | def f(): log += [1] | 0; | (try: m[0][0] = f() catch: None) | log"),
        RuntimeValue::Array(Shared::new(Vec::new())),
    );
}

#[rstest]
#[case::missing_row("var m = [[1]] | m[5][0] = 1")]
#[case::missing_key("var d = {} | d[\"a\"][\"b\"] = 1")]
#[case::scalar_in_path("var d = {\"a\": 1} | d[\"a\"][\"b\"] = 2")]
#[case::missing_key_add("var d = {} | d[\"a\"][\"b\"] += 1")]
fn nested_updates_through_missing_or_scalar_entries_fail(#[case] code: &str) {
    assert!(run_result(code).is_err(), "{code}");
}

#[test]
fn failed_add_assignment_keeps_local_intact() {
    assert_eq!(
        run(r#"var s = "ab" | (try: s += {} catch: None) | s == "ab""#),
        RuntimeValue::from(true)
    );
}

#[rstest]
#[case::add_assign_number("var x = 1 | def f(): x = 10 | 0; | x = x + f() | x == 1")]
#[case::add_assign_array("var a = [1] | def f(): a = [9] | [0]; | a = a + f() | a == [1, 0]")]
#[case::add_assign_string(r#"var s = "a" | def f(): s = "z" | "b"; | s = s + f() | s == "ab""#)]
#[case::compound_add_assign("var x = 1 | def f(): x = 10 | 0; | x += f() | x == 1")]
#[case::right_operand_still_wins_when_called_first("var x = 1 | def f(): x = 10 | 0; | x = f() + x | x == 10")]
#[case::try_body("var x = 1 | x = x + (try: do x = 10 | 0 end catch: 0) | x == 1")]
fn local_updates_read_captured_local_before_operands_run(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::from(true), "{code}");
}

#[rstest]
#[case::value("var a = [1, 2] | def f(): a = [9, 9] | 5; | a[0] = f() | a == [5, 9]")]
#[case::key("var a = [1, 2] | def f(): a = [9, 9] | 1; | a[f()] = 7 | a == [9, 7]")]
#[case::path_value("var a = [[1, 2]] | def f(): a = [[9, 9]] | 5; | a[0][1] = f() | a == [[9, 5]]")]
#[case::path_inner_key("var a = [[1, 2]] | def f(): a = [[9, 9]] | 1; | a[0][f()] = 7 | a == [[9, 7]]")]
#[case::fn_literal("var a = [1, 2] | var g = fn(): a = [9, 9] | 5; | a[0] = g() | a == [5, 9]")]
#[case::changes_kept(
    "var d = {\"x\": 1} | def f(): d[\"y\"] = 2 | 3; | d[\"z\"] = f() | d == {\"x\": 1, \"y\": 2, \"z\": 3}"
)]
#[case::upvalue(
    "var d = {\"x\": 1} | def f(): d[\"y\"] = 2 | 3; | def g(): d[\"z\"] = f() | 0; | g() | d == {\"x\": 1, \"y\": 2, \"z\": 3}"
)]
fn index_assign_applies_to_the_current_value(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::from(true), "{code}");
}

#[rstest]
#[case::two_keys("var a = [[1, 2]] | var n = 0 | def k(): n = n + 1 | 0; | a[k()][1] = 7 | n == 1 && a == [[1, 7]]")]
#[case::inner_key("var a = [[1, 2]] | var n = 0 | def k(): n = n + 1 | 1; | a[0][k()] = 7 | n == 1 && a == [[1, 7]]")]
#[case::three_keys(
    "var a = {\"x\": [[1, 2]]} | var n = 0 | def k(): n = n + 1 | 0; | a[\"x\"][k()][k()] = 7 | n == 2 && a == {\"x\": [[7, 2]]}"
)]
#[case::array_ref_key("var a = [[1, 2]] | var ix = [0] | a[ix[0]][1] = 7 | a == [[1, 7]]")]
fn path_assign_evaluates_each_key_once(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::from(true), "{code}");
}

#[rstest]
#[case::nested_set_simple_operand_unchecked("var a = [[1]] | var i = 0 | a[0][0] = i", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::CheckPathLocal { .. }))]
#[case::path_add_simple_operand_unchecked("var d = {\"k\": []} | var i = 0 | d[\"k\"] += [i]", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::CheckPathLocal { .. }))]
#[case::add_array_operand_calls_user_code("var a = [1] | def f(): a; | a += f()", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::AddAssignLocal(_)))]
#[case::set_assign_captured("var a = [1] | def f(): a; | a = set(a, 0, 2)", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::SetIndexLocal(_)))]
#[case::set_assign_other_target("var a = [1] | var b = [2] | a = set(b, 0, 2)", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::SetIndexLocal(_)))]
fn captured_locals_skip_in_place_opcodes(#[case] code: &str, #[case] unexpected: fn(&super::bytecode::OpCode) -> bool) {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        !compiled
            .chunks
            .iter()
            .flat_map(|chunk| chunk.code.iter())
            .any(unexpected),
        "{:?}",
        compiled.chunks
    );
}

#[rstest]
#[case::index_set("var a = [1] | a[0] = 2", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::SetIndexLocal(_)))]
#[case::nested_set_array_key("var a = [[1]] | var ix = [0] | a[ix[0]][0] = 2", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::SetPathLocal { depth: 2, .. }))]
#[case::nested_set_call_key("var a = [[1]] | var k = 0 | a[abs(k)][0] = 2", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::SetPathLocal { depth: 2, .. }))]
#[case::nested_set_impure_key_captured("var a = [[1]] | def k(): a = [[9]] | 0; | a[k()][0] = 2", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::SetPathLocal { depth: 2, .. }))]
#[case::nested_set_user_call_key("var a = [[1]] | def k(): 0; | a[k()][0] = 2", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::SetPathLocal { depth: 2, .. }))]
#[case::nested_set("var a = [[1]] | a[0][0] = 2", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::SetPathLocal { depth: 2, .. }))]
#[case::nested_set_checked("var a = [[1]] | var f = fn(): 1; | a[0][0] = f()", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::CheckPathLocal { depth: 1, .. }))]
#[case::path_add_checked("var d = {\"k\": []} | var f = fn(): 1; | d[\"k\"] += [f()]", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::CheckPathLocal { depth: 1, .. }))]
#[case::nested_set_three("var a = {\"k\": [[1]]} | a[\"k\"][0][0] = 2", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::SetPathLocal { depth: 3, .. }))]
#[case::path_add_dict_array("var d = {\"k\": []} | d[\"k\"] = d[\"k\"] + [1]", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::AddAssignPathLocal { depth: 1, .. }))]
#[case::path_add_compound("var d = {\"k\": []} | d[\"k\"] += [1]", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::AddAssignPathLocal { depth: 1, .. }))]
#[case::path_add_nested("var d = {\"k\": [[1]]} | d[\"k\"][0] += [1]", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::AddAssignPathLocal { depth: 2, .. }))]
#[case::add_array("var a = [1] | a += [2]", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::AddAssignLocal(_)))]
#[case::add_array_used_before_own_binding("var a = [1] | def f(): a | var a = 2 | a; | a += [2]", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::AddAssignLocal(_)))]
#[case::add_array_captured_by_closure("var a = [1] | def f(): a; | a += [2]", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::AddAssignLocal(_)))]
#[case::set_assign_dict("var d = {} | d = set(d, \"a\", 1)", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::SetIndexLocal(_)))]
#[case::set_assign_array("var a = [1] | a = set(a, 0, 2)", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::SetIndexLocal(_)))]
#[case::set_assign_value_reads_same_local("var a = [1] | var i = 0 | a = set(a, i, a[i] + 1)", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::SetIndexLocal(_) | super::bytecode::OpCode::AddAssignPathLocal { .. }))]
#[case::index_set_other_function_param("var a = [1] | def f(a): a; | a[0] = 2", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::SetIndexLocal(_)))]
#[case::add_array_other_function_param("var a = [1] | def f(a): a; | a += [2]", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::AddAssignLocal(_)))]
#[case::index_set_other_function_local("var a = [1] | def f(): var a = [] | a; | a[0] = 2", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::SetIndexLocal(_)))]
#[case::add_array_other_function_local("var a = [1] | def f(): var a = [] | a; | a += [2]", |op: &super::bytecode::OpCode| matches!(op, super::bytecode::OpCode::AddAssignLocal(_)))]
fn local_collection_updates_compile_to_in_place_opcodes(
    #[case] code: &str,
    #[case] expected: fn(&super::bytecode::OpCode) -> bool,
) {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks.iter().flat_map(|chunk| chunk.code.iter()).any(expected),
        "{:?}",
        compiled.chunks
    );
}

#[rstest]
#[case::equal("==", true)]
#[case::not_equal("!=", false)]
#[case::less_than("<", false)]
#[case::less_than_or_equal("<=", true)]
#[case::greater_than(">", false)]
#[case::greater_than_or_equal(">=", true)]
fn numeric_local_constant_comparisons_preserve_results(#[case] operator: &str, #[case] expected: bool) {
    assert_eq!(
        run(&format!("var value = 3 | if (value {operator} 3): true else: false")),
        RuntimeValue::Boolean(expected)
    );
}

#[test]
fn numeric_constant_opcodes_fall_back_to_generic_values() {
    let input = RuntimeValue::String(Shared::new("item".to_string()));
    assert_eq!(
        run_with_input("var value = . | value *= 2 | value", input.clone(),),
        RuntimeValue::String(Shared::new("itemitem".to_string()))
    );
    assert_eq!(
        run_with_input("var value = . | if (value == 1): \"wrong\" else: value", input.clone()),
        input
    );
    assert_eq!(
        run("foreach(value, [\"item\"]): value * 2;"),
        RuntimeValue::Array(Shared::new(vec![RuntimeValue::String(Shared::new(
            "itemitem".to_string()
        ))]))
    );
    assert_eq!(
        run_with_input("let add_one = fn(value): value * 2; | add_one(.)", input.clone()),
        RuntimeValue::String(Shared::new("itemitem".to_string()))
    );
    assert_eq!(
        run_with_input("let value = . | let result = value * 2 | result", input),
        RuntimeValue::String(Shared::new("itemitem".to_string()))
    );
}

#[test]
fn numeric_local_constant_expressions_use_the_inline_opcode() {
    use super::bytecode::{BinaryOp, OpCode};

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        "let value = 2 | let result = value + 3 | result",
        Shared::clone(&token_arena),
    )
    .unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::BinaryLocalNumberConst { op: BinaryOp::Add, .. }))
    );
    assert_eq!(
        run("let value = 2 | let result = value + 3 | result"),
        RuntimeValue::Number(5.into())
    );
}

#[test]
fn constant_assignment_uses_set_local_const_opcode() {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("var x = 1 | x", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::SetLocalConst { .. }))
    );
    assert_eq!(run("var x = 1 | x"), RuntimeValue::Number(1.into()));
}

#[test]
fn local_constant_binary_return_uses_return_opcode() {
    use super::bytecode::{BinaryOp, OpCode};

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("let double = fn(x): x * 2; | double(3)", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(compiled.chunks.iter().any(|chunk| {
        chunk
            .code
            .iter()
            .any(|op| matches!(op, OpCode::ReturnBinaryLocalNumberConst { op: BinaryOp::Mul, .. }))
    }));
    assert_eq!(
        run("let double = fn(x): x * 2; | double(3)"),
        RuntimeValue::Number(6.into())
    );
}

#[test]
fn local_assignment_uses_local_update_opcode() {
    use super::bytecode::{BinaryOp, OpCode};

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("var x = 1 | var y = 2 | x += y | x", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::UpdateLocalLocal { op: BinaryOp::Add, .. }))
    );
    assert_eq!(
        run("var x = 1 | var y = 2 | x += y | x"),
        RuntimeValue::Number(3.into())
    );
}

#[rstest]
#[case::update_number("var x = 7 | var y = 2 | x %= y | x == 1")]
#[case::update_string("var s = \"a\" | var n = \"1\" | s += n | s == \"a1\"")]
#[case::update_array("var a = [1] | var b = [2] | a += b | a == [1, 2]")]
#[case::local_local_arithmetic("def f(a, b): a * b + a - b; | f(3, 4) == 11")]
#[case::local_local_mixed("def f(a, b): a + b; | f(\"x\", None) == \"x\"")]
#[case::local_const_arithmetic("def f(a): a * 1.5; | f(4) == 6")]
#[case::captured_array_index("let a = [10, 20, 30] | let f = fn(i): a[i]; | [f(0), f(-1), f(5)] == [10, 30, None]")]
#[case::captured_array_len("let a = [10, 20, 30] | let f = fn(): len(a); | f() == 3")]
#[case::direct_array_index("def f(a, i): a[i]; | f([10, 20, 30], 1) == 20")]
#[case::captured_counter("var c = 0 | let inc = fn(): c += 1; | inc() | inc() | inc() | c == 3")]
#[case::captured_float("var c = 0.5 | let add = fn(n): c += n; | add(1.25) | add(2) | c == 3.75")]
#[case::captured_local_update("var c = 1 | var d = 2 | let f = fn(): c = d | c += d; | f() | c == 4")]
#[case::captured_string_append("var s = \"a\" | let f = fn(): s += \"b\"; | f() | f() | s == \"abb\"")]
#[case::captured_none_then_number("var c = None | let f = fn(): c += 1; | f() | c == 1")]
#[case::stack_array_index("[10, 20, 30][1 + 1] == 30")]
#[case::stack_array_negative_and_out_of_range("[[10, 20, 30][-1], [10, 20, 30][9]] == [30, None]")]
#[case::stack_string_index("\"abc\"[1] == \"b\"")]
fn local_operand_fast_paths_match_the_general_route(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::from(true), "{code}");
}

#[rstest]
#[case::update_local_local("var x = 1 | var y = 0 | x /= y | x")]
#[case::local_local("def f(a, b): a / b; | f(1, 0)")]
#[case::local_const("def f(a): a % 0; | f(1)")]
fn local_operand_fast_paths_still_report_zero_division(#[case] code: &str) {
    assert!(run_result(code).is_err(), "{code}");
}

#[test]
fn top_level_function_literal_produces_a_callable_value() {
    assert!(matches!(run("fn(x): x;"), RuntimeValue::Closure(_)));
}

#[test]
fn vm_closure_equals_itself() {
    if let RuntimeValue::Array(arr) = run("let f = fn(x): x + 1; | [f, f]") {
        assert_eq!(arr[0], arr[1]);
    } else {
        panic!("expected an array");
    }
}

#[test]
fn vm_closure_alias_equals_original() {
    if let RuntimeValue::Array(arr) = run("let f = fn(x): x + 1; | let g = f | [f, g]") {
        assert_eq!(arr[0], arr[1]);
    } else {
        panic!("expected an array");
    }
}

#[test]
fn vm_closure_distinct_equivalent_closures_are_equal() {
    // Same compiled body, distinct `Shared` allocations, ignoring captured upvalue content.
    if let RuntimeValue::Array(arr) = run("let fns = foreach(i, [1, 2, 3]): fn(): i;; | fns") {
        assert_eq!(arr[0], arr[1]);
        assert_eq!(arr[1], arr[2]);
    } else {
        panic!("expected an array");
    }

    // Same compiled body, distinct allocations, equal bound arguments.
    let partials =
        run_with_prelude("def add(x, y): x + y; | let g = partial(add, 1) | let h = partial(add, 1) | [g, h]");
    if let RuntimeValue::Array(arr) = partials {
        assert_eq!(arr[0], arr[1]);
    } else {
        panic!("expected an array");
    }
}

#[test]
fn vm_closures_compare_correctly_inside_collections() {
    let value = run("let f = fn(x): x + 1; | let g = fn(x): x + 2; | [[f], [f], [g]]");
    if let RuntimeValue::Array(arr) = value {
        assert_eq!(arr[0], arr[1]);
        assert_ne!(arr[0], arr[2]);
    } else {
        panic!("expected an array");
    }
}

#[test]
fn builtin_receives_a_top_level_closure_as_its_implicit_self() {
    assert_eq!(
        run("fn(x): x; | type()"),
        RuntimeValue::String(Shared::new("function".to_string()))
    );
}

#[cfg(not(feature = "debugger"))]
#[test]
fn breakpoint_is_a_no_op_when_the_debugger_feature_is_disabled() {
    assert_eq!(run("1 | breakpoint() | . + 1"), RuntimeValue::Number(2.0.into()));
}

#[test]
fn top_level_def_calls_use_call_static() {
    use super::bytecode::OpCode;
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        r#"def identity(x): x; | foreach(i, range(0, 1000, 1)): identity(i);"#,
        Shared::clone(&token_arena),
    )
    .unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();
    assert!(
        compiled.chunks.iter().any(|c| c.code.iter().any(|op| matches!(
            op,
            OpCode::CallStaticExact0(_) | OpCode::CallStaticExact1(_) | OpCode::CallStaticExact2(_)
        ))),
        "capture-free common-arity top-level def call should compile to a specialized CallStaticExact opcode"
    );
}

#[test]
fn fixed_static_calls_specialize_the_exact_and_implicit_self_forms() {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        "def identity(x): x; | identity(1) | identity()",
        Shared::clone(&token_arena),
    )
    .unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::CallStaticExact1(_)))
    );
    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::CallStaticImplicitSelf(_, ArgCount(0))))
    );
    assert_eq!(
        run("def identity(x): x; | identity(1) | identity()"),
        RuntimeValue::Number(1.into())
    );
}

#[test]
fn fixed_static_calls_bind_zero_and_two_arguments_without_generic_binding() {
    use super::bytecode::OpCode;

    let source = "def constant(): 7; | def add(left, right): left + right; | constant() + add(20, 22)";
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(source, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::CallStaticExact0(_)))
    );
    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::CallStaticExact2(_)))
    );
    assert_eq!(run(source), RuntimeValue::Number(49.into()));
}

#[test]
fn static_calls_with_captured_locals_keep_the_generic_exact_opcode() {
    use super::bytecode::OpCode;

    let source = "let f = fn(value): fn(): value;; | let read = f(42) | read()";
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(source, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::CallStaticExact(_, ArgCount(1))))
    );
    assert_eq!(run(source), RuntimeValue::Number(42.into()));
}

#[test]
fn fixed_static_arity_mismatches_keep_the_checked_call_form() {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("def identity(x): x; | identity(1, 2)", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::CallStatic(_, ArgCount(2))))
    );
}

#[test]
fn defaulted_named_calls_keep_the_generic_local_form() {
    use super::bytecode::OpCode;

    let source = "def add(value, step = 1): value + step; | add()";
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(source, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::CallLocal(_, ArgCount(0)))),
        "defaulted parameters must use the generic binder rather than a fixed-arity opcode"
    );
    assert_eq!(
        run_with_input(source, RuntimeValue::Number(10.into())),
        RuntimeValue::Number(11.into())
    );
}

#[test]
fn generator_calls_stay_on_the_coroutine_aware_generic_paths() {
    use super::bytecode::OpCode;

    let source = "def g(value): yield: value | if (!value): g() else: None; | let stream = g(42) | next(stream)";
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(source, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::CallLocal(_, ArgCount(1)))),
        "a generator call must not use a direct static frame-enter opcode"
    );
    assert!(
        compiled
            .chunks
            .iter()
            .any(|chunk| { chunk.code.iter().any(|op| matches!(op, OpCode::CallSelf(ArgCount(0)))) })
    );
    assert_eq!(dict_field(&run(source), "value"), RuntimeValue::Number(42.into()));
}

#[test]
fn fixed_arity_recursive_def_uses_call_self_without_capturing_itself() {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        "def count(n): if (n == 0): 0 else: count(n - 1); | count(10)",
        Shared::clone(&token_arena),
    )
    .unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();
    let recursive_chunk = compiled
        .chunks
        .iter()
        .find(|chunk| chunk.code.iter().any(|op| matches!(op, OpCode::CallSelfExact1)))
        .expect("recursive body should use CallSelfExact1");

    assert!(recursive_chunk.upvalue_names.is_empty());
    assert_eq!(
        run("def count(n): if (n == 0): 0 else: count(n - 1); | count(10)"),
        RuntimeValue::Number(0.0.into())
    );
}

#[rstest]
#[case::else_block("def f(n, acc): if (n == 0): acc else: do acc + [n] | f(n - 1, self) end; | f(3, [])")]
#[case::unless_block("def f(n, acc): unless (n == 0): do acc + [n] | f(n - 1, self) end; | f(3, [])")]
#[case::body_block("def f(n, acc): do acc + [n] | f(n - 1, self) end; | f(0, [])")]
#[case::nested_block("def f(n, acc): do do acc + [n] | f(n - 1, self) end end; | f(0, [])")]
fn tail_recursive_call_in_final_block_precedes_return(#[case] query: &str) {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(query, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();
    let code = &compiled.chunks[1].code;
    let call = code
        .iter()
        .position(|op| matches!(op, OpCode::CallSelfExact2))
        .expect("recursive body should use CallSelfExact2");

    assert!(matches!(code.get(call + 1), Some(OpCode::Return)), "{code:?}");
}

#[test]
fn fixed_arity_recursive_def_specializes_implicit_self_calls() {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        "def identity(x): if (x): x else: identity(); | 42 | identity()",
        Shared::clone(&token_arena),
    )
    .unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(compiled.chunks.iter().any(|chunk| {
        chunk
            .code
            .iter()
            .any(|op| matches!(op, OpCode::CallSelfImplicitSelf(ArgCount(0))))
    }));
    assert_eq!(
        run("def identity(x): if (x): x else: identity(); | 42 | identity()"),
        RuntimeValue::Number(42.into())
    );
}

#[test]
fn tail_recursive_call_respects_call_stack_depth() {
    // This terminates even without a recursion guard. Before tail calls counted toward the
    // configured limit, it returned `3` instead of reporting the exhausted depth.
    let code = "def count(n): if (n >= 3): n else: count(n + 1); | count(0)";
    assert!(matches!(
        run_with_max_depth(code, 2),
        Err(interpreter::VmError::Located(inner, _)) if matches!(*inner, interpreter::VmError::RecursionError(2))
    ));
}

/// Direct builtin calls preserve argument order through the specialized common-arity paths.
#[rstest]
#[case("type(42)", RuntimeValue::String(Shared::new("number".to_string())))]
#[case("sub(5, 3)", RuntimeValue::Number(2.0.into()))]
fn direct_builtin_calls_with_common_arities_preserve_results(#[case] code: &str, #[case] expected: RuntimeValue) {
    assert_eq!(run(code), expected);
}

#[rstest]
#[case("\"a\" == \"a\"", true)]
#[case("\"a\" != \"b\"", true)]
#[case("\"a\" < \"b\"", true)]
#[case("\"a\" <= \"a\"", true)]
#[case("\"b\" > \"a\"", true)]
#[case("\"b\" >= \"b\"", true)]
#[case(":heading == :heading", true)]
#[case("true > false", true)]
#[case("\"1\" == 1", false)]
#[case("\"1\" < 1", false)]
fn direct_comparisons_preserve_builtin_semantics(#[case] code: &str, #[case] expected: bool) {
    assert_eq!(run(code), RuntimeValue::Boolean(expected));
}

#[test]
fn immutable_function_upvalue_calls_use_call_upvalue() {
    use super::bytecode::OpCode;

    let source = "let increment = fn(x): x + 1; | let apply = fn(x): increment(x); | apply(41)";
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(source, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(compiled.chunks.iter().any(|chunk| {
        chunk
            .code
            .iter()
            .any(|op| matches!(op, OpCode::CallUpvalueLocal { .. }))
    }));
    assert_eq!(run(source), RuntimeValue::Number(42.0.into()));
}

#[rstest]
#[case::len_in_bound("var a = [1, 2, 3] | a = slice(a, 0, len(a) - 1) | a", true, "[1, 2]")]
#[case::bound_without_local("var a = [1, 2, 3] | a = slice(a, 0, 2) | a", false, "[1, 2]")]
#[case::unrelated_local("var a = [1, 2, 3] | var n = 1 | a = slice(a, n, 3) | a", false, "[2, 3]")]
#[case::keeps_later_read(
    "var a = [1, 2, 3] | var b = slice(a, 0, len(a) - 1) | [a, b]",
    true,
    "[[1, 2, 3], [1, 2]]"
)]
#[case::shadowed_len_mutates_first_arg(
    "var a = [1, 2] | def len(x): do a = [9] | 1 end; | a = slice(a, 0, len(a)) | a",
    false,
    "[1]"
)]
fn first_local_arg_moves_after_pure_args_that_read_it(
    #[case] source: &str,
    #[case] reordered: bool,
    #[case] expected: &str,
) {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(source, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert_eq!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, super::bytecode::OpCode::GetLocalBelow { .. })),
        reordered
    );
    assert_eq!(run(source).to_string(), expected);
}

#[test]
fn local_array_accesses_use_compact_bytecode() {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        "let values = [1, 2] | let index = 0 | len(values) + values[index]",
        Shared::clone(&token_arena),
    )
    .unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::ArrayLenLocal(_)))
    );
    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::ArrayGetLocalAt { .. }))
    );
    assert_eq!(
        run("let values = [1] | let index = 0 | values[index] | values[index]"),
        RuntimeValue::Number(1.into())
    );
}

#[cfg(feature = "debugger")]
fn instrumented_ops(code: &str) -> Vec<super::bytecode::OpCode> {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program_for_engine_with_bindings(
        &program,
        token_arena,
        ModuleLoader::new(StdModuleResolver),
        &[],
        &[],
        &[],
        &compiler::ResolvedModuleVars::default(),
    )
    .unwrap();
    compiled.chunks[0].code.to_vec()
}

#[cfg(feature = "debugger")]
fn boundary_count(ops: &[super::bytecode::OpCode]) -> usize {
    ops.iter()
        .filter(|op| matches!(op, super::bytecode::OpCode::StmtBoundary(_)))
        .count()
}

// Instrumented `get(a, b)` compiles both arguments so each gets a debugger boundary.
#[cfg(feature = "debugger")]
#[rstest]
#[case::named_get_locals("let items = [1, 2] | let i = 0 | get(items, i)")]
#[case::named_get_local_and_literal("let items = [1, 2] | get(items, 0)")]
fn instrumented_get_keeps_argument_boundaries(#[case] code: &str) {
    use super::bytecode::OpCode;

    let get_ops = instrumented_ops(code);
    assert!(!get_ops.iter().any(|op| matches!(op, OpCode::ArrayGetLocalAt { .. })));
    assert!(get_ops.iter().any(|op| matches!(op, OpCode::Index)));

    // The argument identifiers add boundaries over the shortcut-based `items[i]` form.
    let index_ops = instrumented_ops("let items = [1, 2] | let i = 0 | items[i]");
    assert!(index_ops.iter().any(|op| matches!(op, OpCode::ArrayGetLocalAt { .. })));
    if code.contains("get(items, i)") {
        assert!(boundary_count(&get_ops) > boundary_count(&index_ops));
    }
}

#[cfg(feature = "debugger")]
#[rstest]
#[case::get_locals("let items = [10, 20] | let i = 1 | get(items, i)", 20)]
#[case::get_literal("let items = [10, 20] | get(items, 0)", 10)]
#[case::get_shadowed("def get(a, b): 7; | let items = [10, 20] | let i = 1 | get(items, i)", 7)]
fn instrumented_get_results_match(#[case] code: &str, #[case] expected: i64) {
    assert_eq!(run(code), RuntimeValue::Number(expected.into()));
}

// Without instrumentation the two-local `get` still uses the compact opcode.
#[cfg(not(feature = "debugger"))]
#[test]
fn uninstrumented_get_of_two_locals_uses_compact_bytecode() {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        "let items = [1, 2] | let i = 0 | get(items, i)",
        Shared::clone(&token_arena),
    )
    .unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::ArrayGetLocalAt { .. })),
        "{:?}",
        compiled.chunks[0].code
    );
}

// A loop whose replacement value reads the target must update in place, not copy per iteration.
#[rstest]
#[case::reads_same_index(
    "var a = [1, 2, 3] | var i = 0 | while (i < 3): a = set(a, i, a[i] + 1) | i += 1; | a == [2, 3, 4]"
)]
#[case::reads_other_index("var a = [1, 2, 3] | a = set(a, 0, a[2] + a[1]) | a == [5, 2, 3]")]
#[case::dict_reads_target("var d = {\"a\": 1} | d = set(d, \"a\", d[\"a\"] + 1) | d == {\"a\": 2}")]
fn set_assign_with_self_reading_value_keeps_semantics(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::TRUE);
}

#[test]
fn foreach_uses_the_specialized_iteration_opcode() {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("foreach(x, [1, 2]): x;", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::ForeachNext { .. }))
    );
    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::ArrayNewWithCapacityLocal(_)))
    );
    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::ForeachCollectAndJump { .. }))
    );
    assert!(
        !compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::ArrayLen | OpCode::ArrayGetAt))
    );
}

#[test]
fn foreach_numeric_local_constant_body_uses_combined_opcode() {
    use super::bytecode::{BinaryOp, OpCode};

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("foreach(x, [1, 2]): x + 1;", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(compiled.chunks[0].code.iter().any(|op| matches!(
        op,
        OpCode::ForeachBinaryLocalNumberConstAndJump { op: BinaryOp::Add, .. }
    )));
    assert_eq!(
        run("foreach(x, [1, 2]): x + 1;"),
        RuntimeValue::Array(Shared::new(vec![
            RuntimeValue::Number(2.into()),
            RuntimeValue::Number(3.into())
        ]))
    );
}

#[test]
fn capturing_closures_keep_dynamic_capture_sources() {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("let x = 1 | let f = fn(): x; | f()", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::MakeClosure(_)))
    );
}

#[test]
fn mutable_local_calls_keep_the_generic_value_call_path() {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("var f = fn(x): x + 1; | f(2)", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::CallValue(ArgCount(1))))
    );
    assert!(
        !compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::CallLocal(_, _)))
    );
}

#[test]
fn dynamic_fixed_call_keeps_the_callee_value_from_before_argument_evaluation() {
    assert_eq!(
        run("var f = fn(x): x + 1; | let update = fn(): f = fn(x): x + 2; | 0; | f(update())"),
        RuntimeValue::Number(1.into())
    );
}

#[test]
fn engine_compiler_loads_only_reachable_soft_builtins() {
    let selected_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let selected_program = crate::parse("range(0, 3, 1) | map(fn(x): x * 2;)", Shared::clone(&selected_arena)).unwrap();
    let selected = compiler::compile_program_for_engine(
        &selected_program,
        selected_arena,
        ModuleLoader::new(StdModuleResolver),
        &[],
        &compiler::ResolvedModuleVars::default(),
    )
    .unwrap();

    let full_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let full_program = crate::parse("range(0, 3, 1) | map(fn(x): x * 2;)", Shared::clone(&full_arena)).unwrap();
    let full =
        compiler::compile_program_with_builtin_prelude(&full_program, full_arena, ModuleLoader::new(StdModuleResolver))
            .unwrap();

    assert!(selected.chunks.len() < full.chunks.len());
}

#[test]
fn engine_compiler_skips_soft_builtins_shadowed_by_user_definitions() {
    let shadowed_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let shadowed_program = crate::parse(
        "def identity(x): x; | foreach(i, range(0, 3, 1)): identity(i);",
        Shared::clone(&shadowed_arena),
    )
    .unwrap();
    let shadowed = compiler::compile_program_for_engine(
        &shadowed_program,
        shadowed_arena,
        ModuleLoader::new(StdModuleResolver),
        &[],
        &compiler::ResolvedModuleVars::default(),
    )
    .unwrap();

    let plain_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let plain_program = crate::parse(
        "def local_identity(x): x; | foreach(i, range(0, 3, 1)): local_identity(i);",
        Shared::clone(&plain_arena),
    )
    .unwrap();
    let plain = compiler::compile_program_for_engine(
        &plain_program,
        plain_arena,
        ModuleLoader::new(StdModuleResolver),
        &[],
        &compiler::ResolvedModuleVars::default(),
    )
    .unwrap();

    // The soft builtin with the same name must not be compiled just because it exists
    // in `builtin.mq`; both equivalent user functions should yield the same chunks.
    assert_eq!(shadowed.chunks.len(), plain.chunks.len());
}

#[test]
fn engine_compiler_loads_only_reachable_module_exports() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("include \"csv\" | csv_parse(true)", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program_for_engine(
        &program,
        token_arena,
        ModuleLoader::new(StdModuleResolver),
        &[],
        &compiler::ResolvedModuleVars::default(),
    )
    .unwrap();

    // The top-level chunk, `csv_parse` and its `_expect_type` argument check; the remaining CSV exports are not reachable.
    assert_eq!(compiled.chunks.len(), 3);
}

#[test]
fn engine_compiler_reachable_prelude_cache_is_correct_across_different_queries() {
    fn compile_and_run_for_engine(code: &str) -> RuntimeValue {
        let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
        let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
        let compiled = compiler::compile_program_for_engine(
            &program,
            token_arena,
            ModuleLoader::new(StdModuleResolver),
            &[],
            &compiler::ResolvedModuleVars::default(),
        )
        .unwrap();
        interpreter::run_with_globals(
            &compiled,
            RuntimeValue::None,
            &HostFunctions::default(),
            None,
            Options::default().max_call_stack_depth,
            &[],
        )
        .unwrap()
    }

    // Interleaves queries reaching disjoint soft-builtin sets, so a stale
    // `builtin_dependency_graph` cache entry from one would break another.
    assert_eq!(compile_and_run_for_engine("is_array(1)"), RuntimeValue::Boolean(false));
    assert_eq!(
        compile_and_run_for_engine("first([1, 2, 3])"),
        RuntimeValue::Number(1.into())
    );
    assert_eq!(compile_and_run_for_engine("is_array([1])"), RuntimeValue::Boolean(true));
}

#[test]
#[cfg(not(feature = "debugger"))]
fn non_tail_let_and_var_do_not_round_trip_self_through_local_zero() {
    use super::bytecode::OpCode;

    for code in [
        "let a = 1 | let b = 2 | a + b",
        "var a = 1 | var b = 2 | a + b",
        "[1, 2] | let [a, b] = [10, 20] | a + b",
        "def f(x): let a = x * 2 | let b = a + 1 | b; | f(5)",
    ] {
        let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
        let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
        let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

        let has_self_round_trip = compiled.chunks.iter().any(|chunk| {
            chunk.code.windows(2).any(|pair| {
                matches!(
                    pair,
                    [OpCode::GetLocal(a), OpCode::SetLocal(b)] if *a == Slot::SELF && *b == Slot::SELF
                )
            })
        });
        assert!(
            !has_self_round_trip,
            "{code:?} should not round-trip self through GetLocal(Slot::SELF)/SetLocal(Slot::SELF)"
        );
    }
}

#[test]
fn non_tail_let_and_var_preserve_self_across_bindings() {
    assert_eq!(
        run(r#""hello" | let a = 1 | var b = 2 | len()"#),
        RuntimeValue::Number(5.into())
    );
    assert_eq!(
        run("[1, 2, 3] | let [a, b] = [10, 20] | len()"),
        RuntimeValue::Number(3.into())
    );
    assert_eq!(
        run("def f(x): let a = x * 2 | let b = a + 1 | b; | f(5)"),
        RuntimeValue::Number(11.into())
    );
}

#[test]
fn let_shadowing_a_loop_local_reuses_its_slot_instead_of_hanging() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        "let x = 0 | loop: let x = x + 1 | if(x > 5): break else: x;;",
        Shared::clone(&token_arena),
    )
    .unwrap();
    let result = compile_and_run_full(
        &program,
        RuntimeValue::None,
        &HostFunctions::default(),
        Some(std::time::Duration::from_secs(5)),
        token_arena,
    )
    .unwrap();
    assert_eq!(result, RuntimeValue::Number(5.0.into()));
}

#[test]
fn let_shadowing_keeps_a_prior_closures_capture() {
    let result = run("let x = 1 | let f = fn(): x; | let x = 2 | f()");
    assert_eq!(result, RuntimeValue::Number(1.0.into()));
}

#[test]
fn vm_closure_stored_in_a_dict_is_callable_once_retrieved() {
    let result = run_with_prelude(r#"def f(): 1; | let d = {"name": "x", "func": f} | d["func"]()"#);
    assert_eq!(result, RuntimeValue::Number(1.0.into()));
}

#[test]
fn partial_works_on_a_vm_closure() {
    let result = run_with_prelude("def add(x, y): x + y; | let add5 = partial(add, 5) | add5(3)");
    assert_eq!(result, RuntimeValue::Number(8.0.into()));
}

#[test]
fn auto_call_accounts_for_arguments_bound_by_partial() {
    assert_eq!(
        run_with_input(
            "def add(x, y): x + y; | let add5 = partial(add, 5) | add5",
            RuntimeValue::Number(3.0.into()),
        ),
        RuntimeValue::Number(8.0.into())
    );
}

#[rstest]
#[case::while_loop("var checks = 0 | def condition(): checks += 1 | checks < 3; | while(condition()): .; | checks")]
#[case::until_loop("var checks = 0 | def condition(): checks += 1 | checks >= 3; | until(condition()): .; | checks")]
fn conditional_loop_evaluates_its_condition_once_before_the_first_body(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::Number(3.0.into()));
}

#[rstest]
#[case("1 + 2", 3.0)]
#[case("10 - 4", 6.0)]
#[case("3 * 4", 12.0)]
#[case("10 / 4", 2.5)]
#[case("10 % 3", 1.0)]
#[case("-5 + 2", -3.0)]
fn arithmetic(#[case] code: &str, #[case] expected: f64) {
    assert_eq!(run(code), RuntimeValue::Number(expected.into()));
}

#[test]
fn paren_free_prelude_builtin_still_resolves_after_load_builtin_module() {
    let mut engine = crate::DefaultEngine::default();
    engine.load_builtin_module();
    let result = engine
        .eval(r#"sort(["b", "a", "c"]) | first"#, std::iter::once(RuntimeValue::None))
        .unwrap();
    assert_eq!(result.values()[0], RuntimeValue::String(Shared::new("a".to_string())));
}

#[rstest]
#[case("1 < 2", true)]
#[case("2 < 1", false)]
#[case("2 <= 2", true)]
#[case("3 > 2", true)]
#[case("2 == 2", true)]
#[case("2 != 3", true)]
fn comparisons(#[case] code: &str, #[case] expected: bool) {
    assert_eq!(run(code), RuntimeValue::Boolean(expected));
}

#[rstest]
#[case::if_true("if (1 < 2): 10 else: 20", 10.0)]
#[case::if_false("if (2 < 1): 10 else: 20", 20.0)]
#[case::let_binding("let x = 5 | x + 1", 6.0)]
#[case::while_loop("var i = 0 | while (i < 5): i = i + 1; | i", 5.0)]
#[case::recursive_fibonacci(
    "def fibonacci(x): if (x < 2): x else: fibonacci(x - 1) + fibonacci(x - 2); | fibonacci(10)",
    55.0
)]
#[case::closure_captures_outer_local("let x = 10 | let f = fn(y): x + y; | f(5)", 15.0)]
#[case::nested_closure_captures_through_two_levels(
    "let x = 1 | let make = fn(y): fn(z): x + y + z;; | let add_y = make(2) | add_y(3)",
    6.0
)]
#[case::while_break("var x = 0 | while(x < 10): x += 1 | if(x == 3): break else: x;", 2.0)]
#[case::while_continue("var x = 0 | while(x < 4): x += 1 | if(x == 3): continue else: x;", 4.0)]
#[case::loop_break_with_value("loop: break: 42;", 42.0)]
#[case::builtin_shadow_recursion_calls_builtin("def add(a, b): add(a, b) + 1; | add(1, 2)", 4.0)]
#[case::foreach_sums_elements("var total = 0 | foreach(x, [1, 2, 3, 4]): total = total + x; | total", 10.0)]
#[case::foreach_continue_skips_element(
    "var total = 0 | foreach(x, [1, 2, 3, 4]): if (x == 2): continue else: total = total + x; | total",
    8.0
)]
#[case::foreach_break_stops_early(
    "var total = 0 | foreach(x, [1, 2, 3, 4]): if (x == 3): break else: total = total + x; | total",
    3.0
)]
#[case::foreach_collects_results_array("len(foreach(x, [10, 20, 30]): x * 2;)", 3.0)]
#[case::foreach_results_array_last_elem("get(foreach(x, [10, 20, 30]): x * 2;, 2)", 60.0)]
#[case::foreach_break_with_value_bypasses_array("foreach(x, [1, 2, 3]): if (x == 2): break: 999 else: x;", 999.0)]
#[case::try_without_error("try: 5 catch: 99;", 5.0)]
#[case::try_bare_catch_on_error("try: 1 / 0 catch: 99;", 99.0)]
#[case::try_catches_mod_by_zero("try: 10 % 0 catch: 99;", 99.0)]
#[case::try_catches_mod_by_zero_local("let a = 10 | let b = 0 | try: a % b catch: 99;", 99.0)]
#[case::try_catches_mod_assign_by_zero("var a = 10 | try: a %= 0 catch: 99;", 99.0)]
#[case::try_catches_mod_builtin_by_zero("try: mod(10, 0) catch: 99;", 99.0)]
#[case::try_catches_mod_string_by_zero("try: mod(\"10\", \"0\") catch: 99;", 99.0)]
#[case::try_catches_div_string_by_zero("try: div(\"10\", \"0\") catch: 99;", 99.0)]
#[case::try_catches_div_by_negative_zero("try: 1 / -0.0 catch: 99;", 99.0)]
#[case::try_catches_div_by_float_zero("try: 1 / 0.0 catch: 99;", 99.0)]
#[case::try_catches_mod_by_float_zero("try: 1 % 0.0 catch: 99;", 99.0)]
#[case::try_catches_div_assign_by_zero("var a = 1 | try: a /= 0 catch: 99;", 99.0)]
#[case::try_catch_binder_sees_message("try: 1 / 0 catch(e): len(get(e, \"message\"));", 16.0)]
#[case::match_ident_binding_with_guard("match (5) do | x if (x > 3): x * 10 | _: 0 end", 50.0)]
#[case::match_wildcard_fallback("match (99) do | 1: 100 | _: 0 end", 0.0)]
#[case::array_spread_len("len([1, 2, ...[3, 4, 5], 6])", 6.0)]
#[case::array_spread_in_foreach_iterates_all("len(foreach(x, [0, ...[1, 2, 3]]): x + 1;)", 4.0)]
#[case::match_array_rest_pattern("match([1, 2, 3, 4]) do | [first, ..rest]: len(rest) end", 3.0)]
#[case::match_array_rest_binds_first("match([10, 20, 30]) do | [first, ..rest]: first end", 10.0)]
#[case::match_array_exact_pattern("match([1, 2]) do | [a, b]: a + b | _: -1 end", 3.0)]
#[case::match_array_exact_wrong_len("match([1, 2, 3]) do | [a, b]: a + b | _: -1 end", -1.0)]
#[case::match_or_pattern_hit("match(2) do | 1 || 2 || 3: 1 | _: 0 end", 1.0)]
#[case::match_or_pattern_miss("match(9) do | 1 || 2 || 3: 1 | _: 0 end", 0.0)]
#[case::match_dict_pattern(r#"match({"x": 10}) do | {x: v}: v end"#, 10.0)]
#[case::match_dict_pattern_missing_key(r#"match({"x": 10}) do | {y: v}: v | _: -1 end"#, -1.0)]
#[case::match_dict_pattern_key_present_but_none(r#"match({"x": None}) do | {x: v}: -1 | _: -2 end"#, -1.0)]
#[case::or_pattern_shares_binding_slot_alt1("match([1]) do | [a] || [a, _]: a end", 1.0)]
#[case::or_pattern_shares_binding_slot_alt2("match([9, 8]) do | [a] || [a, _]: a end", 9.0)]
#[case::or_pattern_shares_binding_slot_dict_variant(r#"match({"a": 1}) do | {a: v} || {b: v}: v end"#, 1.0)]
#[case::or_pattern_nested_or_reuses_outer_slot_first_alt("match([1]) do | [a] || [a || b]: a end", 1.0)]
#[case::or_pattern_nested_or_reuses_outer_slot_second_alt("match([5]) do | [0] || [a || b]: a end", 5.0)]
#[case::match_guard_sees_pattern_bound_var("match(5) do | x if (x > 3): x | _: -1 end", 5.0)]
#[case::or_pattern_guard_sees_the_matching_alternatives_binding(
    "match([9, 8]) do | [a] || [a, _] if (a > 5): a | _: -1 end",
    9.0
)]
#[case::foreach_loop_var_shadow_does_not_mutate_outer("let x = 100 | foreach(x, [1, 2, 3]): x; | x", 100.0)]
#[case::default_param_used_when_supplied("def add(a, b = 10): a + b; | add(1, 2)", 3.0)]
#[case::default_param_used_when_omitted("def add(a, b = 10): a + b; | add(1)", 11.0)]
#[case::multiple_default_params_all_omitted("def msg(a, b = 2, c = 3): a + b + c; | msg(1)", 6.0)]
#[case::multiple_default_params_some_supplied("def msg(a, b = 2, c = 3): a + b + c; | msg(1, 20)", 24.0)]
#[case::default_param_can_reference_earlier_param("def f(a, b = a + 1): a + b; | f(10)", 21.0)]
#[case::variadic_param_collects_remaining_args("def sum_all(*xs): len(xs); | sum_all(1, 2, 3, 4)", 4.0)]
#[case::variadic_param_collects_nothing_when_absent("def sum_all(*xs): len(xs); | sum_all()", 0.0)]
#[case::required_and_variadic_together("def f(first, *rest): first + len(rest); | f(100, 1, 2, 3)", 103.0)]
#[case::implicit_self_fills_missing_required_arg("def double(x): x * 2; | 21 | double()", 42.0)]
#[case::implicit_self_is_bound_before_a_default_is_evaluated(
    "def add(value, increment = value + 1): value + increment; | 20 | add()",
    41.0
)]
#[case::explicit_argument_takes_precedence_over_implicit_self_with_a_default(
    "def add(value, increment = value + 1): value + increment; | 99 | add(20)",
    41.0
)]
#[case::paren_free_qualified_call_uses_implicit_self_before_a_default(
    "module math: def increment(value, step = 1): value + step; end | 10 | math::increment",
    11.0
)]
#[case::let_array_destruct("let [a, b] = [1, 2] | add(a, b)", 3.0)]
#[case::let_array_wildcard("let [_, b] = [1, 2] | b", 2.0)]
#[case::let_array_rest("let [first, ..rest] = [1, 2, 3] | len(rest)", 2.0)]
#[case::var_array_destruct_then_reassign("var [a, b] = [1, 2] | a = 10 | a + b", 12.0)]
#[case::module_inline_function("module math: def mysum(a, b): a + b; end | math::mysum(1, 2)", 3.0)]
#[case::module_extension(
    "module math: def mysum(a, b): a + b; end module math: def mymul(a, b): a * b; end | math::mysum(2, 3) + math::mymul(2, 3)",
    11.0
)]
#[case::module_inline_let("module constants: let pi = 314 end | constants::pi", 314.0)]
#[case::qualified_access_from_a_nested_closure(
    "module math: def mysum(a, b): a + b; end | let f = fn(x): math::mysum(x, 1); | f(41)",
    42.0
)]
#[case::qualified_access_from_a_doubly_nested_closure(
    "module math: def mysum(a, b): a + b; end | let f = fn(x): fn(y): math::mysum(x, y);; | let g = f(40) | g(2)",
    42.0
)]
fn programs_yield_number(#[case] code: &str, #[case] expected: f64) {
    assert_eq!(run(code), RuntimeValue::Number(expected.into()));
}

/// Nested inline-module members are ordinary values once resolved. Exercise aliases at each
/// boundary so qualified bindings, closure captures, and calls through local aliases stay
/// coherent when module scopes are combined.
#[rstest]
#[case::nested_function_is_callable_through_a_let_alias(
    "module outer: module inner: let base = 40 | def add(value): base + value; end end | let add_from_inner = outer::inner::add | add_from_inner(2)",
    42.0
)]
#[case::nested_let_is_readable_through_a_let_alias(
    "module outer: module inner: let base = 40 end end | let base_from_inner = outer::inner::base | base_from_inner + 2",
    42.0
)]
#[case::nested_let_can_be_transformed_by_a_pipeline_inside_a_do_binding(
    "module outer: module inner: let base = 40 end end | let transformed = do outer::inner::base | . + 2 end | transformed",
    42.0
)]
#[case::nested_function_result_can_be_transformed_inside_a_do_binding(
    "module outer: module inner: let offset = 2 | def add(value): value + offset; end end | let transformed = do outer::inner::add(19) | . * 2 end | transformed",
    42.0
)]
#[case::aliased_inner_function_keeps_its_modules_let_capture(
    "module outer: module inner: let offset = 2 | def add(value): value + offset; end end | let add_from_inner = outer::inner::add | let twice = fn(value): add_from_inner(add_from_inner(value)); | twice(38)",
    42.0
)]
#[case::alias_chain_preserves_a_nested_functions_identity(
    "module outer: module inner: let base = 40 | def add(value): base + value; end end | let first = outer::inner::add | let second = first | second(2)",
    42.0
)]
#[case::another_inline_module_captures_an_aliased_inner_function(
    "module outer: module inner: let offset = 2 | def add(value): value + offset; end end | module consumer: let add_from_outer = outer::inner::add | def execute(value): add_from_outer(value); end | consumer::execute(40)",
    42.0
)]
#[case::separately_aliased_members_share_the_nested_modules_environment(
    "module outer: module inner: let base = 40 | def add(value): base + value; end end | let base_from_inner = outer::inner::base | let add_from_inner = outer::inner::add | base_from_inner + add_from_inner(1)",
    81.0
)]
#[case::same_named_inner_modules_remain_qualified_by_their_outer_module(
    "module left: module inner: let value = 40 end end | module right: module inner: let value = 2 end end | let left_value = left::inner::value | let right_value = right::inner::value | left_value + right_value",
    42.0
)]
fn nested_inline_module_aliases_preserve_resolved_values(#[case] code: &str, #[case] expected: f64) {
    assert_eq!(run(code), RuntimeValue::Number(expected.into()));
}

/// This carries the former evaluator's `test_default_params_with_self` semantics
/// through the compiled VM. (Its test constructed a parameter named `self` directly
/// in the AST; `self` is reserved in source syntax.) The first parameter receives the
/// pipeline value, then the omitted optional parameter receives its default.
#[test]
fn implicit_self_and_default_parameter_match_previous_evaluator_semantics() {
    assert_eq!(
        run_with_input(
            r#"def format(value, prefix = "[LOG]"): [prefix, value]; | format()"#,
            RuntimeValue::String(Shared::new("message".to_string())),
        ),
        RuntimeValue::Array(
            vec![
                RuntimeValue::String(Shared::new("[LOG]".to_string())),
                RuntimeValue::String(Shared::new("message".to_string())),
            ]
            .into(),
        ),
    );
}

/// Covers the parameter binder's distinct decisions rather than only individual examples:
/// whether the pipeline value occupies the first required slot, which supplied arguments
/// follow it, and when defaults and a variadic tail take over.
#[rstest]
#[case::implicit_self_then_chained_defaults(10.0, "def f(a, b = a + 1, c = b + 1): a + b + c; | f()", 33.0)]
#[case::implicit_self_precedes_a_partial_explicit_argument_list(
    10.0,
    "def f(a, b, c = 1): a * 100 + b * 10 + c; | f(2)",
    1021.0
)]
#[case::all_optional_parameters_prefer_a_zero_argument_call_over_implicit_self(
    9.0,
    "def f(a = 1, b = 2): a * 10 + b; | f()",
    12.0
)]
#[case::implicit_self_with_optional_and_variadic_parameters(
    4.0,
    "def f(a, b = 2, *rest): a * 100 + b * 10 + len(rest); | f()",
    420.0
)]
#[case::explicit_arguments_fill_optional_and_variadic_parameters_without_implicit_self(
    99.0,
    "def f(a, b = 2, *rest): a * 100 + b * 10 + len(rest); | f(1, 3, 4, 5)",
    132.0
)]
#[case::optional_before_variadic_does_not_consume_implicit_self(
    9.0,
    "def f(a = 3, *rest): a * 10 + len(rest); | f()",
    30.0
)]
#[case::one_explicit_required_argument_does_not_consume_implicit_self_when_it_is_already_satisfied(
    9.0,
    "def f(a, b = 2): a * 10 + b; | f(4)",
    42.0
)]
#[case::implicit_self_fills_exactly_one_remaining_required_slot(
    9.0,
    "def f(a, b, c): a * 100 + b * 10 + c; | f(1, 2)",
    912.0
)]
#[case::all_explicit_required_arguments_do_not_consume_implicit_self(
    9.0,
    "def f(a, b, c): a * 100 + b * 10 + c; | f(1, 2, 3)",
    123.0
)]
#[case::explicit_optional_argument_does_not_consume_implicit_self(9.0, "def f(a = 1, b = 2): a * 10 + b; | f(4)", 42.0)]
#[case::an_omitted_optional_parameter_uses_the_preceding_explicit_argument(
    9.0,
    "def f(a, b = a): a + b; | f(40)",
    80.0
)]
#[case::default_expression_preserves_the_callers_self(10.0, "def f(a, b = . + a): a + b; | f()", 30.0)]
#[case::dynamic_closure_call_uses_the_same_implicit_self_and_default_binding(
    10.0,
    "let f = fn(a, b = a + 1): a + b; | f()",
    21.0
)]
#[case::paren_free_local_closure_call_uses_the_same_binding(10.0, "let f = fn(a, b = 1): a + b; | f", 11.0)]
#[case::default_expression_captures_an_enclosing_binding(
    0.0,
    "let step = 2 | let f = fn(a, b = step): a + b; | f(40)",
    42.0
)]
#[case::recursive_defaulted_call_rebinds_the_default_on_each_invocation(
    0.0,
    "def f(n, step = 1): if(n == 0): 0 else: step + f(n - 1); | f(3)",
    3.0
)]
fn parameter_binding_matrix(#[case] input: f64, #[case] code: &str, #[case] expected: f64) {
    assert_eq!(
        run_with_input(code, RuntimeValue::Number(input.into())),
        RuntimeValue::Number(expected.into()),
    );
}

/// A pipeline value may fill one missing required parameter, but it must not make an otherwise
/// invalid call appear valid. This is the boundary complementary to the success cases above.
#[rstest]
#[case::no_explicit_arguments_cannot_fill_two_required_parameters("def f(a, b): a + b; | 9 | f()", 2, 0)]
#[case::one_explicit_argument_cannot_fill_two_remaining_required_parameters(
    "def f(a, b, c): a + b + c; | 9 | f(1)",
    3,
    1
)]
fn parameter_binding_rejects_calls_with_more_than_one_required_gap(
    #[case] code: &str,
    #[case] expected: usize,
    #[case] actual: usize,
) {
    let err = run_result(code).unwrap_err();
    assert!(
        matches!(err, Error::Vm(interpreter::VmError::Located(inner, _)) if matches!(*inner, interpreter::VmError::ArityMismatch { expected: got_expected, actual: got_actual, .. } if got_expected as usize == expected && got_actual as usize == actual)),
        "unexpected error for {code}"
    );
}

/// Arity errors name the mq-defined callee they were raised for.
#[rstest]
#[case::user_defined("def f(a): a; | f(1, 2)", "f")]
#[case::user_defined_with_default("def g(a, b, c): a; | g(1, 2, 3, 4)", "g")]
fn arity_error_reports_callee_name(#[case] code: &str, #[case] name: &str) {
    let err = run_result(code).unwrap_err();
    assert!(
        matches!(err, Error::Vm(interpreter::VmError::Located(inner, _)) if matches!(*inner, interpreter::VmError::ArityMismatch { name: Some(got), .. } if got.to_string() == name)),
        "unexpected error for {code}"
    );
}

/// Parameter defaults execute in the callee frame. An error there must unwind through the call
/// and be visible to an enclosing `try`, just like an error from the function body.
#[test]
fn error_in_a_default_parameter_is_caught_by_the_callers_try() {
    assert_eq!(
        run("def f(value = 1 / 0): value; | try: f() catch: 42;"),
        RuntimeValue::Number(42.into())
    );
}

#[rstest]
#[case::successive_defaults_call_a_helper(
    "def identity(x): x; | def f(a = identity(20), b = identity(a + 2)): a + b; | f()"
)]
#[case::catch_returns_to_default_binding("def safe(): try: 1 / 0 catch: 40; | def f(a = safe(), b = a + 2): b; | f()")]
#[case::default_and_tail_call_return_through_try(
    "def identity(x): x; | def f(a = identity(42)): identity(a); | try: f() catch: 0;"
)]
fn nested_default_and_try_continuations_resume_the_correct_frame(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::Number(42.into()));
}

#[rstest]
#[case::array_merges_multiple_sources("len([0, ...[1, 2], ...[3, 4], 5])", 6.0)]
#[case::array_none_is_an_empty_source("len([...None, 1])", 1.0)]
#[case::dict_later_entries_override_spread_entries(
    r#"let base = {x: 1, y: 2} | let merged = {...base, y: 99, z: 3} | merged["y"] + merged["z"]"#,
    102.0
)]
#[case::dict_none_is_an_empty_source(r#"let merged = {...None, x: 7} | merged["x"]"#, 7.0)]
fn spread_instructions_preserve_literal_semantics(#[case] code: &str, #[case] expected: f64) {
    assert_eq!(run(code), RuntimeValue::Number(expected.into()));
}

#[rstest]
#[case::array(r#"[...42]"#)]
#[case::dict(r#"{...42}"#)]
fn spread_instructions_reject_non_collection_sources(#[case] code: &str) {
    assert!(
        matches!(run_result(code), Err(Error::Vm(_))),
        "{code} should fail in the VM"
    );
}

#[test]
fn dict_literals_use_direct_dict_instructions() {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(r#"{first: 1, ...{second: 2}, "third": 3}"#, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();
    let code = &compiled.chunks[0].code;

    assert!(code.iter().any(|op| matches!(op, OpCode::DictNew)));
    assert_eq!(code.iter().filter(|op| matches!(op, OpCode::DictInsert)).count(), 2);
    assert_eq!(
        code.iter().filter(|op| matches!(op, OpCode::DictInsertKey(_))).count(),
        1
    );
    assert!(code.iter().any(|op| matches!(op, OpCode::DictSpread)));
    assert!(
        !code
            .iter()
            .any(|op| matches!(op, OpCode::CallBuiltin(name, _) if *name == "dict".into()))
    );
}

#[rstest]
#[case::empty("{}", vec![])]
#[case::symbol_and_string_keys(r#"{first: 1, "second": 2}"#, vec![("first", 1.0), ("second", 2.0)])]
#[case::spread_and_override(
    r#"{first: 1, ...{second: 2, first: 3}, second: 4}"#,
    vec![("first", 3.0), ("second", 4.0)]
)]
fn dict_literal_instructions_preserve_entries(#[case] source: &str, #[case] expected: Vec<(&str, f64)>) {
    let RuntimeValue::Dict(map) = run(source) else {
        panic!("expected dict from {source}");
    };
    assert_eq!(map.len(), expected.len());
    for (key, value) in expected {
        assert_eq!(
            map.get(&crate::Ident::new(key)),
            Some(&RuntimeValue::Number(value.into()))
        );
    }
}

#[rstest]
#[case::arithmetic_and_assignment("var total = 1 | foreach(x, [2, 3, 4]): total += x; | total")]
#[case::recursive_closure("let make = fn(x): fn(y): x + y;; | let add_two = make(2) | add_two(40)")]
#[case::defaults_and_variadic("def f(first, rest = 2, *tail): first + rest + len(tail); | f(10, 20, 1, 2)")]
#[case::try_continue("var total = 0 | foreach(x, [1, 2, 3]) do try: continue catch: 0 end | total")]
#[case::match_and_destructuring(
    "let [first, ..rest] = [10, 20, 30] | match(rest) do | [a, b]: first + a + b | _: 0 end"
)]
#[case::module_resolution("module math: def twice(x): x * 2; end | math::twice(21)")]
#[case::string_interpolation(r#"let name = "mq" | s"hello, ${name}!""#)]
#[case::array_spread("len([0, ...[1, 2, 3], 4])")]
#[case::builtin_map(r#"range(0, 20, 1) | map(fn(x): x * 2;)"#)]
#[case::builtin_filter(r#"range(0, 20, 1) | filter(fn(x): x % 3 == 0;)"#)]
#[case::builtin_fold(r#"def sum(acc, x): add(acc, x); | fold(range(0, 20, 1), 0, sum)"#)]
#[case::builtin_chain(r#"range(0, 50, 1) | filter(fn(x): x % 2 == 0;) | map(fn(x): x * 3;) | filter(fn(x): x > 10;)"#)]
#[case::foreach_closures_share_the_loop_variables_captured_cell(
    "let fns = foreach(i, [1, 2, 3]): fn(): i;; | fns | map(fn(f): f();)"
)]
#[case::three_level_nested_closure(
    "let x = 1 | let make = fn(y): fn(z): fn(w): x + y + z + w;;; | let step1 = make(2) | let step2 = step1(3) | step2(4)"
)]
#[case::sibling_closures_capture_independent_lets(
    "let a = 1 | let b = 2 | let f = fn(): a; | let g = fn(): b; | f() + g()"
)]
#[case::closure_over_var_sees_later_mutation("var x = 1 | let f = fn(): x; | x = 99 | f()")]
#[case::implicit_self_visible_inside_a_closure_created_by_a_def(
    "def outer(): let g = fn(): . + 1; | g(); | 41 | outer()"
)]
#[case::implicit_self_fill_combined_with_variadic("def f(first, *rest): first + len(rest); | 5 | f()")]
#[case::shadowing_across_if_branches_does_not_leak_to_the_outer_binding(
    "let x = 1 | let inner_a = fn(): let x = 2 | x; | let inner_b = fn(): let x = 3 | x; | let r = if(true): inner_a() else: inner_b() | r + x"
)]
#[case::shadowing_in_sibling_closures_does_not_leak_between_them(
    "let f = fn(): let x = 1 | x; | let g = fn(): let x = 2 | x; | f() + g()"
)]
#[case::unresolved_name_in_an_unreachable_branch("if(false): undefined_name else: 1")]
#[case::unresolved_name_in_an_uncalled_function("def f(): undefined_name; | 1")]
fn compiled_engine_executes_supported_constructs(#[case] code: &str) {
    assert_vm_executes(code, vec![RuntimeValue::None]);
}

#[test]
fn inline_module_destructuring_executes() {
    assert_vm_executes(
        r#"module constants: let [pi, ..digits] = [314, 1, 5, 9] | let {major: version} = {"major": 8} end | constants::pi + len(constants::digits) + constants::version"#,
        vec![RuntimeValue::None],
    );
}

#[test]
fn nested_module_paths_execute() {
    assert_vm_executes(
        "module parent: module child: let answer = 40 | def add_two(): answer + 2; end end | parent::child::answer + parent::child::add_two()",
        vec![RuntimeValue::None],
    );
}

#[test]
fn calls_with_256_arguments_execute() {
    let arguments = (0..256).map(|_| "1").collect::<Vec<_>>().join(", ");
    let code = format!("let count = fn(*args): len(args); | count({arguments})");
    assert_vm_executes(&code, vec![RuntimeValue::None]);
}

#[test]
fn dynamic_fixed_arity_call_handles_256_arguments_without_shifting_them() {
    let parameters = (1..=256)
        .map(|index| format!("a{index}"))
        .collect::<Vec<_>>()
        .join(", ");
    let arguments = (0..256).map(|_| "1").collect::<Vec<_>>().join(", ");
    let code = format!("var f = fn({parameters}): a256; | f({arguments})");
    assert_eq!(run(&code), RuntimeValue::Number(1.into()));
}

// Documents real (matching) behavior, not an aspirational "fresh cell per iteration"
// semantics: both engines reuse the same captured binding for `foreach`'s loop variable
// across iterations, so every closure created inside the loop sees the final value.
#[test]
fn foreach_closures_share_the_loop_variables_captured_cell_exact_values() {
    assert_eq!(
        run_with_prelude("let fns = foreach(i, [1, 2, 3]): fn(): i;; | fns | map(fn(f): f();)"),
        RuntimeValue::Array(
            vec![
                RuntimeValue::Number(3.0.into()),
                RuntimeValue::Number(3.0.into()),
                RuntimeValue::Number(3.0.into()),
            ]
            .into()
        )
    );
}

#[rstest]
#[case::self_and_pipe(". + 1 | . * 2", RuntimeValue::Number(42.0.into()))]
#[case::multiple_inputs(". * .", RuntimeValue::Number(7.0.into()))]
#[case::markdown_selector(".h1", heading(1))]
fn compiled_engine_executes_with_input(#[case] code: &str, #[case] input: RuntimeValue) {
    assert_vm_executes(code, vec![input]);
}

#[test]
fn compiled_engine_aggregates_nodes() {
    assert_eq!(
        vm_engine_eval_many(
            ". * 10 | nodes | len()",
            vec![
                RuntimeValue::Number(1.0.into()),
                RuntimeValue::Number(2.0.into()),
                RuntimeValue::Number(3.0.into()),
            ],
        ),
        vec![RuntimeValue::Number(3.0.into())],
    );
}

#[rstest]
#[case::self_is_the_input_value(".", 42.0)]
#[case::self_threads_through_pipe(". + 1 | . * 2", 86.0)]
#[case::self_inside_function_call_is_caller_self("def f(): . + 1; | 42 | f()", 43.0)]
#[case::let_preserves_pipeline_value("let saved = 10 | .", 42.0)]
#[case::assignment_preserves_pipeline_value("var saved = 10 | saved = 20 | .", 42.0)]
#[case::as_preserves_pipeline_value(". + 1 as saved | .", 42.0)]
#[case::top_level_def_preserves_pipeline_value("def identity(): .; | identity()", 42.0)]
#[case::unless_runs_for_falsy_condition("unless(false): . + 1;", 43.0)]
#[case::until_runs_until_condition_is_true("until(. >= 45): . + 1;", 45.0)]
fn programs_with_number_input_yield_number(#[case] code: &str, #[case] expected: f64) {
    assert_eq!(
        run_with_input(code, RuntimeValue::Number(42.0.into())),
        RuntimeValue::Number(expected.into())
    );
}

#[rstest]
#[case::builtin_fallback_string_concat(r#""a" + "b""#, "ab")]
#[case::while_break_with_value("var x = 0 | while(x < 10): x += 1 | if(x == 5): break: \"found\" else: x;", "found")]
#[case::string_interpolation_expr(r#"let name = "World" | s"Hello, ${name}!""#, "Hello, World!")]
#[case::string_interpolation_number(r#"let n = 1 + 2 | s"sum=${n}""#, "sum=3")]
#[case::match_literal_arm("match (2) do | 1: \"one\" | 2: \"two\" | _: \"other\" end", "two")]
#[case::match_type_pattern(
    "match ([1, 2, 3]) do | :array: \"is_array\" | :number: \"is_number\" | _: \"other\" end",
    "is_array"
)]
#[case::let_dict_destruct(r#"let {name: n} = {"name": "Alice"} | n"#, "Alice")]
fn programs_yield_string(#[case] code: &str, #[case] expected: &str) {
    assert_eq!(run(code), RuntimeValue::String(Shared::new(expected.to_string())));
}

#[test]
fn false_if_without_else_yields_none() {
    assert_eq!(run("if(false): 1;"), RuntimeValue::None);
}

#[test]
fn interpolation_can_reference_self() {
    assert_eq!(
        run_with_input(r#"s"value=${self}""#, RuntimeValue::Number(42.0.into())),
        RuntimeValue::String(Shared::new("value=42".to_string()))
    );
}

fn heading(depth: u8) -> RuntimeValue {
    RuntimeValue::new_markdown(mq_markdown::Node::Heading(mq_markdown::Heading {
        values: vec![],
        position: None,
        depth: mq_markdown::HeadingDepth::new(depth).expect("a heading depth"),
    }))
}

#[test]
fn selector_matches_heading_of_the_right_depth() {
    assert_ne!(run_with_input(".h1", heading(1)), RuntimeValue::None);
}

#[test]
fn selector_does_not_match_heading_of_a_different_depth() {
    assert_eq!(run_with_input(".h1", heading(2)), RuntimeValue::None);
}

#[test]
fn selector_does_not_match_non_markdown_input() {
    assert_eq!(
        run_with_input(".h1", RuntimeValue::Number(1.0.into())),
        RuntimeValue::None
    );
}

fn text_node(value: &str) -> mq_markdown::Node {
    mq_markdown::Node::Text(mq_markdown::Text {
        value: value.to_string(),
        position: None,
        escaped: false,
    })
}

fn vm_engine_eval_many(code: &str, inputs: Vec<RuntimeValue>) -> Vec<RuntimeValue> {
    let mut engine = crate::DefaultEngine::default();
    engine.load_builtin_module();
    let compiled = engine.compile(code).unwrap();
    engine
        .eval_compiled(&compiled, inputs.into_iter())
        .unwrap()
        .values()
        .clone()
}

/// Compiles and runs `program` through the same split pipeline as `Engine::eval`.
#[cfg(any(feature = "mqc", not(feature = "debugger")))]
fn run_split<I, R: ModuleResolver>(
    program: &[Shared<Node>],
    inputs: I,
    mut context: EngineRunContext<'_, R>,
) -> Result<Vec<RuntimeValue>, Error>
where
    I: Iterator<Item = RuntimeValue>,
{
    let split = split_program::SplitProgram::compile(program, &mut context, None)?;
    split.run_reusing(
        inputs,
        &context,
        None,
        #[cfg(not(feature = "debugger"))]
        VmEnvCacheKey {
            source: 0,
            names_revision: 0,
            revision: 0,
        },
    )
}

fn assert_vm_executes(code: &str, inputs: Vec<RuntimeValue>) {
    let input_count = inputs.len();
    let values = vm_engine_eval_many(code, inputs);
    assert_eq!(
        values.len(),
        input_count,
        "VM returned an unexpected result count for: {code}"
    );
}

#[rstest]
#[case::first_iteration_self_is_the_incoming_value("while(. == 0): is_none(.);")]
#[case::completes_normally("while(. < 5): . + 1;")]
#[case::cond_false_from_the_start("while(. > 100): . + 1;")]
#[case::first_iteration_break_with_value("while(true): break: 999;")]
#[case::first_iteration_bare_continue("var i = 0 | while(i < 3): i += 1 | if (i == 1): continue else: i;;")]
#[case::later_iteration_bare_break("var i = 0 | while(i < 5): i += 1 | if (i == 3): break else: i;;")]
#[case::later_iteration_bare_continue("var i = 0 | while(i < 5): i += 1 | if (i == 3): continue else: i;;")]
#[case::until_completes_normally("until(. >= 5): . + 1;")]
#[case::until_first_iteration_self_is_the_incoming_value("until(. != 0): is_none(.);")]
fn while_until_executes(#[case] code: &str) {
    assert_vm_executes(code, vec![RuntimeValue::Number(0.0.into())]);
}

/// A closure created inside a loop/match block captures the block's *slot*, not a
/// per-iteration snapshot: a loop variable is one mutable binding reused every
/// iteration, while a closure built before the loop keeps its own outer binding.
#[rstest]
#[case::foreach_loop_var_is_one_binding_shared_by_every_closure(
    "let fns = foreach(x, [1, 2, 3]): fn(): x;; | foreach(f, fns): f();"
)]
#[case::foreach_body_local_is_one_binding_shared_by_every_closure(
    "let fns = foreach(x, [1, 2, 3]): let z = x * 10 | fn(): z;; | foreach(f, fns): f();"
)]
#[case::while_body_local_is_one_binding_shared_by_every_closure(
    "var i = 0 | var fns = [] | while (i < 3): let f = fn(): i; | fns = fns + [f] | i += 1; | foreach(f, fns): f();"
)]
#[case::until_body_local_is_one_binding_shared_by_every_closure(
    "var i = 0 | var fns = [] | until (i >= 3): let f = fn(): i; | fns = fns + [f] | i += 1; | foreach(f, fns): f();"
)]
#[case::loop_body_local_closure_sees_the_value_at_capture_time("loop: let f = fn(): 42; | break: f();")]
#[case::match_arm_closure_captures_the_pattern_bound_var(
    "match([1, 2]) do | [a, b]: do let f = fn(): a + b; | f() end end"
)]
#[case::or_pattern_closure_captures_whichever_alternative_matched(
    "match([9, 8]) do | [a] || [a, _]: do let f = fn(): a; | f() end end"
)]
#[case::closure_built_before_a_loop_keeps_its_own_outer_binding(
    "let x = 100 | let f = fn(): x; | foreach(x, [1, 2, 3]): x; | f()"
)]
fn closures_over_scoped_bindings_execute(#[case] code: &str) {
    assert_vm_executes(code, vec![RuntimeValue::None]);
}

#[rstest]
#[case::top_level_destructuring_let_visible_to_a_sibling_def("let [x] = [1] | def f(): x; | f()")]
#[case::top_level_array_rest_let_visible_to_a_sibling_def("let [x, ..rest] = [1, 2, 3] | def f(): rest; | f()")]
#[case::top_level_as_binding_visible_to_a_sibling_def("1 as x | def f(): x; | f()")]
#[case::top_level_destructuring_var_visible_to_a_sibling_def("var [x] = [1] | def f(): x; | f()")]
#[case::inline_module_let_visible_to_a_sibling_function("module m: let x = 1 | def f(): x; end | m::f()")]
fn forward_declared_top_level_bindings_are_visible_to_a_sibling_def(#[case] code: &str) {
    assert_vm_executes(code, vec![RuntimeValue::None]);
}

#[test]
fn bare_soft_builtin_reference_inside_an_imported_module_becomes_reachable() {
    let code = r#"import "table" | table::tables(to_markdown("| id | v |\n| - | - |\n| 1 | 2 |\n| 1 | 3 |\n")) | first(self) | table::pivot_wider(self, 1, 2)"#;
    assert_vm_executes(code, vec![RuntimeValue::None]);
}

#[cfg(any(feature = "mqc", not(feature = "debugger")))]
#[test]
fn nodes_capture_uses_the_latest_slot_for_a_name_rebound_by_repeated_destructuring() {
    let code = "let [x] = [1] | let [x] = [2] | nodes | x";
    let inputs = vec![RuntimeValue::Number(1.0.into())];
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let results = run_split(
        &program,
        inputs.clone().into_iter(),
        EngineRunContext {
            host_functions: &HostFunctions::default(),
            timeout: None,
            max_call_stack_depth: Options::default().max_call_stack_depth,
            capture_stack_trace: false,
            token_arena,
            module_loader: ModuleLoader::new(StdModuleResolver),
            global_bindings: &[],
            mode: RunMode::Eval,
            preresolved_module_vars: compiler::ResolvedModuleVars::default(),
        },
    )
    .unwrap();
    assert_eq!(results, vec![RuntimeValue::Number(2.0.into())]);
}

#[cfg(not(feature = "debugger"))]
#[rstest]
#[case::copied_then_read_after_nodes(r#"let x = "s" | let y = x | nodes | x + "z""#, "sz")]
#[case::passed_to_call_then_read_after_nodes(r#"def f(a): a; | let x = "s" | let y = f(x) | nodes | x + "z""#, "sz")]
fn nodes_capture_keeps_bindings_read_by_the_last_use_pass(#[case] code: &str, #[case] expected: &str) {
    let mut engine = crate::DefaultEngine::default();
    let compiled = engine.compile(code).unwrap();
    let results = engine
        .eval_compiled(&compiled, vec![RuntimeValue::Number(1.0.into())].into_iter())
        .unwrap();
    assert_eq!(results.values(), &[RuntimeValue::String(expected.to_string().into())]);
}

#[cfg(not(feature = "debugger"))]
#[test]
fn cached_nodes_capture_reuses_precomputed_slots() {
    let mut engine = crate::DefaultEngine::default();
    let compiled = engine.compile("let [x] = [1] | let [x] = [2] | nodes | x").unwrap();

    let results = engine
        .eval_compiled(
            &compiled,
            vec![RuntimeValue::Number(1.0.into()), RuntimeValue::Number(2.0.into())].into_iter(),
        )
        .unwrap();

    assert_eq!(results.values(), &[RuntimeValue::Number(2.0.into())]);
    assert!(compiled.vm_cache().and_then(|cache| cache.get()).is_some());
}

#[rstest]
#[case::while_first_iteration_bare_break("while(true): break;")]
#[case::until_first_iteration_bare_break("until(false): break;")]
#[case::while_first_iteration_bare_break_through_try("while(true): try: break catch: 1;;")]
#[case::until_first_iteration_bare_break_through_try("until(false): try: break catch: 1;;")]
fn bare_break_before_any_completed_iteration_returns_none(#[case] code: &str) {
    assert_eq!(
        run_with_input(code, RuntimeValue::Number(7.0.into())),
        RuntimeValue::None
    );
}

#[rstest]
#[case::while_first_iteration_break_with_value("while(true): break: 999;")]
#[case::until_first_iteration_break_with_value("until(false): break: 999;")]
#[case::while_first_iteration_break_with_value_through_try("while(true): try: break: 999 catch: 1;;")]
#[case::until_first_iteration_break_with_value_through_try("until(false): try: break: 999 catch: 1;;")]
fn break_with_value_before_any_completed_iteration_returns_its_value(#[case] code: &str) {
    assert_eq!(
        run_with_input(code, RuntimeValue::Number(7.0.into())),
        RuntimeValue::Number(999.0.into())
    );
}

#[cfg(any(feature = "mqc", not(feature = "debugger")))]
#[test]
fn nodes_aggregates_per_input_results_into_one_run() {
    // `nodes` (see `split_at_nodes`/`run_nodes_aggregate`) collects every input's
    // per-input result into one array and runs the rest of the program against that
    // array once, rather than once per input. `len()` here only makes sense read that
    // way (3 individual numbers each have no `len`, but an array of 3 does).
    let code = "nodes | len()";
    let inputs = vec![
        RuntimeValue::Number(1.0.into()),
        RuntimeValue::Number(2.0.into()),
        RuntimeValue::Number(3.0.into()),
    ];
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let results = run_split(
        &program,
        inputs.clone().into_iter(),
        EngineRunContext {
            host_functions: &HostFunctions::default(),
            timeout: None,
            max_call_stack_depth: Options::default().max_call_stack_depth,
            capture_stack_trace: false,
            token_arena,
            module_loader: ModuleLoader::new(StdModuleResolver),
            global_bindings: &[],
            mode: RunMode::Eval,
            preresolved_module_vars: compiler::ResolvedModuleVars::default(),
        },
    )
    .unwrap();
    assert_eq!(results, vec![RuntimeValue::Number(3.0.into())]);
}

#[cfg(feature = "debugger")]
#[test]
fn nodes_split_also_works_through_the_debugger_hooked_entry_point() {
    let code = "nodes | len()";
    let inputs = vec![
        RuntimeValue::Number(1.0.into()),
        RuntimeValue::Number(2.0.into()),
        RuntimeValue::Number(3.0.into()),
    ];
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let debugger = Shared::new(SharedCell::new(crate::Debugger::new()));
    let handler: Shared<SharedCell<Box<dyn DebuggerHandler>>> = Shared::new(SharedCell::new(Box::new(
        crate::runtime::debugger::DefaultDebuggerHandler,
    )));
    let results = compile_and_run_debugged(
        &program,
        inputs.into_iter(),
        DebugRunContext {
            engine: EngineRunContext {
                host_functions: &HostFunctions::default(),
                timeout: None,
                max_call_stack_depth: Options::default().max_call_stack_depth,
                capture_stack_trace: false,
                token_arena,
                module_loader: ModuleLoader::new(StdModuleResolver),
                global_bindings: &[],
                mode: RunMode::Eval,
                preresolved_module_vars: compiler::ResolvedModuleVars::default(),
            },
            debugger,
            handler,
            source: Source {
                name: None,
                code: code.to_string(),
            },
        },
    )
    .unwrap();
    assert_eq!(results, vec![RuntimeValue::Number(3.0.into())]);
}

#[cfg(any(feature = "mqc", not(feature = "debugger")))]
#[test]
fn nodes_runs_the_pre_nodes_portion_once_per_input_first() {
    let code = ". * 10 | nodes | len()";
    let inputs = vec![RuntimeValue::Number(1.0.into()), RuntimeValue::Number(2.0.into())];
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let results = run_split(
        &program,
        inputs.clone().into_iter(),
        EngineRunContext {
            host_functions: &HostFunctions::default(),
            timeout: None,
            max_call_stack_depth: Options::default().max_call_stack_depth,
            capture_stack_trace: false,
            token_arena,
            module_loader: ModuleLoader::new(StdModuleResolver),
            global_bindings: &[],
            mode: RunMode::Eval,
            preresolved_module_vars: compiler::ResolvedModuleVars::default(),
        },
    )
    .unwrap();
    assert_eq!(results, vec![RuntimeValue::Number(2.0.into())]);
}

#[cfg(any(feature = "mqc", not(feature = "debugger")))]
#[test]
fn markdown_fragment_input_that_matches_at_the_top_runs_only_once() {
    let fragment = mq_markdown::Node::Fragment(mq_markdown::Fragment {
        values: vec![text_node("a"), text_node("b")],
    });
    let code = r#"s"[${to_string(.)}]""#;
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let results = run_split(
        &program,
        std::iter::once(RuntimeValue::new_markdown(fragment.clone())),
        EngineRunContext {
            host_functions: &HostFunctions::default(),
            timeout: None,
            max_call_stack_depth: Options::default().max_call_stack_depth,
            capture_stack_trace: false,
            token_arena,
            module_loader: ModuleLoader::new(StdModuleResolver),
            global_bindings: &[],
            mode: RunMode::Eval,
            preresolved_module_vars: compiler::ResolvedModuleVars::default(),
        },
    )
    .unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].to_string(), "[a\nb]");
}

#[cfg(any(feature = "mqc", not(feature = "debugger")))]
#[test]
fn markdown_selector_recurses_into_a_non_matching_container_to_find_matches_below() {
    let matching_child = mq_markdown::Node::Heading(mq_markdown::Heading {
        values: vec![],
        position: None,
        depth: mq_markdown::HeadingDepth::H1,
    });
    let outer = mq_markdown::Node::Heading(mq_markdown::Heading {
        values: vec![matching_child.clone(), text_node("no match anywhere")],
        position: None,
        depth: mq_markdown::HeadingDepth::H2,
    });
    let code = ".h1";
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let results = run_split(
        &program,
        std::iter::once(RuntimeValue::new_markdown(outer.clone())),
        EngineRunContext {
            host_functions: &HostFunctions::default(),
            timeout: None,
            max_call_stack_depth: Options::default().max_call_stack_depth,
            capture_stack_trace: false,
            token_arena,
            module_loader: ModuleLoader::new(StdModuleResolver),
            global_bindings: &[],
            mode: RunMode::Eval,
            preresolved_module_vars: compiler::ResolvedModuleVars::default(),
        },
    )
    .unwrap();
    assert_eq!(results, vec![RuntimeValue::new_markdown(matching_child)]);
}

#[cfg(any(feature = "mqc", not(feature = "debugger")))]
#[test]
fn non_fragment_markdown_input_still_runs_the_query_once() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(".h1", Shared::clone(&token_arena)).unwrap();
    let results = run_split(
        &program,
        std::iter::once(heading(1)),
        EngineRunContext {
            host_functions: &HostFunctions::default(),
            timeout: None,
            max_call_stack_depth: Options::default().max_call_stack_depth,
            capture_stack_trace: false,
            token_arena,
            module_loader: ModuleLoader::new(StdModuleResolver),
            global_bindings: &[],
            mode: RunMode::Eval,
            preresolved_module_vars: compiler::ResolvedModuleVars::default(),
        },
    )
    .unwrap();
    assert_ne!(results[0], RuntimeValue::None);
}

#[test]
fn runtime_error_carries_a_source_token() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("1 | 1 / 0", Shared::clone(&token_arena)).unwrap();
    let err = compile_and_run(&program, token_arena).unwrap_err();
    let Error::Vm(vm_err) = err else {
        panic!("expected a VM error, got {err}");
    };
    assert!(
        vm_err.token_id().is_some(),
        "division-by-zero error should carry a source token"
    );
}

#[test]
fn timeout_enabled_execution_still_checks_the_deadline() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("loop: 1;", Shared::clone(&token_arena)).unwrap();
    let err = compile_and_run_full(
        &program,
        RuntimeValue::None,
        &HostFunctions::default(),
        Some(std::time::Duration::ZERO),
        token_arena,
    )
    .unwrap_err();

    assert!(matches!(
        err,
        Error::Vm(interpreter::VmError::Located(inner, _))
            if matches!(*inner, interpreter::VmError::Timeout(_))
    ));
}

#[test]
fn expired_timeout_rejects_a_short_query_before_it_runs() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("1", Shared::clone(&token_arena)).unwrap();
    let err = compile_and_run_full(
        &program,
        RuntimeValue::None,
        &HostFunctions::default(),
        Some(std::time::Duration::ZERO),
        token_arena,
    )
    .unwrap_err();

    assert!(matches!(
        err,
        Error::Vm(interpreter::VmError::Located(inner, _))
            if matches!(*inner, interpreter::VmError::Timeout(_))
    ));
}

#[test]
fn try_depth_limit_returns_its_unstarted_frame_to_the_pool() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("try: 1 catch(e): 2;", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    let (result, pools) = interpreter::run_with_globals_and_pools(
        &compiled,
        RuntimeValue::None,
        &HostFunctions::default(),
        None,
        0,
        &[],
        ExecutionPools::default(),
    );

    assert!(
        matches!(result, Err(interpreter::VmError::Located(inner, _)) if matches!(*inner, interpreter::VmError::RecursionError(0)))
    );
    // The top-level frame and the try frame both have no captures and are reusable.
    assert_eq!(pools.pooled_local_frame_count(), 2);
}

/// Regression: mq call depth used to equal native Rust stack depth, so a high
/// `max_call_stack_depth` could overflow the OS thread stack instead of hitting
/// `RecursionError`. The trampoline's `Vec<Frame>` is heap-bound, so this must just complete.
#[rstest]
#[case::plain_recursion("def f(n): if (n <= 0): 0 else: 1 + f(n - 1); | f(100000)")]
#[case::recursion_through_try_catch("def f(n): if (n <= 0): 0 else: try: 1 + f(n - 1) catch(e): -1; | f(100000)")]
fn deep_non_tail_recursion_does_not_overflow_the_native_stack(#[case] code: &str) {
    assert_eq!(
        run_with_max_depth(code, 1_000_000).unwrap(),
        RuntimeValue::Number(100000.into())
    );
}

#[cfg(feature = "debugger")]
#[test]
fn debugger_metadata_tracks_boundaries_and_static_slots() {
    use super::bytecode::OpCode;
    use super::debug_symbols::DebugSlot;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        "let outer = 10 | let f = fn(inner): outer + inner; | f(2)",
        Shared::clone(&token_arena),
    )
    .unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(
        compiled.chunks[0]
            .code
            .iter()
            .any(|op| matches!(op, OpCode::StmtBoundary(_)))
    );
    assert_eq!(
        compiled.chunks[0]
            .debug_symbols
            .bindings()
            .iter()
            .find(|(name, _)| *name == crate::Ident::new("outer"))
            .map(|(_, slot)| *slot),
        Some(DebugSlot::Local(Slot::new(1)))
    );
    assert!(
        compiled.chunks[1]
            .debug_symbols
            .bindings()
            .contains(&(crate::Ident::new("outer"), DebugSlot::Upvalue(UpvalueIdx::new(0))))
    );
    assert!(
        compiled.chunks[1]
            .debug_symbols
            .bindings()
            .contains(&(crate::Ident::new("inner"), DebugSlot::Local(Slot::new(1))))
    );
}

#[cfg(feature = "debugger")]
#[test]
fn debugger_hook_receives_live_bindings_and_call_stack() {
    use super::interpreter::{DebugEvent, DebugHook};

    #[derive(Default)]
    struct Recorder(Vec<DebugEvent>);

    impl DebugHook for Recorder {
        fn on_boundary(&mut self, event: DebugEvent) -> Result<(), super::interpreter::VmError> {
            self.0.push(event);
            Ok(())
        }

        fn on_explicit_breakpoint(&mut self, event: DebugEvent) -> Result<(), super::interpreter::VmError> {
            self.0.push(event);
            Ok(())
        }
    }

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        "let outer = 10 | let f = fn(inner): outer + inner; | f(2)",
        Shared::clone(&token_arena),
    )
    .unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();
    let mut recorder = Recorder::default();

    let result = interpreter::run_with_debug_hook_and_globals(
        &compiled,
        RuntimeValue::None,
        interpreter::RunOptions {
            host_functions: &HostFunctions::default(),
            timeout: None,
            max_call_stack_depth: Options::default().max_call_stack_depth,
            capture_stack_trace: false,
            global_bindings: &[],
        },
        &mut recorder,
    )
    .unwrap();

    assert_eq!(result, RuntimeValue::Number(12.0.into()));
    let function_event = recorder
        .0
        .iter()
        .find(|event| {
            event
                .bindings
                .contains(&(crate::Ident::new("inner"), RuntimeValue::Number(2.0.into())))
        })
        .expect("function body should emit a boundary with its parameter");
    assert!(
        function_event
            .bindings
            .contains(&(crate::Ident::new("outer"), RuntimeValue::Number(10.0.into())))
    );
    assert_eq!(function_event.call_stack.len(), 1);
    assert_eq!(function_event.token_id, function_event.node.token_id);
    assert_eq!(function_event.current_value, RuntimeValue::None);
}

#[cfg(feature = "debugger")]
#[test]
fn debugger_boundary_fires_once_per_call_with_a_literal_argument() {
    use super::interpreter::{DebugEvent, DebugHook};

    #[derive(Default)]
    struct Recorder(Vec<DebugEvent>);

    impl DebugHook for Recorder {
        fn on_boundary(&mut self, event: DebugEvent) -> Result<(), super::interpreter::VmError> {
            self.0.push(event);
            Ok(())
        }

        fn on_explicit_breakpoint(&mut self, event: DebugEvent) -> Result<(), super::interpreter::VmError> {
            self.0.push(event);
            Ok(())
        }
    }

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("let f = fn(x): x; | f(1)", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();
    let mut recorder = Recorder::default();

    interpreter::run_with_debug_hook_and_globals(
        &compiled,
        RuntimeValue::None,
        interpreter::RunOptions {
            host_functions: &HostFunctions::default(),
            timeout: None,
            max_call_stack_depth: Options::default().max_call_stack_depth,
            capture_stack_trace: false,
            global_bindings: &[],
        },
        &mut recorder,
    )
    .unwrap();

    let call_boundaries = recorder
        .0
        .iter()
        .filter(|event| matches!(&event.node.expr, Expr::Call(ident, _) if ident.name == crate::Ident::new("f")))
        .count();
    assert_eq!(
        call_boundaries, 1,
        "resyncing current_node after a call's arguments must not re-trigger the debugger boundary"
    );
}

#[cfg(feature = "debugger")]
#[test]
fn dynamic_call_caller_node_is_the_call_expression_not_the_last_argument() {
    use super::interpreter::{DebugEvent, DebugHook};

    #[derive(Default)]
    struct Recorder(Vec<DebugEvent>);

    impl DebugHook for Recorder {
        fn on_boundary(&mut self, event: DebugEvent) -> Result<(), super::interpreter::VmError> {
            self.0.push(event);
            Ok(())
        }

        fn on_explicit_breakpoint(&mut self, event: DebugEvent) -> Result<(), super::interpreter::VmError> {
            self.0.push(event);
            Ok(())
        }
    }

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("let f = fn(x): x; | (f)(1)", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();
    let mut recorder = Recorder::default();

    interpreter::run_with_debug_hook_and_globals(
        &compiled,
        RuntimeValue::None,
        interpreter::RunOptions {
            host_functions: &HostFunctions::default(),
            timeout: None,
            max_call_stack_depth: Options::default().max_call_stack_depth,
            capture_stack_trace: false,
            global_bindings: &[],
        },
        &mut recorder,
    )
    .unwrap();

    let inside_function = recorder
        .0
        .iter()
        .find(|event| event.call_stack.len() == 1)
        .expect("a boundary inside f's body should have one caller frame");
    let caller = inside_function.call_stack.last().unwrap();
    assert!(
        matches!(caller.expr, Expr::CallDynamic(_, _)),
        "caller node should be the dynamic call expression, not the last-compiled argument"
    );
}

#[cfg(feature = "debugger")]
#[test]
fn debugger_hook_exposes_closure_bindings() {
    use super::interpreter::{DebugEvent, DebugHook};

    #[derive(Default)]
    struct Recorder(Vec<DebugEvent>);

    impl DebugHook for Recorder {
        fn on_boundary(&mut self, event: DebugEvent) -> Result<(), super::interpreter::VmError> {
            self.0.push(event);
            Ok(())
        }

        fn on_explicit_breakpoint(&mut self, event: DebugEvent) -> Result<(), super::interpreter::VmError> {
            self.0.push(event);
            Ok(())
        }
    }

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("let f = fn(x): x; | breakpoint() | f(1)", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();
    let mut recorder = Recorder::default();
    interpreter::run_with_debug_hook_and_globals(
        &compiled,
        RuntimeValue::None,
        interpreter::RunOptions {
            host_functions: &HostFunctions::default(),
            timeout: None,
            max_call_stack_depth: Options::default().max_call_stack_depth,
            capture_stack_trace: false,
            global_bindings: &[],
        },
        &mut recorder,
    )
    .unwrap();

    assert!(recorder.0.iter().any(|event| {
        event
            .bindings
            .iter()
            .any(|(name, value)| *name == crate::Ident::new("f") && matches!(value, RuntimeValue::Closure(_)))
    }));
}

#[cfg(feature = "debugger")]
#[test]
fn vm_debugger_hook_adapts_breakpoints_to_existing_handler() {
    use crate::{DebugContext, DebuggerAction, DebuggerHandler, Source, get_token};
    use std::sync::{Arc, Mutex};

    #[derive(Debug)]
    struct RecordingHandler {
        inner_values: Arc<Mutex<Vec<RuntimeValue>>>,
        #[cfg(feature = "debug-trace")]
        operand_stacks: Arc<Mutex<Vec<Vec<RuntimeValue>>>>,
    }

    impl DebuggerHandler for RecordingHandler {
        fn on_breakpoint_hit(&self, _breakpoint: &crate::Breakpoint, context: &DebugContext) -> DebuggerAction {
            if let Some((_, value)) = context
                .vm_bindings()
                .into_iter()
                .find(|(name, _)| *name == crate::Ident::new("inner"))
            {
                self.inner_values.lock().unwrap().push(value);
            }
            #[cfg(feature = "debug-trace")]
            self.operand_stacks.lock().unwrap().push(context.operand_stack.clone());
            DebuggerAction::Continue
        }
    }

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        "let outer = 10 |\nlet f = fn(inner):\nouter + inner; |\nf(2)",
        Shared::clone(&token_arena),
    )
    .unwrap();
    let compiled = compiler::compile_program(
        &program,
        Shared::clone(&token_arena),
        ModuleLoader::new(StdModuleResolver),
    )
    .unwrap();
    let function_token_id = compiled.chunks[1].debug_nodes[0].0;
    let function_line = get_token(&token_arena, function_token_id).range.start.line as usize;

    let debugger = Shared::new(SharedCell::new(crate::Debugger::new()));
    debugger.write().unwrap().activate();
    debugger.write().unwrap().add_breakpoint_with_options(
        function_line,
        None,
        None,
        Some("is_expected(inner) && outer == 10".to_string()),
        None,
        None,
    );
    let inner_values = Arc::new(Mutex::new(Vec::new()));
    #[cfg(feature = "debug-trace")]
    let operand_stacks = Arc::new(Mutex::new(Vec::new()));
    let handler: Shared<SharedCell<Box<dyn DebuggerHandler>>> =
        Shared::new(SharedCell::new(Box::new(RecordingHandler {
            inner_values: Arc::clone(&inner_values),
            #[cfg(feature = "debug-trace")]
            operand_stacks: Arc::clone(&operand_stacks),
        })));
    let mut host_functions = HostFunctions::default();
    host_functions.insert("is_expected", |args: &[RuntimeValue]| {
        Ok(RuntimeValue::Boolean(matches!(
            args.first(),
            Some(RuntimeValue::Number(number)) if number.value() == 2.0
        )))
    });
    let mut hook = debugger::VmDebuggerHook::new(
        debugger,
        handler,
        token_arena,
        Source {
            name: None,
            code: String::new(),
        },
        Default::default(),
        ModuleLoader::new(StdModuleResolver),
        host_functions,
    );

    interpreter::run_with_debug_hook_and_globals(
        &compiled,
        RuntimeValue::None,
        interpreter::RunOptions {
            host_functions: &HostFunctions::default(),
            timeout: None,
            max_call_stack_depth: Options::default().max_call_stack_depth,
            capture_stack_trace: false,
            global_bindings: &[],
        },
        &mut hook,
    )
    .unwrap();

    assert!(inner_values.lock().unwrap().contains(&RuntimeValue::Number(2.0.into())));
    #[cfg(feature = "debug-trace")]
    assert!(!operand_stacks.lock().unwrap().is_empty());
}

#[cfg(feature = "debugger")]
#[rstest]
#[case::second_add_operator(13, "zbc")]
#[case::later_operand(15, "abc")]
fn chained_add_assign_keeps_the_target_until_stored_when_debugged(#[case] column: usize, #[case] expected: &str) {
    use crate::{DebugContext, DebuggerAction, DebuggerHandler, Source};
    use std::sync::{Arc, Mutex};

    #[derive(Debug)]
    struct MutatingHandler {
        seen: Arc<Mutex<Vec<RuntimeValue>>>,
    }

    impl DebuggerHandler for MutatingHandler {
        fn on_breakpoint_hit(&self, _breakpoint: &crate::Breakpoint, context: &DebugContext) -> DebuggerAction {
            let target = context
                .vm_bindings()
                .into_iter()
                .find(|(name, _)| *name == crate::Ident::new("s"));
            self.seen.lock().unwrap().extend(target.map(|(_, value)| value));
            assert!(context.set_vm_variable("s", RuntimeValue::String(Shared::new("z".into())), false));
            DebuggerAction::Continue
        }
    }

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        "var s = \"a\" |\ns = s + \"b\" + \"c\" |\ns",
        Shared::clone(&token_arena),
    )
    .unwrap();
    let compiled = compiler::compile_program(
        &program,
        Shared::clone(&token_arena),
        ModuleLoader::new(StdModuleResolver),
    )
    .unwrap();

    let debugger = Shared::new(SharedCell::new(crate::Debugger::new()));
    debugger.write().unwrap().activate();
    debugger
        .write()
        .unwrap()
        .add_breakpoint_with_options(2, Some(column), None, None, None, None);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let handler: Shared<SharedCell<Box<dyn DebuggerHandler>>> =
        Shared::new(SharedCell::new(Box::new(MutatingHandler {
            seen: Arc::clone(&seen),
        })));
    let mut hook = debugger::VmDebuggerHook::new(
        debugger,
        handler,
        token_arena,
        Source {
            name: None,
            code: String::new(),
        },
        Default::default(),
        ModuleLoader::new(StdModuleResolver),
        HostFunctions::default(),
    );

    let result = interpreter::run_with_debug_hook_and_globals(
        &compiled,
        RuntimeValue::None,
        interpreter::RunOptions {
            host_functions: &HostFunctions::default(),
            timeout: None,
            max_call_stack_depth: Options::default().max_call_stack_depth,
            capture_stack_trace: false,
            global_bindings: &[],
        },
        &mut hook,
    )
    .unwrap();

    assert_eq!(
        *seen.lock().unwrap(),
        vec![RuntimeValue::String(Shared::new("a".into()))]
    );
    assert_eq!(result.to_string(), expected);
}

#[cfg(feature = "debugger")]
#[rstest]
#[case::local_slot("let x = 1 |\nx + 1", 0, "x", false, true, 42)]
#[case::captured_upvalue("let x = 1 |\nlet f = fn():\n  x + 1; |\nf()", 1, "x", true, true, 42)]
#[case::top_level_global_scope("let x = 1 |\nx + 1", 0, "x", true, true, 42)]
#[case::unknown_binding("let x = 1 |\nx + 1", 0, "missing", false, false, 2)]
fn vm_debugger_hook_applies_live_frame_writes(
    #[case] code: &str,
    #[case] target_chunk: usize,
    #[case] name: &str,
    #[case] prefer_upvalue: bool,
    #[case] write_expected: bool,
    #[case] expected: i64,
) {
    use crate::{DebugContext, DebuggerAction, DebuggerHandler, Source, get_token};

    #[derive(Debug)]
    struct MutatingHandler {
        name: String,
        prefer_upvalue: bool,
        write_expected: bool,
    }

    impl DebuggerHandler for MutatingHandler {
        fn on_breakpoint_hit(&self, _breakpoint: &crate::Breakpoint, context: &DebugContext) -> DebuggerAction {
            assert_eq!(
                context.set_vm_variable(&self.name, RuntimeValue::Number(41.into()), self.prefer_upvalue),
                self.write_expected
            );
            DebuggerAction::Continue
        }
    }

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(
        &program,
        Shared::clone(&token_arena),
        ModuleLoader::new(StdModuleResolver),
    )
    .unwrap();
    let line = compiled.chunks[target_chunk]
        .debug_nodes
        .iter()
        .map(|(token_id, _)| get_token(&token_arena, *token_id).range.start.line as usize)
        .max()
        .unwrap();

    let debugger = Shared::new(SharedCell::new(crate::Debugger::new()));
    debugger.write().unwrap().activate();
    debugger
        .write()
        .unwrap()
        .add_breakpoint_with_options(line, None, None, None, None, None);
    let handler: Shared<SharedCell<Box<dyn DebuggerHandler>>> =
        Shared::new(SharedCell::new(Box::new(MutatingHandler {
            name: name.to_string(),
            prefer_upvalue,
            write_expected,
        })));
    let mut hook = debugger::VmDebuggerHook::new(
        debugger,
        handler,
        token_arena,
        Source {
            name: None,
            code: String::new(),
        },
        Default::default(),
        ModuleLoader::new(StdModuleResolver),
        HostFunctions::default(),
    );

    let result = interpreter::run_with_debug_hook_and_globals(
        &compiled,
        RuntimeValue::None,
        interpreter::RunOptions {
            host_functions: &HostFunctions::default(),
            timeout: None,
            max_call_stack_depth: Options::default().max_call_stack_depth,
            capture_stack_trace: false,
            global_bindings: &[],
        },
        &mut hook,
    )
    .unwrap();

    assert_eq!(result, RuntimeValue::Number(expected.into()));
}

#[cfg(feature = "debugger")]
#[test]
fn breakpoint_builtin_pauses_unconditionally_with_no_registered_breakpoints() {
    use crate::{DebugContext, DebuggerAction, DebuggerHandler, Source};
    use std::sync::{Arc, Mutex};

    #[derive(Debug)]
    struct RecordingHandler(Arc<Mutex<Vec<RuntimeValue>>>);

    impl DebuggerHandler for RecordingHandler {
        fn on_breakpoint_hit(&self, _breakpoint: &crate::Breakpoint, context: &DebugContext) -> DebuggerAction {
            self.0.lock().unwrap().push(context.current_value.clone());
            DebuggerAction::Continue
        }
    }

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("1 | breakpoint() | . + 10", Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(
        &program,
        Shared::clone(&token_arena),
        ModuleLoader::new(StdModuleResolver),
    )
    .unwrap();

    let debugger = Shared::new(SharedCell::new(crate::Debugger::new()));
    debugger.write().unwrap().activate();
    assert!(debugger.read().unwrap().list_breakpoints().is_empty());

    let hit_values = Arc::new(Mutex::new(Vec::new()));
    let handler: Shared<SharedCell<Box<dyn DebuggerHandler>>> =
        Shared::new(SharedCell::new(Box::new(RecordingHandler(Arc::clone(&hit_values)))));
    let mut hook = debugger::VmDebuggerHook::new(
        debugger,
        handler,
        token_arena,
        Source {
            name: None,
            code: String::new(),
        },
        Default::default(),
        ModuleLoader::new(StdModuleResolver),
        HostFunctions::default(),
    );

    let result = interpreter::run_with_debug_hook_and_globals(
        &compiled,
        RuntimeValue::None,
        interpreter::RunOptions {
            host_functions: &HostFunctions::default(),
            timeout: None,
            max_call_stack_depth: Options::default().max_call_stack_depth,
            capture_stack_trace: false,
            global_bindings: &[],
        },
        &mut hook,
    )
    .unwrap();

    assert_eq!(result, RuntimeValue::Number(11.0.into()));
    assert_eq!(
        hit_values.lock().unwrap().as_slice(),
        &[RuntimeValue::Number(1.0.into())]
    );
}

#[cfg(feature = "debugger")]
#[test]
fn vm_debugger_hook_evaluates_hit_conditions_and_logpoints() {
    use crate::{DebugContext, DebuggerHandler, Source, get_token};
    use std::sync::{Arc, Mutex};

    #[derive(Debug)]
    struct LogHandler(Arc<Mutex<Vec<String>>>);

    impl DebuggerHandler for LogHandler {
        fn on_log_point(&self, _breakpoint: &crate::Breakpoint, message: &str, _context: &DebugContext) {
            self.0.lock().unwrap().push(message.to_string());
        }
    }

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        "let outer = 10 |\nlet f = fn(inner):\nouter + inner; |\nf(2)",
        Shared::clone(&token_arena),
    )
    .unwrap();
    let compiled = compiler::compile_program(
        &program,
        Shared::clone(&token_arena),
        ModuleLoader::new(StdModuleResolver),
    )
    .unwrap();
    let function_token_id = compiled.chunks[1].debug_nodes[0].0;
    let function_line = get_token(&token_arena, function_token_id).range.start.line as usize;

    let debugger = Shared::new(SharedCell::new(crate::Debugger::new()));
    debugger.write().unwrap().activate();
    debugger.write().unwrap().add_breakpoint_with_options(
        function_line,
        None,
        None,
        None,
        Some("1".to_string()),
        Some("inner=${inner}, outer=${outer}".to_string()),
    );
    let messages = Arc::new(Mutex::new(Vec::new()));
    let handler: Shared<SharedCell<Box<dyn DebuggerHandler>>> =
        Shared::new(SharedCell::new(Box::new(LogHandler(Arc::clone(&messages)))));
    let mut hook = debugger::VmDebuggerHook::new(
        debugger,
        handler,
        token_arena,
        Source {
            name: None,
            code: String::new(),
        },
        Default::default(),
        ModuleLoader::new(StdModuleResolver),
        HostFunctions::default(),
    );

    interpreter::run_with_debug_hook_and_globals(
        &compiled,
        RuntimeValue::None,
        interpreter::RunOptions {
            host_functions: &HostFunctions::default(),
            timeout: None,
            max_call_stack_depth: Options::default().max_call_stack_depth,
            capture_stack_trace: false,
            global_bindings: &[],
        },
        &mut hook,
    )
    .unwrap();

    assert!(
        messages
            .lock()
            .unwrap()
            .iter()
            .any(|message| message == "inner=2, outer=10")
    );
}

#[test]
fn host_function_is_called_when_not_a_builtin_or_local() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("double(21)", Shared::clone(&token_arena)).unwrap();
    let mut host_functions = HostFunctions::default();
    host_functions.insert("double", |args: &[RuntimeValue]| {
        let RuntimeValue::Number(n) = &args[0] else {
            return Err("expected a number".into());
        };
        Ok(RuntimeValue::Number((n.value() * 2.0).into()))
    });
    let result = compile_and_run_full(&program, RuntimeValue::None, &host_functions, None, token_arena).unwrap();
    assert_eq!(result, RuntimeValue::Number(42.0.into()));
}

#[test]
fn undefined_call_with_no_matching_host_function_errors() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("totally_undefined_name(1)", Shared::clone(&token_arena)).unwrap();
    let err = compile_and_run(&program, token_arena).unwrap_err();
    assert!(matches!(err, Error::Vm(_)));
}

#[rstest]
#[case::missing_required("def add(a, b): a + b; | add()", 2, 0)]
#[case::pipeline_self_cannot_fill_two_required_params("def add(a, b): a + b; | 10 | add()", 2, 0)]
#[case::variadic_function_still_requires_more_than_one_missing_required_param(
    "def add(a, b, *rest): a + b + len(rest); | add()",
    2,
    0
)]
#[case::too_many_required("def add(a, b): a + b; | add(1, 2, 3)", 2, 3)]
#[case::too_many_optional("def add(a, b = 1): a + b; | add(1, 2, 3)", 2, 3)]
#[case::too_many_zero_arity("def constant(): 1; | constant(1)", 0, 1)]
fn invalid_function_arity_reports_the_declared_bounds(
    #[case] code: &str,
    #[case] expected: usize,
    #[case] actual: usize,
) {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let err = compile_and_run(&program, token_arena).unwrap_err();
    assert!(
        matches!(err, Error::Vm(interpreter::VmError::Located(inner, _)) if matches!(*inner, interpreter::VmError::ArityMismatch { expected: got_expected, actual: got_actual, .. } if got_expected as usize == expected && got_actual as usize == actual))
    );
}

#[test]
fn large_call_arity_error_reports_the_full_argument_count() {
    let arguments = (0..256).map(|_| "1").collect::<Vec<_>>().join(", ");
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        &format!("var f = fn(value): value; | f({arguments})"),
        Shared::clone(&token_arena),
    )
    .unwrap();
    let err = compile_and_run(&program, token_arena).unwrap_err();
    assert!(
        matches!(err, Error::Vm(interpreter::VmError::Located(inner, _)) if matches!(*inner, interpreter::VmError::ArityMismatch { expected: 1, actual: 256, .. }))
    );
}

#[cfg(not(feature = "debugger"))]
#[test]
fn cached_program_restores_execution_pools_after_each_run() {
    let mut engine = crate::DefaultEngine::default();
    let compiled = engine.compile("let value = 1 | value + 1").unwrap();

    for _ in 0..2 {
        assert_eq!(
            engine
                .eval_compiled(&compiled, std::iter::once(RuntimeValue::None))
                .unwrap()
                .values(),
            &[RuntimeValue::Number(2.into())]
        );
        assert!(
            compiled
                .vm_cache()
                .and_then(|cache| cache.get())
                .is_some_and(|cached| cached.has_available_execution_pools())
        );
    }
}

#[cfg(not(feature = "debugger"))]
#[test]
fn unchanged_engine_globals_reuse_their_vm_snapshot() {
    let state = VmState::<DefaultModuleResolver>::default();
    state.define("answer".into(), RuntimeValue::Number(42.into()));

    let (first, first_key) = state.global_bindings_snapshot_with_key();
    let (second, second_key) = state.global_bindings_snapshot_with_key();
    assert!(Shared::ptr_eq(&first, &second));
    assert_eq!(first_key, second_key);

    state.define("answer".into(), RuntimeValue::Number(43.into()));
    let (updated, updated_key) = state.global_bindings_snapshot_with_key();
    assert!(!Shared::ptr_eq(&first, &updated));
    assert_ne!(first_key, updated_key);
    assert_eq!(updated.as_ref(), &[("answer".into(), RuntimeValue::Number(43.into()))]);
}

#[cfg(not(feature = "debugger"))]
#[test]
fn batched_global_updates_publish_one_snapshot() {
    let state = VmState::<DefaultModuleResolver>::default();
    state.define_many([
        ("__FILE__".into(), RuntimeValue::String(Shared::new("first.md".into()))),
        (
            "__FILE_NAME__".into(),
            RuntimeValue::String(Shared::new("first.md".into())),
        ),
    ]);
    let (_, first_key) = state.global_bindings_snapshot_with_key();

    state.define_many([
        ("__FILE__".into(), RuntimeValue::String(Shared::new("second.md".into()))),
        (
            "__FILE_NAME__".into(),
            RuntimeValue::String(Shared::new("second.md".into())),
        ),
    ]);
    let (snapshot, second_key) = state.global_bindings_snapshot_with_key();
    assert_eq!(second_key.revision, first_key.revision + 1);
    assert_eq!(second_key.names_revision, first_key.names_revision);
    assert_eq!(snapshot.len(), 2);
}

#[cfg(not(feature = "debugger"))]
#[test]
fn cached_program_reuses_bytecode_when_only_global_values_change() {
    let mut engine = crate::DefaultEngine::default();
    engine.define_string_value("__FILE__", "first.md");
    let compiled = engine.compile("__FILE__").unwrap();

    assert_eq!(
        engine
            .eval_compiled(&compiled, std::iter::once(RuntimeValue::None))
            .unwrap()
            .values(),
        &[RuntimeValue::String(Shared::new("first.md".into()))]
    );
    let first = compiled.vm_cache().and_then(|cache| cache.get()).unwrap();

    engine.define_string_value("__FILE__", "second.md");
    assert_eq!(
        engine
            .eval_compiled(&compiled, std::iter::once(RuntimeValue::None))
            .unwrap()
            .values(),
        &[RuntimeValue::String(Shared::new("second.md".into()))]
    );
    let second = compiled.vm_cache().and_then(|cache| cache.get()).unwrap();
    assert!(Shared::ptr_eq(&first, &second), "value updates should reuse bytecode");

    engine.define_string_value("other", "new binding");
    engine
        .eval_compiled(&compiled, std::iter::once(RuntimeValue::None))
        .unwrap();
    let third = compiled.vm_cache().and_then(|cache| cache.get()).unwrap();
    assert!(!Shared::ptr_eq(&second, &third), "new names must recompile bytecode");
}

#[cfg(not(feature = "debugger"))]
#[rstest]
#[case::standard_module(r#"include "json" | s"${__FILE__}:${len(json_parse("[1]"))}""#, true)]
// A module can't read globals, so its lets never depend on them.
#[case::inline_module(r#"module m: let n = 1 end | s"${__FILE__}:${m::n}""#, true)]
fn cached_program_with_modules_reuses_bytecode_unless_modules_read_globals(#[case] query: &str, #[case] reused: bool) {
    let mut engine = crate::DefaultEngine::default();
    engine.load_builtin_module();
    let compiled = engine.compile(query).unwrap();
    let mut run = |file: &str| {
        engine.define_string_value("__FILE__", file);
        let values = engine
            .eval_compiled(&compiled, std::iter::once(RuntimeValue::None))
            .unwrap();
        assert_eq!(
            values.values(),
            &[RuntimeValue::String(Shared::new(format!("{file}:1")))]
        );
        compiled.vm_cache().and_then(|cache| cache.get()).unwrap()
    };

    let first = run("first.md");
    let second = run("second.md");
    assert_eq!(Shared::ptr_eq(&first, &second), reused);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn generated_numeric_local_constant_operations_preserve_semantics(
        left in -1_000i16..1_000,
        right in -1_000i16..1_000,
        nonzero_right in prop_oneof![-1_000i16..0, 1i16..1_000],
    ) {
        let left = f64::from(left);
        let right = f64::from(right);
        let nonzero_right = f64::from(nonzero_right);

        for (operator, expected) in [
            ("+=", left + right),
            ("-=", left - right),
            ("*=", left * right),
            ("/=", left / nonzero_right),
            ("%=", left % nonzero_right),
        ] {
            let operand = if matches!(operator, "/=" | "%=") {
                nonzero_right
            } else {
                right
            };
            let code = format!("var value = {left} | value {operator} {operand} | value");
            prop_assert_eq!(run(&code), RuntimeValue::Number(expected.into()), "{:?}", code);
        }
    }

    #[test]
    fn generated_programs_preserve_arithmetic_closure_and_foreach_semantics(
        left in -100i16..100,
        right in -100i16..100,
        scale in -10i16..10,
        values in proptest::collection::vec(-50i16..50, 0..12),
    ) {
        let arithmetic = format!("({left} + {right}) * {scale}");
        let arithmetic_expected = (i32::from(left) + i32::from(right)) * i32::from(scale);
        prop_assert_eq!(run(&arithmetic), RuntimeValue::Number(f64::from(arithmetic_expected).into()));

        let local_expression = format!("let value = {left} | let result = value + {right} | result");
        prop_assert_eq!(
            run(&local_expression),
            RuntimeValue::Number((f64::from(left) + f64::from(right)).into())
        );

        let closure = format!("let base = {left} | let add_base = fn(value): base + value; | add_base({right})");
        let closure_expected = i32::from(left) + i32::from(right);
        prop_assert_eq!(run(&closure), RuntimeValue::Number(f64::from(closure_expected).into()));

        let local_constant_return = format!("let add_scale = fn(value): value + {scale}; | add_scale({left})");
        prop_assert_eq!(
            run(&local_constant_return),
            RuntimeValue::Number((f64::from(left) + f64::from(scale)).into())
        );

        let elements = values.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
        let foreach = format!("var total = 0 | foreach(value, [{elements}]): total += value; | total");
        let foreach_expected: i32 = values.iter().map(|value| i32::from(*value)).sum();
        prop_assert_eq!(run(&foreach), RuntimeValue::Number(f64::from(foreach_expected).into()));

        let mapped = format!("foreach(value, [{elements}]): value + {scale};");
        let mapped_expected = RuntimeValue::Array(Shared::new(
            values
                .iter()
                .map(|value| RuntimeValue::Number((f64::from(*value) + f64::from(scale)).into()))
                .collect(),
        ));
        prop_assert_eq!(run(&mapped), mapped_expected);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn generated_compiled_programs_execute(
        initial in -100i16..100,
        scale in -10i16..10,
        offset in -100i16..100,
        input in -100i16..100,
        values in proptest::collection::vec(-50i16..50, 0..12),
    ) {
        let elements = values.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
        let code = format!(
            "var total = {initial} | foreach(value, [{elements}]): total += value * {scale}; | let finish = fn(extra): total + extra + {offset}; | finish({input})"
        );
        assert_vm_executes(&code, vec![RuntimeValue::Number(f64::from(input).into())]);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn generated_nested_closures_execute(
        x in -50i16..50,
        y in -50i16..50,
        z in -50i16..50,
        w in -50i16..50,
    ) {
        let code = format!(
            "let x = {x} | let make = fn(y): fn(z): x + y + z + {w};; | let step = make({y}) | step({z})"
        );
        assert_vm_executes(&code, vec![RuntimeValue::None]);
    }

    #[test]
    fn generated_foreach_closures_execute(
        values in proptest::collection::vec(-30i16..30, 1..8),
    ) {
        let elements = values.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
        let code =
            format!("let fns = foreach(i, [{elements}]): fn(): i * 2;; | fns | map(fn(f): f();)");
        assert_vm_executes(&code, vec![RuntimeValue::None]);
    }
}

#[test]
fn break_crossing_a_try_boundary_exits_the_enclosing_loop() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("while(true): try: break catch: 1;;", Shared::clone(&token_arena)).unwrap();
    assert_eq!(compile_and_run(&program, token_arena).unwrap(), RuntimeValue::None);
}

#[rstest]
#[case::while_loop("var x = 0 | while(x < 4) do x += 1 | try: continue catch: 0 end | x", 4.0)]
#[case::foreach_loop(
    "var total = 0 | foreach(x, [1, 2, 3, 4]) do try: continue catch: 0 end | total",
    0.0
)]
fn continue_crossing_try_boundary_reaches_the_enclosing_loop(#[case] code: &str, #[case] expected: f64) {
    assert_eq!(run(code), RuntimeValue::Number(expected.into()));
}

#[test]
fn let_destructuring_mismatch_errors() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("let [a, b] = [1] | a + b", Shared::clone(&token_arena)).unwrap();
    let err = compile_and_run(&program, token_arena).unwrap_err();
    assert!(
        matches!(err, Error::Vm(interpreter::VmError::Located(inner, _)) if matches!(*inner, interpreter::VmError::DestructuringFailed))
    );
}

#[test]
fn assigning_to_a_let_bound_name_is_a_compile_error() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("let x = 1 | x = 2", Shared::clone(&token_arena)).unwrap();
    let err = compile_and_run(&program, token_arena).unwrap_err();
    assert!(matches!(
        err,
        Error::Compile(compiler::CompileError::AssignToImmutable(..))
    ));
}

#[test]
fn assigning_to_an_immutable_captured_binding_is_a_compile_error() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        "let x = 1 | let change = fn(): x = 2; | change()",
        Shared::clone(&token_arena),
    )
    .unwrap();
    let err = compile_and_run(&program, token_arena).unwrap_err();
    assert!(matches!(
        err,
        Error::Compile(compiler::CompileError::AssignToImmutable(..))
    ));
}

#[test]
fn assigning_to_an_as_binding_is_a_compile_error() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("1 as x | x = 2", Shared::clone(&token_arena)).unwrap();
    let err = compile_and_run(&program, token_arena).unwrap_err();
    assert!(matches!(
        err,
        Error::Compile(compiler::CompileError::AssignToImmutable(..))
    ));
}

#[test]
fn assigning_to_a_var_bound_name_still_works() {
    assert_eq!(run("var x = 1 | x = 2 | x"), RuntimeValue::Number(2.0.into()));
}

#[test]
fn module_hoisting_resolves_regardless_of_source_order() {
    assert_eq!(
        run("def call_math(): math::mysum(10, 5); | call_math() | module math: def mysum(a, b): a + b; end"),
        RuntimeValue::Number(15.0.into())
    );
}

#[test]
fn top_level_let_is_visible_to_a_def_body_compiled_before_it_runs() {
    assert_eq!(run("def f(): x; | let x = 42 | f()"), RuntimeValue::Number(42.0.into()));
}

#[test]
fn include_flattens_a_standard_module_into_the_current_scope() {
    assert_eq!(
        run_with_prelude(r#"include "csv" | csv_needs_quote("trailing space ", ",")"#),
        RuntimeValue::Boolean(true)
    );
    assert_eq!(
        run_with_prelude(r#"include "csv" | csv_needs_quote("plain", ",")"#),
        RuntimeValue::Boolean(false)
    );
}

#[test]
fn include_hoisting_resolves_regardless_of_source_order() {
    assert_eq!(
        run_with_prelude(r#"def f(): csv_needs_quote("a,b", ","); | f() | include "csv""#),
        RuntimeValue::Boolean(true)
    );
}

#[test]
fn import_exposes_functions_only_via_qualified_access() {
    assert_eq!(
        run_with_prelude(r#"import "csv" as csv | csv::csv_needs_quote("a,b", ",")"#),
        RuntimeValue::Boolean(true)
    );
}

#[test]
fn import_default_alias_is_the_module_name() {
    assert_eq!(
        run_with_prelude(r#"import "csv" | csv::csv_needs_quote("a,b", ",")"#),
        RuntimeValue::Boolean(true)
    );
}

#[test]
fn import_hoisting_resolves_regardless_of_source_order() {
    assert_eq!(
        run_with_prelude(r#"def f(): csv::csv_needs_quote("a,b", ","); | f() | import "csv" as csv"#),
        RuntimeValue::Boolean(true)
    );
}

#[test]
fn calling_a_bare_native_function_reference_dispatches_to_the_builtin() {
    assert_eq!(
        run_with_prelude(r#"import "csv" as csv | csv::csv_to_markdown_table([["a", "b"], [1, 2]])"#),
        RuntimeValue::String(Shared::new("| a | b |\n| --- | --- |\n| 1 | 2 |".to_string()))
    );
}

#[test]
fn imported_function_name_is_not_reachable_unqualified() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        r#"import "csv" as csv | csv_needs_quote("a,b", ",")"#,
        Shared::clone(&token_arena),
    )
    .unwrap();
    let err = compile_and_run(&program, token_arena).unwrap_err();
    assert!(matches!(err, Error::Vm(_)));
}

/// Real `.mq` file with a top-level `let`, since no bundled stdlib module has one.
#[rstest::fixture]
fn module_with_vars() -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("mod1.mq"), "def helper(x): x + 1; let base = 10").unwrap();
    dir
}

/// External modules can contain inline modules, which remain qualified beneath the import alias.
#[rstest::fixture]
fn module_with_nested_inline_module() -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("parent.mq"),
        "module child: let answer = 40 | def add_two(): answer + 2; end",
    )
    .unwrap();
    dir
}

fn run_with_local_module(dir: &tempfile::TempDir, code: &str) -> RuntimeValue {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let resolver =
        crate::module::resolver::local_fs_resolver::LocalFsModuleResolver::new(Some(vec![dir.path().to_path_buf()]));
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(resolver)).unwrap();
    interpreter::run_with_globals(
        &compiled,
        RuntimeValue::None,
        &HostFunctions::default(),
        None,
        Options::default().max_call_stack_depth,
        &[],
    )
    .unwrap()
}

/// `include` binds vars unqualified; `import` (top-level or nested) qualifies them too.
#[rstest]
#[case::top_level_include(r#"include "mod1" | helper(base)"#)]
#[case::top_level_import(r#"import "mod1" as m | m::helper(m::base)"#)]
#[case::top_level_import_default_alias(r#"import "mod1" | mod1::helper(mod1::base)"#)]
#[case::import_nested_in_inline_module(r#"module outer: import "mod1" as m end | m::helper(m::base)"#)]
fn module_vars_binding_is_correct(module_with_vars: tempfile::TempDir, #[case] code: &str) {
    assert_eq!(
        run_with_local_module(&module_with_vars, code),
        RuntimeValue::Number(11.into())
    );
}

#[rstest]
fn import_alias_prefixes_nested_inline_module_access(module_with_nested_inline_module: tempfile::TempDir) {
    assert_eq!(
        run_with_local_module(
            &module_with_nested_inline_module,
            r#"import "parent" as parent | parent::child::answer + parent::child::add_two()"#,
        ),
        RuntimeValue::Number(82.into())
    );
}

/// `import`'s vars must not leak unqualified into the importing scope.
#[rstest]
#[case::top_level_import(r#"import "mod1" as m | base"#)]
#[case::import_nested_in_inline_module(r#"module outer: import "mod1" as m end | base"#)]
fn import_does_not_leak_the_bare_var_name(module_with_vars: tempfile::TempDir, #[case] code: &str) {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let resolver = crate::module::resolver::local_fs_resolver::LocalFsModuleResolver::new(Some(vec![
        module_with_vars.path().to_path_buf(),
    ]));
    let err = compiler::compile_program(&program, token_arena, ModuleLoader::new(resolver)).unwrap_err();
    assert!(matches!(err, compiler::CompileError::UndefinedIdent(..)));
}

/// Match arms and loop bodies are their own lexical block: a name bound inside one must
/// not resolve in a later arm, after the match, or after the loop ends.
#[rstest]
#[case::match_arm_binding_does_not_leak_to_a_later_arm("match(1) do | 1: let y = 10 | 2: y end")]
#[case::match_arm_binding_does_not_leak_after_the_match("match(1) do | 1: let y = 10 end | y")]
#[case::foreach_loop_var_does_not_leak_after_the_loop("foreach(x, [1, 2, 3]): x; | x")]
#[case::foreach_body_binding_does_not_leak_after_the_loop("foreach(x, [1, 2, 3]): let z = x * 2; | z")]
#[case::while_body_binding_does_not_leak_after_the_loop("var i = 0 | while (i < 3): let z = i * 2 | i += 1; | z")]
#[case::until_body_binding_does_not_leak_after_the_loop("var i = 0 | until (i >= 3): let z = i * 2 | i += 1; | z")]
#[case::loop_body_binding_does_not_leak_after_the_loop("loop: let z = 42 | break: z; | z")]
#[case::nested_match_arm_binding_does_not_leak_to_an_outer_arm(
    "match(1) do | 1: match(2) do | 2: let n = 99 | 3: n end | 2: n end"
)]
#[case::array_rest_binding_does_not_leak_after_the_match("match([1, 2, 3]) do | [first, ..rest]: rest end | rest")]
#[case::dict_pattern_binding_does_not_leak_after_the_match(r#"match({"x": 1}) do | {x: v}: v end | v"#)]
fn block_scoped_bindings_do_not_leak(#[case] code: &str) {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let err = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap_err();
    assert!(
        matches!(err, compiler::CompileError::UndefinedIdent(..)),
        "{code:?}: {err:?}"
    );
}

/// A module's vars never change `self`, whichever path binds them.
#[rstest]
#[case::top_level_include(r#"77 | include "mod1""#)]
#[case::top_level_import(r#"77 | import "mod1" as m"#)]
#[case::import_nested_in_inline_module(r#"77 | module outer: import "mod1" as m end"#)]
fn module_vars_binding_preserves_self(module_with_vars: tempfile::TempDir, #[case] code: &str) {
    assert_eq!(
        run_with_local_module(&module_with_vars, code),
        RuntimeValue::Number(77.into())
    );
}

/// Non-tail module-var binding must not push and then discard `self`.
#[rstest]
#[case::top_level_include_non_tail(r#"include "mod1" | helper(base)"#)]
#[case::top_level_import_non_tail(r#"import "mod1" as m | m::helper(m::base)"#)]
#[case::import_nested_in_inline_module(r#"module outer: import "mod1" as m end | m::helper(m::base)"#)]
#[cfg(not(feature = "debugger"))]
fn module_vars_binding_does_not_push_and_discard_self(module_with_vars: tempfile::TempDir, #[case] code: &str) {
    use super::bytecode::OpCode;

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let resolver = crate::module::resolver::local_fs_resolver::LocalFsModuleResolver::new(Some(vec![
        module_with_vars.path().to_path_buf(),
    ]));
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(resolver)).unwrap();

    let has_wasted_self_push = compiled.chunks.iter().any(|chunk| {
        chunk.code.windows(2).any(|pair| match pair {
            [OpCode::GetLocal(a), OpCode::Pop] => *a == Slot::SELF,
            [OpCode::GetLocal(a), OpCode::SetLocal(b)] => *a == Slot::SELF && *b == Slot::SELF,
            _ => false,
        })
    });
    assert!(
        !has_wasted_self_push,
        "{code:?} should not push self just to discard it"
    );
}

/// A local module containing a remote `include`/`import` must still hit the top-level-only
/// HTTP boundary when compiled through Tarn.
#[rstest]
#[case::nested_include(
    "nested_remote_include.mq",
    r#"include "https://example.invalid/remote.mq""#,
    r#"include "nested_remote_include""#
)]
#[case::nested_import(
    "nested_remote_import.mq",
    r#"import "https://example.invalid/remote.mq""#,
    r#"import "nested_remote_import" as m"#
)]
#[cfg(feature = "http-import")]
fn nested_remote_module_directive_is_blocked_under_tarn(
    #[case] local_file: &str,
    #[case] local_source: &str,
    #[case] code: &str,
) {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join(local_file), local_source).unwrap();

    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let resolver =
        crate::module::resolver::local_fs_resolver::LocalFsModuleResolver::new(Some(vec![dir.path().to_path_buf()]));
    let err = compiler::compile_program(&program, token_arena, ModuleLoader::new(resolver)).unwrap_err();

    assert!(
        matches!(
            err,
            compiler::CompileError::Module(crate::ModuleError::HttpImportNotAllowed(_))
        ),
        "{code:?}: {err:?}"
    );
}

// Bytecode-level generator/coroutine tests. Source-level coverage follows below; these tests
// hand-build `Chunk`s to exercise suspension and resumption states that are awkward to construct
// from a single surface program.

fn generator_program(chunks: Vec<bytecode::Chunk>) -> compiler::CompiledProgram {
    compiler::CompiledProgram {
        chunks: Shared::new(chunks),
        token_arena: Shared::new(SharedCell::new(Arena::new(1))),
        #[cfg(feature = "debugger")]
        debug_sources: Vec::new(),
    }
}

fn run_generator_program(program: &compiler::CompiledProgram) -> Result<RuntimeValue, interpreter::VmError> {
    interpreter::run_with_globals(
        program,
        RuntimeValue::None,
        &HostFunctions::default(),
        None,
        Options::default().max_call_stack_depth,
        &[],
    )
}

fn dict_field(value: &RuntimeValue, key: &str) -> RuntimeValue {
    let RuntimeValue::Dict(map) = value else {
        panic!("expected a dict, got {value:?}");
    };
    map.get(&crate::Ident::new(key)).cloned().unwrap_or(RuntimeValue::None)
}

// `Chunk`'s private `captured_local_slots` field rules out `..Default::default()` from outside
// `bytecode`, so tests build via `Chunk::default()` plus field assignment instead.
#[allow(clippy::field_reassign_with_default)]
fn chunk(code: Vec<bytecode::OpCode>, constants: Vec<RuntimeValue>, local_count: u16) -> bytecode::Chunk {
    let mut c = bytecode::Chunk::default();
    c.code = code;
    c.constants = constants;
    c.local_count = local_count;
    c
}

/// Chunk 1 in every test below: yields `1`, then `2`, then completes with `3`.
fn yield_1_2_return_3() -> bytecode::Chunk {
    use bytecode::OpCode;
    let mut c = chunk(
        vec![
            OpCode::Const(ConstIdx::new(0)),
            OpCode::Yield,
            OpCode::Const(ConstIdx::new(1)),
            OpCode::Yield,
            OpCode::Const(ConstIdx::new(2)),
            OpCode::Return,
        ],
        vec![
            RuntimeValue::Number(1.into()),
            RuntimeValue::Number(2.into()),
            RuntimeValue::Number(3.into()),
        ],
        1,
    );
    c.is_generator = true;
    c
}

/// Chunk 0: calls the generator at chunk 1, then `next()`s it `n` times, returning the last
/// `{ value, done }` result.
fn drive_n_times(n: u32) -> bytecode::Chunk {
    use bytecode::OpCode;
    let mut code = vec![
        OpCode::CallStatic(ChunkIdx::new(1), ArgCount::new(0)),
        OpCode::SetLocal(Slot::new(1)),
    ];
    for i in 0..n {
        code.push(OpCode::GetLocal(Slot::new(1)));
        code.push(OpCode::Resume(1));
        if i + 1 < n {
            code.push(OpCode::Pop);
        }
    }
    code.push(OpCode::Return);
    chunk(code, Vec::new(), 2)
}

#[rstest]
#[case::in_the_entry_chunk(vec![chunk(
    vec![bytecode::OpCode::PushNone, bytecode::OpCode::Yield, bytecode::OpCode::Return],
    Vec::new(),
    1,
)])]
#[case::in_a_called_chunk(vec![
    chunk(
        vec![bytecode::OpCode::CallStatic(ChunkIdx::new(1), ArgCount::new(0)), bytecode::OpCode::Return],
        Vec::new(),
        1,
    ),
    chunk(
        vec![bytecode::OpCode::PushNone, bytecode::OpCode::Yield, bytecode::OpCode::Return],
        Vec::new(),
        1,
    ),
])]
fn yield_outside_a_generator_is_a_corrupt_bytecode_error(#[case] chunks: Vec<bytecode::Chunk>) {
    let error = run_generator_program(&generator_program(chunks)).unwrap_err();
    assert!(
        matches!(error, interpreter::VmError::Corrupt(_)),
        "expected Corrupt, got {error}"
    );
}

#[test]
fn next_before_first_resume_runs_to_the_first_yield() {
    let result = run_generator_program(&generator_program(vec![drive_n_times(1), yield_1_2_return_3()])).unwrap();
    assert_eq!(dict_field(&result, "value"), RuntimeValue::Number(1.into()));
    assert_eq!(dict_field(&result, "done"), RuntimeValue::Boolean(false));
}

#[test]
fn repeated_next_resumes_after_the_previous_yield() {
    let result = run_generator_program(&generator_program(vec![drive_n_times(2), yield_1_2_return_3()])).unwrap();
    assert_eq!(dict_field(&result, "value"), RuntimeValue::Number(2.into()));
    assert_eq!(dict_field(&result, "done"), RuntimeValue::Boolean(false));
}

#[test]
fn next_past_the_last_yield_completes_the_coroutine() {
    let result = run_generator_program(&generator_program(vec![drive_n_times(3), yield_1_2_return_3()])).unwrap();
    assert_eq!(dict_field(&result, "value"), RuntimeValue::None);
    assert_eq!(dict_field(&result, "done"), RuntimeValue::Boolean(true));
}

#[test]
fn next_after_completion_is_idempotent() {
    let result = run_generator_program(&generator_program(vec![drive_n_times(4), yield_1_2_return_3()])).unwrap();
    assert_eq!(dict_field(&result, "value"), RuntimeValue::None);
    assert_eq!(dict_field(&result, "done"), RuntimeValue::Boolean(true));
}

#[test]
fn next_after_failure_reraises_the_same_error() {
    use bytecode::OpCode;
    let mut failing_generator = chunk(
        vec![
            OpCode::Const(ConstIdx::new(0)),
            OpCode::Yield,
            OpCode::Const(ConstIdx::new(0)),
            OpCode::Const(ConstIdx::new(1)),
            OpCode::Div,
            OpCode::Return,
        ],
        vec![RuntimeValue::Number(1.into()), RuntimeValue::Number(0.into())],
        1,
    );
    failing_generator.is_generator = true;
    let err = run_generator_program(&generator_program(vec![drive_n_times(3), failing_generator])).unwrap_err();
    assert!(err.to_string().to_lowercase().contains("division by zero"));
}

#[test]
fn cloning_a_coroutine_shares_its_progress() {
    use bytecode::OpCode;
    let main = chunk(
        vec![
            OpCode::CallStatic(ChunkIdx::new(1), ArgCount::new(0)),
            OpCode::Dup,
            OpCode::Resume(1),
            OpCode::Pop,
            OpCode::Resume(1),
            OpCode::Return,
        ],
        Vec::new(),
        1,
    );
    let result = run_generator_program(&generator_program(vec![main, yield_1_2_return_3()])).unwrap();
    assert_eq!(dict_field(&result, "value"), RuntimeValue::Number(2.into()));
    assert_eq!(dict_field(&result, "done"), RuntimeValue::Boolean(false));
}

/// A generator that, after its first yield, resumes itself via a captured upvalue holding its
/// own coroutine handle. `next()` on it must observe `Running` and fail.
#[test]
fn reentrant_next_on_a_running_coroutine_errors() {
    use bytecode::{OpCode, UpvalueSource};
    let mut generator = chunk(
        vec![
            OpCode::Const(ConstIdx::new(0)),
            OpCode::Yield,
            OpCode::GetUpvalue(UpvalueIdx::new(0)),
            OpCode::Resume(1),
            OpCode::Return,
        ],
        vec![RuntimeValue::Number(1.into())],
        1,
    );
    generator.is_generator = true;
    generator.upvalue_names = vec![crate::Ident::new("s")];

    let mut main = chunk(
        vec![
            OpCode::PushNone,
            OpCode::SetLocal(Slot::new(1)),
            OpCode::MakeClosure(Box::new((ChunkIdx::new(1), vec![UpvalueSource::Local(Slot::new(1))]))),
            OpCode::CallValue(ArgCount::new(0)),
            OpCode::TeeLocal(Slot::new(1)),
            OpCode::Resume(1),
            OpCode::Pop,
            OpCode::GetLocal(Slot::new(1)),
            OpCode::Resume(1),
            OpCode::Return,
        ],
        Vec::new(),
        2,
    );
    main.refresh_captured_local_slots();

    let err = run_generator_program(&generator_program(vec![main, generator])).unwrap_err();
    assert_eq!(err.to_string(), "coroutine is already running");
}

#[test]
fn dropping_a_self_referencing_suspended_coroutine_releases_its_frames() {
    let value = run("var s = None | let g = fn(): yield: 1 | s; | s = g() | next(s) | s");
    let RuntimeValue::Coroutine(handle) = &value else {
        panic!("expected a coroutine, got {value:?}");
    };
    let weak = Shared::downgrade(handle);

    drop(value);

    assert!(
        weak.upgrade().is_none(),
        "suspended coroutine retained a self-reference cycle"
    );
}

#[rstest]
#[case::reassigned_to_none("s = None", RuntimeValue::None)]
#[case::reassigned_to_a_number("s = 42", RuntimeValue::Number(42.into()))]
#[case::reassigned_to_a_string("s = \"done\"", RuntimeValue::from("done"))]
fn outer_write_to_a_captured_self_reference_is_visible_after_resume(
    #[case] reassign: &str,
    #[case] expected: RuntimeValue,
) {
    let code = format!(
        "var s = None | let g = fn(): yield: 0 | yield: s; | s = g() | next(s) | let saved = s | {reassign} | next(saved)"
    );
    let result = run(&code);
    assert_eq!(
        dict_field(&result, "value"),
        expected,
        "the resumed generator must observe the outer scope's reassignment of its captured `s`"
    );
}

#[test]
fn generator_assignment_to_a_captured_self_reference_survives_the_next_resume() {
    let result = run(
        "var s = None | let g = fn(): s = 42 | yield: 0 | yield: s; | s = g() | let saved = s | next(saved) | next(saved)",
    );
    assert_eq!(dict_field(&result, "value"), RuntimeValue::Number(42.into()));
}

#[rstest]
#[case::array("[s]")]
#[case::dict(r#"{"s": s}"#)]
fn dropping_a_coroutine_nested_in_a_captured_container_releases_its_frames(#[case] container: &str) {
    let code = format!(
        "var s = None | var holder = [] | let g = fn(): yield: 0 | holder; | s = g() | holder = {container} | next(s) | s"
    );
    let value = run(&code);
    let RuntimeValue::Coroutine(handle) = &value else {
        panic!("expected a coroutine, got {value:?}");
    };
    let weak = Shared::downgrade(handle);

    drop(value);

    assert!(
        weak.upgrade().is_none(),
        "suspended coroutine retained a self-reference cycle through a captured container"
    );
}

#[rstest]
#[case::array("[s]", "0")]
#[case::dict(r#"{"s": s}"#, "\"s\"")]
fn suspending_does_not_erase_a_self_reference_from_an_aliased_captured_container(
    #[case] container: &str,
    #[case] key: &str,
) {
    let code = format!(
        "var s = None | var holder = [] | let g = fn(): yield: 0 | holder; | s = g() | holder = {container} | next(s) | get(holder, {key})"
    );
    let value = run(&code);
    assert!(
        matches!(value, RuntimeValue::Coroutine(_)),
        "suspending must not erase the coroutine from the caller's own captured container, got {value:?}"
    );
}

// End-to-end generator tests compiled from real `yield`/`next()` source (Phase 4: lexer, CST,
// AST, HIR-free compiler wiring all land together so every commit stays green).

/// Drives `stream` (bound by `def_and_binding`) with `n` `next()` calls, discarding all but the
/// last, and returns its `{ value, done }` dict.
fn run_yield_source(def_and_binding: &str, n: u32) -> RuntimeValue {
    let mut code = format!("{def_and_binding} | var s = stream");
    for _ in 0..n {
        code.push_str(" | s | next(s)");
    }
    run(&code)
}

#[test]
fn range_example_yields_then_completes() {
    let def = "def range(n): var i = 0 | while (i < n): yield: i | i += 1;; | let stream = range(3)";
    assert_eq!(
        dict_field(&run_yield_source(def, 1), "value"),
        RuntimeValue::Number(0.into())
    );
    assert_eq!(
        dict_field(&run_yield_source(def, 2), "value"),
        RuntimeValue::Number(1.into())
    );
    assert_eq!(
        dict_field(&run_yield_source(def, 3), "value"),
        RuntimeValue::Number(2.into())
    );
    let fourth = run_yield_source(def, 4);
    assert_eq!(dict_field(&fourth, "value"), RuntimeValue::None);
    assert_eq!(dict_field(&fourth, "done"), RuntimeValue::Boolean(true));
}

#[test]
fn generator_completion_discards_the_function_return_value() {
    let def = "def g(): yield: 1 | 42; | let stream = g()";
    let result = run_yield_source(def, 2);
    assert_eq!(dict_field(&result, "value"), RuntimeValue::None);
    assert_eq!(dict_field(&result, "done"), RuntimeValue::Boolean(true));
}

#[test]
fn bare_yield_produces_none_value() {
    let result = run("def g(): yield; | let s = g() | next(s)");
    assert_eq!(dict_field(&result, "value"), RuntimeValue::None);
    assert_eq!(dict_field(&result, "done"), RuntimeValue::Boolean(false));
}

#[test]
fn next_without_an_argument_resumes_the_pipeline_coroutine() {
    let result = run("def g(): yield: 1; | let stream = g() | stream | next()");
    assert_eq!(dict_field(&result, "value"), RuntimeValue::Number(1.into()));
    assert_eq!(dict_field(&result, "done"), RuntimeValue::Boolean(false));
}

#[rstest]
#[case::stored("def g(): yield: 1; | let advance = next | let s = g() | advance(s)", 1)]
#[case::passed(
    "def apply(f, value): f(value); | def g(): yield: 2; | let s = g() | apply(next, s)",
    2
)]
#[case::piped("def g(): yield: 3; | let advance = next | let s = g() | s | advance()", 3)]
#[case::captured(
    "def g(): yield: 4; | let advance = next | let apply = fn(stream): advance(stream); | let s = g() | apply(s)",
    4
)]
#[case::contained(
    "def g(): yield: 5; | let advances = [next] | let advance = advances[0] | let s = g() | advance(s)",
    5
)]
fn next_is_first_class_across_call_paths(#[case] code: &str, #[case] expected: i64) {
    let result = run(code);
    assert_eq!(dict_field(&result, "value"), RuntimeValue::Number(expected.into()));
}

#[rstest]
#[case::stored_and_piped(
    "def g(): let value = yield: 1 | yield: value; | let resume = send | let s = g() | next(s) | s | resume(42)",
    42
)]
#[case::passed(
    "def apply(f, stream, value): f(stream, value); | def g(): let value = yield: 1 | yield: value; | let s = g() | next(s) | apply(send, s, 99)",
    99
)]
#[case::captured(
    "def g(): let value = yield: 1 | yield: value; | let resume = send | let apply = fn(stream, value): resume(stream, value); | let s = g() | next(s) | apply(s, 100)",
    100
)]
#[case::contained(
    "def g(): let value = yield: 1 | yield: value; | let resumes = [send] | let resume = resumes[0] | let s = g() | next(s) | resume(s, 101)",
    101
)]
fn send_is_first_class_across_call_paths(#[case] code: &str, #[case] expected: i64) {
    let result = run(code);
    assert_eq!(dict_field(&result, "value"), RuntimeValue::Number(expected.into()));
}

#[rstest]
#[case::next("def next(stream): stream + 1; | let advance = next | advance(41)", 42)]
#[case::send("def send(stream, value): stream + value; | let resume = send | resume(40, 2)", 42)]
fn local_resume_names_shadow_first_class_builtins(#[case] code: &str, #[case] expected: i64) {
    assert_eq!(run(code), RuntimeValue::Number(expected.into()));
}

#[test]
fn local_next_definition_still_shadows_pipeline_resume() {
    assert_eq!(
        run("def next(stream): stream + 1; | 41 | next()"),
        RuntimeValue::Number(42.into())
    );
}

#[test]
fn yield_after_a_nested_call_returns_still_suspends_correctly() {
    let code = "def helper(x): x * 2; | def g(): var a = helper(3) | yield: a; | let s = g() | next(s)";
    let result = run(code);
    assert_eq!(dict_field(&result, "value"), RuntimeValue::Number(6.into()));
    assert_eq!(dict_field(&result, "done"), RuntimeValue::Boolean(false));
}

#[test]
fn yield_inside_try_catch_suspends_and_resumes_through_the_try_frame() {
    let def = "def g(): try: yield: 1 catch: yield: -1 | yield: 2; | let stream = g()";
    assert_eq!(
        dict_field(&run_yield_source(def, 1), "value"),
        RuntimeValue::Number(1.into())
    );
    // Confirm the *second* next() correctly resumes past the try body, not just the first.
    assert_eq!(
        dict_field(&run_yield_source(def, 2), "value"),
        RuntimeValue::Number(2.into())
    );
}

#[test]
fn suspended_generator_frames_do_not_consume_an_unrelated_call_depth() {
    // Entering `try` pushes a synthetic VM frame. After its `yield`, that frame belongs to the
    // coroutine rather than the caller that invoked `next()`: a separate one-frame call must
    // still fit under this limit.
    let code = "def g(): try: yield: 1 catch: 0; | let s = g() | next(s) | def f(): 42; | f()";
    assert_eq!(run_with_max_depth(code, 2).unwrap(), RuntimeValue::Number(42.into()));
}

fn contains_recursion_error(error: &interpreter::VmError, max_depth: u32) -> bool {
    match error {
        interpreter::VmError::RecursionError(actual) => *actual == max_depth,
        interpreter::VmError::Located(inner, _) => contains_recursion_error(inner, max_depth),
        interpreter::VmError::CoroutineFailed(inner, _) => contains_recursion_error(inner, max_depth),
        _ => false,
    }
}

#[rstest]
#[case::one(1)]
#[case::four(4)]
#[case::eight(8)]
fn recursively_resumed_generators_respect_call_stack_depth(#[case] max_depth: u32) {
    // Every invocation creates and resumes a child before yielding. This recursively enters
    // `coroutine::resume` on the Rust stack, so each created generator frame must count toward
    // the VM recursion limit before it reaches its first yield.
    let code = "def g(n): if (n <= 0): yield: 0 else: let child = g(n - 1) | next(child) | yield: n; \
                | let stream = g(20) \
                | next(stream)";
    let error = run_with_max_depth(code, max_depth).unwrap_err();
    assert!(
        contains_recursion_error(&error, max_depth),
        "expected RecursionError, got {error}"
    );
}

#[test]
fn yield_inside_foreach_suspends_once_per_element() {
    let def = "def g(): foreach (x, [10, 20, 30]): yield: x;; | let stream = g()";
    assert_eq!(
        dict_field(&run_yield_source(def, 2), "value"),
        RuntimeValue::Number(20.into())
    );
}

#[test]
fn generator_closure_mutates_captured_state_across_suspensions() {
    // `fn` (not `def`) capturing an outer `var`, mutated between yields. Closures/upvalues
    // must survive suspend/resume, and the mutation must be visible to the caller afterward.
    let code = "var total = 0 \
                | let g = fn(): total += 1 | yield: total | total += 1 | yield: total; \
                | let s = g() \
                | next(s) \
                | s | next(s) \
                | total";
    assert_eq!(run(code), RuntimeValue::Number(2.into()));
}

#[test]
fn suspended_generator_with_a_captured_self_reference_is_released() {
    // Suspending `g` captures `s`, whose value is the coroutine itself. The suspension path
    // must downgrade that back-edge; otherwise the coroutine state, frame, and captured cell
    // keep one another alive after the program drops its last external reference.
    let stream = run("var s = None | let g = fn(): yield: s; | s = g() | next(s) | s");
    let RuntimeValue::Coroutine(handle) = &stream else {
        panic!("expected the program to return its coroutine");
    };
    let weak = Shared::downgrade(handle);

    drop(stream);

    assert!(
        weak.upgrade().is_none(),
        "the suspended coroutine must not retain itself"
    );
}

#[test]
fn unstarted_generator_with_a_captured_self_reference_is_released() {
    // Same self-reference as above, but `s` is never `next()`-ed: `g`'s frame captures `s`'s
    // cell, and `s = g()` writes the coroutine into that very cell before it ever suspends.
    // `downgrade_self_references` (suspend-time only) can't reach this; the write itself must
    // break the cycle.
    let stream = run("var s = None | let g = fn(): yield: s; | s = g() | s");
    let RuntimeValue::Coroutine(handle) = &stream else {
        panic!("expected the program to return its coroutine");
    };
    let weak = Shared::downgrade(handle);

    drop(stream);

    assert!(
        weak.upgrade().is_none(),
        "the unstarted coroutine must not retain itself"
    );
}

#[rstest]
#[case::array("[s]")]
#[case::dict(r#"{"stream": s}"#)]
fn unstarted_generator_nested_in_a_captured_container_is_released(#[case] container: &str) {
    let code = format!("var holder = [] | let g = fn(): yield: holder; | let s = g() | holder = {container} | s");
    let stream = run(&code);
    let RuntimeValue::Coroutine(handle) = &stream else {
        panic!("expected the program to return its coroutine");
    };
    let weak = Shared::downgrade(handle);

    drop(stream);

    assert!(
        weak.upgrade().is_none(),
        "the unstarted coroutine must not retain itself through a captured container"
    );
}

#[rstest]
#[case::iterable(
    "var s = None | def g(): foreach (x, [s, 2]): yield: x;; | s = g() | next(s) | next(s)[\"value\"]",
    2
)]
#[case::accumulator(
    "var s = None | def g(): foreach (x, [1, 2, 3]): yield: x | s;; | s = g() | next(s) | next(s) | next(s)[\"value\"]",
    3
)]
fn generator_resumes_a_foreach_holding_itself(#[case] code: &str, #[case] expected: i64) {
    assert_eq!(run(code), RuntimeValue::Number(expected.into()));
}

#[rstest]
#[case::upvalue("var a = [] | def g(): yield: a; | let s = g() | def f(): a += [s]; | f() | s")]
#[case::captured_local("var a = [] | def g(): yield: a; | let s = g() | a += [s] | s")]
fn unstarted_generator_appended_to_a_captured_array_is_released(#[case] code: &str) {
    let stream = run(code);
    let RuntimeValue::Coroutine(handle) = &stream else {
        panic!("expected the program to return its coroutine");
    };
    let weak = Shared::downgrade(handle);

    drop(stream);

    assert!(
        weak.upgrade().is_none(),
        "the unstarted coroutine must not retain itself through an in-place append"
    );
}

#[rstest]
#[case::array("[s]", "holder[0]")]
#[case::dict(r#"{"stream": s}"#, r#"holder["stream"]"#)]
fn generator_reads_its_own_coroutine_back_through_a_captured_container(
    #[case] container: &str,
    #[case] read_expr: &str,
) {
    let code = format!(
        "var holder = [] | let g = fn(): yield: 0 | yield: {read_expr}; | let s = g() | holder = {container} | next(s) | next(s)"
    );
    let result = run(&code);
    assert!(
        matches!(dict_field(&result, "value"), RuntimeValue::Coroutine(_)),
        "the generator must read back its own coroutine through the captured container, got {:?}",
        dict_field(&result, "value")
    );
}

#[test]
fn child_coroutine_created_during_cross_evaluation_resume_keeps_its_own_arena() {
    let a_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let a_program = crate::parse(
        "def child(): yield: 9 | 1 / 0; | def parent(): yield: 1 | let c = child() | next(c) | next(c); | parent()",
        Shared::clone(&a_arena),
    )
    .unwrap();
    let parent_coroutine = compile_and_run(&a_program, Shared::clone(&a_arena)).unwrap();
    assert!(matches!(parent_coroutine, RuntimeValue::Coroutine(_)));

    let b_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let b_program = crate::parse("let c = self | next(c) | next(c)", Shared::clone(&b_arena)).unwrap();
    let err = compile_and_run_with_input(&b_program, parent_coroutine, Shared::clone(&b_arena)).unwrap_err();

    fn deepest_coroutine_arena(err: &interpreter::VmError) -> Option<TokenArena> {
        match err {
            interpreter::VmError::Located(inner, _) => deepest_coroutine_arena(inner),
            interpreter::VmError::CoroutineFailed(inner, arena) => {
                deepest_coroutine_arena(inner).or_else(|| Some(Shared::clone(arena)))
            }
            _ => None,
        }
    }
    let Error::Vm(vm_err) = err else {
        panic!("expected a VM error, got {err:?}");
    };
    let child_arena = deepest_coroutine_arena(&vm_err).expect("expected a nested CoroutineFailed");
    assert!(
        Shared::ptr_eq(&child_arena, &a_arena),
        "the failing child generator's arena must be evaluation A's, not evaluation B's"
    );
}

#[rstest]
#[case::unstarted(
    "var a = None | var b = None \
     | let ga = fn(): yield: b; \
     | let gb = fn(): yield: a; \
     | a = ga() | b = gb() | [a, b]"
)]
#[case::suspended(
    "var a = None | var b = None \
     | let ga = fn(): yield: 0 | yield: b; \
     | let gb = fn(): yield: 0 | yield: a; \
     | a = ga() | b = gb() | next(a) | next(b) | [a, b]"
)]
fn dropping_two_mutually_capturing_coroutines_releases_both(#[case] code: &str) {
    let value = run(code);
    let RuntimeValue::Array(pair) = &value else {
        panic!("expected an array, got {value:?}");
    };
    let RuntimeValue::Coroutine(ga) = &pair[0] else {
        panic!("expected a coroutine, got {:?}", pair[0]);
    };
    let RuntimeValue::Coroutine(gb) = &pair[1] else {
        panic!("expected a coroutine, got {:?}", pair[1]);
    };
    let (weak_ga, weak_gb) = (Shared::downgrade(ga), Shared::downgrade(gb));

    drop(value);

    assert!(weak_ga.upgrade().is_none(), "ga must not retain gb -> ga -> gb");
    assert!(weak_gb.upgrade().is_none(), "gb must not retain ga -> gb -> ga");
}

#[rstest]
#[case::a_reads_b("next(a)")]
#[case::b_reads_a("next(b)")]
fn mutually_capturing_coroutines_still_read_each_other_after_the_cycle_is_broken(#[case] read_expr: &str) {
    let code = format!(
        "var a = None | var b = None \
         | let ga = fn(): yield: b; \
         | let gb = fn(): yield: a; \
         | a = ga() | b = gb() | {read_expr}"
    );
    let result = run(&code);
    assert!(
        matches!(dict_field(&result, "value"), RuntimeValue::Coroutine(_)),
        "must still read back the peer through the broken cycle, got {:?}",
        dict_field(&result, "value")
    );
}

#[rstest]
#[case::unstarted(
    "var a = None | var b = None | var c = None \
     | let ga = fn(): yield: b; \
     | let gb = fn(): yield: c; \
     | let gc = fn(): yield: a; \
     | a = ga() | b = gb() | c = gc() | [a, b, c]"
)]
#[case::suspended(
    "var a = None | var b = None | var c = None \
     | let ga = fn(): yield: 0 | yield: b; \
     | let gb = fn(): yield: 0 | yield: c; \
     | let gc = fn(): yield: 0 | yield: a; \
     | a = ga() | b = gb() | c = gc() | next(a) | next(b) | next(c) | [a, b, c]"
)]
fn dropping_three_mutually_capturing_coroutines_releases_all(#[case] code: &str) {
    // A -> B -> C -> A: longer than the direct pairwise case.
    let value = run(code);
    let RuntimeValue::Array(trio) = &value else {
        panic!("expected an array, got {value:?}");
    };
    let RuntimeValue::Coroutine(ga) = &trio[0] else {
        panic!("expected a coroutine, got {:?}", trio[0]);
    };
    let RuntimeValue::Coroutine(gb) = &trio[1] else {
        panic!("expected a coroutine, got {:?}", trio[1]);
    };
    let RuntimeValue::Coroutine(gc) = &trio[2] else {
        panic!("expected a coroutine, got {:?}", trio[2]);
    };
    let (weak_ga, weak_gb, weak_gc) = (Shared::downgrade(ga), Shared::downgrade(gb), Shared::downgrade(gc));

    drop(value);

    assert!(weak_ga.upgrade().is_none(), "ga must not retain gb -> gc -> ga");
    assert!(weak_gb.upgrade().is_none(), "gb must not retain gc -> ga -> gb");
    assert!(weak_gc.upgrade().is_none(), "gc must not retain ga -> gb -> gc");
}

#[test]
fn a_coroutine_capturing_another_non_cyclically_is_unaffected() {
    // `ga` captures the coroutine `gb`, but `gb` doesn't capture `ga` back: not a cycle, so the
    // mutual-capture check must not touch it.
    let code = "let g = fn(): yield: 1; | let gb = g() | let ga = fn(): yield: gb; | next(ga())";
    let result = run(code);
    assert!(
        matches!(dict_field(&result, "value"), RuntimeValue::Coroutine(_)),
        "a non-cyclic capture must be unaffected by mutual-cycle detection, got {:?}",
        dict_field(&result, "value")
    );
}

#[test]
fn calling_a_generator_does_not_execute_it() {
    // Calling `g()` alone (no `next()`) must produce a coroutine, not run the body, so `marker`
    // stays unset.
    let code = "var marker = 0 | def g(): marker = 1 | yield: 1; | let s = g() | marker";
    assert_eq!(run(code), RuntimeValue::Number(0.into()));
}

#[test]
fn ordinary_functions_are_unaffected_by_generator_support() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let code = "def add(a, b): a + b; | add(1, 2)";
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    assert!(compiled.chunks.iter().all(|chunk| !chunk.is_generator));
    assert!(compiled.chunks.iter().all(|chunk| {
        !chunk
            .code
            .iter()
            .any(|op| matches!(op, bytecode::OpCode::Yield | bytecode::OpCode::Resume(_)))
    }));
}

#[test]
fn yield_outside_a_function_is_a_compile_error() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse("yield: 1", Shared::clone(&token_arena)).unwrap();
    let err = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap_err();
    assert!(matches!(err, compiler::CompileError::YieldOutsideFunction(_)));
}

#[test]
fn generator_call_with_a_defaulted_argument_still_produces_a_coroutine() {
    let result = run("def g(x = 1): yield: x; | let s = g() | s | next(s)");
    assert_eq!(dict_field(&result, "value"), RuntimeValue::Number(1.into()));
    assert_eq!(dict_field(&result, "done"), RuntimeValue::Boolean(false));
}

#[test]
fn self_recursive_generator_call_produces_a_coroutine_instead_of_running_inline() {
    let def = "def g(n): yield: n | if (n > 0): g(n - 1) else: None;";
    let first = run_yield_source(&format!("{def} | let stream = g(1)"), 1);
    assert_eq!(dict_field(&first, "value"), RuntimeValue::Number(1.into()));
    assert_eq!(dict_field(&first, "done"), RuntimeValue::Boolean(false));

    let second = run_yield_source(&format!("{def} | let stream = g(1)"), 2);
    assert_eq!(dict_field(&second, "done"), RuntimeValue::Boolean(true));
    assert_eq!(dict_field(&second, "value"), RuntimeValue::None);
}

#[test]
fn send_resumes_a_suspended_yield_to_the_given_value() {
    let code = "def g(): let a = yield: 1 | yield: a + 1; | let s = g() | next(s) | send(s, 10)";
    let result = run(code);
    assert_eq!(dict_field(&result, "value"), RuntimeValue::Number(11.into()));
    assert_eq!(dict_field(&result, "done"), RuntimeValue::Boolean(false));
}

#[test]
fn send_without_an_explicit_stream_resumes_the_pipeline_coroutine() {
    let code = "def g(): let a = yield: 1 | yield: a + 1; | let s = g() | next(s) | s | send(10)";
    assert_eq!(dict_field(&run(code), "value"), RuntimeValue::Number(11.into()));
}

#[test]
fn send_to_a_not_yet_started_coroutine_discards_the_value() {
    let result = run("def g(): yield: 1; | let s = g() | send(s, 99)");
    assert_eq!(dict_field(&result, "value"), RuntimeValue::Number(1.into()));
    assert_eq!(dict_field(&result, "done"), RuntimeValue::Boolean(false));
}

#[test]
fn local_send_definition_still_shadows_pipeline_resume() {
    assert_eq!(
        run("def send(stream, v): stream + v; | 40 | send(2)"),
        RuntimeValue::Number(42.into())
    );
}

#[test]
fn status_reports_each_lifecycle_state() {
    assert_eq!(
        run("def g(): yield: 1; | status(g())"),
        RuntimeValue::Symbol(crate::Ident::new("created"))
    );
    assert_eq!(
        run("def g(): yield: 1; | let s = g() | next(s) | status(s)"),
        RuntimeValue::Symbol(crate::Ident::new("suspended"))
    );
    assert_eq!(
        run("def g(): yield: 1; | let s = g() | next(s) | next(s) | status(s)"),
        RuntimeValue::Symbol(crate::Ident::new("completed"))
    );
    let failing = "def g(): yield: 1 | 1 / 0; | let s = g() | next(s) | try: next(s) catch: 0 | status(s)";
    assert_eq!(run(failing), RuntimeValue::Symbol(crate::Ident::new("failed")));
}

#[test]
fn close_forces_a_suspended_coroutine_to_completion() {
    let result = run("def g(): yield: 1; | let s = g() | next(s) | close(s) | next(s)");
    assert_eq!(dict_field(&result, "value"), RuntimeValue::None);
    assert_eq!(dict_field(&result, "done"), RuntimeValue::Boolean(true));
}

#[test]
fn close_on_a_completed_coroutine_is_a_no_op() {
    let result = run("def g(): yield: 1; | let s = g() | next(s) | next(s) | close(s) | next(s)");
    assert_eq!(dict_field(&result, "value"), RuntimeValue::None);
    assert_eq!(dict_field(&result, "done"), RuntimeValue::Boolean(true));
}

#[test]
fn close_on_a_failed_coroutine_still_reraises_its_error() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let code = "def g(): yield: 1 | 1 / 0; | let s = g() | next(s) | try: next(s) catch: 0 | close(s) | next(s)";
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let err = compile_and_run(&program, token_arena).unwrap_err();
    assert!(err.to_string().to_lowercase().contains("division by zero"));
}

/// `close`'s `Running` check mirrors `next`'s reentrancy check: a generator that closes itself
/// (via a captured `var`) mid-resume must fail the same way a self-`next()` does.
#[test]
fn closing_a_running_coroutine_errors() {
    let code = "var s = None | let g = fn(): yield: 1 | close(s) | yield: 2; | s = g() | next(s) | next(s)";
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let err = compile_and_run(&program, token_arena).unwrap_err();
    // `builtin::Error`'s `Display` is deliberately empty (the real message is built by
    // `to_runtime_error`), so unwrap the error shape instead of formatting it. The failure
    // surfaces through the generator's own `CoroutineFailed`, wrapping a `Located` `Builtin` error.
    fn close_error_message(e: &interpreter::VmError) -> Option<&str> {
        match e {
            interpreter::VmError::Located(inner, _) => close_error_message(inner),
            interpreter::VmError::CoroutineFailed(inner, _) => close_error_message(inner),
            interpreter::VmError::Builtin(e) => match &**e {
                crate::runtime::builtin::Error::Runtime(msg) => Some(msg.as_str()),
                _ => None,
            },
            _ => None,
        }
    }
    let Error::Vm(vm_err) = &err else {
        panic!("expected a VM error, got {err:?}")
    };
    let message = close_error_message(vm_err).unwrap_or_else(|| panic!("expected a close error, got {err:?}"));
    assert!(message.contains("cannot close a running coroutine"));
}

#[cfg(not(feature = "debugger"))]
#[derive(Debug, Clone)]
enum GeneratedDefBody {
    AddConst(i8),
    CallEarlier(usize, i8),
    MapEarlier(usize),
    ClosureOverEarlier(usize),
    Recursive,
    NestedDef { used: bool },
}

#[cfg(not(feature = "debugger"))]
#[derive(Debug, Clone)]
enum GeneratedUse {
    Call(usize),
    Value(usize),
    Input,
}

#[cfg(not(feature = "debugger"))]
fn generated_def_program(bodies: &[GeneratedDefBody], uses: &[GeneratedUse], let_first: bool) -> String {
    let earlier = |index: usize, def: usize| if def == 0 { None } else { Some(index % def) };
    let mut parts = Vec::new();
    if let_first {
        parts.push("let base = 10".to_string());
    }
    for (def, body) in bodies.iter().enumerate() {
        let body = match body {
            GeneratedDefBody::AddConst(k) => format!("x + {k}"),
            GeneratedDefBody::CallEarlier(index, k) => match earlier(*index, def) {
                Some(j) => format!("f{j}(x) + {k}"),
                None => format!("x - {k}"),
            },
            GeneratedDefBody::MapEarlier(index) => match earlier(*index, def) {
                Some(j) => format!("len(map([x, 1], f{j}))"),
                None => "x".to_string(),
            },
            GeneratedDefBody::ClosureOverEarlier(index) => match earlier(*index, def) {
                Some(j) => format!("let g = fn(y): f{j}(y); | g(x)"),
                None => "let g = fn(y): y; | g(x)".to_string(),
            },
            GeneratedDefBody::Recursive => format!("if (x <= 0): 0 else: f{def}(x - 1) + 1"),
            GeneratedDefBody::NestedDef { used: true } => "def h(y): y * 2; | h(x)".to_string(),
            GeneratedDefBody::NestedDef { used: false } => "def h(y): y * 2; | x".to_string(),
        };
        parts.push(format!("def f{def}(x): {body};"));
    }
    let uses = uses
        .iter()
        .map(|used| match used {
            GeneratedUse::Call(index) if !bodies.is_empty() => format!("f{}(.)", index % bodies.len()),
            GeneratedUse::Value(index) if !bodies.is_empty() => format!("map([.], f{})", index % bodies.len()),
            _ => ".".to_string(),
        })
        .collect::<Vec<_>>();
    let base = if let_first { " + [base]" } else { "" };
    parts.push(format!("[{}]{base}", uses.join(", ")));
    parts.join(" | ")
}

#[cfg(not(feature = "debugger"))]
fn run_with_and_without_def_dropping(code: &str) -> (Result<RuntimeValue, String>, Result<RuntimeValue, String>) {
    let run = |uninstrumented: bool| {
        let token_arena = Shared::new(SharedCell::new(Arena::new(1024)));
        let program = crate::parse(code, Shared::clone(&token_arena)).map_err(|error| format!("{error:?}"))?;
        let loader = ModuleLoader::new(StdModuleResolver);
        let resolved = compiler::ResolvedModuleVars::default();
        let compiled = if uninstrumented {
            compiler::compile_uninstrumented_program_for_engine(
                &program,
                token_arena,
                loader,
                compiler::CompileSeeds {
                    seed_bindings: &[],
                    seed_immutable: &[],
                    external_globals: &[],
                    preresolved_module_vars: &resolved,
                    retained_bindings: &[],
                },
            )
        } else {
            compiler::compile_program_for_engine_with_bindings(&program, token_arena, loader, &[], &[], &[], &resolved)
        }
        .map_err(|error| format!("{error:?}"))?;
        interpreter::run_with_globals(
            &compiled,
            RuntimeValue::Number(3.into()),
            &HostFunctions::default(),
            None,
            Options::default().max_call_stack_depth,
            &[],
        )
        .map_err(|error| format!("{error:?}"))
    };
    (run(true), run(false))
}

#[cfg(not(feature = "debugger"))]
proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn dropping_unread_def_closures_preserves_results(
        bodies in proptest::collection::vec(
            prop_oneof![
                any::<i8>().prop_map(GeneratedDefBody::AddConst),
                (any::<usize>(), any::<i8>()).prop_map(|(index, k)| GeneratedDefBody::CallEarlier(index, k)),
                any::<usize>().prop_map(GeneratedDefBody::MapEarlier),
                any::<usize>().prop_map(GeneratedDefBody::ClosureOverEarlier),
                Just(GeneratedDefBody::Recursive),
                any::<bool>().prop_map(|used| GeneratedDefBody::NestedDef { used }),
            ],
            0..8,
        ),
        uses in proptest::collection::vec(
            prop_oneof![
                any::<usize>().prop_map(GeneratedUse::Call),
                any::<usize>().prop_map(GeneratedUse::Value),
                Just(GeneratedUse::Input),
            ],
            1..4,
        ),
        let_first in any::<bool>(),
    ) {
        let code = generated_def_program(&bodies, &uses, let_first);
        let (dropped, kept) = run_with_and_without_def_dropping(&code);
        prop_assert!(kept.is_ok(), "{code}: {kept:?}");
        prop_assert_eq!(dropped, kept, "{}", code);
    }
}

const CONDITION_OPERANDS: [&str; 7] = ["true", "false", "None", "\"\"", "0", "\"x\"", "1"];

/// `if`/`while` conditions compile `&&`/`||` into jumps; a value-position `&&`/`||` keeps the
/// old operand-producing form, so the two must agree on every truthiness combination.
#[rstest]
#[case::and("&&")]
#[case::or("||")]
fn condition_jumps_match_value_semantics_for_two_operands(#[case] op: &str) {
    for a in CONDITION_OPERANDS {
        for b in CONDITION_OPERANDS {
            let in_condition = run(&format!("if ({a} {op} {b}): 1 else: 2"));
            let as_value = run(&format!("let v = ({a} {op} {b}) | if (v): 1 else: 2"));
            assert_eq!(in_condition, as_value, "{a} {op} {b}");
        }
    }
}

#[rstest]
#[case::and_or("a && b || c")]
#[case::or_and("a || b && c")]
#[case::grouped_or_in_and("(a || b) && c")]
#[case::grouped_and_in_or("a || (b && c)")]
#[case::three_and("a && b && c")]
#[case::three_or("a || b || c")]
#[case::both_groups("(a || b) && (b || c)")]
#[case::negated_operand("!a && b")]
#[case::negated_or("!(a || b)")]
#[case::negated_and_in_or("!(a && b) || c")]
#[case::double_negation("!!a")]
#[case::negated_group_in_and("a && !(b || c)")]
#[case::not_call("not(a) || not(b && c)")]
fn condition_jumps_match_value_semantics_for_nested_conditions(#[case] shape: &str) {
    for a in ["true", "false", "0"] {
        for b in ["true", "false", "\"x\""] {
            for c in ["true", "false", "None"] {
                let condition = shape.replace('a', a).replace('b', b).replace('c', c);
                let in_condition = run(&format!("if ({condition}): 1 else: 2"));
                let as_value = run(&format!("let v = ({condition}) | if (v): 1 else: 2"));
                assert_eq!(in_condition, as_value, "{condition}");
            }
        }
    }
}

#[rstest]
#[case::and_skips_right_operand(r#"if (false && error("not evaluated")): 1 else: 2"#, 2.0)]
#[case::or_skips_right_operand(r#"if (true || error("not evaluated")): 1 else: 2"#, 1.0)]
#[case::and_evaluates_right_operand_when_left_is_true(r#"if (true && 1): 1 else: 2"#, 1.0)]
#[case::elif_condition(r#"if (false && true): 1 elif (false || true): 2 else: 3"#, 2.0)]
#[case::while_condition("var i = 0 | var n = 0 | while (i < 10 && n < 3): i += 1 | n += 1; | i", 3.0)]
#[case::while_or_condition("var i = 0 | while (i < 3 || i == 5): i += 1; | i", 3.0)]
#[case::while_negated_condition("var i = 0 | while (!(i >= 3)): i += 1; | i", 3.0)]
#[case::negated_comparison("var x = 4 | if (!(x < 2)): 1 else: 2", 1.0)]
#[case::user_defined_not_is_not_inlined("def not(x): true; | if (not(true)): 1 else: 2", 1.0)]
#[case::until_and_unless_keep_working("var i = 0 | until (i >= 3 || i == 10): i += 1; | i", 3.0)]
fn condition_jumps_short_circuit_and_drive_loops(#[case] code: &str, #[case] expected: f64) {
    assert_eq!(run(code), RuntimeValue::Number(expected.into()));
}

#[rstest]
#[case::top_level("let x = 1 | let g = fn(): x; | let y = g() | let x = 2 | [y, g()]", "[1, 1]")]
#[case::inside_def("def mk(): let x = 1 | let g = fn(): x; | let x = 2 | g(); | mk()", "1")]
#[case::var_still_by_reference("var x = 1 | let g = fn(): x; | x = 5 | g()", "5")]
fn let_rebinding_does_not_change_existing_closures(#[case] code: &str, #[case] expected: &str) {
    let token_arena = Shared::new(SharedCell::new(Arena::new(16)));
    let program = crate::parse(expected, Shared::clone(&token_arena)).unwrap();
    let expected = compile_and_run(&program, Shared::clone(&token_arena)).unwrap();
    assert_eq!(run(code), expected);
}

#[rstest]
#[case::def_def("module m: def a(): 1; def a(): 2; end | m::a()", "a")]
#[case::def_then_let("module m: def a(): 1; let a = 2 end | m::a", "a")]
#[case::let_then_def("module m: let a = 2 | def a(): 1; end | m::a", "a")]
fn module_rejects_binding_the_same_name_twice_across_kinds(#[case] code: &str, #[case] name: &str) {
    let token_arena = Shared::new(SharedCell::new(Arena::new(16)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let result = compile_and_run(&program, token_arena);
    assert!(
        matches!(&result, Err(Error::Compile(compiler::CompileError::DuplicateModuleBinding(n, _))) if n == name),
        "{result:?}"
    );
}

#[rstest]
#[case::def_def("module m: def a(): 1; end | module m: def a(): 2; end | m::a()")]
#[case::let_def("module m: let a = 1 end | module m: def a(): 2; end | m::a")]
fn module_extension_rejects_existing_member(#[case] code: &str) {
    let token_arena = Shared::new(SharedCell::new(Arena::new(16)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let result = compile_and_run(&program, token_arena);
    assert!(
        matches!(&result, Err(Error::Compile(compiler::CompileError::DuplicateModuleBinding(name, _))) if name == "a"),
        "{result:?}"
    );
}

#[rstest]
#[case::nested(
    "module outer: module inner: def a(): 1; end end | module outer: module inner: def a(): 2; end end | outer::inner::a()"
)]
#[case::in_function("def f(): module m: def a(): 1; end | module m: def a(): 2; end | m::a(); | f()")]
fn module_extension_rejects_duplicate_member_in_nested_scope(#[case] code: &str) {
    let token_arena = Shared::new(SharedCell::new(Arena::new(16)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let result = compile_and_run(&program, token_arena);
    assert!(
        matches!(&result, Err(Error::Compile(compiler::CompileError::DuplicateModuleBinding(name, _))) if name == "a"),
        "{result:?}"
    );
}

#[rstest]
#[case::def_def("def a(): 1; def a(): 2;", r#"import "lib" | lib::a()"#)]
#[case::def_let("def a(): 1; let a = 2", r#"import "lib" | lib::a"#)]
#[case::inline_module(
    "module m: def a(): 1; end | module m: def a(): 2; end",
    r#"import "lib" | lib::m::a()"#
)]
fn import_rejects_duplicate_binding(#[case] lib: &str, #[case] code: &str) {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("lib.mq"), lib).unwrap();
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(code, Shared::clone(&token_arena)).unwrap();
    let resolver =
        crate::module::resolver::local_fs_resolver::LocalFsModuleResolver::new(Some(vec![dir.path().to_path_buf()]));
    let result = compiler::compile_program(&program, token_arena, ModuleLoader::new(resolver));
    assert!(
        matches!(&result, Err(compiler::CompileError::DuplicateModuleBinding(name, _)) if name == "a"),
        "{:?}",
        result.err()
    );
}

#[test]
fn module_rejects_binding_the_same_name_twice() {
    let token_arena = Shared::new(SharedCell::new(Arena::new(16)));
    let program = crate::parse(
        "module m: let x = 1 | let x = 2 | def r(): x; end | m::r()",
        Shared::clone(&token_arena),
    )
    .unwrap();
    let result = compile_and_run(&program, token_arena);
    assert!(
        matches!(&result, Err(Error::Compile(compiler::CompileError::DuplicateModuleBinding(name, _))) if name == "x"),
        "{result:?}"
    );
}

#[test]
fn pooled_frames_do_not_keep_arguments_alive() {
    let array = Shared::new(vec![RuntimeValue::Number(1.into())]);
    let token_arena = Shared::new(SharedCell::new(Arena::new(100)));
    let program = crate::parse(
        "def f(a, b): len(a) + len(b); | f(.) + f(., .)",
        Shared::clone(&token_arena),
    )
    .unwrap();
    let compiled = compiler::compile_program(&program, token_arena, ModuleLoader::new(StdModuleResolver)).unwrap();

    let (result, pools) = interpreter::run_with_globals_and_pools(
        &compiled,
        RuntimeValue::Array(Shared::clone(&array)),
        &HostFunctions::default(),
        None,
        1000,
        &[],
        ExecutionPools::default(),
    );

    drop(result);
    assert!(pools.pooled_local_frame_count() > 0);
    assert_eq!(Shared::strong_count(&array), 1);
}

#[rstest]
#[case::ascii(r#"to_string(to_bytes("hello"))"#, "hello")]
#[case::multibyte(r#"to_string(to_bytes("héllo"))"#, "héllo")]
#[case::empty("to_string(to_bytes([]))", "")]
#[case::from_numbers("to_string(to_bytes([104, 105]))", "hi")]
fn to_string_decodes_bytes_as_utf8(#[case] code: &str, #[case] expected: &str) {
    assert_eq!(run(code), RuntimeValue::from(expected), "{code}");
}

#[rstest]
#[case::invalid_start("to_string(to_bytes([255, 0, 65]))")]
#[case::truncated("to_string(to_bytes([195]))")]
fn to_string_rejects_bytes_that_are_not_utf8(#[case] code: &str) {
    let error = format!("{:?}", run_result(code).unwrap_err());
    assert!(
        error.contains("not valid UTF-8") && error.contains("to_hex"),
        "{code}: {error}"
    );
}

#[test]
fn to_hex_still_gives_the_hex_text_of_bytes() {
    assert_eq!(run("to_hex(to_bytes([255, 0, 65]))"), RuntimeValue::from("ff0041"));
}

#[rstest]
#[case::replaces_a_byte("var b = to_bytes([1, 2, 3]) | b[1] = 9 | b == to_bytes([1, 9, 3])")]
#[case::appends_at_the_end("var b = to_bytes([1, 2]) | b[2] = 9 | b == to_bytes([1, 2, 9])")]
#[case::pads_with_zeros("var b = to_bytes([1]) | b[3] = 9 | b == to_bytes([1, 0, 0, 9])")]
#[case::negative_index_counts_from_the_end("var b = to_bytes([1, 2, 3]) | b[-1] = 7 | b == to_bytes([1, 2, 7])")]
#[case::compound_assignment("var b = to_bytes([1, 2, 3]) | b[1] += 5 | b == to_bytes([1, 7, 3])")]
#[case::set_builtin("set(to_bytes([1, 2, 3]), 0, 255) == to_bytes([255, 2, 3])")]
#[case::through_a_closure("var b = to_bytes([1, 2, 3]) | def f(): b[0] = 8; | f() | b == to_bytes([8, 2, 3])")]
#[case::alias_is_not_changed(
    "var b = to_bytes([1, 2]) | var c = b | b[0] = 9 | b == to_bytes([9, 2]) && c == to_bytes([1, 2])"
)]
#[case::in_a_loop(
    "var b = to_bytes([0, 0, 0, 0]) | var i = 0 | while (i < 4): b[i] = i * 2 | i += 1 end | b == to_bytes([0, 2, 4, 6])"
)]
fn bytes_elements_can_be_assigned(#[case] code: &str) {
    assert_eq!(run(code), RuntimeValue::from(true), "{code}");
}

#[rstest]
#[case::above_255("var b = to_bytes([1]) | b[0] = 256", "from 0 to 255")]
#[case::negative_value("var b = to_bytes([1]) | b[0] = -1", "from 0 to 255")]
#[case::fraction("var b = to_bytes([1]) | b[0] = 1.5", "from 0 to 255")]
#[case::not_a_number(r#"var b = to_bytes([1]) | b[0] = "x""#, "InvalidTypes")]
fn assigning_a_non_byte_to_bytes_fails(#[case] code: &str, #[case] message: &str) {
    let error = format!("{:?}", run_result(code).unwrap_err());
    assert!(error.contains(message), "{code}: {error}");
}

#[test]
fn failed_bytes_assignment_keeps_the_bytes_intact() {
    assert_eq!(
        run("var b = to_bytes([1, 2]) | (try: b[0] = 300 catch: None) | b == to_bytes([1, 2])"),
        RuntimeValue::from(true)
    );
}

#[rstest]
#[case::direct_call(r#"def f(x): x + "!"; | f(.)"#)]
#[case::captured_top_level_local(r#"var seen = "" | def f(x): seen + x; | seen = f(.) | seen"#)]
#[case::generator(r#"def g(x): yield: x | yield: x; | let s = g(.) | next(s) | next(s)"#)]
#[case::caught_error(r#"def f(x): if (x == "b"): error("no") else: x; | try: f(.) catch: "caught""#)]
fn state_does_not_leak_between_inputs(#[case] code: &str) {
    let mut engine = crate::DefaultEngine::default();
    let compiled = engine.compile(code).unwrap();
    let mut eval = |inputs: &[&str]| {
        let inputs: Vec<RuntimeValue> = inputs.iter().map(|input| RuntimeValue::from(*input)).collect();
        engine
            .eval_compiled(&compiled, inputs.into_iter())
            .unwrap()
            .into_iter()
            .map(|value| value.to_string())
            .collect::<Vec<_>>()
    };

    let together = eval(&["a", "b", "c"]);
    let apart = ["a", "b", "c"].map(|input| eval(&[input])).concat();

    assert_eq!(together, apart);
}
