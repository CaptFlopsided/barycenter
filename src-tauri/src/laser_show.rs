#![cfg_attr(not(windows), allow(dead_code))] // The CPU renderer runs on Windows; Linux/macOS draw the same show on a canvas overlay.
//! Task-complete "laser show" notification for the minimized desktop pet.
//!
//! When an agent turn / durable run finishes successfully, a scheduled job
//! completes, or a coding harness reports done, and the main window is
//! minimized or hidden (the pet is showing), the pet strikes a victory pose,
//! shows a boxed "TASK COMPLETE" caption and (in Full screen mode) fires
//! cyan/red laser beams across every monitor from a temporary click-through
//! layered overlay. Everything is drawn on the CPU (tiny-skia into a
//! premultiplied ARGB DIB + UpdateLayeredWindow); no GPU, no WebView.
//!
//! The caption is always the fixed generic text, so hidden and off-the-record
//! chats never leak content. The mode lives in ui_prefs.json (never config.json
//! or voice.json).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

pub const CAPTION: &str = "TASK COMPLETE";
pub const PREF_KEY: &str = "laser_show";
pub const DEBOUNCE: Duration = Duration::from_secs(10);
pub const SHOW_SECS: f64 = 3.5;
pub const FPS: f64 = 40.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaserMode {
    Off,
    PetOnly,
    FullScreen,
}

impl LaserMode {
    pub fn as_str(self) -> &'static str {
        match self {
            LaserMode::Off => "off",
            LaserMode::PetOnly => "pet",
            LaserMode::FullScreen => "full",
        }
    }

    pub fn parse(s: &str) -> Option<LaserMode> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Some(LaserMode::Off),
            "pet" | "pet_only" | "pet-only" => Some(LaserMode::PetOnly),
            "full" | "fullscreen" | "full_screen" | "full-screen" => Some(LaserMode::FullScreen),
            _ => None,
        }
    }
}

pub fn mode_from_pref(v: Option<&serde_json::Value>) -> LaserMode {
    v.and_then(|v| v.as_str())
        .and_then(LaserMode::parse)
        .unwrap_or(LaserMode::FullScreen)
}

fn prefs_path(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join("ui_prefs.json")
}

fn read_prefs(dir: &std::path::Path) -> serde_json::Map<String, serde_json::Value> {
    std::fs::read(prefs_path(dir))
        .ok()
        .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

pub fn load_mode(dir: &std::path::Path) -> LaserMode {
    let prefs = read_prefs(dir);
    mode_from_pref(prefs.get(PREF_KEY))
}

pub fn save_mode(dir: &std::path::Path, mode: LaserMode) -> Result<(), String> {
    let mut prefs = read_prefs(dir);
    prefs.insert(PREF_KEY.to_string(), serde_json::Value::String(mode.as_str().to_string()));
    let _ = std::fs::create_dir_all(dir);
    let raw = serde_json::to_vec_pretty(&serde_json::Value::Object(prefs)).map_err(|e| e.to_string())?;
    let tmp = dir.join("ui_prefs.json.laser.tmp");
    std::fs::write(&tmp, raw).map_err(|e| format!("Could not save laser show setting: {}", e))?;
    std::fs::rename(&tmp, prefs_path(dir)).map_err(|e| format!("Could not save laser show setting: {}", e))
}

// ---------------------------------------------------------------- trigger logic

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completion {
    /// Agent turn or durable run finished successfully.
    AgentSuccess,
    /// Scheduled job finished with status ok.
    JobSuccess,
    /// Harness bridge notify with kind=done (or a harness idle/settled event).
    HarnessDone,
    /// Anything that ended in an error.
    Error,
    /// Cancelled / interrupted by the user.
    Cancelled,
    /// Paused with saved progress (waiting for "continue") or stopped early.
    Incomplete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShowKind {
    /// Full-screen beams + pet pose + caption.
    FullScreen,
    /// Pet victory pose + caption only.
    PetOnly,
}

/// Classify a finished chat turn from its outcome flags.
pub fn classify_turn(ok: bool, cancelled: bool, saved_progress: bool, text_empty: bool) -> Completion {
    if !ok {
        return Completion::Error;
    }
    if cancelled {
        return Completion::Cancelled;
    }
    if saved_progress || text_empty {
        return Completion::Incomplete;
    }
    Completion::AgentSuccess
}

/// Decide what to show. Pure so it can be unit tested.
pub fn decide(
    completion: Completion,
    mode: LaserMode,
    main_away: bool,
    pet_showing: bool,
    since_last: Option<Duration>,
) -> Option<ShowKind> {
    let success = matches!(
        completion,
        Completion::AgentSuccess | Completion::JobSuccess | Completion::HarnessDone
    );
    if !success || !main_away || !pet_showing {
        return None;
    }
    if let Some(d) = since_last {
        if d < DEBOUNCE {
            return None;
        }
    }
    match mode {
        LaserMode::FullScreen => Some(ShowKind::FullScreen),
        LaserMode::PetOnly => Some(ShowKind::PetOnly),
        LaserMode::Off => None,
    }
}

/// Caption for the completion notification. Always generic: no chat content is
/// ever shown, and hidden / off-the-record chats get exactly the same text.
pub fn completion_caption(_private_chat: bool) -> &'static str {
    CAPTION
}

static LAST_SHOWN: Mutex<Option<Instant>> = Mutex::new(None);
static APP: OnceLock<AppHandle> = OnceLock::new();

pub fn init(app: AppHandle) {
    let _ = APP.set(app);
}

/// Trigger from code that has no AppHandle (harness bridge backend).
pub fn on_completion_global(completion: Completion, source: &str) {
    if let Some(app) = APP.get() {
        on_completion(app, completion, source);
    }
}

fn main_window_away(app: &AppHandle) -> bool {
    match app.get_webview_window("main") {
        Some(w) => w.is_minimized().unwrap_or(false) || !w.is_visible().unwrap_or(true),
        None => false,
    }
}

/// Called when something finishes. Safe to call from any thread.
pub fn on_completion(app: &AppHandle, completion: Completion, source: &str) {
    let state = app.state::<crate::AppState>();
    let pet_showing = state.pet.visible.load(Ordering::SeqCst);
    let away = main_window_away(app);
    let mode = load_mode(&crate::data_dir());
    let now = Instant::now();
    let mut last = LAST_SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    let since = last.map(|t| now.duration_since(t));
    let decision = decide(completion, mode, away, pet_showing, since);
    let Some(kind) = decision else { return };
    *last = Some(now);
    drop(last);
    let private = crate::privacy::is_private_active();
    crate::log_ui_diag(&format!(
        "LASER_SHOW source={} kind={:?} mode={}",
        source,
        kind,
        mode.as_str()
    ));
    play(app, kind, completion_caption(private));
}

/// Manual preview ("Test laser show"): ignores minimized state and debounce.
pub fn test_show(app: &AppHandle) -> &'static str {
    let mode = load_mode(&crate::data_dir());
    let state = app.state::<crate::AppState>();
    let pet_showing = state.pet.visible.load(Ordering::SeqCst);
    let mut kind = match mode {
        LaserMode::PetOnly => ShowKind::PetOnly,
        _ => ShowKind::FullScreen,
    };
    if kind == ShowKind::PetOnly && !pet_showing {
        kind = ShowKind::FullScreen;
    }
    crate::log_ui_diag(&format!("LASER_SHOW source=test kind={:?} mode={}", kind, mode.as_str()));
    play(app, kind, CAPTION);
    match kind {
        ShowKind::FullScreen => "full",
        ShowKind::PetOnly => "pet",
    }
}

