//! The hue table: one picture (or a smoothed run of pictures) summed by hue, and every rule about it.
//! Port of `rasl/color/hue_table.py`.
//!
//! A hue table is a 362 x 7 float32 matrix (a [`HUE_TABLE`] payload). Hue is in turns (0..1, a full circle).
//! Rows 0..359 are the bins of the hue wheel (row i holds the coloured cells of OKLCH hue i/360 to
//! (i + 1)/360 turn); row 360 ([`NEUTRAL_ROW`]) holds its lit neutral cells; row 361 ([`DARK_ROW`]) its
//! dark cells. Each value is a sum over that row's cells divided by the number of all cells ([`Col`]
//! names the columns), so the `n` column sums to 1. Any weighted average of tables (weights >= 0,
//! summing to 1) is the table of the pooled pictures.
//!
//! The dark limit, the neutral test, the hue binning, the distance between two tables, the colour
//! of summed rows and every reading live here and nowhere else; the nodes that use them are adapters.

use std::f64::consts::PI;

use ndarray::{Array1, Array2, ArrayView1, ArrayView2};

use crate::error::{shape_repr, ColorError};
use crate::light::{peak_light_rows_into, srgb_encode};
use crate::models::{clamp_row, Model};
use crate::np::{self, Real};
use rasl_signal::bins::{self, Binning};
use rasl_signal::{
    register_payload_type, MatrixPayload, Payload, PayloadError, PayloadKind, PayloadType, Tags,
    MATRIX,
};

/// Rows of coloured cells, the hue bins: row i holds OKLCH hues i/360 to (i + 1)/360 turn.
pub const HUE_ROWS: usize = 360;

/// The row of lit neutral cells (chroma under `min_saturation` times lightness).
pub const NEUTRAL_ROW: usize = 360;

/// The row of dark cells ([`is_dark`]).
pub const DARK_ROW: usize = 361;

/// Rows of a hue table.
pub const ROWS: usize = 362;

/// Largest sRGB channel under which a cell is dark, the same for every hue.
///
/// Video black is not 0: limited-range video puts black at code 16 of 255, and capture noise of
/// 3/255 around it brings the largest channel of thousands of noisy cells up to about 28/255. 0.11
/// (code 28) keeps all of that dark.
pub const DARK_PEAK: f64 = 0.11;

/// Default OKLCH chroma over lightness under which a lit cell is neutral ([`is_coloured`]).
pub const MIN_SATURATION: f64 = 0.07;

/// The least `min_saturation` a node setting takes: above 8-bit grey noise.
pub const MIN_SATURATION_FLOOR: f64 = 0.02;

/// The most `min_saturation` a node setting takes.
pub const MIN_SATURATION_CEILING: f64 = 0.5;

/// The layout of a hue table in words: what every hue-table port's description starts from.
pub const TABLE_LAYOUT: &str =
    "362 x 7: rows 0-359 the coloured cells by OKLCH hue, row i hues i/360 to (i + 1)/360 turn, \
360 the lit neutral cells, 361 the dark cells; columns n, peak, L, a, b, chroma, satw, each a \
sum over the row's cells divided by all cells";

/// The columns of a hue table: each a sum over the row's cells, divided by all cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum Col {
    /// Cells.
    N = 0,
    /// Largest sRGB channel.
    Peak = 1,
    /// OKLab lightness.
    L = 2,
    /// OKLab a.
    A = 3,
    /// OKLab b.
    B = 4,
    /// OKLCH chroma.
    Chroma = 5,
    /// Chroma times saturation: chroma x (chroma / L), 0 for a cell with L = 0.
    Satw = 6,
}

/// Columns of a hue table.
pub const COLUMNS: usize = 7;

/// How far the `n` column of a valid table may sum from 1 (float32 rounding of averaged tables).
const SUM_TOLERANCE: f64 = 1e-4;

/// Largest OKLab chroma a cell is read with ([`read_cells`]): over twice any real colour's.
const CHROMA_LIMIT: f64 = 1.0;

