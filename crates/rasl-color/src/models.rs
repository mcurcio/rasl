//! The color models rasl knows, by name: their components, each one's range, and which are hue angles.
//!
//! [`Model::columns`] is the one home of these facts. Conversions keep their results inside it
//! ([`clamp_to_model`]), and nodes ask it which columns are hue angles ([`Model::hue_columns`]), how far
//! one colour is from another with each hue taken the short way round the wheel ([`difference`]),
//! and how to put hue angles back on the wheel ([`wrap_hues`]). Port of `rasl/color/models.py`.

use std::fmt;
use std::str::FromStr;

use ndarray::{Array2, ArrayView2, ArrayViewMut2, Zip};

use crate::error::{shape_repr, ColorError};
use crate::np;

/// One component (one column) of a color model.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Component {
    /// What the column holds, such as `"L"` or `"hue"`.
    pub name: &'static str,
    /// The smallest value it takes; `-inf` when it has no lower limit.
    pub low: f64,
    /// The largest value it takes; `inf` when it has no upper limit.
    pub high: f64,
    /// True for a hue angle in turns: 0 to 1 round the wheel, where 1 is 0 again (`low` 0, `high` 1).
    pub hue: bool,
}

const fn unit(name: &'static str) -> Component {
    Component {
        name,
        low: 0.0,
        high: 1.0,
        hue: false,
    }
}

const HUE: Component = Component {
    name: "hue",
    low: 0.0,
    high: 1.0,
    hue: true,
};
const RGB: [Component; 3] = [unit("red"), unit("green"), unit("blue")];
const RGBW: [Component; 4] = [unit("red"), unit("green"), unit("blue"), unit("white")];
const RGBWW: [Component; 5] = [
    unit("red"),
    unit("green"),
    unit("blue"),
    unit("cold_white"),
    unit("warm_white"),
];
const HSL: [Component; 3] = [HUE, unit("saturation"), unit("lightness")];
const HSV: [Component; 3] = [HUE, unit("saturation"), unit("value")];
const XYY: [Component; 3] = [unit("x"), unit("y"), unit("Y")];
const HSBK: [Component; 4] = [HUE, unit("saturation"), unit("brightness"), unit("kelvin")];
const OKLAB: [Component; 3] = [
    unit("L"),
    Component {
        name: "a",
        low: f64::NEG_INFINITY,
        high: f64::INFINITY,
        hue: false,
    },
    Component {
        name: "b",
        low: f64::NEG_INFINITY,
        high: f64::INFINITY,
        hue: false,
    },
];
const OKLCH: [Component; 3] = [
    unit("L"),
    Component {
        name: "C",
        low: 0.0,
        high: f64::INFINITY,
        hue: false,
    },
    HUE,
];

/// The most components any model has (RGBWW's 5).
pub const MAX_COMPONENTS: usize = 5;

/// A color model, by its canonical name.
///
/// Every component runs from 0 to 1 (xyY's Y too: sRGB's white is 1) except OKLab's a and b (signed, no limit) and OKLCH's chroma
/// (0 and up). Hue angles are in turns (0..1), never degrees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Model {
    /// Gamma-encoded sRGB (what `rgb` means).
    Srgb,
    /// Linear-light sRGB.
    Linear,
    /// Rec. 709 R′G′B′ at video levels (0..1 is code 0..255, active range 16..235).
    Rec709RgbPrime,
    /// sRGB plus a white channel.
    Rgbw,
    /// sRGB plus a cold white and a warm white channel.
    Rgbww,
    /// HSL over sRGB.
    Hsl,
    /// HSV over sRGB: hue (turns), saturation and value, as a colour wheel gives them.
    Hsv,
    /// CIE 1931 xyY: chromaticity x and y, and relative luminance Y (1 is sRGB's white, D65).
    Xyy,
    /// Björn Ottosson's Okhsl.
    Okhsl,
    /// Björn Ottosson's Okhsv.
    Okhsv,
    /// Hue, saturation, brightness and kelvin (LIFX).
    Hsbk,
    /// OKLab.
    Oklab,
    /// OKLCH.
    Oklch,
}

impl Model {
    /// Every model, sorted by name (Python's `sorted(MODELS)`).
    pub const ALL: [Model; 13] = [
        Model::Hsbk,
        Model::Hsl,
        Model::Hsv,
        Model::Linear,
        Model::Okhsl,
        Model::Okhsv,
        Model::Oklab,
        Model::Oklch,
        Model::Rec709RgbPrime,
        Model::Rgbw,
        Model::Rgbww,
        Model::Srgb,
        Model::Xyy,
    ];

