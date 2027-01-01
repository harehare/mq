//! Turns the block tree into nodes: parses the inline content, pairs JSX tags and flattens lists and
//! tables.

use super::error::{MdxError, MdxErrorKind};
use super::flavor::Flavor;
use super::inline::{self, Document, MAX_NESTING};
use super::mdx::TagKind;
use super::tree::{Block, InlineBlock, InlineKind, JsxTag, ListBlock, QuoteBlock, TableItem};
use crate::node::{
    Blockquote, Footnote, Heading, Level, List, MdxJsxFlowElement, Node, Point, Position, TableAlign, TableCell,
};
use rustc_hash::FxHashSet;

/// The identifiers that references can resolve to.
#[derive(Clone, Debug, Default)]
pub struct ReferenceLabels {
    /// Normalized labels of link reference definitions.
    pub(super) definitions: FxHashSet<String>,
    /// Normalized labels of footnote definitions.
    pub(super) footnotes: FxHashSet<String>,
}

/// The identifiers of the content being parsed, and of the rest of the document.
#[derive(Clone, Copy)]
pub(super) struct References<'a> {
    pub(super) local: &'a ReferenceLabels,
    pub(super) outer: Option<&'a ReferenceLabels>,
}

impl References<'_> {
    pub(super) fn has_definition(&self, ident: &str) -> bool {
        self.local.definitions.contains(ident) || self.outer.is_some_and(|outer| outer.definitions.contains(ident))
    }

    pub(super) fn has_footnote(&self, ident: &str) -> bool {
        self.local.footnotes.contains(ident) || self.outer.is_some_and(|outer| outer.footnotes.contains(ident))
    }
}

pub(super) fn resolve(
    blocks: Vec<Block>,
    flavor: Flavor,
    outer: Option<&ReferenceLabels>,
) -> Result<Vec<Node>, MdxError> {
    let mut local = ReferenceLabels::default();
    collect(&blocks, &mut local);

    let mut nodes = Vec::new();
    flatten(
        blocks,
        Document {
            references: References { local: &local, outer },
            flavor,
        },
        &mut nodes,
    )?;
    Ok(nodes)
}

/// Like [`resolve`], but passes each top level node to `f` once it is complete.
pub(super) fn resolve_each(blocks: Vec<Block>, flavor: Flavor, mut f: impl FnMut(Node)) -> Result<(), MdxError> {
    let mut local = ReferenceLabels::default();
    collect(&blocks, &mut local);

    let doc = Document {
        references: References {
            local: &local,
            outer: None,
        },
        flavor,
    };
    let mut frames = Frames::new(0, element);
    for block in blocks {
        convert(block, doc, &mut frames)?;
        frames.root.drain(..).for_each(&mut f);
    }
    frames.finish().map(|_| ())
}

pub(super) fn collect(blocks: &[Block], references: &mut ReferenceLabels) {
    for block in blocks {
        match block {
            Block::Node(Node::Definition(definition)) => {
                references.definitions.insert(definition.ident.clone());
            }
            Block::Quote(quote) => collect(&quote.children, references),
            Block::Footnote(footnote) => {
                references.footnotes.insert(footnote.ident.clone());
                collect(&footnote.children, references);
            }
            Block::List(list) => list.items.iter().for_each(|item| collect(&item.children, references)),
            _ => {}
        }
    }
}

/// The JSX elements that are open while blocks are turned into nodes, and the nodes inside the
/// innermost one.
pub(super) struct Frames<T> {
    open: Vec<(JsxTag, Vec<T>)>,
    root: Vec<T>,
    element: fn(JsxTag, Vec<T>, Option<Point>) -> T,
}

impl<T> Frames<T> {
    pub(super) fn new(capacity: usize, element: fn(JsxTag, Vec<T>, Option<Point>) -> T) -> Self {
        Self {
            open: Vec::new(),
            root: Vec::with_capacity(capacity),
            element,
        }
    }

