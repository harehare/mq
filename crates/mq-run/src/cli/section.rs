//! `--section`: limits the query to the sections `section::section(self, TITLE, true)` picks.
use std::collections::HashSet;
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

/// Spreads `-U` results for the section back over the whole input. Nodes outside it get `None`,
/// which `apply_update` keeps unchanged.
pub(super) fn spread_results(results: mq_lang::RuntimeValues, mask: &[bool]) -> mq_lang::RuntimeValues {
    let mut results = results.into_iter();

    mask.iter()
        .map(|&inside| {
            if inside {
                results.next().unwrap_or(RuntimeValue::NONE)
            } else {
                RuntimeValue::NONE
            }
        })
        .collect::<Vec<_>>()
        .into()
}

/// Splits a `--section` value into an optional heading level and the title. The level is read
/// only from 1 to 6 `#`s followed by a space, so `#hashtag` and `C# tips` stay titles.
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
}
