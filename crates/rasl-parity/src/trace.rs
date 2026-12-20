//! Reading golden traces: the JSON Lines files in `parity/golden/` (format in `parity/README.md`).
//!
//! A trace is a header row, then per tick a `tick` row followed by the `frame`, `packet` and
//! `error` rows that tick produced, in the order they happened. Rows after the last tick
//! (`tick == ticks`) are what stopping the graph produced. Files ending in `.gz` are read
//! through gzip.

use std::fmt;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use base64::Engine as _;
use serde::Deserialize;
use serde_json::Value;

/// The trace format this crate reads (the header's `format`).
pub const TRACE_FORMAT: u64 = 1;

/// Why a trace could not be read.
#[derive(Debug)]
pub enum TraceError {
    /// The file could not be opened or read.
    Io(std::io::Error),
    /// A line is not a row this crate knows; `line` counts from 1.
    Row {
        /// The line number, from 1.
        line: usize,
        /// Why the row could not be read.
        message: String,
    },
    /// The header is missing or names another format.
    Header(String),
}

impl fmt::Display for TraceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TraceError::Io(e) => write!(f, "cannot read trace: {e}"),
            TraceError::Row { line, message } => write!(f, "line {line}: {message}"),
            TraceError::Header(m) => write!(f, "bad trace header: {m}"),
        }
    }
}

impl std::error::Error for TraceError {}

impl From<std::io::Error> for TraceError {
    fn from(e: std::io::Error) -> Self {
        TraceError::Io(e)
    }
}

/// One row of a trace, as written.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Row {
    /// The first row: what was traced and how (rates, plan order, fixed ids, stimulus).
    Header(Value),
    /// A tick began; `sinks` are the rate drivers due at it.
    Tick {
        /// The tick number (0 for the first tick).
        tick: i64,
        /// Seconds since `t0`.
        t: f64,
        /// The rate drivers due at this tick.
        sinks: Vec<String>,
    },
    /// An output published a frame.
    Frame(Box<FrameRow>),
    /// A device sent bytes.
    Packet(PacketRow),
    /// A node's pull failed.
    Error {
        /// The tick number (0 for the first tick).
        tick: i64,
        /// Seconds since `t0`.
        t: f64,
        /// The node id.
        node: String,
        /// The error, as `Type: message` in Python's text.
        error: String,
    },
}

/// A `frame` row: one frame an output published.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct FrameRow {
    /// The tick number (0 for the first tick).
    pub tick: i64,
    /// Seconds since `t0`.
    pub t: f64,
    /// The node id.
    pub node: String,
    /// The port.
    pub port: String,
    /// `out`: an output published this frame. `in`: an input port was filled with it (what
    /// the node read, after slices, repeats and coercion).
    #[serde(default = "out")]
    pub io: String,
    /// The frame's topic.
    #[serde(default)]
    pub topic: Option<String>,
    /// The frame's metadata (JSON object), or null.
    #[serde(default)]
    pub metadata: Value,
    /// The payload's class name in Python (`MatrixPayload`, `RgbColorPayload`, ...).
    #[serde(rename = "type")]
    pub type_name: String,
    /// The payload's domain (`matrix`, `color`, `counter`, ...).
    pub domain: String,
    /// The payload's attributes other than its array (color model, counter value, ...).
    pub layout: Value,
    /// numpy dtype name of `data` (`float32`, `float64`, `int64`, `uint8`, `bool`, ...).
    pub dtype: Option<String>,
    /// The array's shape.
    pub shape: Option<Vec<usize>>,
    /// Base64 of the array's little-endian bytes.
    pub data: Option<String>,
}

fn out() -> String {
    "out".into()
}

impl FrameRow {
    /// What identifies the frame within a tick: `(node, io, port)`.
    pub fn key(&self) -> (&str, &str, &str) {
        (self.node.as_str(), self.io.as_str(), self.port.as_str())
    }

    /// The port as reports show it: `out` for an output, `in:dmx` for an input.
    pub fn port_label(&self) -> String {
        if self.io == "in" {
            format!("in:{}", self.port)
        } else {
            self.port.clone()
        }
    }
}

/// A `packet` row: bytes a device sent.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PacketRow {
    /// The tick number (0 for the first tick).
    pub tick: i64,
    /// Seconds since `t0`.
    pub t: f64,
    /// `udp` or `tcp`.
    pub proto: String,
    /// `host:port`.
    pub dest: String,
    /// Base64 of the bytes.
    pub data: String,
}

