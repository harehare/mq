//! CLI integration tests.

use assert_cmd::cargo;
use rstest::rstest;
use scopeguard::defer;
use std::io::Write;
use std::{
    fs::File,
    path::{Path, PathBuf},
};

/// Renders `path` for embedding in an mq string literal, where Windows backslashes would be escapes.
fn mq_str_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Writes `content` to a temp file and returns the temp dir and file path.
pub fn create_file(name: &str, content: &str) -> (PathBuf, PathBuf) {
    let temp_dir = std::env::temp_dir();
    let temp_file_path = temp_dir.join(name);
    let mut file = File::create(&temp_file_path).expect("Failed to create temp file");
    file.write_all(content.as_bytes())
        .expect("Failed to write to temp file");

    (temp_dir, temp_file_path)
}

/// Writes gzip-compressed `content` to a temp file and returns the temp dir and file path.
pub fn create_gzip_file(name: &str, content: &str) -> (PathBuf, PathBuf) {
    use flate2::Compression;
    use flate2::write::GzEncoder;

    let temp_dir = std::env::temp_dir();
    let temp_file_path = temp_dir.join(name);
    let file = File::create(&temp_file_path).expect("Failed to create temp file");
    let mut encoder = GzEncoder::new(file, Compression::default());
    encoder
        .write_all(content.as_bytes())
        .expect("Failed to write gzip content");
    encoder.finish().expect("Failed to finish gzip stream");

    (temp_dir, temp_file_path)
}

#[rstest]
#[case::nonzero("halt(3)", 3, "")]
#[case::zero(r#"print("hi") | halt(0)"#, 0, "hi\n")]
#[case::inside_try("try: halt(4) catch: 0", 4, "")]
#[case::max("halt(255)", 255, "")]
fn test_cli_halt_exits_with_code(#[case] query: &str, #[case] code: i32, #[case] stdout: &str) {
    cargo::cargo_bin_cmd!("mq")
        .args(["-I", "null", query])
        .assert()
        .code(code)
        .stdout(stdout.to_owned())
        .stderr("");
}

#[rstest]
#[case::too_large("halt(256)")]
#[case::negative("halt(-1)")]
#[case::fraction("halt(1.5)")]
#[case::nan("halt(nan())")]
#[case::infinite("halt(infinite())")]
fn test_cli_halt_rejects_codes_outside_exit_status_range(#[case] query: &str) {
    let assert = cargo::cargo_bin_cmd!("mq").args(["-I", "null", query]).assert().code(5);
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr);
    // The diagnostic wraps the message, so only its start is stable.
    assert!(stderr.contains("exit code must be"), "{stderr}");
}

#[rstest]
#[case::negative_literal("-5 % 3", "-2\n")]
#[case::unary_minus("-(1 + 2)", "-3\n")]
fn test_cli_query_starting_with_hyphen(#[case] query: &str, #[case] stdout: &str) {
    cargo::cargo_bin_cmd!("mq")
        .args(["-I", "null", "--", query])
        .assert()
        .success()
        .stdout(stdout.to_owned());
}

#[rstest]
#[case::number(&["-P5"])]
#[case::equals(&["-I=markdown"])]
#[case::after_flag(&["-eFtext"])]
fn test_cli_short_option_with_attached_value(#[case] options: &[&str]) {
    cargo::cargo_bin_cmd!("mq")
        .args(options)
        .arg(".h.value")
        .write_stdin("# T\n")
        .assert()
        .success()
        .stdout("T\n");
}

#[rstest]
#[case::text("text", ".h", "T\nS\n")]
#[case::csv("csv", ".h", "value\n# T\n## S\n")]
#[case::csv_list("csv", ".list", "value\n- a\n- b\n")]
fn test_unmatched_nodes_are_skipped(#[case] format: &str, #[case] query: &str, #[case] expected: &str) {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    cmd.args(["-F", format, query])
        .write_stdin("# T\n\npara\n\n## S\n\n- a\n- b\n\n```\ncode\n```\n")
        .assert()
        .success()
        .stdout(expected.to_string());
}

#[test]
fn test_cli_run_with_stdin() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd
        .arg("--unbuffered")
        .arg(r#".h | select(contains("title"))"#)
        .write_stdin("# **title**\n\n- test1\n- test2")
        .assert();
    assert.success().code(0).stdout("# **title**\n");

    Ok(())
}

#[test]
fn test_help_markdown_renders_fenced_mq_example() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd.arg("help").arg("map").arg("--markdown").assert();
    let output = String::from_utf8(assert.get_output().stdout.clone())?;

    assert!(output.starts_with("## `map` (function)"));
    assert!(output.contains("```mq\n"));

    Ok(())
}

#[test]
fn test_help_bare_name_shows_module_and_colliding_selector() -> Result<(), Box<dyn std::error::Error>> {
    // `.table` (selector) and `table` (module) share a bare name; the module must not
    // shadow the selector entirely.
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd.arg("help").arg("table").assert();
    let output = String::from_utf8(assert.get_output().stdout.clone())?;

    assert!(output.starts_with("table (module)"));
    assert!(output.contains(".table (selector)"));

    Ok(())
}

#[test]
fn test_help_bare_name_json_stays_module_only() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd.arg("help").arg("table").arg("--json").assert();
    let output = String::from_utf8(assert.get_output().stdout.clone())?;
    let json: serde_json::Value = serde_json::from_str(&output)?;

    assert_eq!(json["name"], "table");
    assert!(
        json.get("kind").is_none(),
        "module JSON should not gain a selector's `kind` field"
    );

    Ok(())
}

#[test]
fn test_help_json_and_markdown_conflict() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    cmd.arg("help")
        .arg("map")
        .arg("--json")
        .arg("--markdown")
        .assert()
        .failure();
}

#[test]
fn test_help_search_lists_name_and_description_matches() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd.arg("help").arg("--search").arg("token").assert().success();
    let output = String::from_utf8(assert.get_output().stdout.clone())?;

    // Name matches come first; each line is `name(params)  first sentence`.
    let first = output.lines().next().unwrap_or_default();
    assert!(first.starts_with("token_"), "{first}");
    assert!(output.contains("token_count(text, model?)  "));

    Ok(())
}

#[test]
fn test_help_search_ranks_exact_name_first_and_skips_partial_words() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd.arg("help").arg("--search").arg("map").assert().success();
    let output = String::from_utf8(assert.get_output().stdout.clone())?;

    assert!(output.lines().next().unwrap_or_default().starts_with("map(v, f)  "));
    // `table::constant_fill` only mentions "maps" in prose, which is not a whole-word match.
    assert!(!output.contains("constant_fill"));

    Ok(())
}

#[test]
fn test_help_search_without_match_fails() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    cmd.arg("help").arg("--search").arg("zzzznomatch").assert().failure();
}

#[test]
fn test_help_search_conflicts_with_name() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    cmd.arg("help").arg("map").arg("--search").arg("x").assert().failure();
}

#[test]
fn test_completion_offers_help_names() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd.arg("completion").arg("bash").assert().success();
    let output = String::from_utf8(assert.get_output().stdout.clone())?;
    assert!(output.contains("token_count"));

    Ok(())
}

#[test]
fn test_help_examples_topic_human() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd.arg("help").arg("examples").assert();
    let output = String::from_utf8(assert.get_output().stdout.clone())?;

    assert!(output.contains("Basic usage:"));
    assert!(output.contains("ARGS"));

    Ok(())
}

#[test]
fn test_help_examples_topic_markdown() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd.arg("help").arg("examples").arg("--markdown").assert();
    let output = String::from_utf8(assert.get_output().stdout.clone())?;

    assert!(output.starts_with("# mq help examples"));
    assert!(output.contains("```sh\n"));

    Ok(())
}

#[test]
fn test_help_examples_topic_json() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd.arg("help").arg("examples").arg("--json").assert();
    let output = String::from_utf8(assert.get_output().stdout.clone())?;
    let value: serde_json::Value = serde_json::from_str(&output)?;

    assert_eq!(value["topic"], "examples");
    assert!(value["content"].as_str().unwrap().contains("Basic usage"));

    Ok(())
}

#[rstest]
#[case("-i")]
#[case("--in-place")]
#[case("--inplace")]
fn update_does_not_accept_misleading_in_place_aliases(#[case] alias: &str) {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    cmd.arg(alias).arg("self").write_stdin("# Title\n").assert().failure();
}

#[test]
fn test_compact_rejected_without_json_format() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    cmd.arg("--compact")
        .arg("-F")
        .arg("yaml")
        .arg("self")
        .write_stdin("# Title\n")
        .assert()
        .failure();
}

#[rstest]
#[case::json(
    vec!["--unbuffered", "-F", "json", ".code_inline"],
    "`inline code`",
    Some(r#"[
  {
    "type": "CodeInline",
    "value": "inline code",
    "position": {
      "start": {
        "line": 1,
        "column": 1
      },
      "end": {
        "line": 1,
        "column": 14
      }
    }
  }
]
"#)
)]
#[case::args(
    vec!["--unbuffered", "--arg", "val1", "test", "select(contains(val1))"],
    "# **title**\n\n- test1\n- test2",
    Some("- test1\n- test2\n")
)]
#[case::update_file(
    vec!["--unbuffered", "--update", r#".h | select(contains("title")) | ltrimstr("titl")"#],
    "# **title**\n\n- test1\n- test2",
    Some("# **e**\n\n- test1\n- test2\n")
)]
#[case::update_nested(
    vec!["--unbuffered", "--update", r#".strong | select(contains("title")) | ltrimstr("titl")"#],
    "# [**title**](url)\n\n- test1\n- test2",
    Some("# [**e**](url)\n\n- test1\n- test2\n")
)]
#[case::update_parts_upcase(
    vec!["--unbuffered", "--update", r#".h | upcase()"#],
    "# Hello *world* [mq](url) `x`",
    Some("# HELLO *WORLD* [MQ](url) `x`\n")
)]
#[case::update_parts_upcase_list(
    vec!["--unbuffered", "--update", r#".list | upcase()"#],
    "- item *one* end",
    Some("- ITEM *ONE* END\n")
)]
#[case::update_parts_replace(
    vec!["--unbuffered", "--update", r#".h | replace("Intro", "Overview")"#],
    "# Intro to [mq](url)",
    Some("# Overview to [mq](url)\n")
)]
#[case::update_parts_replace_across_parts(
    vec!["--unbuffered", "--update", r#".h | replace("Hello world", "Bye")"#],
    "# Hello *world* today",
    Some("# Bye today\n")
)]
#[case::update_parts_gsub(
    vec!["--unbuffered", "--update", r#".h | gsub("^(\\w)", "$1$1")"#],
    "# Hi *there*",
    Some("# HHi *there*\n")
)]
#[case::update_parts_ltrimstr(
    vec!["--unbuffered", "--update", r#".h | ltrimstr("Hello ")"#],
    "# Hello *world* today",
    Some("# *world* today\n")
)]
#[case::update_parts_truncate(
    vec!["--unbuffered", "--update", r#".h | truncate(9, "...")"#],
    "# Hello *world* today",
    Some("# Hello *...*\n")
)]
#[case::update_parts_append(
    vec!["--unbuffered", "--update", r#".h + "!""#],
    "# Hello `world`",
    Some("# Hello `world`!\n")
)]
#[case::update_parts_unrepresentable(
    vec!["--unbuffered", "--update", r#".h | word_wrap(3)"#],
    "# Hello *world*",
    Some("# Hello *world*\n")
)]
#[case::update_parts_markdown_escape(
    vec!["--unbuffered", "--update", r#".h | markdown_escape("text")"#],
    "# a_b *c_d*",
    Some("# a\\_b *c\\_d*\n")
)]
#[case::update_parts_markdown_escape_link_label(
    vec!["--unbuffered", "--update", r#".h | markdown_escape("text")"#],
    "# Read [user_name](guide.md)",
    Some("# Read [user\\_name](guide.md)\n")
)]
#[case::update_parts_markdown_escape_reference(
    vec!["--unbuffered", "--update", r#".h | markdown_escape("text")"#],
    "# Read [&amp;copy; a_b](guide.md)\n",
    Some("# Read [\\&copy; a\\_b](guide.md)\n")
)]
#[case::update_parts_markdown_escape_code(
    vec!["--unbuffered", "--update", r#".h | markdown_escape("code")"#],
    "# \\*a\\* [&amp;copy;](guide.md)\n",
    Some("# \\*a\\* [\\&copy;](guide.md)\n")
)]
#[case::update_parts_append_after_code(
    vec!["--unbuffered", "--update", r#".h | gsub("$", "!")"#],
    "# Hello `w`",
    Some("# Hello `w`!\n")
)]
#[case::update_parts_blockquote(
    vec!["--unbuffered", "--update", r#".blockquote | upcase()"#],
    "> a *b*",
    Some("> A *B*\n")
)]
#[case::update_parts_table_cell(
    vec!["--unbuffered", "--update", r#"if (is_table_cell()): upcase()"#],
    "| *a* b |\n|---|\n| c |",
    Some("| *A* B |\n| ----- |\n| C     |\n")
)]
#[case::update_parts_casefold(
    vec!["--unbuffered", "--update", r#".h | casefold()"#],
    "# Straße *A*",
    Some("# strasse *a*\n")
)]
#[case::update_parts_unicode_normalize(
    vec!["--unbuffered", "--update", r#".h | unicode_normalize("nfkc")"#],
    "# Ａ *ｂ*",
    Some("# A *b*\n")
)]
#[case::update_parts_downcase(
    vec!["--unbuffered", "--update", r#".h | downcase()"#],
    "# A *B*",
    Some("# a *b*\n")
)]
#[case::update_parts_ascii_case(
    vec!["--unbuffered", "--update", r#".h | ascii_upcase()"#],
    "# é *a*",
    Some("# é *A*\n")
)]
#[case::update_parts_ascii_downcase(
    vec!["--unbuffered", "--update", r#".h | ascii_downcase()"#],
    "# É *A*",
    Some("# É *a*\n")
)]
#[case::update_parts_autolink(
    vec!["--unbuffered", "--update", r#".h | upcase()"#],
    "# see http://x.dev *now*",
    Some("# SEE [http://x.dev](http://x.dev) *NOW*\n")
)]
#[case::update_parts_trim_end(
    vec!["--unbuffered", "--update", r#".h | rtrimstr(" c")"#],
    "# a *b* c",
    Some("# a *b*\n")
)]
#[case::update_parts_trim(
    vec!["--unbuffered", "--update", r#".h | trim()"#],
    "# a *b*",
    Some("# a *b*\n")
)]
#[case::update_parts_gsub_group(
    vec!["--unbuffered", "--update", r#".h | gsub("(\\w)", "$1$1")"#],
    "# a *b*",
    Some("# aa *bb*\n")
)]
#[case::update_parts_get_index(
    vec!["--unbuffered", "--update", r#".h | get(1) | upcase()"#],
    "# a *b **c** d*",
    Some("# a *B **C** D*\n")
)]
#[case::update_parts_table_replace(
    vec!["--unbuffered", "--update", r#"if (is_table_cell()): replace("a", "")"#],
    "| *a* b |\n|---|\n| c |",
    Some("|  b |\n| -- |\n| c  |\n")
)]
#[case::update_parts_callout(
    vec!["--unbuffered", "--update", r#"select(is_callout()) | upcase()"#],
    "> [!NOTE]\n> a *b*",
    Some("> [!NOTE]\n> A *B*\n")
)]
#[case::update_parts_mdx_text_element(
    vec!["--unbuffered", "-I", "mdx", r#"select(is_mdx()) | upcase()"#],
    "<Note>a *b*</Note>",
    Some("<Note>A *B*</Note>\n")
)]
#[case::update_parts_mdx_flow_element(
    vec!["--unbuffered", "-I", "mdx", r#"select(is_mdx()) | replace("a b", "c")"#],
    "<Box>\n  a *b*\n</Box>",
    Some("<Box>\n  c\n</Box>\n")
)]
#[case::update_parts_assign(
    vec!["--unbuffered", "--update", r#".h | update("New")"#],
    "# Hello *world*",
    Some("# New\n")
)]
#[case::update_parts_replace_identity(
    vec!["--unbuffered", "--update", r#".h | replace("Read docs", "Read docs")"#],
    "# Read [docs](guide.md)",
    Some("# Read [docs](guide.md)\n")
)]
#[case::update_parts_gsub_identity(
    vec!["--unbuffered", "--update", r#".h | gsub("Read docs", "$0")"#],
    "# Read [docs](guide.md)",
    Some("# Read [docs](guide.md)\n")
)]
#[case::update_parts_assign_child(
    vec!["--unbuffered", "--update", r#".h | get(1) | update("X")"#],
    "# a *b* c",
    Some("# a *X* c\n")
)]
#[case::update_parts_escape_blockquote(
    vec!["--unbuffered", "--update", r#".blockquote | markdown_escape("text")"#],
    "> a *b*\n>\n> c_d",
    Some("> a *b*\n> \n> c\\_d\n")
)]
#[case::null_input(
    vec!["--unbuffered", "-I", "null", "1 | add(2)"],
    "",
    Some("3\n")
)]
#[case::mdx_input(
    vec!["--unbuffered", "-I", "mdx", "select(is_mdx())"],
    r##"import {Chart} from './snowfall.js'
