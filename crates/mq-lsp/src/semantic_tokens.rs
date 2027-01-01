use crate::lock::RwLockExt;
use std::sync::Arc;
use std::sync::RwLock;

use itertools::Itertools;
use tower_lsp_server::ls_types::{self, SemanticToken, SemanticTokenModifier, SemanticTokenType};
use url::Url;

use crate::position::{LineIndex, lsp_range};

pub(crate) fn response(hir: Arc<RwLock<mq_hir::Hir>>, url: Url, lines: Option<&LineIndex>) -> Vec<SemanticToken> {
    let mut pre_line = 0;
    let mut pre_start = 0;

    let hir_guard = hir.read_recover();
    let source_id = hir_guard.source_by_url(&url);
    let symbols = source_id
        .map(|source_id| hir_guard.find_symbols_in_source(source_id))
        .unwrap_or_default();

    let mut semantic_tokens = Vec::with_capacity(symbols.len());

    for symbol in symbols.into_iter().sorted_by_key(|symbol| symbol.source.text_range) {
        for (range, _) in &symbol.doc {
            let line = range.start.line - 1_u32;
            let range = lsp_range(lines, *range);
            // The doc range starts after the `#`, which is one UTF-16 unit.
            let start = range.start.character - 1;
            let length = range.end.character - start;
            let token_type = token_type(ls_types::SemanticTokenType::COMMENT);

            if line.checked_sub(pre_line).is_none() {
                continue;
            }

            let delta_line = line - pre_line;
            let delta_start = if delta_line == 0 { start - pre_start } else { start };

            pre_line = line;
            pre_start = start;

            semantic_tokens.push(ls_types::SemanticToken {
                delta_line,
                delta_start,
                length,
                token_type,
                token_modifiers_bitset: token_modifier(ls_types::SemanticTokenModifier::DOCUMENTATION),
            });
        }

        if let Some(text_range) = &symbol.source.text_range {
            let range = lsp_range(lines, *text_range);
            let line = range.start.line;
            let start = range.start.character;
            let length = if range.start.line == range.end.line {
                range.end.character - range.start.character
            } else {
                symbol
                    .value
                    .as_ref()
                    .map(|name| name.encode_utf16().count())
                    .unwrap_or_default() as u32
            };
            let token_type = match symbol.kind {
                mq_hir::SymbolKind::Argument => token_type(ls_types::SemanticTokenType::PARAMETER),
                mq_hir::SymbolKind::Assign
                | mq_hir::SymbolKind::BinaryOp
                | mq_hir::SymbolKind::UnaryOp
                | mq_hir::SymbolKind::Spread => token_type(ls_types::SemanticTokenType::OPERATOR),
                mq_hir::SymbolKind::Dict | mq_hir::SymbolKind::Boolean | mq_hir::SymbolKind::Array => {
                    token_type(ls_types::SemanticTokenType::TYPE)
                }
                mq_hir::SymbolKind::Call | mq_hir::SymbolKind::CallDynamic | mq_hir::SymbolKind::QualifiedAccess => {
                    token_type(ls_types::SemanticTokenType::METHOD)
                }

                mq_hir::SymbolKind::Else
                | mq_hir::SymbolKind::Elif
                | mq_hir::SymbolKind::Foreach
                | mq_hir::SymbolKind::If
                | mq_hir::SymbolKind::Unless
                | mq_hir::SymbolKind::Include(_)
                | mq_hir::SymbolKind::Keyword
                | mq_hir::SymbolKind::Loop
                | mq_hir::SymbolKind::None
                | mq_hir::SymbolKind::Block
                | mq_hir::SymbolKind::Try
                | mq_hir::SymbolKind::Catch
                | mq_hir::SymbolKind::Match
                | mq_hir::SymbolKind::Import(_)
                | mq_hir::SymbolKind::Module(_)
                | mq_hir::SymbolKind::While
                | mq_hir::SymbolKind::Until => token_type(ls_types::SemanticTokenType::KEYWORD),
                mq_hir::SymbolKind::Function(_) => token_type(ls_types::SemanticTokenType::FUNCTION),
                mq_hir::SymbolKind::Number => token_type(ls_types::SemanticTokenType::NUMBER),
                mq_hir::SymbolKind::Parameter => token_type(ls_types::SemanticTokenType::PARAMETER),
                mq_hir::SymbolKind::Ref => token_type(ls_types::SemanticTokenType::VARIABLE),
                mq_hir::SymbolKind::Selector(_) => token_type(ls_types::SemanticTokenType::METHOD),
                mq_hir::SymbolKind::String | mq_hir::SymbolKind::Bytes | mq_hir::SymbolKind::InterpolatedString => {
                    token_type(ls_types::SemanticTokenType::STRING)
                }
                mq_hir::SymbolKind::Variable
                | mq_hir::SymbolKind::DestructuringBinding
                | mq_hir::SymbolKind::Symbol
                | mq_hir::SymbolKind::MatchArm { .. }
                | mq_hir::SymbolKind::Pattern { .. }
                | mq_hir::SymbolKind::PatternVariable { .. }
                | mq_hir::SymbolKind::Ident => token_type(ls_types::SemanticTokenType::VARIABLE),
            };

            let delta_line = line - pre_line;
            let delta_start = if delta_line == 0 { start - pre_start } else { start };

            pre_line = line;
            pre_start = start;

            let is_builtin = hir_guard.is_builtin_symbol(&symbol);

            let mut modifiers_bitset = 0;
            if is_builtin {
                modifiers_bitset |= 1 << token_modifier(ls_types::SemanticTokenModifier::DEFAULT_LIBRARY);
            }
            if symbol.is_deprecated() {
                modifiers_bitset |= 1 << token_modifier(ls_types::SemanticTokenModifier::DEPRECATED);
            }

            semantic_tokens.push(ls_types::SemanticToken {
                delta_line,
                delta_start,
                length,
                token_type,
                token_modifiers_bitset: modifiers_bitset,
            });
        }
    }

    semantic_tokens
}

