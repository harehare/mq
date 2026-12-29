//! Removal of content hidden by the CSS `visibility` property, considering inline styles only.

use super::dom::{Element, Node};
use super::noise;
use ego_tree::iter::Edge;
use ego_tree::{NodeId, NodeRef, Tree};
use html5ever::local_name;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Visibility {
    Visible,
    Hidden,
}

impl Visibility {
    /// Returns the visibility of `element` given the one it inherits.
    fn of(element: &Element, inherited: Self) -> Self {
        // Pages hide `<html>` and `<body>` until their scripts have run.
        if matches!(*element.local_name(), local_name!("html") | local_name!("body")) {
            return Self::Visible;
        }
        let mut visibility = inherited;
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
            visibility = match value.trim() {
                "visible" | "initial" => Self::Visible,
                "hidden" | "collapse" => Self::Hidden,
                "inherit" | "unset" | "revert" | "revert-layer" => inherited,
                _ => continue,
            };
            is_important = important;
        }
        visibility
    }
}

/// JSON-LD is a source of front matter wherever it is in the document.
pub(super) fn is_json_ld(element: &Element) -> bool {
    *element.local_name() == local_name!("script")
        && element
            .attr("type")
            .is_some_and(|value| value.eq_ignore_ascii_case("application/ld+json"))
}

/// Removes content hidden by `visibility`. An invisible element stays, without its text, while it
/// contains a visible one that is part of the Markdown. Table cells stay to keep their columns, and
/// JSON-LD moves to `<html>` so that it does not keep its wrappers.
pub(super) fn remove_invisible_content(tree: &mut Tree<Node>) {
    let mut invisible = InvisibleContent::default();
    for edge in tree.root().traverse() {
        match edge {
            Edge::Open(node) => invisible.open(node),
            Edge::Close(node) => invisible.close(node),
        }
    }
    invisible.remove_from(tree);
}

struct OpenElement {
    /// Inherited by the children.
    visibility: Visibility,
    keeps_text: bool,
    /// Whether the element or anything in it is kept, as far as it has been visited.
    is_kept: bool,
}

impl OpenElement {
    fn new(element: &Element, inherited: Visibility) -> Self {
        let visibility = Visibility::of(element, inherited);
        let keeps_text = visibility == Visibility::Visible || is_json_ld(element);
        Self {
            visibility,
            keeps_text,
            is_kept: keeps_text,
        }
    }
}

/// Collects the invisible nodes of a tree during a traversal.
#[derive(Default)]
struct InvisibleContent {
    ancestors: Vec<OpenElement>,
    texts: Vec<NodeId>,
    elements: Vec<NodeId>,
    metadata: Vec<NodeId>,
}

impl InvisibleContent {
    fn open(&mut self, node: NodeRef<'_, Node>) {
        let parent = self.ancestors.last();
        match node.value() {
            Node::Element(element) => {
                let inherited = parent.map_or(Visibility::Visible, |parent| parent.visibility);
                self.ancestors.push(OpenElement::new(element, inherited));
            }
            Node::Text(text) if parent.is_some_and(|parent| !parent.keeps_text) && !text.trim().is_empty() => {
                self.texts.push(node.id());
            }
            _ => {}
        }
    }

    fn close(&mut self, node: NodeRef<'_, Node>) {
        let Node::Element(element) = node.value() else {
            return;
        };
        let Some(closed) = self.ancestors.pop() else {
            return;
        };
        if is_json_ld(element) {
            if closed.visibility == Visibility::Hidden {
                self.metadata.push(node.id());
            }
        } else if !closed.is_kept {
            // Removing a cell would move the ones after it to other columns.
            if !matches!(*element.local_name(), local_name!("td") | local_name!("th")) {
                self.elements.push(node.id());
            }
        } else if let Some(parent) = self.ancestors.last_mut() {
            parent.is_kept |= !noise::is_omitted(element);
        }
    }

    fn remove_from(self, tree: &mut Tree<Node>) {
        for id in self.texts {
            if let Some(mut node) = tree.get_mut(id) {
                // The text still takes up space between its neighbors.
                *node.value() = Node::Text(" ".into());
            }
        }
        let html = tree
            .root()
            .children()
            .find(|node| node.value().is_element())
            .map(|node| node.id());
        if let Some(html) = html {
            for id in self.metadata {
                if let Some(mut html) = tree.get_mut(html) {
                    html.append_id(id);
                }
            }
        }
        for id in self.elements {
            if let Some(mut node) = tree.get_mut(id) {
                node.detach();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::none("color: red", None)]
    #[case::hidden("visibility: hidden", Some(Visibility::Hidden))]
    #[case::collapse("Visibility: COLLAPSE;", Some(Visibility::Hidden))]
    #[case::visible("visibility: visible", Some(Visibility::Visible))]
    #[case::inherit("visibility: hidden; visibility: inherit", None)]
    #[case::last_wins("visibility: hidden; visibility: visible", Some(Visibility::Visible))]
    #[case::invalid_is_ignored("visibility: hidden; visibility: shown", Some(Visibility::Hidden))]
    #[case::important_wins("visibility: hidden !important; visibility: visible", Some(Visibility::Hidden))]
    #[case::custom_property("--visibility: hidden", None)]
    fn test_visibility(
        #[case] style: &str,
        #[case] declared: Option<Visibility>,
        #[values(Visibility::Visible, Visibility::Hidden)] inherited: Visibility,
    ) {
        let html = crate::HtmlDocument::parse(&format!(r#"<p style="{style}"></p>"#));
        let element = html.elements().find(|el| el.name() == "p").unwrap().value();
        assert_eq!(Visibility::of(element, inherited), declared.unwrap_or(inherited));
    }
}
