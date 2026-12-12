//! Checks for cookbook claims that `cookbook_doc_tests.rs` cannot run from the recipe itself:
//! statements in prose, and examples that need the network or binary files.

use assert_cmd::cargo;
use base64::Engine as _;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

fn write_temp(name: &str, content: &str) -> PathBuf {
    let path = std::env::temp_dir().join(name);
    File::create(&path).unwrap().write_all(content.as_bytes()).unwrap();
    path
}

fn run(args: &[&str]) -> String {
    run_in(None, args)
}

fn run_in(dir: Option<&Path>, args: &[&str]) -> String {
    let mut cmd = cargo::cargo_bin_cmd!("mq");
    if let Some(dir) = dir {
        cmd.current_dir(dir);
    }
    let assert = cmd.args(args).assert().success();
    String::from_utf8(assert.get_output().stdout.clone()).unwrap()
}

#[test]
fn cookbook_convert_xml_and_json() {
    let greeting = run(&[
        "-I",
        "null",
        r#"import "xml" | xml::xml_stringify({"tag": "greeting", "attributes": {"lang": "en"}, "children": [], "text": "hello"})"#,
    ]);
    assert_eq!(
        greeting.trim(),
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<greeting lang=\"en\">hello</greeting>"
    );
}

#[test]
fn cookbook_navigate_the_section_tree() {
    let path = write_temp(
        "cookbook_navigate_the_section_tree.md",
        "# Guide\n\nIntro.\n\n## Install\n\n### macOS\n\nbrew.\n\n### Linux\n\napt.\n\n## Usage\n\nRun it.\n",
    );
    let neighbours = run(&[
        "-A",
        r#"let t = section::tree(self) | let s = section::tree::at(t, [0, 0, 1]) | section::title(section::tree::prev_sibling(t, s))"#,
        path.to_str().unwrap(),
    ]);
    assert_eq!(neighbours.trim(), "macOS");
}

#[test]
fn cookbook_flatten_json_with_gron() {
    let path = write_temp(
        "cookbook_flatten_json_with_gron.json",
        r#"{"name": "demo", "version": "1.0.0", "scripts": {"build": "tsc", "test": "vitest"}, "dependencies": {"react": "^18.2.0", "zod": "^3.22.0"}, "keywords": ["a", "b"]}"#,
    );
    // Leaf-only lines rebuild the same object as lines that include the parents.
    let compact = |out: String| out.split_whitespace().collect::<String>();
    let expected = r#"{"dependencies":{"react":"^18.2.0","zod":"^3.22.0"}}"#;
    let lines = write_temp(
        "cookbook_flatten_json_with_gron.gron",
        "json.dependencies.react = \"^18.2.0\";\njson.dependencies.zod = \"^3.22.0\";\n",
    );
    let rebuilt = run(&["-I", "gron", "-F", "json", ".", lines.to_str().unwrap()]);
    assert_eq!(compact(rebuilt), expected);

    let module = run(&[
        "-I",
        "json",
        r#"import "gron" | gron::gron_stringify | split("\n") | filter(fn(l): contains(l, "dependencies.");) | join("\n")"#,
        path.to_str().unwrap(),
    ]);
    assert_eq!(
        module.trim(),
        "json.dependencies.react = \"^18.2.0\";\njson.dependencies.zod = \"^3.22.0\";"
    );
}

#[test]
fn cookbook_generate_markdown_with_md_module() {
    let path = write_temp(
        "cookbook_generate_markdown_with_md_module.json",
        r#"{"users": [{"id": 1, "name": "Alice", "role": "admin"}, {"id": 2, "name": "Bob", "role": "dev"}, {"id": 3, "name": "Carol", "role": "dev"}]}"#,
    );
    let query = r#"import "md" | let users = get("users") | md::doc(md::h2("Team"), md::table(["Name", "Role"], map(users, fn(u): [u["name"], u["role"]];)), md::h3("Members"), map(users, fn(u): md::list(u["name"]);))"#;
    let html = run(&["-I", "json", "-F", "html", query, path.to_str().unwrap()]);
    assert!(
        html.starts_with("<h2>Team</h2>\n<table>\n<thead>"),
        "unexpected HTML: {html}"
    );

    let aligned = run(&[
        "-I",
        "null",
        r#"import "md" | md::doc(md::table(["Name", "Score"], [["a", "1"]], ["left", "right"]))"#,
    ]);
    assert_eq!(aligned.trim(), "|Name|Score|\n|:---|---:|\n|a|1|");

    let checkboxes = run(&[
        "-I",
        "null",
        r#"import "md" | md::doc(md::list("todo", 0, false, false), md::list("done", 0, false, true))"#,
    ]);
    assert_eq!(checkboxes.trim(), "- [ ] todo\n- [x] done");
}

