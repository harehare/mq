<h1 align="center">mq-lint</h1>

Static analysis linter for the mq language.

`mq-lint` analyses mq programs by walking the HIR (High-level Intermediate Representation) and reporting diagnostics across six categories: correctness, style, complexity, selector, module, and security.

## Usage

### As a Library

```rust
use mq_lint::{Linter, LintContext, LintConfig};
use mq_hir::Hir;

// Build the HIR from mq source code
let mut hir = Hir::default();
let (source_id, _) = hir.add_code(None, "let x = .h1;");

// Configure and run the linter
let config = LintConfig::default();
let ctx = LintContext::new(&hir, source_id, &config);
let linter = Linter::with_default_rules();
let diagnostics = linter.run(&ctx);

for d in diagnostics {
    eprintln!("[{}] {}: {}", d.severity, d.rule_id(), d.message());
    if let Some(help) = d.help() {
        eprintln!("  help: {}", help);
    }
}
```

Each diagnostic's `rule_id()` and `message()` are derived from `d.kind`, a [`LintMessage`](src/message.rs) enum with one variant per rule. Rule identity (`RuleId`) and message text are both enums rather than free-form strings, so adding or renaming a rule is a compile-time-checked change in one place (`src/message.rs`).

### Applying Fixes

Some rules (marked "Fixable" in the tables below) attach a [`Fix`](src/fix.rs) that a caller can resolve against the original source and apply:

```rust
let code = "s\"${x}\"";
let edits: Vec<_> = diagnostics
    .iter()
    .filter_map(|d| d.fix.as_ref().and_then(|fix| fix.resolve(code)))
    .collect();
let fixed = mq_lint::fix::apply_edits(code, &edits);
```

A `Fix` only records source ranges (not text), so it stays independent of any one source string until `resolve` is called. The same diagnostics can be resolved against the CLI's file contents or the language server's in-editor buffer.

### As a CLI

