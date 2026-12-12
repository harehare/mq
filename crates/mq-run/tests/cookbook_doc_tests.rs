//! Runs every recipe in `docs/books/src/cookbook` as written.
//!
//! - A `bash` block holds `$ ` commands. Each command pairs, in order, with the next output block.
//! - Blocks under an `Input (`file`, ...)` heading are written to those files. `hex` blocks are decoded.
//! - `mq` blocks are not run.
//! - `<!-- doc-test: skip -->` before a block excludes it, `skip-file` the whole recipe.
#![cfg(unix)]

use assert_cmd::cargo;
use rstest::rstest;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const SKIP: &str = "<!-- doc-test: skip -->";
const SKIP_FILE: &str = "<!-- doc-test: skip-file -->";

/// Lists the headings, code blocks and HTML comments of a recipe.
const EXTRACT: &str = r#"nodes
| filter(fn(n): is_h(n) || is_code(n) || is_html(n);)
| map(fn(n):
    if (is_h(n)): {"type": "heading", "value": to_text(n)}
    elif (is_code(n)): {"type": "code", "lang": attr(n, "lang"), "value": attr(n, "value")}
    else: {"type": "html", "value": to_text(n)};
  )"#;

#[derive(serde::Deserialize)]
struct Block {
    #[serde(rename = "type")]
    kind: String,
    lang: Option<String>,
    value: String,
}

#[derive(Default)]
struct Recipe {
    files: Vec<(String, Vec<u8>)>,
    examples: Vec<Example>,
    skipped: bool,
}

struct Example {
    command: String,
    expected: String,
    lang: String,
}

fn blocks(path: &Path) -> Vec<Block> {
    let output = cargo::cargo_bin_cmd!("mq")
        .args(["-A", "-F", "json", EXTRACT])
        .arg(path)
        .assert()
        .success();
    serde_json::from_slice(&output.get_output().stdout).unwrap()
}

/// Splits a `bash` block into commands. Lines without `$ ` continue the previous command.
fn commands(block: &str) -> Vec<String> {
    let mut commands: Vec<String> = Vec::new();
    for line in block.lines() {
        match (line.strip_prefix("$ "), commands.last_mut()) {
            (Some(command), _) => commands.push(command.to_string()),
            (None, Some(command)) => {
                command.push('\n');
                command.push_str(line);
            }
            (None, None) => panic!("a bash block must start with `$ `: {line}"),
        }
    }
    commands
}

fn decode_hex(hex: &str) -> Vec<u8> {
    hex.split_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).unwrap())
        .collect()
}

fn parse(blocks: Vec<Block>) -> Recipe {
    let mut recipe = Recipe::default();
    let mut pending = VecDeque::new();
    let mut inputs: Option<VecDeque<String>> = None;
    let mut skip_next = false;

    for block in blocks {
        match block.kind.as_str() {
            "heading" => {
                // `Input (a.md, b.md)`: the heading text has no backticks.
                inputs = block.value.strip_prefix("Input").map(|names| {
                    names
                        .trim()
                        .trim_start_matches('(')
                        .trim_end_matches(')')
                        .split(',')
                        .map(|name| name.trim().to_string())
                        .filter(|name| !name.is_empty())
                        .collect()
                });
            }
            "html" if block.value.trim() == SKIP_FILE => {
                return Recipe {
                    skipped: true,
                    ..Recipe::default()
                };
            }
            "html" => skip_next = block.value.trim() == SKIP,
            _ => {
                if std::mem::take(&mut skip_next) {
                    recipe.skipped = true;
                    continue;
                }
                let lang = block.lang.unwrap_or_default();
                if lang == "mq" {
                    continue;
                }
                if lang == "bash" && block.value.starts_with("$ ") {
                    pending.extend(commands(&block.value));
                } else if let Some(names) = inputs.as_mut() {
                    let name = names.pop_front().expect("name the file in the Input heading");
                    let content = if lang == "hex" {
                        decode_hex(&block.value)
                    } else {
                        format!("{}\n", block.value).into_bytes()
                    };
                    assert!(
                        recipe.files.iter().all(|(other, _)| *other != name),
                        "{name} is defined twice"
                    );
                    recipe.files.push((name, content));
                } else {
                    let command = pending
                        .pop_front()
                        .unwrap_or_else(|| panic!("output without a command:\n{}", block.value));
                    recipe.examples.push(Example {
                        command,
                        expected: block.value,
                        lang,
                    });
                }
            }
        }
    }

    assert!(pending.is_empty(), "commands without an output block: {pending:#?}");
    recipe
}

fn normalize(text: &str) -> String {
    text.lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn assert_output(example: &Example, actual: &str) {
    // JSON may be laid out differently in the recipe.
    if example.lang == "json"
        && let (Ok(expected), Ok(actual)) = (
            serde_json::from_str::<serde_json::Value>(&example.expected),
            serde_json::from_str::<serde_json::Value>(actual),
        )
    {
        assert_eq!(actual, expected, "$ {}", example.command);
        return;
    }
    assert_eq!(normalize(actual), normalize(&example.expected), "$ {}", example.command);
}

#[rstest]
fn cookbook_recipe(
    #[files("../../docs/books/src/cookbook/*.md")]
    #[exclude("index.md")]
    path: PathBuf,
) {
    let recipe = parse(blocks(&path));
    assert!(
        recipe.skipped || !recipe.examples.is_empty(),
        "no runnable example; add one or mark the blocks with {SKIP}"
    );

    let dir = tempfile::tempdir().unwrap();
    for (name, content) in &recipe.files {
        let file = dir.path().join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }

    let bin_dir = Path::new(env!("CARGO_BIN_EXE_mq")).parent().unwrap();
    let search_path = std::env::join_paths(
        std::iter::once(bin_dir.to_path_buf()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();

    for example in &recipe.examples {
        let output = Command::new("sh")
            .args(["-c", &example.command])
            .current_dir(dir.path())
            .env("PATH", &search_path)
            .env("NO_COLOR", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "$ {}\n{}",
            example.command,
            String::from_utf8_lossy(&output.stderr)
        );
        assert_output(example, &String::from_utf8(output.stdout).unwrap());
    }
}
