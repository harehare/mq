//! Arc90/Readability-style content scoring, used as a last-resort fallback when no
//! semantic entry-point selector (`main`, `article`, `#content`, ...) matched.
//!
//! The candidate is only used when no heading/paragraph exists outside its subtree
//! (see [`has_heading_or_prose_outside`]) so it can never discard real content.

use super::dom::{HtmlDocument, HtmlElementRef};
use super::{find_element, noise};
use html5ever::local_name;
use rustc_hash::FxHashMap;

const MIN_CANDIDATE_TEXT_LEN: usize = 25;

const POSITIVE_TOKENS: &[&str] = &[
    "article", "body", "content", "entry", "hentry", "main", "page", "post", "text", "blog", "story",
];

const NEGATIVE_TOKENS: &[&str] = &[
    "comment", "combx", "contact", "foot", "footer", "footnote", "masthead", "media", "meta", "outbrain", "promo",
    "related", "scroll", "shoutbox", "sidebar", "sponsor", "shopping", "tags", "tool", "widget", "popup", "disqus",
    "extra", "share", "nav",
];

fn class_id_tokens(el: &HtmlElementRef) -> impl Iterator<Item = String> {
    let class = el.attr("class").unwrap_or("").to_string();
    let id = el.attr("id").unwrap_or("").to_string();
    format!("{class} {id}")
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .into_iter()
}

fn class_weight(el: &HtmlElementRef) -> f64 {
    let tokens: Vec<String> = class_id_tokens(el).collect();
    let mut weight = 0.0;
    if tokens.iter().any(|t| POSITIVE_TOKENS.contains(&t.as_str())) {
        weight += 25.0;
    }
    if tokens.iter().any(|t| NEGATIVE_TOKENS.contains(&t.as_str())) {
        weight -= 25.0;
    }
    weight
}

fn tag_score(el: &HtmlElementRef) -> f64 {
    match *el.value().local_name() {
        local_name!("div") | local_name!("article") | local_name!("section") => 5.0,
        local_name!("blockquote") | local_name!("pre") | local_name!("td") => 3.0,
        local_name!("address")
        | local_name!("ol")
        | local_name!("ul")
        | local_name!("form")
        | local_name!("dl")
        | local_name!("dt")
        | local_name!("dd")
        | local_name!("li") => -3.0,
        local_name!("h1")
        | local_name!("h2")
        | local_name!("h3")
        | local_name!("h4")
        | local_name!("h5")
        | local_name!("h6")
        | local_name!("th") => -5.0,
        _ => 0.0,
    }
}

fn link_density(el: &HtmlElementRef) -> f64 {
    let total_len = el.text().collect::<String>().chars().count();
    if total_len == 0 {
        return 0.0;
    }
    let link_len: usize = el
        .descendants()
        .filter(|a| *a.value().local_name() == local_name!("a"))
        .map(|a| a.text().collect::<String>().chars().count())
        .sum();
    link_len as f64 / total_len as f64
}

/// Navigation and other parts around the content.
fn is_page_chrome(el: HtmlElementRef<'_>) -> bool {
    matches!(
        *el.value().local_name(),
        local_name!("nav") | local_name!("header") | local_name!("footer") | local_name!("aside")
    )
}

/// True if a heading/substantial paragraph exists in `el`'s subtree outside `best_id`.
/// Page chrome (`nav`/`header`/`footer`/`aside`) is ignored.
pub(super) fn has_heading_or_prose_outside(el: HtmlElementRef, best_id: ego_tree::NodeId) -> bool {
    if el.id() == best_id || is_page_chrome(el) {
        return false;
    }
    let name = el.value().local_name();
    let is_heading = matches!(
        *name,
        local_name!("h1")
            | local_name!("h2")
            | local_name!("h3")
            | local_name!("h4")
            | local_name!("h5")
            | local_name!("h6")
    );
    let is_prose = matches!(
        *name,
        local_name!("p") | local_name!("pre") | local_name!("td") | local_name!("blockquote")
    ) && el.text().collect::<String>().trim().chars().count() >= MIN_CANDIDATE_TEXT_LEN;
    if is_heading || is_prose {
        return true;
    }
    el.child_elements()
        .any(|child| has_heading_or_prose_outside(child, best_id))
}