Build with the `cli` feature to get the `mq-lint` binary (also invocable as `mq lint` if placed on your `PATH`, see [External Subcommands](https://mqlang.org/book/start/external_subcommands.html)):

```bash
cargo install --path crates/mq-lint --features cli
```

```bash
mq-lint script.mq
mq-lint script.mq another.mq          # lint multiple files
echo "let x = .h1" | mq-lint           # read from stdin
mq-lint --disable naming_convention script.mq
mq-lint --min-severity warn script.mq # only show warn/error diagnostics
mq-lint --list-rules                  # print all rule IDs and their severity
mq-lint --fix script.mq               # rewrite the file, applying every fixable diagnostic
echo "let x = .h1" | mq-lint --fix     # write the fixed code to stdout
mq-lint --format json script.mq       # a single JSON array of diagnostics
mq-lint --format markdown script.mq   # a Markdown table, for PR descriptions or comments
mq-lint --format sarif script.mq      # SARIF 2.1.0 JSON, e.g. for github/codeql-action/upload-sarif
mq-lint --format github script.mq     # GitHub Actions ::error/::warning/::notice annotations
```

Exits with a non-zero status if any diagnostic (at or above `--min-severity`) was reported. `--fix` only
rewrites diagnostics that have a machine-applicable fix (see "Fixable" in the rules tables below); it then
reports any remaining diagnostics as usual.

### CI Integration

`--format` controls how diagnostics are rendered, independent of the rules and severities selected above:

- `text` (default): human-readable Credo-style report.
- `json`: a single JSON array of diagnostics across every linted file, each with `file`, `severity`, `rule`,
  `message`, `help`, and an optional `range`.
- `markdown`: a Markdown table of diagnostics, suitable for pasting into a PR description or comment.
- `sarif`: a single SARIF 2.1.0 log covering every linted file, suitable for
  [`github/codeql-action/upload-sarif`](https://github.com/github/codeql-action/tree/main/upload-sarif) or any other
  SARIF-consuming tool.
- `github`: one `::error file=...,line=...,col=...,title=...::message` (or `::warning`/`::notice`, depending on
  severity) workflow-command line per diagnostic, which GitHub Actions renders as inline PR annotations.

```yaml
# .github/workflows/lint.yml
- run: mq-lint --format sarif $(git ls-files '*.mq') > mq-lint.sarif
- uses: github/codeql-action/upload-sarif@v3
  with:
    sarif_file: mq-lint.sarif

# or, for inline annotations without a SARIF upload:
- run: mq-lint --format github $(git ls-files '*.mq')
```

### Disabling Rules

```rust
use mq_lint::RuleId;

let mut config = LintConfig::default();
config.disable_rule(RuleId::NamingConvention);
config.disable_rule(RuleId::ShadowVariable);
```

### Adjusting Complexity Thresholds

```rust
let mut config = LintConfig::default();
config.complexity.function_max_lines = 80;
config.complexity.max_params = 6;
config.complexity.max_nesting_depth = 5;
config.complexity.max_match_arms = 20;
config.complexity.max_interpolation_exprs = 4;
```

## Rules

### Correctness

| Rule ID                 | Severity | Fixable | Description                                                                    |
| ----------------------- | -------- | ------- | ------------------------------------------------------------------------------ |
| `unused_variable`       | warn     | ✓       | `let`/`var` variable declared but never referenced                             |
| `unused_function`       | warn     |         | `def` function defined but never called (public ones in modules exempt; a `_` prefix does not silence it) |
| `unused_import`         | warn     |         | `import` module declared but never accessed                                    |
| `unused_parameter`      | warn     | ✓       | Function parameter declared but never referenced                               |
| `unreachable_code`      | error    |         | Code following `break`/`continue` that can never execute                       |
| `infinite_loop`         | warn     |         | `loop` body without a `break`                                                  |
| `duplicate_match_arm`   | error    |         | Same pattern appears more than once in a `match`                               |
| `duplicate_dict_key`    | warn     |         | Same key appears more than once in a dict literal, so only the last value is kept |
| `shadow_variable`       | warn     |         | Variable re-declared in an inner scope with the same name as an outer variable |
| `missing_else_in_expr`  | warn     |         | `if` expression with no `else` branch (evaluates to `none` on false)           |
| `always_true_condition` | warn     |         | `if` condition is a literal `true` or `false`                                  |
| `assign_to_immutable`   | error    |         | Assignment (`=`, `+=`, `x[k] = ...`) to a `let` binding                        |
| `bare_pipe_in_branch`   | warn     |         | `if`/`elif`/`else` branch starting with `let`/`var` without `do ... end`, so a following `\|` applies to the whole `if` |
| `deprecated_function_call` | warn   |         | Call to a function marked deprecated                                           |
| `duplicate_import`      | error    |         | Same module imported more than once                                            |
| `uncalled_function`     | warn     |         | Zero-argument function used as a value without `()`, such as `x < infinite` |

"Fixable" rules can be auto-corrected with `mq-lint --fix` or their language server quick fix.

**Example: `unused_variable`**

```mq
let x = .h1;  # warn: x is never used
.text
```

**Example: `unused_parameter`**

```mq
def greet(name, unused): s"Hello ${name}";  # warn: unused is never used
```

**Example: `missing_else_in_expr`**

```mq
if (.h1): "heading"  # warn: no else branch, produces `none` when condition is false
```

**Example: `always_true_condition`**

```mq
if (true): 1 else: 2;  # warn: condition is always `true`
```

### Style / Best Practices

| Rule ID                     | Severity | Fixable | Description                                                          |
| --------------------------- | -------- | ------- | --------------------------------------------------------------------- |
| `prefer_let_over_var`       | warn     | ✓       | `var` variable never reassigned, prefer `let`                        |
| `naming_convention`         | style    |         | Function or variable name is not `snake_case`                        |
| `boolean_comparison`        | style    | ✓       | `x == true` → `x`, `x == false` → `not(x)`                           |
| `redundant_boolean_literal` | style    | ✓       | `if (cond): true else: false` simplifies to `cond`                   |
| `prefer_specific_heading`   | style    |         | `.h` without a level, prefer `.h1`–`.h6`                             |
| `prefer_coalesce`           | style    | ✓       | `if (x == none): fallback else: x` simplifies to `x ?? fallback`     |
| `prefer_index_assignment`   | style    |         | `x = set(x, k, v)` copies a captured collection; `x[k] = v` updates it in place |
| `prefer_pipe_style`         | style    |         | Nested unary call `f(g(x))` reads better as a pipe `x \| g() \| f()` |
| `redundant_try`             | style    | ✓       | `try: ... catch: none` is exactly what the `?` operator does         |
| `unnecessary_interpolation` | style    | ✓       | `s"${x}"` (a single interpolation, nothing else) → `x`               |
| `constant_string_concat`    | style    | ✓       | `"a" + "b"` (both literals) → `"ab"`                                 |
| `negated_condition`         | style    |         | `if (!cond): a else: b` reads better with the branches swapped       |

"Fixable" rules can be auto-corrected with `mq-lint --fix` or their language server quick fix.

**Example: `prefer_let_over_var`**

```mq
# Before (warn): x is never reassigned
var x = .h1
| x | to_text

# After
let x = .h1
| x | to_text
```

**Example: `boolean_comparison`**

```mq
if (.checked == true): "yes"   # style: simplify to `if (.checked): "yes"`
```

**Example: `redundant_boolean_literal`**

```mq
if (.h1): true else: false;  # style: simplify to `.h1`
```

**Example: `prefer_coalesce`**

```mq
if (.value == none): "default" else: .value  # style: simplify to `.value ?? "default"`
```

**Example: `prefer_pipe_style`**

```mq
to_text(upcase(x))  # style: rewrite as `x | upcase() | to_text()`
```

**Example: `redundant_try`**

```mq
try: get("x") catch: none  # style: rewrite as `get("x")?`
```

**Example: `unnecessary_interpolation`**

```mq
s"${.h1}"  # style: rewrite as `.h1`, no interpolation needed for a single expr
```

**Example: `constant_string_concat`**

```mq
"hello" + " world"  # style: rewrite as `"hello world"`
```

### Complexity

| Rule ID                 | Default Threshold | Description                                             |
| ----------------------- | ----------------- | ------------------------------------------------------- |
| `function_too_long`     | 50 lines          | `def` body exceeds the line limit                       |
| `too_many_params`       | 5 params          | Function has too many parameters                        |
| `deeply_nested`         | depth 4           | `if`/`match`/`loop`/`foreach` nesting exceeds the limit |
| `too_many_match_arms`   | 15 arms           | `match` expression has too many arms                    |
| `complex_interpolation` | 3 expressions     | Interpolated string has too many `${...}` parts         |

**Example: `complex_interpolation`**

```mq
# warn: 4 interpolated expressions exceeds the default limit of 3
s"${.h1} ${.h2} ${.h3} ${.h4}"
```

### Selector

| Rule ID                   | Severity | Description                                                                        |
| ------------------------- | -------- | ---------------------------------------------------------------------------------- |
| `inefficient_selector`    | perf     | `..` followed by a specific selector, use the specific selector directly           |
| `missing_depth_guard`     | warn     | `..` (recursive selector) used without any `.depth`/`.level` guard                 |
| `prefer_specific_heading` | style    | `.h` selector without a level, prefer `.h1`–`.h6`                                  |
| `selector_always_empty`   | warn     | Adjacent selectors that can never both match (e.g. `.h1 \| .h2`, `.todo \| .done`) |

**Example: `inefficient_selector`**

```mq
# Before (perf): .. traverses the whole document then filters to h1
.. | .h1

# After
.h1
```

**Example: `missing_depth_guard`**

```mq
..  # warn: no depth guard, may traverse the entire document
```

**Example: `selector_always_empty`**

```mq
.h1 | .h2  # warn: a heading already filtered to level 1 can never also be level 2
```

### Module

| Rule ID                      | Severity | Description                                                   |
| ---------------------------- | -------- | ------------------------------------------------------------- |
| `missing_module_doc`         | style    | `module` declaration has no documentation comment             |
| `ambiguous_qualified_access` | warn     | Same function name is defined in more than one `module` block |

**Example: `missing_module_doc`**

```mq
module a: def foo(): 1; end  # style: module `a` has no documentation comment
```

**Example: `ambiguous_qualified_access`**

```mq
# warn: `foo` is defined in both `a` and `b`, qualify the call to avoid ambiguity
module a: def foo(): 1; end
| module b: def foo(): 2; end
```

### Security

| Rule ID                      | Severity | Description                                                                                |
| ----------------------------- | -------- | --------------------------------------------------------------------------------------------- |
| `dangerous_capability_call`  | warn     | Call to a capability-gated builtin (`http`, `read_file`, `read_file_bytes`, `open_file`, `file_size`, `write_file`, `mkdir`, `system`, `env`) |

**Example: `dangerous_capability_call`**

```mq
# warn: call to capability-gated function `http` (requires `--allow-net` at runtime)
http(:get, "https://example.com")
```

This rule is especially useful for reviewing HTTP-imported third-party modules before enabling
`--allow-net`/`--allow-read`/`--allow-write`, since those flags apply process-wide to every module
in the query, including transitively imported ones.

## Support

- 🐛 [Report bugs](https://github.com/harehare/mq/issues)
- 💡 [Request features](https://github.com/harehare/mq/issues)
- 📖 [Read the documentation](https://mqlang.org/book/)

## License

Licensed under the MIT License.
