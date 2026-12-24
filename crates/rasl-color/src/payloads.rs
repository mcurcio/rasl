//! Colour payload types: the generic [`COLOR`] and one type per model, registered by name, and
//! the functions that build, convert and read them. A port of `rasl.color.base` and
//! `rasl.color.payloads`.
//!
//! A colour payload is a [`MatrixPayload`] of a colour type whose [`Tags`] name its model and
//! encoding. A model's own type (such as [`OKLAB`]) always holds that model; the generic
//! [`COLOR`] holds any model, named by its tag. Python's per-class constructors are
//! [`new_color`] and [`new_generic_color`], its `to_model` method is [`to_model`], and its
//! channel properties (`hue`, `red`, `kelvin`, ...) are [`channel`] and [`set_channel`].
//!
//! Coercion follows the one rule of `ColorPayload.coerce`: a plain matrix of the type's width
//! is read as the type's model (as sRGB for the generic type), and a generic colour is retyped
//! only into its own model's type ("convert it with a Color node" otherwise).

use std::sync::{Arc, OnceLock};

use ndarray::{Array1, Array2, ArrayView1, Axis};
use rasl_signal::{
    register_payload_type, MatrixPayload, MixError, Payload, PayloadCoercionError, PayloadError,
    PayloadKind, PayloadType, Tags, MATRIX,
};

use crate::error::ColorError;
use crate::models::Model;
use crate::{convert, convert_finite};

/// `ColorPayload`: colours of any model, named by the payload's model tag. Name `color`.
///
/// Its fixed width is 3, so a plain matrix coerces into it only when 3 wide, and is then read
/// as sRGB (an [`RGB`] payload); a generic payload of a 4-component model (rgbw, hsbk) is
/// built with [`new_generic_color`].
pub static COLOR: PayloadType = PayloadType {
    coerced_type: Some(color_coerced_type),
    mix: Some(color_mix),
    from_data: Some(color_from_data),
    ..PayloadType::plain(
        "ColorPayload",
        "color",
        Some(&MATRIX),
        Some(3),
        PayloadKind::Matrix,
    )
};

