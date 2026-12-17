//! Helpers the device nodes share: a monotonic clock, pydantic-shaped config errors, and
//! the float-to-byte rules Python's numpy code applies.

use std::sync::OnceLock;
use std::time::Instant;

use rasl_graph::{BaseNodeConfig, NodeConfigError};
use rasl_signal::{MetaValue, Metadata};
use serde_json::{json, Value};

/// Seconds on a monotonic clock that started when it was first read (Python's
/// `time.monotonic()`, which the frames a receiver pushes are stamped with).
pub fn monotonic() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// pydantic's message for a number below a `ge` bound, on `field`.
pub(crate) fn check_ge<T: PartialOrd + std::fmt::Display>(
    field: &str,
    value: T,
    min: T,
) -> Result<(), NodeConfigError> {
    if value < min {
        return Err(NodeConfigError::field(
            field,
            format!("Input should be greater than or equal to {min}"),
        ));
    }
    Ok(())
}

/// pydantic's message for a number above an `le` bound, on `field`.
pub(crate) fn check_le<T: PartialOrd + std::fmt::Display>(
    field: &str,
    value: T,
    max: T,
) -> Result<(), NodeConfigError> {
    if value > max {
        return Err(NodeConfigError::field(
            field,
            format!("Input should be less than or equal to {max}"),
        ));
    }
    Ok(())
}

/// `check_ge` and `check_le` together.
pub(crate) fn check_range<T: PartialOrd + std::fmt::Display + Copy>(
    field: &str,
    value: T,
    min: T,
    max: T,
) -> Result<(), NodeConfigError> {
    check_ge(field, value, min)?;
    check_le(field, value, max)
}

/// A `field_validator`'s `ValueError`, as pydantic words it.
pub(crate) fn value_error(field: &str, message: impl std::fmt::Display) -> NodeConfigError {
    NodeConfigError::field(field, format!("Value error, {message}"))
}

/// numpy's `(np.clip(v, 0, 1) * 255.0).astype(np.uint8)` on float32: clip, scale in
/// float32, truncate toward zero. NaN gives 0 (numpy's cast of NaN is undefined; on the
/// platforms rasl runs it gives 0).
#[inline]
pub(crate) fn level_byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0f32) as u8
}

/// numpy's `(np.clip(v, 0, 1) * 255.0 + 0.5).astype(np.uint8)` on float32: rounds half up.
#[inline]
pub(crate) fn rounded_byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0f32 + 0.5f32) as u8
}

/// A node's settings schema as the editor and the config loader read it: `properties`
/// (the base settings, `kind`, then the type's own) and `required` (`id` and the type's).
pub(crate) fn node_schema(title: &str, kind: &str, own: Value, required: &[&str]) -> Value {
    let mut properties = serde_json::Map::new();
    properties.insert("id".into(), json!({"type": "string", "title": "Id"}));
    properties.insert(
        "metadata".into(),
        json!({"type": "object", "additionalProperties": {"type": "string"}, "title": "Metadata"}),
    );
    properties.insert(
        "max_consecutive_errors".into(),
        json!({"anyOf": [{"type": "integer", "minimum": 0}, {"type": "null"}], "default": null,
               "title": "Max Consecutive Errors"}),
    );
    properties.insert(
        "kind".into(),
        json!({"const": kind, "default": kind, "type": "string", "title": "Kind"}),
    );
    if let Value::Object(own) = own {
        properties.extend(own);
    }
    // A rate takes the units crate's Frequency schema (number or "20hz"), as derived configs do
    if let Some(Value::Object(fps)) = properties.get_mut("fps") {
        if let Ok(Value::Object(freq)) =
            serde_json::to_value(schemars::schema_for!(rasl_units::Frequency).schema)
        {
            for (k, v) in freq {
                fps.entry(k).or_insert(v);
            }
        }
    }
    let mut req = vec![Value::from("id")];
    req.extend(required.iter().map(|r| Value::from(*r)));
    json!({"title": title, "type": "object", "properties": properties, "required": req})
}

/// The base settings' `metadata` as frame metadata.
pub(crate) fn frame_metadata(base: &BaseNodeConfig) -> Metadata {
    base.metadata
        .iter()
        .map(|(k, v)| (k.as_str().into(), MetaValue::Str(v.as_str().into())))
        .collect()
}

/// `host` resolved to one address on `port`, IPv4 first (Python's senders open
/// `AF_INET` sockets), looked up once.
///
/// # Errors
/// If it does not resolve; the message names the host.
pub(crate) async fn resolve(host: &str, port: u16) -> std::io::Result<std::net::SocketAddr> {
    let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| std::io::Error::new(e.kind(), format!("{host:?} cannot be resolved: {e}")))?
        .collect();
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or_else(|| addrs.first())
        .copied()
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{host:?} cannot be resolved: no address"),
            )
        })
}

/// The names of the log events a node wrote, kept only in tests (the Python tests read
/// structlog's captured events; the logs here go to `tracing`).
#[derive(Debug, Default)]
pub(crate) struct Events {
    #[cfg(test)]
    pub seen: Vec<String>,
}

impl Events {
    /// Note that `event` was logged, with `detail` (tests only).
    pub fn note(&mut self, event: &str, detail: impl std::fmt::Display) {
        #[cfg(test)]
        self.seen
            .push(format!("{event} {detail}").trim_end().to_string());
        #[cfg(not(test))]
        let _ = (event, detail.to_string());
    }

    /// How many times `event` was noted.
    #[cfg(test)]
    pub fn count(&self, event: &str) -> usize {
        self.seen
            .iter()
            .filter(|e| e.split(' ').next() == Some(event))
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_bytes_truncate_like_numpy() {
        assert_eq!(level_byte(0.5), 127);
        assert_eq!(level_byte(1.0), 255);
        assert_eq!(level_byte(1.5), 255);
        assert_eq!(level_byte(-0.2), 0);
        assert_eq!(level_byte(f32::NAN), 0);
        assert_eq!(rounded_byte(0.5), 128);
    }
}
