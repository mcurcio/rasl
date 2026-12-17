//! Integrated phase (time model T4): how many cycles a periodic node (Waveform, Twinkle) has
//! run, on its show clock, with a frequency that eases on a reload and per-channel speeds that
//! may change on any tick.
//!
//! Each channel `i` keeps an anchor `(s_i, c_i, v_i)`: its cycles `c_i` at show time `s_i`,
//! and the speed multiplier `v_i` it has run at since. Between changes its cycles are the
//! closed form
//!
//! ```text
//! cycles_i(s) = c_i + (f · (s − s_i)) · v_i
//! ```
//!
//! with `f` the frequency in Hz. A change re-anchors at the show time it is seen, so the
//! phase never jumps:
//!
//! - a speed change re-anchors that channel (`c_i` = its cycles at the old speed);
//! - a frequency change re-anchors every channel. A reload's new frequency eases over the
//!   reload's transition on the wall clock ([`Eased`]); while it eases, each pull integrates
//!   the interval since the last by the trapezoid rule over the frequency, and once it lands
//!   the closed form resumes from the anchors.
//!
//! With no change since the start, every anchor is `(0, 0, v_i)`, so a channel's cycles are
//! `(f · s) · v_i` bit for bit: Python's `frac(f · t · speed)` on the root clock, where
//! `s == t`. A non-finite speed is used for its own pulls only and never anchored, so one bad
//! frame does not poison the phase.
//!
//! Nothing allocates after [`Phase::new`] (or the first [`Phase::resize`] to a size).

use crate::support::Eased;

/// One channel's anchor.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Anchor {
    /// Show time of the anchor, in seconds of the node's clock.
    s: f64,
    /// Cycles run by then.
    cycles: f64,
    /// The speed multiplier since then.
    speed: f64,
}

const START: Anchor = Anchor {
    s: 0.0,
    cycles: 0.0,
    speed: 1.0,
};

/// The integrated phase of a fixed number of channels. See the module docs.
#[derive(Debug, Clone)]
pub struct Phase {
    frequency: Eased,
    /// The frequency the anchors run at: [`Eased::at`]'s last value.
    rate: f64,
    anchors: Vec<Anchor>,
    /// Whether the speeds have been read once: the first speeds are taken as the start's.
    started: bool,
    /// The show time of the last [`Phase::advance`].
    last_s: f64,
}

impl Phase {
    /// `channels` channels at `frequency` Hz, from 0 cycles at show time 0.
    pub fn new(frequency: f64, channels: usize) -> Self {
        Self {
            frequency: Eased::new(frequency),
            rate: frequency,
            anchors: vec![START; channels],
            started: false,
            last_s: 0.0,
        }
    }

    /// Set the number of channels: a new size starts every channel over from 0 cycles at
    /// show time 0 (as a node built fresh would). The same size changes nothing.
    pub fn resize(&mut self, channels: usize) {
        if self.anchors.len() != channels {
            self.anchors.clear();
            self.anchors.resize(channels, START);
            self.started = false;
        }
    }

    /// The number of channels.
    pub fn len(&self) -> usize {
        self.anchors.len()
    }

    /// Whether it has no channels.
    pub fn is_empty(&self) -> bool {
        self.anchors.is_empty()
    }

    /// Move to `frequency` Hz over `seconds` of the wall clock, from the frequency showing,
    /// starting at the next [`Phase::advance`]. 0 s steps the frequency, still without a
    /// phase jump.
    pub fn retarget(&mut self, frequency: f64, seconds: f64) {
        self.frequency.retarget(frequency, seconds);
    }

    /// The frequency the node is set to (where an ease is heading).
    pub fn target(&self) -> f64 {
        self.frequency.target()
    }

    /// The frequency running now.
    pub fn rate(&self) -> f64 {
        self.rate
    }

    /// Whether nothing has re-anchored it: every channel's cycles are still
    /// `(f · s) · v`, a function of show time alone (so the node can be Pure).
    pub fn at_start(&self) -> bool {
        !self.frequency.is_fading()
            && self.rate == self.frequency.target()
            && self.anchors.iter().all(|a| a.s == 0.0 && a.cycles == 0.0)
    }