export const year = 2023

# Last year’s snowfall

In {year}, the snowfall was above average.

<Chart color="#fcb32c" year={year} />
<Component />"##,
    Some(r##"import {Chart} from './snowfall.js'
export const year = 2023
{year}
<Chart color="#fcb32c" year={year} />
<Component />
"##)
)]
#[case::nested_item(
    vec!["--unbuffered", "--update" , r#"if (and(or(.link, .definition), get_url() == "a/b/c.html")): update("x/y/z.html")"#],
    "- another item\n\n  [another link]: a/b/c.html",
    Some("- another item\n\n  [another link]: x/y/z.html\n")
)]
#[case::nested_item(
    vec!["--unbuffered", "--update" , r#".code_inline | update("test")"#],
    "# `title`\n# `title`",
    Some("# `test`\n# `test`\n")
)]
#[case::nested_item(
    vec!["--unbuffered", "--update" , r#"if (and(or(.link, .link_ref, .definition), get_url() == "a/b/c.html")): update("x/y/z.html")"#],
    "- item\n\n  [another link]: <a/b/c.html> \"this\n  is a title\"\n\n<!-- -->\n\n    [link2](a/b/c.html)\n    test\n",
    Some("- item\n\n  [another link]: x/y/z.html \"this\n  is a title\"\n\n<!-- -->\n\n    [link2](a/b/c.html)\n    test\n"),
)]
#[case::nested_item(
    vec!["--unbuffered", "--update", "--link-title-style", "paren", "--link-url-style", "angle", r#"if (and(or(.link, .link_ref, .definition), get_url() == "a/b/c.html")): update("x/y/z.html")"#],
    "- item\n\n  [another link]: <a/b/c.html> (this  is a title)\n",
    Some("- item\n\n  [another link]: <x/y/z.html> (this  is a title)\n"),
)]
#[case::empty_results(
    vec!["--unbuffered", "--link-title-style", "paren", "--link-url-style", "angle", r#"select(or(.link, .definition)) | if (eq(get_url(), "a/b/c.html1")): "1234""#],
    "[link](a/b/c.html)\n[link](a/b/c.html)",
    Some(""),
)]
#[case::nodes(
    vec!["--unbuffered", r#".h | nodes"#],
    "# h1\n\nheader\n\n## h2\n\nheader\n\n# h3\n\nheader\n",
    Some("# h1\n## h2\n# h3\n"),
)]
#[case::parallel(
    vec!["--unbuffered", "-P", "0", r#"nodes | .h"#],
    "# h1\n\nheader\n\n## h2\n\nheader\n\n# h3\n\nheader\n",
    Some("# h1\n## h2\n# h3\n"),
)]
#[case::test_stream(
    vec!["--unbuffered", "-I", "text", "--stream", ".h"],
    "# title\n",
    None
)]
#[case::jsonl_nodes_skips_blank_lines(
    vec!["--unbuffered", "-I", "jsonl", "-F", "jsonl", "nodes | len()"],
    "\n{\"a\":1}\n\n",
    Some("1\n")
)]
#[case::jsonl_stream_skips_blank_lines(
    vec!["--unbuffered", "--stream", "-I", "jsonl", "-F", "jsonl", "nodes | len()"],
    "\n{\"a\":1}\n  \n",
    Some("1\n")
)]
#[case::test_aggregate(
    vec!["--unbuffered", "-A", "section::split(2) | section::nth(0) | section::title()"],
    "# title\n\n## subtitle\n",
    Some("subtitle\n")
)]
#[case::section_auto_expand(
    vec!["--unbuffered", "-A", r#"section::section("Introduction")"#],
    "# Introduction\n\nBody text.\n\n# Conclusion\n\nConclusion text.\n",
    Some("# Introduction\n\nBody text.\n")
)]
#[case::section_no_match_empty_output(
    vec!["--unbuffered", "-A", r#"section::section("NonExistent")"#],
    "# Introduction\n\nBody text.\n",
    Some("")
)]
#[case::section_bodies_pipe(
    vec!["--unbuffered", "-A", r#"section::section("Introduction") | section::bodies() | first()"#],
    "# Introduction\n\nBody text.\n",
    Some("Body text.\n")
)]
#[case::table_auto_expand(
    vec!["--unbuffered", "-A", r#"import "table" | table::tables()"#],
    "| Name | Age |\n| ---- | --- |\n| Alice | 30 |\n| Bob | 25 |\n",
    Some("| Name  | Age |\n| ----- | --- |\n| Alice | 30  |\n| Bob   | 25  |\n")
)]
#[case::table_auto_expand_first(
    vec!["--unbuffered", "-A", r#"import "table" | table::tables() | first()"#],
    "| Name | Age |\n| ---- | --- |\n| Alice | 30 |\n| Bob | 25 |\n",
    Some("| Name  | Age |\n| ----- | --- |\n| Alice | 30  |\n| Bob   | 25  |\n")
)]
#[case::table_auto_expand_add_row(
    vec!["--unbuffered", "-A", r#"import "table" | table::tables() | first() | table::add_row(["Charlie", "35"])"#],
    "| Name | Age |\n| ---- | --- |\n| Alice | 30 |\n",
    Some("| Name    | Age |\n| ------- | --- |\n| Alice   | 30  |\n| Charlie | 35  |\n")
)]
#[case::table_auto_expand_add_column(
    vec![
        "--unbuffered",
        "-A",
        r#"import "table" | table::tables() | first() | table::add_column(["City", "Tokyo", "Osaka"])"#,
    ],
    "| Name | Age |\n| ---- | --- |\n| Alice | 30 |\n| Bob | 25 |\n",
    Some("| Name  | Age | City  |\n| ----- | --- | ----- |\n| Alice | 30  | Tokyo |\n| Bob   | 25  | Osaka |\n")
)]
#[case::capture_named_groups(
    vec!["--unbuffered", "-I", "text", r#"capture("(?P<year>\\d{4})-(?P<month>\\d{2})-(?P<day>\\d{2})")"#],
    "2024-01-15",
    Some("{\"year\": \"2024\", \"month\": \"01\", \"day\": \"15\"}\n")
)]
#[case::capture_no_match(
    vec!["--unbuffered", "-I", "text", r#"capture("(?P<year>\\d{4})-(?P<month>\\d{2})")"#],
    "no-match-here",
    Some("{}\n")
)]
#[case::capture_single_group(
    vec!["--unbuffered", "-I", "text", r#"capture("(?P<name>[a-z]+)")"#],
    "hello world",
    Some("{\"name\": \"hello\"}\n")
)]
#[case::capture_markdown_node(
    vec!["--unbuffered", r#".h | capture("(?P<level>\\w+)\\s+(?P<num>\\d+)")"#],
    "# title 42\n",
    Some("{\"level\": \"title\", \"num\": \"42\"}\n")
)]
#[case::grep_basic(
    vec!["--unbuffered", "-F", "grep", ".h"],
    "# title\n\nBody text.\n",
    Some("1:# title\n")
)]
#[case::grep_no_empty_lines(
    vec!["--unbuffered", "-F", "grep", "self"],
    "# title\n\nBody text.\n",
    Some("1:# title\n3:Body text.\n")
)]
#[case::grep_after_context(
    vec!["--unbuffered", "-F", "grep", "--after-context", "1", ".h"],
    "# title\n\nBody text.\n",
    Some("1:# title\n3-Body text.\n")
)]
#[case::grep_before_context(
    vec!["--unbuffered", "-F", "grep", "-B", "1", ".h"],
    "Intro.\n\n# title\n\nBody text.\n",
    Some("1-Intro.\n3:# title\n")
)]
#[case::grep_context_both(
    vec!["--unbuffered", "-F", "grep", "--context", "1", ".h"],
    "Intro.\n\n# title\n\nBody text.\n",
    Some("1-Intro.\n3:# title\n5-Body text.\n")
)]
#[case::grep_multiple_matches_no_separator_when_adjacent(
    vec!["--unbuffered", "-F", "grep", "--after-context", "1", ".h"],
    "# h1\n\nParagraph.\n\n# h2\n\nEnd.\n",
    Some("1:# h1\n3-Paragraph.\n5:# h2\n7-End.\n")
)]
#[case::grep_multiple_matches_separator(
    vec!["--unbuffered", "-F", "grep", "--after-context", "1", ".h"],
    "# h1\n\nP1.\n\nP2.\n\n# h2\n\nEnd.\n",
    Some("1:# h1\n3-P1.\n--\n7:# h2\n9-End.\n")
)]
#[case::input_format_json(
    vec!["--unbuffered", "-I", "json", "[.\"name\", .\"age\"]"],
    r#"{"name": "Alice", "age": 30}"#,
    Some("[\"Alice\", 30]\n")
)]
#[case::input_format_yaml(
    vec!["--unbuffered", "-I", "yaml", "[.\"name\", .\"age\"]"],
    "name: Alice\nage: 30\n",
    Some("[\"Alice\", 30]\n")
)]
#[case::input_format_toml(
    vec!["--unbuffered", "-I", "toml", ".[] | map(fn(x): [do x | .\"name\" end, do x | .\"age\" end];)"],
    "[person]\nname = \"Alice\"\nage = 30\n",
    Some("[[\"Alice\", 30]]\n")
)]
#[case::input_format_csv(
    vec!["--unbuffered", "-I", "csv", "map(fn(x): [do x | .\"name\" end, do x | .\"age\" end];)"],
    "name,age\nAlice,30\nBob,25\n",
    Some("[[\"Alice\", \"30\"], [\"Bob\", \"25\"]]\n")
)]
#[case::input_format_tsv(
    vec!["--unbuffered", "-I", "tsv", "map(fn(x): [do x | .\"name\" end, do x | .\"age\" end];)"],
    "name\tage\nAlice\t30\nBob\t25\n",
    Some("[[\"Alice\", \"30\"], [\"Bob\", \"25\"]]\n")
)]
#[case::input_format_psv(
    vec!["--unbuffered", "-I", "psv", "map(fn(x): [do x | .\"name\" end, do x | .\"age\" end];)"],
    "name|age\nAlice|30\nBob|25\n",
    Some("[[\"Alice\", \"30\"], [\"Bob\", \"25\"]]\n")
)]
#[case::input_format_xml(
    vec!["--unbuffered", "-I", "xml", "self"],
    "<root>text</root>",
    Some("{\"tag\": \"root\", \"attributes\": {}, \"children\": [], \"text\": \"text\"}\n")
)]
#[case::output_format_json_compact(
    vec!["--unbuffered", "-I", "json", "-F", "json", "--compact", "self"],
    r#"{"name": "Alice", "age": 30}"#,
    Some("{\"name\":\"Alice\",\"age\":30}\n")
)]
#[case::output_format_json_empty(
    vec!["--unbuffered", "-F", "json", ".h"],
    "text",
    Some("[]\n")
)]
#[case::output_format_yaml(
    vec!["--unbuffered", "-I", "json", "-F", "yaml", "self"],
    r#"{"name": "Alice", "age": 30}"#,
    Some("name: Alice\nage: 30\n")
)]
#[case::output_format_toml(
    vec!["--unbuffered", "-I", "json", "-F", "toml", "self"],
    r#"{"name": "Alice", "age": 30}"#,
    Some("name = \"Alice\"\nage = 30\n")
)]
#[case::output_format_csv(
    vec!["--unbuffered", "-I", "json", "-F", "csv", "self"],
    r#"[{"name": "Alice", "age": 30}, {"name": "Bob", "age": 25}]"#,
    Some("age,name\n30,Alice\n25,Bob\n")
)]
#[case::output_format_xml_round_trip(
    vec!["--unbuffered", "-I", "xml", "-F", "xml", "self"],
    "<root>text</root>",
    Some("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<root>text</root>\n")
)]
#[case::output_format_xml_generic(
    vec!["--unbuffered", "-I", "json", "-F", "xml", "self"],
    r#"{"name": "Alice", "age": 30}"#,
    Some("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<root>\n  <name>Alice</name>\n  <age>30</age>\n</root>\n")
)]
#[case::select_skips_non_matching_wrapped_list_items(
    vec!["--unbuffered", r#"select(.code.lang == "bash") | to_text()"#],
    "- An [Amazon Bedrock Knowledge Base](https://aws.amazon.com/bedrock/knowledge-bases/)\n  indexes **one configurable [Confluence](https://www.atlassian.com/software/confluence)\n  space** (the space key is an OpenTofu variable)\n- [Confluence](https://www.atlassian.com/software/confluence) credentials are\n  rendered by OpenTofu into an [AWS Secrets Manager](https://aws.amazon.com/secrets-manager/)\n  secret - the only credential store the Bedrock connector accepts\n\n```bash\necho \"hello\"\n```\n",
    Some("echo \"hello\"\n")
)]
#[case::select_skips_non_matching_wrapped_list_items_markdown_format(
    vec!["--unbuffered", r#"select(.code.lang == "bash")"#],
    "- An [Amazon Bedrock Knowledge Base](https://aws.amazon.com/bedrock/knowledge-bases/)\n  indexes **one configurable [Confluence](https://www.atlassian.com/software/confluence)\n  space** (the space key is an OpenTofu variable)\n- [Confluence](https://www.atlassian.com/software/confluence) credentials are\n  rendered by OpenTofu into an [AWS Secrets Manager](https://aws.amazon.com/secrets-manager/)\n  secret - the only credential store the Bedrock connector accepts\n\n```bash\necho \"hello\"\n```\n",
    Some("```bash\necho \"hello\"\n```\n")
)]
#[case::select_skips_non_matching_container_nodes(
    vec!["--unbuffered", "select(.h1)"],
    "- [Link](http://a) **bold** item\n- another *em* ~~del~~ item\n\n> [Quoted link](http://b)\n\n| [Cell link](http://c) | **Cell bold** |\n| --- | --- |\n| a | b |\n\n[^1]: [Footnote link](http://d)\n\n# DONE\n",
    Some("# DONE\n")
)]
#[case::limit_first_result(
    vec!["--unbuffered", "--limit", "1", ".h"],
    "# h1\n\n## h2\n\n### h3\n",
    Some("# h1\n")
)]
#[case::limit_more_than_available(
    vec!["--unbuffered", "--limit", "10", ".h"],
    "# h1\n\n## h2\n",
    Some("# h1\n\n## h2\n")
)]
#[case::skip_first_result(
    vec!["--unbuffered", "--skip", "1", ".h"],
    "# h1\n\n## h2\n\n### h3\n",
    Some("## h2\n\n### h3\n")
)]
#[case::skip_and_limit(
    vec!["--unbuffered", "--skip", "1", "--limit", "1", ".h"],
    "# h1\n\n## h2\n\n### h3\n",
    Some("## h2\n")
)]
#[case::skip_counts_only_matching_code_blocks(
    vec!["--unbuffered", "--skip", "1", "--limit", "1", r#".code("vars").value"#],
    "# Title\n\n```vars\none\n```\n\nText\n\n```sh\nother\n```\n\n```vars\ntwo\n```\n",
    Some("two\n")
)]
#[case::skip_beyond_results(
    vec!["--unbuffered", "--skip", "99", ".h"],
    "# h1\n\n## h2\n",
    Some("")
)]
fn test_cli_commands(
    #[case] args: Vec<&str>,
    #[case] input: &str,
    #[case] expected_output: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let mut assert = cmd.args(args);

    if !input.is_empty() {
        assert = assert.write_stdin(input);
    }

    let assert = assert.assert();

    if let Some(output) = expected_output {
        assert.success().code(0).stdout(output.to_owned());
    } else {
        assert.success().code(0);
    }

    Ok(())
}

