//! Crossfade on reload: a sink that a plan update keeps, whose input the update changes,
//! fades from the last frame the old graph gave it to the new graph's live output, over the
//! update's [`PlanUpdate::transition`] seconds of tick time.
//!
//! The old nodes do not keep running: the fade blends a snapshot. The steps follow the plan
//! update's ([`crate::show`]):
//!
//! 1. **Which inputs** (control side, [`targets`]): every input port of a node the update
//!    keeps whose upstream it changes: an edge into the port added, removed or changed, or a
//!    node upstream of it (in the old plan or the new) added, removed, restarted, wired
//!    differently, or given a setting in place that steps its output (one outside its
//!    type's [`rasl_graph::NodeType::continuous`], such as a waveform's shape: settings
//!    that ease need no crossfade). Worked out from the two plans and the update's added, removed and
//!    restarted lists; its rerouted list is not needed.
//! 2. **How big** (show, at prepare, [`fill_shapes`]): only rate drivers (the sinks) fade,
//!    so one change is faded once, where it is shown, not again at every node below it; the
//!    show writes the shape of the frame each such input holds into the list it was sent.
//! 3. **Buffers** (control side, [`Fades::new`]): one copy of the old frame and
//!    [`OUT_BUFFERS`] output buffers per fading input, at that shape, the list the show's
//!    fades will live in, with room for every one, and for each input the other inputs
//!    upstream of it in the new plan.
//! 4. **Swap** (show, [`crate::Executor`]): the input's frame (what the sink was last given,
//!    a blend if a fade was running: a reload mid-fade starts from what is shown) is copied
//!    into the fade's `from`. An input with another starting fade upstream of it is cut
//!    instead: what reaches it is smooth already, so one change is faded once, at the
//!    first rate driver it reaches, whichever of its inputs that is. The fade's clock
//!    starts at the first tick after the swap, whether or not the sink is pulled then.
//! 5. **Each fill** (show, in the tick): the new frame and `from` are mixed into a free
//!    output buffer with [`quintic`] of the time gone, through the payload type's mix, and
//!    the sink is given that. Once the time is up the sink reads its input directly again.
//! 6. **Done**: a fade's buffers go back to the control side at the next swap, to be freed
//!    there.
//!
//! A fade cuts (the sink reads the new frame directly) when the transition is 0 s (the
//! default, which changes nothing), when the input holds no matrix frame at the swap or the
//! sink is restarted or removed, and when a new frame cannot be mixed with the one it fades
//! from (another type, shape or colour model: `PayloadType::mix_into` refuses it).
//!
//! The clock runs from the swap, so a sink whose next pull came after a short transition
//! had run out would cut, depending on where in its period the swap fell. A fade therefore
//! lasts at least [`MIN_PERIODS`] of its sink's periods: every fade shows at least one
//! blended frame, whatever the phase.
//!
//! Nothing in a tick allocates, locks or frees, unless a reader still holds every output
//! buffer of a fade (counted with the buffer fallbacks). A fade the show has no room for at
//! a swap is cut and counted ([`crate::Counters::fades_cut_for_room`]).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use ndarray::Array2;
use rasl_signal::smoothing::quintic;
use rasl_signal::{Frame, MatrixPayload};

use crate::lifecycle::NodeMap;
use crate::plan::{PlanUpdate, RunPlan};
use crate::timing::Rates;
use crate::update::Generation;

/// Output buffers per fading input: the one the sink was given last tick may still be
/// held (a device sink hands its frame to its I/O task), and one more for a reader a tick
/// behind.
pub(crate) const OUT_BUFFERS: usize = 3;

/// The shortest fade, in periods of its sink (see the module docs).
pub(crate) const MIN_PERIODS: f64 = 2.0;

/// An input that a plan update may fade: a node it keeps and an input port whose upstream it
/// changes, with the shape (rows, columns) of the frame the port holds, once the show has
/// looked ([`fill_shapes`]).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FadeTarget {
    pub(crate) node: Arc<str>,
    pub(crate) port: Arc<str>,
    pub(crate) shape: Option<(usize, usize)>,
    /// The sink's period in seconds (1 / its rate), once the show has looked; 0 if unknown.
    pub(crate) period: f64,
}

