//! Step 1 of a plan update, on the control side: check that the update's node objects match
//! its plan, and prepare every node's new settings (`rasl_graph::prepare_update`, which
//! builds a replacement node when the running one cannot take them in place). Nothing here
//! touches a running node, so none of it runs on the show thread.

use std::sync::Arc;

use rasl_graph::{prepare_update, PreparedUpdate, TimeModel};

use crate::clocks::{ClockControl, SAME_RATE};
use crate::executor::panicked;
use crate::panic::catch;
use crate::plan::{NodeObjectsError, NodeSettings, PlanUpdate, RunPlan, MAX_TRANSITION_S};
use crate::runtime::UpdateRefused;
use crate::show::{Checked, Commit, Rebase};

/// How close two clocks' show times (seconds) must be at the swap for a node moved from one
/// to the other to keep running (decision 2). The cases decision 2 names (wrapping nodes in
/// a new clock, removing a clock at rate 1 that never eased) are equal bit for bit, as both
/// sides come from the same pieces; this only absorbs the rounding of nested rates (0.5 x 2).
/// Absolute: a nanosecond of show time is far below anything a node can show. After very
/// long uptimes (around 1e7 s) the rounding of a nested product can exceed it; the node is
/// then restarted when it need not be, never kept when it should not be.
const SAME_TIME_S: f64 = 1e-9;

/// Check `update` against `current`, the running plan (every node of which is running or
/// waiting to start), and prepare its new settings. One refusal refuses the whole update.
/// A node that cannot take its settings in place is rebuilt and restarted, never left on its
/// old settings. `clocks` and `now` (the wall clock, `tick.t`) judge the nodes the update
/// moves to another show clock. Also returns whether a moved node was kept running because
/// its two clocks agreed: then clock commands must wait for the swap.
pub(crate) fn check(
    current: &RunPlan,
    mut update: PlanUpdate,
    clocks: &ClockControl,
    now: f64,
) -> Result<(Checked, bool), UpdateRefused> {
    // The plan and the objects travel apart: refuse an update where they disagree before
    // anything is touched
    check_objects(current, &update).map_err(|e| UpdateRefused::Invalid(e.to_string()))?;
    if !(0.0..=MAX_TRANSITION_S).contains(&update.transition) {
        return Err(UpdateRefused::Invalid(format!(
            "transition must be 0 to {MAX_TRANSITION_S} seconds, got {}",
            update.transition
        )));
    }
    crate::clocks::check_clocks(&update.plan.clocks, &update.plan.node_clocks)
        .map_err(|e| UpdateRefused::Invalid(e.to_string()))?;
    crate::clocks::check_clock_inputs(&update.plan.clocks, &update.plan.clock_inputs)
        .map_err(|e| UpdateRefused::Invalid(e.to_string()))?;
    if let Some(input) = update
        .plan
        .clock_inputs
        .iter()
        .find(|i| !update.plan.contains(&i.node))
    {
        return Err(UpdateRefused::Invalid(format!(
            "a clock's live rate input reads node {}, which the plan does not have",
            input.node
        )));
    }
    let (kept_moved, rebased) = restart_moved(current, &mut update, clocks, now)?;
    let (commits, stepped) = prepare_settings(current, &mut update)?;
    carry_settings(current, &mut update);
    // After prepare_settings: a node rebuilt for its settings counts as restarted, and one
    // whose output steps in place as changed
    let fades = crate::fade::targets(current, &update, &stepped);
    Ok((
        Checked {
            update,
            commits,
            fades,
            rebased,
        },
        kept_moved,
    ))
}

