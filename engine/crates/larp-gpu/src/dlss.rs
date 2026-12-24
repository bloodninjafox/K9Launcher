//! NVIDIA DLSS, AMD FSR, or Intel XeSS in place of the title's FidelityFX upscaler
//! (on by default; `LARP_UPSCALER=off` leaves the title as it is).
//!
//! The title calls FidelityFX through four imports of
//! `amd_fidelityfx_loader_xbox.dll`; `apps/larp` puts [`create_context`],
//! [`destroy_context`], [`query`] and [`dispatch`] in their slots, so the
//! console's FidelityFX code never runs. The descriptions are FidelityFX's
//! public API (`ffx_api.h`, `ffx_upscale.h`): a context is an object of
//! ours, made for DLSS, for FSR ([`crate::fsr`]), or for XeSS ([`crate::xess`]) as the upscaler taken
//! when the title makes it. On a DLSS context the jitter queries are
//! answered as FSR answers them, and a dispatch is a DLSS evaluation
//! recorded into the title's host list where the dispatch stands; on an
//! FSR context both are AMD's runtime's. The title picks the FidelityFX path
//! only on a Series S; `apps/larp` detours its pick, after [`prepare`]
//! or [`crate::fsr::prepare`] said one of the two is ready.
//!
//! Which upscaler answers (the title's own, DLSS or FSR), and at what part
//! of the output size the title renders for DLSS or FSR, is asked for at any
//! time ([`ask_upscaler`], [`ask_scale`]: the layer's settings) and taken up
//! where the title takes up its own
//! settings: at its start and at its frame reset, which makes the
//! render-size targets, the upscaler and its context again from sizes it
//! asks for anew: every reset
//! destroys the title's FidelityFX context and makes it again (its callback
//! 18, "FidelityFX upscaler (FSR)"), so a change between DLSS and FSR is
//! a context of the other kind. The reset's
//! callback that sets those sizes is detoured ([`resetting`]) and what is
//! asked is taken there, so every size the reset reads is the new one and
//! none read before it is; outside a reset the title is answered as it was
//! at the last. A change asks the title for the reset by the request its
//! own settings raise, on the title's render thread as it begins a frame
//! ([`render_frame_begins`]). The thread matters: the render thread tests
//! the request twice at a frame's end, before and after it lets the update
//! thread go on. A reset found at the first test runs while the update
//! thread waits; one found only at the second runs while the update thread
//! builds the next frame, which is then recorded with pointers the reset
//! freed (the cascade shadows' shader instance, for one). Raised on the
//! render thread at its frame's begin, the request is there at the first test.
//!
//! NGX is called by function pointer from the driver's core library
//! (`_nvngx.dll`), not linked: nothing of NVIDIA's is part of this program.
//! Its parameter maps are a C++ interface, called through its table of
//! virtual functions, whose layout is checked at start ([`Layout`]).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::Interface;

use crate::object::This;

// Ray Reconstruction and guide shaders adapted from TrustNo1/Darner.
pub(crate) mod rr;
pub use rr::set_reflection_quality;

/// The title has validated and installed its reflection patches.
pub fn set_reflection_routes(current_color: bool, direct_owners: bool) {
    crate::draw::set_reflection_routes(current_color, direct_owners);
    if rr::ready() {
        rr::warm_pipelines();
    }
}

/// Startup capability check, before the title selects its shader variants.
pub fn rr_ready() -> bool {
    rr::available() && asked_upscaler() == DLSS && crate::bvh::hooked()
}

/// The title's upscaler is answered by DLSS or FSR where the host has one
/// (checked when the title loads; with neither, the title keeps its own).
/// `LARP_UPSCALER=off` leaves the title's own, unhooked.
pub fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_UPSCALER").map_or(true, |v| !v.trim().eq_ignore_ascii_case("off")))
}

/// The title's reactive mask (where its smoke, sparks, fire and other
/// see-through surfaces drawn without motion vectors are) handed to DLSS as
/// its bias toward the current colour, so those surfaces are not smeared
/// from the frames before (`DLSS.Input.Bias.Current.Color.Mask`); on by
/// default, `LARP_DLSS_REACTIVE=off` leaves it out as before.
fn reactive_wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_DLSS_REACTIVE").map_or(true, |v| !v.trim().eq_ignore_ascii_case("off")))
}

/// The legacy state of a compute shader's read.
const NON_PIXEL_SHADER_READ: u32 = 0x40;

/// The title's dispatches since the start.
static DISPATCHES: AtomicU64 = AtomicU64::new(0);

/// Dispatches given the reactive mask, and those that named none.
static REACTIVE_GIVEN: AtomicU64 = AtomicU64::new(0);
static REACTIVE_NONE: AtomicU64 = AtomicU64::new(0);

/// The upscalers: the title's own (TAA2), DLSS, FSR, XeSS.
pub const OWN: u32 = 0;
pub const DLSS: u32 = 1;
pub const FSR: u32 = 2;
pub const XESS: u32 = 3;
/// Asked for: the default ([`ask_upscaler`]).
const DEFAULT: u32 = u32::MAX;

/// What is asked for: the upscaler, and the render size as a part of the
/// output size (an `f32`'s bits).
static ASKED_UPSCALER: AtomicU32 = AtomicU32::new(DEFAULT);
static ASKED_SCALE: AtomicU32 = AtomicU32::new(0x3F00_0000);

/// What the title is answered with: the scale's bits, the upscaler above
/// them ([`UPSCALER_SHIFT`]); nothing until the title first asks.
static TAKEN: AtomicU64 = AtomicU64::new(NOT_TAKEN);
const NOT_TAKEN: u64 = u64::MAX;
const UPSCALER_SHIFT: u32 = 32;

/// Why DLSS, FSR, and XeSS, by their number less one, cannot answer in this run.
static MISSING: [OnceLock<String>; 3] = [const { OnceLock::new() }; 3];

/// The title's request for its frame reset (`g_frame_reset_request`, a
/// byte), as an address; 0 where the reset is not hooked, and what is asked
/// later than the start is then for the next start.
static RESET_REQUEST: AtomicUsize = AtomicUsize::new(0);

/// The title's render thread tells its frames' begins
/// ([`render_frame_begins`]); without them the request is not raised.
static RENDER_THREAD: AtomicBool = AtomicBool::new(false);

/// Why neither DLSS nor FSR answers in this run, where neither can.
static NOT_USED: OnceLock<String> = OnceLock::new();

/// Both sides of the title's render size are multiples of this: it makes
/// targets of a half, a quarter and a sixteenth of the size rounding down
/// and counts the 16-pixel tiles they hold rounding up.
const GRID: i32 = 16;

/// Whether `upscaler` can answer in this run.
fn ready(upscaler: u32) -> bool {
    match upscaler {
        DLSS => NGX.get().is_some(),
        FSR => crate::fsr::ready(),
        XESS => crate::xess::ready(),
        _ => true,
    }
}

fn name(upscaler: u32) -> &'static str {
    match upscaler {
        DLSS => "DLSS",
        FSR => "FSR",
        XESS => "XeSS",
        _ => "the title's own",
    }
}

/// The upscaler of what is asked or taken.
fn upscaler_of(taken: u64) -> u32 {
    (taken >> UPSCALER_SHIFT) as u32
}

/// The upscaler asked for, as it can answer: the default is DLSS where it
/// is ready, else FSR where it is, else the title's own; one asked that is
/// not ready leaves the title's own ([`status`] says why).
fn asked_upscaler() -> u32 {
    match ASKED_UPSCALER.load(Relaxed) {
        DEFAULT => [DLSS, FSR].into_iter().find(|&u| ready(u)).unwrap_or(OWN),
        u if ready(u) => u,
        _ => OWN,
    }
}

fn asked_for() -> u64 {
    u64::from(ASKED_SCALE.load(Relaxed)) | u64::from(asked_upscaler()) << UPSCALER_SHIFT
}

/// Asks for an upscaler: [`OWN`], [`DLSS`], [`FSR`], or [`XESS`]; `None`
/// (or any other number) for the default. From any thread, taken at the
/// title's frame reset (module comment).
pub fn ask_upscaler(which: Option<u32>) {
    let which = which.filter(|w| matches!(*w, OWN | DLSS | FSR | XESS)).unwrap_or(DEFAULT);
    ASKED_UPSCALER.store(which, Relaxed);
}

/// `upscaler` ([`DLSS`] or [`FSR`]) cannot answer in this run: why, for
/// [`status`].
pub fn missing(upscaler: u32, why: &str) {
    if let Some(slot) = upscaler.checked_sub(1).and_then(|i| MISSING.get(i as usize)) {
        let _ = slot.set(why.to_owned());
    }
}

/// Asks for a render size of `scale` of the output size (to the title's
/// grid: [`render_size`]); from any thread, taken at the title's frame
/// reset.
pub fn ask_scale(scale: f64) {
    ASKED_SCALE.store((scale as f32).to_bits(), Relaxed);
}

/// The title's frame reset is hooked ([`resetting`] is called from it) and
/// its request is the byte at `request`.
pub fn reset_hooked(request: usize) {
    RESET_REQUEST.store(request, Relaxed);
}

/// The begin of the render thread's frames is hooked
/// ([`render_frame_begins`] is called from it).
pub fn render_thread_hooked() {
    RENDER_THREAD.store(true, Relaxed);
}

/// Neither DLSS nor FSR can answer in this run: why, for [`status`].
pub fn not_used(why: &str) {
    let _ = NOT_USED.set(why.to_owned());
}

/// What is asked for is taken while the title runs.
pub fn live() -> bool {
    NOT_USED.get().is_none() && RESET_REQUEST.load(Relaxed) != 0 && RENDER_THREAD.load(Relaxed)
}

/// For the settings menu: how the upscaler stands against what was asked
/// for: which answers (and FSR's version), why one asked is not there, or
/// when what is asked is taken; empty with nothing to say.
pub fn status() -> String {
    if let Some(why) = NOT_USED.get() {
        return format!("Not there: {why}.");
    }
    let mut said = Vec::new();
    let asked = ASKED_UPSCALER.load(Relaxed);
    if matches!(asked, DLSS | FSR | XESS) && !ready(asked) {
        let why = MISSING[asked as usize - 1].get().map_or("not readied", String::as_str);
        said.push(format!("{} not there: {why}.", name(asked)));
    }
    match TAKEN.load(Relaxed) {
        taken if taken != NOT_TAKEN && taken != asked_for() => {
            said.push(if live() { "Waits for the title's frame reset." } else { "Taken at the next start." }.to_owned());
        }
        taken => match upscaler_of(if taken == NOT_TAKEN { asked_for() } else { taken }) {
            DLSS => said.push("DLSS answers.".to_owned()),
            FSR => said.push(crate::fsr::version().map_or("FSR answers.".to_owned(), |v| format!("FSR {v} answers."))),
            XESS => said.push(crate::xess::version().map_or("XeSS answers.".to_owned(), |v| format!("XeSS {v} answers."))),
            _ => {}
        },
    }
    said.join(" ")
}

/// What the title is answered with: at its first question what is asked,
/// from then on what its last frame reset took ([`resetting`]).
fn taken() -> u64 {
    let asked = asked_for();
    match TAKEN.compare_exchange(NOT_TAKEN, asked, Relaxed, Relaxed) {
        Ok(_) => asked,
        Err(taken) => taken,
    }
}

/// The title's render thread begins a frame: while what is asked is not
/// what the title was answered with, its request for the frame reset is
/// raised, here and on this thread so that the frame's end finds it at its
/// first test (module comment), and at every frame until the reset has
/// taken it.
pub fn render_frame_begins() {
    let_go_old_kept();
    let request = RESET_REQUEST.load(Relaxed);
    let taken = TAKEN.load(Relaxed);
    if request != 0 && taken != NOT_TAKEN && taken != asked_for() {
        // SAFETY: the title's global in its mapped image, a byte its own
        // code sets to 1 (`frame_reset_request`) and reads on its update
        // and render threads.
        unsafe { (request as *mut u8).write_volatile(1) };
    }
}

/// The upscaler that answers as the title was last told, or as asked
/// before it was told anything (for the settings menu): [`OWN`], [`DLSS`]
/// or [`FSR`].
pub(crate) fn upscaler() -> u32 {
    upscaler_of(match TAKEN.load(Relaxed) {
        NOT_TAKEN => asked_for(),
        taken => taken,
    })
}