    /// The canonical name, such as `"srgb"` or `"rec709_rgb_prime"`.
    pub const fn name(self) -> &'static str {
        match self {
            Model::Srgb => "srgb",
            Model::Linear => "linear",
            Model::Rec709RgbPrime => "rec709_rgb_prime",
            Model::Rgbw => "rgbw",
            Model::Rgbww => "rgbww",
            Model::Hsl => "hsl",
            Model::Hsv => "hsv",
            Model::Xyy => "xyy",
            Model::Okhsl => "okhsl",
            Model::Okhsv => "okhsv",
            Model::Hsbk => "hsbk",
            Model::Oklab => "oklab",
            Model::Oklch => "oklch",
        }
    }

    /// The model's components in column order.
    pub const fn columns(self) -> &'static [Component] {
        match self {
            Model::Srgb | Model::Linear | Model::Rec709RgbPrime => &RGB,
            Model::Rgbw => &RGBW,
            Model::Rgbww => &RGBWW,
            Model::Hsl => &HSL,
            Model::Okhsl => &HSL,
            Model::Okhsv | Model::Hsv => &HSV,
            Model::Xyy => &XYY,
            Model::Hsbk => &HSBK,
            Model::Oklab => &OKLAB,
            Model::Oklch => &OKLCH,
        }
    }

    /// Components per element: 5 for RGBWW, 4 for RGBW and HSBK, else 3.
    pub const fn components(self) -> usize {
        self.columns().len()
    }

    /// The columns that hold a hue angle in turns, in order: `[0]` for HSL, HSV, Okhsl, Okhsv and HSBK,
    /// `[2]` for OKLCH, none for the rest.
    pub const fn hue_columns(self) -> &'static [usize] {
        match self {
            Model::Hsl | Model::Hsv | Model::Okhsl | Model::Okhsv | Model::Hsbk => &[0],
            Model::Oklch => &[2],
            _ => &[],
        }
    }

    /// How far the colour in `row` is from a gray, 0 for a gray, for a model with a hue; `None`
    /// for one without. HSL's saturation says nothing near black and white, nor HSV's near
    /// black, so it counts for less there: this is roughly the spread of the colour's RGB values.
    fn colourfulness(self, row: ndarray::ArrayView1<'_, f32>) -> Option<f32> {
        match self {
            Model::Hsl | Model::Okhsl => Some(row[1] * (1.0 - (2.0 * row[2] - 1.0).abs())),
            Model::Hsv | Model::Okhsv | Model::Hsbk => Some(row[1] * row[2]),
            Model::Oklch => Some(row[1]),
            _ => None,
        }
    }

    pub(crate) fn is_hue(self, column: usize) -> bool {
        self.hue_columns().contains(&column)
    }
}

impl fmt::Display for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Model {
    type Err = ColorError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        normalize_model(name)
    }
}

/// The model a name means, aliases resolved.
///
/// Lower-cases the name: `rgb` is `srgb` (RGB as people write it: color pickers, web colors and video
/// are sRGB-encoded); `linear_rgb` and `linearrgb` are `linear`; `rec709`, `rec709_rgb` and `rec709rgb`
/// are `rec709_rgb_prime`.
///
/// # Errors
/// [`ColorError::Value`] (`Unknown color model: ...`) for any other name.
pub fn normalize_model(name: &str) -> Result<Model, ColorError> {
    // A canonical name, as tags hold them, is found without allocating (mixing on the show
    // thread reads a colour's model tag)
    if let Some(&model) = Model::ALL.iter().find(|m| m.name() == name) {
        return Ok(model);
    }
    let lower = name.to_lowercase();
    let model = match lower.as_str() {
        "rgb" | "srgb" => Model::Srgb,
        "linear" | "linear_rgb" | "linearrgb" => Model::Linear,
        "rec709" | "rec709_rgb" | "rec709rgb" | "rec709_rgb_prime" => Model::Rec709RgbPrime,
        "rgbw" => Model::Rgbw,
        "rgbww" => Model::Rgbww,
        "hsl" => Model::Hsl,
        "hsv" => Model::Hsv,
        "xyy" => Model::Xyy,
        "okhsl" => Model::Okhsl,
        "okhsv" => Model::Okhsv,
        "hsbk" => Model::Hsbk,
        "oklab" => Model::Oklab,
        "oklch" => Model::Oklch,
        _ => {
            let names: Vec<String> = Model::ALL
                .iter()
                .map(|m| format!("'{}'", m.name()))
                .collect();
            return Err(ColorError::value(format!(
                "Unknown color model: {lower}. Supported: [{}]",
                names.join(", ")
            )));
        }
    };
    Ok(model)
}

/// The hue columns of the model named `name` (an alias is fine).
///
/// # Errors
/// [`ColorError::Value`] for an unknown name.
pub fn hue_columns(name: &str) -> Result<&'static [usize], ColorError> {
    Ok(normalize_model(name)?.hue_columns())
}