fn play(app: &AppHandle, kind: ShowKind, caption: &str) {
    let state = app.state::<crate::AppState>();
    let pet_showing = state.pet.visible.load(Ordering::SeqCst);
    let origin = if pet_showing {
        crate::pet::celebrate_completion(app, &state.pet, caption, SHOW_SECS)
    } else {
        None
    };
    let muted = state.pet.muted.load(Ordering::SeqCst);
    if !muted && !crate::voice::is_speaking() {
        std::thread::spawn(|| {
            let _ = crate::voice::play_wav_with_output(make_pew_wav(), None, None);
        });
    }
    if kind == ShowKind::FullScreen {
        #[cfg(windows)]
        {
            overlay::start(origin);
        }
        #[cfg(not(windows))]
        {
            // Linux / macOS: transparent click-through Tauri overlay drawn on a
            // 2D canvas (CPU raster in the webview). If the overlay cannot be
            // created, the pet celebration above is the whole notification.
            if !webview_overlay::start(app, origin) {
                crate::log_ui_diag("LASER_SHOW overlay_unavailable fallback=pet_only");
            }
        }
    }
}

/// Short descending "pew" (two quick chirps), 22.05 kHz mono PCM16.
pub fn make_pew_wav() -> Vec<u8> {
    let sr = 22_050u32;
    let mut samples: Vec<i16> = Vec::new();
    for chirp in 0..2 {
        let secs = 0.16f32;
        let n = (sr as f32 * secs) as usize;
        let mut phase = 0.0f32;
        for i in 0..n {
            let p = i as f32 / n as f32;
            let freq = 1800.0 * (1.0 - p).powf(2.0) + 320.0 + chirp as f32 * 120.0;
            phase += freq / sr as f32 * std::f32::consts::TAU;
            let env = (1.0 - p).powf(1.6) * (p * 40.0).min(1.0);
            samples.push((phase.sin() * env * 0.35 * 32767.0) as i16);
        }
        let gap = (sr as f32 * 0.05) as usize;
        samples.extend(std::iter::repeat_n(0i16, gap));
    }
    crate::voice::build_wav_pcm16(sr, 1, &samples)
}

