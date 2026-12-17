//! numpy's float semantics, for results that match Python's to the last few ULP.
//!
//! The Python color code runs on numpy 2, where a Python float meeting a float32 array is cast to
//! float32 first (NEP 50), so most of it computes in float32. [`Real`] lets one function run in the
//! precision numpy would use for its input, and the helpers here reproduce numpy's `maximum`,
//! `minimum`, `clip` and `mod` exactly, NaN and signed zero included.

use num_traits::Float;

/// A float type a conversion runs in: `f32` or `f64`, as numpy's dtype would be.
pub(crate) trait Real: Float + std::fmt::Debug + Default + 'static {
    /// A Python float literal as numpy uses it against an array of this type (rounded to it).
    fn c(value: f64) -> Self;
    /// The value widened (exactly) to `f64`, as numpy promotes when a float64 array joins.
    fn wide(self) -> f64;
    /// The value cast to `f32`, as numpy's `astype(np.float32)`.
    fn narrow(self) -> f32;
    /// `np.cbrt`: the C library's `cbrtf` or `cbrt`.
    fn c_cbrt(self) -> Self;
    /// `np.power`: the C library's `powf` or `pow`.
    fn c_pow(self, exponent: Self) -> Self;
    /// `np.arctan2(self, x)`: the C library's `atan2f` or `atan2`.
    fn c_atan2(self, x: Self) -> Self;
    /// `np.sin`: the C library's `sinf` or `sin`.
    fn c_sin(self) -> Self;
    /// `np.cos`: the C library's `cosf` or `cos`.
    fn c_cos(self) -> Self;
    /// `np.log`: the C library's `logf` or `log`.
    fn c_ln(self) -> Self;
}

/// The C library's maths, which numpy's baseline loops call, so results stay equal to numpy's.
///
/// Every function is looked up at run time in the C maths library itself (`libm.so.6` on Linux,
/// the process's own symbols on macOS), never linked by name: Rust links its own correctly rounded
/// `cbrt` and `cbrtf` into every binary, which would hide the C library's (glibc's `cbrtf` is off
/// by an ULP now and then, and OkHSL's saturation of a dark blue turns that into 1e-4), and a
/// future toolchain could do the same for any other. Where the lookup fails (a static or non-glibc
/// build, no dynamic loader) Rust's own function is used, and [`system_maths`] says so.
#[allow(unsafe_code)]
mod libm {
    use std::ffi::{c_void, CStr};
    use std::sync::OnceLock;

    /// The handle symbols are looked up in, or null for none.
    #[cfg(unix)]
    fn library() -> usize {
        extern "C" {
            fn dlopen(filename: *const std::ffi::c_char, flag: i32) -> *mut c_void;
        }
        static HANDLE: OnceLock<usize> = OnceLock::new();
        *HANDLE.get_or_init(|| {
            #[cfg(target_os = "macos")]
            {
                // RTLD_DEFAULT: libSystem's maths, which Python's numpy calls there too
                -2isize as usize
            }
            #[cfg(not(target_os = "macos"))]
            {
                const RTLD_LAZY: i32 = 1;
                // SAFETY: dlopen reads a NUL-terminated name; libm is already loaded by std, so
                // this only returns its handle (null when there is no such library)
                unsafe { dlopen(c"libm.so.6".as_ptr(), RTLD_LAZY) as usize }
            }
        })
    }

    #[cfg(unix)]
    fn lookup(name: &CStr) -> Option<usize> {
        extern "C" {
            fn dlsym(handle: *mut c_void, symbol: *const std::ffi::c_char) -> *mut c_void;
        }
        let handle = library();
        if handle == 0 {
            return None;
        }
        // SAFETY: dlsym reads a NUL-terminated name and returns an address or null
        let address = unsafe { dlsym(handle as *mut c_void, name.as_ptr()) };
        (!address.is_null()).then_some(address as usize)
    }

    #[cfg(not(unix))]
    fn lookup(_name: &CStr) -> Option<usize> {
        None
    }

