//! A Home Assistant light's state, and the JSON-schema messages that carry it (pure). A port
//! of `rasl/devices/homeassistant/light_state.py` (mcurcio/rasl PR 26).
//!
//! The state and command messages are Home Assistant's MQTT JSON light schema
//! (<https://www.home-assistant.io/integrations/light.mqtt/#json-schema>), with brightness on
//! a 0 to 255 wire scale ([`BRIGHTNESS_SCALE`]) and `color_mode` `brightness`.
//!
//! Defaults proposed to the owner (2026-11-29, guidance, revisable): turned off, the light
//! outputs black ([`LightState::level`] is 0); turned on again without an effect named, it
//! shows the first effect; its last setting survives a rasl restart (the retained state
//! message, [`decode_light_state`]).

use serde_json::{Map, Value};

use super::discovery::BRIGHTNESS_SCALE;

/// A state or command message rasl cannot read: not a JSON object, or a `state`,
/// `brightness` or `effect` of the wrong type or out of range.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct LightPayloadError(pub String);

/// What Home Assistant has set the light to.
#[derive(Debug, Clone, PartialEq)]
pub struct LightState {
    /// Whether it is on.
    pub on: bool,
    /// The level set, 0 to 1; kept while the light is off, so it comes back at the same level.
    pub brightness: f64,
    /// The effect showing: one of the node's effects, or `None` when it has none.
    pub effect: Option<String>,
}

impl LightState {
    /// The state before Home Assistant or a retained message has set one: on, at full
    /// brightness, showing the first effect (`None` when there are none).
    pub fn initial(effects: &[String]) -> Self {
        Self {
            on: true,
            brightness: 1.0,
            effect: effects.first().cloned(),
        }
    }

    /// The light's output level, 0 to 1: `brightness` while on, 0 while off.
    pub fn level(&self) -> f64 {
        if self.on {
            self.brightness
        } else {
            0.0
        }
    }
}

/// The payload as a JSON object.
fn object(payload: &[u8]) -> Result<Map<String, Value>, LightPayloadError> {
    match serde_json::from_slice::<Value>(payload) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(other) => Err(LightPayloadError(format!(
            "not a JSON object: {}",
            kind(&other)
        ))),
        Err(e) => Err(LightPayloadError(format!("not a JSON object: {e}"))),
    }
}

/// A JSON value's kind, for messages.
fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// `state` as true (`ON`) or false (`OFF`); `None` when absent.
fn on_off(message: &Map<String, Value>) -> Result<Option<bool>, LightPayloadError> {
    match message.get("state") {
        None => Ok(None),
        Some(Value::String(s)) if s == "ON" => Ok(Some(true)),
        Some(Value::String(s)) if s == "OFF" => Ok(Some(false)),
        Some(other) => Err(LightPayloadError(format!(
            "state must be ON or OFF, got {other}"
        ))),
    }
}

/// `brightness` on the wire scale (0 to [`BRIGHTNESS_SCALE`]); `None` when absent.
fn brightness(message: &Map<String, Value>) -> Result<Option<u32>, LightPayloadError> {
    let Some(value) = message.get("brightness") else {
        return Ok(None);
    };
    let whole = match value {
        Value::Number(n) => n
            .as_i64()
            .map(|i| i as f64)
            .or_else(|| n.as_f64())
            .filter(|f| f.is_finite() && f.fract() == 0.0),
        _ => None,
    };
    let Some(whole) = whole else {
        return Err(LightPayloadError(format!(
            "brightness must be a whole number, got {value}"
        )));
    };
    if !(0.0..=f64::from(BRIGHTNESS_SCALE)).contains(&whole) {
        return Err(LightPayloadError(format!(
            "brightness must be 0 to {BRIGHTNESS_SCALE}, got {value}"
        )));
    }
    Ok(Some(whole as u32))
}

/// `effect`; `None` when absent.
fn effect(message: &Map<String, Value>) -> Result<Option<String>, LightPayloadError> {
    match message.get("effect") {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(other) => Err(LightPayloadError(format!(
            "effect must be a string, got {other}"
        ))),
    }
}

/// A wire brightness as a level, 0 to 1.
fn level_of(wire: u32) -> f64 {
    f64::from(wire) / f64::from(BRIGHTNESS_SCALE)
}

/// The state after Home Assistant's command `payload`.
///
/// `{"state": "OFF"}` turns the light off, keeping brightness and effect. `{"state": "ON"}`
/// turns it on; a `brightness` (1 to 255) sets the level, and 0 turns it off as Home
/// Assistant itself does; an `effect` selects that effect. Turned on from off with no effect
/// named, it shows the first effect; already on, it keeps its effect. Other keys
/// (`transition`, `color`) are ignored.
///
/// # Errors
/// [`LightPayloadError`] if the payload cannot be read, or names an effect that is not one
/// of `effects`.
pub fn apply_light_command(
    state: &LightState,
    payload: &[u8],
    effects: &[String],
) -> Result<LightState, LightPayloadError> {
    let message = object(payload)?;
    let on = on_off(&message)?;
    let wire = brightness(&message)?;
    let named = effect(&message)?;
    if let Some(name) = &named {
        if !effects.contains(name) {
            return Err(LightPayloadError(format!(
                "effect {name:?} is not one of {effects:?}"
            )));
        }
    }
    if on == Some(false) || wire == Some(0) {
        return Ok(LightState {
            on: false,
            ..state.clone()
        });
    }
    let turned_on = on == Some(true) && !state.on;
    let effect = match named {
        Some(name) => Some(name),
        None if turned_on => effects.first().cloned(),
        None => state.effect.clone(),
    };
    Ok(LightState {
        on: state.on || turned_on,
        brightness: wire.map_or(state.brightness, level_of),
        effect,
    })
}

/// The state message for `state`: `state` (`ON`/`OFF`), `brightness` (0 to 255, also while
/// off, so a restore keeps it), `color_mode` `brightness`, and `effect` when there is one.
/// UTF-8 JSON.
pub fn encode_light_state(state: &LightState) -> Vec<u8> {
    let mut message = Map::new();
    message.insert("state".into(), (if state.on { "ON" } else { "OFF" }).into());
    // Python's round(): ties to even
    let wire = (state.brightness * f64::from(BRIGHTNESS_SCALE)).round_ties_even() as u32;
    message.insert("brightness".into(), wire.into());
    message.insert("color_mode".into(), "brightness".into());
    if let Some(effect) = &state.effect {
        message.insert("effect".into(), effect.clone().into());
    }
    serde_json::to_vec(&Value::Object(message)).expect("a map of strings and numbers is JSON")
}

/// The state a retained state message ([`encode_light_state`]) records, against the node's
/// effects now: an effect no longer among them becomes the first one (`None` when there are
/// none), and a missing brightness is full.
///
/// # Errors
/// [`LightPayloadError`] if the payload cannot be read or has no `state`.
pub fn decode_light_state(
    payload: &[u8],
    effects: &[String],
) -> Result<LightState, LightPayloadError> {
    let message = object(payload)?;
    let on =
        on_off(&message)?.ok_or_else(|| LightPayloadError("a state message needs state".into()))?;
    let wire = brightness(&message)?;
    let effect = effect(&message)?
        .filter(|name| effects.contains(name))
        .or_else(|| effects.first().cloned());
    Ok(LightState {
        on,
        brightness: wire.map_or(1.0, level_of),
        effect,
    })
}

#[cfg(test)]
mod tests;
