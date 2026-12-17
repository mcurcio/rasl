//! The sACN transports `SacnUniverse` nodes share through [`Resources`]. A port of
//! `rasl/devices/sacn/transport.py`.
//!
//! - [`CID_KIND`]: the runtime's CID, one per runtime, kept across live reloads. Senders
//!   put it in their packets; receivers drop packets that carry it, so a node never hears
//!   its own output (owner, 2026-11-20, D9).
//! - [`SacnReceiver`]: one UDP socket per (bind address, port), shared by every universe
//!   received on it. A background task decodes each datagram and arbitrates it under the
//!   receiver's lock, queueing the updates it yields. Subscribers are called with the
//!   queued updates at the end of the tick ([`EndOfTick`]), on the runtime's task, so
//!   everything received in a tick, a synchronization release whole, is pushed together
//!   and published at the start of the next tick. Data naming a synchronization universe
//!   is held until that source's synchronization packet.
//! - [`SacnSender`]: one non-blocking UDP socket per (bind address, send port). A node
//!   sends its universe's packet in its own pull; at the end of the tick
//!   ([`EndOfTick`]) the sender sends one synchronization packet per synchronization
//!   universe that sent data in it (owner, 2026-11-21).
//! - [`SacnOutput`]: one universe and destination on a sender: its sequence numbers, and
//!   the three stream-terminated packets sent when the last node sending it is gone.
//!
//! Python runs the receive loop on the `sacn` library's thread and hands each packet's
//! updates to the event loop with `call_soon_threadsafe`, so subscribers run on the loop,
//! between ticks. Here a mutex guards the receive state, and the end-of-tick delivery
//! keeps subscribers on the runtime's task.

use std::any::Any;
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use rasl_graph::{EndOfTick, Lease, NodeContext, ResourceError, ResourceKey, TickContext};
use rasl_signal::RollingCounter;
use rasl_units::py_repr_str;

use super::protocol::{self, Cid, DataFrame, SourceInfo, SyncFrame, Verdict};
use rasl_signal::monotonic;

/// The resource kind of the runtime's CID.
pub const CID_KIND: &str = "sacn.cid";

/// The key of the runtime's CID.
pub fn cid_key() -> ResourceKey {
    ResourceKey {
        kind: CID_KIND.into(),
        params: Vec::new(),
    }
}

/// The key of the receiver on (`bind_address`, `port`).
pub fn receiver_key(bind_address: &str, port: u16) -> ResourceKey {
    ResourceKey {
        kind: "sacn.receiver".into(),
        params: vec![bind_address.into(), port.to_string()],
    }
}

/// The key of the sender on (`bind_address`, `send_port`).
pub fn sender_key(bind_address: &str, send_port: u16) -> ResourceKey {
    ResourceKey {
        kind: "sacn.sender".into(),
        params: vec![bind_address.into(), send_port.to_string()],
    }
}

/// The key of `universe` sent to `destination` (`None`: its multicast group).
pub fn output_key(
    bind_address: &str,
    send_port: u16,
    universe: u16,
    destination: Option<&str>,
) -> ResourceKey {
    ResourceKey {
        kind: "sacn.output".into(),
        params: vec![
            bind_address.into(),
            send_port.to_string(),
            universe.to_string(),
            destination.unwrap_or("None").into(),
        ],
    }
}

fn resource_error(e: impl std::fmt::Display) -> ResourceError {
    ResourceError(e.to_string())
}
static FIXED_CID: Mutex<Option<Cid>> = Mutex::new(None);

/// Make every CID opened from now on `cid`, or a random UUID4 again with `None`. For
/// parity traces, which fix it as Python's tracer patches `uuid.uuid4`
/// (`v2/parity/run-rules.json`, `sacn_cid`); process-wide.
pub fn fix_cid(cid: Option<Cid>) {
    *FIXED_CID.lock().expect("lock") = cid;
}

/// A hold on the runtime's CID, made (a version 4 UUID) by its first holder. A node that
/// sends or receives holds it while it holds its sender or receiver, so it outlives them
/// and a live reload keeps it.
///
/// # Errors
/// If the system has no randomness.
pub async fn acquire_cid(ctx: &NodeContext) -> Result<(Lease, Cid), ResourceError> {
    let (lease, cid) = acquire_typed(
        ctx,
        cid_key(),
        || async {
            if let Some(cid) = *FIXED_CID.lock().expect("lock") {
                return Ok(Arc::new(cid));
            }
            let mut cid = [0u8; 16];
            getrandom::fill(&mut cid).map_err(resource_error)?;
            // A version 4, variant 1 UUID, as Python's uuid4().bytes
            cid[6] = (cid[6] & 0x0F) | 0x40;
            cid[8] = (cid[8] & 0x3F) | 0x80;
            Ok(Arc::new(cid))
        },
        |_| async {},
    )
    .await?;
    Ok((lease, *cid))
}

/// A shared resource and the holds a node keeps for it (the CID first): what
/// [`open_receiver`] and [`open_output`] give. [`Held::release`] gives them back, last
/// acquired first.
pub struct Held<T> {
    value: Arc<T>,
    leases: Vec<Lease>,
}