    macro_rules! system {
        ($($name:ident($($arg:ident: $t:ty),+) -> $r:ty = $fallback:expr;)+) => {
            $(
                pub fn $name($($arg: $t),+) -> $r {
                    match $name::found() {
                        // SAFETY: the C library's function of this name has this signature, and
                        // takes and returns plain floats with no other effect
                        Some(a) => unsafe {
                            std::mem::transmute::<usize, extern "C" fn($($t),+) -> $r>(a)($($arg),+)
                        },
                        None => $fallback,
                    }
                }

                /// The C function's address, looked up once (`dlsym`) and kept.
                pub mod $name {
                    use super::*;

                    pub fn found() -> Option<usize> {
                        static F: OnceLock<Option<usize>> = OnceLock::new();
                        *F.get_or_init(|| {
                            lookup(CStr::from_bytes_with_nul(concat!(stringify!($name), "\0").as_bytes())
                                .expect("a C name"))
                        })
                    }
                }
            )+

            /// Whether every maths function was found in the C library (else Rust's own is used).
            /// Looks each one up and keeps it, so a later call (in a pull on the show thread)
            /// never runs `dlsym`.
            pub fn all_found() -> bool {
                let found = [$($name::found().is_some()),+];
                found.iter().all(|f| *f)
            }
        };
    }

    system! {
        cbrtf(x: f32) -> f32 = x.cbrt();
        cbrt(x: f64) -> f64 = x.cbrt();
        powf(x: f32, y: f32) -> f32 = x.powf(y);
        pow(x: f64, y: f64) -> f64 = x.powf(y);
        atan2f(y: f32, x: f32) -> f32 = y.atan2(x);
        atan2(y: f64, x: f64) -> f64 = y.atan2(x);
        sinf(x: f32) -> f32 = x.sin();
        sin(x: f64) -> f64 = x.sin();
        cosf(x: f32) -> f32 = x.cos();
        cos(x: f64) -> f64 = x.cos();
        logf(x: f32) -> f32 = x.ln();
        log(x: f64) -> f64 = x.ln();
    }
}

/// Whether rasl-color calls the C library's maths functions, as numpy's baseline loops do, and so
/// can match Python's numbers exactly. `false` on a build with no dynamic C maths library (static
/// musl, non-unix): there Rust's own functions are used, and results move from Python's by up to
/// about 1e-4 in ill-conditioned spots (OkHSL saturation of a dark blue). Looks every function up,
/// so call it once at start: no colour conversion on the show thread then runs `dlsym`.
pub fn system_maths() -> bool {
    libm::all_found()
}

/// The C library the parity reference ran on: Python's colour fixtures and golden traces were
/// made on x86_64 with this glibc and numpy's baseline kernels (owner, 2026-12-17, rasl-c3m).
/// Another glibc rounds some maths functions differently (2.41 and later round `cbrtf`, `atan2f`
/// and others correctly; rasl-c3m measured 5e-4 in OkHSL saturation).
pub const REFERENCE_LIBC: &str = "glibc 2.39";

/// This process's C library, as the colour fixtures name it (`"glibc 2.39"`), or `None` where it
/// is not glibc.
pub fn libc_version() -> Option<String> {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[allow(unsafe_code)]
    {
        extern "C" {
            fn gnu_get_libc_version() -> *const std::ffi::c_char;
        }
        // SAFETY: glibc returns a static NUL-terminated string
        let version = unsafe { std::ffi::CStr::from_ptr(gnu_get_libc_version()) };
        Some(format!("glibc {}", version.to_string_lossy()))
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        None
    }
}

