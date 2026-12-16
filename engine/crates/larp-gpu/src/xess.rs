//! Intel XeSS Super Resolution in place of the title's FidelityFX upscaler:
//! the third answer of [`crate::dlss`], from Intel's `libxess.dll` loaded at
//! run time from `LARP_XESS_PATH` or from beside this program.
//!
//! Each dispatch translates the title's `ffxDispatchDescUpscale` into a
//! `xessD3D12Execute` call on the title's host command list, transitions any
//! input or output resource whose title state lacks compute-read / unordered-
//! access (matching [`crate::fsr`]), applies [`crate::sharpen`] if requested,
//! and forwards depth, motion vectors, jitter, and camera parameters to frame
//! generation ([`crate::dlssfg::dispatched`]) so XeSS SR + XeSS FG work
//! together seamlessly.

use std::ffi::{CStr, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    ID3D12Device, ID3D12Device1, ID3D12PipelineLibrary, ID3D12Resource,
};
use windows::core::Interface;

use crate::ffx::{self, Header};
use crate::object::This;

const DLL: &str = "libxess.dll";
const SUCCESS: i32 = 0;

// XeSS SDK 3.x types (xess.h, xess_d3d12.h).
type XessContext = *mut c_void;
type XessResult = i32;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Size2 {
    x: u32,
    y: u32,
}

const QUALITY_ULTRA_PERFORMANCE: i32 = 100;
const QUALITY_PERFORMANCE: i32 = 101;
const QUALITY_BALANCED: i32 = 102;
const QUALITY_QUALITY: i32 = 103;
const QUALITY_ULTRA_QUALITY: i32 = 104;
const QUALITY_ULTRA_QUALITY_PLUS: i32 = 105;
const QUALITY_AA: i32 = 106;

const QUALITIES: [(i32, &str); 7] = [
    (QUALITY_AA, "native AA"),
    (QUALITY_ULTRA_QUALITY_PLUS, "ultra quality plus"),
    (QUALITY_ULTRA_QUALITY, "ultra quality"),
    (QUALITY_QUALITY, "quality"),
    (QUALITY_BALANCED, "balanced"),
    (QUALITY_PERFORMANCE, "performance"),
    (QUALITY_ULTRA_PERFORMANCE, "ultra performance"),
];

const FLAG_HIGH_RES_MV: u32 = 1 << 0;
const FLAG_INVERTED_DEPTH: u32 = 1 << 1;
const FLAG_EXPOSURE_SCALE_TEXTURE: u32 = 1 << 2;
const FLAG_RESPONSIVE_PIXEL_MASK: u32 = 1 << 3;
const FLAG_LDR_INPUT_COLOR: u32 = 1 << 6;
const FLAG_JITTERED_MV: u32 = 1 << 7;
const FLAG_ENABLE_AUTOEXPOSURE: u32 = 1 << 8;

/// `FFX_UPSCALE_ENABLE_*` create flags from `ffx_upscale.h`.
const FFX_HDR: u32 = 1 << 0;
const FFX_DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const FFX_MV_JITTERED: u32 = 1 << 2;
const FFX_DEPTH_INVERTED: u32 = 1 << 3;
const FFX_AUTO_EXPOSURE: u32 = 1 << 5;

#[repr(C)]
struct InitParams {
    output: Size2,
    quality: i32,
    flags: u32,
    creation_node_mask: u32,
    visible_node_mask: u32,
    temp_buffer_heap: *mut c_void,
    buffer_heap_offset: u64,
    temp_texture_heap: *mut c_void,
    texture_heap_offset: u64,
    pipeline_library: *mut c_void,
}

#[repr(C)]
struct ExecuteParams {
    color: *mut c_void,
    velocity: *mut c_void,
    depth: *mut c_void,
    exposure_scale: *mut c_void,
    responsive_mask: *mut c_void,
    output: *mut c_void,
    jitter_x: f32,
    jitter_y: f32,
    exposure_scale_value: f32,
    reset_history: u32,
    input_width: u32,
    input_height: u32,
    input_color_base: Size2,
    input_motion_vector_base: Size2,
    input_depth_base: Size2,
    input_responsive_mask_base: Size2,
    reserved0: Size2,
    output_color_base: Size2,
    descriptor_heap: *mut c_void,
    descriptor_heap_offset: u32,
}

/// `ffxDispatchDescUpscale` (matching `crate::fsr`).
#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchUpscale {
    header: Header,
    command_list: *mut c_void,
    /// Colour, depth, motion vectors, exposure, reactive, transparency and
    /// composition, output.
    resources: [ffx::Resource; 7],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    render: [u32; 2],
    upscale: [u32; 2],
    sharpen: u8,
    sharpness: f32,
    frame_ms: f32,
    pre_exposure: f32,
    reset: u8,
    planes: [f32; 2],
    fov: f32,
    meters: f32,
    flags: u32,
}

const _: () = {
    assert!(std::mem::size_of::<InitParams>() == 64);
    assert!(std::mem::size_of::<ExecuteParams>() == 136);
    assert!(std::mem::size_of::<DispatchUpscale>() == 0x1B0);
};

