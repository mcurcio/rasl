//! The light's JSON-schema messages, the discovery configs (pure). Ported from Python's
//! `tests/devices/homeassistant/test_messages.py` (mcurcio/rasl PR 26).

use serde_json::json;

use super::*;
use crate::homeassistant::discovery::{
    binary_sensor_discovery, binary_state_payload, light_discovery,
};
use crate::homeassistant::entity::{entity_identity, Component, EntitySettings};
use crate::homeassistant::light_color::LightColors;
use crate::homeassistant::ports::Choices;
use crate::mqtt::BrokerConfig;

fn effects() -> Choices {
    Choices::plain(&["movie", "ambient"])
}

fn state(on: bool, brightness: f64, effect: Option<&str>) -> LightState {
    LightState {
        on,
        brightness,
        effect: effect.map(Into::into),
        color: None,
    }
}

fn command(current: &LightState, message: serde_json::Value) -> LightState {
    apply_light_command(
        current,
        message.to_string().as_bytes(),
        &effects(),
        &LightColors::none(),
    )
    .unwrap()
}

#[test]
fn test_initial_state_is_on_full_and_the_first_effect() {
    assert_eq!(
        LightState::initial(effects().names(), &LightColors::none()),
        state(true, 1.0, Some("movie"))
    );
    assert_eq!(
        LightState::initial(&[], &LightColors::none()),
        state(true, 1.0, None)
    );
}

#[test]
fn test_off_outputs_black_and_keeps_brightness_and_effect() {
    let off = command(&state(true, 0.5, Some("ambient")), json!({"state": "OFF"}));
    assert_eq!(off, state(false, 0.5, Some("ambient")));
    assert_eq!(off.level(), 0.0);
}

#[test]
fn test_on_from_off_comes_back_in_the_first_effect_unless_one_is_named() {
    let off = state(false, 0.5, Some("ambient"));
    assert_eq!(
        command(&off, json!({"state": "ON"})),
        state(true, 0.5, Some("movie"))
    );
    let named = command(
        &off,
        json!({"state": "ON", "effect": "ambient", "brightness": 51}),
    );
    assert_eq!(named, state(true, 0.2, Some("ambient")));
}

#[test]
fn test_already_on_keeps_its_effect() {
    let on = state(true, 1.0, Some("ambient"));
    assert_eq!(command(&on, json!({"state": "ON", "brightness": 255})), on);
}

#[test]
fn test_brightness_zero_turns_it_off_as_home_assistant_does() {
    let on = state(true, 0.5, Some("movie"));
    assert_eq!(
        command(&on, json!({"state": "ON", "brightness": 0})),
        state(false, 0.5, Some("movie"))
    );
}

#[test]
fn test_a_brightness_alone_sets_the_level_and_keeps_on_off() {
    let off = state(false, 0.5, Some("movie"));
    assert_eq!(
        command(&off, json!({"brightness": 51})),
        state(false, 0.2, Some("movie"))
    );
    assert_eq!(command(&off, json!({"brightness": 51.0})).brightness, 0.2);
}

#[test]
fn test_other_keys_are_ignored() {
    let on = state(true, 1.0, Some("movie"));
    assert!(
        command(
            &on,
            json!({"state": "ON", "transition": 2, "color": {"r": 1}})
        )
        .on
    );
}

const UNREADABLE_NUMBERS: [&[u8]; 5] = [
    br#"{"state": "ON", "brightness": NaN}"#,
    br#"{"state": "ON", "brightness": Infinity}"#,
    br#"{"state": "ON", "brightness": -Infinity}"#,
    br#"{"state": "ON", "brightness": 1e400}"#,
    br#"{"state": "ON", "brightness": 51.5}"#,
];

#[test]
fn test_a_command_rasl_cannot_read_is_refused() {
    let deep = "[".repeat(100_000);
    let mut payloads: Vec<&[u8]> = vec![
        b"not json",
        b"[1]",
        br#"{"state": "MAYBE"}"#,
        br#"{"state": "ON", "brightness": 300}"#,
        br#"{"state": "ON", "brightness": -1}"#,
        br#"{"state": "ON", "brightness": true}"#,
        br#"{"state": "ON", "brightness": "full"}"#,
        br#"{"state": "ON", "effect": "disco"}"#,
        br#"{"state": "ON", "effect": 3}"#,
        br#"{"state": true}"#,
        b"\xff",
        deep.as_bytes(),
    ];
    payloads.extend(UNREADABLE_NUMBERS);
    let initial = LightState::initial(effects().names(), &LightColors::none());
    for payload in payloads {
        let refused = apply_light_command(&initial, payload, &effects(), &LightColors::none());
        assert!(refused.is_err(), "{}", String::from_utf8_lossy(payload));
    }
}