/// Whether DLSS or FSR is asked for and can answer instead of the title's
/// own temporal upscaler (ported from gamingwithhomie/larp b76c36c, as
/// POLSKAGUROM carries it): with `LARP_KEEP_GAME_TAA=0` the title's TAA
/// pass then goes off.
pub fn external_active() -> bool {
    NOT_USED.get().is_none() && upscaler_of(asked_for()) != OWN
}

/// The LOD bias for the title's textures while DLSS or FSR renders below
/// the output size: log2 of the render size over the output size, as
/// NVIDIA's DLSS guide asks, so textures keep the output's detail rather
/// than the render size's (the title's samplers carry none of their own:
/// 7095 of 7101 with a linear mip filter had 0, logged 2026-12-07); 0 with
/// the title's own upscaler. `LARP_DLSS_MIP_BIAS`: 0 or off for none, a
/// number for that bias (-3 to 1).
pub(crate) fn mip_bias() -> f32 {
    static ASKED: OnceLock<Option<f32>> = OnceLock::new();
    let asked = *ASKED.get_or_init(|| match std::env::var("LARP_DLSS_MIP_BIAS") {
        Ok(v) if v.trim().eq_ignore_ascii_case("off") => Some(0.0),
        Ok(v) => v.trim().parse::<f32>().ok().filter(|b| b.is_finite()).map(|b| b.clamp(-3.0, 1.0)),
        Err(_) => None,
    });
    if let Some(bias) = asked {
        return bias;
    }
    let taken = match TAKEN.load(Relaxed) {
        NOT_TAKEN => asked_for(),
        taken => taken,
    };
    if upscaler_of(taken) == OWN || NOT_USED.get().is_some() {
        return 0.0;
    }
    let scale = f32::from_bits(taken as u32);
    if scale > 0.0 && scale < 1.0 { scale.log2() } else { 0.0 }
}

/// DLSS or FSR answers as the title was last told, or as asked before it
/// was told anything (for the settings menu).
pub(crate) fn on() -> bool {
    upscaler() != OWN
}

/// The title's frame reset is about to set its output and render size, the
/// first thing it makes again: what is asked is taken from here on.
pub fn resetting() {
    crate::slotfree::frame_reset();
    let asked = asked_for();
    let was = TAKEN.swap(asked, Relaxed);
    if was != asked {
        tracing::info!(
            upscaler = name(upscaler_of(asked)),
            scale = f32::from_bits(asked as u32),
            "upscaler: the settings' choice taken at the title's frame reset"
        );
    }
}

/// DLSS or FSR answers in place of the title's own upscaler (for the
/// detour of its pick): the layer answers the title's FidelityFX path.
pub fn answers() -> bool {
    upscaler_of(taken()) != OWN
}

/// The render size on the path DLSS or FSR answers for an output of `width` x
/// `height`: each side the scale taken of the output's, to the nearest
/// line of the title's grid ([`GRID`]) that is not past the output's.
pub fn render_size(width: i32, height: i32) -> (i32, i32) {
    let scale = f64::from(f32::from_bits(taken() as u32));
    let side = |output: i32| {
        let lines = (f64::from(output) * scale / f64::from(GRID) + 0.5).floor() as i32;
        lines.min(output / GRID).max(1) * GRID
    };
    (side(width), side(height))
}

// FidelityFX API constants (`ffx_api.h`, `ffx_upscale.h`).
const FFX_OK: u32 = 0;
const FFX_ERROR: u32 = 1;
const FFX_UNKNOWN_DESCTYPE: u32 = 2;
const FFX_PARAMETER: u32 = 6;
const CREATE_UPSCALE: u64 = 0x0001_0000;
const DISPATCH_UPSCALE: u64 = 0x0001_0001;
const QUERY_PHASE_COUNT: u64 = 0x0001_0004;
const QUERY_JITTER_OFFSET: u64 = 0x0001_0005;
const QUERY_GPU_MEMORY: u64 = 0x0001_0008;
/// `FFX_UPSCALE_ENABLE_*` create flags.
const FFX_HDR: u32 = 1 << 0;
const FFX_DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const FFX_MV_JITTERED: u32 = 1 << 2;
const FFX_DEPTH_INVERTED: u32 = 1 << 3;
const FFX_AUTO_EXPOSURE: u32 = 1 << 5;

// NGX constants (`nvsdk_ngx_defs.h`).
const NGX_VERSION_API: u32 = 0x15;
const NGX_ENGINE_CUSTOM: i32 = 0;
const NGX_FEATURE_SUPER_SAMPLING: i32 = 1;
const NGX_FEATURE_RAY_RECONSTRUCTION: i32 = 13;
const DLSS_IS_HDR: i32 = 1 << 0;
const DLSS_MV_LOW_RES: i32 = 1 << 1;
const DLSS_MV_JITTERED: i32 = 1 << 2;
const DLSS_DEPTH_INVERTED: i32 = 1 << 3;
const DLSS_AUTO_EXPOSURE: i32 = 1 << 6;
/// `NVSDK_NGX_DLSS_Hint_Render_Preset_K`: the transformer model's default
/// for DLAA, Quality and Balanced.
const PRESET_M: u32 = 13;

/// `NVSDK_NGX_SUCCEED`.
pub(crate) fn succeeded(result: u32) -> bool {
    result & 0xFFF0_0000 != 0xBAD0_0000
}

// The core's exports (`nvsdk_ngx.h`; `__cdecl`, the Win64 convention).
type InitProjectId = unsafe extern "C" fn(
    project: *const u8,
    engine: i32,
    engine_version: *const u8,
    data_path: *const u16,
    device: *mut c_void,
    version: u32,
    info: *const CommonInfo,
) -> u32;
pub(crate) type GetParams = unsafe extern "C" fn(out: *mut *mut Params) -> u32;
pub(crate) type DestroyParams = unsafe extern "C" fn(params: *mut Params) -> u32;
pub(crate) type CreateFeature =
    unsafe extern "C" fn(list: *mut c_void, feature: i32, params: *mut Params, handle: *mut *mut c_void) -> u32;
pub(crate) type EvaluateFeature =
    unsafe extern "C" fn(list: *mut c_void, handle: *const c_void, params: *const Params, progress: *const c_void) -> u32;
pub(crate) type ReleaseFeature = unsafe extern "C" fn(handle: *mut c_void) -> u32;
type LogCallback = unsafe extern "C" fn(message: *const u8, level: u32, feature: i32);

/// `NVSDK_NGX_FeatureCommonInfo`.
#[repr(C)]
struct CommonInfo {
    paths: *const *const u16,
    path_count: u32,
    internal: *mut c_void,
    log: Option<LogCallback>,
    log_level: u32,
    other_sinks_off: bool,
}

/// `NVSDK_NGX_Parameter`: a C++ object, its virtual function table first.
#[repr(C)]
pub(crate) struct Params {
    vtable: *const usize,
}

/// Where each `Set` and `Get` overload of `NVSDK_NGX_Parameter` is in its
/// table. Declared: `Set` for u64, f32, f64, u32, i32, D3D11, D3D12,
/// pointer, the same eight `Get`, then `Reset`. MSVC places the overloads
/// of one name in reverse order of declaration; which layout the core has
/// is found at start ([`probe`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Layout {
    set_u32: usize,
    set_i32: usize,
    set_f32: usize,
    set_d3d12: usize,
    /// `Set(name, void*)`: a callback of ours (`crate::dlss5`).
    set_void: usize,
    get_u32: usize,
    get_i32: usize,
    get_f32: usize,
    name: &'static str,
}

const LAYOUTS: [Layout; 2] = [
    Layout {
        set_u32: 4,
        set_i32: 3,
        set_f32: 6,
        set_d3d12: 1,
        set_void: 0,
        get_u32: 12,
        get_i32: 11,
        get_f32: 14,
        name: "overloads in reverse order",
    },
    Layout {
        set_u32: 3,
        set_i32: 4,
        set_f32: 1,
        set_d3d12: 6,
        set_void: 7,
        get_u32: 11,
        get_i32: 12,
        get_f32: 9,
        name: "overloads in declared order",
    },
];

/// A parameter map of NGX's and the layout of its table.
#[derive(Clone, Copy)]
pub(crate) struct Map {
    pub(crate) params: *mut Params,
    pub(crate) layout: Layout,
}

impl Map {
    fn slot(&self, index: usize) -> usize {
        // SAFETY: a live map from the core; its table has 17 entries and
        // every index here is below that.
        unsafe { (*self.params).vtable.add(index).read() }
    }

    pub(crate) fn set_u32(&self, name: &std::ffi::CStr, value: u32) {
        // SAFETY: the table's entry for this overload ([`Layout`]).
        let f: unsafe extern "C" fn(*mut Params, *const u8, u32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_u32)) };
        // SAFETY: a live map and a terminated name.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_i32(&self, name: &std::ffi::CStr, value: i32) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, i32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_i32)) };
        // SAFETY: as `set_u32`.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_f32(&self, name: &std::ffi::CStr, value: f32) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, f32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_f32)) };
        // SAFETY: as `set_u32`.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_resource(&self, name: &std::ffi::CStr, value: *mut c_void) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, *mut c_void) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_d3d12)) };
        // SAFETY: as `set_u32`; NGX holds no reference to the resource.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    /// `Set(name, void*)`: a pointer NGX keeps as it is, such as a callback.
    pub(crate) fn set_ptr(&self, name: &std::ffi::CStr, value: *mut c_void) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, *mut c_void) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_void)) };
        // SAFETY: as `set_u32`.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    /// A `Get` overload into eight bytes (wider than any of the kinds read).
    fn get(&self, index: usize, name: &std::ffi::CStr) -> Option<u64> {
        let mut out = 0u64;
        // SAFETY: the table's entry; every overload takes a pointer to at
        // most eight bytes.
        let f: unsafe extern "C" fn(*const Params, *const u8, *mut u64) -> u32 =
            unsafe { std::mem::transmute(self.slot(index)) };
        // SAFETY: a live map, a terminated name and eight writable bytes.
        let result = unsafe { f(self.params, name.as_ptr().cast(), &mut out) };
        succeeded(result).then_some(out)
    }

    pub(crate) fn get_i32(&self, name: &std::ffi::CStr) -> Option<i32> {
        self.get(self.layout.get_i32, name).map(|v| v as u32 as i32)
    }

    pub(crate) fn get_u32(&self, name: &std::ffi::CStr) -> Option<u32> {
        self.get(self.layout.get_u32, name).map(|v| v as u32)
    }
}

/// The core's functions and what init gave.
pub(crate) struct Ngx {
    pub(crate) allocate: GetParams,
    pub(crate) destroy: DestroyParams,
    pub(crate) create: CreateFeature,
    pub(crate) evaluate: EvaluateFeature,
    pub(crate) release: ReleaseFeature,
    pub(crate) layout: Layout,
    preset: u32,
    negate_jitter: bool,
}

// SAFETY: function pointers into the core, and plain values.
unsafe impl Send for Ngx {}
// SAFETY: as above; calls into NGX go under [`LOCK`].
unsafe impl Sync for Ngx {}

static NGX: OnceLock<Ngx> = OnceLock::new();

/// The core, once [`prepare`] made it ready (`crate::dlss5` makes its own
/// feature with it).
pub(crate) fn ngx() -> Option<&'static Ngx> {
    NGX.get()
}

/// NGX's calls are not thread-safe: every one goes under this.
static LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn lock() -> std::sync::MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A UTF-16 string, terminated.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// The folders the registry names for NGX's core, in the order NVIDIA's
/// own loader reads them (`nvsdk_ngx_loader.h`): the driver's keys (a
/// driver installed into the driver store), then the older location, which
/// is the one Wine and Proton set. The loader's first source, a query of
/// the adapter for the same path, is not made.
fn core_folders() -> Vec<String> {
    [
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\Parameters\NGXCore", "NGXPath"),
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\NGXCore", "NGXPath"),
        (r"SOFTWARE\NVIDIA Corporation\Global\NGXCore", "FullPath"),
    ]
    .into_iter()
    .filter_map(|(key, value)| registry_text(key, value))
    .collect()
}

/// A text value under `HKEY_LOCAL_MACHINE`.
fn registry_text(key: &str, value: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    let key = wide(key);
    let value = wide(value);
    let mut buffer = vec![0u16; 1024];
    let mut bytes = (buffer.len() * 2) as u32;
    // SAFETY: terminated strings and a buffer of `bytes` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..len]))
}