/// The inputs of the nodes `update` keeps whose upstream it changes (step 1), in the new
/// plan's node order, then port order. Runs on the control side. Relies on the update's
/// `added`, `removed` and `restarted` (which the plans cannot show), not on `rerouted`, and on
/// `stepped`, the kept nodes whose settings taken in place step their output.
pub(crate) fn targets(
    current: &RunPlan,
    update: &PlanUpdate,
    stepped: &[Arc<str>],
) -> Vec<FadeTarget> {
    let fresh: HashSet<&str> = update
        .added
        .iter()
        .chain(&update.restarted)
        .map(|id| &**id)
        .collect();
    let old_in = inputs_of(current);
    let new_in = inputs_of(&update.plan);
    // Changed: a node new or gone (by the update's lists or by the plans), restarted, or
    // whose incoming edges differ between the plans. `rerouted` is not trusted: the plans
    // are compared here
    let mut changed: HashSet<&str> = update
        .added
        .iter()
        .chain(&update.removed)
        .chain(&update.restarted)
        .chain(stepped)
        .map(|id| &**id)
        .collect();
    for id in update.plan.node_order() {
        if !current.contains(id) || wiring(&old_in, id) != wiring(&new_in, id) {
            changed.insert(id);
        }
    }
    for id in current.node_order() {
        if !update.plan.contains(id) {
            changed.insert(id);
        }
    }
    let old_up = sources_of(current);
    let new_up = sources_of(&update.plan);
    let mut found = Vec::new();
    for id in update.plan.node_order() {
        if fresh.contains(&**id) || !current.contains(id) {
            continue;
        }
        let ports: BTreeSet<&str> = new_in
            .keys()
            .filter(|(node, _)| *node == &**id)
            .map(|(_, port)| *port)
            .collect();
        for port in ports {
            let key = (&**id, port);
            let new_edges = &new_in[&key];
            let old_edges = old_in.get(&key);
            let affected = old_edges != Some(new_edges)
                || reaches(&new_up, new_edges.iter().map(|e| e.0), &changed)
                || old_edges
                    .is_some_and(|edges| reaches(&old_up, edges.iter().map(|e| e.0), &changed));
            if affected {
                found.push(FadeTarget {
                    node: Arc::clone(id),
                    port: Arc::from(port),
                    shape: None,
                    period: 0.0,
                });
            }
        }
    }
    found
}

/// An edge into a port, as compared between plans: (source, source port, the rest).
type InEdge<'a> = (&'a str, &'a str, String);

/// Each (node, input port)'s incoming edges, sorted.
fn inputs_of(plan: &RunPlan) -> HashMap<(&str, &str), Vec<InEdge<'_>>> {
    let mut map: HashMap<(&str, &str), Vec<InEdge<'_>>> = HashMap::new();
    for edge in plan.edges() {
        let rest = format!(
            "{:?} {:?} {} {:?} {}",
            edge.source_slice,
            edge.target_slice,
            edge.repeat,
            edge.repeat_until,
            plan.is_back_edge(edge)
        );
        map.entry((&edge.target, &edge.target_port))
            .or_default()
            .push((&edge.source, &edge.source_port, rest));
    }
    for edges in map.values_mut() {
        edges.sort();
    }
    map
}

/// Every edge into `id`, by port, sorted: what "its wiring changed" compares.
fn wiring<'a>(
    map: &HashMap<(&'a str, &'a str), Vec<InEdge<'a>>>,
    id: &str,
) -> Vec<(&'a str, InEdge<'a>)> {
    let mut edges: Vec<(&'a str, InEdge<'a>)> = map
        .iter()
        .filter(|((node, _), _)| *node == id)
        .flat_map(|((_, port), edges)| edges.iter().map(move |e| (*port, e.clone())))
        .collect();
    edges.sort();
    edges
}

