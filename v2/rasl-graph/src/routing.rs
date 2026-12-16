//! How frames reach an input port: the copy and repeat operations compiled for each
//! connected input, and the program that runs them every pull. A port of `graph/routing.py`.
//!
//! Python writes the built frame into the target port's double buffer. Here a program
//! returns the frame and keeps its own buffer: the data of the frame it built last is
//! reused once no reader holds it (copy-on-write through [`MatrixPayload::data_mut`]), so a
//! frame never changes under a reader.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use ndarray::{s, Array2, ArrayView2};
use rasl_signal::{
    get_payload_type, Frame, MatrixPayload, Payload, PayloadCoercionError, PayloadType, MATRIX,
};

use crate::counts::PortKey;
use crate::edge::Edge;
use crate::errors::{CoercionError, Endpoint};
use crate::node_map::NodeMap;
use crate::order::{edge_key, EdgeKey};
use crate::ports::spec::InputPortSpec;

/// Converts a colour to another model's type (rasl-color's `to_model`), given by the runtime:
/// rasl-graph does not depend on rasl-color.
pub type ToModelFn =
    fn(&MatrixPayload, &'static PayloadType) -> Result<MatrixPayload, PayloadCoercionError>;

/// Copy rows of one source output into rows of an input port's frame. Ranges are half-open;
/// an end of `None` leaves the range open (Python's -1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopySliceOp {
    /// The node whose output is read.
    pub source: Arc<str>,
    /// Its output port.
    pub source_port: Arc<str>,
    /// The edge closes a cycle, so the previous tick's frame is read.
    pub is_back_edge: bool,
    /// First source row copied.
    pub src_start: usize,
    /// One past the last source row copied; `None` for the source's last row.
    pub src_end: Option<usize>,
    /// First destination row written.
    pub dst_start: usize,
    /// One past the last destination row written; `None` for as many as are copied.
    pub dst_end: Option<usize>,
}

impl CopySliceOp {
    /// Destination rows this op needs for a source of `src_rows` rows.
    pub fn required_rows(&self, src_rows: usize) -> usize {
        if let Some(end) = self.dst_end {
            return end;
        }
        let end = self.src_end.unwrap_or(src_rows);
        self.dst_start + end.saturating_sub(self.src_start)
    }

    /// Copy the slice of `src` into `dst` (rows are elements).
    pub fn populate(&self, dst: &mut Array2<f32>, src: ArrayView2<'_, f32>) {
        let src_rows = src.nrows();
        let src_end = self.src_end.unwrap_or(src_rows).min(src_rows);
        if src_end <= self.src_start {
            return;
        }
        let src_view = src.slice(s![self.src_start..src_end, ..]);
        if src_view.is_empty() {
            return;
        }
        let dst_rows = dst.nrows();
        let dst_end = self.dst_end.unwrap_or(dst_rows);
        if dst_end < self.dst_start {
            return;
        }
        let max_len = dst_end.min(dst_rows).saturating_sub(self.dst_start);
        let copy_len = src_view.nrows().min(max_len);
        if copy_len == 0 {
            return;
        }
        let cols = dst.ncols().min(src_view.ncols());
        dst.slice_mut(s![self.dst_start..self.dst_start + copy_len, ..cols])
            .assign(&src_view.slice(s![..copy_len, ..cols]));
    }
}

/// Tile rows of one source output across rows of an input port's frame. Fields shared with
/// [`CopySliceOp`] mean the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepeatSliceOp {
    /// The node whose output is read.
    pub source: Arc<str>,
    /// Its output port.
    pub source_port: Arc<str>,
    /// The edge closes a cycle.
    pub is_back_edge: bool,
    /// First source row of the slice repeated.
    pub src_start: usize,
    /// One past the last source row; `None` for the source's last row.
    pub src_end: Option<usize>,
    /// First destination row written.
    pub dst_start: usize,
    /// One past the last destination row written; `None` for as many as are produced.
    pub dst_end: Option<usize>,
    /// Copies of the slice written back to back; ignored when `repeat_until` is set.
    pub repeat: usize,
    /// Destination rows to fill from `dst_start`, the last copy cut short; `None` to write
    /// `repeat` whole copies.
    pub repeat_until: Option<usize>,
}

