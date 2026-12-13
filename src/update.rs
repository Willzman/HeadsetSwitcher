//! Self-update from GitHub Releases, using WinHTTP (built into Windows).
//!
//! 1. The new .exe is downloaded next to the running one, the running file is
//!    renamed to `.old` (Windows allows renaming a running executable) and the
//!    new file takes its place.
//! 2. The new version is started with `--after-update`. The old one removes its
//!    tray icon, releases the single-instance mutex and waits up to 45 s for the
//!    new one to signal that it started properly.
//! 3. If it doesn't (crash, hang), the old version kills it, restores itself,
//!    restarts, and skips that release in automatic checks.

use serde::Deserialize;
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::System::Threading::{
    CreateEventW, EVENT_MODIFY_STATE, OpenEventW, SetEvent, WaitForMultipleObjects,
};
use windows::core::{HSTRING, PCWSTR, w};

const LATEST_URL: &str = "https://api.github.com/repos/Willzman/HeadsetSwitcher/releases/latest";
const ASSET_NAME: &str = "headset-switcher.exe";
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const HEALTH_EVENT: PCWSTR = w!("Local\\HeadsetSwitcher.UpdateHealthy");
const HEALTH_TIMEOUT_MS: u32 = 45_000;

/// Automatic checks on/off (from config.toml, updated on reload).
pub static AUTO_ENABLED: AtomicBool = AtomicBool::new(true);

pub enum Outcome {
    UpToDate,
    /// A new version was installed and started: the caller must exit now
    /// (through `main::exit_app`, which calls `finish_pending`).
    Restarting,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

/// The update that was just started and must still prove it works.
struct Pending {
    child: std::process::Child,
    event: HANDLE,
    tag: String,
}
// HANDLE is a raw pointer; it is only used from one thread at a time.
unsafe impl Send for Pending {}
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);

/// Check GitHub for a newer release and install it. Concurrent calls are skipped.
/// `manual`: also offer a release that was rolled back before.
pub fn check(manual: bool) -> Result<Outcome, String> {
    static BUSY: Mutex<()> = Mutex::new(());
    let Ok(_guard) = BUSY.try_lock() else { return Ok(Outcome::UpToDate) };

    let body = http_get(LATEST_URL, "Accept: application/vnd.github+json")?;
    let release: Release = serde_json::from_slice(&body).map_err(|e| format!("bad release info: {e}"))?;
    if version(&release.tag_name) <= version(CURRENT) {
        return Ok(Outcome::UpToDate);
    }
    if !manual && skipped_tag().as_deref() == Some(release.tag_name.as_str()) {
        return Ok(Outcome::UpToDate);
    }
    let asset = release
        .assets
        .iter()
        .find(|a| a.name == ASSET_NAME)
        .ok_or_else(|| format!("release {} has no {ASSET_NAME}", release.tag_name))?;
    let exe = http_get(&asset.browser_download_url, "Accept: application/octet-stream")?;
    install(&exe, release.tag_name)?;
    Ok(Outcome::Restarting)
}

pub fn current_version() -> &'static str {
    CURRENT
}

/// Called by a freshly updated instance once it is up and running.
pub fn report_healthy() {
    unsafe {
        if let Ok(h) = OpenEventW(EVENT_MODIFY_STATE, false, HEALTH_EVENT) {
            let _ = SetEvent(h);
            let _ = CloseHandle(h);
        }
    }
}

/// Remove leftovers of a previous update (best effort).
pub fn cleanup() {
    if let Some(p) = paths() {
        let _ = std::fs::remove_file(p.new);
        let _ = std::fs::remove_file(p.old);
        let _ = std::fs::remove_file(p.bad);
    }
}

