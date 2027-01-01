//! Bounds the depth of an HTML tree by flattening the elements below a limit.

use super::dom::{Element, Node};
use ego_tree::iter::Edge;
use ego_tree::{NodeId, NodeRef, Tree};
use html5ever::local_name;

/// Elements nested deeper than this are flattened, which bounds recursion over the tree.
const MAX_DEPTH: usize = 256;

/// Links and tables below [`MAX_DEPTH`] keep their structure down to this level.
const MAX_SEMANTIC_DEPTH: usize = MAX_DEPTH + 8;

/// Levels a table needs below itself: row group, row and cell.
const TABLE_LEVELS: usize = 3;

fn has_element_children(node: NodeRef<'_, Node>) -> bool {
    node.children().any(|child| child.value().is_element())
}

/// Returns true for the elements that table parts can be direct children of.
fn is_table_container(element: &Element) -> bool {
    element.is_html()
        && matches!(
            *element.local_name(),
            local_name!("table")
                | local_name!("colgroup")
                | local_name!("thead")
                | local_name!("tbody")
                | local_name!("tfoot")
                | local_name!("tr")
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
        match *element.local_name() {
            local_name!("a") => element.attr("href").is_some(),
            local_name!("table") => element.is_html() && depth + TABLE_LEVELS < MAX_SEMANTIC_DEPTH,
            local_name!("colgroup")
            | local_name!("thead")
            | local_name!("tbody")
            | local_name!("tfoot")
            | local_name!("tr")
            | local_name!("td")
            | local_name!("th")
            | local_name!("caption") => element.is_html() && self.keeps_table,
            _ => false,
        }
    }
}

/// What happens to an element below the limit.
enum Action {
    /// Drop the element with its content.
    Omit,
    /// Move the element with its content as it is.
    MoveWhole,
    /// Move the element, and flatten its content into it.
    Keep,
    /// Replace the element with its flattened content.
    Unwrap,
    /// Like [`Action::Unwrap`], with a space to keep a cell without its row apart from its neighbors.
    UnwrapCell,
}

/// How the children of an open node are treated.
#[derive(Clone, Copy)]
enum Children {
    AboveLimit,
    Flatten(Scope),
    /// They stay in their parent, or were already handled with it.
    Untouched,
}

/// A change to the tree, applied after the traversal that found it.
enum Edit {
    Move { parent: NodeId, id: NodeId },
    Space { parent: NodeId },
    Detach(NodeId),
}

impl Edit {
    fn apply(self, tree: &mut Tree<Node>) {
        match self {
            Edit::Move { parent, id } => {
                if let Some(mut parent) = tree.get_mut(parent) {
                    parent.append_id(id);
                }
            }
            Edit::Space { parent } => {
                if let Some(mut parent) = tree.get_mut(parent) {
                    parent.append(Node::Text(" ".into()));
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

/// Moves the content below an element at [`MAX_DEPTH`] up to its nearest kept ancestor, in document
/// order. Elements with element children are unwrapped unless [`Scope::keeps`] them. The others keep
/// their content, so a script does not leak its source.
pub(super) fn flatten_deep_elements(tree: &mut Tree<Node>, is_omitted: impl Fn(&Element) -> bool) {
    let mut flattener = Flattener::new(is_omitted);
    for edge in tree.root().traverse() {
        match edge {
            Edge::Open(node) => flattener.open(node),
            Edge::Close(_) => flattener.close(),
        }
    }
    for edit in flattener.edits {
        edit.apply(tree);
    }
}

/// Collects the edits that flatten a tree during a traversal.
struct Flattener<F> {
    is_omitted: F,
    edits: Vec<Edit>,
    /// One entry per open node, so its length is the depth of the next one.
    ancestors: Vec<Children>,
}

impl<F: Fn(&Element) -> bool> Flattener<F> {
    fn new(is_omitted: F) -> Self {
        Self {
            is_omitted,
            edits: Vec::new(),
            ancestors: Vec::new(),
        }
    }

    fn open(&mut self, node: NodeRef<'_, Node>) {
        let depth = self.ancestors.len();
        let children = match self.ancestors.last().copied().unwrap_or(Children::AboveLimit) {
            Children::AboveLimit if depth == MAX_DEPTH => Children::Flatten(Scope {
                parent: node.id(),
                parent_depth: depth,
                keeps_table: node.value().as_element().is_some_and(is_table_container),
            }),
            Children::AboveLimit => Children::AboveLimit,
            Children::Flatten(scope) => self.flatten(node, scope),
            Children::Untouched => Children::Untouched,
        };
        self.ancestors.push(children);
    }

    fn close(&mut self) {
        self.ancestors.pop();
    }

    /// Records what happens to `node`, and returns how to treat its children.
    fn flatten(&mut self, node: NodeRef<'_, Node>, scope: Scope) -> Children {
        let (parent, id) = (scope.parent, node.id());
        let Some(element) = node.value().as_element() else {
            self.edits.push(Edit::Move { parent, id });
            return Children::Untouched;
        };
        let action = self.action(node, element, scope);
        match action {
            Action::Omit => {
                self.edits.push(Edit::Detach(id));
                Children::Untouched
            }
            Action::MoveWhole => {
                self.edits.push(Edit::Move { parent, id });
                Children::Untouched
            }
            Action::Keep => {
                self.edits.push(Edit::Move { parent, id });
                Children::Flatten(Scope {
                    parent: id,
                    parent_depth: scope.parent_depth + 1,
                    keeps_table: is_table_container(element),
                })
            }
            Action::Unwrap | Action::UnwrapCell => {
                if matches!(action, Action::UnwrapCell) {
                    self.edits.push(Edit::Space { parent });
                }
                self.edits.push(Edit::Detach(id));
                Children::Flatten(Scope {
                    keeps_table: *element.local_name() != local_name!("table") && scope.keeps_table,
                    ..scope
                })
            }
        }
    }

    fn action(&self, node: NodeRef<'_, Node>, element: &Element, scope: Scope) -> Action {
        // The contents of a template are inert, and not bounded because they are not its children.
        if (self.is_omitted)(element) || *element.local_name() == local_name!("template") {
            return Action::Omit;
        }
        let is_kept = scope.keeps(element);
        if !is_kept && matches!(*element.local_name(), local_name!("td") | local_name!("th")) {
            Action::UnwrapCell
        } else if !has_element_children(node) {
            Action::MoveWhole
        } else if is_kept {
            Action::Keep
        } else {
            Action::Unwrap
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::document::{parse_html_document, parse_html_document_for_markdown};
    use super::super::dom::HtmlDocument;
    use super::*;
    use rstest::rstest;

    fn nested(content: &str, times: usize) -> String {
        format!("{}{content}{}", "<div>".repeat(times), "</div>".repeat(times))
    }

    fn element_depth(document: &HtmlDocument) -> usize {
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
        let html = document.to_html();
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
        let html = parse_html_document(&nested(&format!("a{content}c"), MAX_DEPTH * 2)).to_html();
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
        let document = parse_html_document_for_markdown(&nested(content, MAX_DEPTH * 2), false);
        assert!(
            !document
                .elements()
                .any(|el| matches!(el.name(), "section" | "main" | "span"))
        );
    }
}