/// Each node's sources, over every edge.
fn sources_of(plan: &RunPlan) -> HashMap<&str, Vec<&str>> {
    let mut map: HashMap<&str, Vec<&str>> = HashMap::new();
    for edge in plan.edges() {
        map.entry(&edge.target).or_default().push(&edge.source);
    }
    map
}

/// `start` and every node upstream of them.
fn upstream_of<'a>(
    sources: &HashMap<&'a str, Vec<&'a str>>,
    start: impl Iterator<Item = &'a str>,
) -> HashSet<&'a str> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut pending: Vec<&str> = start.collect();
    while let Some(id) = pending.pop() {
        if seen.insert(id) {
            if let Some(up) = sources.get(id) {
                pending.extend(up.iter().copied());
            }
        }
    }
    seen
}

/// Whether any of `start`, or anything upstream of them, is in `changed`.
fn reaches<'a>(
    sources: &HashMap<&'a str, Vec<&'a str>>,
    start: impl Iterator<Item = &'a str>,
    changed: &HashSet<&str>,
) -> bool {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut pending: Vec<&str> = start.collect();
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        if changed.contains(id) {
            return true;
        }
        if let Some(up) = sources.get(id) {
            pending.extend(up.iter().copied());
        }
    }
    false
}

/// Step 2, on the show at prepare: keep the targets that are rate drivers in the new plan
/// (`drivers`), and write the shape of the matrix frame each one's input holds now. Neither
/// allocates.
pub(crate) fn fill_shapes(targets: &mut Vec<FadeTarget>, drivers: &Rates, nodes: &NodeMap) {
    targets.retain(|t| drivers.iter().any(|(id, _)| **id == *t.node));
    for target in targets.iter_mut() {
        target.period = drivers
            .iter()
            .find(|(id, _)| **id == *target.node)
            .map_or(0.0, |(_, hz)| if *hz > 0.0 { 1.0 / hz } else { 0.0 });
        target.shape = nodes
            .get(&target.node)
            .and_then(|runtime| runtime.ports.inputs.iter().find(|s| s.name == target.port))
            .and_then(|slot| slot.frame.as_ref())
            .and_then(|frame| frame.payload().as_matrix())
            .map(|m| m.data().dim());
    }
}

/// A fade's preallocated memory: the old frame's copy and the output buffers.
pub(crate) struct FadeBuffers {
    from: Arc<Array2<f32>>,
    out: [Arc<Array2<f32>>; OUT_BUFFERS],
}

impl FadeBuffers {
    fn new(shape: (usize, usize)) -> Self {
        Self {
            from: Arc::new(Array2::zeros(shape)),
            out: std::array::from_fn(|_| Arc::new(Array2::zeros(shape))),
        }
    }
}

/// One input to fade at a swap: buffers when it fades, none when the swap cuts any fade
/// running on it.
pub(crate) struct FadeStart {
    pub(crate) node: Arc<str>,
    pub(crate) port: Arc<str>,
    pub(crate) buffers: Option<FadeBuffers>,
    /// This input's fade length: the transition, stretched to [`MIN_PERIODS`] of its sink.
    pub(crate) seconds: f64,
    /// The other starts (indices into the swap's list) whose node is upstream of this
    /// input in the new plan. If one of them starts, what reaches this input is smooth
    /// already, and this one is cut rather than faded twice.
    fed_by: Vec<usize>,
    /// Whether the swap started this fade (before any is cut for being fed by another).
    began: bool,
}

/// What a swap brings for fades (step 3), built on the control side.
pub(crate) struct Fades {
    /// The inputs the update changes.
    pub(crate) starts: Vec<FadeStart>,
    /// Empty, with room for every fade the show will hold after the swap: the ones running
    /// (at most `live`) and the ones starting.
    pub(crate) list: Vec<Fade>,
    /// The update that starts them, set at the swap ([`crate::settle::holds`]).
    pub(crate) generation: Generation,
}

