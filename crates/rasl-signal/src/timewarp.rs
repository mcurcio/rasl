//! Show clocks in closed form: a clock's playback rate over wall time, and its show time as
//! the exact integral of that rate (time model design, "Rate: where it comes from and how it
//! moves"), for clocks nested to any depth.
//!
//! A clock's own rate is relative to its parent clock and moves only by eases on the wall
//! clock ([`RateCurve`]): it holds, or eases from one rate to another along the quintic
//! [`crate::quintic`]. Its rate against the wall clock is its own rate times its parent's,
//! and its show time is the integral of that over wall time. Each clock's schedule
//! ([`ClockSchedule`]) is one of three kinds, chosen off the show thread whenever a rate
//! changes and only evaluated on it, by one evaluator ([`ClockSchedule::at`]) from its
//! parent's time at the same wall instant:
//!
//! - **Inherits**: its own rate is 1 and has been since it started. It is its parent,
//!   copied: no arithmetic, so a chain of them up to the root is the wall clock bit for bit.
//! - **Scaled** ([`ClockPiece::Scaled`]): its own rate holds at `k`, so its time moves `k`
//!   times its parent's, whatever the parent does: one multiply-add at any depth.
//! - **Easing** ([`ClockPiece::Easing`]): its own rate eases. Its rate against the wall clock
//!   is a constant times its own ease times every ease running above it at the same moment,
//!   each a quintic kept as it is (multiplying them out in f64 loses the result past about
//!   a dozen), and its time is that product's integral by Gauss–Legendre quadrature with
//!   enough points to be exact for the product's degree ([`points_for_eases`]).
//!
//! So show time depends on wall time alone, never on which ticks ran: a stalled or skipped
//! tick changes nothing, and a preview computes the live value. Nothing here limits how deep
//! clocks nest or how many there are; the storage a schedule needs is allocated when it is
//! built ([`ClockSchedule::build`]), never when it is read.

use std::collections::HashMap;
use std::sync::Arc;

use crate::smoothing::quintic;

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
    /// The own rate at wall time `w`, for `w` in `[from, from + seconds]` (before it, the
    /// start rate; after it, the end rate). Allocates nothing.
    pub fn rate_at(&self, w: f64) -> f64 {
        self.from_rate + (self.to_rate - self.from_rate) * quintic((w - self.from) / self.seconds)
    }

    /// Wall seconds where it ends.
    fn end(&self) -> f64 {
        self.from + self.seconds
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
    /// The rate eases along the quintic, then holds at its end rate.
    Ease(Ease),
}

impl RateSegment {
    fn start(&self) -> f64 {
        match *self {
            Self::Hold { from, .. } | Self::Ease(Ease { from, .. }) => from,
        }
    }
}

/// A clock's own rate at one wall instant: what its schedule's piece there is made of.
#[derive(Debug, Clone, Copy, PartialEq)]
enum OwnRate {
    /// It holds at this rate.
    Held(f64),
    /// It eases.
    Easing(Ease),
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

    fn segment_index(&self, w: f64) -> usize {
        self.segments
            .partition_point(|s| s.start() <= w)
            .saturating_sub(1)
    }

    /// Its own rate at wall time `w`, and the wall time that state ends (the next segment's
    /// start, or the ease's end; infinite when it never changes).
    fn own_at(&self, w: f64) -> (OwnRate, f64) {
        let i = self.segment_index(w);
        let next = self
            .segments
            .get(i + 1)
            .map_or(f64::INFINITY, RateSegment::start);
        match self.segments[i] {
            RateSegment::Hold { rate, .. } => (OwnRate::Held(rate), next),
            RateSegment::Ease(ease) if w >= ease.end() => (OwnRate::Held(ease.to_rate), next),
            RateSegment::Ease(ease) => (OwnRate::Easing(ease), next.min(ease.end())),
        }
    }

    /// Its own rate at wall time `w`, and the wall time that state began (the segment's
    /// start, or for the hold after an ease, the ease's end): what the show re-anchors an
    /// integrated clock on ([`ClockSchedule::step`]).
    fn own_piece(&self, w: f64) -> (OwnRate, f64) {
        match self.segments[self.segment_index(w)] {
            RateSegment::Hold { from, rate } => (OwnRate::Held(rate), from),
            RateSegment::Ease(ease) if w >= ease.end() => (OwnRate::Held(ease.to_rate), ease.end()),
            RateSegment::Ease(ease) => (OwnRate::Easing(ease), ease.from),
        }
    }

    /// The rate at wall time `w`.
    pub fn rate_at(&self, w: f64) -> f64 {
        match self.own_at(w).0 {
            OwnRate::Held(rate) => rate,
            OwnRate::Easing(ease) => ease.rate_at(w),
        }
    }

    /// The rate the curve ends at.
    pub fn final_rate(&self) -> f64 {
        match self.segments.last().expect("a curve has a segment") {
            RateSegment::Hold { rate, .. } => *rate,
            RateSegment::Ease(ease) => ease.to_rate,
        }
    }

    /// Whether an ease runs at some wall time after `w`.
    pub fn eases_after(&self, w: f64) -> bool {
        self.segments
            .iter()
            .any(|s| matches!(s, RateSegment::Ease(ease) if ease.end() > w))
    }

