//! Tests for type error detection
//!
//! This test file demonstrates which type errors are currently detected
//! and which ones are not yet implemented.

use mq_check::{TypeChecker, TypeCheckerOptions, TypeError};
use mq_hir::Hir;
use rstest::rstest;

fn create_hir(code: &str) -> Hir {
    let mut hir = Hir::default();
    // Disable builtins before adding code to avoid type checking builtin functions
    hir.builtin.disabled = true;
    hir.add_code(None, code);
    hir
}

fn check_types(code: &str) -> Vec<TypeError> {
    let hir = create_hir(code);
    let mut checker = TypeChecker::new();
    checker.check(&hir)
}

fn check_types_with_builtins(code: &str) -> Vec<TypeError> {
    let mut hir = Hir::default();
    hir.add_code(None, code);
    TypeChecker::new().check(&hir)
}

#[test]
fn test_binary_op_type_mismatch() {
    let result = check_types(r#"1 + true"#);
    println!("Binary op type mismatch: {:?}", result);
    assert!(!result.is_empty(), "Expected type error for number + boolean");
}

#[test]
fn test_if_else_type_mismatch() {
    // mq is dynamically typed, if/else branches with different types are allowed
    let result = check_types(r#"if (true): 42 else: "string";"#);
    assert!(
        result.is_empty(),
        "if/else branches with different types should be allowed in dynamically typed mq: {:?}",
        result
    );
}

#[test]
fn test_heterogeneous_array_allowed() {
    // mq is dynamically typed, heterogeneous arrays (used as tuples) are valid
    let result = check_types(r#"[1, "string", true]"#);
    println!("Heterogeneous array: {:?}", result);
    assert!(
        result.is_empty(),
        "Heterogeneous arrays should be allowed (tuple pattern): {:?}",
        result
    );
}

#[test]
fn test_dict_heterogeneous_values_allowed() {
    // With row polymorphism, each field has its own type in a Record
    // {"a": 1, "b": "string"} → Record({a: int, b: string}, RowEmpty)
    let result = check_types(r#"{"a": 1, "b": "string"}"#);
    println!("Dict with heterogeneous values: {:?}", result);
    assert!(
        result.is_empty(),
        "Dict with mixed value types should be allowed via row polymorphism"
    );
}

#[test]
fn test_function_arity_mismatch() {
    let result = check_types("def add(x, y): x + y;\n| add(1, 2, 3)");
    println!("Function arity mismatch: {:?}", result);
    assert!(!result.is_empty(), "Expected arity mismatch error");
}

#[test]
fn test_function_arity_mismatch_hint_names_function_and_counts() {
    // Too many arguments are wrong whatever is piped in.
    let result = check_types("def add(x, y): x + y; | [add(1, 2, 3)]");

    let has_hint = result.iter().any(|err| {
        matches!(
            err,
            TypeError::WrongArity { context: Some(hint), .. } if hint.contains("add") && hint.contains('2') && hint.contains('3')
        )
    });
    assert!(
        has_hint,
        "Expected a WrongArity error with a hint naming the function and arg counts, got: {result:?}"
    );
}

#[test]
fn test_function_type_arity_mismatch_hint_shows_param_counts() {
    // Unifying two function *types* with different arities (e.g. passing a lambda of the wrong
    // arity as a callback) hits the WrongArity path in
    // unify.rs, which has no call-site function name available, unlike the
    // constraint.rs path exercised above.
    let result = check_types_with_builtins("let g = fn(x, y): x; | sort_by([1], g)");

    let has_hint = result.iter().any(|err| {
        matches!(
            err,
            TypeError::WrongArity { context: Some(hint), .. } if hint.contains('1') && hint.contains('2')
        )
    });
    assert!(
        has_hint,
        "Expected a WrongArity error with a hint naming the param counts, got: {result:?}"
    );
}

#[test]
fn test_match_pattern_type_mismatch() {
    // Matching a number against a string pattern should produce a type error
    let result = check_types(r#"match (1): | "hello": "matched" end"#);
    println!("Match pattern type mismatch: {:?}", result);
    assert!(
        !result.is_empty(),
        "Expected type error for matching number against string pattern"
    );
}

#[test]
fn test_match_arm_body_type_mismatch() {
    // mq is dynamically typed, match arms with different body types are allowed.
    // Filter out exhaustiveness errors (tested separately) to focus on type compatibility.
    let result: Vec<_> = check_types(r#"match (1): | 1: "one" | 2: 222 end"#)
        .into_iter()
        .filter(|e| !matches!(e, TypeError::NonExhaustiveMatch { .. }))
        .collect();
    println!("Match arm body type mismatch: {:?}", result);
    assert!(
        result.is_empty(),
        "Match arms with different body types should be allowed in dynamically typed mq: {:?}",
        result
    );
}

#[test]
fn test_success_simple_literal() {
    let result = check_types("42");
    for e in &result {
        eprintln!("Error: {}", e);
    }
    assert!(result.is_empty());
}

#[test]
fn test_success_simple_variable() {
    assert!(check_types("let x = 42 | x").is_empty());
}

#[test]
fn test_success_simple_function() {
    assert!(check_types("def id(x): x;").is_empty());
}

#[test]
fn test_success_homogeneous_array() {
    assert!(check_types("[1, 2, 3]").is_empty());
}

#[test]
fn test_success_homogeneous_dict() {
    assert!(check_types(r#"{"a": 1, "b": 2}"#).is_empty());
}

#[test]
fn test_success_match_consistent_patterns() {
    // Filter out exhaustiveness errors (tested separately) to focus on type compatibility.
    let result: Vec<_> = check_types(r#"match (1): | 1: "one" | 2: "two" end"#)
        .into_iter()
        .filter(|e| !matches!(e, TypeError::NonExhaustiveMatch { .. }))
        .collect();
    for e in &result {
        eprintln!("Error: {}", e);
    }
    assert!(
        result.is_empty(),
        "Match with consistent pattern/body types should succeed"
    );
}

#[test]
fn test_success_match_variable_pattern() {
    let result = check_types(r#"match (1): | x: x end"#);
    for e in &result {
        eprintln!("Error: {}", e);
    }
    assert!(result.is_empty(), "Match with variable pattern should succeed");
}

#[test]
fn test_success_while_loop() {
    let result = check_types("while (true): 1;");
    for e in &result {
        eprintln!("Error: {}", e);
    }
    assert!(result.is_empty(), "While loop with bool condition should succeed");
}

#[test]
fn test_while_condition_type_mismatch() {
    let result = check_types("while (42): 1;");
    println!("While condition type mismatch: {:?}", result);
    assert!(
        !result.is_empty(),
        "Expected type error for while with non-bool condition"
    );
}

#[test]
fn test_success_until_loop() {
    let result = check_types("var x = 0 | until (x > 0): x = x + 1;");
    for e in &result {
        eprintln!("Error: {}", e);
    }
    assert!(result.is_empty(), "Until loop should succeed");
}

#[test]
fn test_narrowing_equality_then_branch() {
    // x == "foo" narrows x to String in then-branch; len() accepts String/Array
    let result = check_types(r#"def f(x): if (x == "hello"): len(x) else: 0;"#);
    assert!(
        result.is_empty(),
        "Equality narrowing should allow len(x) in then-branch: {result:?}"
    );
}

#[test]
fn test_narrowing_neq_none_removes_none() {
    // x != none removes None from union in the then-branch
    let result = check_types(r#"def f(x): if (x != none): len(x) else: 0;"#);
    assert!(
        result.is_empty(),
        "x != none should narrow away None in then-branch: {result:?}"
    );
}

#[test]
fn test_narrowing_type_call_string() {
    // type(x) == "string" narrows x to String
    let result = check_types(r#"def f(x): if (type(x) == "string"): upcase(x) else: 0;"#);
    assert!(
        result.is_empty(),
        "type(x) == 'string' should narrow x to String: {result:?}"
    );
}

#[test]
fn test_narrowing_type_call_number() {
    // type(x) == "number" narrows x to Number
    let result = check_types(r#"def f(x): if (type(x) == "number"): x + 1 else: 0;"#);
    assert!(
        result.is_empty(),
        "type(x) == 'number' should narrow x to Number: {result:?}"
    );
}

#[test]
fn test_narrowing_match_arm_string_pattern() {
    // match with a String pattern should narrow the matched variable to String inside the arm body
    let result = check_types(r#"def f(x): match (x): | "hello": upcase(x) | _: x end"#);
    assert!(
        result.is_empty(),
        "Match arm with string pattern should narrow variable to String: {result:?}"
    );
}

#[test]
fn test_narrowing_match_arm_number_pattern() {
    // match with a Number pattern should narrow to Number inside the arm body
    let result = check_types(r#"def f(x): match (x): | 42: x + 1 | _: 0 end"#);
    assert!(
        result.is_empty(),
        "Match arm with number pattern should narrow variable to Number: {result:?}"
    );
}

#[test]
fn test_narrowing_match_arm_none_pattern() {
    // match with none pattern narrows to None in that arm
    let result = check_types(r#"def f(x): match (x): | none: 0 | _: 1 end"#);
    assert!(
        result.is_empty(),
        "Match arm with none pattern should succeed: {result:?}"
    );
}

#[test]
fn test_inspect_inferred_types() {
    let code = "def add(a, b): a + b;";

    let hir = create_hir(code);
    let mut checker = TypeChecker::new();

    assert!(checker.check(&hir).is_empty());

    println!("\n=== Inferred Types ===");
    for (symbol_id, type_scheme) in checker.symbol_types() {
        if let Some(symbol) = hir.symbol(*symbol_id)
            && let Some(name) = &symbol.value
        {
            println!("{}: {}", name, type_scheme);
        }
    }
}

#[test]
fn test_inspect_type_variables() {
    let code = "def identity(x): x;";

    let hir = create_hir(code);
    let mut checker = TypeChecker::new();

    assert!(checker.check(&hir).is_empty());

    println!("\n=== Type Variables ===");
    for (symbol_id, type_scheme) in checker.symbol_types() {
        if let Some(symbol) = hir.symbol(*symbol_id)
            && symbol.is_function()
            && let Some(name) = &symbol.value
        {
            println!("{}: {}", name, type_scheme);
        }
    }
}

#[test]
fn test_narrowing_or_then_branch_same_variable() {
    // is_string(x) || is_number(x) → then-branch: x: String|Number
    // Returning x in the then-branch is always safe regardless of which arm fires.
    let result = check_types(r#"def f(x): if (is_string(x) || is_number(x)): x else: none;"#);
    assert!(
        result.is_empty(),
        "OR narrowing: x is String|Number in then-branch, returning x should succeed: {result:?}"
    );
}

#[test]
fn test_narrowing_or_then_branch_different_variables() {
    // is_string(x) || is_bool(y), different variables, no then-branch narrowing (conservative)
    let result = check_types(r#"def f(x, y): if (is_string(x) || is_bool(y)): x else: none;"#);
    assert!(
        result.is_empty(),
        "OR narrowing over different variables should produce no errors: {result:?}"
    );
}

#[test]
fn test_narrowing_or_else_branch_complement() {
    // is_string(x) || is_number(x), else-branch: x is neither String nor Number
    let result = check_types(r#"def f(x): if (is_string(x) || is_number(x)): x else: x;"#);
    assert!(
        result.is_empty(),
        "OR narrowing complement in else-branch should produce no errors: {result:?}"
    );
}

#[test]
fn test_narrowing_post_while_loop() {
    // After `while (is_string(x))`, the loop exits when condition is false.
    // Post-loop narrowing applies else_narrowings to subsequent code (x has String subtracted).
    let result = check_types(r#"def f(x): while (is_string(x)): x; x"#);
    assert!(
        result.is_empty(),
        "Post-loop narrowing should produce no errors: {result:?}"
    );
}

#[test]
fn test_narrowing_post_until_loop() {
    // `until` inverts `while`'s narrowing polarity: the body runs while the condition is
    // false, so post-loop narrowing (loop exited normally, condition now true) applies
    // then_narrowings to subsequent code instead of else_narrowings.
    let result = check_types(r#"def f(x): until (is_string(x)): x; x"#);
    assert!(
        result.is_empty(),
        "Post-loop narrowing should produce no errors: {result:?}"
    );
}

#[test]
fn test_narrowing_selector_heading_then_branch() {
    // if (.h) uses the structural heading selector as a condition.
    // In the then-branch, the first parameter `x` is narrowed to Markdown.
    // Returning `x` from the then-branch should be type-safe.
    let result = check_types(r#"def f(x): if (.h): x else: none;"#);
    assert!(
        result.is_empty(),
        "Selector narrowing: x should be narrowable to Markdown in the then-branch: {result:?}"
    );
}

#[test]
fn test_narrowing_selector_various_structural() {
    // All structural selectors (.code, .list, .table, etc.) should narrow to Markdown.
    for selector in &[
        ".h", ".h1", ".h2", ".code", ".list", ".table", ".link", ".strong", ".em",
    ] {
        let code = format!("def f(x): if ({selector}): x else: none;");
        let result = check_types(&code);
        assert!(
            result.is_empty(),
            "Selector {selector} narrowing should produce no errors: {result:?}"
        );
    }
}

// Strict Array Mode Tests

/// Helper function to run type checker with strict array mode enabled
fn check_types_strict_array(code: &str) -> Vec<TypeError> {
    let hir = create_hir(code);
    let mut checker = TypeChecker::with_options(TypeCheckerOptions {
        strict_array: true,
        ..Default::default()
    });
    checker.check(&hir)
}

/// Helper function to run type checker with tuple mode enabled
fn check_types_tuple(code: &str) -> Vec<TypeError> {
    let hir = create_hir(code);
    let mut checker = TypeChecker::with_options(TypeCheckerOptions {
        strict_array: false,
        ..Default::default()
    });
    checker.check(&hir)
}

#[test]
fn test_strict_array_heterogeneous_error() {
    // With strict_array enabled, mixed-type arrays should produce an error
    let result = check_types_strict_array(r#"[1, "hello"]"#);
    assert!(
        !result.is_empty(),
        "Expected HeterogeneousArray error for [1, \"hello\"] in strict mode"
    );
    assert!(
        result.iter().any(|e| matches!(e, TypeError::HeterogeneousArray { .. })),
        "Expected HeterogeneousArray variant, got: {result:?}"
    );
}

#[test]
fn test_strict_array_heterogeneous_three_types() {
    // Multiple different types should also produce an error
    let result = check_types_strict_array(r#"[1, "hello", true]"#);
    assert!(
        result.iter().any(|e| matches!(e, TypeError::HeterogeneousArray { .. })),
        "Expected HeterogeneousArray error for three mixed types: {result:?}"
    );
}

#[test]
fn test_strict_array_homogeneous_ok() {
    // Homogeneous arrays should still pass in strict mode
    let result = check_types_strict_array("[1, 2, 3]");
    assert!(
        result.is_empty(),
        "Homogeneous number array should pass in strict mode: {result:?}"
    );
}

#[test]
fn test_strict_array_homogeneous_strings_ok() {
    // Homogeneous string arrays should pass in strict mode
    let result = check_types_strict_array(r#"["a", "b", "c"]"#);
    assert!(
        result.is_empty(),
        "Homogeneous string array should pass in strict mode: {result:?}"
    );
}

#[test]
fn test_strict_array_empty_ok() {
    // Empty arrays should always pass
    let result = check_types_strict_array("[]");
    assert!(result.is_empty(), "Empty array should pass in strict mode: {result:?}");
}

#[test]
fn test_default_mode_heterogeneous_allowed() {
    // Without strict_array, heterogeneous arrays should still be allowed
    let result = check_types(r#"[1, "hello", true]"#);
    assert!(
        result.is_empty(),
        "Heterogeneous arrays should be allowed in default mode: {result:?}"
    );
}

// Array Element Access Type Propagation Tests

#[test]
fn test_array_element_access_type_error() {
    // v[0] on a number array should propagate the element type (Number),
    // so v[0] + true should be a type error
    let result = check_types("let v = [1, 1, 3] | v[0] + true");
    assert!(
        !result.is_empty(),
        "Expected type error for v[0] + true where v is [Number]: {result:?}"
    );
}

#[test]
fn test_array_element_access_valid() {
    // v[0] on a number array should return Number, so v[0] + 1 should be valid
    let result = check_types("let v = [1, 2, 3] | v[0] + 1");
    assert!(
        result.is_empty(),
        "v[0] + 1 where v is [Number] should succeed: {result:?}"
    );
}

#[test]
fn test_tuple_literal_index_number_element() {
    // In tuple mode, [1, "hello"] is Tuple(Number, String)
    // v[0] should be Number, so v[0] + 1 should be valid
    let result = check_types_tuple(r#"let v = [1, "hello"] | v[0] + 1"#);
    assert!(
        result.is_empty(),
        "v[0] + 1 on tuple (number, string) should succeed: {result:?}"
    );
}

#[rstest]
#[case::four(r#"[[[[1]]]] | self[0][0][0][0] | upcase()"#)]
#[case::five(r#"[[[[[1]]]]] | self[0][0][0][0][0] | upcase()"#)]
fn test_deep_bracket_chain_resolves_element(#[case] code: &str) {
    let result = check_types_with_builtins(code);
    assert!(
        !result.is_empty(),
        "deep index chain should resolve to a number: {code}"
    );
}

#[test]
fn test_tuple_literal_index_string_element() {
    // v[1] should be String, so v[1] - 1 should be a type error
    // (subtraction is not defined for strings)
    let result = check_types_tuple(r#"let v = [1, "hello"] | v[1] - 1"#);
    assert!(
        !result.is_empty(),
        "v[1] - 1 on tuple (number, string) should fail: {result:?}"
    );
}

#[test]
fn test_tuple_literal_index_number_valid_arithmetic() {
    // v[0] should be Number, so v[0] - 1 should be valid
    let result = check_types_tuple(r#"let v = [1, "hello"] | v[0] - 1"#);
    assert!(
        result.is_empty(),
        "v[0] - 1 on tuple (number, string) should succeed: {result:?}"
    );
}

#[test]
fn test_tuple_homogeneous_stays_array() {
    // Homogeneous arrays should still be typed as Array, not Tuple
    let result = check_types_tuple("let v = [1, 2, 3] | v[0] + 1");
    assert!(
        result.is_empty(),
        "Homogeneous array in tuple mode should stay as Array: {result:?}"
    );
}

#[test]
fn test_tuple_default_mode_no_tuple_typing() {
    // Without tuple mode, heterogeneous arrays don't have per-element types
    // so this should not produce an error (fresh type var for element)
    let result = check_types(r#"let v = [1, "hello"] | v[0] + 1"#);
    assert!(
        result.is_empty(),
        "Default mode should not track per-element types: {result:?}"
    );
}

#[test]
fn test_tuple_three_elements() {
    // [1, "hello", true] → Tuple(Number, String, Bool)
    // v[0] + 1 should be valid (Number + Number)
    let result = check_types_tuple(r#"let v = [1, "hello", true] | v[0] + 1"#);
    assert!(
        result.is_empty(),
        "v[0] + 1 on 3-element tuple should succeed: {result:?}"
    );
}

#[rstest]
#[case::array_number_none_valid(
    "let v = try: [1, 2, 3] catch: None; | v[0] + 1",
    true,
    "v[0] + 1 on Union(Array(Number), None) should succeed"
)]
#[case::array_number_none_type_error(
    "let v = try: [1, 2, 3] catch: None; | v[0] + true",
    false,
    "v[0] + true on Union(Array(Number), None) should produce a type error"
)]
#[case::array_string_none_valid(
    r#"let v = try: ["a", "b"] catch: None; | upcase(v[0])"#,
    true,
    "upcase(v[0]) on Union(Array(String), None) should succeed"
)]
#[case::two_arrays_union_element_type_error(
    r#"let v = try: [1, 2] catch: ["a", "b"]; | v[0] + 1"#,
    false,
    "v[0] + 1 on Union(Array(Number), Array(String)) should produce a type error"
)]
fn test_union_array_index_access(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(result.is_empty(), should_succeed, "{}: {result:?}", description);
}

#[rstest]
#[case::tuple_number_string_none_index0_valid(
    r#"let v = try: [1, "hello"] catch: None; | v[0] + 1"#,
    true,
    "v[0] + 1 on Union(Tuple(Number, String), None) should succeed"
)]
#[case::tuple_number_string_none_index1_type_error(
    r#"let v = try: [1, "hello"] catch: None; | v[1] - 1"#,
    false,
    "v[1] - 1 on Union(Tuple(Number, String), None) should produce a type error"
)]
fn test_union_tuple_index_access(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types_tuple(code);
    assert_eq!(result.is_empty(), should_succeed, "{}: {result:?}", description);
}

// Tests for dict destructuring with explicit key:binding syntax `{key: var}`
#[rstest]
#[case::shorthand_no_error(
    r#"let {a} = {"a": 1} | a + 1"#,
    true,
    "shorthand dict destructuring with number field used as number should be ok"
)]
#[case::shorthand_type_error(
    r#"let {a} = {"a": 1} | a + true"#,
    false,
    "shorthand dict destructuring: number field used as boolean should error"
)]
#[case::explicit_key_no_error(
    r#"let {a: xxx} = {"a": 1} | xxx + 1"#,
    true,
    "explicit key dict destructuring with number field used as number should be ok"
)]
#[case::explicit_key_type_error(
    r#"let {a: xxx} = {"a": 1, "b": 2} | xxx + true"#,
    false,
    "explicit key dict destructuring: number field used as boolean should error"
)]
fn test_dict_destructuring_type_check(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(result.is_empty(), should_succeed, "{}: {result:?}", description);
}

#[rstest]
// After `| none:`, wildcard arm narrows x away from None → String only → upcase is valid
#[case::none_then_wildcard_valid(
    r#"def f(x): match (x): | none: "nothing" | _: upcase(x) end"#,
    true,
    "wildcard arm after none arm: x narrowed to non-None, upcase should succeed"
)]
// After `| :string::`, wildcard arm narrows x away from String → no upcase
#[case::type_label_then_wildcard_valid(
    r#"def f(x): match (x): | :string:: upcase(x) | _: x end"#,
    true,
    "wildcard arm after :string: arm should succeed (x is non-String)"
)]
// String literal `"foo"` does NOT trigger subtraction; x in wildcard can still be String
#[case::string_literal_no_subtraction(
    r#"def f(x): match (x): | "foo": "got foo" | _: upcase(x) end"#,
    true,
    "literal string pattern should not subtract String type from wildcard arm"
)]
// Multiple preceding whole-type arms still don't break string-only operations in wildcard
#[case::two_whole_type_arms_before_wildcard(
    r#"def f(x): match (x): | none: 0 | :string:: upcase(x) | _: x end"#,
    true,
    "multiple whole-type arms before wildcard should not cause errors"
)]
// Markdown node-kind labels (`:h1`, `:code`, ...) should type-check like other type labels
#[case::node_kind_label_then_wildcard_valid(
    r#"def f(x): match (x): | :h1:: "top" | _: x end"#,
    true,
    "wildcard arm after :h1: label arm should succeed"
)]
// Attribute selectors (`.lang`, `.depth`, ...) in a guard/body read the matched node
#[case::node_kind_guard_attribute_access_valid(
    r#"def f(x): match (x): | :code if (.lang == "rust"): upcase(.value) | :code: .value | _: x end"#,
    true,
    "guard/body reading attributes of a node-kind pattern should not error"
)]
fn test_cross_arm_narrowing(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(result.is_empty(), should_succeed, "{}: {result:?}", description);
}

