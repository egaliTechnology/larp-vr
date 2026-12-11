//! Frame generation between the title's presented frames, by one of two
//! generators: NVIDIA's DLSS frame generation, through NVIDIA Streamline
//! ([`crate::streamline`]), or AMD's FSR frame generation
//! ([`crate::fsrfg`]). How many frames are generated to each of
//! the title's (none, or one, two or three: 2x to 4x) and by which
//! generator are asked for at any time ([`ask`], [`ask_generator`], from the
//! layer's settings: at the start and from its menu), within what the
//! generator offers ([`offered`]: DLSS up to three, FSR one); off until
//! asked. Unless one is named, DLSS generates where Streamline is loaded
//! and offers it, else FSR where AMD's runtime does. Either generator works
//! with either of the layer's upscalers: both answer the title's upscaler
//! dispatch, which gives frame generation its inputs.
//!
//! The two differ in who shows the frames. With DLSS, Streamline does: the
//! swap chain is its proxy, a frame's camera and inputs are given to it
//! ([`streamline_frame`]) and the title's present, made as it always is,
//! becomes the generated frames and the title's own, each shown at its time
//! by Streamline's pacing. With FSR the layer does: the context is made and
//! driven through AMD's runtime ([`crate::ffx`]), it writes into pictures of
//! ours, and a thread of ours shows them (below). Both need the same three
//! things of each of the title's frames:
//!
//! - its depth and motion vectors, which the title names in its upscaler
//!   dispatch and may write again before its present: [`dispatched`] copies
//!   them, in the title's list where the dispatch stands, into textures of
//!   ours;
//! - its camera, read from the title's viewport record at the same point
//!   (through what `apps/larp` set with [`set_camera_source`]);
//! - its final picture, which is what the title presents: [`present`].
//!
//! The title records a frame's dispatch, submits its lists and presents on
//! different threads, and it records the next frame while this one is still
//! to be presented; so what [`dispatched`] gathers waits by title list until
//! that list is submitted ([`submitted`], on the thread that also presents).
//!
//! With FSR, at a present the frames between the last picture and this one
//! are generated on a list of ours and the first is shown at once; the others
//! and the title's own picture, kept in a texture of ours, are shown at
//! even steps of the title's frame time by a thread of ours ([`pacer`]).
//! The title's present call never waits for any of it.
//!
//! Where the title presents more planes than its picture (`crate::planes`:
//! its interface, of another size), frames are generated from the picture
//! alone, at its own size. The other planes are copied into textures of
//! ours at the present, since the title draws into its own again before
//! the last of the frame's pictures is shown, and every picture shown is
//! drawn over the window with those copies blended over it: the generated
//! ones carry the interface of the frame they lead up to, and no interface
//! goes through the generation.
//!
//! A count asked for is taken at the title's next present ([`switch`]),
//! the one point where nothing of ours is between two of its frames but
//! what still waits to be shown of the last, which every present catches
//! up with:
//!
//! - FSR on: the presenting side ([`Presenting`]) is made there and the
//!   pacer started; inputs gathered before are let go, so the first frame
//!   generated to is one whose dispatch was copied after; the context is
//!   made at the first frame with inputs;
//! - FSR off: what waits of the last frame is caught up with, our lists are
//!   waited for, and the presenting side, the context, our pictures and
//!   input copies are released; the title's presents go the plain way, as
//!   in a run that never had frame generation;
//! - DLSS on, off, or from one count to another: Streamline is given the
//!   new options ([`crate::streamline::dlssg`]); it keeps its resources
//!   while off;
//! - from one generator to the other: the one before goes off first, then
//!   the other comes on as above; the generation starts anew.
//!
//! FSR given up after failures ([`give_up`]) goes off at the next
//! present and stays off: a count asked of it later is not taken, and
//! [`offered`] says why. A context AMD's runtime refuses to make is not
//! asked of it again for the same picture, render size and flags; FSR
//! steps aside meanwhile, and DLSS does not take over.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES, ID3D12CommandAllocator, ID3D12Fence,
    ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;
use windows::core::Interface;

use crate::host::{Host, HostList, transition};
use crate::object::This;

/// The most frames generated to one of the title's (a 4x rate).
const MOST_GENERATED: u32 = 3;

/// The state our input copies are in between the lists that use them.
const INPUT_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// The state our pictures (the kept frame and the generated ones) are in
/// between the lists that use them: the two they are shown from, a copy
/// where a picture has the window's size and nothing lies over it, a draw
/// where not.
const PICTURE_REST: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_COPY_SOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0);

/// The state our copies of the planes over the picture are in between the
/// lists that use them: the one they are drawn from.
const OVER_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;

/// Evaluations that fail in a row before a generator is given up for the
/// run.
const FAILURES_TO_GIVE_UP: u32 = 8;

/// The frames FSR generates to one of the title's: the one between two of
/// them (`frame-interpolation.md`).
const FSR_MOST: u32 = 1;

/// What generates the frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Generator {
    /// NVIDIA's, through Streamline ([`crate::streamline`]), which also
    /// shows the frames.
    Dlss,
    /// AMD's, through its FidelityFX runtime ([`crate::fsrfg`]).
    Fsr,
}

impl Generator {
    const BOTH: [Generator; 2] = [Generator::Dlss, Generator::Fsr];

    fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            Generator::Dlss => "DLSS",
            Generator::Fsr => "FSR",
        }
    }
}

/// The count last given to [`ask`].
static ASKED: AtomicU32 = AtomicU32::new(0);

/// The generator last given to [`ask_generator`]: 1 DLSS, 2 FSR, 0 the
/// default.
static ASKED_GENERATOR: AtomicU32 = AtomicU32::new(0);

/// [`prepare`]'s findings by generator: the most frames it generates to one
/// of the title's, or why it is not there.
static OFFERED: [OnceLock<Result<u32, String>>; 2] = [OnceLock::new(), OnceLock::new()];

/// The versions of FSR frame generation AMD's runtime offers on the card,
/// newest first; and the one it runs for the last context made.
static FSR_VERSIONS: OnceLock<Vec<String>> = OnceLock::new();
static FSR_RUNS: Mutex<Option<String>> = Mutex::new(None);

/// Why a generator was given up for the run, once it was.
static GAVE_UP: [OnceLock<String>; 2] = [OnceLock::new(), OnceLock::new()];

/// Frame generation does without [`prepare`] only where the layer does not
/// answer the title's upscaler.
const NO_UPSCALER: &str =
    "the layer does not answer the title's upscaler, and the frame's depth and motion vectors come from its dispatch";

const NO_CAMERA_HOOK: &str = "no hook for this build (the title's viewport records): no camera";

/// `generator` can generate in this run.
fn can(generator: Generator) -> bool {
    GAVE_UP[generator.index()].get().is_none() && matches!(OFFERED[generator.index()].get(), Some(Ok(_)))
}

/// The most frames `generator` can generate to one of the title's, or why
/// it cannot in this run.
fn offered_by(generator: Generator) -> Result<u32, String> {
    if let Some(why) = GAVE_UP[generator.index()].get() {
        return Err(format!("given up for the rest of the run: {why}"));
    }
    OFFERED[generator.index()]
        .get()
        .cloned()
        .unwrap_or_else(|| Err(NO_UPSCALER.to_owned()))
        .map(|most| most_now(generator, most))
}

/// The most frames DLSS generates to one of the title's as Streamline last
/// said with its frame generation on (0: not said yet). [`prepare`] asks
/// before the swap chain is made, when Streamline may not know.
static DLSS_MOST: AtomicU32 = AtomicU32::new(0);

/// `offered`, what [`prepare`] found for `generator`, or for DLSS what
/// Streamline has said since.
fn most_now(generator: Generator, offered: u32) -> u32 {
    match (generator, DLSS_MOST.load(Relaxed)) {
        (Generator::Dlss, said) if said != 0 => said.min(MOST_GENERATED),
        _ => offered,
    }
}

/// The generator [`ask_generator`] named; unless it named one, DLSS where it
/// can generate, else FSR where it can.
fn chosen() -> Generator {
    match ASKED_GENERATOR.load(Relaxed) {
        1 => Generator::Dlss,
        2 => Generator::Fsr,
        _ if !can(Generator::Dlss) && can(Generator::Fsr) => Generator::Fsr,
        _ => Generator::Dlss,
    }
}

/// The generator that generates when frames are asked for, and the most
/// frames it can generate to one of the title's (DLSS 1 to 3, FSR 1); or
/// why there is no frame generation in this run (no upscaler of the
/// layer's, no camera hook, no Streamline, no AMD runtime, given up after
/// failures, ...).
pub fn offered() -> Result<(Generator, u32), String> {
    let generator = chosen();
    offered_by(generator).map(|most| (generator, most)).map_err(|why| {
        if ASKED_GENERATOR.load(Relaxed) == 0 {
            let fsr = offered_by(Generator::Fsr).err().unwrap_or_default();
            format!("DLSS: {why}; FSR: {fsr}")
        } else {
            format!("{}: {why}", generator.name())
        }
    })
}

/// Asks for `count` frames generated to each of the title's (0: off), from
/// any thread at any time; taken at the title's next present. What will be
/// generated: `count` within what [`offered`] says, 0 where it offers none.
pub fn ask(count: u32) -> u32 {
    ASKED.store(count.min(MOST_GENERATED), Relaxed);
    wanted().1
}

/// Asks for a generator (1 DLSS, 2 FSR; `None`: the default, DLSS where it
/// can generate, else FSR), from any thread at any time; taken at the
/// title's next present.
pub fn ask_generator(which: Option<u32>) {
    ASKED_GENERATOR.store(
        match which {
            Some(n @ (1..=2)) => n,
            _ => 0,
        },
        Relaxed,
    );
}

/// For the settings menu: how frame generation stands against what was
/// asked for, and which generator generates; empty while none is asked for.
pub fn status() -> String {
    if crate::vr::active() && !crate::vr::ofxr_allow_dlssfg() && ASKED.load(Relaxed) != 0 {
        return "off (disabled by VR Frame Gen / OFXR mode)".into();
    }
    if crate::xefg::presents() {
        return match crate::xefg::status() {
            Some((version, shown)) => {
                format!("Intel XeSS {version} {shown}x generates (chosen at startup); these entries count in a run without it.")
            }
            None => "Intel XeSS frame generation is on (chosen at startup), waiting for the upscaler's frames; these entries count in a run without it.".to_owned(),
        };
    }
    let asked = asked();
    if asked == 0 {
        return String::new();
    }
    let (generator, most) = match offered() {
        Ok(found) => found,
        Err(why) => return format!("Not there: {why}."),
    };
    // The layer's upscaler, whose dispatch gives the inputs: as the title
    // was last told, without fixing what it is told first.
    if !crate::dlss::on() {
        return "Needs the layer's upscaler (DLSS or FSR) on.".to_owned();
    }
    let count = asked.min(most);
    let mut said = if (running(), generated_each()) != (Some(generator), count) {
        format!("{}: taken at the title's next present.", generator.name())
    } else {
        match generator {
            Generator::Dlss => format!("DLSS generates {count} to each frame ({}x); Streamline shows and paces them.", count + 1),
            Generator::Fsr => format!("FSR generates {count} to each frame ({}x), by {}.", count + 1, fsr_version()),
        }
    };
    if asked > most {
        said.push_str(&format!(" Its most is {}x.", most + 1));
    }
    said
}

/// The version of FSR frame generation that runs: the one AMD's runtime
/// named for the last context made, else the newest it offers, which it
/// makes unless told otherwise.
fn fsr_version() -> String {
    held(&FSR_RUNS).clone().unwrap_or_else(|| {
        FSR_VERSIONS.get().and_then(|v| v.first()).map_or_else(|| "?".to_owned(), |v| format!("{v} (offered)"))
    })
}

/// What was asked for.
fn asked() -> u32 {
    ASKED.load(Relaxed)
}

/// The generator asked for, and the count asked for within what it offers.
fn wanted() -> (Generator, u32) {
    let generator = chosen();
    if crate::vr::active() && !crate::vr::ofxr_allow_dlssfg() {
        return (generator, 0);
    }
    match OFFERED[generator.index()].get() {
        Some(Ok(most)) if can(generator) => (generator, asked().min(most_now(generator, *most))),
        _ => (generator, 0),
    }
}

/// Whether DLSS Frame Generation through Streamline is currently requested.
/// In PCVR (`vr::active()`), DLSS-FG runs directly through NGX into OpenXR rather than Streamline's desktop swap-chain hook.
pub(crate) fn dlss_wanted() -> bool {
    !crate::vr::active() && !crate::xefg::on() && {
        let (generator, count) = wanted();
        generator == Generator::Dlss && count != 0
    }
}

/// The frames generated to each of the title's as of its last present (0:
/// off), and the generator (its index and one; 0: off); changed only by
/// [`switch`], under the lock of [`PRESENTING`], which holds a presenting
/// side exactly while they are not 0.
static GENERATED_EACH: AtomicU32 = AtomicU32::new(0);
static RUNNING: AtomicU32 = AtomicU32::new(0);

