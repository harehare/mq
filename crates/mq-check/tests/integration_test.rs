//! Integration tests for the type checker

use mq_check::{TypeChecker, TypeError};
use mq_hir::Hir;
use rstest::rstest;

/// Helper function to create HIR from code
fn create_hir(code: &str) -> Hir {
    let mut hir = Hir::default();
    // Disable builtins before adding code to avoid type checking builtin functions
    hir.builtin.disabled = true;
    hir.add_code(None, code);
    hir
}

/// Helper function to run type checker - returns errors as Vec
fn check_types(code: &str) -> Vec<TypeError> {
    let hir = create_hir(code);
    let mut checker = TypeChecker::new();
    checker.check(&hir)
}

#[test]
fn test_literal_types() {
    // Numbers
    assert!(check_types("42").is_empty());
    assert!(check_types("3.14").is_empty());

    // Strings
    assert!(check_types(r#""hello""#).is_empty());

    // Booleans
    assert!(check_types("true").is_empty());
    assert!(check_types("false").is_empty());

    // None
    assert!(check_types("none").is_empty());
}

#[test]
fn test_variable_definitions() {
    assert!(check_types("let x = 42;").is_empty());
    assert!(check_types(r#"let name = "Alice";"#).is_empty());
    assert!(check_types("let flag = true;").is_empty());
}

#[test]
fn test_simple_functions() {
    // Identity function
    assert!(check_types("def identity(x): x;").is_empty());

    // Constant function
    assert!(check_types("def const(x, y): x;").is_empty());

    // Simple arithmetic
    assert!(check_types("def add(x, y): x + y;").is_empty());
}

#[test]
fn test_function_calls() {
    assert!(check_types("def identity(x): x;\n| identity(42)").is_empty());
    assert!(check_types("def add(x, y): x + y;\n| add(1, 2)").is_empty());
}

#[test]
fn test_arrays() {
    // Empty array
    assert!(check_types("[]").is_empty());

    // Homogeneous arrays
    assert!(check_types("[1, 2, 3]").is_empty());
    assert!(check_types(r#"["a", "b", "c"]"#).is_empty());

    // Nested arrays
    assert!(check_types("[[1, 2], [3, 4]]").is_empty());
}

#[test]
fn test_dictionaries() {
    // Empty dict
    assert!(check_types("{}").is_empty());

    // Simple dict
    assert!(check_types(r#"{"key": "value"}"#).is_empty());

    // Numeric values
    assert!(check_types(r#"{"a": 1, "b": 2}"#).is_empty());
}

#[rstest]
#[case::array_spread_basic("let a = [1, 2, 3];\n| let b = [0, ...a, 99];", true)]
#[case::array_spread_multiple("let a = [1];\n| let b = [2];\n| let c = [...a, ...b, 3];", true)]
#[case::array_spread_of_literal("[...[1, 2], 3]", true)]
#[case::array_spread_empty("let a = [];\n| [...a, 1];", true)]
#[case::array_spread_wrong_type("[...42];", false)]
#[case::dict_spread_basic("let base = {x: 1, y: 2};\n| let merged = {...base, y: 99, z: 3};", true)]
#[case::dict_spread_multiple("let a = {x: 1};\n| let b = {y: 2};\n| let c = {...a, ...b};", true)]
#[case::dict_spread_of_literal("{...{x: 1}, y: 2}", true)]
#[case::dict_spread_empty("let a = {};\n| {...a, x: 1};", true)]
#[case::dict_spread_wrong_type("{...42};", false)]
fn test_spread(#[case] code: &str, #[case] expect_no_errors: bool) {
    assert_eq!(check_types(code).is_empty(), expect_no_errors, "code: {code}");
}

#[test]
fn test_conditionals() {
    assert!(
        check_types(
            r#"
        if (true):
            42
        else:
            24
        ;
    "#
        )
        .is_empty()
    );
}

#[test]
fn test_pattern_matching() {
    assert!(check_types(r#"match (42): | 0: "zero" | 1: "one" | _: "other" end"#).is_empty());
}

#[test]
fn test_match_different_types_creates_union() {
    let result = check_types(r#"match (42): | 0: "zero" | 1: 100 | _: true end"#);
    assert!(
        result.is_empty(),
        "match with different types should create a union type: {:?}",
        result
    );
}

#[test]
fn test_pattern_matching_markdown_node_kind() {
    let result = check_types(
        r#"
        def describe(node):
          match (node):
            | :h1: "top-level heading"
            | :h2: "section heading"
            | :h if (.depth > 2): "deep heading"
            | :code if (.lang == "rust"): upcase(.value)
            | :code: .value
            | :list if (.ordered): "ordered list"
            | :list: "unordered list"
            | :text: .value
            | _: "other node"
          end
        ;
        "#,
    );
    assert!(
        result.is_empty(),
        "node-kind patterns with attribute guards should type-check: {:?}",
        result
    );
}

#[test]
fn test_gsub_accepts_markdown_narrowed_by_match() {
    // A value narrowed to `markdown` inside a match arm must still type-check for gsub.
    let result = check_types(
        r#"
        def f(value):
          match (value):
            | :markdown: gsub(value, "a", "b")
            | _: value
          end
        ;
        "#,
    );
    assert!(
        result.is_empty(),
        "gsub should type-check on a markdown-narrowed value: {:?}",
        result
    );
}

#[rstest]
#[case::wildcard_only(r#"match (42): | _: 0 end"#, true, "wildcard-only arm covers everything")]
#[case::wildcard_after_literal(
    r#"match (42): | 0: "zero" | _: "other" end"#,
    true,
    "wildcard after literal arm covers remaining"
)]
#[case::var_binding_only(r#"match (42): | x: x end"#, true, "variable-binding only arm covers everything")]
#[case::var_binding_after_literal(
    r#"match (42): | 0: "zero" | x: x end"#,
    true,
    "variable-binding after literal arm covers remaining"
)]
#[case::bool_true_then_false(
    r#"match (true): | true: 1 | false: 0 end"#,
    true,
    "bool with true then false covers both"
)]
#[case::bool_false_then_true(
    r#"match (true): | false: 0 | true: 1 end"#,
    true,
    "bool with false then true covers both (order independent)"
)]
#[case::bool_true_then_wildcard(
    r#"match (true): | true: 1 | _: 0 end"#,
    true,
    "bool with true then wildcard is exhaustive"
)]
#[case::bool_false_then_wildcard(
    r#"match (true): | false: 0 | _: 1 end"#,
    true,
    "bool with false then wildcard is exhaustive"
)]
#[case::guarded_then_unguarded_wildcard(
    r#"match (42): | x if (eq(x, 0)): "zero" | _: "other" end"#,
    true,
    "guarded arm + unguarded wildcard is exhaustive"
)]
#[case::bool_only_true(r#"match (true): | true: 1 end"#, false, "bool with only true arm, false is missing")]
#[case::bool_only_false(
    r#"match (true): | false: 0 end"#,
    false,
    "bool with only false arm, true is missing"
)]
#[case::bool_both_guarded(
    r#"match (true): | true if (true): 1 | false if (true): 0 end"#,
    false,
    "both bool arms guarded, neither counts as unconditional"
)]
#[case::bool_true_guarded_false_missing(
    r#"match (true): | x if (x): 1 | false: 0 end"#,
    false,
    "guarded wildcard + false arm, true not unconditionally covered"
)]
#[case::bool_false_guarded_true_missing(
    r#"match (true): | true: 1 | x if (not(x)): 0 end"#,
    false,
    "true arm + guarded wildcard, false not unconditionally covered"
)]
#[case::number_single_literal(r#"match (42): | 0: "zero" end"#, false, "single number literal, no wildcard")]
#[case::number_multiple_literals(
    r#"match (42): | 0: "zero" | 1: "one" | 2: "two" end"#,
    false,
    "multiple number literals without wildcard, not exhaustive"
)]
#[case::string_single_literal(r#"match ("a"): | "a": 1 end"#, false, "single string literal without wildcard")]
#[case::string_multiple_literals(
    r#"match ("a"): | "a": 1 | "b": 2 end"#,
    false,
    "multiple string literals without wildcard"
)]
#[case::union_type_patterns(
    r#"let v = if (true): 1 else: "a"; | match (v): | :number: 1 | :string: 2 end"#,
    true,
    "type patterns cover each member of a union"
)]
#[case::union_type_pattern_missing(
    r#"let v = if (true): 1 else: "a"; | match (v): | :number: 1 end"#,
    false,
    "the string member is not covered"
)]
#[case::union_or_type_patterns(
    r#"let v = if (true): 1 else: "a"; | match (v): | :number || :string: 1 end"#,
    true,
    "an alternative of type patterns covers both members"
)]
#[case::union_with_none_literal(
    r#"let v = if (true): 1 else: None; | match (v): | :number: 1 | None: 2 end"#,
    true,
    "a type pattern and the None literal"
)]
#[case::or_with_wildcard(
    r#"match (1): | 1 || _: 1 end"#,
    true,
    "an alternative containing a wildcard covers everything"
)]
#[case::array_rest_covers_all(
    r#"let v = [1, 2]; | match (v): | []: 0 | [a, ..r]: a end"#,
    true,
    "[] and [a, ..r] cover every length"
)]
#[case::array_rest_misses_empty(
    r#"let v = [1, 2]; | match (v): | [a, ..r]: a end"#,
    false,
    "the empty array is not covered"
)]
#[case::array_exact_only(
    r#"let v = [1, 2]; | match (v): | [a, b]: a end"#,
    false,
    "only length two is covered"
)]
#[case::array_type_pattern(r#"let v = [1, 2]; | match (v): | :array: 0 end"#, true, ":array covers every array")]
#[case::record_dict_pattern(
    r#"let v = {"a": 1}; | match (v): | {a}: a end"#,
    true,
    "a dict pattern over the keys of a record"
)]
#[case::unknown_input_is_not_checked(r#"match (.): | :h1: 1 end"#, true, "unknown input is not checked")]
fn test_match_exhaustiveness(#[case] code: &str, #[case] is_exhaustive: bool, #[case] description: &str) {
    let result = check_types(code);
    let has_exhaustiveness_error = result.iter().any(|e| matches!(e, TypeError::NonExhaustiveMatch { .. }));
    assert_eq!(
        !has_exhaustiveness_error, is_exhaustive,
        "{}: errors={:?}",
        description, result
    );
}

#[test]
fn test_match_type_label_array() {
    // `:array:` arm should narrow the variable to Array inside the arm body
    let result = check_types(
        r#"def chunks(v, size):
  match (v):
    | :array: []
    | _: []
  end"#,
    );
    assert!(
        result.is_empty(),
        "`:array:` type-label pattern should not produce type errors: {:?}",
        result
    );
}

#[test]
fn test_match_type_label_string() {
    // `:string:` arm should narrow the variable to String inside the arm body
    let result = check_types(
        r#"def f(v):
  match (v):
    | :string: []
    | _: []
  end"#,
    );
    assert!(
        result.is_empty(),
        "`:string:` type-label pattern should not produce type errors: {:?}",
        result
    );
}

#[test]
fn test_match_type_label_multi_arm() {
    // Multiple type-label arms (`:array:` and `:string:`) should not conflict
    let result = check_types(
        r#"def f(v):
  match (v):
    | :array: []
    | :string: []
    | _: []
  end"#,
    );
    assert!(
        result.is_empty(),
        "match with both `:array:` and `:string:` arms should not produce type errors: {:?}",
        result
    );
}

