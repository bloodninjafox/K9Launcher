//! The launcher's opening, a second and a half: the window fades in as the
//! waterfront pushes in out of the dusk, the paw blooms in with two shock
//! rings, a light sweep and rising embers, the wordmarks settle, the bars and
//! the profile slide into place, and a light runs out along both bars' edges.
//!
//! Its last frame is the Home page as `draw` paints it, so nothing jumps when
//! it hands over. Pieces that move are drawn once into layers of their own
//! (`Layers`) and moved, scaled and faded as a whole, so they stay as crisp as
//! the page; the light and the embers are drawn fresh each frame. A click or a
//! key ends it at once, and it is left out when Windows' animation effects are
//! off. `K9_INTRO_LOG=<file>` adds a line with its frame count and times.

use std::f32::consts::{PI, TAU};
use std::sync::Mutex;
use std::time::Instant;

use super::*;

/// The timer that asks for each frame; `tick` then waits for the desktop's
/// next refresh, so frames land one a refresh.
pub(super) const TIMER: usize = 0x4b39;
const FRAME_MS: u32 = 15;
const LENGTH_MS: f32 = 1500.0;
/// The window's own fade, from nothing.
const FADE_IN_MS: f32 = 320.0;

struct Intro {
    /// The first frame's time; the opening runs from there.
    start: Option<Instant>,
    layers: Option<Layers>,
    /// The window is still layered for its fade.
    layered: bool,
    frames: u32,
    worst_us: u128,
    total_us: u128,
}

static INTRO: Mutex<Option<Intro>> = Mutex::new(None);

fn lock() -> std::sync::MutexGuard<'static, Option<Intro>> {
    INTRO.lock().unwrap_or_else(|e| e.into_inner())
}

/// Windows' animation effects are on (Settings, Accessibility, Visual effects).
pub(super) fn wanted() -> bool {
    let mut on: i32 = 1;
    // SAFETY: the action writes one BOOL to `on`.
    unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut on).cast(), 0) };
    on != 0
}

/// Starts it for `window`, made with `WS_EX_LAYERED` and not shown yet.
pub(super) fn begin(window: HWND) {
    *lock() = Some(Intro { start: None, layers: None, layered: true, frames: 0, worst_us: 0, total_us: 0 });
    // SAFETY: our window; nothing of it shows until the first frame.
    unsafe {
        SetLayeredWindowAttributes(window, 0, 0, LWA_ALPHA);
        SetTimer(window, TIMER, FRAME_MS, None);
    }
}

pub(super) fn running() -> bool {
    lock().is_some()
}

/// One step of the timer: the window's fade, then the next frame painted now.
pub(super) fn tick(window: HWND) {
    let (elapsed, layered) = match lock().as_ref() {
        Some(intro) => (intro.start.map(|s| s.elapsed().as_secs_f32() * 1000.0), intro.layered),
        None => {
            // SAFETY: our window's timer.
            unsafe { KillTimer(window, TIMER) };
            return;
        }
    };
    if let Some(t) = elapsed {
        if layered {
            let k = ease_out_quad(progress(t, 0.0, FADE_IN_MS));
            if k >= 1.0 {
                opaque(window);
                if let Some(intro) = lock().as_mut() {
                    intro.layered = false;
                }
            } else {
                // SAFETY: our layered window.
                unsafe { SetLayeredWindowAttributes(window, 0, (k * 255.0) as u8, LWA_ALPHA) };
            }
        }
        if t >= LENGTH_MS {
            finish(window);
            return;
        }
    }
    // SAFETY: our window, painted before this returns; then the wait for the
    // desktop to show it, so the 64 Hz timer does not beat against a 60 Hz
    // screen (a frame shown twice every quarter second).
    unsafe {
        RedrawWindow(window, null(), null_mut(), RDW_INVALIDATE | RDW_UPDATENOW);
        DwmFlush();
    }
}

