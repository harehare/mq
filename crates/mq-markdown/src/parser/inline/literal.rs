//! GFM autolink literals: `www.example.com`, `https://example.com` and `user@example.com`.
//!
//! A link runs to the first whitespace or `<`, without the punctuation, character references and
//! unbalanced `)` at its end.

use super::punctuation::is_punctuation;
use super::{Item, Scanner, Value};
use crate::node::{Link, Node, Text, Url};
use crate::parser::scan::Span;

/// Whether `char` is a symbol of the emoji blocks, which a domain may contain.
fn is_emoji(char: char) -> bool {
    matches!(char, '\u{2600}'..='\u{27BF}' | '\u{1F300}'..='\u{1FAFF}')
}

/// Whether `char` can be in a domain besides the separators `.`, `_` and `-`.
fn is_domain_char(char: char) -> bool {
    is_emoji(char) || !(char.is_whitespace() || is_punctuation(char))
}

/// Where a `]` ends the link: at the end of the text, before whitespace, or before a `(` or `[`
/// that continues a Markdown link.
fn closes_label(bytes: &[u8], index: usize) -> bool {
    bytes[index] == b']' && matches!(bytes.get(index + 1), None | Some(b'\t' | b'\n' | b' ' | b'(' | b'['))
}

/// The end of the autolink whose domain starts at `start`, with the trailing punctuation left out.
fn autolink_end(src: &str, start: usize) -> usize {
    let bytes = src.as_bytes();
    let mut end = start;
    for (offset, char) in src[start..].char_indices() {
        if char.is_whitespace() || char == '<' || closes_label(bytes, start + offset) {
            break;
        }
        end = start + offset + char.len_utf8();
    }

    // The trailing punctuation starts where only punctuation is left up to the end.
    let mut trailing = end;
    while trailing > start {
        match bytes[trailing - 1] {
            b'!' | b'"' | b'\'' | b')' | b'*' | b',' | b'.' | b':' | b'?' | b']' | b'_' | b'~' => trailing -= 1,
            b';' => {
                // A character reference such as `&amp;` goes as a whole.
                let letters = bytes[start..trailing - 1]
                    .iter()
                    .rev()
                    .take_while(|b| b.is_ascii_alphabetic())
                    .count();
                let reference = trailing - 1 - letters;
                trailing = if letters > 0 && reference > start && bytes[reference - 1] == b'&' {
                    reference - 1
                } else {
                    trailing - 1
                };
            }
            _ => break,
        }
    }

    // A `)` that closes a `(` of the link is part of it.
    let open = bytes[start..trailing].iter().filter(|b| **b == b'(').count();
    let mut closed = bytes[start..trailing].iter().filter(|b| **b == b')').count();
    while trailing < end && bytes[trailing] == b')' && closed < open {
        closed += 1;
        trailing += 1;
    }
    trailing
}

/// The domain at the start of `text`, valid or not.
fn domain(text: &str) -> &str {
    let length = text
        .find(|char: char| !(matches!(char, '.' | '_' | '-') || is_domain_char(char)))
        .unwrap_or(text.len());
    &text[..length]
}

/// Whether `domain` has a character besides the separators, and no `_` in its last two segments.
fn is_valid_domain(domain: &str) -> bool {
    let underscore_free = domain.rsplit('.').take(2).all(|segment| !segment.contains('_'));
    underscore_free && domain.chars().any(is_domain_char)
}

/// The end of the autolink whose domain starts at `start`, if the domain is valid.
fn valid_autolink_end(src: &str, start: usize) -> Option<usize> {
    // The link may end before the separators that end the domain. Neither form being valid rules the link
    // out without reading it to its end, which would be quadratic for many such links in a row.
    let whole = domain(&src[start..]);
    if !is_valid_domain(whole) && !is_valid_domain(whole.trim_end_matches(['.', '_'])) {
        return None;
    }
    let end = autolink_end(src, start);
    is_valid_domain(domain(&src[start..end])).then_some(end)
}

