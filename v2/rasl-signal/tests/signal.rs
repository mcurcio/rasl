//! Ports of `tests/signal/test_counter.py`, `test_frame.py` and `test_smoothing.py`, by name.

use ndarray::{array, Array2};
use rasl_signal::*;

mod counter {
    use super::*;

    fn rc(value: i64) -> RollingCounter {
        RollingCounter::new(value, 1 << 16).unwrap()
    }

    #[test]
    fn test_it_is_registered_as_counter_and_is_not_a_matrix() {
        assert!(std::ptr::eq(get_payload_type("counter").unwrap(), &COUNTER));
        assert_eq!(COUNTER.domain, "counter");
        assert!(!COUNTER.is_a(&MATRIX));
    }

    #[test]
    fn test_the_defaults() {
        assert_eq!(
            RollingCounter::default(),
            RollingCounter::new(0, 1 << 16).unwrap()
        );
    }

    #[test]
    fn test_a_bad_value_or_modulus_is_refused() {
        for (value, modulus) in [(0, 1), (0, 0), (-1, 10), (10, 10), (11, 10)] {
            assert!(RollingCounter::new(value, modulus)
                .unwrap_err()
                .0
                .contains("RollingCounter"));
        }
    }

    #[test]
    fn test_advanced_wraps_and_returns_a_new_counter() {
        let counter = rc(65534);
        assert_eq!(counter.advanced(1), rc(65535));
        assert_eq!(counter.advanced(2), rc(0));
        assert_eq!(counter.advanced(-65535), rc(65535));
        assert_eq!(counter, rc(65534));
    }

    #[test]
    fn test_advanced_since_counts_across_the_wrap() {
        let before = rc(65530);
        assert_eq!(before.advanced(10).advanced_since(before).unwrap(), 10);
        assert_eq!(before.advanced_since(before).unwrap(), 0);
        let (a, b) = (
            RollingCounter::new(3, 8).unwrap(),
            RollingCounter::new(5, 8).unwrap(),
        );
        assert_eq!(a.advanced_since(b).unwrap(), 6);
    }

    #[test]
    fn test_advanced_since_refuses_another_modulus() {
        let error = RollingCounter::new(1, 8)
            .unwrap()
            .advanced_since(RollingCounter::new(1, 16).unwrap());
        assert!(error.unwrap_err().0.contains("modulus 8 and 16"));
    }

    // test_it_is_immutable: RollingCounter has no setters; Rust's types enforce it.

    #[test]
    fn test_nothing_coerces_into_a_counter() {
        assert!(!COUNTER.coerces_from(&FRAME_PAYLOAD));
        assert!(!COUNTER.coerces_from(&MATRIX));
    }

    #[test]
    fn test_describe_names_the_value_and_modulus() {
        let d = RollingCounter::new(7, 100).unwrap().describe();
        assert_eq!((d.type_name, d.domain), ("RollingCounter", "counter"));
        assert_eq!(d.attrs.get("value").unwrap(), "7");
        assert_eq!(d.attrs.get("modulus").unwrap(), "100");
    }
}

mod frame {
    use super::*;
    use std::sync::Arc;

    fn zeros() -> MatrixPayload {
        MatrixPayload::new(Array2::zeros((512, 1)))
    }

    #[test]
    fn test_frame_creation() {
        let metadata: Metadata = [(Arc::from("sourceUniverse"), MetaValue::Int(1))]
            .into_iter()
            .collect();
        let frame = Frame::with_all("sacn.universe.1", 12.5, zeros(), Arc::new(metadata));
        assert_eq!(frame.topic(), "sacn.universe.1");
        assert_eq!(frame.timestamp(), 12.5);
        assert_eq!(frame.payload().as_matrix().unwrap().count(), 512);
        assert_eq!(
            frame.metadata().get("sourceUniverse"),
            Some(&MetaValue::Int(1))
        );
    }

    #[test]
    fn test_frame_default_metadata() {
        assert!(Frame::new("test.topic", 0.0, zeros()).metadata().is_empty());
    }

    // test_frame_is_frozen: Frame has no setters; Rust's types enforce it.

    #[test]
    fn test_frame_with_metadata() {
        let original = Frame::new("test.topic", 1.0, zeros())
            .with_metadata([("key1", MetaValue::Str("value1".into()))]);
        let updated = original.with_metadata([
            ("key2", MetaValue::Str("value2".into())),
            ("key3", MetaValue::Str("value3".into())),
        ]);
        assert_eq!(original.metadata().len(), 1);
        assert_eq!(updated.metadata().len(), 3);
        assert_eq!(updated.topic(), original.topic());
        assert_eq!(updated.timestamp(), original.timestamp());
        assert_eq!(updated.payload(), original.payload());
    }

    #[test]
    fn test_frame_with_metadata_overwrites() {
        let original = Frame::new("t", 1.0, zeros())
            .with_metadata([("key", MetaValue::Str("old_value".into()))]);
        let updated = original.with_metadata([("key", MetaValue::Str("new_value".into()))]);
        assert_eq!(
            original.metadata().get("key"),
            Some(&MetaValue::Str("old_value".into()))
        );
        assert_eq!(
            updated.metadata().get("key"),
            Some(&MetaValue::Str("new_value".into()))
        );
    }

    #[test]
    fn test_frame_payload_normalized_range() {
        let frame = Frame::new("test", 0.0, MatrixPayload::new(array![[0.0], [0.5], [1.0]]));
        let data = frame.payload().as_matrix().unwrap().flatten();
        assert!(data.iter().all(|v| (0.0..=1.0).contains(v)));
    }