impl<T> Held<T> {
    /// The resource.
    pub fn get(&self) -> &Arc<T> {
        &self.value
    }

    /// Give back every hold, last acquired first: an output closes (sending its
    /// stream-terminated packets) before its sender, and the CID last.
    pub async fn release(mut self) {
        while let Some(lease) = self.leases.pop() {
            lease.release().await;
        }
    }
}

async fn release_all(mut leases: Vec<Lease>) {
    while let Some(lease) = leases.pop() {
        lease.release().await;
    }
}

/// The receiver on (`bind_address`, `port`) with the runtime's CID, as a node holds them.
///
/// # Errors
/// If the socket cannot be bound; nothing stays held.
pub async fn open_receiver(
    ctx: &NodeContext,
    bind_address: &str,
    port: u16,
) -> Result<Held<SacnReceiver>, ResourceError> {
    let (cid_lease, cid) = acquire_cid(ctx).await?;
    match SacnReceiver::acquire(ctx, bind_address, port, cid).await {
        Ok((lease, value)) => Ok(Held {
            value,
            leases: vec![cid_lease, lease],
        }),
        Err(e) => {
            cid_lease.release().await;
            Err(e)
        }
    }
}

/// `universe` sent to `destination` from (`bind_address`, `send_port`), with its sender and
/// the runtime's CID, as a node holds them.
///
/// # Errors
/// If the sender's socket cannot be bound or the destination does not resolve; nothing
/// stays held.
pub async fn open_output(
    ctx: &NodeContext,
    bind_address: &str,
    send_port: u16,
    universe: u16,
    destination: Option<&str>,
) -> Result<Held<SacnOutput>, ResourceError> {
    let (cid_lease, cid) = acquire_cid(ctx).await?;
    let mut leases = vec![cid_lease];
    let sender = match SacnSender::acquire(ctx, bind_address, send_port, cid).await {
        Ok((lease, sender)) => {
            leases.push(lease);
            sender
        }
        Err(e) => {
            release_all(leases).await;
            return Err(e);
        }
    };
    match SacnOutput::acquire(ctx, &sender, bind_address, send_port, universe, destination).await {
        Ok((lease, value)) => {
            leases.push(lease);
            Ok(Held { value, leases })
        }
        Err(e) => {
            release_all(leases).await;
            Err(e)
        }
    }
}

/// A hold on a resource of type `T` under `key`, opened with `open` and closed with `close`.
async fn acquire_typed<T, O, OF, C, CF>(
    ctx: &NodeContext,
    key: ResourceKey,
    open: O,
    close: C,
) -> Result<(Lease, Arc<T>), ResourceError>
where
    T: Send + Sync + 'static,
    O: FnOnce() -> OF + Send + 'static,
    OF: std::future::Future<Output = Result<Arc<T>, ResourceError>> + Send + 'static,
    C: FnOnce(Arc<T>) -> CF + Send + 'static,
    CF: std::future::Future<Output = ()> + Send + 'static,
{
    let what = key.to_string();
    let open: rasl_graph::node::context::OpenFn = Box::new(move || {
        Box::pin(async move { open().await.map(|r| r as Arc<dyn Any + Send + Sync>) })
    });
    let close: rasl_graph::node::context::CloseFn = Box::new(move |shared| {
        Box::pin(async move {
            if let Ok(typed) = shared.downcast::<T>() {
                close(typed).await;
            }
        })
    });
    let lease = ctx.acquire(key, open, close).await?;
    match lease.get::<T>() {
        Some(typed) => Ok((lease, typed)),
        None => {
            lease.release().await;
            Err(ResourceError(format!("{what} holds something else")))
        }
    }
}

// ---- receiving --------------------------------------------------------------------------

/// What a subscriber of one universe is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UniverseUpdate {
    /// The universe.
    pub universe: u16,
    /// The winning source's slots (start code 0x00, unpadded), or `None` for a termination.
    pub slots: Option<Vec<u8>>,
    /// The winning source ended its stream and no other source is live.
    pub terminated: bool,
    /// The universe's packet counter after this update: it advances once per accepted
    /// data packet, identical data included, and not on termination.
    pub counter: RollingCounter,
    /// The source the update came from.
    pub source: SourceInfo,
    /// The packet's sequence number.
    pub sequence: u8,
}

/// Called with each update of a subscribed universe.
pub type UpdateCallback = Arc<dyn Fn(&UniverseUpdate) + Send + Sync>;

/// Joins and leaves multicast groups on a receiver's socket (a seam for tests).
pub trait Membership: Send + Sync {
    /// Join `group`.
    ///
    /// # Errors
    /// If the interface cannot join it.
    fn join(&self, group: Ipv4Addr) -> io::Result<()>;
    /// Leave `group`.
    ///
    /// # Errors
    /// If the socket is not a member.
    fn leave(&self, group: Ipv4Addr) -> io::Result<()>;
}

struct SocketMembership {
    socket: Arc<tokio::net::UdpSocket>,
    interface: Ipv4Addr,
}

