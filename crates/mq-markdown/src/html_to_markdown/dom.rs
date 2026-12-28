//! HTML tree built by `html5ever`.

use std::borrow::Cow;
use std::cell::{Ref, RefCell};

use ego_tree::{NodeId, NodeRef, Tree};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::{Attribute, QualName, local_name, ns};

#[derive(Debug)]
pub(crate) enum Node {
    Document,
    /// The contents of a `<template>`.
    Fragment,
    Doctype,
    Comment(StrTendril),
    Text(StrTendril),
    Element(Element),
}

impl Node {
    pub(crate) fn as_element(&self) -> Option<&Element> {
        match self {
            Node::Element(element) => Some(element),
            _ => None,
        }
    }

    pub(crate) fn is_element(&self) -> bool {
        matches!(self, Node::Element(_))
    }
}

#[derive(Debug)]
pub(crate) struct Element {
    name: QualName,
    /// Sorted by name.
    attrs: Vec<(QualName, StrTendril)>,
}

impl Element {
    fn new(name: QualName, attrs: Vec<Attribute>) -> Self {
        let mut attrs: Vec<_> = attrs.into_iter().map(|attr| (attr.name, attr.value)).collect();
        attrs.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        Self { name, attrs }
    }

    pub(crate) fn name(&self) -> &str {
        &self.name.local
    }

    /// SVG and MathML elements can share a name with HTML elements.
    pub(crate) fn is_html(&self) -> bool {
        self.name.ns == ns!(html)
    }

    /// Returns the value of the attribute `name` that has no namespace.
    pub(crate) fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(key, _)| key.prefix.is_none() && key.ns == ns!() && &*key.local == name)
            .map(|(_, value)| &**value)
    }

    pub(crate) fn attrs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.attrs.iter().map(|(name, value)| (&*name.local, &**value))
    }

    pub(crate) fn has_class(&self, class: &str) -> bool {
        self.attr("class")
            .is_some_and(|classes| classes.split_ascii_whitespace().any(|c| c == class))
    }
}

/// A parsed HTML document.
#[derive(Debug)]
pub struct HtmlDocument {
    pub(crate) tree: Tree<Node>,
}

impl HtmlDocument {
    /// Parses `html` as a browser does. The depth of the tree is not limited, so walk it
    /// without recursion, or use [`parse_html_document`](crate::parse_html_document).
    pub fn parse(html: &str) -> Self {
        let sink = Sink(RefCell::new(Tree::new(Node::Document)));
        html5ever::parse_document(sink, Default::default()).one(html)
    }

    /// Returns the `<html>` element.
    pub fn root_element(&self) -> HtmlElementRef<'_> {
        self.tree
            .root()
            .children()
            .find_map(HtmlElementRef::wrap)
            .expect("the parser always creates the html element")
    }

    /// Returns all elements in document order.
    pub fn elements(&self) -> impl Iterator<Item = HtmlElementRef<'_>> {
        self.tree.root().descendants().filter_map(HtmlElementRef::wrap)
    }

    pub(crate) fn element(&self, id: NodeId) -> Option<HtmlElementRef<'_>> {
        self.tree.get(id).and_then(HtmlElementRef::wrap)
    }
}

/// A child of an element.
#[derive(Debug, Clone, Copy)]
pub enum HtmlChild<'a> {
    /// A child element.
    Element(HtmlElementRef<'a>),
    /// A run of text.
    Text(&'a str),
}

/// An element of an [`HtmlDocument`].
#[derive(Debug, Clone, Copy)]
pub struct HtmlElementRef<'a> {
    node: NodeRef<'a, Node>,
    element: &'a Element,
}

impl<'a> HtmlElementRef<'a> {
    pub(crate) fn wrap(node: NodeRef<'a, Node>) -> Option<Self> {
        node.value().as_element().map(|element| Self { node, element })
    }

