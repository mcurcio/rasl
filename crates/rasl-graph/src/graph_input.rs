//! [`GraphInputNode`]: the plan node an input port of a node of a graph type runs as. A
//! port of `graph/node/graph_input.py`.
//!
//! A node of a graph type (`graph Blend { input a; ... }`) is expanded at build into its
//! type's nodes. Each of its input ports becomes one plan node, `<node>/<input>`
//! (`tint/a`): what the outside `connect` lines fill, and what the type's inner lines read.
//! It is not registered, so no config can name it: only the config builder makes one.

use std::any::Any;

use rasl_signal::{FRAME_PAYLOAD, MATRIX};

use crate::node::base::NodeBase;
use crate::node::config::BaseNodeConfig;
use crate::node::error::NodeError;
use crate::node::io::PortIo;
use crate::node::tick::TickContext;
use crate::node::Node;
use crate::ports::group::PortSpecs;
use crate::ports::spec::{InputPortSpec, OutputPortSpec};

/// A pass-through plan node `<node>/<input>`: one input `in` (any payload type), one output
/// `out` that passes on what `in` receives (`same_as` `in`), typed as what feeds it and as
/// many elements long; a matrix when nothing feeds it.
pub struct GraphInputNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
}

impl GraphInputNode {
    /// The node `id`.
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            base: NodeBase::new(&BaseNodeConfig {
                id: id.into(),
                metadata: Default::default(),
                max_consecutive_errors: None,
            }),
            inputs: PortSpecs::new([("in", InputPortSpec::new(&FRAME_PAYLOAD))]),
            outputs: PortSpecs::new([("out", OutputPortSpec::new(&MATRIX).same_as(&["in"]))]),
        }
    }
}

#[async_trait::async_trait]
impl Node for GraphInputNode {
    /// Pure: Passes this tick's input on.
    fn time_model(&self, _wiring: &crate::Wiring) -> crate::TimeModel {
        crate::TimeModel::Pure
    }

    fn base(&self) -> &NodeBase {
        &self.base
    }

    fn base_mut(&mut self) -> &mut NodeBase {
        &mut self.base
    }

    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }

    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }

    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        if let Some(frame) = io.read("in")?.cloned() {
            io.write("out", frame)?;
        }
        Ok(())
    }

    fn type_name(&self) -> &'static str {
        "GraphInputNode"
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
