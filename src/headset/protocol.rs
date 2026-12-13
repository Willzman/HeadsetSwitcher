//! Byte-level protocol for the G PRO X 2 LIGHTSPEED dongle, ported from
//! HeadsetControl (lib/devices/logitech_gpro_x2_lightspeed.hpp and
//! lib/devices/protocols/logitech_centurion_protocol.hpp). Pure functions only.
//!
//! Frame (64 bytes):  [0x51, len, flags, payload..., 0-padding]  with len = payload.len() + 1
//! Direct request:    payload = [feature_index, function | SW_ID, params...]
//! Direct reply:      payload = [feature_index, function | SW_ID, data...]
//! Error reply:       payload = [0xFF, feature_index, function | SW_ID, error...]
//! Power event:       payload = [bridge_index, 0x00, 0x00, connected]   (unsolicited, len byte = 5)

pub const VENDOR_ID: u16 = 0x046d;
pub const PRODUCT_ID: u16 = 0x0af7;
pub const USAGE_PAGE: u16 = 0xffa0;
pub const USAGE: u16 = 0x0001;
pub const INTERFACE: i32 = 3;

pub const FRAME_SIZE: usize = 64;
const REPORT_ID: u8 = 0x51;
const SW_ID: u8 = 0x01;

/// Root feature (index 0), function 0 = getFeature(feature_id_hi, feature_id_lo).
pub const ROOT_INDEX: u8 = 0x00;
pub const FN_ZERO: u8 = 0x00;
/// Feature ID of the dongle's "Centurion bridge" to the headset.
pub const BRIDGE_FEATURE_ID: [u8; 2] = [0x00, 0x03];

pub fn build_frame(feature_index: u8, function: u8, params: &[u8]) -> [u8; FRAME_SIZE] {
    let mut f = [0u8; FRAME_SIZE];
    f[0] = REPORT_ID;
    f[1] = (params.len() + 3) as u8; // 2 header bytes + params, +1
    f[2] = 0x00;
    f[3] = feature_index;
    f[4] = (function & 0xF0) | SW_ID;
    f[5..5 + params.len()].copy_from_slice(params);
    f
}

/// Payload of a received frame, or None if it is not a well-formed 0x51 frame.
pub fn payload(frame: &[u8]) -> Option<&[u8]> {
    if frame.len() < 4 || frame[0] != REPORT_ID {
        return None;
    }
    let len = frame[1] as usize;
    if len <= 1 || len + 2 > frame.len() {
        return None;
    }
    Some(&frame[3..2 + len])
}

#[derive(Debug, PartialEq, Eq)]
pub enum Msg<'a> {
    /// Reply to our request: data after the 2 header bytes.
    Reply(&'a [u8]),
    /// Error reply to our request.
    Rejected,
    /// Unsolicited headset power event: true = on.
    Power(bool),
    /// Anything else (other apps' traffic, ACKs, ...).
    Other,
}

/// Classify a payload relative to the request (feature_index, function) we sent.
/// `bridge` is the bridge feature index, if known, to recognise power events.
pub fn classify(p: &[u8], feature_index: u8, function: u8, bridge: Option<u8>) -> Msg<'_> {
    let fn_sw = (function & 0xF0) | SW_ID;
    if let Some(on) = bridge.and_then(|b| power_event(p, b)) {
        return Msg::Power(on);
    }
    if p.len() >= 3 && p[0] == 0xFF && p[1] == feature_index && p[2] == fn_sw {
        return Msg::Rejected;
    }
    if p.len() >= 2 && p[0] == feature_index && p[1] == fn_sw {
        return Msg::Reply(&p[2..]);
    }
    Msg::Other
}

/// Unsolicited power event, exactly as captured by HeadsetControl:
/// [bridge, 0x00, 0x00, 0|1]. Returns Some(true) for on.
pub fn power_event(p: &[u8], bridge: u8) -> Option<bool> {
    (p.len() == 4 && p[0] == bridge && p[1] == 0x00 && p[2] == 0x00 && p[3] <= 1).then(|| p[3] == 1)
}

