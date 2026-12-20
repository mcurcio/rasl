//! cron: a 0/1 signal for whether the local wall-clock minute matches a cron expression. A
//! port of `nodes/effects/cron.py`.
//!
//! The expression has 1 to 5 fields, `minute [hour [day_of_month [month [day_of_week]]]]`;
//! missing trailing fields are `*`. A field is a comma-separated list of `*`, `*/n`, `a`,
//! `a-b`, `a-b/n` and `a/n` (every n-th from a to the field's highest). Day-of-week runs
//! 0-6 from Sunday, and 7 is Sunday too. Every field must match: a day of month and a day
//! of week given together are both required.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use chrono::{Datelike, NaiveDateTime, Timelike};
use rasl_graph::mailbox::{mailbox, Bell, MailboxReader};
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, InputPortSpec, Node, NodeConfigError,
    NodeContext, NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext,
};
use rasl_signal::BOOL;
use serde::Deserialize;

use crate::support::{header, node_accessors, parse, schema, stamp, NodeBase};

const SUNDAY_AS_SEVEN: u32 = 7;

/// Python's `repr` of a string, for messages.
fn repr(s: &str) -> String {
    if s.contains('\'') && !s.contains('"') {
        format!("\"{s}\"")
    } else {
        format!("'{}'", s.replace('\'', "\\'"))
    }
}

fn parse_int(token: &str) -> Result<i64, String> {
    let t = token.trim();
    t.strip_prefix('+')
        .unwrap_or(t)
        .parse::<i64>()
        .ok()
        .filter(|_| !t.is_empty())
        .ok_or_else(|| format!("Invalid cron field integer: {}", repr(token)))
}

/// The values one comma-separated part of a field names, each within `[min_v, max_v]`.
fn expand_part(part: &str, min_v: i64, max_v: i64) -> Result<BTreeSet<i64>, String> {
    let mut step = 1;
    let stepped = part.contains('/');
    let mut part = part.to_string();
    if stepped {
        let (head, step_s) = part.split_once('/').expect("contains /");
        let (head, step_s) = (head.to_string(), step_s.to_string());
        if step_s.is_empty() {
            return Err(format!("Invalid cron step: {}", repr(&format!("{head}/"))));
        }
        step = parse_int(&step_s)?;
        if step <= 0 {
            return Err(format!("Cron step must be > 0, got {step}"));
        }
        part = if head.is_empty() {
            "*".to_string()
        } else {
            head
        };
    }
    let (start, end) = if part == "*" {
        (min_v, max_v)
    } else if let Some((start_s, end_s)) = part.split_once('-') {
        let start = if start_s.is_empty() {
            min_v
        } else {
            parse_int(start_s)?
        };
        let end = if end_s.is_empty() {
            max_v
        } else {
            parse_int(end_s)?
        };
        (start, end)
    } else {
        let start = parse_int(&part)?;
        (start, if stepped { max_v } else { start })
    };
    let out_of = |v: i64| v < min_v || v > max_v;
    if out_of(start) || out_of(end) {
        let shown = if part.contains('-') {
            format!("range {start}-{end}")
        } else {
            format!("value {start}")
        };
        return Err(format!("Cron {shown} out of range [{min_v},{max_v}]"));
    }
    if end < start {
        return Err(format!("Cron range end < start: {start}-{end}"));
    }
    Ok((start..=end).step_by(step as usize).collect())
}

/// Expand one cron field to the set of integers it matches; an empty token means `*`.
///
/// # Errors
/// Python's message for a value that is not an integer or is out of range, a range whose
/// end is below its start, or a step that is not positive.
pub fn expand_field(token: &str, min_v: i64, max_v: i64) -> Result<BTreeSet<i64>, String> {
    let parts: Vec<&str> = token
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        return Ok((min_v..=max_v).collect());
    }
    let mut values = BTreeSet::new();
    for part in parts {
        values.extend(expand_part(part, min_v, max_v)?);
    }
    Ok(values)
}

