//! Playback endpoint enumeration (Core Audio) and default-device switching
//! through the undocumented IPolicyConfig COM interface.
#![allow(non_snake_case)] // IPolicyConfig method names mirror the COM vtable

use std::ffi::c_void;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, ERole, IMMDeviceEnumerator, MMDeviceEnumerator, eCommunications,
    eConsole, eMultimedia, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, STGM_READ,
};
use windows::core::{GUID, HRESULT, IUnknown, PCWSTR, PWSTR};
use windows_core::interface;

pub struct Endpoint {
    pub id: String,
    pub name: String,
}

pub fn init_com() {
    // S_FALSE / RPC_E_CHANGED_MODE are harmless here.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

/// All active playback endpoints.
pub fn playback_devices() -> windows::core::Result<Vec<Endpoint>> {
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let devices = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let mut out = Vec::new();
        for i in 0..devices.GetCount()? {
            let device = devices.Item(i)?;
            let id = take_pwstr(device.GetId()?);
            let name = device
                .OpenPropertyStore(STGM_READ)
                .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName))
                .map(|v| v.to_string())
                .unwrap_or_default();
            out.push(Endpoint { id, name });
        }
        Ok(out)
    }
}

unsafe fn take_pwstr(p: PWSTR) -> String {
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const c_void));
        s
    }
}

/// Pick the endpoint matching `wanted`: exact endpoint ID first, then a
/// case-insensitive substring of the friendly name. `exclude` is skipped.
pub fn find<'a>(devices: &'a [Endpoint], wanted: &str, exclude: Option<&str>) -> Option<&'a Endpoint> {
    let wanted = wanted.trim();
    let candidates = || devices.iter().filter(move |d| Some(d.id.as_str()) != exclude);
    if wanted.is_empty() {
        return candidates().next();
    }
    let lower = wanted.to_lowercase();
    candidates()
        .find(|d| d.id.eq_ignore_ascii_case(wanted))
        .or_else(|| candidates().find(|d| d.name.to_lowercase().contains(&lower)))
}

/// Make `id` the default playback device for every role.
pub fn set_default(id: &str) -> windows::core::Result<()> {
    let wide: Vec<u16> = id.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let policy: IPolicyConfig = CoCreateInstance(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL)?;
        for role in [eConsole, eMultimedia, eCommunications] {
            policy.SetDefaultEndpoint(PCWSTR(wide.as_ptr()), role).ok()?;
        }
    }
    Ok(())
}

const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

/// Undocumented IPolicyConfig (Windows 7+). Only SetDefaultEndpoint is used;
/// the preceding methods are declared to keep the vtable layout correct.
#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    fn GetMixFormat(&self, id: PCWSTR, format: *mut *mut c_void) -> HRESULT;
    fn GetDeviceFormat(&self, id: PCWSTR, default: i32, format: *mut *mut c_void) -> HRESULT;
    fn ResetDeviceFormat(&self, id: PCWSTR) -> HRESULT;
    fn SetDeviceFormat(&self, id: PCWSTR, endpoint: *mut c_void, mix: *mut c_void) -> HRESULT;
    fn GetProcessingPeriod(&self, id: PCWSTR, default: i32, def: *mut i64, min: *mut i64) -> HRESULT;
    fn SetProcessingPeriod(&self, id: PCWSTR, period: *mut i64) -> HRESULT;
    fn GetShareMode(&self, id: PCWSTR, mode: *mut c_void) -> HRESULT;
    fn SetShareMode(&self, id: PCWSTR, mode: *mut c_void) -> HRESULT;
    fn GetPropertyValue(&self, id: PCWSTR, key: *const c_void, value: *mut c_void) -> HRESULT;
    fn SetPropertyValue(&self, id: PCWSTR, key: *const c_void, value: *mut c_void) -> HRESULT;
    fn SetDefaultEndpoint(&self, id: PCWSTR, role: ERole) -> HRESULT;
    fn SetEndpointVisibility(&self, id: PCWSTR, visible: i32) -> HRESULT;
}
