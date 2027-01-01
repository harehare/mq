//! Content-quality filters inspired by [defuddle](https://github.com/kepano/defuddle):
//! drop unrendered elements and elements whose `class`/`id` mark them as boilerplate.

use super::dom::{Element, HtmlElementRef};
use html5ever::local_name;

/// Returns true for the elements whose content is never part of the Markdown.
pub(super) fn is_skipped_tag(name: &str) -> bool {
    matches!(name, "nav" | "aside" | "noscript")
}

/// Returns true if `element` and everything in it is left out of the Markdown, by tag or as noise.
pub(super) fn is_omitted(element: &Element) -> bool {
    is_skipped_tag(element.name()) || is_noise(element)
}

/// Returns true if `element` is never rendered: the `hidden` attribute,
/// `aria-hidden="true"`, or an inline `display: none`. Unlike with `visibility`, nothing in it can
/// become visible again.
fn is_hidden_element(element: &Element) -> bool {
    element.attr("hidden").is_some()
        || element.attr("aria-hidden") == Some("true")
        || element.attr("style").is_some_and(|style| {
            style
                .split(';')
                .filter_map(|declaration| declaration.split_once(':'))
                .any(|(property, value)| {
                    property.trim().eq_ignore_ascii_case("display") && value.trim().eq_ignore_ascii_case("none")
                })
        })
}

/// Returns true if `el` or an element around it is hidden. `<html>` and `<body>` do not count,
/// because pages hide them until their scripts have run.
pub(super) fn is_in_hidden_element(el: HtmlElementRef<'_>) -> bool {
    std::iter::once(el)
        .chain(el.ancestors())
        .map(|el| el.value())
        .filter(|el| !matches!(*el.local_name(), local_name!("html") | local_name!("body")))
        .any(is_hidden_element)
}

/// Returns true if `element` and everything in it is left out of the Markdown output.
pub(super) fn is_noise(element: &Element) -> bool {
    is_hidden_element(element) || is_noise_by_class_id(element) || is_ui_control(element)
}

/// Boilerplate class/id tokens. Excludes author/byline/date/tags on purpose: front
/// matter generation is opt-in, so stripping those from the body would lose information.
const NOISE_TOKENS: &[&str] = &[
    // ads
    "ad",
    "ads",
    "advert",
    "advertisement",
    "adsense",
    "sponsor",
    "sponsored",
    "promo",
    "promoted",
    "promotion",
    // share buttons
    "share",
    "shares",
    "sharing",
    "addtoany",
    // related/recommended content widgets
    "related",
    "relatedposts",
    "recommended",
    "morestories",
    "morenews",
    // comments
    "comments",
    "commentform",
    "commentbox",
    "disqus",
    // cookie/consent banners
    "cookie",
    "cookies",
    "consent",
    "gdpr",
    // newsletter/subscribe forms
    "newsletter",
    "subscribe",
    "subscription",
    "signup",
    // popups/modals
    "popup",
    "modal",
    "overlay",
    "lightbox",
    // breadcrumbs/pagination
    "breadcrumb",
    "breadcrumbs",
    "pagination",
    "pager",
    // sidebar/widget wrappers
    "sidebar",
    "widget",
    "widgets",
    // misc chrome
    "noprint",
    "backtotop",
    "skiplink",
];

fn class_id_tokens(element: &Element) -> impl Iterator<Item = String> + '_ {
    ["class", "id"]
        .into_iter()
        .filter_map(|attr| element.attr(attr))
        .flat_map(|value| value.split(|c: char| !c.is_ascii_alphanumeric()))
        .filter(|token| !token.is_empty())
        .map(|token| token.to_ascii_lowercase())
}

/// Returns true for interactive UI controls whose label/placeholder is chrome, not content:
/// `<button>` and `<input>` of type search/button/submit/reset.
fn is_ui_control(element: &Element) -> bool {
    match *element.local_name() {
        local_name!("button") => true,
        local_name!("input") => element.attr("type").is_some_and(|t| {
            matches!(
                t.to_ascii_lowercase().as_str(),
                "search" | "button" | "submit" | "reset"
            )
        }),
        _ => false,
    }
}

/// Returns true for icon-font glyph elements (Material Icons/Symbols), whose text content is
/// a ligature name like `bolt` that would otherwise leak into the output.
fn is_icon_font(element: &Element) -> bool {
    element.attr("class").is_some_and(|class| {
        class
            .split_ascii_whitespace()
            .any(|c| c.starts_with("material-icons") || c.starts_with("material-symbols"))
    })
}

