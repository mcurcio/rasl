//! Graph-owned clocks end to end: a config's nested graphs each run on their own clock, so a
//! command sent to a graph moves everything inside it in step while the rest of the show
//! keeps its time; a command on the show's clock (`""`) moves everything.

use std::any::Any;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use rasl_app::engine::Engine;
use rasl_graph::{
    parse_node_config, register_node, ClockId, ConfigValue, InputPortSpec, Node, NodeBase,
    NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, ShowTime,
    TickContext, Wiring,
};
use rasl_runtime::{ClockCommand, Runtime, ShowMode, SimClock};
use rasl_signal::timewarp::Ease;

type Seen = Arc<Mutex<BTreeMap<String, Vec<f32>>>>;

/// Every first value each node publishes, by node.
struct Recorder(Seen);

impl rasl_runtime::TickObserver for Recorder {
    fn published(&mut self, node: &str, _: &str, frame: &rasl_signal::Frame) {
        if let Some(m) = frame.payload().as_matrix() {
            let mut seen = self.0.lock().unwrap();
            seen.entry(node.to_string())
                .or_default()
                .push(m.data()[[0, 0]]);
        }
    }
    fn input(&mut self, _: &str, _: &str, _: &rasl_signal::Frame) {}
    fn failed(&mut self, node: &str, error: &rasl_graph::NodeError) {
        panic!("{node} failed: {error}");
    }
}

/// The show times each `ShowProbe` was pulled with, by node id (tests run in parallel).
static PROBED: Mutex<BTreeMap<String, Vec<(f64, ShowTime)>>> = Mutex::new(BTreeMap::new());

/// `ShowProbe`: a sink at 10 Hz with no ports that records each tick's `t` and `show`.
struct ShowProbe {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
}

impl Node for ShowProbe {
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
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn pull_rate(&self, _: &Wiring) -> Option<f64> {
        Some(10.0)
    }
    fn pull(&mut self, tick: &TickContext, _: &mut dyn PortIo) -> Result<(), NodeError> {
        PROBED
            .lock()
            .unwrap()
            .entry(self.id().to_owned())
            .or_default()
            .push((tick.t, tick.show));
        Ok(())
    }
}

