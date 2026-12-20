//! Crossfade on reload: a kept sink whose input a plan update changes fades from the last
//! frame it was given to the new graph's output, over the update's `transition` seconds of
//! tick time, on a quintic curve.

mod common;

use std::any::Any;

use common::*;
use rasl_graph::{
    CountSpec, InputPortSpec, Node, NodeError, OutputPortSpec, PortIo, PortSpecs, TickContext,
};
use rasl_runtime::{PlanUpdate, RunPlan, Runtime, Ticker};
use rasl_signal::MATRIX;

/// A source that writes `rows` rows of `value` every pull, or `payload` if set.
struct Level {
    value: f32,
    rows: usize,
    payload: Option<rasl_signal::MatrixPayload>,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    base: rasl_graph::NodeBase,
}

fn level(id: &str, value: f32, rows: usize) -> (String, Box<dyn Node>) {
    (
        id.to_string(),
        Box::new(Level {
            value,
            rows,
            payload: None,
            inputs: PortSpecs::empty(),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&MATRIX).count(CountSpec::Fixed(rows)),
            )]),
            base: test_base(id),
        }),
    )
}

#[async_trait::async_trait]
impl Node for Level {
    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }
    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }
    fn base(&self) -> &rasl_graph::NodeBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut rasl_graph::NodeBase {
        &mut self.base
    }
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        match &self.payload {
            Some(payload) => io.write("out", rasl_signal::Frame::new("c", 0.0, payload.clone())),
            None => io.write("out", matrix_frame(self.value, self.rows)),
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Passes `in` to `out`, and logs what it read; drives the show at `hz` if set.
struct Pass {
    log: SharedLog,
    hz: Option<f64>,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    base: rasl_graph::NodeBase,
}

#[async_trait::async_trait]
impl Node for Pass {
    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }
    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }
    fn base(&self) -> &rasl_graph::NodeBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut rasl_graph::NodeBase {
        &mut self.base
    }
    fn pull_rate(&self, _wiring: &rasl_graph::Wiring) -> Option<f64> {
        self.hz
    }
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let frame = io.read("in")?.cloned();
        self.log.lock().unwrap().seen.push(first(frame.as_ref()));
        if let Some(frame) = frame {
            io.write("out", frame)?;
        }
        Ok(())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The quintic ease at `x` (share of the fade gone).
fn ease(x: f64) -> f64 {
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

/// What the sink read at each pull (its first value).
fn seen(log: &SharedLog) -> Vec<f32> {
    log.lock()
        .unwrap()
        .seen
        .iter()
        .map(|v| v.unwrap())
        .collect()
}

fn close(a: &[f32], b: &[f64]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(a, b)| (f64::from(*a) - b).abs() < 1e-5)
}

type Nodes = Vec<(String, Box<dyn Node>)>;

/// `old -> sink`, with the sink at 50 Hz.
fn one_source(source: &str, value: f32, rows: usize) -> (RunPlan, Nodes, SharedLog) {
    let sink = Probe::sink("sink", 50.0).writes(Writes::Nothing);
    let log = sink.log.clone();
    (
        plan(&[source, "sink"], &[(source, "sink")]),
        vec![level(source, value, rows), sink.boxed()],
        log,
    )
}

/// Replace `old` by `new` (writing `value` in `rows` rows) in front of the sink.
fn replace(old: &str, new: &str, value: f32, rows: usize, transition: f64) -> PlanUpdate {
    let mut update = PlanUpdate::new(plan(&[new, "sink"], &[(new, "sink")]));
    update.nodes = vec![{
        let (id, node) = level(new, value, rows);
        (id.into(), node)
    }];
    update.added = vec![new.into()];
    update.removed = vec![old.into()];
    update.rerouted = vec!["sink".into()];
    update.transition = transition;
    update
}

async fn ticks(ticker: &mut Ticker<'_>, at: &[f64]) {
    for t in at {
        ticker.tick(*t).await.unwrap();
    }
}

