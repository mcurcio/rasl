//! The spec builders refuse bad shapes, and the source config checks its frame rate, as
//! Python's `InputPortSpec`, `OutputPortSpec` and `SourceNodeConfig` do.

use rasl_graph::{
    node_config_schema, parse_node_config, CountSpec, Fps, InputPortSpec, Keeps, OutputPortSpec,
};
use rasl_signal::MATRIX;

#[test]
#[should_panic(expected = "values_multiple_of must be at least 1, got 0")]
fn values_multiple_of_must_be_positive() {
    let _ = InputPortSpec::new(&MATRIX).values_multiple_of(0);
}

#[test]
#[should_panic(expected = "components must be at least 1, got 0")]
fn components_must_be_positive() {
    let _ = InputPortSpec::new(&MATRIX).components(0);
}

#[test]
#[should_panic(expected = "OutputPortSpec.count_of is never given with same_as")]
fn count_of_is_never_given_with_same_as() {
    let _ = OutputPortSpec::new(&MATRIX).same_as(&["a"]).count_of("a");
}

#[test]
#[should_panic(expected = "OutputPortSpec.count_of is never given with same_as")]
fn count_of_is_never_given_with_a_fixed_count_in_either_order() {
    let _ = OutputPortSpec::new(&MATRIX)
        .count_of("a")
        .count(CountSpec::Fixed(3));
}

#[test]
#[should_panic(expected = "OutputPortSpec.same_as must name each input once")]
fn a_repeated_same_as_name_is_refused() {
    let _ = OutputPortSpec::new(&MATRIX).same_as(&["a", "a"]);
}

#[test]
#[should_panic(expected = "OutputPortSpec.same_as must name each input once")]
fn an_empty_same_as_is_refused() {
    let _ = OutputPortSpec::new(&MATRIX).same_as(&[]);
}

#[test]
#[should_panic(expected = "OutputPortSpec.keeps needs same_as")]
fn keeps_without_same_as_is_refused() {
    let _ = OutputPortSpec::new(&MATRIX).keeps(Keeps::OneOf(vec![&MATRIX]));
}

#[test]
fn good_shapes_build() {
    let out = OutputPortSpec::new(&MATRIX)
        .same_as(&["a", "b"])
        .keeps(Keeps::OneOf(vec![&MATRIX]));
    assert_eq!(out.same_as.len(), 2);
    let out = OutputPortSpec::new(&MATRIX).count_of("a");
    assert_eq!(out.count_of.as_deref(), Some("a"));
    let input = InputPortSpec::new(&MATRIX)
        .components(3)
        .values_multiple_of(3);
    assert_eq!(
        (input.components, input.values_multiple_of),
        (Some(3), Some(3))
    );
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Source {
    #[serde(default)]
    fps: Option<Fps>,
    /// Frequency in Hz
    #[serde(default)]
    frequency: f64,
}

#[test]
fn source_node_config_defaults() {
    let (base, own): (_, Source) = parse_node_config(&serde_json::json!({"id": "source"})).unwrap();
    assert_eq!(base.id, "source");
    assert!(own.fps.is_none());
}

#[test]
fn source_node_config_with_fps() {
    let (_, own): (_, Source) =
        parse_node_config(&serde_json::json!({"id": "s", "fps": 30.0})).unwrap();
    assert_eq!(own.fps.unwrap().hz(), 30.0);
    let (_, own): (_, Source) =
        parse_node_config(&serde_json::json!({"id": "s", "fps": "25hz"})).unwrap();
    assert_eq!(own.fps.unwrap().hz(), 25.0);
}

#[test]
fn source_node_config_fps_validation() {
    for fps in [serde_json::json!(0.05), serde_json::json!(1001)] {
        let error =
            parse_node_config::<Source>(&serde_json::json!({"id": "s", "fps": fps})).unwrap_err();
        assert!(
            error
                .message
                .contains("fps must be between 0.1hz and 1000hz"),
            "{}",
            error.message
        );
        assert_eq!(error.field.as_deref(), Some("fps"));
    }
}

#[test]
fn config_json_schema_export() {
    let schema = node_config_schema::<Source>();
    let props = &schema["properties"];
    assert_eq!(props["frequency"]["description"], "Frequency in Hz");
    assert!(
        props.get("id").is_some() && props.get("fps").is_some() && props.get("metadata").is_some()
    );
    assert_eq!(schema["required"], serde_json::json!(["id"]));
    assert_eq!(schema["additionalProperties"], false);
}

#[test]
fn a_bad_setting_is_named_in_the_error() {
    #[derive(Debug, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Smooth {
        smooth_period: f64,
    }
    let error = parse_node_config::<Smooth>(&serde_json::json!({"id": "s", "smooth_period": "x"}))
        .unwrap_err();
    assert_eq!(error.field.as_deref(), Some("smooth_period"), "{error:?}");
    let error =
        parse_node_config::<Smooth>(&serde_json::json!({"smooth_period": 1.0})).unwrap_err();
    assert!(error.message.contains("missing field `id`"), "{error:?}");
    let error = parse_node_config::<Smooth>(
        &serde_json::json!({"id": "s", "smooth_period": 1.0, "smoth": 1}),
    )
    .unwrap_err();
    assert_eq!(error.field.as_deref(), Some("smoth"), "{error:?}");
}
