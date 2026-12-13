#![windows_subsystem = "windows"]

mod audio;
mod config;
mod headset;
mod startup;
mod tray;
mod update;

use headset::{Headset, State};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AllocConsole, AttachConsole};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::w;

const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Consecutive confirmed "off" readings needed before switching to speakers.
const OFF_CONFIRMATIONS: u32 = 2;
/// First automatic update check after start, then the interval between checks.
const UPDATE_FIRST: Duration = Duration::from_secs(60);
const UPDATE_EVERY: Duration = Duration::from_secs(12 * 60 * 60);
/// Consecutive readings without the dongle before the tray shows "not found".
const MISSING_CONFIRMATIONS: u32 = 2;

/// The single-instance mutex, released by `exit_app`.
static INSTANCE_MUTEX: AtomicIsize = AtomicIsize::new(0);

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("--test") => test_mode(),
        Some("--install") => cli(install()),
        Some("--uninstall") => cli(uninstall()),
        Some("--after-update") => run(true),
        _ => run(false),
    }
}

/// Background mode: no window or console, just a tray icon.
/// `after_update`: started by the updater, so wait for the old process to exit.
fn run(after_update: bool) {
    if !single_instance(after_update) {
        return;
    }
    std::panic::set_hook(Box::new(|info| config::log_error(&format!("panic: {info}"))));
    // The tray owns the main thread (message loop); detection runs on a worker.
    tray::run(|notifier| {
        std::thread::spawn(move || background(notifier));
    });
    exit_app();
}

/// Release the single instance, let a just-installed update prove itself
/// (rolling back if needed), then exit.
pub fn exit_app() -> ! {
    let mutex = INSTANCE_MUTEX.swap(0, Relaxed);
    if mutex != 0 {
        unsafe {
            let _ = CloseHandle(HANDLE(mutex as _));
        }
    }
    update::finish_pending();
    std::process::exit(0);
}

fn background(tray: tray::Notifier) {
    audio::init_com();
    let (cfg, first_run) = config::load();
    // Start with Windows by default; when enabled, keep the registered path current.
    if (first_run || startup::is_enabled())
        && let Err(e) = startup::enable()
    {
        config::log_error(&e);
    }
    let mut cfg = cfg;
    let mut cfg_stamp = config::modified();
    update::AUTO_ENABLED.store(cfg.auto_update, Relaxed);
    std::thread::spawn(move || auto_update(tray));
    let mut headset = Headset::new();
    let mut applied = State::Unknown; // state we last switched audio for
    let mut shown = State::Unknown; // state shown in the tray
    let mut offs = 0;
    let mut missing = 0;
    let mut reported_healthy = false;

    loop {
        let step = catch_unwind(AssertUnwindSafe(|| {
            // Pick up edits to config.toml, and re-apply the audio device.
            if let Some(new) = config::reload_if_changed(&mut cfg_stamp) {
                update::AUTO_ENABLED.store(new.auto_update, Relaxed);
                cfg = new;
                applied = State::Unknown;
            }
            let state = headset.read_state(POLL_INTERVAL);
            if let Some(e) = headset.last_error.take() {
                config::log_error(&e);
            }
            if !reported_healthy {
                update::report_healthy(); // first loop done: tell the updater we work
                reported_healthy = true;
            }
            if state == State::Unknown && !headset.dongle_present() {
                missing += 1;
                if missing == MISSING_CONFIRMATIONS {
                    tray.set_missing();
                    shown = State::Unknown;
                }
                return;
            }
            missing = 0;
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

fn auto_update(tray: tray::Notifier) {
    std::thread::sleep(UPDATE_FIRST);
    update::cleanup(); // the previous version has exited by now
    loop {
        if !update::AUTO_ENABLED.load(Relaxed) {
            std::thread::sleep(UPDATE_EVERY);
            continue;
        }
        match update::check(false) {
            Ok(update::Outcome::Restarting) => tray.quit(),
            Ok(update::Outcome::UpToDate) => {}
            Err(e) => config::log_error(&format!("update check: {e}")),
        }
        std::thread::sleep(UPDATE_EVERY);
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
    let (cfg, _) = config::load();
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

fn single_instance(wait: bool) -> bool {
    // After an update, the old version may still be exiting: retry for ~10 s.
    for _ in 0..if wait { 40 } else { 1 } {
        unsafe {
            // The handle is kept until exit_app, so other instances see us running.
            match CreateMutexW(None, true, w!("Local\\HeadsetSwitcher.SingleInstance")) {
                Ok(h) if GetLastError() == ERROR_ALREADY_EXISTS => {
                    let _ = CloseHandle(h);
                }
                Ok(h) => {
                    INSTANCE_MUTEX.store(h.0 as isize, Relaxed);
                    return true;
                }
                Err(_) => return true,
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    false
}

fn install() -> Result<String, String> {
    startup::enable()?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let _ = std::process::Command::new(&exe).spawn();
    Ok(format!("Installed: {} now runs at sign-in (and has been started).", exe.display()))
}

fn uninstall() -> Result<String, String> {
    startup::disable()?;
    Ok("Removed from startup. Right-click the tray icon and choose Exit to stop it.".into())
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
