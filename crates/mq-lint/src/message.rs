//! Rule identity and diagnostic message types.
//!
//! Every lint rule is identified by a [`RuleId`] variant and, when it fires,
//! produces a [`LintMessage`] carrying whatever data is needed to render the
//! diagnostic text. Keeping both as enums (rather than free-form strings)
//! means the compiler enforces that every rule has exactly one ID and that
//! every message variant maps to a real rule.

use std::fmt;
use std::str::FromStr;

/// Unique identifier for a lint rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum RuleId {
    /// A variable that is never used.
    UnusedVariable,
    /// A function that is never called.
    UnusedFunction,
    /// An imported module that is never used.
    UnusedImport,
    /// Code after a `break` or `continue`.
    UnreachableCode,
    /// A loop without a `break`.
    InfiniteLoop,
    /// A call to a deprecated function.
    DeprecatedFunctionCall,
    /// A match arm with a pattern already matched earlier.
    DuplicateMatchArm,
    /// A zero-argument function used as a value without `()`.
    UncalledFunction,
    /// A dict literal with the same key more than once.
    DuplicateDictKey,
    /// A module imported more than once.
    DuplicateImport,
    /// A variable that shadows one from an outer scope.
    ShadowVariable,
    /// An `if` expression without an `else` branch.
    MissingElseInExpr,
    /// An `if` condition that is a constant.
    AlwaysTrueCondition,
    /// An assignment to a `let` binding.
    AssignToImmutable,
    /// A function body longer than the configured line limit.
    FunctionTooLong,
    /// A function with more parameters than the configured limit.
    TooManyParams,
    /// Nesting deeper than the configured limit.
    DeeplyNested,
    /// A branch starting with `let`/`var` without `do ... end`.
    BarePipeInBranch,
    /// A match with more arms than the configured limit.
    TooManyMatchArms,
    /// An interpolated string with more expressions than the configured limit.
    ComplexInterpolation,
    /// A `..` followed by a specific selector.
    InefficientSelector,
    /// A recursive `..` selector without a depth limit.
    MissingDepthGuard,
    /// Two selectors piped together that can never both match.
    SelectorAlwaysEmpty,
    /// A module without a doc comment.
    MissingModuleDoc,
    /// A function name also defined in another module.
    AmbiguousQualifiedAccess,
    /// A `var` that is never reassigned.
    PreferLetOverVar,
    /// A nested call that reads better as a pipe.
    PreferPipeStyle,
    /// An `if`/`else` null check expressible with `??`.
    PreferCoalesce,
    /// `x = set(x, key, value)`, which `x[key] = value` writes in place.
    PreferIndexAssignment,
    /// The generic `.h` selector used instead of `.h1` to `.h6`.
    PreferSpecificHeading,
    /// `try ... catch: none`, which is what `?` does.
    RedundantTry,
    /// A name that is not `snake_case`.
    NamingConvention,
    /// A comparison with a boolean literal.
    BooleanComparison,
    /// An `if`/`else` that only returns boolean literals.
    RedundantBooleanLiteral,
    /// An interpolated string containing a single expression.
    UnnecessaryInterpolation,
    /// A function parameter that is never used.
    UnusedParameter,
    /// Concatenation of string literals.
    ConstantStringConcat,
    /// An `if`/`else` with a negated condition.
    NegatedCondition,
    /// A call to a capability-gated function.
    DangerousCapabilityCall,
    /// A source that does not parse. Not a lint rule: it cannot be listed or disabled.
    SyntaxError,
}

