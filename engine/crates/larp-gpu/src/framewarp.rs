// Adapted from cuddlyblanket/larp-frontier 97bc033 (framewarp.rs, GPL-3.0)
// and skuza-oss/vodka b419376. K9 uses the polled gamepad and virtual stick,
// a guarded pre-interface copy and the existing DLSS presentation queue.
//! Experimental NVIDIA Reflex 2 Frame Warp (`nvngx_latewarp.dll`, NGX Feature ID 15).
//!
//! The look latch and pad polls publish coherent watermarks. At presentation,
//! estimate only the motion newer than the rendered view, with a radial angle
//! budget and an orbit inferred from recent camera positions. Keep UI unwarped.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::dlssfg::View;
use crate::host::Host;

/// NVIDIA NGX Feature ID 15 (`NVSDK_NGX_Feature_Reserved15` = Reflex 2 Latewarp).
const NGX_FEATURE_LATEWARP: i32 = 15;

static ENABLED: OnceLock<bool> = OnceLock::new();
static FAILED: AtomicBool = AtomicBool::new(false);
static MENU_LOCKED: AtomicBool = AtomicBool::new(false);
static GENERATION: AtomicU64 = AtomicU64::new(1);
static WARPED_FRAMES: AtomicU64 = AtomicU64::new(0);
static SKIP: AtomicU8 = AtomicU8::new(0);

fn latewarp_dll_path() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(dir) = std::env::var_os("LARP_LATEWARP_PATH") {
        return Some(PathBuf::from(dir).join("nvngx_latewarp.dll")).filter(|p| p.is_file());
    }
    let path = std::env::current_exe()
        .ok()?
        .parent()?
        .join("reflex2")
        .join("nvngx_latewarp.dll");
    path.is_file().then_some(path)
}

pub(crate) fn search_dir() -> Option<PathBuf> {
    active()
        .then(latewarp_dll_path)
        .flatten()?
        .parent()
        .map(PathBuf::from)
}

pub fn active() -> bool {
    *ENABLED.get_or_init(|| {
        let asked = ["LARP_FRAME_WARP", "LARP_REFLEX2"].iter().any(|n| std::env::var(n).is_ok_and(|v| v.trim() == "1"));
        if !asked || crate::streamline::generation_asked() {
            return false;
        }
        if latewarp_dll_path().is_none() {
            tracing::warn!("Reflex 2 disabled: missing reflex2/nvngx_latewarp.dll");
            return false;
        }
        tracing::info!(target: "larp_gpu::performance", "Reflex 2 Frame Warp requested, awaiting DLSS, Reflex and a camera");
        true
    }) && !FAILED.load(Ordering::Relaxed)
}

pub(crate) fn wants_inputs() -> bool {
    active()
        && !look_locked()
        && crate::dlssfg::asked() == 0
        && crate::dlssfg::generated_each() == 0
        && crate::dlss::upscaler() == crate::dlss::DLSS
        && crate::reflex::enabled()
}

// Keep tracking the camera at rest, but stop copying full-size surfaces after the correction settles.
static CAPTURE_UNTIL: AtomicU64 = AtomicU64::new(0);

pub(crate) fn capturing() -> bool {
    wants_inputs() && now_ns() < CAPTURE_UNTIL.load(Ordering::Relaxed)
}

fn look_locked() -> bool {
    MENU_LOCKED.load(Ordering::Acquire)
}

pub(crate) fn skipped(why: u8) {
    let mask = 1 << why;
    if SKIP.fetch_or(mask, Ordering::Relaxed) & mask == 0 {
        let reason = match why {
            0 => "no matching pre-interface capture",
            1 => "no matching camera and depth",
            2 => "HUD composition unavailable",
            3 => "source size changed before resize",
            _ => "unsupported surface",
        };
        tracing::info!(target: "larp_gpu::performance", reason, "Reflex 2: presenting original frame");
    }
}

/// Fixed-point scale for integrated controller stick units (`sx * dt`, 1e-6 precision).
const STICK_SCALE: f64 = 1_000_000.0;
const MAX_FOV_STEP: f32 = 0.015;

static EPOCH: OnceLock<Instant> = OnceLock::new();

#[inline]
fn now_ns() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// Camera and filtered look input share a timestamp at DLSS dispatch.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ConsumedInput {
    stick_ts: u64,
    generation: u64,
    frame_ns: u64,
    pub(crate) stick_x: i64,
    pub(crate) stick_y: i64,
}

impl ConsumedInput {
    fn motion_since(self, before: Self) -> [f64; 2] {
        [
            (self.stick_x - before.stick_x) as f64 / STICK_SCALE,
            (self.stick_y - before.stick_y) as f64 / STICK_SCALE,
        ]
    }
}

/// Snapshot both axes under one lock at viewport capture.
pub(crate) fn snapshot_consumed() -> ConsumedInput {
    if !active() {
        return ConsumedInput::default();
    }
    let tracker = POSE.lock().unwrap_or_else(|e| e.into_inner());
    ConsumedInput {
        generation: GENERATION.load(Ordering::Acquire),
        ..tracker.projected(now_ns())
    }
}
/// Pause prediction while the title or launcher owns input.
#[inline]
pub fn set_menu_locked(locked: bool) {
    if MENU_LOCKED.swap(locked, Ordering::AcqRel) != locked {
        CAPTURE_UNTIL.store(0, Ordering::Relaxed);
        GENERATION.fetch_add(1, Ordering::AcqRel);
    }
}
/// Called on each physical or virtual pad poll (`rx`, `ry` in `-1.0..=1.0`, up positive).
pub fn record_stick(rx: f32, ry: f32) {
    if !wants_inputs() || !rx.is_finite() || !ry.is_finite() {
        return;
    }
    let mut tracker = POSE.lock().unwrap_or_else(|e| e.into_inner());
    let now = now_ns();
    tracker.integrate_stick(now, rx, ry);
    if stick_curve(rx, ry) != (0., 0.) {
        CAPTURE_UNTIL.store(now + 200_000_000, Ordering::Relaxed);
    }
}