/// Loads NGX's core: from the registry's folders, else by name.
fn load_core() -> Result<(usize, String), String> {
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    let mut tried = Vec::new();
    let named = core_folders().into_iter().map(|folder| format!(r"{}\_nvngx.dll", folder.trim_end_matches('\\')));
    for path in named.chain(["_nvngx.dll".to_owned(), "nvngx.dll".to_owned()]) {
        let w = wide(&path);
        // SAFETY: a terminated path.
        let module = unsafe { LoadLibraryW(w.as_ptr()) };
        if !module.is_null() {
            return Ok((module as usize, path));
        }
        tried.push(path);
    }
    Err(format!("no NGX core ({})", tried.join(", ")))
}

fn export(module: usize, name: &std::ffi::CStr) -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: a loaded module and a terminated name.
    match unsafe { GetProcAddress(module as _, name.as_ptr().cast()) } {
        Some(f) => Ok(f as usize),
        None => Err(format!("the NGX core has no {}", name.to_string_lossy())),
    }
}

/// NGX's own log lines (`LARP_DLSS_LOG=1`).
unsafe extern "C" fn ngx_log(message: *const u8, _level: u32, _feature: i32) {
    if message.is_null() {
        return;
    }
    // SAFETY: NGX passes a terminated string, valid for the call.
    let text = unsafe { std::ffi::CStr::from_ptr(message.cast()) };
    tracing::debug!("NGX: the library says: {}", text.to_string_lossy().trim_end());
}

/// Which layout the core's parameter maps have: an integer and a float set
/// and read back on a map of its own. None if neither layout reads them.
fn probe(allocate: GetParams, destroy: DestroyParams) -> Option<Layout> {
    for layout in LAYOUTS {
        let mut params = std::ptr::null_mut();
        // SAFETY: the core's export; it writes the map's pointer.
        if !succeeded(unsafe { allocate(&mut params) }) || params.is_null() {
            return None;
        }
        let map = Map { params, layout };
        map.set_u32(c"larp.probe.u32", 0x1234_5678);
        map.set_f32(c"larp.probe.f32", 2.5);
        let whole = map.get_u32(c"larp.probe.u32") == Some(0x1234_5678)
            && map.get(layout.get_f32, c"larp.probe.f32").map(|v| v as u32) == Some(2.5f32.to_bits());
        // SAFETY: a map from `allocate`.
        unsafe { destroy(params) };
        if whole {
            return Some(layout);
        }
    }
    None
}

/// The preset asked (`LARP_DLSS_PRESET`: a letter or the number), else M.
fn preset() -> u32 {
    match std::env::var("LARP_DLSS_PRESET") {
        Ok(v) => {
            let v = v.trim();
            match v.parse::<u32>() {
                Ok(n) => n,
                Err(_) => match v.to_ascii_uppercase().as_bytes() {
                    [c @ b'A'..=b'O'] => u32::from(c - b'A') + 1,
                    _ => PRESET_M,
                },
            }
        }
        Err(_) => PRESET_M,
    }
}

fn preset_name(preset: u32) -> String {
    match preset {
        1..=15 => char::from(b'A' + (preset - 1) as u8).to_string(),
        n => n.to_string(),
    }
}

/// Makes NGX ready on the host device, before the title runs: loads the
/// core, initialises it with a project identifier, asks whether DLSS is
/// there and checks the parameter maps' layout. Ok: the line to print;
/// Err: why DLSS is not used.
pub fn prepare() -> Result<String, String> {
    let _zone = larp_tracy::zone!("upscaler: prepare");
    let host = crate::host::host().ok_or("no host D3D12 device")?;
    let (module, core) = load_core()?;
    let init = export(module, c"NVSDK_NGX_D3D12_Init_ProjectID")?;
    let get_capability = export(module, c"NVSDK_NGX_D3D12_GetCapabilityParameters")?;
    let allocate = export(module, c"NVSDK_NGX_D3D12_AllocateParameters")?;
    let destroy = export(module, c"NVSDK_NGX_D3D12_DestroyParameters")?;
    let create = export(module, c"NVSDK_NGX_D3D12_CreateFeature")?;
    let evaluate = export(module, c"NVSDK_NGX_D3D12_EvaluateFeature")?;
    let release = export(module, c"NVSDK_NGX_D3D12_ReleaseFeature")?;
    // SAFETY: the core's exports, of these signatures (`nvsdk_ngx.h`).
    let (init, get_capability, allocate, destroy, create, evaluate, release): (
        InitProjectId,
        GetParams,
        GetParams,
        DestroyParams,
        CreateFeature,
        EvaluateFeature,
        ReleaseFeature,
    ) = unsafe {
        (
            std::mem::transmute::<usize, InitProjectId>(init),
            std::mem::transmute::<usize, GetParams>(get_capability),
            std::mem::transmute::<usize, GetParams>(allocate),
            std::mem::transmute::<usize, DestroyParams>(destroy),
            std::mem::transmute::<usize, CreateFeature>(create),
            std::mem::transmute::<usize, EvaluateFeature>(evaluate),
            std::mem::transmute::<usize, ReleaseFeature>(release),
        )
    };
    // The model's folder, searched after the program's own.
    let model = std::env::var("LARP_DLSS_PATH").ok().filter(|p| !p.trim().is_empty());
    // Kept for the run: NGX may look in the folder after init returns.
    let paths: &'static [*const u16] = Box::leak(
        model.as_deref().into_iter().chain(crate::framewarp::search_dir().as_deref().and_then(|p| p.to_str()))
            .map(|p| Box::leak(wide(p).into_boxed_slice()).as_ptr()).collect(),
    );
    let log = std::env::var_os("LARP_DLSS_LOG").is_some_and(|v| v == "1");
    let info: &'static CommonInfo = Box::leak(Box::new(CommonInfo {
        paths: if paths.is_empty() { std::ptr::null() } else { paths.as_ptr() },
        path_count: paths.len() as u32,
        internal: std::ptr::null_mut(),
        log: log.then_some(ngx_log as LogCallback),
        log_level: u32::from(log),
        other_sinks_off: false,
    }));
    // NGX writes its own files (logs) under this folder.
    let data = wide(&std::env::temp_dir().to_string_lossy());
    // A project identifier of ours (GUID form), engine "custom".
    const PROJECT: &std::ffi::CStr = c"6e0c1f52-5b0a-4c1e-9d63-2f1a7c9b4d10";
    // SAFETY: the export, with terminated strings, the live host device and
    // an information block that outlives the call.
    let result = unsafe {
        init(
            PROJECT.as_ptr().cast(),
            NGX_ENGINE_CUSTOM,
            c"1.0".as_ptr().cast(),
            data.as_ptr(),
            host.device.as_raw(),
            NGX_VERSION_API,
            info,
        )
    };
    if !succeeded(result) {
        return Err(format!("NGX init refused ({result:#x}; core {core})"));
    }
    let layout = probe(allocate, destroy).ok_or("NGX's parameter maps have neither known layout")?;
    let mut caps = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { get_capability(&mut caps) };
    if !succeeded(result) || caps.is_null() {
        return Err(format!("NGX gave no capability parameters ({result:#x})"));
    }
    let map = Map { params: caps, layout };
    let available = map.get_i32(c"SuperSampling.Available");
    let old_driver = map.get_i32(c"SuperSampling.NeedsUpdatedDriver");
    let init_result = map.get_i32(c"SuperSampling.FeatureInitResult");
    if crate::framewarp::active() {
        let available = map.get_i32(c"Latewarp.Available");
        let result = map.get_i32(c"Latewarp.FeatureInitResult");
        tracing::info!(target: "larp_gpu::performance", ?available, ?result, "Reflex 2 NGX capabilities");
        #[cfg(test)]
        eprintln!("Latewarp.Available {available:?} result {result:?}");
    }
    let rr_note = rr::probe(map, model.as_deref());
    // SAFETY: a map from `get_capability`, which the caller destroys.
    unsafe { destroy(caps) };
    if old_driver.is_some_and(|v| v != 0) {
        return Err("DLSS needs a newer driver".to_owned());
    }
    if available != Some(1) {
        return Err(format!(
            "DLSS is not available (SuperSampling.Available {available:?}, FeatureInitResult {init_result:?}; \
             model folder {})",
            model.as_deref().unwrap_or("none: LARP_DLSS_PATH unset")
        ));
    }
    let preset = preset();
    let negate_jitter = std::env::var("LARP_DLSS_JITTER").as_deref() == Ok("negate");
    let _ = NGX.set(Ngx {
        allocate,
        destroy,
        create,
        evaluate,
        release,
        layout,
        preset,
        negate_jitter,
    });
    Ok(format!(
        "NGX core {core}, model folder {}, preset {}, parameter maps with {}{}{}",
        model.as_deref().unwrap_or("none (the program's own)"),
        preset_name(preset),
        layout.name,
        if negate_jitter {
            ", jitter negated except at DLAA, where the title's sign is kept (LARP_DLSS_JITTER=title keeps it in every mode)"
        } else {
            ", jitter with the title's sign (LARP_DLSS_JITTER=negate restores the old upscale path)"
        },
        rr_note.map_or(String::new(), |note| format!("; {note}"))
    ))
}

/// The title's mode pick went through the detour: `picked` is what the
/// title's function gave, `answered` what the title is told.
pub fn mode_picked(picked: u32, answered: u32) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if picked != answered && !SAID.swap(true, Relaxed) {
        tracing::debug!(picked, answered, "upscaler: the title's mode pick answered with FidelityFX in place of its own, run by DLSS or FSR");
    }
    FORCED.fetch_add(u64::from(picked != answered), Relaxed);
}

/// A DLSS feature and the parameter map it is evaluated with. Released
/// when the last share goes: the context's, and each host list's that
/// evaluated it ([`crate::host::HostList::hold`]), let go once it has run.
struct Feature {
    handle: usize,
    params: usize,
    history: History,
    /// Render and output size it was made for.
    render: [u32; 2],
    output: [u32; 2],
    /// Made to find the exposure itself (the context's flag, or a dispatch
    /// without an exposure texture).
    auto_exposure: bool,
    /// Its `DLSS.Feature.Create.Flags` ([`feature_flags`]).
    flags: i32,
    /// Whether RR reads roughness from the normals' alpha channel.
    roughness_packed: bool,
}

/// Only the dispatch following a successful evaluation can reproject from
/// this feature's history. The title's motion vectors span one frame.
#[derive(Default)]
struct History {
    /// Context dispatches start at one. Zero means the feature has no history.
    next_dispatch: AtomicU64,
}

impl History {
    /// Called under the NGX lock, together with the evaluation.
    fn needs_reset(&self, dispatch: u64, title_reset: bool) -> bool {
        title_reset || self.next_dispatch.load(Relaxed) != dispatch
    }

    /// Whether the feature has a history that `dispatch` does not follow:
    /// one or more dispatches since its last evaluation never reached NGX.
    fn skipped(&self, dispatch: u64) -> bool {
        let next = self.next_dispatch.load(Relaxed);
        next != 0 && next != dispatch
    }

    fn evaluated(&self, dispatch: u64, result: u32) {
        self.next_dispatch.store(if succeeded(result) { dispatch.wrapping_add(1) } else { 0 }, Relaxed);
    }
}

impl Drop for Feature {
    fn drop(&mut self) {
        let Some(ngx) = NGX.get() else { return };
        let _held = lock();
        // SAFETY: a handle and a map from the core, used by nothing that is
        // still to run (every list that evaluated it held a share).
        unsafe {
            let result = (ngx.release)(self.handle as *mut c_void);
            if !succeeded(result) {
                tracing::warn!(result = format_args!("{result:#x}"), "DLSS: a feature could not be released");
            }
            (ngx.destroy)(self.params as *mut Params);
        }
        RELEASED.fetch_add(1, Relaxed);
    }
}

/// Whether feature `f` serves a dispatch of `render` to `output`, which
/// needs a feature that finds the exposure itself when `auto_exposure`.
fn serves(f: &Feature, render: [u32; 2], output: [u32; 2], auto_exposure: bool) -> bool {
    f.output == output && render[0] <= f.render[0] && render[1] <= f.render[1] && (f.auto_exposure || !auto_exposure)
}

/// As [`serves`], for a context with FidelityFX flags `ffx` that did not
/// make `f`: it must also have been made with the flags that context's own
/// would have.
fn serves_other(f: &Feature, ffx: u32, render: [u32; 2], output: [u32; 2], auto_exposure: bool) -> bool {
    serves(f, render, output, auto_exposure) && f.flags == feature_flags(ffx, f.auto_exposure)
}

