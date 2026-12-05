use crate::node::{ColorTheme, Node, RenderOptions, TableAlign, TableAlignKind, TableCell, render_cell_values};
use unicode_width::UnicodeWidthStr;

/// Columns past this index get no entry in the width table, so a bogus index cannot force a huge allocation.
const MAX_LAYOUT_COLUMNS: usize = 65_536;

/// Per-column widths and alignment of a single contiguous table, computed by
/// scanning ahead over its `TableCell`/`TableAlign` nodes before the first
/// row is emitted, so every row (including the header) pads to the same
/// column widths.
pub(super) struct TableLayout {
    widths: Vec<usize>,
    align: Vec<TableAlignKind>,
    /// Number of cells in the header row, which the delimiter row has to match.
    header_columns: usize,
    /// Plain (color-free) display width of every cell, keyed by `(row, column)`,
    /// computed once during the scan so the main render pass never has to
    /// re-render a cell just to measure it.
    cell_widths: rustc_hash::FxHashMap<(usize, usize), usize>,
    /// Index (exclusive) of the node following this table's last node.
    pub(super) end: usize,
}

impl TableLayout {
    pub(super) fn compute(nodes: &[Node], options: &RenderOptions, start: usize) -> Self {
        let mut widths: Vec<usize> = Vec::new();
        let mut align: Vec<TableAlignKind> = Vec::new();
        let mut cell_widths = rustc_hash::FxHashMap::default();
        let mut header_columns = 0;
        let mut i = start;

        while let Some(node) = nodes.get(i) {
            match node {
                Node::TableCell(TableCell {
                    row, column, values, ..
                }) => {
                    let (row, column) = (*row as usize, *column as usize);
                    // row 0 after an align row means an adjacent next table, not a continuation.
                    if row == 0 && column == 0 && !align.is_empty() {
                        break;
                    }
                    if row == 0 {
                        header_columns = header_columns.max(column.saturating_add(1));
                    }
                    let width = if options.table_padding {
                        cell_display_width(values, options)
                    } else {
                        0
                    };
                    cell_widths.insert((row, column), width);
                    if column < MAX_LAYOUT_COLUMNS {
                        if column >= widths.len() {
                            widths.resize(column + 1, 0);
                        }
                        widths[column] = widths[column].max(width);
                    }
                    i += 1;
                }
                Node::TableAlign(TableAlign { align: a, .. }) => {
                    align = a.clone();
                    i += 1;
                }
                _ => break,
            }
        }

        if widths.len() < align.len() {
            widths.resize(align.len(), 0);
        }

        for (idx, width) in widths.iter_mut().enumerate() {
            let a = align.get(idx).unwrap_or(&TableAlignKind::None);
            *width = if options.table_padding {
                (*width).max(column_min_width(a))
            } else {
                COMPACT_DELIMITER_WIDTH
            };
        }

        Self {
            widths,
            align,
            header_columns,
            cell_widths,
            end: i,
        }
    }

    pub(super) fn align_for(&self, column: usize) -> TableAlignKind {
        self.align.get(column).cloned().unwrap_or(TableAlignKind::None)
    }

    pub(super) fn width_for(&self, column: usize) -> usize {
        self.widths
            .get(column)
            .copied()
            .unwrap_or(column_min_width(&self.align_for(column)))
    }

    /// Plain display width of the cell at `(row, column)`, precomputed during `compute`.
    pub(super) fn plain_width_at(&self, row: usize, column: usize) -> usize {
        self.cell_widths.get(&(row, column)).copied().unwrap_or(0)
    }

    pub(super) fn render_separator(&self) -> String {
        // The delimiter row has as many columns as the header, whatever a body row has more.
        let columns = if self.header_columns == 0 {
            self.widths.len()
        } else {
            self.header_columns
        };
        let segments = self
            .widths
            .iter()
            .take(columns)
            .enumerate()
            .map(|(idx, &width)| {
                let align = self.align_for(idx);
                match align {
                    TableAlignKind::None => "-".repeat(width),
                    TableAlignKind::Left => format!(":{}", "-".repeat(width - 1)),
                    TableAlignKind::Right => format!("{}:", "-".repeat(width - 1)),
                    TableAlignKind::Center => format!(":{}:", "-".repeat(width - 2)),
                }
            })
            .collect::<Vec<_>>()
            .join(" | ");

        format!("| {} |", segments)
    }
}

/// Delimiter width of every column when cells are not padded (`---`, `:--`, `--:`, `:-:`).
const COMPACT_DELIMITER_WIDTH: usize = 3;

/// Minimum width a column must have to render a valid alignment marker
/// (e.g. `:-:` needs at least 3 characters for the two colons and a dash).
fn column_min_width(align: &TableAlignKind) -> usize {
    match align {
        TableAlignKind::None => 1,
        TableAlignKind::Left | TableAlignKind::Right => 2,
        TableAlignKind::Center => 3,
    }
}

/// Display width (in terminal columns) of a table cell's plain-rendered
/// content, ignoring any ANSI color codes so padding stays correct with
/// `--color` output.
fn cell_display_width(values: &[Node], options: &RenderOptions) -> usize {
    UnicodeWidthStr::width(render_cell_values(values, options, &ColorTheme::PLAIN).as_str())
}

/// Writes an already-rendered (possibly colored) cell value padded to `width` columns.
///
/// `plain_width` is the color-free display width. Writing directly into the document output
/// avoids a short-lived allocation for every rendered table cell.
pub(super) fn write_padded_cell(
    output: &mut String,
    content: &str,
    plain_width: usize,
    width: usize,
    align: &TableAlignKind,
) {
    let pad = width.saturating_sub(plain_width);

    match align {
        TableAlignKind::Right => {
            for _ in 0..pad {
                output.push(' ');
            }
            output.push_str(content);
        }
        TableAlignKind::Center => {
            let left = pad / 2;
            let right = pad - left;
            for _ in 0..left {
                output.push(' ');
            }
            output.push_str(content);
            for _ in 0..right {
                output.push(' ');
            }
        }
        TableAlignKind::Left | TableAlignKind::None => {
            output.push_str(content);
            for _ in 0..pad {
                output.push(' ');
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_huge_column_index_does_not_overflow_or_allocate() {
        let nodes = vec![Node::TableCell(TableCell {
            row: 0,
            column: u32::MAX,
            values: vec![],
            position: None,
        })];
        let layout = TableLayout::compute(&nodes, &RenderOptions::default(), 0);
        assert!(layout.widths.len() <= MAX_LAYOUT_COLUMNS);
        assert_eq!(layout.end, 1);
    }
}
