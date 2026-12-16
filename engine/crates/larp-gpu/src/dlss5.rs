//! DLSS 5: NVIDIA DLSS Neural Rendering (NGX feature 18) on DLSS's picture,
//! asked by `LARP_DLSS5=on` (the launcher's DLSS 5 tab) and run in the
//! title's list right after DLSS Super Resolution wrote the title's output
//! (`crate::dlss` `dispatch`), before sharpening (`crate::sharpen`).
//!
//! # The feature
//!
//! Made with the NGX core DLSS already uses ([`crate::dlss::ngx`]), on the
//! list where it first runs, once for each output size and mode, and kept
//! while they stay. NGX finds the feature's runtime, `nvngx_dlssnr.dll`, in
//! the folders DLSS's own is searched in: the program's and `LARP_DLSS_PATH`.
//! The core loads only a runtime NVIDIA signed. A feature that cannot be
//! made, or an evaluation that fails, is said once with NGX's code and gives
//! DLSS 5 up for the run: the picture stays as DLSS made it.
//!
//! The feature runs at the output's size (DLSS already enlarged the picture):
//! input and output sizes are equal and the scaling ratio is 1, which the
//! runtime also asks through a callback of ours ([`scaling_ratio`]). Depth
//! and motion vectors are the title's, at the render size, as DLSS took them.
//! The parameter names follow the RenoDX DLSS 5 add-on (MIT), the reference
//! for the runtime's private contract.
//!
//! # The picture
//!
//! DLSS wrote the title's output; its first subresource is copied into a
//! texture of ours, which rests in the common layout (shaders read it there)
//! and is the feature's input. An SDR output is written by the feature
//! directly. A linear HDR output (the context's FFX_HDR, which this title
//! sets) is not what the model takes: it is made a display-referred proxy
//! first (divided by the white point `LARP_DLSS5_WHITE`, a soft shoulder
//! that keeps the hue, sRGB-encoded, opaque), the feature reads the proxy
//! and writes a texture of ours, and a last pass carries the feature's
//! change back onto the HDR picture (the luminance the proxy lost above its
//! shoulder is added back, the feature's hue kept), into the title's output.
//! The same steps as the add-on's "legacy" HDR codec.
//!
//! Root signature, pipelines and the shader-visible heap of the passes'
//! views are ours, NGX sets its own: the title's next draw or dispatch sets
//! its state again (`crate::draw::State::after_foreign`).

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::barriers::{
    ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE, LAYOUT_COMMON, LAYOUT_UNORDERED_ACCESS,
};
use crate::dlss::{Map, Params, succeeded};
use crate::host::HostList;

/// `NVSDK_NGX_Feature_Reserved18`: DLSS Neural Rendering.
const FEATURE: i32 = 18;
/// `NVSDK_NGX_Result_Success`, `NVSDK_NGX_Result_FAIL_InvalidParameter`.
const NGX_SUCCESS: u32 = 1;
const NGX_INVALID_PARAMETER: u32 = 0xBAD0_0005;
/// `NVSDK_NGX_DLSS_Feature_Flags_IsHDR`, `_AutoExposure`.
const DLSS_IS_HDR: i32 = 1 << 0;
const DLSS_AUTO_EXPOSURE: i32 = 1 << 6;

/// The proxy's and the feature's own output's format (the add-on's).
const WORKING: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;
/// Threads of a group, on each axis.
const GROUP: u32 = 16;
/// Views in our heap, a ring of sets of four (three read, one written); a
/// set lasts until its list has run.
const VIEWS: u32 = 128;
const SET: u32 = 4;
/// The first subresource, as a barrier's range.
const FIRST: [u32; 6] = [0; 6];
/// Root constants: the size, the white point, one spare.
const CONSTANTS: u32 = 4;

/// What the launcher asked (`LARP_DLSS5_*`), read once.
#[derive(Clone, Copy, Debug)]
struct Settings {
    /// `DLSSNR.Intensity`, 0 to 2 (1 is NVIDIA's).
    strength: f32,
    /// `DLSSNR.Style`: 0 the runtime's choice, 1 Natural, 2 Cinematic.
    style: u32,
    /// `DLSSNR.Hint.Render.Preset`: 0 the runtime's choice, 1 to 3.
    preset: u32,
    /// `DLSSNR.LocalToneStrength`, `DLSSNR.LocalStructureStrength`: 0 to 2.
    tone: f32,
    structure: f32,
    /// `DLSSNR.UseAutoMask`: the runtime finds people.
    mask: bool,
    /// `DLSSNR.SkinStructureStrength`, 0 to 1; below 0, stock (Detail's).
    skin: f32,
    /// `DLSSNR.UICorrection`.
    ui: bool,
    /// An HDR picture's value taken as the proxy's white (scRGB's 203 nits
    /// paper white by default, 2.5375).
    white: f32,
}

