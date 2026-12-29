//! GFM tables.

use super::line::Line;
use super::tree::{InlineSource, TableItem};
use crate::node::{Point, Position, TableAlignKind};

/// One cell of a row, as byte offsets within the line.
struct Cell<'a> {
    /// Start of the cell, at its leading pipe when it has one.
    start: usize,
    end: usize,
    content: &'a str,
    content_offset: usize,
}

/// Splits a row into cells on unescaped pipes. Leading and trailing pipes do not make cells.
fn split_row<'a>(line: &Line<'a>) -> impl Iterator<Item = Cell<'a>> {
    let text = line.text;
    let indent = line.ws();
    let end = text.trim_end_matches([' ', '\t']).len().max(indent);
    let leading = next_pipe(text.as_bytes(), indent, end) == Some(indent);

    let mut from = if leading { indent + 1 } else { indent };
    let mut first = true;
    let mut done = false;
    std::iter::from_fn(move || {
        if done {
            return None;
        }
        let pipe = next_pipe(text.as_bytes(), from, end);
        let to = pipe.unwrap_or(end);
        // A pipe that ends the row is the trailing one.
        done = pipe.is_none_or(|pipe| pipe + 1 == end);

        let raw = &text[from..to];
        let cell = Cell {
            // The first cell starts at the start of the line, later ones at their leading pipe.
            start: if first { 0 } else { from - 1 },
            // The last cell takes the whitespace at the end of the line along.
            end: if done { text.len() } else { to },
            content: raw.trim_matches([' ', '\t']),
            content_offset: from + (raw.len() - raw.trim_start_matches([' ', '\t']).len()),
        };
        first = false;
        from = to + 1;
        Some(cell)
    })
}

/// The offset of the first unescaped pipe in `bytes[from..end]`.
fn next_pipe(bytes: &[u8], mut from: usize, end: usize) -> Option<usize> {
    while from < end {
        match bytes[from] {
            b'\\' => from += 1,
            b'|' => return Some(from),
            _ => {}
        }
        from += 1;
    }
    None
}

/// Parses a delimiter cell such as `:-:` into its alignment.
fn align(content: &str) -> Option<TableAlignKind> {
    let left = content.starts_with(':');
    let right = content.len() > 1 && content.ends_with(':');
    let dashes = &content[usize::from(left)..content.len() - usize::from(right)];
    if dashes.is_empty() || !dashes.bytes().all(|b| b == b'-') {
        return None;
    }
    Some(match (left, right) {
        (true, true) => TableAlignKind::Center,
        (true, false) => TableAlignKind::Left,
        (false, true) => TableAlignKind::Right,
        (false, false) => TableAlignKind::None,
    })
}

/// The cells of `line` as the header row of a table.
fn header_cells<'a>(line: &Line<'a>) -> Option<impl Iterator<Item = Cell<'a>>> {
    // A lone pipe is both the leading and the trailing one of a row, which then has no cells.
    (line.text[line.ws()..].trim_end_matches([' ', '\t']) != "|").then(|| split_row(line))
}

/// The number of cells of `line` when a delimiter row with as many cells can make it a header.
pub(super) fn header_width(line: &Line<'_>) -> Option<usize> {
    if !line.flavor().has_gfm() {
        return None;
    }
    header_cells(line).map(Iterator::count)
}

/// The alignments of a table that starts with `lines[start]` as its header, if it is one.
fn header<'a>(lines: &[Line<'a>], start: usize, starts_block: fn(&Line<'_>) -> bool) -> Option<Vec<TableAlignKind>> {
    let head = &lines[start];
    if !head.flavor().has_gfm() {
        return None;
    }
    let delimiter = lines.get(start + 1)?;
    // The delimiter row cannot start another block, such as a list item.
    if head.indent().columns >= head.code_indent()
        || delimiter.indent().columns >= delimiter.code_indent()
        || delimiter.lazy
        || starts_block(delimiter)
    {
        return None;
    }
    let text = delimiter.text[delimiter.ws()..].trim_end_matches([' ', '\t']);
    // Without a pipe, a colon tells the delimiter row from the underline of a heading.
    if !text.contains(['|', ':'])
        || !text.contains('-')
        || !text.bytes().all(|b| matches!(b, b'|' | b':' | b'-' | b' ' | b'\t'))
    {
        return None;
    }

    let width = header_cells(head)?.count();
    let aligns = split_row(delimiter)
        .map(|cell| align(cell.content))
        .collect::<Option<Vec<_>>>()?;
    (width == aligns.len()).then_some(aligns)
}

/// Whether a table starts at `lines[start]`.
pub(super) fn starts_at(lines: &[Line<'_>], start: usize, starts_block: fn(&Line<'_>) -> bool) -> bool {
    header(lines, start, starts_block).is_some()
}

fn cell_item(line: &Line<'_>, row: usize, column: usize, cell: &Cell<'_>) -> TableItem {
    let source = (!cell.content.is_empty()).then(|| {
        let mut source = InlineSource::new(std::iter::once((cell.content, "", line.point(cell.content_offset))));
        source.table = true;
        source
    });
    TableItem::Cell {
        row,
        column,
        position: Position {
            start: line.point(cell.start),
            end: line.point(cell.end),
        },
        source,
    }
}

/// Parses a table starting at `lines[start]`, returning its nodes and the index after it.
/// `starts_block` tells which lines cannot be the delimiter row, `ends_row` which lines end the table
/// besides blank lines.
pub(super) fn parse(
    lines: &[Line<'_>],
    start: usize,
    starts_block: fn(&Line<'_>) -> bool,
    ends_row: fn(&Line<'_>) -> bool,
) -> Option<(Vec<TableItem>, usize)> {
    let aligns = header(lines, start, starts_block)?;

    let mut items = Vec::new();
    for (column, cell) in split_row(&lines[start]).enumerate() {
        items.push(cell_item(&lines[start], 0, column, &cell));
    }
    let delimiter_line = lines[start + 1].number;
    items.push(TableItem::Align {
        align: aligns,
        position: Position {
            start: Point {
                line: delimiter_line,
                column: 1,
            },
            end: Point {
                line: delimiter_line,
                column: 1,
            },
        },
    });

    let mut index = start + 2;
    let mut row = 1;
    while let Some(line) = lines.get(index) {
        if line.is_blank() || line.indent().columns >= line.code_indent() || ends_row(line) {
            break;
        }
        for (column, cell) in split_row(line).enumerate() {
            items.push(cell_item(line, row, column, &cell));
        }
        row += 1;
        index += 1;
    }

    Some((items, index))
}

/// The number of cells of `line` when it is a delimiter row such as `|:-|-:|`.
pub(super) fn delimiter_cells(line: &Line<'_>) -> Option<usize> {
    let text = line.text[line.ws()..].trim_end_matches([' ', '\t']);
    // Without a pipe, a colon tells the delimiter row from the underline of a heading.
    if !text.contains(['|', ':'])
        || !text.contains('-')
        || !text.bytes().all(|b| matches!(b, b'|' | b':' | b'-' | b' ' | b'\t'))
    {
        return None;
    }
    split_row(line).try_fold(0, |count, cell| align(cell.content).map(|_| count + 1))
}