/// `x` wrapped into 0 up to, not including, 1 (float32, as `wrap_hues` computes it): one
/// value of a hue column.
#[inline]
pub fn wrap_hue(x: f32) -> f32 {
    let h = np::rem(x, 1.0);
    if h >= 1.0 {
        0.0
    } else {
        h
    }
}

/// One row (already float32) kept inside `model`'s range, in place: hue columns wrapped, the rest clipped.
pub(crate) fn clamp_row(row: &mut [f32], model: Model) {
    for (i, (value, col)) in row.iter_mut().zip(model.columns()).enumerate() {
        let v = if model.is_hue(i) {
            wrap_hue(*value)
        } else {
            *value
        };
        *value = np::clip(v, col.low as f32, col.high as f32);
    }
}

/// `data` (k x the model's components) kept inside the model's range, as a new array.
///
/// A hue column is wrapped into 0..1 (1.25 turns becomes 0.25, -0.25 becomes 0.75); every other column
/// is clipped to its range, so OKLab's a and b are never clipped and OKLCH's chroma only below 0. NaN
/// stays NaN.
///
/// # Errors
/// [`ColorError::Value`] if `data` does not have the model's number of columns.
pub fn clamp_to_model(data: ArrayView2<'_, f32>, model: Model) -> Result<Array2<f32>, ColorError> {
    let n = model.components();
    if data.ncols() != n {
        return Err(ColorError::value(format!(
            "{model} values are k x {n}, got shape {}",
            shape_repr(data.shape())
        )));
    }
    let mut out = data.to_owned();
    for mut row in out.rows_mut() {
        clamp_row(
            row.as_slice_mut()
                .expect("an owned array's rows are contiguous"),
            model,
        );
    }
    Ok(out)
}

/// [`clamp_to_model`] in place: `data` kept inside `model`'s range where it is, allocating
/// nothing; the same values, bit for bit.
///
/// # Errors
/// As [`clamp_to_model`]; `data` is then unchanged.
pub fn clamp_to_model_in_place(
    mut data: ArrayViewMut2<'_, f32>,
    model: Model,
) -> Result<(), ColorError> {
    let n = model.components();
    if data.ncols() != n {
        return Err(ColorError::value(format!(
            "{model} values are k x {n}, got shape {}",
            shape_repr(data.shape())
        )));
    }
    let mut row = [0.0_f32; MAX_COMPONENTS];
    for mut target in data.rows_mut() {
        for (r, v) in row.iter_mut().zip(target.iter()) {
            *r = *v;
        }
        clamp_row(&mut row[..n], model);
        for (t, r) in target.iter_mut().zip(&row[..n]) {
            *t = *r;
        }
    }
    Ok(())
}

/// One element of [`difference`]: `to - from` in column `column`, the short way round when
/// that column is one of `model`'s hues. The same number, bit for bit.
#[inline]
pub fn difference_at(to: f32, from: f32, model: Option<Model>, column: usize) -> f32 {
    let plain = to - from;
    match model {
        Some(m) if m.is_hue(column) => np::rem(plain + 0.5, 1.0) - 0.5,
        _ => plain,
    }
}

fn check_width(model: Option<Model>, width: usize) -> Result<(), ColorError> {
    match model {
        Some(m) if m.components() != width => Err(ColorError::value(format!(
            "{m} values are k x {}, got {width} columns",
            m.components()
        ))),
        _ => Ok(()),
    }
}

/// `to - from` column by column, with each hue column of `model` taken the short way round.
///
/// A hue column gives `((to - from + 0.5) mod 1) - 0.5` turns, in -0.5..0.5 (exactly half a turn gives
/// -0.5); every other column, and every column when `model` is `None`, the plain difference. NaN stays
/// NaN. One row broadcasts against many, as numpy does.
///
/// # Errors
/// [`ColorError::Value`] if the widths differ from the model's, or the row counts do not broadcast.
pub fn difference(
    to: ArrayView2<'_, f32>,
    from: ArrayView2<'_, f32>,
    model: Option<Model>,
) -> Result<Array2<f32>, ColorError> {
    let rows = broadcast_len(to.nrows(), from.nrows())
        .ok_or_else(|| broadcast_error(to.shape(), from.shape()))?;
    let cols = broadcast_len(to.ncols(), from.ncols())
        .ok_or_else(|| broadcast_error(to.shape(), from.shape()))?;
    check_width(model, cols)?;
    let a = to.broadcast((rows, cols)).expect("checked above");
    let b = from.broadcast((rows, cols)).expect("checked above");
    let mut delta = Array2::<f32>::zeros((rows, cols));
    Zip::indexed(&mut delta)
        .and(&a)
        .and(&b)
        .for_each(|(_, j), d, &x, &y| {
            let plain = x - y;
            *d = match model {
                Some(m) if m.is_hue(j) => np::rem(plain + 0.5, 1.0) - 0.5,
                _ => plain,
            };
        });
    Ok(delta)
}

