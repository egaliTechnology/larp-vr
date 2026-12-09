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
/// RVA of GTA VI's global published `camFrame` (`0x14A02CF40`, read by hair/cloth/groom & camera-to-viewport).
const GLOBAL_CAM_FRAME_RVA: usize = 0x0A02_CF40;

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG: AtomicUsize = AtomicUsize::new(0);
static LOGGED_FIRST_6DOF: AtomicBool = AtomicBool::new(false);
static LOGGED_FIRST_AER: AtomicBool = AtomicBool::new(false);
static AIM_ANCHOR_BASIS: Mutex<Option<[[f32; 4]; 3]>> = Mutex::new(None);
/// Last `(written_pos, applied_delta)` written to `GLOBAL_CAM_FRAME_RVA` so we never accumulate drift.
static LAST_GLOBAL_SHIFT: Mutex<Option<([f32; 3], [f32; 3])>> = Mutex::new(None);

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

        // 0. Disable GTA VI's near-field camera Depth of Field (`[camFrame + 0xA0]`) AND set
        //    true native VR vertical FOV (`[camFrame + 0x50]`, default 92 deg) so GTA VI renders
        //    full distortion-free VR proportions natively!
        let dof_ptr = unsafe { (frame as *mut u8).add(0xA0).cast::<f32>() };
        unsafe { dof_ptr.write_unaligned(0.0) };
        let vr_fov = larp_gpu::vr::cam_fov_deg();
        if vr_fov >= 55.0 {
            let fov_ptr = unsafe { (frame as *mut u8).add(0x50).cast::<f32>() };
            let cur_fov = unsafe { fov_ptr.read_unaligned() };
            // Override normal gameplay cameras (skip sniper/zoom scopes < 30 deg), allowing both widening and reduction.
            if cur_fov.is_finite() && cur_fov >= 30.0 {
                unsafe { fov_ptr.write_unaligned(vr_fov) };
            }
        }

        // 1. Closed-loop decoupled head-vs-gun-aim view lock:
        //    While aiming/firing with motion controls (`view_decouple_state`), latch the entry basis
        //    and drive the drawn camera ONLY from head `(dyaw, dpitch)` so gun aim never moves the head.
        //    (During normal play, `mousehook` drives GTA's camera natively so motion vectors, TAA,
        //    RTGI, and DLSS-FG stay 100% consistent!)
        let is_third_person = !crate::firstperson::on();
        larp_gpu::vr::set_third_person_active(is_third_person);
        let hd = larp_gpu::vr::head_drive_state();
        if let Some((dyaw, dpitch)) = larp_gpu::vr::view_decouple_state() {
            // Capture GTA VI's real weapon-aim forward vector BEFORE locking `f[0..3]` to the
            // decoupled head view, so our 3D VR aiming reticle tracks the exact bullet ray!
            let aim_fwd = f[1];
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

            // Project GTA VI's real aim ray into the head view's `(right, up, fwd)` tangent space.
            let dot3 = |a: [f32; 4], b: [f32; 4]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
            let ax = dot3(aim_fwd, f[0]);
            let ay = dot3(aim_fwd, f[2]);
            let az = dot3(aim_fwd, f[1]);
            if az > 0.15 {
                let tx = (ax / az).clamp(-2.0, 2.0);
                let ty = (ay / az).clamp(-2.0, 2.0);
                larp_gpu::vr::set_aim_reticle(Some((tx, ty)));
            } else {
                larp_gpu::vr::set_aim_reticle(None);
            }
        } else {
            let mut g = AIM_ANCHOR_BASIS.lock().unwrap_or_else(|e| e.into_inner());
            if g.is_some() {
                *g = None;
            }
            larp_gpu::vr::set_aim_reticle(None);

            // In Third-Person VR, rotate the camera IN PLACE around its own vantage point `f[3]`
            // by exact 1:1 head `(yaw, pitch)` instead of orbiting on a stick boom arm!
            // Keep GTA's horizontal heading from `f[1]` so the right analog stick still smoothly
            // orbits the third-person camera around your character.
            if is_third_person {
                let fx = f[1][0];
                let fy = f[1][1];
                let hlen = (fx * fx + fy * fy).sqrt();
                if hlen > 1e-4 {
                    let hfwd = [fx / hlen, fy / hlen, 0.0, f[1][3]];
                    let hright = [hfwd[1], -hfwd[0], 0.0, f[0][3]];
                    let hup = [0.0, 0.0, 1.0, f[2][3]];
                    let pitch = hd.pitch.clamp(-1.45, 1.45);
                    let (sp, cp) = pitch.sin_cos();
                    let fwd1 = [
                        hfwd[0] * cp + hup[0] * sp,
                        hfwd[1] * cp + hup[1] * sp,
                        hfwd[2] * cp + hup[2] * sp,
                        f[1][3],
                    ];
                    let up1 = [
                        hup[0] * cp - hfwd[0] * sp,
                        hup[1] * cp - hfwd[1] * sp,
                        hup[2] * cp - hfwd[2] * sp,
                        f[2][3],
                    ];
                    let (sy, cy) = hd.yaw.sin_cos();
                    f[0] = rot_z(hright, cy, sy);
                    f[1] = rot_z(fwd1, cy, sy);
                    f[2] = rot_z(up1, cy, sy);
                }
            }
        }

        // 2. True in-engine 6DoF head position offset along drawn camera basis:
        //    camFrame rows: [0]=right (+X), [1]=forward (-Z), [2]=up (+Y), [3]=position.
        let mut total_delta = [0.0f32; 3];
        if larp_gpu::vr::six_dof() {
            let [dx, dy, dz] = larp_gpu::vr::six_dof_offset();
            if dx != 0.0 || dy != 0.0 || dz != 0.0 {
                let right = f[0];
                let fwd = f[1];
                let up = f[2];
                for i in 0..3 {
                    let d = right[i] * dx + up[i] * dy - fwd[i] * dz;
                    f[3][i] += d;
                    total_delta[i] += d;
                }
                if !LOGGED_FIRST_6DOF.swap(true, Ordering::Relaxed) {
                    larp_gpu::vr::log_msg(&format!(
                        "vr: 6DoF PropagateFromCamFrame active (off=[{dx:.3},{dy:.3},{dz:.3}], pos=[{:.1},{:.1},{:.1}])",
                        f[3][0], f[3][1], f[3][2]
                    ));
                }
            }
        }

        // 3. True Geometric Stereo (AER — Alternate-Eye Rendering) + bit-exact pose tag:
        //    Only touch `camFrame.near` (`[frame + 0x54]`) when AER is active so Depth 3D remains
        //    100% untouched!
        if let Some((eye, eye_shift_m)) = larp_gpu::vr::aer_next_eye_shift() {
            let pose_tag = larp_gpu::vr::stamp_cam_render_pose_q(hd.head_q);
            let eye_bit = eye & 1u32;
            let right = f[0];
            for i in 0..3 {
                let d = right[i] * eye_shift_m;
                f[3][i] += d;
                total_delta[i] += d;
            }
            let near_ptr = unsafe { (frame as *mut u8).add(0x54).cast::<f32>() };
            let near_val = unsafe { near_ptr.read_unaligned() };
            if near_val.is_finite() && near_val > 0.0 {
                let tagged = f32::from_bits((near_val.to_bits() & !0x1Fu32) | ((pose_tag & 0xFu32) << 1) | eye_bit);
                unsafe { near_ptr.write_unaligned(tagged) };
            }
            if !LOGGED_FIRST_AER.swap(true, Ordering::Relaxed) {
                larp_gpu::vr::log_msg(&format!(
                    "vr: True Stereo (AER) active in PropagateFromCamFrame (eye={eye}, shift={:.1} mm, near={near_val:.4})",
                    eye_shift_m * 1000.0
                ));
            }
        }

        // 4. Keep GTA VI's global published `camFrame` (`0x14A02CF40`) position in sync with our
        //    6DoF + AER eye offset so NPC & player hair/groom (which read the published frame)
        //    render at the exact same eye position as the world (fixes VIVR's hair-offset bug!).
        let base = BASE.load(Ordering::Relaxed);
        if base != 0 && (total_delta[0] != 0.0 || total_delta[1] != 0.0 || total_delta[2] != 0.0) {
            let gpos_ptr = (base + GLOBAL_CAM_FRAME_RVA + 0x30) as *mut [f32; 3];
            let mut gpos = unsafe { gpos_ptr.read_unaligned() };
            let mut last = LAST_GLOBAL_SHIFT.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((prev_written, prev_delta)) = *last {
                // If GTA did not overwrite the published frame since last call, remove our previous delta first.
                let err = (gpos[0] - prev_written[0]).abs()
                    + (gpos[1] - prev_written[1]).abs()
                    + (gpos[2] - prev_written[2]).abs();
                if err < 1e-3 {
                    for i in 0..3 {
                        gpos[i] -= prev_delta[i];
                    }
                }
            }
            for i in 0..3 {
                gpos[i] += total_delta[i];
            }
            unsafe { gpos_ptr.write_unaligned(gpos) };
            *last = Some((gpos, total_delta));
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
    BASE.store(base, Ordering::Relaxed);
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
