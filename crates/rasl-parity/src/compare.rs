//! Comparing a candidate trace (the Rust port's) with a golden one (Python's).
//!
//! What must match (shared contract 3, as amended by S0):
//!
//! - the header: format, config, plan order, rates, tick count, `t0`, `record_every` and the
//!   stimulus (numbers by value); the golden must be made on numpy's baseline kernels;
//! - the ticks: same count, same `t` (within `f64_tol`), same sinks due;
//! - per tick, every output that published and every input that was filled: same topic,
//!   metadata, type, domain, layout, dtype and shape, and data on both sides or neither;
//!   `float32` data within `f32_ulps` ULP or `f32_abs` absolute, whichever is looser;
//!   `float64` data within `f64_tol` absolute; integers and bools exactly;
//! - per tick, every destination's packets: the same bytes in the same order;
//! - per tick, the same nodes failing with the same error text.
//!
//! Frames are matched by `(node, io, port)` within a tick, not by position, so two nodes
//! that do not depend on each other may run in either order. A non-finite value matches
//! only its own kind: NaN any NaN, an infinity the same infinity.

use std::collections::BTreeMap;
use std::fmt;

use serde_json::Value;

use crate::trace::{Array, FrameRow, PacketRow, TickRows, Trace};

/// How close floats must be.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tolerance {
    /// `float32` values may differ by this many units in the last place...
    pub f32_ulps: u32,
    /// ...or by this much absolutely, whichever is looser.
    pub f32_abs: f32,
    /// `float64` values (and tick times) may differ by this much, absolutely.
    pub f64_tol: f64,
}

impl Default for Tolerance {
    fn default() -> Self {
        Tolerance {
            f32_ulps: 4,
            f32_abs: 1e-6,
            f64_tol: 1e-12,
        }
    }
}

impl Tolerance {
    /// Whether two float32 values are close enough.
    pub fn f32_close(&self, a: f32, b: f32) -> bool {
        if !a.is_finite() || !b.is_finite() {
            return nonfinite_match(a.is_nan(), b.is_nan(), a == b);
        }
        if a == b {
            return true;
        }
        (a - b).abs() <= self.f32_abs || ulp_distance(a, b) <= self.f32_ulps as u64
    }

    /// Whether two float64 values are close enough.
    pub fn f64_close(&self, a: f64, b: f64) -> bool {
        if !a.is_finite() || !b.is_finite() {
            return nonfinite_match(a.is_nan(), b.is_nan(), a == b);
        }
        (a - b).abs() <= self.f64_tol
    }
}

/// A non-finite value matches only its own kind: NaN any NaN (payloads never carry NaN
/// payload bits that mean something), an infinity the same infinity. Never a finite value.
fn nonfinite_match(a_nan: bool, b_nan: bool, equal: bool) -> bool {
    if a_nan || b_nan {
        a_nan && b_nan
    } else {
        equal
    }
}

/// Whether two JSON values are equal, numbers compared by value (`1` equals `1.0`).
pub fn json_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_i64(), y.as_i64()) {
            (Some(i), Some(j)) => i == j,
            _ => x.as_f64() == y.as_f64(),
        },
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| json_eq(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| json_eq(v, w)))
        }
        _ => a == b,
    }
}

/// Units in the last place between two finite float32 values (any sign).
pub fn ulp_distance(a: f32, b: f32) -> u64 {
    fn ordered(x: f32) -> i64 {
        let bits = x.to_bits() as i32;
        (if bits < 0 { i32::MIN - bits } else { bits }) as i64
    }
    (ordered(a) - ordered(b)).unsigned_abs()
}