#[inline(always)]
fn token_type(token_type: ls_types::SemanticTokenType) -> u32 {
    TOKEN_TYPE.iter().position(|t| t == &token_type).unwrap() as u32
}

#[inline(always)]
fn token_modifier(token_modifier: ls_types::SemanticTokenModifier) -> u32 {
    TOKEN_MODIFIER.iter().position(|t| t == &token_modifier).unwrap() as u32
}

/// Token types advertised to clients; the index is the token type id.
pub const TOKEN_TYPE: &[ls_types::SemanticTokenType] = &[
    SemanticTokenType::COMMENT,
    SemanticTokenType::FUNCTION,
    SemanticTokenType::KEYWORD,
    SemanticTokenType::METHOD,
    SemanticTokenType::MODIFIER,
    SemanticTokenType::NUMBER,
    SemanticTokenType::OPERATOR,
    SemanticTokenType::PARAMETER,
    SemanticTokenType::PROPERTY,
    SemanticTokenType::STRING,
    SemanticTokenType::TYPE,
    SemanticTokenType::VARIABLE,
];

/// Token modifiers advertised to clients; the index is the modifier bit.
pub const TOKEN_MODIFIER: &[ls_types::SemanticTokenModifier] = &[
    SemanticTokenModifier::DEFINITION,
    SemanticTokenModifier::DEFAULT_LIBRARY,
    SemanticTokenModifier::DOCUMENTATION,
    SemanticTokenModifier::DEPRECATED,
];
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_response_uses_utf16_columns_after_non_bmp_characters() {
        let url = Url::parse("file:///test.mq").unwrap();
        let mut hir = mq_hir::Hir::default();
        let code = "\"😀\" | upcase(\"a\")";
        hir.add_code(Some(url.clone()), code);
        let lines = LineIndex::new(Arc::new(code.to_string()));

        let tokens = response(Arc::new(RwLock::new(hir)), url, Some(&lines));

        // `"😀"` is 4 UTF-16 units (3 characters), so `upcase` starts at column 7.
        let starts: Vec<u32> = tokens
            .iter()
            .scan(0, |start, token| {
                *start += token.delta_start;
                Some(*start)
            })
            .collect();
        assert_eq!(tokens[0].length, 4);
        assert!(starts.contains(&7), "{starts:?}");
    }

    #[test]
    fn test_token_type() {
        assert_eq!(token_type(SemanticTokenType::KEYWORD), 2);
        assert_eq!(token_type(SemanticTokenType::STRING), 9);
        assert_eq!(token_type(SemanticTokenType::FUNCTION), 1);
    }

    #[test]
    fn test_token_modifier() {
        assert_eq!(token_modifier(SemanticTokenModifier::DEFINITION), 0);
        assert_eq!(token_modifier(SemanticTokenModifier::DEFAULT_LIBRARY), 1);
        assert_eq!(token_modifier(SemanticTokenModifier::DOCUMENTATION), 2);
        assert_eq!(token_modifier(SemanticTokenModifier::DEPRECATED), 3);
    }

    #[test]
    fn test_response_empty() {
        let hir = Arc::new(RwLock::new(mq_hir::Hir::default()));
        let url = Url::parse("file:///test.mq").unwrap();

        let tokens = response(hir, url, None);
        assert!(tokens.is_empty());
    }

    #[test]
    fn test_response_with_symbols() {
        let mut hir = mq_hir::Hir::default();
        let url = Url::parse("file:///test.mq").unwrap();

        hir.add_code(
            Some(url.clone()),
            "let val1 = 1 | def func1(): 1; def func2(): \"2\"; def func3(x): x; def func4(): false; | .h | func1() | func2() | func3(1) | func4()",
        );

        let hir = Arc::new(RwLock::new(hir));
        let tokens = response(hir, url, None);

        assert_eq!(tokens.len(), 22);
    }

    #[test]
    fn test_response_with_comment() {
        let mut hir = mq_hir::Hir::default();
        let url = Url::parse("file:///test.mq").unwrap();

        hir.add_code(Some(url.clone()), "# This is a comment\ndef func1(): 1;");

        let hir = Arc::new(RwLock::new(hir));
        let tokens = response(hir, url, None);

        assert_eq!(tokens.len(), 4);

        assert_eq!(tokens[0].token_type, token_type(SemanticTokenType::COMMENT));
        assert_eq!(
            tokens[0].token_modifiers_bitset,
            token_modifier(SemanticTokenModifier::DOCUMENTATION)
        );
    }

    #[test]
    fn test_response_with_deprecated_function() {
        let mut hir = mq_hir::Hir::default();
        let url = Url::parse("file:///test.mq").unwrap();

        // Create a deprecated function
        hir.add_code(
            Some(url.clone()),
            "# deprecated: This function is no longer supported\ndef old_func(): 1;",
        );

        let hir = Arc::new(RwLock::new(hir));
        let tokens = response(hir, url, None);

        // Should have tokens for comment and function definition
        assert!(tokens.len() >= 2, "Should have at least comment and function tokens");

        // Find the function token (should be the one with FUNCTION type)
        let func_token = tokens
            .iter()
            .find(|t| t.token_type == token_type(SemanticTokenType::FUNCTION));
        assert!(func_token.is_some(), "Should have a function token");

        // Check that the function token has the DEPRECATED modifier
        let func_token = func_token.unwrap();
        let deprecated_bit = 1 << token_modifier(SemanticTokenModifier::DEPRECATED);
        assert_ne!(
            func_token.token_modifiers_bitset & deprecated_bit,
            0,
            "Function token should have DEPRECATED modifier"
        );
    }
}
