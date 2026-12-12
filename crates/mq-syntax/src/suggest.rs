//! "Did you mean" suggestions for unknown selectors.

use std::borrow::Cow;

use crate::lexer::token::TokenKind;
use crate::selector::{SELECTOR_NAMES, UnknownSelector};

// Short queries only tolerate a single edit so a 1-2 char typo doesn't fuzzy-match
// an unrelated long name.
fn max_edit_distance(len: usize) -> usize {
    match len {
        0..=3 => 1,
        4..=6 => 2,
        _ => len / 3,
    }
}

/// Closest candidate to `target` within a length-scaled edit distance. Ties are broken
/// alphabetically so diagnostics stay stable regardless of the candidates' iteration order.
#[cold]
pub fn closest_match<'a, I>(target: &str, candidates: I) -> Option<&'a str>
where
    I: IntoIterator<Item = &'a str>,
{
    let allowed = max_edit_distance(target.chars().count());

    candidates
        .into_iter()
        .filter(|candidate| *candidate != target)
        .filter_map(|candidate| {
            let dist = strsim::damerau_levenshtein(target, candidate);
            (dist <= allowed).then_some((dist, candidate))
        })
        .min_by(|(dist_a, cand_a), (dist_b, cand_b)| dist_a.cmp(dist_b).then_with(|| cand_a.cmp(cand_b)))
        .map(|(_, candidate)| candidate)
}

// Excludes purely symbolic aliases (`.**`, `.<>`, `..`) - not meaningful
// edit-distance suggestion targets.
fn is_word_like_selector(selector: &str) -> bool {
    selector
        .strip_prefix('.')
        .and_then(|rest| rest.chars().next())
        .is_some_and(|c| c.is_ascii_alphabetic())
}

// `.a` on JSON would otherwise be one edit from `.h`; in a query, names this short are field accesses.
const MIN_SUGGEST_NAME_LEN: usize = 3;

/// Closest known selector (e.g. `.h1`, `.code`) to `name`, or `None` if nothing is close enough.
#[cold]
pub fn suggest_selector(name: &str) -> Option<&'static str> {
    closest_match(
        name,
        SELECTOR_NAMES.iter().copied().filter(|s| is_word_like_selector(s)),
    )
}

/// Help text for an unknown selector, with a "did you mean" hint when available.
#[cold]
pub fn selector_help(sel: &UnknownSelector) -> Cow<'static, str> {
    let raw = match &sel.0.kind {
        TokenKind::Selector(s) => s.as_str(),
        _ => "",
    };
    let field = field_name(raw);
    let similar = if field.is_some_and(|f| f.chars().count() < MIN_SUGGEST_NAME_LEN) {
        None
    } else {
        suggest_selector(raw)
    };
    match (similar, field) {
        (Some(similar), Some(field)) => Cow::Owned(format!(
            "Unknown selector `{raw}`. A selector with a similar name exists: `{similar}`. For non-Markdown input, read a field with `.\"{field}\"`, or `| .\"{field}\"` after another selector."
        )),
        (Some(similar), None) => Cow::Owned(format!(
            "Unknown selector `{raw}`. A selector with a similar name exists: `{similar}`."
        )),
        (None, Some(field)) => Cow::Owned(format!(
            "Unknown selector `{raw}`. For JSON, YAML or other non-Markdown input, read a field with `.\"{field}\"`, or `| .\"{field}\"` after another selector. Markdown selectors include node types (e.g. .h1, .p, .code) and bracket access (e.g. .[0], .[n][m])."
        )),
        (None, None) => Cow::Borrowed(
            "Unknown selector. Valid selectors include node types (e.g. .h1, .p, .code) and bracket access (e.g. .[0], .[n][m]).",
        ),
    }
}

