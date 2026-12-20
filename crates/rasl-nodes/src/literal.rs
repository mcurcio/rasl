//! `Literal`: a source of one constant payload written in the config. A port of
//! `nodes/literal_node.py`.
//!
//! ```text
//! node literal static_hsl color:hsl [[1, 0, 0], [0.5, 0, 0]];
//! node literal gains matrix [[1.0, 0.9, 0.8, 0.7]];
//! ```

use std::sync::Arc;

use ndarray::Array2;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, Fps, InputPortSpec, Node,
    NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext,
};
use rasl_signal::{MatrixPayload, Payload};
use serde::Deserialize;

use crate::support::{node_accessors, MakeFrame, NodeBase};

/// A value as Python's `ast.literal_eval` reads it, with rasl's word forms for booleans
/// and null (`parse_literal`).
#[derive(Debug, Clone, PartialEq)]
pub enum LiteralValue {
    /// `None`, `none`, `null`.
    None,
    /// `True`, `true`, `on`, `yes`; `False`, `false`, `off`, `no`.
    Bool(bool),
    /// An integer.
    Int(i64),
    /// A float.
    Float(f64),
    /// A quoted string.
    Str(String),
    /// A list `[..]` or tuple `(..)`.
    List(Vec<LiteralValue>),
}

/// Parse a literal as the config wrote it (Python's `parse_literal`): numbers, quoted
/// strings, nested lists and tuples, booleans and null in either case.
///
/// # Errors
/// `Cannot parse literal: '<text>'` when the text is none of those.
pub fn parse_literal(literal: &str) -> Result<LiteralValue, String> {
    let normalized = literal.trim();
    match normalized.to_lowercase().as_str() {
        "true" | "on" | "yes" => return Ok(LiteralValue::Bool(true)),
        "false" | "off" | "no" => return Ok(LiteralValue::Bool(false)),
        "none" | "null" => return Ok(LiteralValue::None),
        _ => {}
    }
    let mut parser = Parser {
        text: normalized.as_bytes(),
        pos: 0,
    };
    let value = parser.value();
    parser.skip_ws();
    match value {
        Some(v) if parser.pos == parser.text.len() => Ok(v),
        _ => Err(format!(
            "Cannot parse literal: {}",
            rasl_units::py_repr_str(literal)
        )),
    }
}

/// A recursive-descent reader of the Python literal subset rasl configs use.
struct Parser<'a> {
    text: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn skip_ws(&mut self) {
        while self.pos < self.text.len() && self.text[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.text.get(self.pos).copied()
    }

    fn value(&mut self) -> Option<LiteralValue> {
        self.skip_ws();
        match self.peek()? {
            b'[' => self.sequence(b']'),
            b'(' => self.sequence(b')'),
            b'"' | b'\'' => self.string(),
            b'-' | b'+' | b'.' | b'0'..=b'9' => self.number(),
            _ => self.word(),
        }
    }

    fn sequence(&mut self, close: u8) -> Option<LiteralValue> {
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.peek()? == close {
                self.pos += 1;
                return Some(LiteralValue::List(items));
            }
            items.push(self.value()?);
            self.skip_ws();
            match self.peek()? {
                b',' => self.pos += 1,
                c if c == close => {}
                _ => return None,
            }
        }
    }

    fn string(&mut self) -> Option<LiteralValue> {
        let quote = self.peek()?;
        self.pos += 1;
        let mut out = Vec::new();
        loop {
            let c = self.peek()?;
            self.pos += 1;
            match c {
                c if c == quote => break,
                b'\\' => {
                    let e = self.peek()?;
                    self.pos += 1;
                    out.push(match e {
                        b'n' => b'\n',
                        b't' => b'\t',
                        b'r' => b'\r',
                        b'0' => 0,
                        other => other,
                    });
                }
                c => out.push(c),
            }
        }
        String::from_utf8(out).ok().map(LiteralValue::Str)
    }

    fn number(&mut self) -> Option<LiteralValue> {
        let start = self.pos;
        if matches!(self.peek(), Some(b'-' | b'+')) {
            self.pos += 1;
            self.skip_ws();
        }
        let digits_start = self.pos;
        let mut float = false;
        while let Some(c) = self.peek() {
            match c {
                b'0'..=b'9' | b'_' => {}
                b'.' => float = true,
                b'e' | b'E' => {
                    float = true;
                    if matches!(self.text.get(self.pos + 1), Some(b'-' | b'+')) {
                        self.pos += 1;
                    }
                }
                _ => break,
            }
            self.pos += 1;
        }
        let sign = if self.text[start] == b'-' { "-" } else { "" };
        let body: String = std::str::from_utf8(&self.text[digits_start..self.pos])
            .ok()?
            .chars()
            .filter(|c| *c != '_')
            .collect();
        if body.is_empty() {
            return None;
        }
        let text = format!("{sign}{body}");
        if float {
            text.parse().ok().map(LiteralValue::Float)
        } else {
            text.parse()
                .ok()
                .map(LiteralValue::Int)
                .or_else(|| text.parse().ok().map(LiteralValue::Float))
        }
    }

    fn word(&mut self) -> Option<LiteralValue> {
        let start = self.pos;
        while self
            .peek()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            self.pos += 1;
        }
        match &self.text[start..self.pos] {
            b"True" => Some(LiteralValue::Bool(true)),
            b"False" => Some(LiteralValue::Bool(false)),
            b"None" => Some(LiteralValue::None),
            _ => None,
        }
    }
}

