//! What every node in this crate shares: the base settings and frame metadata, strict
//! config parsing with pydantic's messages, `clone_payload_like`, and the numpy
//! arithmetic the parity contract needs bit for bit (pairwise sums, float32 modulo).

use std::sync::Arc;

use ndarray::Array2;
use rasl_graph::{BaseNodeConfig, ConfigValue, NodeConfigError, NodeError};
use rasl_signal::{Frame, MatrixPayload, MetaValue, Metadata, Payload, MATRIX};
use rasl_units::Frequency;
use serde::Deserialize;

/// What every node keeps of its base settings (Python's `BaseNode` attributes).
#[derive(Debug, Clone)]
pub struct NodeBase {
    /// The node's id.
    pub id: String,
    /// The metadata attached to the frames the node makes.
    pub metadata: Arc<Metadata>,
    /// Failed pulls in a row after which the runtime disables the node.
    pub max_consecutive_errors: Option<u32>,
}

impl NodeBase {
    /// The base of a node with these settings.
    pub fn new(config: &BaseNodeConfig) -> Self {
        let mut base = Self {
            id: config.id.clone(),
            metadata: Arc::default(),
            max_consecutive_errors: None,
        };
        base.apply(config);
        base
    }

    /// Take changed base settings (Python's `_apply_base_config`).
    pub fn apply(&mut self, config: &BaseNodeConfig) {
        self.metadata = Arc::new(
            config
                .metadata
                .iter()
                .map(|(k, v)| (Arc::from(k.as_str()), MetaValue::Str(Arc::from(v.as_str()))))
                .collect(),
        );
        self.max_consecutive_errors = config.max_consecutive_errors;
    }

    /// A frame the node makes: its own topic and metadata.
    pub fn frame(&self, topic: &Arc<str>, timestamp: f64, payload: impl Into<Payload>) -> Frame {
        Frame::with_all(
            Arc::clone(topic),
            timestamp,
            payload,
            Arc::clone(&self.metadata),
        )
    }
}

/// Settings every source has beyond the base (Python's `SourceNodeConfig`).
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct SourceConfig {
    /// The base settings.
    #[serde(flatten)]
    pub base: BaseNodeConfig,
    /// Output frame rate, 0.1 to 1000 Hz, or `None`.
    #[serde(default)]
    pub fps: Option<Frequency>,
}

/// Read a node's settings into its config struct. Unknown settings are refused by the
/// config layer against the schema (Python's `extra="forbid"`), not here.
///
/// # Errors
/// [`NodeConfigError`] for a value that does not fit `T`.
pub fn parse<T: serde::de::DeserializeOwned>(value: &ConfigValue) -> Result<T, NodeConfigError> {
    rasl_graph::node::config::parse_config::<T>(value)
}

/// The JSON schema of a node type's settings (Python's `Config.model_json_schema()`).
pub fn schema<T: schemars::JsonSchema>() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(T)).expect("a schema is JSON")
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

/// Check a source's `fps` (0.1 to 1000 Hz), with Python's message.
///
/// # Errors
/// [`NodeConfigError`] on `fps` when it is outside that range.
pub fn check_fps(config: &SourceConfig) -> Result<(), NodeConfigError> {
    if let Some(fps) = config.fps {
        let hz = fps.hz();
        if !(0.1..=1000.0).contains(&hz) {
            return Err(NodeConfigError::field(
                "fps",
                format!("fps must be between 0.1hz and 1000hz (got {fps})"),
            ));
        }
    }
    Ok(())
}

/// pydantic's numeric bound checks, with its messages.
pub mod check {
    use rasl_graph::NodeConfigError;

    fn shown(v: f64) -> String {
        if v.fract() == 0.0 && v.abs() < 1e16 {
            format!("{}", v as i64)
        } else {
            format!("{v}")
        }
    }

    /// `ge`: `value >= low`.
    pub fn ge(field: &str, value: f64, low: f64) -> Result<(), NodeConfigError> {
        if value >= low {
            Ok(())
        } else {
            Err(NodeConfigError::field(
                field,
                format!("Input should be greater than or equal to {}", shown(low)),
            ))
        }
    }

    /// `gt`: `value > low`.
    pub fn gt(field: &str, value: f64, low: f64) -> Result<(), NodeConfigError> {
        if value > low {
            Ok(())
        } else {
            Err(NodeConfigError::field(
                field,
                format!("Input should be greater than {}", shown(low)),
            ))
        }
    }

    /// `le`: `value <= high`.
    pub fn le(field: &str, value: f64, high: f64) -> Result<(), NodeConfigError> {
        if value <= high {
            Ok(())
        } else {
            Err(NodeConfigError::field(
                field,
                format!("Input should be less than or equal to {}", shown(high)),
            ))
        }
    }