/// OKLCH chroma at or under which a lit cell has no hue: it is neutral at any `min_saturation`.
const ZERO_CHROMA: f64 = 1e-9;

/// A summed `n` (or chroma) at or under which a slot counts no cell: its colour is black.
const NO_CELLS: f64 = 1e-9;

/// `HueTablePayload`: a hue table, 362 x 7 float32, every value a sum over cells divided by all
/// cells. Name `hue_table`.
///
/// Its construction ([`check`], run by [`MatrixPayload::of_type`] and every retyping) is the one
/// check of a table's validity, so a payload of this type holds only a valid table. A plain matrix
/// wired into a hue-table port builds; each frame is checked when the port retypes it, and one that
/// is not a valid table fails with [`PayloadCoercionError`](rasl_signal::PayloadCoercionError),
/// [`check`]'s message kept.
pub static HUE_TABLE: PayloadType = PayloadType {
    validate: Some(|_, data| check(data.view()).map_err(|e| PayloadError(e.message().to_string()))),
    ..PayloadType::plain(
        "HueTablePayload",
        "hue_table",
        Some(&MATRIX),
        Some(COLUMNS),
        PayloadKind::Matrix,
    )
};

register_payload_type!(HUE_TABLE, "hue_table");

/// `data` as a hue table payload (Python's `HueTablePayload(data)`).
///
/// # Errors
/// [`ColorError::Value`] if its shape is not 362 x 7, a value is not finite, an `n` value is
/// negative, or the `n` column does not sum to 1 within 1e-4.
pub fn new_hue_table(data: Array2<f32>) -> Result<MatrixPayload, ColorError> {
    MatrixPayload::of_type(&HUE_TABLE, data, Tags::default()).map_err(|e| ColorError::value(e.0))
}

/// A hue table's values.
///
/// # Panics
/// If `table` is not a [`HUE_TABLE`] payload: the readings take only valid tables.
fn values(table: &MatrixPayload) -> &Array2<f32> {
    assert!(
        table.payload_type().is_a(&HUE_TABLE),
        "a hue table reading takes a HueTablePayload, got {}",
        table.payload_type().class_name
    );
    table.data()
}

/// Whether `data` is a valid hue table (the check every [`HUE_TABLE`] payload passes), with Python's messages.
///
/// # Errors
/// [`ColorError::Value`] naming the first rule it breaks.
pub fn check(data: ArrayView2<'_, f32>) -> Result<(), ColorError> {
    if data.shape() != [ROWS, COLUMNS] {
        return Err(ColorError::value(format!(
            "a hue table is {ROWS} x {COLUMNS}, got shape {}",
            shape_repr(data.shape())
        )));
    }
    if !data.iter().all(|v| v.is_finite()) {
        return Err(ColorError::value("a hue table holds only finite values"));
    }
    let cells = data.column(Col::N as usize);
    if cells.iter().any(|&v| v < 0.0) {
        return Err(ColorError::value(
            "a hue table's n column holds no negative value",
        ));
    }
    let total = np::sum_by(cells.len(), |i| f64::from(cells[i]));
    if (total - 1.0).abs() > SUM_TOLERANCE {
        return Err(ColorError::value(format!(
            "a hue table's n column sums to 1, got {}",
            py_float(total)
        )));
    }
    Ok(())
}

/// A float as Python's `repr` writes it: the shortest round trip, fixed from 1e-4 up to 1e16
/// (`1.0`, `0.5`), else scientific with a two-digit exponent (`1e-05`, `1.5e+16`).
fn py_float(v: f64) -> String {
    if !v.is_finite() {
        return if v.is_nan() {
            "nan".into()
        } else if v > 0.0 {
            "inf".into()
        } else {
            "-inf".into()
        };
    }
    let sci = format!("{v:e}");
    let (mantissa, exp) = sci.split_once('e').expect("{:e} has an exponent");
    let exp: i32 = exp.parse().expect("an integer exponent");
    if (-4..16).contains(&exp) {
        let fixed = format!("{v}");
        if fixed.contains('.') {
            fixed
        } else {
            format!("{fixed}.0")
        }
    } else {
        format!(
            "{mantissa}e{}{:02}",
            if exp < 0 { '-' } else { '+' },
            exp.abs()
        )
    }
}

