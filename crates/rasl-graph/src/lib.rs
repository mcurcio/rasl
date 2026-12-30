//! Ports, nodes, the node registry and the graph builder.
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
//! On these (S4 of the Rust port):
//!
//! - [`GraphBuilder`]: add nodes, connect them, validate, and build an [`ExecutionPlan`].
//! - [`errors`]: why a connection or a plan is refused ([`ConnectError`], [`GraphError`]),
//!   and why a frame cannot reach a port ([`CoercionError`]).
//! - [`counts`], [`order`], [`routing`]: element counts, the node order and back edges, and
//!   the program that builds each input port's frame.

pub mod buffers;
pub mod builder;
pub mod counts;
pub mod edge;
pub mod errors;
pub mod graph_input;
pub mod handoff;
pub mod mailbox;
pub mod node;
pub mod node_map;
pub mod order;
pub mod plan;
pub mod plan_dump;
pub mod ports;
pub mod routing;
pub mod seek;
mod spec_ext;
pub mod testing;
pub mod view;

pub use buffers::OutputBuffers;
pub use builder::{GraphBuilder, OutputShape};
pub use counts::PortKey;
pub use errors::{
    CoercionError, ConnectDetails, ConnectError, ConnectProblem, Endpoint, ErrorClass, GraphError,
};
pub use graph_input::GraphInputNode;
pub use node_map::NodeMap;
pub use order::EdgeKey;
pub use plan::{ExecutionPlan, NodeShape};
pub use plan_dump::{python_comparable, PLAN_DUMP_FORMAT};
pub use routing::{CopySliceOp, EdgeOp, InputPortProgram, RepeatSliceOp};
pub use seek::{cut_for_seek, CaptureFactory, SeekCut, SeekRefusal, CAPTURE_ID_PREFIX};
pub use view::{GraphEdge, GraphNode, GraphView};

pub use edge::{Edge, Slice};
pub use node::{
    base::{check_update, commit_update, prepare_update, BaseUpdate, NodeBase, PreparedUpdate},
    config::{
        node_config_schema, parse_config, parse_node_config, BaseNodeConfig, ConfigValue, Fps,
        NodeConfigError, BASE_SETTINGS,
    },
    context::{
        BackgroundTask, ClockFn, EndOfTick, JitterMode, JitterSpec, Lease, NodeContext,
        PushBatchError, PushRefusal, PushSink, PushStamp, Pusher, ResourceError, ResourceKey,
        Resources,
    },
    count::{Counter, NodeCount, Problems},
    error::NodeError,
    io::{Acquired, FrameHeader, PortIo},
    registry::{
        get_node_type, list_node_types, node_registry, restart_on_update, NodeKind, NodeType,
        PlanView, PlanWarningsFn, PositionalFn, UpdateFn,
    },
    tick::{
        followed_clocks, integrated_clocks, ClockId, ClockInput, ClockSpec, ShowTime, TickContext,
    },
    time::{Seekability, TimeModel},
    wiring::Wiring,
    InputCountError, InputSize, Node, OutputSize, PlanWarning, UpdatePlan,
};
pub use ports::{
    group::PortSpecs,
    spec::{CountSpec, InputPortSpec, Keeps, OutputPortSpec, TypeRef},
};

#[doc(hidden)]
pub use inventory as __inventory;
