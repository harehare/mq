use std::borrow::Cow;

use super::block;
use super::flavor::Flavor;
use super::replace_nul;
use super::resolve::{self, ReferenceLabels};
use super::tree::{Block, InlineBlock, InlineKind};
use crate::markdown::ParseOptions;
use crate::node::Node;

const PROBE: &str = "# mq";

/// Splits Markdown given line by line into [`BlockChunk`]s of complete top level blocks.
///
/// A part is cut only where the next line cannot belong to the block before it, so a long list or an
/// unclosed fence stays in one part.
#[derive(Debug)]
pub struct BlockSplitter {
    buffer: String,
    lines: usize,
    first_line: usize,
    frontmatter: bool,
    frontmatter_close: Option<&'static str>,
    after_blank: bool,
    after_heading: bool,
    probe_from: usize,
    indented_probe_from: usize,
}

/// Complete top level blocks of a document.
#[derive(Debug)]
pub struct BlockChunk {
    text: String,
    first_line: usize,
    frontmatter: bool,
    next: Option<String>,
}

impl BlockSplitter {
    /// Creates a splitter for one document.
    pub fn new(options: ParseOptions) -> Self {
        Self {
            buffer: String::new(),
            lines: 0,
            first_line: 1,
            frontmatter: options.frontmatter,
            frontmatter_close: None,
            after_blank: false,
            after_heading: false,
            probe_from: 0,
            indented_probe_from: 0,
        }
    }

    /// Adds a line, given with its line ending (`\n`, `\r\n` or `\r`; the last line may have none), and
    /// returns the part that ends before it.
    pub fn push(&mut self, line: &str) -> Option<BlockChunk> {
        let content = content(line);
        let blank = content.trim_matches([' ', '\t']).is_empty();
        let chunk = self.cut_before(line);

        if let Some(close) = self.frontmatter_close {
            if content.trim_end_matches([' ', '\t']) == close {
                self.frontmatter_close = None;
            }
        } else if self.frontmatter && self.first_line == 1 && self.lines == 0 {
            let first = content.trim_start_matches('\u{feff}').trim_end_matches([' ', '\t']);
            self.frontmatter_close = ["---", "+++"].into_iter().find(|marker| first == *marker);
        }

        self.buffer.push_str(line);
        self.lines += 1;
        self.after_blank = blank;
        // An indented heading is known to be at the top level only when the part was cut before it.
        self.after_heading = is_heading(content) && (!content.starts_with(' ') || chunk.is_some());
        chunk
    }

    /// Returns what is left once the document has ended.
    pub fn finish(mut self) -> Option<BlockChunk> {
        (self.lines > 0).then(|| self.take(None))
    }

    fn cut_before(&mut self, line: &str) -> Option<BlockChunk> {
        let content = content(line);
        let indented = content.starts_with([' ', '\t']);
        let starts_block = !content.is_empty()
            && (is_heading(content)
                || (!indented && (self.after_heading || (self.after_blank && !may_be_list_item(content)))));

        // A list can reject an indented heading yet end at the next unindented one, so each kind of probe
        // backs off on its own.
        let probe_from = if indented {
            self.indented_probe_from
        } else {
            self.probe_from
        };
        if !starts_block || self.lines == 0 || self.frontmatter_close.is_some() || self.buffer.len() < probe_from {
            return None;
        }

        // An indented line may continue a list or a footnote, so it is checked as written.
        if self.is_closed(if indented { line } else { PROBE }) {
            Some(self.take(Some(line)))
        } else {
            let next_probe = self.buffer.len() * 2;
            if indented {
                self.indented_probe_from = next_probe;
            } else {
                self.probe_from = next_probe;
            }
            None
        }
    }

    fn is_closed(&mut self, probe: &str) -> bool {
        let end = self.buffer.len();
        self.buffer.push_str(probe);
        let blocks = block::parse(&self.buffer, Flavor::Markdown, self.frontmatter, 1);
        self.buffer.truncate(end);

        matches!(
            blocks.last(),
            Some(Block::Inline(InlineBlock { kind: InlineKind::Heading { position, .. }, .. }))
                if position.start.line as usize == self.lines + 1
        )
    }