impl Fades {
    /// The swap's fades for `targets`, with `seconds` of transition, in `plan` (the new
    /// plan); `live` is how many fades the show held after the last swap (the most that can
    /// still be running).
    pub(crate) fn new(seconds: f64, targets: Vec<FadeTarget>, live: usize, plan: &RunPlan) -> Self {
        let fading = seconds > 0.0 && seconds.is_finite();
        let sources = sources_of(plan);
        let fed_by: Vec<Vec<usize>> = targets
            .iter()
            .map(|t| {
                let start = plan
                    .edges()
                    .filter(|e| *e.target == *t.node && *e.target_port == *t.port)
                    .map(|e| &*e.source);
                let upstream = upstream_of(&sources, start);
                targets
                    .iter()
                    .enumerate()
                    .filter(|(_, other)| other.node != t.node && upstream.contains(&*other.node))
                    .map(|(j, _)| j)
                    .collect()
            })
            .collect();
        let starts: Vec<FadeStart> = targets
            .into_iter()
            .zip(fed_by)
            .map(|(t, fed_by)| FadeStart {
                buffers: t.shape.filter(|_| fading).map(FadeBuffers::new),
                seconds: seconds.max(MIN_PERIODS * t.period),
                node: t.node,
                port: t.port,
                fed_by,
                began: false,
            })
            .collect();
        let starting = starts.iter().filter(|s| s.buffers.is_some()).count();
        Self {
            starts,
            list: Vec::with_capacity(live + starting),
            generation: Generation::START,
        }
    }
}

/// What a swap took out of the show's fades, to free on the control side.
#[allow(dead_code)] // never read: carried back only to be freed
pub(crate) struct SpentFades {
    /// Fades that ended, were cut, or were replaced by a new one on the same input.
    pub(crate) ended: Vec<Fade>,
    /// The swap's starts, with the buffers of any that did not start.
    pub(crate) starts: Vec<FadeStart>,
}

/// A fade running on one input, on the show.
pub(crate) struct Fade {
    node: Arc<str>,
    port: Arc<str>,
    seconds: f64,
    /// The time of the first tick after the swap ([`FadeSet::begin_tick`]), or of the
    /// first fill if no tick set it.
    start: Option<f64>,
    /// A copy of the frame faded from, in the fade's own buffer.
    from: MatrixPayload,
    out: [Arc<Array2<f32>>; OUT_BUFFERS],
    next: usize,
    done: bool,
    /// The tick time of its last fill; NaN before the first.
    filled_at: f64,
    /// The update that started it.
    started_by: Generation,
}

impl Fade {
    /// Start fading `node`'s `port` from `frame`, the frame it holds now, over `seconds`.
    /// Gives the buffers back if it cannot: no matrix frame, or a shape larger than the
    /// buffers (the frame changed shape since prepare).
    fn begin(
        node: &Arc<str>,
        port: &Arc<str>,
        seconds: f64,
        mut buffers: FadeBuffers,
        frame: Option<&Frame>,
        started_by: Generation,
    ) -> Result<Self, FadeBuffers> {
        let Some(matrix) = frame.and_then(|f| f.payload().as_matrix()) else {
            return Err(buffers);
        };
        let data = matrix.data();
        let shape = data.dim();
        let mut fits = true;
        for buffer in std::iter::once(&mut buffers.from).chain(&mut buffers.out) {
            fits = fits && Arc::get_mut(buffer).is_some_and(|b| fit(b, shape));
        }
        if !fits {
            return Err(buffers);
        }
        Arc::get_mut(&mut buffers.from)
            .expect("unique")
            .assign(data);
        // The data is already the type's (normalised and shaped): nothing is copied
        let from = match MatrixPayload::shared_normalized(
            matrix.payload_type(),
            Arc::clone(&buffers.from),
            matrix.tags().clone(),
        ) {
            Ok(from) => from,
            Err(_) => return Err(buffers),
        };
        Ok(Self {
            node: Arc::clone(node),
            port: Arc::clone(port),
            seconds,
            start: None,
            from,
            out: buffers.out,
            next: 0,
            done: false,
            filled_at: f64::NAN,
            started_by,
        })
    }

    fn into_buffers(self) -> FadeBuffers {
        FadeBuffers {
            from: Arc::clone(self.from.shared_data()),
            out: self.out,
        }
    }

