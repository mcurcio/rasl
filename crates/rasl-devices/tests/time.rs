//! Every device node type follows the outside world: each declares `TimeModel::External`, so a
//! plan never offers to seek what it feeds or reads.

use rasl_graph::{get_node_type, node_registry, TimeModel};
use serde_json::json;

/// Link the device node types in.
use rasl_devices as _;

#[test]
fn every_device_node_type_is_external() {
    // The Home Assistant nodes' broker; the one test of this binary
    std::env::set_var("MQTT_HOST", "192.0.2.1");
    let cases = [
        ("DdpSinkNode", json!({"id": "n", "target": "192.0.2.1"})),
        ("GoveeLightNode", json!({"id": "n", "host": "192.0.2.1"})),
        ("HassBinarySensorNode", json!({"id": "n"})),
        ("HassButtonNode", json!({"id": "n"})),
        ("HassEventNode", json!({"id": "n", "event_types": ["e"]})),
        ("HassLightNode", json!({"id": "n"})),
        ("HassNumberNode", json!({"id": "n", "min": 0, "max": 1})),
        ("HassSceneNode", json!({"id": "n"})),
        ("HassSelectNode", json!({"id": "n", "options": ["o"]})),
        ("HassSensorNode", json!({"id": "n"})),
        ("HassStateNode", json!({"id": "n", "entity_id": "a.b"})),
        ("HassSwitchNode", json!({"id": "n"})),
        ("LifxSinkNode", json!({"id": "n", "target": "192.0.2.1"})),
        ("MqttInNode", json!({"id": "n", "size": 2})),
        ("MqttOutNode", json!({"id": "n"})),
        ("SacnUniverseNode", json!({"id": "n", "universe": 1})),
    ];
    for (name, ty) in node_registry() {
        if *name == ty.name {
            assert!(
                cases.iter().any(|(n, _)| n == name),
                "device node type {name} is not checked here"
            );
        }
    }
    for (name, settings) in cases {
        let node = (get_node_type(name).unwrap().build)(&settings)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            node.time_model(&rasl_graph::Wiring::default()),
            TimeModel::External,
            "{name}"
        );
    }
}