/// Ends it now, on its last frame: the page as it always is.
pub(super) fn finish(window: HWND) {
    let Some(intro) = lock().take() else { return };
    // SAFETY: our window's timer.
    unsafe { KillTimer(window, TIMER) };
    if intro.layered {
        opaque(window);
    }
    if let Some(file) = std::env::var_os("K9_INTRO_LOG") {
        let ran = intro.start.map_or(0, |s| s.elapsed().as_millis());
        let average = intro.total_us / u128::from(intro.frames.max(1));
        let line = format!(
            "intro: {} frames in {ran} ms; a frame drawn in {average} us on average, {} us at most\n",
            intro.frames, intro.worst_us
        );
        use std::io::Write as _;
        if let std::result::Result::Ok(mut out) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
            let _ = out.write_all(line.as_bytes());
        }
    }
    drop(intro);
    again(window);
}

/// The window fully shown and no longer layered (its corners and shadow as
/// any other window's).
fn opaque(window: HWND) {
    // SAFETY: our window; the style change is followed by a paint.
    unsafe {
        SetLayeredWindowAttributes(window, 0, 255, LWA_ALPHA);
        let ex = GetWindowLongPtrW(window, GWL_EXSTYLE);
        SetWindowLongPtrW(window, GWL_EXSTYLE, ex & !(WS_EX_LAYERED as isize));
    }
}

/// Paints its frame for now on `c`, if it runs and Home is shown: false
/// leaves the page to `draw`. `pixels` are the `len` pixels `c` draws into.
pub(super) fn frame(c: &Canvas, s: &State, pixels: *mut u32, len: usize) -> bool {
    let mut guard = lock();
    let Some(intro) = guard.as_mut() else { return false };
    if s.tab != Tab::Home || pixels.is_null() {
        return false;
    }
    let began = Instant::now();
    let t = intro.start.get_or_insert(began).elapsed().as_secs_f32() * 1000.0;
    if t >= LENGTH_MS {
        return false;
    }
    let layers = intro.layers.get_or_insert_with(|| Layers::new(s));
    if layers.backdrop.pixels.len() != len {
        return false;
    }
    scene(c, layers, t, pixels);
    let took = began.elapsed().as_micros();
    intro.frames += 1;
    intro.total_us += took;
    intro.worst_us = intro.worst_us.max(took);
    true
}

/// A piece of the page drawn once, transparent around it, and where it sits.
struct Layer {
    bitmap: usize,
    at: [i32; 4],
}

impl Layer {
    /// What `draw` paints inside `at` (page units), with `pad` more around it.
    fn new(at: [i32; 4], pad: i32, draw: impl FnOnce(&Canvas)) -> Layer {
        let at = [at[0] - pad, at[1] - pad, at[2] + pad * 2, at[3] + pad * 2];
        let (w, h) = (px(at[2]).max(1), px(at[3]).max(1));
        let mut bitmap = null_mut();
        // SAFETY: a bitmap of ours with its own memory, drawn through a
        // graphics of ours that is released here; the bitmap is released by
        // `Drop`.
        unsafe {
            if GdipCreateBitmapFromScan0(w, h, 0, PIXEL_FORMAT_32BPP_PARGB, null(), &mut bitmap) != Ok {
                return Layer { bitmap: 0, at };
            }
            let mut graphics = null_mut();
            if GdipGetImageGraphicsContext(bitmap.cast(), &mut graphics) != Ok {
                GdipDisposeImage(bitmap.cast());
                return Layer { bitmap: 0, at };
            }
            GdipGraphicsClear(graphics, 0);
            GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
            GdipSetPixelOffsetMode(graphics, PixelOffsetModeHighQuality);
            GdipSetInterpolationMode(graphics, InterpolationModeHighQualityBicubic);
            GdipTranslateWorldTransform(graphics, -(px(at[0]) as f32), -(px(at[1]) as f32), MatrixOrderPrepend);
            draw(&Canvas { graphics });
            GdipDeleteGraphics(graphics);
        }
        Layer { bitmap: bitmap as usize, at }
    }