impl PacketRow {
    /// The packet's bytes.
    pub fn bytes(&self) -> Result<Vec<u8>, base64::DecodeError> {
        base64::engine::general_purpose::STANDARD.decode(&self.data)
    }
}

/// What one tick produced.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TickRows {
    /// The tick number (0 for the first tick).
    pub tick: i64,
    /// Seconds since `t0`.
    pub t: f64,
    /// The rate drivers due at this tick.
    pub sinks: Vec<String>,
    /// Frames published, in order.
    pub frames: Vec<FrameRow>,
    /// Packets sent, in order.
    pub packets: Vec<PacketRow>,
    /// Failed pulls: `(node, error text)`.
    pub errors: Vec<(String, String)>,
}

/// A whole trace.
#[derive(Debug, Clone, PartialEq)]
pub struct Trace {
    /// The header row.
    pub header: Value,
    /// One entry per tick.
    pub ticks: Vec<TickRows>,
    /// What starting the graph produced, before the first tick (`tick` -1).
    pub startup: TickRows,
    /// What came after the last tick: stopping the graph (an sACN stream's termination).
    pub shutdown: TickRows,
}

impl Trace {
    /// Read a trace file (`.jsonl`, or `.jsonl.gz`).
    pub fn read_path(path: impl AsRef<Path>) -> Result<Trace, TraceError> {
        let path = path.as_ref();
        let file = File::open(path)?;
        if path.extension().is_some_and(|e| e == "gz") {
            Trace::read(BufReader::new(flate2::read::GzDecoder::new(file)))
        } else {
            Trace::read(BufReader::new(file))
        }
    }

    /// Read a trace from JSON Lines.
    ///
    /// Every row's `tick` and `t` must be those of the block it falls in: `-1` before the
    /// first `tick` row (starting the graph), the last `tick` row's after it, and the
    /// header's tick count for what stopping the graph produced, after the last tick.
    pub fn read(reader: impl BufRead) -> Result<Trace, TraceError> {
        let mut header: Option<Value> = None;
        let mut ticks: Vec<TickRows> = Vec::new();
        let mut startup = TickRows {
            tick: -1,
            ..TickRows::default()
        };
        let mut shutdown: Option<TickRows> = None;
        for (i, line) in reader.lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let bad = |message: String| TraceError::Row {
                line: i + 1,
                message,
            };
            let row: Row = serde_json::from_str(&line).map_err(|e| bad(e.to_string()))?;
            if let Row::Header(h) = row {
                let format = h.get("format").and_then(Value::as_u64);
                if format != Some(TRACE_FORMAT) {
                    return Err(TraceError::Header(format!(
                        "format {format:?}, this reader takes {TRACE_FORMAT}"
                    )));
                }
                header = Some(h);
                continue;
            }
            let Some(h) = &header else {
                return Err(bad("a row before the header".into()));
            };
            let total = h.get("ticks").and_then(Value::as_i64).unwrap_or(-1);
            if let Row::Tick { tick, t, sinks } = row {
                if shutdown.is_some() {
                    return Err(bad(format!("tick {tick} after shutdown rows")));
                }
                if ticks.last().is_some_and(|last| tick <= last.tick) || tick < 0 || tick >= total {
                    return Err(bad(format!("tick {tick} out of order or out of range")));
                }
                ticks.push(TickRows {
                    tick,
                    t,
                    sinks,
                    ..TickRows::default()
                });
                continue;
            }
            let (tick, t) = row.tick_t().expect("every other row has a tick");
            let block = if tick == total && !ticks.is_empty() {
                shutdown.get_or_insert_with(|| TickRows {
                    tick: total,
                    ..TickRows::default()
                })
            } else if ticks.is_empty() {
                &mut startup
            } else {
                ticks.last_mut().expect("not empty")
            };
            if tick != block.tick {
                return Err(bad(format!(
                    "a row of tick {tick} in the block of tick {}",
                    block.tick
                )));
            }
            if block.tick >= 0 && block.tick < total && t != block.t {
                return Err(bad(format!(
                    "t {t} in the block of tick {} at t {}",
                    block.tick, block.t
                )));
            }
            match row {
                Row::Frame(f) => block.frames.push(*f),
                Row::Packet(p) => block.packets.push(p),
                Row::Error { node, error, .. } => block.errors.push((node, error)),
                Row::Header(_) | Row::Tick { .. } => unreachable!("handled above"),
            }
        }
        let header = header.ok_or_else(|| TraceError::Header("no header row".into()))?;
        let shutdown = shutdown.unwrap_or(TickRows {
            tick: ticks.len() as i64,
            ..TickRows::default()
        });
        Ok(Trace {
            header,
            startup,
            ticks,
            shutdown,
        })
    }
}

