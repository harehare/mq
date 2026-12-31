//! Grep-like output format for the `-F grep` CLI option.
//!
//! Prints query results as `[file:]line:content`, with optional context nodes
//! before and after each match (controlled by `--before-context`, `--after-context`,
//! `--context`). Groups of context nodes are separated by `--`, matching the
//! behaviour of `grep -A/-B/-C`.

use crate::atomic_output::OutputSink;
use miette::miette;
#[cfg(test)]
use mq_syntax::Shared;
use std::collections::HashSet;
use std::io::Write;
use std::path::PathBuf;

/// Prints query results in grep-like format.
pub(crate) fn print_grep(
    runtime_values: mq_lang::RuntimeValues,
    original_input: &[mq_lang::RuntimeValue],
    file: &Option<PathBuf>,
    mut handle: OutputSink,
    before: usize,
    after: usize,
) -> miette::Result<()> {
    let filename = file.as_ref().map(|p| p.to_string_lossy().into_owned());

    // Collect start lines of matched nodes for quick lookup.
    let match_lines: HashSet<u32> = runtime_values
        .values()
        .iter()
        .filter_map(|v| {
            if let mq_lang::RuntimeValue::Markdown(node, _) = v {
                node.position().map(|p| p.start.line)
            } else {
                None
            }
        })
        .collect();

    if before == 0 && after == 0 {
        for value in runtime_values.values() {
            for node in to_nodes(value) {
                let line_num = node.position().map(|p| p.start.line);
                let content = mq_markdown::Markdown::new(vec![node]).to_string();
                let content = content.trim_end_matches('\n');
                if content.is_empty() {
                    continue;
                }
                let line = format_line(&filename, line_num, content, ":");
                write_ignore_pipe(&mut handle, line.as_bytes())?;
            }
        }
    } else {
        let orig: Vec<&mq_lang::RuntimeValue> = original_input.iter().collect();

        // Build [start, end] index ranges (inclusive) for each matched node.
        let mut ranges: Vec<(usize, usize)> = match_lines
            .iter()
            .filter_map(|&line| {
                orig.iter().position(|v| {
                    if let mq_lang::RuntimeValue::Markdown(node, _) = v {
                        node.position().map(|p| p.start.line) == Some(line)
                    } else {
                        false
                    }
                })
            })
            .map(|idx| {
                let end = (idx + after).min(orig.len().saturating_sub(1));
                (idx.saturating_sub(before), end)
            })
            .collect();

        ranges.sort_unstable_by_key(|r| r.0);

        // Merge overlapping or adjacent ranges.
        let merged = merge_ranges(ranges);

        let mut first_group = true;
        for (start, end) in merged {
            if !first_group {
                write_ignore_pipe(&mut handle, b"--\n")?;
            }
            first_group = false;

            for idx in start..=end {
                if let Some(value) = orig.get(idx) {
                    for node in to_nodes(value) {
                        let line_num = node.position().map(|p| p.start.line);
                        let is_match = line_num.map(|l| match_lines.contains(&l)).unwrap_or(false);
                        let sep = if is_match { ":" } else { "-" };
                        let content = mq_markdown::Markdown::new(vec![node]).to_string();
                        let content = content.trim_end_matches('\n');
                        if content.is_empty() {
                            continue;
                        }
                        let line = format_line(&filename, line_num, content, sep);
                        write_ignore_pipe(&mut handle, line.as_bytes())?;
                    }
                }
            }
        }
    }

    handle.finish()
}

fn format_line(filename: &Option<String>, line_num: Option<u32>, content: &str, sep: &str) -> String {
    match (filename, line_num) {
        (Some(f), Some(l)) => format!("{}{}{}{}{}\n", f, sep, l, sep, content),
        (Some(f), None) => format!("{}{}{}\n", f, sep, content),
        (None, Some(l)) => format!("{}{}{}\n", l, sep, content),
        (None, None) => format!("{}\n", content),
    }
}

