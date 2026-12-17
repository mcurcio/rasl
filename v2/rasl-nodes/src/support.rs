//! What every node in this crate shares: the base settings and frame metadata, strict
//! config parsing with pydantic's messages, `clone_payload_like`, and the numpy
//! arithmetic the parity contract needs bit for bit (pairwise sums, float32 modulo).

use std::sync::Arc;

use ndarray::Array2;
use rasl_graph::{BaseNodeConfig, ConfigValue, NodeConfigError, NodeError};
use rasl_signal::{Frame, MatrixPayload, Payload, MATRIX};

pub use rasl_graph::NodeBase;

pub mod fade;
pub use fade::Eased;
pub mod phase;
pub use phase::Phase;

/// Frames a node makes: its own topic, and the metadata from its base settings.
pub trait MakeFrame {
    /// A frame with `topic`, `timestamp` and `payload`, carrying the node's metadata.
    fn frame(&self, topic: &Arc<str>, timestamp: f64, payload: impl Into<Payload>) -> Frame;
}

impl MakeFrame for NodeBase {
    fn frame(&self, topic: &Arc<str>, timestamp: f64, payload: impl Into<Payload>) -> Frame {
        Frame::with_all(
            Arc::clone(topic),
            timestamp,
            payload,
            Arc::clone(self.metadata_arc()),
        )
    }
}

/// The header of a frame a node commits from its output buffer ([`PortIo::commit`]): its own
/// topic and metadata, untagged.
///
/// [`PortIo::commit`]: rasl_graph::PortIo::commit
pub fn header(
    base: &NodeBase,
    topic: &Arc<str>,
    timestamp: f64,
    payload_type: &'static rasl_signal::PayloadType,
) -> rasl_graph::FrameHeader {
    rasl_graph::FrameHeader {
        topic: Arc::clone(topic),
        timestamp,
        payload_type,
        tags: rasl_signal::Tags::default(),
        metadata: Arc::clone(base.metadata_arc()),
    }
}

/// Ready `header`, which a node keeps, for this pull's commit: the timestamp, and the
/// node's metadata when a reload changed it (an `Arc` handle: nothing is copied or
/// allocated).
pub fn stamp(header: &mut rasl_graph::FrameHeader, base: &NodeBase, timestamp: f64) {
    header.timestamp = timestamp;
    if !Arc::ptr_eq(&header.metadata, base.metadata_arc()) {
        header.metadata = Arc::clone(base.metadata_arc());
    }
}

/// Ready `header`, which a node keeps, to commit a frame that carries `frame`'s topic,
/// timestamp and metadata (what `frame.with_payload(..)` keeps): `Arc` handles only, so
/// nothing is copied or allocated.
pub fn stamp_from(header: &mut rasl_graph::FrameHeader, frame: &Frame) {
    header.timestamp = frame.timestamp();
    if !Arc::ptr_eq(&header.topic, frame.topic_arc()) {
        header.topic = Arc::clone(frame.topic_arc());
    }
    if !Arc::ptr_eq(&header.metadata, frame.metadata_arc()) {
        header.metadata = Arc::clone(frame.metadata_arc());
    }
}

/// A header a node keeps for its commits, before its first pull: its own metadata, an
/// empty topic, untagged, of type `ty`. [`stamp_from`] or [`stamp`] fill it in each pull.
pub fn blank_header(
    base: &NodeBase,
    ty: &'static rasl_signal::PayloadType,
) -> rasl_graph::FrameHeader {
    rasl_graph::FrameHeader {
        topic: Arc::from(""),
        timestamp: 0.0,
        payload_type: ty,
        tags: rasl_signal::Tags::default(),
        metadata: Arc::clone(base.metadata_arc()),
    }
}

