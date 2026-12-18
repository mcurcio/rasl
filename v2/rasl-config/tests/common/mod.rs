//! What rasl-config's tests share: loading config texts, and a few node types registered for
//! tests only.
//!
//! The test node types have names no real node type uses (`TestWave`, `TestSink`, ...), so
//! they never clash with the node crates' registrations.

#![allow(dead_code)]

use std::any::Any;
use std::collections::BTreeMap;

use rasl_config::load::load_texts;
use rasl_config::{parse_document, ConfigError, ConfigValue, LoadError, Rendered};
use rasl_graph::{
    parse_node_config, register_node, CountSpec, InputCountError, InputPortSpec, InputSize, Node,
    NodeBase, NodeConfigError, NodeKind, NodeType, OutputPortSpec, OutputSize, PortSpecs, Wiring,
};
use rasl_signal::{BOOL, COUNTER, FRAME_PAYLOAD, MATRIX};
use serde_json::json;

/// Config text as Python's `parse_document` reads it (named `config`).
pub fn doc(text: &str) -> Result<Rendered, ConfigError> {
    parse_document(text)
}

/// [`doc`], for a text that loads.
pub fn tree(text: &str) -> Rendered {
    doc(text).unwrap_or_else(|e| panic!("{e}"))
}

/// Several files in memory, loaded from `root`.
pub fn files(files: &[(&str, &str)], root: &str) -> Result<Rendered, ConfigError> {
    match load_texts(files, root) {
        Ok(tree) => Ok(tree),
        Err(LoadError::Config(error)) => Err(error),
        Err(other) => panic!("{other}"),
    }
}

/// The diagnostics of `error` as (code, line, message).
pub fn diagnostics(error: &ConfigError) -> Vec<(String, usize, String)> {
    error
        .diagnostics
        .iter()
        .map(|d| {
            (
                d.code.clone(),
                d.place.span().map_or(0, |s| s.start.line + 1),
                d.message.clone(),
            )
        })
        .collect()
}

/// The codes of `error`'s diagnostics.
pub fn codes(error: &ConfigError) -> Vec<String> {
    error.diagnostics.iter().map(|d| d.code.clone()).collect()
}

/// A node for tests: its ports and settings come from its type, it computes nothing. Every
/// output has 8 elements.
pub struct TestNode {
    base: NodeBase,
    pub config: ConfigValue,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    /// The rate it is pulled at, from its `hz` setting (as a plugin's might be).
    rate: Option<f64>,
    /// Two inputs whose row counts must match (as Python's `Math` lerp does).
    same_rows: Option<(&'static str, &'static str)>,
}

impl Node for TestNode {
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
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn pull_rate(&self, _wiring: &Wiring) -> Option<f64> {
        self.rate
    }
    fn output_counts(
        &self,
        inputs: &BTreeMap<String, InputSize>,
    ) -> Result<BTreeMap<String, OutputSize>, InputCountError> {
        if let Some((a, b)) = self.same_rows {
            let count = |p: &str| inputs.get(p).and_then(|s| s.count);
            if let (Some(x), Some(y)) = (count(a), count(b)) {
                if x != y {
                    return Err(InputCountError {
                        port: b.to_string(),
                        message: format!("'{a}' has {x} rows but '{b}' has {y}"),
                    });
                }
            }
        }
        Ok(BTreeMap::new())
    }
}

impl TestNode {
    /// The node with this id in `plan`, as a test node.
    pub fn in_plan<'p>(plan: &'p rasl_graph::ExecutionPlan, id: &str) -> &'p TestNode {
        plan.nodes()
            .get(id)
            .unwrap_or_else(|| panic!("no node {id}"))
            .as_any()
            .downcast_ref::<TestNode>()
            .expect("a test node")
    }
}

