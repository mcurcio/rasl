//! `Compose`: interleaves single-column inputs into the columns of one output. A port of
//! `nodes/color/compose_node.py`.
//!
//! ```text
//! node Compose sine_to_hsl {
//!     ports { hue; saturation; lightness; }
//!     connect sine hue;
//!     fill saturation 1;
//!     fill lightness 0.5;
//!     output_type hsl;
//! }
//! ```

use std::collections::BTreeMap;
use std::sync::Arc;

use ndarray::Array2;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, Edge, FrameHeader, InputCountError, InputPortSpec,
    InputSize, Node, NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, OutputSize,
    PortIo, PortSpecs, TickContext,
};
use rasl_signal::{get_payload_type, Frame, PayloadType, MATRIX};
use serde::{Deserialize, Deserializer};

use crate::support::{check, node_accessors, parse, schema, stamp_from, NodeBase};

/// A `Compose` node's settings (Python's `ComposeNode.Config`).
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ComposeConfig {
    /// The settings every node has (read by [`crate::support::parse`]).
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Input port names in interleave order; a `ports { a; b; }` block gives them as a map
    /// whose keys are taken in order.
    #[serde(deserialize_with = "read_ports")]
    #[schemars(description = "Input port names in interleave order", length(min = 1))]
    pub ports: Vec<String>,
    /// Constant values for unconnected ports: a map, one `fill <port> <value>` pair, or
    /// several pairs.
    #[serde(default, deserialize_with = "read_fill")]
    #[schemars(description = "Constant values for unconnected ports")]
    pub fill: BTreeMap<String, f64>,
    /// The output's payload type: `array`, a registered name (`color:okhsl`) or a bare color
    /// model (`hsl`).
    #[serde(default = "default_output_type")]
    #[schemars(
        description = "Output payload type: 'array', 'hsl', 'rgb', 'hsbk', or any ColorPayload model"
    )]
    pub output_type: String,
    /// Elements per port, when every port is filled.
    #[serde(default)]
    #[schemars(
        description = "Number of output channels per port (required when all ports use fill)"
    )]
    pub output_channels: Option<i64>,
}

crate::support::with_base!(ComposeConfig);

fn default_output_type() -> String {
    "array".to_string()
}

/// `ports` as a list, or the keys of a map in order (Python's `normalize_ports`).
fn read_ports<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    match ConfigValue::deserialize(d)? {
        ConfigValue::Object(map) => Ok(map.keys().cloned().collect()),
        other => Vec::<String>::deserialize(other).map_err(serde::de::Error::custom),
    }
}

/// A number as Python's `float()` reads it.
fn float_of(value: &ConfigValue) -> Result<f64, String> {
    match value {
        ConfigValue::Number(n) => n.as_f64().ok_or_else(|| format!("{n} is not a float")),
        ConfigValue::Bool(b) => Ok(f64::from(u8::from(*b))),
        ConfigValue::String(s) => crate::literal::py_float(s),
        other => Err(format!(
            "float() argument must be a string or a real number, not {other}"
        )),
    }
}

/// `fill` as a map (Python's `normalize_fill`): a map as it is; `[[port, value], ..]`; one
/// `[port, value]`; anything else is no fill.
fn read_fill<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<String, f64>, D::Error> {
    let value = ConfigValue::deserialize(d)?;
    let err = serde::de::Error::custom;
    let mut out = BTreeMap::new();
    match value {
        ConfigValue::Null => {}
        ConfigValue::Object(map) => {
            for (k, v) in map {
                out.insert(k, float_of(&v).map_err(err)?);
            }
        }
        ConfigValue::Array(items) => match items.first() {
            Some(ConfigValue::Array(_)) => {
                for pair in &items {
                    let (Some(name), Some(v)) = (pair.get(0), pair.get(1)) else {
                        return Err(err("a fill pair is a port and a value".to_string()));
                    };
                    // pydantic's `dict[str, float]` takes only string keys
                    let ConfigValue::String(name) = name else {
                        return Err(err(format!(
                            "fill.{name}.[key]: Input should be a valid string"
                        )));
                    };
                    let name = name.clone();
                    out.insert(name, float_of(v).map_err(err)?);
                }
            }
            Some(ConfigValue::String(name)) if items.len() == 2 => {
                out.insert(name.clone(), float_of(&items[1]).map_err(err)?);
            }
            _ => {}
        },
        _ => {}
    }
    Ok(out)
}

impl ComposeConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a value that does not fit, or no ports.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let config: Self = parse(value)?;
        check::min_length("ports", config.ports.len(), 1)?;
        // Python fails on every pull instead (numpy: "negative dimensions are not allowed");
        // refused here, where the config names it
        if let Some(n) = config.output_channels {
            #[allow(clippy::cast_precision_loss)]
            check::ge("output_channels", n as f64, 0.0)?;
        }
        Ok(config)
    }
}