impl Membership for SocketMembership {
    fn join(&self, group: Ipv4Addr) -> io::Result<()> {
        self.socket.join_multicast_v4(group, self.interface)
    }
    fn leave(&self, group: Ipv4Addr) -> io::Result<()> {
        self.socket.leave_multicast_v4(group, self.interface)
    }
}

/// One subscriber's interest in one universe of a receiver. Close it with
/// [`SacnReceiver::unsubscribe`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Subscription {
    /// The universe.
    pub universe: u16,
    id: u64,
}

#[derive(Default)]
struct ReceiverState {
    open: bool,
    next_id: u64,
    subscribers: HashMap<u16, Vec<(u64, UpdateCallback)>>,
    arbiters: HashMap<u16, protocol::UniverseArbiter>,
    counters: HashMap<u16, RollingCounter>,
    joined: BTreeSet<u16>,
    sync_joined: BTreeSet<u16>,
    sync_join_failed: BTreeSet<u16>,
    last_sync: HashMap<(Cid, u16), f64>,
    sync_sequences: HashMap<u16, protocol::SequenceTracker>,
    /// Held updates per (source, sync universe), newest per universe, in first-held order.
    held: Vec<((Cid, u16), Vec<UniverseUpdate>)>,
    /// Updates received since the last delivery, in arrival order.
    pending: Vec<UniverseUpdate>,
    /// Universes whose last subscriber left; dropped at the end of the tick.
    idle: BTreeSet<u16>,
}

/// A decoded packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Packet {
    /// A data packet.
    Data(DataFrame),
    /// A synchronization packet.
    Sync(SyncFrame),
}

impl Packet {
    /// Decode a datagram: a data packet, a synchronization packet, or `None`.
    pub fn decode(raw: &[u8]) -> Option<Packet> {
        protocol::decode(raw)
            .map(Packet::Data)
            .or_else(|| protocol::decode_sync(raw).map(Packet::Sync))
    }

    fn cid(&self) -> &Cid {
        match self {
            Packet::Data(f) => &f.cid,
            Packet::Sync(f) => &f.cid,
        }
    }
}

/// The address a receive socket binds for `bind_address`. On Linux a socket bound to a
/// unicast address gets no multicast, so it binds the wildcard and `bind_address` only
/// names the interface groups are joined on, as the `sacn` library Python uses does.
fn socket_ip(bind_address: Ipv4Addr) -> Ipv4Addr {
    if cfg!(target_os = "linux") {
        Ipv4Addr::UNSPECIFIED
    } else {
        bind_address
    }
}

/// One UDP socket on (bind address, port), shared by the universes received on it.
///
/// Synchronization (E1.31 6.6, 11; owner, 2026-11-21): accepted data naming a
/// synchronization universe is held, newest per universe, while that source has sent a
/// synchronization packet for it within the last 2.5 s; its next synchronization packet
/// releases everything held for it at once. Without a recent one, data is delivered at
/// once. The counter advances when data is accepted. The receiver joins a
/// synchronization universe's group the first time data names it, and leaves at close.
///
/// A universe whose last subscriber leaves keeps its group, arbitration and counter until
/// the end of the tick, so a live reload that restarts its node keeps them.
pub struct SacnReceiver {
    bind_address: String,
    local_addr: Option<SocketAddr>,
    cid: Cid,
    membership: Mutex<Box<dyn Membership>>,
    state: Mutex<ReceiverState>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl std::fmt::Debug for SacnReceiver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SacnReceiver")
            .field("bind_address", &self.bind_address)
            .field("local_addr", &self.local_addr)
            .finish()
    }
}

impl SacnReceiver {
    /// A receiver with no socket, fed by [`SacnReceiver::on_packet`] (tests, and the
    /// socket's task).
    pub fn detached(bind_address: &str, cid: Cid, membership: Box<dyn Membership>) -> Self {
        Self {
            bind_address: bind_address.into(),
            local_addr: None,
            cid,
            membership: Mutex::new(membership),
            state: Mutex::new(ReceiverState {
                open: true,
                ..ReceiverState::default()
            }),
            task: Mutex::new(None),
        }
    }

    /// A hold on the receiver on (`bind_address`, `port`), opened if needed with the
    /// runtime's `cid`, its end-of-tick hook registered. Release the lease in `stop`.
    ///
    /// # Errors
    /// If the socket cannot be bound.
    pub async fn acquire(
        ctx: &NodeContext,
        bind_address: &str,
        port: u16,
        cid: Cid,
    ) -> Result<(Lease, Arc<SacnReceiver>), ResourceError> {
        let bind = bind_address.to_string();
        let (lease, receiver) = acquire_typed(
            ctx,
            receiver_key(bind_address, port),
            move || async move { Self::open(&bind, port, cid).await.map_err(resource_error) },
            |receiver: Arc<SacnReceiver>| async move { receiver.close() },
        )
        .await?;
        lease.on_end_tick(Arc::clone(&receiver) as Arc<dyn EndOfTick>);
        Ok((lease, receiver))
    }