    /// Whether this fade is on `node`'s `port`.
    pub(crate) fn is_on(&self, node: &str, port: &str) -> bool {
        &*self.node == node && &*self.port == port
    }

    /// The frame to give the input instead of `frame`, filled at tick time `t`: the mix of
    /// the old frame and `frame`. `None` once the fade has ended, or when it cuts here
    /// (`frame` cannot be mixed with the old one); then the input takes `frame`.
    /// `fallbacks` counts output buffers allocated because a reader held all of them.
    pub(crate) fn apply(&mut self, frame: &Frame, t: f64, fallbacks: &mut u64) -> Option<Frame> {
        if self.done {
            return None;
        }
        self.filled_at = t;
        let start = *self.start.get_or_insert(t);
        let progress = (t - start) / self.seconds;
        if progress >= 1.0 || !progress.is_finite() {
            self.done = true;
            return None;
        }
        let blended = self.blend(frame, quintic(progress) as f32, fallbacks);
        if blended.is_none() {
            self.done = true;
        }
        blended
    }

    fn blend(&mut self, frame: &Frame, w: f32, fallbacks: &mut u64) -> Option<Frame> {
        let matrix = frame.payload().as_matrix()?;
        let ty = self.from.payload_type();
        let dim = self.from.data().dim();
        // Another type, shape or colour model cuts: mix_into refuses them (the first two
        // are checked here too, before a buffer is taken). The mix is in the old frame's
        // type and tags (an untagged colour and an srgb-tagged one mix)
        if !std::ptr::eq(matrix.payload_type(), ty) || matrix.data().dim() != dim {
            return None;
        }
        let k = match (0..OUT_BUFFERS)
            .map(|i| (self.next + i) % OUT_BUFFERS)
            .find(|&i| Arc::get_mut(&mut self.out[i]).is_some())
        {
            Some(k) => k,
            None => {
                // Every buffer is held by a reader: the real-time escape hatch. The one
                // replaced is still held, so dropping this reference frees nothing
                *fallbacks += 1;
                let k = self.next;
                self.out[k] = Arc::new(Array2::zeros(dim));
                k
            }
        };
        self.next = (k + 1) % OUT_BUFFERS;
        let out = Arc::get_mut(&mut self.out[k]).expect("unique");
        if !fit(out, dim) {
            return None;
        }
        ty.mix_into(&self.from, matrix, w, out.view_mut()).ok()?;
        // A normalising type (BOOL) keeps its rule; its switch copies valid values anyway
        MatrixPayload::normalize_in_place(ty, out).ok()?;
        let payload = MatrixPayload::shared_normalized(
            ty,
            Arc::clone(&self.out[k]),
            self.from.tags().clone(),
        )
        .ok()?;
        Some(Frame::with_all(
            Arc::clone(frame.topic_arc()),
            frame.timestamp(),
            payload,
            Arc::clone(frame.metadata_arc()),
        ))
    }
}

/// The show's fades, held by the executor.
#[derive(Default)]
pub(crate) struct FadeSet {
    pub(crate) list: Vec<Fade>,
    /// How many fades in `list` have not ended: the tick's guard, so ended fades cost
    /// nothing until the next swap takes them out.
    pub(crate) running: usize,
    /// Fades started at the last swap whose clock the next tick sets.
    unstamped: bool,
    /// Output buffers allocated because a reader held all of a fade's (never falls).
    pub(crate) fallbacks: u64,
    /// Fades cut at a swap because the list had no room for them (never falls).
    pub(crate) cut_for_room: u64,
}

