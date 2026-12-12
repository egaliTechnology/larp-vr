//! Real-time spoken profanity & content filter for the title (`larp-hle`).
//!
//! Supports two complementary paths:
//! 1. **Zero-delay subtitle path** (`on_subtitle_text` / `censor_text`): censors subtitle text
//!    and schedules proportional smooth fade-mutes without adding audio latency.
//! 2. **Local streaming speech filter** (`StreamFilter`): dynamically loads `libvosk.dll` +
//!    `vosk-model-small-en-us-0.15` from `%LOCALAPPDATA%\larp\filter\` (or `filter\` beside
//!    `larp.exe`) via `LoadLibraryW` (zero compile-time C++ dependency). Buffers mono/stereo
//!    voice streams by ~700 ms, detects filtered words (F-word, shit, Lord's name in vain, etc.)
//!    with word-level timestamps, and applies a smooth 15 ms cosine fade-mute over the exact
//!    word span before PCM reaches the mixer.

use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, CString, c_char, c_float, c_int, c_short, c_void};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Single-word profanity list (lowercase, matched on word boundaries).
const SINGLE_WORDS: &[&str] = &[
    // F-word family
    "fuck",
    "fucked",
    "fucker",
    "fuckers",
    "fuckin",
    "fucking",
    "fucks",
    "fuk",
    "fuckedup",
    "motherfuck",
    "motherfucker",
    "motherfuckers",
    "motherfuckin",
    "motherfucking",
    "muthafucka",
    "muthafucker",
    "clusterfuck",
    "mindfuck",
    "wtf",
    // Shit family
    "shit",
    "shits",
    "shitted",
    "shittin",
    "shitting",
    "shitty",
    "bullshit",
    "bullshitting",
    "horseshit",
    "dipshit",
    "apeshit",
    "batshit",
    "chickenshit",
    "dogshit",
    "shithead",
    "shitshow",
    // Lord's name in vain (single words)
    "goddamn",
    "goddamned",
    "goddamnit",
    "goddammit",
    "goddam",
    "jesus",
    "christ",
    "chrissake",
    "chrissakes",
    "goddamm",
];

/// Multi-word phrases (lowercase, consecutive words) — catches phrases like "god damn" or "oh my god"
/// without false-positiving benign standalone uses of "god" or "lord".
const PHRASES: &[&[&str]] = &[
    &["god", "damn"],
    &["god", "damned"],
    &["god", "damnit"],
    &["god", "dammit"],
    &["oh", "my", "god"],
    &["my", "god"],
    &["dear", "god"],
    &["swear", "to", "god"],
    &["for", "god", "sake"],
    &["for", "gods", "sake"],
    &["for", "christ", "sake"],
    &["for", "christs", "sake"],
    &["jesus", "christ"],
    &["christ", "almighty"],
    &["good", "lord"],
    &["oh", "lord"],
    &["lord", "almighty"],
    &["holy", "shit"],
    &["what", "the", "fuck"],
];

static ENABLED: AtomicBool = AtomicBool::new(false);
static NEXT_STREAM_ID: AtomicU64 = AtomicU64::new(1);
static MUTED_WORDS_COUNT: AtomicU64 = AtomicU64::new(0);
static INIT_LOGGED: AtomicBool = AtomicBool::new(false);

/// Maximum simultaneous Vosk recognizers on the background worker thread.
const MAX_CONCURRENT_RECOGNIZERS: usize = 4;
/// Lookahead buffer duration in milliseconds (700 ms lets the background worker emit timestamps before playback).
const LOOKAHEAD_MS: u32 = 700;
/// Fade-in / fade-out ramp duration in milliseconds (15 ms smooth ramp prevents clicks/pops).
const FADE_MS: f32 = 15.0;
/// Extra padding before/after detected word span in seconds.
const PAD_BEFORE_S: f64 = 0.05;
const PAD_AFTER_S: f64 = 0.08;
/// Idle timeout before a background recognizer is retired to free its slot.
const IDLE_RETIRE_SECS: u64 = 3;
/// Minimum RMS (on 16-bit PCM scale) to activate a new recognizer (skips silence/quiet ambient).
const SPEECH_RMS_THRESHOLD_SQ: f64 = 240.0 * 240.0;

/// Zero-delay subtitle mute windows (for subtitled cutscene/mission dialogue).
static SUBTITLE_WINDOWS: Mutex<Vec<(Instant, Instant)>> = Mutex::new(Vec::new());
static SUBTITLE_ACTIVE_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);

