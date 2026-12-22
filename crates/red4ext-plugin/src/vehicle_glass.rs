//! Pure-Rust per-side car glass & vehicle-type inspector using Cyberpunk 2077's
//! `entEntity` component list via `red4ext-abi`.

use core::ffi::c_void;
use red4ext_abi::cname::CName;
use red4ext_abi::dynarray::DynArray;
use red4ext_abi::handle::Handle;
use red4ext_abi::rtti;

const COMPONENT_NAME: usize = 0x40;
const COMPONENT_ENABLED: usize = 0x8B;
const ENTITY_COMPONENTS: usize = 0xA0;
const PLACED_PARENT: usize = 0x90;
const PLACED_WORLD: usize = 0xE0;
const MESH_CHUNKS: usize = 0x198;
const BINDING_NAME: usize = 0x68;
const HARD_SLOT: usize = 0x70;

unsafe fn at<T: Copy>(base: *const c_void, offset: usize) -> T {
    unsafe { core::ptr::read_unaligned((base as *const u8).add(offset) as *const T) }
}

fn is_a(object: *const c_void, class: &str) -> bool {
    !object.is_null()
        && unsafe { rtti::object_class(object) }
            .is_some_and(|c| c.is_a(CName::hashed(class)))
}

fn components(entity: *const c_void) -> Vec<*mut c_void> {
    // SAFETY: `entEntity::components` is a DynArray of Handle<IComponent> ([ptr, refcount]).
    unsafe { &*((entity as *const u8).add(ENTITY_COMPONENTS) as *const DynArray<[usize; 2]>) }
        .as_slice()
        .iter()
        .map(|h| h[0] as *mut c_void)
        .filter(|p| !p.is_null())
        .collect()
}

fn slot_part(name: &str) -> i32 {
    const PREFIXES: [&str; 6] = [
        "door_front_left",
        "door_front_right",
        "door_back_left",
        "door_back_right",
        "trunk",
        "hood",
    ];
    const WINDOWS: [&str; 4] = [
        "window_front_left",
        "window_front_right",
        "window_back_left",
        "window_back_right",
    ];
    let matches =
        |p: &str| name == p || (name.starts_with(p) && name.as_bytes().get(p.len()) == Some(&b'_'));
    if let Some(i) = PREFIXES.iter().position(|p| matches(p)) {
        return i as i32;
    }
    WINDOWS
        .iter()
        .position(|p| matches(p))
        .map_or(-1, |i| i as i32)
}

fn part(entity: *const c_void, mesh: *mut c_void) -> i32 {
    let all = components(entity);
    let mut current = mesh;
    for _ in 0..8 {
        if current.is_null() {
            break;
        }
        let binding = unsafe { at::<*const c_void>(current, PLACED_PARENT) };
        if binding.is_null() || !is_a(binding, "entHardTransformBinding") {
            return -1;
        }
        let (slot, bind) = unsafe { (at::<u64>(binding, HARD_SLOT), at::<u64>(binding, BINDING_NAME)) };
        let p = slot_part(CName(slot).text());
        if p >= 0 {
            return p;
        }
        current = all
            .iter()
            .copied()
            .find(|&c| {
                let cname = unsafe { at::<u64>(c, COMPONENT_NAME) };
                cname == bind && is_a(c, "entIPlacedComponent")
            })
            .unwrap_or(core::ptr::null_mut());
    }
    -1
}

/// Extract world position (x, y, z) from Cyberpunk's fixed-point `WorldTransform` (`[u32; 8]`).
fn world_transform_pos(raw: [u32; 8]) -> [f32; 3] {
    const FIXED_SCALE: f64 = 1.0 / ((1u32 << 17) as f64);
    [
        ((raw[0] as i32) as f64 * FIXED_SCALE) as f32,
        ((raw[1] as i32) as f64 * FIXED_SCALE) as f32,
        ((raw[2] as i32) as f64 * FIXED_SCALE) as f32,
    ]
}

