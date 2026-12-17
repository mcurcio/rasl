//! DDPClient: the packets it puts on the wire, read back from a loopback socket
//! (`tests/devices/ddp/test_client.py`).

use super::*;
use crate::testutil::Device;

const VERSION_1: u8 = 0x40;
const PUSH: u8 = 0x01;

/// (flags, sequence, data type, destination, offset, data) of each packet.
type Packet = (u8, u8, u8, u8, u32, Vec<u8>);

fn packets(device: &Device, n: usize) -> Vec<Packet> {
    device
        .recv_n(n)
        .into_iter()
        .map(|raw| {
            let length = u16::from_be_bytes([raw[8], raw[9]]) as usize;
            assert_eq!(length, raw.len() - 10);
            (
                raw[0],
                raw[1],
                raw[2],
                raw[3],
                u32::from_be_bytes([raw[4], raw[5], raw[6], raw[7]]),
                raw[10..].to_vec(),
            )
        })
        .collect()
}

fn client(device: &Device) -> DdpClient {
    let mut client = DdpClient::new(device.addr());
    client.connect(false).unwrap();
    client
}

#[test]
fn test_floats_are_sent_as_bytes_in_one_pushed_packet() {
    let device = Device::new();
    let mut client = client(&device);
    client.send(&[0.0, 0.5, 1.0, 2.0, -1.0, 0.25]).unwrap();
    let [(flags, sequence, data_type, destination, offset, data)]: [Packet; 1] =
        packets(&device, 1).try_into().unwrap();
    assert_eq!(flags, VERSION_1 | PUSH);
    assert_eq!(
        (sequence, data_type, destination, offset),
        (1, 0x00, 0x01, 0)
    );
    assert_eq!(data, vec![0, 127, 255, 255, 0, 63]);
}

#[test]
fn test_a_long_frame_is_split_at_1440_bytes_and_only_the_last_packet_pushes() {
    let device = Device::new();
    let mut client = client(&device);
    let pixels: Vec<u8> = (0..3000).map(|i| (i % 256) as u8).collect();
    client.send_bytes(&pixels).unwrap();
    let packets = packets(&device, 3);
    assert_eq!(
        packets.iter().map(|p| p.4).collect::<Vec<_>>(),
        vec![0, 1440, 2880]
    );
    assert_eq!(
        packets.iter().map(|p| p.5.len()).collect::<Vec<_>>(),
        vec![1440, 1440, 120]
    );
    assert_eq!(
        packets.iter().map(|p| p.0).collect::<Vec<_>>(),
        vec![VERSION_1, VERSION_1, VERSION_1 | PUSH]
    );
    assert_eq!(
        packets.iter().map(|p| p.1).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(packets.concat_data(), pixels);
}

trait ConcatData {
    fn concat_data(&self) -> Vec<u8>;
}

impl ConcatData for Vec<Packet> {
    fn concat_data(&self) -> Vec<u8> {
        self.iter().flat_map(|p| p.5.iter().copied()).collect()
    }
}

#[test]
fn test_the_sequence_number_runs_1_to_15_and_wraps() {
    let device = Device::new();
    let mut client = client(&device);
    for _ in 0..17 {
        client.send_bytes(&[0, 0, 0]).unwrap();
    }
    let expected: Vec<u8> = (1..16).chain([1, 2]).collect();
    assert_eq!(
        packets(&device, 17).iter().map(|p| p.1).collect::<Vec<_>>(),
        expected
    );
}

#[test]
fn test_send_nonblocking_returns_0_when_the_whole_frame_went() {
    let device = Device::new();
    let mut client = client(&device);
    assert_eq!(client.send_nonblocking(&[0; 2000], 0, false).unwrap(), 0);
    assert_eq!(
        packets(&device, 2)
            .iter()
            .map(|p| p.0 & PUSH)
            .collect::<Vec<_>>(),
        vec![0, PUSH]
    );
}

#[test]
fn test_push_every_packet_sets_the_flag_on_each() {
    let device = Device::new();
    let mut client = client(&device);
    client.send_nonblocking(&[0; 2000], 0, true).unwrap();
    assert_eq!(
        packets(&device, 2)
            .iter()
            .map(|p| p.0 & PUSH)
            .collect::<Vec<_>>(),
        vec![PUSH, PUSH]
    );
}

#[test]
fn test_sending_before_connect_is_an_error() {
    let mut client = DdpClient::new("127.0.0.1:4048".parse().unwrap());
    let error = client.send_bytes(&[0, 0, 0]).unwrap_err();
    assert!(error.to_string().contains("not connected"), "{error}");
}

#[test]
fn an_empty_frame_or_an_offset_past_the_end_sends_nothing() {
    let device = Device::new();
    let mut client = client(&device);
    assert_eq!(client.send_nonblocking(&[], 0, false).unwrap(), 0);
    assert_eq!(client.send_nonblocking(&[1, 2, 3], 5, false).unwrap(), 0);
    assert!(device
        .drain(std::time::Duration::from_millis(20))
        .is_empty());
}

#[test]
fn the_header_is_big_endian_bbbblh() {
    assert_eq!(
        encode_header(0x41, 0x13, 0x01, 0x0102_0304, 0x0506),
        [0x41, 0x03, 0x00, 0x01, 1, 2, 3, 4, 5, 6]
    );
}