/// Custom user word list loaded once from `%LOCALAPPDATA%\larp\profanity_words.txt`.
static CUSTOM_WORDS: OnceLock<Vec<String>> = OnceLock::new();

pub fn enabled() -> bool {
    static ENV_INIT: OnceLock<()> = OnceLock::new();
    ENV_INIT.get_or_init(|| {
        if let Ok(v) = std::env::var("LARP_CONTENT_FILTER") {
            let s = v.trim().to_ascii_lowercase();
            if matches!(s.as_str(), "1" | "on" | "true" | "yes") {
                ENABLED.store(true, Ordering::Release);
            }
        }
    });
    ENABLED.load(Ordering::Acquire)
}

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Release);
    if on {
        let _ = worker_tx();
    }
}

pub fn muted_words_count() -> u64 {
    MUTED_WORDS_COUNT.load(Ordering::Relaxed)
}

fn custom_words() -> &'static [String] {
    CUSTOM_WORDS.get_or_init(|| {
        let path = filter_dir().join("profanity_words.txt");
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Vec::new();
        };
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with(';'))
            .map(|l| l.to_ascii_lowercase())
            .collect()
    })
}

fn normalize_word(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphabetic())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Returns `true` if `word` (already lowercase ASCII letters) is on the single-word filter list.
pub fn is_filtered_word(word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    if SINGLE_WORDS.contains(&word) {
        return true;
    }
    if word.starts_with("fuck") || word.contains("fuck") || word.starts_with("goddam") {
        return true;
    }
    custom_words().iter().any(|w| w == word)
}

/// Checks if a sequence of normalized words ends with (or contains at `idx`) a filtered phrase.
/// Returns `Some(phrase_len)` if a filtered single word or multi-word phrase starts at `idx`.
pub fn match_filtered_at(words: &[String], idx: usize) -> Option<usize> {
    let w = words.get(idx)?.as_str();
    for phrase in PHRASES {
        if idx + phrase.len() <= words.len()
            && phrase.iter().enumerate().all(|(k, &pw)| words[idx + k] == pw)
        {
            return Some(phrase.len());
        }
    }
    if is_filtered_word(w) {
        return Some(1);
    }
    None
}

/// Censors any filtered words/phrases in a subtitle string with `****`.
pub fn censor_text(text: &str) -> String {
    let raw_tokens: Vec<&str> = text.split_whitespace().collect();
    let norm: Vec<String> = raw_tokens.iter().map(|t| normalize_word(t)).collect();
    let mut out = Vec::with_capacity(raw_tokens.len());
    let mut i = 0;
    while i < raw_tokens.len() {
        if let Some(len) = match_filtered_at(&norm, i) {
            for _ in 0..len {
                out.push("****");
            }
            i += len;
        } else {
            out.push(raw_tokens[i]);
            i += 1;
        }
    }
    out.join(" ")
}

/// Schedules zero-delay proportional mute windows for a subtitled dialogue line.
pub fn on_subtitle_text(text: &str, duration_ms: u64) {
    if !enabled() || text.is_empty() || duration_ms == 0 {
        return;
    }
    let now = Instant::now();
    let end = now + Duration::from_millis(duration_ms);
    if let Ok(mut until) = SUBTITLE_ACTIVE_UNTIL.lock() {
        *until = Some(end);
    }
    let raw_tokens: Vec<&str> = text.split_whitespace().collect();
    let norm: Vec<String> = raw_tokens.iter().map(|t| normalize_word(t)).collect();
    let total_chars: usize = norm.iter().map(|w| w.len().max(1)).sum::<usize>().max(1);
    let mut char_pos = 0usize;
    let mut windows = Vec::new();
    let mut i = 0;
    while i < norm.len() {
        if let Some(len) = match_filtered_at(&norm, i) {
            let span_chars: usize = norm[i..i + len].iter().map(|w| w.len().max(1)).sum();
            let start_frac = (char_pos as f64 / total_chars as f64).clamp(0.0, 1.0);
            let end_frac = ((char_pos + span_chars) as f64 / total_chars as f64).clamp(start_frac, 1.0);
            let s_ms = ((start_frac * duration_ms as f64) as u64).saturating_sub(120);
            let e_ms = ((end_frac * duration_ms as f64) as u64 + 180).min(duration_ms);
            windows.push((now + Duration::from_millis(s_ms), now + Duration::from_millis(e_ms)));
            char_pos += span_chars;
            i += len;
        } else {
            char_pos += norm[i].len().max(1);
            i += 1;
        }
    }
    if !windows.is_empty() {
        if let Ok(mut g) = SUBTITLE_WINDOWS.lock() {
            g.retain(|&(_, e)| e > now);
            g.extend(windows);
        }
    }
}

