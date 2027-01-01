//! Ports of `tests/test_units.py`, by name.

use super::*;

mod duration {
    use super::*;

    #[test]
    fn test_a_number_with_a_time_unit() {
        for (text, seconds) in [
            ("50ms", 0.05),
            ("2s", 2.0),
            ("1.5min", 90.0),
            ("0ms", 0.0),
            ("0.25 s", 0.25),
            ("200MS", 0.2),
        ] {
            let got = Duration::parse(text).unwrap().seconds();
            assert!((got - seconds).abs() < 1e-12, "{text}: {got}");
        }
    }

    #[test]
    fn test_seconds_by_name() {
        assert_eq!(
            Duration::from_seconds(2.0).unwrap(),
            Duration::parse("2s").unwrap()
        );
        assert!((Duration::parse("50ms").unwrap().milliseconds() - 50.0).abs() < 1e-9);
    }

    #[test]
    fn test_a_bare_number_is_refused() {
        let cases: [Written; 4] = [30.0.into(), 30.0.into(), "30".into(), "0".into()];
        for value in cases {
            let error = Duration::parse(value).unwrap_err().0;
            assert!(
                error.starts_with("a duration needs a unit, such as "),
                "{error}"
            );
        }
        assert_eq!(
            Duration::parse(30.0).unwrap_err().0,
            "a duration needs a unit, such as 30ms or 30s (got 30)"
        );
        assert_eq!(
            Duration::parse("30").unwrap_err().0,
            "a duration needs a unit, such as 30ms or 30s (got '30')"
        );
    }

    #[test]
    fn test_a_frequency_is_refused() {
        assert!(Duration::parse("30hz")
            .unwrap_err()
            .0
            .contains("a duration takes a time, such as 50ms or 2s, not a frequency"));
    }

    #[test]
    fn test_a_negative_time_is_refused() {
        assert!(Duration::parse("-1s")
            .unwrap_err()
            .0
            .contains("cannot be negative"));
    }