#[rstest]
// Type-label patterns are exhaustive when a wildcard arm is present
#[case::type_label_with_wildcard(
    r#"match (42): | :number: 1 | _: 0 end"#,
    true,
    "type-label with wildcard is exhaustive"
)]
// Type-label patterns without wildcard are non-exhaustive
#[case::type_label_no_wildcard(
    r#"match (42): | :array: 1 | :string: 0 end"#,
    false,
    "type-label arms without wildcard, not exhaustive"
)]
fn test_match_exhaustiveness_type_label(#[case] code: &str, #[case] is_exhaustive: bool, #[case] description: &str) {
    let result = check_types(code);
    let has_exhaustiveness_error = result.iter().any(|e| matches!(e, TypeError::NonExhaustiveMatch { .. }));
    assert_eq!(
        !has_exhaustiveness_error, is_exhaustive,
        "{}: errors={:?}",
        description, result
    );
}

#[test]
fn test_nested_functions() {
    assert!(
        check_types(
            r#"
        def outer(x):
            def inner(y):
                x + y
            ;
            inner(10)
        ;
    "#
        )
        .is_empty()
    );
}

#[test]
fn test_variable_references() {
    assert!(check_types("let x = 42 | let y = x | y").is_empty());
}

#[test]
fn test_function_as_value() {
    assert!(check_types("def f(x): x + 1;\n| let g = f | g").is_empty());
}

// Error Cases - These should fail type checking

#[test]
fn test_heterogeneous_array_allowed() {
    // mq is dynamically typed, heterogeneous arrays (used as tuples) are valid
    let result = check_types(r#"[1, "string", true]"#);
    assert!(
        result.is_empty(),
        "Heterogeneous arrays should be allowed: {:?}",
        result
    );
}

#[test]
fn test_function_arity_mismatch() {
    // Calling function with wrong number of arguments. The piped input counts as the first
    // argument, so `f(1)` is fine for two parameters but not for three.
    assert!(!check_types("def f(x, y): x + y;\n| f(1, 2, 3)").is_empty());
    assert!(!check_types("def f(x, y, z): x + y + z;\n| f(1)").is_empty());
    assert!(check_types("def f(x, y): x + y;\n| f(1)").is_empty());
}

#[test]
fn test_recursive_type() {
    // Attempting to create an infinite type
    let result = check_types("let x = [x]");
    println!("Recursive type result: {:?}", result);
}

// Complex Patterns

#[test]
fn test_higher_order_functions() {
    assert!(
        check_types(
            r#"
        def map(f, arr):
            foreach item in arr:
                f(item)
            ;
        ;
    "#
        )
        .is_empty()
    );
}

// Nested lambda type checking: higher-order functions passing lambdas with type errors
#[rstest]
#[case::foreach_lambda_type_error(
    r#"def apply_to_all(v, f): foreach (x, v): f(x);; | apply_to_all([1, 2, 3], fn(x): x + true;)"#,
    false,
    "lambda passed to foreach-based HOF with invalid op should fail"
)]
#[case::foreach_lambda_valid(
    r#"def apply_to_all(v, f): foreach (x, v): f(x);; | apply_to_all([1, 2, 3], fn(x): x + 1;)"#,
    true,
    "lambda passed to foreach-based HOF with valid op should succeed"
)]
#[case::foreach_lambda_chained_type_error(
    r#"def apply_to_all(v, f): foreach (x, v): f(x);; | apply_to_all([1, 2, 3], fn(x): x + 1 + true;)"#,
    false,
    "lambda with chained binary op ending in type error should fail"
)]
#[case::foreach_lambda_chained_valid(
    r#"def apply_to_all(v, f): foreach (x, v): f(x);; | apply_to_all([1, 2, 3], fn(x): x + 1 + 2;)"#,
    true,
    "lambda with chained valid binary ops should succeed"
)]
#[case::foreach_lambda_triple_chained_type_error(
    r#"def apply_to_all(v, f): foreach (x, v): f(x);; | apply_to_all([1, 2, 3], fn(x): x + 1 + 2 + true;)"#,
    false,
    "lambda with triple chained binary op ending in type error should fail"
)]
fn test_nested_lambda_type_checking(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "{}: errors={:?}",
        description,
        result
    );
}

