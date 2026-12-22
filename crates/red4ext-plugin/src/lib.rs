//! Standalone RED4ext plugin entry point for `cp2077-spatial-radio`.
//!
//! Zero dependency on CyberpunkVRPort — works identically on Flatscreen and VR
//! Cyberpunk 2077 builds as a drop-in RED4ext plugin (`red4ext/plugins/CP2077SpatialRadio/`).

mod natives;
mod vehicle_glass;

use red4ext_abi::api::{self, PluginHandle, PluginInfo, Sdk};
use red4ext_abi::wide;
use std::path::PathBuf;
use std::sync::OnceLock;

const VERSION_MAJOR: u8 = 0;
const VERSION_MINOR: u16 = 1;
const VERSION_PATCH: u32 = 0;

static PLUGIN_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Directory containing `cp2077_spatial_radio.dll` (resolved via `GetModuleFileNameW`).
pub(crate) fn plugin_dir() -> PathBuf {
    PLUGIN_DIR
        .get()
        .cloned()
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(windows)]
fn resolve_module_dir(handle: PluginHandle) -> Option<PathBuf> {
    use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
    let mut buf = vec![0u16; 1024];
    // SAFETY: `handle` is the HMODULE passed by RED4ext to `Main`.
    let len = unsafe { GetModuleFileNameW(handle, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let path = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
    path.parent().map(PathBuf::from)
}

#[cfg(not(windows))]
fn resolve_module_dir(_handle: PluginHandle) -> Option<PathBuf> {
    None
}

unsafe fn load(handle: PluginHandle, _sdk: *const Sdk) -> bool {
    if let Some(dir) = resolve_module_dir(handle) {
        let _ = PLUGIN_DIR.set(dir);
    }
    natives::install_rtti_callbacks();
    true
}

unsafe fn unload() {
    natives::shutdown();
}

#[no_mangle]
pub unsafe extern "C" fn Main(handle: PluginHandle, reason: u8, sdk: *const Sdk) -> bool {
    match reason {
        0 => unsafe { load(handle, sdk) },
        1 => {
            unsafe { unload() };
            true
        }
        _ => true,
    }
}

#[no_mangle]
pub unsafe extern "C" fn Query(info: *mut PluginInfo) {
    // SAFETY: RED4ext passes a writable PluginInfo pointer.
    let Some(info) = (unsafe { info.as_mut() }) else {
        return;
    };
    info.name = wide!("CP2077 Spatial Radio").as_ptr();
    info.author = wide!("zacquidel").as_ptr();
    info.version = api::SemVer::new(VERSION_MAJOR, VERSION_MINOR, VERSION_PATCH);
    info.runtime = api::RUNTIME_INDEPENDENT;
    info.sdk = api::SDK_VERSION_COMPAT_0_5_0;
}

#[no_mangle]
pub extern "C" fn Supports() -> u32 {
    api::API_VERSION_1_COMPAT_0
}
