//! Replaces control characters in text written to a terminal, so that a document cannot clear
//! the screen, retitle the window or overwrite earlier lines.

use std::borrow::Cow;
use std::io::{self, IsTerminal, Write};

/// Longest escape sequence held back while deciding whether it is a color.
const MAX_SEQUENCE: usize = 64;
const ESC: u8 = 0x1b;
/// Lead byte of the UTF-8 encoding of U+0080 to U+00BF.
const C1_LEAD: u8 = 0xc2;

/// Cached, as `--stream` asks for every result.
pub(crate) fn stdout_is_terminal() -> bool {
    static IS_TERMINAL: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| io::stdout().is_terminal());
    *IS_TERMINAL
}

/// How text bound for a stream is treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Filter {
    /// Written as is.
    Off,
    /// Every control character but newline and tab is replaced.
    Plain,
    /// Like `Plain`, but color (SGR) sequences pass.
    KeepColor,
}

impl Filter {
    /// `Off` unless stdout is a terminal.
    pub(crate) fn stdout(raw: bool, color: bool) -> Self {
        Self::new(raw, stdout_is_terminal(), color)
    }

    /// `Off` unless stderr is a terminal.
    pub(crate) fn stderr(raw: bool, color: bool) -> Self {
        Self::new(raw, io::stderr().is_terminal(), color)
    }

    fn new(raw: bool, is_terminal: bool, color: bool) -> Self {
        match (raw || !is_terminal, color) {
            (true, _) => Filter::Off,
            (false, true) => Filter::KeepColor,
            (false, false) => Filter::Plain,
        }
    }

    /// Filters a complete piece of text.
    pub(crate) fn apply(self, text: &str) -> Cow<'_, str> {
        if self == Filter::Off || !text.bytes().any(is_suspect) {
            return Cow::Borrowed(text);
        }

        let mut writer = TerminalWriter::new(Vec::with_capacity(text.len()), self);
        // Writing to a Vec cannot fail.
        let _ = writer.write_all(text.as_bytes()).and_then(|()| writer.finish());
        Cow::Owned(String::from_utf8_lossy(&writer.inner).into_owned())
    }

    /// The function form of [`apply`](Self::apply), for `NativeIo`.
    pub(crate) fn function(self) -> Option<fn(&str) -> Cow<'_, str>> {
        match self {
            Filter::Off => None,
            Filter::Plain => Some(|text| Filter::Plain.apply(text)),
            Filter::KeepColor => Some(|text| Filter::KeepColor.apply(text)),
        }
    }
}

/// Bytes that may have to be replaced.
fn is_suspect(byte: u8) -> bool {
    matches!(byte, 0..=0x08 | 0x0b..=0x1f | 0x7f | C1_LEAD)
}

enum State {
    Text,
    /// A `\r`, allowed only before `\n`.
    CarriageReturn,
    /// The first byte of what may be a C1 character.
    C1,
    /// An escape sequence that may be a color.
    Escape {
        buf: [u8; MAX_SEQUENCE],
        len: usize,
    },
}

/// Filters while writing through, holding back at most [`MAX_SEQUENCE`] bytes.
/// Call [`finish`](Self::finish) once done.
pub(crate) struct TerminalWriter<W: Write> {
    inner: W,
    filter: Filter,
    state: State,
}

impl<W: Write> TerminalWriter<W> {
    pub(crate) fn new(inner: W, filter: Filter) -> Self {
        Self {
            inner,
            filter,
            state: State::Text,
        }
    }

    /// Writes out what was held back and flushes.
    pub(crate) fn finish(&mut self) -> io::Result<()> {
        match std::mem::replace(&mut self.state, State::Text) {
            State::Text => {}
            State::CarriageReturn => self.replace(b'\r')?,
            State::C1 => self.inner.write_all(&[C1_LEAD])?,
            State::Escape { buf, len } => self.reject(&buf[..len])?,
        }
        self.inner.flush()
    }

    /// Writes the visible stand-in for an ASCII control character.
    fn replace(&mut self, byte: u8) -> io::Result<()> {
        // Control Pictures block: U+2400 + code, and U+2421 for DEL.
        let picture = if byte == 0x7f { 0x21 } else { byte };
        self.inner.write_all(&[0xe2, 0x90, 0x80 + picture])
    }

    /// Writes an unfinished or non-color sequence with its `ESC` made visible.
    fn reject(&mut self, sequence: &[u8]) -> io::Result<()> {
        self.replace(ESC)?;
        self.inner.write_all(&sequence[1..])
    }

