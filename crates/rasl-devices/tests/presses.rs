//! Presses as counts, end to end on the real runtime (inline, ticked by hand) and its real
//! resource registry, with a fake MQTT session standing in for the broker: Home Assistant
//! presses a button whose `pressed` is CueStacks' `go`, and no press is lost, doubled or
//! invented, whatever the stacks' pull rates, across the start, across a reload that
//! restarts the button, points it at another entity, or rewires `go`.

use std::sync::{Arc, Once};

use rasl_devices::homeassistant::HassButtonNode;
use rasl_devices::mqtt::testing::FakeSession;
use rasl_devices::mqtt::{share_session, SessionLease};
use rasl_graph::{get_node_type, GraphBuilder, Node, NodeContext, TickContext, Wiring};
use rasl_nodes::effects::cue_stack::CueStackNode;
use rasl_runtime::{PlanUpdate, RunPlan, Runtime, RuntimeOptions, ShowMode, SimClock, Updater};
use serde_json::{json, Value};

const CUES: usize = 6;

/// The broker every node of this binary names (never reached: the fake stands in).
fn env() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| std::env::set_var("MQTT_HOST", "mqtt.example.lan"));
}

fn build(ty: &str, config: &Value) -> Box<dyn Node> {
    env();
    (get_node_type(ty).unwrap().build)(config).unwrap_or_else(|e| panic!("{ty}: {e}"))
}

/// Buttons (id, settings), stacks of `CUES` cues each, a look into every cue, and `go`
/// edges (button, stack).
fn plan(
    buttons: &[(&str, Value)],
    stacks: &[&str],
    go: &[(&str, &str)],
) -> (RunPlan, Vec<rasl_runtime::NamedNode>) {
    let mut configs: Vec<(&str, Value)> = buttons
        .iter()
        .map(|(_, settings)| ("HassButton", settings.clone()))
        .collect();
    configs.push((
        "literal",
        json!({"id": "look", "payload_kind": "matrix", "literal_value": "[[1.0]]"}),
    ));
    let cues: Vec<Value> = (0..CUES).map(|_| json!({})).collect();
    for stack in stacks {
        configs.push(("CueStack", json!({"id": stack, "cues": cues})));
    }
    let mut builder = GraphBuilder::new();
    for (ty, config) in &configs {
        builder.add_node(build(ty, config)).unwrap();
    }
    for stack in stacks {
        for i in 0..CUES {
            builder
                .connect(
                    "look",
                    "out",
                    stack,
                    &format!("cue{i}"),
                    None,
                    None,
                    1,
                    None,
                )
                .unwrap();
        }
    }
    for (button, stack) in go {
        builder
            .connect(button, "pressed", stack, "go", None, None, 1, None)
            .unwrap();
    }
    let mut plan = builder.build(true).unwrap();
    for (ty, config) in configs {
        let id = config["id"].as_str().unwrap().to_string();
        plan.set_node_info(&id, ty, config);
    }
    RunPlan::from_execution_plan(plan)
}

/// A runtime over `plan`, inline on a simulated clock, with the fake session in its
/// registry, ticked by hand.
struct Rig {
    rt: Runtime,
    updater: Updater,
    clock: SimClock,
    fake: Arc<FakeSession>,
    session: Option<SessionLease>,
    n: u64,
}

impl Rig {
    async fn new((plan, nodes): (RunPlan, Vec<rasl_runtime::NamedNode>)) -> Self {
        env();
        let clock = SimClock::new();
        let options = RuntimeOptions {
            clock: Some(Arc::new(clock.clone())),
            show: ShowMode::Inline,
            ..RuntimeOptions::default()
        };
        let (mut rt, updater) = Runtime::new(plan, nodes, options).unwrap();
        let broker = HassButtonNode::parse(&json!({"id": "any"}))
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
        Self {
            rt,
            updater,
            clock,
            fake,
            session: Some(session),
            n: 0,
        }
    }

    /// One tick 0.1 s after the last, pulling `stacks`.
    async fn tick(&mut self, stacks: &[&str]) {
        self.n += 1;
        let t = 0.1 * self.n as f64;
        self.clock.set(t);
        self.rt
            .tick(&TickContext::new(self.n, t, 0.1, t), stacks)
            .await;
    }

    /// Home Assistant presses the entity `object_id`.
    fn press(&self, object_id: &str) {
        self.fake
            .peer_publish(&format!("rasl/{object_id}/set"), b"PRESS", false);
    }

    fn cue(&self, stack: &str) -> usize {
        self.rt
            .node(stack)
            .unwrap()
            .as_any()
            .downcast_ref::<CueStackNode>()
            .unwrap()
            .cue()
    }

    async fn update(&mut self, update: PlanUpdate) {
        self.updater.update_now(&mut self.rt, update).await.unwrap();
    }

