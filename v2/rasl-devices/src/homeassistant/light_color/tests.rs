//! A light's colour (pure): the settings, each mode's command, echo and restore, the payload
//! in each mode's model, refusals, and the light state and discovery with colour.

use rasl_color::payloads::model_of;
use serde_json::json;

use super::*;
use crate::homeassistant::discovery::light_discovery;
use crate::homeassistant::entity::{entity_identity, Component, EntitySettings};
use crate::homeassistant::light_state::{
    apply_light_command, decode_light_state, encode_light_state, LightState,
};
use crate::homeassistant::ports::Choices;
use crate::mqtt::BrokerConfig;

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| (*n).to_string()).collect()
}

fn colors(modes: &[&str]) -> LightColors {
    LightColors::from_settings(&names(modes), None, None).unwrap()
}

fn all() -> LightColors {
    colors(&["hs", "rgb", "rgbw", "xy", "color_temp"])
}

fn object(value: serde_json::Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

fn command(colors: &LightColors, value: serde_json::Value) -> Result<Option<LightColor>, String> {
    colors
        .read_command(&object(value))
        .map(|(color, _)| color)
        .map_err(|e| e.to_string())
}

/// The payload's model name and its one row.
fn row(color: &LightColor) -> (String, Vec<f32>) {
    let payload = color.payload();
    let matrix = payload.as_matrix().unwrap().clone();
    assert_eq!(matrix.count(), 1);
    (
        model_of(&matrix).unwrap().name().to_string(),
        matrix.data().iter().copied().collect(),
    )
}

#[test]
fn test_each_mode_comes_out_in_its_own_model_unconverted() {
    let cases = [
        (
            json!({"color": {"r": 255, "g": 51, "b": 0}}),
            "srgb",
            vec![1.0, 0.2, 0.0],
        ),
        (
            json!({"color": {"r": 0, "g": 0, "b": 255, "w": 102}}),
            "rgbw",
            vec![0.0, 0.0, 1.0, 0.4],
        ),
        (
            json!({"color": {"h": 90.0, "s": 50.0}}),
            "hsv",
            vec![0.25, 0.5, 1.0],
        ),
        (
            json!({"color": {"x": 0.3, "y": 0.6}}),
            "xyy",
            vec![0.3, 0.6, rasl_color::peak_luminance(0.3, 0.6) as f32],
        ),
        (
            json!({"color_temp": 5250}),
            "hsbk",
            vec![0.0, 0.0, 1.0, 0.5],
        ),
    ];
    for (message, model, values) in cases {
        let color = command(&all(), message.clone()).unwrap().unwrap();
        let (got, data) = row(&color);
        assert_eq!(got, model, "{message}");
        for (a, b) in data.iter().zip(&values) {
            assert!((a - b).abs() < 1e-6, "{message}: {data:?} != {values:?}");
        }
        assert_eq!(data.len(), values.len());
    }
}

#[test]
fn test_a_hue_of_360_is_0() {
    let color = command(&all(), json!({"color": {"h": 360, "s": 100}}))
        .unwrap()
        .unwrap();
    assert_eq!(row(&color).1, [0.0, 1.0, 1.0]);
}

#[test]
fn test_a_colour_out_of_range_or_unreadable_is_refused() {
    for message in [
        json!({"color": {"r": 256, "g": 0, "b": 0}}),
        json!({"color": {"r": -1, "g": 0, "b": 0}}),
        json!({"color": {"r": 1.5, "g": 0, "b": 0}}),
        json!({"color": {"r": 1, "g": 0}}),
        json!({"color": {"r": 0, "g": 0, "b": 0, "w": 300}}),
        json!({"color": {"h": 361, "s": 0}}),
        json!({"color": {"h": -1, "s": 0}}),
        json!({"color": {"h": 0, "s": 101}}),
        json!({"color": {"h": "red", "s": 0}}),
        json!({"color": {"x": 1.1, "y": 0.3}}),
        json!({"color": {"x": 0.3}}),
        json!({"color": {"c": 1}}),
        json!({"color": [1, 2, 3]}),
        json!({"color_temp": 1999}),
        json!({"color_temp": 6536}),
        json!({"color_temp": 3000.5}),
        json!({"color": {"h": 0, "s": 0}, "color_temp": 3000}),
    ] {
        assert!(command(&all(), message.clone()).is_err(), "{message}");
    }
}

#[test]
fn test_a_mode_not_offered_is_refused() {
    let wheel = colors(&["hs", "color_temp"]);
    for message in [
        json!({"color": {"r": 1, "g": 2, "b": 3}}),
        json!({"color": {"r": 1, "g": 2, "b": 3, "w": 4}}),
        json!({"color": {"x": 0.3, "y": 0.3}}),
    ] {
        let e = command(&wheel, message.clone()).unwrap_err();
        assert!(
            e.contains("not one of this light's (hs, color_temp)"),
            "{e}"
        );
    }
    let e = command(&colors(&["rgb"]), json!({"color_temp": 3000})).unwrap_err();
    assert!(e.contains("color_temp"), "{e}");
}

#[test]
fn test_a_light_with_no_colour_ignores_colours() {
    let none = LightColors::none();
    assert_eq!(command(&none, json!({"color": {"r": 1}})), Ok(None));
    assert_eq!(command(&none, json!({"color_temp": 1})), Ok(None));
    assert_eq!(none.initial(), None);
}

#[test]
fn test_the_initial_colour_is_white_in_the_first_mode() {
    let first = |modes: &[&str]| colors(modes).initial().unwrap();
    assert_eq!(first(&["rgb", "hs"]), LightColor::Rgb([255; 3]));
    assert_eq!(first(&["rgbw"]), LightColor::Rgbw([255, 255, 255, 0]));
    assert_eq!(
        first(&["hs", "rgb"]),
        LightColor::Hs {
            hue: 0.0,
            saturation: 0.0
        }
    );
    assert_eq!(
        first(&["xy"]),
        LightColor::Xy {
            x: 0.3127,
            y: 0.329
        }
    );
    assert_eq!(
        first(&["color_temp"]),
        LightColor::ColorTemp { kelvin: 6500 }
    );
    let warm = LightColors::from_settings(&names(&["color_temp"]), Some(1800), Some(4000)).unwrap();
    assert_eq!(warm.initial(), Some(LightColor::ColorTemp { kelvin: 4000 }));
}

#[test]
fn test_settings_are_checked() {
    let refused = |modes: &[&str], min: Option<u32>, max: Option<u32>| {
        LightColors::from_settings(&names(modes), min, max)
            .unwrap_err()
            .field
    };
    assert_eq!(
        refused(&["white"], None, None).as_deref(),
        Some("color_modes")
    );
    assert_eq!(
        refused(&["brightness"], None, None).as_deref(),
        Some("color_modes")
    );
    assert_eq!(
        refused(&["hs", "hs"], None, None).as_deref(),
        Some("color_modes")
    );
    assert_eq!(
        refused(&["hs"], Some(2500), None).as_deref(),
        Some("min_kelvin")
    );
    assert_eq!(
        refused(&[], None, Some(5000)).as_deref(),
        Some("max_kelvin")
    );
    let temp = &["color_temp"];
    assert_eq!(
        refused(temp, Some(1000), None).as_deref(),
        Some("min_kelvin")
    );
    assert_eq!(
        refused(temp, None, Some(10_000)).as_deref(),
        Some("max_kelvin")
    );
    assert_eq!(
        refused(temp, Some(5000), Some(4000)).as_deref(),
        Some("max_kelvin")
    );
    let ok = LightColors::from_settings(&names(temp), Some(1500), Some(9000)).unwrap();
    assert_eq!((ok.min_kelvin(), ok.max_kelvin()), (1500, 9000));
    let defaults = colors(temp);
    assert_eq!((defaults.min_kelvin(), defaults.max_kelvin()), (2000, 6535));
}

fn effects() -> Choices {
    Choices::plain(&["movie"])
}

fn apply(state: &LightState, colors: &LightColors, value: serde_json::Value) -> LightState {
    apply_light_command(state, value.to_string().as_bytes(), &effects(), colors).unwrap()
}

#[test]
fn test_a_command_sets_the_colour_on_or_off_and_off_keeps_it() {
    let c = all();
    let on = LightState::initial(effects().names(), &c);
    assert_eq!(
        on.color,
        Some(LightColor::Hs {
            hue: 0.0,
            saturation: 0.0
        })
    );
    let red = apply(
        &on,
        &c,
        json!({"state": "ON", "color": {"r": 255, "g": 0, "b": 0}}),
    );
    assert_eq!(red.color, Some(LightColor::Rgb([255, 0, 0])));
    let off = apply(
        &red,
        &c,
        json!({"state": "OFF", "color": {"x": 0.2, "y": 0.2}}),
    );
    assert_eq!((off.on, &off.color), (false, &red.color));
    // A colour alone sets it and keeps the light off
    let warm = apply(&off, &c, json!({"color_temp": 2700}));
    assert_eq!(
        (warm.on, warm.color),
        (false, Some(LightColor::ColorTemp { kelvin: 2700 }))
    );
    // A command without a colour keeps it
    let dim = apply(&red, &c, json!({"brightness": 10}));
    assert_eq!(dim.color, red.color);
    // A refused colour refuses the whole command, even turning off
    let refused = apply_light_command(
        &red,
        br#"{"state": "OFF", "color": {"r": 999, "g": 0, "b": 0}}"#,
        &effects(),
        &c,
    );
    assert!(refused.is_err());
}

#[test]
fn test_the_state_message_carries_the_mode_and_the_colour_and_restores_it() {
    let c = all();
    let on = LightState::initial(effects().names(), &c);
    for (command, echoed) in [
        (
            json!({"color": {"r": 10, "g": 20, "b": 30}}),
            json!({"color_mode": "rgb", "color": {"r": 10, "g": 20, "b": 30}}),
        ),
        (
            json!({"color": {"r": 10, "g": 20, "b": 30, "w": 40}}),
            json!({"color_mode": "rgbw", "color": {"r": 10, "g": 20, "b": 30, "w": 40}}),
        ),
        (
            json!({"color": {"h": 200.5, "s": 30}}),
            json!({"color_mode": "hs", "color": {"h": 200.5, "s": 30.0}}),
        ),
        (
            json!({"color": {"x": 0.25, "y": 0.5}}),
            json!({"color_mode": "xy", "color": {"x": 0.25, "y": 0.5}}),
        ),
        (
            json!({"color_temp": 3000}),
            json!({"color_mode": "color_temp", "color_temp": 3000}),
        ),
    ] {
        let state = apply(&on, &c, command.clone());
        let encoded = encode_light_state(&state, &effects());
        let message: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        let mut expected = json!({"state": "ON", "brightness": 255, "effect": "movie"});
        expected
            .as_object_mut()
            .unwrap()
            .extend(echoed.as_object().unwrap().clone());
        assert_eq!(message, expected, "{command}");
        assert_eq!(
            decode_light_state(&encoded, &effects(), &c).unwrap(),
            state,
            "{command}"
        );
    }
}

#[test]
fn test_a_restored_colour_that_no_longer_fits_becomes_the_initial_colour() {
    let wheel = colors(&["hs", "color_temp"]);
    let white = wheel.initial();
    for retained in [
        json!({"state": "ON", "color_mode": "rgb", "color": {"r": 1, "g": 2, "b": 3}}),
        json!({"state": "ON", "color_mode": "brightness"}),
        json!({"state": "ON"}),
        json!({"state": "ON", "color_mode": "color_temp", "color_temp": 9000}),
        json!({"state": "ON", "color_mode": "hs", "color": {"x": 0.3, "y": 0.3}}),
        json!({"state": "ON", "color_mode": "hs"}),
    ] {
        let state =
            decode_light_state(retained.to_string().as_bytes(), &effects(), &wheel).unwrap();
        assert_eq!(state.color, white, "{retained}");
        assert!(state.on);
    }
    // Colour settings removed: no colour, and the echo is brightness-only again
    let state = decode_light_state(
        br#"{"state": "ON", "color_mode": "hs", "color": {"h": 1, "s": 2}}"#,
        &effects(),
        &LightColors::none(),
    )
    .unwrap();
    assert_eq!(state.color, None);
}

#[test]
fn test_discovery_lists_the_modes_and_the_kelvin_range() {
    let broker =
        BrokerConfig::from_vars(|name| (name == "MQTT_HOST").then(|| "mqtt.example.lan".into()))
            .unwrap();
    let settings: EntitySettings = serde_json::from_value(json!({})).unwrap();
    let identity = entity_identity(Component::Light, &broker, &settings, "living");
    let config = light_discovery(&identity, &[], &colors(&["hs", "color_temp"]));
    assert_eq!(config["supported_color_modes"], json!(["hs", "color_temp"]));
    assert_eq!(config["color_temp_kelvin"], true);
    assert_eq!(config["min_kelvin"], 2000);
    assert_eq!(config["max_kelvin"], 6535);
    assert_eq!(config["brightness"], true);
    let rgb = light_discovery(&identity, &[], &colors(&["rgb"]));
    assert_eq!(rgb["supported_color_modes"], json!(["rgb"]));
    for key in ["color_temp_kelvin", "min_kelvin", "max_kelvin"] {
        assert!(rgb.get(key).is_none(), "{key}");
    }
    let plain = light_discovery(&identity, &[], &LightColors::none());
    assert_eq!(plain["supported_color_modes"], json!(["brightness"]));
}
