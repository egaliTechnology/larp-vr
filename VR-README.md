# LarpCity VR (`larp-vr`) — PCVR Mod for GTA VI on PC

A drop-in PCVR (OpenXR 1.0 + D3D12) stereoscopic VR mod built on top of **[LarpCity (`larp`)](https://github.com/larpcity/larp)** and modeled on the PS5/PSVR2 VR mod **[VIVR (`thenayr/vivr`)](https://github.com/thenayr/vivr)**.

VR mode is completely opt-in (`LARP_VR=1`), so standard flat-screen play remains unaffected when launching `larp.exe` normally.

---

## Features

- **OpenXR 1.0 + D3D12 Stereoscopic Rendering** — Dynamically loads `openxr_loader.dll` (SteamVR, Virtual Desktop, Oculus/Meta, etc.) with zero static runtime dependencies.
- **VIVR-Baseline 3-Phase Depth-Based Stereo + SuperDepth3D-Style Edge Cleanup** — Reversed-Z disparity splatting (`CS_Splat` / `CS_Warp` / `CS_Clear`) with 3×3 foreground silhouette dilation, 5-tap background-only disocclusion inpainting, Catmull-Rom filtering, and edge-aware FidelityFX CAS sharpening.
- **Dedicated Non-Blocking VR Thread + OpenXR ATW** — Runs OpenXR on its own thread and D3D12 command queue with a 6-slot async GPU ring and interpolated OpenXR ATW pose sync (`35 ms` default, auto-trimmed when Frame Generation is off).
- **First-Person VR Head Tracking** — Defaults to First Person (`F7` to toggle), with direct 1:1 yaw/pitch injection into GTA VI's look camera, horizon-level head roll, and closed-loop horizon pitch stabilization.
- **OpenXR VR Controller Support** — Native gamepad mapping for **Meta/Oculus Touch**, **Valve Index**, **Windows Mixed Reality**, and **HTC Vive** controllers (works standalone or alongside an Xbox/PlayStation gamepad).
- **4:3 VR Resolution Presets & Live `F10 → VR` Menu** — 13 sorted 4:3 resolutions (`4096x3072` down to `1280x960`) rendered unstretched with separate HUD compositing, plus room-fixed `F10` VR settings tab and optional **3D Screen** theater modes (`Small` / `Medium` / `Large` / `IMAX`).

---

## Quick Install Over LarpCity

### Prerequisites
- An existing working **LarpCity (`larp`)** Windows installation (containing `larp.exe`, `D3D12\`, `dlss\`, `fsr\`, `shaders\replace\`).
- A PCVR headset connected with **SteamVR** (or another active OpenXR 1.0 runtime) running.

### Option A: One-Click Installer (Recommended)
1. Download and extract **`larp-vr-v0.1.0-windows-x64.zip`** from the [Releases](../../releases) page.
2. Double-click **`Install-Over-LarpCity.cmd`** (or drag and drop your existing LarpCity folder onto it).
   - Your original `larp.exe` is automatically backed up to `larp.exe.bak`.
3. Launch GTA VI in VR by dragging your `Game` folder (containing `game_scarlett_master.exe`) onto **`Launch-VR.cmd`**, or running:
   ```cmd
   Launch-VR.cmd "D:\Path\To\Game"
   ```
   *(If `Launch-VR.cmd` is placed next to a `Game\` subfolder, simply double-click it.)*

### Option B: Manual Drop-In
1. Back up `larp.exe` in your LarpCity folder.
2. Copy `larp.exe` and `Launch-VR.cmd` from the release zip into your LarpCity folder.
3. Run `Launch-VR.cmd "D:\Path\To\Game"`.

To revert to stock LarpCity at any time, run **`Uninstall-VR.cmd`** in your LarpCity folder.

---

## Controls & Shortcuts

### Keyboard & Gamepad Shortcuts
| Action | Keyboard | Xbox / PlayStation Controller |
|---|---|---|
| Open / Close **VR Settings Menu** | `F10` | `View + Menu` or `LB + RB + View` |
| **Recenter** VR View | `F8` | `LB + RB + Y` (`L1 + R1 + Triangle`) |
| Toggle **First / Third Person** | `F7` | `F10 → VR → Camera Perspective` |

### VR Controller Mapping (Quest/Touch, Index, WMR, Vive)
| VR Controller Input | Gamepad Mapping |
|---|---|
| **Left / Right Thumbstick** | Left Stick / Right Stick |
| **Left / Right Stick Click** | `L3` / `R3` |
| **Left / Right Trigger** | `LT` / `RT` (analog) |
| **Left / Right Grip** | `LB` / `RB` |
| **Right A / B** | `A` / `B` |
| **Left X / Y** | `X` / `Y` |
| **Left Menu Button** | `MENU` (Pause) |
| **Left Grip + Right Grip + Left Stick** | **D-Pad** (Up / Down / Left / Right) |
| **Left Grip + Right Grip + X** | `VIEW` / **Toggle F10 VR Menu** |
| **Left Grip + Right Grip + Y** | **Recenter VR View** |

---

## Environment Variables (Optional)

| Variable | Default | Description |
|---|---|---|
| `LARP_VR` | `0` | Set to `1` to enable PCVR mode |
| `LARP_VR_IPD` | `63.0` | Interpupillary distance in mm (`0` = flat 2D) |
| `LARP_VR_FOV_SCALE` | `1.20` | VR zoom / FOV scale (`1.00` = native) |
| `LARP_VR_HEAD_GAIN` | `1.50` | Head-to-camera turn speed multiplier |
| `LARP_VR_ATW_MS` | `35` | OpenXR ATW pose sync latency (ms) |
| `LARP_VR_SHARP` | `0.3` | Edge-aware FidelityFX CAS sharpening (`0.0`–`1.0`) |
| `LARP_VR_MAX_EYE` | `3600` | Max per-eye swapchain dimension (px) |
| `LARP_OPENXR_LOADER` | auto | Explicit path to `openxr_loader.dll` if not auto-detected |

Debug log: `%LOCALAPPDATA%\larp\vr.log`.

---

## Building from Source

Requires Rust (installed automatically via `rust-toolchain.toml`), Visual Studio Build Tools, and Windows SDK (`dxc.exe`).

```powershell
cargo test -p larp-gpu vr
cargo build --release -p larp
```

The built binary is at `target\release\larp.exe`.

---

## Credits

- **[LarpCity (`larp`)](https://github.com/larpcity/larp)** — Xbox Series → PC compatibility layer.
- **[VIVR (`thenayr/vivr`)](https://github.com/thenayr/vivr)** — Depth-based 3-phase stereo warp architecture and VR design baseline.
