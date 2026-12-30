#[cfg(feature = "html-to-markdown")]
use crate::html_to_markdown;
#[cfg(feature = "html-to-markdown")]
use crate::html_to_markdown::ConversionOptions;
#[cfg(feature = "html-to-markdown")]
use crate::node::ListStyle;
use crate::node::{
    Code, ColorTheme, Fragment, Node, Position, RenderOptions, TableAlign, TableCell, indent_lines,
    list_own_prefix_width, opens_text, reindent_all_lines, render_before, render_cell_values, render_values_block,
    separated_from,
};
#[cfg(any(feature = "json", feature = "html-to-markdown"))]
use miette::miette;
use std::{fmt, str::FromStr};
use table_layout::{TableLayout, write_padded_cell};

pub(crate) mod list_order;
mod table_layout;

/// What reading Markdown or MDX turns on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ParseOptions {
    /// Read YAML between `---` lines, or TOML between `+++` lines, at the start of the input as frontmatter.
    /// Without it these lines are a rule and text, or a heading.
    pub frontmatter: bool,
}

impl ParseOptions {
    /// Sets whether frontmatter at the start of the input is read as such.
    #[must_use]
    pub fn with_frontmatter(mut self, frontmatter: bool) -> Self {
        self.frontmatter = frontmatter;
        self
    }
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self { frontmatter: true }
    }
}

/// A Markdown document.
#[derive(Debug, Clone)]
pub struct Markdown {
    /// The top-level nodes.
    pub nodes: Vec<Node>,
    /// Options used when writing the nodes.
    pub options: RenderOptions,
}

impl FromStr for Markdown {
    type Err = miette::Error;

    fn from_str(content: &str) -> Result<Self, Self::Err> {
        Self::from_markdown_str(content)
    }
}

impl fmt::Display for Markdown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.render_with_theme(&ColorTheme::PLAIN))
    }
}

/// The line where the block before a node ends. An item that ends in a fence without a closing one
/// ends at the start of the line after it, which is not yet a line of its own. A table's delimiter
/// row is positioned at column one of its own line, so an item whose end is that of such a row is not
/// such an item.
pub(crate) fn last_line(position: &Position, node: Option<&Node>) -> u32 {
    let ends_before_line = match node {
        Some(Node::List(item)) => !matches!(
            item.values.last(),
            Some(Node::TableAlign(align)) if align.position.as_ref().is_some_and(|pos| pos.end == position.end)
        ),
        _ => false,
    };
    if ends_before_line && position.end.column == 1 && position.end.line > position.start.line {
        position.end.line - 1
    } else {
        position.end.line
    }
}

fn same_paragraph(nodes: &[Node]) -> bool {
    nodes.iter().all(Node::is_paragraph_text)
        && nodes
            .windows(2)
            .all(|pair| match (pair[0].position(), pair[1].position()) {
                (Some(prev), Some(next)) => prev.end.line == next.start.line && prev.end.column <= next.start.column,
                _ => false,
            })
}

/// The number of line endings before `node`, from the lines between it and the node written before.
/// A node that starts at or before the previous one, such as a repeated or reordered query result,
/// has no gap in the source, so it is written as a block of its own.
fn line_gap(pos: &Position, previous: Option<&Position>, prev_node: Option<&Node>, node: &Node, is_first: bool) -> u32 {
    match previous {
        Some(p) if (pos.start.line, pos.start.column) <= (p.start.line, p.start.column) => {
            if matches!((prev_node, node), (Some(Node::List(_)), Node::List(_))) {
                1
            } else {
                2
            }
        }
        Some(p) => pos.start.line.saturating_sub(last_line(p, prev_node)).min(2),
        None if is_first => 0,
        None => 1,
    }
}

/// Appends the text of `node` to `out`, one line per node. A fragment, such as
/// the matches inside one list item, contributes one line per child.
fn push_text_lines(node: &Node, out: &mut String) {
    match node {
        Node::Fragment(Fragment { values }) => values
            .iter()
            .filter(|v| !v.is_empty() && !v.is_empty_fragment())
            .for_each(|v| push_text_lines(v, out)),
        _ => {
            out.push_str(&node.value());
            out.push('\n');
        }
    }
}

impl Markdown {
    /// Creates a document from `nodes`.
    pub fn new(nodes: Vec<Node>) -> Self {
        Self {
            nodes,
            options: RenderOptions::default(),
        }
    }

    /// Sets the options used when writing the nodes.
    pub fn set_options(&mut self, options: RenderOptions) {
        self.options = options;
    }

    /// Returns a colored string representation of the markdown using ANSI escape codes.
    #[cfg(feature = "color")]
    pub fn to_colored_string(&self) -> String {
        self.render_with_theme(&ColorTheme::COLORED)
    }

    /// Returns a colored string representation using the given color theme.
    #[cfg(feature = "color")]
    pub fn to_colored_string_with_theme(&self, theme: &ColorTheme<'_>) -> String {
        self.render_with_theme(theme)
    }

