//! What a session last knew of each topic's retained message
//! ([`MqttSession::last_retained`](super::MqttSession::last_retained)), kept the same way by
//! every implementation.
//!
//! The session outlives a live reload (its key never changes), so a node the reload
//! restarts reads here what the node it replaces last published, in the same process,
//! without a round trip through the broker. The broker's retained message stays the source
//! of truth across a restart of rasl: this starts empty, and fills from what the broker sends.

use std::collections::HashMap;
use std::sync::Mutex;

use super::callbacks::lock;
use super::session::MqttMessage;

/// The last retained payload per topic: published by the session, or received from the broker.
#[derive(Default)]
pub(crate) struct RetainedCache {
    topics: Mutex<HashMap<String, Vec<u8>>>,
}

impl RetainedCache {
    /// The session handed `payload` to the broker for `topic` with `retain` set. An empty
    /// payload clears the topic, as the broker clears it (MQTT 3.1.1 section 3.3.1.3).
    pub fn published(&self, topic: &str, payload: &[u8]) {
        let mut topics = lock(&self.topics);
        if payload.is_empty() {
            topics.remove(topic);
        } else {
            topics.insert(topic.to_string(), payload.to_vec());
        }
    }

    /// The session received `message`; kept when the broker sent it as the topic's retained
    /// message.
    pub fn received(&self, message: &MqttMessage) {
        if message.retained {
            self.published(&message.topic, &message.payload);
        }
    }

    /// The last retained payload on `topic`.
    pub fn get(&self, topic: &str) -> Option<Vec<u8>> {
        lock(&self.topics).get(topic).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(payload: &[u8], retained: bool) -> MqttMessage {
        MqttMessage {
            topic: "t".into(),
            payload: payload.to_vec(),
            retained,
        }
    }

    #[test]
    fn test_the_last_retained_payload_wins_and_an_empty_one_clears() {
        let cache = RetainedCache::default();
        assert_eq!(cache.get("t"), None);
        cache.published("t", b"1");
        cache.received(&message(b"2", true));
        assert_eq!(cache.get("t").as_deref(), Some(&b"2"[..]));
        // A live message is not the retained one
        cache.received(&message(b"3", false));
        assert_eq!(cache.get("t").as_deref(), Some(&b"2"[..]));
        cache.published("t", b"");
        assert_eq!(cache.get("t"), None);
    }
}
