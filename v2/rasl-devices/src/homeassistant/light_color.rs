//! A Home Assistant light's colour (pure): the colour modes a light offers (`color_modes`),
//! the colour Home Assistant sets in one of them, in Home Assistant's own units, and that
//! colour as one rasl colour in the model of its mode, unconverted.
//!
//! Owner, 2026-12-19: a colour wheel plus white temperature; "Hass should send its preferred
//! color space and be received by rasl in that same color space"; then one `color` output
//! whose model follows what Home Assistant sent. The mode-to-model table is [`ColorMode::model`].
//!
//! The messages are Home Assistant's MQTT JSON light schema
//! (<https://www.home-assistant.io/integrations/light.mqtt/#json-schema>): a command names its
//! colour in `color` (`{r, g, b}`, `{r, g, b, w}`, `{r, g, b, c, w}`, `{h, s}` or `{x, y}`),
//! `color_temp` (kelvin, with `color_temp_kelvin: true` in discovery) or `white` (white mode,
//! at that brightness); a state names `color_mode` and the colour in that mode.

use ndarray::Array2;
use rasl_color::payloads::type_of_model;
use rasl_color::{
    kelvin_to_hsbk, new_color, peak_luminance, Model, D65_XY, HSBK_MAX_KELVIN, HSBK_MIN_KELVIN,
};
use rasl_graph::NodeConfigError;
use rasl_signal::Payload;
use serde_json::{json, Map, Value};

use super::discovery::BRIGHTNESS_SCALE;
use super::light_state::{number_in, whole_in, LightPayloadError};
use crate::common::value_error;

/// Home Assistant's default warmest colour temperature (`min_kelvin`).
pub const DEFAULT_MIN_KELVIN: u32 = 2000;

/// Home Assistant's default coolest colour temperature (`max_kelvin`).
pub const DEFAULT_MAX_KELVIN: u32 = 6535;

/// The white a `color_temp` light starts at: D65's temperature, within the light's range.
const WHITE_KELVIN: u32 = 6500;

/// A colour mode of Home Assistant's that rasl offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColorMode {
    /// Red, green, blue, 0 to 255 each.
    Rgb,
    /// Red, green, blue and white, 0 to 255 each.
    Rgbw,
    /// Red, green, blue, cold white and warm white, 0 to 255 each.
    Rgbww,
    /// Hue in degrees (0 to 360) and saturation in percent (0 to 100): the colour wheel.
    Hs,
    /// CIE 1931 chromaticity x and y, 0 to 1 each.
    Xy,
    /// A white's colour temperature, in kelvin.
    ColorTemp,
    /// Plain white (a light's white channel), at the brightness the command gives. Home
    /// Assistant offers it only beside a colour mode ([`ColorMode::is_colour`]).
    White,
}

impl ColorMode {
    /// Every mode, in the order the docs list them.
    pub const ALL: [ColorMode; 7] = [
        ColorMode::Rgb,
        ColorMode::Rgbw,
        ColorMode::Rgbww,
        ColorMode::Hs,
        ColorMode::Xy,
        ColorMode::ColorTemp,
        ColorMode::White,
    ];

    /// Its name in discovery, `color_modes` and `color_mode`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rgb => "rgb",
            Self::Rgbw => "rgbw",
            Self::Rgbww => "rgbww",
            Self::Hs => "hs",
            Self::Xy => "xy",
            Self::ColorTemp => "color_temp",
            Self::White => "white",
        }
    }

    /// Whether it is a colour mode in Home Assistant's sense (rgb, rgbw, rgbww, hs, xy): the
    /// modes `white` needs one of beside it (Home Assistant's `valid_supported_color_modes`).
    pub const fn is_colour(self) -> bool {
        matches!(
            self,
            Self::Rgb | Self::Rgbw | Self::Rgbww | Self::Hs | Self::Xy
        )
    }

    /// The mode a name means; `None` for a name that is none of them.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.as_str() == name)
    }

    /// The rasl colour model a colour in this mode comes out in: `srgb`, `rgbw`, `rgbww`,
    /// `hsv`, `xyy`, `hsbk`, and `srgb` for white (sRGB's own white, 1, 1, 1).
    pub const fn model(self) -> Model {
        match self {
            Self::Rgb | Self::White => Model::Srgb,
            Self::Rgbw => Model::Rgbw,
            Self::Rgbww => Model::Rgbww,
            Self::Hs => Model::Hsv,
            Self::Xy => Model::Xyy,
            Self::ColorTemp => Model::Hsbk,
        }
    }
}