/// Why this host's colour maths may differ from the parity reference, or `None` when it is the
/// reference: x86_64, the C library's maths functions found ([`system_maths`]), and
/// [`REFERENCE_LIBC`].
pub fn maths_drift() -> Option<String> {
    let mut why = Vec::new();
    if !cfg!(target_arch = "x86_64") {
        why.push(format!("the CPU is {}, not x86_64", std::env::consts::ARCH));
    }
    if !system_maths() {
        why.push("Rust's own maths functions are used (no dynamic libm.so.6)".to_string());
    }
    match libc_version() {
        Some(v) if v == REFERENCE_LIBC => {}
        Some(v) => why.push(format!("the C library is {v}, not {REFERENCE_LIBC}")),
        None => why.push(format!(
            "the C library is not glibc ({REFERENCE_LIBC} is the reference)"
        )),
    }
    (!why.is_empty()).then(|| why.join("; "))
}

macro_rules! c_maths {
    ($cbrt:ident, $pow:ident, $atan2:ident, $sin:ident, $cos:ident, $log:ident) => {
        #[inline]
        fn c_cbrt(self) -> Self {
            libm::$cbrt(self)
        }
        #[inline]
        fn c_pow(self, exponent: Self) -> Self {
            libm::$pow(self, exponent)
        }
        #[inline]
        fn c_atan2(self, x: Self) -> Self {
            libm::$atan2(self, x)
        }
        #[inline]
        fn c_sin(self) -> Self {
            libm::$sin(self)
        }
        #[inline]
        fn c_cos(self) -> Self {
            libm::$cos(self)
        }
        #[inline]
        fn c_ln(self) -> Self {
            libm::$log(self)
        }
    };
}

impl Real for f32 {
    #[inline]
    fn c(value: f64) -> Self {
        value as f32
    }
    #[inline]
    fn wide(self) -> f64 {
        f64::from(self)
    }
    #[inline]
    fn narrow(self) -> f32 {
        self
    }
    c_maths!(cbrtf, powf, atan2f, sinf, cosf, logf);
}

impl Real for f64 {
    #[inline]
    fn c(value: f64) -> Self {
        value
    }
    #[inline]
    fn wide(self) -> f64 {
        self
    }
    #[inline]
    fn narrow(self) -> f32 {
        self as f32
    }
    c_maths!(cbrt, pow, atan2, sin, cos, log);
}

/// `np.maximum(a, b)`: NaN in either gives NaN; `a` on a tie (so `maximum(-0.0, 0.0)` is `-0.0`).
#[inline]
pub(crate) fn maximum<F: Float>(a: F, b: F) -> F {
    if a >= b || a.is_nan() {
        a
    } else {
        b
    }
}

/// `np.minimum(a, b)`: NaN in either gives NaN; `a` on a tie.
#[inline]
pub(crate) fn minimum<F: Float>(a: F, b: F) -> F {
    if a <= b || a.is_nan() {
        a
    } else {
        b
    }
}

/// `np.clip(x, low, high)`: `min(max(x, low), high)` with NaN kept, as numpy's `_NPY_CLIP`
/// (so `clip(-0.0, 0.0, 1.0)` is `+0.0`).
#[inline]
pub(crate) fn clip<F: Float>(x: F, low: F, high: F) -> F {
    let lifted = if x.is_nan() || x > low { x } else { low };
    if lifted.is_nan() || lifted < high {
        lifted
    } else {
        high
    }
}

/// `np.mod(a, b)` for floats: the remainder with the sign of `b` (`npy_divmod`).
#[inline]
pub(crate) fn rem<F: Float>(a: F, b: F) -> F {
    let m = a % b;
    if b == F::zero() {
        return m;
    }
    if m != F::zero() {
        // NaN != 0 is true; both comparisons are false for NaN, so it stays NaN
        if (b < F::zero()) != (m < F::zero()) {
            m + b
        } else {
            m
        }
    } else {
        F::zero().copysign(b)
    }
}

/// `np.max` of three values (a reduction of `np.maximum`, left to right).
#[inline]
pub(crate) fn max3<F: Float>(v: [F; 3]) -> F {
    maximum(maximum(v[0], v[1]), v[2])
}

/// `np.min` of three values (a reduction of `np.minimum`, left to right).
#[inline]
pub(crate) fn min3<F: Float>(v: [F; 3]) -> F {
    minimum(minimum(v[0], v[1]), v[2])
}

