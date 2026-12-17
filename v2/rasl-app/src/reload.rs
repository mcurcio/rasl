//! Reload on change: watch the config's files, and turn a change into an update of the
//! running plan (Python's `rasl.config.watch` and `rasl.config.reload`).
//!
//! [`watch`] checks the files the config was loaded from (the root and every file it
//! includes) every half second. Once they have stayed the same for one interval it loads
//! the config again off the runtime's threads, works the update out ([`plan_update`]) and
//! hands it to the runtime, which applies it between two ticks with the new config's
//! `runtime { transition }`: a kept sink whose input changes crossfades, and a node that
//! takes new settings in place eases them. A reload that fails, or that the runtime
//! refuses, changes nothing: the graph keeps running as it was.
//!
//! The update is worked out from the two plans, node by node, by plan id:
//!
//! - a node only in the new plan is **added**, one only in the old is **removed**;
//! - a node whose type or show clock changed is **restarted** (a new object is started;
//!   the design's refinement, keeping a node whose show time is equal on both clocks at
//!   the swap, is not built);
//! - a node whose settings changed is **updated**: the runtime gives them to the running
//!   node in place where its type can take them, else builds and starts a new one;
//! - a node whose incoming connections alone changed is **rerouted**, unless its type
//!   restarts when its wiring changes (`restart_on_wiring_change`) and the ports it has
//!   connected changed, which **restarts** it;
//! - every other node keeps running untouched.
//!
//! Differences from Python, which compares each node's lines as printed: a node's
//! positional values are settings here, so changing one updates the node (in place when it
//! can) where Python restarts it; and a change outside the graphs (the `ui` block, other
//! `runtime` settings) is not reported as needing a restart. The plan's show clocks cannot
//! change on a reload yet: the runtime refuses such an update.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rasl_graph::Edge;
use rasl_runtime::{NewSettings, PlanUpdate, RunPlan, RuntimeHandle};

use crate::engine::Engine;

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

/// The update that turns `running` into `engine`'s plan, with `engine`'s transition, or
/// `None` when no node changes. Takes the node objects the update starts out of `engine`.
pub fn plan_update(running: &RunPlan, engine: &mut Engine) -> Option<PlanUpdate> {
    let new = &engine.plan;
    let incoming = |plan: &RunPlan, id: &str| -> Vec<Edge> {
        let mut edges: Vec<Edge> = plan.edges().filter(|e| &*e.target == id).cloned().collect();
        edges.sort_by(|a, b| {
            (&a.target_port, &a.source, &a.source_port).cmp(&(
                &b.target_port,
                &b.source,
                &b.source_port,
            ))
        });
        edges
    };
    let mut added = Vec::new();
    let mut restarted = Vec::new();
    let mut updated = Vec::new();
    let mut rerouted = Vec::new();
    for id in new.node_order() {
        if !running.contains(id) {
            added.push(Arc::clone(id));
            continue;
        }
        let (old_settings, new_settings) = (running.settings.get(id), new.settings.get(id));
        let same_type = match (old_settings, new_settings) {
            (Some(a), Some(b)) => std::ptr::eq(a.node_type, b.node_type),
            _ => false,
        };
        // A node moved to another show clock restarts there (its show time would jump)
        if !same_type || running.clock_of(id) != new.clock_of(id) {
            restarted.push(Arc::clone(id));
            continue;
        }
        let (old_s, new_s) = (
            old_settings.expect("same type"),
            new_settings.expect("same type"),
        );
        let rewired = incoming(running, id) != incoming(new, id);
        let restarts_on_wiring = engine
            .nodes
            .iter()
            .find(|(n, _)| n == id)
            .is_some_and(|(_, node)| node.restart_on_wiring_change());
        if rewired && restarts_on_wiring && running.wiring(id) != new.wiring(id) {
            restarted.push(Arc::clone(id));
        } else if old_s.config != new_s.config {
            updated.push(NewSettings {
                id: Arc::clone(id),
                node_type: new_s.node_type,
                config: new_s.config.clone(),
            });
        } else if rewired {
            rerouted.push(Arc::clone(id));
        }
    }
    let removed: Vec<Arc<str>> = running
        .node_order()
        .iter()
        .filter(|id| !new.contains(id))
        .cloned()
        .collect();
    if added.is_empty()
        && removed.is_empty()
        && restarted.is_empty()
        && updated.is_empty()
        && rerouted.is_empty()
    {
        return None;
    }
    let fresh: Vec<Arc<str>> = added.iter().chain(&restarted).cloned().collect();
    let nodes = std::mem::take(&mut engine.nodes)
        .into_iter()
        .filter(|(id, _)| fresh.iter().any(|f| f == id))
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
    changes.extend(updated.iter().map(|u| format!("updated node \"{}\"", u.id)));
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

/// Reload the config at `path` whenever its files change, until the task is dropped.
/// `running` is the plan the runtime started with, `documents` the files it was loaded
/// from. A reload that fails or is refused is logged and printed, and changes nothing.
pub async fn watch(
    path: PathBuf,
    mut running: RunPlan,
    mut documents: Vec<PathBuf>,
    handle: RuntimeHandle,
) {
    let mut seen = stamps(&documents);
    loop {
        tokio::time::sleep(INTERVAL).await;
        let mut now = stamps(&documents);
        if now == seen {
            continue;
        }
        // Let the writer finish: wait until nothing changes for one interval
        loop {
            tokio::time::sleep(INTERVAL).await;
            let again = stamps(&documents);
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
                fail(&e.to_string());
                seen = now;
                continue;
            }
            Err(e) => {
                fail(&e.to_string());
                seen = now;
                continue;
            }
        };
        // What the reload read is as it was before it started (`now`), so a save that
        // landed while it ran is still seen as a change; it may have read new files
        documents = engine.documents.clone();
        seen = stamps(&documents);
        for (p, stamp) in &now {
            seen.insert(p.clone(), *stamp);
        }
        let Some(update) = plan_update(&running, &mut engine) else {
            tracing::info!(changes = 0, "config_reloaded");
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
                tracing::info!(changes = changes.len(), detail = ?changes, transition, "config_reloaded");
            }
            Ok(Err(refused)) => fail(&refused.to_string()),
            Err(e) => fail(&e),
        }
    }
}

fn fail(error: &str) {
    tracing::error!(error, "config_reload_failed");
    eprintln!("Config reload failed; the graph keeps running as it was.\n{error}");
}
