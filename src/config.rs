//! %APPDATA%\HeadsetSwitcher\config.toml, plus the errors-only log file.

use crate::audio;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::PathBuf;

pub const APP_NAME: &str = "HeadsetSwitcher";

#[derive(Serialize, Deserialize, Clone)]
pub struct Config {
    /// Endpoint ID or part of the playback device name.
    pub headset: String,
    /// Endpoint ID or part of the playback device name. Empty = first active
    /// playback device that is not the headset.
    pub speakers: String,
    /// Install new releases from GitHub automatically.
    #[serde(default = "yes")]
    pub auto_update: bool,
}

fn yes() -> bool {
    true
}

pub fn dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join(APP_NAME)
}

/// Load the config, creating it with defaults if it does not exist.
/// The flag is true when the file was just created (first run).
pub fn load() -> (Config, bool) {
    let path = path();
    match fs::read_to_string(&path) {
        Ok(text) => {
            let cfg = toml::from_str(&text).unwrap_or_else(|e| {
                log_error(&format!("invalid {}: {e}; using defaults", path.display()));
                defaults()
            });
            (cfg, false)
        }
        Err(_) => {
            let cfg = defaults();
            let body = toml::to_string(&cfg).unwrap_or_default();
            let text = format!(
                "# HeadsetSwitcher settings. Each value is an endpoint ID or part of the\n\
                 # playback device name (case-insensitive). Changes apply when you save.\n{body}"
            );
            if let Err(e) = fs::create_dir_all(dir()).and_then(|_| fs::write(&path, text)) {
                log_error(&format!("cannot write {}: {e}", path.display()));
            }
            (cfg, true)
        }
    }
}

pub fn path() -> PathBuf {
    dir().join("config.toml")
}

/// Last-modified time of config.toml, if it exists.
pub fn modified() -> Option<std::time::SystemTime> {
    fs::metadata(path()).and_then(|m| m.modified()).ok()
}

/// Reload config.toml if it changed since `stamp`. An invalid file is logged
/// and ignored (the current settings stay in effect).
pub fn reload_if_changed(stamp: &mut Option<std::time::SystemTime>) -> Option<Config> {
    let now = modified();
    if now.is_none() || now == *stamp {
        return None;
    }
    *stamp = now;
    let text = fs::read_to_string(path()).ok()?;
    match toml::from_str(&text) {
        Ok(cfg) => Some(cfg),
        Err(e) => {
            log_error(&format!("invalid {}: {e}; keeping previous settings", path().display()));
            None
        }
    }
}

fn defaults() -> Config {
    let headset = "PRO X 2".to_string();
    let devices = audio::playback_devices().unwrap_or_default();
    let head_id = audio::find(&devices, &headset, None).map(|d| d.id.clone());
    let speakers = audio::find(&devices, "", head_id.as_deref())
        .map(|d| d.name.clone())
        .unwrap_or_default();
    Config { headset, speakers, auto_update: true }
}

/// Append one line to error.log. Identical consecutive messages are dropped so a
/// persistent problem (e.g. dongle unplugged) is logged once, not every poll.
pub fn log_error(msg: &str) {
    use std::sync::Mutex;
    static LAST: Mutex<String> = Mutex::new(String::new());
    if let Ok(mut last) = LAST.lock() {
        if *last == msg {
            return;
        }
        *last = msg.to_string();
    }
    let path = dir().join("error.log");
    if fs::metadata(&path).map(|m| m.len() > 512 * 1024).unwrap_or(false) {
        let _ = fs::remove_file(&path);
    }
    let _ = fs::create_dir_all(dir());
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let _ = writeln!(
            f,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}  {msg}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
        );
    }
}