/// True when a subtitled dialogue line is currently active (so audio runs with zero lookahead delay).
pub fn subtitle_active() -> bool {
    let now = Instant::now();
    SUBTITLE_ACTIVE_UNTIL
        .lock()
        .ok()
        .and_then(|g| *g)
        .is_some_and(|until| until > now)
}

/// Gain `[0.0, 1.0]` from zero-delay subtitle mute windows (1.0 = unmuted, 0.0 = muted).
pub fn subtitle_mute_gain() -> f32 {
    let now = Instant::now();
    let Ok(mut g) = SUBTITLE_WINDOWS.lock() else {
        return 1.0;
    };
    g.retain(|&(_, e)| e > now);
    for &(s, e) in g.iter() {
        if now >= s && now <= e {
            return 0.0;
        }
    }
    1.0
}

// ---------------------------------------------------------------------------
// Dynamic Vosk FFI (`libvosk.dll` loaded at runtime via `LoadLibraryW`)
// ---------------------------------------------------------------------------

type VoskSetLogLevelFn = unsafe extern "C" fn(c_int);
type VoskModelNewFn = unsafe extern "C" fn(*const c_char) -> *mut c_void;
type VoskRecognizerNewFn = unsafe extern "C" fn(*mut c_void, c_float) -> *mut c_void;
type VoskRecognizerSetWordsFn = unsafe extern "C" fn(*mut c_void, c_int);
type VoskRecognizerSetPartialWordsFn = unsafe extern "C" fn(*mut c_void, c_int);
type VoskRecognizerAcceptWaveformSFn = unsafe extern "C" fn(*mut c_void, *const c_short, c_int) -> c_int;
type VoskRecognizerPartialResultFn = unsafe extern "C" fn(*mut c_void) -> *const c_char;
type VoskRecognizerResultFn = unsafe extern "C" fn(*mut c_void) -> *const c_char;
type VoskRecognizerFreeFn = unsafe extern "C" fn(*mut c_void);

struct VoskRuntime {
    model: usize,
    rec_new: VoskRecognizerNewFn,
    rec_set_words: Option<VoskRecognizerSetWordsFn>,
    rec_set_partial_words: Option<VoskRecognizerSetPartialWordsFn>,
    rec_accept_s: VoskRecognizerAcceptWaveformSFn,
    rec_partial: VoskRecognizerPartialResultFn,
    rec_result: VoskRecognizerResultFn,
    rec_free: VoskRecognizerFreeFn,
}

// SAFETY: VoskModel is immutable & thread-safe for concurrent recognizer creation; function pointers are static.
unsafe impl Send for VoskRuntime {}
unsafe impl Sync for VoskRuntime {}

static VOSK: OnceLock<Option<VoskRuntime>> = OnceLock::new();

