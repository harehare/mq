//! `--section`: limits the query to the sections `section::section(self, TITLE, true)` picks.
use std::collections::HashSet;
use std::ops::Range;
use std::path::PathBuf;

use mq_lang::RuntimeValue;

type PositionKey = (u32, u32, u32, u32);

/// Headings listed in an error before the rest are counted instead.
const MAX_CANDIDATES: usize = 10;

/// The section query for one `--section` value, compiled once and run on each input.
pub(super) struct Filter {
    engine: mq_lang::DefaultEngine,
    program: mq_lang::CompiledProgram,
    level: Option<usize>,
}

impl Filter {
    pub(super) fn new(spec: &str) -> miette::Result<Self> {
        let (level, title) = parse_spec(spec);
        let mut engine = mq_lang::DefaultEngine::default();

        engine.load_builtin_module();
        engine.import_module("section").map_err(|e| *e)?;
        engine.define_string_value("title", title);

        let by_level = level
            .map(|level| format!(" | section::by_level({level})"))
            .unwrap_or_default();
        let program = engine
            .compile_with_prelude("nodes", &format!("section::section(self, title, true){by_level}"))
            .map_err(|e| *e)?;

        Ok(Self { engine, program, level })
    }

    /// Marks the top-level nodes of `input` inside the matched sections. With `update`, it must
    /// match exactly one section, as an update rewrites what it matched.
    pub(super) fn mask(
        &mut self,
        spec: &str,
        input: &[RuntimeValue],
        file: &Option<PathBuf>,
        update: bool,
    ) -> miette::Result<Vec<bool>> {
        let results = self
            .engine
            .eval_compiled(&self.program, input.iter().cloned())
            .map_err(|e| *e)?;
        let sections: Vec<Vec<mq_markdown::Node>> = results.values().iter().flat_map(section_nodes).collect();

        if update {
            self.check_single_match(spec, &sections, input, file)?;
        }

        let positions: HashSet<PositionKey> = sections
            .iter()
            .flatten()
            .filter_map(|node| node.position().map(|pos| position_key(&pos)))
            .collect();

        Ok(input
            .iter()
            .map(|value| match value {
                RuntimeValue::Markdown(node, _) => node
                    .position()
                    .is_some_and(|pos| positions.contains(&position_key(&pos))),
                _ => false,
            })
            .collect())
    }

    /// Fails unless `sections` has one outermost section, listing the candidates otherwise. A
    /// section nested in another adds nothing to the range, so it is not counted.
    fn check_single_match(
        &self,
        spec: &str,
        sections: &[Vec<mq_markdown::Node>],
        input: &[RuntimeValue],
        file: &Option<PathBuf>,
    ) -> miette::Result<()> {
        let keys: Vec<HashSet<PositionKey>> = sections
            .iter()
            .map(|nodes| {
                nodes
                    .iter()
                    .filter_map(|node| node.position().map(|pos| position_key(&pos)))
                    .collect()
            })
            .collect();
        let outermost: Vec<&mq_markdown::Node> = sections
            .iter()
            .enumerate()
            .filter(|(i, nodes)| {
                let header = nodes
                    .first()
                    .and_then(|node| node.position())
                    .map(|pos| position_key(&pos));

                !keys
                    .iter()
                    .enumerate()
                    .any(|(j, other)| *i != j && header.is_some_and(|header| other.contains(&header)))
            })
            .filter_map(|(_, nodes)| nodes.first())
            .collect();
        let target = file
            .as_ref()
            .map_or_else(|| "stdin".to_string(), |path| path.display().to_string());

        match outermost.len() {
            1 => Ok(()),
            0 => {
                let headings = input.iter().filter_map(|value| match value {
                    RuntimeValue::Markdown(node, _)
                        if self.level.is_none_or(|level| heading_level(node) == Some(level)) =>
                    {
                        Some(&**node)
                    }
                    _ => None,
                });

                Err(miette::miette!(
                    help = format!(
                        "--section matches part of a heading's text. Headings{}:\n{}",
                        self.level.map(|level| format!(" at level {level}")).unwrap_or_default(),
                        candidates(headings)
                    ),
                    "--section {spec:?} matched no section in {target}"
                ))
            }
            n => Err(miette::miette!(
                help = format!(
                    "use more of the title, or prefix `#`s to match one heading level. Matches:\n{}",
                    candidates(outermost.into_iter())
                ),
                "--section {spec:?} matched {n} sections in {target}"
            )),
        }
    }
}