/// Deal with every node `update` keeps that it moves to another show clock (by clock
/// name), time model decision 2 as Matt narrowed it on 2026-12-17 (option C):
///
/// - The two clocks show the same time at the swap, at the same rate, and hold that rate
///   (wrapping running nodes in a new clock, or removing a clock at rate 1 that never
///   eased): the node keeps running. Judged from the schedules a little ahead of `now`; the
///   runtime holds clock commands until the update is swapped in, so the clocks agree at
///   the swap too. Never for a clock whose time is integrated on the show thread (a live
///   rate input).
/// - Otherwise, a node that rebases its show time ([`rasl_graph::Node::rebases_show_time`])
///   keeps running and is rebased at the swap, from the two clocks' times there.
/// - Otherwise a Pure or External node keeps running as it is: it reads the new clock's
///   time from the swap on (a fresh Pure node would show the same; an External one follows
///   the outside world).
/// - Otherwise (Stateful, or not known) it is restarted, built from its settings in the
///   new plan, else its current ones (a node the update keeps without new settings keeps
///   its current ones, as `carry_settings` does later); its new settings, if any, are not
///   applied in place.
///
/// The time model is the new plan's for the node (its new settings), else the running
/// plan's. Returns whether any moved node was kept for its clocks agreeing (clock commands
/// must then wait for the swap), and the nodes to rebase.
fn restart_moved(
    current: &RunPlan,
    update: &mut PlanUpdate,
    clocks: &ClockControl,
    now: f64,
) -> Result<(bool, Vec<Rebase>), UpdateRefused> {
    let gone = |update: &PlanUpdate, id: &str| {
        update.removed.iter().any(|r| &**r == id) || update.restarted.iter().any(|r| &**r == id)
    };
    let moved: Vec<Arc<str>> = update
        .plan
        .node_order()
        .iter()
        .filter(|id| {
            current.contains(id)
                && !gone(update, id)
                && current.clock_name(id) != update.plan.clock_name(id)
        })
        .cloned()
        .collect();
    let mut rebased = Vec::new();
    if moved.is_empty() {
        return Ok((false, rebased));
    }
    let mut kept = false;
    let at = now + clocks.lead();
    let next = clocks.reconfigure(
        &update.plan.clocks,
        &update.plan.clock_inputs,
        update.transition,
        at,
        now,
    );
    for id in moved {
        let (old, new) = (current.clock_of(&id), update.plan.clock_of(&id));
        let (s0, r0) = clocks.current().at(old, at);
        let (s1, r1) = next.set.at(new, at);
        let same = !clocks.is_live(old)
            && !next.is_live(new)
            && clocks.current().holds_from(old, at)
            && next.set.holds_from(new, at)
            && (s0 - s1).abs() <= SAME_TIME_S
            && (r0 - r1).abs() <= SAME_RATE * r0.abs().max(1.0);
        if same {
            kept = true;
            continue;
        }
        let time = update
            .plan
            .node_time
            .get(&id)
            .or_else(|| current.node_time.get(&id))
            .copied();
        match time {
            Some(time) if time.rebases => {
                rebased.push(Rebase {
                    id,
                    from: old,
                    to: new,
                    from_s: None,
                    done: false,
                });
                continue;
            }
            Some(time) if time.model != TimeModel::Stateful => continue,
            _ => {}
        }
        let settings = update
            .updated
            .iter()
            .find(|u| u.id == id)
            .map(|u| NodeSettings {
                node_type: u.node_type,
                config: u.config.clone(),
            })
            .or_else(|| update.plan.settings.get(&id).cloned())
            .or_else(|| current.settings.get(&id).cloned())
            .ok_or_else(|| {
                UpdateRefused::Invalid(format!(
                    "node {id} moves to another show clock but its settings are not known"
                ))
            })?;
        let node = catch(|| (settings.node_type.build)(&settings.config))
            .map_err(|m| UpdateRefused::Invalid(format!("node {id}: {}", panicked(&m))))?
            .map_err(|e| UpdateRefused::Invalid(format!("node {id}: {}", e.message)))?;
        update.updated.retain(|u| u.id != id);
        update.rerouted.retain(|r| *r != id);
        update.plan.settings.insert(Arc::clone(&id), settings);
        update.restarted.push(Arc::clone(&id));
        update.nodes.push((id, node));
    }
    Ok((kept, rebased))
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
            return Err(UpdateRefused::Invalid(format!(
                "node {id} has new settings but is not a running node the update keeps"
            )));
        }
        let Some(old) = current.settings.get(id) else {
            return Err(UpdateRefused::Invalid(format!(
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
        .map_err(|m| UpdateRefused::Invalid(format!("node {id}: {}", panicked(&m))))?
        .map_err(|e| UpdateRefused::Invalid(format!("node {id}: {}", e.message)))?;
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
