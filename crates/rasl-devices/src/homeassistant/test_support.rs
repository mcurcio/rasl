//! What the Home Assistant node tests share beyond the light's helpers
//! ([`super::light::tests::context`], [`super::light::tests::share_fake`]): frames for
//! inputs, the outputs a node pushed, and waiting for a node's task.

use std::collections::BTreeMap;
use std::time::Duration;

use ndarray::Array2;
use rasl_signal::{Frame, MatrixPayload, Tags, BOOL};

use crate::testutil::Pushes;

/// A bool frame of 1 element.
pub(crate) fn bool_frame(value: bool) -> Frame {
    let data = Array2::from_elem((1, 1), if value { 1.0 } else { 0.0 });
    Frame::new(
        "t",
        0.0,
        MatrixPayload::of_type(&BOOL, data, Tags::default()).unwrap(),
    )
}

/// A plain matrix frame of 1 element.
pub(crate) fn value_frame(value: f32) -> Frame {
    Frame::new(
        "t",
        0.0,
        MatrixPayload::new(Array2::from_elem((1, 1), value)),
    )
}

/// The last value pushed to each output.
pub(crate) fn pushed(pushes: &Pushes) -> BTreeMap<String, f32> {
    pushes
        .frames()
        .into_iter()
        .map(|(port, frame)| {
            let value = frame.payload().as_matrix().expect("a matrix").data()[[0, 0]];
            (port, value)
        })
        .collect()
}

/// `pairs` as [`pushed`] gives them.
pub(crate) fn values(pairs: &[(&str, f32)]) -> BTreeMap<String, f32> {
    pairs.iter().map(|(k, v)| ((*k).to_string(), *v)).collect()
}

/// Wait until `done` holds (a node's task runs on the test's runtime), at most 2 s.
pub(crate) async fn until(mut done: impl FnMut() -> bool) {
    for _ in 0..400 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("not within 2 s");
}
