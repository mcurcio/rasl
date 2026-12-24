//! Device tests that need a config: built from config text, checked when the config loads, or
//! run by the runtime. Ports of the config-level tests of `tests/devices/ddp/test_sink.py` and
//! `tests/devices/sacn/test_universe.py` (bead rasl-d6a); the node-level tests of those files
//! are in rasl-devices.
//!
//! The runs go through `rasl_devices::net`'s offline network, which is process-wide, so every
//! test here that opens a device holds [`NET`].

use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ndarray::{array, concatenate, Array2, Axis};
use rasl_color::{convert, Model};
use rasl_config::parse_config;
use rasl_devices::ddp::{DDP_HEADER_LEN, DDP_PORT};
use rasl_devices::net::{self, Offline, PacketTap};
use rasl_devices::sacn::protocol;
use rasl_graph::PlanView;
use rasl_runtime::Ticker;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

// The node crates register their types through `inventory`, which only links a crate that is
// named.
use rasl_nodes as _;

mod pictures;
use pictures::{data, inline_runtime, key};

/// Held by every test that opens a device: the offline network is process-wide.
static NET: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A packet sent while offline: its destination and bytes.
type Packet = (SocketAddr, Vec<u8>);

/// Keeps every packet sent while offline.
#[derive(Default, Clone)]
struct Sent(Arc<Mutex<Vec<Packet>>>);

impl PacketTap for Sent {
    fn sent(&self, _proto: &'static str, dest: SocketAddr, data: &[u8]) {
        self.0.lock().expect("sent").push((dest, data.to_vec()));
    }
}

/// Puts the process back on the network when a test ends, even when it fails.
struct Online;

impl Drop for Online {
    fn drop(&mut self) {
        net::set_offline(None);
    }
}

/// `config` ticked at 0 and 0.1 s on the inline runtime with the network offline: the runtime
/// and every packet sent.
async fn ticked_offline(config: &str) -> (rasl_runtime::Runtime, Vec<Packet>) {
    let sent = Sent::default();
    net::set_offline(Some(Arc::new(Offline::new(
        Arc::new(sent.clone()),
        [7; 16],
        7,
    ))));
    let _online = Online;
    let plan = parse_config(config).unwrap_or_else(|e| panic!("{e}"));
    let mut runtime = inline_runtime(plan);
    let mut ticker = Ticker::start(&mut runtime).await.expect("starts");
    ticker.tick(0.0).await.expect("in order");
    ticker.tick(0.1).await.expect("in order");
    ticker.finish().await;
    let packets = sent.0.lock().expect("sent").clone();
    (runtime, packets)
}

/// `levels` as a device sends them: clipped to 0..1, times 255, truncated, row by row.
fn bytes(levels: &Array2<f32>) -> Vec<u8> {
    levels
        .iter()
        .map(|&v| (v.clamp(0.0, 1.0) * 255.0) as u8)
        .collect()
}

// --- DDP ---------------------------------------------------------------------------------------

fn ddp_graph(nodes: &[&str]) -> String {
    let mut lines: Vec<String> = nodes.iter().map(|n| format!("    {n}\n")).collect();
    lines.push(
        "    node DdpSink leds { target \"192.0.2.20\"; fps 10; connect src; }\n".to_string(),
    );
    format!("graph {{\n{}}}\n", lines.concat())
}

/// The runtime of `config` after two ticks, and the data of the last DDP frame it sent.
async fn ddp_sent(config: &str) -> (rasl_runtime::Runtime, Vec<u8>) {
    let (runtime, packets) = ticked_offline(config).await;
    let last = packets
        .iter()
        .rev()
        .find(|(dest, _)| dest.port() == DDP_PORT)
        .expect("the sink sent a frame");
    (runtime, last.1[DDP_HEADER_LEN..].to_vec())
}

#[tokio::test]
async fn test_an_oklab_colour_arrives_as_its_srgb_bytes() {
    let _net = NET.lock().await;
    let oklab = array![[0.5_f32, 0.1, 0.0], [0.8, -0.05, 0.1]];
    let (_, sent) = ddp_sent(&ddp_graph(&[
        "node literal src color:oklab [[0.5, 0.1, 0.0], [0.8, -0.05, 0.1]];",
    ]))
    .await;
    let srgb = convert(oklab.view(), Model::Oklab, Model::Srgb).expect("3 wide");
    assert_eq!(sent, bytes(&srgb));
    assert_ne!(sent, bytes(&oklab));
}

