//! Content-quality filters inspired by [defuddle](https://github.com/kepano/defuddle):
//! drop unrendered elements and elements whose `class`/`id` mark them as boilerplate.

use super::node::HtmlElement;
use super::parser::element_without_children;
use scraper::ElementRef;
use scraper::node::Element;

/// Returns true if `element` is never rendered: the `hidden` attribute,
/// `aria-hidden="true"`, or an inline `display: none`. Unlike with `visibility`, nothing in it can
/// become visible again.
fn is_hidden_element(element: &HtmlElement) -> bool {
    if element.attributes.contains_key("hidden") {
        return true;
    }
    if element.attributes.get("aria-hidden").and_then(|v| v.as_deref()) == Some("true") {
        return true;
    }
    if let Some(Some(style)) = element.attributes.get("style") {
        for declaration in style.split(';') {
            let mut parts = declaration.splitn(2, ':');
            let (Some(property), Some(value)) = (parts.next(), parts.next()) else {
                continue;
            };
            let property = property.trim().to_ascii_lowercase();
            let value = value.trim().to_ascii_lowercase();
            if property == "display" && value == "none" {
                return true;
            }
        }
    }
    false
}

/// Returns the `visibility` of an element given the one it inherits, considering inline styles only.
pub(super) fn is_visible(element: &Element, inherited: bool) -> bool {
    let mut visible = inherited;
    let mut is_important = false;
    for declaration in element.attr("style").unwrap_or_default().split(';') {
        let Some((property, value)) = declaration.split_once(':') else {
            continue;
        };
        if !property.trim().eq_ignore_ascii_case("visibility") {
            continue;
        }
        let value = value.to_ascii_lowercase();
        let (value, important) = match value.split_once('!') {
            Some((value, priority)) => (value, priority.trim() == "important"),
            None => (value.as_str(), false),
        };
        if is_important && !important {
            continue;
        }
        visible = match value.trim() {
            "visible" | "initial" => true,
            "hidden" | "collapse" => false,
            "inherit" | "unset" | "revert" | "revert-layer" => inherited,
            _ => continue,
        };
        is_important = important;
    }
    visible
}

/// Returns true if `el` or an element around it is hidden. `<html>` and `<body>` do not count,
/// because pages hide them until their scripts have run.
pub(super) fn is_in_hidden_element(el: ElementRef<'_>) -> bool {
    std::iter::once(el)
        .chain(el.ancestors().filter_map(ElementRef::wrap))
        .filter(|el| !matches!(el.value().name(), "html" | "body"))
        .any(|el| is_hidden_element(&element_without_children(el.value())))
}

/// Returns true if `element` and everything in it is left out of the Markdown output.
pub(super) fn is_noise(element: &HtmlElement) -> bool {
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

fn class_id_tokens(element: &HtmlElement) -> impl Iterator<Item = String> + '_ {
    ["class", "id"]
        .into_iter()
        .filter_map(|attr| element.attributes.get(attr).and_then(|v| v.as_deref()))
        .flat_map(|value| value.split(|c: char| !c.is_ascii_alphanumeric()))
        .filter(|token| !token.is_empty())
        .map(|token| token.to_ascii_lowercase())
}

/// Returns true for interactive UI controls whose label/placeholder is chrome, not content:
/// `<button>` and `<input>` of type search/button/submit/reset.
fn is_ui_control(element: &HtmlElement) -> bool {
    match element.tag_name.as_str() {
        "button" => true,
        "input" => element
            .attributes
            .get("type")
            .and_then(|v| v.as_deref())
            .is_some_and(|t| {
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
fn is_icon_font(element: &HtmlElement) -> bool {
    element
        .attributes
        .get("class")
        .and_then(|v| v.as_deref())
        .is_some_and(|class| {
            class
                .split_ascii_whitespace()
                .any(|c| c.starts_with("material-icons") || c.starts_with("material-symbols"))
        })
}

/// Returns true if `element`'s `class`/`id` tokens identify it as boilerplate noise.
/// Document-level wrappers are never noise: a token on `<body>` (e.g. `sidebar-available`)
/// describes page layout and must not delete the whole document.
fn is_noise_by_class_id(element: &HtmlElement) -> bool {
    if matches!(element.tag_name.as_str(), "html" | "body" | "main") {
        return false;
    }
    is_icon_font(element) || class_id_tokens(element).any(|token| NOISE_TOKENS.contains(&token.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use rstest::rstest;
    use rustc_hash::FxHashMap;

    fn element_with_attrs(attrs: &[(&str, &str)]) -> HtmlElement {
        let mut attributes = FxHashMap::default();
        for (k, v) in attrs {
            attributes.insert(k.to_string(), Some(v.to_string()));
        }
        HtmlElement {
            tag_name: "div".to_string(),
            attributes,
            children: vec![],
        }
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
    #[case::none("color: red", None)]
    #[case::hidden("visibility: hidden", Some(false))]
    #[case::collapse("Visibility: COLLAPSE;", Some(false))]
    #[case::visible("visibility: visible", Some(true))]
    #[case::inherit("visibility: hidden; visibility: inherit", None)]
    #[case::last_wins("visibility: hidden; visibility: visible", Some(true))]
    #[case::invalid_is_ignored("visibility: hidden; visibility: shown", Some(false))]
    #[case::important_wins("visibility: hidden !important; visibility: visible", Some(false))]
    #[case::custom_property("--visibility: hidden", None)]
    fn test_is_visible(#[case] style: &str, #[case] declared: Option<bool>, #[values(true, false)] inherited: bool) {
        let html = scraper::Html::parse_fragment(&format!(r#"<p style="{style}"></p>"#));
        let selector = scraper::Selector::parse("p").unwrap();
        let element = html.select(&selector).next().unwrap().value();
        assert_eq!(is_visible(element, inherited), declared.unwrap_or(inherited));
    }

    #[rstest]
    #[case("button", &[], true)]
    #[case("input", &[("type", "search")], true)]
    #[case("input", &[("type", "SUBMIT")], true)]
    #[case("input", &[("type", "checkbox")], false)]
    #[case("input", &[], false)]
    #[case("a", &[], false)]
    fn test_is_ui_control(#[case] tag: &str, #[case] attrs: &[(&str, &str)], #[case] expected: bool) {
        let mut el = element_with_attrs(attrs);
        el.tag_name = tag.to_string();
        assert_eq!(is_ui_control(&el), expected);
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
        let mut el = element_with_attrs(&[("class", "sidebar-available")]);
        el.tag_name = tag.to_string();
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