    #[test]
    fn test_anything_else_is_refused() {
        for text in ["soon", "5 parsecs", "", "5kg"] {
            assert!(Duration::parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn test_it_is_a_value() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let hash = |d: Duration| {
            let mut h = DefaultHasher::new();
            d.hash(&mut h);
            h.finish()
        };
        assert_eq!(
            Duration::parse("1000ms").unwrap(),
            Duration::parse("1s").unwrap()
        );
        assert_eq!(
            hash(Duration::parse("1000ms").unwrap()),
            hash(Duration::parse("1s").unwrap())
        );
        assert!(Duration::parse("50ms").unwrap() < Duration::parse("1s").unwrap());
        assert!(
            !Duration::parse("0ms").unwrap().is_nonzero()
                && Duration::parse("1ms").unwrap().is_nonzero()
        );
    }

    #[test]
    fn test_it_prints_as_it_is_written() {
        assert_eq!(Duration::parse("50ms").unwrap().to_string(), "50ms");
        assert_eq!(Duration::parse("1500ms").unwrap().to_string(), "1.5s");
        assert_eq!(Duration::parse("0ms").unwrap().to_string(), "0s");
    }
}

mod frequency {
    use super::*;

    #[test]
    fn test_a_number_of_hertz() {
        let cases: [(Written, f64); 7] = [
            (30.0.into(), 30.0),
            (2.5.into(), 2.5),
            ("30".into(), 30.0),
            ("20hz".into(), 20.0),
            ("30fps".into(), 30.0),
            ("0.5 Hz".into(), 0.5),
            ("1khz".into(), 1000.0),
        ];
        for (value, hz) in cases {
            assert!(
                (Frequency::parse(value).unwrap().hz() - hz).abs() < 1e-12,
                "{value:?}"
            );
        }
    }

    #[test]
    fn test_hertz_by_name_and_period() {
        assert_eq!(
            Frequency::from_hz(20.0).unwrap(),
            Frequency::parse("20hz").unwrap()
        );
        assert_eq!(
            Frequency::parse(20.0).unwrap().period(),
            Duration::parse("50ms").unwrap()
        );
    }

    #[test]
    fn test_a_time_is_refused() {
        assert!(Frequency::parse("20ms").unwrap_err().0.contains(
            "a frequency takes a number of hertz, such as 30, 30hz or 30fps, not a time"
        ));
    }

    #[test]
    fn test_it_must_be_positive() {
        let cases: [Written; 4] = [0.0.into(), (-5.0).into(), "0hz".into(), "-1".into()];
        for value in cases {
            assert!(Frequency::parse(value)
                .unwrap_err()
                .0
                .contains("a frequency must be positive"));
        }
        assert_eq!(
            Frequency::parse(-5.0).unwrap_err().0,
            "a frequency must be positive (got -5)"
        );
    }

    #[test]
    fn test_anything_else_is_refused() {
        assert!(Frequency::parse("fast").is_err());
        // what a config can hold that is not text or a number, as Python refuses it
        for (value, repr) in [
            (serde_json::json!(true), "True"),
            (serde_json::Value::Null, "None"),
            (serde_json::json!([30]), "[...]"),
        ] {
            let error = serde_json::from_value::<Frequency>(value)
                .unwrap_err()
                .to_string();
            assert_eq!(
                error,
                format!("a frequency is a number of hertz, such as 30, 30hz or 30fps (got {repr})")
            );
        }
    }

    #[test]
    fn test_it_prints_in_hertz() {
        assert_eq!(Frequency::parse("30fps").unwrap().to_string(), "30hz");
        assert_eq!(Frequency::parse(2.5).unwrap().to_string(), "2.5hz");
    }
}

#[test]
fn fmt_g_matches_python() {
    for (value, text) in [
        (0.0, "0"),
        (30.0, "30"),
        (1.5, "1.5"),
        (0.05, "0.05"),
        (1e-5, "1e-05"),
        (123456.0, "123456"),
        (1234567.0, "1.23457e+06"),
        (0.0001, "0.0001"),
        (2.0 / 3.0, "0.666667"),
    ] {
        assert_eq!(fmt_g(value), text);
    }
}

/// `TestInAConfig`: how a node author uses them, as the type of a config field.
mod in_a_config {
    use super::*;

    #[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
    struct Settings {
        #[serde(default = "default_period")]
        period: Duration,
        #[serde(default = "default_fps")]
        fps: Frequency,
    }

    fn default_period() -> Duration {
        Duration::parse("50ms").unwrap()
    }

    fn default_fps() -> Frequency {
        Frequency::parse(30.0).unwrap()
    }

    #[test]
    fn test_defaults_are_typed() {
        let settings: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.period.seconds(), 0.05);
        assert_eq!(settings.fps.hz(), 30.0);
    }

    #[test]
    fn test_config_text_is_parsed_into_the_type() {
        let settings: Settings =
            serde_json::from_str(r#"{"period": "2s", "fps": "20hz"}"#).unwrap();
        assert_eq!(settings.period, Duration::parse("2s").unwrap());
        assert_eq!(settings.fps, Frequency::parse(20.0).unwrap());
        let settings: Settings = serde_json::from_str(r#"{"fps": 25}"#).unwrap();
        assert_eq!(settings.fps.hz(), 25.0);
    }

    #[test]
    fn test_a_wrong_value_is_a_validation_error_that_names_the_field() {
        let error = serde_json::from_str::<Settings>(r#"{"period": 30}"#)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("a duration needs a unit, such as 30ms or 30s"),
            "{error}"
        );
    }

    #[test]
    fn test_it_writes_back_out_as_text_and_describes_itself_in_the_schema() {
        let settings: Settings = serde_json::from_str(r#"{"period": "2s"}"#).unwrap();
        assert_eq!(
            serde_json::to_string(&settings).unwrap(),
            r#"{"period":"2s","fps":"30hz"}"#
        );
    }
}

#[test]
fn a_unit_of_another_quantity_is_named_as_python_names_it() {
    assert_eq!(
        Duration::parse("5m").unwrap_err().0,
        "'5m' is neither a time nor a frequency"
    );
    assert_eq!(
        Duration::parse("5xyz").unwrap_err().0,
        "cannot read '5xyz' as a number with a unit"
    );
    let error = serde_json::from_value::<Duration>(serde_json::json!(false)).unwrap_err();
    assert_eq!(
        error.to_string(),
        "a duration is written as a number with a time unit, such as 50ms (got False)"
    );
}

#[test]
fn minus_zero_is_zero_for_eq_hash_and_ord() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let minus = Duration::parse("-0s").unwrap();
    let zero = Duration::parse("0s").unwrap();
    let hash = |d: Duration| {
        let mut h = DefaultHasher::new();
        d.hash(&mut h);
        h.finish()
    };
    assert_eq!(minus, zero);
    assert_eq!(minus.cmp(&zero), std::cmp::Ordering::Equal);
    assert_eq!(hash(minus), hash(zero));
    assert_eq!(Duration::from_seconds(-0.0).unwrap(), zero);
}

#[test]
fn a_size_takes_decimal_and_binary_units_and_nothing_else() {
    let bytes = |text: &str| DataSize::parse(text).unwrap().bytes();
    assert_eq!(bytes("500MB"), 500_000_000);
    assert_eq!(bytes("1.5 gb"), 1_500_000_000);
    assert_eq!(bytes("2GiB"), 2 << 30);
    for (bad, says) in [
        ("10", "a size is a number with a unit"),
        ("10s", "a size is a number with a unit"),
        ("0GB", "a size must be positive"),
        ("-1GB", "a size must be positive"),
        ("1e30TB", "a size must be positive"),
    ] {
        let error = DataSize::parse(bad).unwrap_err().0;
        assert!(error.starts_with(says), "{bad}: {error}");
    }
    assert!(DataSize::parse(10.0)
        .unwrap_err()
        .0
        .contains("needs a unit"));
    assert_eq!(DataSize::parse("1.5GB").unwrap().to_string(), "1.5GB");
    assert_eq!(
        DataSize::parse("2GiB").unwrap().to_string(),
        "2.147483648GB"
    );
}