impl FadeSet {
    /// At a swap (step 4): keep the fades still running on inputs the swap neither changes
    /// nor stops, start the swap's, cut each started one that another started one feeds,
    /// and give back the rest. `nodes` are the running nodes before the new plan binds their
    /// ports; `stopping` the ones it takes out. Allocates and frees nothing: every list was
    /// sized on the control side.
    pub(crate) fn swap(
        &mut self,
        mut incoming: Fades,
        nodes: &NodeMap,
        stopping: &[Arc<str>],
    ) -> SpentFades {
        let mut ended = std::mem::replace(&mut self.list, std::mem::take(&mut incoming.list));
        let mut i = 0;
        while i < ended.len() {
            let fade = &ended[i];
            let wanted = !fade.done
                && !stopping.contains(&fade.node)
                && !incoming.starts.iter().any(|s| fade.is_on(&s.node, &s.port));
            if wanted && self.list.len() < self.list.capacity() {
                self.list.push(ended.swap_remove(i));
            } else {
                self.cut_for_room += u64::from(wanted);
                i += 1;
            }
        }
        for start in &mut incoming.starts {
            let Some(buffers) = start.buffers.take() else {
                continue;
            };
            let frame = nodes
                .get(&start.node)
                .and_then(|runtime| runtime.ports.inputs.iter().find(|s| s.name == start.port))
                .and_then(|slot| slot.frame.as_ref());
            match Fade::begin(
                &start.node,
                &start.port,
                start.seconds,
                buffers,
                frame,
                incoming.generation,
            ) {
                Ok(fade) if self.list.len() < self.list.capacity() => {
                    self.list.push(fade);
                    start.began = true;
                }
                Ok(fade) => {
                    self.cut_for_room += 1;
                    start.buffers = Some(fade.into_buffers());
                }
                Err(buffers) => start.buffers = Some(buffers),
            }
        }
        // A fade fed by another that started is cut: what reaches it is smooth already.
        // Decided on who began, so a chain cuts all but its top
        for k in 0..incoming.starts.len() {
            let start = &incoming.starts[k];
            if !start.began || !start.fed_by.iter().any(|&j| incoming.starts[j].began) {
                continue;
            }
            if let Some(at) = self
                .list
                .iter()
                .position(|f| f.is_on(&start.node, &start.port))
            {
                let fade = self.list.swap_remove(at);
                incoming.starts[k].buffers = Some(fade.into_buffers());
            }
        }
        self.running = self.list.iter().filter(|f| !f.done).count();
        self.unstamped = self.list.iter().any(|f| f.start.is_none());
        SpentFades {
            ended,
            starts: incoming.starts,
        }
    }

    /// At the start of a tick at time `t`: the fades started at the last swap start now,
    /// whenever their sink is next pulled (a sink slower than the show does not show the
    /// old frame for one more of its periods).
    pub(crate) fn begin_tick(&mut self, t: f64) {
        if !self.unstamped {
            return;
        }
        self.unstamped = false;
        for fade in &mut self.list {
            fade.start.get_or_insert(t);
        }
    }

    /// Whether a fade not yet done filled its sink's input at the tick at tick time `t`, and
    /// was started by an update that holds the reply for `judged` ([`crate::settle`]). One
    /// pass over the list, which the control side sized; nothing when none is running.
    pub(crate) fn holds_settle(&self, t: f64, judged: Generation) -> bool {
        self.running > 0
            && self.list.iter().any(|fade| {
                !fade.done && fade.filled_at == t && crate::settle::holds(fade.started_by, judged)
            })
    }

    /// The frame `node`'s input `port` takes in place of `frame` at tick time `t`, if a fade
    /// runs on it (step 5).
    pub(crate) fn apply(&mut self, node: &str, port: &str, frame: &Frame, t: f64) -> Option<Frame> {
        let fade = self
            .list
            .iter_mut()
            .find(|f| !f.done && f.is_on(node, port))?;
        let blended = fade.apply(frame, t, &mut self.fallbacks);
        if fade.done {
            self.running -= 1;
        }
        blended
    }
}

