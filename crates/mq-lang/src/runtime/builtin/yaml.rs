//! YAML loading with limits on the memory and depth that anchors and aliases can cost.

use std::collections::HashMap;

use yaml_rust2::parser::{MarkedEventReceiver, Parser};
use yaml_rust2::scanner::Marker;
use yaml_rust2::{Event, ScanError, Yaml, YamlLoader};

const MAX_ALIAS_DEPTH: usize = 64;
const MAX_COPY_NODES: usize = 100_000;
const MAX_COPY_BYTES: usize = 10 * 1024 * 1024;

#[derive(Clone, Copy)]
struct AnchorMetrics {
    nodes: usize,
    bytes: usize,
    depth: usize,
}

struct Frame {
    anchor_id: usize,
    nodes: usize,
    bytes: usize,
    max_child_depth: usize,
    /// Whether this node or an ancestor has an anchor.
    anchored: bool,
}

#[derive(Default)]
struct Check {
    open: Vec<Frame>,
    anchors: HashMap<usize, AnchorMetrics>,
    copied_nodes: usize,
    copied_bytes: usize,
    error: Option<ScanError>,
}

impl Check {
    fn in_anchor(&self) -> bool {
        self.open.last().is_some_and(|frame| frame.anchored)
    }

    fn charge(&mut self, copy: AnchorMetrics, mark: Marker) -> bool {
        self.copied_nodes = self.copied_nodes.saturating_add(copy.nodes);
        self.copied_bytes = self.copied_bytes.saturating_add(copy.bytes);
        let message = if self.copied_nodes > MAX_COPY_NODES {
            "anchor and alias copies exceed maximum node limit"
        } else if self.copied_bytes > MAX_COPY_BYTES {
            "anchor and alias copies exceed maximum byte limit"
        } else {
            return true;
        };
        self.error = Some(ScanError::new(mark, message));
        false
    }

    fn record_child(&mut self, child: AnchorMetrics) {
        if let Some(parent) = self.open.last_mut() {
            parent.nodes = parent.nodes.saturating_add(child.nodes);
            parent.bytes = parent.bytes.saturating_add(child.bytes);
            parent.max_child_depth = parent.max_child_depth.max(child.depth);
        }
    }
}

impl MarkedEventReceiver for Check {
    fn on_event(&mut self, ev: Event, mark: Marker) {
        if self.error.is_some() {
            return;
        }
        match ev {
            Event::DocumentStart => {
                self.open.clear();
                self.anchors.clear();
            }
            Event::SequenceStart(id, _) | Event::MappingStart(id, _) => {
                let anchored = id != 0 || self.in_anchor();
                self.open.push(Frame {
                    anchored,
                    anchor_id: id,
                    nodes: 1,
                    bytes: 0,
                    max_child_depth: 0,
                });
            }
            Event::SequenceEnd | Event::MappingEnd => {
                if let Some(frame) = self.open.pop() {
                    let metrics = AnchorMetrics {
                        nodes: frame.nodes,
                        bytes: frame.bytes,
                        depth: frame.max_child_depth.saturating_add(1),
                    };
                    if frame.anchor_id != 0 {
                        self.anchors.insert(frame.anchor_id, metrics);
                        // An outermost anchor copies at most the input plus its aliases.
                        if self.in_anchor() && !self.charge(metrics, mark) {
                            return;
                        }
                    }
                    self.record_child(metrics);
                }
            }
            Event::Scalar(value, _, id, _) => {
                let metrics = AnchorMetrics {
                    nodes: 1,
                    bytes: value.len(),
                    depth: 1,
                };
                if id != 0 {
                    self.anchors.insert(id, metrics);
                    if self.in_anchor() && !self.charge(metrics, mark) {
                        return;
                    }
                }
                self.record_child(metrics);
            }
            Event::Alias(id) => {
                if id != 0 && self.open.iter().any(|frame| frame.anchor_id == id) {
                    self.error = Some(ScanError::new(mark, "alias refers to its own anchor"));
                    return;
                }
                let metrics = self.anchors.get(&id).copied().unwrap_or(AnchorMetrics {
                    nodes: 1,
                    bytes: 0,
                    depth: 1,
                });
                if !self.charge(metrics, mark) {
                    return;
                }
                if self.open.len().saturating_add(metrics.depth) > MAX_ALIAS_DEPTH {
                    self.error = Some(ScanError::new(mark, "alias expansion exceeds maximum depth limit"));
                    return;
                }
                self.record_child(metrics);
            }
            _ => {}
        }
    }
}

/// Loads YAML documents after rejecting unsafe aliases.
pub(crate) fn load(s: &str) -> Result<Vec<Yaml>, ScanError> {
    check_aliases(s)?;
    YamlLoader::load_from_str(s)
}

/// Rejects cyclic YAML aliases, alias expansions that are too deep, and documents whose
/// loading would deep-copy too many nodes or bytes. The loader copies the payload of each
/// alias and keeps a copy of each anchored node, so nested anchors multiply memory use.
fn check_aliases(s: &str) -> Result<(), ScanError> {
    // Aliases cannot exist without an anchor.
    if !s.contains('&') {
        return Ok(());
    }
    let mut check = Check::default();
    Parser::new(s.chars()).load(&mut check, true)?;
    check.error.map_or(Ok(()), Err)
}
