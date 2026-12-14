# VR pose export for external mods

larp-vr can publish the headset and controller poses it renders with, so a
native mod in `mods\` can drive the player's body, arms and hands from them
(full-body IK, weapons held in the hands, two-handed aiming, holsters, finger
tracking) without opening its own OpenXR session and without hooking larp-vr's
OpenXR calls.

It is off by default. Turn it on by setting `LARP_VR_POSE_EXPORT=1` before
starting `larp.exe` (for example in `Launch-VR.cmd`). When it starts,
`%LOCALAPPDATA%\larp\vr.log` shows:

```
vr: pose export on: Local\LarpVrPose1, 280 bytes, version 1
```

larp-vr only writes the block. It never reads anything back, and nothing in
the renderer changes when the export is on.

## Reading the block

Open the file mapping `Local\LarpVrPose1` read-only
(`OpenFileMappingW(FILE_MAP_READ, FALSE, L"Local\\LarpVrPose1")` then
`MapViewOfFile`). It exists from the first headset frame after the OpenXR
session starts. Check `magic`, `version` and `size` before using it.

The block is written once per headset frame by the VR thread. Read it as a
seqlock:

1. read `seq`; if it is odd, try again;
2. copy the whole block;
3. read `seq` again; use the copy only if it equals the first value.

## Layout (version 1)

Little endian, C layout, 280 bytes. Offsets in bytes.

| Offset | Type | Field | Meaning |
|---|---|---|---|
| 0 | u32 | `magic` | `"LVP1"` |
| 4 | u32 | `version` | 1 |
| 8 | u32 | `size` | 280 |
| 12 | u32 | `seq` | seqlock counter (odd while writing) |
| 16 | u64 | `frame` | headset frames published so far |
| 24 | i64 | `display_time` | OpenXR `XrTime` the poses are predicted for |
| 32 | u32 | `flags` | see below |
| 36 | u32 | reserved | 0 |
| 40 | Eye[2] | `eyes` | left, right (44 bytes each) |
| 128 | Hand[2] | `hands` | left, right (76 bytes each) |

`Pose` (28 bytes): orientation quaternion `x, y, z, w`, then position `x, y, z`.

`Eye` (44 bytes): `Pose`, then the field of view `left, right, up, down`
(OpenXR `XrFovf` angles in radians).

`Hand` (76 bytes):

| Offset | Type | Field |
|---|---|---|
| 0 | Pose | `grip` (`/user/hand/*/input/grip/pose`) |
| 28 | Pose | `aim` (`/user/hand/*/input/aim/pose`) |
| 56 | u32 | `valid`: bit 0 grip position, bit 1 grip orientation, bit 2 aim position, bit 3 aim orientation |
| 60 | u32 | `buttons`: see below |
| 64 | f32 | `trigger` (0..1) |
| 68 | f32[2] | `stick` x, y (-1..1) |

`buttons` bits: 0 A/X, 1 B/Y, 2 stick click, 3 grip (pressed past half),
4 A touch, 5 B touch (right hand), 6 menu (left hand), 7 thumbrest (right hand).

`flags` bits: 0 head orientation valid, 1 head position valid, 2 controllers
active, 3 larp-vr third-person camera on, 4 in a vehicle, 5 larp-vr's own
6DoF Motion Controls (skeletal IK) on, 6 F10 menu shown.

All poses are in larp-vr's OpenXR LOCAL reference space: metres, +X right,
+Y up, -Z forward, located at `display_time`. The head pose is the middle of
the two eyes. Recentering (F8 or the runtime) moves the LOCAL origin, so a mod
that keeps its own calibration should watch for jumps.

## Working together with larp-vr's own features

- A mod that moves the arms itself should ask the user to keep
  **F10 → VR → 6DoF Motion Controls** off (flag bit 5 tells the mod if it is on),
  so the two do not fight over the same bones.
- larp-vr still owns the picture, stereo, frame generation, the HUD plane and
  the controller-to-gamepad mapping. The export does not change any of them.
