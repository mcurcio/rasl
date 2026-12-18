//! The plan dump the parity harness compares: what [`GraphBuilder::build`] decided for a
//! config, as JSON, in the format `tools/parity/plans.py` writes from Python's plan (the
//! format is described there; the dumps are under `v2/parity/plans/`).
//!
//! [`GraphBuilder::build`]: crate::GraphBuilder::build

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use crate::counts::PortKey;
use crate::edge::Slice;
use crate::plan::ExecutionPlan;
use crate::routing::{EdgeOp, InputPortProgram};

/// The format version `tools/parity/plans.py` writes.
pub const PLAN_DUMP_FORMAT: u64 = 1;

/// A Rust plan dump without what Python's has no counterpart for, to compare with a dump
/// `tools/parity/plans.py` wrote: today `describe.time` (each node's time model and each
/// output's seekability, which only Rust nodes declare) and `describe.clocks` (each graph's
/// show clock, which only the Rust runtime has).
pub fn python_comparable(dump: &Value) -> Value {
    let mut dump = dump.clone();
    if let Some(Value::Object(describe)) = dump.get_mut("describe") {
        describe.remove("time");
        describe.remove("clocks");
    }
    dump
}

fn slice(value: Option<Slice>) -> Value {
    value.map_or(Value::Null, |s| json!([s.start, s.end]))
}

fn nested<T>(entries: &BTreeMap<PortKey, T>, mut value: impl FnMut(&T) -> Value) -> Value {
    let mut out = Map::new();
    for ((node, port), entry) in entries {
        let ports = out
            .entry(node.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Value::Object(ports) = ports {
            ports.insert(port.to_string(), value(entry));
        }
    }
    Value::Object(out)
}

fn op(op: &EdgeOp) -> Value {
    match op {
        EdgeOp::Copy(c) => json!({
            "op": "copy",
            "source": &*c.source,
            "source_port": &*c.source_port,
            "is_back_edge": c.is_back_edge,
            "src": [c.src_start, c.src_end],
            "dst": [c.dst_start, c.dst_end],
        }),
        EdgeOp::Repeat(r) => json!({
            "op": "repeat",
            "source": &*r.source,
            "source_port": &*r.source_port,
            "is_back_edge": r.is_back_edge,
            "src": [r.src_start, r.src_end],
            "dst": [r.dst_start, r.dst_end],
            "repeat": r.repeat,
            "repeat_until": r.repeat_until,
        }),
    }
}

fn route(program: &InputPortProgram) -> Value {
    json!({
        "rows": program.fixed_rows,
        "cols": program.fixed_cols,
        "passthrough": program.passthrough.as_ref().map(|(n, p)| [&**n, &**p]),
        "passthrough_is_back_edge": program.passthrough_is_back_edge,
        "buffer_type": program.buffer_type.class_name,
        "takes_plain": program.takes_plain,
        "device_model": program.device_model.map(|t| t.class_name),
        "ops": program.ops.iter().map(op).collect::<Vec<_>>(),
    })
}

impl ExecutionPlan {
    /// The plan dump of this plan for the config named `config_name` (`family_room.conf`),
    /// to compare with the Python dump under `v2/parity/plans/`.
    pub fn plan_dump(&self, config_name: &str) -> Value {
        let edges: Vec<Value> = self
            .edges()
            .map(|e| {
                json!([
                    &*e.source,
                    &*e.source_port,
                    &*e.target,
                    &*e.target_port,
                    slice(e.source_slice),
                    slice(e.target_slice),
                    e.repeat,
                    e.repeat_until,
                ])
            })
            .collect();
        let back_edges: Vec<Value> = self
            .back_edges
            .iter()
            .map(|(s, sp, t, tp)| json!([&**s, &**sp, &**t, &**tp]))
            .collect();
        json!({
            "format": PLAN_DUMP_FORMAT,
            "config": config_name,
            "order": self.topological_order.iter().map(|id| &**id).collect::<Vec<_>>(),
            "edges": edges,
            "back_edges": back_edges,
            "input_counts": nested(&self.input_counts, |c| json!(c)),
            "output_counts": nested(&self.output_counts, |c| json!(c)),
            "output_types": nested(&self.output_types, |t| json!(t.class_name)),
            "routes": nested(&self.input_programs, route),
            "cycle_warning": self.cycle_warning,
            "describe": self.describe(),
        })
    }
}
