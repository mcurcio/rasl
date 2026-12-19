//! SacnUniverse (`tests/devices/sacn/test_universe.py`).
//!
//! Python builds the node from a config and checks warnings through the config loader;
//! here the node is built from its settings, plan warnings run on a small `PlanView`, and
//! resources come from `testutil::Registry`. Tests of config loading, routing and the
//! runtime (`test_dmx_is_the_input_as_a_target_and_the_output_as_a_source`,
//! `TestRawChannelsIntoColor`, `test_the_multiple_hint_suggests_rows_that_really_fit`,
//! `test_a_broken_plan_warnings_hook_is_logged_and_the_config_still_loads`,
//! `test_a_node_wired_both_ways_sends_at_its_own_rate_whatever_reads_its_outputs`,
//! `test_a_colour_of_any_model_is_sent_as_srgb_levels_and_a_plain_matrix_raw`) belong to
//! the graph, config and runtime streams and wait for the integration pass.

use std::collections::BTreeSet;
use std::net::UdpSocket;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ndarray::Array2;
use rasl_graph::testing::TestIo;
use rasl_graph::{ConfigValue, Edge, Node, NodeContext, PlanView, Wiring};
use rasl_signal::{Frame, MatrixPayload, MetaValue, Payload};
use serde_json::json;

use super::{plan_warnings, SacnUniverseConfig, SacnUniverseNode};
use crate::sacn::protocol::{self, Cid, DataOptions};
use crate::sacn::transport::{Packet, SendSocket};
use crate::testutil::{Pushes, Registry, TICK};

const OTHER_CID: Cid = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

fn packet(sequence: u8, slots: &[u8], terminated: bool) -> Packet {
    let options = DataOptions {
        terminated,
        ..Default::default()
    };
    Packet::decode(
        &protocol::encode_data(&OTHER_CID, 1, sequence, 100, "src", slots, options).unwrap(),
    )
    .unwrap()
}

fn free_port() -> u16 {
    UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn node(settings: serde_json::Value) -> SacnUniverseNode {
    let mut settings = settings;
    settings["id"] = json!("u");
    SacnUniverseNode::new(SacnUniverseConfig::parse(&settings).unwrap())
}

fn receiving_node() -> SacnUniverseNode {
    node(json!({"universe": 1, "channels": 6, "bind": "127.0.0.1", "port": free_port()}))
}

/// A context whose pushers record what the node writes to each output.
struct Context {
    ctx: NodeContext,
    pushes: Arc<Pushes>,
}

impl Context {
    fn new(registry: &Arc<Registry>, inputs: &[&str], outputs: &[&str]) -> Self {
        let pushes = Pushes::new();
        let make = Arc::clone(&pushes);
        let wiring = Wiring {
            inputs: inputs
                .iter()
                .map(|s| Arc::from(*s))
                .collect::<BTreeSet<_>>(),
            outputs: outputs
                .iter()
                .map(|s| Arc::from(*s))
                .collect::<BTreeSet<_>>(),
        };
        let ctx = NodeContext::new(
            "u",
            registry.as_resources(),
            wiring,
            |_| {},
            move |port: &str| Some(make.pusher(port)),
        );
        Self { ctx, pushes }
    }

    fn on(&self, port: &str) -> Vec<Payload> {
        self.pushes
            .frames()
            .iter()
            .filter(|(n, _)| n == port)
            .map(|(_, f)| f.payload().clone())
            .collect()
    }
}

#[tokio::test]
async fn test_with_nothing_wired_it_opens_nothing() {
    let registry = Registry::new();
    let mut n = receiving_node();
    let c = Context::new(&registry, &[], &[]);
    n.start(&c.ctx).await.unwrap();
    assert_eq!(registry.open_count(), 0);
    n.stop(&c.ctx).await.unwrap();
}

#[tokio::test]
async fn test_a_wired_output_opens_the_receiver_and_writes_raw_channels() {
    let registry = Registry::new();
    let mut n = receiving_node();
    let c = Context::new(&registry, &[], &["dmx"]);
    n.start(&c.ctx).await.unwrap();
    n.receiver()
        .unwrap()
        .on_packet(packet(0, &[255, 0, 51], false), 0.0);
    n.receiver().unwrap().deliver();
    let dmx = c.on("dmx");
    let values = dmx[0].as_matrix().unwrap().data().clone();
    assert_eq!(values.dim(), (6, 1));
    assert_eq!(
        values.column(0).to_vec(),
        vec![1.0, 0.0, 0.2, 0.0, 0.0, 0.0]
    );
    assert_eq!(
        c.on("count")
            .iter()
            .map(|p| p.as_counter().unwrap().value())
            .collect::<Vec<_>>(),
        vec![0, 1],
        "the count at the start, then the packet's"
    );
    assert_eq!(
        c.on("terminated")[0].as_matrix().unwrap().flatten(),
        vec![0.0]
    );
    let frames = c.pushes.frames();
    let (_, frame) = frames.iter().find(|(n, _)| n == "dmx").unwrap();
    assert_eq!(frame.topic(), "sacn.universe.1");
    let hex: String = OTHER_CID.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        frame.metadata()[&Arc::from("sourceCid")],
        MetaValue::Str(hex.into())
    );
    assert_eq!(
        frame.metadata()[&Arc::from("sourceName")],
        MetaValue::Str("src".into())
    );
    n.stop(&c.ctx).await.unwrap();
    assert_eq!(registry.open_count(), 0, "its release closed the receiver");
}

