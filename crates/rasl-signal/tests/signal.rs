//! Ports of `tests/signal/test_counter.py`, `test_frame.py` and `test_smoothing.py`, by name.

use ndarray::{array, Array2};
use rasl_signal::*;

mod counter {
    use super::*;

    thread_local! {
        /// The source of this test's counters.
        static SOURCE: CountSource = CountSource::issue();
    }

    fn source() -> CountSource {
        SOURCE.with(|s| *s)
    }

    fn rc(value: i64) -> RollingCounter {
        RollingCounter::new(value, 1 << 16, source()).unwrap()
    }

    #[test]
    fn test_it_is_registered_as_counter_and_is_not_a_matrix() {
        assert!(std::ptr::eq(get_payload_type("counter").unwrap(), &COUNTER));
        assert_eq!(COUNTER.domain, "counter");
        assert!(!COUNTER.is_a(&MATRIX));
    }

    #[test]
    fn test_the_defaults() {
        // Rust: a count starts at 0, with the default modulus, of a new source
        let (a, b) = (RollingCounter::start(), RollingCounter::start());
        assert_eq!((a.value(), a.modulus()), (0, 1 << 16));
        assert_ne!(a.source(), b.source(), "each start is a new source");
    }

    #[test]
    fn test_a_bad_value_or_modulus_is_refused() {
        for (value, modulus) in [(0, 1), (0, 0), (-1, 10), (10, 10), (11, 10)] {
            assert!(RollingCounter::new(value, modulus, source())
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
            RollingCounter::new(3, 8, source()).unwrap(),
            RollingCounter::new(5, 8, source()).unwrap(),
        );
        assert_eq!(a.advanced_since(b).unwrap(), 6);
    }

    #[test]
    fn test_advanced_since_refuses_another_modulus() {
        let error = RollingCounter::new(1, 8, source())
            .unwrap()
            .advanced_since(RollingCounter::new(1, 16, source()).unwrap());
        assert!(error.unwrap_err().0.contains("modulus 8 and 16"));
    }

    #[test]
    fn test_advanced_since_refuses_another_source() {
        let error = rc(5).advanced_since(RollingCounter::start());
        assert!(error.unwrap_err().0.contains("two sources"));
    }

    // test_it_is_immutable: RollingCounter has no setters; Rust's types enforce it.

    #[test]
    fn test_nothing_coerces_into_a_counter() {
        assert!(!COUNTER.coerces_from(&FRAME_PAYLOAD));
        assert!(!COUNTER.coerces_from(&MATRIX));
    }

    #[test]
    fn test_describe_names_the_value_and_modulus() {
        let d = RollingCounter::new(7, 100, source()).unwrap().describe();
        assert_eq!((d.type_name, d.domain), ("RollingCounter", "counter"));
        assert_eq!(d.attrs.get("value").unwrap(), "7");
        assert_eq!(d.attrs.get("modulus").unwrap(), "100");
        assert_eq!(d.attrs.len(), 2, "the source is not data");
    }

    #[test]
    fn test_debug_shows_value_and_modulus_and_equality_compares_the_source() {
        let (a, b) = (RollingCounter::start(), RollingCounter::start());
        assert_eq!(
            format!("{a:?}"),
            "RollingCounter { value: 0, modulus: 65536 }",
            "the same text every run"
        );
        assert_eq!(format!("{a:?}"), format!("{b:?}"));
        assert_ne!(a, b, "two sources are two counts");
    }
}

mod count_reader {
    //! Rust only: the count reader a node holds per count input.

    use super::*;

    #[test]
    fn test_it_gives_the_steps_since_its_last_reading_whatever_the_rate() {
        let start = RollingCounter::start();
        let mut reader = CountReader::default();
        assert_eq!(reader.read(Some(start)), 0, "a first reading never fires");
        assert_eq!(reader.read(Some(start)), 0);
        assert_eq!(reader.read(Some(start.advanced(3))), 3, "three at once");
        assert_eq!(reader.read(Some(start.advanced(4))), 1);
        assert_eq!(reader.read(Some(start.advanced(4))), 0, "nothing new");
        // Across the wrap
        let late = start.advanced(65534);
        reader.read(Some(late));
        assert_eq!(reader.read(Some(late.advanced(3))), 3);
    }

    #[test]
    fn test_a_first_reading_is_none_of_the_count_before_it() {
        let mut reader = CountReader::default();
        assert_eq!(reader.read(Some(RollingCounter::start().advanced(41))), 0);
    }

    #[test]
    fn test_a_new_source_starts_fresh_and_none_forgets() {
        let a = RollingCounter::start().advanced(10);
        let b = RollingCounter::start().advanced(20);
        let mut reader = CountReader::default();
        reader.read(Some(a));
        assert_eq!(reader.read(Some(b)), 0, "another count is not 10 steps");
        assert_eq!(reader.read(Some(b.advanced(2))), 2);
        // A restarted count is a new source, never a wrap of the old one
        let restarted = RollingCounter::start();
        assert_eq!(reader.read(Some(restarted)), 0);
        assert_eq!(reader.read(Some(restarted.advanced(1))), 1);
        // None forgets: the next reading is a first one
        assert_eq!(reader.read(None), 0);
        assert_eq!(reader.read(Some(restarted.advanced(5))), 0);
        assert_eq!(reader.read(Some(restarted.advanced(6))), 1);
    }

    #[test]
    fn test_only_false_to_true_rises() {
        assert!(rose(Some(false), true));
        assert!(!rose(None, true), "a first reading never rises");
        assert!(!rose(Some(true), true));
        assert!(!rose(Some(true), false));
        assert!(!rose(Some(false), false));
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
            .coerce(&Payload::Counter(RollingCounter::start()))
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

mod difference {
    use super::*;

    #[test]
    fn it_is_the_largest_absolute_difference_either_way_round() {
        let (a, b) = (
            array![[0.5, 0.25], [1.0, 0.0]],
            array![[0.5, 0.5], [0.25, 0.0]],
        );
        assert_eq!(largest_difference(a.view(), b.view()), Some(0.75));
        assert_eq!(largest_difference(b.view(), a.view()), Some(0.75));
        assert_eq!(largest_difference(a.view(), a.view()), Some(0.0));
    }

    #[test]
    fn nan_and_no_values_are_infinitely_far() {
        let (nan, one) = (array![[f32::NAN], [0.0]], array![[f32::NAN], [0.0]]);
        assert_eq!(
            largest_difference(nan.view(), one.view()),
            Some(f32::INFINITY)
        );
        let none = Array2::<f32>::zeros((0, 3));
        assert_eq!(
            largest_difference(none.view(), none.view()),
            Some(f32::INFINITY)
        );
    }

    #[test]
    fn other_shapes_are_not_compared() {
        let (a, b) = (Array2::<f32>::zeros((2, 3)), Array2::<f32>::zeros((3, 2)));
        assert_eq!(largest_difference(a.view(), b.view()), None);
    }
}