/// The frames generated to each of the title's now (0: off).
pub fn generated_each() -> u32 {
    GENERATED_EACH.load(Relaxed)
}

/// The generator that generates now.
pub fn running() -> Option<Generator> {
    Generator::BOTH.into_iter().find(|g| g.index() as u32 + 1 == RUNNING.load(Relaxed))
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title's camera for the frame it is drawing: its camera matrix (rows
/// right, up, back and position in the world; a point of the camera's
/// space times the matrix is the point in the world) and its projection's
/// near and far distance, vertical field of view in degrees and aspect.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub matrix: [[f32; 4]; 4],
    pub near: f32,
    pub far: f32,
    pub fov_degrees: f32,
    pub aspect: f32,
}

static CAMERA_SOURCE: OnceLock<fn() -> Option<Camera>> = OnceLock::new();

/// Sets what reads the title's camera on the thread that records its
/// upscaler dispatch. Without one no frame is generated.
pub fn set_camera_source(source: fn() -> Option<Camera>) {
    let _ = CAMERA_SOURCE.set(source);
}

pub(crate) fn current_camera() -> Option<Camera> {
    CAMERA_SOURCE.get().and_then(|read| read())
}

/// Asks each generator whether it is there, and keeps the answers for
/// [`offered`]: Streamline, set up when the host device was made, and AMD's
/// runtime, once [`crate::ffx::prepare`] loaded it. The lines to print:
/// each generator's answer, and what frame generation starts with.
pub fn prepare() -> Vec<String> {
    let mut lines = Vec::new();
    for generator in Generator::BOTH {
        let found = OFFERED[generator.index()]
            .get_or_init(|| match generator {
                Generator::Dlss => available_dlss(),
                Generator::Fsr => available_fsr(),
            })
            .clone();
        let name = generator.name();
        lines.push(match found {
            Ok(most) => format!(
                "frame generation by {name} available: at most {most} generated to each frame of the title ({}x){}",
                most + 1,
                match generator {
                    Generator::Dlss => String::new(),
                    Generator::Fsr => format!("; versions {}", FSR_VERSIONS.get().map_or(String::new(), |v| v.join(", "))),
                }
            ),
            Err(why) => format!("frame generation by {name} not there: {why}"),
        });
    }
    let ((generator, start), asked) = (wanted(), asked());
    let name = generator.name();
    lines.push(format!(
        "frame generation {}; changed in the layer's menu, made at the first present it is on for",
        match start {
            0 => "off at the start".to_owned(),
            n if n < asked => format!("by {name} at the start, {n} generated to each frame ({}x; asked {}x)", n + 1, asked + 1),
            n => format!("by {name} at the start, {n} generated to each frame ({}x)", n + 1),
        },
    ));
    lines
}

/// The most frames DLSS generates to one of the title's, or why it is not
/// there: Streamline with its frame generation, which it loads only on a
/// card and driver that support it.
fn available_dlss() -> Result<u32, String> {
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    if crate::vr::active() {
        let ngx = crate::dlss::ngx().ok_or_else(|| "NGX is not ready (DLSS's line says why)".to_owned())?;
        let _held = crate::dlss::lock();
        let mut caps = std::ptr::null_mut();
        // SAFETY: NGX capability probe under `crate::dlss::lock()`.
        let result = unsafe { (ngx.get_capability)(&mut caps) };
        if !crate::dlss::succeeded(result) || caps.is_null() {
            return Err(format!("NGX gave no capability parameters ({result:#x})"));
        }
        let map = crate::dlss::Map { params: caps, layout: ngx.layout };
        let avail = map.get_i32(c"FrameGeneration.Available");
        let most = map.get_u32(c"DLSSG.MultiFrameCountMax").unwrap_or(1).clamp(1, MOST_GENERATED);
        unsafe { (ngx.destroy)(caps) };
        if avail != Some(1) {
            return Err(format!("NGX DLSS-G not available (FrameGeneration.Available={avail:?}; place nvngx_dlssg.dll beside larp.exe)"));
        }
        return Ok(most);
    }
    if !crate::streamline::active() {
        return Err(crate::streamline::status().unwrap_or_else(|| "Streamline is not set up".to_owned()));
    }
    // One until Streamline says more ([`DLSS_MOST`]).
    Ok(crate::streamline::dlssg_state(None).map_or(1, |(_, _, most)| most.clamp(1, MOST_GENERATED)))
}

/// The most frames FSR generates to one of the title's, or why it is not
/// there: AMD's runtime, and a version of its frame generation for the card.
fn available_fsr() -> Result<u32, String> {
    crate::ffx::prepare().map_err(|why| format!("AMD's FidelityFX runtime is not there: {why}"))?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    let versions: Vec<String> = crate::ffx::versions(crate::ffx::CREATE_FRAMEGENERATION).into_iter().map(|(_, name)| name).collect();
    if versions.is_empty() {
        return Err("AMD's FidelityFX runtime offers no frame generation on this card".to_owned());
    }
    let _ = FSR_VERSIONS.set(versions);
    Ok(FSR_MOST)
}

/// What the layer's answer to the title's upscaler dispatch (DLSS's or
/// FSR's) knows of the frame.
pub(crate) struct Dispatched {
    /// The title's depth and motion vector textures.
    pub depth: This,
    pub vectors: This,
    /// Optional host-owned per-eye reprojected motion vectors (e.g. `dlss::stereo_mvec` in
    /// Synced Sequential Stereo), in `NON_PIXEL_SHADER_RESOURCE` state.
    pub host_vectors: Option<ID3D12Resource>,
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub vectors_scale: [f32; 2],
    /// As passed to the upscaler, in render pixels.
    pub jitter: [f32; 2],
    pub reset: bool,
    /// The two plane distances of the description (the title swaps them
    /// when its depth is inverted) and its vertical field of view, radians.
    pub planes: [f32; 2],
    pub fov: f32,
    pub depth_inverted: bool,
    pub vectors_jittered: bool,
    pub vectors_at_output: bool,
}

/// Our copies of a frame's depth and motion vectors. Whoever names them in
/// a list holds a share until the list has run.
struct InputCopies {
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
    made_for: [D3D12_RESOURCE_DESC; 2],
}

/// A frame's inputs, from its dispatch to its present.
struct Inputs {
    copies: Arc<InputCopies>,
    render: [u32; 2],
    /// The part of the motion vector texture the frame uses.
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    jitter: [f32; 2],
    reset: bool,
    planes: [f32; 2],
    fov: f32,
    depth_inverted: bool,
    vectors_jittered: bool,
    vectors_at_output: bool,
    per_eye_vectors: bool,
    camera: Option<Camera>,
}

/// A slot with no references outside the pool is safe to write again.
const COPY_SLOTS: usize = 6;
static COPIES: Mutex<Vec<Arc<InputCopies>>> = Mutex::new(Vec::new());

#[derive(Debug, PartialEq, Eq)]
enum CopySlot {
    Reuse(usize),
    Replace(usize),
    New,
}

fn copy_slot<T>(pool: &[Arc<T>], fits: impl Fn(&T) -> bool) -> Option<CopySlot> {
    let mut idle = None;
    for (index, copies) in pool.iter().enumerate() {
        if Arc::strong_count(copies) == 1 {
            if fits(copies) {
                return Some(CopySlot::Reuse(index));
            }
            idle = Some(index);
        }
    }
    idle.map(CopySlot::Replace).or_else(|| (pool.len() < COPY_SLOTS).then_some(CopySlot::New))
}

/// Inputs by title list until submission, or `None` for a dispatch whose
/// inputs could not be copied.
static PENDING: Mutex<Vec<(usize, Option<Inputs>)>> = Mutex::new(Vec::new());
static PENDING_ANY: AtomicBool = AtomicBool::new(false);

/// The inputs of the dispatch last submitted, until a present takes them.
static SUBMITTED: Mutex<Option<Inputs>> = Mutex::new(None);

// Since the last report.
/// By generator ([`Generator::index`]).
static GENERATED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static PRESENTED: AtomicU64 = AtomicU64::new(0);
static TITLE_FRAMES: AtomicU64 = AtomicU64::new(0);
/// By generator.
static FAILED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static NO_INPUTS: AtomicU64 = AtomicU64::new(0);
static NO_CAMERA: AtomicU64 = AtomicU64::new(0);
static STEPPED_ASIDE: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static COPIED: AtomicU64 = AtomicU64::new(0);
static UNSUBMITTED: AtomicU64 = AtomicU64::new(0);
/// Since the start; by generator.
static FEATURES: AtomicU64 = AtomicU64::new(0);
static COPIES_MADE: AtomicU64 = AtomicU64::new(0);

fn describe(texture: &ID3D12Resource) -> (D3D12_RESOURCE_DESC, (u64, u32, i32)) {
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    (desc, (desc.Width, desc.Height, desc.Format.0))
}

/// A texture of ours like `desc`, in `state`.
fn texture(desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture.
    match unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) } {
        Ok(()) => made.inspect(|t| crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, t)),
        Err(e) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    error = %e,
                    width = desc.Width,
                    height = desc.Height,
                    format = desc.Format.0,
                    "frame generation: a texture of ours could not be made (said once)"
                );
            }
            None
        }
    }
}

/// Reuses idle copies of the same shape, or makes a pair in a free slot.
/// If all six are held by lists or presents, this frame skips generation.
fn input_copies(depth: &ID3D12Resource, vectors: &ID3D12Resource) -> Option<Arc<InputCopies>> {
    let (depth_desc, depth_key) = describe(depth);
    let (vectors_desc, vectors_key) = describe(vectors);
    // As the title's, less what only its own use needs: a copy is written
    // by copies and read by the feature.
    let like = |mut desc: D3D12_RESOURCE_DESC| {
        desc.Alignment = 0;
        desc.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        desc
    };
    let made_for = [like(depth_desc), like(vectors_desc)];
    let mut pool = held(&COPIES);
    let replace = match copy_slot(&pool, |copies| copies.made_for == made_for)? {
        CopySlot::Reuse(index) => return Some(pool[index].clone()),
        CopySlot::Replace(index) => Some(index),
        CopySlot::New => None,
    };
    let made = Arc::new(InputCopies {
        depth: texture(&made_for[0], INPUT_REST)?,
        vectors: texture(&made_for[1], INPUT_REST)?,
        made_for,
    });
    COPIES_MADE.fetch_add(1, Relaxed);
    tracing::debug!(
        depth = format_args!("{}x{} format {}", depth_key.0, depth_key.1, depth_key.2),
        motion_vectors = format_args!("{}x{} format {}", vectors_key.0, vectors_key.1, vectors_key.2),
        "frame generation: copies of the frame's depth and motion vectors made"
    );
    if let Some(index) = replace {
        pool[index] = made.clone();
    } else {
        pool.push(made.clone());
    }
    Some(made)
}

