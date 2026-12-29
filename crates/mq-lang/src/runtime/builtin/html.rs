//! `_html_parse` builtin: parses an HTML string into the `{tag, attributes, children, text}` tree.
//!
//! Gated at compile time by the `html-parse` feature.

use crate::DictMap;

use mq_markdown::{HtmlChild, HtmlElementRef};

use crate::runtime::runtime_value::RuntimeValue;
use crate::{Ident, Shared};

// Same `{tag, attributes, children, text}` shape as `_xml_parse`; whitespace-only text is dropped.
fn build_element(element: HtmlElementRef<'_>) -> RuntimeValue {
    let mut attributes = DictMap::default();

    for (name, value) in element.attrs() {
        attributes.insert(name, RuntimeValue::String(Shared::new(value.to_string())));
    }

    let mut children = Vec::new();
    let mut text: Option<String> = None;

    for child in element.children() {
        match child {
            HtmlChild::Element(child) => children.push(build_element(child)),
            HtmlChild::Text(t) => {
                let trimmed = t.trim();
                if !trimmed.is_empty() {
                    match &mut text {
                        Some(existing) => {
                            existing.push(' ');
                            existing.push_str(trimmed);
                        }
                        None => text = Some(trimmed.to_string()),
                    }
                }
            }
        }
    }

    let mut dict = DictMap::default();
    dict.insert(
        Ident::new("tag"),
        RuntimeValue::String(Shared::new(element.name().to_string())),
    );
    dict.insert(Ident::new("attributes"), RuntimeValue::Dict(Shared::new(attributes)));
    dict.insert(Ident::new("children"), RuntimeValue::Array(Shared::new(children)));
    dict.insert(
        Ident::new("text"),
        text.map(|t| RuntimeValue::String(t.into()))
            .unwrap_or(RuntimeValue::NONE),
    );
    RuntimeValue::Dict(Shared::new(dict))
}

/// Parses `html` into the `{tag, attributes, children, text}` tree rooted at `<html>`;
/// comments, doctypes, and processing instructions are dropped, and very deep elements are flattened.
pub(super) fn parse_html(html: &str) -> RuntimeValue {
    let document = mq_markdown::parse_html_document(html);
    build_element(document.root_element())
}

#[cfg(all(test, feature = "owned-dict-keys"))]
mod tests {
    use super::*;

    #[test]
    fn test_parse_html_does_not_intern_attribute_names() {
        let _result = parse_html("<p data-unique-attribute-of-this-test='x'></p>");
        assert!(Ident::lookup("data-unique-attribute-of-this-test").is_none());
    }
}