#[test]
fn test_cli_run_with_raw_file_and_stdin() -> Result<(), Box<dyn std::error::Error>> {
    let (_, temp_file_path) = create_file("input.txt", "test");
    let temp_file_path_clone = temp_file_path.clone();

    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd
        .arg("--unbuffered")
        .arg("--rawfile")
        .arg("file1")
        .arg(temp_file_path.to_string_lossy().to_string())
        .arg("select(contains(file1))")
        .write_stdin("# **title**\n\n- test1\n- test2")
        .assert();
    assert.success().code(0).stdout("- test1\n- test2\n");

    Ok(())
}

#[test]
fn test_cli_run_with_file_input() -> Result<(), Box<dyn std::error::Error>> {
    let (_, temp_file_path) = create_file("test_cli_run_with_file_input.md", "# **title**\n\n- test1\n- test2");
    let temp_file_path_clone = temp_file_path.clone();

    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg(r#".h | select(contains("title"))"#)
        .arg(temp_file_path.to_string_lossy().to_string())
        .assert();

    assert.success().code(0).stdout("# **title**\n");
    Ok(())
}

#[test]
fn test_cli_run_with_query_from_file() -> Result<(), Box<dyn std::error::Error>> {
    let (_, temp_file_path) = create_file(
        "test_cli_run_with_query_from_file.mq",
        r#".h | select(contains("title"))"#,
    );
    let temp_file_path_clone = temp_file_path.clone();

    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg("--from-file")
        .arg(temp_file_path.to_string_lossy().to_string())
        .write_stdin("# **title**\n\n- test1\n- test2")
        .assert();

    assert.success().code(0).stdout("# **title**\n");
    Ok(())
}

#[test]
fn test_cli_run_with_csv_input() -> Result<(), Box<dyn std::error::Error>> {
    let csv_content = "name,age\nAlice,30\nBob,25";
    let (_, temp_file_path) = create_file("test_cli_run_with_csv_input.csv", csv_content);
    let temp_file_path_clone = temp_file_path.clone();

    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg("-I")
        .arg("raw")
        .arg(r#"include "csv" | csv_parse(false) | csv_to_markdown_table()"#)
        .arg(temp_file_path.to_string_lossy().to_string())
        .assert();

    assert.success().code(0).stdout(
        "| name | age |
| --- | --- |
| Alice | 30 |
| Bob | 25 |
",
    );
    Ok(())
}

#[test]
fn test_auto_format_json_extension() -> Result<(), Box<dyn std::error::Error>> {
    let (_, temp_file_path) = create_file("test_auto_format.json", r#"{"name": "Alice"}"#);
    let temp_file_path_clone = temp_file_path.clone();
    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }
    let assert = cargo::cargo_bin_cmd!("mq")
        .arg("--unbuffered")
        .arg(".[]")
        .arg(temp_file_path.to_string_lossy().to_string())
        .assert();
    assert.success().code(0).stdout("[\"Alice\"]\n");
    Ok(())
}

#[test]
fn test_auto_format_yaml_extension() -> Result<(), Box<dyn std::error::Error>> {
    let (_, temp_file_path) = create_file("test_auto_format.yaml", "name: Alice\n");
    let temp_file_path_clone = temp_file_path.clone();
    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }
    let assert = cargo::cargo_bin_cmd!("mq")
        .arg("--unbuffered")
        .arg(".[]")
        .arg(temp_file_path.to_string_lossy().to_string())
        .assert();
    assert.success().code(0).stdout("[\"Alice\"]\n");
    Ok(())
}

#[test]
fn test_auto_format_toml_extension() -> Result<(), Box<dyn std::error::Error>> {
    let (_, temp_file_path) = create_file("test_auto_format.toml", "[person]\nname = \"Alice\"\n");
    let temp_file_path_clone = temp_file_path.clone();
    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }
    let assert = cargo::cargo_bin_cmd!("mq")
        .arg("--unbuffered")
        .arg(".[]")
        .arg(temp_file_path.to_string_lossy().to_string())
        .assert();
    assert.success().code(0).stdout("[{\"name\": \"Alice\"}]\n");
    Ok(())
}

#[test]
fn test_auto_format_csv_extension() -> Result<(), Box<dyn std::error::Error>> {
    let (_, temp_file_path) = create_file("test_auto_format.csv", "name,age\nAlice,30\n");
    let temp_file_path_clone = temp_file_path.clone();
    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }
    let assert = cargo::cargo_bin_cmd!("mq")
        .arg("--unbuffered")
        .arg(".[]")
        .arg(temp_file_path.to_string_lossy().to_string())
        .assert();
    assert
        .success()
        .code(0)
        .stdout("[{\"name\": \"Alice\", \"age\": \"30\"}]\n");
    Ok(())
}

#[test]
fn test_auto_format_tsv_extension() -> Result<(), Box<dyn std::error::Error>> {
    let (_, temp_file_path) = create_file("test_auto_format.tsv", "name\tage\nAlice\t30\n");
    let temp_file_path_clone = temp_file_path.clone();
    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }
    let assert = cargo::cargo_bin_cmd!("mq")
        .arg("--unbuffered")
        .arg(".[]")
        .arg(temp_file_path.to_string_lossy().to_string())
        .assert();
    assert
        .success()
        .code(0)
        .stdout("[{\"name\": \"Alice\", \"age\": \"30\"}]\n");
    Ok(())
}

#[test]
fn test_auto_format_psv_extension() -> Result<(), Box<dyn std::error::Error>> {
    let (_, temp_file_path) = create_file("test_auto_format.psv", "name|age\nAlice|30\n");
    let temp_file_path_clone = temp_file_path.clone();
    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }
    let assert = cargo::cargo_bin_cmd!("mq")
        .arg("--unbuffered")
        .arg(".[]")
        .arg(temp_file_path.to_string_lossy().to_string())
        .assert();
    assert
        .success()
        .code(0)
        .stdout("[{\"name\": \"Alice\", \"age\": \"30\"}]\n");
    Ok(())
}

#[test]
fn test_cli_run_with_html_input() -> Result<(), Box<dyn std::error::Error>> {
    let html_content = r#"
<!DOCTYPE html>
<html>
<head>
    <title>Test HTML</title>
</head>
<body>
    <h1>Sample Title</h1>
    <p>This is a <strong>test</strong> paragraph.</p>
</body>
</html>
"#;
    let (_, temp_file_path) = create_file("test_cli_run_with_html_input.html", html_content);
    let temp_file_path_clone = temp_file_path.clone();

    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg(".h1")
        .arg(temp_file_path.to_string_lossy().to_string())
        .assert();

    assert.success().code(0).stdout("# Sample Title\n");
    Ok(())
}

#[test]
fn test_cli_run_with_mdx_input_file() -> Result<(), Box<dyn std::error::Error>> {
    let mdx_content = r##"import {Chart} from './snowfall.js'
export const year = 2023

# Last year’s snowfall

In {year}, the snowfall was above average.

<Chart color="#fcb32c" year={year} />
<Component />"##;
    let (_, temp_file_path) = create_file("test_cli_run_with_mdx_input.mdx", mdx_content);
    let temp_file_path_clone = temp_file_path.clone();

    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg("-I")
        .arg("mdx")
        .arg("select(is_mdx())")
        .arg(temp_file_path.to_string_lossy().to_string())
        .assert();

    assert
        .success()
        .code(0)
        .stdout(
            "import {Chart} from './snowfall.js'\nexport const year = 2023\n{year}\n<Chart color=\"#fcb32c\" year={year} />\n<Component />\n",
        );
    Ok(())
}

#[test]
fn test_read_file() -> Result<(), Box<dyn std::error::Error>> {
    let (_, temp_file_path) = create_file("test_read_file.md", "test");
    let temp_file_path_clone = temp_file_path.clone();

    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg("--allow-read")
        .arg(format!(r#"read_file("{}")"#, mq_str_path(&temp_file_path)))
        .arg(temp_file_path.to_string_lossy().to_string())
        .assert();

    assert.success().code(0).stdout("test\n");
    Ok(())
}

#[test]
fn test_read_file_without_allow_read_is_blocked() -> Result<(), Box<dyn std::error::Error>> {
    let (_, temp_file_path) = create_file("test_read_file_blocked.md", "test");
    let temp_file_path_clone = temp_file_path.clone();

    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg(format!(r#"read_file("{}")"#, mq_str_path(&temp_file_path)))
        .arg(temp_file_path.to_string_lossy().to_string())
        .assert();

    assert.failure();
    Ok(())
}

#[test]
fn test_repl_with_allow_read_permits_read_file() -> Result<(), Box<dyn std::error::Error>> {
    let (_, temp_file_path) = create_file("test_repl_read_file.md", "repl-read-content");
    let temp_file_path_clone = temp_file_path.clone();

    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }

    let path = mq_str_path(&temp_file_path);

    let config_dir = tempfile::tempdir()?;
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.env("MQ_CONFIG_DIR", config_dir.path());
    let assert = cmd
        .arg("--allow-read")
        .arg("repl")
        .write_stdin(format!("read_file(\"{}\")\n", path))
        .assert();

    let stdout = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    assert!(
        stdout.contains("repl-read-content"),
        "expected repl output to contain file contents, got: {stdout}"
    );
    Ok(())
}

#[test]
fn test_repl_without_allow_read_is_blocked() -> Result<(), Box<dyn std::error::Error>> {
    let (_, temp_file_path) = create_file("test_repl_read_file_blocked.md", "repl-read-content");
    let temp_file_path_clone = temp_file_path.clone();

    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }

    let path = mq_str_path(&temp_file_path);

    let config_dir = tempfile::tempdir()?;
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.env("MQ_CONFIG_DIR", config_dir.path());
    let assert = cmd
        .arg("repl")
        .write_stdin(format!("read_file(\"{}\")\n", path))
        .assert();

    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).to_string();
    let normalized = stderr
        .replace('│', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        normalized.contains("filesystem reads are disabled"),
        "expected repl output to report reads are disabled, got: {stderr}"
    );
    Ok(())
}

#[test]
fn test_piped_stdin_without_query_runs_identity_instead_of_repl() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.write_stdin("# Title\n").assert().success().stdout("# Title\n");
    Ok(())
}

#[test]
fn test_repl_with_file_arg_loads_content() -> Result<(), Box<dyn std::error::Error>> {
    let (_, temp_file_path) = create_file("test_repl_file_arg.md", "# Repl File Heading");
    let temp_file_path_clone = temp_file_path.clone();

    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }

    let config_dir = tempfile::tempdir()?;
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.env("MQ_CONFIG_DIR", config_dir.path());
    let assert = cmd.arg("repl").arg(&temp_file_path).write_stdin("self\n").assert();

    let stdout = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    assert!(
        stdout.contains("Repl File Heading"),
        "expected repl output to contain file contents, got: {stdout}"
    );
    Ok(())
}

#[test]
fn test_repl_with_multiple_file_args_combines_content() -> Result<(), Box<dyn std::error::Error>> {
    let (_, path_a) = create_file("test_repl_multi_file_a.md", "# Multi File Heading A");
    let (_, path_b) = create_file("test_repl_multi_file_b.md", "# Multi File Heading B");
    let path_a_clone = path_a.clone();
    let path_b_clone = path_b.clone();

    defer! {
        if path_a_clone.exists() {
            std::fs::remove_file(&path_a_clone).expect("Failed to delete temp file");
        }
        if path_b_clone.exists() {
            std::fs::remove_file(&path_b_clone).expect("Failed to delete temp file");
        }
    }

    let config_dir = tempfile::tempdir()?;
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.env("MQ_CONFIG_DIR", config_dir.path());
    let assert = cmd.arg("repl").arg(&path_a).arg(&path_b).write_stdin("self\n").assert();

    let stdout = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    assert!(stdout.contains("Multi File Heading A"), "got: {stdout}");
    assert!(stdout.contains("Multi File Heading B"), "got: {stdout}");
    Ok(())
}

#[test]
fn test_repl_piped_stdin_does_not_touch_history() -> Result<(), Box<dyn std::error::Error>> {
    let config_dir = tempfile::tempdir()?;
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.env("MQ_CONFIG_DIR", config_dir.path())
        .arg("repl")
        .write_stdin("self\n")
        .assert()
        .success();

    assert!(!config_dir.path().join("history.txt").exists());
    Ok(())
}

#[test]
fn test_repl_no_files_still_seeds_empty() -> Result<(), Box<dyn std::error::Error>> {
    let config_dir = tempfile::tempdir()?;
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.env("MQ_CONFIG_DIR", config_dir.path());
    let assert = cmd.arg("repl").write_stdin("self\n").assert();

    assert.success();
    Ok(())
}

#[test]
fn test_repl_load_command_multiple_files() -> Result<(), Box<dyn std::error::Error>> {
    let (_, path_a) = create_file("test_repl_load_multi_a.md", "# Load Multi Heading A");
    let (_, path_b) = create_file("test_repl_load_multi_b.md", "# Load Multi Heading B");
    let path_a_clone = path_a.clone();
    let path_b_clone = path_b.clone();

    defer! {
        if path_a_clone.exists() {
            std::fs::remove_file(&path_a_clone).expect("Failed to delete temp file");
        }
        if path_b_clone.exists() {
            std::fs::remove_file(&path_b_clone).expect("Failed to delete temp file");
        }
    }

    let config_dir = tempfile::tempdir()?;
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.env("MQ_CONFIG_DIR", config_dir.path());
    let assert = cmd
        .arg("repl")
        .write_stdin(format!(
            "/load {} {}\nself\n",
            path_a.to_string_lossy(),
            path_b.to_string_lossy()
        ))
        .assert();

    let stdout = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    assert!(stdout.contains("Load Multi Heading A"), "got: {stdout}");
    assert!(stdout.contains("Load Multi Heading B"), "got: {stdout}");
    Ok(())
}

#[test]
fn test_repl_load_command_glob() -> Result<(), Box<dyn std::error::Error>> {
    let (temp_dir, path_a) = create_file("test_repl_load_glob_a.md", "# Load Glob Heading A");
    let (_, path_b) = create_file("test_repl_load_glob_b.md", "# Load Glob Heading B");
    let path_a_clone = path_a.clone();
    let path_b_clone = path_b.clone();

    defer! {
        if path_a_clone.exists() {
            std::fs::remove_file(&path_a_clone).expect("Failed to delete temp file");
        }
        if path_b_clone.exists() {
            std::fs::remove_file(&path_b_clone).expect("Failed to delete temp file");
        }
    }

    let pattern = temp_dir.join("test_repl_load_glob_*.md");
    let config_dir = tempfile::tempdir()?;
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.env("MQ_CONFIG_DIR", config_dir.path());
    let assert = cmd
        .arg("repl")
        .write_stdin(format!("/load {}\nself\n", pattern.to_string_lossy()))
        .assert();

    let stdout = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    assert!(stdout.contains("Load Glob Heading A"), "got: {stdout}");
    assert!(stdout.contains("Load Glob Heading B"), "got: {stdout}");
    Ok(())
}

#[test]
fn test_collection() -> Result<(), Box<dyn std::error::Error>> {
    let temp_dir = tempfile::tempdir()?;
    std::fs::write(temp_dir.path().join("a.md"), "# Hello\n")?;

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg("--allow-read")
        .arg("-I")
        .arg("null")
        .arg(format!(
            r#"collection("{}") | map(self, fn(page): get(page, "title");)"#,
            mq_str_path(temp_dir.path())
        ))
        .write_stdin("")
        .assert();

    assert.success().code(0).stdout("[\"Hello\"]\n");
    Ok(())
}