impl RepeatSliceOp {
    /// Destination rows this op needs for a source of `src_rows` rows.
    pub fn required_rows(&self, src_rows: usize) -> usize {
        if let Some(end) = self.dst_end {
            return end;
        }
        if let Some(until) = self.repeat_until {
            return self.dst_start + until;
        }
        let end = self.src_end.unwrap_or(src_rows);
        self.dst_start + end.saturating_sub(self.src_start) * self.repeat
    }

    /// Tile the slice of `src` into `dst`.
    pub fn populate(&self, dst: &mut Array2<f32>, src: ArrayView2<'_, f32>) {
        let src_rows = src.nrows();
        let src_end = self.src_end.unwrap_or(src_rows).min(src_rows);
        if src_end <= self.src_start {
            return;
        }
        let src_view = src.slice(s![self.src_start..src_end, ..]);
        if src_view.is_empty() {
            return;
        }
        let dst_rows = dst.nrows();
        let dst_end = self.dst_end.unwrap_or(dst_rows).min(dst_rows);
        if dst_end <= self.dst_start {
            return;
        }
        let window = dst_end - self.dst_start;
        let block_rows = src_view.nrows();
        let (rep, total) = match self.repeat_until {
            Some(until) => {
                let total = window.min(until);
                if total == 0 {
                    return;
                }
                (total.div_ceil(block_rows), total)
            }
            None => (self.repeat, window.min(block_rows * self.repeat)),
        };
        let cols = dst.ncols().min(src_view.ncols());
        let block = src_view.slice(s![.., ..cols]);
        for i in 0..rep {
            let base = self.dst_start + i * block_rows;
            if base >= dst_end {
                break;
            }
            let end = (base + block_rows).min(self.dst_start + total).min(dst_end);
            if end > base {
                let len = end - base;
                dst.slice_mut(s![base..end, ..cols])
                    .assign(&block.slice(s![..len, ..]));
            }
        }
    }
}

/// One step of a buffered input port's program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EdgeOp {
    /// A copy.
    Copy(CopySliceOp),
    /// A repeat.
    Repeat(RepeatSliceOp),
}

impl EdgeOp {
    fn source(&self) -> (&str, &str, bool) {
        match self {
            EdgeOp::Copy(op) => (&op.source, &op.source_port, op.is_back_edge),
            EdgeOp::Repeat(op) => (&op.source, &op.source_port, op.is_back_edge),
        }
    }

    /// Destination rows needed for a source of `src_rows` rows.
    pub fn required_rows(&self, src_rows: usize) -> usize {
        match self {
            EdgeOp::Copy(op) => op.required_rows(src_rows),
            EdgeOp::Repeat(op) => op.required_rows(src_rows),
        }
    }

    /// Write `src` into `dst`.
    pub fn populate(&self, dst: &mut Array2<f32>, src: ArrayView2<'_, f32>) {
        match self {
            EdgeOp::Copy(op) => op.populate(dst, src),
            EdgeOp::Repeat(op) => op.populate(dst, src),
        }
    }
}

/// What a payload type becomes at a port, worked out on its first frame.
#[derive(Debug, Clone, Copy)]
enum Coercion {
    AsIs,
    To(&'static PayloadType),
    Refused,
}

/// The compiled steps that build one input port's frame each pull (Python's
/// `InputPortProgram`).
///
/// A passthrough (one edge, no slice, no repeat) hands its source's frame over as it is,
/// retyped if the port needs it and a colour converted to the port's `device_model`.
/// Otherwise each op writes its source into a zero-filled buffer of the port's count of
/// rows. A buffer built from sources that all carry one colour model keeps that model;
/// sources of different models, or a colour beside plain rows, are handed on as a plain
/// matrix to a port that takes one and refused at any other.
#[derive(Debug, Clone)]
pub struct InputPortProgram {
    /// `(node id, port)` of the port the frame is for.
    pub endpoint: PortKey,
    /// The port's spec.
    pub spec: InputPortSpec,
    /// Element count fixed when the plan was built; the frame has at least this many rows.
    pub fixed_rows: Option<usize>,
    /// Components per element when the port fixes them; else the widest source sets it.
    pub fixed_cols: Option<usize>,
    /// `(source node, output port)` of a passthrough; `ops` is then empty.
    pub passthrough: Option<(Arc<str>, Arc<str>)>,
    /// The passthrough edge closes a cycle.
    pub passthrough_is_back_edge: bool,
    /// The copy and repeat steps, in edge order; a later one wins where two write a row.
    pub ops: Vec<EdgeOp>,
    /// The type a buffer built from plain sources is handed on as.
    pub buffer_type: &'static PayloadType,
    /// The port takes a plain matrix as it is.
    pub takes_plain: bool,
    /// The port's device model (a sink's): colours convert to it on input.
    pub device_model: Option<&'static PayloadType>,
    coercions: HashMap<&'static PayloadType, Coercion>,
    models: HashMap<(&'static PayloadType, Arc<str>), &'static PayloadType>,
    buffer: Option<MatrixPayload>,
}

impl InputPortProgram {
    fn error(
        &self,
        source: &str,
        source_port: &str,
        reason: impl Into<String>,
    ) -> Box<CoercionError> {
        Box::new(CoercionError::new(
            Endpoint::new(&*self.endpoint.0, &*self.endpoint.1, None),
            Endpoint::new(source, source_port, None),
            reason,
        ))
    }