#[rstest]
// dot and self resolve to dynamic() at root level
#[case::dot_at_root(".", true, "dot is dynamic()")]
#[case::self_at_root("self", true, "self is dynamic()")]
// dynamic() satisfies string parameters
#[case::upcase_dot("upcase(.)", true, "dynamic -> string")]
#[case::upcase_ref("upcase", true, "ref uses dynamic piped input")]
#[case::downcase_dot("downcase(.)", true, "dynamic -> string")]
#[case::trim_dot("trim(.)", true, "dynamic -> string")]
#[case::ltrim_dot("ltrim(.)", true, "dynamic -> string")]
#[case::rtrim_dot("rtrim(.)", true, "dynamic -> string")]
// dynamic() satisfies number parameters
#[case::abs_dot("abs(.)", true, "dynamic -> number")]
#[case::floor_dot("floor(.)", true, "dynamic -> number")]
#[case::ceil_dot("ceil(.)", true, "dynamic -> number")]
// dynamic() satisfies polymorphic parameters
#[case::to_number_dot("to_number(.)", true, "dynamic satisfies any")]
#[case::to_string_dot("to_string(.)", true, "dynamic satisfies any")]
// 0-arg calls use dynamic() as implicit first arg
#[case::len_zero_args("len()", true, "dynamic as implicit arg")]
#[case::trim_zero_args("trim()", true, "dynamic as implicit arg")]
// binary calls: dynamic piped + explicit args
#[case::split_dot("split(., \"x\")", true, "dynamic as string, separator explicit")]
#[case::starts_with_dot("starts_with(., \"hello\")", true, "dynamic as string")]
#[case::replace_two_explicit("replace(\"l\", \"r\")", true, "dynamic piped + 2 explicit = 3 args")]
#[case::word_wrap_dot("word_wrap(., 10)", true, "dynamic as string, width explicit")]
#[case::truncate_dot("truncate(., 10, \"...\")", true, "dynamic as string, width and ellipsis explicit")]
// pipe chains: dynamic pinned to concrete type, then further typed ops
#[case::chain_to_len("upcase(.) | len", true, "dynamic -> string -> number")]
#[case::chain_two_string_ops("upcase(.) | trim(.)", true, "string -> string")]
#[case::chain_len_to_abs("len() | abs(.)", true, "number -> number")]
#[case::chain_floor_to_string("floor(.) | to_string", true, "number -> string")]
#[case::chain_three_ops("upcase(.) | trim(.) | len", true, "three-op chain")]
#[case::chain_len_to_to_string("len() | to_string", true, "number -> string")]
// errors: concrete type mismatch, dynamic() does not shield downstream errors
#[case::concrete_type_error("1 + true", false, "concrete: bool ≠ number")]
#[case::number_piped_to_string("42 | upcase(.)", false, "number piped, upcase needs string")]
#[case::string_piped_to_number("\"hello\" | abs(.)", false, "string piped, abs needs number")]
#[case::bool_piped_to_string("true | downcase", false, "bool piped, downcase needs string")]
#[case::string_pinned_abs_fails("upcase(.) | abs(.)", false, "upcase pins to string, abs needs number")]
#[case::number_pinned_upcase_fails("len() | upcase(.)", false, "len pins to number, upcase needs string")]
#[case::replace_arity_error("replace(\"l\")", false, "1 explicit + dynamic = 2, needs 3")]
#[case::word_wrap_width_wrong_type("word_wrap(\"hello\", \"wide\")", false, "width must be a number")]
#[case::truncate_ellipsis_wrong_type("truncate(\"hello\", 3, 42)", false, "ellipsis must be a string")]
fn test_dynamic_piped_input(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types_with_builtins(code);
    assert_eq!(result.is_empty(), should_succeed, "{}: {result:?}", description);
}

