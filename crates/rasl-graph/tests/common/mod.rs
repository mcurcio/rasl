//! Test nodes and colour types for the graph tests: a node of any ports, with an optional
//! `output_counts` hook, and the few colour types the Python tests import from rasl.color
//! (rasl-graph does not depend on rasl-color, so these mimic its rules).

#![allow(dead_code, missing_docs)]

use std::any::Any;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use ndarray::Array2;
use rasl_graph::{
    BaseNodeConfig, Edge, GraphBuilder, InputCountError, InputPortSpec, InputSize, Node, NodeBase,
    OutputPortSpec, OutputSize, PortSpecs, Slice,
};
use rasl_signal::{
    register_payload_type, Frame, MatrixPayload, Payload, PayloadCoercionError, PayloadKind,
    PayloadType, Tags, MATRIX,
};

pub mod fixtures;

type Validate = fn(&[Edge]) -> Result<(), String>;
type Hook = Arc<
    dyn Fn(&BTreeMap<String, InputSize>) -> Result<BTreeMap<String, OutputSize>, InputCountError>
        + Send
        + Sync,
>;

/// A node of the given ports that does nothing when pulled.
pub struct Mock {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    hook: Option<Hook>,
    validate: Option<Validate>,
    time: rasl_graph::TimeModel,
}