#[test]
fn test_def_body_chained_binary_op_type_error() {
    let result = check_types(r#"def f(x): x + 1 + true; | f(1)"#);
    assert!(
        !result.is_empty(),
        "def body with chained binary op ending in type error should fail: {:?}",
        result
    );
}

#[test]
fn test_def_body_chained_binary_op_valid() {
    let result = check_types(r#"def f(x): x + 1 + 2; | f(1)"#);
    assert!(
        result.is_empty(),
        "def body with valid chained binary ops should succeed: {:?}",
        result
    );
}

#[test]
fn test_closure_capture() {
    assert!(
        check_types(
            r#"
        def make_adder(n):
            def adder(x):
                x + n
            ;
            adder
        ;
    "#
        )
        .is_empty()
    );
}

#[test]
fn test_nested_conditionals() {
    assert!(
        check_types(
            r#"
        if true:
            if true:
                "very big"
            else:
                "medium"
            ;
        else:
            "small"
        ;
    "#
        )
        .is_empty()
    );
}

#[test]
fn test_complex_patterns() {
    assert!(
        check_types(r#"match ([1, 2, 3]): | []: "empty" | [x]: "single" | [x, y]: "pair" | _: "many" end"#).is_empty()
    );
}

#[test]
fn test_dict_operations() {
    assert!(check_types(r#"{"name": "Alice", "age": 30}"#).is_empty());
}

#[test]
fn test_try_catch() {
    assert!(
        check_types(
            r#"
        try:
            42 / 0
        catch:
            0
        ;
    "#
        )
        .is_empty()
    );
}

#[test]
fn test_try_catch_error_binder() {
    assert!(check_types(r#"try: 42 / 0 catch(e): e["message"];"#).is_empty());
}

#[test]
fn test_try_catch_error_binder_undefined_field() {
    assert!(
        !check_types(r#"try: 42 / 0 catch(e): e["not_a_field"];"#).is_empty(),
        "accessing a field the error binder doesn't have should be a type error"
    );
}

// Polymorphic Function Type Checking

#[rstest]
#[case::add_strings(r#"def add(x, y): x + y; | add("hello", "world")"#, true)]
#[case::add_numbers("def add(x, y): x + y; | add(1, 2)", true)]
#[case::add_mixed_types(r#"def add(x, y): x + y; | add(1, "hello")"#, true)]
#[case::add_mixed_types_reversed(r#"def add(x, y): x + y; | add("hello", 1)"#, true)] // string+any->string overload matches
#[case::string_concat_in_fn(r#"def greet(name): "hello " + name; | greet("world")"#, true)]
#[case::unary_negation("-42", true)]
#[case::nested_polymorphic_ops("def calc(a, b): (a + b) * (a - b); | calc(3, 2)", true)]
#[case::func_body_sub_mixed(r#"def sub(x, y): x - y; | sub(1, "str")"#, false)]
#[case::func_body_mul_strings(r#"def mul(x, y): x * y; | mul("a", "b")"#, false)]
#[case::func_body_div_mixed(r#"def div(x, y): x / y; | div(1, "two")"#, false)]
#[case::nested_call_type_propagation(r#"def add(x, y): x + y; | add(add(1, 2), "str")"#, true)] // nested return type propagation not tracked
fn test_polymorphic_functions(#[case] code: &str, #[case] should_succeed: bool) {
    let result = check_types(code);
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "Code: {}\nErrors: {:?}",
        code,
        result
    );
}

// Edge Cases

#[test]
fn test_empty_program() {
    assert!(check_types("").is_empty());
}

#[test]
fn test_only_whitespace() {
    assert!(check_types("   \n  \t  ").is_empty());
}

#[test]
fn test_deeply_nested_arrays() {
    assert!(check_types("[[[[1]]]]").is_empty());
}

#[test]
fn test_deeply_nested_dicts() {
    assert!(check_types(r#"{"a": {"b": {"c": 1}}}"#).is_empty());
}

#[test]
fn test_lambda_functions() {
    assert!(check_types("let f = fn(x): x + 1 | f(5)").is_empty());
}

#[test]
fn test_module_imports() {
    // This might fail if modules aren't available
    let result = check_types(r#"include "math""#);
    println!("Module import result: {:?}", result);
}

#[test]
fn test_import_does_not_type_error() {
    assert!(check_types(r#"import "not_a_real_module""#).is_empty());
}

#[test]
fn test_import_with_alias_does_not_type_error() {
    assert!(check_types(r#"import "not_a_real_module" as m"#).is_empty());
}

// While Loop

#[test]
fn test_while_loop() {
    assert!(check_types("while (true): 1;").is_empty());
}

#[test]
fn test_while_condition_must_be_bool() {
    let errors = check_types("while (42): 1;");
    assert!(!errors.is_empty(), "while with non-bool condition should fail");
}

// Until / Unless

#[test]
fn test_until_loop() {
    assert!(check_types("var x = 0 | until (x > 0): x = x + 1;").is_empty());
}

#[test]
fn test_until_condition_must_be_bool() {
    let errors = check_types("until (42): 1;");
    assert!(!errors.is_empty(), "until with non-bool condition should fail");
}

#[test]
fn test_unless_expression() {
    assert!(check_types("unless (true): 1;").is_empty());
}

// User-Defined Function Type Checking

#[rstest]
#[case::arg_type_mismatch(r#"def add(x, y): x + y; | add(1, "hello")"#, true)]
#[case::return_type_propagation(r#"def get_num(): 42; | get_num() + "hello""#, true)]
#[case::chained_calls(r#"def double(x): x + x; | def negate(x): 0 - x; | double(negate(1))"#, true)]
#[case::string_plus_number(r#"def greet(): "hello"; | greet() + 1"#, true)]
#[case::string_minus_number(r#"def greet(): "hello"; | greet() - 1"#, false)]
#[case::recursive_factorial("def factorial(n): if (n == 0): 1 else: n * factorial(n - 1);;", true)]
#[case::single_param_type_mismatch(r#"def a(v): v + 1; | a(true)"#, false)]
#[case::single_param_correct_type(r#"def a(v): v + 1; | a(1)"#, true)]
#[case::reversed_operand_mismatch(r#"def f(v): 1 + v; | f(true)"#, false)]
#[case::too_many_args("def f(x): x + 1; | f(1, 2)", false)]
#[case::too_many_args_two_params("def f(x, y): x + y; | f(1, 2, 3)", false)]
#[case::bool_return_in_arith("def flag(): true; | flag() + 1", false)]
#[case::string_return_in_sub(r#"def label(): "hello"; | label() - 1"#, false)]
fn test_user_function_type_checking(#[case] code: &str, #[case] should_succeed: bool) {
    let result = check_types(code);
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "Code: {}\nErrors: {:?}",
        code,
        result
    );
}

// Binary Operator Type Errors (basic, no builtins)

#[rstest]
#[case::number_minus_string(r#"1 - "hello""#, false, "number - string")]
#[case::number_div_string(r#"10 / "two""#, false, "number / string")]
#[case::number_mul_string(r#"3 * "x""#, true, "number * string repeats the string")]
#[case::string_minus_number(r#""abc" - 1"#, false, "string - number")]
#[case::string_div_number(r#""abc" / 2"#, false, "string / number")]
#[case::number_add_string(r#"1 + "world""#, true, "number + string")]
#[case::string_mul_string(r#""a" * "b""#, false, "string * string")]
#[case::string_div_string(r#""a" / "b""#, false, "string / string")]
#[case::string_minus_string(r#""a" - "b""#, false, "string - string")]
#[case::bool_minus_number("true - 1", false, "bool - number")]
#[case::bool_mul_number("true * 2", false, "bool * number")]
#[case::bool_div_number("true / 2", false, "bool / number")]
#[case::number_minus_number("10 - 3", true, "number - number is valid")]
#[case::number_div_number("10 / 2", true, "number / number is valid")]
#[case::number_mul_number("3 * 4", true, "number * number is valid")]
#[case::string_add_string(r#""hello" + "world""#, true, "string + string is valid")]
#[case::string_add_number(r#""hello" + 42"#, true, "string + number coercion is valid")]
fn test_binary_op_type_errors(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "{}: Code='{}' Errors={:?}",
        description,
        code,
        result
    );
}

// Comparison Operator Type Errors

#[rstest]
#[case::gt_union_array_number(
    "filter([[4, 5], 6, 4], fn(x): x > 1;)",
    true,
    "array|number union ordered against number"
)]
#[case::lt_union_array_number("filter([[4, 5], 6, 4], fn(x): x < 1;)", true, "union < number")]
#[case::lte_union_array_number("filter([[4, 5], 6, 4], fn(x): x <= 1;)", true, "union <= number")]
#[case::gte_union_array_number("filter([[4, 5], 6, 4], fn(x): x >= 1;)", true, "union >= number")]
#[case::gt_fn_union_array_number("filter([[4, 5], 6, 4], fn(x): gt(x, 1);)", true, "gt() with union")]
#[case::lt_fn_union_array_number("filter([[4, 5], 6, 4], fn(x): lt(x, 1);)", true, "lt() with union")]
#[case::gt_number_union_array_number("filter([[4, 5], 6, 4], fn(x): 1 > x;)", true, "number > union on the right")]
#[case::gt_union_result_is_bool(
    r#"filter([[4, 5], 6, 4], fn(x): if (x > 1): true else: false;)"#,
    true,
    "union comparison result is usable as bool"
)]
#[case::gt_union_array_none("filter([[4, 5], None], fn(x): x > 1;)", false, "array|none has no ordered pairing")]
#[case::gt_union_array_bool("filter([[4, 5], true], fn(x): x > 1;)", false, "array|bool has no ordered pairing")]
#[case::sub_union_array_number(
    "filter([[4, 5], 6, 4], fn(x): x - 1;)",
    false,
    "non-ordering op still rejects the union"
)]
#[case::lt_number_string(r#"1 < "hello""#, false, "number < string")]
#[case::gt_string_number(r#""a" > 1"#, false, "string > number")]
#[case::lte_number_bool("1 <= true", false, "number <= bool")]
#[case::gte_bool_number("true >= 1", false, "bool >= number")]
#[case::lt_string_bool(r#""x" < true"#, false, "string < bool")]
#[case::gt_bool_string("true > \"x\"", false, "bool > string")]
#[case::lt_same_numbers("1 < 2", true, "number < number is valid")]
#[case::gt_same_numbers("5 > 3", true, "number > number is valid")]
#[case::lt_same_strings(r#""a" < "b""#, true, "string < string is valid")]
#[case::lt_same_bools("true < false", true, "bool < bool is valid")]
fn test_comparison_op_type_errors(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "{}: Code='{}' Errors={:?}",
        description,
        code,
        result
    );
}

// Equality Operator: values of different types compare unequal at runtime, which is not an error

#[rstest]
#[case::eq_number_string(r#"1 == "hello""#, true, "number == string is false, not an error")]
#[case::ne_number_bool("1 != true", true, "number != bool is true, not an error")]
#[case::eq_string_bool(r#""yes" == true"#, true, "string == bool is false, not an error")]
#[case::eq_same_numbers("1 == 1", true, "number == number is valid")]
#[case::eq_same_strings(r#""a" == "a""#, true, "string == string is valid")]
#[case::eq_same_bools("true == false", true, "bool == bool is valid")]
#[case::ne_same_numbers("1 != 2", true, "number != number is valid")]
fn test_equality_op_type_errors(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "{}: Code='{}' Errors={:?}",
        description,
        code,
        result
    );
}

// Let Binding Type Propagation Errors

#[rstest]
#[case::let_num_minus_string(r#"let x = 1 | x - "str""#, false, "let number binding minus string")]
#[case::let_num_mul_string(r#"let x = 1 | x * "str""#, true, "let number binding times string repeats it")]
#[case::let_num_div_string(r#"let x = 1 | x / "str""#, false, "let number binding div string")]
#[case::let_num_plus_string(r#"let x = 1 | x + "str""#, true, "let number binding plus string")]
#[case::let_string_minus_num(r#"let x = "hello" | x - 1"#, false, "let string binding minus number")]
#[case::let_string_div_num(r#"let x = "hello" | x / 2"#, false, "let string binding div number")]
#[case::let_string_mul_string(r#"let x = "hello" | x * "world""#, false, "let string binding times string")]
#[case::let_num_minus_num("let x = 10 | x - 3", true, "let number binding minus number is valid")]
#[case::let_num_mul_num("let x = 3 | x * 4", true, "let number binding times number is valid")]
#[case::let_string_add_string(r#"let x = "hello" | x + " world""#, true, "let string binding concat is valid")]
#[case::let_string_add_num(
    r#"let x = "count: " | x + 42"#,
    true,
    "let string binding plus number coercion is valid"
)]
fn test_let_binding_type_errors(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "{}: Code='{}' Errors={:?}",
        description,
        code,
        result
    );
}

// Lambda (fn) Type Errors

#[rstest]
#[case::lambda_body_sub_error(
    r#"let f = fn(x): x - "bad"; | f(1)"#,
    false,
    "lambda body: string constant in subtract"
)]
#[case::lambda_body_mul_error(
    r#"let f = fn(x): x * "bad"; | f(1)"#,
    true,
    "lambda body: number times a string repeats it"
)]
#[case::lambda_body_div_error(
    r#"let f = fn(x): x / "bad"; | f(1)"#,
    false,
    "lambda body: string constant in divide"
)]
#[case::lambda_body_bool_constant(
    r#"let f = fn(x): x - true; | f(1)"#,
    false,
    "lambda body: bool constant in subtract"
)]
#[case::lambda_body_chained_error(
    r#"let f = fn(x): x - 1 - "str"; | f(1)"#,
    false,
    "lambda body: chained op with type error"
)]
#[case::lambda_callsite_sub_str(
    r#"let f = fn(x): x - 1; | f("str")"#,
    false,
    "lambda call-site: string arg passed to subtract lambda"
)]
#[case::lambda_callsite_mul_str(
    r#"let f = fn(x): x * 2; | f("str")"#,
    true,
    "lambda call-site: string arg passed to multiply lambda"
)]
#[case::lambda_callsite_div_str(
    r#"let f = fn(x): x / 2; | f("str")"#,
    false,
    "lambda call-site: string arg passed to divide lambda"
)]
#[case::lambda_callsite_add_bool(
    r#"let f = fn(x): x + 1; | f(true)"#,
    false,
    "lambda call-site: bool arg passed to add lambda"
)]
#[case::lambda_callsite_sub_bool(
    r#"let f = fn(x): x - 1; | f(true)"#,
    false,
    "lambda call-site: bool arg passed to subtract lambda"
)]
#[case::lambda_valid_num(r#"let f = fn(x): x + 1; | f(5)"#, true, "lambda: valid number arg")]
#[case::lambda_valid_str(r#"let f = fn(x): x + " world"; | f("hello")"#, true, "lambda: valid string arg")]
#[case::lambda_two_params_valid(r#"let f = fn(x, y): x + y; | f(1, 2)"#, true, "lambda: two number params valid")]
#[case::lambda_two_params_sub_valid(
    r#"let f = fn(x, y): x - y; | f(10, 3)"#,
    true,
    "lambda: two number params sub valid"
)]
fn test_lambda_type_errors(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "{}: Code='{}' Errors={:?}",
        description,
        code,
        result
    );
}

// While Loop Condition Type Errors

#[rstest]
#[case::number_condition("while (42): 1;", false, "number condition should fail")]
#[case::string_condition(r#"while ("true"): 1;"#, false, "string condition should fail")]
#[case::number_expr_condition("while (1 + 2): 1;", false, "number expression condition should fail")]
#[case::bool_condition("while (true): 1;", true, "bool condition should succeed")]
#[case::bool_expr_condition("while (1 == 1): 1;", true, "bool expression condition should succeed")]
#[case::bool_comparison_condition("while (1 < 2): 1;", true, "bool comparison condition should succeed")]
fn test_while_condition_type_errors(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "{}: Errors={:?}",
        description,
        result
    );
}

// Until Loop Condition Type Errors

#[rstest]
#[case::number_condition("until (42): 1;", false, "number condition should fail")]
#[case::string_condition(r#"until ("true"): 1;"#, false, "string condition should fail")]
#[case::number_expr_condition("until (1 + 2): 1;", false, "number expression condition should fail")]
#[case::bool_condition("until (false): 1;", true, "bool condition should succeed")]
#[case::bool_expr_condition("until (1 == 2): 1;", true, "bool expression condition should succeed")]
#[case::bool_comparison_condition("until (1 > 2): 1;", true, "bool comparison condition should succeed")]
fn test_until_condition_type_errors(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "{}: Errors={:?}",
        description,
        result
    );
}

// Match Pattern Type Errors

#[rstest]
#[case::number_vs_string_pattern(r#"match (1): | "hello": "matched" end"#, false, "number against string pattern")]
#[case::string_vs_number_pattern(r#"match ("hello"): | 42: "matched" end"#, false, "string against number pattern")]
#[case::bool_vs_number_pattern("match (true): | 1: \"matched\" end", false, "bool against number pattern")]
#[case::number_vs_bool_pattern("match (1): | true: \"matched\" end", false, "number against bool pattern")]
#[case::number_vs_number_pattern(
    "match (1): | 1: \"one\" | 2: \"two\" end",
    true,
    "number against number pattern is valid"
)]
#[case::string_vs_string_pattern(
    r#"match ("a"): | "a": "matched" | "b": "other" end"#,
    true,
    "string against string pattern is valid"
)]
#[case::wildcard_pattern("match (1): | _: \"any\" end", true, "wildcard pattern always valid")]
#[case::variable_pattern("match (1): | x: x end", true, "variable pattern always valid")]
fn test_match_pattern_type_errors(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    // Filter out exhaustiveness errors, this test focuses on type compatibility only.
    let result: Vec<_> = check_types(code)
        .into_iter()
        .filter(|e| !matches!(e, TypeError::NonExhaustiveMatch { .. }))
        .collect();
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "{}: Errors={:?}",
        description,
        result
    );
}

#[rstest]
#[case::too_many_for_one_param("def f(x): x + 1; | f(1, 2)", false, "2 args to 1-param function")]
#[case::too_many_for_two_params("def f(x, y): x + y; | f(1, 2, 3)", false, "3 args to 2-param function")]
#[case::too_many_for_three_params("def f(x, y, z): x + y + z; | f(1, 2, 3, 4)", false, "4 args to 3-param function")]
#[case::correct_one_param("def f(x): x + 1; | f(1)", true, "1 arg to 1-param function is valid")]
#[case::correct_two_params("def f(x, y): x + y; | f(1, 2)", true, "2 args to 2-param function is valid")]
#[case::correct_zero_params("def f(): 42; | f()", true, "0 args to 0-param function is valid")]
fn test_function_arity_errors(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "{}: Code='{}' Errors={:?}",
        description,
        code,
        result
    );
}