/// The title's upscaler dispatch was answered on `list`, the host side of
/// `title_list`: the frame's depth and motion vectors are copied where the
/// dispatch stands, and its camera is read.
pub(crate) fn dispatched(list: &HostList, title_list: This, d: &Dispatched) {
    let vr_active = crate::vr::active();
    let fg_active = generated_each() != 0
        || crate::xefg::presents()
        || dlss_wanted()
        || (vr_active && crate::vr::dlss_nr_mode() > 0);
    if !fg_active && !vr_active {
        return;
    }
    let _zone = larp_tracy::zone!("frame generation: copy the frame's inputs");
    let (Some(depth), Some(vectors)) = (crate::resource::host_resource(d.depth), crate::resource::host_resource(d.vectors)) else {
        if fg_active {
            pending_input(title_list, None);
        }
        return;
    };
    const COPY_SOURCE: u32 = 0x800;
    let vr_needs_depth = vr_active && crate::vr::needs_depth_copy();
    if vr_needs_depth {
        crate::list::uses(list, d.depth, COPY_SOURCE);
        if let Some(vr_depth) = crate::host::host().and_then(|host| crate::vr::record_depth_copy(&host.device, &list.list, depth)) {
            list.hold(Box::new(vr_depth.clone()));
            let cam = current_camera();
            let near = d.planes[0].min(d.planes[1]);
            let far = d.planes[0].max(d.planes[1]);
            let game_pitch_rad = cam.and_then(|c| {
                let fwd_up = c.matrix[1][2];
                let p = fwd_up.clamp(-1.0, 1.0).asin();
                p.is_finite().then_some(p)
            });
            crate::vr::update_depth(crate::vr::DepthSnapshot {
                depth: Some(vr_depth),
                render: d.render,
                near,
                far,
                fov_rad: d.fov,
                depth_inverted: d.depth_inverted,
                game_pitch_rad,
                cam_mtx: cam.map(|c| c.matrix),
                seq: 0,
            });
        }
    }
    if !fg_active {
        return;
    }
    let vectors_src = d.host_vectors.as_ref().unwrap_or(vectors);
    let Some(copies) = input_copies(depth, vectors_src) else {
        pending_input(title_list, None);
        return;
    };
    crate::list::uses(list, d.depth, COPY_SOURCE);
    if d.host_vectors.is_none() {
        crate::list::uses(list, d.vectors, COPY_SOURCE);
    }
    // SAFETY: an open host list; the title's two textures in the layouts
    // it hands them to its upscaler in, which shaders read and so a copy
    // may (`crate::barriers`); our two, which every list leaves in their
    // state of rest.
    unsafe {
        if let Some(hv) = d.host_vectors.as_ref() {
            list.list.ResourceBarrier(&[
                transition(&copies.depth, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
                transition(&copies.vectors, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
                transition(hv, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE),
            ]);
            list.list.CopyResource(&copies.depth, depth);
            list.list.CopyResource(&copies.vectors, hv);
            list.list.ResourceBarrier(&[
                transition(&copies.depth, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
                transition(&copies.vectors, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
                transition(hv, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            ]);
        } else {
            list.list.ResourceBarrier(&[
                transition(&copies.depth, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
                transition(&copies.vectors, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
            ]);
            list.list.CopyResource(&copies.depth, depth);
            list.list.CopyResource(&copies.vectors, vectors);
            list.list.ResourceBarrier(&[
                transition(&copies.depth, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
                transition(&copies.vectors, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
            ]);
        }
    }
    list.hold(Box::new(copies.clone()));
    COPIED.fetch_add(1, Relaxed);
    let inputs = Inputs {
        copies,
        render: d.render,
        vectors_size: if d.vectors_at_output { d.upscale } else { d.render },
        vectors_scale: d.vectors_scale,
        jitter: d.jitter,
        reset: d.reset,
        planes: d.planes,
        fov: d.fov,
        depth_inverted: d.depth_inverted,
        vectors_jittered: d.vectors_jittered,
        vectors_at_output: d.vectors_at_output,
        per_eye_vectors: d.host_vectors.is_some(),
        camera: CAMERA_SOURCE.get().and_then(|read| read()),
    };
    pending_input(title_list, Some(inputs));
}

fn pending_input(title_list: This, inputs: Option<Inputs>) {
    // (The list the submission will name: with calls written down, not the
    // title's, `crate::list::thin`.)
    let key = crate::list::submitted_as(title_list) as usize;
    let mut pending = held(&PENDING);
    // A list recorded again without having been submitted, and lists the
    // title threw away.
    pending.retain(|(k, _)| *k != key);
    if pending.len() >= 8 {
        pending.remove(0);
        UNSUBMITTED.fetch_add(1, Relaxed);
    }
    pending.push((key, inputs));
    PENDING_ANY.store(true, Relaxed);
}

/// The title submits `lists`, in this order, on the thread that presents:
/// on the card's queue now, or held by their queue and run by the next
/// present at the latest (`crate::queue::release_held`).
pub(crate) fn submitted(lists: &[This]) {
    if !PENDING_ANY.load(Relaxed) {
        return;
    }
    let mut pending = held(&PENDING);
    for &list in lists {
        if let Some(i) = pending.iter().position(|(k, _)| *k == list as usize) {
            let (_, mut inputs) = pending.remove(i);
            let mut submitted = held(&SUBMITTED);
            // A dispatch no present took: its reset still counts.
            if let Some(inputs) = &mut inputs {
                inputs.reset |= submitted.as_ref().is_some_and(|earlier| earlier.reset);
            }
            *submitted = inputs;
        }
    }
    PENDING_ANY.store(!pending.is_empty(), Relaxed);
}

/// Snapshot of the current frame's depth + motion vectors for post-tonemap DLSS-NR (DLSS 5).
pub(crate) struct NrInputs {
    pub(crate) depth: ID3D12Resource,
    pub(crate) vectors: ID3D12Resource,
    pub(crate) render: [u32; 2],
    pub(crate) vectors_size: [u32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) depth_inverted: bool,
    pub(crate) reset: bool,
}

/// Peeks the last submitted frame's depth and motion vector copies (resting in [`INPUT_REST`])
/// without consuming `SUBMITTED`, so frame generation still consumes them right after DLSS-NR.
pub(crate) fn peek_nr_inputs() -> Option<NrInputs> {
    let submitted = held(&SUBMITTED);
    let inp = submitted.as_ref()?;
    Some(NrInputs {
        depth: inp.copies.depth.clone(),
        vectors: inp.copies.vectors.clone(),
        render: inp.render,
        vectors_size: inp.vectors_size,
        vectors_scale: inp.vectors_scale,
        depth_inverted: inp.depth_inverted,
        reset: inp.reset,
    })
}

/// What XeSS frame generation ([`crate::xefg`]) takes of the frame the title presents next.
pub(crate) struct XefgInputs {
    pub(crate) depth: ID3D12Resource,
    pub(crate) vectors: ID3D12Resource,
    pub(crate) vectors_size: [u32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) jitter: [f32; 2],
    pub(crate) reset: bool,
    pub(crate) depth_inverted: bool,
    pub(crate) vectors_jittered: bool,
    pub(crate) vectors_at_output: bool,
    pub(crate) camera: Option<([[f32; 4]; 4], [[f32; 4]; 4])>,
}

/// The inputs of the last frame submitted, taken. Our copies rest in [`INPUT_REST`] between lists.
pub(crate) fn take_for_xefg() -> Option<XefgInputs> {
    let i = held(&SUBMITTED).take()?;
    let camera = i
        .camera
        .as_ref()
        .and_then(|c| View::of(c, &i))
        .map(|v| (single(&v.from_world), single(&v.to_clip)));
    Some(XefgInputs {
        depth: i.copies.depth.clone(),
        vectors: i.copies.vectors.clone(),
        vectors_size: i.vectors_size,
        vectors_scale: i.vectors_scale,
        jitter: i.jitter,
        reset: i.reset,
        depth_inverted: i.depth_inverted,
        vectors_jittered: i.vectors_jittered,
        vectors_at_output: i.vectors_at_output,
        camera,
    })
}

/// The state our input copies rest in between lists.
pub(crate) const XEFG_INPUT_STATE: D3D12_RESOURCE_STATES = INPUT_REST;

type M4 = [[f64; 4]; 4];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut out = [[0.0; 4]; 4];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn single(m: &M4) -> [[f32; 4]; 4] {
    m.map(|row| row.map(|v| v as f32))
}

/// A camera as the feature wants it. Vectors are rows and a matrix stands
/// to their right, as in the title: translation in the fourth row.
#[derive(Clone, Copy)]
struct View {
    /// Camera space to the world, and back.
    to_world: M4,
    from_world: M4,
    /// Camera space to clip space without jitter, and back.
    to_clip: M4,
    from_clip: M4,
    near: f32,
    far: f32,
    /// Radians.
    fov: f32,
    aspect: f32,
}

impl View {
    /// From the title's camera, if it is one: finite, its axes of length
    /// one and at right angles, and its projection the one the dispatch
    /// names.
    fn of(camera: &Camera, inputs: &Inputs) -> Option<View> {
        let m = camera.matrix;
        let axis = |i: usize| [f64::from(m[i][0]), f64::from(m[i][1]), f64::from(m[i][2])];
        let (right, up, back, at) = (axis(0), axis(1), axis(2), axis(3));
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let all = [right, up, back, at];
        if !all.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let unit = |a: [f64; 3]| (dot(a, a) - 1.0).abs() < 0.02;
        let square = |a: [f64; 3], b: [f64; 3]| dot(a, b).abs() < 0.02;
        if !(unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right)) {
            return None;
        }
        // Whichever way round the record has them (the title swaps the
        // dispatch's two when its depth is inverted).
        let (near, far) = (f64::from(camera.near.min(camera.far)), f64::from(camera.near.max(camera.far)));
        let fov = f64::from(camera.fov_degrees).to_radians();
        let aspect = f64::from(camera.aspect);
        if !(near > 0.0 && far > near && far.is_finite() && fov > 0.01 && fov < 3.1 && aspect > 0.1 && aspect < 10.0) {
            return None;
        }
        // The dispatch's planes and field of view come from this record.
        let (least, most) = (f64::from(inputs.planes[0].min(inputs.planes[1])), f64::from(inputs.planes[0].max(inputs.planes[1])));
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-3 * a.abs().max(b.abs());
        if !(close(near, least) && close(far, most) && close(fov, f64::from(inputs.fov))) {
            return None;
        }
        let to_world = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [back[0], back[1], back[2], 0.0],
            [at[0], at[1], at[2], 1.0],
        ];
        // The inverse of a rotation and a translation.
        let from_world = [
            [right[0], up[0], back[0], 0.0],
            [right[1], up[1], back[1], 0.0],
            [right[2], up[2], back[2], 0.0],
            [-dot(at, right), -dot(at, up), -dot(at, back), 1.0],
        ];
        // The camera looks down its negative third axis; depth runs from 0
        // at the near plane to 1 at the far one, or the other way round.
        let (sx, sy) = (1.0 / ((fov / 2.0).tan() * aspect), 1.0 / (fov / 2.0).tan());
        let (a, b) = if inputs.depth_inverted {
            (near / (far - near), near * far / (far - near))
        } else {
            (far / (near - far), near * far / (near - far))
        };
        let to_clip = [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]];
        let from_clip = [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, -1.0, a / b]];
        Some(View { to_world, from_world, to_clip, from_clip, near: near as f32, far: far as f32, fov: fov as f32, aspect: aspect as f32 })
    }

    /// This camera's clip space to `other`'s.
    fn clip_to_clip_of(&self, other: &View) -> M4 {
        mul(&mul(&mul(&self.from_clip, &self.to_world), &other.from_world), &other.to_clip)
    }

    /// The camera in the world: its right, up and forward axes and its
    /// position.
    fn axes(&self) -> [[f32; 3]; 4] {
        let row = |i: usize, sign: f64| [0, 1, 2].map(|j| (self.to_world[i][j] * sign) as f32);
        [row(0, 1.0), row(1, 1.0), row(2, -1.0), row(3, 1.0)]
    }
}

/// A list of ours and its allocator, and our fence's value behind its
/// last run.
struct OwnList {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    sent: u64,
}

/// The pictures of ours a frame goes through: the title's own, kept until
/// it is shown, and the generated ones; and our copies of the planes the
/// title lays over its picture, each with the format it is read in.
struct Pictures {
    kept: ID3D12Resource,
    generated: Vec<ID3D12Resource>,
    over: Vec<(ID3D12Resource, DXGI_FORMAT)>,
    made_for: (u32, u32, i32),
    /// Width, height and format of each of the title's planes over it.
    over_for: Vec<(u64, u32, i32)>,
}

/// What FSR's context is made for: one is made again when any of it
/// changes.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Made {
    /// The pictures' width, height and format.
    picture: (u32, u32, i32),
    render: [u32; 2],
    /// FSR's creation flags ([`crate::fsrfg::flags`]).
    flags: u32,
}

const NGX_FEATURE_FRAME_GENERATION: i32 = 11;

struct NgxDlssFeature {
    handle: usize,
    params: usize,
    made_for: Made,
}

impl Drop for NgxDlssFeature {
    fn drop(&mut self) {
        let Some(ngx) = crate::dlss::ngx() else { return };
        let _held = crate::dlss::lock();
        // SAFETY: handle and params allocated by NGX and retired after GPU completion.
        unsafe {
            let _ = (ngx.release)(self.handle as *mut std::ffi::c_void);
            (ngx.destroy)(self.params as *mut crate::dlss::Params);
        }
    }
}

/// FSR's context, AMD's runtime's, and what it was made for.
struct Feature {
    context: crate::fsrfg::Context,
    made_for: Made,
}

/// One of our pictures to show.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Generated(usize),
    Kept,
}

/// Everything the presenting side has, under one lock: the thread that
/// presents the title's frames and [`pacer`] take turns.
struct Presenting {
    swap_chain: IDXGISwapChain3,
    /// The size and format of the swap chain's buffers.
    window: ([u32; 2], DXGI_FORMAT),
    fence: ID3D12Fence,
    /// The value last signalled behind a list of ours.
    sent: u64,
    lists: Vec<OwnList>,
    pictures: [Option<Arc<Pictures>>; 2],
    feature: Option<Arc<Feature>>,
    /// Direct NGX DLSS-G per-eye feature slots for VR (so Left and Right eyes keep independent history).
    vr_ngx_features: [Option<Arc<NgxDlssFeature>>; 2],
    vr_eye_earlier: [Option<View>; 2],
    vr_eye_poses: [Option<([f32; 4], [f32; 4])>; 2],
    /// What a feature that could not be made was asked for: not asked again.
    refused: Option<Made>,
    /// Things lists of ours name, each until our fence passes its value.
    retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
    /// The pictures still to show of the title's last frame, with their times and eye index.
    waiting: VecDeque<(Instant, Shown, Option<usize>)>,
    /// The title's last present, and the time between its presents.
    last: Option<Instant>,
    interval: Duration,
    /// The last frame's camera, if the frame before this one was generated to.
    earlier: Option<View>,
    /// The next evaluation starts anew: the frame before it was not given
    /// to the feature.
    anew: [bool; 2],
    /// The time between the title's last two presents.
    step: Duration,
    failures: u32,
    /// When the first generated picture of the current frame is ready on the GPU,
    /// shift the waiting queue by the GPU generation time so `Generated` and `Kept`
    /// stay evenly spaced instead of bunching into short/long double-pulses.
    anchor: Option<(u64, Instant)>,
}

// SAFETY: host objects that are free-threaded (a swap chain, a fence, lists
// used by whoever holds the lock) and plain values.
unsafe impl Send for Presenting {}

static PRESENTING: Mutex<Option<Presenting>> = Mutex::new(None);

/// Told when [`Presenting::waiting`] gains a picture.
static WAITING: Condvar = Condvar::new();

impl Presenting {
    fn new(host: &Host, swap_chain: &IDXGISwapChain3, window: ([u32; 2], DXGI_FORMAT)) -> Option<Presenting> {
        // SAFETY: plain object creation.
        let fence = unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        Some(Presenting {
            swap_chain: swap_chain.clone(),
            window,
            fence,
            sent: 0,
            lists: Vec::new(),
            pictures: [None, None],
            feature: None,
            vr_ngx_features: [None, None],
            vr_eye_earlier: [None, None],
            vr_eye_poses: [None, None],
            refused: None,
            retiring: Vec::new(),
            waiting: VecDeque::new(),
            last: None,
            interval: Duration::from_micros(33_333),
            earlier: None,
            anew: [true, true],
            step: Duration::from_micros(33_333),
            failures: 0,
            anchor: None,
        })
    }

    fn reap(&mut self) -> u64 {
        // SAFETY: our fence.
        let finished = unsafe { self.fence.GetCompletedValue() };
        self.retiring.retain(|(value, _)| *value > finished);
        finished
    }

    /// Records with `record` into a list of ours whose last run has
    /// finished (a new one if none has), runs it on the graphics queue and
    /// signals our fence behind it. False if there was no list or it did
    /// not run.
    fn run(&mut self, host: &Host, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> bool {
        let finished = self.reap();
        let index = match self.lists.iter().position(|l| l.sent <= finished) {
            Some(i) => i,
            None => {
                // SAFETY: plain object creation.
                let made = unsafe {
                    (|| -> windows::core::Result<OwnList> {
                        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList =
                            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                        list.Close()?;
                        Ok(OwnList { allocator, list, sent: 0 })
                    })()
                };
                match made {
                    Ok(list) => {
                        self.lists.push(list);
                        self.lists.len() - 1
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "frame generation: no host list");
                        return false;
                    }
                }
            }
        };
        let own = &mut self.lists[index];
        // SAFETY: the list's last run has finished and `record` records into an open list.
        let recorded = unsafe {
            (|| -> windows::core::Result<()> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                record(&own.list);
                own.list.Close()
            })()
        };
        if let Err(error) = recorded {
            tracing::warn!(%error, "frame generation: a list of ours did not record");
            return false;
        }
        // The queue may have accepted the list before signaling failed.
        // Its resources cannot be reclaimed without a completion fence.
        if let Err(error) = host.run_own(&own.list, &self.fence, self.sent + 1) {
            crate::host::fail(format_args!("frame generation: a submitted list could not be tracked ({error})"));
        }
        self.sent += 1;
        own.sent = self.sent;
        true
    }

    /// Keeps `thing` until the list of ours run last has finished.
    fn retire(&mut self, thing: Box<dyn std::any::Any + Send>) {
        self.retiring.push((self.sent, thing));
    }

    /// Shows one of our pictures: put into the swap chain's buffer on a
    /// list of ours, with the planes over it, then presented.
    fn show(&mut self, host: &Host, shown: Shown, eye_opt: Option<usize>) {
        let eye = eye_opt.unwrap_or(0);
        let Some(pictures) = self.pictures[eye].clone() else { return };
        let source = match shown {
            Shown::Kept => &pictures.kept,
            Shown::Generated(i) => &pictures.generated[i],
        };
        let (fg_age_ms, fg_frac) = match shown {
            Shown::Kept => (0u64, 1.0_f32),
            Shown::Generated(i) => {
                let n = pictures.generated.len();
                let step_ms = self.interval.as_secs_f32() * 1000.0;
                let age = ((n - i) as f32 / (n + 1) as f32 * step_ms).round() as u64;
                let frac = (i as f32 + 1.0) / (n as f32 + 1.0);
                (age, frac)
            }
        };
        let exact_q = self.vr_eye_poses[eye].map(|(qp, qc)| {
            if matches!(shown, Shown::Kept) {
                qc
            } else {
                // When the head is nearly still (< 0.12 deg between real frames), lock the
                // generated frame's ATW reference pose to `qc` so real and generated frames
                // don't alternate poses every 14 ms while looking straight ahead.
                let dot = (qp[0] * qc[0] + qp[1] * qc[1] + qp[2] * qc[2] + qp[3] * qc[3]).abs();
                if dot > 0.999_999_4 {
                    qc
                } else {
                    crate::vr::nlerp_pose(qp, qc, fg_frac)
                }
            }
        });
        if crate::vr::active() && !crate::overlay::menu_shown() && crate::vr::should_skip_desktop_present() {
            let ui = pictures.over.first().map(|(r, _)| (r, OVER_REST));
            crate::vr::submit_frame_eye(host, source, PICTURE_REST, ui, DXGI_FORMAT(pictures.made_for.2), fg_age_ms, fg_frac, eye_opt, exact_q);
            crate::overlay::perf::presented();
            PRESENTED.fetch_add(1, Relaxed);
            return;
        }
        // SAFETY: our swap chain.
        let back = unsafe {
            let index = self.swap_chain.GetCurrentBackBufferIndex();
            self.swap_chain.GetBuffer::<ID3D12Resource>(index)
        };
        let Ok(back) = back else { return };
        let (size, format) = self.window;
        // Copied where it has the window's size, drawn stretched where not.
        let whole = [pictures.made_for.0, pictures.made_for.1] == size;
        // The layer's panel over the picture, if one shows: its buffer.
        let mut panel = None;
        let ran = self.run(host, |list| {
            let mut state = D3D12_RESOURCE_STATE_PRESENT;
            let to = |state: &mut D3D12_RESOURCE_STATES, next: D3D12_RESOURCE_STATES| {
                if *state != next {
                    // SAFETY: an open list of ours and the swap chain's
                    // current buffer, in the state the list left it in.
                    unsafe { list.ResourceBarrier(&[transition(&back, *state, next)]) };
                    *state = next;
                }
            };
            // SAFETY: an open list of ours, the swap chain's current buffer
            // and textures of ours in their states of rest.
            unsafe {
                if whole {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    list.CopyResource(&back, source);
                }
                if !whole || !pictures.over.is_empty() {
                    to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                    if !whole {
                        crate::planes::record(host, list, &back, size, format, source, DXGI_FORMAT(pictures.made_for.2), false);
                    }
                    for (plane, viewed) in &pictures.over {
                        crate::planes::record(host, list, &back, size, format, plane, *viewed, true);
                    }
                }
                if crate::overlay::shown() {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    panel = crate::overlay::record(host, list, &back, format, size[0], size[1]);
                }
                to(&mut state, D3D12_RESOURCE_STATE_PRESENT);
            }
        });
        if let Some(panel) = panel {
            // Until that list has run (or at once, if it did not).
            self.retire(Box::new(panel));
        }
        if ran {
            if crate::vr::active() {
                if !crate::overlay::menu_shown() {
                    let ui = pictures.over.first().map(|(r, _)| (r, OVER_REST));
                    crate::vr::submit_frame_eye(host, source, PICTURE_REST, ui, DXGI_FORMAT(pictures.made_for.2), fg_age_ms, fg_frac, eye_opt, exact_q);
                } else {
                    crate::vr::submit_frame_eye(host, &back, D3D12_RESOURCE_STATE_PRESENT, None, format, fg_age_ms, fg_frac, eye_opt, exact_q);
                }
            }
            self.present();
        }
    }

    fn present(&self) {
        let _zone = larp_tracy::zone!("frame generation: swap chain Present");
        // SAFETY: our swap chain, whose current buffer a list on the queue writes.
        crate::host::presented(unsafe { self.swap_chain.Present(0, crate::host::present_flags()) });
        PRESENTED.fetch_add(1, Relaxed);
    }

    /// The title's next frame is here: of what still waits, the generated
    /// pictures are let go and the title's own picture is shown now.
    fn catch_up(&mut self, host: &Host) {
        self.anchor = None;
        let waiting = std::mem::take(&mut self.waiting);
        for (_, shown, eye_opt) in waiting {
            match shown {
                Shown::Generated(_) => {
                    DROPPED.fetch_add(1, Relaxed);
                }
                Shown::Kept => {
                    LATE.fetch_add(1, Relaxed);
                    self.show(host, Shown::Kept, eye_opt);
                }
            }
        }
    }

    /// Waits until every list of ours has run (bounded: a removed device
    /// never signals).
    fn wait(&self) {
        let until = Instant::now() + Duration::from_secs(2);
        // SAFETY: our fence.
        while unsafe { self.fence.GetCompletedValue() } < self.sent && Instant::now() < until {
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    /// Our pictures for a frame of this size and format, with `count`
    /// generated ones, and our copies for the planes `over` it.
    fn pictures_for(&mut self, eye: usize, size: [u32; 2], format: DXGI_FORMAT, count: usize, over: &[Over]) -> Option<Arc<Pictures>> {
        let key = (size[0], size[1], format.0);
        let (over_descs, over_for): (Vec<_>, Vec<_>) = over.iter().map(|plane| describe(&plane.0.texture)).unzip();
        if let Some(p) =
            self.pictures[eye].as_ref().filter(|p| p.made_for == key && p.generated.len() == count && p.over_for == over_for)
        {
            return Some(p.clone());
        }
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let kept = texture(&desc, PICTURE_REST)?;
        let generated = (0..count).map(|_| texture(&desc, PICTURE_REST)).collect::<Option<Vec<_>>>()?;
        // As the title's, less what only its own use needs: a copy is
        // written by copies and read by the draw.
        let over = over_descs
            .into_iter()
            .zip(over)
            .map(|(mut desc, plane)| {
                desc.Alignment = 0;
                desc.Flags = D3D12_RESOURCE_FLAG_NONE;
                Some((texture(&desc, OVER_REST)?, plane.1))
            })
            .collect::<Option<Vec<_>>>()?;
        let made = Arc::new(Pictures { kept, generated, over, made_for: key, over_for });
        if let Some(old) = self.pictures[eye].replace(made.clone()) {
            self.retire(Box::new(old));
        }
        Some(made)
    }
}

/// Makes FSR's context for `made`.
fn make_feature(made: Made) -> Option<Feature> {
    let _zone = larp_tracy::zone!("frame generation: make the feature");
    let (picture, render) = (made.picture, made.render);
    // (What the context takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the frame generation feature is made");
    let context = crate::fsrfg::Context::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render, made.flags);
    memory("right after the frame generation feature is made");
    let context = match context {
        Ok(context) => context,
        Err(why) => {
            tracing::error!(
                picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                render = format_args!("{}x{}", render[0], render[1]),
                flags = format_args!("{:#x}", made.flags),
                "FSR frame generation: {why}; the title's frames are presented as they are"
            );
            return None;
        }
    };
    FEATURES.fetch_add(1, Relaxed);
    *held(&FSR_RUNS) = Some(context.provider.clone());
    tracing::info!(
        picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
        render = format_args!("{}x{}", render[0], render[1]),
        flags = format_args!("{:#x}", made.flags),
        version = %context.provider,
        card_memory_mb = context.memory / (1 << 20),
        "FSR frame generation: context made"
    );
    Some(Feature { context, made_for: made })
}

/// Makes a direct NGX DLSS-G feature on `list` for PCVR frame generation.
fn make_ngx_dlss_feature(list: &ID3D12GraphicsCommandList, made: Made) -> Option<NgxDlssFeature> {
    let ngx = crate::dlss::ngx()?;
    let _held = crate::dlss::lock();
    let mut params = std::ptr::null_mut();
    // SAFETY: NGX parameter allocation under `crate::dlss::lock()`.
    let alloc = unsafe { (ngx.allocate)(&mut params) };
    if !crate::dlss::succeeded(alloc) || params.is_null() {
        return None;
    }
    let map = crate::dlss::Map { params, layout: ngx.layout };
    map.set_u32(c"CreationNodeMask", 1);
    map.set_u32(c"VisibilityNodeMask", 1);
    map.set_u32(c"Width", made.picture.0);
    map.set_u32(c"Height", made.picture.1);
    map.set_u32(c"DLSSG.BackbufferFormat", made.picture.2 as u32);
    map.set_u32(c"DLSSG.InternalWidth", made.render[0]);
    map.set_u32(c"DLSSG.InternalHeight", made.render[1]);
    map.set_u32(c"DLSSG.DynamicResolution", 0);
    let mut handle = std::ptr::null_mut();
    // SAFETY: open D3D12 command list and live NGX parameter map.
    let res = unsafe { (ngx.create)(list.as_raw(), NGX_FEATURE_FRAME_GENERATION, params, &mut handle) };
    if !crate::dlss::succeeded(res) || handle.is_null() {
        unsafe { (ngx.destroy)(params) };
        tracing::warn!(result = format_args!("{res:#x}"), "vr: NGX DLSS-G feature creation failed");
        return None;
    }
    FEATURES.fetch_add(1, Relaxed);
    tracing::info!(
        picture = format_args!("{}x{} format {}", made.picture.0, made.picture.1, made.picture.2),
        render = format_args!("{}x{}", made.render[0], made.render[1]),
        "vr: NGX DLSS-G feature made for OpenXR"
    );
    Some(NgxDlssFeature { handle: handle as usize, params: params as usize, made_for: made })
}

#[allow(clippy::too_many_arguments)]
fn evaluate_ngx_dlss(
    list: &ID3D12GraphicsCommandList,
    feature: &NgxDlssFeature,
    pictures: &Pictures,
    inputs: &Inputs,
    view: &View,
    earlier: Option<&View>,
    count: u32,
    index: u32,
    reset: bool,
) -> Result<(), String> {
    let Some(ngx) = crate::dlss::ngx() else {
        return Err("NGX not ready".to_owned());
    };
    let to_f32 = |m: &M4| -> [[f32; 4]; 4] { m.map(|r| r.map(|v| v as f32)) };
    let to_clip = to_f32(&view.to_clip);
    let from_clip = to_f32(&view.from_clip);
    let identity: [[f32; 4]; 4] = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let (clip_to_earlier, earlier_to_clip) = match earlier {
        Some(prev) => (to_f32(&view.clip_to_clip_of(prev)), to_f32(&prev.clip_to_clip_of(view))),
        None => (identity, identity),
    };
    let [right, up, forward, at] = view.axes();
    let width = inputs.render[0].max(1) as f32;
    let height = inputs.render[1].max(1) as f32;
    // When `stereo_mvec` provides exact per-eye reprojected motion vectors in Synced Sequential Stereo
    // and OFXR is on `Auto` (`0`), feed them directly to DLSS-G instead of zeroing MVs to Optical-Flow-only,
    // eliminating Optical Flow foreground edge halos on generated frames!
    let vr_ofa = if inputs.per_eye_vectors && crate::vr::ofxr_mode() == 0 {
        false
    } else {
        crate::vr::ofxr_use_optical_flow()
    };
    let _held = crate::dlss::lock();
    let map = crate::dlss::Map { params: feature.params as *mut crate::dlss::Params, layout: ngx.layout };
    map.set_resource(c"DLSSG.Backbuffer", pictures.kept.as_raw());
    map.set_resource(c"DLSSG.MVecs", inputs.copies.vectors.as_raw());
    map.set_resource(c"DLSSG.Depth", inputs.copies.depth.as_raw());
    map.set_resource(c"DLSSG.HUDLess", std::ptr::null_mut());
    map.set_resource(c"DLSSG.UI", std::ptr::null_mut());
    map.set_resource(c"DLSSG.UIAlpha", std::ptr::null_mut());
    map.set_resource(c"DLSSG.BidirectionalDistortionField", std::ptr::null_mut());
    map.set_resource(c"DLSSG.OutputInterpolated", pictures.generated[index as usize - 1].as_raw());
    map.set_resource(c"DLSSG.OutputReal", std::ptr::null_mut());
    map.set_resource(c"DLSSG.OutputDisableInterpolation", std::ptr::null_mut());
    map.set_u32(c"DLSSG.MultiFrameCount", count);
    map.set_u32(c"DLSSG.MultiFrameIndex", index);
    map.set_pointer(c"DLSSG.CameraViewToClip", to_clip.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToCameraView", from_clip.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToLensClip", identity.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToPrevClip", clip_to_earlier.as_ptr().cast());
    map.set_pointer(c"DLSSG.PrevClipToClip", earlier_to_clip.as_ptr().cast());
    map.set_f32(c"DLSSG.JitterOffsetX", 2.0 * inputs.jitter[0] / width);
    map.set_f32(c"DLSSG.JitterOffsetY", -2.0 * inputs.jitter[1] / height);
    if vr_ofa {
        map.set_f32(c"DLSSG.MvecScaleX", 0.0);
        map.set_f32(c"DLSSG.MvecScaleY", 0.0);
    } else {
        let scale = |s: f32| if s == 0.0 { 1.0 } else { s };
        map.set_f32(c"DLSSG.MvecScaleX", scale(inputs.vectors_scale[0]));
        map.set_f32(c"DLSSG.MvecScaleY", scale(inputs.vectors_scale[1]));
    }
    map.set_f32(c"DLSSG.CameraPinholeOffsetX", 0.0);
    map.set_f32(c"DLSSG.CameraPinholeOffsetY", 0.0);
    for (names, vec) in [
        ([c"DLSSG.CameraPosX", c"DLSSG.CameraPosY", c"DLSSG.CameraPosZ"], at),
        ([c"DLSSG.CameraUpX", c"DLSSG.CameraUpY", c"DLSSG.CameraUpZ"], up),
        ([c"DLSSG.CameraRightX", c"DLSSG.CameraRightY", c"DLSSG.CameraRightZ"], right),
        ([c"DLSSG.CameraFwdX", c"DLSSG.CameraFwdY", c"DLSSG.CameraFwdZ"], forward),
    ] {
        for (name, v) in names.into_iter().zip(vec) {
            map.set_f32(name, v);
        }
    }
    map.set_f32(c"DLSSG.CameraNear", view.near);
    map.set_f32(c"DLSSG.CameraFar", view.far);
    map.set_f32(c"DLSSG.CameraFOV", view.fov);
    map.set_f32(c"DLSSG.CameraAspectRatio", view.aspect);
    map.set_u32(c"DLSSG.ColorBuffersHDR", u32::from(pictures.made_for.2 == 10));
    map.set_u32(c"DLSSG.DepthInverted", u32::from(inputs.depth_inverted));
    map.set_u32(c"DLSSG.CameraMotionIncluded", u32::from(!vr_ofa));
    map.set_u32(c"DLSSG.Reset", u32::from(reset && index == 1));
    map.set_u32(c"DLSSG.NotRenderingGameFrames", 0);
    map.set_u32(c"DLSSG.OrthoProjection", 0);
    map.set_u32(c"DLSSG.MvecDilated", 0);
    map.set_u32(c"DLSSG.MvecJittered", u32::from(inputs.vectors_jittered));
    map.set_u32(c"DLSSG.MenuDetectionEnabled", 0);
    for (base, dims, size) in [
        ([c"DLSSG.MVecsSubrectBaseX", c"DLSSG.MVecsSubrectBaseY"], [c"DLSSG.MVecsSubrectWidth", c"DLSSG.MVecsSubrectHeight"], inputs.vectors_size),
        ([c"DLSSG.DepthSubrectBaseX", c"DLSSG.DepthSubrectBaseY"], [c"DLSSG.DepthSubrectWidth", c"DLSSG.DepthSubrectHeight"], inputs.render),
    ] {
        map.set_u32(base[0], 0);
        map.set_u32(base[1], 0);
        map.set_u32(dims[0], size[0]);
        map.set_u32(dims[1], size[1]);
    }
    // SAFETY: open host list, live NGX DLSS-G feature and parameter map.
    let res = unsafe { (ngx.evaluate)(list.as_raw(), feature.handle as *const std::ffi::c_void, map.params, std::ptr::null()) };
    if crate::dlss::succeeded(res) {
        Ok(())
    } else {
        Err(format!("NGX DLSS-G evaluate failed ({res:#x})"))
    }
}

/// A plane the title lays over its picture (a title texture's host copy)
/// and the format it is read in.
pub(crate) type Over<'a> = (&'a crate::resource::HostTexture, DXGI_FORMAT);

/// `generator` goes off at the title's next present ([`switch`]) and stays
/// off: what failed would fail again.
fn give_up(generator: Generator, why: std::fmt::Arguments) {
    if GAVE_UP[generator.index()].set(why.to_string()).is_ok() {
        let after = if ASKED_GENERATOR.load(Relaxed) == 0 {
            "the other generator takes over where it can"
        } else {
            "the title's frames are presented as they are"
        };
        tracing::error!("{} frame generation is off for the rest of the run: {why}; {after}", generator.name());
    }
}

/// Inputs gathered so far are let go: no present takes them.
fn forget_inputs() {
    {
        let mut pending = held(&PENDING);
        pending.clear();
        PENDING_ANY.store(false, Relaxed);
        *held(&SUBMITTED) = None;
    }
    held(&COPIES).retain(|copies| Arc::strong_count(copies) > 1);
}

/// Releases stopped FSR state only after its last submitted list finishes.
fn drop_finished(presenting: &mut Option<Presenting>) {
    if presenting.as_mut().is_some_and(|p| p.reap() >= p.sent) {
        *presenting = None;
    }
}

/// Takes up `wanted`, the generator and count asked for, at this present
/// of the title's where they are not the ones in use (the module's comment
/// says what each change does); the count in use after.
fn switch(
    presenting: &mut Option<Presenting>,
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    window: ([u32; 2], DXGI_FORMAT),
    (generator, wanted): (Generator, u32),
) -> u32 {
    let current = generated_each();
    if wanted == current && (wanted == 0 || running() == Some(generator)) {
        return current;
    }
    if wanted == 0 {
        if let Some(p) = presenting.as_mut() {
            // Show the last frame's own picture before the caller presents this one.
            p.catch_up(host);
        }
        drop_finished(presenting);
        forget_inputs();
        GENERATED_EACH.store(0, Relaxed);
        RUNNING.store(0, Relaxed);
        tracing::info!("frame generation: off; the title's frames are presented as they are");
        return 0;
    }
    match presenting {
        Some(p) => {
            p.anew = [true, true];
            p.vr_eye_earlier = [None, None];
            p.earlier = None;
            p.failures = 0;
        }
        None => {
            // Of frames before it was on, and maybe of one long before.
            forget_inputs();
            let Some(made) = Presenting::new(host, swap_chain, window) else {
                give_up(generator, format_args!("no fence"));
                return 0;
            };
            *presenting = Some(made);
            static PACER: Once = Once::new();
            PACER.call_once(|| {
                let _ = std::thread::Builder::new().name("larp-frame-pacer".into()).spawn(pacer);
            });
        }
    }
    GENERATED_EACH.store(wanted, Relaxed);
    RUNNING.store(generator.index() as u32 + 1, Relaxed);
    tracing::info!(
        generated_each = wanted,
        "{} frame generation: on, {wanted} generated to each frame of the title ({}x)",
        generator.name(),
        wanted + 1
    );
    wanted
}

/// The title presents `shown` (a title texture's host copy of `size`)
/// with the planes `over` it, in a window of `window`; `format` is the
/// swap chain's, which fits `shown`. True: its picture is shown by us,
/// after the frames generated before it. False: the caller presents it as
/// it always did (`plain`: it has to, the frame is read back at once), and
/// nothing of ours waits to be shown.
pub(crate) fn present(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
) -> bool {
    if crate::xefg::presents() {
        // Intel's swap chain generates (`crate::xefg`): one generator at a time.
        return false;
    }
    let target = wanted();
    // DLSS on flat desktop: Streamline generates, presents and paces on host.rs's own Present
    // (`streamline_before_present` / `streamline_after_present`).
    // In PCVR (`vr::active()`), DLSS-FG runs directly through NGX below so generated frames go straight into OpenXR!
    if target.0 == Generator::Dlss && !crate::vr::active() {
        {
            // The layer's own generation (FSR's) goes off first.
            let mut presenting = held(&PRESENTING);
            if running() == Some(Generator::Fsr) {
                switch(&mut presenting, host, swap_chain, (window, format), (Generator::Fsr, 0));
            } else {
                drop_finished(&mut presenting);
            }
        }
        return false;
    }
    // FSR, shown by the layer; Streamline's goes off first.
    if SL_EACH.load(Relaxed) != 0 {
        streamline_off(window);
    }
    let mut presenting = held(&PRESENTING);
    if target.1 == 0 && generated_each() == 0 {
        drop_finished(&mut presenting);
        return false;
    }
    let _zone = larp_tracy::zone!("frame generation: present");
    let each = switch(&mut presenting, host, swap_chain, (window, format), target);
    if each == 0 {
        return false;
    }
    let generator = target.0;
    let Some(p) = presenting.as_mut() else { return false };
    if p.swap_chain != *swap_chain {
        p.swap_chain = swap_chain.clone();
    }
    // What still waits is shown in the window as it was when it was made.
    p.catch_up(host);
    // Even a present with no captured inputs must free finished slots.
    p.reap();
    p.window = (window, format);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let now = Instant::now();
    if let Some(last) = p.last.replace(now) {
        p.step = now.duration_since(last);
        // Half the last step and half the one before: one long frame does
        // not double the next frame's steps.
        let step = p.step.clamp(Duration::from_millis(4), Duration::from_millis(100));
        p.interval = (p.interval + step) / 2;
    }
    let inputs = held(&SUBMITTED).take();
    // Why this frame is presented as it is, if it is.
    let aside = |p: &mut Presenting, counter: &AtomicU64| {
        counter.fetch_add(1, Relaxed);
        p.anew = [true, true];
        p.earlier = None;
        p.vr_eye_earlier = [None, None];
        false
    };
    if plain {
        return aside(p, &STEPPED_ASIDE);
    }
    let Some(inputs) = inputs else { return aside(p, &NO_INPUTS) };
    let Some(view) = inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                camera = ?inputs.camera,
                planes = ?inputs.planes,
                fov = inputs.fov,
                "frame generation: the title's viewport record is not the camera of its upscaler dispatch (no \
                 record, axes not of length one and at right angles, or other planes or field of view); such frames \
                 are presented as they are (said once; counted)"
            );
        }
        return aside(p, &NO_CAMERA);
    };
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                camera = ?inputs.camera,
                render = format_args!("{}x{}", inputs.render[0], inputs.render[1]),
                motion_vectors = format_args!("{}x{} scale {} {}", inputs.vectors_size[0], inputs.vectors_size[1], inputs.vectors_scale[0], inputs.vectors_scale[1]),
                jitter = format_args!("{} {}", inputs.jitter[0], inputs.jitter[1]),
                depth_inverted = inputs.depth_inverted,
                picture = format_args!("{}x{} format {}", size[0], size[1], format.0),
                window = format_args!("{}x{}", window[0], window[1]),
                planes_over = over.len(),
                "frame generation: the first frame with inputs"
            );
        }
    }
    let failed = &FAILED[generator.index()];
    let picture = (size[0], size[1], format.0);
    let wanted = Made {
        picture,
        render: inputs.render,
        flags: crate::fsrfg::flags(inputs.depth_inverted, inputs.vectors_jittered, inputs.vectors_at_output, format),
    };
    if p.refused == Some(wanted) {
        return aside(p, failed);
    }
    let vr_true = crate::vr::active() && crate::vr::stereo_true();
    let eye = if vr_true { (view.near.to_bits() & 1) as usize } else { 0 };
    let eye_opt = vr_true.then_some(eye);
    let Some(pictures) = p.pictures_for(eye, size, format, each as usize, over) else {
        give_up(generator, format_args!("no textures for the generated frames"));
        return aside(p, failed);
    };
    let earlier_view = if generator == Generator::Dlss {
        p.vr_eye_earlier[eye].clone()
    } else {
        p.earlier.clone()
    };
    let reset = p.anew[eye] || inputs.reset || earlier_view.is_none();
    if crate::vr::active() {
        let qc = crate::vr::lookup_near_pose(view.near);
        let qp = if reset {
            qc
        } else {
            earlier_view
                .as_ref()
                .and_then(|ev| crate::vr::lookup_near_pose(ev.near))
                .or(qc)
        };
        p.vr_eye_poses[eye] = match (qp, qc) {
            (Some(a), Some(b)) => Some((a, b)),
            _ => None,
        };
    } else {
        p.vr_eye_poses[eye] = None;
    }
    let mut feature = if generator == Generator::Fsr {
        p.feature.clone().filter(|f| f.made_for == wanted)
    } else {
        None
    };
    let mut ngx_feature = if generator == Generator::Dlss {
        p.vr_ngx_features[eye].clone().filter(|f| f.made_for == wanted)
    } else {
        None
    };
    let mut made = None;
    let mut made_ngx = None;
    // Why the generation failed, if it did.
    let mut failure: Option<String> = None;
    let swap_chain = p.swap_chain.as_raw();
    let frame_ms = p.step.as_secs_f32() * 1000.0;
    let ran = p.run(host, |list| {
        if generator == Generator::Fsr && feature.is_none() {
            made = Some(make_feature(wanted).map(Arc::new));
            feature = made.clone().flatten();
        } else if generator == Generator::Dlss && ngx_feature.is_none() {
            made_ngx = Some(make_ngx_dlss_feature(list, wanted).map(Arc::new));
            ngx_feature = made_ngx.clone().flatten();
        }
        // SAFETY: an open list of ours; the title's textures, read where
        // the layouts they have hold a copy's read or bracketed to where
        // one does (`crate::barriers::bracket`); our pictures and copies in
        // their states of rest, which they are left in.
        unsafe {
            let (mut read, mut unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE);
            for plane in over {
                let (there, from) = crate::barriers::bracket(plane.0, crate::barriers::ACCESS_COPY_SOURCE);
                read.extend(there);
                unread.extend(from);
            }
            crate::barriers::record_textures(list, &read);
            list.ResourceBarrier(&[transition(&pictures.kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
            list.CopyResource(&pictures.kept, &shown.texture);
            for ((ours, _), plane) in pictures.over.iter().zip(over) {
                list.ResourceBarrier(&[transition(ours, OVER_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                list.CopyResource(ours, &plane.0.texture);
                list.ResourceBarrier(&[transition(ours, D3D12_RESOURCE_STATE_COPY_DEST, OVER_REST)]);
            }
            crate::barriers::record_textures(list, &unread);
            list.ResourceBarrier(&[transition(
                &pictures.kept,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
            let has_active_feature = feature.is_some() || ngx_feature.is_some();
            if has_active_feature {
                let to_write: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, PICTURE_REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS))
                    .collect();
                list.ResourceBarrier(&to_write);
                if let Some(feature) = &feature {
                    let [right, up, forward, position] = view.axes();
                    let frame = crate::fsrfg::Frame {
                        swap_chain,
                        depth: &inputs.copies.depth,
                        vectors: &inputs.copies.vectors,
                        picture: &pictures.kept,
                        output: &pictures.generated[0],
                        size,
                        format,
                        render: inputs.render,
                        jitter: inputs.jitter,
                        vectors_scale: inputs.vectors_scale,
                        planes: inputs.planes,
                        fov: inputs.fov,
                        frame_ms,
                        reset,
                        position,
                        up,
                        right,
                        forward,
                    };
                    failure = feature.context.generate(list, &frame).err();
                } else if let Some(nf) = &ngx_feature {
                    for k in 1..=each {
                        if let Err(err) = evaluate_ngx_dlss(
                            list,
                            nf,
                            &pictures,
                            &inputs,
                            &view,
                            earlier_view.as_ref(),
                            each,
                            k,
                            reset,
                        ) {
                            failure = Some(err);
                            break;
                        }
                    }
                }
                let to_show: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, PICTURE_REST))
                    .collect();
                list.ResourceBarrier(&to_show);
            }
            list.ResourceBarrier(&[transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, PICTURE_REST)]);
        }
    });
    // What the list names, until it has run.
    p.retire(Box::new((pictures.clone(), inputs.copies.clone(), feature.clone(), ngx_feature.clone())));
    match made {
        Some(Some(new)) => {
            if let Some(old) = p.feature.replace(new) {
                p.retire(Box::new(old));
            }
        }
        Some(None) => p.refused = Some(wanted),
        None => {}
    }
    match made_ngx {
        Some(Some(new)) => {
            if let Some(old) = p.vr_ngx_features[eye].replace(new) {
                p.retire(Box::new(old));
            }
        }
        Some(None) => p.refused = Some(wanted),
        None => {}
    }
    if !ran {
        // Nothing of ours ran: the caller's copy shows the frame.
        give_up(generator, format_args!("a list of ours did not run"));
        return aside(p, failed);
    }
    if (feature.is_none() && ngx_feature.is_none()) || failure.is_some() {
        failed.fetch_add(1, Relaxed);
        if let Some(why) = failure {
            static SAID: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
            if !SAID[generator.index()].swap(true, Relaxed) {
                tracing::error!(
                    "{} frame generation: {why}; the frame is presented as it is (said once; counted)",
                    generator.name()
                );
            }
            p.failures += 1;
            if p.failures >= FAILURES_TO_GIVE_UP {
                give_up(generator, format_args!("{FAILURES_TO_GIVE_UP} generations failed in a row, the last: {why}"));
            }
        }
        // The title's picture is in ours: shown from there, once.
        p.anew[eye] = true;
        p.earlier = None;
        p.vr_eye_earlier[eye] = None;
        p.show(host, Shown::Kept, eye_opt);
        return true;
    }
    p.failures = 0;
    p.anew[eye] = false;
    if generator == Generator::Dlss {
        p.vr_eye_earlier[eye] = Some(view);
    } else {
        p.earlier = Some(view);
    }
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[generator.index()].fetch_add(u64::from(each), Relaxed);
    // The first generated frame now; the others and the title's own at
    // even steps of its frame time (tagged with `eye_opt` so Dual Per-Eye
    // VR never mixes Left & Right eye textures or poses across the pacer!).
    p.show(host, Shown::Generated(0), eye_opt);
    // Anchor pacing to when the GPU finishes generating `Generated(0)` so
    // `Kept` follows by a full half-interval instead of bunching up!
    p.anchor = pace_from_made().then_some((p.sent, now));
    let step = p.interval / (each + 1);
    for k in 1..each {
        p.waiting.push_back((now + step * k, Shown::Generated(k as usize), eye_opt));
    }
    p.waiting.push_back((now + step * each, Shown::Kept, eye_opt));
    drop(presenting);
    WAITING.notify_one();
    true
}

/// DLSS, through Streamline: the frames generated to each of the title's
/// as last given to it (0: off), plus per-present validation, history and
/// resource lifetime state.
static SL_EACH: AtomicU32 = AtomicU32::new(0);

const IDENTITY: [[f32; 4]; 4] = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

/// `LARP_SLFG_NO_CAMERA=1`: give Streamline identity clip-to-clip transforms
/// and an origin camera regardless of the title's camera (LarpCity #590/#4420).
fn streamline_without_camera() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_SLFG_NO_CAMERA")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"));
        if on {
            tracing::info!("Streamline: title camera disabled for frame generation (LARP_SLFG_NO_CAMERA=1)");
        }
        on
    })
}

