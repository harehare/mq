use std::fmt::Write as _;

use colored::Colorize;
use mq_lang::{BUILTIN_MODULE_FILE, STANDARD_MODULES};
use serde::Serialize;

use crate::docs::{BUILTIN_DOC, BuiltinDoc};
use crate::reference;

/// A single documented parameter, as shown by `mq help`.
#[derive(Debug, Clone, Serialize)]
pub struct HelpParam {
    /// Parameter name.
    pub name: String,
    #[serde(rename = "type")]
    /// Parameter type name.
    pub type_name: String,
    /// Whether the parameter has a default value and may be omitted.
    pub optional: bool,
}

impl HelpParam {
    /// Parameter name, suffixed with `?` when optional.
    fn label(&self) -> String {
        if self.optional {
            format!("{}?", self.name)
        } else {
            self.name.clone()
        }
    }
}

/// A runnable example paired with its verified expected output.
#[derive(Debug, Clone, Serialize)]
pub struct HelpExample {
    /// Example source.
    pub code: String,
    /// Expected output of `code`.
    pub expected: String,
}

/// Full documentation for one function or selector, unifying native builtins, selectors,
/// `builtin.mq` functions, and standard-module functions behind a single shape, the same
/// shape can be served by `mq help --json` and by `mq-web-api`'s `/functions/{name}` and
/// `/selectors/{name}` endpoints, so CLI and Web API can't drift apart.
#[derive(Debug, Clone, Serialize)]
pub struct HelpEntry {
    /// Function or selector name.
    pub name: String,
    /// Entry kind (e.g. "function", "selector").
    pub kind: &'static str,
    /// Parameters in declaration order.
    pub params: Vec<HelpParam>,
    /// Return type name.
    pub returns: String,
    /// Description text.
    pub description: String,
    /// Verified examples.
    pub examples: Vec<HelpExample>,
    /// Cargo feature required to use the item, if any.
    pub capability: Option<String>,
    /// Standard module that defines the item, if any.
    pub related_module: Option<String>,
    /// Other names that resolve to this entry (e.g. `.p` for `.text`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
}

/// Looks up every entry matching `name`: usually one, but a name may be defined in more
/// than one standard module, in which case every match is returned. `name` may be qualified
/// as `module::function` to disambiguate a function whose name collides with its own module
/// (e.g. `section::section`, distinct from the `section` module itself).
pub fn lookup(name: &str) -> Vec<HelpEntry> {
    if let Some((module, function)) = name.split_once("::") {
        return all_entries()
            .into_iter()
            .filter(|e| e.name == function && e.related_module.as_deref() == Some(module))
            .collect();
    }

    let selector_name = if name.starts_with('.') {
        name.to_string()
    } else {
        format!(".{name}")
    };

    all_entries()
        .into_iter()
        .filter(|e| {
            e.name == name || (e.kind == "selector" && (e.name == selector_name || e.aliases.contains(&selector_name)))
        })
        .collect()
}

/// Every documented function and selector: native builtins, selectors, `builtin.mq`
/// functions, and every standard module's functions.
pub fn all_entries() -> Vec<HelpEntry> {
    let mut results = top_level_entries();
    for module in all_modules() {
        results.extend(module.functions);
    }
    results
}

fn native_entry(kind: &'static str, doc: &BuiltinDoc) -> HelpEntry {
    HelpEntry {
        name: doc.name.to_string(),
        kind,
        params: zip_params(doc.params, doc.param_types),
        returns: doc.returns.to_string(),
        description: doc.description.to_string(),
        examples: doc
            .examples
            .iter()
            .map(|e| HelpExample {
                code: e.code.to_string(),
                expected: e.expected.to_string(),
            })
            .collect(),
        capability: doc.capability.map(str::to_string),
        related_module: None,
        aliases: doc.aliases.iter().map(|alias| alias.to_string()).collect(),
    }
}