/// Matches `http://` or `https://` followed by a domain and a path.
fn protocol(src: &str, pos: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    if pos > 0 && bytes[pos - 1].is_ascii_alphabetic() {
        return None;
    }
    let letters = bytes[pos..]
        .iter()
        .take(5)
        .take_while(|b| b.is_ascii_alphabetic())
        .count();
    let name = src[pos..pos + letters].to_ascii_lowercase();
    if !matches!(name.as_str(), "http" | "https") || !src[pos + letters..].starts_with("://") {
        return None;
    }
    valid_autolink_end(src, pos + letters + 3)
}

/// Matches `www.` followed by a domain and a path.
fn www(src: &str, pos: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    if pos > 0
        && !matches!(
            bytes[pos - 1],
            b'\t' | b'\n' | b' ' | b'(' | b'*' | b'_' | b'[' | b']' | b'~'
        )
    {
        return None;
    }
    let prefix = bytes.get(pos..pos + 4)?;
    if !prefix[..3].eq_ignore_ascii_case(b"www") || prefix[3] != b'.' || pos + 4 >= bytes.len() {
        return None;
    }
    valid_autolink_end(src, pos)
}

/// The end of the `http://`, `https://` or `www.` autolink literal that starts at `pos`, if one does.
#[cfg(feature = "html-to-markdown")]
pub(crate) fn url_end(src: &str, pos: usize) -> Option<usize> {
    match src.as_bytes().get(pos)? {
        b'w' | b'W' => www(src, pos),
        b'h' | b'H' => protocol(src, pos),
        _ => None,
    }
}

/// Handles `h` or `w` at the scanner position: a protocol or `www.` autolink.
pub(super) fn url(scanner: &mut Scanner<'_>) {
    let context = scanner.context;
    let src = context.src();
    let pos = scanner.pos;
    let is_www = matches!(src.as_bytes()[pos], b'w' | b'W');
    let end = if is_www { www(src, pos) } else { protocol(src, pos) };

    let Some(end) = end.filter(|&end| end > pos) else {
        scanner.pos += 1;
        return;
    };
    let text = &src[pos..end];
    let position = Some(context.position(pos, end));
    let node = Node::from(Link {
        url: Url(if is_www {
            format!("http://{text}")
        } else {
            text.to_string()
        }),
        title: None,
        values: vec![Node::Text(Text {
            value: text.to_string(),
            position: position.clone(),
            escaped: false,
        })],
        position,
    });
    scanner.push_node(node, end);
}

/// The start of the local part of an email address that ends at `at`, not before `min`.
fn local_start(bytes: &[u8], min: usize, at: usize) -> Option<usize> {
    let mut index = at;
    while index > min && matches!(bytes[index - 1], b'+' | b'-' | b'.' | b'0'..=b'9' | b'A'..=b'Z' | b'_' | b'a'..=b'z')
    {
        index -= 1;
    }
    (index != at).then_some(index)
}

/// The end of the domain of an email address that starts at `start`.
fn email_domain(bytes: &[u8], start: usize, xmpp: bool) -> Option<usize> {
    let mut index = start;
    let mut dot = false;

    while index < bytes.len() {
        match bytes[index] {
            b'-' | b'0'..=b'9' | b'A'..=b'Z' | b'_' | b'a'..=b'z' => {}
            b'/' if xmpp => {}
            b'.' if bytes.get(index + 1).is_some_and(u8::is_ascii_alphanumeric) => dot = true,
            _ => break,
        }
        index += 1;
    }

    (index > start && dot && matches!(bytes[index - 1], b'.' | b'A'..=b'Z' | b'a'..=b'z')).then_some(index)
}

/// The email addresses in `text`: where each starts and ends, and whether `mailto:` is to be added.
fn find_emails(text: &str) -> Vec<(usize, usize, bool)> {
    let bytes = text.as_bytes();
    let mut emails = Vec::new();
    let mut min = 0;
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index] == b'@'
            && let Some(mut from) = local_start(bytes, min, index)
        {
            // `mailto:` and `xmpp:` are part of the link and are not prefixed again.
            let (mut prefixed, mut xmpp) = (true, false);
            if from > min && bytes[from - 1] == b':' {
                let mut word = from - 1;
                while word > min && bytes[word - 1].is_ascii_alphanumeric() {
                    word -= 1;
                }
                let name = text[word..from - 1].to_ascii_lowercase();
                if name == "xmpp" || name == "mailto" {
                    (from, prefixed, xmpp) = (word, false, name == "xmpp");
                }
            }
            if let Some(to) = email_domain(bytes, index + 1, xmpp).filter(|&to| bytes.get(to) != Some(&b'@')) {
                emails.push((from, to, prefixed));
                min = to;
                index = to;
                continue;
            }
        }
        index += 1;
    }
    emails
}