fn filter_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let local = dir.join("filter");
            if local.join("libvosk.dll").exists() {
                return local;
            }
        }
    }
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("larp")
        .join("filter")
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn vosk() -> Option<&'static VoskRuntime> {
    VOSK.get_or_init(|| {
        use windows_sys::Win32::System::LibraryLoader::{
            AddDllDirectory, GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LoadLibraryExW,
        };
        let dir = filter_dir();
        let dll_path = dir.join("libvosk.dll");
        let model_dir = dir.join("model");
        if !dll_path.exists() || !model_dir.exists() {
            if !INIT_LOGGED.swap(true, Ordering::Relaxed) {
                larp_gpu::vr::log_msg(&format!(
                    "vr: content filter Vosk runtime/model not found in {} (subtitle filter still active)",
                    dir.display()
                ));
            }
            return None;
        }
        let dir_w = wide(&dir.to_string_lossy());
        let dll_w = wide(&dll_path.to_string_lossy());
        let module = unsafe {
            let _ = AddDllDirectory(dir_w.as_ptr());
            LoadLibraryExW(
                dll_w.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            )
        };
        if module.is_null() {
            if !INIT_LOGGED.swap(true, Ordering::Relaxed) {
                larp_gpu::vr::log_msg(&format!(
                    "vr: content filter failed to load {}",
                    dll_path.display()
                ));
            }
            return None;
        }
        macro_rules! sym {
            ($name:literal, $ty:ty) => {{
                let ptr = unsafe { GetProcAddress(module, concat!($name, "\0").as_ptr()) };
                ptr.map(|p| unsafe { std::mem::transmute::<_, $ty>(p) })
            }};
        }
        if let Some(set_log) = sym!("vosk_set_log_level", VoskSetLogLevelFn) {
            unsafe { set_log(-1) };
        }
        let model_new = sym!("vosk_model_new", VoskModelNewFn)?;
        let rec_new = sym!("vosk_recognizer_new", VoskRecognizerNewFn)?;
        let rec_set_words = sym!("vosk_recognizer_set_words", VoskRecognizerSetWordsFn);
        let rec_set_partial_words = sym!("vosk_recognizer_set_partial_words", VoskRecognizerSetPartialWordsFn);
        let rec_accept_s = sym!("vosk_recognizer_accept_waveform_s", VoskRecognizerAcceptWaveformSFn)?;
        let rec_partial = sym!("vosk_recognizer_partial_result", VoskRecognizerPartialResultFn)?;
        let rec_result = sym!("vosk_recognizer_result", VoskRecognizerResultFn)?;
        let rec_free = sym!("vosk_recognizer_free", VoskRecognizerFreeFn)?;

        let model_c = CString::new(model_dir.to_string_lossy().as_bytes()).ok()?;
        let model = unsafe { model_new(model_c.as_ptr()) };
        if model.is_null() {
            if !INIT_LOGGED.swap(true, Ordering::Relaxed) {
                larp_gpu::vr::log_msg(&format!(
                    "vr: content filter failed to load Vosk model from {}",
                    model_dir.display()
                ));
            }
            return None;
        }
        if !INIT_LOGGED.swap(true, Ordering::Relaxed) {
            larp_gpu::vr::log_msg(&format!(
                "vr: content filter ready (Vosk speech model loaded from {})",
                model_dir.display()
            ));
        }
        Some(VoskRuntime {
            model: model as usize,
            rec_new,
            rec_set_words,
            rec_set_partial_words,
            rec_accept_s,
            rec_partial,
            rec_result,
            rec_free,
        })
    })
    .as_ref()
}

/// Minimal parser for Vosk's `"result"` / `"partial_result"` JSON word arrays:
/// extracts `(start_sec, end_sec, normalized_word)` regardless of JSON key order.
fn parse_vosk_words(json: &str) -> Vec<(f64, f64, String)> {
    let mut out = Vec::new();
    let mut rest = json;
    while let Some(open) = rest.find('{') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find('}') else { break };
        let obj = &rest[..close];
        if obj.contains("\"word\"") && obj.contains("\"start\"") && obj.contains("\"end\"") {
            let start = obj.find("\"start\"").and_then(|p| parse_json_number(&obj[p + 7..]));
            let end = obj.find("\"end\"").and_then(|p| parse_json_number(&obj[p + 5..]));
            let word = obj.find("\"word\"").and_then(|p| parse_json_string(&obj[p + 6..]));
            if let (Some(s), Some(e), Some(w)) = (start, end, word) {
                out.push((s, e, normalize_word(&w)));
            }
            rest = &rest[close + 1..];
        }
    }
    out
}

fn parse_json_number(s: &str) -> Option<f64> {
    let s = s.trim_start().strip_prefix(':')?.trim_start();
    let end = s
        .find(|c: char| !c.is_ascii_digit() && c != '.' && c != '-' && c != '+' && c != 'e' && c != 'E')
        .unwrap_or(s.len());
    s[..end].parse::<f64>().ok()
}

fn parse_json_string(s: &str) -> Option<String> {
    let s = s.trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let end = s.find('"')?;
    Some(s[..end].to_owned())
}

// ---------------------------------------------------------------------------
// Dedicated low-priority background CPU worker thread for Vosk speech decoding
// ---------------------------------------------------------------------------

/// Shared mute spans populated asynchronously by the background Vosk worker and
/// polled lock-free (fast path) by the audio thread.
struct SharedMutes {
    has_pending: AtomicBool,
    spans: Mutex<Vec<(u64, u64)>>,
}

impl SharedMutes {
    fn new() -> Self {
        Self {
            has_pending: AtomicBool::new(false),
            spans: Mutex::new(Vec::new()),
        }
    }

    fn push_span(&self, s_frame: u64, e_frame: u64) {
        if let Ok(mut g) = self.spans.lock() {
            g.push((s_frame, e_frame));
            self.has_pending.store(true, Ordering::Release);
        }
    }

    fn drain_into(&self, dst: &mut Vec<(u64, u64)>) {
        if !self.has_pending.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut g) = self.spans.try_lock() {
            dst.append(&mut *g);
            self.has_pending.store(false, Ordering::Release);
        }
    }

    fn clear(&self) {
        if let Ok(mut g) = self.spans.try_lock() {
            g.clear();
            self.has_pending.store(false, Ordering::Release);
        }
    }
}

