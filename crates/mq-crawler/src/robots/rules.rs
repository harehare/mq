//! robots.txt parsing and matching as described in RFC 9309.

use std::fmt::Write as _;
use std::time::Duration;

/// Consecutive `user-agent` lines and the `Crawl-delay` that follows them.
#[derive(Debug, Default)]
struct Group {
    agents: Vec<String>,
    crawl_delay: Option<Duration>,
    /// Index into [`Rules::rule_sets`]. Groups separated only by `Crawl-delay` share one.
    rule_set: usize,
}

#[derive(Debug)]
struct Rule {
    allow: bool,
    pattern: Pattern,
}

/// A path pattern with `*` wildcards and an optional `$` end anchor.
#[derive(Debug)]
struct Pattern {
    /// Normalized, so every remaining `*` is a wildcard.
    /// Kept unsplit because a hostile file could hold millions of segments.
    value: String,
    anchored: bool,
    /// Specificity: the longest matching pattern wins.
    octets: usize,
}

impl Pattern {
    fn new(value: &str) -> Self {
        let (body, anchored) = match value.strip_suffix('$') {
            Some(body) => (body, true),
            None => (value, false),
        };
        let value = body.split('*').map(normalize).collect::<Vec<_>>().join("*");
        Self {
            octets: octet_count(&value) + usize::from(anchored),
            value: unescape_query(&value),
            anchored,
        }
    }

    /// `path` must already be normalized.
    fn matches(&self, path: &str) -> bool {
        let Some((first, rest)) = self.value.split_once('*') else {
            return path
                .strip_prefix(self.value.as_str())
                .is_some_and(|remaining| !self.anchored || remaining.is_empty());
        };
        let Some(mut remaining) = path.strip_prefix(first) else {
            return false;
        };
        let (middle, last) = rest.rsplit_once('*').unwrap_or(("", rest));
        // Taking the leftmost occurrence leaves the most room for later segments.
        for segment in middle.split('*') {
            match remaining.find(segment) {
                Some(at) => remaining = &remaining[at + segment.len()..],
                None => return false,
            }
        }
        if self.anchored {
            remaining.ends_with(last)
        } else {
            remaining.contains(last)
        }
    }
}

/// Brings rules and URL paths to one percent-encoding so they compare octet by octet.
fn normalize(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        let escaped = (byte == b'%')
            .then(|| bytes.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| Some((hex_digit(hex[0])? << 4) | hex_digit(hex[1])?));
        let (byte, encode) = match escaped {
            Some(decoded) => {
                i += 3;
                let unreserved = decoded.is_ascii_alphanumeric() || b"-._~".contains(&decoded);
                (decoded, !unreserved)
            }
            None => {
                i += 1;
                // `*` and `$` are special in rules, so literal ones are matched as `%2A` and `%24`.
                (byte, !byte.is_ascii_graphic() || b"*$\"<>`{}".contains(&byte))
            }
        };
        if encode {
            let _ = write!(out, "%{byte:02X}");
        } else {
            out.push(char::from(byte));
        }
    }
    out
}

/// Unescapes reserved characters in the query of a normalized `value`, so that
/// `?url=https%3A%2F%2Fa` equals `?url=https://a`. Characters that may separate
/// parameters or stand for a space (`&`, `=`, `;`, `+`, `#`) stay escaped.
fn unescape_query(value: &str) -> String {
    let (path, mut query) = value.split_at(value.find('?').unwrap_or(value.len()));
    let mut out = String::with_capacity(value.len());
    out.push_str(path);
    while let Some(at) = query.find('%') {
        out.push_str(&query[..at]);
        let raw = match query.get(at..at + 3) {
            Some("%21") => '!',
            Some("%27") => '\'',
            Some("%28") => '(',
            Some("%29") => ')',
            Some("%2C") => ',',
            Some("%2F") => '/',
            Some("%3A") => ':',
            Some("%3F") => '?',
            Some("%40") => '@',
            Some("%5B") => '[',
            Some("%5D") => ']',
            _ => {
                out.push('%');
                query = &query[at + 1..];
                continue;
            }
        };
        out.push(raw);
        query = &query[at + 3..];
    }
    out.push_str(query);
    out
}

