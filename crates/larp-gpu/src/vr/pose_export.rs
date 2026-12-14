//! Optional pose export for external body and IK mods.
//!
//! With `LARP_VR_POSE_EXPORT=1`, the VR thread publishes the headset and the
//! controllers once per headset frame into a named shared-memory block,
//! `Local\LarpVrPose1`. A native mod loaded from `mods\` (a full-body IK,
//! weapon-in-hand, holster or finger mod) can then read the same poses that
//! larp-vr renders with, without opening a second OpenXR session and without
//! hooking larp-vr's OpenXR calls.
//!
//! Off by default: nothing is created and nothing runs when the variable is
//! not set. larp-vr never reads the block back.
//!
//! Layout (version 1, little endian, `#[repr(C)]`, 4-byte aligned): see
//! [`PoseBlock`] and `docs/vr-pose-export.md`. All poses are in larp-vr's
//! OpenXR LOCAL reference space (metres, OpenXR axes: +X right, +Y up, -Z
//! forward), located at the frame's predicted display time.
//!
//! Readers use the sequence counter as a seqlock: read `seq`, copy the block,
//! read `seq` again; the copy is consistent when both values are equal and
//! even.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use super::openxr::{AcquiredFrame, HandPoses, VrControllerState, XrPosef};

/// `"LVP1"` read as a little-endian `u32`.
pub const MAGIC: u32 = u32::from_le_bytes(*b"LVP1");
pub const VERSION: u32 = 1;
/// Name of the file mapping (session-local namespace).
pub const MAPPING_NAME: &str = "Local\\LarpVrPose1";

/// `flags` bits.
pub const FLAG_HEAD_ORIENTATION_VALID: u32 = 1 << 0;
pub const FLAG_HEAD_POSITION_VALID: u32 = 1 << 1;
/// Controllers are tracked and the session is focused.
pub const FLAG_CONTROLLERS_ACTIVE: u32 = 1 << 2;
/// larp-vr's third-person camera is active (F7 first person off).
pub const FLAG_THIRD_PERSON: u32 = 1 << 3;
/// The player is in a vehicle.
pub const FLAG_IN_VEHICLE: u32 = 1 << 4;
/// larp-vr's own skeletal 6DoF motion controls are on (they also move the arms).
pub const FLAG_LARP_SKELETAL_IK: u32 = 1 << 5;
/// The F10 menu is shown.
pub const FLAG_MENU_SHOWN: u32 = 1 << 6;

/// `Hand::valid` bits.
pub const HAND_GRIP_POSITION_VALID: u32 = 1 << 0;
pub const HAND_GRIP_ORIENTATION_VALID: u32 = 1 << 1;
pub const HAND_AIM_POSITION_VALID: u32 = 1 << 2;
pub const HAND_AIM_ORIENTATION_VALID: u32 = 1 << 3;

/// `Hand::buttons` bits. Left hand: X, Y, stick click, menu. Right hand: A, B, stick click, thumbrest.
pub const BTN_PRIMARY: u32 = 1 << 0; // A (right) / X (left)
pub const BTN_SECONDARY: u32 = 1 << 1; // B (right) / Y (left)
pub const BTN_STICK_CLICK: u32 = 1 << 2;
pub const BTN_GRIP: u32 = 1 << 3;
pub const BTN_PRIMARY_TOUCH: u32 = 1 << 4; // right hand only
pub const BTN_SECONDARY_TOUCH: u32 = 1 << 5; // right hand only
pub const BTN_MENU: u32 = 1 << 6; // left hand only
pub const BTN_THUMBREST: u32 = 1 << 7; // right hand only

/// One pose: orientation quaternion (x, y, z, w) then position (x, y, z).
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Pose {
    pub orientation: [f32; 4],
    pub position: [f32; 3],
}

/// One eye: its pose and its field of view (OpenXR `XrFovf` angles, radians).
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Eye {
    pub pose: Pose,
    /// left, right, up, down.
    pub fov: [f32; 4],
}