    /// Whether the frequency is easing.
    pub fn is_fading(&self) -> bool {
        self.frequency.is_fading()
    }

    /// Bring the anchors to this pull: show time `s` (`tick.show.t`), wall time `wall`
    /// (`tick.t`, which a reload's ease runs on), and each channel's speed multiplier.
    /// Call once per pull, before [`Phase::cycles`].
    pub fn advance(&mut self, s: f64, wall: f64, speed: impl Fn(usize) -> f64) {
        let easing = self.frequency.is_fading();
        let rate = self.frequency.at(wall);
        if !self.started {
            self.started = true;
            self.rate = rate;
            for (i, anchor) in self.anchors.iter_mut().enumerate() {
                let v = speed(i);
                if v.is_finite() {
                    anchor.speed = v;
                }
            }
            self.last_s = s;
            return;
        }
        if rate != self.rate {
            // An ease: the trapezoid over this pull's interval. A step (a 0 s reload) takes
            // effect at this pull, so the interval before it ran at the old frequency
            let mean = if easing {
                0.5 * (self.rate + rate)
            } else {
                self.rate
            };
            for anchor in &mut self.anchors {
                anchor.cycles = cycles_at(anchor, self.rate, self.last_s)
                    + (mean * (s - self.last_s)) * anchor.speed;
                anchor.s = s;
            }
            self.rate = rate;
        }
        for (i, anchor) in self.anchors.iter_mut().enumerate() {
            let v = speed(i);
            if v != anchor.speed && v.is_finite() {
                anchor.cycles = cycles_at(anchor, self.rate, s);
                anchor.s = s;
                anchor.speed = v;
            }
        }
        self.last_s = s;
    }

    /// The node moved to another show clock: the show time it would have read as `from`
    /// reads `to` from now on. Every anchor and the last pull's time shift by `to - from`,
    /// so the phase carries on from where it was instead of jumping to the new clock's
    /// `f · s` (a phase not started yet starts from the new clock, as a fresh one would).
    /// The phase is no longer at its start afterwards unless the clocks agreed, and it keeps
    /// the offset it brought: an identical node built fresh on the new clock runs out of
    /// step with it by that offset (continuity over alignment, Matt 2026-12-17).
    pub fn rebase(&mut self, from: f64, to: f64) {
        let shift = to - from;
        if !self.started || shift == 0.0 || !shift.is_finite() {
            return;
        }
        for anchor in &mut self.anchors {
            anchor.s += shift;
        }
        self.last_s += shift;
    }

    /// Channel `i`'s cycles at show time `s`, unreduced (take the fraction for the phase).
    /// `speed` is this pull's speed multiplier for the channel: the anchored one unless it is
    /// non-finite, which [`Phase::advance`] does not anchor.
    pub fn cycles(&self, i: usize, s: f64, speed: f64) -> f64 {
        let anchor = &self.anchors[i];
        if speed.is_finite() {
            cycles_at(anchor, self.rate, s)
        } else {
            anchor.cycles + (self.rate * (s - anchor.s)) * speed
        }
    }
}