fn number(key: &str, default: f32, least: f32, most: f32) -> f32 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .map_or(default, |v| v.clamp(least, most))
}

fn whole(key: &str, most: u32) -> u32 {
    std::env::var(key).ok().and_then(|v| v.trim().parse::<u32>().ok()).map_or(0, |v| v.min(most))
}

fn flag(key: &str) -> bool {
    matches!(std::env::var(key).as_deref().map(str::trim), Ok("1" | "on" | "true"))
}

/// The settings when DLSS 5 is asked, else None.
fn settings() -> Option<&'static Settings> {
    static SETTINGS: OnceLock<Option<Settings>> = OnceLock::new();
    SETTINGS
        .get_or_init(|| {
            flag("LARP_DLSS5").then(|| Settings {
                strength: number("LARP_DLSS5_STRENGTH", 1.0, 0.0, 2.0),
                style: whole("LARP_DLSS5_STYLE", 2),
                preset: whole("LARP_DLSS5_PRESET", 3),
                tone: number("LARP_DLSS5_TONE", 1.0, 0.0, 2.0),
                structure: number("LARP_DLSS5_STRUCTURE", 1.0, 0.0, 2.0),
                mask: flag("LARP_DLSS5_FACES"),
                skin: number("LARP_DLSS5_SKIN", -1.0, -1.0, 1.0),
                ui: flag("LARP_DLSS5_UI"),
                white: number("LARP_DLSS5_WHITE", 2.5375, 0.05, 16.0),
            })
        })
        .as_ref()
}

/// Asked by the launcher (`LARP_DLSS5=on`).
pub fn wanted() -> bool {
    settings().is_some()
}

/// Only the built-in pass needs the title's unsharpened output.
pub(crate) fn needs_title_output() -> bool {
    wanted() && GIVEN_UP.get().is_none()
}

/// Why DLSS 5 was given up for the run.
static GIVEN_UP: OnceLock<String> = OnceLock::new();
/// Evaluations since the start, and the frame of the last.
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static LAST: AtomicU64 = AtomicU64::new(0);

/// Where NGX looks for the runtime, and whether it is there.
fn runtime_seen() -> String {
    let mut folders: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        folders.push(dir.to_path_buf());
    }
    if let Ok(dir) = std::env::var("LARP_DLSS_PATH")
        && !dir.trim().is_empty()
    {
        folders.push(dir.into());
    }
    let found: Vec<String> = folders
        .iter()
        .map(|dir| dir.join("nvngx_dlssnr.dll"))
        .filter(|path| path.is_file())
        .map(|path| path.display().to_string())
        .collect();
    if found.is_empty() {
        let looked: Vec<String> = folders.iter().map(|dir| dir.display().to_string()).collect();
        format!("nvngx_dlssnr.dll is in none of the folders NGX searches ({})", looked.join("; "))
    } else {
        format!("runtime {}", found.join("; "))
    }
}

fn give_up(why: String) {
    if GIVEN_UP.set(why.clone()).is_ok() {
        tracing::warn!("DLSS 5: given up for the run; the picture stays as DLSS made it: {why}");
    }
}

/// `DLSSNRComputeScalingRatioCallback`: the runtime asks the ratio of input
/// to output; this pass always runs at 1.
unsafe extern "C" fn scaling_ratio(params: *mut Params) -> u32 {
    // (Called inside NGX's create or evaluate, under `crate::dlss::lock`:
    // the map is set without taking it again.)
    let Some(ngx) = crate::dlss::ngx() else { return NGX_INVALID_PARAMETER };
    if params.is_null() {
        return NGX_INVALID_PARAMETER;
    }
    Map { params, layout: ngx.layout }.set_f32(c"DLSSNR.ScalingRatio", 1.0);
    NGX_SUCCESS
}

/// A DLSS 5 feature and its parameter map. Released when the last share
/// goes: ours, and each host list's that evaluated it ([`HostList::hold`]).
struct Feature {
    handle: usize,
    params: usize,
    size: [u32; 2],
    hdr: bool,
    flags: i32,
    /// Evaluated at least once: the first evaluation resets the model.
    run: std::sync::atomic::AtomicBool,
}

// SAFETY: two integers that name NGX objects, used under `crate::dlss::lock`.
unsafe impl Send for Feature {}
// SAFETY: as above.
unsafe impl Sync for Feature {}

impl Drop for Feature {
    fn drop(&mut self) {
        let Some(ngx) = crate::dlss::ngx() else { return };
        let _held = crate::dlss::lock();
        // SAFETY: a handle and a map from the core, used by nothing still to
        // run (every list that evaluated it held a share).
        unsafe {
            let result = (ngx.release)(self.handle as *mut c_void);
            if !succeeded(result) {
                tracing::warn!(result = format_args!("{result:#x}"), "DLSS 5: a feature could not be released");
            }
            (ngx.destroy)(self.params as *mut Params);
        }
    }
}