// partial is typed from the arity of its function argument
#[rstest]
#[case::two_params("def f(a, b): a + b; | partial(f, 1)", true)]
#[case::five_params_one_bound("def f(a, b, c, d, e): a; | partial(f, 1)", true)]
#[case::five_params_four_bound("def f(a, b, c, d, e): a; | partial(f, 1, 2, 3, 4)", true)]
#[case::six_params_three_bound("def f(a, b, c, d, e, g): a; | let p = partial(f, 1, 2, 3) | p(4, 5, 6)", true)]
#[case::reapplied(
    "def f(a, b, c): a + b + c; | let p = partial(f, 1) | let q = partial(p, 2) | q(3)",
    true
)]
#[case::lambda("let f = fn(a, b, c): a + b + c; | let p = partial(f, 1) | p(2, 3)", true)]
#[case::all_bound("def f(a, b, c): a; | partial(f, 1, 2, 3)", false)]
#[case::too_many_bound("def f(a, b): a; | partial(f, 1, 2)", false)]
#[case::not_a_function("partial(\"x\", 1)", false)]
#[case::no_arguments("partial()", false)]
#[case::piped_function("def f(a, b, c): a; | f | partial(1)", true)]
#[case::piped_function_five_params("def f(a, b, c, d, e): a; | f | partial(1)", true)]
#[case::piped_function_multiple_bound("def f(a, b, c): a; | f | partial(1, 2)", true)]
#[case::piped_function_all_bound("def f(a, b): a; | f | partial(1, 2)", false)]
#[case::piped_non_function("\"abc\" | partial(1)", false)]
#[case::explicit_function_all_bound_ignores_piped("def f(a, b): a; | f | partial(f, 1, 2)", false)]
#[case::piped_function_variable_bound("def f(a, b, c): a; | let x = 1 | f | partial(x, 2)", true)]
#[case::piped_function_variable_bound_called(
    "def f(a, b, c): a + b + c; | let x = 1 | let p = do f | partial(x, 2) end | p(3)",
    true
)]
#[case::piped_function_variable_all_bound("def f(a, b): a; | let x = 1 | f | partial(x, 2)", false)]
#[case::variable_function_ignores_piped("def f(a, b, c): a; | let g = f | let x = 1 | \"abc\" | partial(g, x)", true)]
fn test_partial_arity(#[case] code: &str, #[case] should_succeed: bool) {
    let result = check_types_with_builtins(code);
    assert_eq!(result.is_empty(), should_succeed, "{code}: {result:?}");
}

#[rstest]
#[case::comparison(r#"let v = len([1, 2]) | if (is_string(v)): (v > 9) else: 1"#)]
#[case::short_circuit(r#"let v = len([1, 2]) | if (is_string(v)): (is_string(1) && (v > 9)) else: 1"#)]
fn test_unreachable_then_branch_reports_nothing(#[case] code: &str) {
    let result = check_types_with_builtins(code);
    assert!(result.is_empty(), "unreachable branch must not report: {:?}", result);
}

#[rstest]
#[case::else_of_union_with_pending_member(
    r#"let u = if (true): 3 else: get({"b": "x"}, "b") | if (is_string(u)): upcase(u) else: u + 1"#
)]
#[case::and_right_operand(r#"let u = if (true): 1 else: "a" | if (is_string(u) && len(u) > 0): upcase(u) else: 0"#)]
#[case::or_right_operand(r#"let u = if (true): 1 else: "a" | if (is_string(u) || u > 0): 1 else: 0"#)]
#[case::set_other_value_type(r#"let d = {"a": 1} | set(d, "c", "x") | keys(d)"#)]
#[case::noop_pending_complement_keeps_an_independent_guard(
    r#"let u = if (true): 3 else: get({"b": "x"}, "b") | let w = u * 1 | if (is_dict(u) && !is_none(u)): keys(u) else: 0"#
)]
#[case::noop_pending_complement_keeps_a_guard_the_source_rules_out(
    r#"let s = "A" | let m = downcase(s) | if (!is_none(m) && is_number(m)): m - 1 else: 0"#
)]
#[case::noop_pending_complement_keeps_a_guard_the_source_rules_out_reversed(
    r#"let s = "A" | let m = downcase(s) | if (is_number(m) && !is_none(m)): m - 1 else: 0"#
)]
#[case::noop_pending_complement_keeps_an_independent_guard_reversed(
    r#"let u = if (true): 3 else: get({"b": "x"}, "b") | let w = u * 1 | if (!is_none(u) && is_dict(u)): keys(u) else: 0"#
)]
#[case::pending_complement_keeps_a_tuple_under_an_array_guard(
    r#"let xs = [[1, "a"]] | let m = first(xs) | if (!is_none(m) && is_array(m)): len(m) else: 0"#
)]
#[case::pending_complement_of_a_variable_assigned_later(
    r#"let s = "A" | var m = 3 | if (!is_none(m) && is_number(m)): m - 1 else: 0 | m = downcase(s)"#
)]
#[case::pending_complement_of_a_variable_assigned_before(
    r#"let s = "A" | var m = 3 | m = downcase(s) | if (!is_none(m) && is_number(m)): keys(m) else: 0"#
)]
#[case::pending_complement_of_a_variable_assigned_before_reversed(
    r#"let s = "A" | var m = 3 | m = downcase(s) | if (is_number(m) && !is_none(m)): keys(m) else: 0"#
)]
#[case::pending_complement_of_a_variable_assigned_before_and_after(
    r#"let s = "A" | var m = 3 | m = downcase(s) | if (!is_none(m) && is_number(m)): keys(m) else: 0 | m = upcase(s)"#
)]
#[case::pending_complement_rules_out_a_tuple_under_opposing_array_guards(
    r#"let xs = [[1, "a"]] | let m = first(xs) | if (!is_array(m) && is_array(m)): keys(m) else: 0"#
)]
#[case::pending_complement_rules_out_a_tuple_under_opposing_array_guards_reversed(
    r#"let xs = [[1, "a"]] | let m = first(xs) | if (is_array(m) && !is_array(m)): keys(m) else: 0"#
)]
#[case::guard_narrowing_of_a_read_in_an_arm_exclusive_with_the_assignment(
    r#"let flag = is_none(self) | var m = {"a": 1} | if (!is_dict(m)): 0 else: if (flag): m = "x" else: keys(m)"#
)]
#[case::pending_complement_of_a_variable_assigned_in_the_condition_before_an_elif(
    r#"let s = "A" | var m = 3 | false | if (m = downcase(s)): 0 elif (!is_none(m) && is_number(m)): keys(m) else: 0"#
)]
#[case::pending_complement_of_a_captured_variable_that_changes_before_its_only_call(
    r#"let s = "A" | var m = 3 | m = len(s) | def f(): if (!is_none(m) && is_number(m)): keys(m) else: 0; | m = downcase(s) | f()"#
)]
#[case::pending_complement_of_a_captured_variable_assigned_before_its_only_call(
    r#"let s = "A" | var m = 3 | m = downcase(s) | def f(): if (!is_none(m) && is_number(m)): keys(m) else: 0; | f()"#
)]
fn test_narrowing_and_set_report_nothing_for_valid_programs(#[case] code: &str) {
    let result = check_types_with_builtins(code);
    assert!(result.is_empty(), "valid program must not report: {:?}", result);
}

