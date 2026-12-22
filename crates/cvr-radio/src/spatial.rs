//! Pure-Rust 3D spatial radio solver:
//! - Inside a vehicle: dual world-locked door speakers (left & right doors) rendered
//!   through a full 2×2 XAudio2 stereo matrix `[LL, RL, LR, RR]` so rotating your
//!   head 90° places the passenger speaker in front of you and the driver speaker
//!   behind you.
//! - Outside a vehicle: full 3D stereo panning with crossfeed, realistic inverse-power
//!   distance attenuation, closed-door cabin wall attenuation (-11 dB + 750 Hz LPF),
//!   and open-door release (+10 dB louder + 6500 Hz LPF).
//! - Radioport: clean head-locked stereo.

use crate::config::SpatialConfig;

/// Operating mode of the in-game radio receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(i32)]
pub enum RadioMode {
    #[default]
    Off = 0,
    /// Head-locked Radioport (clean full-bandwidth stereo).
    Radioport = 1,
    /// Seated inside a vehicle cabin (world-locked left/right door speakers).
    VehicleInside = 2,
    /// Outside a vehicle playing the radio (3D panned, distance-attenuated, door-muffled).
    VehicleOutside = 3,
    /// World radio emitter (apartment, shop, street boombox: 3D panned + distance-attenuated).
    WorldRadio = 4,
}

impl RadioMode {
    pub fn from_i32(v: i32) -> Self {
        match v {
            1 => Self::Radioport,
            2 => Self::VehicleInside,
            3 => Self::VehicleOutside,
            4 => Self::WorldRadio,
            _ => Self::Off,
        }
    }
}

/// 3D vector in Cyberpunk world space (meters).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl core::ops::Add for Vec3 {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self::new(self.x + other.x, self.y + other.y, self.z + other.z)
    }
}

impl core::ops::Sub for Vec3 {
    type Output = Self;

    fn sub(self, other: Self) -> Self {
        Self::new(self.x - other.x, self.y - other.y, self.z - other.z)
    }
}

impl Vec3 {
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub fn scale(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }

    pub fn dot(self, other: Self) -> f32 {
        self.x * other.x + self.y * other.y + self.z * other.z
    }

    pub fn length(self) -> f32 {
        self.dot(self).sqrt()
    }

    pub fn normalized(self) -> Self {
        let len = self.length();
        if len > 1e-5 {
            Self::new(self.x / len, self.y / len, self.z / len)
        } else {
            Self::default()
        }
    }
}

/// Bitmask constants for directional vehicle openings (doors and broken/open windows).
pub const SIDE_LEFT: u8 = 1 << 0;
pub const SIDE_RIGHT: u8 = 1 << 1;
pub const SIDE_FRONT: u8 = 1 << 2;
pub const SIDE_BACK: u8 = 1 << 3;
pub const SIDE_ALL: u8 = SIDE_LEFT | SIDE_RIGHT | SIDE_FRONT | SIDE_BACK;

/// Per-frame snapshot pushed from the game (Redscript / `cvr-ffi`).
#[derive(Debug, Clone, Copy, Default)]
pub struct SpatialInput {
    pub mode: RadioMode,
    pub listener_pos: Vec3,
    pub listener_forward: Vec3,
    pub listener_right: Vec3,
    pub emitter_pos: Vec3,
    /// Vehicle / emitter world forward vector (used for in-cabin left/right door speakers).
    pub emitter_forward: Vec3,
    /// Vehicle / emitter world right vector (used for in-cabin left/right door speakers).
    pub emitter_right: Vec3,
    pub door_open: bool,
    /// Per-side bitmask (`SIDE_LEFT | SIDE_RIGHT | SIDE_FRONT | SIDE_BACK`) of open/detached doors.
    /// If 0 while `door_open` is true, treated as `SIDE_ALL`.
    pub door_open_mask: u8,
    /// True when any car window/windshield is broken or rolled down.
    pub broken_glass: bool,
    /// Per-side bitmask (`SIDE_LEFT | SIDE_RIGHT | SIDE_FRONT | SIDE_BACK`) of broken/open windows.
    /// If 0 while `broken_glass` is true, treated as `SIDE_ALL`.
    pub broken_glass_mask: u8,
    /// Static world wall/object occlusion between listener and emitter (`0.0` = clear LOS, `1.0` = solid wall).
    pub occlusion: f32,
    pub dialogue_ducked: bool,
    pub game_paused: bool,
    pub game_radio_volume: f32,
}

