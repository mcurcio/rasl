//! pull_rate_of: a rate may be None (this instance drives nothing) or depend on wiring. A
//! port of `tests/runtime/test_timing.py`.
//!
//! Not ported, because Rust's types rule them out: a rate function of the wrong shape
//! (`test_a_rate_function_of_the_wrong_shape_names_the_node_and_the_fix`) and a wiring rate
//! called without wiring (`test_a_wiring_rate_without_wiring_is_an_error`; `pull_rate`
//! always gets it).

mod common;

use std::sync::Arc;

use common::Probe;
use rasl_graph::Wiring;
use rasl_runtime::pull_rate_of;

#[test]
fn test_a_rate_callable_returning_none_means_the_node_drives_nothing() {
    let mut node = Probe::new("n");
    node.hz = None;
    assert_eq!(pull_rate_of("n", &node, &Wiring::default()), Ok(None));
}

#[test]
fn test_a_rate_that_is_not_none_must_be_a_positive_finite_number() {
    for bad in [0.0, -1.0, f64::INFINITY, f64::NAN] {
        let node = Probe::sink("n", bad);
        let error = pull_rate_of("n", &node, &Wiring::default()).unwrap_err();
        assert!(
            error.0.starts_with("Node 'n' declares a pull rate of "),
            "{}",
            error.0
        );
    }
    let error = pull_rate_of("n", &Probe::sink("n", 0.0), &Wiring::default()).unwrap_err();
    assert_eq!(
        error.0,
        "Node 'n' declares a pull rate of 0.0 Hz; it must be positive and finite"
    );
}

/// A node whose rate depends on its wiring: 40 Hz when its `dmx` input is wired.
struct Wired(Probe);

#[async_trait::async_trait]
impl rasl_graph::Node for Wired {
    fn inputs(&self) -> &rasl_graph::PortSpecs<rasl_graph::InputPortSpec> {
        self.0.inputs()
    }
    fn outputs(&self) -> &rasl_graph::PortSpecs<rasl_graph::OutputPortSpec> {
        self.0.outputs()
    }
    fn base(&self) -> &rasl_graph::NodeBase {
        self.0.base()
    }
    fn base_mut(&mut self) -> &mut rasl_graph::NodeBase {
        self.0.base_mut()
    }
    fn pull_rate(&self, wiring: &Wiring) -> Option<f64> {
        wiring.has_input("dmx").then_some(40.0)
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[test]
fn test_a_wiring_rate_sees_the_nodes_wiring() {
    let node = Wired(Probe::new("n"));
    let mut inputs = Wiring::default();
    inputs.inputs.insert(Arc::from("dmx"));
    let mut outputs = Wiring::default();
    outputs.outputs.insert(Arc::from("dmx"));
    assert_eq!(pull_rate_of("n", &node, &inputs), Ok(Some(40.0)));
    assert_eq!(pull_rate_of("n", &node, &outputs), Ok(None));
}

#[test]
fn test_a_node_without_a_declared_rate_has_none() {
    assert_eq!(
        pull_rate_of("n", &Probe::new("n"), &Wiring::default()),
        Ok(None)
    );
}

/// Python raises the rate function's own error, not a wrong-shape one. A Rust rate function
/// cannot have the wrong shape, but it can panic: the error names the node and the panic,
/// not a bad rate.
#[test]
fn test_an_error_inside_a_rate_function_is_not_reported_as_a_wrong_shape() {
    let node = Probe::sink("n", 50.0);
    node.rate_panics
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let error = pull_rate_of("n", &node, &rasl_graph::Wiring::default()).unwrap_err();
    assert!(
        error
            .0
            .starts_with("Node 'n': its pull rate function panicked: "),
        "{error}"
    );
    assert!(error.0.contains("an interval"), "{error}");
    assert!(!error.0.contains("positive and finite"), "{error}");
}
