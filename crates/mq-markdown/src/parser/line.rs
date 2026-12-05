//! Source lines and their positions.

use super::block::CODE_INDENT;
use super::flavor::Flavor;
use crate::node::Point;

/// The byte order mark.
pub(super) const BOM: char = '\u{feff}';

/// Leading whitespace: how many columns it spans, where tabs go to the next multiple of four, and how
/// many bytes it takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Indent {
    pub(super) columns: usize,
    pub(super) bytes: usize,
}

/// What the lines of a document share.
pub(super) struct Source<'a> {
    src: &'a str,
    /// Every tab in `src`, in order.
    stops: Vec<TabStop>,
    flavor: Flavor,
}

impl<'a> Source<'a> {
    pub(super) fn new(src: &'a str, flavor: Flavor) -> Self {
        Self {
            src,
            stops: tab_stops(src),
            flavor,
        }
    }
}

/// A line terminator.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Eol {
    None,
    Lf,
    Cr,
    CrLf,
}

impl Eol {
    fn as_str(self) -> &'static str {
        match self {
            Eol::None => "",
            Eol::Lf => "\n",
            Eol::Cr => "\r",
            Eol::CrLf => "\r\n",
        }
    }
}

/// A line, or what a container left of it. Kept small: the parser holds every line of the document at once.
#[derive(Clone, Copy)]
pub(super) struct Line<'a> {
    pub(super) source: &'a Source<'a>,
    pub(super) text: &'a str,
    /// Byte offset of the line in the document.
    pub(super) base: usize,
    /// The tabs of the line, to compute columns without scanning the line again.
    pub(super) stops: &'a [TabStop],
    pub(super) number: u32,
    /// Columns left over from a tab that a container consumed only in part. They count as leading
    /// whitespace of `text`.
    pub(super) pad: u32,
    /// How many bytes of `text` are leading spaces and tabs, so that deeply indented lines in nested
    /// containers are not scanned again by every container.
    pub(super) ws: u32,
    /// For `*`, `-` and `_`: one past the offset in the line of the last byte that is neither that
    /// character, nor a space or tab, or 0 if there is none. A thematic break is a run of one of them
    /// and whitespace to the end of the line, so this tells at once, from any offset, that it is not.
    pub(super) others: [u32; 3],
    /// Line terminator that follows `text`.
    pub(super) eol: Eol,
    /// Whether this is the last line of the document.
    pub(super) eof: bool,
    /// Whether this is the last line of a list item.
    pub(super) item_end: bool,
    /// Whether the line continues a paragraph without its container prefix.
    pub(super) lazy: bool,
}

impl<'a> Line<'a> {
    /// The dialect of the document.
    pub(super) fn flavor(&self) -> Flavor {
        self.source.flavor
    }

    /// Line terminator that follows `text`; empty on the last line without one.
    pub(super) fn eol(&self) -> &'static str {
        self.eol.as_str()
    }

    /// Byte offset of `text` within the line, non-zero inside containers.
    pub(super) fn column(&self) -> usize {
        self.text.as_ptr() as usize - self.source.src.as_ptr() as usize - self.base
    }

    /// The bytes of leading whitespace of `text`.
    pub(super) fn ws(&self) -> usize {
        self.ws as usize
    }

    /// Columns left over from a tab that a container consumed only in part.
    pub(super) fn pad(&self) -> usize {
        self.pad as usize
    }

    /// The indentation from which a line is code. Without indented code, indentation never matters.
    pub(super) fn code_indent(&self) -> usize {
        if self.flavor().has_indented_code() {
            CODE_INDENT
        } else {
            usize::MAX
        }
    }

    /// The zero-based visual column where `text` starts in the document.
    fn start_column(&self) -> usize {
        self.visual_column(self.column())
    }

    /// The zero-based visual column of the byte at `offset` in the line.
    fn visual_column(&self, offset: usize) -> usize {
        tab_adjusted_column(self.stops, self.base + offset, offset)
    }

    /// The leading whitespace.
    pub(super) fn indent(&self) -> Indent {
        let start = self.start_column();
        let end = self.visual_column(self.column() + self.ws());
        Indent {
            columns: self.pad() + end - start,
            bytes: self.ws(),
        }
    }

    pub(super) fn is_blank(&self) -> bool {
        self.ws() == self.text.len()
    }

    /// The position of the byte at `byte` in `text`. Columns are in UTF-16 code units, and a tab is one.
    pub(super) fn point(&self, byte: usize) -> Point {
        let column = self.column();
        let offset = column + byte;
        let before = &self.source.src.as_bytes()[self.base..self.base + offset.min(column + self.text.len())];
        Point {
            line: self.number,
            column: to_u32(offset - extra_bytes(before) + 1),
        }
    }

    /// The same line with the first `bytes` bytes removed.
    pub(super) fn skip(self, bytes: usize) -> Line<'a> {
        let text = &self.text[bytes..];
        Line {
            text,
            pad: 0,
            ws: self
                .ws
                .checked_sub(to_u32(bytes))
                .unwrap_or_else(|| to_u32(leading_ws(text))),
            ..self
        }
    }

    /// The same line with `columns` columns of leading whitespace removed. What is left of a tab that
    /// is only consumed in part stays as padding.
    pub(super) fn skip_columns(self, columns: usize) -> Line<'a> {
        let (bytes, pad) = consume_columns(self.text.as_bytes(), self.start_column(), columns, self.pad());
        Line {
            text: &self.text[bytes..],
            pad: to_u32(pad),
            ws: self.ws - to_u32(bytes),
            ..self
        }
    }

    pub(super) fn end(&self) -> Point {
        self.point(self.text.len())
    }
}

