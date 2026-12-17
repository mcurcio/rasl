//! Ports, nodes, the node registry and the graph builder. A port of `src/rasl/graph/`.
//!
//! The contracts every node and the runtime meet live here (S0 of the Rust port):
//!
//! - [`Node`]: a node's lifecycle (`start`, `pull`, `stop`) and the hooks the builder and
//!   the runtime call. Mirrors `graph/node/protocol.py` and `graph/node/base.py`.
//! - [`ports`]: what a port takes or makes ([`InputPortSpec`], [`OutputPortSpec`]) and a
//!   node's ordered set of them ([`PortSpecs`]).
//! - [`PortIo`]: how `pull` reads its inputs and writes its outputs.
//! - [`NodeContext`], [`TickContext`], [`Wiring`], [`Resources`]: what the runtime gives a node.
//! - [`NodeType`] and [`register_node!`]: node types by name, collected across crates.
//!
//! The builder, routing, counts, plan and order (S4) build on these.

pub mod buffers;
pub mod edge;
pub mod mailbox;
pub mod node;
pub mod ports;
pub mod testing;

pub use buffers::OutputBuffers;
pub use edge::{Edge, Slice};
pub use node::{
    base::{check_update, commit_update, prepare_update, BaseUpdate, NodeBase, PreparedUpdate},
    config::{
        node_config_schema, parse_config, parse_node_config, BaseNodeConfig, ConfigValue, Fps,
        NodeConfigError, BASE_SETTINGS,
    },
    context::{
        BackgroundTask, ClockFn, EndOfTick, Lease, NodeContext, PushBatchError, PushRefusal,
        PushSink, Pusher, ResourceError, ResourceKey, Resources,
    },
    error::NodeError,
    io::{Acquired, FrameHeader, PortIo},
    registry::{
        get_node_type, list_node_types, node_registry, restart_on_update, NodeKind, NodeType,
        PlanView, PlanWarningsFn, PositionalFn, UpdateFn,
    },
    tick::TickContext,
    wiring::Wiring,
    InputCountError, InputSize, Node, OutputSize, PlanWarning, UpdatePlan,
};
pub use ports::{
    group::PortSpecs,
    spec::{CountSpec, InputPortSpec, Keeps, OutputPortSpec, TypeRef},
};

#[doc(hidden)]
pub use inventory as __inventory;