macro_rules! model_type {
    ($(#[$doc:meta])* $name:ident, $class:literal, $model:literal, $components:literal) => {
        $(#[$doc])*
        pub static $name: PayloadType = PayloadType {
            from_data: Some(model_from_data),
            model: Some($model),
            to_model: Some(convert_into),
            to_model_into: Some(convert_model_into),
            mix: Some(color_mix),
            ..PayloadType::plain(
                $class,
                "color",
                Some(&COLOR),
                Some($components),
                PayloadKind::Matrix,
            )
        };
    };
}

model_type!(
    /// `RgbColorPayload`: sRGB, 0..1. Names `color:srgb`, `color:rgb`.
    RGB, "RgbColorPayload", "srgb", 3
);
model_type!(
    /// `LinearRgbColorPayload`: linear-light sRGB primaries, 0..1. Name `color:linear`.
    LINEAR, "LinearRgbColorPayload", "linear", 3
);
model_type!(
    /// `Rec709RgbPrimeColorPayload`: Rec. 709 R'G'B' video levels (0 is code 0, 1 is code 255).
    /// Name `color:rec709_rgb_prime`.
    REC709_RGB_PRIME, "Rec709RgbPrimeColorPayload", "rec709_rgb_prime", 3
);
model_type!(
    /// `RgbwColorPayload`: sRGB plus a white channel. Name `color:rgbw`.
    RGBW, "RgbwColorPayload", "rgbw", 4
);
model_type!(
    /// `RgbwwColorPayload`: sRGB plus a cold white and a warm white channel. Name
    /// `color:rgbww`.
    RGBWW, "RgbwwColorPayload", "rgbww", 5
);
model_type!(
    /// `HslColorPayload`: hue (turns), saturation, lightness. Name `color:hsl`.
    HSL, "HslColorPayload", "hsl", 3
);
model_type!(
    /// `HsvColorPayload`: HSV over sRGB, hue (turns), saturation, value. Name `color:hsv`.
    HSV, "HsvColorPayload", "hsv", 3
);
model_type!(
    /// `XyyColorPayload`: CIE 1931 xyY, chromaticity x and y, luminance Y (1 is sRGB's white).
    /// Name `color:xyy`.
    XYY, "XyyColorPayload", "xyy", 3
);
model_type!(
    /// `OkhslColorPayload`: OkHSL hue (turns), saturation, lightness. Name `color:okhsl`.
    OKHSL, "OkhslColorPayload", "okhsl", 3
);
model_type!(
    /// `OkhsvColorPayload`: OkHSV hue (turns), saturation, value. Name `color:okhsv`.
    OKHSV, "OkhsvColorPayload", "okhsv", 3
);
model_type!(
    /// `HsbkColorPayload`: hue (turns), saturation, brightness, kelvin (0..1 over 1500 K to
    /// 9000 K). Name `color:hsbk`.
    HSBK, "HsbkColorPayload", "hsbk", 4
);
model_type!(
    /// `OklabColorPayload`: OKLab L, a, b. Name `color:oklab`.
    OKLAB, "OklabColorPayload", "oklab", 3
);
model_type!(
    /// `OklchColorPayload`: OKLCH lightness, chroma, hue (turns). Name `color:oklch`.
    OKLCH, "OklchColorPayload", "oklch", 3
);

register_payload_type!(COLOR, "color");
register_payload_type!(RGB, "color:srgb", "color:rgb");
register_payload_type!(LINEAR, "color:linear");
register_payload_type!(REC709_RGB_PRIME, "color:rec709_rgb_prime");
register_payload_type!(RGBW, "color:rgbw");
register_payload_type!(RGBWW, "color:rgbww");
register_payload_type!(HSL, "color:hsl");
register_payload_type!(HSV, "color:hsv");
register_payload_type!(XYY, "color:xyy");
register_payload_type!(OKHSL, "color:okhsl");
register_payload_type!(OKHSV, "color:okhsv");
register_payload_type!(HSBK, "color:hsbk");
register_payload_type!(OKLAB, "color:oklab");
register_payload_type!(OKLCH, "color:oklch");

/// Each model's own type, in [`Model::ALL`]'s order.
const MODEL_TYPES: [(Model, &PayloadType); 13] = [
    (Model::Hsbk, &HSBK),
    (Model::Hsl, &HSL),
    (Model::Hsv, &HSV),
    (Model::Linear, &LINEAR),
    (Model::Okhsl, &OKHSL),
    (Model::Okhsv, &OKHSV),
    (Model::Oklab, &OKLAB),
    (Model::Oklch, &OKLCH),
    (Model::Rec709RgbPrime, &REC709_RGB_PRIME),
    (Model::Rgbw, &RGBW),
    (Model::Rgbww, &RGBWW),
    (Model::Srgb, &RGB),
    (Model::Xyy, &XYY),
];

/// The named channels of the types that have them (Python's properties), by column.
const CHANNELS: [(&PayloadType, &[(&str, usize)]); 5] = [
    (
        &HSBK,
        &[
            ("hue", 0),
            ("saturation", 1),
            ("brightness", 2),
            ("kelvin", 3),
        ],
    ),
    (&RGB, &[("red", 0), ("green", 1), ("blue", 2)]),
    (&RGBW, &[("white", 3)]),
    (&RGBWW, &[("cold_white", 3), ("warm_white", 4)]),
    (&HSL, &[("hue", 0), ("saturation", 1), ("lightness", 2)]),
];

/// The type of each model's own colours.
pub fn type_of_model(model: Model) -> &'static PayloadType {
    MODEL_TYPES
        .iter()
        .find(|(m, _)| *m == model)
        .map(|(_, ty)| *ty)
        .expect("every model has a type")
}

/// The model a type holds: its own model for a model's type, `None` for [`COLOR`] (any model)
/// and for every type that is not a colour.
pub fn model_of_type(ty: &'static PayloadType) -> Option<Model> {
    MODEL_TYPES
        .iter()
        .find(|(_, t)| std::ptr::eq(*t, ty))
        .map(|(m, _)| *m)
}

/// The registered colour type of a model name, aliases taken (`rgb` is sRGB).
///
/// # Errors
/// [`ColorError::Value`] with Python's message for an unknown model.
pub fn model_type(name: &str) -> Result<&'static PayloadType, ColorError> {
    Ok(type_of_model(crate::normalize_model(name)?))
}