/// A colour Home Assistant set, in its mode's own units (so the echo is what it sent).
#[derive(Debug, Clone, PartialEq)]
pub enum LightColor {
    /// `color: {r, g, b}`, 0 to 255.
    Rgb([u8; 3]),
    /// `color: {r, g, b, w}`, 0 to 255.
    Rgbw([u8; 4]),
    /// `color: {r, g, b, c, w}`, 0 to 255: c the cold white, w the warm white.
    Rgbww([u8; 5]),
    /// `color: {h, s}`: hue 0 to 360 degrees, saturation 0 to 100 percent.
    Hs {
        /// Degrees, 0 to 360.
        hue: f64,
        /// Percent, 0 to 100.
        saturation: f64,
    },
    /// `color: {x, y}`, 0 to 1.
    Xy {
        /// CIE 1931 x.
        x: f64,
        /// CIE 1931 y.
        y: f64,
    },
    /// `color_temp`, kelvin.
    ColorTemp {
        /// Kelvin.
        kelvin: u32,
    },
    /// `white`: plain white; the command's value is the light's brightness.
    White,
}

impl LightColor {
    /// Its mode.
    pub const fn mode(&self) -> ColorMode {
        match self {
            Self::Rgb(_) => ColorMode::Rgb,
            Self::Rgbw(_) => ColorMode::Rgbw,
            Self::Rgbww(_) => ColorMode::Rgbww,
            Self::Hs { .. } => ColorMode::Hs,
            Self::Xy { .. } => ColorMode::Xy,
            Self::ColorTemp { .. } => ColorMode::ColorTemp,
            Self::White => ColorMode::White,
        }
    }

    /// Its components in its mode's model ([`ColorMode::model`]), unconverted: rgb, rgbw and
    /// rgbww as 0 to 1; hs as hsv (hue in turns, saturation 0 to 1, value 1, since brightness
    /// is the light's own output); xy as xyY at the largest luminance Y that chromaticity
    /// has inside sRGB ([`peak_luminance`]: its brightest sRGB channel full, as Home
    /// Assistant's `color_xy_to_RGB` makes it), so converting it keeps its hue and
    /// saturation; a colour temperature as hsbk white (hue 0, saturation 0, brightness 1,
    /// kelvin on hsbk's 0 to 1 scale, [`kelvin_to_hsbk`]); white as sRGB 1, 1, 1.
    pub fn components(&self) -> Vec<f32> {
        let unit = |v: u8| f32::from(v) / 255.0;
        match self {
            Self::Rgb(c) => c.iter().copied().map(unit).collect(),
            Self::Rgbw(c) => c.iter().copied().map(unit).collect(),
            Self::Rgbww(c) => c.iter().copied().map(unit).collect(),
            Self::Hs { hue, saturation } => vec![
                (hue / 360.0).rem_euclid(1.0) as f32,
                (saturation / 100.0) as f32,
                1.0,
            ],
            Self::Xy { x, y } => vec![*x as f32, *y as f32, peak_luminance(*x, *y) as f32],
            Self::ColorTemp { kelvin } => vec![0.0, 0.0, 1.0, kelvin_to_hsbk(f64::from(*kelvin))],
            Self::White => vec![1.0; 3],
        }
    }

    /// The colour as one row of its mode's model's own colour type (`color:srgb`,
    /// `color:hsv` ...).
    pub fn payload(&self) -> Payload {
        let model = self.mode().model();
        let row = Array2::from_shape_vec((1, model.components()), self.components())
            .expect("one row of the model's width");
        new_color(type_of_model(model), row, None)
            .expect("a model's own type takes a row of its width")
            .into()
    }

