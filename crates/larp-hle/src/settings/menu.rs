//! The settings menu over the game: toggled with F10, driven by a pad's
//! d-pad or left stick, A and B and the shoulders, or by the keyboard's
//! arrows, Enter, Escape, Tab and the page keys (`crate::modules::gameinput`
//! gives the buttons held at each of its polls). While it is open, and
//! until everything is let go after it closes, the title is given no pad
//! or keyboard input. Drawn by `larp_gpu::overlay`.

use std::time::{Duration, Instant};

use larp_game::settings::{Page, Target, When};
use larp_gpu::overlay::{self, Band, Panel, Row, Span, Tone};

use crate::modules::gameinput::mnk;
use crate::vehicle::AutoCenterMode;

use super::{Pick, QUEUED, State, file, save, state};

/// The menu's actions, as bits of what is held.
pub const UP: u32 = 1;
pub const DOWN: u32 = 2;
pub const LEFT: u32 = 4;
pub const RIGHT: u32 = 8;
pub const CONFIRM: u32 = 0x10;
pub const BACK: u32 = 0x20;
pub const PREV_PAGE: u32 = 0x40;
pub const NEXT_PAGE: u32 = 0x80;
pub const TOGGLE: u32 = 0x100;
/// F7 switches the `first_person` option even when the menu is closed.
pub const FIRST_PERSON: u32 = 0x200;

const DIRECTIONS: u32 = UP | DOWN | LEFT | RIGHT;
/// A direction held repeats after this, then this often.
const REPEAT_AFTER: Duration = Duration::from_millis(350);
const REPEAT_EVERY: Duration = Duration::from_millis(90);

const COLUMNS: u16 = 76;
/// Options shown at once; the list scrolls past them.
const VISIBLE: usize = 14;
const LABEL_AT: u16 = 2;
const VALUE_AT: u16 = 34;
const WHEN_AT: u16 = 60;
/// Rows of the selected option's description.
const ABOUT_ROWS: usize = 2;
/// Rows of when its change takes effect.
const EFFECT_ROWS: usize = 2;

const PAGES: [Page; 2] = [Page::Picture, Page::Untested];
const CONTROLS_PAGE: usize = 2;
const VR_PAGE: usize = 3;
const PAGE_COUNT: usize = 4;

const VR_VFOV_CLAMP_STEPS: &[u32] = &[105, 100, 95, 90, 85, 80, 75, 70, 65, 0];
const VR_SCALE_STEPS: &[f32] = &[0.50, 0.75, 0.85, 1.00, 1.15, 1.25, 1.50, 2.00];
const VR_SHARP_STEPS: &[f32] = &[0.0, 0.2, 0.4, 0.6, 0.8, 1.0];
const VR_FADE_STEPS: &[f32] = &[0.0, 1.5, 3.0, 5.0, 8.0];
const VR_HUD_STEPS: &[f32] = &[0.50, 0.56, 0.62, 0.68, 0.75, 0.82, 0.90, 1.00];
const VR_FOV_DLSS_STEPS: &[u32] = &[100, 75, 65, 55, 45, 35, 25];

fn nearest_u32(steps: &[u32], val: u32) -> usize {
    steps.iter().enumerate().min_by_key(|(_, a)| a.abs_diff(val)).map_or(0, |(i, _)| i)
}

#[derive(Clone, Copy, Debug)]
enum VrRow {
    FirstPerson,
    DisplayMode,
    ConsoleProfile,
    Resolution,
    StereoMode,
    OfxrMode,
    FgHalfLock,
    FoveatedDlss,
    DlssNr,
    Vrs,
    RayTracing,
    TimeOfDay,
    PerfOverlay,
    Fov,
    MotionControls,
    DpadMod,
    Recenter,
    WorldScale,
    HudScale,
    Sharpening,
    EdgeFade,
    ThrottleMirror,
    ContentFilter,
    NoNudity,
}

const VR_ROWS: &[VrRow] = &[
    VrRow::FirstPerson,
    VrRow::DisplayMode,
    VrRow::ConsoleProfile,
    VrRow::Resolution,
    VrRow::StereoMode,
    VrRow::OfxrMode,
    VrRow::FgHalfLock,
    VrRow::FoveatedDlss,
    VrRow::DlssNr,
    VrRow::Vrs,
    VrRow::RayTracing,
    VrRow::TimeOfDay,
    VrRow::PerfOverlay,
    VrRow::Fov,
    VrRow::MotionControls,
    VrRow::DpadMod,
    VrRow::Recenter,
    VrRow::WorldScale,
    VrRow::HudScale,
    VrRow::Sharpening,
    VrRow::EdgeFade,
    VrRow::ThrottleMirror,
    VrRow::ContentFilter,
    VrRow::NoNudity,
];

fn resolution_opt(s: &State) -> Option<usize> {
    s.opts.iter().position(|o| o.def.key == "resolution")
}

/// Indices into `resolution`'s `choices` that are VR resolutions:
/// 1.08:1 HMD-matched presets (3840x3552 ladder) and 4:3 presets (`w * 3 == h * 4`).
fn vr_resolution_indices(s: &State) -> Vec<usize> {
    let Some(o) = resolution_opt(s) else { return Vec::new() };
    s.opts[o]
        .def
        .choices
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let (ws, hs) = c.text.split_once('x')?;
            let w: u64 = ws.parse().ok()?;
            let h: u64 = hs.parse().ok()?;
            if h == 0 {
                return None;
            }
            let ratio_x100 = (w * 100) / h;
            let is_hmd_108 = (106..=110).contains(&ratio_x100);
            let is_4_3 = w * 3 == h * 4;
            (is_hmd_108 || is_4_3).then_some(i)
        })
        .collect()
}

