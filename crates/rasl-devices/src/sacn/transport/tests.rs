//! The shared receiver, sender and outputs (`tests/devices/sacn/test_transport.py`).
//!
//! Python's `ResourceRegistry` is the runtime's (S7); these run on `testutil::Registry`,
//! which shares, closes and defers closes the same way. Python tests about the `sacn`
//! library's thread (`test_a_closed_loop_does_not_raise_on_the_receive_thread`) have no
//! counterpart: Rust receives on a task, not a library thread handing to a loop.

use std::net::UdpSocket;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::*;
use crate::testutil::{Pushes, Registry, TICK};

const OTHER_CID: Cid = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

fn packet(universe: u16, sequence: u8, slots: &[u8], cid: Cid, terminated: bool) -> Vec<u8> {
    let options = protocol::DataOptions {
        terminated,
        ..Default::default()
    };
    protocol::encode_data(&cid, universe, sequence, 100, "test", slots, options).unwrap()
}

fn data(universe: u16, sequence: u8) -> Vec<u8> {
    packet(universe, sequence, &[0x10, 0x20, 0x30], OTHER_CID, false)
}

fn synced(universe: u16, sequence: u8, slots: &[u8], sync: u16) -> Packet {
    let options = protocol::DataOptions {
        sync_address: sync,
        ..Default::default()
    };
    Packet::Data(
        protocol::decode(
            &protocol::encode_data(&OTHER_CID, universe, sequence, 100, "src", slots, options)
                .unwrap(),
        )
        .unwrap(),
    )
}

fn sync(cid: Cid, sequence: u8) -> Packet {
    Packet::Sync(
        protocol::decode_sync(&protocol::encode_sync(&cid, 500, sequence).unwrap()).unwrap(),
    )
}

fn feed(receiver: &SacnReceiver, raw: &[u8], now: f64) {
    if let Some(p) = Packet::decode(raw) {
        receiver.on_packet(p, now);
        receiver.deliver();
        receiver.deliver();
    }
}

type Got = Arc<Mutex<Vec<UniverseUpdate>>>;

fn collector() -> (Got, UpdateCallback) {
    let got: Got = Arc::default();
    let sink = Arc::clone(&got);
    (
        got,
        Arc::new(move |u: &UniverseUpdate, _: &mut PushBatch| sink.lock().unwrap().push(u.clone())),
    )
}

