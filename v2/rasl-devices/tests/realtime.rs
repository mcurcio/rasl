//! The real-time rule for device sinks: once running, a pull allocates and frees nothing on
//! the show thread. Its own test binary, because the
//! counting allocator is process-wide.

use std::collections::BTreeSet;
use std::sync::Arc;

use ndarray::Array2;
use rasl_devices as _; // links its node types into the registry
use rasl_graph::mailbox::Bell;
use rasl_graph::testing::alloc::{allocations, CountingAllocator};
use rasl_graph::testing::{TestIo, UnsharedResources};
use rasl_graph::{get_node_type, Node, NodeContext, TickContext, Wiring};
use rasl_signal::{Frame, MatrixPayload};
use serde_json::json;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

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

/// Pull `node` `n` times as the show thread does, ending each tick, and count the pulls'
/// allocator calls. Each pull reads a frame made outside the count (`frame`), as a colour
/// node upstream makes a fresh one each tick. The end of the tick is not counted here: the
/// test harness's `UnsharedResources::end_tick` allocates itself; the sACN sender's own end
/// of tick is counted in its unit tests (`sacn::transport::tests`).
fn run(
    node: &mut dyn Node,
    io: &mut TestIo,
    input: &str,
    frame: &dyn Fn() -> Frame,
    resources: &UnsharedResources,
    n: usize,
) -> u64 {
    let mut calls = 0;
    for _ in 0..n {
        io.set(input, frame());
        calls += allocations(|| node.pull(&TICK, io).unwrap());
        resources.end_tick(&TICK).unwrap();
    }
    calls
}

/// A plain matrix of `n` rows of 3 values.
fn levels(n: usize) -> Frame {
    Frame::new(
        "src",
        0.0,
        MatrixPayload::new(Array2::from_elem((n, 3), 0.5)),
    )
}

/// An sRGB colour of `n` rows, with fresh colour tags, as rasl-color makes each one.
fn colours(n: usize) -> Frame {
    let rgb = rasl_color::new_color(&rasl_color::RGB, Array2::from_elem((n, 3), 0.5), None);
    Frame::new("src", 0.0, rgb.unwrap())
}

// The bell is the runtime's relayed one, so a pull's mailbox put only marks it; its relay
// never runs here, so the sending tasks stay asleep and only the show side is measured.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_running_device_sink_pull_allocates_and_frees_nothing() {
    let (bell, _relay) = Bell::relayed();
    let free = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    let plain: &dyn Fn() -> Frame = &|| levels(170);
    let colour: &dyn Fn() -> Frame = &|| colours(1);
    let strip: &dyn Fn() -> Frame = &|| colours(4);
    for (config, input, frame) in [
        (
            json!({"id": "d", "type": "DdpSink", "target": "127.0.0.1"}),
            "input",
            plain,
        ),
        (
            json!({"id": "dc", "type": "DdpSink", "target": "127.0.0.1"}),
            "input",
            strip,
        ),
        (
            json!({"id": "u", "type": "SacnUniverse", "universe": 1, "channels": 510,
                   "sync": 9, "target": "127.0.0.1"}),
            "dmx",
            plain,
        ),
        (
            json!({"id": "g", "type": "GoveeLight", "host": "127.0.0.1", "port": port}),
            "light",
            colour,
        ),
        (
            json!({"id": "l", "type": "LifxSink", "target": "127.0.0.1"}),
            "color",
            strip,
        ),
    ] {
        let ty = get_node_type(config["type"].as_str().unwrap()).unwrap();
        let mut config = config.clone();
        config.as_object_mut().unwrap().remove("type");
        let mut node = (ty.build)(&config).unwrap();
        let resources = Arc::new(UnsharedResources::default());
        let ctx = NodeContext::new(
            node.id(),
            Arc::clone(&resources) as Arc<dyn rasl_graph::Resources>,
            wiring(input),
            |task| {
                tokio::spawn(task);
            },
            |_| None,
        )
        .with_bell(bell.clone());
        node.start(&ctx).await.unwrap();
        // Let the sending task take its first look at the mailbox and park. A first look
        // that lands after some puts reads one, rotating a third, not yet grown, slot into
        // the writer's reach: a growth allocation, not a steady one.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let mut io = TestIo::for_node(node.as_ref());
        run(node.as_mut(), &mut io, input, frame, &resources, 8); // the first ticks size every mailbox slot
        let calls = run(node.as_mut(), &mut io, input, frame, &resources, 50);
        assert_eq!(calls, 0, "{} allocated in its steady pull", node.id());
        node.stop(&ctx).await.unwrap();
    }
}
