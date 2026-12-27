use ego_tree::iter::Edge;
use ego_tree::{NodeId, NodeRef, Tree};
use scraper::{Html, Node};

/// Elements nested deeper than this are flattened, which bounds recursion over the tree.
const MAX_DEPTH: usize = 256;

/// Parses an HTML document into a tree of bounded depth.
///
/// Browsers cap the depth of the DOM in a similar way. Elements that only wrap others are dropped
/// below the limit, so text, links and images keep their order.
pub fn parse_html_document(html: &str) -> Html {
    let mut document = Html::parse_document(html);
    flatten_deep_elements(&mut document.tree);
    document
}

fn has_element_children(node: NodeRef<'_, Node>) -> bool {
    node.children().any(|child| child.value().is_element())
}

/// Moves the content below an element at [`MAX_DEPTH`] directly under it, in document order.
/// Elements with element children are unwrapped. The others keep their content, so a link keeps
/// its text and a script does not leak its source.
fn flatten_deep_elements(tree: &mut Tree<Node>) {
    let mut moves: Vec<(NodeId, NodeId)> = Vec::new();
    let mut wrappers: Vec<NodeId> = Vec::new();
    let mut depth = 0;
    let mut target: Option<NodeId> = None;
    let mut leaf: Option<NodeId> = None;

    for edge in tree.root().traverse() {
        match edge {
            Edge::Open(node) => {
                if let Some(target) = target {
                    if leaf.is_none() {
                        if has_element_children(node) {
                            wrappers.push(node.id());
                        } else {
                            moves.push((target, node.id()));
                            leaf = Some(node.id());
                        }
                    }
                } else if depth == MAX_DEPTH {
                    target = Some(node.id());
                }
                depth += 1;
            }
            Edge::Close(node) => {
                depth -= 1;
                if leaf == Some(node.id()) {
                    leaf = None;
                }
                if target == Some(node.id()) {
                    target = None;
                }
            }
        }
    }

    for (target, id) in moves {
        if let Some(mut target) = tree.get_mut(target) {
            target.append_id(id);
        }
    }
    for id in wrappers {
        if let Some(mut wrapper) = tree.get_mut(id) {
            wrapper.detach();
        }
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
}
