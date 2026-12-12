//! Cuts a Markdown document that is read line by line into parts that parse like the whole document.

use std::borrow::Cow;

use super::block;
use super::flavor::Flavor;
use super::resolve::{self, References};
use super::tree::{Block, InlineBlock, InlineKind};
use crate::markdown::ParseOptions;
use crate::node::Node;

/// A heading appended to a part to see whether a construct in the part is still open.
const PROBE: &str = "# mq";

/// Splits Markdown given line by line into [`Chunk`]s of complete top level blocks.
///
/// A part is cut only where the next line cannot belong to the block before it, so a long list or an
/// unclosed fence stays in one part.
#[derive(Debug)]
pub struct BlockSplitter {
    buffer: String,
    /// Number of lines in `buffer`.
    lines: usize,
    /// Line number of the first line of `buffer`.
    first_line: usize,
    /// Set for the first part when frontmatter is read.
    frontmatter: bool,
    /// The closing line that frontmatter is still waiting for.
    frontmatter_close: Option<&'static str>,
    after_blank: bool,
    after_heading: bool,
    /// No boundary is looked for while `buffer` is shorter than this, so that a long open construct
    /// is not parsed again at every line.
    probe_from: usize,
}

/// Complete top level blocks of a document.
#[derive(Debug)]
pub struct Chunk {
    text: String,
    first_line: usize,
    frontmatter: bool,
    /// The line after this part, unless the document ends with it. How a block ends can depend on it.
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
        }
    }

    /// Adds a line, given without its line ending, and returns the part that ends before it.
    pub fn push(&mut self, line: &str) -> Option<Chunk> {
        let blank = line.trim_matches([' ', '\t']).is_empty();
        let chunk = self.cut_before(line);

        if let Some(close) = self.frontmatter_close {
            if line.trim_end_matches([' ', '\t']) == close {
                self.frontmatter_close = None;
            }
        } else if self.frontmatter && self.first_line == 1 && self.lines == 0 {
            let first = line.trim_start_matches('\u{feff}').trim_end_matches([' ', '\t']);
            self.frontmatter_close = ["---", "+++"].into_iter().find(|marker| first == *marker);
        }

        self.buffer.push_str(line);
        self.buffer.push('\n');
        self.lines += 1;
        self.after_blank = blank;
        self.after_heading = is_heading(line);
        chunk
    }

    /// Returns what is left once the document has ended.
    pub fn finish(mut self) -> Option<Chunk> {
        (self.lines > 0).then(|| self.take(None))
    }

    fn cut_before(&mut self, line: &str) -> Option<Chunk> {
        // Indented lines may continue a container, and a list goes on over blank lines.
        let starts_block = !line.is_empty()
            && !line.starts_with([' ', '\t'])
            && (is_heading(line) || self.after_heading || (self.after_blank && !may_be_list_item(line)));

        if !starts_block || self.lines == 0 || self.frontmatter_close.is_some() || self.buffer.len() < self.probe_from {
            return None;
        }

        if self.is_closed() {
            Some(self.take(Some(line)))
        } else {
            self.probe_from = self.buffer.len() * 2;
            None
        }
    }

    /// Whether a heading after the buffered lines would be a heading of its own at the top level.
    fn is_closed(&mut self) -> bool {
        let end = self.buffer.len();
        self.buffer.push_str(PROBE);
        let blocks = block::parse(&self.buffer, Flavor::Markdown, self.frontmatter, 1);
        self.buffer.truncate(end);

        matches!(
            blocks.last(),
            Some(Block::Inline(InlineBlock { kind: InlineKind::Heading { position, .. }, .. }))
                if position.start.line as usize == self.lines + 1
        )
    }

    fn take(&mut self, next: Option<&str>) -> Chunk {
        let chunk = Chunk {
            text: std::mem::take(&mut self.buffer),
            first_line: self.first_line,
            frontmatter: self.frontmatter,
            next: next.map(str::to_string),
        };
        self.first_line += self.lines;
        self.lines = 0;
        self.frontmatter = false;
        self.probe_from = 0;
        chunk
    }
}