    /// From wall time `at`, move to `rate` over `seconds` of wall time, starting from the
    /// rate at `at` (so an ease in progress is taken over smoothly in value): every segment
    /// after `at` is replaced. 0 seconds steps the rate.
    pub fn ease_to(&mut self, at: f64, rate: f64, seconds: f64) {
        let from_rate = self.rate_at(at);
        // Segments from `at` on are replaced; one running at `at` ends there
        self.segments.retain(|s| s.start() < at);
        if seconds > 0.0 && from_rate != rate {
            self.segments.push(RateSegment::Ease(Ease {
                from: at,
                seconds,
                from_rate,
                to_rate: rate,
            }));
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

/// A double-double number `hi + lo` (about 32 significant digits), for the few sums a Gauss
/// rule's points and weights need beyond f64 (Dekker's and Knuth's error-free transforms).
#[derive(Debug, Clone, Copy)]
struct Wide {
    hi: f64,
    lo: f64,
}

impl Wide {
    const fn new(hi: f64) -> Self {
        Self { hi, lo: 0.0 }
    }

    /// `a + b` exactly, as a [`Wide`] (Knuth's two-sum).
    fn sum(a: f64, b: f64) -> Self {
        let s = a + b;
        let v = s - a;
        Self {
            hi: s,
            lo: (a - (s - v)) + (b - v),
        }
    }

    /// `a * b` exactly, as a [`Wide`] (Dekker's product, with Veltkamp's split).
    fn product(a: f64, b: f64) -> Self {
        fn split(x: f64) -> (f64, f64) {
            let t = 134_217_729.0 * x; // 2^27 + 1
            let hi = t - (t - x);
            (hi, x - hi)
        }
        let p = a * b;
        let ((ah, al), (bh, bl)) = (split(a), split(b));
        Self {
            hi: p,
            lo: ((ah * bh - p) + ah * bl + al * bh) + al * bl,
        }
    }

    fn normal(hi: f64, lo: f64) -> Self {
        let s = hi + lo;
        Self {
            hi: s,
            lo: lo - (s - hi),
        }
    }

    fn add(self, o: Self) -> Self {
        let s = Self::sum(self.hi, o.hi);
        Self::normal(s.hi, s.lo + self.lo + o.lo)
    }

    fn neg(self) -> Self {
        Self {
            hi: -self.hi,
            lo: -self.lo,
        }
    }

    fn mul(self, o: Self) -> Self {
        let p = Self::product(self.hi, o.hi);
        Self::normal(p.hi, p.lo + self.hi * o.lo + self.lo * o.hi)
    }

    fn div(self, o: Self) -> Self {
        let q1 = self.hi / o.hi;
        let r = self.add(o.mul(Self::new(q1)).neg());
        let q2 = r.hi / o.hi;
        let r = r.add(o.mul(Self::new(q2)).neg());
        let q3 = r.hi / o.hi;
        Self::normal(q1, q2).add(Self::new(q3))
    }
}

/// The Legendre polynomial `P_n` and its derivative at `x` (`|x| < 1`), by the three-term
/// recurrence in double-double, so a point and its weight come out to the last bit of f64.
fn legendre(n: usize, x: f64) -> (Wide, Wide) {
    let wx = Wide::new(x);
    let (mut p0, mut p1) = (Wide::new(1.0), wx);
    for k in 2..=n {
        let k = k as f64;
        let a = Wide::new(2.0 * k - 1.0).mul(wx).mul(p1);
        let b = Wide::new(k - 1.0).mul(p0).neg();
        let p2 = a.add(b).div(Wide::new(k));
        p0 = p1;
        p1 = p2;
    }
    // P_n' = n (P_{n-1} - x P_n) / (1 - x^2)
    let derivative = Wide::new(n as f64)
        .mul(p0.add(wx.mul(p1).neg()))
        .div(one_minus_square(x));
    (p1, derivative)
}

/// `1 - x^2` for a Gauss point, in double-double.
fn one_minus_square(x: f64) -> Wide {
    Wide::sum(1.0, -x).mul(Wide::sum(1.0, x))
}

impl GaussRule {
    /// The rule with `n` points, `n >= 1`, its points and weights to within a few ulp
    /// (Newton's method on the Legendre polynomial). Allocates: control side only.
    ///
    /// # Panics
    /// When `n` is 0.
    pub fn new(n: usize) -> Self {
        assert!(n > 0, "a Gauss rule has at least one point");
        let mut nodes = vec![0.0; n];
        let mut weights = vec![0.0; n];
        // The roots come in pairs ±x; for odd n the middle one is 0. Each from its
        // asymptotic guess, largest first
        for i in 0..n.div_ceil(2) {
            let mut x = (std::f64::consts::PI * (i as f64 + 0.75) / (n as f64 + 0.5)).cos();
            if n % 2 == 1 && i == n / 2 {
                x = 0.0;
            } else {
                for _ in 0..100 {
                    let (p, d) = legendre(n, x);
                    let step = p.div(d).hi;
                    x -= step;
                    if step.abs() <= f64::EPSILON * x.abs() {
                        break;
                    }
                }
            }
            let (_, d) = legendre(n, x);
            let weight = Wide::new(2.0).div(one_minus_square(x).mul(d).mul(d)).hi;
            nodes[n - 1 - i] = x;
            nodes[i] = -x;
            weights[n - 1 - i] = weight;
            weights[i] = weight;
        }
        Self {
            nodes: nodes.into_boxed_slice(),
            weights: weights.into_boxed_slice(),
        }
    }

    /// How many points it has.
    pub fn points(&self) -> usize {
        self.nodes.len()
    }

    /// The integral of `f` over `[a, b]` by this rule: exact (to rounding) when `f` is a
    /// polynomial of degree `2 * points() - 1` or less. Allocates nothing.
    pub fn integrate(&self, a: f64, b: f64, mut f: impl FnMut(f64) -> f64) -> f64 {
        let half = 0.5 * (b - a);
        let mid = 0.5 * (a + b);
        let mut sum = 0.0;
        for (x, w) in self.nodes.iter().zip(self.weights.iter()) {
            sum += w * f(mid + half * x);
        }
        sum * half
    }
}

/// The Gauss rules a control side has built, one per point count, shared by every schedule
/// that needs that many.
#[derive(Debug, Clone, Default)]
pub struct GaussRules {
    rules: HashMap<usize, Arc<GaussRule>>,
}

impl GaussRules {
    /// The rule exact for a product of `eases` quintic eases ([`points_for_eases`]), built
    /// the first time it is asked for. Allocates then: control side only.
    pub fn for_eases(&mut self, eases: usize) -> Arc<GaussRule> {
        let points = points_for_eases(eases);
        Arc::clone(
            self.rules
                .entry(points)
                .or_insert_with(|| Arc::new(GaussRule::new(points))),
        )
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

impl ClockPiece {
    /// Wall seconds where it starts.
    fn w0(&self) -> f64 {
        match *self {
            Self::Scaled { w0, .. } | Self::Easing { w0, .. } => w0,
        }
    }

    /// Its own rate (relative to its parent) at wall time `w`: what the piece holds or its own
    /// ease's, whatever the parent does (a paused parent included). Allocates nothing.
    fn own_rate(&self, w: f64) -> f64 {
        match self {
            Self::Scaled { k, .. } => *k,
            // An easing piece exists only while its own rate eases: its ease is the first factor
            Self::Easing { factors, .. } => factors.first().map_or(1.0, |own| own.rate_at(w)),
        }
    }

    /// The clock's time at wall time `w`, given its parent's then. Allocates nothing.
    fn at(&self, w: f64, parent: ClockTime) -> ClockTime {
        match self {
            Self::Scaled {
                s0, parent_s0, k, ..
            } => ClockTime {
                s: s0 + k * (parent.s - parent_s0),
                rate: k * parent.rate,
            },
            Self::Easing {
                w0,
                s0,
                c,
                factors,
                rule,
                ..
            } => {
                let product = |t: f64| factors.iter().map(|f| f.rate_at(t)).product::<f64>();
                ClockTime {
                    s: s0 + c * rule.integrate(*w0, w, product),
                    rate: c * product(w),
                }
            }
        }
    }
}

/// What building a clock's schedule ([`ClockSchedule::build`]) needs to know of its parent
/// clock, from the clocks above it as they will be published.
pub trait ParentClock {
    /// The parent's time at wall time `w`, computed as the show computes it.
    fn time(&mut self, w: f64) -> ClockTime;

    /// The parent's rate against the wall clock from wall time `w` on: a constant, times the
    /// eases running above at `w` (appended to `eases`); and the wall time that form ends
    /// (the next start of a piece at or above it; infinite when nothing changes).
    fn rate_from(&mut self, w: f64, eases: &mut Vec<Ease>) -> (f64, f64);
}

/// The rate against the wall clock, from wall time `w` on, of a clock whose ancestors'
/// schedules are `above` (its parent's first, up to the root's child; none under the root):
/// a constant, times the eases running above at `w` (appended to `eases`); and the wall
/// time that form ends (the next start of a piece above; infinite when nothing changes).
/// What [`ParentClock::rate_from`] answers, from schedules [`ClockSchedule::build`] made:
/// a held piece multiplies the constant, and an easing piece's form already holds every
/// ease above it, so the walk stops there. A clock with no pieces (inheriting, or
/// integrated on the show) adds nothing. Linear in the clocks above.
pub fn rate_above<'a>(
    above: impl IntoIterator<Item = &'a ClockSchedule>,
    w: f64,
    eases: &mut Vec<Ease>,
) -> (f64, f64) {
    let (mut c, mut until) = (1.0, f64::INFINITY);
    for schedule in above {
        let Some((piece, next)) = schedule.piece_at(w) else {
            continue;
        };
        until = until.min(next);
        match piece {
            ClockPiece::Scaled { k, .. } => c *= k,
            ClockPiece::Easing {
                c: own, factors, ..
            } => {
                eases.extend(factors.iter().copied());
                return (c * own, until);
            }
        }
    }
    (c, until)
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
        match self {
            Self::Inherits => Some(parent),
            Self::Pieces(pieces) => {
                let i = pieces.partition_point(|p| p.w0() <= w).saturating_sub(1);
                Some(pieces[i].at(w, parent))
            }
            Self::OnShow(_) => None,
        }
    }

    /// Its own rate (relative to its parent) at wall time `w`, read from the schedule, never
    /// derived from its rate against the wall clock (which says nothing under a paused
    /// parent): 1 for one that inherits; `None` for [`ClockSchedule::OnShow`], whose own rate
    /// only the show knows. Allocates nothing.
    pub fn own_rate_at(&self, w: f64) -> Option<f64> {
        match self {
            Self::Inherits => Some(1.0),
            Self::Pieces(_) => self.piece_at(w).map(|(piece, _)| piece.own_rate(w)),
            Self::OnShow(_) => None,
        }
    }

    /// Whether it copies its parent ([`ClockSchedule::Inherits`]).
    pub fn inherits(&self) -> bool {
        matches!(self, Self::Inherits)
    }

    /// A clock that starts at wall time `w0`, at its parent's time `parent_s` there, with
    /// own rate `k` held: one piece.
    pub fn starting(w0: f64, parent_s: f64, k: f64) -> Self {
        Self::Pieces(Box::new([ClockPiece::Scaled {
            w0,
            s0: parent_s,
            parent_s0: parent_s,
            k,
        }]))
    }

    /// The piece that applies at wall time `w`, and the wall time the next one starts
    /// (infinite for the last); `None` for a kind without pieces.
    fn piece_at(&self, w: f64) -> Option<(&ClockPiece, f64)> {
        let Self::Pieces(pieces) = self else {
            return None;
        };
        let i = pieces.partition_point(|p| p.w0() <= w).saturating_sub(1);
        let next = pieces.get(i + 1).map_or(f64::INFINITY, ClockPiece::w0);
        Some((&pieces[i], next))
    }

    /// The schedule of a clock whose own rate is `curve`, under `parent`, from wall time
    /// `from` on, where it shows `start`: unchanged before `from` (the pieces of `before`,
    /// its schedule until now, that run then; one that ended by wall time `keep_from` is
    /// dropped). A clock that inherited until `from` reads its parent's time before it. Each
    /// easing piece takes its rule from `rules`. Allocates: control side only.
    ///
    /// Each piece starts where the one before it ends, from the same evaluation, so show
    /// time is continuous at every break, bit for bit.
    pub fn build(
        before: &Self,
        curve: &RateCurve,
        from: f64,
        keep_from: f64,
        start: f64,
        parent: &mut impl ParentClock,
        rules: &mut GaussRules,
    ) -> Self {
        let mut pieces: Vec<ClockPiece> = Vec::new();
        match before {
            Self::Pieces(old) => {
                for (i, piece) in old.iter().enumerate() {
                    let end = old.get(i + 1).map_or(f64::INFINITY, ClockPiece::w0);
                    if piece.w0() >= from || end <= keep_from.min(from) {
                        continue;
                    }
                    let mut kept = piece.clone();
                    if let ClockPiece::Easing { w1, .. } = &mut kept {
                        // Cut at `from`: same formula, so the same values up to there
                        *w1 = w1.min(from);
                    }
                    pieces.push(kept);
                }
            }
            // Its parent's time until `from`, as a piece (no longer a copy)
            Self::Inherits => pieces.push(ClockPiece::Scaled {
                w0: keep_from.min(from),
                s0: start,
                parent_s0: start,
                k: 1.0,
            }),
            Self::OnShow(_) => {}
        }
        let mut a = from;
        let mut s = start;
        let mut above = Vec::new();
        loop {
            let (own, own_until) = curve.own_at(a);
            let piece = match own {
                OwnRate::Held(k) => ClockPiece::Scaled {
                    w0: a,
                    s0: s,
                    parent_s0: parent.time(a).s,
                    k,
                },
                OwnRate::Easing(ease) => {
                    above.clear();
                    let (c, parent_until) = parent.rate_from(a, &mut above);
                    let factors: Box<[Ease]> =
                        std::iter::once(ease).chain(above.iter().copied()).collect();
                    let rule = rules.for_eases(factors.len());
                    ClockPiece::Easing {
                        w0: a,
                        w1: own_until.min(parent_until),
                        s0: s,
                        c,
                        factors,
                        rule,
                    }
                }
            };
            let b = match &piece {
                ClockPiece::Easing { w1, .. } => *w1,
                ClockPiece::Scaled { .. } => own_until,
            };
            if b.is_finite() && b > a {
                s = piece.at(b, parent.time(b)).s;
                pieces.push(piece);
                a = b;
            } else {
                pieces.push(piece);
                break;
            }
        }
        Self::Pieces(pieces.into_boxed_slice())
    }

    /// On the show, at a tick at wall time `w` with its parent's time then: the clock's
    /// time. A closed-form kind gives [`ClockSchedule::at`]'s value and leaves `anchor` at
    /// it; [`ClockSchedule::OnShow`] goes on from `anchor` (the clock's and its parent's
    /// time at its last tick) by the trapezoid rule per tick, as the C++ TWarp did: the
    /// mean of its own rate at the last tick and now, times the parent's advance since the
    /// last tick, a step of its own rate included. A held own rate `k` is then anchored
    /// where its first tick lands, so its later ticks add `k` times the parent's advance
    /// since that anchor, exactly (the trapezoid of a constant, with no sum of rounding);
    /// it re-anchors at the first tick of each new segment (or of a new rate on the same
    /// start). Never moves back. Allocates nothing.
    pub fn step(&self, w: f64, parent: ClockTime, anchor: &mut Anchor) -> ClockTime {
        let Self::OnShow(curve) = self else {
            let time = self.at(w, parent).expect("a closed-form schedule");
            let rel = self.own_rate_at(w).unwrap_or(anchor.rel);
            *anchor = Anchor::new(time.s, parent.s, rel);
            return time;
        };
        match curve.own_piece(w) {
            // `==` is false for a fresh anchor (NaN) too
            (OwnRate::Held(k), start) if anchor.segment == start && anchor.rel == k => {
                let s = (anchor.s0 + k * (parent.s - anchor.parent_s0).max(0.0)).max(anchor.s);
                anchor.s = s;
                anchor.parent_s = parent.s;
                ClockTime {
                    s,
                    rate: k * parent.rate,
                }
            }
            (OwnRate::Held(k), start) => {
                let time = anchor.trapezoid(k, parent);
                anchor.segment = start;
                time
            }
            (OwnRate::Easing(ease), _) => anchor.trapezoid(ease.rate_at(w), parent),
        }
    }
}

/// What the show keeps per clock to step a [`ClockSchedule::OnShow`] clock: its time, its
/// parent's and its own rate at its last tick, and the anchor of the held segment it is on.
/// Lives in the show's table; never allocated on the show.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Anchor {
    /// Wall start of the held own-rate segment it was anchored for; NaN when it is on none
    /// (before its first tick, while easing, or while following a live input).
    segment: f64,
    /// Its show time where that segment was anchored.
    s0: f64,
    /// Its parent's show time where that segment was anchored.
    parent_s0: f64,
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
            s0: s,
            parent_s0: parent_s,
            s,
            parent_s,
            rel,
        }
    }