static CURRENT: Mutex<Option<Arc<Feature>>> = Mutex::new(None);

/// The sizes every evaluation sets on the map, and at creation.
fn set_sizes(map: &Map, size: [u32; 2]) {
    let [w, h] = size;
    map.set_u32(c"Width", w);
    map.set_u32(c"Height", h);
    map.set_u32(c"OutWidth", w);
    map.set_u32(c"OutHeight", h);
    map.set_u32(c"DLSSNR.Width", w);
    map.set_u32(c"DLSSNR.Height", h);
    map.set_u32(c"DLSSNR.InputWidth", w);
    map.set_u32(c"DLSSNR.InputHeight", h);
    map.set_u32(c"DLSSNR.OutputWidth", w);
    map.set_u32(c"DLSSNR.OutputHeight", h);
    map.set_u32(c"DLSSNR.Output.Width", w);
    map.set_u32(c"DLSSNR.Output.Height", h);
    map.set_f32(c"DLSSNR.ScalingRatio", 1.0);
    map.set_f32(c"DLSSNR.Scale", 1.0);
    map.set_ptr(c"DLSSNRComputeScalingRatioCallback", scaling_ratio as *mut c_void);
}

/// The HDR contract: the proxy is display-referred, so exposure is 1.
fn set_flags(map: &Map, flags: i32, hdr: bool) {
    let flags = if hdr { flags | DLSS_IS_HDR | DLSS_AUTO_EXPOSURE } else { flags };
    map.set_i32(c"DLSS.Feature.Create.Flags", flags);
    if hdr {
        map.set_f32(c"DLSS.Pre.Exposure", 1.0);
        map.set_f32(c"DLSS.Exposure.Scale", 1.0);
    }
}

/// Makes the feature on `list`. None (DLSS 5 given up) if NGX refuses it.
fn make(ngx: &crate::dlss::Ngx, list: *mut c_void, settings: &Settings, size: [u32; 2], frame: &Frame) -> Option<Feature> {
    let _zone = larp_tracy::zone!("dlss5: make the feature");
    let mut params = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(result) || params.is_null() {
        give_up(format!("NGX gave no parameter map ({result:#x})"));
        return None;
    }
    let map = Map { params, layout: ngx.layout };
    set_sizes(&map, size);
    map.set_u32(c"DLSSNR.Hint.Render.Preset", settings.preset);
    map.set_i32(c"PerfQualityValue", 0);
    set_flags(&map, frame.flags, frame.hdr);
    map.set_u32(c"CreationNodeMask", 1);
    map.set_u32(c"VisibilityNodeMask", 1);
    let mut handle = std::ptr::null_mut();
    // SAFETY: an open host list, a map of the core's and its out pointer.
    let result = unsafe { (ngx.create)(list, FEATURE, params, &mut handle) };
    if !succeeded(result) || handle.is_null() {
        // SAFETY: a map from `allocate`.
        unsafe { (ngx.destroy)(params) };
        let hint = match result {
            // FAIL_UnableToInitializeFeature: NGX would not load the runtime.
            0xBAD0_000B => "; NGX would not load the runtime: it may be missing, unsigned or not NVIDIA's own",
            // FAIL_FeatureNotSupported, FAIL_OutOfDate.
            0xBAD0_0001 => "; this card or driver does not offer it",
            0xBAD0_000C => "; the NVIDIA driver is too old for it",
            _ => "",
        };
        give_up(format!("NGX could not make the DLSS 5 feature ({result:#x}{hint}; {})", runtime_seen()));
        return None;
    }
    tracing::info!(
        size = format_args!("{}x{}", size[0], size[1]),
        hdr = frame.hdr,
        flags = format_args!("{:#x}", frame.flags),
        settings = format_args!("{settings:?}"),
        runtime = runtime_seen(),
        "DLSS 5: feature made"
    );
    Some(Feature { handle: handle as usize, params: params as usize, size, hdr: frame.hdr, flags: frame.flags, run: Default::default() })
}

/// One DLSS evaluation's picture, as `crate::dlss` `dispatch` had it.
pub(crate) struct Frame {
    /// The host texture of the title's output, DLSS's picture, in the
    /// unordered access layout.
    pub output: *mut c_void,
    /// The host copies of the title's depth and motion vectors, readable.
    pub depth: *mut c_void,
    pub vectors: *mut c_void,
    /// The render size the title drew at.
    pub render: [u32; 2],
    /// The scale that takes the motion vectors to pixels.
    pub vectors_scale: [f32; 2],
    pub jitter: [f32; 2],
    /// The context's FFX_HDR: the picture is linear and scene-referred.
    pub hdr: bool,
    pub depth_inverted: bool,
    /// The title asked DLSS to reset.
    pub reset: bool,
    /// DLSS's own `DLSS.Feature.Create.Flags`.
    pub flags: i32,
}