/// A picture's cells as the hue table reads them.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Cells {
    /// N x 3 OKLab.
    pub lab: Array2<f64>,
    /// N values: each cell's largest sRGB channel, 0..1.
    pub peak: Array1<f64>,
}

/// A picture's cells as the hue table reads them: the one reading of a picture.
///
/// `rows` are N colours of `model`. Each NaN value is read as 0, an infinite one as the largest
/// float32 (numpy's `nan_to_num`), the rows are kept inside their own model ([`crate::clamp_to_model`]),
/// and an OKLab chroma over 1 (an infinite or huge a, b or OKLCH chroma) is held to 1, hue kept.
/// `lab` is those rows in OKLab (read as they are for an OKLab picture, so an out-of-gamut cell keeps
/// its own hue), `peak` each cell's largest sRGB channel, from its linear light clipped to 0..1.
///
/// # Errors
/// [`ColorError::Value`] if `rows` does not have the model's number of columns.
pub fn read_cells_rows(model: Model, rows: ArrayView2<'_, f32>) -> Result<Cells, ColorError> {
    let mut cells = Cells::default();
    read_cells_into(model, rows, &mut cells, &mut CellScratch::default())?;
    Ok(cells)
}

/// Working arrays [`read_cells_into`] reuses.
#[derive(Debug, Clone, Default)]
pub struct CellScratch {
    clean: Array2<f32>,
    converted: Array2<f32>,
    linear: Array2<f32>,
}

/// [`read_cells_rows`] into `cells`, reusing its arrays and `scratch`: the same values,
/// allocating nothing once they have grown. On an error `cells` is unspecified.
///
/// # Errors
/// As [`read_cells_rows`].
pub fn read_cells_into(
    model: Model,
    rows: ArrayView2<'_, f32>,
    cells: &mut Cells,
    scratch: &mut CellScratch,
) -> Result<(), ColorError> {
    if rows.ncols() != model.components() {
        return Err(ColorError::value(format!(
            "{model} values are k x {}, got shape {}",
            model.components(),
            shape_repr(rows.shape())
        )));
    }
    let clean = &mut scratch.clean;
    np::fit2(clean, rows.dim());
    clean.zip_mut_with(&rows, |c, &v| {
        *c = if v.is_nan() {
            0.0
        } else if v == f32::INFINITY {
            f32::MAX
        } else if v == f32::NEG_INFINITY {
            f32::MIN
        } else {
            v
        }
    });
    for mut row in clean.rows_mut() {
        clamp_row(
            row.as_slice_mut()
                .expect("an owned array's rows are contiguous"),
            model,
        );
    }
    let lab = &mut cells.lab;
    np::fit2(lab, (rows.nrows(), 3));
    if model == Model::Oklab {
        lab.zip_mut_with(&*clean, |l, &v| *l = f64::from(v));
    } else {
        let converted = &mut scratch.converted;
        np::fit2(converted, (rows.nrows(), 3));
        crate::convert_finite_into(clean.view(), model, Model::Oklab, converted.view_mut())?;
        lab.zip_mut_with(&*converted, |l, &v| *l = f64::from(v));
    }
    let mut over_any = false;
    for mut cell in lab.rows_mut() {
        let chroma = cell[1].hypot(cell[2]);
        if chroma > CHROMA_LIMIT {
            let scale = CHROMA_LIMIT / chroma;
            cell[1] *= scale;
            cell[2] *= scale;
            over_any = true;
        }
    }
    if over_any {
        let held = &mut scratch.converted;
        np::fit2(held, (rows.nrows(), 3));
        held.zip_mut_with(&*lab, |h, &v| *h = v as f32);
        peak_light_rows_into(
            Model::Oklab,
            held.view(),
            &mut cells.peak,
            &mut scratch.linear,
        )?;
    } else {
        peak_light_rows_into(model, clean.view(), &mut cells.peak, &mut scratch.linear)?;
    }
    cells
        .peak
        .mapv_inplace(|v| np::clip(srgb_encode(v), 0.0, 1.0));
    Ok(())
}