/// Target DSP parameters applied to the streaming XAudio2 voice.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpatialParams {
    /// Overall gain multiplier (0.0..=2.0).
    pub volume: f32,
    /// Full 2×2 XAudio2 output matrix in row-major destination order:
    /// `[LL, RL, LR, RR]` where:
    /// - `out_L = matrix[0] * in_L + matrix[1] * in_R`
    /// - `out_R = matrix[2] * in_L + matrix[3] * in_R`
    pub matrix: [f32; 4],
    /// Independent 3-band material-transmission gains `[bass (<220Hz), mid (220-2200Hz), high (>2200Hz)]`.
    /// Lets bass travel through closed car doors and concrete walls much more clearly than mids/highs.
    pub band_gains: [f32; 3],
    /// Auxiliary XAudio2 low-pass filter cutoff frequency in Hz (20_000.0 = bypass/wide open).
    pub lpf_hz: f32,
}

impl Default for SpatialParams {
    fn default() -> Self {
        Self {
            volume: 0.0,
            matrix: [1.0, 0.0, 0.0, 1.0],
            band_gains: [1.0, 1.0, 1.0],
            lpf_hz: 20_000.0,
        }
    }
}

impl SpatialParams {
    /// Perceived scalar volume (0.0..=2.0) combining `volume` and `band_gains`
    /// for scalar-only sinks like zero-setup WASAPI `ISimpleAudioVolume`.
    pub fn effective_scalar_volume(&self) -> f32 {
        let band_weight =
            0.35 * self.band_gains[0] + 0.45 * self.band_gains[1] + 0.20 * self.band_gains[2];
        (self.volume * band_weight).clamp(0.0, 2.0)
    }
}

/// Compute equal-power stereo ear gains `(left_ear, right_ear)` for a single
/// point source at `dir` relative to the listener's `(fwd, right)` basis.
/// `bleed` controls cross-ear ambient bleed (lower = sharper directionality).
fn pan_point_source_with_bleed(
    dir: Vec3,
    listener_fwd: Vec3,
    listener_right: Vec3,
    bleed: f32,
    rear_depth: f32,
) -> (f32, f32) {
    let right_dot = dir.dot(listener_right).clamp(-1.0, 1.0);
    let front_dot = dir.dot(listener_fwd).clamp(-1.0, 1.0);

    let pan = 0.5 * (right_dot + 1.0); // 0 = hard left, 0.5 = center, 1 = hard right
    let angle = pan * core::f32::consts::FRAC_PI_2;
    let rear_shadow = if front_dot < 0.0 {
        1.0 + rear_depth * front_dot
    } else {
        1.0
    };

    let direct = 1.0 - bleed;
    let l = (angle.cos() * direct + bleed) * rear_shadow;
    let r = (angle.sin() * direct + bleed) * rear_shadow;
    (l.clamp(bleed * 0.5, 1.0), r.clamp(bleed * 0.5, 1.0))
}

fn pan_point_source(dir: Vec3, listener_fwd: Vec3, listener_right: Vec3) -> (f32, f32) {
    pan_point_source_with_bleed(dir, listener_fwd, listener_right, 0.12, 0.30)
}