#[derive(Clone, Copy)]
struct StreamlineCamera {
    view: View,
    earlier: Option<View>,
}

/// Camera choice for Streamline and whether history must reset (first frame or
/// switching between having a title camera and falling back to projection only).
fn streamline_camera(previous: Option<Option<View>>, now: Option<View>) -> (Option<StreamlineCamera>, bool) {
    let anew = previous.map(|earlier| earlier.is_some()) != Some(now.is_some());
    (now.map(|view| StreamlineCamera { view, earlier: previous.flatten() }), anew)
}

struct StreamlineProjection {
    to_clip: [[f32; 4]; 4],
    from_clip: [[f32; 4]; 4],
    near: f32,
    far: f32,
    fov: f32,
    aspect: f32,
}

impl StreamlineProjection {
    fn new(planes: [f32; 2], fov: f32, render: [u32; 2], depth_inverted: bool) -> Option<Self> {
        const FAR_LIMIT: f32 = 1e30;
        let near = planes[0].min(planes[1]);
        let far = planes[0].max(planes[1]);
        if planes.iter().any(|plane| plane.is_nan())
            || !(0.0 < near && near < far.min(FAR_LIMIT) && 0.01 < fov && fov < 3.1)
            || render.contains(&0)
        {
            return None;
        }
        let aspect = f64::from(render[0]) / f64::from(render[1]);
        let y = 1.0 / (f64::from(fov) * 0.5).tan();
        let x = y / aspect;
        let (n, f) = (f64::from(near), f64::from(far));
        let (a, b) = match (far >= FAR_LIMIT, depth_inverted) {
            (false, false) => (f / (f - n), -n * f / (f - n)),
            (false, true) => (-n / (f - n), n * f / (f - n)),
            (true, false) => (1.0, -n),
            (true, true) => (0.0, n),
        };
        let to_clip = single(&[[x, 0.0, 0.0, 0.0], [0.0, y, 0.0, 0.0], [0.0, 0.0, a, 1.0], [0.0, 0.0, b, 0.0]]);
        let from_clip =
            single(&[[1.0 / x, 0.0, 0.0, 0.0], [0.0, 1.0 / y, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, 1.0, -a / b]]);
        if !to_clip.iter().chain(&from_clip).flatten().all(|v| v.is_finite()) {
            return None;
        }
        Some(Self { to_clip, from_clip, near, far: far.min(FAR_LIMIT), fov, aspect: aspect as f32 })
    }
}

