//! Home Assistant over MQTT: graph nodes that are entities in Home Assistant. A port of
//! `rasl/devices/homeassistant` (mcurcio/rasl PR 26, bead rasl-5fe).
//!
//! Owner, 2026-11-29: "We need to add home assistant integration so I can sync the lights";
//! of the options offered he picked "HA controls rasl" (Home Assistant gets a light: on/off,
//! brightness, which look is showing) and "rasl reports TV state" (Home Assistant gets an
//! on/off sensor rasl computes); and "MQTT makes sense as the natural integration and can be
//! easily represented as nodes in the graph".
//!
//! Owner, 2026-12-19, extending it to Home Assistant's other entity kinds: "All the bells and
//! whistles"; his answers to the questions with it picked an optional `current` input on a
//! select and a number, and a press that is true for one frame. Later that day he asked for
//! presses as events ("what if we created a new 'event' type in the rasl type system that
//! impulse based?") and took the design that makes a press a count: the existing `counter`
//! type, each press counted, and HassEvent's inputs left as they are.
//!
//! - [`controlled`]: entities Home Assistant sets and rasl keeps ([`controlled::ControlledNode`]):
//!   [`HassLightNode`] (`HassLight`: on/off, brightness, effect, colour), [`HassSwitchNode`]
//!   (`HassSwitch`), [`HassSelectNode`] (`HassSelect`) and [`HassNumberNode`] (`HassNumber`),
//!   the last three settable by the graph through `current`.
//! - [`press`]: entities Home Assistant presses, as the count of their presses
//!   ([`press::PressNode`], over a shared [`press::PressCount`]): [`HassButtonNode`]
//!   (`HassButton`), [`HassSceneNode`] (`HassScene`).
//! - [`reported`]: values the graph reports ([`reported::ReportedNode`]):
//!   [`HassBinarySensorNode`] (`HassBinarySensor`), [`HassSensorNode`] (`HassSensor`).
//! - [`state`]: an on/off entity Home Assistant owns, which rasl only follows:
//!   [`HassStateNode`] (`HassState`).
//! - [`topic_value`]: a value folded from one topic, shared by the nodes that read it (what
//!   [`press`] and [`state`] hold).
//! - [`HassEventNode`] (`HassEvent`): rising edges of bool inputs, as events.
//! - [`values`]: float vectors on rasl's topics, with no discovery: [`MqttInNode`] (`MqttIn`,
//!   a [`controlled::Controlled`] model) and [`MqttOutNode`] (`MqttOut`, a
//!   [`reported::Reported`] model).
//! - [`entity`]: the entity settings, topic layout and broker link all share; [`ports`]: the
//!   ports they share (names that become ports, 1-element payloads).
//! - [`discovery`], [`light_state`], [`light_color`] and each model's functions: the discovery configs and the
//!   messages (pure).
//!
//! All but [`state`] and [`values`] use Home Assistant's MQTT discovery, and all share rasl's one broker session
//! ([`crate::mqtt`]); none waits on the network in `start` or `pull`.

pub mod binary_sensor;
pub mod controlled;
pub mod discovery;
pub mod entity;
pub mod event;
pub mod light;
pub mod light_color;
pub mod light_state;
pub mod number;
pub mod ports;
pub mod press;
pub mod reported;
pub mod select;
pub mod sensor;
pub mod state;
pub mod switch;
#[cfg(test)]
pub(crate) mod test_support;
pub mod topic_value;
pub mod values;

pub use binary_sensor::{HassBinarySensorConfig, HassBinarySensorNode};
pub use event::{HassEventConfig, HassEventNode};
pub use light::{HassLightConfig, HassLightNode, Light, RESERVED_PORTS};
pub use number::{HassNumberConfig, HassNumberNode};
pub use press::{HassButtonConfig, HassButtonNode, HassSceneConfig, HassSceneNode};
pub use select::{HassSelectConfig, HassSelectNode};
pub use sensor::{HassSensorConfig, HassSensorNode};
pub use state::{HassStateConfig, HassStateNode};
pub use switch::{HassSwitchConfig, HassSwitchNode};
pub use values::{MqttInConfig, MqttInNode, MqttOutConfig, MqttOutNode};
