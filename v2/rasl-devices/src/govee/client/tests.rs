//! GoveeLightClient: one `colorwc` JSON datagram per send, over UDP, never blocking
//! (`tests/devices/govee/test_client.py` on PR 32).

use std::time::Duration;

use super::*;
use crate::testutil::{closed_port, Device};

#[test]
fn test_colorwc_is_the_public_api_shape() {
    let value: serde_json::Value =
        serde_json::from_slice(&encode_colorwc(255, 16, 0).unwrap()).unwrap();
    assert_eq!(
        value,
        serde_json::json!({"msg": {"cmd": "colorwc", "data": {"color": {"r": 255, "g": 16, "b": 0}, "colorTemInKelvin": 0}}})
    );
    assert!(!encode_colorwc(1, 2, 3).unwrap().contains(&b'\n'));
}

#[test]
fn test_colorwc_refuses_a_component_outside_a_byte() {
    for (r, g, b) in [(256, 0, 0), (0, -1, 0)] {
        assert!(encode_colorwc(r, g, b)
            .unwrap_err()
            .contains("outside 0..255"));
    }
}

/// Python's `json.dumps(separators=(",", ":"))` writes exactly these bytes.
#[test]
fn colorwc_bytes_match_pythons_json() {
    assert_eq!(
        encode_colorwc(0, 128, 255).unwrap(),
        br#"{"msg":{"cmd":"colorwc","data":{"color":{"r":0,"g":128,"b":255},"colorTemInKelvin":0}}}"#.to_vec()
    );
}

#[tokio::test]
async fn test_each_send_is_one_datagram_to_the_device() {
    let device = Device::new();
    let mut client = GoveeLightClient::new("127.0.0.1", device.addr().port());
    client.start().await.unwrap();
    assert!(client.send_color(0, 0, 255).unwrap());
    assert!(client.send_color(10, 20, 30).unwrap());
    assert_eq!(device.recv(), encode_colorwc(0, 0, 255).unwrap());
    assert_eq!(device.recv(), encode_colorwc(10, 20, 30).unwrap());
    client.close();
    assert!(client.take_error().is_none());
}

#[tokio::test]
async fn test_a_closed_port_is_reported_on_a_later_send_and_clears_when_taken() {
    let mut client = GoveeLightClient::new("127.0.0.1", closed_port());
    client.start().await.unwrap();
    let mut error = None;
    for _ in 0..50 {
        client.send_color(1, 2, 3).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        error = client.take_error();
        if error.is_some() {
            break;
        }
    }
    assert_eq!(error.unwrap().kind(), io::ErrorKind::ConnectionRefused);
    assert!(client.take_error().is_none());
    client.close();
}

#[test]
fn test_send_before_start_is_refused() {
    let error = GoveeLightClient::new("127.0.0.1", DEFAULT_GOVEE_PORT)
        .send_color(0, 0, 0)
        .unwrap_err();
    assert!(error.contains("not started"));
}

#[tokio::test]
async fn test_close_twice_does_nothing() {
    let device = Device::new();
    let mut client = GoveeLightClient::new("127.0.0.1", device.addr().port());
    client.start().await.unwrap();
    client.close();
    client.close();
}

#[test]
fn colorwc_matches_pythons_bytes() {
    let oracle: serde_json::Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/oracle.json")).unwrap();
    for case in oracle["govee"].as_array().unwrap() {
        let rgb: Vec<i64> = case["rgb"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_i64().unwrap())
            .collect();
        let hex: String = encode_colorwc(rgb[0], rgb[1], rgb[2])
            .unwrap()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(hex, case["hex"].as_str().unwrap(), "{rgb:?}");
    }
}
