//! Handing LIFX bulbs to another controller, end to end on the real runtime (inline, ticked
//! by hand), with a fake MQTT session standing in for the broker and a loopback socket for the
//! bulb: a Home Assistant switch wired to a `LifxSink`'s `enabled` starts and stops its
//! colors, a binary sensor on the same output reports it, and a reload that drops the
//! connection makes the sink send again without a restart.

use std::sync::Arc;
use std::time::Duration;

use rasl_devices::homeassistant::HassSwitchNode;
use rasl_devices::mqtt::share_session;
use rasl_devices::mqtt::testing::FakeSession;
use rasl_graph::{get_node_type, GraphBuilder, NodeContext, TickContext, Wiring};
use rasl_nodes as _; // links its node types into the registry
use rasl_runtime::{NamedNode, PlanUpdate, RunPlan, Runtime, RuntimeOptions, ShowMode, SimClock};
use serde_json::json;
use tokio::net::UdpSocket;

/// The LIFX LAN protocol's Light::SetColor message type.
const SET_COLOR: u16 = 102;
/// Every node with a pull rate, each pulled at every tick.
const SINKS: [&str; 2] = ["bulbs", "following"];

/// A color into `bulbs` (one bulb at 127.0.0.1:`port`) and a switch `follow` into the sensor
/// `following`; with `gated`, also into the sink's `enabled`.
fn plan(port: u16, gated: bool) -> (RunPlan, Vec<NamedNode>) {
    let configs = [
        (
            "literal",
            json!({"id": "picture", "payload_kind": "color",
                   "literal_value": "[[0.1, 0.2, 0.9]]"}),
        ),
        ("HassSwitch", json!({"id": "follow"})),
        ("HassBinarySensor", json!({"id": "following"})),
        (
            "LifxSink",
            json!({"id": "bulbs", "target": format!("127.0.0.1:{port}"), "check": "off"}),
        ),
    ];
    let mut builder = GraphBuilder::new();
    for (ty, config) in &configs {
        let node = (get_node_type(ty).unwrap().build)(config);
        builder
            .add_node(node.unwrap_or_else(|e| panic!("{ty}: {e}")))
            .unwrap();
    }
    let mut edges = vec![
        ("picture", "out", "bulbs", "color"),
        ("follow", "on", "following", "state"),
    ];
    if gated {
        edges.push(("follow", "on", "bulbs", "enabled"));
    }
    for (from, output, to, input) in edges {
        builder
            .connect(from, output, to, input, None, None, 1, None)
            .unwrap();
    }
    let mut plan = builder.build(true).unwrap();
    for (ty, config) in configs {
        let id = config["id"].as_str().unwrap().to_string();
        plan.set_node_info(&id, ty, config);
    }
    RunPlan::from_execution_plan(plan)
}

/// Ticks the runtime 0.1 s of show time apart.
struct Ticker {
    clock: SimClock,
    n: u64,
}

impl Ticker {
    async fn tick(&mut self, rt: &mut Runtime) {
        self.n += 1;
        let t = 0.1 * self.n as f64;
        self.clock.set(t);
        rt.tick(&TickContext::new(self.n, t, 0.1, t), &SINKS).await;
    }
}

/// Whether the bulb gets a color within `wait`.
async fn color_arrives(bulb: &UdpSocket, wait: Duration) -> bool {
    let mut buf = [0u8; 256];
    tokio::time::timeout(wait, async {
        loop {
            let (n, _) = bulb.recv_from(&mut buf).await.unwrap();
            if n >= 34 && u16::from_le_bytes([buf[32], buf[33]]) == SET_COLOR {
                return;
            }
        }
    })
    .await
    .is_ok()
}

/// Long enough for a color to arrive on loopback.
const ARRIVES: Duration = Duration::from_secs(5);
/// How long the bulb must hear nothing.
const SILENT: Duration = Duration::from_millis(100);

#[tokio::test]
async fn a_switch_stops_and_starts_the_bulbs_and_a_reload_without_it_sends_again() {
    std::env::set_var("MQTT_HOST", "mqtt.example.lan"); // never reached: the fake stands in
    let bulb = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = bulb.local_addr().unwrap().port();
    let clock = SimClock::new();
    let options = RuntimeOptions {
        clock: Some(Arc::new(clock.clone())),
        show: ShowMode::Inline,
        ..RuntimeOptions::default()
    };
    let (run_plan, nodes) = plan(port, true);
    let (mut rt, mut updater) = Runtime::new(run_plan, nodes, options).unwrap();
    let broker = HassSwitchNode::parse(&json!({"id": "any"}))
        .unwrap()
        .1
        .broker;
    let fake = FakeSession::new(&broker);
    let ctx = NodeContext::new(
        "test",
        Arc::clone(rt.resources()) as Arc<dyn rasl_graph::Resources>,
        Wiring::default(),
        |_| {},
        |_| None,
    );
    let closing = Arc::clone(&fake);
    let session = share_session(&ctx, &broker, Arc::clone(&fake) as _, move || {
        closing.close();
    })
    .await
    .unwrap();
    rt.start_nodes().await.unwrap();
    fake.connect();
    let sensor = || fake.retained("rasl/following/state");
    let mut ticker = Ticker { clock, n: 0 };

    // The switch starts off: nothing is sent
    for _ in 0..3 {
        ticker.tick(&mut rt).await;
    }
    assert!(
        !color_arrives(&bulb, SILENT).await,
        "sent with the switch off"
    );
    assert_eq!(sensor().as_deref(), Some(&b"OFF"[..]));

    fake.peer_publish("rasl/follow/set", b"ON", false);
    ticker.tick(&mut rt).await;
    assert!(
        color_arrives(&bulb, ARRIVES).await,
        "nothing sent with the switch on"
    );
    assert_eq!(sensor().as_deref(), Some(&b"ON"[..]));

    // Off again: nothing is sent, and the sensor says so (its task publishes once the test
    // awaits)
    fake.peer_publish("rasl/follow/set", b"OFF", false);
    for _ in 0..3 {
        ticker.tick(&mut rt).await;
    }
    assert!(!color_arrives(&bulb, SILENT).await, "sent after OFF");
    assert_eq!(sensor().as_deref(), Some(&b"OFF"[..]));

    // A reload drops the connection: the kept sink always sends again
    let mut update = PlanUpdate::new(plan(port, false).0);
    update.rerouted = vec!["bulbs".into()];
    updater.update_now(&mut rt, update).await.unwrap();
    ticker.tick(&mut rt).await;
    assert!(
        color_arrives(&bulb, ARRIVES).await,
        "nothing sent once not connected"
    );

    // And one that adds it back stops the sink: the switch is still off
    let mut update = PlanUpdate::new(plan(port, true).0);
    update.rerouted = vec!["bulbs".into()];
    updater.update_now(&mut rt, update).await.unwrap();
    for _ in 0..3 {
        ticker.tick(&mut rt).await;
    }
    assert!(
        !color_arrives(&bulb, SILENT).await,
        "sent once connected to an off switch"
    );

    session.release().await;
    rt.stop_nodes().await;
    rasl_runtime::testing::assert_released(&rt).await;
}
