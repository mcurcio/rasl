//! Home Assistant MQTT discovery configs for rasl's entities (pure). A port of
//! `rasl/devices/homeassistant/discovery.py` (mcurcio/rasl PR 26).
//!
//! Each builder returns the JSON object Home Assistant reads from the entity's discovery
//! topic (<https://www.home-assistant.io/integrations/mqtt/#mqtt-discovery>). Every config
//! carries the entity's `unique_id`, `name`, state and availability topics (with Home
//! Assistant's default `online`/`offline` payloads), a `device` block naming the rasl
//! (`identifiers: ["rasl_<client_id>"]`, `name: <client_id>`) and an `origin` block naming
//! rasl and its repository.

use serde_json::{json, Map, Value};

use super::entity::EntityIdentity;

/// A binary sensor's state payload when true (Home Assistant's default `payload_on`).
pub const PAYLOAD_ON: &[u8] = b"ON";

/// A binary sensor's state payload when false (Home Assistant's default `payload_off`).
pub const PAYLOAD_OFF: &[u8] = b"OFF";

/// A light's brightness on the wire runs 0 to this (Home Assistant's default
/// `brightness_scale`); rasl's runs 0 to 1.
pub const BRIGHTNESS_SCALE: u32 = 255;

/// The `origin` block's name: who publishes the entity.
pub const ORIGIN_NAME: &str = "rasl";

/// The `origin` block's support URL.
pub const ORIGIN_URL: &str = "https://github.com/mcurcio/rasl";

/// The keys every entity's config has (see the module).
fn common(identity: &EntityIdentity) -> Map<String, Value> {
    let topics = &identity.topics;
    let Value::Object(map) = json!({
        "name": identity.name,
        "unique_id": identity.unique_id(),
        "state_topic": topics.state,
        "availability_topic": topics.availability,
        "payload_available": "online",
        "payload_not_available": "offline",
        "device": {"identifiers": [format!("rasl_{}", identity.client_id)], "name": identity.client_id},
        "origin": {"name": ORIGIN_NAME, "support_url": ORIGIN_URL},
    }) else {
        unreachable!("json! of an object is an object")
    };
    map
}

/// The discovery config of a light: the JSON schema (`schema: json`), with `command_topic`,
/// `supported_color_modes: ["brightness"]`, `brightness: true` and `brightness_scale` 255,
/// and, when `effects` is not empty, `effect: true` and `effect_list` in the order given.
///
/// # Panics
/// If `identity` is not a light's (it has no command topic): a programming error.
pub fn light_discovery(identity: &EntityIdentity, effects: &[String]) -> Value {
    let command = identity.topics.command.as_ref().unwrap_or_else(|| {
        panic!(
            "'{}' is a {}, not a light: it has no command topic",
            identity.object_id,
            identity.component.as_str()
        )
    });
    let mut config = common(identity);
    config.insert("schema".into(), json!("json"));
    config.insert("command_topic".into(), json!(command));
    config.insert("supported_color_modes".into(), json!(["brightness"]));
    config.insert("brightness".into(), json!(true));
    config.insert("brightness_scale".into(), json!(BRIGHTNESS_SCALE));
    if !effects.is_empty() {
        config.insert("effect".into(), json!(true));
        config.insert("effect_list".into(), json!(effects));
    }
    Value::Object(config)
}

/// The discovery config of a binary sensor, with `payload_on` and `payload_off` as
/// [`PAYLOAD_ON`] and [`PAYLOAD_OFF`] and no device class.
pub fn binary_sensor_discovery(identity: &EntityIdentity) -> Value {
    let mut config = common(identity);
    config.insert("payload_on".into(), json!("ON"));
    config.insert("payload_off".into(), json!("OFF"));
    Value::Object(config)
}

/// [`PAYLOAD_ON`] for true, [`PAYLOAD_OFF`] for false.
pub fn binary_state_payload(value: bool) -> &'static [u8] {
    if value {
        PAYLOAD_ON
    } else {
        PAYLOAD_OFF
    }
}