/// Where and how a candidate differs from the golden trace.
#[derive(Debug, Clone, PartialEq)]
pub enum Divergence {
    /// The headers disagree on something both must share (rates, tick count).
    Header {
        /// The header field.
        field: String,
        /// The golden trace's value.
        golden: String,
        /// The candidate trace's value.
        candidate: String,
    },
    /// One trace has fewer ticks.
    TickCount {
        /// Ticks in the golden trace.
        golden: usize,
        /// Ticks in the candidate trace.
        candidate: usize,
    },
    /// A tick's time or due sinks differ.
    Tick {
        /// The tick number (0 for the first tick).
        tick: i64,
        /// What differs.
        what: String,
        /// The golden trace's value.
        golden: String,
        /// The candidate trace's value.
        candidate: String,
    },
    /// An output published in one trace and not the other.
    MissingFrame {
        /// The tick number (0 for the first tick).
        tick: i64,
        /// The node id.
        node: String,
        /// The output port.
        port: String,
        /// True when only the golden trace has it.
        in_golden: bool,
    },
    /// A frame's type, domain, layout, dtype or shape differ.
    FrameShape {
        /// The tick number (0 for the first tick).
        tick: i64,
        /// The node id.
        node: String,
        /// The output port.
        port: String,
        /// What differs.
        what: String,
        /// The golden trace's value.
        golden: String,
        /// The candidate trace's value.
        candidate: String,
    },
    /// A frame's values differ at `index` (flat) / `at` (per axis).
    Value {
        /// The tick number (0 for the first tick).
        tick: i64,
        /// The node id.
        node: String,
        /// The output port.
        port: String,
        /// Flat index into the frame data (C order).
        index: usize,
        /// Index along each axis of `shape`.
        at: Vec<usize>,
        /// The golden trace's value.
        golden: String,
        /// The candidate trace's value.
        candidate: String,
        /// How many of the frame's values are out of tolerance.
        count: usize,
    },
    /// A destination's packets differ.
    Packet {
        /// The tick number (0 for the first tick).
        tick: i64,
        /// `proto host:port`.
        dest: String,
        /// The packet's position among this destination's packets in the tick.
        number: usize,
        /// What differs.
        what: String,
    },
    /// Failed pulls differ.
    Error {
        /// The tick number (0 for the first tick).
        tick: i64,
        /// The node id.
        node: String,
        /// The golden trace's value.
        golden: Option<String>,
        /// The candidate trace's value.
        candidate: Option<String>,
    },
}

impl fmt::Display for Divergence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Divergence::Header { field, golden, candidate } => {
                write!(f, "header {field}: golden {golden}, candidate {candidate}")
            }
            Divergence::TickCount { golden, candidate } => {
                write!(f, "golden has {golden} ticks, candidate {candidate}")
            }
            Divergence::Tick { tick, what, golden, candidate } => {
                write!(f, "tick {tick}: {what}: golden {golden}, candidate {candidate}")
            }
            Divergence::MissingFrame { tick, node, port, in_golden } => {
                let (has, lacks) = if *in_golden { ("golden", "candidate") } else { ("candidate", "golden") };
                write!(f, "tick {tick}: {node}.{port} published in {has}, not in {lacks}")
            }
            Divergence::FrameShape { tick, node, port, what, golden, candidate } => {
                write!(f, "tick {tick}: {node}.{port}: {what}: golden {golden}, candidate {candidate}")
            }
            Divergence::Value { tick, node, port, index, at, golden, candidate, count } => write!(
                f,
                "tick {tick}: {node}.{port}[{}] (flat {index}): golden {golden}, candidate {candidate} \
                 ({count} value{} out of tolerance in this frame)",
                at.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(", "),
                if *count == 1 { "" } else { "s" },
            ),
            Divergence::Packet { tick, dest, number, what } => {
                write!(f, "tick {tick}: packet {number} to {dest}: {what}")
            }
            Divergence::Error { tick, node, golden, candidate } => write!(
                f,
                "tick {tick}: {node} failed: golden {}, candidate {}",
                golden.as_deref().unwrap_or("(no error)"),
                candidate.as_deref().unwrap_or("(no error)"),
            ),
        }
    }
}

/// The result of a comparison.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    /// Divergences in trace order, up to the limit asked for.
    pub divergences: Vec<Divergence>,
    /// Whether more divergences were found than kept.
    pub truncated: bool,
    /// Ticks compared.
    pub ticks: usize,
    /// Frames compared.
    pub frames: usize,
    /// Values compared.
    pub values: usize,
    /// Packets compared.
    pub packets: usize,
    /// The largest float32 ULP distance seen among values within tolerance or not.
    pub max_f32_ulps: u64,
    /// The largest float64 absolute difference seen.
    pub max_f64_abs: f64,
}