fn vr_choices(s: &State, r: VrRow) -> Vec<String> {
    match r {
        VrRow::FirstPerson => vec!["Third Person".into(), "First Person".into()],
        VrRow::DisplayMode => vec![
            "VR (Head Tracked)".into(),
            "3D Screen (Small)".into(),
            "3D Screen (Medium)".into(),
            "3D Screen (Large)".into(),
            "3D Screen (IMAX)".into(),
        ],
        VrRow::ConsoleProfile => {
            let booted_s = larp_gpu::console::current() == larp_gpu::console::Console::SeriesS;
            vec![
                if booted_s { "Xbox Series X (Restart)".into() } else { "Xbox Series X".into() },
                if booted_s { "Xbox Series S".into() } else { "Xbox Series S (Restart)".into() },
            ]
        }
        VrRow::Resolution => {
            if let Some(o) = resolution_opt(s) {
                vr_resolution_indices(s)
                    .into_iter()
                    .map(|i| s.opts[o].def.choices[i].text.to_owned())
                    .collect()
            } else {
                vec!["2688x2496".into()]
            }
        }
        VrRow::StereoMode => vec![
            "Parallel (Depth 3D)".into(),
            "Converged (Depth 3D)".into(),
            "True Stereo (AER)".into(),
            "Synced Stereo (Non-AER)".into(),
            "Mono (2D VR)".into(),
        ],
        VrRow::OfxrMode => vec![
            "Auto (DLSS-FG All Modes)".into(),
            "DLSS-FG (Optical Flow)".into(),
            "DLSS-FG (Game MVs)".into(),
            "Depth ASW (No DLSS-FG)".into(),
            "ATW Only (No FG / ASW)".into(),
        ],
        VrRow::FgHalfLock => vec!["Off (Uncapped)".into(), "On (Smooth OXFR Pacing)".into()],
        VrRow::FoveatedDlss => vec![
            "Off (100% Full)".into(),
            "Quality (75% Center)".into(),
            "Balanced (65% Center)".into(),
            "Performance (55% Center)".into(),
            "Aggressive (45% Center)".into(),
            "Ultra (35% - Eye-Tracked)".into(),
            "Extreme (25% - Eye-Tracked)".into(),
        ],
        VrRow::DlssNr => vec![
            "Off".into(),
            "Subtle (0.5x - Foveated)".into(),
            "Balanced (1.0x - Foveated)".into(),
            "Strong (1.5x - Foveated)".into(),
        ],
        VrRow::Vrs => vec![
            "Off (1x1 Native)".into(),
            "Quality (Eye-Tracked 2x2)".into(),
            "Balanced (Eye-Tracked 2x2)".into(),
            "Performance (Tight + 4x4 Edge)".into(),
        ],
        VrRow::RayTracing => vec![
            "Full (Console Default)".into(),
            "VR Clean (RT GI + Refl, Raster Shadows)".into(),
            "GI Only (No Refl / RT Shadows)".into(),
            "Off (All RT Disabled)".into(),
        ],
        VrRow::TimeOfDay => vec!["Auto".into(), "Morning (7:00)".into(), "Afternoon (14:00)".into(), "Evening (18:30)".into(), "Night (22:30)".into()],
        VrRow::PerfOverlay => vec!["Off".into(), "Small (Compact In-VR Pill)".into(), "Medium (Full Stats)".into()],
        VrRow::Fov => VR_VFOV_CLAMP_STEPS.iter().map(|&d| match d { 0 => "Game Default".into(), 95 => "95 deg (Full VR)".into(), v => format!("{v} deg") }).collect(),
        VrRow::MotionControls => vec!["Off".into(), "On (Gun Aim + Fist Punch)".into()],
        VrRow::DpadMod => vec!["Thumbrest".into(), "A + B Touch".into(), "Both (Thumbrest or A+B)".into()],
        VrRow::Recenter => vec!["Recenter Now".into()],
        VrRow::WorldScale => VR_SCALE_STEPS.iter().map(|&v| format!("{v:.2}x")).collect(),
        VrRow::HudScale => VR_HUD_STEPS.iter().map(|&v| if v >= 0.99 { "100% (Full Edges)".into() } else { format!("{:.0}% (Centered)", v * 100.0) }).collect(),
        VrRow::Sharpening => VR_SHARP_STEPS.iter().map(|&v| format!("{:.0}%", v * 100.0)).collect(),
        VrRow::EdgeFade => VR_FADE_STEPS.iter().map(|&v| format!("{v:.1} deg")).collect(),
        VrRow::ThrottleMirror => vec!["Full Rate".into(), "Throttled (VR Perf)".into()],
        VrRow::ContentFilter => vec!["Off".into(), "On (Mute Profanity)".into()],
        VrRow::NoNudity => vec!["Off".into(), "On (CERO Modesty)".into()],
    }
}

fn vr_current_idx(s: &State, r: VrRow) -> usize {
    use larp_gpu::vr;
    match r {
        VrRow::FirstPerson => usize::from(crate::firstperson::on()),
        VrRow::DisplayMode => (vr::display_mode() as usize).min(4),
        VrRow::ConsoleProfile => (vr::console_profile() as usize).min(1),
        VrRow::Resolution => resolution_opt(s).map_or(0, |o| {
            let indices = vr_resolution_indices(s);
            let default_pos = indices
                .iter()
                .position(|&i| s.opts[o].def.choices[i].text == "2688x2496")
                .unwrap_or(0);
            let Some(real_idx) = s.opts[o].wanted else { return default_pos };
            indices.iter().position(|&i| i == real_idx).unwrap_or(default_pos)
        }),
        VrRow::StereoMode => (vr::stereo_mode() as usize).min(4),
        VrRow::OfxrMode => (vr::ofxr_mode() as usize).min(4),
        VrRow::FgHalfLock => usize::from(vr::fg_half_refresh_lock()),
        VrRow::FoveatedDlss => nearest_u32(VR_FOV_DLSS_STEPS, vr::foveated_dlss_pct()),
        VrRow::DlssNr => (vr::dlss_nr_mode() as usize).min(3),
        VrRow::Vrs => (vr::vrs_mode() as usize).min(3),
        VrRow::RayTracing => (vr::rt_mode() as usize).min(3),
        VrRow::TimeOfDay => (vr::time_of_day_mode() as usize).min(4),
        VrRow::PerfOverlay => larp_gpu::overlay::perf::size() as usize,
        VrRow::Fov => nearest_u32(VR_VFOV_CLAMP_STEPS, vr::vfov_clamp_deg()),
        VrRow::MotionControls => usize::from(vr::motion_controls()),
        VrRow::DpadMod => (vr::dpad_mod_mode() as usize).min(2),
        VrRow::Recenter => 0,
        VrRow::WorldScale => nearest_idx(VR_SCALE_STEPS, vr::world_scale()),
        VrRow::HudScale => nearest_idx(VR_HUD_STEPS, vr::hud_scale()),
        VrRow::Sharpening => nearest_idx(VR_SHARP_STEPS, vr::sharpness()),
        VrRow::EdgeFade => nearest_idx(VR_FADE_STEPS, vr::edge_fade_deg()),
        VrRow::ThrottleMirror => usize::from(vr::throttle_desktop_mirror()),
        VrRow::ContentFilter => usize::from(vr::content_filter() || crate::profanity::enabled()),
        VrRow::NoNudity => usize::from(crate::modesty::enabled()),
    }
}