/// A picture's cells as the hue table reads them: [`read_cells_rows`] of the payload read as a
/// colour by the one coercion rule (a plain N x 3 matrix is sRGB). For an sRGB picture `peak` is the
/// picture clipped to 0..1, NaN as 0.
///
/// # Errors
/// [`ColorError::Coercion`] if `payload` is not a matrix, or a plain matrix not 3 wide.
pub fn read_cells(payload: &Payload) -> Result<Cells, ColorError> {
    let (model, color) = crate::payloads::rows_of(payload)?;
    read_cells_rows(model, color.view())
}

/// [`read_cells`] into `cells`, reusing its arrays and `scratch` ([`read_cells_into`]).
///
/// # Errors
/// As [`read_cells`].
pub fn read_cells_of(
    payload: &Payload,
    cells: &mut Cells,
    scratch: &mut CellScratch,
) -> Result<(), ColorError> {
    let (model, color) = crate::payloads::rows_of(payload)?;
    read_cells_into(model, color.data().view(), cells, scratch)
}

/// Which cells are dark: largest sRGB channel under [`DARK_PEAK`], whatever the hue.
pub fn is_dark(peak: ArrayView1<'_, f64>) -> Array1<bool> {
    peak.mapv(dark_cell)
}

/// [`is_dark`] of one cell. `DARK_PEAK` as float32 is the limit a float32 picture's largest channel
/// was always compared with.
#[inline]
fn dark_cell(peak: f64) -> bool {
    peak < f64::from(DARK_PEAK as f32)
}

/// Which cells are coloured: not dark, with OKLCH chroma at least `min_saturation` times OKLab
/// lightness and above 0. The others that are not dark are neutral. The one cell test [`measure`]
/// and `Accent` share.
pub fn is_coloured(cells: &Cells, min_saturation: f64) -> Array1<bool> {
    Array1::from_iter((0..cells.peak.len()).map(|i| {
        coloured_cell(
            cells.peak[i],
            cells.lab[[i, 0]],
            cells.lab[[i, 1]].hypot(cells.lab[[i, 2]]),
            min_saturation,
        )
    }))
}

/// [`is_coloured`] of cell `i` alone.
pub fn is_coloured_at(cells: &Cells, i: usize, min_saturation: f64) -> bool {
    coloured_cell(
        cells.peak[i],
        cells.lab[[i, 0]],
        cells.lab[[i, 1]].hypot(cells.lab[[i, 2]]),
        min_saturation,
    )
}

#[inline]
fn coloured_cell(peak: f64, lightness: f64, chroma: f64, min_saturation: f64) -> bool {
    !dark_cell(peak) && chroma >= min_saturation * lightness && chroma > ZERO_CHROMA
}

/// The hue row a hue in turns falls in: `floor(turns * HUE_ROWS) mod HUE_ROWS`.
fn hue_bin(turns: f64) -> usize {
    Binning::new(HUE_ROWS as i64, true)
        .expect("HUE_ROWS is at least 1")
        .bin(turns)
}

/// One picture's hue table.
///
/// A cell is coloured when [`is_coloured`], in the hue bin of its hue in turns
/// (`floor(turns x 360) mod 360`); else dark when [`is_dark`]; else neutral.
///
/// # Errors
/// [`ColorError::Value`] if `cells` holds no cell.
pub fn measure(cells: &Cells, min_saturation: f64) -> Result<MatrixPayload, ColorError> {
    let mut out = Array2::<f32>::zeros((ROWS, COLUMNS));
    measure_into(
        cells,
        min_saturation,
        &mut Array2::zeros((0, 0)),
        out.view_mut(),
    )?;
    new_hue_table(out)
}