/// Unrelated bindings shift symbol ids, and with them the order deferred calls are resolved in.
#[rstest]
fn test_pending_complement_does_not_depend_on_symbol_ids(#[values(0, 1, 2, 3)] padding: usize) {
    let pad: String = (0..padding).map(|i| format!("let p{i} = {i} | ")).collect();
    let code = format!(
        r#"{pad}let s = "A" | var m = 3 | m = downcase(s) | if (!is_none(m) && is_number(m)): keys(m) else: 0"#
    );
    let result = check_types_with_builtins(&code);
    assert!(result.is_empty(), "valid program must not report: {:?}", result);
}

#[rstest]
#[case::condition(r#""abc" | if (is_string()): 1 else: 2"#)]
#[case::branch(r#""abc" | if (true): upcase() else: "x""#)]
#[case::elif(r#""abc" | if (false): 1 elif (is_none()): 2 else: 3"#)]
#[case::in_function(r#"def f(): if (is_none()): None else: upcase(); | "a" | f()"#)]
fn test_piped_input_reaches_if_condition_and_branches(#[case] code: &str) {
    let result = check_types_with_builtins(code);
    assert!(result.is_empty(), "implicit input must not report: {:?}", result);
}

#[test]
fn test_piped_input_type_reaches_if_branches() {
    let result = check_types_with_builtins(r#""abc" | if (true): abs() else: 1"#);
    assert!(!result.is_empty(), "abs of a string must still be reported");
}

#[rstest]
#[case::eq_other_types(r#"let x = [1] | if (x == "List"): 1 else: 2"#)]
#[case::eq_record_and_string(r#"{"a": 1} == "s""#)]
#[case::concat_other_element_types(r#"[1] + ["a"]"#)]
#[case::concat_records(r#"[{a: 1}] + [{a: "x"}]"#)]
#[case::accumulate(r#"var p = [] | p += [{t: "a", v: "x"}] | p += [{t: "b", v: ["y"]}] | p"#)]
fn test_values_of_other_types_are_not_reported(#[case] code: &str) {
    let result = check_types_with_builtins(code);
    assert!(result.is_empty(), "valid program must not report: {:?}", result);
}

#[rstest]
#[case::branch_not_pinned(r#"var cur = "" | if (true): [1] else: do cur = "b" | cur end | cur"#)]
#[case::self_assignment_keeps_type(r#"def f(s): var cur = "" | cur = cur + s | cur end | f("a") | upcase(f("b"))"#)]
#[case::accumulate_in_loop(
    r#"def f(s): var cur = "" | var i = 0 | let _ = while (i < 3): do cur = cur + s[i] | i += 1 | cur end end | cur end | f("abc")"#
)]
fn test_unsettled_branch_and_reassignment_report_nothing(#[case] code: &str) {
    let result = check_types_with_builtins(code);
    assert!(result.is_empty(), "valid program must not report: {:?}", result);
}

#[test]
fn test_parenthesized_call_of_a_variable_is_not_a_slice() {
    let code = "def make(p): fn(input, pos): p; | let f = make(1) | f(\"a\", 2)";
    let result = check_types_with_builtins(code);
    assert!(
        result.is_empty(),
        "calling a variable must not be read as a slice: {:?}",
        result
    );
}

#[rstest]
#[case::node_upcase(r##"upcase(to_md_fragment(["h"]))""##)]
#[case::node_starts_with(r##"starts_with(first(to_markdown("# h")), "h")""##)]
#[case::node_len(r##"len(to_md_fragment(["h"]))""##)]
#[case::node_regex(r##"regex_match(first(to_markdown("# h")), "h")""##)]
#[case::none_starts_with(r#"starts_with(None, "a")"#)]
#[case::none_index(r#"index(None, "a")"#)]
#[case::none_index_of_empty_array("let needle = [] | index(None, needle)")]
#[case::none_rindex_of_empty_array("let needle = [] | rindex(None, needle)")]
#[case::token_count_none("token_count(None)")]
#[case::to_text_any("to_text(2)")]
#[case::to_markdown_string_array(r##"to_markdown_string(to_markdown("# h"))""##)]
#[case::url_encode_number("url_encode(2)")]
#[case::has_other_type(r#"has([1, 2], "a")"#)]
#[case::has_other_key(r#"has({"a": 1}, 2)"#)]
#[case::index_other_type(r#"index([1, 2], "a")"#)]
#[case::coalesce_other_type(r#"42 ?? "fallback""#)]
#[case::repeat_string(r#"2 * "ab""#)]
#[case::is_nan_string(r#"is_nan("a")"#)]
#[case::code_without_language("to_code(2, None)")]
#[case::contains_none("contains(None, 2)")]
#[case::contains_other_type(r#"contains([1, 2], "a")"#)]
#[case::in_none("in(None, 2)")]
#[case::bsearch_other_type(r#"bsearch([1, 2], "a")"#)]
#[case::indices_in_array("indices([1, 2], 1)")]
#[case::indices_in_none(r#"indices(None, "a")"#)]
#[case::shift_string(r#"shift_left("abc", 1)"#)]
#[case::order_arrays("[1, 2] < [1, 3]")]
#[case::order_none("None < None")]
#[case::insert_into_string(r#"insert("ab", 1, "x")"#)]
#[case::set_other_key_type(r#"set({"a": 1}, :sym, "x")"#)]
#[case::update_node_text(r##"update(to_md_fragment(["h"]), "x")"##)]
fn test_builtin_accepts_what_the_runtime_accepts(#[case] code: &str) {
    let result = check_types_with_builtins(code);
    assert!(result.is_empty(), "the runtime accepts it: {:?}", result);
}

#[rstest]
#[case::number("foreach (x, 4): x end")]
#[case::bool("foreach (x, true): x end")]
#[case::dict(r#"foreach (x, {"a": 1}): x end"#)]
fn test_foreach_over_something_that_is_not_a_sequence_is_reported(#[case] code: &str) {
    let result = check_types_with_builtins(code);
    assert!(!result.is_empty(), "the runtime fails on {code}");
}

#[rstest]
#[case::array("foreach (x, [1, 2]): x + 1 end")]
#[case::string(r#"foreach (c, "ab"): upcase(c) end"#)]
fn test_foreach_over_a_sequence_is_not_reported(#[case] code: &str) {
    let result = check_types_with_builtins(code);
    assert!(result.is_empty(), "{:?}", result);
}

#[test]
fn test_a_comparison_gives_a_bool_before_its_operands_are_known() {
    let result = check_types_with_builtins("let v0 = abs(4) | let v1 = v0 | sort((v0 > v1))");
    assert!(!result.is_empty(), "sort of a bool must be reported");
}

#[rstest]
#[case::operand_of_a_deferred_call(r#"let d = {"a": true, "b": "x"} | d["a"] + len(d["b"])"#)]
#[case::deferred_call_as_operand(r#"let d = {"a": true, "b": "x"} | upcase(d["b"]) + d["a"]"#)]
fn test_an_operation_waiting_for_a_call_is_checked_once_it_is_known(#[case] code: &str) {
    let result = check_types_with_builtins(code);
    assert!(!result.is_empty(), "bool + number must be reported");
}