impl RuleId {
    /// All known rule IDs.
    pub const ALL: &'static [RuleId] = &[
        RuleId::UnusedVariable,
        RuleId::UnusedFunction,
        RuleId::UnusedImport,
        RuleId::UnreachableCode,
        RuleId::InfiniteLoop,
        RuleId::DeprecatedFunctionCall,
        RuleId::DuplicateMatchArm,
        RuleId::DuplicateDictKey,
        RuleId::UncalledFunction,
        RuleId::DuplicateImport,
        RuleId::ShadowVariable,
        RuleId::MissingElseInExpr,
        RuleId::AlwaysTrueCondition,
        RuleId::AssignToImmutable,
        RuleId::BarePipeInBranch,
        RuleId::FunctionTooLong,
        RuleId::TooManyParams,
        RuleId::DeeplyNested,
        RuleId::TooManyMatchArms,
        RuleId::ComplexInterpolation,
        RuleId::InefficientSelector,
        RuleId::MissingDepthGuard,
        RuleId::SelectorAlwaysEmpty,
        RuleId::MissingModuleDoc,
        RuleId::AmbiguousQualifiedAccess,
        RuleId::PreferLetOverVar,
        RuleId::PreferPipeStyle,
        RuleId::PreferCoalesce,
        RuleId::PreferIndexAssignment,
        RuleId::PreferSpecificHeading,
        RuleId::RedundantTry,
        RuleId::NamingConvention,
        RuleId::BooleanComparison,
        RuleId::RedundantBooleanLiteral,
        RuleId::UnnecessaryInterpolation,
        RuleId::UnusedParameter,
        RuleId::ConstantStringConcat,
        RuleId::NegatedCondition,
        RuleId::DangerousCapabilityCall,
    ];

    /// The rule's `snake_case` identifier, as used in config and CLI flags.
    pub fn as_str(&self) -> &'static str {
        match self {
            RuleId::UnusedVariable => "unused_variable",
            RuleId::UnusedFunction => "unused_function",
            RuleId::UnusedImport => "unused_import",
            RuleId::UnreachableCode => "unreachable_code",
            RuleId::InfiniteLoop => "infinite_loop",
            RuleId::DuplicateMatchArm => "duplicate_match_arm",
            RuleId::DuplicateDictKey => "duplicate_dict_key",
            RuleId::UncalledFunction => "uncalled_function",
            RuleId::DuplicateImport => "duplicate_import",
            RuleId::DeprecatedFunctionCall => "deprecated_function_call",
            RuleId::ShadowVariable => "shadow_variable",
            RuleId::MissingElseInExpr => "missing_else_in_expr",
            RuleId::AlwaysTrueCondition => "always_true_condition",
            RuleId::AssignToImmutable => "assign_to_immutable",
            RuleId::BarePipeInBranch => "bare_pipe_in_branch",
            RuleId::FunctionTooLong => "function_too_long",
            RuleId::TooManyParams => "too_many_params",
            RuleId::DeeplyNested => "deeply_nested",
            RuleId::TooManyMatchArms => "too_many_match_arms",
            RuleId::ComplexInterpolation => "complex_interpolation",
            RuleId::InefficientSelector => "inefficient_selector",
            RuleId::MissingDepthGuard => "missing_depth_guard",
            RuleId::SelectorAlwaysEmpty => "selector_always_empty",
            RuleId::MissingModuleDoc => "missing_module_doc",
            RuleId::AmbiguousQualifiedAccess => "ambiguous_qualified_access",
            RuleId::PreferLetOverVar => "prefer_let_over_var",
            RuleId::PreferPipeStyle => "prefer_pipe_style",
            RuleId::PreferCoalesce => "prefer_coalesce",
            RuleId::PreferIndexAssignment => "prefer_index_assignment",
            RuleId::PreferSpecificHeading => "prefer_specific_heading",
            RuleId::RedundantTry => "redundant_try",
            RuleId::NamingConvention => "naming_convention",
            RuleId::BooleanComparison => "boolean_comparison",
            RuleId::RedundantBooleanLiteral => "redundant_boolean_literal",
            RuleId::UnnecessaryInterpolation => "unnecessary_interpolation",
            RuleId::UnusedParameter => "unused_parameter",
            RuleId::ConstantStringConcat => "constant_string_concat",
            RuleId::NegatedCondition => "negated_condition",
            RuleId::DangerousCapabilityCall => "dangerous_capability_call",
            RuleId::SyntaxError => "syntax_error",
        }
    }
}

impl fmt::Display for RuleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

impl FromStr for RuleId {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        RuleId::ALL
            .iter()
            .copied()
            .find(|id| id.as_str() == s)
            .ok_or_else(|| format!("unknown rule id `{s}`"))
    }
}