impl Report {
    /// Whether the candidate matches.
    pub fn passed(&self) -> bool {
        self.divergences.is_empty()
    }

    /// The first divergence, if any.
    pub fn first(&self) -> Option<&Divergence> {
        self.divergences.first()
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.passed() {
            write!(f, "MATCH: ")?;
        } else {
            writeln!(f, "DIVERGED at {}", self.divergences[0])?;
            for d in &self.divergences[1..] {
                writeln!(f, "  then {d}")?;
            }
            if self.truncated {
                writeln!(f, "  ... and more")?;
            }
        }
        write!(
            f,
            "{} ticks, {} frames, {} values, {} packets compared; max float32 ULP {}, max float64 diff {:e}",
            self.ticks, self.frames, self.values, self.packets, self.max_f32_ulps, self.max_f64_abs
        )
    }
}

struct Ctx<'a> {
    tol: &'a Tolerance,
    report: Report,
    limit: usize,
}

impl Ctx<'_> {
    fn push(&mut self, d: Divergence) {
        if self.report.divergences.len() < self.limit {
            self.report.divergences.push(d);
        } else {
            self.report.truncated = true;
        }
    }

    fn full(&self) -> bool {
        self.report.truncated
    }
}

/// Compare `candidate` with `golden`, keeping up to `limit` divergences (at least one).
pub fn compare(golden: &Trace, candidate: &Trace, tol: &Tolerance, limit: usize) -> Report {
    let mut cx = Ctx {
        tol,
        report: Report::default(),
        limit: limit.max(1),
    };

    // A golden Python made on dispatched numpy kernels depends on the CPU it was made on; one
    // the engine re-recorded (`"runtime": "rust"`) used no numpy
    let rerecorded = golden.header.get("runtime").and_then(Value::as_str) == Some("rust");
    let kernels = golden.header.get("numpy_kernels").and_then(Value::as_str);
    if !rerecorded && kernels != Some("baseline") {
        cx.push(Divergence::Header {
            field: "numpy_kernels".into(),
            golden: show(golden.header.get("numpy_kernels")),
            candidate: "(the golden must be made on numpy's baseline kernels)".into(),
        });
    }
    for field in [
        "format",
        "config",
        "order",
        "rates",
        "ticks",
        "t0",
        "record_every",
        "stimulus",
    ] {
        let (g, c) = (golden.header.get(field), candidate.header.get(field));
        let same = match (g, c) {
            (Some(a), Some(b)) => json_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            cx.push(Divergence::Header {
                field: field.into(),
                golden: show(g),
                candidate: show(c),
            });
        }
    }
    if golden.ticks.len() != candidate.ticks.len() {
        cx.push(Divergence::TickCount {
            golden: golden.ticks.len(),
            candidate: candidate.ticks.len(),
        });
    }
    compare_tick(&mut cx, &golden.startup, &candidate.startup);
    for (g, c) in golden.ticks.iter().zip(&candidate.ticks) {
        if cx.full() {
            break;
        }
        cx.report.ticks += 1;
        compare_tick(&mut cx, g, c);
    }
    if !cx.full() {
        compare_tick(&mut cx, &golden.shutdown, &candidate.shutdown);
    }
    cx.report
}

fn show(v: Option<&Value>) -> String {
    v.map_or_else(|| "(missing)".into(), Value::to_string)
}