const COLOR: usize = 0;
const DEPTH: usize = 1;
const MOTION: usize = 2;
const EXPOSURE: usize = 3;
const REACTIVE: usize = 4;
const OUTPUT: usize = 6;
const USED_SLOTS: [usize; 6] = [COLOR, DEPTH, MOTION, EXPOSURE, REACTIVE, OUTPUT];
const REQUIRED: [usize; 4] = [COLOR, DEPTH, MOTION, OUTPUT];

type CreateContextFn = unsafe extern "C" fn(device: *mut c_void, context: *mut XessContext) -> XessResult;
type InitFn = unsafe extern "C" fn(context: XessContext, params: *const InitParams) -> XessResult;
type ExecuteFn = unsafe extern "C" fn(context: XessContext, list: *mut c_void, params: *const ExecuteParams) -> XessResult;
type OptimalInputFn = unsafe extern "C" fn(
    context: XessContext,
    output: *const Size2,
    quality: i32,
    optimal: *mut Size2,
    min: *mut Size2,
    max: *mut Size2,
) -> XessResult;
type SetScaleFn = unsafe extern "C" fn(context: XessContext, x: f32, y: f32) -> XessResult;
type SetExposureFn = unsafe extern "C" fn(context: XessContext, scale: f32) -> XessResult;
type DestroyContextFn = unsafe extern "C" fn(context: XessContext) -> XessResult;
type GetVersionFn = unsafe extern "C" fn(version: *mut [u16; 4]) -> XessResult;

struct Api {
    create_context: CreateContextFn,
    init: InitFn,
    execute: ExecuteFn,
    optimal_input: OptimalInputFn,
    set_velocity_scale: SetScaleFn,
    set_jitter_scale: SetScaleFn,
    set_exposure_multiplier: Option<SetExposureFn>,
    destroy_context: DestroyContextFn,
}

// SAFETY: plain function pointers into a DLL that stays loaded for the process.
unsafe impl Send for Api {}
// SAFETY: as above.
unsafe impl Sync for Api {}

static API: OnceLock<Result<Api, String>> = OnceLock::new();
static PREPARED: OnceLock<Result<String, String>> = OnceLock::new();
static VERSION: OnceLock<String> = OnceLock::new();

static CREATED: AtomicU64 = AtomicU64::new(0);
static DESTROYED: AtomicU64 = AtomicU64::new(0);
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);

fn load() -> Result<(Api, String), String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
    };
    let path = dll_path()?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a NUL-terminated full path.
    let module = unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    if module.is_null() {
        return Err(format!("{} did not load ({})", path.display(), std::io::Error::last_os_error()));
    }
    let find = |name: &CStr| -> Result<usize, String> {
        // SAFETY: a loaded module and a NUL-terminated export name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as usize)
            .ok_or_else(|| format!("{DLL} has no {}", name.to_string_lossy()))
    };
    // SAFETY: the XeSS SDK 3.x signatures for these exports.
    let api = unsafe {
        Api {
            create_context: std::mem::transmute::<usize, CreateContextFn>(find(c"xessD3D12CreateContext")?),
            init: std::mem::transmute::<usize, InitFn>(find(c"xessD3D12Init")?),
            execute: std::mem::transmute::<usize, ExecuteFn>(find(c"xessD3D12Execute")?),
            optimal_input: std::mem::transmute::<usize, OptimalInputFn>(find(c"xessGetOptimalInputResolution")?),
            set_velocity_scale: std::mem::transmute::<usize, SetScaleFn>(find(c"xessSetVelocityScale")?),
            set_jitter_scale: std::mem::transmute::<usize, SetScaleFn>(find(c"xessSetJitterScale")?),
            set_exposure_multiplier: find(c"xessSetExposureMultiplier")
                .ok()
                .map(|p| std::mem::transmute::<usize, SetExposureFn>(p)),
            destroy_context: std::mem::transmute::<usize, DestroyContextFn>(find(c"xessDestroyContext")?),
        }
    };
    let mut ver = [0u16; 4];
    if let Ok(get) = find(c"xessGetVersion") {
        // SAFETY: XeSS SDK `xessGetVersion(xess_version_t*)`.
        let code = unsafe { std::mem::transmute::<usize, GetVersionFn>(get)(&mut ver) };
        if code == SUCCESS && (ver[0] > 0 || ver[1] > 0 || ver[2] > 0) {
            let _ = VERSION.set(format!("{}.{}.{}", ver[0], ver[1], ver[2]));
        }
    }
    let v = VERSION.get().map_or("unknown", String::as_str);
    Ok((api, format!("XeSS {v} ({})", path.display())))
}

/// `libxess.dll` in `LARP_XESS_PATH`, or beside this program when that
/// variable is unset or does not name the DLL.
fn dll_path() -> Result<PathBuf, String> {
    let mut dirs = Vec::new();
    if let Some(dir) = std::env::var_os("LARP_XESS_PATH").filter(|p| !p.is_empty()) {
        dirs.push(PathBuf::from(dir));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        dirs.push(dir.to_path_buf());
    }
    for dir in &dirs {
        let file = dir.join(DLL);
        if file.is_file() {
            return Ok(file);
        }
    }
    Err("libxess.dll was not found in LARP_XESS_PATH or beside this program".to_owned())
}

