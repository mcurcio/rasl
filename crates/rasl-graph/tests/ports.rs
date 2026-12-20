//! `tests/graph/test_ports.py` and `test_registry.py`'s default-port test, by name, where
//! they apply to S0's port specs. Construction checks (`TestPortSpecErrors`, a tuple
//! `produces`, `count_of` with `same_as`) and Python's port buffers have no Rust
//! counterpart: `CountSpec` cannot hold a negative or malformed count, and frames are
//! copy-on-write (see `routing.rs`).

use rasl_graph::{CountSpec, InputPortSpec, OutputPortSpec, PortSpecs};
use rasl_signal::MATRIX;

fn spec(count: CountSpec) -> InputPortSpec {
    InputPortSpec::new(&MATRIX).count(count)
}

#[test]
fn test_fixed_channels() {
    let c = spec(CountSpec::Fixed(512)).count;
    assert_eq!(
        (c.fixed_count(), c.min_count(), c.max_count()),
        (Some(512), 512, Some(512))
    );
    assert!(!c.is_variable());
}

#[test]
fn test_variable_no_bounds() {
    let c = spec(CountSpec::Any).count;
    assert_eq!(
        (c.fixed_count(), c.min_count(), c.max_count()),
        (None, 0, None)
    );
    assert!(c.is_variable());
}

#[test]
fn test_variable_min_only() {
    let c = spec(CountSpec::range(3, None).unwrap()).count;
    assert_eq!(
        (c.fixed_count(), c.min_count(), c.max_count()),
        (None, 3, None)
    );
    assert!(c.is_variable());
}

#[test]
fn test_variable_min_max() {
    let c = spec(CountSpec::range(0, Some(512)).unwrap()).count;
    assert_eq!(
        (c.fixed_count(), c.min_count(), c.max_count()),
        (None, 0, Some(512))
    );
    assert!(c.is_variable());
}

#[test]
fn test_variable_zero_min() {
    let c = spec(CountSpec::range(0, None).unwrap()).count;
    assert_eq!((c.min_count(), c.max_count()), (0, None));
    assert!(c.is_variable());
}

#[test]
fn test_default_is_variable() {
    let c = InputPortSpec::new(&MATRIX).count;
    assert!(c.is_variable());
    assert_eq!(c.fixed_count(), None);
}

#[test]
fn test_validate_index_fixed() {
    let c = CountSpec::Fixed(10);
    assert!(c.validate_index(0) && c.validate_index(9) && !c.validate_index(10));
}

#[test]
fn test_validate_index_variable_bounded() {
    let c = CountSpec::range(0, Some(100)).unwrap();
    assert!(c.validate_index(0) && c.validate_index(99) && !c.validate_index(100));
}

#[test]
fn test_validate_index_variable_unbounded() {
    let c = CountSpec::Any;
    assert!(c.validate_index(0) && c.validate_index(1_000_000));
}

#[test]
fn test_validate_range_fixed() {
    let c = CountSpec::Fixed(10);
    assert!(c.validate_range(0, 10) && c.validate_range(5, 10) && c.validate_range(0, 5));
    assert!(!c.validate_range(0, 11) && !c.validate_range(5, 11));
}

#[test]
fn test_validate_range_empty() {
    let c = CountSpec::Fixed(10);
    assert!(c.validate_range(5, 5) && c.validate_range(0, 0));
}

#[test]
fn test_validate_range_invalid_order() {
    assert!(!CountSpec::Fixed(10).validate_range(5, 3));
}

#[test]
fn test_max_less_than_min() {
    let error = CountSpec::range(10, Some(5)).unwrap_err();
    assert!(error.contains("must be >="), "{error}");
}

#[test]
fn test_output_port_type_name() {
    assert_eq!(
        OutputPortSpec::new(&MATRIX).produces.domain_name(),
        "matrix"
    );
}

#[test]
fn test_with_default_names_the_default_and_survives_a_clone() {
    let group = PortSpecs::new([
        ("a", OutputPortSpec::new(&MATRIX)),
        ("b", OutputPortSpec::new(&MATRIX)),
    ]);
    assert!(group.get_default().is_none());
    let chosen = group.clone().with_default("b");
    assert_eq!(chosen.get_default().unwrap().0, "b");
    assert_eq!(chosen.clone().get_default().unwrap().0, "b");
    assert!(std::panic::catch_unwind(|| group.with_default("c")).is_err());
}
