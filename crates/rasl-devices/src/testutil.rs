//! Loopback sockets standing in for devices, for the tests.

use std::net::{SocketAddr, UdpSocket};
use std::time::Duration;

/// A UDP socket on 127.0.0.1 standing in for a device, with a one-second read timeout.
pub(crate) struct Device {
    pub sock: UdpSocket,
}

impl Device {
    /// A device on an ephemeral port.
    pub fn new() -> Self {
        let sock = UdpSocket::bind("127.0.0.1:0").expect("bind loopback");
        sock.set_read_timeout(Some(Duration::from_secs(1)))
            .expect("timeout");
        Self { sock }
    }

    /// Its address.
    pub fn addr(&self) -> SocketAddr {
        self.sock.local_addr().expect("bound")
    }

    /// The next datagram.
    pub fn recv(&self) -> Vec<u8> {
        let mut buf = vec![0u8; 2048];
        let n = self
            .sock
            .recv(&mut buf)
            .expect("a datagram within a second");
        buf.truncate(n);
        buf
    }

    /// The next datagram and who sent it.
    pub fn recv_from(&self) -> (Vec<u8>, SocketAddr) {
        let mut buf = vec![0u8; 2048];
        let (n, from) = self
            .sock
            .recv_from(&mut buf)
            .expect("a datagram within a second");
        buf.truncate(n);
        (buf, from)
    }

    /// Send a datagram to `to`.
    pub fn send_to(&self, packet: &[u8], to: SocketAddr) {
        self.sock.send_to(packet, to).expect("send");
    }

    /// `n` datagrams.
    pub fn recv_n(&self, n: usize) -> Vec<Vec<u8>> {
        (0..n).map(|_| self.recv()).collect()
    }

    /// The first datagram, waiting for it up to a second (a sending task sends on its own
    /// clock), then every other that arrives within `wait`.
    pub fn arrived(&self, wait: Duration) -> Vec<Vec<u8>> {
        let mut out = vec![self.recv()];
        out.extend(self.drain(wait));
        out
    }

    /// Every datagram that arrives within `wait`.
    pub fn drain(&self, wait: Duration) -> Vec<Vec<u8>> {
        std::thread::sleep(wait);
        self.sock.set_nonblocking(true).expect("nonblocking");
        let mut out = Vec::new();
        let mut buf = vec![0u8; 2048];
        while let Ok(n) = self.sock.recv(&mut buf) {
            out.push(buf[..n].to_vec());
        }
        self.sock.set_nonblocking(false).expect("blocking");
        out
    }
}

/// A node context whose background tasks run on the test's tokio runtime (until it shuts
/// down; the runtime would cancel them at stop). Use a multi-threaded test runtime when the
/// test waits on a blocking socket while a task sends.
pub(crate) fn io_context(node_id: &str) -> rasl_graph::NodeContext {
    rasl_graph::NodeContext::new(
        node_id,
        std::sync::Arc::new(rasl_graph::testing::UnsharedResources::default()),
        rasl_graph::Wiring::default(),
        |task| {
            tokio::spawn(task);
        },
        |_| None,
    )
}

/// The counters a node reported to the context [`counting`] gave it.
#[derive(Clone, Default)]
pub(crate) struct Counts(
    std::sync::Arc<std::sync::Mutex<Vec<(rasl_graph::NodeCount, rasl_graph::Counter)>>>,
);

impl Counts {
    /// `count` now. Panics if the node never reported it.
    pub fn get(&self, count: rasl_graph::NodeCount) -> u64 {
        let reported = self.0.lock().unwrap();
        let (_, counter) = reported
            .iter()
            .rfind(|(kind, _)| *kind == count)
            .unwrap_or_else(|| panic!("{count:?} is not reported"));
        counter.get()
    }
}

/// `ctx`, and what the node started with it counts.
pub(crate) fn counting(ctx: rasl_graph::NodeContext) -> (rasl_graph::NodeContext, Counts) {
    let counts = Counts::default();
    let reported = counts.clone();
    let ctx = ctx.with_report(move |kind, counter| {
        reported.0.lock().unwrap().push((kind, counter));
    });
    (ctx, counts)
}

/// A UDP port on 127.0.0.1 that nothing listens on.
pub(crate) fn closed_port() -> u16 {
    let sock = UdpSocket::bind("127.0.0.1:0").expect("bind");
    sock.local_addr().expect("bound").port()
}

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rasl_graph::node::context::{CloseFn, OpenFn, SharedResource};
use rasl_graph::{EndOfTick, ResourceError, ResourceKey, Resources, TickContext};

struct Entry {
    value: SharedResource,
    holds: usize,
    close: Option<CloseFn>,
    hooks: Vec<Arc<dyn EndOfTick>>,
}

/// A sharing resource registry for tests, standing in for the runtime's (S7): equal keys
/// share one resource, the last release closes it, and closes can be deferred across a
/// reload's swap.
#[derive(Default)]
pub(crate) struct Registry {
    entries: Mutex<HashMap<ResourceKey, Entry>>,
    /// Keys opened, in order, for end-of-tick hooks.
    order: Mutex<Vec<ResourceKey>>,
    deferring: Mutex<bool>,
    /// Hooks registered by an opener before its key is open.
    opening_hooks: Mutex<HashMap<ResourceKey, Arc<dyn EndOfTick>>>,
}