/// Radial deadzone + gentle quadratic curve for analog stick input.
fn stick_curve(rx: f32, ry: f32) -> (f64, f64) {
    // Match the title. mouse::radial_clear lifts even small virtual turns above this floor.
    const DEADZONE: f64 = 0.24;
    let x = f64::from(rx);
    let y = f64::from(ry);
    let mag = (x * x + y * y).sqrt();
    if mag <= DEADZONE || !mag.is_finite() {
        return (0.0, 0.0);
    }
    let norm = ((mag - DEADZONE) / (1.0 - DEADZONE)).min(1.0);
    let shaped = norm * (0.45 + 0.55 * norm);
    let scale = shaped / mag;
    (x * scale, y * scale)
}

/// Median-window online axis calibrator with trust gate (ported from
/// `chasmlol/reflex2-framewarp-reshade`).
const CAL_WINDOW: usize = 15;
const CAL_MIN_SAMPLES: usize = 8;
const TRUST_MOST: i32 = 24;
const TRUST_ON: i32 = 10;
const TRUST_CUT: i32 = 3;

#[derive(Clone, Debug)]
pub(crate) struct AxisCalibrator {
    /// Learned radians per input unit (signed: automatically captures axis sign & Y-invert).
    per_unit: f64,
    known: bool,
    window: [f64; CAL_WINDOW],
    count: usize,
    next: usize,
    trust: i32,
    min_delta: f64,
    max_delta: f64,
    min_abs_per_unit: f64,
}

impl AxisCalibrator {
    fn new(min_delta: f64, max_delta: f64, min_abs_per_unit: f64) -> Self {
        Self {
            per_unit: 0.0,
            known: false,
            window: [0.0; CAL_WINDOW],
            count: 0,
            next: 0,
            trust: 0,
            min_delta,
            max_delta,
            min_abs_per_unit,
        }
    }

    #[inline]
    #[cfg(test)]
    pub(crate) fn is_trusted(&self) -> bool {
        self.known && self.trust >= TRUST_ON
    }

    #[inline]
    #[cfg(test)]
    pub(crate) fn per_unit(&self) -> f64 {
        if self.is_trusted() {
            self.per_unit
        } else {
            0.0
        }
    }

    fn reset(&mut self) {
        *self = Self::new(self.min_delta, self.max_delta, self.min_abs_per_unit);
    }

    fn weighted_scale(&self) -> f64 {
        if !self.known {
            return 0.0;
        }
        let weight = (self.trust as f64 / TRUST_ON as f64).clamp(0.0, 1.0);
        self.per_unit * weight * weight * (3.0 - 2.0 * weight)
    }

    /// Updates calibration from one observed frame transition (`delta` input units
    /// produced `angle` radians of camera rotation).
    pub(crate) fn measure(&mut self, delta: f64, angle: f64) {
        if delta.abs() < 1e-9 {
            // Camera turned on its own (cutscene, auto-center, vehicle, smoothing tail).
            if angle.abs() > 0.01 {
                self.trust = (self.trust - TRUST_CUT).max(0);
            }
            return;
        }
        if self.known {
            let told = self.per_unit * delta;
            let off = (angle - told).abs();
            // Tolerance: up to 1.5 units + 20% of predicted turn (allows minor frame jitter
            // while rejecting wrong sensitivity, ADS zoom changes, or heavy 3P lag).
            let tol = (1.5 * self.per_unit.abs()).min(0.0025) + 0.20 * told.abs();
            if off <= tol {
                self.trust = (self.trust + 1).min(TRUST_MOST);
            } else {
                self.trust = (self.trust - TRUST_CUT).max(0);
            }
        }
        if delta.abs() < self.min_delta || delta.abs() > self.max_delta {
            return;
        }
        self.window[self.next] = angle / delta;
        self.next = (self.next + 1) % CAL_WINDOW;
        self.count = (self.count + 1).min(CAL_WINDOW);
        if self.count < CAL_MIN_SAMPLES {
            return;
        }
        let mut sorted = [0.0f64; CAL_WINDOW];
        sorted[..self.count].copy_from_slice(&self.window[..self.count]);
        sorted[..self.count].sort_by(f64::total_cmp);
        let middle = sorted[self.count / 2];
        let agree = sorted[..self.count]
            .iter()
            .filter(|&&v| (v - middle).abs() <= 0.15 * middle.abs())
            .count();
        if middle.abs() >= self.min_abs_per_unit && agree * 10 >= self.count * 6 {
            self.per_unit = middle;
            self.known = true;
        }
    }
}

struct PoseTracker {
    consumed: ConsumedInput,
    correction: [f64; 2],
    orbit: Orbit,
    latest: Option<(View, ConsumedInput)>,
    budget: f64,
    stick_rx: f32,
    stick_ry: f32,
    /// Online calibrators for integrated stick units (`sx*dt`, `sy*dt`).
    stick_yaw: AxisCalibrator,
    stick_pitch: AxisCalibrator,
    /// Previous real rendered camera & its consumed input snapshot.
    prev_view: Option<View>,
    prev_consumed: Option<ConsumedInput>,
}

impl PoseTracker {
    fn new() -> Self {
        Self {
            consumed: ConsumedInput::default(),
            correction: [0.0; 2],
            orbit: Orbit::default(),
            latest: None,
            budget: 0.7,
            stick_rx: 0.0,
            stick_ry: 0.0,
            stick_yaw: AxisCalibrator::new(0.004, 1.0, 0.25),
            stick_pitch: AxisCalibrator::new(0.004, 1.0, 0.25),
            prev_view: None,
            prev_consumed: None,
        }
    }

    // Evaluate the same bounded integral at capture and present, without committing
    // either estimate. Only a poll advances the baseline for the next sample.
    fn projected(&self, frame_ns: u64) -> ConsumedInput {
        let mut input = ConsumedInput {
            frame_ns,
            ..self.consumed
        };
        if input.stick_ts != 0 {
            let dt = frame_ns.saturating_sub(input.stick_ts).min(35_000_000);
            let step = dt as f64 * 1e-9 * STICK_SCALE;
            let (sx, sy) = stick_curve(self.stick_rx, self.stick_ry);
            input.stick_x += (sx * step).round() as i64;
            input.stick_y += (sy * step).round() as i64;
        }
        input
    }

    fn integrate_stick(&mut self, ts_ns: u64, rx: f32, ry: f32) {
        self.consumed = ConsumedInput {
            stick_ts: ts_ns,
            ..self.projected(ts_ns)
        };
        self.stick_rx = rx;
        self.stick_ry = ry;
    }