fn api() -> Option<&'static Api> {
    API.get().and_then(|r| r.as_ref().ok())
}

/// Loads `libxess.dll` from `LARP_XESS_PATH` and resolves its D3D12 entry points.
pub fn prepare() -> Result<String, String> {
    PREPARED
        .get_or_init(|| {
            let mut line = String::new();
            let res = API.get_or_init(|| match load() {
                Ok((api, desc)) => {
                    line = desc;
                    Ok(api)
                }
                Err(why) => Err(why),
            });
            match res {
                Ok(_) => Ok(line),
                Err(why) => Err(why.clone()),
            }
        })
        .clone()
}

/// XeSS can answer: [`prepare`] loaded `libxess.dll` cleanly.
pub fn ready() -> bool {
    PREPARED.get().is_some_and(Result::is_ok)
}

/// The loaded XeSS version string (e.g. `"3.0.2"`), if reported by `xessGetVersion`.
pub fn version() -> Option<String> {
    VERSION.get().cloned()
}

/// Parses an optional `"x,y"` multiplier override from an environment variable.
fn parse_pair(text: Option<&str>) -> [f32; 2] {
    let Some(t) = text else { return [1.0, 1.0] };
    let mut parts = t.split(',').map(|s| s.trim().parse::<f32>().ok());
    match (parts.next().flatten(), parts.next().flatten(), parts.next()) {
        (Some(x), Some(y), None) if x.is_finite() && y.is_finite() => [x, y],
        _ => [1.0, 1.0],
    }
}

fn env_pair(name: &str) -> [f32; 2] {
    parse_pair(std::env::var(name).ok().as_deref())
}

/// Parses `LARP_XESS_REACTIVE`: on by default (matching clean Phase 5B);
/// `0`/`off`/`false` disables passing the title's FSR reactive mask.
fn parse_reactive(val: Option<&str>) -> bool {
    !matches!(
        val.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("0" | "off" | "false")
    )
}

fn reactive_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_reactive(std::env::var("LARP_XESS_REACTIVE").ok().as_deref());
        if !on {
            tracing::info!("XeSS: FSR reactive mask disabled (LARP_XESS_REACTIVE=0)");
        }
        on
    })
}

/// Parses `LARP_XESS_PRE_EXPOSURE`: off by default when `FLAG_ENABLE_AUTOEXPOSURE`
/// is active (XeSS auto-exposure already reads the pre-exposed HDR input buffer).
fn parse_pre_exposure_override(val: Option<&str>) -> bool {
    matches!(
        val.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("1" | "on" | "true")
    )
}

fn pre_exposure_override() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_pre_exposure_override(std::env::var("LARP_XESS_PRE_EXPOSURE").ok().as_deref()))
}

/// Parses `LARP_XESS_SHARPEN`: off by default so unclamped linear-HDR NIS
/// sharpening does not run on top of XeSS; `1`/`on`/`true` opts back in.
fn parse_xess_sharpen(val: Option<&str>) -> bool {
    matches!(
        val.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("1" | "on" | "true")
    )
}

fn xess_sharpen_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_xess_sharpen(std::env::var("LARP_XESS_SHARPEN").ok().as_deref()))
}

/// Converts the title's `pre_exposure` into XeSS's `xessSetExposureMultiplier`.
/// Suppressed (`1.0`) when `FLAG_ENABLE_AUTOEXPOSURE` is active unless explicitly
/// opted in via `LARP_XESS_PRE_EXPOSURE=1`.
fn exposure_multiplier_for(flags: u32, pre_exposure: f32, force: bool) -> f32 {
    if (flags & FLAG_ENABLE_AUTOEXPOSURE != 0) && !force {
        return 1.0;
    }
    exposure_multiplier_of(pre_exposure)
}

/// Converts the title's `pre_exposure` into XeSS's `xessSetExposureMultiplier`.
fn exposure_multiplier_of(pre_exposure: f32) -> f32 {
    if pre_exposure > 0.0 && pre_exposure.is_finite() {
        1.0 / pre_exposure
    } else {
        1.0
    }
}

/// Persistent `ID3D12PipelineLibrary` backing XeSS's compiled kernels.
/// D3D12 requires the initial blob buffer to outlive the library object; `lib`
/// is declared before `_backing` so Rust drops `lib` first.
struct PipelineCache {
    lib: ID3D12PipelineLibrary,
    _backing: Vec<u8>,
}

// SAFETY: `ID3D12PipelineLibrary` is free-threaded; `_backing` is immutable after creation.
unsafe impl Send for PipelineCache {}
// SAFETY: as above.
unsafe impl Sync for PipelineCache {}

fn pso_cache_path() -> Option<PathBuf> {
    let dir = std::env::var_os("LARP_CACHE_DIR").filter(|v| !v.is_empty()).map(PathBuf::from)?;
    Some(dir.join("xess_pso.bin"))
}