/// The payload type `output_type` names (Python's `_resolve_payload_cls`).
///
/// # Errors
/// Python's message when no type is registered under the name or `color:<name>`.
pub fn resolve_payload_type(name: &str) -> Result<&'static PayloadType, String> {
    let normalized = name.trim().to_lowercase();
    if matches!(normalized.as_str(), "array" | "matrix" | "") {
        return Ok(&MATRIX);
    }
    if let Some(ty) = get_payload_type(&normalized) {
        return Ok(ty);
    }
    // Backward-compatible fallback for bare color model names (e.g., "hsl").
    if !normalized.starts_with("color:") {
        if let Some(ty) = get_payload_type(&format!("color:{normalized}")) {
            return Ok(ty);
        }
    }
    Err(format!(
        "ComposeNode output_type '{name}' is not a registered payload type. \
         Use a name from the payload registry (e.g., 'array', 'color:okhsl')."
    ))
}

/// Interleaves its inputs' first columns into an N x P output, P the number of ports, in
/// port order. A filled port is its fill value in every row; a connected port with no
/// frame this pull is 0; a longer input is cut to N, a shorter one leaves 0 below it.
///
/// N is `output_channels` when set, else the first input frame's row count, kept from
/// then on. Nothing is written until N is known. The output is the last input frame read
/// (in any pull) with the new payload, or a frame of its own, stamped with the tick's wall
/// time, before any input has had a frame.
pub struct ComposeNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    port_names: Vec<String>,
    fills: BTreeMap<String, f64>,
    output_channels: Option<usize>,
    output_type: &'static PayloadType,
    resolved_length: Option<usize>,
    last_frame: Option<Frame>,
    topic: Arc<str>,
    /// This pull's input columns (handles on the input frames' data, let go of at the end
    /// of the pull) and the output's header: kept so a pull allocates nothing.
    columns: Vec<Option<Arc<Array2<f32>>>>,
    header: FrameHeader,
    /// The metadata of a frame made before any input was seen (`Frame::new`'s, empty).
    no_metadata: Arc<rasl_signal::Metadata>,
}

impl ComposeNode {
    /// A node with these settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] on `output_type` when it names no payload type.
    pub fn new(config: &ComposeConfig) -> Result<Self, NodeConfigError> {
        let output_type = resolve_payload_type(&config.output_type)
            .map_err(|e| NodeConfigError::field("output_type", e))?;
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let output_channels = config.output_channels.map(|n| n as usize);
        Ok(Self {
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new(
                config
                    .ports
                    .iter()
                    .map(|name| (name.clone(), InputPortSpec::new(&MATRIX))),
            ),
            // The output carries the configured type, so connections are checked against it
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(output_type).components(config.ports.len()),
            )]),
            port_names: config.ports.clone(),
            fills: config.fill.clone(),
            output_channels,
            output_type,
            resolved_length: output_channels,
            last_frame: None,
            topic: format!("compose.{}", config.base.id).into(),
            columns: Vec::with_capacity(config.ports.len()),
            header: FrameHeader {
                topic: Arc::from(""),
                timestamp: 0.0,
                payload_type: output_type,
                // typed_payload's labels: a model's type is labelled with its model
                tags: rasl_color::payloads::model_of_type(output_type)
                    .filter(|_| !std::ptr::eq(output_type, &rasl_color::COLOR))
                    .map(|m| {
                        rasl_color::payloads::tags(
                            m,
                            rasl_color::payloads::default_encoding(output_type),
                        )
                    })
                    .unwrap_or_default(),
                metadata: Arc::new(rasl_signal::Metadata::default()),
            },
            no_metadata: Arc::new(rasl_signal::Metadata::default()),
        })
    }

    fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&ComposeConfig::parse(config)?)?))
    }

    /// The N x P matrix of this pull (Python's `_compose_matrix`).
    #[allow(clippy::cast_possible_truncation)]
    fn compose(&self, count: usize, buffers: &[Option<Arc<Array2<f32>>>]) -> Array2<f32> {
        let mut out = Array2::<f32>::zeros((count, self.port_names.len()));
        for (i, name) in self.port_names.iter().enumerate() {
            if let Some(fill) = self.fills.get(name) {
                out.column_mut(i).fill(*fill as f32);
                continue;
            }
            let Some(buf) = &buffers[i] else { continue };
            if buf.ncols() == 0 {
                continue;
            }
            let n = buf.nrows().min(count);
            for row in 0..n {
                out[[row, i]] = buf[[row, 0]];
            }
        }
        out
    }
}

#[async_trait::async_trait]
impl Node for ComposeNode {
    node_accessors!();