/// The colour type that carries what both `a` and `b` can: the one type two colours of these
/// types are blended in.
///
/// Every model of three components holds a colour and nothing else, so any of them converts
/// into a model with more (HSBK's kelvin, RGBW's white), and not back without losing that: the
/// model with more is the common one, whichever comes first. Otherwise it is `a`. Two models
/// of three components hold each other's colours, but for those outside sRGB, which only
/// OKLab, OKLCH and xyY hold. Of two that each have more (HSBK, RGBW, RGBWW) neither holds
/// the other, and converting drops `b`'s white or kelvin. [`COLOR`] counts as a model of three.
pub fn common_type(a: &'static PayloadType, b: &'static PayloadType) -> &'static PayloadType {
    if a.components == COLOR.components && b.components > a.components {
        b
    } else {
        a
    }
}

/// Whether `ty` is a colour type: [`COLOR`] or one of its descendants.
pub fn is_color(ty: &'static PayloadType) -> bool {
    ty.is_a(&COLOR)
}

/// A colour payload's model: its tag, or its type's own model. `None` if it is not a colour.
pub fn model_of(payload: &MatrixPayload) -> Option<Model> {
    if !is_color(payload.payload_type()) {
        return None;
    }
    payload
        .tags()
        .model
        .as_deref()
        .and_then(|m| m.parse().ok())
        .or_else(|| model_of_type(payload.payload_type()))
}

/// [`MixFn`](rasl_signal::MixFn) for every colour type: both colours in their model
/// ([`model_of`]; an untagged [`COLOR`] payload is sRGB, as it is read everywhere else),
/// blended by [`crate::mix_into`], so hues go the short way round as the Crossfade node
/// blends them.
///
/// # Errors
/// [`MixError::Models`] when the two colours are in different models, and
/// [`MixError::Width`] when their width is not their model's.
fn color_mix(
    a: &MatrixPayload,
    b: &MatrixPayload,
    w: f32,
    out: ndarray::ArrayViewMut2<'_, f32>,
) -> Result<(), MixError> {
    let (ma, mb) = (
        model_of(a).unwrap_or(Model::Srgb),
        model_of(b).unwrap_or(Model::Srgb),
    );
    if ma != mb {
        return Err(MixError::Models {
            a: ma.name(),
            b: mb.name(),
        });
    }
    if ma.components() != a.channels() {
        return Err(MixError::Width {
            model: ma.name(),
            width: ma.components(),
            columns: a.channels(),
        });
    }
    // Shapes and width are checked, so this cannot refuse
    crate::mix_into(a.data().view(), b.data().view(), w, Some(ma), out).map_err(|_| {
        MixError::Width {
            model: ma.name(),
            width: ma.components(),
            columns: a.channels(),
        }
    })
}