#[rstest]
#[case::chained_sub_then_invalid(r#"let x = 10 - 3 | x - "str""#, false, "chained: number sub then minus string")]
#[case::chained_mul_then_invalid(r#"let x = 2 * 3 | x / "two""#, false, "chained: number mul then div string")]
#[case::fn_return_bool_then_arith("def b(): true; | let x = b() | x - 1", false, "chained: bool return then subtract")]
#[case::fn_return_num_then_valid(
    "def n(): 42; | let x = n() | x + 1",
    true,
    "chained: number return then add is valid"
)]
#[case::fn_return_str_then_valid(
    r#"def s(): "hi"; | let x = s() | x + " there""#,
    true,
    "chained: string return then concat is valid"
)]
fn test_chained_expression_type_errors(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "{}: Code='{}' Errors={:?}",
        description,
        code,
        result
    );
}

// Pipe Chains in Function Bodies

#[test]
fn test_pipe_in_function_body() {
    // Pipe chain inside function body should work
    let result = check_types("def f(x): x | x;");
    for e in &result {
        eprintln!("Error: {}", e);
    }
    assert!(result.is_empty(), "Pipe in function body should succeed");
}

#[test]
fn test_pipe_chain_in_function_body() {
    // Multiple pipes in function body
    let result = check_types(
        r#"
        def process(x):
            let y = x |
            let z = y |
            z
        ;
    "#,
    );
    for e in &result {
        eprintln!("Error: {}", e);
    }
    assert!(result.is_empty(), "Pipe chain in function body should succeed");
}

// Try/Catch with Different Types - Union Type Tests

#[rstest]
#[case::same_type_number(r#"try: 1 catch: 2;"#, true, "same number type should work")]
#[case::same_type_string(r#"try: "a" catch: "b";"#, true, "same string type should work")]
#[case::same_type_bool(r#"try: true catch: false;"#, true, "same bool type should work")]
#[case::different_types_number_string(r#"try: 42 catch: "string";"#, true, "number|string union should be created")]
#[case::different_types_bool_number(r#"try: true catch: 100;"#, true, "bool|number union should be created")]
#[case::different_types_string_bool(r#"try: "text" catch: false;"#, true, "string|bool union should be created")]
fn test_try_catch_type_combinations(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(result.is_empty(), should_succeed, "{}: {:?}", description, result);
}

#[rstest]
#[case::union_with_subtract(
    r#"let x = try: 50 catch: "fail"; | x - 10"#,
    "union type (number|string) should fail with -"
)]
#[case::bool_with_add(r#"let x = try: true catch: false; | x + 1"#, "bool type should fail with +")]
#[case::bool_with_multiply(r#"let x = try: true catch: false; | x * 2"#, "bool type should fail with *")]
fn test_try_catch_union_arithmetic_errors(#[case] code: &str, #[case] description: &str) {
    let result = check_types(code);
    assert!(
        !result.is_empty(),
        "{}: should produce type error but got no errors",
        description
    );
}

#[rstest]
#[case::same_type_add(r#"let x = try: 1 catch: 2; | x + 3"#, "same number type should allow +")]
#[case::same_type_multiply(r#"let x = try: 10 catch: 20; | x * 2"#, "same number type should allow *")]
#[case::same_type_subtract(r#"let x = try: 100 catch: 50; | x - 25"#, "same number type should allow -")]
#[case::same_string_concat(r#"let x = try: "a" catch: "b"; | x + "c""#, "same string type should allow +")]
fn test_try_catch_same_type_arithmetic_ok(#[case] code: &str, #[case] description: &str) {
    let result = check_types(code);
    assert!(result.is_empty(), "{}: {:?}", description, result);
}

// If/Else/Elif - Union Type Tests

#[rstest]
#[case::same_type_number(r#"if (true): 1 else: 2;"#, true, "same number type")]
#[case::same_type_string(r#"if (true): "a" else: "b";"#, true, "same string type")]
#[case::different_types(r#"if (true): 42 else: "string";"#, true, "different types create union")]
#[case::elif_multiple_types(
    r#"if (true): 42 elif (false): "string" else: true;"#,
    true,
    "elif with multiple types"
)]
fn test_if_else_type_combinations(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(result.is_empty(), should_succeed, "{}: {:?}", description, result);
}

#[rstest]
#[case::same_type_add(r#"let x = if (true): 1 else: 2; | x + 3"#, "same number type should allow +")]
#[case::same_type_multiply(r#"let x = if (false): 10 else: 20; | x * 2"#, "same number type should allow *")]
#[case::elif_same_type(
    r#"let x = if (true): 1 elif (false): 2 else: 3; | x + 4"#,
    "elif same number type should allow +"
)]
fn test_if_else_same_type_arithmetic_ok(#[case] code: &str, #[case] description: &str) {
    let result = check_types(code);
    assert!(result.is_empty(), "{}: {:?}", description, result);
}

#[rstest]
#[case::env_option(r#"system("git", ["status"], {env: {"GIT_DIR": "x"}, cwd: "/tmp"})"#)]
#[case::scalar_options(r#"system("git", ["status"], {cwd: "/tmp", timeout: 5, check: true})"#)]
#[case::single_option(r#"system("git", ["status"], {check: false})"#)]
#[case::empty_options(r#"system("git", ["status"], {})"#)]
#[case::dynamic_options(r#"let opts = {} | system("git", ["status"], opts)"#)]
#[case::computed_options(
    r#"let opts = del({cwd: to_string("/tmp"), stdin: to_string("discard")}, "stdin") | system("git", ["status"], opts)"#
)]
#[case::explicit_none(r#"system("git", ["status"], {check: none})"#)]
#[case::computed_string_env(
    r#"let e = del({COUNT: to_string(1), UNUSED: to_string(2)}, "UNUSED") | let opts = del({env: e, unused: e}, "unused") | system("git", ["status"], opts)"#
)]
#[case::computed_literal_env(
    r#"let e = del({LANG: "C", TERM: "dumb", UNUSED: "x"}, "UNUSED") | let opts = del({env: e, unused: e}, "unused") | system("git", ["status"], opts)"#
)]
fn test_system_options_type_check(#[case] code: &str) {
    let hir = {
        let mut hir = Hir::default();
        hir.add_code(None, code);
        hir
    };
    let errors = TypeChecker::new().check(&hir);
    assert!(errors.is_empty(), "{code}: {errors:?}");
}

#[rstest]
#[case::dict_cwd(r#"system("git", ["status"], {cwd: {path: "/tmp"}})"#)]
#[case::string_env(r#"system("git", ["status"], {env: "GIT_DIR=x"})"#)]
#[case::number_stdin(r#"system("git", ["status"], {stdin: 1})"#)]
#[case::string_timeout(r#"system("git", ["status"], {timeout: "5"})"#)]
#[case::unknown_option(r#"system("git", ["status"], {shell: true})"#)]
#[case::computed_mixed_argv(
    r#"let opts = del({cwd: to_string("/tmp"), stdin: to_string("discard")}, "stdin") | system("git", ["status", 123], opts)"#
)]
#[case::computed_number_env(
    r#"let e = del({COUNT: to_number("1"), UNUSED: to_number("2")}, "UNUSED") | let opts = del({env: e, unused: e}, "unused") | system("git", ["status"], opts)"#
)]
fn test_system_options_type_check_rejects_invalid(#[case] code: &str) {
    let hir = {
        let mut hir = Hir::default();
        hir.add_code(None, code);
        hir
    };
    assert!(!TypeChecker::new().check(&hir).is_empty(), "{code}");
}

// Type Inference Verification

#[test]
fn test_inferred_types_basic() {
    let hir = create_hir("let x = 42;");
    let mut checker = TypeChecker::new();

    assert!(checker.check(&hir).is_empty());

    // Verify that we have type information
    assert!(!checker.symbol_types().is_empty());
}

#[test]
fn test_inferred_types_function() {
    let hir = create_hir("def identity(x): x;");
    let mut checker = TypeChecker::new();

    assert!(checker.check(&hir).is_empty());

    // The function should have a type
    let types = checker.symbol_types();
    assert!(!types.is_empty());

    // Print inferred types for inspection
    for (symbol_id, type_scheme) in types {
        println!("Symbol {:?} :: {}", symbol_id, type_scheme);
    }
}

#[test]
fn test_type_unification() {
    let hir = create_hir("let x = 42 | let y = x | let z = y;");
    let mut checker = TypeChecker::new();

    assert!(checker.check(&hir).is_empty());

    // All variables should have compatible types
    println!("Unified types:");
    for (symbol_id, type_scheme) in checker.symbol_types() {
        println!("  {:?} :: {}", symbol_id, type_scheme);
    }
}

// Foreach Union Type Tests

#[rstest]
#[case::same_type_number(
    r#"let x = foreach(item, [1, 2, 3]): item; | x + [1]"#,
    true,
    "same number type in foreach"
)]
#[case::different_types(
    r#"foreach(item, [1, 2, 3]): if (true): item else: "str";"#,
    true,
    "different types in foreach creates union"
)]
fn test_foreach_type_combinations(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(result.is_empty(), should_succeed, "{}: {:?}", description, result);
}

#[rstest]
#[case::union_with_subtract(
    r#"let x = foreach(item, [1, 2, 3]): if (true): item else: "str";; | x - 1"#,
    "foreach union (array<number|string>) should fail with -"
)]
fn test_foreach_union_arithmetic_errors(#[case] code: &str, #[case] description: &str) {
    let result = check_types(code);
    assert!(
        !result.is_empty(),
        "{}: should produce type error but got no errors",
        description
    );
}

// Loop Union Type Tests

#[rstest]
#[case::same_type_number(r#"loop: break: 42;;"#, true, "loop with number break")]
#[case::different_types(
    r#"loop: if (true): 1 else: "str";;"#,
    true,
    "loop with different branch types creates union"
)]
#[case::break_different_types(
    r#"loop: if (true): break: 42 else: break: "str";;"#,
    true,
    "loop with break of different types creates union"
)]
#[case::while_break_different_types(
    r#"while (true): if (true): break: 42 else: break: "str";"#,
    true,
    "while with break of different types creates union"
)]
#[case::foreach_break_value(
    r#"foreach(x, [1, 2, 3]): if (true): break: "early" else: x;"#,
    true,
    "foreach with break value produces union"
)]
fn test_loop_type_combinations(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(result.is_empty(), should_succeed, "{}: {:?}", description, result);
}

#[rstest]
#[case::while_break_union_with_add(
    r#"let x = while (true): if (true): break: 42 else: break: "str"; | x + 1"#,
    "while with break union (number|string) should fail with +"
)]
#[case::loop_if_only_break_with_add(
    r#"let x = loop: if (true): break: 42;; | x + 1"#,
    "loop with only if-branch break (no else) should produce union and fail with +"
)]
#[case::while_if_only_break_with_add(
    r#"let x = while (true): if (true): break: 42; | x + 1"#,
    "while with only if-branch break (no else) should produce union and fail with +"
)]
#[case::while_simple_body_with_add(
    r#"let x = while (true): 42; | x + 1"#,
    "while with simple body should fail with + because while may return none"
)]
fn test_loop_union_arithmetic_errors(#[case] code: &str, #[case] description: &str) {
    let result = check_types(code);
    assert!(
        !result.is_empty(),
        "{}: should produce type error but got no errors",
        description
    );
}

