# AGENTS.md — cp2077-spatial-radio

Standalone, stackable Cyberpunk 2077 radio mod (Flatscreen + VR). Rust-first; Redscript is a thin bridge only. See `CONTRIBUTING.md` for the full checklist.

## Architecture
- `crates/cvr-radio`: pure-Rust engine (sources, 3D car/door/wall DSP, XAudio2 output). Unit-tested.
- `crates/red4ext-abi`: RED4ext ABI bindings.
- `crates/red4ext-plugin`: cdylib `cp2077_spatial_radio.dll`; registers `SpatialRadio*` natives (`natives.rs`), glass/car queries (`vehicle_glass.rs`).
- `r6/scripts/CP2077SpatialRadio/spatial_radio.reds`: 30 Hz tick, occlusion rays, radio popup hooks.
- Config: `config/radio.example.json` (personal `radio*.json` is gitignored).

## Commands
- `cargo test -p cvr-radio`
- `cargo clippy -p cvr-radio --tests -- -D warnings`
- `cargo check --target x86_64-pc-windows-msvc --workspace` (needs `rustup target add x86_64-pc-windows-msvc`)
- Windows build/deploy/launch/revert: CPVR Dev Console (`C:\CP2077_VR_Tools\CPVR_DevTool.vbs`).

## Rules
- Every change must be checked in Flatscreen AND VR.
- Stay in Rust; no CET/RadioExt dependency; no PRs to cyberpunk-vr-port.
- Never embed or spoof first-party TIDAL credentials or copy AGPL code. Never commit tokens or personal configs.
- Any Wwise bridge (deferred, VEX-66/67) needs signature validation, parameter-only calls, an AKRESULT kill-switch and a config toggle.

## Known pitfalls
- Redscript popup hooks (`VehicleRadioPopupGameController`, `RadioStationListItemController`, etc.) use UNVERIFIED field/method names. On compile failure check `r6\logs\redscript.log`.
- Windows `SetMute` zeroes loopback capture; full 3D for live apps needs `capture_device`.

## Roadmap
Linear project "cp2077-spatial-radio" (team VEX): VEX-57 live validation, VEX-59..62 DSP features, VEX-64 per-app routing.