impl Registry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn as_resources(self: &Arc<Self>) -> Arc<dyn Resources> {
        Arc::clone(self) as Arc<dyn Resources>
    }

    /// Whether `key` is open.
    pub fn is_open(&self, key: &ResourceKey) -> bool {
        self.entries.lock().unwrap().contains_key(key)
    }

    /// How many resources are open.
    pub fn open_count(&self) -> usize {
        self.entries.lock().unwrap().len()
    }

    /// Call every open resource's end-of-tick hooks, in open order.
    pub fn end_tick(&self, tick: &TickContext) {
        let hooks: Vec<Arc<dyn EndOfTick>> = {
            let entries = self.entries.lock().unwrap();
            let order = self.order.lock().unwrap();
            order
                .iter()
                .filter_map(|k| entries.get(k))
                .flat_map(|e| e.hooks.iter().cloned())
                .collect()
        };
        for hook in hooks {
            hook.end_tick(tick).expect("end of tick");
        }
    }

    /// Defer closes until [`Registry::end_deferring`] (a reload's swap).
    pub fn begin_deferring(&self) {
        *self.deferring.lock().unwrap() = true;
    }

    /// Close what was released to no holder while deferring.
    pub async fn end_deferring(&self) {
        *self.deferring.lock().unwrap() = false;
        let idle: Vec<ResourceKey> = self
            .entries
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, e)| e.holds == 0)
            .map(|(k, _)| k.clone())
            .collect();
        for key in idle {
            self.close_key(&key).await;
        }
    }

    async fn close_key(&self, key: &ResourceKey) {
        let entry = self.entries.lock().unwrap().remove(key);
        self.order.lock().unwrap().retain(|k| k != key);
        if let Some(mut entry) = entry {
            if let Some(close) = entry.close.take() {
                close(entry.value).await;
            }
        }
    }

    /// Release every hold of every resource.
    pub async fn close_all(&self) {
        let keys: Vec<ResourceKey> = self.order.lock().unwrap().iter().rev().cloned().collect();
        for key in keys {
            self.close_key(&key).await;
        }
    }
}

#[async_trait::async_trait]
impl Resources for Registry {
    async fn acquire(
        &self,
        key: ResourceKey,
        open: OpenFn,
        close: CloseFn,
    ) -> Result<SharedResource, ResourceError> {
        if let Some(entry) = self.entries.lock().unwrap().get_mut(&key) {
            entry.holds += 1;
            return Ok(Arc::clone(&entry.value));
        }
        let value = open().await?;
        self.entries.lock().unwrap().insert(
            key.clone(),
            Entry {
                value: Arc::clone(&value),
                holds: 1,
                close: Some(close),
                hooks: self
                    .opening_hooks
                    .lock()
                    .unwrap()
                    .remove(&key)
                    .into_iter()
                    .collect(),
            },
        );
        self.order.lock().unwrap().push(key);
        Ok(value)
    }

    async fn release(&self, key: &ResourceKey) {
        let close = {
            let mut entries = self.entries.lock().unwrap();
            let Some(entry) = entries.get_mut(key) else {
                return;
            };
            entry.holds = entry.holds.saturating_sub(1);
            entry.holds == 0 && !*self.deferring.lock().unwrap()
        };
        if close {
            self.close_key(key).await;
        }
    }

    fn on_end_tick(&self, key: &ResourceKey, hook: Arc<dyn EndOfTick>) {
        // As the runtime: one hook per key, the first registered
        match self.entries.lock().unwrap().get_mut(key) {
            Some(entry) if entry.hooks.is_empty() => entry.hooks.push(hook),
            Some(_) => {}
            None => {
                self.opening_hooks
                    .lock()
                    .unwrap()
                    .entry(key.clone())
                    .or_insert(hook);
            }
        }
    }
}

/// A tick for tests.
pub(crate) const TICK: TickContext = TickContext::new(0, 0.0, 0.0, 0.0);

/// A runtime's push slots for tests: every push and batch, by port name.
#[derive(Default)]
pub(crate) struct Pushes {
    ports: Mutex<Vec<String>>,
    /// Each push or batch, in order: (port, frame) pairs.
    batches: Mutex<Vec<Vec<(String, rasl_signal::Frame)>>>,
}

impl Pushes {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// A pusher writing to `port`.
    pub fn pusher(self: &Arc<Self>, port: &str) -> rasl_graph::Pusher {
        let mut ports = self.ports.lock().unwrap();
        let slot = match ports.iter().position(|p| p == port) {
            Some(slot) => slot,
            None => {
                ports.push(port.to_string());
                ports.len() - 1
            }
        };
        rasl_graph::Pusher::new(Arc::clone(self) as Arc<dyn rasl_graph::PushSink>, slot)
    }

    /// Every push and batch so far.
    pub fn batches(&self) -> Vec<Vec<(String, rasl_signal::Frame)>> {
        self.batches.lock().unwrap().clone()
    }

    /// Every frame pushed so far, in order.
    pub fn frames(&self) -> Vec<(String, rasl_signal::Frame)> {
        self.batches().into_iter().flatten().collect()
    }

    fn named(&self, frames: Vec<(usize, rasl_signal::Frame)>) -> Vec<(String, rasl_signal::Frame)> {
        let ports = self.ports.lock().unwrap();
        frames
            .into_iter()
            .map(|(slot, f)| (ports[slot].clone(), f))
            .collect()
    }
}

impl rasl_graph::PushSink for Pushes {
    fn push(&self, slot: usize, frame: rasl_signal::Frame) {
        let batch = self.named(vec![(slot, frame)]);
        self.batches.lock().unwrap().push(batch);
    }
    fn push_all(
        &self,
        frames: Vec<(usize, rasl_signal::Frame)>,
    ) -> Result<(), Vec<(usize, rasl_signal::Frame)>> {
        let batch = self.named(frames);
        self.batches.lock().unwrap().push(batch);
        Ok(())
    }
}