fn vr_apply(s: &mut State, r: VrRow, idx: usize) {
    use larp_gpu::vr;
    match r {
        VrRow::FirstPerson => crate::firstperson::set(idx != 0),
        VrRow::DisplayMode => vr::set_display_mode(idx as u32),
        VrRow::ConsoleProfile => {
            vr::set_console_profile(idx as u32);
            s.menu.note = Some("Console Profile saved — takes effect on next restart.".to_owned());
        }
        VrRow::Resolution => {
            if let Some(o) = resolution_opt(s) {
                let real_idx = vr_resolution_indices(s).get(idx).copied();
                change(s, o, real_idx);
                s.menu.note = Some("Resolution saved — takes effect on next restart.".to_owned());
            }
            return;
        }
        VrRow::StereoMode => vr::set_stereo_mode(idx as u32),
        VrRow::OfxrMode => {
            vr::set_ofxr_mode(idx as u32);
            // When DLSS-FG is enabled in VR settings (modes 0..=2), also enable DLSS
            // Frame Generation in the main Picture settings menu if it is currently off.
            if idx <= 2 {
                if let Some(gen_o) = s.opts.iter().position(|o| o.def.target == Target::FrameGenerator) {
                    if s.opts[gen_o].wanted != Some(0) {
                        change(s, gen_o, Some(0)); // "dlss"
                    }
                }
                if let Some(fg_o) = s.opts.iter().position(|o| o.def.target == Target::FrameGeneration) {
                    if matches!(s.opts[fg_o].wanted, None | Some(0)) {
                        change(s, fg_o, Some(1)); // "2x"
                    }
                }
            }
        }
        VrRow::FgHalfLock => vr::set_fg_half_refresh_lock(idx != 0),
        VrRow::FoveatedDlss => vr::set_foveated_dlss_pct(VR_FOV_DLSS_STEPS[idx.min(VR_FOV_DLSS_STEPS.len() - 1)]),
        VrRow::DlssNr => vr::set_dlss_nr_mode(idx as u32),
        VrRow::Vrs => vr::set_vrs_mode(idx as u32),
        VrRow::RayTracing => {
            vr::set_rt_mode(idx as u32);
            // Sync the title's live (`When::Now`) native RT/screen-space shadow and water SSR toggles:
            // - Mode 0 (Full): all native RT shadows & water SSR at game defaults
            // - Mode 1 (VR Clean): native raster shadows (stops indoor/outdoor shadow jumping!)
            //   while keeping full RT GI + full RT & water reflections!
            // - Mode 2 (GI Only) / Mode 3 (Off): native raster shadows + water SSR off
            let shadow_val = if idx >= 1 { Some(0) } else { None };
            let ssr_val = if idx >= 2 { Some(0) } else { None };
            for (key, val) in [
                ("rt_local_shadows", shadow_val),
                ("rt_directional_shadows", shadow_val),
                ("rt_lod_light_shadows", shadow_val),
                ("rt_dynamic_shadows", shadow_val),
                ("directional_screen_space_shadow_quality", shadow_val),
                ("water_reflection_ssr", ssr_val),
            ] {
                if let Some(o) = s.opts.iter().position(|opt| opt.def.key == key) {
                    if s.opts[o].wanted != val {
                        change(s, o, val);
                    }
                }
            }
        }
        VrRow::TimeOfDay => vr::set_time_of_day_mode(idx as u32),
        VrRow::PerfOverlay => {
            use larp_gpu::overlay::perf::{Size, set_size};
            set_size(match idx {
                1 => Size::Small,
                2 => Size::Medium,
                _ => Size::Off,
            });
        }
        VrRow::Fov => {
            vr::set_hfov_clamp_deg(0);
            vr::set_vfov_clamp_deg(VR_VFOV_CLAMP_STEPS[idx.min(VR_VFOV_CLAMP_STEPS.len() - 1)]);
        }
        VrRow::MotionControls => vr::set_motion_controls(idx != 0),
        VrRow::DpadMod => vr::set_dpad_mod_mode(idx as u32),
        VrRow::Recenter => vr::recenter(),
        VrRow::WorldScale => vr::set_world_scale(VR_SCALE_STEPS[idx.min(VR_SCALE_STEPS.len() - 1)]),
        VrRow::HudScale => vr::set_hud_scale(VR_HUD_STEPS[idx.min(VR_HUD_STEPS.len() - 1)]),
        VrRow::Sharpening => vr::set_sharpness(VR_SHARP_STEPS[idx.min(VR_SHARP_STEPS.len() - 1)]),
        VrRow::EdgeFade => vr::set_edge_fade_deg(VR_FADE_STEPS[idx.min(VR_FADE_STEPS.len() - 1)]),
        VrRow::ThrottleMirror => vr::set_throttle_desktop_mirror(idx != 0),
        VrRow::ContentFilter => {
            let on = idx != 0;
            vr::set_content_filter(on);
            crate::profanity::set_enabled(on);
        }
        VrRow::NoNudity => {
            let on = idx != 0;
            vr::set_no_nudity(on);
            crate::modesty::set_enabled(on);
        }
    }
    if !matches!(r, VrRow::Recenter) {
        vr::save_settings();
    }
}

fn vr_row_meta(r: VrRow) -> (&'static str, &'static str) {
    match r {
        VrRow::FirstPerson => ("Camera Perspective", "Toggle First Person and Third Person live (or press F7)."),
        VrRow::DisplayMode => ("VR Display Mode", "VR (Head Tracked) is default, or choose a room-fixed 3D Screen (Small/Med/Large/IMAX)."),
        VrRow::ConsoleProfile => ("Console Profile", "Switch between Xbox Series X and Xbox Series S (lighter graphics/LODs for higher FPS). Takes effect on next launch."),
        VrRow::Resolution => ("Resolution", "Output render resolution (takes effect on next start; saved to settings.ini)."),
        VrRow::StereoMode => ("Stereo Projection", "Parallel/Converged Depth 3D, True Stereo (AER), Synced Stereo (Non-AER), or Mono 2D VR."),
        VrRow::OfxrMode => ("Frame Gen / OFXR", "Auto/DLSS-FG modes also enable DLSS Frame Generation in Picture settings; Depth ASW / ATW Only disable FG."),
        VrRow::FgHalfLock => ("FG Half-Refresh Lock", "Locks real game FPS to headset refresh/2 (e.g. 36->72 or 45->90) for exact 1:1 OXFR-style cadence with zero 3:2 pulldown judder."),
        VrRow::FoveatedDlss => ("CheekyFoveated DLSS", "Runs NGX DLSS/DLAA only on the eye-tracked/center fovea subrect for large GPU savings."),
        VrRow::DlssNr => ("Cheeky DLSS-NR", "Optional NGX Neural Rendering sharpening/denoising pass inside the fovea."),
        VrRow::Vrs => ("VR Variable Rate Shading", "D3D12 Tier 2 radial eye-tracked foveated shading rate on color passes."),
        VrRow::RayTracing => ("VR Ray Tracing", "Live RT toggle (Off uses an empty TLAS and skips BVH builds for max FPS with zero stale textures)."),
        VrRow::TimeOfDay => ("Time of Day", "Instantly jumps the title's world clock to Morning, Afternoon, Evening (sunset), or Night."),
        VrRow::PerfOverlay => ("Performance Overlay (F9)", "Shows FPS, post-FG FPS, ET-FOV status, and frame times directly inside VR."),
        VrRow::Fov => ("FOV", "Controls VR camera FOV (horizontal FOV auto-matches 1:1; 95 deg fills headset, lower = sharper)."),
        VrRow::MotionControls => ("Motion Controls (Guns/Fists)", "Point your right VR controller to aim while holding LT/RT, and swing to punch."),
        VrRow::DpadMod => ("D-Pad Modifier", "Choose whether resting on the Right Thumbrest, A+B Touch, or Both activates Left Stick D-Pad + Menu/Recenter."),
        VrRow::Recenter => ("Recenter VR View", "Resets forward orientation (also D-Pad Modifier + Y or LB+RB+Y)."),
        VrRow::WorldScale => ("World Scale", "Scales stereo IPD separation (1.00x = real-world scale)."),
        VrRow::HudScale => ("VR HUD Scale", "Pulls the title's HUD and F9 overlay inward into the headset sweet spot."),
        VrRow::Sharpening => ("VR Sharpening", "Post-warp contrast-adaptive sharpening strength inside the headset."),
        VrRow::EdgeFade => ("VR Edge Vignette", "Softens outer FOV edges (in degrees) during rapid head movement."),
        VrRow::ThrottleMirror => ("Desktop Mirror", "Throttles the desktop mirror window to ~2 Hz for higher VR FPS."),
        VrRow::ContentFilter => ("Profanity Filter", "Mutes profane dialogue audio lines in real time."),
        VrRow::NoNudity => ("No Nudity (CERO)", "Enables the title's built-in CERO modesty filter while keeping English."),
    }
}

const AIM_SENS_STEPS: &[f32] = &[
    0.0004, 0.0006, 0.0008, 0.0010, 0.0012, 0.0015, 0.0018, 0.0022, 0.0026, 0.0030, 0.0040, 0.0050,
    0.0060,
];

const STICK_SENS_STEPS: &[f32] = &[0.045, 0.075, 0.100, 0.135, 0.175, 0.220, 0.280, 0.350];

#[derive(Clone, Copy, Debug)]
enum ControlRow {
    AimSensitivity,
    StickSensitivity,
    InvertY,
    SprintMode,
    KeyboardDriving,
    VehicleAutoCenter,
    NativeActions,
    WheelWeaponSwitch,
    PromptStyle,
    Bind(usize),
    ResetDefaults,
}

