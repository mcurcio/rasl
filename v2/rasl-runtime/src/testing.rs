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
    // The first bell also carries the trash's mailbox, which lives with the runtime
    let live: usize = runtime.bells.iter().map(|b| b.live_mailboxes()).sum();
    leaks.mailboxes = live.saturating_sub(1);
    leaks.running.sort();
    leaks.unfreed.sort();
    leaks.tasks.sort();
    leaks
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
    let deadline = Instant::now() + RELEASE_WAIT;
    let mut found = leaks(runtime);
    while !found.is_empty() && Instant::now() < deadline {
        tokio::task::yield_now().await;
        found = leaks(runtime);
    }
    assert!(found.is_empty(), "the runtime leaked:\n{found}");
}