fn open_pipeline_library(device: &ID3D12Device) -> Option<(PipelineCache, Option<PathBuf>, usize)> {
    let dev1 = device.cast::<ID3D12Device1>().ok()?;
    let path = pso_cache_path();
    if let Some(ref p) = path
        && let Ok(data) = std::fs::read(p)
        && !data.is_empty()
    {
        let len = data.len();
        // SAFETY: `data` stays alive inside `PipelineCache._backing` until after `lib` drops.
        match unsafe { dev1.CreatePipelineLibrary::<ID3D12PipelineLibrary>(&data) } {
            Ok(lib) => return Some((PipelineCache { lib, _backing: data }, path, len)),
            Err(e) => {
                tracing::info!(
                    error = %e,
                    path = %p.display(),
                    "XeSS: cached pipeline library rejected by driver/device; rebuilding"
                );
            }
        }
    }
    // SAFETY: empty initial library.
    let lib: ID3D12PipelineLibrary = unsafe { dev1.CreatePipelineLibrary(&[]) }.ok()?;
    Some((PipelineCache { lib, _backing: Vec::new() }, path, 0))
}

fn save_pipeline_library(lib: &ID3D12PipelineLibrary, path: &Path, loaded_len: usize) {
    // SAFETY: live pipeline library.
    let size = unsafe { lib.GetSerializedSize() };
    if size == 0 || size == loaded_len {
        return;
    }
    let mut buf = vec![0u8; size];
    // SAFETY: live pipeline library and writable buffer of `GetSerializedSize()` bytes.
    if let Err(e) = unsafe { lib.Serialize(&mut buf) } {
        tracing::warn!(error = %e, "XeSS: failed to serialize pipeline library");
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("bin.tmp");
    if let Err(e) = std::fs::write(&tmp, &buf) {
        tracing::warn!(error = %e, path = %tmp.display(), "XeSS: failed to write temporary pipeline library");
        return;
    }
    let renamed = std::fs::rename(&tmp, path).or_else(|_| {
        let _ = std::fs::remove_file(path);
        std::fs::rename(&tmp, path)
    });
    match renamed {
        Ok(()) => {
            tracing::info!(
                bytes = size,
                path = %path.display(),
                "XeSS: saved compiled pipeline library"
            );
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            tracing::warn!(error = %e, path = %path.display(), "XeSS: failed to save pipeline library");
        }
    }
}

/// Maps FidelityFX upscale create flags and optional textures to XeSS init flags.
fn flags_of(ctx_flags: u32, has_exposure: bool, has_reactive: bool) -> u32 {
    let mut flags = 0;
    if ctx_flags & FFX_DEPTH_INVERTED != 0 {
        flags |= FLAG_INVERTED_DEPTH;
    }
    if ctx_flags & FFX_DISPLAY_RESOLUTION_MV != 0 {
        flags |= FLAG_HIGH_RES_MV;
    }
    if ctx_flags & FFX_MV_JITTERED != 0 {
        flags |= FLAG_JITTERED_MV;
    }
    if ctx_flags & FFX_HDR == 0 {
        flags |= FLAG_LDR_INPUT_COLOR;
    }
    if has_exposure && (ctx_flags & FFX_AUTO_EXPOSURE == 0) {
        flags |= FLAG_EXPOSURE_SCALE_TEXTURE;
    } else {
        flags |= FLAG_ENABLE_AUTOEXPOSURE;
    }
    if has_reactive {
        flags |= FLAG_RESPONSIVE_PIXEL_MASK;
    }
    flags
}

/// Picks the candidate XeSS quality preset whose `[min..=max]` range contains
/// `render` and whose `optimal` size is closest to `render` (L1 distance).
fn pick_closest_quality(
    render: Size2,
    candidates: &[(i32, &'static str, Size2, Size2, Size2)],
) -> Option<(i32, &'static str, (Size2, Size2), Size2)> {
    candidates
        .iter()
        .copied()
        .filter(|(_, _, _, min, max)| {
            (min.x..=max.x).contains(&render.x) && (min.y..=max.y).contains(&render.y)
        })
        .min_by_key(|(_, _, opt, _, _)| opt.x.abs_diff(render.x) + opt.y.abs_diff(render.y))
        .map(|(q, name, opt, min, max)| (q, name, (min, max), opt))
}

/// `FfxApiResourceState` bits as legacy D3D12 states (matching `crate::fsr`).
fn legacy_state(state: u32) -> u32 {
    const MAP: [(u32, u32); 9] = [
        (ffx::STATE_UNORDERED_ACCESS, 0x8),
        (ffx::STATE_COMPUTE_READ, 0x40),
        (1 << 3, 0x80),  // pixel read
        (1 << 4, 0x800), // copy source
        (1 << 5, 0x400), // copy destination
        (1 << 6, 0x200), // indirect argument
        (1 << 8, 0x4),   // render target
        (1 << 9, 0x10),  // depth attachment
        (1 << 0, 0),     // common
    ];
    MAP.iter().filter(|(bit, _)| state & bit != 0).fold(0, |s, (_, legacy)| s | legacy)
}

struct RuntimeState {
    context: XessContext,
    velocity_scale: Option<[f32; 2]>,
    exposure_multiplier: Option<f32>,
}

/// An initialized XeSS D3D12 context. Held by `Arc` inside both [`Context`] and
/// every host command list that recorded an execution of it (`list.hold(...)`),
/// so `xessDestroyContext` only runs after all GPU work referencing it finishes.
struct Runtime {
    state: Mutex<RuntimeState>,
    output: Size2,
    flags: u32,
    range: (Size2, Size2),
    quality: i32,
    /// Kept alive until after `Drop::drop` destroys `state.context`.
    _pso_cache: Option<PipelineCache>,
}

// SAFETY: XeSS context handle is accessed strictly under `state` mutex.
unsafe impl Send for Runtime {}
// SAFETY: as above.
unsafe impl Sync for Runtime {}

impl Drop for Runtime {
    fn drop(&mut self) {
        let Some(api) = api() else { return };
        let ctx = self.state.get_mut().unwrap_or_else(|e| e.into_inner()).context;
        if !ctx.is_null() {
            // SAFETY: a context created by `xessD3D12CreateContext`, with no in-flight GPU work.
            let code = unsafe { (api.destroy_context)(ctx) };
            if code != SUCCESS {
                tracing::warn!(code, "XeSS: xessDestroyContext failed");
            }
            DESTROYED.fetch_add(1, Relaxed);
        }
    }
}

impl Runtime {
    fn fits(&self, output: Size2, render: Size2, flags: u32) -> bool {
        self.output == output
            && self.flags == flags
            && (self.range.0.x..=self.range.1.x).contains(&render.x)
            && (self.range.0.y..=self.range.1.y).contains(&render.y)
    }
}

/// The XeSS side of a FidelityFX upscale context created by the title.
pub(crate) struct Context {
    runtime: Mutex<Option<Arc<Runtime>>>,
    refused: Mutex<Option<(Size2, Size2, u32)>>,
}

/// Creates a lazy XeSS context for `ffxCreateContext`.
pub(crate) fn create(_desc: *const u8) -> (Context, u32) {
    let code = if ready() { ffx::OK } else { ffx::ERROR };
    (
        Context {
            runtime: Mutex::new(None),
            refused: Mutex::new(None),
        },
        code,
    )
}

fn once_failed(what: &str, code: i32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            code,
            "XeSS: a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

fn make_runtime(api: &Api, output: Size2, render: Size2, flags: u32) -> Result<Arc<Runtime>, String> {
    let host = crate::host::host().ok_or_else(|| "no host D3D12 device".to_owned())?;
    let mut context: XessContext = null_mut();
    // SAFETY: live D3D12 device and valid out pointer.
    let code = unsafe { (api.create_context)(host.device.as_raw(), &mut context) };
    if code != SUCCESS || context.is_null() {
        return Err(format!("xessD3D12CreateContext failed ({code})"));
    }
    let mut candidates = Vec::with_capacity(QUALITIES.len());
    for (quality, name) in QUALITIES {
        let (mut opt, mut min, mut max) = (Size2::default(), Size2::default(), Size2::default());
        // SAFETY: live XeSS context and valid pointers.
        let r = unsafe { (api.optimal_input)(context, &output, quality, &mut opt, &mut min, &mut max) };
        if r == SUCCESS {
            candidates.push((quality, name, opt, min, max));
        }
    }
    let Some((quality, mode_name, range, optimal)) = pick_closest_quality(render, &candidates) else {
        // SAFETY: context created above.
        unsafe { (api.destroy_context)(context) };
        return Err(format!("no XeSS quality preset accepts {}x{} -> {}x{}", render.x, render.y, output.x, output.y));
    };
    let mut pso_cache = open_pipeline_library(&host.device);
    let mut params = InitParams {
        output,
        quality,
        flags,
        creation_node_mask: 0,
        visible_node_mask: 0,
        temp_buffer_heap: null_mut(),
        buffer_heap_offset: 0,
        temp_texture_heap: null_mut(),
        texture_heap_offset: 0,
        pipeline_library: pso_cache.as_ref().map_or(null_mut(), |(c, _, _)| c.lib.as_raw()),
    };
    let init_started = std::time::Instant::now();
    // SAFETY: live XeSS context and valid InitParams (and pipeline_library if non-null).
    let mut code = unsafe { (api.init)(context, &params) };
    if code != SUCCESS && !params.pipeline_library.is_null() {
        tracing::warn!(code, "XeSS: xessD3D12Init failed with pipeline library; retrying without cache");
        pso_cache = None;
        params.pipeline_library = null_mut();
        // SAFETY: live XeSS context and valid InitParams.
        code = unsafe { (api.init)(context, &params) };
    }
    if code != SUCCESS {
        // SAFETY: context created above.
        unsafe { (api.destroy_context)(context) };
        return Err(format!("xessD3D12Init failed ({code})"));
    }
    let init_ms = init_started.elapsed().as_millis() as u64;
    let cached_pso_bytes = pso_cache.as_ref().map_or(0, |(_, _, loaded)| *loaded);
    if let Some((ref cache, Some(ref path), loaded_len)) = pso_cache {
        save_pipeline_library(&cache.lib, path, loaded_len);
    }
    let jitter_scale = env_pair("LARP_XESS_JITTER");
    // SAFETY: initialized XeSS context.
    unsafe { (api.set_jitter_scale)(context, jitter_scale[0], jitter_scale[1]) };
    CREATED.fetch_add(1, Relaxed);
    tracing::info!(
        render = format_args!("{}x{}", render.x, render.y),
        output = format_args!("{}x{}", output.x, output.y),
        mode = mode_name,
        optimal = format_args!("{}x{}", optimal.x, optimal.y),
        min = format_args!("{}x{}", range.0.x, range.0.y),
        max = format_args!("{}x{}", range.1.x, range.1.y),
        flags = format_args!("{flags:#x}"),
        init_ms,
        cached_pso_bytes,
        "XeSS: Super Resolution context initialized"
    );
    Ok(Arc::new(Runtime {
        state: Mutex::new(RuntimeState {
            context,
            velocity_scale: None,
            exposure_multiplier: None,
        }),
        output,
        flags,
        range,
        quality,
        _pso_cache: pso_cache.map(|(c, _, _)| c),
    }))
}

/// `ffxDispatch` on a XeSS context: records `xessD3D12Execute` into the title's
/// host command list, runs optional [`crate::sharpen`], and notifies frame
/// generation ([`crate::dlssfg::dispatched`]).
pub(crate) fn dispatch(ctx: &Context, ctx_flags: u32, desc: *const u8, title_list: This) -> u32 {
    let _zone = larp_tracy::zone!("upscaler: XeSS dispatch");
    let Some(api) = api() else { return ffx::ERROR };
    // SAFETY: the title's `ffxDispatchDescUpscale`.
    let title = unsafe { desc.cast::<DispatchUpscale>().read_unaligned() };
    let mut code = ffx::ERROR;
    let mut ran = false;
    crate::list::with_state(title_list, |list, state| {
        ran = true;
        let use_reactive = reactive_enabled();
        let use_exposure = ctx_flags & FFX_AUTO_EXPOSURE == 0;
        let named = title.resources.map(|r| r.resource as This);
        let needs = |i: usize| if i == OUTPUT { ffx::STATE_UNORDERED_ACCESS } else { ffx::STATE_COMPUTE_READ };
        let moved: Vec<(usize, u32, u32)> = USED_SLOTS
            .into_iter()
            .filter(|&i| i != REACTIVE || use_reactive)
            .filter(|&i| i != EXPOSURE || use_exposure)
            .filter(|&i| title.resources[i].state & needs(i) == 0)
            .filter(|&i| !named[i].is_null() && crate::resource::host_side(named[i]).is_some())
            .map(|i| (i, legacy_state(title.resources[i].state), legacy_state(needs(i))))
            .collect();
        for &(i, from, to) in &moved {
            crate::barriers::title_transition(list, named[i] as usize, u32::MAX, from, to);
        }
        let host: [Option<&ID3D12Resource>; 7] = std::array::from_fn(|i| match i {
            OUTPUT => crate::dlss::output_resource(list, named[i]),
            COLOR | DEPTH | MOTION => crate::dlss::input_resource(list, named[i]),
            EXPOSURE if use_exposure => crate::dlss::input_resource(list, named[i]),
            REACTIVE if use_reactive => crate::dlss::input_resource(list, named[i]),
            _ => None,
        });
        let missing: Vec<usize> = REQUIRED.into_iter().filter(|&i| host[i].is_none()).collect();
        let mut exec_result: Option<(i32, Arc<Runtime>, *mut c_void)> = None;
        let color_raw = host[COLOR].map_or(null_mut(), ID3D12Resource::as_raw);
        let output_raw = host[OUTPUT].map_or(null_mut(), ID3D12Resource::as_raw);
        // The title can name one texture as both colour and output when the
        // sizes match. XeSS cannot read and write that one texture.
        if !color_raw.is_null() && color_raw == output_raw {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    "XeSS: colour and output are one texture, so the evaluation is left out. The picture stays as the title drew it"
                );
            }
            code = ffx::OK;
        } else if missing.is_empty()
            && title.render[0] > 0
            && title.render[1] > 0
            && title.upscale[0] > 0
            && title.upscale[1] > 0
        {
            let output = Size2 { x: title.upscale[0], y: title.upscale[1] };
            let render = Size2 { x: title.render[0], y: title.render[1] };
            let has_exposure = host[EXPOSURE].is_some();
            let has_reactive = use_reactive && host[REACTIVE].is_some();
            let flags = flags_of(ctx_flags, has_exposure, has_reactive);
            static LOGGED_REACTIVE: AtomicBool = AtomicBool::new(false);
            if !LOGGED_REACTIVE.swap(true, Relaxed) {
                tracing::info!(
                    reactive_enabled = use_reactive,
                    reactive_title_null = named[REACTIVE].is_null(),
                    reactive_has_host = host[REACTIVE].is_some(),
                    flags = format_args!("{flags:#x}"),
                    "XeSS: first dispatch input flags"
                );
            }
            let (runtime, old) = {
                let mut slot = ctx.runtime.lock().unwrap_or_else(|e| e.into_inner());
                let mut refused = ctx.refused.lock().unwrap_or_else(|e| e.into_inner());
                let asked = (output, render, flags);
                if slot.as_ref().is_some_and(|r| r.fits(output, render, flags)) {
                    (slot.clone(), None)
                } else if *refused == Some(asked) {
                    (None, None)
                } else {
                    match make_runtime(api, output, render, flags) {
                        Ok(made) => {
                            *refused = None;
                            let old = slot.replace(made.clone());
                            (Some(made), old)
                        }
                        Err(why) => {
                            *refused = Some(asked);
                            FAILED.fetch_add(1, Relaxed);
                            tracing::warn!("XeSS: {why}");
                            (None, None)
                        }
                    }
                }
            };
            drop(old);
            if let Some(runtime) = runtime {
                let raw = |i: usize| host[i].map_or(null_mut(), ID3D12Resource::as_raw);
                let out_raw = raw(OUTPUT);
                let mv_mul = env_pair("LARP_XESS_MV");
                let sx = if title.vectors_scale[0] == 0.0 { 1.0 } else { title.vectors_scale[0] } * mv_mul[0];
                let sy = if title.vectors_scale[1] == 0.0 { 1.0 } else { title.vectors_scale[1] } * mv_mul[1];
                let exp_mul = exposure_multiplier_for(flags, title.pre_exposure, pre_exposure_override());
                let params = ExecuteParams {
                    color: raw(COLOR),
                    velocity: raw(MOTION),
                    depth: raw(DEPTH),
                    exposure_scale: if has_exposure { raw(EXPOSURE) } else { null_mut() },
                    responsive_mask: if has_reactive { raw(REACTIVE) } else { null_mut() },
                    output: out_raw,
                    jitter_x: title.jitter[0],
                    jitter_y: title.jitter[1],
                    exposure_scale_value: 1.0,
                    reset_history: u32::from(title.reset != 0),
                    input_width: render.x,
                    input_height: render.y,
                    input_color_base: Size2::default(),
                    input_motion_vector_base: Size2::default(),
                    input_depth_base: Size2::default(),
                    input_responsive_mask_base: Size2::default(),
                    reserved0: Size2::default(),
                    output_color_base: Size2::default(),
                    descriptor_heap: null_mut(),
                    descriptor_heap_offset: 0,
                };
                let mut xess_state = runtime.state.lock().unwrap_or_else(|e| e.into_inner());
                let cmd_raw = list.list.as_raw();
                // SAFETY: initialized XeSS context, open host list, live resources in required states.
                let r = unsafe {
                    if xess_state.velocity_scale != Some([sx, sy]) {
                        let _ = (api.set_velocity_scale)(xess_state.context, sx, sy);
                        xess_state.velocity_scale = Some([sx, sy]);
                    }
                    if let Some(set_exp) = api.set_exposure_multiplier
                        && xess_state.exposure_multiplier != Some(exp_mul)
                    {
                        let _ = set_exp(xess_state.context, exp_mul);
                        xess_state.exposure_multiplier = Some(exp_mul);
                    }
                    (api.execute)(xess_state.context, cmd_raw, &params)
                };
                drop(xess_state);
                let _ = runtime.quality;
                exec_result = Some((r, runtime, out_raw));
            }
        } else {
            SKIPPED.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    missing = ?missing,
                    render = ?title.render,
                    upscale = ?title.upscale,
                    "XeSS: a dispatch recorded nothing; a required resource has no host copy or size is zero (said once; counted)"
                );
            }
        }
        for &(i, from, to) in &moved {
            crate::barriers::title_transition(list, named[i] as usize, u32::MAX, to, from);
        }
        let Some((result, runtime, out_raw)) = exec_result else { return };
        state.after_foreign(list);
        list.hold(Box::new(runtime));
        if result != SUCCESS {
            once_failed("xessD3D12Execute", result);
            return;
        }
        EVALUATED.fetch_add(1, Relaxed);
        code = ffx::OK;
        if xess_sharpen_enabled() {
            crate::sharpen::record(list, state, out_raw, ctx_flags & FFX_HDR != 0);
        }
        crate::dlssfg::dispatched(
            list,
            title_list,
            &crate::dlssfg::Dispatched {
                depth: named[DEPTH],
                vectors: named[MOTION],
                render: title.render,
                upscale: title.upscale,
                vectors_scale: title.vectors_scale,
                jitter: title.jitter,
                reset: title.reset != 0,
                planes: title.planes,
                fov: title.fov,
                depth_inverted: ctx_flags & FFX_DEPTH_INVERTED != 0,
                vectors_jittered: ctx_flags & FFX_MV_JITTERED != 0,
                vectors_at_output: ctx_flags & FFX_DISPLAY_RESOLUTION_MV != 0,
            },
        );
    });
    if !ran {
        SKIPPED.fetch_add(1, Relaxed);
    }
    code
}