#[tokio::test]
async fn test_a_kept_sink_fades_to_the_new_source_over_the_transition() {
    let (p, nodes, log) = one_source("a", 0.0, 2);
    let (mut rt, mut updater) = runtime(p, nodes);
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0, 0.5]).await;
    updater
        .update_now(ticker.runtime, replace("a", "b", 10.0, 2, 1.0))
        .await
        .unwrap();
    // The fade starts at the first tick after the swap (1.0) and ends a second later
    ticks(&mut ticker, &[1.0, 1.25, 1.5, 1.75, 2.0, 2.5]).await;
    ticker.finish().await;
    let expected = [
        0.0,
        0.0,
        0.0,
        10.0 * ease(0.25),
        5.0,
        10.0 * ease(0.75),
        10.0,
        10.0,
    ];
    assert!(close(&seen(&log), &expected), "{:?}", seen(&log));
    // Every row is faded, not only the first
    let read = log.lock().unwrap().read.clone();
    assert_eq!(read[4], Some(vec![5.0, 5.0]));
}

#[tokio::test]
async fn test_a_zero_transition_switches_at_once() {
    let (p, nodes, log) = one_source("a", 0.0, 2);
    let (mut rt, mut updater) = runtime(p, nodes);
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    updater
        .update_now(ticker.runtime, replace("a", "b", 10.0, 2, 0.0))
        .await
        .unwrap();
    ticks(&mut ticker, &[0.02, 0.04]).await;
    ticker.finish().await;
    assert_eq!(seen(&log), vec![0.0, 10.0, 10.0]);
}

#[tokio::test]
async fn test_a_reload_mid_fade_fades_on_from_what_is_shown() {
    let (p, nodes, log) = one_source("a", 0.0, 1);
    let (mut rt, mut updater) = runtime(p, nodes);
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    updater
        .update_now(ticker.runtime, replace("a", "b", 10.0, 1, 1.0))
        .await
        .unwrap();
    ticks(&mut ticker, &[1.0, 1.5]).await; // shows 5
    updater
        .update_now(ticker.runtime, replace("b", "c", 20.0, 1, 1.0))
        .await
        .unwrap();
    ticks(&mut ticker, &[2.0, 2.5, 3.0]).await;
    ticker.finish().await;
    let expected = [0.0, 0.0, 5.0, 5.0, 12.5, 20.0];
    assert!(close(&seen(&log), &expected), "{:?}", seen(&log));
}

#[tokio::test]
async fn test_a_zero_transition_reload_cuts_a_fade_in_progress() {
    let (p, nodes, log) = one_source("a", 0.0, 1);
    let (mut rt, mut updater) = runtime(p, nodes);
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    updater
        .update_now(ticker.runtime, replace("a", "b", 10.0, 1, 1.0))
        .await
        .unwrap();
    ticks(&mut ticker, &[1.0, 1.5]).await;
    updater
        .update_now(ticker.runtime, replace("b", "c", 20.0, 1, 0.0))
        .await
        .unwrap();
    ticks(&mut ticker, &[1.6]).await;
    ticker.finish().await;
    assert!(
        close(&seen(&log), &[0.0, 0.0, 5.0, 20.0]),
        "{:?}",
        seen(&log)
    );
}

#[tokio::test]
async fn test_a_shape_change_cuts() {
    let (p, nodes, log) = one_source("a", 0.0, 2);
    let (mut rt, mut updater) = runtime(p, nodes);
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    updater
        .update_now(ticker.runtime, replace("a", "b", 10.0, 3, 1.0))
        .await
        .unwrap();
    ticks(&mut ticker, &[0.5, 1.0]).await;
    ticker.finish().await;
    assert_eq!(seen(&log), vec![0.0, 10.0, 10.0]);
}

#[tokio::test]
async fn test_a_restarted_sink_does_not_fade() {
    let (p, nodes, _) = one_source("a", 0.0, 1);
    let (mut rt, mut updater) = runtime(p, nodes);
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    let mut update = replace("a", "b", 10.0, 1, 1.0);
    let sink = Probe::sink("sink", 50.0).writes(Writes::Nothing);
    let log = sink.log.clone();
    let (id, node) = sink.boxed();
    update.nodes.push((id.into(), node));
    update.rerouted.clear();
    update.restarted = vec!["sink".into()];
    updater.update_now(ticker.runtime, update).await.unwrap();
    ticks(&mut ticker, &[0.5]).await;
    ticker.finish().await;
    assert_eq!(seen(&log), vec![10.0]);
}

