//! Puts the children of a list item back in order with the items nested in it.
//!
//! A flat list holds the items nested in an item right after it, even when some of the children of
//! that item come after them in the source, like a paragraph that follows a nested list. Rendering
//! the nodes as they are would write those children before the nested items.

use crate::node::{List, Node, Position};

/// Nodes in source order.
pub(crate) struct Reordered {
    pub(crate) nodes: Vec<Node>,
    /// For each node, whether it holds the rest of an item that follows the items nested in it. It is
    /// rendered as its content, indented to the content of the item, without a marker.
    pub(crate) continuation: Vec<bool>,
    /// For each node, whether it is the marker of an item whose children all follow the items nested
    /// in it. The first of those is written on the line of the marker.
    pub(crate) holds_next: Vec<bool>,
}

impl Reordered {
    fn push(&mut self, node: Node) {
        self.nodes.push(node);
        self.continuation.push(false);
        self.holds_next.push(false);
    }

    fn push_continuation(&mut self, node: Node) {
        self.nodes.push(node);
        self.continuation.push(true);
        self.holds_next.push(false);
    }
}

/// Returns the nodes in source order, or `None` when they already are.
pub(crate) fn reorder(nodes: &[Node]) -> Option<Reordered> {
    // Some child of an item starts after the item nested right after it.
    let needed = nodes.windows(2).any(|pair| match (&pair[0], &pair[1]) {
        (Node::List(item), Node::List(next)) if next.level > item.level => {
            let nested = start_line(&pair[1]);
            item.values
                .iter()
                .filter_map(start_line)
                .any(|line| Some(line) > nested)
        }
        _ => false,
    });
    if !needed {
        return None;
    }
    let mut out = Reordered {
        nodes: Vec::with_capacity(nodes.len() + 4),
        continuation: Vec::with_capacity(nodes.len() + 4),
        holds_next: Vec::with_capacity(nodes.len() + 4),
    };
    reorder_into(nodes, &mut out);
    Some(out)
}

fn start_line(node: &Node) -> Option<u32> {
    node.position().map(|position| position.start.line)
}

fn reorder_into(nodes: &[Node], out: &mut Reordered) {
    let mut index = 0;
    while index < nodes.len() {
        let node = &nodes[index];
        let Node::List(item) = node else {
            out.push(node.clone());
            index += 1;
            continue;
        };
        let nested = nodes[index + 1..]
            .iter()
            .take_while(|next| matches!(next, Node::List(next) if next.level > item.level))
            .count();
        let lines: Option<Vec<u32>> = item.values.iter().map(start_line).collect();
        let (true, Some(lines)) = (!item.values.is_empty() && nested > 0, lines) else {
            out.push(node.clone());
            index += 1;
            continue;
        };

        let run = &nodes[index + 1..index + 1 + nested];
        let Node::List(first) = &run[0] else { unreachable!() };
        let segment_level = first.level;
        // Each item nested directly in this one, with the items nested in those.
        let mut segments: Vec<&[Node]> = Vec::new();
        let mut from = 0;
        for at in 1..=run.len() {
            if at == run.len() || matches!(&run[at], Node::List(next) if next.level <= segment_level) {
                segments.push(&run[from..at]);
                from = at;
            }
        }
        let segment_lines: Option<Vec<u32>> = segments.iter().map(|segment| first_line(segment)).collect();
        let Some(segment_lines) = segment_lines else {
            out.push(node.clone());
            index += 1;
            continue;
        };

        // The children before the first nested item stay with the item.
        let head = lines.iter().take_while(|line| **line < segment_lines[0]).count();
        out.push(Node::List(List {
            values: item.values[..head].to_vec(),
            position: span(&item.values[..head]).or_else(|| {
                // Without children it ends where it starts. The item's own position starts at its
                // first child, which is after the nested items, so the marker is taken to be on the
                // line of the first nested item, which follows it.
                let mut point = item.position.as_ref()?.start.clone();
                point.line = segment_lines[0];
                Some(Position {
                    end: point.clone(),
                    start: point,
                })
            }),
            ..item.clone()
        }));
        if head == 0 {
            *out.holds_next.last_mut().unwrap() = true;
        }

        let mut child = head;
        for (segment, line) in segments.iter().zip(&segment_lines) {
            let from = child;
            while child < item.values.len() && lines[child] < *line {
                child += 1;
            }
            if child > from {
                out.push_continuation(continuation(item, &item.values[from..child]));
            }
            reorder_into(segment, out);
        }
        if child < item.values.len() {
            out.push_continuation(continuation(item, &item.values[child..]));
        }
        index += 1 + nested;
    }
}

fn continuation(item: &List, values: &[Node]) -> Node {
    Node::List(List {
        values: values.to_vec(),
        position: span(values),
        ..item.clone()
    })
}

/// The line where the items of `segment` start. The position of an item starts at its first child,
/// which can be after the items nested in it, so the children and the nested items are looked at too.
fn first_line(segment: &[Node]) -> Option<u32> {
    segment
        .iter()
        .flat_map(|node| {
            let children = match node {
                Node::List(item) => item.values.as_slice(),
                _ => &[],
            };
            std::iter::once(node).chain(children)
        })
        .map(start_line)
        .min()
        .flatten()
}

/// The position from the start of the first node to the end of the last.
fn span(values: &[Node]) -> Option<Position> {
    Some(Position {
        start: values.first()?.position()?.start,
        end: values.last()?.position()?.end,
    })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::reorder;
    use crate::Markdown;

    #[rstest]
    #[case::empty_parent("- - deep\n\n  Tail\n", vec![true, false, false], vec![false, false, true])]
    #[case::empty_parents(
        "- - - deep\n\n  Tail\n",
        vec![true, false, false, false],
        vec![false, false, false, true]
    )]
    #[case::parent_with_own_content(
        "- Head\n  - deep\n\n  Tail\n",
        vec![false, false, false],
        vec![false, false, true]
    )]
    fn holds_next_marks_only_a_reconstructed_marker(
        #[case] source: &str,
        #[case] holds_next: Vec<bool>,
        #[case] continuation: Vec<bool>,
    ) {
        let nodes = source.parse::<Markdown>().unwrap().nodes;
        let reordered = reorder(&nodes).unwrap();
        assert_eq!(reordered.holds_next, holds_next);
        assert_eq!(reordered.continuation, continuation);
    }
}
