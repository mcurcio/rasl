//! `tests/nodes/test_hue_distance_node.py`.

use rasl_graph::testing::TestIo;
use rasl_graph::Node;

use super::*;
use crate::color::hue_distance::HueDistanceNode;
use crate::color::PlainConfig;

const RED: [f32; 3] = [1.0, 0.0, 0.0];
const BLUE: [f32; 3] = [0.0, 0.0, 1.0];
const BLACK: [f32; 3] = [0.0, 0.0, 0.0];

fn node() -> (HueDistanceNode, TestIo) {
    let config: PlainConfig = crate::support::parse(&serde_json::json!({"id": "change"})).unwrap();
    let n = HueDistanceNode::new(&config);
    let io = TestIo::for_node(&n);
    (n, io)
}

fn run(n: &mut HueDistanceNode, io: &mut TestIo) -> Option<Frame> {
    let before = io.written("out").len();
    n.pull(&tick_at(0, 9.0), io).unwrap();
    (io.written("out").len() > before).then(|| io.last("out").unwrap().clone())
}

fn value(f: &Frame) -> f32 {
    f.payload().as_matrix().unwrap().data()[[0, 0]]
}

#[test]
fn test_out_is_the_distance_and_0_while_b_has_no_frame() {
    let x = measure(&cells(&[(RED, 100), (BLACK, 44)]), 0.07);
    let y = measure(&cells(&[(BLUE, 100), (BLACK, 44)]), 0.07);
    let (mut n, mut io) = node();
    io.set("b", frame(1.0, y.clone()));
    assert!(run(&mut n, &mut io).is_none());

    let (mut n, mut io) = node();
    io.set("a", frame(2.0, x.clone()));
    let f = run(&mut n, &mut io).unwrap();
    assert_eq!(f.timestamp(), 2.0);
    assert_eq!(f.payload().as_matrix().unwrap().flatten(), vec![0.0]);
    io.set("b", frame(1.5, y.clone()));
    let f = run(&mut n, &mut io).unwrap();
    assert_eq!(f.timestamp(), 2.0);
    let want = api::distance(&x, &y);
    assert!(want > 0.0);
    assert!((f64::from(value(&f)) - want).abs() <= want * 1e-6);
}

#[test]
fn test_the_distance_is_the_same_with_a_and_b_swapped_and_stamped_with_the_newer_frame() {
    let x = measure(&cells(&[(RED, 100), (BLACK, 44)]), 0.07);
    let y = measure(&cells(&[(BLUE, 60), (RED, 40), (BLACK, 44)]), 0.07);
    let both = |a: (&MatrixPayload, f64), b: (&MatrixPayload, f64)| {
        let (mut n, mut io) = node();
        io.set("a", frame(a.1, a.0.clone()));
        io.set("b", frame(b.1, b.0.clone()));
        run(&mut n, &mut io).unwrap()
    };
    let forward = both((&x, 2.0), (&y, 3.5));
    let backward = both((&y, 2.0), (&x, 3.5));
    assert_eq!(value(&forward), value(&backward));
    assert!(value(&forward) > 0.0);
    assert_eq!(forward.timestamp(), 3.5);
    assert_eq!(backward.timestamp(), 3.5);
    assert_eq!(both((&x, 4.0), (&y, 3.5)).timestamp(), 4.0);
}