async fn until(condition: impl Fn() -> bool) {
    for _ in 0..400 {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out");
}

/// Records joins and leaves; refuses groups in `fail`.
#[derive(Clone, Default)]
struct Calls {
    log: Arc<Mutex<Vec<String>>>,
    fail: Arc<Mutex<Vec<String>>>,
}

impl Calls {
    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

impl Membership for Calls {
    fn join(&self, group: Ipv4Addr) -> io::Result<()> {
        self.log.lock().unwrap().push(format!("join {group}"));
        if self.fail.lock().unwrap().contains(&group.to_string()) {
            return Err(io::Error::other("No such device"));
        }
        Ok(())
    }
    fn leave(&self, group: Ipv4Addr) -> io::Result<()> {
        self.log.lock().unwrap().push(format!("leave {group}"));
        Ok(())
    }
}

/// A context on `registry`, as a node's.
fn ctx(registry: &Arc<Registry>) -> NodeContext {
    NodeContext::new(
        "t",
        registry.as_resources(),
        rasl_graph::Wiring::default(),
        |_| {},
        |_| None,
    )
}

/// The resource of `held`, its holds kept until the registry closes everything.
fn keep<T>(held: Held<T>) -> Arc<T> {
    let value = Arc::clone(held.get());
    std::mem::forget(held);
    value
}

async fn held_receiver(registry: &Arc<Registry>, bind: &str) -> Held<SacnReceiver> {
    open_receiver(&ctx(registry), bind, 0).await.unwrap()
}

async fn receiver(registry: &Arc<Registry>) -> Arc<SacnReceiver> {
    keep(held_receiver(registry, "127.0.0.1").await)
}

fn with_calls(receiver: &SacnReceiver) -> Calls {
    let calls = Calls::default();
    receiver.set_membership(Box::new(calls.clone()));
    calls
}

#[tokio::test]
async fn test_receivers_on_one_address_and_port_are_one_socket() {
    let registry = Registry::new();
    let first = receiver(&registry).await;
    let second = receiver(&registry).await;
    assert!(Arc::ptr_eq(&first, &second));
    let third = keep(held_receiver(&registry, "127.0.0.2").await);
    assert!(!Arc::ptr_eq(&first, &third));
    registry.close_all().await;
}

/// A callback that pushes each update's universe to `pushes` on port `u<universe>`.
fn pushing(pushes: &Arc<Pushes>) -> UpdateCallback {
    let pushes = Arc::clone(pushes);
    Arc::new(move |u: &UniverseUpdate, batch: &mut PushBatch| {
        let port = format!("u{}", u.universe);
        batch.push((
            pushes.pusher(&port),
            Frame::new("t", 0.0, rasl_signal::Payload::from(u.counter)),
        ));
    })
}

/// Python: updates reach subscribers on the event loop's thread, between ticks. Here: on
/// the receive task, never the show thread (owner, 2026-12-17), each packet's frames
/// pushed as one batch for the next tick start. A multi-thread runtime, so the receive
/// task runs on another worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_packets_sent_over_udp_reach_subscribers_on_the_loop_thread() {
    let registry = Registry::new();
    let receiver = receiver(&registry).await;
    let threads: Arc<Mutex<Vec<std::thread::ThreadId>>> = Arc::default();
    let (got, callback) = collector();
    let pushes = Pushes::new();
    let push = pushing(&pushes);
    let seen = Arc::clone(&threads);
    receiver.subscribe(
        7,
        Arc::new(move |u: &UniverseUpdate, batch: &mut PushBatch| {
            seen.lock().unwrap().push(std::thread::current().id());
            callback(u, batch);
            push(u, batch);
        }),
    );
    let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = loopback(&receiver);
    tx.send_to(&data(7, 1), addr).unwrap();
    tx.send_to(&data(8, 1), addr).unwrap();
    until(|| !pushes.batches().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_ne!(
        *threads.lock().unwrap(),
        vec![std::thread::current().id()],
        "the receive task calls the subscriber"
    );
    let update = got.lock().unwrap()[0].clone();
    assert_eq!(update.universe, 7);
    assert_eq!(update.slots, Some(vec![0x10, 0x20, 0x30]));
    assert_eq!(update.counter.value(), 1);
    assert_eq!(update.source.cid, OTHER_CID);
    let batches = pushes.batches();
    assert_eq!(batches.len(), 1, "universe 8 has no subscriber");
    assert_eq!(batches[0][0].0, "u7");
    registry.close_all().await;
}

#[test]
fn a_sync_release_is_pushed_whole_in_one_batch() {
    let (receiver, _) = detached();
    let pushes = Pushes::new();
    receiver.subscribe(1, pushing(&pushes));
    receiver.subscribe(2, pushing(&pushes));
    receiver.on_packet(sync(OTHER_CID, 0), 0.0);
    receiver.deliver();
    receiver.on_packet(synced(1, 0, &[1], 500), 0.01);
    receiver.deliver();
    receiver.on_packet(synced(2, 0, &[2], 500), 0.01);
    receiver.deliver();
    assert!(pushes.batches().is_empty(), "held for the sync");
    receiver.on_packet(sync(OTHER_CID, 1), 0.02);
    receiver.deliver();
    let batches: Vec<Vec<String>> = pushes
        .batches()
        .into_iter()
        .map(|b| b.into_iter().map(|(port, _)| port).collect())
        .collect();
    assert_eq!(batches, vec![vec!["u1", "u2"]]);
}

#[tokio::test]
async fn on_linux_the_receive_socket_binds_the_wildcard_and_bind_names_the_interface() {
    let registry = Registry::new();
    let receiver = receiver(&registry).await;
    let ip = receiver.local_addr().unwrap().ip();
    if cfg!(target_os = "linux") {
        assert!(
            ip.is_unspecified(),
            "a socket bound to 127.0.0.1 hears no multicast on Linux"
        );
    } else {
        assert_eq!(ip.to_string(), "127.0.0.1");
    }
    registry.close_all().await;
}

/// The receiver's port on loopback.
fn loopback(receiver: &SacnReceiver) -> std::net::SocketAddr {
    std::net::SocketAddr::from(([127, 0, 0, 1], receiver.local_addr().unwrap().port()))
}

#[tokio::test]
async fn test_identical_packets_each_advance_the_counter() {
    let registry = Registry::new();
    let receiver = receiver(&registry).await;
    let (got, callback) = collector();
    receiver.subscribe(1, callback);
    for sequence in 0..3 {
        feed(&receiver, &data(1, sequence), 0.0);
    }
    let counters: Vec<u64> = got
        .lock()
        .unwrap()
        .iter()
        .map(|u| u.counter.value())
        .collect();
    assert_eq!(counters, vec![1, 2, 3]);
    registry.close_all().await;
}

#[tokio::test]
async fn test_a_stream_termination_is_reported_once_and_does_not_advance_the_counter() {
    let registry = Registry::new();
    let receiver = receiver(&registry).await;
    let (got, callback) = collector();
    receiver.subscribe(1, callback);
    feed(&receiver, &data(1, 0), 0.0);
    for sequence in 1..=3 {
        feed(
            &receiver,
            &packet(1, sequence, &[0x10, 0x20, 0x30], OTHER_CID, true),
            0.0,
        );
    }
    let seen: Vec<(bool, Option<Vec<u8>>, u64)> = got
        .lock()
        .unwrap()
        .iter()
        .map(|u| (u.terminated, u.slots.clone(), u.counter.value()))
        .collect();
    assert_eq!(
        seen,
        vec![(false, Some(vec![0x10, 0x20, 0x30]), 1), (true, None, 1)]
    );
    registry.close_all().await;
}

#[tokio::test]
async fn test_packets_carrying_the_runtimes_own_cid_are_dropped() {
    let registry = Registry::new();
    let receiver = receiver(&registry).await;
    let (got, callback) = collector();
    receiver.subscribe(1, callback);
    feed(&receiver, &packet(1, 0, &[1], receiver.cid(), false), 0.0);
    feed(&receiver, &data(1, 0), 0.0);
    let cids: Vec<Cid> = got.lock().unwrap().iter().map(|u| u.source.cid).collect();
    assert_eq!(cids, vec![OTHER_CID]);
    registry.close_all().await;
}

#[tokio::test]
async fn test_the_cid_is_one_per_runtime() {
    let registry = Registry::new();
    let a = receiver(&registry).await;
    let b = keep(held_receiver(&registry, "127.0.0.2").await);
    assert_eq!(a.cid(), b.cid());
    assert_eq!(a.cid()[6] >> 4, 4, "a UUID4");
    assert!(registry.is_open(&cid_key()));
    registry.close_all().await;
}

#[tokio::test]
async fn test_the_first_subscriber_joins_the_group_and_the_last_leaves() {
    let registry = Registry::new();
    let receiver = receiver(&registry).await;
    let calls = with_calls(&receiver);
    let noop: UpdateCallback = Arc::new(|_, _| {});
    let a = receiver.subscribe(258, Arc::clone(&noop));
    let b = receiver.subscribe(258, Arc::clone(&noop));
    let zero = receiver.subscribe(0, noop);
    receiver.unsubscribe(a);
    receiver.unsubscribe(a);
    assert_eq!(calls.log(), vec!["join 239.255.1.2"]);
    receiver.unsubscribe(b);
    receiver.unsubscribe(zero);
    assert_eq!(calls.log(), vec!["join 239.255.1.2"]);
    registry.end_tick(&TICK);
    // The end of the tick wakes the receive task, which leaves the group
    until(|| calls.log().len() == 2).await;
    assert_eq!(calls.log(), vec!["join 239.255.1.2", "leave 239.255.1.2"]);
    registry.close_all().await;
}

#[tokio::test]
async fn test_a_failed_join_warns_and_unicast_still_arrives() {
    let registry = Registry::new();
    let receiver = receiver(&registry).await;
    let calls = with_calls(&receiver);
    calls.fail.lock().unwrap().push("239.255.0.3".into());
    let (got, callback) = collector();
    receiver.subscribe(3, callback);
    assert!(!receiver.joined(3));
    let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
    tx.send_to(&data(3, 1), loopback(&receiver)).unwrap();
    until(|| {
        receiver.deliver();
        !got.lock().unwrap().is_empty()
    })
    .await;
    registry.close_all().await;
}

#[tokio::test]
async fn test_hostile_packets_do_not_end_the_receive_thread() {
    let registry = Registry::new();
    let receiver = receiver(&registry).await;
    let (got, callback) = collector();
    receiver.subscribe(1, callback);
    let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = loopback(&receiver);
    for junk in [
        vec![],
        vec![0u8; 10],
        vec![0xffu8; 700],
        data(1, 1)[..60].to_vec(),
    ] {
        tx.send_to(&junk, addr).unwrap();
    }
    tx.send_to(&data(1, 1), addr).unwrap();
    until(|| {
        receiver.deliver();
        !got.lock().unwrap().is_empty()
    })
    .await;
    assert!(receiver.is_receiving());
    registry.close_all().await;
}

#[tokio::test]
async fn test_closing_stops_the_thread_and_closes_the_socket() {
    let registry = Registry::new();
    let held = held_receiver(&registry, "127.0.0.1").await;
    let receiver = Arc::clone(held.get());
    let addr = loopback(&receiver);
    held.release().await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!receiver.is_receiving());
    assert!(!registry.is_open(&cid_key()), "the CID is released with it");
    // The port is free again: nothing holds the socket
    drop(receiver);
    tokio::time::sleep(Duration::from_millis(20)).await;
    UdpSocket::bind(addr).expect("the socket is closed");
}

// ---- sending ---------------------------------------------------------------------------

/// A datagram and where it went.
type Sent = (Vec<u8>, std::net::SocketAddr);

/// Records what a sender sends; can be told to fail.
#[derive(Clone, Default)]
struct FakeSocket {
    sent: Arc<Mutex<Vec<Sent>>>,
    fail: Arc<Mutex<Option<io::ErrorKind>>>,
}

impl FakeSocket {
    fn sent(&self) -> Vec<Sent> {
        self.sent.lock().unwrap().clone()
    }
    fn clear(&self) {
        self.sent.lock().unwrap().clear();
    }
    fn addresses(&self) -> Vec<String> {
        self.sent().iter().map(|(_, a)| a.to_string()).collect()
    }
}

impl SendSocket for FakeSocket {
    fn send_to(&self, packet: &[u8], addr: SocketAddr) -> io::Result<usize> {
        if let Some(kind) = *self.fail.lock().unwrap() {
            return Err(io::Error::new(kind, "refused"));
        }
        self.sent.lock().unwrap().push((packet.to_vec(), addr));
        Ok(packet.len())
    }
    fn set_multicast_ttl(&self, _ttl: u32) -> io::Result<()> {
        Ok(())
    }
}

async fn held_output(
    registry: &Arc<Registry>,
    universe: u16,
    destination: Option<&str>,
) -> Held<SacnOutput> {
    open_output(&ctx(registry), "127.0.0.1", 0, universe, destination)
        .await
        .unwrap()
}

async fn output(
    registry: &Arc<Registry>,
    universe: u16,
    destination: Option<&str>,
) -> Arc<SacnOutput> {
    keep(held_output(registry, universe, destination).await)
}

async fn fake_held_output(
    registry: &Arc<Registry>,
    universe: u16,
) -> (Held<SacnOutput>, FakeSocket) {
    let output = held_output(registry, universe, None).await;
    let sock = FakeSocket::default();
    output.get().sender().set_socket(Box::new(sock.clone()));
    (output, sock)
}

async fn fake_output(registry: &Arc<Registry>, universe: u16) -> (Arc<SacnOutput>, FakeSocket) {
    let output = output(registry, universe, None).await;
    let sock = FakeSocket::default();
    output.sender().set_socket(Box::new(sock.clone()));
    (output, sock)
}

fn name(source_name: &str) -> Arc<str> {
    source_name.into()
}

/// End the tick, and wait until the sender's task has sent what it published.
async fn tick(registry: &Arc<Registry>, output: &SacnOutput) {
    registry.end_tick(&TICK);
    output.sender().flush().await;
}

#[tokio::test]
async fn test_outputs_on_one_address_share_one_sender_and_one_cid() {
    let registry = Registry::new();
    let (a, _) = fake_output(&registry, 1).await;
    let b = output(&registry, 2, None).await;
    assert!(Arc::ptr_eq(a.sender(), b.sender()));
    let receiver = receiver(&registry).await;
    assert_eq!(receiver.cid(), a.sender().cid());
    registry.close_all().await;
}

#[tokio::test]
async fn test_send_goes_to_the_universes_group_or_the_destination() {
    let registry = Registry::new();
    let (multicast, sock) = fake_output(&registry, 258).await;
    multicast.send(&[1, 2], 100, &name("rasl"), 8, 0).unwrap();
    let unicast = output(&registry, 0, Some("10.0.60.30")).await;
    unicast.send(&[3], 100, &name("rasl"), 8, 0).unwrap();
    tick(&registry, &unicast).await;
    assert_eq!(
        sock.addresses(),
        vec!["239.255.1.2:5568", "10.0.60.30:5568"]
    );
    let frame = protocol::decode(&sock.sent()[0].0).unwrap();
    assert_eq!(
        (frame.universe, frame.slots, frame.sync_address),
        (258, vec![1, 2], 0)
    );
    registry.close_all().await;
}

#[tokio::test]
async fn nothing_is_sent_before_the_end_of_the_tick() {
    let registry = Registry::new();
    let (output, sock) = fake_output(&registry, 1).await;
    output.send(&[1], 100, &name("x"), 8, 0).unwrap();
    output.sender().flush().await;
    assert!(sock.sent().is_empty(), "the pull only stages the packet");
    tick(&registry, &output).await;
    assert_eq!(sock.sent().len(), 1);
    registry.close_all().await;
}

#[tokio::test]
async fn test_sequence_numbers_count_per_output_and_wrap() {
    let registry = Registry::new();
    let (output, sock) = fake_output(&registry, 1).await;
    output.set_sequence(254);
    for _ in 0..3 {
        output.send(&[0], 100, &name("x"), 8, 0).unwrap();
        tick(&registry, &output).await;
    }
    let sequences: Vec<u8> = sock
        .sent()
        .iter()
        .map(|(p, _)| protocol::decode(p).unwrap().sequence)
        .collect();
    assert_eq!(sequences, vec![254, 255, 0]);
    registry.close_all().await;
}

/// The sender's task sends after the tick, so another error reaches the node at its next
/// pull, once; Python's send raised in the pull itself.
#[tokio::test]
async fn test_a_full_buffer_drops_the_packet_and_other_errors_raise() {
    let registry = Registry::new();
    let (output, sock) = fake_output(&registry, 1).await;
    let (counted, counts) = crate::testutil::counting(ctx(&registry));
    output.report(&counted);
    *sock.fail.lock().unwrap() = Some(io::ErrorKind::WouldBlock);
    output.send(&[0], 100, &name("x"), 8, 0).unwrap();
    tick(&registry, &output).await;
    assert_eq!(output.sender().dropped(), 1);
    *sock.fail.lock().unwrap() = Some(io::ErrorKind::NetworkUnreachable);
    output.send(&[0], 100, &name("x"), 8, 0).unwrap();
    tick(&registry, &output).await;
    assert!(output.send(&[0], 100, &name("x"), 8, 0).is_err());
    assert!(
        output.send(&[0], 100, &name("x"), 8, 0).is_ok(),
        "reported once"
    );
    // Four offered: a full buffer, a failure, and two the task has not sent yet
    use rasl_graph::NodeCount;
    assert_eq!(counts.get(NodeCount::FramesOffered), 4);
    assert_eq!(counts.get(NodeCount::FramesSent), 0);
    assert_eq!(counts.get(NodeCount::Problem("sacn_buffer_full")), 1);
    assert_eq!(counts.get(NodeCount::Problem("sacn_send_failed")), 1);
    *sock.fail.lock().unwrap() = None;
    registry.close_all().await;
}

#[tokio::test]
async fn a_reported_failure_does_not_cost_the_next_tick_its_packet_or_sync() {
    let registry = Registry::new();
    let (a, sock) = fake_output(&registry, 1).await;
    let b = output(&registry, 2, None).await;
    *sock.fail.lock().unwrap() = Some(io::ErrorKind::NetworkUnreachable);
    a.send(&[1], 100, &name("x"), 8, 500).unwrap();
    tick(&registry, &a).await;
    *sock.fail.lock().unwrap() = None;
    // The next pull reports the failure, and its packet is staged all the same
    assert!(a.send(&[2], 100, &name("x"), 8, 500).is_err());
    b.send(&[3], 100, &name("x"), 8, 500).unwrap();
    tick(&registry, &a).await;
    let data: Vec<(u16, Vec<u8>)> = sock
        .sent()
        .iter()
        .filter_map(|(p, _)| protocol::decode(p))
        .map(|f| (f.universe, f.slots))
        .collect();
    assert_eq!(data, vec![(1, vec![2]), (2, vec![3])]);
    assert_eq!(syncs_sent(&sock).len(), 1, "the tick's sync goes out");
    registry.close_all().await;
}

#[tokio::test]
async fn a_sender_that_falls_behind_merges_ticks_and_counts_them() {
    let registry = Registry::new();
    let (output, sock) = fake_output(&registry, 1).await;
    let (counted, counts) = crate::testutil::counting(ctx(&registry));
    output.report(&counted);
    // Three ticks published while the current-thread runtime runs no task
    for v in 1..=3 {
        output.send(&[v], 100, &name("x"), 8, 0).unwrap();
        registry.end_tick(&TICK);
    }
    output.send(&[4], 100, &name("x"), 8, 0).unwrap();
    tick(&registry, &output).await;
    let slots: Vec<Vec<u8>> = sock
        .sent()
        .iter()
        .map(|(p, _)| protocol::decode(p).unwrap().slots)
        .collect();
    assert_eq!(
        slots,
        vec![vec![4]],
        "only the newest packet of the output is sent"
    );
    assert_eq!(
        output.sender().dropped(),
        0,
        "the first tick the task sees sets the count"
    );
    for v in 5..=7 {
        output.send(&[v], 100, &name("x"), 8, 0).unwrap();
        registry.end_tick(&TICK);
    }
    output.sender().flush().await;
    assert_eq!(output.sender().dropped(), 2);
    // Of 7 frames: 4 and 7 were sent, the rest replaced before the task saw them
    use rasl_graph::NodeCount;
    assert_eq!(counts.get(NodeCount::FramesOffered), 7);
    assert_eq!(counts.get(NodeCount::FramesSent), 2);
    assert_eq!(counts.get(NodeCount::FramesSkipped), 5);
    registry.close_all().await;
}

#[tokio::test]
async fn a_universe_missing_from_a_newer_tick_still_gets_its_frame() {
    let registry = Registry::new();
    let (a, sock) = fake_output(&registry, 1).await;
    let b = output(&registry, 2, None).await;
    // Ticks published while the current-thread runtime runs no task: b stages only in
    // the first
    a.send(&[1], 100, &name("x"), 8, 7).unwrap();
    b.send(&[10], 100, &name("x"), 8, 7).unwrap();
    registry.end_tick(&TICK);
    a.send(&[2], 100, &name("x"), 8, 7).unwrap();
    tick(&registry, &a).await;
    let sent: Vec<(u16, Vec<u8>)> = sock
        .sent()
        .iter()
        .filter_map(|(p, _)| protocol::decode(p))
        .map(|f| (f.universe, f.slots))
        .collect();
    assert_eq!(sent, vec![(1, vec![2]), (2, vec![10])]);
    assert_eq!(sock.sent().len(), 3, "and one sync after both");
    // Read once: neither is sent again
    a.send(&[3], 100, &name("x"), 8, 7).unwrap();
    tick(&registry, &a).await;
    let universes: Vec<u16> = sock
        .sent()
        .iter()
        .skip(3)
        .filter_map(|(p, _)| protocol::decode(p))
        .map(|f| f.universe)
        .collect();
    assert_eq!(universes, vec![1]);
    registry.close_all().await;
}

#[tokio::test]
async fn a_running_sender_stages_and_publishes_without_allocating() {
    let registry = Registry::new();
    // The runtime's relayed bell: publishing only marks the task, which never runs here
    let (bell, _relay) = rasl_graph::mailbox::Bell::relayed();
    let ctx = ctx(&registry).with_bell(bell);
    let a = keep(open_output(&ctx, "127.0.0.1", 0, 1, None).await.unwrap());
    let b = keep(open_output(&ctx, "127.0.0.1", 0, 2, None).await.unwrap());
    let sender = Arc::clone(a.sender());
    let source = name("x");
    let slots = [7u8; 512];
    let run = |n: usize| {
        for _ in 0..n {
            a.send(&slots, 100, &source, 8, 9).unwrap();
            b.send(&slots, 100, &source, 8, 9).unwrap();
            sender.end_tick(&TICK).unwrap();
        }
    };
    run(1); // the first tick registers the outputs with the task
    let calls = rasl_graph::testing::alloc::allocations(|| run(50));
    assert_eq!(calls, 0);
    registry.close_all().await;
}

#[tokio::test]
async fn test_closing_an_output_sends_three_terminated_packets_once() {
    let registry = Registry::new();
    let (output, sock) = fake_held_output(&registry, 1).await;
    output.get().send(&[5], 120, &name("x"), 8, 0).unwrap();
    tick(&registry, output.get()).await;
    output.release().await;
    let frames: Vec<DataFrame> = sock
        .sent()
        .iter()
        .map(|(p, _)| protocol::decode(p).unwrap())
        .collect();
    assert_eq!(
        frames.iter().map(|f| f.terminated).collect::<Vec<_>>(),
        vec![false, true, true, true]
    );
    assert_eq!(
        frames.iter().map(|f| f.sequence).collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
    assert_eq!(frames.last().unwrap().priority, 120);
    assert_eq!(
        registry.open_count(),
        0,
        "the sender and CID closed with it"
    );
}

#[tokio::test]
async fn data_published_after_the_termination_is_not_sent() {
    let registry = Registry::new();
    let (output, sock) = fake_held_output(&registry, 1).await;
    let keep_sender = Arc::clone(output.get().sender());
    output.get().send(&[5], 120, &name("x"), 8, 0).unwrap();
    tick(&registry, output.get()).await;
    let late = Arc::clone(output.get());
    late.terminate();
    late.send(&[6], 120, &name("x"), 8, 0).unwrap();
    registry.end_tick(&TICK);
    keep_sender.flush().await;
    let terminated: Vec<bool> = sock
        .sent()
        .iter()
        .map(|(p, _)| protocol::decode(p).unwrap().terminated)
        .collect();
    assert_eq!(terminated, vec![false, true, true, true]);
    output.release().await;
}

#[tokio::test]
async fn test_an_output_that_never_sent_terminates_nothing() {
    let registry = Registry::new();
    let (output, sock) = fake_held_output(&registry, 1).await;
    output.release().await;
    assert!(sock.sent().is_empty());
}

#[tokio::test]
async fn test_a_reload_that_keeps_the_universe_sends_no_termination() {
    let registry = Registry::new();
    let (first, sock) = fake_held_output(&registry, 1).await;
    first.get().send(&[5], 100, &name("x"), 8, 0).unwrap();
    tick(&registry, first.get()).await;
    registry.begin_deferring();
    first.release().await;
    let second = output(&registry, 1, None).await;
    registry.end_deferring().await;
    second.send(&[6], 100, &name("x"), 8, 0).unwrap();
    tick(&registry, &second).await;
    let frames: Vec<(bool, u8)> = sock
        .sent()
        .iter()
        .map(|(p, _)| protocol::decode(p).unwrap())
        .map(|f| (f.terminated, f.sequence))
        .collect();
    assert_eq!(frames, vec![(false, 0), (false, 1)]);
    registry.close_all().await;
}

/// The synchronization packets `sock` saw, and where they went.
fn syncs_sent(sock: &FakeSocket) -> Vec<(SyncFrame, SocketAddr)> {
    sock.sent()
        .iter()
        .filter_map(|(p, addr)| protocol::decode_sync(p).map(|f| (f, *addr)))
        .collect()
}

#[tokio::test]
async fn test_end_of_tick_sends_one_sync_per_sync_universe_and_destination() {
    let registry = Registry::new();
    let (a, sock) = fake_output(&registry, 1).await;
    let b = output(&registry, 2, None).await;
    let c = output(&registry, 3, Some("10.0.0.9")).await;
    for o in [&a, &b, &c] {
        o.send(&[1], 100, &name("x"), 8, 500).unwrap();
    }
    tick(&registry, &a).await;
    let decoded: Vec<bool> = sock
        .sent()
        .iter()
        .map(|(p, _)| protocol::decode_sync(p).is_some())
        .collect();
    assert_eq!(
        decoded,
        vec![false, false, false, true, true],
        "the tick's data, then its syncs"
    );
    let syncs = syncs_sent(&sock);
    assert_eq!(
        syncs.iter().map(|(_, a)| a.to_string()).collect::<Vec<_>>(),
        vec!["239.255.1.244:5568", "10.0.0.9:5568"]
    );
    assert!(syncs
        .iter()
        .all(|(f, _)| f.sync_universe == 500 && f.sequence == 0));
    sock.clear();
    tick(&registry, &a).await;
    assert!(sock.sent().is_empty());
    a.send(&[1], 100, &name("x"), 8, 500).unwrap();
    tick(&registry, &a).await;
    assert_eq!(syncs_sent(&sock).last().unwrap().0.sequence, 1);
    registry.close_all().await;
}

#[tokio::test]
async fn test_data_without_a_sync_universe_asks_for_no_sync() {
    let registry = Registry::new();
    let (a, sock) = fake_output(&registry, 1).await;
    a.send(&[1], 100, &name("x"), 8, 0).unwrap();
    tick(&registry, &a).await;
    assert_eq!(sock.sent().len(), 1);
    assert!(syncs_sent(&sock).is_empty());
    registry.close_all().await;
}

#[tokio::test]
async fn test_real_packets_reach_a_receiver_over_loopback() {
    let Ok(rx) = UdpSocket::bind(("127.0.0.1", protocol::E131_PORT)) else {
        eprintln!("port 5568 is in use: skipped");
        return;
    };
    rx.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let registry = Registry::new();
    let output = output(&registry, 9, Some("127.0.0.1")).await;
    output.send(&[7, 8], 100, &name("x"), 8, 0).unwrap();
    tick(&registry, &output).await;
    let mut buf = [0u8; 2048];
    let n = rx.recv(&mut buf).unwrap();
    let frame = protocol::decode(&buf[..n]).unwrap();
    assert_eq!((frame.universe, frame.slots), (9, vec![7, 8]));
    registry.close_all().await;
}

// ---- receiving with synchronization ----------------------------------------------------

fn detached() -> (SacnReceiver, Calls) {
    let calls = Calls::default();
    (
        SacnReceiver::detached("127.0.0.1", [0xAA; 16], Box::new(calls.clone())),
        calls,
    )
}

#[test]
fn test_data_is_delivered_at_once_until_the_source_sends_sync() {
    let (receiver, _) = detached();
    let (got, callback) = collector();
    receiver.subscribe(1, callback);
    receiver.on_packet(synced(1, 0, &[1], 500), 0.0);
    receiver.deliver();
    assert_eq!(
        got.lock()
            .unwrap()
            .iter()
            .map(|u| u.slots.clone())
            .collect::<Vec<_>>(),
        vec![Some(vec![1])]
    );
}

#[test]
fn test_after_a_sync_data_is_held_until_the_next_sync_releases_all_universes() {
    let (receiver, _) = detached();
    let (got, callback) = collector();
    receiver.subscribe(1, Arc::clone(&callback));
    receiver.subscribe(2, callback);
    receiver.on_packet(sync(OTHER_CID, 0), 0.0);
    receiver.deliver();
    receiver.on_packet(synced(1, 0, &[1], 500), 0.01);
    receiver.deliver();
    receiver.on_packet(synced(2, 0, &[2], 500), 0.01);
    receiver.deliver();
    receiver.on_packet(synced(1, 1, &[3], 500), 0.02);
    receiver.deliver();
    assert!(got.lock().unwrap().is_empty());
    receiver.on_packet(sync(OTHER_CID, 1), 0.03);
    receiver.deliver();
    // A jitter buffer schedules the release by the sync packet's sequence number
    assert!(got.lock().unwrap().iter().all(|u| u.release == 1));
    let mut seen: Vec<(u16, Vec<u8>, u64)> = got
        .lock()
        .unwrap()
        .iter()
        .map(|u| (u.universe, u.slots.clone().unwrap(), u.counter.value()))
        .collect();
    seen.sort();
    assert_eq!(seen, vec![(1, vec![3], 2), (2, vec![2], 1)]);
}

#[test]
fn test_when_sync_packets_stop_data_flows_again_after_the_timeout() {
    let (receiver, _) = detached();
    let (got, callback) = collector();
    receiver.subscribe(1, callback);
    receiver.on_packet(sync(OTHER_CID, 0), 0.0);
    receiver.deliver();
    receiver.on_packet(synced(1, 0, &[1], 500), 1.0);
    receiver.deliver();
    assert!(got.lock().unwrap().is_empty());
    receiver.on_packet(synced(1, 1, &[2], 500), 2.6);
    receiver.deliver();
    assert_eq!(
        got.lock()
            .unwrap()
            .iter()
            .map(|u| u.slots.clone())
            .collect::<Vec<_>>(),
        vec![Some(vec![2])]
    );
}

#[test]
fn test_another_sources_sync_does_not_release_data() {
    let (receiver, _) = detached();
    let (got, callback) = collector();
    receiver.subscribe(1, callback);
    receiver.on_packet(sync(OTHER_CID, 0), 0.0);
    receiver.deliver();
    receiver.on_packet(synced(1, 0, &[1], 500), 0.01);
    receiver.deliver();
    receiver.on_packet(sync([0; 16], 0), 0.02);
    receiver.deliver();
    assert!(got.lock().unwrap().is_empty());
}

#[test]
fn test_the_receiver_joins_a_sync_universes_group_when_data_names_it() {
    let (receiver, calls) = detached();
    receiver.subscribe(1, Arc::new(|_, _| {}));
    receiver.on_packet(synced(1, 0, &[1], 500), 0.0);
    receiver.deliver();
    receiver.on_packet(synced(1, 1, &[1], 500), 0.0);
    receiver.deliver();
    assert_eq!(calls.log(), vec!["join 239.255.0.1", "join 239.255.1.244"]);
    receiver.close();
    let mut left = calls.log()[2..].to_vec();
    left.sort();
    assert_eq!(left, vec!["leave 239.255.0.1", "leave 239.255.1.244"]);
}

#[test]
fn test_a_universe_resubscribed_within_a_tick_keeps_its_group_and_arbitration() {
    let (receiver, calls) = detached();
    let (got, callback) = collector();
    let first = receiver.subscribe(1, Arc::clone(&callback));
    receiver.on_packet(Packet::decode(&data(1, 10)).unwrap(), 0.0);
    receiver.deliver();
    receiver.unsubscribe(first);
    receiver.subscribe(1, callback);
    receiver.end_tick(&TICK).unwrap();
    receiver.drop_idle();
    assert_eq!(calls.log(), vec!["join 239.255.0.1"]);
    // The arbiter kept its sequence record: 10 again is out of order
    receiver.on_packet(Packet::decode(&data(1, 10)).unwrap(), 0.1);
    receiver.deliver();
    assert_eq!(got.lock().unwrap().len(), 1);
}

#[test]
fn test_a_universe_nobody_resubscribes_is_left_at_the_end_of_the_tick() {
    let (receiver, calls) = detached();
    let s = receiver.subscribe(1, Arc::new(|_, _| {}));
    receiver.unsubscribe(s);
    assert_eq!(calls.log(), vec!["join 239.255.0.1"]);
    receiver.end_tick(&TICK).unwrap();
    // A detached receiver has no task for the end of the tick to wake
    receiver.drop_idle();
    assert_eq!(calls.log(), vec!["join 239.255.0.1", "leave 239.255.0.1"]);
    assert!(!receiver.arbitrating(1));
}

#[tokio::test]
async fn an_idle_universe_marks_the_receive_task_without_allocating_or_waking_it() {
    let registry = Registry::new();
    // The runtime's relayed bell: the end of the tick only marks the task
    let (bell, relay) = rasl_graph::mailbox::Bell::relayed();
    let ctx = ctx(&registry).with_bell(bell);
    let receiver = keep(open_receiver(&ctx, "127.0.0.1", 0).await.unwrap());
    let calls = with_calls(&receiver);
    let s = receiver.subscribe(1, Arc::new(|_, _| {}));
    receiver.unsubscribe(s);
    // Let the receive task park on its mailbox first
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let allocations = rasl_graph::testing::alloc::allocations(|| receiver.end_tick(&TICK).unwrap());
    assert_eq!(allocations, 0);
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert_eq!(
        calls.log(),
        vec!["join 239.255.0.1"],
        "not woken by the end of the tick"
    );
    relay.wake_marked();
    for _ in 0..100 {
        if calls.log().len() == 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(
        calls.log(),
        vec!["join 239.255.0.1", "leave 239.255.0.1"],
        "woken by the bell, the task left the group"
    );
    registry.close_all().await;
}

#[tokio::test]
async fn test_a_target_is_resolved_once_when_the_output_opens() {
    let registry = Registry::new();
    let output = output(&registry, 1, Some("localhost")).await;
    assert_eq!(output.address(), Some("127.0.0.1".parse().unwrap()));
    registry.close_all().await;
}

#[tokio::test]
async fn test_a_target_that_cannot_be_resolved_names_itself() {
    let registry = Registry::new();
    let error = open_output(&ctx(&registry), "127.0.0.1", 0, 1, Some("10.0.0.300"))
        .await
        .err()
        .unwrap();
    assert!(
        error.0.contains("target '10.0.0.300' cannot be resolved"),
        "{}",
        error.0
    );
}

#[test]
fn test_when_sync_stops_the_other_universes_held_data_is_delivered_not_dropped() {
    let (receiver, _) = detached();
    let (got, callback) = collector();
    receiver.subscribe(1, Arc::clone(&callback));
    receiver.subscribe(2, callback);
    receiver.on_packet(sync(OTHER_CID, 0), 0.0);
    receiver.deliver();
    receiver.on_packet(synced(1, 0, &[1], 500), 0.1);
    receiver.deliver();
    receiver.on_packet(synced(2, 0, &[2], 500), 0.1);
    receiver.deliver();
    assert!(got.lock().unwrap().is_empty());
    receiver.on_packet(synced(1, 1, &[3], 500), 3.0);
    receiver.deliver();
    let mut seen: Vec<(u16, Vec<u8>)> = got
        .lock()
        .unwrap()
        .iter()
        .map(|u| (u.universe, u.slots.clone().unwrap()))
        .collect();
    seen.sort();
    assert_eq!(seen, vec![(1, vec![3]), (2, vec![2])]);
    // One release, the packet's own, so one batch: visible at one tick, as in Python
    let releases: Vec<u8> = got.lock().unwrap().iter().map(|u| u.release).collect();
    assert_eq!(releases, vec![1, 1]);
}

#[test]
fn test_a_failed_sync_join_does_not_stop_a_data_subscription_joining() {
    let (receiver, calls) = detached();
    calls.fail.lock().unwrap().push("239.255.0.5".into());
    receiver.subscribe(1, Arc::new(|_, _| {}));
    receiver.on_packet(synced(1, 0, &[1], 5), 0.0);
    receiver.deliver();
    receiver.on_packet(synced(1, 1, &[1], 5), 0.0);
    receiver.deliver();
    calls.fail.lock().unwrap().clear();
    receiver.subscribe(5, Arc::new(|_, _| {}));
    assert_eq!(
        calls.log(),
        vec!["join 239.255.0.1", "join 239.255.0.5", "join 239.255.0.5"]
    );
    assert!(receiver.joined(5));
}

#[tokio::test]
async fn test_a_sender_whose_socket_cannot_bind_releases_the_cid() {
    let registry = Registry::new();
    assert!(open_output(&ctx(&registry), "10.9.9.9", 0, 1, None)
        .await
        .is_err());
    assert_eq!(registry.open_count(), 0);
}

/// Two nodes on one universe: the second's packet replaces the first's in the same tick,
/// which is a configuration problem and not a slow sender.
#[tokio::test]
async fn two_nodes_on_one_output_are_a_problem_and_not_a_skip() {
    use rasl_graph::NodeCount;
    let registry = Registry::new();
    let (output, sock) = fake_output(&registry, 1).await;
    let (counted, counts) = crate::testutil::counting(ctx(&registry));
    output.report(&counted);
    for v in 1..=3 {
        output.send(&[v], 100, &name("x"), 8, 0).unwrap();
        output.send(&[v + 10], 100, &name("x"), 8, 0).unwrap();
        tick(&registry, &output).await;
    }
    assert_eq!(sock.sent().len(), 3);
    assert_eq!(counts.get(NodeCount::FramesOffered), 6);
    assert_eq!(counts.get(NodeCount::FramesSent), 3);
    assert_eq!(counts.get(NodeCount::FramesSkipped), 0);
    assert_eq!(counts.get(NodeCount::Problem("sacn_output_shared")), 3);
    registry.close_all().await;
}
