use itertools::Itertools;
use miette::miette;
use rustc_hash::FxHashMap;

use super::document::parse_html_document_for_markdown;
use super::iframe::detect_embed;
use super::node::HtmlElement;
use super::node::HtmlNode;
use super::noise;
use super::options::ConversionOptions;
use super::parser::map_nodes_to_html_nodes;
use crate::parser::url_end;

type MarkdownInline = bool;
type MarkdownBlock = (String, MarkdownInline);

fn extract_text_from_pre_children(nodes: &[HtmlNode]) -> String {
    let mut text_content = String::new();
    for node in nodes {
        match node {
            HtmlNode::Text(text) => text_content.push_str(text),
            HtmlNode::Element(el) if el.tag_name == "br" => text_content.push('\n'),
            HtmlNode::Element(el) if el.tag_name == "code" => {
                text_content.push_str(&extract_text_from_pre_children(&el.children));
            }
            HtmlNode::Element(el) => {
                text_content.push_str(&extract_text_from_pre_children(&el.children));
            }
            HtmlNode::Comment(_) => {}
        }
    }
    text_content
}

fn normalize_unicode_whitespace(text: &str) -> String {
    if text.chars().any(|c| matches!(c, '\u{00A0}' | '\u{202F}' | '\u{2009}')) {
        text.chars()
            .map(|c| match c {
                '\u{00A0}' | '\u{202F}' | '\u{2009}' => ' ',
                _ => c,
            })
            .collect()
    } else {
        text.to_owned()
    }
}

#[derive(PartialEq, Debug, Clone, Copy)]
enum Alignment {
    Left,
    Center,
    Right,
    Default,
}

fn get_cell_alignment(element: &HtmlElement) -> Alignment {
    if let Some(Some(style_attr)) = element.attributes.get("style") {
        for part in style_attr.split(';') {
            let sub_parts: Vec<&str> = part.trim().splitn(2, ':').collect();
            if sub_parts.len() == 2 && sub_parts[0].trim() == "text-align" {
                match sub_parts[1].trim().to_lowercase().as_str() {
                    "left" => return Alignment::Left,
                    "center" => return Alignment::Center,
                    "right" => return Alignment::Right,
                    _ => {}
                }
            }
        }
    }
    if let Some(Some(align_attr)) = element.attributes.get("align") {
        match align_attr.to_lowercase().as_str() {
            "left" => return Alignment::Left,
            "center" => return Alignment::Center,
            "right" => return Alignment::Right,
            _ => {}
        }
    }
    Alignment::Default
}

/// Converts newlines to a literal `<br>` since a raw newline would split the table row.
fn escape_table_cell_content(content: &str) -> String {
    content
        .replace("  \n", "<br>")
        .replace('\n', "<br>")
        .replace("|", "\\|")
}

/// Wraps `raw` in a code span, choosing a backtick fence longer than any backtick run inside it.
fn wrap_code_span(raw: &str) -> String {
    if raw.is_empty() {
        return "``".to_string();
    }
    let max_backtick_run = raw.split(|c: char| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(max_backtick_run + 1);
    if raw.starts_with('`') || raw.ends_with('`') {
        format!("{fence} {raw} {fence}")
    } else {
        format!("{fence}{raw}{fence}")
    }
}

/// Wraps `content` in `delimiter`, moving leading/trailing whitespace outside it since
/// CommonMark emphasis can't be adjacent to whitespace.
fn wrap_with_delimiter(content: &str, delimiter: &str) -> String {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let leading_ws = &content[..content.len() - content.trim_start().len()];
    let trailing_ws = &content[content.trim_end().len()..];
    format!("{leading_ws}{delimiter}{trimmed}{delimiter}{trailing_ws}")
}

/// Whether `text` starts with what Markdown reads as a character reference (`&lt;`, `&#60;`).
fn starts_with_reference(text: &str) -> bool {
    text[1..].split_once(';').is_some_and(|(name, _)| {
        let name = name.strip_prefix('#').unwrap_or(name);
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric())
    })
}

/// Backslash-escapes markdown inline-syntax characters so literal HTML text isn't
/// reinterpreted as markdown when re-parsed.
fn escape_markdown_inline(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for (i, c) in text.char_indices() {
        if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '~') || c == '&' && starts_with_reference(&text[i..])
        {
            result.push('\\');
        }
        result.push(c);
    }
    result
}

/// `escape_markdown_inline` for text outside a link, where a bare URL is a link of its own. A backslash in
/// or right after it would become part of its address, so a URL that needs one is written as a full link.
fn escape_markdown_inline_keeping_urls(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut done = 0;
    let mut scanned = 0;
    for (pos, _) in text.char_indices() {
        // Looking for a URL inside one already read is quadratic.
        if pos < scanned {
            continue;
        }
        let Some(end) = url_end(text, pos) else { continue };
        scanned = end;
        let url = &text[pos..end];
        let needs_escape = |s: &str| escape_markdown_inline(s).len() != s.len();
        let follower = text[end..].chars().next().map(String::from).unwrap_or_default();
        if url.contains(['\\', '<', '>', '`']) || !(needs_escape(url) || needs_escape(&follower)) {
            continue;
        }
        result.push_str(&escape_markdown_inline(&text[done..pos]));
        if url[..4].eq_ignore_ascii_case("http") {
            result.push_str(&format!("<{url}>"));
        } else {
            let href = process_url_for_markdown(&format!("http://{url}"));
            result.push_str(&format!("[{}]({href})", escape_markdown_inline(url)));
        }
        done = end;
    }
    result.push_str(&escape_markdown_inline(&text[done..]));
    result
}

/// Escapes leading block markers (`#`, list markers, `>`, thematic breaks) so literal
/// text like "1. Not a list" isn't reinterpreted as block structure when re-parsed.
fn escape_leading_block_markers(text: &str) -> String {
    text.lines()
        .map(escape_line_leading_marker)
        .collect::<Vec<_>>()
        .join("\n")
}

fn escape_line_leading_marker(line: &str) -> String {
    let trimmed_start = line.trim_start_matches(' ');
    let indent_len = line.len() - trimmed_start.len();
    if indent_len > 3 || trimmed_start.is_empty() {
        return line.to_string();
    }
    let indent = &line[..indent_len];

    let hashes = trimmed_start.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hashes) {
        let rest = &trimmed_start[hashes..];
        if rest.is_empty() || rest.starts_with(' ') {
            return format!("{}\\{}", indent, trimmed_start);
        }
    }

    let mut chars = trimmed_start.chars();
    if let Some(first) = chars.next()
        && matches!(first, '-' | '*' | '+')
        && matches!(chars.next(), None | Some(' '))
    {
        return format!("{}\\{}", indent, trimmed_start);
    }

    let digit_count = trimmed_start.chars().take_while(|c| c.is_ascii_digit()).count();
    if digit_count > 0 {
        let after_digits = &trimmed_start[digit_count..];
        let mut rest_chars = after_digits.chars();
        if let Some(marker_char) = rest_chars.next()
            && matches!(marker_char, '.' | ')')
            && rest_chars.next().is_none_or(|c| c == ' ')
        {
            return format!(
                "{}{}\\{}{}",
                indent,
                &trimmed_start[..digit_count],
                marker_char,
                &after_digits[1..]
            );
        }
    }

    if trimmed_start.starts_with('>') {
        return format!("{}\\{}", indent, trimmed_start);
    }

    // Under another line these are a heading underline (`===`, `--`) or a table's second row (`-|-`).
    let underline = trimmed_start.trim_end();
    if underline.starts_with('=') && underline.chars().all(|c| c == '=') {
        return format!("{}\\{}", indent, trimmed_start);
    }
    // The dash is escaped, not a leading `|`, which a table cell would escape a second time.
    if let Some(dash) = underline.find('-')
        && underline.chars().all(|c| matches!(c, '-' | '|' | ':' | ' '))
    {
        return format!("{}{}\\{}", indent, &trimmed_start[..dash], &trimmed_start[dash..]);
    }

    for marker in ['-', '_', '*'] {
        let stripped: String = trimmed_start.chars().filter(|&c| c != ' ').collect();
        if stripped.len() >= 3 && stripped.chars().all(|c| c == marker) {
            return format!("{}\\{}", indent, trimmed_start);
        }
    }

    line.to_string()
}

/// Parses `colspan`/`rowspan`, defaulting to 1 and clamping to 64 to guard against pathological values.
fn get_span_attr(element: &HtmlElement, attr: &str) -> usize {
    element
        .attributes
        .get(attr)
        .and_then(|opt| opt.as_ref())
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(1)
        .min(64)
}

