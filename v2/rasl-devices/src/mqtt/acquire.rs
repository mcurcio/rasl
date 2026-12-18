//! Sharing sessions: nodes with one [`BrokerConfig`] share one session. A port of
//! `rasl/devices/mqtt/acquire.py` (mcurcio/rasl PR 26).
//!
//! A session is a shared resource ([`NodeContext::acquire`]): the first node to ask opens
//! it, the last to release it closes it. A live reload is make-before-break (the new nodes
//! start while the old ones still hold the session), so a reload that keeps the settings
//! keeps the connection and the broker sees no reconnect. A changed setting is another key,
//! so a reload that changes one opens a new session and closes the old one.
//!
//! Tests place a fake session under [`session_key`] with [`share_session`] before starting a
//! node; the node then shares the fake (the opener's open and close apply).

use std::sync::{Arc, OnceLock};

use rasl_graph::{Lease, NodeContext, ResourceError, ResourceKey};

use super::rumqttc_session::RumqttcSession;
use super::session::MqttSession;
use super::settings::BrokerConfig;

/// The resource kind of a session.
pub const SESSION_KIND: &str = "mqtt.session";

/// The key of the session for `config`: kind [`SESSION_KIND`], every field of the config as
/// its params ([`BrokerConfig::key_params`]: the password's variable name, never the
/// password).
pub fn session_key(config: &BrokerConfig) -> ResourceKey {
    ResourceKey {
        kind: SESSION_KIND.into(),
        params: config.key_params(),
    }
}

/// What the registry holds under a session key: the session, as nodes see it.
struct Shared(Arc<dyn MqttSession>);

/// One node's share of a session. Give it back with [`SessionLease::release`] in `stop`.
pub struct SessionLease {
    lease: Lease,
    session: Arc<dyn MqttSession>,
}

impl SessionLease {
    /// The session.
    pub fn session(&self) -> &Arc<dyn MqttSession> {
        &self.session
    }

    /// Give the share back; the last holder's release closes the session.
    pub async fn release(self) {
        self.lease.release().await;
    }
}

impl std::fmt::Debug for SessionLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionLease")
            .field("key", self.lease.key())
            .finish_non_exhaustive()
    }
}

/// A share of the session for `config`, opening a [`RumqttcSession`] if none is open.
/// Returns without waiting for the broker.
///
/// # Errors
/// [`ResourceError`] with the [`super::MqttConfigError`]'s text if the password's environment
/// variable is not set or the CA file cannot be read.
pub async fn acquire_session(
    ctx: &NodeContext,
    config: &BrokerConfig,
) -> Result<SessionLease, ResourceError> {
    // The close needs the adapter itself; the registry holds it as the port
    let opened: Arc<OnceLock<Arc<RumqttcSession>>> = Arc::new(OnceLock::new());
    let for_close = Arc::clone(&opened);
    let config_for_open = config.clone();
    acquire(
        ctx,
        config,
        Box::new(move || {
            Box::pin(async move {
                let session = RumqttcSession::open(&config_for_open)
                    .await
                    .map_err(|e| ResourceError(e.to_string()))?;
                let _ = opened.set(Arc::clone(&session));
                Ok(Arc::new(Shared(session)) as rasl_graph::node::context::SharedResource)
            })
        }),
        Box::new(move |_| {
            Box::pin(async move {
                if let Some(session) = for_close.get() {
                    session.close().await;
                }
            })
        }),
    )
    .await
}

/// Place `session` under the key of `config`, as if opened there, and take one share of
/// it: nodes started after this with the same settings share it. `close` runs when the last
/// share is released. For tests and harnesses that stand a session in for the network.
///
/// # Errors
/// [`ResourceError`] if a session of another kind is open under the key.
pub async fn share_session(
    ctx: &NodeContext,
    config: &BrokerConfig,
    session: Arc<dyn MqttSession>,
    close: impl FnOnce() + Send + 'static,
) -> Result<SessionLease, ResourceError> {
    acquire(
        ctx,
        config,
        Box::new(move || {
            Box::pin(async move {
                Ok(Arc::new(Shared(session)) as rasl_graph::node::context::SharedResource)
            })
        }),
        Box::new(move |_| {
            Box::pin(async move {
                close();
            })
        }),
    )
    .await
}

async fn acquire(
    ctx: &NodeContext,
    config: &BrokerConfig,
    open: rasl_graph::node::context::OpenFn,
    close: rasl_graph::node::context::CloseFn,
) -> Result<SessionLease, ResourceError> {
    let key = session_key(config);
    let lease = ctx.acquire(key, open, close).await?;
    match lease.get::<Shared>() {
        Some(shared) => Ok(SessionLease {
            session: Arc::clone(&shared.0),
            lease,
        }),
        None => {
            let what = lease.key().to_string();
            lease.release().await;
            Err(ResourceError(format!("{what} holds something else")))
        }
    }
}
