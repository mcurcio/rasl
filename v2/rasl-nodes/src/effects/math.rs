//! Math: element-wise operations between two inputs, or an input and a constant. A port of
//! `nodes/effects/math.py`.

use std::collections::BTreeMap;

use ndarray::{Array2, Zip};
use rasl_color::payloads::{is_color, model_of_type};
use rasl_color::{as_model, clamp_to_model, difference, new_color, Model};
use rasl_graph::ports::spec::Keeps;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, InputCountError, InputPortSpec, InputSize, Node,
    NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, OutputSize, PortIo, PortSpecs,
    TickContext, UpdatePlan,
};
use rasl_signal::{MatrixPayload, Payload, PayloadType, MATRIX};
use serde::Deserialize;

use crate::support::{
    check, node_accessors, np_maximum, np_minimum, np_resize, parse, schema, Eased, NodeBase,
};

/// A Math operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Operation {
    /// `a * b`
    Multiply,
    /// `a + b`
    Add,
    /// `a - b`
    Subtract,
    /// `min(a, b)`
    Min,
    /// `max(a, b)`
    Max,
    /// `1 - (1 - a) * (1 - b)`
    Screen,
    /// `a + (b - a) * mix`, a hue the short way round
    Lerp,
}

fn multiply() -> Operation {
    Operation::Multiply
}
fn half() -> f64 {
    0.5
}
fn yes() -> bool {
    true
}

/// Settings of a Math node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MathConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Math operation to perform.
    #[serde(default = "multiply")]
    pub operation: Operation,
    /// Constant value for input a if not connected.
    #[serde(default)]
    pub constant_a: Option<f64>,
    /// Constant value for input b if not connected.
    #[serde(default)]
    pub constant_b: Option<f64>,
    /// Mix factor for lerp, 0..1.
    #[serde(default = "half")]
    pub mix: f64,
    /// Keep the result inside the output's range: a colour's model range (hue wrapped, OKLab a
    /// and b unlimited), else 0..1.
    #[serde(default = "yes")]
    pub clamp: bool,
}

crate::support::with_base!(MathConfig);

impl MathConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a `mix` outside 0..1.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::range("mix", c.mix, 0.0, 1.0)?;
        Ok(c)
    }
}

/// Combines inputs `a` and `b` element by element. A colour output carries the model of the
/// first operand a model's type feeds (the type the plan carries on `out`); a colour operand
/// of another model is converted to it on input, plain rows are numbers. `lerp` steps a hue
/// column the short way round. With `clamp`, the result is kept in the model's range, else
/// 0..1.
pub struct MathNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    config: MathConfig,
    /// `mix`, `constant_a` and `constant_b` as this pull uses them: each eases over a
    /// reload's transition ([`Eased`]); a constant that appears or goes away steps.
    mix: Eased,
    constant_a: Option<Eased>,
    constant_b: Option<Eased>,
}

/// A constant after a reload: eased from the one showing when both are set, else stepped.
fn retarget(current: &mut Option<Eased>, new: Option<f64>, seconds: f64) {
    match (current.as_mut(), new) {
        (Some(eased), Some(v)) => eased.retarget(v, seconds),
        (_, new) => *current = new.map(Eased::new),
    }
}

impl MathNode {
    /// A node with these settings.
    pub fn new(config: &MathConfig) -> Self {
        let mut out = OutputPortSpec::new(&MATRIX).same_as(&["a", "b"]);
        out.keeps = Some(Keeps::Family("color".into()));
        Self {
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new([
                ("a", InputPortSpec::new(&MATRIX)),
                ("b", InputPortSpec::new(&MATRIX)),
            ]),
            outputs: PortSpecs::new([("out", out)]),
            config: config.clone(),
            mix: Eased::new(config.mix),
            constant_a: config.constant_a.map(Eased::new),
            constant_b: config.constant_b.map(Eased::new),
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&MathConfig::parse(value)?)))
    }

    /// The configured operation on two arrays of one shape, float32 as numpy computes it.
    ///
    /// # Errors
    /// For `lerp` in a model, if the widths are not the model's.
    pub fn apply_operation(
        &self,
        a: &Array2<f32>,
        b: &Array2<f32>,
        model: Option<Model>,
    ) -> Result<Array2<f32>, rasl_color::ColorError> {
        let zip = |f: fn(f32, f32) -> f32| Zip::from(a).and(b).map_collect(|&x, &y| f(x, y));
        Ok(match self.config.operation {
            Operation::Multiply => zip(|x, y| x * y),
            Operation::Add => zip(|x, y| x + y),
            Operation::Subtract => zip(|x, y| x - y),
            Operation::Min => zip(np_minimum),
            Operation::Max => zip(np_maximum),
            Operation::Screen => zip(|x, y| 1.0 - (1.0 - x) * (1.0 - y)),
            Operation::Lerp => {
                let mix = self.mix.value() as f32;
                a + &(difference(b.view(), a.view(), model)? * mix)
            }
        })
    }
}

