//! Rises: the count of a bool's off-to-on changes, so a level (a cron schedule, a
//! Threshold, a switch) can drive an input that takes a count (a CueStack's `go`). Rust
//! only.

use std::sync::Arc;

use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, InputPortSpec, Node, NodeConfigError,
    NodeContext, NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext,
};
use rasl_signal::{rose, RollingCounter, BOOL, COUNTER};
use serde::Deserialize;

use crate::support::{node_accessors, parse, schema, MakeFrame, NodeBase};

/// Settings of a Rises node: the base settings only.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RisesConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
}

crate::support::with_base!(RisesConfig);

impl RisesConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a setting it does not have.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        parse(value)
    }
}

/// Counts the off-to-on changes of its input (bool, 1 element) that its pulls see
/// ([`rose`]): its output `out` (counter) advances by one at each pull whose input is true
/// after a pull whose input was false. The first frame never counts, so a start or a
/// restart never fires; a pull with no input frame changes nothing. It samples: an off and
/// on again between two of its pulls is not seen (a source that counts its own moments, a
/// Home Assistant button, is exact).
///
/// It owns its count: each start begins it at 0 of a new source, so a reader takes nothing
/// from a restart. It writes `out` at every pull, from its first. Allocates nothing.
pub struct RisesNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    topic: Arc<str>,
    count: RollingCounter,
    /// The input at the last pull that read one.
    last: Option<bool>,
}

impl RisesNode {
    /// A node with these settings.
    pub fn new(config: &RisesConfig) -> Self {
        Self {
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new([(
                "input",
                InputPortSpec::new(&BOOL)
                    .count(CountSpec::Fixed(1))
                    .describe("The level whose off-to-on changes are counted"),
            )]),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&COUNTER).describe("The count of off-to-on changes"),
            )]),
            topic: format!("rises.{}", config.base.id).into(),
            count: RollingCounter::start(),
            last: None,
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&RisesConfig::parse(value)?)))
    }
}

#[async_trait::async_trait]
impl Node for RisesNode {
    node_accessors!();

    /// Begin the count at 0, of a new source, and forget the input.
    async fn start(&mut self, _ctx: &NodeContext) -> Result<(), NodeError> {
        self.count = RollingCounter::start();
        self.last = None;
        Ok(())
    }

    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let on = io
            .read("input")?
            .and_then(|f| f.payload().as_matrix())
            .map(|m| m.data().iter().next().is_some_and(|v| *v != 0.0));
        if let Some(on) = on {
            if rose(self.last, on) {
                self.count = self.count.advanced(1);
            }
            self.last = Some(on);
        }
        let frame = self.base.frame(&self.topic, tick.wall_time, self.count);
        io.write("out", frame)
    }
}

register_node!(NodeType::new(
    "RisesNode",
    NodeKind::Transform,
    RisesNode::build,
    schema::<RisesConfig>
)
.with_aliases(&["Rises"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use rasl_graph::testing::{alloc::allocations, TestIo};
    use rasl_signal::{CountReader, Frame};
    use serde_json::json;

    fn level(on: bool) -> Frame {
        Frame::new(
            "t",
            0.0,
            rasl_signal::MatrixPayload::of_type(
                &BOOL,
                ndarray::Array2::from_elem((1, 1), if on { 1.0 } else { 0.0 }),
                Default::default(),
            )
            .unwrap(),
        )
    }

    fn rises() -> RisesNode {
        RisesNode::new(&RisesConfig::parse(&with_id("r", json!({}))).unwrap())
    }

    fn out(io: &TestIo) -> RollingCounter {
        *io.last("out").unwrap().payload().as_counter().unwrap()
    }

    /// Pull once with `input` (or no frame) and give the count.
    fn pull(node: &mut RisesNode, io: &mut TestIo, input: Option<bool>) -> RollingCounter {
        match input {
            Some(on) => io.set("input", level(on)),
            None => io.clear("input"),
        };
        rasl_graph::testing::pull(node, &tick(0, 0.0, 0.0), io).unwrap();
        out(io)
    }

    #[test]
    fn test_it_counts_off_to_on_changes_never_the_first_frame() {
        let mut node = rises();
        let mut io = TestIo::for_node(&node);
        let values: Vec<u64> = [
            None,
            Some(true),
            Some(true),
            Some(false),
            Some(true),
            None,
            Some(true),
            Some(false),
            None,
            Some(true),
        ]
        .into_iter()
        .map(|input| pull(&mut node, &mut io, input).value())
        .collect();
        // Written from its first pull; on from its first frame is no change; a missing frame
        // changes nothing (true, none, true is not a rise; false, none, true is)
        assert_eq!(values, [0, 0, 0, 0, 1, 1, 1, 1, 1, 2]);
    }

    #[test]
    fn test_each_start_is_a_new_source_so_a_reader_takes_nothing_from_a_restart() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let ctx = rasl_graph::NodeContext::new(
            "r",
            Arc::new(rasl_graph::testing::UnsharedResources::default()),
            rasl_graph::Wiring::default(),
            |_| {},
            |_| None,
        );
        let mut reader = CountReader::default();
        let mut node = rises();
        rt.block_on(node.start(&ctx)).unwrap();
        let mut io = TestIo::for_node(&node);
        let mut seen = 0;
        for input in [false, true, false, true] {
            seen += reader.read(Some(pull(&mut node, &mut io, Some(input))));
        }
        assert_eq!(seen, 2);
        let before = out(&io);
        // A restart (a new node, started) with the input held on: its count is 0 of a new
        // source, which the reader takes as a first reading, and on is no change
        let mut node = rises();
        rt.block_on(node.start(&ctx)).unwrap();
        let mut io = TestIo::for_node(&node);
        let after = pull(&mut node, &mut io, Some(true));
        assert_ne!(after.source(), before.source());
        assert_eq!(reader.read(Some(after)), 0);
        // Then each change after the restart counts once
        for input in [false, true, true, false, true] {
            seen += reader.read(Some(pull(&mut node, &mut io, Some(input))));
        }
        assert_eq!(seen, 4);
        // Starting the same node again is a new source too
        let source = out(&io).source();
        rt.block_on(node.start(&ctx)).unwrap();
        assert_ne!(pull(&mut node, &mut io, Some(true)).source(), source);
    }

    #[test]
    fn test_a_pull_allocates_nothing() {
        let mut node = rises();
        let mut io = TestIo::for_node(&node);
        let (on, off) = (level(true), level(false));
        for _ in 0..2 {
            rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.0), &mut io).unwrap();
            io.buffers_mut("out").unwrap().publish();
        }
        for frame in [&off, &on, &off] {
            io.set("input", frame.clone());
            let pulled = allocations(|| {
                node.pull(&tick(0, 0.0, 0.0), &mut io).unwrap();
                io.buffers_mut("out").unwrap().publish();
            });
            assert_eq!(pulled, 0);
        }
    }
}
