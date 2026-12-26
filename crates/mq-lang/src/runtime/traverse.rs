//! Walks over nested values with an explicit stack, so that nesting depth is bounded by memory
//! rather than by the native stack.

use crate::{
    Ident, Shared,
    runtime::{
        dict::{DictIntoIter, DictIter, DictMap},
        runtime_value::RuntimeValue,
    },
};
use std::{cmp::Ordering, ops::ControlFlow};

enum Children<'a> {
    Array(std::slice::Iter<'a, RuntimeValue>),
    Dict(DictIter<'a>),
}

impl<'a> Children<'a> {
    fn of(value: &'a RuntimeValue) -> Option<Self> {
        match value {
            RuntimeValue::Array(values) => Some(Self::Array(values.iter())),
            RuntimeValue::Dict(map) => Some(Self::Dict(map.iter())),
            _ => None,
        }
    }
}

impl<'a> Iterator for Children<'a> {
    type Item = (Option<Ident>, &'a RuntimeValue);

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Array(values) => values.next().map(|value| (None, value)),
            Self::Dict(entries) => entries.next().map(|(key, value)| (Some(*key), value)),
        }
    }
}

/// Visits `value` and everything nested in its arrays and dicts in pre-order. The second argument
/// of `visit` is the number of containers around the visited value.
pub(crate) fn walk<'a, B>(
    value: &'a RuntimeValue,
    mut visit: impl FnMut(&'a RuntimeValue, usize) -> ControlFlow<B>,
) -> ControlFlow<B> {
    visit(value, 0)?;
    let mut stack: Vec<Children<'a>> = Children::of(value).into_iter().collect();

    while let Some(children) = stack.last_mut() {
        let Some((_, child)) = children.next() else {
            stack.pop();
            continue;
        };
        visit(child, stack.len())?;
        stack.extend(Children::of(child));
    }

    ControlFlow::Continue(())
}

/// Whether `value`, or anything nested in it, matches `predicate`.
pub(crate) fn any(value: &RuntimeValue, mut predicate: impl FnMut(&RuntimeValue) -> bool) -> bool {
    walk(value, |value, _| {
        if predicate(value) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })
    .is_break()
}

/// Rebuilds the arrays and dicts of `value`, replacing every other value with `leaf`'s result.
pub(crate) fn map_leaves(value: RuntimeValue, mut leaf: impl FnMut(RuntimeValue) -> RuntimeValue) -> RuntimeValue {
    enum Frame {
        Array(std::vec::IntoIter<RuntimeValue>, Vec<RuntimeValue>),
        Dict(DictIntoIter, DictMap, Option<Ident>),
    }

    let mut stack = Vec::new();
    let mut next = value;

    loop {
        let mut done = match next {
            RuntimeValue::Array(values) => {
                let values = Shared::unwrap_or_clone(values);
                let built = Vec::with_capacity(values.len());
                stack.push(Frame::Array(values.into_iter(), built));
                None
            }
            RuntimeValue::Dict(map) => {
                let map = Shared::unwrap_or_clone(map);
                stack.push(Frame::Dict(map.into_iter(), DictMap::default(), None));
                None
            }
            other => Some(leaf(other)),
        };

        // Attaches finished values to their container until one has a child left to visit.
        next = loop {
            let child = match stack.last_mut() {
                None => return done.unwrap_or_default(),
                Some(Frame::Array(values, built)) => {
                    built.extend(done.take());
                    values.next()
                }
                Some(Frame::Dict(entries, built, pending)) => {
                    if let (Some(key), Some(value)) = (pending.take(), done.take()) {
                        built.insert(key, value);
                    }
                    entries.next().map(|(key, value)| {
                        *pending = Some(key);
                        value
                    })
                }
            };

            if let Some(child) = child {
                break child;
            }

            done = stack.pop().map(|frame| match frame {
                Frame::Array(_, built) => RuntimeValue::Array(Shared::new(built)),
                Frame::Dict(_, built, _) => RuntimeValue::Dict(Shared::new(built)),
            });
        };
    }
}

