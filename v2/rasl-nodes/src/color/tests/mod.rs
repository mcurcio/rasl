//! The color nodes' Python tests (`tests/nodes/test_*_node.py`), ported by name, and the
//! helpers they share (Python's `tests/color/test_hue_table.py` `_cells`, `_measure`, `_lch`).
//!
//! Tests that build a config (`parse_config`) or tick a runtime run through S4 and S8 and are
//! listed in the PR, not here.

use ndarray::{Array2, ArrayView2};
use rasl_color::{convert, Model};
use rasl_graph::TickContext;
use rasl_signal::{Frame, MatrixPayload, Payload};

/// rasl-color under the names the tests use, errors as text (a test helper, not a seam).
pub mod api {
    use ndarray::Array2;
    use rasl_signal::{MatrixPayload, Payload, PayloadType};

    pub use crate::color::hue_stats::readings;
    pub use rasl_color::hue_table::{distance, hues, Cells, DARK_PEAK, HUE_TABLE, TABLE_LAYOUT};
    pub use rasl_color::{LIGHT_TYPES, LINEAR, OKLAB};

    pub fn model_type(model: &str) -> Result<&'static PayloadType, String> {
        rasl_color::model_type(model).map_err(|e| e.to_string())
    }
    pub fn new_color(
        ty: &'static PayloadType,
        data: Array2<f32>,
        encoding: Option<&str>,
    ) -> Result<MatrixPayload, String> {
        rasl_color::new_color(ty, data, encoding).map_err(|e| e.to_string())
    }
    pub fn new_hue_table(data: Array2<f32>) -> Result<MatrixPayload, String> {
        rasl_color::hue_table::new_hue_table(data).map_err(|e| e.to_string())
    }
    pub fn read_cells(payload: &Payload) -> Result<Cells, String> {
        rasl_color::hue_table::read_cells(payload).map_err(|e| e.to_string())
    }
    pub fn measure(cells: &Cells, min_saturation: f64) -> Result<MatrixPayload, String> {
        rasl_color::hue_table::measure(cells, min_saturation).map_err(|e| e.to_string())
    }
    pub fn as_model(
        payload: &Payload,
        target: &'static PayloadType,
    ) -> Result<MatrixPayload, String> {
        rasl_color::as_model(payload, target).map_err(|e| e.to_string())
    }
}

mod accent;
mod color_node;
mod correction;
mod graph;
mod hue_color;
mod hue_distance;
mod hue_histogram;
mod hue_slots;
mod hue_stats;
mod lift;
mod schemas;

/// A tick at `tick`, its wall time `wall`.
pub fn tick_at(tick: u64, wall: f64) -> TickContext {
    TickContext {
        tick,
        t: tick as f64,
        dt: 0.025,
        wall_time: wall,
    }
}

/// Rows of one width as a float32 array.
pub fn rows(values: &[[f32; 3]]) -> Array2<f32> {
    Array2::from_shape_fn((values.len(), 3), |(r, c)| values[r][c])
}

/// An N x 3 sRGB picture: each colour repeated its number of cells.
pub fn cells(parts: &[([f32; 3], usize)]) -> Array2<f32> {
    let flat: Vec<[f32; 3]> = parts
        .iter()
        .flat_map(|(c, n)| std::iter::repeat_n(*c, *n))
        .collect();
    rows(&flat)
}

/// `data` converted from one model to another.
pub fn conv(data: ArrayView2<'_, f32>, from: Model, to: Model) -> Array2<f32> {
    convert(data, from, to).expect("a conversion of the right width")
}

/// A color payload of `model` over `data`.
pub fn color(model: &str, data: Array2<f32>) -> MatrixPayload {
    api::new_color(api::model_type(model).unwrap(), data, None).unwrap()
}

/// The hue table of a plain N x 3 sRGB picture, read as the nodes read it.
pub fn measure(picture: &Array2<f32>, min_saturation: f64) -> MatrixPayload {
    let cells = api::read_cells(&Payload::Matrix(MatrixPayload::new(picture.clone()))).unwrap();
    api::measure(&cells, min_saturation).unwrap()
}

/// sRGB rows (clipped) of OKLCH colours at one lightness and chroma, one per hue in degrees.
pub fn lch(lightness: f64, chroma: f64, hues: &[f64]) -> Array2<f32> {
    let lab = Array2::from_shape_fn((hues.len(), 3), |(r, c)| {
        let h = hues[r].to_radians();
        (match c {
            0 => lightness,
            1 => chroma * h.cos(),
            _ => chroma * h.sin(),
        }) as f32
    });
    conv(lab.view(), Model::Oklab, Model::Srgb).mapv(|v| v.clamp(0.0, 1.0))
}

/// A frame on topic `t` stamped `stamp`.
pub fn frame(stamp: f64, payload: impl Into<Payload>) -> Frame {
    Frame::new("t", stamp, payload)
}

/// Whether two arrays are within `atol` everywhere.
pub fn close(a: ArrayView2<'_, f32>, b: ArrayView2<'_, f32>, atol: f32) -> bool {
    a.dim() == b.dim() && a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() <= atol)
}
