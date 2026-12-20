//! The capture sink: records the frames one output sends it, for preview only.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use rasl_graph::{
    BaseNodeConfig, InputPortSpec, Node, NodeBase, NodeError, OutputPortSpec, PortIo, PortSpecs,
    TickContext, Wiring,
};
use rasl_signal::{Frame, Payload, PayloadType};

/// The capture sink's one input.
const INPUT: &str = "in";

/// The pull rate a capture sink declares, in Hz: any positive rate makes it a rate driver,
/// which the preview's ticks pull every tick whatever the rate.
const DRIVER_HZ: f64 = 1.0;

/// A sink with one input, of the captured output's payload type, that keeps each frame it
/// is pulled with in the next of its preallocated sample slots. Never sent anywhere; never
/// registered as a config node type. Declares a pull rate only so the runtime counts it a
/// rate driver; the preview's ticks, not the rate, time its pulls.
pub struct CaptureSink {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    record: Captured,
}

/// What a capture sink recorded. Cheap to clone; read once the ticks are done.
#[derive(Clone)]
pub struct Captured {
    record: Arc<Mutex<Record>>,
}

/// The frames so far, and their payload bytes.
struct Record {
    frames: Vec<Option<Frame>>,
    bytes: usize,
}

/// A capture sink with id `id` (the one `rasl_graph::cut_for_seek` chose: never a config's)
/// reading payloads of type `payload`, with room for `samples` frames, and its record.
pub fn capture(
    id: Arc<str>,
    payload: &'static PayloadType,
    samples: usize,
) -> (CaptureSink, Captured) {
    let record = Captured {
        record: Arc::new(Mutex::new(Record {
            frames: Vec::with_capacity(samples),
            bytes: 0,
        })),
    };
    let sink = CaptureSink {
        base: NodeBase::new(&BaseNodeConfig {
            id: id.to_string(),
            metadata: BTreeMap::new(),
            max_consecutive_errors: None,
        }),
        inputs: PortSpecs::new([(INPUT, InputPortSpec::new(payload))]),
        outputs: PortSpecs::empty(),
        record: record.clone(),
    };
    (sink, record)
}

impl Captured {
    fn lock(&self) -> std::sync::MutexGuard<'_, Record> {
        self.record.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One entry per pull so far: the frame it received, or `None` when its input had none.
    pub fn frames(&self) -> Vec<Option<Frame>> {
        self.lock().frames.clone()
    }

    /// The payload bytes recorded so far, counted as each frame is kept (the worker checks
    /// them against [`crate::MAX_FRAME_BYTES`] after every tick).
    pub fn bytes(&self) -> usize {
        self.lock().bytes
    }
}

/// A payload's bytes as an answer carries them.
fn payload_bytes(payload: &Payload) -> usize {
    match payload {
        Payload::Matrix(m) => m.data().len() * std::mem::size_of::<f32>(),
        Payload::Counter(c) => std::mem::size_of_val(c),
    }
}

#[async_trait::async_trait]
impl Node for CaptureSink {
    fn base(&self) -> &NodeBase {
        &self.base
    }

    fn base_mut(&mut self) -> &mut NodeBase {
        &mut self.base
    }

    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }

    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }

    fn pull_rate(&self, _wiring: &Wiring) -> Option<f64> {
        Some(DRIVER_HZ)
    }

    /// Keep the input's frame (a clone of its shared data), or `None` for no frame. Runs on
    /// the preview worker, never the show thread.
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let frame = io.read(INPUT)?.cloned();
        let mut record = self.record.lock();
        record.bytes += frame.as_ref().map_or(0, |f| payload_bytes(f.payload()));
        record.frames.push(frame);
        Ok(())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
