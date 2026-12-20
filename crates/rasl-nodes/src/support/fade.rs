//! Fade-on-set: a helper a node uses to ease a setting a reload changes in place, over the
//! reload's transition time ([`rasl_graph::Node::apply_update_eased`]), instead of stepping.
//!
//! [`Eased`] runs on the show thread and allocates nothing. Its clock is
//! [`rasl_graph::TickContext::t`], in seconds, never ticks, so a fade lasts as long at any
//! tick rate. `t` is the scheduler's time since start, which today runs with the wall
//! clock; a transition is meant to last that many seconds of the wall clock, so if show time
//! is ever scaled, this must follow the wall clock, not the scaled time. A fade starts at the
//! node's first pull after the reload: a node pulled only by a slow sink, or one that returns
//! before reading its setting, starts late, but still runs the whole curve. The curve is
//! [`rasl_signal::quintic`].
//!
//! Only settings the node's output is continuous in are eased (a level, a mix, a width);
//! a setting that selects, thresholds or counts steps. At 0 s an [`Eased`] returns the new
//! value bit for bit, so a node computes what it computed before fades existed.
//!
//! A rate whose phase is integrated (Waveform's and Twinkle's frequencies) eases through
//! [`crate::support::Phase`], which keeps the phase continuous.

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
    /// exactly. A `to` equal to the current target changes nothing, so a reload that edits
    /// another setting neither restarts nor cuts a fade in progress.
    pub fn retarget(&mut self, to: f64, seconds: f64) {
        if to == self.to {
            return;
        }
        let showing = self.value();
        // `seconds > 0.0` is false for NaN too
        if !(seconds > 0.0 && seconds.is_finite()) {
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
    fn an_unchanged_target_leaves_a_fade_alone_at_any_transition() {
        let mut e = Eased::new(0.0);
        e.retarget(1.0, 1.0);
        e.at(0.0);
        let showing = e.at(0.5);
        e.retarget(1.0, 0.0); // a 0 s reload that edits another setting
        e.retarget(1.0, 5.0); // and one with a longer transition
        assert_eq!(e.at(0.5), showing, "neither cut nor restarted");
        assert_eq!(e.at(1.0), 1.0, "ends on the original schedule");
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
}
