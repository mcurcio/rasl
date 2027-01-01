//! Typed quantities for node settings: [`Duration`], [`Frequency`] and [`DataSize`].
//!
//! A node declares a setting with one of these types and
//! reads a typed value; config text is parsed and checked once, when the config loads.
//! Each type accepts only its own kind of unit, so a config cannot say one thing and mean
//! another:
//!
//! - [`Duration`]: a number with a time unit (`50ms`, `2s`, `1.5min`). A bare number is
//!   refused: it does not say what it counts.
//! - [`Frequency`]: a number of hertz, bare or with `hz` or `fps` (`30`, `20hz`, `30fps`).
//! - [`DataSize`]: a number with a size unit (`500MB`, `10GB`, `2GiB`).
//!
//! Python reads units through pint, which also takes arithmetic (`2*s`) and every unit pint
//! knows. This port takes a number, optional spaces, and one unit from [`TIME_UNITS`] or
//! [`FREQUENCY_UNITS`]; every value in the shipped configs and tests is of that form.

use std::cmp::Ordering;
use std::fmt;

/// The time units a [`Duration`] is written in, lower case, with their length in seconds.
pub const TIME_UNITS: &[(&str, f64)] = &[
    ("ns", 1e-9),
    ("nanosecond", 1e-9),
    ("nanoseconds", 1e-9),
    ("us", 1e-6),
    ("µs", 1e-6),
    ("microsecond", 1e-6),
    ("microseconds", 1e-6),
    ("ms", 1e-3),
    ("millisecond", 1e-3),
    ("milliseconds", 1e-3),
    ("s", 1.0),
    ("sec", 1.0),
    ("second", 1.0),
    ("seconds", 1.0),
    ("min", 60.0),
    ("minute", 60.0),
    ("minutes", 60.0),
    ("h", 3600.0),
    ("hr", 3600.0),
    ("hour", 3600.0),
    ("hours", 3600.0),
    ("d", 86400.0),
    ("day", 86400.0),
    ("days", 86400.0),
];

/// The frequency units a [`Frequency`] is written in, lower case, with their size in hertz.
pub const FREQUENCY_UNITS: &[(&str, f64)] = &[
    ("hz", 1.0),
    ("hertz", 1.0),
    ("fps", 1.0),
    ("khz", 1000.0),
    ("kilohertz", 1000.0),
];

/// Common units of other quantities that Python's unit library reads (so it says "neither a
/// time nor a frequency" for them rather than that it cannot read the text).
const OTHER_UNITS: &[&str] = &[
    "m", "meter", "meters", "metre", "cm", "mm", "km", "um", "nm", "in", "inch", "ft", "foot",
    "feet", "mi", "g", "gram", "grams", "kg", "mg", "l", "liter", "litre", "ml", "v", "volt",
    "volts", "a", "amp", "ampere", "w", "watt", "watts", "kw", "j", "joule", "n", "newton", "pa",
    "k", "kelvin", "deg", "degree", "degrees", "rad", "radian", "radians", "percent", "byte",
    "bytes", "bit", "bits",
];

/// A setting's value that is not a valid quantity. The message is the one Python gives.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct UnitError(pub String);

/// What a written value turned out to be.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Parsed {
    /// Seconds.
    Time(f64),
    /// Hertz.
    Frequency(f64),
    /// A bare number.
    Number(f64),
}

/// Python's `repr()` of a string: single quotes, or double quotes when the text holds a
/// single quote and no double one.
pub fn py_repr_str(text: &str) -> String {
    if text.contains('\'') && !text.contains('"') {
        format!("\"{text}\"")
    } else {
        format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

/// Python's `f"{value:g}"`: six significant digits, no trailing zeros, an exponent below
/// 1e-4 and from 1e6.
pub fn fmt_g(value: f64) -> String {
    if value.is_nan() {
        return "nan".into();
    }
    if value.is_infinite() {
        return if value > 0.0 {
            "inf".into()
        } else {
            "-inf".into()
        };
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0".into()
        } else {
            "0".into()
        };
    }
    const PRECISION: i32 = 6;
    // The exponent after rounding to PRECISION significant digits.
    let sci = format!("{:.*e}", (PRECISION - 1) as usize, value);
    let (mantissa, exp) = sci.split_once('e').expect("formatted with an exponent");
    let exp: i32 = exp.parse().expect("an integer exponent");
    if !(-4..PRECISION).contains(&exp) {
        let mantissa = strip_zeros(mantissa);
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{mantissa}e{sign}{:02}", exp.abs())
    } else {
        let decimals = (PRECISION - 1 - exp).max(0) as usize;
        strip_zeros(&format!("{value:.decimals$}"))
    }
}

fn strip_zeros(text: &str) -> String {
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        text.to_string()
    }
}