/// The XeSS part of the upscaler's report line (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) -> String {
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    format!(
        "XeSS {:.2} dispatched, {:.2} failed, {:.2} skipped; since the start {} contexts made, {} destroyed",
        per(&EVALUATED),
        per(&FAILED),
        per(&SKIPPED),
        CREATED.load(Relaxed),
        DESTROYED.load(Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xess_abi_struct_sizes() {
        assert_eq!(std::mem::size_of::<InitParams>(), 64);
        assert_eq!(std::mem::size_of::<ExecuteParams>(), 136);
        assert_eq!(std::mem::size_of::<DispatchUpscale>(), 0x1B0);
    }

    #[test]
    fn flags_of_maps_hdr_depth_mv_exposure_and_reactive() {
        let f = flags_of(FFX_HDR | FFX_DEPTH_INVERTED | FFX_MV_JITTERED, true, true);
        assert_eq!(
            f,
            FLAG_INVERTED_DEPTH | FLAG_JITTERED_MV | FLAG_EXPOSURE_SCALE_TEXTURE | FLAG_RESPONSIVE_PIXEL_MASK
        );

        let ldr_auto = flags_of(FFX_DISPLAY_RESOLUTION_MV | FFX_AUTO_EXPOSURE, true, false);
        assert_eq!(ldr_auto, FLAG_HIGH_RES_MV | FLAG_LDR_INPUT_COLOR | FLAG_ENABLE_AUTOEXPOSURE);

        let no_exp = flags_of(FFX_HDR, false, false);
        assert_eq!(no_exp, FLAG_ENABLE_AUTOEXPOSURE);
    }

    #[test]
    fn pick_closest_quality_selects_nearest_optimal_preset() {
        let s = |x, y| Size2 { x, y };
        let candidates = [
            (QUALITY_AA, "native AA", s(1920, 1080), s(1920, 1080), s(1920, 1080)),
            (QUALITY_QUALITY, "quality", s(1280, 720), s(960, 540), s(1920, 1080)),
            (QUALITY_BALANCED, "balanced", s(1129, 635), s(960, 540), s(1920, 1080)),
            (QUALITY_PERFORMANCE, "performance", s(960, 540), s(640, 360), s(1920, 1080)),
            (QUALITY_ULTRA_PERFORMANCE, "ultra performance", s(640, 360), s(480, 270), s(1280, 720)),
        ];
        assert_eq!(pick_closest_quality(s(1920, 1080), &candidates).unwrap().0, QUALITY_AA);
        assert_eq!(pick_closest_quality(s(1280, 720), &candidates).unwrap().0, QUALITY_QUALITY);
        assert_eq!(pick_closest_quality(s(1120, 624), &candidates).unwrap().0, QUALITY_BALANCED);
        assert_eq!(pick_closest_quality(s(960, 540), &candidates).unwrap().0, QUALITY_PERFORMANCE);
        assert_eq!(pick_closest_quality(s(640, 360), &candidates).unwrap().0, QUALITY_ULTRA_PERFORMANCE);
    }

    #[test]
    fn parse_pair_parses_valid_and_defaults_invalid() {
        assert_eq!(parse_pair(None), [1.0, 1.0]);
        assert_eq!(parse_pair(Some("-1, -1")), [-1.0, -1.0]);
        assert_eq!(parse_pair(Some("0.5,2.0")), [0.5, 2.0]);
        assert_eq!(parse_pair(Some("bad")), [1.0, 1.0]);
        assert_eq!(parse_pair(Some("1,2,3")), [1.0, 1.0]);
    }

    #[test]
    fn reactive_default_and_exposure_multiplier() {
        assert_eq!(FFX_AUTO_EXPOSURE, 1 << 5);
        assert!(parse_reactive(None));
        assert!(parse_reactive(Some("1")));
        assert!(parse_reactive(Some(" 1 ")));
        assert!(parse_reactive(Some("")));
        assert!(!parse_reactive(Some("0")));
        assert!(!parse_reactive(Some("off")));
        assert!(!parse_reactive(Some(" FALSE ")));

        assert_eq!(exposure_multiplier_of(2.0), 0.5);
        assert_eq!(exposure_multiplier_of(0.25), 4.0);
        assert_eq!(exposure_multiplier_of(0.0), 1.0);
        assert_eq!(exposure_multiplier_of(-1.0), 1.0);
        assert_eq!(exposure_multiplier_of(f32::NAN), 1.0);
        assert_eq!(exposure_multiplier_of(f32::INFINITY), 1.0);

        // Suppressed when auto-exposure is active unless explicitly forced.
        assert_eq!(exposure_multiplier_for(FLAG_ENABLE_AUTOEXPOSURE, 0.25, false), 1.0);
        assert_eq!(exposure_multiplier_for(FLAG_ENABLE_AUTOEXPOSURE, 0.25, true), 4.0);
        assert_eq!(exposure_multiplier_for(FLAG_EXPOSURE_SCALE_TEXTURE, 0.25, false), 4.0);
    }

    #[test]
    fn xess_sharpen_defaults_off_and_accepts_opt_in() {
        assert!(!parse_xess_sharpen(None));
        assert!(!parse_xess_sharpen(Some("0")));
        assert!(!parse_xess_sharpen(Some("false")));
        assert!(parse_xess_sharpen(Some("1")));
        assert!(parse_xess_sharpen(Some("on")));
        assert!(parse_xess_sharpen(Some(" TRUE ")));
    }
}