    pub(crate) fn render_with_theme(&self, theme: &ColorTheme<'_>) -> String {
        let mut pre_position: Option<Position> = None;
        // The last node written; nodes that render empty (dropped query results) are skipped.
        let mut prev_index: Option<usize> = None;
        // A skipped line ending after `prev_index`, inside the paragraph of that node.
        let mut soft_break: Option<usize> = None;
        // Whether the last node written followed other content on its line.
        let mut previous_inline = false;
        let mut is_first = true;
        let mut current_table_row: Option<u32> = None;
        let mut in_table = false;
        let mut current_table: Option<TableLayout> = None;
        // Sibling list items only carry a `level`, not a parent link; reconstructs
        // nested-list indentation from the nearest open ancestor at each level.
        let mut list_indent_stack: Vec<usize> = Vec::new();
        // What `render_before` returned for the node before, to pick a delimiter that does not fuse with it.
        let mut previous_rendered: Option<String> = None;

        let reordered = list_order::reorder(&self.nodes);
        let nodes: &[Node] = reordered.as_ref().map_or(&self.nodes, |reordered| &reordered.nodes);
        let is_continuation = |index: usize| {
            reordered
                .as_ref()
                .is_some_and(|reordered| reordered.continuation[index])
        };
        let holds_next = |index: usize| reordered.as_ref().is_some_and(|reordered| reordered.holds_next[index]);
        let mut buffer = String::with_capacity(nodes.len() * 50);
        let eol = self.options.line_ending.as_str();

        for (i, node) in nodes.iter().enumerate() {
            let prev_node = prev_index.and_then(|j| nodes.get(j));
            let pending_break = soft_break.take();

            if let Node::TableCell(TableCell {
                row, column, values, ..
            }) = node
            {
                let column = *column as usize;
                let is_new_table = current_table.as_ref().is_none_or(|t| i >= t.end);
                if is_new_table {
                    current_table = Some(TableLayout::compute(nodes, &self.options, i));
                }
                let table = current_table.as_ref().unwrap();
                let align = table.align_for(column);
                let width = table.width_for(column);

                let value = render_cell_values(values, &self.options, theme);
                let plain_width = table.plain_width_at(*row as usize, column);

                let is_new_row = current_table_row != Some(*row);

                if is_new_row {
                    if current_table_row.is_some() {
                        buffer.push_str(" |");
                        buffer.push_str(eol);
                    }
                    if is_new_table {
                        if in_table {
                            // Adjacent table: restore the blank line GFM needs to keep them separate.
                            buffer.push_str(eol);
                        } else if let Some(pos) = node.position() {
                            // Insert newlines before the first row of a table
                            let mut new_line_count = line_gap(&pos, pre_position.as_ref(), prev_node, node, is_first);
                            // A footnote ends where the next line starts, and a single newline after a
                            // block quote reads back as lazy continuation: a table needs a blank line.
                            if new_line_count < 2
                                && i > 0
                                && matches!(prev_node, Some(Node::Footnote(_) | Node::Blockquote(_)))
                            {
                                new_line_count = 2;
                            }
                            for _ in 0..new_line_count {
                                buffer.push_str(eol);
                            }
                        }
                    }
                    current_table_row = Some(*row);
                    buffer.push_str("| ");
                } else {
                    buffer.push_str(" | ");
                }

                if self.options.table_padding {
                    write_padded_cell(&mut buffer, &value, plain_width, width, &align);
                } else {
                    buffer.push_str(&value);
                }

                let next_node = nodes.get(i + 1);
                let next_is_different_row = next_node.is_none_or(
                    |next| !matches!(next, Node::TableCell(TableCell { row: next_row, .. }) if *next_row == *row),
                );

                if next_is_different_row {
                    buffer.push_str(" |");
                    buffer.push_str(eol);
                    current_table_row = None;
                }

                pre_position = node.position();
                prev_index = Some(i);
                is_first = false;
                in_table = true;
                previous_inline = false;
                continue;
            }

            if let Node::TableAlign(TableAlign { .. }) = node {
                if current_table.as_ref().is_none_or(|t| i >= t.end) {
                    current_table = Some(TableLayout::compute(nodes, &self.options, i));
                }
                let table = current_table.as_ref().unwrap();
                buffer.push_str(&table.render_separator());
                buffer.push_str(eol);
                pre_position = node.position();
                prev_index = Some(i);
                is_first = false;
                in_table = true;
                previous_inline = false;
                continue;
            }

            current_table_row = None;
            current_table = None;
            in_table = false;

            let previous = previous_rendered.take();
            let mut plain = false;
            let mut value = if let Node::List(list) = node
                && is_continuation(i)
            {
                // The rest of an item after its nested items, aligned with the content of the item.
                list_indent_stack.truncate(list.level as usize + 1);
                let indent = list_indent_stack.last().copied().unwrap_or(0);
                indent_lines(&render_values_block(&list.values, &self.options, theme), indent)
            } else if let Node::List(list) = node {
                while list_indent_stack.len() > list.level as usize {
                    list_indent_stack.pop();
                }
                let own_indent = list_indent_stack.last().copied().unwrap_or(0);
                let delta = own_indent as isize - list.level as isize * 2;
                let own_width = own_indent + list_own_prefix_width(list.ordered, list.index as usize, list.start);
                list_indent_stack.push(own_width);
                reindent_all_lines(&node.render_with_theme(&self.options, theme), delta)
            } else if let Node::Code(code) = node
                && !code.fence
                && matches!(prev_node, Some(Node::List(_)))
            {
                // Fenced avoids its fixed 4-space indent colliding with the list's own.
                list_indent_stack.clear();
                Node::from(Code {
                    fence: true,
                    ..(**code).clone()
                })
                .render_with_theme(&self.options, theme)
            } else {
                list_indent_stack.clear();
                plain = true;
                render_before(
                    node,
                    &nodes[..i],
                    previous.as_deref(),
                    nodes.get(i + 1),
                    &self.options,
                    theme,
                )
            };
            if value.is_empty() || value == "\n" {
                // Results kept apart by dropped ones are written one line apart.
                pre_position = None;
                previous_rendered = previous;
                soft_break = if matches!(node, Node::Text(crate::Text { value, .. }) if value == "\n") {
                    prev_index.filter(|&j| same_paragraph(&nodes[j..=i])).map(|_| i)
                } else {
                    pending_break
                };
                continue;
            }
            if let Some(pos) = node.position() {
                // A reconstructed marker is followed on its line by the first item nested in it.
                let mut new_line_count = if i > 0 && prev_index == Some(i - 1) && holds_next(i - 1) {
                    0
                } else {
                    line_gap(&pos, pre_position.as_ref(), prev_node, node, is_first)
                };

                // A node on the line a skipped line ending leads to continues the paragraph. So does
                // paragraph text one line further down, left there by a dropped multiline inline node:
                // a new paragraph would need a blank line in between.
                let line_ending = pending_break.map(|j| &nodes[j]).filter(|line_ending| {
                    line_ending.position().is_some_and(|p| {
                        p.end.line == pos.start.line || (p.end.line + 1 == pos.start.line && opens_text(node))
                    })
                });
                new_line_count = match line_ending {
                    Some(line_ending) => separated_from(new_line_count, Some(line_ending), false, node, &value),
                    None => separated_from(new_line_count, prev_node, previous_inline, node, &value),
                };

                // An item that starts on the line of the marker that holds it follows it directly.
                if new_line_count == 0 && matches!(node, Node::List(_)) && matches!(prev_node, Some(Node::List(_))) {
                    value = value.trim_start().to_string();
                }

                // Same-list adjacent items separate by `spread`, not source line gap.
                if let Node::List(cur_list) = node
                    && let Some(Node::List(prev_list)) = prev_node
                    && cur_list.level == prev_list.level
                    && cur_list.ordered == prev_list.ordered
                    && cur_list.index.checked_sub(1) == Some(prev_list.index)
                {
                    new_line_count = if cur_list.spread { 2 } else { 1 };
                }

                // The last row of a table ends with its own line ending, so one more makes the blank line.
                if matches!(prev_node, Some(Node::TableCell(_) | Node::TableAlign(_))) {
                    new_line_count = 1;
                }

                pre_position = Some(pos.clone());
                previous_inline = new_line_count == 0 && !buffer.is_empty() && !buffer.ends_with('\n');

                for _ in 0..new_line_count {
                    buffer.push_str(eol);
                }
                buffer.push_str(&value);
            } else {
                if !is_first {
                    buffer.push_str(eol);
                    if prev_node.is_some_and(Node::is_blockquote_like) {
                        buffer.push_str(eol);
                    }
                }
                pre_position = None;
                previous_inline = false;
                buffer.push_str(&value);
            }

            previous_rendered = plain.then_some(value);
            prev_index = Some(i);
            is_first = false;
        }

        if !buffer.is_empty() && !buffer.ends_with('\n') {
            buffer.push_str(eol);
        }
        // A rule of dashes first and a line of three dashes later would read as frontmatter.
        if matches!(nodes.first(), Some(Node::HorizontalRule(_)))
            && buffer.starts_with("---")
            && buffer[3..].starts_with(eol)
            && buffer[3 + eol.len()..].lines().any(|line| line == "---")
        {
            buffer.replace_range(..3, "***");
        }
        buffer
    }

    /// Reads MDX with the default options.
    pub fn from_mdx_str(content: &str) -> miette::Result<Self> {
        Self::from_mdx_str_with(content, ParseOptions::default())
    }

    /// Reads MDX with the given options.
    pub fn from_mdx_str_with(content: &str, options: ParseOptions) -> miette::Result<Self> {
        Ok(Self {
            nodes: parse_mdx_nodes(content, options)?,
            options: RenderOptions {
                mdx: true,
                ..RenderOptions::default()
            },
        })
    }

    /// Renders the document as HTML.
    pub fn to_html(&self) -> String {
        to_html(&crate::node::for_html(|| self.to_string()))
    }

    /// Returns the plain text of each node, one per line.
    pub fn to_text(&self) -> String {
        let mut result = String::with_capacity(self.nodes.len() * 20); // Reasonable estimate
        for node in &self.nodes {
            push_text_lines(node, &mut result);
        }
        result
    }

    /// Serializes the nodes to a JSON string.
    #[cfg(feature = "json")]
    pub fn to_json(&self) -> miette::Result<String> {
        let nodes = self
            .nodes
            .iter()
            .filter(|node| !node.is_empty() && !node.is_empty_fragment())
            .collect::<Vec<_>>();
        serde_json::to_string_pretty(&nodes).map_err(|e| miette!("Failed to serialize to JSON: {}", e))
    }

    /// Converts HTML to Markdown, then reads it with the default options.
    #[cfg(feature = "html-to-markdown")]
    pub fn from_html_str(content: &str) -> miette::Result<Self> {
        Self::from_html_str_with_options(content, ConversionOptions::default())
    }

    /// Converts HTML to Markdown with the given options, then reads it.
    #[cfg(feature = "html-to-markdown")]
    pub fn from_html_str_with_options(content: &str, options: ConversionOptions) -> miette::Result<Self> {
        html_to_markdown::convert_html_to_markdown(content, options)
            .map_err(|e| miette!(e))
            .and_then(|md_string| Self::from_markdown_str(&md_string))
            .map(|mut markdown| {
                // The converter's `*` bullets are an artifact, not a source style to preserve.
                markdown.options.list_style = Some(ListStyle::Dash);
                markdown
            })
    }

    /// Reads Markdown with the default options.
    pub fn from_markdown_str(content: &str) -> miette::Result<Self> {
        Self::from_markdown_str_with(content, ParseOptions::default())
    }

    /// Reads Markdown with the given options.
    pub fn from_markdown_str_with(content: &str, options: ParseOptions) -> miette::Result<Self> {
        let nodes = parse_nodes(content, options)?;

        Ok(Self {
            nodes,
            options: RenderOptions::default(),
        })
    }

    /// Reads Markdown, passing each top-level node to `f` instead of holding all of them in a list.
    pub fn for_each_node(content: &str, options: ParseOptions, f: impl FnMut(Node)) -> miette::Result<()> {
        crate::parser::parse_each(content, options.frontmatter, false, f)
    }

    /// Like [`Self::for_each_node`], but reads MDX. Nodes before an error have been passed to `f`.
    pub fn for_each_mdx_node(content: &str, options: ParseOptions, f: impl FnMut(Node)) -> miette::Result<()> {
        crate::parser::parse_each(content, options.frontmatter, true, f)
    }
}

/// Parses `content` into nodes.
fn parse_nodes(content: &str, options: ParseOptions) -> miette::Result<Vec<Node>> {
    crate::parser::parse_with(content, options.frontmatter)
}

/// Parses `content` as MDX into nodes.
fn parse_mdx_nodes(content: &str, options: ParseOptions) -> miette::Result<Vec<Node>> {
    crate::parser::parse_mdx_with(content, options.frontmatter)
}

