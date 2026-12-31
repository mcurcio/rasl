//! The sACN transports `SacnUniverse` nodes share through [`Resources`]. A port of
//! `rasl/devices/sacn/transport.py`.
//!
//! All socket work runs on tokio tasks, never on the show thread (owner, 2026-12-17: "all
//! the I/O that sources and sinks do should happen in other threads").
//!
//! - [`CID_KIND`]: the runtime's CID, one per runtime, kept across live reloads. Senders
//!   put it in their packets; receivers drop packets that carry it, so a node never hears
//!   its own output (owner, 2026-11-20, D9).
//! - [`SacnReceiver`]: one UDP socket per (bind address, port), shared by every universe
//!   received on it. Its task decodes each datagram, arbitrates it under the receiver's
//!   lock, and calls the subscribers with the updates it yields; their frames are pushed
//!   in one batch ([`rasl_graph::Pusher::push_all`]), so a synchronization release becomes
//!   visible whole at the next tick start. Data naming a synchronization universe is held
//!   until that source's synchronization packet.
//! - [`SacnSender`]: one non-blocking UDP socket per (bind address, send port). A node
//!   stages its universe's packet in its pull; the end of the tick ([`EndOfTick`])
//!   publishes the tick's packets to the sender's task, which sends them and then one
//!   synchronization packet per synchronization universe that sent data in the tick
//!   (owner, 2026-11-21).
//! - [`SacnOutput`]: one universe and destination on a sender: its sequence numbers
//!   (kept by the sender's task), and the three stream-terminated packets sent when the
//!   last node sending it is gone.
//!
//! Python runs the receive loop on the `sacn` library's thread and hands each packet's
//! updates to the event loop with `call_soon_threadsafe`, and sends from the pull.

use std::any::Any;
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use rasl_graph::mailbox::{mailbox, Bell, Mailbox, MailboxReader};
use rasl_graph::{
    Counter, EndOfTick, Lease, NodeContext, NodeCount, Problems, PushRefusal, Pusher,
    ResourceError, ResourceKey, TickContext,
};
use rasl_signal::{Frame, RollingCounter};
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
/// (`parity/run-rules.json`, `sacn_cid`); process-wide.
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
            if let Some(offline) = crate::net::offline() {
                return Ok(Arc::new(offline.sacn_cid));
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
    /// data packet, identical data included, and not on termination. Its source is this
    /// receiver's count of the universe: issued when the receiver first subscribes it, kept
    /// for the receiver's life, so a reload that keeps the receiver keeps the count.
    pub counter: RollingCounter,
    /// The source the update came from.
    pub source: SourceInfo,
    /// The packet's sequence number.
    pub sequence: u8,
    /// The sequence number of the packet that released the update: the data packet's own,
    /// or for a synchronized universe the synchronization packet's. A jitter buffer
    /// schedules the update by it ([`rasl_graph::PushStamp`]).
    pub release: u8,
}