/// A diagnostic finding, carrying whatever data its rule needs to render a
/// message and help text. Each variant corresponds to exactly one [`RuleId`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum LintMessage {
    /// A variable that is never used.
    UnusedVariable {
        /// Name of the offending item.
        name: String,
    },
    /// A function that is never called.
    UnusedFunction {
        /// Name of the offending item.
        name: String,
    },
    /// An imported module that is never used.
    UnusedImport {
        /// Name of the offending item.
        name: String,
    },
    /// Code after a `break` or `continue`.
    UnreachableCode {
        /// The `break` or `continue` keyword.
        keyword: String,
    },
    /// A loop without a `break`.
    InfiniteLoop,
    /// A match arm with a pattern already matched earlier.
    DuplicateMatchArm {
        /// The duplicated pattern text.
        pattern: String,
    },
    /// A dict literal with the same key more than once.
    DuplicateDictKey {
        /// The repeated key.
        key: String,
    },
    /// A module imported more than once.
    DuplicateImport {
        /// Name of the offending item.
        name: String,
    },
    /// A zero-argument function used as a value without `()`.
    UncalledFunction {
        /// Name of the offending item.
        name: String,
    },
    /// A call to a deprecated function.
    DeprecatedFunctionCall {
        /// Name of the offending item.
        name: String,
    },
    /// A variable that shadows one from an outer scope.
    ShadowVariable {
        /// Name of the offending item.
        name: String,
    },
    /// An `if` expression without an `else` branch.
    MissingElseInExpr,
    /// An assignment to a `let` binding.
    AssignToImmutable {
        /// Name of the offending item.
        name: String,
    },
    /// A branch starting with `let`/`var` without `do ... end`.
    BarePipeInBranch,
    /// An `if` condition that is a constant.
    AlwaysTrueCondition {
        /// The constant condition value.
        value: String,
    },
    /// A function body longer than the configured line limit.
    FunctionTooLong {
        /// Name of the offending item.
        name: String,
        /// Actual line count.
        line_count: usize,
        /// Configured limit.
        max_lines: usize,
    },
    /// A function with more parameters than the configured limit.
    TooManyParams {
        /// Name of the offending item.
        name: String,
        /// Actual parameter count.
        count: usize,
        /// Configured limit.
        max: usize,
    },
    /// Nesting deeper than the configured limit.
    DeeplyNested {
        /// Actual nesting depth.
        depth: usize,
        /// Configured limit.
        max_depth: usize,
    },
    /// A match with more arms than the configured limit.
    TooManyMatchArms {
        /// Actual arm count.
        arm_count: usize,
        /// Configured limit.
        max_arms: usize,
    },
    /// An interpolated string with more expressions than the configured limit.
    ComplexInterpolation {
        /// Actual expression count.
        expr_count: usize,
        /// Configured limit.
        max_exprs: usize,
    },
    /// A `..` followed by a specific selector.
    InefficientSelector,
    /// A recursive `..` selector without a depth limit.
    MissingDepthGuard,
    /// Two selectors piped together that can never both match.
    SelectorAlwaysEmpty {
        /// The first selector.
        first: String,
        /// The second selector.
        second: String,
    },
    /// A module without a doc comment.
    MissingModuleDoc {
        /// Name of the offending item.
        name: String,
    },
    /// A function name also defined in another module.
    AmbiguousQualifiedAccess {
        /// The ambiguous function name.
        fn_name: String,
        /// The module the call is in.
        this_module: String,
        /// The other module defining the function.
        other_module: String,
    },
    /// A `var` that is never reassigned.
    PreferLetOverVar {
        /// Name of the offending item.
        name: String,
    },
    /// A nested call that reads better as a pipe.
    PreferPipeStyle {
        /// Name of the outer call.
        outer_name: String,
        /// Name of the inner call.
        inner_name: String,
    },
    /// An `if`/`else` null check expressible with `??`.
    PreferCoalesce,
    /// `x = set(x, key, value)`, which `x[key] = value` writes in place.
    PreferIndexAssignment {
        /// Name of the assigned variable.
        name: String,
    },
    /// The generic `.h` selector used instead of `.h1` to `.h6`.
    PreferSpecificHeading,
    /// `try ... catch: none`, which is what `?` does.
    RedundantTry,
    /// A name that is not `snake_case`.
    NamingConvention {
        /// Name of the offending item.
        name: String,
        /// The suggested snake_case name.
        suggested: String,
    },
    /// A comparison with a boolean literal.
    BooleanComparison {
        /// The comparison operator.
        op: String,
        /// The boolean literal compared against.
        bool_val: String,
    },
    /// An `if`/`else` that only returns boolean literals.
    RedundantBooleanLiteral {
        /// The literal returned by the `then` branch.
        then_val: String,
    },
    /// An interpolated string containing a single expression.
    UnnecessaryInterpolation,
    /// A function parameter that is never used.
    UnusedParameter {
        /// Name of the offending item.
        name: String,
    },
    /// Concatenation of string literals.
    ConstantStringConcat,
    /// An `if`/`else` with a negated condition.
    NegatedCondition,
    /// A call to a capability-gated function.
    DangerousCapabilityCall {
        /// Name of the offending item.
        name: String,
        /// The CLI flag that enables the function.
        flag: String,
    },
    /// A source that does not parse.
    SyntaxError {
        /// The parser's error message.
        message: String,
    },
}