#[tokio::test]
async fn test_identical_packets_advance_count_and_terminated_flips_and_resumes() {
    let registry = Registry::new();
    let mut n = receiving_node();
    let c = Context::new(&registry, &[], &["count", "terminated"]);
    n.start(&c.ctx).await.unwrap();
    let receiver = Arc::clone(n.receiver().unwrap());
    receiver.on_packet(packet(0, &[1], false), 0.0);
    receiver.deliver();
    receiver.on_packet(packet(1, &[1], false), 0.0);
    receiver.deliver();
    receiver.on_packet(packet(2, &[1], true), 0.0);
    receiver.deliver();
    receiver.on_packet(packet(10, &[2], false), 0.0);
    receiver.deliver();
    assert_eq!(
        c.on("count")
            .iter()
            .map(|p| p.as_counter().unwrap().value())
            .collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
    let flags: Vec<f32> = c
        .on("terminated")
        .iter()
        .map(|p| p.as_matrix().unwrap().flatten()[0])
        .collect();
    assert_eq!(flags, vec![0.0, 1.0, 0.0]);
    assert!(c
        .on("terminated")
        .iter()
        .all(|p| p.payload_type().class_name == "BoolPayload"));
    n.stop(&c.ctx).await.unwrap();
}

#[tokio::test]
async fn test_a_stopped_node_writes_nothing() {
    let registry = Registry::new();
    let port = free_port();
    let settings = json!({"universe": 1, "channels": 6, "bind": "127.0.0.1", "port": port});
    let mut stopped = node(settings.clone());
    let mut keeper = node(settings);
    let c = Context::new(&registry, &[], &["dmx"]);
    let other = Context::new(&registry, &[], &["dmx"]);
    stopped.start(&c.ctx).await.unwrap();
    keeper.start(&other.ctx).await.unwrap();
    let receiver = Arc::clone(stopped.receiver().unwrap());
    stopped.stop(&c.ctx).await.unwrap();
    receiver.on_packet(packet(0, &[1], false), 0.0);
    receiver.deliver();
    assert_eq!(other.on("dmx").len(), 1);
    assert!(c.on("dmx").is_empty());
    keeper.stop(&other.ctx).await.unwrap();
}

#[tokio::test]
async fn test_count_frames_name_the_receivers_count_kept_across_a_restart_new_when_reopened() {
    let registry = Registry::new();
    let port = free_port();
    let settings = json!({"universe": 1, "channels": 6, "bind": "127.0.0.1", "port": port});
    let sources = |c: &Context| -> Vec<(u64, rasl_signal::CountSource)> {
        c.on("count")
            .iter()
            .map(|p| p.as_counter().unwrap())
            .map(|c| (c.value(), c.source()))
            .collect()
    };
    let send = |n: &SacnUniverseNode, sequence: u8| {
        let receiver = Arc::clone(n.receiver().unwrap());
        receiver.on_packet(packet(sequence, &[1], false), 0.0);
        receiver.deliver();
    };
    // A restart, make-before-break: the receiver stays open, and so does its count
    let mut old = node(settings.clone());
    let a = Context::new(&registry, &[], &["count"]);
    old.start(&a.ctx).await.unwrap();
    send(&old, 0);
    let mut new = node(settings.clone());
    let b = Context::new(&registry, &[], &["count"]);
    new.start(&b.ctx).await.unwrap();
    old.stop(&a.ctx).await.unwrap();
    send(&new, 1);
    let (before, after) = (sources(&a), sources(&b));
    assert_eq!(before.iter().map(|c| c.0).collect::<Vec<_>>(), vec![0, 1]);
    assert_eq!(
        after.iter().map(|c| c.0).collect::<Vec<_>>(),
        vec![1, 2],
        "one count, written at the new node's start"
    );
    assert!(
        before.iter().chain(&after).all(|c| c.1 == before[0].1),
        "one source"
    );
    new.stop(&b.ctx).await.unwrap();
    // The receiver closed; reopened, its count starts at 0 again, of a new source
    let mut reopened = node(settings);
    let c = Context::new(&registry, &[], &["count"]);
    reopened.start(&c.ctx).await.unwrap();
    send(&reopened, 2);
    let again = sources(&c);
    assert_eq!(again.iter().map(|c| c.0).collect::<Vec<_>>(), vec![0, 1]);
    assert_ne!(again[0].1, after[0].1, "a restarted count is a new source");
    reopened.stop(&c.ctx).await.unwrap();
}

#[tokio::test]
async fn test_a_reader_across_a_restart_counts_the_next_packet_once() {
    let registry = Registry::new();
    let port = free_port();
    let settings = json!({"universe": 1, "channels": 6, "bind": "127.0.0.1", "port": port});
    // What a reader of the node's `count` slot reads at a pull: its latest frame
    let latest = |c: &Context| c.on("count").last().map(|p| *p.as_counter().unwrap());
    let send = |n: &SacnUniverseNode, sequence: u8| {
        let receiver = Arc::clone(n.receiver().unwrap());
        receiver.on_packet(packet(sequence, &[1], false), 0.0);
        receiver.deliver();
    };
    let mut reader = rasl_signal::CountReader::default();
    let mut old = node(settings.clone());
    let a = Context::new(&registry, &[], &["count"]);
    old.start(&a.ctx).await.unwrap();
    assert_eq!(reader.read(latest(&a)), 0, "a first reading");
    send(&old, 0);
    assert_eq!(reader.read(latest(&a)), 1);
    // A restart, make-before-break; the reader now reads the new node's slot
    let mut new = node(settings);
    let b = Context::new(&registry, &[], &["count"]);
    new.start(&b.ctx).await.unwrap();
    old.stop(&a.ctx).await.unwrap();
    assert_eq!(
        reader.read(latest(&b)),
        0,
        "the count it had, of its source"
    );
    send(&new, 1);
    assert_eq!(reader.read(latest(&b)), 1, "the next packet is one step");
    new.stop(&b.ctx).await.unwrap();
}

#[test]
fn test_its_ports_are_dmx_in_and_dmx_count_and_terminated_out() {
    let n = receiving_node();
    assert_eq!(
        n.outputs().names().collect::<Vec<_>>(),
        vec!["dmx", "count", "terminated"]
    );
    assert_eq!(n.inputs().names().collect::<Vec<_>>(), vec!["dmx"]);
    assert_eq!(n.outputs().get_default().unwrap().0, "dmx");
}

// ---- sending ---------------------------------------------------------------------------

/// A datagram and where it went.
type Sent = (Vec<u8>, std::net::SocketAddr);

#[derive(Clone, Default)]
struct FakeSocket {
    sent: Arc<Mutex<Vec<Sent>>>,
}

impl SendSocket for FakeSocket {
    fn send_to(&self, packet: &[u8], addr: std::net::SocketAddr) -> std::io::Result<usize> {
        self.sent.lock().unwrap().push((packet.to_vec(), addr));
        Ok(packet.len())
    }
    fn set_multicast_ttl(&self, _ttl: u32) -> std::io::Result<()> {
        Ok(())
    }
}

fn feed(io: &mut TestIo, rows: usize, cols: usize, values: &[f32]) {
    let m = MatrixPayload::new(Array2::from_shape_vec((rows, cols), values.to_vec()).unwrap());
    io.set("dmx", Frame::new("t", 0.0, m));
}

#[tokio::test]
async fn test_a_wired_input_opens_only_the_output_and_sends_encoded_slots() {
    let registry = Registry::new();
    let mut n = node(json!({"universe": 3, "channels": 4}));
    let c = Context::new(&registry, &["dmx"], &[]);
    n.start(&c.ctx).await.unwrap();
    assert!(n.receiver().is_none());
    let sock = FakeSocket::default();
    n.output()
        .unwrap()
        .sender()
        .set_socket(Box::new(sock.clone()));
    let sender = Arc::clone(n.output().unwrap().sender());
    let mut io = TestIo::for_node(&n);
    rasl_graph::testing::pull(&mut n, &TICK, &mut io).unwrap();
    registry.end_tick(&TICK);
    sender.flush().await;
    assert!(
        sock.sent.lock().unwrap().is_empty(),
        "nothing before the first frame"
    );
    feed(&mut io, 4, 2, &[1.0, 0.5, -1.0, 2.0, 0.2, 0.0, 0.9, 0.9]);
    rasl_graph::testing::pull(&mut n, &TICK, &mut io).unwrap();
    registry.end_tick(&TICK);
    sender.flush().await;
    let (raw, addr) = sock.sent.lock().unwrap()[0].clone();
    assert_eq!(addr.to_string(), "239.255.0.3:5568");
    assert_eq!(
        protocol::decode(&raw).unwrap().slots,
        vec![255, 127, 0, 255]
    );
    feed(&mut io, 1, 1, &[1.0]);
    rasl_graph::testing::pull(&mut n, &TICK, &mut io).unwrap();
    registry.end_tick(&TICK);
    sender.flush().await;
    assert_eq!(
        protocol::decode(&sock.sent.lock().unwrap()[1].0)
            .unwrap()
            .slots,
        vec![255, 0, 0, 0]
    );
    n.stop(&c.ctx).await.unwrap();
    let terminated: Vec<bool> = sock.sent.lock().unwrap()[2..]
        .iter()
        .map(|(p, _)| protocol::decode(p).unwrap().terminated)
        .collect();
    assert_eq!(terminated, vec![true, true, true]);
}

#[tokio::test]
async fn test_both_directions_open_both() {
    let registry = Registry::new();
    let mut n = receiving_node();
    let c = Context::new(&registry, &["dmx"], &["dmx"]);
    n.start(&c.ctx).await.unwrap();
    assert!(n.output().is_some() && n.receiver().is_some());
    n.stop(&c.ctx).await.unwrap();
    assert_eq!(registry.open_count(), 0);
}

fn wiring(inputs: &[&str], outputs: &[&str]) -> Wiring {
    Wiring {
        inputs: inputs.iter().map(|s| Arc::from(*s)).collect(),
        outputs: outputs.iter().map(|s| Arc::from(*s)).collect(),
    }
}

#[test]
fn test_it_drives_the_graph_only_when_it_sends() {
    let n = node(json!({"universe": 1, "fps": "20hz"}));
    assert_eq!(n.pull_rate(&wiring(&["dmx"], &[])), Some(20.0));
    assert_eq!(n.pull_rate(&wiring(&[], &["dmx"])), None);
    assert_eq!(
        node(json!({"universe": 1})).pull_rate(&wiring(&["dmx"], &[])),
        Some(40.0)
    );
}

#[test]
fn test_fps_outside_1_to_1000_hz_is_refused() {
    for fps in ["0.5hz", "1001hz"] {
        let e =
            SacnUniverseConfig::parse(&json!({"id": "u", "universe": 1, "fps": fps})).unwrap_err();
        assert!(
            e.message.contains("between 1hz and 1000hz"),
            "{}",
            e.message
        );
        assert!(e.message.contains(&format!("(got {fps})")), "{}", e.message);
    }
}

#[test]
fn test_sending_universe_0_needs_a_target() {
    let into_dmx = [Edge::new("s", "out", "u", "dmx")];
    let error = node(json!({"universe": 0}))
        .validate_connections(&into_dmx)
        .unwrap_err();
    assert!(error.contains("target"), "{error}");
    node(json!({"universe": 0, "target": "10.0.0.2"}))
        .validate_connections(&into_dmx)
        .unwrap();
    node(json!({"universe": 0}))
        .validate_connections(&[])
        .unwrap();
}

#[test]
fn test_a_source_name_longer_than_63_bytes_is_refused() {
    let e = SacnUniverseConfig::parse(
        &json!({"id": "u", "universe": 1, "source_name": "é".repeat(32)}),
    )
    .unwrap_err();
    assert!(e.message.contains("63 bytes"), "{}", e.message);
}

#[test]
fn settings_out_of_range_are_refused_with_pydantics_words() {
    let e = SacnUniverseConfig::parse(&json!({"id": "u", "universe": 64000})).unwrap_err();
    assert_eq!(
        (e.field.as_deref(), e.message.as_str()),
        (
            Some("universe"),
            "Input should be less than or equal to 63999"
        )
    );
    let e =
        SacnUniverseConfig::parse(&json!({"id": "u", "universe": 1, "channels": 0})).unwrap_err();
    assert_eq!(e.message, "Input should be greater than or equal to 1");
}

// ---- plan warnings ----------------------------------------------------------------------

/// A plan as the config loader would build it: SineSource-like sources are SacnUniverse
/// receivers here, since only device types are linked into this crate's tests.
struct Plan {
    nodes: Vec<(String, String, ConfigValue)>,
    edges: Vec<Edge>,
}

impl Plan {
    fn new() -> Self {
        Self {
            nodes: Vec::new(),
            edges: Vec::new(),
        }
    }
    fn node(mut self, id: &str, settings: serde_json::Value) -> Self {
        let mut settings = settings;
        settings["id"] = json!(id);
        self.nodes
            .push((id.into(), "SacnUniverseNode".into(), settings));
        self
    }
    fn connect(mut self, source: &str, target: &str) -> Self {
        self.edges.push(Edge::new(source, "dmx", target, "dmx"));
        self
    }
    /// A source of 4 values feeding each listed node (`s` in Python's configs).
    fn fed(self, targets: &[&str]) -> Self {
        let mut plan = self.node("s", json!({"universe": 60000, "channels": 4}));
        for t in targets {
            plan = plan.connect("s", t);
        }
        plan
    }
    fn messages(&self) -> Vec<String> {
        let ids: Vec<&str> = self.nodes.iter().map(|(id, _, _)| id.as_str()).collect();
        plan_warnings(self, &ids)
            .into_iter()
            .map(|w| format!("{}: {}", w.code, w.message))
            .collect()
    }
}

impl PlanView for Plan {
    fn node_ids(&self) -> Vec<&str> {
        self.nodes.iter().map(|(id, _, _)| id.as_str()).collect()
    }
    fn node_type(&self, node_id: &str) -> Option<&str> {
        self.nodes
            .iter()
            .find(|(id, _, _)| id == node_id)
            .map(|(_, t, _)| t.as_str())
    }
    fn node_config(&self, node_id: &str) -> Option<&ConfigValue> {
        self.nodes
            .iter()
            .find(|(id, _, _)| id == node_id)
            .map(|(_, _, c)| c)
    }
    fn edges(&self) -> &[Edge] {
        &self.edges
    }
}

/// The warnings, without the source's own (it receives universe 60000 and sends nothing).
fn details(plan: &Plan) -> Vec<String> {
    plan.messages()
        .into_iter()
        .filter(|m| !m.contains("'s'"))
        .collect()
}

#[test]
fn test_two_nodes_sending_one_universe_load_with_a_warning() {
    let plan = Plan::new()
        .node("a", json!({"universe": 5}))
        .node("b", json!({"universe": 5}))
        .node("c", json!({"universe": 5, "target": "10.0.0.2"}))
        .fed(&["a", "b", "c"]);
    let details = details(&plan);
    assert_eq!(details.len(), 1, "{details:?}");
    assert!(
        details[0].contains("rasl/sacn-duplicate")
            && details[0].contains("'b' and 'a' both send universe 5")
    );
}

#[test]
fn test_sync_groups_warn_when_rates_rarely_share_a_tick() {
    for ((a, b), warned) in [
        ((40, 40), false),
        ((40, 20), false),
        ((40, 10), false),
        ((40, 30), true),
    ] {
        let plan = Plan::new()
            .node(
                "a",
                json!({"universe": 1, "sync": 9, "fps": format!("{a}hz")}),
            )
            .node(
                "b",
                json!({"universe": 2, "sync": 9, "fps": format!("{b}hz")}),
            )
            .fed(&["a", "b"]);
        let found: Vec<String> = details(&plan)
            .into_iter()
            .filter(|d| d.contains("rasl/sacn-sync-rate"))
            .collect();
        assert_eq!(!found.is_empty(), warned, "{a} {b}: {found:?}");
        if warned {
            assert!(
                found[0].contains("('a' at 40 Hz, 'b' at 30 Hz)"),
                "{}",
                found[0]
            );
        }
    }
}

#[test]
fn test_two_senders_of_one_universe_warn_even_from_different_local_ports() {
    let plan = Plan::new()
        .node("a", json!({"universe": 5}))
        .node("b", json!({"universe": 5, "send_port": 46001}))
        .fed(&["a", "b"]);
    assert!(details(&plan)
        .iter()
        .any(|d| d.contains("rasl/sacn-duplicate")));
}

#[test]
fn test_send_settings_on_a_node_that_only_receives() {
    let mut plan = Plan::new().node(
        "u",
        json!({"universe": 1, "target": "10.0.0.2", "priority": 150}),
    );
    plan.edges.push(Edge::new("u", "dmx", "c", "input"));
    assert!(plan
        .messages()
        .iter()
        .any(|d| d.contains("rasl/sacn-send-settings") && d.contains("priority, target")));
}

#[test]
fn test_receiving_a_universe_this_rasl_sends() {
    let mut plan = Plan::new()
        .node("out", json!({"universe": 7}))
        .node("back", json!({"universe": 7}))
        .fed(&["out"]);
    plan.edges.push(Edge::new("back", "dmx", "c", "input"));
    assert!(details(&plan)
        .iter()
        .any(|d| d.contains("rasl/sacn-own-universe") && d.contains("'out' sends")));
}

#[test]
fn test_more_values_than_channels() {
    let plan = Plan::new()
        .node("src", json!({"universe": 1, "channels": 30}))
        .node("out", json!({"universe": 2, "channels": 20}))
        .connect("src", "out");
    assert!(plan
        .messages()
        .iter()
        .any(|d| d.contains("rasl/sacn-truncated") && d.contains("fed 30 values but sends 20")));
}

#[test]
fn test_a_plain_receiver_and_a_plain_sender_warn_nothing() {
    let plan = Plan::new()
        .node("a", json!({"universe": 1, "channels": 6}))
        .node("b", json!({"universe": 2, "channels": 6}))
        .connect("a", "b");
    assert_eq!(plan.messages(), Vec::<String>::new());
}

#[tokio::test]
async fn test_a_start_that_fails_partway_gives_back_what_it_acquired() {
    let blocker = UdpSocket::bind("0.0.0.0:0").unwrap();
    let port = blocker.local_addr().unwrap().port();
    let registry = Registry::new();
    let mut n = node(json!({"universe": 1, "bind": "127.0.0.1", "port": port}));
    let c = Context::new(&registry, &["dmx"], &["dmx"]);
    // SO_REUSEADDR lets a UDP bind share a port on some systems; only check the rollback
    // when the bind really fails
    if n.start(&c.ctx).await.is_err() {
        assert!(n.output().is_none() && n.receiver().is_none());
        assert_eq!(registry.open_count(), 0);
    } else {
        n.stop(&c.ctx).await.unwrap();
    }
}

#[tokio::test]
async fn test_end_to_end_two_synchronized_universes_send_data_then_one_sync_per_tick() {
    let Ok(rx) = UdpSocket::bind(("127.0.0.1", protocol::E131_PORT)) else {
        eprintln!("port 5568 is in use: skipped");
        return;
    };
    let registry = Registry::new();
    let settings = |u: u16| json!({"universe": u, "target": "127.0.0.1", "sync": 9, "fps": "20hz", "channels": 6});
    let mut a = node(settings(1));
    let mut b = node(settings(2));
    let ca = Context::new(&registry, &["dmx"], &[]);
    let cb = Context::new(&registry, &["dmx"], &[]);
    a.start(&ca.ctx).await.unwrap();
    b.start(&cb.ctx).await.unwrap();
    let mut io = TestIo::for_node(&a);
    feed(&mut io, 6, 1, &[0.5; 6]);
    for _ in 0..2 {
        rasl_graph::testing::pull(&mut a, &TICK, &mut io).unwrap();
        rasl_graph::testing::pull(&mut b, &TICK, &mut io).unwrap();
        registry.end_tick(&TICK);
        // A tick lasts 50 ms; the sender's task sends long before the next one
        a.output().unwrap().sender().flush().await;
    }
    a.stop(&ca.ctx).await.unwrap();
    b.stop(&cb.ctx).await.unwrap();
    std::thread::sleep(Duration::from_millis(30));
    rx.set_nonblocking(true).unwrap();
    let mut kinds = Vec::new();
    let mut buf = [0u8; 2048];
    while let Ok(n) = rx.recv(&mut buf) {
        // Only this test's universes: another test may send to 5568 at the same time
        kinds.push(match Packet::decode(&buf[..n]).unwrap() {
            Packet::Data(d) if d.universe > 2 => continue,
            Packet::Sync(s) => format!("sync {}", s.sync_universe),
            Packet::Data(d) if d.terminated => format!("end {}", d.universe),
            Packet::Data(d) => format!("data {}", d.universe),
        });
    }
    let ticks: Vec<&String> = kinds.iter().filter(|k| !k.starts_with("end")).collect();
    assert_eq!(
        ticks,
        vec!["data 1", "data 2", "sync 9", "data 1", "data 2", "sync 9"]
    );
    assert_eq!(kinds.iter().filter(|k| *k == "end 1").count(), 3);
    assert_eq!(kinds.iter().filter(|k| *k == "end 2").count(), 3);
}

#[test]
fn a_setting_written_as_null_is_refused_except_target() {
    assert!(
        SacnUniverseConfig::parse(&json!({"id": "u", "universe": 1, "channels": null})).is_err()
    );
    assert!(SacnUniverseConfig::parse(&json!({"id": "u", "universe": 1, "target": null})).is_ok());
}
