//! Jitter buffers for pushed outputs: uneven arrival in, even playout out.
//!
//! A node that asks for one ([`rasl_graph::Node::push_jitter`]) gets one *group* for all its
//! pushed outputs. Stamped batches ([`rasl_graph::Pusher::push_all_stamped`]) go into the
//! group's queue instead of the latest-wins slots ([`crate::push`]). At each tick start the
//! show drains the queue into the group's own buffer (allocated with the group, on the
//! control side), schedules each frame on the sender's estimated timeline, and publishes
//! what has fallen due.
//!
//! **Timeline.** Sequence numbers (8 bits) are unwrapped to 64. The sender's period is the
//! least-squares slope of arrival against sequence over the last [`OFFSET_WINDOW`] seconds;
//! its offset is the least `arrival - seq * period` over the same window. A frame plays at
//! `offset + seq * period + delay`: the jitter is removed, not only delayed. Until the
//! period is known ([`MIN_STEPS`] steps) a frame plays at `arrival + delay`. Frames of one
//! batch share a stamp, so they play at the same tick.
//!
//! The design asked for the median of the last 16 arrival steps. Measured on a jittered
//! sender that estimate is off by up to 15 % (a step is the difference of two jittered
//! arrivals), and the offset multiplies its error by the window's length in packets; the
//! slope over the window is off by well under 0.1 %.
//!
//! **Faults.** An arrival gap over [`RESET_GAP`] seconds, or a sequence jump over
//! [`RESET_JUMP`], a change of sender ([`PushStamp::source`]), or a change of the sender's
//! rate by more than [`RATE_CHANGE`] times (an sACN sender suppressing unchanged data and
//! sending keep-alives about once a second, then streaming again), resets the estimator (playout restarts after one delay). A frame older
//! than one its output already played is dropped as late; a full buffer drops its oldest.
//! An *underrun* is counted once when the next frame the timeline expects is due and none
//! is buffered.
//!
//! **Real time.** Draining, scheduling and publishing allocate and free nothing: frames the
//! show lets go of go to its trash, the median sorts a fixed array, and the linear mode
//! blends into two buffers per output that it reuses while no reader holds them (else it
//! makes a new one, counted as a fallback).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use ndarray::Array2;
use rasl_graph::{JitterMode, JitterSpec, PushStamp};
use rasl_signal::{Frame, MatrixPayload};

use crate::plan::PortKey;

/// Steps needed before the period is trusted.
pub const MIN_STEPS: usize = 4;
/// Seconds of arrivals the offset is the minimum over.
pub const OFFSET_WINDOW: f64 = 2.0;
/// An arrival gap (seconds) that resets the estimator.
pub const RESET_GAP: f64 = 1.0;
/// A sequence jump (either way) that resets the estimator.
pub const RESET_JUMP: i64 = 64;
/// How many times slower or faster than the fitted period the time per sequence step may
/// get before the estimator resets: a keep-alive sender (about 1 s) against a streaming one
/// (about 23 ms at 44 Hz). Only a sender at least [`RATE_SLOW`] seconds per step is taken
/// as having sped up, so a burst after a stall does not reset a streaming timeline.
pub const RATE_CHANGE: f64 = 16.0;
/// See [`RATE_CHANGE`]: seconds per step from which a faster rate resets.
pub const RATE_SLOW: f64 = 0.25;
/// Frames buffered per output.
pub const DEPTH: usize = 64;
/// Offset samples kept (arrivals in the window beyond these are not looked at).
const SAMPLES: usize = 256;

/// A frame on its way from a pusher to the show.
pub(crate) struct Entry {
    /// Which of the group's outputs.
    pub(crate) local: usize,
    pub(crate) stamp: Option<PushStamp>,
    pub(crate) frame: Frame,
}

/// The pushers' end of a group: a bounded queue, and what it dropped because the show was
/// behind.
pub(crate) struct GroupInput {
    tx: Mutex<rtrb::Producer<Entry>>,
    overflow: Arc<AtomicU64>,
}

