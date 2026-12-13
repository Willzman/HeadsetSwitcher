# HeadsetSwitcher

A tiny Windows background app that moves the default playback device to your
speakers when a **Logitech G PRO X 2 LIGHTSPEED** headset turns off (or
auto-sleeps), and back to the headset when it turns on. There's no window or
notification, just a tray icon: a blue headset while audio goes to the headset,
and grey bookshelf speakers otherwise. A dimmed headset means the USB dongle
isn't connected. Hover over the icon for the current state.

Right-click the tray icon for:

- **Open settings**: opens `config.toml` in Notepad. Changes apply as soon as you save.
- **Start with Windows**: a checkmark shows it's on. It's turned on automatically the first time you run the app.
- **Check for updates**: checks for a newer version and installs it now.
- **Exit**: quits the app.

The app also updates itself. About a minute after it starts, and then every 12
hours, it checks this repo's [latest release](https://github.com/Willzman/HeadsetSwitcher/releases/latest).
If there's a newer version, it downloads the `.exe`, replaces itself in place and
restarts. To turn this off, set `auto_update = false` in `config.toml`.

If a new version doesn't start properly (it has to report back within 45 s), the
app puts the previous version back, restarts it, notes this in `error.log`, and
skips that release in automatic checks. **Check for updates** still offers it.

## How detection works (ported from HeadsetControl)

Source: [Sapd/HeadsetControl](https://github.com/Sapd/HeadsetControl),
`lib/devices/logitech_gpro_x2_lightspeed.hpp` and
`lib/devices/protocols/logitech_centurion_protocol.hpp` (commit `00b1173`, Dec 2026).

The PRO X 2 does **not** use classic HID++ for this. It uses Logitech's
"Centurion" protocol: the dongle has a *bridge* feature, and headset features
sit behind it.

| Item | Value |
|---|---|
| Vendor / product ID | `0x046d` / `0x0af7` |
| HID interface | usage page `0xffa0`, usage `0x0001` (fallback: interface 3) |
| Frame | 64 bytes: `51 <len> <flags=00> <payload…>` with `len = payload length + 1` |
| Request payload | `<feature index> <function \| software id 0x01> <params…>` |
| Reply payload | same two header bytes echoed, then data |
| Error payload | `FF <feature index> <function \| sw id> …` |

The app only uses two requests, both answered by the **dongle** itself:

1. **Find the bridge**: `Root.getFeature(0x0003)`. It sends `51 05 00 00 01 00 03` and gets back `00 01 <bridge index> …`. The bridge index is 3 on this device, but the app looks it up rather than hard-coding it.
2. **Bridge status**: it sends `51 03 00 <bridge> 01` and gets back `<bridge> 01 03 e8 00 NN 01`. `NN` is the number of connected headsets: `01` means on and `00` means off. HeadsetControl runs exactly this check (`probeOfflineAfterFailure`) when it decides to report the battery as "unavailable".

The dongle also sends **unsolicited power events** with the payload
`<bridge> 00 00 <0|1>` when the headset powers off or on. The app listens for
these between polls, so it reacts within moments. If no event arrives, it polls
the bridge status every 2 s.

I didn't port the battery query itself (`CenturionBatterySoc 0x0104`, sent
through the bridge). When the headset is off, that query can't be answered, and
HeadsetControl falls back to the bridge status check above to report
"unavailable". Asking the bridge directly gives the same on/off answer. It's one
short request to the dongle and never wakes the headset. No battery level is
ever read, shown or logged.

### Coexisting with G HUB / Halo Battery

- The device is opened in shared mode (`FILE_SHARE_READ | FILE_SHARE_WRITE`) and never exclusively.
- Each reply has to match our request's feature index and function/software-ID byte. Everything else is ignored, including other apps' replies, bridge ACKs and garbled frames.
- A timeout, a rejection or a malformed reply counts as **unknown** and is never read as "off".
- Speakers are selected only after **2 consecutive** confirmed "off" readings. The headset is selected on the **first** confirmed "on".