/// The feature of the context the title destroyed last, kept for its next
/// context ([`keep_for`]). The title's frame reset (which a setting that
/// takes effect through it raises) destroys its context and makes it again
/// with the same sizes. The next context's first dispatch takes the kept
/// feature over ([`take_kept`]), its history reset, instead of making one.
/// A feature made anew takes a moment, and the card holds two while the
/// old one's last lists run. With the DLSS 5 add-on, its model is made
/// again too: about 0.3 s and a second working set of about 369 MB in the
/// 2026-12-08 runs.
struct Kept {
    feature: Arc<Feature>,
    since: std::time::Instant,
}

static KEPT: Mutex<Option<Kept>> = Mutex::new(None);
/// Whether [`KEPT`] holds one (read without its lock at every frame).
static KEPT_ANY: AtomicBool = AtomicBool::new(false);
/// Since the start: features kept from a destroyed context, taken over by
/// a new one, and let go unused.
static KEEPS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// How long a destroyed context's feature is kept for the next one, by
/// default.
const KEEP_SECONDS: u64 = 20;

/// How long a destroyed context's feature is kept for the next one:
/// `LARP_DLSS_KEEP_FEATURE` seconds ([`KEEP_SECONDS`] by default, at most
/// 600). 0 keeps none: each context makes its own, as before.
fn keep_for() -> std::time::Duration {
    static FOR: OnceLock<u64> = OnceLock::new();
    let seconds = *FOR.get_or_init(|| {
        std::env::var("LARP_DLSS_KEEP_FEATURE")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(KEEP_SECONDS, |s| s.min(600))
    });
    std::time::Duration::from_secs(seconds)
}

/// Keeps `feature`, from a context the title destroyed, for the next
/// ([`KEPT`]). One kept before is let go.
fn keep(feature: Arc<Feature>) {
    if keep_for().is_zero() {
        return;
    }
    let old = {
        let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        KEPT_ANY.store(true, Relaxed);
        kept.replace(Kept { feature, since: std::time::Instant::now() })
    };
    KEEPS[0].fetch_add(1, Relaxed);
    if old.is_some() {
        KEEPS[2].fetch_add(1, Relaxed);
    }
    // Let go outside the lock: the release takes the NGX lock.
    drop(old);
}

/// The kept feature and how long it was kept, if it serves a dispatch of
/// `render` to `output` on a context with FidelityFX flags `ffx`
/// ([`serves_other`]). One that does not serve is let go: the title now
/// asks for other sizes or flags, and the feature made instead has its
/// room.
fn take_kept(
    ffx: u32,
    render: [u32; 2],
    output: [u32; 2],
    auto_exposure: bool,
) -> Option<(Arc<Feature>, std::time::Duration)> {
    if !KEPT_ANY.load(Relaxed) {
        return None;
    }
    let kept = {
        let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        KEPT_ANY.store(false, Relaxed);
        kept.take()
    }?;
    if serves_other(&kept.feature, ffx, render, output, auto_exposure) {
        KEEPS[1].fetch_add(1, Relaxed);
        return Some((kept.feature, kept.since.elapsed()));
    }
    KEEPS[2].fetch_add(1, Relaxed);
    tracing::info!(
        kept = format_args!("{}x{} to {}x{}", kept.feature.render[0], kept.feature.render[1], kept.feature.output[0], kept.feature.output[1]),
        asked = format_args!("{}x{} to {}x{}", render[0], render[1], output[0], output[1]),
        "DLSS: the feature kept from the title's last context does not serve its new one (other sizes or flags) \
         and is let go"
    );
    None
}

/// Lets the kept feature go, if one is kept and `old` says it may go: told
/// how long it has been kept.
fn let_go_kept(why: &str, old: impl Fn(std::time::Duration) -> bool) {
    if !KEPT_ANY.load(Relaxed) {
        return;
    }
    let gone = {
        let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        if !kept.as_ref().is_some_and(|k| old(k.since.elapsed())) {
            return;
        }
        KEPT_ANY.store(false, Relaxed);
        kept.take()
    };
    if let Some(gone) = gone {
        KEEPS[2].fetch_add(1, Relaxed);
        tracing::info!(
            kept_s = format_args!("{:.1}", gone.since.elapsed().as_secs_f32()),
            "DLSS: the feature kept from the title's last context let go unused: {why}"
        );
    }
}

/// Lets the kept feature go once it has been kept [`keep_for`] unused (the
/// title made no context that took it: it turned its upscaler off, or it
/// asks for nothing). Called at frames: at the title's render thread's
/// begin, and at each dispatch.
fn let_go_old_kept() {
    let_go_kept("no new context took it in time (LARP_DLSS_KEEP_FEATURE seconds)", |kept| kept >= keep_for());
}

/// A context the title made.
struct Context {
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    feature: Mutex<Option<Arc<Feature>>>,
    // RR has its own history. Its features never enter the SR reuse pool.
    rr_feature: Mutex<Option<Arc<Feature>>>,
    rr_refused: Mutex<Option<([u32; 2], [u32; 2], bool, bool)>>,
    /// What the last feature that could not be made was asked for (render
    /// and output size, auto exposure): not tried again as long as the
    /// title asks the same.
    refused: Mutex<Option<([u32; 2], [u32; 2], bool)>>,
    /// Made for FSR: the runtime's side ([`crate::fsr`]); none, for DLSS.
    fsr: Option<crate::fsr::Context>,
    /// Made for XeSS: Intel's side ([`crate::xess`]); none, for DLSS or FSR.
    xess: Option<crate::xess::Context>,
}

/// Since the start: features made and released, the detour's answers that
/// were not the title's.
static CREATED: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);
static FORCED: AtomicU64 = AtomicU64::new(0);
/// Since the last report: evaluations, failed evaluations or creations,
/// resets asked, dispatches with nothing recorded (no host list or
/// resource), dispatches without an exposure texture, queries by type
/// (phase count, jitter, memory, other), and descriptions not known.
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static NO_EXPOSURE: AtomicU64 = AtomicU64::new(0);
static QUERIES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// The last dispatch's render and output size.
static SIZES: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
pub(crate) fn last_dispatch() -> ([u32; 4], bool) {
    (SIZES.each_ref().map(|v| v.load(Relaxed)), rr::switching(false))
}

/// The jitter passed since the last report: x and y, least and most.
static JITTER: Mutex<Option<[f32; 4]>> = Mutex::new(None);
/// Diagnostics: the pre-exposure passed since the last report, least and
/// most, and how many were not finite.
#[cfg(feature = "diagnostics")]
static PRE_EXPOSURE: Mutex<Option<([f32; 2], u64)>> = Mutex::new(None);

/// Diagnostics: what a dispatch asks, as far as it stays the same from
/// frame to frame: the five resources (colour, depth, motion vectors,
/// exposure, output), the render and output sizes, a reset, and whether
/// the pre-exposure and the frame's time are finite and above 0.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Asked {
    resources: [usize; 5],
    sizes: [u32; 4],
    reset: bool,
    sound: [bool; 2],
}

/// Diagnostics: a line at each dispatch that asks something other than the
/// one before it ([`Asked`]), the first 200: the log then has the frame at
/// which the title changed a resource, asked a reset or passed a value no
/// evaluation can use (a picture that goes black and stays so after a
/// change of scene is one of these, or is not the upscaler's).
#[cfg(feature = "diagnostics")]
fn asked(now: Asked, pre_exposure: f32, frame_ms: f32) {
    static LAST: Mutex<Option<Asked>> = Mutex::new(None);
    static SAID: AtomicU64 = AtomicU64::new(0);
    {
        let mut p = PRE_EXPOSURE.lock().unwrap_or_else(|e| e.into_inner());
        let p = p.get_or_insert(([f32::MAX, f32::MIN], 0));
        if pre_exposure.is_finite() {
            p.0 = [p.0[0].min(pre_exposure), p.0[1].max(pre_exposure)];
        } else {
            p.1 += 1;
        }
    }
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last == Some(now) {
        return;
    }
    let first = last.is_none();
    *last = Some(now);
    drop(last);
    if first || SAID.fetch_add(1, Relaxed) >= 200 {
        return;
    }
    let [colour, depth, vectors, exposure, output] = now.resources;
    tracing::debug!(
        frame = crate::frame::current(),
        colour = format_args!("{colour:#x}"),
        depth = format_args!("{depth:#x}"),
        motion_vectors = format_args!("{vectors:#x}"),
        exposure = format_args!("{exposure:#x}"),
        output = format_args!("{output:#x}"),
        render = format_args!("{}x{}", now.sizes[0], now.sizes[1]),
        upscale = format_args!("{}x{}", now.sizes[2], now.sizes[3]),
        reset = now.reset,
        pre_exposure,
        frame_ms,
        "upscaler: a dispatch asks other than the one before it"
    );
}

fn header_type(desc: *const u8) -> u64 {
    // SAFETY: the title passes a description, its type first.
    unsafe { desc.cast::<u64>().read_unaligned() }
}

fn read<T: Copy>(desc: *const u8, offset: usize) -> T {
    // SAFETY: a field of the description the title passed, by the layout
    // of `ffx_upscale.h`.
    unsafe { desc.add(offset).cast::<T>().read_unaligned() }
}

/// `ffxCreateContext(context, description, allocator)`: a context for the
/// upscaler taken ([`upscaler_of`]), fixed for its life; with the title's
/// own taken (the title took the FidelityFX path itself), for the default.
/// A context is written whatever the runtime answered: the title does not
/// test the result (`gctx_ffx_fsr_create_context_q`).
pub extern "system" fn create_context(context: *mut *mut c_void, desc: *const u8, _alloc: *const c_void) -> u32 {
    let _zone = larp_tracy::zone!("upscaler: create context");
    if context.is_null() || desc.is_null() {
        return FFX_PARAMETER;
    }
    if header_type(desc) != CREATE_UPSCALE {
        once_unknown("create", header_type(desc));
        return FFX_UNKNOWN_DESCTYPE;
    }
    let upscaler = match upscaler_of(taken()) {
        OWN => [DLSS, FSR].into_iter().find(|&u| ready(u)).unwrap_or(DLSS),
        u => u,
    };
    if upscaler == FSR || upscaler == XESS {
        let_go_kept("the title's new context is not DLSS's", |_| true);
    }
    let (fsr, xess, code) = match upscaler {
        FSR => {
            let (fsr, code) = crate::fsr::create(desc);
            (Some(fsr), None, code)
        }
        XESS => {
            let (xess, code) = crate::xess::create(desc);
            (None, Some(xess), code)
        }
        _ => (None, None, FFX_OK),
    };
    let ctx = Context {
        flags: read(desc, 0x10),
        max_render: [read(desc, 0x14), read(desc, 0x18)],
        max_upscale: [read(desc, 0x1C), read(desc, 0x20)],
        feature: Mutex::new(None),
        rr_feature: Mutex::new(None),
        rr_refused: Mutex::new(None),
        refused: Mutex::new(None),
        fsr,
        xess,
    };
    tracing::info!(
        upscaler = name(upscaler),
        flags = format_args!("{:#x}", ctx.flags),
        hdr = ctx.flags & FFX_HDR != 0,
        depth_inverted = ctx.flags & FFX_DEPTH_INVERTED != 0,
        auto_exposure = ctx.flags & FFX_AUTO_EXPOSURE != 0,
        max_render = format_args!("{}x{}", ctx.max_render[0], ctx.max_render[1]),
        max_upscale = format_args!("{}x{}", ctx.max_upscale[0], ctx.max_upscale[1]),
        "upscaler: the title made its FidelityFX context"
    );
    // SAFETY: the title's slot for the context.
    unsafe { context.write(Box::into_raw(Box::new(ctx)).cast()) };
    code
}

/// `ffxDestroyContext(context, allocator)`.
pub extern "system" fn destroy_context(context: *mut *mut c_void, _alloc: *const c_void) -> u32 {
    if context.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = unsafe { context.read() };
    if ctx.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: made by `create_context`; the title destroys it once.
    let ctx = unsafe { Box::from_raw(ctx.cast::<Context>()) };
    // Its feature is kept for the context the title makes next ([`KEPT`]).
    let feature = ctx.feature.lock().unwrap_or_else(|e| e.into_inner()).take();
    drop(ctx);
    // SAFETY: the title's slot.
    unsafe { context.write(std::ptr::null_mut()) };
    tracing::debug!(kept = feature.is_some(), "upscaler: the title destroyed its FidelityFX context");
    if let Some(feature) = feature {
        keep(feature);
    }
    FFX_OK
}

