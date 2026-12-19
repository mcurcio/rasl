//! Home Assistant MQTT discovery configs for rasl's entities (pure). A port of
//! `rasl/devices/homeassistant/discovery.py` (mcurcio/rasl PR 26).
//!
//! Each builder returns the JSON object Home Assistant reads from the entity's discovery
//! topic (<https://www.home-assistant.io/integrations/mqtt/#mqtt-discovery>). Every config
//! carries the entity's `unique_id`, `name`, availability topic (with Home Assistant's
//! default `online`/`offline` payloads), its state topic when the component has one
//! ([`Component::has_state_topic`]), its command topic when it takes commands, a `device`
//! block naming the rasl (`identifiers: ["rasl_<client_id>"]`, `name: <client_id>`), an
//! `origin` block naming rasl and its repository, and the entity options that are set
//! (`icon`, `entity_category`, and `enabled_by_default` when false).
//!
//! The keys and payloads are Home Assistant's, per component:
//! <https://www.home-assistant.io/integrations/{light,binary_sensor,button,scene,switch,select,number,sensor,event}.mqtt/>.

use serde_json::{json, Map, Value};

use super::entity::{Component, EntityIdentity};
use super::light_color::{ColorMode, LightColors};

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
    let Value::Object(mut map) = json!({
        "name": identity.name,
        "unique_id": identity.unique_id(),
        "availability_topic": topics.availability,
        "payload_available": "online",
        "payload_not_available": "offline",
        "device": {"identifiers": [format!("rasl_{}", identity.client_id)], "name": identity.client_id},
        "origin": {"name": ORIGIN_NAME, "support_url": ORIGIN_URL},
    }) else {
        unreachable!("json! of an object is an object")
    };
    if identity.component.has_state_topic() {
        map.insert("state_topic".into(), json!(topics.state));
    }
    if let Some(command) = &topics.command {
        map.insert("command_topic".into(), json!(command));
    }
    let options = &identity.options;
    if let Some(icon) = &options.icon {
        map.insert("icon".into(), json!(icon));
    }
    if let Some(category) = options.entity_category {
        map.insert("entity_category".into(), json!(category.as_str()));
    }
    if !options.enabled_by_default {
        map.insert("enabled_by_default".into(), json!(false));
    }
    map
}

/// `common(identity)` after checking that `identity` is `component`'s.
///
/// # Panics
/// If it is another component's: a programming error.
fn common_of(component: Component, identity: &EntityIdentity) -> Map<String, Value> {
    assert_eq!(
        identity.component,
        component,
        "'{}' is a {}, not a {}",
        identity.object_id,
        identity.component.as_str(),
        component.as_str()
    );
    common(identity)
}

/// Insert `key: value` when `value` is set.
fn insert_some<T: serde::Serialize>(config: &mut Map<String, Value>, key: &str, value: Option<T>) {
    if let Some(value) = value {
        config.insert(key.into(), json!(value));
    }
}

/// The discovery config of a light: the JSON schema (`schema: json`), with `command_topic`,
/// `supported_color_modes` (`["brightness"]` for a light with no colour, else its colour
/// modes in the order written), `brightness: true` and `brightness_scale` 255; with
/// `color_temp`, `color_temp_kelvin: true`, `min_kelvin` and `max_kelvin`; and, when
/// `effects` (the effects' labels) is not empty, `effect: true` and `effect_list` in the
/// order given. With `white`, Home Assistant's default `white_scale` (255) is the
/// brightness scale's.
///
/// # Panics
/// If `identity` is not a light's: a programming error.
pub fn light_discovery(
    identity: &EntityIdentity,
    effects: &[String],
    colors: &LightColors,
) -> Value {
    let mut config = common_of(Component::Light, identity);
    config.insert("schema".into(), json!("json"));
    if colors.is_empty() {
        config.insert("supported_color_modes".into(), json!(["brightness"]));
    } else {
        let modes: Vec<&str> = colors.modes().iter().map(|m| m.as_str()).collect();
        config.insert("supported_color_modes".into(), json!(modes));
        if colors.modes().contains(&ColorMode::ColorTemp) {
            config.insert("color_temp_kelvin".into(), json!(true));
            config.insert("min_kelvin".into(), json!(colors.min_kelvin()));
            config.insert("max_kelvin".into(), json!(colors.max_kelvin()));
        }
    }
    config.insert("brightness".into(), json!(true));
    config.insert("brightness_scale".into(), json!(BRIGHTNESS_SCALE));
    if !effects.is_empty() {
        config.insert("effect".into(), json!(true));
        config.insert("effect_list".into(), json!(effects));
    }
    Value::Object(config)
}