/// Compute target 3D spatial parameters for the current frame.
pub fn solve_spatial(input: &SpatialInput, cfg: &SpatialConfig, station_vol: f32) -> SpatialParams {
    if input.mode == RadioMode::Off || input.game_paused {
        return SpatialParams::default();
    }

    let base_vol = (cfg.master_volume * station_vol * input.game_radio_volume.clamp(0.0, 2.0))
        .clamp(0.0, 2.0);
    let duck = if input.dialogue_ducked {
        cfg.dialogue_duck_gain.clamp(0.0, 1.0)
    } else {
        1.0
    };

    let l_fwd = input.listener_forward.normalized();
    let l_right = input.listener_right.normalized();

    match input.mode {
        RadioMode::Off => SpatialParams::default(),
        RadioMode::Radioport => SpatialParams {
            volume: base_vol * duck,
            matrix: [1.0, 0.0, 0.0, 1.0],
            band_gains: [1.0, 1.0, 1.0],
            lpf_hz: 20_000.0,
        },
        RadioMode::VehicleInside => {
            // World-locked stereo door speakers inside the car cabin!
            // If emitter_right is provided, place left & right speakers on the two doors
            // so rotating your head 90° puts one door speaker in front of you and the other behind.
            let e_right = input.emitter_right.normalized();
            let e_fwd = input.emitter_forward.normalized();
            let matrix = if e_right.length() > 0.5 && l_right.length() > 0.5 {
                let left_spk = input.emitter_pos - e_right.scale(0.75) + e_fwd.scale(0.30);
                let right_spk = input.emitter_pos + e_right.scale(0.75) + e_fwd.scale(0.30);

                let dir_l = (left_spk - input.listener_pos).normalized();
                let dir_r = (right_spk - input.listener_pos).normalized();

                let (ll, lr) = pan_point_source(dir_l, l_fwd, l_right);
                let (rl, rr) = pan_point_source(dir_r, l_fwd, l_right);
                // Scale slightly so center-panned stereo sums cleanly without clipping.
                let norm = 0.85;
                [ll * norm, rl * norm, lr * norm, rr * norm]
            } else {
                [1.0, 0.0, 0.0, 1.0]
            };

            SpatialParams {
                volume: base_vol * duck,
                matrix,
                band_gains: [1.0, 1.0, 1.0],
                lpf_hz: 20_000.0,
            }
        }
        RadioMode::VehicleOutside | RadioMode::WorldRadio => {
            let delta = input.emitter_pos - input.listener_pos;
            let dist = delta.length();
            let atten = distance_attenuation(dist, cfg.reference_distance_m, cfg.max_distance_m);

            let (door_exp, glass_exp) = if input.mode == RadioMode::VehicleOutside {
                let d_mask = if input.door_open_mask != 0 {
                    input.door_open_mask
                } else if input.door_open {
                    SIDE_ALL
                } else {
                    0
                };
                let g_mask = if input.broken_glass_mask != 0 {
                    input.broken_glass_mask
                } else if input.broken_glass {
                    SIDE_ALL
                } else {
                    0
                };
                let to_listener = (input.listener_pos - input.emitter_pos).normalized();
                let e_right = input.emitter_right.normalized();
                let e_fwd = input.emitter_forward.normalized();
                let has_basis = e_right.length() > 0.5 && e_fwd.length() > 0.5;
                let (lx, ly) = if has_basis {
                    (to_listener.dot(e_right), to_listener.dot(e_fwd))
                } else {
                    (0.0, 0.0)
                };
                (
                    side_exposure(d_mask, lx, ly, has_basis, 0.16),
                    side_exposure(g_mask, lx, ly, has_basis, 0.08),
                )
            } else {
                (1.0, 0.0)
            };

            let openness = door_exp.max(glass_exp * 0.90).clamp(0.0, 1.0);
            let occ = input.occlusion.clamp(0.0, 1.0);

            // Open doors & broken glass on the listener's side project sound much more
            // directionally than a sealed cabin wall; a solid wall in between diffuses panning.
            let bleed = (0.14 - 0.10 * openness + 0.18 * occ).clamp(0.04, 0.32);
            let rear_depth = 0.22 + 0.14 * openness * (1.0 - occ);

            let dir = delta.normalized();
            let (ear_l, ear_r) = if l_right.length() > 0.5 {
                pan_point_source_with_bleed(dir, l_fwd, l_right, bleed, rear_depth)
            } else {
                (0.75, 0.75)
            };

            // Equal-power mono collapse (FRAC_1_SQRT_2) into the 3D world emitter so we
            // don't lose 6 dB when summing stereo L+R from the car's direction.
            let mono = core::f32::consts::FRAC_1_SQRT_2;
            let matrix = [ear_l * mono, ear_l * mono, ear_r * mono, ear_r * mono];

            // Physical 3-band material transmission [bass (<220Hz), mid (220-2200Hz), high (>2200Hz)]:
            // - Sealed car door: bass passes strongly (0.88), mids damped (0.42), highs blocked (0.16)
            // - Broken glass side: nearly full-range ([0.96, 0.90, 0.85])
            // - Open door / motorcycle: wide open ([1.00, 1.00, 1.00])
            let cabin_bands = if input.mode == RadioMode::VehicleOutside {
                const SEALED: [f32; 3] = [0.88, 0.42, 0.16];
                const BROKEN: [f32; 3] = [0.96, 0.90, 0.85];
                const OPEN: [f32; 3] = [1.00, 1.00, 1.00];
                let mut b = [0.0f32; 3];
                for i in 0..3 {
                    let from_door = SEALED[i] + (OPEN[i] - SEALED[i]) * door_exp;
                    let from_glass = SEALED[i] + (BROKEN[i] - SEALED[i]) * glass_exp;
                    b[i] = from_door.max(from_glass);
                }
                b
            } else {
                [1.0, 1.0, 1.0]
            };

            // Static wall/object occlusion: bass still punches through concrete (0.55),
            // while mids (0.15) and highs (0.03) are heavily absorbed.
            const WALL_TRANS: [f32; 3] = [0.55, 0.15, 0.03];
            let dist_t = ((dist - cfg.reference_distance_m)
                / (cfg.max_distance_m - cfg.reference_distance_m).max(1.0))
            .clamp(0.0, 1.0);
            let front_dot = dir.dot(l_fwd).clamp(-1.0, 1.0);
            let rear_high = if front_dot < 0.0 {
                1.0 + 0.25 * front_dot
            } else {
                1.0
            };

            // Distance air absorption affects highs most, mids slightly, bass almost not at all.
            let air: [f32; 3] = [1.0, 1.0 - 0.10 * dist_t, (1.0 - 0.30 * dist_t) * rear_high];
            let mut band_gains = [0.0f32; 3];
            for i in 0..3 {
                let occ_mult = 1.0 - (1.0 - WALL_TRANS[i]) * occ;
                band_gains[i] = (cabin_bands[i] * occ_mult * air[i]).clamp(0.0, 1.25);
            }

            // Auxiliary XAudio2 LPF tracks overall high-frequency clarity smoothly (mostly
            // wide-open when clear so the 3-band DSP controls the exact bass/mid/high balance).
            let closed_lpf = cfg.closed_door_lpf_hz.max(1800.0);
            let open_lpf = cfg.open_door_lpf_hz.max(14_000.0);
            let glass_lpf = 12_000.0f32.min(open_lpf);
            let lpf_from_door = closed_lpf * (open_lpf / closed_lpf).powf(door_exp);
            let lpf_from_glass = closed_lpf * (glass_lpf / closed_lpf).powf(glass_exp);
            let unoccluded_lpf = lpf_from_door.max(lpf_from_glass);
            let wall_lpf = 900.0f32;
            let lpf_hz = if occ > 0.0 && unoccluded_lpf > wall_lpf {
                (unoccluded_lpf * (wall_lpf / unoccluded_lpf).powf(occ)).clamp(600.0, 20_000.0)
            } else {
                unoccluded_lpf.clamp(1200.0, 20_000.0)
            };

            SpatialParams {
                volume: (base_vol * duck * atten).clamp(0.0, 2.0),
                matrix,
                band_gains,
                lpf_hz,
            }
        }
    }
}