/// Expand a day-of-week field to 0 (Sunday) to 6 (Saturday); 7 reads as Sunday.
///
/// # Errors
/// As [`expand_field`], for values outside 0-7.
pub fn expand_day_of_week(token: &str) -> Result<BTreeSet<i64>, String> {
    Ok(expand_field(token, 0, i64::from(SUNDAY_AS_SEVEN))?
        .into_iter()
        .map(|v| v % i64::from(SUNDAY_AS_SEVEN))
        .collect())
}

/// A schedule as one string of fields or a list of them.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum Schedule {
    /// `"*/10 * * * *"`.
    Text(String),
    /// `["*/10", "*"]`.
    Fields(Vec<String>),
}

impl Default for Schedule {
    fn default() -> Self {
        Schedule::Text("*".to_string())
    }
}

fn coerce_schedule(value: &Schedule) -> Result<Vec<String>, String> {
    let mut tokens: Vec<String> = match value {
        Schedule::Fields(list) => list.clone(),
        Schedule::Text(text) => text.split_whitespace().map(str::to_string).collect(),
    };
    tokens.retain(|t| !t.is_empty());
    if tokens.is_empty() {
        tokens.push("*".to_string());
    }
    if tokens.len() > 5 {
        return Err(format!(
            "cron expression supports 1-5 fields, got {}",
            tokens.len()
        ));
    }
    tokens.resize(5, "*".to_string());
    Ok(tokens)
}

/// Settings of a cron node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CronConfig {
    /// The source settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Output frame rate, or `None` to follow the engine's tick.
    #[serde(default)]
    #[schemars(description = "Output frame rate (e.g. '30', '30hz')")]
    pub fps: Option<rasl_graph::Fps>,
    /// Cron expression fields (1-5); missing trailing fields are `*`.
    #[serde(default)]
    pub schedule: Schedule,
}

crate::support::with_base!(CronConfig);

/// `node cron <name> <field1> [field2 ... field5]`: the schedule's fields.
fn from_positional(
    words: &[String],
    _written: &[String],
) -> Result<serde_json::Map<String, ConfigValue>, String> {
    if words.is_empty() {
        return Ok(serde_json::Map::new());
    }
    if words.len() > 5 {
        return Err(format!(
            "cron node supports 1-5 fields, got {}",
            words.len()
        ));
    }
    Ok(serde_json::Map::from_iter([(
        "schedule".to_string(),
        serde_json::json!(words),
    )]))
}

/// The local time a cron node compares with.
pub type Clock = Arc<dyn Fn() -> NaiveDateTime + Send + Sync>;

static WALL_CLOCK: std::sync::RwLock<Option<Clock>> = std::sync::RwLock::new(None);

/// Make every cron node built from now on with [`CronNode::new`] read `clock` instead of
/// the system's local time (`None` goes back to it). Process-wide: the parity tracer sets
/// it to its synthetic clock, as Python's tracer replaces each cron node's `_clock`.
pub fn set_wall_clock(clock: Option<Clock>) {
    *WALL_CLOCK.write().expect("cron clock lock") = clock;
}

/// A parsed schedule: the values each of the five fields matches.
#[derive(Debug, Clone)]
struct Fields {
    minutes: BTreeSet<i64>,
    hours: BTreeSet<i64>,
    days_of_month: BTreeSet<i64>,
    months: BTreeSet<i64>,
    days_of_week: BTreeSet<i64>,
}

impl Fields {
    fn matches(&self, now: NaiveDateTime) -> bool {
        self.minutes.contains(&i64::from(now.minute()))
            && self.hours.contains(&i64::from(now.hour()))
            && self.days_of_month.contains(&i64::from(now.day()))
            && self.months.contains(&i64::from(now.month()))
            && self.days_of_week.contains(&i64::from(
                now.weekday().number_from_monday() % SUNDAY_AS_SEVEN,
            ))
    }
}

/// How long after a minute starts the clock task wakes to read the clock again: a little
/// past the boundary, so the clock reads the new minute. A pull in that window still sees
/// the previous minute's match.
pub const MINUTE_WAKE_MARGIN: std::time::Duration = std::time::Duration::from_millis(5);