fn is_nesting(value: &RuntimeValue) -> bool {
    matches!(
        value,
        RuntimeValue::Array(_) | RuntimeValue::Dict(_) | RuntimeValue::Closure(_)
    )
}

/// Equality of two values that may nest others.
pub(crate) fn eq<'a>(a: &'a RuntimeValue, b: &'a RuntimeValue) -> bool {
    let mut pending: Vec<(&'a RuntimeValue, &'a RuntimeValue)> = Vec::new();
    let (mut a, mut b) = (a, b);

    loop {
        // Scalars are compared in place, so flat containers need no allocation.
        let mut compare = |x: &'a RuntimeValue, y: &'a RuntimeValue| {
            if is_nesting(x) {
                pending.push((x, y));
                true
            } else {
                x == y
            }
        };

        let equal = match (a, b) {
            (RuntimeValue::Array(a), RuntimeValue::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| compare(x, y))
            }
            (RuntimeValue::Dict(a), RuntimeValue::Dict(b)) => {
                a.len() == b.len() && a.iter().all(|(k, x)| b.get(k).is_some_and(|y| compare(x, y)))
            }
            (RuntimeValue::Closure(a), RuntimeValue::Closure(b)) => {
                Shared::ptr_eq(&a.chunks, &b.chunks)
                    && a.chunk_index == b.chunk_index
                    && a.bound_args.len() == b.bound_args.len()
                    && a.bound_args.iter().zip(&b.bound_args).all(|(x, y)| compare(x, y))
            }
            _ => a == b,
        };

        if !equal {
            return false;
        }
        match pending.pop() {
            Some(pair) => (a, b) = pair,
            None => return true,
        }
    }
}

/// Lexicographic order of two arrays. Nested arrays are descended into, and `leaf` orders every
/// other pair.
pub(crate) fn lexicographic(
    a: &[RuntimeValue],
    b: &[RuntimeValue],
    leaf: impl Fn(&RuntimeValue, &RuntimeValue) -> Option<Ordering>,
) -> Option<Ordering> {
    let mut stack = vec![(a.iter(), b.iter(), a.len().cmp(&b.len()))];

    while let Some((xs, ys, len_order)) = stack.last_mut() {
        match (xs.next(), ys.next()) {
            (Some(RuntimeValue::Array(x)), Some(RuntimeValue::Array(y))) => {
                stack.push((x.iter(), y.iter(), x.len().cmp(&y.len())));
            }
            (Some(x), Some(y)) => match leaf(x, y) {
                Some(Ordering::Equal) => {}
                order => return order,
            },
            _ => {
                if len_order.is_ne() {
                    return Some(*len_order);
                }
                stack.pop();
            }
        }
    }

    Some(Ordering::Equal)
}

