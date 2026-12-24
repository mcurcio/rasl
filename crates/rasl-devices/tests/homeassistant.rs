//! The Home Assistant nodes on the real runtime and a real broker (rumqttd, in process), end
//! to end: Home Assistant (a second client here) turns the light off, the light's `on` output
//! runs through the show thread into the binary sensor, and the sensor reports it; Home
//! Assistant presses a button whose `pressed` output is a CueStack's `go`, and a sensor
//! reports the cue it moved to; a select and a second cue stack drive each other (the
//! select's `index` is the stack's `goto`, the stack's `cue` the select's `current`), so the
//! graph owns the choice: Home Assistant's choice retained from before the start is not
//! restored, the graph's is published, and a choice made in Home Assistant moves the stack and
//! holds; a node follows an entity of Home Assistant's own, from the state the broker retained
//! before the start; a live reload then restarts the light, which stays off.
//! Ported from Python's `tests/devices/homeassistant/test_end_to_end.py` (mcurcio/rasl PR 26)
//! and extended.
//!
//! The broker connection comes from the environment (`MQTT_HOST` and the rest), set by the
//! one test of this binary before anything reads it.

use std::time::Duration;

use rasl_graph::{get_node_type, GraphBuilder};
use rasl_runtime::{NewSettings, PlanUpdate, RunPlan, Runtime, RuntimeOptions};
use serde_json::{json, Value};

// The node types register through `inventory`, which only links a crate that is named.
use rasl_devices as _;
use rasl_nodes as _;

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

/// The light's settings, named `name` in Home Assistant.
fn light(name: &str) -> Value {
    json!({"id": "living", "name": name, "effects": {"movie": true}})
}

