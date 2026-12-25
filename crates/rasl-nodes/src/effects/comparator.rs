//! Comparator: how far a matrix is from a reference, and whether the two match. Rust only.

use std::collections::BTreeMap;

use rasl_color::payloads::model_of;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, InputCountError, InputPortSpec,
    InputSize, Node, NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, OutputSize,
    PortIo, PortSpecs, TickContext, UpdatePlan,
};
use rasl_signal::{largest_difference, BOOL, MATRIX};
use serde::Deserialize;

use crate::support::{
    blank_header, check, matrix_of, node_accessors, parse, schema, stamp, NodeBase,
};

/// Settings of a Comparator node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ComparatorConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// The largest difference any one value may have for the input to match; 0 or more.
    #[serde(default)]
    pub tolerance: f64,
}

crate::support::with_base!(ComparatorConfig);

impl ComparatorConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a `tolerance` below 0 or not finite.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::finite("tolerance", c.tolerance)?;
        check::ge("tolerance", c.tolerance, 0.0)?;
        Ok(c)
    }
}

/// Compares `input` with `reference`, a matrix of the same shape, value by value: `difference`
/// is the largest absolute difference ([`largest_difference`]), `matches` whether it is at most
/// `tolerance`. No state, and no color conversion: the numbers are compared as they are, and
/// two colors of different models are refused.
///
/// `matches` is the answer for this tick; `difference` is for a node with a rule of its own,
/// such as a `Threshold` that holds its answer for a time (its `level` is then the tolerance).
///
/// Both outputs carry `input`'s timestamp, not the newer of the two inputs': a reference is
/// often a literal, stamped anew at every tick, and a reader that watches for new frames (a
/// `Threshold`) must see `input` stop. Allocates nothing.
pub struct ComparatorNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    tolerance: f64,
    /// The headers of the two frames each pull commits, kept so a pull allocates nothing.
    matches: rasl_graph::FrameHeader,
    difference: rasl_graph::FrameHeader,
}

impl ComparatorNode {
    /// A node with these settings.
    pub fn new(config: &ComparatorConfig) -> Self {
        let base = NodeBase::new(&config.base);
        Self {
            matches: blank_header(&base, &BOOL),
            difference: blank_header(&base, &MATRIX),
            base,
            inputs: PortSpecs::new([
                (
                    "input",
                    InputPortSpec::new(&MATRIX).describe("R x C: the matrix to compare"),
                ),
                (
                    "reference",
                    InputPortSpec::new(&MATRIX)
                        .describe("R x C, as input: what it is compared with"),
                ),
            ]),
            outputs: PortSpecs::new([
                (
                    "matches",
                    OutputPortSpec::new(&BOOL)
                        .count(CountSpec::Fixed(1))
                        .components(1)
                        .describe("1 x 1: whether every value is within tolerance"),
                ),
                (
                    "difference",
                    OutputPortSpec::new(&MATRIX)
                        .count(CountSpec::Fixed(1))
                        .components(1)
                        .describe("1 x 1, >= 0: the largest difference of any one value"),
                ),
            ]),
            tolerance: config.tolerance,
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&ComparatorConfig::parse(value)?)))
    }
}

#[async_trait::async_trait]
impl Node for ComparatorNode {
    node_accessors!();

