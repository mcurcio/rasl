//! The handlers and listeners of one session, and how they are called: the part of the
//! [`MqttSession`](super::MqttSession) contract every implementation keeps the same way, so
//! the fake and the adapter share it.
//!
//! - A handler is registered on a topic filter; closing the last handler of a filter tells
//!   the session to unsubscribe from it.
//! - A listener is told each connection state at most once, in order: every change bumps a
//!   generation, and a listener skips a generation it has already seen, so its first call
//!   (made by `watch` on the caller's thread) and the session's calls never cross.
//! - A callback that panics is logged (`mqtt_callback_failed`) and goes no further.

use std::collections::BTreeSet;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use super::session::{
    topic_matches, ConnectionListener, MessageHandler, MqttMessage, Subscription,
};

/// Lock, ignoring poison: a panicking callback is caught before it can poison these.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Run a node's callback; one that panics is logged and goes no further.
fn guarded(what: &str, call: impl FnOnce()) {
    if catch_unwind(AssertUnwindSafe(call)).is_err() {
        tracing::error!(event = "mqtt_callback_failed", callback = what);
    }
}

/// One listener, and the newest connection state it has been told.
struct Listener {
    call: ConnectionListener,
    seen: Mutex<u64>,
}

impl Listener {
    /// Tell it `connected`, as of `generation`, unless it has been told that or newer.
    fn tell(&self, generation: u64, connected: bool) {
        let mut seen = lock(&self.seen);
        if generation <= *seen {
            return;
        }
        *seen = generation;
        guarded("listener", || (self.call)(connected));
    }
}

#[derive(Default)]
struct Registry {
    next_id: u64,
    handlers: Vec<(u64, String, MessageHandler)>,
    listeners: Vec<(u64, Arc<Listener>)>,
    /// The connection state's generation (bumped on every change) and value.
    generation: u64,
    connected: bool,
}

/// A session's callbacks and connection state.
pub(crate) struct Callbacks {
    registry: Mutex<Registry>,
}

impl Callbacks {
    /// No callbacks, disconnected.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            registry: Mutex::new(Registry {
                generation: 1,
                ..Registry::default()
            }),
        })
    }

    /// Whether the session is connected now.
    pub fn connected(&self) -> bool {
        lock(&self.registry).connected
    }

    /// Record the connection state and tell every listener, when it changed. Runs on the
    /// session's task.
    pub fn set_connected(&self, connected: bool) {
        let (generation, listeners) = {
            let mut registry = lock(&self.registry);
            if registry.connected == connected {
                return;
            }
            registry.connected = connected;
            registry.generation += 1;
            let listeners: Vec<Arc<Listener>> = registry
                .listeners
                .iter()
                .map(|(_, l)| Arc::clone(l))
                .collect();
            (registry.generation, listeners)
        };
        for listener in listeners {
            listener.tell(generation, connected);
        }
    }

    /// Register `listener` and tell it the state now, on this thread (`watch`).
    pub fn watch(self: &Arc<Self>, listener: ConnectionListener) -> Subscription {
        let listener = Arc::new(Listener {
            call: listener,
            seen: Mutex::new(0),
        });
        let (id, generation, connected) = {
            let mut registry = lock(&self.registry);
            registry.next_id += 1;
            let id = registry.next_id;
            registry.listeners.push((id, Arc::clone(&listener)));
            (id, registry.generation, registry.connected)
        };
        listener.tell(generation, connected);
        let weak: Weak<Self> = Arc::downgrade(self);
        Subscription::new(move || {
            if let Some(callbacks) = weak.upgrade() {
                lock(&callbacks.registry)
                    .listeners
                    .retain(|(other, _)| *other != id);
            }
        })
    }

    /// Register `handler` on `filter`; `on_last_closed` runs with the filter when the last
    /// handler on it is closed (the session unsubscribes then). It runs without this registry's
    /// lock, so another thread may have registered a handler on the filter by then: ask
    /// [`Callbacks::wants`].
    pub fn subscribe(
        self: &Arc<Self>,
        filter: &str,
        handler: MessageHandler,
        on_last_closed: impl FnOnce(String) + Send + 'static,
    ) -> Subscription {
        let id = {
            let mut registry = lock(&self.registry);
            registry.next_id += 1;
            let id = registry.next_id;
            registry.handlers.push((id, filter.to_string(), handler));
            id
        };
        let weak: Weak<Self> = Arc::downgrade(self);
        Subscription::new(move || {
            let Some(callbacks) = weak.upgrade() else {
                return;
            };
            let emptied = {
                let mut registry = lock(&callbacks.registry);
                let Some(index) = registry
                    .handlers
                    .iter()
                    .position(|(other, _, _)| *other == id)
                else {
                    return;
                };
                let (_, filter, _) = registry.handlers.remove(index);
                (!registry.handlers.iter().any(|(_, f, _)| *f == filter)).then_some(filter)
            };
            if let Some(filter) = emptied {
                on_last_closed(filter);
            }
        })
    }

    /// Forget every handler and listener (the session is closing): none is called again
    /// from the session's task, and their closures, which may hold the session, are dropped.
    pub fn clear(&self) {
        let (handlers, listeners) = {
            let mut registry = lock(&self.registry);
            (
                std::mem::take(&mut registry.handlers),
                std::mem::take(&mut registry.listeners),
            )
        };
        drop((handlers, listeners));
    }

    /// Whether `filter` has a handler now.
    pub fn wants(&self, filter: &str) -> bool {
        lock(&self.registry)
            .handlers
            .iter()
            .any(|(_, f, _)| f == filter)
    }

    /// Every filter with a handler now.
    pub fn filters(&self) -> BTreeSet<String> {
        lock(&self.registry)
            .handlers
            .iter()
            .map(|(_, f, _)| f.clone())
            .collect()
    }

    /// Hand `message` to every handler whose filter it matches. Runs on the session's task.
    pub fn dispatch(&self, message: &MqttMessage) {
        let handlers: Vec<(u64, MessageHandler)> = lock(&self.registry)
            .handlers
            .iter()
            .filter(|(_, filter, _)| topic_matches(&message.topic, filter))
            .map(|(id, _, handler)| (*id, Arc::clone(handler)))
            .collect();
        for (id, handler) in handlers {
            // One closed by an earlier handler of this message is not called
            let open = lock(&self.registry)
                .handlers
                .iter()
                .any(|(other, _, _)| *other == id);
            if open {
                guarded("handler", || handler(message));
            }
        }
    }
}
