//! The LIFX packet and target parsing, against what Python's client makes
//! (`tests/fixtures/oracle.json`). Python has no LIFX tests of its own.

use super::*;
use crate::testutil::Device;

fn oracle() -> serde_json::Value {
    serde_json::from_str(include_str!("../../../tests/fixtures/oracle.json")).unwrap()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn set_color_packets_match_pythons_bytes() {
    for case in oracle()["lifx"].as_array().unwrap() {
        let hsbk: Vec<u16> = case["hsbk"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u16)
            .collect();
        let mac = case["mac"].as_str().map(unhex);
        let color = SetColor {
            hue: hsbk[0],
            saturation: hsbk[1],
            brightness: hsbk[2],
            kelvin: hsbk[3],
            duration_ms: case["duration_ms"].as_u64().unwrap() as u32,
        };
        let ours = encode_set_color_packet(
            case["source_id"].as_u64().unwrap() as u32,
            case["sequence"].as_u64().unwrap() as u8,
            mac.as_deref(),
            color,
        );
        assert_eq!(ours, unhex(case["hex"].as_str().unwrap()), "{case}");
    }
}

#[test]
fn targets_parse_as_pythons_do() {
    for case in oracle()["lifx_targets"].as_array().unwrap() {
        let parsed = parse_target_list(case["text"].as_str().unwrap());
        if let Some(error) = case.get("error") {
            assert_eq!(
                parsed.unwrap_err(),
                error.as_str().unwrap(),
                "{}",
                case["text"]
            );
            continue;
        }
        let ours = parsed.unwrap();
        let expected: Vec<LifxEndpoint> = case["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| LifxEndpoint {
                ip: e["ip"].as_str().unwrap().into(),
                port: e["port"].as_i64().unwrap(),
                mac: e["mac"].as_str().map(unhex),
            })
            .collect();
        assert_eq!(ours, expected, "{}", case["text"]);
    }
}

#[test]
fn bad_targets_are_refused() {
    assert_eq!(
        parse_target_list("zz@10.0.0.1").unwrap_err(),
        "invalid MAC 'zz'"
    );
    assert_eq!(
        parse_target_list("[::1").unwrap_err(),
        "invalid IPv6 target '[::1'"
    );
    assert_eq!(
        parse_target_list(":56700").unwrap_err(),
        "invalid host in target ':56700'"
    );
    assert!(parse_target_list("10.0.0.1:port").is_err());
}

#[tokio::test]
async fn packets_go_to_the_endpoint_with_a_running_sequence() {
    let device = Device::new();
    let endpoint = LifxEndpoint {
        ip: "127.0.0.1".into(),
        port: device.addr().port().into(),
        mac: None,
    };
    let mut client = LifxLanClient::new(endpoint, Some(7));
    assert!(client
        .send_set_color(SetColor {
            hue: 0,
            saturation: 0,
            brightness: 0,
            kelvin: 1500,
            duration_ms: 0
        })
        .is_err());
    client.start().await.unwrap();
    let color = SetColor {
        hue: 1,
        saturation: 2,
        brightness: 3,
        kelvin: 3500,
        duration_ms: 0,
    };
    client.send_set_color(color).unwrap();
    client.send_set_color(color).unwrap();
    let packets = device.recv_n(2);
    assert_eq!(packets[0], encode_set_color_packet(7, 0, None, color));
    assert_eq!(packets[1][23], 1, "the sequence byte");
    client.stop();
}
