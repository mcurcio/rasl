//! Reload on change: watch the config's files, and turn a change into an update of the
//! running plan (Python's `rasl.config.watch` and `rasl.config.reload`).
//!
//! [`watch`] checks the files the config was loaded from (the root and every file it
//! includes, and after a failed load every file that load read) every half second. Once
//! they have stayed the same for one interval it loads the config again off the runtime's
//! threads, works the update out ([`plan_update`]) and hands it to the runtime, which
//! applies it between two ticks with the new config's `runtime { transition }`: a kept sink
//! whose input changes crossfades, and a node that takes new settings in place eases those
//! that vary continuously. A reload that fails, or that the runtime refuses, changes
//! nothing: the graph keeps running as it was.
//!
//! The update is worked out from the two plans, node by node, by plan id:
//!
//! - a node only in the new plan is **added**, one only in the old is **removed**;
//! - a node whose type changed is **restarted** (a new object is started);
//! - a node whose type restarts when its wiring changes (`restart_on_wiring_change`) is
//!   **restarted** when the ports it has connected changed, inputs or outputs, whoever's
//!   `connect` line changed them (as Python);
//! - a node whose settings changed is **updated**: the runtime gives them to the running
//!   node in place where its type can take them, else builds and starts a new one;
//! - a node whose incoming connections alone changed is **rerouted**;
//! - every other node keeps running untouched.
//!
//! A node's clock is its graph's, named by the graph's path, so a node keeps its clock for
//! as long as it keeps its id: moving a node into or out of a nested graph renames it, and
//! it is removed and added. Working the update out is linear in the nodes and edges.
//!
//! A change to the show clocks (a nested graph added or removed, a `clock` block's rate or
//! live input changed) goes to the runtime with the update, which applies the time model's
//! reload rules (`rasl_runtime::clocks`): a new clock starts at its parent's time, a kept
//! clock keeps its time, and a config rate edit eases over the transition and ends any
//! clock command's hold on that clock. A change outside the graphs that only applies at the next start (the `ui` block, `runtime`'s
//! `max_consecutive_errors` and `debug_frames`) is applied to nothing and logged once as
//! `config_change_needs_restart` ([`needs_restart`]), as in Python.
//!
//! Difference from Python, which compares each node's lines as printed: a node's
//! positional values are settings here, so changing one updates the node (in place when it
//! can) where Python restarts it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rasl_config::settings::{RuntimeSettings, UiSettings};
use rasl_config::LoadError;
use rasl_graph::Edge;
use rasl_runtime::{NewSettings, PlanUpdate, RunPlan, RuntimeHandle};

use crate::engine::Engine;
use crate::session::{ReloadOutcome, Session};

/// Seconds between looks at the files.
pub const INTERVAL: Duration = Duration::from_millis(500);

/// Each watched file's modification time and size, or `None` for one that is gone (or a
/// shipped file, which has no path on disk).
type Stamps = BTreeMap<PathBuf, Option<(std::time::SystemTime, u64)>>;

fn stamps(paths: &[PathBuf]) -> Stamps {
    paths
        .iter()
        .map(|p| {
            let stamp = std::fs::metadata(p)
                .ok()
                .and_then(|m| Some((m.modified().ok()?, m.len())));
            (p.clone(), stamp)
        })
        .collect()
}

/// What a running config was started from, for [`watch`].
#[derive(Debug, Clone)]
pub struct Started {
    /// The config's root file.
    pub path: PathBuf,
    /// The plan the runtime started with.
    pub plan: RunPlan,
    /// The `ui` block it started with.
    pub ui: UiSettings,
    /// The `runtime` block it started with.
    pub runtime: RuntimeSettings,
    /// Every file it was read from.
    pub documents: Vec<PathBuf>,
}

impl Started {
    /// What `engine` would start with.
    pub fn of(engine: &Engine) -> Self {
        Self {
            path: engine.path.clone(),
            plan: engine.plan.clone(),
            ui: engine.ui.clone(),
            runtime: engine.runtime.clone(),
            documents: engine.documents.clone(),
        }
    }
}