    fn predict(&mut self, view: &View, c: ConsumedInput, now: u64, reset: bool) -> Prediction {
        let prev = self.prev_view.zip(self.prev_consumed);
        self.prev_view = Some(*view);
        self.prev_consumed = Some(c);
        let Some((v, p)) = prev else {
            return Prediction::default();
        };
        let (yaw, pitch, jump) = observed_camera_delta(&v, view);
        let dt = c.frame_ns.saturating_sub(p.frame_ns);
        if reset
            || c.generation != p.generation
            || now.saturating_sub(c.frame_ns) > 100_000_000
            || dt == 0
            || dt > 120_000_000
            || yaw.hypot(pitch) > 0.61
            || jump > 6.0
            || (v.fov - view.fov).abs() >= MAX_FOV_STEP
            || dot3(axis(&v, 1), axis(view, 1)) < 0.9
        {
            self.orbit = Orbit::default();
            self.correction = [0.0; 2];
            for a in [&mut self.stick_yaw, &mut self.stick_pitch] {
                a.reset();
            }
            return Prediction::default();
        }
        let stick = c.motion_since(p);
        self.stick_yaw.measure(stick[0], yaw);
        self.stick_pitch.measure(stick[1], pitch);
        self.orbit.observe(&v, view, stick != [0.0; 2]);
        // Prefer a newer validated viewport if the render thread has advanced.
        // Its consumed watermark replaces the old one for the residual only.
        let newer = self.latest.filter(|(n, b)| {
            let (x, y, d) = observed_camera_delta(view, n);
            b.generation == c.generation
                && b.frame_ns > c.frame_ns
                && b.frame_ns <= now
                && b.frame_ns - c.frame_ns < 55_000_000
                && (n.fov - view.fov).abs() < MAX_FOV_STEP
                && (b.stick_x != c.stick_x || b.stick_y != c.stick_y)
                && x.hypot(y) < 0.15
                && d < 0.6
                && dot3(axis(n, 1), axis(view, 1)) > 0.99
        });
        let (base, b) = newer.unwrap_or((*view, c));
        let (lx, ly, _) = observed_camera_delta(view, &base);
        // K9 maps mouse motion to the same virtual stick as the title. Applying
        // raw counts a second time would overcorrect. Use a conservative orbit gain.
        let gain = 0.35;
        let mut raw = [lx * gain, ly * gain];
        let ts = self.consumed.stick_ts;
        if ts > 0 && ts <= now && now - ts < 50_000_000 {
            let pad = self.projected(now).motion_since(b);
            raw[0] += self.stick_yaw.weighted_scale() * pad[0] * gain;
            raw[1] += self.stick_pitch.weighted_scale() * pad[1] * gain;
        } else if newer.is_none() {
            self.correction = [0.0; 2];
            return Prediction::default();
        }
        // Reduce the spatial budget at longer native frame intervals. Smooth
        // changes to the correction, never the underlying rendered camera.
        let seconds = dt as f64 * 1e-9;
        let response = 0.013;
        let alpha = 1.0 - (-seconds / response).exp();
        let time_gain = (0.0167 / seconds).clamp(0.45, 1.0);
        self.budget += (time_gain - self.budget) * 0.2;
        let profile = 0.68 * gain;
        let zoom = (view.fov as f64 / 0.95).clamp(0.45, 1.0);
        let limit = (1.9f32 as f64).to_radians() * profile * self.budget * zoom;
        let goal = radial_clamp(raw, limit);
        for i in 0..2 {
            let old = self.correction[i];
            let weight = if old * goal[i] < 0.0 || goal[i] == 0.0 {
                alpha.max(0.88)
            } else {
                alpha
            };
            self.correction[i] += (goal[i] - old) * weight;
        }
        let mag = self.correction[0].hypot(self.correction[1]);
        if mag > limit {
            self.correction = self.correction.map(|x| x * limit / mag);
        }
        let trusted = newer.is_some()
            || [&self.stick_yaw, &self.stick_pitch]
                .iter()
                .any(|a| a.weighted_scale() != 0.0);
        Prediction {
            turn: self.correction,
            radius: self.orbit.effective(),
            trusted,
            age_ms: if ts == 0 {
                0.0
            } else {
                (now.saturating_sub(ts) as f64 * 1e-6).min(100.0)
            },
        }
    }
}

pub(crate) fn observe_idle(view: &View, c: ConsumedInput, reset: bool) {
    let mut tracker = POSE.lock().unwrap_or_else(|e| e.into_inner());
    tracker.predict(view, c, now_ns(), reset);
}

pub(crate) fn publish_view(view: Option<View>, c: ConsumedInput) {
    let mut tracker = POSE.lock().unwrap_or_else(|e| e.into_inner());
    tracker.latest = view.map(|v| (v, c));
}

#[derive(Default)]
struct Prediction {
    turn: [f64; 2],
    radius: f64,
    age_ms: f64,
    trusted: bool,
}

fn radial_clamp(turn: [f64; 2], limit: f64) -> [f64; 2] {
    let mag = turn[0].hypot(turn[1]);
    if !mag.is_finite() || mag < 1e-10 {
        return [0.0; 2];
    }
    turn.map(|x| x * soft_clamp(mag, limit) / mag)
}

fn axis(v: &View, row: usize) -> [f64; 3] {
    std::array::from_fn(|i| v.to_world[row][i])
}

// For an orbit around a fixed pivot, position = pivot + radius * camera_back.
// Reject poorly explained translation and inconsistent radius estimates.
#[derive(Default)]
struct Orbit {
    radius: f64,
    confidence: f64,
}

impl Orbit {
    fn observe(&mut self, prev: &View, cur: &View, driven: bool) {
        let back = std::array::from_fn(|i| cur.to_world[2][i] - prev.to_world[2][i]);
        let moved = std::array::from_fn(|i| cur.to_world[3][i] - prev.to_world[3][i]);
        let angle_sq = dot3(back, back);
        if !driven || angle_sq < 0.003_f64.powi(2) {
            if dot3(moved, moved) > 0.0004 {
                self.confidence *= 0.65;
            }
            return;
        }
        let r = dot3(moved, back) / angle_sq;
        let residual = std::array::from_fn(|i| moved[i] - r * back[i]);
        if !(0.45..=6.0).contains(&r) || dot3(residual, residual) > 0.12 * dot3(moved, moved) {
            self.confidence *= 0.55;
        } else if self.confidence < 0.05 {
            self.radius = r;
            self.confidence = 0.1;
        } else if (r - self.radius).abs() > 0.35 * self.radius {
            self.confidence *= 0.5;
        } else {
            self.radius += (r - self.radius) * 0.18;
            self.confidence = (self.confidence + 0.14).min(1.0);
        }
    }