/// [`measure`]'s table into `out` (362 x 7), summed in `sums` (reused): the same values,
/// allocating nothing once `sums` has grown. A valid table, so a [`HUE_TABLE`] commit of
/// `out` passes its check.
///
/// # Errors
/// As [`measure`]; [`ColorError::Value`] if `out` is not 362 x 7.
pub fn measure_into(
    cells: &Cells,
    min_saturation: f64,
    sums: &mut Array2<f64>,
    mut out: ndarray::ArrayViewMut2<'_, f32>,
) -> Result<(), ColorError> {
    let count = cells.peak.len();
    if count == 0 {
        return Err(ColorError::value("measure takes at least one cell"));
    }
    if out.dim() != (ROWS, COLUMNS) {
        return Err(ColorError::value(format!(
            "a hue table is {ROWS} x {COLUMNS}, got shape {}",
            shape_repr(out.shape())
        )));
    }
    np::fit2(sums, (ROWS, COLUMNS));
    sums.fill(0.0);
    let table = sums;
    for i in 0..count {
        let (lightness, a, b) = (cells.lab[[i, 0]], cells.lab[[i, 1]], cells.lab[[i, 2]]);
        let chroma = a.hypot(b);
        let peak = cells.peak[i];
        let row = if coloured_cell(peak, lightness, chroma, min_saturation) {
            hue_bin(b.c_atan2(a) / (2.0 * PI))
        } else if dark_cell(peak) {
            DARK_ROW
        } else {
            NEUTRAL_ROW
        };
        let satw = if lightness > 0.0 {
            chroma * chroma / lightness
        } else {
            0.0
        };
        for (col, v) in [1.0, peak, lightness, a, b, chroma, satw]
            .into_iter()
            .enumerate()
        {
            table[[row, col]] += v;
        }
    }
    let n = count as f64;
    out.zip_mut_with(&*table, |o, &v| *o = (v / n) as f32);
    Ok(())
}

/// The parts of the three kinds of cell: (coloured, neutral, dark).
fn kinds(values: &Array2<f32>) -> [f64; 3] {
    [
        column_sum(values, Col::N, 0, HUE_ROWS),
        f64::from(values[[NEUTRAL_ROW, 0]]),
        f64::from(values[[DARK_ROW, 0]]),
    ]
}

/// numpy's sum of one column (as float64) over rows `from..to`.
fn column_sum(values: &Array2<f32>, col: Col, from: usize, to: usize) -> f64 {
    let col = col as usize;
    np::sum_by(to - from, |i| f64::from(values[[from + i, col]]))
}

/// `numerator / part`, or 0 when `part` is under `PART_EPS`.
fn part(numerator: f64, part: f64) -> f64 {
    if part >= bins::PART_EPS {
        numerator / part
    } else {
        0.0
    }
}

fn brightness_of(values: &Array2<f32>) -> f64 {
    part(
        column_sum(values, Col::Peak, 0, NEUTRAL_ROW + 1),
        1.0 - f64::from(values[[DARK_ROW, 0]]),
    )
}

/// numpy's median of float64 values: the middle value, or the mean of the middle two.
/// `sorted` is reused.
fn median(values: &[f64], sorted: &mut Vec<f64>) -> f64 {
    sorted.clear();
    sorted.extend_from_slice(values);
    sorted.sort_unstable_by(f64::total_cmp);
    let n = sorted.len();
    if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (0.0 + sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
    }
}

/// Working arrays [`distance_with`] reuses.
#[derive(Debug, Clone, Default)]
pub struct DistanceScratch {
    gap: Vec<f64>,
    sorted: Vec<f64>,
}

/// How far apart two tables are, >= 0; 0 for equal tables.
///
/// The sum of: half the L1 change of the kinds (coloured, neutral, dark parts); when both have a
/// coloured part over `PART_EPS`, the circular earth mover's distance between their hue
/// distributions in turns / 0.5, times the smaller coloured part; and the change of [`brightness`],
/// times the smaller lit part.
pub fn distance(x: &MatrixPayload, y: &MatrixPayload) -> f64 {
    distance_with(x, y, &mut DistanceScratch::default())
}

