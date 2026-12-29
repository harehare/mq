use super::dom::{Element, Node};
use super::node::{HtmlElement, HtmlNode};
use ego_tree::NodeRef;

fn map_node_to_html_node(node_ref: NodeRef<'_, Node>, is_skipped: fn(&Element) -> bool) -> Option<HtmlNode> {
    match node_ref.value() {
        Node::Text(text) => Some(HtmlNode::Text(text.to_string())),
        Node::Element(element) if is_skipped(element) => None,
        Node::Element(element) => Some(HtmlNode::Element(HtmlElement {
            tag_name: element.name().to_lowercase(),
            attributes: element
                .attrs()
                .map(|(name, value)| (name.to_string(), Some(value.to_string())))
                .collect(),
            children: map_nodes_to_html_nodes(node_ref.children(), is_skipped),
        })),
        Node::Comment(comment) => Some(HtmlNode::Comment(comment.to_string())),
        _ => None,
    }
}

/// Copies the subtrees of `nodes`, leaving out the elements that `is_skipped` returns true for.
pub(super) fn map_nodes_to_html_nodes<'a>(
    nodes: impl IntoIterator<Item = NodeRef<'a, Node>>,
    is_skipped: fn(&Element) -> bool,
) -> Vec<HtmlNode> {
    nodes
        .into_iter()
        .filter_map(|node| map_node_to_html_node(node, is_skipped))
        .collect()
}
