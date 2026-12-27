//! Applies a compiled `Selector` to a runtime value: dispatches to `mq_markdown`'s selector
//! evaluator for `Markdown` values and walks through `Array`/`Dict` for the rest.
use crate::Shared;
use crate::number::Number;
use crate::runtime::builtin;
use crate::runtime::dict::{DictIter, lookup_key};
use crate::runtime::runtime_value::RuntimeValue;
use crate::runtime::traverse;
use crate::selector::Selector;
use crate::{AsDictKey, DictKey, DictMap};
use std::{ops::ControlFlow, sync::LazyLock};

fn type_key() -> &'static DictKey {
    static TYPE: LazyLock<DictKey> = LazyLock::new(|| DictKey::from("type"));
    &TYPE
}

/// Rare `:type` matching, kept off the hot dispatch path.
#[cold]
#[inline(never)]
pub(super) fn type_check(v: &RuntimeValue, type_str: &str) -> bool {
    match type_str {
        "string" => matches!(v, RuntimeValue::String(_)),
        "number" => matches!(v, RuntimeValue::Number(_)),
        "bool" => matches!(v, RuntimeValue::Boolean(_)),
        "array" => matches!(v, RuntimeValue::Array(_)),
        "dict" => matches!(v, RuntimeValue::Dict(_)),
        "bytes" => matches!(v, RuntimeValue::Bytes(_)),
        "markdown" => matches!(v, RuntimeValue::Markdown(_, _)),
        "function" => v.is_function(),
        "symbol" => matches!(v, RuntimeValue::Symbol(_)),
        "none" => matches!(v, RuntimeValue::None),
        _ => match v {
            RuntimeValue::Markdown(node, _) => Selector::from_selector_str(&format!(".{type_str}"))
                .filter(|selector| !selector.is_attribute_selector())
                .is_some_and(|selector| builtin::eval_selector(node, &selector) != RuntimeValue::NONE),
            _ => false,
        },
    }
}

fn eval_markdown_selector(
    node: &Shared<mq_markdown::Node>,
    selector: &Selector,
    args: Option<&[RuntimeValue]>,
) -> RuntimeValue {
    match args {
        Some(args) => builtin::eval_selector_with_args(node, selector, args),
        None => builtin::eval_selector(node, selector),
    }
}

/// An array or dict whose children are being mapped by a selector.
struct Mapping<'a> {
    children: Children<'a>,
    /// Whether every mapped child so far is blank.
    blank: bool,
}

enum Children<'a> {
    Array(std::slice::Iter<'a, RuntimeValue>, Vec<RuntimeValue>),
    Dict(DictIter<'a>, DictMap, Option<&'a DictKey>),
}

impl<'a> Mapping<'a> {
    fn of(value: &'a RuntimeValue) -> Option<Self> {
        let children = match value {
            RuntimeValue::Array(items) => Children::Array(items.iter(), Vec::with_capacity(items.len())),
            RuntimeValue::Dict(map) => Children::Dict(map.iter(), DictMap::with_capacity(map.len()), None),
            _ => return None,
        };
        Some(Self { children, blank: true })
    }

