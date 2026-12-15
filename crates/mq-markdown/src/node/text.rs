//! Edits the text of a node whose value is spread over several children,
//! keeping its markup.

use super::{Node, Text, values_to_value};
use std::ops::Range;

/// Replaces `range` (byte offsets on char boundaries) of a node's text with a string.
pub type TextEdit = (Range<usize>, String);

struct Leaf {
    range: Range<usize>,
    depth: usize,
    editable: bool,
    plain: bool,
}

impl Node {
    /// Returns `true` if the value of this node is joined from more than one node,
    /// so it cannot be written back to a single child.
    pub fn is_compound(&self) -> bool {
        self.joined_children()
            .is_some_and(|c| c.len() > 1 || c.first().is_some_and(Node::is_compound))
    }

    /// Applies `f` to each text node below a compound node, leaving code, URLs and markup
    /// as they are. Other nodes have `f` applied to their value.
    pub fn map_text<E>(mut self, f: &mut impl FnMut(&str) -> Result<String, E>) -> Result<Node, E> {
        if !self.is_compound() {
            let value = f(&self.value())?;
            return Ok(self.into_with_value(&value));
        }

        self.map_text_nodes(false, f)?;
        Ok(self)
    }

    /// [`Self::map_text`] for an `f` that escapes, so the text is not escaped again when written.
    pub fn map_escaped_text<E>(mut self, f: &mut impl FnMut(&str) -> Result<String, E>) -> Result<Node, E> {
        if self.is_compound() {
            self.map_text_nodes(true, f)?;
            return Ok(self);
        }

        let mut node = self.map_text(f)?;
        node.mark_text_escaped();
        Ok(node)
    }

    fn map_text_nodes<E>(&mut self, escaped: bool, f: &mut impl FnMut(&str) -> Result<String, E>) -> Result<(), E> {
        if let Self::Text(text) = self {
            text.value = f(&text.value)?;
            text.escaped |= escaped;
        } else if !self.is_autolink()
            && let Some(children) = self.children_mut()
        {
            for child in children {
                child.map_text_nodes(escaped, f)?;
            }
        }
        Ok(())
    }

    /// Marks the text of a node that is not compound as escaped.
    fn mark_text_escaped(&mut self) {
        if let Self::Text(text) = self {
            text.escaped = true;
        } else if self.joined_children().is_some()
            && let Some(children) = self.children_mut()
        {
            for child in children {
                child.mark_text_escaped();
            }
        }
    }

    /// Applies the edits `find` returns for the text of this node. They must be sorted and
    /// must not overlap. For a compound node, the text is what a reader sees (link labels,
    /// not URLs), and an edit that would cut into a URL, HTML and the like is skipped.
    pub fn edit_text(self, find: impl FnOnce(&str) -> Vec<TextEdit>) -> Node {
        // An edit that changes nothing must not move text out of its markup.
        let changes = |text: &str, (range, replacement): &TextEdit| &text[range.clone()] != replacement.as_str();

        if !self.is_compound() {
            let value = self.value();
            let mut edits = find(&value);
            edits.retain(|edit| changes(&value, edit));
            let value = splice(&value, edits.iter().map(|(range, new)| (range.clone(), new.as_str())));
            return self.into_with_value(&value);
        }

        let (text, leaves) = self.text_leaves(true);
        let edits = find(&text)
            .into_iter()
            .filter(|edit| changes(&text, edit))
            .filter(|edit| self.surrounds(&text, edit) || target_leaf(&leaves, edit).is_some())
            .collect();
        self.apply(&text, &leaves, edits, true)
    }