/// A light (named `name`) whose `on` output feeds a binary sensor; a button whose `pressed`
/// output is a cue stack's `go`, whose `cue` a sensor reports; and a select (`mode`) and a
/// cue stack (`scenes`) in a loop, `mode.index` into `scenes.goto` and `scenes.cue` into
/// `mode.current`, with a sensor (`scene`) on the stack's cue; and a followed entity
/// (`followed`) whose state a binary sensor (`seen`) reports.
fn plan(name: &str) -> (RunPlan, Vec<rasl_runtime::NamedNode>) {
    let configs = [
        ("HassLight", light(name)),
        ("HassBinarySensor", json!({"id": "tv", "fps": "50hz"})),
        ("HassButton", json!({"id": "go"})),
        (
            "literal",
            json!({"id": "look", "payload_kind": "matrix", "literal_value": "[[1.0]]"}),
        ),
        ("CueStack", json!({"id": "stack", "cues": [{}, {}, {}]})),
        ("HassSensor", json!({"id": "cue", "fps": "50hz"})),
        (
            "HassSelect",
            json!({"id": "mode", "fps": "50hz", "options": {"day": "Day", "evening": true, "night": "Night"}}),
        ),
        ("CueStack", json!({"id": "scenes", "cues": [{}, {}, {}]})),
        ("HassSensor", json!({"id": "scene", "fps": "50hz"})),
        (
            "HassState",
            json!({"id": "followed", "entity_id": "input_boolean.movie_mode"}),
        ),
        ("HassBinarySensor", json!({"id": "seen", "fps": "50hz"})),
    ];
    let mut builder = GraphBuilder::new();
    for (ty, config) in &configs {
        let node = (get_node_type(ty).unwrap().build)(config).unwrap();
        builder.add_node(node).unwrap();
    }
    builder
        .connect("living", "on", "tv", "state", None, None, 1, None)
        .unwrap();
    builder
        .connect("go", "pressed", "stack", "go", None, None, 1, None)
        .unwrap();
    builder
        .connect("stack", "cue", "cue", "value", None, None, 1, None)
        .unwrap();
    for (from, port, to, input) in [
        ("mode", "index", "scenes", "goto"),
        ("scenes", "cue", "mode", "current"),
        ("scenes", "cue", "scene", "value"),
        ("followed", "on", "seen", "state"),
    ] {
        builder
            .connect(from, port, to, input, None, None, 1, None)
            .unwrap();
    }
    for i in 0..3 {
        let port = format!("cue{i}");
        for stack in ["stack", "scenes"] {
            builder
                .connect("look", "out", stack, &port, None, None, 1, None)
                .unwrap();
        }
    }
    // The select and its stack are a cycle, which the config allows with a warning
    let mut plan = builder.build(true).unwrap();
    for (ty, config) in configs {
        let id = config["id"].as_str().unwrap().to_string();
        plan.set_node_info(&id, ty, config);
    }
    RunPlan::from_execution_plan(plan)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_home_assistant_turns_the_light_off_the_graph_reports_it_and_a_reload_keeps_it() {
    let port = broker().plain;
    let client_id = unique("e2e");
    // The broker is down when the show starts: the graph runs, and the entities appear once
    // it is up
    let relay = Relay::new().await;
    relay
        .refusing
        .store(true, std::sync::atomic::Ordering::SeqCst);
    // The one test of this binary: nothing has read the environment yet
    std::env::set_var("MQTT_HOST", "127.0.0.1");
    std::env::set_var("MQTT_PORT", relay.port.to_string());
    std::env::set_var("MQTT_CLIENT_ID", &client_id);
    // Home Assistant's choice from before this start, retained on the broker
    publish_on(port, &format!("{client_id}/mode/state"), b"Night", true).await;
    // The entity rasl follows, on since before this start: what Statestream left on the broker
    let followed = "homeassistant/input_boolean/movie_mode/state";
    publish_on(port, followed, b"on", true).await;
    let (run_plan, nodes) = plan("Living Room");
    let (mut rt, mut updater) = Runtime::new(run_plan, nodes, RuntimeOptions::default()).unwrap();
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
        let light_off = |p: Option<&[u8]>| {
            p.is_some_and(|p| serde_json::from_slice::<Value>(p).unwrap()["state"] == "OFF")
        };
        retained_until(port, &format!("{id}/living/state"), light_off).await;

        // Home Assistant presses the button: the stack goes to the next cue once per press,
        // and the sensor reports it. A retained press (a replay on a restart) never presses
        let cue = format!("{id}/cue/state");
        retained_until(port, &cue, |p| p == Some(b"0")).await;
        publish_on(port, &format!("{id}/go/set"), b"PRESS", false).await;
        retained_until(port, &cue, |p| p == Some(b"1")).await;
        publish_on(port, &format!("{id}/go/set"), b"PRESS", false).await;
        retained_until(port, &cue, |p| p == Some(b"2")).await;
        let discovery_sensor = format!("homeassistant/sensor/{id}/cue/config");
        retained_until(port, &discovery_sensor, |p| p.is_some()).await;

        // The select and its stack: the graph owns the choice, so the retained Night is not
        // restored; the stack's home cue (0) is, and it holds
        let mode = format!("{id}/mode/state");
        let scene = format!("{id}/scene/state");
        retained_until(port, &mode, |p| p == Some(b"Day")).await;
        retained_until(port, &scene, |p| p == Some(b"0")).await;
        // Home Assistant chooses Night: the stack goes to cue 2, its cue comes back as the
        // select's current, which is already Night, so the choice holds, with no flip-flop
        publish_on(port, &format!("{id}/mode/set"), b"Night", false).await;
        retained_until(port, &scene, |p| p == Some(b"2")).await;
        for _ in 0..10 {
            assert_eq!(
                retained_on(port, &mode).await.as_deref(),
                Some(&b"Night"[..])
            );
            assert_eq!(retained_on(port, &scene).await.as_deref(), Some(&b"2"[..]));
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        publish_on(port, &format!("{id}/mode/set"), b"evening", false).await;
        retained_until(port, &scene, |p| p == Some(b"1")).await;
        retained_until(port, &mode, |p| p == Some(b"evening")).await;

        // The followed entity: on from the retained state, then what Home Assistant publishes;
        // a restart of Home Assistant (unavailable) leaves it alone
        let seen = format!("{id}/seen/state");
        retained_until(port, &seen, |p| p == Some(b"ON")).await;
        publish_on(port, followed, b"off", true).await;
        retained_until(port, &seen, |p| p == Some(b"OFF")).await;
        publish_on(port, followed, b"on", true).await;
        retained_until(port, &seen, |p| p == Some(b"ON")).await;
        publish_on(port, followed, b"unavailable", true).await;
        for _ in 0..5 {
            assert_eq!(retained_on(port, &seen).await.as_deref(), Some(&b"ON"[..]));
            tokio::time::sleep(Duration::from_millis(30)).await;
        }

        // A reload renames the light, which restarts it (make-before-break, on the same
        // session): the new node takes the old one's state from the session, so it stays
        // off and the sensor never reads ON again
        let (new_plan, _) = plan("Lounge");
        let mut update = PlanUpdate::new(new_plan);
        update.updated = vec![NewSettings {
            id: "living".into(),
            node_type: get_node_type("HassLight").unwrap(),
            config: light("Lounge"),
        }];
        let report = tokio::time::timeout(Duration::from_secs(5), updater.update(update))
            .await
            .expect("the update was applied in time")
            .expect("the update was applied");
        assert_eq!(report.summary.restarted, vec!["living".into()]);
        retained_until(port, &discovery, |p| {
            p.is_some_and(|p| serde_json::from_slice::<Value>(p).unwrap()["name"] == "Lounge")
        })
        .await;
        for _ in 0..10 {
            assert_eq!(
                retained_on(port, &sensor).await.as_deref(),
                Some(&b"OFF"[..])
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        retained_until(port, &format!("{id}/living/state"), light_off).await;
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