    #[test]
    fn test_bool_payload_keeps_its_class() {
        let mask = MatrixPayload::of_type(&BOOL, array![[1.0], [0.0]], Tags::default()).unwrap();
        let repeated = mask.repeat(3);
        assert!(std::ptr::eq(repeated.payload_type(), &BOOL));
        assert_eq!(repeated.count(), 6);
        assert_eq!(mask.describe().type_name, "BoolPayload");
        assert!(mask.repr().starts_with("BoolPayload<"));
    }

    #[test]
    fn a_shared_frame_never_changes_under_its_reader() {
        let original = Frame::new("t", 0.0, MatrixPayload::new(array![[1.0]]));
        let mut payload = original.payload().as_matrix().unwrap().clone();
        payload.data_mut()[[0, 0]] = 2.0;
        assert_eq!(original.payload().as_matrix().unwrap().data()[[0, 0]], 1.0);
        assert_eq!(payload.data()[[0, 0]], 2.0);
    }

    #[test]
    fn a_plain_matrix_coerces_into_bool_and_a_counter_does_not() {
        let plain = Payload::Matrix(MatrixPayload::new(array![[3.0], [0.0]]));
        let mask = BOOL.coerce(&plain).unwrap();
        assert!(std::ptr::eq(mask.payload_type(), &BOOL));
        assert_eq!(mask.as_matrix().unwrap().flatten(), vec![1.0, 0.0]);
        let error = MATRIX
            .coerce(&Payload::Counter(RollingCounter::default()))
            .unwrap_err();
        assert_eq!(
            error.message,
            "RollingCounter cannot be made a MatrixPayload"
        );
        assert!(
            BOOL.coerces_from(&MATRIX) && !MATRIX.coerces_from(&BOOL) && !BOOL.coerces_from(&BOOL)
        );
        assert!(MATRIX.is_compatible_with(&LEVELS) && !LEVELS.is_compatible_with(&MATRIX));
    }
}

mod smoothing {
    use super::*;

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() <= 1e-12 * b.abs().max(1.0)
    }

    #[test]
    fn test_one_period_moves_a_step_by_one_minus_one_over_e() {
        assert!(approx(share(0.5, 0.5, 0.0), 1.0 - (-1.0f64).exp()));
    }

    #[test]
    fn test_a_period_of_zero_or_less_takes_the_target_at_once() {
        for period in [0.0, -1.0] {
            assert_eq!(share(0.1, period, 0.0), 1.0);
            assert_eq!(share(0.0, period, 0.0), 1.0);
            assert_eq!(share(0.1, period, 5.0), 1.0);
        }
    }

    #[test]
    fn test_no_time_moves_nothing() {
        for dt in [0.0, -1.0] {
            assert_eq!(share(dt, 0.2, 0.0), 0.0);
            assert_eq!(share(dt, 0.2, 10.0), 0.0);
        }
    }

    #[test]
    fn test_a_rate_adds_to_one_over_the_period() {
        let (dt, period, rate) = (0.02, 1.0, 40.0);
        assert!(approx(
            share(dt, period, rate),
            1.0 - (-dt * (1.0 / period + rate)).exp()
        ));
    }

    #[test]
    fn test_a_nan_or_negative_rate_reads_as_zero() {
        for rate in [f64::NAN, -3.0] {
            assert_eq!(share(0.05, 0.1, rate), share(0.05, 0.1, 0.0));
        }
    }

    #[test]
    fn test_an_array_rate_gives_a_float32_array_of_its_shape() {
        let rates = [0.0f32, 2.0, f32::NAN, -1.0, 10.0, 0.5];
        let out = rasl_signal::smoothing::share_each(0.1, 0.5, &rates);
        assert_eq!(out.len(), 6);
        for (got, r) in out.iter().zip(rates) {
            let r = if r > 0.0 { f64::from(r) } else { 0.0 };
            let want = 1.0 - (-0.1 * (1.0 / 0.5 + r)).exp();
            assert!(
                (f64::from(*got) - want).abs() <= 1e-6 * want,
                "{got} {want}"
            );
        }
    }

    #[test]
    fn test_an_array_rate_follows_the_period_and_dt_rules() {
        assert_eq!(
            rasl_signal::smoothing::share_each(0.1, 0.0, &[1.0, 1.0]),
            vec![1.0, 1.0]
        );
        assert_eq!(
            rasl_signal::smoothing::share_each(0.0, 0.3, &[1.0, 1.0]),
            vec![0.0, 0.0]
        );
    }
}

mod color_width {
    use super::*;

    static TEST_RGB: PayloadType = PayloadType {
        model: Some("srgb"),
        ..PayloadType::plain(
            "TestRgb",
            "color",
            Some(&MATRIX),
            Some(3),
            PayloadKind::Matrix,
        )
    };

    #[test]
    fn a_fixed_width_colour_type_checks_and_reshapes_as_python() {
        let wide = MatrixPayload::of_type(&TEST_RGB, Array2::zeros((2, 4)), Tags::default());
        assert_eq!(
            wide.unwrap_err().0,
            "TestRgb expects data with 3 components per element, got 4"
        );
        let flat =
            MatrixPayload::of_type(&TEST_RGB, Array2::zeros((6, 1)), Tags::default()).unwrap();
        assert_eq!(flat.data().dim(), (2, 3));
        let odd = MatrixPayload::of_type(&TEST_RGB, Array2::zeros((4, 1)), Tags::default());
        assert_eq!(
            odd.unwrap_err().0,
            "TestRgb cannot reshape data with 4 rows into 3-component elements"
        );
        assert!(MatrixPayload::new(Array2::zeros((2, 4)))
            .retyped(&TEST_RGB)
            .is_err());
    }
}
