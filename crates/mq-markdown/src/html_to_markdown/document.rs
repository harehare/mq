use ego_tree::iter::Edge;
use ego_tree::{NodeId, NodeRef, Tree};
use scraper::node::{Element, Text};
use scraper::{Html, Node};

use super::noise;
use super::parser::element_without_children;

/// Elements nested deeper than this are flattened, which bounds recursion over the tree.
const MAX_DEPTH: usize = 256;

/// Links and tables below [`MAX_DEPTH`] keep their structure down to this level.
const MAX_SEMANTIC_DEPTH: usize = MAX_DEPTH + 8;

/// Levels a table needs below itself: row group, row and cell.
const TABLE_LEVELS: usize = 3;

/// Parses an HTML document into a tree of bounded depth.
///
/// Browsers cap the depth of the DOM in a similar way. Elements that only wrap others are dropped
/// below the limit, so text, links, tables and images keep their order. A table that is still too
/// deep is reduced to the content of its cells.
pub fn parse_html_document(html: &str) -> Html {
    let mut document = Html::parse_document(html);
    flatten_deep_elements(&mut document.tree, |_| false);
    document
}

/// Like [`parse_html_document`], but without invisible content, and without elements below the limit
/// that Markdown leaves out. Flattening would otherwise separate their content from the wrapper that
/// marks it.
pub(super) fn parse_html_document_for_markdown(html: &str) -> Html {
    let mut document = Html::parse_document(html);
    remove_invisible_content(&mut document.tree);
    flatten_deep_elements(&mut document.tree, |element| {
        matches!(element.name(), "nav" | "aside" | "noscript") || noise::is_noise(&element_without_children(element))
    });
    document
}

/// Removes content hidden by `visibility`. An invisible element stays, without its text, while it
/// contains a visible one.
fn remove_invisible_content(tree: &mut Tree<Node>) {
    struct OpenElement {
        is_visible: bool,
        is_kept: bool,
        is_json_ld: bool,
    }

    let mut open: Vec<OpenElement> = Vec::new();
    let mut hidden_texts: Vec<NodeId> = Vec::new();
    let mut removed: Vec<NodeId> = Vec::new();

    for edge in tree.root().traverse() {
        match edge {
            Edge::Open(node) => match node.value() {
                Node::Element(element) => {
                    let inherited = open.last().is_none_or(|parent| parent.is_visible);
                    // Pages hide `<html>` and `<body>` until their scripts have run.
                    let is_visible = matches!(element.name(), "html" | "body") || noise::is_visible(element, inherited);
                    let is_json_ld = is_json_ld(element);
                    open.push(OpenElement {
                        is_visible,
                        is_kept: is_visible || is_json_ld,
                        is_json_ld,
                    });
                }
                Node::Text(text)
                    if !text.trim().is_empty()
                        && open
                            .last()
                            .is_some_and(|parent| !parent.is_visible && !parent.is_json_ld) =>
                {
                    hidden_texts.push(node.id());
                }
                _ => {}
            },
            Edge::Close(node) if node.value().is_element() => {
                let is_kept = open.pop().is_some_and(|element| element.is_kept);
                if !is_kept {
                    removed.push(node.id());
                } else if let Some(parent) = open.last_mut() {
                    parent.is_kept = true;
                }
            }
            Edge::Close(_) => {}
        }
    }

    for id in hidden_texts {
        if let Some(mut node) = tree.get_mut(id) {
            // The text still takes up space between its neighbors.
            *node.value() = Node::Text(Text { text: " ".into() });
        }
    }
    for id in removed {
        if let Some(mut node) = tree.get_mut(id) {
            node.detach();
        }
    }
}

/// JSON-LD is a source of front matter wherever it is in the document.
fn is_json_ld(element: &Element) -> bool {
    element.name() == "script" && element.attr("type") == Some("application/ld+json")
}

fn has_element_children(node: NodeRef<'_, Node>) -> bool {
    node.children().any(|child| child.value().is_element())
}

/// SVG and MathML elements can share a name with table parts, but not their nesting rules.
fn is_html(element: &Element) -> bool {
    &*element.name.ns == "http://www.w3.org/1999/xhtml"
}

/// Returns true for the elements that table parts can be direct children of.
fn is_table_container(element: &Element) -> bool {
    is_html(element)
        && matches!(
            element.name(),
            "table" | "colgroup" | "thead" | "tbody" | "tfoot" | "tr"
        )
}

/// Where the children of an open element go.
#[derive(Clone, Copy)]
struct Scope {
    parent: NodeId,
    parent_depth: usize,
    /// Whether `parent` belongs to a kept table and can hold its parts.
    keeps_table: bool,
}

