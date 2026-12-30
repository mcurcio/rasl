//! [`TopicValue`]: a value folded from the messages of one MQTT topic, shared by every node
//! that reads it (a pressed entity's count, the state of an entity Home Assistant owns).
//!
//! It is a shared resource with one subscription, held by each of those nodes, so it outlives
//! the restart of one: a live reload is make-before-break (the new node takes hold before the
//! old one lets go), and the broker would send the new node nothing on a topic the session is
//! already subscribed to.

use std::any::Any;
use std::sync::{Arc, Mutex};

use rasl_graph::{Counter, Lease, NodeContext, ResourceError, ResourceKey};

use crate::mqtt::{
    acquire_session, BrokerConfig, MessageHandler, MqttMessage, SessionLease, Subscription,
};

/// The value after a message, from the value before it; `None` leaves it as it is, and no
/// watcher is told.
pub type Fold<T> = Box<dyn Fn(T, &MqttMessage) -> Option<T> + Send + Sync>;

/// Told the value when it starts watching, then after every message that sets it.
pub type Watcher<T> = Box<dyn Fn(T) + Send + Sync>;

/// How a [`TopicValue`] opens: the connection, the topic, the value before any message and
/// what a message does to it.
pub struct TopicSource<T> {
    /// rasl's connection.
    pub broker: BrokerConfig,
    /// The topic it subscribes to.
    pub topic: String,
    /// The value before any message, made when it opens.
    pub initial: fn() -> T,
    /// What each message does.
    pub fold: Fold<T>,
    /// Counts the messages `fold` refuses ([`TopicValue::refused`]).
    pub refused: Counter,
}

impl<T> TopicSource<T> {
    /// The key of its value among the shared resources of `kind`, on `topic` of its broker.
    /// Every source under one key must fold alike: the first to be held is the one used.
    pub fn key(&self, kind: &str) -> ResourceKey {
        let mut params = vec![self.topic.clone()];
        params.extend(self.broker.key_params());
        ResourceKey {
            kind: kind.to_string().into(),
            params,
        }
    }
}

/// The value and who watches it, under one lock.
struct Watched<T> {
    value: T,
    watchers: Vec<(u64, Watcher<T>)>,
    next_id: u64,
}

/// A value folded from one topic's messages (see the module). It opens at its initial value
/// when the first node takes hold and closes when the last lets go.
pub struct TopicValue<T> {
    watched: Mutex<Watched<T>>,
    session: Mutex<Option<(SessionLease, Subscription)>>,
    refused: Counter,
}

impl<T: Copy + Send + Sync + 'static> TopicValue<T> {
    /// A hold on the value of `source` under `kind`, opened (on its own share of the session)
    /// if nobody holds it. Never waits for the broker.
    ///
    /// # Errors
    /// [`ResourceError`] if the session cannot be opened or the topic is not one.
    pub async fn hold(
        ctx: &NodeContext,
        kind: &str,
        source: TopicSource<T>,
    ) -> Result<Held<T>, ResourceError> {
        let key = source.key(kind);
        let what = key.to_string();
        let opener = ctx.clone();
        let lease = ctx
            .acquire(
                key,
                Box::new(move || {
                    Box::pin(async move {
                        Self::open(&opener, source)
                            .await
                            .map(|v| v as Arc<dyn Any + Send + Sync>)
                    })
                }),
                Box::new(|shared| {
                    Box::pin(async move {
                        if let Ok(value) = shared.downcast::<Self>() {
                            value.close().await;
                        }
                    })
                }),
            )
            .await?;
        match lease.get::<Self>() {
            Some(value) => Ok(Held {
                lease,
                value,
                watch: None,
            }),
            None => {
                lease.release().await;
                Err(ResourceError(format!("{what} holds something else")))
            }
        }
    }

    async fn open(ctx: &NodeContext, source: TopicSource<T>) -> Result<Arc<Self>, ResourceError> {
        let TopicSource {
            broker,
            topic,
            initial,
            fold,
            refused,
        } = source;
        let session = acquire_session(ctx, &broker).await?;
        let value = Arc::new(Self {
            watched: Mutex::new(Watched {
                value: initial(),
                watchers: Vec::new(),
                next_id: 0,
            }),
            session: Mutex::new(None),
            refused,
        });
        // The handler holds the value weakly: the resource, not its subscription, keeps it
        let weak = Arc::downgrade(&value);
        let handler: MessageHandler = Arc::new(move |message| {
            if let Some(value) = weak.upgrade() {
                value.receive(message, &fold);
            }
        });
        match session.session().subscribe(&topic, handler) {
            Ok(subscription) => {
                *value.session.lock().expect("topic value session") = Some((session, subscription));
                Ok(value)
            }
            Err(e) => {
                session.release().await;
                Err(ResourceError(e.0))
            }
        }
    }

    /// Fold `message` in, and tell every watcher when it set the value.
    fn receive(&self, message: &MqttMessage, fold: &Fold<T>) {
        let mut watched = self.watched.lock().expect("topic value");
        if let Some(value) = fold(watched.value, message) {
            watched.value = value;
            for (_, watcher) in &watched.watchers {
                watcher(value);
            }
        }
    }

    /// Counts the messages that could not be read, since it opened: every holder's, since
    /// they are the same entity.
    pub fn refused(&self) -> &Counter {
        &self.refused
    }

    /// The value now.
    pub fn get(&self) -> T {
        self.watched.lock().expect("topic value").value
    }

    /// Tell `watcher` the value now, then after every message that sets it, until
    /// [`TopicValue::unwatch`]: under one lock, so no message falls between the two.
    fn watch(&self, watcher: Watcher<T>) -> u64 {
        let mut watched = self.watched.lock().expect("topic value");
        watcher(watched.value);
        let id = watched.next_id;
        watched.next_id += 1;
        watched.watchers.push((id, watcher));
        id
    }

    /// Stop telling the watcher `id`; it is never called again once this returns.
    fn unwatch(&self, id: u64) {
        self.watched
            .lock()
            .expect("topic value")
            .watchers
            .retain(|(w, _)| *w != id);
    }

    /// Unsubscribe and give back the session: the last holder's release runs it.
    async fn close(&self) {
        let session = self.session.lock().expect("topic value session").take();
        if let Some((session, subscription)) = session {
            subscription.close();
            session.release().await;
        }
    }
}

/// One node's hold on a [`TopicValue`]. Give it back with [`Held::release`] in `stop`.
pub struct Held<T> {
    lease: Lease,
    value: Arc<TopicValue<T>>,
    watch: Option<u64>,
}

impl<T: Copy + Send + Sync + 'static> Held<T> {
    /// The value it holds.
    pub fn value(&self) -> &Arc<TopicValue<T>> {
        &self.value
    }

    /// Tell `watcher` the value now, then after every message that sets it, until the
    /// release; in place of an earlier watcher.
    pub fn watch(&mut self, watcher: Watcher<T>) {
        let id = self.value.watch(watcher);
        if let Some(earlier) = self.watch.replace(id) {
            self.value.unwatch(earlier);
        }
    }

    /// Stop the watcher and let go; the last holder's release closes the value.
    pub async fn release(self) {
        if let Some(id) = self.watch {
            self.value.unwatch(id);
        }
        drop(self.value);
        self.lease.release().await;
    }
}
