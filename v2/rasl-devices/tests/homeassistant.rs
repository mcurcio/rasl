//! HassLight and HassBinarySensor on the real runtime and a real broker (rumqttd, in
//! process), end to end: Home Assistant (a second client here) turns the light off, the
//! light's `on` output runs through the show thread into the sensor, and the sensor reports
//! it. Ported from Python's `tests/devices/homeassistant/test_end_to_end.py` (mcurcio/rasl
//! PR 26).

use std::time::Duration;

use rasl_graph::{get_node_type, GraphBuilder};
use rasl_runtime::{RunPlan, Runtime, RuntimeOptions};
use serde_json::{json, Value};

// The node types register through `inventory`, which only links a crate that is named.
use rasl_devices as _;

mod common;
use common::broker::{broker, publish_on, retained_on, unique, Relay};

/// Wait until the broker's retained message on `topic` satisfies `wanted`, at most 5 s.
async fn retained_until(port: u16, topic: &str, wanted: impl Fn(Option<&[u8]>) -> bool) {
    for _ in 0..50 {
        if wanted(retained_on(port, topic).await.as_deref()) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "{topic} retained {:?}",
        retained_on(port, topic)
            .await
            .map(|p| String::from_utf8_lossy(&p).into_owned())
    );
}

/// A light whose `on` output feeds a binary sensor, both on `port` as client `client_id`.
fn plan(port: u16, client_id: &str) -> (RunPlan, Vec<rasl_runtime::NamedNode>) {
    let broker = json!({"broker": "127.0.0.1", "port": port, "client_id": client_id});
    let with = |extra: Value| {
        let mut settings = broker.clone();
        settings
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        settings
    };
    let configs = [
        (
            "HassLight",
            with(json!({"id": "living", "name": "Living Room", "effects": {"movie": true}})),
        ),
        ("HassBinarySensor", with(json!({"id": "tv", "fps": "50hz"}))),
    ];
    let mut builder = GraphBuilder::new();
    for (ty, config) in &configs {
        let node = (get_node_type(ty).unwrap().build)(config).unwrap();
        builder.add_node(node).unwrap();
    }
    builder
        .connect("living", "on", "tv", "state", None, None, 1, None)
        .unwrap();
    let mut plan = builder.build(false).unwrap();
    for (ty, config) in configs {
        let id = config["id"].as_str().unwrap().to_string();
        plan.set_node_info(&id, ty, config);
    }
    RunPlan::from_execution_plan(plan)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_home_assistant_turns_the_light_off_and_the_graph_reports_it() {
    let port = broker().plain;
    let client_id = unique("e2e");
    // The broker is down when the show starts: the graph runs, and the entities appear once
    // it is up
    let relay = Relay::to(port).await;
    relay
        .refusing
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let (run_plan, nodes) = plan(relay.port, &client_id);
    let (mut rt, _updater) = Runtime::new(run_plan, nodes, RuntimeOptions::default()).unwrap();
    let baseline = rasl_runtime::testing::alive_tasks();
    let handle = rt.handle();
    let id = client_id.clone();
    let driver = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        relay.restore();
        let discovery = format!("homeassistant/light/{id}/living/config");
        retained_until(port, &discovery, |p| {
            p.is_some_and(|p| {
                serde_json::from_slice::<Value>(p).unwrap()["effect_list"] == json!(["movie"])
            })
        })
        .await;
        retained_until(port, &format!("{id}/status"), |p| p == Some(b"online")).await;
        // The light starts on, so the sensor reads ON
        let sensor = format!("{id}/tv/state");
        retained_until(port, &sensor, |p| p == Some(b"ON")).await;

        publish_on(
            port,
            &format!("{id}/living/set"),
            br#"{"state": "OFF"}"#,
            false,
        )
        .await;
        retained_until(port, &sensor, |p| p == Some(b"OFF")).await;
        retained_until(port, &format!("{id}/living/state"), |p| {
            p.is_some_and(|p| serde_json::from_slice::<Value>(p).unwrap()["state"] == "OFF")
        })
        .await;
        handle.stop();
        relay
    });
    let ran = tokio::time::timeout(Duration::from_secs(20), rt.run()).await;
    let relay = driver.await.expect("the driver's checks passed");
    ran.expect("the runtime stopped in time").unwrap();
    // A clean close: offline, not the last will
    retained_until(port, &format!("{client_id}/status"), |p| {
        p == Some(b"offline")
    })
    .await;
    drop(relay);
    rasl_runtime::testing::assert_released_since(&rt, baseline).await;
}