/// Returns true if `element`'s `class`/`id` tokens identify it as boilerplate noise.
/// Document-level wrappers are never noise: a token on `<body>` (e.g. `sidebar-available`)
/// describes page layout and must not delete the whole document.
fn is_noise_by_class_id(element: &Element) -> bool {
    if matches!(
        *element.local_name(),
        local_name!("html") | local_name!("body") | local_name!("main")
    ) {
        return false;
    }
    is_icon_font(element) || class_id_tokens(element).any(|token| NOISE_TOKENS.contains(&token.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use html5ever::{Attribute, LocalName, QualName, ns};
    use proptest::prelude::*;
    use rstest::rstest;

    fn element(tag: &str, attrs: &[(&str, &str)]) -> Element {
        let attrs = attrs
            .iter()
            .map(|(name, value)| Attribute {
                name: QualName::new(None, ns!(), LocalName::from(*name)),
                value: (*value).into(),
            })
            .collect();
        Element::new(QualName::new(None, ns!(html), LocalName::from(tag)), attrs)
    }

    fn element_with_attrs(attrs: &[(&str, &str)]) -> Element {
        element("div", attrs)
    }

    #[rstest]
    #[case(&[("hidden", "")], true)]
    #[case(&[("aria-hidden", "true")], true)]
    #[case(&[("aria-hidden", "false")], false)]
    #[case(&[("style", "display: none;")], true)]
    #[case(&[("style", "color: red; display:none")], true)]
    #[case(&[("style", "--footer-display: none")], false)]
    #[case(&[("style", "color: red")], false)]
    #[case(&[], false)]
    fn test_is_hidden_element(#[case] attrs: &[(&str, &str)], #[case] expected: bool) {
        assert_eq!(is_hidden_element(&element_with_attrs(attrs)), expected);
    }

    #[rstest]
    #[case("button", &[], true)]
    #[case("input", &[("type", "search")], true)]
    #[case("input", &[("type", "SUBMIT")], true)]
    #[case("input", &[("type", "checkbox")], false)]
    #[case("input", &[], false)]
    #[case("a", &[], false)]
    fn test_is_ui_control(#[case] tag: &str, #[case] attrs: &[(&str, &str)], #[case] expected: bool) {
        assert_eq!(is_ui_control(&element(tag, attrs)), expected);
    }

    #[rstest]
    #[case(&[("class", "ad-slot")], true)]
    #[case(&[("class", "site-header")], false)]
    #[case(&[("id", "comments")], true)]
    #[case(&[("class", "social-share-buttons")], true)]
    #[case(&[("class", "related-articles")], true)]
    #[case(&[("class", "newsletter-signup")], true)]
    #[case(&[("class", "cookie-banner")], true)]
    #[case(&[("class", "breadcrumb-nav")], true)]
    #[case(&[("class", "sidebar-widget")], true)]
    #[case(&[("class", "material-symbols-outlined text-9xl")], true)]
    #[case(&[("class", "material-icons")], true)]
    #[case(&[("class", "material-design")], false)]
    #[case(&[("class", "already-read")], false)]
    #[case(&[("class", "gradient-bg")], false)]
    #[case(&[("class", "article-content")], false)]
    // Non-ASCII text never forms a token (tokenizing splits on non-ASCII-alphanumeric
    // boundaries), so a Japanese-only class is a known miss, not a false positive.
    #[case(&[("class", "広告")], false)]
    #[case(&[("class", "お知らせ-share")], true)]
    fn test_is_noise_by_class_id(#[case] attrs: &[(&str, &str)], #[case] expected: bool) {
        assert_eq!(is_noise_by_class_id(&element_with_attrs(attrs)), expected);
    }

    #[rstest]
    #[case("html")]
    #[case("body")]
    #[case("main")]
    fn test_structural_elements_are_never_noise_by_class_id(#[case] tag: &str) {
        let el = element(tag, &[("class", "sidebar-available")]);
        assert!(!is_noise_by_class_id(&el));
    }

    proptest! {
        // Casing must not matter.
        #[test]
        fn prop_isolated_noise_token_is_always_detected(
            token in prop::sample::select(NOISE_TOKENS.to_vec()),
            upper in any::<bool>(),
        ) {
            let class = if upper { token.to_ascii_uppercase() } else { token.to_string() };
            let el = element_with_attrs(&[("class", &class)]);
            prop_assert!(is_noise_by_class_id(&el));
        }

        #[test]
        fn prop_noise_token_detected_within_class_list(
            token in prop::sample::select(NOISE_TOKENS.to_vec()),
            prefix in "[a-z]{0,8}",
            suffix in "[a-z]{0,8}",
        ) {
            let class = format!("{prefix}-{token}-{suffix}");
            let el = element_with_attrs(&[("class", &class)]);
            prop_assert!(is_noise_by_class_id(&el));
        }

        // Guards against accidental substring/prefix matches.
        #[test]
        fn prop_no_false_positive_for_non_noise_words(
            words in prop::collection::vec("[a-zA-Z]{1,12}", 1..4)
        ) {
            prop_assume!(words.iter().all(|w| !NOISE_TOKENS.contains(&w.to_ascii_lowercase().as_str())));
            let class = words.join("-");
            let el = element_with_attrs(&[("class", &class)]);
            prop_assert!(!is_noise_by_class_id(&el));
        }

        #[test]
        fn prop_never_panics_on_arbitrary_unicode_class(class in ".{0,40}", id in ".{0,40}") {
            let el = element_with_attrs(&[("class", &class), ("id", &id)]);
            let _ = is_noise_by_class_id(&el);
        }

        // Must be an exact match, not a substring (e.g. "none-ish" doesn't count).
        #[test]
        fn prop_display_only_hides_when_value_is_exactly_none(
            value in prop_oneof![
                Just("block"), Just("flex"), Just("inline"), Just("grid"),
                Just("inline-block"), Just("nonexistent"), Just("none-ish"),
            ]
        ) {
            let style = format!("display: {value}");
            let el = element_with_attrs(&[("style", &style)]);
            prop_assert_eq!(is_hidden_element(&el), value == "none");
        }
    }
}