fn control_rows() -> Vec<ControlRow> {
    let mut rows = vec![
        ControlRow::AimSensitivity,
        ControlRow::StickSensitivity,
        ControlRow::InvertY,
        ControlRow::SprintMode,
        ControlRow::KeyboardDriving,
        ControlRow::VehicleAutoCenter,
        ControlRow::NativeActions,
        ControlRow::WheelWeaponSwitch,
        ControlRow::PromptStyle,
    ];
    for i in 0..mnk::CONTROLS.len() {
        rows.push(ControlRow::Bind(i));
    }
    rows.push(ControlRow::ResetDefaults);
    rows
}

fn nearest_idx(steps: &[f32], cur: f32) -> usize {
    steps
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (*a - cur).abs().total_cmp(&(*b - cur).abs()))
        .map_or(0, |(i, _)| i)
}

#[derive(Clone, Copy, Debug)]
struct Rebind {
    control_idx: usize,
    /// Wait for the Enter/A press that started rebinding to be released first.
    wait_release: bool,
}

#[derive(Default)]
pub(super) struct Menu {
    open: bool,
    page: usize,
    /// Per page: the option the cursor is on and the first one shown.
    cursor: [usize; PAGE_COUNT],
    top: [usize; PAGE_COUNT],
    /// While a value is being chosen: its index in the option's picks
    /// (0 the default on settings pages).
    edit: Option<usize>,
    /// While listening for a key or Mouse1..Mouse5 click to rebind.
    rebind: Option<Rebind>,
    /// Swallow keys until all keys are released after a rebind finishes.
    rebind_swallow: bool,
    /// What was held at the last poll.
    held: u32,
    /// The direction repeating and when it repeats next.
    repeat: Option<(u32, Instant)>,
    /// Closed, and the title gets nothing until all is let go.
    swallow: bool,
    /// A line for the next panel (status / feedback note).
    note: Option<String>,
}

/// The options of settings page `page`, by index into the state's: not one given
/// at the launch alone.
fn on_page(s: &State, page: usize) -> Vec<usize> {
    let vr_on = larp_gpu::vr::active();
    (0..s.opts.len())
        .filter(|&i| {
            s.opts[i].def.page == PAGES[page]
                && !s.opts[i].def.at_launch()
                && !(vr_on && s.opts[i].def.key == "resolution")
        })
        .collect()
}

fn index(pick: Pick) -> usize {
    pick.map_or(0, |i| i + 1)
}

fn pick(index: usize) -> Pick {
    index.checked_sub(1)
}

/// Whether the menu leaves out choice `index` (as [`index`] counts) of
/// `def`: Native / DLAA on a Series S, where the title asserts at a native
/// render size (`larp_gpu::dlss` answers it as Quality there anyway).
fn hidden(def: &larp_game::settings::Setting, index: usize) -> bool {
    matches!(def.target, Target::UpscalerScale)
        && pick(index).is_some_and(|i| def.choices[i].value >= 0.98)
        && larp_gpu::console::current() == larp_gpu::console::Console::SeriesS
}

/// The next choice from `from` by `step` (1 or `n - 1`) of `n`, past those
/// the menu leaves out.
fn step_choice(def: &larp_game::settings::Setting, from: usize, step: usize, n: usize) -> usize {
    let mut at = from;
    for _ in 0..n {
        at = (at + step) % n;
        if !hidden(def, at) {
            break;
        }
    }
    at
}

/// The menu's share of a poll of the input (without raw keyboard keys).
pub fn input(held: u32, anything: bool) -> bool {
    input_with_keys(held, anything, &[])
}

/// The menu's share of a poll of the input: `held` actions, `anything` pressed,
/// and `raw_vks` (currently held keyboard virtual keys for live key rebinding).
/// Returns true if the title is to get no input from this poll.
pub fn input_with_keys(held: u32, anything: bool, raw_vks: &[u8]) -> bool {
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return false;
    };

    // While listening for a rebind, capture the next keyboard key or Mouse1..Mouse5 click.
    if s.menu.open
        && let Some(mut rb) = s.menu.rebind
    {
        if rb.wait_release {
            mnk::set_capturing_rebind(false);
            let _ = mnk::take_rebind_mouse_vk();
            if (held & CONFIRM) == 0 && raw_vks.is_empty() {
                rb.wait_release = false;
                s.menu.rebind = Some(rb);
                mnk::set_capturing_rebind(true);
            }
            s.menu.held = held;
            return true;
        }
        let is_modifier = |vk: u8| matches!(vk, 0x10..=0x12 | 0xA0..=0xA5);
        let key_vk = mnk::take_rebind_mouse_vk()
            .or_else(|| raw_vks.iter().copied().find(|&vk| vk != 0 && !is_modifier(vk)))
            .or_else(|| raw_vks.iter().copied().find(|&vk| vk != 0));
        if let Some(vk) = key_vk {
            mnk::set_capturing_rebind(false);
            if vk == 0x79 /* VK_F10 */ {
                close(s);
                s.menu.held = held;
                return true;
            }
            s.menu.rebind = None;
            s.menu.rebind_swallow = true;
            let meta = mnk::CONTROLS[rb.control_idx];
            if vk == 0x1B /* Esc */ {
                s.menu.note = Some("Rebind cancelled.".to_owned());
            } else if vk == 0x2E /* Delete */ {
                s.menu.note = Some(match mnk::set_binding(meta.key, None) {
                    Ok(path) => format!(
                        "Cleared {} (saved {}).",
                        meta.label,
                        path.file_name().and_then(|n| n.to_str()).unwrap_or("bindings.ini")
                    ),
                    Err(e) => format!("Cleared {}, could not save ({e}).", meta.label),
                });
            } else {
                let name = mnk::vk_name(vk);
                s.menu.note = Some(match mnk::set_binding(meta.key, Some(vk)) {
                    Ok(path) => format!(
                        "Bound {} -> {name} ({}).",
                        meta.label,
                        path.file_name().and_then(|n| n.to_str()).unwrap_or("bindings.ini")
                    ),
                    Err(e) => format!("Could not bind {} -> {name} ({e}).", meta.label),
                });
            }
            show(s);
        }
        s.menu.held = held;
        return true;
    }

    if s.menu.open && s.menu.rebind_swallow {
        let _ = mnk::take_rebind_mouse_vk();
        if raw_vks.is_empty() && held == 0 {
            s.menu.rebind_swallow = false;
        }
        s.menu.held = held;
        return true;
    }

    let pressed = held & !s.menu.held;
    s.menu.held = held;
    if pressed & FIRST_PERSON != 0
        && let Some(o) = s.opts.iter().position(|o| o.def.target == Target::FirstPerson)
    {
        change(s, o, Some(usize::from(!crate::firstperson::on())));
        if s.menu.open {
            show(s);
        }
    }
    if pressed & TOGGLE != 0 {
        if s.menu.open {
            close(s);
        } else {
            if larp_gpu::vr::active() {
                s.menu.page = VR_PAGE;
            }
            s.menu.open = true;
            s.menu.swallow = false;
            show(s);
        }
        return true;
    }
    if !s.menu.open {
        if s.menu.swallow && anything {
            return true;
        }
        s.menu.swallow = false;
        return false;
    }
    let now = Instant::now();
    let mut act = pressed;
    match s.menu.repeat {
        _ if pressed & DIRECTIONS != 0 => {
            let d = pressed & DIRECTIONS;
            s.menu.repeat = Some((d & d.wrapping_neg(), now + REPEAT_AFTER));
        }
        Some((d, _)) if held & d == 0 => s.menu.repeat = None,
        Some((d, at)) if now >= at => {
            act |= d;
            s.menu.repeat = Some((d, now + REPEAT_EVERY));
        }
        _ => {}
    }
    if act != 0 {
        act_on(s, act);
        if s.menu.open {
            show(s);
        }
    }
    true
}