#[tokio::test]
async fn test_a_color_correction_at_gamma_1_drives_it_as_it_is() {
    let _net = NET.lock().await;
    let (runtime, sent) = ddp_sent(&ddp_graph(&[
        "node literal pic color:srgb [[1, 0.5, 0.2], [0.1, 0.9, 0.4]];",
        "node ColorCorrection src { gamma 1; brightness 0.8; connect pic; }",
    ]))
    .await;
    let levels = data(&runtime.executor().latest[&key("src", "out")]);
    assert_eq!(sent, bytes(&levels));
}

/// Each colour source is converted to rgb on input before the rows are merged; a plain one
/// beside them is raw.
#[tokio::test]
async fn test_colours_of_two_models_merged_into_the_port_each_arrive_as_srgb() {
    let _net = NET.lock().await;
    let config = ddp_graph(&[
        "node literal a color:srgb [[0, 0, 1]];",
        "node literal b color:oklab [[0.628, 0.2249, 0.1258]];",
        "node literal p matrix [[0.2, 0.4, 0.6]];",
    ])
    .replace(
        "connect src;",
        "connect a pixels[0~1]; connect b pixels[1~2]; connect p pixels[2~3]; input_port pixels;",
    );
    let (_, sent) = ddp_sent(&config).await;
    let lab_red = array![[0.628_f32, 0.2249, 0.1258]];
    let red = convert(lab_red.view(), Model::Oklab, Model::Srgb).expect("3 wide");
    let want = concatenate(
        Axis(0),
        &[
            array![[0.0_f32, 0.0, 1.0]].view(),
            red.view(),
            array![[0.2_f32, 0.4, 0.6]].view(),
        ],
    )
    .expect("same width");
    assert_eq!(sent, bytes(&want));
    // pixel 1 is red, not the OKLab numbers x 255
    assert!(sent[3] >= 250 && sent[4] <= 5, "{sent:?}");
}

// --- sACN universe: wiring and load-time checks -----------------------------------------------

