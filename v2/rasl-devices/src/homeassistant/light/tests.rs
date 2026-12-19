//! HassLight through the session port, on a fake session placed in the runtime's resource
//! registry: what reaches Home Assistant, what comes out of the outputs, and how a restart
//! restores the light. Ported from Python's `tests/devices/homeassistant/test_nodes.py`
//! (mcurcio/rasl PR 26).

use std::collections::BTreeMap;
use std::sync::Arc;

use rasl_graph::{get_node_type, NodeContext, Resources, Wiring};
use rasl_runtime::ResourceRegistry;
use serde_json::json;

use super::*;
use crate::mqtt::testing::FakeSession;
use crate::mqtt::{session_key, share_session, SessionLease};
use crate::testutil::Pushes;

const DISCOVERY: &str = "homeassistant/light/rasl/living/config";
const STATE: &str = "rasl/living/state";
const COMMAND: &str = "rasl/living/set";

pub(crate) fn light_settings() -> serde_json::Value {
    crate::mqtt::settings::tests::test_env();
    json!({
        "id": "living",
        "name": "Living Room",
        "effects": {"movie": true, "ambient": true},
    })
}

/// A context for `id` on `registry`, whose pushed outputs go to `pushes`.
pub(crate) fn context(
    registry: &Arc<ResourceRegistry>,
    id: &str,
    pushes: &Arc<Pushes>,
) -> NodeContext {
    let pushes = Arc::clone(pushes);
    NodeContext::new(
        id,
        Arc::clone(registry) as Arc<dyn Resources>,
        Wiring::default(),
        |task| {
            tokio::spawn(task);
        },
        move |port| Some(pushes.pusher(port)),
    )
}

/// A fake session shared under `config`'s broker on `registry`, and the test's hold.
pub(crate) async fn share_fake(
    registry: &Arc<ResourceRegistry>,
    config: &EntityConfig,
) -> (Arc<FakeSession>, SessionLease) {
    let fake = FakeSession::new(&config.broker);
    let closing = Arc::clone(&fake);
    let ctx = context(registry, "test", &Pushes::new());
    let lease = share_session(&ctx, &config.broker, Arc::clone(&fake) as _, move || {
        closing.close();
    })
    .await
    .expect("shared");
    (fake, lease)
}

/// The last value pushed to each output.
fn outputs(pushes: &Pushes) -> BTreeMap<String, f32> {
    pushes
        .frames()
        .into_iter()
        .map(|(port, frame)| {
            let value = frame.payload().as_matrix().expect("a matrix").data()[[0, 0]];
            (port, value)
        })
        .collect()
}

fn values(pairs: &[(&str, f32)]) -> BTreeMap<String, f32> {
    pairs.iter().map(|(k, v)| ((*k).to_string(), *v)).collect()
}

fn json_of(payload: &[u8]) -> serde_json::Value {
    serde_json::from_slice(payload).expect("JSON")
}

struct Started {
    node: HassLightNode,
    fake: Arc<FakeSession>,
    lease: SessionLease,
    pushes: Arc<Pushes>,
    ctx: NodeContext,
}

impl Started {
    async fn stop(mut self) {
        self.node.stop(&self.ctx).await.expect("stops");
        self.lease.release().await;
    }
}

async fn started(registry: &Arc<ResourceRegistry>) -> Started {
    let node = HassLightNode::new(HassLightNode::parse(&light_settings()).unwrap());
    let (fake, lease) = share_fake(registry, node.entity()).await;
    start_on(registry, node, fake, lease).await
}

async fn start_on(
    registry: &Arc<ResourceRegistry>,
    mut node: HassLightNode,
    fake: Arc<FakeSession>,
    lease: SessionLease,
) -> Started {
    let pushes = Pushes::new();
    let ctx = context(registry, "living", &pushes);
    node.start(&ctx).await.expect("starts");
    Started {
        node,
        fake,
        lease,
        pushes,
        ctx,
    }
}

#[tokio::test]
async fn test_light_outputs_start_on_full_in_the_first_effect() {
    let registry = Arc::new(ResourceRegistry::new());
    let s = started(&registry).await;
    assert_eq!(
        outputs(&s.pushes),
        values(&[
            ("on", 1.0),
            ("brightness", 1.0),
            ("movie", 1.0),
            ("ambient", 0.0)
        ])
    );
    let frames = s.pushes.frames();
    let payload = |port: &str| {
        frames
            .iter()
            .find(|(p, _)| p == port)
            .map(|(_, f)| f.payload().payload_type())
            .unwrap()
    };
    assert!(std::ptr::eq(payload("on"), &BOOL));
    assert!(std::ptr::eq(payload("brightness"), &MATRIX));
    // One batch: published together at the next tick start
    assert_eq!(s.pushes.batches().len(), 1);
    let filters: Vec<String> = s.fake.filters().into_iter().collect();
    assert_eq!(filters, [COMMAND, STATE, "rasl/status"]);
    assert!(
        s.fake.published().is_empty(),
        "not connected: nothing waited for, nothing sent"
    );
    s.stop().await;
}

