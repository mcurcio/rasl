//! The offline network the parity tracer uses: every device's packets are recorded in pull
//! order, on the thread that pulls, and nothing leaves the process. Its own test binary,
//! because going offline is process-wide.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use ndarray::Array2;
use rasl_devices::net::{self, Offline, PacketTap};
use rasl_graph::testing::{test_context_with, TestIo, UnsharedResources};
use rasl_graph::{get_node_type, TickContext, Wiring};
use rasl_signal::{Frame, MatrixPayload};
use serde_json::json;

#[derive(Default)]
struct Kept(Mutex<Vec<(SocketAddr, Vec<u8>)>>);

impl PacketTap for Kept {
    fn sent(&self, _proto: &'static str, dest: SocketAddr, data: &[u8]) {
        self.0.lock().unwrap().push((dest, data.to_vec()));
    }
}

impl Kept {
    fn take(&self) -> Vec<(String, Vec<u8>)> {
        std::mem::take(&mut *self.0.lock().unwrap())
            .into_iter()
            .map(|(a, d)| (a.to_string(), d))
            .collect()
    }
}

const TICK: TickContext = TickContext {
    tick: 0,
    t: 0.0,
    dt: 0.0,
    wall_time: 0.0,
};

fn wiring(input: &str) -> Wiring {
    Wiring {
        inputs: BTreeSet::from([Arc::from(input)]),
        outputs: BTreeSet::new(),
    }
}

fn levels(values: &[f32]) -> Frame {
    Frame::new(
        "src",
        0.0,
        MatrixPayload::new(Array2::from_shape_vec((values.len(), 1), values.to_vec()).unwrap()),
    )
}

#[tokio::test]
async fn offline_devices_record_their_packets_in_pull_order_on_the_pulling_thread() {
    let kept = Arc::new(Kept::default());
    net::set_offline(Some(Arc::new(Offline::new(kept.clone(), [7; 16], 42))));
    let resources = Arc::new(UnsharedResources::default());

    // DDP: the pull sends at once
    let ddp_type = get_node_type("DdpSink").unwrap();
    let mut ddp = (ddp_type.build)(&json!({"id": "d", "target": "10.0.0.9"})).unwrap();
    let ctx = test_context_with("d", wiring("input"), Arc::clone(&resources));
    ddp.start(&ctx).await.unwrap();
    let mut io = TestIo::for_node(ddp.as_ref());
    io.set("input", levels(&[1.0, 0.0, 0.5]));
    rasl_graph::testing::pull(ddp.as_mut(), &TICK, &mut io).unwrap();
    let sent = kept.take();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "10.0.0.9:4048");
    assert_eq!(&sent[0].1[10..], &[255, 0, 127]);

    // a host name is looked up inline offline, so the first pull already sends
    let mut named = (ddp_type.build)(&json!({"id": "n", "target": "localhost"})).unwrap();
    let ctx = test_context_with("n", wiring("input"), Arc::clone(&resources));
    named.start(&ctx).await.unwrap();
    let mut io = TestIo::for_node(named.as_ref());
    io.set("input", levels(&[1.0]));
    rasl_graph::testing::pull(named.as_mut(), &TICK, &mut io).unwrap();
    let sent = kept.take();
    assert_eq!(
        sent.len(),
        1,
        "a host name is resolved before the offline send"
    );
    assert!(sent[0].0.ends_with(":4048"));

    // sACN: the pull stages; the end of the tick sends the data, then the sync
    let sacn_type = get_node_type("SacnUniverse").unwrap();
    let mut u = (sacn_type.build)(
        &json!({"id": "u", "universe": 1, "channels": 2, "sync": 9, "target": "10.0.0.8"}),
    )
    .unwrap();
    let ctx = test_context_with("u", wiring("dmx"), Arc::clone(&resources));
    u.start(&ctx).await.unwrap();
    let mut io = TestIo::for_node(u.as_ref());
    io.set("dmx", levels(&[1.0, 0.0]));
    rasl_graph::testing::pull(u.as_mut(), &TICK, &mut io).unwrap();
    assert!(kept.take().is_empty(), "staged until the end of the tick");
    resources.end_tick(&TICK).unwrap();
    let sent = kept.take();
    assert_eq!(sent.len(), 2, "data, then sync");
    assert!(sent.iter().all(|(a, _)| a == "10.0.0.8:5568"));
    assert_eq!(&sent[0].1[22..38], &[7; 16], "the offline CID");
    u.stop(&ctx).await.unwrap();

    net::set_offline(None);
}