/// The changes between two loads that apply only when rasl next starts, each as
/// `changed <block> <setting>` (Python's `PlanUpdate.ignored`): every `ui` setting, and every
/// `runtime` setting but `transition`, which a reload applies.
pub fn needs_restart(
    (old_ui, old_runtime): (&UiSettings, &RuntimeSettings),
    (new_ui, new_runtime): (&UiSettings, &RuntimeSettings),
) -> Vec<String> {
    let mut ignored = Vec::new();
    let mut note = |changed: bool, what: &str| {
        if changed {
            ignored.push(format!("changed {what}"));
        }
    };
    note(old_ui.enabled != new_ui.enabled, "ui");
    note(old_ui.host != new_ui.host, "ui host");
    note(old_ui.port != new_ui.port, "ui port");
    note(
        old_runtime.max_consecutive_errors != new_runtime.max_consecutive_errors,
        "runtime max_consecutive_errors",
    );
    note(
        old_runtime.debug_frames != new_runtime.debug_frames,
        "runtime debug_frames",
    );
    ignored
}

/// The update that turns `running` into `engine`'s plan, with `engine`'s transition, or
/// `None` when neither a node nor a show clock changes. Takes the node objects the update
/// starts out of `engine`. Linear in the nodes, edges and clocks of the two plans.
pub fn plan_update(running: &RunPlan, engine: &mut Engine) -> Option<PlanUpdate> {
    let new = &engine.plan;
    let clocks_changed = new.clocks != running.clocks || new.clock_inputs != running.clock_inputs;
    let (old_edges, new_edges) = (Edges::of(running), Edges::of(new));
    let old_nodes: HashSet<&str> = running.node_order().iter().map(|id| &**id).collect();
    let new_nodes: HashSet<&str> = new.node_order().iter().map(|id| &**id).collect();
    let restarts_on_wiring: HashSet<&str> = engine
        .nodes
        .iter()
        .filter(|(_, node)| node.restart_on_wiring_change())
        .map(|(id, _)| &**id)
        .collect();
    let mut added = Vec::new();
    let mut restarted = Vec::new();
    let mut updated = Vec::new();
    let mut rerouted = Vec::new();
    for id in new.node_order() {
        if !old_nodes.contains(&**id) {
            added.push(Arc::clone(id));
            continue;
        }
        let (old_settings, new_settings) = (running.settings.get(id), new.settings.get(id));
        let (Some(old_s), Some(new_s)) = (old_settings, new_settings) else {
            restarted.push(Arc::clone(id));
            continue;
        };
        if !std::ptr::eq(old_s.node_type, new_s.node_type) {
            restarted.push(Arc::clone(id));
            continue;
        }
        // Its inputs or outputs, whoever's connect line changed them (Python's reload)
        if restarts_on_wiring.contains(&**id) && old_edges.wiring(id) != new_edges.wiring(id) {
            restarted.push(Arc::clone(id));
        } else if old_s.config != new_s.config {
            updated.push(NewSettings {
                id: Arc::clone(id),
                node_type: new_s.node_type,
                config: new_s.config.clone(),
            });
        } else if old_edges.incoming(id) != new_edges.incoming(id) {
            rerouted.push(Arc::clone(id));
        }
    }
    let removed: Vec<Arc<str>> = running
        .node_order()
        .iter()
        .filter(|id| !new_nodes.contains(&***id))
        .cloned()
        .collect();
    if !clocks_changed
        && added.is_empty()
        && removed.is_empty()
        && restarted.is_empty()
        && updated.is_empty()
        && rerouted.is_empty()
    {
        return None;
    }
    let fresh: HashSet<&str> = added.iter().chain(&restarted).map(|id| &**id).collect();
    let nodes = std::mem::take(&mut engine.nodes)
        .into_iter()
        .filter(|(id, _)| fresh.contains(&**id))
        .collect();
    let mut changes = Vec::new();
    for (kind, ids) in [
        ("added", &added),
        ("removed", &removed),
        ("restarted", &restarted),
        ("rerouted", &rerouted),
    ] {
        changes.extend(ids.iter().map(|id| format!("{kind} node \"{id}\"")));
    }
    if clocks_changed {
        changes.extend(clock_changes(running, new));
    }
    // The runtime decides whether a node takes them in place or is rebuilt
    changes.extend(
        updated
            .iter()
            .map(|u| format!("changed settings of node \"{}\"", u.id)),
    );
    Some(PlanUpdate {
        plan: engine.plan.clone(),
        nodes,
        added,
        removed,
        restarted,
        updated,
        rerouted,
        changes,
        ignored: Vec::new(),
        transition: engine.runtime.transition.seconds(),
    })
}