/// What a binary sensor asks of Home Assistant, beside its identity: its `device_class`,
/// `expire_after` and `off_delay` (whole seconds), each when set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BinarySensorDiscovery<'a> {
    /// Home Assistant's binary sensor device class.
    pub device_class: Option<&'a str>,
    /// Seconds without a new state before Home Assistant shows it unavailable.
    pub expire_after: Option<u32>,
    /// Seconds after an `ON` before Home Assistant shows `OFF` by itself.
    pub off_delay: Option<u32>,
}

/// The discovery config of a binary sensor, with `payload_on` and `payload_off` as
/// [`PAYLOAD_ON`] and [`PAYLOAD_OFF`], and what `sensor` gives.
///
/// # Panics
/// If `identity` is not a binary sensor's: a programming error.
pub fn binary_sensor_discovery(
    identity: &EntityIdentity,
    sensor: &BinarySensorDiscovery<'_>,
) -> Value {
    let mut config = common_of(Component::BinarySensor, identity);
    config.insert("payload_on".into(), json!("ON"));
    config.insert("payload_off".into(), json!("OFF"));
    insert_some(&mut config, "device_class", sensor.device_class);
    insert_some(&mut config, "expire_after", sensor.expire_after);
    insert_some(&mut config, "off_delay", sensor.off_delay);
    Value::Object(config)
}

/// A button's command payload (Home Assistant's default `payload_press`).
pub const PAYLOAD_PRESS: &[u8] = b"PRESS";

/// The discovery config of a button: `command_topic`, `payload_press` [`PAYLOAD_PRESS`],
/// and `device_class` (`identify`, `restart` or `update`) when set. No state topic.
///
/// # Panics
/// If `identity` is not a button's: a programming error.
pub fn button_discovery(identity: &EntityIdentity, device_class: Option<&str>) -> Value {
    let mut config = common_of(Component::Button, identity);
    config.insert("payload_press".into(), json!("PRESS"));
    insert_some(&mut config, "device_class", device_class);
    Value::Object(config)
}

/// The discovery config of a scene: `command_topic` and `payload_on` [`PAYLOAD_ON`]. No
/// state topic, no device class.
///
/// # Panics
/// If `identity` is not a scene's: a programming error.
pub fn scene_discovery(identity: &EntityIdentity) -> Value {
    let mut config = common_of(Component::Scene, identity);
    config.insert("payload_on".into(), json!("ON"));
    Value::Object(config)
}

/// The discovery config of a switch: `command_topic` and `state_topic`, `payload_on` and
/// `payload_off` [`PAYLOAD_ON`] and [`PAYLOAD_OFF`] (its states the same), and
/// `device_class` (`outlet` or `switch`) when set. Not optimistic: Home Assistant shows
/// the state rasl publishes.
///
/// # Panics
/// If `identity` is not a switch's: a programming error.
pub fn switch_discovery(identity: &EntityIdentity, device_class: Option<&str>) -> Value {
    let mut config = common_of(Component::Switch, identity);
    config.insert("payload_on".into(), json!("ON"));
    config.insert("payload_off".into(), json!("OFF"));
    insert_some(&mut config, "device_class", device_class);
    Value::Object(config)
}

/// The discovery config of a select: `command_topic`, `state_topic` and `options` (the
/// options' labels) in the order given. Its state and commands are an option's label.
///
/// # Panics
/// If `identity` is not a select's: a programming error.
pub fn select_discovery(identity: &EntityIdentity, options: &[String]) -> Value {
    let mut config = common_of(Component::Select, identity);
    config.insert("options".into(), json!(options));
    Value::Object(config)
}