#[test]
fn test_collection_without_allow_read_is_blocked() -> Result<(), Box<dyn std::error::Error>> {
    let temp_dir = tempfile::tempdir()?;
    std::fs::write(temp_dir.path().join("a.md"), "# Hello\n")?;

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg("-I")
        .arg("null")
        .arg(format!(r#"collection("{}")"#, mq_str_path(temp_dir.path())))
        .write_stdin("")
        .assert();

    assert.failure();
    Ok(())
}

#[test]
fn test_walk_files() -> Result<(), Box<dyn std::error::Error>> {
    let temp_dir = tempfile::tempdir()?;
    std::fs::write(temp_dir.path().join("a.md"), "# Hello\n")?;
    std::fs::write(temp_dir.path().join("b.txt"), "plain text")?;

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg("--allow-read")
        .arg("-I")
        .arg("null")
        .arg(format!(r#"walk_files("{}")"#, mq_str_path(temp_dir.path())))
        .write_stdin("")
        .assert();

    assert.success().code(0).stdout("[\"a.md\", \"b.txt\"]\n");
    Ok(())
}

#[test]
fn test_walk_files_without_allow_read_is_blocked() -> Result<(), Box<dyn std::error::Error>> {
    let temp_dir = tempfile::tempdir()?;
    std::fs::write(temp_dir.path().join("a.md"), "# Hello\n")?;

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg("-I")
        .arg("null")
        .arg(format!(r#"walk_files("{}")"#, mq_str_path(temp_dir.path())))
        .write_stdin("")
        .assert();

    assert.failure();
    Ok(())
}

#[test]
fn test_file_exists() -> Result<(), Box<dyn std::error::Error>> {
    let (_, temp_file_path) = create_file("test_file_exists.md", "test");
    let temp_file_path_clone = temp_file_path.clone();

    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg("--allow-read")
        .arg(format!(r#"file_exists("{}")"#, mq_str_path(&temp_file_path)))
        .arg(temp_file_path.to_string_lossy().to_string())
        .assert();

    assert.success().code(0).stdout("true\n");
    Ok(())
}

#[test]
fn test_file_exists_without_allow_read_is_blocked() -> Result<(), Box<dyn std::error::Error>> {
    let (_, temp_file_path) = create_file("test_file_exists_blocked.md", "test");
    let temp_file_path_clone = temp_file_path.clone();

    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg(format!(r#"file_exists("{}")"#, mq_str_path(&temp_file_path)))
        .arg(temp_file_path.to_string_lossy().to_string())
        .assert();

    assert.failure();
    Ok(())
}

#[test]
fn test_file_info() -> Result<(), Box<dyn std::error::Error>> {
    let (_, temp_file_path) = create_file("test_file_info.md", "test");
    let temp_file_path_clone = temp_file_path.clone();

    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg("--allow-read")
        .arg(format!(r#"file_info("{}") | ."kind""#, mq_str_path(&temp_file_path)))
        .arg(temp_file_path.to_string_lossy().to_string())
        .assert();

    assert.success().code(0).stdout("file\n");
    Ok(())
}

#[test]
fn test_file_info_without_allow_read_is_blocked() -> Result<(), Box<dyn std::error::Error>> {
    let (_, temp_file_path) = create_file("test_file_info_blocked.md", "test");
    let temp_file_path_clone = temp_file_path.clone();

    defer! {
        if temp_file_path_clone.exists() {
            std::fs::remove_file(&temp_file_path_clone).expect("Failed to delete temp file");
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg(format!(r#"file_info("{}")"#, mq_str_path(&temp_file_path)))
        .arg(temp_file_path.to_string_lossy().to_string())
        .assert();

    assert.failure();
    Ok(())
}

#[test]
fn test_output_format_toml_requires_dict() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .args(["--unbuffered", "-I", "json", "-F", "toml", "self"])
        .write_stdin(r#"["Alice", 30]"#)
        .assert();

    assert.failure();
    Ok(())
}

#[test]
fn test_def_argument_scope_with_let_and_do() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd
        .arg("--unbuffered")
        .arg("-I")
        .arg("null")
        .arg("let a = 10 | def c(cc): do cc + 3;; | c(1)")
        .assert();

    assert.success().code(0).stdout("4\n");

    Ok(())
}

#[test]
fn test_loop_with_break() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd
        .arg("--unbuffered")
        .arg("-I")
        .arg("null")
        .arg("let x = 0 | loop: let x = x + 1 | if(x > 3): break else: x;;")
        .assert();

    assert.success().code(0).stdout("3\n");

    Ok(())
}

#[test]
fn test_loop_with_counter() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd
        .arg("--unbuffered")
        .arg("-I")
        .arg("null")
        .arg("let x = 0 | loop: let x = x + 1 | if(x > 5): break else: x;;")
        .assert();

    assert.success().code(0).stdout("5\n");

    Ok(())
}

#[test]
fn test_loop_with_continue() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd
        .arg("--unbuffered")
        .arg("-I")
        .arg("null")
        .arg("let x = 0 | loop: let x = x + 1 | if(x < 3): continue elif(x > 5): break else: x;;")
        .assert();

    assert.success().code(0).stdout("5\n");

    Ok(())
}

#[test]
fn test_let_array_destructuring() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd
        .arg("--unbuffered")
        .arg("-I")
        .arg("null")
        .arg("let [a, b] = [1, 2] | a")
        .assert();

    assert.success().code(0).stdout("1\n");

    Ok(())
}

#[test]
fn test_let_array_rest_destructuring() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd
        .arg("--unbuffered")
        .arg("-I")
        .arg("null")
        .arg("let [x, ..r] = [1, 2, 3] | r")
        .assert();

    assert.success().code(0).stdout("[2, 3]\n");

    Ok(())
}

#[test]
fn test_let_dict_destructuring() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd
        .arg("--unbuffered")
        .arg("-I")
        .arg("null")
        .arg(r#"let {a} = {"a": 10} | a"#)
        .assert();

    assert.success().code(0).stdout("10\n");

    Ok(())
}

#[test]
fn test_let_dict_destructuring_explicit_key() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd
        .arg("--unbuffered")
        .arg("-I")
        .arg("null")
        .arg(r#"let {a: xxx} = {"a": 10, "b": 20} | xxx"#)
        .assert();

    assert.success().code(0).stdout("10\n");

    Ok(())
}

#[test]
fn test_var_array_destructuring_mutation() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd
        .arg("--unbuffered")
        .arg("-I")
        .arg("null")
        .arg("var [a, b] = [1, 2] | a = 99 | a")
        .assert();

    assert.success().code(0).stdout("99\n");

    Ok(())
}

#[test]
fn test_let_simple_regression() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd
        .arg("--unbuffered")
        .arg("-I")
        .arg("null")
        .arg("let a = 42 | a")
        .assert();

    assert.success().code(0).stdout("42\n");

    Ok(())
}

#[rstest]
// select() on markdown input replaces non-matching nodes with an empty
// value instead of dropping them, so --exit-status must treat that empty
// value as no result, not just `None`.
#[case::truthy_match(vec!["--unbuffered", "--exit-status", "select(.h1)"], "# title\n\nbody", 0)]
#[case::no_match_is_no_result(vec!["--unbuffered", "-e", "select(.h2)"], "# title\n\nbody", 4)]
#[case::bare_false_is_a_result(vec!["--unbuffered", "-I", "null", "-e", "false"], "", 0)]
#[case::bare_null(vec!["--unbuffered", "-I", "null", "-e", "None"], "", 4)]
#[case::bare_empty_string(vec!["--unbuffered", "-I", "null", "-e", "\"\""], "", 4)]
#[case::markdown_false_is_a_result(vec!["--unbuffered", "-e", "false"], "# title", 0)]
#[case::markdown_null(vec!["--unbuffered", "-e", "None"], "# title", 4)]
#[case::bare_truthy_number(vec!["--unbuffered", "-I", "null", "-e", "1"], "", 0)]
#[case::runtime_error(vec!["--unbuffered", "-I", "null", "-e", "error(\"x\")"], "", 5)]
#[case::syntax_error(vec!["--unbuffered", "-I", "null", "-e", "bad("], "", 3)]
#[case::unreadable_file(vec!["--unbuffered", "-e", ".h1", "/nonexistent/input.md"], "", 2)]
#[case::unreadable_mqc_query(vec!["--unbuffered", "-e", "/nonexistent/query.mqc"], "# title", 2)]
#[case::grep_match(vec!["--unbuffered", "-e", "-F", "grep", ".h1"], "# title\n\nbody", 0)]
#[case::grep_no_match(vec!["--unbuffered", "-e", "-F", "grep", ".h2"], "# title\n\nbody", 4)]
#[case::count_match(vec!["--unbuffered", "-e", "--count", ".h1"], "# title\n\nbody", 0)]
#[case::count_no_match(vec!["--unbuffered", "-e", "--count", ".h2"], "# title\n\nbody", 4)]
#[case::count_limit_zero(vec!["--unbuffered", "-e", "--count", "--limit", "0", ".h1"], "# title\n\nbody", 4)]
#[case::count_skip_all(vec!["--unbuffered", "-e", "--count", "--skip", "5", ".h1"], "# title\n\nbody", 4)]
#[case::halt_wins(vec!["--unbuffered", "-I", "null", "-e", "halt(7)"], "", 7)]
#[case::runtime_error_without_exit_status(vec!["--unbuffered", "-I", "null", "error(\"x\")"], "", 5)]
#[case::syntax_error_without_exit_status(vec!["--unbuffered", "-I", "null", "bad("], "", 3)]
#[case::unreadable_file_without_exit_status(vec!["--unbuffered", ".h1", "/nonexistent/input.md"], "", 2)]
fn test_exit_status(
    #[case] args: Vec<&str>,
    #[case] input: &str,
    #[case] expected_code: i32,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let mut assert = cmd.args(args);

    if !input.is_empty() {
        assert = assert.write_stdin(input);
    }

    assert.assert().code(expected_code);

    Ok(())
}

#[rstest]
// With more files than `parallel_threshold`, batch processing fans out
// across rayon worker threads. --exit-status must aggregate truthiness
// across all of them, not just the main thread.
#[case::match_found(true, 0)]
#[case::no_match(false, 4)]
fn test_exit_status_parallel_batch(
    #[case] has_match: bool,
    #[case] expected_code: i32,
) -> Result<(), Box<dyn std::error::Error>> {
    let files: Vec<PathBuf> = (0..11)
        .map(|i| {
            let content = if has_match && i == 5 {
                "# YES\n"
            } else {
                "no heading here\n"
            };
            create_file(&format!("test_exit_status_parallel_batch_{has_match}_{i}.md"), content).1
        })
        .collect();
    let files_clone = files.clone();

    defer! {
        for file in &files_clone {
            if file.exists() {
                std::fs::remove_file(file).expect("Failed to delete temp file");
            }
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--unbuffered").arg("--exit-status").arg("select(.h1)");
    for file in &files {
        cmd.arg(file.to_string_lossy().to_string());
    }
    cmd.assert().code(expected_code);

    Ok(())
}

#[test]
fn test_output_file_collects_every_input() -> Result<(), Box<dyn std::error::Error>> {
    let (_, first) = create_file("test_output_file_collects_every_input_1.md", "# A\n");
    let (_, second) = create_file("test_output_file_collects_every_input_2.md", "# B\n");
    let output = std::env::temp_dir().join("test_output_file_collects_every_input_out.md");
    let (first_clone, second_clone, output_clone) = (first.clone(), second.clone(), output.clone());

    defer! {
        for file in [&first_clone, &second_clone, &output_clone] {
            let _ = std::fs::remove_file(file);
        }
    }

    for _ in 0..2 {
        let mut cmd = cargo::cargo_bin_cmd!("mq");
        cmd.arg("-o")
            .arg(&output)
            .arg(".h1")
            .arg(&first)
            .arg(&second)
            .assert()
            .success();
        assert_eq!(std::fs::read_to_string(&output)?, "# A\n# B\n");
    }

    Ok(())
}

#[test]
fn test_quiet_suppresses_query_output() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    cmd.arg("--quiet")
        .arg("-I")
        .arg("null")
        .arg("1")
        .assert()
        .success()
        .stdout("")
        .stderr("");
}

#[test]
fn test_quiet_preserves_runtime_error_diagnostics() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd
        .arg("--quiet")
        .arg("-I")
        .arg("null")
        .arg(r#"error("expected failure")"#)
        .assert();
    let stderr = String::from_utf8(assert.get_output().stderr.clone()).unwrap();
    assert.failure();
    assert!(stderr.contains("expected failure"), "stderr was:\n{stderr}");
}

#[test]
fn test_quiet_preserves_explicit_print_and_stderr_output() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    cmd.arg("--quiet")
        .arg("-I")
        .arg("null")
        .arg(r#"print("stdout") | stderr("stderr")"#)
        .assert()
        .success()
        .stdout("stdout\n")
        .stderr("stderr\n");
}

#[test]
fn test_quiet_accepts_raw_control_chars() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    cmd.args(["--quiet", "--raw-control-chars", "-I", "null", r#"print("a")"#])
        .assert()
        .success()
        .stdout("a\n");
}

#[test]
fn test_quiet_preserves_exit_status() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    cmd.arg("--quiet")
        .arg("--exit-status")
        .arg("-I")
        .arg("null")
        .arg("None")
        .assert()
        .code(4)
        .stdout("")
        .stderr("");
}

#[test]
fn test_quiet_conflicts_with_output_format_options() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd
        .arg("--quiet")
        .arg("--output-format")
        .arg("json")
        .arg("-I")
        .arg("null")
        .arg("1")
        .assert();
    let stderr = String::from_utf8(assert.get_output().stderr.clone()).unwrap();
    assert.failure();
    assert!(!stderr.is_empty(), "argument errors must remain visible");
}

#[test]
fn test_help_documents_quiet() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd.arg("--help").assert();
    let output = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    assert.success();
    assert!(output.contains("-q, --quiet"), "help was:\n{output}");
}

#[test]
fn test_parallel_batch_preserves_file_scoped_globals_with_compiled_workers() -> Result<(), Box<dyn std::error::Error>> {
    let files: Vec<PathBuf> = (0..11)
        .map(|i| create_file(&format!("test_parallel_compiled_worker_{i}.txt"), "input\n").1)
        .collect();
    let files_clone = files.clone();

    defer! {
        for file in &files_clone {
            if file.exists() {
                std::fs::remove_file(file).expect("Failed to delete temp file");
            }
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg("-P")
        .arg("0")
        .arg("-I")
        .arg("text")
        .arg("__FILE_NAME__")
        .args(&files)
        .assert()
        .success();
    let output = String::from_utf8(assert.get_output().stdout.clone())?;

    for file in &files {
        let name = file.file_name().and_then(|name| name.to_str()).unwrap();
        assert!(
            output.lines().any(|line| line == name),
            "missing {name:?} in {output:?}"
        );
    }

    Ok(())
}

#[rstest]
#[case::two_matches("# h1\n\n## h2a\n\n## h2b\n", ".h2", "2\n")]
#[case::no_matches("# h1\n\nbody\n", ".h2", "0\n")]
#[case::all_match("# h1\n\n# h2\n", ".h", "2\n")]
fn test_count_stdin(
    #[case] input: &str,
    #[case] query: &str,
    #[case] expected: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--unbuffered")
        .arg("--count")
        .arg(query)
        .write_stdin(input)
        .assert()
        .success()
        .stdout(expected.to_owned());
    Ok(())
}

#[test]
fn test_count_flag() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--unbuffered")
        .arg("--count")
        .arg(".h2")
        .write_stdin("# h1\n\n## h2\n\n## h2b\n")
        .assert()
        .success()
        .stdout("2\n");
    Ok(())
}

#[test]
fn test_count_multiple_files() -> Result<(), Box<dyn std::error::Error>> {
    let (_, file_a) = create_file("test_count_a.md", "# h1\n\n## h2\n\n## h2b\n");
    let (_, file_b) = create_file("test_count_b.md", "# h1\n\n## h2\n\n## h2b\n\n## h2c\n");
    let file_a_clone = file_a.clone();
    let file_b_clone = file_b.clone();

    defer! {
        if file_a_clone.exists() { std::fs::remove_file(&file_a_clone).ok(); }
        if file_b_clone.exists() { std::fs::remove_file(&file_b_clone).ok(); }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let output = cmd
        .arg("--unbuffered")
        .arg("--count")
        .arg(".h2")
        .arg(&file_a)
        .arg(&file_b)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let output_str = String::from_utf8(output)?;
    assert!(
        output_str.contains("test_count_a.md: 2"),
        "missing per-file count for a: {output_str}"
    );
    assert!(
        output_str.contains("test_count_b.md: 3"),
        "missing per-file count for b: {output_str}"
    );
    assert!(output_str.contains("total: 5"), "missing total: {output_str}");
    Ok(())
}

#[test]
fn test_count_update_error() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--count")
        .arg("--update")
        .arg(".h")
        .write_stdin("# title\n")
        .assert()
        .failure();
    Ok(())
}

#[test]
fn test_eval_all_aggregates_across_files() -> Result<(), Box<dyn std::error::Error>> {
    let (_, temp_file1) = create_file("test_eval_all_int1.md", "# File One\n\n## Sub A\n");
    let (_, temp_file2) = create_file("test_eval_all_int2.md", "# File Two\n\n## Sub B\n");
    let temp_file1_clone = temp_file1.clone();
    let temp_file2_clone = temp_file2.clone();

    defer! {
        if temp_file1_clone.exists() {
            std::fs::remove_file(&temp_file1_clone).ok();
        }
        if temp_file2_clone.exists() {
            std::fs::remove_file(&temp_file2_clone).ok();
        }
    }

    // Without --eval-all, aggregation with -A happens per file: two separate counts.
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg("-A")
        .arg(".h | len")
        .arg(temp_file1.to_string_lossy().to_string())
        .arg(temp_file2.to_string_lossy().to_string())
        .assert();
    assert.success().stdout("2\n2\n");

    // With --eval-all, both files' nodes are combined before -A's "nodes" runs.
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg("--eval-all")
        .arg("-A")
        .arg(".h | len")
        .arg(temp_file1.to_string_lossy().to_string())
        .arg(temp_file2.to_string_lossy().to_string())
        .assert();
    assert.success().stdout("4\n");

    Ok(())
}

#[test]
fn test_eval_all_conflicts_with_update() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--eval-all")
        .arg("--update")
        .arg("self")
        .write_stdin("# title\n")
        .assert()
        .failure();
    Ok(())
}

#[test]
fn test_diff_requires_update() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--diff")
        .arg("self")
        .write_stdin("# title\n")
        .assert()
        .failure();
}

#[test]
fn test_diff_conflicts_with_grep_format() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--update")
        .arg("--diff")
        .arg("-F")
        .arg("grep")
        .arg(".h")
        .write_stdin("# title\n")
        .assert()
        .failure();
}

#[test]
fn test_diff_no_changes_prints_nothing_and_exits_zero() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--unbuffered")
        .arg("--update")
        .arg("--diff")
        .arg("self")
        .write_stdin("# title\n")
        .assert()
        .success()
        .code(0)
        .stdout("");
    Ok(())
}

#[test]
fn test_diff_structural_lists_changed_blocks() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["--unbuffered", "-U", "--diff=structural", ".h2 | update(\"Setup\")"])
        .write_stdin("# Doc\n\n## Install\n\ntext\n")
        .assert()
        .code(1)
        .stdout("--- <stdin>\n- h2 [Doc]: ## Install\n+ h2 [Doc]: ## Setup\n");
}

#[test]
fn test_diff_structural_ignores_reformatting() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["--unbuffered", "-U", "--diff=structural", "self"])
        .write_stdin("# Doc\n\n|a|b|\n|---|---|\n|1|2|\n")
        .assert()
        .code(0)
        .stdout("");
}