/// A plan's edges indexed once by node: each node's incoming edges in a fixed order, and the
/// ports each node has connected.
struct Edges<'p> {
    incoming: HashMap<&'p str, Vec<&'p Edge>>,
    /// Each node's connected (input, output) port names, a back edge included.
    wiring: HashMap<&'p str, (Vec<&'p str>, Vec<&'p str>)>,
}

impl<'p> Edges<'p> {
    fn of(plan: &'p RunPlan) -> Self {
        let mut incoming: HashMap<&str, Vec<&Edge>> = HashMap::new();
        let mut wiring: HashMap<&str, (Vec<&str>, Vec<&str>)> = HashMap::new();
        for edge in plan.edges() {
            incoming.entry(&edge.target).or_default().push(edge);
            wiring
                .entry(&edge.target)
                .or_default()
                .0
                .push(&edge.target_port);
            wiring
                .entry(&edge.source)
                .or_default()
                .1
                .push(&edge.source_port);
        }
        for edges in incoming.values_mut() {
            edges.sort_by(|a, b| {
                (&a.target_port, &a.source, &a.source_port).cmp(&(
                    &b.target_port,
                    &b.source,
                    &b.source_port,
                ))
            });
        }
        for (inputs, outputs) in wiring.values_mut() {
            for ports in [inputs, outputs] {
                ports.sort_unstable();
                ports.dedup();
            }
        }
        Self { incoming, wiring }
    }

    /// `id`'s incoming edges, sorted by port, then source.
    fn incoming(&self, id: &str) -> &[&'p Edge] {
        self.incoming.get(id).map_or(&[], Vec::as_slice)
    }

    /// `id`'s connected input and output ports.
    fn wiring(&self, id: &str) -> Option<&(Vec<&'p str>, Vec<&'p str>)> {
        self.wiring.get(id)
    }
}

/// What changed between two plans' show clocks, each as `clock <name> <what>`. Clocks are
/// matched by name and their parents compared by name, since an update renumbers them.
/// Linear in the clocks.
fn clock_changes(running: &RunPlan, new: &RunPlan) -> Vec<String> {
    /// Each clock by name, with its parent's name (`None` for the show's).
    fn by_name(plan: &RunPlan) -> HashMap<&str, (Option<&str>, f64)> {
        let name = |id: rasl_graph::ClockId| {
            id.index()
                .checked_sub(1)
                .and_then(|i| plan.clocks.get(i))
                .map(|c| &*c.name)
        };
        plan.clocks
            .iter()
            .map(|c| (&*c.name, (name(c.parent), c.rate)))
            .collect()
    }
    let (before, after) = (by_name(running), by_name(new));
    let mut changes = Vec::new();
    for clock in &running.clocks {
        let (parent, rate) = before[&*clock.name];
        match after.get(&*clock.name) {
            None => changes.push(format!("clock {} removed", clock.name)),
            Some(&(_, r)) if r != rate => {
                changes.push(format!("clock {} rate {} to {}", clock.name, rate, r));
            }
            Some(&(p, _)) if p != parent => changes.push(format!("clock {} moved", clock.name)),
            Some(_) => {}
        }
    }
    for clock in &new.clocks {
        if !before.contains_key(&*clock.name) {
            changes.push(format!("clock {} added", clock.name));
        }
    }
    if changes.is_empty() {
        changes.push("changed a clock's live rate input".to_owned());
    }
    changes
}