/// What a number shows and allows, beside its identity: Home Assistant's `min`, `max`,
/// `step`, `mode`, `unit_of_measurement` and `device_class`.
#[derive(Debug, Clone, PartialEq)]
pub struct NumberDiscovery<'a> {
    /// The lowest value.
    pub min: f64,
    /// The highest value.
    pub max: f64,
    /// The step between values Home Assistant offers, 0.001 or more.
    pub step: f64,
    /// `auto`, `box` or `slider`.
    pub mode: &'a str,
    /// The unit shown, if any.
    pub unit_of_measurement: Option<&'a str>,
    /// Home Assistant's number device class, if any.
    pub device_class: Option<&'a str>,
}

/// The discovery config of a number: `command_topic`, `state_topic`, and what `number`
/// gives. Its state and commands are the value as decimal text.
///
/// # Panics
/// If `identity` is not a number's: a programming error.
pub fn number_discovery(identity: &EntityIdentity, number: &NumberDiscovery<'_>) -> Value {
    let mut config = common_of(Component::Number, identity);
    config.insert("min".into(), json!(number.min));
    config.insert("max".into(), json!(number.max));
    config.insert("step".into(), json!(number.step));
    config.insert("mode".into(), json!(number.mode));
    insert_some(
        &mut config,
        "unit_of_measurement",
        number.unit_of_measurement,
    );
    insert_some(&mut config, "device_class", number.device_class);
    Value::Object(config)
}

/// What a sensor shows, beside its identity: Home Assistant's `unit_of_measurement`,
/// `device_class`, `state_class`, `suggested_display_precision`, `options` (an `enum`
/// sensor's labels), `expire_after` (whole seconds) and `force_update` (when true), each
/// when set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SensorDiscovery<'a> {
    /// An `enum` sensor's states, in order.
    pub options: Option<&'a [String]>,
    /// Seconds without a new state before Home Assistant shows it unavailable.
    pub expire_after: Option<u32>,
    /// Whether Home Assistant records every state rasl publishes, even one equal to the last.
    pub force_update: bool,
    /// The unit shown.
    pub unit_of_measurement: Option<&'a str>,
    /// Home Assistant's sensor device class.
    pub device_class: Option<&'a str>,
    /// `measurement`, `measurement_angle`, `total` or `total_increasing`.
    pub state_class: Option<&'a str>,
    /// Decimals Home Assistant shows.
    pub suggested_display_precision: Option<u32>,
}

/// A sensor's state payload while its value is unknown (Home Assistant's `None`).
pub const PAYLOAD_UNKNOWN: &[u8] = b"None";

/// The discovery config of a sensor: `state_topic` and what `sensor` gives.
///
/// # Panics
/// If `identity` is not a sensor's: a programming error.
pub fn sensor_discovery(identity: &EntityIdentity, sensor: &SensorDiscovery<'_>) -> Value {
    let mut config = common_of(Component::Sensor, identity);
    insert_some(
        &mut config,
        "unit_of_measurement",
        sensor.unit_of_measurement,
    );
    insert_some(&mut config, "device_class", sensor.device_class);
    insert_some(&mut config, "state_class", sensor.state_class);
    insert_some(
        &mut config,
        "suggested_display_precision",
        sensor.suggested_display_precision,
    );
    insert_some(&mut config, "options", sensor.options);
    insert_some(&mut config, "expire_after", sensor.expire_after);
    if sensor.force_update {
        config.insert("force_update".into(), json!(true));
    }
    Value::Object(config)
}

/// The discovery config of an event: `state_topic`, `event_types` (the types' labels) in the
/// order given, and
/// `device_class` (`button`, `doorbell` or `motion`) when set.
///
/// # Panics
/// If `identity` is not an event's: a programming error.
pub fn event_discovery(
    identity: &EntityIdentity,
    event_types: &[String],
    device_class: Option<&str>,
) -> Value {
    let mut config = common_of(Component::Event, identity);
    config.insert("event_types".into(), json!(event_types));
    insert_some(&mut config, "device_class", device_class);
    Value::Object(config)
}

/// The message an event of `event_type` is: `{"event_type": "<name>"}`.
pub fn event_payload(event_type: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({ "event_type": event_type })).expect("an object of a string is JSON")
}

/// [`PAYLOAD_ON`] for true, [`PAYLOAD_OFF`] for false.
pub fn binary_state_payload(value: bool) -> &'static [u8] {
    if value {
        PAYLOAD_ON
    } else {
        PAYLOAD_OFF
    }
}