enum WorkerMsg {
    Chunk {
        stream_id: u64,
        rate: u32,
        samples: Vec<i16>,
        mutes: Arc<SharedMutes>,
    },
    Close {
        stream_id: u64,
    },
}

struct ActiveRec {
    rec: usize,
    last_scanned_end: f64,
    last_active: Instant,
}

static WORKER_TX: OnceLock<SyncSender<WorkerMsg>> = OnceLock::new();

fn pin_worker_to_unused_cores() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadAffinityMask, SetThreadPriority,
            THREAD_PRIORITY_BELOW_NORMAL,
        };
        let th = GetCurrentThread();
        SetThreadPriority(th, THREAD_PRIORITY_BELOW_NORMAL);
        let n_cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(usize::BITS as usize);
        // Pin to the upper/last 2-4 logical CPUs on >= 6-core CPUs so Vosk stays completely
        // off the title's main simulation, render, and OpenXR threads.
        if n_cpus >= 6 {
            let reserved = if n_cpus >= 12 { 4 } else { 2 };
            let start = n_cpus - reserved;
            let mut mask: usize = 0;
            for cpu in start..n_cpus {
                mask |= 1usize << cpu;
            }
            if mask != 0 {
                let prev = SetThreadAffinityMask(th, mask);
                if prev != 0 {
                    larp_gpu::vr::log_msg(&format!(
                        "vr: content filter worker pinned to CPUs {start}..{n_cpus} (below-normal priority)"
                    ));
                }
            }
        }
    }
}

fn free_rec(rt: &VoskRuntime, rec: usize) {
    if rec != 0 {
        unsafe { (rt.rec_free)(rec as *mut c_void) };
    }
}

fn worker_main(rx: mpsc::Receiver<WorkerMsg>) {
    pin_worker_to_unused_cores();
    let mut active: HashMap<u64, ActiveRec> = HashMap::new();
    let mut last_sweep = Instant::now();

    loop {
        let msg = match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(m) => Some(m),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        if !enabled() {
            if !active.is_empty() {
                if let Some(rt) = vosk() {
                    for (_, r) in active.drain() {
                        free_rec(rt, r.rec);
                    }
                } else {
                    active.clear();
                }
            }
            continue;
        }

        let Some(rt) = vosk() else {
            continue;
        };

        let now = Instant::now();
        if now.duration_since(last_sweep) >= Duration::from_secs(1) {
            last_sweep = now;
            active.retain(|_, r| {
                let keep = now.duration_since(r.last_active) < Duration::from_secs(IDLE_RETIRE_SECS);
                if !keep {
                    free_rec(rt, r.rec);
                }
                keep
            });
        }

        let Some(msg) = msg else { continue };
        match msg {
            WorkerMsg::Close { stream_id } => {
                if let Some(r) = active.remove(&stream_id) {
                    free_rec(rt, r.rec);
                }
            }
            WorkerMsg::Chunk {
                stream_id,
                rate,
                samples,
                mutes,
            } => {
                let entry = if let Some(r) = active.get_mut(&stream_id) {
                    r
                } else {
                    // Evict oldest idle recognizer if at cap.
                    if active.len() >= MAX_CONCURRENT_RECOGNIZERS {
                        if let Some((&oldest_id, oldest_rec)) =
                            active.iter().min_by_key(|(_, r)| r.last_active)
                        {
                            if now.duration_since(oldest_rec.last_active) >= Duration::from_millis(800) {
                                if let Some(evicted) = active.remove(&oldest_id) {
                                    free_rec(rt, evicted.rec);
                                }
                            } else {
                                continue;
                            }
                        } else {
                            continue;
                        }
                    }
                    let r = unsafe { (rt.rec_new)(rt.model as *mut c_void, 16_000.0) };
                    if r.is_null() {
                        continue;
                    }
                    if let Some(f) = rt.rec_set_words {
                        unsafe { f(r, 1) };
                    }
                    if let Some(f) = rt.rec_set_partial_words {
                        unsafe { f(r, 1) };
                    }
                    active.insert(
                        stream_id,
                        ActiveRec {
                            rec: r as usize,
                            last_scanned_end: -1.0,
                            last_active: now,
                        },
                    );
                    active.get_mut(&stream_id).unwrap()
                };

                entry.last_active = now;
                let is_final = unsafe {
                    (rt.rec_accept_s)(
                        entry.rec as *mut c_void,
                        samples.as_ptr(),
                        samples.len() as c_int,
                    )
                };
                let json_ptr = if is_final != 0 {
                    unsafe { (rt.rec_result)(entry.rec as *mut c_void) }
                } else {
                    unsafe { (rt.rec_partial)(entry.rec as *mut c_void) }
                };
                if json_ptr.is_null() {
                    continue;
                }
                let Ok(json) = unsafe { CStr::from_ptr(json_ptr) }.to_str() else {
                    continue;
                };
                let words = parse_vosk_words(json);
                if words.is_empty() {
                    continue;
                }
                let norm: Vec<String> = words.iter().map(|(_, _, w)| w.clone()).collect();
                let mut i = 0;
                while i < words.len() {
                    if let Some(len) = match_filtered_at(&norm, i) {
                        let start_s = (words[i].0 - PAD_BEFORE_S).max(0.0);
                        let end_s = words[i + len - 1].1 + PAD_AFTER_S;
                        if end_s > entry.last_scanned_end {
                            let s_frame = (start_s * rate as f64) as u64;
                            let e_frame = (end_s * rate as f64) as u64;
                            mutes.push_span(s_frame, e_frame);
                            entry.last_scanned_end = end_s;
                            MUTED_WORDS_COUNT.fetch_add(1, Ordering::Relaxed);
                        }
                        i += len;
                    } else {
                        i += 1;
                    }
                }
            }
        }
    }
}