fn close(s: &mut State) {
    mnk::set_capturing_rebind(false);
    s.menu.open = false;
    s.menu.edit = None;
    s.menu.rebind = None;
    s.menu.rebind_swallow = false;
    s.menu.repeat = None;
    s.menu.note = None;
    s.menu.swallow = true;
    overlay::hide();
}

fn control_choice_count(row: ControlRow) -> usize {
    match row {
        ControlRow::AimSensitivity => AIM_SENS_STEPS.len(),
        ControlRow::StickSensitivity => STICK_SENS_STEPS.len(),
        ControlRow::InvertY
        | ControlRow::KeyboardDriving
        | ControlRow::NativeActions
        | ControlRow::WheelWeaponSwitch => 2,
        ControlRow::SprintMode => mnk::SprintMode::ALL.len(),
        ControlRow::VehicleAutoCenter => 3,
        ControlRow::PromptStyle => mnk::PromptMode::ALL.len(),
        ControlRow::Bind(_) | ControlRow::ResetDefaults => 0,
    }
}

fn control_current_idx(row: ControlRow) -> usize {
    match row {
        ControlRow::AimSensitivity => nearest_idx(AIM_SENS_STEPS, mnk::aim_sensitivity()),
        ControlRow::StickSensitivity => nearest_idx(STICK_SENS_STEPS, mnk::stick_sensitivity()),
        ControlRow::InvertY => usize::from(mnk::invert_y()),
        ControlRow::SprintMode => mnk::SprintMode::ALL
            .iter()
            .position(|&m| m == mnk::sprint_mode())
            .unwrap_or(0),
        ControlRow::KeyboardDriving => usize::from(mnk::keyboard_driving_setting()),
        ControlRow::VehicleAutoCenter => match mnk::vehicle_auto_center_mode() {
            AutoCenterMode::Off => 0,
            AutoCenterMode::Auto => 1,
            AutoCenterMode::On => 2,
        },
        ControlRow::NativeActions => usize::from(mnk::native_actions_enabled()),
        ControlRow::WheelWeaponSwitch => usize::from(mnk::wheel_weapon_switch_enabled()),
        ControlRow::PromptStyle => mnk::PromptMode::ALL
            .iter()
            .position(|&m| m == mnk::prompt_mode())
            .unwrap_or(0),
        ControlRow::Bind(_) | ControlRow::ResetDefaults => 0,
    }
}

fn control_choice_text(row: ControlRow, idx: usize) -> String {
    match row {
        ControlRow::AimSensitivity => {
            format!("{:.4}", AIM_SENS_STEPS[idx.min(AIM_SENS_STEPS.len() - 1)])
        }
        ControlRow::StickSensitivity => {
            format!("{:.3}", STICK_SENS_STEPS[idx.min(STICK_SENS_STEPS.len() - 1)])
        }
        ControlRow::InvertY
        | ControlRow::KeyboardDriving
        | ControlRow::NativeActions
        | ControlRow::WheelWeaponSwitch => {
            if idx != 0 { "on" } else { "off" }.to_owned()
        }
        ControlRow::SprintMode => mnk::SprintMode::ALL
            .get(idx)
            .copied()
            .unwrap_or_default()
            .as_str()
            .to_owned(),
        ControlRow::VehicleAutoCenter => match idx {
            0 => "off",
            1 => "auto (1.5s)",
            _ => "on",
        }
        .to_owned(),
        ControlRow::PromptStyle => mnk::PromptMode::ALL
            .get(idx)
            .copied()
            .unwrap_or_default()
            .as_str()
            .to_owned(),
        ControlRow::Bind(_) | ControlRow::ResetDefaults => String::new(),
    }
}

fn apply_control_choice(s: &mut State, row: ControlRow, idx: usize) {
    let file_label = |p: &std::path::Path| {
        p.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("bindings.ini")
            .to_owned()
    };
    let res = match row {
        ControlRow::AimSensitivity => {
            let v = AIM_SENS_STEPS[idx.min(AIM_SENS_STEPS.len() - 1)];
            mnk::set_aim_sensitivity(v).map(|p| format!("AimSensitivity -> {v:.4} ({})", file_label(&p)))
        }
        ControlRow::StickSensitivity => {
            let v = STICK_SENS_STEPS[idx.min(STICK_SENS_STEPS.len() - 1)];
            mnk::set_stick_sensitivity(v).map(|p| format!("Sensitivity -> {v:.3} ({})", file_label(&p)))
        }
        ControlRow::InvertY => {
            let on = idx != 0;
            mnk::set_invert_y(on).map(|p| {
                format!("InvertY -> {} ({})", if on { "on" } else { "off" }, file_label(&p))
            })
        }
        ControlRow::SprintMode => {
            let mode = mnk::SprintMode::ALL.get(idx).copied().unwrap_or_default();
            mnk::set_sprint_mode(mode)
                .map(|p| format!("SprintMode -> {} ({})", mode.as_str(), file_label(&p)))
        }
        ControlRow::KeyboardDriving => {
            let on = idx != 0;
            mnk::set_keyboard_driving(on).map(|p| {
                format!("KeyboardDriving -> {} ({})", if on { "on" } else { "off" }, file_label(&p))
            })
        }
        ControlRow::VehicleAutoCenter => {
            let mode = match idx {
                0 => AutoCenterMode::Off,
                1 => AutoCenterMode::Auto,
                _ => AutoCenterMode::On,
            };
            mnk::set_vehicle_auto_center_mode(mode)
                .map(|p| format!("VehicleAutoCenter -> {} ({})", mode.as_str(), file_label(&p)))
        }
        ControlRow::NativeActions => {
            let on = idx != 0;
            mnk::set_native_actions_enabled(on).map(|p| {
                format!("NativeActions -> {} ({})", if on { "on" } else { "off" }, file_label(&p))
            })
        }
        ControlRow::WheelWeaponSwitch => {
            let on = idx != 0;
            mnk::set_wheel_weapon_switch_enabled(on).map(|p| {
                format!(
                    "WheelWeaponSwitch -> {} ({})",
                    if on { "on" } else { "off" },
                    file_label(&p)
                )
            })
        }
        ControlRow::PromptStyle => {
            let mode = mnk::PromptMode::ALL.get(idx).copied().unwrap_or_default();
            mnk::set_prompt_mode(mode).map(|p| {
                format!("Prompts -> {} (next start, {})", mode.as_str(), file_label(&p))
            })
        }
        ControlRow::Bind(_) | ControlRow::ResetDefaults => return,
    };
    s.menu.note = Some(match res {
        Ok(msg) => msg,
        Err(e) => format!("Could not save bindings.ini ({e})."),
    });
}

