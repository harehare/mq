use rustc_hash::FxHashSet;

use crate::{Diagnostic, LintContext, LintMessage, LintRule, RuleId, Severity};
use mq_hir::SymbolKind;

/// Reports keys that a dict literal already has.
pub struct DuplicateDictKey;

impl LintRule for DuplicateDictKey {
    fn id(&self) -> RuleId {
        RuleId::DuplicateDictKey
    }

    fn severity(&self) -> Severity {
        Severity::Warn
    }

    fn check(&self, ctx: &LintContext<'_>) -> Vec<Diagnostic> {
        let mut diagnostics = Vec::new();
        let mut seen_keys = FxHashSet::default();

        // Not `ctx.children()`, whose order can differ from the source once a document is reloaded.
        for (_, key) in ctx
            .hir
            .symbols_for_source(ctx.source_id())
            .filter(|(_, s)| matches!(s.kind, SymbolKind::String | SymbolKind::Symbol))
        {
            let (Some(name), Some(parent)) = (&key.value, key.parent) else {
                continue;
            };
            let in_dict = ctx
                .hir
                .symbol(parent)
                .is_some_and(|s| matches!(s.kind, SymbolKind::Dict));

            // `a` and `"a"` are the same key.
            if in_dict && !seen_keys.insert((parent, name)) {
                let mut d = Diagnostic::new(LintMessage::DuplicateDictKey { key: name.to_string() }, self.severity());
                if let Some(range) = key.source.text_range {
                    d = d.with_range(range);
                }
                diagnostics.push(d);
            }
        }

        diagnostics
    }
}

#[cfg(test)]
mod tests {
    use mq_hir::Hir;
    use rstest::rstest;

    use super::*;
    use crate::{LintConfig, LintContext};

    /// The start column and text of each diagnostic.
    fn check(code: &str) -> Vec<(u32, String)> {
        check_with(Hir::default(), code)
    }

    fn check_with(mut hir: Hir, code: &str) -> Vec<(u32, String)> {
        let (source_id, _, _) = hir.add_code(None, code);
        let config = LintConfig::default();
        let ctx = LintContext::new(&hir, source_id, &config);
        DuplicateDictKey
            .check(&ctx)
            .iter()
            .map(|d| (d.range.unwrap().start.column, d.message()))
            .collect()
    }

    #[rstest]
    #[case::string_keys(r#"{"a": 1, "a": 2}"#, &[(10, "a")])]
    #[case::name_and_string(r#"{a: 1, "a": 2}"#, &[(8, "a")])]
    #[case::every_repeat("{a: 1, a: 2, a: 3}", &[(8, "a"), (14, "a")])]
    #[case::nested("{a: {b: 1, b: 2}}", &[(12, "b")])]
    #[case::after_spread("{a: 1, ...{c: 3}, a: 2}", &[(19, "a")])]
    #[case::in_spread("{...{a: 1, a: 2}}", &[(12, "a")])]
    fn detects_duplicate_key(#[case] code: &str, #[case] expected: &[(u32, &str)]) {
        let expected: Vec<_> = expected
            .iter()
            .map(|(column, key)| (*column, format!("duplicate dict key `{key}`")))
            .collect();
        assert_eq!(check(code), expected);
    }

    #[test]
    fn reports_the_later_key_after_a_reload() {
        let mut hir = Hir::default();
        hir.add_code(None, "{a: 1, b: 2}");
        assert_eq!(
            check_with(hir, "{a: 1, a: 2}"),
            [(8, "duplicate dict key `a`".to_string())]
        );
    }

    #[rstest]
    #[case::distinct(r#"{"a": 1, "b": 2}"#)]
    #[case::case_differs("{a: 1, A: 2}")]
    #[case::same_key_in_nested("{a: {a: 1}, b: {a: 2}}")]
    #[case::same_key_in_spread("{...{a: 1}, a: 2}")]
    #[case::spread_variable("let a = {b: 1} | {...a, a: 2}")]
    #[case::separate_dicts("[{a: 1}, {a: 2}]")]
    #[case::pattern("match (1): | {a: a}: a | _: 0 end")]
    #[case::empty("{}")]
    fn no_diagnostic(#[case] code: &str) {
        assert_eq!(check(code), []);
    }
}