#[tokio::test]
async fn test_a_sink_whose_upstream_is_unchanged_does_not_fade() {
    // a -> one, b -> two; only a is replaced
    let (one, two) = (
        Probe::sink("one", 50.0).writes(Writes::Nothing),
        Probe::sink("two", 50.0).writes(Writes::Nothing),
    );
    let (one_log, two_log) = (one.log.clone(), two.log.clone());
    let (mut rt, mut updater) = runtime(
        plan(&["a", "b", "one", "two"], &[("a", "one"), ("b", "two")]),
        vec![
            level("a", 0.0, 1),
            level("b", 4.0, 1),
            one.boxed(),
            two.boxed(),
        ],
    );
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    let mut update = PlanUpdate::new(plan(
        &["c", "b", "one", "two"],
        &[("c", "one"), ("b", "two")],
    ));
    let (id, node) = level("c", 10.0, 1);
    update.nodes = vec![(id.into(), node)];
    update.added = vec!["c".into()];
    update.removed = vec!["a".into()];
    update.rerouted = vec!["one".into()];
    update.transition = 1.0;
    updater.update_now(ticker.runtime, update).await.unwrap();
    ticks(&mut ticker, &[1.0, 1.5]).await;
    ticker.finish().await;
    assert!(
        close(&seen(&one_log), &[0.0, 0.0, 5.0]),
        "{:?}",
        seen(&one_log)
    );
    assert_eq!(seen(&two_log), vec![4.0, 4.0, 4.0]);
}

#[tokio::test]
async fn test_a_change_further_upstream_fades_only_at_the_sink() {
    // a -> mid -> sink; a is replaced. mid passes its input on
    let mid_log = SharedLog::default();
    let mid = Pass {
        log: mid_log.clone(),
        hz: None,
        inputs: PortSpecs::new([("in", InputPortSpec::new(&MATRIX))]),
        outputs: PortSpecs::new([("out", OutputPortSpec::new(&MATRIX))]),
        base: test_base("mid"),
    };
    let sink = Probe::sink("sink", 50.0).writes(Writes::Nothing);
    let sink_log = sink.log.clone();
    let (mut rt, mut updater) = runtime(
        plan(&["a", "mid", "sink"], &[("a", "mid"), ("mid", "sink")]),
        vec![
            level("a", 0.0, 1),
            ("mid".to_string(), Box::new(mid) as Box<dyn Node>),
            sink.boxed(),
        ],
    );
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    let mut update = PlanUpdate::new(plan(
        &["b", "mid", "sink"],
        &[("b", "mid"), ("mid", "sink")],
    ));
    let (id, node) = level("b", 10.0, 1);
    update.nodes = vec![(id.into(), node)];
    update.added = vec!["b".into()];
    update.removed = vec!["a".into()];
    update.rerouted = vec!["mid".into()];
    update.transition = 1.0;
    updater.update_now(ticker.runtime, update).await.unwrap();
    ticks(&mut ticker, &[1.0, 1.5]).await;
    ticker.finish().await;
    // mid is not a sink: it sees the new source at once; the sink fades, once
    assert_eq!(seen(&mid_log), vec![0.0, 10.0, 10.0]);
    assert!(
        close(&seen(&sink_log), &[0.0, 0.0, 5.0]),
        "{:?}",
        seen(&sink_log)
    );
}

#[tokio::test]
async fn test_a_transition_outside_zero_to_an_hour_is_refused() {
    for transition in [-1.0, 3600.5, f64::INFINITY, f64::NAN] {
        let (p, nodes, _) = one_source("a", 0.0, 1);
        let (mut rt, mut updater) = runtime(p, nodes);
        let ticker = Ticker::start(&mut rt).await.unwrap();
        let error = updater
            .update_now(ticker.runtime, replace("a", "b", 10.0, 1, transition))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("transition"), "{error}");
        ticker.finish().await;
    }
}