#[rstest]
#[case::same_type_add(r#"let x = loop: break: 42;; | x + 1"#, "loop number should allow +")]
#[case::while_same_type_add(
    r#"let x = while (true): 42; | if (is_number(x)): x + 1 else: x;"#,
    "while number with None guard should allow +"
)]
#[case::loop_break_same_type(
    r#"let x = loop: if (true): break: 1 else: break: 2;; | x + 1"#,
    "loop with break of same type should allow +"
)]
#[case::to_number_on_union(
    r#"let x = loop: if (true): break: 42;; | to_number(x) + 1"#,
    "to_number on union type should allow + on the result"
)]
#[case::to_number_on_while_union(
    r#"let x = while (true): if (true): break: 42; | to_number(x) + 1"#,
    "to_number on while union type should allow + on the result"
)]
fn test_loop_same_type_arithmetic_ok(#[case] code: &str, #[case] description: &str) {
    let result = check_types(code);
    assert!(result.is_empty(), "{}: {:?}", description, result);
}

// Conversion functions on union types

#[rstest]
#[case::to_string_on_union(
    r#"let x = loop: if (true): break: 42;; | to_string(x)"#,
    "to_string on union type should return string"
)]
#[case::to_array_on_union(
    r#"let x = loop: if (true): break: 42;; | to_array(x)"#,
    "to_array on union type should return array"
)]
#[case::type_fn_on_union(
    r#"let x = loop: if (true): break: 42;; | type(x)"#,
    "type() on union type should return string"
)]
#[case::is_string_on_union(
    r#"let x = loop: if (true): break: 42;; | is_string(x)"#,
    "is_string on union type should return bool"
)]
#[case::is_number_on_union(
    r#"let x = loop: if (true): break: 42;; | is_number(x)"#,
    "is_number on union type should return bool"
)]
#[case::is_none_on_union(
    r#"let x = loop: if (true): break: 42;; | is_none(x)"#,
    "is_none on union type should return bool"
)]
#[case::to_number_on_break_union(
    r#"let x = loop: if (true): break: 42 else: break: "str";; | to_number(x) + 1"#,
    "to_number on (number|string) union should allow +"
)]
fn test_conversion_on_union(#[case] code: &str, #[case] description: &str) {
    let result = check_types(code);
    assert!(result.is_empty(), "{}: {:?}", description, result);
}

// Union with consistent return type across all concrete members
// This exercises the `union_members_consistent_return` path where the matched
// overload has a concrete (non-Var) parameter but all union members yield the same return type.
// `try:...catch:` is used to construct a union type (string|[number]) at the type level.

#[rstest]
#[case::len_on_string_or_array(
    r#"let x = try: "hello" catch: [1,2,3]; | len(x)"#,
    "union (string|[number]) with len should work since both members return number"
)]
fn test_union_consistent_return_type_ok(#[case] code: &str, #[case] description: &str) {
    let result = check_types(code);
    assert!(result.is_empty(), "{}: {:?}", description, result);
}

// Match Union Type Tests (correct mq syntax)

#[test]
fn test_match_union_type_propagation() {
    let result = check_types(r#"let x = match (42): | 0: "zero" | 1: 100 | _: 200 end | x + 1"#);
    assert!(
        result.is_empty(),
        "match with union type (string|number) is valid with +: {:?}",
        result
    );
}

#[test]
fn test_match_same_type_arithmetic_ok() {
    let result = check_types(r#"let x = match (42): | 0: 0 | 1: 100 | _: 200 end | x + 1"#);
    assert!(
        result.is_empty(),
        "match with same number type should allow +: {:?}",
        result
    );
}

#[test]
fn test_record_heterogeneous_values() {
    // Record type: each field has its own type
    let result = check_types(r#"{"a": 1, "b": "hello", "c": true}"#);
    assert!(
        result.is_empty(),
        "Record with different value types should succeed via row polymorphism: {:?}",
        result
    );
}

#[test]
fn test_record_homogeneous_values() {
    let result = check_types(r#"{"x": 1, "y": 2, "z": 3}"#);
    assert!(
        result.is_empty(),
        "Record with same value types should succeed: {:?}",
        result
    );
}

#[test]
fn test_record_nested() {
    let result = check_types(r#"{"outer": {"inner": 42}}"#);
    assert!(result.is_empty(), "Nested record should succeed: {:?}", result);
}

#[test]
fn test_record_empty_dict() {
    let result = check_types("{}");
    assert!(
        result.is_empty(),
        "Empty dict (open record) should succeed: {:?}",
        result
    );
}

#[test]
fn test_record_inferred_types() {
    let hir = create_hir(r#"{"name": "Alice", "age": 30}"#);
    let mut checker = TypeChecker::new();

    let errors = checker.check(&hir);
    assert!(errors.is_empty(), "Record should type-check: {:?}", errors);

    // Verify the record type is inferred
    let types = checker.symbol_types();
    assert!(!types.is_empty(), "Should have inferred types");

    println!("\n=== Record Inferred Types ===");
    for (symbol_id, type_scheme) in types {
        println!("  {:?} :: {}", symbol_id, type_scheme);
    }
}

#[test]
fn test_dict_bracket_access_type_error() {
    // v[:key] returns int (value of "key" field), so int + true should fail
    let result = check_types(r#"var v = {key: 1, value: "value"} | v[:key] + true"#);
    println!("Dict bracket access type error: {:?}", result);
    assert!(
        !result.is_empty(),
        "v[:key] + true should fail (int + bool): {:?}",
        result
    );
}

#[test]
fn test_dict_bracket_access_valid() {
    // v[:key] returns int, so int + 1 should succeed
    let result = check_types(r#"var v = {key: 1, value: "value"} | v[:key] + 1"#);
    assert!(
        result.is_empty(),
        "v[:key] + 1 should succeed (int + int): {:?}",
        result
    );
}

#[test]
fn test_selector_undefined_field_on_closed_record() {
    // Accessing a non-existent field via bracket notation on a closed record should produce an error
    let result = check_types(r#"var v = {"a": 1, "b": 2} | v[:c]"#);
    assert!(
        result
            .iter()
            .any(|e| matches!(e, TypeError::UndefinedField { field, .. } if field == "c")),
        "Accessing undefined field :c on closed record should produce UndefinedField error: {:?}",
        result
    );
}

#[test]
fn test_selector_defined_field_on_closed_record() {
    // Accessing an existing field via bracket notation on a closed record should succeed
    let result = check_types(r#"var v = {"a": 1, "b": 2} | v[:a]"#);
    assert!(
        result.is_empty(),
        "Bracket access to defined field :a on closed record should succeed: {:?}",
        result
    );
}

#[test]
fn test_bracket_access_undefined_field_on_closed_record() {
    // Accessing a non-existent field via bracket notation should produce an error
    let result = check_types(r#"var v = {"key": 1, "value": "hello"} | v[:missing]"#);
    assert!(
        result
            .iter()
            .any(|e| matches!(e, TypeError::UndefinedField { field, .. } if field == "missing")),
        "Bracket access to undefined field :missing on closed record should produce UndefinedField error: {:?}",
        result
    );
}

#[test]
fn test_bracket_access_defined_field_on_closed_record() {
    // Accessing an existing field via bracket notation should succeed
    let result = check_types(r#"var v = {"key": 1, "value": "hello"} | v[:key]"#);
    assert!(
        result.is_empty(),
        "Bracket access to defined field :key on closed record should succeed: {:?}",
        result
    );
}

#[rstest]
#[case::dict_return_string_key(
    r#"def f(x): {"key": 1, "val": "hello"}; | f("a")["key"] + 1"#,
    true,
    "f(x)[\"key\"] on dict-returning function, int field + 1"
)]
#[case::dict_return_type_mismatch(
    r#"def f(x): {"key": 1}; | f("a")["key"] + true"#,
    false,
    "f(x)[\"key\"] + bool should fail when field is int"
)]
#[case::symbol_key(
    r#"def f(x): {"key": 1}; | f("a")[:key] + 1"#,
    true,
    "f(x)[:key] with symbol key on dict return"
)]
fn test_function_call_bracket_access(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "{}: Code='{}' Errors={:?}",
        description,
        code,
        result
    );
}

#[test]
fn test_var_reassignment_same_type() {
    let result = check_types("var x = 10 | x = 20");
    assert!(
        result.is_empty(),
        "var reassignment with same type should succeed: {:?}",
        result
    );
}

#[test]
fn test_var_reassignment_different_type() {
    let result = check_types(r#"var x = 10 | x = "hello""#);
    assert!(
        result.is_empty(),
        "var reassignment with different type should succeed: {:?}",
        result
    );
}

#[test]
fn test_var_reassignment_used_after() {
    let result = check_types(r#"var x = 10 | x = "hello" | upcase(x)"#);
    assert!(
        result.is_empty(),
        "after reassigning var to string, upcase should work: {:?}",
        result
    );
}

#[test]
fn test_var_compound_assignment() {
    let result = check_types("var x = 10 | x += 5");
    assert!(
        result.is_empty(),
        "compound assignment with same type should succeed: {:?}",
        result
    );
}

#[test]
fn test_var_reassignment_type_error_after() {
    // "test" + true passes the typechecker because there is a generic
    // "string + any -> string" overload in the builtin registrations.
    // This is a pre-existing limitation of the overload system, not
    // specific to variable reassignment.
    let baseline = check_types(r#""test" + true"#);
    let result = check_types(r#"var v = 1 | v = "test" | v + true"#);
    assert_eq!(
        baseline.len(),
        result.len(),
        "var reassignment should behave same as direct usage: baseline={:?}, result={:?}",
        baseline,
        result
    );
}

#[rstest]
#[case::is_string_narrows_then_branch(
    r#"def f(x):
        if (is_string(x)):
            upcase(x)
        else:
            x
        ;
    ;
    | f("hello")"#,
    true,
    "is_string narrowing should allow upcase in then-branch"
)]
#[case::is_number_narrows_then_branch(
    r#"def f(x):
        if (is_number(x)):
            x + 1
        else:
            x
        ;
    ;
    | f(42)"#,
    true,
    "is_number narrowing should allow arithmetic in then-branch"
)]
#[case::is_bool_narrows_then_branch(
    r#"def f(x):
        if (is_bool(x)):
            x && true
        else:
            x
        ;
    ;
    | f(true)"#,
    true,
    "is_bool narrowing should allow logical ops in then-branch"
)]
#[case::is_none_narrows_then_branch(
    r#"def f(x):
        if (is_none(x)):
            none
        else:
            x
        ;
    ;
    | f(none)"#,
    true,
    "is_none narrowing should work in then-branch"
)]
#[case::negated_is_string_narrows_else(
    r#"def f(x):
        if (!is_string(x)):
            x
        else:
            upcase(x)
        ;
    ;
    | f("hello")"#,
    true,
    "!is_string should narrow to String in else-branch"
)]
#[case::and_compound_condition(
    r#"def f(x, y):
        if (is_string(x) && is_number(y)):
            upcase(x)
        else:
            x
        ;
    ;
    | f("hello", 42)"#,
    true,
    "&& should narrow both variables in then-branch"
)]
#[case::is_none_else_on_deferred_call_result(
    r#"def f(s): let m = first(regex_match(s, "a")) | if (is_none(m)): "x" else: "y" + m end"#,
    true,
    "the else-branch of is_none narrows a variable whose type is resolved after narrowing"
)]
#[case::negated_is_none_then_on_deferred_call_result(
    r#"def f(s): let m = first(regex_match(s, "a")) | if (!is_none(m)): "y" + m else: "x" end"#,
    true,
    "!is_none narrows a variable whose type is resolved after narrowing"
)]
#[case::eq_none_else_in_nested_let_on_deferred_call_result(
    r#"def f(s): let m = first(regex_match(s, "a")) | if (m == None): "x" else: do let n = if (s == "a"): 1 else: "y" + m | n end end"#,
    true,
    "the else-branch of == None narrows references nested in a let"
)]
#[case::or_is_none_else_on_deferred_call_result(
    r#"def f(s): let m = first(regex_match(s, "a")) | if (is_none(m) || m == "*"): None else: downcase(m) end"#,
    true,
    "the else-branch of is_none(m) || ... narrows a variable whose type is resolved after narrowing"
)]
#[case::is_none_else_on_deferred_call_result_keeps_errors(
    r#"def f(s): let m = first(regex_match(s, "a")) | if (is_none(m)): "x" else: m - 1 end"#,
    false,
    "the narrowed else-branch still rejects a string operand of `-`"
)]
#[case::is_none_else_on_deferred_non_union_keeps_errors(
    r#"let s = "A" | let m = downcase(s) | if (is_none(m)): "" else: m - 1"#,
    false,
    "the else-branch of is_none keeps a deferred source that resolves to a non-union type"
)]
#[case::negated_is_none_then_on_deferred_non_union_keeps_errors(
    r#"let s = "A" | let m = downcase(s) | if (!is_none(m)): m - 1 else: """#,
    false,
    "the then-branch of !is_none keeps a deferred source that resolves to a non-union type"
)]
#[case::is_none_else_on_deferred_non_union(
    r#"let s = "A" | let m = downcase(s) | if (is_none(m)): "" else: m + "x""#,
    true,
    "the else-branch of is_none accepts string operations on a deferred string source"
)]
#[case::non_union_type_is_noop(
    r#"let x = 42 | if (is_number(x)): x + 1 else: x;"#,
    true,
    "narrowing on non-union type should be a no-op"
)]
#[case::union_narrowed_in_then_branch(
    r#"let x = if (true): 42 else: "string"; |
    if (is_number(x)):
        x + 1
    else:
        x
    ;"#,
    true,
    "union type narrowed to number allows arithmetic in then-branch"
)]
#[case::union_narrowed_in_else_branch(
    r#"let x = if (true): 42 else: "string"; |
    if (is_number(x)):
        x
    else:
        upcase(x)
    ;"#,
    true,
    "union type narrowed to string in else-branch allows upcase"
)]
#[case::union_negated_narrowing(
    r#"let x = if (true): 42 else: "string"; |
    if (!is_number(x)):
        upcase(x)
    else:
        x + 1
    ;"#,
    true,
    "negated narrowing: !is_number narrows to string in then, number in else"
)]
#[case::type_name_none_narrowing(
    r#"let x = if (true): 42 else: None; |
    if (type(x) == "None"):
        0
    else:
        x + 1
    ;"#,
    true,
    "type(x) == \"None\" is the runtime name of none and narrows the else branch to number"
)]
#[case::user_predicate_and(
    r#"def is_pos(x): is_number(x) && x > 0;