fn version(v: &str) -> Vec<u32> {
    v.trim_start_matches('v').split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

struct Paths {
    exe: PathBuf,
    new: PathBuf,
    old: PathBuf,
    bad: PathBuf,
}

fn paths() -> Option<Paths> {
    let exe = std::env::current_exe().ok()?;
    Some(Paths { new: exe.with_extension("new"), old: exe.with_extension("old"), bad: exe.with_extension("bad"), exe })
}

fn skip_file() -> PathBuf {
    crate::config::dir().join("skipped_update.txt")
}

fn skipped_tag() -> Option<String> {
    std::fs::read_to_string(skip_file()).ok().map(|s| s.trim().to_string())
}

fn install(bytes: &[u8], tag: String) -> Result<(), String> {
    if bytes.len() < 100 * 1024 || !bytes.starts_with(b"MZ") {
        return Err("downloaded file is not a valid executable".into());
    }
    let p = paths().ok_or("cannot locate own executable")?;
    let io = |what: &str, e: std::io::Error| format!("update failed ({what}): {e}");
    std::fs::write(&p.new, bytes).map_err(|e| io("write", e))?;
    let _ = std::fs::remove_file(&p.old);
    std::fs::rename(&p.exe, &p.old).map_err(|e| io("rename running exe", e))?;
    let restore = || {
        let _ = std::fs::remove_file(&p.exe);
        let _ = std::fs::rename(&p.old, &p.exe);
    };
    if let Err(e) = std::fs::rename(&p.new, &p.exe) {
        restore();
        return Err(io("replace exe", e));
    }
    let event = unsafe { CreateEventW(None, true, false, HEALTH_EVENT) }.map_err(|e| {
        restore();
        format!("update failed (event): {e}")
    })?;
    match std::process::Command::new(&p.exe).arg("--after-update").spawn() {
        Ok(child) => {
            if let Ok(mut pending) = PENDING.lock() {
                *pending = Some(Pending { child, event, tag });
            }
            Ok(())
        }
        Err(e) => {
            unsafe {
                let _ = CloseHandle(event);
            }
            restore();
            Err(io("start new version", e))
        }
    }
}

/// After an update: wait for the new version to report healthy; otherwise
/// kill it, restore this version and start it again. Call this after the tray
/// icon is gone and the single-instance mutex has been released.
pub fn finish_pending() {
    let Some(mut pending) = PENDING.lock().ok().and_then(|mut p| p.take()) else { return };
    let child = HANDLE(pending.child.as_raw_handle());
    let result = unsafe { WaitForMultipleObjects(&[pending.event, child], false, HEALTH_TIMEOUT_MS) };
    unsafe {
        let _ = CloseHandle(pending.event);
    }
    if result == WAIT_OBJECT_0 {
        return; // the new version is running fine
    }
    let _ = pending.child.kill();
    let _ = pending.child.wait();
    let Some(p) = paths() else { return };
    let _ = std::fs::remove_file(&p.bad);
    let _ = std::fs::rename(&p.exe, &p.bad);
    if std::fs::rename(&p.old, &p.exe).is_err() {
        crate::config::log_error("update rollback failed: previous version could not be restored");
        return;
    }
    let _ = std::fs::write(skip_file(), &pending.tag);
    crate::config::log_error(&format!(
        "update to {} did not start properly; rolled back to v{CURRENT}",
        pending.tag
    ));
    let _ = std::process::Command::new(&p.exe).spawn();
}

/// Minimal HTTPS GET. Follows redirects (GitHub asset downloads redirect to a CDN).
fn http_get(url: &str, header: &str) -> Result<Vec<u8>, String> {
    let rest = url.strip_prefix("https://").ok_or("only https URLs are supported")?;
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let err = |what: &str| format!("{what} failed: {}", windows::core::Error::from_thread());

    struct Handle(*mut core::ffi::c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }
    let check = |h: *mut core::ffi::c_void, what: &str| if h.is_null() { Err(err(what)) } else { Ok(Handle(h)) };

    unsafe {
        let session = check(
            WinHttpOpen(
                w!("HeadsetSwitcher-updater"),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            ),
            "WinHttpOpen",
        )?;
        let connect = check(
            WinHttpConnect(session.0, &HSTRING::from(host), INTERNET_DEFAULT_HTTPS_PORT, 0),
            "connect",
        )?;
        let request = check(
            WinHttpOpenRequest(
                connect.0,
                w!("GET"),
                &HSTRING::from(if path.is_empty() { "/" } else { path }),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            ),
            "open request",
        )?;
        let headers: Vec<u16> = header.encode_utf16().collect();
        WinHttpAddRequestHeaders(request.0, &headers, WINHTTP_ADDREQ_FLAG_ADD).map_err(|e| e.to_string())?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(|e| format!("request failed: {e}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|e| format!("no response: {e}"))?;

        let mut status = 0u32;
        let mut len = 4u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast()),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(|e| e.to_string())?;
        if status != 200 {
            return Err(format!("HTTP {status} from {host}"));
        }

        let mut body = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let mut n = 0u32;
            WinHttpReadData(request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n)
                .map_err(|e| format!("download failed: {e}"))?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&buf[..n as usize]);
            if body.len() > 64 * 1024 * 1024 {
                return Err("download too large".into());
            }
        }
        Ok(body)
    }
}