    /// Drawn on `c` moved by `dx`, `dy` (page units), scaled by `sx`, `sy`
    /// about its middle, and with `alpha` (0 to 1) of its opacity.
    fn put(&self, c: &Canvas, dx: f32, dy: f32, sx: f32, sy: f32, alpha: f32) {
        if self.bitmap == 0 || alpha <= 0.002 {
            return;
        }
        let k = scale();
        let (w, h) = (px(self.at[2]).max(1) as f32, px(self.at[3]).max(1) as f32);
        let cx = px(self.at[0]) as f32 + w / 2.0 + dx * k;
        let cy = px(self.at[1]) as f32 + h / 2.0 + dy * k;
        let (dw, dh) = (w * sx, h * sy);
        // At rest it is a plain copy, pixel for pixel.
        if alpha >= 0.998 && dx == 0.0 && dy == 0.0 && sx == 1.0 && sy == 1.0 {
            // SAFETY: our bitmap drawn on a live canvas.
            unsafe {
                GdipDrawImageRectI(c.graphics, self.bitmap as *mut GpImage, px(self.at[0]), px(self.at[1]), w as i32, h as i32);
            }
            return;
        }
        // Opaque, it is drawn without image attributes, whose path in GDI+
        // costs more; every layer is transparent at its edges, so none shows
        // a fringe there.
        // SAFETY: attributes of ours for one draw of our bitmap on a live canvas.
        unsafe {
            let mut attributes = null_mut();
            if alpha < 0.998 {
                GdipCreateImageAttributes(&mut attributes);
                // Edges sample themselves, not the transparent outside.
                GdipSetImageAttributesWrapMode(attributes, WrapModeTileFlipXY, 0, 0);
                let mut matrix = ColorMatrix { m: [0.0; 25] };
                matrix.m[0] = 1.0;
                matrix.m[6] = 1.0;
                matrix.m[12] = 1.0;
                matrix.m[18] = alpha;
                matrix.m[24] = 1.0;
                GdipSetImageAttributesColorMatrix(
                    attributes,
                    ColorAdjustTypeDefault,
                    1,
                    &matrix,
                    null(),
                    ColorMatrixFlagsDefault,
                );
            }
            GdipDrawImageRectRect(
                c.graphics,
                self.bitmap as *mut GpImage,
                cx - dw / 2.0,
                cy - dh / 2.0,
                dw,
                dh,
                0.0,
                0.0,
                w,
                h,
                UnitPixel,
                attributes,
                0,
                null_mut(),
            );
            if !attributes.is_null() {
                GdipDisposeImageAttributes(attributes);
            }
        }
    }
}

impl Drop for Layer {
    fn drop(&mut self) {
        if self.bitmap != 0 {
            // SAFETY: our bitmap, released once.
            unsafe { GdipDisposeImage(self.bitmap as *mut GpImage) };
        }
    }
}

/// The pieces that move.
struct Layers {
    backdrop: Backdrop,
    top: Layer,
    bottom: Layer,
    logo: Layer,
    title: Layer,
    subtitle: Layer,
    pill: Layer,
}

impl Layers {
    fn new(s: &State) -> Layers {
        let a = assets();
        let pill_at = WIDGETS.iter().find(|w| w.what == What::HomeSummary).map_or([0, 0, 1, 1], |w| w.at);
        Layers {
            backdrop: Backdrop::new(),
            top: Layer::new([0, 0, WIDTH, TOP_H], 3, |c| draw_top_bar(c, s, a)),
            bottom: Layer::new([0, BOTTOM_Y, WIDTH, BOTTOM_H], 3, |c| draw_bottom_bar(c, s)),
            logo: Layer::new(HOME_LOGO_AT, 4, |c| c.image_disc(a.logo, HOME_LOGO_AT)),
            title: Layer::new(HOME_TITLE_AT, 8, home_title),
            subtitle: Layer::new(HOME_SUBTITLE_AT, 8, home_subtitle),
            pill: Layer::new(pill_at, 4, |c| home_pill(c, s)),
        }
    }
}