#[tokio::test]
async fn test_on_connect_it_publishes_discovery_but_no_state_of_its_own_yet() {
    let registry = Arc::new(ResourceRegistry::new());
    let s = started(&registry).await;
    s.fake.connect();
    let published: Vec<(String, bool)> = s
        .fake
        .published()
        .into_iter()
        .map(|p| (p.topic, p.retain))
        .collect();
    assert_eq!(
        published,
        [
            ("rasl/status".to_string(), true),
            (DISCOVERY.to_string(), true)
        ]
    );
    let discovery = json_of(&s.fake.on(DISCOVERY)[0]);
    assert_eq!(discovery["effect_list"], json!(["movie", "ambient"]));
    assert_eq!(discovery["name"], "Living Room");
    s.stop().await;
}

#[tokio::test]
async fn test_a_command_drives_the_outputs_and_is_echoed_retained() {
    let registry = Arc::new(ResourceRegistry::new());
    let s = started(&registry).await;
    s.fake.connect();
    s.fake.peer_publish(
        COMMAND,
        br#"{"state": "ON", "brightness": 51, "effect": "ambient"}"#,
        false,
    );
    assert_eq!(
        outputs(&s.pushes),
        values(&[
            ("on", 1.0),
            ("brightness", 0.2),
            ("movie", 0.0),
            ("ambient", 1.0)
        ])
    );
    let echoed = s.fake.published().into_iter().last().unwrap();
    assert_eq!((echoed.topic.as_str(), echoed.retain), (STATE, true));
    assert_eq!(
        json_of(&echoed.payload),
        json!({"state": "ON", "brightness": 51, "color_mode": "brightness", "effect": "ambient"})
    );

    s.fake.peer_publish(COMMAND, br#"{"state": "OFF"}"#, false);
    assert_eq!(
        outputs(&s.pushes),
        values(&[
            ("on", 0.0),
            ("brightness", 0.0),
            ("movie", 0.0),
            ("ambient", 1.0)
        ])
    );
    assert_eq!(json_of(s.fake.on(STATE).last().unwrap())["state"], "OFF");

    // Refused and logged: nothing written, nothing published
    let (published, batches) = (s.fake.published().len(), s.pushes.batches().len());
    s.fake
        .peer_publish(COMMAND, br#"{"state": "ON", "effect": "disco"}"#, false);
    assert_eq!(s.fake.published().len(), published);
    assert_eq!(s.pushes.batches().len(), batches);
    s.stop().await;
}

#[tokio::test]
async fn test_a_retained_state_restores_the_light_once() {
    let registry = Arc::new(ResourceRegistry::new());
    let s = started(&registry).await;
    s.fake.connect();
    // Not retained: ignored
    s.fake
        .deliver(STATE, br#"{"state": "ON", "brightness": 64}"#, false);
    assert_eq!(outputs(&s.pushes)["brightness"], 1.0);
    s.fake.deliver(
        STATE,
        br#"{"state": "OFF", "brightness": 128, "effect": "ambient"}"#,
        true,
    );
    assert_eq!(
        outputs(&s.pushes),
        values(&[
            ("on", 0.0),
            ("brightness", 0.0),
            ("movie", 0.0),
            ("ambient", 1.0)
        ])
    );
    assert_eq!(
        json_of(s.fake.on(STATE).last().unwrap()),
        json!({"state": "OFF", "brightness": 128, "color_mode": "brightness", "effect": "ambient"})
    );
    // Its own state is the truth now: a later retained copy is not taken again
    s.fake.deliver(STATE, br#"{"state": "ON"}"#, true);
    assert_eq!(outputs(&s.pushes)["on"], 0.0);
    // ...and it is republished on every reconnect, after the discovery config
    s.fake.disconnect();
    s.fake.clear_published();
    s.fake.connect();
    let topics: Vec<String> = s.fake.published().into_iter().map(|p| p.topic).collect();
    assert_eq!(topics, ["rasl/status", DISCOVERY, STATE]);
    s.stop().await;
}

#[tokio::test]
async fn test_a_command_before_any_retained_state_wins() {
    let registry = Arc::new(ResourceRegistry::new());
    let s = started(&registry).await;
    s.fake.connect();
    s.fake.deliver(COMMAND, br#"{"state": "OFF"}"#, false);
    s.fake
        .deliver(STATE, br#"{"state": "ON", "brightness": 10}"#, true);
    assert_eq!(outputs(&s.pushes)["on"], 0.0);
    s.stop().await;
}

#[tokio::test]
async fn test_an_unreadable_retained_state_is_refused_and_a_readable_one_still_taken() {
    let registry = Arc::new(ResourceRegistry::new());
    let s = started(&registry).await;
    s.fake.connect();
    let before = outputs(&s.pushes);
    s.fake.deliver(STATE, b"not json", true);
    assert_eq!(outputs(&s.pushes), before);
    assert!(s.fake.on(STATE).is_empty());
    s.fake.deliver(STATE, br#"{"state": "OFF"}"#, true);
    assert_eq!(outputs(&s.pushes)["on"], 0.0);
    s.stop().await;
}

#[tokio::test]
async fn test_a_reload_restores_the_last_setting_from_the_session_at_once() {
    let registry = Arc::new(ResourceRegistry::new());
    let old = started(&registry).await;
    old.fake.connect();
    old.fake.peer_publish(
        COMMAND,
        br#"{"state": "ON", "brightness": 51, "effect": "ambient"}"#,
        false,
    );
    let subscribes = old.fake.subscribes().len();

    // Make-before-break: the new node starts while the old one still runs, on the same
    // session, and the broker sends it nothing (no second subscription)
    let mut node = HassLightNode::new(HassLightNode::parse(&light_settings()).unwrap());
    let pushes = Pushes::new();
    let ctx = context(&registry, "living", &pushes);
    node.start(&ctx).await.expect("starts");
    assert_eq!(old.fake.subscribes().len(), subscribes);
    let restored = values(&[
        ("on", 1.0),
        ("brightness", 0.2),
        ("movie", 0.0),
        ("ambient", 1.0),
    ]);
    assert_eq!(outputs(&pushes), restored);
    // Its first frames are the restored state: the initial state never reaches the outputs
    assert_eq!(pushes.batches().len(), 1);

    // The old node goes; the new one is the light now
    let Started {
        node: mut old_node,
        fake,
        lease,
        ctx: old_ctx,
        ..
    } = old;
    old_node.stop(&old_ctx).await.unwrap();
    fake.peer_publish(COMMAND, br#"{"state": "OFF"}"#, false);
    assert_eq!(outputs(&pushes)["on"], 0.0);
    assert_eq!(outputs(&pushes)["ambient"], 1.0);
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

#[tokio::test]
async fn test_a_restart_restores_the_last_setting() {
    let registry = Arc::new(ResourceRegistry::new());
    let s = started(&registry).await;
    s.fake.connect();
    s.fake.peer_publish(
        COMMAND,
        br#"{"state": "ON", "brightness": 51, "effect": "ambient"}"#,
        false,
    );
    let Started {
        mut node,
        fake,
        lease,
        ctx,
        ..
    } = s;
    node.stop(&ctx).await.unwrap();

    // A new node on the same session: the broker's retained state comes back on subscribe
    let node = HassLightNode::new(HassLightNode::parse(&light_settings()).unwrap());
    let s = start_on(&registry, node, fake, lease).await;
    assert_eq!(
        outputs(&s.pushes),
        values(&[
            ("on", 1.0),
            ("brightness", 0.2),
            ("movie", 0.0),
            ("ambient", 1.0)
        ])
    );
    s.stop().await;
}

#[tokio::test]
async fn test_an_outage_leaves_the_outputs_as_they_are() {
    let registry = Arc::new(ResourceRegistry::new());
    let s = started(&registry).await;
    s.fake.connect();
    s.fake
        .deliver(COMMAND, br#"{"state": "ON", "brightness": 51}"#, false);
    let before = outputs(&s.pushes);
    let batches = s.pushes.batches().len();
    s.fake.disconnect();
    assert_eq!(outputs(&s.pushes), before);
    assert_eq!(s.pushes.batches().len(), batches);
    s.stop().await;
}

#[tokio::test]
async fn test_stopping_the_last_node_closes_the_session() {
    let registry = Arc::new(ResourceRegistry::new());
    let s = started(&registry).await;
    let key = session_key(&s.node.entity().broker);
    assert_eq!(registry.holders(&key), Some(2));
    let fake = Arc::clone(&s.fake);
    s.stop().await;
    assert!(fake.is_closed());
    assert_eq!(registry.holders(&key), None);
    assert!(fake.filters().is_empty());
}

#[test]
fn test_effects_may_not_shadow_outputs_or_repeat_and_are_port_names() {
    for effects in [
        json!({"on": true}),
        json!({"brightness": true}),
        json!(["movie", "movie"]),
        json!(["1st"]),
        json!(["a-b"]),
    ] {
        let mut settings = light_settings();
        settings["effects"] = effects.clone();
        let e = HassLightNode::parse(&settings).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("effects"), "{effects}: {e}");
    }
}

#[test]
fn test_effects_are_bool_outputs_a_crossfade_and_math_can_read() {
    let node = (get_node_type("HassLight").unwrap().build)(&light_settings()).unwrap();
    let names: Vec<&str> = node.outputs().names().collect();
    assert_eq!(names, ["on", "brightness", "movie", "ambient"]);
    for (name, spec) in node.outputs().iter() {
        assert!(spec.pushed, "{name}");
        assert_eq!(spec.count, CountSpec::Fixed(1), "{name}");
    }
    assert_eq!(
        node.outputs().get("brightness").unwrap().produces.resolve(),
        Some(&MATRIX)
    );
    assert!(!node.has_pull());
    assert!(node.inputs().is_empty());
}

#[test]
fn test_unknown_settings_are_refused_and_the_schema_lists_every_setting() {
    let mut settings = light_settings();
    settings["colour"] = json!(1);
    let e = HassLightNode::parse(&settings).unwrap_err();
    assert_eq!(e.field.as_deref(), Some("colour"));
    let schema = (get_node_type("HassLight").unwrap().schema)();
    let properties: Vec<&String> = schema["properties"].as_object().unwrap().keys().collect();
    for name in [
        "id",
        "metadata",
        "effects",
        "fps",
        "discovery_prefix",
        "object_id",
        "name",
    ] {
        assert!(
            properties.iter().any(|p| *p == name),
            "{name}: {properties:?}"
        );
    }
    // The broker is rasl's, from its environment: no node names one
    for name in [
        "broker",
        "port",
        "tls",
        "tls_ca",
        "username",
        "password_env",
        "client_id",
    ] {
        assert!(!properties.iter().any(|p| *p == name), "{name}");
        let mut settings = light_settings();
        settings[name] = json!("x");
        let e = HassLightNode::parse(&settings).unwrap_err();
        assert_eq!(e.field.as_deref(), Some(name), "{e}");
    }
    assert!(schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r == "id"));
}

fn colour_settings() -> serde_json::Value {
    let mut settings = light_settings();
    settings["color_modes"] = json!({"hs": true, "rgb": true, "color_temp": true});
    settings["min_kelvin"] = json!(2200);
    settings
}

async fn started_with(registry: &Arc<ResourceRegistry>, settings: &serde_json::Value) -> Started {
    let node = HassLightNode::new(HassLightNode::parse(settings).unwrap());
    let (fake, lease) = share_fake(registry, node.entity()).await;
    start_on(registry, node, fake, lease).await
}

/// The last colour pushed: its model and its one row.
fn colour(pushes: &Pushes) -> (String, Vec<f32>) {
    let frame = pushes
        .frames()
        .into_iter()
        .rfind(|(port, _)| port == "color")
        .expect("a colour was pushed")
        .1;
    let matrix = frame.payload().as_matrix().unwrap().clone();
    assert!(matrix.payload_type().is_a(&rasl_color::COLOR));
    assert_eq!(matrix.count(), 1);
    (
        rasl_color::payloads::model_of(&matrix)
            .unwrap()
            .name()
            .to_string(),
        matrix.data().iter().copied().collect(),
    )
}

#[tokio::test]
async fn test_the_colour_output_follows_the_mode_home_assistant_sends() {
    let registry = Arc::new(ResourceRegistry::new());
    let s = started_with(&registry, &colour_settings()).await;
    // White in the first mode listed (hs) before any command
    assert_eq!(colour(&s.pushes), ("hsv".to_string(), vec![0.0, 0.0, 1.0]));
    s.fake.connect();
    let discovery = json_of(&s.fake.on(DISCOVERY)[0]);
    assert_eq!(
        discovery["supported_color_modes"],
        json!(["hs", "rgb", "color_temp"])
    );
    assert_eq!(discovery["min_kelvin"], 2200);

    for (command, model, row, echo) in [
        (
            json!({"state": "ON", "color": {"h": 180, "s": 50}}),
            "hsv",
            vec![0.5, 0.5, 1.0],
            json!({"color_mode": "hs", "color": {"h": 180.0, "s": 50.0}}),
        ),
        (
            json!({"color": {"r": 255, "g": 0, "b": 51}}),
            "srgb",
            vec![1.0, 0.0, 0.2],
            json!({"color_mode": "rgb", "color": {"r": 255, "g": 0, "b": 51}}),
        ),
        (
            json!({"color_temp": 5250}),
            "hsbk",
            vec![0.0, 0.0, 1.0, 0.5],
            json!({"color_mode": "color_temp", "color_temp": 5250}),
        ),
    ] {
        s.fake
            .peer_publish(COMMAND, command.to_string().as_bytes(), false);
        let (got, data) = colour(&s.pushes);
        assert_eq!(got, model, "{command}");
        assert_eq!(data.len(), row.len());
        for (a, b) in data.iter().zip(&row) {
            assert!((a - b).abs() < 1e-6, "{command}: {data:?}");
        }
        let echoed = json_of(s.fake.on(STATE).last().unwrap());
        for (key, value) in echo.as_object().unwrap() {
            assert_eq!(&echoed[key], value, "{command}: {echoed}");
        }
    }
    // A mode the light does not offer is refused: nothing written, nothing published
    let (published, batches) = (s.fake.published().len(), s.pushes.batches().len());
    s.fake
        .peer_publish(COMMAND, br#"{"color": {"x": 0.3, "y": 0.3}}"#, false);
    assert_eq!(s.fake.published().len(), published);
    assert_eq!(s.pushes.batches().len(), batches);
    s.stop().await;
}

#[tokio::test]
async fn test_a_restart_restores_the_colour_in_its_mode() {
    let registry = Arc::new(ResourceRegistry::new());
    let s = started_with(&registry, &colour_settings()).await;
    s.fake.connect();
    s.fake.peer_publish(
        COMMAND,
        br#"{"state": "ON", "color": {"r": 0, "g": 255, "b": 0}}"#,
        false,
    );
    let Started {
        mut node,
        fake,
        lease,
        ctx,
        ..
    } = s;
    node.stop(&ctx).await.unwrap();
    let node = HassLightNode::new(HassLightNode::parse(&colour_settings()).unwrap());
    let s = start_on(&registry, node, fake, lease).await;
    assert_eq!(colour(&s.pushes), ("srgb".to_string(), vec![0.0, 1.0, 0.0]));
    s.stop().await;
}

#[test]
fn test_colour_modes_add_the_colour_output_and_reserve_its_name() {
    let node = (get_node_type("HassLight").unwrap().build)(&colour_settings()).unwrap();
    let names: Vec<&str> = node.outputs().names().collect();
    assert_eq!(names, ["on", "brightness", "color", "movie", "ambient"]);
    let color = node.outputs().get("color").unwrap();
    assert!(color.pushed);
    assert_eq!(color.count, CountSpec::Fixed(1));
    assert_eq!(color.produces.resolve(), Some(&rasl_color::COLOR));
    // An effect may be named color only on a light without colour
    let mut settings = colour_settings();
    settings["effects"] = json!({"color": true});
    let e = HassLightNode::parse(&settings).unwrap_err();
    assert_eq!(e.field.as_deref(), Some("effects"));
    let mut settings = light_settings();
    settings["effects"] = json!({"color": true});
    assert!(HassLightNode::parse(&settings).is_ok());
    for (key, value) in [
        ("color_modes", json!({"white": true})),
        ("min_kelvin", json!(1000)),
    ] {
        let mut settings = colour_settings();
        settings[key] = value;
        let e = HassLightNode::parse(&settings).unwrap_err();
        assert_eq!(e.field.as_deref(), Some(key), "{e}");
    }
}

#[test]
fn test_the_colour_output_feeds_a_color_node_and_a_colour_sink_in_a_graph() {
    // The Color node registers through `inventory`, which links only a crate that is named
    use rasl_nodes as _;
    let mut builder = rasl_graph::GraphBuilder::new();
    for (ty, config) in [
        ("HassLight", colour_settings()),
        ("Color", json!({"id": "rgb", "model": "srgb"})),
        ("LifxSink", json!({"id": "bulb", "target": "192.0.2.1"})),
    ] {
        let node = (get_node_type(ty).unwrap().build)(&config).unwrap();
        builder.add_node(node).unwrap();
    }
    builder
        .connect("living", "color", "rgb", "color", None, None, 1, None)
        .unwrap();
    builder
        .connect("living", "color", "bulb", "color", None, None, 1, None)
        .unwrap();
    builder
        .build(false)
        .expect("a colour of any model wires in");
}