    /// Write `color_mode` and the colour, in its mode's keys, into a state message (x and y
    /// as Home Assistant sent them; white has no colour key: its brightness is the light's).
    pub fn write(&self, message: &mut Map<String, Value>) {
        message.insert("color_mode".into(), self.mode().as_str().into());
        let color = match self {
            Self::Rgb([r, g, b]) => json!({"r": r, "g": g, "b": b}),
            Self::Rgbw([r, g, b, w]) => json!({"r": r, "g": g, "b": b, "w": w}),
            Self::Rgbww([r, g, b, c, w]) => json!({"r": r, "g": g, "b": b, "c": c, "w": w}),
            Self::Hs { hue, saturation } => json!({"h": hue, "s": saturation}),
            Self::Xy { x, y } => json!({"x": x, "y": y}),
            Self::ColorTemp { kelvin } => {
                message.insert("color_temp".into(), (*kelvin).into());
                return;
            }
            Self::White => return,
        };
        message.insert("color".into(), color);
    }
}

/// A light's colour settings: the modes it offers, in order (none: a brightness-only light),
/// and its colour temperature range in kelvin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LightColors {
    modes: Vec<ColorMode>,
    min_kelvin: u32,
    max_kelvin: u32,
}

impl LightColors {
    /// A light with no colour.
    pub fn none() -> Self {
        Self {
            modes: Vec::new(),
            min_kelvin: DEFAULT_MIN_KELVIN,
            max_kelvin: DEFAULT_MAX_KELVIN,
        }
    }

    /// The colour settings `color_modes`, `min_kelvin` and `max_kelvin`, checked.
    ///
    /// # Errors
    /// [`NodeConfigError`] on `color_modes` for a name that is not a mode or is named twice,
    /// or `white` without a colour mode beside it (rgb, rgbw, rgbww, hs or xy: Home
    /// Assistant refuses it alone or with color_temp only); on `min_kelvin` or `max_kelvin`
    /// when set without `color_temp`, outside hsbk's 1500 to 9000 K, or not min below max.
    pub fn from_settings(
        names: &[String],
        min_kelvin: Option<u32>,
        max_kelvin: Option<u32>,
    ) -> Result<Self, NodeConfigError> {
        let mut modes = Vec::with_capacity(names.len());
        for name in names {
            let Some(mode) = ColorMode::parse(name) else {
                let all: Vec<&str> = ColorMode::ALL.iter().map(|m| m.as_str()).collect();
                return Err(value_error(
                    "color_modes",
                    format!("color mode '{name}' is not one of {}", all.join(", ")),
                ));
            };
            if modes.contains(&mode) {
                return Err(value_error(
                    "color_modes",
                    format!("color mode '{name}' is named twice"),
                ));
            }
            modes.push(mode);
        }
        if modes.contains(&ColorMode::White) && !modes.iter().any(|m| m.is_colour()) {
            return Err(value_error(
                "color_modes",
                "white needs a colour mode beside it (rgb, rgbw, rgbww, hs or xy): Home Assistant refuses white alone or with color_temp only",
            ));
        }
        let temp = modes.contains(&ColorMode::ColorTemp);
        let range = HSBK_MIN_KELVIN as u32..=HSBK_MAX_KELVIN as u32;
        for (setting, value) in [("min_kelvin", min_kelvin), ("max_kelvin", max_kelvin)] {
            let Some(value) = value else { continue };
            if !temp {
                return Err(value_error(
                    setting,
                    format!("{setting} needs color_temp in color_modes"),
                ));
            }
            if !range.contains(&value) {
                return Err(value_error(
                    setting,
                    format!(
                        "{setting} must be {} to {} K, the range rasl's hsbk colours hold",
                        range.start(),
                        range.end()
                    ),
                ));
            }
        }
        let colors = Self {
            modes,
            min_kelvin: min_kelvin.unwrap_or(DEFAULT_MIN_KELVIN),
            max_kelvin: max_kelvin.unwrap_or(DEFAULT_MAX_KELVIN),
        };
        if colors.min_kelvin >= colors.max_kelvin {
            return Err(value_error(
                "max_kelvin",
                format!(
                    "max_kelvin ({}) must be above min_kelvin ({})",
                    colors.max_kelvin, colors.min_kelvin
                ),
            ));
        }
        Ok(colors)
    }