    fn take(&mut self, next: Option<&str>) -> BlockChunk {
        let chunk = BlockChunk {
            text: std::mem::take(&mut self.buffer),
            first_line: self.first_line,
            frontmatter: self.frontmatter,
            next: next.map(str::to_string),
        };
        self.first_line += self.lines;
        self.lines = 0;
        self.frontmatter = false;
        self.probe_from = 0;
        self.indented_probe_from = 0;
        chunk
    }
}

impl BlockChunk {
    /// The lines of the part, with their line endings.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Adds the identifiers that the definitions of this part give to `references`.
    pub fn collect_references(&self, references: &mut ReferenceLabels) {
        if self.text.contains("]:") {
            let blocks = block::parse(&self.text, Flavor::Markdown, self.frontmatter, self.first_line);
            resolve::collect(&blocks, references);
        }
    }

    /// Parses the part into nodes, numbering lines as in the whole document. `references` are the
    /// definitions of other parts.
    pub fn parse(&self, references: &ReferenceLabels) -> miette::Result<Vec<Node>> {
        let mut text = Cow::Borrowed(self.text.as_str());
        if let Some(next) = &self.next {
            text = Cow::Owned([&self.text, next.as_str()].concat());
        }
        let text = replace_nul(&text);
        let mut blocks = block::parse(&text, Flavor::Markdown, self.frontmatter, self.first_line);
        if self.next.is_some() {
            blocks.pop();
        }
        resolve::resolve(blocks, Flavor::Markdown, Some(references))
            .map_err(|error| miette::Report::new(error.into_diagnostic(&text)))
    }
}