fn worker_tx() -> &'static SyncSender<WorkerMsg> {
    WORKER_TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<WorkerMsg>(64);
        let _ = std::thread::Builder::new()
            .name("larp-profanity".into())
            .spawn(move || worker_main(rx));
        tx
    })
}

// ---------------------------------------------------------------------------
// Per-stream lookahead speech profanity filter (for XMA & Opus voice streams)
// ---------------------------------------------------------------------------

/// Attached to an individual decoded voice stream (XMA or Opus).
/// Buffers ~700 ms of PCM, streams 16 kHz mono chunks non-blockingly to the dedicated
/// low-priority background Vosk worker thread, and applies smooth 15 ms fade-mutes
/// over detected profanity words before samples leave the ring.
pub struct StreamFilter {
    stream_id: u64,
    rate: u32,
    channels: usize,
    delay_frames: usize,
    /// Interleaved lookahead ring (`delay_frames * channels`).
    ring: VecDeque<f32>,
    /// Total frames popped out of this stream since start.
    out_frames: u64,
    /// Downsampler fractional phase toward 16 kHz.
    ds_phase: f64,
    /// Pending 16 kHz mono `i16` samples batched for the background worker.
    vosk_buf: Vec<i16>,
    /// Whether this stream has sent audio to the background worker yet.
    sent_to_worker: bool,
    /// Shared mute queue written by the background worker, drained lock-free on the audio thread.
    shared_mutes: Arc<SharedMutes>,
    /// Local mute spans `[start_frame, end_frame]` in stream frame coordinates.
    mute_spans: Vec<(u64, u64)>,
    /// Smooth output gain state `[0.0, 1.0]` for click-free fade-mute.
    gain: f32,
    /// Reusable conversion scratch buffer for `process_i16_in_place`.
    i16_scratch: Vec<f32>,
}

impl StreamFilter {
    pub fn new(rate: u32, channels: usize) -> Self {
        let rate = rate.clamp(8_000, 96_000);
        let channels = channels.clamp(1, 2);
        let delay_frames = (rate as usize * LOOKAHEAD_MS as usize) / 1000;
        Self {
            stream_id: NEXT_STREAM_ID.fetch_add(1, Ordering::Relaxed),
            rate,
            channels,
            delay_frames,
            ring: VecDeque::with_capacity((delay_frames + 2048) * channels),
            out_frames: 0,
            ds_phase: 0.0,
            vosk_buf: Vec::with_capacity(1600),
            sent_to_worker: false,
            shared_mutes: Arc::new(SharedMutes::new()),
            mute_spans: Vec::new(),
            gain: 1.0,
            i16_scratch: Vec::new(),
        }
    }

    fn close_on_worker(&mut self) {
        if self.sent_to_worker {
            if let Some(tx) = WORKER_TX.get() {
                let _ = tx.try_send(WorkerMsg::Close {
                    stream_id: self.stream_id,
                });
            }
            self.sent_to_worker = false;
        }
    }

    pub fn reset(&mut self) {
        self.ring.clear();
        self.out_frames = 0;
        self.ds_phase = 0.0;
        self.vosk_buf.clear();
        self.mute_spans.clear();
        self.shared_mutes.clear();
        self.gain = 1.0;
        self.close_on_worker();
    }