/// The source range and the decoded text of an item that is plain data: text, escapes and character
/// references included, and delimiters and brackets that were not used.
fn data<'a>(src: &'a str, item: &'a Item) -> Option<(Span, &'a str)> {
    let (range, text) = match item {
        Item::Text { start, end, value } => (
            Span::new(*start, *end),
            match value {
                Value::Slice(span) => span.of(src),
                Value::Owned(value) => value,
            },
        ),
        Item::Delim(delim) => {
            let range = Span::new(delim.start, delim.start + delim.count);
            (range, range.of(src))
        }
        Item::Open(opener) => {
            let range = Span::new(opener.start, opener.start + if opener.image { 2 } else { 1 });
            (range, range.of(src))
        }
        _ => return None,
    };
    (!matches!(src.as_bytes()[range.start], b'\n' | b'\r')).then_some((range, text))
}

/// Moves `group`, a run of plain data, to `out`, turning the email addresses in it into links.
fn split_emails(src: &str, group: &mut Vec<Item>, out: &mut Vec<Item>) {
    let mut text = String::new();
    // The source range of each item, and where its text starts in `text`.
    let pieces: Vec<(Span, usize)> = group
        .iter()
        .filter_map(|item| data(src, item))
        .map(|(range, part)| {
            let offset = text.len();
            text.push_str(part);
            (range, offset)
        })
        .collect();

    // The offset in the source of an offset in `text`. Inside an item, the two differ by a constant:
    // only items of one character are decoded.
    let in_source = |offset: usize, end: bool| {
        let index = pieces.partition_point(|&(_, start)| if end { start < offset } else { start <= offset }) - 1;
        let (range, start) = pieces[index];
        let next = pieces.get(index + 1).map_or(text.len(), |&(_, next)| next);
        if offset == next {
            range.end
        } else if offset == start {
            range.start
        } else {
            range.start + (offset - start)
        }
    };
    let emails: Vec<(Span, bool, &str)> = find_emails(&text)
        .into_iter()
        .map(|(from, to, prefixed)| {
            (
                Span::new(in_source(from, false), in_source(to, true)),
                prefixed,
                &text[from..to],
            )
        })
        .collect();

    let slice = |start: usize, end: usize| Item::Text {
        start,
        end,
        value: Value::Slice(Span::new(start, end)),
    };
    let mut emails = emails.into_iter().peekable();
    // Where the last address ends, which may be in a later item than the one it starts in.
    let mut linked = 0;
    for (item, &(range, _)) in group.drain(..).zip(&pieces) {
        if linked <= range.start && emails.peek().is_none_or(|(email, ..)| email.start >= range.end) {
            out.push(item);
            continue;
        }
        let mut at = range.start.max(linked);
        while let Some((email, prefixed, address)) = emails.next_if(|(email, ..)| email.start < range.end) {
            if email.start > at {
                out.push(slice(at, email.start));
            }
            out.push(Item::Email {
                start: email.start,
                end: email.end,
                prefixed,
                address: address.into(),
            });
            linked = email.end;
            at = linked;
        }
        if at < range.end {
            out.push(slice(at, range.end));
        }
    }
}

/// Links the email addresses found in runs of plain data. A line ending ends a run.
pub(super) fn link_emails(src: &str, items: Vec<Item>) -> Vec<Item> {
    let mut out = Vec::with_capacity(items.len());
    let mut group: Vec<Item> = Vec::new();
    let mut at_sign = false;

    let finish = |group: &mut Vec<Item>, at_sign: &mut bool, out: &mut Vec<Item>| {
        if std::mem::take(at_sign) {
            split_emails(src, group, out);
        } else {
            out.append(group);
        }
    };

    for item in items {
        match data(src, &item) {
            Some((_, text)) => {
                at_sign |= text.contains('@');
                group.push(item);
            }
            None => {
                finish(&mut group, &mut at_sign, &mut out);
                out.push(item);
            }
        }
    }
    finish(&mut group, &mut at_sign, &mut out);

    out
}
