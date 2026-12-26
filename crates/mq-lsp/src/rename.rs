use crate::lock::RwLockExt;
use std::sync::RwLock;
use std::{collections::HashMap, sync::Arc};

use bimap::BiMap;
use tower_lsp_server::ls_types::{self, Position, PrepareRenameResponse, Range, TextEdit, WorkspaceEdit};
use url::Url;

use crate::uri::to_uri;

fn to_range(text_range: mq_syntax::Range) -> Range {
    Range::new(
        Position::new(text_range.start.line - 1, text_range.start.column - 1),
        Position::new(text_range.end.line - 1, text_range.end.column - 1),
    )
}

/// Only user-declared names can be renamed, not keywords or literals.
fn is_renamable(symbol: &mq_hir::Symbol) -> bool {
    symbol.is_function()
        || symbol.is_variable()
        || symbol.is_parameter()
        || symbol.is_pattern_variable()
        || symbol.is_module()
}

/// Validates that the symbol at `position` can be renamed, without performing the rename itself.
///
/// Returns the range of the identifier under the cursor together with its current text as a
/// placeholder, so clients can reject the rename (or seed their input box) before the user commits
/// to a new name. Mirrors the eligibility checks in [`response`]: no symbol at the position,
/// builtin symbols, and unresolved references are all rejected here.
pub(crate) fn prepare(hir: Arc<RwLock<mq_hir::Hir>>, url: Url, position: Position) -> Option<PrepareRenameResponse> {
    let hir_guard = hir.read_recover();
    let source = hir_guard.source_by_url(&url)?;

    let (symbol_id, symbol) = hir_guard.find_symbol_in_position(
        source,
        mq_syntax::Position::new(position.line + 1, position.character + 1),
    )?;

    if hir_guard.is_builtin_symbol(&symbol) {
        return None;
    }

    let def_id = match symbol.kind {
        mq_hir::SymbolKind::Call
        | mq_hir::SymbolKind::Ref
        | mq_hir::SymbolKind::CallDynamic
        | mq_hir::SymbolKind::Argument
        | mq_hir::SymbolKind::QualifiedAccess => hir_guard.resolve_reference_symbol(symbol_id)?,
        _ => symbol_id,
    };

    let def_symbol = hir_guard.symbol(def_id)?;
    if hir_guard.is_builtin_symbol(def_symbol) {
        return None;
    }

    if !is_renamable(def_symbol) {
        return None;
    }

    let text_range = symbol.source.text_range?;
    let placeholder = symbol.value.map(|v| v.to_string()).unwrap_or_default();

    Some(PrepareRenameResponse::RangeWithPlaceholder {
        range: to_range(text_range),
        placeholder,
    })
}

/// Renames the symbol at `position` and all of its references, across every
/// source file the HIR knows about.
///
/// Returns `Err` with a message when `new_name` is not a valid identifier or collides with
/// another declaration in the same scope.
pub(crate) fn response(
    hir: Arc<RwLock<mq_hir::Hir>>,
    url: Url,
    position: Position,
    new_name: &str,
    source_map: &BiMap<String, mq_hir::SourceId>,
) -> Result<Option<WorkspaceEdit>, String> {
    if !mq_lang::is_valid_ident(new_name) {
        return Err(format!("`{new_name}` is not a valid identifier"));
    }
    rename(hir, url, position, new_name, source_map)
}