/// A tab in the document and the zero-based column right after it.
#[derive(Clone, Copy)]
pub(super) struct TabStop {
    at: usize,
    after: usize,
}

/// The column of the byte at `at` in the document: counted from the last tab before it, or `offset` if none.
/// `stops` is sorted by `at`.
fn tab_adjusted_column(stops: &[TabStop], at: usize, offset: usize) -> usize {
    let passed = stops.partition_point(|stop| stop.at < at);
    match passed.checked_sub(1).map(|index| stops[index]) {
        Some(stop) => stop.after + (at - stop.at - 1),
        None => offset,
    }
}

/// Every tab in `src` in order. A byte order mark at the start has no width.
fn tab_stops(src: &str) -> Vec<TabStop> {
    let mut stops = Vec::new();
    // The byte offset and the column right after the last tab or line start.
    let (mut anchor, mut anchor_column) = (if src.starts_with(BOM) { BOM.len_utf8() } else { 0 }, 0);
    let bytes = src.as_bytes();
    for index in memchr::memchr_iter(b'\t', bytes) {
        if let Some(line_end) = memchr::memrchr2(b'\n', b'\r', &bytes[anchor..index]) {
            (anchor, anchor_column) = (anchor + line_end + 1, 0);
        }
        let column = anchor_column + (index - anchor);
        let after = (column / 4 + 1) * 4;
        stops.push(TabStop { at: index, after });
        (anchor, anchor_column) = (index + 1, after);
    }
    stops
}

/// Converts a count to a [`Point`] coordinate, saturating on inputs past `u32::MAX`.
pub(super) fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// How many of `bytes`, which are whole characters, are more than UTF-16 code units: each continuation
/// byte is one, except that a character of four bytes is two code units.
pub(super) fn extra_bytes(bytes: &[u8]) -> usize {
    let (mut continuation, mut astral) = (0, 0);
    for &byte in bytes {
        continuation += usize::from(byte & 0xC0 == 0x80);
        astral += usize::from(byte >= 0xF0);
    }
    continuation - astral
}

/// Removes `columns` columns of leading whitespace from `text`, which starts at column `start`, after
/// the `pad` columns left over from a tab. Returns the bytes consumed and the new padding.
///
/// Only leading spaces and tabs are consumed, so the bytes never exceed `Line::ws`.
fn consume_columns(text: &[u8], start: usize, columns: usize, pad: usize) -> (usize, usize) {
    let mut remaining = columns;
    let consumed = remaining.min(pad);
    let mut pad = pad - consumed;
    remaining -= consumed;

    let mut absolute = start;
    let mut bytes = 0;
    for &byte in text {
        if remaining == 0 {
            break;
        }
        match byte {
            b' ' => {
                remaining -= 1;
                absolute += 1;
            }
            b'\t' => {
                let width = (absolute / 4 + 1) * 4 - absolute;
                absolute += width;
                if width > remaining {
                    pad = width - remaining;
                    remaining = 0;
                } else {
                    remaining -= width;
                }
            }
            _ => break,
        }
        bytes += 1;
    }
    (bytes, pad)
}

/// The number of leading spaces and tabs in `text`.
pub(super) fn leading_ws(text: &str) -> usize {
    text.bytes().take_while(|byte| matches!(byte, b' ' | b'\t')).count()
}

/// The `Line::others` of `text`. Scans from the end, where the first ordinary byte settles all three.
fn last_others(text: &str) -> [u32; 3] {
    let mut last = [0; 3];
    let mut settled = [false; 3];
    for (index, byte) in text.bytes().enumerate().rev() {
        let others: [bool; 3] = match byte {
            b' ' | b'\t' => continue,
            b'*' => [false, true, true],
            b'-' => [true, false, true],
            b'_' => [true, true, false],
            _ => [true; 3],
        };
        for marker in 0..3 {
            if others[marker] && !settled[marker] {
                (last[marker], settled[marker]) = (to_u32(index + 1), true);
            }
        }
        if settled == [true; 3] {
            break;
        }
    }
    last
}

