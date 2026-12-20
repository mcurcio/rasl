//! Payload types: static descriptors in a single-parent tree, the registry of type names,
//! and the [`Payload`] value a frame carries. A port of `signal/payload.py` and
//! `signal/registry.py`.
//!
//! Python models payload types as classes; a port of a type takes its subclasses, and a
//! more general type is retyped ("coerced") into a more specific one implicitly (owner,
//! 2026-11-16). Here a type is a `&'static PayloadType`: identity is the address, the
//! chain is [`PayloadType::parent`], and the per-class overrides are function pointers.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::OnceLock;

use crate::counter::RollingCounter;
use crate::matrix::{MatrixPayload, Tags};

/// What kind of value a payload type's instances are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadKind {
    /// The abstract base (`FramePayload`): no instances.
    Abstract,
    /// Numeric rows: a [`MatrixPayload`].
    Matrix,
    /// A wrapping count: a [`RollingCounter`].
    Counter,
}

/// A payload that cannot be built: data of the wrong shape or values for its type.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct PayloadError(pub String);

/// A payload that cannot be retyped as the more specific type a port takes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct PayloadCoercionError {
    /// Python's message.
    pub message: String,
    /// For a width mismatch, the columns the payload has.
    pub supplied: Option<usize>,
    /// For a width mismatch, the components the type takes.
    pub takes: Option<usize>,
}

impl PayloadCoercionError {
    /// An error with a message and no widths.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            supplied: None,
            takes: None,
        }
    }
}