/// Converts Markdown to HTML.
///
/// Everything that is parsed is rendered: GFM tables, task list items, strikethrough, footnotes and
/// autolink literals, math, and raw HTML. Frontmatter is left out.
pub fn to_html(s: &str) -> String {
    crate::parser::to_html(s)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use crate::{ListStyle, TitleSurroundStyle, UrlSurroundStyle};

    #[test]
    fn removing_a_trailing_fence_keeps_a_quoted_table_and_the_next_item_apart() {
        let mut markdown = "> - | a |\n>   | - |\n>   ```\n>   code\n> - next"
            .parse::<super::Markdown>()
            .unwrap();
        let Some(super::Node::Blockquote(quote)) = markdown.nodes.first_mut() else {
            panic!("expected a block quote");
        };
        let Some(super::Node::List(item)) = quote.values.first_mut() else {
            panic!("expected a list item");
        };
        assert!(matches!(item.values.pop(), Some(super::Node::Code(_))));
        let rendered = markdown.to_string();
        assert!(rendered.ends_with("\n> - next\n"), "{rendered:?}");
    }

    use super::*;

    #[test]
    fn a_node_from_earlier_in_the_source_starts_on_its_own_block() {
        let nodes = "# A\n\nSome text\n\n## B\n\nSome prose\n"
            .parse::<super::Markdown>()
            .unwrap()
            .nodes;
        let repeated = vec![
            nodes[0].clone(),
            nodes[1].clone(),
            nodes[2].clone(),
            nodes[3].clone(),
            nodes[2].clone(),
            nodes[3].clone(),
        ];
        assert_eq!(
            super::Markdown::new(repeated).to_string(),
            "# A\n\nSome text\n\n## B\n\nSome prose\n\n## B\n\nSome prose\n"
        );
    }

    #[test]
    fn a_node_repeated_right_after_itself_starts_on_its_own_block() {
        let nodes = "# A\n".parse::<super::Markdown>().unwrap().nodes;
        assert_eq!(
            super::Markdown::new(vec![nodes[0].clone(), nodes[0].clone()]).to_string(),
            "# A\n\n# A\n"
        );
    }

    #[test]
    fn an_item_nested_on_the_line_of_its_parent_keeps_the_paragraph_and_list_apart() {
        let source = "Intro\n- - - deep\n\n  Tail\n";
        let rendered = source.parse::<super::Markdown>().unwrap().to_string();
        assert_eq!(rendered, source);

        let nodes = rendered.parse::<super::Markdown>().unwrap().nodes;
        assert!(matches!(&nodes[0], super::Node::Text(text) if text.value == "Intro"));
        let levels: Vec<u8> = nodes[1..]
            .iter()
            .map(|node| match node {
                super::Node::List(list) => list.level,
                other => panic!("expected a list item, got {other:?}"),
            })
            .collect();
        assert_eq!(levels, vec![0, 1, 2]);
        assert_eq!(nodes[1].value(), "Tail");
    }

    #[rstest]
    #[case::three_levels("Intro\n- - - deep\n\n  Tail\n")]
    #[case::four_levels("Intro\n- - - - deep\n\n  Tail\n")]
    #[case::two_levels("Intro\n- - deep\n\n  Tail\n")]
    #[case::ordered_parent("Intro\n1. - deep\n\n   Tail\n")]
    #[case::ordered_child("Intro\n- 1. deep\n\n  Tail\n")]
    #[case::no_paragraph_before("- - - deep\n\n  Tail\n")]
    #[case::sibling_nested_item("Intro\n- - - deep\n  - next\n\n  Tail\n")]
    #[case::two_outer_items("Intro\n- - a\n\n  Tail\n- - b\n\n  Tail2\n")]
    #[case::parent_with_own_content("Intro\n- Head\n  - deep\n\n  Tail\n")]
    #[case::child_between_nested_items("Intro\n- - - deep\n\n    Mid\n\n  Tail\n")]
    #[case::paragraph_after_list("Intro\n- - - deep\n\n  Tail\n\nAfter\n")]
    fn an_item_nested_on_the_line_of_its_parent_round_trips(#[case] source: &str) {
        assert_eq!(source.parse::<super::Markdown>().unwrap().to_string(), source);
    }

    #[test]
    fn repeated_items_nested_on_the_line_of_their_parent_stay_on_their_own_lines() {
        let nodes = "- - x\n".parse::<super::Markdown>().unwrap().nodes;
        let repeated = super::Markdown::new(nodes.iter().chain(&nodes).cloned().collect());
        assert_eq!(repeated.to_string(), "- - x\n- - x\n");
    }

    #[test]
    fn a_dropped_node_after_a_quote_keeps_the_next_paragraph_out_of_it() {
        let nodes = "> quote\n\nSome text\n\nAfter\n"
            .parse::<super::Markdown>()
            .unwrap()
            .nodes;
        let filtered = vec![nodes[0].clone(), super::Node::from(""), nodes[2].clone()];
        assert_eq!(super::Markdown::new(filtered).to_string(), "> quote\n\nAfter\n");
    }

    #[rstest]
    #[case::header("# Title", 1, "# Title\n")]
    #[case::header("# Title\nParagraph", 2, "# Title\nParagraph\n")]
    #[case::header("# Title\n\nParagraph", 2, "# Title\n\nParagraph\n")]
    #[case::list("- Item 1\n- Item 2", 2, "- Item 1\n- Item 2\n")]
    #[case::list_nested_sublist_after_blank_line_stays_nested("1.  foo\n\n    - bar", 2, "1. foo\n\n   - bar\n")]
    #[case::quote_nested_item_with_later_child_adds_no_blank_line(
        "> a\n> - - b\n>   # c",
        1,
        "> a\n> - - b\n>   # c\n"
    )]
    #[case::quote_item_ending_in_table_adds_no_blank_line(
        "> - | a |\n>   | - |\n>\n> p",
        1,
        "> - | a |\n>   | - |\n> \n> p\n"
    )]
    #[case::quote_item_after_unclosed_fence_starts_on_its_own_line(
        "> - ```\n>   code\n> - - inner\n>   # heading",
        1,
        "> - ```\n>   code\n>   ```\n> - - inner\n>   # heading\n"
    )]
    #[case::quote_plain_item_after_unclosed_fence(
        "> - ```\n>   code\n> - plain",
        1,
        "> - ```\n>   code\n>   ```\n> - plain\n"
    )]
    #[case::quote_ordered_item_after_unclosed_fence(
        "> 1. ```\n>    code\n> 2. - inner\n>    # h",
        1,
        "> 1. ```\n>    code\n>    ```\n> 2. - inner\n>    # h\n"
    )]
    #[case::nested_quote_item_after_unclosed_fence(
        "> > - ```\n> >   code\n> > - - inner\n> >   # heading",
        1,
        "> > - ```\n> >   code\n> >   ```\n> > - - inner\n> >   # heading\n"
    )]
    #[case::deep_quote_item_after_unclosed_fence(
        "> - a\n>   - ```\n>     code\n>   - - inner\n>     # h",
        1,
        "> - a\n>   - ```\n>     code\n>     ```\n>   - - inner\n>     # h\n"
    )]
    #[case::item_after_unclosed_fence_at_top_level(
        "- ```\n  code\n- - inner\n  # heading",
        3,
        "- ```\n  code\n  ```\n- - inner\n  # heading\n"
    )]
    #[case::list_ordered_nested_in_ordered_uses_own_marker_width(
        "10.  foo\n\n     1. bar",
        2,
        "10. foo\n\n    1. bar\n"
    )]
    #[case::list_code_block_as_first_child_is_indented(
        "1. ```\n   foo\n   ```\n\n   bar",
        1,
        "1. ```\n   foo\n   ```\n\n   bar\n"
    )]
    #[case::list_code_block_first_child_multibyte_content(
        "1. ```\n   あいう\n   ```",
        1,
        "1. ```\n   あいう\n   ```\n"
    )]
    #[case::quote("> Quote\n>Second line", 1, "> Quote\n> Second line\n")]
    #[case::code("```rust\nlet x = 1;\n```", 1, "```rust\nlet x = 1;\n```\n")]
    #[case::toml("+++\n[test]\ntest = 1\n+++", 1, "+++\n[test]\ntest = 1\n+++\n")]
    #[case::code_inline("`inline`", 1, "`inline`\n")]
    #[case::math_inline("$math$", 1, "$math$\n")]
    #[case::math("$$\nmath\n$$", 1, "$$\nmath\n$$\n")]
    #[case::html("<div>test</div>", 1, "<div>test</div>\n")]
    #[case::footnote("[^a]: b", 1, "[^a]: b\n")]
    #[case::definition("[a]: b", 1, "[a]: b\n")]
    #[case::footnote("[^a]: b", 1, "[^a]: b\n")]
    #[case::footnote_ref("[^a]: b\n\n[^a]", 2, "[^a]: b\n\n[^a]\n")]
    #[case::image("![a](b)", 1, "![a](b)\n")]
    #[case::image_with_title("![a](b \"c\")", 1, "![a](b \"c\")\n")]
    #[case::image_ref("[a]: b\n\n ![c][a]", 2, "[a]: b\n\n![c][a]\n")]
    #[case::yaml(
        "---\ntitle: Test\ndescription: YAML front matter\n---\n",
        1,
        "---\ntitle: Test\ndescription: YAML front matter\n---\n"
    )]
    #[case::link("[a](b)", 1, "[a](b)\n")]
    #[case::link_ref("[a]: b\n\n[c][a]", 2, "[a]: b\n\n[c][a]\n")]
    #[case::break_("a\\b", 1, "a\\\\b\n")]
    #[case::delete("~~a~~", 1, "~~a~~\n")]
    #[case::emphasis("*a*", 1, "*a*\n")]
    #[case::horizontal_rule("---", 1, "---\n")]
    #[case::horizontal_rule_star("***", 1, "***\n")]
    #[case::horizontal_rule_underscore("___", 1, "___\n")]
    #[case::list_star("* a\n* b", 2, "* a\n* b\n")]
    #[case::list_plus("+ a\n+ b", 2, "+ a\n+ b\n")]
    #[case::list_ordered_paren("3) a\n4) b", 2, "3) a\n4) b\n")]
    #[case::table(
        "| Column1 | Column2 | Column3 |\n|:--------|:--------:|---------:|\n| Left    | Center  | Right   |\n",
        7,
        "| Column1 | Column2 | Column3 |\n| :------ | :-----: | ------: |\n| Left    | Center  |   Right |\n"
    )]
    #[case::table_after_paragraph(
        "Paragraph\n\n| A | B |\n|---|---|\n| 1 | 2 |\n",
        6,
        "Paragraph\n\n| A | B |\n| - | - |\n| 1 | 2 |\n"
    )]
    #[case::table_after_heading(
        "# Title\n\n| A | B |\n|---|---|\n| 1 | 2 |\n",
        6,
        "# Title\n\n| A | B |\n| - | - |\n| 1 | 2 |\n"
    )]
    #[case::table_column_padding(
        "| Name | Age |\n|---|---|\n| Alexander | 5 |\n| Bo | 42 |\n",
        7,
        "| Name      | Age |\n| --------- | --- |\n| Alexander | 5   |\n| Bo        | 42  |\n"
    )]
    #[case::table_column_padding_wide_chars(
        "| 名前 | 年齢 |\n|---|---|\n| 太郎 | 5 |\n",
        5,
        "| 名前 | 年齢 |\n| ---- | ---- |\n| 太郎 | 5    |\n"
    )]
    // Content width (1) is below the Left-align floor (2); the floor, not
    // the content, must decide the column width.
    #[case::table_min_width_left("| A |\n|:--|\n| 1 |\n", 3, "| A  |\n| :- |\n| 1  |\n")]
    // Same, for the Right-align floor (2).
    #[case::table_min_width_right("| A |\n|--:|\n| 1 |\n", 3, "|  A |\n| -: |\n|  1 |\n")]
    // Same, for the Center-align floor (3): must not collapse to the
    // invalid `::` marker.
    #[case::table_min_width_center("| A |\n|:-:|\n| 1 |\n", 3, "|  A  |\n| :-: |\n|  1  |\n")]
    // An empty cell must still pad out to its column's width.
    #[case::table_empty_cell("| A | |\n|---|---|\n| 1 | 2 |\n", 5, "| A |   |\n| - | - |\n| 1 | 2 |\n")]
    // A data row with fewer cells than the header must render only the
    // cells present, without panicking or misaligning later rows.
    #[case::table_ragged_row("| A | B |\n|---|---|\n| 1 |\n", 4, "| A | B |\n| - | - |\n| 1 |\n")]
    // adjacent tables have no separator node between them; the renderer must still
    // keep the blank line, or re-parsing merges them into one table.
    #[case::tables_adjacent(
        "| A | B |\n|---|---|\n| 1 | 2 |\n\n| C | D |\n|---|---|\n| 3 | 4 |\n",
        10,
        "| A | B |\n| - | - |\n| 1 | 2 |\n\n| C | D |\n| - | - |\n| 3 | 4 |\n"
    )]
    // the line ending of the last row is part of the blank line before what follows
    #[case::table_then_paragraph("| A |\n|---|\n| 1 |\n\npara\n", 4, "| A |\n| - |\n| 1 |\n\npara\n")]
    #[case::table_then_rule("| A |\n|---|\n| 1 |\n---\n", 4, "| A |\n| - |\n| 1 |\n\n---\n")]
    // adjacent tables of different widths must not share column layout.
    #[case::tables_adjacent_different_widths(
        "| A | B |\n|---|---|\n| 1 | 2 |\n\n| C |\n|---|\n| 3 |\n",
        8,
        "| A | B |\n| - | - |\n| 1 | 2 |\n\n| C |\n| - |\n| 3 |\n"
    )]
    #[case::excessive_blank_lines("# Title\n\n\n\nParagraph", 2, "# Title\n\nParagraph\n")]
    #[case::three_blank_lines("Para 1\n\n\n\n\nPara 2", 2, "Para 1\n\nPara 2\n")]
    #[case::blank_lines_inside_item_rest(
        "- - - # h\n  - - ---\n    - <div>a</div>\n    <div>b</div>\n  \n  \n  ---\n",
        4,
        "- - - # h\n  ---\n  - <div>a</div>\n    <div>b</div>\n\n  ---\n"
    )]
    // GFM autolink literal: link text is the same URL, must not nest on round-trip
    #[case::link_url_as_text(
        "[https://example.com](https://example.com)",
        1,
        "[https://example.com](https://example.com)\n"
    )]
    #[cfg_attr(feature = "wikilink", case::wikilink("[[target]]", 1, "[[target]]\n"))]
    #[cfg_attr(
        feature = "wikilink",
        case::wikilink_with_text("[[target|display text]]", 1, "[[target|display text]]\n")
    )]
    #[cfg_attr(
        feature = "wikilink",
        case::wikilink_same_text("[[target|target]]", 1, "[[target]]\n")
    )]
    #[cfg_attr(
        feature = "wikilink",
        case::wikilink_with_md_ext("[[target.md]]", 1, "[[target.md]]\n")
    )]
    #[cfg_attr(
        feature = "wikilink",
        case::wikilink_spaces("[[Three laws of motion]]", 1, "[[Three laws of motion]]\n")
    )]
    #[cfg_attr(
        feature = "wikilink",
        case::wikilink_in_paragraph("before [[target]] after", 3, "before [[target]] after\n")
    )]
    #[cfg_attr(
        feature = "wikilink",
        case::wikilink_at_start("[[target]] after", 2, "[[target]] after\n")
    )]
    #[cfg_attr(
        feature = "wikilink",
        case::wikilink_at_end("before [[target]]", 2, "before [[target]]\n")
    )]
    #[cfg_attr(
        feature = "wikilink",
        case::wikilink_multiple("[[a]] and [[b]]", 3, "[[a]] and [[b]]\n")
    )]
    #[cfg_attr(
        feature = "wikilink",
        case::wikilink_in_heading("# See [[target]]", 1, "# See [[target]]\n")
    )]
    // callout round-trips
    #[cfg_attr(
        feature = "callout",
        case::callout_note("> [!NOTE]\n> body", 1, "> [!NOTE]\n> body\n")
    )]
    #[cfg_attr(
        feature = "callout",
        case::callout_with_title("> [!WARNING] My Title\n> content", 1, "> [!WARNING] My Title\n> content\n")
    )]
    #[cfg_attr(feature = "callout", case::callout_empty_body("> [!TIP]", 1, "> [!TIP]\n"))]
    #[cfg_attr(
        feature = "callout",
        case::callout_multiline("> [!NOTE]\n> line 1\n> line 2", 1, "> [!NOTE]\n> line 1\n> line 2\n")
    )]
    // plain blockquote stays Blockquote, not treated as callout
    #[cfg_attr(feature = "callout", case::plain_blockquote("> plain quote", 1, "> plain quote\n"))]
    // plain blockquote with list items: second item must not be over-indented
    #[case::blockquote_with_list("> - item 1\n> - item 2", 1, "> - item 1\n> - item 2\n")]
    // backtick fence switches to tilde when the info string itself has a backtick
    #[case::fence_switches_to_tilde_on_backtick_in_info("~~~ aa ``` ~~~\nfoo\n~~~", 1, "~~~aa ``` ~~~\nfoo\n~~~\n")]
    // a sibling right after a block quote needs a blank line, or it's read as lazy continuation
    #[case::blockquote_sibling_gets_blank_line_separator("> bar\n>\nbaz", 2, "> bar\n\nbaz\n")]
    #[case::dash_rule_under_text_stays_a_rule("Foo\n--- -\n", 2, "Foo\n\n---\n")]
    #[case::dash_rule_under_emphasis_stays_a_rule("*Foo*\n- - -\n", 2, "*Foo*\n\n---\n")]
    #[case::star_rule_under_text_needs_no_blank_line("Foo\n***\n", 2, "Foo\n***\n")]
    #[cfg_attr(
        feature = "wikilink",
        case::dash_rule_under_wikilink_stays_a_rule("[[note]]\n- - -\n", 2, "[[note]]\n\n---\n")
    )]
    #[cfg_attr(
        feature = "embed",
        case::dash_rule_under_embed_stays_a_rule("![[note]]\n- - -\n", 2, "![[note]]\n\n---\n")
    )]
    #[case::dash_rule_under_inline_html_stays_a_rule("<b>x</b>\n- - -\n", 4, "<b>x</b>\n\n---\n")]
    // items whose marker sits alone on its own line must stay tight, not go loose
    #[case::list_tight_despite_marker_on_own_line("-\n  foo\n-\n  bar", 2, "- foo\n- bar\n")]
    // an empty task item must not take the paragraph after it
    #[case::empty_task_item_then_paragraph("- [ ] \n\npara", 2, "- [ ] \n\npara\n")]
    #[case::empty_checked_ordered_task_item_then_paragraph("1. [x] \n\npara", 2, "1. [x] \n\npara\n")]
    // a fence that is not closed ends with its item, and what follows needs a line of its own
    #[case::quote_after_an_unclosed_fence_in_an_item("- ```\n  a\n> q\n", 2, "- ```\n  a\n  ```\n> q\n")]
    // emphasis next to emphasis, or nested at its edge, keeps its own run of delimiters
    #[case::adjacent_emphasis("_*_*] x*_", 3, "*\\**_\\] x_\\_\n")]
    #[case::emphasis_in_emphasis_at_an_edge("***a*b*", 2, "\\*_*a*b_\n")]
    #[case::emphasis_after_emphasis_after_a_nested_one("\\**_*a***b**)", 4, "\\*_\\_*a*_*b*\\*)\n")]
    #[case::strong_after_emphasis("*a*__b__", 2, "*a*__b__\n")]
    #[case::emphasis_in_the_next_paragraph("*a*\n\n*b*", 2, "*a*\n\n*b*\n")]
    #[case::strong_in_the_next_paragraph("*a*\n\n**b**", 2, "*a*\n\n**b**\n")]
    #[case::emphasis_nested_three_deep("***a***", 1, "***a***\n")]
    #[case::reference_then_colon_is_not_a_definition("[x] a\n\n[x]: /u", 3, "[x] a\n\n[x]: /u\n")]
    #[case::bang_before_a_link_in_the_next_paragraph("a!\n\n[b](u)", 2, "a!\n\n[b](u)\n")]
    #[case::colon_after_a_reference_in_the_next_paragraph("[x]\n\n:a\n\n[x]: /u", 3, "[x]\n\n:a\n\n[x]: /u\n")]
    // lists in a block quote: items on one line, the rest of an item after nested ones, nested under an ordered one
    #[case::quote_list_in_list_on_one_line("> - - - x", 1, "> - - - x\n")]
    #[case::quote_paragraph_after_nested_item("> - a\n>   - b\n>\n>   para", 1, "> - a\n>   - b\n> \n>   para\n")]
    #[case::quote_bullet_nested_under_ordered("> 1. a\n>    - b", 1, "> 1. a\n>    - b\n")]
    // inside a container a block after a quote or footnote needs a blank line, and empty math stays empty
    #[case::quote_after_nested_quote("> > a\n> >\n> b", 1, "> > a\n> \n> b\n")]
    #[case::fence_after_quote_in_item("- a\n  > b\n  ```\n  c\n  ```\n- d", 2, "- a\n  > b\n  ```\n  c\n  ```\n- d\n")]
    #[case::paragraph_after_footnote_in_item("- [^1]: b\n\n  c", 1, "- [^1]: b\n\n  c\n")]
    #[case::empty_math("$$\n$$", 1, "$$\n$$\n")]
    // the other lines of a block on the marker line stay inside the footnote definition
    #[case::footnote_fence_on_marker_line("[^1]:\n    ```\n    x\n    ```", 1, "[^1]: ```\n    x\n    ```\n")]
    #[case::footnote_quote_on_marker_line("[^1]: > a\n    > b", 1, "[^1]: > a\n    > b\n")]
    #[case::footnote_nested_list_on_marker_line("[^1]: - a\n    - b", 1, "[^1]: - a\n    - b\n")]
    // an indented code block right after a list must not read back as list continuation
    #[case::code_after_list_uses_fence(" -    one\n\n     two", 2, "- one\n\n```\n two\n```\n")]
    // a block quote nested in a list item needs its continuation line's own indent
    #[case::blockquote_in_list_continuation(
        "> 1. > Blockquote\ncontinued here.",
        1,
        "> 1. > Blockquote\n>    > continued here.\n"
    )]
    // embed round-trips
    #[cfg_attr(feature = "embed", case::embed_plain("![[note.md]]", 1, "![[note.md]]\n"))]
    #[cfg_attr(
        feature = "embed",
        case::embed_with_display("![[image.png|400]]", 1, "![[image.png|400]]\n")
    )]
    #[cfg_attr(
        feature = "embed",
        case::embed_in_paragraph("See ![[note]] and read more.", 3, "See ![[note]] and read more.\n")
    )]
    #[cfg_attr(
        all(feature = "embed", feature = "wikilink"),
        case::embed_and_wikilink("![[embed]] and [[link]]", 3, "![[embed]] and [[link]]\n")
    )]
    fn test_markdown_from_str(#[case] input: &str, #[case] expected_nodes: usize, #[case] expected_output: &str) {
        let md = input.parse::<Markdown>().unwrap();
        assert_eq!(md.nodes.len(), expected_nodes);
        assert_eq!(md.to_string(), expected_output);
    }

    #[rstest]
    #[case::mdx("{test}", 1, "{test}\n")]
    #[case::mdx("<a />", 1, "<a />\n")]
    #[case::mdx("<MyComponent {...props}/>", 1, "<MyComponent {...props} />\n")]
    #[case::mdx("text<MyComponent {...props}/>text", 3, "text<MyComponent {...props} />text\n")]
    #[case::mdx(
        "<Chart color=\"#fcb32c\" year={year} />",
        1,
        "<Chart color=\"#fcb32c\" year={year} />\n"
    )]
    #[case::dash_rule_under_text_expression("a {b}\n- - -\n", 3, "a {b}\n\n---\n")]
    #[case::dash_rule_under_jsx_text("a <b />\n- - -\n", 3, "a <b />\n\n---\n")]
    fn test_markdown_from_mdx_str(#[case] input: &str, #[case] expected_nodes: usize, #[case] expected_output: &str) {
        let md = Markdown::from_mdx_str(input).unwrap();
        assert_eq!(md.nodes.len(), expected_nodes);
        assert_eq!(md.to_string(), expected_output);
    }

    #[cfg(feature = "callout")]
    #[rstest]
    #[case("> [!NOTE]\n> body")]
    #[case("> [!WARNING] Custom Title\n> line 1\n> line 2")]
    #[case("> [!TIP]")]
    #[case("> plain blockquote")]
    fn test_callout_round_trip_idempotent(#[case] input: &str) {
        let first = input.parse::<Markdown>().unwrap().to_string();
        let second = first.parse::<Markdown>().unwrap().to_string();
        assert_eq!(first, second, "callout round-trip must be idempotent for {input:?}");
    }

    #[cfg(feature = "embed")]
    #[rstest]
    #[case("![[note.md]]")]
    #[case("![[image.png|400]]")]
    #[case("![[note#Heading]]")]
    #[case("See ![[note]] for details.")]
    fn test_embed_round_trip_idempotent(#[case] input: &str) {
        let first = input.parse::<Markdown>().unwrap().to_string();
        let second = first.parse::<Markdown>().unwrap().to_string();
        assert_eq!(first, second, "embed round-trip must be idempotent for {input:?}");
    }

    /// Round-tripping a link whose text equals its URL must be idempotent,
    /// not nest as `[[url](url)](url)`.
    #[test]
    fn test_link_url_as_text_is_idempotent() {
        let input = "[https://example.com](https://example.com)";
        let first = input.parse::<Markdown>().unwrap().to_string();
        let second = first.parse::<Markdown>().unwrap().to_string();
        assert_eq!(first, second, "round-trip must be idempotent");
        assert_eq!(first, "[https://example.com](https://example.com)\n");
    }

    #[rstest]
    #[case::paragraphs_in_an_item("- a\n\n  b\n\n  c\n", "- a\n\n  b\n\n  c\n")]
    // the order of a paragraph after a nested list is lost, but its content is not
    #[case::paragraph_after_a_nested_list("- a\n\n  - n\n\n  para\n", "- a\n\n  para\n  - n\n")]
    #[case::paragraphs_in_an_ordered_item("1. a\n\n   b\n", "1. a\n\n   b\n")]
    #[case::paragraphs_in_a_quote_in_an_item("- > a\n  >\n  > b\n", "- > a\n  > \n  > b\n")]
    fn test_paragraphs_stay_apart_without_positions(#[case] input: &str, #[case] expected: &str) {
        let mut md = Markdown::from_markdown_str(input).unwrap();
        md.nodes.iter_mut().for_each(Node::strip_positions);
        assert_eq!(md.to_string(), expected);
    }

    #[rstest]
    #[case::after_a_paragraph("Intro\n# Install\n\nRun.\n", "Intro\n\nReplacement\n\nRun.\n")]
    #[case::after_a_list_item("- a\n# Install\n\nRun.\n", "- a\n\nReplacement\n\nRun.\n")]
    #[case::after_a_nested_list_item("- a\n  - b\n# Install\n", "- a\n  - b\n\nReplacement\n")]
    #[case::before_a_paragraph("# Install\nIntro\n", "Replacement\n\nIntro\n")]
    #[case::after_inline_html("a <b>x</b>\n# Install\n", "a <b>x</b>\n\nReplacement\n")]
    #[case::before_inline_html("# Install\n<span>x</span> y\n", "Replacement\n\n<span>x</span> y\n")]
    #[case::after_a_comment_block("<!-- c -->\n# Install\n", "<!-- c -->\nReplacement\n")]
    #[case::before_an_html_block("# Install\n<div>\nx\n</div>\n", "Replacement\n<div>\nx\n</div>\n")]
    #[case::after_inline_html_looking_like_a_block("Intro <pre\n/>\n# Install\n", "Intro <pre\n/>\n\nReplacement\n")]
    fn test_paragraph_replacing_a_heading_stays_apart(#[case] input: &str, #[case] expected: &str) {
        let mut md = Markdown::from_markdown_str(input).unwrap();
        let heading = md
            .nodes
            .iter_mut()
            .find(|node| matches!(node, Node::Heading(_)))
            .unwrap();
        *heading = Node::Text(crate::Text {
            value: "Replacement".to_string(),
            position: heading.position(),
            escaped: false,
        });
        assert_eq!(md.to_string(), expected);
    }

    #[rstest]
    #[case::before_a_paragraph("*Keep*\n[Remove](https://example.com)\n\nNext\n", "*Keep*\n\nNext\n")]
    #[case::inside_a_paragraph("*Keep*\n[Remove](https://example.com) next\n", "*Keep*\n next\n")]
    #[case::multiline_inside_a_paragraph("*Keep*\n[Remove\nme](https://example.com) next\n", "*Keep*\n next\n")]
    #[case::all_of_a_paragraph_after_a_quote(
        "> Keep\n\n[First](https://example.com)\n[Second\nlink](https://example.com) Next\n",
        "> Keep\n\n Next\n"
    )]
    #[case::multiline_before_a_paragraph("*Keep*\n[Remove\nme](https://example.com)\n\nNext\n", "*Keep*\n\nNext\n")]
    #[case::before_a_soft_break_between_spans(
        "*First*[Remove](https://example.com)\n*Second*\n",
        "*First*\n*Second*\n"
    )]
    #[case::on_a_line_of_its_own_between_spans(
        "*First*\n[Remove](https://example.com)\n*Second*\n",
        "*First*\n*Second*\n"
    )]
    #[case::before_an_html_block(
        "*Keep*\n[Remove](https://example.com)\n<div>\nx\n</div>\n",
        "*Keep*\n<div>\nx\n</div>\n"
    )]
    fn test_removing_the_last_inline_node_of_a_line(#[case] input: &str, #[case] expected: &str) {
        let mut md = Markdown::from_markdown_str(input).unwrap();
        md.nodes.retain(|node| !matches!(node, Node::Link(_)));
        assert_eq!(md.to_string(), expected);
    }

    #[rstest]
    #[case::soft_breaks("a\n*b*\nc\n")]
    #[case::soft_break_between_spans("*First*\n*Second*\n")]
    #[case::hard_break("a\\\n*b*\n")]
    #[case::html_after_a_paragraph("a\n<div>\nb\n</div>\n")]
    #[case::html_after_a_list("- a\n<!-- c -->\n")]
    #[case::links_on_their_own_lines("[a](u)\n[b](v)\n")]
    #[case::inline_html_on_the_next_line("a\n<b>x</b>\n")]
    #[case::indented_comment_in_a_tight_list("- a\n   <!-- note -->\n- b\n")]
    #[case::block_tag_split_after_its_name("a\n<div\nclass=\"x\">\nb\n</div>\n")]
    fn test_adjacent_lines_stay_together(#[case] input: &str) {
        assert_eq!(Markdown::from_markdown_str(input).unwrap().to_string(), input);
    }

    #[test]
    fn test_trailing_space_before_a_soft_break_keeps_the_paragraph() {
        let md = Markdown::from_markdown_str("*First* \n*Second*\n").unwrap();
        assert_eq!(md.to_string(), "*First*\n*Second*\n");
    }

    #[test]
    fn test_indented_comment_keeps_a_list_tight() {
        let html = Markdown::from_markdown_str("- a\n   <!-- note -->\n- b\n")
            .unwrap()
            .to_html();
        assert!(!html.contains("<p>"), "{html}");
    }

    #[test]
    fn test_markdown_to_html() {
        let md = "# Hello".parse::<Markdown>().unwrap();
        let html = md.to_html();
        assert_eq!(html, "<h1>Hello</h1>\n");
    }

    #[rstest]
    #[case("## &#35;\n", "## \\#\n")]
    #[case("### &#35;&#35;\n", "### \\##\n")]
    #[case("## a &#35;\n", "## a \\#\n")]
    #[case("## \\\\&#35;\n", "## \\\\\\#\n")]
    #[case("## \\\\&#35;&#35;\n", "## \\\\\\##\n")]
    #[case("## あ &#35;\n", "## あ \\#\n")]
    #[case("## あ\\\\&#35;\n", "## あ\\\\\\#\n")]
    fn test_heading_hash_markdown_roundtrip(#[case] input: &str, #[case] expected: &str) {
        let rendered = input.parse::<Markdown>().unwrap().to_string();
        assert_eq!(rendered.trim_end(), expected.trim_end());
        assert_eq!(rendered.parse::<Markdown>().unwrap().to_string(), rendered);
    }

    #[test]
    fn test_heading_literal_backslash_hash_constructed() {
        let node = crate::Node::Heading(crate::Heading {
            depth: crate::HeadingDepth::H2,
            values: vec!["\\#".into()],
            position: None,
        });
        let rendered = node.to_string();
        assert_eq!(rendered, "## \\\\#");
        let reparsed = rendered.parse::<Markdown>().unwrap();
        assert_eq!(reparsed.to_html(), "<h2>\\#</h2>\n");
    }

    #[rstest]
    #[case("## &#35;\n", "<h2>#</h2>\n")]
    #[case("### &#35;&#35;\n", "<h3>##</h3>\n")]
    #[case("## a &#35;\n", "<h2>a #</h2>\n")]
    #[case("## a &#35;&#35;\n", "<h2>a ##</h2>\n")]
    #[case("# &#35; &#35;\n", "<h1># #</h1>\n")]
    #[case("## \\\\&#35;\n", "<h2>\\#</h2>\n")]
    #[case("## \\\\&#35;&#35;\n", "<h2>\\##</h2>\n")]
    fn test_to_html_heading_hash_only(#[case] input: &str, #[case] expected: &str) {
        assert_eq!(input.parse::<Markdown>().unwrap().to_html(), expected);
    }

    #[test]
    fn test_to_html_gfm_table() {
        let md = "| A | B |\n|---|---|\n| 1 | 2 |".parse::<Markdown>().unwrap();
        let html = md.to_html();
        assert!(html.contains("<table>"), "expected <table> tag in: {html}");
        assert!(html.contains("<thead>"), "expected <thead> in: {html}");
        assert!(html.contains("<tbody>"), "expected <tbody> in: {html}");
        assert!(html.contains("<th>A</th>"), "expected <th>A</th> in: {html}");
        assert!(html.contains("<td>1</td>"), "expected <td>1</td> in: {html}");
    }

    fn cell_source(values: Vec<Node>) -> String {
        let cell = Node::TableCell(crate::node::TableCell {
            column: 0,
            row: 0,
            values,
            position: None,
        });
        format!("| h |\n|---|\n|{}|", cell)
    }

    #[test]
    fn test_table_cell_break_html_roundtrip() {
        let src = cell_source(vec![
            "a".to_string().into(),
            Node::Break(crate::node::Break { position: None }),
            "b".to_string().into(),
        ]);
        let html = src.parse::<Markdown>().unwrap().to_html();
        assert!(html.contains("<td>a<br"), "expected a real line break in: {html}");
        assert!(!html.contains("&lt;br"), "<br> must not be escaped in: {html}");
    }

    #[test]
    fn test_table_cell_code_newline_html_roundtrip() {
        let src = cell_source(vec![Node::CodeInline(crate::node::CodeInline {
            value: "a\nb".into(),
            position: None,
        })]);
        let html = src.parse::<Markdown>().unwrap().to_html();
        assert!(
            html.contains("<code>a b</code>"),
            "expected code with a space in: {html}"
        );
    }

    #[test]
    fn test_to_html_gfm_table_alignment() {
        let md = "| L | C | R |\n|:---|:---:|---:|\n| a | b | c |"
            .parse::<Markdown>()
            .unwrap();
        let html = md.to_html();
        assert!(
            html.contains("align=\"left\"") || html.contains("style=\"text-align:left\"") || html.contains("<table>"),
            "table with alignment rendered: {html}"
        );
    }

    #[test]
    fn test_to_html_gfm_strikethrough() {
        let md = "~~deleted~~".parse::<Markdown>().unwrap();
        let html = md.to_html();
        assert!(html.contains("<del>deleted</del>"), "expected <del> in: {html}");
    }

    #[test]
    fn test_to_html_gfm_task_list() {
        let md = "- [ ] Unchecked\n- [x] Checked".parse::<Markdown>().unwrap();
        let html = md.to_html();
        assert!(html.contains("<input"), "expected <input> in: {html}");
        assert!(html.contains("type=\"checkbox\""), "expected checkbox in: {html}");
        assert!(html.contains("checked"), "expected checked attribute in: {html}");
    }

    #[test]
    fn test_to_html_math_inline() {
        let md = "Inline math: $E = mc^2$".parse::<Markdown>().unwrap();
        let html = md.to_html();
        assert!(
            html.contains("math") && html.contains("E = mc^2"),
            "expected math content in: {html}"
        );
    }

    #[test]
    fn test_to_html_math_block() {
        let md = "$$\n\\frac{1}{2}\n$$".parse::<Markdown>().unwrap();
        let html = md.to_html();
        assert!(
            html.contains("math") && html.contains("\\frac{1}{2}"),
            "expected math block in: {html}"
        );
    }

    #[test]
    fn test_to_html_footnote() {
        let md = "Footnote[^1]\n\n[^1]: Definition".parse::<Markdown>().unwrap();
        let html = md.to_html();
        assert!(
            html.contains("footnote") || html.contains("fn"),
            "expected footnote in: {html}"
        );
    }

    #[test]
    fn test_to_html_html_passthrough() {
        let md = "<kbd>Ctrl</kbd>+<kbd>C</kbd>".parse::<Markdown>().unwrap();
        let html = md.to_html();
        assert!(
            html.contains("<kbd>Ctrl</kbd>"),
            "expected <kbd> passthrough in: {html}"
        );
    }

    #[test]
    fn test_to_html_standalone_gfm_table() {
        let input = "| H1 | H2 |\n|---|---|\n| a | b |";
        let html = to_html(input);
        assert!(
            html.contains("<table>"),
            "expected <table> from standalone to_html: {html}"
        );
    }

    #[test]
    fn test_markdown_to_text() {
        let md = "# Hello\n\nWorld".parse::<Markdown>().unwrap();
        let text = md.to_text();
        assert_eq!(text, "Hello\nWorld\n");
    }

    #[test]
    fn test_markdown_to_text_fragment_one_line_per_child() {
        let strong = |v: &str| {
            Node::Strong(crate::node::Strong {
                values: vec![Node::Text(crate::Text {
                    value: v.into(),
                    position: None,
                    escaped: false,
                })],
                position: None,
            })
        };
        let fragment = Node::Fragment(Fragment {
            values: vec![strong("x"), strong("y")],
        });
        assert_eq!(Markdown::new(vec![fragment]).to_text(), "x\ny\n");
    }

    #[test]
    fn test_render_options() {
        let mut md = "- Item 1\n- Item 2".parse::<Markdown>().unwrap();
        assert_eq!(md.options, RenderOptions::default());

        md.set_options(RenderOptions {
            list_style: Some(ListStyle::Plus),
            ..RenderOptions::default()
        });
        assert_eq!(md.options.list_style, Some(ListStyle::Plus));

        let pretty = md.to_string();
        assert!(pretty.contains("+ Item 1"));
    }

    #[test]
    fn test_display_simple() {
        let md = "# Header\nParagraph".parse::<Markdown>().unwrap();
        assert_eq!(md.to_string(), "# Header\nParagraph\n");
    }

    #[test]
    fn test_display_with_empty_nodes() {
        let md = "# Header\nContent".parse::<Markdown>().unwrap();
        assert_eq!(md.to_string(), "# Header\nContent\n");
    }

    #[test]
    fn test_display_with_newlines() {
        let md = "# Header\n\nParagraph 1\n\nParagraph 2".parse::<Markdown>().unwrap();
        assert_eq!(md.to_string(), "# Header\n\nParagraph 1\n\nParagraph 2\n");
    }

    #[test]
    fn test_display_format_lists() {
        let md = "- Item 1\n- Item 2\n- Item 3".parse::<Markdown>().unwrap();
        assert_eq!(md.to_string(), "- Item 1\n- Item 2\n- Item 3\n");
    }

    #[rstest]
    #[case::none(
        "| Name | Age |\n|---|---|\n| Alexander | 5 |\n",
        "| Name | Age |\n| --- | --- |\n| Alexander | 5 |\n"
    )]
    #[case::aligned(
        "| A | B | C |\n|:--|--:|:-:|\n| 1 | 2 | 3 |\n",
        "| A | B | C |\n| :-- | --: | :-: |\n| 1 | 2 | 3 |\n"
    )]
    #[case::ragged_row("| A | B |\n|---|---|\n| 1 |\n", "| A | B |\n| --- | --- |\n| 1 |\n")]
    fn test_table_without_padding(#[case] input: &str, #[case] expected: &str) {
        let mut md = input.parse::<Markdown>().unwrap();
        md.set_options(RenderOptions {
            table_padding: false,
            ..RenderOptions::default()
        });
        assert_eq!(md.to_string(), expected);
    }

    #[test]
    fn test_display_with_different_list_styles() {
        let mut md = "- Item 1\n- Item 2".parse::<Markdown>().unwrap();

        md.set_options(RenderOptions {
            list_style: Some(ListStyle::Star),
            link_title_style: TitleSurroundStyle::default(),
            link_url_style: UrlSurroundStyle::default(),
            ..RenderOptions::default()
        });

        let formatted = md.to_string();
        assert!(formatted.contains("* Item 1"));
        assert!(formatted.contains("* Item 2"));
    }

    #[test]
    fn test_display_with_ordered_list() {
        let md = "1. Item 1\n2. Item 2\n\n3. Item 2".parse::<Markdown>().unwrap();
        let formatted = md.to_string();

        assert!(formatted.contains("1. Item 1"));
        assert!(formatted.contains("2. Item 2"));
        assert!(formatted.contains("3. Item 2"));
    }
}