    /// Writes a value derived from [`Self::value`] back. A compound node is left unchanged
    /// if the difference cannot be applied without flattening its markup.
    pub fn into_with_edited_value(self, value: &str) -> Node {
        if !self.is_compound() {
            return self.into_with_value(value);
        }

        let (text, leaves) = self.text_leaves(false);
        let edits = diff(&text, value);
        let representable = edits.iter().all(|edit| {
            let (range, replacement) = edit;
            self.surrounds(&text, edit)
                || target_leaf(&leaves, edit).is_some()
                    && (replacement.is_empty() || overlapping(&leaves, range).nth(1).is_none())
        });

        if representable {
            self.apply(&text, &leaves, edits, false)
        } else {
            self
        }
    }

    /// Returns `true` if `edit` adds to either end of `text`, which needs no leaf.
    fn surrounds(&self, text: &str, (range, _): &TextEdit) -> bool {
        range.is_empty() && (range.start == 0 || range.start == text.len()) && !matches!(self, Self::TableRow(_))
    }

    fn apply(self, text: &str, leaves: &[Leaf], edits: Vec<TextEdit>, labels: bool) -> Node {
        let (surrounding, edits): (Vec<_>, Vec<_>) = edits.into_iter().partition(|edit| self.surrounds(text, edit));
        let mut node = self.apply_edits(leaves, &edits, labels);
        // Prepending last keeps the order of the appended values.
        for (range, value) in surrounding.into_iter().rev() {
            node.surround(range.start == 0 && !text.is_empty(), value);
        }
        node
    }

    /// Adds `value` before or after the children, outside any markup.
    fn surround(&mut self, before: bool, value: String) {
        let Some(children) = self.children_mut() else { return };
        let neighbor = if before {
            children.first_mut()
        } else {
            children.last_mut()
        };

        match neighbor {
            Some(Self::Text(text)) if before => text.value.insert_str(0, &value),
            Some(Self::Text(text)) => text.value.push_str(&value),
            _ => {
                let text = Self::Text(Text {
                    value,
                    position: None,
                    escaped: false,
                });
                let index = if before { 0 } else { children.len() };
                children.insert(index, text);
            }
        }
    }

    /// Replaces the child at `index` with the result of `f`. Does nothing if there is none.
    pub fn map_child_at(mut self, index: usize, f: impl FnOnce(Node) -> Node) -> Node {
        if let Some(slot) = self.editable_values_mut().and_then(|v| v.get_mut(index)) {
            *slot = f(std::mem::replace(slot, Self::Empty));
        }
        self
    }

    /// Replaces the children of a compound node with a single text node.
    pub(super) fn set_only_text(values: &mut Vec<Node>, value: &str) {
        let position = values.first().and_then(Node::first_text_position);
        *values = vec![Node::Text(Text {
            value: value.to_string(),
            position,
            escaped: false,
        })];
    }

    fn first_text_position(&self) -> Option<crate::Position> {
        match self {
            Self::Text(text) => text.position.clone(),
            _ => self.children().first().and_then(Node::first_text_position),
        }
    }

    /// The children whose values make up [`Self::value`].
    fn joined_children(&self) -> Option<&[Node]> {
        match self {
            Self::Blockquote(n) => Some(&n.values),
            Self::Delete(n) => Some(&n.values),
            Self::Emphasis(n) => Some(&n.values),
            Self::Heading(n) => Some(&n.values),
            Self::List(n) => Some(&n.values),
            Self::Strong(n) => Some(&n.values),
            Self::TableCell(n) => Some(&n.values),
            Self::TableRow(n) => Some(&n.values),
            Self::Fragment(n) => Some(&n.values),
            #[cfg(feature = "callout")]
            Self::Callout(n) => Some(&n.values),
            Self::MdxJsxFlowElement(n) => Some(&n.children),
            Self::MdxJsxTextElement(n) => Some(&n.children),
            _ => None,
        }
    }

    /// A link whose label is its URL, which is read as the URL.
    fn is_autolink(&self) -> bool {
        matches!(self, Self::Link(n) if values_to_value(&n.values) == n.url.as_str())
    }