/// Splits `src` into lines on `\n`, `\r\n` and `\r`. A trailing terminator does not add a line.
pub(super) fn split_lines<'a>(source: &'a Source<'a>) -> Vec<Line<'a>> {
    let src = source.src;
    let bytes = src.as_bytes();
    // A `\r\n` counts twice, which only reserves a little more.
    let mut lines = Vec::with_capacity(memchr::memchr2_iter(b'\n', b'\r', bytes).count() + 1);
    let stops = source.stops.as_slice();
    let mut next_stop = 0;
    let mut line = |number: usize, start: usize, end: usize, eol: Eol| {
        let text = &src[start..end];
        // The tabs between `start` and `end`.
        let first = next_stop;
        while stops.get(next_stop).is_some_and(|stop| stop.at < end) {
            next_stop += 1;
        }
        Line {
            source,
            text,
            stops: &stops[first..next_stop],
            base: start,
            number: to_u32(number),
            pad: 0,
            ws: to_u32(leading_ws(text)),
            others: last_others(text),
            eol,
            eof: end + eol.as_str().len() == bytes.len(),
            item_end: false,
            lazy: false,
        }
    };
    let (mut start, mut index) = (0, 0);

    while let Some(found) = memchr::memchr2(b'\n', b'\r', &bytes[index..]) {
        let end = index + found;
        let eol = if bytes[end] == b'\n' {
            Eol::Lf
        } else if bytes.get(end + 1) == Some(&b'\n') {
            Eol::CrLf
        } else {
            Eol::Cr
        };
        index = end + eol.as_str().len();
        lines.push(line(lines.len() + 1, start, end, eol));
        start = index;
    }

    if start < src.len() {
        lines.push(line(lines.len() + 1, start, src.len(), Eol::None));
    }

    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// The byte offset of the `n`-th character boundary of `text`, counting from zero and wrapping.
    fn boundary(text: &str, n: usize) -> usize {
        let boundaries: Vec<usize> = text
            .char_indices()
            .map(|(index, _)| index)
            .chain([text.len()])
            .collect();
        boundaries[n % boundaries.len()]
    }

    #[test]
    fn line_is_80_bytes() {
        assert!(
            std::mem::size_of::<Line<'_>>() <= 80,
            "Line grew to {} bytes; the parser holds every line at once",
            std::mem::size_of::<Line<'_>>()
        );
    }

    proptest! {
        /// `Tree::extra_before` moves a cursor by `extra_bytes` of the text between two offsets.
        #[test]
        fn extra_bytes_is_additive_over_a_split(text in any::<String>(), a in any::<usize>(), b in any::<usize>()) {
            let (a, b) = (boundary(&text, a), boundary(&text, b));
            let (at, offset) = (a.min(b), a.max(b));
            let bytes = text.as_bytes();
            prop_assert_eq!(extra_bytes(&bytes[..offset]), extra_bytes(&bytes[..at]) + extra_bytes(&bytes[at..offset]));
        }

        /// `others[m]` is one past the last byte that is neither marker `m` nor whitespace.
        #[test]
        fn last_others_finds_the_last_byte_that_is_not_the_marker(text in "[-*_ \ta\u{e9}]{0,16}") {
            let expected = (*b"*-_").map(|marker| {
                text.bytes()
                    .rposition(|byte| !matches!(byte, b' ' | b'\t') && byte != marker)
                    .map_or(0, |index| to_u32(index + 1))
            });
            prop_assert_eq!(last_others(&text), expected);
        }

        /// Lines and their tabs cover the source exactly, whatever the terminators.
        #[test]
        fn split_lines_covers_the_source(src in "[a\t\r\n]{0,24}") {
            let source = Source::new(&src, Flavor::Markdown);
            let lines = split_lines(&source);
            let joined: String = lines.iter().flat_map(|line| [line.text, line.eol()]).collect();
            prop_assert_eq!(&joined, &src);
            prop_assert!(lines.iter().all(|line| !line.text.contains(['\r', '\n'])));
            prop_assert!(lines.iter().all(|line| src[line.base..].starts_with(line.text)));
            prop_assert_eq!(lines.iter().map(|line| line.stops.len()).sum::<usize>(), src.matches('\t').count());
            let columns: Vec<usize> = source.stops.iter().map(|stop| stop.after).collect();
            let mut expected = Vec::new();
            let mut column = 0;
            for byte in src.bytes() {
                match byte {
                    b'\n' | b'\r' => column = 0,
                    b'\t' => {
                        column = (column / 4 + 1) * 4;
                        expected.push(column);
                    }
                    _ => column += 1,
                }
            }
            prop_assert_eq!(columns, expected);
        }

        #[test]
        fn tab_adjusted_column_counts_from_the_last_tab(src in "[a\t\u{e9}\u{1f600}]{0,24}", at in 0usize..32) {
            let stops = tab_stops(&src);
            let at = at.min(src.len());
            let column = tab_adjusted_column(&stops, at, at);
            match src.as_bytes()[..at].iter().rposition(|byte| *byte == b'\t') {
                Some(tab) => {
                    let stop = stops.iter().find(|stop| stop.at == tab).unwrap();
                    prop_assert_eq!(column, stop.after + (at - tab - 1));
                }
                None => prop_assert_eq!(column, at),
            }
        }
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// A well-formed UTF-8 buffer with two character boundaries `at <= offset`, as `Tree::extra_before` sees them.
    fn text_with_boundaries(bytes: &[u8; 6]) -> (usize, usize) {
        let text = std::str::from_utf8(bytes);
        kani::assume(text.is_ok());
        let text = text.unwrap_or_default();
        let at: usize = kani::any_where(|at: &usize| *at <= bytes.len() && text.is_char_boundary(*at));
        let offset: usize = kani::any_where(|o: &usize| *o >= at && *o <= bytes.len() && text.is_char_boundary(*o));
        (at, offset)
    }

    #[kani::proof]
    #[kani::unwind(8)]
    fn extra_bytes_does_not_underflow_on_whole_characters() {
        let bytes: [u8; 6] = kani::any();
        let (at, offset) = text_with_boundaries(&bytes);
        let _ = extra_bytes(&bytes[at..offset]);
    }

    /// The cursor in `Tree::extra_before` stores `extra_bytes(text[..at])`, so moving it back by
    /// `extra_bytes(text[offset..at])` never underflows.
    #[kani::proof]
    #[kani::unwind(8)]
    fn extra_bytes_is_additive_over_a_split() {
        let bytes: [u8; 6] = kani::any();
        let (at, offset) = text_with_boundaries(&bytes);
        kani::cover!(at > 0 && offset > at && extra_bytes(&bytes[at..offset]) > 0);
        assert_eq!(
            extra_bytes(&bytes[..offset]),
            extra_bytes(&bytes[..at]) + extra_bytes(&bytes[at..offset])
        );
    }

    /// `partition_point` finds the tabs before `at` only if `stops` is sorted, which `tab_stops` gives by
    /// walking `src` in order.
    #[kani::proof]
    #[kani::unwind(5)]
    fn tab_column_does_not_underflow() {
        let stops: [TabStop; 3] = [0, 1, 2].map(|_| TabStop {
            at: kani::any(),
            after: kani::any(),
        });
        kani::assume(stops[0].at < stops[1].at && stops[1].at < stops[2].at);
        // Bounded so that `after + (at - stop.at - 1)` stays within a document's size.
        kani::assume(stops.iter().all(|stop| stop.at < 1 << 32 && stop.after < 1 << 32));
        let (at, offset): (usize, usize) = (kani::any(), kani::any());
        kani::assume(at < 1 << 32 && offset < 1 << 32);
        let column = tab_adjusted_column(&stops, at, offset);
        if let Some(stop) = stops.iter().rev().find(|stop| stop.at < at) {
            assert_eq!(column, stop.after + (at - stop.at - 1));
        } else {
            assert_eq!(column, offset);
        }
    }

    /// Bytes consumed are leading blanks, so they never exceed the line's `ws` or length, and the
    /// columns taken from the request and from the leftover tab add up to what was asked.
    #[kani::proof]
    #[kani::unwind(6)]
    fn consume_columns_conserves_columns() {
        let text: [u8; 4] = kani::any();
        // Documents are far below 4 GiB, so columns and offsets stay below 1 << 32.
        let start: usize = kani::any_where(|n: &usize| *n < 1 << 32);
        let columns: usize = kani::any_where(|n: &usize| *n < 1 << 32);
        let pad: usize = kani::any_where(|n: &usize| *n < 1 << 32);
        let ws = text.iter().take_while(|byte| matches!(byte, b' ' | b'\t')).count();
        let (bytes, new_pad) = consume_columns(&text, start, columns, pad);
        assert!(bytes <= ws);
        assert!(bytes <= text.len());
        let mut absolute = start;
        for &byte in &text[..bytes] {
            absolute += if byte == b' ' {
                1
            } else {
                (absolute / 4 + 1) * 4 - absolute
            };
        }
        let width = absolute - start;
        if columns <= pad + width {
            assert_eq!(columns + new_pad, pad + width);
        } else {
            assert_eq!(new_pad, 0);
        }
    }
}