    /// Its own rate (relative to its parent) at its last tick.
    pub const fn own_rate(&self) -> f64 {
        self.rel
    }

    /// On the show, at a tick of a clock that follows a live rate input reading `rel` (its
    /// own rate, 0 or more; a non-finite value holds the last one): its time, by the
    /// trapezoid rule over its parent's advance since the last tick, as the C++ TWarp did.
    /// Never moves back. Allocates nothing.
    pub fn follow(&mut self, rel: f64, parent: ClockTime) -> ClockTime {
        let rel = if rel.is_finite() {
            rel.max(0.0)
        } else {
            self.rel
        };
        self.trapezoid(rel, parent)
    }

    /// Add the trapezoid of the own rate, from the last tick's to `rel`, over the parent's
    /// advance since then; leaves it on no held segment.
    fn trapezoid(&mut self, rel: f64, parent: ClockTime) -> ClockTime {
        let s = self.s + 0.5 * (self.rel + rel) * (parent.s - self.parent_s).max(0.0);
        *self = Self::new(s, parent.s, rel);
        ClockTime {
            s,
            rate: rel * parent.rate,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use num_rational::BigRational;

    /// A clock chain for the tests: each clock's schedule under the one before it, the root
    /// first. Builds as the control side does, parents first.
    struct Chain {
        schedules: Vec<ClockSchedule>,
    }

    impl Chain {
        fn time(&self, depth: usize, w: f64) -> ClockTime {
            let mut t = ClockTime::root(w);
            for schedule in &self.schedules[..depth] {
                t = schedule.at(w, t).unwrap();
            }
            t
        }
    }

    /// The parent at `depth` (0: the root) of a [`Chain`].
    struct Above<'c> {
        chain: &'c Chain,
        depth: usize,
    }

    impl ParentClock for Above<'_> {
        fn time(&mut self, w: f64) -> ClockTime {
            self.chain.time(self.depth, w)
        }

        fn rate_from(&mut self, w: f64, eases: &mut Vec<Ease>) -> (f64, f64) {
            rate_above(self.chain.schedules[..self.depth].iter().rev(), w, eases)
        }
    }