/// Length of a normalized `value`, counting `%XX` as the one octet it stands for.
/// Escaped and literal forms must rank alike, as `*` can match either in a query.
fn octet_count(value: &str) -> usize {
    let escapes = value
        .as_bytes()
        .windows(3)
        .filter(|w| w[0] == b'%' && w[1].is_ascii_hexdigit() && w[2].is_ascii_hexdigit())
        .count();
    value.len() - 2 * escapes
}

fn hex_digit(byte: u8) -> Option<u8> {
    char::from(byte).to_digit(16).map(|d| d as u8)
}

/// Names a group may use for `user_agent`, most specific first.
/// `mq crawler/0.1 (...)` is matched by `mq-crawler`, `mq crawler` and `mq`.
fn product_tokens(user_agent: &str) -> Vec<String> {
    let name = user_agent
        .split(['/', '('])
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let mut tokens = vec![name.replace(' ', "-"), name.clone()];
    if let Some(first) = name.split_whitespace().next() {
        tokens.push(first.to_string());
    }
    tokens.dedup();
    tokens
}

/// The parsed groups of one robots.txt file.
#[derive(Debug, Default)]
pub(super) struct Rules {
    groups: Vec<Group>,
    rule_sets: Vec<Vec<Rule>>,
}

impl Rules {
    pub(super) fn parse(text: &str) -> Self {
        let mut groups: Vec<Group> = Vec::new();
        let mut rule_sets: Vec<Vec<Rule>> = Vec::new();
        // Only `allow` and `disallow` end the agents sharing a rule set (RFC 9309, 2.2.4),
        // while `crawl-delay` applies just to the agent lines directly above it.
        let mut sharing_rules = false;
        let mut collecting_agents = false;

        for line in text.trim_start_matches('\u{feff}').split(['\n', '\r']) {
            let line = line.split('#').next().unwrap_or_default();
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let (key, value) = (key.trim().to_ascii_lowercase(), value.trim());

            if key == "user-agent" {
                if !sharing_rules {
                    rule_sets.push(Vec::new());
                    sharing_rules = true;
                }
                if !collecting_agents {
                    groups.push(Group {
                        rule_set: rule_sets.len() - 1,
                        ..Default::default()
                    });
                    collecting_agents = true;
                }
                if let Some(group) = groups.last_mut() {
                    let token = value.split('/').next().unwrap_or_default().trim();
                    group.agents.push(token.to_ascii_lowercase());
                }
                continue;
            }

            if !matches!(key.as_str(), "allow" | "disallow" | "crawl-delay") {
                continue;
            }
            collecting_agents = false;
            let (Some(group), Some(rules)) = (groups.last_mut(), rule_sets.last_mut()) else {
                continue;
            };
            if key == "crawl-delay" {
                let delay = value
                    .parse()
                    .ok()
                    .and_then(|secs| Duration::try_from_secs_f64(secs).ok());
                group.crawl_delay = delay.or(group.crawl_delay);
                continue;
            }
            sharing_rules = false;
            if !value.is_empty() {
                rules.push(Rule {
                    allow: key == "allow",
                    pattern: Pattern::new(value),
                });
            }
        }

        Self { groups, rule_sets }
    }

    /// Every group naming the most specific matching token, or else every `*` group.
    fn groups_for(&self, user_agent: &str) -> Vec<&Group> {
        product_tokens(user_agent)
            .into_iter()
            .chain(["*".to_string()])
            .map(|token| {
                self.groups
                    .iter()
                    .filter(|group| group.agents.contains(&token))
                    .collect::<Vec<_>>()
            })
            .find(|groups| !groups.is_empty())
            .unwrap_or_default()
    }

    /// Indices of the rule sets for `user_agent`, each listed once however many groups share it.
    fn rule_sets_for(&self, user_agent: &str) -> Vec<usize> {
        let mut indices: Vec<_> = self
            .groups_for(user_agent)
            .into_iter()
            .map(|group| group.rule_set)
            .collect();
        // Groups are in file order, so equal indices are adjacent.
        indices.dedup();
        indices
    }

    /// `target` is the URL path, followed by `?query` if there is one.
    pub(super) fn is_allowed(&self, target: &str, user_agent: &str) -> bool {
        if target == "/robots.txt" {
            return true;
        }
        let target = normalize(target);
        // A rule without `?` cannot tell that it targets the query, so both forms are tried.
        let unescaped = unescape_query(&target);
        self.rule_sets_for(user_agent)
            .into_iter()
            .flat_map(|index| &self.rule_sets[index])
            .filter(|rule| rule.pattern.matches(&target) || rule.pattern.matches(&unescaped))
            // On equal length, `true` sorts higher, so `Allow` wins.
            .max_by_key(|rule| (rule.pattern.octets, rule.allow))
            .is_none_or(|rule| rule.allow)
    }