/// Builds a payload of a type from bare matrix data, for coercion (Python's `_from_data`).
pub type FromDataFn =
    fn(&'static PayloadType, &MatrixPayload) -> Result<Payload, PayloadCoercionError>;
/// Whether a type takes another by retyping it (Python's `coerces_from`).
pub type CoercesFromFn = fn(&'static PayloadType, &'static PayloadType) -> bool;
/// The type coercion makes of another (Python's `coerced_type`).
pub type CoercedTypeFn = fn(&'static PayloadType, &'static PayloadType) -> &'static PayloadType;
/// Checks and normalises data for a type at construction (`BoolPayload` maps values to 0/1).
pub type ValidateFn =
    fn(&'static PayloadType, &mut ndarray::Array2<f32>) -> Result<(), PayloadError>;
/// Whether ports of a type accept another as it is (Python's `is_compatible_with`).
pub type CompatibleFn = fn(&'static PayloadType, &'static PayloadType) -> bool;
/// Converts a payload of another type of the family into `target` (a colour into another
/// model): [`PayloadType::to_model`].
pub type ToModelFn =
    fn(target: &'static PayloadType, &MatrixPayload) -> Result<MatrixPayload, PayloadError>;
/// [`ToModelFn`] into a caller's array, for a hot path that must not allocate:
/// `Ok(None)` when the payload is already the target's (as [`ToModelFn`] would hand it back
/// as it is; `out` is untouched); else `out` is resized to the converted shape (its memory
/// reused when it fits) and filled, and the tags of the converted payload are returned.
/// The same values as [`ToModelFn`], bit for bit: [`PayloadType::to_model_into`].
pub type ToModelIntoFn = fn(
    target: &'static PayloadType,
    &MatrixPayload,
    out: &mut ndarray::Array2<f32>,
) -> Result<Option<Tags>, PayloadError>;
/// Mixes two payloads of one type into a buffer: [`PayloadType::mix_into`] has the rules.
/// Called only with `a`, `b` and `out` of one shape, and both payloads of the type.
pub type MixFn = fn(
    a: &MatrixPayload,
    b: &MatrixPayload,
    w: f32,
    out: ndarray::ArrayViewMut2<'_, f32>,
) -> Result<(), MixError>;

/// Two payloads that [`PayloadType::mix_into`] cannot mix. Building one allocates nothing,
/// so a caller on the show thread can refuse a mix and fall back to a cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MixError {
    /// A payload is not of the type mixing it.
    #[error("cannot mix a {a} with a {b} as a {with}")]
    Types {
        /// The first payload's type.
        a: &'static str,
        /// The second payload's type.
        b: &'static str,
        /// The type asked to mix them.
        with: &'static str,
    },
    /// The payloads, or the buffer, differ in shape (rows x columns).
    #[error("cannot mix a {a:?} payload with a {b:?} one into a {out:?} buffer")]
    Shapes {
        /// The first payload's shape.
        a: [usize; 2],
        /// The second payload's shape.
        b: [usize; 2],
        /// The buffer's shape.
        out: [usize; 2],
    },
    /// The payloads hold their values in different models (colours tagged `hsl` and
    /// `oklab`): mixing them needs a conversion first.
    #[error("cannot mix {a} values with {b} values")]
    Models {
        /// The first payload's model.
        a: &'static str,
        /// The second payload's model.
        b: &'static str,
    },
    /// The payloads' width is not their model's (an `hsl` colour that is not 3 wide).
    /// Payloads built by the constructors never are.
    #[error("{model} values are {width} wide, got {columns} columns")]
    Width {
        /// The model.
        model: &'static str,
        /// The model's width.
        width: usize,
        /// The payloads' width.
        columns: usize,
    },
}

/// [`MixFn`] for values that blend linearly: `out = a + (b - a) * w`, element by element,
/// in `f32` and in that order (the Crossfade node's arithmetic). NaN stays NaN.
pub fn mix_linear(
    a: &MatrixPayload,
    b: &MatrixPayload,
    w: f32,
    mut out: ndarray::ArrayViewMut2<'_, f32>,
) -> Result<(), MixError> {
    ndarray::Zip::from(&mut out)
        .and(a.data())
        .and(b.data())
        .for_each(|o, &x, &y| *o = x + (y - x) * w);
    Ok(())
}

/// A payload type: Python's payload class, as data.
///
/// Declare one as a `static` and register its names with [`register_payload_type!`].
/// Two types are the same type only if they are the same `static` ([`PartialEq`] compares
/// addresses).
pub struct PayloadType {
    /// The Python class name (`MatrixPayload`, `RgbColorPayload`): what messages and
    /// `describe()` print.
    pub class_name: &'static str,
    /// The domain (`matrix`, `bool`, `color`).
    pub domain: &'static str,
    /// The more general type this one specialises; `None` only for [`FRAME_PAYLOAD`].
    pub parent: Option<&'static PayloadType>,
    /// Columns per element every instance has, or `None` for any width.
    pub components: Option<usize>,
    /// What its instances are.
    pub kind: PayloadKind,
    /// Overrides [`PayloadType::coerces_from`]'s default (a strict ancestor).
    pub coerces_from: Option<CoercesFromFn>,
    /// Overrides [`PayloadType::coerced_type`]'s default (this type).
    pub coerced_type: Option<CoercedTypeFn>,
    /// Overrides building this type from bare data (default: retype the data).
    pub from_data: Option<FromDataFn>,
    /// Checks or normalises data at construction.
    pub validate: Option<ValidateFn>,
    /// Overrides [`PayloadType::is_compatible_with`]'s default (a descendant or itself).
    pub is_compatible_with: Option<CompatibleFn>,
    /// The model this type holds its values in (Python's `model_name`: `srgb`, `hsv`), or
    /// `None` for a type that is not tied to one.
    pub model: Option<&'static str>,
    /// How a payload of another type of the family converts into this one (a colour into
    /// this model), or `None` if none does. Set by the crate that declares the type, so a
    /// port that needs a conversion is checked when the graph is built.
    pub to_model: Option<ToModelFn>,
    /// [`PayloadType::to_model`] into a reused array: set beside it by a crate whose
    /// conversions run on the real-time thread (input ports with a device model). `None`
    /// falls back to `to_model`, which allocates.
    pub to_model_into: Option<ToModelIntoFn>,
    /// How two payloads of this type blend ([`PayloadType::mix_into`]), or `None` for a type
    /// whose values do not blend (a mask, a table, discrete values), which switches from
    /// one payload to the other halfway. Not inherited: a type declares its own.
    pub mix: Option<MixFn>,
}

impl PayloadType {
    /// A type with no overrides: the base for a `static` declaration with `..`.
    pub const fn plain(
        class_name: &'static str,
        domain: &'static str,
        parent: Option<&'static PayloadType>,
        components: Option<usize>,
        kind: PayloadKind,
    ) -> Self {
        Self {
            class_name,
            domain,
            parent,
            components,
            kind,
            coerces_from: None,
            coerced_type: None,
            from_data: None,
            validate: None,
            is_compatible_with: None,
            model: None,
            to_model: None,
            to_model_into: None,
            mix: None,
        }
    }

    /// Write `a` moved `w` of the way towards `b` into `out`, for `w` from 0 to 1 (other
    /// values are not checked and extrapolate). `w = 0` gives `a`; `w = 1` gives `b` to
    /// within rounding, so a fade that has ended uses `b` itself. The
    /// type's [`PayloadType::mix`] does the blend; a type without one copies `a` while `w`
    /// is under 0.5 and `b` from 0.5 on (a NaN weight gives `b`).
    ///
    /// `out` holds numbers only. They are in `a`'s type and tags (for a colour, `a`'s
    /// model), which `b` shares whenever the mix succeeds, so a caller publishes them under
    /// `a`'s type and tags, as the Crossfade node keeps `input0`'s.
    ///
    /// Mixing is for matrix payloads ([`Payload::as_matrix`]); a caller holding another
    /// kind (a [`COUNTER`]) has nothing to blend and cuts from one to the other.
    ///
    /// For the show thread: it allocates, locks and frees nothing, and neither does a
    /// refusal, provided any model tag is a canonical name (`srgb`, `oklch`), which every
    /// constructor writes. `out` is a buffer the caller sized beforehand.
    ///
    /// # Errors
    /// [`MixError::Types`] unless both payloads are of exactly this type,
    /// [`MixError::Shapes`] unless `a`, `b` and `out` have one shape, and what the type's
    /// own blend refuses ([`MixError::Models`] for colours of two models, [`MixError::Width`]
    /// for a colour whose width is not its model's). Two types are refused even when one
    /// could be read as the other (an `HSL` payload and a `COLOR` tagged `hsl`): converting
    /// would allocate.
    pub fn mix_into(
        &'static self,
        a: &MatrixPayload,
        b: &MatrixPayload,
        w: f32,
        mut out: ndarray::ArrayViewMut2<'_, f32>,
    ) -> Result<(), MixError> {
        if !std::ptr::eq(a.payload_type(), self) || !std::ptr::eq(b.payload_type(), self) {
            return Err(MixError::Types {
                a: a.payload_type().class_name,
                b: b.payload_type().class_name,
                with: self.class_name,
            });
        }
        let shape = |d: &[usize]| [d[0], d[1]];
        let (sa, sb, so) = (
            shape(a.data().shape()),
            shape(b.data().shape()),
            shape(out.shape()),
        );
        if sa != sb || sa != so {
            return Err(MixError::Shapes {
                a: sa,
                b: sb,
                out: so,
            });
        }
        match self.mix {
            Some(mix) => mix(a, b, w, out),
            None => {
                out.assign(if w < 0.5 { a.data() } else { b.data() });
                Ok(())
            }
        }
    }

    /// Whether `self` is `other` or one of its descendants (Python's `issubclass(self, other)`).
    pub fn is_a(&'static self, other: &'static PayloadType) -> bool {
        let mut current = Some(self);
        while let Some(ty) = current {
            if std::ptr::eq(ty, other) {
                return true;
            }
            current = ty.parent;
        }
        false
    }

    /// The chain from this type up to [`FRAME_PAYLOAD`], this type first.
    pub fn ancestry(&'static self) -> impl Iterator<Item = &'static PayloadType> {
        std::iter::successors(Some(self), |ty| ty.parent)
    }

    /// Whether a port of this type takes `other` by retyping it, with no converter node:
    /// by default when `other` is a strict ancestor of this type.
    pub fn coerces_from(&'static self, other: &'static PayloadType) -> bool {
        match self.coerces_from {
            Some(f) => f(self, other),
            None => default_coerces_from(self, other),
        }
    }

    /// The type [`PayloadType::coerce`] makes of a payload of type `other`: by default this one.
    pub fn coerced_type(&'static self, other: &'static PayloadType) -> &'static PayloadType {
        match self.coerced_type {
            Some(f) => f(self, other),
            None => self,
        }
    }

    /// Whether ports of this type accept `other` as it is: by default when `other` is this
    /// type or a descendant.
    pub fn is_compatible_with(&'static self, other: &'static PayloadType) -> bool {
        match self.is_compatible_with {
            Some(f) => f(self, other),
            None => other.is_a(self),
        }
    }

    /// `payload` as this type: unchanged when it already is one, else retyped.
    ///
    /// # Errors
    /// [`PayloadCoercionError`] with Python's message if `payload` cannot be this type: a
    /// type outside the chain, a matrix of the wrong width, a color of another model.
    pub fn coerce(&'static self, payload: &Payload) -> Result<Payload, PayloadCoercionError> {
        if payload.payload_type().is_a(self) {
            return Ok(payload.clone());
        }
        let refuse = || {
            PayloadCoercionError::new(format!(
                "{} cannot be made a {}",
                payload.payload_type().class_name,
                self.class_name
            ))
        };
        let (Payload::Matrix(matrix), PayloadKind::Matrix) = (payload, self.kind) else {
            return Err(refuse());
        };
        if let Some(takes) = self.components {
            let channels = matrix.channels();
            if channels != takes {
                return Err(PayloadCoercionError {
                    message: format!(
                        "{} of {} columns cannot be made a {} ({} components)",
                        matrix.payload_type().class_name,
                        channels,
                        self.class_name,
                        takes
                    ),
                    supplied: Some(channels),
                    takes: Some(takes),
                });
            }
        }
        match self.from_data {
            Some(f) => f(self, matrix),
            None => Ok(Payload::Matrix(
                matrix
                    .retyped(self)
                    .map_err(|e| PayloadCoercionError::new(e.0))?,
            )),
        }
    }
}

/// The default of [`PayloadType::coerces_from`]: `other` is a strict ancestor of `ty`.
pub fn default_coerces_from(ty: &'static PayloadType, other: &'static PayloadType) -> bool {
    !std::ptr::eq(ty, other) && ty.is_a(other)
}

impl PartialEq for PayloadType {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for PayloadType {}

impl std::hash::Hash for PayloadType {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (self as *const Self as usize).hash(state);
    }
}

impl fmt::Debug for PayloadType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.class_name)
    }
}

