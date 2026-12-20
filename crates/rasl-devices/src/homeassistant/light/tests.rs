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
    wired_context(registry, id, pushes, &[])
}

/// [`context`] with the inputs `inputs` connected.
pub(crate) fn wired_context(
    registry: &Arc<ResourceRegistry>,
    id: &str,
    pushes: &Arc<Pushes>,
    inputs: &[&str],
) -> NodeContext {
    let pushes = Arc::clone(pushes);
    let mut wiring = Wiring::default();
    wiring
        .inputs
        .extend(inputs.iter().map(|i| std::sync::Arc::<str>::from(*i)));
    NodeContext::new(
        id,
        Arc::clone(registry) as Arc<dyn Resources>,
        wiring,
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
async fn test_on_connect_it_publishes_discovery_then_its_initial_state_so_ha_never_shows_unknown() {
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
            (DISCOVERY.to_string(), true),
            (STATE.to_string(), true)
        ]
    );
    let initial = json_of(&s.fake.on(STATE)[0]);
    assert_eq!(
        (
            &initial["state"],
            &initial["brightness"],
            &initial["effect"]
        ),
        (&json!("ON"), &json!(255), &json!("movie"))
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
    let published = s.fake.on(STATE).len();
    s.fake.deliver(STATE, b"not json", true);
    assert_eq!(outputs(&s.pushes), before);
    assert_eq!(s.fake.on(STATE).len(), published, "nothing more published");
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

#[tokio::test]
async fn test_a_retained_state_the_broker_holds_still_replaces_the_initial_one() {
    let registry = Arc::new(ResourceRegistry::new());
    let s = started(&registry).await;
    // Retained before rasl connects: the subscription receives it before the initial
    // state is published behind it
    s.fake
        .peer_publish(STATE, br#"{"state": "OFF", "brightness": 10}"#, true);
    s.fake.connect();
    assert_eq!(outputs(&s.pushes)["on"], 0.0);
    let last = json_of(s.fake.on(STATE).last().unwrap());
    assert_eq!(
        (&last["state"], &last["brightness"]),
        (&json!("OFF"), &json!(10))
    );
    assert_eq!(
        json_of(&s.fake.retained(STATE).unwrap())["state"],
        "OFF",
        "the broker keeps the setting"
    );
    s.stop().await;
}

/// Every colour mode, white last (it needs one of the others).
fn every_mode_settings() -> serde_json::Value {
    let mut settings = light_settings();
    settings["color_modes"] = json!({
        "rgb": true, "rgbw": true, "rgbww": true, "hs": true, "xy": true,
        "color_temp": true, "white": true
    });
    settings
}

/// The last colour frame pushed, through a `Color` node set to sRGB: its one row.
fn as_srgb(pushes: &Pushes) -> [f32; 3] {
    use rasl_nodes as _;
    let frame = pushes
        .frames()
        .into_iter()
        .rfind(|(port, _)| port == "color")
        .expect("a colour was pushed")
        .1;
    let mut node =
        (get_node_type("Color").unwrap().build)(&json!({"id": "rgb", "model": "srgb"})).unwrap();
    let mut io = rasl_graph::testing::TestIo::for_node(&*node);
    io.set("color", frame);
    rasl_graph::testing::pull(&mut *node, &crate::testutil::TICK, &mut io).unwrap();
    let out = io
        .last("color")
        .unwrap()
        .payload()
        .as_matrix()
        .unwrap()
        .clone();
    assert_eq!(
        rasl_color::payloads::model_of(&out),
        Some(rasl_color::Model::Srgb)
    );
    let d = out.data();
    [d[[0, 0]], d[[0, 1]], d[[0, 2]]]
}

/// Hue (turns) and saturation (HSV) of an sRGB colour.
fn hue_saturation(rgb: [f32; 3]) -> (f32, f32) {
    let hsv = rasl_color::convert(
        ndarray::arr2(&[rgb]).view(),
        rasl_color::Model::Srgb,
        rasl_color::Model::Hsv,
    )
    .unwrap();
    (hsv[[0, 0]], hsv[[0, 1]])
}

#[tokio::test]
async fn test_every_mode_s_colour_frame_converts_to_the_srgb_colour_home_assistant_meant() {
    let registry = Arc::new(ResourceRegistry::new());
    let s = started_with(&registry, &every_mode_settings()).await;
    s.fake.connect();
    let discovery = json_of(&s.fake.on(DISCOVERY)[0]);
    assert_eq!(
        discovery["supported_color_modes"],
        json!(["rgb", "rgbw", "rgbww", "hs", "xy", "color_temp", "white"])
    );
    let orange = [1.0, 128.0 / 255.0, 0.0];
    // Each mode's command and the sRGB colour it must come to; the whites of rgbw and rgbww
    // have no colour of their own and drop out
    for (command, srgb) in [
        (json!({"color": {"r": 255, "g": 128, "b": 0}}), orange),
        (
            json!({"color": {"r": 255, "g": 128, "b": 0, "w": 77}}),
            orange,
        ),
        (
            json!({"color": {"r": 255, "g": 128, "b": 0, "c": 10, "w": 20}}),
            orange,
        ),
        (json!({"color": {"h": 30, "s": 100}}), [1.0, 0.5, 0.0]),
        (json!({"white": 255}), [1.0, 1.0, 1.0]),
    ] {
        s.fake
            .peer_publish(COMMAND, command.to_string().as_bytes(), false);
        let got = as_srgb(&s.pushes);
        for (a, b) in got.iter().zip(&srgb) {
            assert!((a - b).abs() < 2e-3, "{command}: {got:?} != {srgb:?}");
        }
    }
    // xy: the hue and saturation of the chromaticity Home Assistant sent (worked from the
    // sRGB matrix; a luminance of 1 gave orange 0.125 and warm white a saturation of 0.287)
    for ((x, y), (hue, saturation)) in [
        ((0.55, 0.40), (0.077, 0.979)),
        ((0.4, 0.38), (0.076, 0.421)),
    ] {
        let command = json!({"color": {"x": x, "y": y}});
        s.fake
            .peer_publish(COMMAND, command.to_string().as_bytes(), false);
        let rgb = as_srgb(&s.pushes);
        let (h, sat) = hue_saturation(rgb);
        assert!((h - hue).abs() < 0.005, "{command}: hue {h} ({rgb:?})");
        assert!(
            (sat - saturation).abs() < 0.01,
            "{command}: saturation {sat}"
        );
        assert!(rgb.iter().copied().fold(0.0, f32::max) > 0.998, "{rgb:?}");
        // The echo is the x and y Home Assistant sent
        let echoed = json_of(s.fake.on(STATE).last().unwrap());
        assert_eq!(echoed["color"], json!({"x": x, "y": y}), "{echoed}");
    }
    // A warm white temperature: red full, blue least
    s.fake
        .peer_publish(COMMAND, br#"{"color_temp": 2700}"#, false);
    let [r, g, b] = as_srgb(&s.pushes);
    assert!(r > 0.99 && r > g && g > b, "{:?}", [r, g, b]);
    s.stop().await;
}

#[tokio::test]
async fn test_white_sets_brightness_and_is_echoed_as_white_mode() {
    let registry = Arc::new(ResourceRegistry::new());
    let s = started_with(&registry, &every_mode_settings()).await;
    s.fake.connect();
    s.fake
        .peer_publish(COMMAND, br#"{"state": "ON", "white": 51}"#, false);
    assert!((outputs(&s.pushes)["brightness"] - 0.2).abs() < 1e-6);
    assert_eq!(colour(&s.pushes), ("srgb".to_string(), vec![1.0, 1.0, 1.0]));
    let echoed = json_of(s.fake.on(STATE).last().unwrap());
    assert_eq!(
        (&echoed["color_mode"], &echoed["brightness"]),
        (&json!("white"), &json!(51))
    );
    assert!(echoed.get("color").is_none(), "{echoed}");
    // A restart restores white mode at its brightness
    let restored = Arc::new(ResourceRegistry::new());
    let again = started_with(&restored, &every_mode_settings()).await;
    again
        .fake
        .peer_publish(STATE, &s.fake.on(STATE).last().unwrap().clone(), true);
    again.fake.connect();
    assert_eq!(colour(&again.pushes).1, vec![1.0, 1.0, 1.0]);
    assert!((outputs(&again.pushes)["brightness"] - 0.2).abs() < 1e-6);
    assert_eq!(
        json_of(&again.fake.retained(STATE).unwrap())["color_mode"],
        "white"
    );
    again.stop().await;
    // Refused: white with brightness or a colour, out of range, or on a light without white
    let (published, batches) = (s.fake.published().len(), s.pushes.batches().len());
    for bad in [
        json!({"white": 10, "brightness": 10}),
        json!({"white": 10, "color": {"h": 1, "s": 1}}),
        json!({"white": 256}),
        json!({"white": 1.5}),
    ] {
        s.fake
            .peer_publish(COMMAND, bad.to_string().as_bytes(), false);
    }
    assert_eq!(s.fake.published().len(), published);
    assert_eq!(s.pushes.batches().len(), batches);
    s.stop().await;
    let no_white = started_with(&Arc::new(ResourceRegistry::new()), &colour_settings()).await;
    let batches = no_white.pushes.batches().len();
    no_white.fake.connect();
    no_white
        .fake
        .peer_publish(COMMAND, br#"{"white": 10}"#, false);
    assert_eq!(no_white.pushes.batches().len(), batches);
    no_white.stop().await;
}

#[test]
fn test_white_needs_a_colour_mode_beside_it() {
    for modes in [
        json!({"white": true}),
        json!({"color_temp": true, "white": true}),
    ] {
        let mut settings = light_settings();
        settings["color_modes"] = modes.clone();
        let e = HassLightNode::parse(&settings).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("color_modes"), "{modes}");
        assert!(e.message.contains("white needs a colour mode"), "{e}");
    }
    for modes in [
        json!({"rgbww": true, "white": true}),
        json!({"white": true, "xy": true}),
    ] {
        let mut settings = light_settings();
        settings["color_modes"] = modes.clone();
        assert!(HassLightNode::parse(&settings).is_ok(), "{modes}");
    }
}

#[tokio::test]
async fn test_effects_may_carry_labels_home_assistant_lists_sends_and_is_sent() {
    let registry = Arc::new(ResourceRegistry::new());
    let mut settings = light_settings();
    settings["effects"] = json!({"movie": "Movie night", "ambient": true});
    let s = started_with(&registry, &settings).await;
    let names: Vec<&str> = s.node.outputs().names().collect();
    assert_eq!(names, ["on", "brightness", "movie", "ambient"]);
    s.fake.connect();
    let discovery = json_of(&s.fake.on(DISCOVERY)[0]);
    assert_eq!(discovery["effect_list"], json!(["Movie night", "ambient"]));
    assert_eq!(json_of(&s.fake.on(STATE)[0])["effect"], "Movie night");
    s.fake
        .peer_publish(COMMAND, br#"{"effect": "ambient"}"#, false);
    assert_eq!(outputs(&s.pushes)["ambient"], 1.0);
    s.fake
        .peer_publish(COMMAND, br#"{"effect": "Movie night"}"#, false);
    assert_eq!(outputs(&s.pushes)["movie"], 1.0);
    assert_eq!(
        json_of(s.fake.on(STATE).last().unwrap())["effect"],
        "Movie night"
    );
    // The port name is not what Home Assistant sends
    s.fake
        .peer_publish(COMMAND, br#"{"effect": "ambient"}"#, false);
    s.fake
        .peer_publish(COMMAND, br#"{"effect": "movie"}"#, false);
    assert_eq!(outputs(&s.pushes)["ambient"], 1.0);
    s.stop().await;
    // A restart restores the effect by its label
    let again = started_with(&Arc::new(ResourceRegistry::new()), &settings).await;
    again
        .fake
        .peer_publish(STATE, br#"{"state": "ON", "effect": "ambient"}"#, true);
    again.fake.connect();
    assert_eq!(outputs(&again.pushes)["ambient"], 1.0);
    again.stop().await;
}