/// [`distance`], its working arrays reused: allocates nothing once they have grown.
pub fn distance_with(x: &MatrixPayload, y: &MatrixPayload, scratch: &mut DistanceScratch) -> f64 {
    let (tx, ty) = (values(x), values(y));
    let (kx, ky) = (kinds(tx), kinds(ty));
    let mut total = 0.5
        * np::sum(&[
            (kx[0] - ky[0]).abs(),
            (kx[1] - ky[1]).abs(),
            (kx[2] - ky[2]).abs(),
        ]);
    let (cx, cy) = (kx[0], ky[0]);
    if cx > bins::PART_EPS && cy > bins::PART_EPS {
        let mut acc = 0.0;
        let gap = &mut scratch.gap;
        gap.clear();
        gap.extend((0..HUE_ROWS).map(|i| {
            acc += f64::from(tx[[i, 0]]) / cx - f64::from(ty[[i, 0]]) / cy;
            acc
        }));
        let mid = median(gap, &mut scratch.sorted);
        let spread = np::sum_by(gap.len(), |i| (gap[i] - mid).abs());
        // gap is in bins (1/360 turn each): / 360 gives turns, then / 0.5 (the farthest two hues are apart)
        total += cx.min(cy) * spread / 180.0;
    }
    let (lit_x, lit_y) = (1.0 - kx[2], 1.0 - ky[2]);
    total + lit_x.min(lit_y) * (brightness_of(tx) - brightness_of(ty)).abs()
}

/// The part of the picture that is lit: 1 minus the dark row's `n`, 0..1.
pub fn lit(table: &MatrixPayload) -> f64 {
    1.0 - dark(table)
}

/// The part of the picture that is dark: the dark row's `n`, 0..1.
pub fn dark(table: &MatrixPayload) -> f64 {
    f64::from(values(table)[[DARK_ROW, 0]])
}

/// The part of the picture that is lit and neutral: the neutral row's `n`, 0..1.
pub fn neutral(table: &MatrixPayload) -> f64 {
    f64::from(values(table)[[NEUTRAL_ROW, 0]])
}

/// The part of the picture that is coloured: `n` summed over the hue rows, 0..1.
pub fn coloured(table: &MatrixPayload) -> f64 {
    column_sum(values(table), Col::N, 0, HUE_ROWS)
}

/// The lit cells' mean largest sRGB channel, 0..1; 0 when [`lit`] is under `PART_EPS`.
pub fn brightness(table: &MatrixPayload) -> f64 {
    brightness_of(values(table))
}

/// The dark cells' mean largest sRGB channel, 0..[`DARK_PEAK`]; 0 when [`dark`] is under `PART_EPS`.
pub fn dark_depth(table: &MatrixPayload) -> f64 {
    part(
        f64::from(values(table)[[DARK_ROW, Col::Peak as usize]]),
        dark(table),
    )
}

/// The coloured cells' chroma-weighted mean saturation, >= 0: the sum of `SATW` over the sum of
/// `CHROMA`, over the hue rows; 0 when the coloured part is under `PART_EPS`.
pub fn saturation(table: &MatrixPayload) -> f64 {
    let values = values(table);
    let chroma = column_sum(values, Col::Chroma, 0, HUE_ROWS);
    if column_sum(values, Col::N, 0, HUE_ROWS) < bins::PART_EPS || chroma <= 0.0 {
        return 0.0;
    }
    column_sum(values, Col::Satw, 0, HUE_ROWS) / chroma
}

/// The coloured cells' chroma share per 1/360 turn: 360 values, scaled so they sum to the coloured
/// part. All 0 when the coloured part is under `PART_EPS`.
pub fn hues(table: &MatrixPayload) -> Array1<f64> {
    let mut out = Array1::zeros(HUE_ROWS);
    hues_into(table, out.as_slice_mut().expect("contiguous"));
    out
}

