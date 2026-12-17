//! Step 1 of a plan update, on the control side: check that the update's node objects match
//! its plan, and prepare every node's new settings (`rasl_graph::prepare_update`, which
//! builds a replacement node when the running one cannot take them in place). Nothing here
//! touches a running node, so none of it runs on the show thread.

use std::sync::Arc;

use rasl_graph::{prepare_update, PreparedUpdate};

use crate::executor::panicked;
use crate::panic::catch;
use crate::plan::{NodeObjectsError, NodeSettings, PlanUpdate, RunPlan, MAX_TRANSITION_S};
use crate::runtime::UpdateRefused;
use crate::show::{Checked, Commit};

/// Check `update` against `current`, the running plan (every node of which is running or
/// waiting to start), and prepare its new settings. One refusal refuses the whole update.
/// A node that cannot take its settings in place is rebuilt and restarted, never left on its
/// old settings.
pub(crate) fn check(current: &RunPlan, mut update: PlanUpdate) -> Result<Checked, UpdateRefused> {
    // The plan and the objects travel apart: refuse an update where they disagree before
    // anything is touched
    check_objects(current, &update).map_err(|e| UpdateRefused(e.to_string()))?;
    if !(0.0..=MAX_TRANSITION_S).contains(&update.transition) {
        return Err(UpdateRefused(format!(
            "transition must be 0 to {MAX_TRANSITION_S} seconds, got {}",
            update.transition
        )));
    }
    if update.plan.clocks != current.clocks || update.plan.clock_inputs != current.clock_inputs {
        // The reload rules for clocks (time model T2) land with the Rust config reload
        return Err(UpdateRefused(
            "a plan update cannot change the show clocks yet".to_owned(),
        ));
    }
    if let Some(node) = moved_clock(current, &update) {
        // A kept node's show time would jump to the other clock's (time model, reload
        // rules): until those land with the Rust config reload, refuse it
        return Err(UpdateRefused(format!(
            "a plan update cannot move the kept node {node} to another show clock yet; \
             restart it instead"
        )));
    }
    crate::clocks::check_clocks(&update.plan.clocks, &update.plan.node_clocks)
        .map_err(|e| UpdateRefused(e.to_string()))?;
    let (commits, stepped) = prepare_settings(current, &mut update)?;
    carry_settings(current, &mut update);
    // After prepare_settings: a node rebuilt for its settings counts as restarted, and one
    // whose output steps in place as changed
    let fades = crate::fade::targets(current, &update, &stepped);
    Ok(Checked {
        update,
        commits,
        fades,
    })
}

/// The first node `update` keeps running (neither removed nor restarted) whose show clock
/// it changes.
fn moved_clock<'a>(current: &RunPlan, update: &'a PlanUpdate) -> Option<&'a str> {
    let gone = |id: &str| {
        update.removed.iter().any(|r| &**r == id) || update.restarted.iter().any(|r| &**r == id)
    };
    update.plan.node_order().iter().map(|id| &**id).find(|id| {
        current.contains(id) && !gone(id) && current.clock_of(id) != update.plan.clock_of(id)
    })
}

/// An update brings exactly one object for each node it adds or restarts, and none for any
/// other; every other node of its plan must be one it keeps, started or not.
fn check_objects(current: &RunPlan, update: &PlanUpdate) -> Result<(), NodeObjectsError> {
    let fresh: Vec<&str> = update
        .added
        .iter()
        .chain(&update.restarted)
        .map(|id| &**id)
        .collect();
    NodeObjectsError::check(
        fresh.iter().copied(),
        update.nodes.iter().map(|(id, _)| &**id),
    )?;
    let gone = |id: &str| {
        update.removed.iter().any(|r| &**r == id) || update.restarted.iter().any(|r| &**r == id)
    };
    let mut missing: Vec<String> = update
        .plan
        .node_order()
        .iter()
        .filter(|id| !fresh.contains(&&***id) && (gone(id) || !current.contains(id)))
        .map(|id| id.to_string())
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    missing.sort();
    Err(NodeObjectsError {
        missing,
        ..NodeObjectsError::default()
    })
}

/// Prepare every changed setting of `update` against the node's current ones, changing
/// nothing. One the node takes in place becomes a [`Commit`]; for one it cannot, the node
/// built while preparing joins `update.nodes` and its id `update.restarted`. Also returns
/// the nodes taking settings in place whose output steps ([`rasl_graph::NodeType::steps`]).
fn prepare_settings(
    current: &RunPlan,
    update: &mut PlanUpdate,
) -> Result<(Vec<Commit>, Vec<Arc<str>>), UpdateRefused> {
    let mut commits = Vec::new();
    let mut stepped = Vec::new();
    let mut rebuilt = Vec::new();
    for settings in &update.updated {
        let id = &settings.id;
        let replaced = update
            .removed
            .iter()
            .chain(&update.restarted)
            .any(|r| r == id);
        if replaced || !current.contains(id) {
            return Err(UpdateRefused(format!(
                "node {id} has new settings but is not a running node the update keeps"
            )));
        }
        let Some(old) = current.settings.get(id) else {
            return Err(UpdateRefused(format!(
                "node {id} has new settings but its current settings are not known"
            )));
        };
        let prepared = catch(|| {
            prepare_update(
                old.node_type,
                &old.config,
                settings.node_type,
                &settings.config,
            )
        })
        .map_err(|m| UpdateRefused(format!("node {id}: {}", panicked(&m))))?
        .map_err(|e| UpdateRefused(format!("node {id}: {}", e.message)))?;
        match prepared {
            PreparedUpdate::InPlace { base, own } => {
                if settings.node_type.steps(&old.config, &settings.config) {
                    stepped.push(Arc::clone(id));
                }
                commits.push((Arc::clone(id), base, own));
            }
            PreparedUpdate::Restart(node) => rebuilt.push((Arc::clone(id), node)),
        }
    }
    for settings in &update.updated {
        update.plan.settings.insert(
            Arc::clone(&settings.id),
            NodeSettings {
                node_type: settings.node_type,
                config: settings.config.clone(),
            },
        );
    }
    for (id, node) in rebuilt {
        update.updated.retain(|u| u.id != id);
        update.restarted.push(Arc::clone(&id));
        update.nodes.push((id, node));
    }
    Ok((commits, stepped))
}

/// A node the update keeps, with no new settings and none in the update's plan, keeps its
/// current ones.
fn carry_settings(current: &RunPlan, update: &mut PlanUpdate) {
    let fresh = |id: &str| {
        update
            .added
            .iter()
            .chain(&update.restarted)
            .any(|r| &**r == id)
    };
    let kept: Vec<(Arc<str>, NodeSettings)> = update
        .plan
        .node_order()
        .iter()
        .filter(|id| !fresh(id) && !update.plan.settings.contains_key(*id))
        .filter_map(|id| Some((Arc::clone(id), current.settings.get(id)?.clone())))
        .collect();
    update.plan.settings.extend(kept);
}