/// The frame `t` ms in, on `c` and its `pixels` (as many as the backdrop's).
/// Everything settles before `LENGTH_MS`, where this is `draw`'s Home page.
fn scene(c: &Canvas, l: &Layers, t: f32, pixels: *mut u32) {
    // Moving layers are filtered quickly; at rest they are copied (`Layer::put`).
    // SAFETY: a live canvas.
    unsafe { GdipSetInterpolationMode(c.graphics, InterpolationModeBilinear) };

    // The waterfront pushes in out of the dusk, written straight into the
    // window's pixels: GDI+ took 14 ms a frame to scale it.
    let push = ease_out_cubic(progress(t, 0.0, LENGTH_MS));
    let zoom = 1.0 + 0.07 * (1.0 - push);
    // SAFETY: GDI+ has finished what it was asked to draw before the pixels
    // are written, and draws nothing while `out` lives.
    unsafe {
        GdipFlush(c.graphics, FlushIntentionSync);
        let out = std::slice::from_raw_parts_mut(pixels, l.backdrop.pixels.len());
        l.backdrop.zoomed(out, if zoom < 1.0005 { 1.0 } else { zoom });
    }
    let veil = 1.0 - ease_out_quad(progress(t, 0.0, 900.0));
    if veil > 0.0 {
        c.fill_rect_argb([0, 0, WIDTH, HEIGHT], fade(0xff00_0000 | NIGHT_RGB, veil));
    }
    home_vignettes(c, ease_out_quad(progress(t, 100.0, 800.0)));

    // The glow blooms past its size and brightness, then settles.
    let bloom = ease_out_cubic(progress(t, 60.0, 760.0));
    let swell = bump(progress(t, 300.0, 1250.0));
    home_glow(c, 0.55 + 0.45 * bloom + 0.12 * swell, bloom + 0.8 * swell);
    ring(c, t, 300.0, 720.0, ROSE_BRIGHT, 0.8);
    ring(c, t, 440.0, 820.0, ORANGE, 0.55);

    // The paw: in from smaller, a touch past its size, back.
    let p = progress(t, 120.0, 780.0);
    let size = 0.8 + 0.2 * ease_out_back(p);
    l.logo.put(c, 0.0, 0.0, size, size, ease_out_quad(progress(t, 120.0, 520.0)));
    sweep(c, progress(t, 560.0, 1100.0));
    embers(c, t);

    // The wordmarks rise and close up, as a title card does.
    let p = ease_out_cubic(progress(t, 520.0, 1040.0));
    l.title.put(c, 0.0, 18.0 * (1.0 - p), 1.0 + 0.1 * (1.0 - p), 1.0, p);
    let p = ease_out_cubic(progress(t, 650.0, 1170.0));
    l.subtitle.put(c, 0.0, 14.0 * (1.0 - p), 1.0 + 0.18 * (1.0 - p), 1.0, p);
    let p = ease_out_cubic(progress(t, 900.0, 1420.0));
    l.pill.put(c, 0.0, 12.0 * (1.0 - p), 1.0, 1.0, p);

    // The bars slide in from the edges, and a light runs out along them.
    let p = ease_out_cubic(progress(t, 740.0, 1240.0));
    l.top.put(c, 0.0, -(TOP_H as f32) * 0.7 * (1.0 - p), 1.0, 1.0, p);
    let p = ease_out_cubic(progress(t, 800.0, 1300.0));
    l.bottom.put(c, 0.0, BOTTOM_H as f32 * 0.7 * (1.0 - p), 1.0, 1.0, p);
    streak(c, t - 820.0, TOP_H);
    streak(c, t - 880.0, BOTTOM_Y);

    // The window's hairline frame, as `draw` ends.
    let p = ease_out_quad(progress(t, 900.0, 1400.0));
    c.stroke_round_argb([0, 0, WIDTH - 1, HEIGHT - 1], 0, 1.0, fade(0x38ffffff, p));
}

/// The background picture at the window's size, as `draw` paints it, in
/// GDI+'s premultiplied pixels.
struct Backdrop {
    pixels: Vec<u32>,
    w: usize,
    h: usize,
}

impl Backdrop {
    fn new() -> Backdrop {
        let (w, h) = (px(WIDTH).max(1) as usize, px(HEIGHT).max(1) as usize);
        let mut pixels = vec![0xff00_0000 | NIGHT_RGB; w * h];
        let a = assets();
        if a.background != 0 {
            // SAFETY: a bitmap over our pixels and a graphics of ours, both
            // released here, while the pixels outlive them.
            unsafe {
                let mut bitmap = null_mut();
                let stride = (w * 4) as i32;
                let scan0 = pixels.as_mut_ptr().cast();
                if GdipCreateBitmapFromScan0(w as i32, h as i32, stride, PIXEL_FORMAT_32BPP_PARGB, scan0, &mut bitmap) == Ok {
                    let mut graphics = null_mut();
                    if GdipGetImageGraphicsContext(bitmap.cast(), &mut graphics) == Ok {
                        GdipSetPixelOffsetMode(graphics, PixelOffsetModeHighQuality);
                        GdipSetInterpolationMode(graphics, InterpolationModeHighQualityBicubic);
                        Canvas { graphics }.image(a.background, [0, 0, WIDTH, HEIGHT]);
                        GdipDeleteGraphics(graphics);
                    }
                    GdipDisposeImage(bitmap.cast());
                }
            }
        }
        Backdrop { pixels, w, h }
    }