#[test]
fn test_a_state_message_rasl_cannot_read_is_refused() {
    let deep = "[".repeat(100_000);
    for payload in UNREADABLE_NUMBERS.into_iter().chain([deep.as_bytes()]) {
        assert!(decode_light_state(payload, &effects(), &LightColors::none()).is_err());
    }
}

#[test]
fn test_state_round_trips_and_keeps_brightness_while_off() {
    let off = state(false, 0.2, Some("ambient"));
    let message: serde_json::Value =
        serde_json::from_slice(&encode_light_state(&off, &effects())).unwrap();
    assert_eq!(
        message,
        json!({"state": "OFF", "brightness": 51, "color_mode": "brightness", "effect": "ambient"})
    );
    let restored = decode_light_state(
        &encode_light_state(&off, &effects()),
        &effects(),
        &LightColors::none(),
    )
    .unwrap();
    assert_eq!(restored.on, off.on);
    assert_eq!(restored.effect, off.effect);
    assert!((restored.brightness - off.brightness).abs() < 1e-12);
    let none: serde_json::Value =
        serde_json::from_slice(&encode_light_state(&state(true, 1.0, None), &effects())).unwrap();
    assert_eq!(
        none,
        json!({"state": "ON", "brightness": 255, "color_mode": "brightness"})
    );
}

#[test]
fn test_a_restored_effect_no_longer_listed_becomes_the_first() {
    let gone = br#"{"state": "ON", "effect": "gone"}"#;
    assert_eq!(
        decode_light_state(gone, &effects(), &LightColors::none()).unwrap(),
        state(true, 1.0, Some("movie"))
    );
    assert_eq!(
        decode_light_state(gone, &Choices::plain(&[]), &LightColors::none())
            .unwrap()
            .effect,
        None
    );
    assert!(decode_light_state(br#"{"brightness": 3}"#, &effects(), &LightColors::none()).is_err());
}

fn broker() -> BrokerConfig {
    BrokerConfig::from_vars(|name| (name == "MQTT_HOST").then(|| "mqtt.example.lan".into()))
        .unwrap()
}

fn entity(value: serde_json::Value) -> EntitySettings {
    serde_json::from_value(value).unwrap()
}

#[test]
fn test_light_discovery_is_the_json_schema_with_brightness_and_effects() {
    let identity = entity_identity(
        Component::Light,
        &broker(),
        &entity(json!({"name": "Living Room"})),
        "living",
    );
    let config = light_discovery(&identity, effects().labels(), &LightColors::none());
    assert_eq!(config["schema"], "json");
    assert_eq!(config["name"], "Living Room");
    assert_eq!(config["unique_id"], "rasl_living");
    assert_eq!(config["command_topic"], "rasl/living/set");
    assert_eq!(config["state_topic"], "rasl/living/state");
    assert_eq!(config["availability_topic"], "rasl/status");
    assert_eq!(config["payload_available"], "online");
    assert_eq!(config["payload_not_available"], "offline");
    assert_eq!(config["supported_color_modes"], json!(["brightness"]));
    assert_eq!(config["brightness"], true);
    assert_eq!(config["brightness_scale"], 255);
    assert_eq!(config["effect"], true);
    assert_eq!(config["effect_list"], json!(["movie", "ambient"]));
    assert_eq!(
        config["device"],
        json!({"identifiers": ["rasl_rasl"], "name": "rasl"})
    );
    assert_eq!(config["origin"]["name"], "rasl");
    let plain = light_discovery(&identity, &[], &LightColors::none());
    assert!(plain.get("effect_list").is_none() && plain.get("effect").is_none());
}

#[test]
#[should_panic(expected = "not a light")]
fn test_a_sensor_has_no_light_discovery() {
    let identity = entity_identity(Component::BinarySensor, &broker(), &entity(json!({})), "s");
    let _ = light_discovery(&identity, effects().labels(), &LightColors::none());
}

#[test]
fn test_binary_sensor_discovery_and_payloads() {
    let identity = entity_identity(Component::BinarySensor, &broker(), &entity(json!({})), "tv");
    let config = binary_sensor_discovery(&identity, &Default::default());
    assert_eq!(
        (&config["payload_on"], &config["payload_off"]),
        (&json!("ON"), &json!("OFF"))
    );
    assert!(config.get("device_class").is_none() && config.get("command_topic").is_none());
    assert_eq!(
        (binary_state_payload(true), binary_state_payload(false)),
        (&b"ON"[..], &b"OFF"[..])
    );
}