/// One controller.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Hand {
    /// `/user/hand/*/input/grip/pose`.
    pub grip: Pose,
    /// `/user/hand/*/input/aim/pose`.
    pub aim: Pose,
    /// `HAND_*` bits.
    pub valid: u32,
    /// `BTN_*` bits.
    pub buttons: u32,
    pub trigger: f32,
    /// Thumbstick x, y in -1..=1.
    pub stick: [f32; 2],
}

/// The whole shared block (version 1).
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct PoseBlock {
    pub magic: u32,
    pub version: u32,
    /// Size of this struct in bytes, so readers can check the layout.
    pub size: u32,
    /// Seqlock: odd while the writer is inside, even when the block is consistent.
    pub seq: u32,
    /// Headset frames published so far.
    pub frame: u64,
    /// OpenXR `XrTime` the poses are predicted for (nanoseconds, runtime clock).
    pub display_time: i64,
    /// `FLAG_*` bits.
    pub flags: u32,
    pub reserved: u32,
    /// [left eye, right eye].
    pub eyes: [Eye; 2],
    /// [left hand, right hand].
    pub hands: [Hand; 2],
}

/// Whether the export was asked for (read once).
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_VR_POSE_EXPORT").is_ok_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "on" | "yes"
            )
        })
    })
}

fn pose(p: XrPosef) -> Pose {
    Pose {
        orientation: [
            p.orientation.x,
            p.orientation.y,
            p.orientation.z,
            p.orientation.w,
        ],
        position: [p.position.x, p.position.y, p.position.z],
    }
}

fn hand(
    grip: (XrPosef, bool, bool),
    aim: (XrPosef, bool, bool),
    buttons: u32,
    trigger: f32,
    stick: [f32; 2],
) -> Hand {
    let mut valid = 0;
    if grip.1 {
        valid |= HAND_GRIP_POSITION_VALID;
    }
    if grip.2 {
        valid |= HAND_GRIP_ORIENTATION_VALID;
    }
    if aim.1 {
        valid |= HAND_AIM_POSITION_VALID;
    }
    if aim.2 {
        valid |= HAND_AIM_ORIENTATION_VALID;
    }
    Hand {
        grip: pose(grip.0),
        aim: pose(aim.0),
        valid,
        buttons,
        trigger,
        stick,
    }
}

/// Builds the block contents for one headset frame (`seq` and `frame` are set by [`publish`]).
pub fn build(
    frame: &AcquiredFrame,
    cs: &VrControllerState,
    hands: &HandPoses,
    extra_flags: u32,
) -> PoseBlock {
    let mut flags = extra_flags;
    if frame.orientation_valid {
        flags |= FLAG_HEAD_ORIENTATION_VALID;
    }
    if frame.position_valid {
        flags |= FLAG_HEAD_POSITION_VALID;
    }
    if cs.active {
        flags |= FLAG_CONTROLLERS_ACTIVE;
    }
    let eye = |i: usize| {
        let v = &frame.views[i];
        Eye {
            pose: pose(v.pose),
            fov: [
                v.fov.angleLeft,
                v.fov.angleRight,
                v.fov.angleUp,
                v.fov.angleDown,
            ],
        }
    };
    let bit = |on: bool, b: u32| if on { b } else { 0 };
    let left_buttons = bit(cs.x, BTN_PRIMARY)
        | bit(cs.y, BTN_SECONDARY)
        | bit(cs.left_stick_click, BTN_STICK_CLICK)
        | bit(cs.left_grip, BTN_GRIP)
        | bit(cs.menu, BTN_MENU);
    let right_buttons = bit(cs.a, BTN_PRIMARY)
        | bit(cs.b, BTN_SECONDARY)
        | bit(cs.right_stick_click, BTN_STICK_CLICK)
        | bit(cs.right_grip, BTN_GRIP)
        | bit(cs.a_touch, BTN_PRIMARY_TOUCH)
        | bit(cs.b_touch, BTN_SECONDARY_TOUCH)
        | bit(cs.right_thumbrest, BTN_THUMBREST);
    PoseBlock {
        magic: MAGIC,
        version: VERSION,
        size: std::mem::size_of::<PoseBlock>() as u32,
        seq: 0,
        frame: 0,
        display_time: frame.predicted_display_time,
        flags,
        reserved: 0,
        eyes: [eye(0), eye(1)],
        hands: [
            hand(
                hands.left_grip,
                hands.left_aim,
                left_buttons,
                cs.left_trigger,
                [cs.left_x, cs.left_y],
            ),
            hand(
                hands.right_grip,
                hands.right_aim,
                right_buttons,
                cs.right_trigger,
                [cs.right_x, cs.right_y],
            ),
        ],
    }
}

