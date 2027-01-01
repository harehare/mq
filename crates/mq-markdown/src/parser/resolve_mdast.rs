//! Turns the block tree into an mdast tree. Unlike [`super::resolve`], it keeps paragraphs and the
//! nesting of lists and tables.

use super::error::MdxError;
use super::flavor::Flavor;
use super::inline::{self, Document};
use super::line::{BOM, to_u32};
use super::render_html::is_spread;
use super::resolve::{Frames, ReferenceLabels, References, collect};
use super::tree::{Block, InlineBlock, InlineKind, InlineSource, JsxTag, ListBlock, QuoteBlock, TableItem};
use crate::mdast::{self, Align, MdxAttribute, MdxAttributeValue, MdxAttributeValueExpression, ReferenceType};
use crate::node::{self, MdxAttributeContent, Point, Position, TableAlignKind};

pub(super) fn resolve(content: &str, blocks: Vec<Block>, flavor: Flavor) -> Result<mdast::Node, MdxError> {
    let mut local = ReferenceLabels::default();

    collect(&blocks, &mut local);

    let context = Context {
        doc: Document {
            references: References {
                local: &local,
                outer: None,
            },
            flavor,
        },
        lines: line_starts(content),
        content,
    };

    Ok(mdast::Node::Root {
        children: flow(blocks, &context)?,
        position: Some(Position {
            start: Point { line: 1, column: 1 },
            end: end_of(content),
        }),
    })
}

struct Context<'a> {
    doc: Document<'a>,
    content: &'a str,
    /// The offset in `content` where each line starts.
    lines: Vec<usize>,
}

impl Context<'_> {
    /// The text of the line of `point`, from that column on.
    fn rest_of_line(&self, point: &Point) -> &str {
        let Some(&start) = self.lines.get(point.line as usize - 1) else {
            return "";
        };
        let line = self.content[start..].split(['\n', '\r']).next().unwrap_or_default();
        let mut column = 1;
        let offset = line.char_indices().find_map(|(index, char)| {
            let found = column >= point.column;
            column += to_u32(char.len_utf16());
            found.then_some(index)
        });

        &line[offset.unwrap_or(line.len())..]
    }

    /// Moves the end of `position` over the following lines that have only quote markers.
    fn extend_over_quote_blanks(&self, position: &mut Position, last_line: u32) {
        for line in position.end.line + 1..=last_line {
            let text = self.rest_of_line(&Point { line, column: 1 });

            if !text.contains('>') || !text.chars().all(|char| matches!(char, '>' | ' ' | '\t')) {
                break;
            }

            position.end = Point {
                line,
                column: 1 + to_u32(text.len()),
            };
        }
    }

    /// Moves the start of `position` past the indentation, as mdast does for most blocks.
    fn skip_indent(&self, mut position: Position) -> Position {
        let rest = self.rest_of_line(&position.start);
        position.start.column += to_u32(rest.len() - rest.trim_start_matches([' ', '\t']).len());
        position
    }
}

fn line_starts(content: &str) -> Vec<usize> {
    let bytes = content.as_bytes();
    let first = if content.starts_with(BOM) { BOM.len_utf8() } else { 0 };

    std::iter::once(first)
        .chain(
            memchr::memchr2_iter(b'\n', b'\r', bytes)
                .filter(|&index| !(bytes[index] == b'\r' && bytes.get(index + 1) == Some(&b'\n')))
                .map(|index| index + 1),
        )
        .collect()
}

/// The position after the last character of `content`.
fn end_of(content: &str) -> Point {
    let content = content.strip_prefix(BOM).unwrap_or(content);
    let mut point = Point { line: 1, column: 1 };
    let mut chars = content.chars().peekable();

    while let Some(char) = chars.next() {
        match char {
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' | '\r' => {
                point.line += 1;
                point.column = 1;
            }
            char => point.column += to_u32(char.len_utf16()),
        }
    }
    point
}

