//! RED4ext script native bindings for `cp2077-spatial-radio`.
//!
//! Registers `SpatialRadio*` global functions into Cyberpunk 2077's RTTI at
//! `PostRegisterTypes`, keeping the engine lazily initialized (zero overhead
//! unless `config/radio.json` or `config/radio_tidal.json` exists).

use core::ffi::{c_void, CStr};
use cvr_radio::{RadioEngine, RadioMode, RadioPaths, SpatialInput, Vec3};
use red4ext_abi::cstring::CString as RedString;
use red4ext_abi::function::{function_flags, GlobalFunction, NativeFn};
use red4ext_abi::handle::Handle;
use red4ext_abi::rtti::RttiSystem;
use red4ext_abi::stack::StackFrame;
use std::path::PathBuf;
use std::sync::Mutex;

static ENGINE: Mutex<Option<RadioEngine>> = Mutex::new(None);

fn config_dir() -> PathBuf {
    crate::plugin_dir().join("config")
}

fn with_engine<R>(create_if_configured: bool, f: impl FnOnce(&RadioEngine) -> R) -> Option<R> {
    let mut guard = ENGINE.lock().ok()?;
    if guard.is_none() && create_if_configured {
        let dir = config_dir();
        let paths = RadioPaths::in_dir(&dir);
        if paths.config_file.exists() || dir.join("radio.json").exists() {
            *guard = Some(RadioEngine::start_in_dir(&dir));
        }
    }
    guard.as_ref().map(f)
}

pub(crate) fn shutdown() {
    if let Ok(mut guard) = ENGINE.lock() {
        if let Some(mut engine) = guard.take() {
            engine.shutdown();
        }
    }
}

pub(crate) fn install_rtti_callbacks() {
    if let Some(rtti) = RttiSystem::get() {
        rtti.add_post_register_callback(register_natives);
    }
}

struct Param {
    ty: &'static CStr,
    name: &'static CStr,
}

const fn p(ty: &'static CStr, name: &'static CStr) -> Param {
    Param { ty, name }
}

fn register_one(
    rtti: &RttiSystem,
    name: &'static CStr,
    native: NativeFn,
    returns: Option<&'static CStr>,
    params: &[Param],
) {
    let Some(f) = GlobalFunction::create(name, name, native) else {
        return;
    };
    f.base.flags = function_flags::IS_NATIVE | function_flags::IS_STATIC;
    for param in params {
        let _ = f.base.add_param(rtti, param.ty, param.name, false, false);
    }
    if let Some(ret) = returns {
        let _ = f.base.set_return_type(rtti, ret);
    }
    // SAFETY: `f` was allocated by `GlobalFunction::create` and ownership transfers to RTTI.
    unsafe { rtti.register_function(f as *mut GlobalFunction) };
}