    /// The children holding the text of `self`, where `labels` reads links as their label.
    fn text_children(&self, labels: bool) -> Option<&[Node]> {
        match self {
            Self::Link(n) if labels && !self.is_autolink() => Some(&n.values),
            Self::LinkRef(n) if labels => Some(&n.values),
            Self::Image(_) | Self::ImageRef(_) if labels => Some(&[]),
            _ => self.joined_children(),
        }
    }

    fn text_leaves(&self, labels: bool) -> (String, Vec<Leaf>) {
        fn walk(node: &Node, labels: bool, depth: usize, text: &mut String, leaves: &mut Vec<Leaf>) {
            if let Some(children) = node.text_children(labels) {
                for child in children {
                    walk(child, labels, depth + 1, text, leaves);
                }
            } else {
                let start = text.len();
                text.push_str(&node.value());
                leaves.push(Leaf {
                    range: start..text.len(),
                    depth,
                    editable: matches!(node, Node::Text(_) | Node::CodeInline(_) | Node::MathInline(_)),
                    plain: node.is_text(),
                });
            }
        }

        let mut text = String::new();
        let mut leaves = Vec::new();
        walk(self, labels, 0, &mut text, &mut leaves);
        (text, leaves)
    }

    fn apply_edits(mut self, leaves: &[Leaf], edits: &[TextEdit], labels: bool) -> Node {
        let targets = edits.iter().map(|edit| target_leaf(leaves, edit)).collect::<Vec<_>>();
        let mut index = 0;
        self.edit_leaves(labels, &mut index, &mut |index, node| {
            let leaf = &leaves[index];
            let first = edits.partition_point(|(range, _)| range.end < leaf.range.start);
            let last = edits.partition_point(|(range, _)| range.start <= leaf.range.end);
            let mut local = edits[first..last]
                .iter()
                .zip(&targets[first..last])
                .filter_map(|((range, replacement), target)| {
                    let is_target = *target == Some(index);
                    (is_target || overlaps(&leaf.range, range)).then(|| {
                        let start = range.start.clamp(leaf.range.start, leaf.range.end) - leaf.range.start;
                        let end = range.end.clamp(leaf.range.start, leaf.range.end) - leaf.range.start;
                        (start..end, if is_target { replacement.as_str() } else { "" })
                    })
                })
                .peekable();

            if local.peek().is_none() {
                return true;
            }
            let value = if leaf.editable {
                splice(&node.value(), local)
            } else {
                String::new()
            };
            if value.is_empty() {
                return false;
            }
            *node = std::mem::replace(node, Node::Empty).into_with_value(&value);
            true
        });
        self
    }

    /// Visits the leaves in the order of [`Self::text_leaves`], removing those for which
    /// `f` returns `false` and any node emptied that way.
    fn edit_leaves(&mut self, labels: bool, index: &mut usize, f: &mut impl FnMut(usize, &mut Node) -> bool) -> bool {
        if self.text_children(labels).is_none() {
            *index += 1;
            return f(*index - 1, self);
        }
        if labels && matches!(self, Self::Image(_) | Self::ImageRef(_)) {
            return true;
        }

        let children = match self {
            Self::LinkRef(n) => Some(&mut n.values),
            _ => self.children_mut(),
        };
        let Some(children) = children else { return true };
        let was_empty = children.is_empty();
        // A cell stays even when emptied, so the columns of its row don't move.
        children.retain_mut(|child| child.edit_leaves(labels, index, f) || matches!(child, Self::TableCell(_)));
        was_empty || !children.is_empty()
    }
}

/// Replaces each range of `value`, which must be sorted and must not overlap, in one pass.
fn splice<'a>(value: &str, edits: impl Iterator<Item = (Range<usize>, &'a str)>) -> String {
    let mut result = String::with_capacity(value.len());
    let mut copied = 0;
    for (range, replacement) in edits {
        result.push_str(&value[copied..range.start]);
        result.push_str(replacement);
        copied = range.end;
    }
    result.push_str(&value[copied..]);
    result
}

