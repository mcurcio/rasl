//! How a node's output depends on time ([`TimeModel`]), and what that makes of each output
//! of a plan ([`Seekability`]). Rust only: Python has no counterpart.
//!
//! The editor's preview (rasl-e7v) can show an output at any `t` only when the output is a
//! function of `t`: a node says whether it is one, and the plan works out which outputs
//! are, from their node and everything upstream.

/// How a node's payloads depend on time ([`Node::time_model`](crate::Node::time_model)).
///
/// Per node, not per type: it can depend on the node's settings (a RandomMap with a `seed`
/// is Pure, one without is Stateful).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimeModel {
    /// Its payloads depend on earlier pulls (`dt`, smoothing, a phase or offset it
    /// accumulates, a value it holds, entropy drawn at build): it can only run forward
    /// from where it is. The default.
    Stateful,
    /// Its payloads are a function of its show time (`tick.show.t`, its clock's time; the
    /// wall-clock `tick.t` on the root clock), its settings and this tick's input payloads
    /// alone, for input shapes that do not change: a fresh node with the same
    /// settings, pulled once at `t`, makes the same payloads as a node that has run, and
    /// pulls in any order of `t` make the same payloads. Headers (the frame's stamp,
    /// topic, metadata) are not payloads. Prove it with
    /// [`testing::assert_pure`](crate::testing::assert_pure).
    Pure,
    /// Follows the outside world: pushed input, the wall clock, a device.
    External,
}

impl TimeModel {
    /// The name the plan's `describe` shows: `stateful`, `pure` or `external`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stateful => "stateful",
            Self::Pure => "pure",
            Self::External => "external",
        }
    }
}

/// What a plan can promise about one output's frames over time
/// ([`ExecutionPlan::seekability`](crate::ExecutionPlan::seekability)).
///
/// Ordered from most to least seekable: an output is as little seekable as the least
/// seekable thing it depends on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Seekability {
    /// Computable at any `t`, in any order, by fresh nodes: its node is Pure and so is
    /// everything upstream, with no cycle.
    Seekable,
    /// Only by running forward from the start: its node or something upstream is Stateful,
    /// or it reads a back edge (a value from the previous tick).
    ForwardOnly,
    /// Only live: its node or something upstream is External, or the output is pushed.
    Live,
}

impl Seekability {
    /// The name the plan's `describe` shows: `seekable`, `forward_only` or `live`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Seekable => "seekable",
            Self::ForwardOnly => "forward_only",
            Self::Live => "live",
        }
    }

    /// What a node's own time model allows its outputs, before anything upstream counts.
    pub fn of_model(model: TimeModel) -> Self {
        match model {
            TimeModel::Pure => Self::Seekable,
            TimeModel::Stateful => Self::ForwardOnly,
            TimeModel::External => Self::Live,
        }
    }
}