#[test]
fn cookbook_inline_local_images_as_base64() {
    let dir = std::env::temp_dir().join("mq_cookbook_inline_images");
    fs::create_dir_all(&dir).unwrap();
    // 1x1 PNG, matches the doc's own worked example so the base64 output is checkable verbatim.
    let png = base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQAY3Y2wAAAAAElFTkSuQmCC")
        .unwrap();
    File::create(dir.join("logo.png")).unwrap().write_all(&png).unwrap();
    File::create(dir.join("doc.md"))
        .unwrap()
        .write_all(b"![Logo](logo.png)\n\n![External](https://example.com/pic.png)\n")
        .unwrap();

    let out = run_in(
        Some(&dir),
        &["--allow-read=.", "select(.image) | embed_images(., \".\")", "doc.md"],
    );
    assert_eq!(
        out.trim(),
        "![Logo](data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQAY3Y2wAAAAAElFTkSuQmCC)\n\n![External](https://example.com/pic.png)"
    );
}

#[test]
fn cookbook_process_files_in_parallel() {
    let dir = std::env::temp_dir().join("mq_cookbook_process_files_in_parallel");
    fs::create_dir_all(&dir).unwrap();
    File::create(dir.join("a.md")).unwrap().write_all(b"# A\n").unwrap();
    File::create(dir.join("b.md")).unwrap().write_all(b"# B\n").unwrap();

    // -P is a parallelism *threshold*, not a worker count or output-order guarantee, so
    // compare sorted output across a forced-sequential and a forced-parallel run.
    let lines = |out: String| -> Vec<String> {
        let mut lines: Vec<String> = out.lines().map(str::to_owned).collect();
        lines.sort();
        lines
    };
    let sequential = lines(run_in(Some(&dir), &["-P", "50", ".h1", "a.md", "b.md"]));
    let parallel = lines(run_in(Some(&dir), &["-P", "1", ".h1", "a.md", "b.md"]));
    assert_eq!(sequential, vec!["# A", "# B"]);
    assert_eq!(parallel, vec!["# A", "# B"]);
}