struct StreamlineCameraConstants {
    to_clip: [[f32; 4]; 4],
    from_clip: [[f32; 4]; 4],
    clip_to_prev_clip: [[f32; 4]; 4],
    prev_clip_to_clip: [[f32; 4]; 4],
    axes: [[f32; 3]; 4],
    near: f32,
    far: f32,
    fov: f32,
    aspect: f32,
}

impl StreamlineCameraConstants {
    fn of(camera: Option<&StreamlineCamera>, projection: &StreamlineProjection) -> Self {
        let fallback = Self {
            to_clip: projection.to_clip,
            from_clip: projection.from_clip,
            clip_to_prev_clip: IDENTITY,
            prev_clip_to_clip: IDENTITY,
            axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, 0.0]],
            near: projection.near,
            far: projection.far,
            fov: projection.fov,
            aspect: projection.aspect,
        };
        let Some(camera) = camera else { return fallback };
        let view = &camera.view;
        let earlier = camera.earlier.as_ref().unwrap_or(view);
        let with_camera = Self {
            to_clip: single(&view.to_clip),
            from_clip: single(&view.from_clip),
            clip_to_prev_clip: single(&view.clip_to_clip_of(earlier)),
            prev_clip_to_clip: single(&earlier.clip_to_clip_of(view)),
            axes: view.axes(),
            near: view.near,
            far: view.far,
            fov: view.fov,
            aspect: view.aspect,
        };
        let finite = [with_camera.to_clip, with_camera.from_clip, with_camera.clip_to_prev_clip, with_camera.prev_clip_to_clip]
            .iter()
            .flatten()
            .flatten()
            .chain(with_camera.axes.iter().flatten())
            .all(|v| v.is_finite());
        if finite { with_camera } else { fallback }
    }
}