/// On the show thread, through the handle: the swap carries the fade's buffers, and the
/// sink fades on real time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_fade_through_the_handle_on_the_show_thread() {
    let sink = Probe::sink("sink", 100.0).writes(Writes::Nothing);
    let log = sink.log.clone();
    let (mut rt, mut updater) = Runtime::new(
        plan(&["a", "sink"], &[("a", "sink")]),
        vec![level("a", 0.0, 4), sink.boxed()],
        rasl_runtime::RuntimeOptions::default(),
    )
    .unwrap();
    let handle = rt.handle();
    let driver = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        updater
            .update(replace("a", "b", 10.0, 4, 0.2))
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        handle.stop();
    });
    rt.run().await.unwrap();
    driver.await.unwrap();
    let values = seen(&log);
    assert_eq!(values[0], 0.0);
    assert_eq!(*values.last().unwrap(), 10.0);
    assert!(values.windows(2).all(|w| w[0] <= w[1]), "{values:?}");
    let between = values.iter().filter(|v| **v > 0.0 && **v < 10.0).count();
    // 0.2 s at 100 Hz: about 19 blended frames (fewer if the machine drops ticks)
    assert!(
        (5..=21).contains(&between),
        "{between} blended frames: {values:?}"
    );
}

/// A colour source: one HSL colour, `hue` in turns.
fn hsl(id: &str, hue: f32) -> (String, Box<dyn Node>) {
    let payload =
        rasl_color::new_color(&rasl_color::HSL, ndarray::array![[hue, 1.0, 0.5]], None).unwrap();
    (
        id.to_string(),
        Box::new(Level {
            value: 0.0,
            rows: 1,
            payload: Some(payload),
            inputs: PortSpecs::empty(),
            outputs: PortSpecs::new([("out", OutputPortSpec::new(&rasl_color::HSL))]),
            base: test_base(id),
        }),
    )
}

/// A colour fade is the payload type's own mix: in its model, hue the short way round.
#[tokio::test]
async fn test_a_colour_fades_in_its_model_with_hue_the_short_way() {
    let sink = Probe::sink("sink", 50.0).writes(Writes::Nothing);
    let log = sink.log.clone();
    let (mut rt, mut updater) = runtime(
        plan(&["a", "sink"], &[("a", "sink")]),
        vec![hsl("a", 0.9), sink.boxed()],
    );
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    let mut update = PlanUpdate::new(plan(&["b", "sink"], &[("b", "sink")]));
    let (id, node) = hsl("b", 0.1);
    update.nodes = vec![(id.into(), node)];
    update.added = vec!["b".into()];
    update.removed = vec!["a".into()];
    update.rerouted = vec!["sink".into()];
    update.transition = 1.0;
    updater.update_now(ticker.runtime, update).await.unwrap();
    ticks(&mut ticker, &[1.0, 1.5, 2.0]).await;
    ticker.finish().await;
    let read = log.lock().unwrap().read.clone();
    let hue = |i: usize| f64::from(read[i].as_ref().unwrap()[0]);
    assert!((hue(1) - 0.9).abs() < 1e-6);
    // Halfway from 0.9 to 0.1 through 0, not through 0.5
    let mid = hue(2);
    assert!(!(1e-5..=1.0 - 1e-5).contains(&mid), "{mid}");
    assert_eq!(read[2].as_ref().unwrap()[1..], [1.0, 0.5]);
    assert!((hue(3) - 0.1).abs() < 1e-6);
}

/// A source writing `payload` on an output of `ty`.
fn source(
    id: &str,
    payload: rasl_signal::MatrixPayload,
    ty: &'static rasl_signal::PayloadType,
) -> (String, Box<dyn Node>) {
    (
        id.to_string(),
        Box::new(Level {
            value: 0.0,
            rows: payload.data().nrows(),
            payload: Some(payload),
            inputs: PortSpecs::empty(),
            outputs: PortSpecs::new([("out", OutputPortSpec::new(ty))]),
            base: test_base(id),
        }),
    )
}

fn tick_at(n: u64, t: f64) -> TickContext {
    TickContext::new(n, t, 0.0, 1000.0 + t)
}