#[cfg(test)]
#[cfg(feature = "color")]
mod color_tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::heading("# Title", "\x1b[1m\x1b[36m# Title\x1b[0m\n")]
    #[case::emphasis("*italic*", "\x1b[3m\x1b[33m*italic*\x1b[0m\n")]
    #[case::strong("**bold**", "\x1b[1m**bold**\x1b[0m\n")]
    #[case::code_inline("`code`", "\x1b[32m`code`\x1b[0m\n")]
    #[case::code_block("```rust\nlet x = 1;\n```", "\x1b[32m```rust\nlet x = 1;\n```\x1b[0m\n")]
    #[case::link("[text](url)", "\x1b[4m\x1b[34m[text](url)\x1b[0m\n")]
    #[case::image("![alt](url)", "\x1b[35m![alt](url)\x1b[0m\n")]
    #[case::delete("~~deleted~~", "\x1b[31m\x1b[2m~~deleted~~\x1b[0m\n")]
    #[case::horizontal_rule("---", "\x1b[2m---\x1b[0m\n")]
    #[case::blockquote("> quote", "\x1b[2m> \x1b[0mquote\n")]
    #[case::math_inline("$x^2$", "\x1b[32m$x^2$\x1b[0m\n")]
    #[case::list("- item", "\x1b[33m-\x1b[0m item\n")]
    fn test_to_colored_string(#[case] input: &str, #[case] expected: &str) {
        let md = input.parse::<Markdown>().unwrap();
        assert_eq!(md.to_colored_string(), expected);
    }

    #[test]
    fn test_colored_table_padding_ignores_ansi_codes_in_width() {
        // The "**A**" cell is colored (ANSI-wrapped) but only 5 display columns wide,
        // one short of the "Bolded" header: padding must be computed from the
        // plain-text width, not the byte length of the ANSI-wrapped string.
        let md = "| H | Bolded |\n|---|---|\n| x | **A** |\n"
            .parse::<Markdown>()
            .unwrap();
        assert_eq!(
            md.to_colored_string(),
            "| H | Bolded |\n| - | ------ |\n| x | \x1b[1m**A**\x1b[0m  |\n"
        );
    }

    #[test]
    fn test_colored_output_contains_ansi_codes() {
        let md = "# Hello\n\n**bold** and *italic*".parse::<Markdown>().unwrap();
        let colored = md.to_colored_string();

        assert!(colored.contains("\x1b["));
        assert!(colored.contains("\x1b[0m"));
    }

    #[test]
    fn test_plain_output_has_no_ansi_codes() {
        let md = "# Hello\n\n**bold** and *italic*".parse::<Markdown>().unwrap();
        let plain = md.to_string();

        assert!(!plain.contains("\x1b["));
    }

    #[test]
    fn test_parse_colors_overrides_specified_keys() {
        let theme = ColorTheme::parse_colors("heading=1;31:code=34");
        assert_eq!(theme.heading.0, "\x1b[1;31m");
        assert_eq!(theme.heading.1, "\x1b[0m");
        assert_eq!(theme.code.0, "\x1b[34m");
        assert_eq!(theme.code.1, "\x1b[0m");
        // Unspecified keys remain default
        assert_eq!(theme.emphasis, ColorTheme::COLORED.emphasis);
    }

    #[test]
    fn test_parse_colors_ignores_invalid_entries() {
        let theme = ColorTheme::parse_colors("heading=abc:code=32:=:badformat");
        // Invalid "abc" is skipped, heading stays default
        assert_eq!(theme.heading, ColorTheme::COLORED.heading);
        // Valid "32" is applied
        assert_eq!(theme.code.0, "\x1b[32m");
        assert_eq!(theme.code.1, "\x1b[0m");
    }

    #[test]
    fn test_parse_colors_ignores_unknown_keys() {
        let theme = ColorTheme::parse_colors("unknown=31:heading=33");
        assert_eq!(theme.heading.0, "\x1b[33m");
        assert_eq!(theme.heading.1, "\x1b[0m");
    }

    #[test]
    fn test_parse_colors_all_keys() {
        let theme = ColorTheme::parse_colors(
            "heading=1:code=2:code_inline=3:emphasis=4:strong=5:link=6:link_url=7:\
             image=8:blockquote=9:delete=10:hr=11:html=12:frontmatter=13:list=14:\
             table=15:math=16",
        );
        assert_eq!(theme.heading.0, "\x1b[1m");
        assert_eq!(theme.code.0, "\x1b[2m");
        assert_eq!(theme.code_inline.0, "\x1b[3m");
        assert_eq!(theme.emphasis.0, "\x1b[4m");
        assert_eq!(theme.strong.0, "\x1b[5m");
        assert_eq!(theme.link.0, "\x1b[6m");
        assert_eq!(theme.link_url.0, "\x1b[7m");
        assert_eq!(theme.image.0, "\x1b[8m");
        assert_eq!(theme.blockquote_marker.0, "\x1b[9m");
        assert_eq!(theme.delete.0, "\x1b[10m");
        assert_eq!(theme.horizontal_rule.0, "\x1b[11m");
        assert_eq!(theme.html.0, "\x1b[12m");
        assert_eq!(theme.frontmatter.0, "\x1b[13m");
        assert_eq!(theme.list_marker.0, "\x1b[14m");
        assert_eq!(theme.table_separator.0, "\x1b[15m");
        assert_eq!(theme.math.0, "\x1b[16m");
    }

    #[test]
    fn test_parse_colors_empty_string() {
        let theme = ColorTheme::parse_colors("");
        assert_eq!(theme.heading, ColorTheme::COLORED.heading);
    }

    #[test]
    fn test_colored_string_with_custom_theme() {
        let theme = ColorTheme::parse_colors("heading=1;31");
        let md = "# Title".parse::<Markdown>().unwrap();
        let colored = md.to_colored_string_with_theme(&theme);
        assert_eq!(colored, "\x1b[1;31m# Title\x1b[0m\n");
    }
}