fn rename(
    hir: Arc<RwLock<mq_hir::Hir>>,
    url: Url,
    position: Position,
    new_name: &str,
    source_map: &BiMap<String, mq_hir::SourceId>,
) -> Result<Option<WorkspaceEdit>, String> {
    let hir_guard = hir.read_recover();
    let Some(source) = hir_guard.source_by_url(&url) else {
        return Ok(None);
    };

    let Some((symbol_id, symbol)) = hir_guard.find_symbol_in_position(
        source,
        mq_syntax::Position::new(position.line + 1, position.character + 1),
    ) else {
        return Ok(None);
    };

    // Builtin functions live outside any editable source and must not be renamed.
    if hir_guard.is_builtin_symbol(&symbol) {
        return Ok(None);
    }

    let def_id = match symbol.kind {
        mq_hir::SymbolKind::Call
        | mq_hir::SymbolKind::Ref
        | mq_hir::SymbolKind::CallDynamic
        | mq_hir::SymbolKind::Argument
        | mq_hir::SymbolKind::QualifiedAccess => match hir_guard.resolve_reference_symbol(symbol_id) {
            Some(id) => id,
            None => return Ok(None),
        },
        _ => symbol_id,
    };

    let Some(def_symbol) = hir_guard.symbol(def_id) else {
        return Ok(None);
    };
    if hir_guard.is_builtin_symbol(def_symbol) {
        return Ok(None);
    }

    if !is_renamable(def_symbol) {
        return Err(format!(
            "cannot rename `{}`",
            def_symbol.value.as_deref().unwrap_or_default()
        ));
    }

    let collides = def_symbol.value.as_deref() != Some(new_name)
        && hir_guard.find_symbols_in_scope(def_symbol.scope).iter().any(|s| {
            s.scope == def_symbol.scope
                && s.value.as_deref() == Some(new_name)
                && (s.is_function() || s.is_variable() || s.is_parameter() || s.is_pattern_variable() || s.is_module())
        });
    if collides {
        return Err(format!("`{new_name}` is already defined in this scope"));
    }

    let mut symbols_to_rename = vec![(def_id, def_symbol.clone())];
    symbols_to_rename.extend(hir_guard.references(def_id));

    let mut changes: HashMap<ls_types::Uri, Vec<TextEdit>> = HashMap::new();

    for (_, symbol) in symbols_to_rename {
        let Some(text_range) = symbol.source.text_range else {
            continue;
        };
        let Some(source_id) = symbol.source.source_id else {
            continue;
        };
        let Some(file_url) = source_map.get_by_right(&source_id) else {
            continue;
        };
        let Some(uri) = Url::parse(file_url).ok().as_ref().and_then(to_uri) else {
            continue;
        };

        changes.entry(uri).or_default().push(TextEdit {
            range: to_range(text_range),
            new_text: new_name.to_string(),
        });
    }

    Ok(if changes.is_empty() {
        None
    } else {
        Some(WorkspaceEdit {
            changes: Some(changes),
            ..Default::default()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mq_hir::Hir;

    fn setup(code: &str) -> (Arc<RwLock<Hir>>, Url, BiMap<String, mq_hir::SourceId>) {
        let mut hir = Hir::default();
        let url = Url::parse("file:///test.mq").unwrap();
        let (source_id, _, _) = hir.add_code(Some(url.clone()), code);

        let mut source_map = BiMap::new();
        source_map.insert(url.to_string(), source_id);

        (Arc::new(RwLock::new(hir)), url, source_map)
    }

    #[test]
    fn test_rename_function_and_call_sites() {
        let code = "def func1(): 1; | func1()";
        let (hir, url, source_map) = setup(code);

        let result = response(hir, url, Position::new(0, 5), "renamed", &source_map).unwrap();

        assert!(result.is_some());
        let edit = result.unwrap();
        let edits = edit.changes.unwrap().into_values().next().unwrap();
        assert_eq!(edits.len(), 2);
        assert!(edits.iter().all(|e| e.new_text == "renamed"));
    }

    #[test]
    fn test_rename_from_call_site() {
        let code = "def func1(): 1; | func1()";
        let (hir, url, source_map) = setup(code);

        let result = response(hir, url, Position::new(0, 20), "renamed", &source_map).unwrap();

        assert!(result.is_some());
        let edit = result.unwrap();
        let edits = edit.changes.unwrap().into_values().next().unwrap();
        assert_eq!(edits.len(), 2);
    }

    #[test]
    fn test_no_rename_for_builtin() {
        let code = "\"hello\" | len";
        let (hir, url, source_map) = setup(code);

        let result = response(hir, url, Position::new(0, 11), "renamed", &source_map).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_no_rename_when_no_symbol_at_position() {
        let (hir, url, source_map) = setup("let x = 1");
        let result = response(hir, url, Position::new(5, 5), "renamed", &source_map).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_rename_variable_from_definition() {
        let code = "let val1 = 1 | val1";
        let (hir, url, source_map) = setup(code);

        let result = response(hir, url, Position::new(0, 5), "renamed_val", &source_map).unwrap();

        assert!(result.is_some());
        let edits = result.unwrap().changes.unwrap().into_values().next().unwrap();
        assert_eq!(edits.len(), 2);
        assert!(edits.iter().all(|e| e.new_text == "renamed_val"));
    }

    #[test]
    fn test_rename_variable_from_usage() {
        let code = "let val1 = 1 | val1";
        let (hir, url, source_map) = setup(code);

        let result = response(hir, url, Position::new(0, 16), "renamed_val", &source_map).unwrap();

        assert!(result.is_some());
        let edits = result.unwrap().changes.unwrap().into_values().next().unwrap();
        assert_eq!(edits.len(), 2);
    }

    #[test]
    fn test_rename_function_parameter_renames_only_within_function_scope() {
        let code = "def func1(x): x + 1;";
        let (hir, url, source_map) = setup(code);

        let result = response(hir, url, Position::new(0, 10), "renamed_param", &source_map).unwrap();

        assert!(result.is_some());
        let edits = result.unwrap().changes.unwrap().into_values().next().unwrap();
        // Parameter declaration + the one usage in the function body.
        assert_eq!(edits.len(), 2);
        assert!(edits.iter().all(|e| e.new_text == "renamed_param"));
    }

    #[test]
    fn test_rename_definition_with_no_call_sites_renames_only_the_definition() {
        let code = "def unused_func(): 1;";
        let (hir, url, source_map) = setup(code);

        let result = response(hir, url, Position::new(0, 5), "renamed_unused", &source_map).unwrap();

        assert!(result.is_some());
        let edits = result.unwrap().changes.unwrap().into_values().next().unwrap();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].new_text, "renamed_unused");
    }

    #[test]
    fn test_no_rename_for_unresolved_call() {
        let code = "totally_unknown_fn()";
        let (hir, url, source_map) = setup(code);

        let result = response(hir, url, Position::new(0, 5), "renamed", &source_map).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_cross_source_rename_via_include_updates_both_files() {
        let mut hir = Hir::default();
        let main_url = Url::parse("file:///main.mq").unwrap();
        let (main_source_id, _, _) =
            hir.add_code(Some(main_url.clone()), "include \"csv\" | csv_parse(\"a,b\", false)");

        // Resolving the `include` eagerly lowers the module's source into the same
        // HIR under its own synthetic source/url (see hir/lower.rs::add_include_expr).
        let module_source_id = hir
            .symbols()
            .find_map(|(_, symbol)| match symbol.kind {
                mq_hir::SymbolKind::Include(module_source_id) => Some(module_source_id),
                _ => None,
            })
            .expect("expected an Include symbol for the csv module");
        let module_url = hir.url_by_source(&module_source_id).unwrap().clone();

        let mut source_map = BiMap::new();
        source_map.insert(main_url.to_string(), main_source_id);
        source_map.insert(module_url.to_string(), module_source_id);

        let result = response(
            Arc::new(RwLock::new(hir)),
            main_url.clone(),
            Position::new(0, 18),
            "csv_load",
            &source_map,
        )
        .unwrap();

        assert!(result.is_some());
        let changes = result.unwrap().changes.unwrap();
        // The call site (main.mq) and the definition (the csv module source) both get an edit.
        assert_eq!(changes.len(), 2);
        for edits in changes.values() {
            assert_eq!(edits.len(), 1);
            assert_eq!(edits[0].new_text, "csv_load");
        }
    }

    #[test]
    fn test_prepare_rename_returns_range_and_placeholder() {
        let code = "def func1(): 1; | func1()";
        let (hir, url, _) = setup(code);

        let result = prepare(hir, url, Position::new(0, 5));

        match result {
            Some(PrepareRenameResponse::RangeWithPlaceholder { placeholder, .. }) => {
                assert_eq!(placeholder, "func1");
            }
            other => panic!("expected RangeWithPlaceholder, got {other:?}"),
        }
    }

    #[test]
    fn test_prepare_rename_rejects_keyword() {
        let (hir, url, _) = setup("let x = 1 | x");
        assert!(prepare(hir, url, Position::new(0, 1)).is_none());
    }

    #[rstest::rstest]
    #[case("let x = 1 | x", 1)]
    #[case("def f(): 1; | f()", 1)]
    #[case("if (true): 1 else: 2", 1)]
    #[case("let x = 1 | x", 8)]
    fn test_rename_rejects_non_identifier(#[case] code: &str, #[case] col: u32) {
        let (hir, url, source_map) = setup(code);
        assert!(response(hir, url, Position::new(0, col), "renamed", &source_map).is_err());
    }

    #[test]
    fn test_prepare_rename_rejects_builtin() {
        let code = "\"hello\" | len";
        let (hir, url, _) = setup(code);

        let result = prepare(hir, url, Position::new(0, 11));
        assert!(result.is_none());
    }

    #[test]
    fn test_prepare_rename_rejects_no_symbol_at_position() {
        let (hir, url, _) = setup("let x = 1");

        let result = prepare(hir, url, Position::new(5, 5));
        assert!(result.is_none());
    }

    #[test]
    fn test_prepare_rename_rejects_unresolved_call() {
        let code = "totally_unknown_fn()";
        let (hir, url, _) = setup(code);

        let result = prepare(hir, url, Position::new(0, 5));
        assert!(result.is_none());
    }

    #[test]
    fn test_rename_skips_sources_missing_from_source_map() {
        let mut hir = Hir::default();
        let main_url = Url::parse("file:///main.mq").unwrap();
        let (main_source_id, _, _) =
            hir.add_code(Some(main_url.clone()), "include \"csv\" | csv_parse(\"a,b\", false)");

        // Only the main file is tracked; the module's synthetic source is not in source_map,
        // mirroring a real session where that file was never opened in the editor.
        let mut source_map = BiMap::new();
        source_map.insert(main_url.to_string(), main_source_id);

        let result = response(
            Arc::new(RwLock::new(hir)),
            main_url.clone(),
            Position::new(0, 18),
            "csv_load",
            &source_map,
        )
        .unwrap();

        assert!(result.is_some());
        let changes = result.unwrap().changes.unwrap();
        // Only the call site we can map back to a tracked URL gets an edit.
        assert_eq!(changes.len(), 1);
        let edits = changes.into_values().next().unwrap();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].new_text, "csv_load");
    }

    #[rstest::rstest]
    #[case("1bad name")]
    #[case("def")]
    #[case("let")]
    #[case("a-b")]
    #[case("")]
    #[case("true")]
    fn test_rename_rejects_invalid_name(#[case] new_name: &str) {
        let (hir, url, source_map) = setup("def func1(): 1; | func1()");
        assert!(response(hir, url, Position::new(0, 5), new_name, &source_map).is_err());
    }

    #[test]
    fn test_rename_rejects_collision_with_existing_function() {
        let (hir, url, source_map) = setup("def twice(): 2; | def func1(): 1; | func1()");
        let err = response(hir, url, Position::new(0, 23), "twice", &source_map).unwrap_err();
        assert!(err.contains("already defined"), "{err}");
    }

    #[test]
    fn test_rename_to_same_name_is_not_a_collision() {
        let (hir, url, source_map) = setup("def func1(): 1; | func1()");
        assert!(
            response(hir, url, Position::new(0, 5), "func1", &source_map)
                .unwrap()
                .is_some()
        );
    }
}