fn probe(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    let (base, _) = parse_node_config::<serde_json::Map<String, ConfigValue>>(config)?;
    Ok(Box::new(ShowProbe {
        base: NodeBase::new(&base),
        inputs: PortSpecs::new(Vec::<(&'static str, InputPortSpec)>::new()),
        outputs: PortSpecs::new(Vec::<(&'static str, OutputPortSpec)>::new()),
    }))
}

fn probe_schema() -> ConfigValue {
    serde_json::json!({
        "type": "object",
        "properties": {"id": {"type": "string"}},
        "required": ["id"],
    })
}

register_node!(NodeType::new(
    "ShowProbe",
    NodeKind::Sink,
    probe,
    probe_schema
));

/// `text` loaded from a file of its own, as a runtime on a simulated clock, started, with a
/// recorder on what its nodes publish.
async fn started(name: &str, text: &str) -> (Runtime, rasl_runtime::Updater, SimClock, Seen) {
    let dir = std::env::temp_dir().join(format!("rasl-clocks-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("clocks.conf");
    std::fs::write(&path, text).unwrap();
    let engine = Engine::load(&path);
    std::fs::remove_dir_all(&dir).unwrap();
    let clock = SimClock::new();
    let (mut runtime, updater) = engine
        .unwrap()
        .into_runtime(Some(Arc::new(clock.clone())), ShowMode::Inline)
        .unwrap();
    let seen: Seen = Arc::default();
    runtime.executor_mut().observer = Some(Box::new(Recorder(seen.clone())));
    runtime.start_nodes().await.unwrap();
    (runtime, updater, clock, seen)
}

/// Run tick `n` (10 Hz) of `sinks`.
async fn tick(runtime: &mut Runtime, clock: &SimClock, n: u32, sinks: &[&str]) {
    let t = f64::from(n) * 0.1;
    clock.set(t);
    runtime
        .tick(&TickContext::new(u64::from(n), t, 0.1, t), sinks)
        .await;
}

/// Two Waveforms in one nested graph, `pair`, and one outside it.
const PAIR: &str = "graph Pair {
    node Waveform one { shape sawtooth; frequency_hz 1; output_channels 1; }
    node Waveform two { shape sawtooth; frequency_hz 1; output_channels 1; }
    output a one;
    output b two;
}
graph {
    node Pair pair;
    node Waveform wall { shape sawtooth; frequency_hz 1; output_channels 1; }
    node ConsoleSink a { fps 10; connect pair.a; }
    node ConsoleSink b { fps 10; connect pair.b; }
    node ConsoleSink c { fps 10; connect wall; }
}
";

#[tokio::test]
async fn two_waveforms_in_a_nested_graph_stay_locked_through_its_commands() {
    let (mut runtime, _updater, clock, seen) = started("pair", PAIR).await;
    let pair = ClockId(2);
    let mut shown = Vec::new();
    for n in 0..50u32 {
        clock.set(f64::from(n) * 0.1);
        match n {
            10 => runtime
                .clock_command(
                    "pair",
                    ClockCommand::SetRate {
                        rate: 0.5,
                        seconds: 1.0,
                    },
                )
                .unwrap(),
            30 => runtime
                .clock_command("pair", ClockCommand::Stop { seconds: 0.0 })
                .unwrap(),
            _ => {}
        }
        tick(&mut runtime, &clock, n, &["a", "b", "c"]).await;
        shown.push(runtime.clock_set().at(pair, f64::from(n) * 0.1).unwrap());
    }
    runtime.stop_nodes().await;
    let seen = seen.lock().unwrap();
    let (one, two, wall) = (&seen["pair/one"], &seen["pair/two"], &seen["wall"]);
    assert_eq!((one.len(), two.len(), wall.len()), (50, 50, 50));
    for n in 0..50 {
        let t = n as f64 * 0.1;
        assert_eq!(one[n], two[n], "tick {n}: the pair moves in step");
        assert!(
            (f64::from(wall[n]) - t % 1.0).abs() < 1e-5,
            "tick {n}: wall {}",
            wall[n]
        );
        let s = shown[n].s;
        assert!(
            (f64::from(one[n]) - s % 1.0).abs() < 1e-5,
            "tick {n}: {} at show time {s}",
            one[n]
        );
    }
    // Wall time until the command; then slower, eased; held from the stop on
    assert!(one[..=10].iter().zip(&wall[..=10]).all(|(a, b)| a == b));
    assert!(
        shown[20].rate == 0.5 && (shown[20].s - 1.75).abs() < 1e-9,
        "{:?}",
        shown[20]
    );
    assert!(one[31..].iter().all(|&v| v == one[30]), "{one:?}");
    assert!(wall[31..].iter().any(|&v| v != wall[30]));
}

#[tokio::test]
async fn a_stop_on_the_shows_clock_freezes_all_show_time() {
    let (mut runtime, _updater, clock, seen) = started("show-stop", PAIR).await;
    for n in 0..20u32 {
        clock.set(f64::from(n) * 0.1);
        if n == 10 {
            runtime
                .clock_command("", ClockCommand::Stop { seconds: 0.0 })
                .unwrap();
        }
        tick(&mut runtime, &clock, n, &["a", "b", "c"]).await;
    }
    runtime.stop_nodes().await;
    let seen = seen.lock().unwrap();
    for node in ["pair/one", "pair/two", "wall"] {
        let values = &seen[node];
        assert!(values[..10].windows(2).any(|w| w[0] != w[1]), "{node} ran");
        assert!(
            values[10..].iter().all(|&v| v == values[10]),
            "{node}: {values:?}"
        );
    }
    let shown = runtime.clock_set().at(ClockId::SHOW, 1.9).unwrap();
    assert_eq!((shown.s, shown.rate), (1.0, 0.0));
}

/// Levels below the top, so the chain is this many graphs deep.
const DEPTH: usize = 50;

/// A chain of `DEPTH` nested graph types, `top` the outermost, a `ShowProbe` innermost.
fn deep_config() -> String {
    let mut text = String::new();
    for level in 1..DEPTH {
        text += &format!("graph L{level} {{ node L{} inner; }}\n", level + 1);
    }
    text += &format!("graph L{DEPTH} {{ node ShowProbe probe; }}\ngraph {{ node L1 top; }}\n");
    text
}

/// The path of level `level` (1 = `top`).
fn level_path(level: usize) -> String {
    format!("top{}", "/inner".repeat(level - 1))
}

/// Level `level`'s own ease, sent at `at`: alternately faster and slower, each its own length.
fn level_ease(level: usize, at: f64) -> Ease {
    Ease {
        from: at,
        seconds: 0.5 + 0.02 * level as f64,
        from_rate: 1.0,
        to_rate: if level.is_multiple_of(2) { 1.25 } else { 0.8 },
    }
}

/// `∫ ∏ eases` from `a` to `b` by composite Simpson in `steps` (even) steps: the show time
/// the innermost graph gains, worked out independently of the clock schedules.
fn simpson(eases: &[Ease], a: f64, b: f64, steps: usize) -> f64 {
    let rate = |w: f64| eases.iter().map(|e| e.rate_at(w)).product::<f64>();
    let h = (b - a) / steps as f64;
    let inner: f64 = (1..steps)
        .map(|i| {
            let weight = if i % 2 == 1 { 4.0 } else { 2.0 };
            weight * rate(a + h * i as f64)
        })
        .sum();
    (rate(a) + inner + rate(b)) * h / 3.0
}

#[tokio::test]
async fn fifty_nested_graphs_easing_at_once_run_exactly() {
    let (mut runtime, _updater, clock, _) = started("deep", &deep_config()).await;
    let probe = format!("{}/probe", level_path(DEPTH));
    let innermost = ClockId::from_index(DEPTH + 1);
    let at = 0.55;
    let eases: Vec<Ease> = (1..=DEPTH).map(|level| level_ease(level, at)).collect();
    let mut shown = Vec::new();
    for n in 0..35u32 {
        if n == 6 {
            // Every level eases at once, sent innermost first: each command on a graph
            // must carry on into every graph inside it
            clock.set(at);
            for level in (1..=DEPTH).rev() {
                let ease = &eases[level - 1];
                runtime
                    .clock_command(
                        &level_path(level),
                        ClockCommand::SetRate {
                            rate: ease.to_rate,
                            seconds: ease.seconds,
                        },
                    )
                    .unwrap();
            }
        }
        tick(&mut runtime, &clock, n, &[probe.as_str()]).await;
        shown.push(
            runtime
                .clock_set()
                .at(innermost, f64::from(n) * 0.1)
                .unwrap(),
        );
    }
    runtime.stop_nodes().await;
    let probed = PROBED.lock().unwrap().remove(&probe).unwrap();
    assert_eq!(probed.len(), 35);
    // The independent integral, tick by tick from the command on
    let mut want = at;
    let mut from = at;
    for (n, (t, show)) in probed.iter().enumerate() {
        assert_eq!(show.clock, innermost);
        assert_eq!(
            show.t.to_bits(),
            shown[n].s.to_bits(),
            "tick {n}: the show and the schedule agree bit for bit"
        );
        if n > 0 {
            assert!(show.t >= probed[n - 1].1.t, "tick {n}: show time went back");
        }
        if *t <= at {
            assert_eq!(show.t, *t, "tick {n}: before the command, wall time");
            continue;
        }
        want += simpson(&eases, from, *t, 2000);
        from = *t;
        assert!(
            (show.t - want).abs() <= 1e-9 * want,
            "tick {n}: {} vs {want}",
            show.t
        );
    }
}

/// A nested graph whose clock follows a live rate input.
const LIVE: &str = "graph Follows {
    node Waveform slow { shape sawtooth; frequency_hz 1; output_channels 1; }
    output out slow;
}
graph {
    node literal fader matrix [[2.0]];
    node Follows follows { clock { rate 0.5; connect fader; } }
    node ConsoleSink a { fps 10; connect follows; }
}
";

#[tokio::test]
async fn a_nested_graph_with_a_live_rate_input_follows_it_from_the_next_tick() {
    let (mut runtime, _updater, clock, seen) = started("live", LIVE).await;
    for n in 0..10u32 {
        tick(&mut runtime, &clock, n, &["a"]).await;
    }
    runtime.stop_nodes().await;
    let seen = seen.lock().unwrap();
    let slow = &seen["follows/slow"];
    // Tick 0 runs at the config rate; from tick 1 the input's 2.0, by the trapezoid rule
    let mut s = 0.0f64;
    let mut want = vec![0.0f32];
    let mut rel = 0.5;
    for _ in 1..10 {
        s += 0.5 * (rel + 2.0) * 0.1;
        rel = 2.0;
        want.push((s % 1.0) as f32);
    }
    assert_eq!(slow.len(), want.len());
    for (n, (got, want)) in slow.iter().zip(&want).enumerate() {
        assert!((got - want).abs() < 1e-5, "tick {n}: {got} vs {want}");
    }
}

/// A nested graph `b` whose type holds nested graphs, its clock following a live fader at
/// 2, with `leaf_clock` written on its inner graph's node and `own_clock` on `b`'s.
fn live_tree(name: &str, own_clock: &str, leaf_clock: &str, extra: &str) -> String {
    format!(
        "runtime {{ transition 1s; }}
graph Leaf {{ node ShowProbe probe; }}
graph Branch {{
    node ShowProbe own;
    node Leaf leaf {{ {leaf_clock} }}
    {extra}
}}
graph {{
    node literal fader matrix [[2.0]];
    node Branch {name} {{ {own_clock} }}
}}
"
    )
}

/// `text` loaded from a file of its own.
fn load(name: &str, text: &str) -> Engine {
    let dir = std::env::temp_dir().join(format!("rasl-clocks-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("clocks.conf");
    std::fs::write(&path, text).unwrap();
    let engine = Engine::load(&path);
    std::fs::remove_dir_all(&dir).unwrap();
    engine.unwrap()
}

/// Every consecutive pair of `node`'s probed show times moved as a clock running between
/// their rates does over a 0.1 s tick (no jump, no stall), from the second pull on.
fn assert_continuous(node: &str, probed: &[(f64, ShowTime)]) {
    for pair in probed.windows(2).skip(1) {
        let ((_, a), (t, b)) = (pair[0], pair[1]);
        let step = b.t - a.t;
        let (low, high) = (a.rate.min(b.rate) * 0.1, a.rate.max(b.rate) * 0.1);
        assert!(
            step >= low * (1.0 - 1e-6) - 1e-9 && step <= high * (1.0 + 1e-6) + 1e-9,
            "{node} at {t}: moved {step} from {a:?} to {b:?}, rates allow {low}..{high}"
        );
    }
}

/// Rule 2: a nested graph whose type holds nested graphs follows a live rate; a `SetRate`
/// and a `Stop` on the inner graph, and a reload's rate edit on it, keep its show time
/// continuous.
#[tokio::test]
async fn a_live_rate_reaches_graphs_inside_and_commands_on_them_keep_time_continuous() {
    let text = |leaf: &str| live_tree("lv", "clock { connect fader; }", leaf, "");
    let old = load("tree-old", &text(""));
    let running = old.plan.clone();
    let (mut runtime, mut updater, clock, _) = started("tree", &text("")).await;
    let sinks = ["lv/own", "lv/leaf/probe"];
    for n in 0..60u32 {
        clock.set(f64::from(n) * 0.1);
        match n {
            10 => runtime
                .clock_command(
                    "lv/leaf",
                    ClockCommand::SetRate {
                        rate: 0.25,
                        seconds: 0.0,
                    },
                )
                .unwrap(),
            20 => runtime
                .clock_command("lv/leaf", ClockCommand::Stop { seconds: 0.5 })
                .unwrap(),
            30 => runtime
                .clock_command("lv/leaf", ClockCommand::Start { seconds: 0.0 })
                .unwrap(),
            40 => {
                let mut edited = load("tree-edit", &text("clock { rate 3; }"));
                let update =
                    rasl_config::reload::plan_update(&running, edited.next_plan()).unwrap();
                updater.update_now(&mut runtime, update).await.unwrap();
            }
            _ => {}
        }
        tick(&mut runtime, &clock, n, &sinks).await;
    }
    runtime.stop_nodes().await;
    let mut probed = PROBED.lock().unwrap();
    let (own, leaf) = (
        probed.remove("lv/own").unwrap(),
        probed.remove("lv/leaf/probe").unwrap(),
    );
    drop(probed);
    assert_eq!((own.len(), leaf.len()), (60, 60));
    assert_continuous("lv/own", &own);
    assert_continuous("lv/leaf/probe", &leaf);
    // The live rate reached the graph inside: twice the wall clock, then each command
    assert!((own[59].1.rate - 2.0).abs() < 1e-12, "{:?}", own[59].1);
    assert!((leaf[15].1.rate - 0.5).abs() < 1e-12, "{:?}", leaf[15].1);
    assert_eq!(leaf[29].1.rate, 0.0);
    // Start returns to the last rate set, 0.25 of the live 2
    assert!((leaf[35].1.rate - 0.5).abs() < 1e-12, "{:?}", leaf[35].1);
    assert!((leaf[59].1.rate - 6.0).abs() < 1e-12, "{:?}", leaf[59].1);
    // Integrated, so forward-only: no closed form to seek
    let set = runtime.clock_set();
    assert_eq!(set.at(ClockId(3), 5.9), None);
}

/// Rule 3: a reload that removes the `connect` keeps the subtree integrating continuously,
/// and a graph it adds under the integrated clock starts at that clock's integrated time.
#[tokio::test]
async fn a_reload_removing_the_live_input_keeps_the_subtree_integrating() {
    let old = live_tree("rm", "clock { connect fader; }", "", "");
    let running = load("rm-old", &old).plan;
    let (mut runtime, mut updater, clock, _) = started("rm", &old).await;
    let sinks = ["rm/own", "rm/leaf/probe", "rm/extra/probe"];
    for n in 0..40u32 {
        clock.set(f64::from(n) * 0.1);
        if n == 20 {
            // The input goes, its rate is edited, and a graph is added inside at half rate
            let mut edited = load(
                "rm-edit",
                &live_tree(
                    "rm",
                    "clock { rate 0.5; }",
                    "",
                    "node Leaf extra { clock { rate 0.5; } }",
                ),
            );
            let update = rasl_config::reload::plan_update(&running, edited.next_plan()).unwrap();
            updater.update_now(&mut runtime, update).await.unwrap();
        }
        tick(&mut runtime, &clock, n, &sinks).await;
    }
    runtime.stop_nodes().await;
    let mut probed = PROBED.lock().unwrap();
    let (own, leaf, extra) = (
        probed.remove("rm/own").unwrap(),
        probed.remove("rm/leaf/probe").unwrap(),
        probed.remove("rm/extra/probe").unwrap(),
    );
    drop(probed);
    assert_continuous("rm/own", &own);
    assert_continuous("rm/leaf/probe", &leaf);
    // Before the reload, twice the wall clock from the second tick: well past the 1.9 its
    // config rate alone would show
    assert!((own[19].1.t - 3.75).abs() < 1e-9, "{:?}", own[19].1);
    // The added graph starts at its outer graph's integrated time at the swap (the last
    // tick's), then runs at half its rate
    assert_eq!(extra.len(), 20);
    let want = own[19].1.t + 0.5 * (own[20].1.t - own[19].1.t);
    assert!(
        (extra[0].1.t - want).abs() < 1e-9,
        "{:?} vs {want}",
        extra[0].1
    );
    assert_continuous("rm/extra/probe", &extra);
    assert!((own[39].1.rate - 0.5).abs() < 1e-12, "{:?}", own[39].1);
    assert!((extra[19].1.rate - 0.25).abs() < 1e-12, "{:?}", extra[19].1);
}