/// Converts a table cell's children to single-line markdown. Block children (lists,
/// paragraphs, ...) are joined with `<br>` instead of being concatenated.
fn convert_table_cell_content(nodes: &[HtmlNode]) -> miette::Result<String> {
    const BLOCK_TAGS: &[&str] = &[
        "p",
        "ul",
        "ol",
        "div",
        "pre",
        "blockquote",
        "dl",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
    ];
    let has_block = nodes
        .iter()
        .any(|n| matches!(n, HtmlNode::Element(el) if BLOCK_TAGS.contains(&el.tag_name.as_str())));
    if has_block {
        let md = convert_nodes_to_markdown(nodes, &ConversionOptions::default())?;
        Ok(fenced_blocks_to_code_spans(md.trim()))
    } else {
        convert_children_to_string(nodes)
    }
}

/// Renders a fenced code block whose fence is longer than any backtick run in `content`.
fn fenced_block(lang: &str, content: &str) -> String {
    let max_run = content.split(|c: char| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(max_run.max(2) + 1);
    format!("{fence}{lang}\n{content}\n{fence}")
}

/// Tracks whether lines of rendered markdown are inside a fenced code block, honoring the
/// opening fence length so shorter backtick runs inside the block don't close it.
#[derive(Default)]
struct FenceTracker {
    open_len: Option<usize>,
}

impl FenceTracker {
    /// Feeds one line and returns true if it is a fence delimiter.
    fn feed(&mut self, line: &str) -> bool {
        let t = line.trim_start();
        let run = t.chars().take_while(|&c| c == '`').count();
        if run < 3 {
            return false;
        }
        match self.open_len {
            None => {
                self.open_len = Some(run);
                true
            }
            Some(n) if run >= n && t.len() == run => {
                self.open_len = None;
                true
            }
            Some(_) => false,
        }
    }

    fn in_fence(&self) -> bool {
        self.open_len.is_some()
    }
}

/// Rewrites fenced code blocks as one code span per line, since table cells can't hold fences.
/// Blank lines between blocks are dropped, but blank lines inside code are kept.
fn fenced_blocks_to_code_spans(md: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut fence = FenceTracker::default();
    for line in md.lines() {
        if fence.feed(line) {
            // delimiter line is dropped
        } else if !fence.in_fence() {
            if !line.is_empty() {
                out.push(line.to_string());
            }
        } else if line.trim().is_empty() {
            out.push(String::new());
        } else {
            out.push(wrap_code_span(line));
        }
    }
    out.join("\n")
}

/// Extracts a header row's cells, padding `colspan` with empty cells (alignment repeated) so
/// header and body column counts match, and carrying `rowspan` content into `rowspan_carry`.
fn expand_header_row_cells(
    tr_element: &HtmlElement,
    rowspan_carry: &mut FxHashMap<usize, (String, usize)>,
) -> miette::Result<(Vec<String>, Vec<Alignment>)> {
    let mut cells = Vec::new();
    let mut alignments = Vec::new();
    for cell_node in &tr_element.children {
        if let HtmlNode::Element(cell_element) = cell_node
            && is_cell(cell_element)
        {
            let cell_content = convert_table_cell_content(&cell_element.children)?;
            let content = escape_table_cell_content(cell_content.trim());
            let alignment = get_cell_alignment(cell_element);
            let colspan = get_span_attr(cell_element, "colspan");
            let rowspan = get_span_attr(cell_element, "rowspan");
            for i in 0..colspan {
                // Spanned columns are left empty so the content isn't duplicated.
                let cell = if i == 0 { content.clone() } else { String::new() };
                if rowspan > 1 {
                    rowspan_carry.insert(cells.len(), (cell.clone(), rowspan - 1));
                }
                cells.push(cell);
                alignments.push(alignment);
            }
        }
    }
    Ok((cells, alignments))
}

/// Extracts one `<tr>`'s cells, repeating content across `colspan` and carrying `rowspan`
/// content into `rowspan_carry` for subsequent rows. Also returns the number of columns up to the
/// row's last `td`/`th`, not counting `colspan` padding.
fn expand_data_row_cells(
    tr_element: &HtmlElement,
    rowspan_carry: &mut FxHashMap<usize, (String, usize)>,
) -> miette::Result<(Vec<String>, usize)> {
    let mut current_row_cells: Vec<String> = Vec::new();
    let mut real_cells = tr_element.children.iter().filter_map(|n| match n {
        HtmlNode::Element(el) if is_cell(el) => Some(el),
        _ => None,
    });
    let mut col = 0usize;
    let mut width = 0usize;
    loop {
        if let Some((content, rows_left)) = rowspan_carry.get_mut(&col) {
            current_row_cells.push(content.clone());
            *rows_left -= 1;
            if *rows_left == 0 {
                rowspan_carry.remove(&col);
            }
            col += 1;
            continue;
        }
        let Some(cell_element) = real_cells.next() else {
            break;
        };
        let cell_content = convert_table_cell_content(&cell_element.children)?;
        let content = escape_table_cell_content(cell_content.trim());
        let colspan = get_span_attr(cell_element, "colspan");
        let rowspan = get_span_attr(cell_element, "rowspan");
        for i in 0..colspan {
            let cell = if i == 0 { content.clone() } else { String::new() };
            current_row_cells.push(cell.clone());
            if rowspan > 1 {
                rowspan_carry.insert(col + i, (cell, rowspan - 1));
            }
        }
        width = col + 1;
        col += colspan;
    }
    Ok((current_row_cells, width))
}

/// Returns the rows of every `tag_name` section (`thead`, `tbody` or `tfoot`) of a table, each with its section.
fn section_rows<'a>(
    table_element: &'a HtmlElement,
    tag_name: &'static str,
) -> impl Iterator<Item = (&'a HtmlElement, &'a HtmlElement)> {
    child_elements(table_element)
        .filter(move |el| el.tag_name == tag_name)
        .flat_map(|section| child_elements(section).map(move |row| (section, row)))
        .filter(|(_, row)| row.tag_name == "tr")
}

fn child_elements(element: &HtmlElement) -> impl Iterator<Item = &HtmlElement> {
    element.children.iter().filter_map(|node| match node {
        HtmlNode::Element(el) => Some(el),
        _ => None,
    })
}

fn has_cells(row: &HtmlElement) -> bool {
    child_elements(row).any(is_cell)
}

fn is_cell(element: &HtmlElement) -> bool {
    matches!(element.tag_name.as_str(), "td" | "th")
}

fn is_ui_toggle(element: &HtmlElement) -> bool {
    let attr = |name: &str| element.attributes.get(name).and_then(|v| v.as_deref());
    attr("role") == Some("button") || attr("aria-haspopup") == Some("true")
}

fn convert_html_table_to_markdown(table_element: &HtmlElement) -> miette::Result<String> {
    let mut caption_text: Option<String> = None;
    for node in &table_element.children {
        if let HtmlNode::Element(el) = node
            && el.tag_name == "caption"
        {
            let text = convert_children_to_string(&el.children)?;
            let trimmed = text.trim().to_string();
            if !trimmed.is_empty() {
                caption_text = Some(trimmed);
            }
            break;
        }
    }

    // A markdown table has one header row and no footer: further thead rows and tfoot rows are body rows.
    let mut rows = ["thead", "tbody", "tfoot"]
        .into_iter()
        .flat_map(|tag_name| section_rows(table_element, tag_name));
    // The first row with cells is the header, whichever section it is in, and is consumed here.
    let Some((mut current_section, header_row)) = rows.find(|(_, row)| has_cells(row)) else {
        return Ok("".to_string());
    };
    // Cells carried down from a `rowspan` in an earlier row: column index -> (content, rows left).
    let mut rowspan_carry: FxHashMap<usize, (String, usize)> = FxHashMap::default();
    let (mut header_cells, header_alignments) = expand_header_row_cells(header_row, &mut rowspan_carry)?;

    let mut body_rows = rows
        .map(|(section, row)| {
            // A `rowspan` ends with its section.
            if !std::ptr::eq(section, current_section) {
                rowspan_carry.clear();
                current_section = section;
            }
            expand_data_row_cells(row, &mut rowspan_carry)
        })
        .collect::<miette::Result<Vec<_>>>()?;
    // GFM allows short rows. Padding them would grow the output with rows times columns.
    for (row, _) in &mut body_rows {
        let len = row.iter().rposition(|cell| !cell.is_empty()).map_or(0, |last| last + 1);
        row.truncate(len);
    }

    // `colspan` padding doesn't widen the table, since a `colspan` can exceed the real columns.
    let column_count = body_rows
        .iter()
        .map(|(_, width)| *width)
        .fold(header_cells.len(), usize::max);
    header_cells.resize(column_count, String::new());

    let mut markdown_table = String::new();
    markdown_table.push_str("| ");
    markdown_table.push_str(&header_cells.join(" | "));
    markdown_table.push_str(" |\n");

    markdown_table.push('|');
    for i in 0..column_count {
        let align = header_alignments.get(i).unwrap_or(&Alignment::Default);
        let sep_str = match align {
            Alignment::Left => ":---",
            Alignment::Center => ":---:",
            Alignment::Right => "---:",
            Alignment::Default => "---",
        };
        markdown_table.push_str(sep_str);
        markdown_table.push('|');
    }
    markdown_table.push('\n');

    for (row_cells, _) in &body_rows {
        markdown_table.push_str("| ");
        markdown_table.push_str(&row_cells.join(" | "));
        markdown_table.push_str(" |\n");
    }
    let table_md = markdown_table.trim_end_matches('\n').to_string();
    if let Some(caption) = caption_text {
        Ok(format!("{}\n\n{}", caption, table_md))
    } else {
        Ok(table_md)
    }
}