fn act_on_controls(s: &mut State, act: u32) {
    let list = control_rows();
    let at = s.menu.cursor[CONTROLS_PAGE].min(list.len().saturating_sub(1));
    let Some(&row) = list.get(at) else { return };
    s.menu.note = None;

    if let Some(e) = s.menu.edit {
        let n = control_choice_count(row).max(1);
        if act & (UP | LEFT) != 0 {
            s.menu.edit = Some((e + n - 1) % n);
        } else if act & (DOWN | RIGHT) != 0 {
            s.menu.edit = Some((e + 1) % n);
        } else if act & CONFIRM != 0 {
            s.menu.edit = None;
            apply_control_choice(s, row, e);
        } else if act & BACK != 0 {
            s.menu.edit = None;
        }
        return;
    }

    if act & UP != 0 {
        s.menu.cursor[CONTROLS_PAGE] = (at + list.len() - 1) % list.len();
    } else if act & DOWN != 0 {
        s.menu.cursor[CONTROLS_PAGE] = (at + 1) % list.len();
    } else if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (s.menu.page + PAGE_COUNT - 1) % PAGE_COUNT;
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (s.menu.page + 1) % PAGE_COUNT;
    } else if act & CONFIRM != 0 {
        if !mnk::enabled() {
            s.menu.note = Some("Mouse & Keyboard inactive (check Enabled=1 or bindings.ini syntax).".to_owned());
            return;
        }
        match row {
            ControlRow::Bind(i) => {
                s.menu.rebind = Some(Rebind { control_idx: i, wait_release: true });
                return;
            }
            ControlRow::ResetDefaults => {
                s.menu.note = Some(match mnk::reset_defaults() {
                    Ok(p) => format!(
                        "Reset controls to defaults ({}).",
                        p.file_name().and_then(|n| n.to_str()).unwrap_or("bindings.ini")
                    ),
                    Err(e) => format!("Could not reset bindings.ini ({e})."),
                });
            }
            _ => s.menu.edit = Some(control_current_idx(row)),
        }
    } else if act & BACK != 0 {
        close(s);
        return;
    }

    let page = s.menu.page;
    let at = s.menu.cursor[page];
    let top = &mut s.menu.top[page];
    if at < *top {
        *top = at;
    } else if at >= *top + VISIBLE {
        *top = at + 1 - VISIBLE;
    }
}

fn act_on_vr(s: &mut State, act: u32) {
    let at = s.menu.cursor[VR_PAGE].min(VR_ROWS.len().saturating_sub(1));
    let row = VR_ROWS[at];
    s.menu.note = None;
    if let Some(e) = s.menu.edit {
        let n = vr_choices(s, row).len().max(1);
        if act & (UP | LEFT) != 0 {
            s.menu.edit = Some((e + n - 1) % n);
        } else if act & (DOWN | RIGHT) != 0 {
            s.menu.edit = Some((e + 1) % n);
        } else if act & CONFIRM != 0 {
            s.menu.edit = None;
            vr_apply(s, row, e);
        } else if act & BACK != 0 {
            s.menu.edit = None;
        }
        return;
    }
    if act & UP != 0 {
        s.menu.cursor[VR_PAGE] = (at + VR_ROWS.len() - 1) % VR_ROWS.len();
    } else if act & DOWN != 0 {
        s.menu.cursor[VR_PAGE] = (at + 1) % VR_ROWS.len();
    } else if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (s.menu.page + PAGE_COUNT - 1) % PAGE_COUNT;
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (s.menu.page + 1) % PAGE_COUNT;
    } else if act & CONFIRM != 0 {
        if matches!(row, VrRow::Recenter) {
            larp_gpu::vr::recenter();
            s.menu.note = Some("VR view recentered.".to_owned());
        } else {
            s.menu.edit = Some(vr_current_idx(s, row));
        }
    } else if act & BACK != 0 {
        close(s);
        return;
    }
    let page = s.menu.page;
    let at = s.menu.cursor[page];
    let top = &mut s.menu.top[page];
    if at < *top {
        *top = at;
    } else if at >= *top + VISIBLE {
        *top = at + 1 - VISIBLE;
    }
}

fn act_on(s: &mut State, act: u32) {
    let page = s.menu.page;
    if page == CONTROLS_PAGE {
        act_on_controls(s, act);
        return;
    }
    if page == VR_PAGE {
        act_on_vr(s, act);
        return;
    }
    let list = on_page(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let Some(&o) = list.get(at) else { return };
    s.menu.note = None;
    if let Some(e) = s.menu.edit {
        let def = s.opts[o].def;
        let n = def.choices.len() + 1;
        if act & (UP | LEFT) != 0 {
            s.menu.edit = Some(step_choice(def, e, n - 1, n));
        } else if act & (DOWN | RIGHT) != 0 {
            s.menu.edit = Some(step_choice(def, e, 1, n));
        } else if act & CONFIRM != 0 {
            s.menu.edit = None;
            if !hidden(def, e) {
                change(s, o, pick(e));
            }
        } else if act & BACK != 0 {
            s.menu.edit = None;
        }
        return;
    }
    if act & UP != 0 {
        s.menu.cursor[page] = (at + list.len() - 1) % list.len();
    } else if act & DOWN != 0 {
        s.menu.cursor[page] = (at + 1) % list.len();
    } else if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (page + PAGE_COUNT - 1) % PAGE_COUNT;
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (page + 1) % PAGE_COUNT;
    } else if act & CONFIRM != 0 {
        match s.opts[o].def.env.filter(|_| s.opts[o].env.is_some()) {
            Some(var) => {
                s.menu.note = Some(format!(
                    "Fixed by {var} in the environment: not changed here."
                ))
            }
            None => s.menu.edit = Some(index(s.opts[o].wanted)),
        }
    } else if act & BACK != 0 {
        close(s);
        return;
    }
    let page = s.menu.page;
    let at = s.menu.cursor[page];
    let top = &mut s.menu.top[page];
    if at < *top {
        *top = at;
    } else if at >= *top + VISIBLE {
        *top = at + 1 - VISIBLE;
    }
}

/// The file's value of option `o` becomes `to`: written to the file at
/// once, and given to the title at once or at the next start.
fn change(s: &mut State, o: usize, to: Pick) {
    let opt = &mut s.opts[o];
    if opt.wanted == to {
        return;
    }
    let (was, def) = (opt.text(opt.wanted), opt.def);
    opt.wanted = to;
    let text = to.map_or("default", |i| def.choices[i].text);
    s.file.set(def.key, text, def.page);
    let saved = match save(&s.path, &s.file.text()) {
        Ok(()) => format!("written to {}", s.path.display()),
        Err(e) => format!("not written to {} ({e})", s.path.display()),
    };
    let opt = &mut s.opts[o];
    let when = match opt.when(s.live) {
        w @ (When::Now | When::Reset) if !def.target.in_block() => {
            opt.running = to;
            super::ours(def.target, to.map(|i| def.choices[i].value));
            if w == When::Now { "at once, by the layer" } else { "at the title's frame reset, which the layer asks for" }
                .to_owned()
        }
        w @ (When::Now | When::Reset) => {
            opt.queued = Some(to);
            QUEUED.store(true, std::sync::atomic::Ordering::Release);
            if w == When::Now { "at once" } else { "at once, by the title's frame reset" }.to_owned()
        }
        When::Start(why) => format!("at the next start ({why})"),
    };
    println!(
        "settings       menu: {} {} -> {}, {when}; {saved}",
        def.key,
        was,
        opt.text(to)
    );
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let line = lines.last_mut().expect("one line at least");
        if !line.is_empty() && line.len() + 1 + word.len() > width {
            lines.push(word.to_owned());
        } else {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
    }
    lines
}

fn span(column: u16, text: impl Into<String>, tone: Tone) -> Span {
    Span { column, text: text.into(), tone }
}

fn row(band: Band, spans: Vec<Span>) -> Row {
    Row { band, spans }
}

fn rule() -> Row {
    row(Band::Rule, Vec::new())
}

fn when_text(when: When) -> (&'static str, Tone) {
    match when {
        When::Now => ("now", Tone::Now),
        When::Reset => ("now, resets", Tone::Now),
        When::Start(_) => ("next start", Tone::Later),
    }
}

fn title_bar(page: usize) -> Row {
    let mut title = vec![span(1, "Settings", Tone::Heading)];
    let mut column = 36;
    for (i, name) in ["Picture", "Untested", "Controls", "VR"].iter().enumerate() {
        let tone = if i == page { Tone::Value } else { Tone::Dim };
        let text = if i == page {
            format!("[{name}]")
        } else {
            format!(" {name} ")
        };
        let width = text.len() as u16 + 1;
        title.push(span(column, text, tone));
        column += width;
    }
    row(Band::Title, title)
}