/// The line without its ending.
fn content(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

fn is_heading(line: &str) -> bool {
    let text = line.trim_start_matches(' ');
    let rest = text.trim_start_matches('#');
    line.len() - text.len() <= 3
        && (1..=6).contains(&(text.len() - rest.len()))
        && (rest.is_empty() || rest.starts_with([' ', '\t']))
}

fn may_be_list_item(line: &str) -> bool {
    let rest = line.trim_start_matches(|c: char| c.is_ascii_digit());
    if rest.len() < line.len() {
        rest.starts_with(['.', ')'])
    } else {
        rest.starts_with(['-', '*', '+'])
    }
}

#[cfg(test)]
mod tests {
    use super::super::parse_with;
    use super::*;
    use proptest::prelude::*;
    use rstest::rstest;

    fn chunks(content: &str) -> Vec<BlockChunk> {
        let mut splitter = BlockSplitter::new(ParseOptions::default());
        let mut chunks: Vec<BlockChunk> = lines(content).filter_map(|line| splitter.push(line)).collect();
        chunks.extend(splitter.finish());
        chunks
    }

    fn parse_split(content: &str) -> Vec<Node> {
        let chunks = chunks(content);
        let mut references = ReferenceLabels::default();
        chunks
            .iter()
            .for_each(|chunk| chunk.collect_references(&mut references));
        chunks
            .iter()
            .flat_map(|chunk| chunk.parse(&references).unwrap())
            .collect()
    }

    fn parse_whole(content: &str) -> Vec<Node> {
        parse_with(content, true).unwrap()
    }

    fn lines(content: &str) -> impl Iterator<Item = &str> {
        let mut rest = content;
        std::iter::from_fn(move || {
            let end = rest
                .find(['\n', '\r'])
                .map_or(rest.len(), |at| at + if rest[at..].starts_with("\r\n") { 2 } else { 1 });
            let (line, tail) = rest.split_at(end);
            rest = tail;
            (!line.is_empty()).then_some(line)
        })
    }

    #[rstest]
    #[case::headings("# a\n# b\ntext\n# c\n", 4)]
    #[case::paragraphs("a\n\nb\n\nc\n", 3)]
    #[case::fence("```\n\n# a\n\nb\n```\n", 1)]
    #[case::frontmatter("---\n\n# a\n\n---\n", 1)]
    #[case::comment("<!--\n\n# a\n\n-->\n", 1)]
    #[case::list("- a\n\n- b\n\n  c\n", 1)]
    #[case::indented_headings(" ## a\n\n  ## b\n\n   ## c\n", 3)]
    #[case::indented_heading_in_list("- a\n\n  # b\n", 1)]
    #[case::indented_heading_in_footnote("[^a]: x\n\n    y\n\n   # b\n", 2)]
    #[case::code_indented_hashes("a\n    # b\n\t# c\n", 1)]
    fn splits_at_block_boundaries(#[case] content: &str, #[case] expected: usize) {
        assert_eq!(chunks(content).len(), expected);
    }

    #[rstest]
    #[case::after_nested_heading("- a long list item\n  # b\n# c\n# d\n", &["- a long list item\n  # b\n", "# c\n"])]
    #[case::open_fence("```\n  # a\n# b\n  # c\n# d\n", &[])]
    fn push_returns_parts_before_the_end(#[case] content: &str, #[case] expected: &[&str]) {
        let mut splitter = BlockSplitter::new(ParseOptions::default());
        let pushed: Vec<BlockChunk> = lines(content).filter_map(|line| splitter.push(line)).collect();
        assert_eq!(pushed.iter().map(BlockChunk::text).collect::<Vec<_>>(), expected);
    }

    #[rstest]
    #[case::crlf("# a\r\nb\r\nc\r\n\r\n```\r\nd\r\n```\r\n")]
    #[case::bare_cr("a\rb\r\r<div>\rc\r</div>\r# d\r")]
    #[case::fence_without_blank("# a\n```sh\necho 1\n# not heading\n```\n")]
    #[case::fence_with_blank("# a\n\n```sh\necho 1\n\n# not heading\n```\n")]
    #[case::unclosed_fence("a\n\n~~~\n\n# b\n\nc\n\nd\n")]
    #[case::fence_in_list("- ```\n  a\n\n# b\n```\n\n# c\n```\n")]
    #[case::fence_in_quote("> ```\n\n# b\n```\n\n# c\n```\n")]
    #[case::frontmatter("---\n# comment\n\ntitle: a\n---\n\n# b\n")]
    #[case::unclosed_frontmatter("---\n\n# a\n\nb\n")]
    #[case::hidden_heading("<!--\n\n# hidden\n\n-->\n\n# shown\n")]
    #[case::raw_html("<pre>\n\n# a\n</pre>\n\n# b\n")]
    #[case::math("$$\n\n# a\n$$\n\n# b\n")]
    #[case::forward_reference("[a][l] b[^1]\n\n# h\n\n[l]: /u\n[^1]: note\n")]
    #[case::definition_in_fence("[a][l]\n\n```\n\n[l]: /u\n```\n")]
    #[case::loose_list("1. a\n\n2. b\n\ntext\n\n- c\n")]
    #[case::setext("a\n\nb\n===\n")]
    #[case::table("| a |\n|---|\n| 1 |\n\n# b\n")]
    #[case::heading_in_list_item("1. a\n   ## b\n1. a")]
    #[case::open_fence_before_quote("- ```\n\n> a")]
    #[case::table_header_like_definition("- a\n[a]\n\n[a]: /u\n|---|")]
    fn parses_like_the_whole_document(#[case] content: &str) {
        assert_eq!(parse_split(content), parse_whole(content));
    }

    fn document() -> impl Strategy<Value = String> {
        let line = prop::sample::select(vec![
            "", "", "a", "# a", "## b", " # a", "   ## b", "```", "  ```", "~~~~", "$$", "- a", "- ```", "1. a",
            "2. b", "  b", "    c", "> a", "> ```", "<!--", "-->", "<div>", "<pre>", "</pre>", "---", "+++", "===",
            "| a |", "|---|", "[a]", "[a]: /u", "x [^b]", "[^b]: y", "  <!--", "- <pre>",
        ]);
        let ending = prop::sample::select(vec!["\n", "\n", "\r\n", "\r"]);
        (prop::collection::vec((line, ending), 0..14), any::<bool>()).prop_map(|(lines, ended)| {
            let mut document: String = lines.into_iter().flat_map(|(line, ending)| [line, ending]).collect();
            if !ended {
                document.truncate(document.trim_end_matches(['\n', '\r']).len());
            }
            document
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(20_000))]

        #[test]
        fn split_documents_parse_like_whole_ones(content in document()) {
            prop_assert_eq!(parse_split(&content), parse_whole(&content));
        }
    }
}