    /// Add a clock with own rate `curve` from wall time 0 under the chain's last clock.
    fn push(chain: &mut Chain, curve: &RateCurve, rules: &mut GaussRules) {
        let depth = chain.schedules.len();
        let start = chain.time(depth, 0.0).s;
        let schedule = ClockSchedule::build(
            &ClockSchedule::Pieces(Box::new([])),
            curve,
            0.0,
            0.0,
            start,
            &mut Above {
                chain: &*chain,
                depth,
            },
            rules,
        );
        chain.schedules.push(schedule);
    }

    /// Show time by summing the rate in tiny steps, as a check of the closed form.
    fn summed(rate: impl Fn(f64) -> f64, from: f64, to: f64) -> f64 {
        let steps = 200_000;
        let h = (to - from) / f64::from(steps);
        (0..steps)
            .map(|i| rate(from + (f64::from(i) + 0.5) * h) * h)
            .sum()
    }

    #[test]
    fn test_inherits_is_its_parent_bit_for_bit() {
        for w in [0.0, 0.1, 12345.678, 1e9] {
            let parent = ClockTime {
                s: w * 0.3 + 1e-7,
                rate: 0.3,
            };
            assert_eq!(ClockSchedule::Inherits.at(w, parent), Some(parent));
            assert_eq!(
                ClockSchedule::Inherits.at(w, ClockTime::root(w)),
                Some(ClockTime::root(w))
            );
        }
    }

