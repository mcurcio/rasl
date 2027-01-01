//! What one connection has asked the broker to subscribe to, and what became of each request.
//!
//! Pure bookkeeping for [`super::RumqttcSession`]: no I/O, and the time is passed in. A
//! request goes *asked* (queued on the client), *sent* (rumqttc gave it a packet id) and
//! *answered* (the broker's SUBACK). A filter the broker refuses, or that could not be
//! queued, is due to be asked for again after [`reconnect_delay`]`(refusals)`, until it is
//! granted or closed. MQTT 3.1.1 has one failure code for "not now" and "not allowed", and
//! sends nothing when that changes, so asking again is the only way to find out.
//!
//! Matching an answer to its filter: rumqttc sends requests in the order they were queued, one
//! filter each, and reports the packet id as it sends one. It reuses ids after 100 requests,
//! whether or not the first was answered, so an answer belongs to the oldest request sent with
//! its id.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use tokio::time::Instant;

use super::rumqttc_session::reconnect_delay;

/// Where a filter's subscription stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Asked for, by the request of this number.
    Asked(u64),
    /// The broker granted it.
    Granted,
    /// Refused, or never queued: to be asked for again then.
    Due(Instant),
}

#[derive(Debug)]
struct Entry {
    state: State,
    /// Refusals in a row.
    refusals: u32,
}

/// One SUBSCRIBE. It keeps its place in line when its filter is closed, or asked for again.
#[derive(Debug)]
struct Request {
    number: u64,
    filter: String,
}

/// An answer (or a failure to ask) that changed how a filter stands.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Change {
    /// Not subscribed; `refusals` in a row now.
    Refused {
        /// The filter.
        filter: String,
        /// Refusals in a row, this one included.
        refusals: u32,
    },
    /// Granted, after `refusals` refusals in a row (0: at the first request).
    Granted {
        /// The filter.
        filter: String,
        /// Refusals in a row before it.
        refusals: u32,
    },
}

/// The subscriptions of one connection.
#[derive(Debug, Default)]
pub(crate) struct Subscriptions {
    filters: BTreeMap<String, Entry>,
    /// The number of the last request made.
    last: u64,
    /// Requests queued on the client, oldest first.
    queued: VecDeque<Request>,
    /// Requests sent and not answered, oldest first, each with its packet id.
    sent: VecDeque<(u16, Request)>,
}

impl Subscriptions {
    /// Whether `filter` should be asked for now, for a handler that wants it: it is neither
    /// granted nor waiting for an answer.
    pub fn needs_asking(&self, filter: &str) -> bool {
        self.filters
            .get(filter)
            .is_none_or(|entry| matches!(entry.state, State::Due(_)))
    }

    /// A request for `filter` was queued on the client.
    pub fn asked(&mut self, filter: &str) {
        self.last += 1;
        self.set(filter, State::Asked(self.last));
        self.queued.push_back(Request {
            number: self.last,
            filter: filter.to_string(),
        });
    }

    /// A request for `filter` could not be queued: like a refusal, it is due again later.
    pub fn not_queued(&mut self, filter: &str, now: Instant) -> Change {
        self.set(filter, State::Due(now));
        self.refuse(filter.to_string(), now)
    }

    /// The client sent the oldest queued request, with packet id `pkid`.
    pub fn sent(&mut self, pkid: u16) {
        if let Some(request) = self.queued.pop_front() {
            self.sent.push_back((pkid, request));
        }
    }

    /// The broker answered the request sent with `pkid`. `None` if that changes nothing: the
    /// filter was closed since, or a newer request for it is on its way.
    pub fn answered(&mut self, pkid: u16, granted: bool, now: Instant) -> Option<Change> {
        let index = self.sent.iter().position(|(id, _)| *id == pkid)?;
        let (_, Request { number, filter }) = self.sent.remove(index)?;
        let entry = self.filters.get_mut(&filter)?;
        if entry.state != State::Asked(number) {
            return None;
        }
        if !granted {
            return Some(self.refuse(filter, now));
        }
        entry.state = State::Granted;
        let refusals = std::mem::take(&mut entry.refusals);
        Some(Change::Granted { filter, refusals })
    }

    /// Nothing wants `filter` any more. Returns whether the broker may hold a subscription to
    /// it, which then needs an UNSUBSCRIBE.
    pub fn closed(&mut self, filter: &str) -> bool {
        self.filters
            .remove(filter)
            .is_some_and(|entry| !matches!(entry.state, State::Due(_)))
    }

    /// Every filter asked for and not closed.
    pub fn filters(&self) -> BTreeSet<String> {
        self.filters.keys().cloned().collect()
    }

    /// The filters to ask for again by `now`.
    pub fn due(&self, now: Instant) -> Vec<String> {
        self.filters
            .iter()
            .filter(|(_, entry)| matches!(entry.state, State::Due(at) if at <= now))
            .map(|(filter, _)| filter.clone())
            .collect()
    }