#[test]
fn test_dmx_is_the_input_as_a_target_and_the_output_as_a_source() {
    let plan = parse_config(
        "graph {\n    node SineSource s { output_channels 4; }\n    node SacnUniverse u { universe 1; connect s; }\n    node ConsoleSink c { fps 1; connect u; }\n}\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let into: Vec<_> = plan.edges().filter(|e| &*e.source == "s").collect();
    let out_of: Vec<_> = plan.edges().filter(|e| &*e.source == "u").collect();
    assert_eq!(into.len(), 1);
    assert_eq!(out_of.len(), 1);
    assert_eq!((&*into[0].target, &*into[0].target_port), ("u", "dmx"));
    assert_eq!((&*out_of[0].source_port, &*out_of[0].target), ("dmx", "c"));
}

/// Python's `TestRawChannelsIntoColor`: Color regroups plain values into its model's
/// elements; a count that cannot divide is refused at load.
mod test_raw_channels_into_color {
    use super::*;

    #[test]
    fn test_a_count_that_divides_loads() {
        parse_config(
            "graph {\n    node SacnUniverse u { universe 1; channels 510; }\n    node Color c rgb { connect u; }\n}\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
    }

    #[test]
    fn test_the_default_512_into_rgb_is_a_located_error_that_says_what_fits() {
        let error = parse_config(
            "graph {\n    node SacnUniverse u { universe 1; }\n    node Color c rgb { connect u; }\n}\n",
        )
        .expect_err("refused");
        let message = error.to_string();
        assert!(
            message.contains("rasl/connect") && message.contains(":3:"),
            "{message}"
        );
        assert!(
            message.contains("512 values by u.dmx (512 rows × 1)"),
            "{message}"
        );
        assert!(message.contains("e.g. connect u.dmx[0~510]"), "{message}");
    }

    #[test]
    fn test_the_same_count_through_reshape_gets_the_same_hint() {
        let error = parse_config(
            "graph {\n    node SacnUniverse u { universe 1; }\n    node Reshape r { components 3; connect u; }\n}\n",
        )
        .expect_err("refused");
        assert!(
            error.to_string().contains("connect u.dmx[0~510]"),
            "{error}"
        );
    }
}

// --- sACN universe: what it sends --------------------------------------------------------------

/// The slots of the last data packet the config's one sending universe sent in two ticks.
async fn slots_sent(config: &str) -> Vec<u8> {
    let (_, packets) = ticked_offline(config).await;
    packets
        .iter()
        .rev()
        .filter_map(|(_, raw)| protocol::decode(raw))
        .find(|frame| !frame.terminated && frame.start_code == 0)
        .expect("a data packet")
        .slots
}

/// Sinks convert colours to their device's model on input: Bands writes OKLab, sACN sends
/// sRGB.
#[tokio::test]
async fn test_a_colour_of_any_model_is_sent_as_srgb_levels_and_a_plain_matrix_raw() {
    let _net = NET.lock().await;
    let bands = "graph {\n    node literal c color:srgb [[1, 0, 0], [0, 0, 1]];\n    node literal s matrix [[1], [1]];\n    node Bands b { count 2; blend 0; connect c colors; connect s shares; }\n    node SacnUniverse u { universe 1; channels 6; fps 10hz; connect b; }\n}\n";
    // not the OKLab numbers [160, 57, 32, ...]
    assert_eq!(slots_sent(bands).await, [254, 0, 0, 0, 0, 254]);
    let mixed = "graph {\n    node literal a color:oklab [[0.628, 0.2249, 0.1258]];\n    node literal p matrix [[0.2, 0.4, 0.6]];\n    node SacnUniverse u { universe 1; channels 6; fps 10hz; connect a dmx[0~1]; connect p dmx[1~2]; }\n}\n";
    let slots = slots_sent(mixed).await;
    // OKLab red as sRGB red
    assert!(
        slots[0] >= 250 && slots[1] <= 5 && slots[2] <= 5,
        "{slots:?}"
    );
    // the plain row raw
    assert_eq!(slots[3..], [51, 102, 153]);
}

/// Owner, 2026-11-21: received outputs are pushed, so a fast consumer does not pull the
/// sender. Real sockets on loopback, the show on its own thread for half a second.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_node_wired_both_ways_sends_at_its_own_rate_whatever_reads_its_outputs() {
    let _net = NET.lock().await;
    let Ok(rx) = UdpSocket::bind(("127.0.0.1", protocol::E131_PORT)) else {
        eprintln!("port {} is in use: skipped", protocol::E131_PORT);
        return;
    };
    rx.set_nonblocking(true).expect("non-blocking");
    let port = {
        let probe = UdpSocket::bind("127.0.0.1:0").expect("a free port");
        probe.local_addr().expect("bound").port()
    };
    let config = format!(
        "graph {{\n    node SineSource s {{ output_channels 3; }}\n    node SacnUniverse u {{ universe 4; target \"127.0.0.1\"; fps 5hz; bind \"127.0.0.1\"; port {port}; connect s; }}\n    node ConsoleSink c {{ fps 50; connect u; }}\n}}\n"
    );
    let plan = parse_config(&config).unwrap_or_else(|e| panic!("{e}"));
    let (plan, nodes) = rasl_runtime::RunPlan::from_execution_plan(plan);
    let mut runtime =
        rasl_runtime::Runtime::new(plan, nodes, rasl_runtime::RuntimeOptions::default())
            .expect("a runtime")
            .0;
    runtime.stop_after(0.5);
    runtime.run().await.unwrap_or_else(|e| panic!("{e}"));
    // the sender task's last packets
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut data = 0;
    let mut buf = [0u8; 2048];
    while let Ok(n) = rx.recv(&mut buf) {
        if let Some(frame) = protocol::decode(&buf[..n]) {
            if !frame.terminated {
                data += 1;
            }
        }
    }
    // about 5 a second, not 50
    assert!((2..=4).contains(&data), "{data} data packets");
}

// --- sACN universe: a broken plan-warnings hook ------------------------------------------------

/// Python's monkeypatched hook is a registered test node type here, one per broken case.
mod broken_hooks {
    use rasl_graph::{
        parse_node_config, register_node, ConfigValue, InputPortSpec, Node, NodeBase,
        NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, PlanView, PlanWarning,
        PortIo, PortSpecs, TickContext,
    };
    use serde_json::json;

    struct Quiet {
        base: NodeBase,
        inputs: PortSpecs<InputPortSpec>,
        outputs: PortSpecs<OutputPortSpec>,
    }

    impl Node for Quiet {
        fn base(&self) -> &NodeBase {
            &self.base
        }
        fn base_mut(&mut self) -> &mut NodeBase {
            &mut self.base
        }
        fn inputs(&self) -> &PortSpecs<InputPortSpec> {
            &self.inputs
        }
        fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
            &self.outputs
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        fn pull(&mut self, _tick: &TickContext, _io: &mut dyn PortIo) -> Result<(), NodeError> {
            Ok(())
        }
    }

    fn quiet(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        let (base, _) = parse_node_config::<serde_json::Map<String, ConfigValue>>(config)?;
        Ok(Box::new(Quiet {
            base: NodeBase::new(&base),
            inputs: PortSpecs::empty(),
            outputs: PortSpecs::empty(),
        }))
    }

    fn schema() -> ConfigValue {
        json!({
            "type": "object",
            "properties": {
                "id": {"type": "string"},
                "metadata": {"type": "object", "additionalProperties": {"type": "string"}},
                "max_consecutive_errors": {"type": ["integer", "null"]},
            },
            "required": ["id"],
        })
    }

    fn unknown_node(_: &dyn PlanView, _: &[&str]) -> Vec<PlanWarning> {
        vec![PlanWarning {
            node_id: "nope".into(),
            code: "rasl/x".into(),
            message: "unknown node".into(),
        }]
    }

    fn not_a_code(_: &dyn PlanView, ids: &[&str]) -> Vec<PlanWarning> {
        vec![PlanWarning {
            node_id: ids[0].into(),
            code: "not a code".into(),
            message: "bad code".into(),
        }]
    }

    fn fails(_: &dyn PlanView, _: &[&str]) -> Vec<PlanWarning> {
        panic!("division by zero")
    }

    register_node!(
        NodeType::new("TestWarnsUnknownNode", NodeKind::Sink, quiet, schema)
            .with_plan_warnings(unknown_node)
    );
    register_node!(
        NodeType::new("TestWarnsNotACode", NodeKind::Sink, quiet, schema)
            .with_plan_warnings(not_a_code)
    );
    register_node!(
        NodeType::new("TestWarnsFails", NodeKind::Sink, quiet, schema).with_plan_warnings(fails)
    );
}

/// The events logged while `f` runs: (target, message) pairs, a warning's `detail` after its
/// message.
fn capture_logs(f: impl FnOnce()) -> Vec<(String, String)> {
    #[derive(Default, Clone)]
    struct Capture(Arc<Mutex<Vec<(String, String)>>>);

    struct Message<'a>(&'a mut String);

    impl Visit for Message<'_> {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            match field.name() {
                "message" => *self.0 = format!("{value:?}{}", self.0),
                "detail" => self.0.push_str(&format!(" {value:?}")),
                _ => {}
            }
        }
    }

    impl Subscriber for Capture {
        fn enabled(&self, _: &Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn event(&self, event: &Event<'_>) {
            let mut message = String::new();
            event.record(&mut Message(&mut message));
            self.0
                .lock()
                .expect("logs")
                .push((event.metadata().target().to_string(), message));
        }
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
    }

    let capture = Capture::default();
    tracing::subscriber::with_default(capture.clone(), f);
    let logs = capture.0.lock().expect("logs").clone();
    logs
}

