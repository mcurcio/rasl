//! MQTT: one shared broker connection for the nodes that use a broker. A port of
//! `rasl/devices/mqtt` (mcurcio/rasl PR 26). It has no nodes of its own;
//! [`crate::homeassistant`] builds on it.
//!
//! - [`session`]: the port nodes code against ([`MqttSession`]): publish, subscribe and
//!   watch the connection, none of which waits on the network.
//! - [`settings`]: rasl's one broker connection ([`BrokerConfig`]), read from the environment
//!   (`MQTT_HOST` and the rest), and the load-time warning about it.
//! - [`acquire`]: sharing that session through the runtime's shared resources.
//! - [`rumqttc_session`]: the session over rumqttc, the one module that names an MQTT library.
//! - [`testing`]: a fake session for tests, which keeps the same contract.

pub mod acquire;
mod backoff;
mod callbacks;
mod retained;
pub mod rumqttc_session;
pub mod session;
pub mod settings;
mod subscriptions;
pub mod testing;

pub use acquire::{acquire_session, session_key, share_session, SessionLease, SESSION_KIND};
pub use rumqttc_session::RumqttcSession;
pub use session::{
    ConnectionListener, MessageHandler, MqttMessage, MqttSession, PublishOutcome, Subscription,
    TopicError,
};
pub use settings::{
    cleartext_password_warning, BrokerConfig, Login, MqttConfigError, Password, Tls,
};