impl Row {
    /// The `tick` and `t` of a frame, packet or error row.
    fn tick_t(&self) -> Option<(i64, f64)> {
        match self {
            Row::Frame(f) => Some((f.tick, f.t)),
            Row::Packet(p) => Some((p.tick, p.t)),
            Row::Error { tick, t, .. } => Some((*tick, *t)),
            Row::Header(_) | Row::Tick { .. } => None,
        }
    }
}

/// A decoded array: its values as the dtype says, flat, in C order.
#[derive(Debug, Clone, PartialEq)]
pub enum Array {
    /// `float32` values.
    F32(Vec<f32>),
    /// `float64` values.
    F64(Vec<f64>),
    /// Every integer and bool dtype, widened (exact comparison).
    Int(Vec<i128>),
}

impl Array {
    /// Decode base64 little-endian `data` of numpy dtype `dtype`.
    pub fn decode(dtype: &str, data: &str) -> Result<Array, String> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|e| format!("bad base64: {e}"))?;
        fn chunks<const N: usize>(b: &[u8], dtype: &str) -> Result<Vec<[u8; N]>, String> {
            #[allow(clippy::manual_is_multiple_of)]
            // is_multiple_of needs Rust 1.87; the workspace allows 1.85
            if b.len() % N != 0 {
                return Err(format!(
                    "{} bytes is not a whole number of {dtype}",
                    b.len()
                ));
            }
            Ok(b.chunks_exact(N)
                .map(|c| c.try_into().expect("chunk size"))
                .collect())
        }
        Ok(match dtype {
            "float32" => Array::F32(
                chunks::<4>(&bytes, dtype)?
                    .into_iter()
                    .map(f32::from_le_bytes)
                    .collect(),
            ),
            "float64" => Array::F64(
                chunks::<8>(&bytes, dtype)?
                    .into_iter()
                    .map(f64::from_le_bytes)
                    .collect(),
            ),
            "bool" | "uint8" => Array::Int(bytes.iter().map(|&b| b as i128).collect()),
            "int8" => Array::Int(bytes.iter().map(|&b| b as i8 as i128).collect()),
            "int16" => Array::Int(
                chunks::<2>(&bytes, dtype)?
                    .into_iter()
                    .map(|c| i16::from_le_bytes(c) as i128)
                    .collect(),
            ),
            "uint16" => Array::Int(
                chunks::<2>(&bytes, dtype)?
                    .into_iter()
                    .map(|c| u16::from_le_bytes(c) as i128)
                    .collect(),
            ),
            "int32" => Array::Int(
                chunks::<4>(&bytes, dtype)?
                    .into_iter()
                    .map(|c| i32::from_le_bytes(c) as i128)
                    .collect(),
            ),
            "uint32" => Array::Int(
                chunks::<4>(&bytes, dtype)?
                    .into_iter()
                    .map(|c| u32::from_le_bytes(c) as i128)
                    .collect(),
            ),
            "int64" => Array::Int(
                chunks::<8>(&bytes, dtype)?
                    .into_iter()
                    .map(|c| i64::from_le_bytes(c) as i128)
                    .collect(),
            ),
            "uint64" => Array::Int(
                chunks::<8>(&bytes, dtype)?
                    .into_iter()
                    .map(|c| u64::from_le_bytes(c) as i128)
                    .collect(),
            ),
            other => return Err(format!("dtype {other} is not one a trace holds")),
        })
    }

    /// How many values.
    pub fn len(&self) -> usize {
        match self {
            Array::F32(v) => v.len(),
            Array::F64(v) => v.len(),
            Array::Int(v) => v.len(),
        }
    }

    /// Whether there are no values.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Read a whole file into memory, through gzip when it ends in `.gz`.
pub fn read_bytes(path: impl AsRef<Path>) -> std::io::Result<Vec<u8>> {
    let path = path.as_ref();
    let mut out = Vec::new();
    let file = File::open(path)?;
    if path.extension().is_some_and(|e| e == "gz") {
        flate2::read::GzDecoder::new(file).read_to_end(&mut out)?;
    } else {
        BufReader::new(file).read_to_end(&mut out)?;
    }
    Ok(out)
}