fn compare_tick(cx: &mut Ctx<'_>, g: &TickRows, c: &TickRows) {
    let tick = g.tick;
    if g.tick != c.tick {
        cx.push(Divergence::Tick {
            tick,
            what: "number".into(),
            golden: g.tick.to_string(),
            candidate: c.tick.to_string(),
        });
    }
    if !cx.tol.f64_close(g.t, c.t) {
        cx.push(Divergence::Tick {
            tick,
            what: "t".into(),
            golden: g.t.to_string(),
            candidate: c.t.to_string(),
        });
    }
    if g.sinks != c.sinks {
        cx.push(Divergence::Tick {
            tick,
            what: "sinks due".into(),
            golden: format!("{:?}", g.sinks),
            candidate: format!("{:?}", c.sinks),
        });
    }

    // Errors: the same nodes fail, with the same text
    let ge: BTreeMap<&str, &str> = g
        .errors
        .iter()
        .map(|(n, e)| (n.as_str(), e.as_str()))
        .collect();
    let ce: BTreeMap<&str, &str> = c
        .errors
        .iter()
        .map(|(n, e)| (n.as_str(), e.as_str()))
        .collect();
    for node in ge
        .keys()
        .chain(ce.keys())
        .collect::<std::collections::BTreeSet<_>>()
    {
        let (a, b) = (ge.get(node), ce.get(node));
        if a != b {
            cx.push(Divergence::Error {
                tick,
                node: node.to_string(),
                golden: a.map(|s| s.to_string()),
                candidate: b.map(|s| s.to_string()),
            });
        }
    }

    // Frames, by (node, port), in the golden trace's order
    let mut cand: BTreeMap<(&str, &str, &str), Vec<&FrameRow>> = BTreeMap::new();
    for f in &c.frames {
        cand.entry(f.key()).or_default().push(f);
    }
    for gf in &g.frames {
        let key = gf.key();
        match cand.get_mut(&key).and_then(|v| {
            if v.is_empty() {
                None
            } else {
                Some(v.remove(0))
            }
        }) {
            Some(cf) => compare_frame(cx, tick, gf, cf),
            None => cx.push(Divergence::MissingFrame {
                tick,
                node: gf.node.clone(),
                port: gf.port_label(),
                in_golden: true,
            }),
        }
    }
    // Whatever is left in `cand` published only in the candidate; each key once, in its order
    for cf in &c.frames {
        let key = cf.key();
        if let Some(left) = cand.get_mut(&key).filter(|v| !v.is_empty()) {
            left.clear();
            cx.push(Divergence::MissingFrame {
                tick,
                node: cf.node.clone(),
                port: cf.port_label(),
                in_golden: false,
            });
        }
    }

    // Packets, per destination, in order
    let by_dest = |ps: &'_ [PacketRow]| {
        let mut m: BTreeMap<String, Vec<PacketRow>> = BTreeMap::new();
        for p in ps {
            m.entry(format!("{} {}", p.proto, p.dest))
                .or_default()
                .push(p.clone());
        }
        m
    };
    let (gp, cp) = (by_dest(&g.packets), by_dest(&c.packets));
    for dest in gp
        .keys()
        .chain(cp.keys())
        .collect::<std::collections::BTreeSet<_>>()
    {
        let empty = Vec::new();
        let (a, b) = (
            gp.get(dest).unwrap_or(&empty),
            cp.get(dest).unwrap_or(&empty),
        );
        cx.report.packets += a.len().min(b.len());
        if a.len() != b.len() {
            cx.push(Divergence::Packet {
                tick,
                dest: dest.clone(),
                number: a.len().min(b.len()),
                what: format!("golden sent {} packets, candidate {}", a.len(), b.len()),
            });
        }
        for (i, (pa, pb)) in a.iter().zip(b).enumerate() {
            let (ba, bb) = (
                pa.bytes().unwrap_or_default(),
                pb.bytes().unwrap_or_default(),
            );
            if ba != bb {
                let what = match ba.iter().zip(&bb).position(|(x, y)| x != y) {
                    Some(at) => format!(
                        "byte {at}: golden 0x{:02x}, candidate 0x{:02x}",
                        ba[at], bb[at]
                    ),
                    None => format!("golden {} bytes, candidate {} bytes", ba.len(), bb.len()),
                };
                cx.push(Divergence::Packet {
                    tick,
                    dest: dest.clone(),
                    number: i,
                    what,
                });
            }
        }
    }
}