/// Split `text` (already trimmed and lower case) into a number and a unit word.
fn split_number(text: &str) -> Option<(f64, &str)> {
    let end = text
        .char_indices()
        .find(|&(i, c)| {
            !(c.is_ascii_digit()
                || c == '.'
                || ((c == '+' || c == '-') && (i == 0 || matches!(text.as_bytes()[i - 1], b'e')))
                || (c == 'e'
                    && i > 0
                    && text[i + 1..]
                        .starts_with(|n: char| n.is_ascii_digit() || n == '-' || n == '+')))
        })
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    let number: f64 = text[..end].parse().ok()?;
    Some((number, text[end..].trim_start()))
}

fn parse(text: &str) -> Result<Parsed, UnitError> {
    let cleaned = text.trim().to_lowercase();
    let unreadable = || {
        UnitError(format!(
            "cannot read {} as a number with a unit",
            py_repr_str(text)
        ))
    };
    let (number, unit) = split_number(&cleaned).ok_or_else(unreadable)?;
    if unit.is_empty() {
        return Ok(Parsed::Number(number));
    }
    if let Some((_, scale)) = TIME_UNITS.iter().find(|(name, _)| *name == unit) {
        return Ok(Parsed::Time(number * scale));
    }
    if let Some((_, scale)) = FREQUENCY_UNITS.iter().find(|(name, _)| *name == unit) {
        return Ok(Parsed::Frequency(number * scale));
    }
    if OTHER_UNITS.contains(&unit) {
        return Err(UnitError(format!(
            "{} is neither a time nor a frequency",
            py_repr_str(text)
        )));
    }
    Err(unreadable())
}

/// A value as a config writes it: text, or a bare number.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Written<'a> {
    /// Text such as `"50ms"`.
    Text(&'a str),
    /// A bare number such as `30`.
    Number(f64),
}

impl<'a> From<&'a str> for Written<'a> {
    fn from(text: &'a str) -> Self {
        Written::Text(text)
    }
}

impl From<f64> for Written<'_> {
    fn from(number: f64) -> Self {
        Written::Number(number)
    }
}

/// A length of time, in seconds; zero or more.
///
/// Written as a number with a time unit: `50ms`, `2s`, `1.5min`. Zero is allowed (many
/// settings read it as "off"); a negative time is not. Compared and hashed by value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Duration(f64);

impl Duration {
    /// Parse a written duration.
    ///
    /// # Errors
    /// [`UnitError`], with Python's message, if the value is a bare number, a frequency,
    /// negative, or not a number with a time unit.
    pub fn parse<'a>(written: impl Into<Written<'a>>) -> Result<Self, UnitError> {
        let seconds = match written.into() {
            Written::Number(n) => {
                let shown = fmt_g(n);
                return Err(UnitError(format!(
                    "a duration needs a unit, such as {shown}ms or {shown}s (got {shown})"
                )));
            }
            Written::Text(text) => match parse(text)? {
                Parsed::Number(n) => {
                    let shown = fmt_g(n);
                    return Err(UnitError(format!(
                        "a duration needs a unit, such as {shown}ms or {shown}s (got {})",
                        py_repr_str(text)
                    )));
                }
                Parsed::Frequency(_) => {
                    return Err(UnitError(format!(
                        "a duration takes a time, such as 50ms or 2s, not a frequency (got {})",
                        py_repr_str(text)
                    )));
                }
                Parsed::Time(s) => {
                    if !s.is_finite() || s < 0.0 {
                        return Err(UnitError(format!(
                            "a duration cannot be negative (got {})",
                            py_repr_str(text)
                        )));
                    }
                    s
                }
            },
        };
        Ok(Duration(seconds + 0.0)) // -0.0 is 0.0, so Eq, Hash and Ord agree
    }

    /// A duration of `seconds`.
    ///
    /// # Errors
    /// [`UnitError`] if `seconds` is negative or not finite.
    pub fn from_seconds(seconds: f64) -> Result<Self, UnitError> {
        if !seconds.is_finite() || seconds < 0.0 {
            return Err(UnitError(format!(
                "a duration cannot be negative (got {})",
                py_float_repr(seconds)
            )));
        }
        Ok(Duration(seconds + 0.0)) // -0.0 is 0.0, so Eq, Hash and Ord agree
    }

    /// The duration in seconds.
    pub fn seconds(self) -> f64 {
        self.0
    }

    /// The duration in milliseconds.
    pub fn milliseconds(self) -> f64 {
        self.0 * 1000.0
    }

    /// False for a zero duration (Python's `bool(duration)`).
    pub fn is_nonzero(self) -> bool {
        self.0 > 0.0
    }
}