/// How long from `now` until just after the next minute starts, when the match can change.
/// How long the clock task sleeps before it reads the clock again: until just after the next
/// minute begins, or one second, whichever is sooner, so a wall-clock step shows within a
/// second.
fn until_next_read(now: NaiveDateTime) -> std::time::Duration {
    until_next_minute(now).min(std::time::Duration::from_secs(1))
}

fn until_next_minute(now: NaiveDateTime) -> std::time::Duration {
    let into = std::time::Duration::new(u64::from(now.second()), now.nanosecond());
    std::time::Duration::from_secs(60).saturating_sub(into) + MINUTE_WAKE_MARGIN
}

/// Minute-granularity cron matcher source: writes a 1 x 1 boolean, true while the node's
/// clock (the system's local time unless one is given) matches the schedule.
///
/// The clock is read off the show thread: [`Node::start`] reads it once and starts a task
/// that reads it again every second (and just after each minute begins) and hands a changed
/// match over through a [`rasl_graph::mailbox`], which `pull` reads without blocking or
/// allocating. Python reads the clock on every pull; here a wall-clock step (NTP, a manual
/// set, a resume) shows within a second. If the task stops, `pull` fails instead of holding
/// the last match. Before `start` (a node pulled on its own, as in tests), `pull` reads the
/// clock itself.
pub struct CronNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    /// The header of every frame it commits, kept so a pull allocates nothing.
    header: rasl_graph::FrameHeader,
    clock: Clock,
    fields: Fields,
    matched: Option<MailboxReader<bool>>,
    /// Whether the clock task still runs: cleared when it ends, panics or is dropped.
    alive: Arc<AtomicBool>,
}

/// Clears its flag when dropped, so the task's end, panic or cancellation all show.
struct Alive(Arc<AtomicBool>);

impl Drop for Alive {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl CronNode {
    /// A node with these settings, on the system's local time (or the clock
    /// [`set_wall_clock`] set).
    ///
    /// # Errors
    /// [`NodeConfigError`] on `schedule` for a field that is not valid.
    pub fn new(config: &CronConfig) -> Result<Self, NodeConfigError> {
        let clock = WALL_CLOCK
            .read()
            .expect("cron clock lock")
            .clone()
            .unwrap_or_else(|| Arc::new(|| chrono::Local::now().naive_local()));
        Self::with_clock(config, clock)
    }

    /// A node with these settings on its own clock (tests pass one).
    ///
    /// # Errors
    /// [`NodeConfigError`] on `schedule` for a field that is not valid.
    pub fn with_clock(config: &CronConfig, clock: Clock) -> Result<Self, NodeConfigError> {
        let bad = |e: String| NodeConfigError::field("schedule", e);
        let fields = coerce_schedule(&config.schedule).map_err(bad)?;
        let base = &config.base;
        // The header shares this base's metadata, so the first pull frees nothing
        let node_base = NodeBase::new(base);
        let header = header(&node_base, &format!("cron.{}", base.id).into(), 0.0, &BOOL);
        Ok(Self {
            base: node_base,
            inputs: PortSpecs::empty(),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&BOOL)
                    .count(CountSpec::Fixed(1))
                    .components(1),
            )]),
            header,
            clock,
            fields: Fields {
                minutes: expand_field(&fields[0], 0, 59).map_err(bad)?,
                hours: expand_field(&fields[1], 0, 23).map_err(bad)?,
                days_of_month: expand_field(&fields[2], 1, 31).map_err(bad)?,
                months: expand_field(&fields[3], 1, 12).map_err(bad)?,
                days_of_week: expand_day_of_week(&fields[4]).map_err(bad)?,
            },
            matched: None,
            alive: Arc::new(AtomicBool::new(true)),
        })
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        let config: CronConfig = parse(value)?;
        Ok(Box::new(Self::new(&config)?))
    }
}

#[async_trait::async_trait]
impl Node for CronNode {
    node_accessors!();