    /// Whether the light has no colour (no `color_modes`).
    pub fn is_empty(&self) -> bool {
        self.modes.is_empty()
    }

    /// The modes offered, in the order written.
    pub fn modes(&self) -> &[ColorMode] {
        &self.modes
    }

    /// The warmest colour temperature, kelvin.
    pub fn min_kelvin(&self) -> u32 {
        self.min_kelvin
    }

    /// The coolest colour temperature, kelvin.
    pub fn max_kelvin(&self) -> u32 {
        self.max_kelvin
    }

    /// The colour before Home Assistant sets one: white in the first mode offered (rgb,
    /// rgbw and rgbww 255, 255, 255 with every white channel 0; hs hue 0, saturation 0; xy
    /// D65's chromaticity; a colour temperature 6500 K within the range; white); `None` for
    /// a light with no colour.
    pub fn initial(&self) -> Option<LightColor> {
        Some(match self.modes.first()? {
            ColorMode::Rgb => LightColor::Rgb([255; 3]),
            ColorMode::Rgbw => LightColor::Rgbw([255, 255, 255, 0]),
            ColorMode::Rgbww => LightColor::Rgbww([255, 255, 255, 0, 0]),
            ColorMode::Hs => LightColor::Hs {
                hue: 0.0,
                saturation: 0.0,
            },
            ColorMode::Xy => LightColor::Xy {
                x: D65_XY[0],
                y: D65_XY[1],
            },
            ColorMode::ColorTemp => LightColor::ColorTemp {
                kelvin: WHITE_KELVIN.clamp(self.min_kelvin, self.max_kelvin),
            },
            ColorMode::White => LightColor::White,
        })
    }

    /// The colour a command names (`color`, `color_temp` or `white`) and, for `white`, the
    /// brightness it carries (0 to 255, which Home Assistant sends there instead of
    /// `brightness`); `(None, None)` when it names none, and always for a light with no
    /// colour (whose commands' colours are ignored).
    ///
    /// # Errors
    /// [`LightPayloadError`] for a command naming more than one of them, a colour in a mode
    /// not offered, a `color` whose keys are no mode's, or a value out of its range (r, g, b,
    /// c, w whole 0 to 255; h 0 to 360; s 0 to 100; x and y 0 to 1; color_temp whole, min to
    /// max kelvin; white whole 0 to 255).
    pub fn read_command(
        &self,
        message: &Map<String, Value>,
    ) -> Result<(Option<LightColor>, Option<u32>), LightPayloadError> {
        if self.is_empty() {
            return Ok((None, None));
        }
        let named: Vec<&str> = ["color", "color_temp", "white"]
            .into_iter()
            .filter(|k| message.contains_key(*k))
            .collect();
        if named.len() > 1 {
            return Err(LightPayloadError(format!(
                "a command names more than one of color, color_temp and white: {}",
                named.join(", ")
            )));
        }
        if let Some(color) = message.get("color") {
            return Ok((Some(self.read_color(color)?), None));
        }
        if let Some(kelvin) = message.get("color_temp") {
            return Ok((Some(self.read_kelvin(kelvin)?), None));
        }
        if let Some(level) = message.get("white") {
            self.offered(ColorMode::White)?;
            let wire = whole_in(level, "white", 0, BRIGHTNESS_SCALE)?;
            return Ok((Some(LightColor::White), Some(wire)));
        }
        Ok((None, None))
    }

