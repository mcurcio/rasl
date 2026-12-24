//! [`MatrixPayload`]: numeric rows, the universal currency of a graph. A port of
//! `signal/matrix.py`.
//!
//! Data is an `ndarray::Array2<f32>` of shape (count, channels), row-major, behind an
//! [`Arc`]: cloning a payload or a frame shares the data, and a writer gets its own copy
//! only when someone else still holds it ([`MatrixPayload::data_mut`]). That replaces
//! Python's port buffers and `detach()` with copy-on-write: a frame never changes under a
//! reader.

use std::collections::BTreeMap;
use std::sync::Arc;

use ndarray::{Array1, Array2, ArrayView2, Axis};

use crate::payload::{Payload, PayloadDescriptor, PayloadError, PayloadKind, PayloadType, MATRIX};

/// The largest absolute difference between two matrices, value by value (the Chebyshev
/// distance): 0 when they are equal. A NaN on either side counts as infinitely far, and so do
/// two matrices with no values, so neither reads as a match. `None` when the shapes differ.
#[must_use]
pub fn largest_difference(a: ArrayView2<'_, f32>, b: ArrayView2<'_, f32>) -> Option<f32> {
    if a.dim() != b.dim() {
        return None;
    }
    if a.is_empty() {
        return Some(f32::INFINITY);
    }
    let mut largest = 0.0_f32;
    for (x, y) in a.iter().zip(b.iter()) {
        let apart = (x - y).abs();
        if apart.is_nan() {
            return Some(f32::INFINITY);
        }
        largest = largest.max(apart);
    }
    Some(largest)
}

/// Labels a matrix carries beside its type: a color's model and encoding.
///
/// Python keeps these as instance attributes of color payloads (`_model`, `_encoding`);
/// they ride along unchanged through `retyped`, `detached` and `repeat`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tags {
    /// The color model (`srgb`, `hsbk`), for a color.
    pub model: Option<Arc<str>>,
    /// The encoding (`srgb`, `linear`), for a color.
    pub encoding: Option<Arc<str>>,
}

/// Numeric rows: shape (count, channels), float32.
#[derive(Debug, Clone)]
pub struct MatrixPayload {
    ty: &'static PayloadType,
    data: Arc<Array2<f32>>,
    tags: Tags,
}

impl PartialEq for MatrixPayload {
    /// Same type, same tags, same values (Python compares payloads by identity; this is for tests).
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.ty, other.ty) && self.tags == other.tags && self.data == other.data
    }
}

impl MatrixPayload {
    /// A plain `MatrixPayload` over `data`.
    pub fn new(data: Array2<f32>) -> Self {
        Self {
            ty: &MATRIX,
            data: Arc::new(data),
            tags: Tags::default(),
        }
    }

    /// A plain `MatrixPayload` with one column, from a 1-D array (Python reshapes 1-D to (n, 1)).
    pub fn from_column(values: Array1<f32>) -> Self {
        let n = values.len();
        Self::new(
            values
                .into_shape_with_order((n, 1))
                .expect("n values fit (n, 1)"),
        )
    }

    /// A payload of type `ty` over `data`, checked by the type.
    ///
    /// # Errors
    /// [`PayloadError`] if `ty` is not a matrix type, if it fixes a width `data` does not
    /// have, or if its own check refuses the data.
    pub fn of_type(
        ty: &'static PayloadType,
        mut data: Array2<f32>,
        tags: Tags,
    ) -> Result<Self, PayloadError> {
        if ty.kind != PayloadKind::Matrix {
            return Err(PayloadError(format!(
                "{} is not a matrix type",
                ty.class_name
            )));
        }
        data = color_shape(ty, data)?;
        if let Some(validate) = ty.validate {
            validate(ty, &mut data)?;
        }
        Ok(Self {
            ty,
            data: Arc::new(data),
            tags,
        })
    }

    /// A payload of type `ty` over shared `data`, checked by the type, without copying it
    /// unless the type normalises values or reshapes it.
    ///
    /// # Errors
    /// As [`MatrixPayload::of_type`].
    pub fn shared(
        ty: &'static PayloadType,
        data: Arc<Array2<f32>>,
        tags: Tags,
    ) -> Result<Self, PayloadError> {
        if ty.validate.is_some() || needs_shape(ty, &data) {
            return Self::of_type(ty, Arc::unwrap_or_clone(data), tags);
        }
        if ty.kind != PayloadKind::Matrix {
            return Err(PayloadError(format!(
                "{} is not a matrix type",
                ty.class_name
            )));
        }
        Ok(Self { ty, data, tags })
    }

