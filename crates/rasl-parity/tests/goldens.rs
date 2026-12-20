//! The comparer against the committed goldens: every golden reads and matches itself, and a
//! changed value, a changed packet byte or a missing frame is reported where it happened.

use std::path::{Path, PathBuf};

use rasl_parity::{compare, Divergence, Tolerance, Trace};

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../parity/golden")
}

fn goldens() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for dir in [golden_dir(), golden_dir().join("graphs")] {
        for entry in std::fs::read_dir(&dir).expect("golden dir") {
            let path = entry.expect("entry").path();
            if path.to_string_lossy().ends_with(".jsonl.gz") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

#[test]
fn every_golden_reads_and_matches_itself() {
    let all = goldens();
    assert!(
        all.len() >= 35,
        "expected the 3 shipped configs and the fixture graphs, found {}",
        all.len()
    );
    for path in all {
        let trace = Trace::read_path(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert_eq!(trace.ticks.len(), 300, "{}", path.display());
        let report = compare(&trace, &trace, &Tolerance::default(), 5);
        assert!(report.passed(), "{}: {report}", path.display());
        assert!(report.frames > 0, "{}: no frames", path.display());
    }
}

fn twinkle() -> Trace {
    Trace::read_path(golden_dir().join("graphs/twinkle.jsonl.gz")).expect("twinkle golden")
}

#[test]
fn a_changed_value_is_reported_at_its_tick_node_port_and_index() {
    let golden = twinkle();
    let mut cand = golden.clone();
    let frame = cand.ticks[42]
        .frames
        .iter_mut()
        .find(|f| f.node == "bright" && f.io == "out")
        .expect("bright at tick 42");
    let mut values = rasl_parity::Array::decode("float32", frame.data.as_deref().unwrap()).unwrap();
    let rasl_parity::Array::F32(v) = &mut values else {
        panic!("float32")
    };
    v[37] += 0.01;
    let bytes: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
    use base64::Engine as _;
    frame.data = Some(base64::engine::general_purpose::STANDARD.encode(bytes));

    let report = compare(&golden, &cand, &Tolerance::default(), 10);
    match report.first() {
        Some(Divergence::Value {
            tick,
            node,
            port,
            index,
            at,
            count,
            ..
        }) => {
            assert_eq!(
                (
                    *tick,
                    node.as_str(),
                    port.as_str(),
                    *index,
                    at.as_slice(),
                    *count
                ),
                (42, "bright", "out", 37, &[12, 1][..], 1)
            );
        }
        other => panic!("expected a value divergence, got {other:?}"),
    }
    let text = report.to_string();
    assert!(
        text.starts_with("DIVERGED at tick 42: bright.out[12, 1] (flat 37): golden "),
        "{text}"
    );
}

#[test]
fn values_within_a_few_ulp_match() {
    let golden = twinkle();
    let mut cand = golden.clone();
    let frame = &mut cand.ticks[3].frames[0];
    let rasl_parity::Array::F32(mut v) =
        rasl_parity::Array::decode("float32", frame.data.as_deref().unwrap()).unwrap()
    else {
        panic!("float32")
    };
    for x in &mut v {
        *x = f32::from_bits(x.to_bits().wrapping_add(if *x > 0.0 { 3 } else { 0 }));
    }
    use base64::Engine as _;
    frame.data = Some(
        base64::engine::general_purpose::STANDARD
            .encode(v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>()),
    );
    let report = compare(&golden, &cand, &Tolerance::default(), 10);
    assert!(report.passed(), "{report}");
    assert!(report.max_f32_ulps <= 3);
}

#[test]
fn a_changed_packet_byte_and_a_missing_frame_are_reported() {
    let golden = Trace::read_path(golden_dir().join("graphs/ddp.jsonl.gz")).expect("ddp golden");
    let mut cand = golden.clone();
    use base64::Engine as _;
    let p = &mut cand.ticks[10].packets[1];
    let mut bytes = p.bytes().unwrap();
    bytes[12] ^= 0xff;
    p.data = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let removed = cand.ticks[20].frames.remove(0);

    let report = compare(&golden, &cand, &Tolerance::default(), 10);
    assert_eq!(report.divergences.len(), 2, "{report}");
    assert!(
        matches!(&report.divergences[0], Divergence::Packet { tick: 10, number: 1, what, .. } if what.starts_with("byte 12:")),
        "{report}"
    );
    assert!(
        matches!(&report.divergences[1], Divergence::MissingFrame { tick: 20, node, in_golden: true, .. } if *node == removed.node),
        "{report}"
    );
}

#[test]
fn a_different_tick_count_or_rate_is_reported_first() {
    let golden = twinkle();
    let mut cand = golden.clone();
    cand.ticks.truncate(100);
    cand.header["rates"]["sink"] = serde_json::json!(60.0);
    let report = compare(&golden, &cand, &Tolerance::default(), 10);
    assert!(
        matches!(report.first(), Some(Divergence::Header { field, .. }) if field == "rates"),
        "{report}"
    );
    assert!(report.divergences.iter().any(|d| matches!(
        d,
        Divergence::TickCount {
            golden: 300,
            candidate: 100
        }
    )));
}

fn first_out_frame<'a>(
    trace: &'a mut Trace,
    tick: usize,
    node: &str,
) -> &'a mut rasl_parity::FrameRow {
    trace.ticks[tick]
        .frames
        .iter_mut()
        .find(|f| f.node == node && f.io == "out")
        .expect("frame")
}

#[test]
fn a_candidate_frame_without_data_diverges() {
    let golden = twinkle();
    let mut cand = golden.clone();
    first_out_frame(&mut cand, 10, "bright").data = None;
    let report = compare(&golden, &cand, &Tolerance::default(), 10);
    match report.first() {
        Some(Divergence::FrameShape { tick: 10, what, .. }) => assert_eq!(what, "data"),
        other => panic!("expected a data divergence, got {other:?}"),
    }
}

#[test]
fn an_infinity_never_matches_a_finite_value() {
    use base64::Engine as _;
    let golden = twinkle();
    let mut cand = golden.clone();
    let frame = first_out_frame(&mut cand, 5, "bright");
    let rasl_parity::Array::F32(mut v) =
        rasl_parity::Array::decode("float32", frame.data.as_deref().unwrap()).unwrap()
    else {
        panic!("float32")
    };
    v[0] = f32::INFINITY;
    frame.data = Some(
        base64::engine::general_purpose::STANDARD
            .encode(v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>()),
    );
    let report = compare(&golden, &cand, &Tolerance::default(), 10);
    assert!(
        matches!(
            report.first(),
            Some(Divergence::Value {
                tick: 5,
                index: 0,
                ..
            })
        ),
        "{report}"
    );
}

#[test]
fn changed_metadata_diverges() {
    let golden = Trace::read_path(golden_dir().join("graphs/accent.jsonl.gz")).unwrap();
    let with_meta = golden.ticks.iter().position(|t| {
        t.frames
            .iter()
            .any(|f| f.metadata.as_object().is_some_and(|m| !m.is_empty()))
    });
    let tick = with_meta.expect("a frame with metadata");
    let mut cand = golden.clone();
    let frame = cand.ticks[tick]
        .frames
        .iter_mut()
        .find(|f| f.metadata.as_object().is_some_and(|m| !m.is_empty()))
        .unwrap();
    frame.metadata["parity-test"] = serde_json::json!(1);
    let report = compare(&golden, &cand, &Tolerance::default(), 10);
    match report.first() {
        Some(Divergence::FrameShape { what, .. }) => assert_eq!(what, "metadata"),
        other => panic!("expected a metadata divergence, got {other:?}"),
    }
}

#[test]
fn the_reader_rejects_ticks_out_of_order() {
    let header = r#"{"kind":"header","format":1,"ticks":2,"record_every":1}"#;
    let rows = [
        header,
        r#"{"kind":"tick","tick":1,"t":0.1,"sinks":[]}"#,
        r#"{"kind":"tick","tick":0,"t":0.0,"sinks":[]}"#,
    ];
    let text = rows.join("\n");
    assert!(Trace::read(std::io::BufReader::new(text.as_bytes())).is_err());
}

#[test]
fn an_infinity_never_matches_f32_max() {
    use base64::Engine as _;
    let encode = |v: &[f32]| {
        base64::engine::general_purpose::STANDARD
            .encode(v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>())
    };
    let mut golden = twinkle();
    let frame = first_out_frame(&mut golden, 5, "bright");
    let rasl_parity::Array::F32(mut v) =
        rasl_parity::Array::decode("float32", frame.data.as_deref().unwrap()).unwrap()
    else {
        panic!("float32")
    };
    v[0] = f32::MAX;
    frame.data = Some(encode(&v));
    let mut cand = golden.clone();
    v[0] = f32::INFINITY;
    first_out_frame(&mut cand, 5, "bright").data = Some(encode(&v));
    let report = compare(&golden, &cand, &Tolerance::default(), 10);
    assert!(
        matches!(
            report.first(),
            Some(Divergence::Value {
                tick: 5,
                index: 0,
                ..
            })
        ),
        "{report}"
    );
    // The other way round too: a golden infinity against f32::MAX.
    let report = compare(&cand, &golden, &Tolerance::default(), 10);
    assert!(
        matches!(
            report.first(),
            Some(Divergence::Value {
                tick: 5,
                index: 0,
                ..
            })
        ),
        "{report}"
    );
}