/// The mapped view, created on first use. `None` when the mapping could not be made (logged once).
#[cfg(windows)]
fn view() -> Option<*mut PoseBlock> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE,
    };

    struct View(usize);
    static VIEW: OnceLock<View> = OnceLock::new();
    let v = VIEW.get_or_init(|| {
        let name: Vec<u16> = MAPPING_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let size = std::mem::size_of::<PoseBlock>() as u32;
        // SAFETY: a pagefile-backed mapping with a NUL-terminated name; the handle is kept open
        // for the life of the process so readers can open the mapping by name.
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                size,
                name.as_ptr(),
            )
        };
        if handle.is_null() {
            super::vr_log("vr: pose export: CreateFileMappingW failed; export off");
            return View(0);
        }
        // SAFETY: the mapping above is at least `size` bytes.
        let p = unsafe { MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, size as usize) };
        if p.Value.is_null() {
            super::vr_log("vr: pose export: MapViewOfFile failed; export off");
            return View(0);
        }
        super::vr_log(&format!(
            "vr: pose export on: {MAPPING_NAME}, {size} bytes, version {VERSION}"
        ));
        View(p.Value as usize)
    });
    (v.0 != 0).then_some(v.0 as *mut PoseBlock)
}

#[cfg(not(windows))]
fn view() -> Option<*mut PoseBlock> {
    None
}

/// Writes one frame into the shared block (seqlock). Called only from the VR thread.
pub fn publish(mut block: PoseBlock) {
    static SEQ: AtomicU32 = AtomicU32::new(0);
    static FRAME: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let Some(dst) = view() else { return };
    // SAFETY: `dst` points to a live, writable, suitably aligned mapping of `PoseBlock` size that
    // only this thread writes. `seq` is the 4th u32, so its address is 4-byte aligned for AtomicU32.
    unsafe {
        let seq_ref = &*std::ptr::addr_of_mut!((*dst).seq).cast::<AtomicU32>();
        let odd = SEQ
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_mul(2)
            .wrapping_add(1);
        seq_ref.store(odd, Ordering::Release);
        std::sync::atomic::fence(Ordering::Release);
        block.seq = odd;
        block.frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        std::ptr::write_volatile(dst, block);
        std::sync::atomic::fence(Ordering::Release);
        seq_ref.store(odd.wrapping_add(1), Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_is_stable() {
        assert_eq!(std::mem::size_of::<Pose>(), 28);
        assert_eq!(std::mem::size_of::<Eye>(), 44);
        assert_eq!(std::mem::size_of::<Hand>(), 76);
        assert_eq!(std::mem::offset_of!(PoseBlock, seq), 12);
        assert_eq!(std::mem::offset_of!(PoseBlock, frame), 16);
        assert_eq!(std::mem::offset_of!(PoseBlock, display_time), 24);
        assert_eq!(std::mem::offset_of!(PoseBlock, flags), 32);
        assert_eq!(std::mem::offset_of!(PoseBlock, eyes), 40);
        assert_eq!(std::mem::offset_of!(PoseBlock, hands), 128);
        assert_eq!(std::mem::size_of::<PoseBlock>(), 280);
    }

    #[test]
    fn magic_reads_lvp1() {
        assert_eq!(&MAGIC.to_le_bytes(), b"LVP1");
    }
}