extern "C" fn register_natives() {
    let Some(rtti) = RttiSystem::get() else {
        return;
    };

    register_one(rtti, c"SpatialRadioIsEnabled", SpatialRadioIsEnabled, Some(c"Bool"), &[]);
    register_one(
        rtti,
        c"SpatialRadioSelectStation",
        SpatialRadioSelectStation,
        Some(c"Bool"),
        &[p(c"String", c"stationId")],
    );
    register_one(rtti, c"SpatialRadioStop", SpatialRadioStop, None, &[]);
    register_one(
        rtti,
        c"SpatialRadioCommand",
        SpatialRadioCommand,
        Some(c"Bool"),
        &[p(c"String", c"cmd")],
    );
    register_one(rtti, c"SpatialRadioStatusJson", SpatialRadioStatusJson, Some(c"String"), &[]);
    register_one(rtti, c"SpatialRadioNowPlaying", SpatialRadioNowPlaying, Some(c"String"), &[]);
    register_one(
        rtti,
        c"SpatialRadioUpdateSpatial",
        SpatialRadioUpdateSpatial,
        None,
        &[
            p(c"Int32", c"mode"),
            p(c"Vector4", c"listenerPos"),
            p(c"Vector4", c"listenerFwd"),
            p(c"Vector4", c"listenerRight"),
            p(c"Vector4", c"emitterPos"),
            p(c"Vector4", c"emitterFwd"),
            p(c"Vector4", c"emitterRight"),
            p(c"Int32", c"doorOpenMask"),
            p(c"Int32", c"brokenGlassMask"),
            p(c"Float", c"occlusion"),
            p(c"Bool", c"ducked"),
            p(c"Bool", c"paused"),
            p(c"Float", c"radioVol"),
        ],
    );
    register_one(
        rtti,
        c"SpatialRadioBrokenGlassMask",
        SpatialRadioBrokenGlassMask,
        Some(c"Int32"),
        &[
            p(c"handle:entEntity", c"vehicle"),
            p(c"Vector4", c"carPos"),
            p(c"Vector4", c"carFwd"),
            p(c"Vector4", c"carRight"),
        ],
    );
    register_one(
        rtti,
        c"SpatialRadioIsCar",
        SpatialRadioIsCar,
        Some(c"Bool"),
        &[p(c"handle:entEntity", c"vehicle")],
    );
    register_one(
        rtti,
        c"SpatialRadioStationCount",
        SpatialRadioStationCount,
        Some(c"Int32"),
        &[],
    );
    register_one(
        rtti,
        c"SpatialRadioStationId",
        SpatialRadioStationId,
        Some(c"String"),
        &[p(c"Int32", c"index")],
    );
    register_one(
        rtti,
        c"SpatialRadioStationName",
        SpatialRadioStationName,
        Some(c"String"),
        &[p(c"Int32", c"index")],
    );
    register_one(
        rtti,
        c"SpatialRadioActiveStationId",
        SpatialRadioActiveStationId,
        Some(c"String"),
        &[],
    );
}

#[allow(non_snake_case)]
unsafe extern "C" fn SpatialRadioIsEnabled(
    _ctx: *mut c_void,
    frame: *mut StackFrame,
    out: *mut c_void,
    _: i64,
) {
    if let Some(frame) = unsafe { frame.as_mut() } {
        frame.finish_params();
    }
    let enabled = with_engine(true, |e| e.is_enabled()).unwrap_or(false);
    if !out.is_null() {
        unsafe { *(out as *mut bool) = enabled };
    }
}

#[allow(non_snake_case)]
unsafe extern "C" fn SpatialRadioSelectStation(
    _ctx: *mut c_void,
    frame: *mut StackFrame,
    out: *mut c_void,
    _: i64,
) {
    let mut id_str = RedString::empty();
    if let Some(frame) = unsafe { frame.as_mut() } {
        unsafe { frame.get_parameter(&mut id_str) };
        frame.finish_params();
    }
    let ok = with_engine(true, |e| e.select_station(id_str.as_str())).unwrap_or(false);
    if !out.is_null() {
        unsafe { *(out as *mut bool) = ok };
    }
}

#[allow(non_snake_case)]
unsafe extern "C" fn SpatialRadioStop(
    _ctx: *mut c_void,
    frame: *mut StackFrame,
    _out: *mut c_void,
    _: i64,
) {
    if let Some(frame) = unsafe { frame.as_mut() } {
        frame.finish_params();
    }
    let _ = with_engine(false, |e| e.stop());
}

#[allow(non_snake_case)]
unsafe extern "C" fn SpatialRadioCommand(
    _ctx: *mut c_void,
    frame: *mut StackFrame,
    out: *mut c_void,
    _: i64,
) {
    let mut cmd = RedString::empty();
    if let Some(frame) = unsafe { frame.as_mut() } {
        unsafe { frame.get_parameter(&mut cmd) };
        frame.finish_params();
    }
    let ok = with_engine(true, |e| e.command(cmd.as_str())).unwrap_or(false);
    if !out.is_null() {
        unsafe { *(out as *mut bool) = ok };
    }
}

