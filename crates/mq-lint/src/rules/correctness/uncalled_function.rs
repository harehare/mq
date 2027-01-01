use crate::{Diagnostic, LintContext, LintMessage, LintRule, RuleId, Severity};
use mq_hir::{Symbol, SymbolId, SymbolKind};

/// Reports a zero-argument function used as a value without `()`, such as `x < infinite`.
///
/// Outside a pipeline step the name is the function itself, so comparisons and predicates
/// silently see a function instead of its result. User functions are only reported as
/// operands, since passing one as a callback is valid.
pub struct UncalledFunction;

impl LintRule for UncalledFunction {
    fn id(&self) -> RuleId {
        RuleId::UncalledFunction
    }

    fn severity(&self) -> Severity {
        Severity::Warn
    }

    fn check(&self, ctx: &LintContext<'_>) -> Vec<Diagnostic> {
        ctx.all_symbols()
            .filter_map(|(id, s)| {
                if !matches!(s.kind, SymbolKind::Ref) || !is_uncalled(ctx, id, s) {
                    return None;
                }

                let name = s.value.as_deref()?.to_string();
                let mut d = Diagnostic::new(LintMessage::UncalledFunction { name }, self.severity());
                if let Some(range) = s.source.text_range {
                    d = d.with_range(range);
                }
                Some(d)
            })
            .collect()
    }
}

fn is_uncalled(ctx: &LintContext<'_>, id: SymbolId, symbol: &Symbol) -> bool {
    let Some(parent) = symbol.parent.and_then(|id| ctx.hir.symbol(id)) else {
        return false;
    };
    let Some(target) = ctx.hir.resolve_reference_symbol(id).and_then(|id| ctx.hir.symbol(id)) else {
        return false;
    };

    if !matches!(&target.kind, SymbolKind::Function(params) if params.is_empty()) {
        return false;
    }

    match parent.kind {
        SymbolKind::BinaryOp | SymbolKind::UnaryOp | SymbolKind::Assign => true,
        SymbolKind::Call | SymbolKind::Array => ctx.hir.is_builtin_symbol(target),
        // A dict value hangs off its key symbol.
        SymbolKind::Symbol | SymbolKind::String => {
            ctx.hir.is_builtin_symbol(target)
                && parent
                    .parent
                    .and_then(|id| ctx.hir.symbol(id))
                    .is_some_and(|dict| matches!(dict.kind, SymbolKind::Dict))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use mq_hir::Hir;
    use rstest::rstest;

    use super::*;
    use crate::{LintConfig, LintContext};

    fn check(code: &str) -> Vec<Diagnostic> {
        let mut hir = Hir::default();
        let (source_id, _, _) = hir.add_code(None, code);
        let config = LintConfig::default();
        let ctx = LintContext::new(&hir, source_id, &config);
        UncalledFunction.check(&ctx)
    }

    #[rstest]
    #[case("1 < infinite", "infinite")]
    #[case("nan + 1", "nan")]
    #[case("-infinite", "infinite")]
    #[case("is_nan(nan)", "nan")]
    #[case("[nan]", "nan")]
    #[case(r#"{"a": now}"#, "now")]
    #[case("{a: now}", "now")]
    #[case("var a = 0 | a += nan", "nan")]
    #[case("if (nan == 1): 2 else: 3", "nan")]
    #[case("def one(): 1; | one + 1", "one")]
    fn detects_uncalled_function(#[case] code: &str, #[case] name: &str) {
        let diags = check(code);
        assert_eq!(diags.len(), 1, "{code}");
        assert!(diags[0].message().contains(name));
    }

    #[rstest]
    #[case("nan")]
    #[case("1 | nan")]
    #[case("1 < infinite()")]
    #[case("is_nan(nan())")]
    #[case("def f(): nan; | f()")]
    #[case("let x = 1 | [x]")]
    #[case("let nan = 1 | nan + 1")]
    #[case("def f(now): now + 1; | f(2)")]
    #[case(r#"map(["a"], upcase)"#)]
    #[case("def one(): 1; | [one]")]
    #[case("def apply(f): f(); def one(): 1; | apply(one)")]
    #[case("if (true): nan else: infinite")]
    #[case("1 + (2 | nan)")]
    fn no_diagnostic(#[case] code: &str) {
        let diags = check(code);
        assert!(diags.is_empty(), "{code}: {diags:?}");
    }
}
