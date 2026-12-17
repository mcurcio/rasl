//! The time model on the periodic nodes (T4): Waveform and Twinkle run their phase on the
//! node's show clock, integrate it so neither a speed change nor a reload's frequency change
//! jumps it, and Bands drifts in show time. On the root clock with no change they are
//! Python's bit for bit (the parity goldens check that end to end).

use ndarray::Array2;
use rasl_graph::testing::TestIo;
use rasl_graph::{get_node_type, ClockId, Node, PreparedUpdate, ShowTime, TickContext};
use rasl_signal::{Frame, MatrixPayload};
use serde_json::{json, Value};

/// Link the node registry in.
use rasl_nodes as _;

const DT: f64 = 1.0 / 60.0;

fn root(n: u64) -> TickContext {
    let t = 500.0 + n as f64 * DT;
    TickContext::new(n, t, DT, t)
}

/// Tick `n` for a node on a clock running at `rate` since show time 0 at wall time 500.
fn on_clock(n: u64, rate: f64) -> TickContext {
    let tick = root(n);
    tick.for_node(
        DT,
        ShowTime {
            t: (tick.t - 500.0) * rate,
            dt: DT * rate,
            rate,
            clock: ClockId(1),
        },
    )
}

fn build(name: &str, settings: &Value) -> Box<dyn Node> {
    (get_node_type(name).unwrap().build)(settings).unwrap()
}

fn out(node: &mut dyn Node, io: &mut TestIo, tick: &TickContext) -> Vec<f32> {
    rasl_graph::testing::pull(node, tick, io).unwrap();
    let frame = io.last("out").expect("an output");
    frame
        .payload()
        .as_matrix()
        .unwrap()
        .data()
        .iter()
        .copied()
        .collect()
}

fn reload(node: &mut dyn Node, name: &str, from: &Value, to: &Value, seconds: f64) {
    let ty = get_node_type(name).unwrap();
    match rasl_graph::prepare_update(ty, from, ty, to).unwrap() {
        PreparedUpdate::InPlace { own, .. } => node.apply_update_eased(own, seconds),
        PreparedUpdate::Restart(_) => panic!("{name}: expected in place"),
    }
}

fn sawtooth(frequency: f64) -> Value {
    json!({"id": "w", "shape": "sawtooth", "frequency_hz": frequency, "output_channels": 1})
}

fn column(v: f32) -> MatrixPayload {
    MatrixPayload::new(Array2::from_elem((1, 1), v))
}

/// Sawtooth steps between pulls, unwrapped: the cycles the phase moved.
fn step(from: f32, to: f32) -> f64 {
    f64::from(to - from).rem_euclid(1.0)
}

#[test]
fn a_waveform_on_a_half_speed_clock_shows_what_the_root_shows_at_half_the_time() {
    let settings = json!({"id": "w", "shape": "sine", "frequency_hz": 0.7, "output_channels": 8});
    let (mut slow, mut fresh) = (
        build("WaveformNode", &settings),
        build("WaveformNode", &settings),
    );
    let (mut a, mut b) = (
        TestIo::for_node(slow.as_ref()),
        TestIo::for_node(fresh.as_ref()),
    );
    a.clear("phase").clear("speed");
    b.clear("phase").clear("speed");
    for n in 0..200 {
        let tick = on_clock(n, 0.5);
        let at_half = TickContext::new(n, tick.show.t, DT, tick.show.t);
        assert_eq!(
            out(slow.as_mut(), &mut a, &tick),
            out(fresh.as_mut(), &mut b, &at_half),
            "tick {n}"
        );
    }
}

#[test]
fn a_waveform_on_a_paused_clock_holds_still() {
    let mut node = build("WaveformNode", &sawtooth(1.3));
    let mut io = TestIo::for_node(node.as_ref());
    io.clear("phase").clear("speed");
    let first = out(node.as_mut(), &mut io, &on_clock(10, 0.0));
    for n in 11..40 {
        assert_eq!(out(node.as_mut(), &mut io, &on_clock(n, 0.0)), first);
    }
}

#[test]
fn a_speed_change_keeps_the_phase_and_then_runs_at_the_new_speed() {
    let mut node = build("WaveformNode", &sawtooth(1.0));
    let mut io = TestIo::for_node(node.as_ref());
    io.clear("phase");
    io.set("speed", Frame::new("s", 0.0, column(1.0)));
    let mut last = out(node.as_mut(), &mut io, &root(0))[0];
    for n in 1..120 {
        if n == 60 {
            io.set("speed", Frame::new("s", 0.0, column(3.0)));
        }
        let now = out(node.as_mut(), &mut io, &root(n))[0];
        // The speed seen at tick 60 runs from tick 60 on: the interval before ran at 1
        let want = if n <= 60 { DT } else { 3.0 * DT };
        assert!(
            (step(last, now) - want).abs() < 1e-4,
            "tick {n}: {last} -> {now}"
        );
        last = now;
    }
}

#[test]
fn a_frequency_reload_keeps_the_phase_at_zero_seconds_and_over_a_transition() {
    for seconds in [0.0, 1.0] {
        let (old, new) = (sawtooth(1.0), sawtooth(4.0));
        let mut node = build("WaveformNode", &old);
        let mut io = TestIo::for_node(node.as_ref());
        io.clear("phase").clear("speed");
        let mut last = out(node.as_mut(), &mut io, &root(0))[0];
        let mut steps = Vec::new();
        for n in 1..240 {
            if n == 60 {
                reload(node.as_mut(), "WaveformNode", &old, &new, seconds);
            }
            let now = out(node.as_mut(), &mut io, &root(n))[0];
            steps.push(step(last, now) / DT);
            last = now;
        }
        // Every step is between the old and the new frequency: no jump, ever
        assert!(
            steps
                .iter()
                .all(|&f| (1.0 - 1e-3..=4.0 + 1e-3).contains(&f)),
            "{seconds} s: {steps:?}"
        );
        assert!((steps[58] - 1.0).abs() < 1e-3);
        assert!((steps.last().unwrap() - 4.0).abs() < 1e-3);
        if seconds > 0.0 {
            // An ease: some steps land strictly between
            assert!(steps.iter().any(|&f| f > 1.5 && f < 3.5), "{steps:?}");
        }
    }
}