/// Set `header`'s type and labels to `payload`'s (what `clone_payload_like` keeps for a
/// payload of the same shape), replacing a label only when it is another one: `Arc`
/// handles only, so nothing allocates.
pub fn retag(header: &mut rasl_graph::FrameHeader, payload: &MatrixPayload) {
    header.payload_type = payload.payload_type();
    let tags = payload.tags();
    let same = |a: &Option<Arc<str>>, b: &Option<Arc<str>>| match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    };
    if !same(&header.tags.model, &tags.model) {
        header.tags.model = tags.model.clone();
    }
    if !same(&header.tags.encoding, &tags.encoding) {
        header.tags.encoding = tags.encoding.clone();
    }
}

/// Whether [`clone_payload_like`] surely keeps `payload`'s own type (and labels) for data
/// `cols` wide: a type with no check of its own (or `BoolPayload`'s, which refuses nothing),
/// unless it is a colour model's fixed-width type given another width (which it regroups or
/// refuses). A type with its own check (a hue table's shape) may refuse the data, and
/// `clone_payload_like` then takes a parent type: `false`.
pub fn keeps_type(payload: &MatrixPayload, cols: usize) -> bool {
    let ty = payload.payload_type();
    let checked = ty.validate.is_some() && !std::ptr::eq(ty, &rasl_signal::BOOL);
    !checked
        && !(ty.domain == "color" && ty.model.is_some() && ty.components.is_some_and(|w| w != cols))
}

/// The type `clone_payload_like(payload, values.clone())` gives, without the copy: the
/// first type of `payload`'s ancestry that takes `values` as they are (no reshape; its
/// check, run on `scratch`, a reused copy, passes), down to a plain matrix. A normalising
/// type (`BoolPayload`) takes any values: a commit normalises them in the buffer, as
/// `of_type` does in its copy. `None` when a type would reshape `values` (a colour type of
/// another width): only the copy can say then.
pub fn type_like(
    payload: &MatrixPayload,
    values: &Array2<f32>,
    scratch: &mut Array2<f32>,
) -> Option<&'static rasl_signal::PayloadType> {
    for ty in payload.payload_type().ancestry() {
        if ty.kind != rasl_signal::PayloadKind::Matrix {
            break;
        }
        if ty.domain == "color"
            && ty.model.is_some()
            && ty.components.is_some_and(|w| w != values.ncols())
        {
            return None;
        }
        let Some(validate) = ty.validate else {
            return Some(ty);
        };
        if std::ptr::eq(ty, &rasl_signal::BOOL) {
            return Some(ty);
        }
        if scratch.dim() != values.dim() {
            *scratch = Array2::zeros(values.dim());
        }
        scratch.assign(values);
        if validate(ty, scratch).is_ok() {
            return Some(ty);
        }
    }
    Some(&MATRIX)
}

/// Ready `header` for `clone_payload_like(payload, ..)` of data that keeps its type
/// ([`keeps_type`]), carried as `frame.with_payload(..)`: `frame`'s stamp, `payload`'s
/// type and labels. Nothing allocates.
pub fn like(header: &mut rasl_graph::FrameHeader, frame: &Frame, payload: &MatrixPayload) {
    stamp_from(header, frame);
    retag(header, payload);
}

/// Ready `header` for a plain matrix (`MatrixPayload::new`) carried as
/// `frame.with_payload(..)`.
pub fn plain(header: &mut rasl_graph::FrameHeader, frame: &Frame) {
    stamp_from(header, frame);
    header.payload_type = &MATRIX;
    header.tags = rasl_signal::Tags::default();
}

/// Element `i` of `np.resize(values.ravel()[:n], n)`: the first `n` values, repeated in
/// order (0 when there are none), without building the array.
pub fn resized_at(values: &Array2<f32>, i: usize, n: usize) -> f32 {
    let len = values.len().min(n);
    if len == 0 {
        return 0.0;
    }
    let k = i % len;
    let cols = values.ncols();
    values[[k / cols, k % cols]]
}

/// A node config struct that keeps the base settings beside its own. The base is not read
/// by serde (`#[serde(skip, default = "crate::support::unset_base")]`): [`parse`] reads it
/// separately and puts it here, so the struct can refuse unknown settings
/// (`#[serde(deny_unknown_fields)]`, Python's `extra="forbid"`).
pub trait WithBase {
    /// Where the base settings go.
    fn base_mut(&mut self) -> &mut BaseNodeConfig;
}

