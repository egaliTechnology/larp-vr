//! In-engine No-Nudity / Modesty filter for the title (build 1.0.2.1).
//!
//! Activates the title's built-in CERO (Japan) / regional modesty content restrictions
//! without changing the game's language or region away from English:
//! - Hooks `HasContentTag(const char* tag)` (`RVA 0x052D_D220`) to report `"cero"` as active
//!   when the No-Nudity filter is enabled (activating CERO checks at `0x004F2FD0`, `0x0274B9A0`,
//!   `0x01A16500`, and `0x05B06740`).
//! - Hooks `IsContentRestrictionActive(u32 hash)` (`RVA 0x0274_B910`) to report the JP/SA
//!   content-restriction flag (`0xBE88_5BB1`) as active when enabled.

use std::ffi::{CStr, c_char};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const HAS_CONTENT_TAG_RVA: usize = 0x052D_D220;
/// `56 57 53 48 83 EC 20` = `push rsi; push rdi; push rbx; sub rsp, 20h` (7 bytes, zero RIP-rel).
const HAS_CONTENT_TAG_PROLOGUE: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20];

const IS_RESTRICTION_ACTIVE_RVA: usize = 0x0274_B910;
/// `48 83 EC 28 81 F9 B1 5B 88 BE` = `sub rsp, 28h; cmp ecx, 0xBE885BB1` (10 bytes, zero RIP-rel).
const IS_RESTRICTION_ACTIVE_PROLOGUE: [u8; 10] = [
    0x48, 0x83, 0xEC, 0x28, 0x81, 0xF9, 0xB1, 0x5B, 0x88, 0xBE,
];

const JP_SA_RESTRICTION_HASH: u32 = 0xBE88_5BB1;

static ENABLED: AtomicBool = AtomicBool::new(false);
static ORIG_HAS_TAG: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESTRICTION: AtomicUsize = AtomicUsize::new(0);
static LOGGED_CERO_HIT: AtomicBool = AtomicBool::new(false);
static LOGGED_HASH_HIT: AtomicBool = AtomicBool::new(false);

type HasContentTagFn = unsafe extern "C" fn(*const c_char) -> u8;
type IsRestrictionActiveFn = unsafe extern "C" fn(u32) -> u8;

pub fn enabled() -> bool {
    static ENV_INIT: OnceLock<()> = OnceLock::new();
    ENV_INIT.get_or_init(|| {
        if let Ok(v) = std::env::var("LARP_NO_NUDITY") {
            let s = v.trim().to_ascii_lowercase();
            if matches!(s.as_str(), "1" | "on" | "true" | "yes") {
                ENABLED.store(true, Ordering::Release);
            }
        }
    });
    ENABLED.load(Ordering::Acquire) || larp_gpu::vr::no_nudity()
}

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Release);
    larp_gpu::vr::set_no_nudity(on);
}

unsafe extern "C" fn has_content_tag_hook(tag: *const c_char) -> u8 {
    if enabled() && !tag.is_null() {
        if let Ok(s) = unsafe { CStr::from_ptr(tag) }.to_str() {
            if s.eq_ignore_ascii_case("cero") {
                if !LOGGED_CERO_HIT.swap(true, Ordering::Relaxed) {
                    larp_gpu::vr::log_msg("vr: No-Nudity filter active (HasContentTag(\"cero\") -> true)");
                }
                return 1;
            }
        }
    }
    let orig: HasContentTagFn = unsafe { std::mem::transmute(ORIG_HAS_TAG.load(Ordering::Acquire)) };
    unsafe { orig(tag) }
}

unsafe extern "C" fn is_restriction_active_hook(hash: u32) -> u8 {
    if enabled() && hash == JP_SA_RESTRICTION_HASH {
        if !LOGGED_HASH_HIT.swap(true, Ordering::Relaxed) {
            larp_gpu::vr::log_msg("vr: No-Nudity filter active (JP/SA restriction 0xBE885BB1 -> true)");
        }
        return 1;
    }
    let orig: IsRestrictionActiveFn =
        unsafe { std::mem::transmute(ORIG_RESTRICTION.load(Ordering::Acquire)) };
    unsafe { orig(hash) }
}

/// Installs the No-Nudity / CERO modesty hooks on build 1.0.2.1.
///
/// # Safety
/// `base` must be the mapped title image base before any title threads start.
pub unsafe fn install(base: usize) {
    let t1 = base + HAS_CONTENT_TAG_RVA;
    match unsafe {
        larp_loader::detour(
            t1,
            &HAS_CONTENT_TAG_PROLOGUE,
            &[],
            has_content_tag_hook as *const () as usize,
            &ORIG_HAS_TAG,
        )
    } {
        Ok(()) => {
            larp_gpu::vr::log_msg(&format!("vr: No-Nudity CERO tag hook installed at {t1:#x}"));
        }
        Err(e) => {
            tracing::debug!(error = %e, "modesty: HasContentTag hook skipped");
        }
    }

    let t2 = base + IS_RESTRICTION_ACTIVE_RVA;
    match unsafe {
        larp_loader::detour(
            t2,
            &IS_RESTRICTION_ACTIVE_PROLOGUE,
            &[],
            is_restriction_active_hook as *const () as usize,
            &ORIG_RESTRICTION,
        )
    } {
        Ok(()) => {
            larp_gpu::vr::log_msg(&format!("vr: No-Nudity JP/SA restriction hook installed at {t2:#x}"));
        }
        Err(e) => {
            tracing::debug!(error = %e, "modesty: IsContentRestrictionActive hook skipped");
        }
    }
}
