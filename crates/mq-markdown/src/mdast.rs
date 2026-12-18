//! The document as an [mdast](https://github.com/syntax-tree/mdast) tree, for tools of the unist
//! ecosystem. Serialized with serde, it has the node types and field names of mdast, GFM, frontmatter,
//! math and MDX. Positions have no `offset`, and there is no `estree` in MDX nodes.
//!
//! The `wikilink`, `embed` and `callout` features add node types of their own.
//!
//! ```rust
//! use mq_markdown::{ParseOptions, mdast};
//!
//! let root = mdast::parse("# Hello", &ParseOptions::default()).unwrap();
//! let json = serde_json::to_string(&root).unwrap();
//! assert!(json.starts_with(r#"{"type":"root""#));
//! ```

use crate::{ParseOptions, Position};
use serde::Serialize;

/// The column alignment of a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Align {
    /// Left aligned.
    Left,
    /// Right aligned.
    Right,
    /// Centered.
    Center,
}

/// How a reference is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReferenceType {
    /// `[text]`
    Shortcut,
    /// `[text][]`
    Collapsed,
    /// `[text][label]`
    Full,
}

/// An attribute of a JSX element.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum MdxAttribute {
    /// `name` or `name=value`.
    MdxJsxAttribute {
        /// The name of the attribute.
        name: String,
        /// The value, if any.
        value: Option<MdxAttributeValue>,
    },
    /// `{...value}`
    MdxJsxExpressionAttribute {
        /// The source of the expression.
        value: String,
    },
}

/// The value of a JSX attribute.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum MdxAttributeValue {
    /// A string.
    Literal(String),
    /// An expression in braces.
    Expression(MdxAttributeValueExpression),
}

/// An expression as the value of a JSX attribute.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename = "mdxJsxAttributeValueExpression")]
pub struct MdxAttributeValueExpression {
    /// The source of the expression.
    pub value: String,
}

/// A node of an mdast tree.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
#[non_exhaustive]
#[allow(missing_docs)]
pub enum Node {
    Root {
        children: Vec<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    Paragraph {
        children: Vec<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    Heading {
        depth: u8,
        children: Vec<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    ThematicBreak {
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    Blockquote {
        children: Vec<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    List {
        ordered: bool,
        start: Option<u32>,
        spread: bool,
        children: Vec<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    ListItem {
        spread: bool,
        checked: Option<bool>,
        children: Vec<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    Html {
        value: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    Code {
        lang: Option<String>,
        meta: Option<String>,
        value: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    Definition {
        identifier: String,
        label: Option<String>,
        url: String,
        title: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    Text {
        value: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    Emphasis {
        children: Vec<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    Strong {
        children: Vec<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    Delete {
        children: Vec<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    InlineCode {
        value: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    Break {
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    Link {
        url: String,
        title: Option<String>,
        children: Vec<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    Image {
        url: String,
        title: Option<String>,
        alt: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    LinkReference {
        identifier: String,
        label: Option<String>,
        reference_type: ReferenceType,
        children: Vec<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    ImageReference {
        identifier: String,
        label: Option<String>,
        reference_type: ReferenceType,
        alt: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    Table {
        align: Vec<Option<Align>>,
        children: Vec<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    TableRow {
        children: Vec<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    TableCell {
        children: Vec<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    FootnoteDefinition {
        identifier: String,
        label: Option<String>,
        children: Vec<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    FootnoteReference {
        identifier: String,
        label: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    Yaml {
        value: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    Toml {
        value: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    Math {
        meta: Option<String>,
        value: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    InlineMath {
        value: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    MdxJsxFlowElement {
        name: Option<String>,
        attributes: Vec<MdxAttribute>,
        children: Vec<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    MdxJsxTextElement {
        name: Option<String>,
        attributes: Vec<MdxAttribute>,
        children: Vec<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    MdxFlowExpression {
        value: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    MdxTextExpression {
        value: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    MdxjsEsm {
        value: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    /// `[[target|text]]`
    #[cfg(feature = "wikilink")]
    WikiLink {
        target: String,
        text: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    /// `![[target|display]]`
    #[cfg(feature = "embed")]
    Embed {
        target: String,
        display: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
    /// A block quote that starts with `[!kind]`.
    #[cfg(feature = "callout")]
    Callout {
        kind: String,
        fold: Option<char>,
        title: Option<String>,
        children: Vec<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<Position>,
    },
}

impl Node {
    /// Where the node is in the source, if known.
    pub fn position(&self) -> Option<&Position> {
        match self {
            Self::Root { position, .. }
            | Self::Paragraph { position, .. }
            | Self::Heading { position, .. }
            | Self::ThematicBreak { position, .. }
            | Self::Blockquote { position, .. }
            | Self::List { position, .. }
            | Self::ListItem { position, .. }
            | Self::Html { position, .. }
            | Self::Code { position, .. }
            | Self::Definition { position, .. }
            | Self::Text { position, .. }
            | Self::Emphasis { position, .. }
            | Self::Strong { position, .. }
            | Self::Delete { position, .. }
            | Self::InlineCode { position, .. }
            | Self::Break { position, .. }
            | Self::Link { position, .. }
            | Self::Image { position, .. }
            | Self::LinkReference { position, .. }
            | Self::ImageReference { position, .. }
            | Self::Table { position, .. }
            | Self::TableRow { position, .. }
            | Self::TableCell { position, .. }
            | Self::FootnoteDefinition { position, .. }
            | Self::FootnoteReference { position, .. }
            | Self::Yaml { position, .. }
            | Self::Toml { position, .. }
            | Self::Math { position, .. }
            | Self::InlineMath { position, .. }
            | Self::MdxJsxFlowElement { position, .. }
            | Self::MdxJsxTextElement { position, .. }
            | Self::MdxFlowExpression { position, .. }
            | Self::MdxTextExpression { position, .. }
            | Self::MdxjsEsm { position, .. } => position.as_ref(),
            #[cfg(feature = "wikilink")]
            Self::WikiLink { position, .. } => position.as_ref(),
            #[cfg(feature = "embed")]
            Self::Embed { position, .. } => position.as_ref(),
            #[cfg(feature = "callout")]
            Self::Callout { position, .. } => position.as_ref(),
        }
    }
}

/// Reads Markdown as an mdast [`Node::Root`].
pub fn parse(content: &str, options: &ParseOptions) -> miette::Result<Node> {
    crate::parser::parse_mdast(content, options.frontmatter, false)
}

/// Reads MDX as an mdast [`Node::Root`].
pub fn parse_mdx(content: &str, options: &ParseOptions) -> miette::Result<Node> {
    crate::parser::parse_mdast(content, options.frontmatter, true)
}
