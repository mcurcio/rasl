//! [`Frame`]: a payload with its topic, time and metadata. A port of `signal/frame.py`.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::payload::Payload;

/// One metadata value. Python allows any value; rasl's nodes write these kinds.
#[derive(Debug, Clone, PartialEq)]
pub enum MetaValue {
    /// A boolean.
    Bool(bool),
    /// An integer.
    Int(i64),
    /// A float.
    Float(f64),
    /// Text.
    Str(Arc<str>),
}

/// Frame metadata: string keys, sorted.
pub type Metadata = BTreeMap<Arc<str>, MetaValue>;

/// A payload flowing through the graph. Immutable; cloning is cheap (shared data).
///
/// Python's frames may sit on a port's reused buffer and need `detach()` before a node
/// keeps or forwards one; here the data is shared copy-on-write, so a frame never changes
/// under its holder and [`Frame::detach`] is only needed to force a private copy.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    topic: Arc<str>,
    timestamp: f64,
    payload: Payload,
    metadata: Arc<Metadata>,
}

impl Frame {
    /// A frame with no metadata.
    pub fn new(topic: impl Into<Arc<str>>, timestamp: f64, payload: impl Into<Payload>) -> Self {
        Self {
            topic: topic.into(),
            timestamp,
            payload: payload.into(),
            metadata: Arc::default(),
        }
    }

    /// A frame with metadata.
    pub fn with_all(
        topic: impl Into<Arc<str>>,
        timestamp: f64,
        payload: impl Into<Payload>,
        metadata: Arc<Metadata>,
    ) -> Self {
        Self {
            topic: topic.into(),
            timestamp,
            payload: payload.into(),
            metadata,
        }
    }

    /// The routing key (`sacn.universe.1`).
    pub fn topic(&self) -> &str {
        &self.topic
    }

    /// The topic, shared.
    pub fn topic_arc(&self) -> &Arc<str> {
        &self.topic
    }

    /// Monotonic seconds when the frame was made.
    pub fn timestamp(&self) -> f64 {
        self.timestamp
    }

    /// The payload.
    pub fn payload(&self) -> &Payload {
        &self.payload
    }

    /// The metadata.
    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    /// The metadata, shared.
    pub fn metadata_arc(&self) -> &Arc<Metadata> {
        &self.metadata
    }

    /// This frame with another payload; topic, timestamp and metadata kept.
    pub fn with_payload(&self, payload: impl Into<Payload>) -> Self {
        Self {
            topic: Arc::clone(&self.topic),
            timestamp: self.timestamp,
            payload: payload.into(),
            metadata: Arc::clone(&self.metadata),
        }
    }

    /// This frame over a private copy of its data.
    pub fn detach(&self) -> Self {
        self.with_payload(self.payload.detached())
    }

    /// This frame with `updates` added to or replacing its metadata.
    pub fn with_metadata<K: Into<Arc<str>>>(
        &self,
        updates: impl IntoIterator<Item = (K, MetaValue)>,
    ) -> Self {
        let mut metadata = (*self.metadata).clone();
        for (k, v) in updates {
            metadata.insert(k.into(), v);
        }
        Self {
            topic: Arc::clone(&self.topic),
            timestamp: self.timestamp,
            payload: self.payload.clone(),
            metadata: Arc::new(metadata),
        }
    }
}