/// FSR's Halton number (`ffx_fsr3upscaler.cpp` `halton`).
fn halton(index: i32, base: i32) -> f32 {
    let (mut f, mut result) = (1.0f32, 0.0f32);
    let mut current = index;
    while current > 0 {
        f /= base as f32;
        result += f * (current % base) as f32;
        current = (current as f32 / base as f32).floor() as i32;
    }
    result
}

/// `ffxQuery(context, description)`: on an FSR context the runtime's
/// answer ([`crate::fsr::query`]), else answered here.
pub extern "system" fn query(context: *mut *mut c_void, desc: *mut u8) -> u32 {
    if desc.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = if context.is_null() { std::ptr::null_mut() } else { unsafe { context.read() } };
    if !ctx.is_null() {
        // SAFETY: made by `create_context`, alive until the title destroys
        // it.
        let ctx = unsafe { &*ctx.cast::<Context>() };
        if let Some(fsr) = &ctx.fsr
            && let Some(code) = crate::fsr::query(fsr, desc)
        {
            let i = match header_type(desc) {
                QUERY_PHASE_COUNT => 0,
                QUERY_JITTER_OFFSET => 1,
                _ => 2,
            };
            QUERIES[i].fetch_add(1, Relaxed);
            return code;
        }
    }
    let desc = desc.cast_const();
    match header_type(desc) {
        QUERY_PHASE_COUNT => {
            QUERIES[0].fetch_add(1, Relaxed);
            let render: u32 = read(desc, 0x10);
            let display: u32 = read(desc, 0x14);
            let out: *mut i32 = read(desc, 0x18);
            if render == 0 || out.is_null() {
                return FFX_PARAMETER;
            }
            let count = phase_count(render, display);
            // SAFETY: the title's out pointer.
            unsafe { out.write(count) };
            FFX_OK
        }
        QUERY_JITTER_OFFSET => {
            QUERIES[1].fetch_add(1, Relaxed);
            let index: i32 = read(desc, 0x10);
            let count: i32 = read(desc, 0x14);
            let (x, y): (*mut f32, *mut f32) = (read(desc, 0x18), read(desc, 0x20));
            if count <= 0 || x.is_null() || y.is_null() {
                return FFX_PARAMETER;
            }
            let i = index.rem_euclid(count) + 1;
            // SAFETY: the title's out pointers.
            unsafe {
                x.write(halton(i, 2) - 0.5);
                y.write(halton(i, 3) - 0.5);
            }
            FFX_OK
        }
        QUERY_GPU_MEMORY => {
            QUERIES[2].fetch_add(1, Relaxed);
            let out: *mut u64 = read(desc, 0x10);
            if out.is_null() {
                return FFX_PARAMETER;
            }
            // SAFETY: `FfxApiEffectMemoryUsage`: total, aliasable.
            unsafe {
                out.write_unaligned(0);
                out.add(1).write_unaligned(0);
            }
            FFX_OK
        }
        other => {
            QUERIES[3].fetch_add(1, Relaxed);
            once_unknown("query", other);
            FFX_UNKNOWN_DESCTYPE
        }
    }
}

/// Jitter phases for a render width and a display width: 8 times the ratio of
/// pixel areas, rounded up (NVIDIA's DLSS guide 3.7.1 lists 24 for Balanced,
/// where truncating gave 23).
fn phase_count(render: u32, display: u32) -> i32 {
    let phases = (8 * u128::from(display).pow(2)).div_ceil(u128::from(render).pow(2));
    i32::try_from(phases).unwrap_or(i32::MAX)
}

fn once_unknown(call: &str, kind: u64) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::warn!(call, kind = format_args!("{kind:#x}"), "DLSS: a FidelityFX description of a kind not answered (said once)");
    }
}

