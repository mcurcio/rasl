//! The writer re-encodes every golden so that it compares equal to itself, and the stimulus
//! matches the packets the Python tracer delivers.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use rasl_parity::{
    compare, Array, Data, Frame, Header, RunRules, SacnStimulus, Tolerance, Trace, TraceWriter,
};

fn parity_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../parity")
}

/// Write `golden` back out through the writer, as a Rust runtime would.
fn rewrite(golden: &Trace) -> Trace {
    let h = &golden.header;
    let header = Header {
        config: h["config"].as_str().unwrap().into(),
        ticks: h["ticks"].as_i64().unwrap(),
        record_every: h["record_every"].as_i64().unwrap(),
        rates: h["rates"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_f64().unwrap()))
            .collect(),
        order: h["order"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().into())
            .collect(),
    };
    let rules = RunRules::load();
    let mut w = TraceWriter::new(Vec::new(), &header, &rules).unwrap();
    let emit = |w: &mut TraceWriter<Vec<u8>>, block: &rasl_parity::TickRows| {
        for f in &block.frames {
            let decoded = f
                .dtype
                .as_ref()
                .map(|d| Array::decode(d, f.data.as_deref().unwrap()).unwrap());
            let (f32s, f64s, ints): (Vec<f32>, Vec<f64>, Vec<i64>);
            let bools: Vec<bool>;
            let u8s: Vec<u8>;
            let data = match (f.dtype.as_deref(), decoded) {
                (Some("float32"), Some(Array::F32(v))) => {
                    f32s = v;
                    Some(Data::F32(&f32s))
                }
                (Some("float64"), Some(Array::F64(v))) => {
                    f64s = v;
                    Some(Data::F64(&f64s))
                }
                (Some("bool"), Some(Array::Int(v))) => {
                    bools = v.iter().map(|&x| x != 0).collect();
                    Some(Data::Bool(&bools))
                }
                (Some("uint8"), Some(Array::Int(v))) => {
                    u8s = v.iter().map(|&x| x as u8).collect();
                    Some(Data::U8(&u8s))
                }
                (Some("int64"), Some(Array::Int(v))) => {
                    ints = v.iter().map(|&x| x as i64).collect();
                    Some(Data::I64(&ints))
                }
                (None, _) => None,
                (d, _) => panic!("dtype {d:?} in a golden"),
            };
            let shape = f.shape.clone().unwrap_or_default();
            w.frame(&Frame {
                node: &f.node,
                port: &f.port,
                input: f.io == "in",
                topic: f.topic.as_deref().unwrap_or(""),
                metadata: f.metadata.clone(),
                type_name: &f.type_name,
                domain: &f.domain,
                layout: f.layout.clone(),
                data: data.map(|d| (shape.as_slice(), d)),
            })
            .unwrap();
        }
        for p in &block.packets {
            w.packet(&p.proto, &p.dest, &p.bytes().unwrap()).unwrap();
        }
        for (node, error) in &block.errors {
            w.error(node, error).unwrap();
        }
    };
    emit(&mut w, &golden.startup);
    for t in &golden.ticks {
        let sinks: Vec<&str> = t.sinks.iter().map(String::as_str).collect();
        assert!(w.begin_tick(t.tick, t.t, &sinks).unwrap());
        emit(&mut w, t);
    }
    w.begin_shutdown();
    emit(&mut w, &golden.shutdown);
    Trace::read(std::io::BufReader::new(w.finish().unwrap().as_slice())).unwrap()
}

#[test]
fn the_writer_re_encodes_goldens_exactly() {
    for name in [
        "graphs/errors",
        "graphs/accent",
        "graphs/ddp",
        "graphs/cron",
        "long/virtual",
    ] {
        let golden =
            Trace::read_path(parity_dir().join(format!("golden/{name}.jsonl.gz"))).unwrap();
        let again = rewrite(&golden);
        let report = compare(
            &golden,
            &again,
            &Tolerance {
                f32_ulps: 0,
                f32_abs: 0.0,
                f64_tol: 0.0,
            },
            5,
        );
        assert!(report.passed(), "{name}: {report}");
        assert_eq!(report.max_f32_ulps, 0, "{name}");
    }
}

#[test]
fn the_stimulus_matches_python() {
    let fixture: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(parity_dir().join("fixtures/stimulus.json")).unwrap(),
    )
    .unwrap();
    let universes: Vec<u16> = fixture["universes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u.as_u64().unwrap() as u16)
        .collect();
    let mut stimulus = SacnStimulus::new(&RunRules::load());
    for (tick, expected) in fixture["ticks"].as_array().unwrap().iter().enumerate() {
        let got = stimulus.packets(&universes, tick as i64);
        let expected = expected.as_array().unwrap();
        assert_eq!(got.len(), expected.len(), "tick {tick}");
        for (g, e) in got.iter().zip(expected) {
            let cid: String = g.cid.iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(cid, e["cid"].as_str().unwrap(), "tick {tick}");
            assert_eq!(g.source_name, e["source_name"].as_str().unwrap());
            assert_eq!(g.universe as u64, e["universe"].as_u64().unwrap());
            assert_eq!(
                g.sequence as u64,
                e["sequence"].as_u64().unwrap(),
                "tick {tick}"
            );
            assert_eq!(g.priority as u64, e["priority"].as_u64().unwrap());
            assert_eq!(g.terminated, e["terminated"].as_bool().unwrap());
            let slots = base64::engine::general_purpose::STANDARD
                .decode(e["slots"].as_str().unwrap())
                .unwrap();
            assert_eq!(g.slots, slots, "tick {tick}");
        }
    }
}

/// A golden re-recorded by the engine (`rasl-parity trace`, `"runtime": "rust"`) has no numpy
/// header and is still a golden; one from Python must say it used numpy's baseline kernels.
#[test]
fn a_re_recorded_golden_needs_no_numpy_kernels() {
    let header = Header {
        config: "parity/graphs/none.conf".into(),
        ticks: 0,
        record_every: 1,
        rates: Default::default(),
        order: Vec::new(),
    };
    let w = TraceWriter::new(Vec::new(), &header, &RunRules::load()).unwrap();
    let bytes = w.finish().unwrap();
    let rust = Trace::read(&bytes[..]).unwrap();
    assert_eq!(rust.header["runtime"], "rust");
    assert!(compare(&rust, &rust, &Tolerance::default(), 5).passed());

    let mut python = rust.clone();
    python.header.as_object_mut().unwrap().remove("runtime");
    assert!(!compare(&python, &rust, &Tolerance::default(), 5).passed());
}