impl fmt::Display for Duration {
    /// `0s` and lengths of a second or more in seconds, shorter ones in milliseconds.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 == 0.0 || self.0 >= 1.0 {
            write!(f, "{}s", fmt_g(self.0))
        } else {
            write!(f, "{}ms", fmt_g(self.0 * 1000.0))
        }
    }
}

/// The units a [`DataSize`] is written in, lower case, with their length in bytes: the decimal
/// ones disks are sold in, and the binary ones.
pub const SIZE_UNITS: &[(&str, u64)] = &[
    ("kb", 1_000),
    ("mb", 1_000_000),
    ("gb", 1_000_000_000),
    ("tb", 1_000_000_000_000),
    ("kib", 1 << 10),
    ("mib", 1 << 20),
    ("gib", 1 << 30),
    ("tib", 1 << 40),
];

/// An amount of data, in bytes; positive.
///
/// Written as a number with a size unit ([`SIZE_UNITS`]), in any case: `500MB`, `1.5GB`, `2GiB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DataSize(u64);

impl DataSize {
    /// Parse a written size, rounded to whole bytes.
    ///
    /// # Errors
    /// [`UnitError`] if the value is a bare number, is not a number with a size unit, or is less
    /// than one byte.
    pub fn parse<'a>(written: impl Into<Written<'a>>) -> Result<Self, UnitError> {
        let text = match written.into() {
            Written::Number(n) => {
                let shown = fmt_g(n);
                return Err(UnitError(format!(
                    "a size needs a unit, such as {shown}MB or {shown}GB (got {shown})"
                )));
            }
            Written::Text(text) => text,
        };
        let cleaned = text.trim().to_lowercase();
        let bytes = split_number(&cleaned)
            .and_then(|(number, unit)| {
                let (_, scale) = SIZE_UNITS.iter().find(|(name, _)| *name == unit)?;
                #[allow(clippy::cast_precision_loss)]
                Some(number * *scale as f64)
            })
            .ok_or_else(|| {
                UnitError(format!(
                    "a size is a number with a unit, such as 500MB or 10GB (got {})",
                    py_repr_str(text)
                ))
            })?;
        #[allow(clippy::cast_precision_loss)]
        if !(1.0..=i64::MAX as f64).contains(&bytes) {
            return Err(UnitError(format!(
                "a size must be positive and below 8 EiB (got {})",
                py_repr_str(text)
            )));
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Ok(Self(bytes.round() as u64))
    }

    /// The size in bytes.
    pub fn bytes(self) -> u64 {
        self.0
    }
}

impl fmt::Display for DataSize {
    /// In the largest decimal unit it is at least one of (`1.5GB`); bytes below that.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let unit = SIZE_UNITS[..4].iter().rev().find(|(_, n)| self.0 >= *n);
        match unit {
            #[allow(clippy::cast_precision_loss)]
            Some((name, n)) => {
                write!(f, "{}{}", self.0 as f64 / *n as f64, name.to_uppercase())
            }
            None => write!(f, "{} bytes", self.0),
        }
    }
}

/// How often something happens, in hertz; positive.
///
/// Written as a number of hertz, bare or with `hz` or `fps`: `30`, `20hz`, `30fps`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frequency(f64);