fn once_failed(what: &str, result: u32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            result = format_args!("{result:#x}"),
            "DLSS: a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

/// The perf-quality value for a render-to-output ratio. A size on the
/// title's grid ([`GRID`]) lies a little to either side of its mode's
/// ratio.
fn perf_quality(ratio: f32) -> i32 {
    match ratio {
        r if r >= 0.98 => 5,  // DLAA
        r if r >= 0.65 => 2,  // MaxQuality (0.667)
        r if r >= 0.57 => 1,  // Balanced (0.58)
        r if r >= 0.49 => 0,  // MaxPerf (0.5)
        _ => 3,               // UltraPerformance (0.333)
    }
}

/// `DLSS.Feature.Create.Flags` for a context's FidelityFX flags.
fn feature_flags(ffx: u32, auto_exposure: bool) -> i32 {
    let mut flags = 0;
    if ffx & FFX_HDR != 0 {
        flags |= DLSS_IS_HDR;
    }
    if ffx & FFX_DISPLAY_RESOLUTION_MV == 0 {
        flags |= DLSS_MV_LOW_RES;
    }
    if ffx & FFX_MV_JITTERED != 0 {
        flags |= DLSS_MV_JITTERED;
    }
    if ffx & FFX_DEPTH_INVERTED != 0 {
        flags |= DLSS_DEPTH_INVERTED;
    }
    if auto_exposure {
        flags |= DLSS_AUTO_EXPOSURE;
    }
    flags
}

/// Makes a feature on `list` for a render size up to `render` and an output
/// of `output`.
fn make_feature(
    ngx: &Ngx,
    ctx: &Context,
    list: *mut c_void,
    render: [u32; 2],
    output: [u32; 2],
    auto_exposure: bool,
) -> Option<Feature> {
    let _zone = larp_tracy::zone!("upscaler: make the feature");
    let mut params = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(result) || params.is_null() {
        once_failed("allocating a parameter map", result);
        return None;
    }
    let map = Map { params, layout: ngx.layout };
    let quality = perf_quality(render[0] as f32 / output[0].max(1) as f32);
    let flags = feature_flags(ctx.flags, auto_exposure);
    map.set_u32(c"CreationNodeMask", 1);
    map.set_u32(c"VisibilityNodeMask", 1);
    map.set_u32(c"Width", render[0]);
    map.set_u32(c"Height", render[1]);
    map.set_u32(c"OutWidth", output[0]);
    map.set_u32(c"OutHeight", output[1]);
    map.set_i32(c"PerfQualityValue", quality);
    map.set_i32(c"DLSS.Feature.Create.Flags", flags);
    map.set_i32(c"DLSS.Enable.Output.Subrects", 0);
    map.set_i32(c"FreeMemOnReleaseFeature", 1);
    for hint in [
        c"DLSS.Hint.Render.Preset.DLAA",
        c"DLSS.Hint.Render.Preset.Quality",
        c"DLSS.Hint.Render.Preset.Balanced",
        c"DLSS.Hint.Render.Preset.Performance",
        c"DLSS.Hint.Render.Preset.UltraPerformance",
        c"DLSS.Hint.Render.Preset.UltraQuality",
    ] {
        map.set_u32(hint, ngx.preset);
    }
    let mut handle = std::ptr::null_mut();
    // (What the feature takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the DLSS feature is made");
    // SAFETY: an open host list, a map of the core's and its out pointer.
    let result = unsafe { (ngx.create)(list, NGX_FEATURE_SUPER_SAMPLING, params, &mut handle) };
    memory("right after the DLSS feature is made");
    if !succeeded(result) || handle.is_null() {
        // SAFETY: a map from `allocate`.
        unsafe { (ngx.destroy)(params) };
        once_failed("creating the feature", result);
        return None;
    }
    CREATED.fetch_add(1, Relaxed);
    tracing::info!(
        render = format_args!("{}x{}", render[0], render[1]),
        output = format_args!("{}x{}", output[0], output[1]),
        perf_quality = quality,
        preset = preset_name(ngx.preset),
        flags = format_args!("{flags:#x}"),
        "DLSS: feature made"
    );
    Some(Feature {
        handle: handle as usize,
        params: params as usize,
        history: History::default(),
        render,
        output,
        auto_exposure,
        flags,
        roughness_packed: false,
    })
}

/// NGX defaults to its own RR model preset unless explicitly overridden.
fn rr_preset() -> u32 {
    let Ok(value) = std::env::var("LARP_RR_PRESET") else { return 0 };
    let value = value.trim();
    match value.to_ascii_uppercase().as_bytes() {
        [c @ b'A'..=b'O'] => u32::from(c - b'A') + 1,
        _ => value.parse::<u32>().ok().filter(|&p| p <= 15).unwrap_or(0),
    }
}

/// Makes an NGX DLSS Ray Reconstruction feature (`NVSDK_NGX_Feature_RayReconstruction = 13`)
/// on `list` for a render size up to `render` and an output of `output`.
fn make_rr_feature(
    ngx: &Ngx,
    ctx: &Context,
    list: *mut c_void,
    render: [u32; 2],
    output: [u32; 2],
    auto_exposure: bool,
    roughness_packed: bool,
) -> Option<Feature> {
    let _zone = larp_tracy::zone!("upscaler: make the RR feature");
    let mut params = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(result) || params.is_null() {
        rr::failed(&format!("allocating a parameter map ({result:#x})"));
        return None;
    }
    let map = Map { params, layout: ngx.layout };
    let quality = perf_quality(render[0] as f32 / output[0].max(1) as f32);
    let flags = feature_flags(ctx.flags, auto_exposure);
    map.set_u32(c"CreationNodeMask", 1);
    map.set_u32(c"VisibilityNodeMask", 1);
    map.set_u32(c"Width", render[0]);
    map.set_u32(c"Height", render[1]);
    map.set_u32(c"OutWidth", output[0]);
    map.set_u32(c"OutHeight", output[1]);
    map.set_i32(c"PerfQualityValue", quality);
    map.set_i32(c"DLSS.Feature.Create.Flags", flags);
    map.set_i32(c"DLSS.Enable.Output.Subrects", 0);
    map.set_i32(c"FreeMemOnReleaseFeature", 1);
    // `NVSDK_NGX_DLSS_Denoise_Mode_DLUnified = 1`, `NVSDK_NGX_DLSS_Roughness_Mode_Packed = 1` / `Unpacked = 0`,
    // `NVSDK_NGX_DLSS_Depth_Type_HW = 1` (title supplies reversed-Z hardware depth, not linear depth).
    map.set_i32(c"DLSS.Denoise.Mode", 1);
    map.set_u32(c"DLSS.Roughness.Mode", u32::from(roughness_packed));
    map.set_u32(c"DLSS.Use.HW.Depth", 1);
    // `NVSDK_NGX_RayReconstruction_Hint_Render_Preset_Default = 0`, or the one `LARP_RR_PRESET` asks.
    let preset = rr_preset();
    tracing::info!(preset = %if preset == 0 { "default".to_owned() } else { preset_name(preset) }, "DLSS Ray Reconstruction: preset asked (LARP_RR_PRESET)");
    for hint in [
        c"RayReconstruction.Hint.Render.Preset.DLAA",
        c"RayReconstruction.Hint.Render.Preset.Quality",
        c"RayReconstruction.Hint.Render.Preset.Balanced",
        c"RayReconstruction.Hint.Render.Preset.Performance",
        c"RayReconstruction.Hint.Render.Preset.UltraPerformance",
        c"RayReconstruction.Hint.Render.Preset.UltraQuality",
    ] {
        map.set_u32(hint, preset);
    }
    let mut handle = std::ptr::null_mut();
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the DLSS Ray Reconstruction feature is made");
    // SAFETY: an open host list, a map of the core's and its out pointer.
    let result = unsafe { (ngx.create)(list, NGX_FEATURE_RAY_RECONSTRUCTION, params, &mut handle) };
    memory("right after the DLSS Ray Reconstruction feature is made");
    if !succeeded(result) || handle.is_null() {
        // SAFETY: a map from `allocate`.
        unsafe { (ngx.destroy)(params) };
        rr::failed(&format!("creating the feature ({result:#x})"));
        return None;
    }
    CREATED.fetch_add(1, Relaxed);
    tracing::info!(
        render = format_args!("{}x{}", render[0], render[1]),
        output = format_args!("{}x{}", output[0], output[1]),
        perf_quality = quality,
        roughness_packed,
        flags = format_args!("{flags:#x}"),
        "DLSS Ray Reconstruction: feature made"
    );
    Some(Feature {
        handle: handle as usize,
        params: params as usize,
        history: History::default(),
        render,
        output,
        auto_exposure,
        roughness_packed,
        flags,
    })
}

/// A title resource's host copy, made readable as a draw's shader view is
/// (`draw.rs` `readable`): the title hands its upscaler inputs in a layout
/// shaders read them in.
fn input(list: &crate::host::HostList, resource: This) -> Option<*mut c_void> {
    input_resource(list, resource).map(ID3D12Resource::as_raw)
}

/// As [`input`], the host copy itself (for [`crate::fsr`]).
pub(crate) fn input_resource<'a>(list: &crate::host::HostList, resource: This) -> Option<&'a ID3D12Resource> {
    const NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
    if resource.is_null() {
        return None;
    }
    let aliased = crate::resource::alias_of(resource).is_some_and(|source| crate::texture::alias(list, resource, source));
    #[cfg(feature = "diagnostics")]
    if !aliased
        && let Some(t) = crate::resource::host_resource(resource)
        && crate::texture::title_written(t)
    {
        crate::texture::used(resource);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = aliased;
    crate::list::uses(list, resource, NON_PIXEL_SHADER_RESOURCE);
    crate::resource::host_resource(resource)
}

/// The output's host copy: the title hands its upscaler an output in the
/// unordered access layout.
fn output(list: &crate::host::HostList, resource: This) -> Option<*mut c_void> {
    output_resource(list, resource).map(ID3D12Resource::as_raw)
}

/// As [`output`], the host copy itself (for [`crate::fsr`]).
pub(crate) fn output_resource<'a>(list: &crate::host::HostList, resource: This) -> Option<&'a ID3D12Resource> {
    const UNORDERED_ACCESS: u32 = 0x8;
    if resource.is_null() {
        return None;
    }
    crate::list::uses(list, resource, UNORDERED_ACCESS);
    crate::resource::host_resource(resource)
}

/// The colour DLSS reads. `None` when it is the output texture: DLSS cannot
/// read and write one texture, and at DLAA the sizes match so the title can
/// hand one. The picture then stays as the title drew it.
fn color_for_evaluate(color: *mut c_void, out: *mut c_void) -> Option<*mut c_void> {
    if !color.is_null() && color == out { None } else { Some(color) }
}

/// Both axes drawn at the output (DLAA). A size on the title's grid sits a
/// little to either side of one, the same cut [`perf_quality`] uses.
fn drawn_at_output(render: [u32; 2], output: [u32; 2]) -> bool {
    render[0] > 0
        && render[1] > 0
        && output[0] > 0
        && output[1] > 0
        && render[0] as f32 / output[0] as f32 >= 0.98
        && render[1] as f32 / output[1] as f32 >= 0.98
}

/// The title already supplies pixel offsets in NGX's direction. Negation
/// doubled the camera wobble over the sample cycle during an upscale.
fn jitter_for_dlss(title: [f32; 2], render: [u32; 2], output: [u32; 2], negate: bool) -> [f32; 2] {
    if negate && !drawn_at_output(render, output) {
        [-title[0], -title[1]]
    } else {
        title
    }
}

/// Non-finite jitter offsets become 0 before NGX.
fn sanitize_jitter(jitter: [f32; 2]) -> [f32; 2] {
    jitter.map(|v| if v.is_finite() { v } else { 0.0 })
}

/// Zero or non-finite motion-vector scales become 1. A real negative scale stays.
fn sanitize_mv_scale(scale: [f32; 2]) -> [f32; 2] {
    scale.map(|v| if v.is_finite() && v != 0.0 { v } else { 1.0 })
}

/// A non-positive or non-finite pre-exposure becomes 1. A negative or
/// non-finite frame delta becomes 16.667 ms.
fn sanitize_scalars(pre_exposure: f32, frame_ms: f32) -> (f32, f32) {
    let pre = if pre_exposure.is_finite() && pre_exposure > 0.0 { pre_exposure } else { 1.0 };
    let delta = if frame_ms.is_finite() && frame_ms >= 0.0 { frame_ms } else { 16.667 };
    (pre, delta)
}

/// `ffxDispatch(context, description)`: on an FSR context the runtime's
/// dispatch ([`crate::fsr::dispatch`]), else DLSS evaluated where the
/// title's list stands.
pub extern "system" fn dispatch(context: *mut *mut c_void, desc: *const u8) -> u32 {
    let _zone = larp_tracy::zone!("upscaler: evaluate");
    if context.is_null() || desc.is_null() {
        return FFX_PARAMETER;
    }
    if header_type(desc) != DISPATCH_UPSCALE {
        once_unknown("dispatch", header_type(desc));
        return FFX_UNKNOWN_DESCTYPE;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = unsafe { context.read() };
    if ctx.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: made by `create_context`, alive until the title destroys it.
    let ctx = unsafe { &*ctx.cast::<Context>() };
    let_go_old_kept();
    let title_list = read::<usize>(desc, 0x10) as This;
    // `FfxApiResource`: the resource first, 0x30 bytes each.
    let resource = |offset: usize| read::<usize>(desc, offset) as This;
    let (color, depth, vectors, exposure, out) =
        (resource(0x18), resource(0x48), resource(0x78), resource(0xA8), resource(0x138));
    // The reactive mask and the state the title states it in (an
    // `FfxApiResource`'s state at 0x28).
    let (reactive, reactive_state) = (resource(0xD8), read::<u32>(desc, 0xD8 + 0x28));
    // Whether the title ever names its masks: the reactive mask (smoke,
    // sparks) and the transparency and composition mask (glass and other
    // see-through surfaces), which DLSS has no input for. Said at the first
    // dispatch that names each.
    let dispatch_number = DISPATCHES.fetch_add(1, Relaxed) + 1;
    {
        static REACTIVE_NAMED: AtomicBool = AtomicBool::new(false);
        static TRANSPARENCY_NAMED: AtomicBool = AtomicBool::new(false);
        if !reactive.is_null() && !REACTIVE_NAMED.swap(true, Relaxed) {
            tracing::info!(
                dispatch = dispatch_number,
                state = format_args!("{reactive_state:#x}"),
                "upscaler: the title names its reactive mask (smoke, sparks) for the first time"
            );
        }
        if !resource(0x108).is_null() && !TRANSPARENCY_NAMED.swap(true, Relaxed) {
            tracing::info!(
                dispatch = dispatch_number,
                "upscaler: the title names its transparency and composition mask (glass and other see-through \
                 surfaces) for the first time; DLSS has no input for it"
            );
        }
    }
    let title_jitter: [f32; 2] = [read(desc, 0x168), read(desc, 0x16C)];
    let scale: [f32; 2] = [read(desc, 0x170), read(desc, 0x174)];
    let render: [u32; 2] = [read(desc, 0x178), read(desc, 0x17C)];
    let upscale: [u32; 2] = [read(desc, 0x180), read(desc, 0x184)];
    let negate = ctx.fsr.is_none() && ctx.xess.is_none() && NGX.get().is_some_and(|ngx| ngx.negate_jitter);
    let jitter = jitter_for_dlss(title_jitter, render, upscale, negate);
    if negate && drawn_at_output(render, upscale) {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(
                title = format_args!("{} {}", title_jitter[0], title_jitter[1]),
                handed = format_args!("{} {}", jitter[0], jitter[1]),
                "DLSS: DLAA keeps the title's jitter sign (an upscale still negates it)"
            );
        }
    }
    let frame_ms: f32 = read(desc, 0x190);
    let pre_exposure: f32 = read(desc, 0x194);
    let reset = read::<u8>(desc, 0x198) != 0;
    let dispatch_flags: u32 = read(desc, 0x1AC);
    if dispatch_flags != 0 && ctx.fsr.is_none() && ctx.xess.is_none() {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(flags = format_args!("{dispatch_flags:#x}"), "DLSS: a dispatch has FidelityFX flags DLSS has no input for (said once)");
        }
    }
    for (i, v) in render.iter().chain(&upscale).enumerate() {
        SIZES[i].store(*v, Relaxed);
    }
    {
        let mut j = JITTER.lock().unwrap_or_else(|e| e.into_inner());
        let j = j.get_or_insert([f32::MAX, f32::MIN, f32::MAX, f32::MIN]);
        *j = [j[0].min(jitter[0]), j[1].max(jitter[0]), j[2].min(jitter[1]), j[3].max(jitter[1])];
    }
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                render = format_args!("{}x{}", render[0], render[1]),
                upscale = format_args!("{}x{}", upscale[0], upscale[1]),
                jitter = format_args!("{} {}", jitter[0], jitter[1]),
                motion_scale = format_args!("{} {}", scale[0], scale[1]),
                frame_ms,
                pre_exposure,
                reset,
                exposure_given = !exposure.is_null(),
                upscaler = if ctx.xess.is_some() {
                    "XeSS"
                } else if ctx.fsr.is_some() {
                    "FSR"
                } else {
                    "DLSS"
                },
                "upscaler: the title's first upscaler dispatch"
            );
        }
    }
    #[cfg(feature = "diagnostics")]
    asked(
        Asked {
            resources: [color, depth, vectors, exposure, out].map(|r| r as usize),
            sizes: [render[0], render[1], upscale[0], upscale[1]],
            reset,
            sound: [pre_exposure.is_finite() && pre_exposure > 0.0, frame_ms.is_finite() && frame_ms > 0.0],
        },
        pre_exposure,
        frame_ms,
    );
    if let Some(fsr) = &ctx.fsr {
        return crate::fsr::dispatch(fsr, ctx.flags, desc, title_list);
    }
    if let Some(xess) = &ctx.xess {
        return crate::xess::dispatch(xess, ctx.flags, desc, title_list);
    }
    let Some(ngx) = NGX.get() else { return FFX_ERROR };
    let mut code = FFX_ERROR;
    let mut ran = false;
    let (title_depth, title_vectors) = (depth, vectors);
    crate::list::with_state(title_list, |list, state| {
        ran = true;
        let found = (input(list, color), input_resource(list, depth), input_resource(list, vectors), output(list, out));
        let (Some(color), Some(depth_res), Some(vectors_res), Some(out)) = found else {
            SKIPPED.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    colour = found.0.is_some(),
                    depth = found.1.is_some(),
                    motion_vectors = found.2.is_some(),
                    output = found.3.is_some(),
                    "DLSS: a dispatch recorded nothing; a resource the title named has no host copy (false), and the \
                     output keeps what it had (said once; counted)"
                );
            }
            return;
        };
        let (depth, vectors) = (depth_res.as_raw(), vectors_res.as_raw());
        let color = match color_for_evaluate(color, out) {
            Some(color) => {
                static DIFFERENT: AtomicBool = AtomicBool::new(false);
                if !DIFFERENT.swap(true, Relaxed) {
                    tracing::info!("DLSS: colour and output are different textures");
                }
                color
            }
            None => {
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Relaxed) {
                    tracing::warn!(
                        "DLSS: colour and output are one texture, so the evaluation is left out (DLSS cannot read and write one texture; at DLAA the sizes match and the title can hand one). The picture stays as the title drew it"
                    );
                }
                code = FFX_OK;
                return;
            }
        };
        let exposure = input(list, exposure);
        if exposure.is_none() {
            NO_EXPOSURE.fetch_add(1, Relaxed);
        }
        let raw = list.list.as_raw();
        let wanted_render = [ctx.max_render[0].max(render[0]), ctx.max_render[1].max(render[1])];
        // Every consumer of this dispatch must agree on the motion and jitter.
        let jitter = sanitize_jitter(jitter);
        let scale = sanitize_mv_scale(scale);
        let (pre_exposure, frame_ms) = sanitize_scalars(pre_exposure, frame_ms);
        let mut complete = |state: &mut crate::draw::State, reset: bool, auto_exposure: bool, sharpen: Option<crate::sharpen::Prepared>| {
            EVALUATED.fetch_add(1, Relaxed);
            RESETS.fetch_add(u64::from(reset), Relaxed);
            code = FFX_OK;
            // DLSS 5 reworks DLSS's picture where it stands, before it is
            // sharpened (`LARP_DLSS5`; nothing when off).
            crate::dlss5::record(
                list,
                state,
                &crate::dlss5::Frame {
                    output: out,
                    depth,
                    vectors,
                    render,
                    vectors_scale: scale,
                    jitter,
                    hdr: ctx.flags & FFX_HDR != 0,
                    depth_inverted: ctx.flags & FFX_DEPTH_INVERTED != 0,
                    reset,
                    flags: feature_flags(ctx.flags, auto_exposure),
                },
            );
            if let Some(pass) = sharpen {
                crate::sharpen::finish(list, state, pass);
            }
            // The frame's depth, motion vectors and camera, for the frame
            // generated at its present.
            crate::dlssfg::dispatched(
                list,
                title_list,
                &crate::dlssfg::Dispatched {
                    depth: title_depth,
                    vectors: title_vectors,
                    render,
                    upscale,
                    vectors_scale: scale,
                    jitter,
                    reset,
                    planes: [read(desc, 0x19C), read(desc, 0x1A0)],
                    fov: read(desc, 0x1A4),
                    depth_inverted: ctx.flags & FFX_DEPTH_INVERTED != 0,
                    vectors_jittered: ctx.flags & FFX_MV_JITTERED != 0,
                    vectors_at_output: ctx.flags & FFX_DISPLAY_RESOLUTION_MV != 0,
                },
            );
        };
        let prepare_output = || {
            // Only the built-in neural pass needs the title's output before sharpening.
            let direct_size = (!crate::dlss5::needs_title_output()).then_some(upscale);
            let sharpen = crate::sharpen::prepare(out, ctx.flags & FFX_HDR != 0, direct_size);
            let target = sharpen.as_ref().map_or(out, |pass| pass.target(list));
            (sharpen, target)
        };
        let auto_exposure = ctx.flags & FFX_AUTO_EXPOSURE != 0 || exposure.is_none();
        if rr::ready() {
            let view_reset = reset || ctx.rr_feature.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                .is_none_or(|f| !serves(f, render, upscale, auto_exposure) || f.history.needs_reset(dispatch_number, false));
            let guides = rr::gather(
                list,
                &rr::DispatchInfo {
                    dispatch_number,
                    render,
                    native: render == upscale,
                    jitter,
                    mvec_scale: scale,
                    hdr: ctx.flags & FFX_HDR != 0,
                    motion_at_output: ctx.flags & FFX_DISPLAY_RESOLUTION_MV != 0,
                    reset: view_reset,
                    depth_title: title_depth as usize,
                    primary_depth: depth_res,
                    primary_motion: vectors_res,
                },
            );
            // Gathering can record guide conversions even on a subsequent fallback.
            state.after_foreign(list);
            if let Some(guides) = guides {
                let (rr_feature, old_rr) = {
                    let mut slot = ctx.rr_feature.lock().unwrap_or_else(|e| e.into_inner());
                    let fits = slot.as_ref().is_some_and(|f| {
                        serves(f, render, upscale, auto_exposure) && f.roughness_packed == guides.packed
                    });
                    let asked = (wanted_render, upscale, auto_exposure, guides.packed);
                    let mut refused = ctx.rr_refused.lock().unwrap_or_else(|e| e.into_inner());
                    if fits {
                        (slot.clone(), None)
                    } else if *refused == Some(asked) {
                        (None, slot.take())
                    } else {
                        let made = {
                            let _held = lock();
                            make_rr_feature(ngx, ctx, raw, wanted_render, upscale, auto_exposure, guides.packed)
                        };
                        *refused = made.is_none().then_some(asked);
                        let feature = made.map(Arc::new);
                        let old = std::mem::replace(&mut *slot, feature.clone());
                        (feature, old)
                    }
                };
                drop(old_rr);
                if let Some(rr_feature) = rr_feature {
                    crate::cardzones::own(list, "layer: upscaler (DLSS Ray Reconstruction)");
                    let (sharpen, target) = prepare_output();
                    let map = Map { params: rr_feature.params as *mut Params, layout: ngx.layout };
                    let world_to_view = guides.view.world_to_camera_view();
                    let view_to_clip = guides.view.projection;
                    let (result, rr_reset) = {
                        let _held = lock();
                        let rr_reset = rr_feature.history.needs_reset(dispatch_number, reset || rr::switching(true));
                        map.set_resource(c"Color", color);
                        map.set_resource(c"Output", target);
                        map.set_resource(c"Depth", depth);
                        map.set_resource(c"MotionVectors", vectors);
                        map.set_resource(c"ExposureTexture", exposure.unwrap_or(std::ptr::null_mut()));
                        map.set_f32(c"Jitter.Offset.X", jitter[0]);
                        map.set_f32(c"Jitter.Offset.Y", jitter[1]);
                        map.set_f32(c"MV.Scale.X", scale[0]);
                        map.set_f32(c"MV.Scale.Y", scale[1]);
                        map.set_i32(c"Reset", i32::from(rr_reset));
                        map.set_f32(c"Sharpness", 0.0);
                        map.set_u32(c"DLSS.Render.Subrect.Dimensions.Width", render[0]);
                        map.set_u32(c"DLSS.Render.Subrect.Dimensions.Height", render[1]);
                        map.set_f32(c"DLSS.Pre.Exposure", pre_exposure);
                        map.set_f32(c"DLSS.Exposure.Scale", 1.0);
                        map.set_f32(c"FrameTimeDeltaInMsec", frame_ms);
                        map.set_resource(c"DLSS.Input.DiffuseAlbedo", guides.diffuse_albedo.as_raw());
                        map.set_resource(c"DLSS.Input.SpecularAlbedo", guides.specular_albedo.as_raw());
                        map.set_resource(c"GBuffer.Normals", guides.normals.as_raw());
                        map.set_resource(
                            c"GBuffer.Roughness",
                            guides.roughness.as_ref().map_or(std::ptr::null_mut(), ID3D12Resource::as_raw),
                        );
                        map.set_resource(
                            c"DLSSD.SpecularHitDistance",
                            guides.specular_hit_distance.as_ref().map_or(std::ptr::null_mut(), ID3D12Resource::as_raw),
                        );
                        map.set_resource(
                            c"GBuffer.SpecularMvec",
                            guides.specular_motion.as_ref().map_or(std::ptr::null_mut(), ID3D12Resource::as_raw),
                        );
                        map.set_u32(c"DLSS.Input.DiffuseAlbedo.Subrect.Base.X", 0);
                        map.set_u32(c"DLSS.Input.DiffuseAlbedo.Subrect.Base.Y", 0);
                        map.set_u32(c"DLSS.Input.SpecularAlbedo.Subrect.Base.X", 0);
                        map.set_u32(c"DLSS.Input.SpecularAlbedo.Subrect.Base.Y", 0);
                        map.set_u32(c"DLSS.Input.Normals.Subrect.Base.X", 0);
                        map.set_u32(c"DLSS.Input.Normals.Subrect.Base.Y", 0);
                        map.set_u32(c"DLSS.Input.Roughness.Subrect.Base.X", 0);
                        map.set_u32(c"DLSS.Input.Roughness.Subrect.Base.Y", 0);
                        map.set_u32(c"DLSSD.SpecularHitDistance.Subrect.Base.X", 0);
                        map.set_u32(c"DLSSD.SpecularHitDistance.Subrect.Base.Y", 0);
                        map.set_ptr(c"WorldToViewMatrix", world_to_view.as_ptr().cast_mut().cast());
                        map.set_ptr(c"ViewToClipMatrix", view_to_clip.as_ptr().cast_mut().cast());
                        // SAFETY: an open host list, a live RR feature, its map, and stack matrices alive through the call.
                        let result = unsafe { (ngx.evaluate)(raw, rr_feature.handle as *const c_void, map.params, std::ptr::null()) };
                        rr_feature.history.evaluated(dispatch_number, result);
                        (result, rr_reset)
                    };
                    state.after_foreign(list);
                    let rr_auto_exposure = rr_feature.auto_exposure;
                    list.hold(Box::new((rr_feature, guides._held)));
                    if succeeded(result) {
                        rr::took(true);
                        complete(state, rr_reset, rr_auto_exposure, sharpen);
                        return;
                    }
                    if let Some(pass) = sharpen {
                        pass.evaluation_failed();
                    }
                    rr::failed(&format!("evaluating ({result:#x})"));
                } else {
                    state.after_foreign(list);
                    list.hold(Box::new(guides._held));
                }
            }
        }
        // The feature for these sizes, made on this list if it is not yet.
        // NGX's creation records into the list (`make_feature`), failed or
        // not: the list's state is NGX's from then on.
        let mut made_here = false;
        let mut taken_over = false;
        let (feature, old) = {
            let mut slot = ctx.feature.lock().unwrap_or_else(|e| e.into_inner());
            let fits = slot.as_ref().is_some_and(|f| serves(f, render, upscale, auto_exposure));
            let asked = (wanted_render, upscale, auto_exposure);
            let mut refused = ctx.refused.lock().unwrap_or_else(|e| e.into_inner());
            if fits {
                (slot.clone(), None)
            } else if let Some((kept, kept_for)) = take_kept(ctx.flags, render, upscale, auto_exposure) {
                // The feature of the context the title destroyed last, which
                // serves this one: taken over, not made again ([`KEPT`]).
                taken_over = true;
                tracing::info!(
                    render = format_args!("{}x{}", kept.render[0], kept.render[1]),
                    output = format_args!("{}x{}", kept.output[0], kept.output[1]),
                    kept_ms = kept_for.as_millis() as u64,
                    "DLSS: the feature of the title's last context taken over by its new one, its history reset \
                     (LARP_DLSS_KEEP_FEATURE=0 makes each context its own)"
                );
                let old = slot.replace(kept.clone());
                (Some(kept), old)
            } else if *refused == Some(asked) {
                (None, slot.take())
            } else {
                made_here = true;
                let made = {
                    let _held = lock();
                    make_feature(ngx, ctx, raw, wanted_render, upscale, auto_exposure)
                };
                *refused = made.is_none().then_some(asked);
                let feature = made.map(Arc::new);
                let old = std::mem::replace(&mut *slot, feature.clone());
                (feature, old)
            }
        };
        // The context's share of a feature replaced goes outside the lock.
        drop(old);
        let Some(feature) = feature else {
            if made_here {
                // A failed creation may have set heaps, a root signature or
                // a pipeline of NGX's: the title's next draw sets its own.
                state.after_foreign(list);
            }
            return;
        };
        // A feature taken over holds the old context's history: reset at
        // its first evaluation here, whatever the title asked.
        let title_reset = reset || taken_over || (rr::asked() && rr::switching(false));
        // The reactive mask, left as the title's mask pass wrote it, moved
        // to a compute read for the evaluation and back after it, as
        // `crate::fsr` moves it.
        let reactive_moved = (reactive_wanted()
            && !reactive.is_null()
            && crate::resource::host_side(reactive).is_some()
            && reactive_state & crate::ffx::STATE_COMPUTE_READ == 0)
            .then(|| crate::fsr::legacy_state(reactive_state));
        if let Some(from) = reactive_moved {
            crate::barriers::title_transition(list, reactive as usize, u32::MAX, from, NON_PIXEL_SHADER_READ);
        }
        let mask = if reactive_wanted() { input(list, reactive) } else { None };
        if mask.is_some() {
            REACTIVE_GIVEN.fetch_add(1, Relaxed);
        } else {
            REACTIVE_NONE.fetch_add(1, Relaxed);
        }
        {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::info!(
                    named = !reactive.is_null(),
                    given = mask.is_some(),
                    state = format_args!("{reactive_state:#x}"),
                    moved = reactive_moved.is_some(),
                    "DLSS: at the title's first DLSS dispatch its reactive mask (smoke, sparks) {} (LARP_DLSS_REACTIVE=off leaves it out; said once; a later first naming is said apart)",
                    if mask.is_some() { "is handed to DLSS as its bias toward the current colour" } else { "is not handed to DLSS" }
                );
            }
        }
        let (sharpen, target) = prepare_output();
        let map = Map { params: feature.params as *mut Params, layout: ngx.layout };
        let (result, reset) = {
            let _held = lock();
            if feature.history.skipped(dispatch_number) && !title_reset {
                static SAID: AtomicU64 = AtomicU64::new(0);
                if SAID.fetch_add(1, Relaxed) < 3 {
                    tracing::info!(
                        dispatch = dispatch_number,
                        "DLSS: history restarted, the upscaler did not get the dispatch before this one (said 3 times at most)"
                    );
                }
            }
            let reset = feature.history.needs_reset(dispatch_number, title_reset);
            map.set_resource(c"DLSS.Input.Bias.Current.Color.Mask", mask.unwrap_or(std::ptr::null_mut()));
            map.set_u32(c"DLSS.Input.Bias.Current.Color.Subrect.Base.X", 0);
            map.set_u32(c"DLSS.Input.Bias.Current.Color.Subrect.Base.Y", 0);
            map.set_resource(c"Color", color);
            map.set_resource(c"Output", target);
            map.set_resource(c"Depth", depth);
            map.set_resource(c"MotionVectors", vectors);
            map.set_resource(c"ExposureTexture", exposure.unwrap_or(std::ptr::null_mut()));
            map.set_f32(c"Jitter.Offset.X", jitter[0]);
            map.set_f32(c"Jitter.Offset.Y", jitter[1]);
            map.set_f32(c"MV.Scale.X", scale[0]);
            map.set_f32(c"MV.Scale.Y", scale[1]);
            map.set_i32(c"Reset", i32::from(reset));
            map.set_f32(c"Sharpness", 0.0);
            map.set_u32(c"DLSS.Render.Subrect.Dimensions.Width", render[0]);
            map.set_u32(c"DLSS.Render.Subrect.Dimensions.Height", render[1]);
            map.set_f32(c"DLSS.Pre.Exposure", pre_exposure);
            map.set_f32(c"DLSS.Exposure.Scale", 1.0);
            map.set_f32(c"FrameTimeDeltaInMsec", frame_ms);
            // SAFETY: an open host list, a live feature and its map.
            let result = unsafe { (ngx.evaluate)(raw, feature.handle as *const c_void, map.params, std::ptr::null()) };
            feature.history.evaluated(dispatch_number, result);
            (result, reset)
        };
        if let Some(from) = reactive_moved {
            crate::barriers::title_transition(list, reactive as usize, u32::MAX, NON_PIXEL_SHADER_READ, from);
        }
        // NGX left the list in a state of its own.
        state.after_foreign(list);
        let auto_exposure = feature.auto_exposure;
        // The list's run needs the feature: released only after it.
        list.hold(Box::new(feature));
        if succeeded(result) {
            if rr::asked() {
                rr::took(false);
            }
            complete(state, reset, auto_exposure, sharpen);
        } else {
            if let Some(pass) = sharpen {
                pass.evaluation_failed();
            }
            once_failed("evaluating", result);
        }
    });
    if !ran {
        SKIPPED.fetch_add(1, Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                list = format_args!("{:#x}", title_list as usize),
                "DLSS: a dispatch recorded nothing; the list the title named has no host list, and the output keeps \
                 what it had (said once; counted)"
            );
        }
    }
    code
}