#[derive(Default)]
struct StreamlineState {
    /// Whether DLSS-G is enabled for the Present about to run / just ran.
    on: bool,
    /// Active generated frames per title frame (1 = 2x, 2 = 3x, 3 = 4x).
    count: u32,
    /// Whether we probed `dlssg_get_state` with real back-buffer dimensions yet.
    probed_most: bool,
    /// Camera of the last usable frame (`None` = prior frame had no inputs,
    /// `Some(None)` = prior frame used fallback projection without camera).
    earlier: Option<Option<View>>,
    /// `[render, vectors_size, back_buffer]` of the last tagged frame.
    previous_sizes: Option<[[u32; 2]; 3]>,
    /// Whether the previous tagged frame carried `BUFFER_HUDLESS`.
    had_hudless: bool,
    /// Window focus state captured in `streamline_before_present` for `after_present`.
    focused: bool,
    focus_regained: bool,
    /// Tagged input copies and HUD-less textures kept alive across 4 presents.
    kept: VecDeque<Box<dyn std::any::Any + Send>>,
}

static SL_STATE: Mutex<Option<StreamlineState>> = Mutex::new(None);

#[derive(Default)]
struct SlHudlessPool {
    made_for: ([u32; 2], i32),
    slots: Vec<Arc<ID3D12Resource>>,
}

