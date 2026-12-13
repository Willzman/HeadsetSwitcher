//! Detects whether the G PRO X 2 LIGHTSPEED headset is powered on, by asking
//! its USB dongle whether a headset is connected over its wireless bridge
//! (the same check HeadsetControl uses to report the battery as "unavailable").

mod protocol;

use hidapi::{HidApi, HidDevice};
use protocol::*;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    On,
    Off,
    Unknown,
}

const REPLY_TIMEOUT: Duration = Duration::from_millis(1500);
/// Reopen the device after this many unanswered queries in a row, in case the
/// handle went stale (e.g. after sleep/resume) without reporting an error.
const MAX_MISSES: u32 = 5;

pub struct Headset {
    api: Option<HidApi>,
    dev: Option<HidDevice>,
    bridge: Option<u8>,
    misses: u32,
    pub last_error: Option<String>,
}

enum Outcome {
    Data(Vec<u8>),
    Power(bool),
    NoAnswer,
}

impl Headset {
    pub fn new() -> Self {
        Headset { api: None, dev: None, bridge: None, misses: 0, last_error: None }
    }

    /// Wait up to `wait` for an unsolicited power event; if none arrives, query
    /// the dongle. Returns On/Off only for a confirmed answer.
    pub fn read_state(&mut self, wait: Duration) -> State {
        if let Some(on) = self.wait_for_event(wait) {
            return on_off(on);
        }
        let state = self.query();
        if state == State::Unknown && self.dev.is_some() {
            self.misses += 1;
            if self.misses >= MAX_MISSES {
                self.dev = None;
                self.misses = 0;
            }
        } else {
            self.misses = 0;
        }
        state
    }

    /// False when the dongle could not be found or opened on the last attempt.
    pub fn dongle_present(&self) -> bool {
        self.dev.is_some()
    }

    fn query(&mut self) -> State {
        if !self.ensure_open() {
            return State::Unknown;
        }
        let bridge = match self.bridge {
            Some(b) => b,
            None => match self.request(ROOT_INDEX, FN_ZERO, &BRIDGE_FEATURE_ID) {
                Outcome::Data(d) => match parse_bridge_index(&d) {
                    Some(b) => {
                        self.bridge = Some(b);
                        b
                    }
                    None => return self.fail("dongle has no bridge feature"),
                },
                Outcome::Power(_) | Outcome::NoAnswer => return State::Unknown,
            },
        };
        match self.request(bridge, FN_ZERO, &[]) {
            Outcome::Data(d) => parse_bridge_status(&d).map_or(State::Unknown, on_off),
            Outcome::Power(on) => on_off(on),
            Outcome::NoAnswer => State::Unknown,
        }
    }

    /// Send one request and wait for its matching reply, ignoring other traffic.
    fn request(&mut self, feature: u8, function: u8, params: &[u8]) -> Outcome {
        let Some(dev) = &self.dev else { return Outcome::NoAnswer };
        if let Err(e) = dev.write(&build_frame(feature, function, params)) {
            return self.drop_device(format!("HID write failed: {e}"));
        }
        let deadline = Instant::now() + REPLY_TIMEOUT;
        let mut buf = [0u8; FRAME_SIZE];
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            let n = match self.read(&mut buf, left) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => return self.drop_device(e),
            };
            let Some(p) = payload(&buf[..n]) else { continue };
            match classify(p, feature, function, self.bridge) {
                Msg::Reply(d) => return Outcome::Data(d.to_vec()),
                Msg::Power(on) => return Outcome::Power(on),
                Msg::Rejected => {
                    // Re-resolve the bridge index next time, in case it changed.
                    self.bridge = None;
                    return Outcome::NoAnswer;
                }
                Msg::Other => {}
            }
        }
        Outcome::NoAnswer
    }

    /// Block up to `wait` reading input reports; returns a power event if one arrives.
    fn wait_for_event(&mut self, wait: Duration) -> Option<bool> {
        if self.dev.is_none() || self.bridge.is_none() {
            std::thread::sleep(wait);
            return None;
        }
        let deadline = Instant::now() + wait;
        let mut buf = [0u8; FRAME_SIZE];
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match self.read(&mut buf, left) {
                Ok(0) => return None,
                Ok(n) => {
                    let bridge = self.bridge?;
                    if let Some(on) = payload(&buf[..n]).and_then(|p| power_event(p, bridge)) {
                        return Some(on);
                    }
                }
                Err(e) => {
                    self.drop_device(e);
                    std::thread::sleep(left);
                    return None;
                }
            }
        }
        None
    }

    fn read(&self, buf: &mut [u8], left: Duration) -> Result<usize, String> {
        let dev = self.dev.as_ref().ok_or("no device")?;
        let ms = left.as_millis().clamp(1, i32::MAX as u128) as i32;
        dev.read_timeout(buf, ms).map_err(|e| format!("HID read failed: {e}"))
    }

    fn ensure_open(&mut self) -> bool {
        if self.dev.is_some() {
            return true;
        }
        self.bridge = None;
        let api = match self.api.as_mut() {
            Some(api) => {
                if let Err(e) = api.refresh_devices() {
                    self.fail(format!("HID enumeration failed: {e}"));
                    return false;
                }
                api
            }
            None => match HidApi::new() {
                Ok(api) => self.api.insert(api),
                Err(e) => {
                    self.fail(format!("HID init failed: {e}"));
                    return false;
                }
            },
        };
        let ours = || {
            api.device_list()
                .filter(|d| d.vendor_id() == VENDOR_ID && d.product_id() == PRODUCT_ID)
        };
        // Same selection as HeadsetControl: usage page/usage first, then interface number.
        let info = ours()
            .find(|d| d.usage_page() == USAGE_PAGE && d.usage() == USAGE)
            .or_else(|| ours().find(|d| d.interface_number() == INTERFACE));
        let Some(info) = info else {
            self.fail("PRO X 2 LIGHTSPEED dongle not found");
            return false;
        };
        // hidapi opens with FILE_SHARE_READ | FILE_SHARE_WRITE: never exclusive.
        match info.open_device(api) {
            Ok(dev) => {
                self.dev = Some(dev);
                self.last_error = None;
                true
            }
            Err(e) => {
                self.fail(format!("cannot open dongle: {e}"));
                false
            }
        }
    }

    fn drop_device(&mut self, err: String) -> Outcome {
        self.dev = None;
        self.bridge = None;
        self.fail(err);
        Outcome::NoAnswer
    }

    fn fail(&mut self, err: impl Into<String>) -> State {
        self.last_error = Some(err.into());
        State::Unknown
    }
}

fn on_off(on: bool) -> State {
    if on { State::On } else { State::Off }
}
