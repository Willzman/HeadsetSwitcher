//! Notification-area icon: headset while audio goes to the headset, speakers
//! otherwise, dimmed headset when the dongle is missing. Right-click menu:
//! Open settings, Start with Windows, Check for updates, Exit.

use crate::headset::State;
use crate::{config, startup, update};
use std::sync::atomic::{AtomicIsize, AtomicU8, AtomicU32, Ordering::Relaxed};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::Shell::{NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

const WM_TRAY: u32 = WM_APP + 1;
const WM_STATE: u32 = WM_APP + 2;
const WM_QUIT_APP: u32 = WM_APP + 3;
const ID_EXIT: usize = 1;
const ID_STARTUP: usize = 2;
const ID_UPDATE: usize = 3;
const ID_SETTINGS: usize = 4;
const CODE_MISSING: usize = 3;

static HEADSET_ICO: &[u8] = include_bytes!("../assets/headset.ico");
static SPEAKERS_ICO: &[u8] = include_bytes!("../assets/speakers.ico");
static MISSING_ICO: &[u8] = include_bytes!("../assets/missing.ico");

static STATE: AtomicU8 = AtomicU8::new(0);
static ICON_ON: AtomicIsize = AtomicIsize::new(0);
static ICON_OFF: AtomicIsize = AtomicIsize::new(0);
static ICON_MISSING: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// Handle the worker thread uses to update the icon. Cheap to copy, thread-safe.
#[derive(Clone, Copy)]
pub struct Notifier(isize);

impl Notifier {
    pub fn set(&self, state: State) {
        self.post(WM_STATE, code(state));
    }

    /// Show that the dongle is not connected.
    pub fn set_missing(&self) {
        self.post(WM_STATE, CODE_MISSING);
    }

    /// Remove the icon and exit the app (used after an update was installed).
    pub fn quit(&self) {
        if self.0 == 0 {
            crate::exit_app();
        }
        self.post(WM_QUIT_APP, 0);
    }

    fn post(&self, msg: u32, wparam: usize) {
        if self.0 != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(self.0 as _)), msg, WPARAM(wparam), LPARAM(0));
            }
        }
    }
}

fn code(s: State) -> usize {
    match s {
        State::Unknown => 0,
        State::On => 1,
        State::Off => 2,
    }
}

/// Create the tray icon, call `start` with a notifier, then run the message
/// loop until Exit is chosen. If the tray cannot be created, `start` still
/// runs (with a no-op notifier) and this blocks forever.
pub fn run(start: impl FnOnce(Notifier)) {
    let hwnd = unsafe { create_window() };
    start(Notifier(hwnd.map_or(0, |h| h.0 as isize)));
    let Some(hwnd) = hwnd else {
        loop {
            std::thread::park();
        }
    };
    unsafe {
        add_icon(hwnd);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = Shell_NotifyIconW(NIM_DELETE, &base(hwnd));
    }
}