    /// `ge` and `le` together.
    pub fn range(field: &str, value: f64, low: f64, high: f64) -> Result<(), NodeConfigError> {
        ge(field, value, low)?;
        le(field, value, high)
    }

    /// `allow_inf_nan=False`.
    pub fn finite(field: &str, value: f64) -> Result<(), NodeConfigError> {
        if value.is_finite() {
            Ok(())
        } else {
            Err(NodeConfigError::field(
                field,
                "Input should be a finite number",
            ))
        }
    }

    /// `min_length`.
    pub fn min_length(field: &str, len: usize, min: usize) -> Result<(), NodeConfigError> {
        if len >= min {
            Ok(())
        } else {
            Err(NodeConfigError::field(
                field,
                format!(
                    "List should have at least {min} item{} after validation, not {len}",
                    if min == 1 { "" } else { "s" }
                ),
            ))
        }
    }
}

/// The matrix a frame carries.
///
/// # Errors
/// [`NodeError`] if the payload is not a matrix (a counter).
pub fn matrix_of<'a>(frame: &'a Frame, node: &str) -> Result<&'a MatrixPayload, NodeError> {
    frame.payload().as_matrix().ok_or_else(|| {
        NodeError::new(format!(
            "{node}: expected a matrix, got {}",
            frame.payload().payload_type().class_name
        ))
    })
}

/// A payload of `payload`'s type over `data`, its tags (a colour's model and encoding)
/// kept; when that type refuses the data, the nearest ancestor that takes it, down to a
/// plain `MatrixPayload` (Python's `clone_payload_like`). Never fails.
pub fn clone_payload_like(payload: &MatrixPayload, data: Array2<f32>) -> MatrixPayload {
    for ty in payload.payload_type().ancestry() {
        if ty.kind != rasl_signal::PayloadKind::Matrix {
            break;
        }
        if let Ok(p) = MatrixPayload::of_type(ty, data.clone(), payload.tags().clone()) {
            return p;
        }
    }
    MatrixPayload::of_type(&MATRIX, data, Default::default())
        .expect("a plain matrix takes any data")
}

/// numpy's pairwise summation of float32 values (`FLOAT_pairwise_sum`), which
/// `np.add.reduce` uses over a contiguous array: blocks of 128 summed with eight
/// accumulators, larger runs split in two.
pub fn pairwise_sum_f32(a: &[f32]) -> f32 {
    let n = a.len();
    if n < 8 {
        let mut res = -0.0f32;
        for &v in a {
            res += v;
        }
        res
    } else if n <= 128 {
        let mut r = [0f32; 8];
        r.copy_from_slice(&a[..8]);
        let mut i = 8;
        while i < n - (n % 8) {
            for j in 0..8 {
                r[j] += a[i + j];
            }
            i += 8;
        }
        let mut res = ((r[0] + r[1]) + (r[2] + r[3])) + ((r[4] + r[5]) + (r[6] + r[7]));
        while i < n {
            res += a[i];
            i += 1;
        }
        res
    } else {
        let mut n2 = n / 2;
        n2 -= n2 % 8;
        pairwise_sum_f32(&a[..n2]) + pairwise_sum_f32(&a[n2..])
    }
}

/// numpy's pairwise summation of float64 values.
pub fn pairwise_sum_f64(a: &[f64]) -> f64 {
    let n = a.len();
    if n < 8 {
        let mut res = -0.0f64;
        for &v in a {
            res += v;
        }
        res
    } else if n <= 128 {
        let mut r = [0f64; 8];
        r.copy_from_slice(&a[..8]);
        let mut i = 8;
        while i < n - (n % 8) {
            for j in 0..8 {
                r[j] += a[i + j];
            }
            i += 8;
        }
        let mut res = ((r[0] + r[1]) + (r[2] + r[3])) + ((r[4] + r[5]) + (r[6] + r[7]));
        while i < n {
            res += a[i];
            i += 1;
        }
        res
    } else {
        let mut n2 = n / 2;
        n2 -= n2 % 8;
        pairwise_sum_f64(&a[..n2]) + pairwise_sum_f64(&a[n2..])
    }
}

/// `np.sum` of a contiguous float32 array: the identity 0 plus the pairwise sum.
pub fn sum_f32(a: &[f32]) -> f32 {
    0.0 + pairwise_sum_f32(a)
}

/// `np.sum` of a contiguous float64 array.
pub fn sum_f64(a: &[f64]) -> f64 {
    0.0 + pairwise_sum_f64(a)
}