/// [`hues`] into `out` (360 values).
///
/// # Panics
/// If `out` is not 360 long.
pub fn hues_into(table: &MatrixPayload, out: &mut [f64]) {
    assert_eq!(out.len(), HUE_ROWS, "hues are {HUE_ROWS} values");
    let values = values(table);
    let coloured = column_sum(values, Col::N, 0, HUE_ROWS);
    let total = column_sum(values, Col::Chroma, 0, HUE_ROWS);
    if coloured < bins::PART_EPS || total <= 0.0 {
        out.fill(0.0);
        return;
    }
    let scale = coloured / total;
    for (i, o) in out.iter_mut().enumerate() {
        *o = f64::from(values[[i, Col::Chroma as usize]]) * scale;
    }
}

/// The OKLab colour of each of k summed slots: k x 3, each at its own lightness.
///
/// `sums` row j is slot j's table rows summed (`Col` columns) and `kinds[j]` its kind. A `Range`
/// slot keeps its saturation: lightness = sum L / sum n, chroma over lightness = sum SATW / sum
/// CHROMA (1e-9 at least), hue = atan2(sum b, sum a). An `Extra` slot is the mean colour:
/// (sum L, sum a, sum b) / sum n. An `Empty` slot, and any whose sum n is 1e-9 or less, is black.
///
/// # Errors
/// [`ColorError::Value`] if `sums` is not k x 7 or `kinds` is not k long.
pub fn slot_colors(
    sums: ArrayView2<'_, f64>,
    kinds: &[bins::SlotKind],
) -> Result<Array2<f64>, ColorError> {
    let mut colors = Array2::<f64>::zeros((sums.nrows(), 3));
    slot_colors_into(sums, kinds, colors.view_mut())?;
    Ok(colors)
}

/// [`slot_colors`] into `out` (k x 3).
///
/// # Errors
/// As [`slot_colors`]; [`ColorError::Value`] if `out` is not k x 3.
pub fn slot_colors_into(
    sums: ArrayView2<'_, f64>,
    kinds: &[bins::SlotKind],
    mut colors: ndarray::ArrayViewMut2<'_, f64>,
) -> Result<(), ColorError> {
    if sums.ncols() != COLUMNS {
        return Err(ColorError::value(format!(
            "slot sums are k x {COLUMNS}, got {}",
            shape_repr(sums.shape())
        )));
    }
    if kinds.len() != sums.nrows() {
        return Err(ColorError::value(format!(
            "slot colours take one kind per row of sums: {} rows, {} kinds",
            sums.nrows(),
            kinds.len()
        )));
    }
    if colors.dim() != (sums.nrows(), 3) {
        return Err(ColorError::value(format!(
            "slot colours are k x 3, got {}",
            shape_repr(colors.shape())
        )));
    }
    colors.fill(0.0);
    for (row, (inside, kind)) in sums.rows().into_iter().zip(kinds).enumerate() {
        let cells = inside[0];
        if *kind == bins::SlotKind::Empty || cells <= NO_CELLS {
            continue;
        }
        if *kind == bins::SlotKind::Extra {
            for c in 0..3 {
                colors[[row, c]] = inside[Col::L as usize + c] / cells;
            }
            continue;
        }
        let lightness = inside[Col::L as usize] / cells;
        // Python's max(chroma, 1e-9): the first unless the second is larger (NaN kept)
        let chroma = inside[Col::Chroma as usize];
        let saturation =
            inside[Col::Satw as usize] / if NO_CELLS > chroma { NO_CELLS } else { chroma };
        let hue = inside[Col::B as usize].c_atan2(inside[Col::A as usize]);
        colors[[row, 0]] = lightness;
        colors[[row, 1]] = lightness * saturation * hue.c_cos();
        colors[[row, 2]] = lightness * saturation * hue.c_sin();
    }
    Ok(())
}