/// Root.getFeature reply data: [index, type, version]; index 0 = not present.
pub fn parse_bridge_index(data: &[u8]) -> Option<u8> {
    data.first().copied().filter(|&i| i != 0)
}

/// Bridge status (bridge function 0) reply data, e.g. `03 e8 00 01 01` (on) or
/// `03 e8 00 00 01` (off): bytes 2-3 count connected headsets.
pub fn parse_bridge_status(data: &[u8]) -> Option<bool> {
    (data.len() >= 4).then(|| data[2] != 0 || data[3] != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame_of(payload: &[u8]) -> [u8; FRAME_SIZE] {
        let mut f = [0u8; FRAME_SIZE];
        f[0] = REPORT_ID;
        f[1] = payload.len() as u8 + 1;
        f[3..3 + payload.len()].copy_from_slice(payload);
        f
    }

    #[test]
    fn bridge_lookup_frame_matches_headsetcontrol() {
        // HeadsetControl test: "PRO X2 bridge lookup uses the exact direct length"
        let f = build_frame(ROOT_INDEX, FN_ZERO, &BRIDGE_FEATURE_ID);
        assert_eq!(&f[..7], &[0x51, 0x05, 0x00, 0x00, 0x01, 0x00, 0x03]);
        assert!(f[7..].iter().all(|&b| b == 0));
    }

    #[test]
    fn bridge_lookup_reply() {
        let f = frame_of(&[0x00, 0x01, 0x03, 0x00, 0x01]);
        match classify(payload(&f).unwrap(), ROOT_INDEX, FN_ZERO, None) {
            Msg::Reply(d) => assert_eq!(parse_bridge_index(d), Some(3)),
            m => panic!("{m:?}"),
        }
    }

    #[test]
    fn bridge_status() {
        let on = frame_of(&[0x03, 0x01, 0x03, 0xe8, 0x00, 0x01, 0x01]);
        let off = frame_of(&[0x03, 0x01, 0x03, 0xe8, 0x00, 0x00, 0x01]);
        let st = |f: &[u8]| match classify(payload(f).unwrap(), 3, FN_ZERO, Some(3)) {
            Msg::Reply(d) => parse_bridge_status(d),
            _ => None,
        };
        assert_eq!(st(&on), Some(true));
        assert_eq!(st(&off), Some(false));
        assert_eq!(parse_bridge_status(&[0x03, 0xe8, 0x00]), None);
        assert_eq!(build_frame(3, FN_ZERO, &[])[..5], [0x51, 0x03, 0x00, 0x03, 0x01]);
    }

    #[test]
    fn power_events_and_noise() {
        let p = |b: &[u8]| frame_of(b);
        assert_eq!(classify(payload(&p(&[3, 0, 0, 0])).unwrap(), 3, 0, Some(3)), Msg::Power(false));
        assert_eq!(classify(payload(&p(&[3, 0, 0, 1])).unwrap(), 3, 0, Some(3)), Msg::Power(true));
        // Event for another index, bridge ACK, another app's reply: ignored.
        assert_eq!(classify(payload(&p(&[4, 0, 0, 0])).unwrap(), 3, 0, Some(3)), Msg::Other);
        assert_eq!(classify(payload(&p(&[3, 0x11])).unwrap(), 3, 0, Some(3)), Msg::Other);
        assert_eq!(classify(payload(&p(&[3, 0x02, 1, 2, 3])).unwrap(), 3, 0, Some(3)), Msg::Other);
        assert_eq!(classify(payload(&p(&[0xFF, 3, 0x01, 5])).unwrap(), 3, 0, Some(3)), Msg::Rejected);
        // Garbage frames.
        assert_eq!(payload(&[0x50, 5, 0, 0]), None);
        assert_eq!(payload(&[0x51, 0x7F, 0, 0]), None);
        assert_eq!(payload(&[0x51, 1, 0, 0]), None);
    }
}