    /// When the next filter is due, if any is.
    pub fn next_due(&self) -> Option<Instant> {
        self.filters
            .values()
            .filter_map(|entry| match entry.state {
                State::Due(at) => Some(at),
                State::Asked(_) | State::Granted => None,
            })
            .min()
    }

    /// Set how `filter` stands, keeping its count of refusals.
    fn set(&mut self, filter: &str, state: State) {
        self.filters
            .entry(filter.to_string())
            .and_modify(|entry| entry.state = state)
            .or_insert(Entry { state, refusals: 0 });
    }

    /// Count a refusal of `filter`, which is tracked, and say when to ask again.
    fn refuse(&mut self, filter: String, now: Instant) -> Change {
        let mut refusals = 0;
        if let Some(entry) = self.filters.get_mut(&filter) {
            entry.refusals = entry.refusals.saturating_add(1);
            entry.state = State::Due(now + reconnect_delay(entry.refusals));
            refusals = entry.refusals;
        }
        Change::Refused { filter, refusals }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn refused(filter: &str, refusals: u32) -> Option<Change> {
        let filter = filter.to_string();
        Some(Change::Refused { filter, refusals })
    }

    fn granted(filter: &str, refusals: u32) -> Option<Change> {
        let filter = filter.to_string();
        Some(Change::Granted { filter, refusals })
    }

    #[test]
    fn a_refused_filter_is_due_after_a_growing_delay_until_it_is_granted() {
        let (mut subs, now) = (Subscriptions::default(), Instant::now());
        for (refusals, seconds) in [(1, 1), (2, 2), (3, 4)] {
            subs.asked("a");
            assert!(!subs.needs_asking("a"));
            assert_eq!(subs.next_due(), None);
            subs.sent(7);
            assert_eq!(subs.answered(7, false, now), refused("a", refusals));
            let at = now + Duration::from_secs(seconds);
            assert_eq!(subs.next_due(), Some(at));
            assert!(subs.due(at - Duration::from_millis(1)).is_empty());
            assert_eq!(subs.due(at), ["a"]);
        }
        subs.asked("a");
        subs.sent(8);
        assert_eq!(subs.answered(8, true, now), granted("a", 3));
        assert_eq!(subs.next_due(), None);
        assert!(!subs.needs_asking("a"));
    }

    #[test]
    fn a_request_that_could_not_be_queued_is_due_and_takes_no_place_in_line() {
        let (mut subs, now) = (Subscriptions::default(), Instant::now());
        assert_eq!(Some(subs.not_queued("a", now)), refused("a", 1));
        assert!(subs.needs_asking("a"));
        assert!(!subs.closed("a"), "the broker never heard of it");
        subs.asked("b");
        subs.sent(1);
        assert_eq!(subs.answered(1, true, now), granted("b", 0));
    }

    #[test]
    fn packet_ids_used_again_before_an_answer_are_answered_oldest_first() {
        let (mut subs, now) = (Subscriptions::default(), Instant::now());
        for i in 0..250_u16 {
            subs.asked(&i.to_string());
        }
        for i in 0..250_u16 {
            subs.sent(i % 100 + 1);
        }
        for i in 0..250_u16 {
            let filter = i.to_string();
            let (grant, want) = if i == 142 {
                (false, refused(&filter, 1))
            } else {
                (true, granted(&filter, 0))
            };
            assert_eq!(subs.answered(i % 100 + 1, grant, now), want);
        }
    }

    #[test]
    fn an_answer_to_a_closed_or_replaced_request_changes_nothing() {
        let (mut subs, now) = (Subscriptions::default(), Instant::now());
        subs.asked("a");
        assert!(subs.closed("a"), "asked for: the broker may grant it");
        subs.asked("a");
        subs.asked("b");
        subs.sent(1);
        subs.sent(2);
        subs.sent(3);
        assert_eq!(subs.answered(1, false, now), None);
        assert!(!subs.needs_asking("a"), "the second request is on its way");
        assert_eq!(subs.answered(2, true, now), granted("a", 0));
        assert!(subs.closed("b"));
        assert_eq!(subs.answered(3, false, now), None);
        assert_eq!(subs.next_due(), None);
        assert_eq!(subs.answered(9, true, now), None, "never sent");
    }

    #[test]
    fn closing_a_refused_filter_ends_its_retries() {
        let (mut subs, now) = (Subscriptions::default(), Instant::now());
        subs.asked("a");
        subs.sent(1);
        subs.answered(1, false, now);
        assert!(!subs.closed("a"), "the broker holds no subscription");
        assert_eq!(subs.next_due(), None);
        assert!(subs.filters().is_empty());
    }
}