// ---------------------------------------------------------------- geometry

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Beam {
    pub x: f64,
    pub y: f64,
    pub vx: f64,
    pub vy: f64,
    pub red: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Bounds {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

/// Advance a beam by dt, reflecting off the bounds. Returns the hit points.
pub fn advance_beam(b: &mut Beam, dt: f64, bounds: Bounds) -> Vec<(f64, f64)> {
    let mut hits = Vec::new();
    let mut remaining = dt;
    for _ in 0..4 {
        if remaining <= 1e-9 {
            break;
        }
        let nx = b.x + b.vx * remaining;
        let ny = b.y + b.vy * remaining;
        let mut t_hit = 1.0f64;
        let mut hit_x = false;
        let mut hit_y = false;
        if nx < bounds.left && b.vx < 0.0 {
            t_hit = ((bounds.left - b.x) / (b.vx * remaining)).clamp(0.0, 1.0);
            hit_x = true;
        } else if nx > bounds.right && b.vx > 0.0 {
            t_hit = ((bounds.right - b.x) / (b.vx * remaining)).clamp(0.0, 1.0);
            hit_x = true;
        }
        if ny < bounds.top && b.vy < 0.0 {
            let t = ((bounds.top - b.y) / (b.vy * remaining)).clamp(0.0, 1.0);
            if t <= t_hit {
                t_hit = t;
                hit_y = true;
                hit_x = false;
            }
        } else if ny > bounds.bottom && b.vy > 0.0 {
            let t = ((bounds.bottom - b.y) / (b.vy * remaining)).clamp(0.0, 1.0);
            if t <= t_hit {
                t_hit = t;
                hit_y = true;
                hit_x = false;
            }
        }
        if !hit_x && !hit_y {
            b.x = nx;
            b.y = ny;
            break;
        }
        b.x += b.vx * remaining * t_hit;
        b.y += b.vy * remaining * t_hit;
        if hit_x {
            b.vx = -b.vx;
        }
        if hit_y {
            b.vy = -b.vy;
        }
        b.x = b.x.clamp(bounds.left, bounds.right);
        b.y = b.y.clamp(bounds.top, bounds.bottom);
        hits.push((b.x, b.y));
        remaining *= 1.0 - t_hit;
    }
    b.x = b.x.clamp(bounds.left, bounds.right);
    b.y = b.y.clamp(bounds.top, bounds.bottom);
    hits
}

#[derive(Debug, Clone, Copy)]
pub struct Spark {
    pub x: f64,
    pub y: f64,
    pub born: f64,
    pub red: bool,
}

pub struct LaserSim {
    pub beams: Vec<Beam>,
    /// Recent positions per beam (oldest first) for fading trails.
    pub trails: Vec<Vec<(f64, f64)>>,
    pub sparks: Vec<Spark>,
    pub bounds: Bounds,
    pub origin: (f64, f64),
    pub t: f64,
}

pub const TRAIL_LEN: usize = 26;

impl LaserSim {
    /// Beams start at the robot's head and fan out upward/sideways.
    pub fn new(bounds: Bounds, origin: (f64, f64)) -> Self {
        let w = (bounds.right - bounds.left).max(1.0);
        let h = (bounds.bottom - bounds.top).max(1.0);
        let speed = (w.max(h) * 0.75).clamp(700.0, 2600.0);
        let angles_deg: [f64; 6] = [-160.0, -125.0, -95.0, -70.0, -40.0, -15.0];
        let beams: Vec<Beam> = angles_deg
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let r = a.to_radians();
                let sp = speed * (0.85 + 0.06 * i as f64);
                Beam { x: origin.0, y: origin.1, vx: r.cos() * sp, vy: r.sin() * sp, red: i % 2 == 1 }
            })
            .collect();
        let trails = beams.iter().map(|b| vec![(b.x, b.y)]).collect();
        Self { beams, trails, sparks: Vec::new(), bounds, origin, t: 0.0 }
    }

    pub fn step(&mut self, dt: f64) {
        self.t += dt;
        for i in 0..self.beams.len() {
            let hits = advance_beam(&mut self.beams[i], dt, self.bounds);
            let red = self.beams[i].red;
            for (hx, hy) in hits {
                self.sparks.push(Spark { x: hx, y: hy, born: self.t, red });
            }
            let b = self.beams[i];
            let tr = &mut self.trails[i];
            tr.push((b.x, b.y));
            if tr.len() > TRAIL_LEN {
                let drop = tr.len() - TRAIL_LEN;
                tr.drain(0..drop);
            }
        }
        let t = self.t;
        self.sparks.retain(|s| t - s.born < 0.45);
        if self.sparks.len() > 64 {
            let drop = self.sparks.len() - 64;
            self.sparks.drain(0..drop);
        }
    }
}

/// Overall fade in/out envelope for the show.
pub fn envelope(t: f64) -> f64 {
    let fin = (t / 0.15).clamp(0.0, 1.0);
    let fout = ((SHOW_SECS - t) / 0.5).clamp(0.0, 1.0);
    fin * fout
}

fn stroke(pm: &mut tiny_skia::Pixmap, a: (f32, f32), b: (f32, f32), color: tiny_skia::Color, width: f32) {
    let mut pb = tiny_skia::PathBuilder::new();
    pb.move_to(a.0, a.1);
    pb.line_to(b.0, b.1);
    if let Some(path) = pb.finish() {
        let mut paint = tiny_skia::Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        let s = tiny_skia::Stroke { width, line_cap: tiny_skia::LineCap::Round, ..Default::default() };
        pm.stroke_path(&path, &paint, &s, tiny_skia::Transform::identity(), None);
    }
}