/// An operand's numbers: a colour read in the carried model (converted on input), plain rows
/// as they are.
fn numbers(
    payload: &Payload,
    model_type: Option<&'static PayloadType>,
) -> Result<Option<Array2<f32>>, rasl_color::ColorError> {
    let Some(matrix) = payload.as_matrix() else {
        return Ok(None);
    };
    match model_type {
        Some(ty) if is_color(matrix.payload_type()) => {
            Ok(Some(as_model(payload, ty)?.data().clone()))
        }
        _ => Ok(Some(matrix.data().clone())),
    }
}

/// Two inputs brought to one shape: equal shapes as they are, shapes numpy broadcasts
/// broadcast, else the smaller repeated (`np.resize`) to the larger's shape.
fn align(a: Array2<f32>, b: Array2<f32>) -> (Array2<f32>, Array2<f32>) {
    if a.dim() == b.dim() {
        return (a, b);
    }
    let fits = |x: usize, y: usize| x == y || x == 1 || y == 1;
    let ((ra, ca), (rb, cb)) = (a.dim(), b.dim());
    if fits(ra, rb) && fits(ca, cb) {
        let shape = (ra.max(rb), ca.max(cb));
        let a = a.broadcast(shape).expect("checked").to_owned();
        let b = b.broadcast(shape).expect("checked").to_owned();
        return (a, b);
    }
    let resize = |small: &Array2<f32>, shape: (usize, usize)| {
        let flat: Vec<f32> = small.iter().copied().collect();
        Array2::from_shape_vec(shape, np_resize(&flat, shape.0 * shape.1)).expect("sized")
    };
    if a.len() < b.len() {
        (resize(&a, b.dim()), b)
    } else {
        let shape = a.dim();
        (a, resize(&b, shape))
    }
}

#[async_trait::async_trait]
impl Node for MathNode {
    node_accessors!();

