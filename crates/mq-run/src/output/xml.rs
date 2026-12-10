//! XML output rendering for the `--output-format xml` CLI option.
//!
//! When the (sole) value is shaped like the `xml_parse()` module's output
//! (a dict with a string `tag` key, plus `attributes`/`children`/`text`), it is
//! rendered back into a faithful XML element tree, giving a true round trip with
//! `-I xml`. Otherwise the values are merged into a [`serde_json::Value`] (see
//! [`crate::json`]) and rendered generically under a `<root>` element, with JSON
//! arrays becoming repeated `<item>` elements.

use miette::miette;
use mq_lang::DictMap;
use mq_lang::RuntimeValue;
use mq_syntax::Ident;
#[cfg(test)]
use mq_syntax::Shared;
use quick_xml::Writer;
use quick_xml::events::{BytesDecl, BytesEnd, BytesStart, BytesText, Event};

fn xml_err(e: std::io::Error) -> miette::Report {
    miette!("Failed to write XML: {}", e)
}

fn is_name_start_char(c: char) -> bool {
    matches!(c,
        '_' | 'A'..='Z' | 'a'..='z' | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}'
        | '\u{370}'..='\u{37D}' | '\u{37F}'..='\u{1FFF}' | '\u{200C}'..='\u{200D}'
        | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}'
        | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
}

fn is_name_char(c: char) -> bool {
    is_name_start_char(c)
        || matches!(c, '-' | '.' | '0'..='9' | '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
}

/// Returns true if `name` is a valid XML name. A `:` is accepted only when `allow_colon` is set.
fn is_valid_name(name: &str, allow_colon: bool) -> bool {
    let ok_start = |c: char| is_name_start_char(c) || (allow_colon && c == ':');
    let ok_char = |c: char| is_name_char(c) || (allow_colon && c == ':');
    let mut chars = name.chars();
    chars.next().is_some_and(ok_start) && chars.all(ok_char)
}

fn invalid_name_err(kind: &str, name: &str) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!("invalid XML {kind} name: {name:?}"),
    )
}

fn is_element_shape(map: &DictMap) -> bool {
    matches!(map.get(&Ident::new("tag")), Some(RuntimeValue::String(_)))
}

/// Writes a `{tag, attributes, children, text}`-shaped dict (the shape produced by
/// `xml_parse()`) as a real XML element, recursing into `children` of the same shape.
fn write_element(writer: &mut Writer<&mut Vec<u8>>, map: &DictMap) -> std::io::Result<()> {
    let tag = match map.get(&Ident::new("tag")) {
        Some(RuntimeValue::String(s)) => s.clone(),
        _ => return Ok(()),
    };

    if !is_valid_name(&tag, true) {
        return Err(invalid_name_err("element", &tag));
    }

    let mut start = BytesStart::new(tag.as_str());
    if let Some(RuntimeValue::Dict(attrs)) = map.get(&Ident::new("attributes")) {
        for (k, v) in attrs.iter() {
            if !is_valid_name(&k.to_string(), true) {
                return Err(invalid_name_err("attribute", &k.to_string()));
            }
            start.push_attribute((k.to_string().as_str(), v.to_string().as_str()));
        }
    }

    let children: &[RuntimeValue] = match map.get(&Ident::new("children")) {
        Some(RuntimeValue::Array(items)) => items,
        _ => &[],
    };
    let text = match map.get(&Ident::new("text")) {
        Some(RuntimeValue::String(s)) => Some(s.clone()),
        _ => None,
    };

    if children.is_empty() && text.is_none() {
        writer.write_event(Event::Empty(start))?;
    } else {
        writer.write_event(Event::Start(start))?;
        if let Some(t) = text {
            writer.write_event(Event::Text(BytesText::new(&t)))?;
        }
        for child in children {
            if let RuntimeValue::Dict(cmap) = child {
                write_element(writer, cmap)?;
            }
        }
        writer.write_event(Event::End(BytesEnd::new(tag.as_str())))?;
    }

    Ok(())
}

/// Builds the start tag for `key`. Keys that are not valid XML names are written as
/// `<item key="...">` so the output stays well-formed.
fn start_tag(key: &str) -> (BytesStart<'_>, &str) {
    if is_valid_name(key, false) {
        (BytesStart::new(key), key)
    } else {
        let mut start = BytesStart::new("item");
        start.push_attribute(("key", key));
        (start, "item")
    }
}