    #[test]
    fn test_scaled_is_exact() {
        let scaled = ClockSchedule::Pieces(Box::new([ClockPiece::Scaled {
            w0: 2.0,
            s0: 2.0,
            parent_s0: 2.0,
            k: 0.5,
        }]));
        assert_eq!(
            scaled.at(10.0, ClockTime::root(10.0)),
            Some(ClockTime { s: 6.0, rate: 0.5 })
        );
        // Under a parent at any time and rate: one multiply-add
        let parent = ClockTime { s: 42.0, rate: 3.0 };
        assert_eq!(
            scaled.at(10.0, parent),
            Some(ClockTime {
                s: 2.0 + 0.5 * 40.0,
                rate: 1.5
            })
        );
        assert_eq!(
            ClockSchedule::OnShow(RateCurve::hold(0.0, 1.0)).at(1.0, parent),
            None
        );
    }

    #[test]
    fn test_points_for_eases() {
        assert_eq!(points_for_eases(1), 3);
        assert_eq!(points_for_eases(2), 6);
        assert_eq!(points_for_eases(50), 126);
        for eases in 1..200 {
            let n = points_for_eases(eases);
            assert!(2 * n > 5 * eases, "{eases}");
            assert!(2 * (n - 1) - 1 < 5 * eases, "{eases}: not the fewest");
        }
    }