/// The encoding label a type's constructor gives when none is named: `hsbk`, `linear` and
/// `rec709_rgb_prime` for those models' types, else `srgb`.
pub fn default_encoding(ty: &'static PayloadType) -> &'static str {
    match model_of_type(ty) {
        Some(Model::Hsbk) => "hsbk",
        Some(Model::Linear) => "linear",
        Some(Model::Rec709RgbPrime) => "rec709_rgb_prime",
        _ => "srgb",
    }
}

/// A model's labels with `encoding`. The labels of every model with each encoding a type
/// gives by default, or a model's own name, are made once and shared (an `Arc` handle each:
/// nothing allocates); any other encoding makes new ones.
pub fn tags(model: Model, encoding: &str) -> Tags {
    static SHARED: OnceLock<Vec<(Model, &'static str, Tags)>> = OnceLock::new();
    let shared = SHARED.get_or_init(|| {
        let mut encodings = vec!["srgb", "hsbk", "linear", "rec709_rgb_prime"];
        for m in Model::ALL {
            if !encodings.contains(&m.name()) {
                encodings.push(m.name());
            }
        }
        Model::ALL
            .iter()
            .flat_map(|&m| encodings.iter().map(move |&e| (m, e, new_tags(m, e))))
            .collect()
    });
    shared
        .iter()
        .find(|(m, e, _)| *m == model && *e == encoding)
        .map_or_else(|| new_tags(model, encoding), |(_, _, t)| t.clone())
}

fn new_tags(model: Model, encoding: &str) -> Tags {
    Tags {
        model: Some(Arc::from(model.name())),
        encoding: Some(Arc::from(encoding)),
    }
}

/// `data` as elements of `components` columns (Python's `_coerce_component_shape`): kept when
/// it already has them, a single column regrouped into elements, anything else refused.
fn shaped(
    class_name: &str,
    data: Array2<f32>,
    components: usize,
) -> Result<Array2<f32>, ColorError> {
    let (rows, channels) = data.dim();
    if channels == components {
        return Ok(data);
    }
    if channels == 1 {
        if rows % components != 0 {
            return Err(ColorError::value(format!(
                "{class_name} cannot reshape data with {rows} rows into {components}-component elements"
            )));
        }
        let flat: Vec<f32> = data.into_iter().collect();
        return Ok(
            Array2::from_shape_vec((rows / components, components), flat)
                .expect("rows divide into elements"),
        );
    }
    Err(ColorError::value(format!(
        "{class_name} expects data with {components} components per element, got {channels}"
    )))
}

/// A payload of a model's own colour type `ty` over `data`, labelled with `encoding` (the
/// type's own, [`default_encoding`], when `None`). A single column is regrouped into elements.
///
/// # Errors
/// [`ColorError::Type`] if `ty` is not a model's own type (the generic [`COLOR`] takes
/// [`new_generic_color`]); [`ColorError::Value`] if `data` has neither the model's width nor
/// one column of whole elements.
pub fn new_color(
    ty: &'static PayloadType,
    data: Array2<f32>,
    encoding: Option<&str>,
) -> Result<MatrixPayload, ColorError> {
    let Some(model) = model_of_type(ty) else {
        return Err(ColorError::type_error(if std::ptr::eq(ty, &COLOR) {
            "a ColorPayload names its model: build it with new_generic_color".to_string()
        } else {
            format!("{} is not a colour model's type", ty.class_name)
        }));
    };
    let data = shaped(ty.class_name, data, model.components())?;
    let encoding = encoding.unwrap_or(default_encoding(ty));
    MatrixPayload::of_type(ty, data, tags(model, encoding)).map_err(|e| ColorError::value(e.0))
}

/// A generic [`COLOR`] payload of `model` over `data` (Python's `ColorPayload(data, model,
/// encoding)`), labelled with `encoding` (`srgb` when `None`). Its width is the model's.
///
/// # Errors
/// [`ColorError::Value`] if `data` has neither the model's width nor one column of whole
/// elements.
pub fn new_generic_color(
    model: Model,
    data: Array2<f32>,
    encoding: Option<&str>,
) -> Result<MatrixPayload, ColorError> {
    let data = shaped(COLOR.class_name, data, model.components())?;
    MatrixPayload::of_type(&COLOR, data, tags(model, encoding.unwrap_or("srgb")))
        .map_err(|e| ColorError::value(e.0))
}

/// What the generic type's coercion makes of `other`: a colour keeps its type, anything else
/// is read as sRGB.
fn color_coerced_type(
    ty: &'static PayloadType,
    other: &'static PayloadType,
) -> &'static PayloadType {
    if other.is_a(&COLOR) {
        ty
    } else {
        &RGB
    }
}

/// A colour payload converted into the model of `target` (the contract's `ToModelFn`): [`to_model`].
fn convert_into(
    target: &'static PayloadType,
    color: &MatrixPayload,
) -> Result<MatrixPayload, PayloadError> {
    to_model(color, target).map_err(|e| PayloadError(e.message().to_string()))
}

/// [`convert_into`] into `out` (the contract's `ToModelIntoFn`): `None` when [`to_model`]
/// would hand `color` back as it is, else `out` resized to k x the target's width and filled
/// with [`crate::convert_into`] (the conversion [`to_model`] makes), and the target's tags.
fn convert_model_into(
    target: &'static PayloadType,
    color: &MatrixPayload,
    out: &mut Array2<f32>,
) -> Result<Option<Tags>, PayloadError> {
    let error = |e: ColorError| PayloadError(e.message().to_string());
    let target_model = target_model(target, "ColorPayload.to_model()").map_err(error)?;
    let Some(model) = model_of(color) else {
        return Err(error(ColorError::type_error(format!(
            "to_model converts colours, not a {}",
            color.payload_type().class_name
        ))));
    };
    if model == target_model && color.payload_type().is_a(target) {
        return Ok(None);
    }
    let shape = (color.count(), target_model.components());
    if out.dim() != shape {
        let (mut values, _) = std::mem::take(out).into_raw_vec_and_offset();
        values.resize(shape.0 * shape.1, 0.0);
        *out = Array2::from_shape_vec(shape, values).expect("sized above");
    }
    crate::convert_into(color.view(), model, target_model, out.view_mut()).map_err(error)?;
    Ok(Some(tags(target_model, default_encoding(target))))
}

/// The generic type from bare data: an sRGB payload, the one reading of a plain matrix as a
/// colour.
fn color_from_data(
    _ty: &'static PayloadType,
    matrix: &MatrixPayload,
) -> Result<Payload, PayloadCoercionError> {
    model_from_data(&RGB, matrix)
}

/// A model's type from a matrix: a generic colour of this model, or a plain matrix, retyped
/// over the same data; a colour of another model refused.
fn model_from_data(
    ty: &'static PayloadType,
    matrix: &MatrixPayload,
) -> Result<Payload, PayloadCoercionError> {
    let model = model_of_type(ty).expect("a model's own type");
    if let Some(other) = model_of(matrix) {
        if other != model {
            return Err(PayloadCoercionError::new(format!(
                "{} of model {other} cannot be made a {} ({model}): convert it with a Color node",
                matrix.payload_type().class_name,
                ty.class_name
            )));
        }
    }
    let retyped = matrix
        .retyped(ty)
        .map_err(|e| PayloadCoercionError::new(e.0))?;
    Ok(Payload::Matrix(
        retyped.with_tags(tags(model, default_encoding(ty))),
    ))
}

/// A payload read as a colour by the one coercion rule (`ColorPayload.coerce`): a colour as
/// it is, a plain k x 3 matrix as sRGB.
///
/// # Errors
/// [`ColorError::Coercion`] if it is not a matrix, or a plain matrix not 3 wide.
pub fn coerce_color(payload: &Payload) -> Result<MatrixPayload, ColorError> {
    match COLOR.coerce(payload)? {
        Payload::Matrix(m) => Ok(m),
        Payload::Counter(_) => unreachable!("a colour type makes matrices"),
    }
}

/// A colour payload converted to `target`'s model (Python's `ColorPayload.to_model`): itself
/// when it already is a `target` payload, else converted into a new `target` payload with
/// `target`'s encoding.
///
/// # Errors
/// [`ColorError::Type`] if `target` is the generic [`COLOR`] (it names no model) or not a
/// colour type, or `color` is not a colour.
pub fn to_model(
    color: &MatrixPayload,
    target: &'static PayloadType,
) -> Result<MatrixPayload, ColorError> {
    let target_model = target_model(target, "ColorPayload.to_model()")?;
    let Some(model) = model_of(color) else {
        return Err(ColorError::type_error(format!(
            "to_model converts colours, not a {}",
            color.payload_type().class_name
        )));
    };
    if model == target_model && color.payload_type().is_a(target) {
        return Ok(color.clone());
    }
    let converted = convert(color.view(), model, target_model)?;
    new_color(target, converted, None)
}

fn target_model(target: &'static PayloadType, what: &str) -> Result<Model, ColorError> {
    if std::ptr::eq(target, &COLOR) {
        return Err(ColorError::type_error(format!(
            "{what} requires a concrete ColorPayload subclass"
        )));
    }
    model_of_type(target).ok_or_else(|| {
        ColorError::type_error(format!(
            "{what} target must be a colour model's type, got {}",
            target.class_name
        ))
    })
}

/// The colours of `payload` as a `target` payload: what a node that converts on its input side
/// calls (Python's `as_model`).
///
/// The payload is read as a colour by the one coercion rule ([`coerce_color`]: a plain k x 3
/// matrix is sRGB). One already of type `target` is returned as it is (sharing its data); a
/// generic colour of `target`'s model is retyped over the same data. Any other is converted: a
/// row holding NaN or inf is converted as 0 and given back as NaN, so no conversion sees a
/// non-finite value. The encoding label is not kept.
///
/// # Errors
/// [`ColorError::Type`] if `target` is the generic [`COLOR`]; [`ColorError::Coercion`] if
/// `payload` is not a matrix, or a plain matrix not 3 wide.
pub fn as_model(
    payload: &Payload,
    target: &'static PayloadType,
) -> Result<MatrixPayload, ColorError> {
    if std::ptr::eq(target, &COLOR) {
        return Err(ColorError::type_error(
            "as_model needs a concrete colour type (one model), not ColorPayload",
        ));
    }
    let target_model = target_model(target, "as_model")?;
    let color = coerce_color(payload)?;
    if color.payload_type().is_a(target) {
        return Ok(color);
    }
    let model = model_of(&color).expect("a coerced colour has a model");
    let finite = color.data().iter().all(|v| v.is_finite());
    if model == target_model && finite {
        return Ok(color
            .retyped(target)
            .map_err(|e| ColorError::value(e.0))?
            .with_tags(tags(target_model, default_encoding(target))));
    }
    let converted = convert_finite(color.view(), model, target_model)?;
    new_color(target, converted, None)
}

/// The data [`as_model`] gives for `payload` as `target`'s colours, read without building a
/// payload: the payload's own rows when they need no conversion, else converted into
/// `scratch` (resized only when it must grow) and read from there. The same values, bit for
/// bit, and the same errors. A payload that is neither a colour nor a plain matrix takes
/// [`as_model`] itself (which allocates).
///
/// # Errors
/// As [`as_model`].
pub fn as_model_rows<'a>(
    payload: &'a Payload,
    target: &'static PayloadType,
    scratch: &'a mut Array2<f32>,
) -> Result<ndarray::ArrayView2<'a, f32>, ColorError> {
    let target_model = target_model(target, "as_model")?;
    let read = payload.as_matrix().and_then(|m| {
        let ty = m.payload_type();
        if is_color(ty) {
            Some((m, ty, model_of(m).expect("a colour has a model")))
        } else if std::ptr::eq(ty, &MATRIX) && m.channels() == 3 {
            // A plain k x 3 matrix is an sRGB colour (coerce_color)
            Some((m, &RGB, Model::Srgb))
        } else {
            None
        }
    });
    let Some((matrix, ty, model)) = read else {
        let converted = as_model(payload, target)?;
        let data = converted.data();
        if scratch.dim() != data.dim() {
            *scratch = Array2::zeros(data.dim());
        }
        scratch.assign(data);
        return Ok(scratch.view());
    };
    let as_is =
        ty.is_a(target) || (model == target_model && matrix.data().iter().all(|v| v.is_finite()));
    if as_is {
        return Ok(matrix.data().view());
    }
    let shape = (matrix.count(), target_model.components());
    if scratch.dim() != shape {
        let (mut values, _) = std::mem::take(scratch).into_raw_vec_and_offset();
        values.resize(shape.0 * shape.1, 0.0);
        *scratch = Array2::from_shape_vec(shape, values).expect("sized above");
    }
    convert::convert_rows_into(
        matrix.data().view(),
        model,
        target_model,
        scratch.view_mut(),
        true,
    )?;
    Ok(scratch.view())
}