/// The most [`Model::colourfulness`] a gray has. An 8-bit gray converted from another model keeps
/// up to 4.35e-4 of rounding; the least colourful 8-bit colour that is not a gray has 4.55e-4.
const GRAY: f32 = 4.5e-4;

/// `from` moved `w` of the way to `to`, written into `out`: hue columns of `model` go the
/// short way round the wheel and are wrapped into 0 up to 1, every other column (and every
/// column when `model` is `None`) blends linearly. Nothing is broadcast or allocated. NaN stays
/// NaN, except in the hue of a gray.
///
/// A gray has no hue, whatever its hue column holds, so on the way
/// between a gray and a colour the colour's hue holds: a blue that fades to white pales, and does
/// not pass through the hues between blue and the white's stored 0. At `w` 0 and 1 the result is
/// `from` and `to`, their hues included. Other than that, the numbers are those of
/// `wrap_hues(from + difference(to, from, model) * w, model)`, bit for bit.
///
/// # Errors
/// [`ColorError::Value`] if the three arrays differ in shape or do not have the model's
/// number of columns (the message allocates; the check before it does not).
pub fn mix_into(
    from: ArrayView2<'_, f32>,
    to: ArrayView2<'_, f32>,
    w: f32,
    model: Option<Model>,
    mut out: ArrayViewMut2<'_, f32>,
) -> Result<(), ColorError> {
    if from.shape() != to.shape() || from.shape() != out.shape() {
        return Err(ColorError::value(format!(
            "cannot mix {} with {} into {}",
            shape_repr(from.shape()),
            shape_repr(to.shape()),
            shape_repr(out.shape())
        )));
    }
    check_width(model, from.ncols())?;
    let under_way = w > 0.0 && w < 1.0;
    Zip::indexed(&mut out)
        .and(&from)
        .and(&to)
        .for_each(|(i, j), o, &y, &x| {
            let plain = x - y;
            *o = match model {
                Some(m) if m.is_hue(j) => {
                    let gray = |side: &ArrayView2<'_, f32>| {
                        under_way && m.colourfulness(side.row(i)).is_some_and(|c| c <= GRAY)
                    };
                    match (gray(&from), gray(&to)) {
                        (false, true) => wrap_hue(y),
                        (true, false) => wrap_hue(x),
                        _ => wrap_hue(y + (np::rem(plain + 0.5, 1.0) - 0.5) * w),
                    }
                }
                _ => y + plain * w,
            };
        });
    Ok(())
}

/// `data` with each hue column of `model` wrapped into 0 up to, not including, 1 (1.25 turns becomes
/// 0.25; a tiny negative hue that float32 rounds to 1 becomes 0), as a new array; every other column,
/// and every column when `model` is `None`, unchanged (nothing clipped). NaN stays NaN.
///
/// # Errors
/// [`ColorError::Value`] if `data` does not have the model's number of columns.
pub fn wrap_hues(
    data: ArrayView2<'_, f32>,
    model: Option<Model>,
) -> Result<Array2<f32>, ColorError> {
    check_width(model, data.ncols())?;
    let mut out = data.to_owned();
    if let Some(m) = model {
        for &j in m.hue_columns() {
            out.column_mut(j).mapv_inplace(wrap_hue);
        }
    }
    Ok(out)
}

/// [`wrap_hues`] in place: `data`'s hue columns of `model` wrapped where they are,
/// allocating nothing; the same values, bit for bit.
///
/// # Errors
/// As [`wrap_hues`]; `data` is then unchanged.
pub fn wrap_hues_in_place(
    mut data: ArrayViewMut2<'_, f32>,
    model: Option<Model>,
) -> Result<(), ColorError> {
    check_width(model, data.ncols())?;
    if let Some(m) = model {
        for &j in m.hue_columns() {
            data.column_mut(j).mapv_inplace(wrap_hue);
        }
    }
    Ok(())
}

fn broadcast_len(a: usize, b: usize) -> Option<usize> {
    match (a, b) {
        _ if a == b => Some(a),
        (1, n) | (n, 1) => Some(n),
        _ => None,
    }
}

fn broadcast_error(a: &[usize], b: &[usize]) -> ColorError {
    ColorError::value(format!(
        "operands could not be broadcast together with shapes {} {}",
        shape_repr(a),
        shape_repr(b)
    ))
}