/// Writes an arbitrary JSON value under `tag`, mapping objects to child elements,
/// arrays to repeated `<item>` elements, and scalars to text content.
fn write_json_as_xml(writer: &mut Writer<&mut Vec<u8>>, tag: &str, value: &serde_json::Value) -> std::io::Result<()> {
    let (start, tag) = start_tag(tag);
    match value {
        serde_json::Value::Null => {
            writer.write_event(Event::Empty(start.to_owned()))?;
        }
        serde_json::Value::Object(map) => {
            if map.is_empty() {
                writer.write_event(Event::Empty(start.to_owned()))?;
            } else {
                writer.write_event(Event::Start(start.to_owned()))?;
                for (k, v) in map {
                    write_json_as_xml(writer, k, v)?;
                }
                writer.write_event(Event::End(BytesEnd::new(tag)))?;
            }
        }
        serde_json::Value::Array(items) => {
            if items.is_empty() {
                writer.write_event(Event::Empty(start.to_owned()))?;
            } else {
                writer.write_event(Event::Start(start.to_owned()))?;
                for item in items {
                    write_json_as_xml(writer, "item", item)?;
                }
                writer.write_event(Event::End(BytesEnd::new(tag)))?;
            }
        }
        serde_json::Value::String(s) => {
            writer.write_event(Event::Start(start.to_owned()))?;
            writer.write_event(Event::Text(BytesText::new(s)))?;
            writer.write_event(Event::End(BytesEnd::new(tag)))?;
        }
        serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
            writer.write_event(Event::Start(start.to_owned()))?;
            writer.write_event(Event::Text(BytesText::new(&value.to_string())))?;
            writer.write_event(Event::End(BytesEnd::new(tag)))?;
        }
    }
    Ok(())
}

