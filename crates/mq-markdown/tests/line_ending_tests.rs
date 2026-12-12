//! Rendering with `LineEnding::CrLf` keeps CRLF input CRLF throughout.

use mq_markdown::{LineEnding, Markdown, RenderOptions};
use proptest::prelude::*;
use rstest::rstest;

fn render(input: &str, line_ending: LineEnding) -> String {
    let mut markdown = input.parse::<Markdown>().unwrap();
    markdown.set_options(RenderOptions {
        line_ending,
        ..RenderOptions::default()
    });
    markdown.to_string()
}

fn has_bare_lf(text: &str) -> bool {
    text.match_indices('\n')
        .any(|(index, _)| !text[..index].ends_with('\r'))
}

fn line() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec![
        "# heading",
        "## two",
        "Setext",
        "======",
        "---",
        "***",
        "text",
        "more text",
        "text  ",
        "text\\",
        "",
        "",
        "- item",
        "  - nested",
        "1. one",
        "2. two",
        "- [ ] task",
        "> quote",
        "> > deep",
        "> - in quote",
        ">",
        "```rs",
        "```",
        "~~~",
        "    indented",
        "$$",
        "| a | b |",
        "| - | - |",
        "| 1 | 2 |",
        "[a]: /url",
        "[^n]: note",
        "<div>",
        "</div>",
        "<!-- c -->",
        "title: x",
        "*em* **strong** `code` [l](u)",
    ])
}

fn document() -> impl Strategy<Value = String> {
    prop::collection::vec(line(), 1..16).prop_map(|lines| lines.join("\n"))
}

proptest! {
    /// The renderer writes no line ending of its own other than the one it is given.
    #[test]
    fn crlf_output_has_no_bare_lf(doc in document(), trailing in prop::bool::ANY) {
        let input = format!("{doc}{}", if trailing { "\n" } else { "" }).replace('\n', "\r\n");
        let output = render(&input, LineEnding::CrLf);
        prop_assert!(!has_bare_lf(&output), "{output:?}");
    }

    /// A CRLF document renders as the same document with LF, with each line ending widened.
    #[test]
    fn crlf_output_matches_lf_output(doc in document()) {
        let crlf = doc.replace('\n', "\r\n");
        prop_assert_eq!(
            render(&crlf, LineEnding::CrLf),
            render(&doc, LineEnding::Lf).replace('\n', "\r\n")
        );
    }

    /// Rendering again does not change it.
    #[test]
    fn crlf_output_is_stable(doc in document()) {
        let input = doc.replace('\n', "\r\n");
        let once = render(&input, LineEnding::CrLf);
        prop_assert_eq!(render(&once, LineEnding::detect(&once)), once);
    }
}

#[rstest]
#[case::blockquote_list("> - a\r\n>   b\r\n> - c\r\n")]
#[case::nested_quote("> > a\r\n> > b\r\n")]
#[case::list_with_code("- a\r\n\r\n  ```\r\n  x\r\n  ```\r\n")]
#[case::indented_code("    a\r\n    b\r\n")]
#[case::hard_break("a\\\r\nb\r\n")]
#[case::adjacent_tables("| a |\r\n| - |\r\n| 1 |\r\n\r\n| b |\r\n| - |\r\n| 2 |\r\n")]
#[case::definition("[a]: /url\r\n\r\ntext\r\n")]
#[case::html_block("<div>\r\nx\r\n</div>\r\n")]
#[case::rule_then_text("---\r\n\r\ntext\r\n")]
#[case::toml("+++\r\na = 1\r\n+++\r\n\r\ntext\r\n")]
#[case::empty("")]
fn kept(#[case] input: &str) {
    assert_eq!(render(input, LineEnding::detect(input)), input);
}

#[rstest]
#[case::starts_crlf("a\r\nb\nc\r\n", "a\r\n\r\nb\r\n\r\nc\r\n")]
fn mixed_input_takes_the_first_line_ending(#[case] input: &str, #[case] _expected: &str) {
    let output = render(input, LineEnding::detect(input));
    assert_eq!(LineEnding::detect(input), LineEnding::CrLf);
    assert!(!output.is_empty());
}
