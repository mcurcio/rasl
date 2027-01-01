//! What one connection has asked the broker to subscribe to, and what became of each request.
//!
//! Pure bookkeeping for [`super::RumqttcSession`]: no I/O, and the time is passed in. A
//! request goes *asked* (queued on the client), *sent* (rumqttc gave it a packet id) and
//! *answered* (the broker's SUBACK). A filter the broker refuses, or that could not be
//! queued, is due to be asked for again after [`retry_delay`]`(failures)`, until it is
//! granted or closed. One the broker never answers stays asked until the next connection. MQTT 3.1.1 has one failure code for "not now" and "not allowed", and
//! sends nothing when that changes, so asking again is the only way to find out.
//!
//! Matching an answer to its filter: rumqttc sends requests in the order they were queued, one
//! filter each, and reports the packet id as it sends one. It reuses ids after 100 requests,
//! whether or not the first was answered, so an answer belongs to the oldest request sent with
//! its id.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

use tokio::time::Instant;

use super::backoff::retry_delay;

/// Where a filter's subscription stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Asked for, by the request of this number.
    Asked(u64),
    /// The broker granted it.
    Granted,
    /// Refused, or not queued: to be asked for again then.
    Due(Instant),
}

#[derive(Debug)]
struct Entry {
    state: State,
    /// Failures in a row, and why the last one failed.
    failures: u32,
    reason: Option<Reason>,
}

/// One SUBSCRIBE. It keeps its place in line when its filter is closed, or asked for again.
#[derive(Debug)]
struct Request {
    number: u64,
    filter: String,
}

/// Why a filter is not subscribed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    /// The broker refused it (SUBACK return code 0x80).
    Refused,
    /// The client's send queue was full.
    QueueFull,
}

impl Reason {
    /// The reason as logged.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Refused => "refused_by_broker",
            Self::QueueFull => "queue_full",
        }
    }
}

/// News about a filter, worth a log line: a failure for the same reason as the last one is
/// not, nor is a filter granted at the first request.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Change {
    /// It is not subscribed, for a reason the last failure did not have.
    Failed {
        /// The filter.
        filter: String,
        /// Why.
        reason: Reason,
        /// The wait before it is asked for again.
        retry: Duration,
    },
    /// Granted, after `failures` failures in a row.
    Recovered {
        /// The filter.
        filter: String,
        /// Failures in a row before it.
        failures: u32,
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
    pub fn not_queued(&mut self, filter: &str, now: Instant) -> Option<Change> {
        self.set(filter, State::Due(now));
        self.fail(filter.to_string(), Reason::QueueFull, now)
    }

    /// The client sent the oldest queued request, with packet id `pkid`.
    pub fn sent(&mut self, pkid: u16) {
        if let Some(request) = self.queued.pop_front() {
            self.sent.push_back((pkid, request));
        }
    }

    /// The broker answered the request sent with `pkid`. An answer for a filter closed since, or
    /// with a newer request on its way, changes nothing.
    pub fn answered(&mut self, pkid: u16, granted: bool, now: Instant) -> Option<Change> {
        let index = self.sent.iter().position(|(id, _)| *id == pkid)?;
        let (_, Request { number, filter }) = self.sent.remove(index)?;
        let entry = self.filters.get_mut(&filter)?;
        if entry.state != State::Asked(number) {
            return None;
        }
        if !granted {
            return self.fail(filter, Reason::Refused, now);
        }
        entry.state = State::Granted;
        entry.reason = None;
        let failures = std::mem::take(&mut entry.failures);
        (failures > 0).then_some(Change::Recovered { filter, failures })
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

    /// Set how `filter` stands, keeping its run of failures.
    fn set(&mut self, filter: &str, state: State) {
        self.filters
            .entry(filter.to_string())
            .and_modify(|entry| entry.state = state)
            .or_insert(Entry {
                state,
                failures: 0,
                reason: None,
            });
    }

    /// Count a failure of `filter` and set when to ask again.
    fn fail(&mut self, filter: String, reason: Reason, now: Instant) -> Option<Change> {
        let entry = self.filters.get_mut(&filter)?;
        entry.failures = entry.failures.saturating_add(1);
        let retry = retry_delay(entry.failures);
        entry.state = State::Due(now + retry);
        let news = entry.reason.replace(reason) != Some(reason);
        news.then_some(Change::Failed {
            filter,
            reason,
            retry,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(filter: &str, reason: Reason, seconds: u64) -> Option<Change> {
        Some(Change::Failed {
            filter: filter.to_string(),
            reason,
            retry: Duration::from_secs(seconds),
        })
    }

    fn recovered(filter: &str, failures: u32) -> Option<Change> {
        let filter = filter.to_string();
        Some(Change::Recovered { filter, failures })
    }

    #[test]
    fn a_refused_filter_is_due_after_a_growing_delay_until_it_is_granted() {
        let (mut subs, now) = (Subscriptions::default(), Instant::now());
        let news = [failed("a", Reason::Refused, 1), None, None];
        for (news, seconds) in news.into_iter().zip([1, 2, 4]) {
            subs.asked("a");
            assert!(!subs.needs_asking("a"));
            assert_eq!(subs.next_due(), None);
            subs.sent(7);
            assert_eq!(subs.answered(7, false, now), news);
            let at = now + Duration::from_secs(seconds);
            assert_eq!(subs.next_due(), Some(at));
            assert!(subs.due(at - Duration::from_millis(1)).is_empty());
            assert_eq!(subs.due(at), ["a"]);
        }
        subs.asked("a");
        subs.sent(8);
        assert_eq!(subs.answered(8, true, now), recovered("a", 3));
        assert_eq!(subs.next_due(), None);
        assert!(!subs.needs_asking("a"));
    }

    #[test]
    fn a_request_that_could_not_be_queued_is_due_and_takes_no_place_in_line() {
        let (mut subs, now) = (Subscriptions::default(), Instant::now());
        let queue_full = failed("a", Reason::QueueFull, 1);
        assert_eq!(subs.not_queued("a", now), queue_full);
        assert!(subs.needs_asking("a"));
        subs.asked("b");
        subs.asked("a");
        subs.sent(1);
        subs.sent(2);
        assert_eq!(subs.answered(1, true, now), None);
        // Another reason is news, in the same run
        let refused = failed("a", Reason::Refused, 2);
        assert_eq!(subs.answered(2, false, now), refused);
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
            let want = (i == 142).then(|| failed(&filter, Reason::Refused, 1));
            let change = subs.answered(i % 100 + 1, i != 142, now);
            assert_eq!(change, want.flatten());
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
        assert_eq!(
            subs.answered(2, false, now),
            failed("a", Reason::Refused, 1)
        );
        assert!(subs.closed("b"));
        assert_eq!(subs.answered(3, false, now), None);
        assert_eq!(subs.filters().len(), 1, "only a is tracked");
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