static SL_HUDLESS: Mutex<SlHudlessPool> = Mutex::new(SlHudlessPool { made_for: ([0, 0], 0), slots: Vec::new() });

/// Records a copy of the title's HUD-less color (`source`, currently in
/// `COPY_SOURCE`) onto `host.rs`'s existing present copy list into an idle slot
/// left in `PICTURE_REST` (`NON_PIXEL_SHADER_RESOURCE`), ready for Streamline
/// `VALID_UNTIL_PRESENT` tagging with zero extra command list submissions.
pub(crate) fn record_sl_hudless(
    list: &ID3D12GraphicsCommandList,
    source: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
) -> Option<Arc<ID3D12Resource>> {
    const SLOTS: usize = 5;
    let mut pool = held(&SL_HUDLESS);
    if pool.made_for != (size, format.0) {
        pool.slots.clear();
        pool.made_for = (size, format.0);
    }
    let chosen = if let Some(slot) = pool.slots.iter().find(|s| Arc::strong_count(s) == 1) {
        slot.clone()
    } else if pool.slots.len() < SLOTS {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let tex = Arc::new(texture(&desc, PICTURE_REST)?);
        pool.slots.push(tex.clone());
        tex
    } else {
        return None;
    };
    // SAFETY: `list` is open, `source` is in `COPY_SOURCE`, and `chosen` is
    // uniquely owned in `PICTURE_REST` (`NON_PIXEL_SHADER_RESOURCE`).
    unsafe {
        list.ResourceBarrier(&[transition(&chosen, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
        list.CopyResource(&*chosen, source);
        list.ResourceBarrier(&[transition(&chosen, D3D12_RESOURCE_STATE_COPY_DEST, PICTURE_REST)]);
    }
    Some(chosen)
}

/// Streamline's frame generation off, its resources kept.
fn streamline_off(size: [u32; 2]) {
    crate::streamline::dlssg(false, 1, size);
    SL_EACH.store(0, Relaxed);
    GENERATED_EACH.store(0, Relaxed);
    RUNNING.store(0, Relaxed);
    if let Some(state) = held(&SL_STATE).as_mut() {
        state.on = false;
        state.count = 0;
        state.earlier = None;
        state.previous_sizes = None;
        state.had_hudless = false;
    }
    forget_inputs();
    tracing::info!("DLSS frame generation: off; the title's frames are presented as they are");
}

/// Called right before `p.swap_chain.Present` when Streamline owns the swap
/// chain (`streamline::live()`): sets validated camera/projection constants,
/// tags depth/motion vectors (and optional HUD-less texture) with
/// `VALID_UNTIL_PRESENT`, and enables/disables DLSS-G cleanly.
pub(crate) fn streamline_before_present(
    swap_chain: &IDXGISwapChain3,
    size: [u32; 2],
    plain: bool,
    hudless: Option<Arc<ID3D12Resource>>,
) {
    let _zone = larp_tracy::zone!("frame generation: Streamline before_present");
    let target = wanted();
    let count = if target.0 == Generator::Dlss { target.1 } else { 0 };
    if count != SL_EACH.load(Relaxed) {
        if count == 0 {
            if SL_EACH.load(Relaxed) != 0 {
                streamline_off(size);
            }
            if target.0 == Generator::Dlss {
                let _ = held(&SUBMITTED).take();
            }
            return;
        }
        SL_EACH.store(count, Relaxed);
        GENERATED_EACH.store(count, Relaxed);
        RUNNING.store(Generator::Dlss.index() as u32 + 1, Relaxed);
        tracing::info!(
            generated_each = count,
            buffers = crate::streamline::buffers(),
            "DLSS frame generation: on, {count} generated to each frame of the title ({}x); Streamline presents \
             and paces",
            count + 1
        );
    }
    if count == 0 {
        if target.0 == Generator::Dlss {
            let _ = held(&SUBMITTED).take();
        }
        return;
    }
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let inputs = held(&SUBMITTED).take();
    let frame = crate::reflex::presenting_frame();
    let mut sl_guard = held(&SL_STATE);
    let state = sl_guard.get_or_insert_with(StreamlineState::default);
    let previous_sizes = state.previous_sizes.take();

    let disable = |state: &mut StreamlineState, counter: &AtomicU64| {
        counter.fetch_add(1, Relaxed);
        if state.on && frame != 0 {
            crate::streamline::clear_tags(frame, size);
        }
        state.on = false;
        state.earlier = None;
        state.previous_sizes = None;
        state.had_hudless = false;
        crate::streamline::dlssg(false, count, size);
    };

    if plain {
        return disable(state, &STEPPED_ASIDE);
    }
    let Some(inputs) = inputs else {
        return disable(state, &NO_INPUTS);
    };
    if frame == 0 {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!("DLSS frame generation: a present without a Reflex frame; such frames are not generated to (said once)");
        }
        return disable(state, &FAILED[Generator::Dlss.index()]);
    }
    for (extent, desc) in [inputs.render, inputs.vectors_size].into_iter().zip(inputs.copies.made_for) {
        if extent.contains(&0) || u64::from(extent[0]) > desc.Width || extent[1] > desc.Height {
            return disable(state, &NO_INPUTS);
        }
    }
    if !inputs.jitter.iter().chain(&inputs.vectors_scale).all(|v| v.is_finite()) {
        return disable(state, &NO_INPUTS);
    }
    let Some(projection) = StreamlineProjection::new(inputs.planes, inputs.fov, inputs.render, inputs.depth_inverted) else {
        return disable(state, &NO_CAMERA);
    };

    // Track window focus so Alt-Tabbing never permanently exhausts SL_STUCK_TRIES
    // and regaining focus immediately re-arms Streamline DLSS-G.
    let focused = unsafe {
        swap_chain.GetHwnd().ok().is_none_or(|hwnd| {
            let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
            fg.0.is_null() || fg == hwnd
        })
    };
    static WAS_FOCUSED: AtomicBool = AtomicBool::new(true);
    let focus_regained = focused && !WAS_FOCUSED.swap(true, Relaxed);
    if !focused {
        WAS_FOCUSED.store(false, Relaxed);
    }
    state.focused = focused;
    state.focus_regained = focus_regained;
    if focus_regained {
        state.earlier = None;
    }

    let view = if streamline_without_camera() {
        None
    } else {
        inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs))
    };
    let (camera, anew) = streamline_camera(state.earlier.replace(view), view);
    let sizes = [inputs.render, inputs.vectors_size, size];
    let sizes_changed = previous_sizes != Some(sizes);
    let reset = inputs.reset || anew || sizes_changed || focus_regained;

    let cam = StreamlineCameraConstants::of(camera.as_ref(), &projection);
    let [right, up, forward, position] = cam.axes;
    let scale = |v: f32| if v == 0.0 { 1.0 } else { v };
    let mut constants = crate::streamline::Constants::default();
    constants.view_to_clip = cam.to_clip;
    constants.clip_to_view = cam.from_clip;
    constants.clip_to_prev_clip = cam.clip_to_prev_clip;
    constants.prev_clip_to_clip = cam.prev_clip_to_clip;
    constants.jitter = inputs.jitter;
    constants.mvec_scale = [
        scale(inputs.vectors_scale[0]) / inputs.vectors_size[0] as f32,
        scale(inputs.vectors_scale[1]) / inputs.vectors_size[1] as f32,
    ];
    constants.position = position;
    constants.up = up;
    constants.right = right;
    constants.forward = forward;
    constants.near = cam.near;
    constants.far = cam.far;
    constants.fov = cam.fov;
    constants.aspect = cam.aspect;
    constants.depth_inverted = u8::from(inputs.depth_inverted);
    constants.camera_motion_included = 1;
    constants.motion_vectors_3d = 0;
    constants.reset = u8::from(reset);
    constants.motion_vectors_jittered = u8::from(inputs.vectors_jittered);

    if !crate::streamline::set_constants(frame, &constants) {
        return disable(state, &FAILED[Generator::Dlss.index()]);
    }

    let extent = |w: u32, h: u32| crate::streamline::Extent { top: 0, left: 0, width: w, height: h };
    let tagged = crate::streamline::tag_for_present(
        frame,
        crate::streamline::Tag {
            texture: &inputs.copies.depth,
            state: INPUT_REST.0 as u32,
            extent: extent(inputs.render[0], inputs.render[1]),
        },
        crate::streamline::Tag {
            texture: &inputs.copies.vectors,
            state: INPUT_REST.0 as u32,
            extent: extent(inputs.vectors_size[0], inputs.vectors_size[1]),
        },
        hudless.as_ref().map(|kept| crate::streamline::Tag {
            texture: kept,
            state: PICTURE_REST.0 as u32,
            extent: extent(size[0], size[1]),
        }),
        state.had_hudless,
    );
    if !tagged {
        return disable(state, &FAILED[Generator::Dlss.index()]);
    }

    // Keep tagged copies alive across Streamline's 4 back-buffer flight depth.
    state.kept.push_back(Box::new((inputs.copies.clone(), hudless.clone())));
    while state.kept.len() > 4 {
        state.kept.pop_front();
    }

    if !state.probed_most {
        state.probed_most = true;
        if let Some((_, _, most)) = crate::streamline::dlssg_state(Some(size)) {
            if most != 0 {
                DLSS_MOST.store(most, Relaxed);
                tracing::info!(most, size = ?size, "Streamline: DLSS-G max generated frames probed");
            }
        }
    }

    let active_count = if focus_regained {
        let res = crate::streamline::dlssg_rearm(count, size);
        tracing::info!(
            generated_each = res.unwrap_or(count),
            "DLSS frame generation: window focus regained; re-armed DLSS-G"
        );
        res
    } else {
        crate::streamline::dlssg(true, count, size)
    };
    let Some(active_count) = active_count else {
        return disable(state, &FAILED[Generator::Dlss.index()]);
    };

    state.on = true;
    state.count = active_count;
    state.previous_sizes = Some(sizes);
    state.had_hudless = hudless.is_some();
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[Generator::Dlss.index()].fetch_add(u64::from(active_count), Relaxed);

    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| {
        tracing::info!(
            render = ?inputs.render,
            motion_vectors = ?inputs.vectors_size,
            back_buffer = ?size,
            camera = camera.is_some(),
            hudless = hudless.is_some(),
            near = constants.near,
            far = constants.far,
            fov = constants.fov,
            depth_inverted = constants.depth_inverted,
            jitter = ?constants.jitter,
            mvec_scale = ?constants.mvec_scale,
            "Streamline: first frame tagged with VALID_UNTIL_PRESENT"
        );
    });
}