    /// Give the session back (the nodes still hold it), stop every node, and check that
    /// nothing is left held: the press counts closed with their nodes.
    async fn finish(mut self) {
        if let Some(session) = self.session.take() {
            session.release().await;
        }
        self.rt.stop_nodes().await;
        rasl_runtime::testing::assert_released(&self.rt).await;
    }
}

fn go_button() -> (&'static str, Value) {
    ("go", json!({"id": "go"}))
}

#[tokio::test]
async fn test_three_presses_reach_two_stacks_read_at_different_rates() {
    let mut r = Rig::new(plan(
        &[go_button()],
        &["fast", "slow"],
        &[("go", "fast"), ("go", "slow")],
    ))
    .await;
    r.tick(&["fast", "slow"]).await;
    // The first press after the start moves each stack one cue
    r.press("go");
    r.tick(&["fast", "slow"]).await;
    assert_eq!((r.cue("fast"), r.cue("slow")), (1, 1));
    // Three presses: `fast` is pulled at every tick, `slow` once after all three
    r.press("go");
    r.tick(&["fast"]).await;
    r.press("go");
    r.press("go");
    r.tick(&["fast"]).await;
    r.tick(&["fast"]).await;
    assert_eq!((r.cue("fast"), r.cue("slow")), (4, 1));
    r.tick(&["fast", "slow"]).await;
    assert_eq!(
        (r.cue("fast"), r.cue("slow")),
        (4, 4),
        "none lost or doubled"
    );
    // Nothing is invented while nobody presses
    for _ in 0..5 {
        r.tick(&["fast", "slow"]).await;
    }
    assert_eq!((r.cue("fast"), r.cue("slow")), (4, 4));
    r.finish().await;
}

#[tokio::test]
async fn test_a_reload_that_restarts_the_button_loses_and_doubles_nothing() {
    let p = || plan(&[go_button()], &["stack"], &[("go", "stack")]);
    let mut r = Rig::new(p()).await;
    r.tick(&["stack"]).await;
    r.press("go");
    r.tick(&["stack"]).await;
    assert_eq!(r.cue("stack"), 1);
    // The button restarts (make-before-break) with no press in the overlap
    let mut update = PlanUpdate::new(p().0);
    update.restarted = vec!["go".into()];
    update.nodes = vec![("go".into(), build("HassButton", &json!({"id": "go"})))];
    r.update(update).await;
    for _ in 0..3 {
        r.tick(&["stack"]).await;
    }
    assert_eq!(r.cue("stack"), 1, "the restart is no press");
    // The first press after it moves the stack once
    r.press("go");
    r.tick(&["stack"]).await;
    assert_eq!(r.cue("stack"), 2);
    r.tick(&["stack"]).await;
    assert_eq!(r.cue("stack"), 2);
    r.finish().await;
}

#[tokio::test]
async fn test_a_reload_pointing_the_button_at_another_entity_starts_fresh() {
    let mut r = Rig::new(plan(&[go_button()], &["stack"], &[("go", "stack")])).await;
    r.tick(&["stack"]).await;
    r.press("go");
    r.press("go");
    r.tick(&["stack"]).await;
    assert_eq!(r.cue("stack"), 2);
    // The same node id, now the entity `next`, whose count is 0 of another source
    let next = json!({"id": "go", "object_id": "next"});
    let mut update =
        PlanUpdate::new(plan(&[("go", next.clone())], &["stack"], &[("go", "stack")]).0);
    update.restarted = vec!["go".into()];
    update.nodes = vec![("go".into(), build("HassButton", &next))];
    r.update(update).await;
    r.tick(&["stack"]).await;
    assert_eq!(r.cue("stack"), 2, "another entity's count is no press");
    // The old entity no longer moves it; the new one does, once per press
    r.press("go");
    r.tick(&["stack"]).await;
    assert_eq!(r.cue("stack"), 2);
    r.press("next");
    r.tick(&["stack"]).await;
    assert_eq!(r.cue("stack"), 3);
    r.finish().await;
}

#[tokio::test]
async fn test_a_reload_that_rewires_go_takes_nothing_from_the_new_button() {
    let buttons = [go_button(), ("other", json!({"id": "other"}))];
    let mut r = Rig::new(plan(&buttons, &["stack"], &[("go", "stack")])).await;
    r.tick(&["stack"]).await;
    // Presses of a button not wired to go move nothing
    r.press("other");
    r.press("other");
    r.tick(&["stack"]).await;
    assert_eq!(r.cue("stack"), 0);
    // Rewire go to `other`: the stack is kept; `other`'s count of 2 is a first reading
    let mut update = PlanUpdate::new(plan(&buttons, &["stack"], &[("other", "stack")]).0);
    update.rerouted = vec!["stack".into()];
    r.update(update).await;
    r.tick(&["stack"]).await;
    assert_eq!(r.cue("stack"), 0, "the rewire is no press");
    r.press("go");
    r.tick(&["stack"]).await;
    assert_eq!(r.cue("stack"), 0);
    r.press("other");
    r.tick(&["stack"]).await;
    assert_eq!(r.cue("stack"), 1);
    r.finish().await;
}