/// Zero-latency 3-band complementary stereo transmission filter (`<220 Hz`, `220–2200 Hz`, `>2200 Hz`).
///
/// Uses two 1-pole low-pass filters per channel whose bands sum identically to the input
/// (`low + mid + high == x`), guaranteeing zero phase-cancellation notches and a bit-transparent
/// bypass whenever `band_gains` are all `1.0`.
#[derive(Debug, Clone)]
pub struct ThreeBandFilter {
    a_low: f32,
    a_mid: f32,
    low_state: [f32; 2],
    mid_state: [f32; 2],
    cur_gains: [f32; 3],
}

impl ThreeBandFilter {
    pub fn new(sample_rate: u32) -> Self {
        let sr = (sample_rate.max(8_000)) as f32;
        let a_low = 1.0 - (-2.0 * core::f32::consts::PI * 220.0 / sr).exp();
        let a_mid = 1.0 - (-2.0 * core::f32::consts::PI * 2_200.0 / sr).exp();
        Self {
            a_low,
            a_mid,
            low_state: [0.0; 2],
            mid_state: [0.0; 2],
            cur_gains: [1.0, 1.0, 1.0],
        }
    }

    /// Process interleaved stereo `i16` PCM in-place, ramping smoothly from the previous
    /// chunk's `band_gains` to `target_gains` to prevent zipper noise.
    pub fn process_interleaved_i16(&mut self, buf: &mut [i16], target_gains: [f32; 3]) {
        let frames = buf.len() / 2;
        if frames == 0 {
            return;
        }
        let unity_cur = self.cur_gains.iter().all(|&g| (g - 1.0).abs() < 1e-4);
        let unity_tgt = target_gains.iter().all(|&g| (g - 1.0).abs() < 1e-4);

        let inv_frames = 1.0 / (frames as f32);
        let step = [
            (target_gains[0] - self.cur_gains[0]) * inv_frames,
            (target_gains[1] - self.cur_gains[1]) * inv_frames,
            (target_gains[2] - self.cur_gains[2]) * inv_frames,
        ];
        let mut g = self.cur_gains;

        for f in 0..frames {
            g[0] += step[0];
            g[1] += step[1];
            g[2] += step[2];

            for ch in 0..2 {
                let idx = f * 2 + ch;
                let x = f32::from(buf[idx]);
                self.low_state[ch] += self.a_low * (x - self.low_state[ch]);
                self.mid_state[ch] += self.a_mid * (x - self.mid_state[ch]);

                if !(unity_cur && unity_tgt) {
                    let low = self.low_state[ch];
                    let mid = self.mid_state[ch] - low;
                    let high = x - self.mid_state[ch];
                    let y = low * g[0] + mid * g[1] + high * g[2];
                    buf[idx] = y.clamp(-32768.0, 32767.0) as i16;
                }
            }
        }
        self.cur_gains = target_gains;
    }
}