/// A source's CID as the `u64` a jitter buffer tells senders apart by (FNV-1a).
fn source_key(cid: &crate::sacn::protocol::Cid) -> u64 {
    cid.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Frames to push together: everything one received packet released.
pub type PushBatch = Vec<(Pusher, Frame)>;

/// Called with each update of a subscribed universe, on the receiver's task. It adds the
/// frames it pushes to the batch; the receiver pushes the batch at once
/// ([`Pusher::push_all`]), so a synchronization release becomes visible whole at one tick.
pub type UpdateCallback = Arc<dyn Fn(&UniverseUpdate, &mut PushBatch) + Send + Sync>;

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
    /// Each universe's counter as of the last update handed to its subscribers: what a
    /// subscriber's count output shows. `counters` runs ahead of it by the updates still
    /// pending or held.
    delivered: HashMap<u16, RollingCounter>,
    joined: BTreeSet<u16>,
    sync_joined: BTreeSet<u16>,
    sync_join_failed: BTreeSet<u16>,
    last_sync: HashMap<(Cid, u16), f64>,
    sync_sequences: HashMap<u16, protocol::SequenceTracker>,
    /// Held updates per (source, sync universe), newest per universe, in first-held order.
    held: Vec<((Cid, u16), Vec<UniverseUpdate>)>,
    /// Updates received since the last delivery, in arrival order.
    pending: Vec<UniverseUpdate>,
    /// Universes whose last subscriber left; dropped after the end of the tick.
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
    /// A universe went idle since the last end of tick.
    idle_pending: AtomicBool,
    /// Wakes the task to drop idle universes after a tick: a mailbox on the runtime's bell,
    /// so the show thread only marks it. Only the show thread locks it; `None` when
    /// detached (no task).
    tick_ended: Mutex<Option<Mailbox<()>>>,
    /// Batches of pushed frames the runtime had no room for.
    refused_batches: AtomicU64,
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
            idle_pending: AtomicBool::new(false),
            tick_ended: Mutex::new(None),
            refused_batches: AtomicU64::new(0),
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
        let bell = ctx.bell().clone();
        let (lease, receiver) = acquire_typed(
            ctx,
            receiver_key(bind_address, port),
            move || async move {
                Self::open(&bind, port, cid, &bell)
                    .await
                    .map_err(resource_error)
            },
            |receiver: Arc<SacnReceiver>| async move { receiver.close() },
        )
        .await?;
        lease.on_end_tick(Arc::clone(&receiver) as Arc<dyn EndOfTick>);
        Ok((lease, receiver))
    }

    async fn open(
        bind_address: &str,
        port: u16,
        cid: Cid,
        bell: &Bell,
    ) -> io::Result<Arc<SacnReceiver>> {
        if let Some(offline) = crate::net::offline() {
            // No socket: the offline network's owner feeds it packets
            let receiver = Arc::new(SacnReceiver::detached(
                bind_address,
                cid,
                Box::new(crate::net::OfflineMembership),
            ));
            offline.add_receiver(&receiver);
            return Ok(receiver);
        }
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
        // A wildcard socket would otherwise hear every group any socket on the host joined,
        // on any interface; with this off it hears only the groups it joined itself. Two
        // receivers on one port still share its unicast datagrams unpredictably
        // (SO_REUSEADDR): one receiver per port is supported.
        #[cfg(target_os = "linux")]
        sock.set_multicast_all_v4(false)?;
        sock.bind(&SocketAddr::from((socket_ip(ip), port)).into())?;
        let socket = Arc::new(tokio::net::UdpSocket::from_std(sock.into())?);
        let local_addr = socket.local_addr().ok();
        let (tick_ended, ticks) = mailbox((), bell);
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
            idle_pending: AtomicBool::new(false),
            tick_ended: Mutex::new(Some(tick_ended)),
            refused_batches: AtomicU64::new(0),
        });
        let weak = Arc::downgrade(&receiver);
        let task = tokio::spawn(receive_loop(socket, weak, ticks));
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
            let start = *state
                .counters
                .entry(universe)
                .or_insert_with(RollingCounter::start);
            state.delivered.entry(universe).or_insert(start);
            self.join(&mut state, universe);
        }
        Subscription { universe, id }
    }

    /// `universe`'s counter as of the last update handed to its subscribers (its start, at
    /// 0, before any), or `None` if it was never subscribed. A subscriber that reads it after
    /// [`SacnReceiver::subscribe`] is told every later update, each with a counter at least
    /// this one, so writing it first never puts a count output backwards.
    pub fn count(&self, universe: u16) -> Option<RollingCounter> {
        self.state
            .lock()
            .expect("lock")
            .delivered
            .get(&universe)
            .copied()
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
        self.idle_pending.store(true, Ordering::Release);
    }

    /// Leave the groups of universes nobody subscribed to again since they went idle, and
    /// forget their arbitration. The receiver's task runs it after the end of a tick
    /// that had idle universes; tests call it directly.
    pub fn drop_idle(&self) {
        let mut state = self.state.lock().expect("lock");
        let idle: Vec<u16> = std::mem::take(&mut state.idle).into_iter().collect();
        for universe in idle {
            if !state.subscribers.contains_key(&universe) {
                self.drop_universe(&mut state, universe);
            }
        }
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

    /// The universes with a subscriber now, in increasing order (the parity tracer sends
    /// its stimulus to these).
    pub fn subscribed_universes(&self) -> Vec<u16> {
        let state = self.state.lock().expect("lock");
        let mut universes: Vec<u16> = state.subscribers.keys().copied().collect();
        universes.sort_unstable();
        universes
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
    /// queue the updates it yields for [`SacnReceiver::deliver`], which the receive task
    /// calls next.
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
    /// receiver's lock is released, then push the frames they made in one batch, so they
    /// are published at the same tick start. An update goes to the universe's subscribers
    /// at the time of delivery, so a node that unsubscribed gets nothing more. The receive
    /// task calls it after each packet; tests call it directly.
    pub fn deliver(&self) {
        let deliveries: Vec<(UpdateCallback, UniverseUpdate)> = {
            let mut state = self.state.lock().expect("lock");
            let pending = std::mem::take(&mut state.pending);
            for update in &pending {
                state.delivered.insert(update.universe, update.counter);
            }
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
        // One batch per releasing packet, stamped with its sequence number and arrival
        // (the frames' timestamp, which the receiving nodes read on the runtime's clock)
        let mut batch = PushBatch::new();
        let mut release = None;
        for (callback, update) in deliveries {
            let this = (update.release, source_key(&update.source.cid));
            if release.is_some_and(|r| r != this) {
                self.push_batch(std::mem::take(&mut batch), release);
            }
            release = Some(this);
            callback(&update, &mut batch);
        }
        self.push_batch(batch, release);
    }

    /// Batches of received frames dropped because the runtime had no room for them (its
    /// show thread was behind). The next packet's frames replace them.
    pub fn refused_batches(&self) -> u64 {
        self.refused_batches.load(Ordering::Relaxed)
    }

    /// Push one delivery's frames together. A runtime with no room drops the batch and the
    /// drop is counted; pushers from different runtimes are a bug, logged.
    fn push_batch(&self, batch: PushBatch, release: Option<(u8, u64)>) {
        let Some(arrival) = batch.first().map(|(_, f)| f.timestamp()) else {
            return;
        };
        let pushed = match release {
            Some((seq, source)) => Pusher::push_all_stamped(
                batch,
                rasl_graph::PushStamp {
                    seq,
                    arrival,
                    source,
                },
            ),
            None => Pusher::push_all(batch),
        };
        let Err(e) = pushed else {
            return;
        };
        match e.reason {
            PushRefusal::Full => {
                self.refused_batches.fetch_add(1, Ordering::Relaxed);
                tracing::debug!(event = "sacn_push_batch_dropped", frames = e.frames.len());
            }
            PushRefusal::MixedRuntimes => {
                tracing::error!(event = "sacn_push_batch_refused", error = %e.reason);
            }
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
        let counter = state
            .counters
            .entry(frame.universe)
            .or_insert_with(RollingCounter::start);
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
            release: frame.sequence,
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
            // Synchronization stopped: what was held goes out now, with this packet (one
            // release, so one batch, visible at one tick as in Python), then data as it comes
            if let Some(i) = state.held.iter().position(|(k, _)| *k == key) {
                let (_, held) = state.held.remove(i);
                out.extend(
                    held.into_iter()
                        .filter(|u| u.universe != frame.universe)
                        .map(|mut u| {
                            u.release = frame.sequence;
                            u
                        }),
                );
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
            out.extend(state.held.remove(i).1.into_iter().map(|mut update| {
                update.release = frame.sequence;
                update
            }));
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
    /// If a universe went idle in the tick, mark the receive task to drop the universes
    /// nobody subscribed to again ([`SacnReceiver::drop_idle`]); the runtime's bell wakes
    /// it after the tick. Never blocks, allocates or wakes a task: an atomic flag, and a
    /// mailbox put under a lock only the show thread takes.
    fn end_tick(&self, _tick: &TickContext) -> Result<(), ResourceError> {
        if self.idle_pending.swap(false, Ordering::AcqRel) {
            if let Some(ticks) = self.tick_ended.lock().expect("lock").as_mut() {
                ticks.put(|_| ());
            }
        }
        Ok(())
    }
}

/// Push a receive batch at once. Every pusher of one receiver comes from one runtime (the
/// registry that shares it is the runtime's), so a refused batch is a bug: logged, dropped.
/// Receive datagrams until the receiver is gone or the task is aborted, delivering each
/// packet's updates as it is handled, and drop idle universes when a tick that had some
/// ends. A datagram that is not sACN is dropped; a receive error is logged and the loop
/// goes on.
async fn receive_loop(
    socket: Arc<tokio::net::UdpSocket>,
    receiver: Weak<SacnReceiver>,
    mut ticks: MailboxReader<()>,
) {
    let mut buf = vec![0u8; 2048];
    loop {
        tokio::select! {
            _ = ticks.next() => {
                let Some(receiver) = receiver.upgrade() else {
                    return;
                };
                receiver.drop_idle();
            }
            received = socket.recv_from(&mut buf) => match received {
                Ok((n, _)) => {
                    let Some(packet) = Packet::decode(&buf[..n]) else {
                        continue;
                    };
                    let Some(receiver) = receiver.upgrade() else {
                        return;
                    };
                    receiver.on_packet(packet, monotonic());
                    receiver.deliver();
                }
                Err(e) => {
                    tracing::debug!(event = "sacn_receive_error", error = %e);
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            },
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

/// What the sender's task tells of one output's sends: the first failure since its node last
/// looked, taken by the node's next pull, and the counts the node reports.
struct Outcome {
    failure: Mutex<Option<String>>,
    sent: Counter,
    skipped: Counter,
    problems: Problems,
}

/// A packet the socket's full buffer dropped, as an output counts it.
const BUFFER_FULL: &str = "sacn_buffer_full";
/// A packet that failed to send, as an output counts it.
const SEND_FAILED: &str = "sacn_send_failed";
/// A packet another node's replaced in the same tick, both sending to one output, as the
/// output counts it.
const OUTPUT_SHARED: &str = "sacn_output_shared";

impl Default for Outcome {
    fn default() -> Self {
        Self {
            failure: Mutex::default(),
            sent: Counter::default(),
            skipped: Counter::default(),
            problems: Problems::new(&[BUFFER_FULL, SEND_FAILED, OUTPUT_SHARED]),
        }
    }
}

impl Outcome {
    /// Record `error`, and keep it for the node unless one is already waiting.
    fn failed(&self, error: &SendError) {
        self.problems.count(SEND_FAILED);
        let mut slot = self.failure.lock().expect("lock");
        if slot.is_none() {
            *slot = Some(error.to_string());
        }
    }

    /// The waiting failure. Never waits for the lock: if the sender's task holds it, the
    /// failure is taken by a later pull.
    fn take_failure(&self) -> Option<String> {
        self.failure
            .try_lock()
            .ok()
            .and_then(|mut slot| slot.take())
    }
}

/// Bytes a source name may hold (E1.31's 64, less the terminating zero).
const SOURCE_NAME_BYTES: usize = 63;

/// One data packet a node asked for in its pull, sent by its sender's task after the
/// tick. Plain bytes held inline: staging one never allocates, and dropping one (as the
/// mailbox's spare slots are overwritten on the show thread) frees nothing.
#[derive(Clone, Copy)]
struct DataSend {
    output: u64,
    universe: u16,
    address: Option<IpAddr>,
    slots: [u8; protocol::MAX_SLOTS],
    len: usize,
    priority: u8,
    source_name: [u8; SOURCE_NAME_BYTES],
    source_name_len: usize,
    ttl: u32,
    sync: u16,
    /// The tick it was staged in.
    staged: u64,
    /// Which of the packets its output published it is, from 1: one a second node replaced
    /// in the same tick gave its number to that one.
    number: u64,
}

impl DataSend {
    fn slots(&self) -> &[u8] {
        &self.slots[..self.len]
    }

    fn source_name(&self) -> &str {
        std::str::from_utf8(&self.source_name[..self.source_name_len]).unwrap_or_default()
    }
}

/// Outputs a sender's staging and each tick mailbox slot hold before growing: growing
/// allocates on the show thread, at the end of the first ticks after outputs are added.
const OUTPUTS_RESERVED: usize = 64;

/// The data packets one tick asked for, numbered by tick. Clones keep the capacity, so
/// every mailbox slot made from [`TickBatch::reserved`] is reserved too.
#[derive(Default)]
struct TickBatch {
    number: u64,
    sends: Vec<DataSend>,
}

impl Clone for TickBatch {
    fn clone(&self) -> Self {
        let mut sends = Vec::with_capacity(self.sends.capacity());
        sends.extend_from_slice(&self.sends);
        Self {
            number: self.number,
            sends,
        }
    }
}

impl TickBatch {
    /// An empty batch with room for [`OUTPUTS_RESERVED`] outputs' packets.
    fn reserved() -> Self {
        Self {
            number: 0,
            sends: Vec::with_capacity(OUTPUTS_RESERVED),
        }
    }
}

/// The show thread's side of a sender: each output's newest packet the task has not read
/// yet, whether the tick in progress staged any, and the mailbox the end of the tick
/// publishes them through. Only the show thread locks it.
struct Staging {
    pending: Vec<DataSend>,
    staged: bool,
    mailbox: Mailbox<TickBatch>,
}

/// What the control side asks of a sender's task, in order, and how many ticks had been
/// published when it asked: the task sends those first, and later ones after.
struct Request {
    after: u64,
    command: Command,
}

/// What the control side asks of a sender's task.
enum Command {
    /// Send an output's stream-terminated packets and forget it.
    Terminate(u64),
    /// Replace the socket (tests).
    SetSocket(Box<dyn SendSocket>),
    /// Where an output's sends are reported.
    Register(u64, Arc<Outcome>),
    /// Set an output's next sequence number (tests).
    SetSequence(u64, u8),
    /// Answer once everything published before it is sent (tests).
    Flush(tokio::sync::oneshot::Sender<()>),
}

/// One non-blocking UDP socket that sends sACN under the runtime's CID.
///
/// Nodes stage their data packets in their pulls ([`SacnOutput::send`]); the end of the
/// tick ([`EndOfTick`]) publishes the tick's packets through a latest-wins mailbox, and
/// the sender's own task sends them, then one synchronization packet per synchronization
/// universe and destination that sent data in the tick (owner, 2026-11-21). Nothing on the
/// show thread touches the socket (owner, 2026-12-17). If the task falls behind, each tick
/// it has not read is merged into the next per output: every output's newest packet is
/// still sent, and only older packets of the same output are dropped (the ticks merged are
/// counted in [`SacnSender::dropped`]).
pub struct SacnSender {
    cid: Cid,
    staging: Mutex<Staging>,
    /// Ticks published so far.
    published: AtomicU64,
    /// The newest tick the task has read.
    read: Arc<AtomicU64>,
    commands: Mutex<Option<tokio::sync::mpsc::UnboundedSender<Request>>>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Offline (the parity tracer): no task; the end of the tick sends the tick at once,
    /// in tick order.
    inline: Option<Mutex<SenderCore>>,
    dropped: Arc<AtomicU64>,
    next_output: AtomicU64,
}

impl std::fmt::Debug for SacnSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SacnSender")
            .field("dropped", &self.dropped())
            .finish()
    }
}

impl SacnSender {
    /// A sender over `socket` (tests give a fake), its task started on the current tokio
    /// runtime. The end of each tick publishes through a mailbox that rings `bell` (the
    /// runtime's, from the acquiring node's context), which wakes the task.
    ///
    /// # Panics
    /// Outside a tokio runtime.
    pub fn with_socket(cid: Cid, socket: Box<dyn SendSocket>, bell: &Bell) -> Self {
        let (mailbox, batches) = mailbox(TickBatch::reserved(), bell);
        let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
        let dropped = Arc::new(AtomicU64::new(0));
        let read = Arc::new(AtomicU64::new(0));
        let core = SenderCore::new(cid, socket, Arc::clone(&dropped), Arc::clone(&read));
        let task = tokio::spawn(send_loop(core, batches, receiver));
        Self::assemble(
            cid,
            mailbox,
            Some(commands),
            Some(task),
            None,
            dropped,
            read,
        )
    }

    /// A sender with no task that sends each tick from its end-of-tick hook: for an
    /// offline network ([`crate::net`]), whose socket never blocks.
    pub fn inline(cid: Cid, socket: Box<dyn SendSocket>) -> Self {
        let (mailbox, _) = mailbox(TickBatch::reserved(), &Bell::immediate());
        let dropped = Arc::new(AtomicU64::new(0));
        let read = Arc::new(AtomicU64::new(0));
        let core = SenderCore::new(cid, socket, Arc::clone(&dropped), Arc::clone(&read));
        Self::assemble(
            cid,
            mailbox,
            None,
            None,
            Some(Mutex::new(core)),
            dropped,
            read,
        )
    }

    fn assemble(
        cid: Cid,
        mailbox: Mailbox<TickBatch>,
        commands: Option<tokio::sync::mpsc::UnboundedSender<Request>>,
        task: Option<tokio::task::JoinHandle<()>>,
        inline: Option<Mutex<SenderCore>>,
        dropped: Arc<AtomicU64>,
        read: Arc<AtomicU64>,
    ) -> Self {
        Self {
            cid,
            staging: Mutex::new(Staging {
                pending: Vec::with_capacity(OUTPUTS_RESERVED),
                staged: false,
                mailbox,
            }),
            published: AtomicU64::new(0),
            read,
            commands: Mutex::new(commands),
            task: Mutex::new(task),
            inline,
            dropped,
            next_output: AtomicU64::new(0),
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
        let bell = ctx.bell().clone();
        let (lease, sender) = acquire_typed(
            ctx,
            sender_key(bind_address, send_port),
            move || async move {
                if let Some(offline) = crate::net::offline() {
                    let socket = crate::net::OfflineSendSocket(offline);
                    return Ok(Arc::new(SacnSender::inline(cid, Box::new(socket))));
                }
                let socket = open_send_socket(&bind, send_port).map_err(resource_error)?;
                Ok(Arc::new(SacnSender::with_socket(
                    cid,
                    Box::new(socket),
                    &bell,
                )))
            },
            |sender: Arc<SacnSender>| async move { sender.close().await },
        )
        .await?;
        lease.on_end_tick(Arc::clone(&sender) as Arc<dyn EndOfTick>);
        Ok((lease, sender))
    }

    /// The CID this sender's packets carry.
    pub fn cid(&self) -> Cid {
        self.cid
    }

    /// Packets dropped because the socket's buffer was full, and ticks the task fell
    /// behind on and merged into a later one (each output's newest packet in them is still
    /// sent; older packets of the same output are not).
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    fn command(&self, command: Command) {
        if let Some(core) = &self.inline {
            core.lock().expect("lock").carry_out(command);
            return;
        }
        if let Some(commands) = self.commands.lock().expect("lock").as_ref() {
            let after = self.published.load(Ordering::Acquire);
            let _ = commands.send(Request { after, command });
        }
    }

    /// Replace the socket (tests).
    pub fn set_socket(&self, socket: Box<dyn SendSocket>) {
        self.command(Command::SetSocket(socket));
    }

    /// Wait until everything published so far is sent (tests).
    pub async fn flush(&self) {
        let (ack, done) = tokio::sync::oneshot::channel();
        self.command(Command::Flush(ack));
        let _ = done.await;
    }

    /// Send what was published and the stream-terminated packets asked for, then stop the
    /// task and close the socket. Closing twice does nothing.
    pub async fn close(&self) {
        self.commands.lock().expect("lock").take();
        let task = self.task.lock().expect("lock").take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }

    /// Stage `send` for the end of this tick, replacing any packet of its output the task
    /// has not read yet. Returns whether that was one of this same tick, from another node.
    fn stage(&self, mut send: DataSend) -> bool {
        send.staged = self.published.load(Ordering::Relaxed) + 1;
        let mut staging = self.staging.lock().expect("lock");
        staging.staged = true;
        match staging.pending.iter_mut().find(|p| p.output == send.output) {
            Some(slot) => {
                let same_tick = slot.staged == send.staged;
                if same_tick {
                    send.number = slot.number;
                }
                *slot = send;
                same_tick
            }
            None => {
                staging.pending.push(send);
                false
            }
        }
    }

    fn new_output(&self) -> u64 {
        self.next_output.fetch_add(1, Ordering::Relaxed)
    }
}

impl EndOfTick for SacnSender {
    /// Publish, if the tick staged any packet, every output's newest packet the task has
    /// not read yet (so a tick the task never reads loses only packets a later tick
    /// replaced). Never blocks; allocates only while more outputs are waiting than ever
    /// before.
    fn end_tick(&self, _tick: &TickContext) -> Result<(), ResourceError> {
        let mut staging = self.staging.lock().expect("lock");
        if !staging.staged {
            return Ok(());
        }
        staging.staged = false;
        let read = self.read.load(Ordering::Acquire);
        staging.pending.retain(|send| send.staged > read);
        let number = self.published.load(Ordering::Relaxed) + 1;
        let Staging {
            pending, mailbox, ..
        } = &mut *staging;
        match &self.inline {
            Some(core) => {
                let batch = TickBatch {
                    number,
                    sends: std::mem::take(pending),
                };
                // The sending task's work, done here only offline: not the show's to count
                rasl_graph::testing::alloc::uncounted(|| {
                    core.lock().expect("lock").send_batch(&batch);
                });
                *pending = batch.sends;
                pending.clear();
            }
            // What a replaced tick held and this one does not is counted by the task, per
            // output, from the packets' numbers
            None => {
                mailbox.put(|slot| {
                    slot.number = number;
                    slot.sends.clear();
                    slot.sends.extend_from_slice(pending);
                });
            }
        }
        self.published.store(number, Ordering::Release);
        Ok(())
    }
}

/// Ticks a terminated output's id is remembered, so data it staged in its last ticks is
/// not sent after its stream-terminated packets.
const CLOSED_TICKS_KEPT: u64 = 16;

/// Logs a sender's send failures at most once a second, with how many there were.
#[derive(Default)]
struct ErrorLog {
    last: Option<f64>,
    since: u64,
}

impl ErrorLog {
    fn failed(&mut self, universe: u16, error: &SendError) {
        self.since += 1;
        let now = monotonic();
        if self.last.is_some_and(|last| now - last < 1.0) {
            return;
        }
        tracing::warn!(event = "sacn_send_failed", universe, error = %error, failures = self.since);
        self.last = Some(now);
        self.since = 0;
    }
}

/// An output's sending state, kept by the sender's task.
#[derive(Default)]
struct OutputIo {
    sequence: u8,
    /// The tick its newest sent packet was staged in: an older one is never sent after it.
    staged: u64,
    /// The number of its newest packet read ([`DataSend::number`]): a gap is packets newer
    /// ones replaced before the task read them.
    number: u64,
    /// The last data packet it sent, for its stream-terminated packets.
    last: Option<DataSend>,
}

impl OutputIo {
    fn next_sequence(&mut self) -> u8 {
        let sequence = self.sequence;
        self.sequence = sequence.wrapping_add(1);
        sequence
    }
}

/// The sending state a sender's task owns: the socket, sequence numbers, what each output
/// last sent.
struct SenderCore {
    cid: Cid,
    socket: Option<Box<dyn SendSocket>>,
    ttl: Option<u32>,
    sync_sequence: HashMap<u16, u8>,
    outputs: HashMap<u64, OutputIo>,
    /// Outputs terminated, and the tick they were terminated in: data they staged after
    /// closing is not sent. Forgotten a few ticks later.
    closed: HashMap<u64, u64>,
    /// Where each open output's sends are reported.
    outcomes: HashMap<u64, Arc<Outcome>>,
    last_tick: u64,
    dropped: Arc<AtomicU64>,
    /// The newest tick read, for the show side.
    read: Arc<AtomicU64>,
    log: ErrorLog,
}

impl SenderCore {
    fn new(
        cid: Cid,
        socket: Box<dyn SendSocket>,
        dropped: Arc<AtomicU64>,
        read: Arc<AtomicU64>,
    ) -> Self {
        Self {
            cid,
            socket: Some(socket),
            ttl: None,
            sync_sequence: HashMap::new(),
            outputs: HashMap::new(),
            closed: HashMap::new(),
            outcomes: HashMap::new(),
            last_tick: 0,
            dropped,
            read,
            log: ErrorLog::default(),
        }
    }

    /// Send one packet to `destination` or else `universe`'s multicast group. A full
    /// buffer drops it (counted); returns whether it went.
    fn send_to(
        &mut self,
        packet: &[u8],
        universe: u16,
        destination: Option<IpAddr>,
        ttl: u32,
    ) -> Result<bool, SendError> {
        let Some(socket) = self.socket.as_ref() else {
            return Err(
                io::Error::new(io::ErrorKind::NotConnected, "sACN sender is closed").into(),
            );
        };
        let ip = match destination {
            Some(ip) => ip,
            None => {
                let group = protocol::multicast_group(universe)?;
                if self.ttl != Some(ttl) {
                    socket.set_multicast_ttl(ttl)?;
                    self.ttl = Some(ttl);
                }
                IpAddr::V4(group)
            }
        };
        match socket.send_to(packet, SocketAddr::new(ip, protocol::E131_PORT)) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Send one tick's data packets, then its synchronization packets: one per
    /// synchronization universe and destination, the sequence advancing once per tick per
    /// synchronization universe.
    fn send_batch(&mut self, batch: &TickBatch) {
        if batch.number <= self.last_tick {
            return;
        }
        let skipped = batch.number - self.last_tick - 1;
        if skipped > 0 && self.last_tick > 0 {
            self.dropped.fetch_add(skipped, Ordering::Relaxed);
        }
        self.last_tick = batch.number;
        self.read.store(batch.number, Ordering::Release);
        let now = self.last_tick;
        self.closed
            .retain(|_, at| now.saturating_sub(*at) <= CLOSED_TICKS_KEPT);
        // (sync universe, destination) and the highest TTL asked, in first-asked order
        let mut syncs: Vec<((u16, Option<IpAddr>), u32)> = Vec::new();
        for send in &batch.sends {
            if self.closed.contains_key(&send.output) {
                continue;
            }
            let io = self.outputs.entry(send.output).or_default();
            if send.staged <= io.staged {
                // Sent from an earlier tick, published again before the show side saw it read
                continue;
            }
            io.staged = send.staged;
            let skipped = send.number.saturating_sub(io.number + 1);
            io.number = send.number;
            let sequence = io.next_sequence();
            let options = protocol::DataOptions {
                sync_address: send.sync,
                ..Default::default()
            };
            let result = protocol::encode_data(
                &self.cid,
                send.universe,
                sequence,
                send.priority,
                send.source_name(),
                send.slots(),
                options,
            )
            .map_err(SendError::from)
            .and_then(|packet| self.send_to(&packet, send.universe, send.address, send.ttl));
            if let Some(outcome) = self.outcomes.get(&send.output) {
                outcome.skipped.add(skipped);
                match &result {
                    Ok(true) => outcome.sent.inc(),
                    Ok(false) => outcome.problems.count(BUFFER_FULL),
                    Err(e) => outcome.failed(e),
                }
            }
            if let Err(e) = result {
                self.log.failed(send.universe, &e);
            }
            self.outputs.entry(send.output).or_default().last = Some(*send);
            if send.sync != 0 {
                let key = (send.sync, send.address);
                match syncs.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, t)) => *t = (*t).max(send.ttl),
                    None => syncs.push((key, send.ttl)),
                }
            }
        }
        let mut packets: HashMap<u16, Vec<u8>> = HashMap::new();
        for ((sync_universe, destination), ttl) in syncs {
            if let std::collections::hash_map::Entry::Vacant(e) = packets.entry(sync_universe) {
                let sequence = self.sync_sequence.entry(sync_universe).or_insert(0);
                let this = *sequence;
                *sequence = this.wrapping_add(1);
                match protocol::encode_sync(&self.cid, sync_universe, this) {
                    Ok(packet) => {
                        e.insert(packet);
                    }
                    Err(err) => {
                        self.log.failed(sync_universe, &err.into());
                        continue;
                    }
                }
            }
            let packet = packets[&sync_universe].clone();
            if let Err(e) = self.send_to(&packet, sync_universe, destination, ttl) {
                self.log.failed(sync_universe, &e);
            }
        }
    }

    /// Send an output's three stream-terminated packets if it ever sent data, and forget it.
    fn terminate(&mut self, output: u64) {
        self.closed.insert(output, self.last_tick);
        self.outcomes.remove(&output);
        let Some(mut io) = self.outputs.remove(&output) else {
            return;
        };
        let Some(last) = io.last.take() else {
            return;
        };
        for _ in 0..SacnOutput::TERMINATION_PACKETS {
            let options = protocol::DataOptions {
                terminated: true,
                sync_address: last.sync,
                start_code: 0,
            };
            let result = protocol::encode_data(
                &self.cid,
                last.universe,
                io.next_sequence(),
                last.priority,
                last.source_name(),
                last.slots(),
                options,
            )
            .map_err(SendError::from)
            .and_then(|packet| self.send_to(&packet, last.universe, last.address, last.ttl));
            if let Err(e) = result {
                tracing::warn!(event = "sacn_termination_failed", universe = last.universe, error = %e);
                return;
            }
        }
    }

    /// Carry out one command of the control side.
    fn carry_out(&mut self, command: Command) {
        match command {
            Command::Terminate(output) => self.terminate(output),
            Command::SetSocket(socket) => {
                self.socket = Some(socket);
                self.ttl = None;
            }
            Command::SetSequence(output, sequence) => {
                self.outputs.entry(output).or_default().sequence = sequence;
            }
            Command::Register(output, outcome) => {
                self.outcomes.insert(output, outcome);
            }
            Command::Flush(ack) => {
                let _ = ack.send(());
            }
        }
    }

    /// Send the newest published tick if the task has not seen it and it was published
    /// by tick `after`; otherwise return it, to send after the command that asked.
    fn send_published(
        &mut self,
        batches: &mut MailboxReader<TickBatch>,
        after: u64,
    ) -> Option<TickBatch> {
        let (batch, new) = batches.latest();
        if !new {
            return None;
        }
        if batch.number <= after {
            self.send_batch(batch);
            return None;
        }
        Some(batch.clone())
    }
}

/// A sender's task: send each tick the show thread publishes, and carry out the control
/// side's commands in order, each after the ticks published before it. Ends when the
/// sender closes, after sending what was already published.
async fn send_loop(
    mut core: SenderCore,
    mut batches: MailboxReader<TickBatch>,
    mut commands: tokio::sync::mpsc::UnboundedReceiver<Request>,
) {
    loop {
        tokio::select! {
            biased;
            request = commands.recv() => {
                let Some(mut request) = request else {
                    core.send_published(&mut batches, u64::MAX);
                    return;
                };
                // A tick published after a request waits for it, and for the requests
                // queued before it was published
                let mut later: Option<TickBatch> = None;
                loop {
                    if let Some(batch) = later.take_if(|b| b.number <= request.after) {
                        core.send_batch(&batch);
                    }
                    if later.is_none() {
                        later = core.send_published(&mut batches, request.after);
                    }
                    core.carry_out(request.command);
                    match commands.try_recv() {
                        Ok(next) => request = next,
                        Err(_) => break,
                    }
                }
                if let Some(batch) = later {
                    core.send_batch(&batch);
                }
            }
            batch = batches.next() => core.send_batch(batch),
        }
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

/// One universe sent to one destination through a shared sender: its sequence numbers,
/// and the stream-terminated packets sent when it closes, if it ever sent data.
pub struct SacnOutput {
    sender: Arc<SacnSender>,
    id: u64,
    /// The universe.
    pub universe: u16,
    /// The destination as configured (`None`: the multicast group).
    pub destination: Option<String>,
    address: Option<IpAddr>,
    outcome: Arc<Outcome>,
    /// Packets staged.
    offered: Counter,
    /// The number of the packet staged last ([`DataSend::number`]).
    number: AtomicU64,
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
    /// before the sender: closing asks the sender to send the stream-terminated packets.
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
                let output = SacnOutput {
                    id: sender.new_output(),
                    sender,
                    universe,
                    destination: dest,
                    address,
                    outcome: Arc::default(),
                    offered: Counter::default(),
                    number: AtomicU64::new(0),
                };
                output
                    .sender
                    .command(Command::Register(output.id, Arc::clone(&output.outcome)));
                Ok(Arc::new(output))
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

    /// Report what this output staged, sent and skipped, and its problems, as `ctx`'s
    /// node's. The counts are the output's: nodes that send to one universe and destination
    /// share it, and each reports all of them.
    pub fn report(&self, ctx: &NodeContext) {
        ctx.report(NodeCount::FramesOffered, &self.offered);
        ctx.report(NodeCount::FramesSent, &self.outcome.sent);
        ctx.report(NodeCount::FramesSkipped, &self.outcome.skipped);
        self.outcome.problems.report(ctx);
    }

    /// Set the next sequence number (tests).
    pub fn set_sequence(&self, sequence: u8) {
        self.sender.command(Command::SetSequence(self.id, sequence));
    }

    /// Stage one data packet for the sender to send after the tick; with
    /// `sync_universe`, the sender follows the tick's data with that universe's
    /// synchronization packet. Runs on the show thread: it never blocks, and allocates
    /// nothing in the steady state.
    ///
    /// # Errors
    /// More than 512 slots, a source name over 63 bytes, a multicast universe with no
    /// group (0), or the failure of a packet this output staged earlier (other than a full
    /// buffer), reported once; the packet is staged all the same.
    pub fn send(
        &self,
        slots: &[u8],
        priority: u8,
        source_name: &str,
        ttl: u32,
        sync_universe: u16,
    ) -> Result<(), SendError> {
        if slots.len() > protocol::MAX_SLOTS {
            return Err(protocol::ProtocolError(format!(
                "at most {} slots, got {}",
                protocol::MAX_SLOTS,
                slots.len()
            ))
            .into());
        }
        if source_name.len() > SOURCE_NAME_BYTES {
            return Err(protocol::ProtocolError(format!(
                "source name must be at most {SOURCE_NAME_BYTES} bytes in UTF-8, got {}",
                source_name.len()
            ))
            .into());
        }
        if self.address.is_none() {
            protocol::multicast_group(self.universe)?;
        }
        let mut send = DataSend {
            output: self.id,
            universe: self.universe,
            address: self.address,
            slots: [0; protocol::MAX_SLOTS],
            len: slots.len(),
            priority,
            source_name: [0; SOURCE_NAME_BYTES],
            source_name_len: source_name.len(),
            ttl,
            sync: sync_universe,
            staged: 0,
            number: 0,
        };
        send.slots[..slots.len()].copy_from_slice(slots);
        send.source_name[..source_name.len()].copy_from_slice(source_name.as_bytes());
        self.offered.inc();
        // Only the show thread sends on an output, so no other packet takes this number
        send.number = self.number.load(Ordering::Relaxed) + 1;
        if self.sender.stage(send) {
            self.outcome.problems.count(OUTPUT_SHARED);
        } else {
            self.number.store(send.number, Ordering::Relaxed);
        }
        // Staged first: an earlier packet's failure never costs this one
        if let Some(error) = self.outcome.take_failure() {
            return Err(io::Error::other(error).into());
        }
        Ok(())
    }

    /// Ask the sender to send the stream-terminated packets, after the data already
    /// published, if this output ever sent data.
    pub fn terminate(&self) {
        self.sender.command(Command::Terminate(self.id));
    }
}

#[cfg(test)]
mod tests;
