//! MQTT: one shared broker connection for the nodes that use a broker. A port of
//! `rasl/devices/mqtt` (mcurcio/rasl PR 26). It has no nodes of its own;
//! [`crate::homeassistant`] builds on it.
//!
//! - [`session`]: the port nodes code against ([`MqttSession`]): publish, subscribe and
//!   watch the connection, none of which waits on the network.
//! - [`settings`]: the broker settings every MQTT node takes ([`MqttBrokerSettings`]) and the
//!   connection they describe ([`BrokerConfig`]), and the load-time warnings about them.
//! - [`acquire`]: sharing one session per [`BrokerConfig`] through the runtime's shared
//!   resources.
//! - [`rumqttc_session`]: the session over rumqttc, the one module that names an MQTT library.
//! - [`testing`]: a fake session for tests, which keeps the same contract.

pub mod acquire;
mod callbacks;
pub mod rumqttc_session;
pub mod session;
pub mod settings;
pub mod testing;

pub use acquire::{acquire_session, session_key, share_session, SessionLease, SESSION_KIND};
pub use rumqttc_session::RumqttcSession;
pub use session::{
    ConnectionListener, MessageHandler, MqttMessage, MqttSession, Subscription, TopicError,
};
pub use settings::{
    broker_warnings, client_id_conflicts, BrokerConfig, MqttBrokerSettings, MqttConfigError,
};