/// `np.mean` of a contiguous float32 array, accumulated in float32 as numpy does; NaN when empty.
pub fn mean_f32(a: &[f32]) -> f32 {
    sum_f32(a) / a.len() as f32
}

/// numpy's float32 `%` (`npy_divmodf`): the remainder with the divisor's sign.
pub fn mod_f32(a: f32, b: f32) -> f32 {
    let m = a % b;
    if m != 0.0 {
        if (b < 0.0) != (m < 0.0) {
            m + b
        } else {
            m
        }
    } else {
        0.0f32.copysign(b)
    }
}

/// numpy's float64 `%` (and Python's float `%`): the remainder with the divisor's sign.
pub fn mod_f64(a: f64, b: f64) -> f64 {
    let m = a % b;
    if m != 0.0 {
        if (b < 0.0) != (m < 0.0) {
            m + b
        } else {
            m
        }
    } else {
        0.0f64.copysign(b)
    }
}

/// `np.maximum`: the larger, NaN if either is NaN.
pub fn np_maximum(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else {
        a.max(b)
    }
}

/// `np.minimum`: the smaller, NaN if either is NaN.
pub fn np_minimum(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else {
        a.min(b)
    }
}

/// `np.resize(values, n)`: the values repeated in order until `n` (zeros when there are none).
pub fn np_resize(values: &[f32], n: usize) -> Vec<f32> {
    if values.is_empty() {
        return vec![0.0; n];
    }
    values.iter().copied().cycle().take(n).collect()
}

/// Seconds on a monotonic clock (Python's `time.monotonic`), counted from the first call
/// in this process.
pub fn monotonic() -> f64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// A seed for a generator with no seed set (numpy's `default_rng(None)`): fresh entropy.
pub fn entropy_seed() -> u128 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut a = RandomState::new().build_hasher();
    a.write_u128(nanos);
    let mut b = RandomState::new().build_hasher();
    b.write_u64(a.finish());
    (u128::from(a.finish()) << 64) | u128::from(b.finish())
}

/// The boilerplate accessors of [`rasl_graph::Node`] for a struct with `base: NodeBase`,
/// `inputs` and `outputs` fields.
macro_rules! node_accessors {
    () => {
        fn id(&self) -> &str {
            &self.base.id
        }
        fn inputs(&self) -> &rasl_graph::PortSpecs<rasl_graph::InputPortSpec> {
            &self.inputs
        }
        fn outputs(&self) -> &rasl_graph::PortSpecs<rasl_graph::OutputPortSpec> {
            &self.outputs
        }
        fn metadata(&self) -> &rasl_signal::Metadata {
            &self.base.metadata
        }
        fn max_consecutive_errors(&self) -> Option<u32> {
            self.base.max_consecutive_errors
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    };
}
pub(crate) use node_accessors;

#[cfg(test)]
pub mod testing {
    //! Helpers for this crate's tests.

    use ndarray::Array2;
    use rasl_graph::TickContext;
    use rasl_signal::{Frame, MatrixPayload, Payload};

    /// Settings `{"id": id, ..settings}`.
    pub fn with_id(id: &str, settings: serde_json::Value) -> serde_json::Value {
        let mut config = serde_json::json!({ "id": id });
        if let Some(extra) = settings.as_object() {
            config.as_object_mut().unwrap().extend(extra.clone());
        }
        config
    }

    /// A tick.
    pub fn tick(n: u64, t: f64, dt: f64) -> TickContext {
        TickContext {
            tick: n,
            t,
            dt,
            wall_time: t,
        }
    }

    /// A plain matrix from rows.
    pub fn m(rows: &[&[f32]]) -> MatrixPayload {
        let width = rows.first().map_or(0, |r| r.len());
        let flat: Vec<f32> = rows.iter().flat_map(|r| r.iter().copied()).collect();
        MatrixPayload::new(Array2::from_shape_vec((rows.len(), width), flat).unwrap())
    }

    /// A column matrix.
    pub fn col(values: &[f32]) -> MatrixPayload {
        MatrixPayload::new(Array2::from_shape_vec((values.len(), 1), values.to_vec()).unwrap())
    }

    /// A frame on topic `t`.
    pub fn frame(ts: f64, payload: impl Into<Payload>) -> Frame {
        Frame::new("t", ts, payload)
    }

    /// The matrix of a frame.
    pub fn data(frame: &Frame) -> &Array2<f32> {
        frame.payload().as_matrix().unwrap().data()
    }

    /// A frame's values in row order.
    pub fn flat(frame: &Frame) -> Vec<f32> {
        data(frame).iter().copied().collect()
    }
}