/// Implement [`WithBase`] for config structs whose base settings are in `base`.
macro_rules! with_base {
    ($($config:ty),+ $(,)?) => {
        $(impl $crate::support::WithBase for $config {
            fn base_mut(&mut self) -> &mut rasl_graph::BaseNodeConfig {
                &mut self.base
            }
        })+
    };
}
pub(crate) use with_base;

/// The placeholder serde puts in a config's `base` before [`parse`] fills it in.
pub fn unset_base() -> BaseNodeConfig {
    BaseNodeConfig {
        id: String::new(),
        metadata: std::collections::BTreeMap::new(),
        max_consecutive_errors: None,
    }
}

/// Read a node's settings into its config struct: the base settings and the node's own,
/// separately ([`rasl_graph::parse_node_config`]), so errors name the setting and unknown
/// settings are refused.
///
/// # Errors
/// [`NodeConfigError`] for a value that does not fit, or a setting `T` does not have.
pub fn parse<T: serde::de::DeserializeOwned + WithBase>(
    value: &ConfigValue,
) -> Result<T, NodeConfigError> {
    let (base, mut config) = rasl_graph::parse_node_config::<T>(value)?;
    *config.base_mut() = base;
    Ok(config)
}

/// The JSON schema of a node type's settings (Python's `Config.model_json_schema()`), with
/// the base settings and no others allowed.
pub fn schema<T: schemars::JsonSchema>() -> serde_json::Value {
    rasl_graph::node_config_schema::<T>()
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
        fn base(&self) -> &rasl_graph::NodeBase {
            &self.base
        }
        fn base_mut(&mut self) -> &mut rasl_graph::NodeBase {
            &mut self.base
        }
        fn inputs(&self) -> &rasl_graph::PortSpecs<rasl_graph::InputPortSpec> {
            &self.inputs
        }
        fn outputs(&self) -> &rasl_graph::PortSpecs<rasl_graph::OutputPortSpec> {
            &self.outputs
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

    /// What a reload did to a node, as the runtime does it.
    #[derive(Debug)]
    pub enum Reloaded {
        /// Taken in place.
        Applied,
        /// The node is to be rebuilt (its replacement built from the new settings).
        Restart,
        /// Refused; nothing changed.
        Refused(rasl_graph::NodeConfigError),
    }

    /// Reload `node`, of the registered type `type_name` and running with the settings
    /// `old`, with `new`, the way the runtime does: prepare from the old and new settings
    /// (building the replacement of a node that restarts), let the running node check it
    /// ([`rasl_graph::check_update`]), then commit an in-place update.
    pub fn reload(
        type_name: &str,
        node: &mut dyn rasl_graph::Node,
        old: &serde_json::Value,
        new: &serde_json::Value,
    ) -> Reloaded {
        reload_eased(type_name, node, old, new, 0.0)
    }

    /// [`reload`] with a transition of `seconds` ([`rasl_graph::Node::apply_update_eased`]).
    pub fn reload_eased(
        type_name: &str,
        node: &mut dyn rasl_graph::Node,
        old: &serde_json::Value,
        new: &serde_json::Value,
        seconds: f64,
    ) -> Reloaded {
        let node_type = rasl_graph::get_node_type(type_name).expect("a registered type");
        match rasl_graph::prepare_update(node_type, old, node_type, new) {
            Err(e) => Reloaded::Refused(e),
            Ok(prepared) => {
                if let Err(e) = rasl_graph::check_update(node, &prepared) {
                    return Reloaded::Refused(e);
                }
                match prepared {
                    rasl_graph::PreparedUpdate::Restart(_) => Reloaded::Restart,
                    rasl_graph::PreparedUpdate::InPlace { base, own } => {
                        rasl_graph::commit_update(node, &base, own, seconds);
                        Reloaded::Applied
                    }
                }
            }
        }
    }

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
        TickContext::new(n, t, dt, t)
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