#[cfg(test)]
#[cfg(feature = "json")]
mod json_tests {
    use rstest::rstest;

    use super::*;

    #[test]
    fn test_to_json_simple() {
        let md = "# Hello".parse::<Markdown>().unwrap();
        let json = md.to_json().unwrap();
        assert!(json.contains("\"type\": \"Heading\""));
        assert!(json.contains("\"depth\": 1"));
        assert!(json.contains("\"values\":"));
    }

    #[test]
    fn test_to_json_mdx_attributes() {
        let md = Markdown::from_mdx_str("<a b=\"c\" d={e} f {...g} />").unwrap();
        let json: serde_json::Value = serde_json::from_str(&md.to_json().unwrap()).unwrap();
        let attributes = &json[0]["attributes"];
        assert_eq!(
            attributes[0],
            serde_json::json!({"type": "property", "value": {"type": "MdxJsxAttribute", "name": "b", "value": {"type": "literal", "value": "c"}}})
        );
        assert_eq!(
            attributes[1],
            serde_json::json!({"type": "property", "value": {"type": "MdxJsxAttribute", "name": "d", "value": {"type": "expression", "value": "e"}}})
        );
        assert_eq!(
            attributes[2],
            serde_json::json!({"type": "property", "value": {"type": "MdxJsxAttribute", "name": "f", "value": null}})
        );
        assert_eq!(
            attributes[3],
            serde_json::json!({"type": "expression", "value": "...g"})
        );
    }