impl Mock {
    /// A node of these ports.
    pub fn new(
        id: &str,
        inputs: Vec<(&'static str, InputPortSpec)>,
        outputs: Vec<(&'static str, OutputPortSpec)>,
    ) -> Self {
        Self {
            base: NodeBase::new(&BaseNodeConfig {
                id: id.to_string(),
                metadata: BTreeMap::new(),
                max_consecutive_errors: None,
            }),
            inputs: PortSpecs::new(inputs),
            outputs: PortSpecs::new(outputs),
            hook: None,
            validate: None,
            time: rasl_graph::TimeModel::Stateful,
        }
    }

    /// Give the node a time model (Stateful by default).
    pub fn time(mut self, model: rasl_graph::TimeModel) -> Self {
        self.time = model;
        self
    }

    /// Python's `_Ported`: one output `out` and one input `in` (plain matrices by default).
    pub fn ported(id: &str, out: Option<OutputPortSpec>, inp: Option<InputPortSpec>) -> Self {
        Self::new(
            id,
            vec![("in", inp.unwrap_or_else(|| InputPortSpec::new(&MATRIX)))],
            vec![("out", out.unwrap_or_else(|| OutputPortSpec::new(&MATRIX)))],
        )
    }

    /// Python's `_Node(id, out)` of the counts tests: `in` a plain matrix, `out` as given.
    pub fn with_out(id: &str, out: OutputPortSpec) -> Self {
        Self::ported(id, Some(out), None)
    }

    /// A matrix output of a fixed count and a matrix input.
    pub fn counted(id: &str, count: usize) -> Self {
        Self::with_out(id, OutputPortSpec::new(&MATRIX).count(fixed(count)))
    }

    /// Give the node an `output_counts` hook.
    pub fn hook(
        mut self,
        f: impl Fn(
                &BTreeMap<String, InputSize>,
            ) -> Result<BTreeMap<String, OutputSize>, InputCountError>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.hook = Some(Arc::new(f));
        self
    }

    /// Give the node a `validate_connections` check.
    pub fn validate(mut self, f: fn(&[Edge]) -> Result<(), String>) -> Self {
        self.validate = Some(f);
        self
    }

    pub fn boxed(self) -> Box<dyn Node> {
        Box::new(self)
    }
}

#[async_trait::async_trait]
impl Node for Mock {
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
    fn output_counts(
        &self,
        inputs: &BTreeMap<String, InputSize>,
    ) -> Result<BTreeMap<String, OutputSize>, InputCountError> {
        match &self.hook {
            Some(hook) => hook(inputs),
            None => Ok(BTreeMap::new()),
        }
    }
    fn validate_connections(&self, incoming: &[Edge]) -> Result<(), String> {
        match self.validate {
            Some(f) => f(incoming),
            None => Ok(()),
        }
    }
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        self.time
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// A builder holding these nodes.
pub fn builder(nodes: Vec<Mock>) -> GraphBuilder {
    let mut builder = GraphBuilder::new();
    for node in nodes {
        builder.add_node(node.boxed()).unwrap();
    }
    builder
}

/// A fixed count.
pub fn fixed(n: usize) -> rasl_graph::CountSpec {
    rasl_graph::CountSpec::Fixed(n)
}

/// `Slice(start, end)`.
pub fn slice(start: usize, end: Option<usize>) -> Option<Slice> {
    Some(Slice { start, end })
}

/// A whole-port connection.
pub fn connect(
    b: &mut GraphBuilder,
    s: &str,
    sp: &str,
    t: &str,
    tp: &str,
) -> Result<(), rasl_graph::ConnectError> {
    b.connect(s, sp, t, tp, None, None, 1, None)
}

/// A recorder of what a hook was given.
pub fn recorder() -> Arc<Mutex<Vec<InputSize>>> {
    Arc::new(Mutex::new(Vec::new()))
}

/// `n` rows of `cols` columns; row i holds `start + i` in every column.
pub fn rows(n: usize, cols: usize, start: f32) -> Array2<f32> {
    Array2::from_shape_fn((n, cols), |(i, _)| start + i as f32)
}

/// A frame of a plain matrix.
pub fn frame(data: Array2<f32>) -> Frame {
    Frame::new("t", 0.0, MatrixPayload::new(data))
}

/// A frame of a payload of `ty`, tagged with its model.
pub fn typed_frame(ty: &'static PayloadType, model: Option<&str>, data: Array2<f32>) -> Frame {
    let tags = Tags {
        model: model.map(Arc::from),
        encoding: None,
    };
    Frame::new("t", 0.0, MatrixPayload::of_type(ty, data, tags).unwrap())
}

// Colour types, as rasl.color declares them (rasl-color is the real home; S3).

fn model_of(ty: &'static PayloadType) -> Option<&'static str> {
    ty.model
}

fn colour_from_data(
    ty: &'static PayloadType,
    m: &MatrixPayload,
) -> Result<Payload, PayloadCoercionError> {
    let target = if model_of(ty).is_none() { &RGB } else { ty };
    let want = model_of(target).unwrap();
    if let Some(model) = &m.tags().model {
        if &**model != want {
            return Err(PayloadCoercionError::new(format!(
                "{} of model {model} cannot be made a {} ({want}): convert it with a Color node",
                m.payload_type().class_name,
                target.class_name
            )));
        }
    }
    let tags = Tags {
        model: Some(Arc::from(want)),
        encoding: m.tags().encoding.clone(),
    };
    MatrixPayload::of_type(target, m.data().clone(), tags)
        .map(Payload::Matrix)
        .map_err(|e| PayloadCoercionError::new(e.0))
}

pub static COLOR: PayloadType = PayloadType {
    from_data: Some(colour_from_data),
    coerced_type: Some(|ty, other| if other.is_a(ty) { ty } else { &RGB }),
    ..PayloadType::plain(
        "ColorPayload",
        "color",
        Some(&MATRIX),
        Some(3),
        PayloadKind::Matrix,
    )
};

/// The test types' colour conversion (rasl-color's real one is S3's): the values plus 100,
/// tagged with the target's model, so a test sees that a conversion ran.
pub fn plus_100_to_model(
    target: &'static PayloadType,
    m: &MatrixPayload,
) -> Result<MatrixPayload, rasl_signal::PayloadError> {
    let tags = Tags {
        model: target.model.map(Arc::from),
        encoding: None,
    };
    MatrixPayload::of_type(target, m.data().mapv(|v| v + 100.0), tags)
        .map_err(|e| rasl_signal::PayloadError(e.to_string()))
}

macro_rules! colour {
    ($name:ident, $class:literal, $model:literal, $width:literal) => {
        pub static $name: PayloadType = PayloadType {
            from_data: Some(colour_from_data),
            model: Some($model),
            to_model: Some(plus_100_to_model),
            ..PayloadType::plain(
                $class,
                "color",
                Some(&COLOR),
                Some($width),
                PayloadKind::Matrix,
            )
        };
    };
}

colour!(RGB, "RgbColorPayload", "srgb", 3);
colour!(HSBK, "HsbkColorPayload", "hsbk", 4);
colour!(OKLAB, "OklabColorPayload", "oklab", 3);
colour!(HSL, "HslColorPayload", "hsl", 3);

register_payload_type!(COLOR, "color");
register_payload_type!(RGB, "color:rgb", "color:srgb");
register_payload_type!(HSBK, "color:hsbk");
register_payload_type!(OKLAB, "color:oklab");
register_payload_type!(HSL, "color:hsl");