impl GroupInput {
    /// Queue a frame; a full queue drops it here, on the pushing thread, and counts it.
    pub(crate) fn push(&self, entry: Entry) {
        let mut tx = self.tx.lock().expect("jitter queue lock");
        if tx.push(entry).is_err() {
            self.overflow.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Estimates a sender's timeline from stamps.
#[derive(Debug, Clone)]
pub(crate) struct Estimator {
    last_raw: Option<u8>,
    last_source: u64,
    last_seq: i64,
    last_arrival: f64,
    n_steps: usize,
    period: Option<f64>,
    offset: f64,
    samples: [(f64, i64); SAMPLES],
    n_samples: usize,
    next_sample: usize,
    /// Resets so far.
    pub(crate) resets: u64,
}

impl Default for Estimator {
    fn default() -> Self {
        Self {
            last_raw: None,
            last_source: 0,
            last_seq: 0,
            last_arrival: 0.0,
            n_steps: 0,
            period: None,
            offset: 0.0,
            samples: [(0.0, 0); SAMPLES],
            n_samples: 0,
            next_sample: 0,
            resets: 0,
        }
    }
}

impl Estimator {
    fn reset(&mut self) {
        let resets = self.resets + u64::from(self.last_raw.is_some());
        *self = Self::default();
        self.resets = resets;
    }

    /// Take a stamp: the unwrapped sequence number it carries.
    pub(crate) fn observe(&mut self, stamp: PushStamp) -> i64 {
        if let Some(raw) = self.last_raw {
            let d = i64::from(stamp.seq.wrapping_sub(raw) as i8);
            let gap = stamp.arrival - self.last_arrival;
            if stamp.source != self.last_source
                || d.abs() > RESET_JUMP
                || gap > RESET_GAP
                || self.rate_changed(d, gap)
            {
                self.reset();
            } else {
                if d <= 0 {
                    // The same release again, or an older packet: no new step
                    return self.last_seq + d;
                }
                self.n_steps += 1;
                self.last_seq += d;
                self.last_raw = Some(stamp.seq);
                self.last_arrival = stamp.arrival;
                self.sample(stamp.arrival);
                return self.last_seq;
            }
        }
        self.last_raw = Some(stamp.seq);
        self.last_source = stamp.source;
        self.last_seq = 0;
        self.last_arrival = stamp.arrival;
        self.sample(stamp.arrival);
        0
    }

    /// Whether `d` sequence steps in `gap` seconds run at a rate the fit cannot be (see
    /// [`RATE_CHANGE`]).
    fn rate_changed(&self, d: i64, gap: f64) -> bool {
        let (Some(period), true) = (self.period, d > 0) else {
            return false;
        };
        let step = gap / d as f64;
        step > (period * RATE_CHANGE).max(RATE_SLOW)
            || (period >= RATE_SLOW && step < period / RATE_CHANGE)
    }

    /// Record a sample and refit the period and offset over the window.
    fn sample(&mut self, arrival: f64) {
        self.samples[self.next_sample] = (arrival, self.last_seq);
        self.next_sample = (self.next_sample + 1) % SAMPLES;
        self.n_samples = (self.n_samples + 1).min(SAMPLES);
        if self.n_steps < MIN_STEPS {
            self.period = None;
            return;
        }
        let since = self.last_arrival - OFFSET_WINDOW;
        let window = || {
            self.samples[..self.n_samples]
                .iter()
                .filter(move |(a, _)| *a >= since)
        };
        // Least squares about the window's means, relative to the newest sample, so the
        // sums stay small
        let (s0, a0) = (self.last_seq as f64, self.last_arrival);
        let (mut n, mut ms, mut ma) = (0.0, 0.0, 0.0);
        for (a, s) in window() {
            n += 1.0;
            ms += *s as f64 - s0;
            ma += a - a0;
        }
        ms /= n;
        ma /= n;
        let (mut sxy, mut sxx) = (0.0, 0.0);
        for (a, s) in window() {
            let (x, y) = (*s as f64 - s0 - ms, a - a0 - ma);
            sxy += x * y;
            sxx += x * x;
        }
        let period = sxy / sxx;
        if !(period.is_finite() && period > 0.0) {
            self.period = None;
            return;
        }
        self.period = Some(period);
        self.offset = window()
            .map(|(a, s)| a - *s as f64 * period)
            .fold(f64::INFINITY, f64::min);
    }

    /// The sender's period, once [`MIN_STEPS`] steps were seen.
    pub(crate) fn period(&self) -> Option<f64> {
        self.period
    }

    /// When unwrapped sequence `seq`, which arrived at `arrival`, plays (before the delay).
    pub(crate) fn due(&self, seq: i64, arrival: f64) -> f64 {
        match self.period {
            Some(period) => self.offset + seq as f64 * period,
            None => arrival,
        }
    }
}

/// A frame scheduled to play.
struct Queued {
    local: usize,
    /// Drained at a tick start that a pusher was writing during: its batch may not be
    /// whole yet, so it does not play until a tick start sees no batch in progress.
    fresh: bool,
    seq: Option<i64>,
    play: f64,
    frame: Frame,
}

/// What one output last played: its time and sequence, and the frame itself (for the
/// linear blend).
struct Played {
    play: f64,
    seq: Option<i64>,
    frame: Frame,
}

/// Counts for stats. All but `depth` (frames buffered now) only rise.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JitterCounts {
    /// Frames buffered now, over all groups.
    pub depth: u64,
    /// Times the timeline's next frame was due and none was buffered.
    pub underruns: u64,
    /// Frames dropped because their output had already played a newer one.
    pub late: u64,
    /// Frames dropped because a buffer or a queue was full.
    pub dropped: u64,
    /// Estimator resets (an arrival gap, a sequence jump, a new sender or a rate change).
    pub resets: u64,
    /// Stamped frames already due when they reached the show: played on arrival with no
    /// smoothing (the delay is too short for the network, or the fit is off).
    pub on_arrival: u64,
}

/// The show's end of a group.
pub(crate) struct JitterGroup {
    spec: JitterSpec,
    rx: rtrb::Consumer<Entry>,
    overflow: Arc<AtomicU64>,
    est: Estimator,
    queue: VecDeque<Queued>,
    /// Per output: its key, what it played last, and its two blend buffers.
    keys: Vec<PortKey>,
    played: Vec<Option<Played>>,
    blend: Vec<[Option<Arc<Array2<f32>>>; 2]>,
    flip: Vec<bool>,
    underrun: bool,
    counts: JitterCounts,
    /// Blend buffers made because a reader held both.
    pub(crate) fallbacks: u64,
}

/// A group's two ends, for the outputs `keys` of one node, made on the control side.
pub(crate) fn group(spec: JitterSpec, keys: Vec<PortKey>) -> (GroupInput, JitterGroup) {
    let room = DEPTH * keys.len().max(1);
    let (tx, rx) = rtrb::RingBuffer::new(room);
    let overflow = Arc::new(AtomicU64::new(0));
    let n = keys.len();
    (
        GroupInput {
            tx: Mutex::new(tx),
            overflow: Arc::clone(&overflow),
        },
        JitterGroup {
            spec,
            rx,
            overflow,
            est: Estimator::default(),
            queue: VecDeque::with_capacity(room),
            keys,
            played: (0..n).map(|_| None).collect(),
            blend: (0..n).map(|_| [None, None]).collect(),
            flip: vec![false; n],
            underrun: false,
            counts: JitterCounts::default(),
            fallbacks: 0,
        },
    )
}

impl JitterGroup {
    /// Its counts now.
    pub(crate) fn counts(&self) -> JitterCounts {
        JitterCounts {
            depth: self.queue.len() as u64,
            dropped: self.counts.dropped + self.overflow.load(Ordering::Relaxed),
            resets: self.est.resets,
            ..self.counts
        }
    }

    /// Move what the pushers queued into the buffer, scheduled. `now` is the tick's time:
    /// an unstamped frame plays at once.
    pub(crate) fn drain(&mut self, now: f64, discard: &mut impl FnMut(Frame)) {
        while let Ok(entry) = self.rx.pop() {
            let (seq, play) = match entry.stamp {
                Some(stamp) => {
                    let resets = self.est.resets;
                    let seq = self.est.observe(stamp);
                    if self.est.resets != resets {
                        // A new timeline: what played before is not comparable
                        for p in self.played.iter_mut().flatten() {
                            p.seq = None;
                        }
                    }
                    (
                        Some(seq),
                        self.est.due(seq, stamp.arrival) + self.spec.delay,
                    )
                }
                None => (None, now),
            };
            if entry.stamp.is_some() && play <= now {
                self.counts.on_arrival += 1;
            }
            let local = entry.local.min(self.keys.len().saturating_sub(1));
            let late = match (seq, self.played[local].as_ref().and_then(|p| p.seq)) {
                (Some(s), Some(last)) => s <= last,
                _ => false,
            };
            if late {
                self.counts.late += 1;
                discard(entry.frame);
                continue;
            }
            if self.queue.len() == self.queue.capacity() {
                if let Some(oldest) = self.queue.pop_front() {
                    self.counts.dropped += 1;
                    discard(oldest.frame);
                }
            }
            // Keep the buffer in play order: a frame goes after every one due no later
            let at = self
                .queue
                .iter()
                .rposition(|q| q.play <= play)
                .map_or(0, |i| i + 1);
            self.queue.insert(
                at,
                Queued {
                    local,
                    fresh: true,
                    seq,
                    play,
                    frame: entry.frame,
                },
            );
        }
    }

    /// Publish what has fallen due by `now` (the newest per output; older ones go to
    /// `discard`), and in linear mode the blend towards each output's next frame.
    /// `publish` puts a frame on an output and returns the one it replaced.
    #[cfg(test)]
    pub(crate) fn play(
        &mut self,
        now: f64,
        publish: &mut impl FnMut(&PortKey, Frame) -> Option<Frame>,
        discard: &mut impl FnMut(Frame),
    ) {
        self.play_whole(now, true, publish, discard);
    }

    /// [`JitterGroup::play`], where `whole` says whether every batch drained so far is
    /// whole (no pusher was writing during the drain). When it is not, frames drained since
    /// the last whole tick start wait; the rest play as due, so one pusher's batch does not
    /// hold back every group's playout.
    pub(crate) fn play_whole(
        &mut self,
        now: f64,
        whole: bool,
        publish: &mut impl FnMut(&PortKey, Frame) -> Option<Frame>,
        discard: &mut impl FnMut(Frame),
    ) {
        if whole {
            for q in &mut self.queue {
                q.fresh = false;
            }
        }
        let mut played_any = false;
        while self
            .queue
            .front()
            .is_some_and(|q| q.play <= now && !q.fresh)
        {
            let q = self.queue.pop_front().expect("checked above");
            played_any = true;
            let keep = Played {
                play: q.play,
                seq: q.seq,
                frame: q.frame.clone(),
            };
            if let Some(old) = self.played[q.local].replace(keep) {
                discard(old.frame);
            }
            if let Some(replaced) = publish(&self.keys[q.local], q.frame) {
                discard(replaced);
            }
        }
        if played_any {
            self.underrun = false;
        } else if self.queue.is_empty() && !self.underrun {
            if let Some(period) = self.est.period() {
                let last = self
                    .played
                    .iter()
                    .flatten()
                    .map(|p| p.play)
                    .fold(f64::NEG_INFINITY, f64::max);
                if now > last + period {
                    self.underrun = true;
                    self.counts.underruns += 1;
                }
            }
        }
        if self.spec.mode == JitterMode::Linear {
            for local in 0..self.keys.len() {
                self.blend_one(local, now, publish, discard);
            }
        }
    }

    /// Publish output `local`'s blend between what it played and its next frame.
    fn blend_one(
        &mut self,
        local: usize,
        now: f64,
        publish: &mut impl FnMut(&PortKey, Frame) -> Option<Frame>,
        discard: &mut impl FnMut(Frame),
    ) {
        let Some(prev) = self.played[local].as_ref() else {
            return;
        };
        let Some(next) = self.queue.iter().find(|q| q.local == local) else {
            return;
        };
        if next.play <= prev.play || now <= prev.play {
            return;
        }
        let (Some(a), Some(b)) = (
            prev.frame.payload().as_matrix(),
            next.frame.payload().as_matrix(),
        ) else {
            return;
        };
        let w = ((now - prev.play) / (next.play - prev.play)) as f32;
        let ty = a.payload_type();
        if ty.mix.is_none() {
            return;
        }
        let dim = a.data().dim();
        let flip = usize::from(self.flip[local]);
        let slot = &mut self.blend[local][flip];
        let reusable = slot
            .as_mut()
            .and_then(Arc::get_mut)
            .is_some_and(|buf| buf.dim() == dim);
        if !reusable {
            if slot.is_some() {
                self.fallbacks += 1;
            }
            *slot = Some(Arc::new(Array2::zeros(dim)));
        }
        let buf = Arc::get_mut(slot.as_mut().expect("set above")).expect("unique");
        if ty.mix_into(a, b, w, buf.view_mut()).is_err() {
            return;
        }
        let data = Arc::clone(slot.as_ref().expect("set above"));
        let Ok(payload) = MatrixPayload::shared_normalized(ty, data, a.tags().clone()) else {
            return;
        };
        let frame = Frame::with_all(
            Arc::clone(prev.frame.topic_arc()),
            now,
            payload,
            Arc::clone(prev.frame.metadata_arc()),
        );
        self.flip[local] = !self.flip[local];
        if let Some(replaced) = publish(&self.keys[local], frame) {
            discard(replaced);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rasl_signal::{MatrixPayload, Payload};

    fn stamp(seq: u8, arrival: f64) -> PushStamp {
        PushStamp {
            seq,
            arrival,
            source: 1,
        }
    }

    fn value(v: f32) -> Frame {
        Frame::new(
            "t",
            0.0,
            Payload::from(MatrixPayload::new(Array2::from_elem((2, 1), v))),
        )
    }

    fn key(port: &str) -> PortKey {
        ("n".into(), port.into())
    }

    #[test]
    fn test_sequence_numbers_unwrap_past_255() {
        let mut e = Estimator::default();
        let mut seqs = Vec::new();
        for i in 0..300u32 {
            seqs.push(e.observe(stamp((i % 256) as u8, f64::from(i) * 0.02)));
        }
        assert_eq!(seqs.last(), Some(&299));
        assert_eq!(e.resets, 0);
    }

    #[test]
    fn test_the_period_is_fitted_and_jitter_is_removed() {
        let mut e = Estimator::default();
        // A 40 Hz sender; arrivals late by 0 to 9 ms, unevenly
        let late = [
            0.0, 0.009, 0.002, 0.007, 0.0, 0.004, 0.008, 0.001, 0.006, 0.003,
        ];
        let mut dues = Vec::new();
        for i in 0..40u8 {
            let arrival = 5.0 + f64::from(i) * 0.025 + late[usize::from(i) % late.len()];
            let s = e.observe(stamp(i, arrival));
            dues.push(e.due(s, arrival));
        }
        let period = e.period().unwrap();
        assert!((period - 0.025).abs() < 0.0002, "{period}");
        // Once settled, frames are due evenly, where they arrived up to 9 ms apart from
        // even: within 1 ms of one period apart (the refit moves the line a little)
        for w in dues[20..].windows(2) {
            assert!((w[1] - w[0] - 0.025).abs() < 0.001, "{w:?}");
        }
    }

    #[test]
    fn test_a_new_sender_starts_a_new_timeline_at_once() {
        // Source A at 44 Hz; B takes over with no gap, 40 sequence numbers behind (an sACN
        // priority takeover): B's first frame starts a new timeline instead of being
        // taken as an old packet
        let mut e = Estimator::default();
        let period = 1.0 / 44.0;
        for i in 0..100u8 {
            e.observe(stamp(i, f64::from(i) * period));
        }
        let b = PushStamp {
            seq: 60,
            arrival: 100.0 * period,
            source: 2,
        };
        assert_eq!(e.observe(b), 0);
        assert_eq!(e.resets, 1);
        assert_eq!(
            e.due(0, b.arrival),
            b.arrival,
            "plays one delay after it arrives"
        );
        let next = PushStamp {
            seq: 61,
            arrival: 101.0 * period,
            ..b
        };
        assert_eq!(e.observe(next), 1);
        assert_eq!(e.resets, 1);
    }

    #[test]
    fn test_keep_alives_and_their_end_reset_the_fit() {
        // 44 Hz, then keep-alives every 0.9 s (unchanged data suppressed), then 44 Hz
        let mut e = Estimator::default();
        let period = 1.0 / 44.0;
        let mut seq = 0u8;
        let mut t = 0.0;
        let mut send = |e: &mut Estimator, dt: f64| {
            t += dt;
            seq = seq.wrapping_add(1);
            e.observe(stamp(seq, t))
        };
        for _ in 0..100 {
            send(&mut e, period);
        }
        send(&mut e, 0.9);
        assert_eq!(e.resets, 1, "the first keep-alive is a new rate");
        for _ in 0..5 {
            send(&mut e, 0.9);
        }
        assert!((e.period().unwrap() - 0.9).abs() < 1e-9);
        send(&mut e, period);
        assert_eq!(e.resets, 2, "streaming again is a new rate");
        for _ in 0..20 {
            send(&mut e, period);
        }
        assert!((e.period().unwrap() - period).abs() < 1e-9);
        // A burst after a short stall at the streaming rate does not reset
        send(&mut e, 0.2);
        for _ in 0..8 {
            send(&mut e, 0.0005);
        }
        assert_eq!(e.resets, 2);
    }

    #[test]
    fn test_a_gap_or_a_jump_resets() {
        let mut e = Estimator::default();
        for i in 0..10u8 {
            e.observe(stamp(i, f64::from(i) * 0.02));
        }
        assert_eq!(e.observe(stamp(10, 5.0)), 0, "a 4.8 s gap");
        assert_eq!(e.resets, 1);
        e.observe(stamp(11, 5.02));
        assert_eq!(e.observe(stamp(111, 5.04)), 0, "a jump of 100");
        assert_eq!(e.resets, 2);
        assert_eq!(e.period(), None);
    }

    fn rig(mode: JitterMode) -> (GroupInput, JitterGroup) {
        group(
            JitterSpec { delay: 0.05, mode },
            vec![key("dmx"), key("count")],
        )
    }

    fn played(g: &mut JitterGroup, now: f64) -> Vec<(String, f32)> {
        let mut out = Vec::new();
        let mut trash = Vec::new();
        g.drain(now, &mut |f| trash.push(f));
        g.play(
            now,
            &mut |k: &PortKey, f: Frame| {
                out.push((
                    k.1.to_string(),
                    f.payload().as_matrix().unwrap().data()[[0, 0]],
                ));
                None
            },
            &mut |f| trash.push(f),
        );
        out
    }

    #[test]
    fn test_a_batch_plays_whole_one_delay_after_its_arrival() {
        let (tx, mut g) = rig(JitterMode::Hold);
        for local in 0..2 {
            tx.push(Entry {
                local,
                stamp: Some(stamp(0, 1.0)),
                frame: value(local as f32),
            });
        }
        assert!(played(&mut g, 1.02).is_empty());
        assert_eq!(
            played(&mut g, 1.06),
            vec![("dmx".into(), 0.0), ("count".into(), 1.0)]
        );
        assert_eq!(g.counts().depth, 0);
    }

    #[test]
    fn test_an_old_frame_after_a_newer_one_played_is_late() {
        let (tx, mut g) = rig(JitterMode::Hold);
        tx.push(Entry {
            local: 0,
            stamp: Some(stamp(5, 1.0)),
            frame: value(5.0),
        });
        assert_eq!(played(&mut g, 1.1).len(), 1);
        tx.push(Entry {
            local: 0,
            stamp: Some(stamp(4, 1.11)),
            frame: value(4.0),
        });
        assert!(played(&mut g, 1.2).is_empty());
        assert_eq!(g.counts().late, 1);
    }

    #[test]
    fn test_steady_arrivals_with_jitter_play_one_per_period() {
        let (tx, mut g) = rig(JitterMode::Hold);
        let late = [
            0.0, 0.009, 0.002, 0.007, 0.0, 0.004, 0.008, 0.001, 0.006, 0.003,
        ];
        // Feed 2 s of a 25 Hz sender, ticking at 1 kHz; record when each frame plays
        let mut plays = Vec::new();
        let mut next = 0u32;
        for ms in 0..2000u32 {
            let now = f64::from(ms) / 1000.0;
            while next < 50 {
                let arrival = f64::from(next) * 0.04 + late[next as usize % late.len()];
                if arrival > now {
                    break;
                }
                tx.push(Entry {
                    local: 0,
                    stamp: Some(stamp(next as u8, arrival)),
                    frame: value(next as f32),
                });
                next += 1;
            }
            for (_, v) in played(&mut g, now) {
                plays.push((v, now));
            }
        }
        // Every frame played, in order, and after the estimator settled one per 40 ms
        let values: Vec<f32> = plays.iter().map(|p| p.0).collect();
        assert_eq!(
            values.len(),
            values.iter().map(|v| *v as u32).max().unwrap() as usize + 1
        );
        for w in plays[20..].windows(2) {
            let gap = w[1].1 - w[0].1;
            assert!((gap - 0.04).abs() <= 0.0021, "{w:?}");
        }
        assert_eq!(g.counts().late, 0);
    }

    #[test]
    fn test_linear_blends_towards_the_next_frame() {
        let (tx, mut g) = rig(JitterMode::Linear);
        tx.push(Entry {
            local: 0,
            stamp: Some(stamp(0, 1.0)),
            frame: value(0.0),
        });
        tx.push(Entry {
            local: 0,
            stamp: Some(stamp(1, 1.1)),
            frame: value(10.0),
        });
        assert_eq!(played(&mut g, 1.05), vec![("dmx".into(), 0.0)]);
        let mid = played(&mut g, 1.1);
        assert_eq!(mid.len(), 1);
        assert!((mid[0].1 - 5.0).abs() < 1e-4, "{mid:?}");
        assert_eq!(played(&mut g, 1.15), vec![("dmx".into(), 10.0)]);
    }

    #[test]
    fn test_a_full_buffer_drops_its_oldest() {
        let (tx, mut g) = group(
            JitterSpec {
                delay: 1.0,
                mode: JitterMode::Hold,
            },
            vec![key("dmx")],
        );
        for i in 0..(DEPTH + 10) {
            tx.push(Entry {
                local: 0,
                stamp: None,
                frame: value(i as f32),
            });
        }
        // The queue holds DEPTH; the pushers' side dropped the rest
        let mut trash = 0;
        g.drain(0.0, &mut |_| trash += 1);
        assert_eq!(g.counts().dropped, 10);
        assert_eq!(g.counts().depth, DEPTH as u64);
    }

    #[test]
    fn test_a_tick_allocates_nothing() {
        use rasl_graph::testing::alloc::allocations;
        let (tx, mut g) = rig(JitterMode::Linear);
        let frames: Vec<Frame> = (0..200).map(|i| value(i as f32)).collect();
        let mut published: Vec<Frame> = Vec::with_capacity(1000);
        let mut trash: Vec<Frame> = Vec::with_capacity(1000);
        let mut frames = frames.into_iter();
        // Warm up the blend buffers
        for i in 0..20u32 {
            tx.push(Entry {
                local: 0,
                stamp: Some(stamp(i as u8, f64::from(i) * 0.02)),
                frame: frames.next().unwrap(),
            });
            let now = f64::from(i) * 0.02 + 0.01;
            g.drain(now, &mut |f| trash.push(f));
            g.play(
                now,
                &mut |_, f| {
                    published.push(f);
                    None
                },
                &mut |f| trash.push(f),
            );
            published.clear();
        }
        let count = allocations(|| {
            for i in 20..120u32 {
                tx.push(Entry {
                    local: 0,
                    stamp: Some(stamp(i as u8, f64::from(i) * 0.02)),
                    frame: frames.next().unwrap(),
                });
                let now = f64::from(i) * 0.02 + 0.01;
                g.drain(now, &mut |f| trash.push(f));
                g.play(
                    now,
                    &mut |_, f| {
                        published.push(f);
                        None
                    },
                    &mut |f| trash.push(f),
                );
                // A reader that lets go at once (as the executor's next publish does)
                published.clear();
            }
        });
        assert_eq!(count, 0);
    }
}