    /// A payload of type `ty` over shared `data` that the caller has already normalised in
    /// place with `ty`'s validator ([`MatrixPayload::normalize_in_place`]), so nothing is
    /// copied whatever the type. A double buffer uses it to publish a normalising type
    /// (`BoolPayload`) without allocating.
    ///
    /// # Errors
    /// If `ty` is not a matrix type or would reshape `data`.
    pub fn shared_normalized(
        ty: &'static PayloadType,
        data: Arc<Array2<f32>>,
        tags: Tags,
    ) -> Result<Self, PayloadError> {
        if ty.kind != PayloadKind::Matrix || needs_shape(ty, &data) {
            return Self::shared(ty, data, tags);
        }
        Ok(Self { ty, data, tags })
    }

    /// Normalise `data` for type `ty` in place (its validator; `BoolPayload` maps non-zero
    /// to 1), when `ty` keeps the data's shape. Returns whether it did: `false` for a type
    /// that would reshape it, which only [`MatrixPayload::of_type`] can do.
    ///
    /// # Errors
    /// The validator's.
    pub fn normalize_in_place(
        ty: &'static PayloadType,
        data: &mut Array2<f32>,
    ) -> Result<bool, PayloadError> {
        if needs_shape(ty, data) {
            return Ok(false);
        }
        if let Some(validate) = ty.validate {
            validate(ty, data)?;
        }
        Ok(true)
    }

    /// This payload's data and tags as type `ty` (no copy unless `ty` normalises values).
    ///
    /// # Errors
    /// As [`MatrixPayload::of_type`].
    pub fn retyped(&self, ty: &'static PayloadType) -> Result<Self, PayloadError> {
        if ty.validate.is_some() || needs_shape(ty, &self.data) {
            return Self::of_type(ty, (*self.data).clone(), self.tags.clone());
        }
        if ty.kind != PayloadKind::Matrix {
            return Err(PayloadError(format!(
                "{} is not a matrix type",
                ty.class_name
            )));
        }
        Ok(Self {
            ty,
            data: Arc::clone(&self.data),
            tags: self.tags.clone(),
        })
    }

    /// The same type and tags over other data (Python's `type(self)(data)` with attributes kept).
    ///
    /// # Errors
    /// As [`MatrixPayload::of_type`].
    pub fn with_data(&self, data: Array2<f32>) -> Result<Self, PayloadError> {
        Self::of_type(self.ty, data, self.tags.clone())
    }

    /// This payload with other tags, over the same data (Python's `cls(self.data, ...)`: a color
    /// type's constructor relabels shared data without copying it).
    pub fn with_tags(mut self, tags: Tags) -> Self {
        self.tags = tags;
        self
    }