    /// The node list of the innermost open element, or the root.
    pub(super) fn target(&mut self) -> &mut Vec<T> {
        match self.open.last_mut() {
            Some((_, children)) => children,
            None => &mut self.root,
        }
    }

    pub(super) fn push(&mut self, node: T) {
        self.target().push(node);
    }

    pub(super) fn tag(&mut self, tag: JsxTag) -> Result<(), MdxError> {
        match tag.kind {
            TagKind::Open if self.open.len() >= MAX_NESTING => {
                return Err(MdxError::new(
                    MdxErrorKind::TooDeep { limit: MAX_NESTING },
                    Some(tag.position.start),
                ));
            }
            TagKind::Open => self.open.push((tag, Vec::new())),
            TagKind::SelfClosing => {
                let node = (self.element)(tag, Vec::new(), None);
                self.push(node);
            }
            TagKind::Close => {
                let Some((open, children)) = self.open.pop() else {
                    return Err(MdxError::new(
                        MdxErrorKind::UnopenedClosingTag,
                        Some(tag.position.start),
                    ));
                };
                if open.name != tag.name {
                    return Err(MdxError::new(
                        MdxErrorKind::MismatchedClosingTag {
                            closing: tag.name,
                            opening: open.name,
                            opened_at: Some(open.position.start),
                        },
                        Some(tag.position.start),
                    ));
                }
                let end = tag.position.end;
                let node = (self.element)(open, children, Some(end));
                self.push(node);
            }
        }
        Ok(())
    }

    /// The nodes of the root, or an error when an element is still open.
    pub(super) fn finish(mut self) -> Result<Vec<T>, MdxError> {
        if let Some((open, _)) = self.open.pop() {
            let opened_at = open.position.start;
            return Err(MdxError::new(
                MdxErrorKind::UnclosedFlowElement {
                    name: open.name,
                    opened_at: opened_at.clone(),
                },
                Some(opened_at),
            ));
        }
        Ok(self.root)
    }
}

fn element(tag: JsxTag, children: Vec<Node>, end: Option<Point>) -> Node {
    Node::from(MdxJsxFlowElement {
        children,
        position: Some(Position {
            start: tag.position.start,
            end: end.unwrap_or(tag.position.end),
        }),
        name: tag.name,
        attributes: tag.attributes,
    })
}

fn flatten(blocks: Vec<Block>, doc: Document<'_>, nodes: &mut Vec<Node>) -> Result<(), MdxError> {
    let mut frames = Frames::new(blocks.len(), element);

    // A paragraph becomes all of its inline nodes, so the count is only known once blocks are converted.
    // Reserving once from the rate of the first blocks avoids doubling a list of millions of nodes.
    let total = blocks.len();
    let checkpoint = if nodes.is_empty() && total >= 256 {
        total / 8
    } else {
        usize::MAX
    };

    for (index, block) in blocks.into_iter().enumerate() {
        if index == checkpoint {
            let root = &mut frames.root;
            let projected = root.len() * total / index;
            let wanted = projected + projected / 4;
            if wanted > root.capacity() {
                root.reserve_exact(wanted - root.len());
            }
        }
        convert(block, doc, &mut frames)?;
    }

    let mut root = frames.finish()?;
    if nodes.is_empty() {
        *nodes = root;
        nodes.shrink_to_fit();
    } else {
        nodes.append(&mut root);
    }

    Ok(())
}

