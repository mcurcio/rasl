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
/// Rust links its own correctly rounded `cbrt` and `cbrtf` into every binary, which hides the C
/// library's (glibc's `cbrtf` is off by an ULP now and then, and Okhsl's saturation of a dark blue
/// turns that into 1e-4). So those two are looked up at run time in the C library ([`system`]),
/// falling back to Rust's where there is no dynamic loader.
#[allow(unsafe_code)]
mod libm {
    use std::sync::OnceLock;

    #[cfg(unix)]
    fn lookup(name: &std::ffi::CStr) -> Option<usize> {
        extern "C" {
            fn dlsym(
                handle: *mut std::ffi::c_void,
                symbol: *const std::ffi::c_char,
            ) -> *mut std::ffi::c_void;
        }
        // RTLD_DEFAULT: the global symbols, where Rust's own (local) cbrt is not
        #[cfg(target_os = "macos")]
        let default = -2isize as *mut std::ffi::c_void;
        #[cfg(not(target_os = "macos"))]
        let default = std::ptr::null_mut();
        // SAFETY: dlsym reads a NUL-terminated name and returns an address or null
        let address = unsafe { dlsym(default, name.as_ptr()) };
        (!address.is_null()).then_some(address as usize)
    }

    #[cfg(not(unix))]
    fn lookup(_name: &std::ffi::CStr) -> Option<usize> {
        None
    }

    pub fn cbrtf(x: f32) -> f32 {
        static F: OnceLock<Option<usize>> = OnceLock::new();
        match *F.get_or_init(|| lookup(c"cbrtf")) {
            // SAFETY: the C library's cbrtf has this signature
            Some(a) => unsafe { std::mem::transmute::<usize, extern "C" fn(f32) -> f32>(a)(x) },
            None => x.cbrt(),
        }
    }

    pub fn cbrt(x: f64) -> f64 {
        static F: OnceLock<Option<usize>> = OnceLock::new();
        match *F.get_or_init(|| lookup(c"cbrt")) {
            // SAFETY: the C library's cbrt has this signature
            Some(a) => unsafe { std::mem::transmute::<usize, extern "C" fn(f64) -> f64>(a)(x) },
            None => x.cbrt(),
        }
    }

    mod sys {
        extern "C" {
            pub fn powf(x: f32, y: f32) -> f32;
            pub fn pow(x: f64, y: f64) -> f64;
            pub fn atan2f(y: f32, x: f32) -> f32;
            pub fn atan2(y: f64, x: f64) -> f64;
            pub fn sinf(x: f32) -> f32;
            pub fn sin(x: f64) -> f64;
            pub fn cosf(x: f32) -> f32;
            pub fn cos(x: f64) -> f64;
            pub fn logf(x: f32) -> f32;
            pub fn log(x: f64) -> f64;
        }
    }

    macro_rules! safe {
        ($($name:ident($($arg:ident: $t:ty),+) -> $r:ty;)+) => {$(
            pub fn $name($($arg: $t),+) -> $r {
                // SAFETY: the C library's maths functions take and return plain floats, with no
                // other effect
                unsafe { sys::$name($($arg),+) }
            }
        )+};
    }

    safe! {
        powf(x: f32, y: f32) -> f32;
        pow(x: f64, y: f64) -> f64;
        atan2f(y: f32, x: f32) -> f32;
        atan2(y: f64, x: f64) -> f64;
        sinf(x: f32) -> f32;
        sin(x: f64) -> f64;
        cosf(x: f32) -> f32;
        cos(x: f64) -> f64;
        logf(x: f32) -> f32;
        log(x: f64) -> f64;
    }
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
    let n = values.len();
    if n < 8 {
        let mut res = 0.0;
        for &v in values {
            res += v;
        }
        res
    } else if n <= 128 {
        let mut r = [0.0; 8];
        r.copy_from_slice(&values[..8]);
        let mut i = 8;
        while i < n - n % 8 {
            for (j, acc) in r.iter_mut().enumerate() {
                *acc += values[i + j];
            }
            i += 8;
        }
        let mut res = ((r[0] + r[1]) + (r[2] + r[3])) + ((r[4] + r[5]) + (r[6] + r[7]));
        for &v in &values[i..] {
            res += v;
        }
        res
    } else {
        let half = n / 2;
        let half = half - half % 8;
        sum(&values[..half]) + sum(&values[half..])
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
