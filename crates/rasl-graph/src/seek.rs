//! Cutting a built plan down to what some seekable outputs need, for the editor's preview:
//! the seek planner. Sits beside [`Seekability`], which it reads.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use rasl_signal::PayloadType;

use crate::builder::GraphBuilder;
use crate::counts::PortKey;
use crate::errors::GraphError;
use crate::node::registry::PlanView;
use crate::node::time::Seekability;
use crate::node::Node;
use crate::plan::ExecutionPlan;

/// Why an output asked for is not captured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekRefusal {
    /// The plan has no such node, or the node no such output.
    NoSuchOutput,
    /// Its frames depend on earlier ticks ([`Seekability::ForwardOnly`]).
    ForwardOnly,
    /// Its frames follow the outside world ([`Seekability::Live`]).
    Live,
}

/// The first part of every capture node's id: `#capture0`, `#capture1`, … by the output's
/// place in the request. A config's node ids can never take it (`#` is outside
/// `rasl_config`'s id pattern).
pub const CAPTURE_ID_PREFIX: &str = "#capture";

/// A plan cut for preview ([`cut_for_seek`]).
pub struct SeekCut {
    /// Every node upstream of a captured output, the capture nodes, and nothing else; the
    /// clocks and node clocks as in the plan; the clock inputs whose node is kept (the
    /// runtime refuses a clock input naming a node it does not have). Its node objects are
    /// the plan's own, never started.
    pub plan: ExecutionPlan,
    /// One entry per output asked for, in the order asked: the id of the capture node
    /// reading it, or why there is none.
    pub outputs: Vec<(PortKey, Result<Arc<str>, SeekRefusal>)>,
}