/// An anchor's cycles at show time `s` running at `rate` Hz.
fn cycles_at(anchor: &Anchor, rate: f64, s: f64) -> f64 {
    anchor.cycles + (rate * (s - anchor.s)) * anchor.speed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(phase: &mut Phase, s: f64, speeds: &[f64]) -> Vec<f64> {
        phase.advance(s, s, |i| speeds[i]);
        (0..speeds.len())
            .map(|i| phase.cycles(i, s, speeds[i]))
            .collect()
    }

    #[test]
    fn test_without_changes_cycles_are_frequency_times_time_times_speed_bit_for_bit() {
        let mut phase = Phase::new(0.37, 3);
        let speeds = [1.0, 2.5, 0.3];
        for k in 0..500 {
            let s = 12345.678 + f64::from(k) / 60.0;
            let got = run(&mut phase, s, &speeds);
            for (i, &v) in speeds.iter().enumerate() {
                assert_eq!(got[i].to_bits(), ((0.37 * s) * v).to_bits());
            }
        }
    }

    #[test]
    fn test_a_speed_change_keeps_the_phase_and_then_runs_at_the_new_speed() {
        let mut phase = Phase::new(1.0, 1);
        run(&mut phase, 0.0, &[1.0]);
        let before = run(&mut phase, 2.0, &[1.0])[0];
        let at = run(&mut phase, 2.0, &[3.0])[0];
        assert_eq!(before, at);
        let after = run(&mut phase, 2.5, &[3.0])[0];
        assert!((after - (2.0 + 1.5)).abs() < 1e-12, "{after}");
    }

    #[test]
    fn test_a_frequency_ease_keeps_the_phase_continuous_and_lands_on_the_new_rate() {
        let mut phase = Phase::new(1.0, 1);
        let mut s = 0.0;
        let mut last = run(&mut phase, s, &[1.0])[0];
        for _ in 0..60 {
            s += 1.0 / 60.0;
            last = run(&mut phase, s, &[1.0])[0];
        }
        phase.retarget(3.0, 1.0);
        let mut steps = Vec::new();
        for _ in 0..120 {
            s += 1.0 / 60.0;
            let now = run(&mut phase, s, &[1.0])[0];
            steps.push((now - last) * 60.0);
            last = now;
        }
        // Instantaneous frequency moves from 1 to 3 without leaving that range
        assert!(
            steps
                .iter()
                .all(|&f| (1.0 - 1e-9..=3.0 + 1e-9).contains(&f)),
            "{steps:?}"
        );
        assert!((steps.last().unwrap() - 3.0).abs() < 1e-9);
        // Monotonic within an ease of a quintic (non-decreasing rate)
        assert!(steps.windows(2).all(|w| w[1] >= w[0] - 1e-9));
    }

    #[test]
    fn test_a_zero_second_frequency_step_does_not_jump_the_phase() {
        let mut phase = Phase::new(1.0, 1);
        run(&mut phase, 0.0, &[1.0]);
        let before = run(&mut phase, 4.25, &[1.0])[0];
        phase.retarget(2.0, 0.0);
        let at = run(&mut phase, 4.25, &[1.0])[0];
        assert_eq!(before, at);
        let after = run(&mut phase, 4.5, &[1.0])[0];
        assert!((after - (4.25 + 0.5)).abs() < 1e-12);
        // A step between pulls takes effect at the next pull: the interval before it ran at
        // the old frequency
        phase.retarget(1.0, 0.0);
        let stepped = run(&mut phase, 5.0, &[1.0])[0];
        assert!((stepped - (4.75 + 1.0)).abs() < 1e-12, "{stepped}");
    }

    #[test]
    fn test_a_non_finite_speed_is_used_for_its_pull_only() {
        let mut phase = Phase::new(1.0, 1);
        run(&mut phase, 0.0, &[2.0]);
        assert!(run(&mut phase, 1.0, &[f64::NAN])[0].is_nan());
        assert_eq!(run(&mut phase, 2.0, &[2.0])[0], 4.0);
    }

    #[test]
    fn test_the_first_speeds_are_the_starts() {
        let mut phase = Phase::new(0.5, 2);
        let got = run(&mut phase, 100.0, &[4.0, 0.25]);
        assert_eq!(got, [(0.5 * 100.0) * 4.0, (0.5 * 100.0) * 0.25]);
    }

    #[test]
    fn test_a_rebase_carries_the_phase_on_from_where_it_was() {
        let mut phase = Phase::new(0.5, 2);
        let speeds = [1.0, 2.0];
        run(&mut phase, 10.0, &speeds);
        let before = run(&mut phase, 10.5, &speeds);
        // The node moves to a clock that shows 3.0 where the old one showed 10.5
        phase.rebase(10.5, 3.0);
        assert_eq!(run(&mut phase, 3.0, &speeds), before);
        let after = run(&mut phase, 3.5, &speeds);
        for (i, v) in speeds.iter().enumerate() {
            assert!((after[i] - (before[i] + 0.5 * 0.5 * v)).abs() < 1e-12);
        }
        assert!(!phase.at_start());
        // Not started yet: a fresh phase starts from the new clock, as a new node would
        let mut fresh = Phase::new(0.5, 1);
        fresh.rebase(10.0, 3.0);
        assert_eq!(run(&mut fresh, 3.0, &[1.0]), [1.5]);
    }
}
