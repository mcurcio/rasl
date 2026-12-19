//! [`MqttInNode`] (`MqttIn`) and [`MqttOutNode`] (`MqttOut`): float vectors exchanged with
//! Home Assistant, or any MQTT client, as JSON arrays of numbers, on rasl's topic layout and
//! with no discovery (they are not Home Assistant entities).
//!
//! Owner, 2026-12-19: "The base communication between rasl and Hass for arbitrary exchange can
//! be float vectors".
//!
//! - `MqttIn` is a [`Controlled`] model: a JSON array of `size` numbers on
//!   `<client_id>/<object_id>/set` becomes its `values` output, echoed retained on
//!   `<client_id>/<object_id>/state`, and restored from there across a reload or restart, as
//!   every entity Home Assistant controls is ([`ControlledNode`]).
//! - `MqttOut` is a [`Reported`] model: its `values` input, flattened row-major, is published
//!   on `<client_id>/<object_id>/state` when it changes and on every connect
//!   ([`ReportedNode`]).
//!
//! The messages ([`encode_values`], [`decode_values`]) are pure.

use ndarray::Array2;
use rasl_graph::{
    register_node, CountSpec, InputPortSpec, NodeConfigError, NodeKind, NodeType, OutputPortSpec,
    PortSpecs,
};
use rasl_signal::{MatrixPayload, Payload, MATRIX};
use rasl_units::Frequency;
use serde::Deserialize;
use serde_json::Value;

use super::controlled::{Commanded, Controlled, ControlledNode};
use super::entity::{entity_conflicts, Component, EntityIdentity};
use super::reported::{Reported, ReportedNode};
use crate::common::value_error;

/// The largest `size` an `MqttIn` takes.
pub const MAX_SIZE: u32 = 1024;

/// The name of `MqttIn`'s output and `MqttOut`'s input.
pub const VALUES: &str = "values";

/// A vector of numbers; two are equal when every number is the same bit for bit, so a NaN
/// equals itself and an unchanged vector holding one is not published again.
#[derive(Debug, Default)]
pub struct FloatVector(pub Vec<f32>);

impl Clone for FloatVector {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }

    /// Into this vector's buffer: allocates only when it must grow (what `pull` relies on;
    /// a derived `clone_from` would allocate every time).
    fn clone_from(&mut self, source: &Self) {
        self.0.clone_from(&source.0);
    }
}

impl PartialEq for FloatVector {
    fn eq(&self, other: &Self) -> bool {
        self.0.len() == other.0.len()
            && self
                .0
                .iter()
                .zip(&other.0)
                .all(|(a, b)| a.to_bits() == b.to_bits())
    }
}

/// `values` as a JSON array: each finite number in the shortest decimal text that reads back
/// as the same float32 (`0.25`, `3`), NaN and the infinities as `null`. UTF-8.
pub fn encode_values(values: &[f32]) -> Vec<u8> {
    let mut text = String::with_capacity(2 + values.len() * 8);
    text.push('[');
    for (i, v) in values.iter().enumerate() {
        if i > 0 {
            text.push(',');
        }
        if v.is_finite() {
            text.push_str(&v.to_string());
        } else {
            text.push_str("null");
        }
    }
    text.push(']');
    text.into_bytes()
}

/// `payload` read as exactly `size` finite numbers (each finite as a float32 too).
///
/// # Errors
/// Why it cannot be: not JSON, not an array, another length, or an element that is not a
/// finite number (`null`, a string, `1e39`).
pub fn decode_values(payload: &[u8], size: usize) -> Result<Vec<f32>, String> {
    let value: Value =
        serde_json::from_slice(payload).map_err(|e| format!("not a JSON array: {e}"))?;
    let Value::Array(items) = value else {
        return Err(format!("not a JSON array of {size} numbers: {value}"));
    };
    if items.len() != size {
        return Err(format!(
            "an array of {} numbers, not the {size} this node takes",
            items.len()
        ));
    }
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            item.as_f64()
                .map(|v| v as f32)
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("element {i} is not a finite number: {item}"))
        })
        .collect()
}

/// `MqttIn`'s own settings, beside the base settings and `object_id`.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Config")]
pub struct MqttInConfig {
    /// How many numbers it takes.
    #[schemars(
        range(min = 1, max = 1024),
        description = "How many numbers each message carries, 1 to 1024: the values output's width"
    )]
    pub size: u32,
}

/// `MqttIn` as a controlled model: a vector of `size` numbers.
#[derive(Debug, Clone)]
pub struct MqttIn {
    size: usize,
}

impl Controlled for MqttIn {
    type Settings = MqttInConfig;
    type State = FloatVector;
    const COMPONENT: Component = Component::MqttIn;

    /// Refuse a `size` outside 1 to [`MAX_SIZE`].
    fn from_settings(settings: MqttInConfig) -> Result<Self, NodeConfigError> {
        if !(1..=MAX_SIZE).contains(&settings.size) {
            return Err(value_error(
                "size",
                format!("size must be 1 to {MAX_SIZE}, got {}", settings.size),
            ));
        }
        Ok(Self {
            size: settings.size as usize,
        })
    }