/// The leaves `range` covers a part of. `leaves` are in text order.
fn overlapping<'a>(leaves: &'a [Leaf], range: &'a Range<usize>) -> impl Iterator<Item = (usize, &'a Leaf)> {
    let first = leaves.partition_point(|l| l.range.end <= range.start);
    leaves
        .iter()
        .enumerate()
        .skip(first)
        .take_while(|(_, l)| l.range.start < range.end)
        .filter(|(_, l)| overlaps(&l.range, range))
}

fn overlaps(leaf: &Range<usize>, range: &Range<usize>) -> bool {
    if leaf.is_empty() {
        range.start < leaf.start && leaf.start < range.end
    } else {
        leaf.start < range.end && range.start < leaf.end
    }
}

/// The leaf that receives the replacement, or `None` if the edit cuts into a read-only leaf.
fn target_leaf(leaves: &[Leaf], (range, replacement): &TextEdit) -> Option<usize> {
    if range.is_empty() {
        // Between two leaves, prefer the one outside more markup, then plain text.
        let first = leaves.partition_point(|l| l.range.end < range.start);
        return leaves
            .iter()
            .enumerate()
            .skip(first)
            .take_while(|(_, l)| l.range.start <= range.start)
            .filter(|(_, l)| l.editable)
            .min_by_key(|(_, l)| (l.depth, !l.plain))
            .map(|(i, _)| i);
    }

    let mut target = None;
    for (i, leaf) in overlapping(leaves, range) {
        if leaf.editable {
            target = target.or(Some(i));
        } else if leaf.range.start < range.start || range.end < leaf.range.end {
            return None;
        }
    }

    // A pure deletion may consist of read-only leaves alone.
    if target.is_none() && replacement.is_empty() {
        return overlapping(leaves, range).next().map(|(i, _)| i);
    }
    target
}