    /// Pure: Element-wise on this tick's inputs.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::Pure
    }

    fn apply_update(&mut self, update: Box<dyn std::any::Any + Send>) {
        self.apply_update_eased(update, 0.0);
    }

    fn apply_update_eased(&mut self, update: Box<dyn std::any::Any + Send>, seconds: f64) {
        let c = *update
            .downcast::<MathConfig>()
            .expect("update gives a MathConfig");
        self.mix.retarget(c.mix, seconds);
        retarget(&mut self.constant_a, c.constant_a, seconds);
        retarget(&mut self.constant_b, c.constant_b, seconds);
        self.config = c;
    }

    fn output_counts(
        &self,
        inputs: &BTreeMap<String, InputSize>,
    ) -> Result<BTreeMap<String, OutputSize>, InputCountError> {
        let a = inputs.get("a").copied().unwrap_or_default();
        let b = inputs.get("b").copied().unwrap_or_default();
        // The output is as wide as the wider input (one column broadcasts against several)
        let width = a.components.max(b.components);
        let count = match (a.count, b.count) {
            (Some(x), Some(y)) if x != y && x != 1 && y != 1 => {
                return Err(InputCountError {
                    port: "b".to_string(),
                    message: format!(
                    "Math inputs must have one element count, or one of them 1, got a={x}, b={y}"
                ),
                })
            }
            (Some(x), Some(y)) => Some(x.max(y)),
            (x, None) => x,
            (None, y) => y,
        };
        Ok(BTreeMap::from([(
            "out".to_string(),
            OutputSize {
                count,
                components: width,
            },
        )]))
    }

    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        self.mix.at(tick.t);
        let constant_a = self.constant_a.as_mut().map(|c| c.at(tick.t));
        let constant_b = self.constant_b.as_mut().map(|c| c.at(tick.t));
        let frame_a = io.read("a")?.cloned();
        let frame_b = io.read("b")?.cloned();
        let model_type = io.carries("out").filter(|ty| model_of_type(ty).is_some());
        let fail =
            |e: rasl_color::ColorError| NodeError::new(format!("Math {}: {e}", self.base.id()));
        let mut a = match &frame_a {
            Some(f) => numbers(f.payload(), model_type).map_err(fail)?,
            None => None,
        };
        let mut b = match &frame_b {
            Some(f) => numbers(f.payload(), model_type).map_err(fail)?,
            None => None,
        };
        // A constant stands in for an input that is not there, at the other's shape
        if let (None, Some(c), Some(other)) = (&a, constant_a, &b) {
            a = Some(Array2::from_elem(other.dim(), c as f32));
        }
        if let (None, Some(c), Some(other)) = (&b, constant_b, &a) {
            b = Some(Array2::from_elem(other.dim(), c as f32));
        }
        // With one input, it is used as both
        let (a, b) = match (a, b) {
            (None, None) => return Ok(()),
            (Some(a), None) => (a.clone(), a),
            (None, Some(b)) => (b.clone(), b),
            (Some(a), Some(b)) => (a, b),
        };
        let (a, b) = align(a, b);
        let model = model_type.and_then(model_of_type);
        let mut result = self.apply_operation(&a, &b, model).map_err(fail)?;
        if self.config.clamp {
            result = match model {
                Some(m) => clamp_to_model(result.view(), m).map_err(fail)?,
                None => result.mapv(|v| v.clamp(0.0, 1.0)),
            };
        }
        let frame = frame_a.or(frame_b).expect("one input is there");
        let payload = match model_type {
            Some(ty) => new_color(ty, result, None).map_err(fail)?,
            None => MatrixPayload::new(result),
        };
        io.write("out", frame.with_payload(payload))
    }
}

/// The reload check ([`NodeType::with_update`]): every change is taken in place.
fn update(_old: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
    // Math keeps no state but an eased setting's fade, and its output's count and width do
    // not depend on its settings
    Ok(UpdatePlan::InPlace(Box::new(MathConfig::parse(new)?)))
}