    /// The payload's type.
    pub fn payload_type(&self) -> &'static PayloadType {
        self.ty
    }

    /// The model and encoding labels.
    pub fn tags(&self) -> &Tags {
        &self.tags
    }

    /// The data, shape (count, channels).
    pub fn data(&self) -> &Array2<f32> {
        &self.data
    }

    /// The data as a view.
    pub fn view(&self) -> ArrayView2<'_, f32> {
        self.data.view()
    }

    /// The data, writable: copied first if any other payload or frame shares it.
    pub fn data_mut(&mut self) -> &mut Array2<f32> {
        Arc::make_mut(&mut self.data)
    }

    /// The shared data handle, for a port that reuses a buffer once no reader holds it.
    pub fn shared_data(&self) -> &Arc<Array2<f32>> {
        &self.data
    }

    /// This payload over a copy of its data that nobody else holds.
    pub fn detached(&self) -> Self {
        Self {
            ty: self.ty,
            data: Arc::new((*self.data).clone()),
            tags: self.tags.clone(),
        }
    }

    /// Columns: components per element.
    pub fn channels(&self) -> usize {
        self.data.ncols()
    }

    /// Same as [`MatrixPayload::channels`].
    pub fn dimensions(&self) -> usize {
        self.channels()
    }

    /// Rows: elements in the frame.
    pub fn count(&self) -> usize {
        self.data.nrows()
    }

    /// Total values: `count * channels`.
    pub fn size(&self) -> usize {
        self.data.len()
    }

    /// The values in row order.
    pub fn flatten(&self) -> Vec<f32> {
        self.data.iter().copied().collect()
    }

    /// The whole frame tiled `n` times end to end; `n` of 1 or less returns it unchanged.
    pub fn repeat(&self, n: usize) -> Self {
        if n <= 1 {
            return self.clone();
        }
        let views: Vec<_> = std::iter::repeat_n(self.data.view(), n).collect();
        let tiled = ndarray::concatenate(Axis(0), &views).expect("same widths");
        Self {
            ty: self.ty,
            data: Arc::new(tiled),
            tags: self.tags.clone(),
        }
    }

    /// The payload's introspection record: shape, channels, dimensions, count, size, dtype.
    ///
    /// A color (tagged with a model) is described as Python's `ColorPayload.describe`: model,
    /// encoding, shape, channels and count.
    pub fn describe(&self) -> PayloadDescriptor {
        let mut attrs = BTreeMap::new();
        if let Some(model) = &self.tags.model {
            attrs.insert("model", model.to_string());
            attrs.insert(
                "encoding",
                self.tags.encoding.as_deref().unwrap_or("").to_string(),
            );
            attrs.insert("shape", format!("({}, {})", self.count(), self.channels()));
            attrs.insert("channels", self.channels().to_string());
            attrs.insert("count", self.count().to_string());
            return PayloadDescriptor {
                type_name: self.ty.class_name,
                domain: self.ty.domain,
                attrs,
            };
        }
        attrs.insert("shape", format!("({}, {})", self.count(), self.channels()));
        attrs.insert("channels", self.channels().to_string());
        attrs.insert("dimensions", self.dimensions().to_string());
        attrs.insert("count", self.count().to_string());
        attrs.insert("size", self.size().to_string());
        attrs.insert("dtype", "float32".to_string());
        PayloadDescriptor {
            type_name: self.ty.class_name,
            domain: self.ty.domain,
            attrs,
        }
    }

    /// Python's `repr`: `MatrixPayload<len=2 data=[[1,0.5],[0,0]]>`, at most 20 rows shown; a color
    /// (tagged with a model) adds `model=... encoding=...` before `len`.
    pub fn repr(&self) -> String {
        fn fmt(v: f32) -> String {
            let v = f64::from(v);
            if v.is_finite() && v.fract() == 0.0 && v.abs() < 9.2e18 {
                return format!("{}", v as i64);
            }
            let text = format!("{v:.3}");
            text.trim_end_matches('0').trim_end_matches('.').to_string()
        }
        let total = self.count();
        let rows: Vec<String> = self
            .data
            .rows()
            .into_iter()
            .take(20)
            .map(|row| {
                format!(
                    "[{}]",
                    row.iter().map(|v| fmt(*v)).collect::<Vec<_>>().join(",")
                )
            })
            .collect();
        let mut data = format!("[{}", rows.join(","));
        if total > 20 {
            data.push_str(",...");
        }
        data.push(']');
        match &self.tags.model {
            // Python's ColorPayload.__repr__
            Some(model) => format!(
                "{}<model={model} encoding={} len={total} data={data}>",
                self.ty.class_name,
                self.tags.encoding.as_deref().unwrap_or("")
            ),
            None => format!("{}<len={total} data={data}>", self.ty.class_name),
        }
    }
}

impl From<MatrixPayload> for Arc<Array2<f32>> {
    fn from(m: MatrixPayload) -> Self {
        m.data
    }
}

/// A plain matrix payload from rows: a convenience for tests and literals.
pub fn matrix(rows: &[&[f32]]) -> Payload {
    let width = rows.first().map_or(0, |r| r.len());
    let flat: Vec<f32> = rows.iter().flat_map(|r| r.iter().copied()).collect();
    Payload::Matrix(MatrixPayload::new(
        Array2::from_shape_vec((rows.len(), width), flat).expect("rows of one width"),
    ))
}

/// Whether `data` is not yet the width a colour type of one model `ty` fixes (the generic
/// colour type takes its width from the model its payload names, as Python's does).
fn needs_shape(ty: &PayloadType, data: &Array2<f32>) -> bool {
    ty.domain == "color"
        && ty.model.is_some()
        && ty.components.is_some_and(|width| data.ncols() != width)
}

/// Data for a colour type of a fixed width, as Python's `ColorPayload._normalize_shape`: data
/// of that width as is, a single column read as flat values and reshaped, anything else
/// refused with Python's message.
fn color_shape(ty: &PayloadType, data: Array2<f32>) -> Result<Array2<f32>, PayloadError> {
    if !needs_shape(ty, &data) {
        return Ok(data);
    }
    let width = ty.components.expect("needs_shape checked it");
    let class = ty.class_name;
    if data.ncols() != 1 {
        return Err(PayloadError(format!(
            "{class} expects data with {width} components per element, got {}",
            data.ncols()
        )));
    }
    let rows = data.nrows();
    if !rows.is_multiple_of(width) {
        return Err(PayloadError(format!(
            "{class} cannot reshape data with {rows} rows into {width}-component elements"
        )));
    }
    let flat: Vec<f32> = data.into_iter().collect();
    Ok(Array2::from_shape_vec((rows / width, width), flat).expect("rows divide by the width"))
}