    fn next_child(&mut self) -> Option<&'a RuntimeValue> {
        match &mut self.children {
            Children::Array(items, _) => items.next(),
            Children::Dict(entries, _, current) => entries.next().map(|(key, value)| {
                *current = Some(key);
                value
            }),
        }
    }

    /// The result for `child`, or `None` if its own children have to be mapped first. The flag is
    /// whether an array result is spliced into the mapped array.
    fn eval_child(
        &self,
        child: &RuntimeValue,
        selector: &Selector,
        args: Option<&[RuntimeValue]>,
    ) -> (Option<RuntimeValue>, bool) {
        match (&self.children, child) {
            (Children::Array(..), RuntimeValue::Markdown(node, _)) => {
                (Some(eval_markdown_selector(node, selector, args)), true)
            }
            (Children::Array(..), _)
                if matches!(selector, Selector::List(None, None)) && args.is_none_or(<[_]>::is_empty) =>
            {
                (Some(child.clone()), false)
            }
            (Children::Array(..), RuntimeValue::Dict(_)) => (
                eval_without_mapping(child, selector, args),
                args.is_none() && matches!(selector, Selector::Recursive),
            ),
            (Children::Array(..), _) => (Some(RuntimeValue::None), false),
            (Children::Dict(_, _, Some(key)), _) if *key == type_key() => (Some(child.clone()), false),
            (Children::Dict(..), _) => (eval_without_mapping(child, selector, args), false),
        }
    }

    fn attach(&mut self, result: RuntimeValue, splice: bool) {
        match (&mut self.children, result) {
            (Children::Array(_, mapped), RuntimeValue::Array(array)) if splice => {
                mapped.extend(Shared::unwrap_or_clone(array));
            }
            (Children::Array(_, mapped), result) => mapped.push(result),
            (Children::Dict(_, mapped, key), result) => {
                if let Some(key) = key.take() {
                    mapped.insert(key.clone(), result);
                }
            }
        }
    }

    fn finish(self) -> RuntimeValue {
        match self.children {
            Children::Array(_, mapped) => RuntimeValue::Array(Shared::new(mapped)),
            Children::Dict(..) if self.blank => RuntimeValue::None,
            Children::Dict(_, mapped, _) => RuntimeValue::Dict(Shared::new(mapped)),
        }
    }
}

/// Evaluates `selector` against `value`, threading `args` through to `mq_markdown` for
/// argument-taking selectors (e.g. `[1:2]`). `eval_selector_expr`/`eval_selector_expr_with_args`
/// are thin callers of this with `args` fixed to `None`/`Some`.
fn eval_selector_expr_impl(value: &RuntimeValue, selector: &Selector, args: Option<&[RuntimeValue]>) -> RuntimeValue {
    if let Some(result) = eval_without_mapping(value, selector, args) {
        return result;
    }
    let Some(mut current) = Mapping::of(value) else {
        return RuntimeValue::None;
    };
    // Only an enclosing dict asks whether an array is blank.
    current.blank = matches!(value, RuntimeValue::Dict(_));
    let mut parents = Vec::new();

    loop {
        if let Some(child) = current.next_child() {
            match current.eval_child(child, selector, args) {
                (Some(result), splice) => {
                    current.blank = current.blank && is_blank(&result);
                    current.attach(result, splice);
                }
                (None, _) => {
                    if let Some(nested) = Mapping::of(child) {
                        parents.push(std::mem::replace(&mut current, nested));
                    }
                }
            }
            continue;
        }

        let Some(parent) = parents.pop() else {
            return current.finish();
        };
        let nested = std::mem::replace(&mut current, parent);
        current.blank &= nested.blank;
        current.attach(nested.finish(), false);
    }
}

/// The result of `selector` for a value whose children need no mapping, or `None` for an array or
/// dict that has to be mapped child by child.
fn eval_without_mapping(
    value: &RuntimeValue,
    selector: &Selector,
    args: Option<&[RuntimeValue]>,
) -> Option<RuntimeValue> {
    if let (Selector::Property(property_name), None) = (selector, args) {
        return Some(eval_property_selector_expr(value, property_name));
    }

    if let (Selector::List(None, None), Some([index])) = (selector, args)
        && let Some(result) = eval_index_expr(value, index)
    {
        return Some(result);
    }

    if let (Selector::TableIndex, Some([first, second])) = (selector, args)
        && let Some(result) = eval_chained_index_expr(value, first, second)
    {
        return Some(result);
    }

    if let (Selector::Table(Some(row), Some(col)), None) = (selector, args)
        && let Some(result) = eval_chained_index_expr(
            value,
            &RuntimeValue::Number(Number::from(*row as i64)),
            &RuntimeValue::Number(Number::from(*col as i64)),
        )
    {
        return Some(result);
    }

    match value {
        RuntimeValue::Markdown(node, _) => Some(eval_markdown_selector(node, selector, args)),
        RuntimeValue::String(s) => Some(match selector {
            Selector::List(Some(idx), None) => string_char_at(s, Number::from(*idx as i64)),
            _ => RuntimeValue::None,
        }),
        RuntimeValue::Array(values) => match selector {
            Selector::List(Some(idx), None) => Some(values.get(*idx as usize).cloned().unwrap_or(RuntimeValue::None)),
            _ => None,
        },
        RuntimeValue::Dict(map) => match selector {
            Selector::List(None, None) if args.is_none() => {
                Some(RuntimeValue::Array(Shared::new(map.values().cloned().collect())))
            }
            Selector::Recursive if args.is_none() => Some(RuntimeValue::Array(Shared::new(collect_recursive(value)))),
            Selector::List(Some(_), None) if args.is_none() => Some(RuntimeValue::None),
            _ => None,
        },
        _ => Some(RuntimeValue::None),
    }
}