    /// None: Home Assistant does not discover it.
    fn discovery(&self, _identity: &EntityIdentity) -> Option<serde_json::Value> {
        None
    }

    fn outputs(&self) -> PortSpecs<OutputPortSpec> {
        PortSpecs::new([(
            VALUES,
            OutputPortSpec::new(&MATRIX)
                .count(CountSpec::Fixed(1))
                .components(self.size)
                .pushed()
                .describe("The numbers last set, 1 x size; zeros until a message sets them"),
        )])
    }

    fn initial(&self) -> FloatVector {
        FloatVector(vec![0.0; self.size])
    }

    fn command(
        &self,
        _state: &FloatVector,
        payload: &[u8],
    ) -> Result<Commanded<FloatVector>, String> {
        decode_values(payload, self.size).map(|v| Commanded::exact(FloatVector(v)))
    }

    fn decode(&self, payload: &[u8]) -> Result<FloatVector, String> {
        decode_values(payload, self.size).map(FloatVector)
    }

    fn encode(&self, state: &FloatVector) -> Vec<u8> {
        encode_values(&state.0)
    }

    fn payloads(&self, state: &FloatVector) -> Vec<Payload> {
        let row = Array2::from_shape_vec((1, self.size), state.0.clone())
            .expect("a state holds size numbers");
        vec![MatrixPayload::new(row).into()]
    }
}

/// A vector of numbers any MQTT client sets (Home Assistant's `mqtt.publish`, say): a JSON
/// array of exactly `size` finite numbers on `<client_id>/<object_id>/set` becomes its
/// `values` output (matrix, 1 x `size`, pushed). Anything else is refused and logged once per
/// run of refusals. Zeros until the first message; it echoes what it took on
/// `<client_id>/<object_id>/state`, retained, and restores from there across a reload or a
/// restart (the lifecycle is [`ControlledNode`]'s). No discovery.
pub type MqttInNode = ControlledNode<MqttIn>;

register_node!(NodeType::new(
    Component::MqttIn.node_type(),
    NodeKind::Source,
    MqttInNode::build,
    MqttInNode::schema
)
.with_aliases(&["MqttIn"])
.with_plan_warnings(entity_conflicts));

fn default_fps() -> Frequency {
    Frequency::from_hz(10.0).expect("10 Hz is a frequency")
}

fn default_true() -> bool {
    true
}

/// `MqttOut`'s own settings, beside the base settings and `object_id`.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Config")]
pub struct MqttOutConfig {
    /// Whether the state is published retained.
    #[serde(default = "default_true")]
    #[schemars(
        description = "Publish retained, so a client that subscribes later gets the last values at once"
    )]
    pub retain: bool,
    /// How often it reads its input.
    #[serde(default = "default_fps")]
    #[schemars(description = "How often it reads its input (e.g. '10', '10hz')")]
    pub fps: Frequency,
}

/// `MqttOut` as a reported model: its input's numbers.
#[derive(Debug, Clone)]
pub struct MqttOut {
    settings: MqttOutConfig,
}

impl Reported for MqttOut {
    type Settings = MqttOutConfig;
    type Value = FloatVector;
    const COMPONENT: Component = Component::MqttOut;
    const INPUT: &'static str = VALUES;
    const DEFAULT_FPS: &'static str = "10hz";

    fn from_settings(settings: MqttOutConfig) -> Result<Self, NodeConfigError> {
        Ok(Self { settings })
    }

    fn fps(&self) -> Frequency {
        self.settings.fps
    }

    /// None: Home Assistant does not discover it.
    fn discovery(&self, _identity: &EntityIdentity) -> Option<serde_json::Value> {
        None
    }

    fn input(&self) -> InputPortSpec {
        InputPortSpec::new(&MATRIX)
            .describe("The numbers to publish: any matrix, flattened row by row")
    }

    /// The matrix's numbers, row by row, into `into`'s buffer.
    fn read(&self, data: &Array2<f32>, into: &mut FloatVector) {
        into.0.clear();
        into.0.extend(data.iter().copied());
    }

    fn payload(&self, value: &FloatVector) -> Vec<u8> {
        encode_values(&value.0)
    }

    fn retain(&self) -> bool {
        self.settings.retain
    }
}

/// Publishes its `values` input (any matrix, flattened row by row) as a JSON array of numbers
/// on `<client_id>/<object_id>/state`, read `fps` times a second (default 10 Hz): when it
/// changes, and again on every connect; retained unless `retain` is false. NaN and the
/// infinities are `null`. No discovery: an MQTT sensor in Home Assistant reads it. The
/// lifecycle is [`ReportedNode`]'s.
pub type MqttOutNode = ReportedNode<MqttOut>;

register_node!(NodeType::new(
    Component::MqttOut.node_type(),
    NodeKind::Sink,
    MqttOutNode::build,
    MqttOutNode::schema
)
.with_aliases(&["MqttOut"])
.with_plan_warnings(entity_conflicts));

#[cfg(test)]
mod tests;