fn compare_frame(cx: &mut Ctx<'_>, tick: i64, g: &FrameRow, c: &FrameRow) {
    cx.report.frames += 1;
    let shape_div = |what: &str, a: String, b: String| Divergence::FrameShape {
        tick,
        node: g.node.clone(),
        port: g.port_label(),
        what: what.into(),
        golden: a,
        candidate: b,
    };
    if g.type_name != c.type_name {
        return cx.push(shape_div("type", g.type_name.clone(), c.type_name.clone()));
    }
    if g.domain != c.domain {
        return cx.push(shape_div("domain", g.domain.clone(), c.domain.clone()));
    }
    if g.topic != c.topic {
        return cx.push(shape_div(
            "topic",
            format!("{:?}", g.topic),
            format!("{:?}", c.topic),
        ));
    }
    if !json_eq(&g.metadata, &c.metadata) {
        return cx.push(shape_div(
            "metadata",
            g.metadata.to_string(),
            c.metadata.to_string(),
        ));
    }
    if !json_eq(&g.layout, &c.layout) {
        return cx.push(shape_div(
            "layout",
            g.layout.to_string(),
            c.layout.to_string(),
        ));
    }
    if g.dtype != c.dtype {
        return cx.push(shape_div(
            "dtype",
            format!("{:?}", g.dtype),
            format!("{:?}", c.dtype),
        ));
    }
    if g.shape != c.shape {
        return cx.push(shape_div(
            "shape",
            format!("{:?}", g.shape),
            format!("{:?}", c.shape),
        ));
    }
    let (dtype, gd, cd) = match (&g.dtype, &g.data, &c.data) {
        (Some(dtype), Some(gd), Some(cd)) => (dtype, gd, cd),
        (_, None, None) => return,
        (_, gd, cd) => {
            return cx.push(shape_div(
                "data",
                if gd.is_some() { "an array" } else { "none" }.into(),
                if cd.is_some() { "an array" } else { "none" }.into(),
            ))
        }
    };
    let decode = |d: &str| Array::decode(dtype, d);
    let (ga, ca) = match (decode(gd), decode(cd)) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) => return cx.push(shape_div("golden data", e, String::new())),
        (_, Err(e)) => return cx.push(shape_div("candidate data", String::new(), e)),
    };
    if ga.len() != ca.len() {
        return cx.push(shape_div(
            "value count",
            ga.len().to_string(),
            ca.len().to_string(),
        ));
    }
    cx.report.values += ga.len();

    let mut first: Option<(usize, String, String)> = None;
    let mut count = 0usize;
    let mut note = |i: usize, a: String, b: String| {
        count += 1;
        if first.is_none() {
            first = Some((i, a, b));
        }
    };
    match (&ga, &ca) {
        (Array::F32(a), Array::F32(b)) => {
            for (i, (&x, &y)) in a.iter().zip(b).enumerate() {
                if x.is_finite() && y.is_finite() {
                    cx.report.max_f32_ulps = cx.report.max_f32_ulps.max(ulp_distance(x, y));
                }
                if !cx.tol.f32_close(x, y) {
                    note(
                        i,
                        format!("{x:e} (0x{:08x})", x.to_bits()),
                        format!("{y:e} (0x{:08x})", y.to_bits()),
                    );
                }
            }
        }
        (Array::F64(a), Array::F64(b)) => {
            for (i, (&x, &y)) in a.iter().zip(b).enumerate() {
                if x.is_finite() && y.is_finite() {
                    cx.report.max_f64_abs = cx.report.max_f64_abs.max((x - y).abs());
                }
                if !cx.tol.f64_close(x, y) {
                    note(i, format!("{x:e}"), format!("{y:e}"));
                }
            }
        }
        (Array::Int(a), Array::Int(b)) => {
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                if x != y {
                    note(i, x.to_string(), y.to_string());
                }
            }
        }
        _ => unreachable!("both decoded with the same dtype"),
    }
    if let Some((index, golden, candidate)) = first {
        let at = unravel(index, g.shape.as_deref().unwrap_or(&[]));
        cx.push(Divergence::Value {
            tick,
            node: g.node.clone(),
            port: g.port_label(),
            index,
            at,
            golden,
            candidate,
            count,
        });
    }
}

/// The per-axis index of flat `index` in a C-ordered array of `shape`.
pub fn unravel(mut index: usize, shape: &[usize]) -> Vec<usize> {
    let mut at = vec![0; shape.len()];
    for (axis, &n) in shape.iter().enumerate().rev() {
        if n > 0 {
            at[axis] = index % n;
            index /= n;
        }
    }
    at
}