/// `np.sum` of float64 values: numpy's pairwise summation (blocks of 128, eight accumulators), so a
/// sum matches numpy's to the bit.
pub(crate) fn sum(values: &[f64]) -> f64 {
    sum_by(values.len(), |i| values[i])
}

/// [`sum`] of the `n` values `at(0)..at(n - 1)`, read where they are (a column of a matrix):
/// the same pairwise order, so the same bits, without collecting them.
pub(crate) fn sum_by(n: usize, at: impl Fn(usize) -> f64 + Copy) -> f64 {
    sum_range(0, n, at)
}

fn sum_range(from: usize, to: usize, at: impl Fn(usize) -> f64 + Copy) -> f64 {
    let n = to - from;
    if n < 8 {
        let mut res = 0.0;
        for i in from..to {
            res += at(i);
        }
        res
    } else if n <= 128 {
        let mut r = [0.0; 8];
        for (j, acc) in r.iter_mut().enumerate() {
            *acc = at(from + j);
        }
        let mut i = 8;
        while i < n - n % 8 {
            for (j, acc) in r.iter_mut().enumerate() {
                *acc += at(from + i + j);
            }
            i += 8;
        }
        let mut res = ((r[0] + r[1]) + (r[2] + r[3])) + ((r[4] + r[5]) + (r[6] + r[7]));
        for k in i..n {
            res += at(from + k);
        }
        res
    } else {
        let half = n / 2;
        let half = half - half % 8;
        sum_range(from, from + half, at) + sum_range(from + half, to, at)
    }
}

/// `a` reshaped to `shape`, its memory reused when it is large enough (values unspecified).
pub(crate) fn fit2<T: Clone + Default>(a: &mut ndarray::Array2<T>, shape: (usize, usize)) {
    if a.dim() != shape {
        let (mut values, _) = std::mem::take(a).into_raw_vec_and_offset();
        values.resize(shape.0 * shape.1, T::default());
        *a = ndarray::Array2::from_shape_vec(shape, values).expect("sized above");
    }
}

/// `a` resized to `n`, its memory reused when it is large enough (values unspecified).
pub(crate) fn fit1<T: Clone + Default>(a: &mut ndarray::Array1<T>, n: usize) {
    if a.len() != n {
        let (mut values, _) = std::mem::take(a).into_raw_vec_and_offset();
        values.resize(n, T::default());
        *a = ndarray::Array1::from_vec(values);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rem_follows_numpy() {
        assert_eq!(rem(-0.25_f64, 1.0), 0.75);
        assert_eq!(rem(1.25_f32, 1.0), 0.25);
        assert!(rem(f64::NAN, 1.0).is_nan());
        assert!(rem(f64::INFINITY, 1.0).is_nan());
        assert_eq!(rem(-1e-9_f32, 1.0), 1.0); // float32 rounds 1 - 1e-9 to 1
        assert!(rem(-1.0_f64, 1.0).is_sign_positive());
    }

    #[test]
    fn sum_is_pairwise() {
        // numpy: np.sum([1e16] + [1.0] * 15) == 1.0000000000000014e16 (sequentially 1e16)
        let values: Vec<f64> = (0..16).map(|i| if i == 0 { 1e16 } else { 1.0 }).collect();
        assert_eq!(sum(&values), 1.0000000000000014e16);
    }

    #[test]
    fn clip_and_maximum_keep_nan_and_numpy_s_zero_signs() {
        assert!(clip(f32::NAN, 0.0, 1.0).is_nan());
        assert!(clip(-0.0_f64, 0.0, 1.0).is_sign_positive());
        assert!(maximum(-0.0_f64, 0.0).is_sign_negative());
        assert!(maximum(1.0, f64::NAN).is_nan());
        assert!(minimum(f64::NAN, 1.0).is_nan());
        assert_eq!(clip(2.0_f32, 0.0, f32::INFINITY), 2.0);
    }
}
