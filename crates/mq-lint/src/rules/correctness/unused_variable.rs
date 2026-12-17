use rustc_hash::FxHashSet;

use crate::rules::is_interpolation_embed;
use crate::{Diagnostic, Fix, LintContext, LintMessage, LintRule, RuleId, Severity};
use mq_hir::SymbolKind;

/// Reports variables that are never used.
pub struct UnusedVariable;

impl LintRule for UnusedVariable {
    fn id(&self) -> RuleId {
        RuleId::UnusedVariable
    }

    fn severity(&self) -> Severity {
        Severity::Warn
    }

    fn check(&self, ctx: &LintContext<'_>) -> Vec<Diagnostic> {
        // Build a set of all names referenced by Ref/Ident/Call symbols.
        let used_names: FxHashSet<&str> = ctx
            .all_symbols()
            .filter(|(_, s)| matches!(s.kind, SymbolKind::Ref | SymbolKind::Ident | SymbolKind::Call))
            .filter_map(|(_, s)| s.value.as_deref())
            .collect();

        ctx.all_symbols()
            .filter(|(_, s)| matches!(s.kind, SymbolKind::Variable))
            .filter_map(|(_, sym)| {
                let name = sym.value.as_deref()?;
                // Variables prefixed with `_` are intentionally unused
                if name.starts_with('_') {
                    return None;
                }
                // An interpolation embed is itself a reference, not a declaration, so it can't be
                // "unused" or renamed.
                if is_interpolation_embed(ctx, sym) {
                    return None;
                }
                if used_names.contains(name) || ctx.is_annotation_used(sym) {
                    return None;
                }
                let mut d = Diagnostic::new(LintMessage::UnusedVariable { name: name.to_string() }, self.severity());
                if let Some(range) = sym.source.text_range {
                    d = d.with_range(range).with_fix(Fix::literal(range, format!("_{name}")));
                }
                Some(d)
            })
            .collect()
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
        UnusedVariable.check(&ctx)
    }

    #[rstest]
    #[case("let x = .h1", "unused variable `x`")]
    #[case("let my_var = .h2", "unused variable `my_var`")]
    fn detects_unused_variable(#[case] code: &str, #[case] msg: &str) {
        let diags = check(code);
        assert_eq!(diags.len(), 1);
        assert!(diags[0].message().contains(msg));
    }

    #[rstest]
    #[case("let x = .h1 | x")]
    #[case("let _x = .h1")]
    #[case("let _ignored = .h1")]
    #[case(r#"s"${x}""#)]
    #[case(r#"let x = 1 | s"${x}""#)]
    #[case(r#"let x = 1 | "a\(x)""#)]
    #[case(r#"let x = 1 | "\("a" + x)""#)]
    #[case(r#"let x = 1 | let y = 2 | "\(x + y)""#)]
    #[case("let a = [1, 2, 3] | [...a]")]
    #[case("let base = {x: 1} | {...base, y: 2}")]
    fn no_diagnostic(#[case] code: &str) {
        let diags = check(code);
        assert_eq!(diags.len(), 0);
    }

    #[test]
    fn multiline_annotation_counts_as_use() {
        let code = "let table = 1\n# @parametrize([\n#   [table]\n# ])\ndef test_a(x): x;";
        let mut hir = Hir::default();
        let (source_id, _, _) = hir.add_code(None, code);
        let config = LintConfig::default();
        let ctx = LintContext::new(&hir, source_id, &config).with_source_text(code);
        assert!(UnusedVariable.check(&ctx).is_empty());
        assert_eq!(check(code).len(), 1);
    }

    #[rstest]
    #[case("let helper = 1\n# @tags(helper)\ndef test_a(): 1;")]
    #[case("let data = 1\ndef f(): let data = 2 | 0;\n# @parametrize([[data]])\ndef test_a(x): x;")]
    fn annotation_does_not_hide_unused(#[case] code: &str) {
        let mut hir = Hir::default();
        let (source_id, _, _) = hir.add_code(None, code);
        let config = LintConfig::default();
        let ctx = LintContext::new(&hir, source_id, &config).with_source_text(code);
        assert_eq!(UnusedVariable.check(&ctx).len(), 1);
    }

    #[test]
    fn fix_prefixes_name_with_underscore() {
        let code = "let x = .h1";
        let diags = check(code);
        let fix = diags[0].fix.as_ref().unwrap();
        let (range, replacement) = fix.resolve(code).unwrap();
        assert_eq!(crate::fix::apply_edits(code, &[(range, replacement)]), "let _x = .h1");
    }
}