    /// Pure: compares this tick's inputs.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::Pure
    }

    fn apply_update(&mut self, update: Box<dyn std::any::Any + Send>) {
        let c = update
            .downcast::<ComparatorConfig>()
            .expect("update gives a ComparatorConfig");
        self.tolerance = c.tolerance;
    }

    /// Refuses a reference whose known rows or columns are not the input's; the outputs' own
    /// sizes are fixed by their specs.
    fn output_counts(
        &self,
        inputs: &BTreeMap<String, InputSize>,
    ) -> Result<BTreeMap<String, OutputSize>, InputCountError> {
        let input = inputs.get("input").copied().unwrap_or_default();
        let reference = inputs.get("reference").copied().unwrap_or_default();
        for (what, want, got) in [
            ("rows", input.count, reference.count),
            ("columns", input.components, reference.components),
        ] {
            if let (Some(want), Some(got)) = (want, got) {
                if want != got {
                    return Err(InputCountError {
                        port: "reference".to_string(),
                        message: format!(
                            "Comparator {}: reference must have the input's shape, got {got} \
                             {what} for the input's {want}",
                            self.base.id()
                        ),
                    });
                }
            }
        }
        Ok(BTreeMap::new())
    }

    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let (Some(input), Some(reference)) =
            (io.read("input")?.cloned(), io.read("reference")?.cloned())
        else {
            return Ok(());
        };
        let a = matrix_of(&input, self.base.id())?;
        let b = matrix_of(&reference, self.base.id())?;
        if let (Some(x), Some(y)) = (model_of(a), model_of(b)) {
            if x != y {
                return Err(NodeError::new(format!(
                    "Comparator {}: input is {x:?} and reference is {y:?}; convert one with a \
                     Color node",
                    self.base.id()
                )));
            }
        }
        let (a, b) = (a.data(), b.data());
        let Some(apart) = largest_difference(a.view(), b.view()) else {
            return Err(NodeError::new(format!(
                "Comparator {}: reference must have the input's shape, got {:?} for {:?}",
                self.base.id(),
                b.dim(),
                a.dim()
            )));
        };
        // In the values' own float32, so that a difference of 0.05 is within a tolerance of 0.05
        #[allow(clippy::cast_possible_truncation)]
        let matches = apart <= self.tolerance as f32;
        stamp(&mut self.matches, &self.base, input.timestamp());
        stamp(&mut self.difference, &self.base, input.timestamp());
        io.acquire_with("matches", 1, Some(1))?
            .buf
            .fill(f32::from(u8::from(matches)));
        io.commit("matches", &self.matches)?;
        io.acquire_with("difference", 1, Some(1))?.buf.fill(apart);
        io.commit("difference", &self.difference)
    }
}

/// The reload check ([`NodeType::with_update`]): `tolerance` is taken in place.
fn update(_old: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
    Ok(UpdatePlan::InPlace(Box::new(ComparatorConfig::parse(new)?)))
}