/// `s` as Python's `float()` reads a string (numpy's `asarray(.., float32)` of a string):
/// surrounding whitespace, a sign, `_` between digits, `inf`, `infinity` and `nan` in any
/// case.
///
/// # Errors
/// `could not convert string to float: '<s>'`.
pub fn py_float(s: &str) -> Result<f64, String> {
    let fail = || {
        format!(
            "could not convert string to float: {}",
            rasl_units::py_repr_str(s)
        )
    };
    let t = s.trim();
    let bytes = t.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'_' {
            let digit = |j: Option<&u8>| j.is_some_and(u8::is_ascii_digit);
            if !(i > 0 && digit(bytes.get(i - 1)) && digit(bytes.get(i + 1))) {
                return Err(fail());
            }
        }
    }
    let cleaned: String = t.chars().filter(|&c| c != '_').collect();
    let unsigned = cleaned.trim_start_matches(['+', '-']);
    if cleaned.len() - unsigned.len() > 1 {
        return Err(fail());
    }
    let word = unsigned.to_ascii_lowercase();
    if !matches!(word.as_str(), "inf" | "infinity" | "nan")
        && !unsigned.starts_with(|c: char| c.is_ascii_digit() || c == '.')
    {
        return Err(fail());
    }
    cleaned.parse::<f64>().map_err(|_| fail())
}

/// `value` as float32 data, numpy's `np.asarray(value, dtype=float32)` limited to 0, 1 and
/// 2 dimensions: a number is shape `[]`, a list of numbers `[n]`, a list of equal-length
/// lists `[n, m]`.
///
/// `None` is NaN and a string is read as Python's `float()` reads it, as numpy does.
///
/// # Errors
/// numpy's complaint for a string that is not a number, ragged or deeper lists.
fn as_f32_array(value: &LiteralValue) -> Result<(Vec<usize>, Vec<f32>), String> {
    fn scalar(value: &LiteralValue) -> Result<f32, String> {
        match value {
            LiteralValue::Bool(b) => Ok(f32::from(u8::from(*b))),
            #[allow(clippy::cast_precision_loss)]
            LiteralValue::Int(i) => Ok(*i as f32),
            #[allow(clippy::cast_possible_truncation)]
            LiteralValue::Float(f) => Ok(*f as f32),
            #[allow(clippy::cast_possible_truncation)]
            LiteralValue::Str(s) => py_float(s).map(|f| f as f32),
            LiteralValue::None => Ok(f32::NAN),
            LiteralValue::List(_) => Err("setting an array element with a sequence.".to_string()),
        }
    }
    match value {
        LiteralValue::List(rows) if rows.iter().any(|r| matches!(r, LiteralValue::List(_))) => {
            let mut width = None;
            let mut flat = Vec::new();
            for row in rows {
                let LiteralValue::List(items) = row else {
                    return Err("setting an array element with a sequence. The requested array has an inhomogeneous shape after 1 dimensions.".to_string());
                };
                if *width.get_or_insert(items.len()) != items.len() {
                    return Err("setting an array element with a sequence. The requested array has an inhomogeneous shape after 1 dimensions.".to_string());
                }
                for item in items {
                    flat.push(scalar(item)?);
                }
            }
            Ok((vec![rows.len(), width.unwrap_or(0)], flat))
        }
        LiteralValue::List(items) => Ok((
            vec![items.len()],
            items.iter().map(scalar).collect::<Result<_, _>>()?,
        )),
        other => Ok((vec![], vec![scalar(other)?])),
    }
}

/// The payload a literal makes (Python's `build_payload`).
///
/// `color` with a model (`srgb` when none is given; aliases as `normalize_model` takes
/// them) makes that model's color type; a flat list is one color. `matrix` makes a plain
/// matrix: a number is 1 x 1, a flat list one column, a list of lists its rows.
///
/// # Errors
/// `Unknown literal payload kind: '<kind>'`, an unknown model, or data the type refuses.
pub fn build_payload(
    kind: &str,
    subtype: Option<&str>,
    value: &LiteralValue,
) -> Result<Payload, String> {
    match kind {
        "color" => {
            let (shape, flat) = as_f32_array(value)?;
            let data = match shape[..] {
                [] => Array2::from_shape_vec((1, 1), flat),
                [n] => Array2::from_shape_vec((1, n), flat),
                [n, m] => Array2::from_shape_vec((n, m), flat),
                _ => unreachable!("as_f32_array makes at most 2 dimensions"),
            }
            .map_err(|e| e.to_string())?;
            crate::color::model_payload(subtype.unwrap_or("srgb"), data)
                .map(Payload::Matrix)
                .map_err(|e| e.to_string())
        }
        "matrix" => {
            let (shape, flat) = as_f32_array(value)?;
            let data = match shape[..] {
                [] => Array2::from_shape_vec((1, 1), flat),
                [n] => Array2::from_shape_vec((n, 1), flat),
                [n, m] => Array2::from_shape_vec((n, m), flat),
                _ => unreachable!("as_f32_array makes at most 2 dimensions"),
            }
            .map_err(|e| e.to_string())?;
            Ok(Payload::Matrix(MatrixPayload::new(data)))
        }
        other => Err(format!(
            "Unknown literal payload kind: {}",
            rasl_units::py_repr_str(other)
        )),
    }
}