#[test]
fn test_diff_structural_parses_mdx_for_mdx_input() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("example.mdx");
    std::fs::write(&file, "\\{1 + 1}\n").unwrap();
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args([
        "--unbuffered",
        "--update",
        "--diff=structural",
        "to_mdx(\"{1 + 1}\") | first()",
    ])
    .arg(&file)
    .assert()
    .code(1);
}

#[test]
fn test_diff_structural_parses_text_output_as_markdown_for_mdx_input() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("example.mdx");
    std::fs::write(&file, "# Literal \\{ brace\n").unwrap();
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .args(["--unbuffered", "--update", "--diff=structural", "-F", "text", "self"])
        .arg(&file)
        .assert()
        .code(1)
        .stderr("");
    let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains("- h1: # Literal { brace"), "{stdout}");
}

#[test]
fn test_diff_structural_raw_output_parses_mdx_expression() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("example.mdx");
    std::fs::write(&file, "\\{name}\n").unwrap();
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args([
        "--unbuffered",
        "-U",
        "--diff=structural",
        "-F",
        "raw",
        "to_mdx(\"{name}\") | first()",
    ])
    .arg(&file)
    .assert()
    .code(1);
}

#[test]
fn test_diff_structural_raw_output_falls_back_to_markdown_for_invalid_mdx() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("example.mdx");
    std::fs::write(&file, "# title\n").unwrap();
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .args([
            "--unbuffered",
            "-U",
            "--diff=structural",
            "-F",
            "raw",
            "\"<unclosed {\"",
        ])
        .arg(&file)
        .assert()
        .code(1)
        .stderr("");
    let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains("+ "), "{stdout}");
}

#[rstest]
#[case::changed(".h1 | upcase()", "# title\n", 1)]
#[case::unchanged("self", "# title\n", 0)]
fn test_diff_with_exit_status(#[case] query: &str, #[case] input: &str, #[case] expected_code: i32) {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["--unbuffered", "-e", "-U", "--diff", query])
        .write_stdin(input)
        .assert()
        .code(expected_code);
}

#[test]
fn test_diff_shows_changes_with_stdin_label() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg("--update")
        .arg("--diff")
        .arg(r#".h | select(contains("title")) | ltrimstr("titl")"#)
        .write_stdin("# title\n")
        .assert();
    let output = assert.failure().code(1).get_output().stdout.clone();
    let output = String::from_utf8(output)?;

    assert!(output.contains("--- <stdin>"), "missing old header: {output}");
    assert!(output.contains("+++ <stdin>"), "missing new header: {output}");
    assert!(output.contains("-# title"), "missing removed line: {output}");
    assert!(output.contains("+# e"), "missing added line: {output}");

    Ok(())
}

#[test]
fn test_diff_multiple_files_includes_path_headers() -> Result<(), Box<dyn std::error::Error>> {
    let (_, file1) = create_file("test_diff_multi1.md", "# title\n");
    let (_, file2) = create_file("test_diff_multi2.md", "# other\n");
    let (file1_clone, file2_clone) = (file1.clone(), file2.clone());

    defer! {
        std::fs::remove_file(&file1_clone).ok();
        std::fs::remove_file(&file2_clone).ok();
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg("--update")
        .arg("--diff")
        .arg(r#".h | select(contains("title")) | ltrimstr("titl")"#)
        .arg(&file1)
        .arg(&file2)
        .assert();
    let output = assert.failure().code(1).get_output().stdout.clone();
    let output = String::from_utf8(output)?;

    assert!(
        output.contains(&format!("--- {}", file1.display())),
        "missing file1 header: {output}"
    );
    assert!(
        !output.contains(&format!("--- {}", file2.display())),
        "unchanged file2 should not appear: {output}"
    );

    Ok(())
}

#[test]
fn test_in_place_requires_update() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("-i").arg("self").arg("unused.md").assert().failure();
}

#[test]
fn test_in_place_rewrites_changed_files_only() -> Result<(), Box<dyn std::error::Error>> {
    let (_, changed) = create_file("test_in_place_changed.md", "# title\n");
    let (_, unchanged) = create_file("test_in_place_unchanged.md", "# TITLE\n");
    let (changed_clone, unchanged_clone) = (changed.clone(), unchanged.clone());

    defer! {
        std::fs::remove_file(&changed_clone).ok();
        std::fs::remove_file(&unchanged_clone).ok();
    }
    let unchanged_mtime = std::fs::metadata(&unchanged)?.modified()?;

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["-U", "-i", ".h | upcase()"])
        .arg(&changed)
        .arg(&unchanged)
        .assert()
        .success()
        .stdout("");

    assert_eq!(std::fs::read_to_string(&changed)?, "# TITLE\n");
    assert_eq!(std::fs::metadata(&unchanged)?.modified()?, unchanged_mtime);

    Ok(())
}

#[rstest]
#[case::crlf(
    "# title\r\n\r\ntext\r\nmore\r\n\r\n- a\r\n- b\r\n",
    "# TITLE\r\n\r\ntext\r\nmore\r\n\r\n- a\r\n- b\r\n"
)]
#[case::crlf_no_final_newline("# title\r\n\r\ntext", "# TITLE\r\n\r\ntext\r\n")]
#[case::lf("# title\n\ntext\n", "# TITLE\n\ntext\n")]
fn test_in_place_keeps_line_ending(
    #[case] input: &str,
    #[case] expected: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let (_, file) = create_file(
        &format!("test_in_place_eol_{}.md", input.len() * 31 + expected.len()),
        input,
    );
    let file_clone = file.clone();
    defer! {
        std::fs::remove_file(&file_clone).ok();
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["-U", "-i", ".h | upcase()"]).arg(&file).assert().success();

    assert_eq!(std::fs::read(&file)?, expected.as_bytes());

    Ok(())
}

#[rstest]
#[case::update(
    &["--section", "Install", ".code | update(\"first\\nsecond\")"],
    "# a\r\n\r\n## Install\r\n\r\n```sh\r\nold\r\n```\r\n\r\n## Usage\r\n",
    "# a\r\n\r\n## Install\r\n\r\n```sh\r\nfirst\r\nsecond\r\n```\r\n\r\n## Usage\r\n"
)]
#[case::set_attr_same_line_count(
    &[".code | set_attr(\"value\", \"new1\\nnew2\")"],
    "```sh\r\nold1\r\nold2\r\n```\r\n",
    "```sh\r\nnew1\r\nnew2\r\n```\r\n"
)]
#[case::untouched_mixed_endings(
    &[".h | upcase()"],
    "# title\r\n\r\n```sh\r\nfirst\nsecond\r\n```\r\n",
    "# TITLE\r\n\r\n```sh\r\nfirst\r\nsecond\r\n```\r\n"
)]
fn test_in_place_writes_crlf_in_code(
    #[case] args: &[&str],
    #[case] input: &str,
    #[case] expected: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let (_, file) = create_file(&format!("test_in_place_crlf_code_{}.md", input.len()), input);
    let file_clone = file.clone();
    defer! {
        std::fs::remove_file(&file_clone).ok();
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["-U", "-i"]).args(args).arg(&file).assert().success();

    assert_eq!(std::fs::read(&file)?, expected.as_bytes());

    Ok(())
}

#[rstest]
#[case::stdout(&["-U", ".h | upcase()"], "# title\r\n\r\ntext\r\n", "# TITLE\r\n\r\ntext\r\n")]
#[case::section(
    &["-U", "--section", "Install", ".h | upcase()"],
    "# a\r\n\r\n## Install\r\n\r\nRun.\r\n\r\n## Usage\r\n\r\nGo.\r\n",
    "# a\r\n\r\n## INSTALL\r\n\r\nRun.\r\n\r\n## Usage\r\n\r\nGo.\r\n"
)]
#[case::list_and_code(
    &["-U", ".h | upcase()"],
    "# a\r\n\r\n- x\r\n\r\n  ```\r\n  y\r\n  ```\r\n\r\n> q\r\n",
    "# A\r\n\r\n- x\r\n\r\n  ```\r\n  y\r\n  ```\r\n\r\n> q\r\n"
)]
#[case::utf8_bom(&["-U", ".h | upcase()"], "\u{feff}# a\r\n\r\nb\r\n", "# A\r\n\r\nb\r\n")]
fn test_update_to_stdout_keeps_line_ending(
    #[case] args: &[&str],
    #[case] input: &str,
    #[case] expected: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let (_, file) = create_file(
        &format!("test_update_stdout_eol_{}.md", input.len() * 31 + args.len()),
        input,
    );
    let file_clone = file.clone();
    defer! {
        std::fs::remove_file(&file_clone).ok();
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(args)
        .arg(&file)
        .assert()
        .success()
        .stdout(expected.to_string());

    Ok(())
}

#[test]
fn test_in_place_keeps_each_files_line_ending() -> Result<(), Box<dyn std::error::Error>> {
    let (_, crlf) = create_file("test_in_place_each_crlf.md", "# a\r\n\r\nb\r\n");
    let (_, lf) = create_file("test_in_place_each_lf.md", "# a\n\nb\n");
    let (crlf_clone, lf_clone) = (crlf.clone(), lf.clone());
    defer! {
        std::fs::remove_file(&crlf_clone).ok();
        std::fs::remove_file(&lf_clone).ok();
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["-U", "-i", ".h | upcase()"])
        .arg(&crlf)
        .arg(&lf)
        .assert()
        .success();

    assert_eq!(std::fs::read(&crlf)?, b"# A\r\n\r\nb\r\n");
    assert_eq!(std::fs::read(&lf)?, b"# A\n\nb\n");

    Ok(())
}

#[test]
fn test_in_place_backup() -> Result<(), Box<dyn std::error::Error>> {
    let (_, file) = create_file("test_in_place_backup.md", "# title\n");
    let backup = file.with_file_name("test_in_place_backup.md.bak");
    let (file_clone, backup_clone) = (file.clone(), backup.clone());

    defer! {
        std::fs::remove_file(&file_clone).ok();
        std::fs::remove_file(&backup_clone).ok();
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["-U", "-i", "--backup=.bak", ".h | upcase()"])
        .arg(&file)
        .assert()
        .success();

    assert_eq!(std::fs::read_to_string(&file)?, "# TITLE\n");
    assert_eq!(std::fs::read_to_string(&backup)?, "# title\n");

    Ok(())
}

#[test]
fn test_in_place_backup_requires_write_permission() -> Result<(), Box<dyn std::error::Error>> {
    let (_, file) = create_file("test_in_place_backup_perm.md", "# title\n");
    let backup = file.with_file_name("test_in_place_backup_perm.md.bak");
    let (file_clone, backup_clone) = (file.clone(), backup.clone());

    defer! {
        std::fs::remove_file(&file_clone).ok();
        std::fs::remove_file(&backup_clone).ok();
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg(format!("--allow-write={}", file.display()))
        .args(["-U", "-i", "--backup=.bak", ".h | upcase()"])
        .arg(&file)
        .assert()
        .failure();

    assert_eq!(std::fs::read_to_string(&file)?, "# title\n");
    assert!(!backup.exists());

    Ok(())
}

#[test]
fn test_in_place_backup_rejects_overlap_with_another_input() -> Result<(), Box<dyn std::error::Error>> {
    let (_, first) = create_file("test_in_place_overlap.md", "# A\n");
    let (_, second) = create_file("test_in_place_overlap.md.md", "# B\n");
    let (first_clone, second_clone) = (first.clone(), second.clone());

    defer! {
        std::fs::remove_file(&first_clone).ok();
        std::fs::remove_file(&second_clone).ok();
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["-U", "-i", "--backup=.md", ".h | upcase()"])
        .arg(&first)
        .arg(&second)
        .assert()
        .failure();

    assert_eq!(std::fs::read_to_string(&first)?, "# A\n");
    assert_eq!(std::fs::read_to_string(&second)?, "# B\n");

    Ok(())
}

#[test]
fn test_in_place_backup_rejects_overlap_regardless_of_input_order() -> Result<(), Box<dyn std::error::Error>> {
    let (_, first) = create_file("test_in_place_overlap_rev.md", "# A\n");
    let (_, second) = create_file("test_in_place_overlap_rev.md.md", "# B\n");
    let (first_clone, second_clone) = (first.clone(), second.clone());

    defer! {
        std::fs::remove_file(&first_clone).ok();
        std::fs::remove_file(&second_clone).ok();
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["-U", "-i", "--backup=.md", ".h | upcase()"])
        .arg(&second)
        .arg(&first)
        .assert()
        .failure();

    assert_eq!(std::fs::read_to_string(&first)?, "# A\n");
    assert_eq!(std::fs::read_to_string(&second)?, "# B\n");
    assert!(!first.with_file_name("test_in_place_overlap_rev.md.md.md").exists());

    Ok(())
}

#[test]
fn test_in_place_backup_allows_distinct_inputs() -> Result<(), Box<dyn std::error::Error>> {
    let (_, first) = create_file("test_in_place_distinct_a.md", "# a\n");
    let (_, second) = create_file("test_in_place_distinct_b.md", "# b\n");
    let backups = [
        first.with_file_name("test_in_place_distinct_a.md.bak"),
        second.with_file_name("test_in_place_distinct_b.md.bak"),
    ];
    let (first_clone, second_clone, backups_clone) = (first.clone(), second.clone(), backups.clone());

    defer! {
        std::fs::remove_file(&first_clone).ok();
        std::fs::remove_file(&second_clone).ok();
        for b in &backups_clone {
            std::fs::remove_file(b).ok();
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["-U", "-i", "--backup=.bak", ".h | upcase()"])
        .arg(&first)
        .arg(&second)
        .assert()
        .success();

    assert_eq!(std::fs::read_to_string(&first)?, "# A\n");
    assert_eq!(std::fs::read_to_string(&second)?, "# B\n");
    assert_eq!(std::fs::read_to_string(&backups[0])?, "# a\n");
    assert_eq!(std::fs::read_to_string(&backups[1])?, "# b\n");

    Ok(())
}

#[cfg(unix)]
#[test]
fn test_in_place_backup_rejects_symlink_alias_of_another_input() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join("test_in_place_backup_alias");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let dir_clone = dir.clone();

    defer! {
        std::fs::remove_dir_all(&dir_clone).ok();
    }
    std::fs::write(dir.join("a.md"), "# A\n")?;
    std::fs::write(dir.join("b.md"), "# B\n")?;
    // a.md's backup destination is a symlink to the other input b.md.
    std::os::unix::fs::symlink("b.md", dir.join("a.md.bak"))?;

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["-U", "-i", "--backup=.bak", ".h | upcase()"])
        .arg(dir.join("a.md"))
        .arg(dir.join("b.md"))
        .assert()
        .failure();

    assert_eq!(std::fs::read_to_string(dir.join("a.md"))?, "# A\n");
    assert_eq!(std::fs::read_to_string(dir.join("b.md"))?, "# B\n");

    Ok(())
}