/// Native builtin functions, selectors, `builtin.mq` functions, and language keywords with
/// their own help topic (currently just `nodes`); everything in [`all_entries`] except
/// standard-module functions. Cheap: unlike `all_entries`/`all_modules`, it never parses a
/// standard module's source.
pub fn top_level_entries() -> Vec<HelpEntry> {
    let mut results = Vec::new();

    results.extend(
        BUILTIN_DOC
            .functions()
            .filter(|doc| doc.is_available(mq_lang::is_builtin_function))
            .map(|doc| native_entry("function", doc)),
    );
    results.extend(BUILTIN_DOC.selectors().map(|doc| native_entry("selector", doc)));

    for fdoc in reference::extract_functions_from_cst(BUILTIN_MODULE_FILE, true) {
        results.push(from_mq_fn_doc(fdoc, None));
    }

    results.push(HelpEntry {
        name: "nodes".to_string(),
        kind: "keyword",
        params: Vec::new(),
        returns: "array".to_string(),
        description: "Collects every input node into a single array assigned to `self`, so the \
            rest of the pipeline runs once over the whole input instead of once per node. \
            Equivalent to prefixing a query with the `-A`/`--aggregate` CLI flag. Only valid at \
            the top level of a program, not inside a `def`/`fn` body."
            .to_string(),
        examples: vec![HelpExample {
            code: "nodes | type(self)".to_string(),
            expected: "array".to_string(),
        }],
        capability: None,
        related_module: None,
        aliases: Vec::new(),
    });

    results
}

/// Every function/selector name known to `mq help`, used both to list everything (`mq help`
/// with no name) and as candidates for "did you mean" suggestions.
pub fn all_names() -> Vec<String> {
    let mut names: Vec<String> = all_entries().into_iter().map(|e| e.name).collect();
    names.sort();
    names.dedup();
    names
}

/// `module::function` for every module-defined entry, the names that open a function rather
/// than its same-named module.
pub fn qualified_names() -> Vec<String> {
    let mut names: Vec<String> = all_entries()
        .into_iter()
        .filter_map(|e| e.related_module.map(|m| format!("{m}::{}", e.name)))
        .collect();
    names.sort();
    names.dedup();
    names
}

/// A standard module's header doc (if any) plus the functions it defines.
#[derive(Debug, Clone, Serialize)]
pub struct HelpModule {
    /// Module name.
    pub name: String,
    /// Header description.
    pub description: String,
    /// Header examples.
    pub examples: Vec<HelpExample>,
    /// Functions defined by the module.
    pub functions: Vec<HelpEntry>,
}