unsafe fn create_window() -> Option<HWND> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let size = GetSystemMetrics(SM_CXSMICON).max(16);
        ICON_ON.store(load_icon(HEADSET_ICO, size), Relaxed);
        ICON_OFF.store(load_icon(SPEAKERS_ICO, size), Relaxed);
        ICON_MISSING.store(load_icon(MISSING_ICO, size), Relaxed);
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Relaxed);

        let instance = GetModuleHandleW(None).ok()?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            lpszClassName: w!("HeadsetSwitcherTray"),
            ..Default::default()
        };
        RegisterClassW(&class);
        // A hidden top-level window (not message-only) so it receives the
        // "TaskbarCreated" broadcast when Explorer restarts.
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("HeadsetSwitcherTray"),
            w!("HeadsetSwitcher"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .ok()
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_STATE => {
                STATE.store(wparam.0 as u8, Relaxed);
                let mut nid = base(hwnd);
                fill(&mut nid);
                let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
                LRESULT(0)
            }
            WM_QUIT_APP => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            WM_TRAY => {
                let event = lparam.0 as u32;
                if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
                    show_menu(hwnd);
                }
                LRESULT(0)
            }
            m if m == TASKBAR_CREATED.load(Relaxed) && m != 0 => {
                add_icon(hwnd); // Explorer restarted: our icon is gone, add it again.
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

unsafe fn show_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let title = HSTRING::from(format!("HeadsetSwitcher v{}", update::current_version()));
        let checked = if startup::is_enabled() { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &title);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, ID_SETTINGS, w!("Open settings"));
        let _ = AppendMenuW(menu, MF_STRING | checked, ID_STARTUP, w!("Start with Windows"));
        let _ = AppendMenuW(menu, MF_STRING, ID_UPDATE, w!("Check for updates"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, ID_EXIT, w!("Exit"));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd); // required so the menu closes when clicking elsewhere
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, None, hwnd, None);
        let _ = DestroyMenu(menu);
        match cmd.0 as usize {
            ID_EXIT => PostQuitMessage(0),
            ID_STARTUP => {
                let result = if checked == MF_CHECKED { startup::disable() } else { startup::enable() };
                if let Err(e) = result {
                    message(&e);
                }
            }
            ID_SETTINGS => {
                // Notepad: .toml often has no associated app. Saved changes are picked up automatically.
                let _ = std::process::Command::new("notepad.exe").arg(config::path()).spawn();
            }
            ID_UPDATE => {
                let notifier = Notifier(hwnd.0 as isize);
                std::thread::spawn(move || match update::check(true) {
                    Ok(update::Outcome::UpToDate) => {
                        message(&format!("You have the latest version (v{}).", update::current_version()))
                    }
                    Ok(update::Outcome::Restarting) => notifier.quit(),
                    Err(e) => message(&format!("Update check failed: {e}")),
                });
            }
            _ => {}
        }
    }
}

fn message(text: &str) {
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), w!("HeadsetSwitcher"), MB_OK | MB_ICONINFORMATION);
    }
}

fn base(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    }
}

/// Fill icon + tooltip for the current state.
fn fill(nid: &mut NOTIFYICONDATAW) {
    let (icon, tip) = match STATE.load(Relaxed) {
        1 => (&ICON_ON, "HeadsetSwitcher: headset on"),
        2 => (&ICON_OFF, "HeadsetSwitcher: headset off, using speakers"),
        3 => (&ICON_MISSING, "HeadsetSwitcher: PRO X 2 dongle not found"),
        _ => (&ICON_OFF, "HeadsetSwitcher: waiting for headset"),
    };
    nid.uFlags |= NIF_ICON | NIF_TIP;
    nid.hIcon = HICON(icon.load(Relaxed) as _);
    for (dst, src) in nid.szTip.iter_mut().zip(tip.encode_utf16().chain(Some(0))) {
        *dst = src;
    }
}

unsafe fn add_icon(hwnd: HWND) {
    let mut nid = base(hwnd);
    nid.uFlags = NIF_MESSAGE;
    nid.uCallbackMessage = WM_TRAY;
    fill(&mut nid);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

/// Pick the best image from an .ico file (smallest that is >= `size`, else the
/// largest) and create an HICON from it. Returns 0 on failure.
fn load_icon(ico: &[u8], size: i32) -> isize {
    let u16_at = |i: usize| ico.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
    let u32_at = |i: usize| ico.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let count = u16_at(4).unwrap_or(0);
    let entries = (0..count).filter_map(|i| {
        let e = 6 + i * 16;
        let w = match *ico.get(e)? as i32 {
            0 => 256,
            w => w,
        };
        Some((w, u32_at(e + 8)?, u32_at(e + 12)?))
    });
    let best = entries.fold(None, |best: Option<(i32, usize, usize)>, cur| match best {
        None => Some(cur),
        Some(b) => {
            let better = if b.0 >= size { cur.0 >= size && cur.0 < b.0 } else { cur.0 > b.0 };
            Some(if better { cur } else { b })
        }
    });
    let Some((_, len, off)) = best else { return 0 };
    let Some(data) = ico.get(off..off + len) else { return 0 };
    unsafe {
        CreateIconFromResourceEx(data, true, 0x0003_0000, size, size, LR_DEFAULTCOLOR)
            .map_or(0, |h| h.0 as isize)
    }
}