fn flow(blocks: Vec<Block>, context: &Context<'_>) -> Result<Vec<mdast::Node>, MdxError> {
    let mut frames = Frames::new(blocks.len(), element);
    for block in blocks {
        match block {
            Block::Node(node) => {
                let mut node = convert(node, None);

                if let mdast::Node::ThematicBreak {
                    position: Some(position),
                }
                | mdast::Node::Definition {
                    position: Some(position),
                    ..
                } = &mut node
                {
                    *position = context.skip_indent(position.clone());
                }
                frames.push(node);
            }
            Block::Fenced(fenced) => {
                let mut node = convert(fenced.node, None);

                if let mdast::Node::Math {
                    meta,
                    position: Some(position),
                    ..
                } = &mut node
                {
                    let info = context
                        .rest_of_line(&position.start)
                        .trim_start_matches([' ', '\t', '$'])
                        .trim_end();
                    *meta = (!info.is_empty()).then(|| inline::unescape(info));
                }
                frames.push(node);
            }
            Block::Inline(block) => {
                let mut node = inline_block(block, context)?;

                if let mdast::Node::Heading {
                    position: Some(position),
                    ..
                } = &mut node
                {
                    include_definitions(position, frames.target());
                }
                frames.push(node);
            }
            Block::Quote(quote) => frames.push(quote_node(quote, context)?),
            Block::List(list) => frames.push(list_node(list, context)?),
            Block::Footnote(footnote) => {
                let children = flow(footnote.children, context)?;
                let mut position = context.skip_indent(footnote.position);

                position.end = children.last().and_then(mdast::Node::position).map_or_else(
                    || {
                        let mut end = position.start.clone();
                        end.column += to_u32(context.rest_of_line(&end).encode_utf16().count());
                        end
                    },
                    |last| last.end.clone(),
                );
                frames.push(mdast::Node::FootnoteDefinition {
                    label: Some(inline::unescape(&footnote.label)),
                    identifier: footnote.ident,
                    children,
                    position: Some(position),
                });
            }
            Block::Table(items) => frames.push(table(items, context)?),
            Block::Jsx(tag) => frames.tag(tag)?,
            Block::Error(error) => return Err(error),
        }
    }
    frames.finish()
}

fn include_definitions(heading: &mut Position, before: &[mdast::Node]) {
    if heading.start.line == heading.end.line {
        return;
    }
    for node in before.iter().rev() {
        match node {
            mdast::Node::Definition {
                position: Some(position),
                ..
            } if position.end.line + 1 == heading.start.line => heading.start = position.start.clone(),
            _ => break,
        }
    }
}

fn element(tag: JsxTag, children: Vec<mdast::Node>, end: Option<Point>) -> mdast::Node {
    mdast::Node::MdxJsxFlowElement {
        name: tag.name,
        attributes: attributes(tag.attributes),
        children,
        position: Some(Position {
            start: tag.position.start,
            end: end.unwrap_or(tag.position.end),
        }),
    }
}

fn attributes(attributes: Vec<MdxAttributeContent>) -> Vec<MdxAttribute> {
    attributes
        .into_iter()
        .map(|attribute| match attribute {
            MdxAttributeContent::Expression(value) => MdxAttribute::MdxJsxExpressionAttribute { value: value.into() },
            MdxAttributeContent::Property(property) => MdxAttribute::MdxJsxAttribute {
                name: property.name.into(),
                value: property.value.map(|value| match value {
                    node::MdxAttributeValue::Literal(value) => MdxAttributeValue::Literal(value.into()),
                    node::MdxAttributeValue::Expression(value) => {
                        MdxAttributeValue::Expression(MdxAttributeValueExpression { value: value.into() })
                    }
                }),
            },
        })
        .collect()
}

fn inlines(source: &InlineSource, doc: Document<'_>) -> Result<Vec<mdast::Node>, MdxError> {
    Ok(children(inline::parse(source, doc)?, Some(source)))
}

/// Converts `nodes`, joining adjacent text.
fn children(nodes: Vec<node::Node>, source: Option<&InlineSource>) -> Vec<mdast::Node> {
    let mut children: Vec<mdast::Node> = Vec::with_capacity(nodes.len());
    for node in nodes {
        match (children.last_mut(), convert(node, source)) {
            (
                Some(mdast::Node::Text { value, position }),
                mdast::Node::Text {
                    value: next,
                    position: next_position,
                },
            ) => {
                value.push_str(&next);
                if let (Some(position), Some(next_position)) = (position, next_position) {
                    position.end = next_position.end;
                }
            }
            (_, node) => children.push(node),
        }
    }
    children
}

fn inline_block(block: InlineBlock, context: &Context<'_>) -> Result<mdast::Node, MdxError> {
    let children = inlines(&block.source, context.doc)?;
    Ok(match block.kind {
        InlineKind::Paragraph => {
            // The trailing whitespace of the last line is not inline content, but is in the paragraph.
            let mut end = block.source.end_point(block.source.text.len());
            let rest = context.rest_of_line(&end);

            if rest.trim_start_matches([' ', '\t']).is_empty() {
                end.column += to_u32(rest.len());
            }

            mdast::Node::Paragraph {
                children,
                position: Some(Position {
                    start: block.source.point(0),
                    end,
                }),
            }
        }
        InlineKind::Heading { depth, position } => mdast::Node::Heading {
            depth: depth.get(),
            children,
            position: Some(context.skip_indent(position)),
        },
    })
}

