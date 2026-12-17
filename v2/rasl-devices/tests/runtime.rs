//! Device nodes on the real runtime, end to end on loopback: sACN in, through the show
//! thread, out as sACN and DDP, and a reload that restarts the receiving universe. Every
//! other device test uses stand-ins for the runtime's push hub and resources.

use std::net::UdpSocket as StdUdpSocket;
use std::sync::atomic::{AtomicU16, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rasl_devices::sacn::protocol;
use rasl_graph::{get_node_type, ConfigValue, GraphBuilder};
use rasl_runtime::{NewSettings, PlanUpdate, RunPlan, Runtime, RuntimeOptions};
use serde_json::json;
use tokio::net::UdpSocket;

/// The sACN port every data packet goes to, where the test listens for the sending node.
const E131_PORT: u16 = 5568;
/// The DDP port, where the test listens for the DDP sink.
const DDP_PORT: u16 = 4048;

fn free_port() -> u16 {
    StdUdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn receiving(port: u16) -> ConfigValue {
    json!({"id": "in", "universe": 1, "channels": 3, "bind": "127.0.0.1", "port": port})
}

/// A plan of `in` (receiving universe 1 on `port`) into `out` (sending universe 2 to
/// 127.0.0.1) and `ddp` (a DDP sink at 127.0.0.1).
fn plan(port: u16) -> (RunPlan, Vec<rasl_runtime::NamedNode>) {
    let mut builder = GraphBuilder::new();
    let configs = [
        ("SacnUniverse", receiving(port)),
        (
            "SacnUniverse",
            json!({"id": "out", "universe": 2, "channels": 3, "target": "127.0.0.1"}),
        ),
        ("DdpSink", json!({"id": "ddp", "target": "127.0.0.1"})),
    ];
    for (ty, config) in &configs {
        let node = (get_node_type(ty).unwrap().build)(config).unwrap();
        builder.add_node(node).unwrap();
    }
    builder
        .connect("in", "dmx", "out", "dmx", None, None, 1, None)
        .unwrap();
    builder
        .connect("in", "dmx", "ddp", "input", None, None, 1, None)
        .unwrap();
    let mut plan = builder.build(false).unwrap();
    for (ty, config) in configs {
        let id = config["id"].as_str().unwrap().to_string();
        plan.set_node_info(&id, ty, config);
    }
    RunPlan::from_execution_plan(plan)
}

/// Sends universe 1 to the port in `port`, the level in `level` on each of 3 slots, every
/// 10 ms until aborted.
async fn stimulus(port: Arc<AtomicU16>, level: Arc<AtomicU8>) {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    for sequence in (0..=u8::MAX).cycle() {
        let l = level.load(Ordering::Relaxed);
        let packet = protocol::encode_data(
            &[1; 16],
            1,
            sequence,
            100,
            "stimulus",
            &[l, l + 1, l + 2],
            protocol::DataOptions::default(),
        )
        .unwrap();
        let to = ("127.0.0.1", port.load(Ordering::Relaxed));
        socket.send_to(&packet, to).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Wait up to 5 s for a packet on `socket` that `wanted` accepts.
async fn arrives(socket: &UdpSocket, what: &str, wanted: impl Fn(&[u8]) -> bool) {
    let mut buf = vec![0u8; 2048];
    let found = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (n, _) = socket.recv_from(&mut buf).await.unwrap();
            if wanted(&buf[..n]) {
                return;
            }
        }
    })
    .await;
    assert!(found.is_ok(), "no {what} arrived");
}

/// Both outputs carry `level`: the sACN universe 2 data packet and the DDP payload.
async fn outputs_carry(sacn: &UdpSocket, ddp: &UdpSocket, level: u8) {
    let slots = [level, level + 1, level + 2];
    arrives(sacn, &format!("sACN universe 2 at {level}"), |p| {
        protocol::decode(p).is_some_and(|f| f.universe == 2 && f.slots == slots)
    })
    .await;
    arrives(ddp, &format!("DDP at {level}"), |p| {
        p.len() == 13 && p[10..] == slots
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn received_sacn_leaves_as_sacn_and_ddp_through_the_show_thread_and_a_reload() {
    let sacn_out = UdpSocket::bind(("127.0.0.1", E131_PORT)).await.unwrap();
    let ddp_out = UdpSocket::bind(("127.0.0.1", DDP_PORT)).await.unwrap();
    let (first, second) = (free_port(), free_port());
    let port = Arc::new(AtomicU16::new(first));
    let level = Arc::new(AtomicU8::new(10));
    let stimulus = tokio::spawn(stimulus(Arc::clone(&port), Arc::clone(&level)));

    let (run_plan, nodes) = plan(first);
    let mut rt = Runtime::new(run_plan, nodes, RuntimeOptions::default()).unwrap();
    // The stimulus is the one task of the test's own alive now; the driver below ends
    // before the check. After the run, no more may be alive (sACN's own tasks included)
    let baseline = rasl_runtime::testing::alive_tasks();
    let handle = rt.handle();
    // The run's future is not Send: it runs here, and a task drives the test
    let driver = tokio::spawn(async move {
        outputs_carry(&sacn_out, &ddp_out, 10).await;

        // A reload moves the receiving universe to another port: the runtime builds and
        // starts the new node, and its pushes reach the graph
        let (new_plan, _) = plan(second);
        let mut update = PlanUpdate::new(new_plan);
        update.updated = vec![NewSettings {
            id: "in".into(),
            node_type: get_node_type("SacnUniverse").unwrap(),
            config: receiving(second),
        }];
        let applied = handle.request_update(update).unwrap();
        let applied = tokio::time::timeout(Duration::from_secs(5), applied).await;
        port.store(second, Ordering::Relaxed);
        level.store(40, Ordering::Relaxed);
        if matches!(applied, Ok(Ok(Ok(())))) {
            outputs_carry(&sacn_out, &ddp_out, 40).await;
        }
        handle.stop();
        applied
    });
    let ran = tokio::time::timeout(Duration::from_secs(20), rt.run()).await;
    stimulus.abort();
    let applied = driver.await.unwrap();
    ran.expect("the runtime stopped in time").unwrap();
    // The universe's receiver, the sACN sender, the DDP sink's task and every mailbox are gone
    rasl_runtime::testing::assert_released_since(&rt, baseline).await;
    applied
        .expect("the update was applied in time")
        .unwrap()
        .unwrap();
}

/// A DDP sink and a Govee light whose hosts do not resolve (`.invalid`, RFC 6761) neither
/// fail their start nor stop the show: the run goes on, and the DDP sink's pulls succeed
/// while its sending task keeps retrying the lookup (Python resolved on every send).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_whose_host_does_not_resolve_leaves_the_show_running() {
    let port = free_port();
    let stimulus = tokio::spawn(stimulus(
        Arc::new(AtomicU16::new(port)),
        Arc::new(AtomicU8::new(10)),
    ));
    let mut builder = GraphBuilder::new();
    let configs = [
        ("SacnUniverse", receiving(port)),
        (
            "DdpSink",
            json!({"id": "ddp", "target": "rasl-test.invalid"}),
        ),
        (
            "GoveeLightNode",
            json!({"id": "govee", "host": "rasl-test.invalid"}),
        ),
    ];
    for (ty, config) in &configs {
        let node = (get_node_type(ty).unwrap().build)(config).unwrap();
        builder.add_node(node).unwrap();
    }
    builder
        .connect("in", "dmx", "ddp", "input", None, None, 1, None)
        .unwrap();
    let mut plan = builder.build(false).unwrap();
    for (ty, config) in configs {
        let id = config["id"].as_str().unwrap().to_string();
        plan.set_node_info(&id, ty, config);
    }
    let (run_plan, nodes) = RunPlan::from_execution_plan(plan);
    let mut rt = Runtime::new(run_plan, nodes, RuntimeOptions::default()).unwrap();
    rt.stop_after(0.5);
    let ran = tokio::time::timeout(Duration::from_secs(10), rt.run()).await;
    stimulus.abort();
    ran.expect("the runtime stopped in time")
        .expect("the show ran although two hosts do not resolve");
    let stats = rt.monitor().get_all_stats();
    assert!(
        stats
            .get("ddp")
            .is_some_and(|s| s.success_count > 0 && s.failure_count == 0),
        "{stats:?}"
    );
}
