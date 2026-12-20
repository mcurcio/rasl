//! Govee's `razer` command: per-segment colours streamed over the LAN, as the DreamView
//! feature of Govee's app does. Undocumented; reverse-engineered (govee-local-api issue
//! 404, LeoSko/GoveeDreamView). **Not tested on hardware.**
//!
//! Each command is a `{"msg":{"cmd":"razer","data":{"pt":"<base64>"}}}` datagram to the
//! control port. The bytes start `BB`, a big-endian length of what follows the command
//! byte, the command byte, its payload, and end with the XOR of every byte before it.

use base64::Engine as _;

/// The most segments one frame carries.
pub const MAX_SEGMENTS: usize = 255;

/// Bytes `BB len_hi len_lo cmd payload.. xor`.
fn framed(cmd: u8, payload: &[u8]) -> Vec<u8> {
    let len = u16::try_from(payload.len()).expect("a razer payload fits 16 bits");
    let mut out = Vec::with_capacity(payload.len() + 5);
    out.push(0xBB);
    out.extend_from_slice(&len.to_be_bytes());
    out.push(cmd);
    out.extend_from_slice(payload);
    out.push(out.iter().fold(0, |x, b| x ^ b));
    out
}

/// The datagram carrying `bytes`.
fn datagram(bytes: &[u8]) -> Vec<u8> {
    let pt = base64::engine::general_purpose::STANDARD.encode(bytes);
    format!(r#"{{"msg":{{"cmd":"razer","data":{{"pt":"{pt}"}}}}}}"#).into_bytes()
}

/// The bytes that turn streaming on (`BB 00 01 B1 01 0A`) or off (`BB 00 01 B1 00 0B`).
pub fn enable_bytes(on: bool) -> Vec<u8> {
    framed(0xB1, &[u8::from(on)])
}

/// The datagram that turns streaming on or off.
pub fn encode_enable(on: bool) -> Vec<u8> {
    datagram(&enable_bytes(on))
}

/// The bytes of one frame: `BB len B0 flag n (r g b)*n xor`. `gradient` (flag 01) asks
/// the device to blend between the colours; otherwise (flag 00) they are spread evenly
/// along the string.
///
/// # Panics
/// If there are no colours or more than [`MAX_SEGMENTS`].
pub fn frame_bytes(colors: &[[u8; 3]], gradient: bool) -> Vec<u8> {
    assert!(
        (1..=MAX_SEGMENTS).contains(&colors.len()),
        "a razer frame carries 1 to 255 colours"
    );
    let mut payload = Vec::with_capacity(2 + 3 * colors.len());
    payload.push(u8::from(gradient));
    payload.push(colors.len() as u8);
    for c in colors {
        payload.extend_from_slice(c);
    }
    framed(0xB0, &payload)
}

/// The datagram of one frame.
pub fn encode_frame(colors: &[[u8; 3]], gradient: bool) -> Vec<u8> {
    datagram(&frame_bytes(colors, gradient))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_enable_and_disable_are_the_known_bytes() {
        assert_eq!(enable_bytes(true), [0xBB, 0x00, 0x01, 0xB1, 0x01, 0x0A]);
        assert_eq!(enable_bytes(false), [0xBB, 0x00, 0x01, 0xB1, 0x00, 0x0B]);
        assert_eq!(
            String::from_utf8(encode_enable(true)).unwrap(),
            r#"{"msg":{"cmd":"razer","data":{"pt":"uwABsQEK"}}}"#
        );
    }

    #[test]
    fn test_a_frame_has_its_length_count_colours_and_checksum() {
        let f = frame_bytes(&[[255, 0, 0], [0, 0, 255]], false);
        assert_eq!(
            f,
            [0xBB, 0x00, 0x08, 0xB0, 0x00, 0x02, 255, 0, 0, 0, 0, 255, f[12]]
        );
        assert_eq!(f[..12].iter().fold(0, |x, b| x ^ b), f[12]);
        assert_eq!(frame_bytes(&[[1, 2, 3]], true)[4], 0x01, "gradient flag");
    }
}