/// Root signature, pipelines (encode, decode), the heap of views and our
/// textures.
struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    pipelines: [OnceLock<Option<ID3D12PipelineState>>; 2],
    textures: Mutex<Option<Textures>>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

/// Our copy of DLSS's picture (common layout), the proxy and the feature's
/// own output (unordered access layout; HDR only).
#[derive(Clone)]
struct Textures {
    original: ID3D12Resource,
    proxy: Option<ID3D12Resource>,
    neural: Option<ID3D12Resource>,
}

fn take_failed_cache<T>(cache: &Mutex<Option<T>>, failure: &OnceLock<String>) -> Option<T> {
    failure.get()?;
    cache.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Give up only the built-in pass's cache. A recording owns its texture
/// clones, and every list using them keeps its references until reset.
/// Called after the texture and NGX locks are released, never from give_up.
fn release_failed_textures(pass: &Pass, device: &ID3D12Device) {
    let Some(t) = take_failed_cache(&pass.textures, &GIVEN_UP) else { return };
    let bytes = std::iter::once(&t.original).chain(&t.proxy).chain(&t.neural).try_fold(0u64, |total, resource| {
        // SAFETY: the cache references are still live. These are separate committed allocations.
        let size = unsafe { device.GetResourceAllocationInfo(0, &[resource.GetDesc()]).SizeInBytes };
        (size != u64::MAX).then_some(size).and_then(|n| total.checked_add(n))
    });
    drop(t);
    tracing::info!(target: "larp_gpu::performance", cache_bytes = bytes,
        "built-in DLSS 5 disabled for this run, texture cache released");
}

const ENCODE: usize = 0;
const DECODE: usize = 1;

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| Pass::new(device).map_err(|e| give_up(format!("its heap or root signature ({e})"))).ok())
        .as_ref()
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let ranges = [
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 3,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: 1,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 3,
            },
        ];
        let params = [
            crate::host::root_param_constants(0, CONSTANTS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        // SAFETY: the description points at the live parameters and ranges;
        // the blob's bytes are used before it is dropped; plain heap creation
        // and queries.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: VIEWS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                pipelines: [OnceLock::new(), OnceLock::new()],
                textures: Mutex::new(None),
            })
        }
    }

    fn pipeline(&self, device: &ID3D12Device, which: usize) -> Option<&ID3D12PipelineState> {
        self.pipelines[which]
            .get_or_init(|| {
                let entry = if which == ENCODE { windows::core::s!("encode") } else { windows::core::s!("decode") };
                let made = crate::host::compile(SHADER, entry, windows::core::s!("cs_5_1")).and_then(|code| {
                    // SAFETY: the description points at the live code and root
                    // signature through the call.
                    unsafe {
                        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                            pRootSignature: std::mem::transmute_copy(&self.root),
                            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                            ..Default::default()
                        })
                    }
                });
                made.map_err(|e| give_up(format!("its HDR pass's pipeline ({e})"))).ok()
            })
            .as_ref()
    }

    /// Our textures for an output of `desc`: those there are if they fit,
    /// else new ones.
    fn textures(&self, device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC, hdr: bool) -> Option<Textures> {
        let mut slot = self.textures.lock().unwrap_or_else(|e| e.into_inner());
        // A recording already past the first check must not refill a cache another thread just cleared.
        if GIVEN_UP.get().is_some() {
            return None;
        }
        if let Some(t) = slot.as_ref() {
            // SAFETY: a live resource.
            let d = unsafe { t.original.GetDesc() };
            if (d.Width, d.Height, d.Format) == (desc.Width, desc.Height, desc.Format) && t.proxy.is_some() == hdr {
                return Some(t.clone());
            }
        }
        if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.DepthOrArraySize != 1 || desc.SampleDesc.Count != 1 {
            give_up(format!("the output is no plain 2D texture ({desc:?})"));
            return None;
        }
        if hdr && !crate::sharpen::usable(device, desc.Format) {
            give_up(format!("the output's format {} cannot be sampled and stored by shaders on this host", desc.Format.0));
            return None;
        }
        let texture = |format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES, what: &str| {
            let made_desc = D3D12_RESOURCE_DESC {
                MipLevels: 1,
                Alignment: 0,
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Format: format,
                Flags: flags,
                ..*desc
            };
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain creation of a texture; the common state is the
            // common layout, the unordered access state that layout.
            let result = unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &made_desc, state, None, &mut made) };
            match (result, made) {
                (Ok(()), Some(t)) => {
                    crate::hostmem::committed(crate::hostmem::Pool::Sharpen, &heap, &t);
                    Some(t)
                }
                (result, _) => {
                    give_up(format!("{what} ({}x{}, format {}: {result:?})", desc.Width, desc.Height, format.0));
                    None
                }
            }
        };
        let original = texture(desc.Format, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON, "a copy of the output")?;
        let (proxy, neural) = if hdr {
            let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
            let ua = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
            (Some(texture(WORKING, uav, ua, "the HDR proxy")?), Some(texture(WORKING, uav, ua, "the feature's output")?))
        } else {
            (None, None)
        };
        tracing::info!(
            size = format_args!("{}x{}", desc.Width, desc.Height),
            format = desc.Format.0,
            mode = if hdr { "linear HDR, through an sRGB proxy" } else { "SDR" },
            "DLSS 5: textures made for the output's size and format"
        );
        let made = Textures { original, proxy, neural };
        *slot = Some(made.clone());
        Some(made)
    }
}