/// Lists `headings` one per line with their level and line, as `# Title (line 3)`.
fn candidates<'a>(headings: impl Iterator<Item = &'a mq_markdown::Node>) -> String {
    let lines: Vec<String> = headings
        .filter_map(|node| {
            let level = heading_level(node)?;
            let line = node
                .position()
                .map(|pos| format!(" (line {})", pos.start.line))
                .unwrap_or_default();

            Some(format!("  {} {}{line}", "#".repeat(level), node.value()))
        })
        .collect();

    if lines.is_empty() {
        return "  (none)".to_string();
    }

    let rest = lines.len().saturating_sub(MAX_CANDIDATES);
    let mut listed = lines.into_iter().take(MAX_CANDIDATES).collect::<Vec<_>>().join("\n");

    if rest > 0 {
        listed.push_str(&format!("\n  and {rest} more"));
    }

    listed
}

fn heading_level(node: &mq_markdown::Node) -> Option<usize> {
    match node {
        mq_markdown::Node::Heading(heading) => Some(heading.depth.get() as usize),
        _ => None,
    }
}

/// The nodes of each section dict the section query returns, whether given one by one or in an array.
fn section_nodes(value: &RuntimeValue) -> Vec<Vec<mq_markdown::Node>> {
    match value {
        RuntimeValue::Dict(map) => super::Cli::expand_typed_dict(map).into_iter().collect(),
        RuntimeValue::Array(items) => items.iter().flat_map(section_nodes).collect(),
        _ => Vec::new(),
    }
}

/// Keeps the nodes of `input` that `mask` marks, or all of them without a mask.
pub(super) fn apply_mask(input: Vec<RuntimeValue>, mask: Option<&[bool]>) -> Vec<RuntimeValue> {
    match mask {
        Some(mask) => input
            .into_iter()
            .zip(mask)
            .filter_map(|(value, &inside)| inside.then_some(value))
            .collect(),
        None => input,
    }
}

pub(super) fn spread_results(results: mq_lang::RuntimeValues, mask: &[bool]) -> miette::Result<mq_lang::RuntimeValues> {
    let selected = mask.iter().filter(|&&inside| inside).count();

    if results.len() != selected {
        return Err(miette::miette!(
            "The number of input and output values do not match: the section has {selected} nodes, the query returned {}",
            results.len()
        ));
    }

    let mut results = results.into_iter();

    Ok(mask
        .iter()
        .map(|&inside| {
            if inside {
                results.next().unwrap_or(RuntimeValue::NONE)
            } else {
                RuntimeValue::NONE
            }
        })
        .collect::<Vec<_>>()
        .into())
}

pub(super) fn source_range(source: &str, input: &[RuntimeValue], mask: &[bool]) -> Option<Range<usize>> {
    // Positions count lines by `\n` (with `\r\n` as one); a lone `\r` would shift them.
    if source
        .bytes()
        .enumerate()
        .any(|(i, b)| b == b'\r' && source.as_bytes().get(i + 1) != Some(&b'\n'))
    {
        return None;
    }

    let mut start: Option<(u32, u32)> = None;
    let mut end: Option<((u32, u32), bool)> = None;

    for (value, _) in input.iter().zip(mask).filter(|(_, inside)| **inside) {
        let RuntimeValue::Markdown(node, _) = value else {
            return None;
        };
        let pos = node.position()?;
        let from = (pos.start.line, pos.start.column);
        let to = (
            (pos.end.line, pos.end.column),
            matches!(**node, mq_markdown::Node::TableAlign(_)),
        );

        start = Some(start.map_or(from, |start| start.min(from)));
        end = Some(end.map_or(to, |end| end.max(to)));
    }

    let (end, whole_line) = end?;
    let start = byte_offset(source, start?)?;
    let mut end = byte_offset(source, end)?;

    if whole_line {
        end = source[end..].find('\n').map_or(source.len(), |i| end + i);
    }

    while end > start && matches!(source.as_bytes()[end - 1], b'\n' | b'\r') {
        end -= 1;
    }

    (start <= end).then_some(start..end)
}