/// True when `entity` is an enclosed car (`vehicleCarBaseObject`), false for motorcycles.
pub(crate) fn is_car(entity: &Handle) -> bool {
    let e = entity.instance;
    !e.is_null() && is_a(e, "vehicleCarBaseObject")
}

/// Per-side bitmask (`SIDE_LEFT | SIDE_RIGHT | SIDE_FRONT | SIDE_BACK`) of shattered/missing
/// cabin glass components on a car.
pub(crate) fn broken_glass_sides(
    entity: &Handle,
    car_pos: [f32; 3],
    car_fwd: [f32; 3],
    car_right: [f32; 3],
) -> u8 {
    let e = entity.instance;
    if e.is_null() || !is_a(e, "vehicleCarBaseObject") {
        return 0;
    }
    let mut mask = 0u8;
    for c in components(e) {
        if !is_a(c, "entMeshComponent") {
            continue;
        }
        let name = CName(unsafe { at::<u64>(c, COMPONENT_NAME) }).text();
        let lower = name.to_ascii_lowercase();
        let is_glass = lower.contains("window")
            || lower.contains("windshield")
            || lower.contains("glass");
        if !is_glass {
            continue;
        }
        let is_non_cabin = lower.contains("broken")
            || lower.contains("cracked")
            || lower.contains("shatter")
            || lower.contains("frame")
            || lower.contains("trim")
            || lower.contains("mirror")
            || lower.contains("light")
            || lower.contains("lamp")
            || lower.contains("decal")
            || lower.contains("fx")
            || lower.contains("shadow");
        if is_non_cabin {
            continue;
        }
        let enabled = unsafe { at::<bool>(c, COMPONENT_ENABLED) };
        let chunks = unsafe { at::<u64>(c, MESH_CHUNKS) };
        if enabled && chunks != 0 {
            continue;
        }

        let slot_idx = part(e, c);
        let mut side = match slot_idx {
            0 | 2 => cvr_radio::SIDE_LEFT,
            1 | 3 => cvr_radio::SIDE_RIGHT,
            _ => 0,
        };

        if side == 0 {
            if lower.contains("_fl")
                || lower.contains("_bl")
                || lower.contains("front_left")
                || lower.contains("back_left")
                || lower.contains("left")
            {
                side |= cvr_radio::SIDE_LEFT;
            }
            if lower.contains("_fr")
                || lower.contains("_br")
                || lower.contains("front_right")
                || lower.contains("back_right")
                || lower.contains("right")
            {
                side |= cvr_radio::SIDE_RIGHT;
            }
            if (lower.contains("windshield")
                || lower.ends_with("_f")
                || lower.contains("_f_")
                || lower.contains("front"))
                && side == 0
            {
                side |= cvr_radio::SIDE_FRONT;
            }
            if (lower.ends_with("_b")
                || lower.contains("_b_")
                || lower.contains("rear")
                || lower.contains("back"))
                && side == 0
            {
                side |= cvr_radio::SIDE_BACK;
            }
        }

        if side == 0 && is_a(c, "entIPlacedComponent") {
            let wp = world_transform_pos(unsafe { at::<[u32; 8]>(c, PLACED_WORLD) });
            let d = [wp[0] - car_pos[0], wp[1] - car_pos[1], wp[2] - car_pos[2]];
            let lx = d[0] * car_right[0] + d[1] * car_right[1] + d[2] * car_right[2];
            let ly = d[0] * car_fwd[0] + d[1] * car_fwd[1] + d[2] * car_fwd[2];
            if lx.is_finite() && ly.is_finite() && (lx.abs() > 0.1 || ly.abs() > 0.1) {
                if lx.abs() >= ly.abs() {
                    side = if lx >= 0.0 {
                        cvr_radio::SIDE_RIGHT
                    } else {
                        cvr_radio::SIDE_LEFT
                    };
                } else {
                    side = if ly >= 0.0 {
                        cvr_radio::SIDE_FRONT
                    } else {
                        cvr_radio::SIDE_BACK
                    };
                }
            }
        }

        if side == 0 {
            side = cvr_radio::SIDE_FRONT;
        }
        mask |= side;
    }
    mask
}