    /// Into `out` (as many pixels), `zoom` times its size about the middle,
    /// mixed from the four nearest; at 1 it is a copy, so the last frame is
    /// the page's own background.
    fn zoomed(&self, out: &mut [u32], zoom: f32) {
        if zoom <= 1.0 {
            out.copy_from_slice(&self.pixels);
            return;
        }
        let cols = taps(self.w, zoom);
        let rows = taps(self.h, zoom);
        let (lo, hi) = (cols.first().map_or(0, |c| c.0), cols.last().map_or(0, |c| c.1));
        // Each row is mixed down from its two source rows once, then across.
        let mut down = vec![0u32; self.w];
        for (line, &(y0, y1, fy)) in out.chunks_exact_mut(self.w).zip(&rows) {
            let (a, b) = (&self.pixels[y0 * self.w..][..self.w], &self.pixels[y1 * self.w..][..self.w]);
            for x in lo..=hi {
                down[x] = mix(a[x], b[x], fy);
            }
            for (o, &(x0, x1, fx)) in line.iter_mut().zip(&cols) {
                *o = mix(down[x0], down[x1], fx);
            }
        }
    }
}

/// For each of `n` places zoomed `zoom` times about the middle: the source
/// places either side, and the second's share out of 256.
fn taps(n: usize, zoom: f32) -> Vec<(usize, usize, u32)> {
    let half = n as f32 / 2.0;
    let last = n.saturating_sub(1);
    (0..n)
        .map(|i| {
            let s = (half + (i as f32 + 0.5 - half) / zoom - 0.5).clamp(0.0, last as f32);
            let i0 = s as usize;
            (i0, (i0 + 1).min(last), ((s - i0 as f32) * 256.0) as u32)
        })
        .collect()
}

/// Premultiplied pixels `a` and `b` mixed, `f` (0 to 255) parts of 256 `b`.
fn mix(a: u32, b: u32, f: u32) -> u32 {
    let g = 256 - f;
    let rb = (((a & 0x00ff_00ff) * g + (b & 0x00ff_00ff) * f) >> 8) & 0x00ff_00ff;
    let ag = (((a >> 8) & 0x00ff_00ff) * g + ((b >> 8) & 0x00ff_00ff) * f) & 0xff00_ff00;
    rb | ag
}

/// A ring out from the paw's edge, `from` ms in for `length` ms.
fn ring(c: &Canvas, t: f32, from: f32, length: f32, rgb: u32, strength: f32) {
    let p = progress(t, from, from + length);
    if p <= 0.0 || p >= 1.0 {
        return;
    }
    let e = ease_out_cubic(p);
    let k = scale();
    let (cx, cy) = logo_middle();
    let r = ((HOME_MARK / 2 + 6) as f32 + 150.0 * e) * k;
    let width = (3.0 * (1.0 - e) + 0.6) * k;
    let argb = fade(0xff00_0000 | rgb, (1.0 - p).powf(1.4) * strength);
    // SAFETY: a pen of ours on a live canvas.
    unsafe {
        let mut pen = null_mut();
        GdipCreatePen1(argb, width, UnitPixel, &mut pen);
        GdipDrawEllipse(c.graphics, pen, cx * k - r, cy * k - r, r * 2.0, r * 2.0);
        GdipDeletePen(pen);
    }
}

