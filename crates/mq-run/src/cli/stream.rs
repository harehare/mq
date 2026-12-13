use std::path::Path;

use mq_lang::RuntimeValue;
use mq_markdown::{BlockChunk, BlockSplitter, ParseOptions, ReferenceLabels};

use crate::output::is_unmatched;

#[derive(Default)]
pub(super) struct BlockGap {
    pending: bool,
    ends_blank: bool,
}

impl BlockGap {
    pub(super) fn enter(&mut self, text: &str) {
        self.ends_blank = text.lines().next_back().is_some_and(|line| line.trim().is_empty());
    }

    pub(super) fn separates(&mut self, values: &[RuntimeValue]) -> bool {
        let (Some(first), Some(last)) = (values.first(), values.last()) else {
            return false;
        };
        let separates = self.pending && !is_unmatched(first);
        self.pending = self.ends_blank && !is_unmatched(last);
        separates
    }
}

pub(super) struct StreamBlocks {
    splitter: BlockSplitter,
    references: ReferenceLabels,
    options: ParseOptions,
    blank_pending: bool,
}

impl StreamBlocks {
    pub(super) fn new(options: ParseOptions) -> Self {
        Self {
            splitter: BlockSplitter::new(options),
            references: ReferenceLabels::default(),
            options,
            blank_pending: false,
        }
    }

    pub(super) fn can_reread(file: Option<&Path>) -> bool {
        file.is_some_and(Path::is_file)
    }

    pub(super) fn scan(&mut self, line: &str) {
        for chunk in self.push(line) {
            chunk.collect_references(&mut self.references);
        }
    }

    pub(super) fn rewind(&mut self) {
        if let Some(chunk) = self.finish() {
            chunk.collect_references(&mut self.references);
        }
    }

    /// Adds a line split at `\n`, which holds several Markdown lines if it has a bare `\r`.
    pub(super) fn push(&mut self, line: &str) -> Vec<BlockChunk> {
        let mut chunks = Vec::new();
        if std::mem::take(&mut self.blank_pending) {
            chunks.extend(self.splitter.push(""));
        }
        let mut rest = line;
        while let Some((head, tail)) = rest.split_once('\r') {
            chunks.extend(self.splitter.push(head));
            rest = tail;
        }
        // A final `\r` only adds a blank line if more input follows.
        if rest.is_empty() && line.ends_with('\r') {
            self.blank_pending = true;
        } else {
            chunks.extend(self.splitter.push(rest));
        }
        chunks
    }

    pub(super) fn finish(&mut self) -> Option<BlockChunk> {
        self.blank_pending = false;
        std::mem::replace(&mut self.splitter, BlockSplitter::new(self.options)).finish()
    }

    pub(super) fn parse(&mut self, chunk: BlockChunk) -> miette::Result<(Vec<RuntimeValue>, String)> {
        chunk.collect_references(&mut self.references);
        let nodes = chunk.parse(&self.references)?;
        Ok((
            nodes.into_iter().map(RuntimeValue::from).collect(),
            chunk.text().to_string(),
        ))
    }
}