fn quote_node(quote: QuoteBlock, context: &Context<'_>) -> Result<mdast::Node, MdxError> {
    #[cfg(feature = "callout")]
    let (header, blocks) = {
        let mut blocks = quote.children;
        (super::callout::take_header(&mut blocks), blocks)
    };
    #[cfg(not(feature = "callout"))]
    let blocks = quote.children;

    let mut children = flow(blocks, context)?;
    for child in &mut children {
        if let mdast::Node::List {
            position: Some(position),
            ..
        } = child
        {
            context.extend_over_quote_blanks(position, quote.position.end.line);
        }
    }
    let position = Some(context.skip_indent(quote.position));

    #[cfg(feature = "callout")]
    if let Some(header) = header {
        return Ok(mdast::Node::Callout {
            kind: header.kind,
            fold: header.fold,
            title: header.title,
            children,
            position,
        });
    }
    Ok(mdast::Node::Blockquote { children, position })
}

fn list_node(list: ListBlock, context: &Context<'_>) -> Result<mdast::Node, MdxError> {
    let mut items = Vec::with_capacity(list.items.len());
    let mut bounds: Option<Position> = None;

    for item in list.items {
        let position = context.skip_indent(Position {
            start: item.position.start,
            end: item.content_end,
        });
        match &mut bounds {
            Some(bounds) => bounds.end = position.end.clone(),
            None => bounds = Some(position.clone()),
        }
        items.push(mdast::Node::ListItem {
            spread: is_spread(&item.children),
            checked: item.checked,
            children: flow(item.children, context)?,
            position: Some(position),
        });
    }

    Ok(mdast::Node::List {
        ordered: list.ordered,
        start: list.start,
        spread: list.spread,
        children: items,
        position: bounds,
    })
}

/// Groups the flat cells of a table into rows.
fn table(items: Vec<TableItem>, context: &Context<'_>) -> Result<mdast::Node, MdxError> {
    let mut align = Vec::new();
    let mut rows: Vec<(u32, Position, Vec<mdast::Node>)> = Vec::new();
    let mut end = None;

    for item in items {
        match item {
            TableItem::Cell {
                row,
                column,
                position,
                text,
            } => {
                // Only the first cell of a row can be indented.
                let position = match column {
                    0 => context.skip_indent(position),
                    _ => position,
                };
                end = Some(position.end.clone());
                let children = match text {
                    Some(text) => inlines(&text.into_source(), context.doc)?,
                    None => Vec::new(),
                };
                let cell = mdast::Node::TableCell {
                    children,
                    position: Some(position.clone()),
                };
                match rows.last_mut() {
                    Some((last, bounds, cells)) if *last == row => {
                        bounds.end = position.end;
                        cells.push(cell);
                    }
                    _ => rows.push((row, position, vec![cell])),
                }
            }
            TableItem::Align { align: kinds, position } => {
                // The delimiter row ends with its line, not where its position does.
                let mut point = position.start;
                point.column = 1;
                point.column += to_u32(context.rest_of_line(&point).trim_end().len());
                if rows.len() == 1 && end.as_ref().is_none_or(|end: &Point| end.line < point.line) {
                    end = Some(point);
                }
                align = kinds
                    .into_iter()
                    .map(|kind| match kind {
                        TableAlignKind::Left => Some(Align::Left),
                        TableAlignKind::Right => Some(Align::Right),
                        TableAlignKind::Center => Some(Align::Center),
                        TableAlignKind::None => None,
                    })
                    .collect();
            }
        }
    }
    let position = rows.first().zip(end).map(|((_, first, _), end)| Position {
        start: first.start.clone(),
        end,
    });

    Ok(mdast::Node::Table {
        align,
        children: rows
            .into_iter()
            .map(|(_, position, children)| mdast::Node::TableRow {
                children,
                position: Some(position),
            })
            .collect(),
        position,
    })
}

/// The kind of the reference at `position`, and its label as written.
fn reference(source: Option<&InlineSource>, position: Option<&Position>) -> (ReferenceType, Option<String>) {
    let Some((source, position)) = source.zip(position) else {
        return (ReferenceType::Shortcut, None);
    };
    let range = source.offset(&position.start)..source.offset(&position.end);
    let text = source.text.get(range).unwrap_or_default();
    let text = text.strip_prefix('!').unwrap_or(text);
    // `[a\\[]` also ends with `[]`, without being collapsed.
    let (text, collapsed) = match text.strip_suffix("[]").filter(|text| text.ends_with(']')) {
        Some(text) => (text, true),
        None => (text, false),
    };
    let inner = text.strip_suffix(']').unwrap_or(text);
    // A full reference ends with a label, which has no unescaped brackets, right after the text.
    let full = inner
        .rmatch_indices('[')
        .find(|(index, _)| !inner[..*index].ends_with('\\'))
        .filter(|(index, _)| !collapsed && inner[..*index].ends_with(']'));
    let (kind, label) = match full {
        Some((index, _)) => (ReferenceType::Full, &inner[index + 1..]),
        None if collapsed => (ReferenceType::Collapsed, inner.strip_prefix('[').unwrap_or(inner)),
        None => (ReferenceType::Shortcut, inner.strip_prefix('[').unwrap_or(inner)),
    };
    let label = inline::unescape(label);

    (kind, Some(label))
}