#[test]
fn test_strict_array_heterogeneous_is_an_error() {
    let mut hir = Hir::default();
    hir.add_code(None, r#"[1, "hello"]"#);
    let options = TypeCheckerOptions {
        strict_array: true,
        ..TypeCheckerOptions::default()
    };
    let found = TypeChecker::with_options(options.clone()).check_classified(&hir);
    assert!(
        found
            .iter()
            .any(|c| matches!(c.error, TypeError::HeterogeneousArray { .. })
                && c.severity(&options) == Some(mq_check::Severity::Error)),
        "{found:?}"
    );
}

#[rstest]
#[case::number_to_html("to_html(2)")]
#[case::array_to_html("to_html([1])")]
#[case::non_string_prefix(r#"starts_with(["a"], 1)"#)]
#[case::non_string_suffix(r#"ends_with(["a"], 1)"#)]
#[case::shift_right_array_number(r#"shift_right(["a"], 1)"#)]
#[case::noop_pending_complement_restores_the_source(
    r#"let u = if (true): 3 else: get({"b": "x"}, "b") | let w = u + 1 | if (!is_none(u)): keys(u) else: 0"#
)]
#[case::branch_of_a_variable_assigned_later(r#"var x = "a" | if (is_string(x)): x - 1 else: 0 | x = 2"#)]
#[case::pending_complement_keeps_a_tuple_under_an_array_guard(
    r#"let xs = [[1, "a"]] | let m = first(xs) | if (!is_none(m) && is_array(m)): keys(m) else: 0"#
)]
#[case::pending_complement_keeps_a_tuple_under_an_array_guard_reversed(
    r#"let xs = [[1, "a"]] | let m = first(xs) | if (is_array(m) && !is_none(m)): keys(m) else: 0"#
)]
#[case::pending_complement_of_a_variable_assigned_later(
    r#"let s = "A" | var m = 3 | if (!is_none(m) && is_number(m)): keys(m) else: 0 | m = downcase(s)"#
)]
#[case::pending_complement_of_a_variable_assigned_later_reversed(
    r#"let s = "A" | var m = 3 | if (is_number(m) && !is_none(m)): keys(m) else: 0 | m = downcase(s)"#
)]
#[case::pending_complement_of_a_variable_assigned_in_a_branch_before(
    r#"let s = "A" | var m = 3 | if (true): m = downcase(s) else: 0 | if (!is_none(m) && is_number(m)): keys(m) else: 0"#
)]
#[case::pending_complement_of_a_variable_assigned_later_in_a_loop(
    r#"let s = "A" | var m = downcase(s) | var i = 0 | while (i < 2): do i += 1 | let r = if (!is_none(m) && is_number(m)): keys(m) else: 0 | m = 3 | r end"#
)]
#[case::pending_complement_of_a_variable_assigned_in_the_then_arm_before_an_elif(
    r#"let s = "A" | var m = 3 | if (false): m = downcase(s) elif (!is_none(m) && is_number(m)): keys(m) else: 0"#
)]
#[case::pending_complement_of_a_variable_reassigned_in_the_branch(
    r#"let ds = [{"a": 1}] | let s = "A" | var m = 0 | m = first(ds) | if (!is_none(m)): do m = downcase(s) | keys(m) end else: 0"#
)]
#[case::pending_complement_of_a_captured_variable_assigned_before_the_call(
    r#"let s = "A" | var m = 3 | m = len(s) | def f(): if (!is_none(m) && is_string(m)): keys(m) else: 0; | m = downcase(s) | f()"#
)]
#[case::pending_complement_of_a_variable_reassigned_later_in_a_loop_in_the_branch(
    r#"let ds = [{"a": 1}] | let s = "A" | var m = 0 | m = first(ds) | if (!is_none(m)): do var i = 0 | while (i < 2): do i += 1 | let k = keys(m) | m = downcase(s) | k end end else: 0"#
)]
#[case::read_in_an_arm_exclusive_with_the_assignment_keeps_the_variable_type_in_a_loop(
    r#"var m = {"a": 1} | if (!is_dict(m)): 0 else: do var i = 0 | while (i < 2): do i += 1 | if (i == 1): m = "x" else: keys(m) end end"#
)]
#[case::pending_complement_of_a_variable_assigned_in_a_short_circuit_condition_before_an_elif(
    r#"let s = "A" | var m = downcase(s) | if (false && (m = 3)): 0 elif (!is_none(m) && is_string(m)): keys(m) else: 0"#
)]
#[case::pending_complement_of_a_captured_variable_of_a_function_called_twice(
    r#"let s = "A" | var m = 3 | m = len(s) | def f(): if (!is_none(m) && is_number(m)): m - 1 else: 0; | f() | m = downcase(s) | def g(): if (!is_none(m) && is_string(m)): keys(m) else: 0; | g() | g()"#
)]
#[case::pending_complement_of_a_captured_variable_assigned_in_the_function_after_the_guard(
    r#"let s = "A" | var m = 3 | m = downcase(s) | def f(): do let r = if (!is_none(m) && is_string(m)): keys(m) else: 0 | m = 3 | r end; | f()"#
)]
#[case::pending_complement_of_a_variable_assigned_in_an_arm_skipped_by_a_self_condition(
    r#"let s = "A" | var m = downcase(s) | false | if (self): m = len(s) elif (!is_none(m) && is_string(m)): keys(m) else: 0"#
)]
#[case::pending_complement_of_a_variable_assigned_in_an_arm_skipped_by_a_nodes_condition(
    r#"let s = "A" | var m = downcase(s) | false | if (nodes): m = len(s) elif (!is_none(m) && is_string(m)): keys(m) else: 0"#
)]
#[case::outer_narrowing_of_a_variable_reassigned_in_a_let_condition(
    r#"var m = {"a": 1} | true | if (is_dict(m)): if (let ignored = (m = "x")): keys(m) else: 0"#
)]
#[case::outer_narrowing_of_a_variable_reassigned_in_a_var_condition(
    r#"var m = {"a": 1} | true | if (is_dict(m)): if (var ignored = (m = "x")): keys(m) else: 0"#
)]
#[case::outer_narrowing_in_the_else_arm_of_an_env_condition_with_a_let_then_arm(
    r#"var m = {"a": 1} | if (!is_dict(m)): 0 else: if ($FLAG): let ignored = (m = "x") else: upcase(m)"#
)]
#[case::outer_narrowing_in_the_else_arm_of_an_env_condition_with_a_var_then_arm(
    r#"var m = {"a": 1} | if (!is_dict(m)): 0 else: if ($FLAG): var ignored = (m = "x") else: upcase(m)"#
)]
#[case::guard_after_a_while_loop_with_an_env_condition_that_assigns_in_its_body(
    r#"let s = "A" | var m = 3 | let _ = while ($FLAG): m = downcase(s); | if (!is_none(m) && is_number(m)): keys(m) else: 0"#
)]
#[case::loop_condition_narrowing_after_an_assignment_in_an_earlier_while_step(
    r#"let s = "A" | var m = 3 | while (!is_none(m) && is_number(m)): m = downcase(s) | keys(m);"#
)]
#[case::loop_condition_narrowing_after_an_assignment_in_an_earlier_until_step(
    r#"let s = "A" | var m = 3 | until (is_none(m) || !is_number(m)): m = downcase(s) | keys(m);"#
)]
#[case::assignment_between_an_inner_until_and_a_read_in_a_while_body(
    r#"let s = "A" | var m = 3 | while (true): until (is_number(m)): m = 3; | m = downcase(s) | let r = m - 1 | break: r;"#
)]
#[case::assignment_between_an_inner_while_and_a_read_in_a_while_body(
    r#"let s = "A" | var m = 3 | while (true): while (!is_number(m)): m = 3; | m = downcase(s) | let r = m - 1 | break: r;"#
)]
#[case::assignment_between_a_top_level_until_and_a_read(
    r#"let s = "A" | var m = 3 | until (is_number(m)): m = 3; | m = downcase(s) | m - 1"#
)]
#[case::assignment_in_the_read_step_after_a_top_level_until(
    r#"let s = "A" | var m = 3 | until (is_number(m)): m = 3; | let r = do m = downcase(s) | m - 1 end | r"#
)]
#[case::top_level_until_exit_narrows_to_a_string(
    r#"let s = "A" | var m = downcase(s) | m = 3 | until (is_string(m)): m = downcase(s); | m - 1"#
)]
#[case::top_level_while_exit_narrows_to_a_string(
    r#"let s = "A" | var m = downcase(s) | m = 3 | while (!is_string(m)): m = downcase(s); | m - 1"#
)]
#[case::inner_until_exit_narrows_to_a_string_after_an_earlier_write(
    r#"let s = "A" | var m = 3 | while (true): m = 3 | until (is_string(m)): m = downcase(s); | let r = m - 1 | m = 3 | break: r;"#
)]
#[case::read_after_calling_a_later_closure_that_writes_the_variable(
    r#"let s = "A" | var m = downcase(s) | until (is_number(m)): m = 3; | let reset = fn(): m = downcase(s); | reset() | m - 1"#
)]
#[case::read_after_a_later_def_that_writes_the_variable(
    r#"let s = "A" | var m = downcase(s) | until (is_number(m)): m = 3; | let r = reset() | m - 1 | def reset(): m = downcase(s);"#
)]
#[case::read_after_a_closure_stored_on_an_earlier_turn(
    r#"let s = "A" | var m = 3 | var g = fn(): 0; | var i = 0 | while (i < 2): until (is_number(m)): m = 3; | g() | let r = m - 1 | g = fn(): m = downcase(s); | i += 1;"#
)]
#[case::read_after_a_closure_stored_through_a_binding_on_an_earlier_turn(
    r#"let s = "A" | var m = 3 | var g = fn(): 0; | var i = 0 | while (i < 2): until (is_number(m)): m = 3; | g() | let r = m - 1 | let reset = fn(): m = downcase(s); | g = reset | i += 1;"#
)]
#[case::read_after_a_closure_stored_on_an_earlier_turn_of_the_declaring_loop(
    r#"let s = "A" | var g = fn(): 0; | var i = 0 | while (i < 2): var m = downcase(s) | until (is_number(m)): m = 3; | g() | let r = m - 1 | let reset = fn(): m = downcase(s); | g = reset | i += 1;"#
)]
#[case::read_after_a_closure_stored_through_an_alias_into_an_outer_binding(
    r#"let s = "A" | var g = fn(): 0; | var i = 0 | while (i < 2): var m = downcase(s) | until (is_number(m)): m = 3; | g() | let r = m - 1 | let reset = fn(): m = downcase(s); | var h = fn(): 0; | h = reset | g = h | i += 1;"#
)]
#[case::read_after_a_closure_reached_through_a_call_in_an_escaping_wrapper(
    r#"let s = "A" | var g = fn(): 0; | var i = 0 | while (i < 2): var m = downcase(s) | until (is_number(m)): m = 3; | g() | let r = m - 1 | let reset = fn(): m = downcase(s) | 0; | var h = fn(): 0; | h = reset | let relay = fn(): h(); | g = relay | i += 1;"#
)]
#[case::read_after_a_closure_stored_through_an_alias_that_holds_another_writer(
    r#"let s = "A" | var n = 0 | var g = fn(): 0; | var i = 0 | while (i < 2): var m = downcase(s) | until (is_number(m)): m = 3; | g() | let r = m - 1 | let reset = fn(): m = downcase(s) | 0; | var h = fn(): n = 1 | 0; | h = reset | g = h | i += 1;"#
)]
#[case::read_after_a_wrapper_stored_as_a_block_result(
    r#"let s = "A" | var g = fn(): 0; | var i = 0 | while (i < 2): var m = downcase(s) | until (is_number(m)): m = 3; | g() | let r = m - 1 | let reset = fn(): m = downcase(s) | 0; | var h = fn(): 0; | h = reset | g = do let relay = fn(): h(); | relay end | i += 1;"#
)]
#[case::read_after_a_wrapper_stored_as_a_block_result_before_a_binding(
    r#"let s = "A" | var g = fn(): 0; | var i = 0 | while (i < 2): var m = downcase(s) | until (is_number(m)): m = 3; | g() | let r = m - 1 | let reset = fn(): m = downcase(s) | 0; | var h = fn(): 0; | h = reset | g = do fn(): h(); | let unused = fn(): 0; end | i += 1;"#
)]
fn test_runtime_failure_is_a_type_error(#[case] code: &str) {
    assert!(
        !check_types_with_builtins(code).is_empty(),
        "expected a type error for {code}"
    );
}