/// Python's three monkeypatched hooks (a warning on an unknown node, a warning whose code is
/// not a code, a hook that raises), each a test node type here.
#[test]
fn test_a_broken_plan_warnings_hook_is_logged_and_the_config_still_loads() {
    for broken in [
        "TestWarnsUnknownNode",
        "TestWarnsNotACode",
        "TestWarnsFails",
    ] {
        let logs = capture_logs(|| {
            parse_config(&format!("graph {{\n    node {broken} u {{ }}\n}}\n"))
                .unwrap_or_else(|e| panic!("{broken}: {e}"));
        });
        assert!(
            logs.iter()
                .any(|(_, message)| message == "plan_warnings_failed"),
            "{broken}: {logs:?}"
        );
    }
}

// --- Home Assistant over MQTT ----------------------------------------------------------------

/// The first `nginx` example after `heading` in docs/nodes.md.
fn docs_example(heading: &str) -> String {
    docs_example_at(heading, 0)
}

/// The `nginx` example number `n` (from 0) after `heading` in docs/nodes.md.
fn docs_example_at(heading: &str, n: usize) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/nodes.md");
    let docs = std::fs::read_to_string(path).expect("docs/nodes.md");
    let (_, mut section) = docs
        .split_once(&format!("\n{heading}\n"))
        .unwrap_or_else(|| panic!("no {heading}"));
    for _ in 0..n {
        section = section.split_once("```nginx").expect("an example").1;
        section = section.split_once("```").expect("closed").1;
    }
    let (_, example) = section.split_once("```nginx").expect("an example");
    example.split_once("```").expect("closed").0.to_string()
}

