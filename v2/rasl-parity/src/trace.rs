//! Reading parity traces: the JSON Lines files `tools/parity/trace.py` writes.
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
        tick: u64,
        /// Seconds since `t0`.
        t: f64,
        /// The rate drivers due at this tick.
        sinks: Vec<String>,
    },
    /// An output published a frame.
    Frame(FrameRow),
    /// A device sent bytes.
    Packet(PacketRow),
    /// A node's pull failed.
    Error {
        /// The tick number (0 for the first tick).
        tick: u64,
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
    pub tick: u64,
    /// Seconds since `t0`.
    pub t: f64,
    /// The node id.
    pub node: String,
    /// The output port.
    pub port: String,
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

/// A `packet` row: bytes a device sent.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PacketRow {
    /// The tick number (0 for the first tick).
    pub tick: u64,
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
    pub tick: u64,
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
    pub fn read(reader: impl BufRead) -> Result<Trace, TraceError> {
        let mut header: Option<Value> = None;
        let mut ticks: Vec<TickRows> = Vec::new();
        let mut before_first = TickRows::default();
        for (i, line) in reader.lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let row: Row = serde_json::from_str(&line).map_err(|e| TraceError::Row {
                line: i + 1,
                message: e.to_string(),
            })?;
            match row {
                Row::Header(h) => {
                    let format = h.get("format").and_then(Value::as_u64);
                    if format != Some(TRACE_FORMAT) {
                        return Err(TraceError::Header(format!(
                            "format {format:?}, this reader takes {TRACE_FORMAT}"
                        )));
                    }
                    header = Some(h);
                }
                Row::Tick { tick, t, sinks } => {
                    ticks.push(TickRows {
                        tick,
                        t,
                        sinks,
                        ..TickRows::default()
                    });
                }
                Row::Frame(f) => target(&mut ticks, &mut before_first, f.tick).frames.push(f),
                Row::Packet(p) => target(&mut ticks, &mut before_first, p.tick)
                    .packets
                    .push(p),
                Row::Error {
                    tick, node, error, ..
                } => target(&mut ticks, &mut before_first, tick)
                    .errors
                    .push((node, error)),
            }
        }
        let header = header.ok_or_else(|| TraceError::Header("no header row".into()))?;
        // Rows written after the last tick row belong to shutdown, not to that tick
        let mut shutdown = TickRows {
            tick: ticks.len() as u64,
            ..TickRows::default()
        };
        if let Some(last) = ticks.last_mut() {
            let n = last.tick;
            let (keep, after): (Vec<_>, Vec<_>) = last.frames.drain(..).partition(|f| f.tick == n);
            last.frames = keep;
            shutdown.frames = after;
            let (keep, after): (Vec<_>, Vec<_>) = last.packets.drain(..).partition(|p| p.tick == n);
            last.packets = keep;
            shutdown.packets = after;
        }
        if !before_first.frames.is_empty() || !before_first.packets.is_empty() {
            // What starting the graph produced is compared as part of tick 0
            if let Some(first) = ticks.first_mut() {
                before_first.frames.append(&mut first.frames);
                before_first.packets.append(&mut first.packets);
                first.frames = before_first.frames;
                first.packets = before_first.packets;
            }
        }
        Ok(Trace {
            header,
            ticks,
            shutdown,
        })
    }
}

fn target<'a>(
    ticks: &'a mut [TickRows],
    before_first: &'a mut TickRows,
    tick: u64,
) -> &'a mut TickRows {
    match ticks.last_mut() {
        Some(last) if tick >= last.tick => last,
        _ => before_first,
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