/// Makes the capture node for one wanted output: its id, the output it reads, and the
/// output's payload type.
pub type CaptureFactory<'a> =
    dyn FnMut(Arc<str>, &PortKey, &'static PayloadType) -> Box<dyn Node> + 'a;

/// Cut `plan` to the outputs in `wanted` that are [`Seekability::Seekable`], and connect to
/// each a node made by `capture`, given the id the cut chose for it ([`CAPTURE_ID_PREFIX`]
/// and the output's index in `wanted`), the output and its payload type. The capture node's
/// first input reads the whole output.
///
/// Invariants: the kept nodes are closed upstream (every edge into a kept node comes from
/// a kept node), so every kept node's inputs are exactly as in `plan`; every node not kept
/// is dropped without being started (no device or input node is ever kept: a sink has no
/// output, and a live output is refused); the clocks are kept whole, so each kept node's
/// show time at a given root time is as in `plan`. Dropping the clock inputs of cut nodes
/// changes no kept node's time: a clock with an input has only forward-only nodes on it
/// and below it (`rasl_config` marks them at build), so none of them is kept. The cut plan
/// is built again from the kept nodes and edges ([`GraphBuilder`]), so it is checked as any
/// plan is. Linear in the plan's nodes and edges.
///
/// # Errors
/// [`GraphError`] if a capture node refuses its connection, or if `plan` already has a node
/// whose id starts with [`CAPTURE_ID_PREFIX`] (only a plan built by hand can).
pub fn cut_for_seek(
    mut plan: ExecutionPlan,
    wanted: &[PortKey],
    capture: &mut CaptureFactory<'_>,
) -> Result<SeekCut, GraphError> {
    if let Some(id) = plan
        .nodes()
        .ids()
        .find(|id| id.starts_with(CAPTURE_ID_PREFIX))
    {
        return Err(GraphError::Node {
            node: id.to_string(),
            message: format!("a plan node's id may not start with {CAPTURE_ID_PREFIX}"),
        });
    }

    // Which outputs are captured, and each one's type
    let mut outputs = Vec::with_capacity(wanted.len());
    let mut captured: Vec<(Arc<str>, &PortKey, &'static PayloadType)> = Vec::new();
    for (index, key) in wanted.iter().enumerate() {
        let refusal = match plan.seekability().get(key) {
            None => Some(SeekRefusal::NoSuchOutput),
            Some(Seekability::Seekable) => None,
            Some(Seekability::ForwardOnly) => Some(SeekRefusal::ForwardOnly),
            Some(Seekability::Live) => Some(SeekRefusal::Live),
        };
        if let Some(refusal) = refusal {
            outputs.push((key.clone(), Err(refusal)));
            continue;
        }
        let payload = plan.output_types.get(key).copied().or_else(|| {
            plan.shape(&key.0)
                .and_then(|shape| shape.outputs.get(&key.1))
                .and_then(|spec| spec.primary_type())
        });
        let Some(payload) = payload else {
            return Err(GraphError::Node {
                node: key.0.to_string(),
                message: format!("output '{}' has no known payload type to capture", key.1),
            });
        };
        let id: Arc<str> = Arc::from(format!("{CAPTURE_ID_PREFIX}{index}"));
        outputs.push((key.clone(), Ok(Arc::clone(&id))));
        captured.push((id, key, payload));
    }

    // Every node upstream of a captured output, the outputs' own nodes included
    let edges = PlanView::edges(&plan).to_vec();
    let mut sources: HashMap<&str, Vec<&str>> = HashMap::new();
    for edge in &edges {
        sources.entry(&edge.target).or_default().push(&edge.source);
    }
    let mut keep: HashSet<&str> = HashSet::new();
    let mut todo: Vec<&str> = captured.iter().map(|(_, key, _)| &*key.0).collect();
    while let Some(id) = todo.pop() {
        if keep.insert(id) {
            todo.extend(sources.get(id).into_iter().flatten().copied());
        }
    }
    let keep: HashSet<Arc<str>> = keep.into_iter().map(Arc::from).collect();

    // What the config layer recorded of each kept node, and the clocks
    let info: Vec<(Arc<str>, String, crate::ConfigValue)> = keep
        .iter()
        .filter_map(|id| {
            let type_name = plan.node_type(id)?.to_owned();
            let config = plan.node_config(id)?.clone();
            Some((Arc::clone(id), type_name, config))
        })
        .collect();
    let clocks = std::mem::take(&mut plan.clocks);
    let node_clocks: BTreeMap<Arc<str>, crate::ClockId> = std::mem::take(&mut plan.node_clocks)
        .into_iter()
        .filter(|(id, _)| keep.contains(id))
        .collect();
    let clock_inputs: Vec<crate::ClockInput> = std::mem::take(&mut plan.clock_inputs)
        .into_iter()
        .filter(|input| keep.contains(&input.node))
        .collect();

    // The kept nodes and edges, in the plan's order, then the capture nodes; every other
    // node object is dropped here, never started
    let mut builder = GraphBuilder::new();
    for (id, node) in plan.take_nodes() {
        if keep.contains(&id) {
            builder.add_node(node)?;
        }
    }
    for edge in edges
        .iter()
        .filter(|e| keep.contains(&e.source) && keep.contains(&e.target))
    {
        builder.connect(
            &edge.source,
            &edge.source_port,
            &edge.target,
            &edge.target_port,
            edge.source_slice,
            edge.target_slice,
            edge.repeat,
            edge.repeat_until,
        )?;
    }
    for (id, key, payload) in captured {
        let node = capture(Arc::clone(&id), key, payload);
        let Some(input) = node.inputs().names().next().map(str::to_owned) else {
            return Err(GraphError::Node {
                node: id.to_string(),
                message: "a capture node needs an input".to_owned(),
            });
        };
        builder.add_node(node)?;
        builder.connect(&key.0, &key.1, &id, &input, None, None, 1, None)?;
    }
    let mut cut = builder.build(false)?;
    for (id, type_name, config) in info {
        cut.set_node_info(&id, type_name, config);
    }
    cut.clocks = clocks;
    cut.node_clocks = node_clocks;
    cut.clock_inputs = clock_inputs;
    Ok(SeekCut { plan: cut, outputs })
}