/// Called right after `p.swap_chain.Present` when Streamline owns the swap
/// chain: reads DLSS-G's post-present state, updates the overlay's shown-FPS
/// counter, and handles stuck/map-screen recovery.
pub(crate) fn streamline_after_present(size: [u32; 2]) {
    let (on, count, focused, focus_regained, hudless) = {
        let sl_guard = held(&SL_STATE);
        let Some(state) = sl_guard.as_ref() else { return };
        if !state.on {
            return;
        }
        (state.on, state.count, state.focused, state.focus_regained, state.had_hudless)
    };
    if !on {
        return;
    }
    let Some((status, presented, most)) = crate::streamline::dlssg_state(None) else {
        return;
    };
    // The panel's shown rate (F9) counts the frames Streamline added to the last present.
    // After Alt-Tab re-arm (or under MFG-Unlocker/DLSS INT8), `slDLSSGGetState` can report
    // `status == 0` with `num_frames_actually_presented == 1` even while FG is actively
    // generating `count` frames per title present. Fall back to `count` whenever DLSS-G
    // reports healthy (`status == 0`) and the window is focused.
    let extra = if presented >= 2 {
        presented - 1
    } else if status == 0 && focused {
        count
    } else {
        0
    };
    crate::overlay::perf::presented_more(u64::from(extra));
    if most != 0 {
        DLSS_MOST.store(most, Relaxed);
    }
    static STATUS: AtomicU32 = AtomicU32::new(0);
    if STATUS.swap(status, Relaxed) != status {
        tracing::warn!(
            status = format_args!("{status:#x}"),
            "DLSS frame generation: DLSS-G status changed (0 fine; bits: 1 resolution too low, \
             2 Reflex not seen, 4 HDR format, 8 constants invalid, 16 GetCurrentBackBufferIndex not called)"
        );
    }
    static STUCK: AtomicU32 = AtomicU32::new(0);
    static TRIES: AtomicU32 = AtomicU32::new(0);
    static LAST_RETRY: Mutex<Option<Instant>> = Mutex::new(None);
    const SL_STUCK_AFTER: u32 = 90;
    const SL_STUCK_TRIES: u32 = 3;
    const SL_RETRY_COOLDOWN: Duration = Duration::from_secs(15);
    if focus_regained || presented >= 2 {
        STUCK.store(0, Relaxed);
        TRIES.store(0, Relaxed);
        *held(&LAST_RETRY) = None;
    } else if !focused {
        STUCK.store(0, Relaxed);
    } else if TRIES.load(Relaxed) < SL_STUCK_TRIES {
        let stuck = STUCK.fetch_add(1, Relaxed) + 1;
        if stuck >= SL_STUCK_AFTER {
            STUCK.store(0, Relaxed);
            let tries = TRIES.fetch_add(1, Relaxed) + 1;
            *held(&LAST_RETRY) = Some(Instant::now());
            crate::streamline::dlssg(false, count, size);
            tracing::warn!(
                presents = SL_STUCK_AFTER,
                tries,
                status = format_args!("{status:#x}"),
                "DLSS frame generation: showed one frame a present that long; switched off to be \
                 switched on again"
            );
        }
    } else {
        // Issue #67: 30-fps pause/map screens can exhaust SL_STUCK_TRIES while the window stays
        // focused. After a cooldown, re-arm automatically so leaving the map recovers FG without
        // needing an Alt-Tab cycle.
        let ready_to_rearm = held(&LAST_RETRY).is_some_and(|t| t.elapsed() >= SL_RETRY_COOLDOWN);
        if ready_to_rearm {
            STUCK.store(0, Relaxed);
            TRIES.store(0, Relaxed);
            *held(&LAST_RETRY) = Some(Instant::now());
            if let Some(state) = held(&SL_STATE).as_mut() {
                state.earlier = None;
            }
            crate::streamline::dlssg_rearm(count, size);
            tracing::info!(
                generated_each = count,
                status = format_args!("{status:#x}"),
                "DLSS frame generation: cooldown elapsed after stuck retries; re-armed DLSS-G"
            );
        }
    }
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = held(&LAST);
    if last.is_none_or(|t| t.elapsed() >= Duration::from_secs(10)) {
        *last = Some(Instant::now());
        tracing::info!(
            status = format_args!("{status:#x}"),
            presented_each = presented,
            most_generated = most,
            hudless,
            "DLSS frame generation: running"
        );
    }
}

/// The swap chain's buffers are about to be made again: nothing of ours
/// waits to be shown, and no list of ours that names a buffer still runs.
pub(crate) fn before_resize() {
    if crate::streamline::live() {
        // Off for the resize (DLSS-G presents on a thread of its own while
        // on); the next frame with inputs turns it on again.
        crate::streamline::resizing();
        if let Some(state) = held(&SL_STATE).as_mut() {
            state.on = false;
            state.earlier = None;
            state.previous_sizes = None;
            state.had_hudless = false;
            state.kept.clear();
        }
        held(&SL_HUDLESS).slots.clear();
    }
    let mut presenting = held(&PRESENTING);
    let Some(p) = presenting.as_mut() else { return };
    DROPPED.fetch_add(p.waiting.len() as u64, Relaxed);
    p.waiting.clear();
    p.anchor = None;
    p.anew = [true, true];
    p.earlier = None;
    p.vr_eye_earlier = [None, None];
    p.wait();
}

/// Whether the steps between shown pictures start when the card has made
/// the first generated one (`LARP_FG_PACE_MADE`, on unless `0`).
fn pace_from_made() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_FG_PACE_MADE").map_or(true, |v| v.trim() != "0"))
}

/// Maximum fence-wait / schedule-shift budget for `pacer()`'s anchor so `Kept`
/// always stays strictly ahead of the next title present across 2x, 3x, and 4x.
fn anchor_wait_cap(interval: Duration, each: u32) -> Duration {
    let slot = interval / (each.max(1) + 1);
    let margin = Duration::from_millis(1).min(slot / 4);
    slot.saturating_sub(margin)
}

/// The thread that shows the pictures that wait, each at its time.
fn pacer() {
    crate::host::frame_thread();
    // Elevate NGX FG pacer to THREAD_PRIORITY_HIGHEST (+2) so half-frame fence
    // checks and `Shown::Kept` flips are never jittered by background threads.
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
        };
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    let Some(host) = crate::host::host() else { return };
    let mut presenting = held(&PRESENTING);
    loop {
        if let Some(p) = presenting.as_mut()
            && let Some((value, since)) = p.anchor
        {
            // SAFETY: our fence.
            let made = unsafe { p.fence.GetCompletedValue() } >= value;
            let took = since.elapsed();
            let each = (p.waiting.len() as u32).max(generated_each()).max(1);
            let most = anchor_wait_cap(p.interval, each);
            if made || took >= most {
                p.anchor = None;
                let shift = took.min(most);
                for (at, _, _) in p.waiting.iter_mut() {
                    *at += shift;
                }
            } else {
                presenting = WAITING
                    .wait_timeout(presenting, Duration::from_micros(500))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
                continue;
            }
        }
        let due = presenting.as_ref().and_then(|p| p.waiting.front().map(|(at, _, _)| *at));
        presenting = match due {
            None => WAITING.wait(presenting).unwrap_or_else(|e| e.into_inner()),
            Some(at) => {
                let now = Instant::now();
                if at > now {
                    WAITING.wait_timeout(presenting, at - now).unwrap_or_else(|e| e.into_inner()).0
                } else {
                    if let Some(p) = presenting.as_mut()
                        && let Some((_, shown, eye_opt)) = p.waiting.pop_front()
                    {
                        let _zone = larp_tracy::zone!("frame generation: show a waiting picture");
                        p.show(host, shown, eye_opt);
                    }
                    presenting
                }
            }
        };
    }
}

/// The report's line (diagnostics builds): what was counted since the last;
/// none for a stretch it was off all through.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let seconds = held(&LAST).replace(Instant::now()).map_or(0.0, |last| last.elapsed().as_secs_f64());
    if generated_each() == 0 && TITLE_FRAMES.load(Relaxed) == 0 {
        return;
    }
    let take = |v: &AtomicU64| v.swap(0, Relaxed) as f64;
    let per_second = |v: f64| if seconds > 0.0 { v / seconds } else { 0.0 };
    let [dlss, fsr] = [Generator::Dlss, Generator::Fsr].map(|g| g.index());
    let (presented, title) = (take(&PRESENTED), take(&TITLE_FRAMES));
    tracing::debug!(
        "  frame generation {}: per second {:.1} frames generated by DLSS and {:.1} by FSR, {:.1} presented by \
         it, {:.1} of the title's frames; per frame of the title {:.2} input copies, {:.2} presented as they are \
         for no submitted dispatch, {:.2} for no camera, {:.2} read back at once, {:.2} failed with DLSS and \
         {:.2} with FSR (generation, feature or list), {:.2} resets, {:.2} of its own pictures shown late (the \
         next frame was there), {:.2} generated pictures let go; {} inputs of lists never submitted; since the \
         start {} FSR contexts made, {} input copy pairs",
        match (running(), generated_each()) {
            (Some(generator), n) if n != 0 => format!("{} {}x", generator.name(), n + 1),
            _ => "off".to_owned(),
        },
        per_second(take(&GENERATED[dlss])),
        per_second(take(&GENERATED[fsr])),
        per_second(presented),
        per_second(title),
        take(&COPIED) / frames,
        take(&NO_INPUTS) / frames,
        take(&NO_CAMERA) / frames,
        take(&STEPPED_ASIDE) / frames,
        take(&FAILED[dlss]) / frames,
        take(&FAILED[fsr]) / frames,
        take(&RESETS) / frames,
        take(&LATE) / frames,
        take(&DROPPED) / frames,
        UNSUBMITTED.swap(0, Relaxed),
        FEATURES.load(Relaxed),
        COPIES_MADE.load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::{Arc, COPY_SLOTS, CopySlot, StreamlineProjection, copy_slot, mul};

    #[test]
    fn input_copy_pool_uses_only_idle_slots() {
        let pool: Vec<_> = (0..COPY_SLOTS).map(Arc::new).collect();
        let mut in_flight = pool.clone();
        assert_eq!(copy_slot(&pool[..COPY_SLOTS - 1], |_| true), Some(CopySlot::New));
        assert_eq!(copy_slot(&pool, |_| true), None);

        let last = COPY_SLOTS - 1;
        in_flight.pop();
        assert_eq!(copy_slot(&pool, |&key| key == last), Some(CopySlot::Reuse(last)));
        assert_eq!(copy_slot(&pool, |&key| key == 0), Some(CopySlot::Replace(last)));
    }

    #[test]
    fn streamline_projection_maps_depth_and_inverts_clip_space() {
        let near = 0.2;
        for far in [900.0, f32::INFINITY, f32::MAX] {
            for inverted in [false, true] {
                let planes = if inverted { [far, near] } else { [near, far] };
                let projection = StreamlineProjection::new(planes, 1.0, [2560, 1080], inverted).unwrap();
                let m = projection.to_clip;
                let depth = |z: f32| m[2][2] + m[3][2] / z;
                let near_depth = if inverted { 1.0 } else { 0.0 };
                assert!((depth(near) - near_depth).abs() < 1e-6);
                assert!((depth(far) - (1.0 - near_depth)).abs() < 1e-6);
                assert!((m[1][1] / m[0][0] - 2560.0 / 1080.0).abs() < 1e-6);
                assert!(projection.far.is_finite());

                let to_double = |m: [[f32; 4]; 4]| m.map(|row| row.map(f64::from));
                let round_trip = mul(&to_double(m), &to_double(projection.from_clip));
                for (i, row) in round_trip.iter().enumerate() {
                    for (j, value) in row.iter().enumerate() {
                        assert!((value - f64::from(i == j)).abs() < 1e-6);
                    }
                }
            }
        }
    }

    #[test]
    fn streamline_projection_rejects_invalid_inputs() {
        for planes in [[f32::NAN, 20.0], [1.0, f32::NAN], [1.0, 1.0], [0.0, 20.0], [f32::INFINITY; 2]] {
            assert!(StreamlineProjection::new(planes, 1.0, [1280, 720], true).is_none());
        }
        assert!(StreamlineProjection::new([1.0, 20.0], f32::INFINITY, [1280, 720], true).is_none());
        assert!(StreamlineProjection::new([1.0, 20.0], 1.0, [0, 720], true).is_none());
    }
}
