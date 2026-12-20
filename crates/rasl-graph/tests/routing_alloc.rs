//! Input routing allocates nothing in the steady state (the show thread's rule): every
//! buffered input port of the builder-level fixture graphs (merged sources, slices,
//! repeats, `repeat_until`, a graph input's slice) and every passthrough is populated many
//! times, with the reader holding the previous frame as the runtime's input slot does, and
//! must make no allocator call after the first pulls. That includes colour sources merged
//! into a buffer (`sliced_colour_fan_in`), whose model type and tags are reused per pull.
//!
//! Known exception: a source that needs a new payload (a port's coercion to a type that
//! normalises or reshapes values, and a colour converted to a port's `device_model` by
//! `PayloadType::to_model`) allocates that payload, as the contract's `to_model` returns a
//! new matrix. Such ports are listed and skipped here (bead rasl-r4a).

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use common::fixtures::{build, graphs};
use ndarray::Array2;
use rasl_graph::testing::alloc::{allocations, CountingAllocator};
use rasl_graph::PortKey;
use rasl_signal::{Frame, MatrixPayload, Tags};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[test]
fn input_routing_allocates_nothing_in_the_steady_state() {
    let mut checked = Vec::new();
    let mut skipped = Vec::new();
    for (name, graph) in &graphs() {
        let mut plan = build(graph);
        // One frame per output port, of its resolved type, count and width
        let mut frames: BTreeMap<(String, String), Frame> = BTreeMap::new();
        for (key, ty) in &plan.output_types {
            let rows = plan.output_counts.get(key).copied().unwrap_or(1);
            let cols = ty.components.unwrap_or(1);
            let tags = Tags {
                model: ty.model.map(Arc::from),
                encoding: None,
            };
            let data = Array2::from_elem((rows, cols), 0.5);
            let payload = MatrixPayload::of_type(ty, data, tags).unwrap();
            frames.insert(
                (key.0.to_string(), key.1.to_string()),
                Frame::new("t", 0.0, payload),
            );
        }
        // Resolve through a table built once: a map lookup would allocate its key
        let table: Vec<(PortKey, Frame)> = frames
            .iter()
            .map(|((n, p), f)| ((Arc::from(n.as_str()), Arc::from(p.as_str())), f.clone()))
            .collect();
        let resolve = |node: &str, port: &str, _back: bool| {
            table
                .iter()
                .find(|((n, p), _)| &**n == node && &**p == port)
                .map(|(_, f)| f.clone())
        };
        for (key, program) in plan.input_programs.iter_mut() {
            let label = format!("{name}: {}.{}", key.0, key.1);
            if program.device_model.is_some() {
                skipped.push(label);
                continue;
            }
            // Warm up: the first pulls allocate the port's two arrays, and a colour port's
            // first pull runs its model's `from_data` once (the test types' copies the data,
            // so its second array comes a pull later)
            let mut held = program.populate(&resolve).unwrap();
            for _ in 0..2 {
                held = program.populate(&resolve).unwrap().or(held);
            }
            let calls = allocations(|| {
                for _ in 0..50 {
                    let next = program.populate(&resolve).unwrap();
                    // The reader keeps the previous frame until the next one replaces it
                    held = next.or(held.take());
                }
            });
            assert_eq!(calls, 0, "{label} allocated {calls} times in 50 pulls");
            assert_eq!(program.fallbacks(), 0, "{label}");
            checked.push(label);
        }
    }
    assert!(checked.len() >= 15, "checked only {checked:?}");
    assert_eq!(skipped, ["colour_pass_through_and_device_model: lamp.in"]);
}