    async fn open(bind_address: &str, port: u16, cid: Cid) -> io::Result<Arc<SacnReceiver>> {
        let ip: Ipv4Addr = bind_address.parse().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("bind address {bind_address:?} is not IPv4"),
            )
        })?;
        let sock = socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::DGRAM,
            Some(socket2::Protocol::UDP),
        )?;
        sock.set_reuse_address(true)?;
        sock.set_nonblocking(true)?;
        sock.bind(&SocketAddr::from((socket_ip(ip), port)).into())?;
        let socket = Arc::new(tokio::net::UdpSocket::from_std(sock.into())?);
        let local_addr = socket.local_addr().ok();
        let receiver = Arc::new(SacnReceiver {
            bind_address: bind_address.into(),
            local_addr,
            cid,
            membership: Mutex::new(Box::new(SocketMembership {
                socket: Arc::clone(&socket),
                interface: ip,
            })),
            state: Mutex::new(ReceiverState {
                open: true,
                ..ReceiverState::default()
            }),
            task: Mutex::new(None),
        });
        let weak = Arc::downgrade(&receiver);
        let task = tokio::spawn(receive_loop(socket, weak));
        *receiver.task.lock().expect("lock") = Some(task);
        tracing::info!(event = "sacn_receiver_started", bind_address, port);
        Ok(receiver)
    }

    /// The local address the socket is bound to (`None` for a detached receiver).
    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.local_addr
    }

    /// The runtime's CID; packets carrying it are dropped.
    pub fn cid(&self) -> Cid {
        self.cid
    }

    /// Replace how groups are joined and left (tests).
    pub fn set_membership(&self, membership: Box<dyn Membership>) {
        *self.membership.lock().expect("lock") = membership;
    }

    /// Whether the receive task is running.
    pub fn is_receiving(&self) -> bool {
        self.task
            .lock()
            .expect("lock")
            .as_ref()
            .is_some_and(|t| !t.is_finished())
    }

    /// Leave every group, stop the receive task and close the socket. Closing twice does nothing.
    pub fn close(&self) {
        if let Some(task) = self.task.lock().expect("lock").take() {
            task.abort();
        }
        let mut state = self.state.lock().expect("lock");
        if !state.open {
            return;
        }
        state.open = false;
        let membership = self.membership.lock().expect("lock");
        for universe in state.joined.union(&state.sync_joined) {
            if let Ok(group) = protocol::multicast_group(*universe) {
                let _ = membership.leave(group);
            }
        }
        state.joined.clear();
        state.sync_joined.clear();
        state.subscribers.clear();
        state.pending.clear();
    }

    /// Receive `universe`: `callback` is called with each update. The first subscriber of
    /// a universe joins its group (owner, D8); a failed join logs a warning and the
    /// universe is received by unicast only (owner, Q14). Universe 0 has no group.
    pub fn subscribe(&self, universe: u16, callback: UpdateCallback) -> Subscription {
        let mut state = self.state.lock().expect("lock");
        let id = state.next_id;
        state.next_id += 1;
        state
            .subscribers
            .entry(universe)
            .or_default()
            .push((id, callback));
        state.idle.remove(&universe);
        if let std::collections::hash_map::Entry::Vacant(e) = state.arbiters.entry(universe) {
            e.insert(protocol::UniverseArbiter::new());
            state.counters.entry(universe).or_default();
            self.join(&mut state, universe);
        }
        Subscription { universe, id }
    }

    fn join(&self, state: &mut ReceiverState, universe: u16) {
        if universe == 0 || !state.open || state.sync_joined.contains(&universe) {
            if state.sync_joined.contains(&universe) {
                state.joined.insert(universe);
            }
            return;
        }
        let group = protocol::multicast_group(universe).expect("1..63999");
        if let Err(e) = self.membership.lock().expect("lock").join(group) {
            tracing::warn!(event = "sacn_multicast_join_failed", universe, bind_address = %self.bind_address,
                error = %e, note = "receiving this universe by unicast only");
            return;
        }
        state.joined.insert(universe);
    }

    /// Stop a subscription's updates. Closing twice does nothing. A universe left with no
    /// subscriber keeps its group and arbitration until the end of the tick.
    pub fn unsubscribe(&self, subscription: Subscription) {
        let mut state = self.state.lock().expect("lock");
        let Some(subscribers) = state.subscribers.get_mut(&subscription.universe) else {
            return;
        };
        let before = subscribers.len();
        subscribers.retain(|(id, _)| *id != subscription.id);
        if subscribers.len() == before || !subscribers.is_empty() {
            return;
        }
        state.subscribers.remove(&subscription.universe);
        state.idle.insert(subscription.universe);
    }

    fn drop_universe(&self, state: &mut ReceiverState, universe: u16) {
        state.arbiters.remove(&universe);
        if state.joined.contains(&universe) && !state.sync_joined.contains(&universe) && state.open
        {
            if let Ok(group) = protocol::multicast_group(universe) {
                let _ = self.membership.lock().expect("lock").leave(group);
            }
        }
        state.joined.remove(&universe);
        for (_, held) in &mut state.held {
            held.retain(|u| u.universe != universe);
        }
    }

    /// Whether the receiver is a member of `universe`'s group for its data.
    pub fn joined(&self, universe: u16) -> bool {
        self.state.lock().expect("lock").joined.contains(&universe)
    }

    /// Whether `universe` has an arbiter (subscribed, or idle within the tick).
    pub fn arbitrating(&self, universe: u16) -> bool {
        self.state
            .lock()
            .expect("lock")
            .arbiters
            .contains_key(&universe)
    }

    /// Handle one decoded packet received at `now` (monotonic seconds): arbitrate it and
    /// queue the updates it yields for the next [`SacnReceiver::deliver`].
    pub fn on_packet(&self, packet: Packet, now: f64) {
        let mut state = self.state.lock().expect("lock");
        if !state.open || packet.cid() == &self.cid {
            return;
        }
        let mut out = Vec::new();
        match packet {
            Packet::Sync(frame) => Self::on_sync(&mut state, &frame, now, &mut out),
            Packet::Data(frame) => self.on_data(&mut state, &frame, now, &mut out),
        }
        state.pending.extend(out);
    }

    /// Call the subscribers with every queued update, in arrival order, after the
    /// receiver's lock is released. An update goes to the universe's subscribers at the
    /// time of delivery, so a node that unsubscribed gets nothing more. The end-of-tick
    /// hook calls it; tests call it directly.
    pub fn deliver(&self) {
        let deliveries: Vec<(UpdateCallback, UniverseUpdate)> = {
            let mut state = self.state.lock().expect("lock");
            let pending = std::mem::take(&mut state.pending);
            pending
                .into_iter()
                .flat_map(|update| {
                    let subs: Vec<UpdateCallback> = state
                        .subscribers
                        .get(&update.universe)
                        .map(|s| s.iter().map(|(_, cb)| Arc::clone(cb)).collect())
                        .unwrap_or_default();
                    subs.into_iter().map(move |cb| (cb, update.clone()))
                })
                .collect()
        };
        for (callback, update) in deliveries {
            callback(&update);
        }
    }

    /// The number of updates queued for the next delivery.
    pub fn pending(&self) -> usize {
        self.state.lock().expect("lock").pending.len()
    }

    fn on_data(
        &self,
        state: &mut ReceiverState,
        frame: &DataFrame,
        now: f64,
        out: &mut Vec<UniverseUpdate>,
    ) {
        let Some(arbiter) = state.arbiters.get_mut(&frame.universe) else {
            return;
        };
        let verdict = arbiter.accept(frame, now);
        if verdict == Verdict::Ignored {
            return;
        }
        let counter = state.counters.entry(frame.universe).or_default();
        if verdict == Verdict::Data {
            *counter = counter.advanced(1);
        }
        let update = UniverseUpdate {
            universe: frame.universe,
            slots: (verdict == Verdict::Data).then(|| frame.slots.clone()),
            terminated: verdict == Verdict::Terminated,
            counter: *counter,
            source: SourceInfo {
                cid: frame.cid,
                name: frame.source_name.clone(),
                priority: frame.priority,
            },
            sequence: frame.sequence,
        };
        if verdict == Verdict::Terminated {
            for (_, held) in &mut state.held {
                held.retain(|u| u.universe != frame.universe);
            }
        } else if frame.sync_address != 0 {
            let key = (frame.cid, frame.sync_address);
            self.join_sync(state, frame.sync_address);
            if state
                .last_sync
                .get(&key)
                .is_some_and(|&last| now - last <= protocol::LOSS_TIMEOUT_S)
            {
                let held = match state.held.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, held)) => held,
                    None => {
                        state.held.push((key, Vec::new()));
                        &mut state.held.last_mut().expect("pushed").1
                    }
                };
                match held.iter_mut().find(|u| u.universe == update.universe) {
                    Some(slot) => *slot = update,
                    None => held.push(update),
                }
                return;
            }
            // Synchronization stopped: what was held goes out now, then data as it comes
            if let Some(i) = state.held.iter().position(|(k, _)| *k == key) {
                let (_, held) = state.held.remove(i);
                out.extend(held.into_iter().filter(|u| u.universe != frame.universe));
            }
        }
        out.push(update);
    }

    fn on_sync(
        state: &mut ReceiverState,
        frame: &SyncFrame,
        now: f64,
        out: &mut Vec<UniverseUpdate>,
    ) {
        let tracker = state.sync_sequences.entry(frame.sync_universe).or_default();
        if !tracker.accept(&frame.cid, frame.sequence) {
            return;
        }
        let key = (frame.cid, frame.sync_universe);
        state.last_sync.insert(key, now);
        if let Some(i) = state.held.iter().position(|(k, _)| *k == key) {
            out.extend(state.held.remove(i).1);
        }
    }

    fn join_sync(&self, state: &mut ReceiverState, sync_universe: u16) {
        if state.sync_joined.contains(&sync_universe)
            || state.sync_join_failed.contains(&sync_universe)
            || !state.open
        {
            return;
        }
        if state.joined.contains(&sync_universe) {
            state.sync_joined.insert(sync_universe);
            return;
        }
        let Ok(group) = protocol::multicast_group(sync_universe) else {
            return;
        };
        if let Err(e) = self.membership.lock().expect("lock").join(group) {
            // Not retried for every packet; a data subscription to it still tries
            state.sync_join_failed.insert(sync_universe);
            tracing::warn!(event = "sacn_multicast_join_failed", universe = sync_universe,
                bind_address = %self.bind_address, error = %e,
                note = "synchronization packets for it arrive by unicast only");
            return;
        }
        state.sync_joined.insert(sync_universe);
    }
}