impl LintMessage {
    /// The rule that produces this message.
    pub fn rule_id(&self) -> RuleId {
        match self {
            LintMessage::UnusedVariable { .. } => RuleId::UnusedVariable,
            LintMessage::UnusedFunction { .. } => RuleId::UnusedFunction,
            LintMessage::UnusedImport { .. } => RuleId::UnusedImport,
            LintMessage::UnreachableCode { .. } => RuleId::UnreachableCode,
            LintMessage::InfiniteLoop => RuleId::InfiniteLoop,
            LintMessage::DuplicateMatchArm { .. } => RuleId::DuplicateMatchArm,
            LintMessage::DuplicateDictKey { .. } => RuleId::DuplicateDictKey,
            LintMessage::UncalledFunction { .. } => RuleId::UncalledFunction,
            LintMessage::DuplicateImport { .. } => RuleId::DuplicateImport,
            LintMessage::DeprecatedFunctionCall { .. } => RuleId::DeprecatedFunctionCall,
            LintMessage::ShadowVariable { .. } => RuleId::ShadowVariable,
            LintMessage::MissingElseInExpr => RuleId::MissingElseInExpr,
            LintMessage::AlwaysTrueCondition { .. } => RuleId::AlwaysTrueCondition,
            LintMessage::AssignToImmutable { .. } => RuleId::AssignToImmutable,
            LintMessage::BarePipeInBranch => RuleId::BarePipeInBranch,
            LintMessage::FunctionTooLong { .. } => RuleId::FunctionTooLong,
            LintMessage::TooManyParams { .. } => RuleId::TooManyParams,
            LintMessage::DeeplyNested { .. } => RuleId::DeeplyNested,
            LintMessage::TooManyMatchArms { .. } => RuleId::TooManyMatchArms,
            LintMessage::ComplexInterpolation { .. } => RuleId::ComplexInterpolation,
            LintMessage::InefficientSelector => RuleId::InefficientSelector,
            LintMessage::MissingDepthGuard => RuleId::MissingDepthGuard,
            LintMessage::SelectorAlwaysEmpty { .. } => RuleId::SelectorAlwaysEmpty,
            LintMessage::MissingModuleDoc { .. } => RuleId::MissingModuleDoc,
            LintMessage::AmbiguousQualifiedAccess { .. } => RuleId::AmbiguousQualifiedAccess,
            LintMessage::PreferLetOverVar { .. } => RuleId::PreferLetOverVar,
            LintMessage::PreferPipeStyle { .. } => RuleId::PreferPipeStyle,
            LintMessage::PreferCoalesce => RuleId::PreferCoalesce,
            LintMessage::PreferIndexAssignment { .. } => RuleId::PreferIndexAssignment,
            LintMessage::PreferSpecificHeading => RuleId::PreferSpecificHeading,
            LintMessage::RedundantTry => RuleId::RedundantTry,
            LintMessage::NamingConvention { .. } => RuleId::NamingConvention,
            LintMessage::BooleanComparison { .. } => RuleId::BooleanComparison,
            LintMessage::RedundantBooleanLiteral { .. } => RuleId::RedundantBooleanLiteral,
            LintMessage::UnnecessaryInterpolation => RuleId::UnnecessaryInterpolation,
            LintMessage::UnusedParameter { .. } => RuleId::UnusedParameter,
            LintMessage::ConstantStringConcat => RuleId::ConstantStringConcat,
            LintMessage::NegatedCondition => RuleId::NegatedCondition,
            LintMessage::DangerousCapabilityCall { .. } => RuleId::DangerousCapabilityCall,
            LintMessage::SyntaxError { .. } => RuleId::SyntaxError,
        }
    }