fn control_row_view(r: ControlRow) -> (&'static str, String, &'static str, &'static str) {
    match r {
        ControlRow::AimSensitivity => (
            "Aim sensitivity",
            format!("{:.4}", mnk::aim_sensitivity()),
            "now",
            "1:1 native mouse sensitivity (rad/count). Hotkeys: [ / ] adjust live.",
        ),
        ControlRow::StickSensitivity => (
            "Stick sensitivity",
            format!("{:.3}", mnk::stick_sensitivity()),
            "now",
            "Mouse-to-right-stick speed (used on weapon wheel and Alt RightStickMouse).",
        ),
        ControlRow::InvertY => (
            "Invert Y",
            if mnk::invert_y() { "on" } else { "off" }.to_owned(),
            "now",
            "Invert vertical 1:1 mouse aiming.",
        ),
        ControlRow::SprintMode => (
            "Sprint mode",
            mnk::sprint_mode().as_str().to_owned(),
            "now",
            "Optional Auto-Sprint mode: tap (auto-tap A), holda (hold A), click/hold (LS for Standard FPS).",
        ),
        ControlRow::KeyboardDriving => (
            "Keyboard driving",
            if mnk::keyboard_driving_setting() { "on" } else { "off" }.to_owned(),
            "now",
            "W/S gas/brake, Shift/Ctrl lean, Space handbrake (boats keep jump), Q/E aircraft yaw. F5 toggles.",
        ),
        ControlRow::VehicleAutoCenter => (
            "Vehicle auto-center",
            match mnk::vehicle_auto_center_mode() {
                AutoCenterMode::Off => "off",
                AutoCenterMode::Auto => "auto (1.5s)",
                AutoCenterMode::On => "on",
            }
            .to_owned(),
            if crate::vehicle::auto_center_hook_active() { "now" } else { "next start" },
            "Vehicle follow camera: auto (1.5s mouse hold), off (never), or on (stock). F8 cycles live.",
        ),
        ControlRow::NativeActions => (
            "Native PC actions",
            if mnk::native_actions_enabled() { "on" } else { "off" }.to_owned(),
            "now",
            "Surgical the title native controls: wheel weapon switch, H headlights, G quick-throw, X shoulder, Ctrl dive, RMB car aim.",
        ),
        ControlRow::WheelWeaponSwitch => (
            "Wheel weapon switch",
            if mnk::wheel_weapon_switch_enabled() { "on" } else { "off" }.to_owned(),
            "now",
            "Scroll wheel cycles weapons on foot and items inside Weapon Wheel (Map zoom and Menus unaffected).",
        ),
        ControlRow::PromptStyle => (
            "Button prompts",
            mnk::prompt_mode().as_str().to_owned(),
            "next start",
            "On-screen icon style: auto (PC key caps with bindings.ini), keys, xbox, or playstation.",
        ),
        ControlRow::Bind(i) => {
            let m = mnk::CONTROLS[i];
            (m.label, mnk::format_binding(m.key), "rebind", m.about)
        }
        ControlRow::ResetDefaults => (
            "Reset controls to defaults",
            "press Enter".to_owned(),
            "now",
            "Restore all default Mouse & Keyboard settings and bindings in bindings.ini.",
        ),
    }
}

fn show_controls(s: &State) {
    let list = control_rows();
    let at = s.menu.cursor[CONTROLS_PAGE].min(list.len().saturating_sub(1));
    let top = s.menu.top[CONTROLS_PAGE];
    let mut rows = Vec::new();
    rows.push(title_bar(CONTROLS_PAGE));
    rows.push(row(
        Band::Plain,
        vec![
            span(1, "Live Mouse & Keyboard (set in-game Controls preset to Classic).", Tone::Dim),
            span(WHEN_AT + 6, format!("{}/{}", at + 1, list.len()), Tone::Dim),
        ],
    ));
    rows.push(rule());

    for slot in 0..VISIBLE {
        let Some(&item) = list.get(top + slot) else {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        };
        let selected = top + slot == at;
        let (label, value, when, _) = control_row_view(item);
        let label_tone = if selected { Tone::Heading } else { Tone::Text };
        let when_tone = match when {
            "next start" => Tone::Later,
            "rebind" => Tone::Dim,
            _ => Tone::Now,
        };
        let mut spans = vec![span(LABEL_AT, label, label_tone)];
        if selected && s.menu.rebind.is_some() {
            spans.push(span(VALUE_AT, "[ Press key... ]", Tone::Later));
            spans.push(span(WHEN_AT, "listening", Tone::Later));
        } else if let Some(e) = s.menu.edit.filter(|_| selected) {
            spans.push(span(VALUE_AT, format!("< {} >", control_choice_text(item, e)), Tone::Value));
            spans.push(span(WHEN_AT, when, when_tone));
        } else {
            spans.push(span(VALUE_AT, value, Tone::Value));
            spans.push(span(WHEN_AT, when, when_tone));
        }
        rows.push(row(if selected { Band::Selected } else { Band::Plain }, spans));
    }

    rows.push(rule());
    let about_text = list.get(at).map_or("", |&item| control_row_view(item).3);
    let mut about = wrap(about_text, (COLUMNS - 2) as usize);
    about.resize(ABOUT_ROWS, String::new());
    for line in about.into_iter().take(ABOUT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, Tone::Text)]));
    }

    let effect_text = if s.menu.rebind.is_some() {
        "Press any keyboard key or Mouse1..Mouse5 to bind. Esc cancels; Delete clears.".to_owned()
    } else if let Some(ControlRow::Bind(i)) = list.get(at).copied() {
        format!("Default: {}. Applies immediately and saves to bindings.ini.", mnk::CONTROLS[i].default_text)
    } else {
        "Applies immediately and saves to bindings.ini. Hotkeys: F5 on-foot, F6 cursor, F8 auto-center, [/] sens.".to_owned()
    };
    let mut effect = wrap(&effect_text, (COLUMNS - 2) as usize);
    effect.resize(EFFECT_ROWS, String::new());
    for line in effect.into_iter().take(EFFECT_ROWS) {
        rows.push(row(
            Band::Plain,
            vec![span(1, line, if s.menu.rebind.is_some() { Tone::Later } else { Tone::Now })],
        ));
    }

    let status = s.menu.note.clone().unwrap_or_else(|| match mnk::bindings_path() {
        Some(p) => format!("File: {}", p.display()),
        None => "Inactive: Mouse & Keyboard disabled (LARP_MNK=0, Enabled=0, or invalid bindings.ini).".to_owned(),
    });
    let max_status = (COLUMNS - 2) as usize;
    let status = if status.chars().count() > max_status {
        let tail: String = status
            .chars()
            .rev()
            .take(max_status - 3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("...{tail}")
    } else {
        status
    };
    rows.push(row(Band::Plain, vec![span(1, status, Tone::Later)]));
    rows.push(rule());
    let hints = if s.menu.rebind.is_some() {
        "Press key or Mouse1-5   Esc cancel   Delete clear"
    } else if s.menu.edit.is_some() {
        "Left/Right choose   A/Enter set   B/Esc cancel"
    } else {
        "Up/Down move  Left/Right tab  Enter edit/rebind  Esc close  F10 hide"
    };
    rows.push(row(Band::Plain, vec![span(1, hints, Tone::Dim)]));
    overlay::show(Panel { columns: COLUMNS, rows });
}