/// A `Literal` node's settings (Python's `LiteralNode.Config`).
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LiteralConfig {
    /// The settings every node has (read by [`crate::support::parse`]).
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Output frame rate, range-checked and not used (Python's `SourceNodeConfig.fps`).
    #[serde(default)]
    #[schemars(description = "Output frame rate (e.g. '30', '30hz')")]
    pub fps: Option<Fps>,
    /// The payload family: `color` or `matrix`.
    #[schemars(description = "Payload type (color, matrix, etc.)")]
    pub payload_kind: String,
    /// The color model, for `color`.
    #[serde(default)]
    #[schemars(description = "Payload subtype (hsl, oklch, etc.)")]
    pub payload_subtype: Option<String>,
    /// The value as the config wrote it.
    #[schemars(description = "Literal value as string")]
    pub literal_value: String,
}

crate::support::with_base!(LiteralConfig);

/// `node literal <name> <kind>[:<subtype>] <value>`: the payload type, then the value as
/// written (Python's `LiteralNode.Config.from_positional`).
///
/// # Errors
/// Python's message when the type or the value is missing.
pub fn from_positional(
    words: &[String],
    written: &[String],
) -> Result<serde_json::Map<String, ConfigValue>, String> {
    if words.len() < 2 {
        return Err(
            "literal node requires: node literal <name> <kind:subtype> <value>;".to_string(),
        );
    }
    let (kind, subtype) = words[0].split_once(':').unwrap_or((&words[0], ""));
    let mut out = serde_json::Map::new();
    out.insert("payload_kind".into(), kind.into());
    out.insert(
        "payload_subtype".into(),
        if subtype.is_empty() {
            ConfigValue::Null
        } else {
            subtype.into()
        },
    );
    out.insert("literal_value".into(), written[1..].join(" ").into());
    Ok(out)
}

/// A source of one constant payload, written on every pull.
#[derive(Debug)]
pub struct LiteralNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    payload: Payload,
    topic: Arc<str>,
}

impl LiteralNode {
    /// A node from its settings, its payload built once.
    ///
    /// # Errors
    /// `Invalid literal in node '<id>': ..` or `Cannot create <kind> payload in node '<id>': ..`.
    pub fn new(config: &LiteralConfig) -> Result<Self, NodeConfigError> {
        let id = &config.base.id;
        let value = parse_literal(&config.literal_value)
            .map_err(|e| NodeConfigError::node(format!("Invalid literal in node '{id}': {e}")))?;
        let payload = build_payload(
            &config.payload_kind,
            config.payload_subtype.as_deref(),
            &value,
        )
        .map_err(|e| {
            NodeConfigError::node(format!(
                "Cannot create {} payload in node '{id}': {e}",
                config.payload_kind
            ))
        })?;
        // The output carries the literal's own type and element count, so connections are
        // checked against them (rasl-00l)
        let mut spec = OutputPortSpec::new(payload.payload_type());
        if let Payload::Matrix(m) = &payload {
            spec = spec
                .components(m.channels())
                .count(CountSpec::Fixed(m.count()));
        }
        Ok(Self {
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::empty(),
            outputs: PortSpecs::new([("out", spec)]),
            payload,
            topic: format!("literal.{id}").into(),
        })
    }

    /// The constant payload.
    pub fn payload(&self) -> &Payload {
        &self.payload
    }

    fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        let config: LiteralConfig = crate::support::parse(config)?;
        Ok(Box::new(Self::new(&config)?))
    }
}

#[async_trait::async_trait]
impl Node for LiteralNode {
    node_accessors!();

    /// Pure: A constant payload.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::Pure
    }

    /// Write the constant payload to `out`, stamped with the tick's wall time.
    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        io.write(
            "out",
            self.base
                .frame(&self.topic, tick.wall_time, self.payload.clone()),
        )
    }
}

register_node!(NodeType::new(
    "LiteralNode",
    NodeKind::Source,
    LiteralNode::build,
    crate::support::schema::<LiteralConfig>
)
.with_aliases(&["Literal", "literal"])
.with_positional(from_positional));

#[cfg(test)]
mod color_tests;
#[cfg(test)]
mod tests;
