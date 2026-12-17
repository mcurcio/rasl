//! Graph-level tests of the colour nodes, through rasl-graph's builder: Python's
//! `tests/color/test_hue_table.py` (the graph half of the hue-table port coercion, bead
//! rasl-c3t; rasl-color ports the payload half) and
//! `tests/nodes/test_hue_table_ports.py`.

use std::any::Any;
use std::sync::Arc;

use rasl_color::hue_table::{Col, COLUMNS, ROWS};
use rasl_graph::{
    node_registry, CountSpec, GraphBuilder, InputPortSpec, Node, OutputPortSpec, PortSpecs,
};
use rasl_signal::{Frame, MatrixPayload, Metadata, MATRIX};

use super::*;
use crate::color::hue_stats::HueStatsNode;
use crate::color::PlainConfig;

const RED: [f32; 3] = [1.0, 0.0, 0.0];
const BLACK: [f32; 3] = [0.0, 0.0, 0.0];

/// Python's `_valid()`: the table of three red cells and one black.
fn valid() -> Array2<f32> {
    measure(&cells(&[(RED, 3), (BLACK, 1)]), 0.07)
        .data()
        .to_owned()
}

/// A source of a plain 362 x 7 matrix (Python's `_Plain`).
struct Plain {
    metadata: Metadata,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
}

impl Plain {
    fn new() -> Self {
        Self {
            metadata: Metadata::new(),
            inputs: PortSpecs::new(Vec::<(&str, InputPortSpec)>::new()),
            outputs: PortSpecs::new(vec![(
                "out",
                OutputPortSpec::new(&MATRIX)
                    .components(COLUMNS)
                    .count(CountSpec::Fixed(ROWS)),
            )]),
        }
    }
}

#[async_trait::async_trait]
impl Node for Plain {
    fn id(&self) -> &str {
        "plain"
    }
    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }
    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }
    fn metadata(&self) -> &Metadata {
        &self.metadata
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[test]
fn test_a_plain_matrix_coerces_through_a_hue_table_port_only_when_it_is_a_valid_table_graph_half() {
    let config: PlainConfig = serde_json::from_value(serde_json::json!({"id": "stats"})).unwrap();
    let mut builder = GraphBuilder::new();
    builder.add_node(Box::new(Plain::new())).unwrap();
    builder
        .add_node(Box::new(HueStatsNode::new(&config)))
        .unwrap();
    // the owner's implicit-coercion rule: it builds
    builder
        .connect("plain", "out", "stats", "input", None, None, 1, None)
        .unwrap();
    let mut plan = builder.build(false).unwrap();
    let program = plan
        .input_programs
        .get_mut(&(Arc::from("stats"), Arc::from("input")))
        .unwrap();

    let frames = |data: Array2<f32>| {
        let frame = Frame::new("t", 0.0, MatrixPayload::new(data));
        move |_: &str, _: &str, _: bool| Some(frame.clone())
    };

    let delivered = program.populate(&frames(valid()), None).unwrap().unwrap();
    let payload = delivered.payload().as_matrix().unwrap();
    assert!(payload.payload_type().is_a(&api::HUE_TABLE));

    let mut broken = valid();
    broken[[0, Col::N as usize]] = 0.5;
    let error = program.populate(&frames(broken), None).unwrap_err();
    let message = error.to_string();
    assert!(
        message.starts_with("plain.out into stats.input: ") && message.contains("sums to 1"),
        "{message}"
    );
}

/// (node type, port, description) of every input port, across every registered node that
/// builds from its id alone, typed to take hue tables.
fn hue_table_inputs() -> Vec<(&'static str, String, String)> {
    let mut found = Vec::new();
    for (name, ty) in node_registry() {
        let Ok(node) = (ty.build)(&serde_json::json!({"id": "n"})) else {
            continue;
        };
        for (port, spec) in node.inputs().iter() {
            if spec
                .resolve_payload_types()
                .iter()
                .any(|t| t.is_a(&api::HUE_TABLE))
            {
                found.push((*name, port.to_string(), spec.description.to_string()));
            }
        }
    }
    found
}

#[test]
fn test_every_hue_table_input_port_describes_the_table_layout() {
    let ports = hue_table_inputs();
    let names: Vec<(&str, &str)> = ports.iter().map(|(n, p, _)| (*n, p.as_str())).collect();
    // The nodes that read tables today (the test must see them, or it proves nothing)
    for wanted in [
        ("HueStats", "input"),
        ("HueDistance", "a"),
        ("HueDistance", "b"),
    ] {
        assert!(names.contains(&wanted), "{wanted:?} not in {names:?}");
    }
    let missing: Vec<_> = ports
        .iter()
        .filter(|(_, _, d)| !d.contains(api::TABLE_LAYOUT))
        .map(|(n, p, _)| (*n, p.clone()))
        .collect();
    assert!(missing.is_empty(), "{missing:?}");
}

#[test]
fn test_the_generic_slot_nodes_take_any_matrix_not_a_hue_table() {
    let ports = hue_table_inputs();
    for (node, _, _) in &ports {
        assert!(
            ![
                "SlotPicker",
                "SlotSum",
                "SelectColumns",
                "PadRows",
                "Shares",
                "HueColor"
            ]
            .contains(node),
            "{node} takes a hue table"
        );
    }
}
