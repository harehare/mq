//! `--section`: limits the query to the sections under a heading.
use std::collections::HashSet;
use std::path::PathBuf;

use mq_lang::RuntimeValue;

type PositionKey = (u32, u32, u32, u32);

/// Marks the top-level nodes of `input` that lie in a section titled `spec`.
/// The sections come from the `section` module, matched back to `input` by position.
pub(super) fn mask(spec: &str, input: &[RuntimeValue], file: &Option<PathBuf>) -> miette::Result<Vec<bool>> {
    let (level, title) = parse_spec(spec);
    let mut engine = mq_lang::DefaultEngine::default();
    engine.load_builtin_module();
    engine.import_module("section").map_err(|e| *e)?;
    engine.define_string_value("title", title);
    let by_level = level
        .map(|level| format!(" | section::by_level({level})"))
        .unwrap_or_default();
    let query =
        format!("nodes | section::sections(self, true){by_level} | section::title_is(title) | section::collect");
    let sections = engine.eval(&query, input.iter().cloned()).map_err(|e| *e)?;

    let mut positions = HashSet::new();
    for value in sections.values() {
        collect_positions(value, &mut positions);
    }
    let mask: Vec<bool> = input
        .iter()
        .map(|value| match value {
            RuntimeValue::Markdown(node, _) => node
                .position()
                .is_some_and(|pos| positions.contains(&position_key(&pos))),
            _ => false,
        })
        .collect();
    if !mask.contains(&true) {
        let target = file
            .as_ref()
            .map_or_else(|| "stdin".to_string(), |path| path.display().to_string());
        eprintln!("warning: no section titled {spec:?} in {target}");
    }
    Ok(mask)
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

fn collect_positions(value: &RuntimeValue, out: &mut HashSet<PositionKey>) {
    match value {
        RuntimeValue::Markdown(node, _) => {
            if let Some(pos) = node.position() {
                out.insert(position_key(&pos));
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