fn circle(pm: &mut tiny_skia::Pixmap, x: f32, y: f32, r: f32, color: tiny_skia::Color) {
    if let Some(path) = tiny_skia::PathBuilder::from_circle(x, y, r) {
        let mut paint = tiny_skia::Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        pm.fill_path(&path, &paint, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
    }
}

/// Draw the current simulation state. ox/oy shift virtual-desktop coords into the pixmap.
pub fn render_lasers(pm: &mut tiny_skia::Pixmap, sim: &LaserSim, ox: f64, oy: f64) {
    let env = envelope(sim.t);
    if env <= 0.0 {
        return;
    }
    let cyan = (40u8, 235u8, 255u8);
    let red = (255u8, 60u8, 70u8);
    for (i, tr) in sim.trails.iter().enumerate() {
        let (r, g, b) = if sim.beams[i].red { red } else { cyan };
        let n = tr.len();
        for k in 1..n {
            let f = k as f64 / n as f64; // newer = brighter
            // keep the older tail visible so each beam reads as a long streak
            let a = 200.0 * (0.25 + 0.75 * f * f) * env;
            let p0 = ((tr[k - 1].0 - ox) as f32, (tr[k - 1].1 - oy) as f32);
            let p1 = ((tr[k].0 - ox) as f32, (tr[k].1 - oy) as f32);
            stroke(pm, p0, p1, tiny_skia::Color::from_rgba8(r, g, b, (a * 0.35) as u8), 9.0);
            stroke(pm, p0, p1, tiny_skia::Color::from_rgba8(r, g, b, a as u8), 3.5);
            if f > 0.6 {
                stroke(pm, p0, p1, tiny_skia::Color::from_rgba8(235, 255, 255, (a * 0.8) as u8), 1.4);
            }
        }
        if let Some(&(hx, hy)) = tr.last() {
            let (x, y) = ((hx - ox) as f32, (hy - oy) as f32);
            circle(pm, x, y, 9.0, tiny_skia::Color::from_rgba8(r, g, b, (90.0 * env) as u8));
            circle(pm, x, y, 4.0, tiny_skia::Color::from_rgba8(255, 255, 255, (240.0 * env) as u8));
        }
    }
    for s in &sim.sparks {
        let age = ((sim.t - s.born) / 0.45).clamp(0.0, 1.0);
        let (r, g, b) = if s.red { red } else { cyan };
        let (x, y) = ((s.x - ox) as f32, (s.y - oy) as f32);
        for k in 0..7 {
            let ang = k as f64 * std::f64::consts::TAU / 7.0 + s.born * 3.0;
            let d0 = 4.0 + age * 10.0;
            let d1 = d0 + 12.0 * (1.0 - age);
            let p0 = (x + (ang.cos() * d0) as f32, y + (ang.sin() * d0) as f32);
            let p1 = (x + (ang.cos() * d1) as f32, y + (ang.sin() * d1) as f32);
            stroke(pm, p0, p1, tiny_skia::Color::from_rgba8(r, g, b, (230.0 * (1.0 - age) * env) as u8), 2.5);
        }
    }
    // small glow at the emitter while firing
    let (ex, ey) = ((sim.origin.0 - ox) as f32, (sim.origin.1 - oy) as f32);
    let pulse = 0.6 + 0.4 * (sim.t * 18.0).sin().abs();
    circle(pm, ex, ey, (16.0 * pulse) as f32, tiny_skia::Color::from_rgba8(80, 240, 255, (70.0 * env) as u8));
}

// ---------------------------------------------------------------- overlay window

static OVERLAY_ACTIVE: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
#[allow(clippy::upper_case_acronyms)]
pub mod overlay {
    use super::*;
    use std::ffi::c_void;

    const WS_POPUP: u32 = 0x8000_0000;
    const WS_EX_LAYERED: u32 = 0x0008_0000;
    const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
    const WS_EX_TOPMOST: u32 = 0x0000_0008;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const SW_SHOWNOACTIVATE: i32 = 4;
    const ULW_ALPHA: u32 = 0x0000_0002;
    const AC_SRC_OVER: u8 = 0;
    const AC_SRC_ALPHA: u8 = 1;
    const DIB_RGB_COLORS: u32 = 0;
    const BI_RGB: u32 = 0;
    const WM_TIMER: u32 = 0x0113;
    const WM_DESTROY: u32 = 0x0002;
    const WM_NCHITTEST: u32 = 0x0084;
    const WM_MOUSEACTIVATE: u32 = 0x0021;
    const MA_NOACTIVATE: isize = 3;
    const HTTRANSPARENT: isize = -1;
    const SM_XVIRTUALSCREEN: i32 = 76;
    const SM_YVIRTUALSCREEN: i32 = 77;
    const SM_CXVIRTUALSCREEN: i32 = 78;
    const SM_CYVIRTUALSCREEN: i32 = 79;
    const GWLP_USERDATA: i32 = -21;

    #[repr(C)]
    struct POINT { x: i32, y: i32 }
    #[repr(C)]
    struct SIZE { cx: i32, cy: i32 }
    #[repr(C)]
    struct BLENDFUNCTION { blend_op: u8, blend_flags: u8, source_constant_alpha: u8, alpha_format: u8 }
    #[repr(C)]
    struct BITMAPINFOHEADER {
        bi_size: u32, bi_width: i32, bi_height: i32, bi_planes: u16, bi_bit_count: u16,
        bi_compression: u32, bi_size_image: u32, bi_x_pels: i32, bi_y_pels: i32, bi_clr_used: u32, bi_clr_important: u32,
    }
    #[repr(C)]
    struct BITMAPINFO { header: BITMAPINFOHEADER, colors: [u32; 1] }
    #[repr(C)]
    struct WNDCLASSW {
        style: u32,
        lpfn_wnd_proc: unsafe extern "system" fn(isize, u32, usize, isize) -> isize,
        cb_cls_extra: i32, cb_wnd_extra: i32,
        h_instance: isize, h_icon: isize, h_cursor: isize, h_br_background: isize,
        lpsz_menu_name: *const u16, lpsz_class_name: *const u16,
    }
    #[repr(C)]
    struct MSG { hwnd: isize, message: u32, w_param: usize, l_param: isize, time: u32, pt: POINT }

    #[link(name = "user32")]
    extern "system" {
        fn RegisterClassW(lp: *const WNDCLASSW) -> u16;
        fn CreateWindowExW(ex: u32, cls: *const u16, title: *const u16, style: u32, x: i32, y: i32, w: i32, h: i32, parent: isize, menu: isize, inst: isize, param: *mut c_void) -> isize;
        fn DefWindowProcW(hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize;
        fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
        fn DestroyWindow(hwnd: isize) -> i32;
        fn GetMessageW(msg: *mut MSG, hwnd: isize, min: u32, max: u32) -> i32;
        fn TranslateMessage(msg: *const MSG) -> i32;
        fn DispatchMessageW(msg: *const MSG) -> isize;
        fn PostQuitMessage(code: i32);
        fn SetTimer(hwnd: isize, id: usize, elapse: u32, func: isize) -> usize;
        fn KillTimer(hwnd: isize, id: usize) -> i32;
        fn GetDC(hwnd: isize) -> isize;
        fn ReleaseDC(hwnd: isize, hdc: isize) -> i32;
        fn UpdateLayeredWindow(hwnd: isize, hdc_dst: isize, pt_dst: *const POINT, psize: *const SIZE, hdc_src: isize, pt_src: *const POINT, cr_key: u32, pblend: *const BLENDFUNCTION, flags: u32) -> i32;
        fn GetSystemMetrics(index: i32) -> i32;
        fn SetWindowLongPtrW(hwnd: isize, idx: i32, val: isize) -> isize;
        fn GetWindowLongPtrW(hwnd: isize, idx: i32) -> isize;
    }
    #[link(name = "gdi32")]
    extern "system" {
        fn CreateCompatibleDC(hdc: isize) -> isize;
        fn DeleteDC(hdc: isize) -> i32;
        fn CreateDIBSection(hdc: isize, pbmi: *const BITMAPINFO, usage: u32, ppv: *mut *mut c_void, hsec: isize, off: u32) -> isize;
        fn SelectObject(hdc: isize, obj: isize) -> isize;
        fn DeleteObject(obj: isize) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> isize;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    struct OverlayCtx {
        sim: LaserSim,
        pixmap: tiny_skia::Pixmap,
        hdc_mem: isize,
        hbm: isize,
        old_obj: isize,
        dib_bits: *mut u8,
        vx: i32,
        vy: i32,
        w: i32,
        h: i32,
        start: Instant,
        last: Instant,
    }

    unsafe extern "system" fn overlay_proc(hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut OverlayCtx;
        match msg {
            WM_NCHITTEST => HTTRANSPARENT,
            WM_MOUSEACTIVATE => MA_NOACTIVATE,
            WM_TIMER if !ptr.is_null() => {
                let ctx = &mut *ptr;
                let now = Instant::now();
                let t = now.duration_since(ctx.start).as_secs_f64();
                if t >= SHOW_SECS {
                    DestroyWindow(hwnd);
                    return 0;
                }
                let dt = now.duration_since(ctx.last).as_secs_f64().clamp(0.001, 0.1);
                ctx.last = now;
                ctx.sim.step(dt);
                present(ctx, hwnd);
                0
            }
            WM_DESTROY => {
                KillTimer(hwnd, 1);
                if !ptr.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let ctx = Box::from_raw(ptr);
                    if ctx.hdc_mem != 0 {
                        if ctx.old_obj != 0 { SelectObject(ctx.hdc_mem, ctx.old_obj); }
                        if ctx.hbm != 0 { DeleteObject(ctx.hbm); }
                        DeleteDC(ctx.hdc_mem);
                    }
                    drop(ctx);
                }
                OVERLAY_ACTIVE.store(false, Ordering::SeqCst);
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }

    unsafe fn present(ctx: &mut OverlayCtx, hwnd: isize) {
        if ctx.hdc_mem == 0 || ctx.hbm == 0 || ctx.dib_bits.is_null() {
            return;
        }
        ctx.pixmap.fill(tiny_skia::Color::TRANSPARENT);
        render_lasers(&mut ctx.pixmap, &ctx.sim, ctx.vx as f64, ctx.vy as f64);
        let src = ctx.pixmap.data();
        let dst = std::slice::from_raw_parts_mut(ctx.dib_bits, src.len());
        for i in (0..src.len()).step_by(4) {
            dst[i] = src[i + 2];
            dst[i + 1] = src[i + 1];
            dst[i + 2] = src[i];
            dst[i + 3] = src[i + 3];
        }
        let hdc_screen = GetDC(0);
        let pt_dst = POINT { x: ctx.vx, y: ctx.vy };
        let sz = SIZE { cx: ctx.w, cy: ctx.h };
        let pt_src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION { blend_op: AC_SRC_OVER, blend_flags: 0, source_constant_alpha: 255, alpha_format: AC_SRC_ALPHA };
        UpdateLayeredWindow(hwnd, hdc_screen, &pt_dst, &sz, ctx.hdc_mem, &pt_src, 0, &blend, ULW_ALPHA);
        ReleaseDC(0, hdc_screen);
    }

    /// Open the overlay across the whole virtual desktop. origin is the pet's
    /// head in screen coordinates; falls back to the bottom-centre of the desktop.
    pub fn start(origin: Option<(f64, f64)>) {
        if OVERLAY_ACTIVE.swap(true, Ordering::SeqCst) {
            return;
        }
        std::thread::spawn(move || unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            if w <= 0 || h <= 0 || (w as i64) * (h as i64) > 80_000_000 {
                OVERLAY_ACTIVE.store(false, Ordering::SeqCst);
                return;
            }
            let bounds = Bounds { left: vx as f64, top: vy as f64, right: (vx + w) as f64, bottom: (vy + h) as f64 };
            let origin = origin.unwrap_or(((vx + w / 2) as f64, (vy + h - 60) as f64));
            let h_inst = GetModuleHandleW(std::ptr::null());
            let cls = wide("BarycenterLaserOverlayClass");
            let wc = WNDCLASSW {
                style: 0,
                lpfn_wnd_proc: overlay_proc,
                cb_cls_extra: 0, cb_wnd_extra: 0,
                h_instance: h_inst, h_icon: 0, h_cursor: 0, h_br_background: 0,
                lpsz_menu_name: std::ptr::null(),
                lpsz_class_name: cls.as_ptr(),
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                cls.as_ptr(),
                wide("").as_ptr(),
                WS_POPUP,
                vx, vy, w, h,
                0, 0, h_inst, std::ptr::null_mut(),
            );
            if hwnd == 0 {
                OVERLAY_ACTIVE.store(false, Ordering::SeqCst);
                return;
            }
            let hdc_screen = GetDC(0);
            let hdc_mem = CreateCompatibleDC(hdc_screen);
            let bmi = BITMAPINFO {
                header: BITMAPINFOHEADER {
                    bi_size: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    bi_width: w,
                    bi_height: -h,
                    bi_planes: 1,
                    bi_bit_count: 32,
                    bi_compression: BI_RGB,
                    bi_size_image: 0,
                    bi_x_pels: 0, bi_y_pels: 0, bi_clr_used: 0, bi_clr_important: 0,
                },
                colors: [0],
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let hbm = CreateDIBSection(hdc_mem, &bmi, DIB_RGB_COLORS, &mut bits, 0, 0);
            let old_obj = if hbm != 0 { SelectObject(hdc_mem, hbm) } else { 0 };
            ReleaseDC(0, hdc_screen);
            let Some(pixmap) = tiny_skia::Pixmap::new(w as u32, h as u32) else {
                DestroyWindow(hwnd);
                OVERLAY_ACTIVE.store(false, Ordering::SeqCst);
                return;
            };
            let now = Instant::now();
            let ctx = Box::new(OverlayCtx {
                sim: LaserSim::new(bounds, origin),
                pixmap,
                hdc_mem,
                hbm,
                old_obj,
                dib_bits: bits as *mut u8,
                vx, vy, w, h,
                start: now,
                last: now,
            });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(ctx) as isize);
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut OverlayCtx;
                if !p.is_null() { present(&mut *p, hwnd); }
            }
            SetTimer(hwnd, 1, (1000.0 / FPS) as u32, 0);
            let mut msg = std::mem::zeroed::<MSG>();
            while GetMessageW(&mut msg, 0, 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            OVERLAY_ACTIVE.store(false, Ordering::SeqCst);
        });
    }
}


// ------------------------------------------------- Linux / macOS overlay window

#[cfg(not(windows))]
pub mod webview_overlay {
    use super::*;

    pub const LABEL: &str = "laser-overlay";

    /// Physical bounds of the union of all monitors.
    fn virtual_bounds(app: &AppHandle) -> Option<(i32, i32, u32, u32)> {
        let mons = app.available_monitors().ok()?;
        if mons.is_empty() {
            return None;
        }
        let mut left = i32::MAX;
        let mut top = i32::MAX;
        let mut right = i32::MIN;
        let mut bottom = i32::MIN;
        for m in &mons {
            let p = m.position();
            let s = m.size();
            left = left.min(p.x);
            top = top.min(p.y);
            right = right.max(p.x + s.width as i32);
            bottom = bottom.max(p.y + s.height as i32);
        }
        let w = (right - left).max(1) as u32;
        let h = (bottom - top).max(1) as u32;
        Some((left, top, w, h))
    }

    /// Linux native Wayland does not let an app place a topmost window across
    /// the screen, and X11 without a compositing manager cannot show transparent
    /// windows. Both fall back to the companion-only celebration.
    #[cfg(target_os = "linux")]
    fn linux_overlay_support(native_wayland: bool, composited: bool) -> bool {
        !native_wayland && composited
    }

    #[cfg(target_os = "linux")]
    fn linux_overlay_supported(app: &AppHandle) -> bool {
        use std::ffi::{c_char, c_int, c_void, CStr};
        extern "C" {
            fn gdk_display_get_default() -> *mut c_void;
            fn gdk_screen_get_default() -> *mut c_void;
            fn gdk_screen_is_composited(screen: *mut c_void) -> c_int;
            fn g_type_name_from_instance(instance: *mut c_void) -> *const c_char;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let check = move || {
            // GDK calls run on the GTK main thread.
            let result = unsafe {
                let display = gdk_display_get_default();
                let screen = gdk_screen_get_default();
                if display.is_null() || screen.is_null() {
                    false
                } else {
                    let name = g_type_name_from_instance(display);
                    let wayland = !name.is_null()
                        && CStr::from_ptr(name).to_string_lossy().contains("Wayland");
                    linux_overlay_support(wayland, gdk_screen_is_composited(screen) != 0)
                }
            };
            let _ = tx.send(result);
        };
        if app.run_on_main_thread(check).is_err() {
            return false;
        }
        rx.recv_timeout(Duration::from_secs(1)).unwrap_or(false)
    }

    #[cfg(all(test, target_os = "linux"))]
    #[test]
    fn linux_full_screen_requires_x11_compositing() {
        assert!(linux_overlay_support(false, true));
        assert!(!linux_overlay_support(false, false));
        assert!(!linux_overlay_support(true, true));
        assert!(!linux_overlay_support(true, false));
    }

    /// Returns false when a transparent overlay could not be created.
    pub fn start(app: &AppHandle, origin: Option<(f64, f64)>) -> bool {
        #[cfg(target_os = "linux")]
        if !linux_overlay_supported(app) {
            return false;
        }
        if OVERLAY_ACTIVE.swap(true, Ordering::SeqCst) {
            return true;
        }
        let Some((vx, vy, w, h)) = virtual_bounds(app) else {
            OVERLAY_ACTIVE.store(false, Ordering::SeqCst);
            return false;
        };
        if let Some(old) = app.get_webview_window(LABEL) {
            let _ = old.close();
        }
        let (ox, oy) = origin.unwrap_or(((vx + (w / 2) as i32) as f64, (vy + h as i32 - 60) as f64));
        let url = format!(
            "laser-overlay.html?ox={:.1}&oy={:.1}&vx={}&vy={}&secs={}",
            ox, oy, vx, vy, SHOW_SECS
        );
        let built = tauri::WebviewWindowBuilder::new(app, LABEL, tauri::WebviewUrl::App(url.into()))
            .title("Barycenter laser show")
            .decorations(false)
            .transparent(true)
            .always_on_top(true)
            .skip_taskbar(true)
            .resizable(false)
            .shadow(false)
            .focused(false)
            .visible(false)
            .build();
        let win = match built {
            Ok(w) => w,
            Err(e) => {
                crate::log_ui_diag(&format!("LASER_SHOW overlay_create_failed err={}", e));
                OVERLAY_ACTIVE.store(false, Ordering::SeqCst);
                return false;
            }
        };
        if win.set_ignore_cursor_events(true).is_err() {
            let _ = win.close();
            OVERLAY_ACTIVE.store(false, Ordering::SeqCst);
            return false;
        }
        let _ = win.set_position(tauri::PhysicalPosition::new(vx, vy));
        let _ = win.set_size(tauri::PhysicalSize::new(w, h));
        let _ = win.set_always_on_top(true);
        if win.show().is_err() {
            let _ = win.close();
            OVERLAY_ACTIVE.store(false, Ordering::SeqCst);
            return false;
        }
        if win.set_ignore_cursor_events(true).is_err() {
            let _ = win.close();
            OVERLAY_ACTIVE.store(false, Ordering::SeqCst);
            return false;
        }
        let closer = win.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs_f64(SHOW_SECS + 0.6));
            let _ = closer.close();
            OVERLAY_ACTIVE.store(false, Ordering::SeqCst);
        });
        true
    }
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds() -> Bounds {
        Bounds { left: 0.0, top: 0.0, right: 1000.0, bottom: 500.0 }
    }

    #[test]
    fn beam_bounces_off_right_and_left_edges() {
        let mut b = Beam { x: 990.0, y: 250.0, vx: 100.0, vy: 0.0, red: false };
        let hits = advance_beam(&mut b, 0.2, bounds());
        assert_eq!(hits.len(), 1);
        assert!((hits[0].0 - 1000.0).abs() < 1e-6);
        assert!(b.vx < 0.0, "vx should reverse");
        assert!((b.x - 990.0).abs() < 1e-6, "x={}", b.x);

        let mut b = Beam { x: 10.0, y: 250.0, vx: -100.0, vy: 0.0, red: false };
        let hits = advance_beam(&mut b, 0.2, bounds());
        assert_eq!(hits.len(), 1);
        assert!(b.vx > 0.0);
        assert!((b.x - 10.0).abs() < 1e-6);
    }

    #[test]
    fn beam_bounces_off_top_and_bottom_edges() {
        let mut b = Beam { x: 500.0, y: 5.0, vx: 0.0, vy: -100.0, red: true };
        let hits = advance_beam(&mut b, 0.1, bounds());
        assert_eq!(hits.len(), 1);
        assert!(b.vy > 0.0);
        assert!((b.y - 5.0).abs() < 1e-6);

        let mut b = Beam { x: 500.0, y: 495.0, vx: 30.0, vy: 100.0, red: true };
        let hits = advance_beam(&mut b, 0.1, bounds());
        assert_eq!(hits.len(), 1);
        assert!(b.vy < 0.0);
        assert!(b.vx > 0.0, "parallel component unchanged");
    }

    #[test]
    fn beams_stay_inside_virtual_desktop_with_negative_origin() {
        let vb = Bounds { left: -1920.0, top: -200.0, right: 3840.0, bottom: 1080.0 };
        let mut sim = LaserSim::new(vb, (-100.0, 900.0));
        let mut total_hits = 0;
        for _ in 0..(SHOW_SECS * FPS) as usize {
            sim.step(1.0 / FPS);
            for b in &sim.beams {
                assert!(b.x >= vb.left - 1e-6 && b.x <= vb.right + 1e-6, "x {}", b.x);
                assert!(b.y >= vb.top - 1e-6 && b.y <= vb.bottom + 1e-6, "y {}", b.y);
            }
            total_hits += sim.sparks.len();
        }
        assert!(total_hits > 0, "beams should hit edges and spark");
    }

    #[test]
    fn trigger_requires_success_and_minimized_pet() {
        use Completion::*;
        assert_eq!(decide(AgentSuccess, LaserMode::FullScreen, true, true, None), Some(ShowKind::FullScreen));
        assert_eq!(decide(JobSuccess, LaserMode::FullScreen, true, true, None), Some(ShowKind::FullScreen));
        assert_eq!(decide(HarnessDone, LaserMode::PetOnly, true, true, None), Some(ShowKind::PetOnly));
        assert_eq!(decide(AgentSuccess, LaserMode::Off, true, true, None), None);
        assert_eq!(decide(JobSuccess, LaserMode::Off, true, true, None), None);
        assert_eq!(decide(HarnessDone, LaserMode::Off, true, true, None), None);
        // main window visible -> nothing
        assert_eq!(decide(AgentSuccess, LaserMode::FullScreen, false, false, None), None);
        // pet not showing -> nothing
        assert_eq!(decide(AgentSuccess, LaserMode::FullScreen, true, false, None), None);
        // errors, cancels, incomplete -> nothing
        for c in [Error, Cancelled, Incomplete] {
            assert_eq!(decide(c, LaserMode::FullScreen, true, true, None), None);
        }
    }

    #[test]
    fn debounce_allows_once_per_ten_seconds() {
        use Completion::*;
        assert_eq!(decide(AgentSuccess, LaserMode::FullScreen, true, true, Some(Duration::from_secs(3))), None);
        assert_eq!(decide(AgentSuccess, LaserMode::FullScreen, true, true, Some(Duration::from_millis(9999))), None);
        assert_eq!(decide(AgentSuccess, LaserMode::FullScreen, true, true, Some(Duration::from_secs(10))), Some(ShowKind::FullScreen));
    }

    #[test]
    fn turn_classification() {
        assert_eq!(classify_turn(true, false, false, false), Completion::AgentSuccess);
        assert_eq!(classify_turn(false, false, false, false), Completion::Error);
        assert_eq!(classify_turn(true, true, false, true), Completion::Cancelled);
        assert_eq!(classify_turn(true, false, true, false), Completion::Incomplete);
        assert_eq!(classify_turn(true, false, false, true), Completion::Incomplete);
    }

    #[test]
    fn privacy_caption_is_generic_for_hidden_chats() {
        assert_eq!(completion_caption(true), "TASK COMPLETE");
        assert_eq!(completion_caption(false), "TASK COMPLETE");
    }

    #[test]
    fn mode_parsing_and_default() {
        assert_eq!(mode_from_pref(None), LaserMode::FullScreen);
        assert_eq!(mode_from_pref(Some(&serde_json::json!("off"))), LaserMode::Off);
        assert_eq!(mode_from_pref(Some(&serde_json::json!("pet"))), LaserMode::PetOnly);
        assert_eq!(mode_from_pref(Some(&serde_json::json!("garbage"))), LaserMode::FullScreen);
        assert_eq!(mode_from_pref(Some(&serde_json::json!(3))), LaserMode::FullScreen);
    }

    #[test]
    fn mode_roundtrip_preserves_other_prefs() {
        let dir = std::env::temp_dir().join(format!("barycenter-laser-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("ui_prefs.json"), br#"{"auto_allow_hint_seen": true}"#).unwrap();
        save_mode(&dir, LaserMode::PetOnly).unwrap();
        assert_eq!(load_mode(&dir), LaserMode::PetOnly);
        let prefs = read_prefs(&dir);
        assert_eq!(prefs.get("auto_allow_hint_seen"), Some(&serde_json::json!(true)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn headless_render_frames_without_panic() {
        let (w, h) = (1280u32, 720u32);
        let vb = Bounds { left: 0.0, top: 0.0, right: w as f64, bottom: h as f64 };
        let mut sim = LaserSim::new(vb, (1100.0, 640.0));
        let mut pm = tiny_skia::Pixmap::new(w, h).unwrap();
        let out_dir = std::env::var("TAR63_FRAMES").ok();
        let picks = [8usize, 30, 60, 100, 132];
        let mut lit = 0usize;
        for f in 0..(SHOW_SECS * FPS) as usize {
            sim.step(1.0 / FPS);
            pm.fill(tiny_skia::Color::TRANSPARENT);
            render_lasers(&mut pm, &sim, 0.0, 0.0);
            if f == 30 {
                lit = pm.data().chunks(4).filter(|p| p[3] > 0).count();
            }
            if picks.contains(&f) {
                if let Some(dir) = &out_dir {
                    let _ = std::fs::create_dir_all(dir);
                    let _ = pm.save_png(std::path::Path::new(dir).join(format!("laser-frame-{:03}.png", f)));
                }
            }
        }
        assert!(lit > 200, "frame should contain visible beams, lit={}", lit);
        assert_eq!(envelope(SHOW_SECS), 0.0);
    }

    #[test]
    fn pew_wav_is_valid() {
        let wav = make_pew_wav();
        assert!(wav.len() > 1000);
        assert_eq!(&wav[0..4], b"RIFF");
    }
}
