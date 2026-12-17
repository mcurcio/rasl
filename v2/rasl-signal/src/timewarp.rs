//! Show clocks in closed form: a clock's playback rate over wall time, and its show time as
//! the exact integral of that rate (time model design, "Rate: where it comes from and how it
//! moves").
//!
//! A clock's own rate is relative to its parent clock and moves only by eases on the wall
//! clock ([`RateCurve`]): it holds, or eases from one rate to another along the quintic
//! [`crate::quintic`]. Its rate against the wall clock is its own rate times its parent's,
//! and its show time is the integral of that over wall time. Both are piecewise polynomials
//! in wall time ([`Schedule`]), built off the show thread whenever a rate changes and only
//! evaluated on it. So show time depends on wall time alone, never on which ticks ran: a
//! stalled or skipped tick changes nothing, and a preview computes the live value.
//!
//! Each piece is a polynomial in `u = (w - w0) / scale`, with `scale` the piece's length
//! (so `u` runs 0..1 and high powers stay well conditioned), or 1 for the last piece, which
//! never ends and is a constant rate. Nesting multiplies degrees: a quintic ease at each of
//! [`MAX_DEPTH`] levels gives a rate of degree 5 x depth.

use crate::smoothing::quintic;

/// The deepest nesting of declared clocks below the root.
pub const MAX_DEPTH: usize = 4;

/// Coefficients a piece's polynomial can need: a rate of degree `5 * MAX_DEPTH`, and its
/// integral one more.
const COEFFS: usize = 5 * MAX_DEPTH + 2;

/// A polynomial with at most [`COEFFS`] coefficients, lowest power first. Fixed size, so a
/// schedule's pieces hold no heap memory of their own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Poly {
    c: [f64; COEFFS],
    len: usize,
}

impl Poly {
    /// The constant `value`.
    pub fn constant(value: f64) -> Self {
        let mut c = [0.0; COEFFS];
        c[0] = value;
        Self { c, len: 1 }
    }

    fn from_slice(coeffs: &[f64]) -> Self {
        let mut c = [0.0; COEFFS];
        c[..coeffs.len()].copy_from_slice(coeffs);
        Self {
            c,
            len: coeffs.len(),
        }
    }

    /// The coefficients, lowest power first.
    pub fn coeffs(&self) -> &[f64] {
        &self.c[..self.len]
    }

    /// The value at `u` (Horner's rule).
    pub fn eval(&self, u: f64) -> f64 {
        self.coeffs().iter().rev().fold(0.0, |acc, c| acc * u + c)
    }

    /// The product. Panics past [`COEFFS`] coefficients (deeper than [`MAX_DEPTH`]).
    pub fn mul(&self, other: &Self) -> Self {
        let len = self.len + other.len - 1;
        assert!(len <= COEFFS, "clock nesting deeper than {MAX_DEPTH}");
        let mut c = [0.0; COEFFS];
        for (i, a) in self.coeffs().iter().enumerate() {
            for (j, b) in other.coeffs().iter().enumerate() {
                c[i + j] += a * b;
            }
        }
        Self { c, len }
    }

    /// The integral from 0 (its constant term is 0).
    pub fn integral(&self) -> Self {
        assert!(self.len < COEFFS, "clock nesting deeper than {MAX_DEPTH}");
        let mut c = [0.0; COEFFS];
        for (i, a) in self.coeffs().iter().enumerate() {
            c[i + 1] = a / (i as f64 + 1.0);
        }
        Self {
            c,
            len: self.len + 1,
        }
    }

    /// `p(a + b u)` as a polynomial in `u`.
    pub fn affine(&self, a: f64, b: f64) -> Self {
        if a == 0.0 && b == 1.0 {
            return *self;
        }
        // Horner's rule over polynomials: acc = acc * (a + b u) + c
        let mut acc = [0.0; COEFFS];
        for (k, &c) in self.coeffs().iter().enumerate().rev() {
            let used = self.len - k; // terms acc holds after this step
            let mut next = [0.0; COEFFS];
            for i in 0..used.saturating_sub(1) {
                next[i] += acc[i] * a;
                next[i + 1] += acc[i] * b;
            }
            next[0] += c;
            acc = next;
        }
        Self {
            c: acc,
            len: self.len,
        }
    }
}