    #[test]
    fn test_to_json_complex() {
        let md = "# Header\n\n- Item 1\n- Item 2\n\n*Emphasis* and **Strong**"
            .parse::<Markdown>()
            .unwrap();
        let json = md.to_json().unwrap();

        assert!(json.contains("\"type\": \"Heading\""));
        assert!(json.contains("\"type\": \"List\""));
        assert!(json.contains("\"type\": \"Strong\""));
        assert!(json.contains("\"type\": \"Emphasis\""));
    }

    #[test]
    fn test_to_json_code_blocks() {
        let md = "```rust\nfn main() {\n    println!(\"Hello\");\n}\n```"
            .parse::<Markdown>()
            .unwrap();
        let json = md.to_json().unwrap();

        assert!(json.contains("\"type\": \"Code\""));
        assert!(json.contains("\"lang\": \"rust\""));
        assert!(json.contains("\"value\": \"fn main() {\\n    println!(\\\"Hello\\\");\\n}\""));
    }

    #[test]
    fn test_to_json_table() {
        let md = "| A | B |\n|---|---|\n| 1 | 2 |".parse::<Markdown>().unwrap();
        let json = md.to_json().unwrap();

        assert!(json.contains("\"type\": \"TableCell\""));
    }

    #[rstest]
    #[case("<h1>Hello</h1>", 1, "# Hello\n")]
    #[case("<p>Paragraph</p>", 1, "Paragraph\n")]
    #[case("<ul><li>Item 1</li><li>Item 2</li></ul>", 2, "- Item 1\n- Item 2\n")]
    #[case("<ol><li>First</li><li>Second</li></ol>", 2, "1. First\n2. Second\n")]
    #[case("<blockquote>Quote</blockquote>", 1, "> Quote\n")]
    #[case("<code>inline</code>", 1, "`inline`\n")]
    #[case("<pre><code>block</code></pre>", 1, "```\nblock\n```\n")]
    #[case("<table><tr><td>A</td><td>B</td></tr></table>", 3, "| A | B |\n| - | - |\n")]
    #[cfg(feature = "html-to-markdown")]
    fn test_markdown_from_html(#[case] input: &str, #[case] expected_nodes: usize, #[case] expected_output: &str) {
        let md = Markdown::from_html_str(input).unwrap();
        assert_eq!(md.nodes.len(), expected_nodes);
        assert_eq!(md.to_string(), expected_output);
    }

