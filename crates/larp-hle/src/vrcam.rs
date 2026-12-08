//! True in-engine 6DoF VR camera + decoupled aim-vs-head view hook for GTA VI (build 1.0.2.1).
//!
//! Hooks `CViewportGame::PropagateFromCamFrame` (`RVA 0x04A2_47E0`), which has a single caller
//! (`0x00A81B24`) that copies the global published `camFrame` (`0x14A02CF40`) onto the stack,
//! propagates it into `CViewportGame`, and immediately `memcpy`s the resulting `grcViewport`
//! into `g_frame_viewports_q[VP_IDX_A]`.
//!
//! Because `rcx` points to the local stack copy of `camFrame` (rows `[0]=right, [1]=forward,
//! [2]=up, [3]=position`, world Z-up):
//! - Translating `camFrame[3]` gives true in-engine 6DoF head position without touching shadow
//!   cascades, minimaps, or cubemaps.
//! - Rotating `camFrame[0..3]` by `vr::view_decouple_yp()` decouples the drawn head view from
//!   the game's global `camFrame` (`0x14A02CF40`), which aiming, weapons, and the crosshair read —
//!   letting right-hand VR motion controls aim the gun without moving your head camera!

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// RVA of `CViewportGame::PropagateFromCamFrame(camFrame* frame, camBaseCamera* cam, CViewportGame* vp)`.
const PROPAGATE_CAM_FRAME_RVA: usize = 0x04A2_47E0;
/// `41 56 56 57 53 48 83 EC 48` = `push r14; push rsi; push rdi; push rbx; sub rsp, 48h` (9 bytes, zero RIP-rel).
const PROPAGATE_CAM_FRAME_PROLOGUE: [u8; 9] = [0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x48];

static ORIG: AtomicUsize = AtomicUsize::new(0);
static LOGGED_FIRST_6DOF: AtomicBool = AtomicBool::new(false);
static AIM_ANCHOR_BASIS: Mutex<Option<[[f32; 4]; 3]>> = Mutex::new(None);

type PropagateCamFrameFn = unsafe extern "C" fn(*mut [[f32; 4]; 4], *mut u8, *mut u8);

#[inline]
fn rot_z(v: [f32; 4], cos_y: f32, sin_y: f32) -> [f32; 4] {
    [
        v[0] * cos_y - v[1] * sin_y,
        v[0] * sin_y + v[1] * cos_y,
        v[2],
        v[3],
    ]
}

unsafe extern "C" fn propagate_cam_frame_hook(
    frame: *mut [[f32; 4]; 4],
    cam: *mut u8,
    vp: *mut u8,
) {
    let orig_addr = ORIG.load(Ordering::Acquire);
    let orig: PropagateCamFrameFn = unsafe { std::mem::transmute(orig_addr) };

    if !frame.is_null() && larp_gpu::vr::head_tracking_live() {
        let f = unsafe { &mut *frame };

        // 1. Closed-loop decoupled head-vs-gun-aim view lock:
        //    While aiming/firing with motion controls, latch the camera basis at trigger press and
        //    drive the drawn camera ONLY from the user's real head `(dyaw, dpitch)` delta so right-hand
        //    gun aiming never moves the head camera!
        if let Some((dyaw, dpitch)) = larp_gpu::vr::view_decouple_state() {
            let anchor = {
                let mut g = AIM_ANCHOR_BASIS.lock().unwrap_or_else(|e| e.into_inner());
                *g.get_or_insert([f[0], f[1], f[2]])
            };
            let right = anchor[0];
            let fwd = anchor[1];
            let up = anchor[2];
            let (sp, cp) = dpitch.sin_cos();
            let fwd1 = [
                fwd[0] * cp + up[0] * sp,
                fwd[1] * cp + up[1] * sp,
                fwd[2] * cp + up[2] * sp,
                fwd[3],
            ];
            let up1 = [
                up[0] * cp - fwd[0] * sp,
                up[1] * cp - fwd[1] * sp,
                up[2] * cp - fwd[2] * sp,
                up[3],
            ];
            let (sy, cy) = dyaw.sin_cos();
            f[0] = rot_z(right, cy, sy);
            f[1] = rot_z(fwd1, cy, sy);
            f[2] = rot_z(up1, cy, sy);
        } else {
            let mut g = AIM_ANCHOR_BASIS.lock().unwrap_or_else(|e| e.into_inner());
            if g.is_some() {
                *g = None;
            }
        }

        // 2. True in-engine 6DoF head position offset along drawn camera basis:
        //    camFrame rows: [0]=right (+X), [1]=forward (-Z), [2]=up (+Y), [3]=position.
        if larp_gpu::vr::six_dof() {
            let [dx, dy, dz] = larp_gpu::vr::six_dof_offset();
            if dx != 0.0 || dy != 0.0 || dz != 0.0 {
                let right = f[0];
                let fwd = f[1];
                let up = f[2];
                for i in 0..3 {
                    f[3][i] += right[i] * dx + up[i] * dy - fwd[i] * dz;
                }
                if !LOGGED_FIRST_6DOF.swap(true, Ordering::Relaxed) {
                    larp_gpu::vr::log_msg(&format!(
                        "vr: 6DoF PropagateFromCamFrame active (off=[{dx:.3},{dy:.3},{dz:.3}], pos=[{:.1},{:.1},{:.1}])",
                        f[3][0], f[3][1], f[3][2]
                    ));
                }
            }
        }
    }

    unsafe { orig(frame, cam, vp) };
}

/// Installs the `CViewportGame::PropagateFromCamFrame` hook when `LARP_VR=1`.
///
/// # Safety
/// `base` must be the mapped title image base before any title threads start.
pub unsafe fn install(base: usize) {
    if !larp_gpu::vr::active() {
        return;
    }
    let target = base + PROPAGATE_CAM_FRAME_RVA;
    match unsafe {
        larp_loader::detour(
            target,
            &PROPAGATE_CAM_FRAME_PROLOGUE,
            &[],
            propagate_cam_frame_hook as *const () as usize,
            &ORIG,
        )
    } {
        Ok(()) => {
            larp_gpu::vr::log_msg(&format!(
                "vr: 6DoF PropagateFromCamFrame hook installed at {target:#x}"
            ));
            tracing::info!(
                target = format_args!("{target:#x}"),
                "vr: 6DoF PropagateFromCamFrame hook installed"
            );
        }
        Err(e) => {
            larp_gpu::vr::log_msg(&format!(
                "vr: 6DoF PropagateFromCamFrame hook skipped ({e})"
            ));
            tracing::warn!(error = %e, "vr: 6DoF PropagateFromCamFrame hook skipped");
        }
    }
}