fn eval_index_expr(value: &RuntimeValue, index: &RuntimeValue) -> Option<RuntimeValue> {
    match (value, index) {
        (RuntimeValue::Array(values), RuntimeValue::Number(n)) => Some(
            builtin::resolve_index(*n, values.len())
                .and_then(|i| values.get(i))
                .cloned()
                .unwrap_or(RuntimeValue::None),
        ),
        (RuntimeValue::String(s), RuntimeValue::Number(n)) => Some(string_char_at(s, *n)),
        (RuntimeValue::Array(_) | RuntimeValue::Dict(_), RuntimeValue::String(key)) => Some(match lookup_key(key) {
            Some(key) => eval_property_selector_expr(value, &key),
            None if matches!(value, RuntimeValue::Array(_)) => RuntimeValue::Array(Shared::new(Vec::new())),
            None => RuntimeValue::None,
        }),
        (RuntimeValue::Array(_) | RuntimeValue::Dict(_), RuntimeValue::Symbol(key)) => {
            Some(eval_property_selector_expr(value, key))
        }
        _ => None,
    }
}

fn contains_markdown(value: &RuntimeValue) -> bool {
    traverse::any(value, |item| matches!(item, RuntimeValue::Markdown(..)))
}

/// `.[a][b]` on a plain array or dict reads like `value[a][b]`. Containers holding Markdown keep
/// the table-cell meaning, so `None` is returned for them and for a missing first key.
fn eval_chained_index_expr(value: &RuntimeValue, first: &RuntimeValue, second: &RuntimeValue) -> Option<RuntimeValue> {
    if !matches!(value, RuntimeValue::Array(_) | RuntimeValue::Dict(_)) || contains_markdown(value) {
        return None;
    }

    let inner = eval_index_expr(value, first)?;
    let result = match (&inner, second) {
        (RuntimeValue::Bytes(bytes), RuntimeValue::Number(n)) => builtin::resolve_index(*n, bytes.len())
            .and_then(|i| bytes.get(i))
            .map(|b| RuntimeValue::Number(Number::from(i64::from(*b)))),
        _ => eval_index_expr(&inner, second),
    };

    Some(result.unwrap_or(RuntimeValue::None))
}

fn string_char_at(s: &Shared<String>, index: Number) -> RuntimeValue {
    builtin::char_at(s, index).map_or(RuntimeValue::None, |c| c.to_string().into())
}

/// True for `none` and for arrays/dicts that contain nothing but blank values.
fn is_blank(value: &RuntimeValue) -> bool {
    !traverse::any(value, |item| {
        !matches!(
            item,
            RuntimeValue::None | RuntimeValue::Array(_) | RuntimeValue::Dict(_)
        )
    })
}

pub(super) fn eval_selector_expr(value: &RuntimeValue, selector: &Selector) -> RuntimeValue {
    eval_selector_expr_impl(value, selector, None)
}

pub(super) fn eval_selector_expr_with_args(
    value: &RuntimeValue,
    selector: &Selector,
    args: &[RuntimeValue],
) -> RuntimeValue {
    eval_selector_expr_impl(value, selector, Some(args))
}