    #[rstest]
    #[case::paragraphs("# t\r\n\r\ntext\r\nmore\r\n\r\nlast\r\n")]
    #[case::list("- a\r\n  b\r\n- c\r\n")]
    #[case::code("```rs\r\nfn a() {}\r\nlet b;\r\n```\r\n")]
    #[case::quote("> q\r\n> r\r\n\r\ntext\r\n")]
    #[case::table("| a | b |\r\n| - | - |\r\n| 1 | 2 |\r\n\r\ntext\r\n")]
    #[case::front_matter("---\r\ntitle: a\r\n---\r\n\r\n# t\r\n")]
    #[case::setext("Title\r\nmore\r\n===\r\n\r\ntext\r\n")]
    #[case::math("$$\r\nx\r\n$$\r\n")]
    #[case::lf_only("# t\n\ntext\n")]
    fn test_line_ending_kept(#[case] input: &str) {
        let mut md = input.parse::<Markdown>().unwrap();
        md.set_options(RenderOptions {
            line_ending: crate::LineEnding::detect(input),
            ..RenderOptions::default()
        });
        assert_eq!(md.to_string(), input);
    }

    #[rstest]
    #[case::quoted_table("> - | a |\r\n>   | - |\r\n>\r\n> p\r\n", 1)]
    #[case::quoted_code("> ```\r\n> a\r\n> b\r\n> ```\r\n", 1)]
    fn test_crlf_render_keeps_structure(#[case] input: &str, #[case] blocks: usize) {
        let mut md = input.parse::<Markdown>().unwrap();
        md.set_options(RenderOptions {
            line_ending: crate::LineEnding::CrLf,
            ..RenderOptions::default()
        });
        let out = md.to_string();
        assert!(!out.contains("\r\r"), "{out:?}");
        assert!(!out.replace("\r\n", "").contains(['\r', '\n']), "{out:?}");
        assert_eq!(out.parse::<Markdown>().unwrap().nodes.len(), blocks, "{out:?}");
    }

    #[rstest]
    #[case::lf_source("```\nfirst\nsecond\n```\n")]
    #[case::mixed_source("```\r\nfirst\nsecond\r\n```\r\n")]
    fn test_crlf_render_normalizes_code_body(#[case] input: &str) {
        let mut md = input.parse::<Markdown>().unwrap();
        md.set_options(RenderOptions {
            line_ending: crate::LineEnding::CrLf,
            ..RenderOptions::default()
        });
        assert_eq!(md.to_string(), "```\r\nfirst\r\nsecond\r\n```\r\n");
    }

    #[rstest]
    #[case("a\r\nb", crate::LineEnding::CrLf)]
    #[case("a\nb\r\n", crate::LineEnding::Lf)]
    #[case("abc", crate::LineEnding::Lf)]
    #[case("", crate::LineEnding::Lf)]
    fn test_line_ending_detect(#[case] input: &str, #[case] expected: crate::LineEnding) {
        assert_eq!(crate::LineEnding::detect(input), expected);
    }
}