#[allow(non_snake_case)]
unsafe extern "C" fn SpatialRadioStatusJson(
    _ctx: *mut c_void,
    frame: *mut StackFrame,
    out: *mut c_void,
    _: i64,
) {
    if let Some(frame) = unsafe { frame.as_mut() } {
        frame.finish_params();
    }
    let json = with_engine(true, |e| e.status_json())
        .unwrap_or_else(|| r#"{"enabled":false}"#.to_string());
    if !out.is_null() {
        unsafe { RedString::assign(out as *mut RedString, &json) };
    }
}

#[allow(non_snake_case)]
unsafe extern "C" fn SpatialRadioNowPlaying(
    _ctx: *mut c_void,
    frame: *mut StackFrame,
    out: *mut c_void,
    _: i64,
) {
    if let Some(frame) = unsafe { frame.as_mut() } {
        frame.finish_params();
    }
    let label = with_engine(false, |e| e.now_playing_label()).unwrap_or_default();
    if !out.is_null() {
        unsafe { RedString::assign(out as *mut RedString, &label) };
    }
}

#[allow(non_snake_case)]
unsafe extern "C" fn SpatialRadioUpdateSpatial(
    _ctx: *mut c_void,
    frame: *mut StackFrame,
    _out: *mut c_void,
    _: i64,
) {
    let mut mode: i32 = 0;
    let mut listener_pos = [0.0f32; 4];
    let mut listener_fwd = [0.0f32; 4];
    let mut listener_right = [0.0f32; 4];
    let mut emitter_pos = [0.0f32; 4];
    let mut emitter_fwd = [0.0f32; 4];
    let mut emitter_right = [0.0f32; 4];
    let mut door_open_mask: i32 = 0;
    let mut broken_glass_mask: i32 = 0;
    let mut occlusion: f32 = 0.0;
    let mut ducked = false;
    let mut paused = false;
    let mut radio_vol: f32 = 1.0;

    if let Some(frame) = unsafe { frame.as_mut() } {
        unsafe {
            frame.get_parameter(&mut mode);
            frame.get_parameter(&mut listener_pos);
            frame.get_parameter(&mut listener_fwd);
            frame.get_parameter(&mut listener_right);
            frame.get_parameter(&mut emitter_pos);
            frame.get_parameter(&mut emitter_fwd);
            frame.get_parameter(&mut emitter_right);
            frame.get_parameter(&mut door_open_mask);
            frame.get_parameter(&mut broken_glass_mask);
            frame.get_parameter(&mut occlusion);
            frame.get_parameter(&mut ducked);
            frame.get_parameter(&mut paused);
            frame.get_parameter(&mut radio_vol);
        }
        frame.finish_params();
    }

    let d_mask = (door_open_mask.clamp(0, 15)) as u8;
    let g_mask = (broken_glass_mask.clamp(0, 15)) as u8;
    let input = SpatialInput {
        mode: RadioMode::from_i32(mode),
        listener_pos: Vec3::new(listener_pos[0], listener_pos[1], listener_pos[2]),
        listener_forward: Vec3::new(listener_fwd[0], listener_fwd[1], listener_fwd[2]),
        listener_right: Vec3::new(listener_right[0], listener_right[1], listener_right[2]),
        emitter_pos: Vec3::new(emitter_pos[0], emitter_pos[1], emitter_pos[2]),
        emitter_forward: Vec3::new(emitter_fwd[0], emitter_fwd[1], emitter_fwd[2]),
        emitter_right: Vec3::new(emitter_right[0], emitter_right[1], emitter_right[2]),
        door_open: d_mask != 0,
        door_open_mask: d_mask,
        broken_glass: g_mask != 0,
        broken_glass_mask: g_mask,
        occlusion: occlusion.clamp(0.0, 1.0),
        dialogue_ducked: ducked,
        game_paused: paused,
        game_radio_volume: radio_vol,
    };

    let _ = with_engine(false, |e| e.update_spatial(input));
}

#[allow(non_snake_case)]
unsafe extern "C" fn SpatialRadioBrokenGlassMask(
    _ctx: *mut c_void,
    frame: *mut StackFrame,
    out: *mut c_void,
    _: i64,
) {
    let mut vehicle = Handle::null();
    let mut car_pos = [0.0f32; 4];
    let mut car_fwd = [0.0f32; 4];
    let mut car_right = [0.0f32; 4];
    if let Some(frame) = unsafe { frame.as_mut() } {
        unsafe {
            frame.get_parameter(&mut vehicle);
            frame.get_parameter(&mut car_pos);
            frame.get_parameter(&mut car_fwd);
            frame.get_parameter(&mut car_right);
        }
        frame.finish_params();
    }
    let mask = crate::vehicle_glass::broken_glass_sides(
        &vehicle,
        [car_pos[0], car_pos[1], car_pos[2]],
        [car_fwd[0], car_fwd[1], car_fwd[2]],
        [car_right[0], car_right[1], car_right[2]],
    );
    if !out.is_null() {
        unsafe { *(out as *mut i32) = i32::from(mask) };
    }
}

#[allow(non_snake_case)]
unsafe extern "C" fn SpatialRadioIsCar(
    _ctx: *mut c_void,
    frame: *mut StackFrame,
    out: *mut c_void,
    _: i64,
) {
    let mut vehicle = Handle::null();
    if let Some(frame) = unsafe { frame.as_mut() } {
        unsafe { frame.get_parameter(&mut vehicle) };
        frame.finish_params();
    }
    let is_car = crate::vehicle_glass::is_car(&vehicle);
    if !out.is_null() {
        unsafe { *(out as *mut bool) = is_car };
    }
}

#[allow(non_snake_case)]
unsafe extern "C" fn SpatialRadioStationCount(
    _ctx: *mut c_void,
    frame: *mut StackFrame,
    out: *mut c_void,
    _: i64,
) {
    if let Some(frame) = unsafe { frame.as_mut() } {
        frame.finish_params();
    }
    let count = with_engine(true, |e| {
        let snap = e.status_snapshot();
        if snap.enabled {
            snap.stations.len() as i32
        } else {
            0
        }
    })
    .unwrap_or(0);
    if !out.is_null() {
        unsafe { *(out as *mut i32) = count };
    }
}

#[allow(non_snake_case)]
unsafe extern "C" fn SpatialRadioStationId(
    _ctx: *mut c_void,
    frame: *mut StackFrame,
    out: *mut c_void,
    _: i64,
) {
    let mut index: i32 = -1;
    if let Some(frame) = unsafe { frame.as_mut() } {
        unsafe { frame.get_parameter(&mut index) };
        frame.finish_params();
    }
    let id = if index >= 0 {
        with_engine(true, |e| {
            e.status_snapshot()
                .stations
                .get(index as usize)
                .map(|s| s.id.clone())
                .unwrap_or_default()
        })
        .unwrap_or_default()
    } else {
        String::new()
    };
    if !out.is_null() {
        unsafe { RedString::assign(out as *mut RedString, &id) };
    }
}

#[allow(non_snake_case)]
unsafe extern "C" fn SpatialRadioStationName(
    _ctx: *mut c_void,
    frame: *mut StackFrame,
    out: *mut c_void,
    _: i64,
) {
    let mut index: i32 = -1;
    if let Some(frame) = unsafe { frame.as_mut() } {
        unsafe { frame.get_parameter(&mut index) };
        frame.finish_params();
    }
    let name = if index >= 0 {
        with_engine(true, |e| {
            e.status_snapshot()
                .stations
                .get(index as usize)
                .map(|s| s.display_name.clone())
                .unwrap_or_default()
        })
        .unwrap_or_default()
    } else {
        String::new()
    };
    if !out.is_null() {
        unsafe { RedString::assign(out as *mut RedString, &name) };
    }
}

#[allow(non_snake_case)]
unsafe extern "C" fn SpatialRadioActiveStationId(
    _ctx: *mut c_void,
    frame: *mut StackFrame,
    out: *mut c_void,
    _: i64,
) {
    if let Some(frame) = unsafe { frame.as_mut() } {
        frame.finish_params();
    }
    let active = with_engine(false, |e| {
        e.status_snapshot().active_station_id.unwrap_or_default()
    })
    .unwrap_or_default();
    if !out.is_null() {
        unsafe { RedString::assign(out as *mut RedString, &active) };
    }
}