register_node!(NodeType::new(
    "ComparatorNode",
    NodeKind::Transform,
    ComparatorNode::build,
    schema::<ComparatorConfig>
)
.with_update(update)
.with_aliases(&["Comparator"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::threshold::{ThresholdConfig, ThresholdNode};
    use crate::support::testing::*;
    use rasl_graph::testing::{alloc::allocations, TestIo};
    use rasl_signal::MatrixPayload;
    use serde_json::json;

    fn node(settings: serde_json::Value) -> ComparatorNode {
        ComparatorNode::new(&ComparatorConfig::parse(&with_id("c", settings)).unwrap())
    }

    /// `(matches, difference)` for one pull.
    fn compare(
        node: &mut ComparatorNode,
        input: MatrixPayload,
        reference: MatrixPayload,
    ) -> (bool, f32) {
        let mut io = TestIo::for_node(node);
        io.set("input", frame(1.0, input));
        io.set("reference", frame(1.0, reference));
        rasl_graph::testing::pull(node, &tick(0, 0.0, 0.0), &mut io).unwrap();
        let matches = io.last("matches").unwrap();
        assert_eq!(matches.payload().payload_type(), &BOOL);
        assert_eq!(data(matches).dim(), (1, 1));
        let difference = io.last("difference").unwrap();
        assert_eq!(data(difference).dim(), (1, 1));
        (data(matches)[[0, 0]] == 1.0, data(difference)[[0, 0]])
    }

    #[test]
    fn it_matches_while_every_value_is_within_tolerance() {
        let reference = || m(&[&[0.5, 0.25], &[1.0, 0.0]]);
        let mut c = node(json!({"tolerance": 0.25}));
        // At the tolerance itself, above and below the reference
        assert_eq!(
            compare(&mut c, m(&[&[0.75, 0.0], &[1.0, 0.0]]), reference()),
            (true, 0.25)
        );
        // One value too far is enough
        assert_eq!(
            compare(&mut c, m(&[&[0.5, 0.25], &[1.0, 0.5]]), reference()),
            (false, 0.5)
        );
        assert_eq!(
            compare(&mut c, m(&[&[0.5, 0.25], &[0.5, 0.0]]), reference()),
            (false, 0.5)
        );
        // The default is an exact match
        let mut exact = node(json!({}));
        assert_eq!(compare(&mut exact, reference(), reference()), (true, 0.0));
        assert!(!compare(&mut exact, m(&[&[0.5, 0.25], &[1.0, 0.001]]), reference()).0);
    }

    #[test]
    fn a_difference_equal_to_a_decimal_tolerance_matches() {
        for v in [0.05, 0.1, 0.02, 0.3] {
            let mut c = node(json!({ "tolerance": v }));
            #[allow(clippy::cast_possible_truncation)]
            let input = col(&[v as f32]);
            assert!(compare(&mut c, input, col(&[0.0])).0, "{v}");
        }
    }

    #[test]
    fn colors_of_different_models_are_refused_and_a_plain_matrix_is_not() {
        let red = || ndarray::array![[1.0_f32, 0.0, 0.0]];
        let srgb = || rasl_color::new_color(&rasl_color::RGB, red(), None).unwrap();
        let oklab = rasl_color::new_color(&rasl_color::OKLAB, red(), None).unwrap();
        let mut c = node(json!({}));
        assert!(compare(&mut c, srgb(), srgb()).0);
        assert!(compare(&mut c, srgb(), MatrixPayload::new(red())).0);
        let mut io = TestIo::for_node(&c);
        io.set("input", frame(1.0, srgb()));
        io.set("reference", frame(1.0, oklab));
        let e = rasl_graph::testing::pull(&mut c, &tick(0, 0.0, 0.0), &mut io).unwrap_err();
        assert!(e.to_string().contains("Color node"), "{e}");
    }

    #[test]
    fn nan_never_matches() {
        let mut c = node(json!({"tolerance": 100.0}));
        let (nan, one) = (|| col(&[f32::NAN, 0.0]), || col(&[0.0, 0.0]));
        for (input, reference) in [(nan(), nan()), (nan(), one()), (one(), nan())] {
            assert!(!compare(&mut c, input, reference).0);
        }
    }

    #[test]
    fn it_writes_nothing_until_both_inputs_have_a_frame() {
        for port in ["input", "reference"] {
            let mut c = node(json!({}));
            let mut io = TestIo::for_node(&c);
            io.set(port, frame(1.0, col(&[0.0])));
            rasl_graph::testing::pull(&mut c, &tick(0, 0.0, 0.0), &mut io).unwrap();
            assert!(io.last("matches").is_none() && io.last("difference").is_none());
        }
    }

    #[test]
    fn its_outputs_carry_the_inputs_timestamp_not_the_references() {
        let mut c = node(json!({}));
        let mut io = TestIo::for_node(&c);
        io.set("input", frame(3.0, col(&[0.0])));
        io.set("reference", frame(9.0, col(&[0.0])));
        rasl_graph::testing::pull(&mut c, &tick(0, 0.0, 0.0), &mut io).unwrap();
        assert_eq!(io.last("matches").unwrap().timestamp(), 3.0);
        assert_eq!(io.last("difference").unwrap().timestamp(), 3.0);
    }

    #[test]
    fn a_reference_of_another_shape_is_refused_at_load_and_on_a_frame() {
        let size = |count, components| InputSize { count, components };
        let sizes = |input, reference| {
            BTreeMap::from([
                ("input".to_string(), input),
                ("reference".to_string(), reference),
            ])
        };
        let c = node(json!({}));
        let same = size(Some(144), Some(3));
        assert!(c.output_counts(&sizes(same, same)).is_ok());
        assert!(c.output_counts(&sizes(same, size(None, None))).is_ok());
        for other in [size(Some(1), Some(3)), size(Some(144), Some(1))] {
            let e = c.output_counts(&sizes(same, other)).unwrap_err();
            assert_eq!(e.port, "reference");
            assert!(e.message.contains("the input's shape"), "{}", e.message);
        }
        let mut c = node(json!({}));
        let mut io = TestIo::for_node(&c);
        io.set("input", frame(1.0, col(&[0.0, 0.0])));
        io.set("reference", frame(1.0, col(&[0.0])));
        assert!(rasl_graph::testing::pull(&mut c, &tick(0, 0.0, 0.0), &mut io).is_err());
    }

    #[test]
    fn tolerance_is_checked_and_reloads_in_place() {
        for bad in [json!(-0.1), json!("x")] {
            assert!(ComparatorConfig::parse(&json!({"id": "c", "tolerance": bad})).is_err());
        }
        let old = with_id("c", json!({}));
        let mut c = node(json!({}));
        let new = with_id("c", json!({"tolerance": 0.5}));
        assert!(matches!(
            reload("ComparatorNode", &mut c, &old, &new),
            Reloaded::Applied
        ));
        assert!(compare(&mut c, col(&[0.25]), col(&[0.0])).0);
    }

    #[test]
    fn a_pull_allocates_nothing() {
        let mut c = node(json!({}));
        let mut io = TestIo::for_node(&c);
        io.set("input", frame(1.0, col(&[0.0; 432])));
        io.set("reference", frame(1.0, col(&[0.0; 432])));
        let mut pull = || rasl_graph::testing::pull(&mut c, &tick(0, 0.0, 0.0), &mut io).unwrap();
        for _ in 0..4 {
            pull();
        }
        assert_eq!(allocations(pull), 0);
    }

    /// The docs' example: a `Threshold` on `difference` turns true soon after a known "no signal"
    /// picture appears, stays true when the source then goes black and stops, never on a black
    /// scene, and turns false when a picture is back.
    #[test]
    fn a_threshold_on_the_difference_holds_through_the_source_stopping() {
        const DT: f64 = 0.025;
        let bars = [1.0_f32, 0.0, 0.5];
        let mut c = node(json!({}));
        let mut th = ThresholdNode::new(
            &ThresholdConfig::parse(&with_id(
                "off",
                json!({"level": 0.05, "below_for": "1s", "above_for": "2s"}),
            ))
            .unwrap(),
        );
        let (mut io, mut th_io) = (TestIo::for_node(&c), TestIo::for_node(&th));
        let mut n = 0_u32;
        // Runs `seconds` with this picture arriving at each tick (none: the source is silent),
        // and gives when the output changed, in seconds from the start of the run
        let mut run = |seconds: f64, picture: Option<[f32; 3]>| {
            let mut changes = Vec::new();
            for i in 0..(seconds / DT).round() as u32 {
                let t = f64::from(n) * DT;
                if let Some(p) = picture {
                    io.set("input", frame(t, col(&p)));
                }
                // A literal: a new timestamp at every tick
                io.set("reference", frame(t, col(&bars)));
                let tick = tick(u64::from(n), t, if n == 0 { 0.0 } else { DT });
                rasl_graph::testing::pull(&mut c, &tick, &mut io).unwrap();
                th_io.set("input", io.last("difference").unwrap().clone());
                let last = th_io.last("below").is_some_and(|f| data(f)[[0, 0]] == 1.0);
                rasl_graph::testing::pull(&mut th, &tick, &mut th_io).unwrap();
                let now = data(th_io.last("below").unwrap())[[0, 0]] == 1.0;
                if now != last {
                    changes.push((now, f64::from(i) * DT));
                }
                n += 1;
            }
            changes
        };
        let picture = Some([0.2, 0.4, 0.1]);
        assert_eq!(run(5.0, picture), []);
        assert_eq!(run(60.0, Some([0.0; 3])), [], "a black scene is a picture");
        assert_eq!(run(0.5, None), [], "a short pause is not off");
        assert_eq!(run(5.0, picture), []);
        let off = run(5.0, Some(bars));
        assert!(matches!(off[..], [(true, at)] if at <= 1.05), "{off:?}");
        assert_eq!(
            run(0.5, Some([0.0; 3])),
            [],
            "black, then silence, stay off"
        );
        assert_eq!(run(30.0, None), []);
        let on = run(5.0, picture);
        assert!(matches!(on[..], [(false, at)] if at <= 2.05), "{on:?}");
    }
}