pub(super) fn boundary_breaks(
    source: &str,
    range: &Range<usize>,
    values: &[RuntimeValue],
    mask: &[bool],
    rendered: &str,
) -> (usize, usize) {
    let node = |i: usize| match values.get(i) {
        Some(RuntimeValue::Markdown(node, _)) => Some(&**node),
        _ => None,
    };
    let breaks = |gap: &str,
                  previous: Option<&mq_markdown::Node>,
                  written_inline: &dyn Fn(&mq_markdown::Node) -> bool,
                  next: Option<&mq_markdown::Node>,
                  text: &str| {
        let (Some(previous), Some(next)) = (
            previous,
            next.filter(|next| !matches!(next, mq_markdown::Node::Heading(_))),
        ) else {
            return 0;
        };
        let count = gap.matches('\n').count() as u32;
        let inline = matches!(previous, mq_markdown::Node::Html(_)) && written_inline(previous);

        mq_markdown::separated_from(count, Some(previous), inline, next, text).saturating_sub(count) as usize
    };
    let (Some(first), Some(last)) = (mask.iter().position(|&m| m), mask.iter().rposition(|&m| m)) else {
        return (0, 0);
    };
    let before = &source[..range.start];
    let after = &source[range.end..];
    let gap_before = &before[before.trim_end().len()..];
    let gap_after = &after[..after.len() - after.trim_start().len()];
    // The node before the section is unchanged, so its position still points into `source`.
    let in_source = |node: &mq_markdown::Node| {
        node.position()
            .and_then(|pos| byte_offset(source, (pos.start.line, pos.start.column)))
            .is_some_and(|offset| ends_inline(&source[..offset]))
    };
    let in_rendered = |node: &mq_markdown::Node| {
        let own = node.to_string();
        rendered
            .trim_end_matches(['\n', '\r'])
            .strip_suffix(own.trim_end_matches(['\n', '\r']))
            .is_some_and(ends_inline)
    };

    (
        first
            .checked_sub(1)
            .map_or(0, |i| breaks(gap_before, node(i), &in_source, node(first), rendered)),
        breaks(gap_after, node(last), &in_rendered, node(last + 1), after.trim_start()),
    )
}

fn ends_inline(text: &str) -> bool {
    !text[text.rfind('\n').map_or(0, |i| i + 1)..].trim().is_empty()
}

pub(super) fn splice(source: &str, range: Range<usize>, rendered: &str, (before, after): (usize, usize)) -> String {
    let rendered = rendered.trim_end_matches(['\n', '\r']);
    let line_ending = if source.contains("\r\n") { "\r\n" } else { "\n" };
    let crlf;
    let rendered = if source.contains("\r\n") {
        crlf = rendered.replace("\r\n", "\n").replace('\n', "\r\n");
        crlf.as_str()
    } else {
        rendered
    };
    let mut out = String::with_capacity(source.len() - range.len() + rendered.len());

    out.push_str(&source[..range.start]);
    out.push_str(&line_ending.repeat(before));
    out.push_str(rendered);
    out.push_str(&line_ending.repeat(after));
    out.push_str(&source[range.end..]);
    out
}

/// The byte offset of a one-based line and column counted in UTF-16 code units.
fn byte_offset(source: &str, (line, column): (u32, u32)) -> Option<usize> {
    let line_start = match line {
        0 => return None,
        1 => 0,
        line => source.match_indices('\n').nth(line as usize - 2)?.0 + 1,
    };
    let mut units = 1;

    for (i, ch) in source[line_start..].char_indices() {
        if units == column {
            return Some(line_start + i);
        }
        if units > column || ch == '\n' {
            return None;
        }
        units += ch.len_utf16() as u32;
    }

    (units == column).then_some(source.len())
}