let v = if (true): 1 else: "a"; | if (is_pos(v)): v + 1 else: 0"#,
    true,
    "a predicate joined with && narrows the then-branch"
)]
#[case::user_predicate_and_else_not_narrowed(
    r#"def is_pos(x): is_number(x) && x > 0;
let v = if (true): 1 else: "a"; | if (is_pos(v)): 0 else: upcase(v)"#,
    false,
    "the else-branch of an && predicate stays a union"
)]
#[case::user_predicate_negated(
    r#"def not_str(x): !is_string(x);
let v = if (true): 1 else: "a"; | if (not_str(v)): v + 1 else: upcase(v)"#,
    true,
    "a negated predicate swaps its branches"
)]
#[case::user_predicate_or(
    r#"def is_numstr(x): is_number(x) || is_string(x);
let v = if (true): 1 else: [1]; | if (is_numstr(v)): 0 else: len(v)"#,
    true,
    "an alternative of tests on one variable"
)]
#[case::user_predicate_nested(
    r#"def is_num(x): is_number(x);
def is_numish(x): is_num(x);
let v = if (true): 1 else: "a"; | if (is_numish(v)): v + 1 else: upcase(v)"#,
    true,
    "a predicate defined by another predicate"
)]
#[case::union_and_compound_narrowing(
    r#"let x = if (true): 42 else: "string"; |
    let y = if (true): 10 else: "other"; |
    if (is_number(x) && is_number(y)):
        x + y
    else:
        0
    ;"#,
    true,
    "&& compound: both narrowed to number in then-branch allows addition"
)]
#[case::array_misuse_in_narrowed_branch(
    r#"let u = if (true): [7] else: None; | if (is_array(u)): u - 1 else: 0"#,
    false,
    "an array used as a number after is_array keeps its element type"
)]
#[case::array_with_unknown_element_misuse(
    r#"let u = map([9, 0], fn(x): x + 1;) | u - 1"#,
    false,
    "no later resolution of the element type makes an array a number"
)]
#[case::complement_of_a_union_with_an_array_of_unknown_elements(
    r#"let u = if (true): true else: map([4, 3], fn(x): x + 1;) | if (is_bool(u)): 1 else: u - 1"#,
    false,
    "the else-branch narrows without waiting for the element type"
)]
#[case::elif_narrows_its_own_branch(
    r#"let x = if (true): 1 elif (true): "a" else: true; |
    if (is_number(x)): x - 1 elif (is_string(x)): upcase(x) else: x"#,
    true,
    "an elif condition narrows its body, on top of the complement of the if"
)]
#[case::elif_else_keeps_the_rest(
    r#"let x = if (true): 1 elif (true): "a" else: true; |
    if (is_number(x)): 0 elif (is_string(x)): 0 else: x && true"#,
    true,
    "the else after an elif has both tested kinds removed"
)]
#[case::elif_misuse_is_reported(
    r#"let x = if (true): 1 elif (true): "a" else: true; |
    if (is_number(x)): 0 elif (is_string(x)): x - 1 else: x"#,
    false,
    "a string used as a number in an elif body"
)]
#[case::or_removes_both_kinds_in_else(
    r#"let x = if (true): 1 elif (true): "a" else: true; |
    if (is_number(x) || is_string(x)): 0 else: x && true"#,
    true,
    "the else-branch of || has both tested kinds removed"
)]
#[case::negated_and_leaves_the_rest(
    r#"let x = if (true): 1 elif (true): "a" else: true; |
    if (!is_string(x) && !is_bool(x)): x - 1 else: 0"#,
    true,
    "the then-branch of !p && !q has both kinds removed"
)]
#[case::failed_literal_comparison_keeps_its_type(
    r#"let x = if (true): 5 else: "s"; | if (is_string(x)): 0 elif (x == 0): 0 else: x - 1"#,
    true,
    "x == 0 failing does not rule out other numbers"
)]
#[case::failed_literal_inequality_keeps_its_type(
    r#"let x = if (true): 5 else: "s"; | if (x != 0): 0 elif (is_string(x)): 0 else: x - 1"#,
    true,
    "x != 0 holding does not rule out numbers"
)]
#[case::failed_none_comparison_removes_none(
    r#"let x = if (true): 5 else: None; | if (x == None): 0 else: x - 1"#,
    true,
    "None is the only value of its type"
)]
#[case::nested_narrowing_does_not_leak_to_siblings(
    r#"def f(b = None, h = {}):
  if (is_none(b)): 0
  elif (is_dict(b) && is_empty(h)): len(b)
  else: b
end"#,
    true,
    "narrowing one reference of a pending branch does not change the others"
)]
fn test_type_narrowing(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "{}: Code='{}' Errors={:?}",
        description,
        code,
        result
    );
}

#[test]
fn test_piped_builtin_call_in_argument_position() {
    // Builtin calls with no explicit args used as arguments to higher-order functions
    // should not error, the parent function will pipe each element at runtime.
    assert!(
        check_types("[[1,2],[3,4]] | map(first())").is_empty(),
        "map(first()) should not error"
    );
    assert!(
        check_types("[[1,2],[3,4]] | map(last())").is_empty(),
        "map(last()) should not error"
    );
}

#[rstest]
#[case(r#""hello" | self | upcase()"#, "self should preserve string type for upcase", true)]
#[case("[1,2,3] | self | first()", "self should preserve array type for first()", true)]
#[case(
    r#""hello" | self | sort"#,
    "string piped through self then sort (array-only) should error",
    false
)]
#[case(
    r#""hello" | self | sort()"#,
    "string piped through self then sort (array-only) should error",
    false
)]
#[case(
    "42 | self | sort()",
    "number piped through self then sort (array-only) should error",
    false
)]
#[case(
    r#""hello" | upcase | sort"#,
    "string piped through string op then sort (array-only) should error",
    false
)]
fn test_self_keyword_preserves_piped_type(#[case] code: &str, #[case] description: &str, #[case] should_succeed: bool) {
    // `self` should unify with the piped input type
    assert_eq!(check_types(code).is_empty(), should_succeed, "{}", description);
}

// Let binding with piped function call

/// Helper that creates HIR with builtins enabled (needed for first(), last(), etc.)
fn create_hir_with_builtins(code: &str) -> mq_hir::Hir {
    let mut hir = mq_hir::Hir::default();
    hir.add_code(None, code);
    hir
}

fn check_types_with_builtins(code: &str) -> Vec<mq_check::TypeError> {
    let hir = create_hir_with_builtins(code);
    let mut checker = mq_check::TypeChecker::new();
    checker.check(&hir)
}

#[rstest]
#[case(
    r#"[1, 2, 3] | let x = first() | x"#,
    "piped array into let binding via first() should not error",
    true
)]
#[case(
    r#"[1, 2, 3] | let x = last() | x"#,
    "piped array into let binding via last() should not error",
    true
)]
#[case(
    r#"[1, 2, 3] | let x = len() | x"#,
    "piped array into let binding via len() should not error",
    true
)]
#[case(
    r#""hello" | let x = upcase() | x"#,
    "piped string into let binding via upcase() should not error",
    true
)]
fn test_let_binding_with_piped_function_call(
    #[case] code: &str,
    #[case] description: &str,
    #[case] should_succeed: bool,
) {
    let result = check_types_with_builtins(code);
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "{}\nCode: {}\nErrors: {:?}",
        description,
        code,
        result
    );
}

#[rstest]
// Union exhaustion: all array members match is_array → else-branch is dead
#[case::union_all_array_exhausted_by_is_array(
    r#"let x = if (true): [1,2,3] else: ["a","b"]; |
    if (is_array(x)):
        x
    else:
        x
    ;"#,
    false,
    "else-branch is dead when all union members match the predicate"
)]
// Concrete non-union type mismatch: String variable tested with is_number → then-branch is dead
#[case::concrete_type_wrong_predicate(
    r#"let x = "hello"; |
    if (is_number(x)):
        x
    else:
        x
    ;"#,
    false,
    "then-branch is dead when concrete type does not match the predicate"
)]
// Non-exhausted union: only some members match → else-branch is reachable
#[case::union_partially_matched_no_dead_branch(
    r#"let x = if (true): 42 else: "hello"; |
    if (is_number(x)):
        x
    else:
        x
    ;"#,
    true,
    "else-branch is alive when union has members not matching the predicate"
)]
fn test_dead_code_detection(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types_with_builtins(code);
    let has_unreachable = result
        .iter()
        .any(|e| matches!(e, mq_check::TypeError::UnreachableCode { .. }));
    assert_eq!(
        !has_unreachable, should_succeed,
        "{}\nCode: {}\nErrors: {:?}",
        description, code, result
    );
}