    fn effective(&self) -> f64 {
        self.radius * ((self.confidence - 0.25) / 0.75).clamp(0.0, 1.0)
    }
}

static POSE: LazyLock<Mutex<PoseTracker>> = LazyLock::new(|| Mutex::new(PoseTracker::new()));

#[inline]
fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn norm3(v: [f64; 3]) -> [f64; 3] {
    let l = dot3(v, v).sqrt();
    if l > 1e-12 {
        [v[0] / l, v[1] / l, v[2] / l]
    } else {
        [0.0, 0.0, 0.0]
    }
}

/// Rodrigues rotation of `v` around unit axis `k` by `angle` radians.
fn rotate_axis(v: [f64; 3], k: [f64; 3], angle: f64) -> [f64; 3] {
    let (s, c) = angle.sin_cos();
    let kxv = cross3(k, v);
    let kdv = dot3(k, v);
    [
        v[0] * c + kxv[0] * s + k[0] * kdv * (1.0 - c),
        v[1] * c + kxv[1] * s + k[1] * kdv * (1.0 - c),
        v[2] * c + kxv[2] * s + k[2] * kdv * (1.0 - c),
    ]
}

/// Soft-knee clamp so fast flicks saturate smoothly below `limit`.
#[inline]
pub(crate) fn soft_clamp(x: f64, limit: f64) -> f64 {
    if limit <= 0.0 {
        return 0.0;
    }
    let knee = limit * 0.75;
    let a = x.abs();
    if a <= knee {
        x
    } else {
        let excess = a - knee;
        let span = limit - knee;
        let out = knee + span * (excess / (excess + span));
        out.copysign(x)
    }
}

/// Yaw around world Z and pitch from elevation, matching orbit_view.
pub(crate) fn observed_camera_delta(prev: &View, cur: &View) -> (f64, f64, f64) {
    let f_prev = [
        -prev.to_world[2][0],
        -prev.to_world[2][1],
        -prev.to_world[2][2],
    ];
    let f_cur = axis(cur, 2).map(|x| -x);
    let dyaw = (f_prev[1] * f_cur[0] - f_prev[0] * f_cur[1])
        .atan2(f_prev[0] * f_cur[0] + f_prev[1] * f_cur[1]);
    let elevation = |f: [f64; 3]| f[2].atan2(f[0].hypot(f[1]));
    let dpitch = elevation(f_cur) - elevation(f_prev);
    let dx = cur.to_world[3][0] - prev.to_world[3][0];
    let dy = cur.to_world[3][1] - prev.to_world[3][1];
    let dz = cur.to_world[3][2] - prev.to_world[3][2];
    (dyaw, dpitch, (dx * dx + dy * dy + dz * dz).sqrt())
}

/// Builds a target [`View`] rotated from `rendered` by `(yaw_right_rad, pitch_up_rad)`.
#[cfg(test)]
fn build_target_view(rendered: &View, yaw: f64, pitch: f64) -> View {
    orbit_view(rendered, yaw, pitch, 0.0)
}

fn orbit_view(rendered: &View, yaw_right_rad: f64, pitch_up_rad: f64, radius: f64) -> View {
    let right0 = [
        rendered.to_world[0][0],
        rendered.to_world[0][1],
        rendered.to_world[0][2],
    ];
    let back0 = [
        rendered.to_world[2][0],
        rendered.to_world[2][1],
        rendered.to_world[2][2],
    ];
    let fwd0 = [-back0[0], -back0[1], -back0[2]];
    let pos0 = [
        rendered.to_world[3][0],
        rendered.to_world[3][1],
        rendered.to_world[3][2],
    ];

    let w_up = [0.0, 0.0, 1.0]; // Z-up even at steep pitch.
    let yaw_angle = -yaw_right_rad;
    let right1 = norm3(rotate_axis(right0, w_up, yaw_angle));
    let fwd1 = norm3(rotate_axis(fwd0, w_up, yaw_angle));

    let cur_pitch = dot3(fwd1, w_up).clamp(-1.0, 1.0).asin();
    const MAX_PITCH: f64 = 1.48;
    let bound = MAX_PITCH.max(cur_pitch.abs());
    let clamped_dp = (cur_pitch + pitch_up_rad).clamp(-bound, bound) - cur_pitch;

    let fwd2 = norm3(rotate_axis(fwd1, right1, clamped_dp));
    let up2 = norm3(cross3(right1, fwd2));
    let right2 = norm3(cross3(fwd2, up2));
    let back2 = [-fwd2[0], -fwd2[1], -fwd2[2]];

    // Keep the inferred pivot stationary. Bound translation at 5 cm even
    // if a noisy radius estimate coincides with a fast turn.
    let shift = std::array::from_fn(|i| radius * (back2[i] - back0[i]));
    let gain = 0.05 / dot3(shift, shift).sqrt().max(0.05);
    let pos0 = std::array::from_fn(|i| pos0[i] + gain * shift[i]);
    let to_world = [
        [right2[0], right2[1], right2[2], 0.0],
        [up2[0], up2[1], up2[2], 0.0],
        [back2[0], back2[1], back2[2], 0.0],
        [pos0[0], pos0[1], pos0[2], 1.0],
    ];
    let from_world = [
        [right2[0], up2[0], back2[0], 0.0],
        [right2[1], up2[1], back2[1], 0.0],
        [right2[2], up2[2], back2[2], 0.0],
        [
            -dot3(pos0, right2),
            -dot3(pos0, up2),
            -dot3(pos0, back2),
            1.0,
        ],
    ];
    View {
        to_world,
        from_world,
        to_clip: rendered.to_clip,
        from_clip: rendered.from_clip,
        near: rendered.near,
        far: rendered.far,
        fov: rendered.fov,
        aspect: rendered.aspect,
    }
}

#[inline]
fn to_f32_16(m: &[[f64; 4]; 4]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for r in 0..4 {
        for c in 0..4 {
            out[r * 4 + c] = m[r][c] as f32;
        }
    }
    out
}

// ============================================================================
// 3. NVIDIA Reflex 2 (`nvngx_latewarp.dll`) Discovery & Direct NGX Backend
struct NgxLatewarpState {
    params: *mut crate::dlss::Params,
    handle: *mut c_void,
    width: u32,
    height: u32,
    frame_id: u32,
    /// Stable storage for the 4 camera matrices passed by pointer to NGX Evaluate.
    mats: [[f32; 16]; 4],
    failed: bool,
}

