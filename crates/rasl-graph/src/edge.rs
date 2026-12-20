//! [`Edge`] and [`Slice`]: a connection between two ports. A port of `graph/edge.py` and
//! `graph/slices.py`.

use std::sync::Arc;

/// A run of a port's elements, `[start, end)`, as an edge reads or writes it; `end` `None`
/// is open-ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Slice {
    /// First element, 0-based, inclusive.
    pub start: usize,
    /// Element after the last, or `None` for open-ended.
    pub end: Option<usize>,
}

impl Slice {
    /// Whether the slice has no explicit end.
    pub fn is_open(&self) -> bool {
        self.end.is_none()
    }

    /// The slice's length on a port of `port_channels` elements, or `None` when both are
    /// unbounded. Negative when `start` is past the end, as Python's (a load error then
    /// reports it as written).
    pub fn length(&self, port_channels: Option<usize>) -> Option<i64> {
        let end = self.end.or(port_channels)?;
        Some(end as i64 - self.start as i64)
    }
}

/// A directed connection from an output port of one node to an input port of another.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Edge {
    /// The node that emits frames.
    pub source: Arc<str>,
    /// Its output port.
    pub source_port: Arc<str>,
    /// The node that receives them.
    pub target: Arc<str>,
    /// Its input port.
    pub target_port: Arc<str>,
    /// The run of the source port's elements read, or `None` for all.
    pub source_slice: Option<Slice>,
    /// The run of the target port's elements written, or `None` for all.
    pub target_slice: Option<Slice>,
    /// How many times the source's elements are tiled; 1 for once.
    pub repeat: usize,
    /// Tile until this many elements, if set.
    pub repeat_until: Option<usize>,
}

impl Edge {
    /// A whole-port edge, no slices or repeats.
    pub fn new(
        source: impl Into<Arc<str>>,
        source_port: impl Into<Arc<str>>,
        target: impl Into<Arc<str>>,
        target_port: impl Into<Arc<str>>,
    ) -> Self {
        Self {
            source: source.into(),
            source_port: source_port.into(),
            target: target.into(),
            target_port: target_port.into(),
            source_slice: None,
            target_slice: None,
            repeat: 1,
            repeat_until: None,
        }
    }
}