/// The edits that turn `old` into `new`: trimming or surrounding keeps `old` in one piece,
/// anything else is a single replacement between the common prefix and suffix.
fn diff(old: &str, new: &str) -> Vec<TextEdit> {
    if old == new {
        return Vec::new();
    }

    let find = |haystack: &str, needle: &str| {
        if needle.is_empty() {
            None
        } else if haystack.starts_with(needle) {
            Some(0)
        } else if haystack.ends_with(needle) {
            Some(haystack.len() - needle.len())
        } else {
            haystack.find(needle)
        }
    };

    let mut edits = if let Some(start) = find(old, new) {
        vec![(0..start, String::new()), (start + new.len()..old.len(), String::new())]
    } else if let Some(start) = find(new, old) {
        vec![
            (0..0, new[..start].to_string()),
            (old.len()..old.len(), new[start + old.len()..].to_string()),
        ]
    } else {
        let prefix = old
            .char_indices()
            .zip(new.chars())
            .find(|((_, a), b)| a != b)
            .map_or_else(|| old.len().min(new.len()), |((i, _), _)| i);
        let suffix = old[prefix..]
            .chars()
            .rev()
            .zip(new[prefix..].chars().rev())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a.len_utf8())
            .sum::<usize>();
        vec![(prefix..old.len() - suffix, new[prefix..new.len() - suffix].to_string())]
    };
    edits.retain(|(range, replacement)| !range.is_empty() || !replacement.is_empty());
    edits
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Markdown, TableCell, TableRow};
    use proptest::prelude::*;
    use rstest::rstest;

    fn parse(input: &str) -> Node {
        input.parse::<Markdown>().unwrap().nodes.remove(0)
    }

    fn replace(node: Node, from: &str, to: &str) -> Node {
        node.edit_text(|text| {
            text.match_indices(from)
                .map(|(i, m)| (i..i + m.len(), to.to_string()))
                .collect()
        })
    }

    #[rstest]
    #[case::leaf("# a", false)]
    #[case::single_chain("# ***a***", false)]
    #[case::single_link("# [a **b**](u)", false)]
    #[case::parts("# a *b*", true)]
    #[case::nested_parts("# *a **b***", true)]
    fn is_compound(#[case] input: &str, #[case] expected: bool) {
        assert_eq!(parse(input).is_compound(), expected);
    }

    #[rstest]
    #[case::markup("# a *b **c*** ~~d~~", "# A *B **C*** ~~D~~")]
    #[case::read_only("# a [b](u) `c` ![d](e) <br>", "# A [B](u) `c` ![d](e) <br>")]
    #[case::multibyte("# é *ß*", "# É *SS*")]
    #[case::autolink("# a http://b.c *d*", "# A [http://b.c](http://b.c) *D*")]
    #[case::blockquote("> a *b*\n>\n> c", "> A *B*\n> \n> C")]
    fn map_text(#[case] input: &str, #[case] expected: &str) {
        let upper = |s: &str| Ok::<_, std::convert::Infallible>(s.to_uppercase());
        let actual = parse(input).map_text(&mut { upper }).unwrap();
        assert_eq!(actual.to_string(), expected);
    }

    #[rstest]
    #[case::one_part("# a_b", r"# a\_b")]
    #[case::parts("# a_b *c_d*", r"# a\_b *c\_d*")]
    #[case::link_label("# a [b_c](u_v)", r"# a [b\_c](u_v)")]
    fn map_escaped_text(#[case] input: &str, #[case] expected: &str) {
        let escape = |s: &str| Ok::<_, std::convert::Infallible>(s.replace('_', r"\_"));
        let actual = parse(input).map_escaped_text(&mut { escape }).unwrap();
        assert_eq!(actual.to_string(), expected);
    }

    #[rstest]
    #[case::one_part("# a *b*", "b", "c", "# a *c*")]
    #[case::across_parts("# ab *cd* ef", "b cd e", "-", "# a-f")]
    #[case::link_label("# a [b](u)", "b", "c", "# a [c](u)")]
    #[case::whole_code("# a `bc` *d*", "a bc", "x", "# x *d*")]
    #[case::into_code("# a `bc`", "b", "x", "# a `xc`")]
    #[case::cuts_html("# a <br> *b*", "a <", "x", "# a <br> *b*")]
    #[case::emptied("# *a* b", "a", "", "#  b")]
    #[case::autolink("# a http://b.c *d*", "b.c", "x", "# a [http://b.c](http://b.c) *d*")]
    #[case::emptied_link("# [a](u) *b*", "a", "", "#  *b*")]
    #[case::multibyte("# 日本語の*見出し*", "の見", "と", "# 日本語と*出し*")]
    #[case::emoji("# a *😀b* c", "😀", "★", "# a *★b* c")]
    #[case::across_emoji("# a😀 *😀b*", "😀 😀", "-", "# a-*b*")]
    #[case::combining("# e\u{301} *x*", "e", "E", "# E\u{301} *x*")]
    #[case::into_code_multibyte("# 日 `本語`", "本", "x", "# 日 `x語`")]
    #[case::prepend_before_code("# `a` b", "", "-", "# -`a`\\- -b-")]
    fn edit_text(#[case] input: &str, #[case] from: &str, #[case] to: &str, #[case] expected: &str) {
        assert_eq!(replace(parse(input), from, to).to_string(), expected);
    }

    #[rstest]
    #[case::unchanged("# a *b*", "a b", "# a *b*")]
    #[case::trim_start("# a *b* c", "b c", "# *b* c")]
    #[case::trim_end("# a *b* c", "a b", "# a *b*")]
    #[case::append("# a `b`", "a b!", "# a `b`!")]
    #[case::prepend("# *a* b", "-a b", "# -*a* b")]
    #[case::surround("# `a` *b*", "(a b)", "# (`a` *b*)")]
    #[case::one_part("# a *b* c", "a X c", "# a *X* c")]
    #[case::cuts_url("# a [b](url)", "a ur", "# a [b](url)")]
    #[case::drops_url("# a [b](url)", "a ", "# a ")]
    #[case::across_parts("# a *b* c", "x y z", "# a *b* c")]
    fn edited_value(#[case] input: &str, #[case] value: &str, #[case] expected: &str) {
        assert_eq!(parse(input).into_with_edited_value(value).to_string(), expected);
    }

    #[rstest]
    #[case::replaced("# a *b*", "c", "# c")]
    #[case::same("# a *b*", "a b", "# a *b*")]
    #[case::nested("# *a `b`*", "c", "# c")]
    fn set_value(#[case] input: &str, #[case] value: &str, #[case] expected: &str) {
        assert_eq!(parse(input).into_with_value(value).to_string(), expected);
    }

    #[test]
    fn emptied_table_cell_stays() {
        let cell = |column, value: &str| {
            Node::TableCell(TableCell {
                column,
                row: 0,
                values: vec![value.into()],
                position: None,
            })
        };
        let row = Node::TableRow(TableRow {
            values: vec![cell(0, "a"), cell(1, "b")],
            position: None,
        });

        assert_eq!(replace(row, "a", "").children().len(), 2);
    }

    fn compound() -> impl Strategy<Value = Node> {
        let part = prop_oneof![
            "[a-c é]{1,4}",
            "[a-c]{1,3}".prop_map(|s| format!("*{s}*")),
            "[a-c]{1,3}".prop_map(|s| format!("**x *{s}* y**")),
            "[a-c]{1,3}".prop_map(|s| format!("`{s}`")),
            "[a-c]{1,3}".prop_map(|s| format!("[{s}](u{s})")),
        ];
        let block = prop_oneof![Just("# h "), Just("- h "), Just("> h "), Just("- [x] h ")];
        (block, prop::collection::vec(part, 2..5))
            .prop_map(|(block, parts)| parse(&format!("{block}{}", parts.join(" z "))))
    }

    proptest! {
        #[test]
        fn edited_value_is_faithful_or_unchanged(node in compound(), a in 0..40usize, b in 0..40usize, affix in "[a-z]{0,3}") {
            let value = node.value();
            let chars = value.chars().collect::<Vec<_>>();
            let (a, b) = (a.min(chars.len()), b.min(chars.len()));
            let middle = chars[a.min(b)..a.max(b)].iter().collect::<String>();

            for new in [middle.clone(), format!("{affix}{value}"), format!("{value}{affix}"), format!("{middle}{affix}")] {
                let actual = node.clone().into_with_edited_value(&new);
                prop_assert!(actual == node || actual.value() == new, "{new:?} became {:?}", actual.value());
            }
        }

        #[test]
        fn map_text_keeps_markup(node in compound()) {
            let upper = |s: &str| Ok::<_, std::convert::Infallible>(s.to_uppercase());
            let lower = |s: &str| Ok::<_, std::convert::Infallible>(s.to_lowercase());
            let actual = node.clone().map_text(&mut { upper }).unwrap();
            // The generated text is lowercase, so lowering it restores the original.
            prop_assert_eq!(actual.map_text(&mut { lower }).unwrap(), node);
        }

        #[test]
        fn set_value_leaves_no_old_text(node in compound(), new in "[d-f]{0,5}") {
            prop_assert_eq!(node.into_with_value(&new).value(), new);
        }

        #[test]
        fn edit_text_replaces_what_a_reader_sees(node in compound(), from in "[a-cxyz ]{1,3}", to in "[d-f]{0,3}") {
            let expected = node.text_leaves(true).0.replace(&from, &to);
            prop_assert_eq!(replace(node, &from, &to).text_leaves(true).0, expected);
        }
    }
}