    /// Returns the tag name.
    pub fn name(&self) -> &'a str {
        self.element.name()
    }

    /// Returns the value of an attribute.
    pub fn attr(&self, name: &str) -> Option<&'a str> {
        self.element.attr(name)
    }

    /// Returns the attribute names and values, ordered by name.
    pub fn attrs(&self) -> impl Iterator<Item = (&'a str, &'a str)> + use<'a> {
        self.element.attrs()
    }

    /// Returns the child elements and text, without comments and `<template>` contents.
    pub fn children(&self) -> impl Iterator<Item = HtmlChild<'a>> + use<'a> {
        self.node.children().filter_map(|child| match child.value() {
            Node::Text(text) => Some(HtmlChild::Text(text)),
            _ => Self::wrap(child).map(HtmlChild::Element),
        })
    }

    /// Returns the elements inside this one in document order.
    pub fn descendants(&self) -> impl Iterator<Item = HtmlElementRef<'a>> + use<'a> {
        self.node.descendants().skip(1).filter_map(Self::wrap)
    }

    /// Returns the text of this element and the elements inside it.
    pub fn text(&self) -> impl Iterator<Item = &'a str> + use<'a> {
        self.node.descendants().filter_map(|node| match node.value() {
            Node::Text(text) => Some(&**text),
            _ => None,
        })
    }

    pub(crate) fn value(&self) -> &'a Element {
        self.element
    }

    pub(crate) fn id(&self) -> NodeId {
        self.node.id()
    }

    pub(crate) fn node(&self) -> NodeRef<'a, Node> {
        self.node
    }

    /// Returns `None` for the root and for the direct contents of a `<template>`.
    pub(crate) fn parent(&self) -> Option<HtmlElementRef<'a>> {
        self.node.parent().and_then(Self::wrap)
    }

    pub(crate) fn child_elements(&self) -> impl Iterator<Item = HtmlElementRef<'a>> + use<'a> {
        self.node.children().filter_map(Self::wrap)
    }

    pub(crate) fn ancestors(&self) -> impl Iterator<Item = HtmlElementRef<'a>> + use<'a> {
        self.node.ancestors().filter_map(Self::wrap)
    }
}

/// Builds the tree for `html5ever`, following the tree sink of `scraper` (ISC license).
/// Handles are only ever passed back for nodes it created.
struct Sink(RefCell<Tree<Node>>);

impl Sink {
    fn orphan(&self, node: Node) -> NodeId {
        self.0.borrow_mut().orphan(node).id()
    }
}

impl TreeSink for Sink {
    type Output = HtmlDocument;
    type Handle = NodeId;
    type ElemName<'a> = Ref<'a, QualName>;

