# CP2077 Spatial Radio (`cp2077-spatial-radio`)

A **standalone, stackable, pure-Rust** 3D spatial music radio mod for **Cyberpunk 2077** — designed from the ground up to work identically on **Flatscreen** and **CyberpunkVRPort (VR)** with zero dependency on RadioExt, CET, or `cyberpunkvrport.dll`.

## Features

- **100% Native Rust Audio & DSP Engine (`crates/cvr-radio` + `crates/red4ext-plugin`):**
  - **Local Folder Shuffle (`local_folder`):** Recursively scans any local directory (`.flac`, `.mp3`, `.m4a`, `.aac`, `.wav`), reads embedded tags / filenames, and streams lossless 48 kHz PCM directly from disk via `symphonia` into XAudio2.
  - **Live Desktop Player Bridge (`desktop_app`):** Connects to running desktop players (`TIDAL.exe`, `Spotify.exe`, `AppleMusic.exe`, etc.) via Windows WASAPI + SMTC (live **Now Playing** + **Prev / Pause / Play / Next**), with optional `capture_device` support (VB-Cable or unused HDMI output) for full 3D XAudio2 spatialization.
  - **World-Locked Car Door Speakers:** Inside a vehicle, stereo projects from left/right car door speakers via a 2×2 XAudio2 output matrix — turning your head 90° rotates the speakers front-to-back.
  - **Per-Side Broken Glass & Open Door Acoustics:** Pure-Rust entity component scanner classifies shattered windows, windshields, rolled-down windows, and open/detached doors per car side (`LEFT` / `RIGHT` / `FRONT` / `BACK`). Motorcycles automatically play open-air.
  - **4-Ray Static World Occlusion:** 10 Hz `"Static"` collision raycasts detect pillars, corners, and concrete walls between you and the car.
  - **3-Band Material-Transmission DSP (`< 220 Hz` / `220–2200 Hz` / `> 2200 Hz`):** Zero-latency complementary crossover in Rust lets bass travel through closed car doors and concrete walls while damping mids and blocking highs.

## Building (Pure Rust)

```powershell
# Unit tests & lints (Linux or Windows)
cargo clippy --tests -- -D warnings
cargo test

# Windows Release RED4ext DLL
cargo build --release --target x86_64-pc-windows-msvc -p cp2077-spatial-radio
```

Output DLL: `target/x86_64-pc-windows-msvc/release/cp2077_spatial_radio.dll`

## Installation (Drop-in RED4ext Addon)

1. Copy `cp2077_spatial_radio.dll` to `<GameRoot>\red4ext\plugins\CP2077SpatialRadio\cp2077_spatial_radio.dll`.
2. Copy `config\radio.example.json` to `<GameRoot>\red4ext\plugins\CP2077SpatialRadio\config\radio.json` and edit your stations.
3. Copy `r6\scripts\CP2077SpatialRadio\spatial_radio.reds` to `<GameRoot>\r6\scripts\CP2077SpatialRadio\spatial_radio.reds`.

## Flatscreen & VR Compatibility Methodology

See [CONTRIBUTING.md](CONTRIBUTING.md) for the mandatory **Flatscreen + VR compatibility verification checklist** required for every change.

## License

MIT — see [LICENSE](LICENSE).