/// The colours of `payload` as rows of `target`'s model, k x the model's width: the data of
/// [`as_model`] (Python's `color_rows`).
///
/// # Errors
/// As [`as_model`].
pub fn color_rows(
    payload: &Payload,
    target: &'static PayloadType,
) -> Result<Array2<f32>, ColorError> {
    Ok(as_model(payload, target)?.data().clone())
}

fn channel_index(payload: &MatrixPayload, name: &str) -> Option<usize> {
    let ty = payload.payload_type();
    CHANNELS
        .iter()
        .find(|(t, _)| std::ptr::eq(*t, ty))
        .and_then(|(_, names)| names.iter().find(|(n, _)| *n == name))
        .map(|(_, i)| *i)
}

/// One named component of every element (Python's `hue`, `red`, `kelvin`, ... properties):
/// `None` if the payload's type has no channel of that name. Only the types with named
/// properties in Python have them: hsbk (hue, saturation, brightness, kelvin), sRGB (red,
/// green, blue), rgbw (white) and HSL (hue, saturation, lightness).
pub fn channel<'a>(payload: &'a MatrixPayload, name: &str) -> Option<ArrayView1<'a, f32>> {
    channel_index(payload, name).map(|i| payload.data().index_axis(Axis(1), i))
}

/// What [`set_channel`] writes: one value for every element, or one per element.
#[derive(Debug, Clone, Copy)]
pub enum ChannelValue<'a> {
    /// The same value for every element.
    All(f32),
    /// One value per element.
    PerElement(&'a [f32]),
}