    /// External: Follows the wall clock.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::External
    }

    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        let (clock, fields) = (Arc::clone(&self.clock), self.fields.clone());
        // The writer is the clock task, not the show thread: it rings at once
        let (mut matched, reader) = mailbox(fields.matches(clock()), &Bell::immediate());
        self.matched = Some(reader);
        // A fresh flag per start: an older task's guard can only clear its own
        self.alive = Arc::new(AtomicBool::new(true));
        // Made outside the task, so a task dropped before it ever runs shows as stopped too
        let alive = Alive(Arc::clone(&self.alive));
        ctx.start_background(async move {
            let _alive = alive;
            let mut last = None;
            loop {
                tokio::time::sleep(until_next_read(clock())).await;
                let now = fields.matches(clock());
                if last != Some(now) {
                    matched.put(|slot| *slot = now);
                    last = Some(now);
                }
            }
        });
        Ok(())
    }

    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let matched = match &mut self.matched {
            Some(_) if !self.alive.load(Ordering::Acquire) => {
                return Err(NodeError::new(format!(
                    "cron {}: its clock task stopped",
                    self.base.id()
                )));
            }
            Some(reader) => *reader.latest().0,
            None => self.fields.matches((self.clock)()),
        };
        io.acquire("out", 1)?
            .buf
            .fill(if matched { 1.0 } else { 0.0 });
        stamp(&mut self.header, &self.base, tick.wall_time);
        io.commit("out", &self.header)
    }
}