// SAFETY: Accessed strictly under `ENGINE` mutex and `dlss::lock()`.
unsafe impl Send for NgxLatewarpState {}

impl NgxLatewarpState {
    fn new() -> Option<Self> {
        if latewarp_dll_path().is_none() {
            return None;
        }
        let ngx = crate::dlss::ngx()?;
        let _guard = crate::dlss::lock();
        let mut params = std::ptr::null_mut();
        // SAFETY: NGX core export, writes valid parameter block pointer.
        let r = unsafe { (ngx.allocate)(&mut params) };
        if !crate::dlss::succeeded(r) || params.is_null() {
            tracing::warn!(
                result = format_args!("{r:#x}"),
                "frame warp (Reflex 2): AllocateParameters failed"
            );
            return None;
        }
        tracing::info!(target: "larp_gpu::performance",
            dll = %latewarp_dll_path().unwrap_or_default().display(),
            "frame warp: NVIDIA Reflex 2 NGX backend initialized (feature 15, 4-matrix gather path)"
        );
        Some(Self {
            params,
            handle: std::ptr::null_mut(),
            width: 0,
            height: 0,
            frame_id: 0,
            mats: [[0.0; 16]; 4],
            failed: false,
        })
    }

    fn release_feature(&mut self) {
        if !self.handle.is_null()
            && let Some(ngx) = crate::dlss::ngx()
        {
            let _guard = crate::dlss::lock();
            // SAFETY: handle created by `ngx.create`.
            unsafe { (ngx.release)(self.handle) };
        }
        self.handle = std::ptr::null_mut();
        self.width = 0;
        self.height = 0;
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        hudless: &ID3D12Resource,
        depth: &ID3D12Resource,
        output: &ID3D12Resource,
        out_size: [u32; 2],
        depth_size: [u32; 2],
        depth_inverted: bool,
        target: &View,
        rendered: &View,
    ) -> bool {
        if self.failed {
            return false;
        }
        let Some(ngx) = crate::dlss::ngx() else {
            self.failed = true;
            return false;
        };
        let _guard = crate::dlss::lock();
        let map = crate::dlss::Map {
            params: self.params,
            layout: ngx.layout,
        };

        if self.handle.is_null() || self.width != out_size[0] || self.height != out_size[1] {
            if !self.handle.is_null() {
                // SAFETY: caller ensures GPU idle on resize.
                unsafe { (ngx.release)(self.handle) };
                self.handle = std::ptr::null_mut();
            }
            map.set_u32(c"Latewarp.Output.Width", out_size[0]);
            map.set_u32(c"Latewarp.Output.Height", out_size[1]);
            let mut handle = std::ptr::null_mut();
            // SAFETY: valid command list, feature ID 15, live params.
            let r = unsafe {
                (ngx.create)(
                    list.as_raw(),
                    NGX_FEATURE_LATEWARP,
                    self.params,
                    &mut handle,
                )
            };
            if !crate::dlss::succeeded(r) || handle.is_null() {
                tracing::warn!(
                    result = format_args!("{r:#x}"),
                    width = out_size[0],
                    height = out_size[1],
                    "frame warp (Reflex 2): CreateFeature(15) failed"
                );
                self.failed = true;
                return false;
            }
            self.handle = handle;
            self.width = out_size[0];
            self.height = out_size[1];
            tracing::info!(target: "larp_gpu::performance",
                width = out_size[0],
                height = out_size[1],
                "frame warp (Reflex 2): NGX feature 15 created"
            );
        }

        // Populate the 4 row-major camera matrices and leave `Latewarp.MatrixBuffer`
        // null so `nvngx_latewarp.dll` selects Kernel D (clean single-pass gather,
        // no scatter holes or blue-noise dither) whenever rotation < 2.0 deg.
        self.mats[0] = to_f32_16(&target.from_world);
        self.mats[1] = to_f32_16(&target.to_clip);
        self.mats[2] = to_f32_16(&rendered.from_world);
        self.mats[3] = to_f32_16(&rendered.to_clip);

        map.set_resource(c"Latewarp.HudlessColor", hudless.as_raw());
        map.set_resource(c"Depth", depth.as_raw());
        map.set_resource(c"Output", output.as_raw());
        map.set_resource(c"Latewarp.Backbuffer", std::ptr::null_mut());
        map.set_resource(c"Latewarp.UIColorAlpha", std::ptr::null_mut());
        map.set_resource(c"MotionVectors", std::ptr::null_mut());
        map.set_resource(c"Latewarp.NoWarpMask", std::ptr::null_mut());
        map.set_resource(c"Latewarp.MatrixBuffer", std::ptr::null_mut());

        map.set_ptr(
            c"Latewarp.WorldToViewMatrix",
            self.mats[0].as_ptr().cast_mut().cast(),
        );
        map.set_ptr(
            c"Latewarp.ViewToClipMatrix",
            self.mats[1].as_ptr().cast_mut().cast(),
        );
        map.set_ptr(
            c"Latewarp.PrevRenderedWorldToViewMatrix",
            self.mats[2].as_ptr().cast_mut().cast(),
        );
        map.set_ptr(
            c"Latewarp.PrevRenderedViewToClipMatrix",
            self.mats[3].as_ptr().cast_mut().cast(),
        );

        let set_rect = |bx: &std::ffi::CStr,
                        by: &std::ffi::CStr,
                        bw: &std::ffi::CStr,
                        bh: &std::ffi::CStr,
                        w: u32,
                        h: u32| {
            map.set_u32(bx, 0);
            map.set_u32(by, 0);
            map.set_u32(bw, w);
            map.set_u32(bh, h);
        };
        set_rect(
            c"Latewarp.HudlessColor.Subrect.Base.X",
            c"Latewarp.HudlessColor.Subrect.Base.Y",
            c"Latewarp.HudlessColor.Subrect.Width",
            c"Latewarp.HudlessColor.Subrect.Height",
            out_size[0],
            out_size[1],
        );
        set_rect(
            c"Latewarp.Output.Subrect.Base.X",
            c"Latewarp.Output.Subrect.Base.Y",
            c"Latewarp.Output.Subrect.Width",
            c"Latewarp.Output.Subrect.Height",
            out_size[0],
            out_size[1],
        );
        set_rect(
            c"Latewarp.Depth.Subrect.Base.X",
            c"Latewarp.Depth.Subrect.Base.Y",
            c"Latewarp.Depth.Subrect.Width",
            c"Latewarp.Depth.Subrect.Height",
            depth_size[0],
            depth_size[1],
        );

        map.set_i32(c"Latewarp.DepthInverted", i32::from(depth_inverted));
        map.set_i32(c"Latewarp.IsRenderedFrame", 0);
        map.set_u32(c"Latewarp.EvalFlags", 0);
        map.set_u32(c"Latewarp.UsePremultiplyUIAlpha", 0);
        self.frame_id = self.frame_id.wrapping_add(1);
        map.set_u32(c"Latewarp.FrameID", self.frame_id);

        // SAFETY: inputs in NON_PIXEL_SHADER_RESOURCE, output in UNORDERED_ACCESS,
        // `self.mats` lives throughout the evaluate call.
        let r =
            unsafe { (ngx.evaluate)(list.as_raw(), self.handle, self.params, std::ptr::null()) };
        if !crate::dlss::succeeded(r) {
            tracing::warn!(
                result = format_args!("{r:#x}"),
                "frame warp (Reflex 2): EvaluateFeature failed"
            );
            self.failed = true;
            return false;
        }
        true
    }
}

