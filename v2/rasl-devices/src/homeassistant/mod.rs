//! Home Assistant over MQTT: graph nodes that are entities in Home Assistant. A port of
//! `rasl/devices/homeassistant` (mcurcio/rasl PR 26, bead rasl-5fe).
//!
//! Owner, 2026-11-29: "We need to add home assistant integration so I can sync the lights";
//! of the options offered he picked "HA controls rasl" (Home Assistant gets a light: on/off,
//! brightness, which look is showing) and "rasl reports TV state" (Home Assistant gets an
//! on/off sensor rasl computes); and "MQTT makes sense as the natural integration and can be
//! easily represented as nodes in the graph".
//!
//! - [`HassLightNode`] (`HassLight`): a light Home Assistant controls; its on/off, brightness
//!   and effect come out as outputs.
//! - [`HassBinarySensorNode`] (`HassBinarySensor`): a bool input shown as a binary sensor.
//! - [`entity`]: the entity settings, topic layout and broker link both share.
//! - [`discovery`] and [`light_state`]: the discovery configs and the light's messages (pure).
//!
//! Both use Home Assistant's MQTT discovery and share one broker session per connection
//! ([`crate::mqtt`]); neither waits on the network in `start` or `pull`.

pub mod binary_sensor;
pub mod discovery;
pub mod entity;
pub mod light;
pub mod light_state;

pub use binary_sensor::{HassBinarySensorConfig, HassBinarySensorNode};
pub use light::{HassLightConfig, HassLightNode, RESERVED_PORTS};