/// A band of light across the paw's disc, from its top left to its bottom
/// right, `p` of the way.
fn sweep(c: &Canvas, p: f32) {
    if p <= 0.0 || p >= 1.0 {
        return;
    }
    let k = scale();
    let [x, y, d, _] = HOME_LOGO_AT.map(|v| v as f32 * k);
    let u = -0.35 + 1.7 * ease_in_out_sine(p);
    let (bx, by) = (x + d * u, y + d * u);
    // Long enough that the gradient's repeats never reach the disc.
    let reach = d * 3.0;
    let step = std::f32::consts::FRAC_1_SQRT_2 * reach;
    let from = PointF { X: bx - step, Y: by - step };
    let to = PointF { X: bx + step, Y: by + step };
    let half = 0.16 * d / (2.0 * reach);
    let peak = fade(0xffff_ffff, 0.42 * (PI * p).sin());
    let colours = [0x00ff_ffffu32, 0x00ff_ffff, peak, 0x00ff_ffff, 0x00ff_ffff];
    let at = [0.0f32, 0.5 - half, 0.5, 0.5 + half, 1.0];
    // SAFETY: a clip path and a brush of ours on a live canvas, released here.
    unsafe {
        let mut path = null_mut();
        GdipCreatePath(FillModeAlternate, &mut path);
        GdipAddPathEllipse(path, x, y, d, d);
        GdipSetClipPath(c.graphics, path, CombineModeReplace);
        let mut brush = null_mut();
        GdipCreateLineBrush(&from, &to, colours[0], colours[4], WrapModeTileFlipXY, &mut brush);
        GdipSetLinePresetBlend(brush, colours.as_ptr(), at.as_ptr(), colours.len() as i32);
        GdipFillRectangle(c.graphics, brush.cast(), x, y, d, d);
        GdipDeleteBrush(brush.cast());
        GdipResetClip(c.graphics);
        GdipDeletePath(path);
    }
}

/// Sparks that rise from around the paw and burn out, each its own way
/// (fixed, so every opening is the same).
fn embers(c: &Canvas, t: f32) {
    const COUNT: u32 = 30;
    let k = scale();
    let (cx, cy) = logo_middle();
    for i in 0..COUNT {
        let r = |n: u32| unit(i * 8 + n);
        // Born 200 to 650 ms in, gone by 1480.
        let born = 200.0 + r(0) * 450.0;
        let life = 500.0 + r(1) * 330.0;
        let age = (t - born) / life;
        if !(0.0..1.0).contains(&age) {
            continue;
        }
        let angle = r(2) * TAU;
        let out = 72.0 + r(3) * 58.0;
        let rise = 40.0 + r(4) * 90.0;
        let e = ease_out_quad(age);
        let x = cx + angle.cos() * (out * 1.15 + 18.0 * e) + (age * 6.0 + r(5) * TAU).sin() * 5.0;
        let y = cy + angle.sin() * out * 0.85 - rise * e;
        let size = 1.2 + r(6) * 2.2;
        let alpha = (age / 0.15).min(1.0) * (1.0 - age).powf(1.6);
        let rgb = match r(7) {
            v if v < 0.55 => ROSE_BRIGHT,
            v if v < 0.85 => ORANGE,
            v if v < 0.95 => ROSE,
            _ => TEAL,
        };
        dot(c, x * k, y * k, size * 3.2 * k, fade(0xff00_0000 | rgb, alpha * 0.22));
        dot(c, x * k, y * k, size * k, fade(0xff00_0000 | rgb, alpha * 0.95));
        dot(c, x * k, y * k, size * 0.45 * k, fade(0xffff_ffff, alpha * 0.8));
    }
}

/// A light that runs out from the middle along the bar edge at `y`, `t` ms
/// after it starts, then fades into the edge.
fn streak(c: &Canvas, t: f32, y: i32) {
    let grow = ease_out_cubic(progress(t, 0.0, 440.0));
    let left = 1.0 - progress(t, 360.0, 640.0);
    if grow <= 0.0 || left <= 0.0 {
        return;
    }
    let mid = WIDTH / 2;
    let half = ((WIDTH / 2) as f32 * grow).round() as i32;
    if half < 2 {
        return;
    }
    for (height, argb) in [(7, fade(0xff00_0000 | ROSE_BRIGHT, 0.32 * left)), (1, fade(0xffff_d6e6, left))] {
        let top = y - height / 2;
        c.gradient_h_argb([mid - half, top, half, height], 0, argb & 0x00ff_ffff, argb);
        c.gradient_h_argb([mid, top, half, height], 0, argb, argb & 0x00ff_ffff);
    }
    let k = scale();
    let head = fade(0xffff_f0f6, left * (1.0 - 0.4 * grow));
    for x in [mid - half, mid + half] {
        dot(c, x as f32 * k, y as f32 * k, 2.4 * k, head);
        dot(c, x as f32 * k, y as f32 * k, 6.0 * k, fade(0xff00_0000 | ROSE_BRIGHT, 0.3 * left));
    }
}