impl Chunk {
    /// The lines of the part, each ending with a line feed.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Adds the identifiers that the definitions of this part give to `references`.
    pub fn collect_references(&self, references: &mut References) {
        // Every definition has a `]:`.
        if self.text.contains("]:") {
            let blocks = block::parse(&self.text, Flavor::Markdown, self.frontmatter, self.first_line);
            resolve::collect(&blocks, references);
        }
    }

    /// Parses the part into nodes, numbering lines as in the whole document. `references` are the
    /// definitions of other parts.
    pub fn parse(&self, references: &References) -> miette::Result<Vec<Node>> {
        let mut text = Cow::Borrowed(self.text.as_str());
        if let Some(next) = &self.next {
            text = Cow::Owned([&self.text, next.as_str(), "\n"].concat());
        }
        let text = super::replace_nul(&text);
        let mut blocks = block::parse(&text, Flavor::Markdown, self.frontmatter, self.first_line);
        // The line after the part is a block of its own, left out before definitions are collected.
        if self.next.is_some() {
            blocks.pop();
        }
        resolve::resolve(blocks, Flavor::Markdown, references)
            .map_err(|error| miette::Report::new(error.into_diagnostic(&text)))
    }
}

fn is_heading(line: &str) -> bool {
    let rest = line.trim_start_matches('#');
    (1..=6).contains(&(line.len() - rest.len())) && (rest.is_empty() || rest.starts_with([' ', '\t']))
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
    use super::*;
    use proptest::prelude::*;
    use rstest::rstest;

    fn chunks(content: &str) -> Vec<Chunk> {
        let mut splitter = BlockSplitter::new(ParseOptions::default());
        let mut chunks: Vec<Chunk> = content.lines().filter_map(|line| splitter.push(line)).collect();
        chunks.extend(splitter.finish());
        chunks
    }

    fn parse_split(content: &str) -> Vec<Node> {
        let chunks = chunks(content);
        let mut references = References::default();
        chunks
            .iter()
            .for_each(|chunk| chunk.collect_references(&mut references));
        chunks
            .iter()
            .flat_map(|chunk| chunk.parse(&references).unwrap())
            .collect()
    }

    fn parse_whole(content: &str) -> Vec<Node> {
        let content: String = content.lines().flat_map(|line| [line, "\n"]).collect();
        super::super::parse_with(&content, true).unwrap()
    }

    #[rstest]
    #[case::headings("# a\n# b\ntext\n# c\n", 4)]
    #[case::paragraphs("a\n\nb\n\nc\n", 3)]
    #[case::fence("```\n\n# a\n\nb\n```\n", 1)]
    #[case::frontmatter("---\n\n# a\n\n---\n", 1)]
    #[case::comment("<!--\n\n# a\n\n-->\n", 1)]
    #[case::list("- a\n\n- b\n\n  c\n", 1)]
    fn splits_at_block_boundaries(#[case] content: &str, #[case] expected: usize) {
        assert_eq!(chunks(content).len(), expected);
    }

    #[rstest]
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
    #[case::open_fence_before_quote("- ```\n\n> a")]
    #[case::table_header_like_definition("- a\n[a]\n\n[a]: /u\n|---|")]
    fn parses_like_the_whole_document(#[case] content: &str) {
        assert_eq!(parse_split(content), parse_whole(content));
    }

    fn document() -> impl Strategy<Value = String> {
        let line = prop::sample::select(vec![
            "", "", "a", "# a", "## b", "```", "  ```", "~~~~", "$$", "- a", "- ```", "1. a", "2. b", "  b", "    c",
            "> a", "> ```", "<!--", "-->", "<div>", "<pre>", "</pre>", "---", "+++", "===", "| a |", "|---|", "[a]",
            "[a]: /u", "x [^b]", "[^b]: y", "  <!--", "- <pre>",
        ]);
        prop::collection::vec(line, 0..14).prop_map(|lines| lines.join("\n"))
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(20_000))]

        #[test]
        fn split_documents_parse_like_whole_ones(content in document()) {
            prop_assert_eq!(parse_split(&content), parse_whole(&content));
        }
    }
}