impl EndOfTick for SacnReceiver {
    /// Deliver the updates received in the tick, then leave the groups of universes
    /// nobody subscribed to again since the last tick, and forget their arbitration.
    fn end_tick(&self, _tick: &TickContext) -> Result<(), ResourceError> {
        self.deliver();
        let mut state = self.state.lock().expect("lock");
        let idle: Vec<u16> = std::mem::take(&mut state.idle).into_iter().collect();
        for universe in idle {
            self.drop_universe(&mut state, universe);
        }
        Ok(())
    }
}

/// Receive datagrams until the receiver is gone or the task is aborted. A datagram that
/// is not sACN is dropped; a receive error is logged and the loop goes on.
async fn receive_loop(socket: Arc<tokio::net::UdpSocket>, receiver: Weak<SacnReceiver>) {
    let mut buf = vec![0u8; 2048];
    loop {
        match socket.recv_from(&mut buf).await {
            Ok((n, _)) => {
                let Some(packet) = Packet::decode(&buf[..n]) else {
                    continue;
                };
                let Some(receiver) = receiver.upgrade() else {
                    return;
                };
                receiver.on_packet(packet, monotonic());
            }
            Err(e) => {
                tracing::debug!(event = "sacn_receive_error", error = %e);
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }
    }
}

// ---- sending ----------------------------------------------------------------------------

/// Sends datagrams for a sender (a seam for tests).
pub trait SendSocket: Send + Sync {
    /// Send `packet` to `addr` without blocking.
    ///
    /// # Errors
    /// `WouldBlock` when the buffer is full, or any other send error.
    fn send_to(&self, packet: &[u8], addr: SocketAddr) -> io::Result<usize>;
    /// Set the time to live of multicast packets.
    ///
    /// # Errors
    /// If the socket refuses it.
    fn set_multicast_ttl(&self, ttl: u32) -> io::Result<()>;
}

impl SendSocket for std::net::UdpSocket {
    fn send_to(&self, packet: &[u8], addr: SocketAddr) -> io::Result<usize> {
        std::net::UdpSocket::send_to(self, packet, addr)
    }
    fn set_multicast_ttl(&self, ttl: u32) -> io::Result<()> {
        self.set_multicast_ttl_v4(ttl)
    }
}

/// An error sending a packet.
#[derive(Debug, thiserror::Error)]
pub enum SendError {
    /// The socket refused it (other than a full buffer).
    #[error("{0}")]
    Io(#[from] io::Error),
    /// An argument was out of range.
    #[error("{0}")]
    Protocol(#[from] protocol::ProtocolError),
}

#[derive(Default)]
struct SenderState {
    ttl: Option<u32>,
    /// Synchronization packets asked for this tick: (sync universe, destination) and the
    /// highest TTL asked, in first-asked order.
    pending_sync: Vec<((u16, Option<IpAddr>), u32)>,
    sync_sequence: HashMap<u16, u8>,
}

/// One non-blocking UDP socket that sends sACN under the runtime's CID.
pub struct SacnSender {
    cid: Cid,
    socket: Mutex<Option<Box<dyn SendSocket>>>,
    state: Mutex<SenderState>,
    dropped: AtomicU64,
}

impl std::fmt::Debug for SacnSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SacnSender")
            .field("dropped", &self.dropped())
            .finish()
    }
}

impl SacnSender {
    /// A sender over `socket` (tests give a fake).
    pub fn with_socket(cid: Cid, socket: Box<dyn SendSocket>) -> Self {
        Self {
            cid,
            socket: Mutex::new(Some(socket)),
            state: Mutex::default(),
            dropped: AtomicU64::new(0),
        }
    }

    /// A hold on the sender on (`bind_address`, `send_port`), opened if needed with the
    /// runtime's `cid`, its end-of-tick hook registered. Release the lease in `stop`, after
    /// the outputs sent through it.
    ///
    /// # Errors
    /// If the socket cannot be bound.
    pub async fn acquire(
        ctx: &NodeContext,
        bind_address: &str,
        send_port: u16,
        cid: Cid,
    ) -> Result<(Lease, Arc<SacnSender>), ResourceError> {
        let bind = bind_address.to_string();
        let (lease, sender) = acquire_typed(
            ctx,
            sender_key(bind_address, send_port),
            move || async move {
                let socket = open_send_socket(&bind, send_port).map_err(resource_error)?;
                Ok(Arc::new(SacnSender::with_socket(cid, Box::new(socket))))
            },
            |sender: Arc<SacnSender>| async move { sender.close() },
        )
        .await?;
        lease.on_end_tick(Arc::clone(&sender) as Arc<dyn EndOfTick>);
        Ok((lease, sender))
    }

    /// The CID this sender's packets carry.
    pub fn cid(&self) -> Cid {
        self.cid
    }

    /// Packets dropped because the socket's buffer was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Replace the socket (tests).
    pub fn set_socket(&self, socket: Box<dyn SendSocket>) {
        *self.socket.lock().expect("lock") = Some(socket);
    }

    /// Close the socket. Closing twice does nothing.
    pub fn close(&self) {
        self.socket.lock().expect("lock").take();
    }

    /// Send one packet now, to `destination` or else `universe`'s multicast group. A full
    /// buffer drops it (counted in [`SacnSender::dropped`]).
    ///
    /// # Errors
    /// Any other send failure; a closed sender; universe 0 with no destination.
    pub fn send_to(
        &self,
        packet: &[u8],
        universe: u16,
        destination: Option<IpAddr>,
        ttl: u32,
    ) -> Result<(), SendError> {
        let socket = self.socket.lock().expect("lock");
        let Some(socket) = socket.as_ref() else {
            return Err(
                io::Error::new(io::ErrorKind::NotConnected, "sACN sender is closed").into(),
            );
        };
        let ip = match destination {
            Some(ip) => ip,
            None => {
                let group = protocol::multicast_group(universe)?;
                let mut state = self.state.lock().expect("lock");
                if state.ttl != Some(ttl) {
                    socket.set_multicast_ttl(ttl)?;
                    state.ttl = Some(ttl);
                }
                IpAddr::V4(group)
            }
        };
        match socket.send_to(packet, SocketAddr::new(ip, protocol::E131_PORT)) {
            Ok(_) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Ask for a synchronization packet for `sync_universe` at the end of this tick.
    pub fn note_sync(&self, sync_universe: u16, destination: Option<IpAddr>, ttl: u32) {
        let mut state = self.state.lock().expect("lock");
        let key = (sync_universe, destination);
        match state.pending_sync.iter_mut().find(|(k, _)| *k == key) {
            Some((_, t)) => *t = (*t).max(ttl),
            None => state.pending_sync.push((key, ttl)),
        }
    }

    /// Send the synchronization packets this tick's data asked for. Each synchronization
    /// universe's sequence advances once per tick, whatever the number of destinations.
    ///
    /// # Errors
    /// The first send error; the remaining packets are still sent first.
    pub fn send_syncs(&self) -> Result<(), SendError> {
        let pending = std::mem::take(&mut self.state.lock().expect("lock").pending_sync);
        if pending.is_empty() || self.socket.lock().expect("lock").is_none() {
            return Ok(());
        }
        let mut packets: HashMap<u16, Vec<u8>> = HashMap::new();
        let mut error = None;
        for ((sync_universe, destination), ttl) in pending {
            if let std::collections::hash_map::Entry::Vacant(e) = packets.entry(sync_universe) {
                let mut state = self.state.lock().expect("lock");
                let sequence = state
                    .sync_sequence
                    .get(&sync_universe)
                    .copied()
                    .unwrap_or(0);
                state
                    .sync_sequence
                    .insert(sync_universe, sequence.wrapping_add(1));
                e.insert(protocol::encode_sync(&self.cid, sync_universe, sequence)?);
            }
            if let Err(e) = self.send_to(&packets[&sync_universe], sync_universe, destination, ttl)
            {
                error.get_or_insert(e);
            }
        }
        error.map_or(Ok(()), Err)
    }
}

impl EndOfTick for SacnSender {
    /// [`SacnSender::send_syncs`]; the runtime logs an error, rate-limited, as Python's
    /// logs what a resource's `end_tick` raises.
    fn end_tick(&self, _tick: &TickContext) -> Result<(), ResourceError> {
        self.send_syncs().map_err(|e| ResourceError(e.to_string()))
    }
}

fn open_send_socket(bind_address: &str, send_port: u16) -> io::Result<std::net::UdpSocket> {
    let ip: Ipv4Addr = bind_address.parse().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("bind address {bind_address:?} is not IPv4"),
        )
    })?;
    let sock = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )?;
    if send_port != 0 {
        sock.set_reuse_address(true)?;
    }
    sock.bind(&SocketAddr::from((ip, send_port)).into())?;
    if !ip.is_unspecified() {
        sock.set_multicast_if_v4(&ip)?;
    }
    sock.set_nonblocking(true)?;
    Ok(sock.into())
}