fn show_vr(s: &State) {
    let at = s.menu.cursor[VR_PAGE].min(VR_ROWS.len().saturating_sub(1));
    let top = s.menu.top[VR_PAGE];
    let mut rows = Vec::new();
    rows.push(title_bar(VR_PAGE));
    rows.push(row(
        Band::Plain,
        vec![
            span(1, "Live PCVR settings (auto-saved to vr_settings.ini).", Tone::Dim),
            span(WHEN_AT + 6, format!("{}/{}", at + 1, VR_ROWS.len()), Tone::Dim),
        ],
    ));
    rows.push(rule());
    for slot in 0..VISIBLE {
        let Some(&item) = VR_ROWS.get(top + slot) else {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        };
        let selected = top + slot == at;
        let (label, _) = vr_row_meta(item);
        let choices = vr_choices(s, item);
        let cur = vr_current_idx(s, item).min(choices.len().saturating_sub(1));
        let label_tone = if selected { Tone::Heading } else { Tone::Text };
        let mut spans = vec![span(LABEL_AT, label, label_tone)];
        if let Some(e) = s.menu.edit.filter(|_| selected) {
            let txt = choices.get(e).map(String::as_str).unwrap_or("");
            spans.push(span(VALUE_AT, format!("< {txt} >"), Tone::Value));
        } else {
            let txt = choices.get(cur).map(String::as_str).unwrap_or("");
            spans.push(span(VALUE_AT, txt.to_owned(), Tone::Value));
        }
        let (when_txt, when_tone) = match item {
            VrRow::Resolution | VrRow::ConsoleProfile => ("restart", Tone::Dim),
            _ => ("now", Tone::Now),
        };
        spans.push(span(WHEN_AT, when_txt, when_tone));
        rows.push(row(if selected { Band::Selected } else { Band::Plain }, spans));
    }
    rows.push(rule());
    let about_text = VR_ROWS.get(at).map_or("", |&item| vr_row_meta(item).1);
    let mut about = wrap(about_text, (COLUMNS - 2) as usize);
    about.resize(ABOUT_ROWS, String::new());
    for line in about.into_iter().take(ABOUT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, Tone::Text)]));
    }
    let note = s.menu.note.as_deref().unwrap_or("Applies immediately and saves to vr_settings.ini.");
    rows.push(row(Band::Plain, vec![span(1, note, Tone::Now)]));
    rows.push(rule());
    let hints = if s.menu.edit.is_some() {
        "Left/Right choose   A/Enter set   B/Esc cancel"
    } else {
        "Up/Down move  Left/Right tab  A/Enter edit  B/Esc close  F10 hide"
    };
    rows.push(row(Band::Plain, vec![span(1, hints, Tone::Dim)]));
    overlay::show(Panel { columns: COLUMNS, rows });
}

/// The panel for the menu as it stands, shown from the next present.
fn show(s: &State) {
    let page = s.menu.page;
    if page == CONTROLS_PAGE {
        show_controls(s);
        return;
    }
    if page == VR_PAGE {
        show_vr(s);
        return;
    }
    let list = on_page(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let top = s.menu.top[page];
    let mut rows = Vec::new();
    rows.push(title_bar(page));
    let about_page = match PAGES[page] {
        Page::Picture => "Read in the title's code.",
        Page::Untested => "Read by the title; their effect on this host is not known.",
    };
    rows.push(row(
        Band::Plain,
        vec![
            span(1, about_page, Tone::Dim),
            span(WHEN_AT + 6, format!("{}/{}", at + 1, list.len()), Tone::Dim),
        ],
    ));
    rows.push(rule());
    for slot in 0..VISIBLE {
        let Some(&o) = list.get(top + slot) else {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        };
        let opt = &s.opts[o];
        let selected = top + slot == at;
        let label_tone = if selected { Tone::Heading } else { Tone::Text };
        let mut spans = vec![span(LABEL_AT, opt.def.label, label_tone)];
        match (&opt.env, s.menu.edit.filter(|_| selected)) {
            (Some((text, _)), _) => {
                spans.push(span(VALUE_AT, text.clone(), Tone::Fixed));
                spans.push(span(WHEN_AT, "environment", Tone::Fixed));
            }
            (None, Some(e)) => {
                spans.push(span(
                    VALUE_AT,
                    format!("< {} >", opt.text(pick(e))),
                    Tone::Value,
                ));
                let (w, t) = when_text(opt.when(s.live));
                spans.push(span(WHEN_AT, w, t));
            }
            (None, None) => {
                spans.push(span(VALUE_AT, opt.text(opt.wanted), Tone::Value));
                let (w, t) = when_text(opt.when(s.live));
                spans.push(span(WHEN_AT, w, t));
            }
        }
        rows.push(row(
            if selected {
                Band::Selected
            } else {
                Band::Plain
            },
            spans,
        ));
    }
    rows.push(rule());
    let selected = list.get(at).map(|&o| &s.opts[o]);
    let mut about = selected.map_or_else(Vec::new, |o| wrap(o.def.about, (COLUMNS - 2) as usize));
    about.resize(ABOUT_ROWS, String::new());
    for line in about.into_iter().take(ABOUT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, Tone::Text)]));
    }
    let (effect, effect_tone, state_line) = match selected {
        Some(o) => match (&o.env, o.def.env) {
            (Some((text, _)), Some(var)) => (
                format!("Fixed by {var}={text} in the environment; the file's value is not used."),
                Tone::Fixed,
                String::new(),
            ),
            _ => {
                let when = o.when(s.live);
                let tone = if matches!(when, When::Now | When::Reset) {
                    Tone::Now
                } else {
                    Tone::Later
                };
                let running = if o.wanted != o.running && !matches!(when, When::Now | When::Reset) {
                    format!("This run: {}.", o.text(o.running))
                } else {
                    super::ours_status(o.def.target)
                };
                (file::when(when), tone, running)
            }
        },
        None => (String::new(), Tone::Dim, String::new()),
    };
    let mut effect = wrap(&effect, (COLUMNS - 2) as usize);
    effect.resize(EFFECT_ROWS, String::new());
    for line in effect.into_iter().take(EFFECT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, effect_tone)]));
    }
    let line = s.menu.note.clone().unwrap_or(state_line);
    rows.push(row(Band::Plain, vec![span(1, line, Tone::Later)]));
    if s.manager.is_none() && selected.is_some_and(|o| o.def.target.in_block()) {
        let last = rows.len() - 1;
        rows[last] = row(
            Band::Plain,
            vec![span(
                1,
                "No hooks for this build: the title's settings are not changed.",
                Tone::Fixed,
            )],
        );
    }
    rows.push(rule());
    let hints = if s.menu.edit.is_some() {
        "Left/Right choose   A/Enter set   B/Esc cancel"
    } else {
        "Up/Down move   Left/Right page   A/Enter change   B/Esc close   F10 hide"
    };
    rows.push(row(Band::Plain, vec![span(1, hints, Tone::Dim)]));
    overlay::show(Panel {
        columns: COLUMNS,
        rows,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The screen effects' help texts carry their warnings: each is shown whole in the
    /// panel's rows for it, and each label fits before the value's column.
    #[test]
    fn the_screen_effects_help_fits_the_panel() {
        for key in ["depth_of_field", "vignette", "aim_vignette", "dark_edges", "heat_haze"] {
            let def = larp_game::settings::SETTINGS.iter().find(|s| s.key == key).expect(key);
            let about = wrap(def.about, (COLUMNS - 2) as usize);
            assert!(about.len() <= ABOUT_ROWS, "{key}: {about:?}");
            assert!(def.about.starts_with("Experimental"), "{key}");
            assert!(def.label.chars().count() < usize::from(VALUE_AT - LABEL_AT), "{key}");
        }
    }
}