impl fmt::Display for PayloadType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.class_name)
    }
}

/// `FramePayload`: the abstract base of every payload type.
pub static FRAME_PAYLOAD: PayloadType =
    PayloadType::plain("FramePayload", "payload", None, None, PayloadKind::Abstract);

/// `MatrixPayload`: numeric rows, the base of every numeric type. Names `matrix`, `array`.
/// Mixes linearly.
pub static MATRIX: PayloadType = PayloadType {
    mix: Some(mix_linear),
    ..PayloadType::plain(
        "MatrixPayload",
        "matrix",
        Some(&FRAME_PAYLOAD),
        None,
        PayloadKind::Matrix,
    )
};

/// `LevelsPayload`: device levels, already encoded for a device's output stage. Never a
/// color: no color type descends from it. Name `levels`. Mixes linearly.
pub static LEVELS: PayloadType = PayloadType {
    mix: Some(mix_linear),
    ..PayloadType::plain(
        "LevelsPayload",
        "levels",
        Some(&MATRIX),
        None,
        PayloadKind::Matrix,
    )
};

/// `BoolPayload`: a mask; every value is 0.0 or 1.0 (non-zero data reads as 1). Names
/// `bool`, `boolean`. Does not blend: a mix switches halfway.
pub static BOOL: PayloadType = PayloadType {
    validate: Some(|_, data| {
        data.mapv_inplace(|v| if v != 0.0 { 1.0 } else { 0.0 });
        Ok(())
    }),
    ..PayloadType::plain(
        "BoolPayload",
        "bool",
        Some(&MATRIX),
        None,
        PayloadKind::Matrix,
    )
};