#[test]
fn cookbook_read_values_from_xml() {
    let pom = write_temp(
        "cookbook_read_values_from_xml_pom.xml",
        r#"<?xml version="1.0" encoding="UTF-8"?>
<project>
  <modelVersion>4.0.0</modelVersion>
  <artifactId>demo-app</artifactId>
  <version>1.2.0</version>
  <dependencies>
    <dependency>
      <groupId>org.slf4j</groupId>
      <artifactId>slf4j-api</artifactId>
      <version>2.0.9</version>
    </dependency>
    <dependency>
      <groupId>com.google.guava</groupId>
      <artifactId>guava</artifactId>
      <version>33.0.0-jre</version>
      <scope>test</scope>
    </dependency>
  </dependencies>
</project>
"#,
    );
    // The first `version` in document order is the project's own, not a dependency's.
    let version = run(&[
        "-I",
        "xml",
        r#"import "xml" | xml::xml_text(xml::xml_find("version"))"#,
        pom.to_str().unwrap(),
    ]);
    assert_eq!(version.trim(), "1.2.0");

    let test_scoped = run(&[
        "-I",
        "xml",
        r#"import "xml" | xml::xml_find_all("dependency") | filter(fn(d): xml::xml_text(xml::xml_find(d, "scope")) == "test";) | map(fn(d): xml::xml_text(xml::xml_find(d, "artifactId"));)"#,
        pom.to_str().unwrap(),
    ]);
    assert_eq!(test_scoped.trim(), r#"["guava"]"#);

    let feed = write_temp(
        "cookbook_read_values_from_xml_feed.xml",
        r#"<?xml version="1.0"?>
<rss version="2.0">
  <channel>
    <title>Release notes</title>
    <item><title>v0.8.5</title><link>https://example.com/v0.8.5</link></item>
    <item><title>v0.8.4</title><link>https://example.com/v0.8.4</link></item>
  </channel>
</rss>
"#,
    );
    let items = run(&[
        "-I",
        "xml",
        r#"import "xml" | xml::xml_find_all("item") | map(fn(i): "- [" + xml::xml_text(xml::xml_find(i, "title")) + "](" + xml::xml_text(xml::xml_find(i, "link")) + ")";) | join("\n")"#,
        feed.to_str().unwrap(),
    ]);
    assert_eq!(
        items.trim(),
        "- [v0.8.5](https://example.com/v0.8.5)\n- [v0.8.4](https://example.com/v0.8.4)"
    );
}

#[test]
fn cookbook_fetch_and_filter_a_web_page() {
    // The recipe's live fetch depends on the current site and network. Exercise its
    // from_html/heading pipeline with a fixed response body instead.
    let out = run(&[
        "-I",
        "null",
        "-A",
        r#""<h1>Query. Filter.</h1><h2>What is mq?</h2><h2>Why mq?</h2><h3>Details</h3>" | from_html | .h(1..2)"#,
    ]);
    assert_eq!(out.trim(), "# Query. Filter.\n\n## What is mq?\n\n## Why mq?");
}

#[test]
fn cookbook_turn_a_json_api_response_into_markdown() {
    // The recipe's live fetch depends on the network. Exercise the parse/render
    // pipeline with a fixed response body instead of `http()`.
    let body = r#"{"full_name": "o/r", "stargazers_count": 3, "language": "Rust", "license": {"key": "mit", "name": "MIT License"}, "topics": ["cli", "jq"]}"#;
    let query = r#"import "json" | import "md" | json::json_parse() | let r = . | md::doc(md::h1(r["full_name"]), md::from_data({"stars": r["stargazers_count"], "language": r["language"], "license": r["license"], "topics": r["topics"]}))"#;
    let path = write_temp("cookbook_turn_a_json_api_response_into_markdown.json", body);
    let out = run(&["-I", "raw", query, path.to_str().unwrap()]);
    assert_eq!(
        out.trim(),
        "# o/r\n|Key|Value|\n|---|---|\n|stars|3|\n|language|Rust|\n## license\n|Key|Value|\n|---|---|\n|key|mit|\n|name|MIT License|\n## topics\n- cli\n- jq"
    );
}

#[test]
fn cookbook_read_toml_values() {
    let toml = write_temp(
        "cookbook_read_toml_values.toml",
        "[package]\nname = \"demo\"\nversion = \"0.3.1\"\nedition = \"2021\"\n\n[dependencies]\nserde = \"1.0\"\nclap = { version = \"4.5\", features = [\"derive\"] }\nmiette = \"7\"\n",
    );
    let path = toml.to_str().unwrap();
    let version = run(&[
        "-I",
        "raw",
        r#"import "toml" | toml::toml_parse | get("package") | get("version")"#,
        path,
    ]);
    assert_eq!(version.trim(), "0.3.1");
}

#[test]
fn cookbook_dates_and_timestamps() {
    let a = write_temp(
        "cookbook_dates_a.md",
        "---\ntitle: Release notes\ndate: 2026-11-10T09:00:00Z\n---\n\n# Notes\n",
    );
    let b = write_temp(
        "cookbook_dates_b.md",
        "---\ntitle: Old plan\ndate: 2026-10-01T09:00:00Z\n---\n\n# Plan\n",
    );
    let (a, b) = (a.to_str().unwrap(), b.to_str().unwrap());

    let recent = run(&[
        r#".yaml | frontmatter | if (is_string(get("date"))): do let t = from_date(get("date")) | if (t >= date_relative(from_date("2026-11-15T00:00:00Z"), "7 days ago")): get("title") else: None end else: None"#,
        a,
        b,
    ]);
    assert_eq!(recent.trim(), "Release notes");
}
