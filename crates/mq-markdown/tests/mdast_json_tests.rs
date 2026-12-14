//! Compares `mdast::parse` with the trees that the official packages make of the same input:
//! `mdast-util-from-markdown` 2 with the GFM, frontmatter, math and MDX extensions, without `offset`,
//! `data`, `estree` and the positions of JSX attributes.
#![cfg(feature = "mdast")]

use mq_markdown::{ParseOptions, mdast};
use proptest::prelude::*;
use rstest::rstest;
use serde_json::Value;

type Parse = fn(&str, &ParseOptions) -> miette::Result<mdast::Node>;

#[rstest]
#[case::commonmark(include_str!("mdast_json/commonmark.json"), mdast::parse)]
#[case::gfm(include_str!("mdast_json/gfm.json"), mdast::parse)]
#[case::mdx(include_str!("mdast_json/mdx.json"), mdast::parse_mdx)]
fn matches_the_official_tree(#[case] fixtures: &str, #[case] parse: Parse) {
    let fixtures: Vec<Value> = serde_json::from_str(fixtures).unwrap();
    for fixture in fixtures {
        let input = fixture["input"].as_str().unwrap();
        let root = parse(input, &ParseOptions::default()).unwrap();
        assert_eq!(serde_json::to_value(root).unwrap(), fixture["expected"], "{input:?}");
    }
}

proptest! {
    #[test]
    fn any_input_is_a_serializable_root(
        tokens in prop::collection::vec(
            prop::sample::select(vec![
                "a", "é", "😀", " ", "\t", "\n", "\r\n", "> ", "- ", "1. ", "# ", "```", "$$", "|", "-", ":",
                "[", "]", "[]", "(", ")", "!", "^", "*", "_", "`", "\\", "<", ">",
            ]),
            0..60,
        )
    ) {
        let input = tokens.concat();
        let root = mdast::parse(&input, &ParseOptions::default()).unwrap();
        let json = serde_json::to_value(root).unwrap();
        prop_assert_eq!(&json["type"], "root");
    }
}
