//! "Start with Windows": HKCU\Software\Microsoft\Windows\CurrentVersion\Run.

use crate::config::APP_NAME;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::core::{HSTRING, PCWSTR, w};

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");

pub fn is_enabled() -> bool {
    let mut size = 0u32;
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, &HSTRING::from(APP_NAME), RRF_RT_REG_SZ, None, None, Some(&mut size))
            .is_ok()
    }
}

/// Register the current .exe path to run at sign-in (overwrites an old path).
pub fn enable() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let value: Vec<u16> = format!("\"{}\"", exe.display()).encode_utf16().chain(Some(0)).collect();
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            &HSTRING::from(APP_NAME),
            REG_SZ.0,
            Some(value.as_ptr().cast()),
            (value.len() * 2) as u32,
        )
        .ok()
        .map_err(|e| format!("cannot enable start with Windows: {e}"))
    }
}

pub fn disable() -> Result<(), String> {
    unsafe {
        RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, &HSTRING::from(APP_NAME))
            .ok()
            .map_err(|e| format!("cannot disable start with Windows: {e}"))
    }
}