/// `host` as an IPv4 address, looked up once.
///
/// # Errors
/// If it cannot be resolved; the message names it as Python's does.
pub async fn resolve_target(host: &str) -> io::Result<IpAddr> {
    let fail = |detail: String| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "sACN target {} cannot be resolved: {detail}",
                py_repr_str(host)
            ),
        )
    };
    let addrs = tokio::net::lookup_host((host, protocol::E131_PORT))
        .await
        .map_err(|e| fail(e.to_string()))?;
    addrs
        .map(|a| a.ip())
        .find(IpAddr::is_ipv4)
        .ok_or_else(|| fail("no IPv4 address".into()))
}

#[derive(Default)]
struct OutputState {
    sequence: u8,
    /// What was last sent: slots, priority, source name, ttl, sync universe.
    last: Option<(Vec<u8>, u8, String, u32, u16)>,
}

/// One universe sent to one destination through a shared sender: its sequence numbers,
/// and the stream-terminated packets sent when it closes, if it ever sent data.
pub struct SacnOutput {
    sender: Arc<SacnSender>,
    /// The universe.
    pub universe: u16,
    /// The destination as configured (`None`: the multicast group).
    pub destination: Option<String>,
    address: Option<IpAddr>,
    state: Mutex<OutputState>,
}

impl std::fmt::Debug for SacnOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SacnOutput")
            .field("universe", &self.universe)
            .field("address", &self.address)
            .finish()
    }
}