#[rstest]
#[case::string_to_html(r##"to_html("# h")"##)]
#[case::node_to_html(r##"to_html(first(to_markdown("# h")))"##)]
#[case::string_array_starts_with(r#"starts_with(["a"], "a")"#)]
#[case::number_array_starts_with(r#"starts_with([1], "1")"#)]
#[case::node_array_ends_with(r##"ends_with(to_markdown("# h"), "h")"##)]
#[case::shift_left_appends(r#"shift_left(["a"], 1) | map(fn(x): to_text(x);)"#)]
#[case::shift_right_prepends(r#"shift_right(1, ["a"]) | map(fn(x): to_text(x);)"#)]
#[case::upcase_keeps_the_node(r##"upcase(first(to_markdown("# h"))) | set_check(true)"##)]
#[case::trim_keeps_the_node(r##"trim(first(to_markdown("- h"))) | set_check(true)"##)]
#[case::upcase_string(r#"upcase("a") | len()"#)]
#[case::coalesce_keeps_the_left(r#"let n = 42 ?? "fallback" | n - 1"#)]
#[case::default_that_the_body_takes(r#"def f(x, y = 1): abs(x) + y; | f(1)"#)]
#[case::parameter_that_a_type_fits(r#"def f(x): x * 1 | upcase(x); | f("a")"#)]
#[case::lambda_that_takes_the_argument(r#"def apply(f, v): f(v); | apply(fn(x): abs(x);, 1)"#)]
#[case::lambda_applied_in_a_branch(r#"def apply(f, v): if (true): f(v) else: 0; | apply(fn(x): abs(x);, "a")"#)]
#[case::lambda_without_params(r#"def apply(f, n): f(n); | apply(fn: self + 1, 5)"#)]
#[case::lambda_of_a_builtin_that_takes_the_elements(r#"def f(xs): map(xs, fn(s): abs(s);); | f([1])"#)]
#[case::lambda_of_a_builtin_over_no_elements(r#"def f(xs): map(xs, fn(s): abs(s);); | f([])"#)]
#[case::select_condition_is_not_called(r#"def f(xs): select(xs, fn(x): abs(x);); | f(["a"])"#)]
#[case::lambda_over_the_result_of_a_map_that_takes_it(
    r#"def f(xs): xs | map(fn(s): to_string(s);) | map(fn(t): upcase(t);); | f([1])"#
)]
#[case::call_that_the_body_takes(r#"def f(x): abs(x); | f(1)"#)]
#[case::body_that_tests_the_type(r#"def f(x): if (is_string(x)): upcase(x) else: abs(x); | [f("a"), f(1)]"#)]
#[case::body_that_catches_the_failure(r#"def f(x): try: abs(x) catch: 0; | f("a")"#)]
#[case::parameter_that_is_assigned(r#"def f(x): var y = x | y = 1 | abs(y); | f("a")"#)]
#[case::pipe_into_a_call_that_takes_it(r#"def f(x): x | upcase(); | "a" | f()"#)]
#[case::guard_after_an_assignment_in_a_while_body_with_an_env_condition(
    r#"let s = "A" | var m = 3 | while ($FLAG): m = downcase(s) | if (!is_none(m) && is_number(m)): keys(m) else: 0;"#
)]
#[case::guard_after_an_assignment_in_an_until_body_with_an_env_condition(
    r#"let s = "A" | var m = 3 | until ($FLAG): m = downcase(s) | if (!is_none(m) && is_number(m)): keys(m) else: 0;"#
)]
#[case::guard_after_an_assignment_in_a_while_body_reads_the_assigned_value(
    r#"let s = "A" | var m = 3 | while (!is_none(m) && is_number(m)): m = downcase(s) | if (!is_none(m) && is_number(m)): keys(m) else: 0;"#
)]
#[case::loop_condition_narrowing_before_an_assignment_in_a_later_while_step(
    r#"let s = "A" | var m = 3 | while (!is_none(m) && is_number(m)): let k = m - 1 | m = downcase(s) | k;"#
)]
#[case::inner_until_exit_narrowing_after_a_write_before_the_inner_loop(
    r#"let s = "A" | var m = 3 | while (true): m = downcase(s) | until (is_number(m)): m = 3; | let r = m - 1 | m = downcase(s) | break: r;"#
)]
#[case::inner_until_exit_narrowing_after_a_write_in_its_body(
    r#"let s = "A" | var m = 3 | while (true): until (is_number(m)): m = 3; | let r = m - 1 | m = downcase(s) | break: r;"#
)]
#[case::inner_while_exit_narrowing_after_a_write_before_the_inner_loop(
    r#"let s = "A" | var m = 3 | while (true): m = downcase(s) | while (!is_number(m)): m = 3; | let r = m - 1 | m = downcase(s) | break: r;"#
)]
#[case::inner_until_exit_narrowing_in_an_outer_until_body(
    r#"let s = "A" | var m = 3 | var i = 0 | until (i > 2): m = downcase(s) | until (is_number(m)): m = 3; | let r = m - 1 | m = downcase(s) | i = i + r;"#
)]
#[case::inner_until_exit_narrowing_under_an_outer_loop_guard(
    r#"let s = "A" | var m = 3 | while (!is_none(m)): m = downcase(s) | until (is_number(m)): m = 3; | let r = m - 1 | m = downcase(s) | break: r;"#
)]
#[case::top_level_until_exit_narrowing_with_a_later_write(
    r#"let s = "A" | var m = downcase(s) | until (is_number(m)): m = 3; | let r = m - 1 | m = downcase(s) | r"#
)]
#[case::top_level_until_exit_narrowing_after_a_write_before_the_loop(
    r#"let s = "A" | var m = 3 | m = downcase(s) | until (is_number(m)): m = 3; | let r = m - 1 | m = downcase(s) | r"#
)]
#[case::top_level_while_exit_narrowing_with_a_later_write(
    r#"let s = "A" | var m = downcase(s) | while (!is_number(m)): m = 3; | let r = m - 1 | m = downcase(s) | r"#
)]
#[case::top_level_until_exit_narrowing_after_an_unrelated_write(
    r#"let s = "A" | var m = downcase(s) | var n = 0 | until (is_number(m)): m = 3; | n = 1 | let r = m - 1 | m = downcase(s) | r + n"#
)]
#[case::top_level_until_exit_narrowing_skips_a_later_function(
    r#"let s = "A" | var m = downcase(s) | until (is_number(m)): m = 3; | def f(): upcase(m); | m = "x" | f()"#
)]
#[case::inner_until_exit_narrowing_skips_a_later_function(
    r#"let s = "A" | var m = downcase(s) | while (true): until (is_number(m)): m = 3; | def f(): upcase(m); | m = "x" | break: f();"#
)]
#[case::top_level_until_left_by_break_has_no_exit_narrowing(
    r#"let s = "A" | var m = downcase(s) | until (is_number(m)): break; | upcase(m)"#
)]
#[case::inner_until_left_by_break_has_no_exit_narrowing(
    r#"let s = "A" | var m = downcase(s) | while (true): until (is_number(m)): break; | break: upcase(m);"#
)]
#[case::break_of_a_loop_in_the_body_keeps_the_exit_narrowing(
    r#"let s = "A" | var m = downcase(s) | until (is_number(m)): m = 3 | loop: break;; | let r = m - 1 | m = downcase(s) | r"#
)]
#[case::second_top_level_until_exit_narrowing(
    r#"let s = "A" | var m = downcase(s) | until (is_number(m)): m = 3; | m = downcase(s) | until (is_number(m)): m = 4; | let r = m - 1 | m = downcase(s) | r"#
)]
#[case::later_loop_read_after_a_write_on_an_earlier_turn(
    r#"let s = "A" | var m = downcase(s) | until (is_number(m)): m = 3; | var i = 0 | while (i < 2): i += 1 | if (i == 2): upcase(m) else: "" | m = downcase(s);"#
)]
#[case::read_after_calling_a_closure_that_writes_the_variable(
    r#"let s = "A" | var m = downcase(s) | let reset = fn(): m = downcase(s); | until (is_number(m)): m = 3; | reset() | let r = upcase(m) | m = downcase(s) | r"#
)]
#[case::break_in_an_inner_while_condition_leaves_the_outer_until(
    r#"let s = "A" | var m = downcase(s) | until (is_number(m)): while (if (true): break else: false): 0;; | upcase(m)"#
)]
#[case::break_in_an_inner_foreach_iterable_leaves_the_outer_until(
    r#"let s = "A" | var m = downcase(s) | until (is_number(m)): foreach (x, if (true): break else: [1]): x;; | upcase(m)"#
)]
#[case::read_before_creating_a_closure_that_writes_the_variable(
    r#"let s = "A" | var m = downcase(s) | until (is_number(m)): m = 3; | let r = m - 1 | let reset = fn(): m = downcase(s); | reset() | r"#
)]
#[case::read_before_creating_a_closure_that_is_called_through_a_later_alias(
    r#"let s = "A" | var m = downcase(s) | until (is_number(m)): m = 3; | let r = m - 1 | let reset = fn(): m = downcase(s); | let alias = reset | alias() | r"#
)]
#[case::read_in_a_loop_body_before_a_closure_aliased_in_a_loop_owning_the_variable(
    r#"let s = "A" | var i = 0 | while (i < 2): var m = downcase(s) | until (is_number(m)): m = 3; | let r = m - 1 | let reset = fn(): m = downcase(s); | let alias = reset | alias() | i += r;"#
)]
#[case::read_in_a_loop_before_creating_a_bound_closure_that_is_only_called(
    r#"let s = "A" | var m = 3 | var i = 0 | while (i < 2): until (is_number(m)): m = 3; | let r = m - 1 | let reset = fn(): m = downcase(s); | reset() | i += r;"#
)]
#[case::read_after_a_closure_stored_on_an_earlier_call_of_the_declaring_function(
    r#"let s = "A" | var g = fn(): 0; | def f(): var m = downcase(s) | until (is_number(m)): m = 3; | g() | let r = m - 1 | let reset = fn(): m = downcase(s); | g = reset | r; | f() | f()"#
)]
#[case::read_after_a_closure_stored_into_a_binding_declared_each_turn(
    r#"let s = "A" | var i = 0 | while (i < 2): var g = fn(): 0; | var m = downcase(s) | until (is_number(m)): m = 3; | g() | let r = m - 1 | let reset = fn(): m = downcase(s); | g = reset | i += r;"#
)]
#[case::read_before_a_closure_reached_through_a_wrapper_called_only_in_its_turn(
    r#"let s = "A" | var i = 0 | while (i < 2): var m = downcase(s) | until (is_number(m)): m = 3; | let r = m - 1 | let reset = fn(): m = downcase(s) | 0; | var h = fn(): 0; | h = reset | let relay = fn(): h(); | relay() | i += r;"#
)]
#[case::read_before_a_wrapper_called_in_a_block_whose_number_is_stored(
    r#"let s = "A" | var result = 0 | var i = 0 | while (i < 2): var m = downcase(s) | until (is_number(m)): m = 3; | let r = m - 1 | let reset = fn(): m = downcase(s) | 0; | var h = fn(): 0; | h = reset | result = do let relay = fn(): h(); | relay() | 0 end | i += r;"#
)]
#[case::read_before_an_alias_copied_out_ahead_of_its_reassignment(
    r#"let s = "A" | var n = 0 | var g = fn(): 0; | var i = 0 | while (i < 2): var m = downcase(s) | until (is_number(m)): m = 3; | g() | let r = m - 1 | let reset = fn(): m = downcase(s) | 0; | var h = fn(): n = 1 | 0; | g = h | h = reset | i += r;"#
)]
fn test_valid_code_has_no_type_error(#[case] code: &str) {
    let found = check_types_with_builtins(code);
    assert!(
        found.iter().all(TypeError::is_advisory),
        "unexpected type error for {code}: {found:?}"
    );
}

#[rstest]
#[case::first("first([1, 2]) | add(1)")]
#[case::last("last([1, 2]) | add(1)")]
#[case::get("get([1, 2], 0) | add(1)")]
fn test_array_element_access_may_be_none(#[case] code: &str) {
    assert!(
        !check_types_with_builtins(code).is_empty(),
        "an array element can be none, so `{code}` must be rejected"
    );
}

#[rstest]
#[case::first_narrowed("let n = first([1, 2]) | if (is_none(n)): 0 else: n + 1")]
#[case::last_narrowed("let n = last([1, 2]) | if (is_none(n)): 0 else: n + 1")]
#[case::get_narrowed("let n = get([1, 2], 0) | if (is_none(n)): 0 else: n + 1")]
#[case::default("first([1, 2]) | default(0) | add(1)")]
fn test_array_element_access_none_can_be_handled(#[case] code: &str) {
    let result = check_types_with_builtins(code);
    assert!(result.is_empty(), "`{code}` must type check: {result:?}");
}

#[rstest]
#[case::root_call(r#"abs("a")"#, "`abs` cannot be applied to (string)")]
#[case::extra_argument(r#"abs("a", 1)"#, "`abs` cannot be applied to (string, number)")]
#[case::piped(r#""a" | abs()"#, "`abs` cannot be applied to (string)")]
fn test_no_overload_message_leaves_out_the_unknown_query_input(#[case] code: &str, #[case] expected: &str) {
    let errors = check_types_with_builtins(code);
    assert_eq!(
        errors.first().map(ToString::to_string).as_deref(),
        Some(expected),
        "{errors:?}"
    );
}

#[rstest]
#[case::min("min([1, 2])", "min_by")]
#[case::max("max([1, 2])", "max_by")]
fn test_min_max_of_a_single_array_points_to_by_variant(#[case] code: &str, #[case] by: &str) {
    let errors = check_types_with_builtins(code);
    let hint = errors.first().and_then(|e| e.hint()).unwrap_or_default();
    assert!(hint.contains(by), "{errors:?}");
}

#[rstest]
#[case::known_reference(r#"var x = "a" | let y = 1 | x = y | x | abs()"#, true)]
#[case::known_reference_old_type_gone(r#"var x = "a" | let y = 1 | x = y | x | upcase()"#, false)]
#[case::unknown_parameter_keeps_previous_type(r#"def f(p): var x = "a" | x = p | x | upcase();"#, true)]
fn test_assigning_a_reference_replaces_the_variable_type(#[case] code: &str, #[case] ok: bool) {
    let errors = check_types_with_builtins(code);
    assert_eq!(errors.is_empty(), ok, "`{code}`: {errors:?}");
}

#[test]
fn test_no_overload_message_keeps_an_explicit_dynamic_argument() {
    let errors = check_types_with_builtins("def f(): abs(next(), 1);");
    assert_eq!(
        errors.first().map(ToString::to_string).as_deref(),
        Some("`abs` cannot be applied to (dynamic(), number)"),
        "{errors:?}"
    );
}

#[rstest]
#[case::call_number("let x = 1 | x(2)", false)]
#[case::call_number_no_arguments("let x = 1 | do x() end", false)]
#[case::call_string("let s = \"a\" | s(1)", false)]
#[case::call_lambda("let f = fn(a): a; | f(1)", true)]
#[case::call_parameter("def g(a): a(1); | g(fn(x): x)", true)]
#[case::keys_dict("keys({\"a\": 1})", true)]
#[case::keys_none("keys(None)", true)]
#[case::keys_array("keys([1])", false)]
#[case::keys_number("keys(1)", false)]
#[case::range_number("range(3)", true)]
#[case::range_strings("range(\"a\", \"c\")", true)]
#[case::range_string_piped_two_args("\"c\" | range(\"a\", \"e\")", true)]
#[case::range_one_string("range(\"a\")", false)]
fn test_non_callable_keys_and_range(#[case] code: &str, #[case] should_succeed: bool) {
    let result = check_types_with_builtins(code);
    assert_eq!(result.is_empty(), should_succeed, "{code}: {result:?}");
}