/// `RollingCounter`: a wrapping count, never a matrix. Nothing coerces into it. Name
/// `counter`.
pub static COUNTER: PayloadType = PayloadType {
    coerces_from: Some(|_, _| false),
    ..PayloadType::plain(
        "RollingCounter",
        "counter",
        Some(&FRAME_PAYLOAD),
        None,
        PayloadKind::Counter,
    )
};

/// One registered name of a payload type, collected across crates by `inventory`.
pub struct PayloadRegistration {
    /// The name ports and configs use (`matrix`, `color:rgb`).
    pub name: &'static str,
    /// The type it names.
    pub ty: &'static PayloadType,
}

inventory::collect!(PayloadRegistration);

/// Register names for a payload type: `register_payload_type!(MY_TYPE, "mine", "alias");`
#[macro_export]
macro_rules! register_payload_type {
    ($ty:path, $($name:literal),+ $(,)?) => {
        $( $crate::__inventory::submit! { $crate::PayloadRegistration { name: $name, ty: &$ty } } )+
    };
}

register_payload_type!(MATRIX, "matrix", "array");
register_payload_type!(LEVELS, "levels");
register_payload_type!(BOOL, "bool", "boolean");
register_payload_type!(COUNTER, "counter");

/// Every registered name and its type.
///
/// # Panics
/// If two registrations claim one name for different types (a programming error, caught
/// the first time the registry is read).
pub fn payload_registry() -> &'static BTreeMap<&'static str, &'static PayloadType> {
    static REGISTRY: OnceLock<BTreeMap<&'static str, &'static PayloadType>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut map = BTreeMap::new();
        for reg in inventory::iter::<PayloadRegistration> {
            if let Some(previous) = map.insert(reg.name, reg.ty) {
                assert!(
                    std::ptr::eq(previous, reg.ty),
                    "payload name {:?} registered for both {} and {}",
                    reg.name,
                    previous.class_name,
                    reg.ty.class_name
                );
            }
        }
        map
    })
}