    fn feed_worker_nonblocking(&mut self, interleaved_f32: &[f32]) {
        let frames = interleaved_f32.len() / self.channels;
        if frames == 0 {
            return;
        }
        let step = self.rate as f64 / 16_000.0;
        let mut idx = self.ds_phase;
        while (idx as usize) < frames {
            let f = idx as usize;
            let mono = if self.channels == 1 {
                interleaved_f32[f]
            } else {
                0.5 * (interleaved_f32[f * 2] + interleaved_f32[f * 2 + 1])
            };
            let s16 = (mono.clamp(-1.0, 1.0) * 32767.0) as i16;
            self.vosk_buf.push(s16);
            idx += step;
        }
        self.ds_phase = idx - frames as f64;

        // Send in ~100 ms chunks (1600 samples at 16 kHz) non-blockingly to the background CPU thread.
        if self.vosk_buf.len() < 1600 {
            return;
        }
        // Quick RMS speech-energy gate: don't spin up a recognizer for silent/quiet streams.
        if !self.sent_to_worker {
            let mut sum_sq = 0.0f64;
            for &s in &self.vosk_buf {
                let v = s as f64;
                sum_sq += v * v;
            }
            if (sum_sq / self.vosk_buf.len() as f64) < SPEECH_RMS_THRESHOLD_SQ {
                self.vosk_buf.clear();
                return;
            }
        }
        let samples = std::mem::replace(&mut self.vosk_buf, Vec::with_capacity(1600));
        let tx = worker_tx();
        if tx
            .try_send(WorkerMsg::Chunk {
                stream_id: self.stream_id,
                rate: self.rate,
                samples,
                mutes: Arc::clone(&self.shared_mutes),
            })
            .is_ok()
        {
            self.sent_to_worker = true;
        }
    }

    fn frame_muted(&self, frame_idx: u64) -> bool {
        self.mute_spans.iter().any(|&(s, e)| frame_idx >= s && frame_idx <= e)
    }

    /// Processes an interleaved `f32` PCM chunk in place:
    /// - When disabled: no-op (zero latency, zero overhead).
    /// - When subtitled dialogue is active: applies zero-delay subtitle mute envelope.
    /// - Otherwise: streams chunks non-blockingly to the background CPU worker and smoothly
    ///   fade-mutes detected words in the 700 ms lookahead ring.
    pub fn process_f32_in_place(&mut self, buf: &mut [f32]) {
        if !enabled() {
            if !self.ring.is_empty() || self.sent_to_worker {
                self.reset();
            }
            return;
        }
        let frames = buf.len() / self.channels;
        if frames == 0 {
            return;
        }
        let fade_step = 1.0 / ((self.rate as f32 * FADE_MS * 0.001).max(1.0));

        // Zero-delay path when a subtitled line is active:
        if subtitle_active() {
            let target = subtitle_mute_gain();
            for f in 0..frames {
                if self.gain > target {
                    self.gain = (self.gain - fade_step).max(target);
                } else if self.gain < target {
                    self.gain = (self.gain + fade_step).min(target);
                }
                for c in 0..self.channels {
                    buf[f * self.channels + c] *= self.gain;
                }
            }
            return;
        }

        // Background-worker Vosk lookahead path (100% non-blocking on the audio thread):
        self.feed_worker_nonblocking(buf);
        self.shared_mutes.drain_into(&mut self.mute_spans);
        self.ring.extend(buf.iter().copied());

        let target_ring_samples = self.delay_frames * self.channels;
        for f in 0..frames {
            if self.ring.len() > target_ring_samples {
                let muted = self.frame_muted(self.out_frames);
                let target = if muted { 0.0 } else { 1.0 };
                if self.gain > target {
                    self.gain = (self.gain - fade_step).max(target);
                } else if self.gain < target {
                    self.gain = (self.gain + fade_step).min(target);
                }
                for c in 0..self.channels {
                    let s = self.ring.pop_front().unwrap_or(0.0);
                    buf[f * self.channels + c] = s * self.gain;
                }
                self.out_frames += 1;
            } else {
                // Filling initial lookahead window: output silence cleanly.
                for c in 0..self.channels {
                    buf[f * self.channels + c] = 0.0;
                }
            }
        }
        let out_now = self.out_frames;
        self.mute_spans.retain(|&(_, e)| e + 4096 > out_now);
    }