const DIV: &str = r#"def div(a, b): if (b == 0): {ok: false, error: "zero"} else: {ok: true, value: a / b} end"#;
const KINDS: &str = r#"def pick(b): if (b): {kind: "a", x: 1} else: {kind: "b", y: "s"} end"#;

fn with_div(body: &str) -> String {
    format!("{DIV} | let r = div(4, 2) | {body}")
}

fn with_kinds(body: &str) -> String {
    format!("{KINDS} | let r = pick(true) | {body}")
}

#[rstest]
#[case::truthy_tag(with_div(r#"if (r["ok"]): r["value"] + 1 else: r["error"] + "x""#), true)]
#[case::negated_tag(with_div(r#"if (!r["ok"]): r["error"] + "x" else: r["value"] + 1"#), true)]
#[case::equals_literal(with_div(r#"if (r["ok"] == true): r["value"] + 1 else: r["error"] + "x""#), true)]
#[case::not_equals_literal(with_div(r#"if (r["ok"] != true): r["error"] + "x" else: r["value"] + 1"#), true)]
#[case::and_condition(with_div(r#"if (r["ok"] && r["value"] > 0): r["value"] + 1 else: 0"#), true)]
#[case::string_tag(with_kinds(r#"if (r["kind"] == "a"): r["x"] + 1 else: r["y"] + "s""#), true)]
#[case::elif_string_tag(
    with_kinds(r#"if (r["kind"] == "a"): r["x"] + 1 elif (r["kind"] == "b"): r["y"] + "s" else: 0"#),
    true
)]
#[case::wrong_type_in_ok_branch(with_div(r#"if (r["ok"]): r["value"] - "s" else: 0"#), false)]
#[case::wrong_type_in_error_branch(with_div(r#"if (r["ok"]): 0 else: r["error"] - 1"#), false)]
#[case::wrong_type_string_tag(with_kinds(r#"if (r["kind"] == "b"): r["y"] - 1 else: 0"#), false)]
fn test_tag_test_selects_the_member_of_a_union_of_records(#[case] code: String, #[case] ok: bool) {
    let errors = check_types_with_builtins(&code);
    assert_eq!(errors.is_empty(), ok, "`{code}`: {errors:?}");
}

#[rstest]
#[case::widened_assignment(r#"var r = {ok: true} | r["ok"] = false | r["ok"]"#)]
#[case::compared_with_other_literal(r#"let r = {ok: true} | if (r["ok"] == false): 1 else: 2"#)]
#[case::passed_as_bool(r#"def f(b): if (b): 1 else: 2; | f({ok: true}["ok"])"#)]
#[case::joined_in_array(r#"[{ok: true, v: 1}, {ok: false, v: 2}] | map(fn(r): r["ok"];)"#)]
fn test_literal_tags_do_not_reject_valid_code(#[case] code: &str) {
    let errors = check_types_with_builtins(code);
    assert!(errors.is_empty(), "`{code}`: {errors:?}");
}

#[rstest]
#[case::predicate_on_tag(
    with_div(r#"def is_ok(x): x["ok"]; | if (is_ok(r)): r["value"] + 1 else: r["error"] + "x""#),
    true
)]
#[case::negated_predicate(
    with_div(r#"def is_err(x): x["ok"] == false; | if (is_err(r)): r["error"] + "x" else: r["value"] + 1"#),
    true
)]
#[case::predicate_through_predicate(
    with_div(
        r#"def is_ok(x): x["ok"]; | def good(x): is_ok(x); | if (good(r)): r["value"] + 1 else: r["error"] + "x""#
    ),
    true
)]
#[case::predicate_still_checks_branch(
    with_div(r#"def is_ok(x): x["ok"]; | if (is_ok(r)): r["value"] - "s" else: 0"#),
    false
)]
#[case::recursive_predicate_terminates(
    with_div(r#"def loop_a(x): loop_b(x); | def loop_b(x): loop_a(x); | if (loop_a(r)): 1 else: 2"#),
    true
)]
fn test_user_predicate_tests_a_tag(#[case] code: String, #[case] ok: bool) {
    let errors = check_types_with_builtins(&code);
    assert_eq!(errors.is_empty(), ok, "`{code}`: {errors:?}");
}

#[rstest]
#[case::wrong_field_type(r#"def val(r): r["value"] - 1; | val({value: "s"})"#, false)]
#[case::second_call_wrong(r#"def f(r): r["a"] - 1; | f({a: 1}) | f({a: "x"})"#, false)]
#[case::symbol_key(r#"def val(r): r[:value] - 1; | val({value: "s"})"#, false)]
#[case::right_field_type(r#"def val(r): r["value"] - 1; | val({value: 2})"#, true)]
#[case::field_added_later(r#"def val(r): r["value"] - 1; | var d = {} | d["value"] = 2 | val(d)"#, true)]
#[case::field_written_in_body(r#"def val(r): r["value"] = 1 | r["value"] - 1; | val({value: "s"})"#, true)]
#[case::guarded_read(
    r#"def val(r): if (is_string(r["value"])): 0 else: r["value"] - 1; | val({value: "s"})"#,
    true
)]
fn test_call_checks_a_record_argument_against_the_fields_the_body_reads(#[case] code: &str, #[case] ok: bool) {
    let errors = check_types_with_builtins(code);
    assert_eq!(errors.is_empty(), ok, "`{code}`: {errors:?}");
}

const UNWRAP: &str = r#"def unwrap(r): if (r["ok"]): r["value"] - 1 else: r["error"] - 1 end"#;
const KIND_OF: &str = r#"def k(r): if (r["kind"] == "a"): r["x"] - 1 elif (r["kind"] == "b"): r["y"] - 1 else: 0 end"#;

#[rstest]
#[case::ok_branch_wrong(format!(r#"{UNWRAP} | unwrap({{ok: true, value: "s"}})"#), false)]
#[case::error_branch_wrong(format!(r#"{UNWRAP} | unwrap({{ok: false, error: "e"}})"#), false)]
#[case::ok_branch_right(format!("{UNWRAP} | unwrap({{ok: true, value: 2}})"), true)]
#[case::error_branch_right(format!("{UNWRAP} | unwrap({{ok: false, error: 3}})"), true)]
#[case::other_branch_is_not_run(format!(r#"{UNWRAP} | unwrap({{ok: true, value: 2, error: "e"}})"#), true)]
#[case::elif_branch_wrong(format!(r#"{KIND_OF} | k({{kind: "b", y: "s"}})"#), false)]
#[case::elif_branch_right(format!(r#"{KIND_OF} | k({{kind: "b", y: 1}})"#), true)]
#[case::else_branch(format!(r#"{KIND_OF} | k({{kind: "c"}})"#), true)]
#[case::undecided_tag_is_skipped(format!(r#"{UNWRAP} | def f(x): unwrap({{ok: x, value: "s"}}); | f(true)"#), true)]
fn test_call_runs_the_branch_a_record_tag_selects(#[case] code: String, #[case] ok: bool) {
    let errors = check_types_with_builtins(&code);
    assert_eq!(errors.is_empty(), ok, "`{code}`: {errors:?}");
}

#[rstest]
#[case::missing_field_in_literal(r#"def val(r): r["value"] - 1; | val({other: 2})"#, false)]
#[case::missing_field_of_empty_literal(r#"def val(r): r["value"] - 1; | val({})"#, false)]
#[case::field_present(r#"def val(r): r["value"] - 1; | val({value: 2, other: 1})"#, true)]
#[case::missing_field_in_variable(r#"def val(r): r["value"] - 1; | let d = {other: 2} | val(d)"#, true)]
#[case::missing_field_with_default(r#"def val(r): (r["value"] ?? 0) - 1; | val({other: 2})"#, true)]
#[case::missing_tag_selects_else(format!(r#"{UNWRAP} | unwrap({{error: 3}})"#), true)]
#[case::missing_tag_else_branch_checked(format!(r#"{UNWRAP} | unwrap({{error: "e"}})"#), false)]
fn test_call_with_a_record_literal_lacking_a_field_the_body_reads(#[case] code: impl AsRef<str>, #[case] ok: bool) {
    let code = code.as_ref();
    let errors = check_types_with_builtins(code);
    assert_eq!(errors.is_empty(), ok, "`{code}`: {errors:?}");
}

#[rstest]
#[case::nested_field(r#"let r = {a: {n: 1}} | r["a"]["n"] + 1"#, true)]
#[case::three_levels(r#"let r = {a: {b: {c: 1}}} | r["a"]["b"]["c"] + 1"#, true)]
#[case::string_leaf(r#"let r = {a: {s: "x"}} | upcase(r["a"]["s"])"#, true)]
#[case::through_union(
    r#"def mk(b): if (b): {inner: {n: 1}} else: {inner: {n: 2}}; | mk(true)["inner"]["n"] + 1"#,
    true
)]
#[case::index_after_key(r#"let r = {a: [1, 2]} | r["a"][0] + 1"#, true)]
#[case::wrong_leaf_type(r#"let r = {a: {n: "s"}} | r["a"]["n"] - 1"#, false)]
#[case::wrong_leaf_type_deep(r#"let r = {a: {b: {c: "s"}}} | r["a"]["b"]["c"] - 1"#, false)]
#[case::missing_first_key(r#"let r = {a: {n: 1}} | r["z"]["n"]"#, false)]
fn test_chained_key_access_reads_the_field_of_each_step(#[case] code: &str, #[case] ok: bool) {
    let errors = check_types_with_builtins(code);
    assert_eq!(errors.is_empty(), ok, "`{code}`: {errors:?}");
}

#[rstest]
#[case::dict_entries_as_pairs(r#"filter({"a": 4, "b": 1}, fn(kv): kv[1] > 1;)"#, true)]
#[case::dict_with_mixed_values(r#"filter({"a": 4, "b": "bc"}, fn(kv): true;)"#, true)]
#[case::dict_variable_then_keys(r#"let d = {"a": 4, "b": 1} | filter(d, fn(kv): kv[1] > 1;) | keys()"#, true)]
#[case::dict_wrong_use_of_value(r#"let d = {"a": 4} | filter(d, fn(kv): kv[1] - "s";)"#, false)]
#[case::dict_callback_with_two_parameters(r#"filter({"a": 4}, fn(k, v): v > 1;)"#, false)]
fn test_filter_over_a_dict_gives_each_entry_as_a_pair(#[case] code: &str, #[case] ok: bool) {
    let errors = check_types_with_builtins(code);
    assert_eq!(errors.is_empty(), ok, "`{code}`: {errors:?}");
}