impl Scope {
    fn keeps(&self, element: &Element) -> bool {
        let depth = self.parent_depth + 1;
        if depth > MAX_SEMANTIC_DEPTH {
            return false;
        }
        match element.name() {
            "a" => element.attr("href").is_some(),
            "table" => is_html(element) && depth + TABLE_LEVELS < MAX_SEMANTIC_DEPTH,
            "colgroup" | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th" | "caption" => {
                is_html(element) && self.keeps_table
            }
            _ => false,
        }
    }
}

enum Edit {
    Move { parent: NodeId, id: NodeId },
    Space { parent: NodeId },
    Detach(NodeId),
}

/// Moves the content below an element at [`MAX_DEPTH`] up to its nearest kept ancestor, in document
/// order. Elements with element children are unwrapped unless [`Scope::keeps`] them. The others keep
/// their content, so a script does not leak its source.
fn flatten_deep_elements(tree: &mut Tree<Node>, is_omitted: impl Fn(&Element) -> bool) {
    let mut edits: Vec<Edit> = Vec::new();
    let mut depth = 0;
    // One scope per open element, starting with the one at the limit.
    let mut scopes: Vec<Scope> = Vec::new();
    let mut skipped: Option<NodeId> = None;

    for edge in tree.root().traverse() {
        match edge {
            Edge::Open(node) => {
                if skipped.is_none() {
                    if let Some(&scope) = scopes.last() {
                        match open_deep_node(node, scope, &is_omitted, &mut edits) {
                            Some(scope) => scopes.push(scope),
                            None => skipped = Some(node.id()),
                        }
                    } else if depth == MAX_DEPTH {
                        scopes.push(Scope {
                            parent: node.id(),
                            parent_depth: depth,
                            keeps_table: node.value().as_element().is_some_and(is_table_container),
                        });
                    }
                }
                depth += 1;
            }
            Edge::Close(node) => {
                depth -= 1;
                if skipped.is_none() {
                    scopes.pop();
                } else if skipped == Some(node.id()) {
                    skipped = None;
                }
            }
        }
    }

    for edit in edits {
        match edit {
            Edit::Move { parent, id } => {
                if let Some(mut parent) = tree.get_mut(parent) {
                    parent.append_id(id);
                }
            }
            Edit::Space { parent } => {
                if let Some(mut parent) = tree.get_mut(parent) {
                    parent.append(Node::Text(Text { text: " ".into() }));
                }
            }
            Edit::Detach(id) => {
                if let Some(mut node) = tree.get_mut(id) {
                    node.detach();
                }
            }
        }
    }
}

