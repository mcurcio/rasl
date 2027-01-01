//! Effect nodes for animation and modulation.

pub mod allocate;
pub mod bands;
#[cfg(test)]
mod colour_payloads;
pub mod comparator;
pub mod cron;
pub mod crossfade;
pub mod cue_stack;
pub mod cycle;
pub mod energy;
pub mod match_distribution;
pub mod math;
pub mod matrix_multiply;
pub mod pad_rows;
pub mod propagate;
pub mod random_map;
pub mod range_map;
pub mod reshape;
pub mod rises;
#[cfg(test)]
mod same_as_hue_table;
pub mod seeded_random;
pub mod select_columns;
pub mod shares;
pub mod slot_picker;
pub mod slot_sum;
pub mod smooth;
pub mod threshold;
pub mod twinkle;
#[cfg(test)]
mod varying_dt;
pub mod waveform;

#[cfg(test)]
mod unknown_settings {
    //! Every effect node refuses a setting it does not have (Python's `extra="forbid"`),
    //! naming it, whether it is built or reloaded.

    use crate::support::testing::{reload, Reloaded};
    use serde_json::json;

    const TYPES: [&str; 24] = [
        "AllocateNode",
        "BandsNode",
        "ComparatorNode",
        "CrossfadeNode",
        "EnergyNode",
        "MatchDistributionNode",
        "MathNode",
        "MatrixMultiplyNode",
        "PadRowsNode",
        "PropagateNode",
        "RandomMapNode",
        "RangeMapNode",
        "ReshapeNode",
        "RisesNode",
        "SeededRandomNode",
        "SelectColumnsNode",
        "SharesNode",
        "SlotPickerNode",
        "SlotSumNode",
        "SmoothNode",
        "ThresholdNode",
        "TwinkleEffectNode",
        "WaveformNode",
        "cron",
    ];

    /// The fewest settings each type needs to build.
    fn needs(name: &str) -> serde_json::Value {
        match name {
            "AllocateNode" | "BandsNode" | "MatchDistributionNode" | "SlotPickerNode" => {
                json!({"id": "n", "count": 2})
            }
            "cron" => json!({"id": "n", "schedule": "* * * * *"}),
            "MatrixMultiplyNode" => json!({"id": "n", "matrix": [[1.0]]}),
            "ReshapeNode" => json!({"id": "n", "components": 3}),
            "ThresholdNode" => json!({"id": "n", "level": 0.5}),
            "PropagateNode" => json!({"id": "n", "spread": "1s"}),
            "RangeMapNode" => json!({"id": "n", "ranges": [[0.0, 1.0]]}),
            "SelectColumnsNode" => json!({"id": "n", "columns": [0]}),
            _ => json!({"id": "n"}),
        }
    }

    #[test]
    fn a_setting_a_node_does_not_have_is_refused_and_named() {
        for name in TYPES {
            let ty = rasl_graph::get_node_type(name).unwrap_or_else(|| panic!("{name}"));
            let good = needs(name);
            let mut node = (ty.build)(&good).unwrap_or_else(|e| panic!("{name}: {e}"));
            let mut typo = good.clone();
            typo["no_such_setting"] = json!(1);
            let e = (ty.build)(&typo)
                .err()
                .unwrap_or_else(|| panic!("{name} built"));
            assert_eq!(e.field.as_deref(), Some("no_such_setting"), "{name}: {e}");
            let Reloaded::Refused(e) = reload(name, node.as_mut(), &good, &typo) else {
                panic!("{name}: reload took a setting it does not have")
            };
            assert_eq!(e.field.as_deref(), Some("no_such_setting"), "{name}: {e}");
        }
    }

    #[test]
    fn every_schema_allows_no_other_settings() {
        for name in TYPES {
            let schema = (rasl_graph::get_node_type(name).unwrap().schema)();
            assert_eq!(schema["additionalProperties"], json!(false), "{name}");
            assert!(schema["properties"]["id"].is_object(), "{name}");
        }
    }
}
