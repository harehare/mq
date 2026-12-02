//! `--section`: limits the query to the sections whose heading contains a title.
use std::collections::HashSet;
use std::path::PathBuf;

use mq_lang::RuntimeValue;

type PositionKey = (u32, u32, u32, u32);

/// Marks the top-level nodes of `input` that lie in a section whose title contains `spec`, like
/// `section::section(self, spec, true)`. A section nested in another match adds nothing, so
/// only the outermost matches count. With `single`, more than one of them is an error.
pub(super) fn mask(
    spec: &str,
    input: &[RuntimeValue],
    file: &Option<PathBuf>,
    single: bool,
) -> miette::Result<Vec<bool>> {
    let (level, title) = parse_spec(spec);
    let mut engine = mq_lang::DefaultEngine::default();
    engine.load_builtin_module();
    engine.import_module("section").map_err(|e| *e)?;
    engine.define_string_value("title", title);
    let by_level = level
        .map(|level| format!(" | section::by_level({level})"))
        .unwrap_or_default();
    let query = format!(
        "nodes | section::sections(self, true){by_level} | section::title_contains(title) \
         | map(fn(s): [section::title(s), section::all_nodes(s)];)"
    );
    let results = engine.eval(&query, input.iter().cloned()).map_err(|e| *e)?;
    let matches: Vec<Match> = results.values().iter().flat_map(matches_from).collect();

    let outermost: Vec<&Match> = matches
        .iter()
        .enumerate()
        .filter(|(i, m)| {
            !matches
                .iter()
                .enumerate()
                .any(|(j, other)| *i != j && m.header.is_some_and(|header| other.nodes.contains(&header)))
        })
        .map(|(_, m)| m)
        .collect();
    let target = file
        .as_ref()
        .map_or_else(|| "stdin".to_string(), |path| path.display().to_string());
    match outermost.len() {
        0 => eprintln!("warning: no section titled {spec:?} in {target}"),
        1 => {}
        n => {
            let titles = outermost
                .iter()
                .map(|m| m.title.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            if single {
                return Err(miette::miette!(
                    help = "use more of the title, or prefix `#`s to match one heading level",
                    "--section {spec:?} matched {n} sections in {target}: {titles}"
                ));
            }
            eprintln!("note: --section {spec:?} matched {n} sections in {target}: {titles}");
        }
    }

    let positions: HashSet<PositionKey> = matches.iter().flat_map(|m| m.nodes.iter().copied()).collect();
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

/// A section that `--section` matched: its title and the positions of its heading and nodes.
struct Match {
    title: String,
    header: Option<PositionKey>,
    nodes: HashSet<PositionKey>,
}

/// Reads the `[title, nodes]` pairs the section query returns, whether given one by one or in an array.
fn matches_from(value: &RuntimeValue) -> Vec<Match> {
    let RuntimeValue::Array(items) = value else {
        return Vec::new();
    };
    match items.as_slice() {
        [RuntimeValue::String(title), nodes] => {
            let mut keys = Vec::new();
            collect_positions(nodes, &mut keys);
            vec![Match {
                title: title.to_string(),
                header: keys.first().copied(),
                nodes: keys.into_iter().collect(),
            }]
        }
        _ => items.iter().flat_map(matches_from).collect(),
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

fn collect_positions(value: &RuntimeValue, out: &mut Vec<PositionKey>) {
    match value {
        RuntimeValue::Markdown(node, _) => {
            if let Some(pos) = node.position() {
                out.push(position_key(&pos));
            }
        }
        RuntimeValue::Array(items) => items.iter().for_each(|item| collect_positions(item, out)),
        _ => {}
    }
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
}