/// The fade starts at the first tick after the swap, not at the sink's next pull: a 10 Hz
/// sink in a show that also ticks a 100 Hz one is already a share of the way in.
#[tokio::test]
async fn test_a_slow_sink_fades_from_the_tick_after_the_swap() {
    let (fast, slow) = (
        Probe::sink("fast", 100.0).writes(Writes::Nothing),
        Probe::sink("slow", 10.0).writes(Writes::Nothing),
    );
    let slow_log = slow.log.clone();
    let (mut rt, mut updater) = runtime(
        plan(&["a", "b", "fast", "slow"], &[("b", "fast"), ("a", "slow")]),
        vec![
            level("a", 0.0, 1),
            level("b", 4.0, 1),
            fast.boxed(),
            slow.boxed(),
        ],
    );
    rt.start_nodes().await.unwrap();
    rt.tick(&tick_at(0, 0.0), &["fast", "slow"]).await;
    let mut update = PlanUpdate::new(plan(
        &["c", "b", "fast", "slow"],
        &[("b", "fast"), ("c", "slow")],
    ));
    let (id, node) = level("c", 10.0, 1);
    update.nodes = vec![(id.into(), node)];
    update.added = vec!["c".into()];
    update.removed = vec!["a".into()];
    update.transition = 0.2;
    updater.update_now(&mut rt, update).await.unwrap();
    // The first tick after the swap is 0.01; the slow sink is next due at 0.1
    for n in 1..10 {
        rt.tick(&tick_at(n, n as f64 * 0.01), &["fast"]).await;
    }
    rt.tick(&tick_at(10, 0.1), &["fast", "slow"]).await;
    rt.stop_nodes().await;
    let expected = [0.0, 10.0 * ease((0.1 - 0.01) / 0.2)];
    assert!(close(&seen(&slow_log), &expected), "{:?}", seen(&slow_log));
}

/// A fade runs on through a swap that does not touch its input.
#[tokio::test]
async fn test_a_fade_runs_on_through_an_unrelated_reload() {
    let (one, two) = (
        Probe::sink("one", 50.0).writes(Writes::Nothing),
        Probe::sink("two", 50.0).writes(Writes::Nothing),
    );
    let (one_log, two_log) = (one.log.clone(), two.log.clone());
    let (mut rt, mut updater) = runtime(
        plan(&["a", "b", "one", "two"], &[("a", "one"), ("b", "two")]),
        vec![
            level("a", 0.0, 1),
            level("b", 0.0, 1),
            one.boxed(),
            two.boxed(),
        ],
    );
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    // a -> c in front of one, over 1 s
    let mut update = PlanUpdate::new(plan(
        &["c", "b", "one", "two"],
        &[("c", "one"), ("b", "two")],
    ));
    let (id, node) = level("c", 10.0, 1);
    update.nodes = vec![(id.into(), node)];
    update.added = vec!["c".into()];
    update.removed = vec!["a".into()];
    update.transition = 1.0;
    updater.update_now(ticker.runtime, update).await.unwrap();
    ticks(&mut ticker, &[1.0, 1.25]).await;
    // b -> d in front of two, cut: one's fade goes on
    let mut update = PlanUpdate::new(plan(
        &["c", "d", "one", "two"],
        &[("c", "one"), ("d", "two")],
    ));
    let (id, node) = level("d", 8.0, 1);
    update.nodes = vec![(id.into(), node)];
    update.added = vec!["d".into()];
    update.removed = vec!["b".into()];
    updater.update_now(ticker.runtime, update).await.unwrap();
    ticks(&mut ticker, &[1.5, 2.0]).await;
    ticker.finish().await;
    let expected = [0.0, 0.0, 10.0 * ease(0.25), 5.0, 10.0];
    assert!(close(&seen(&one_log), &expected), "{:?}", seen(&one_log));
    assert_eq!(seen(&two_log), vec![0.0, 0.0, 0.0, 8.0, 8.0]);
}

/// Colours of two models cannot be mixed without a conversion: the payload type's mix
/// refuses them, and the fade cuts.
#[tokio::test]
async fn test_a_colour_of_another_model_cuts() {
    use rasl_color::{new_generic_color, Model, COLOR};
    let sink = Probe::sink("sink", 50.0).writes(Writes::Nothing);
    let log = sink.log.clone();
    let hsl = new_generic_color(Model::Hsl, ndarray::array![[0.5, 1.0, 0.5]], None).unwrap();
    let oklab = new_generic_color(Model::Oklab, ndarray::array![[0.7, 0.1, 0.1]], None).unwrap();
    let (mut rt, mut updater) = runtime(
        plan(&["a", "sink"], &[("a", "sink")]),
        vec![source("a", hsl, &COLOR), sink.boxed()],
    );
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    let mut update = PlanUpdate::new(plan(&["b", "sink"], &[("b", "sink")]));
    let (id, node) = source("b", oklab, &COLOR);
    update.nodes = vec![(id.into(), node)];
    update.added = vec!["b".into()];
    update.removed = vec!["a".into()];
    update.transition = 1.0;
    updater.update_now(ticker.runtime, update).await.unwrap();
    ticks(&mut ticker, &[0.5, 1.0]).await;
    ticker.finish().await;
    let read = log.lock().unwrap().read.clone();
    assert_eq!(read[1], Some(vec![0.7, 0.1, 0.1]));
    assert_eq!(read[2], Some(vec![0.7, 0.1, 0.1]));
}