    /// Build this pull's frame for the port, or `None` when no source has a frame (the
    /// port is then cleared).
    ///
    /// `resolve(node, port, is_back_edge)` gives the frame last published on a source
    /// output. `to_model` converts colours to the port's `device_model`; it is needed only
    /// for a port that has one.
    ///
    /// # Errors
    /// A boxed [`CoercionError`] if a source's payload is one the port takes neither as it is nor
    /// retyped, or colours of different models meet at a port that cannot hand them on.
    pub fn populate(
        &mut self,
        resolve: &dyn Fn(&str, &str, bool) -> Option<Frame>,
        to_model: Option<ToModelFn>,
    ) -> Result<Option<Frame>, Box<CoercionError>> {
        if let Some((src_node, src_port)) = self.passthrough.clone() {
            let Some(frame) = resolve(&src_node, &src_port, self.passthrough_is_back_edge) else {
                return Ok(None);
            };
            let retyped = self.retype(frame.payload(), &src_node, &src_port)?;
            let base = retyped.as_ref().unwrap_or(frame.payload());
            let converted = self.on_input(base, &src_node, &src_port, to_model)?;
            return Ok(Some(match converted.or(retyped) {
                Some(p) => frame.with_payload(p),
                None => frame,
            }));
        }

        let mut first: Option<Frame> = None;
        let mut rows = self.fixed_rows.unwrap_or(0);
        let mut cols = self.fixed_cols.unwrap_or(1);
        let mut sources: Vec<(usize, MatrixPayload)> = Vec::new();
        let mut kept: Option<&'static PayloadType> = None;
        let mut mixed: Option<usize> = None;
        let mut plain: Option<usize> = None;

        for index in 0..self.ops.len() {
            let (node, port, back) = self.ops[index].source();
            let (node, port): (Arc<str>, Arc<str>) = (Arc::from(node), Arc::from(port));
            let Some(frame) = resolve(&node, &port, back) else {
                continue;
            };
            let Payload::Matrix(_) = frame.payload() else {
                continue;
            };
            if first.is_none() {
                first = Some(frame.clone());
            }
            self.retype(frame.payload(), &node, &port)?;
            let payload = self
                .on_input(frame.payload(), &node, &port, to_model)?
                .unwrap_or_else(|| frame.payload().clone());
            let Payload::Matrix(matrix) = payload else {
                continue;
            };
            match self.model_type(&matrix) {
                None => plain = plain.or(Some(index)),
                Some(model) => match kept {
                    None => kept = Some(model),
                    Some(k) if !std::ptr::eq(k, model) => mixed = mixed.or(Some(index)),
                    Some(_) => {}
                },
            }
            rows = rows.max(self.ops[index].required_rows(matrix.count()));
            if self.fixed_cols.is_none() {
                cols = cols.max(matrix.channels());
            }
            sources.push((index, matrix));
        }

        if let Some(model) = kept {
            if let Some(clash) = mixed.or(plain) {
                if !self.takes_plain {
                    let (node, port, _) = self.ops[clash].source();
                    let reason = format!(
                        "colours of different models (or a colour and a plain matrix) cannot share \
                         {}.{}: convert them to one model with a Color node",
                        self.endpoint.0, self.endpoint.1
                    );
                    return Err(self.error(node, port, reason));
                }
                kept = None;
            } else if let Some(width) = model.components {
                cols = width;
            }
        }

        let Some(first) = first else {
            return Ok(None);
        };
        if rows == 0 || cols == 0 {
            return Ok(None);
        }

        let mut buffer = match self.buffer.take() {
            Some(m) if m.count() == rows && m.channels() == cols => m,
            _ => MatrixPayload::new(Array2::zeros((rows, cols))),
        };
        {
            let data = buffer.data_mut();
            data.fill(0.0);
            for (index, src) in &sources {
                self.ops[*index].populate(data, src.view());
            }
        }
        self.buffer = Some(buffer.clone());

        let payload = match kept {
            Some(model) => from_data(model, &buffer)
                .map_err(|e| self.error(&self.endpoint.0, &self.endpoint.1, e.message))?,
            None => self.buffer_payload(buffer)?,
        };
        Ok(Some(Frame::with_all(
            Arc::clone(first.topic_arc()),
            first.timestamp(),
            payload,
            Arc::clone(first.metadata_arc()),
        )))
    }

