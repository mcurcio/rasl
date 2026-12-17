//! Fade-on-set: helpers a node uses to ease a setting a reload changes in place, over the
//! reload's transition time ([`rasl_graph::Node::apply_update_eased`]), instead of stepping.
//!
//! Both run on the show thread and allocate nothing after they are built (a [`PhaseFade`]
//! allocates only in [`PhaseFade::resize`], on a shape change). Time is seconds of
//! [`rasl_graph::TickContext::t`], never ticks, so a fade lasts as long at any tick rate. A
//! fade starts at the first pull after the reload, so a node pulled late starts late but
//! still runs the whole curve. The curve is [`rasl_signal::quintic`].
//!
//! At 0 s both step exactly: an [`Eased`] returns the new value bit for bit, and a
//! [`PhaseFade`] adds no offset at all, so a node that uses them computes what it computed
//! before fades existed.

use rasl_signal::quintic;

/// A level (a gain, a mix, a width) that eases to a new value. It remembers the last value it
/// returned, so a reload in the middle of a fade starts the new fade from what is showing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Eased {
    /// The value [`Eased::at`] last returned, or the starting value.
    last: f64,
    from: f64,
    to: f64,
    /// When the fade began, set by the first [`Eased::at`] after [`Eased::retarget`].
    start: Option<f64>,
    seconds: f64,
    fading: bool,
}

impl Eased {
    /// Holding `value`, with no fade.
    pub const fn new(value: f64) -> Self {
        Self {
            last: value,
            from: value,
            to: value,
            start: None,
            seconds: 0.0,
            fading: false,
        }
    }

    /// Move to `to` over `seconds`, from the value last shown, starting at the next
    /// [`Eased::at`]. `seconds` of 0 or less (or NaN) steps: the next `at` returns `to`
    /// exactly. A new value equal to the one showing and not fading changes nothing.
    pub fn retarget(&mut self, to: f64, seconds: f64) {
        let showing = self.value();
        // `seconds > 0.0` is false for NaN too
        if !(seconds > 0.0 && seconds.is_finite()) || (!self.fading && showing == to) {
            *self = Self::new(to);
            return;
        }
        self.from = showing;
        self.to = to;
        self.start = None;
        self.seconds = seconds;
        self.fading = true;
    }

    /// The value at `t` seconds (the tick's `t`): the quintic ease from the value showing at
    /// the reload to the new one, then the new one exactly. Call once per pull, before
    /// reading [`Eased::value`].
    pub fn at(&mut self, t: f64) -> f64 {
        if !self.fading {
            return self.to;
        }
        let start = *self.start.get_or_insert(t);
        let x = (t - start) / self.seconds;
        if x >= 1.0 {
            *self = Self::new(self.to);
            return self.to;
        }
        let v = self.from + (self.to - self.from) * quintic(x);
        self.last = v;
        v
    }

    /// The value showing: the one [`Eased::at`] last returned while fading, else the target.
    pub fn value(&self) -> f64 {
        if self.fading {
            self.last
        } else {
            self.to
        }
    }

    /// The value it is moving to (the setting as configured).
    pub fn target(&self) -> f64 {
        self.to
    }

    /// Whether a fade is in progress (the node's output depends on when the reload came).
    pub fn is_fading(&self) -> bool {
        self.fading
    }
}

/// The phase of a node whose phase is `rate * t * speed_i` per channel `i` (a frequency in
/// cycles per second, times a per-channel speed multiplier). When a reload changes the rate,
/// each channel keeps the phase it shows, then eases back onto `new_rate * t * speed_i`
/// (mod 1) over the transition, the short way round, so once the fade ends the node is a
/// function of `t` again.
///
/// Per pull: [`PhaseFade::begin`] once with the tick's `t` and each channel's speed, then
/// add [`PhaseFade::offset`] (cycles) to each channel's phase before wrapping it. While no
/// fade runs, `begin` returns `None` and the node computes its phase as it always has.
///
/// A channel whose speed changes during a fade (a live speed input) moves as that change
/// makes it move; the fade keeps only the edit itself continuous.
#[derive(Debug, Clone, PartialEq)]
pub struct PhaseFade {
    rate: f64,
    /// A reload not yet seen by a pull: the rate shown before it, and the transition.
    pending: Option<(f64, f64)>,
    /// Per channel: its offset in cycles at the start of the fade, in [-0.5, 0.5).
    offsets: Vec<f64>,
    start: f64,
    seconds: f64,
    fading: bool,
}