/// One stretch of a clock's own rate (relative to its parent), on the wall clock.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RateSegment {
    /// The rate holds at `rate` from wall time `from` on.
    Hold {
        /// Wall seconds.
        from: f64,
        /// Show seconds per parent second.
        rate: f64,
    },
    /// The rate eases from `from_rate` to `to_rate` along the quintic over `seconds` of wall
    /// time from `from`, then holds at `to_rate`.
    Ease {
        /// Wall seconds.
        from: f64,
        /// Wall seconds, above 0.
        seconds: f64,
        /// The rate at the start.
        from_rate: f64,
        /// The rate at the end.
        to_rate: f64,
    },
}

impl RateSegment {
    fn start(&self) -> f64 {
        match *self {
            Self::Hold { from, .. } | Self::Ease { from, .. } => from,
        }
    }

    fn rate_at(&self, w: f64) -> f64 {
        match *self {
            Self::Hold { rate, .. } => rate,
            Self::Ease {
                from,
                seconds,
                from_rate,
                to_rate,
            } => from_rate + (to_rate - from_rate) * quintic((w - from) / seconds),
        }
    }

    /// The rate on `[a, a + scale)` as a polynomial in `u = (w - a) / scale`; `a` lies in
    /// this segment and, for an ease, so does `a + scale`.
    fn poly(&self, a: f64, scale: f64) -> Poly {
        match *self {
            Self::Hold { rate, .. } => Poly::constant(rate),
            Self::Ease {
                from,
                seconds,
                from_rate,
                to_rate,
            } => {
                // r0 + (r1 - r0) (6v^5 - 15v^4 + 10v^3), v = (w - from) / seconds
                let d = to_rate - from_rate;
                let ease = Poly::from_slice(&[from_rate, 0.0, 0.0, 10.0 * d, -15.0 * d, 6.0 * d]);
                ease.affine((a - from) / seconds, scale / seconds)
            }
        }
    }
}

/// A clock's own rate over wall time: segments in time order, each running until the next
/// starts. An ease that ends before the next segment holds its end rate meanwhile.
#[derive(Debug, Clone, PartialEq)]
pub struct RateCurve {
    segments: Vec<RateSegment>,
}

impl RateCurve {
    /// A rate that holds at `rate` from wall time `from`.
    pub fn hold(from: f64, rate: f64) -> Self {
        Self {
            segments: vec![RateSegment::Hold { from, rate }],
        }
    }

    /// The segments, in time order.
    pub fn segments(&self) -> &[RateSegment] {
        &self.segments
    }

    fn segment_at(&self, w: f64) -> &RateSegment {
        let i = self.segments.partition_point(|s| s.start() <= w);
        &self.segments[i.saturating_sub(1)]
    }

    /// The rate at wall time `w`.
    pub fn rate_at(&self, w: f64) -> f64 {
        let segment = self.segment_at(w);
        match *segment {
            RateSegment::Ease {
                from,
                seconds,
                to_rate,
                ..
            } if w >= from + seconds => to_rate,
            _ => segment.rate_at(w),
        }
    }

    /// The rate the curve ends at.
    pub fn final_rate(&self) -> f64 {
        match self.segments.last().expect("a curve has a segment") {
            RateSegment::Hold { rate, .. } => *rate,
            RateSegment::Ease { to_rate, .. } => *to_rate,
        }
    }

    /// From wall time `at`, move to `rate` over `seconds` of wall time, starting from the
    /// rate at `at` (so an ease in progress is taken over smoothly in value): every segment
    /// after `at` is replaced. 0 seconds steps the rate.
    pub fn ease_to(&mut self, at: f64, rate: f64, seconds: f64) {
        let from_rate = self.rate_at(at);
        // Segments from `at` on are replaced; one running at `at` ends there
        self.segments.retain(|s| s.start() < at);
        if seconds > 0.0 && from_rate != rate {
            self.segments.push(RateSegment::Ease {
                from: at,
                seconds,
                from_rate,
                to_rate: rate,
            });
        } else {
            self.segments.push(RateSegment::Hold { from: at, rate });
        }
    }

    /// Forget segments that ended before wall time `w` (the one running at `w` stays).
    pub fn compact(&mut self, w: f64) {
        let i = self.segments.partition_point(|s| s.start() <= w);
        if i > 1 {
            self.segments.drain(..i - 1);
        }
    }