/// Held while a test sets the broker's environment (`MQTT_HOST` and the rest), which the
/// Home Assistant nodes read when they load: the environment is process-wide.
static MQTT_ENV: Mutex<()> = Mutex::new(());

/// Run `f` with exactly `vars` of the broker's variables set, the others unset.
fn with_mqtt_env<T>(vars: &[(&str, &str)], f: impl FnOnce() -> T) -> T {
    let _held = MQTT_ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for name in [
        "MQTT_HOST",
        "MQTT_PORT",
        "MQTT_TLS",
        "MQTT_TLS_CA",
        "MQTT_USERNAME",
        "MQTT_PASSWORD",
        "MQTT_CLIENT_ID",
    ] {
        std::env::remove_var(name);
    }
    for (name, value) in vars {
        std::env::set_var(name, value);
    }
    f()
}

/// The deployment's broker, as the docs' examples assume it.
const BROKER: &[(&str, &str)] = &[
    ("MQTT_HOST", "mqtt.example.lan"),
    ("MQTT_TLS", "true"),
    ("MQTT_USERNAME", "rasl"),
    ("MQTT_PASSWORD", "test-password"),
];

/// The config warnings logged while `config` loads.
fn load_warnings(config: &str) -> Vec<String> {
    capture_logs(|| {
        parse_config(config).unwrap_or_else(|e| panic!("{e}\n{config}"));
    })
    .into_iter()
    .filter(|(target, _)| target == "config.warning")
    .map(|(_, message)| message)
    .collect()
}

#[test]
fn test_the_home_assistant_examples_load_with_no_warning() {
    with_mqtt_env(BROKER, || {
        for heading in [
            "### HassBinarySensor",
            "### HassButton",
            "### HassScene",
            "### HassSwitch",
            "### HassState",
            "### HassSelect",
            "### HassNumber",
            "### HassSensor",
            "### HassEvent",
            "### MqttIn",
            "### MqttOut",
            "### Example: Home Assistant controls the lights and sees the TV",
        ] {
            let config = docs_example(heading);
            assert_eq!(load_warnings(&config), Vec::<String>::new(), "{heading}");
        }
        let light = docs_example("### HassLight");
        let config = format!("graph {{\n    {}\n}}\n", light.trim());
        assert_eq!(load_warnings(&config), Vec::<String>::new());
    });
}

#[test]
fn test_the_vector_examples_build_their_nodes_on_the_topics_the_docs_name() {
    for (heading, id, node_type) in [
        ("### MqttIn", "mix", "MqttInNode"),
        ("### MqttOut", "levels_out", "MqttOutNode"),
    ] {
        let config = docs_example(heading);
        let plan = with_mqtt_env(BROKER, || parse_config(&config)).expect("loads");
        assert_eq!(plan.node_type(id), Some(node_type), "{heading}");
    }
}

