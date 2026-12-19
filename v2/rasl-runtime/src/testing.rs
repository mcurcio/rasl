//! Checks for tests that run a [`Runtime`]: [`assert_released`], after a run, that it let go
//! of everything its nodes took.

use std::time::{Duration, Instant};

use rasl_graph::ResourceKey;

use crate::Runtime;

/// What a stopped runtime still holds that it should have let go of. Empty when everything
/// was released ([`Leaks::is_empty`]).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Leaks {
    /// Nodes the runtime holds that are still started (id, instance).
    pub running: Vec<(String, u64)>,
    /// Node objects the runtime no longer holds that are not freed: something still holds
    /// the object, its context or one of its tasks (id, instance, live background tasks).
    pub unfreed: Vec<(String, u64, usize)>,
    /// Background tasks of the nodes the runtime holds that are still alive (id, count).
    pub tasks: Vec<(String, usize)>,
    /// Resources closed while still held, or still registered (key, holders).
    pub leases: Vec<(ResourceKey, usize)>,
    /// Push slots allocated to no node the runtime holds.
    pub push_slots: Vec<usize>,
    /// Mailboxes and queues on the runtime's bells that a writer or reader still holds,
    /// beyond the runtime's own.
    pub mailboxes: usize,
    /// Tokio tasks alive beyond a baseline taken before the run ([`assert_released_since`]):
    /// tasks a node or resource spawned itself, which the ledger cannot see. 0 when no
    /// baseline was given.
    pub stray_tasks: usize,
}

impl Leaks {
    /// Whether nothing leaked.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl std::fmt::Display for Leaks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (id, instance) in &self.running {
            writeln!(f, "node {id} (instance {instance}) is still started")?;
        }
        for (id, instance, tasks) in &self.unfreed {
            writeln!(
                f,
                "node {id} (instance {instance}) left the runtime but is not freed \
                 ({tasks} background tasks alive)"
            )?;
        }
        for (id, tasks) in &self.tasks {
            writeln!(f, "node {id} has {tasks} background tasks alive after stop")?;
        }
        for (key, holders) in &self.leases {
            writeln!(f, "resource {key} still held ({holders} holders) or open")?;
        }
        for slot in &self.push_slots {
            writeln!(f, "push slot {slot} belongs to no node")?;
        }
        if self.mailboxes > 0 {
            writeln!(f, "{} mailboxes or queues still alive", self.mailboxes)?;
        }
        if self.stray_tasks > 0 {
            writeln!(
                f,
                "{} more tokio tasks alive than before the run",
                self.stray_tasks
            )?;
        }
        Ok(())
    }
}

/// What `runtime` still holds that it should have released, as [`assert_released`] checks.
///
/// # Panics
/// If the runtime is running ([`Runtime::run`] has not returned).
pub fn leaks(runtime: &Runtime) -> Leaks {
    let show = runtime
        .show
        .as_deref()
        .expect("check a runtime for leaks after its run returns");
    let held: Vec<&crate::NodeRuntime> = show
        .nodes
        .values()
        .chain(runtime.unstarted.values())
        .collect();
    let mut leaks = Leaks::default();
    for node in &held {
        let id = node.cell.node().to_string();
        if node.started() {
            leaks.running.push((id.clone(), node.instance()));
        }
        if node.cell.tasks() > 0 {
            leaks.tasks.push((id, node.cell.tasks()));
        }
    }
    for cell in runtime.ledger.alive() {
        let instance = cell.instance();
        if !held.iter().any(|node| node.instance() == instance) {
            leaks
                .unfreed
                .push((cell.node().to_string(), instance, cell.tasks()));
        }
    }
    leaks.leases = runtime.resources.leases();
    let slots: Vec<usize> = held.iter().flat_map(|node| node.push_slots()).collect();
    leaks.push_slots = runtime
        .hub
        .allocated()
        .into_iter()
        .filter(|slot| !slots.contains(slot))
        .collect();
    // The first bell also carries the runtime's own mailbox, the trash's, which lives with
    // the runtime: one is not a leak, and its absence would mean this count is off
    let own = runtime.bells[0].live_mailboxes();
    assert!(
        own >= 1,
        "the runtime's own mailbox (the trash's) is not on its first bell: the leak check's \
         mailbox count needs updating"
    );
    // So does the running clocks' table (`crate::clocks`): one, on the bell of the run that
    // installed it
    let live: usize = runtime.bells.iter().map(|b| b.live_mailboxes()).sum();
    assert!(
        live >= 2,
        "the clocks' table is on none of the runtime's bells: the leak check's mailbox count \
         needs updating"
    );
    leaks.mailboxes = live - 2;
    leaks.running.sort();
    leaks.unfreed.sort();
    leaks.tasks.sort();
    leaks
}

/// The tokio tasks alive now on the current runtime: take it before a run, for
/// [`assert_released_since`].
///
/// # Panics
/// Outside a tokio runtime.
pub fn alive_tasks() -> usize {
    tokio::runtime::Handle::current()
        .metrics()
        .num_alive_tasks()
}

/// How long [`assert_released`] lets aborted background tasks wind down.
pub const RELEASE_WAIT: Duration = Duration::from_secs(2);

/// Assert that a runtime whose run has returned let go of everything its nodes took: no
/// node still started or left unfreed, no background task alive, no resource held or open,
/// no push slot without a node, and no mailbox or queue left on the runtime's bells (its
/// own aside). Waits up to [`RELEASE_WAIT`], yielding, for aborted tasks to be dropped.
///
/// Tasks a node spawns itself (not through its context), and threads, are not counted;
/// their mailboxes are, on a relayed bell.
///
/// # Panics
/// Listing every leak, if anything leaked; or if the runtime is still running.
pub async fn assert_released(runtime: &Runtime) {
    check(runtime, None).await;
}

/// [`assert_released`], and also that no more tokio tasks are alive than `baseline`
/// ([`alive_tasks`], taken before the run, with the test's own tasks that outlive the run
/// already started): this catches tasks a node or resource spawned itself, which the
/// runtime cannot count. Use it where the test's tokio runtime runs nothing else.
///
/// # Panics
/// As [`assert_released`].
pub async fn assert_released_since(runtime: &Runtime, baseline: usize) {
    check(runtime, Some(baseline)).await;
}

async fn check(runtime: &Runtime, baseline: Option<usize>) {
    let found = || {
        let mut found = leaks(runtime);
        if let Some(baseline) = baseline {
            found.stray_tasks = alive_tasks().saturating_sub(baseline);
        }
        found
    };
    let deadline = Instant::now() + RELEASE_WAIT;
    let mut leaked = found();
    while !leaked.is_empty() && Instant::now() < deadline {
        tokio::task::yield_now().await;
        leaked = found();
    }
    assert!(leaked.is_empty(), "the runtime leaked:\n{leaked}");
}
