use std::fmt::Write;
use std::str::FromStr;

use tower_lsp_server::ls_types::Uri;
use url::{Position, Url};

/// Converts to an LSP URI, percent-encoding what `Url` leaves raw but RFC 3986 forbids.
pub(crate) fn to_uri(url: &Url) -> Option<Uri> {
    Uri::from_str(url.as_str())
        .ok()
        .or_else(|| Uri::from_str(&escape(url)).ok())
}

fn escape(url: &Url) -> String {
    // The authority is kept as is, since IPv6 hosts require brackets.
    let mut out = url[..Position::BeforePath].to_string();
    let rest = &url[Position::BeforePath..];

    for (i, c) in rest.char_indices() {
        let is_escape = c == '%'
            && rest
                .get(i + 1..i + 3)
                .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()));

        if is_escape || c.is_ascii_alphanumeric() || "-._~!$&'()*+,;=:@/?#".contains(c) {
            out.push(c);
        } else {
            for byte in c.encode_utf8(&mut [0; 4]).bytes() {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    #[case::plain("file:///a/b.mq", "file:///a/b.mq")]
    #[case::brackets("file:///[id]/a.mq", "file:///%5Bid%5D/a.mq")]
    #[case::pipe_and_caret("file:///a|b^c.mq", "file:///a%7Cb%5Ec.mq")]
    #[case::lone_percent("file:///100%.mq", "file:///100%25.mq")]
    #[case::already_encoded("file:///a%20[b].mq", "file:///a%20%5Bb%5D.mq")]
    #[case::ipv6_host("http://[::1]/[a].mq", "http://[::1]/%5Ba%5D.mq")]
    fn test_to_uri(#[case] url: &str, #[case] expected: &str) {
        let uri = to_uri(&Url::parse(url).unwrap()).unwrap();
        assert_eq!(uri.as_str(), expected);
    }
}