// `detect_dead_then_branch` skips `SymbolKind::Parameter` to avoid false
// positives for polymorphic params in builtin.mq (`contains`, `map`, `flat_map`).
#[rstest]
// is_dict on a parameter used as string in else-branch (mirrors `contains`)
#[case::param_is_dict_no_false_positive(
    r#"def contains(haystack, needle):
        if (is_dict(haystack)):
            !is_none(haystack[needle])
        else:
            index(haystack, needle) != -1
        ;
    ;"#,
    true,
    "is_dict check on parameter must not be flagged as dead even if else-branch uses string ops"
)]
// is_dict and is_none on a parameter used as array in else-branch (mirrors `map`)
#[case::param_is_dict_then_is_none_no_false_positive(
    r#"def map(v, f):
        if (is_dict(v)):
            v
        elif (is_none(v)):
            none
        else:
            foreach (x, v): f(x);
        ;
    ;"#,
    true,
    "is_dict/is_none checks on parameter must not be flagged as dead when else-branch iterates"
)]
// is_none on a parameter used as array in else-branch (mirrors `flat_map`)
#[case::param_is_none_no_false_positive(
    r#"def flat_map(v, f):
        if (is_none(v)):
            none
        else:
            foreach (x, v): f(x);
        ;
    ;"#,
    true,
    "is_none check on parameter must not be flagged as dead when else-branch iterates over it"
)]
// is_string on a parameter; caller passes number, no false positive because parameter is polymorphic
#[case::param_is_string_polymorphic(
    r#"def f(x):
        if (is_string(x)):
            upcase(x)
        else:
            x
        ;
    ;
    | f(42)"#,
    true,
    "is_string on parameter must not be dead even when called with a number literal"
)]
// is_array on a parameter; function body branches on array vs non-array
#[case::param_is_array_branching(
    r#"def process(v):
        if (is_array(v)):
            len(v)
        elif (is_string(v)):
            len(v)
        else:
            0
        ;
    ;"#,
    true,
    "multiple predicate checks on a single parameter must all be accepted"
)]
// Regression: let-bound concrete type IS still flagged (dead-code detection still works)
#[case::let_bound_concrete_still_detected(
    r#"let x = "hello"; |
    if (is_number(x)):
        x
    else:
        x
    ;"#,
    false,
    "dead-code detection must still fire for let-bound concrete types (not parameters)"
)]
// Regression: union let-binding with fully exhausted predicate IS still flagged
#[case::union_exhausted_still_detected(
    r#"let x = if (true): [1,2,3] else: ["a","b"]; |
    if (is_array(x)):
        x
    else:
        x
    ;"#,
    false,
    "dead else-branch on a fully-matched union let-binding must still be detected"
)]
fn test_parameter_polymorphism_no_false_dead_code(
    #[case] code: &str,
    #[case] should_succeed: bool,
    #[case] description: &str,
) {
    let result = check_types_with_builtins(code);
    let has_unreachable = result
        .iter()
        .any(|e| matches!(e, mq_check::TypeError::UnreachableCode { .. }));
    assert_eq!(
        !has_unreachable, should_succeed,
        "{}\nCode: {}\nErrors: {:?}",
        description, code, result
    );
}

#[test]
fn test_user_defined_function_return_type_propagation() {
    // A function whose body clearly returns Bool used in Bool+Number should error
    let errors = check_types("def c(): false;\ndef f(): c() + 1;");
    assert!(
        !errors.is_empty(),
        "c() + 1 where c returns Bool should detect type error, got 0 errors"
    );

    // Direct bool+num is caught
    assert!(!check_types("true + 1").is_empty(), "true + 1 should be a type error");

    // A correct case should pass
    assert!(
        check_types("def c(): 42;\ndef f(): c() + 1;").is_empty(),
        "Number + Number should type check correctly"
    );
}

#[test]
fn test_builtin_mq_has_no_type_errors() {
    let builtin_content = mq_lang::BUILTIN_MODULE_FILE;
    let errors = check_types(builtin_content);
    let type_errors: Vec<_> = errors
        .iter()
        .filter(|e| !matches!(e, mq_check::TypeError::UnreachableCode { .. }))
        .collect();
    assert!(
        type_errors.is_empty(),
        "builtin.mq should have no type errors, got: {:?}",
        type_errors
    );
}

#[test]
fn test_match_none_arm_does_not_collapse_polymorphic_arm() {
    // Regression: a `None` arm must not collapse a sibling arm whose type still
    // depends on an unresolved generic function parameter down to `none`.
    let code = r#"
        def walk2(v, f):
          match (v):
            | :dict:
              do
                var result = {}
                | var ks = keys(v)
                | var i = 0
                | while (i < len(ks)):
                    let key = ks[i]
                    | let new_value = walk2(v, f)
                    | result[key] = new_value
                    | i += 1
                  end
                | f(result)
              end
            | :none: None
            | _: f(v)
          end
        end
    "#;
    let errors = check_types_with_builtins(code);
    let type_errors: Vec<_> = errors
        .iter()
        .filter(|e| !matches!(e, mq_check::TypeError::UnreachableCode { .. }))
        .collect();
    assert!(
        type_errors.is_empty(),
        "match arms mixing a concrete `None` arm with generic-parameter-derived arms should not error, got: {:?}",
        type_errors
    );
}

#[rstest]
#[case(r#"none ?? "default""#, true, "none ?? string returns string")]
#[case(r#""hello" ?? "default""#, true, "string ?? string returns string")]
#[case(
    r#"let v = try: "hello" catch: none; v ?? "fallback""#,
    true,
    "string|none ?? string resolves correctly"
)]
#[case(r#"42 ?? 0"#, true, "number ?? number returns number")]
#[case(r#""hello" ?? 42"#, true, "string ?? number is the string")]
#[case(r#"42 ?? "fallback""#, true, "number ?? string is the number")]
#[case(r#"true ?? 0"#, true, "bool ?? number is the bool")]
#[case(r#"true ?? "str""#, true, "bool ?? string is the bool")]
fn test_coalesce_operator(#[case] code: &str, #[case] should_succeed: bool, #[case] desc: &str) {
    let result = check_types_with_builtins(code);
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "{}: Code='{}' Errors={:?}",
        desc,
        code,
        result
    );
}

#[rstest]
#[case("range(3)", true, "number end")]
#[case("range(1, 5)", true, "number start and end")]
#[case("range(1, 10, 2)", true, "number start, end and step")]
#[case(r#"range("a", "z")"#, true, "string start and end")]
#[case(r#"range("a", "z", 2)"#, true, "string start, end and step")]
#[case(r#"range("a", true)"#, false, "bool end")]
#[case(r#"range("a", "z", "b")"#, false, "string step")]
fn test_range_function(#[case] code: &str, #[case] should_succeed: bool, #[case] desc: &str) {
    let result = check_types_with_builtins(code);
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "{}: Code='{}' Errors={:?}",
        desc,
        code,
        result
    );
}

#[rstest]
#[case("1 .. 5", true, "literal number range")]
#[case("let n = 5 | 1 .. n", true, "range with variable end")]
#[case("let s = 1 | let e = 10 | s .. e", true, "range with both variable operands")]
#[case(r#""a" .. "z""#, false, "string .. string: non-number operands")]
#[case(r#""a" .. 5"#, false, "string .. number: left operand is string")]
#[case(r#"1 .. "z""#, false, "number .. string: right operand is string")]
#[case(r#"true .. 5"#, false, "bool .. number: left operand is bool")]
fn test_range_operator(#[case] code: &str, #[case] should_succeed: bool, #[case] desc: &str) {
    let result = check_types_with_builtins(code);
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "{}: Code='{}' Errors={:?}",
        desc,
        code,
        result
    );
}

#[rstest]
#[case("..", true, "standalone recursive selector returns [markdown]")]
#[case(".h1 | ..", true, "recursive selector after selector returns [markdown]")]
fn test_recursive_selector(#[case] code: &str, #[case] should_succeed: bool, #[case] desc: &str) {
    let result = check_types_with_builtins(code);
    assert_eq!(
        result.is_empty(),
        should_succeed,
        "{}: Code='{}' Errors={:?}",
        desc,
        code,
        result
    );
}

/// Regression: `next(arr)["value"]` was type-checked as a 2-argument call to
/// `next` (which only has 0/1-argument overloads) and spuriously failed.
#[rstest]
#[case(r#"def myfirst(arr): if (is_coroutine(arr)): next(arr)["value"] else: arr[0];"#)]
#[case(r#"def myfirst(arr): next(arr)["value"];"#)]
#[case(r#"next(to_coroutine([1]))["value"]"#)]
#[case(r#"let x = next(to_coroutine([1])) | x["value"]"#)]
#[case(r#"def myfirst(arr): get(next(arr), "value");"#)]
#[case(r#"next(to_coroutine([1]))"#)]
fn test_builtin_call_bracket_access_does_not_leak_key_into_overload(#[case] code: &str) {
    let errors = check_types(code);
    assert!(errors.is_empty(), "Code: {}\nErrors: {:?}", code, errors);
}

/// Regression: `print(1, "x", "y")` was silently reinterpreted as `print(1, "x")["y"]`
/// since the bracket-fusion heuristic wasn't limited to `next`/`send`.
#[rstest]
#[case(r#"print(1, "x", "y")"#)]
#[case(r#"print(1, 2, 3)"#)]
fn test_generic_builtin_extra_argument_is_not_treated_as_bracket_key(#[case] code: &str) {
    let errors = check_types(code);
    assert!(
        !errors.is_empty(),
        "Code: {}\nExpected a wrong-arity error, got none",
        code
    );
}

/// Regression: `v[0][:key]` is lowered as `v(0, :key)`, which was mistaken for the
/// range slice `v[0:key]` whenever `v` was not a plain parameter.
#[rstest]
#[case(r#"def f(p): let q = p[:x] | q[0][:name]; | f({x: [{name: 1}]})"#)]
#[case(r#"def f(p): let q = p[:x] | q[0]["name"]; | f({x: [{name: 1}]})"#)]
#[case(r#"def f(p): let q = p[:x] | q[0][:a][:b]; | f({x: [{a: {b: 1}}]})"#)]
#[case(r#"def f(p): let q = p[:x] | if (len(q) > 0): q[0][:name] else: "_"; | f({x: []})"#)]
fn test_chained_bracket_access_is_not_a_slice(#[case] code: &str) {
    let errors = check_types(code);
    assert!(errors.is_empty(), "Code: {}\nErrors: {:?}", code, errors);
}