impl Frequency {
    /// Parse a written frequency.
    ///
    /// # Errors
    /// [`UnitError`], with Python's message, if the value is a time, not positive, or not
    /// a number of hertz.
    pub fn parse<'a>(written: impl Into<Written<'a>>) -> Result<Self, UnitError> {
        let written = written.into();
        let hz = match written {
            Written::Number(n) => n,
            Written::Text(text) => match parse(text)? {
                Parsed::Time(_) => {
                    return Err(UnitError(format!(
                        "a frequency takes a number of hertz, such as 30, 30hz or 30fps, not a time (got {})",
                        py_repr_str(text)
                    )));
                }
                Parsed::Frequency(hz) | Parsed::Number(hz) => hz,
            },
        };
        if !hz.is_finite() || hz <= 0.0 {
            let shown = match written {
                Written::Text(text) => text.to_string(),
                Written::Number(n) => py_number_repr(n),
            };
            return Err(UnitError(format!(
                "a frequency must be positive (got {shown})"
            )));
        }
        Ok(Frequency(hz))
    }

    /// A frequency of `hz` hertz.
    ///
    /// # Errors
    /// [`UnitError`] if `hz` is not positive or not finite.
    pub fn from_hz(hz: f64) -> Result<Self, UnitError> {
        if !hz.is_finite() || hz <= 0.0 {
            return Err(UnitError(format!(
                "a frequency must be positive (got {})",
                py_float_repr(hz)
            )));
        }
        Ok(Frequency(hz))
    }

    /// The frequency in hertz.
    pub fn hz(self) -> f64 {
        self.0
    }

    /// The time one cycle takes.
    pub fn period(self) -> Duration {
        Duration(1.0 / self.0)
    }
}

impl fmt::Display for Frequency {
    /// The hertz with `hz`: `2.5hz`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}hz", fmt_g(self.0))
    }
}

impl Eq for Duration {}
impl Eq for Frequency {}

impl PartialOrd for Duration {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialOrd for Frequency {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Duration {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

impl Ord for Frequency {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

impl std::hash::Hash for Duration {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.to_bits().hash(state);
    }
}

impl std::hash::Hash for Frequency {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.to_bits().hash(state);
    }
}

/// Python's `repr()` of a float: the shortest text that reads back, with `.0` on whole
/// numbers and an exponent from 1e16 or below 1e-4.
pub fn py_float_repr(value: f64) -> String {
    if value.is_nan() {
        return "nan".into();
    }
    if value.is_infinite() {
        return if value > 0.0 {
            "inf".into()
        } else {
            "-inf".into()
        };
    }
    let abs = value.abs();
    if abs != 0.0 && !(1e-4..1e16).contains(&abs) {
        let text = format!("{value:e}");
        let (mantissa, exp) = text.split_once('e').expect("an exponent");
        let exp: i32 = exp.parse().expect("an integer exponent");
        let sign = if exp < 0 { '-' } else { '+' };
        return format!("{mantissa}e{sign}{:02}", exp.abs());
    }
    let text = format!("{value}");
    if text.contains('.') {
        text
    } else {
        format!("{text}.0")
    }
}

/// Python's `repr()` of a number a config wrote: an integer without `.0` when it is whole
/// and was written as an integer is not knowable here, so whole numbers print as integers.
fn py_number_repr(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e16 {
        format!("{}", value as i64)
    } else {
        py_float_repr(value)
    }
}

/// Config values arrive as text or a bare number; both types write back out as text.
mod serde_impls {
    use super::{DataSize, Duration, Frequency, Written};
    use serde::de::{self, Deserializer, Visitor};
    use serde::{Deserialize, Serialize, Serializer};
    use std::fmt;