/// Directional exposure (0.0..=1.0) from open sides (`mask`) toward a listener at car-local `(lx, ly)`.
fn side_exposure(mask: u8, lx: f32, ly: f32, has_basis: bool, wrap_floor: f32) -> f32 {
    if mask == 0 {
        return 0.0;
    }
    if !has_basis || mask == SIDE_ALL {
        return 1.0;
    }
    let mut best = wrap_floor;
    if mask & SIDE_LEFT != 0 {
        best = best.max((-lx).clamp(0.0, 1.0).powf(0.85));
    }
    if mask & SIDE_RIGHT != 0 {
        best = best.max(lx.clamp(0.0, 1.0).powf(0.85));
    }
    if mask & SIDE_FRONT != 0 {
        best = best.max(ly.clamp(0.0, 1.0).powf(0.85));
    }
    if mask & SIDE_BACK != 0 {
        best = best.max((-ly).clamp(0.0, 1.0).powf(0.85));
    }
    best.clamp(0.0, 1.0)
}

/// Natural inverse-distance rolloff (`(ref_d / dist) * (1 - t^2)`) clamped to 0 at `max_dist`.
pub fn distance_attenuation(dist: f32, ref_dist: f32, max_dist: f32) -> f32 {
    let ref_d = ref_dist.max(0.25);
    let max_d = max_dist.max(ref_d + 1.0);
    if dist <= ref_d {
        return 1.0;
    }
    if dist >= max_d {
        return 0.0;
    }
    let inv = ref_d / dist;
    let t = (dist - ref_d) / (max_d - ref_d);
    let fade = 1.0 - t * t;
    (inv * fade).clamp(0.0, 1.0)
}

/// Exponential smoother preventing pops when doors open/close or menus open.
#[derive(Debug, Clone, Copy, Default)]
pub struct SpatialSmoother {
    current: SpatialParams,
}