## Behaviour

- The app changes the default device only when the headset state changes, so you can still pick a device by hand in between. When the app starts, it applies the current state once.
- It sets the default for all three roles (Console, Multimedia, Communications), using the undocumented `IPolicyConfig` interface.
- Only one instance runs at a time (named mutex `Local\HeadsetSwitcher.SingleInstance`).
- It recovers from the dongle being unplugged and replugged, devices disappearing, and sleep/resume. The HID handle is reopened after errors, or after 5 unanswered polls in a row.
- Files live in `%APPDATA%\HeadsetSwitcher\`:
  - `config.toml` is created on first run:
    ```toml
    headset = "PRO X 2"
    speakers = "Speakers (Realtek(R) Audio)"   # first other active playback device
    auto_update = true
    ```
    Each value can be an endpoint ID or part of the device name (case-insensitive). If `speakers` is empty, the app uses the first active device that isn't the headset. Changes are picked up automatically when you save, and the matching device is applied again. If the file has an error, the previous settings stay in effect and the error goes to `error.log`.
  - `error.log` records errors only, and the same message is never written twice in a row. It's reset once it passes 512 KB.

## Download

Prebuilt `headset-switcher.exe` (Windows x64):
[Releases](https://github.com/Willzman/HeadsetSwitcher/releases/latest).
Every push is also built by GitHub Actions, and the `.exe` is attached to each run as an artifact.
To publish a new release, bump `version` in `Cargo.toml` and merge to `main`.

## Build from source

Requirements (on Windows 10/11 x64):

1. **Rust**: install from <https://rustup.rs> and accept the default `x86_64-pc-windows-msvc` toolchain.
2. **MSVC build tools**: "Build Tools for Visual Studio" with the **Desktop development with C++** workload. That includes the MSVC linker and the Windows SDK. rustup offers to install them if they're missing.

No C compiler is needed beyond that, because hidapi uses its pure-Rust Windows backend.

```bash
cargo build --release
```

The executable is `target\release\headset-switcher.exe`. Copy it somewhere permanent, for example `%LOCALAPPDATA%\HeadsetSwitcher\`, before you install it.

## Usage

Check detection first:

```bash
headset-switcher.exe --test
```

This prints `ON` / `OFF` (or `UNKNOWN (reason)`) every 2 seconds, plus the
headset and speaker endpoints it resolved from the config. Turn the headset off
and on to watch it change. Press Ctrl+C to stop. Because this is a windowless
app, your shell prompt may come back right away and the output will print under it.

The tray menu's **Start with Windows** item manages startup. It writes
`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`. The same thing is
available from the command line. This adds the app to startup and starts it now:

```bash
headset-switcher.exe --install
```

Remove it from startup:

```bash
headset-switcher.exe --uninstall
```

To stop it, right-click the tray icon and choose **Exit**, or end `headset-switcher.exe` in Task Manager.

## Code layout

| File | Purpose |
|---|---|
| `src/headset/protocol.rs` | Frame building and reply parsing (pure, unit-tested) |
| `src/headset/mod.rs` | hidapi device handling, request/reply matching, events |
| `src/audio.rs` | Core Audio enumeration, `IPolicyConfig::SetDefaultEndpoint` |
| `src/config.rs` | `config.toml` and `error.log` |
| `src/tray.rs` | Tray icon and menu (hidden window + message loop), re-adds the icon if Explorer restarts |
| `src/startup.rs` | Start with Windows (HKCU Run key) |
| `src/update.rs` | Self-update from GitHub Releases over WinHTTP, with health check and rollback |
| `assets/*.ico` | Tray icons (`headset.ico`, `speakers.ico`, `missing.ico`); `headset.ico` is also the .exe icon (`build.rs`) |
| `src/main.rs` | Background loop, debounce, `--test` / `--install` / `--uninstall`, single instance |
