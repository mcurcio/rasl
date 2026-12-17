//! Writing a candidate trace from the Rust runtime, in the format the Python tracer writes.
//!
//! Every stream's parity check goes through this one writer, so no stream writes its own
//! encoder. The run rules are in [`crate::rules`]; the order of calls is:
//!
//! 1. [`TraceWriter::new`] with the header;
//! 2. rows from starting the graph (tick -1);
//! 3. per tick, [`TraceWriter::begin_tick`] (it returns whether the tick is recorded; rows of
//!    an unrecorded tick are dropped), then its frames, packets and errors in order;
//! 4. [`TraceWriter::begin_shutdown`], then what stopping the graph produced.

use std::collections::BTreeMap;
use std::io::{self, Write};

use base64::Engine as _;
use serde_json::{json, Map, Value};

use crate::rules::RunRules;
use crate::trace::TRACE_FORMAT;

/// What a trace's header says about the run; the rest comes from the run rules.
#[derive(Debug, Clone, PartialEq)]
pub struct Header {
    /// The config as given to the tracer (a path relative to the repository root).
    pub config: String,
    /// Ticks run.
    pub ticks: i64,
    /// Every how many ticks a tick's rows are kept (1: every tick).
    pub record_every: i64,
    /// Rate in Hz of each rate driver, by node id.
    pub rates: BTreeMap<String, f64>,
    /// The plan's topological order.
    pub order: Vec<String>,
}