    /// Every wall time after `w` at which the rate's formula changes.
    fn breaks_after(&self, w: f64, out: &mut Vec<f64>) {
        for segment in &self.segments {
            let start = segment.start();
            if start > w {
                out.push(start);
            }
            if let RateSegment::Ease { from, seconds, .. } = *segment {
                if from + seconds > w {
                    out.push(from + seconds);
                }
            }
        }
    }

    /// The segment whose formula covers `[a, b)`, `b` being the next break after `a`.
    fn piece_poly(&self, a: f64, scale: f64) -> Poly {
        let segment = self.segment_at(a);
        match *segment {
            RateSegment::Ease {
                from,
                seconds,
                to_rate,
                ..
            } if a >= from + seconds => Poly::constant(to_rate),
            _ => segment.poly(a, scale),
        }
    }
}

/// One piece of a clock's schedule: on wall time `[w0, w1)`, with `u = (w - w0) / scale`,
/// the clock's rate against the wall clock is `rate(u)` and its show time is
/// `s0 + scale * time(u)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Piece {
    /// Wall seconds where the piece starts.
    pub w0: f64,
    /// Wall seconds where it ends (infinite for the last).
    pub w1: f64,
    scale: f64,
    /// Show time at `w0`.
    pub s0: f64,
    rate: Poly,
    time: Poly,
}

impl Piece {
    fn new(w0: f64, w1: f64, s0: f64, rate: Poly) -> Self {
        let scale = if w1.is_finite() { w1 - w0 } else { 1.0 };
        Self {
            w0,
            w1,
            scale,
            s0,
            rate,
            time: rate.integral(),
        }
    }

    fn u(&self, w: f64) -> f64 {
        (w - self.w0) / self.scale
    }

    /// (show time, rate against the wall clock) at wall time `w`.
    pub fn at(&self, w: f64) -> (f64, f64) {
        let u = self.u(w);
        (self.s0 + self.scale * self.time.eval(u), self.rate.eval(u))
    }

    /// The wall-clock rate on `[a, a + scale)` as a polynomial in that interval's own `u`.
    fn rate_on(&self, a: f64, scale: f64) -> Poly {
        self.rate
            .affine((a - self.w0) / self.scale, scale / self.scale)
    }
}

/// A clock's show time and wall-clock rate as a function of wall time, piece by piece.
/// The root clock is [`Schedule::Root`]: show time is wall time, exactly.
#[derive(Debug, Clone, PartialEq)]
pub enum Schedule {
    /// The root clock: show time is wall time, the rate 1.
    Root,
    /// A declared clock: its pieces, in time order, the last never ending.
    Pieces(Vec<Piece>),
}

impl Schedule {
    /// (show time, rate against the wall clock) at wall time `w`. Before the first piece
    /// the first piece's formula is used: a clock that starts at `w0` and is read a little
    /// earlier (a show that takes a plan update's clocks before the moment they start)
    /// gets its first piece's rate extrapolated backwards, which for a held rate is exact.
    /// Allocates nothing.
    pub fn at(&self, w: f64) -> (f64, f64) {
        match self {
            Self::Root => (w, 1.0),
            Self::Pieces(pieces) => {
                let i = pieces.partition_point(|p| p.w0 <= w).saturating_sub(1);
                pieces[i].at(w)
            }
        }
    }

    /// Whether the rate against the wall clock holds from wall time `w` on: the piece at
    /// `w` is the last, and its rate is constant. Always for the root.
    pub fn holds_from(&self, w: f64) -> bool {
        match self {
            Self::Root => true,
            Self::Pieces(pieces) => {
                let i = pieces.partition_point(|p| p.w0 <= w).saturating_sub(1);
                i + 1 == pieces.len() && pieces[i].rate.coeffs().iter().skip(1).all(|c| *c == 0.0)
            }
        }
    }

    /// The pieces (none for the root).
    pub fn pieces(&self) -> &[Piece] {
        match self {
            Self::Root => &[],
            Self::Pieces(pieces) => pieces,
        }
    }

    /// The wall-clock rate on `[a, a + scale)`, as a polynomial in that interval's `u`.
    fn rate_on(&self, a: f64, scale: f64) -> Poly {
        match self {
            Self::Root => Poly::constant(1.0),
            Self::Pieces(pieces) => {
                let i = pieces.partition_point(|p| p.w0 <= a).saturating_sub(1);
                pieces[i].rate_on(a, scale)
            }
        }
    }

