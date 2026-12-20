//! PadRows: a matrix with rows of one value appended. A port of `nodes/effects/pad_rows.py`.

use std::collections::BTreeMap;

use ndarray::{concatenate, Array2, Axis};
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, InputCountError, InputPortSpec, InputSize, Node,
    NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, OutputSize, PortIo, PortSpecs,
    TickContext,
};
use rasl_signal::MATRIX;
use serde::Deserialize;

use crate::support::{
    check, clone_payload_like, keeps_type, like, matrix_of, node_accessors, parse, schema, NodeBase,
};

/// Settings of a PadRows node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PadRowsConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Rows appended after the input's last row, 1 to 4096.
    #[serde(default = "one")]
    pub rows: i64,
    /// The value of every appended entry; finite.
    #[serde(default)]
    pub value: f64,
}

crate::support::with_base!(PadRowsConfig);

fn one() -> i64 {
    1
}

impl PadRowsConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a setting out of its range or an unknown one.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::range("rows", c.rows as f64, 1.0, 4096.0)?;
        check::finite("value", c.value)?;
        Ok(c)
    }
}

/// Appends `rows` rows filled with `value` after the last row. No state.
///
/// `out` keeps the input's type and width where that type accepts the padded data, else
/// the nearest base that does ([`clone_payload_like`]). Computed on every pull once the
/// input has a frame, stamped with its timestamp. Any setting change rebuilds the node.
pub struct PadRowsNode {
    base: NodeBase,
    rows: usize,
    value: f32,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    /// The header of the frame each pull commits, kept so a pull allocates nothing.
    header: rasl_graph::FrameHeader,
}

impl PadRowsNode {
    /// A node with these settings.
    pub fn new(config: &PadRowsConfig) -> Self {
        Self {
            header: crate::support::blank_header(
                &NodeBase::new(&config.base),
                &rasl_signal::MATRIX,
            ),
            base: NodeBase::new(&config.base),
            rows: config.rows as usize,
            value: config.value as f32,
            inputs: PortSpecs::new([(
                "input",
                InputPortSpec::new(&MATRIX).describe("R x C matrix of any type"),
            )]),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&MATRIX)
                    .same_as(&["input"])
                    .describe("(R + rows) x C: the input, then the appended rows"),
            )]),
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&PadRowsConfig::parse(value)?)))
    }
}

#[async_trait::async_trait]
impl Node for PadRowsNode {
    node_accessors!();

    /// Pure: Pads this tick's input.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::Pure
    }

    fn output_counts(
        &self,
        inputs: &BTreeMap<String, InputSize>,
    ) -> Result<BTreeMap<String, OutputSize>, InputCountError> {
        let size = inputs.get("input").copied().unwrap_or_default();
        Ok(BTreeMap::from([(
            "out".to_string(),
            OutputSize {
                count: size.count.map(|c| c + self.rows),
                components: size.components,
            },
        )]))
    }

    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(frame) = io.read("input")?.cloned() else {
            return Ok(());
        };
        let payload = matrix_of(&frame, self.base.id())?;
        let data = payload.data();
        if keeps_type(payload, data.ncols()) {
            // The rows, then `rows` rows of `value`, into the output's buffer
            like(&mut self.header, &frame, payload);
            let mut out = io
                .acquire_with("out", data.nrows() + self.rows, Some(data.ncols()))?
                .buf;
            out.slice_mut(ndarray::s![..data.nrows(), ..]).assign(data);
            out.slice_mut(ndarray::s![data.nrows().., ..])
                .fill(self.value);
            return io.commit("out", &self.header);
        }
        let extra = Array2::from_elem((self.rows, data.ncols()), self.value);
        let padded = concatenate(Axis(0), &[data.view(), extra.view()]).expect("same widths");
        io.write(
            "out",
            frame.with_payload(clone_payload_like(payload, padded)),
        )
    }
}

register_node!(NodeType::new(
    "PadRowsNode",
    NodeKind::Transform,
    PadRowsNode::build,
    schema::<PadRowsConfig>
)
.with_aliases(&["PadRows"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use rasl_graph::testing::TestIo;
    use serde_json::json;

    fn pad(payload: rasl_signal::MatrixPayload, settings: serde_json::Value) -> rasl_signal::Frame {
        let mut config = json!({"id": "pad"});
        config
            .as_object_mut()
            .unwrap()
            .extend(settings.as_object().unwrap().clone());
        let mut node = PadRowsNode::new(&PadRowsConfig::parse(&config).unwrap());
        let mut io = TestIo::for_node(&node);
        io.set("input", frame(6.0, payload));
        rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.0), &mut io).unwrap();
        io.last("out").unwrap().clone()
    }

    #[test]
    fn test_rows_and_value_set_what_is_appended() {
        let out = pad(col(&[1.0, 2.0]), json!({"rows": 3, "value": -0.5}));
        assert_eq!(flat(&out), vec![1.0, 2.0, -0.5, -0.5, -0.5]);
        assert_eq!(out.timestamp(), 6.0);
    }

    #[test]
    fn test_the_count_is_the_inputs_plus_rows_when_the_plan_is_built() {
        let node =
            PadRowsNode::new(&PadRowsConfig::parse(&json!({"id": "pad", "rows": 2})).unwrap());
        let counts = |count, components| {
            node.output_counts(&BTreeMap::from([(
                "input".to_string(),
                InputSize { count, components },
            )]))
            .unwrap()["out"]
        };
        assert_eq!(
            counts(Some(4), Some(3)),
            InputSize {
                count: Some(6),
                components: Some(3)
            }
        );
        assert_eq!(
            counts(None, Some(3)),
            InputSize {
                count: None,
                components: Some(3)
            }
        );
    }

    #[test]
    fn test_rows_is_1_to_4096_and_value_finite() {
        let c = PadRowsConfig::parse(&json!({"id": "p"})).unwrap();
        assert_eq!((c.rows, c.value), (1, 0.0));
        for bad in [
            json!({"rows": 0}),
            json!({"rows": 4097}),
            json!({"value": f64::NAN}),
        ] {
            let mut config = json!({"id": "p"});
            config
                .as_object_mut()
                .unwrap()
                .extend(bad.as_object().unwrap().clone());
            if config["value"].is_null() && bad.get("value").is_some() {
                // serde_json has no NaN: a NaN setting arrives as null, refused as not a number.
                assert!(PadRowsConfig::parse(&config).is_err());
                continue;
            }
            assert!(PadRowsConfig::parse(&config).is_err(), "{bad}");
        }
    }
}