fn process_url_for_markdown(url: &str) -> String {
    let processed_url = url.replace(" ", "%20");
    let needs_angle_brackets =
        url.is_empty() || url.contains(' ') || processed_url.contains('(') || processed_url.contains(')');
    if needs_angle_brackets {
        format!("<{}>", processed_url)
    } else {
        processed_url
    }
}

/// Whether `node` is a block of text, which a browser starts on a new line.
fn is_text_block(node: &HtmlNode) -> bool {
    const TAGS: &[&str] = &[
        "p",
        "div",
        "section",
        "article",
        "header",
        "footer",
        "figure",
        "figcaption",
        "ul",
        "ol",
        "li",
        "blockquote",
        "hgroup",
        "main",
        "nav",
        "aside",
        "details",
        "summary",
        "form",
        "fieldset",
        "legend",
        "address",
        "dl",
        "dt",
        "dd",
        "pre",
        "table",
        "tr",
        "th",
        "td",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
    ];
    matches!(node, HtmlNode::Element(el) if TAGS.contains(&el.tag_name.as_str()))
}

/// Collapses whitespace runs in text nodes and turns `<br>` into a space, leaving `<code>`
/// content untouched.
fn flatten_heading_nodes(nodes: &[HtmlNode]) -> Vec<HtmlNode> {
    nodes
        .iter()
        .map(|node| match node {
            HtmlNode::Text(text) => {
                let normalized = normalize_unicode_whitespace(text);
                let words = normalized.split_whitespace().join(" ");
                let leading = if normalized.starts_with(char::is_whitespace) {
                    " "
                } else {
                    ""
                };
                let trailing = if !words.is_empty() && normalized.ends_with(char::is_whitespace) {
                    " "
                } else {
                    ""
                };
                HtmlNode::Text(format!("{leading}{words}{trailing}"))
            }
            HtmlNode::Element(el) if el.tag_name == "br" => HtmlNode::Text(" ".to_string()),
            HtmlNode::Element(el) if el.tag_name == "code" => node.clone(),
            HtmlNode::Element(el) => HtmlNode::Element(HtmlElement {
                tag_name: el.tag_name.clone(),
                attributes: el.attributes.clone(),
                children: flatten_heading_nodes(&el.children),
            }),
            HtmlNode::Comment(_) => node.clone(),
        })
        .collect()
}

fn handle_heading_element(element: &HtmlElement) -> miette::Result<String> {
    // Headings are single-line: `<br>` becomes a space and edge whitespace is dropped.
    let children_content_str = convert_children_to_string(&flatten_heading_nodes(&element.children))?
        .trim()
        .to_string();
    let marker_level = element.tag_name[1..].parse().unwrap_or(1);
    // A `#` run at the end, after a space or alone, would be read as the heading's closing sequence.
    let words = children_content_str.trim_end_matches('#');
    if words.len() < children_content_str.len() && (words.is_empty() || words.ends_with(' ')) {
        let hashes = &children_content_str[words.len()..];
        return Ok(format!("{} {}\\{}", "#".repeat(marker_level), words, hashes));
    }
    Ok(format!("{} {}", "#".repeat(marker_level), children_content_str))
}

fn handle_paragraph_element(element: &HtmlElement) -> miette::Result<String> {
    let content = convert_children_to_string(&element.children)?;
    Ok(escape_leading_block_markers(content.trim_end()))
}

fn handle_hr_element() -> miette::Result<String> {
    Ok("---".to_string())
}

fn handle_list_element(element: &HtmlElement, options: &ConversionOptions) -> miette::Result<String> {
    convert_html_list_to_markdown(element, 0, options)
}

fn handle_blockquote_element(element: &HtmlElement, options: &ConversionOptions) -> miette::Result<String> {
    let inner_markdown = convert_nodes_to_markdown(&element.children, options)?;
    if !inner_markdown.is_empty() {
        let quoted_lines: Vec<String> = inner_markdown.lines().map(|line| format!("> {}", line)).collect();
        Ok(quoted_lines.join("\n"))
    } else {
        Ok(">".to_string())
    }
}