    #[test]
    #[should_panic(expected = "at least one point")]
    fn test_a_gauss_rule_of_no_points_panics() {
        let _ = GaussRule::new(0);
    }

    #[test]
    fn test_a_gauss_rule_integrates_every_power_it_should_to_rounding() {
        for n in 1..=130 {
            let rule = GaussRule::new(n);
            assert_eq!(rule.points(), n);
            assert!(rule.weights.iter().all(|w| *w > 0.0));
            // On [-1, 1], the rule's own interval, relative to the integral of |x^k|,
            // 2 / (k + 1) (the odd powers' is 0). Within 1e-14, plus what rounding each point
            // to f64 forces whatever the rule: x^k moves k times a point's relative error
            // (up to half an ulp), and the outer points carry high powers
            for k in 0..2 * n {
                // x^k in double-double, so what is measured is the rule, not the power
                let got = rule.integrate(-1.0, 1.0, |x| {
                    (0..k).fold(Wide::new(1.0), |p, _| p.mul(Wide::new(x))).hi
                });
                let size = 2.0 / (k as f64 + 1.0);
                let exact = if k % 2 == 0 { size } else { 0.0 };
                let error = (got - exact).abs() / size;
                let bound = 1e-14 + k as f64 * f64::EPSILON / 2.0;
                assert!(error <= bound, "n {n}, x^{k}: {got} vs {exact} ({error:e})");
            }
        }
    }

    #[test]
    fn test_a_gauss_rule_allocates_nothing() {
        // No allocator hook in this crate: the integrand counts its own calls, and the rule
        // borrows its points (the signature takes no buffer and returns a number)
        let rule = GaussRule::new(7);
        let mut calls = 0;
        let _ = rule.integrate(0.0, 1.0, |x| {
            calls += 1;
            x
        });
        assert_eq!(calls, 7);
    }

    /// `p * q` for polynomials as coefficient lists, lowest power first.
    fn mul<T>(p: &[T], q: &[T], zero: &T) -> Vec<T>
    where
        T: Clone + std::ops::Add<Output = T> + std::ops::Mul<Output = T>,
    {
        let mut out = vec![zero.clone(); p.len() + q.len() - 1];
        for (i, a) in p.iter().enumerate() {
            for (j, b) in q.iter().enumerate() {
                out[i + j] = out[i + j].clone() + a.clone() * b.clone();
            }
        }
        out
    }

    fn exact(value: f64) -> BigRational {
        BigRational::from_float(value).unwrap()
    }

    /// One to five eases at once, then every tenth up to fifty, each against the exact
    /// integral of their product.
    #[test]
    fn test_up_to_fifty_eases_at_once_match_exact_rational_integration() {
        let mut rules = GaussRules::default();
        // Ease i starts at -i/128 and lasts 2 s, so on [0, 1.5] all ease at once. In
        // v = 256 w each is an integer polynomial times 1 / (16 * 512^5): with
        // U = 512 u = v + 2i, 16 * 512^5 * rate = 16 r0 * 512^5
        //   + 16 d (10 * 512^2 U^3 - 15 * 512 U^4 + 6 U^5)
        let eases: Vec<Ease> = (0..50)
            .map(|i| Ease {
                from: -f64::from(i) / 128.0,
                seconds: 2.0,
                from_rate: 0.25 + f64::from(i % 7) / 8.0,
                to_rate: 1.5 + f64::from(i % 5) / 16.0,
            })
            .collect();
        let int = |x: f64| exact(x).to_integer();
        let zero = int(0.0);
        let scale = int(16.0) * int(512.0).pow(5);
        let mut product = vec![int(1.0)];
        let mut denominator = int(256.0);
        for (i, ease) in eases.iter().enumerate() {
            let u = [int(2.0 * i as f64), int(1.0)];
            let mut powers = vec![vec![int(1.0)]];
            for _ in 0..5 {
                powers.push(mul(powers.last().unwrap(), &u, &zero));
            }
            let d = int(16.0 * (ease.to_rate - ease.from_rate));
            let mut poly = vec![int(16.0 * ease.from_rate) * int(512.0).pow(5)];
            poly.resize(6, zero.clone());
            for (k, weight) in [(3, 10.0 * 512.0 * 512.0), (4, -15.0 * 512.0), (5, 6.0)] {
                for (j, c) in powers[k].iter().enumerate() {
                    poly[j] = poly[j].clone() + d.clone() * int(weight) * c.clone();
                }
            }
            product = mul(&product, &poly, &zero);
            denominator *= scale.clone();
            let count = i + 1;
            if count > 5 && count % 10 != 0 {
                continue;
            }
            let piece = ClockSchedule::Pieces(Box::new([ClockPiece::Easing {
                w0: 0.0,
                w1: 1.5,
                s0: 0.0,
                c: 1.0,
                factors: eases[..count].into(),
                rule: rules.for_eases(count),
            }]));
            for w in [0.375, 1.0, 1.5] {
                // The integral over v in [0, 256 w], over the scale and dv / dw
                let v = int(256.0 * w);
                let mut sum = exact(0.0);
                let mut power = v.clone();
                for (j, c) in product.iter().enumerate() {
                    sum += BigRational::new(c.clone() * power.clone(), int(j as f64 + 1.0));
                    power *= v.clone();
                }
                let want = sum / BigRational::from_integer(denominator.clone());
                let got = piece.at(w, ClockTime::root(w)).unwrap().s;
                let diff = exact(got) - want.clone();
                let diff = if diff < exact(0.0) { -diff } else { diff };
                assert!(diff * exact(1e12) <= want, "{count} eases, w {w}: {got}");
            }
        }
    }