    /// Pure with `output_channels`: a function of this tick's inputs. Without it the node
    /// keeps the length it first saw and fills ticks with no input to it, which a fresh
    /// node does not: Stateful.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        if self.output_channels.is_some() {
            rasl_graph::TimeModel::Pure
        } else {
            rasl_graph::TimeModel::Stateful
        }
    }

    /// The output's element count when the plan is built: every connected input's one
    /// count, or `output_channels` (owner, 2026-11-21).
    fn output_counts(
        &self,
        inputs: &BTreeMap<String, InputSize>,
    ) -> Result<BTreeMap<String, OutputSize>, InputCountError> {
        let mut count = self.output_channels;
        let mut named = count.map(|_| "output_channels".to_string());
        for name in &self.port_names {
            let Some(size_count) = inputs.get(name).and_then(|s| s.count) else {
                continue;
            };
            match count {
                None => {
                    count = Some(size_count);
                    named = Some(format!("'{name}'"));
                }
                Some(c) if c != size_count => {
                    return Err(InputCountError {
                        port: name.clone(),
                        message: format!(
                            "Compose inputs must have one element count: '{name}' has {size_count}, but {} has {c}",
                            named.as_deref().unwrap_or_default()
                        ),
                    });
                }
                Some(_) => {}
            }
        }
        Ok(BTreeMap::from([(
            "out".to_string(),
            OutputSize {
                count,
                components: None,
            },
        )]))
    }

    /// Every port has an incoming edge or a fill value.
    fn validate_connections(&self, incoming: &[Edge]) -> Result<(), String> {
        for name in &self.port_names {
            let connected = incoming.iter().any(|e| &*e.target_port == name);
            if !connected && !self.fills.contains_key(name) {
                return Err(format!("Port '{name}' has no connection and no fill value"));
            }
        }
        Ok(())
    }

    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let mut count = self.resolved_length;
        self.columns.clear();
        for name in &self.port_names {
            let frame = io.read(name)?;
            let data = frame
                .and_then(|f| f.payload().as_matrix())
                .map(|m| Arc::clone(m.shared_data()));
            if let Some(frame) = frame {
                if count.is_none() {
                    count = data.as_ref().map(|d| d.nrows());
                }
                self.last_frame = Some(frame.clone());
            }
            self.columns.push(data);
        }
        let Some(count) = count else {
            self.columns.clear();
            return Ok(());
        };
        self.resolved_length = Some(count);
        let result = self.write(count, tick, io);
        self.columns.clear();
        result
    }
}

impl ComposeNode {
    /// Fill the output with this pull's columns and commit it; a model's type whose width
    /// is not the ports' builds the frame as before (new_color regroups or refuses it).
    fn write(
        &mut self,
        count: usize,
        tick: &TickContext,
        io: &mut dyn PortIo,
    ) -> Result<(), NodeError> {
        let ty = self.output_type;
        let width = self.port_names.len();
        let colour = ty.is_a(&rasl_color::COLOR) && !std::ptr::eq(ty, &rasl_color::COLOR);
        if colour && ty.components != Some(width) {
            let data = self.compose(count, &self.columns);
            // The type's own complaint, as Python's ValueError surfaces (it wraps only a
            // TypeError, which no Rust payload constructor has)
            let payload = crate::color::typed_payload(ty, data)?;
            let frame = match &self.last_frame {
                Some(last) => last.with_payload(payload),
                None => Frame::new(Arc::clone(&self.topic), tick.wall_time, payload),
            };
            return io.write("out", frame);
        }
        match &self.last_frame {
            Some(last) => stamp_from(&mut self.header, last),
            None => {
                self.header.timestamp = tick.wall_time;
                if !Arc::ptr_eq(&self.header.topic, &self.topic) {
                    self.header.topic = Arc::clone(&self.topic);
                }
                if !Arc::ptr_eq(&self.header.metadata, &self.no_metadata) {
                    self.header.metadata = Arc::clone(&self.no_metadata);
                }
            }
        }
        let mut out = io.acquire_with("out", count, Some(width))?.buf;
        // compose(), into the buffer: a fill, or the first column's values, else 0
        for (i, name) in self.port_names.iter().enumerate() {
            let mut column = out.column_mut(i);
            if let Some(fill) = self.fills.get(name) {
                column.fill(*fill as f32);
                continue;
            }
            column.fill(0.0);
            let Some(buf) = &self.columns[i] else {
                continue;
            };
            if buf.ncols() == 0 {
                continue;
            }
            let n = buf.nrows().min(count);
            for row in 0..n {
                column[row] = buf[[row, 0]];
            }
        }
        io.commit("out", &self.header)
    }
}

register_node!(NodeType::new(
    "ComposeNode",
    NodeKind::Transform,
    ComposeNode::build,
    schema::<ComposeConfig>
)
.with_aliases(&["Compose"]));

#[cfg(test)]
mod tests;