/// Every standard module, with its header doc (if any) and function list.
pub fn all_modules() -> Vec<HelpModule> {
    let mut modules: Vec<_> = STANDARD_MODULES.iter().collect();
    modules.sort_by_key(|(k, _)| *k);

    modules
        .into_iter()
        .map(|(module_name, get_source)| {
            let (doc, fdocs) = reference::extract_module(get_source(), false);
            let functions = fdocs
                .into_iter()
                .map(|fdoc| from_mq_fn_doc(fdoc, Some(module_name.to_string())))
                .collect();

            HelpModule {
                name: module_name.to_string(),
                description: doc.as_ref().map(|d| d.description.clone()).unwrap_or_default(),
                examples: doc
                    .map(|d| {
                        d.examples
                            .into_iter()
                            .map(|e| HelpExample {
                                code: e.code,
                                expected: e.expected,
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                functions,
            }
        })
        .collect()
}

/// Looks up a single standard module by name (e.g. `section`, `table`).
pub fn lookup_module(name: &str) -> Option<HelpModule> {
    all_modules().into_iter().find(|m| m.name == name)
}

/// A "did you mean" suggestion for a name that wasn't found, or `None` if nothing is close.
pub fn suggest(name: &str) -> Option<String> {
    if name.starts_with('.') {
        return mq_lang::suggest_selector(name).map(str::to_string);
    }
    let mut candidates = all_names();
    candidates.extend(STANDARD_MODULES.keys().map(|k| k.to_string()));
    mq_lang::suggest_name(name, candidates.iter().map(String::as_str))
}

fn from_mq_fn_doc(fdoc: reference::MqFnDoc, related_module: Option<String>) -> HelpEntry {
    HelpEntry {
        name: fdoc.name,
        kind: "function",
        params: fdoc
            .params
            .into_iter()
            .map(|p| HelpParam {
                name: p.name,
                type_name: "dynamic".to_string(),
                optional: p.optional,
            })
            .collect(),
        returns: fdoc.returns.unwrap_or_else(|| "dynamic".to_string()),
        description: fdoc.description,
        examples: fdoc
            .examples
            .into_iter()
            .map(|e| HelpExample {
                code: e.code,
                expected: e.expected,
            })
            .collect(),
        capability: None,
        related_module,
        aliases: Vec::new(),
    }
}

fn zip_params(names: &[&'static str], types: &[&'static str]) -> Vec<HelpParam> {
    names
        .iter()
        .enumerate()
        .map(|(i, name)| HelpParam {
            name: name.to_string(),
            type_name: types.get(i).copied().unwrap_or("dynamic").to_string(),
            optional: false,
        })
        .collect()
}

/// Renders a single entry as colored, human-readable text.
pub fn render_human(entry: &HelpEntry) -> String {
    let mut out = String::new();

    let params = entry
        .params
        .iter()
        .map(|p| format!("{}: {}", p.label(), p.type_name))
        .collect::<Vec<_>>()
        .join(", ");
    out.push_str(&format!(
        "{} {}\n  {}({}): {}\n",
        entry.name.bold().cyan(),
        format!("({})", entry.kind).dimmed(),
        entry.name,
        params,
        entry.returns
    ));

    if !entry.description.is_empty() {
        out.push_str(&format!("\n  {}\n", entry.description));
    }

    if !entry.aliases.is_empty() {
        out.push_str(&format!("\n  {} {}\n", "Aliases:".bold(), entry.aliases.join(", ")));
    }

    if let Some(module) = &entry.related_module {
        out.push_str(&format!(
            "\n  {} import \"{}\" | {}::{}(...)\n",
            "Module:".bold(),
            module,
            module,
            entry.name
        ));
    }

    if let Some(capability) = &entry.capability {
        out.push_str(&format!(
            "\n  {} requires the `{}` capability (not available via the hosted Web API/playground)\n",
            "Capability:".bold().yellow(),
            capability
        ));
    }

    if !entry.examples.is_empty() {
        out.push_str(&format!("\n  {}\n", "Examples:".bold()));
        for example in &entry.examples {
            out.push_str(&format!(
                "    {}\n    {} {}\n",
                example.code.green(),
                "#=>".dimmed(),
                example.expected
            ));
        }
    }

    out
}

/// Renders a module overview as colored, human-readable text: its header doc, examples, and
/// the list of functions it defines.
pub fn render_module_human(module: &HelpModule) -> String {
    let mut out = String::new();

    out.push_str(&format!("{} {}\n", module.name.bold().cyan(), "(module)".dimmed()));

    if !module.description.is_empty() {
        out.push_str(&format!("\n  {}\n", module.description));
    }

    out.push_str(&format!(
        "\n  {} import \"{}\" | {}::<function>(...)\n",
        "Usage:".bold(),
        module.name,
        module.name
    ));

    if !module.examples.is_empty() {
        out.push_str(&format!("\n  {}\n", "Examples:".bold()));
        for example in &module.examples {
            out.push_str(&format!(
                "    {}\n    {} {}\n",
                example.code.green(),
                "#=>".dimmed(),
                example.expected
            ));
        }
    }

    if !module.functions.is_empty() {
        out.push_str(&format!("\n  {}\n", "Functions:".bold()));
        for f in &module.functions {
            let params = f
                .params
                .iter()
                .map(|p| format!("{}: {}", p.label(), p.type_name))
                .collect::<Vec<_>>()
                .join(", ");
            let summary = f.description.split(". ").next().unwrap_or_default();
            out.push_str(&format!(
                "    {}({}): {}{}\n",
                f.name.green(),
                params,
                f.returns,
                if summary.is_empty() {
                    String::new()
                } else {
                    format!(" — {summary}")
                }
            ));
        }
        out.push_str(&format!(
            "\n  Run `mq help {}::<function>` for a function's params, examples, and full description.\n",
            module.name
        ));
    }

    out
}

/// Renders a single entry as Markdown, headed at `level` (e.g. `2` for `##`) so it can be
/// nested: [`render_module_markdown`] renders each of its functions one level deeper.
fn entry_markdown(entry: &HelpEntry, level: usize) -> String {
    let h = "#".repeat(level);
    let sub_h = "#".repeat(level + 1);
    let mut out = String::new();

    let params = entry
        .params
        .iter()
        .map(|p| format!("{}: {}", p.label(), p.type_name))
        .collect::<Vec<_>>()
        .join(", ");
    let _ = writeln!(out, "{h} `{}` ({})", entry.name, entry.kind);
    let _ = writeln!(out, "\n`{}({}): {}`", entry.name, params, entry.returns);

    if !entry.description.is_empty() {
        let _ = writeln!(out, "\n{}", entry.description);
    }

    if !entry.aliases.is_empty() {
        let aliases = entry
            .aliases
            .iter()
            .map(|alias| format!("`{alias}`"))
            .collect::<Vec<_>>();
        let _ = writeln!(out, "\n**Aliases:** {}", aliases.join(", "));
    }

    if let Some(module) = &entry.related_module {
        let _ = writeln!(
            out,
            "\n**Module:** `import \"{module}\" | {module}::{}(...)`",
            entry.name
        );
    }

    if let Some(capability) = &entry.capability {
        let _ = writeln!(
            out,
            "\n**Capability:** requires the `{capability}` feature (not available via the hosted Web API/playground)"
        );
    }

    if !entry.examples.is_empty() {
        let _ = writeln!(out, "\n{sub_h} Examples");
        for example in &entry.examples {
            let _ = writeln!(
                out,
                "\n```mq\n{}\n```\n\nOutput:\n\n```\n{}\n```",
                example.code, example.expected
            );
        }
    }

    out
}

/// Renders a single entry as Markdown, e.g. queryable with mq itself via
/// `mq help <name> --markdown | mq 'select(.code.lang == "mq")'`.
pub fn render_markdown(entry: &HelpEntry) -> String {
    entry_markdown(entry, 2)
}

/// Renders a module overview as Markdown: its header doc, examples, and the full doc for
/// each function it defines (one heading level deeper, so `mq`'s own `section` module can
/// pull out any single function's docs by title).
pub fn render_module_markdown(module: &HelpModule) -> String {
    let mut out = String::new();

    let _ = writeln!(out, "# `{}` (module)", module.name);

    if !module.description.is_empty() {
        let _ = writeln!(out, "\n{}", module.description);
    }

    let _ = writeln!(
        out,
        "\n**Usage:** `import \"{}\" | {}::<function>(...)`",
        module.name, module.name
    );

    if !module.examples.is_empty() {
        let _ = writeln!(out, "\n## Examples");
        for example in &module.examples {
            let _ = writeln!(
                out,
                "\n```mq\n{}\n```\n\nOutput:\n\n```\n{}\n```",
                example.code, example.expected
            );
        }
    }

    if !module.functions.is_empty() {
        let _ = writeln!(out, "\n## Functions");
        for f in &module.functions {
            let _ = writeln!(out, "\n{}", entry_markdown(f, 3));
        }
    }

    out
}

/// Entries matching `word` (case-insensitive), best first: exact name, name prefix, name
/// substring, then whole-word description match. Ties are sorted by name.
pub fn search(word: &str) -> Vec<HelpEntry> {
    let word = word.to_lowercase();
    let mut hits: Vec<(SearchRank, HelpEntry)> = all_entries()
        .into_iter()
        .filter_map(|e| {
            let rank = search_rank(&e, &word)?;
            Some((rank, e))
        })
        .collect();
    hits.sort_by(|(a_rank, a), (b_rank, b)| a_rank.cmp(b_rank).then_with(|| a.name.cmp(&b.name)));
    hits.into_iter().map(|(_, e)| e).collect()
}

/// How a search word matched an entry. Variants are ordered best first, so the derived `Ord`
/// is the result order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SearchRank {
    ExactName,
    NamePrefix,
    NameSubstring,
    DescriptionWord,
}

fn search_rank(entry: &HelpEntry, word: &str) -> Option<SearchRank> {
    let qualified = entry.related_module.as_ref().map(|m| format!("{m}::{}", entry.name));
    let names = std::iter::once(&entry.name)
        .chain(&qualified)
        .chain(&entry.aliases)
        .map(|n| n.to_lowercase())
        .collect::<Vec<_>>();
    if names.iter().any(|n| n == word) {
        Some(SearchRank::ExactName)
    } else if names.iter().any(|n| n.starts_with(word)) {
        Some(SearchRank::NamePrefix)
    } else if names.iter().any(|n| n.contains(word)) {
        Some(SearchRank::NameSubstring)
    } else if contains_word(&entry.description.to_lowercase(), word) {
        Some(SearchRank::DescriptionWord)
    } else {
        None
    }
}

/// Whether `word` occurs in `text` not adjacent to another word character, so `map` does not
/// match `maps`.
fn contains_word(text: &str, word: &str) -> bool {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(word)
        .any(|(i, m)| !text[..i].ends_with(is_word) && !text[i + m.len()..].starts_with(is_word))
}

/// One search result line: `signature  first sentence`, with the signature padded to
/// `name_width`. A module function is prefixed with `module::`, and the first occurrence of
/// `word` in the name is highlighted when `highlight` is set.
pub fn render_summary(entry: &HelpEntry, word: &str, name_width: usize, highlight: bool) -> String {
    let (name, params) = search_display_parts(entry);
    let padding = " ".repeat(name_width.saturating_sub(name.chars().count() + params.chars().count()));
    let shown = match name.to_lowercase().find(&word.to_lowercase()) {
        Some(i) if highlight && name.is_char_boundary(i) && name.is_char_boundary(i + word.len()) => format!(
            "{}{}{}",
            &name[..i],
            name[i..i + word.len()].yellow().bold(),
            &name[i + word.len()..]
        ),
        _ => name,
    };
    let description = entry.description.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("{shown}{params}{padding}  {}", first_sentence(&description))
        .trim_end()
        .to_string()
}

/// Display width of the signature column for `entries`, to align [`render_summary`] lines.
pub fn summary_name_width(entries: &[HelpEntry]) -> usize {
    entries
        .iter()
        .map(|e| {
            let (name, params) = search_display_parts(e);
            name.chars().count() + params.chars().count()
        })
        .max()
        .unwrap_or(0)
}

/// Qualified name and parameter list without types (`(v, f)`); selectors have no list.
fn search_display_parts(entry: &HelpEntry) -> (String, String) {
    let name = match &entry.related_module {
        Some(m) => format!("{m}::{}", entry.name),
        None => entry.name.clone(),
    };
    let params = if entry.kind == "function" {
        let names = entry.params.iter().map(HelpParam::label).collect::<Vec<_>>();
        format!("({})", names.join(", "))
    } else {
        String::new()
    };
    (name, params)
}

/// Up to the first `. ` followed by an uppercase letter, so `e.g. x` does not end a sentence.
fn first_sentence(text: &str) -> &str {
    let end = text
        .match_indices(". ")
        .find(|(i, _)| text[i + 2..].starts_with(|c: char| c.is_uppercase()))
        .map_or(text.len(), |(i, _)| i);
    text[..end].trim_end_matches('.')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_param_shown_as_optional() {
        let entry = lookup("slugify").into_iter().next().expect("slugify is documented");
        assert!(entry.params[1].optional);
        assert!(render_human(&entry).contains("separator?: dynamic"));
    }

    #[test]
    fn test_first_sentence_skips_abbreviations() {
        assert_eq!(
            first_sentence("Parses a date (e.g. today). Then more."),
            "Parses a date (e.g. today)"
        );
        assert_eq!(first_sentence("Only one."), "Only one");
    }

    #[test]
    fn test_search_ranks_exact_then_prefix_then_substring() {
        let names: Vec<_> = search("map").into_iter().map(|e| e.name).collect();
        assert_eq!(names[0], "map");
        let pos = |n: &str| names.iter().position(|x| x == n).unwrap();
        assert!(pos("map_values") < pos("flat_map"));
    }

    #[test]
    fn test_search_matches_module_qualified_name() {
        let has = |q: &str| {
            search(q)
                .iter()
                .any(|e| e.name == "constant_fill" && e.related_module.as_deref() == Some("csv"))
        };
        assert!(has("csv"));
        assert!(has("csv::constant_fill"));
    }

    #[test]
    fn test_qualified_names_include_same_named_module_function() {
        assert!(qualified_names().contains(&"section::section".to_string()));
    }

    #[test]
    fn test_render_summary_plain_has_no_escapes() {
        let entry = lookup("map").into_iter().find(|e| e.kind == "function").unwrap();
        colored::control::set_override(true);
        let plain = render_summary(&entry, "map", 0, false);
        colored::control::unset_override();
        assert!(!plain.contains('\x1b'));
    }

    #[test]
    fn test_contains_word_respects_boundaries() {
        assert!(contains_word("applies map to each", "map"));
        assert!(contains_word("(map)", "map"));
        assert!(!contains_word("maps over", "map"));
        assert!(!contains_word("a bitmap", "map"));
    }

    #[test]
    fn test_lookup_native_function() {
        let entries = lookup("map");
        assert!(entries.iter().any(|e| e.kind == "function" && e.name == "map"));
    }

    #[test]
    fn test_lookup_selector_without_dot() {
        let entries = lookup("h1");
        assert!(entries.iter().any(|e| e.kind == "selector" && e.name == ".h1"));
    }

    #[test]
    fn test_lookup_selector_with_dot() {
        let entries = lookup(".h1");
        assert!(entries.iter().any(|e| e.kind == "selector" && e.name == ".h1"));
    }

    #[test]
    fn test_lookup_qualified_disambiguates_module_and_function() {
        // `section` names both the module and a function defined inside it.
        let qualified = lookup("section::section");
        assert!(
            qualified
                .iter()
                .any(|e| e.name == "section" && e.related_module.as_deref() == Some("section"))
        );
    }

    #[test]
    fn test_lookup_module_finds_section_and_table() {
        let section = lookup_module("section").expect("section module should be documented");
        assert!(!section.description.is_empty());
        assert!(section.functions.iter().any(|f| f.name == "section"));

        let table = lookup_module("table").expect("table module should be documented");
        assert!(!table.description.is_empty());
        assert!(table.functions.iter().any(|f| f.name == "tables"));
    }

    #[test]
    fn test_lookup_module_unknown_returns_none() {
        assert!(lookup_module("definitely_not_a_real_module").is_none());
    }

    #[test]
    fn test_render_markdown_headed_at_h2_with_mq_fenced_examples() {
        let entry = lookup("map").into_iter().find(|e| e.kind == "function").unwrap();
        let md = render_markdown(&entry);
        assert!(md.starts_with("## `map` (function)"));
        assert!(md.contains("```mq\n"));
        assert!(md.contains("Output:\n\n```\n"));
    }

    #[test]
    fn test_render_module_markdown_nests_functions_one_level_deeper() {
        let module = lookup_module("section").unwrap();
        let md = render_module_markdown(&module);
        assert!(md.starts_with("# `section` (module)"));
        assert!(md.contains("## Functions"));
        // Each function is nested one level deeper than the module's own `#`/`##` headings.
        assert!(md.contains("### `section` (function)"));
        assert!(md.contains("#### Examples"));
    }

    #[test]
    fn test_suggest_typo_includes_module_names() {
        assert_eq!(suggest("sction"), Some("section".to_string()));
    }

    #[test]
    fn test_lookup_unknown_returns_empty() {
        assert!(lookup("definitely_not_a_real_function_name").is_empty());
    }

    #[test]
    fn test_lookup_module_function_has_related_module() {
        let entries = lookup("csv_parse");
        assert!(entries.iter().any(|e| e.related_module.as_deref() == Some("csv")));
    }

    #[test]
    fn test_all_names_contains_known_symbols() {
        let names = all_names();
        assert!(names.contains(&"map".to_string()));
        assert!(names.contains(&".h1".to_string()));
    }

    #[test]
    fn test_suggest_typo() {
        assert_eq!(suggest("mpa"), Some("map".to_string()));
    }

    /// Dict field order isn't guaranteed (a real fix belongs in `RuntimeValue::Dict`); sorts
    /// each top-level `{...}`'s entries so doc-example comparisons aren't order-flaky.
    fn normalize_dict_order(s: &str) -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some(start) = rest.find('{') {
            out.push_str(&rest[..start]);
            let Some(len) = matching_brace(&rest[start..]) else {
                out.push_str(&rest[start..]);
                return out;
            };
            let end = start + len;
            let mut entries = split_top_level(&rest[start + 1..end]);
            entries.sort_unstable();
            out.push('{');
            out.push_str(&entries.join(", "));
            out.push('}');
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        out
    }

    /// Byte offset (into `s`) of the `}` matching the `{` at `s`'s start, skipping quotes.
    fn matching_brace(s: &str) -> Option<usize> {
        let mut depth = 0i32;
        let mut in_string = false;
        let mut chars = s.char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => in_string = !in_string,
                '\\' if in_string => {
                    chars.next();
                }
                '{' if !in_string => depth += 1,
                '}' if !in_string => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn split_top_level(s: &str) -> Vec<&str> {
        let mut parts = Vec::new();
        let mut start = 0;
        let mut depth = 0i32;
        let mut in_string = false;
        let mut chars = s.char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => in_string = !in_string,
                '\\' if in_string => {
                    chars.next();
                }
                '{' | '[' if !in_string => depth += 1,
                '}' | ']' if !in_string => depth -= 1,
                ',' if !in_string && depth == 0 => {
                    parts.push(s[start..i].trim());
                    start = i + 1;
                }
                _ => {}
            }
        }
        parts.push(s[start..].trim());
        parts
    }

    /// Stub for the `test_now_ms` host function that the `test` module expects from the test runner.
    fn register_test_clock<IO: mq_lang::Io>(engine: &mq_lang::Engine<mq_lang::DefaultModuleResolver, IO>) {
        engine.register_fn("test_now_ms", || -> Result<i64, mq_lang::HostFunctionError> { Ok(0) });
    }

    /// Engine for `file-io` examples: the default engine denies all filesystem access, so
    /// these run against an in-memory filesystem seeded with the files the examples name
    /// (`hello.txt`, and a `docs/` tree for `walk_files`), with read and write granted the
    /// way `--allow-read`/`--allow-write` grant them on the CLI.
    fn file_example_engine() -> mq_lang::Engine<mq_lang::DefaultModuleResolver, mq_lang::SandboxedIo<mq_lang::MemIo>> {
        let mem = mq_lang::MemIo::default()
            .with_file("hello.txt", "hello")
            .with_file("docs/a.md", "# A")
            .with_file("docs/b.txt", "b")
            .with_file("docs/sub/c.md", "# C");
        // `read_dir` only surfaces directories made through `create_dir_all`, so register
        // the subdirectory the seeded files live in.
        mq_lang::Io::create_dir_all(&mem, std::path::Path::new("docs/sub")).expect("seed docs/sub");
        let io = mq_lang::Shared::new(mq_lang::SandboxedIo::new(mem).allow_read(true).allow_write(true));
        let mut engine = mq_lang::Engine::with_default_io(io);
        register_test_clock(&engine);
        engine.load_builtin_module();
        engine
    }

    /// Whether the examples need the in-memory filesystem above.
    fn needs_file_example_engine(name: &str) -> bool {
        // load_markdown is defined in builtin.mq, so it has no native capability entry.
        name == "load_markdown"
            || BUILTIN_DOC
                .function(name)
                .is_some_and(|doc| doc.capability == Some("file-io"))
    }

    /// Every example shown by `mq help` is a real, runnable snippet; this evaluates each
    /// one through the actual engine and checks it against its recorded `expected` output,
    /// so a stale/wrong example fails CI instead of silently misleading a reader.
    #[test]
    fn test_doc_examples_are_correct() {
        let mut failures = Vec::new();

        for entry in all_entries() {
            for example in &entry.examples {
                // A capability-gated function is absent from builds without its feature;
                // its examples are still type-checked by `mq-check`, so skip evaluating
                // them here instead of failing on an unregistered name.
                if BUILTIN_DOC
                    .function(&entry.name)
                    .is_some_and(|doc| doc.capability.is_some())
                    && !mq_lang::is_builtin_function(&entry.name)
                {
                    continue;
                }
                let result = if needs_file_example_engine(&entry.name) {
                    let mut engine = file_example_engine();
                    let input = vec![mq_lang::RuntimeValue::NONE].into_iter();
                    engine.eval(&example.code, input)
                } else {
                    let mut engine = mq_lang::DefaultEngine::default();
                    register_test_clock(&engine);
                    engine.load_builtin_module();
                    let input = vec![mq_lang::RuntimeValue::NONE].into_iter();
                    engine.eval(&example.code, input)
                };
                match result {
                    Ok(values) => {
                        let mut rendered = values.into_iter().map(|v| v.to_string()).collect::<Vec<_>>().join(", ");
                        if cfg!(windows) && entry.name == "path_join" {
                            rendered = rendered.replace('\\', "/");
                        }
                        if normalize_dict_order(&rendered) != normalize_dict_order(&example.expected) {
                            failures.push(format!(
                                "{} `{}`: expected `{}`, got `{}`",
                                entry.name, example.code, example.expected, rendered
                            ));
                        }
                    }
                    Err(e) => {
                        failures.push(format!("{} `{}`: eval error: {}", entry.name, example.code, e));
                    }
                }
            }
        }

        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    /// Same guarantee as `test_doc_examples_are_correct`, for module-level header examples.
    #[test]
    fn test_module_doc_examples_are_correct() {
        let mut failures = Vec::new();

        for module in all_modules() {
            for example in &module.examples {
                let mut engine = mq_lang::DefaultEngine::default();
                register_test_clock(&engine);
                engine.load_builtin_module();
                let input = vec![mq_lang::RuntimeValue::NONE].into_iter();
                match engine.eval(&example.code, input) {
                    Ok(values) => {
                        let rendered = values.into_iter().map(|v| v.to_string()).collect::<Vec<_>>().join(", ");
                        if normalize_dict_order(&rendered) != normalize_dict_order(&example.expected) {
                            failures.push(format!(
                                "{} `{}`: expected `{}`, got `{}`",
                                module.name, example.code, example.expected, rendered
                            ));
                        }
                    }
                    Err(e) => {
                        failures.push(format!("{} `{}`: eval error: {}", module.name, example.code, e));
                    }
                }
            }
        }

        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }
}