register_node!(NodeType::new(
    "cron",
    NodeKind::Source,
    CronNode::build,
    schema::<CronConfig>
)
.with_positional(from_positional));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use chrono::NaiveDate;
    use rasl_graph::testing::TestIo;
    use serde_json::json;

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(y, mo, d)
            .unwrap()
            .and_hms_opt(h, mi, 0)
            .unwrap()
    }

    fn matches(schedule: serde_json::Value, when: NaiveDateTime) -> bool {
        let config: CronConfig = parse(&with_id("c", json!({ "schedule": schedule }))).unwrap();
        let mut node = CronNode::with_clock(&config, Arc::new(move || when)).unwrap();
        let mut io = TestIo::for_node(&node);
        rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.0), &mut io).unwrap();
        data(io.last("out").unwrap())[[0, 0]] == 1.0
    }

    fn set(v: &[i64]) -> BTreeSet<i64> {
        v.iter().copied().collect()
    }

    #[test]
    fn test_a_minute_field_expands_to_its_values() {
        let all: Vec<i64> = (0..60).collect();
        let cases: [(&str, Vec<i64>); 9] = [
            ("*", all.clone()),
            ("", all),
            ("7", vec![7]),
            ("10-13", vec![10, 11, 12, 13]),
            ("*/15", vec![0, 15, 30, 45]),
            ("10-30/10", vec![10, 20, 30]),
            ("5/15", vec![5, 20, 35, 50]),
            ("1,2,50-52", vec![1, 2, 50, 51, 52]),
            ("0,*/30", vec![0, 30]),
        ];
        for (token, expected) in cases {
            assert_eq!(
                expand_field(token, 0, 59).unwrap(),
                set(&expected),
                "{token}"
            );
        }
    }

    #[test]
    fn test_a_step_counts_from_the_fields_lowest_value() {
        assert_eq!(expand_field("*/10", 1, 31).unwrap(), set(&[1, 11, 21, 31]));
    }

    #[test]
    fn test_day_of_week_counts_from_sunday_and_reads_7_as_sunday() {
        let cases: [(&str, &[i64]); 9] = [
            ("0", &[0]),
            ("7", &[0]),
            ("0-5", &[0, 1, 2, 3, 4, 5]),
            ("0-6", &[0, 1, 2, 3, 4, 5, 6]),
            ("1-7", &[0, 1, 2, 3, 4, 5, 6]),
            ("0-7", &[0, 1, 2, 3, 4, 5, 6]),
            ("*/2", &[0, 2, 4, 6]),
            ("1-5", &[1, 2, 3, 4, 5]),
            ("6,7", &[6, 0]),
        ];
        for (token, expected) in cases {
            assert_eq!(expand_day_of_week(token).unwrap(), set(expected), "{token}");
        }
    }

    #[test]
    fn test_a_field_that_is_not_valid_is_refused() {
        for (token, message) in [
            ("60", "out of range"),
            ("5-70", "out of range"),
            ("30-10", "end < start"),
            ("*/0", "step must be > 0"),
            ("*/", "Invalid cron step"),
            ("x", "Invalid cron field integer"),
        ] {
            let e = expand_field(token, 0, 59).unwrap_err();
            assert!(e.contains(message), "{token}: {e}");
        }
    }

    #[test]
    fn test_day_of_week_8_is_refused() {
        assert!(expand_day_of_week("8")
            .unwrap_err()
            .contains("out of range"));
    }

    #[test]
    fn test_a_schedule_of_more_than_five_fields_is_refused() {
        let e = CronNode::build(&with_id("c", json!({"schedule": "* * * * * *"})))
            .err()
            .unwrap();
        assert!(e.message.contains("1-5 fields"), "{}", e.message);
    }

    #[test]
    fn an_fps_out_of_range_is_refused_when_the_settings_are_read() {
        let e = parse::<CronConfig>(&with_id(
            "c",
            json!({"schedule": "* * * * *", "fps": "2000hz"}),
        ))
        .unwrap_err();
        assert_eq!(e.field.as_deref(), Some("fps"));
        assert!(
            e.message.contains("fps must be between 0.1hz and 1000hz"),
            "{e}"
        );
    }

    #[test]
    fn test_the_output_is_true_while_the_local_time_matches() {
        let sunday_2200 = at(2026, 11, 22, 22, 0);
        let monday_2205 = at(2026, 11, 23, 22, 5);
        let cases = [
            ("0 22", sunday_2200, true),
            ("0 22", monday_2205, false),
            ("*/5 22", monday_2205, true),
            ("* * * * 0", sunday_2200, true),
            ("* * * * 7", sunday_2200, true),
            ("* * * * 0", monday_2205, false),
            ("* * * * 1-5", monday_2205, true),
            ("* * * * 1-5", sunday_2200, false),
            ("* * * * */2", sunday_2200, true),
            ("* * * * */2", monday_2205, false),
            ("* * 22 11", sunday_2200, true),
            ("* * 22 12", sunday_2200, false),
            ("* * 22 * 1", sunday_2200, false),
            ("* * 22 * 0", sunday_2200, true),
        ];
        for (schedule, when, expected) in cases {
            assert_eq!(
                matches(json!(schedule), when),
                expected,
                "{schedule} at {when}"
            );
        }
    }

    #[test]
    fn test_the_fields_can_be_given_as_a_list() {
        assert!(matches(json!(["30", "6"]), at(2026, 1, 1, 6, 30)));
    }

    #[test]
    fn positional_values_are_the_schedule() {
        let words: Vec<String> = ["*/10", "22"].iter().map(|s| s.to_string()).collect();
        assert_eq!(
            from_positional(&words, &words).unwrap()["schedule"],
            json!(["*/10", "22"])
        );
        assert!(from_positional(&[], &[]).unwrap().is_empty());
        let six = vec!["*".to_string(); 6];
        assert!(from_positional(&six, &six)
            .unwrap_err()
            .contains("1-5 fields"));
    }

    #[tokio::test]
    async fn once_started_the_pull_reads_the_match_the_clock_task_hands_over() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let late = Arc::new(AtomicBool::new(false));
        let clock_late = Arc::clone(&late);
        let config: CronConfig = parse(&with_id("c", json!({"schedule": "30 6 * * *"}))).unwrap();
        let mut node = CronNode::with_clock(
            &config,
            Arc::new(move || {
                let minute = if clock_late.load(Ordering::SeqCst) {
                    31
                } else {
                    30
                };
                at(2026, 1, 1, 6, minute)
            }),
        )
        .unwrap();
        node.start(&running_context()).await.unwrap();
        // The test does not yield, so the clock task has not run: the pull keeps the match
        // read at start, and does not read the clock itself
        late.store(true, Ordering::SeqCst);
        let mut io = TestIo::for_node(&node);
        rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.0), &mut io).unwrap();
        assert_eq!(data(io.last("out").unwrap())[[0, 0]], 1.0);
    }

    #[test]
    fn the_clock_task_wakes_just_after_each_minute_starts() {
        let d = until_next_minute(at(2026, 1, 1, 6, 30) + chrono::Duration::seconds(59));
        assert_eq!(d, std::time::Duration::from_millis(1005));
        let d = until_next_minute(at(2026, 1, 1, 6, 30));
        assert_eq!(d, std::time::Duration::from_millis(60_005));
        // and reads the clock at least every second, so a wall-clock step shows soon
        let d = until_next_read(at(2026, 1, 1, 6, 30));
        assert_eq!(d, std::time::Duration::from_secs(1));
        let d = until_next_read(at(2026, 1, 1, 6, 30) + chrono::Duration::milliseconds(59_500));
        assert_eq!(d, std::time::Duration::from_millis(505));
    }

    /// A context whose background tasks run on the test's tokio runtime.
    fn running_context() -> NodeContext {
        NodeContext::new(
            "c",
            Arc::new(rasl_graph::testing::UnsharedResources::default()),
            Default::default(),
            |task| {
                tokio::spawn(task);
            },
            |_| None,
        )
    }

    #[tokio::test(start_paused = true)]
    async fn a_wall_clock_step_shows_within_a_second() {
        let minute = Arc::new(std::sync::atomic::AtomicU32::new(30));
        let read = Arc::clone(&minute);
        let config: CronConfig = parse(&with_id("c", json!({"schedule": "30 6 * * *"}))).unwrap();
        let mut node = CronNode::with_clock(
            &config,
            Arc::new(move || at(2026, 1, 1, 6, read.load(Ordering::SeqCst))),
        )
        .unwrap();
        node.start(&running_context()).await.unwrap();
        let mut io = TestIo::for_node(&node);
        let mut out = |node: &mut CronNode| {
            rasl_graph::testing::pull(node, &tick(0, 0.0, 0.0), &mut io).unwrap();
            data(io.last("out").unwrap())[[0, 0]]
        };
        assert_eq!(out(&mut node), 1.0);
        // The clock steps to 6:45 mid-minute (the frozen test clock never reaches a minute)
        minute.store(45, Ordering::SeqCst);
        tokio::time::sleep(std::time::Duration::from_millis(1010)).await;
        assert_eq!(out(&mut node), 0.0);
    }

    #[tokio::test]
    async fn an_old_task_ending_after_a_restart_does_not_fail_the_new_one() {
        type Task = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;
        let config: CronConfig = parse(&with_id("c", json!({"schedule": "* * * * *"}))).unwrap();
        let mut node = CronNode::with_clock(&config, Arc::new(|| at(2026, 1, 1, 6, 30))).unwrap();
        let kept: Arc<std::sync::Mutex<Vec<Task>>> = Arc::default();
        let keep = Arc::clone(&kept);
        node.start(&NodeContext::new(
            "c",
            Arc::new(rasl_graph::testing::UnsharedResources::default()),
            Default::default(),
            move |task| keep.lock().unwrap().push(task),
            |_| None,
        ))
        .await
        .unwrap();
        node.start(&running_context()).await.unwrap();
        kept.lock().unwrap().clear(); // the first start's task ends only now
        let mut io = TestIo::for_node(&node);
        rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.0), &mut io).unwrap();
    }

    #[tokio::test]
    async fn a_pull_fails_once_the_clock_task_has_stopped() {
        let config: CronConfig = parse(&with_id("c", json!({"schedule": "* * * * *"}))).unwrap();
        let mut node = CronNode::with_clock(&config, Arc::new(|| at(2026, 1, 1, 6, 30))).unwrap();
        // A context that drops the task without running it, as a runtime that lost it would
        node.start(&NodeContext::new(
            "c",
            Arc::new(rasl_graph::testing::UnsharedResources::default()),
            Default::default(),
            drop,
            |_| None,
        ))
        .await
        .unwrap();
        let mut io = TestIo::for_node(&node);
        let error = rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.0), &mut io).unwrap_err();
        assert!(error.to_string().contains("clock task stopped"), "{error}");
    }
}