/// Reload the config `started` was loaded from whenever its files change, until the task
/// is dropped. A reload that fails or is refused is logged and printed, and changes nothing.
/// Each reload's outcome goes into `session` (as Python's `ConfigSession.last_reload`), and
/// once the runtime runs a reloaded graph, so does that graph.
pub async fn watch(started: Started, handle: RuntimeHandle, session: Arc<Session>) {
    let Started {
        path,
        plan: mut running,
        mut ui,
        mut runtime,
        mut documents,
    } = started;
    let mut seen = look(&documents).await;
    loop {
        tokio::time::sleep(INTERVAL).await;
        let mut now = look(&documents).await;
        if now == seen {
            continue;
        }
        // Let the writer finish: wait until nothing changes for one interval
        loop {
            tokio::time::sleep(INTERVAL).await;
            let again = look(&documents).await;
            if again == now {
                break;
            }
            now = again;
        }
        tracing::info!(path = %path.display(), "config_changed");
        let load = {
            let path = path.clone();
            tokio::task::spawn_blocking(move || Engine::load(path)).await
        };
        let mut engine = match load {
            Ok(Ok(engine)) => engine,
            Ok(Err(e)) => {
                // Watch what the failed load read too (a new include, broken or not), so
                // fixing it reloads
                if let LoadError::Config(error) = &e {
                    for read in &error.documents {
                        let read = PathBuf::from(read);
                        if !documents.contains(&read) {
                            documents.push(read);
                        }
                    }
                }
                fail(&session, &e.to_string());
                seen = settled(look(&documents).await, &now);
                continue;
            }
            Err(e) => {
                fail(&session, &e.to_string());
                seen = now;
                continue;
            }
        };
        // What the reload read is as it was before it started (`now`), so a save that
        // landed while it ran is still seen as a change; it may have read new files
        documents = engine.documents.clone();
        seen = settled(look(&documents).await, &now);
        for change in needs_restart((&ui, &runtime), (&engine.ui, &engine.runtime)) {
            tracing::warn!(change, "config_change_needs_restart");
        }
        // Each such change is reported once: the next is against this load
        ui = engine.ui.clone();
        runtime = engine.runtime.clone();
        // Worked out before the update takes the node objects
        let reloaded = match engine.running() {
            Ok(reloaded) => reloaded,
            Err(e) => {
                fail(&session, &e.to_string());
                continue;
            }
        };
        let Some(update) = plan_update(&running, &mut engine) else {
            tracing::info!(changes = 0, "config_reloaded");
            session.set_last_reload(ReloadOutcome::succeeded());
            continue;
        };
        let changes = update.changes.clone();
        let plan = update.plan.clone();
        let transition = update.transition;
        let outcome = match handle.request_update(update) {
            Ok(rx) => rx.await.map_err(|_| "the runtime stopped".to_owned()),
            Err(_) => Err("an earlier update is still being applied".to_owned()),
        };
        match outcome {
            Ok(Ok(())) => {
                running = plan;
                session.set_running(reloaded);
                session.set_last_reload(ReloadOutcome::succeeded());
                tracing::info!(changes = changes.len(), detail = ?changes, transition, "config_reloaded");
            }
            Ok(Err(refused)) => fail(&session, &refused.to_string()),
            Err(e) => fail(&session, &e),
        }
    }
}

/// Each file's stamp, looked up off the runtime's worker threads (a hung network mount
/// stalls only a blocking thread).
async fn look(paths: &[PathBuf]) -> Stamps {
    let paths = paths.to_vec();
    tokio::task::spawn_blocking(move || stamps(&paths))
        .await
        .unwrap_or_default()
}

/// `fresh`, with every file `before` also stamped taking its stamp from `before`.
fn settled(mut fresh: Stamps, before: &Stamps) -> Stamps {
    for (p, stamp) in before {
        if let Some(slot) = fresh.get_mut(p) {
            *slot = *stamp;
        }
    }
    fresh
}

fn fail(session: &Session, error: &str) {
    session.set_last_reload(ReloadOutcome::failed(error));
    tracing::error!(error, "config_reload_failed");
    eprintln!("Config reload failed; the graph keeps running as it was.\n{error}");
}