/// Two sources sliced into one input: the input fades as a whole, so the row whose source
/// changed fades and the other holds.
#[tokio::test]
async fn test_a_sliced_input_fades_as_a_whole() {
    let sink = Probe::sink("sink", 50.0).writes(Writes::Nothing);
    let log = sink.log.clone();
    let row = |start: usize| rasl_graph::Slice {
        start,
        end: Some(start + 1),
    };
    let sliced = |a: &str, b: &str| {
        let mut ea = rasl_graph::Edge::new(a, "out", "sink", "in");
        ea.target_slice = Some(row(0));
        let mut eb = rasl_graph::Edge::new(b, "out", "sink", "in");
        eb.target_slice = Some(row(1));
        RunPlan::new([a, b, "sink"]).connect(ea).connect(eb)
    };
    let (mut rt, mut updater) = runtime(
        sliced("a", "b"),
        vec![level("a", 0.0, 1), level("b", 4.0, 1), sink.boxed()],
    );
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    let mut update = PlanUpdate::new(sliced("c", "b"));
    let (id, node) = level("c", 10.0, 1);
    update.nodes = vec![(id.into(), node)];
    update.added = vec!["c".into()];
    update.removed = vec!["a".into()];
    update.transition = 1.0;
    updater.update_now(ticker.runtime, update).await.unwrap();
    ticks(&mut ticker, &[1.0, 1.5, 2.0]).await;
    ticker.finish().await;
    let read = log.lock().unwrap().read.clone();
    assert_eq!(read[0], Some(vec![0.0, 4.0]));
    assert_eq!(read[2], Some(vec![5.0, 4.0]));
    assert_eq!(read[3], Some(vec![10.0, 4.0]));
}

fn pass(id: &str, hz: f64) -> (Pass, SharedLog) {
    let log = SharedLog::default();
    let node = Pass {
        log: log.clone(),
        hz: Some(hz),
        inputs: PortSpecs::new([("in", InputPortSpec::new(&MATRIX))]),
        outputs: PortSpecs::new([("out", OutputPortSpec::new(&MATRIX))]),
        base: test_base(id),
    };
    (node, log)
}

fn edge(source: &str, target: &str, port: &str) -> rasl_graph::Edge {
    rasl_graph::Edge::new(source, "out", target, port)
}

/// Two sinks in a chain, a -> one -> two, both driving the show: the change is faded once,
/// at one. two reads one's blend as it is, not a blend of it with its own old frame.
#[tokio::test]
async fn test_a_sink_fed_by_a_fading_sink_is_not_faded_again() {
    let (one, one_log) = pass("one", 50.0);
    let two = Probe::sink("two", 50.0).writes(Writes::Nothing);
    let two_log = two.log.clone();
    let (mut rt, mut updater) = runtime(
        plan(&["a", "one", "two"], &[("a", "one"), ("one", "two")]),
        vec![
            level("a", 0.0, 1),
            ("one".to_string(), Box::new(one) as Box<dyn Node>),
            two.boxed(),
        ],
    );
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    let mut update = PlanUpdate::new(plan(&["b", "one", "two"], &[("b", "one"), ("one", "two")]));
    let (id, node) = level("b", 10.0, 1);
    update.nodes = vec![(id.into(), node)];
    update.added = vec!["b".into()];
    update.removed = vec!["a".into()];
    update.transition = 1.0;
    updater.update_now(ticker.runtime, update).await.unwrap();
    ticks(&mut ticker, &[1.0, 1.5]).await;
    ticker.finish().await;
    assert!(
        close(&seen(&one_log), &[0.0, 0.0, 5.0]),
        "{:?}",
        seen(&one_log)
    );
    // Faded twice it would read 2.5 at 1.5
    assert!(
        close(&seen(&two_log), &[0.0, 0.0, 5.0]),
        "{:?}",
        seen(&two_log)
    );
}