    /// `payload` as the port takes it: `None` for as it is, else retyped.
    fn retype(
        &mut self,
        payload: &Payload,
        source: &str,
        source_port: &str,
    ) -> Result<Option<Payload>, Box<CoercionError>> {
        let kind = payload.payload_type();
        let coercion = *self.coercions.entry(kind).or_insert_with(|| {
            if self.spec.accepts_payload_type(kind) {
                Coercion::AsIs
            } else {
                self.spec
                    .coercion_target(kind)
                    .map_or(Coercion::Refused, Coercion::To)
            }
        });
        match coercion {
            Coercion::AsIs => Ok(None),
            Coercion::Refused => Err(self.error(
                source,
                source_port,
                format!("the port does not take {}", kind.class_name),
            )),
            Coercion::To(target) => target.coerce(payload).map(Some).map_err(|e| {
                let mut error = self.error(source, source_port, e.message);
                error.supplied = e.supplied;
                error.takes = e.takes;
                error
            }),
        }
    }

    /// A colour converted to the port's device model; `None` when nothing changes.
    fn on_input(
        &self,
        payload: &Payload,
        source: &str,
        source_port: &str,
        to_model: Option<ToModelFn>,
    ) -> Result<Option<Payload>, Box<CoercionError>> {
        let Some(device) = self.device_model else {
            return Ok(None);
        };
        let Payload::Matrix(matrix) = payload else {
            return Ok(None);
        };
        if matrix.tags().model.is_none() {
            return Ok(None);
        }
        let Some(convert) = to_model else {
            return Err(self.error(
                source,
                source_port,
                format!(
                    "no colour converter to {} was given to the program",
                    device.class_name
                ),
            ));
        };
        convert(matrix, device)
            .map(|m| Some(Payload::Matrix(m)))
            .map_err(|e| self.error(source, source_port, e.message))
    }

    /// The type a buffer built from a model-tagged payload keeps: that model's registered
    /// type (`<domain>:<model>`), else the payload's own; `None` for a plain payload.
    fn model_type(&mut self, payload: &MatrixPayload) -> Option<&'static PayloadType> {
        let model = payload.tags().model.clone()?;
        let ty = payload.payload_type();
        Some(
            *self
                .models
                .entry((ty, Arc::clone(&model)))
                .or_insert_with(|| {
                    get_payload_type(&format!("{}:{}", ty.domain, model)).unwrap_or(ty)
                }),
        )
    }