    #[test]
    fn test_an_ease_integrates_exactly_and_is_continuous() {
        let mut curve = RateCurve::hold(0.0, 1.0);
        curve.ease_to(1.0, 0.25, 2.0);
        let mut chain = Chain {
            schedules: Vec::new(),
        };
        push(&mut chain, &curve, &mut GaussRules::default());
        let at = |w: f64| chain.time(1, w);
        for w in [1.5, 2.0, 3.0, 5.0] {
            assert!((at(w).s - summed(|t| curve.rate_at(t), 0.0, w)).abs() < 1e-9);
        }
        // The rate eases: 1 at the start, 0.25 after, between on the way, no overshoot
        assert_eq!(at(0.999).rate, 1.0);
        assert!((at(3.0).rate - 0.25).abs() < 1e-12);
        let mut last = 1.0;
        for i in 0..=200 {
            let r = at(1.0 + f64::from(i) * 0.01).rate;
            assert!(r <= last + 1e-12 && r >= 0.25 - 1e-12);
            last = r;
        }
        // Show time is continuous at every break, and the ease's integral is 2 s at the
        // average of 1 and 0.25
        for w in [1.0, 3.0] {
            assert!((at(w - 1e-9).s - at(w).s).abs() < 1e-8);
        }
        assert!((at(3.0).s - (1.0 + 2.0 * 0.625)).abs() < 1e-12);
    }

    #[test]
    fn test_stop_and_start_ramp_with_no_jump() {
        let mut curve = RateCurve::hold(0.0, 1.0);
        curve.ease_to(2.0, 0.0, 1.0);
        curve.ease_to(5.0, 1.0, 1.0);
        let mut chain = Chain {
            schedules: Vec::new(),
        };
        push(&mut chain, &curve, &mut GaussRules::default());
        // Stopped between 3 and 5: show time holds at 2 + 0.5
        assert!((chain.time(1, 3.5).s - 2.5).abs() < 1e-12);
        assert_eq!(chain.time(1, 4.0).rate, 0.0);
        // A ramp over T leaves the clock T/2 behind an instant change
        assert!((chain.time(1, 7.0).s - (2.5 + 0.5 + 1.0)).abs() < 1e-12);
    }

    #[test]
    fn test_nested_eases_multiply_and_integrate_exactly() {
        let mut rules = GaussRules::default();
        let mut outer = RateCurve::hold(0.0, 0.5);
        outer.ease_to(1.0, 2.0, 1.0);
        let mut middle = RateCurve::hold(0.0, 3.0);
        middle.ease_to(0.5, 3.0, 0.0);
        let mut inner = RateCurve::hold(0.0, 0.5);
        inner.ease_to(1.5, 1.0, 2.0);
        let mut chain = Chain {
            schedules: Vec::new(),
        };
        for curve in [&outer, &middle, &inner] {
            push(&mut chain, curve, &mut rules);
        }
        let rate = |w: f64| outer.rate_at(w) * middle.rate_at(w) * inner.rate_at(w);
        for w in [0.5, 1.2, 1.7, 2.3, 3.9, 6.0] {
            let t = chain.time(3, w);
            assert!((t.rate - rate(w)).abs() < 1e-12, "{w}");
            assert!((t.s - summed(rate, 0.0, w)).abs() < 1e-9, "{w}");
        }
    }

    #[test]
    fn test_a_rebuild_keeps_the_clock_unchanged_up_to_its_start() {
        let mut rules = GaussRules::default();
        let curve = RateCurve::hold(0.0, 0.5);
        let old = ClockSchedule::build(
            &ClockSchedule::Pieces(Box::new([])),
            &curve,
            0.0,
            0.0,
            0.0,
            &mut Root,
            &mut rules,
        );
        let mut changed = curve.clone();
        changed.ease_to(10.0, 2.0, 1.0);
        let start = old.at(10.0, ClockTime::root(10.0)).unwrap().s;
        let new = ClockSchedule::build(&old, &changed, 10.0, 9.0, start, &mut Root, &mut rules);
        for w in [9.0, 9.5, 9.999] {
            assert_eq!(new.at(w, ClockTime::root(w)), old.at(w, ClockTime::root(w)));
        }
        assert_eq!(new.at(10.0, ClockTime::root(10.0)).unwrap().s, 5.0);
    }

    #[test]
    fn test_a_clock_that_inherited_reads_its_parent_until_its_first_change() {
        let mut rules = GaussRules::default();
        let mut curve = RateCurve::hold(0.0, 1.0);
        curve.ease_to(4.0, 0.0, 0.0);
        let parent = ClockTime { s: 7.0, rate: 2.0 };
        let mut fixed = Fixed(parent);
        let schedule = ClockSchedule::build(
            &ClockSchedule::Inherits,
            &curve,
            4.0,
            3.0,
            parent.s,
            &mut fixed,
            &mut rules,
        );
        // Before the change: its parent's time (as a piece), then stopped there
        assert_eq!(schedule.at(3.5, parent).unwrap(), parent);
        assert_eq!(
            schedule.at(5.0, ClockTime { s: 9.0, rate: 2.0 }).unwrap(),
            ClockTime { s: 7.0, rate: 0.0 }
        );
    }

