//! Self-update from GitHub Releases, using WinHTTP (built into Windows).
//!
//! The new .exe is downloaded next to the running one, the running file is
//! renamed to `.old` (Windows allows renaming a running executable), the new
//! file takes its place, and it is started with `--after-update`. The caller
//! then exits; the new process waits for the single-instance mutex.

use serde::Deserialize;
use std::path::PathBuf;
use std::sync::Mutex;
use windows::Win32::Networking::WinHttp::*;
use windows::core::{HSTRING, PCWSTR, w};

const LATEST_URL: &str = "https://api.github.com/repos/Willzman/HeadsetSwitcher/releases/latest";
const ASSET_NAME: &str = "headset-switcher.exe";
const CURRENT: &str = env!("CARGO_PKG_VERSION");

pub enum Outcome {
    UpToDate,
    /// A new version was installed and started: the caller must exit now.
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

/// Check GitHub for a newer release and install it. Concurrent calls are skipped.
pub fn check() -> Result<Outcome, String> {
    static BUSY: Mutex<()> = Mutex::new(());
    let Ok(_guard) = BUSY.try_lock() else { return Ok(Outcome::UpToDate) };

    let body = http_get(LATEST_URL, "Accept: application/vnd.github+json")?;
    let release: Release = serde_json::from_slice(&body).map_err(|e| format!("bad release info: {e}"))?;
    if version(&release.tag_name) <= version(CURRENT) {
        return Ok(Outcome::UpToDate);
    }
    let asset = release
        .assets
        .iter()
        .find(|a| a.name == ASSET_NAME)
        .ok_or_else(|| format!("release {} has no {ASSET_NAME}", release.tag_name))?;
    let exe = http_get(&asset.browser_download_url, "Accept: application/octet-stream")?;
    install(&exe)?;
    Ok(Outcome::Restarting)
}

pub fn current_version() -> &'static str {
    CURRENT
}

/// Remove leftovers of a previous update (best effort).
pub fn cleanup() {
    let (_, new, old) = paths().unwrap_or_default();
    let _ = std::fs::remove_file(new);
    let _ = std::fs::remove_file(old);
}

fn version(v: &str) -> Vec<u32> {
    v.trim_start_matches('v').split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

fn paths() -> Option<(PathBuf, PathBuf, PathBuf)> {
    let exe = std::env::current_exe().ok()?;
    Some((exe.clone(), exe.with_extension("new"), exe.with_extension("old")))
}

fn install(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 100 * 1024 || !bytes.starts_with(b"MZ") {
        return Err("downloaded file is not a valid executable".into());
    }
    let (exe, new, old) = paths().ok_or("cannot locate own executable")?;
    let io = |what: &str, e: std::io::Error| format!("update failed ({what}): {e}");
    std::fs::write(&new, bytes).map_err(|e| io("write", e))?;
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&exe, &old).map_err(|e| io("rename running exe", e))?;
    if let Err(e) = std::fs::rename(&new, &exe) {
        let _ = std::fs::rename(&old, &exe);
        return Err(io("replace exe", e));
    }
    std::process::Command::new(&exe)
        .arg("--after-update")
        .spawn()
        .map_err(|e| io("start new version", e))?;
    Ok(())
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