// SAFETY: two integers that name NGX objects; they are used under `LOCK`.
unsafe impl Send for Feature {}
// SAFETY: as above.
unsafe impl Sync for Feature {}

/// The report's line (diagnostics builds): what was counted since the last.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if NGX.get().is_none() && !crate::fsr::ready() && !crate::xess::ready() {
        return;
    }
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    let jitter = JITTER.lock().unwrap_or_else(|e| e.into_inner()).take();
    let jitter = jitter.map_or("none".to_owned(), |j| format!("x {:.3}..{:.3}, y {:.3}..{:.3}", j[0], j[1], j[2], j[3]));
    let s: Vec<u32> = SIZES.iter().map(|v| v.load(Relaxed)).collect();
    let pre = PRE_EXPOSURE.lock().unwrap_or_else(|e| e.into_inner()).take();
    let pre = pre.map_or("none".to_owned(), |(p, bad)| format!("{}..{}, {bad} not finite", p[0], p[1]));
    let fsr = crate::fsr::report(frames);
    let xess = crate::xess::report(frames);
    tracing::debug!(
        "  upscaler (LARP_UPSCALER) per frame: DLSS {:.2} evaluated, {:.2} failed, {:.2} resets, {:.2} dispatches \
         with nothing recorded (no host list or resource), {:.2} without an exposure texture; {fsr}; {xess}; queries {:.2} \
         phase counts, {:.2} jitters, {:.2} memory, {:.2} other; jitter passed {jitter}; pre-exposure passed {pre}; \
         last render {}x{}, output {}x{}; since the start {} DLSS features made, {} released, {} kept from a \
         destroyed context, {} of them taken over by the next, {} let go unused, {} mode picks answered with \
         FidelityFX",
        per(&EVALUATED),
        per(&FAILED),
        per(&RESETS),
        per(&SKIPPED),
        per(&NO_EXPOSURE),
        per(&QUERIES[0]),
        per(&QUERIES[1]),
        per(&QUERIES[2]),
        per(&QUERIES[3]),
        s[0],
        s[1],
        s[2],
        s[3],
        CREATED.load(Relaxed),
        RELEASED.load(Relaxed),
        KEEPS[0].load(Relaxed),
        KEEPS[1].load(Relaxed),
        KEEPS[2].load(Relaxed),
        FORCED.load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn jitter_phases_round_up_to_nvidias_table() {
        // Render width against a 2560 display: Performance, Balanced, Quality, Ultra Performance.
        assert_eq!(phase_count(1280, 2560), 32);
        assert_eq!(phase_count(1485, 2560), 24);
        assert_eq!(phase_count(1707, 2560), 18);
        assert_eq!(phase_count(853, 2560), 73);
        assert_eq!(phase_count(1280 * 3, 1280 * 9), 72);
        assert_eq!(phase_count(2560, 2560), 8);
        // Just over an integer: 24.000542... must round up to 25.
        assert_eq!(phase_count(1478, 2560), 25);
        assert_eq!(phase_count(1414, 3840), 60);
        assert_eq!(phase_count(1, u32::MAX), i32::MAX);
    }


    /// A feature of no NGX object (its release does nothing without NGX).
    fn feature(render: [u32; 2], output: [u32; 2], auto_exposure: bool, ffx: u32) -> Feature {
        Feature {
            handle: 0,
            params: 0,
            history: History::default(),
            render,
            output,
            auto_exposure,
            flags: feature_flags(ffx, auto_exposure),
            roughness_packed: false,
        }
    }

    const FLAGS: u32 = FFX_HDR | FFX_DEPTH_INVERTED | FFX_AUTO_EXPOSURE;

    #[test]
    fn a_missed_dispatch_resets_dlss_history_once() {
        let history = History::default();
        assert!(history.needs_reset(1, false));
        history.evaluated(1, 1);
        assert!(!history.needs_reset(2, false));
        assert!(history.skipped(3));
        assert!(history.needs_reset(3, false));
        history.evaluated(3, 1);
        assert!(!history.needs_reset(4, false));
        history.evaluated(4, 0xBAD0_0000);
        assert!(history.needs_reset(5, false));
    }

    #[test]
    fn nonfinite_dlss_numbers_do_not_reach_ngx() {
        assert_eq!(sanitize_jitter([0.25, -0.5]), [0.25, -0.5]);
        assert_eq!(sanitize_jitter([f32::NAN, f32::INFINITY]), [0.0, 0.0]);
        assert_eq!(sanitize_mv_scale([-1.0, -0.5]), [-1.0, -0.5]);
        assert_eq!(sanitize_mv_scale([0.0, f32::NAN]), [1.0, 1.0]);
        assert_eq!(sanitize_scalars(2.5, 8.3), (2.5, 8.3));
        assert_eq!(sanitize_scalars(0.0, -1.0), (1.0, 16.667));
        assert_eq!(sanitize_scalars(f32::NAN, f32::INFINITY), (1.0, 16.667));
    }

    #[test]
    fn native_and_upscaled_paths_preserve_the_title_jitter_unless_overridden() {
        let title = [-0.245_f32, -0.430];
        let dlaa = [3840, 2160];
        assert_eq!(jitter_for_dlss(title, dlaa, dlaa, true), title);
        assert_eq!(jitter_for_dlss(title, [1712, 960], [2560, 1440], false), title);
        // The legacy override only affects upscaling.
        assert_eq!(jitter_for_dlss(title, [2560, 1440], dlaa, true), [0.245, 0.430]);
        assert_eq!(jitter_for_dlss(title, [3840, 1440], dlaa, true), [0.245, 0.430]);
        assert_eq!(jitter_for_dlss(title, [2560, 1440], dlaa, false), title);
        // A zero size is not DLAA, so the negation stays.
        assert_eq!(jitter_for_dlss(title, [0, 0], dlaa, true), [0.245, 0.430]);
    }

    #[test]
    fn dlaa_does_not_hand_dlss_one_texture_as_colour_and_output() {
        let one = 1 as *mut c_void;
        let other = 3 as *mut c_void;
        assert!(color_for_evaluate(one, one).is_none());
        assert_eq!(color_for_evaluate(one, other), Some(one));
        assert_eq!(color_for_evaluate(std::ptr::null_mut(), std::ptr::null_mut()), Some(std::ptr::null_mut()));
    }

    #[test]
    fn a_feature_serves_smaller_renders_of_its_output() {
        let f = feature([1920, 1088], [3840, 2160], false, FLAGS);
        assert!(serves(&f, [1920, 1088], [3840, 2160], false));
        assert!(serves(&f, [1280, 720], [3840, 2160], false));
        assert!(!serves(&f, [2560, 1440], [3840, 2160], false));
        assert!(!serves(&f, [1920, 1088], [2560, 1440], false));
        // One that is handed the exposure cannot find it itself.
        assert!(!serves(&f, [1920, 1088], [3840, 2160], true));
        let auto = feature([1920, 1088], [3840, 2160], true, FLAGS);
        assert!(serves(&auto, [1920, 1088], [3840, 2160], false));
    }

    #[test]
    fn another_context_takes_a_feature_only_with_the_same_flags() {
        let f = feature([1920, 1088], [3840, 2160], true, FLAGS);
        assert!(serves_other(&f, FLAGS, [1920, 1088], [3840, 2160], true));
        // Auto exposure asked by the context: the feature has it.
        assert!(serves_other(&f, FLAGS & !FFX_AUTO_EXPOSURE, [1920, 1088], [3840, 2160], false));
        // Not HDR, or depth not inverted: made otherwise.
        assert!(!serves_other(&f, FLAGS & !FFX_HDR, [1920, 1088], [3840, 2160], true));
        assert!(!serves_other(&f, FLAGS & !FFX_DEPTH_INVERTED, [1920, 1088], [3840, 2160], true));
        // Motion vectors at the output's size: made otherwise.
        assert!(!serves_other(&f, FLAGS | FFX_DISPLAY_RESOLUTION_MV, [1920, 1088], [3840, 2160], true));
    }

    /// The one test of [`KEPT`] (a static): kept, let go when it does not
    /// serve, taken over when it does, and let go when kept long enough.
    #[test]
    fn a_kept_feature_is_taken_over_or_let_go() {
        let before = [0, 1, 2].map(|i| KEEPS[i].load(Relaxed));
        let counted = |i: usize| KEEPS[i].load(Relaxed) - before[i];
        assert!(take_kept(FLAGS, [1920, 1088], [3840, 2160], true).is_none(), "nothing kept yet");

        keep(Arc::new(feature([1920, 1088], [3840, 2160], true, FLAGS)));
        assert!(take_kept(FLAGS, [1920, 1088], [2560, 1440], true).is_none(), "another output");
        assert!(!KEPT_ANY.load(Relaxed), "one that does not serve is let go");
        assert!(take_kept(FLAGS, [1920, 1088], [3840, 2160], true).is_none(), "and is gone");

        keep(Arc::new(feature([1920, 1088], [3840, 2160], true, FLAGS)));
        let (taken, _) = take_kept(FLAGS, [1920, 1088], [3840, 2160], true).expect("the same asked");
        assert_eq!(taken.output, [3840, 2160]);
        assert!(take_kept(FLAGS, [1920, 1088], [3840, 2160], true).is_none(), "taken once");

        keep(Arc::new(feature([1920, 1088], [3840, 2160], true, FLAGS)));
        let_go_old_kept();
        assert!(KEPT_ANY.load(Relaxed), "not yet kept long enough");
        let_go_kept("the test", |_| true);
        assert!(!KEPT_ANY.load(Relaxed));
        assert!(take_kept(FLAGS, [1920, 1088], [3840, 2160], true).is_none());

        // A second keep lets the first go.
        keep(Arc::new(feature([1920, 1088], [3840, 2160], true, FLAGS)));
        keep(Arc::new(feature([1280, 720], [2560, 1440], true, FLAGS)));
        let (taken, _) = take_kept(FLAGS, [1280, 720], [2560, 1440], true).expect("the second");
        assert_eq!(taken.output, [2560, 1440]);

        assert_eq!([counted(0), counted(1), counted(2)], [5, 2, 3]);
    }
}