#[test]
fn test_the_colour_light_example_wires_its_colour_through_a_color_node_into_a_bulb() {
    let lamp = docs_example_at("### HassLight", 1);
    let config = format!("graph {{\n{lamp}}}\n");
    with_mqtt_env(BROKER, || {
        assert_eq!(load_warnings(&config), Vec::<String>::new());
        let plan = parse_config(&config).expect("loads");
        assert_eq!(plan.node_type("lamp"), Some("HassLightNode"));
        assert_eq!(plan.node_type("bulb"), Some("LifxSinkNode"));
    });
}

#[test]
fn test_the_example_light_drives_the_look_and_the_sensor_reads_the_threshold() {
    let config = docs_example("### Example: Home Assistant controls the lights and sees the TV");
    let plan = with_mqtt_env(BROKER, || parse_config(&config)).expect("loads");
    let ids = plan.node_ids();
    for id in ["living_room", "tv", "look", "dimmed"] {
        assert!(ids.contains(&id), "{id} in {ids:?}");
    }
    assert_eq!(plan.node_type("living_room"), Some("HassLightNode"));
    assert_eq!(plan.node_type("tv"), Some("HassBinarySensorNode"));
}

#[test]
fn test_each_home_assistant_example_builds_its_entity_wired_as_the_docs_say() {
    for (heading, id, node_type, edge) in [
        (
            "### HassButton",
            "next_cue",
            "HassButtonNode",
            ("next_cue", "pressed", "show", "go"),
        ),
        (
            "### HassScene",
            "freeze",
            "HassSceneNode",
            ("freeze", "activated", "show", "halt"),
        ),
        (
            "### HassSwitch",
            "ambient",
            "HassSwitchNode",
            ("tv_dark", "below", "ambient", "current"),
        ),
        (
            "### HassState",
            "movie_mode",
            "HassStateNode",
            ("movie_mode", "on", "bulbs", "enabled"),
        ),
        (
            "### HassSelect",
            "mode",
            "HassSelectNode",
            ("mode", "index", "show", "goto"),
        ),
        (
            "### HassNumber",
            "level",
            "HassNumberNode",
            ("level", "value", "dimmed", "b"),
        ),
        (
            "### HassSensor",
            "show_level",
            "HassSensorNode",
            ("percent", "out", "show_level", "value"),
        ),
        (
            "### HassEvent",
            "tv",
            "HassEventNode",
            ("tv_on", "out", "tv", "turned_on"),
        ),
    ] {
        let config = docs_example(heading);
        let plan = with_mqtt_env(BROKER, || parse_config(&config))
            .unwrap_or_else(|e| panic!("{heading}: {e}"));
        assert_eq!(plan.node_type(id), Some(node_type), "{heading}");
        let (source, source_port, target, target_port) = edge;
        assert!(
            plan.edges().any(|e| &*e.source == source
                && &*e.source_port == source_port
                && &*e.target == target
                && &*e.target_port == target_port),
            "{heading}: no edge {edge:?}"
        );
    }
}

#[test]
fn test_the_handover_example_wires_the_switch_to_the_bulbs_and_the_sensor() {
    let config = docs_example_at("### LifxSink", 1);
    let plan = with_mqtt_env(BROKER, || parse_config(&config)).expect("loads");
    for (source, port, target, target_port) in [
        ("picture", "out", "bulbs", "color"),
        ("follow_tv", "on", "bulbs", "enabled"),
        ("follow_tv", "on", "following", "state"),
    ] {
        assert!(
            plan.edges().any(|e| &*e.source == source
                && &*e.source_port == port
                && &*e.target == target
                && &*e.target_port == target_port),
            "no edge {source}.{port} -> {target}.{target_port}"
        );
    }
}

const TWO_ENTITIES: &str =
    "graph {\n    node HassBinarySensor tv { name TV; }\n    node HassLight living { }\n}\n";