/// The type registered under `name`, if any.
pub fn get_payload_type(name: &str) -> Option<&'static PayloadType> {
    payload_registry().get(name).copied()
}

/// Every registered name, sorted.
pub fn list_payload_types() -> Vec<&'static str> {
    payload_registry().keys().copied().collect()
}

/// A payload's introspection record (Python's `PayloadDescriptor`).
#[derive(Debug, Clone, PartialEq)]
pub struct PayloadDescriptor {
    /// The class name.
    pub type_name: &'static str,
    /// The domain.
    pub domain: &'static str,
    /// Named attributes: for a matrix its shape, channels, dimensions, count, size and dtype;
    /// for a counter its value and modulus.
    pub attrs: BTreeMap<&'static str, String>,
}

/// What a frame carries.
#[derive(Debug, Clone, PartialEq)]
pub enum Payload {
    /// Numeric rows of some matrix type.
    Matrix(MatrixPayload),
    /// A wrapping count.
    Counter(RollingCounter),
}

impl Payload {
    /// The payload's type.
    pub fn payload_type(&self) -> &'static PayloadType {
        match self {
            Payload::Matrix(m) => m.payload_type(),
            Payload::Counter(_) => &COUNTER,
        }
    }

    /// The matrix, if this is one.
    pub fn as_matrix(&self) -> Option<&MatrixPayload> {
        match self {
            Payload::Matrix(m) => Some(m),
            Payload::Counter(_) => None,
        }
    }

    /// The counter, if this is one.
    pub fn as_counter(&self) -> Option<&RollingCounter> {
        match self {
            Payload::Counter(c) => Some(c),
            Payload::Matrix(_) => None,
        }
    }

    /// This payload over data no one else holds (Python's `detached`).
    pub fn detached(&self) -> Payload {
        match self {
            Payload::Matrix(m) => Payload::Matrix(m.detached()),
            Payload::Counter(c) => Payload::Counter(*c),
        }
    }

    /// The payload's introspection record.
    pub fn describe(&self) -> PayloadDescriptor {
        match self {
            Payload::Matrix(m) => m.describe(),
            Payload::Counter(c) => c.describe(),
        }
    }
}

impl From<MatrixPayload> for Payload {
    fn from(m: MatrixPayload) -> Self {
        Payload::Matrix(m)
    }
}

impl From<RollingCounter> for Payload {
    fn from(c: RollingCounter) -> Self {
        Payload::Counter(c)
    }
}