/// `x` wrapped into [-0.5, 0.5): the shortest way round, in cycles.
fn shortest(x: f64) -> f64 {
    x - (x + 0.5).floor()
}

impl PhaseFade {
    /// At `rate`, for `channels` channels (allocates the per-channel offsets).
    pub fn new(rate: f64, channels: usize) -> Self {
        Self {
            rate,
            pending: None,
            offsets: vec![0.0; channels],
            start: 0.0,
            seconds: 0.0,
            fading: false,
        }
    }

    /// The rate it is at (the setting as configured).
    pub fn rate(&self) -> f64 {
        self.rate
    }

    /// The number of channels it has offsets for.
    pub fn channels(&self) -> usize {
        self.offsets.len()
    }

    /// Size the offsets for `channels` channels, allocating, and end any fade (on a shape
    /// change, which jumps anyway). Does nothing when the size is unchanged.
    pub fn resize(&mut self, channels: usize) {
        if self.offsets.len() != channels {
            self.offsets = vec![0.0; channels];
            self.pending = None;
            self.fading = false;
        }
    }

    /// Change the rate, fading over `seconds` from the next [`PhaseFade::begin`]; 0 or less
    /// (or NaN) steps onto the new rate at once, with no offset. Two reloads before a pull
    /// fade from the rate shown before the first.
    pub fn retarget(&mut self, rate: f64, seconds: f64) {
        if !(seconds > 0.0 && seconds.is_finite()) {
            self.pending = None;
            self.fading = false;
        } else if rate != self.rate || self.pending.is_some() {
            let shown = self.pending.map_or(self.rate, |(from, _)| from);
            self.pending = Some((shown, seconds));
        }
        self.rate = rate;
    }

    /// Start of a pull at `t`: take in a pending reload (each channel's offset becomes the
    /// phase it shows minus its phase at the new rate, `speed(i)` being channel `i`'s
    /// multiplier), then return how much of each offset still applies (1 at the reload,
    /// easing to 0), or `None` when no fade runs.
    pub fn begin(&mut self, t: f64, speed: impl Fn(usize) -> f64) -> Option<f64> {
        if let Some((from, seconds)) = self.pending.take() {
            let weight = self.weight(t).unwrap_or(0.0);
            let cycles = (from - self.rate) * t;
            for (i, offset) in self.offsets.iter_mut().enumerate() {
                *offset = shortest(*offset * weight + cycles * speed(i));
            }
            self.start = t;
            self.seconds = seconds;
            self.fading = true;
        }
        let weight = self.weight(t);
        if weight.is_none() {
            self.fading = false;
        }
        weight
    }

    fn weight(&self, t: f64) -> Option<f64> {
        if !self.fading {
            return None;
        }
        let x = (t - self.start) / self.seconds;
        (x < 1.0).then(|| 1.0 - quintic(x))
    }

    /// Channel `i`'s offset in cycles, given the weight [`PhaseFade::begin`] returned; 0 for
    /// a channel past the offsets' size.
    pub fn offset(&self, i: usize, weight: f64) -> f64 {
        self.offsets.get(i).map_or(0.0, |o| o * weight)
    }