#[cfg(unix)]
#[test]
fn test_in_place_backup_rejects_overlap_through_symlinked_directory() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join("test_in_place_backup_dir_alias");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("real"))?;
    std::os::unix::fs::symlink("real", dir.join("link"))?;
    let dir_clone = dir.clone();

    defer! {
        std::fs::remove_dir_all(&dir_clone).ok();
    }
    std::fs::write(dir.join("real/a.md"), "# A\n")?;
    std::fs::write(dir.join("real/a.md.md"), "# B\n")?;

    // The second input is reached through a directory alias.
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["-U", "-i", "--backup=.md", ".h | upcase()"])
        .arg(dir.join("real/a.md"))
        .arg(dir.join("link/a.md.md"))
        .assert()
        .failure();

    assert_eq!(std::fs::read_to_string(dir.join("real/a.md"))?, "# A\n");
    assert_eq!(std::fs::read_to_string(dir.join("real/a.md.md"))?, "# B\n");

    Ok(())
}

#[cfg(unix)]
#[test]
fn test_in_place_backup_is_named_after_symlink_input() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join("test_in_place_backup_symlink");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("docs"))?;
    std::fs::create_dir_all(dir.join("shared"))?;
    let dir_clone = dir.clone();

    defer! {
        std::fs::remove_dir_all(&dir_clone).ok();
    }
    std::fs::write(dir.join("shared/intro.md"), "# title\n")?;
    std::os::unix::fs::symlink("../shared/intro.md", dir.join("docs/intro.md"))?;

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["-U", "-i", "--backup=.bak", ".h | upcase()"])
        .arg(dir.join("docs/intro.md"))
        .assert()
        .success();

    assert_eq!(std::fs::read_to_string(dir.join("shared/intro.md"))?, "# TITLE\n");
    assert_eq!(std::fs::read_to_string(dir.join("docs/intro.md.bak"))?, "# title\n");
    assert!(!dir.join("shared/intro.md.bak").exists());

    Ok(())
}

#[test]
fn test_in_place_with_diff_only_previews() -> Result<(), Box<dyn std::error::Error>> {
    let (_, file) = create_file("test_in_place_diff.md", "# title\n");
    let file_clone = file.clone();

    defer! {
        std::fs::remove_file(&file_clone).ok();
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let output = cmd
        .args(["--unbuffered", "-U", "-i", "--diff", ".h | upcase()"])
        .arg(&file)
        .assert()
        .failure()
        .code(1)
        .get_output()
        .stdout
        .clone();

    assert!(String::from_utf8(output)?.contains("+# TITLE"));
    assert_eq!(std::fs::read_to_string(&file)?, "# title\n");

    Ok(())
}

#[rstest]
#[case::stdin(&["-U", "-i", "self"][..])]
#[case::output_file(&["-U", "-i", "-o", "out.md", "self", "unused.md"][..])]
#[case::json_format(&["-U", "-i", "-F", "json", "self", "unused.md"][..])]
#[case::empty_backup(&["-U", "-i", "--backup=", "self", "unused.md"][..])]
#[case::backup_with_separator(&["-U", "-i", "--backup=/x", "self", "unused.md"][..])]
fn test_in_place_rejects_invalid_options(#[case] args: &[&str]) {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(args).write_stdin("# title\n").assert().failure();
}

/// `{file}` in a flag is replaced by the path of the file being edited.
#[rstest]
#[case::sandbox_without_write("sandbox_strict", &["--sandbox", "strict"][..], false)]
#[case::allow_write_elsewhere("allow_elsewhere", &["--allow-write=/nonexistent/other.md"][..], false)]
#[case::sandbox_allow_write_target("sandbox_target", &["--sandbox", "strict", "--allow-write={file}"][..], true)]
#[case::allow_write_target("allow_target", &["--allow-write={file}"][..], true)]
#[case::no_permission_flags("no_flags", &[][..], true)]
fn test_in_place_write_permission(#[case] name: &str, #[case] flags: &[&str], #[case] succeeds: bool) {
    let (_, file) = create_file(&format!("test_in_place_perm_{name}.md"), "# title\n");
    let file_clone = file.clone();

    defer! {
        std::fs::remove_file(&file_clone).ok();
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    for flag in flags {
        cmd.arg(flag.replace("{file}", &file.to_string_lossy()));
    }
    let assert = cmd.args(["-U", "-i", ".h | upcase()"]).arg(&file).assert();

    if succeeds {
        assert.success();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "# TITLE\n");
    } else {
        assert.failure();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "# title\n");
    }
}

#[test]
fn test_in_place_rejects_same_file_twice() -> Result<(), Box<dyn std::error::Error>> {
    let (_, file) = create_file("test_in_place_twice.md", "# title\n");
    let file_clone = file.clone();

    defer! {
        std::fs::remove_file(&file_clone).ok();
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["-U", "-i", ".h | upcase()"])
        .arg(&file)
        .arg(&file)
        .assert()
        .failure();

    assert_eq!(std::fs::read_to_string(&file)?, "# title\n");

    Ok(())
}

#[cfg(unix)]
#[test]
fn test_in_place_keeps_mode_and_follows_symlink() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let (_, target) = create_file("test_in_place_link_target.md", "# title\n");
    let link = target.with_file_name("test_in_place_link.md");
    std::fs::remove_file(&link).ok();
    symlink(&target, &link)?;
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640))?;
    let (target_clone, link_clone) = (target.clone(), link.clone());

    defer! {
        std::fs::remove_file(&link_clone).ok();
        std::fs::remove_file(&target_clone).ok();
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["-U", "-i", ".h | upcase()"]).arg(&link).assert().success();

    assert!(std::fs::symlink_metadata(&link)?.file_type().is_symlink());
    assert_eq!(std::fs::read_to_string(&target)?, "# TITLE\n");
    assert_eq!(std::fs::metadata(&target)?.permissions().mode() & 0o777, 0o640);

    Ok(())
}

#[test]
fn test_diff_original_file_unchanged_on_query_error() -> Result<(), Box<dyn std::error::Error>> {
    let original_content = "# title\n";
    let (_, file) = create_file("test_diff_error_unchanged.md", original_content);
    let file_clone = file.clone();

    defer! {
        std::fs::remove_file(&file_clone).ok();
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--update")
        .arg("--diff")
        .arg("this_function_does_not_exist()")
        .arg(&file)
        .assert()
        .failure();

    assert_eq!(std::fs::read_to_string(&file)?, original_content);

    Ok(())
}

#[test]
fn test_diff_trailing_newline_only() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg("--update")
        .arg("--diff")
        .arg("self")
        .write_stdin("# title")
        .assert();
    let output = assert.failure().code(1).get_output().stdout.clone();
    let output = String::from_utf8(output)?;

    assert!(
        output.contains("\\ No newline at end of file"),
        "expected a trailing-newline-only diff: {output}"
    );

    Ok(())
}

#[test]
fn test_diff_no_color_env_disables_ansi_codes() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg("--update")
        .arg("--diff")
        .arg("-C")
        .arg(r#".h | select(contains("title")) | ltrimstr("titl")"#)
        .env("NO_COLOR", "1")
        .write_stdin("# title\n")
        .assert();
    let output = assert.failure().code(1).get_output().stdout.clone();
    let output = String::from_utf8(output)?;

    assert!(!output.contains('\u{1b}'), "expected no ANSI escapes: {output:?}");

    Ok(())
}

#[test]
fn test_diff_color_output_adds_ansi_codes() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .arg("--unbuffered")
        .arg("--update")
        .arg("--diff")
        .arg("-C")
        .arg(r#".h | select(contains("title")) | ltrimstr("titl")"#)
        .env_remove("NO_COLOR")
        .write_stdin("# title\n\nBody text.\n")
        .assert();
    let output = assert.failure().code(1).get_output().stdout.clone();
    let output = String::from_utf8(output)?;

    assert!(output.contains('\u{1b}'), "expected ANSI escapes: {output:?}");
    // Regression: -C must not bake ANSI into the text being diffed, or the unchanged line would spuriously differ too.
    assert!(
        output.contains("\n Body text.\n"),
        "expected the unchanged line to remain a plain context line: {output:?}"
    );
    assert!(
        !output.contains("-Body text.") && !output.contains("+Body text."),
        "unchanged line must not appear as a diff line: {output:?}"
    );

    Ok(())
}

#[rstest]
#[case::bash("bash", "_mq()")]
#[case::elvish("elvish", "edit:completion:arg-completer[mq]")]
#[case::fish("fish", "complete -c mq")]
#[case::nushell("nushell", "export extern mq")]
#[case::powershell("powershell", "Register-ArgumentCompleter")]
#[case::zsh("zsh", "#compdef mq")]
fn test_completion(#[case] shell: &str, #[case] expected_substring: &str) -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    let assert = cmd.arg("completion").arg(shell).assert();
    let output = assert.success().code(0).get_output().stdout.clone();
    let output = String::from_utf8(output)?;

    assert!(
        output.contains(expected_substring),
        "expected completion script for {shell} to contain {expected_substring:?}, got:\n{output}"
    );

    Ok(())
}

#[test]
fn test_csv_delimiter_rejected_for_non_tabular_format() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    cmd.arg("-I")
        .arg("json")
        .arg("--csv-delimiter")
        .arg(";")
        .arg("self")
        .write_stdin(r#"{"a": 1}"#)
        .assert()
        .failure();
}

#[test]
fn test_no_header_rejected_for_non_tabular_format() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    cmd.arg("-I")
        .arg("json")
        .arg("--no-header")
        .arg("self")
        .write_stdin(r#"{"a": 1}"#)
        .assert()
        .failure();
}

#[test]
fn test_csv_delimiter_allowed_for_tsv() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    cmd.arg("-I")
        .arg("tsv")
        .arg("--csv-delimiter")
        .arg(";")
        .arg("self")
        .write_stdin("a\tb\n1\t2")
        .assert()
        .success();
}

#[test]
fn test_gzip_csv_auto_detected_by_extension() {
    let (_, file_path) = create_gzip_file("gzip_auto_detect.csv.gz", "name,age\nAlice,30\n");
    let file_path_clone = file_path.clone();
    defer! {
        if file_path_clone.exists() {
            std::fs::remove_file(&file_path_clone).ok();
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let result = cmd.arg("-F").arg("json").arg("self").arg(&file_path).assert().success();

    let stdout = String::from_utf8_lossy(&result.get_output().stdout);
    assert!(stdout.contains("Alice"));
    assert!(stdout.contains("name"));
}

#[test]
fn test_utf16_bom_file_is_decoded() {
    let path = std::env::temp_dir().join("utf16_bom_input.md");
    let bytes: Vec<u8> = [0xFF, 0xFE]
        .into_iter()
        .chain("# あ\n".encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    std::fs::write(&path, bytes).expect("Failed to write temp file");
    defer! { std::fs::remove_file(&path).ok(); }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg(".h1").arg(&path).assert().success().stdout("# あ\n");
}

#[test]
fn test_utf16_bom_stdin_is_decoded() {
    let bytes: Vec<u8> = [0xFE, 0xFF]
        .into_iter()
        .chain("# あ\n".encode_utf16().flat_map(u16::to_be_bytes))
        .collect();

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg(".h1").write_stdin(bytes).assert().success().stdout("# あ\n");
}

#[rstest]
#[case::le(&[0xFF, 0xFE], u16::to_le_bytes)]
#[case::be(&[0xFE, 0xFF], u16::to_be_bytes)]
fn test_stream_utf16_bom_is_decoded(#[case] bom: &[u8], #[case] to_bytes: fn(u16) -> [u8; 2]) {
    let bytes: Vec<u8> = bom
        .iter()
        .copied()
        .chain("# あ\r\ntext\n# い\n".encode_utf16().flat_map(to_bytes))
        .collect();
    let path = std::env::temp_dir().join(format!("stream_utf16_bom_{}.md", bom[0]));
    std::fs::write(&path, &bytes).expect("Failed to write temp file");
    defer! { std::fs::remove_file(&path).ok(); }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["--stream", ".h1"])
        .arg(&path)
        .assert()
        .success()
        .stdout("# あ\n# い\n");

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["--stream", ".h1"])
        .write_stdin(bytes)
        .assert()
        .success()
        .stdout("# あ\n# い\n");
}

#[rstest]
#[case::link("link", "[a]\n\n# h\n\n[a]: /u\n", "[a]\n")]
#[case::quoted("link_quoted", "[a]\n\n# h\n\n> [a]: /u\n", "[a]\n")]
#[case::multiline_label("link_multiline", "[a b]\n\n# h\n\n[a\nb]: /u\n", "[a b]\n")]
fn test_stream_resolves_later_definitions(#[case] name: &str, #[case] input: &str, #[case] expected: &str) {
    let path = std::env::temp_dir().join(format!("stream_later_definition_{name}.md"));
    std::fs::write(&path, input).expect("Failed to write temp file");
    defer! { std::fs::remove_file(&path).ok(); }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["--stream", ".link_ref"])
        .arg(&path)
        .assert()
        .success()
        .stdout(expected.to_string());
}

#[test]
fn test_stream_utf8_bom_is_removed() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["--stream", "-I", "text", "starts_with(\"# \")"])
        .write_stdin(b"\xEF\xBB\xBF# a\nb\n".to_vec())
        .assert()
        .success()
        .stdout("true\nfalse\n");
}

#[test]
fn test_stream_utf32_bom_is_rejected() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let result = cmd
        .args(["--stream", ".h1"])
        .write_stdin(vec![0x00, 0x00, 0xFE, 0xFF, 0x00, 0x00, 0x00, 0x23])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&result.get_output().stderr).contains("UTF-32"));
}

#[test]
fn test_non_utf8_input_reports_encoding_hint() {
    let path = std::env::temp_dir().join("non_utf8_input.md");
    std::fs::write(&path, b"# a\x83\x41\n").expect("Failed to write temp file");
    defer! { std::fs::remove_file(&path).ok(); }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let result = cmd.arg(".h1").arg(&path).assert().failure().code(2);
    let stderr = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(stderr.contains("not valid UTF-8"));
    assert!(stderr.contains("Re-save the input as UTF-8"));
}