/// Adds the nodes of `block` to `frames`.
fn convert(block: Block, doc: Document<'_>, frames: &mut Frames<Node>) -> Result<(), MdxError> {
    match block {
        Block::Node(mut node) => {
            // The lines of a label keep their indentation in the block tree.
            if let Node::Definition(definition) = &mut node
                && let Some(label) = definition.label.as_mut().filter(|label| label.contains(['\n', '\r']))
            {
                *label = inline::remove_line_indent(label).into_owned();
            }
            frames.push(node);
        }
        Block::Fenced(fenced) => frames.push(fenced.node),
        Block::Inline(block) => inline_block(block, doc, frames.target())?,
        Block::Quote(quote) => frames.push(quote_node(quote, doc)?),
        Block::List(list) => list_nodes(list, 0, doc, frames.target())?,
        Block::Footnote(footnote) => {
            let mut values = Vec::new();
            flatten(footnote.children, doc, &mut values)?;
            frames.push(Node::from(Footnote {
                ident: footnote.ident,
                values,
                position: Some(footnote.position),
            }));
        }
        Block::Table(items) => {
            for item in items {
                let node = match item {
                    TableItem::Cell {
                        row,
                        column,
                        position,
                        text,
                    } => Node::TableCell(TableCell {
                        values: match text {
                            Some(text) => inline::parse(&text.into_source(), doc)?,
                            None => Vec::new(),
                        },
                        column,
                        row,
                        position: Some(position),
                    }),
                    TableItem::Align { align, position } => Node::TableAlign(TableAlign {
                        align,
                        position: Some(position),
                    }),
                };
                frames.push(node);
            }
        }
        Block::Jsx(tag) => frames.tag(tag)?,
        Block::Error(error) => return Err(error),
    }
    Ok(())
}

/// A block quote, or a callout when the `callout` feature is enabled and its first line is a callout header.
fn quote_node(quote: QuoteBlock, doc: Document<'_>) -> Result<Node, MdxError> {
    #[cfg(feature = "callout")]
    let (header, children) = {
        let mut children = quote.children;
        (super::callout::take_header(&mut children), children)
    };
    #[cfg(not(feature = "callout"))]
    let children = quote.children;

    let mut values = Vec::new();
    flatten(children, doc, &mut values)?;
    let position = Some(quote.position);

    #[cfg(feature = "callout")]
    if let Some(header) = header {
        return Ok(Node::from(crate::node::Callout {
            kind: header.kind,
            fold: header.fold,
            title: header.title,
            values,
            position,
        }));
    }
    Ok(Node::Blockquote(Blockquote { values, position }))
}

fn inline_block(block: InlineBlock, doc: Document<'_>, nodes: &mut Vec<Node>) -> Result<(), MdxError> {
    let values = inline::parse(&block.source, doc)?;
    match block.kind {
        InlineKind::Paragraph => nodes.extend(values),
        InlineKind::Heading { depth, position } => nodes.push(Node::Heading(Heading {
            depth,
            values,
            position: Some(position),
        })),
    }
    Ok(())
}

/// Emits one flat `Node::List` per item, followed by the items of its nested lists one level deeper.
fn list_nodes(list: ListBlock, level: Level, doc: Document<'_>, nodes: &mut Vec<Node>) -> Result<(), MdxError> {
    for (index, item) in list.items.into_iter().enumerate() {
        let is_list = |block: &Block| matches!(block, Block::List(_));
        // Most items have no nested list, and then need no second `Vec`.
        let (nested, others): (Vec<_>, Vec<_>) = if item.children.iter().any(is_list) {
            item.children.into_iter().partition(is_list)
        } else {
            (Vec::new(), item.children)
        };
        let mut values = Vec::new();
        flatten(others, doc, &mut values)?;
        let position = match (
            values.first().and_then(Node::position),
            values.last().and_then(Node::position),
        ) {
            (Some(first), Some(last)) => Position {
                start: first.start.clone(),
                end: last.end.clone(),
            },
            _ => Position {
                start: item.position.start,
                end: item.content_end,
            },
        };

        nodes.push(Node::List(List {
            values,
            index: saturating_u32(index),
            level,
            ordered: list.ordered,
            checked: item.checked,
            spread: list.spread,
            start: list.start,
            marker: Some(list.marker),
            position: Some(position),
        }));

        for block in nested {
            if let Block::List(sub_list) = block {
                list_nodes(sub_list, level + 1, doc, nodes)?;
            }
        }
    }
    Ok(())
}

/// Narrows a count to the `u32` that nodes store. Counts are bounded by lines and columns, which are `u32`.
fn saturating_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}