fn write_ignore_pipe<W: Write>(handle: &mut W, data: &[u8]) -> miette::Result<()> {
    match handle.write_all(data) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(e) => Err(miette!(e)),
    }
}

/// Merges a sorted list of `(start, end)` index ranges, combining ranges that
/// overlap or are directly adjacent (end + 1 == next start), matching `grep` behaviour.
fn merge_ranges(ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges
        .into_iter()
        .fold(Vec::<(usize, usize)>::new(), |mut acc, (s, e)| {
            if let Some(last) = acc.last_mut()
                && s <= last.1 + 1
            {
                last.1 = last.1.max(e);
                return acc;
            }
            acc.push((s, e));
            acc
        })
}

fn to_nodes(value: &mq_lang::RuntimeValue) -> Vec<mq_markdown::Node> {
    match value {
        mq_lang::RuntimeValue::Markdown(node, _) => vec![(**node).clone()],
        mq_lang::RuntimeValue::Array(_) | mq_lang::RuntimeValue::Dict(_) => flatten(value)
            .into_iter()
            .map(|(i, v)| format!("{}: {}", i, v).into())
            .collect(),
        _ => vec![value.to_string().into()],
    }
}

type Entries<'a> = Box<dyn Iterator<Item = (String, &'a mq_lang::RuntimeValue)> + 'a>;

/// Path segments and values of a non-empty array or dict.
fn entries(value: &mq_lang::RuntimeValue) -> Option<Entries<'_>> {
    match value {
        mq_lang::RuntimeValue::Dict(map) if !map.is_empty() => {
            Some(Box::new(map.iter().map(|(key, value)| (key.to_string(), value))))
        }
        mq_lang::RuntimeValue::Array(items) if !items.is_empty() => Some(Box::new(
            items.iter().enumerate().map(|(i, value)| (format!("[{i}]"), value)),
        )),
        _ => None,
    }
}