impl SpatialSmoother {
    pub fn step(&mut self, target: SpatialParams, dt_secs: f32) -> SpatialParams {
        let dt = dt_secs.clamp(0.001, 0.25);
        // ~60 ms time constant for smooth, responsive transitions.
        let alpha = 1.0 - (-dt / 0.06).exp();
        self.current.volume += (target.volume - self.current.volume) * alpha;
        for i in 0..4 {
            self.current.matrix[i] += (target.matrix[i] - self.current.matrix[i]) * alpha;
        }
        for i in 0..3 {
            self.current.band_gains[i] += (target.band_gains[i] - self.current.band_gains[i]) * alpha;
        }
        self.current.lpf_hz += (target.lpf_hz - self.current.lpf_hz) * alpha;
        self.current
    }
}

/// Convert cutoff frequency in Hz to XAudio2's `XAUDIO2_FILTER_PARAMETERS.Frequency`
/// (`2 * sin(pi * cutoff / sample_rate)` clamped to `[0.01, 1.0]`).
pub fn hz_to_xaudio2_freq(hz: f32, sample_rate: u32) -> f32 {
    if sample_rate == 0 || hz >= (sample_rate as f32 * 0.45) {
        return 1.0;
    }
    let ratio = (hz.max(80.0) / sample_rate as f32).clamp(0.001, 0.49);
    (2.0 * (core::f32::consts::PI * ratio).sin()).clamp(0.01, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vehicle_outside_door_open_is_louder_brighter_and_pans_right() {
        let cfg = SpatialConfig::default();
        let closed = SpatialInput {
            mode: RadioMode::VehicleOutside,
            listener_pos: Vec3::new(0.0, 0.0, 0.0),
            listener_forward: Vec3::new(0.0, 1.0, 0.0),
            listener_right: Vec3::new(1.0, 0.0, 0.0),
            emitter_pos: Vec3::new(4.0, 0.0, 0.0), // 4m to the right
            door_open: false,
            dialogue_ducked: false,
            game_paused: false,
            game_radio_volume: 1.0,
            ..Default::default()
        };
        let mut broken = closed;
        broken.broken_glass = true;
        let mut open = closed;
        open.door_open = true;

        let p_closed = solve_spatial(&closed, &cfg, 1.0);
        let p_broken = solve_spatial(&broken, &cfg, 1.0);
        let p_open = solve_spatial(&open, &cfg, 1.0);

        // Sealed cabin passes bass strongly while damping mids & highs; broken glass and
        // open door restore mids/highs and increase effective perceived loudness.
        assert!(p_closed.band_gains[0] > 0.80, "bass should pass through closed door");
        assert!(p_closed.band_gains[0] > p_closed.band_gains[1] * 1.8);
        assert!(p_closed.band_gains[1] > p_closed.band_gains[2] * 2.0);
        assert!(p_broken.effective_scalar_volume() > p_closed.effective_scalar_volume() * 1.5);
        assert!(p_broken.band_gains[2] > p_closed.band_gains[2] * 4.0);
        assert!(p_open.effective_scalar_volume() > p_broken.effective_scalar_volume());
        assert!(p_open.lpf_hz > p_closed.lpf_hz * 5.0);
        // Car on the right -> right ear output (matrix[2], matrix[3]) > left ear output (matrix[0], matrix[1])
        assert!(p_closed.matrix[2] > p_closed.matrix[0]);
        assert!(p_closed.matrix[3] > p_closed.matrix[1]);
        // Broken glass is more directional (higher right/left ear ratio) than sealed cabin
        let ratio_closed = p_closed.matrix[2] / p_closed.matrix[0];
        let ratio_broken = p_broken.matrix[2] / p_broken.matrix[0];
        assert!(ratio_broken > ratio_closed * 1.5);
    }

    #[test]
    fn vehicle_inside_head_turn_90_deg_rotates_door_speakers_front_and_back() {
        let cfg = SpatialConfig::default();
        // Car facing +Y, right is +X. Driver sits slightly left of car center.
        let looking_forward = SpatialInput {
            mode: RadioMode::VehicleInside,
            listener_pos: Vec3::new(-0.3, 0.0, 0.0),
            listener_forward: Vec3::new(0.0, 1.0, 0.0),
            listener_right: Vec3::new(1.0, 0.0, 0.0),
            emitter_pos: Vec3::new(0.0, 0.0, 0.0),
            emitter_forward: Vec3::new(0.0, 1.0, 0.0),
            emitter_right: Vec3::new(1.0, 0.0, 0.0),
            game_radio_volume: 1.0,
            ..Default::default()
        };
        let p_fwd = solve_spatial(&looking_forward, &cfg, 1.0);
        // Facing forward: left speaker mostly in left ear (LL > LR), right speaker mostly in right ear (RR > RL)
        assert!(p_fwd.matrix[0] > p_fwd.matrix[2]);
        assert!(p_fwd.matrix[3] > p_fwd.matrix[1]);

        // Rotate head 90° right toward the passenger door: head_fwd = +X, head_right = -Y
        let looking_passenger = SpatialInput {
            listener_forward: Vec3::new(1.0, 0.0, 0.0),
            listener_right: Vec3::new(0.0, -1.0, 0.0),
            ..looking_forward
        };
        let p_pass = solve_spatial(&looking_passenger, &cfg, 1.0);
        // Right door speaker (in front of face) is louder than left door speaker (behind head)
        let right_spk_energy = p_pass.matrix[1] + p_pass.matrix[3];
        let left_spk_energy = p_pass.matrix[0] + p_pass.matrix[2];
        assert!(right_spk_energy > left_spk_energy);
    }

    #[test]
    fn dialogue_ducking_and_pause_mute_work() {
        let cfg = SpatialConfig::default();
        let mut input = SpatialInput {
            mode: RadioMode::Radioport,
            game_radio_volume: 1.0,
            ..Default::default()
        };
        let normal = solve_spatial(&input, &cfg, 1.0);
        assert!((normal.volume - 1.0).abs() < 1e-4);

        input.dialogue_ducked = true;
        let ducked = solve_spatial(&input, &cfg, 1.0);
        assert!((ducked.volume - cfg.dialogue_duck_gain).abs() < 1e-4);

        input.game_paused = true;
        let paused = solve_spatial(&input, &cfg, 1.0);
        assert_eq!(paused.volume, 0.0);
    }

    #[test]
    fn single_broken_window_is_directional_per_side() {
        let cfg = SpatialConfig::default();
        // Car at origin facing +Y, right = +X. Only driver's (LEFT) window is broken.
        let base = SpatialInput {
            mode: RadioMode::VehicleOutside,
            emitter_pos: Vec3::new(0.0, 0.0, 0.0),
            emitter_forward: Vec3::new(0.0, 1.0, 0.0),
            emitter_right: Vec3::new(1.0, 0.0, 0.0),
            broken_glass: true,
            broken_glass_mask: SIDE_LEFT,
            game_radio_volume: 1.0,
            ..Default::default()
        };
        // Standing on the LEFT (driver) side facing the car (+X):
        let on_broken_side = solve_spatial(
            &SpatialInput {
                listener_pos: Vec3::new(-3.0, 0.0, 0.0),
                listener_forward: Vec3::new(1.0, 0.0, 0.0),
                listener_right: Vec3::new(0.0, -1.0, 0.0),
                ..base
            },
            &cfg,
            1.0,
        );
        // Standing on the RIGHT (passenger) intact side facing the car (-X):
        let on_intact_side = solve_spatial(
            &SpatialInput {
                listener_pos: Vec3::new(3.0, 0.0, 0.0),
                listener_forward: Vec3::new(-1.0, 0.0, 0.0),
                listener_right: Vec3::new(0.0, 1.0, 0.0),
                ..base
            },
            &cfg,
            1.0,
        );

        assert!(
            on_broken_side.lpf_hz > 9_000.0,
            "broken side should be wide open, got {} Hz",
            on_broken_side.lpf_hz
        );
        assert!(
            on_intact_side.lpf_hz < 2_500.0,
            "intact opposite side should stay muffled, got {} Hz",
            on_intact_side.lpf_hz
        );
        assert!(on_broken_side.band_gains[2] > on_intact_side.band_gains[2] * 3.0);
        assert!(
            on_broken_side.effective_scalar_volume()
                > on_intact_side.effective_scalar_volume() * 1.45
        );
    }

    #[test]
    fn wall_occlusion_preserves_bass_more_than_mids_and_highs() {
        let cfg = SpatialConfig::default();
        let clear = SpatialInput {
            mode: RadioMode::VehicleOutside,
            listener_pos: Vec3::new(-3.0, 0.0, 0.0),
            listener_forward: Vec3::new(1.0, 0.0, 0.0),
            listener_right: Vec3::new(0.0, -1.0, 0.0),
            emitter_pos: Vec3::new(0.0, 0.0, 0.0),
            emitter_forward: Vec3::new(0.0, 1.0, 0.0),
            emitter_right: Vec3::new(1.0, 0.0, 0.0),
            door_open: true,
            door_open_mask: SIDE_LEFT,
            occlusion: 0.0,
            game_radio_volume: 1.0,
            ..Default::default()
        };
        let behind_wall = SpatialInput {
            occlusion: 1.0,
            ..clear
        };
        let p_clear = solve_spatial(&clear, &cfg, 1.0);
        let p_wall = solve_spatial(&behind_wall, &cfg, 1.0);
        // Behind a solid wall: bass still punches through (~0.55) while mids (~0.15)
        // and highs (~0.03) are heavily attenuated.
        assert!(p_wall.band_gains[0] > 0.45);
        assert!(p_wall.band_gains[0] > p_wall.band_gains[1] * 3.0);
        assert!(p_wall.band_gains[1] > p_wall.band_gains[2] * 3.5);
        assert!(p_wall.effective_scalar_volume() < p_clear.effective_scalar_volume() * 0.35);
    }

    #[test]
    fn three_band_filter_passes_bass_and_attenuates_treble_through_closed_door() {
        let sr = 48_000u32;
        let frames = 4800usize; // 100 ms
        let gen_sine = |freq: f32| -> Vec<i16> {
            let mut v = Vec::with_capacity(frames * 2);
            for i in 0..frames {
                let s = (2.0 * core::f32::consts::PI * freq * (i as f32) / (sr as f32)).sin();
                let sample = (s * 16_000.0) as i16;
                v.push(sample);
                v.push(sample);
            }
            v
        };
        let rms = |buf: &[i16]| -> f32 {
            // Skip first 20ms settling transient
            let tail = &buf[buf.len() / 5..];
            let sum: f64 = tail.iter().map(|&s| (f64::from(s)).powi(2)).sum();
            (sum / tail.len() as f64).sqrt() as f32
        };

        // 1. Unity gains = bit-transparent bypass
        let mut unity = gen_sine(1_000.0);
        let orig = unity.clone();
        let mut f_unity = ThreeBandFilter::new(sr);
        f_unity.process_interleaved_i16(&mut unity, [1.0, 1.0, 1.0]);
        assert_eq!(unity, orig);

        // 2. Closed door gains [0.88, 0.42, 0.16]: 80 Hz bass passes much stronger than 6 kHz treble
        let mut bass = gen_sine(80.0);
        let mut treble = gen_sine(6_000.0);
        let mut f_bass = ThreeBandFilter::new(sr);
        let mut f_treble = ThreeBandFilter::new(sr);
        let closed_gains = [0.88, 0.42, 0.16];
        // Prime the per-chunk gain ramp to steady state, then measure steady-state response.
        let mut prime = vec![0i16; 64];
        f_bass.process_interleaved_i16(&mut prime, closed_gains);
        f_treble.process_interleaved_i16(&mut prime, closed_gains);
        f_bass.process_interleaved_i16(&mut bass, closed_gains);
        f_treble.process_interleaved_i16(&mut treble, closed_gains);

        let bass_rms = rms(&bass);
        let treble_rms = rms(&treble);
        assert!(
            bass_rms > treble_rms * 3.0,
            "expected bass ({bass_rms}) >> treble ({treble_rms}) through closed door"
        );
    }

    #[test]
    fn distance_attenuation_rolls_off_naturally_and_reaches_zero_at_max() {
        assert_eq!(distance_attenuation(2.0, 2.5, 24.0), 1.0);
        assert_eq!(distance_attenuation(24.0, 2.5, 24.0), 0.0);
        let at_6m = distance_attenuation(6.0, 2.5, 24.0);
        assert!(at_6m > 0.35 && at_6m < 0.45, "at 6m expected ~0.40 rolloff, got {at_6m}");
        let at_12m = distance_attenuation(12.0, 2.5, 24.0);
        assert!(at_12m > 0.12 && at_12m < 0.22, "at 12m expected ~0.17 rolloff, got {at_12m}");
    }
}
