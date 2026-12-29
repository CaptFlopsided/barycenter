#[cfg(windows)]
use rand::Rng;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
#[cfg(windows)]
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager};

pub const PET_SCALE_MIN: f32 = 0.5;
pub const PET_SCALE_MAX: f32 = 2.0;
pub const PET_SCALE_DEFAULT: f32 = 1.0;

pub fn clamp_pet_scale(scale: f32) -> f32 {
    if !scale.is_finite() {
        return PET_SCALE_DEFAULT;
    }
    (scale.clamp(PET_SCALE_MIN, PET_SCALE_MAX) * 100.0).round() / 100.0
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScaledPetGeometry {
    pub scale: f32,
    pub win_w: i32,
    pub headroom: i32,
    pub win_h: i32,
    pub floor_offset: f64,
}

pub fn scaled_pet_geometry(scale: f32) -> ScaledPetGeometry {
    let s = clamp_pet_scale(scale);
    let robot_w = (184.0 * s).round() as i32;
    let robot_h = (184.0 * s).round() as i32;
    let win_w = robot_w.max(128);
    let headroom = ((26.0 * s).round() as i32).max(26);
    let win_h = robot_h + headroom;
    let floor_offset = 160.0 * (s as f64);
    ScaledPetGeometry {
        scale: s,
        win_w,
        headroom,
        win_h,
        floor_offset,
    }
}

pub struct PetState {
    pub stay_on_monitor: AtomicBool,
    /// Settings toggle "Allow companion on all monitors" (default on).
    pub allow_all_monitors: AtomicBool,
    pub scale_bits: AtomicU32,
    pub muted: AtomicBool,
    pub visible: AtomicBool,
    #[cfg(windows)]
    pub native: Mutex<Option<win_pet::PetHandle>>,
}

impl Default for PetState {
    fn default() -> Self {
        Self {
            stay_on_monitor: AtomicBool::new(false),
            allow_all_monitors: AtomicBool::new(true),
            scale_bits: AtomicU32::new(PET_SCALE_DEFAULT.to_bits()),
            muted: AtomicBool::new(false),
            visible: AtomicBool::new(false),
            #[cfg(windows)]
            native: Mutex::new(None),
        }
    }
}

impl PetState {
    pub fn scale(&self) -> f32 {
        clamp_pet_scale(f32::from_bits(self.scale_bits.load(Ordering::SeqCst)))
    }

    pub fn set_scale_atomic(&self, scale: f32) -> f32 {
        let clamped = clamp_pet_scale(scale);
        self.scale_bits.store(clamped.to_bits(), Ordering::SeqCst);
        clamped
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PetBounds {
    pub min_x: i32,
    pub max_x: i32,
    pub floor_y: i32,
    pub cur_x: i32,
    pub stay_on_monitor: bool,
    pub muted: bool,
    pub allow_all_monitors: bool,
    pub pet_scale: f32,
}

pub fn minimize_to_pet(app: &AppHandle, state: &PetState) -> Result<(), String> {
    let scale = state.scale();
    let geom = scaled_pet_geometry(scale);
    let (mut target_x, mut target_y, mut mon_min_x, mut mon_max_x) = if let Some(main_win) = app.get_webview_window("main") {
        let is_min = main_win.is_minimized().unwrap_or(false);
        let mon_opt = if is_min {
            main_win.primary_monitor().ok().flatten()
        } else {
            main_win
                .current_monitor()
                .ok()
                .flatten()
                .or_else(|| main_win.primary_monitor().ok().flatten())
        };
        if let Some(mon) = mon_opt {
            let wa = mon.work_area();
            let min_x = wa.position.x + 12;
            let max_x = (wa.position.x + (wa.size.width as i32) - geom.win_w - 12).max(min_x);
            let sx = (max_x - 80).clamp(min_x, max_x);
            let fy = wa.position.y + (wa.size.height as i32) - geom.floor_offset.round() as i32;
            (sx, fy, min_x, max_x)
        } else {
            (2284, 1232, 12, 2364)
        }
    } else {
        (2284, 1232, 12, 2364)
    };
    let allow_all = state.allow_all_monitors.load(Ordering::SeqCst);
    if !allow_all {
        // Locked to the primary monitor: always appear there.
        if let Some((_, Some(primary))) = Some(tauri_monitors(app)) {
            let (min_x, max_x) = primary.x_range_scaled(scale);
            mon_min_x = min_x;
            mon_max_x = max_x;
            target_x = (max_x - 80).clamp(min_x, max_x);
            target_y = primary.floor_y_scaled(scale);
        }
    }
    // Route through the shared capped logger so barycenter-ui.log stays size-bounded.
    crate::log_ui_diag(&format!(
        "PET_SHOW x={} y={} min_x={} max_x={}",
        target_x, target_y, mon_min_x, mon_max_x
    ));

    #[cfg(windows)]
    {
        let mut guard = state.native.lock().unwrap();
        if guard.is_none() {
            let handle = win_pet::spawn_native_pet(
                app.clone(),
                target_x,
                target_y,
                mon_min_x,
                mon_max_x,
                allow_all,
            );
            *guard = Some(handle);
        }
        if let Some(ref h) = *guard {
            h.set_scale(scale, false);
            h.show_at(target_x, target_y, mon_min_x, mon_max_x, allow_all);
        }
    }
    #[cfg(not(windows))]
    {
        let win = ensure_overlay_pet_window(app)?;
        size_overlay_pet_window(&win, &geom);
        let _ = win.set_always_on_top(true);
        let _ = win.set_position(tauri::PhysicalPosition::new(target_x, overlay_window_top(target_y, scale)));
        win.show().map_err(|e| e.to_string())?;
        let _ = app.emit("pet-scale-changed", scale);
        enforce_overlay_monitor_mode(app, state);
        let _ = (mon_min_x, mon_max_x);
    }
    state.visible.store(true, Ordering::SeqCst);

    if let Some(main_win) = app.get_webview_window("main") {
        let _ = main_win.hide();
    }
    Ok(())
}

pub fn restore_from_pet(app: &AppHandle, state: &PetState) -> Result<(), String> {
    #[cfg(windows)]
    {
        if let Some(ref h) = *state.native.lock().unwrap() {
            h.hide();
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(win) = app.get_webview_window("pet") {
            let _ = win.hide();
        }
    }
    state.visible.store(false, Ordering::SeqCst);
    if let Some(main_win) = app.get_webview_window("main") {
        let _ = main_win.unminimize();
        let _ = main_win.show();
        let _ = main_win.set_focus();
        Ok(())
    } else {
        Err("Main window not found".to_string())
    }
}

/// Task-complete celebration on the companion. Returns the companion's head
/// position (physical screen px) when it is showing, so the laser overlay can
/// fire from it.
#[allow(unused_variables)]
pub fn celebrate_completion(app: &AppHandle, state: &PetState, caption: &str, secs: f64) -> Option<(f64, f64)> {
    #[cfg(windows)]
    {
        if let Some(ref h) = *state.native.lock().unwrap_or_else(|e| e.into_inner()) {
            return h.celebrate(caption, secs);
        }
        None
    }
    #[cfg(not(windows))]
    {
        if !state.visible.load(Ordering::SeqCst) {
            return None;
        }
        let win = app.get_webview_window("pet")?;
        let _ = win.emit("pet-celebrate", serde_json::json!({ "caption": caption, "secs": secs }));
        let pos = win.outer_position().ok()?;
        let scale = win.scale_factor().unwrap_or(1.0);
        let geom = scaled_pet_geometry(state.scale());
        let head_x = pos.x as f64 + geom.win_w as f64 * scale * 0.5;
        let head_y = pos.y as f64 + 34.0 * (state.scale() as f64) * scale;
        Some((head_x, head_y))
    }
}

pub fn get_pet_bounds(app: &AppHandle, state: &PetState) -> PetBounds {
    let mut bounds = PetBounds {
        min_x: 12,
        max_x: 2364,
        floor_y: 1232,
        cur_x: 2284,
        stay_on_monitor: state.stay_on_monitor.load(Ordering::SeqCst),
        muted: state.muted.load(Ordering::SeqCst),
        allow_all_monitors: state.allow_all_monitors.load(Ordering::SeqCst),
        pet_scale: state.scale(),
    };
    #[cfg(not(windows))]
    enforce_overlay_monitor_mode(app, state);
    if let Some(win) = app.get_webview_window("pet").or_else(|| app.get_webview_window("main")) {
        let mon = if bounds.allow_all_monitors {
            win.current_monitor().ok().flatten().or_else(|| win.primary_monitor().ok().flatten())
        } else {
            win.primary_monitor().ok().flatten().or_else(|| win.current_monitor().ok().flatten())
        };
        if let Some(mon) = mon {
            let wa = mon.work_area();
            let geom = scaled_pet_geometry(bounds.pet_scale);
            bounds.min_x = wa.position.x + 12;
            bounds.max_x = (wa.position.x + (wa.size.width as i32) - geom.win_w - 12).max(bounds.min_x);
            bounds.floor_y = wa.position.y + (wa.size.height as i32) - geom.floor_offset.round() as i32;
        }
        if let Ok(pos) = win.outer_position() {
            bounds.cur_x = pos.x;
        }
    }
    bounds
}

/// Vertical offset between the companion's floor line (where the feet rest,
/// floor_y from get_pet_bounds) and the top of the overlay window on Linux
/// and macOS. The Windows native window is placed at floor_y - HEADROOM, so
/// the overlay does the same: the 26 px headroom above the robot then sits
/// above the floor line and the feet stay grounded on the taskbar.
#[cfg(not(windows))]
fn overlay_window_top(floor_y: i32, scale: f32) -> i32 {
    floor_y - scaled_pet_geometry(scale).headroom
}

/// Keep the overlay at the requested logical size. Some Linux window managers
/// enforce a minimum width (about 200 px), which stretched the 184 px canvas
/// horizontally and made the robot look squat and splayed. Pinning the minimum
/// size to the requested size stops that stretch.
#[cfg(not(windows))]
fn size_overlay_pet_window(win: &tauri::WebviewWindow, geom: &ScaledPetGeometry) {
    let size = tauri::LogicalSize::new(geom.win_w as f64, geom.win_h as f64);
    let _ = win.set_min_size(Some(tauri::LogicalSize::new(1.0, 1.0)));
    let _ = win.set_size(size);
    let _ = win.set_min_size(Some(size));
    let _ = win.set_max_size(Some(size));
}

#[cfg(not(windows))]
fn ensure_overlay_pet_window(app: &AppHandle) -> Result<tauri::WebviewWindow, String> {
    if let Some(win) = app.get_webview_window("pet") {
        return Ok(win);
    }
    tauri::WebviewWindowBuilder::new(app, "pet", tauri::WebviewUrl::App("pet.html".into()))
        .title("Barycenter Companion")
        .inner_size(184.0, 210.0)
        .min_inner_size(1.0, 1.0)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .shadow(false)
        .visible(false)
        .focused(false)
        .build()
        .map_err(|e| e.to_string())
}

#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimState {
    Idle,
    Walk,
    Wave,
    /// Pinwheel / starfish sprint (also used by the menu's "Pinwheel Roll").
    WheelRoll,
    /// Wind-up crouch before the pinwheel sprint.
    WheelWindup,
    /// Brake-lean + snap upright after the pinwheel sprint.
    WheelBrake,
    Moonwalk,
    Levitate,
    Scan,
    Pushups,
    Domino,
    VictoryHop,
    /// Being carried by the mouse (drag).
    Held,
    /// Just dropped: falling / landed with a cheeky flash.
    Drop,
}

/// Extra per-frame inputs for trick rendering (kept separate so the core
/// renderer signature stays small).
#[cfg(windows)]
#[derive(Debug, Clone)]
pub struct FrameFx {
    /// Seconds elapsed inside the current state.
    pub anim_t: f64,
    /// Total duration of the current timed trick.
    pub anim_dur: f64,
    /// -1..1 lean toward a nearby cursor (0 = none).
    pub lean: f64,
    /// Pixels the window is above the taskbar floor (drag / drop).
    pub air: f64,
    /// Caption shown in the floating holo readout ("" = hidden).
    pub caption: String,
    /// 0..1 caption opacity.
    pub caption_alpha: f64,
    /// Hands-Free listening is active.
    pub listening: bool,
}

#[cfg(windows)]
impl Default for FrameFx {
    fn default() -> Self {
        Self { anim_t: 0.0, anim_dur: 1.0, lean: 0.0, air: 0.0, caption: String::new(), caption_alpha: 0.0, listening: false }
    }
}

#[cfg(windows)]
fn smooth(x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// 3x5 pixel font glyphs (rows top->bottom, 3 bits, bit 2 = left column).
#[cfg(windows)]
fn glyph(c: char) -> [u8; 5] {
    match c {
        'A' => [0b010, 0b101, 0b111, 0b101, 0b101],
        'B' => [0b110, 0b101, 0b110, 0b101, 0b110],
        'C' => [0b011, 0b100, 0b100, 0b100, 0b011],
        'D' => [0b110, 0b101, 0b101, 0b101, 0b110],
        'E' => [0b111, 0b100, 0b110, 0b100, 0b111],
        'F' => [0b111, 0b100, 0b110, 0b100, 0b100],
        'G' => [0b011, 0b100, 0b101, 0b101, 0b011],
        'H' => [0b101, 0b101, 0b111, 0b101, 0b101],
        'I' => [0b111, 0b010, 0b010, 0b010, 0b111],
        'J' => [0b001, 0b001, 0b001, 0b101, 0b010],
        'K' => [0b101, 0b101, 0b110, 0b101, 0b101],
        'L' => [0b100, 0b100, 0b100, 0b100, 0b111],
        'M' => [0b101, 0b111, 0b111, 0b101, 0b101],
        'N' => [0b110, 0b101, 0b101, 0b101, 0b101],
        'O' => [0b111, 0b101, 0b101, 0b101, 0b111],
        'P' => [0b110, 0b101, 0b110, 0b100, 0b100],
        'Q' => [0b111, 0b101, 0b101, 0b111, 0b001],
        'R' => [0b110, 0b101, 0b110, 0b101, 0b101],
        'S' => [0b011, 0b100, 0b010, 0b001, 0b110],
        'T' => [0b111, 0b010, 0b010, 0b010, 0b010],
        'U' => [0b101, 0b101, 0b101, 0b101, 0b111],
        'V' => [0b101, 0b101, 0b101, 0b101, 0b010],
        'W' => [0b101, 0b101, 0b111, 0b111, 0b101],
        'X' => [0b101, 0b101, 0b010, 0b101, 0b101],
        'Y' => [0b101, 0b101, 0b010, 0b010, 0b010],
        'Z' => [0b111, 0b001, 0b010, 0b100, 0b111],
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b110, 0b001, 0b010, 0b100, 0b111],
        '3' => [0b110, 0b001, 0b010, 0b001, 0b110],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b110, 0b001, 0b110],
        '6' => [0b011, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b010, 0b010, 0b010],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b110],
        '%' => [0b101, 0b001, 0b010, 0b100, 0b101],
        '\'' => [0b010, 0b010, 0b000, 0b000, 0b000],
        '!' => [0b010, 0b010, 0b010, 0b000, 0b010],
        '?' => [0b110, 0b001, 0b010, 0b000, 0b010],
        '.' => [0b000, 0b000, 0b000, 0b000, 0b010],
        '-' => [0b000, 0b000, 0b111, 0b000, 0b000],
        ':' => [0b000, 0b010, 0b000, 0b010, 0b000],
        '<' => [0b001, 0b010, 0b100, 0b010, 0b001],
        '>' => [0b100, 0b010, 0b001, 0b010, 0b100],
        _ => [0; 5],
    }
}

#[cfg(windows)]
fn fill_rect(pm: &mut tiny_skia::Pixmap, x: f32, y: f32, w: f32, h: f32, color: tiny_skia::Color) {
    if let Some(r) = tiny_skia::Rect::from_xywh(x, y, w, h) {
        let mut paint = tiny_skia::Paint::default();
        paint.set_color(color);
        paint.anti_alias = false;
        pm.fill_rect(r, &paint, tiny_skia::Transform::identity(), None);
    }
}

/// Floating holographic readout above Barycenter (crisp 3x5 pixel font).
#[cfg(windows)]
fn draw_caption(pm: &mut tiny_skia::Pixmap, text: &str, alpha: f64, t: f64) {
    if text.is_empty() || alpha <= 0.02 {
        return;
    }
    let a = alpha.clamp(0.0, 1.0);
    let n = text.chars().count() as f32;
    let px = if n > 13.0 { 1.0f32 } else { 2.0f32 };
    let adv = 4.0 * px;
    let tw = n * adv - px;
    let th = 5.0 * px;
    let pad_x = 5.0f32;
    let pad_y = 3.0f32;
    let bw = tw + pad_x * 2.0;
    let bh = th + pad_y * 2.0;
    let bx = ((184.0 - bw) * 0.5).round();
    let by = 2.0f32;
    if let Some(r) = tiny_skia::Rect::from_xywh(bx, by, bw, bh) {
        let rr = tiny_skia::PathBuilder::from_rect(r);
        let mut paint = tiny_skia::Paint::default();
        paint.set_color(tiny_skia::Color::from_rgba8(6, 14, 22, clamp_u8(215.0 * a)));
        paint.anti_alias = true;
        pm.fill_path(&rr, &paint, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
        paint.set_color(tiny_skia::Color::from_rgba8(90, 220, 240, clamp_u8(200.0 * a)));
        pm.stroke_path(&rr, &paint, &tiny_skia::Stroke { width: 1.0, ..Default::default() }, tiny_skia::Transform::identity(), None);
    }
    // little pointer tail
    stroke_line(pm, (92.0, by + bh), (92.0, by + bh + 3.0), tiny_skia::Color::from_rgba8(90, 220, 240, clamp_u8(170.0 * a)), 1.0);
    let flicker = 0.88 + 0.12 * (t * 23.0).sin().abs();
    let col = tiny_skia::Color::from_rgba8(140, 240, 250, clamp_u8(255.0 * a * flicker));
    let glow = tiny_skia::Color::from_rgba8(60, 200, 230, clamp_u8(70.0 * a));
    let x0 = (bx + pad_x).round();
    let y0 = (by + pad_y).round();
    for (i, ch) in text.chars().enumerate() {
        let g = glyph(ch.to_ascii_uppercase());
        for (row, bits) in g.iter().enumerate() {
            for colb in 0..3 {
                if bits & (1 << (2 - colb)) != 0 {
                    let x = x0 + i as f32 * adv + colb as f32 * px;
                    let y = y0 + row as f32 * px;
                    fill_rect(pm, x - 0.5, y - 0.5, px + 1.0, px + 1.0, glow);
                    fill_rect(pm, x, y, px, px, col);
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
#[cfg(windows)]
struct Vec3(f64, f64, f64);

#[cfg(windows)]
impl Vec3 {
    fn add(self, b: Self) -> Self { Self(self.0 + b.0, self.1 + b.1, self.2 + b.2) }
    fn sub(self, b: Self) -> Self { Self(self.0 - b.0, self.1 - b.1, self.2 - b.2) }
    fn scale(self, s: f64) -> Self { Self(self.0 * s, self.1 * s, self.2 * s) }
    fn dot(self, b: Self) -> f64 { self.0 * b.0 + self.1 * b.1 + self.2 * b.2 }
    fn cross(self, b: Self) -> Self {
        Self(
            self.1 * b.2 - self.2 * b.1,
            self.2 * b.0 - self.0 * b.2,
            self.0 * b.1 - self.1 * b.0,
        )
    }
    fn norm(self) -> Self {
        let l = (self.0 * self.0 + self.1 * self.1 + self.2 * self.2).sqrt();
        if l > 1e-8 { Self(self.0 / l, self.1 / l, self.2 / l) } else { Self(0.0, 0.0, 1.0) }
    }
    fn rot_x(self, r: f64) -> Self {
        let (s, c) = r.sin_cos();
        Self(self.0, self.1 * c - self.2 * s, self.1 * s + self.2 * c)
    }
    fn rot_y(self, r: f64) -> Self {
        let (s, c) = r.sin_cos();
        Self(self.0 * c + self.2 * s, self.1, -self.0 * s + self.2 * c)
    }
    fn rot_z(self, r: f64) -> Self {
        let (s, c) = r.sin_cos();
        Self(self.0 * c - self.1 * s, self.0 * s + self.1 * c, self.2)
    }
}

#[cfg(windows)]
struct Face3D {
    p: [(f32, f32); 4],
    avg_z: f64,
    normal: Vec3,
    slab_idx: i32,
    kind: usize,
    ao: f64,
}

#[cfg(windows)]
fn clamp_u8(v: f64) -> u8 {
    v.clamp(0.0, 255.0).round() as u8
}

#[cfg(windows)]
fn map_uv(p: [(f32, f32); 4], u: f32, v: f32) -> (f32, f32) {
    let tx = p[0].0 + (p[1].0 - p[0].0) * u;
    let ty = p[0].1 + (p[1].1 - p[0].1) * u;
    let bx = p[3].0 + (p[2].0 - p[3].0) * u;
    let by = p[3].1 + (p[2].1 - p[3].1) * u;
    (tx + (bx - tx) * v, ty + (by - ty) * v)
}

#[cfg(windows)]
fn quad_path(p: [(f32, f32); 4]) -> Option<tiny_skia::Path> {
    let mut pb = tiny_skia::PathBuilder::new();
    pb.move_to(p[0].0, p[0].1);
    pb.line_to(p[1].0, p[1].1);
    pb.line_to(p[2].0, p[2].1);
    pb.line_to(p[3].0, p[3].1);
    pb.close();
    pb.finish()
}

#[cfg(windows)]
fn stroke_line(pm: &mut tiny_skia::Pixmap, a: (f32, f32), b: (f32, f32), color: tiny_skia::Color, width: f32) {
    let mut pb = tiny_skia::PathBuilder::new();
    pb.move_to(a.0, a.1);
    pb.line_to(b.0, b.1);
    if let Some(path) = pb.finish() {
        let mut paint = tiny_skia::Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        let stroke = tiny_skia::Stroke { width, ..Default::default() };
        pm.stroke_path(&path, &paint, &stroke, tiny_skia::Transform::identity(), None);
    }
}

#[cfg(windows)]
fn fill_circle(pm: &mut tiny_skia::Pixmap, cx: f32, cy: f32, r: f32, color: tiny_skia::Color) {
    if let Some(path) = tiny_skia::PathBuilder::from_circle(cx, cy, r) {
        let mut paint = tiny_skia::Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        pm.fill_path(&path, &paint, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
    }
}

#[cfg(all(test, windows))]
#[allow(clippy::too_many_arguments)]
pub fn render_barycenter_frame(
    pm: &mut tiny_skia::Pixmap,
    t: f64,
    state: AnimState,
    facing: i32,
    walk_cycle: f64,
    wheel_angle: f64,
    wheel_blend: f64,
    landing_squash: f64,
    fx: &FrameFx,
) {
    render_barycenter_base(pm, t, state, facing, walk_cycle, wheel_angle, wheel_blend, landing_squash, fx);
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
pub fn render_barycenter_frame_scaled(
    pm: &mut tiny_skia::Pixmap,
    scale: f32,
    t: f64,
    state: AnimState,
    facing: i32,
    walk_cycle: f64,
    wheel_angle: f64,
    wheel_blend: f64,
    landing_squash: f64,
    fx: &FrameFx,
) {
    let s = clamp_pet_scale(scale);
    if (s - 1.0).abs() < 0.001 && pm.width() == 184 && pm.height() == 210 {
        render_barycenter_base(pm, t, state, facing, walk_cycle, wheel_angle, wheel_blend, landing_squash, fx);
        return;
    }
    pm.fill(tiny_skia::Color::TRANSPARENT);
    let geom = scaled_pet_geometry(s);
    if let Some(mut base_pm) = tiny_skia::Pixmap::new(184, 210) {
        let mut fx_robot = fx.clone();
        fx_robot.caption.clear();
        fx_robot.caption_alpha = 0.0;
        render_barycenter_base(
            &mut base_pm,
            t,
            state,
            facing,
            walk_cycle,
            wheel_angle,
            wheel_blend,
            landing_squash,
            &fx_robot,
        );
        let tx = (pm.width() as f32 - 184.0 * s) * 0.5;
        let ty = geom.headroom as f32 - 26.0 * s;
        let xform = tiny_skia::Transform::from_scale(s, s).post_translate(tx, ty);
        let paint = tiny_skia::PixmapPaint {
            quality: tiny_skia::FilterQuality::Bilinear,
            ..Default::default()
        };
        pm.draw_pixmap(0, 0, base_pm.as_ref(), &paint, xform, None);
    }
    draw_caption(pm, &fx.caption, fx.caption_alpha, t);
}


#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn render_barycenter_base(
    pm: &mut tiny_skia::Pixmap,
    t: f64,
    state: AnimState,
    facing: i32,
    walk_cycle: f64,
    wheel_angle: f64,
    wheel_blend: f64,
    landing_squash: f64,
    fx: &FrameFx,
) {
    pm.fill(tiny_skia::Color::TRANSPARENT);
    if fx.listening {
        let pulse = 0.55 + 0.45 * ((t * 3.4).sin().abs());
        fill_circle(pm, 92.0, 108.0, 78.0, tiny_skia::Color::from_rgba8(40, 210, 230, clamp_u8(38.0 * pulse)));
        fill_circle(pm, 92.0, 108.0, 62.0, tiny_skia::Color::from_rgba8(70, 230, 245, clamp_u8(28.0 * pulse)));
    }
    let at = fx.anim_t;
    let prog = if fx.anim_dur > 0.01 { (fx.anim_t / fx.anim_dur).clamp(0.0, 1.0) } else { 1.0 };

    let key_light = Vec3(-0.42, 0.58, 0.70).norm();
    let rim_light = Vec3(0.65, 0.25, 0.35).norm();
    let view_dir = Vec3(0.0, 0.0, 1.0);

    let mut slab_pitch = [0.0f64; 4];
    let mut slab_lift = [0.0f64; 4];
    let mut slab_roll = [0.0f64; 4];
    let mut slab_dx = [0.0f64; 4];
    let fdir = facing as f64;
    let mut body_yaw_deg = fdir * 20.0 + (t * 0.7).sin() * 2.5;
    let mut body_pitch_deg = -6.5 + (t * 0.5).cos() * 1.0;
    let mut body_roll_deg = (t * 0.6).sin() * 0.7;
    let mut body_lift = (t * 1.8).sin() * 0.5;
    let mut underglow = 0.0f64;
    let mut scan_beam = 0.0f64; // 0 = off, else intensity
    let mut cue_cyan = 0.0f64;
    let mut split_gap = 0.0f64;
    // Cursor curiosity: lean / turn slightly toward a nearby cursor while relaxed.
    if fx.lean.abs() > 0.01 && matches!(state, AnimState::Idle | AnimState::Walk) {
        body_roll_deg += fx.lean * 5.0;
        body_yaw_deg += fx.lean * 9.0;
    }

    match state {
        AnimState::Walk => {
            let s = walk_cycle.sin();
            let c = walk_cycle.cos();
            let outer_pitch = 0.34 * s + 0.06 * fdir;
            let inner_pitch = -0.28 * s - 0.04 * fdir;
            let step_arc = (walk_cycle * 2.0).sin().max(0.0);
            slab_pitch = [outer_pitch, inner_pitch, inner_pitch, outer_pitch * 0.96];
            slab_lift[1] = 4.2 * step_arc;
            slab_lift[2] = 4.2 * step_arc;
            body_lift = 2.6 * s.abs();
            body_pitch_deg += -4.5 * c.abs();
            body_yaw_deg = fdir * 27.0;
            body_roll_deg = fdir * (-3.2 + 1.8 * c);
        }
        AnimState::Wave => {
            let w = (t * 10.5).sin();
            body_yaw_deg = fdir * 10.0 + w * 4.0;
            body_pitch_deg = -4.0;
            slab_roll[0] = 0.16 + 0.06 * w;
            slab_roll[3] = -0.14 - 0.04 * w;
            slab_pitch[0] = -0.14 * w.abs();
        }
        AnimState::WheelWindup => {
            // Crouch and shiver while the slabs rev up into the wheel.
            let k = smooth(prog);
            body_lift = -7.0 * k + (at * 40.0).sin() * 0.8 * k;
            body_pitch_deg = -6.5 + 9.0 * k;
            slab_pitch[0] = 0.25 * k;
            slab_pitch[3] = -0.25 * k;
            cue_cyan = k;
        }
        AnimState::WheelRoll => {
            cue_cyan = 1.0;
        }
        AnimState::WheelBrake => {
            // Brake-lean forward, then spring back upright.
            let k = (1.0 - prog).max(0.0);
            body_pitch_deg = -6.5 + fdir * 0.0 - 16.0 * k * (prog * std::f64::consts::PI * 1.5).cos().abs().max(0.3);
            body_lift = -2.0 * k;
            cue_cyan = k;
        }
        AnimState::Moonwalk => {
            let ph = at * 7.0;
            let s = ph.sin();
            let c = ph.cos();
            // Alternating slab-leg stride, gliding backward, with a swagger tilt.
            slab_pitch = [0.30 * s, -0.22 * s, -0.22 * s, 0.28 * s];
            slab_lift[0] = 3.5 * s.max(0.0);
            slab_lift[3] = 3.5 * (-s).max(0.0);
            slab_lift[1] = 2.0 * c.max(0.0);
            slab_lift[2] = 2.0 * (-c).max(0.0);
            body_lift = 1.2 + 0.8 * (ph * 2.0).sin().abs();
            body_roll_deg = 4.5 * s;
            body_yaw_deg = fdir * 8.0;
            body_pitch_deg = -3.0;
        }
        AnimState::Levitate => {
            // Rise, hover + 360 pirouette with accordion split, then settle.
            let up = smooth(prog / 0.22);
            let down = smooth((prog - 0.78) / 0.22);
            let h = up * (1.0 - down);
            let spin = smooth((prog - 0.24) / 0.52);
            let split = smooth((prog - 0.30) / 0.14) * (1.0 - smooth((prog - 0.62) / 0.14));
            body_lift = 24.0 * h + (at * 5.0).sin() * 1.6 * h;
            body_yaw_deg = fdir * 20.0 + spin * 360.0 * fdir;
            body_pitch_deg = -6.5 + 4.0 * h;
            body_roll_deg = 0.0;
            split_gap = split;
            for i in 0..4 {
                slab_dx[i] = (i as f64 - 1.5) * 7.0 * split;
                slab_lift[i] = (if i == 1 || i == 2 { 5.0 } else { 2.0 }) * split;
            }
            underglow = h;
        }
        AnimState::Scan => {
            // Curious head-tilt, arms-akimbo outer slabs, radar sweep.
            let inn = smooth(prog / 0.18);
            let out = smooth((prog - 0.84) / 0.16);
            let k = inn * (1.0 - out);
            let sweep = (at * 2.6).sin();
            body_roll_deg = 11.0 * k * fdir;
            body_pitch_deg = -6.5 - 5.0 * k;
            body_yaw_deg = fdir * 14.0 + sweep * 16.0 * k;
            slab_roll[0] = 0.34 * k;
            slab_roll[3] = -0.34 * k;
            slab_lift[0] = 3.0 * k;
            slab_lift[3] = 3.0 * k;
            scan_beam = k;
        }
        AnimState::Pushups => {
            let inn = smooth(prog / 0.12);
            let out = smooth((prog - 0.88) / 0.12);
            let k = inn * (1.0 - out);
            // Tip forward onto the "arms", bob up and down.
            let bob = (at * 6.5).sin();
            body_pitch_deg = -6.5 - 62.0 * k;
            body_lift = -30.0 * k + 4.0 * bob * k;
            slab_pitch[0] = 0.5 * k;
            slab_pitch[3] = 0.5 * k;
            slab_pitch[1] = -0.15 * bob * k;
            slab_pitch[2] = -0.15 * bob * k;
        }
        AnimState::Domino => {
            let inn = smooth(prog / 0.1);
            let out = smooth((prog - 0.9) / 0.1);
            let k = inn * (1.0 - out);
            for i in 0..4 {
                let w = (at * 5.0 - i as f64 * 0.75).sin().max(0.0);
                slab_lift[i] = 13.0 * w * k;
                slab_roll[i] = 0.10 * w * k * if i < 2 { -1.0 } else { 1.0 };
            }
            body_yaw_deg = fdir * 6.0;
        }
        AnimState::VictoryHop => {
            let hop = (prog * std::f64::consts::PI * 3.0).sin().abs();
            let idx = (prog * 3.0).floor();
            let amp = if idx >= 2.0 { 26.0 } else { 14.0 };
            body_lift = amp * hop;
            let air = hop;
            slab_roll[0] = -0.42 * air;
            slab_roll[3] = 0.42 * air;
            slab_pitch[1] = 0.2 * air;
            slab_pitch[2] = -0.2 * air;
            body_yaw_deg = fdir * 12.0;
            cue_cyan = air * 0.6;
        }
        AnimState::Held => {
            // Dangling: wiggle and kick the slab legs.
            let w = (t * 11.0).sin();
            let w2 = (t * 8.0 + 1.3).sin();
            body_roll_deg = 7.0 * w;
            slab_pitch[0] = 0.45 * w2;
            slab_pitch[3] = -0.45 * w2;
            slab_pitch[1] = -0.35 * w;
            slab_pitch[2] = 0.35 * w;
            slab_roll[0] = -0.12;
            slab_roll[3] = 0.12;
            body_lift = 2.0;
        }
        AnimState::Drop if fx.air > 1.0 => {
                // Falling: slabs flail upward.
                slab_roll[0] = -0.5;
                slab_roll[3] = 0.5;
                slab_pitch[1] = -0.3;
                slab_pitch[2] = 0.3;
            }
        _ => {}
    }

    let scale_y = 1.0 - 0.07 * landing_squash;
    let scale_x = 1.0 + 0.04 * landing_squash;
    body_lift -= 4.0 * landing_squash;

    if wheel_blend > 0.02 {
        body_yaw_deg = body_yaw_deg * (1.0 - wheel_blend) + fdir * 55.0 * wheel_blend;
        body_pitch_deg = body_pitch_deg * (1.0 - wheel_blend) + (-3.0) * wheel_blend;
        body_roll_deg *= 1.0 - wheel_blend;
    }

    let body_yaw = body_yaw_deg.to_radians();
    let body_pitch = body_pitch_deg.to_radians();
    let body_roll = body_roll_deg.to_radians();

    let cx = 92.0f64;
    let focal = 470.0f64;
    let cam_z = 375.0f64;
    let yoff = (pm.height() as f64 - 184.0).max(0.0);
    let base_cy = 92.0f64;
    let feet_y = 160.0f64 + yoff;

    let sw = 15.6f64;
    let sh = 108.0f64;
    let sd = 20.5f64;
    let gap = 1.55f64;
    let slab_x = [
        -1.5 * (sw + gap),
        -0.5 * (sw + gap),
         0.5 * (sw + gap),
         1.5 * (sw + gap),
    ];

    let transform_body = |p: Vec3| -> Vec3 {
        let q = p.rot_z(body_roll).rot_x(body_pitch).rot_y(body_yaw);
        Vec3(q.0, q.1 + body_lift, q.2)
    };
    let project = |p: Vec3| -> (f32, f32) {
        let dz = (cam_z - p.2).max(40.0);
        let sc = focal / dz;
        ((cx + p.0 * sc) as f32, (base_cy + yoff - p.1 * sc) as f32)
    };

    let quad_idx: [[usize; 4]; 6] = [
        [0, 1, 2, 3],
        [5, 4, 7, 6],
        [4, 0, 3, 7],
        [1, 5, 6, 2],
        [4, 5, 1, 0],
        [3, 2, 6, 7],
    ];
    let stagger = [0.0f64, 90.0, 45.0, 135.0];
    let wheel_rad = wheel_angle.to_radians();

    let mut faces: Vec<Face3D> = Vec::with_capacity(32);
    let mut min_foot_x = 999.0f32;
    let mut max_foot_x = -999.0f32;

    for s_idx in 0..4 {
        let (hw, hh, hd) = (sw * 0.5, sh * 0.5, sd * 0.5);
        let verts = [
            Vec3(-hw,  hh,  hd), Vec3( hw,  hh,  hd), Vec3( hw, -hh,  hd), Vec3(-hw, -hh,  hd),
            Vec3(-hw,  hh, -hd), Vec3( hw,  hh, -hd), Vec3( hw, -hh, -hd), Vec3(-hw, -hh, -hd),
        ];
        let mut tv = [Vec3(0.0, 0.0, 0.0); 8];
        let mut pv = [(0.0f32, 0.0f32); 8];
        let x_base = slab_x[s_idx];

        for k in 0..8 {
            let v = Vec3(verts[k].0 * scale_x, verts[k].1 * scale_y, verts[k].2);
            let mut ps = v.rot_x(slab_pitch[s_idx]).rot_z(slab_roll[s_idx]);
            ps = Vec3(ps.0 + x_base + slab_dx[s_idx], ps.1 + slab_lift[s_idx], ps.2);
            if split_gap > 0.001 {
                ps.2 += (if s_idx % 2 == 0 { 4.0 } else { -4.0 }) * split_gap;
            }
            let p = if wheel_blend > 0.001 {
                let pitch_w = wheel_rad + stagger[s_idx].to_radians();
                let mut pw = v.rot_x(pitch_w);
                pw = Vec3(pw.0 + x_base * 1.85, pw.1 + 7.0, pw.2);
                Vec3(
                    ps.0 + (pw.0 - ps.0) * wheel_blend,
                    ps.1 + (pw.1 - ps.1) * wheel_blend,
                    ps.2 + (pw.2 - ps.2) * wheel_blend,
                )
            } else {
                ps
            };
            tv[k] = transform_body(p);
            pv[k] = project(tv[k]);
            if pv[k].1 > (feet_y as f32) - 26.0 {
                min_foot_x = min_foot_x.min(pv[k].0);
                max_foot_x = max_foot_x.max(pv[k].0);
            }
        }

        for (f, &[i0, i1, i2, i3]) in quad_idx.iter().enumerate() {
            let n = tv[i3].sub(tv[i0]).cross(tv[i1].sub(tv[i0])).norm();
            let center = tv[i0].add(tv[i1]).add(tv[i2]).add(tv[i3]).scale(0.25);
            let to_cam = Vec3(0.0, 0.0, cam_z).sub(center).norm();
            if n.dot(to_cam) <= 0.01 {
                continue;
            }
            let mut ao = 1.0;
            if wheel_blend < 0.1 {
                if f == 2 && s_idx > 0 { ao = 0.56; }
                if f == 3 && s_idx < 3 { ao = 0.56; }
            }
            faces.push(Face3D {
                p: [pv[i0], pv[i1], pv[i2], pv[i3]],
                avg_z: center.2,
                normal: n,
                slab_idx: s_idx as i32,
                kind: f,
                ao,
            });
        }
    }

    let ax_w = 28.0 + 9.0 * wheel_blend;
    let apv = [
        project(transform_body(Vec3(-ax_w,  5.2, 5.2))),
        project(transform_body(Vec3( ax_w,  5.2, 5.2))),
        project(transform_body(Vec3( ax_w, -5.2, 5.2))),
        project(transform_body(Vec3(-ax_w, -5.2, 5.2))),
    ];
    faces.push(Face3D { p: apv, avg_z: -6.0, normal: Vec3(0.0, 0.0, 1.0), slab_idx: -1, kind: 6, ao: 1.0 });

    let air_total = (fx.air.max(0.0) + body_lift.max(0.0) * 1.25).min(160.0);
    let shrink = 1.0 / (1.0 + air_total / 38.0);
    let shadow_a = (130.0 * (0.35 + 0.65 * shrink)).round();
    let sx_center = if min_foot_x < max_foot_x { (min_foot_x + max_foot_x) * 0.5 } else { cx as f32 };
    let sx_rad = (if min_foot_x < max_foot_x { ((max_foot_x - min_foot_x) * 0.56 + 10.0).max(30.0) } else { 38.0 }) * shrink as f32;
    if underglow > 0.02 {
        // cyan underside glow while levitating
        let gr = sx_rad * 1.35 + 8.0;
        if let Some(gp) = tiny_skia::PathBuilder::from_circle(0.0, 0.0, gr) {
            if let Some(gg) = tiny_skia::RadialGradient::new(
                tiny_skia::Point::from_xy(0.0, 0.0),
                tiny_skia::Point::from_xy(0.0, 0.0),
                gr,
                vec![
                    tiny_skia::GradientStop::new(0.0, tiny_skia::Color::from_rgba8(70, 225, 245, clamp_u8(150.0 * underglow))),
                    tiny_skia::GradientStop::new(1.0, tiny_skia::Color::from_rgba8(70, 225, 245, 0)),
                ],
                tiny_skia::SpreadMode::Pad,
                tiny_skia::Transform::identity(),
            ) {
                let paint = tiny_skia::Paint { shader: gg, anti_alias: true, ..Default::default() };
                let ts = tiny_skia::Transform::from_scale(1.0, 0.20).post_translate(sx_center, (feet_y as f32) + 1.0);
                pm.fill_path(&gp, &paint, tiny_skia::FillRule::Winding, ts, None);
            }
        }
    }
    if let Some(sh_path) = tiny_skia::PathBuilder::from_circle(0.0, 0.0, sx_rad.max(4.0)) {
        if let Some(sh_grad) = tiny_skia::RadialGradient::new(
            tiny_skia::Point::from_xy(0.0, 0.0),
            tiny_skia::Point::from_xy(0.0, 0.0),
            sx_rad.max(4.0),
            vec![
                tiny_skia::GradientStop::new(0.0, tiny_skia::Color::from_rgba8(6, 10, 16, clamp_u8(shadow_a))),
                tiny_skia::GradientStop::new(1.0, tiny_skia::Color::from_rgba8(6, 10, 16, 0)),
            ],
            tiny_skia::SpreadMode::Pad,
            tiny_skia::Transform::identity(),
        ) {
            let paint = tiny_skia::Paint { shader: sh_grad, anti_alias: true, ..Default::default() };
            let ts = tiny_skia::Transform::from_scale(1.0, 0.14).post_translate(sx_center, (feet_y as f32) + 1.5);
            pm.fill_path(&sh_path, &paint, tiny_skia::FillRule::Winding, ts, None);
        }
    }

    faces.sort_by(|a, b| a.avg_z.partial_cmp(&b.avg_z).unwrap_or(std::cmp::Ordering::Equal));

    for fc in &faces {
        let Some(path) = quad_path(fc.p) else { continue };
        if fc.kind == 6 {
            let mut paint = tiny_skia::Paint::default();
            paint.set_color_rgba8(22, 29, 36, 255);
            paint.anti_alias = true;
            pm.fill_path(&path, &paint, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
            continue;
        }

        let ndl1 = fc.normal.dot(key_light).max(0.0);
        let ndl2 = fc.normal.dot(rim_light).max(0.0);
        let half_vec = key_light.add(view_dir).norm();
        let spec = fc.normal.dot(half_vec).max(0.0).powf(26.0);

        let slab_tone = if fc.slab_idx == 0 || fc.slab_idx == 3 { 0.90 } else { 1.00 };
        let lit = (0.30 + 0.58 * ndl1 + 0.22 * ndl2) * fc.ao * slab_tone;
        let hi = (lit + 0.34 * spec + 0.10).min(1.22);
        let lo = (lit * 0.72).max(0.14);

        let top_c = tiny_skia::Color::from_rgba8(clamp_u8(hi * 204.0), clamp_u8(hi * 212.0), clamp_u8(hi * 220.0), 255);
        let mid_c = tiny_skia::Color::from_rgba8(clamp_u8(lit * 188.0), clamp_u8(lit * 197.0), clamp_u8(lit * 206.0), 255);
        let bot_c = tiny_skia::Color::from_rgba8(clamp_u8(lo * 176.0), clamp_u8(lo * 186.0), clamp_u8(lo * 196.0), 255);

        if let Some(grad) = tiny_skia::LinearGradient::new(
            tiny_skia::Point::from_xy(fc.p[0].0, fc.p[0].1),
            tiny_skia::Point::from_xy(fc.p[2].0, fc.p[2].1),
            vec![
                tiny_skia::GradientStop::new(0.0, top_c),
                tiny_skia::GradientStop::new(0.45, mid_c),
                tiny_skia::GradientStop::new(0.62, top_c),
                tiny_skia::GradientStop::new(1.0, bot_c),
            ],
            tiny_skia::SpreadMode::Pad,
            tiny_skia::Transform::identity(),
        ) {
            let paint = tiny_skia::Paint { shader: grad, anti_alias: true, ..Default::default() };
            pm.fill_path(&path, &paint, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
        }

        let edge_a = clamp_u8(115.0 + 125.0 * ndl1 + 70.0 * spec);
        let lit_edge = tiny_skia::Color::from_rgba8(236, 245, 252, edge_a);
        let dark_edge = tiny_skia::Color::from_rgba8(18, 24, 30, 210);
        stroke_line(pm, fc.p[0], fc.p[1], lit_edge, 0.95);
        stroke_line(pm, fc.p[0], fc.p[3], lit_edge, 0.95);
        stroke_line(pm, fc.p[1], fc.p[2], dark_edge, 1.05);
        stroke_line(pm, fc.p[3], fc.p[2], dark_edge, 1.05);

        if fc.kind == 0 || fc.kind == 2 || fc.kind == 3 {
            for v in [0.43f32, 0.64, 0.83] {
                stroke_line(pm, map_uv(fc.p, 0.03, v), map_uv(fc.p, 0.97, v), tiny_skia::Color::from_rgba8(20, 26, 32, 175), 0.9);
                stroke_line(pm, map_uv(fc.p, 0.03, v + 0.009), map_uv(fc.p, 0.97, v + 0.009), tiny_skia::Color::from_rgba8(235, 244, 252, 90), 0.65);
            }
        }

        if fc.kind == 0 {
            if fc.slab_idx == 0 {
                stroke_line(pm, map_uv(fc.p, 0.16, 0.15), map_uv(fc.p, 0.84, 0.15), tiny_skia::Color::from_rgba8(24, 30, 38, 215), 1.6);
                for row in 0..3 {
                    for col in 0..3 {
                        if (row + col) % 2 == 0 || row == 0 {
                            let (dx, dy) = map_uv(fc.p, 0.28 + (col as f32) * 0.22, 0.23 + (row as f32) * 0.032);
                            fill_circle(pm, dx, dy, 0.9, tiny_skia::Color::from_rgba8(22, 28, 36, 195));
                        }
                    }
                }
                for k in 0..3 {
                    let v = 0.885 + (k as f32) * 0.028;
                    stroke_line(pm, map_uv(fc.p, 0.18, v), map_uv(fc.p, 0.82, v), tiny_skia::Color::from_rgba8(20, 26, 32, 185), 0.95);
                }
            } else if fc.slab_idx == 1 || fc.slab_idx == 2 {
                let scr = [
                    map_uv(fc.p, 0.13, 0.10),
                    map_uv(fc.p, 0.87, 0.10),
                    map_uv(fc.p, 0.87, 0.37),
                    map_uv(fc.p, 0.13, 0.37),
                ];
                if let Some(sp) = quad_path(scr) {
                    let mut paint = tiny_skia::Paint::default();
                    paint.set_color_rgba8(10, 16, 24, 255);
                    paint.anti_alias = true;
                    pm.fill_path(&sp, &paint, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
                    paint.set_color_rgba8(59, 74, 90, 255);
                    pm.stroke_path(&sp, &paint, &tiny_skia::Stroke { width: 0.8, ..Default::default() }, tiny_skia::Transform::identity(), None);
                }
                if fc.slab_idx == 1 {
                    let widths = [0.76f32, 0.54, 0.68, 0.42];
                    for (idx, w) in widths.iter().enumerate() {
                        let vv = 0.18 + (idx as f32) * 0.15;
                        let a = clamp_u8((0.72 + 0.25 * (t * 2.2 + (idx as f64) * 1.1).sin()) * 255.0);
                        stroke_line(pm, map_uv(scr, 0.14, vv), map_uv(scr, 0.14 + w * 0.72, vv), tiny_skia::Color::from_rgba8(116, 226, 238, a), 1.2);
                    }
                    let (lx, ly) = map_uv(scr, 0.32, 0.82);
                    fill_circle(pm, lx, ly, 3.8, tiny_skia::Color::from_rgba8(255, 184, 76, 85));
                    fill_circle(pm, lx, ly, 1.4, tiny_skia::Color::from_rgba8(255, 190, 85, 255));
                } else if cue_cyan > 0.05 || scan_beam > 0.05 || matches!(state, AnimState::Moonwalk | AnimState::Levitate | AnimState::Domino | AnimState::Pushups | AnimState::Held | AnimState::Drop) {
                    // Trick display: animated equalizer / scan bar + blinking cyan cue light.
                    if scan_beam > 0.05 {
                        let sweep = ((at * 1.3).fract() as f32) * 0.72 + 0.14;
                        stroke_line(pm, map_uv(scr, 0.14, 0.22), map_uv(scr, 0.86, 0.22), tiny_skia::Color::from_rgba8(116, 216, 236, 120), 0.9);
                        stroke_line(pm, map_uv(scr, sweep, 0.10), map_uv(scr, sweep, 0.62), tiny_skia::Color::from_rgba8(150, 245, 255, clamp_u8(255.0 * scan_beam)), 1.4);
                    } else {
                        for k in 0..4 {
                            let spd = if cue_cyan > 0.05 { 14.0 } else { 7.0 };
                            let bar_h = 0.22 + 0.50 * ((t * spd + (k as f64) * 0.95).sin().abs() as f32);
                            let u0 = 0.12 + (k as f32) * 0.21;
                            let eq = [
                                map_uv(scr, u0, 0.66 - bar_h * 0.6),
                                map_uv(scr, u0 + 0.14, 0.66 - bar_h * 0.6),
                                map_uv(scr, u0 + 0.14, 0.66),
                                map_uv(scr, u0, 0.66),
                            ];
                            if let Some(ep) = quad_path(eq) {
                                let mut paint = tiny_skia::Paint::default();
                                paint.set_color_rgba8(110, 228, 246, 255);
                                paint.anti_alias = true;
                                pm.fill_path(&ep, &paint, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
                            }
                        }
                    }
                    let blink = if (t * 5.0).sin() > -0.2 { 1.0 } else { 0.25 };
                    let (lx, ly) = map_uv(scr, 0.5, 0.84);
                    let warm = matches!(state, AnimState::Held | AnimState::Drop);
                    if warm {
                        fill_circle(pm, lx, ly, 3.6, tiny_skia::Color::from_rgba8(255, 184, 76, clamp_u8(110.0 * blink)));
                        fill_circle(pm, lx, ly, 1.5, tiny_skia::Color::from_rgba8(255, 196, 96, 255));
                    } else {
                        fill_circle(pm, lx, ly, 3.8, tiny_skia::Color::from_rgba8(80, 225, 245, clamp_u8(120.0 * blink)));
                        fill_circle(pm, lx, ly, 1.5, tiny_skia::Color::from_rgba8(170, 248, 255, 255));
                    }
                } else if state == AnimState::Wave {
                    for k in 0..4 {
                        let bar_h = 0.22 + 0.56 * ((t * 6.0 + (k as f64) * 0.95).sin().abs() as f32);
                        let u0 = 0.12 + (k as f32) * 0.21;
                        let u1 = u0 + 0.14;
                        let eq = [
                            map_uv(scr, u0, 0.88 - bar_h),
                            map_uv(scr, u1, 0.88 - bar_h),
                            map_uv(scr, u1, 0.88),
                            map_uv(scr, u0, 0.88),
                        ];
                        if let Some(ep) = quad_path(eq) {
                            let mut paint = tiny_skia::Paint::default();
                            if k % 2 == 0 { paint.set_color_rgba8(82, 232, 200, 255); }
                            else { paint.set_color_rgba8(120, 218, 250, 255); }
                            paint.anti_alias = true;
                            pm.fill_path(&ep, &paint, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
                        }
                    }
                } else {
                    stroke_line(pm, map_uv(scr, 0.14, 0.20), map_uv(scr, 0.86, 0.20), tiny_skia::Color::from_rgba8(230, 180, 104, 255), 1.25);
                    for (idx, vv) in [0.40f32, 0.56, 0.72].iter().enumerate() {
                        stroke_line(pm, map_uv(scr, 0.14, *vv), map_uv(scr, 0.14 + (0.62 - (idx as f32) * 0.12), *vv), tiny_skia::Color::from_rgba8(116, 216, 236, 195), 1.05);
                    }
                }
            } else if fc.slab_idx == 3 {
                for k in 0..3 {
                    let v = 0.885 + (k as f32) * 0.028;
                    stroke_line(pm, map_uv(fc.p, 0.18, v), map_uv(fc.p, 0.82, v), tiny_skia::Color::from_rgba8(20, 26, 32, 185), 0.95);
                }
            }
        }
    }
    if scan_beam > 0.05 {
        // radar beam projecting from the chest toward the facing side
        let dirp = if facing >= 0 { 1.0f32 } else { -1.0f32 };
        let sweep = (at * 2.6).sin() as f32;
        let ox = 92.0 + dirp * 14.0;
        let oy = 70.0 + yoff as f32 - body_lift as f32 * 1.2;
        let len = 46.0f32;
        for k in -1..=1 {
            let ang = sweep * 0.45 + k as f32 * 0.16;
            let ex = ox + dirp * len * ang.cos();
            let ey = oy + len * ang.sin() * 0.8;
            let a = if k == 0 { 170.0 } else { 70.0 } * scan_beam;
            stroke_line(pm, (ox, oy), (ex, ey), tiny_skia::Color::from_rgba8(110, 235, 250, clamp_u8(a)), if k == 0 { 1.4 } else { 0.9 });
        }
    }
    draw_caption(pm, &fx.caption, fx.caption_alpha, t);
}

#[cfg(windows)]
#[allow(clippy::upper_case_acronyms)]
mod win_pet {
    use super::*;
    use std::ffi::c_void;
    use std::sync::atomic::AtomicIsize;

    const WIN_SIZE: i32 = 184;
    /// Extra transparent headroom above the robot for the holo caption and hops.
    const HEADROOM: i32 = 26;
    const WIN_H: i32 = WIN_SIZE + HEADROOM;
    const WM_DESTROY: u32 = 0x0002;
    const WM_TIMER: u32 = 0x0113;
    const WM_LBUTTONDOWN: u32 = 0x0201;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_LBUTTONDBLCLK: u32 = 0x0203;
    const WM_RBUTTONUP: u32 = 0x0205;
    const WM_MOUSEWHEEL: u32 = 0x020A;
    const MK_CONTROL: usize = 0x0008;
    const WM_NCLBUTTONDOWN: u32 = 0x00A1;
    const WM_APP_SHOW: u32 = 0x8001;
    const WM_APP_HIDE: u32 = 0x8002;
    const HTCAPTION: usize = 2;

    const WS_POPUP: u32 = 0x8000_0000;
    const WS_EX_LAYERED: u32 = 0x0008_0000;
    const WS_EX_TOPMOST: u32 = 0x0000_0008;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const CS_DBLCLKS: u32 = 0x0008;
    const SW_HIDE: i32 = 0;
    const SW_SHOWNOACTIVATE: i32 = 4;
    const HWND_TOPMOST: isize = -1;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_SHOWWINDOW: u32 = 0x0040;
    const ULW_ALPHA: u32 = 0x0000_0002;
    const AC_SRC_OVER: u8 = 0;
    const AC_SRC_ALPHA: u8 = 1;
    const DIB_RGB_COLORS: u32 = 0;
    const BI_RGB: u32 = 0;
    const MF_STRING: u32 = 0x0000;
    const MF_CHECKED: u32 = 0x0008;
    const MF_POPUP: u32 = 0x0010;
    const MF_SEPARATOR: u32 = 0x0800;
    const TPM_RETURNCMD: u32 = 0x0100;
    const TPM_NONOTIFY: u32 = 0x0080;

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
        fn SetWindowPos(hwnd: isize, insert_after: isize, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
        fn GetMessageW(msg: *mut MSG, hwnd: isize, min: u32, max: u32) -> i32;
        fn TranslateMessage(msg: *const MSG) -> i32;
        fn DispatchMessageW(msg: *const MSG) -> isize;
        fn PostMessageW(hwnd: isize, msg: u32, wp: usize, lp: isize) -> i32;
        fn SendMessageW(hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize;
        fn ReleaseCapture() -> i32;
        fn SetTimer(hwnd: isize, id: usize, elapse: u32, func: isize) -> usize;
        fn KillTimer(hwnd: isize, id: usize) -> i32;
        fn GetDC(hwnd: isize) -> isize;
        fn ReleaseDC(hwnd: isize, hdc: isize) -> i32;
        fn UpdateLayeredWindow(hwnd: isize, hdc_dst: isize, pt_dst: *const POINT, psize: *const SIZE, hdc_src: isize, pt_src: *const POINT, cr_key: u32, pblend: *const BLENDFUNCTION, flags: u32) -> i32;
        fn GetCursorPos(pt: *mut POINT) -> i32;
        fn SetCapture(hwnd: isize) -> isize;
        fn CreatePopupMenu() -> isize;
        fn AppendMenuW(hmenu: isize, flags: u32, id: usize, text: *const u16) -> i32;
        fn TrackPopupMenu(hmenu: isize, flags: u32, x: i32, y: i32, res: i32, hwnd: isize, rect: *const c_void) -> i32;
        fn DestroyMenu(hmenu: isize) -> i32;
        fn SetForegroundWindow(hwnd: isize) -> i32;
        fn LoadCursorW(inst: isize, id: usize) -> isize;
        fn GetWindowRect(hwnd: isize, rc: *mut [i32; 4]) -> i32;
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

    // Interactive / trick-director messages (posted so nothing blocks the wnd proc).
    const WM_APP_CLICK: u32 = 0x8003;
    const WM_APP_PINWHEEL: u32 = 0x8004;
    const WM_APP_NEXT: u32 = 0x8005;
    const WM_APP_DROP: u32 = 0x8006;
    const VK_LBUTTON: i32 = 0x01;
    const TIMER_FRAME: usize = 1;
    const TIMER_CLICK: usize = 2;
    const DT: f64 = 0.025;

    #[repr(C)]
    struct TRACKMOUSEEVENT { cb_size: u32, dw_flags: u32, hwnd_track: isize, dw_hover_time: u32 }
    const TME_LEAVE: u32 = 0x0000_0002;
    const WM_MOUSEMOVE: u32 = 0x0200;
    const WM_MOUSELEAVE: u32 = 0x02A3;

    #[link(name = "user32")]
    extern "system" {
        fn GetAsyncKeyState(vkey: i32) -> i16;
        fn GetDoubleClickTime() -> u32;
        fn TrackMouseEvent(tme: *mut TRACKMOUSEEVENT) -> i32;
    }
    /// Tricks the director can pick (pinwheel handled separately because it travels).
    // ---- Win32 monitor enumeration -------------------------------------
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct RECT { left: i32, top: i32, right: i32, bottom: i32 }

    #[repr(C)]
    struct MONITORINFO { cb_size: u32, rc_monitor: RECT, rc_work: RECT, dw_flags: u32 }

    type MONITORENUMPROC = unsafe extern "system" fn(isize, isize, *mut RECT, isize) -> i32;

    #[link(name = "user32")]
    extern "system" {
        fn EnumDisplayMonitors(hdc: isize, clip: *const RECT, cb: MONITORENUMPROC, data: isize) -> i32;
        fn GetMonitorInfoW(hmon: isize, info: *mut MONITORINFO) -> i32;
        fn MonitorFromPoint(pt: POINT, flags: u32) -> isize;
        fn SystemParametersInfoW(action: u32, param: u32, pv: *mut c_void, win_ini: u32) -> i32;
    }
    const MONITOR_DEFAULTTONEAREST: u32 = 2;
    const MONITORINFOF_PRIMARY: u32 = 1;
    const SPI_GETWORKAREA: u32 = 0x0030;

    fn area_from_rect(r: RECT) -> super::MonitorArea {
        super::MonitorArea::new(r.left, r.top, (r.right - r.left).max(1), (r.bottom - r.top).max(1))
    }

    unsafe extern "system" fn enum_monitor_cb(hmon: isize, _hdc: isize, _rc: *mut RECT, data: isize) -> i32 {
        let list = &mut *(data as *mut Vec<super::MonitorArea>);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cb_size = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmon, &mut info) != 0 {
            list.push(area_from_rect(info.rc_work));
        }
        1
    }

    /// Work areas of every connected monitor (physical pixels; may be negative).
    fn all_monitor_areas() -> Vec<super::MonitorArea> {
        let mut list: Vec<super::MonitorArea> = Vec::new();
        unsafe {
            EnumDisplayMonitors(0, std::ptr::null(), enum_monitor_cb, &mut list as *mut _ as isize);
        }
        list
    }

    /// Primary monitor work area (`SPI_GETWORKAREA`, falling back to enumeration).
    fn primary_monitor_area() -> super::MonitorArea {
        unsafe {
            let mut rc = RECT::default();
            if SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut rc as *mut RECT as *mut c_void, 0) != 0 && rc.right > rc.left {
                return area_from_rect(rc);
            }
            let pt = POINT { x: 0, y: 0 };
            let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cb_size = std::mem::size_of::<MONITORINFO>() as u32;
            if hmon != 0 && GetMonitorInfoW(hmon, &mut info) != 0 {
                let _ = MONITORINFOF_PRIMARY;
                return area_from_rect(info.rc_work);
            }
        }
        all_monitor_areas().first().copied().unwrap_or_else(|| super::MonitorArea::new(0, 0, 1920, 1080))
    }

    const TRICKS: [AnimState; 6] = [
        AnimState::Moonwalk,
        AnimState::Levitate,
        AnimState::Scan,
        AnimState::Pushups,
        AnimState::Domino,
        AnimState::VictoryHop,
    ];
    const SCAN_MSGS: [&str; 8] = [
        "HUMOR 90%", "HONESTY 90%", "LET'S GO", "ONLINE", "SYSTEMS NOMINAL", "READY...", "ALL CLEAR?", "DISCRETION 80%",
    ];

    struct Shared {
        x: f64,
        y: f64,
        floor_y: f64,
        vy: f64,
        min_x: f64,
        max_x: f64,
        visible: bool,
        state: AnimState,
        facing: i32,
        phase: f64,
        walk_cycle: f64,
        wheel_angle: f64,
        wheel_blend: f64,
        landing_squash: f64,
        state_timer: f64,
        target_x: Option<f64>,
        // trick director
        anim_t: f64,
        anim_dur: f64,
        cooldown: f64,
        last_trick: Option<AnimState>,
        click_cycle: usize,
        pending_wheel: bool,
        caption: String,
        caption_t: f64,
        caption_dur: f64,
        // interaction
        lean: f64,
        cursor_near: bool,
        hover_cd: f64,
        press_x: i32,
        press_y: i32,
        dragging: bool,
        drop_caption: bool,
        mouse_inside: bool,
        listening: bool,
        pressed: bool,
        // scaling & multi-monitor
        scale: f32,
        allow_all_monitors: bool,
        monitors: Vec<super::MonitorArea>,
        primary: super::MonitorArea,
        monitors_checked: f64,
    }

    impl Shared {
        fn new(x: f64, y: f64, min_x: f64, max_x: f64) -> Self {
            Self {
                x, y, floor_y: y, vy: 0.0, min_x, max_x,
                visible: false,
                state: AnimState::Idle,
                facing: 1,
                phase: 1.0,
                walk_cycle: 0.0,
                wheel_angle: 0.0,
                wheel_blend: 0.0,
                landing_squash: 0.0,
                state_timer: 1.0,
                target_x: None,
                anim_t: 0.0,
                anim_dur: 1.0,
                cooldown: 6.0,
                last_trick: None,
                click_cycle: 0,
                pending_wheel: false,
                caption: String::new(),
                caption_t: 0.0,
                caption_dur: 1.0,
                lean: 0.0,
                cursor_near: false,
                hover_cd: 0.0,
                press_x: 0,
                press_y: 0,
                dragging: false,
                drop_caption: false,
                mouse_inside: false,
                listening: false,
                pressed: false,
                scale: PET_SCALE_DEFAULT,
                allow_all_monitors: true,
                monitors: Vec::new(),
                primary: super::MonitorArea::new(min_x as i32 - 12, 0, (max_x - min_x) as i32 + 184 + 24, y as i32 + 160),
                monitors_checked: 99.0,
            }
        }

        /// Refresh the cached monitor layout (cheap; re-enumerated every ~2 s).
        fn refresh_monitors(&mut self, force: bool) {
            if force || self.monitors_checked >= 2.0 {
                self.monitors_checked = 0.0;
                let mons = all_monitor_areas();
                if !mons.is_empty() {
                    self.monitors = mons;
                }
                self.primary = primary_monitor_area();
            }
        }

        fn geom(&self) -> ScaledPetGeometry {
            scaled_pet_geometry(self.scale)
        }

        fn area_for(&self, x: f64, y: f64) -> super::MonitorArea {
            let g = self.geom();
            super::patrol_monitor(&self.monitors, self.primary, x.round() as i32, y.round() as i32, g.win_w, self.allow_all_monitors)
        }

        /// Adopt the patrol bounds (and floor) of `area`.
        fn adopt_area(&mut self, area: super::MonitorArea) {
            let (min_x, max_x) = area.x_range_scaled(self.scale);
            self.min_x = min_x as f64;
            self.max_x = max_x as f64;
            self.floor_y = area.floor_y_scaled(self.scale) as f64;
        }

        fn set_scale(&mut self, new_scale: f32, announce: bool) {
            let old_geom = self.geom();
            let old_cx = self.x + old_geom.win_w as f64 * 0.5;
            let old_air = (self.floor_y - self.y).max(0.0);
            self.scale = clamp_pet_scale(new_scale);
            let new_geom = self.geom();
            if !self.monitors.is_empty() {
                let area = self.area_for(self.x, self.y);
                self.adopt_area(area);
            } else {
                let dy = new_geom.floor_offset - old_geom.floor_offset;
                self.floor_y -= dy;
            }
            self.x = old_cx - new_geom.win_w as f64 * 0.5;
            self.clamp_x();
            self.y = (self.floor_y - old_air).min(self.floor_y);
            if announce {
                self.say(&format!("SIZE {}%", (self.scale * 100.0).round() as i32), 1.4);
            }
        }

        /// Switch monitor mode live (Settings toggle), moving him if needed.
        fn set_allow_all_monitors(&mut self, allow: bool) {
            self.allow_all_monitors = allow;
            self.refresh_monitors(true);
            if self.dragging {
                return;
            }
            let cx = (self.x + WIN_SIZE as f64 * 0.5).round() as i32;
            let cy = (self.y + WIN_SIZE as f64 * 0.5).round() as i32;
            let here = super::monitor_at(&self.monitors, cx, cy).unwrap_or(self.primary);
            let on_primary = self.primary.contains(cx, cy) || here == self.primary;
            let area = if allow { here } else { self.primary };
            self.adopt_area(area);
            if !allow && !on_primary {
                let (nx, ny) = super::clamp_into(area, self.x.round() as i32, self.y.round() as i32, area.floor_y(), false);
                self.x = nx as f64;
                self.y = ny as f64;
            }
            self.clamp_x();
            if self.y > self.floor_y {
                self.y = self.floor_y;
            }
        }

        /// Monitors were unplugged / rearranged or the mode locks him to primary.
        fn reconcile_monitor(&mut self) {
            if self.dragging || self.monitors.is_empty() {
                return;
            }
            let area = self.area_for(self.x, self.y);
            let (min_x, max_x) = area.x_range();
            if !self.allow_all_monitors {
                let cx = (self.x + WIN_SIZE as f64 * 0.5).round() as i32;
                let cy = (self.y + WIN_SIZE as f64 * 0.5).round() as i32;
                if !area.contains(cx, cy) {
                    self.adopt_area(area);
                    let (nx, _) = super::clamp_into(area, self.x.round() as i32, 0, area.floor_y(), false);
                    self.x = nx as f64;
                    self.y = self.floor_y;
                    self.vy = 0.0;
                    return;
                }
            }
            if (self.min_x - min_x as f64).abs() > 0.5 || (self.max_x - max_x as f64).abs() > 0.5
                || (self.floor_y - area.floor_y() as f64).abs() > 0.5
            {
                let was_on_floor = (self.y - self.floor_y).abs() < 1.0;
                self.adopt_area(area);
                if was_on_floor || self.y > self.floor_y {
                    self.y = self.floor_y;
                    self.vy = 0.0;
                }
            }
        }

        fn reset_for_show(&mut self) {
            self.visible = true;
            self.state = AnimState::Idle;
            self.wheel_blend = 0.0;
            self.state_timer = 1.0;
            self.target_x = None;
            self.anim_t = 0.0;
            self.caption.clear();
            self.caption_t = 0.0;
            self.cooldown = 5.0;
            self.dragging = false;
            self.pending_wheel = false;
            self.lean = 0.0;
            self.cursor_near = false;
            self.vy = 0.0;
        }

        fn say(&mut self, text: &str, dur: f64) {
            self.caption = text.to_string();
            self.caption_t = 0.0;
            self.caption_dur = dur.max(0.2);
        }

        fn caption_alpha(&self) -> f64 {
            if self.caption.is_empty() || self.caption_t >= self.caption_dur {
                return 0.0;
            }
            let fin = (self.caption_t / 0.18).min(1.0);
            let fout = ((self.caption_dur - self.caption_t) / 0.35).min(1.0);
            fin.min(fout).clamp(0.0, 1.0)
        }

        fn fx(&self) -> FrameFx {
            FrameFx {
                anim_t: self.anim_t,
                anim_dur: self.anim_dur,
                lean: self.lean,
                air: (self.floor_y - self.y).max(0.0),
                caption: if self.caption_alpha() > 0.0 { self.caption.clone() } else { String::new() },
                caption_alpha: self.caption_alpha(),
                listening: self.listening,
            }
        }

        fn clamp_x(&mut self) {
            if self.max_x < self.min_x {
                self.max_x = self.min_x;
            }
            if !self.x.is_finite() { self.x = self.min_x; }
            self.x = self.x.clamp(self.min_x, self.max_x);
        }

        #[cfg(test)]
        fn is_trick(st: AnimState) -> bool {
            matches!(st, AnimState::WheelWindup | AnimState::WheelRoll | AnimState::WheelBrake | AnimState::Moonwalk
                | AnimState::Levitate | AnimState::Scan | AnimState::Pushups | AnimState::Domino | AnimState::VictoryHop)
        }

        fn begin(&mut self, st: AnimState, dur: f64) {
            self.state = st;
            self.anim_t = 0.0;
            self.anim_dur = dur;
            self.target_x = None;
        }

        fn finish_trick(&mut self) {
            self.state = AnimState::Idle;
            self.target_x = None;
            self.anim_t = 0.0;
            let mut rng = rand::thread_rng();
            self.state_timer = 1.0 + rng.gen_range(0.0..1.2);
            self.cooldown = 11.0 + rng.gen_range(0.0..9.0);
        }

        /// Direction with the most room (toward the middle if near an edge).
        fn roomy_dir(&self) -> f64 {
            let mid = (self.min_x + self.max_x) * 0.5;
            if self.x > mid { -1.0 } else { 1.0 }
        }

        fn start_pinwheel(&mut self) {
            let dir = self.roomy_dir();
            let room = if dir > 0.0 { self.max_x - self.x } else { self.x - self.min_x };
            let dist = 420.0f64.min(room).max(0.0);
            let tx = (self.x + dir * dist).clamp(self.min_x, self.max_x);
            self.facing = if dir >= 0.0 { 1 } else { -1 };
            self.begin(AnimState::WheelWindup, 0.55);
            self.target_x = Some(tx);
            self.pending_wheel = true;
            self.last_trick = Some(AnimState::WheelRoll);
            self.say("ONLINE", 1.6);
        }

        fn start_trick(&mut self, st: AnimState) {
            match st {
                AnimState::WheelRoll | AnimState::WheelWindup => self.start_pinwheel(),
                AnimState::Moonwalk => {
                    // face one way, glide the other way
                    let dir = self.roomy_dir(); // travel direction
                    self.facing = if dir >= 0.0 { -1 } else { 1 };
                    let room = if dir > 0.0 { self.max_x - self.x } else { self.x - self.min_x };
                    let dist = 150.0f64.min(room).max(0.0);
                    self.begin(AnimState::Moonwalk, 3.0);
                    self.target_x = Some((self.x + dir * dist).clamp(self.min_x, self.max_x));
                    self.say("ONLINE", 2.2);
                    self.last_trick = Some(AnimState::Moonwalk);
                }
                AnimState::Levitate => {
                    self.begin(AnimState::Levitate, 3.4);
                    self.say("ZERO-G", 2.6);
                    self.last_trick = Some(AnimState::Levitate);
                }
                AnimState::Scan => {
                    self.begin(AnimState::Scan, 3.8);
                    let mut rng = rand::thread_rng();
                    let m = SCAN_MSGS[rng.gen_range(0..SCAN_MSGS.len())];
                    self.say(m, 3.2);
                    self.last_trick = Some(AnimState::Scan);
                }
                AnimState::Pushups => {
                    self.begin(AnimState::Pushups, 3.4);
                    self.say("HUMOR 75%", 2.6);
                    self.last_trick = Some(AnimState::Pushups);
                }
                AnimState::Domino => {
                    self.begin(AnimState::Domino, 3.0);
                    let name = crate::identity::current_assistant_name().to_ascii_uppercase();
                    self.say(&name, 2.2);
                    self.last_trick = Some(AnimState::Domino);
                }
                AnimState::VictoryHop => {
                    self.begin(AnimState::VictoryHop, 1.9);
                    self.say("LET'S GO", 1.8);
                    self.last_trick = Some(AnimState::VictoryHop);
                }
                AnimState::Wave => {
                    self.begin(AnimState::Wave, 2.4);
                    self.state_timer = 2.4;
                    self.say("HELLO", 1.8);
                }
                _ => {}
            }
        }

        /// Single click / tap: cycle to the next trick.
        fn on_click(&mut self) {
            if matches!(self.state, AnimState::Held) || self.dragging {
                return;
            }
            // cycle order: pinwheel first so the signature move shows up early
            let order = [
                AnimState::WheelRoll, AnimState::Moonwalk, AnimState::Levitate, AnimState::Scan,
                AnimState::Pushups, AnimState::Domino, AnimState::VictoryHop, AnimState::Wave,
            ];
            let st = order[self.click_cycle % order.len()];
            self.click_cycle = self.click_cycle.wrapping_add(1);
            self.start_trick(st);
            self.cooldown = self.cooldown.max(8.0);
        }

        fn pick_autonomous_trick(&mut self) {
            let mut rng = rand::thread_rng();
            if rng.gen_bool(0.22) && self.last_trick != Some(AnimState::WheelRoll) {
                    self.start_pinwheel();
                    return;
                }
            for _ in 0..6 {
                let t = TRICKS[rng.gen_range(0..TRICKS.len())];
                if Some(t) != self.last_trick {
                    self.start_trick(t);
                    return;
                }
            }
            self.start_trick(TRICKS[0]);
        }

        /// Called when the user starts carrying him.
        fn on_drag_start(&mut self) {
            self.dragging = true;
            self.state = AnimState::Held;
            self.target_x = None;
            self.anim_t = 0.0;
            self.anim_dur = 1.0;
            self.vy = 0.0;
            self.say("HEY!", 1.2);
        }

        /// Called after the modal drag loop returns with the final window position.
        fn on_drag_end(&mut self, wx: f64, wy: f64) {
            self.dragging = false;
            self.refresh_monitors(true);
            if !self.monitors.is_empty() {
                // Land on whichever monitor he was dropped on (or the primary
                // monitor when "Allow companion on all monitors" is off).
                let area = self.area_for(wx, wy);
                let was_elsewhere = {
                    let cx = (wx + WIN_SIZE as f64 * 0.5).round() as i32;
                    let cy = (wy + WIN_SIZE as f64 * 0.5).round() as i32;
                    !area.contains(cx, cy)
                };
                self.adopt_area(area);
                if !self.allow_all_monitors && was_elsewhere {
                    let (nx, _) = super::clamp_into(area, wx.round() as i32, 0, area.floor_y(), false);
                    self.x = nx as f64;
                    self.y = self.floor_y;
                    self.vy = 0.0;
                    self.state = AnimState::Drop;
                    self.anim_t = 0.0;
                    self.target_x = None;
                    self.drop_caption = false;
                    self.say("HOME BASE", 1.6);
                    return;
                }
            }
            self.x = wx;
            self.clamp_x();
            // keep him within a sane band above the floor (never lost off-screen)
            self.y = wy.clamp(self.floor_y - 700.0, self.floor_y);
            self.vy = 0.0;
            self.state = AnimState::Drop;
            self.anim_t = 0.0;
            self.anim_dur = 1.0;
            self.target_x = None;
            self.drop_caption = true;
            if self.y >= self.floor_y - 1.0 {
                self.y = self.floor_y;
                self.landing_squash = 0.8;
                self.say(if rand::thread_rng().gen_bool(0.5) { "EASY!" } else { "HUMOR 75%" }, 1.8);
                self.drop_caption = false;
            }
        }
    }

    struct WindowCtx {
        app: AppHandle,
        shared: Arc<Mutex<Shared>>,
        pixmap: tiny_skia::Pixmap,
        hdc_mem: isize,
        hbm: isize,
        old_obj: isize,
        dib_bits: *mut u8,
        dib_w: i32,
        dib_h: i32,
    }

    pub struct PetHandle {
        hwnd: Arc<AtomicIsize>,
        shared: Arc<Mutex<Shared>>,
    }

    impl PetHandle {
        pub fn show_at(&self, x: i32, y: i32, min_x: i32, max_x: i32, allow_all: bool) {
            {
                let mut s = self.shared.lock().unwrap();
                s.allow_all_monitors = allow_all;
                s.refresh_monitors(true);
                s.x = x as f64;
                s.y = y as f64;
                s.floor_y = y as f64;
                s.vy = 0.0;
                s.min_x = min_x as f64;
                s.max_x = max_x as f64;
                s.reset_for_show();
                s.clamp_x();
            }
            for _ in 0..40 {
                let h = self.hwnd.load(Ordering::SeqCst);
                if h != 0 {
                    unsafe { PostMessageW(h, WM_APP_SHOW, 0, 0); }
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
        }

        pub fn set_allow_all_monitors(&self, allow: bool) {
            let mut s = self.shared.lock().unwrap();
            s.set_allow_all_monitors(allow);
        }

        /// Task-complete celebration: victory pose plus the boxed caption.
        /// Returns the robot's head position in screen coordinates so the laser
        /// overlay can fire from it.
        pub fn celebrate(&self, caption: &str, secs: f64) -> Option<(f64, f64)> {
            let mut s = self.shared.lock().unwrap();
            if !s.visible {
                return None;
            }
            if !s.dragging {
                s.begin(AnimState::VictoryHop, secs.max(1.0));
                s.cooldown = s.cooldown.max(secs + 4.0);
            }
            s.say(caption.to_string(), secs);
            let g = s.geom();
            let head_x = s.x + g.win_w as f64 * 0.5;
            let head_y = s.y + 34.0 * (s.scale as f64);
            Some((head_x, head_y))
        }

        /// Task-complete celebration: victory pose plus the boxed caption.
        /// Returns the robot's head position in screen coordinates so the laser
        /// overlay can fire from it.
        pub fn celebrate(&self, caption: &str, secs: f64) -> Option<(f64, f64)> {
            let mut s = self.shared.lock().unwrap();
            if !s.visible {
                return None;
            }
            if !s.dragging {
                s.begin(AnimState::VictoryHop, secs.max(1.0));
                s.cooldown = s.cooldown.max(secs + 4.0);
            }
            s.say(caption.to_string(), secs);
            let g = s.geom();
            let head_x = s.x + g.win_w as f64 * 0.5;
            let head_y = s.y + 34.0 * (s.scale as f64);
            Some((head_x, head_y))
        }

        pub fn set_scale(&self, scale: f32, announce: bool) {
            {
                let mut s = self.shared.lock().unwrap();
                s.set_scale(scale, announce);
            }
            let h = self.hwnd.load(Ordering::SeqCst);
            if h != 0 {
                unsafe { PostMessageW(h, WM_APP_DROP, 0, 0); }
            }
        }

        pub fn hide(&self) {
            {
                let mut s = self.shared.lock().unwrap();
                s.visible = false;
            }
            let h = self.hwnd.load(Ordering::SeqCst);
            if h != 0 {
                unsafe { PostMessageW(h, WM_APP_HIDE, 0, 0); }
            }
        }
    }

    pub fn spawn_native_pet(app: AppHandle, x: i32, y: i32, min_x: i32, max_x: i32, allow_all: bool) -> PetHandle {
        let shared = Arc::new(Mutex::new(Shared::new(x as f64, y as f64, min_x as f64, max_x as f64)));
        shared.lock().unwrap().allow_all_monitors = allow_all;
        let hwnd_arc = Arc::new(AtomicIsize::new(0));

        let hwnd_clone = hwnd_arc.clone();
        let shared_clone = shared.clone();

        std::thread::spawn(move || unsafe {
            let h_inst = GetModuleHandleW(std::ptr::null());
            let cls_name = wide("BarycenterNativePetClass");
            let title = wide("Barycenter Companion");
            let wc = WNDCLASSW {
                style: CS_DBLCLKS,
                lpfn_wnd_proc: wnd_proc,
                cb_cls_extra: 0,
                cb_wnd_extra: 0,
                h_instance: h_inst,
                h_icon: 0,
                h_cursor: LoadCursorW(0, 32512),
                h_br_background: 0,
                lpsz_menu_name: std::ptr::null(),
                lpsz_class_name: cls_name.as_ptr(),
            };
            RegisterClassW(&wc);

            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                cls_name.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                x, y - HEADROOM, WIN_SIZE, WIN_H,
                0, 0, h_inst, std::ptr::null_mut(),
            );
            if hwnd == 0 {
                return;
            }

            let hdc_screen = GetDC(0);
            let hdc_mem = CreateCompatibleDC(hdc_screen);
            let bmi = BITMAPINFO {
                header: BITMAPINFOHEADER {
                    bi_size: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    bi_width: WIN_SIZE,
                    bi_height: -WIN_H,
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

            let ctx = Box::new(WindowCtx {
                app,
                shared: shared_clone,
                pixmap: tiny_skia::Pixmap::new(WIN_SIZE as u32, WIN_H as u32).unwrap(),
                hdc_mem,
                hbm,
                old_obj,
                dib_bits: bits as *mut u8,
                dib_w: WIN_SIZE,
                dib_h: WIN_H,
            });
            SetWindowLongPtrW(hwnd, -21, Box::into_raw(ctx) as isize);
            hwnd_clone.store(hwnd, Ordering::SeqCst);

            let mut msg = std::mem::zeroed::<MSG>();
            while GetMessageW(&mut msg, 0, 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });

        PetHandle { hwnd: hwnd_arc, shared }
    }

    unsafe fn ensure_dib_size(ctx: &mut WindowCtx, w: i32, h: i32) {
        if w <= 0 || h <= 0 || (ctx.dib_w == w && ctx.dib_h == h) {
            return;
        }
        if let Some(pm) = tiny_skia::Pixmap::new(w as u32, h as u32) {
            ctx.pixmap = pm;
        } else {
            return;
        }
        if ctx.hdc_mem == 0 {
            return;
        }
        if ctx.old_obj != 0 {
            SelectObject(ctx.hdc_mem, ctx.old_obj);
        }
        if ctx.hbm != 0 {
            DeleteObject(ctx.hbm);
            ctx.hbm = 0;
        }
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
        let hbm = CreateDIBSection(ctx.hdc_mem, &bmi, DIB_RGB_COLORS, &mut bits, 0, 0);
        if hbm != 0 {
            ctx.old_obj = SelectObject(ctx.hdc_mem, hbm);
            ctx.hbm = hbm;
            ctx.dib_bits = bits as *mut u8;
            ctx.dib_w = w;
            ctx.dib_h = h;
        }
    }

    unsafe fn paint_layered(hwnd: isize, ctx: &mut WindowCtx) {
        let (x, y, scale, geom, t, st, facing, wc, wa, wb, sq, fx) = {
            let s = ctx.shared.lock().unwrap();
            if !s.visible { return; }
            (s.x.round() as i32, s.y.round() as i32, s.scale, s.geom(), s.phase, s.state, s.facing, s.walk_cycle, s.wheel_angle, s.wheel_blend, s.landing_squash, s.fx())
        };

        ensure_dib_size(ctx, geom.win_w, geom.win_h);
        render_barycenter_frame_scaled(&mut ctx.pixmap, scale, t, st, facing, wc, wa, wb, sq, &fx);

        if ctx.hdc_mem == 0 || ctx.hbm == 0 || ctx.dib_bits.is_null() {
            return;
        }
        let src = ctx.pixmap.data();
        let dst = std::slice::from_raw_parts_mut(ctx.dib_bits, src.len());
        for i in (0..src.len()).step_by(4) {
            dst[i]     = src[i + 2];
            dst[i + 1] = src[i + 1];
            dst[i + 2] = src[i];
            dst[i + 3] = src[i + 3];
        }
        let hdc_screen = GetDC(0);
        let pt_dst = POINT { x, y: y - geom.headroom };
        let sz = SIZE { cx: geom.win_w, cy: geom.win_h };
        let pt_src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            blend_op: AC_SRC_OVER,
            blend_flags: 0,
            source_constant_alpha: 255,
            alpha_format: AC_SRC_ALPHA,
        };
        UpdateLayeredWindow(hwnd, hdc_screen, &pt_dst, &sz, ctx.hdc_mem, &pt_src, 0, &blend, ULW_ALPHA);
        ReleaseDC(0, hdc_screen);
    }

    /// Cursor curiosity: called each frame with the cursor position (screen coords).
    fn update_cursor(s: &mut Shared, cx: f64, cy: f64, dt: f64) {
        s.hover_cd = (s.hover_cd - dt).max(0.0);
        let geom = s.geom();
        let pcx = s.x + geom.win_w as f64 * 0.5;
        let pcy = s.y + 100.0 * (s.scale as f64);
        let dx = cx - pcx;
        let dy = cy - pcy;
        let dist = (dx * dx + dy * dy).sqrt();
        let near = dist < 150.0 && !s.dragging;
        let target = if near && dx.abs() > 6.0 { (dx / 90.0).clamp(-1.0, 1.0) } else { 0.0 };
        s.lean += (target - s.lean) * (dt * 6.0).min(1.0);
        if near && !s.cursor_near && s.hover_cd <= 0.0 && matches!(s.state, AnimState::Idle | AnimState::Walk) {
            // friendly hello when the cursor comes to visit
            s.state = AnimState::Wave;
            s.state_timer = 1.6;
            s.target_x = None;
            s.anim_t = 0.0;
            s.say("HEY", 1.4);
            s.hover_cd = 9.0;
        }
        s.cursor_near = near;
    }

    fn step_state(s: &mut Shared, dt: f64) {
        s.phase += dt;
        s.anim_t += dt;
        s.cooldown = (s.cooldown - dt).max(0.0);
        if !s.caption.is_empty() {
            s.caption_t += dt;
            if s.caption_t >= s.caption_dur {
                s.caption.clear();
            }
        }
        s.landing_squash = (s.landing_squash - dt * 3.5).max(0.0);
        s.monitors_checked += dt;
        if s.dragging {
            // Follow the mouse freely; only keep him inside the allowed desktop.
            if !s.monitors.is_empty() {
                let (nx, ny) = super::clamp_drag(&s.monitors, s.primary, s.x.round() as i32, (s.y - HEADROOM as f64).round() as i32, s.allow_all_monitors);
                s.x = nx as f64;
                s.y = ny as f64 + HEADROOM as f64;
            }
        } else {
            s.clamp_x();
        }

        if s.state == AnimState::Held || s.dragging {
            // Follow the mouse while carried; no physics.
            s.wheel_blend = (s.wheel_blend - dt * 4.0).max(0.0);
            return;
        }

        // gravity (drop / toss)
        if s.y < s.floor_y - 0.5 {
            s.vy += 1500.0 * dt;
            s.y += s.vy * dt;
            if s.y >= s.floor_y {
                let impact = s.vy;
                s.y = s.floor_y;
                s.vy = if impact > 520.0 { -impact * 0.28 } else { 0.0 }; // little bounce
                s.landing_squash = (0.45 + impact / 1400.0).min(1.0);
                if s.vy == 0.0 && s.state == AnimState::Drop && s.drop_caption {
                    s.say(if rand::thread_rng().gen_bool(0.5) { "EASY!" } else { "HUMOR 75%" }, 1.8);
                    s.drop_caption = false;
                    s.anim_t = 0.0;
                }
            }
        } else if s.vy < 0.0 {
            // bouncing upward
            s.vy += 1500.0 * dt;
            s.y += s.vy * dt;
        } else {
            s.y = s.floor_y;
            s.vy = 0.0;
        }
        let airborne = s.y < s.floor_y - 0.5 || s.vy < 0.0;

        match s.state {
            AnimState::Drop => {
                s.wheel_blend = (s.wheel_blend - dt * 4.0).max(0.0);
                if !airborne && s.anim_t > 0.9 {
                    s.finish_trick();
                    s.cooldown = s.cooldown.max(6.0);
                }
                // safety: never get stuck
                if s.anim_t > 6.0 {
                    s.y = s.floor_y;
                    s.vy = 0.0;
                    s.finish_trick();
                }
            }
            AnimState::WheelWindup => {
                s.wheel_blend = (s.wheel_blend + dt * 2.2).min(1.0);
                s.wheel_angle = (s.wheel_angle + (s.facing as f64) * 260.0 * dt * s.anim_t) % 360.0;
                if s.anim_t >= s.anim_dur {
                    s.state = AnimState::WheelRoll;
                    s.anim_t = 0.0;
                    s.landing_squash = 0.0;
                }
            }
            AnimState::WheelRoll => {
                s.wheel_blend = (s.wheel_blend + dt * 4.5).min(1.0);
                let speed = 330.0 * (0.45 + 0.55 * s.wheel_blend);
                s.wheel_angle = (s.wheel_angle + (s.facing as f64) * speed * dt * 1.45) % 360.0;
                let tx = s.target_x.unwrap_or(s.x).clamp(s.min_x, s.max_x);
                let dx = tx - s.x;
                if dx.abs() <= speed * dt + 2.0 || s.anim_t > 5.0 {
                    s.x = tx;
                    s.target_x = None;
                    s.state = AnimState::WheelBrake;
                    s.anim_t = 0.0;
                    s.anim_dur = 0.6;
                    s.landing_squash = 0.6;
                } else {
                    s.facing = if dx >= 0.0 { 1 } else { -1 };
                    s.x += dx.signum() * speed * dt;
                }
            }
            AnimState::WheelBrake => {
                s.wheel_blend = (s.wheel_blend - dt * 5.0).max(0.0);
                if s.anim_t >= s.anim_dur {
                    s.wheel_blend = 0.0;
                    s.finish_trick();
                }
            }
            AnimState::Walk => {
                s.wheel_blend = (s.wheel_blend - dt * 4.5).max(0.0);
                let speed = 72.0;
                s.walk_cycle += dt * 5.6;
                let tx = s.target_x.unwrap_or(s.x);
                let dx = tx - s.x;
                if s.target_x.is_none() || dx.abs() <= speed * dt + 1.5 {
                    s.x = tx;
                    s.target_x = None;
                    s.state = AnimState::Idle;
                    s.state_timer = 1.2 + rand::thread_rng().gen_range(0.0..1.8);
                } else {
                    s.facing = if dx >= 0.0 { 1 } else { -1 };
                    s.x += dx.signum() * speed * dt;
                }
            }
            AnimState::Moonwalk => {
                s.wheel_blend = (s.wheel_blend - dt * 4.5).max(0.0);
                if let Some(tx) = s.target_x {
                    let dx = tx - s.x;
                    let speed = 52.0;
                    if dx.abs() <= speed * dt + 1.0 {
                        s.x = tx;
                        s.target_x = None;
                    } else {
                        s.x += dx.signum() * speed * dt;
                    }
                }
                if s.anim_t >= s.anim_dur {
                    s.finish_trick();
                }
            }
            AnimState::Levitate | AnimState::Scan | AnimState::Pushups | AnimState::Domino | AnimState::VictoryHop => {
                s.wheel_blend = (s.wheel_blend - dt * 4.5).max(0.0);
                if s.state == AnimState::VictoryHop {
                    // tiny squash between hops
                    let p = (s.anim_t / s.anim_dur * 3.0).fract();
                    if p < 0.08 && s.anim_t > 0.2 {
                        s.landing_squash = s.landing_squash.max(0.35);
                    }
                }
                if s.anim_t >= s.anim_dur {
                    if s.state == AnimState::Levitate || s.state == AnimState::VictoryHop {
                        s.landing_squash = 0.7;
                    }
                    s.finish_trick();
                }
            }
            AnimState::Idle | AnimState::Wave => {
                s.wheel_blend = (s.wheel_blend - dt * 4.0).max(0.0);
                s.state_timer -= dt;
                if s.state_timer <= 0.0 {
                    let mut rng = rand::thread_rng();
                    if s.cooldown <= 0.0 && rng.gen_bool(0.34) {
                        s.pick_autonomous_trick();
                        s.clamp_x();
                        return;
                    }
                    let r: f64 = rng.gen();
                    if r < 0.68 {
                        let span = ((s.max_x - s.min_x) * 0.25).clamp(110.0, 320.0);
                        let dir = if s.x < s.min_x + 140.0 {
                            1.0
                        } else if s.x > s.max_x - 140.0 {
                            -1.0
                        } else if rng.gen_bool(0.5) {
                            1.0
                        } else {
                            -1.0
                        };
                        let tx = (s.x + dir * (80.0 + rng.gen_range(0.0..span))).clamp(s.min_x, s.max_x);
                        s.target_x = Some(tx);
                        s.facing = if tx >= s.x { 1 } else { -1 };
                        s.state = AnimState::Walk;
                        s.state_timer = 4.5;
                    } else if r < 0.84 {
                        s.state = AnimState::Wave;
                        s.target_x = None;
                        s.state_timer = 2.0;
                    } else {
                        s.state = AnimState::Idle;
                        s.target_x = None;
                        s.state_timer = 1.2 + rng.gen_range(0.0..1.4);
                    }
                }
            }
            AnimState::Held => {}
        }
        s.clamp_x();
        if !s.y.is_finite() { s.y = s.floor_y; s.vy = 0.0; }
    }

    /// Runs the native modal caption-drag loop on a helper thread so the window
    /// procedure stays responsive (frames keep animating while Barycenter is carried).
    unsafe fn begin_drag(hwnd: isize, shared: &Arc<Mutex<Shared>>) {
        {
            let mut s = shared.lock().unwrap();
            if s.dragging { return; }
            s.on_drag_start();
        }
        let sh = shared.clone();
        std::thread::spawn(move || {
            ReleaseCapture();
            SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION, 0);
            // Modal loop returned: either the button was released, or (defensively)
            // wait until it is physically up.
            for _ in 0..400 {
                if GetAsyncKeyState(VK_LBUTTON) >= 0 { break; }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            let mut rc = [0i32; 4];
            let ok = GetWindowRect(hwnd, &mut rc) != 0;
            {
                let mut s = sh.lock().unwrap();
                if s.dragging {
                    if ok {
                        s.on_drag_end(rc[0] as f64, (rc[1] + HEADROOM) as f64);
                    } else {
                        s.dragging = false;
                        s.state = AnimState::Drop;
                    }
                }
            }
            PostMessageW(hwnd, WM_APP_DROP, 0, 0);
        });
    }

    unsafe extern "system" fn wnd_proc(hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize {
        let ptr = GetWindowLongPtrW(hwnd, -21) as *mut WindowCtx;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let ctx = &mut *ptr;
        match msg {
            WM_APP_SHOW => {
                let (px, py) = {
                    let s = ctx.shared.lock().unwrap();
                    (s.x.round() as i32, s.y.round() as i32)
                };
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                SetWindowPos(hwnd, HWND_TOPMOST, px, py - HEADROOM, WIN_SIZE, WIN_H, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                SetTimer(hwnd, TIMER_FRAME, 25, 0);
                paint_layered(hwnd, ctx);
                0
            }
            WM_APP_HIDE => {
                KillTimer(hwnd, TIMER_FRAME);
                KillTimer(hwnd, TIMER_CLICK);
                ShowWindow(hwnd, SW_HIDE);
                0
            }
            WM_TIMER => {
                if wp == TIMER_CLICK {
                    KillTimer(hwnd, TIMER_CLICK);
                    let vis = ctx.shared.lock().unwrap().visible;
                    if vis {
                        PostMessageW(hwnd, WM_APP_CLICK, 0, 0);
                    }
                    return 0;
                }
                let vis = {
                    let mut s = ctx.shared.lock().unwrap();
                    if s.visible {
                        let hf_on = crate::handsfree::get_status().enabled;
                        if hf_on != s.listening {
                            s.listening = hf_on;
                        }
                        s.refresh_monitors(false);
                        s.reconcile_monitor();
                        if s.dragging {
                            let mut rc = [0i32; 4];
                            if GetWindowRect(hwnd, &mut rc) != 0 {
                                s.x = rc[0] as f64;
                                s.y = rc[1] as f64 + HEADROOM as f64;
                            }
                        }
                        let mut pt = POINT { x: 0, y: 0 };
                        if GetCursorPos(&mut pt) != 0 {
                            update_cursor(&mut s, pt.x as f64, pt.y as f64, DT);
                        }
                        step_state(&mut s, DT);
                    }
                    s.visible
                };
                if vis {
                    paint_layered(hwnd, ctx);
                }
                0
            }
            WM_APP_CLICK => {
                let vis = ctx.shared.lock().unwrap().visible;
                if vis {
                    let next = !crate::handsfree::get_status().enabled;
                    let st = crate::handsfree::set_enabled(&ctx.app, next);
                    let mut s = ctx.shared.lock().unwrap();
                    s.listening = st.enabled;
                    s.say(if st.enabled { "LISTENING ON" } else { "LISTENING OFF" }, 2.0);
                }
                paint_layered(hwnd, ctx);
                0
            }
            WM_APP_PINWHEEL => {
                {
                    let mut s = ctx.shared.lock().unwrap();
                    if s.visible && !s.dragging { s.start_pinwheel(); }
                }
                0
            }
            WM_APP_NEXT => {
                {
                    let mut s = ctx.shared.lock().unwrap();
                    if s.visible && !s.dragging { s.on_click(); }
                }
                0
            }
            WM_APP_DROP => {
                paint_layered(hwnd, ctx);
                0
            }
            WM_MOUSEMOVE => {
                let start_drag = {
                    let s = ctx.shared.lock().unwrap();
                    if s.pressed && !s.dragging {
                        let mut pt = POINT { x: 0, y: 0 };
                        GetCursorPos(&mut pt);
                        (pt.x - s.press_x).abs() + (pt.y - s.press_y).abs() > 6
                    } else {
                        false
                    }
                };
                if start_drag {
                    ctx.shared.lock().unwrap().pressed = false;
                    ReleaseCapture();
                    begin_drag(hwnd, &ctx.shared);
                    return 0;
                }
                let need = {
                    let mut s = ctx.shared.lock().unwrap();
                    let n = !s.mouse_inside;
                    s.mouse_inside = true;
                    n
                };
                if need {
                    let mut tme = TRACKMOUSEEVENT { cb_size: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dw_flags: TME_LEAVE, hwnd_track: hwnd, dw_hover_time: 0 };
                    TrackMouseEvent(&mut tme);
                }
                0
            }
            WM_MOUSELEAVE => {
                ctx.shared.lock().unwrap().mouse_inside = false;
                0
            }
            WM_LBUTTONDOWN => {
                KillTimer(hwnd, TIMER_CLICK);
                let mut pt = POINT { x: 0, y: 0 };
                GetCursorPos(&mut pt);
                {
                    let mut s = ctx.shared.lock().unwrap();
                    s.press_x = pt.x;
                    s.press_y = pt.y;
                }
                {
                    let mut s = ctx.shared.lock().unwrap();
                    s.pressed = true;
                }
                SetCapture(hwnd);
                0
            }
            WM_LBUTTONUP => {
                let (was_pressed, drag) = {
                    let mut s = ctx.shared.lock().unwrap();
                    let p = s.pressed;
                    s.pressed = false;
                    (p, s.dragging)
                };
                ReleaseCapture();
                if was_pressed && !drag {
                    let dct = GetDoubleClickTime().clamp(150, 900);
                    SetTimer(hwnd, TIMER_CLICK, dct, 0);
                }
                0
            }
            WM_LBUTTONDBLCLK => {
                // Always restores immediately; cancel any pending single-click trick.
                KillTimer(hwnd, TIMER_CLICK);
                let app = ctx.app.clone();
                let st = app.state::<crate::AppState>();
                let _ = crate::pet::restore_from_pet(&app, &st.pet);
                0
            }
            WM_RBUTTONUP => {
                let mut pt = POINT { x: 0, y: 0 };
                GetCursorPos(&mut pt);
                let name = crate::identity::current_assistant_name();
                let menu = CreatePopupMenu();
                AppendMenuW(menu, MF_STRING, 1, wide(&format!("Restore {}", name)).as_ptr());
                AppendMenuW(menu, MF_STRING, 2, wide("Wave Hello").as_ptr());
                AppendMenuW(menu, MF_STRING, 3, wide("Pinwheel Roll").as_ptr());
                AppendMenuW(menu, MF_STRING, 5, wide("Do a trick").as_ptr());
                AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                let speaker_now = crate::aec::is_speaker_mode();
                AppendMenuW(
                    menu,
                    MF_STRING | if speaker_now { MF_CHECKED } else { 0 },
                    6,
                    wide("Speaker Mode (Echo Guard)").as_ptr(),
                );
                let size_menu = CreatePopupMenu();
                let cur_scale = ctx.shared.lock().unwrap().scale;
                for (id, label, val) in [
                    (11usize, "Small (70%)", 0.70f32),
                    (12usize, "Normal (100%)", 1.00f32),
                    (13usize, "Large (140%)", 1.40f32),
                    (14usize, "Giant (180%)", 1.80f32),
                ] {
                    let checked = if (cur_scale - val).abs() < 0.06 { MF_CHECKED } else { 0 };
                    AppendMenuW(size_menu, MF_STRING | checked, id, wide(label).as_ptr());
                }
                AppendMenuW(menu, MF_POPUP, size_menu as usize, wide("Size").as_ptr());
                AppendMenuW(menu, MF_STRING, 15, wide("Test laser show").as_ptr());
                AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                AppendMenuW(menu, MF_STRING, 4, wide(&format!("Quit {}", name)).as_ptr());
                SetForegroundWindow(hwnd);
                let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, pt.x, pt.y, 0, hwnd, std::ptr::null());
                DestroyMenu(menu);
                match cmd {
                    1 => {
                        let app = ctx.app.clone();
                        let st = app.state::<crate::AppState>();
                        let _ = crate::pet::restore_from_pet(&app, &st.pet);
                    }
                    2 => {
                        let mut s = ctx.shared.lock().unwrap();
                        s.start_trick(AnimState::Wave);
                    }
                    3 => {
                        let mut s = ctx.shared.lock().unwrap();
                        if !s.dragging { s.start_pinwheel(); }
                    }
                    5 => {
                        let mut s = ctx.shared.lock().unwrap();
                        if !s.dragging { s.on_click(); }
                    }
                    6 => {
                        let mut cur = crate::aec::get_audio_mode();
                        cur.speaker_mode = !cur.speaker_mode;
                        if let Ok(saved) = crate::aec::set_audio_mode(&crate::data_dir(), cur) {
                            let _ = ctx.app.emit("audio-mode-changed", &saved);
                            let mut s = ctx.shared.lock().unwrap();
                            s.say(if saved.speaker_mode { "SPEAKER MODE ON" } else { "SPEAKER MODE OFF" }, 1.8);
                        }
                        paint_layered(hwnd, ctx);
                    }
                    15 => {
                        let app = ctx.app.clone();
                        crate::laser_show::test_show(&app);
                    }
                    11..=14 => {
                        let new_scale = match cmd {
                            11 => 0.70,
                            12 => 1.00,
                            13 => 1.40,
                            _ => 1.80,
                        };
                        let app = ctx.app.clone();
                        let st = app.state::<crate::AppState>();
                        let applied = crate::pet::apply_pet_scale(&app, &st.pet, new_scale, true);
                        let allow_all = st.pet.allow_all_monitors.load(Ordering::SeqCst);
                        let _ = crate::pet::save_pet_settings(
                            &crate::data_dir(),
                            &crate::pet::PetSettings {
                                pet_allow_all_monitors: allow_all,
                                pet_scale: applied,
                            },
                        );
                        paint_layered(hwnd, ctx);
                    }
                    4 => {
                        crate::ALLOW_EXIT.store(true, Ordering::SeqCst);
                        ctx.app.exit(0);
                    }
                    _ => {}
                }
                0
            }
            WM_MOUSEWHEEL => {
                if (wp & MK_CONTROL) != 0 {
                    let delta = ((wp >> 16) as u16) as i16;
                    let step = if delta > 0 { 0.10f32 } else { -0.10f32 };
                    let app = ctx.app.clone();
                    let st = app.state::<crate::AppState>();
                    let next = clamp_pet_scale(st.pet.scale() + step);
                    let applied = crate::pet::apply_pet_scale(&app, &st.pet, next, true);
                    let allow_all = st.pet.allow_all_monitors.load(Ordering::SeqCst);
                    let _ = crate::pet::save_pet_settings(
                        &crate::data_dir(),
                        &crate::pet::PetSettings {
                            pet_allow_all_monitors: allow_all,
                            pet_scale: applied,
                        },
                    );
                    paint_layered(hwnd, ctx);
                    return 0;
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_DESTROY => {
                KillTimer(hwnd, TIMER_FRAME);
                KillTimer(hwnd, TIMER_CLICK);
                if ctx.hdc_mem != 0 {
                    if ctx.old_obj != 0 { SelectObject(ctx.hdc_mem, ctx.old_obj); }
                    if ctx.hbm != 0 { DeleteObject(ctx.hbm); }
                    DeleteDC(ctx.hdc_mem);
                }
                SetWindowLongPtrW(hwnd, -21, 0);
                drop(Box::from_raw(ptr));
                0
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn mk() -> Shared {
            let mut s = Shared::new(1000.0, 500.0, 12.0, 2364.0);
            s.visible = true;
            s.cooldown = 0.0;
            s
        }

        fn run(s: &mut Shared, secs: f64) {
            let n = (secs / DT).ceil() as usize;
            for _ in 0..n {
                step_state(s, DT);
                assert!(s.x >= s.min_x - 0.01 && s.x <= s.max_x + 0.01, "x escaped bounds: {} state {:?}", s.x, s.state);
                assert!(s.y <= s.floor_y + 0.01 && s.y >= s.floor_y - 701.0, "y escaped: {}", s.y);
                assert!(s.x.is_finite() && s.y.is_finite());
                let fx = s.fx();
                assert!((0.0..=1.0).contains(&fx.caption_alpha));
            }
        }

        fn settle(s: &mut Shared, max_secs: f64) -> bool {
            let n = (max_secs / DT) as usize;
            for _ in 0..n {
                step_state(s, DT);
                if matches!(s.state, AnimState::Idle | AnimState::Walk | AnimState::Wave) {
                    return true;
                }
            }
            false
        }

        #[test]
        fn every_trick_completes_and_returns_to_strolling() {
            let all = [
                AnimState::WheelRoll, AnimState::Moonwalk, AnimState::Levitate, AnimState::Scan,
                AnimState::Pushups, AnimState::Domino, AnimState::VictoryHop, AnimState::Wave,
            ];
            for start_x in [12.0, 60.0, 1000.0, 2300.0, 2364.0] {
                for tr in all {
                    let mut s = mk();
                    s.x = start_x;
                    s.start_trick(tr);
                    assert!(settle(&mut s, 9.0), "trick {:?} from x={} did not finish (state {:?})", tr, start_x, s.state);
                    assert!(s.wheel_blend <= 1.0 && s.wheel_blend >= 0.0);
                    run(&mut s, 3.0);
                }
            }
        }

        #[test]
        fn click_cycles_through_all_tricks() {
            let mut s = mk();
            let mut seen = Vec::new();
            for _ in 0..8 {
                s.on_click();
                seen.push(s.state);
                assert!(settle(&mut s, 9.0));
            }
            for tr in [AnimState::Moonwalk, AnimState::Levitate, AnimState::Scan, AnimState::Pushups, AnimState::Domino, AnimState::VictoryHop] {
                assert!(seen.contains(&tr), "click cycle missing {:?}", tr);
            }
            assert!(seen.contains(&AnimState::WheelWindup));
        }

        #[test]
        fn pinwheel_sprint_travels_and_brakes() {
            let mut s = mk();
            s.x = 400.0;
            let x0 = s.x;
            s.start_pinwheel();
            assert_eq!(s.state, AnimState::WheelWindup);
            let mut saw_roll = false;
            let mut saw_brake = false;
            for _ in 0..400 {
                step_state(&mut s, DT);
                saw_roll |= s.state == AnimState::WheelRoll;
                saw_brake |= s.state == AnimState::WheelBrake;
                if matches!(s.state, AnimState::Idle) && saw_brake { break; }
            }
            assert!(saw_roll && saw_brake);
            assert!((s.x - x0).abs() > 100.0, "pinwheel should zip across the taskbar");
            assert_eq!(s.wheel_blend, 0.0);
        }

        #[test]
        fn drag_and_drop_falls_back_to_floor_with_caption() {
            let mut s = mk();
            s.on_drag_start();
            assert_eq!(s.state, AnimState::Held);
            run(&mut s, 1.0);
            assert_eq!(s.state, AnimState::Held);
            // dropped from 300px above the taskbar, far to the right of bounds
            s.on_drag_end(5000.0, 200.0);
            assert_eq!(s.state, AnimState::Drop);
            assert!(s.x <= s.max_x);
            let mut landed = false;
            for _ in 0..300 {
                step_state(&mut s, DT);
                if s.y >= s.floor_y - 0.01 && s.landing_squash > 0.0 { landed = true; }
                if landed && !s.caption.is_empty() { break; }
            }
            assert!(landed);
            assert!(s.caption == "EASY!" || s.caption == "HUMOR 75%");
            assert!(settle(&mut s, 8.0));
            assert!((s.y - s.floor_y).abs() < 0.01);
        }

        #[test]
        fn drop_below_floor_is_clamped() {
            let mut s = mk();
            s.on_drag_start();
            s.on_drag_end(-900.0, 900.0);
            assert_eq!(s.x, s.min_x);
            assert_eq!(s.y, s.floor_y);
            assert!(settle(&mut s, 6.0));
        }

        #[test]
        fn long_autonomous_run_stays_in_bounds_and_does_tricks() {
            let mut s = mk();
            s.min_x = 12.0;
            s.max_x = 900.0;
            s.x = 300.0;
            let mut tricks = std::collections::HashSet::new();
            for _ in 0..(40 * 60 * 5) {
                step_state(&mut s, DT);
                if Shared::is_trick(s.state) {
                    tricks.insert(format!("{:?}", s.state));
                }
                assert!(s.x >= s.min_x && s.x <= s.max_x);
                assert!(s.state_timer < 10.0);
            }
            assert!(tricks.len() >= 3, "expected several distinct tricks, got {:?}", tricks);
        }

        #[test]
        fn cursor_curiosity_leans_and_waves_with_cooldown() {
            let mut s = mk();
            s.state = AnimState::Idle;
            s.state_timer = 100.0;
            let pcx = s.x + 92.0;
            for _ in 0..40 {
                let cy = s.y + 100.0;
                update_cursor(&mut s, pcx + 80.0, cy, DT);
            }
            assert!(s.lean > 0.5, "should lean toward cursor on the right, lean={}", s.lean);
            assert_eq!(s.state, AnimState::Wave);
            // far away: relax
            s.state = AnimState::Idle;
            for _ in 0..80 {
                let cy = s.y + 100.0;
                update_cursor(&mut s, pcx + 900.0, cy, DT);
            }
            assert!(s.lean.abs() < 0.05);
        }

        #[test]
        fn captions_fade_in_and_out() {
            let mut s = mk();
            assert_eq!(s.caption_alpha(), 0.0);
            s.say("EASY!", 2.0);
            s.caption_t = 1.0;
            assert!(s.caption_alpha() > 0.9);
            s.caption_t = 1.95;
            assert!(s.caption_alpha() < 0.2);
            s.caption_t = 2.5;
            step_state(&mut s, DT);
            assert!(s.caption.is_empty());
        }

        #[test]
        fn renderer_draws_every_state_without_panic() {
            let mut pm = tiny_skia::Pixmap::new(184, 184).unwrap();
            let states = [
                AnimState::Idle, AnimState::Walk, AnimState::Wave, AnimState::WheelRoll, AnimState::WheelWindup,
                AnimState::WheelBrake, AnimState::Moonwalk, AnimState::Levitate, AnimState::Scan, AnimState::Pushups,
                AnimState::Domino, AnimState::VictoryHop, AnimState::Held, AnimState::Drop,
            ];
            for st in states {
                for i in 0..40 {
                    let fx = FrameFx { anim_t: i as f64 * 0.1, anim_dur: 3.0, lean: 0.5, air: 20.0, caption: "SYSTEMS NOMINAL".to_string(), caption_alpha: 1.0, listening: true };
                    render_barycenter_frame(&mut pm, i as f64 * 0.1, st, if i % 2 == 0 { 1 } else { -1 }, i as f64 * 0.3, i as f64 * 9.0, if st == AnimState::WheelRoll { 1.0 } else { 0.0 }, 0.3, &fx);
                }
            }
            let opaque = pm.pixels().iter().filter(|p| p.alpha() > 0).count();
            assert!(opaque > 500);
        }

        #[test]
        fn glyph_font_covers_caption_characters() {
            for m in SCAN_MSGS.iter().chain(["ONLINE", "ZERO-G", "HELLO", "HEY!", "EASY!", "HEY", "LISTENING ON", "LISTENING OFF"].iter()) {
                for c in m.chars() {
                    if c != ' ' {
                        assert!(glyph(c) != [0; 5], "missing glyph {:?}", c);
                    }
                }
            }
        }

    }
}

// ---------------------------------------------------------------------------
// Multi-monitor geometry (shared by the Windows native companion and the
// macOS / Linux overlay companion window). Pure functions so the behaviour can
// be unit-tested on every platform.
// ---------------------------------------------------------------------------

/// Companion window width in physical pixels.
pub const PET_W: i32 = 184;
/// Overlay companion window height (macOS / Linux) in physical pixels.
#[cfg_attr(windows, allow(dead_code))]
pub const PET_OVERLAY_H: i32 = 210;
/// Horizontal inset kept between the companion and a monitor edge.
pub const PET_EDGE: i32 = 12;
/// Distance from the work-area bottom to the companion's floor line (native pet).
pub const PET_FLOOR_OFFSET: i32 = 160;

/// A monitor work area (taskbar / menu bar / dock excluded) in physical pixels.
/// `x` / `y` may be negative for monitors placed left of or above the primary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorArea {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl MonitorArea {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
    pub fn right(&self) -> i32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }
    /// Squared distance from a point to this rectangle (0 when inside).
    fn dist2(&self, px: i32, py: i32) -> i64 {
        let dx = if px < self.x {
            (self.x - px) as i64
        } else if px >= self.right() {
            (px - self.right() + 1) as i64
        } else {
            0
        };
        let dy = if py < self.y {
            (self.y - py) as i64
        } else if py >= self.bottom() {
            (py - self.bottom() + 1) as i64
        } else {
            0
        };
        dx * dx + dy * dy
    }
    /// Smallest and largest companion `x` (left edge) that keep it on this monitor.
    pub fn x_range(&self) -> (i32, i32) {
        let min_x = self.x + PET_EDGE;
        let max_x = (self.right() - PET_W - PET_EDGE).max(min_x);
        (min_x, max_x)
    }
    /// Smallest and largest companion `x` at a given scale.
    pub fn x_range_scaled(&self, scale: f32) -> (i32, i32) {
        let g = scaled_pet_geometry(scale);
        let min_x = self.x + PET_EDGE;
        let max_x = (self.right() - g.win_w - PET_EDGE).max(min_x);
        (min_x, max_x)
    }
    /// Floor line for the native Windows companion on this monitor.
    pub fn floor_y(&self) -> i32 {
        self.bottom() - PET_FLOOR_OFFSET
    }
    /// Scaled floor line so feet stay grounded at any scale.
    pub fn floor_y_scaled(&self, scale: f32) -> i32 {
        let g = scaled_pet_geometry(scale);
        self.bottom() - g.floor_offset.round() as i32
    }
}

/// Bounding box of every monitor (the virtual desktop).
pub fn virtual_bounds(monitors: &[MonitorArea]) -> Option<MonitorArea> {
    let first = *monitors.first()?;
    let (mut l, mut t, mut r, mut b) = (first.x, first.y, first.right(), first.bottom());
    for m in &monitors[1..] {
        l = l.min(m.x);
        t = t.min(m.y);
        r = r.max(m.right());
        b = b.max(m.bottom());
    }
    Some(MonitorArea::new(l, t, r - l, b - t))
}

/// Monitor whose work area contains the point, else the nearest monitor.
pub fn monitor_at(monitors: &[MonitorArea], px: i32, py: i32) -> Option<MonitorArea> {
    if let Some(m) = monitors.iter().find(|m| m.contains(px, py)) {
        return Some(*m);
    }
    monitors.iter().copied().min_by_key(|m| m.dist2(px, py))
}

#[cfg_attr(not(windows), allow(dead_code))]
/// The monitor the companion should live and patrol on.
///
/// * `allow_all == true`: the monitor under the companion's centre (nearest if it
///   sits in a gap), so it lands and patrols wherever it was dropped.
/// * `allow_all == false`: always the primary monitor.
pub fn patrol_monitor(
    monitors: &[MonitorArea],
    primary: MonitorArea,
    pet_x: i32,
    pet_y: i32,
    pet_h: i32,
    allow_all: bool,
) -> MonitorArea {
    if !allow_all {
        return primary;
    }
    monitor_at(monitors, pet_x + PET_W / 2, pet_y + pet_h / 2).unwrap_or(primary)
}

/// Clamp a companion position into `area`. `floor_y` is the lowest allowed `y`.
/// When `keep_y` is false the companion is placed on the floor line.
pub fn clamp_into(area: MonitorArea, x: i32, y: i32, floor_y: i32, keep_y: bool) -> (i32, i32) {
    let (min_x, max_x) = area.x_range();
    let nx = x.clamp(min_x, max_x);
    let ny = if keep_y { y.clamp(area.y.min(floor_y), floor_y) } else { floor_y };
    (nx, ny)
}

/// While carried, keep the companion inside the virtual desktop (all monitors)
/// or inside the primary monitor when multi-monitor movement is off.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn clamp_drag(monitors: &[MonitorArea], primary: MonitorArea, x: i32, y: i32, allow_all: bool) -> (i32, i32) {
    let area = if allow_all {
        virtual_bounds(monitors).unwrap_or(primary)
    } else {
        primary
    };
    let min_x = area.x;
    let max_x = (area.right() - PET_W).max(min_x);
    let min_y = area.y;
    let max_y = area.bottom().max(min_y);
    (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
}

/// Decide where the overlay companion window (macOS / Linux) should be after a
/// drag or a settings change. Returns `Some((x, y))` when it must be moved.
///
/// * all monitors allowed: only rescue it if it is outside every monitor.
/// * locked to primary: move it back onto the primary monitor if it left.
#[cfg_attr(windows, allow(dead_code))]
pub fn overlay_correction(
    monitors: &[MonitorArea],
    primary: MonitorArea,
    x: i32,
    y: i32,
    allow_all: bool,
) -> Option<(i32, i32)> {
    let cx = x + PET_W / 2;
    let cy = y + PET_OVERLAY_H / 2;
    if allow_all {
        let inside = monitors.iter().any(|m| m.contains(cx, cy));
        if inside || monitors.is_empty() {
            return None;
        }
        let target = monitor_at(monitors, cx, cy).unwrap_or(primary);
        return Some(clamp_into(target, x, y, target.floor_y(), true));
    }
    if primary.contains(cx, cy) {
        // Fully on the primary monitor horizontally too?
        let (min_x, max_x) = primary.x_range();
        if x >= min_x && x <= max_x && y >= primary.y && y <= primary.floor_y() {
            return None;
        }
        return Some(clamp_into(primary, x, y, primary.floor_y(), true));
    }
    Some(clamp_into(primary, x, y, primary.floor_y(), false))
}

// ---------------------------------------------------------------------------
// Persisted companion settings (pet_settings.json in the Barycenter data dir).
// ---------------------------------------------------------------------------

fn default_true() -> bool {
    true
}

fn default_pet_scale() -> f32 {
    PET_SCALE_DEFAULT
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PetSettings {
    /// Let the floating companion be dragged onto, and patrol, every monitor.
    /// Off locks it to the primary monitor.
    #[serde(default = "default_true")]
    pub pet_allow_all_monitors: bool,
    /// Companion scale multiplier (0.50..=2.00, default 1.00).
    #[serde(default = "default_pet_scale")]
    pub pet_scale: f32,
}

impl Default for PetSettings {
    fn default() -> Self {
        Self {
            pet_allow_all_monitors: true,
            pet_scale: PET_SCALE_DEFAULT,
        }
    }
}

fn settings_path(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("pet_settings.json")
}

pub fn parse_pet_settings(json: &str) -> PetSettings {
    let mut s = serde_json::from_str::<PetSettings>(json).unwrap_or_default();
    s.pet_scale = clamp_pet_scale(s.pet_scale);
    s
}

pub fn load_pet_settings(data_dir: &std::path::Path) -> PetSettings {
    std::fs::read_to_string(settings_path(data_dir))
        .map(|s| parse_pet_settings(&s))
        .unwrap_or_default()
}

pub fn save_pet_settings(data_dir: &std::path::Path, settings: &PetSettings) -> Result<(), String> {
    let _ = std::fs::create_dir_all(data_dir);
    let normalized = PetSettings {
        pet_allow_all_monitors: settings.pet_allow_all_monitors,
        pet_scale: clamp_pet_scale(settings.pet_scale),
    };
    let json = serde_json::to_string_pretty(&normalized).map_err(|e| e.to_string())?;
    std::fs::write(settings_path(data_dir), json).map_err(|e| e.to_string())
}

/// Apply a new companion scale immediately on Windows (native Win32) or macOS/Linux (WebView).
pub fn apply_pet_scale(app: &AppHandle, state: &PetState, scale: f32, announce: bool) -> f32 {
    let clamped = state.set_scale_atomic(scale);
    #[cfg(windows)]
    {
        if let Some(ref h) = *state.native.lock().unwrap_or_else(|e| e.into_inner()) {
            h.set_scale(clamped, announce);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = announce;
        if let Some(win) = app.get_webview_window("pet") {
            let geom = scaled_pet_geometry(clamped);
            size_overlay_pet_window(&win, &geom);
        }
    }
    let _ = app.emit("pet-scale-changed", clamped);
    clamped
}

/// Collect monitor work areas through Tauri (physical pixels).
pub fn tauri_monitors(app: &AppHandle) -> (Vec<MonitorArea>, Option<MonitorArea>) {
    let to_area = |m: &tauri::Monitor| {
        let wa = m.work_area();
        MonitorArea::new(wa.position.x, wa.position.y, wa.size.width as i32, wa.size.height as i32)
    };
    let all = app.available_monitors().map(|v| v.iter().map(to_area).collect::<Vec<_>>()).unwrap_or_default();
    let primary = app.primary_monitor().ok().flatten().map(|m| to_area(&m)).or_else(|| all.first().copied());
    (all, primary)
}

/// Apply the current monitor mode to the overlay companion window (macOS / Linux).
#[cfg(not(windows))]
pub fn enforce_overlay_monitor_mode(app: &AppHandle, state: &PetState) {
    let Some(win) = app.get_webview_window("pet") else { return };
    if !win.is_visible().unwrap_or(false) {
        return;
    }
    let Ok(pos) = win.outer_position() else { return };
    let (all, primary) = tauri_monitors(app);
    let Some(primary) = primary else { return };
    let allow = state.allow_all_monitors.load(Ordering::SeqCst);
    if let Some((nx, ny)) = overlay_correction(&all, primary, pos.x, pos.y, allow) {
        if nx != pos.x || ny != pos.y {
            let _ = win.set_position(tauri::PhysicalPosition::new(nx, ny));
        }
    }
}

/// Apply a new "allow all monitors" value to the live companion immediately.
pub fn apply_allow_all_monitors(app: &AppHandle, state: &PetState, allow: bool) {
    state.allow_all_monitors.store(allow, Ordering::SeqCst);
    #[cfg(windows)]
    {
        let _ = app;
        if let Some(ref h) = *state.native.lock().unwrap_or_else(|e| e.into_inner()) {
            h.set_allow_all_monitors(allow);
        }
    }
    #[cfg(not(windows))]
    {
        enforce_overlay_monitor_mode(app, state);
    }
}

#[cfg(test)]
mod monitor_tests {
    use super::*;

    fn primary() -> MonitorArea {
        MonitorArea::new(0, 0, 1920, 1040)
    }
    fn right() -> MonitorArea {
        MonitorArea::new(1920, 0, 2560, 1400)
    }
    fn left() -> MonitorArea {
        MonitorArea::new(-1920, -200, 1920, 1080)
    }
    fn above() -> MonitorArea {
        MonitorArea::new(200, -1080, 1920, 1080)
    }

    #[test]
    fn virtual_bounds_cover_negative_monitors() {
        let v = virtual_bounds(&[primary(), right(), left(), above()]).unwrap();
        assert_eq!(v, MonitorArea::new(-1920, -1080, 6400, 2480));
        assert!(virtual_bounds(&[]).is_none());
    }

    #[test]
    fn monitor_at_finds_positive_and_negative_secondary_monitors() {
        let mons = [primary(), right(), left(), above()];
        assert_eq!(monitor_at(&mons, 3000, 500), Some(right()));
        assert_eq!(monitor_at(&mons, -1000, 100), Some(left()));
        assert_eq!(monitor_at(&mons, 800, -500), Some(above()));
        assert_eq!(monitor_at(&mons, 500, 500), Some(primary()));
        // gap: nearest monitor wins
        assert_eq!(monitor_at(&mons, 1000, -1200), Some(above()));
    }

    #[test]
    fn allow_all_lands_on_the_monitor_it_was_dropped_on() {
        let mons = [primary(), right(), left()];
        assert_eq!(patrol_monitor(&mons, primary(), 3000, 1200, 184, true), right());
        assert_eq!(patrol_monitor(&mons, primary(), -1500, 600, 184, true), left());
        assert_eq!(patrol_monitor(&mons, primary(), 800, 800, 184, true), primary());
    }

    #[test]
    fn disallow_all_always_uses_primary() {
        let mons = [primary(), right(), left()];
        assert_eq!(patrol_monitor(&mons, primary(), 3000, 1200, 184, false), primary());
        assert_eq!(patrol_monitor(&mons, primary(), -1500, 600, 184, false), primary());
    }

    #[test]
    fn patrol_ranges_follow_negative_monitor_origins() {
        assert_eq!(left().x_range(), (-1908, -1920 + 1920 - 184 - 12));
        assert_eq!(left().x_range(), (-1908, -196));
        assert_eq!(right().x_range(), (1932, 1920 + 2560 - 184 - 12));
        assert_eq!(left().floor_y(), -200 + 1080 - 160);
        // narrow monitor never yields max < min
        let (a, b) = MonitorArea::new(-100, 0, 120, 100).x_range();
        assert!(b >= a);
    }

    #[test]
    fn drag_is_free_across_virtual_desktop_when_allowed_and_primary_when_locked() {
        let mons = [primary(), right(), left()];
        // allowed: can be carried onto negative-x and right-hand monitors
        assert_eq!(clamp_drag(&mons, primary(), -1500, 300, true), (-1500, 300));
        assert_eq!(clamp_drag(&mons, primary(), 4000, 300, true), (4000, 300));
        // but never beyond the virtual desktop
        assert_eq!(clamp_drag(&mons, primary(), -5000, 300, true).0, -1920);
        assert_eq!(clamp_drag(&mons, primary(), 9000, 300, true).0, 1920 + 2560 - PET_W);
        // locked: stays on the primary monitor
        assert_eq!(clamp_drag(&mons, primary(), -1500, 300, false), (0, 300));
        assert_eq!(clamp_drag(&mons, primary(), 4000, 300, false), (1920 - PET_W, 300));
    }

    #[test]
    fn overlay_stays_where_dropped_on_other_monitors_when_allowed() {
        let mons = [primary(), right(), left()];
        assert_eq!(overlay_correction(&mons, primary(), 3000, 1190, true), None);
        assert_eq!(overlay_correction(&mons, primary(), -1500, 600, true), None);
        assert_eq!(overlay_correction(&mons, primary(), 900, 830, true), None);
    }

    #[test]
    fn overlay_off_screen_is_rescued_to_nearest_monitor() {
        let mons = [primary(), right(), left()];
        let (nx, ny) = overlay_correction(&mons, primary(), -6000, 300, true).unwrap();
        assert!((-1908..=-196).contains(&nx), "nx={}", nx);
        assert!(ny <= left().floor_y());
    }

    #[test]
    fn overlay_returns_to_primary_when_all_monitors_disabled() {
        let mons = [primary(), right(), left()];
        let (nx, ny) = overlay_correction(&mons, primary(), 3000, 1190, false).unwrap();
        assert_eq!(nx, 1920 - PET_W - PET_EDGE);
        assert_eq!(ny, primary().floor_y());
        let (nx, ny) = overlay_correction(&mons, primary(), -1500, 400, false).unwrap();
        assert_eq!(nx, PET_EDGE);
        assert_eq!(ny, primary().floor_y());
        // already on primary: untouched
        assert_eq!(overlay_correction(&mons, primary(), 900, 830, false), None);
    }

    #[test]
    fn settings_default_to_all_monitors_and_round_trip() {
        assert!(PetSettings::default().pet_allow_all_monitors);
        // existing / older configs without the field deserialize cleanly
        assert!(parse_pet_settings("{}").pet_allow_all_monitors);
        assert!(parse_pet_settings("not json").pet_allow_all_monitors);
        assert!(!parse_pet_settings(r#"{"pet_allow_all_monitors": false}"#).pet_allow_all_monitors);
        let off = PetSettings { pet_allow_all_monitors: false, pet_scale: PET_SCALE_DEFAULT };
        let json = serde_json::to_string(&off).unwrap();
        assert_eq!(parse_pet_settings(&json), off);
    }

    #[test]
    fn settings_persist_to_disk() {
        let dir = std::env::temp_dir().join(format!("barycenter-pet-settings-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        assert!(load_pet_settings(&dir).pet_allow_all_monitors);
        save_pet_settings(&dir, &PetSettings { pet_allow_all_monitors: false, pet_scale: PET_SCALE_DEFAULT }).unwrap();
        assert!(!load_pet_settings(&dir).pet_allow_all_monitors);
        save_pet_settings(&dir, &PetSettings { pet_allow_all_monitors: true, pet_scale: PET_SCALE_DEFAULT }).unwrap();
        assert!(load_pet_settings(&dir).pet_allow_all_monitors);
        let _ = std::fs::remove_dir_all(&dir);
    }
}


#[cfg(test)]
mod scale_tests {
    use super::*;

    #[test]
    fn pet_scale_clamps_cleanly_and_handles_non_finite() {
        assert_eq!(clamp_pet_scale(0.1), PET_SCALE_MIN);
        assert_eq!(clamp_pet_scale(0.5), 0.5);
        assert_eq!(clamp_pet_scale(1.0), 1.0);
        assert_eq!(clamp_pet_scale(2.0), 2.0);
        assert_eq!(clamp_pet_scale(9.9), PET_SCALE_MAX);
        assert_eq!(clamp_pet_scale(f32::NAN), PET_SCALE_DEFAULT);
        assert_eq!(clamp_pet_scale(f32::INFINITY), PET_SCALE_DEFAULT);
    }

    #[test]
    fn scaled_geometry_preserves_caption_headroom_and_grounding() {
        let small = scaled_pet_geometry(0.5);
        assert!(small.win_w >= 128);
        assert!(small.headroom >= 26);
        assert_eq!(small.floor_offset, 80.0);

        let normal = scaled_pet_geometry(1.0);
        assert_eq!(normal.win_w, 184);
        assert_eq!(normal.win_h, 210);
        assert_eq!(normal.floor_offset, 160.0);

        let giant = scaled_pet_geometry(2.0);
        assert_eq!(giant.win_w, 368);
        assert_eq!(giant.headroom, 52);
        assert_eq!(giant.floor_offset, 320.0);
    }

    #[test]
    fn pet_settings_persists_scale_round_trip() {
        let dir = std::env::temp_dir().join(format!("barycenter_pet_scale_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let saved = PetSettings {
            pet_allow_all_monitors: false,
            pet_scale: 1.45,
        };
        save_pet_settings(&dir, &saved).unwrap();
        let loaded = load_pet_settings(&dir);
        assert_eq!(loaded, saved);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod pet_page_tests {
    /// The companion page must load pet.js. A backslash-escaped closing tag
    /// (`<\\/script>`) is not a real end tag, so the browser never runs the
    /// script and the companion window stays blank and ignores clicks.
    #[test]
    fn companion_page_script_tag_is_closed_normally() {
        let html = include_str!("../../ui/pet.html");
        assert!(html.contains("<script src=\"pet.js\"></script>"));
        assert!(!html.contains("<\\/script>"));
    }

    /// The Linux/macOS canvas companion must use the Windows layout: the robot
    /// is drawn 26 px lower to leave caption headroom, the canvas keeps its
    /// aspect ratio if the window manager widens the window, and the slab
    /// label is the engraved line rather than text wider than the slab.
    #[test]
    fn canvas_companion_matches_windows_layout() {
        let js = include_str!("../../ui/pet.js");
        let html = include_str!("../../ui/pet.html");
        assert!(js.contains("const yoff = LOGICAL_H - 184.0;"));
        assert!(js.contains("baseCy + yoff - p[1] * sc"));
        assert!(js.contains("const feetY = 160.0 + yoff;"));
        assert!(js.contains("ctx.clearRect(0, 0, LOGICAL_W, LOGICAL_H);"));
        assert!(!js.contains("fillText(\"BARYCENTER\""));
        assert!(!js.contains("listeningOn ? \"LISTENING\""));
        assert!(html.contains("object-fit: contain;"));
    }
}