    struct WrittenVisitor<T>(
        fn(Written<'_>) -> Result<T, super::UnitError>,
        &'static str,
        fn(&str) -> String,
    );

    impl<'de, T> Visitor<'de> for WrittenVisitor<T> {
        type Value = T;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.1)
        }
        fn visit_str<E: de::Error>(self, v: &str) -> Result<T, E> {
            (self.0)(Written::Text(v)).map_err(E::custom)
        }
        fn visit_f64<E: de::Error>(self, v: f64) -> Result<T, E> {
            (self.0)(Written::Number(v)).map_err(E::custom)
        }
        fn visit_i64<E: de::Error>(self, v: i64) -> Result<T, E> {
            (self.0)(Written::Number(v as f64)).map_err(E::custom)
        }
        fn visit_u64<E: de::Error>(self, v: u64) -> Result<T, E> {
            (self.0)(Written::Number(v as f64)).map_err(E::custom)
        }
        // Python's message for a value of another type, with its repr
        fn visit_bool<E: de::Error>(self, v: bool) -> Result<T, E> {
            Err(E::custom((self.2)(if v { "True" } else { "False" })))
        }
        fn visit_unit<E: de::Error>(self) -> Result<T, E> {
            Err(E::custom((self.2)("None")))
        }
        fn visit_seq<A: de::SeqAccess<'de>>(self, _: A) -> Result<T, A::Error> {
            Err(de::Error::custom((self.2)("[...]")))
        }
        fn visit_map<A: de::MapAccess<'de>>(self, _: A) -> Result<T, A::Error> {
            Err(de::Error::custom((self.2)("{...}")))
        }
    }

    impl<'de> Deserialize<'de> for Duration {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            d.deserialize_any(WrittenVisitor(
                |w: Written<'_>| Duration::parse(w),
                "a number with a time unit",
                |repr| format!("a duration is written as a number with a time unit, such as 50ms (got {repr})"),
            ))
        }
    }

    impl<'de> Deserialize<'de> for Frequency {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            d.deserialize_any(WrittenVisitor(
                |w: Written<'_>| Frequency::parse(w),
                "a number of hertz",
                |repr| {
                    format!(
                        "a frequency is a number of hertz, such as 30, 30hz or 30fps (got {repr})"
                    )
                },
            ))
        }
    }

    impl<'de> Deserialize<'de> for DataSize {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            d.deserialize_any(WrittenVisitor(
                |w: Written<'_>| DataSize::parse(w),
                "a number with a size unit",
                |repr| {
                    format!("a size is a number with a unit, such as 500MB or 10GB (got {repr})")
                },
            ))
        }
    }

    impl Serialize for Duration {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            s.serialize_str(&self.to_string())
        }
    }

    impl Serialize for Frequency {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            s.serialize_str(&self.to_string())
        }
    }
}

/// JSON schemas as Python's pydantic writes them for these types.
mod schema_impls {
    use super::{DataSize, Duration, Frequency};
    use schemars::gen::SchemaGenerator;
    use schemars::schema::Schema;
    use schemars::JsonSchema;

    fn from_json(value: serde_json::Value) -> Schema {
        serde_json::from_value(value).expect("a valid schema")
    }

    impl JsonSchema for Duration {
        fn schema_name() -> String {
            "Duration".into()
        }
        fn is_referenceable() -> bool {
            false
        }
        fn json_schema(_: &mut SchemaGenerator) -> Schema {
            from_json(serde_json::json!({
                "type": "string",
                "format": "rasl-duration",
                "description": "A number with a time unit",
                "examples": ["50ms", "2s", "1.5min"]
            }))
        }
    }

    impl JsonSchema for DataSize {
        fn schema_name() -> String {
            "DataSize".into()
        }
        fn is_referenceable() -> bool {
            false
        }
        fn json_schema(_: &mut SchemaGenerator) -> Schema {
            from_json(serde_json::json!({
                "type": "string",
                "format": "rasl-data-size",
                "description": "A number with a size unit",
                "examples": ["500MB", "10GB", "2GiB"]
            }))
        }
    }

    impl JsonSchema for Frequency {
        fn schema_name() -> String {
            "Frequency".into()
        }
        fn is_referenceable() -> bool {
            false
        }
        fn json_schema(_: &mut SchemaGenerator) -> Schema {
            from_json(serde_json::json!({
                "anyOf": [{"type": "number", "exclusiveMinimum": 0}, {"type": "string", "format": "rasl-frequency"}],
                "description": "A number of hertz, bare or with hz or fps",
                "examples": [30, "20hz", "30fps"]
            }))
        }
    }
}

#[cfg(test)]
mod tests;