    /// Processes an interleaved `i16` PCM chunk in place (for XMA2 voices in `audio.rs`).
    pub fn process_i16_in_place(&mut self, buf: &mut [i16]) {
        if !enabled() {
            if !self.ring.is_empty() || self.sent_to_worker {
                self.reset();
            }
            return;
        }
        self.i16_scratch.clear();
        self.i16_scratch
            .extend(buf.iter().map(|&s| s as f32 * (1.0 / 32768.0)));
        let mut tmp = std::mem::take(&mut self.i16_scratch);
        self.process_f32_in_place(&mut tmp);
        for (dst, &src) in buf.iter_mut().zip(&tmp) {
            *dst = (src.clamp(-1.0, 1.0) * 32767.0) as i16;
        }
        self.i16_scratch = tmp;
    }
}

impl Drop for StreamFilter {
    fn drop(&mut self) {
        self.close_on_worker();
    }
}

/// Optional status string for F10 menu / diagnostics.
pub fn runtime_available() -> bool {
    let dir = filter_dir();
    dir.join("libvosk.dll").exists() && dir.join("model").exists()
}

/// Persisted setting mirror for `larp-gpu::vr` (`vr_settings.ini`).
static LAST_SYNCED: AtomicU32 = AtomicU32::new(u32::MAX);
pub fn sync_from_vr_flag(on: bool) {
    let v = u32::from(on);
    if LAST_SYNCED.swap(v, Ordering::Relaxed) != v {
        set_enabled(on);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn censors_f_word_shit_and_lords_name_in_vain() {
        assert_eq!(censor_text("What the fuck is this shit?"), "**** **** **** is this ****");
        assert_eq!(censor_text("Oh my God, Jesus Christ!"), "**** **** **** **** ****");
        assert_eq!(censor_text("Goddamn bullshit"), "**** ****");
        assert_eq!(censor_text("Nice weather in the city"), "Nice weather in the city");
    }

    #[test]
    fn parses_vosk_word_timestamps() {
        let sample = r#"{"result":[{"conf":1.0,"end":1.45,"start":1.10,"word":"fucking"},{"conf":1.0,"end":1.80,"start":1.50,"word":"car"}]}"#;
        let words = parse_vosk_words(sample);
        assert_eq!(words.len(), 2);
        assert_eq!(words[0].2, "fucking");
        assert!((words[0].0 - 1.10).abs() < 1e-6);
        assert!((words[0].1 - 1.45).abs() < 1e-6);
        assert!(is_filtered_word(&words[0].2));
        assert!(!is_filtered_word(&words[1].2));
    }

    #[test]
    fn benchmark_filter_overhead() {
        // Measure real audio-thread overhead across 4 simultaneous 48 kHz stereo streams
        // (5 seconds of audio each = 20 seconds total PCM) with the background Vosk worker active.
        set_enabled(true);
        // Pre-warm Vosk model load so we measure steady-state gameplay cost.
        let loaded = vosk().is_some();
        let mut streams: Vec<StreamFilter> = (0..4).map(|_| StreamFilter::new(48_000, 2)).collect();
        // 10 ms chunk = 480 stereo frames = 960 f32 samples, synthetic speech-level tone.
        let mut chunk = vec![0.0f32; 480 * 2];
        for i in 0..480 {
            let s = ((i as f32) * 0.08).sin() * 0.25;
            chunk[i * 2] = s;
            chunk[i * 2 + 1] = s;
        }
        let chunks_per_stream = 500; // 5.0 seconds per stream
        let t0 = Instant::now();
        for _ in 0..chunks_per_stream {
            for st in &mut streams {
                let mut buf = chunk.clone();
                st.process_f32_in_place(&mut buf);
            }
        }
        let audio_thread_elapsed = t0.elapsed();
        let total_chunks = (chunks_per_stream * streams.len()) as f64;
        let us_per_10ms_chunk = (audio_thread_elapsed.as_secs_f64() * 1e6) / total_chunks;
        let audio_cpu_pct = (audio_thread_elapsed.as_secs_f64() / 5.0) * 100.0;
        eprintln!(
            "BENCH profanity (vosk_loaded={loaded}, 4x 48kHz stereo x 5s): audio_thread_total={:.2} ms, per_10ms_chunk={:.2} us, audio_thread_cpu={:.2}%",
            audio_thread_elapsed.as_secs_f64() * 1000.0,
            us_per_10ms_chunk,
            audio_cpu_pct
        );
        // Audio thread must spend < 5% of a single core even with 4 concurrent streams!
        assert!(audio_cpu_pct < 5.0, "audio thread overhead too high: {audio_cpu_pct:.2}%");
        set_enabled(false);
    }
}