    fn breaks_after(&self, w: f64, out: &mut Vec<f64>) {
        for piece in self.pieces() {
            if piece.w0 > w {
                out.push(piece.w0);
            }
        }
    }

    /// The schedule of a clock with own rate `curve` under `parent`, which shows `s_from`
    /// at wall time `from`. `before` is the clock's schedule until `from` (kept as it is, so
    /// the clock is unchanged up to `from`), or `None` for a clock that starts at `from`.
    /// Pieces of `before` that ended by wall time `keep_from` are dropped.
    pub fn build(
        curve: &RateCurve,
        parent: &Self,
        from: f64,
        s_from: f64,
        before: Option<&Self>,
        keep_from: f64,
    ) -> Self {
        let mut pieces: Vec<Piece> = Vec::new();
        if let Some(Self::Pieces(old)) = before {
            for piece in old {
                if piece.w0 >= from || piece.w1 <= keep_from.min(from) {
                    continue;
                }
                let mut kept = *piece;
                if kept.w1 > from {
                    // Cut at `from`: same formula, so the same values up to there
                    kept.w1 = from;
                }
                pieces.push(kept);
            }
        }
        let mut breaks = Vec::new();
        curve.breaks_after(from, &mut breaks);
        parent.breaks_after(from, &mut breaks);
        breaks.sort_by(f64::total_cmp);
        breaks.dedup();
        let mut a = from;
        let mut s = s_from;
        for b in breaks.into_iter().chain(std::iter::once(f64::INFINITY)) {
            if b <= a {
                continue;
            }
            let scale = if b.is_finite() { b - a } else { 1.0 };
            let rate = curve.piece_poly(a, scale).mul(&parent.rate_on(a, scale));
            let piece = Piece::new(a, b, s, rate);
            if b.is_finite() {
                s = piece.at(b).0;
            }
            pieces.push(piece);
            a = b;
        }
        Self::Pieces(pieces)
    }
}

// Graph-owned clocks (one clock per graph, no limit on nesting). The types below replace
// [`Poly`], [`Piece`], [`Schedule`] and [`MAX_DEPTH`], which the graph-owned clocks' first
// slice deletes; until then nothing calls them.

/// A clock's show time and its rate against the wall clock at one wall instant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClockTime {
    /// Show seconds.
    pub s: f64,
    /// Show seconds per wall second, 0 or more.
    pub rate: f64,
}

impl ClockTime {
    /// The root clock at wall time `w`: show time `w` and rate 1, exactly.
    pub const fn root(w: f64) -> Self {
        Self { s: w, rate: 1.0 }
    }
}

/// One clock's own rate easing along the quintic ([`crate::quintic`]) on the wall clock:
/// `from_rate` at wall time `from`, `to_rate` at `from + seconds`. Its rate is a polynomial of
/// degree 5 in wall time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ease {
    /// Wall seconds where it starts.
    pub from: f64,
    /// Wall seconds it lasts, above 0.
    pub seconds: f64,
    /// The own rate at the start, 0 or more.
    pub from_rate: f64,
    /// The own rate at the end, 0 or more.
    pub to_rate: f64,
}

impl Ease {
    /// The own rate at wall time `w`, for `w` in `[from, from + seconds]`. Allocates nothing.
    pub fn rate_at(&self, w: f64) -> f64 {
        let _ = w;
        todo!("graph-owned clocks S1")
    }
}

/// The number of Gauss–Legendre points that integrate a product of `eases` quintic eases
/// exactly: the product has degree `5 * eases`, and `n` points are exact up to degree
/// `2n - 1`, so `ceil((5 * eases + 1) / 2)` (3 for one ease, 126 for 50).
pub const fn points_for_eases(eases: usize) -> usize {
    (5 * eases + 2) / 2
}

/// Gauss–Legendre quadrature with `n` points: exact for a polynomial of degree `2n - 1` or
/// less. Its weights are all positive, so the error of a sum stays at rounding (about `n`
/// times 1e-16, relative). Built on the control side (it allocates); the show only reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct GaussRule {
    /// The points on `[-1, 1]`, ascending.
    nodes: Box<[f64]>,
    /// Their weights, positive, summing to 2.
    weights: Box<[f64]>,
}