/// Returns the table that `el` is a part of, or `el` if it is not a table part.
fn promote_table_part(el: HtmlElementRef<'_>) -> HtmlElementRef<'_> {
    if !matches!(
        *el.value().local_name(),
        local_name!("caption")
            | local_name!("thead")
            | local_name!("tbody")
            | local_name!("tfoot")
            | local_name!("tr")
            | local_name!("td")
            | local_name!("th")
    ) {
        return el;
    }
    el.ancestors()
        .find(|ancestor| *ancestor.value().local_name() == local_name!("table"))
        .unwrap_or(el)
}

/// Finds the best "main content" candidate via content scoring, or `None` if no
/// candidate qualifies, or a candidate was found but discarding everything else would
/// lose a heading or paragraph that lives outside it. A part of a table yields the whole table.
pub(super) fn find_best_candidate(html: &HtmlDocument) -> Option<HtmlElementRef<'_>> {
    let mut scores: FxHashMap<ego_tree::NodeId, f64> = FxHashMap::default();

    let candidates = html.elements().filter(|el| {
        matches!(
            *el.value().local_name(),
            local_name!("p") | local_name!("pre") | local_name!("td")
        )
    });
    for candidate in candidates {
        let text = candidate.text().collect::<String>();
        let trimmed_len = text.trim().chars().count();
        if trimmed_len < MIN_CANDIDATE_TEXT_LEN {
            continue;
        }
        let comma_bonus = text.matches(',').count() as f64;
        let length_bonus = (trimmed_len / 100).min(3) as f64;
        let content_score = 1.0 + comma_bonus + length_bonus;

        let Some(parent) = candidate.parent() else {
            continue;
        };
        let entry = scores
            .entry(parent.id())
            .or_insert_with(|| tag_score(&parent) + class_weight(&parent));
        *entry += content_score;

        if let Some(grandparent) = parent.parent() {
            let entry = scores
                .entry(grandparent.id())
                .or_insert_with(|| tag_score(&grandparent) + class_weight(&grandparent));
            *entry += content_score / 2.0;
        }
    }

    let best = scores
        .into_iter()
        .filter_map(|(id, score)| {
            let el = html.element(id)?;
            if is_page_chrome(el)
                || matches!(*el.value().local_name(), local_name!("body") | local_name!("html"))
                || noise::is_in_hidden_element(el)
            {
                return None;
            }
            let density = link_density(&el).min(0.9);
            let final_score = score * (1.0 - density);
            (final_score > 0.0).then_some((el, final_score))
        })
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(el, _)| el)?;

    let body = find_element(html, "body")?;
    if has_heading_or_prose_outside(body, best.id()) {
        return None;
    }
    Some(promote_table_part(best))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use rstest::rstest;

    #[rstest]
    #[case::picks_content_over_link_only_sidebar(
        r#"<html><body>
            <div class="sidebar"><a href="/a">Link one</a><a href="/b">Link two</a><a href="/c">Link three</a></div>
            <div id="content">
                <p>This is the first real paragraph of the article, with plenty of words to score well.</p>
                <p>And here is a second paragraph, continuing the article with even more prose content.</p>
            </div>
        </body></html>"#,
        Some("content")
    )]
    #[case::picks_content_over_link_only_sidebar_multibyte(
        r#"<html><body>
            <div class="sidebar"><a href="/a">リンク一</a><a href="/b">リンク二</a><a href="/c">リンク三</a></div>
            <div id="content">
                <p>これは記事の最初の段落です。スコアリングされるのに十分な長さの、意味のある日本語の文章が含まれています。</p>
                <p>これは記事の2番目の段落で、絵文字🎉も含む十分な長さの文章がここに続きます、はい。</p>
            </div>
        </body></html>"#,
        Some("content")
    )]
    #[case::bails_when_heading_sibling_would_be_lost(
        r#"<html><body>
            <h1>Page Title</h1>
            <div>
                <p>This is a long enough paragraph to be considered a real scoring candidate here.</p>
            </div>
        </body></html>"#,
        None
    )]
    #[case::promotes_row_to_its_table(
        r#"<table id="table"><tr><th>Product</th></tr>
            <tr id="row"><td>Replacement filter for the kitchen sink</td></tr></table>"#,
        Some("table")
    )]
    #[case::promotes_cell_to_its_table(
        r#"<table id="table"><tr><th>Product</th></tr>
            <tr><td id="cell"><p>Replacement filter for the kitchen sink</p></td></tr></table>"#,
        Some("table")
    )]
    #[case::template_contents_do_not_score_the_template(
        "<template><p>Replacement filter for the kitchen sink</p></template>",
        None
    )]
    #[case::returns_none_when_no_candidate_qualifies("<html><body><div><p>Too short</p></div></body></html>", None)]
    fn test_find_best_candidate(#[case] html: &str, #[case] expected_content_id: Option<&str>) {
        let doc = HtmlDocument::parse(html);
        let result_id = find_best_candidate(&doc).and_then(|el| el.attr("id").map(str::to_string));
        assert_eq!(result_id.as_deref(), expected_content_id);
    }

    // Multibyte-inclusive vocabulary; shortest word is 2 chars, so >=12 words
    // guarantees each paragraph clears MIN_CANDIDATE_TEXT_LEN (25) even in the
    // (astronomically unlikely) worst case of drawing the same short word every time.
    fn prose_word() -> impl Strategy<Value = &'static str> {
        prop_oneof![
            Just("lorem"),
            Just("ipsum"),
            Just("dolor"),
            Just("sit"),
            Just("amet"),
            Just("日本語"),
            Just("文章"),
            Just("絵文字🎉"),
            Just("café"),
            Just("naïve"),
        ]
    }

    fn prose_text() -> impl Strategy<Value = String> {
        prop::collection::vec(prose_word(), 12..20).prop_map(|words| words.join(" "))
    }

    proptest! {
        // Must never panic on multibyte/emoji input.
        #[test]
        fn prop_content_div_always_wins_over_link_only_sidebar(para_a in prose_text(), para_b in prose_text()) {
            let html = format!(
                r#"<html><body>
                    <div class="sidebar"><a href="/a">Link</a><a href="/b">Link</a><a href="/c">Link</a></div>
                    <div id="content"><p>{para_a}</p><p>{para_b}</p></div>
                </body></html>"#
            );
            let doc = HtmlDocument::parse(&html);
            let result_id = find_best_candidate(&doc).and_then(|el| el.attr("id").map(str::to_string));
            prop_assert_eq!(result_id.as_deref(), Some("content"));
        }
    }
}