/// A DLSS evaluation was recorded into `list` (`crate::dlss` `dispatch`):
/// where DLSS 5 is asked, it reworks the output there (module comment).
pub(crate) fn record(list: &HostList, state: &mut crate::draw::State, frame: &Frame) {
    let Some(settings) = settings() else { return };
    if GIVEN_UP.get().is_some() {
        return;
    }
    let _zone = larp_tracy::zone!("dlss5: record");
    let Some(ngx) = crate::dlss::ngx() else { return };
    // SAFETY: the host texture of the title's output, alive while the
    // title's resource is, through this call.
    let Some(output) = (unsafe { ID3D12Resource::from_raw_borrowed(&frame.output) }) else { return };
    let Some(host) = crate::host::host() else { return };
    let Some(pass) = pass(&host.device) else { return };
    // SAFETY: a live resource.
    let desc = unsafe { output.GetDesc() };
    let size = [desc.Width as u32, desc.Height];
    let Some(textures) = pass.textures(&host.device, &desc, frame.hdr) else {
        release_failed_textures(pass, &host.device);
        return;
    };
    let pipelines = if frame.hdr {
        match (pass.pipeline(&host.device, ENCODE), pass.pipeline(&host.device, DECODE)) {
            (Some(e), Some(d)) => Some((e, d)),
            _ => {
                release_failed_textures(pass, &host.device);
                return;
            }
        }
    } else {
        None
    };
    let raw = list.list.as_raw();

    // The feature for this size and mode, made on this list if it is not yet.
    let feature = {
        let mut current = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
        let fits = current.as_ref().is_some_and(|f| f.size == size && f.hdr == frame.hdr && f.flags == frame.flags);
        if fits {
            current.clone()
        } else {
            let made = {
                let _held = crate::dlss::lock();
                make(ngx, raw, settings, size, frame)
            };
            let made = made.map(Arc::new);
            let old = std::mem::replace(&mut *current, made.clone());
            drop(current);
            // The old feature's share goes outside the lock; lists that
            // evaluated it keep theirs.
            drop(old);
            // NGX's creation records into the list, failed or not.
            state.after_foreign(list);
            made
        }
    };
    let Some(feature) = feature else {
        release_failed_textures(pass, &host.device);
        return;
    };

    let l = &list.list;
    let location = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    let original = &textures.original;
    crate::cardzones::own(list, "layer: DLSS 5 on DLSS's picture");
    #[cfg(feature = "diagnostics")]
    list.note_op(|| "DLSS 5 (ours): DLSS's output copied, reworked by NGX feature 18 back into it".to_owned());

    // DLSS's picture, copied into ours.
    let [output_there, output_back] = crate::barriers::around(output, FIRST, LAYOUT_UNORDERED_ACCESS, ACCESS_COPY_SOURCE);
    let [copy_there, copy_back] = crate::barriers::around(original, FIRST, LAYOUT_COMMON, ACCESS_COPY_DEST);
    // SAFETY: an open list; the output, live, and our texture, which the list
    // keeps.
    unsafe {
        crate::barriers::record_textures(l, &[output_there, copy_there]);
        l.CopyTextureRegion(&location(original), 0, 0, 0, &location(output), None);
        crate::barriers::record_textures(l, &[output_back, copy_back]);
    }

    // HDR: the proxy, read by the feature in the shader resource layout.
    let views = |reads: [&ID3D12Resource; 3], read_format: [DXGI_FORMAT; 3], write: &ID3D12Resource, write_format| {
        let slot = pass.next.fetch_add(1, Relaxed) % (VIEWS / SET) * SET;
        let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + ((slot + at) * pass.step) as usize };
        for (at, (texture, format)) in reads.iter().zip(read_format).enumerate() {
            let read = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
                },
            };
            // SAFETY: a slot of our heap and a live texture.
            unsafe { host.device.CreateShaderResourceView(*texture, Some(&read), cpu(at as u32)) };
            crate::shows::wrote(cpu(at as u32), Some(*texture), "as DLSS 5's view of a picture it reads");
        }
        let written = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: write_format,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
        };
        // SAFETY: as above.
        unsafe { host.device.CreateUnorderedAccessView(write, None::<&ID3D12Resource>, Some(&written), cpu(3)) };
        crate::shows::wrote(cpu(3), Some(write), "as DLSS 5's view of the picture it writes");
        D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(slot * pass.step) }
    };
    let constants = [size[0], size[1], settings.white.to_bits(), 0];
    let run = |pipeline: &ID3D12PipelineState, table: D3D12_GPU_DESCRIPTOR_HANDLE| {
        // SAFETY: an open list; our heap, root signature and pipeline, live
        // as long as the process; constants of the root signature's count.
        unsafe {
            l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
            l.SetComputeRootSignature(&pass.root);
            l.SetPipelineState(pipeline);
            l.SetComputeRoot32BitConstants(0, CONSTANTS, constants.as_ptr().cast(), 0);
            l.SetComputeRootDescriptorTable(1, table);
            l.Dispatch(size[0].div_ceil(GROUP), size[1].div_ceil(GROUP), 1);
        }
    };
    let proxy_barriers = textures
        .proxy
        .as_ref()
        .map(|proxy| crate::barriers::around(proxy, FIRST, LAYOUT_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE));
    let (color, written) = match (&textures.proxy, &textures.neural, pipelines, &proxy_barriers) {
        (Some(proxy), Some(neural), Some((encode, _)), Some([proxy_there, _])) => {
            let table = views([original; 3], [desc.Format; 3], proxy, WORKING);
            run(encode, table);
            crate::barriers::record_textures(l, std::slice::from_ref(proxy_there));
            (proxy.as_raw(), neural.as_raw())
        }
        _ => (original.as_raw(), frame.output),
    };

    let fresh = !feature.run.swap(true, Relaxed);
    let map = Map { params: feature.params as *mut Params, layout: ngx.layout };
    let result = {
        let _held = crate::dlss::lock();
        let [w, h] = size;
        let [rw, rh] = frame.render;
        map.set_resource(c"DLSSNR.Color", color);
        map.set_resource(c"DLSSNR.Output", written);
        map.set_resource(c"DLSSNR.MVec", frame.vectors);
        map.set_resource(c"DLSSNR.Depth", frame.depth);
        set_sizes(&map, size);
        for (name, value) in [
            (c"DLSSNR.ColorSubrectBaseX", 0),
            (c"DLSSNR.ColorSubrectBaseY", 0),
            (c"DLSSNR.ColorSubrectWidth", w),
            (c"DLSSNR.ColorSubrectHeight", h),
            (c"DLSSNR.DepthSubrectBaseX", 0),
            (c"DLSSNR.DepthSubrectBaseY", 0),
            (c"DLSSNR.DepthSubrectWidth", rw),
            (c"DLSSNR.DepthSubrectHeight", rh),
            (c"DLSSNR.MVecSubrectBaseX", 0),
            (c"DLSSNR.MVecSubrectBaseY", 0),
            (c"DLSSNR.MVecSubrectWidth", rw),
            (c"DLSSNR.MVecSubrectHeight", rh),
            (c"DLSSNR.OutputSubrectBaseX", 0),
            (c"DLSSNR.OutputSubrectBaseY", 0),
            (c"DLSSNR.OutputSubrectWidth", w),
            (c"DLSSNR.OutputSubrectHeight", h),
        ] {
            map.set_u32(name, value);
        }
        set_flags(&map, frame.flags, frame.hdr);
        map.set_f32(c"DLSSNR.MVecScaleX", frame.vectors_scale[0]);
        map.set_f32(c"DLSSNR.MVecScaleY", frame.vectors_scale[1]);
        map.set_f32(c"DLSSNR.JitterOffsetX", frame.jitter[0]);
        map.set_f32(c"DLSSNR.JitterOffsetY", frame.jitter[1]);
        map.set_i32(c"DLSSNR.DepthInverted", i32::from(frame.depth_inverted));
        map.set_i32(c"DLSSNR.Enabled", 1);
        map.set_i32(c"DLSSNR.Reset", i32::from(fresh || frame.reset));
        map.set_f32(c"DLSSNR.Intensity", settings.strength);
        map.set_u32(c"DLSSNR.Style", settings.style);
        map.set_f32(c"DLSSNR.LocalToneStrength", settings.tone);
        map.set_f32(c"DLSSNR.LocalStructureStrength", settings.structure);
        // Stock skin follows Detail, as the runtime reads it (at most 1).
        let skin = if settings.skin < 0.0 { settings.structure.min(1.0) } else { settings.skin };
        map.set_f32(c"DLSSNR.SkinStructureStrength", skin);
        map.set_i32(c"DLSSNR.UseAutoMask", i32::from(settings.mask));
        map.set_i32(c"DLSSNR.UICorrection", i32::from(settings.ui));
        map.set_i32(c"DLSS.Indicator.Invert.X.Axis", 0);
        map.set_i32(c"DLSS.Indicator.Invert.Y.Axis", 0);
        // SAFETY: an open host list, a live feature and its map.
        unsafe { (ngx.evaluate)(raw, feature.handle as *const c_void, map.params, std::ptr::null()) }
    };
    // NGX left the list in a state of its own.
    state.after_foreign(list);
    let ok = succeeded(result);

    // HDR: the feature's change carried back onto DLSS's picture.
    if let (Some(proxy), Some(neural), Some((_, decode)), Some([_, proxy_back])) =
        (&textures.proxy, &textures.neural, pipelines, &proxy_barriers)
    {
        let [neural_there, neural_back] = crate::barriers::around(neural, FIRST, LAYOUT_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE);
        if ok {
            crate::barriers::record_textures(l, std::slice::from_ref(&neural_there));
            let table = views([original, proxy, neural], [desc.Format, WORKING, WORKING], output, desc.Format);
            run(decode, table);
            crate::barriers::record_textures(l, &[*proxy_back, neural_back]);
        } else {
            crate::barriers::record_textures(l, std::slice::from_ref(proxy_back));
        }
        list.keep(proxy);
        list.keep(neural);
        state.after_foreign(list);
    }
    list.keep(original);
    // The list's run needs the feature: released only after it.
    list.hold(Box::new(feature));
    if !ok {
        give_up(format!("NGX could not evaluate the DLSS 5 feature ({result:#x}; {})", runtime_seen()));
        release_failed_textures(pass, &host.device);
        return;
    }
    let n = EVALUATED.fetch_add(1, Relaxed);
    LAST.store(crate::frame::current().max(1), Relaxed);
    if n == 0 {
        tracing::info!(
            size = format_args!("{}x{}", size[0], size[1]),
            hdr = frame.hdr,
            "DLSS 5: first evaluation recorded; neural rendering is on"
        );
    }
}

