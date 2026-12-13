#![windows_subsystem = "windows"]

mod audio;
mod config;
mod headset;
mod tray;

use headset::{Headset, State};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AllocConsole, AttachConsole};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::{HSTRING, w};

const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Consecutive confirmed "off" readings needed before switching to speakers.
const OFF_CONFIRMATIONS: u32 = 2;
const RUN_KEY: windows::core::PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("--test") => test_mode(),
        Some("--install") => cli(install()),
        Some("--uninstall") => cli(uninstall()),
        _ => run(),
    }
}

/// Background mode: no window or console, just a tray icon.
fn run() {
    if !single_instance() {
        return;
    }
    std::panic::set_hook(Box::new(|info| config::log_error(&format!("panic: {info}"))));
    // The tray owns the main thread (message loop); detection runs on a worker.
    tray::run(|notifier| {
        std::thread::spawn(move || background(notifier));
    });
}

fn background(tray: tray::Notifier) {
    audio::init_com();
    let cfg = config::load();
    let mut headset = Headset::new();
    let mut applied = State::Unknown; // state we last switched audio for
    let mut shown = State::Unknown; // state shown in the tray
    let mut offs = 0;

    loop {
        let step = catch_unwind(AssertUnwindSafe(|| {
            let state = headset.read_state(POLL_INTERVAL);
            if let Some(e) = headset.last_error.take() {
                config::log_error(&e);
            }
            let target = match state {
                State::On => {
                    offs = 0;
                    State::On
                }
                State::Off => {
                    offs += 1;
                    if offs < OFF_CONFIRMATIONS {
                        return;
                    }
                    State::Off
                }
                State::Unknown => return, // never treated as "off"
            };
            if target != shown {
                tray.set(target);
                shown = target;
            }
            // Switch only on a state change, so manual changes are left alone.
            if target != applied {
                match switch_audio(&cfg, target == State::On) {
                    Ok(()) => applied = target,
                    Err(e) => config::log_error(&e), // retried on the next reading
                }
            }
        }));
        if step.is_err() {
            headset = Headset::new();
            std::thread::sleep(POLL_INTERVAL);
        }
    }
}

fn switch_audio(cfg: &config::Config, headset_on: bool) -> Result<(), String> {
    let devices = audio::playback_devices().map_err(|e| format!("audio enumeration failed: {e}"))?;
    let headset = audio::find(&devices, &cfg.headset, None);
    let (wanted, target) = if headset_on {
        (&cfg.headset, headset)
    } else {
        (&cfg.speakers, audio::find(&devices, &cfg.speakers, headset.map(|h| h.id.as_str())))
    };
    let target = target.ok_or_else(|| format!("playback device not found: \"{wanted}\""))?;
    audio::set_default(&target.id).map_err(|e| format!("cannot set default to \"{}\": {e}", target.name))
}

/// `--test`: print the headset state every 2 seconds in a console window.
fn test_mode() {
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
            let _ = AllocConsole();
        }
    }
    audio::init_com();
    let cfg = config::load();
    println!("Config: {}", config::dir().join("config.toml").display());
    if let Ok(devices) = audio::playback_devices() {
        let headset = audio::find(&devices, &cfg.headset, None);
        let speakers = audio::find(&devices, &cfg.speakers, headset.map(|h| h.id.as_str()));
        let name = |d: Option<&audio::Endpoint>| d.map_or("<not found>".into(), |d| d.name.clone());
        println!("Headset endpoint:  {}", name(headset));
        println!("Speakers endpoint: {}", name(speakers));
    }
    println!("Polling every {}s. Close this window or press Ctrl+C to stop.\n", POLL_INTERVAL.as_secs());
    let mut headset = Headset::new();
    loop {
        let state = headset.read_state(POLL_INTERVAL);
        match (state, headset.last_error.take()) {
            (State::On, _) => println!("ON"),
            (State::Off, _) => println!("OFF"),
            (State::Unknown, Some(e)) => println!("UNKNOWN ({e})"),
            (State::Unknown, None) => println!("UNKNOWN (no reply)"),
        }
    }
}

fn single_instance() -> bool {
    unsafe {
        // The handle is intentionally never closed: it lives as long as the process.
        match CreateMutexW(None, true, w!("Local\\HeadsetSwitcher.SingleInstance")) {
            Ok(_) => GetLastError() != ERROR_ALREADY_EXISTS,
            Err(_) => true,
        }
    }
}

fn install() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let value: Vec<u16> = format!("\"{}\"", exe.display()).encode_utf16().chain(Some(0)).collect();
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            &HSTRING::from(config::APP_NAME),
            REG_SZ.0,
            Some(value.as_ptr().cast()),
            (value.len() * 2) as u32,
        )
        .ok()
        .map_err(|e| format!("registry write failed: {e}"))?;
    }
    let _ = std::process::Command::new(&exe).spawn();
    Ok(format!("Installed: {} now runs at sign-in (and has been started).", exe.display()))
}

fn uninstall() -> Result<String, String> {
    unsafe {
        RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, &HSTRING::from(config::APP_NAME))
            .ok()
            .map_err(|e| format!("registry delete failed: {e}"))?;
    }
    Ok("Removed from startup. End the running instance in Task Manager if needed.".into())
}

fn cli(result: Result<String, String>) {
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
    match result {
        Ok(msg) => println!("{msg}"),
        Err(msg) => {
            eprintln!("{msg}");
            std::process::exit(1);
        }
    }
}