impl Drop for NgxLatewarpState {
    fn drop(&mut self) {
        self.release_feature();
        if !self.params.is_null()
            && let Some(ngx) = crate::dlss::ngx()
        {
            let _guard = crate::dlss::lock();
            // SAFETY: params allocated by `ngx.allocate`.
            unsafe { (ngx.destroy)(self.params) };
        }
    }
}
/// Inputs captured from `dlssfg` for a single presenting frame.
pub(crate) struct WarpFrameInputs {
    pub(crate) depth: ID3D12Resource,
    pub(crate) depth_size: [u32; 2],
    pub(crate) depth_inverted: bool,
    pub(crate) reset: bool,
    pub(crate) view: View,
    pub(crate) consumed: ConsumedInput,
}

struct FrameWarpEngine {
    ngx: Option<NgxLatewarpState>,
    ngx_tried: bool,
    output: Option<ID3D12Resource>,
    out_size: [u32; 2],
    out_fmt: DXGI_FORMAT,
    last_log: Option<Instant>,
}

// SAFETY: Accessed strictly under `ENGINE` mutex.
unsafe impl Send for FrameWarpEngine {}

// Both HUD paths sample this texture directly in the pixel shader.
const WARP_READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
const SCENE_READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(
    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0,
);

impl FrameWarpEngine {
    fn new() -> Self {
        Self {
            ngx: None,
            ngx_tried: false,
            output: None,
            out_size: [0, 0],
            out_fmt: DXGI_FORMAT_UNKNOWN,
            last_log: None,
        }
    }

    fn ensure_output(&mut self, device: &ID3D12Device, size: [u32; 2], fmt: DXGI_FORMAT) -> bool {
        if self.output.is_some() && self.out_size == size && self.out_fmt == fmt {
            return true;
        }
        self.output = None;
        let uav_fmt = uav_compatible_format(fmt);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: uav_fmt,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut out: Option<ID3D12Resource> = None;
        // SAFETY: plain UAV-capable default-heap texture creation.
        if unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                WARP_READ,
                None,
                &mut out,
            )
        }
        .is_err()
        {
            return false;
        }
        self.output = out;
        self.out_size = size;
        self.out_fmt = fmt;
        true
    }

    fn before_resize(&mut self) {
        if let Some(ref mut ngx) = self.ngx {
            ngx.release_feature();
        }
        self.output = None;
        self.out_size = [0, 0];
    }
}

fn engine() -> &'static Mutex<FrameWarpEngine> {
    static ENG: OnceLock<Mutex<FrameWarpEngine>> = OnceLock::new();
    ENG.get_or_init(|| Mutex::new(FrameWarpEngine::new()))
}

pub(crate) fn source_changed(size: [u32; 2], format: DXGI_FORMAT) -> bool {
    let eng = engine().lock().unwrap_or_else(|e| e.into_inner());
    eng.output.is_some() && (eng.out_size != size || eng.out_fmt != format)
}

/// Releases resolution-dependent Frame Warp textures after the present queue has drained.
pub(crate) fn before_resize() {
    if !active() {
        return;
    }
    GENERATION.fetch_add(1, Ordering::AcqRel);
    if let Ok(mut eng) = engine().lock() {
        eng.before_resize();
    }
}

fn uav_compatible_format(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
    match fmt {
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => DXGI_FORMAT_B8G8R8A8_UNORM,
        other => other,
    }
}

use crate::host::transition;

/// With a separate UI plane, the usual overlay draw follows. With a baked HUD,
/// keep the original pixels wherever the title changed the pre-HUD color.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn composite(
    host: &Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    picture: &ID3D12Resource,
    bare: Option<&ID3D12Resource>,
    warped: &ID3D12Resource,
) {
    // SAFETY: record_warp left both textures readable. Only the pre-HUD copy is reused as a destination.
    unsafe {
        if let Some(scene) = bare {
            if !crate::planes::record_hud_restore(
                host, list, back, size, format, picture, scene, warped,
            ) {
                skipped(2);
                crate::planes::record(host, list, back, size, format, picture, format, false);
            }
            list.ResourceBarrier(&[transition(scene, SCENE_READ, D3D12_RESOURCE_STATE_COPY_DEST)]);
        } else {
            crate::planes::record(host, list, back, size, format, warped, format, false);
        }
    }
}