    fn finish(self) -> HtmlDocument {
        HtmlDocument {
            tree: self.0.into_inner(),
        }
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn get_document(&self) -> NodeId {
        self.0.borrow().root().id()
    }

    fn same_node(&self, x: &NodeId, y: &NodeId) -> bool {
        x == y
    }

    fn elem_name<'a>(&'a self, target: &NodeId) -> Ref<'a, QualName> {
        Ref::map(self.0.borrow(), |tree| {
            &tree
                .get(*target)
                .and_then(|node| node.value().as_element())
                .expect("html5ever only asks for the names of elements")
                .name
        })
    }

    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, _flags: ElementFlags) -> NodeId {
        let is_template = name.ns == ns!(html) && name.local == local_name!("template");
        let mut tree = self.0.borrow_mut();
        let mut node = tree.orphan(Node::Element(Element::new(name, attrs)));
        if is_template {
            node.append(Node::Fragment);
        }
        node.id()
    }

    fn create_comment(&self, text: StrTendril) -> NodeId {
        self.orphan(Node::Comment(text))
    }

    // The HTML parser reads `<?...>` as a comment.
    fn create_pi(&self, _target: StrTendril, data: StrTendril) -> NodeId {
        self.orphan(Node::Comment(data))
    }

    fn append_doctype_to_document(&self, _name: StrTendril, _public_id: StrTendril, _system_id: StrTendril) {
        self.0.borrow_mut().root_mut().append(Node::Doctype);
    }

    /// Adjacent text is merged into one node.
    fn append(&self, parent: &NodeId, child: NodeOrText<NodeId>) {
        let mut tree = self.0.borrow_mut();
        let Some(mut parent) = tree.get_mut(*parent) else {
            return;
        };
        match child {
            NodeOrText::AppendNode(id) => {
                parent.append_id(id);
            }
            NodeOrText::AppendText(text) => {
                if let Some(mut last) = parent.last_child()
                    && let Node::Text(previous) = last.value()
                {
                    previous.push_tendril(&text);
                } else {
                    parent.append(Node::Text(text));
                }
            }
        }
    }

    fn append_before_sibling(&self, sibling: &NodeId, new_node: NodeOrText<NodeId>) {
        let mut tree = self.0.borrow_mut();
        if let NodeOrText::AppendNode(id) = new_node
            && let Some(mut node) = tree.get_mut(id)
        {
            node.detach();
        }
        let Some(mut sibling) = tree.get_mut(*sibling) else {
            return;
        };
        if sibling.parent().is_none() {
            return;
        }
        match new_node {
            NodeOrText::AppendNode(id) => {
                sibling.insert_id_before(id);
            }
            NodeOrText::AppendText(text) => {
                if let Some(mut previous) = sibling.prev_sibling()
                    && let Node::Text(previous) = previous.value()
                {
                    previous.push_tendril(&text);
                } else {
                    sibling.insert_before(Node::Text(text));
                }
            }
        }
    }

    fn append_based_on_parent_node(&self, element: &NodeId, prev_element: &NodeId, child: NodeOrText<NodeId>) {
        let has_parent = self
            .0
            .borrow()
            .get(*element)
            .is_some_and(|node| node.parent().is_some());
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn remove_from_parent(&self, target: &NodeId) {
        if let Some(mut node) = self.0.borrow_mut().get_mut(*target) {
            node.detach();
        }
    }

    fn reparent_children(&self, node: &NodeId, new_parent: &NodeId) {
        if let Some(mut new_parent) = self.0.borrow_mut().get_mut(*new_parent) {
            new_parent.reparent_from_id_append(*node);
        }
    }

    fn add_attrs_if_missing(&self, target: &NodeId, attrs: Vec<Attribute>) {
        let mut tree = self.0.borrow_mut();
        let Some(mut node) = tree.get_mut(*target) else {
            return;
        };
        let Node::Element(element) = node.value() else {
            return;
        };
        for attr in attrs {
            if let Err(index) = element.attrs.binary_search_by(|(name, _)| name.cmp(&attr.name)) {
                element.attrs.insert(index, (attr.name, attr.value));
            }
        }
    }

    /// The fragment that [`Sink::create_element`] adds to a template.
    fn get_template_contents(&self, target: &NodeId) -> NodeId {
        self.0
            .borrow()
            .get(*target)
            .and_then(|node| node.first_child())
            .map_or(*target, |contents| contents.id())
    }
}

#[cfg(test)]
impl HtmlDocument {
    /// Serializes the document.
    pub(crate) fn to_html(&self) -> String {
        use ego_tree::iter::Edge;
        use html5ever::serialize::{Serialize, SerializeOpts, Serializer, TraversalScope, serialize};

        struct Root<'a>(NodeRef<'a, Node>);

        impl Serialize for Root<'_> {
            fn serialize<S: Serializer>(&self, serializer: &mut S, _scope: TraversalScope) -> std::io::Result<()> {
                for edge in self.0.traverse() {
                    match edge {
                        Edge::Open(node) => match node.value() {
                            Node::Element(element) => serializer.start_elem(
                                element.name.clone(),
                                element.attrs.iter().map(|(name, value)| (name, &**value)),
                            )?,
                            Node::Text(text) => serializer.write_text(text)?,
                            Node::Comment(comment) => serializer.write_comment(comment)?,
                            _ => {}
                        },
                        Edge::Close(node) => {
                            if let Node::Element(element) = node.value() {
                                serializer.end_elem(element.name.clone())?;
                            }
                        }
                    }
                }
                Ok(())
            }
        }

        let options = SerializeOpts {
            traversal_scope: TraversalScope::IncludeNode,
            ..Default::default()
        };
        let mut buffer = Vec::new();
        serialize(&mut buffer, &Root(self.tree.root()), options).expect("writing to a Vec");
        String::from_utf8(buffer).expect("the input is a str")
    }
}