    /// Whether a fade is in progress or waits for the next pull.
    pub fn is_fading(&self) -> bool {
        self.fading || self.pending.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eased_holds_until_retargeted_then_eases_from_the_first_pull() {
        let mut e = Eased::new(0.2);
        assert_eq!(e.at(5.0), 0.2);
        e.retarget(1.0, 2.0);
        assert!(e.is_fading());
        assert_eq!(
            e.at(10.0),
            0.2,
            "the fade starts at the first pull after the reload"
        );
        assert!(
            (e.at(11.0) - 0.6).abs() < 1e-12,
            "half way at half the time"
        );
        assert_eq!(e.at(12.0), 1.0);
        assert!(!e.is_fading());
        assert_eq!(e.at(100.0), 1.0);
    }

    #[test]
    fn eased_steps_bit_for_bit_at_zero_seconds() {
        let mut e = Eased::new(0.1);
        let to = 0.123_456_789_012_345_67;
        e.retarget(to, 0.0);
        assert_eq!(e.at(1.0).to_bits(), to.to_bits());
        e.retarget(0.5, f64::NAN);
        assert_eq!(e.at(1.0), 0.5);
        e.retarget(0.7, -1.0);
        assert_eq!(e.at(1.0), 0.7);
    }

    #[test]
    fn eased_retargets_mid_fade_from_what_is_showing() {
        let mut e = Eased::new(0.0);
        e.retarget(1.0, 1.0);
        e.at(0.0);
        let showing = e.at(0.5);
        e.retarget(0.0, 1.0);
        assert_eq!(e.at(0.6), showing, "no jump at the second reload");
        assert_eq!(e.at(1.6), 0.0);
    }

    #[test]
    fn eased_is_continuous_and_monotonic() {
        let mut e = Eased::new(2.0);
        e.retarget(-1.0, 0.5);
        let mut last = e.at(0.0);
        for k in 1..=60 {
            let v = e.at(f64::from(k) / 100.0);
            assert!(v <= last && last - v < 0.12, "{last} -> {v}");
            last = v;
        }
        assert_eq!(last, -1.0);
    }

    /// Each channel's wrapped phase, as a node computes it.
    fn phases(f: &mut PhaseFade, t: f64, speeds: &[f64]) -> Vec<f64> {
        let w = f.begin(t, |i| speeds[i]);
        speeds
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let p = f.rate() * t * s + w.map_or(0.0, |w| f.offset(i, w));
                p - p.floor()
            })
            .collect()
    }

    fn close_mod_1(a: f64, b: f64) -> bool {
        let d = (a - b).abs();
        d.min(1.0 - d) < 1e-9
    }

    #[test]
    fn a_rate_change_keeps_every_channels_phase_then_lands_on_the_new_rate() {
        let speeds = [1.0, 1.5, 0.37, 2.9];
        let mut f = PhaseFade::new(0.8, speeds.len());
        let t0 = 1234.567;
        let before: Vec<f64> = speeds.iter().map(|s| (0.8 * t0 * s) % 1.0).collect();
        f.retarget(2.3, 1.0);
        let at_edit = phases(&mut f, t0, &speeds);
        for (a, b) in at_edit.iter().zip(&before) {
            assert!(close_mod_1(*a, *b), "{a} vs {b}");
        }
        // continuous through the fade: no step bigger than the rates allow
        let mut last = at_edit;
        for k in 1..=110 {
            let t = t0 + f64::from(k) / 100.0;
            let now = phases(&mut f, t, &speeds);
            for (i, (a, b)) in now.iter().zip(&last).enumerate() {
                let d = (a - b).abs().min(1.0 - (a - b).abs());
                assert!(d < 0.12, "channel {i} jumped {d} at {t}");
            }
            last = now;
        }
        assert!(!f.is_fading());
        assert_eq!(
            f.begin(t0 + 5.0, |_| 1.0),
            None,
            "after the fade, no offset at all"
        );
    }

    #[test]
    fn a_rate_change_at_zero_seconds_adds_nothing() {
        let mut f = PhaseFade::new(1.0, 3);
        f.retarget(2.0, 0.0);
        assert_eq!(f.begin(10.0, |_| 1.0), None);
        assert!(!f.is_fading());
    }

    #[test]
    fn a_second_change_mid_fade_starts_from_what_is_showing() {
        let speeds = [1.0, 1.7];
        let mut f = PhaseFade::new(1.0, 2);
        f.retarget(3.0, 2.0);
        phases(&mut f, 100.0, &speeds);
        let showing = phases(&mut f, 100.8, &speeds);
        f.retarget(0.5, 2.0);
        let after = phases(&mut f, 100.8, &speeds);
        for (a, b) in after.iter().zip(&showing) {
            assert!(close_mod_1(*a, *b), "{a} vs {b}");
        }
    }

    #[test]
    fn a_resize_ends_the_fade() {
        let mut f = PhaseFade::new(1.0, 2);
        f.retarget(2.0, 1.0);
        f.resize(3);
        assert!(!f.is_fading());
        assert_eq!(f.channels(), 3);
    }
}