/// Array data for a frame row, in the dtype Python holds it in.
#[derive(Debug, Clone, Copy)]
pub enum Data<'a> {
    /// numpy `float32`.
    F32(&'a [f32]),
    /// numpy `float64`.
    F64(&'a [f64]),
    /// numpy `bool`.
    Bool(&'a [bool]),
    /// numpy `uint8`.
    U8(&'a [u8]),
    /// numpy `int64`.
    I64(&'a [i64]),
}

impl Data<'_> {
    fn encode(&self) -> (&'static str, String) {
        let b64 = |bytes: Vec<u8>| base64::engine::general_purpose::STANDARD.encode(bytes);
        match self {
            Data::F32(v) => (
                "float32",
                b64(v.iter().flat_map(|x| x.to_le_bytes()).collect()),
            ),
            Data::F64(v) => (
                "float64",
                b64(v.iter().flat_map(|x| x.to_le_bytes()).collect()),
            ),
            Data::Bool(v) => ("bool", b64(v.iter().map(|&x| x as u8).collect())),
            Data::U8(v) => ("uint8", b64(v.to_vec())),
            Data::I64(v) => (
                "int64",
                b64(v.iter().flat_map(|x| x.to_le_bytes()).collect()),
            ),
        }
    }
}

/// One frame for a `frame` row.
#[derive(Debug, Clone)]
pub struct Frame<'a> {
    /// The node id.
    pub node: &'a str,
    /// The port name.
    pub port: &'a str,
    /// `true` for an input port filled before the node's pull, `false` for an output
    /// that published.
    pub input: bool,
    /// The frame's topic.
    pub topic: &'a str,
    /// The frame's metadata (a JSON object; `Value::Null` for none is written as `{}`).
    pub metadata: Value,
    /// The Python payload class name (`MatrixPayload`, `RgbColorPayload`, ...).
    pub type_name: &'a str,
    /// The payload's domain.
    pub domain: &'a str,
    /// The payload's other attributes (`{"model": ..., "encoding": ...}`), `{}` for none.
    pub layout: Value,
    /// The array's shape and data, or `None` for a payload without one (a counter).
    pub data: Option<(&'a [usize], Data<'a>)>,
}

/// Writes trace rows as JSON Lines.
pub struct TraceWriter<W: Write> {
    out: W,
    tick: i64,
    t: f64,
    ticks: i64,
    record_every: i64,
    keep: bool,
}

impl<W: Write> TraceWriter<W> {
    /// Start a trace: write its header, with the run rules' fields.
    pub fn new(mut out: W, header: &Header, rules: &RunRules) -> io::Result<Self> {
        let cid: String = rules.sacn_cid.iter().map(|b| format!("{b:02x}")).collect();
        let row = json!({
            "kind": "header",
            "format": TRACE_FORMAT,
            "config": header.config,
            "ticks": header.ticks,
            "record_every": header.record_every,
            "t0": rules.t0,
            "rates": header.rates,
            "order": header.order,
            "cron_epoch": rules.cron_epoch,
            "sacn_cid": cid,
            "lifx_source": rules.lifx_source,
            "stimulus": rules.stimulus,
            "runtime": "rust",
        });
        writeln!(out, "{row}")?;
        Ok(TraceWriter {
            out,
            tick: -1,
            t: rules.t0,
            ticks: header.ticks,
            record_every: header.record_every.max(1),
            keep: true,
        })
    }

    /// A tick begins at `t` (seconds since `t0`) with `sinks` due. Returns whether its rows
    /// are recorded.
    pub fn begin_tick(&mut self, tick: i64, t: f64, sinks: &[&str]) -> io::Result<bool> {
        self.tick = tick;
        self.t = t;
        self.keep = tick % self.record_every == 0;
        if self.keep {
            self.write(json!({"kind": "tick", "tick": tick, "t": t, "sinks": sinks}))?;
        }
        Ok(self.keep)
    }

    /// The graph is being stopped: what follows is shutdown (`tick` = the tick count).
    pub fn begin_shutdown(&mut self) {
        self.tick = self.ticks;
        self.keep = true;
    }

    /// An output published, or an input was filled.
    pub fn frame(&mut self, f: &Frame<'_>) -> io::Result<()> {
        if !self.keep {
            return Ok(());
        }
        let mut row = self.base("frame");
        row.insert("node".into(), f.node.into());
        row.insert("port".into(), f.port.into());
        row.insert("io".into(), if f.input { "in" } else { "out" }.into());
        row.insert("topic".into(), f.topic.into());
        row.insert(
            "metadata".into(),
            if f.metadata.is_null() {
                json!({})
            } else {
                f.metadata.clone()
            },
        );
        row.insert("type".into(), f.type_name.into());
        row.insert("domain".into(), f.domain.into());
        row.insert(
            "layout".into(),
            if f.layout.is_null() {
                json!({})
            } else {
                f.layout.clone()
            },
        );
        match &f.data {
            Some((shape, data)) => {
                let (dtype, b64) = data.encode();
                row.insert("dtype".into(), dtype.into());
                row.insert("shape".into(), json!(shape));
                row.insert("data".into(), b64.into());
            }
            None => {
                for k in ["dtype", "shape", "data"] {
                    row.insert(k.into(), Value::Null);
                }
            }
        }
        self.write(Value::Object(row))
    }

    /// A device sent `bytes` over `proto` (`udp` or `tcp`) to `host:port`.
    pub fn packet(&mut self, proto: &str, dest: &str, bytes: &[u8]) -> io::Result<()> {
        if !self.keep {
            return Ok(());
        }
        let mut row = self.base("packet");
        row.insert("proto".into(), proto.into());
        row.insert("dest".into(), dest.into());
        row.insert(
            "data".into(),
            base64::engine::general_purpose::STANDARD
                .encode(bytes)
                .into(),
        );
        self.write(Value::Object(row))
    }

    /// A node's pull failed with `error`, written as Python writes it: `Type: message`.
    pub fn error(&mut self, node: &str, error: &str) -> io::Result<()> {
        if !self.keep {
            return Ok(());
        }
        let mut row = self.base("error");
        row.insert("node".into(), node.into());
        row.insert("error".into(), error.into());
        self.write(Value::Object(row))
    }

    /// Flush and hand back the output.
    pub fn finish(mut self) -> io::Result<W> {
        self.out.flush()?;
        Ok(self.out)
    }

    fn base(&self, kind: &str) -> Map<String, Value> {
        let mut row = Map::new();
        row.insert("kind".into(), kind.into());
        row.insert("tick".into(), self.tick.into());
        row.insert("t".into(), self.t.into());
        row
    }

    fn write(&mut self, row: Value) -> io::Result<()> {
        writeln!(self.out, "{row}")
    }
}