#[test]
fn test_gzip_with_explicit_input_format() {
    let (_, file_path) = create_gzip_file("gzip_explicit_format.gz", r#"{"key": "value"}"#);
    let file_path_clone = file_path.clone();
    defer! {
        if file_path_clone.exists() {
            std::fs::remove_file(&file_path_clone).ok();
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let result = cmd
        .arg("-I")
        .arg("json")
        .arg("-F")
        .arg("json")
        .arg("self")
        .arg(&file_path)
        .assert()
        .success();

    let stdout = String::from_utf8_lossy(&result.get_output().stdout);
    assert!(stdout.contains("value"));
}

#[test]
fn test_output_format_auto_detected_from_output_file_extension() {
    let (_, output_file) = create_file("cli_auto_output.json", "");
    let output_file_clone = output_file.clone();
    defer! {
        if output_file_clone.exists() {
            std::fs::remove_file(&output_file_clone).ok();
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("-o")
        .arg(&output_file)
        .arg("self")
        .write_stdin("# hello")
        .assert()
        .success();

    let content = std::fs::read_to_string(&output_file).expect("Failed to read output");
    let parsed: serde_json::Value = serde_json::from_str(&content).expect("Output should be valid JSON");
    assert_eq!(parsed[0]["type"], "Heading");
}

#[test]
fn test_atomic_output_requires_output_file() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--atomic-output")
        .arg("always")
        .arg("self")
        .write_stdin("# hello")
        .assert()
        .failure();
}

#[rstest]
#[case::auto("auto")]
#[case::always("always")]
#[case::never("never")]
fn test_atomic_output_modes_overwrite_existing_file(#[case] mode: &str) {
    let (_, output_file) = create_file(&format!("cli_atomic_output_{mode}.md"), "old content");
    let output_file_clone = output_file.clone();
    defer! {
        if output_file_clone.exists() {
            std::fs::remove_file(&output_file_clone).ok();
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--atomic-output")
        .arg(mode)
        .arg("-o")
        .arg(&output_file)
        .arg("self")
        .write_stdin("# hello")
        .assert()
        .success();

    let content = std::fs::read_to_string(&output_file).expect("Failed to read output");
    assert!(content.contains("hello"));

    // Scope the check to this target's own temp file; the OS temp dir is shared.
    let target_name = output_file.file_name().unwrap().to_string_lossy().into_owned();
    let dir = output_file.parent().unwrap();
    let stray_temp_files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.contains("mq-tmp") && name.contains(&target_name)
        })
        .collect();
    assert!(
        stray_temp_files.is_empty(),
        "expected no leftover temp files, found {stray_temp_files:?}"
    );
}

#[test]
#[cfg(unix)]
fn test_atomic_output_preserves_existing_file_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let (_, output_file) = create_file("cli_atomic_output_perms.md", "old content");
    let output_file_clone = output_file.clone();
    defer! {
        if output_file_clone.exists() {
            std::fs::remove_file(&output_file_clone).ok();
        }
    }
    std::fs::set_permissions(&output_file, std::fs::Permissions::from_mode(0o640)).expect("failed to set permissions");

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("-o")
        .arg(&output_file)
        .arg("self")
        .write_stdin("# hello")
        .assert()
        .success();

    let mode = std::fs::metadata(&output_file).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o640,
        "atomic write should preserve the target's existing permissions"
    );
}

#[test]
#[cfg(unix)]
fn test_atomic_output_failure_leaves_existing_file_untouched() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("mq-atomic-output-failure-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("failed to create test directory");
    defer! {
        // Restore write access before cleanup, or remove_dir_all fails.
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755));
        let _ = std::fs::remove_dir_all(&dir);
    }

    let output_file = dir.join("out.md");
    std::fs::write(&output_file, "ORIGINAL").expect("failed to write original file");

    // Read-only dir: the temp file can't be created, so the write must fail.
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).expect("failed to set permissions");

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--atomic-output")
        .arg("always")
        .arg("-o")
        .arg(&output_file)
        .arg("self")
        .write_stdin("# hello")
        .assert()
        .failure();

    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("failed to restore permissions");
    let content = std::fs::read_to_string(&output_file).expect("Failed to read output");
    assert_eq!(
        content, "ORIGINAL",
        "a failed atomic write must not modify the existing file"
    );
}

#[test]
fn test_no_clobber_requires_output_file() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--no-clobber")
        .arg("self")
        .write_stdin("# hello")
        .assert()
        .failure();
}

#[test]
fn test_append_requires_output_file() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--append")
        .arg("self")
        .write_stdin("# hello")
        .assert()
        .failure();
}

#[test]
fn test_no_clobber_and_append_conflict() {
    let (_, output_file) = create_file("cli_no_clobber_append_conflict.md", "");
    let output_file_clone = output_file.clone();
    defer! {
        if output_file_clone.exists() {
            std::fs::remove_file(&output_file_clone).ok();
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--no-clobber")
        .arg("--append")
        .arg("-o")
        .arg(&output_file)
        .arg("self")
        .write_stdin("# hello")
        .assert()
        .failure();
}

#[rstest]
#[case::auto("auto")]
#[case::always("always")]
#[case::never("never")]
fn test_no_clobber_rejects_an_existing_output_file(#[case] mode: &str) {
    let (_, output_file) = create_file(&format!("cli_no_clobber_exists_{mode}.md"), "original content");
    let output_file_clone = output_file.clone();
    defer! {
        if output_file_clone.exists() {
            std::fs::remove_file(&output_file_clone).ok();
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--atomic-output")
        .arg(mode)
        .arg("--no-clobber")
        .arg("-o")
        .arg(&output_file)
        .arg("self")
        .write_stdin("# hello")
        .assert()
        .failure();

    let content = std::fs::read_to_string(&output_file).expect("Failed to read output");
    assert_eq!(
        content, "original content",
        "--no-clobber must not touch an existing file"
    );
}

#[test]
fn test_no_clobber_writes_when_output_file_is_missing() {
    let output_file = std::env::temp_dir().join("cli_no_clobber_missing.md");
    let _ = std::fs::remove_file(&output_file);
    let output_file_clone = output_file.clone();
    defer! {
        if output_file_clone.exists() {
            std::fs::remove_file(&output_file_clone).ok();
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--no-clobber")
        .arg("-o")
        .arg(&output_file)
        .arg("self")
        .write_stdin("# hello")
        .assert()
        .success();

    let content = std::fs::read_to_string(&output_file).expect("Failed to read output");
    assert!(content.contains("hello"));
}

#[rstest]
#[case::auto("auto")]
#[case::always("always")]
#[case::never("never")]
fn test_append_adds_after_existing_output_content(#[case] mode: &str) {
    let (_, output_file) = create_file(&format!("cli_append_existing_{mode}.md"), "# existing\n");
    let output_file_clone = output_file.clone();
    defer! {
        if output_file_clone.exists() {
            std::fs::remove_file(&output_file_clone).ok();
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--atomic-output")
        .arg(mode)
        .arg("--append")
        .arg("-F")
        .arg("text")
        .arg("-o")
        .arg(&output_file)
        .arg("self")
        .write_stdin("appended")
        .assert()
        .success();

    let content = std::fs::read_to_string(&output_file).expect("Failed to read output");
    assert_eq!(content, "# existing\nappended\n");
}

#[test]
fn test_append_creates_output_file_when_missing() {
    let output_file = std::env::temp_dir().join("cli_append_missing.md");
    let _ = std::fs::remove_file(&output_file);
    let output_file_clone = output_file.clone();
    defer! {
        if output_file_clone.exists() {
            std::fs::remove_file(&output_file_clone).ok();
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--append")
        .arg("-F")
        .arg("text")
        .arg("-o")
        .arg(&output_file)
        .arg("self")
        .write_stdin("first")
        .assert()
        .success();

    let content = std::fs::read_to_string(&output_file).expect("Failed to read output");
    assert_eq!(content, "first\n");
}

#[test]
fn test_append_keeps_multiple_input_files_in_order() {
    let (_, file_a) = create_file("cli_append_order_a.md", "alpha");
    let (_, file_b) = create_file("cli_append_order_b.md", "beta");
    let output_file = std::env::temp_dir().join("cli_append_order_out.md");
    let _ = std::fs::remove_file(&output_file);
    let file_a_clone = file_a.clone();
    let file_b_clone = file_b.clone();
    let output_file_clone = output_file.clone();
    defer! {
        if file_a_clone.exists() { std::fs::remove_file(&file_a_clone).ok(); }
        if file_b_clone.exists() { std::fs::remove_file(&file_b_clone).ok(); }
        if output_file_clone.exists() { std::fs::remove_file(&output_file_clone).ok(); }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("--append")
        .arg("-F")
        .arg("text")
        .arg("-o")
        .arg(&output_file)
        .arg("self")
        .arg(&file_a)
        .arg(&file_b)
        .assert()
        .success();

    let content = std::fs::read_to_string(&output_file).expect("Failed to read output");
    assert_eq!(content, "alpha\nbeta\n");
}

#[test]
fn test_format_flag_sets_input_and_output() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let result = cmd
        .arg("-T")
        .arg("json")
        .arg("self")
        .write_stdin(r#"{"key": "value"}"#)
        .assert()
        .success();

    let stdout = String::from_utf8_lossy(&result.get_output().stdout);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("stdout should be valid JSON");
    assert_eq!(parsed["key"], "value");
}

#[test]
fn test_format_flag_overridden_by_explicit_output_format() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let result = cmd
        .arg("--format")
        .arg("json")
        .arg("-F")
        .arg("yaml")
        .arg("self")
        .write_stdin(r#"{"key": "value"}"#)
        .assert()
        .success();

    let stdout = String::from_utf8_lossy(&result.get_output().stdout);
    assert!(serde_json::from_str::<serde_json::Value>(&stdout).is_err());
    assert!(stdout.contains("key: value"));
}

#[test]
fn test_format_flag_rejects_output_only_value() {
    let mut cmd = cargo::cargo_bin_cmd!("mq");

    cmd.arg("-T")
        .arg("table")
        .arg("self")
        .write_stdin("# hello")
        .assert()
        .failure();
}

#[test]
fn test_gzip_invalid_content_fails_cleanly() {
    let (_, file_path) = create_file("gzip_invalid.csv.gz", "not actually gzip data");
    let file_path_clone = file_path.clone();
    defer! {
        if file_path_clone.exists() {
            std::fs::remove_file(&file_path_clone).ok();
        }
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.arg("self").arg(&file_path).assert().failure();
}

/// Runs mq beside a few JSON files, with `{"a": }` on stdin, and returns stderr of the failed run.
fn json_input_error(args: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (name, content) in [
        ("good.json", "{\"a\": 1}"),
        ("bad.json", "{\"a\": }"),
        ("bad_lines.json", "{\n  \"a\": ]\n}\n"),
        ("values.txt", "{\"a\": 1}\n{\"a\": }\n"),
    ] {
        std::fs::write(dir.path().join(name), content).unwrap();
    }
    let assert = cargo::cargo_bin_cmd!("mq")
        .current_dir(dir.path())
        .args(args)
        .write_stdin("{\"a\": }")
        .assert()
        .code(5);
    String::from_utf8(assert.get_output().stderr.clone()).unwrap()
}

#[rstest]
#[case::file(&["-I", "json", ".", "bad.json"], "bad.json:1:7: invalid JSON: expected value")]
#[case::extension(&[".", "good.json", "bad_lines.json"], "bad_lines.json:2:8: invalid JSON: expected value")]
#[case::stdin(&["-I", "json", "."], "<stdin>:1:7: invalid JSON: expected value")]
#[case::count(&["--count", ".", "bad.json"], "bad.json:1:7: invalid JSON: expected value")]
#[case::eval_all(&["--eval-all", ".", "good.json", "bad.json"], "bad.json:1:7: invalid JSON: expected value")]
#[case::eval_all_first(&["--eval-all", ".", "bad.json", "good.json"], "bad.json:1:7: invalid JSON: expected value")]
#[case::stream(&["--stream", "-I", "json", ".", "values.txt"], "values.txt:2:7: invalid JSON: expected value")]
fn test_invalid_json_input_names_the_input(#[case] args: &[&str], #[case] expected: &str) {
    let stderr = json_input_error(args);

    assert!(stderr.contains(expected), "{stderr}");
    assert!(!stderr.contains("json.mq"), "{stderr}");
}

#[rstest]
#[case::query(&["error(\"boom\")", "good.json"], "boom")]
#[case::query_before_invalid_input(&["--eval-all", "error(\"boom\")", "good.json", "bad.json"], "boom")]
#[case::parse_in_query(&["import \"json\" | json::json_parse(\"{\")", "good.json"], "Failed to parse JSON")]
#[case::parse_in_query_before_invalid_input(
    &["--eval-all", "import \"json\" | json::json_parse(\"{\")", "good.json", "bad.json"],
    "Failed to parse JSON"
)]
#[case::parse_of_raw_input(&["-I", "raw", "import \"json\" | json::json_parse()", "bad.json"], "Failed to parse JSON")]
fn test_query_error_with_json_input_is_kept(#[case] args: &[&str], #[case] expected: &str) {
    let stderr = json_input_error(args);

    assert!(stderr.contains(expected), "{stderr}");
    assert!(!stderr.contains("invalid JSON"), "{stderr}");
}

#[rstest]
#[case::within_limit("gzip_limit_ok.txt.gz", 1024, 1024, true)]
#[case::one_over_limit("gzip_limit_over.txt.gz", 1025, 1024, false)]
#[case::bomb("gzip_limit_bomb.txt.gz", 50 * 1024 * 1024, 1024 * 1024, false)]
fn test_gzip_max_decompressed_size(#[case] name: &str, #[case] size: usize, #[case] limit: u64, #[case] ok: bool) {
    let (_, file_path) = create_gzip_file(name, &"0".repeat(size));
    let file_path_clone = file_path.clone();
    defer! {
        std::fs::remove_file(&file_path_clone).ok();
    }

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let output = cmd
        .arg("--max-decompressed-size")
        .arg(limit.to_string())
        .arg("-I")
        .arg("text")
        .arg("len")
        .arg(&file_path)
        .output()
        .expect("Failed to run mq");
    assert_eq!(output.status.success(), ok);
    if !ok {
        // miette wraps long messages (e.g. Windows temp paths), so compare without line breaks.
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(stderr.contains("exceeds the limit"), "{stderr}");
        assert_eq!(output.status.code(), Some(2));
    }
}

#[test]
fn test_update_mode_to_h_preserves_non_matching_nodes() -> Result<(), Box<dyn std::error::Error>> {
    use assert_cmd::prelude::*;
    use std::process::Command;

    let input = "# Title\n\nSome text.\n\n## Sub\n\n```py\nprint(1)\n```\n";
    let temp_dir = tempfile::tempdir()?;
    let file_path = temp_dir.path().join("doc.md");
    std::fs::write(&file_path, input)?;

    let mut cmd = Command::cargo_bin("mq")?;
    cmd.arg("-U").arg(".h2 | to_h(3)").arg(&file_path);
    let assert = cmd.assert().success();

    let output = String::from_utf8(assert.get_output().stdout.clone())?;
    assert!(output.contains("# Title"), "expected # Title to be preserved: {output}");
    assert!(
        output.contains("Some text."),
        "expected paragraph to be preserved: {output}"
    );
    assert!(
        output.contains("### Sub"),
        "expected ## Sub to be updated to ### Sub: {output}"
    );
    assert!(
        output.contains("```py\nprint(1)\n```"),
        "expected code block to be preserved: {output}"
    );

    Ok(())
}

/// A reader-less stderr pipe (EPIPE) must not turn the error report into a panic.
#[cfg(unix)]
#[rstest]
#[case::human("human")]
#[case::json("json")]
fn test_error_report_ignores_broken_stderr(#[case] format: &str) {
    let (reader, writer) = std::io::pipe().expect("Failed to create pipe");
    drop(reader);

    let status = std::process::Command::new(cargo::cargo_bin!("mq"))
        .args(["--error-format", format, "bad("])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(writer)
        .status()
        .expect("Failed to run mq");

    assert_eq!(status.code(), Some(3), "expected a syntax error exit code, not a panic");
}

#[rstest]
#[case::syntax("1 +")]
#[case::selector(".zzz")]
fn test_cli_reports_query_error_before_stdin_closes(#[case] query: &str) {
    use std::process::{Command as StdCommand, Stdio};

    let mut child = StdCommand::new(assert_cmd::cargo::cargo_bin!("mq"))
        .arg(query)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Stdin stays open, so only a compile-before-read exit can finish within the deadline.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if std::time::Instant::now() > deadline {
            child.kill().unwrap();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert_eq!(status.and_then(|s| s.code()), Some(3));
}

#[rstest::rstest]
#[case::auto_non_tty(&[], false)]
#[case::never(&["--color=never"], false)]
#[case::always(&["--color=always"], true)]
#[case::short_flag(&["-C"], true)]
fn test_color_choice(#[case] args: &[&str], #[case] expect_ansi: bool) -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd
        .args(args)
        .arg(".h")
        .env_remove("NO_COLOR")
        .write_stdin("# title\n")
        .assert()
        .success();
    let output = String::from_utf8(assert.get_output().stdout.clone())?;

    assert_eq!(output.contains('\u{1b}'), expect_ansi, "{output:?}");

    Ok(())
}

#[rstest::rstest]
#[case::help_never(&["--color=never", "help"], false)]
#[case::help_always(&["--color=always", "help"], true)]
#[case::commands_never(&["--color=never", "commands"], false)]
#[case::commands_always(&["--color=always", "commands"], true)]
fn test_color_choice_standalone_commands(
    #[case] args: &[&str],
    #[case] expect_ansi: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    let assert = cmd.args(args).env_remove("NO_COLOR").assert().success();
    let output = String::from_utf8(assert.get_output().stdout.clone())?;

    assert_eq!(output.contains('\u{1b}'), expect_ansi, "{output:?}");

    Ok(())
}

#[cfg(feature = "http-import")]
mod module {
    use assert_cmd::cargo;

    /// A lock file pinning `ok.mq` to the SHA-256 of `def a(): 1;`.
    fn lock_for(content_hash: &str) -> String {
        format!(
            r#"{{"version":"1","remote":{{"https://raw.githubusercontent.com/harehare/ok.mq/v1/ok.mq":"{content_hash}"}}}}"#
        )
    }

    #[test]
    fn test_module_check_passes_for_matching_files() {
        let dir = tempfile::tempdir().unwrap();
        let content = "def a(): 1;";
        std::fs::create_dir(dir.path().join("vendor")).unwrap();
        std::fs::write(dir.path().join("vendor/ok.mq"), content).unwrap();
        std::fs::write(dir.path().join("mq.lock"), lock_for(&mq_lang::compute_hash(content))).unwrap();

        cargo::cargo_bin_cmd!("mq")
            .current_dir(dir.path())
            .args(["module", "check"])
            .assert()
            .success();
    }

    #[test]
    fn test_module_check_fails_for_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("mq.lock"),
            lock_for(&mq_lang::compute_hash("def a(): 1;")),
        )
        .unwrap();

        let output = cargo::cargo_bin_cmd!("mq")
            .current_dir(dir.path())
            .args(["module", "check"])
            .assert()
            .failure()
            .get_output()
            .stderr
            .clone();

        assert!(String::from_utf8_lossy(&output).contains("ok.mq is missing"));
    }

    #[test]
    fn test_module_add_rejects_non_url_module() {
        let dir = tempfile::tempdir().unwrap();

        cargo::cargo_bin_cmd!("mq")
            .current_dir(dir.path())
            .args(["module", "add", "csv"])
            .assert()
            .failure();
    }
}

/// `docs/books/src/start/modules.md` embeds a table generated from `docs/modules.json`;
/// regenerate it with `just modules-table`.
#[test]
fn test_modules_table_is_up_to_date() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let table = "docs/books/src/start/modules.md";
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("docs/books/src/start")).unwrap();
    std::fs::copy(root.join("docs/modules.json"), dir.path().join("docs/modules.json")).unwrap();
    std::fs::copy(root.join(table), dir.path().join(table)).unwrap();

    cargo::cargo_bin_cmd!("mq")
        .current_dir(dir.path())
        .args(["--allow-read", "--allow-write", "-I", "null", "-f"])
        .arg(root.join("scripts/modules_table.mq"))
        .assert()
        .success();

    let normalize = |text: String| text.replace("\r\n", "\n");
    assert_eq!(
        normalize(std::fs::read_to_string(root.join(table)).unwrap()),
        normalize(std::fs::read_to_string(dir.path().join(table)).unwrap()),
        "modules.md is out of date, run `just modules-table`"
    );
}

const SECTION_DOC: &str =
    "# Title\n\n# Install\n\nRun this.\n\n## Linux\n\napt\n\n## Install\n\nnested\n\n# Usage\n\nuse\n";

#[rstest]
#[case::any_level_with_nested_match(
    &["--section", "Install", "."],
    "# Install\n\nRun this.\n\n## Linux\n\napt\n\n## Install\n\nnested\n"
)]
#[case::level(&["--section", "## Install", "."], "## Install\n\nnested\n")]
#[case::part_of_the_title(&["--section", "Linu", "."], "## Linux\n\napt\n")]
#[case::query_runs_per_node(&["--section", "# Install", ".h | to_text"], "Install\nLinux\nInstall\n")]
#[case::aggregate(&["-A", "--section", "# Install", "len"], "6\n")]
#[case::aggregate_with_section_module(
    &["-A", "--section", "# Install", "section::sections() | section::by_level(2) | section::titles"],
    "Linux\nInstall\n"
)]
#[case::update_keeps_the_rest(
    &["-U", "--section", "# Install", r#".h2 | update("X")"#],
    "# Title\n\n# Install\n\nRun this.\n\n## X\n\napt\n\n## X\n\nnested\n\n# Usage\n\nuse\n"
)]
fn test_section_flag(#[case] args: &[&str], #[case] expected: &str) {
    cargo::cargo_bin_cmd!("mq")
        .args(args)
        .write_stdin(SECTION_DOC)
        .assert()
        .success()
        .stdout(expected.to_owned())
        .stderr("");
}

#[test]
fn test_section_flag_hash_without_space_is_part_of_the_title() {
    cargo::cargo_bin_cmd!("mq")
        .args(["--section", "#tag", "."])
        .write_stdin("# #tag\n\nx\n\n# tag\n\ny\n")
        .assert()
        .success()
        .stdout("# #tag\n\nx\n");
}

const SECTION_DOC_TWO_MATCHES: &str = "# Install\n\na\n\n# Installation Guide\n\nb\n\n# Usage\n\nc\n";

#[test]
fn test_section_flag_keeps_several_matches() {
    cargo::cargo_bin_cmd!("mq")
        .args(["--section", "Install", "."])
        .write_stdin(SECTION_DOC_TWO_MATCHES)
        .assert()
        .success()
        .stdout("# Install\n\na\n\n# Installation Guide\n\nb\n")
        .stderr("");
}

#[rstest]
#[case::several_matches(
    "Install",
    &["--section \"Install\" matched 2 sections", "# Install (line 1)", "# Installation Guide (line 5)"]
)]
#[case::no_match(
    "Nope",
    &["--section \"Nope\" matched no section", "# Install (line 1)", "# Usage (line 9)"]
)]
#[case::no_match_at_level("## Install", &["Headings at level 2:", "(none)"])]
fn test_section_flag_on_update_needs_one_match(#[case] title: &str, #[case] messages: &[&str]) {
    let output = cargo::cargo_bin_cmd!("mq")
        .args(["-U", "--section", title, "."])
        .write_stdin(SECTION_DOC_TWO_MATCHES)
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    for message in messages {
        assert!(stderr.contains(message), "{message:?} not in stderr:\n{stderr}");
    }
}