impl GaussRule {
    /// The rule with `n` points, `n >= 1`, its points and weights to within a few ulp
    /// (Newton's method on the Legendre polynomial). Allocates: control side only.
    ///
    /// # Panics
    /// When `n` is 0.
    pub fn new(n: usize) -> Self {
        let _ = n;
        todo!("graph-owned clocks S1")
    }

    /// How many points it has.
    pub fn points(&self) -> usize {
        self.nodes.len()
    }

    /// The integral of `f` over `[a, b]` by this rule: exact (to rounding) when `f` is a
    /// polynomial of degree `2 * points() - 1` or less. Allocates nothing.
    pub fn integrate(&self, a: f64, b: f64, f: impl FnMut(f64) -> f64) -> f64 {
        let _ = (a, b, f, &self.weights);
        todo!("graph-owned clocks S1")
    }
}

/// One stretch of a clock's schedule, from wall time `w0` until the next piece starts.
#[derive(Debug, Clone, PartialEq)]
pub enum ClockPiece {
    /// Its own rate holds at `k`: show time `s0 + k * (parent's time - parent_s0)` and rate
    /// `k * parent's rate`, from its parent's entry at the same wall time. Exact at any
    /// depth and under any parent, easing or not.
    Scaled {
        /// Wall seconds where the piece starts.
        w0: f64,
        /// The clock's show time at `w0`.
        s0: f64,
        /// Its parent's show time at `w0`.
        parent_s0: f64,
        /// Its own rate, 0 or more.
        k: f64,
    },
    /// Its own rate eases: its rate against the wall clock is `c` times the product of
    /// `factors` (its own ease and every ease running above it on the piece, each a
    /// quintic, never multiplied out), and its show time `s0` plus that rate's integral from
    /// `w0`, by `rule`, which is exact for the product's degree.
    Easing {
        /// Wall seconds where the piece starts.
        w0: f64,
        /// Wall seconds where it ends: the first end or start of an ease among its factors
        /// or above it.
        w1: f64,
        /// The clock's show time at `w0`.
        s0: f64,
        /// The product of the held rates above it (and its own, when it does not ease).
        c: f64,
        /// The eases multiplied, its own first. Allocated by the control side.
        factors: Box<[Ease]>,
        /// The quadrature exact for `factors.len()` eases ([`points_for_eases`]).
        rule: std::sync::Arc<GaussRule>,
    },
}

/// A clock's show time over wall time, chosen on the control side whenever a rate changes.
/// The closed-form kinds are read by [`ClockSchedule::at`], the one evaluator (the show's
/// table and a preview give the same value, bit for bit).
#[derive(Debug, Clone, PartialEq)]
pub enum ClockSchedule {
    /// Its own rate is 1 and has been since it started, with no live input: its parent's
    /// time and rate, copied. Every graph nobody has slowed.
    Inherits,
    /// Its pieces in wall-time order (never empty). Before the first piece the first
    /// applies; the last never ends.
    Pieces(Box<[ClockPiece]>),
    /// Below a clock whose time is integrated on the show (a live rate input, or one it
    /// had), so no closed form exists: its own rate over wall time, which the show applies
    /// tick by tick from an [`Anchor`] ([`ClockSchedule::step`]). Forward-only.
    OnShow(RateCurve),
}

impl ClockSchedule {
    /// The clock's (show time, rate against the wall clock) at wall time `w`, given its
    /// parent's at `w` ([`ClockTime::root`] for the show's clock); `None` for
    /// [`ClockSchedule::OnShow`], which has no closed form. Allocates nothing.
    pub fn at(&self, w: f64, parent: ClockTime) -> Option<ClockTime> {
        let _ = (w, parent);
        todo!("graph-owned clocks S1")
    }

    /// Whether it copies its parent ([`ClockSchedule::Inherits`]).
    pub fn inherits(&self) -> bool {
        matches!(self, Self::Inherits)
    }

    /// On the show, at a tick at wall time `w` with its parent's time then: the clock's
    /// time. A closed-form kind gives [`ClockSchedule::at`]'s value and leaves `anchor` at
    /// it; [`ClockSchedule::OnShow`] goes on from `anchor` (the clock's and its parent's
    /// time at its last tick): a held own rate `k` adds `k` times the parent's advance,
    /// exactly, re-anchored at the first tick of each new segment; an easing one adds the
    /// trapezoid of its own rate over the parent's advance. Never moves back. Allocates
    /// nothing.
    pub fn step(&self, w: f64, parent: ClockTime, anchor: &mut Anchor) -> ClockTime {
        let _ = (w, parent, anchor);
        todo!("graph-owned clocks S2")
    }
}