/// For the settings menu and the log: whether DLSS 5 runs, or why not.
pub fn status() -> String {
    if !wanted() {
        return "Off.".to_owned();
    }
    if let Some(why) = GIVEN_UP.get() {
        return format!("Failed: {why}.");
    }
    if LAST.load(Relaxed) != 0 {
        return format!("On ({} frames so far).", EVALUATED.load(Relaxed));
    }
    "Asked; waits for DLSS's first picture.".to_owned()
}

/// The HDR passes (cs_5_1). `encode`: DLSS's linear HDR picture to a
/// display-referred sRGB proxy (white point, a shoulder from 0.75 that
/// scales all three channels by the largest, opaque). `decode`: the
/// feature's output back onto the HDR picture: where the picture is
/// brighter than the proxy (above the shoulder), the luminance the proxy
/// lost is added to the feature's; elsewhere the picture is scaled as the
/// proxy is to it; the hue is the feature's (OKLab), clamped into AP1.
/// The add-on's legacy codec, at its defaults (transfer and colour
/// strength 1).
const SHADER: &str = r"
cbuffer Constants : register(b0) {
  uint2 Size;
  float White;
  uint Spare;
};
Texture2D<float4> Original : register(t0);
Texture2D<float4> Proxy : register(t1);
Texture2D<float4> Neural : register(t2);
RWTexture2D<float4> Output : register(u0);