fn flatten(value: &mq_lang::RuntimeValue) -> Vec<(String, mq_lang::RuntimeValue)> {
    let mut result = Vec::new();
    let mut path = String::new();
    // Each container being visited, with the length of its own path and its pending dots.
    let mut stack: Vec<_> = entries(value).map(|entries| (entries, 0, 0)).into_iter().collect();

    while let Some((children, path_len, pending)) = stack.last_mut() {
        path.truncate(*path_len);
        let pending = *pending;
        let Some((segment, child)) = children.next() else {
            stack.pop();
            continue;
        };

        let nested = entries(child);
        let mut dots = pending + usize::from(stack.len() > 1);

        // An index takes no dot, so an empty key waits to see what follows it.
        if segment.starts_with('[') {
            dots = 0;
        } else if !segment.is_empty() || nested.is_none() {
            path.extend(std::iter::repeat_n('.', dots));
            dots = 0;
        }
        path.push_str(&segment);

        match nested {
            Some(children) => stack.push((children, path.len(), dots)),
            None => result.push((path.clone(), child.clone())),
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use mq_lang::DictMap;
    use rstest::rstest;

    #[rstest]
    #[case::with_filename_and_line(Some("file.md".to_string()), Some(5), "## Heading", ":", "file.md:5:## Heading\n")]
    #[case::context_separator(Some("file.md".to_string()), Some(4), "Some text.", "-", "file.md-4-Some text.\n")]
    #[case::without_filename(None, Some(3), "Paragraph.", ":", "3:Paragraph.\n")]
    #[case::without_line_number(Some("file.md".to_string()), None, "text", ":", "file.md:text\n")]
    #[case::no_filename_no_line(None, None, "plain", ":", "plain\n")]
    fn test_format_line(
        #[case] filename: Option<String>,
        #[case] line_num: Option<u32>,
        #[case] content: &str,
        #[case] sep: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(format_line(&filename, line_num, content, sep), expected);
    }

    #[rstest]
    #[case::empty(vec![], vec![])]
    #[case::single(vec![(2, 5)], vec![(2, 5)])]
    #[case::overlapping(vec![(0, 3), (2, 5)], vec![(0, 5)])]
    #[case::adjacent(vec![(0, 1), (2, 3)], vec![(0, 3)])]
    #[case::non_adjacent(vec![(0, 1), (3, 4)], vec![(0, 1), (3, 4)])]
    #[case::adjacent_chain(vec![(0, 1), (2, 3), (4, 5)], vec![(0, 5)])]
    #[case::mixed(vec![(0, 1), (2, 3), (5, 6)], vec![(0, 3), (5, 6)])]
    #[case::already_merged(vec![(0, 10)], vec![(0, 10)])]
    fn test_merge_ranges(#[case] input: Vec<(usize, usize)>, #[case] expected: Vec<(usize, usize)>) {
        assert_eq!(merge_ranges(input), expected);
    }

    #[rstest]
    #[case::non_collection(
        mq_lang::RuntimeValue::String(Shared::new("hello".to_string())),
        vec![]
    )]
    #[case::empty_array(
        mq_lang::RuntimeValue::Array(Shared::new(vec![])),
        vec![]
    )]
    #[case::flat_array(
        mq_lang::RuntimeValue::Array(Shared::new(vec![
            mq_lang::RuntimeValue::String(Shared::new("x".to_string())),
            mq_lang::RuntimeValue::String(Shared::new("y".to_string())),
        ])),
        vec![
            ("[0]".to_string(), mq_lang::RuntimeValue::String(Shared::new("x".to_string()))),
            ("[1]".to_string(), mq_lang::RuntimeValue::String(Shared::new("y".to_string()))),
        ]
    )]
    #[case::nested_array(
        mq_lang::RuntimeValue::Array(Shared::new(vec![
            mq_lang::RuntimeValue::Array(Shared::new(vec![
                mq_lang::RuntimeValue::String(Shared::new("nested".to_string())),
            ])),
        ])),
        vec![("[0][0]".to_string(), mq_lang::RuntimeValue::String(Shared::new("nested".to_string())))]
    )]
    fn test_flatten(#[case] input: mq_lang::RuntimeValue, #[case] expected: Vec<(String, mq_lang::RuntimeValue)>) {
        assert_eq!(flatten(&input), expected);
    }

    #[test]
    fn test_flatten_deeply_nested() {
        const LEVELS: usize = 200_000;
        let value = (0..LEVELS).fold(mq_lang::RuntimeValue::from(true), |value, _| vec![value].into());

        assert_eq!(flatten(&value), vec![("[0]".repeat(LEVELS), true.into())]);

        // Dropping still recurses once per level.
        std::mem::forget(value);
    }

    #[test]
    fn test_flatten_flat_dict() {
        let mut m = DictMap::default();
        m.insert(
            mq_syntax::Ident::new("key"),
            mq_lang::RuntimeValue::String(Shared::new("val".to_string())),
        );
        assert_eq!(
            flatten(&mq_lang::RuntimeValue::Dict(Shared::new(m))),
            vec![(
                "key".to_string(),
                mq_lang::RuntimeValue::String(Shared::new("val".to_string()))
            )]
        );
    }

    #[test]
    fn test_flatten_nested_dict() {
        let mut inner = DictMap::default();
        inner.insert(
            mq_syntax::Ident::new("b"),
            mq_lang::RuntimeValue::String(Shared::new("deep".to_string())),
        );
        let mut outer = DictMap::default();
        outer.insert(
            mq_syntax::Ident::new("a"),
            mq_lang::RuntimeValue::Dict(Shared::new(inner)),
        );
        assert_eq!(
            flatten(&mq_lang::RuntimeValue::Dict(Shared::new(outer))),
            vec![(
                "a.b".to_string(),
                mq_lang::RuntimeValue::String(Shared::new("deep".to_string()))
            )]
        );
    }

    #[test]
    fn test_flatten_dict_with_array() {
        // dict["key"][0] → "key[0]"
        let mut m = DictMap::default();
        m.insert(
            mq_syntax::Ident::new("key"),
            mq_lang::RuntimeValue::Array(Shared::new(vec![mq_lang::RuntimeValue::String(Shared::new(
                "val".to_string(),
            ))])),
        );
        assert_eq!(
            flatten(&mq_lang::RuntimeValue::Dict(Shared::new(m))),
            vec![(
                "key[0]".to_string(),
                mq_lang::RuntimeValue::String(Shared::new("val".to_string()))
            )]
        );
    }

    #[test]
    fn test_flatten_array_with_dict() {
        // [0].key → "[0].key"
        let mut m = DictMap::default();
        m.insert(
            mq_syntax::Ident::new("b"),
            mq_lang::RuntimeValue::String(Shared::new("val".to_string())),
        );
        let input = mq_lang::RuntimeValue::Array(Shared::new(vec![mq_lang::RuntimeValue::Dict(Shared::new(m))]));
        assert_eq!(
            flatten(&input),
            vec![(
                "[0].b".to_string(),
                mq_lang::RuntimeValue::String(Shared::new("val".to_string()))
            )]
        );
    }

    #[rstest]
    #[case::above_array(&["a", ""], true, "a[0]")]
    #[case::leaf(&["a", ""], false, "a.")]
    #[case::before_key(&["a", "", "b"], false, "a..b")]
    #[case::consecutive_above_array(&["a", "", ""], true, "a[0]")]
    #[case::consecutive_leaf(&["a", "", ""], false, "a..")]
    #[case::top_above_array(&[""], true, "[0]")]
    #[case::top_before_key(&["", "b"], false, ".b")]
    fn test_flatten_empty_keys(#[case] keys: &[&str], #[case] array_leaf: bool, #[case] expected: &str) {
        let leaf = mq_lang::RuntimeValue::Boolean(true);
        let innermost = if array_leaf {
            mq_lang::RuntimeValue::Array(Shared::new(vec![leaf.clone()]))
        } else {
            leaf.clone()
        };
        let input = keys.iter().rev().fold(innermost, |value, key| {
            let mut map = DictMap::default();
            map.insert(mq_syntax::Ident::new(key), value);
            mq_lang::RuntimeValue::Dict(Shared::new(map))
        });

        assert_eq!(flatten(&input), vec![(expected.to_string(), leaf)]);
    }

    #[rstest]
    #[case::string(
        mq_lang::RuntimeValue::String(Shared::new("hello".to_string())),
        vec!["hello".to_string()]
    )]
    #[case::boolean(
        mq_lang::RuntimeValue::Boolean(true),
        vec!["true".to_string()]
    )]
    #[case::empty_array(
        mq_lang::RuntimeValue::Array(Shared::new(vec![])),
        vec![]
    )]
    #[case::flat_array(
        mq_lang::RuntimeValue::Array(Shared::new(vec![
            mq_lang::RuntimeValue::String(Shared::new("x".to_string())),
            mq_lang::RuntimeValue::String(Shared::new("y".to_string())),
        ])),
        vec!["[0]: x".to_string(), "[1]: y".to_string()]
    )]
    fn test_to_nodes(#[case] input: mq_lang::RuntimeValue, #[case] expected: Vec<String>) {
        let actual: Vec<String> = to_nodes(&input).into_iter().map(|n| n.to_string()).collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_to_nodes_dict() {
        let mut m = DictMap::default();
        m.insert(
            mq_syntax::Ident::new("key"),
            mq_lang::RuntimeValue::String(Shared::new("val".to_string())),
        );
        let actual: Vec<String> = to_nodes(&mq_lang::RuntimeValue::Dict(Shared::new(m)))
            .into_iter()
            .map(|n| n.to_string())
            .collect();
        assert_eq!(actual, vec!["key: val"]);
    }
}