    pub(super) fn crawl_delay(&self, user_agent: &str) -> Option<Duration> {
        self.groups_for(user_agent)
            .into_iter()
            .filter_map(|group| group.crawl_delay)
            .max()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use rstest::rstest;

    const UA: &str = "mq crawler/0.1 (https://mqlang.org/)";

    #[rstest]
    #[case::allow_root_first("Allow: /\nDisallow: /private/", "/private/x", false)]
    #[case::allow_root_other("Allow: /\nDisallow: /private/", "/public", true)]
    #[case::disallow_root_with_allow("Disallow: /\nAllow: /public/", "/public/x", true)]
    #[case::longest_allow("Disallow: /docs/\nAllow: /docs/public/", "/docs/public/a", true)]
    #[case::longest_disallow("Disallow: /docs/\nAllow: /docs/public/", "/docs/a", false)]
    #[case::tie_prefers_allow("Disallow: /page\nAllow: /page", "/page", true)]
    #[case::wildcard("Disallow: /*.pdf", "/a/b.pdf", false)]
    #[case::wildcard_miss("Disallow: /*.pdf", "/a/b.html", true)]
    #[case::wildcard_middle("Disallow: /a/*/c", "/a/x/y/c/d", false)]
    #[case::anchor("Disallow: /*.pdf$", "/a.pdf", false)]
    #[case::anchor_miss("Disallow: /*.pdf$", "/a.pdf?x=1", true)]
    #[case::anchor_exact("Disallow: /a$", "/ab", true)]
    #[case::anchor_repeated_suffix("Disallow: /*ab$", "/abab", false)]
    #[case::anchor_no_overlap("Disallow: /ab*b$", "/ab", true)]
    #[case::query("Disallow: /search?q=", "/search?q=mq", false)]
    #[case::query_wildcard("Disallow: /*?", "/a?b=1", false)]
    #[case::query_absent("Disallow: /*?", "/a", true)]
    #[case::case_sensitive("Disallow: /Private", "/private", true)]
    #[case::non_ascii_rule("Disallow: /日本", "/%E6%97%A5%E6%9C%AC", false)]
    #[case::encoded_unreserved("Disallow: /%7Ejoe", "/~joe", false)]
    #[case::encoded_hex_case("Disallow: /a%2fb", "/a%2Fb", false)]
    #[case::encoded_slash_is_distinct("Disallow: /a%2Fb", "/a/b", true)]
    #[case::query_escaped_rule("Disallow: /f?url=https%3A%2F%2Fa.b$", "/f?url=https://a.b", false)]
    #[case::query_escaped_target("Disallow: /f?url=https://a.b$", "/f?url=https%3a%2f%2Fa.b", false)]
    #[case::query_rule_without_question_mark("Disallow: /*url=https://", "/f?url=https://a.b", false)]
    #[case::query_escaped_rule_without_question_mark("Disallow: /*url=https%3A", "/f?url=https%3A//a.b", false)]
    #[case::query_escaped_beats_wildcard("Allow: /*%2F%2F\nDisallow: /?q=%2F%2Fa", "/?q=%2F%2Fa", false)]
    #[case::query_literal_beats_wildcard("Allow: /*%2F%2F\nDisallow: /?q=//a", "/?q=%2F%2Fa", false)]
    #[case::query_literal_target_beats_wildcard("Allow: /*//\nDisallow: /?q=%2F%2Fa", "/?q=//a", false)]
    #[case::query_longer_wildcard_wins("Allow: /*=%2F%2Fab\nDisallow: /?q=//", "/?q=%2F%2Fab", true)]
    #[case::query_separator_is_distinct("Disallow: /f?a=1%26b", "/f?a=1&b", true)]
    #[case::literal_star("Disallow: /a%2Ab", "/a*b", false)]
    #[case::literal_star_is_not_wildcard("Disallow: /a%2Ab", "/axb", true)]
    #[case::literal_dollar("Disallow: /a$b", "/a$b", false)]
    #[case::empty_disallow("Disallow:", "/a", true)]
    #[case::robots_txt_itself("Disallow: /", "/robots.txt", true)]
    #[case::comment("Disallow: /a # note", "/a", false)]
    fn test_is_allowed(#[case] rules: &str, #[case] target: &str, #[case] expected: bool) {
        let rules = Rules::parse(&format!("User-agent: *\n{rules}"));
        assert_eq!(rules.is_allowed(target, UA), expected);
    }

    #[rstest]
    #[case::hyphenated("User-agent: MQ-Crawler\nDisallow: /", false)]
    #[case::header_name("User-agent: mq crawler\nDisallow: /", false)]
    #[case::short("User-agent: mq\nDisallow: /", false)]
    #[case::version("User-agent: mq-crawler/2.0\nDisallow: /", false)]
    #[case::substring("User-agent: crawl\nDisallow: /", true)]
    #[case::own_group_replaces_wildcard("User-agent: *\nDisallow: /\nUser-agent: mq\nDisallow: /x", true)]
    #[case::most_specific("User-agent: mq\nDisallow: /\nUser-agent: mq-crawler\nDisallow: /x", true)]
    #[case::shared_group("User-agent: mq\nUser-agent: other\nDisallow: /", false)]
    #[case::merged_groups("User-agent: *\nAllow: /b\nUser-agent: *\nDisallow: /", false)]
    #[case::sitemap_keeps_group("User-agent: mq\nSitemap: /s.xml\nUser-agent: b\nDisallow: /", false)]
    #[case::crawl_delay_keeps_group("User-agent: mq\nCrawl-delay: 2\nUser-agent: b\nDisallow: /", false)]
    #[case::empty_disallow_ends_group("User-agent: mq\nDisallow:\nUser-agent: b\nDisallow: /", true)]
    #[case::rule_before_group("Disallow: /", true)]
    #[case::bom_and_cr("\u{feff}User-agent: *\rDisallow: /", false)]
    fn test_group_selection(#[case] text: &str, #[case] expected: bool) {
        assert_eq!(Rules::parse(text).is_allowed("/a", UA), expected);
    }

    #[test]
    fn test_shared_rule_set_is_selected_once() {
        let text = "User-agent: mq\nCrawl-delay: 1\n".repeat(3) + "Disallow: /a\nUser-agent: mq\nDisallow: /b";
        let rules = Rules::parse(&text);
        assert_eq!(rules.groups_for(UA).len(), 4);
        assert_eq!(rules.rule_sets_for(UA), [0, 1]);
    }

    #[rstest]
    #[case::own("User-agent: *\nCrawl-delay: 9\nUser-agent: mq\nCrawl-delay: 2.5", Some(2.5))]
    #[case::wildcard("User-agent: *\nCrawl-delay: 3", Some(3.0))]
    #[case::first_of_shared_rules(
        "User-agent: mq\nCrawl-delay: 2\nUser-agent: b\nCrawl-delay: 9\nDisallow: /",
        Some(2.0)
    )]
    #[case::after_rules("User-agent: mq\nUser-agent: b\nDisallow: /\nCrawl-delay: 2", Some(2.0))]
    #[case::negative("User-agent: *\nCrawl-delay: -1", None)]
    #[case::not_a_number("User-agent: *\nCrawl-delay: NaN", None)]
    #[case::other_agent("User-agent: other\nCrawl-delay: 3", None)]
    fn test_crawl_delay(#[case] text: &str, #[case] expected: Option<f64>) {
        assert_eq!(
            Rules::parse(text).crawl_delay(UA),
            expected.map(Duration::from_secs_f64)
        );
    }

    fn naive_match(pattern: &[u8], path: &[u8], anchored: bool) -> bool {
        match pattern.split_first() {
            None => !anchored || path.is_empty(),
            Some((b'*', rest)) => (0..=path.len()).any(|i| naive_match(rest, &path[i..], anchored)),
            Some((c, rest)) => path.first() == Some(c) && naive_match(rest, &path[1..], anchored),
        }
    }

    proptest! {
        #[test]
        fn prop_pattern_agrees_with_backtracking(
            pattern in "/[ab/*]{0,8}",
            path in "/[ab/]{0,12}",
            anchored: bool,
        ) {
            let value = if anchored { format!("{pattern}$") } else { pattern.clone() };
            prop_assert_eq!(
                Pattern::new(&value).matches(&path),
                naive_match(pattern.as_bytes(), path.as_bytes(), anchored)
            );
        }
    }
}