/// Reshape `array` to `shape` in its own memory. False, and unchanged, if it holds too few
/// values.
fn fit(array: &mut Array2<f32>, shape: (usize, usize)) -> bool {
    if array.dim() == shape {
        return true;
    }
    let dim = array.dim();
    let (mut values, _) = std::mem::take(array).into_raw_vec_and_offset();
    let n = shape.0 * shape.1;
    let ok = values.capacity() >= n;
    let shape = if ok { shape } else { dim };
    values.resize(shape.0 * shape.1, 0.0);
    *array = Array2::from_shape_vec(shape, values).expect("sized above");
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use rasl_graph::Edge;
    use rasl_signal::Tags;

    fn plan(nodes: &[&str], edges: &[(&str, &str, &str)]) -> RunPlan {
        let mut plan = RunPlan::new(nodes.iter().copied());
        for (source, target, port) in edges {
            plan = plan.connect(Edge::new(*source, "out", *target, *port));
        }
        plan
    }

    fn found(current: &RunPlan, update: &PlanUpdate) -> Vec<(String, String)> {
        targets(current, update, &[])
            .into_iter()
            .map(|t| (t.node.to_string(), t.port.to_string()))
            .collect()
    }

    fn pair(node: &str, port: &str) -> (String, String) {
        (node.into(), port.into())
    }

    #[test]
    fn test_only_the_inputs_whose_upstream_changed_are_targets() {
        // a -> mix.x, b -> mix.y, mix -> sink.in; a is replaced by c
        let current = plan(
            &["a", "b", "mix", "sink"],
            &[("a", "mix", "x"), ("b", "mix", "y"), ("mix", "sink", "in")],
        );
        let mut update = PlanUpdate::new(plan(
            &["c", "b", "mix", "sink"],
            &[("c", "mix", "x"), ("b", "mix", "y"), ("mix", "sink", "in")],
        ));
        update.added = vec!["c".into()];
        update.removed = vec!["a".into()];
        // No rerouted list: the plans show mix's new wiring
        assert_eq!(
            found(&current, &update),
            vec![pair("mix", "x"), pair("sink", "in")]
        );
    }

    #[test]
    fn test_an_update_that_changes_nothing_upstream_has_no_targets() {
        let current = plan(&["a", "sink"], &[("a", "sink", "in")]);
        let update = PlanUpdate::new(plan(&["a", "sink"], &[("a", "sink", "in")]));
        assert!(found(&current, &update).is_empty());
    }

    #[test]
    fn test_a_restarted_node_upstream_and_a_rewired_edge_are_changes() {
        let current = plan(&["a", "b", "sink"], &[("a", "sink", "in")]);
        // a restarted: the sink's input changes
        let mut update = PlanUpdate::new(plan(&["a", "b", "sink"], &[("a", "sink", "in")]));
        update.restarted = vec!["a".into()];
        assert_eq!(found(&current, &update), vec![pair("sink", "in")]);
        // a kept, the sink now reads b (both kept): the edge itself changed
        let update = PlanUpdate::new(plan(&["a", "b", "sink"], &[("b", "sink", "in")]));
        assert_eq!(found(&current, &update), vec![pair("sink", "in")]);
    }

    #[test]
    fn test_a_new_or_restarted_node_is_not_a_target() {
        let current = plan(&["a", "sink"], &[("a", "sink", "in")]);
        let mut update = PlanUpdate::new(plan(&["a", "sink"], &[("a", "sink", "in")]));
        update.restarted = vec!["a".into(), "sink".into()];
        assert!(found(&current, &update).is_empty());
    }

    #[test]
    fn test_a_node_removed_upstream_in_the_old_plan_is_a_change() {
        // a -> b -> sink becomes a -> sink; b removed. The edge into the sink changed too,
        // but the old plan's upstream is what names it
        let current = plan(
            &["a", "b", "sink"],
            &[("a", "b", "in"), ("b", "sink", "in")],
        );
        let mut update = PlanUpdate::new(plan(&["a", "sink"], &[("a", "sink", "in")]));
        update.removed = vec!["b".into()];
        assert_eq!(found(&current, &update), vec![pair("sink", "in")]);
    }

    #[test]
    fn test_a_rerouted_list_that_is_wrong_changes_nothing() {
        // a -> mid -> sink, wired the same in both plans. The caller says mid (upstream of
        // the sink) was rerouted; the plans show it was not, so nothing fades
        let wired = || {
            plan(
                &["a", "mid", "sink"],
                &[("a", "mid", "in"), ("mid", "sink", "in")],
            )
        };
        let mut update = PlanUpdate::new(wired());
        update.rerouted = vec!["mid".into(), "sink".into()];
        assert!(found(&wired(), &update).is_empty());
    }

    fn fed_by(targets: &[(&str, &str)], plan: &RunPlan) -> Vec<Vec<usize>> {
        let targets = targets
            .iter()
            .map(|(node, port)| FadeTarget {
                node: (*node).into(),
                port: (*port).into(),
                shape: Some((1, 1)),
                period: 0.0,
            })
            .collect();
        Fades::new(1.0, targets, 0, plan)
            .starts
            .into_iter()
            .map(|s| s.fed_by)
            .collect()
    }

    #[test]
    fn test_each_input_knows_the_targets_upstream_of_it() {
        // a -> one -> two.x, b -> two.y, two -> three: one feeds two.x and three, not two.y
        let new = plan(
            &["a", "b", "one", "two", "three"],
            &[
                ("a", "one", "in"),
                ("one", "two", "x"),
                ("b", "two", "y"),
                ("two", "three", "in"),
            ],
        );
        let targets = [("one", "in"), ("two", "x"), ("two", "y"), ("three", "in")];
        assert_eq!(
            fed_by(&targets, &new),
            vec![vec![], vec![0], vec![], vec![0, 1, 2]]
        );
    }

    fn frame(value: f32) -> Frame {
        Frame::new(
            "t",
            0.0,
            MatrixPayload::new(Array2::from_elem((2, 1), value)),
        )
    }

    fn started(seconds: f64) -> Fade {
        let node: Arc<str> = "sink".into();
        let port: Arc<str> = "in".into();
        let from = frame(0.0);
        Fade::begin(
            &node,
            &port,
            seconds,
            FadeBuffers::new((2, 1)),
            Some(&from),
            Generation(1),
        )
        .ok()
        .expect("starts")
    }

    fn first(frame: &Frame) -> f32 {
        frame.payload().as_matrix().unwrap().data()[[0, 0]]
    }

    #[test]
    fn test_a_reader_holding_every_buffer_costs_a_counted_fallback() {
        let mut fade = started(1.0);
        let (mut fallbacks, mut held) = (0, Vec::new());
        for (i, t) in [0.0, 0.25, 0.5, 0.75].into_iter().enumerate() {
            held.push(fade.apply(&frame(10.0), t, &mut fallbacks).unwrap());
            assert_eq!(fallbacks, u64::from(i >= OUT_BUFFERS));
        }
        assert_eq!(first(&held[2]), 5.0);
        // Earlier frames never change under their readers
        assert_eq!(first(&held[0]), 0.0);
        assert!(
            fade.apply(&frame(10.0), 1.0, &mut fallbacks).is_none(),
            "ended"
        );
    }

    #[test]
    fn test_a_frame_of_another_type_cuts() {
        let mut fade = started(1.0);
        let mut fallbacks = 0;
        let other = Frame::new(
            "t",
            0.0,
            MatrixPayload::of_type(
                &rasl_signal::BOOL,
                Array2::from_elem((2, 1), 1.0),
                Tags::default(),
            )
            .unwrap(),
        );
        assert!(fade.apply(&other, 0.0, &mut fallbacks).is_none());
        assert!(
            fade.apply(&frame(10.0), 0.1, &mut fallbacks).is_none(),
            "stays cut"
        );
    }

    #[test]
    fn test_a_frame_larger_than_the_buffers_does_not_start() {
        let node: Arc<str> = "sink".into();
        let big = Frame::new("t", 0.0, MatrixPayload::new(Array2::zeros((3, 1))));
        assert!(Fade::begin(
            &node,
            &node,
            1.0,
            FadeBuffers::new((2, 1)),
            Some(&big),
            Generation(1)
        )
        .is_err());
        let small = Frame::new("t", 0.0, MatrixPayload::new(Array2::zeros((1, 1))));
        let fade = Fade::begin(
            &node,
            &node,
            1.0,
            FadeBuffers::new((2, 1)),
            Some(&small),
            Generation(1),
        );
        assert!(fade.is_ok(), "a smaller frame fits the same memory");
    }
}
