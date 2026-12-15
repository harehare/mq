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
        let text = text.strip_suffix('\n').unwrap_or(text);
        let text = text.strip_suffix('\r').unwrap_or(text);
        let last = text.rsplit(['\n', '\r']).next().unwrap_or_default();
        self.ends_blank = last.trim().is_empty();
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
}

impl StreamBlocks {
    pub(super) fn new(options: ParseOptions) -> Self {
        Self {
            splitter: BlockSplitter::new(options),
            references: ReferenceLabels::default(),
            options,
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

    /// Adds a line split after `\n`, which holds several Markdown lines if it has a bare `\r`.
    pub(super) fn push(&mut self, line: &str) -> Vec<BlockChunk> {
        let mut chunks = Vec::new();
        let mut rest = line;
        while !rest.is_empty() {
            let end = rest.find('\r').map_or(
                rest.len(),
                |at| {
                    if rest[at..].starts_with("\r\n") { at + 2 } else { at + 1 }
                },
            );
            let (head, tail) = rest.split_at(end);
            chunks.extend(self.splitter.push(head));
            rest = tail;
        }
        chunks
    }

    pub(super) fn finish(&mut self) -> Option<BlockChunk> {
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