/// What the show keeps per clock to step a [`ClockSchedule::OnShow`] clock: its time, its
/// parent's and its own rate at its last tick, and the start of the segment it was
/// anchored for. Lives in the show's table; never allocated on the show.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Anchor {
    /// Wall start of the own-rate segment it was anchored for; NaN before its first tick.
    segment: f64,
    /// Its show time at its last tick.
    s: f64,
    /// Its parent's show time at its last tick.
    parent_s: f64,
    /// Its own rate at its last tick.
    rel: f64,
}

impl Anchor {
    /// A clock that starts at show time `s` while its parent shows `parent_s`, at own rate
    /// `rel`: a graph that starts under an integrated clock, or one whose time the swap
    /// carries over.
    pub const fn new(s: f64, parent_s: f64, rel: f64) -> Self {
        Self {
            segment: f64::NAN,
            s,
            parent_s,
            rel,
        }
    }

    /// Its show time at its last tick.
    pub const fn time(&self) -> f64 {
        self.s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Show time by summing the rate in tiny steps, as a check of the closed form.
    fn summed(schedule: &Schedule, from: f64, to: f64, s0: f64) -> f64 {
        let steps = 200_000;
        let h = (to - from) / f64::from(steps);
        let mut s = s0;
        for i in 0..steps {
            let w = from + (f64::from(i) + 0.5) * h;
            s += schedule.at(w).1 * h;
        }
        s
    }

    #[test]
    fn test_the_root_clock_is_wall_time_exactly() {
        for w in [0.0, 0.1, 12345.678, 1e9] {
            assert_eq!(Schedule::Root.at(w), (w, 1.0));
        }
    }

    #[test]
    fn test_a_clock_at_rate_one_from_zero_is_wall_time_exactly() {
        let s = Schedule::build(
            &RateCurve::hold(0.0, 1.0),
            &Schedule::Root,
            0.0,
            0.0,
            None,
            0.0,
        );
        for w in [0.0, 0.1, 0.3, 7.25, 12345.678, 1e7 + 0.1] {
            assert_eq!(s.at(w).0, w);
        }
    }

    #[test]
    fn test_a_steady_rate_is_a_product_not_a_sum() {
        let s = Schedule::build(
            &RateCurve::hold(2.0, 0.5),
            &Schedule::Root,
            2.0,
            2.0,
            None,
            2.0,
        );
        assert_eq!(s.at(10.0), (2.0 + 0.5 * 8.0, 0.5));
    }

    #[test]
    fn test_an_ease_integrates_exactly_and_is_continuous() {
        let mut curve = RateCurve::hold(0.0, 1.0);
        curve.ease_to(1.0, 0.25, 2.0);
        let s = Schedule::build(&curve, &Schedule::Root, 0.0, 0.0, None, 0.0);
        // During and after the ease the closed form matches the summed rate
        for w in [1.5, 2.0, 3.0, 5.0] {
            let exact = s.at(w).0;
            assert!((exact - summed(&s, 0.0, w, 0.0)).abs() < 1e-9, "{w}");
        }
        // The rate eases: 1 at the start, 0.25 after, between on the way, no overshoot
        assert_eq!(s.at(0.999).1, 1.0);
        assert!((s.at(3.0).1 - 0.25).abs() < 1e-12);
        let mut last = 1.0;
        for i in 0..=200 {
            let r = s.at(1.0 + f64::from(i) * 0.01).1;
            assert!(r <= last + 1e-12 && r >= 0.25 - 1e-12);
            last = r;
        }
        // Show time is continuous at every break
        for w in [1.0, 3.0] {
            let (l, r) = (s.at(w - 1e-9).0, s.at(w).0);
            assert!((l - r).abs() < 1e-8);
        }
        // The ease's integral: 2 s at the average of 1 and 0.25
        assert!((s.at(3.0).0 - (1.0 + 2.0 * 0.625)).abs() < 1e-12);
    }

    #[test]
    fn test_stop_and_start_ramp_with_no_jump() {
        let mut curve = RateCurve::hold(0.0, 1.0);
        curve.ease_to(2.0, 0.0, 1.0); // stop over 1 s
        curve.ease_to(5.0, 1.0, 1.0); // start over 1 s
        let s = Schedule::build(&curve, &Schedule::Root, 0.0, 0.0, None, 0.0);
        // Stopped between 3 and 5: show time holds at 2 + 0.5
        assert!((s.at(3.5).0 - 2.5).abs() < 1e-12);
        assert_eq!(s.at(4.0).1, 0.0);
        // A ramp over T leaves the clock T/2 behind an instant change
        assert!((s.at(7.0).0 - (2.5 + 0.5 + 1.0)).abs() < 1e-12);
    }

    #[test]
    fn test_an_ease_cut_short_by_another_starts_from_the_rate_showing() {
        let mut curve = RateCurve::hold(0.0, 1.0);
        curve.ease_to(1.0, 0.0, 2.0);
        let mid = curve.rate_at(1.5);
        curve.ease_to(1.5, 2.0, 1.0);
        let s = Schedule::build(&curve, &Schedule::Root, 0.0, 0.0, None, 0.0);
        assert!((s.at(1.5).1 - mid).abs() < 1e-12);
        assert!((s.at(1.5 - 1e-9).1 - mid).abs() < 1e-6);
        assert!((s.at(2.5).1 - 2.0).abs() < 1e-12);
        assert!((s.at(4.0).0 - summed(&s, 0.0, 4.0, 0.0)).abs() < 1e-9);
    }

    #[test]
    fn test_nested_clocks_multiply_their_rates() {
        let mut outer_curve = RateCurve::hold(0.0, 0.5);
        outer_curve.ease_to(1.0, 2.0, 1.0);
        let outer = Schedule::build(&outer_curve, &Schedule::Root, 0.0, 0.0, None, 0.0);
        let mut inner_curve = RateCurve::hold(0.0, 0.5);
        inner_curve.ease_to(1.5, 1.0, 2.0);
        let inner = Schedule::build(&inner_curve, &outer, 0.0, 0.0, None, 0.0);
        for w in [0.5, 1.2, 1.7, 2.3, 3.9, 6.0] {
            let expected = outer_curve.rate_at(w) * inner_curve.rate_at(w);
            assert!((inner.at(w).1 - expected).abs() < 1e-12, "{w}");
            assert!(
                (inner.at(w).0 - summed(&inner, 0.0, w, 0.0)).abs() < 1e-9,
                "{w}"
            );
        }
    }

    #[test]
    fn test_four_nested_eases_at_once_stay_exact() {
        let mut parent = Schedule::Root;
        let mut rate = 1.0;
        for depth in 0..MAX_DEPTH {
            let mut curve = RateCurve::hold(0.0, 1.0);
            curve.ease_to(1.0, 0.5 + depth as f64 * 0.25, 3.0);
            rate *= curve.rate_at(2.0);
            parent = Schedule::build(&curve, &parent, 0.0, 0.0, None, 0.0);
        }
        assert!((parent.at(2.0).1 - rate).abs() < 1e-12);
        assert!((parent.at(5.0).0 - summed(&parent, 0.0, 5.0, 0.0)).abs() < 1e-8);
    }

    #[test]
    fn test_a_rebuild_keeps_the_clock_unchanged_up_to_its_start() {
        let curve = RateCurve::hold(0.0, 0.5);
        let old = Schedule::build(&curve, &Schedule::Root, 0.0, 0.0, None, 0.0);
        let mut changed = curve.clone();
        changed.ease_to(10.0, 2.0, 1.0);
        let new = Schedule::build(
            &changed,
            &Schedule::Root,
            10.0,
            old.at(10.0).0,
            Some(&old),
            9.0,
        );
        for w in [9.0, 9.5, 9.999] {
            assert_eq!(new.at(w), old.at(w));
        }
        assert!((new.at(10.0).0 - 5.0).abs() < 1e-12);
        // Pieces that ended before 9 are gone; the one running then stays
        assert!(new.pieces()[0].w0 <= 9.0);
    }

    #[test]
    fn test_affine_substitution() {
        let p = Poly::from_slice(&[1.0, 2.0, 3.0]);
        let q = p.affine(0.5, 2.0);
        for u in [0.0, 0.3, 1.0, -2.0] {
            assert!((q.eval(u) - p.eval(0.5 + 2.0 * u)).abs() < 1e-12);
        }
    }
}
