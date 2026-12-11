# LarpCity VR (`larp-vr`) — Standalone PCVR Mod for GTA VI on PC

A standalone PCVR (**OpenXR 1.0 + DirectX 12**) stereoscopic VR mod for GTA VI on PC, rebased on **[VODKA (`skuza-oss/vodka` v0.5.5)](https://github.com/skuza-oss/vodka)** / **[LarpCity (`larp`)](https://github.com/larpcity/larp)** and inspired by **[VIVR (`thenayr/vivr`)](https://github.com/thenayr/vivr)**.

> **No game files are included.** Supply your own Xbox Series GTA VI dump (`game_scarlett_master.exe` + dump assets). Everything else — `larp.exe`, DirectX 12 Agility SDK, all 4 NVIDIA-signed DLSS DLLs (SR, RR, FG, DLSS 5 NR), AMD FSR 3.1.6, and replacement shaders — is bundled in the standalone release zip.

---

## Quick Start (Standalone — Only the GTA VI Dump Needed)

1. Start your PCVR runtime (**SteamVR**, **Virtual Desktop / VDXR**, **Meta/Oculus**, etc.) and connect your headset.
2. Download and extract **`larp-vr-v0.9.0-standalone-win64.zip`** from the [Releases](../../releases) page to any writable folder (you do **not** need to install LarpCity/VODKA or download DLSS DLLs separately).
3. Double-click **`Launch-VR.cmd`** (or drag and drop your GTA VI `Game` folder onto it).
   - If placed next to your `Game\` folder, it launches immediately.
   - Otherwise, paste the path to your `Game` folder (or `game_scarlett_master.exe`) once — `Launch-VR.cmd` saves it automatically to `game_path.txt` and `%LOCALAPPDATA%\larp\game_path.txt` for 1-click launches going forward.

### Optional: Updating an Existing LarpCity/VODKA Folder
- Double-click **`Install-Over-LarpCity.cmd`** (or drag your existing folder onto it) to update `larp.exe`, `Launch-VR.cmd`, `D3D12\`, `dlss\`, `fsr\`, and `shader-replace\` (your original `larp.exe` is backed up to `larp.exe.bak`).
- Run **`Uninstall-VR.cmd`** to restore your backup at any time.

---

## Key Features

- **All-in-One Standalone Package** — Bundles `larp.exe`, DirectX 12 Agility SDK, NVIDIA DLSS (Super Resolution, Ray Reconstruction, Frame Generation, and DLSS 5 Neural Rendering), AMD FSR 3.1.6, and DXIL replacement shaders.
- **Updated to VODKA v0.5.5** — Includes upstream CPU/GPU optimizations, audio/pacing fixes, water halo/red smoke/RR moire fixes, warm pipeline manifest, VRAM stability improvements, and DX12 pipeline upgrades.
- **Stereoscopic PCVR (OpenXR 1.0 + D3D12)** — Supports **Synced Sequential**, **Alternating Eye (AER)**, **Depth 3D**, and **Virtual Screen** modes, with automatic live headset IPD from OpenXR and a single `FOV` slider (auto 1:1 horizontal FOV).
- **Eye-Tracked Foveated Rendering**:
  - **CheekyFoveated DLSS** — Runs DLSS (or DLAA) strictly on the eye-tracked foveal subrect with fast peripheral fill & feathering.
  - **Variable Rate Shading (VRS)** — Color-format-safe foveated VRS (skips integer Visibility Buffers and motion vectors to eliminate peripheral triangle artifacts).
  - **Post-Tonemap DLSS 5 Neural Rendering (DLSS-NR)** — Runs NVIDIA Feature 18 on the display-referred, HUDless sRGB buffer for accurate colors, sharp untouched UI, and eye-tracked foveation.
- **Smooth VR DLSS Frame Generation** — Per-eye GPU-fence-anchored pacing and bit-exact eye tagging; selecting DLSS-FG in `F10 → VR` automatically enables DLSS Frame Generation in the main Picture settings.
- **Clean Ray Tracing Off Mode** — Skips BVH/TLAS builds and binds an empty TLAS with zero stale or overlaid textures.
- **First-Person Head Tracking & Vehicle Turn Follow** — Direct 1:1 head tracking with horizon stabilization and vehicle-turn view following in first person.
- **Per-Eye DLSS-SR & Pass-1 Stereo RT Reuse** — Independent per-eye DLSS-SR temporal histories with motion-vector reprojection in Synced Sequential Stereo, plus Pass-1 RT GI/shadow/reflection reuse to stop stereo shadow jumping and boost Full RT performance.
- **OpenXR Controller Haptics & Configurable D-Pad Modifier** — Full stereo rumble forwarding to VR controllers (`F10 → VR → D-Pad Modifier` chooses between `Thumbrest`, `A + B Touch`, or `Both`).
- **HMD-Matched 1.08:1 Resolutions & Console Profile Toggle** — Dedicated 1.08:1 headset aspect-ratio ladder (default `2688×2496`), adaptive One-Euro micro-jitter smoothing, and `Xbox Series X / Series S` profile toggle.
- **VR Performance Overlay (`F9`) & Quality-of-Life** — Translucent centered VR performance HUD (with accurate Frame Gen FPS), **Time of Day** toggle (Morning / Afternoon / Evening / Night), persistent `vr_settings.ini`, and optional No-Nudity filter.

---

## Controls & Shortcuts

### Keyboard & Gamepad Shortcuts
| Action | Keyboard | Xbox / PlayStation (DualSense) |
|---|---|---|
| Open / Close **VR Settings Menu** | `F10` | `View + Menu` (`Create + Options`) or `LB + RB + View` |
| **Recenter** VR View | `F8` | `LB + RB + Y` (`L1 + R1 + Triangle`) |
| Toggle **First / Third Person** | `F7` | `F10 → VR → Camera Perspective` |
| Toggle **Performance Overlay** | `F9` | `F10 → VR → Performance Overlay` |

*(The gamepad menu chord suppresses weapon-wheel / gun draw inputs while opening the menu.)*

### VR Controller Mapping (Quest/Touch, Index, WMR, Vive)
| VR Controller Input | Gamepad Mapping |
|---|---|
| **Left / Right Thumbstick** | Left Stick / Right Stick |
| **Left / Right Stick Click** | `L3` / `R3` |
| **Left / Right Trigger** | `LT` / `RT` (analog) |
| **Left / Right Grip** | `LB` / `RB` (Radial menu switching works normally!) |
| **Right A / B** | `A` / `B` |
| **Left X / Y** | `X` / `Y` |
| **Left Menu Button** | `MENU` (Pause) |
| **Right Thumbrest (or capacitive A+B rest) + Left Stick** | **D-Pad** (Up / Down / Left / Right) |
| **Left Grip + Right Grip + X** | `VIEW` / **Toggle F10 VR Menu** |
| **Left Grip + Right Grip + Y** | **Recenter VR View** |

---

## Troubleshooting & Logs
- **VR debug log:** `%LOCALAPPDATA%\larp\vr.log`
- **Saved VR settings:** `%LOCALAPPDATA%\larp\vr_settings.ini`
- **Saved game dump path:** `game_path.txt` (next to `Launch-VR.cmd`) and `%LOCALAPPDATA%\larp\game_path.txt`
- **Custom OpenXR loader:** Set `LARP_OPENXR_LOADER` if your OpenXR runtime is not auto-detected.

---

## Building from Source

Requires Rust (configured via `rust-toolchain.toml`), Visual Studio Build Tools, and Windows SDK (`dxc.exe`).

```powershell
cargo test -p larp-gpu --lib vr::
cargo test -p larp-gpu --lib dlss::
cargo build --release -p larp
```

To package the standalone zip:
```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File vr-package\Build-Standalone-Zip.ps1 -Version v0.7.0
```

---

## Credits
- **[VODKA (`skuza-oss/vodka`)](https://github.com/skuza-oss/vodka)** & **[LarpCity (`larp`)](https://github.com/larpcity/larp)** — Xbox Series → PC compatibility layer.
- **[VIVR (`thenayr/vivr`)](https://github.com/thenayr/vivr)** — Depth-based stereo warp architecture and VR design baseline.