impl SacnOutput {
    /// Stream-terminated packets sent at close (E1.31 6.2.6).
    pub const TERMINATION_PACKETS: usize = 3;

    /// A hold on `universe` sent to `destination` through `sender` (the one on
    /// (`bind_address`, `send_port`), which the caller holds), opened if needed. Release it
    /// before the sender: closing sends the stream-terminated packets through it.
    ///
    /// # Errors
    /// If the destination does not resolve.
    pub async fn acquire(
        ctx: &NodeContext,
        sender: &Arc<SacnSender>,
        bind_address: &str,
        send_port: u16,
        universe: u16,
        destination: Option<&str>,
    ) -> Result<(Lease, Arc<SacnOutput>), ResourceError> {
        let key = output_key(bind_address, send_port, universe, destination);
        let dest = destination.map(str::to_string);
        let sender = Arc::clone(sender);
        acquire_typed(
            ctx,
            key,
            move || async move {
                let address = match &dest {
                    Some(host) => Some(resolve_target(host).await.map_err(resource_error)?),
                    None => None,
                };
                Ok(Arc::new(SacnOutput {
                    sender,
                    universe,
                    destination: dest,
                    address,
                    state: Mutex::default(),
                }))
            },
            |output: Arc<SacnOutput>| async move { output.terminate() },
        )
        .await
    }