/// Records what happens to `node`, and returns the scope of its children unless they stay as they are.
fn open_deep_node(
    node: NodeRef<'_, Node>,
    scope: Scope,
    is_omitted: impl Fn(&Element) -> bool,
    edits: &mut Vec<Edit>,
) -> Option<Scope> {
    let (parent, id) = (scope.parent, node.id());
    let Some(element) = node.value().as_element() else {
        edits.push(Edit::Move { parent, id });
        return None;
    };
    // The contents of a template are inert, and not bounded because they are not its children.
    if is_omitted(element) || element.name() == "template" {
        // Selectors match any node with a parent, so a detached subtree has to be taken apart.
        edits.extend(node.descendants().map(|descendant| Edit::Detach(descendant.id())));
        return None;
    }
    // A cell without its row is unwrapped, with a space to keep it apart from its neighbors.
    let is_kept = scope.keeps(element);
    let is_loose_cell = !is_kept && matches!(element.name(), "td" | "th");
    if is_loose_cell {
        edits.push(Edit::Space { parent });
    }
    if !is_loose_cell && !has_element_children(node) {
        edits.push(Edit::Move { parent, id });
        return None;
    }

    if is_kept {
        edits.push(Edit::Move { parent, id });
        Some(Scope {
            parent: id,
            parent_depth: scope.parent_depth + 1,
            keeps_table: is_table_container(element),
        })
    } else {
        edits.push(Edit::Detach(id));
        Some(Scope {
            keeps_table: element.name() != "table" && scope.keeps_table,
            ..scope
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    fn nested(content: &str, times: usize) -> String {
        format!("{}{content}{}", "<div>".repeat(times), "</div>".repeat(times))
    }

    fn element_depth(document: &Html) -> usize {
        let mut depth = 0;
        let mut deepest = 0;
        for edge in document.tree.root().traverse() {
            match edge {
                Edge::Open(node) if node.value().is_element() => {
                    depth += 1;
                    deepest = deepest.max(depth);
                }
                Edge::Close(node) if node.value().is_element() => depth -= 1,
                _ => {}
            }
        }
        deepest
    }

    #[rstest]
    // `<html>` and `<body>` take two levels.
    #[case::below_limit(MAX_DEPTH - 3, MAX_DEPTH - 1)]
    #[case::at_limit(MAX_DEPTH - 2, MAX_DEPTH)]
    #[case::over_limit(MAX_DEPTH * 4, MAX_DEPTH + 1)]
    fn test_depth_is_bounded(#[case] times: usize, #[case] expected: usize) {
        assert_eq!(element_depth(&parse_html_document(&nested("x", times))), expected);
    }

    #[test]
    fn test_flattening_keeps_text_order_and_leaf_content() {
        let content = r#"a<p>b<a href="/x">c</a>d</p>e<script>f</script><img src="g.png">h"#;
        let document = parse_html_document(&nested(content, MAX_DEPTH * 2));
        let text: String = document.root_element().text().collect();
        assert_eq!(text, "abcdefh");
        let html = document.html();
        assert!(
            html.contains(r#"<div>ab<a href="/x">c</a>de<script>f</script><img src="g.png">h</div>"#),
            "{html}"
        );
    }

    #[rstest]
    #[case::span_label(r#"<a href="/x"><span>b</span></a>"#, r#"<a href="/x"><span>b</span></a>"#)]
    #[case::nested_label(r#"<a href="/x"><b><i>b</i></b></a>"#, r#"<a href="/x"><i>b</i></a>"#)]
    #[case::linked_image(
        r#"<a href="/x"><span><img src="g.png"></span></a>"#,
        r#"<a href="/x"><img src="g.png"></a>"#
    )]
    #[case::table(
        "<table><tr><td><p><b>b</b></p></td></tr></table>",
        "<table><tbody><tr><td><b>b</b></td></tr></tbody></table>"
    )]
    #[case::hidden("<div hidden><p>b</p></div>", "<p>b</p>")]
    #[case::svg_link(
        r#"<svg><a href="/x"><g><text>b</text></g></a></svg>"#,
        r#"<a href="/x"><text>b</text></a>"#
    )]
    fn test_flattening_keeps_structure(#[case] content: &str, #[case] expected: &str) {
        let html = parse_html_document(&nested(&format!("a{content}c"), MAX_DEPTH * 2)).html();
        assert!(html.contains(&format!("<div>a{expected}c</div>")), "{html}");
    }

    #[rstest]
    #[case::tables("<table><tr><td>", "</td></tr></table>")]
    #[case::linked_tables(r#"<a href="/x"><table><tr><td>"#, "</td></tr></table></a>")]
    #[case::svg_table_parts("<svg><tr><td>", "</td></tr></svg>")]
    #[case::math_table_parts("<math><tbody><tr><td>", "</td></tr></tbody></math>")]
    #[case::svg_links(r#"<svg><a href="/x">"#, "</a></svg>")]
    fn test_semantic_depth_is_bounded(#[case] open: &str, #[case] close: &str) {
        let html = format!("{}<b>x</b>{}", open.repeat(MAX_DEPTH), close.repeat(MAX_DEPTH));
        let document = parse_html_document(&html);
        assert!(element_depth(&document) <= MAX_SEMANTIC_DEPTH + 1);
        assert_eq!(document.root_element().text().collect::<String>().trim(), "x");
    }

    #[rstest]
    #[case::svg("<svg>", "</svg>")]
    #[case::table_cell("<table><tr><td><svg>", "</svg></td></tr></table>")]
    fn test_foreign_table_parts_are_bounded(#[case] open: &str, #[case] close: &str) {
        let content = format!("{open}{}<g>x</g>{}{close}", "<td>".repeat(5_000), "</td>".repeat(5_000));
        let document = parse_html_document(&nested(&content, MAX_DEPTH));
        assert!(element_depth(&document) <= MAX_SEMANTIC_DEPTH + 1);
        assert_eq!(document.root_element().text().collect::<String>().trim(), "x");
    }

    #[rstest]
    #[case::hidden("<div hidden><section><main><span>x</span></main></section></div>")]
    #[case::template("<template><section><main><span>x</span></main></section></template>")]
    fn test_omitted_elements_are_not_selectable(#[case] content: &str) {
        let document = parse_html_document_for_markdown(&nested(content, MAX_DEPTH * 2));
        let selector = scraper::Selector::parse("section, main, span").unwrap();
        assert_eq!(document.select(&selector).count(), 0);
    }
}
