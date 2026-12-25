//! The queries in the README and the book are valid programs, so none of them may have a
//! type error. Fragments that do not parse or use names defined elsewhere are left out.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use mq_check::{FILE_GLOBALS, TypeChecker, TypeCheckerOptions, TypeError};
use mq_hir::Hir;

/// Fails the test when the extraction stops finding queries. The docs hold many more.
const MIN_CHECKED: usize = 400;

/// Loading the builtins for every query takes most of the time, so the queries are split up.
const THREADS: usize = 4;

fn markdown_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            markdown_files(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "md") {
            files.push(path);
        }
    }
}

/// The language and content of each fenced code block, with the line it starts on.
fn code_blocks(markdown: &str) -> Vec<(usize, &str, String)> {
    let mut blocks = Vec::new();
    let mut open: Option<(usize, &str, String)> = None;
    for (index, line) in markdown.lines().enumerate() {
        match (line.trim_start().strip_prefix("```"), open.as_mut()) {
            (Some(_), Some(_)) => blocks.extend(open.take()),
            (Some(lang), None) => open = Some((index + 1, lang.trim(), String::new())),
            (None, Some((_, _, content))) => {
                content.push_str(line);
                content.push('\n');
            }
            (None, None) => {}
        }
    }
    blocks
}

/// Imports the modules a command line loads with `-m`.
fn with_imports(query: &str) -> String {
    let imports: String = ["csv", "section"]
        .iter()
        .filter(|module| query.contains(&format!("{module}::")) && !query.contains(&format!("\"{module}\"")))
        .map(|module| format!("import \"{module}\" | "))
        .collect();
    imports + query
}

/// The examples a block lists, each ended by a blank line or its `# =>` result.
fn examples(block: &str) -> Vec<String> {
    let mut examples = vec![String::new()];
    for line in block.lines() {
        if line.is_empty() || line.starts_with("# =>") {
            examples.push(String::new());
        } else if let Some(example) = examples.last_mut() {
            example.push_str(line);
            example.push('\n');
        }
    }
    examples.retain(|example| !example.is_empty());
    examples
}

fn parses(code: &str) -> bool {
    !mq_syntax::parse_recovery(code).1.has_errors()
}

/// The type errors of `code`, or `None` when it uses names defined elsewhere.
fn type_errors(code: &str) -> Option<Vec<String>> {
    let mut hir = Hir::default();
    for name in FILE_GLOBALS {
        hir.declare_global(name);
    }
    hir.add_code(None, code);
    if !hir.errors().is_empty() {
        return None;
    }
    // A match without a wildcard and a value that may be none run fine, so they are only warned about.
    let options = TypeCheckerOptions {
        no_exhaustive_patterns: true,
        ..Default::default()
    };
    let errors = TypeChecker::with_options(options).check(&hir);
    Some(
        errors
            .iter()
            .filter(|e| !matches!(e, TypeError::NullablePropagation { .. }))
            .map(|e| e.to_string())
            .collect(),
    )
}

/// Each distinct query that parses, with where it is first shown.
fn documented_queries() -> BTreeMap<String, String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = vec![root.join("README.md")];
    markdown_files(&root.join("docs/books/src"), &mut files);
    files.sort();

    let mut queries = BTreeMap::new();
    for file in &files {
        let markdown = std::fs::read_to_string(file).unwrap();
        for (line, lang, content) in code_blocks(&markdown) {
            let shown: Vec<String> = match lang {
                "mq" if parses(&content) && !content.contains("\n# =>") => vec![content],
                "mq" => examples(&content),
                "bash" | "sh" => content.split('\'').skip(1).step_by(2).map(with_imports).collect(),
                _ => continue,
            };
            for query in shown.into_iter().filter(|query| parses(query)) {
                queries
                    .entry(query)
                    .or_insert_with(|| format!("{}:{line}", file.display()));
            }
        }
    }
    queries
}

#[test]
fn documented_queries_have_no_type_errors() {
    let queries: Vec<(String, String)> = documented_queries().into_iter().collect();
    let results: Vec<(&str, &str, Vec<String>)> = std::thread::scope(|scope| {
        let workers: Vec<_> = queries
            .chunks(queries.len().div_ceil(THREADS).max(1))
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .filter_map(|(query, at)| Some((query.as_str(), at.as_str(), type_errors(query)?)))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers.into_iter().flat_map(|worker| worker.join().unwrap()).collect()
    });

    let failures: Vec<String> = results
        .iter()
        .filter(|(_, _, errors)| !errors.is_empty())
        .map(|(query, at, errors)| format!("{at}: {query}\n    {}", errors.join("\n    ")))
        .collect();
    assert!(
        failures.is_empty(),
        "{} queries fail:\n{}",
        failures.len(),
        failures.join("\n")
    );
    let checked = results.len();
    assert!(checked >= MIN_CHECKED, "only {checked} queries were checked");
}
