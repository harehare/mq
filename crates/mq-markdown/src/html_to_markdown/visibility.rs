//! Removal of content hidden by the CSS `visibility` property, considering inline styles only.

use ego_tree::iter::Edge;
use ego_tree::{NodeId, NodeRef, Tree};
use scraper::Node;
use scraper::node::{Element, Text};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Visibility {
    Visible,
    Hidden,
}

impl Visibility {
    /// Returns the visibility of `element` given the one it inherits.
    fn of(element: &Element, inherited: Self) -> Self {
        // Pages hide `<html>` and `<body>` until their scripts have run.
        if matches!(element.name(), "html" | "body") {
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
fn is_json_ld(element: &Element) -> bool {
    element.name() == "script" && element.attr("type") == Some("application/ld+json")
}

/// Removes content hidden by `visibility`. An invisible element stays, without its text, while it
/// contains a visible one.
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
        if !node.value().is_element() {
            return;
        }
        let is_kept = self.ancestors.pop().is_some_and(|element| element.is_kept);
        if !is_kept {
            self.elements.push(node.id());
        } else if let Some(parent) = self.ancestors.last_mut() {
            parent.is_kept = true;
        }
    }

    fn remove_from(self, tree: &mut Tree<Node>) {
        for id in self.texts {
            if let Some(mut node) = tree.get_mut(id) {
                // The text still takes up space between its neighbors.
                *node.value() = Node::Text(Text { text: " ".into() });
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
        let html = scraper::Html::parse_fragment(&format!(r#"<p style="{style}"></p>"#));
        let selector = scraper::Selector::parse("p").unwrap();
        let element = html.select(&selector).next().unwrap().value();
        assert_eq!(Visibility::of(element, inherited), declared.unwrap_or(inherited));
    }
}