/// A real range slice must still be checked as a slice.
#[test]
fn test_range_slice_with_non_numeric_bound_is_still_an_error() {
    let errors = check_types(r#"let a = [1, 2, 3] | a[0:true]"#);
    assert!(!errors.is_empty(), "Expected a slice type error, got none");
}

/// Regression: indexing a record literal with a non-literal key is a dynamic dict lookup,
/// not an array access, so it must not force the record to unify with an array.
#[rstest]
#[case(r#"let k = {"a": true, "b": true} | def f(w): k[w] != None;"#)]
#[case(r#"let k = {"a": true, "b": true} | def f(w): if (k[w]): 1 else: 2;"#)]
#[case(r#"def f(w): let k = {"a": true, "b": true} | k[w] == true;"#)]
fn test_record_dynamic_key_access_is_not_an_array_access(#[case] code: &str) {
    let errors = check_types(code);
    assert!(errors.is_empty(), "Code: {}\nErrors: {:?}", code, errors);
}

/// Regression: a bare `break` in `foreach` returns the results collected so far (an array),
/// not `none`, so the loop result is usable as an array afterwards.
#[rstest]
#[case(r#"def f(a): let r = foreach (x, a): if (x == 2): break else: x; | r + [1];"#)]
#[case(r#"def f(a): let r = foreach (x, a): if (x == 2): break; | r + [1];"#)]
fn test_foreach_bare_break_does_not_yield_none(#[case] code: &str) {
    let errors = check_types(code);
    assert!(errors.is_empty(), "Code: {}\nErrors: {:?}", code, errors);
}

/// Regression: a branch returning `{node: None, ...}` must not pin the other branch's
/// (call result) `node` field to `none`.
#[rstest]
#[case(r#"def g(c): {node: {a: 1}, pos: 1}; def f(c): if (c): g(c) else: {node: None, pos: 2};"#)]
#[case(r#"def g(c): {node: {a: 1}, pos: 1}; def f(c): let r = if (c): g(c) else: {node: None, pos: 2} | r[:node];"#)]
fn test_if_branch_record_with_none_field_does_not_pin_other_branch(#[case] code: &str) {
    let errors = check_types(code);
    assert!(errors.is_empty(), "Code: {}\nErrors: {:?}", code, errors);
}

/// Regression: array elements that are records whose same-named fields differ in type
/// (`none` vs a record, number vs string) are mixed elements, like `[none, 1]`, not a
/// unification error.
#[rstest]
#[case(r#"[{a: None}, {a: {b: 1}}]"#)]
#[case(r#"[{a: {b: 1}}, {a: None}]"#)]
#[case(r#"[{a: 1}, {a: "x"}]"#)]
#[case(r#"[{name: "x", default: None}, {name: "y", default: {kind: "num", val: 1}}]"#)]
fn test_array_of_records_with_differing_field_types_is_allowed(#[case] code: &str) {
    let errors = check_types(code);
    assert!(errors.is_empty(), "Code: {}\nErrors: {:?}", code, errors);
}

#[rstest]
#[case::none_vs_record_field(r#"try: {"data": 1, "error": None} catch(e): {"data": None, "error": {"message": "x"}}"#)]
#[case::nested_records(r#"try: {"a": {"b": 1}} catch(e): {"a": {"b": "x"}}"#)]
fn test_try_catch_merges_record_fields_into_unions(#[case] code: &str) {
    assert!(check_types(code).is_empty());
}

#[test]
fn test_try_catch_record_field_union_keeps_each_member() {
    let code = r#"let r = try: {"a": 1} catch(e): {"a": "x"} | r["a"] + true"#;
    assert!(!check_types(code).is_empty());
}

#[rstest]
#[case::mixed_elements(r#"let b = [["x"], "y"] | b | flatten()"#)]
#[case::nested_arrays(r#"[[1], [2, [3]]] | flatten()"#)]
#[case::flat_array(r#"[1, 2] | flatten()"#)]
fn test_flatten_accepts_mixed_and_nested_arrays(#[case] code: &str) {
    let hir = {
        let mut hir = Hir::default();
        hir.add_code(None, code);
        hir
    };
    assert!(TypeChecker::new().check(&hir).is_empty());
}

#[rstest]
#[case::map_over_union_of_arrays(
    r#"def shrink(v): if (is_bool(v)): [false] elif (is_string(v)): [""] else: [];
| def go(x): map(shrink(x), fn(c): [c];);"#
)]
#[case::map_over_array_union_in_branch(r#"let xs = if (true): [1, 2] else: ["a"] | map(xs, fn(c): c;)"#)]
fn test_map_distributes_over_union_of_arrays(#[case] code: &str) {
    assert!(check_types_with_builtins(code).is_empty());
}

#[rstest]
#[case::none_default_param_narrowed_in_else(
    r#"def f(a, idx = None): let i = if (is_none(idx)): [1] else: idx | len(i) + a; | f(1) | f(2, [3])"#
)]
#[case::none_default_param_passed_on(r#"def item(v, checked = None): to_markdown(v) | first() | set_check(checked);"#)]
#[case::set_check_none(r#"to_markdown("- a") | map(set_check(None))"#)]
fn test_none_default_parameter_accepts_other_types(#[case] code: &str) {
    assert!(check_types_with_builtins(code).is_empty());
}

#[rstest]
#[case::symbol_key(r#"def f(xs): first(xs)[:ident];"#)]
#[case::string_key(r#"def f(xs): last(xs)["ident"];"#)]
#[case::index(r#"def f(xs): first(xs)[0];"#)]
fn test_bracket_access_on_a_builtin_call_result(#[case] code: &str) {
    assert!(check_types_with_builtins(code).is_empty());
}

#[test]
fn test_literal_extra_argument_of_a_builtin_is_still_an_arity_error() {
    assert!(!check_types_with_builtins("def f(xs): first(xs, 1);").is_empty());
}

#[rstest]
#[case::default_omitted("def f(a, b = 1): a + b;\n| f(1)")]
#[case::default_none_omitted("def f(a, b = None): a + 1;\n| f(1)")]
#[case::all_defaults_omitted("def f(a = 1, b = 2): a + b;\n| f()")]
#[case::lambda_default("let g = fn(x, y = 1): x + y;\n| g(1)")]
#[case::after_definition_the_input_flows_through("def f(a, b): a + b;\n| f(1)")]
fn test_omitted_default_arguments_are_not_an_arity_error(#[case] code: &str) {
    let errors = check_types(code);
    assert!(errors.is_empty(), "{errors:?}");
}

#[rstest]
#[case::too_many("def f(a, b = 1): a + b;\n| f(1, 2, 3)")]
#[case::too_few_even_with_input("def f(a, b, c = 1): a + b;\n| f()")]
fn test_arity_is_still_checked_with_defaults(#[case] code: &str) {
    assert!(!check_types(code).is_empty());
}

#[rstest]
#[case::records_with_differing_field_types(r#"let l = [{"id": 1}, {"id": None}, {"id": 3}] | len(l)"#)]
#[case::records_passed_to_a_generic_function(r#"let l = [{"id": 1}, {"id": None}] | first(l)"#)]
#[case::pairs_of_different_shapes_with_an_unknown_element(
    r#"def f(s): dict([["k", s], [s, 1], ["arr", [s]], ["nested", {"x": s}]]);"#
)]
fn test_array_of_differently_typed_elements_is_an_array_of_their_union(#[case] code: &str) {
    let errors = check_types_with_builtins(code);
    assert!(errors.is_empty(), "{errors:?}");
}

#[rstest]
#[case::conflict_between_non_neighbours(
    r#"let l = [{"id": None, "name": "a"}, {"name": "b"}, {"id": 1, "name": "c"}] | len(l)"#
)]
#[case::array_field_and_tuple_field(r#"let l = [{"path": ["a", "b"]}, {"path": ["a", "c", 0]}] | len(l)"#)]
fn test_array_literal_of_records_that_differ_only_in_some_pairs(#[case] code: &str) {
    let errors = check_types_with_builtins(code);
    assert!(errors.is_empty(), "{errors:?}");
}

#[rstest]
#[case::none_or_unknown_piped_into_a_function(
    "def g(v): (if (is_none(v)): None else: v) | len() end\n| let r = g([1]) | r + 1"
)]
#[case::try_with_an_unknown_body(r#"let r = try: merge_with({"a": 1}, {"a": 2}, "replace") catch: "error" | r["a"]"#)]
fn test_an_unknown_branch_is_not_pinned_to_the_other_branch(#[case] code: &str) {
    let errors = check_types_with_builtins(code);
    assert!(errors.is_empty(), "{errors:?}");
}

#[rstest]
#[case::unguarded_nullable_field(
    r#"let v = try: {"a": 1} catch(e): {"a": None}; | v["a"] + 1"#,
    false,
    "a field that may be none is not usable as a number"
)]
#[case::not_none_comparison(
    r#"let v = try: {"a": 1} catch(e): {"a": None}; | if (v["a"] != None): v["a"] + 1 else: 0"#,
    true,
    "!= None rules out none in the branch"
)]
#[case::none_comparison_else(
    r#"let v = try: {"a": 1} catch(e): {"a": None}; | if (v["a"] == None): 0 else: v["a"] + 1"#,
    true,
    "== None rules out none in the else branch"
)]
#[case::negated_is_none(
    r#"let v = try: {"a": 1} catch(e): {"a": None}; | if (!is_none(v["a"])): v["a"] + 1 else: 0"#,
    true,
    "!is_none rules out none in the branch"
)]
#[case::and_condition(
    r#"let v = try: {"a": 1} catch(e): {"a": None}; | if (true && v["a"] != None): v["a"] + 1 else: 0"#,
    true,
    "both sides of && hold in the branch"
)]
#[case::else_branch_is_not_guarded(
    r#"let v = try: {"a": 1} catch(e): {"a": None}; | if (v["a"] != None): 0 else: v["a"] + 1"#,
    false,
    "the else branch of != None may still read none"
)]
#[case::union_of_records_unguarded(
    r#"let v = if (true): {"a": 1} else: {"b": "s"}; | v["a"] + 1"#,
    false,
    "a record without the key reads as none"
)]
#[case::union_of_records_key_guard(
    r#"let v = if (true): {"a": 1} else: {"b": "s"}; | if (contains(keys(v), "a")): v["a"] + 1 else: 0"#,
    true,
    "the key test selects the record that has it"
)]
#[case::key_guard_on_closed_record(
    r#"let v = {"a": 1}; | if (contains(keys(v), "zz")): v["zz"] else: 0"#,
    true,
    "a key tested for is not reported as undefined"
)]
#[case::undefined_field_still_reported(
    r#"let v = {"a": 1}; | v["zz"]"#,
    false,
    "an unguarded read of a missing key is reported"
)]
fn test_field_guards(#[case] code: &str, #[case] should_succeed: bool, #[case] description: &str) {
    let result = check_types(code);
    assert_eq!(result.is_empty(), should_succeed, "{description}: errors={result:?}");
}

// A union operand is checked member by member: when every member is valid the result is the union
// of what each member returns, and only a member without an overload is an error.
#[rstest]
#[case::try_add(r#"let x = try: 42 catch: "string"; | x + 1"#)]
#[case::try_multiply(r#"let x = try: 100 catch: "error"; | x * 2"#)]
#[case::if_add(r#"let x = if (true): 42 else: "string"; | x + 1"#)]
#[case::if_multiply(r#"let x = if (false): 100 else: "fail"; | x * 2"#)]
#[case::elif_add(r#"let x = if (true): 1 elif (false): "text" else: 2; | x + 1"#)]
#[case::loop_add(r#"let x = loop: if (true): 1 else: "str";; | x + 1"#)]
#[case::loop_break_add(r#"let x = loop: if (true): break: 42 else: break: "str";; | x + 1"#)]
fn test_union_operand_with_valid_members_is_accepted(#[case] code: &str) {
    let result = check_types(code);
    assert!(result.is_empty(), "every member is valid: {:?}", result);
}

#[test]
fn test_union_operand_with_unsupported_member_is_reported() {
    let result = check_types(r#"let x = if (true): 42 else: "string"; | x - 1"#);
    assert!(!result.is_empty(), "string - number has no overload");
}