fn parse_spec(spec: &str) -> (Option<usize>, &str) {
    let spec = spec.trim();
    let hashes = spec.bytes().take_while(|b| *b == b'#').count();

    if (1..=6).contains(&hashes) && spec[hashes..].starts_with(' ') {
        (Some(hashes), spec[hashes..].trim())
    } else {
        (None, spec)
    }
}

fn position_key(pos: &mq_markdown::Position) -> PositionKey {
    (pos.start.line, pos.start.column, pos.end.line, pos.end.column)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    #[rstest]
    #[case::title("Install", None, "Install")]
    #[case::level("## Install", Some(2), "Install")]
    #[case::trimmed("  #  Install  ", Some(1), "Install")]
    #[case::no_space_after_hashes("#tag", None, "#tag")]
    #[case::hash_inside("C# tips", None, "C# tips")]
    #[case::more_than_six("####### Deep", None, "####### Deep")]
    fn parse_spec(#[case] spec: &str, #[case] level: Option<usize>, #[case] title: &str) {
        assert_eq!(super::parse_spec(spec), (level, title));
    }

    #[test]
    fn candidates_are_capped() {
        let markdown: String = (1..=12).map(|i| format!("## H{i}\n\n")).collect();
        let nodes = markdown.parse::<mq_markdown::Markdown>().unwrap().nodes;
        let listed = super::candidates(nodes.iter());

        assert!(listed.starts_with("  ## H1 (line 1)\n"), "{listed}");
        assert!(listed.ends_with("  ## H10 (line 19)\n  and 2 more"), "{listed}");
    }

    #[rstest]
    #[case::first_column("ab\ncd", (2, 1), Some(3))]
    #[case::end_of_input("ab\ncd", (2, 3), Some(5))]
    #[case::utf16_columns("\u{1F600}é x", (1, 4), Some(6))]
    #[case::inside_a_surrogate_pair("\u{1F600}x", (1, 2), None)]
    #[case::past_the_line("ab\ncd", (1, 5), None)]
    #[case::past_the_last_line("ab", (3, 1), None)]
    fn byte_offset(#[case] source: &str, #[case] point: (u32, u32), #[case] expected: Option<usize>) {
        assert_eq!(super::byte_offset(source, point), expected);
    }

    #[rstest]
    #[case::lf("Title\n=====\n\n## Install\n\nRun.\n\n## Usage\n")]
    #[case::crlf("Title\r\n=====\r\n\r\n## Install\r\n\r\nRun.\r\n\r\n## Usage\r\n")]
    fn source_range_spans_the_selected_nodes(#[case] source: &str) {
        let input = mq_lang::parse_markdown_input(source).unwrap();
        let mask: Vec<bool> = input
            .iter()
            .map(|value| matches!(value.to_string().as_str(), "## Install" | "Run."))
            .collect();
        let range = super::source_range(source, &input, &mask).unwrap();

        assert_eq!(&source[range.clone()].replace("\r\n", "\n"), "## Install\n\nRun.");
        assert_eq!(
            super::splice(source, range, "## Setup\n\nRun.\n", (0, 0)),
            source.replace("## Install", "## Setup")
        );
    }

    #[rstest]
    #[case::after_text_on_its_line("Run <!-- c -->\n", (0, 1))]
    #[case::on_a_line_of_its_own("<!-- c -->\n", (0, 0))]
    fn boundary_breaks_reads_inline_html_in_the_rendered_section(
        #[case] rendered: &str,
        #[case] expected: (usize, usize),
    ) {
        let source = "Run <!-- c -->\nmore\n";
        let input = mq_lang::parse_markdown_input(source).unwrap();
        let mask = vec![true, true, false];
        let range = super::source_range(source, &input, &mask).unwrap();

        assert_eq!(
            super::boundary_breaks(source, &range, &input, &mask, rendered),
            expected
        );
    }

    #[test]
    fn source_range_gives_up_on_a_lone_carriage_return() {
        let source = "# A\r\rtext\n";
        let input = mq_lang::parse_markdown_input(source).unwrap();
        let mask = vec![true; input.len()];

        assert_eq!(super::source_range(source, &input, &mask), None);
    }
}