#[inline]
pub(super) fn eval_compact_selector_expr(value: &RuntimeValue, selector: Selector) -> RuntimeValue {
    match value {
        RuntimeValue::Markdown(node, _) => builtin::eval_selector(node, &selector),
        _ => eval_selector_expr(value, &selector),
    }
}

fn eval_property_selector_expr<K: AsDictKey>(value: &RuntimeValue, property_name: &K) -> RuntimeValue {
    match value {
        RuntimeValue::Array(values) => RuntimeValue::Array(Shared::new(
            values
                .iter()
                .filter(|v| matches!(v, RuntimeValue::Dict(_)))
                .map(|v| eval_property_selector_expr(v, property_name))
                .filter(|v| !v.is_none())
                .collect(),
        )),
        RuntimeValue::Dict(map) => map.get(property_name).cloned().unwrap_or(RuntimeValue::None),
        _ => RuntimeValue::None,
    }
}

fn collect_recursive(value: &RuntimeValue) -> Vec<RuntimeValue> {
    let mut result = Vec::new();
    let _ = traverse::walk(value, |item, _| {
        result.push(item.clone());
        ControlFlow::<()>::Continue(())
    });
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DictMap, Ident};

    #[test]
    fn list_selector_maps_an_array_without_changing_element_order() {
        let input = RuntimeValue::Array(Shared::new(vec![
            RuntimeValue::Number(1.into()),
            RuntimeValue::String(Shared::new("two".to_string())),
            RuntimeValue::None,
        ]));

        assert_eq!(
            eval_selector_expr(&input, &Selector::List(None, None)),
            input,
            "an array list selector must preserve every element in order"
        );
    }

    #[test]
    fn recursive_selector_flattens_dict_results_inside_an_array() {
        let dict = RuntimeValue::Dict(Shared::new(DictMap::from_iter([(
            Ident::new("key"),
            RuntimeValue::Number(1.into()),
        )])));
        let input = RuntimeValue::Array(Shared::new(vec![dict.clone(), RuntimeValue::Number(2.into())]));

        assert_eq!(
            eval_selector_expr(&input, &Selector::Recursive),
            RuntimeValue::Array(Shared::new(vec![
                dict,
                RuntimeValue::Number(1.into()),
                RuntimeValue::None
            ])),
            "recursive dict results must remain flattened when selected through an array"
        );
    }

    #[test]
    fn chained_string_keys_read_nested_dict_values() {
        let inner = RuntimeValue::Dict(Shared::new(DictMap::from_iter([(
            Ident::new("b"),
            RuntimeValue::Number(1.into()),
        )])));
        let dict = RuntimeValue::Dict(Shared::new(DictMap::from_iter([(Ident::new("a"), inner)])));
        let key = |k: &str| RuntimeValue::String(Shared::new(k.to_string()));

        assert_eq!(
            eval_selector_expr_with_args(&dict, &Selector::TableIndex, &[key("a"), key("b")]),
            RuntimeValue::Number(1.into())
        );
        assert_eq!(
            eval_selector_expr_with_args(&dict, &Selector::TableIndex, &[key("a"), key("missing")]),
            RuntimeValue::None
        );
    }

    #[test]
    fn chained_numeric_indexes_read_nested_array_values() {
        let row = |a: i64, b: i64| {
            RuntimeValue::Array(Shared::new(vec![
                RuntimeValue::Number(a.into()),
                RuntimeValue::Number(b.into()),
            ]))
        };
        let input = RuntimeValue::Array(Shared::new(vec![row(1, 2), row(3, 4)]));

        assert_eq!(
            eval_selector_expr(&input, &Selector::Table(Some(1), Some(0))),
            RuntimeValue::Number(3.into())
        );
        assert_eq!(
            eval_selector_expr(&input, &Selector::Table(Some(5), Some(0))),
            RuntimeValue::None
        );
    }

    #[rstest::rstest]
    #[case::markdown_selector(Selector::Heading(None))]
    #[case::code_selector(Selector::Code)]
    #[case::index_selector(Selector::List(Some(0), None))]
    fn markdown_selector_on_plain_dict_returns_none(#[case] selector: Selector) {
        let dict = RuntimeValue::Dict(Shared::new(DictMap::from_iter([
            (
                Ident::new("name"),
                RuntimeValue::String(Shared::new("Alice".to_string())),
            ),
            (
                Ident::new("tags"),
                RuntimeValue::Array(Shared::new(vec![RuntimeValue::Number(1.into())])),
            ),
        ])));

        assert_eq!(eval_selector_expr(&dict, &selector), RuntimeValue::None);
    }

    #[test]
    fn selector_maps_deeply_nested_dicts() {
        let nested = |leaf: RuntimeValue| {
            (0..200_000).fold(leaf, |value, _| {
                RuntimeValue::Dict(Shared::new(DictMap::from_iter([(Ident::new("k"), value)])))
            })
        };
        let heading = mq_markdown::Node::Heading(mq_markdown::Heading {
            depth: mq_markdown::HeadingDepth::saturating(1),
            ..Default::default()
        });
        let matching = nested(heading.into());
        let unmatched = nested(1.into());

        let selected = eval_selector_expr(&matching, &Selector::Heading(None));
        assert!(selected == matching);
        assert!(eval_selector_expr(&unmatched, &Selector::Heading(None)).is_none());

        // Dropping still recurses once per level.
        for value in [matching, unmatched, selected] {
            std::mem::forget(value);
        }
    }

    #[test]
    fn property_selector_on_array_skips_elements_without_the_key() {
        let dict = |key: &str, v: i64| {
            RuntimeValue::Dict(Shared::new(DictMap::from_iter([(
                Ident::new(key),
                RuntimeValue::Number(v.into()),
            )])))
        };
        let input = RuntimeValue::Array(Shared::new(vec![
            dict("a", 1),
            dict("b", 2),
            RuntimeValue::Number(3.into()),
            dict("a", 4),
        ]));

        assert_eq!(
            eval_selector_expr(&input, &Selector::Property(Ident::new("a"))),
            RuntimeValue::Array(Shared::new(vec![
                RuntimeValue::Number(1.into()),
                RuntimeValue::Number(4.into())
            ]))
        );
    }

    #[test]
    fn collect_recursive_preserves_preorder_for_nested_values() {
        let input = RuntimeValue::Array(Shared::new(vec![
            RuntimeValue::Number(1.into()),
            RuntimeValue::Dict(Shared::new(DictMap::from_iter([(
                Ident::new("nested"),
                RuntimeValue::Array(Shared::new(vec![RuntimeValue::Number(2.into())])),
            )]))),
        ]));

        assert_eq!(
            collect_recursive(&input),
            vec![
                input.clone(),
                RuntimeValue::Number(1.into()),
                RuntimeValue::Dict(Shared::new(DictMap::from_iter([(
                    Ident::new("nested"),
                    RuntimeValue::Array(Shared::new(vec![RuntimeValue::Number(2.into())])),
                )]))),
                RuntimeValue::Array(Shared::new(vec![RuntimeValue::Number(2.into())])),
                RuntimeValue::Number(2.into()),
            ]
        );
    }

    #[test]
    fn index_lookup_does_not_intern_missing_key() {
        let dict = RuntimeValue::Dict(Shared::new(DictMap::new()));
        let key = RuntimeValue::String(Shared::new("index_key_only_used_by_this_test".to_string()));

        assert_eq!(eval_index_expr(&dict, &key), Some(RuntimeValue::None));
        assert_eq!(
            eval_index_expr(&RuntimeValue::Array(Shared::new(vec![dict])), &key),
            Some(RuntimeValue::Array(Shared::new(Vec::new())))
        );
        assert!(Ident::lookup("index_key_only_used_by_this_test").is_none());
    }
}