    #[test]
    fn test_step_on_a_closed_form_kind_gives_its_value_and_anchors_there() {
        let scaled = ClockSchedule::Pieces(Box::new([ClockPiece::Scaled {
            w0: 0.0,
            s0: 0.0,
            parent_s0: 0.0,
            k: 0.5,
        }]));
        let parent = ClockTime { s: 8.0, rate: 2.0 };
        let mut anchor = Anchor::new(0.0, 0.0, 1.0);
        let time = scaled.step(4.0, parent, &mut anchor);
        assert_eq!(Some(time), scaled.at(4.0, parent));
        assert_eq!(
            (anchor.s, anchor.parent_s, anchor.own_rate()),
            (4.0, 8.0, 0.5)
        );
        assert_eq!(
            ClockSchedule::Inherits.step(4.0, parent, &mut anchor),
            parent
        );
        assert_eq!(
            (anchor.s, anchor.parent_s, anchor.own_rate()),
            (8.0, 8.0, 1.0)
        );
    }

    #[test]
    fn test_an_integrated_held_rate_is_exact_and_re_anchors_at_each_new_segment() {
        let mut curve = RateCurve::hold(0.0, 0.5);
        let mut anchor = Anchor::new(10.0, 4.0, 0.5);
        // A parent running at an uneven rate: k times its advance, exactly
        let parent = |w: f64| ClockTime {
            s: 4.0 + w * w,
            rate: 2.0 * w,
        };
        for w in [1.0, 2.0, 3.0] {
            let time = ClockSchedule::OnShow(curve.clone()).step(w, parent(w), &mut anchor);
            assert_eq!(time.s, 10.0 + 0.5 * w * w);
            assert_eq!(time.rate, 0.5 * parent(w).rate);
        }
        // A step to 2 from 3.5: its first tick takes the trapezoid of the two rates over
        // the parent's advance, so no jump, and anchors there
        curve.ease_to(3.5, 2.0, 0.0);
        let at3 = anchor.s;
        let time = ClockSchedule::OnShow(curve.clone()).step(4.0, parent(4.0), &mut anchor);
        assert_eq!(time.s, at3 + 0.5 * (0.5 + 2.0) * (16.0 - 9.0));
        let at4 = anchor.s;
        let time = ClockSchedule::OnShow(curve.clone()).step(5.0, parent(5.0), &mut anchor);
        assert_eq!(time.s, at4 + 2.0 * (25.0 - 16.0));
        // A second command with the same start but another rate re-anchors too
        curve.ease_to(3.5, 1.0, 0.0);
        let at5 = anchor.s;
        let time = ClockSchedule::OnShow(curve.clone()).step(6.0, parent(6.0), &mut anchor);
        assert_eq!(time.s, at5 + 0.5 * (2.0 + 1.0) * (36.0 - 25.0));
    }

    #[test]
    fn test_an_integrated_ease_takes_the_trapezoid_and_never_moves_back() {
        let mut curve = RateCurve::hold(0.0, 1.0);
        curve.ease_to(1.0, 0.0, 1.0);
        let schedule = ClockSchedule::OnShow(curve.clone());
        let mut anchor = Anchor::new(0.0, 0.0, 1.0);
        let mut last = 0.0;
        let steps = 1000;
        for i in 1..=3 * steps {
            let w = 3.0 * f64::from(i) / f64::from(3 * steps);
            let time = schedule.step(w, ClockTime::root(w), &mut anchor);
            assert!(time.s >= last, "moved back at {w}");
            last = time.s;
        }
        // 1 s at 1, then half the ease's second (the quintic is symmetric), then held at 0
        assert!((last - 1.5).abs() < 1e-6, "{last}");
        // A parent that goes back is not followed back
        let back = schedule.step(3.5, ClockTime { s: 1.0, rate: 1.0 }, &mut anchor);
        assert_eq!(back.s, last);
    }

    #[test]
    fn test_follow_integrates_a_live_rate_and_holds_bad_values() {
        let mut anchor = Anchor::new(1.0, 1.0, 1.0);
        assert_eq!(anchor.follow(3.0, ClockTime::root(2.0)).s, 3.0);
        assert_eq!(anchor.own_rate(), 3.0);
        let held = anchor.follow(f64::NAN, ClockTime::root(3.0));
        assert_eq!((held.s, held.rate), (6.0, 3.0));
        let clamped = anchor.follow(-1.0, ClockTime::root(4.0));
        assert_eq!((clamped.s, clamped.rate), (7.5, 0.0));
        // Then its own curve again, from where it was: the trapezoid from 0 to 2 over the
        // first tick, then 2 times the parent's advance
        let curve = ClockSchedule::OnShow(RateCurve::hold(0.0, 2.0));
        assert_eq!(curve.step(5.0, ClockTime::root(5.0), &mut anchor).s, 8.5);
        assert_eq!(curve.step(6.0, ClockTime::root(6.0), &mut anchor).s, 10.5);
    }

    /// The root clock as a parent: wall time, rate 1, never changing.
    struct Root;

    impl ParentClock for Root {
        fn time(&mut self, w: f64) -> ClockTime {
            ClockTime::root(w)
        }

        fn rate_from(&mut self, w: f64, eases: &mut Vec<Ease>) -> (f64, f64) {
            rate_above([], w, eases)
        }
    }

    /// A parent frozen at one time and rate.
    struct Fixed(ClockTime);

    impl ParentClock for Fixed {
        fn time(&mut self, _: f64) -> ClockTime {
            self.0
        }

        fn rate_from(&mut self, _: f64, _: &mut Vec<Ease>) -> (f64, f64) {
            (self.0.rate, f64::INFINITY)
        }
    }
}
