//! Block by block reading of Markdown for `--stream`.

use std::path::Path;

use mq_markdown::{BlockSplitter, Chunk, ParseOptions, References};

use crate::output::is_unmatched;

/// Keeps the blank line between results that two blocks printed separately.
#[derive(Default)]
pub(super) struct BlockGap {
    /// A blank line follows the last printed result in the source.
    pending: bool,
    /// The block being run ends with a blank line.
    ends_blank: bool,
}

impl BlockGap {
    pub(super) fn enter(&mut self, text: &str) {
        self.ends_blank = text.lines().next_back().is_some_and(|line| line.trim().is_empty());
    }

    /// Returns true if a blank line goes before `values`, the results of the block.
    pub(super) fn separates(&mut self, values: &[mq_lang::RuntimeValue]) -> bool {
        let (Some(first), Some(last)) = (values.first(), values.last()) else {
            return false;
        };
        let separates = self.pending && !is_unmatched(first);
        self.pending = self.ends_blank && !is_unmatched(last);
        separates
    }
}

/// The state of one Markdown input of a stream.
pub(super) struct StreamBlocks {
    splitter: BlockSplitter,
    references: References,
    options: ParseOptions,
}

impl StreamBlocks {
    pub(super) fn new(options: ParseOptions) -> Self {
        Self {
            splitter: BlockSplitter::new(options),
            references: References::default(),
            options,
        }
    }

    /// Returns true if `file` can be read a second time, to find the definitions first.
    pub(super) fn can_reread(file: Option<&Path>) -> bool {
        file.is_some_and(Path::is_file)
    }

    /// Records the definitions of a line of the first pass.
    pub(super) fn scan(&mut self, line: &str) {
        if let Some(chunk) = self.splitter.push(line) {
            chunk.collect_references(&mut self.references);
        }
    }

    /// Ends the first pass, so that the input can be read from the start.
    pub(super) fn rewind(&mut self) {
        let splitter = std::mem::replace(&mut self.splitter, BlockSplitter::new(self.options));
        if let Some(chunk) = splitter.finish() {
            chunk.collect_references(&mut self.references);
        }
    }

    pub(super) fn push(&mut self, line: &str) -> Option<Chunk> {
        self.splitter.push(line)
    }

    pub(super) fn finish(&mut self) -> Option<Chunk> {
        std::mem::replace(&mut self.splitter, BlockSplitter::new(self.options)).finish()
    }

    /// Parses `chunk` into the values a query runs on, and returns them with its text.
    pub(super) fn parse(&mut self, chunk: Chunk) -> miette::Result<(Vec<mq_lang::RuntimeValue>, String)> {
        chunk.collect_references(&mut self.references);
        let nodes = chunk.parse(&self.references)?;
        Ok((
            nodes.into_iter().map(mq_lang::RuntimeValue::from).collect(),
            chunk.text().to_string(),
        ))
    }
}