/// The base settings of a test node's config (its own settings are kept as given).
fn base_of(config: &ConfigValue) -> Result<NodeBase, NodeConfigError> {
    let (base, _own) = parse_node_config::<serde_json::Map<String, ConfigValue>>(config)?;
    Ok(NodeBase::new(&base))
}

fn number_field(config: &ConfigValue, name: &str) -> Result<(), NodeConfigError> {
    match config.get(name) {
        None => Ok(()),
        Some(v) if v.is_number() => Ok(()),
        Some(v) => Err(NodeConfigError::field(
            name,
            format!("Input should be a valid number, unable to parse string as a number ({v})"),
        )),
    }
}

fn node(
    config: &ConfigValue,
    inputs: &[&'static str],
    outputs: &[&'static str],
) -> Result<Box<dyn Node>, NodeConfigError> {
    if config.get("id").and_then(ConfigValue::as_str).is_none() {
        return Err(NodeConfigError::field("id", "Field required"));
    }
    Ok(Box::new(TestNode {
        base: base_of(config)?,
        config: config.clone(),
        rate: None,
        same_rows: None,
        inputs: PortSpecs::new(inputs.iter().map(|n| (*n, InputPortSpec::new(&MATRIX)))),
        // Every output has a fixed count of 8 elements, so connections size without inputs.
        outputs: PortSpecs::new(
            outputs
                .iter()
                .map(|n| (*n, OutputPortSpec::new(&MATRIX).count(CountSpec::Fixed(8)))),
        ),
    }))
}

fn base_properties() -> serde_json::Map<String, ConfigValue> {
    json!({
        "id": {"type": "string"},
        "metadata": {"type": "object", "additionalProperties": {"type": "string"}},
        "max_consecutive_errors": {"type": ["integer", "null"]},
    })
    .as_object()
    .cloned()
    .expect("an object")
}

fn schema(properties: ConfigValue, required: &[&str]) -> ConfigValue {
    let mut all = base_properties();
    all.extend(properties.as_object().cloned().unwrap_or_default());
    let mut required: Vec<&str> = required.to_vec();
    required.insert(0, "id");
    json!({"type": "object", "properties": all, "required": required})
}

/// `TestWave`: a source with one output `output` and an optional `fps`.
fn wave(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    number_field(config, "fps")?;
    node(config, &[], &["output"])
}
fn wave_schema() -> ConfigValue {
    schema(
        json!({"fps": {"type": "number"}, "shape": {"type": "string"}}),
        &[],
    )
}
register_node!(NodeType::new(
    "TestWave",
    NodeKind::Source,
    wave,
    wave_schema
));

/// `TestSmooth` (alias `TestSmoothing`): input `input`, output `output`, optional `alpha`.
fn smooth(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    number_field(config, "alpha")?;
    node(config, &["input"], &["output"])
}
fn smooth_schema() -> ConfigValue {
    schema(json!({"alpha": {"type": "number"}}), &[])
}
register_node!(
    NodeType::new("TestSmooth", NodeKind::Transform, smooth, smooth_schema)
        .with_aliases(&["TestSmoothing"])
);

/// `TestSink`: one input `input`, no outputs.
fn sink(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    node(config, &["input"], &[])
}
fn sink_schema() -> ConfigValue {
    schema(json!({}), &[])
}
register_node!(NodeType::new("TestSink", NodeKind::Sink, sink, sink_schema));

/// `TestNeeds`: a transform that requires `level` (a number), as Python's `Threshold` does,
/// with optional `measure` and `below_for`, and takes `universe` blocks.
fn needs(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    if config.get("level").is_none() {
        return Err(NodeConfigError::field("level", "Field required"));
    }
    number_field(config, "level")?;
    node(config, &["input"], &["output"])
}
fn needs_schema() -> ConfigValue {
    schema(
        json!({
            "level": {"type": "number"},
            "universe": {"type": "array", "items": {"$ref": "#/definitions/Universe"}},
            "ports": {"type": "array", "items": {"type": "string"}},
            "measure": {"type": "string", "default": "mean"},
            "below_for": {"type": "string"},
        }),
        &["level"],
    )
}
register_node!(NodeType::new(
    "TestNeeds",
    NodeKind::Transform,
    needs,
    needs_schema
));

/// `TestModel`: requires `model`, which it takes as the one value after its id (as Python's
/// Color node does).
fn model(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    node(config, &[], &["output"])
}
fn model_schema() -> ConfigValue {
    schema(json!({"model": {"type": "string"}}), &["model"])
}
fn model_positional(
    words: &[String],
    _written: &[String],
) -> Result<serde_json::Map<String, ConfigValue>, String> {
    match words {
        [] => Ok(serde_json::Map::new()),
        [model] => Ok(BTreeMap::from([("model".to_string(), json!(model))])
            .into_iter()
            .collect()),
        _ => Err(format!(
            "a TestModel node takes one value after its name, the color model (got {})",
            words.len()
        )),
    }
}
register_node!(
    NodeType::new("TestModel", NodeKind::Source, model, model_schema)
        .with_positional(model_positional)
);

/// `TestSat`: a source with an optional `min_saturation` (as Python's HueHistogram and Accent).
fn sat(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    number_field(config, "min_saturation")?;
    node(config, &["input"], &["output"])
}
fn sat_schema() -> ConfigValue {
    schema(json!({"min_saturation": {"type": "number"}}), &[])
}
register_node!(NodeType::new(
    "TestSat",
    NodeKind::Transform,
    sat,
    sat_schema
));

/// A test node with the ports given, boxed.
fn node_with(
    config: &ConfigValue,
    inputs: Vec<(&'static str, InputPortSpec)>,
    outputs: Vec<(&'static str, OutputPortSpec)>,
) -> Result<Box<dyn Node>, NodeConfigError> {
    Ok(Box::new(test_node(config, inputs, outputs)?))
}

/// A test node with the ports given.
fn test_node(
    config: &ConfigValue,
    inputs: Vec<(&'static str, InputPortSpec)>,
    outputs: Vec<(&'static str, OutputPortSpec)>,
) -> Result<TestNode, NodeConfigError> {
    if config.get("id").and_then(ConfigValue::as_str).is_none() {
        return Err(NodeConfigError::field("id", "Field required"));
    }
    Ok(TestNode {
        base: base_of(config)?,
        config: config.clone(),
        inputs: PortSpecs::new(inputs),
        outputs: PortSpecs::new(outputs),
        rate: None,
        same_rows: None,
    })
}

/// `TestChannels`: a source whose one output `out` has `output_channels` elements (default 1),
/// as Python's `SineSource`, `Waveform` and `cron` sources do.
fn channels(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    number_field(config, "fps")?;
    let count = match config.get("output_channels") {
        None => 1,
        Some(v) => v.as_u64().ok_or_else(|| {
            NodeConfigError::field("output_channels", "Input should be a valid integer")
        })? as usize,
    };
    if count > 4096 {
        return Err(NodeConfigError::field(
            "output_channels",
            "Input should be less than or equal to 4096",
        ));
    }
    node_with(
        config,
        vec![],
        vec![(
            "out",
            OutputPortSpec::new(&MATRIX).count(CountSpec::Fixed(count)),
        )],
    )
}
fn channels_schema() -> ConfigValue {
    schema(
        json!({"output_channels": {"type": "integer"}, "fps": {"type": "number"}}),
        &[],
    )
}
register_node!(NodeType::new(
    "TestChannels",
    NodeKind::Source,
    channels,
    channels_schema
));

/// `TestFollow`: output `output` has as many elements as input `input`, optional `alpha`
/// (as Python's `Smooth`).
fn follow(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    number_field(config, "alpha")?;
    node_with(
        config,
        vec![("input", InputPortSpec::new(&MATRIX))],
        vec![("output", OutputPortSpec::new(&MATRIX).count_of("input"))],
    )
}
fn follow_schema() -> ConfigValue {
    schema(json!({"alpha": {"type": "number"}}), &[])
}
register_node!(NodeType::new(
    "TestFollow",
    NodeKind::Transform,
    follow,
    follow_schema
));

/// `TestTwoIn`: two inputs, `input` and `amount`, so no default input port.
fn two_in(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    node_with(
        config,
        vec![
            ("input", InputPortSpec::new(&MATRIX)),
            ("amount", InputPortSpec::new(&MATRIX)),
        ],
        vec![("output", OutputPortSpec::new(&MATRIX).count_of("input"))],
    )
}
register_node!(NodeType::new(
    "TestTwoIn",
    NodeKind::Transform,
    two_in,
    follow_schema
));

/// `TestDmx`: a sink with one matrix input `dmx` (as Python's `ConsoleSink`).
fn dmx(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    number_field(config, "fps")?;
    node_with(config, vec![("dmx", InputPortSpec::new(&MATRIX))], vec![])
}
fn dmx_schema() -> ConfigValue {
    schema(json!({"fps": {"type": "number"}}), &[])
}
register_node!(NodeType::new("TestDmx", NodeKind::Sink, dmx, dmx_schema));

/// `TestCounterSource`: one `RollingCounter` output `out` (Python's test node of that name).
fn counter(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    node_with(config, vec![], vec![("out", OutputPortSpec::new(&COUNTER))])
}
register_node!(NodeType::new(
    "TestCounterSource",
    NodeKind::Source,
    counter,
    follow_schema
));

/// `TestMatrixOrCounterSink`: `dmx` takes any frame payload, a matrix or a counter.
fn matrix_or_counter(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    node_with(
        config,
        vec![("dmx", InputPortSpec::new(&FRAME_PAYLOAD))],
        vec![],
    )
}
register_node!(NodeType::new(
    "TestMatrixOrCounterSink",
    NodeKind::Sink,
    matrix_or_counter,
    follow_schema
));

/// `TestRate`: a sink pulled at its `hz` setting (default 1), which nothing stops from being 0.
fn rate(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    number_field(config, "hz")?;
    let hz = config
        .get("hz")
        .and_then(ConfigValue::as_f64)
        .unwrap_or(1.0);
    let mut built = test_node(config, vec![("input", InputPortSpec::new(&MATRIX))], vec![])?;
    built.rate = Some(hz);
    Ok(Box::new(built))
}
fn rate_schema() -> ConfigValue {
    schema(json!({"hz": {"type": "number", "default": 1.0}}), &[])
}
register_node!(NodeType::new("TestRate", NodeKind::Sink, rate, rate_schema));

/// `TestBlend`: inputs `a` and `b` of equal rows, output `out` as wide as `a`, setting `mix`
/// (as Python's `Math` with `operation lerp`).
fn blend(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    number_field(config, "mix")?;
    let mut built = test_node(
        config,
        vec![
            ("a", InputPortSpec::new(&MATRIX)),
            ("b", InputPortSpec::new(&MATRIX)),
        ],
        vec![("out", OutputPortSpec::new(&MATRIX).count_of("a"))],
    )?;
    built.same_rows = Some(("a", "b"));
    Ok(Box::new(built))
}
fn blend_schema() -> ConfigValue {
    schema(json!({"mix": {"type": "number"}}), &[])
}
register_node!(NodeType::new(
    "TestBlend",
    NodeKind::Transform,
    blend,
    blend_schema
));

fn usize_field(config: &ConfigValue, name: &str, default: usize) -> Result<usize, NodeConfigError> {
    match config.get(name) {
        None => Ok(default),
        Some(v) => v
            .as_u64()
            .map(|n| n as usize)
            .ok_or_else(|| NodeConfigError::field(name, "Input should be a valid integer")),
    }
}

/// `TestMatrix`: a source whose output `out` has `rows` rows of `columns` values (as a
/// `literal` matrix does).
fn matrix(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    let rows = usize_field(config, "rows", 1)?;
    let columns = usize_field(config, "columns", 1)?;
    node_with(
        config,
        vec![],
        vec![(
            "out",
            OutputPortSpec::new(&MATRIX)
                .count(CountSpec::Fixed(rows))
                .components(columns),
        )],
    )
}
fn matrix_schema() -> ConfigValue {
    schema(
        json!({"rows": {"type": "integer"}, "columns": {"type": "integer"}}),
        &[],
    )
}
register_node!(NodeType::new(
    "TestMatrix",
    NodeKind::Source,
    matrix,
    matrix_schema
));

/// `TestSlotSum`: inputs `table` and `slots`, `slots` taking rows of 3 values (as Python's
/// `SlotSum`); output `out` as long as `table`.
fn slot_sum(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    node_with(
        config,
        vec![
            ("table", InputPortSpec::new(&MATRIX)),
            ("slots", InputPortSpec::new(&MATRIX).components(3)),
        ],
        vec![("out", OutputPortSpec::new(&MATRIX).count_of("table"))],
    )
}
register_node!(NodeType::new(
    "TestSlotSum",
    NodeKind::Transform,
    slot_sum,
    follow_schema
));

/// `TestUniverse`: outputs `dmx`, `count` and `terminated`, `dmx` the default (as Python's
/// `SacnUniverse`).
fn universe(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    let channels = usize_field(config, "channels", 3)?;
    let mut built = test_node(config, vec![], vec![])?;
    built.outputs = PortSpecs::new(vec![
        (
            "dmx",
            OutputPortSpec::new(&MATRIX).count(CountSpec::Fixed(channels)),
        ),
        ("count", OutputPortSpec::new(&COUNTER)),
        (
            "terminated",
            OutputPortSpec::new(&BOOL).count(CountSpec::Fixed(1)),
        ),
    ])
    .with_default("dmx");
    Ok(Box::new(built))
}
fn universe_schema() -> ConfigValue {
    schema(
        json!({"universe": {"type": "integer"}, "channels": {"type": "integer"}}),
        &["universe"],
    )
}
register_node!(NodeType::new(
    "TestUniverse",
    NodeKind::Source,
    universe,
    universe_schema
));

/// `TestFade`: inputs `input0`, `input1` (matrices) and `selector` (a bool), output `out`
/// (as Python's `Crossfade`).
fn fade(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    node_with(
        config,
        vec![
            ("input0", InputPortSpec::new(&MATRIX)),
            ("input1", InputPortSpec::new(&MATRIX)),
            ("selector", InputPortSpec::new(&BOOL)),
        ],
        vec![("out", OutputPortSpec::new(&MATRIX).same_as(&["input0"]))],
    )
}
register_node!(NodeType::new(
    "TestFade",
    NodeKind::Transform,
    fade,
    follow_schema
));

/// `TestPass`: output `output` passes on input `input`'s payload (`same_as`, as Python's
/// `Smooth` declares it).
fn pass(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    node_with(
        config,
        vec![("input", InputPortSpec::new(&MATRIX))],
        vec![("output", OutputPortSpec::new(&MATRIX).same_as(&["input"]))],
    )
}
register_node!(NodeType::new(
    "TestPass",
    NodeKind::Transform,
    pass,
    follow_schema
));

/// A folder of config files for one test, removed when dropped.
pub struct Dir(pub std::path::PathBuf);

impl Dir {
    /// A new empty folder named after `name`, the process and a counter.
    pub fn new(name: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("rasl-config-{name}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(std::fs::canonicalize(&dir).unwrap())
    }

    /// Write `text` to the file `name` in the folder; its path.
    pub fn write(&self, name: &str, text: &str) -> std::path::PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    /// The text of the file `name` in the folder.
    pub fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.join(name)).unwrap()
    }

    /// The path of the file `name` in the folder, as a string.
    pub fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