#[rstest]
#[case::string_else(r#"def f(x): if (is_string(x)): upcase(x) else: x + 1; | f(true)"#, false)]
#[case::string_else_number_ok(r#"def f(x): if (is_string(x)): upcase(x) else: x + 1; | f(len("a"))"#, true)]
#[case::string_then(r#"def f(x): if (is_string(x)): x - 1 else: x; | f("a")"#, false)]
#[case::string_guarded_branch_skipped(r#"def f(x): if (is_string(x)): upcase(x) else: x + 1; | f("a")"#, true)]
#[case::string_negated(r#"def f(x): if (!is_string(x)): x + 1 else: upcase(x); | f(true)"#, false)]
#[case::guard_on_field_not_param(r#"def f(r): if (is_none(r["v"])): 0 else: r["v"] + 1; | f({v: 1})"#, true)]
#[case::number_else(r#"def f(x): if (is_number(x)): x + 1 else: upcase(x); | f(true)"#, false)]
#[case::number_ok(r#"def f(x): if (is_number(x)): x + 1 else: upcase(x); | f(1)"#, true)]
#[case::bool_else(r#"def f(x): if (is_bool(x)): 1 else: x - 1; | f("a")"#, false)]
#[case::bool_ok(r#"def f(x): if (is_bool(x)): 1 else: x - 1; | f(false)"#, true)]
#[case::none_else(r#"def f(x): if (is_none(x)): 0 else: x - 1; | f("a")"#, false)]
#[case::none_ok(r#"def f(x): if (is_none(x)): 0 else: x - 1; | f(none)"#, true)]
#[case::array_else(r#"def f(x): if (is_array(x)): len(x) else: x - 1; | f("a")"#, false)]
#[case::array_ok(r#"def f(x): if (is_array(x)): len(x) else: x - 1; | f([1])"#, true)]
#[case::dict_else(r#"def f(x): if (is_dict(x)): 0 else: x - 1; | f("a")"#, false)]
#[case::dict_ok(r#"def f(x): if (is_dict(x)): 0 else: x - 1; | f({"a": 1})"#, true)]
#[case::bytes_else(r#"def f(x): if (is_bytes(x)): 0 else: x - 1; | f("a")"#, false)]
#[case::bytes_ok(r#"def f(x): if (is_bytes(x)): 0 else: x - 1; | f(to_bytes("a"))"#, true)]
#[case::bool_literal_arg(r#"def f(x): if (is_bool(x)): 1 else: x - 1; | f(true)"#, true)]
#[case::then_branch_array(r#"def f(x): if (is_array(x)): x - 1 else: 0; | f([1])"#, false)]
#[case::then_branch_dict(r#"def f(x): if (is_dict(x)): x - 1 else: 0; | f({"a": 1})"#, false)]
#[case::then_branch_none(r#"def f(x): if (is_none(x)): x - 1 else: 0; | f(none)"#, false)]
#[case::elif_reached(
    r#"def f(x): if (is_string(x)): 0 elif (is_number(x)): 1 else: x - 1; | f(true)"#,
    false
)]
#[case::elif_ok(r#"def f(x): if (is_string(x)): 0 elif (is_number(x)): 1 else: x - 1; | f(1)"#, true)]
#[case::or_guard(r#"def f(x): if (is_string(x) || is_number(x)): 0 else: x - 1; | f(true)"#, false)]
#[case::unknown_arg_not_decided(r#"def f(x): if (is_string(x)): 0 else: x + 1; | f(first([1]))"#, true)]
fn test_each_type_guard_selects_the_branch_run_by_a_call(#[case] code: &str, #[case] ok: bool) {
    let errors = check_types_with_builtins(code);
    assert_eq!(errors.is_empty(), ok, "`{code}`: {errors:?}");
}

#[rstest]
#[case::assign_a_byte(r#"var b = to_bytes("ab") | b[0] = 9 | b"#, true)]
#[case::set_a_byte(r#"set(to_bytes("ab"), 0, 9) | len(self)"#, true)]
#[case::repeat_bytes(r#"to_bytes([0]) * 4 | len(self)"#, true)]
#[case::repeat_bytes_number_first(r#"4 * to_bytes([0]) | len(self)"#, true)]
#[case::assigned_bytes_stay_bytes(r#"var b = to_bytes("ab") | b[0] = 9 | to_hex(b)"#, true)]
#[case::bytes_index_gives_a_number(r#"to_bytes("ab")[0] + 1"#, true)]
fn test_bytes_assignment_and_repeat_types(#[case] code: &str, #[case] ok: bool) {
    let errors = check_types_with_builtins(code);
    assert_eq!(errors.is_empty(), ok, "`{code}`: {errors:?}");
}

#[test]
fn test_strict_array_rejects_a_string_assigned_to_a_byte() {
    let errors = check_types_strict_array(r#"var b = to_bytes("ab") | b[0] = "x" | b"#);
    assert!(!errors.is_empty());
    assert!(check_types_strict_array(r#"var b = to_bytes("ab") | b[0] = 9 | b"#).is_empty());
}

#[test]
fn test_join_bytes_with_bytes_separator() {
    let code = r#"join([to_bytes("a"), to_bytes("b")], to_bytes("-")) | to_hex()"#;
    assert!(check_types_with_builtins(code).is_empty());
}

#[test]
fn test_join_bytes_returns_bytes() {
    let code = r#"join([to_bytes("a")], to_bytes("-")) + "x""#;
    assert!(!check_types_with_builtins(code).is_empty());
}

#[rstest]
#[case::mixed_unions(
    r#"let a = if (true): 1 else: "a"; | let b = if (false): 2 else: "b"; | a + b"#,
    true
)]
#[case::same_kind_unions(
    r#"let a = if (true): 1 else: 2; | let b = if (false): 3 else: none; | a + b"#,
    false
)]
#[case::none_array_right("let xs = [1] + none | len(xs)", false)]
#[case::none_array_left("let xs = none + [1] | len(xs)", false)]
#[case::none_array_right_element("let xs = [1] + none | xs[0] + 1", false)]
#[case::none_array_left_element("let xs = none + [1] | xs[0] + 1", false)]
#[case::same_binding_doubled(r#"let x = if (true): 1 else: "a"; | x + x"#, false)]
#[case::independent_same_type(r#"let a = if (true): 1 else: "a"; | let b = if (true): 1 else: "a"; | a + b"#, true)]
#[case::field_pair_mixed(
    r#"let r = {"depth": if (true): 1 else: "a", "value": if (false): 1 else: "a"}; | r.depth + r.value"#,
    true
)]
#[case::aliased_selector_distinct_keys(
    r#"let r = {"children": if (true): 1 else: "a", "cn": if (false): 1 else: "a"}; | r.children + r.cn"#,
    true
)]
#[case::same_field_doubled(r#"let r = {"value": if (true): 1 else: "a"}; | r.value + r.value"#, false)]
#[case::indexed_add_piped_operand(r#"let i = 0 | let xs = if (true): [1] else: "a"; | xs | add(i)[i]"#, true)]
#[case::doubled_array_elem(
    r#"let x = if (true): ["a"] else: to_bytes("b"); | let y = x + x | to_bytes(y)"#,
    true
)]
fn test_add_operand_pairs(#[case] code: &str, #[case] has_error: bool) {
    let result = check_types_with_builtins(code);
    assert_eq!(!result.is_empty(), has_error, "{code}: {result:?}");
}

// Bindings and assignments pass their input on, `.` counts as an argument, and calls nested in
// strings and qualified calls may still take the piped input.
#[rstest]
#[case::let_(r#"{"a": "x"} | let t = 1 | get("a")"#, true)]
#[case::let_in_block(r#"do {"a": "x"} | let t = 1 | get("a") end"#, true)]
#[case::var(r#""a" | var t = 1 | upcase()"#, true)]
#[case::assign(r#""a" | var t = 1 | t = 2 | upcase()"#, true)]
#[case::as_(r#""a" | 1 as t | upcase()"#, true)]
#[case::array_pattern(r#""a" | let [t] = [1] | upcase()"#, true)]
#[case::dict_pattern(r#""a" | let {t} = {"t": 1} | upcase()"#, true)]
#[case::first_stage("let t = 1 | upcase()", true)]
#[case::first_stage_of_function("def f(): let t = 1 | upcase(); | f()", true)]
#[case::last_stage_of_function(r#"def f(): "a" | let t = 1; | f() | upcase()"#, true)]
#[case::array_input("[1] | let t = \"a\" | first() | abs()", true)]
#[case::let_mismatch(r#""a" | let t = 1 | abs()"#, false)]
#[case::as_mismatch(r#""a" | 1 as t | abs()"#, false)]
#[case::assign_mismatch(r#""a" | var t = 1 | t = 2 | abs()"#, false)]
#[case::self_with_optional_argument(r#"embed_images(., ".")"#, true)]
#[case::self_as_last_argument(r#""a" | get({"a": 1}, .)"#, true)]
#[case::self_mismatch(r#""a" | abs(.)"#, false)]
#[case::self_in_user_call(r#"1 | def f(x, y): x + y; | f(., 2)"#, true)]
#[case::qualified_call_argument(r#"module m: def f(x): x; end | m::f(get("a"))"#, true)]
#[case::interpolation(r#"s"${"a" | upcase()}""#, true)]
#[case::array_element(r#""a" | [len(), upcase()]"#, true)]
#[case::dict_value(r#""a" | {"n": len(), s: upcase()}"#, true)]
#[case::bound_array_element(r#""a" | let x = [len()] | x"#, true)]
#[case::array_element_mismatch(r#"[abs("a")]"#, false)]
#[case::interpolation_mismatch(r#"s"${abs("a")}""#, false)]
fn test_piped_input_reaches_later_stages(#[case] code: &str, #[case] is_valid: bool) {
    let errors = check_types_with_builtins(code);
    assert_eq!(errors.is_empty(), is_valid, "{code}: {errors:?}");
}

#[rstest]
#[case::floor_div_assign("var x = 17 | x //= 5 | x + 1", true)]
#[case::floor_div_assign_mismatch("var x = 17 | x //= true", false)]
#[case::shift_string(r#"upcase("hello" << 2)"#, true)]
#[case::shift_array(r#"[1] << "a""#, true)]
#[case::shift_prepends("1 >> [2]", true)]
#[case::shift_mismatch(r#""a" << "b""#, false)]
#[case::first_byte(r#"first(to_bytes("ab")) == 97"#, true)]
#[case::last_byte_is_a_number(r#"upcase(last(to_bytes("ab")))"#, false)]
#[case::string_range(r#"map("a".."e", fn(c): upcase(c);)"#, true)]
#[case::range_mismatch(r#"1.."a""#, false)]
#[case::catch_value(r#"try: error({"code": 404}) catch(e): e["value"]["code"]"#, true)]
#[case::catch_unknown_field(r#"try: error("x") catch(e): e["code"]"#, false)]
#[case::callback_default(r#"[1] | map(fn(x, p="a"): p + to_text(x))"#, true)]
#[case::callback_default_by_name("let f = fn(x, y=2): x + y; | map([1], f)", true)]
#[case::callback_def_default("def f(x, y=2): x + y; | map([1], f)", true)]
#[case::callback_variadic("map([1], fn(x, *r): x)", true)]
#[case::callback_default_mismatch(r#"map(["a"], fn(x, y=2): abs(x))"#, false)]
#[case::callback_missing_parameter("map([1], fn(x, y): x + y)", false)]
#[case::bound_builtin(r#"1 | let f = upcase | f("a")"#, true)]
#[case::bound_builtin_overloads(r#"let f = len | [f([1]), f("a")]"#, true)]
#[case::bound_next("def g(): yield: 1; | let advance = next | advance(g())", true)]
fn test_signatures_match_the_runtime(#[case] code: &str, #[case] is_valid: bool) {
    let errors = check_types_with_builtins(code);
    assert_eq!(errors.is_empty(), is_valid, "{code}: {errors:?}");
}

#[test]
fn test_shift_of_nullable_warns_about_none_only() {
    let errors = check_types_with_builtins(r##"let md = first(to_markdown("# a")) | md >> 1"##);
    assert!(
        matches!(errors[..], [TypeError::NullablePropagation { .. }]),
        "{errors:?}"
    );
}