    fn filter_write(&mut self, data: &[u8]) -> io::Result<()> {
        // Start of the run not yet written.
        let mut clean = 0;
        let mut i = 0;

        while i < data.len() {
            let byte = data[i];
            // Whether `byte` is dealt with here. Otherwise it is read again as text.
            let mut consumed = true;

            match std::mem::replace(&mut self.state, State::Text) {
                State::Text => {
                    if !is_suspect(byte) {
                        i += 1;
                        continue;
                    }
                    self.inner.write_all(&data[clean..i])?;
                    match byte {
                        b'\r' => self.state = State::CarriageReturn,
                        C1_LEAD => self.state = State::C1,
                        ESC if self.filter == Filter::KeepColor => {
                            let mut buf = [0; MAX_SEQUENCE];
                            buf[0] = ESC;
                            self.state = State::Escape { buf, len: 1 };
                        }
                        _ => self.replace(byte)?,
                    }
                }
                State::CarriageReturn => {
                    if byte == b'\n' {
                        self.inner.write_all(b"\r")?;
                    } else {
                        self.replace(b'\r')?;
                    }
                    consumed = false;
                }
                State::C1 => {
                    if (0x80..=0x9f).contains(&byte) {
                        self.inner.write_all("\u{fffd}".as_bytes())?;
                    } else {
                        self.inner.write_all(&[C1_LEAD])?;
                        consumed = false;
                    }
                }
                State::Escape { mut buf, len } => {
                    let is_parameter = len >= 2 && matches!(byte, b'0'..=b'9' | b';' | b':');
                    if len >= 2 && byte == b'm' {
                        self.inner.write_all(&buf[..len])?;
                        self.inner.write_all(b"m")?;
                    } else if ((len == 1 && byte == b'[') || is_parameter) && len < MAX_SEQUENCE {
                        buf[len] = byte;
                        self.state = State::Escape { buf, len: len + 1 };
                    } else {
                        self.reject(&buf[..len])?;
                        consumed = false;
                    }
                }
            }

            if consumed {
                i += 1;
            }
            clean = i;
        }

        if matches!(self.state, State::Text) {
            self.inner.write_all(&data[clean..])?;
        }
        Ok(())
    }
}

impl<W: Write> Write for TerminalWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.filter == Filter::Off {
            return self.inner.write(buf);
        }
        self.filter_write(buf)?;
        Ok(buf.len())
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        if self.filter == Filter::Off {
            return self.inner.write_all(buf);
        }
        self.filter_write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use rstest::rstest;

    #[rstest]
    #[case::plain_text("# a\n\tb é\n", "# a\n\tb é\n")]
    #[case::crlf("a\r\nb", "a\r\nb")]
    #[case::lone_cr("a\rb", "a␍b")]
    #[case::trailing_cr("a\r", "a␍")]
    #[case::cr_before_crlf("\r\r\n", "␍\r\n")]
    #[case::clear_screen("\x1b[2J\x1b[H", "␛[2J␛[H")]
    #[case::window_title("\x1b]0;x\x07", "␛]0;x␇")]
    #[case::nul_and_del("\0\x7f", "␀␡")]
    #[case::c1("\u{9b}2J", "\u{fffd}2J")]
    #[case::latin1_after_c2("\u{a9}\u{bf}", "\u{a9}\u{bf}")]
    #[case::escape_before_escape("\x1b\x1b[0m", "␛\x1b[0m")]
    #[case::unfinished_color("\x1b[31", "␛[31")]
    fn test_keep_color(#[case] input: &str, #[case] expected: &str) {
        assert_eq!(Filter::KeepColor.apply(input), expected);
    }

    #[rstest]
    #[case::basic("\x1b[31mred\x1b[0m")]
    #[case::true_color("\x1b[38;2;255;0;0mred\x1b[m")]
    fn test_color(#[case] input: &str) {
        assert_eq!(Filter::KeepColor.apply(input), input);
        assert_eq!(Filter::Plain.apply(input), input.replace('\x1b', "␛"));
        assert_eq!(Filter::Off.apply(input), input);
    }

    #[test]
    fn test_overlong_sequence_is_rejected() {
        let input = format!("\x1b[{}m", "1;".repeat(MAX_SEQUENCE));
        assert_eq!(Filter::KeepColor.apply(&input), input.replace('\x1b', "␛"));
    }

    #[rstest]
    #[case::raw(true, true, true, Filter::Off)]
    #[case::not_terminal(false, false, true, Filter::Off)]
    #[case::color(false, true, true, Filter::KeepColor)]
    #[case::no_color(false, true, false, Filter::Plain)]
    fn test_new(#[case] raw: bool, #[case] is_terminal: bool, #[case] color: bool, #[case] expected: Filter) {
        assert_eq!(Filter::new(raw, is_terminal, color), expected);
    }

    fn filter_in_chunks(filter: Filter, chunks: &[&[u8]]) -> Vec<u8> {
        let mut writer = TerminalWriter::new(Vec::new(), filter);
        for chunk in chunks {
            writer.write_all(chunk).unwrap();
        }
        writer.finish().unwrap();
        writer.inner
    }

    fn text() -> impl Strategy<Value = String> {
        let piece = prop_oneof![
            Just("\x1b".to_string()),
            Just("[".to_string()),
            Just("1;".to_string()),
            Just("m".to_string()),
            Just("\r".to_string()),
            Just("\n".to_string()),
            Just("\u{9b}".to_string()),
            Just("\u{a9}".to_string()),
            any::<char>().prop_map(String::from),
        ];
        proptest::collection::vec(piece, 0..40).prop_map(|pieces| pieces.concat())
    }

    proptest! {
        #[test]
        fn test_splitting_does_not_change_output(input in text(), at in any::<prop::sample::Index>()) {
            let bytes = input.as_bytes();
            let (head, tail) = bytes.split_at(at.index(bytes.len() + 1));
            let whole = filter_in_chunks(Filter::KeepColor, &[bytes]);
            prop_assert_eq!(&filter_in_chunks(Filter::KeepColor, &[head, tail]), &whole);
            let single: Vec<&[u8]> = bytes.chunks(1).collect();
            prop_assert_eq!(&filter_in_chunks(Filter::KeepColor, &single), &whole);
        }

        #[test]
        fn test_only_newline_and_tab_remain(input in text()) {
            let output = Filter::Plain.apply(&input).replace("\r\n", "\n");
            prop_assert!(output.chars().all(|c| !c.is_control() || c == '\n' || c == '\t'));
        }
    }
}