fn field_name(raw: &str) -> Option<&str> {
    let name = raw.strip_prefix('.')?;
    let mut chars = name.chars();
    let first = chars.next()?;
    ((first.is_ascii_alphabetic() || first == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Selector;
    use rstest::rstest;

    #[rstest]
    #[case::transposition("slpit", &["split", "join", "map"], Some("split"))]
    #[case::hyphen_vs_underscore("sort-desc", &["sort_desc", "sort_asc"], Some("sort_desc"))]
    #[case::multiple_equally_close_candidates_pick_alphabetical("cat", &["bat", "cot", "car"], Some("bat"))]
    #[case::no_suggestion_when_nothing_close("xyz123", &["split", "join", "map"], None)]
    #[case::exact_match_is_not_suggested("split", &["split", "join"], None)]
    fn test_closest_match(#[case] target: &str, #[case] candidates: &[&str], #[case] expected: Option<&str>) {
        assert_eq!(closest_match(target, candidates.iter().copied()), expected);
    }

    #[test]
    fn test_short_query_does_not_absurdly_match_long_candidate() {
        // A single-character query only tolerates a single edit, so it must not
        // fuzzy-match an unrelated multi-character candidate.
        assert_eq!(closest_match("a", ["array", "abs"].into_iter()), None);
    }

    #[test]
    fn test_suggest_selector_finds_transposition_typo() {
        assert_eq!(suggest_selector(".hedaing"), Some(".heading"));
    }

    #[rstest]
    #[case::word(".heading", true)]
    #[case::word_short(".h", true)]
    #[case::symbolic_angle(".<>", false)]
    #[case::symbolic_stars(".**", false)]
    #[case::symbolic_dots("..", false)]
    #[case::symbolic_brackets(".[]", false)]
    fn test_is_word_like_selector(#[case] selector: &str, #[case] expected: bool) {
        assert_eq!(is_word_like_selector(selector), expected);
    }

    #[test]
    fn test_suggest_selector_keeps_short_names_for_help_lookup() {
        assert_eq!(suggest_selector(".rb"), Some(".br"));
    }

    #[rstest]
    #[case::one_char(".a")]
    #[case::two_chars(".rb")]
    fn test_selector_help_skips_similar_for_short_names(#[case] name: &str) {
        let help = selector_help(&unknown(name));
        assert!(!help.contains("similar name"), "{help}");
        assert!(help.contains(&format!(".\"{}\"", &name[1..])), "{help}");
    }

    #[test]
    fn test_selector_help_replacement_parses_in_chain() {
        assert!(selector_help(&unknown(".a")).contains(".\"a\""));
        for query in [r#"."a""#, r#"."user"."a""#] {
            let tokens = crate::lexer::Lexer::new(crate::lexer::Options::default())
                .tokenize(query, crate::TOP_LEVEL_MODULE_ID)
                .unwrap();
            let mut arena = crate::arena::Arena::new(10);
            let result = crate::ast::parser::Parser::new(tokens.iter(), &mut arena, crate::TOP_LEVEL_MODULE_ID).parse();
            assert!(result.is_ok(), "{query}: {result:?}");
        }
    }

    fn unknown(name: &str) -> UnknownSelector {
        UnknownSelector(crate::lexer::token::Token {
            range: Default::default(),
            kind: TokenKind::Selector(name.into()),
            module_id: crate::TOP_LEVEL_MODULE_ID,
        })
    }

    #[rstest]
    #[case::ident(".a", Some("a"))]
    #[case::snake(".user_id", Some("user_id"))]
    #[case::symbolic(".[0]", None)]
    #[case::digit_first(".1a", None)]
    fn test_field_name(#[case] raw: &str, #[case] expected: Option<&str>) {
        assert_eq!(field_name(raw), expected);
    }

    #[test]
    fn test_suggest_selector_no_suggestion_for_unrelated_name() {
        assert_eq!(suggest_selector(".completely_unrelated_xyz"), None);
    }

    #[test]
    fn test_selector_names_all_resolve() {
        for name in SELECTOR_NAMES {
            assert!(
                Selector::from_selector_str(name).is_some(),
                "{name} is listed but not accepted"
            );
        }
    }
}
