//! The sACN jitter buffer end to end: a received universe with `jitter { delay 0.05; }`
//! publishes each packet one delay after its arrival, on the runtime's clock, where the
//! same universe without one publishes it at the next tick. Packets go over loopback; the
//! runtime and the arrival stamps run on a simulated clock.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rasl_app::engine::Engine;
use rasl_devices::sacn::protocol;
use rasl_graph::TickContext;
use rasl_runtime::{ShowMode, SimClock};

type Seen = Arc<Mutex<Vec<(String, f64, f32)>>>;

struct Recorder(Seen, Arc<Mutex<f64>>);

impl rasl_runtime::TickObserver for Recorder {
    fn published(&mut self, node: &str, port: &str, frame: &rasl_signal::Frame) {
        if port == "dmx" {
            let v = frame.payload().as_matrix().unwrap().data()[[0, 0]];
            let now = *self.1.lock().unwrap();
            self.0.lock().unwrap().push((node.to_string(), now, v));
        }
    }
    fn input(&mut self, _: &str, _: &str, _: &rasl_signal::Frame) {}
    fn failed(&mut self, node: &str, error: &rasl_graph::NodeError) {
        panic!("{node} failed: {error}");
    }
}

fn config(port: u16) -> String {
    format!(
        "graph {{
    node SacnUniverse held {{ universe 1; channels 3; bind 127.0.0.1; port {port};
        jitter {{ delay 0.05; }} }}
    node SacnUniverse raw {{ universe 1; channels 3; bind 127.0.0.1; port {port}; }}
    node ConsoleSink a {{ fps 1; connect held; }}
    node ConsoleSink b {{ fps 1; connect raw; }}
}}
"
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_jitter_buffer_publishes_a_packet_one_delay_after_it_arrived() {
    let port = std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let dir = std::env::temp_dir().join(format!("rasl-jitter-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("jitter.conf");
    std::fs::write(&path, config(port)).unwrap();
    let engine = Engine::load(&path);
    std::fs::remove_dir_all(&dir).unwrap();
    let engine = engine.unwrap();

    let clock = SimClock::new();
    let stamp_clock = clock.clone();
    rasl_devices::sacn::set_stamp_clock(Some(Arc::new(move || {
        rasl_runtime::Clock::now(&stamp_clock)
    })));
    let (mut runtime, _updater) = engine
        .into_runtime(Some(Arc::new(clock.clone())), ShowMode::Inline)
        .unwrap();
    let seen: Seen = Arc::default();
    let now = Arc::new(Mutex::new(0.0));
    runtime.executor_mut().observer = Some(Box::new(Recorder(seen.clone(), now.clone())));
    runtime.start_nodes().await.unwrap();
    let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();

    let mut n = 0u64;
    let empty: [&str; 0] = [];
    // Packets every 0.1 s, arriving 0 to 20 ms late; ticks every 10 ms
    let late = [0.0, 0.02, 0.005, 0.015, 0.0, 0.01];
    for seq in 0..6u8 {
        let sent = 1.0 + f64::from(seq) * 0.1;
        let arrival = sent + late[usize::from(seq)];
        clock.set(arrival);
        let level = 10 + seq;
        let packet = protocol::encode_data(
            &[1; 16],
            1,
            seq,
            100,
            "stimulus",
            &[level, level, level],
            protocol::DataOptions::default(),
        )
        .unwrap();
        socket.send_to(&packet, ("127.0.0.1", port)).await.unwrap();
        // Let the receive task stamp it at `arrival`
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut t = arrival;
        while t < sent + 0.0999 {
            n += 1;
            clock.set(t);
            *now.lock().unwrap() = t;
            runtime.tick(&TickContext::new(n, t, 0.01, t), &empty).await;
            t += 0.01;
        }
    }
    runtime.stop_nodes().await;
    rasl_devices::sacn::set_stamp_clock(None);

    let seen = seen.lock().unwrap();
    let first = |node: &str, level: u8| {
        seen.iter()
            .find(|(n, _, v)| n == node && (*v * 255.0).round() as u8 == level)
            .map(|(_, t, _)| *t)
    };
    for seq in 0..6u8 {
        let arrival = 1.0 + f64::from(seq) * 0.1 + late[usize::from(seq)];
        let raw = first("raw", 10 + seq).expect("raw published");
        assert!(
            (raw - arrival).abs() < 1e-9,
            "raw {seq} at {raw}, arrived {arrival}"
        );
        let held = first("held", 10 + seq).expect("held published");
        // Until the sender's period is known (4 steps), one delay after its arrival; then
        // one delay after the sender's even line (here the on-time packets' line), within
        // a tick, whatever its own lateness
        let due = if seq < 4 {
            arrival + 0.05
        } else {
            1.0 + f64::from(seq) * 0.1 + 0.05
        };
        assert!(
            held >= due - 1e-9 && held < due + 0.01,
            "held {seq} at {held}, due {due}, arrived {arrival}"
        );
    }
}