/// Strips the common leading whitespace (dedent) from a multi-line string.
/// Lines that are entirely whitespace are ignored when computing the minimum indent.
fn dedent(text: &str) -> String {
    let min_indent = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start().len())
        .min()
        .unwrap_or(0);
    if min_indent == 0 {
        return text.to_owned();
    }
    text.lines()
        .map(|line| {
            if line.len() >= min_indent {
                &line[min_indent..]
            } else {
                line.trim_start()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Reads a language hint from `class` (`language-x`, `lang-x`, `highlight-source-x`) or
/// `data-language`/`data-lang`. Hints that are not a single token without backticks or
/// control characters are ignored so they cannot break out of the code fence.
fn detect_code_language(element: &HtmlElement) -> Option<String> {
    let is_valid = |l: &&str| !l.is_empty() && !l.chars().any(|c| c == '`' || c.is_whitespace() || c.is_control());
    let attr = |name: &str| element.attributes.get(name).and_then(|v| v.as_deref());
    let from_class = attr("class").and_then(|classes| {
        classes.split_whitespace().find_map(|c| {
            ["language-", "lang-", "highlight-source-"]
                .iter()
                .find_map(|p| c.strip_prefix(p))
                .filter(is_valid)
        })
    });
    from_class
        .or_else(|| attr("data-language").filter(is_valid))
        .or_else(|| attr("data-lang").filter(is_valid))
        .map(str::to_string)
}

fn handle_pre_element(element: &HtmlElement, _options: &ConversionOptions) -> miette::Result<String> {
    // Find <code> among children, skipping leading whitespace-only text nodes.
    let code_child = element.children.iter().find_map(|n| {
        if let HtmlNode::Element(el) = n
            && el.tag_name == "code"
        {
            Some(el)
        } else {
            None
        }
    });
    let lang_specifier = code_child
        .and_then(detect_code_language)
        .or_else(|| detect_code_language(element))
        .unwrap_or_default();
    let text_content = if let Some(code_element) = code_child {
        // Extract code content plus any sibling text nodes outside <code> (e.g. <pre><code>…</code>\nextra</pre>).
        let mut text = extract_text_from_pre_children(&code_element.children);
        let non_code: Vec<&HtmlNode> = element
            .children
            .iter()
            .filter(|n| !matches!(n, HtmlNode::Element(el) if el.tag_name == "code"))
            .collect();
        text.push_str(&extract_text_from_pre_children(
            non_code.iter().copied().cloned().collect::<Vec<_>>().as_slice(),
        ));
        text
    } else {
        extract_text_from_pre_children(&element.children)
    };

    let text_content = text_content.strip_prefix('\n').unwrap_or(&text_content);
    let text_content = dedent(text_content.trim_end_matches('\n'));
    Ok(fenced_block(&lang_specifier, &text_content))
}

/// Returns true if `element` contains a nested `<table>`, which GFM tables can't represent.
fn contains_nested_table(element: &HtmlElement) -> bool {
    element.children.iter().any(|child| match child {
        HtmlNode::Element(el) => el.tag_name == "table" || contains_nested_table(el),
        _ => false,
    })
}

const VOID_HTML_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr",
];

fn escape_html_text(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn escape_html_attr_value(s: &str) -> String {
    escape_html_text(s).replace('"', "&quot;")
}

/// Serializes back to HTML; used as a fallback for constructs markdown can't represent (e.g. nested tables).
fn html_element_to_html(element: &HtmlElement) -> String {
    let mut attr_keys: Vec<&String> = element.attributes.keys().collect();
    attr_keys.sort();
    let attrs_str = attr_keys
        .into_iter()
        .map(|key| match &element.attributes[key] {
            Some(value) => format!(" {}=\"{}\"", key, escape_html_attr_value(value)),
            None => format!(" {}", key),
        })
        .collect::<String>();

    if VOID_HTML_ELEMENTS.contains(&element.tag_name.as_str()) {
        return format!("<{}{}>", element.tag_name, attrs_str);
    }

    let inner = html_nodes_to_html(&element.children);
    format!("<{}{}>{}</{}>", element.tag_name, attrs_str, inner, element.tag_name)
}

fn html_nodes_to_html(nodes: &[HtmlNode]) -> String {
    nodes
        .iter()
        .map(|node| match node {
            HtmlNode::Text(text) => escape_html_text(text),
            HtmlNode::Element(el) => html_element_to_html(el),
            HtmlNode::Comment(text) => format!("<!--{}-->", text),
        })
        .collect::<String>()
}

fn handle_table_element(element: &HtmlElement, _options: &ConversionOptions) -> miette::Result<String> {
    if contains_nested_table(element) {
        return Ok(html_element_to_html(element));
    }
    convert_html_table_to_markdown(element)
}

fn handle_dl_element(element: &HtmlElement, options: &ConversionOptions) -> miette::Result<String> {
    let mut dl_content_parts = Vec::new();
    for child_node in &element.children {
        match child_node {
            HtmlNode::Element(dt_el) if dt_el.tag_name == "dt" => {
                let dt_text = convert_children_to_string(&dt_el.children)?;
                let dt_trimmed = dt_text.trim();
                // Avoid double-bold when <dt> already contains <strong>
                let dt_formatted = if dt_trimmed.starts_with("**") && dt_trimmed.ends_with("**") {
                    dt_trimmed.to_string()
                } else {
                    format!("**{}**", dt_trimmed)
                };
                dl_content_parts.push(dt_formatted);
            }
            HtmlNode::Element(dd_el) if dd_el.tag_name == "dd" => {
                let dd_markdown_block = convert_nodes_to_markdown(&dd_el.children, options)?;
                if !dd_markdown_block.is_empty() {
                    let indented_dd_lines: Vec<String> =
                        dd_markdown_block.lines().map(|line| format!("  {}", line)).collect();
                    dl_content_parts.push(indented_dd_lines.join("\n"));
                }
            }
            HtmlNode::Text(text) if text.trim().is_empty() => {}
            HtmlNode::Comment(_) => {}
            _ => {
                let unexpected_block = convert_nodes_to_markdown(std::slice::from_ref(child_node), options)?;
                if !unexpected_block.is_empty() {
                    dl_content_parts.push(unexpected_block);
                }
            }
        }
    }
    if !dl_content_parts.is_empty() {
        Ok(dl_content_parts.join("\n"))
    } else {
        Ok("".to_string())
    }
}

/// Converts a `<select>`'s `<option>`/`<optgroup>` children into a task-list, reusing the
/// same `[x]`/`[ ]` marker convention as checkbox/radio `<input>`s.
fn handle_select_element(element: &HtmlElement) -> miette::Result<String> {
    let mut items = Vec::new();
    collect_select_options(&element.children, &mut items, 0)?;
    Ok(items.join("\n"))
}

fn collect_select_options(nodes: &[HtmlNode], items: &mut Vec<String>, indent_level: usize) -> miette::Result<()> {
    let indent = "    ".repeat(indent_level);
    for node in nodes {
        if let HtmlNode::Element(el) = node {
            match el.tag_name.as_str() {
                "option" => {
                    let text = convert_children_to_string(&el.children)?;
                    let text = text.trim();
                    let label = if !text.is_empty() {
                        text.to_string()
                    } else if let Some(Some(label_attr)) = el.attributes.get("label") {
                        label_attr.clone()
                    } else {
                        String::new()
                    };
                    if label.is_empty() {
                        continue;
                    }
                    let marker = if el.attributes.contains_key("selected") {
                        "[x]"
                    } else {
                        "[ ]"
                    };
                    items.push(format!("{}* {} {}", indent, marker, label));
                }
                "optgroup" => {
                    if let Some(Some(group_label)) = el.attributes.get("label")
                        && !group_label.is_empty()
                    {
                        items.push(format!("{}* **{}**", indent, group_label));
                    }
                    collect_select_options(&el.children, items, indent_level + 1)?;
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Converts `<textarea>` content to a fenced code block, mirroring `<pre>` since a
/// textarea's value is verbatim, whitespace-significant text.
fn handle_textarea_element(element: &HtmlElement) -> miette::Result<String> {
    let text_content = extract_text_from_pre_children(&element.children);
    let text_content = text_content.strip_prefix('\n').unwrap_or(&text_content);
    let text_content = dedent(text_content.trim_end_matches('\n'));
    if text_content.trim().is_empty() {
        return Ok(String::new());
    }
    Ok(fenced_block("", &text_content))
}

fn handle_script_element(element: &HtmlElement, options: &ConversionOptions) -> miette::Result<Option<String>> {
    if options.extract_scripts_as_code_blocks {
        if element.attributes.get("src").and_then(|opt| opt.as_ref()).is_none() {
            let type_attr = element
                .attributes
                .get("type")
                .and_then(|opt| opt.as_ref())
                .map(|s| s.to_lowercase());
            let lang_specifier = match type_attr.as_deref() {
                Some("text/javascript") | Some("application/javascript") | Some("module") => "javascript".to_string(),
                Some("application/json") | Some("application/ld+json") => "json".to_string(),
                _ => "".to_string(),
            };
            let mut script_content = extract_text_from_pre_children(&element.children);
            if script_content.starts_with('\n') {
                script_content.remove(0);
            }
            let final_content = script_content.trim_end_matches('\n');
            Ok(Some(fenced_block(&lang_specifier, final_content)))
        } else {
            Ok(None)
        }
    } else {
        Ok(None)
    }
}

/// Removes `srcdoc` from every iframe in `nodes`.
fn remove_srcdoc(nodes: &mut [HtmlNode]) {
    for node in nodes {
        if let HtmlNode::Element(element) = node {
            element.attributes.remove("srcdoc");
            remove_srcdoc(&mut element.children);
        }
    }
}

/// Converts an iframe's `srcdoc` HTML to Markdown. Browsers prefer `srcdoc` over `src`.
///
/// A `srcdoc` inside a `srcdoc` is ignored, since each one would restart the nesting limit.
fn handle_iframe_srcdoc(element: &HtmlElement, options: &ConversionOptions) -> miette::Result<Option<String>> {
    if element.tag_name != "iframe" {
        return Ok(None);
    }

    let Some(Some(srcdoc)) = element.attributes.get("srcdoc") else {
        return Ok(None);
    };

    if srcdoc.trim().is_empty() {
        return Ok(None);
    }

    let doc = parse_html_document_for_markdown(srcdoc, options.extract_scripts_as_code_blocks);

    let root = doc
        .elements()
        .find(|el| el.name() == "body")
        .unwrap_or_else(|| doc.root_element());

    let mut nodes = map_nodes_to_html_nodes(root.node().children(), noise::is_noise);
    remove_srcdoc(&mut nodes);
    let md = convert_nodes_to_markdown(&nodes, options)?;

    Ok(if md.trim().is_empty() { None } else { Some(md) })
}

fn handle_embedded_content_element(element: &HtmlElement) -> miette::Result<Option<String>> {
    let tag_name = element.tag_name.as_str();
    let mut src_url: Option<String> = None;
    let mut additional_info = String::new();
    match tag_name {
        "iframe" => {
            let src = element.attributes.get("src").and_then(|opt| opt.as_ref().cloned());
            if let Some(ref s) = src
                && let Some((description, canonical_url)) = detect_embed(s)
            {
                return Ok(Some(format!("[{}]({})", description, canonical_url)));
            }
            src_url = src;
        }
        "embed" => src_url = element.attributes.get("src").and_then(|opt| opt.as_ref().cloned()),
        "video" | "audio" => {
            src_url = element.attributes.get("src").and_then(|opt| opt.as_ref().cloned());
            if src_url.is_none() {
                for child_node in &element.children {
                    if let HtmlNode::Element(source_el) = child_node
                        && source_el.tag_name == "source"
                        && let Some(Some(s_src)) = source_el.attributes.get("src")
                    {
                        src_url = Some(s_src.clone());
                        break;
                    }
                }
            }
            if tag_name == "video"
                && let Some(Some(poster_url)) = element.attributes.get("poster")
                && !poster_url.is_empty()
            {
                additional_info = format!(" (Poster: {})", poster_url);
            }
        }
        "object" => src_url = element.attributes.get("data").and_then(|opt| opt.as_ref().cloned()),
        _ => {}
    }
    if let Some(url) = src_url {
        if !url.is_empty() {
            let title_val_opt = element.attributes.get("title").and_then(|opt| opt.as_ref());
            let final_description_text = match title_val_opt {
                Some(title_str) if !title_str.is_empty() => title_str.clone(),
                _ => match tag_name {
                    "iframe" => "Embedded Iframe".to_string(),
                    "video" => "Video".to_string(),
                    "audio" => "Audio".to_string(),
                    "embed" => "Embedded Content".to_string(),
                    "object" => "Embedded Object".to_string(),
                    _ => "Embedded Resource".to_string(),
                },
            };
            let title_md_part = title_val_opt
                .filter(|t_str| !t_str.is_empty())
                .map(|t_str| format!(" \"{}\"", t_str.replace('"', "\\\"")))
                .unwrap_or_default();
            Ok(Some(format!(
                "[{}]({}{}){}",
                final_description_text, url, title_md_part, additional_info
            )))
        } else {
            Ok(None)
        }
    } else {
        Ok(None)
    }
}

fn handle_svg_element(element: &HtmlElement) -> miette::Result<String> {
    let mut title_text: Option<String> = None;
    for child_node in &element.children {
        if let HtmlNode::Element(title_el) = child_node
            && title_el.tag_name == "title"
        {
            let extracted_title = convert_children_to_string(&title_el.children)?;
            let trimmed_title = extracted_title.trim();
            if !trimmed_title.is_empty() {
                title_text = Some(trimmed_title.to_string());
            }
            break;
        }
    }

    if let Some(title) = title_text {
        Ok(format!("SVG: {}", title))
    } else {
        Ok("SVG Image".to_string())
    }
}

fn convert_html_list_to_markdown(
    list_element: &HtmlElement,
    indent_level: usize,
    options: &ConversionOptions,
) -> miette::Result<String> {
    let mut markdown_items = Vec::new();
    let mut loose = false;
    let base_indent = "    ".repeat(indent_level);
    let mut current_list_number = if list_element.tag_name == "ol" {
        list_element
            .attributes
            .get("start")
            .and_then(|opt_val| opt_val.as_ref())
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(1)
    } else {
        0
    };

    for node in &list_element.children {
        if let HtmlNode::Element(li_element) = node {
            if li_element.tag_name == "li" {
                let marker_prefix = match list_element.tag_name.as_str() {
                    "ul" => "* ".to_string(),
                    "ol" => {
                        let m = format!("{}. ", current_list_number);
                        current_list_number += 1;
                        m
                    }
                    _ => {
                        return Err(miette!("Unexpected list tag name: {}", list_element.tag_name,));
                    }
                };
                let li_content_markdown = convert_nodes_to_markdown(&li_element.children, options)?;
                if li_content_markdown.is_empty() {
                    markdown_items.push(format!("{}{}", base_indent, marker_prefix));
                } else {
                    let continuation_indent = " ".repeat(marker_prefix.len());
                    let lines: Vec<&str> = li_content_markdown.lines().collect();
                    let mut fence = FenceTracker::default();
                    let mut item_lines: Vec<String> = Vec::new();
                    for (i, line) in lines.iter().enumerate() {
                        fence.feed(line);
                        let in_fence = fence.in_fence();
                        if line.trim().is_empty() {
                            // Leading blank lines (e.g. from `<br>`) must not displace the marker.
                            if item_lines.is_empty() {
                                continue;
                            }
                            // A blank line before a nested list keeps the item tight; before
                            // other blocks (e.g. a second paragraph) it makes the list loose.
                            let next = lines[i + 1..].iter().find(|l| !l.trim().is_empty());
                            if !in_fence && next.is_none_or(|l| is_list_marker_line(l)) {
                                continue;
                            }
                            if !in_fence && next.is_some_and(|l| !l.trim_start().starts_with("```")) {
                                loose = true;
                            }
                            item_lines.push(String::new());
                        } else if item_lines.is_empty() {
                            item_lines.push(format!("{}{}{}", base_indent, marker_prefix, line));
                        } else {
                            item_lines.push(format!("{}{}{}", base_indent, continuation_indent, line));
                        }
                    }
                    if item_lines.is_empty() {
                        item_lines.push(format!("{}{}", base_indent, marker_prefix));
                    }
                    markdown_items.push(item_lines.join("\n"));
                }
            }
        } else if let HtmlNode::Text(text_content) = node
            && !text_content.trim().is_empty()
        {
        }
    }
    let separator = if loose { "\n\n" } else { "\n" };
    Ok(markdown_items
        .iter()
        .filter(|item| !item.trim().is_empty())
        .join(separator))
}

/// Returns true if the line starts (after indentation) with a bullet or ordered list marker.
fn is_list_marker_line(line: &str) -> bool {
    let t = line.trim_start();
    if t.starts_with("* ") {
        return true;
    }
    let digits = t.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && t[digits..].starts_with(". ")
}

pub fn convert_children_to_string(nodes: &[HtmlNode]) -> miette::Result<String> {
    convert_children_to_string_impl(nodes, Escape::Text)
}

/// How the text of inline nodes is escaped, by where it stands.
#[derive(Clone, Copy, PartialEq)]
enum Escape {
    Text,
    /// A link holds no other link, so a bare URL in it is text.
    LinkText,
    /// Inside `<code>` the content is already verbatim.
    Verbatim,
}

impl Escape {
    fn apply(self, text: &str) -> String {
        match self {
            Escape::Text => escape_markdown_inline_keeping_urls(text),
            Escape::LinkText => escape_markdown_inline(text),
            Escape::Verbatim => text.to_string(),
        }
    }
}

/// Converts inline HTML nodes to markdown.
fn convert_children_to_string_impl(nodes: &[HtmlNode], escape: Escape) -> miette::Result<String> {
    let mut parts: Vec<String> = Vec::new();
    // Delimiter of the emphasis pushed by the previous node, to merge adjacent siblings.
    let mut prev_emphasis: Option<&str> = None;
    for (i, node) in nodes.iter().enumerate() {
        // Blocks that share one line, as in `<a><h3>Title</h3><p>Text</p></a>`, keep their words apart.
        if i > 0
            && (is_text_block(node) || is_text_block(&nodes[i - 1]))
            && parts.last().is_some_and(|part| !part.ends_with(char::is_whitespace))
        {
            parts.push(" ".to_string());
        }
        let last_emphasis = prev_emphasis.take();
        match node {
            HtmlNode::Text(text) => {
                let normalized = normalize_unicode_whitespace(&escape.apply(text));
                let trimmed = normalized.trim_start_matches('\n').trim_end_matches('\n');
                // Collapse internal newline+whitespace sequences (HTML whitespace collapsing).
                let collapsed = if trimmed.contains('\n') {
                    let leading_space = trimmed.starts_with(' ');
                    let trailing_space = trimmed.ends_with(' ');
                    let inner = trimmed
                        .split('\n')
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ");
                    match (leading_space, trailing_space) {
                        (true, true) => format!(" {} ", inner),
                        (true, false) => format!(" {}", inner),
                        (false, true) => format!("{} ", inner),
                        (false, false) => inner,
                    }
                } else {
                    let trimmed = if trimmed.starts_with(' ') {
                        format!(" {}", trimmed.trim_start())
                    } else {
                        trimmed.to_owned()
                    };
                    if trimmed.ends_with(' ') {
                        format!("{} ", trimmed.trim_end())
                    } else {
                        trimmed
                    }
                };
                parts.push(collapsed);
            }
            HtmlNode::Element(element) if element.tag_name == "code" => {
                let raw_text = convert_children_to_string_impl(&element.children, Escape::Verbatim)?;
                // A line of its own would get a block-marker backslash, which code keeps as content.
                parts.push(wrap_code_span(&raw_text.replace("  \n", " ")));
            }
            HtmlNode::Element(element) => {
                let is_link = element.tag_name == "a" && matches!(element.attributes.get("href"), Some(Some(_)));
                let escape = if is_link && escape == Escape::Text {
                    Escape::LinkText
                } else {
                    escape
                };
                // Ruby converts its children itself; doing it twice is exponential in the nesting.
                let link_text = if element.tag_name == "ruby" {
                    String::new()
                } else {
                    convert_children_to_string_impl(&element.children, escape)?
                };
                match element.tag_name.as_str() {
                    "strong" | "b" => {
                        let wrapped = wrap_with_delimiter(&link_text, "**");
                        if !wrapped.is_empty() {
                            push_emphasis(&mut parts, wrapped, "**", last_emphasis);
                            prev_emphasis = Some("**");
                        }
                    }
                    "em" | "i" => {
                        let wrapped = wrap_with_delimiter(&link_text, "*");
                        if !wrapped.is_empty() {
                            push_emphasis(&mut parts, wrapped, "*", last_emphasis);
                            prev_emphasis = Some("*");
                        }
                    }
                    "a" => {
                        if let Some(Some(href)) = element.attributes.get("href") {
                            let title_part = element
                                .attributes
                                .get("title")
                                .and_then(|opt_title| opt_title.as_ref())
                                .filter(|title_str| !title_str.is_empty())
                                .map(|title_str| format!(" \"{}\"", title_str.replace('"', "\\\"")))
                                .unwrap_or_default();
                            let processed_href = process_url_for_markdown(href);
                            // Icon-only links (no text, no image) carry no content.
                            if link_text.trim().is_empty() {
                                continue;
                            }
                            parts.push(format!(
                                "[{}]({}{})",
                                link_text.split('\n').map(str::trim).filter(|l| !l.is_empty()).join(" "),
                                processed_href,
                                title_part
                            ));
                        } else if !link_text.is_empty() {
                            parts.push(link_text);
                        }
                    }
                    "br" => parts.push("  \n".to_string()),
                    "img" => {
                        if let Some(Some(src_url)) = element.attributes.get("src")
                            && !src_url.is_empty()
                        {
                            let alt_text = element
                                .attributes
                                .get("alt")
                                .and_then(|opt_alt| opt_alt.as_ref())
                                .map(|s| escape_markdown_inline(s))
                                .unwrap_or_default();
                            let title_part = element
                                .attributes
                                .get("title")
                                .and_then(|opt_title| opt_title.as_ref())
                                .filter(|title_str| !title_str.is_empty())
                                .map(|title_str| format!(" \"{}\"", title_str.replace('"', "\\\"")))
                                .unwrap_or_default();
                            let processed_src = process_url_for_markdown(src_url);
                            parts.push(format!("![{}]({}{})", alt_text, processed_src, title_part));
                        }
                    }
                    "input" => {
                        // Skip inputs used as CSS toggle triggers (not actual form inputs)
                        if !is_ui_toggle(element) {
                            // No `type` attribute defaults to "text" per the HTML spec.
                            let type_attr = element
                                .attributes
                                .get("type")
                                .and_then(|opt| opt.as_deref())
                                .unwrap_or("text")
                                .to_lowercase();
                            match type_attr.as_str() {
                                "checkbox" | "radio" => {
                                    if element.attributes.contains_key("checked") {
                                        parts.push("[x] ".to_string());
                                    } else {
                                        parts.push("[ ] ".to_string());
                                    }
                                }
                                // No meaningful textual content to surface.
                                "hidden" | "file" | "image" => {}
                                _ => {
                                    if let Some(Some(value)) = element.attributes.get("value")
                                        && !value.is_empty()
                                    {
                                        parts.push(value.clone());
                                    } else if let Some(Some(placeholder)) = element.attributes.get("placeholder")
                                        && !placeholder.is_empty()
                                    {
                                        parts.push(format!("_{}_", placeholder));
                                    }
                                }
                            }
                        }
                    }
                    "s" | "strike" | "del" => {
                        let wrapped = wrap_with_delimiter(&link_text, "~~");
                        if !wrapped.is_empty() {
                            parts.push(wrapped);
                        }
                    }
                    "kbd" => parts.push(format!("<kbd>{}</kbd>", link_text)),
                    "u" => {
                        parts.push(format!("<u>{}</u>", link_text));
                    }
                    "sub" => parts.push(format!("<sub>{}</sub>", link_text)),
                    "sup" => parts.push(format!("<sup>{}</sup>", link_text)),
                    "q" => {
                        if !link_text.is_empty() {
                            parts.push(format!("\"{}\"", link_text));
                        }
                    }
                    "cite" => {
                        let wrapped = wrap_with_delimiter(&link_text, "*");
                        if !wrapped.is_empty() {
                            parts.push(wrapped);
                        }
                    }
                    "ins" => {
                        if !link_text.is_empty() {
                            parts.push(link_text);
                        }
                    }
                    "mark" => parts.push(format!("<mark>{}</mark>", link_text)),
                    "summary" => {
                        let wrapped = wrap_with_delimiter(&link_text, "**");
                        if !wrapped.is_empty() {
                            parts.push(wrapped);
                        }
                    }
                    "abbr" => {
                        if !link_text.is_empty() {
                            if let Some(Some(title)) = element.attributes.get("title")
                                && !title.is_empty()
                            {
                                parts.push(format!("{} ({})", link_text, title));
                            } else {
                                parts.push(link_text);
                            }
                        }
                    }
                    "picture" => parts.push(link_text),
                    "ruby" => {
                        let mut base = String::new();
                        let mut annotation = String::new();
                        for child in &element.children {
                            match child {
                                HtmlNode::Text(t) => base.push_str(&escape.apply(t)),
                                HtmlNode::Element(el) if el.tag_name == "rt" => {
                                    annotation.push_str(&convert_children_to_string_impl(&el.children, escape)?);
                                }
                                HtmlNode::Element(el) if el.tag_name == "rp" => {}
                                HtmlNode::Element(el) => {
                                    base.push_str(&convert_children_to_string_impl(&el.children, escape)?);
                                }
                                HtmlNode::Comment(_) => {}
                            }
                        }
                        let base = base.trim();
                        let annotation = annotation.trim();
                        if !annotation.is_empty() {
                            parts.push(format!("{}({})", base, annotation));
                        } else if !base.is_empty() {
                            parts.push(base.to_string());
                        }
                    }
                    "dfn" => {
                        let wrapped = wrap_with_delimiter(&link_text, "*");
                        if !wrapped.is_empty() {
                            parts.push(wrapped);
                        }
                    }
                    "time" | "small" | "bdi" => {
                        if !link_text.is_empty() {
                            parts.push(link_text);
                        }
                    }
                    "span" => parts.push(link_text),
                    "style" | "script" => {} // skip
                    name if noise::is_skipped_tag(name) => {}
                    _ => parts.push(link_text),
                }
            }
            HtmlNode::Comment(_) => {}
        }
    }
    let joined = parts.join("");
    // Inside `<code>` the text is verbatim.
    Ok(if escape != Escape::Verbatim {
        collapse_redundant_spaces(&joined)
    } else {
        joined
    })
}

/// Pushes `wrapped` emphasis, merging it into the previous part when that was the same
/// emphasis (`<em>a</em><em>b</em>` -> `*ab*`) so delimiters don't collide.
fn push_emphasis(parts: &mut Vec<String>, wrapped: String, delimiter: &str, last_emphasis: Option<&str>) {
    if last_emphasis == Some(delimiter)
        && let Some(last) = parts.last_mut()
        && last.ends_with(delimiter)
        && wrapped.starts_with(delimiter)
    {
        last.truncate(last.len() - delimiter.len());
        last.push_str(&wrapped[delimiter.len()..]);
    } else {
        parts.push(wrapped);
    }
}

/// Collapses runs of 2+ spaces to one (HTML whitespace collapsing), except before a
/// newline where they form a meaningful CommonMark hard line break, and inside code spans.
fn collapse_redundant_spaces(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut result = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '`' && (i == 0 || chars[i - 1] != '\\') {
            let mut j = i;
            while j < chars.len() && chars[j] == '`' {
                j += 1;
            }
            let fence_len = j - i;
            // Find the closing backtick run of the same length; copy the span verbatim.
            let mut k = j;
            let mut close = None;
            while k < chars.len() {
                if chars[k] == '`' {
                    let start = k;
                    while k < chars.len() && chars[k] == '`' {
                        k += 1;
                    }
                    if k - start == fence_len {
                        close = Some(k);
                        break;
                    }
                } else {
                    k += 1;
                }
            }
            let end = close.unwrap_or(j);
            result.extend(&chars[i..end]);
            i = end;
        } else if chars[i] == ' ' {
            let mut j = i;
            while j < chars.len() && chars[j] == ' ' {
                j += 1;
            }
            let run_len = j - i;
            if run_len >= 2 && chars.get(j) == Some(&'\n') {
                result.extend(std::iter::repeat_n(' ', run_len));
            } else {
                result.push(' ');
            }
            i = j;
        } else {
            result.push(chars[i]);
            i += 1;
        }
    }
    result
}

/// Returns true if the element is a CSS-only UI widget (dropdown or tab switcher).
///
/// Two patterns are detected:
/// 1. A direct child `<input>` with `role="button"` or `aria-haspopup`, used for CSS dropdowns
///    (e.g., Wikipedia's language switcher).
/// 2. All direct children are `<input>` or `<label>` elements, used for CSS-only tabs/toggles
///    (e.g., tab bars built with radio inputs and labels).
fn is_css_dropdown_widget(element: &HtmlElement) -> bool {
    // Pattern 1: checkbox/radio used as dropdown toggle trigger
    let has_toggle_input = element
        .children
        .iter()
        .any(|child| matches!(child, HtmlNode::Element(el) if el.tag_name == "input" && is_ui_toggle(el)));
    if has_toggle_input {
        return true;
    }

    // Pattern 2: CSS tab/toggle widget built from alternating <input> and <label> siblings.
    // Both element types must be present; a lone <input> (e.g. standalone checkbox) is not a widget.
    let has_any_input = element
        .children
        .iter()
        .any(|child| matches!(child, HtmlNode::Element(el) if el.tag_name == "input"));
    let has_any_label = element
        .children
        .iter()
        .any(|child| matches!(child, HtmlNode::Element(el) if el.tag_name == "label"));
    if has_any_input && has_any_label {
        return element.children.iter().all(|child| match child {
            HtmlNode::Text(t) => t.trim().is_empty(),
            HtmlNode::Comment(_) => true,
            HtmlNode::Element(el) => matches!(el.tag_name.as_str(), "input" | "label"),
        });
    }

    false
}

/// Returns true if the element wraps a heading with only auxiliary UI siblings.
/// In this pattern (e.g., Wikipedia's `<div class="mw-heading">`), the heading is the
/// meaningful content and the siblings are UI chrome (edit links, toggle buttons, etc.).
fn is_heading_with_aux_siblings(element: &HtmlElement) -> bool {
    let has_heading = element.children.iter().any(|child| {
        matches!(child, HtmlNode::Element(el)
            if matches!(el.tag_name.as_str(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6"))
    });
    if !has_heading {
        return false;
    }
    element.children.iter().all(|child| match child {
        HtmlNode::Text(t) => t.trim().is_empty(),
        HtmlNode::Comment(_) => true,
        HtmlNode::Element(el) => matches!(
            el.tag_name.as_str(),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "span" | "input" | "label" | "button"
        ),
    })
}

pub fn convert_nodes_to_markdown(nodes: &[HtmlNode], options: &ConversionOptions) -> miette::Result<String> {
    let mut markdown_blocks: Vec<MarkdownBlock> = Vec::new();
    for node in nodes {
        match node {
            HtmlNode::Text(text) => {
                if !text.trim().is_empty() {
                    let escaped = escape_leading_block_markers(&escape_markdown_inline_keeping_urls(text));
                    markdown_blocks.push((escaped, true));
                } else if !text.is_empty() && markdown_blocks.last().is_some_and(|b| b.1) {
                    // Whitespace between inline siblings is significant (`<b>a</b> <i>b</i>`).
                    markdown_blocks.push((" ".to_string(), true));
                }
            }
            HtmlNode::Element(element) => {
                match element.tag_name.as_str() {
                    name if noise::is_skipped_tag(name) => {}
                    "html" | "head" | "header" | "footer" | "body" | "div" | "main" | "article" | "section"
                    | "hgroup" | "details" | "figure" | "form" | "fieldset" => {
                        if is_css_dropdown_widget(element) {
                            // Skip CSS-only dropdown widgets (language switchers, nav menus, etc.)
                        } else if is_heading_with_aux_siblings(element) {
                            // Heading wrapper div: only extract the heading, drop UI chrome siblings
                            for child in &element.children {
                                if let HtmlNode::Element(el) = child
                                    && matches!(el.tag_name.as_str(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
                                {
                                    markdown_blocks.push((handle_heading_element(el)?, false));
                                }
                            }
                        } else {
                            let markdown_block = convert_nodes_to_markdown(&element.children, options)?;
                            if !markdown_block.is_empty() {
                                markdown_blocks.push((markdown_block, false));
                            }
                        }
                    }
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        markdown_blocks.push((handle_heading_element(element)?, false))
                    }
                    "p" => markdown_blocks.push((handle_paragraph_element(element)?, false)),
                    "hr" => markdown_blocks.push((handle_hr_element()?, false)),
                    "ul" | "ol" => markdown_blocks.push((handle_list_element(element, options)?, false)),
                    "blockquote" => markdown_blocks.push((handle_blockquote_element(element, options)?, false)),
                    "pre" => markdown_blocks.push((handle_pre_element(element, options)?, false)),
                    "table" => {
                        let table_md = handle_table_element(element, options)?;
                        if !table_md.is_empty() {
                            markdown_blocks.push((table_md, false));
                        }
                    }
                    "dl" => {
                        let dl_md = handle_dl_element(element, options)?;
                        if !dl_md.is_empty() {
                            markdown_blocks.push((dl_md, false));
                        }
                    }
                    "select" => {
                        let select_md = handle_select_element(element)?;
                        if !select_md.is_empty() {
                            markdown_blocks.push((select_md, false));
                        }
                    }
                    "textarea" => {
                        let textarea_md = handle_textarea_element(element)?;
                        if !textarea_md.is_empty() {
                            markdown_blocks.push((textarea_md, false));
                        }
                    }
                    "legend" => {
                        let legend_text = convert_children_to_string(&element.children)?;
                        let legend_text = legend_text.trim();
                        if !legend_text.is_empty() {
                            markdown_blocks.push((format!("**{}**", legend_text), false));
                        }
                    }
                    "summary" => {
                        let summary_text = convert_children_to_string(&element.children)?;
                        if !summary_text.is_empty() {
                            markdown_blocks.push((format!("**{}**", summary_text.trim()), false));
                        }
                    }
                    "figcaption" => {
                        let caption = handle_paragraph_element(element)?;
                        if !caption.is_empty() {
                            markdown_blocks.push((caption, false));
                        }
                    }
                    "address" => {
                        let content = convert_children_to_string(&element.children)?;
                        if !content.is_empty() {
                            markdown_blocks.push((format!("*{}*", content.trim()), false));
                        }
                    }
                    "script" => {
                        if let Some(script_md) = handle_script_element(element, options)? {
                            markdown_blocks.push((script_md, false));
                        }
                    }
                    "style" | "title" => { /* Metadata tags are ignored; title is handled at the top level */ }
                    "iframe" | "video" | "audio" | "embed" | "object" => {
                        if let Some(srcdoc_md) = handle_iframe_srcdoc(element, options)? {
                            markdown_blocks.push((srcdoc_md, false));
                        } else if let Some(embed_md) = handle_embedded_content_element(element)? {
                            markdown_blocks.push((embed_md, false));
                        }
                    }
                    "svg" => markdown_blocks.push((handle_svg_element(element)?, false)),
                    "a" => {
                        // <a> without href is used as a transparent section container in some HTML.
                        // Treat it as a block pass-through in that case so block children are preserved.
                        if element.attributes.get("href").and_then(|v| v.as_deref()).is_some() {
                            let inline_md = convert_children_to_string(&[HtmlNode::Element(element.clone())])?;
                            if !inline_md.is_empty() {
                                markdown_blocks.push((inline_md.trim().to_string(), true));
                            }
                        } else {
                            let block_md = convert_nodes_to_markdown(&element.children, options)?;
                            if !block_md.is_empty() {
                                markdown_blocks.push((block_md, false));
                            }
                        }
                    }
                    "br" => {
                        // Hard line break: must not be trimmed or it becomes empty.
                        markdown_blocks.push(("  \n".to_string(), true));
                    }
                    "strong" | "b" | "em" | "i" | "code" | "span" | "img" | "input" | "s" | "strike" | "del"
                    | "kbd" | "sub" | "sup" | "q" | "cite" | "mark" | "abbr" | "picture" | "ruby" | "dfn" | "time"
                    | "small" | "bdi" => {
                        let inline_md = convert_children_to_string(&[HtmlNode::Element(element.clone())])?;
                        if inline_md.trim().is_empty() {
                            if !inline_md.is_empty() && markdown_blocks.last().is_some_and(|b| b.1) {
                                markdown_blocks.push((" ".to_string(), true));
                            }
                        } else {
                            markdown_blocks.push((inline_md.trim().to_string(), true));
                        }
                    }
                    _ => {
                        // Unknown/custom elements (e.g. <astro-island>, <button>, web components):
                        // recurse as blocks so any block-level children are preserved correctly.
                        let block_md = convert_nodes_to_markdown(&element.children, options)?;
                        if !block_md.is_empty() {
                            markdown_blocks.push((block_md, false));
                        }
                    }
                }
            }
            HtmlNode::Comment(_) => {}
        }
    }

    let mut result = String::new();

    for (i, (block_content, is_inline)) in markdown_blocks.iter().enumerate() {
        // Inline content following a block (e.g. text after a nested <div>) starts a new paragraph.
        if *is_inline && i > 0 && !markdown_blocks[i - 1].1 && !result.is_empty() && !result.ends_with('\n') {
            result.truncate(result.trim_end_matches(' ').len());
            result.push_str("\n\n");
        }
        if !is_inline && i > 0 && result.ends_with(' ') {
            result.truncate(result.trim_end_matches(' ').len());
        }
        if !is_inline
            && i > 0
            && !block_content.is_empty()
            && !result.ends_with("\n\n")
            && !result.ends_with("```\n")
            && !result.ends_with(">\n")
            && !result.ends_with("  \n")
        {
            if !(result.ends_with('\n') && block_content.starts_with('\n')) {
                // Avoid \n\n\n if prev ends with \n and current starts with \n
                result.push_str("\n\n");
            } else if !result.ends_with('\n') {
                result.push_str("\n\n");
            }
        }

        let after_block = i > 0 && !markdown_blocks[i - 1].1;
        result.push_str(if *is_inline && !after_block {
            block_content
        } else {
            block_content.trim_start()
        });
    }

    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;
    use rustc_hash::FxHashMap;
    fn text_node(text: &str) -> HtmlNode {
        HtmlNode::Text(text.to_string())
    }

    fn element_node(tag: &str, children: Vec<HtmlNode>) -> HtmlNode {
        HtmlNode::Element(HtmlElement {
            tag_name: tag.to_string(),
            attributes: FxHashMap::default(),
            children,
        })
    }

    #[rstest]
    #[case(
        vec![element_node("p", vec![text_node("Hello, world!")])],
        "Hello, world!"
    )]
    #[case(
        vec![element_node("h2", vec![text_node("Title")])],
        "## Title"
    )]
    #[case(
        vec![element_node(
            "p",
            vec![
                element_node("strong", vec![text_node("Bold")]),
                text_node(" and "),
                element_node("em", vec![text_node("Italic")]),
            ],
        )],
        "**Bold** and *Italic*"
    )]
    #[case(
        vec![element_node(
            "p",
            vec![
                element_node("b", vec![text_node("Bold")]),
                text_node(" and "),
                element_node("i", vec![text_node("Italic")]),
                text_node(" and "),
                element_node("b", vec![element_node("i", vec![text_node("Both")])]),
            ],
        )],
        "**Bold** and *Italic* and ***Both***"
    )]
    #[case(
        {
            let mut node = element_node("a", vec![text_node("link")]);
            if let HtmlNode::Element(ref mut el) = node {
                el.attributes.insert("href".to_string(), Some("https://example.com".to_string()));
            }
            vec![node]
        },
        "[link](https://example.com)"
    )]
    #[case(
        vec![element_node(
            "ul",
            vec![
                element_node("li", vec![text_node("Item 1")]),
                element_node("li", vec![text_node("Item 2")]),
            ],
        )],
        "* Item 1\n* Item 2"
    )]
    #[case(
        vec![element_node(
            "ol",
            vec![
                element_node("li", vec![text_node("First")]),
                element_node("li", vec![text_node("Second")]),
            ],
        )],
        "1. First\n2. Second"
    )]
    #[case(
        vec![element_node(
            "pre",
            vec![element_node("code", vec![text_node("let x = 1;")])],
        )],
        "```\nlet x = 1;\n```"
    )]
    #[case(
        {
            let th = element_node("th", vec![text_node("Header")]);
            let td = element_node("td", vec![text_node("Cell")]);
            let tr_head = element_node("tr", vec![th]);
            let tr_body = element_node("tr", vec![td]);
            let thead = element_node("thead", vec![tr_head]);
            let tbody = element_node("tbody", vec![tr_body]);
            let table = HtmlNode::Element(HtmlElement {
                tag_name: "table".to_string(),
                attributes: FxHashMap::default(),
                children: vec![thead, tbody],
            });
            vec![table]
        },
        "| Header |\n|---|\n| Cell |"
    )]
    #[case(
        vec![element_node(
            "blockquote",
            vec![element_node("p", vec![text_node("Quote")])],
        )],
        "> Quote"
    )]
    #[case(
        {
            let mut attrs = FxHashMap::default();
            attrs.insert("src".to_string(), Some("img.png".to_string()));
            attrs.insert("alt".to_string(), Some("alt text".to_string()));
            let img = HtmlNode::Element(HtmlElement {
                tag_name: "img".to_string(),
                attributes: attrs,
                children: vec![],
            });
            vec![img]
        },
        "![alt text](img.png)"
    )]
    #[case(
        vec![element_node("pre", vec![text_node("a\n```\nb")])],
        "````\na\n```\nb\n````"
    )]
    #[case(
        vec![element_node(
            "ul",
            vec![element_node("li", vec![element_node("pre", vec![text_node("x\n```\n\ny")])])],
        )],
        "* ````\n  x\n  ```\n\n  y\n  ````"
    )]
    #[case(
        {
            let mut attrs = FxHashMap::default();
            attrs.insert("href".to_string(), Some("https://example.com".to_string()));
            vec![HtmlNode::Element(HtmlElement {
                tag_name: "a".to_string(),
                attributes: attrs,
                children: vec![text_node("foo"), element_node("br", vec![]), text_node("bar")],
            })]
        },
        "[foo bar](https://example.com)"
    )]
    #[case(
        {
            let mut attrs = FxHashMap::default();
            attrs.insert("class".to_string(), Some("hljs language-rust".to_string()));
            vec![element_node("pre", vec![HtmlNode::Element(HtmlElement {
                tag_name: "code".to_string(),
                attributes: attrs,
                children: vec![text_node("let x = 1;")],
            })])]
        },
        "```rust\nlet x = 1;\n```"
    )]
    #[case(
        {
            let mut attrs = FxHashMap::default();
            attrs.insert("class".to_string(), Some("language-js".to_string()));
            vec![HtmlNode::Element(HtmlElement {
                tag_name: "pre".to_string(),
                attributes: attrs,
                children: vec![text_node("x")],
            })]
        },
        "```js\nx\n```"
    )]
    #[case(
        {
            let mut attrs = FxHashMap::default();
            attrs.insert("data-language".to_string(), Some("python".to_string()));
            vec![HtmlNode::Element(HtmlElement {
                tag_name: "pre".to_string(),
                attributes: attrs,
                children: vec![element_node("code", vec![text_node("x")])],
            })]
        },
        "```python\nx\n```"
    )]
    #[case(
        {
            let mut attrs = FxHashMap::default();
            attrs.insert("data-language".to_string(), Some("js\n```\n<img src=x>".to_string()));
            vec![HtmlNode::Element(HtmlElement {
                tag_name: "pre".to_string(),
                attributes: attrs,
                children: vec![text_node("x")],
            })]
        },
        "```\nx\n```"
    )]
    #[case(
        {
            let mut attrs = FxHashMap::default();
            attrs.insert("class".to_string(), Some("language-a`b".to_string()));
            vec![HtmlNode::Element(HtmlElement {
                tag_name: "pre".to_string(),
                attributes: attrs,
                children: vec![text_node("x")],
            })]
        },
        "```\nx\n```"
    )]
    fn test_convert_nodes_to_markdown_param(#[case] nodes: Vec<HtmlNode>, #[case] expected: &str) {
        let md = convert_nodes_to_markdown(&nodes, &ConversionOptions::default()).unwrap();
        let md_trimmed = md.trim();
        assert_eq!(md_trimmed, expected);
    }

    #[rstest]
    #[case(
        vec![element_node("nav", vec![element_node("a", vec![text_node("Home")])])],
        ""
    )]
    #[case(
        vec![element_node("aside", vec![text_node("Related")])],
        ""
    )]
    #[case(
        vec![element_node("noscript", vec![text_node("Enable JavaScript")])],
        ""
    )]
    fn test_noisy_elements_are_skipped(#[case] nodes: Vec<HtmlNode>, #[case] expected: &str) {
        let md = convert_nodes_to_markdown(&nodes, &ConversionOptions::default()).unwrap();
        assert_eq!(md.trim(), expected);
    }
}