/// Records NVIDIA Reflex 2 Frame Warp on `list`, warping the HUDless 3D scene
/// into a UAV output. On success [`composite`] restores the baked HUD input.
/// Separate planes keep their existing shader-readable layout.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_warp(
    host: &Host,
    list: &ID3D12GraphicsCommandList,
    hudless_tex: &ID3D12Resource,
    hudless_state: D3D12_RESOURCE_STATES,
    out_size: [u32; 2],
    color_fmt: DXGI_FORMAT,
    inputs: &WarpFrameInputs,
) -> Option<ID3D12Resource> {
    if !wants_inputs() {
        return None;
    }
    if !matches!(
        color_fmt,
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R10G10B10A2_UNORM | DXGI_FORMAT_R16G16B16A16_FLOAT
    ) {
        skipped(4);
        return None;
    }
    let c = inputs.consumed;
    let pred = {
        let mut tracker = POSE.lock().unwrap_or_else(|e| e.into_inner());
        let reset = inputs.reset || c.generation != GENERATION.load(Ordering::Acquire);
        tracker.predict(&inputs.view, c, now_ns(), reset)
    };
    let [dyaw, dpitch] = pred.turn;
    let turn_deg = dyaw.hypot(dpitch).to_degrees();
    let age_ms = pred.age_ms;
    if !pred.trusted || !turn_deg.is_finite() || !pred.radius.is_finite() {
        return None;
    }
    if turn_deg < 0.02 {
        return None;
    }

    let mut eng = engine().lock().unwrap_or_else(|e| e.into_inner());
    if !eng.ngx_tried {
        eng.ngx_tried = true;
        eng.ngx = NgxLatewarpState::new();
    }
    // A new source size may precede the swapchain resize and its GPU drain.
    if eng.output.is_some() && (eng.out_size != out_size || eng.out_fmt != color_fmt) {
        skipped(3);
        return None;
    }
    if eng.ngx.is_none() || !eng.ensure_output(&host.device, out_size, color_fmt) {
        FAILED.store(true, Ordering::Relaxed);
        tracing::warn!("Reflex 2 unavailable, continuing without Frame Warp");
        return None;
    }
    let output = eng.output.as_ref()?.clone();

    let target_view = orbit_view(&inputs.view, dyaw, dpitch, pred.radius);

    let src_needs_barrier = hudless_state != D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    // SAFETY: the pre-HUD copy is sampled by both NGX and the subsequent HUD restore.
    unsafe {
        let write = transition(&output, WARP_READ, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        if src_needs_barrier {
            list.ResourceBarrier(&[
                transition(hudless_tex, hudless_state, SCENE_READ),
                write,
            ]);
        } else {
            list.ResourceBarrier(&[write]);
        }
    }

    let ok = eng.ngx.as_mut().is_some_and(|ngx| {
        ngx.evaluate(
            list,
            hudless_tex,
            &inputs.depth,
            &output,
            out_size,
            inputs.depth_size,
            inputs.depth_inverted,
            &target_view,
            &inputs.view,
        )
    });

    // SAFETY: on failure there will be no compositor to restore the input.
    unsafe {
        let read = transition(&output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, WARP_READ);
        if src_needs_barrier && !ok {
            list.ResourceBarrier(&[read, transition(hudless_tex, SCENE_READ, hudless_state)]);
        } else {
            list.ResourceBarrier(&[read]);
        }
    }

    if !ok {
        FAILED.store(true, Ordering::Relaxed);
        return None;
    }

    let warped = WARPED_FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    let should_log = eng
        .last_log
        .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(5));
    if should_log {
        eng.last_log = Some(Instant::now());
        tracing::info!(target: "larp_gpu::performance",
            age_ms = format_args!("{age_ms:.1}"),
            warp_deg = format_args!("{turn_deg:.2}"),
            warped,
            "frame warp (Reflex 2): telemetry"
        );
    }

    Some(output)
}
#[cfg(test)]
mod hardware;
#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn test_view(pos: [f64; 3], yaw_right: f64, pitch_up: f64) -> View {
        let base = View {
            to_world: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, -1.0, 0.0, 0.0],
                [pos[0], pos[1], pos[2], 1.0],
            ],
            from_world: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 0.0, -1.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [-pos[0], -pos[2], pos[1], 1.0],
            ],
            to_clip: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.7777778, 0.0, 0.0],
                [0.0, 0.0, 0.0001, -1.0],
                [0.0, 0.0, 0.1, 0.0],
            ],
            from_clip: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 0.5625, 0.0, 0.0],
                [0.0, 0.0, 0.0, 10.0],
                [0.0, 0.0, -1.0, 0.001],
            ],
            near: 0.1,
            far: 1000.0,
            fov: 1.0,
            aspect: 16.0 / 9.0,
        };
        if yaw_right == 0.0 && pitch_up == 0.0 {
            base
        } else {
            build_target_view(&base, yaw_right, pitch_up)
        }
    }

    #[test]
    fn axis_calibrator_learns_scale_and_gates_trust() {
        let mut cal = AxisCalibrator::new(6.0, 4000.0, 2e-5);
        assert!(!cal.is_trusted());
        let true_scale = 0.0018_f64;
        for _ in 0..20 {
            cal.measure(20.0, 20.0 * true_scale);
        }
        assert!(cal.is_trusted());
        assert!((cal.per_unit() - true_scale).abs() < 1e-6);

        // Sudden unpredicted camera jump (cutscene / smoothing mismatch) cuts trust.
        for _ in 0..5 {
            cal.measure(20.0, 20.0 * true_scale * 2.5);
        }
        assert!(!cal.is_trusted());
    }

    #[test]
    fn target_view_rotation_matches_observed_delta() {
        let v0 = test_view([10.0, 20.0, 1.8], 0.0, 0.0);
        let v1 = build_target_view(&v0, 0.03, 0.015);
        let (dyaw, dpitch, pos_jump) = observed_camera_delta(&v0, &v1);
        assert!((dyaw - 0.03).abs() < 1e-5, "dyaw={dyaw}");
        assert!((dpitch - 0.015).abs() < 1e-5, "dpitch={dpitch}");
        assert!(pos_jump < 1e-9);
    }

    #[test]
    fn diagonal_turn_respects_radial_limit() {
        let limit = 1.9_f64.to_radians();
        let [x, y] = radial_clamp([0.2, -0.1], limit);
        assert!(x.hypot(y) < limit && x.hypot(y) > 0.95 * limit);
        assert!((x + 2.0 * y).abs() < 1e-10);
        assert_eq!(radial_clamp([f64::NAN, 0.0], limit), [0.0; 2]);
    }

    #[test]
    fn orbit_preserves_pivot_and_rejects_unrelated_translation() {
        let mut v = test_view([15.0, 10.0, 2.0], 0.0, 0.0);
        let mut orbit = Orbit::default();
        for _ in 0..12 {
            let next = orbit_view(&v, 0.01, 0.003, 3.0);
            for i in 0..3 {
                let pivot = |v: &View| v.to_world[3][i] - 3.0 * v.to_world[2][i];
                assert!((pivot(&v) - pivot(&next)).abs() < 1e-9);
                assert!(
                    (dot3(axis(&next, 3), axis(&next, i)) + next.from_world[3][i]).abs() < 1e-9
                );
            }
            orbit.observe(&v, &next, true);
            v = next;
        }
        assert!((orbit.effective() - 3.0).abs() < 1e-8);
        let mut bad = orbit_view(&v, 0.01, 0.0, 0.0);
        bad.to_world[3][2] += 0.5;
        for _ in 0..3 {
            orbit.observe(&v, &bad, true);
        }
        assert_eq!(orbit.effective(), 0.0);
        let far = orbit_view(&v, 0.2, 0.1, 5.5);
        assert!(observed_camera_delta(&v, &far).2 <= 0.050001);
    }

    #[test]
    fn steep_pitch_and_yaw_wrap_use_world_z() {
        let v = test_view([0.0; 3], 3.13, -1.16);
        let next = build_target_view(&v, 0.04, -0.01);
        let (yaw, pitch, _) = observed_camera_delta(&v, &next);
        assert!((yaw - 0.04).abs() < 1e-8 && (pitch + 0.01).abs() < 1e-8);
    }

    #[test]
    fn only_stick_motion_after_capture_is_predicted() {
        let mut tracker = PoseTracker::new();
        tracker.integrate_stick(10_000_000, 1.0, 0.0);
        let captured = tracker.projected(17_000_000);
        assert_eq!(captured.stick_x, 7000);
        assert_eq!(tracker.projected(17_000_000).motion_since(captured), [0.0; 2]);
        let held = tracker.projected(19_000_000).motion_since(captured);
        assert_eq!(held, [0.002, 0.0]);

        // A poll halfway through that interval leaves the total unchanged.
        tracker.integrate_stick(18_000_000, 1.0, 0.0);
        assert_eq!(tracker.projected(19_000_000).motion_since(captured), held);
        tracker.integrate_stick(19_000_000, 0.0, -1.0);
        let turned = tracker.projected(21_000_000).motion_since(captured);
        assert_eq!(turned, [0.002, -0.002]);
    }

    #[test]
    fn idle_drift_is_ignored_but_small_virtual_turns_survive() {
        let mut tracker = PoseTracker::new();
        tracker.integrate_stick(10_000_000, 0.2, 0.0);
        tracker.integrate_stick(18_000_000, 0.15, -0.15);
        let idle = tracker.projected(26_000_000);
        assert_eq!((idle.stick_x, idle.stick_y), (0, 0));
        // The virtual pad clears the game's dead zone via mouse::radial_clear.
        tracker.integrate_stick(26_000_000, 0.24 + 0.76 * 0.002, 0.0);
        assert!(tracker.projected(34_000_000).stick_x > 0);
    }

    #[test]
    fn zoom_and_stalled_polls_clear_a_calibrated_turn() {
        for zoom in [false, true] {
            let mut tracker = PoseTracker::new();
            for _ in 0..20 {
                tracker.stick_yaw.measure(0.01, 0.02);
            }
            tracker.integrate_stick(10_000_000, 1.0, 0.0);
            let v = test_view([0.0; 3], 0.0, 0.0);
            let start = tracker.projected(10_000_000);
            tracker.predict(&v, start, 10_000_000, false);
            let turn = build_target_view(&v, 0.02, 0.0);
            let moving = tracker.projected(20_000_000);
            assert!(tracker.predict(&turn, moving, 22_000_000, false).turn[0] > 0.0);
            let mut next = build_target_view(&turn, 0.02, 0.0);
            if zoom {
                next.fov -= 0.03;
            }
            let captured = tracker.projected(30_000_000);
            let now = if zoom { 32_000_000 } else { 61_000_000 };
            let pred = tracker.predict(&next, captured, now, false);
            assert!(!pred.trusted);
            assert_eq!(pred.turn, [0.0; 2]);
            assert_eq!(tracker.correction, [0.0; 2]);
        }
    }

    #[test]
    fn newer_camera_is_consumed_once_and_cuts_or_stale_frames_are_unwarped() {
        let mut tracker = PoseTracker::new();
        let v = test_view([0.0; 3], 0.0, 0.0);
        let c = ConsumedInput {
            frame_ns: 10_000_000,
            ..Default::default()
        };
        tracker.predict(&v, c, c.frame_ns, false);
        let c2 = ConsumedInput {
            frame_ns: 30_000_000,
            stick_x: 10000,
            ..c
        };
        let c3 = ConsumedInput {
            frame_ns: 50_000_000,
            stick_x: 20000,
            ..c
        };
        tracker.latest = Some((build_target_view(&v, 0.02, 0.0), c3));
        tracker.consumed = c3;
        let pred = tracker.predict(&build_target_view(&v, 0.01, 0.0), c2, 51_000_000, false);
        assert!(pred.trusted && pred.turn[0] > 0.0 && pred.turn[0] <= 0.00351);
        assert_eq!(tracker.predict(&v, c3, 52_000_000, true).turn, [0.0; 2]);
        assert_eq!(tracker.predict(&v, c3, 171_000_000, false).turn, [0.0; 2]);
    }

    #[test]
    fn predicts_only_after_matching_input_and_camera_motion() {
        let mut tracker = PoseTracker::new();
        let mut pred = Prediction::default();
        for i in 1..=22 {
            let frame_ns = i * 33_000_000;
            let c = ConsumedInput {
                frame_ns,
                stick_ts: frame_ns,
                stick_x: i as i64 * 10000,
                ..Default::default()
            };
            tracker.consumed = ConsumedInput {
                stick_ts: frame_ns + 5_000_000,
                stick_x: c.stick_x + 2000,
                ..c
            };
            let view = test_view([0.; 3], i as f64 * 0.012, 0.);
            pred = tracker.predict(&view, c, frame_ns + 6_000_000, false);
            if i <= 8 {
                assert_eq!(pred.turn, [0.; 2]);
            }
        }
        assert!(
            pred.trusted && pred.turn[0].to_degrees() > 0.02 && pred.turn[0].to_degrees() < 0.5
        );
        assert!(pred.turn[1].abs() < 1e-8);
    }

    #[test]
    fn soft_clamp_stays_below_gather_threshold() {
        let lim = 1.9_f64.to_radians();
        assert!((soft_clamp(0.01, lim) - 0.01).abs() < 1e-9);
        assert!(soft_clamp(0.5, lim) < lim);
        assert!(soft_clamp(-0.5, lim) > -lim);
    }
}