    /// The sender this output sends through.
    pub fn sender(&self) -> &Arc<SacnSender> {
        &self.sender
    }

    /// The destination resolved once when the output opened (`None`: multicast).
    pub fn address(&self) -> Option<IpAddr> {
        self.address
    }

    /// Set the next sequence number (tests).
    pub fn set_sequence(&self, sequence: u8) {
        self.state.lock().expect("lock").sequence = sequence;
    }

    fn next_sequence(state: &mut OutputState) -> u8 {
        let sequence = state.sequence;
        state.sequence = sequence.wrapping_add(1);
        sequence
    }

    /// Send one data packet now; with `sync_universe`, ask the sender for that universe's
    /// synchronization packet at the end of the tick.
    ///
    /// # Errors
    /// The send failing (other than a full buffer), or an argument out of range.
    pub fn send(
        &self,
        slots: &[u8],
        priority: u8,
        source_name: &str,
        ttl: u32,
        sync_universe: u16,
    ) -> Result<(), SendError> {
        let packet = {
            let mut state = self.state.lock().expect("lock");
            let options = protocol::DataOptions {
                sync_address: sync_universe,
                ..Default::default()
            };
            let packet = protocol::encode_data(
                &self.sender.cid(),
                self.universe,
                Self::next_sequence(&mut state),
                priority,
                source_name,
                slots,
                options,
            )?;
            state.last = Some((
                slots.to_vec(),
                priority,
                source_name.to_string(),
                ttl,
                sync_universe,
            ));
            packet
        };
        self.sender
            .send_to(&packet, self.universe, self.address, ttl)?;
        if sync_universe != 0 {
            self.sender.note_sync(sync_universe, self.address, ttl);
        }
        Ok(())
    }

    /// Send the stream-terminated packets, if this output ever sent data; errors are
    /// logged, not returned.
    pub fn terminate(&self) {
        let mut state = self.state.lock().expect("lock");
        let Some((slots, priority, source_name, ttl, sync_universe)) = state.last.take() else {
            return;
        };
        for _ in 0..Self::TERMINATION_PACKETS {
            let options = protocol::DataOptions {
                terminated: true,
                sync_address: sync_universe,
                start_code: 0,
            };
            let sequence = Self::next_sequence(&mut state);
            let result = protocol::encode_data(
                &self.sender.cid(),
                self.universe,
                sequence,
                priority,
                &source_name,
                &slots,
                options,
            )
            .map_err(SendError::from)
            .and_then(|packet| {
                self.sender
                    .send_to(&packet, self.universe, self.address, ttl)
            });
            if let Err(e) = result {
                tracing::warn!(event = "sacn_termination_failed", universe = self.universe, error = %e);
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests;