#[test]
fn test_a_password_without_tls_loads_with_one_cleartext_warning() {
    let plain = [
        ("MQTT_HOST", "mqtt.example.lan"),
        ("MQTT_USERNAME", "rasl"),
        ("MQTT_PASSWORD", "test-password"),
    ];
    let warnings = with_mqtt_env(&plain, || load_warnings(TWO_ENTITIES));
    let cleartext: Vec<&String> = warnings
        .iter()
        .filter(|w| w.contains("rasl/mqtt-cleartext-password"))
        .collect();
    assert_eq!(cleartext.len(), 1, "{warnings:?}");
    assert!(!cleartext[0].contains("test-password"));
    // One warning, too, for a plan whose only MQTT nodes follow Home Assistant's entities
    let followed = "graph {\n    node HassState a { entity_id switch.a; }\n    \
                    node HassState b { entity_id switch.b; }\n}\n";
    for config in [
        followed.to_string(),
        followed.replace(
            "node HassState a { entity_id switch.a; }",
            "node HassLight a { }",
        ),
        followed.replace(
            "node HassState a { entity_id switch.a; }",
            "node MqttIn a { size 1; }",
        ),
    ] {
        let warnings = with_mqtt_env(&plain, || load_warnings(&config));
        let cleartext = warnings
            .iter()
            .filter(|w| w.contains("rasl/mqtt-cleartext-password"));
        assert_eq!(cleartext.count(), 1, "{warnings:?}");
    }
    assert_eq!(
        with_mqtt_env(BROKER, || load_warnings(TWO_ENTITIES)),
        Vec::<String>::new()
    );
}

#[test]
fn test_a_home_assistant_node_without_mqtt_host_or_with_a_broker_setting_is_refused() {
    let e = with_mqtt_env(&[], || parse_config(TWO_ENTITIES)).unwrap_err();
    assert!(e.to_string().contains("MQTT_HOST is not set"), "{e}");
    let e = with_mqtt_env(&[("MQTT_HOST", "h"), ("MQTT_TLS", "yes")], || {
        parse_config(TWO_ENTITIES)
    })
    .unwrap_err();
    assert!(e.to_string().contains("MQTT_TLS is 'yes'"), "{e}");
    // The broker is rasl's, never a node's
    let config = "graph {\n    node HassLight living { broker mqtt.example.lan; }\n}\n";
    let e = with_mqtt_env(BROKER, || parse_config(config)).unwrap_err();
    assert!(e.to_string().contains("broker"), "{e}");
}

/// A cue stack whose `go` takes `source`, beside `nodes`.
fn stack_on(nodes: &str, source: &str) -> String {
    format!(
        "graph {{\n    node literal look matrix [[1.0]];\n{nodes}    node CueStack show {{\n        \
         cues {{ name a; }}\n        cues {{ name b; }}\n        connect look cue0;\n        \
         connect look cue1;\n        connect {source} go;\n    }}\n}}\n"
    )
}

#[test]
fn test_a_bool_into_a_trigger_is_refused_at_load_and_a_rises_between_loads() {
    let night = "    node cron night 0 22;\n";
    let e = parse_config(&stack_on(night, "night")).unwrap_err();
    assert!(e.to_string().contains("night"), "{e}");
    assert!(e.to_string().contains("BoolPayload"), "{e}");
    let through = format!("{night}    node Rises nightfall {{ connect night; }}\n");
    let plan = parse_config(&stack_on(&through, "nightfall")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(plan.node_type("nightfall"), Some("RisesNode"));
}

#[test]
fn test_a_press_count_into_a_bool_input_is_refused_at_load() {
    let config = "graph {\n    node HassButton next_cue;\n    \
                  node Rises r { connect next_cue.pressed; }\n}\n";
    let e = with_mqtt_env(BROKER, || parse_config(config)).unwrap_err();
    assert!(e.to_string().contains("RollingCounter"), "{e}");
    let good = stack_on("    node HassButton next_cue;\n", "next_cue.pressed");
    with_mqtt_env(BROKER, || parse_config(&good)).unwrap_or_else(|e| panic!("{e}"));
}

#[test]
fn test_the_rises_example_loads_and_counts_the_schedule_into_go() {
    let config = docs_example("### Rises");
    assert_eq!(load_warnings(&config), Vec::<String>::new());
    let plan = parse_config(&config).expect("loads");
    assert_eq!(plan.node_type("nightfall"), Some("RisesNode"));
    assert!(plan
        .edges()
        .any(|e| &*e.source == "nightfall" && &*e.target == "show" && &*e.target_port == "go"));
}