/// Converts a node that the block or inline parser made.
fn convert(node: node::Node, source: Option<&InlineSource>) -> mdast::Node {
    match node {
        node::Node::Text(text) => mdast::Node::Text {
            value: text.value,
            position: text.position,
        },
        node::Node::Emphasis(node) => mdast::Node::Emphasis {
            children: children(node.values, source),
            position: node.position,
        },
        node::Node::Strong(node) => mdast::Node::Strong {
            children: children(node.values, source),
            position: node.position,
        },
        node::Node::Delete(node) => mdast::Node::Delete {
            children: children(node.values, source),
            position: node.position,
        },
        node::Node::CodeInline(node) => mdast::Node::InlineCode {
            value: node.value.into(),
            position: node.position,
        },
        node::Node::MathInline(node) => mdast::Node::InlineMath {
            value: node.value.into(),
            position: node.position,
        },
        node::Node::Break(node) => mdast::Node::Break {
            position: node.position,
        },
        node::Node::Html(node) => mdast::Node::Html {
            value: node.value,
            position: node.position,
        },
        node::Node::Link(node) => mdast::Node::Link {
            url: node.url.0,
            title: node.title.map(|title| title.0),
            children: children(node.values, source),
            position: node.position,
        },
        node::Node::LinkRef(node) => {
            let (reference_type, label) = reference(source, node.position.as_ref());
            mdast::Node::LinkReference {
                identifier: node.ident,
                label: label.or(node.label),
                reference_type,
                children: children(node.values, source),
                position: node.position,
            }
        }
        node::Node::Image(node) => mdast::Node::Image {
            url: node.url,
            title: node.title,
            alt: node.alt,
            position: node.position,
        },
        node::Node::ImageRef(node) => {
            let (reference_type, label) = reference(source, node.position.as_ref());
            mdast::Node::ImageReference {
                identifier: node.ident,
                label: label.or(node.label),
                reference_type,
                alt: node.alt,
                position: node.position,
            }
        }
        node::Node::FootnoteRef(node) => mdast::Node::FootnoteReference {
            identifier: node.ident,
            label: node.label,
            position: node.position,
        },
        node::Node::Definition(node) => mdast::Node::Definition {
            identifier: node.ident,
            label: node.label,
            url: node.url.0,
            title: node.title.map(|title| title.0),
            position: node.position,
        },
        node::Node::Code(node) => mdast::Node::Code {
            lang: node.lang,
            meta: node.meta,
            value: node.value,
            position: node.position,
        },
        node::Node::Math(node) => mdast::Node::Math {
            meta: None,
            value: node.value,
            position: node.position,
        },
        node::Node::HorizontalRule(node) => mdast::Node::ThematicBreak {
            position: node.position,
        },
        node::Node::Yaml(node) => mdast::Node::Yaml {
            value: node.value,
            position: node.position,
        },
        node::Node::Toml(node) => mdast::Node::Toml {
            value: node.value,
            position: node.position,
        },
        node::Node::MdxJsEsm(node) => mdast::Node::MdxjsEsm {
            value: node.value.into(),
            position: node.position,
        },
        node::Node::MdxFlowExpression(node) => mdast::Node::MdxFlowExpression {
            value: node.value.into(),
            position: node.position,
        },
        node::Node::MdxTextExpression(node) => mdast::Node::MdxTextExpression {
            value: node.value.into(),
            position: node.position,
        },
        node::Node::MdxJsxTextElement(node) => mdast::Node::MdxJsxTextElement {
            name: node.name.map(Into::into),
            attributes: attributes(node.attributes),
            children: children(node.children, source),
            position: node.position,
        },
        #[cfg(feature = "wikilink")]
        node::Node::WikiLink(node) => mdast::Node::WikiLink {
            target: node.target,
            text: node.text,
            position: node.position,
        },
        #[cfg(feature = "embed")]
        node::Node::Embed(node) => mdast::Node::Embed {
            target: node.target,
            display: node.display,
            position: node.position,
        },
        // Block containers, which `flow` builds from the block tree, and nodes the parser does not make.
        node => mdast::Node::Text {
            position: node.position(),
            value: node.value(),
        },
    }
}