/// A filled circle at device pixels `x`, `y`.
fn dot(c: &Canvas, x: f32, y: f32, r: f32, argb: u32) {
    if argb >> 24 == 0 {
        return;
    }
    // SAFETY: a brush of ours on a live canvas.
    unsafe {
        let mut brush = null_mut();
        GdipCreateSolidFill(argb, &mut brush);
        GdipFillEllipse(c.graphics, brush.cast(), x - r, y - r, r * 2.0, r * 2.0);
        GdipDeleteBrush(brush.cast());
    }
}

/// The paw's middle, in page units.
fn logo_middle() -> (f32, f32) {
    let [x, y, w, h] = HOME_LOGO_AT;
    (x as f32 + w as f32 / 2.0, y as f32 + h as f32 / 2.0)
}

/// Device pixels to a page unit.
fn scale() -> f32 {
    DPI.load(Ordering::Relaxed) as f32 / 96.0
}

/// How far `t` is from `from` to `to`, 0 to 1.
fn progress(t: f32, from: f32, to: f32) -> f32 {
    ((t - from) / (to - from)).clamp(0.0, 1.0)
}

fn ease_out_quad(p: f32) -> f32 {
    1.0 - (1.0 - p) * (1.0 - p)
}

fn ease_out_cubic(p: f32) -> f32 {
    1.0 - (1.0 - p).powi(3)
}

/// Out past 1 and back, as a thing with weight lands.
fn ease_out_back(p: f32) -> f32 {
    const C1: f32 = 1.70158;
    const C3: f32 = C1 + 1.0;
    1.0 + C3 * (p - 1.0).powi(3) + C1 * (p - 1.0).powi(2)
}

fn ease_in_out_sine(p: f32) -> f32 {
    -((PI * p).cos() - 1.0) / 2.0
}

/// Up from 0 and back to 0 over `p`, smoothly at both ends.
fn bump(p: f32) -> f32 {
    (PI * p).sin().powi(2)
}

/// A fixed number from 0 to 1 for `n`.
fn unit(n: u32) -> f32 {
    let mut x = n.wrapping_mul(0x9e37_79b9) ^ 0x85eb_ca6b;
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    (x >> 8) as f32 / (1u32 << 24) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_curve_ends_where_the_page_is() {
        for f in [ease_out_quad, ease_out_cubic, ease_out_back, ease_in_out_sine] {
            assert!(f(0.0).abs() < 1e-6);
            assert!((f(1.0) - 1.0).abs() < 1e-6);
        }
        assert!(bump(0.0).abs() < 1e-6 && bump(1.0).abs() < 1e-6);
        assert!((0..1000).map(unit).all(|v| (0.0..1.0).contains(&v)));
    }

    #[test]
    fn the_zoom_mixes_inside_the_picture() {
        assert_eq!(mix(0xff10_2030, 0xff10_2030, 0), 0xff10_2030);
        assert_eq!(mix(0xff00_0000, 0xffff_ffff, 128), 0xff7f_7f7f);
        assert_eq!(mix(0x0000_0000, 0xffff_ffff, 255), 0xfefe_fefe);
        for zoom in [1.0, 1.0004, 1.03, 1.07] {
            let taps = taps(1152, zoom);
            assert!(taps.iter().all(|&(a, b, f)| a <= b && b < 1152 && f < 256));
        }
        let identity = taps(648, 1.0);
        assert!(identity.iter().enumerate().all(|(i, &(a, _, f))| a == i && f == 0));
    }

    #[test]
    fn embers_are_gone_before_the_end() {
        for i in 0..30u32 {
            let born = 200.0 + unit(i * 8) * 450.0;
            let life = 500.0 + unit(i * 8 + 1) * 330.0;
            assert!(born + life < LENGTH_MS, "ember {i}");
        }
    }
}