    /// The colour a retained state message records, against the settings now: the colour in
    /// its `color_mode` when that mode is still offered and the colour reads in it (a
    /// temperature still in range), else the initial colour ([`LightColors::initial`]), as
    /// an effect no longer listed becomes the first.
    pub fn restore(&self, message: &Map<String, Value>) -> Option<LightColor> {
        let recorded = message
            .get("color_mode")
            .and_then(Value::as_str)
            .and_then(ColorMode::parse)
            .filter(|mode| self.modes.contains(mode))
            .and_then(|mode| {
                let read = match mode {
                    ColorMode::ColorTemp => self.read_kelvin(message.get("color_temp")?),
                    ColorMode::White => Ok(LightColor::White),
                    _ => self.read_color(message.get("color")?),
                };
                read.ok().filter(|color| color.mode() == mode)
            });
        recorded.or_else(|| self.initial())
    }

    /// Refuse a mode the light does not offer.
    fn offered(&self, mode: ColorMode) -> Result<(), LightPayloadError> {
        if self.modes.contains(&mode) {
            return Ok(());
        }
        let offered: Vec<&str> = self.modes.iter().map(|m| m.as_str()).collect();
        Err(LightPayloadError(format!(
            "color mode {} is not one of this light's ({})",
            mode.as_str(),
            offered.join(", ")
        )))
    }

    /// `color`, its mode read from its keys: `c` (with r, g, b, w) is rgbww, `w` (with r, g,
    /// b) rgbw, `r` rgb, `h` hs, `x` xy.
    fn read_color(&self, value: &Value) -> Result<LightColor, LightPayloadError> {
        let Value::Object(color) = value else {
            return Err(LightPayloadError(format!(
                "color must be an object, got {value}"
            )));
        };
        let mode = if color.contains_key("c") {
            ColorMode::Rgbww
        } else if color.contains_key("w") {
            ColorMode::Rgbw
        } else if color.contains_key("r") {
            ColorMode::Rgb
        } else if color.contains_key("h") {
            ColorMode::Hs
        } else if color.contains_key("x") {
            ColorMode::Xy
        } else {
            return Err(LightPayloadError(format!(
                "color names no colour mode (r, g, b[, w] or r, g, b, c, w; h, s; or x, y): {value}"
            )));
        };
        self.offered(mode)?;
        let key = |k: &str| {
            color
                .get(k)
                .ok_or_else(|| LightPayloadError(format!("color.{k} is missing")))
        };
        let byte = |k: &str| -> Result<u8, LightPayloadError> {
            let v = whole_in(key(k)?, &format!("color.{k}"), 0, 255)?;
            Ok(u8::try_from(v).expect("checked 0 to 255"))
        };
        let real = |k: &str, high: f64| number_in(key(k)?, &format!("color.{k}"), 0.0, high);
        Ok(match mode {
            ColorMode::Rgb => LightColor::Rgb([byte("r")?, byte("g")?, byte("b")?]),
            ColorMode::Rgbw => LightColor::Rgbw([byte("r")?, byte("g")?, byte("b")?, byte("w")?]),
            ColorMode::Rgbww => {
                LightColor::Rgbww([byte("r")?, byte("g")?, byte("b")?, byte("c")?, byte("w")?])
            }
            ColorMode::Hs => LightColor::Hs {
                hue: real("h", 360.0)?,
                saturation: real("s", 100.0)?,
            },
            ColorMode::Xy => LightColor::Xy {
                x: real("x", 1.0)?,
                y: real("y", 1.0)?,
            },
            ColorMode::ColorTemp | ColorMode::White => {
                unreachable!("color_temp and white are not read from color")
            }
        })
    }

    /// `color_temp`, kelvin, whole and within the range.
    fn read_kelvin(&self, value: &Value) -> Result<LightColor, LightPayloadError> {
        self.offered(ColorMode::ColorTemp)?;
        let kelvin = whole_in(value, "color_temp", self.min_kelvin, self.max_kelvin)?;
        Ok(LightColor::ColorTemp { kelvin })
    }
}

#[cfg(test)]
mod tests;