/// Converts a list of [`RuntimeValue`]s into an XML string, indented with `indent_size` repetitions of `indent_char` per nesting level.
pub(crate) fn runtime_values_to_xml(
    runtime_values: &[RuntimeValue],
    indent_char: u8,
    indent_size: usize,
) -> miette::Result<String> {
    let non_none: Vec<&RuntimeValue> = runtime_values.iter().filter(|v| !v.is_none()).collect();

    let mut buf = Vec::new();
    let mut writer = Writer::new_with_indent(&mut buf, indent_char, indent_size);
    writer
        .write_event(Event::Decl(BytesDecl::new("1.0", Some("UTF-8"), None)))
        .map_err(xml_err)?;

    if let [RuntimeValue::Dict(map)] = non_none.as_slice()
        && is_element_shape(map)
    {
        write_element(&mut writer, map).map_err(xml_err)?;
    } else {
        let runtime_values = super::json::replace_non_finite(runtime_values, |n| n.to_string().into());
        let json_value = super::json::runtime_values_to_json_value(&runtime_values);
        write_json_as_xml(&mut writer, "root", &json_value).map_err(xml_err)?;
    }

    let mut result = String::from_utf8(buf).map_err(|e| miette!("Failed to convert XML output to UTF-8: {}", e))?;
    result.push('\n');
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_element_shape_round_trip() {
        let mut attrs = DictMap::default();
        attrs.insert(Ident::new("id"), RuntimeValue::String(Shared::new("1".to_string())));
        let mut map = DictMap::default();
        map.insert(Ident::new("tag"), RuntimeValue::String(Shared::new("root".to_string())));
        map.insert(Ident::new("attributes"), RuntimeValue::Dict(Shared::new(attrs)));
        map.insert(Ident::new("children"), RuntimeValue::Array(Shared::new(vec![])));
        map.insert(
            Ident::new("text"),
            RuntimeValue::String(Shared::new("hello".to_string())),
        );

        let values = vec![RuntimeValue::Dict(Shared::new(map))];
        let result = runtime_values_to_xml(&values, b' ', 2).unwrap();
        assert!(result.contains("<root id=\"1\">hello</root>"));
    }

    #[test]
    fn test_generic_dict() {
        let mut map = DictMap::default();
        map.insert(
            Ident::new("name"),
            RuntimeValue::String(Shared::new("Alice".to_string())),
        );
        let values = vec![RuntimeValue::Dict(Shared::new(map))];
        let result = runtime_values_to_xml(&values, b' ', 2).unwrap();
        assert!(result.contains("<root>"));
        assert!(result.contains("<name>Alice</name>"));
    }

    #[test]
    fn test_generic_array_becomes_items() {
        let values = vec![RuntimeValue::Array(Shared::new(vec![
            RuntimeValue::String(Shared::new("a".to_string())),
            RuntimeValue::String(Shared::new("b".to_string())),
        ]))];
        let result = runtime_values_to_xml(&values, b' ', 2).unwrap();
        assert!(result.contains("<item>a</item>"));
        assert!(result.contains("<item>b</item>"));
    }

    #[test]
    fn test_text_escaping() {
        let values = vec![RuntimeValue::String(Shared::new("<tag> & \"quote\"".to_string()))];
        let result = runtime_values_to_xml(&values, b' ', 2).unwrap();
        assert!(result.contains("&lt;tag&gt; &amp;"));
    }

    #[test]
    fn test_attribute_value_escaped_once() {
        let mut attrs = DictMap::default();
        attrs.insert(
            Ident::new("k"),
            RuntimeValue::String(Shared::new("a & <b>".to_string())),
        );
        let mut map = DictMap::default();
        map.insert(Ident::new("tag"), RuntimeValue::String(Shared::new("a".to_string())));
        map.insert(Ident::new("attributes"), RuntimeValue::Dict(Shared::new(attrs)));
        let values = vec![RuntimeValue::Dict(Shared::new(map))];
        let result = runtime_values_to_xml(&values, b' ', 2).unwrap();
        assert!(result.contains("k=\"a &amp; &lt;b&gt;\""));
    }

    #[test]
    fn test_invalid_key_falls_back_to_item() {
        let mut map = DictMap::default();
        for (i, k) in ["a<b", "k y", "1x", "x:y", ""].iter().enumerate() {
            map.insert(Ident::new(k), RuntimeValue::Number((i as i64).into()));
        }
        let values = vec![RuntimeValue::Dict(Shared::new(map))];
        let result = runtime_values_to_xml(&values, b' ', 2).unwrap();
        assert!(result.contains("<item key=\"a&lt;b\">0</item>"));
        assert!(result.contains("<item key=\"k y\">1</item>"));
        assert!(result.contains("<item key=\"1x\">2</item>"));
        assert!(result.contains("<item key=\"x:y\">3</item>"));
        assert!(result.contains("<item key=\"\">4</item>"));
    }

    #[test]
    fn test_invalid_element_tag_errors() {
        let mut map = DictMap::default();
        map.insert(Ident::new("tag"), RuntimeValue::String(Shared::new("a b".to_string())));
        let values = vec![RuntimeValue::Dict(Shared::new(map))];
        let err = runtime_values_to_xml(&values, b' ', 2).unwrap_err();
        assert!(err.to_string().contains("a b"));
    }

    #[test]
    fn test_empty_dict() {
        let values = vec![RuntimeValue::Dict(Shared::new(DictMap::default()))];
        let result = runtime_values_to_xml(&values, b' ', 2).unwrap();
        assert!(result.contains("<root/>"));
    }

    #[test]
    fn test_custom_indent_width() {
        let mut map = DictMap::default();
        map.insert(
            Ident::new("name"),
            RuntimeValue::String(Shared::new("Alice".to_string())),
        );
        let values = vec![RuntimeValue::Dict(Shared::new(map))];
        let result = runtime_values_to_xml(&values, b' ', 4).unwrap();
        assert!(result.contains("\n    <name>Alice</name>"));
    }

    #[test]
    fn test_tab_indent() {
        let mut map = DictMap::default();
        map.insert(
            Ident::new("name"),
            RuntimeValue::String(Shared::new("Alice".to_string())),
        );
        let values = vec![RuntimeValue::Dict(Shared::new(map))];
        let result = runtime_values_to_xml(&values, b'\t', 1).unwrap();
        assert!(result.contains("\n\t<name>Alice</name>"));
    }

    #[test]
    fn test_non_finite_number() {
        let values = vec![mq_lang::RuntimeValue::Number(f64::INFINITY.into())];
        assert!(
            runtime_values_to_xml(&values, b' ', 2)
                .unwrap()
                .contains("<root>inf</root>")
        );
    }
}