    /// Suggested fix text, if the rule has one.
    pub fn help(&self) -> Option<String> {
        match self {
            LintMessage::UnusedVariable { name } => Some(format!("if this is intentional, prefix with `_`: `_{name}`")),
            LintMessage::UnusedFunction { .. } => Some("remove it if it is not needed".to_string()),
            LintMessage::UnusedImport { name } => {
                Some(format!("remove `import \"{name}\"` or use it with `{name}::function`"))
            }
            LintMessage::UnreachableCode { .. } => {
                Some("remove or move this code before the `break`/`continue`".to_string())
            }
            LintMessage::InfiniteLoop => Some("add a `break` expression to exit the loop".to_string()),
            LintMessage::DuplicateMatchArm { .. } => {
                Some("remove or merge this arm with the earlier identical pattern".to_string())
            }
            LintMessage::DuplicateDictKey { .. } => {
                Some("only the last value is kept; remove or rename one of the keys".to_string())
            }
            LintMessage::UncalledFunction { name } => Some(format!("write `{name}()` to call it")),
            LintMessage::DuplicateImport { .. } => {
                Some("remove or merge this import with the earlier identical pattern".to_string())
            }
            LintMessage::DeprecatedFunctionCall { name } => Some(format!(
                "deprecated function `{name}`; consider using an alternative or removing the call"
            )),
            LintMessage::ShadowVariable { .. } => Some("consider renaming to avoid confusion".to_string()),
            LintMessage::AssignToImmutable { name } => Some(format!("declare `{name}` with `var` instead of `let`")),
            LintMessage::BarePipeInBranch => Some("wrap the branch in `do ... end` so `|` stays inside it".to_string()),
            LintMessage::MissingElseInExpr => {
                Some("add `else: <expr>` to provide a value for the false branch".to_string())
            }
            LintMessage::AlwaysTrueCondition { .. } => {
                Some("replace the `if` with the branch that will always execute".to_string())
            }
            LintMessage::FunctionTooLong { .. } => {
                Some("consider splitting into smaller, focused helper functions".to_string())
            }
            LintMessage::TooManyParams { .. } => {
                Some("consider grouping related parameters or using default arguments".to_string())
            }
            LintMessage::DeeplyNested { .. } => {
                Some("reduce nesting by extracting code into helper functions".to_string())
            }
            LintMessage::TooManyMatchArms { .. } => {
                Some("consider refactoring into helper functions or a lookup table".to_string())
            }
            LintMessage::ComplexInterpolation { .. } => {
                Some("consider extracting parts into intermediate `let` bindings for readability".to_string())
            }
            LintMessage::InefficientSelector => {
                Some("use the specific selector directly (e.g. replace `.. | .h1` with `.h1`)".to_string())
            }
            LintMessage::MissingDepthGuard => Some(
                "consider adding a depth limit, e.g. `.. | select(.depth <= 3)`, \
                 to avoid traversing the entire document"
                    .to_string(),
            ),
            LintMessage::SelectorAlwaysEmpty { .. } => {
                Some("remove one of the selectors, or replace the pipe with a different query".to_string())
            }
            LintMessage::MissingModuleDoc { name } => Some(format!("add a `#` doc comment above `module {name}:`")),
            LintMessage::AmbiguousQualifiedAccess {
                fn_name, this_module, ..
            } => Some(format!(
                "use a fully qualified call (e.g. `{this_module}::{fn_name}()`) to avoid ambiguity"
            )),
            LintMessage::PreferLetOverVar { name } => Some(format!("change `var {name}` to `let {name}`")),
            LintMessage::PreferPipeStyle { outer_name, inner_name } => {
                Some(format!("rewrite as `... | {inner_name}() | {outer_name}()`"))
            }
            LintMessage::PreferCoalesce => Some("rewrite as `<value> ?? <fallback>`".to_string()),
            LintMessage::PreferIndexAssignment { name } => Some(format!("rewrite as `{name}[<key>] = <value>`")),
            LintMessage::PreferSpecificHeading => {
                Some("using `.h1`–`.h6` makes the intended heading level explicit".to_string())
            }
            LintMessage::RedundantTry => Some("rewrite as `<expr>?`".to_string()),
            LintMessage::NamingConvention { suggested, .. } => Some(format!("rename to `{suggested}`")),
            LintMessage::BooleanComparison { op, bool_val } => Some(
                match (op.as_str(), bool_val.as_str()) {
                    ("==", "true") => "use the value directly instead of `== true`",
                    ("==", "false") => "use `!` prefix instead of `== false`",
                    ("!=", "true") => "use `!` prefix instead of `!= true`",
                    ("!=", "false") => "use the value directly instead of `!= false`",
                    _ => "simplify this boolean comparison",
                }
                .to_string(),
            ),
            LintMessage::RedundantBooleanLiteral { then_val } => Some(
                if then_val == "true" {
                    "replace `if (cond): true else: false` with just `cond`"
                } else {
                    "replace `if (cond): false else: true` with `not(cond)` or `!(cond)`"
                }
                .to_string(),
            ),
            LintMessage::UnnecessaryInterpolation => {
                Some("replace `s\"${x}\"` with just `x` (no interpolation needed)".to_string())
            }
            LintMessage::UnusedParameter { name } => {
                Some(format!("if this is intentional, prefix with `_`: `_{name}`"))
            }
            LintMessage::ConstantStringConcat => Some("combine the string literals into a single string".to_string()),
            LintMessage::NegatedCondition => {
                Some("invert the condition and swap the `then` and `else` branches".to_string())
            }
            LintMessage::DangerousCapabilityCall { flag, .. } => Some(format!(
                "review this call before enabling `{flag}`; if the code came from an untrusted or \
                 HTTP-imported module, avoid granting the flag process-wide"
            )),
            LintMessage::SyntaxError { .. } => None,
        }
    }
}

