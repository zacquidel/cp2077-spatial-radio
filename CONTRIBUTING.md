# Contributing & Verification Methodology

## Core Engineering Principles

1. **Stay in Rust:** All audio decoding, 3D spatial math, multi-band DSP, entity inspection, and Windows WASAPI/SMTC/XAudio2 integration live in native Rust (`crates/cvr-radio` & `crates/red4ext-plugin`) for zero-GC, low-latency game performance. Redscript (`r6/scripts/`) is kept strictly as a thin UI & engine-query bridge.
2. **Standalone & Stackable:** Never take a hard dependency on `cyberpunkvrport.dll`, CET, or RadioExt. The plugin must load cleanly as an independent RED4ext addon on top of stock Cyberpunk 2077 or CyberpunkVRPort.
3. **Clean-Break Fail-Safety:** Any optional engine hook (such as a future Wwise vanilla-radio bridge) must validate byte signatures uniquely at startup, use parameter-only APIs, and disarm cleanly on game updates without crashes or audio distortion.

## Mandatory Flatscreen + VR Compatibility Checklist

Every feature or release must be verified on **both** targets before closing a milestone:

### 1. Automated Rust Checks (CI & Local)
- `cargo clippy --tests -- -D warnings`
- `cargo test` (pure-Rust spatial solver, 3-band DSP sine-wave tests, local folder scanner, manifest/auth tests)
- `cargo build --release --target x86_64-pc-windows-msvc -p cp2077-spatial-radio`

### 2. Flatscreen Verification
- [ ] Loads cleanly via RED4ext with zero Redscript compilation errors (without CyberpunkVRPort installed).
- [ ] Camera basis (`GetActiveCameraWorldTransform`) pans stereo accurately when turning the mouse left/right inside and outside a vehicle.
- [ ] Radioport / Car Radio popup (`Z` / `R`) lists custom stations cleanly and swaps with vanilla stations without dual playback.
- [ ] Pause/resume, car-exit handoff, per-side broken glass, wall occlusion, and 3-band bass-through-doors behave identically.

### 3. VR Verification (Stacked on CyberpunkVRPort)
- [ ] Stacks cleanly alongside `cyberpunkvrport.dll` with zero symbol/RTTI collisions or performance regression (FrameGen off).
- [ ] HMD head rotation inside a car rotates left/right door speakers front-to-back naturally.
- [ ] Radioport shortcut (`left stick + right stick left`) and VR input remain responsive with no dual playback.
- [ ] Exiting a vehicle keeps custom radio playing from the car speakers without vanilla Pocket Radio overriding it.
- [ ] Clean shutdown & WASAPI volume restore on game exit.