#[test]
fn test_section_flag_without_match_is_no_result() {
    cargo::cargo_bin_cmd!("mq")
        .args(["--exit-status", "--section", "Nope", "."])
        .write_stdin(SECTION_DOC)
        .assert()
        .code(4)
        .stdout("")
        .stderr("");
}

#[test]
fn test_section_flag_rejects_non_markdown_input() {
    let output = cargo::cargo_bin_cmd!("mq")
        .args(["-I", "json", "--section", "Install", "."])
        .write_stdin("{}")
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let stderr = String::from_utf8_lossy(&output);
    assert!(
        stderr.contains("--section only applies to -I markdown or -I mdx"),
        "stderr was:\n{stderr}"
    );
}

#[rstest]
#[case::short_aggregate(&["-A", "-U", "--section", "Install", "last"], "the section has 2 nodes, the query returned 1")]
#[case::excess_aggregate(
    &["-A", "-U", "--section", "Install", "[1, 2, 3] | flatten"],
    "the section has 2 nodes, the query returned 3"
)]
fn test_section_flag_on_update_checks_the_result_count(#[case] args: &[&str], #[case] message: &str) {
    let output = cargo::cargo_bin_cmd!("mq")
        .args(args)
        .write_stdin("# Install\n\nRun setup.\n\n# Usage\n\nuse\n")
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(output.stdout.is_empty());
    // The report wraps long messages, so compare it as one line.
    let stderr = String::from_utf8_lossy(&output.stderr);
    let joined = stderr
        .split_whitespace()
        .filter(|word| *word != "\u{2502}")
        .collect::<Vec<_>>()
        .join(" ");
    assert!(joined.contains(message), "stderr was:\n{stderr}");
}

#[rstest]
#[case::html("guide.html", "<h1>Install</h1><p>Run setup.</p>")]
#[case::json("data.json", r#"{"Install": 1}"#)]
fn test_section_flag_rejects_a_format_inferred_from_the_extension(#[case] name: &str, #[case] content: &str) {
    let dir = tempfile::tempdir().unwrap();
    let markdown = dir.path().join("a.md");
    let other = dir.path().join(name);
    std::fs::write(&markdown, "# Install\n\nRun setup.\n").unwrap();
    std::fs::write(&other, content).unwrap();

    let output = cargo::cargo_bin_cmd!("mq")
        .args(["-U", "-i", "--section", "Install", r#".h1 | update("Setup")"#])
        .arg(&markdown)
        .arg(&other)
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let stderr = String::from_utf8_lossy(&output);
    assert!(
        stderr.contains("--section only applies to Markdown or MDX input"),
        "stderr was:\n{stderr}"
    );
    // Neither file is rewritten, not even the Markdown one given first.
    assert_eq!(std::fs::read_to_string(&markdown).unwrap(), "# Install\n\nRun setup.\n");
    assert_eq!(std::fs::read_to_string(&other).unwrap(), content);
}

const SECTION_DOC_NONCANONICAL: &str =
    "Overview\n========\n\nSome   *text*.\n\n## Install\n\nRun.\n\n## Usage\n\nOther\n-----\n\n+ item";

#[test]
fn test_section_flag_on_update_keeps_the_source_outside_the_section() {
    let expected = SECTION_DOC_NONCANONICAL.replace("## Install", "## Setup");

    cargo::cargo_bin_cmd!("mq")
        .args(["-U", "--section", "Install", r#".h2 | update("Setup")"#])
        .write_stdin(SECTION_DOC_NONCANONICAL)
        .assert()
        .success()
        .stdout(expected.clone());

    let output = cargo::cargo_bin_cmd!("mq")
        .args(["-U", "--diff", "--section", "Install", r#".h2 | update("Setup")"#])
        .write_stdin(SECTION_DOC_NONCANONICAL)
        .assert()
        .code(1)
        .get_output()
        .stdout
        .clone();
    let diff = String::from_utf8_lossy(&output);
    assert!(diff.contains("-## Install\n+## Setup\n"), "diff was:\n{diff}");
    assert_eq!(
        diff.lines().filter(|line| line.starts_with(['-', '+'])).count(),
        4,
        "diff was:\n{diff}"
    );

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    std::fs::write(&file, SECTION_DOC_NONCANONICAL).unwrap();
    cargo::cargo_bin_cmd!("mq")
        .args(["-U", "-i", "--section", "Install", r#".h2 | update("Setup")"#])
        .arg(&file)
        .assert()
        .success();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), expected);
}

#[rstest]
#[case::header_only_table_ends_the_section(
    "# Install\n\n| Name |\n| --- |\n\n# Next\n",
    r#".h1 | update("Setup")"#,
    "# Setup\n\n| Name |\n| ---- |\n\n# Next\n"
)]
#[case::paragraph_after_a_quote(
    "> Outside\n# Install\n\nRun.\n",
    r#"if (is_h1()): first(to_markdown("Replacement")) else: self"#,
    "> Outside\n\nReplacement\n\nRun.\n"
)]
#[case::removed_heading_after_a_quote(
    "> Outside\n# Install\nRun.\n",
    "if (is_h1()): [] else: self",
    "> Outside\n\nRun.\n"
)]
#[case::paragraph_after_inline_html(
    "Outside <!-- c -->\n# Install\n\nRun.\n",
    r#"if (is_h1()): first(to_markdown("Replacement")) else: self"#,
    "Outside <!-- c -->\n\nReplacement\n\nRun.\n"
)]
#[case::paragraph_after_an_html_block(
    "<!-- c -->\n# Install\n\nRun.\n",
    r#"if (is_h1()): first(to_markdown("Replacement")) else: self"#,
    "<!-- c -->\nReplacement\n\nRun.\n"
)]
#[case::heading_after_a_quote(
    "> Outside\n# Install\n\n> Inside\n# Next\n",
    r#".h1 | update("Setup")"#,
    "> Outside\n# Setup\n\n> Inside\n# Next\n"
)]
#[case::heading_after_a_footnote(
    "[^1]: Outside\n# Install\n\n[^2]: Inside\n# Next\n",
    r#".h1 | update("Setup")"#,
    "[^1]: Outside\n# Setup\n\n[^2]: Inside\n# Next\n"
)]
fn test_section_flag_on_update_splices_at_block_boundaries(
    #[case] doc: &str,
    #[case] query: &str,
    #[case] expected: &str,
    #[values(false, true)] in_place: bool,
) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    std::fs::write(&file, doc).unwrap();

    let mut cmd = cargo::cargo_bin_cmd!("mq");
    cmd.args(["-U", "--section", "Install"]);
    if in_place {
        cmd.arg("-i");
    }
    let output = cmd.arg(query).arg(&file).assert().success().get_output().stdout.clone();

    let updated = if in_place {
        std::fs::read_to_string(&file).unwrap()
    } else {
        String::from_utf8(output).unwrap()
    };
    assert_eq!(updated, expected);
}

#[test]
fn test_section_flag_on_update_ends_each_document_of_a_batch() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.md");
    let b = dir.path().join("b.md");
    let combined = dir.path().join("combined.md");
    std::fs::write(&a, "# Install\n\nRun setup.").unwrap();
    std::fs::write(&b, "# Install\n\nB.\n").unwrap();

    cargo::cargo_bin_cmd!("mq")
        .args(["-U", "--section", "Install", "."])
        .arg(&a)
        .arg(&b)
        .arg("-o")
        .arg(&combined)
        .assert()
        .success();
    assert_eq!(
        std::fs::read_to_string(&combined).unwrap(),
        "# Install\n\nRun setup.\n# Install\n\nB.\n"
    );

    // A single document keeps its missing final newline.
    cargo::cargo_bin_cmd!("mq")
        .args(["-U", "--section", "Install", "."])
        .arg(&a)
        .assert()
        .success()
        .stdout("# Install\n\nRun setup.");
}

#[test]
fn test_section_flag_on_update_diff_renders_other_formats_whole() {
    let doc = "Intro.\n\n# Install\n\nRun.\n";
    let json = cargo::cargo_bin_cmd!("mq")
        .args(["-U", "-F", "json", "--section", "Install", "."])
        .write_stdin(doc)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let diff = cargo::cargo_bin_cmd!("mq")
        .args(["-U", "--diff", "-F", "json", "--section", "Install", "."])
        .write_stdin(doc)
        .assert()
        .code(1)
        .get_output()
        .stdout
        .clone();

    let added: Vec<&str> = std::str::from_utf8(&diff)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix('+').filter(|_| !line.starts_with("+++")))
        .collect();
    assert_eq!(added, String::from_utf8(json).unwrap().lines().collect::<Vec<_>>());
}

#[rstest]
#[case::text("raw", "1023", true)]
#[case::json_at_limit("json", "1023", true)]
#[case::json_over_limit("json", "1024", false)]
#[case::yaml_over_limit("yaml", "1024", false)]
#[case::jsonl_over_limit("jsonl", "5000", false)]
fn test_deeply_nested_output(#[case] format: &str, #[case] wraps: &str, #[case] succeeds: bool) {
    let query = format!("var x = [] | var i = 0 | while (i < {wraps}): x = [x] | i += 1 | x end | x");
    let assert = cargo::cargo_bin_cmd!("mq")
        .args(["-I", "null", "-F", format, &query])
        .assert();

    if succeeds {
        assert.success();
    } else {
        let output = assert.failure().get_output().stderr.clone();
        assert!(String::from_utf8_lossy(&output).contains("nested deeper than"));
    }
}

#[rstest]
#[case::json("json")]
#[case::jsonl("jsonl")]
#[case::yaml("yaml")]
fn test_rejected_deep_output_keeps_existing_file(#[case] format: &str) {
    let (_, output_file) = create_file(&format!("cli_rejected_deep_output_{format}"), "previous");
    let output_file_clone = output_file.clone();
    defer! {
        std::fs::remove_file(&output_file_clone).ok();
    }

    cargo::cargo_bin_cmd!("mq")
        .args(["-I", "null", "-F", format, "--atomic-output", "never", "-o"])
        .arg(&output_file)
        .arg("var x = [] | var i = 0 | while (i < 1024): x = [x] | i += 1 | x end | x")
        .assert()
        .failure();

    assert_eq!(std::fs::read_to_string(&output_file).unwrap(), "previous");
}

#[test]
fn test_update_diff_rejects_deep_output() {
    let (_, file) = create_file("cli_update_diff_deep_output.txt", "previous");
    let file_clone = file.clone();
    defer! {
        std::fs::remove_file(&file_clone).ok();
    }

    let assert = cargo::cargo_bin_cmd!("mq")
        .args(["-U", "--diff", "-F", "json"])
        .arg("var x = [] | var i = 0 | while (i < 1024): x = [x] | i += 1 | x end | x")
        .arg(&file)
        .assert()
        .failure();

    assert!(String::from_utf8_lossy(&assert.get_output().stderr).contains("nested deeper than"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "previous");
}
