use mq_syntax::{Arena, Lexer, LexerOptions, TOP_LEVEL_MODULE_ID, ast::node::Expr, ast::parser::Parser};

/// A top-level `def` of a source: it spans `start..end` bytes, up to the next one.
#[derive(Debug, PartialEq)]
pub(crate) struct Definition {
    pub(crate) name: String,
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) line: u32,
}

/// The definitions of `source`, which must have nothing else at its top level.
pub(crate) fn definitions(source: &str) -> Result<Vec<Definition>, String> {
    let tokens = Lexer::new(LexerOptions::default())
        .tokenize(source, TOP_LEVEL_MODULE_ID)
        .map_err(|error| error.to_string())?;
    let mut arena = Arena::new(tokens.len());
    let program = Parser::new(tokens.iter(), &mut arena, TOP_LEVEL_MODULE_ID)
        .parse()
        .map_err(|error| error.to_string())?;
    let line_starts = std::iter::once(0)
        .chain(source.match_indices('\n').map(|(index, _)| index + 1))
        .collect::<Vec<_>>();

    let mut definitions = program
        .iter()
        .map(|node| {
            let position = arena[node.token_id].range.start;
            let Expr::Def(ident, _, _) = &node.expr else {
                return Err(format!(
                    "line {}: only `def` is allowed at the top level",
                    position.line
                ));
            };
            let line_start = line_starts[position.line as usize - 1];
            let column = source[line_start..]
                .char_indices()
                .nth(position.column as usize - 1)
                .map_or(0, |(offset, _)| offset);
            Ok(Definition {
                name: ident.name.to_string(),
                start: line_start + column,
                end: source.len(),
                line: position.line,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    for index in 1..definitions.len() {
        definitions[index - 1].end = definitions[index].start;
    }
    Ok(definitions)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::comments_and_strings("# def a\ndef b(): \"\ndef c\";\n# d\ndef e(x): x;", vec![("b", 2), ("e", 5)])]
    #[case::nested("def a():\n  def b(): 1;\n  | b()\nend\n", vec![("a", 1)])]
    #[case::same_line("def a(): \"é\"; | def b(): 2;", vec![("a", 1), ("b", 1)])]
    fn test_definitions(#[case] source: &str, #[case] expected: Vec<(&str, u32)>) {
        let found = definitions(source).unwrap();

        assert_eq!(
            found.iter().map(|d| (d.name.as_str(), d.line)).collect::<Vec<_>>(),
            expected
        );
        for definition in &found {
            assert!(source[definition.start..definition.end].starts_with("def "));
        }
    }

    #[rstest]
    #[case::statement("1 + 2")]
    #[case::unclosed("def a(")]
    fn test_definitions_rejects(#[case] source: &str) {
        assert!(definitions(source).is_err());
    }
}