#[test]
fn a_waveform_change_of_channels_restarts_it() {
    let ty = get_node_type("WaveformNode").unwrap();
    let wider = json!({"id": "w", "shape": "sawtooth", "output_channels": 2});
    assert!(matches!(
        rasl_graph::prepare_update(ty, &sawtooth(1.0), ty, &wider).unwrap(),
        PreparedUpdate::Restart(_)
    ));
}

#[test]
fn a_twinkle_on_a_half_speed_clock_shows_what_the_root_shows_at_half_the_time() {
    let settings =
        json!({"id": "tw", "seed": 7, "frequency_hz": 1, "min_speed": 1, "max_speed": 3});
    let (mut slow, mut fresh) = (
        build("TwinkleEffectNode", &settings),
        build("TwinkleEffectNode", &settings),
    );
    let picture = || {
        Frame::new(
            "in",
            0.0,
            MatrixPayload::new(Array2::from_shape_fn((12, 3), |(r, c)| {
                (r * 3 + c) as f32 / 40.0 + 0.05
            })),
        )
    };
    let (mut a, mut b) = (
        TestIo::for_node(slow.as_ref()),
        TestIo::for_node(fresh.as_ref()),
    );
    a.set("input", picture());
    b.set("input", picture());
    for n in 0..120 {
        let tick = on_clock(n, 0.5);
        let at_half = TickContext::new(n, tick.show.t, DT, tick.show.t);
        assert_eq!(
            out(slow.as_mut(), &mut a, &tick),
            out(fresh.as_mut(), &mut b, &at_half),
            "tick {n}"
        );
    }
}

#[test]
fn a_twinkle_frequency_reload_is_in_place_and_a_new_seed_restarts_it() {
    let ty = get_node_type("TwinkleEffectNode").unwrap();
    let base = json!({"id": "tw", "seed": 7, "frequency_hz": 1});
    let faster = json!({"id": "tw", "seed": 7, "frequency_hz": 2, "attack_ratio": 0.5});
    let reseeded = json!({"id": "tw", "seed": 8, "frequency_hz": 1});
    assert!(matches!(
        rasl_graph::prepare_update(ty, &base, ty, &faster).unwrap(),
        PreparedUpdate::InPlace { .. }
    ));
    assert!(matches!(
        rasl_graph::prepare_update(ty, &base, ty, &reseeded).unwrap(),
        PreparedUpdate::Restart(_)
    ));
}

#[test]
fn waveforms_fed_by_one_cycle_keep_in_step_at_their_harmonics() {
    let mut cycle = build(
        "CycleNode",
        &json!({"id": "c", "frequency_hz": 0.25, "output_channels": 1}),
    );
    let mut cycle_io = TestIo::for_node(cycle.as_ref());
    cycle_io.clear("speed");
    let shape = |harmonic: i64| json!({"id": "w", "shape": "sawtooth", "frequency_hz": 9, "output_channels": 1, "harmonic": harmonic});
    let (mut one, mut three) = (
        build("WaveformNode", &shape(1)),
        build("WaveformNode", &shape(3)),
    );
    let (mut a, mut b) = (
        TestIo::for_node(one.as_ref()),
        TestIo::for_node(three.as_ref()),
    );
    for io in [&mut a, &mut b] {
        io.clear("phase").clear("speed");
    }
    for n in 0..300 {
        let tick = on_clock(n, 0.5);
        let c = out(cycle.as_mut(), &mut cycle_io, &tick)[0];
        let fed = || Frame::new("c", 0.0, column(c));
        a.set("cycle", fed());
        b.set("cycle", fed());
        let (x, y) = (
            out(one.as_mut(), &mut a, &tick)[0],
            out(three.as_mut(), &mut b, &tick)[0],
        );
        // The node's own 9 Hz is set aside: the cycle, and three times it
        assert_eq!(x, c, "tick {n}");
        assert!(
            (f64::from(y) - (3.0 * f64::from(c)).rem_euclid(1.0)).abs() < 1e-6,
            "tick {n}"
        );
    }
}

#[test]
fn a_twinkle_fed_by_a_cycle_sets_its_own_frequency_aside() {
    let settings = |f: f64| json!({"id": "tw", "seed": 3, "frequency_hz": f});
    let (mut slow, mut fast) = (
        build("TwinkleEffectNode", &settings(0.1)),
        build("TwinkleEffectNode", &settings(5.0)),
    );
    let picture = Frame::new(
        "in",
        0.0,
        MatrixPayload::new(Array2::from_elem((6, 3), 0.5)),
    );
    let (mut a, mut b) = (
        TestIo::for_node(slow.as_ref()),
        TestIo::for_node(fast.as_ref()),
    );
    for io in [&mut a, &mut b] {
        io.set("input", picture.clone());
        io.set("cycle", Frame::new("c", 0.0, column(0.3)));
    }
    for n in 0..20 {
        assert_eq!(
            out(slow.as_mut(), &mut a, &root(n)),
            out(fast.as_mut(), &mut b, &root(n))
        );
    }
}