/// Which input a fading sink upstream feeds is decided per port: a sink's `in`, changed on
/// its own, fades, while its `side`, fed by a sink that fades, does not fade again.
#[tokio::test]
async fn test_only_the_port_a_fading_sink_feeds_is_left_to_it() {
    let (one, _) = pass("one", 50.0);
    let mut two = Probe::sink("two", 50.0).writes(Writes::Nothing);
    two.set_inputs(PortSpecs::new([
        ("in", InputPortSpec::new(&MATRIX)),
        ("side", InputPortSpec::new(&MATRIX)),
    ]));
    let two_log = two.log.clone();
    let wired = |src: &str, direct: &str| {
        RunPlan::new([src, "one", direct, "two"])
            .connect(edge(src, "one", "in"))
            .connect(edge("one", "two", "side"))
            .connect(edge(direct, "two", "in"))
    };
    let (mut rt, mut updater) = runtime(
        wired("a", "d"),
        vec![
            level("a", 0.0, 1),
            ("one".to_string(), Box::new(one) as Box<dyn Node>),
            level("d", 0.0, 1),
            two.boxed(),
        ],
    );
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    let mut update = PlanUpdate::new(wired("b", "e"));
    let (b, b_node) = level("b", 10.0, 1);
    let (e, e_node) = level("e", 10.0, 1);
    update.nodes = vec![(b.into(), b_node), (e.into(), e_node)];
    update.added = vec!["b".into(), "e".into()];
    update.removed = vec!["a".into(), "d".into()];
    update.transition = 1.0;
    updater.update_now(ticker.runtime, update).await.unwrap();
    ticks(&mut ticker, &[1.0, 1.5]).await;
    ticker.finish().await;
    assert!(
        close(&seen(&two_log), &[0.0, 0.0, 5.0]),
        "{:?}",
        seen(&two_log)
    );
}

/// A transition shorter than a sink's period: the clock runs from the tick after the swap,
/// so the slow sink's next pull could fall after the fade and cut, by phase. The fade is
/// stretched to two of the sink's periods instead, so it blends whatever the phase. Here a
/// 10 Hz sink with a 0.05 s transition (stretched to 0.2 s), in a 100 Hz show.
#[tokio::test]
async fn test_a_transition_shorter_than_the_sinks_period_is_stretched_to_two_periods() {
    async fn run(swap_after: u64) -> Vec<f32> {
        let (fast, slow) = (
            Probe::sink("fast", 100.0).writes(Writes::Nothing),
            Probe::sink("slow", 10.0).writes(Writes::Nothing),
        );
        let slow_log = slow.log.clone();
        let (mut rt, mut updater) = runtime(
            plan(&["a", "b", "fast", "slow"], &[("b", "fast"), ("a", "slow")]),
            vec![
                level("a", 0.0, 1),
                level("b", 4.0, 1),
                fast.boxed(),
                slow.boxed(),
            ],
        );
        rt.start_nodes().await.unwrap();
        for n in 0..=10 {
            if n == swap_after + 1 {
                let mut update = PlanUpdate::new(plan(
                    &["c", "b", "fast", "slow"],
                    &[("b", "fast"), ("c", "slow")],
                ));
                let (id, node) = level("c", 10.0, 1);
                update.nodes = vec![(id.into(), node)];
                update.added = vec!["c".into()];
                update.removed = vec!["a".into()];
                update.transition = 0.05;
                updater.update_now(&mut rt, update).await.unwrap();
            }
            let due: &[&str] = if n % 10 == 0 {
                &["fast", "slow"]
            } else {
                &["fast"]
            };
            rt.tick(&tick_at(n, n as f64 * 0.01), due).await;
        }
        rt.stop_nodes().await;
        seen(&slow_log)
    }
    // Swap after tick 0: the fade runs 0.01 to 0.21; the sink's next pull, at 0.1, is
    // 45% through (unstretched, 0.01 to 0.06 would have cut)
    let early = run(0).await;
    assert!(close(&early, &[0.0, 10.0 * ease(0.45)]), "{early:?}");
    // Swap after tick 6: the fade runs 0.07 to 0.27; at 0.1 it is 15% through
    let late = run(6).await;
    assert!(close(&late, &[0.0, 10.0 * ease(0.15)]), "{late:?}");
}