impl fmt::Display for LintMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LintMessage::UnusedVariable { name } => write!(f, "unused variable `{name}`"),
            LintMessage::UnusedFunction { name } => write!(f, "unused function `{name}`"),
            LintMessage::UnusedImport { name } => write!(f, "imported module `{name}` is never used"),
            LintMessage::UnreachableCode { keyword } => write!(f, "unreachable code after `{keyword}`"),
            LintMessage::InfiniteLoop => write!(f, "loop without `break` may run forever"),
            LintMessage::DuplicateMatchArm { pattern } => write!(f, "duplicate match arm pattern `{pattern}`"),
            LintMessage::DuplicateDictKey { key } => write!(f, "duplicate dict key `{key}`"),
            LintMessage::UncalledFunction { name } => write!(f, "function `{name}` is used as a value, not called"),
            LintMessage::DuplicateImport { name } => write!(f, "duplicate import of module `{name}`"),
            LintMessage::DeprecatedFunctionCall { name } => {
                write!(f, "call to deprecated function `{name}`")
            }
            LintMessage::ShadowVariable { name } => {
                write!(f, "variable `{name}` shadows a variable in an outer scope")
            }
            LintMessage::AssignToImmutable { name } => write!(f, "cannot assign to immutable variable `{name}`"),
            LintMessage::BarePipeInBranch => write!(
                f,
                "branch binds a variable without `do ... end`, so a following `|` applies to the whole `if`"
            ),
            LintMessage::MissingElseInExpr => {
                write!(
                    f,
                    "`if` expression is missing an `else` branch (evaluates to `none` on false)"
                )
            }
            LintMessage::AlwaysTrueCondition { value } => {
                write!(f, "condition is always `{value}`, so this branch is never/always taken")
            }
            LintMessage::FunctionTooLong {
                name,
                line_count,
                max_lines,
            } => {
                write!(f, "function `{name}` is {line_count} lines long (limit: {max_lines})")
            }
            LintMessage::TooManyParams { name, count, max } => {
                write!(f, "function `{name}` has {count} parameters (limit: {max})")
            }
            LintMessage::DeeplyNested { depth, max_depth } => {
                write!(f, "nesting depth {depth} exceeds the limit of {max_depth}")
            }
            LintMessage::TooManyMatchArms { arm_count, max_arms } => {
                write!(f, "match expression has {arm_count} arms (limit: {max_arms})")
            }
            LintMessage::ComplexInterpolation { expr_count, max_exprs } => {
                write!(
                    f,
                    "interpolated string has {expr_count} interpolated expressions (limit: {max_exprs})"
                )
            }
            LintMessage::InefficientSelector => write!(f, "inefficient selector: `..` followed by a specific selector"),
            LintMessage::MissingDepthGuard => write!(f, "`..` (recursive selector) used without a depth guard"),
            LintMessage::SelectorAlwaysEmpty { first, second } => {
                write!(f, "`{first} | {second}` can never match: a node can't be both")
            }
            LintMessage::MissingModuleDoc { name } => write!(f, "module `{name}` has no documentation comment"),
            LintMessage::AmbiguousQualifiedAccess {
                fn_name, other_module, ..
            } => {
                write!(f, "function `{fn_name}` is also defined in module `{other_module}`")
            }
            LintMessage::PreferLetOverVar { name } => {
                write!(f, "`{name}` is never reassigned; prefer `let` over `var`")
            }
            LintMessage::PreferPipeStyle { outer_name, inner_name } => {
                write!(
                    f,
                    "nested call `{outer_name}({inner_name}(...))` reads better as a pipe"
                )
            }
            LintMessage::PreferCoalesce => {
                write!(
                    f,
                    "`if`/`else` null-check can be simplified using the `??` coalesce operator"
                )
            }
            LintMessage::PreferIndexAssignment { name } => {
                write!(
                    f,
                    "`{name} = set({name}, ...)` copies the collection when `{name}` is captured; `{name}[key] = value` updates it in place"
                )
            }
            LintMessage::PreferSpecificHeading => {
                write!(f, "prefer a specific heading level selector (`.h1`–`.h6`) over `.h`")
            }
            LintMessage::RedundantTry => {
                write!(
                    f,
                    "`try: ... catch: none` is equivalent to the `?` error-suppression operator"
                )
            }
            LintMessage::NamingConvention { name, .. } => write!(f, "`{name}` should be written in snake_case"),
            LintMessage::BooleanComparison { bool_val, .. } => {
                write!(f, "unnecessary comparison with boolean literal `{bool_val}`")
            }
            LintMessage::RedundantBooleanLiteral { .. } => {
                write!(
                    f,
                    "redundant boolean literal in `if`/`else`, the condition already is the result"
                )
            }
            LintMessage::UnnecessaryInterpolation => {
                write!(
                    f,
                    "unnecessary string interpolation: the expression can be used directly"
                )
            }
            LintMessage::UnusedParameter { name } => write!(f, "unused parameter `{name}`"),
            LintMessage::ConstantStringConcat => {
                write!(f, "concatenating string literals can be written as a single string")
            }
            LintMessage::NegatedCondition => {
                write!(
                    f,
                    "negated condition in `if`/`else`, consider swapping the branches and inverting the condition"
                )
            }
            LintMessage::DangerousCapabilityCall { name, flag } => {
                write!(
                    f,
                    "call to capability-gated function `{name}` (requires `{flag}` at runtime)"
                )
            }
            LintMessage::SyntaxError { message } => write!(f, "{message}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_id_round_trips_through_str() {
        for id in RuleId::ALL {
            assert_eq!(id.as_str().parse::<RuleId>().unwrap(), *id);
        }
    }

    #[test]
    fn rule_id_from_str_rejects_unknown() {
        assert!("not_a_real_rule".parse::<RuleId>().is_err());
    }

    #[test]
    fn message_rule_id_matches_intent() {
        let msg = LintMessage::UnusedVariable { name: "x".to_string() };
        assert_eq!(msg.rule_id(), RuleId::UnusedVariable);
        assert_eq!(msg.to_string(), "unused variable `x`");
        assert!(msg.help().unwrap().contains("_x"));
    }
}