register_node!(NodeType::new(
    "MathNode",
    NodeKind::Transform,
    MathNode::build,
    schema::<MathConfig>
)
.with_update(update)
.with_aliases(&["Math"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use ndarray::array;
    use rasl_color::{HSL, OKLAB, RGB};
    use rasl_graph::testing::TestIo;
    use serde_json::json;

    fn math(settings: serde_json::Value) -> MathNode {
        MathNode::new(&MathConfig::parse(&with_id("m", settings)).unwrap())
    }

    fn close(got: &Array2<f32>, want: &Array2<f32>, atol: f32) {
        assert_eq!(got.dim(), want.dim(), "{got} vs {want}");
        for (g, w) in got.iter().zip(want) {
            assert!((g - w).abs() <= atol, "{got} vs {want}");
        }
    }

    fn pulled(
        node: &mut MathNode,
        a: Option<MatrixPayload>,
        b: Option<MatrixPayload>,
        carries: Option<&'static PayloadType>,
    ) -> Option<MatrixPayload> {
        let mut io = TestIo::for_node(node);
        if let Some(a) = a {
            io.set("a", frame(0.0, a));
        }
        if let Some(b) = b {
            io.set("b", frame(0.0, b));
        }
        if let Some(ty) = carries {
            io.set_carries("out", ty);
        }
        rasl_graph::testing::pull(&mut *node, &tick(0, 0.0, 0.0), &mut io).unwrap();
        io.last("out")
            .map(|f| f.payload().as_matrix().unwrap().clone())
    }

    fn run(
        a: Option<Array2<f32>>,
        b: Option<Array2<f32>>,
        settings: serde_json::Value,
    ) -> Option<Array2<f32>> {
        let mut node = math(settings);
        pulled(
            &mut node,
            a.map(MatrixPayload::new),
            b.map(MatrixPayload::new),
            None,
        )
        .map(|p| p.data().clone())
    }

    fn op(operation: &str, a: &[f32], b: &[f32], extra: serde_json::Value) -> Vec<f32> {
        let mut settings = json!({"operation": operation});
        settings
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let node = math(settings);
        let row = |v: &[f32]| Array2::from_shape_vec((1, v.len()), v.to_vec()).unwrap();
        node.apply_operation(&row(a), &row(b), None)
            .unwrap()
            .into_raw_vec_and_offset()
            .0
    }

    fn almost(got: &[f32], want: &[f32]) {
        for (g, w) in got.iter().zip(want) {
            assert!((g - w).abs() < 1.5e-6, "{got:?} vs {want:?}");
        }
    }

    // TestMathNode (tests/nodes/test_twinkle_nodes.py)

    /// Python's `tests/runtime/test_runtime.py::TestOutputsCarryThePlansTypes` test: before
    /// a plan binds a type to `out` (no carried type), Math writes a plain MatrixPayload.
    #[test]
    fn test_an_output_carries_its_produced_type_until_a_plan_is_bound() {
        let mut node = math(json!({"constant_b": 1.0}));
        let mut io = TestIo::for_node(&node);
        io.set(
            "a",
            frame(0.0, MatrixPayload::new(array![[0.5_f32, 0.25, 1.0]])),
        );
        rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.0), &mut io).unwrap();
        let out = io.last("out").unwrap();
        assert_eq!(out.payload().payload_type().class_name, "MatrixPayload");
    }
    #[test]
    fn test_multiply_operation() {
        almost(
            &op("multiply", &[0.5, 0.8, 1.0], &[0.5; 3], json!({})),
            &[0.25, 0.4, 0.5],
        );
    }

    #[test]
    fn test_add_operation() {
        almost(
            &op("add", &[0.3, 0.4, 0.5], &[0.2, 0.3, 0.4], json!({})),
            &[0.5, 0.7, 0.9],
        );
    }

    #[test]
    fn test_subtract_operation() {
        almost(
            &op("subtract", &[0.8, 0.6, 0.4], &[0.2, 0.3, 0.4], json!({})),
            &[0.6, 0.3, 0.0],
        );
    }

    #[test]
    fn test_min_operation() {
        almost(
            &op("min", &[0.3, 0.8, 0.5], &[0.5, 0.2, 0.5], json!({})),
            &[0.3, 0.2, 0.5],
        );
    }

    #[test]
    fn test_max_operation() {
        almost(
            &op("max", &[0.3, 0.8, 0.5], &[0.5, 0.2, 0.5], json!({})),
            &[0.5, 0.8, 0.5],
        );
    }

    #[test]
    fn test_screen_operation() {
        almost(
            &op("screen", &[0.5, 0.0, 1.0], &[0.5; 3], json!({})),
            &[0.75, 0.5, 1.0],
        );
    }

    #[test]
    fn test_lerp_operation() {
        almost(
            &op(
                "lerp",
                &[0.0, 0.2, 0.4],
                &[1.0, 0.8, 0.6],
                json!({"mix": 0.5}),
            ),
            &[0.5; 3],
        );
    }

    #[test]
    fn test_clamp_enabled() {
        let out = run(
            Some(array![[0.8, 0.9]]),
            Some(array![[0.5, 0.5]]),
            json!({"operation": "add"}),
        )
        .unwrap();
        assert!(out.iter().all(|&v| (0.0..=1.0).contains(&v)));
    }

    #[test]
    fn test_constant_b_fallback() {
        let out = run(
            Some(array![[0.8, 1.0, 0.6]]),
            None,
            json!({"operation": "multiply", "constant_b": 0.5}),
        );
        almost(out.unwrap().as_slice().unwrap(), &[0.4, 0.5, 0.3]);
    }

    // TestMathNodePull

    #[test]
    fn test_two_inputs_of_one_shape() {
        let out = run(
            Some(array![[0.2], [0.4]]),
            Some(array![[0.5], [0.5]]),
            json!({"operation": "multiply"}),
        );
        close(&out.unwrap(), &array![[0.1], [0.2]], 1e-6);
    }

    #[test]
    fn test_a_constant_stands_in_for_a_missing_input() {
        let out = run(
            Some(array![[0.2, 0.4], [0.6, 0.8]]),
            None,
            json!({"operation": "multiply", "constant_b": 0.5}),
        );
        close(&out.unwrap(), &array![[0.1, 0.2], [0.3, 0.4]], 1e-6);
    }

    #[test]
    fn test_one_column_is_applied_to_every_column() {
        let out = run(
            Some(array![[0.2, 0.4, 0.6], [1.0, 1.0, 1.0]]),
            Some(array![[0.5], [0.1]]),
            json!({"operation": "multiply"}),
        );
        close(
            &out.unwrap(),
            &array![[0.1, 0.2, 0.3], [0.1, 0.1, 0.1]],
            1e-6,
        );
    }

    #[test]
    fn test_one_value_scales_every_row_and_column() {
        // A light string (N x 3) times a 1 x 1 level
        let mut rng = rasl_signal::rng::Generator::new(0);
        let lights = Array2::from_shape_vec((530, 3), rng.random_f32_n(530 * 3)).unwrap();
        let out = run(
            Some(lights.clone()),
            Some(array![[0.25]]),
            json!({"operation": "multiply"}),
        );
        close(&out.unwrap(), &(lights * 0.25), 1e-6);
        let size = |count, components| InputSize {
            count: Some(count),
            components: Some(components),
        };
        let sizes = math(json!({}))
            .output_counts(&BTreeMap::from([
                ("a".to_string(), size(530, 3)),
                ("b".to_string(), size(1, 1)),
            ]))
            .unwrap();
        assert_eq!(
            sizes["out"],
            OutputSize {
                count: Some(530),
                components: Some(3)
            }
        );
    }

    /// tests/graph/test_counts.py: a 6-row `a` against a one-element `b` gives 6 rows.
    #[test]
    fn test_math_takes_equal_counts_or_one_element_against_many() {
        let size = |count| InputSize {
            count: Some(count),
            components: Some(1),
        };
        let sizes = math(json!({"operation": "multiply"}))
            .output_counts(&BTreeMap::from([
                ("a".to_string(), size(6)),
                ("b".to_string(), size(1)),
            ]))
            .unwrap();
        assert_eq!(sizes["out"].count, Some(6));
    }

    #[test]
    fn test_a_shorter_input_repeats_to_fill_the_longer() {
        let out = run(
            Some(array![[0.1], [0.2], [0.3], [0.4]]),
            Some(array![[1.0], [0.5]]),
            json!({"operation": "multiply"}),
        );
        close(&out.unwrap(), &array![[0.1], [0.1], [0.3], [0.2]], 1e-6);
    }

    #[test]
    fn test_the_result_is_clamped_unless_told_otherwise() {
        let add = |clamp: bool| {
            run(
                Some(array![[0.8]]),
                Some(array![[0.7]]),
                json!({"operation": "add", "clamp": clamp}),
            )
            .unwrap()[[0, 0]]
        };
        assert!((add(true) - 1.0).abs() < 1e-6);
        assert!((add(false) - 1.5).abs() < 1e-6);
    }

    #[test]
    fn test_no_input_writes_nothing() {
        assert!(run(None, None, json!({"operation": "add", "constant_b": 0.5})).is_none());
    }

    #[test]
    fn test_a_reload_takes_every_setting_in_place() {
        let mut node = math(json!({"operation": "multiply", "constant_b": 1.0, "clamp": false}));
        let first = with_id(
            "m",
            json!({"operation": "multiply", "constant_b": 1.0, "clamp": false}),
        );
        let second = with_id(
            "m",
            json!({"operation": "lerp", "constant_b": 2.0, "mix": 0.25, "clamp": true, "metadata": {"k": "v"}}),
        );
        let outcome = reload(
            "MathNode",
            &mut node,
            &first,
            &with_id(
                "m",
                json!({"operation": "lerp", "constant_b": 2.0, "mix": 0.25, "clamp": true, "metadata": {"k": "v"}}),
            ),
        );
        assert!(matches!(outcome, Reloaded::Applied));
        let out = pulled(
            &mut node,
            Some(MatrixPayload::new(array![[0.4], [0.8]])),
            None,
            None,
        )
        .unwrap();
        assert_eq!(node.metadata().len(), 1);
        close(out.data(), &array![[0.8], [1.0]], 1e-6); // 0.4 + 1.6 x 0.25; clamped
        reload(
            "MathNode",
            &mut node,
            &second,
            &with_id(
                "m",
                json!({"operation": "subtract", "constant_a": 0.9, "clamp": false}),
            ),
        );
        let out = pulled(
            &mut node,
            None,
            Some(MatrixPayload::new(array![[0.4]])),
            None,
        )
        .unwrap();
        close(out.data(), &array![[0.5]], 1e-6);
    }

    // TestMathKeepsColours, at the node: the plan's carried type stands in for the graph

    fn color(ty: &'static PayloadType, data: Array2<f32>) -> MatrixPayload {
        new_color(ty, data, None).unwrap()
    }

    #[test]
    fn test_oklab_times_a_plain_number_stays_oklab_and_keeps_negative_a_and_b() {
        let lab = array![[0.5, -0.1, 0.2], [0.7, 0.1, -0.05]];
        let mut node = math(json!({"operation": "multiply"}));
        let out = pulled(
            &mut node,
            Some(color(&OKLAB, lab.clone())),
            Some(MatrixPayload::new(array![[1.0]])),
            Some(&OKLAB),
        )
        .unwrap();
        assert!(std::ptr::eq(out.payload_type(), &OKLAB));
        close(out.data(), &lab, 1e-6);
    }

    #[test]
    fn test_a_constant_a_with_an_hsl_b_is_hsl() {
        let mut node = math(json!({"operation": "multiply", "constant_a": 0.5}));
        let out = pulled(
            &mut node,
            None,
            Some(color(&HSL, array![[0.2, 0.5, 0.4]])),
            Some(&HSL),
        )
        .unwrap();
        assert!(std::ptr::eq(out.payload_type(), &HSL));
        close(out.data(), &array![[0.1, 0.25, 0.2]], 1e-6);
    }

    #[test]
    fn test_an_hsl_hue_added_past_1_wraps_with_clamp_and_does_not_without() {
        let add = |clamp: bool| {
            let mut node = math(json!({"operation": "add", "clamp": clamp}));
            pulled(
                &mut node,
                Some(color(&HSL, array![[0.9, 0.5, 0.5]])),
                Some(MatrixPayload::new(array![[0.3, 0.0, 0.0]])),
                Some(&HSL),
            )
            .unwrap()
        };
        close(add(true).data(), &array![[0.2, 0.5, 0.5]], 1e-6);
        close(add(false).data(), &array![[1.2, 0.5, 0.5]], 1e-6);
    }

    #[test]
    fn test_lerp_of_hues_0_95_and_0_05_goes_the_short_way_round() {
        let mut node = math(json!({"operation": "lerp", "mix": 0.5}));
        let out = pulled(
            &mut node,
            Some(color(&HSL, array![[0.95, 0.5, 0.5]])),
            Some(color(&HSL, array![[0.05, 0.5, 0.5]])),
            Some(&HSL),
        )
        .unwrap();
        let hue = out.data()[[0, 0]];
        assert!(hue.min(1.0 - hue) < 1e-5); // 0.0 (the short way), not 0.5
        close(
            &out.data().slice(ndarray::s![.., 1..]).to_owned(),
            &array![[0.5, 0.5]],
            1e-6,
        );
    }

    #[test]
    fn test_an_srgb_b_is_converted_to_the_oklab_a_on_input() {
        let lab = color(&OKLAB, array![[0.6, 0.05, 0.02], [0.7, -0.03, 0.05]]); // inside sRGB
        let srgb = as_model(&Payload::Matrix(lab.clone()), &RGB).unwrap();
        let mut node = math(json!({"operation": "subtract"}));
        let out = pulled(&mut node, Some(lab), Some(srgb), Some(&OKLAB)).unwrap();
        assert!(std::ptr::eq(out.payload_type(), &OKLAB));
        close(out.data(), &Array2::zeros((2, 3)), 2e-4);
    }

    #[test]
    fn test_plain_inputs_stay_a_plain_matrix_clipped_to_0_1() {
        let mut node = math(json!({"operation": "add"}));
        let out = pulled(
            &mut node,
            Some(MatrixPayload::new(array![[0.8, 0.9]])),
            Some(MatrixPayload::new(array![[0.5]])),
            Some(&MATRIX),
        )
        .unwrap();
        assert!(std::ptr::eq(out.payload_type(), &MATRIX));
        close(out.data(), &array![[1.0, 1.0]], 1e-6);
    }
}