    fn buffer_payload(&self, matrix: MatrixPayload) -> Result<Payload, Box<CoercionError>> {
        if std::ptr::eq(self.buffer_type, &MATRIX) {
            return Ok(Payload::Matrix(matrix));
        }
        self.buffer_type
            .coerce(&Payload::Matrix(matrix))
            .map_err(|e| self.error(&self.endpoint.0, &self.endpoint.1, e.message))
    }
}

/// A payload of `ty` over a plain matrix's data (Python's `_from_data`).
fn from_data(
    ty: &'static PayloadType,
    matrix: &MatrixPayload,
) -> Result<Payload, PayloadCoercionError> {
    match ty.from_data {
        Some(f) => f(ty, matrix),
        None => matrix
            .retyped(ty)
            .map(Payload::Matrix)
            .map_err(|e| PayloadCoercionError::new(e.0)),
    }
}

/// What a port's buffer-built frame is handed on as.
fn buffer_type(spec: &InputPortSpec) -> &'static PayloadType {
    if spec.accepts_payload_type(&MATRIX) {
        return &MATRIX;
    }
    spec.coercion_target(&MATRIX).unwrap_or(&MATRIX)
}

/// An [`InputPortProgram`] for every connected input port, keyed by `(node, port)`. Edges
/// to a port the target node lacks are left out. `input_counts` holds each port's count
/// resolved when the plan was built: a buffered port's frame always has that many rows.
pub fn compile_input_programs(
    nodes: &NodeMap,
    incoming: &HashMap<Arc<str>, Vec<Edge>>,
    back_edges: &BTreeSet<EdgeKey>,
    input_counts: &BTreeMap<PortKey, usize>,
) -> BTreeMap<PortKey, InputPortProgram> {
    let mut programs = BTreeMap::new();
    for (node_id, node) in nodes.iter() {
        let Some(edges) = incoming.get(node_id) else {
            continue;
        };
        let mut by_port: Vec<(&Arc<str>, Vec<&Edge>)> = Vec::new();
        for edge in edges {
            match by_port.iter_mut().find(|(p, _)| *p == &edge.target_port) {
                Some((_, list)) => list.push(edge),
                None => by_port.push((&edge.target_port, vec![edge])),
            }
        }
        for (port_name, port_edges) in by_port {
            let Some(spec) = node.inputs().get(port_name) else {
                continue;
            };
            let endpoint: PortKey = (Arc::clone(node_id), Arc::clone(port_name));
            let fixed_rows = input_counts
                .get(&endpoint)
                .copied()
                .or_else(|| spec.count.fixed_count());
            let mut program = InputPortProgram {
                endpoint: endpoint.clone(),
                spec: spec.clone(),
                fixed_rows,
                fixed_cols: spec.known_components(),
                passthrough: None,
                passthrough_is_back_edge: false,
                ops: Vec::new(),
                buffer_type: &MATRIX,
                takes_plain: true,
                device_model: spec.device_model,
                coercions: HashMap::new(),
                models: HashMap::new(),
                buffer: None,
            };
            if let [e] = port_edges[..] {
                if e.source_slice.is_none()
                    && e.target_slice.is_none()
                    && e.repeat <= 1
                    && e.repeat_until.is_none()
                {
                    program.passthrough = Some((Arc::clone(&e.source), Arc::clone(&e.source_port)));
                    program.passthrough_is_back_edge = back_edges.contains(&edge_key(e));
                    programs.insert(endpoint, program);
                    continue;
                }
            }
            for e in port_edges {
                let is_back_edge = back_edges.contains(&edge_key(e));
                let src_start = e.source_slice.map_or(0, |s| s.start);
                let src_end = e.source_slice.and_then(|s| s.end);
                let dst_start = e.target_slice.map_or(0, |s| s.start);
                let dst_end = e.target_slice.and_then(|s| s.end);
                program
                    .ops
                    .push(if e.repeat > 1 || e.repeat_until.is_some() {
                        EdgeOp::Repeat(RepeatSliceOp {
                            source: Arc::clone(&e.source),
                            source_port: Arc::clone(&e.source_port),
                            is_back_edge,
                            src_start,
                            src_end,
                            dst_start,
                            dst_end,
                            repeat: e.repeat,
                            repeat_until: e.repeat_until,
                        })
                    } else {
                        EdgeOp::Copy(CopySliceOp {
                            source: Arc::clone(&e.source),
                            source_port: Arc::clone(&e.source_port),
                            is_back_edge,
                            src_start,
                            src_end,
                            dst_start,
                            dst_end,
                        })
                    });
            }
            program.buffer_type = buffer_type(spec);
            program.takes_plain = spec.accepts_payload_type(&MATRIX);
            programs.insert(endpoint, program);
        }
    }
    programs
}