float3 SrgbEncode(float3 c) {
  c = saturate(c);
  return c <= 0.0031308 ? c * 12.92 : 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}

float3 SrgbDecode(float3 c) {
  c = saturate(c);
  return c <= 0.04045 ? c / 12.92 : pow((c + 0.055) / 1.055, 2.4);
}

float Luminance(float3 c) {
  return dot(c, float3(0.2126, 0.7152, 0.0722));
}

float3 CbrtSigned(float3 v) {
  return sign(v) * pow(abs(v), 1.0 / 3.0);
}

float3 ToOkLab(float3 c) {
  const float3x3 rgb_to_lms = {
    0.4122214708, 0.5363325363, 0.0514459929,
    0.2119034982, 0.6806995451, 0.1073969566,
    0.0883024619, 0.2817188376, 0.6299787005
  };
  const float3x3 lms_to_lab = {
    0.2104542553, 0.7936177850, -0.0040720468,
    1.9779984951, -2.4285922050, 0.4505937099,
    0.0259040371, 0.7827717662, -0.8086757660
  };
  return mul(lms_to_lab, CbrtSigned(mul(rgb_to_lms, c)));
}

float3 FromOkLab(float3 lab) {
  const float3x3 lab_to_lms = {
    1.0, 0.3963377774, 0.2158037573,
    1.0, -0.1055613458, -0.0638541728,
    1.0, -0.0894841775, -1.2914855480
  };
  const float3x3 lms_to_rgb = {
    4.0767416621, -3.3077115913, 0.2309699292,
    -1.2684380046, 2.6097574011, -0.3413193965,
    -0.0041960863, -0.7034186147, 1.7076147010
  };
  float3 lms = mul(lab_to_lms, lab);
  return mul(lms_to_rgb, lms * lms * lms);
}