/// Text of an array or dict. `debug` renders array elements as their `Debug` form; dict values are
/// always rendered the plain way.
pub(crate) fn render(value: &RuntimeValue, debug: bool) -> String {
    let mut out = String::new();
    // Each frame: remaining children, debug form, whether a child was already written.
    let mut stack: Vec<(Children<'_>, bool, bool)> = Vec::new();
    let mut next = Some((value, debug));

    loop {
        if let Some((value, debug)) = next.take() {
            match value {
                RuntimeValue::Array(values) => {
                    out.push('[');
                    stack.push((Children::Array(values.iter()), debug, false));
                }
                RuntimeValue::Dict(map) => {
                    out.push('{');
                    stack.push((Children::Dict(map.iter()), false, false));
                }
                scalar => scalar.write_scalar(&mut out, debug),
            }
        }

        let Some((children, debug, written)) = stack.last_mut() else {
            return out;
        };

        match children.next() {
            Some((key, child)) => {
                if std::mem::replace(written, true) {
                    out.push_str(", ");
                }
                if let Some(key) = key {
                    key.resolve_with(|key| {
                        out.push('"');
                        out.push_str(key);
                        out.push_str("\": ");
                    });
                }
                next = Some((child, *debug));
            }
            None => {
                out.push(if matches!(children, Children::Array(_)) {
                    ']'
                } else {
                    '}'
                });
                stack.pop();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    /// Deep enough to overflow a test thread's stack if a walk recursed.
    const LEVELS: usize = 200_000;

    fn array(values: Vec<RuntimeValue>) -> RuntimeValue {
        values.into()
    }

    fn dict(key: &str, value: RuntimeValue) -> RuntimeValue {
        let mut map = DictMap::default();
        map.insert(Ident::new(key), value);
        map.into()
    }

    fn nested(leaf: RuntimeValue, wrap: fn(RuntimeValue) -> RuntimeValue) -> RuntimeValue {
        (0..LEVELS).fold(leaf, |value, _| wrap(value))
    }

    #[rstest]
    #[case::array(|v| array(vec![v]), "[", "]")]
    #[case::dict(|v| dict("k", v), "{\"k\": ", "}")]
    fn test_deep_values(#[case] wrap: fn(RuntimeValue) -> RuntimeValue, #[case] open: &str, #[case] close: &str) {
        let one = nested(1.into(), wrap);
        let same = nested(1.into(), wrap);
        let two = nested(2.into(), wrap);

        assert!(one == same);
        assert!(one != two);
        assert_eq!(
            one.to_string(),
            format!("{}1{}", open.repeat(LEVELS), close.repeat(LEVELS))
        );
        assert_eq!(format!("{one:?}"), one.to_string());
        assert!(one.nesting_exceeds(LEVELS - 1));
        assert!(!one.nesting_exceeds(LEVELS));

        let doubled = map_leaves(one.clone(), |v| if v == 1.into() { 2.into() } else { v });
        assert!(doubled == two);

        // Dropping still recurses once per level.
        for value in [one, same, two, doubled] {
            std::mem::forget(value);
        }
    }

    #[test]
    fn test_deep_array_order() {
        let one = nested(1.into(), |v| array(vec![v]));
        let two = nested(2.into(), |v| array(vec![v]));

        assert_eq!(one.partial_cmp(&two), Some(Ordering::Less));
        assert_eq!(two.sort_cmp(&one), Ordering::Greater);

        std::mem::forget(one);
        std::mem::forget(two);
    }

    #[rstest]
    #[case::equal(vec![1.into(), 2.into()], vec![1.into(), 2.into()], Some(Ordering::Equal))]
    #[case::shorter(vec![1.into()], vec![1.into(), 2.into()], Some(Ordering::Less))]
    #[case::element_before_length(vec![2.into()], vec![1.into(), 2.into()], Some(Ordering::Greater))]
    #[case::nested_length(
        vec![array(vec![1.into()]), 9.into()],
        vec![array(vec![1.into(), 2.into()]), 0.into()],
        Some(Ordering::Less)
    )]
    #[case::after_nested(
        vec![array(vec![1.into()]), 9.into()],
        vec![array(vec![1.into()]), 0.into()],
        Some(Ordering::Greater)
    )]
    #[case::unordered(vec![1.into()], vec!["a".into()], None)]
    fn test_array_order(
        #[case] a: Vec<RuntimeValue>,
        #[case] b: Vec<RuntimeValue>,
        #[case] expected: Option<Ordering>,
    ) {
        assert_eq!(array(a).partial_cmp(&array(b)), expected);
    }

    #[rstest]
    #[case::empty(array(vec![]), "[]", "[]")]
    #[case::scalars(
        array(vec!["a".into(), RuntimeValue::NONE]),
        "[\"a\", ]",
        "[\"a\", None]"
    )]
    #[case::dict_in_array(
        array(vec![dict("k", array(vec![RuntimeValue::NONE, "a".into()]))]),
        "[{\"k\": [, \"a\"]}]",
        "[{\"k\": [, \"a\"]}]"
    )]
    fn test_render(#[case] value: RuntimeValue, #[case] display: &str, #[case] debug: &str) {
        assert_eq!(value.to_string(), display);
        assert_eq!(format!("{value:?}"), debug);
    }

    #[test]
    fn test_map_leaves_keeps_order_and_empty_containers() {
        let value = array(vec![array(vec![]), dict("a", 1.into()), 2.into()]);

        assert_eq!(map_leaves(value.clone(), |v| v), value);
    }
}