/// Sets one named component of every element (Python's property setters); the payload's data
/// is copied first if another payload shares it.
///
/// # Errors
/// [`ColorError::Type`] if the payload's type has no channel of that name;
/// [`ColorError::Value`] if a per-element value list is not one per element.
pub fn set_channel(
    payload: &mut MatrixPayload,
    name: &str,
    value: ChannelValue<'_>,
) -> Result<(), ColorError> {
    let Some(index) = channel_index(payload, name) else {
        return Err(ColorError::type_error(format!(
            "{} has no channel {name:?}",
            payload.payload_type().class_name
        )));
    };
    let count = payload.count();
    let values = match value {
        ChannelValue::All(v) => Array1::from_elem(count, v),
        ChannelValue::PerElement(v) if v.len() == count => Array1::from(v.to_vec()),
        ChannelValue::PerElement(v) => {
            return Err(ColorError::value(format!(
                "could not broadcast input array from shape ({},) into shape ({count},)",
                v.len()
            )))
        }
    };
    payload
        .data_mut()
        .index_axis_mut(Axis(1), index)
        .assign(&values);
    Ok(())
}

/// A colour payload's rows as a view, with its model.
///
/// # Errors
/// [`ColorError::Coercion`] as [`coerce_color`].
pub(crate) fn rows_of(payload: &Payload) -> Result<(Model, MatrixPayload), ColorError> {
    let color = coerce_color(payload)?;
    let model = model_of(&color).expect("a coerced colour has a model");
    Ok((model, color))
}