float3 ClampAp1(float3 c) {
  const float3x3 bt709_to_ap1 = {
    0.613097, 0.339523, 0.047379,
    0.070194, 0.916354, 0.013452,
    0.020616, 0.109570, 0.869815
  };
  const float3x3 ap1_to_bt709 = {
    1.705051, -0.621792, -0.083259,
    -0.130256, 1.140805, -0.010548,
    -0.024003, -0.128969, 1.152972
  };
  return mul(ap1_to_bt709, max(0.0, mul(bt709_to_ap1, c)));
}

float3 HueOkLab(float3 incorrect, float3 correct) {
  float3 incorrect_lab = ToOkLab(incorrect);
  const float3 correct_lab = ToOkLab(correct);
  const float incorrect_chroma = length(incorrect_lab.yz);
  const float correct_chroma = length(correct_lab.yz);
  incorrect_lab.yz = correct_lab.yz * (correct_chroma == 0.0 ? 1.0 : incorrect_chroma / correct_chroma);
  return ClampAp1(FromOkLab(incorrect_lab));
}

[numthreads(16, 16, 1)]
void encode(uint3 id : SV_DispatchThreadID) {
  if (any(id.xy >= Size)) return;
  float3 p = max(Original.Load(int3(id.xy, 0)).rgb, 0.0) / White;
  float m = max(p.x, max(p.y, p.z));
  [branch] if (m > 0.75) {
    p *= (0.75 + 0.25 * (1.0 - exp(-5.770780 * (m - 0.75)))) / max(m, 1e-6);
  }
  Output[id.xy] = float4(SrgbEncode(p), 1.0);
}

[numthreads(16, 16, 1)]
void decode(uint3 id : SV_DispatchThreadID) {
  if (any(id.xy >= Size)) return;
  const float4 source = Original.Load(int3(id.xy, 0));
  const float3 original = max(source.rgb, 0.0) / White;
  const float3 proxy = SrgbDecode(Proxy.Load(int3(id.xy, 0)).rgb);
  const float3 neural = SrgbDecode(Neural.Load(int3(id.xy, 0)).rgb);
  const float original_y = Luminance(original);
  const float proxy_y = Luminance(proxy);
  const float neural_y = Luminance(neural);
  float3 result = original;
  [branch] if (neural_y > 1e-5) {
    float ratio = original_y / max(proxy_y, 1e-6);
    if (original_y >= proxy_y) {
      ratio = (neural_y + max(0.0, original_y - proxy_y)) / neural_y;
    }
    result = HueOkLab(neural * ratio, neural);
  }
  Output[id.xy] = float4(result * White, source.a);
}
";

#[cfg(test)]
mod tests {
    #[test]
    fn terminal_failure_releases_only_the_cache_reference() {
        use super::{Arc, Mutex, OnceLock, take_failed_cache};
        let failure = OnceLock::new();
        let list = Arc::new(());
        let cache = Mutex::new(Some(list.clone()));
        assert!(take_failed_cache(&cache, &failure).is_none());
        assert_eq!(Arc::strong_count(&list), 2);
        failure.set("permanent failure".into()).unwrap();
        let cached = take_failed_cache(&cache, &failure).unwrap();
        assert!(cache.try_lock().unwrap().is_none());
        assert!(take_failed_cache(&cache, &failure).is_none());
        drop(cached);
        assert_eq!(Arc::strong_count(&list), 1);
    }

    #[test]
    fn the_hdr_passes_compile() {
        for entry in [windows::core::s!("encode"), windows::core::s!("decode")] {
            let code = crate::host::compile(super::SHADER, entry, windows::core::s!("cs_5_1"));
            assert!(code.is_ok_and(|c| !c.is_empty()), "{:?}", unsafe { entry.to_string() });
        }
    }

}
