//! DLSS Ray Reconstruction (`LARP_RR=1`), evaluated directly through NGX
//! (`NVSDK_NGX_Feature_RayReconstruction = 13`) at the title's FidelityFX dispatch.
//! The guide pass reads the G-buffer associated with the dispatch depth, the velocity
//! pass supplies the camera, and the opaque reflection tiles supply hit distance and
//! reflected-object motion.

mod convert;
pub(crate) mod energy;
pub(crate) mod gbuffer;
pub(crate) mod glass;
pub(crate) mod hit;
pub(crate) mod object_motion;
pub(super) mod specular_motion;
pub(crate) mod water;

use std::collections::VecDeque;
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32G8X24_TYPELESS, DXGI_FORMAT_R32_UINT,
};
use windows::core::PCSTR;

/// Logs a tracing event at most once per call site.
macro_rules! once {
    ($level:ident, $($arg:tt)+) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::$level!($($arg)+));
    }};
}
pub(super) use once;

/// `LARP_RR=1`: Ray Reconstruction is asked for (on only when the value is `1`).
fn opt_in() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| std::env::var_os("LARP_RR").is_some_and(|v| v == "1"))
}

/// Startup must validate the title and commit to the RR shader variants before
/// any draw hooks, guide work or evaluations are allowed.
pub(crate) fn asked() -> bool {
    larp_shader::emit::rr_enabled() && available()
}

fn model_path(folder: Option<&str>, exe: Option<&std::path::Path>) -> Option<std::path::PathBuf> {
    exe.and_then(std::path::Path::parent)
        .into_iter()
        .chain(folder.map(std::path::Path::new))
        .map(|dir| dir.join("nvngx_dlssd.dll"))
        .find(|file| file.is_file())
}

/// Compiles an HLSL compute shader (`cs_5_1`) using the system compiler.
pub(super) fn compile_cs(source: &str, entry: &str) -> Result<Vec<u8>, String> {
    let name = CString::new(entry).map_err(|e| e.to_string())?;
    crate::host::compile(source, PCSTR(name.as_ptr().cast()), windows::core::s!("cs_5_1"))
        .map_err(|e| e.to_string())
}

/// A UAV barrier for a single host resource.
pub(crate) fn uav_barrier(resource: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: non-owning pointer valid through the `ResourceBarrier` call.
                pResource: unsafe { std::mem::transmute_copy(resource) },
            }),
        },
    }
}

/// A live GPU buffer range bound as a raw `ByteAddressBuffer` SRV (`t` slot).
#[derive(Clone)]
pub(crate) struct BufferSlice {
    pub buffer: ID3D12Resource,
    pub offset: u64,
    pub size: u32,
}

/// Writes a raw `ByteAddressBuffer` SRV for `slice` (or a null raw buffer view when `None`).
pub(super) fn write_raw_buffer_srv(
    device: &ID3D12Device,
    slice: Option<&BufferSlice>,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    match slice {
        Some(slice) => {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: slice.offset / 4,
                        NumElements: slice.size / 4,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            crate::byteviews::srv(device, &slice.buffer, &desc, 4, at);
        }
        None => {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        NumElements: 1,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            // SAFETY: null raw buffer view into a slot of a heap of ours.
            unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at) };
        }
    }
}

/// A contiguous slice in the shared Ray Reconstruction shader-visible descriptor ring.
pub(super) struct DescriptorSlice {
    pub heap: &'static ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: usize,
}

impl DescriptorSlice {
    pub(super) fn at(&self, index: usize) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.cpu + index * self.step }
    }

    pub(super) fn gpu_handle(&self) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.gpu }
    }
}

struct DescriptorRing {
    heap: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: usize,
    cursor: Mutex<u32>,
}

// SAFETY: immutable D3D12 descriptor heap and mutex-guarded cursor; slices are disjoint across in-flight frames.
unsafe impl Send for DescriptorRing {}
// SAFETY: as above.
unsafe impl Sync for DescriptorRing {}

const DESCRIPTOR_RING_CAPACITY: u32 = 4096;

/// Allocates `count` contiguous shader-visible CBV/SRV/UAV descriptors from the shared RR ring.
pub(super) fn alloc_descriptors(device: &ID3D12Device, count: u32) -> Result<DescriptorSlice, String> {
    static RING: OnceLock<Result<DescriptorRing, String>> = OnceLock::new();
    let ring = RING
        .get_or_init(|| {
            let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
            // SAFETY: plain shader-visible heap creation and start handle queries.
            unsafe {
                let heap: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: kind,
                        NumDescriptors: DESCRIPTOR_RING_CAPACITY,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        ..Default::default()
                    })
                    .map_err(|e| format!("shared descriptor ring: {e}"))?;
                let cpu = heap.GetCPUDescriptorHandleForHeapStart().ptr;
                let gpu = heap.GetGPUDescriptorHandleForHeapStart().ptr;
                let step = device.GetDescriptorHandleIncrementSize(kind) as usize;
                Ok(DescriptorRing { heap, cpu, gpu, step, cursor: Mutex::new(0) })
            }
        })
        .as_ref()
        .map_err(Clone::clone)?;
    if count > DESCRIPTOR_RING_CAPACITY {
        return Err(format!("shared descriptor ring: {count} exceeds {DESCRIPTOR_RING_CAPACITY}"));
    }
    let mut cursor = ring.cursor.lock().unwrap_or_else(|e| e.into_inner());
    let base = if *cursor + count <= DESCRIPTOR_RING_CAPACITY {
        let start = *cursor;
        *cursor = start + count;
        start
    } else {
        *cursor = count;
        0
    } as usize;
    Ok(DescriptorSlice {
        heap: &ring.heap,
        cpu: ring.cpu + base * ring.step,
        gpu: ring.gpu + (base * ring.step) as u64,
        step: ring.step,
    })
}

/// Allocates a default-heap UAV buffer of `bytes` bytes in `COMMON` state.
pub(crate) fn uav_buffer(device: &ID3D12Device, bytes: u64) -> Option<ID3D12Resource> {
    let mut resource: Option<ID3D12Resource> = None;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    // SAFETY: plain default-heap buffer allocation.
    unsafe {
        device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut resource)
            .ok()?;
    }
    resource
}

#[cfg(test)]
pub(super) const IDENTITY: [[f32; 4]; 4] = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

/// General 4x4 Gauss-Jordan inverse; `None` if singular or non-finite.
pub(super) fn invert(m: &[[f32; 4]; 4]) -> Option<[[f32; 4]; 4]> {
    let mut a = [[0.0f64; 8]; 4];
    for r in 0..4 {
        for c in 0..4 {
            a[r][c] = f64::from(m[r][c]);
            a[r][c + 4] = if r == c { 1.0 } else { 0.0 };
        }
    }
    for col in 0..4 {
        let mut pivot = col;
        let mut best = a[col][col].abs();
        for (r, row) in a.iter().enumerate().skip(col + 1) {
            let v = row[col].abs();
            if v > best {
                best = v;
                pivot = r;
            }
        }
        if !best.is_finite() || best < 1e-12 {
            return None;
        }
        if pivot != col {
            a.swap(col, pivot);
        }
        let inv = 1.0 / a[col][col];
        for entry in &mut a[col] {
            *entry *= inv;
        }
        for r in 0..4 {
            if r == col {
                continue;
            }
            let factor = a[r][col];
            if factor != 0.0 {
                let row_col = a[col];
                for c in 0..8 {
                    a[r][c] -= factor * row_col[c];
                }
            }
        }
    }
    let mut out = [[0.0f32; 4]; 4];
    for r in 0..4 {
        for c in 0..4 {
            let v = a[r][c + 4] as f32;
            if !v.is_finite() {
                return None;
            }
            out[r][c] = v;
        }
    }
    Some(out)
}

/// Where roughness is: the normals' alpha, the red channel of a texture of its own, or gloss
/// (smoothness) in a red channel, roughness being one minus it (`roughness:<n>gloss`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Roughness {
    Packed,
    Slot(usize),
    Gloss(usize),
}

/// How the normals' slot holds the normal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Normals {
    Plain,
    Oct24,
}

/// What the specular slot holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Specular {
    Albedo,
    F0,
    F0Squared,
}

/// G-buffer layout description.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Map {
    pub pass: Vec<u32>,
    pub albedo: usize,
    pub specular: usize,
    pub specular_kind: Specular,
    pub normals: usize,
    pub normals_kind: Normals,
    pub roughness: Roughness,
    pub specular_motion: Option<usize>,
}

/// Built-in G-buffer layout for the title:
/// slot 0 = sRGB diffuse albedo (f29), slot 1 = gloss + oct24 normal (f28), slot 2 = F0 squared (f28).
pub(crate) const BUILT_IN: &str =
    "pass:29/28/28/28/28/28,albedo:0,specular:2f0sq,normals:1oct24,roughness:1gloss";

fn slot_and_suffix(key: &str, value: &str) -> Result<(usize, String), String> {
    let digits = value.chars().take_while(char::is_ascii_digit).count();
    let slot = value[..digits]
        .parse::<usize>()
        .map_err(|_| format!("{key}: `{value}` is not a slot number"))?;
    Ok((slot, value[digits..].trim().to_ascii_lowercase()))
}

impl Map {
    pub(crate) fn parse(spec: &str) -> Result<Map, String> {
        let mut pass = None;
        let (mut albedo, mut specular, mut normals, mut roughness, mut specular_motion) =
            (None, None, None, None, None);
        for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (key, value) = part
                .split_once(':')
                .ok_or_else(|| format!("`{part}` is not key:value"))?;
            let (key, value) = (key.trim().to_ascii_lowercase(), value.trim());
            let plain = |v: &str| match slot_and_suffix(&key, v)? {
                (n, s) if s.is_empty() => Ok(n),
                (_, s) => Err(format!("{key}: `{s}` after the slot means nothing here")),
            };
            match key.as_str() {
                "pass" => {
                    let formats = value
                        .split('/')
                        .map(|f| match f.trim() {
                            "_" => Ok(0),
                            f => f
                                .parse::<u32>()
                                .map_err(|_| format!("pass: `{f}` is not a format number")),
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    pass = Some(formats);
                }
                "albedo" => albedo = Some(plain(value)?),
                "specular" => {
                    let (n, s) = slot_and_suffix(&key, value)?;
                    let kind = match s.as_str() {
                        "" => Specular::Albedo,
                        "f0" => Specular::F0,
                        "f0sq" => Specular::F0Squared,
                        _ => return Err(format!("specular: `{s}` is not f0 or f0sq")),
                    };
                    specular = Some((n, kind));
                }
                "normals" => {
                    let (n, s) = slot_and_suffix(&key, value)?;
                    let kind = match s.as_str() {
                        "" => Normals::Plain,
                        "oct24" => Normals::Oct24,
                        _ => return Err(format!("normals: `{s}` is not oct24")),
                    };
                    normals = Some((n, kind));
                }
                "roughness" => {
                    let (n, s) = slot_and_suffix(&key, value)?;
                    if !matches!(s.as_str(), "" | "a" | "gloss") {
                        return Err(format!("roughness: `{s}` is not a or gloss"));
                    }
                    roughness = Some((n, s));
                }
                "specmv" => specular_motion = Some(plain(value)?),
                _ => {
                    return Err(format!(
                        "unknown key `{key}` (pass, albedo, specular, normals, roughness, specmv)"
                    ));
                }
            }
        }
        let missing = |name: &str| format!("no {name} (needs pass, albedo, specular, normals, roughness)");
        let pass = pass.ok_or_else(|| missing("pass"))?;
        let albedo = albedo.ok_or_else(|| missing("albedo"))?;
        let (specular, specular_kind) = specular.ok_or_else(|| missing("specular"))?;
        let (normals, normals_kind) = normals.ok_or_else(|| missing("normals"))?;
        let (rough_slot, how) = roughness.ok_or_else(|| missing("roughness"))?;
        let red_free = normals_kind == Normals::Oct24;
        let roughness = match (how.as_str(), rough_slot == normals) {
            ("a", true) if red_free => {
                return Err(format!(
                    "roughness:{rough_slot}a: with normals:{normals}oct24 the alpha holds part of the normal"
                ));
            }
            ("a", true) => Roughness::Packed,
            ("a", false) => {
                return Err(format!(
                    "roughness:{rough_slot}a: roughness in an alpha channel is taken only from the normals' slot ({normals}); a texture of its own is read in red"
                ));
            }
            (_, true) if !red_free => {
                return Err(format!(
                    "roughness:{rough_slot} is the normals' slot: write roughness:{rough_slot}a for its alpha"
                ));
            }
            ("gloss", _) => Roughness::Gloss(rough_slot),
            _ => Roughness::Slot(rough_slot),
        };
        let map = Map { pass, albedo, specular, specular_kind, normals, normals_kind, roughness, specular_motion };
        for (name, slot) in map.slots() {
            match map.pass.get(slot) {
                None => return Err(format!("{name}:{slot}: the pass has {} slots", map.pass.len())),
                Some(0) => return Err(format!("{name}:{slot}: that slot is bound with a null view")),
                Some(_) => {}
            }
        }
        Ok(map)
    }

    pub(crate) fn roughness_slot(&self) -> usize {
        match self.roughness {
            Roughness::Packed => self.normals,
            Roughness::Slot(slot) | Roughness::Gloss(slot) => slot,
        }
    }

    fn slots(&self) -> Vec<(&'static str, usize)> {
        let mut slots = vec![
            ("albedo", self.albedo),
            ("specular", self.specular),
            ("normals", self.normals),
            ("roughness", self.roughness_slot()),
        ];
        if let Some(slot) = self.specular_motion {
            slots.push(("specmv", slot));
        }
        slots
    }

    pub(crate) fn converts(&self) -> bool {
        self.normals_kind != Normals::Plain
            || self.specular_kind != Specular::Albedo
            || matches!(self.roughness, Roughness::Gloss(_))
    }

    fn plain_normals_refused(&self, format: u32) -> Option<&'static str> {
        if self.normals_kind != Normals::Plain {
            return None;
        }
        refuse(Check::Normals, format)
    }
}

pub(crate) fn map() -> &'static Map {
    static MAP: OnceLock<Map> = OnceLock::new();
    MAP.get_or_init(|| Map::parse(BUILT_IN).expect("built-in G-buffer map"))
}

/// Frames within which a G-buffer or camera observation is considered fresh.
pub(crate) const FRESH_FRAMES: u64 = 12;

/// DXGI typeless formats that need their view format to create a typed SRV.
pub(crate) fn typeless(format: u32) -> bool {
    matches!(format, 1 | 5 | 9 | 15 | 19 | 23 | 27 | 33 | 39 | 44 | 48 | 53 | 60 | 70 | 73 | 76 | 79 | 82 | 90 | 92 | 94 | 97)
}

#[derive(Clone, Copy)]
enum Check {
    Albedo,
    Normals,
    Roughness,
    Motion,
}

fn refuse(check: Check, format: u32) -> Option<&'static str> {
    if typeless(format) {
        return Some("typeless format cannot be passed directly to Ray Reconstruction");
    }
    match check {
        Check::Albedo => match format {
            2 | 10 | 24 | 26 | 28 | 29 | 87 | 91 => None,
            _ => Some("unsupported albedo format"),
        },
        Check::Normals => match format {
            2 | 6 | 10 | 24 | 28 | 31 | 87 => None,
            _ => Some("unsupported normals format"),
        },
        Check::Roughness => match format {
            10 | 11 | 16 | 24 | 28 | 34 | 41 | 54 | 56 | 61 => None,
            _ => Some("unsupported roughness format"),
        },
        Check::Motion => match format {
            16 | 34 => None,
            _ => Some("unsupported motion vector format"),
        },
    }
}

fn input_region(texture: &D3D12_RESOURCE_DESC, [width, height]: [u32; 2]) -> bool {
    texture.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && texture.SampleDesc.Count == 1
        && texture.DepthOrArraySize == 1
        && texture.Width >= u64::from(width)
        && texture.Height >= height
}

// Water and glass address each ray as either one pixel or a 2x2 cell.
fn reflection_grid(render: [u32; 2], distance: &D3D12_RESOURCE_DESC, name: &str) -> Result<[u32; 2], String> {
    let half = render.map(|n| n.div_ceil(2));
    for grid in [render, half] {
        if distance.Width == u64::from(grid[0]) && distance.Height == grid[1] {
            return Ok(grid);
        }
    }
    Err(format!("{name}: unexpected reflection grid {}x{} for {}x{}", distance.Width, distance.Height, render[0], render[1]))
}

/// NGX reported `SuperSamplingDenoising.Available == 1` at startup.
static AVAILABLE: AtomicBool = AtomicBool::new(false);
/// Given up for the run: NGX refused [`GIVE_UP_AFTER`] evaluations in a row.
static GIVEN_UP: AtomicBool = AtomicBool::new(false);
static FAILED_IN_A_ROW: AtomicU64 = AtomicU64::new(0);
const GIVE_UP_AFTER: u64 = 30;
static USED: AtomicU64 = AtomicU64::new(0);
static FELL_BACK: AtomicU64 = AtomicU64::new(0);

/// Which upscaler took the last upscaling: 0 none yet, 1 DLSS SR, 2 Ray Reconstruction.
static LAST_TAKEN: AtomicU8 = AtomicU8::new(0);
static SWITCHES: AtomicU64 = AtomicU64::new(0);

/// Probes NGX capability parameters for DLSS Ray Reconstruction (`SuperSamplingDenoising.*`).
/// Called during `dlss::prepare()` only when `LARP_RR=1`.
pub(super) fn probe(map: super::Map, model: Option<&str>) -> Option<String> {
    if !opt_in() {
        return None;
    }
    let Some(file) = model_path(model, std::env::current_exe().ok().as_deref()) else {
        let why = "Ray Reconstruction unavailable (nvngx_dlssd.dll missing beside the executable or in LARP_DLSS_PATH)";
        tracing::warn!("{why}, staying on DLSS Super Resolution");
        return Some(why.to_owned());
    };
    let available = map.get_i32(c"SuperSamplingDenoising.Available");
    let old_driver = map.get_i32(c"SuperSamplingDenoising.NeedsUpdatedDriver");
    let init_result = map.get_i32(c"SuperSamplingDenoising.FeatureInitResult");
    if old_driver.is_some_and(|v| v != 0) {
        tracing::warn!("DLSS Ray Reconstruction: needs a newer NVIDIA driver; staying on DLSS SR");
        return Some("Ray Reconstruction not available (driver update required)".to_owned());
    }
    if available != Some(1) || init_result.is_some_and(|r| !super::succeeded(r as u32)) {
        let reason = format!(
            "SuperSamplingDenoising.Available {available:?}, FeatureInitResult {init_result:?}; model folder {}",
            model.unwrap_or("none")
        );
        tracing::warn!("DLSS Ray Reconstruction: not available ({reason}); staying on DLSS SR");
        return Some(format!("Ray Reconstruction not available ({reason})"));
    }
    AVAILABLE.store(true, Release);
    tracing::info!(model = %file.display(), "DLSS Ray Reconstruction: NGX SuperSamplingDenoising available");
    Some("Ray Reconstruction available".to_owned())
}

/// Whether NGX confirmed Ray Reconstruction support at startup.
pub(crate) fn available() -> bool {
    opt_in() && AVAILABLE.load(Acquire)
}

/// Whether Ray Reconstruction is active for this run (available and not given up).
pub(crate) fn ready() -> bool {
    asked() && !GIVEN_UP.load(Acquire)
}

/// Share the recording path's OnceLocks. The host lives for the process, and
/// this worker never touches title memory, command lists or NGX features.
pub(super) fn warm_pipelines() {
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        let spawned = std::thread::Builder::new().name("larp-rr-warm".into()).spawn(|| {
            let Some(host) = crate::host::host() else { return };
            let device = &host.device;
            // SAFETY: query the process-lifetime device before starting each batch.
            let active = || ready() && unsafe { device.GetDeviceRemovedReason().is_ok() };
            if !active() {
                return;
            }
            let start = std::time::Instant::now();
            let energy = energy::warm();
            let energy_ms = start.elapsed().as_millis() as u64;
            if !active() {
                return;
            }
            let objects = object_motion::warm();
            let guides = convert::warm(device);
            let water = water::warm(device);
            let glass = glass::warm(device);
            let motion = specular_motion::warm(device);
            tracing::info!(
                target: "larp_gpu::performance",
                energy, energy_ms, objects, guides, water, glass, motion,
                total_ms = start.elapsed().as_millis() as u64,
                "Ray Reconstruction: background pipeline warmup finished"
            );
            if active() {
                crate::sharpen::warm();
            }
        });
        if let Err(error) = spawned {
            tracing::warn!(%error, "Ray Reconstruction: pipelines will be made on first use");
        }
    });
}

fn taken_code(by_rr: bool) -> u8 {
    if by_rr { 2 } else { 1 }
}

/// Whether an upscaling by Ray Reconstruction (`by_rr`) or SR follows one by the other.
pub(super) fn switching(by_rr: bool) -> bool {
    let last = LAST_TAKEN.load(Relaxed);
    last != 0 && last != taken_code(by_rr)
}

/// Records which upscaler ran this frame.
pub(super) fn took(by_rr: bool) {
    if by_rr {
        FAILED_IN_A_ROW.store(0, Relaxed);
        if USED.fetch_add(1, Relaxed) == 0 {
            tracing::info!("DLSS Ray Reconstruction: first upscaling recorded");
        }
    }
    let before = LAST_TAKEN.swap(taken_code(by_rr), Relaxed);
    if before != 0 && before != taken_code(by_rr) {
        let switches = SWITCHES.fetch_add(1, Relaxed) + 1;
        if switches <= 20 || switches.is_multiple_of(100) {
            tracing::info!(
                switches,
                to = if by_rr { "Ray Reconstruction" } else { "DLSS SR" },
                "DLSS: the upscaler changed; its history starts anew (reset in this frame's parameters)"
            );
        }
    }
}

/// The title's camera-relative view and right-handed projection from the fullscreen velocity pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    pub world_to_view: [[f32; 4]; 4],
    pub view_to_world: [[f32; 4]; 4],
    /// Title origin offset in world axes.
    pub position: [f32; 3],
    pub scale: [f32; 2],
    pub jitter: [f32; 2],
    pub projection: [[f32; 4]; 4],
    pub inverse_projection: [[f32; 4]; 4],
}

impl View {
    pub(crate) fn of_constants(bytes: &[u8; 480]) -> Option<View> {
        let word = |i: usize| {
            f32::from_le_bytes([bytes[i * 4], bytes[i * 4 + 1], bytes[i * 4 + 2], bytes[i * 4 + 3]])
        };
        let block = |at: usize| -> [[f32; 4]; 4] {
            std::array::from_fn(|r| std::array::from_fn(|c| word(at + r * 4 + c)))
        };
        let (rotation, inverse) = (block(0), block(32));
        let rotation_rows = (0..3).all(|i| {
            let len2: f32 = (0..3).map(|k| rotation[i][k] * rotation[i][k]).sum();
            let orth = (0..3).all(|j| {
                i == j || (0..3).map(|k| rotation[i][k] * rotation[j][k]).sum::<f32>().abs() < 1e-3
            });
            (len2 - 1.0).abs() < 1e-3 && rotation[i][3] == 0.0 && inverse[i][3] == 0.0 && orth
        });
        let no_translation = rotation[3] == [0.0, 0.0, 0.0, 1.0] && inverse[3] == [0.0, 0.0, 0.0, 1.0];
        let transposed = (0..3).all(|i| (0..3).all(|j| (rotation[i][j] - inverse[j][i]).abs() < 1e-4));
        let position = [word(48), word(49), word(50)];
        let mut projection = block(16);
        let scale = [word(16), word(21)];
        if !(rotation_rows
            && no_translation
            && transposed
            && position.iter().all(|v| v.is_finite())
            && projection.iter().flatten().all(|v| v.is_finite())
            && scale.iter().all(|&v| v > 0.0)
            && projection[2][3] == -1.0
            && projection[3][3] == 0.0)
        {
            return None;
        }
        let jitter = [projection[2][0], projection[2][1]];
        projection[2][0] = 0.0;
        projection[2][1] = 0.0;
        let inverse_projection = invert(&projection)?;
        Some(View {
            world_to_view: rotation,
            view_to_world: inverse,
            position,
            scale,
            jitter,
            projection,
            inverse_projection,
        })
    }

    pub(super) fn eye_position(&self) -> [f32; 3] {
        self.position.map(|offset| -offset)
    }

    /// Full row-major WorldToView matrix with camera eye translation in row 3.
    pub(super) fn world_to_camera_view(&self) -> [[f32; 4]; 4] {
        let eye = self.eye_position();
        let mut matrix = self.world_to_view;
        for (axis, offset) in matrix[3][..3].iter_mut().enumerate() {
            *offset = -(0..3).map(|i| eye[i] * self.world_to_view[i][axis]).sum::<f32>();
        }
        matrix
    }

    pub(super) fn clip_to_previous(&self, previous: &View) -> [[f32; 4]; 4] {
        let multiply = |left: &[[f32; 4]; 4], right: &[[f32; 4]; 4]| -> [[f32; 4]; 4] {
            std::array::from_fn(|r| std::array::from_fn(|c| (0..4).map(|k| left[r][k] * right[k][c]).sum()))
        };
        let mut relative = multiply(&self.view_to_world, &previous.world_to_view);
        let current_eye = self.eye_position();
        let previous_eye = previous.eye_position();
        for (axis, out) in relative[3][..3].iter_mut().enumerate() {
            *out = (0..3)
                .map(|i| (current_eye[i] - previous_eye[i]) * previous.world_to_view[i][axis])
                .sum();
        }
        multiply(&multiply(&self.inverse_projection, &relative), &previous.projection)
    }
}

struct RecordedView {
    frame: u64,
    viewport: [f32; 2],
    depth: u64,
    view: View,
    prepass: bool,
    consumed: bool,
}

impl RecordedView {
    fn push(views: &mut VecDeque<Self>, mut observation: Self) {
        views.retain(|sample| sample.frame >= observation.frame.saturating_sub(FRESH_FRAMES));
        if let Some(existing) = views.iter_mut().find(|sample| {
            sample.frame == observation.frame
                && sample.depth == observation.depth
                && sample.viewport == observation.viewport
                && sample.view == observation.view
        }) {
            // A camera seen in both passes has velocity data in either recording order.
            existing.prepass &= observation.prepass;
            return;
        }
        if views.len() >= 32 {
            views.pop_front();
        }
        observation.consumed = false;
        views.push_back(observation);
    }

    fn fits_surface(&self, render: [u32; 2], now: u64, depth_serial: u64) -> bool {
        (now.saturating_sub(FRESH_FRAMES)..=now.saturating_add(4)).contains(&self.frame)
            && self.depth == depth_serial
            && (self.viewport[0] - render[0] as f32).abs() < 1.0
            && (self.viewport[1] - render[1] as f32).abs() < 1.0
    }

    fn rank(&self, now: u64) -> (u64, bool, bool, bool) {
        (self.frame.abs_diff(now), self.frame > now, self.consumed, self.prepass)
    }

    fn fits(&self, render: [u32; 2], jitter: [f32; 2], now: u64, depth_serial: u64) -> bool {
        self.fits_surface(render, now, depth_serial)
            && (0..2).all(|axis| {
                let pixels = self.view.jitter[axis] * render[axis] as f32 * [-0.5, 0.5][axis];
                (pixels - jitter[axis]).abs() < 0.015
            })
    }
}

static VIEWS: Mutex<VecDeque<RecordedView>> = Mutex::new(VecDeque::new());

// Tile stamps use the projection's displacement, which can have the
// opposite sign from the sample offset passed to NGX. Only a matching
// camera on this frame and depth surface can establish that difference.
fn guide_jitter(views: &VecDeque<RecordedView>, render: [u32; 2], jitter: [f32; 2], now: u64, depth: u64) -> [f32; 2] {
    let opposite = jitter.map(|v| -v);
    let mut matched = jitter;
    for sample in views.iter().rev().filter(|s| s.frame == now) {
        if sample.fits(render, jitter, now, depth) {
            return jitter;
        }
        if sample.fits(render, opposite, now, depth) {
            matched = opposite;
        }
    }
    matched
}

/// Frame counter read by the reflection prepass PCG3D hash (`USER_REFLECTION_FRAME`).
pub(crate) fn reflection_sample_frame() -> u32 {
    (crate::queue::presented() + 1) as u32
}

/// Active Ray Reconstruction reflection quality tier (full-grid unbiased adaptive sub-sampling):
/// 0 = low (per-pixel adaptive 1/16, 1/8, 1/4 spp across opaque, glass, and water),
/// 1 = medium (default: adaptive 1/8, 1/4, 1/2 spp opaque and water; 1/4 spp glass),
/// 2 = high (adaptive 1/4, 1/2, 3/4, 1.00 spp across opaque, glass, and water),
/// 3 = ultra (1.00 spp everywhere).
static RR_REFLECTION_QUALITY: AtomicU32 = AtomicU32::new(1);

/// Sets the Ray Reconstruction reflection quality tier (`0..=3`, clamped).
pub fn set_reflection_quality(level: u32) {
    let clamped = level.min(3);
    let prev = RR_REFLECTION_QUALITY.swap(clamped, Relaxed);
    if prev != clamped {
        tracing::info!(level = clamped, "Ray Reconstruction: reflection quality tier updated");
    }
}

/// Number of traced pixels per 2x2 block (`1..=4`) for the active reflection quality tier.
pub(crate) fn reflection_block_count() -> u32 {
    RR_REFLECTION_QUALITY.load(Relaxed).min(3) + 1
}

/// Per-layer full-grid sub-sampling rate codes (`USER_REFLECTION_FRAME` dword 1):
/// bits 0..=2 opaque, bits 4..=6 glass, bits 8..=10 water (`0` stock, `1..=4` fixed `1/4..4/4`,
/// `5` adaptive `1/16..1/4`, `6` adaptive `1/8..1/2`, `7` adaptive `1/4..1.00`).
/// Glass uses adaptive `1/16..1/4` on `low`, fixed `0.25 spp` on `medium`, adaptive `1/4..1.00`
/// on `high`, and `1.00 spp` on `ultra`.
pub(crate) fn reflection_keep_mask() -> u32 {
    match reflection_block_count() {
        1 => 0x555,
        2 => 0x616,
        3 => 0x777,
        _ => 0x444,
    }
}

/// Inverse sampling rate applied to traced opaque pixels in `energy.rs` for fixed-rate tiers
/// (`1..=4`). On adaptive `low` (`5`), `energy.rs` reads the exact per-pixel rate tag from
/// `ray_word` bits 24..25 instead.
pub(crate) fn reflection_opaque_inv_rate() -> f32 {
    match reflection_keep_mask() & 7 {
        1 => 4.0,
        2 => 2.0,
        3 => 4.0 / 3.0,
        _ => 1.0,
    }
}

/// Records the camera constants observed in the velocity pass or reflection prepass.
pub(crate) fn note_view(constants: &[u8; 480], viewport: Option<[f32; 2]>, depth: usize) {
    if !asked() {
        return;
    }
    let Some(view) = View::of_constants(constants) else {
        return;
    };
    let frame = crate::queue::presented() + 1;
    let Some(depth) = crate::resource::host_copy_made(depth as crate::object::This) else {
        return;
    };
    let prepass = viewport.is_none();
    let viewport = viewport.unwrap_or_else(|| {
        // SAFETY: live host texture.
        let desc = unsafe { depth.texture.GetDesc() };
        [desc.Width as f32, desc.Height as f32]
    });
    let mut views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    RecordedView::push(
        &mut views,
        RecordedView { frame, viewport, depth: depth.serial, view, prepass, consumed: false },
    );
}

/// Matches a recorded camera to the upscale dispatch with an exact jitter match.
fn associate_view(render: [u32; 2], jitter: [f32; 2], now: u64, depth_serial: u64) -> Option<View> {
    let mut views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    let matched = views
        .iter_mut()
        .rev()
        .filter(|s| s.fits(render, jitter, now, depth_serial))
        .min_by_key(|s| s.rank(now))?;
    matched.consumed = true;
    Some(matched.view)
}

/// Multi-thread recording race fallback: returns the freshest camera recorded on the same
/// depth target and render viewport so Ray Reconstruction stays active instead of flashing
/// an undenoised DLSS SR frame when the velocity/reflection thread records after DLSS.
fn recent_surface_view(render: [u32; 2], now: u64, depth_serial: u64) -> Option<View> {
    let views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    views
        .iter()
        .rev()
        .filter(|s| s.fits_surface(render, now, depth_serial))
        .min_by_key(|s| s.rank(now))
        .map(|s| s.view)
}

/// Prepared guide textures and camera state for one Ray Reconstruction dispatch.
pub(super) struct Guides {
    pub diffuse_albedo: ID3D12Resource,
    pub specular_albedo: ID3D12Resource,
    pub normals: ID3D12Resource,
    pub roughness: Option<ID3D12Resource>,
    pub specular_hit_distance: Option<ID3D12Resource>,
    pub specular_motion: Option<ID3D12Resource>,
    pub glass_layer: Option<ID3D12Resource>,
    pub hit_owners: Option<usize>,
    pub view: View,
    pub packed: bool,
    pub _held: Vec<crate::resource::Held>,
}

fn prepared(
    host: &crate::host::HostList,
    bound: &gbuffer::Bound,
    slot: usize,
    name: &str,
    held: &mut Vec<crate::resource::Held>,
    least: [u32; 2],
) -> Result<(ID3D12Resource, u32), String> {
    let source = bound.slots[slot];
    let prepared = prepared_texture(host, source.resource, name, held, least)?;
    if crate::resource::host_copy_made(source.resource as crate::object::This)
        .is_none_or(|copy| copy.serial != source.serial)
    {
        return Err(format!("{name} (slot {slot}): its G-buffer texture changed"));
    }
    Ok(prepared)
}

/// Pins a title texture and marks it readable as a shader input on `host`.
pub(super) fn prepared_texture(
    host: &crate::host::HostList,
    resource: usize,
    name: &str,
    held: &mut Vec<crate::resource::Held>,
    least: [u32; 2],
) -> Result<(ID3D12Resource, u32), String> {
    let Some(pinned) = crate::resource::held_texture(resource) else {
        return Err(format!("{name}: its texture is gone"));
    };
    let raw = pinned.get();
    held.push(pinned);
    let Some(texture) = super::input_resource(host, raw) else {
        return Err(format!("{name}: its texture has no host copy"));
    };
    // SAFETY: a live host texture kept alive by `held`.
    let desc = unsafe { texture.GetDesc() };
    if !input_region(&desc, least) {
        return Err(format!("{name} needs a single-sample 2D {}x{} input region", least[0], least[1]));
    }
    Ok((texture.clone(), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 as u32))
}

/// Dispatch inputs needed to gather guides and build specular motion vectors.
pub(super) struct DispatchInfo<'a> {
    pub dispatch_number: u64,
    pub render: [u32; 2],
    pub native: bool,
    pub jitter: [f32; 2],
    pub mvec_scale: [f32; 2],
    pub hdr: bool,
    pub motion_at_output: bool,
    pub reset: bool,
    pub depth_title: usize,
    pub primary_depth: &'a ID3D12Resource,
    pub primary_motion: &'a ID3D12Resource,
}

/// Gathers and converts the Ray Reconstruction guides for one dispatch.
/// Returns `None` if Ray Reconstruction is inactive or any required input is unavailable.
pub(super) fn gather(host: &crate::host::HostList, info: &DispatchInfo<'_>) -> Option<Guides> {
    if !ready() {
        return None;
    }
    let map = map();
    if !info.hdr {
        return fallback("the title's colour is not HDR, and Ray Reconstruction takes HDR colour only");
    }
    // SAFETY: live host textures from `dlss::dispatch`.
    let (depth_desc, motion_desc) = unsafe { (info.primary_depth.GetDesc(), info.primary_motion.GetDesc()) };
    if !input_region(&depth_desc, info.render) {
        return fallback("primary depth needs a single-sample 2D region at render resolution");
    }
    if info.motion_at_output || !input_region(&motion_desc, info.render) {
        return fallback("primary motion vectors need a single-sample 2D render-resolution input region");
    }
    if let Some(why) = refuse(Check::Motion, motion_desc.Format.0 as u32) {
        return fallback(&format!("primary motion vectors: {why}"));
    }
    let depth_serial = crate::resource::host_copy_made(info.depth_title as crate::object::This).map(|d| d.serial);
    let now = crate::queue::presented() + 1;
    let Some(bound) = gbuffer::latest(info.depth_title) else {
        return fallback(&format!(
            "the G-buffer pass {} needs the upscale's depth texture",
            gbuffer::pass_key(&map.pass)
        ));
    };
    if !(now.saturating_sub(FRESH_FRAMES)..=now.saturating_add(4)).contains(&bound.frame) {
        return fallback(&format!(
            "the G-buffer pass {} needs a binding within {FRESH_FRAMES} frames of the upscale",
            gbuffer::pass_key(&map.pass)
        ));
    }
    if bound.size != info.render {
        return fallback(&format!(
            "the G-buffer pass last bound is {}x{}, not the {}x{} render",
            bound.size[0], bound.size[1], info.render[0], info.render[1]
        ));
    }
    let jitter = depth_serial.map_or(info.jitter, |serial| {
        let views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
        guide_jitter(&views, info.render, info.jitter, now, serial)
    });
    let reflection = if hit::requested() && map.converts() && map.specular_motion.is_none() {
        hit::take(host, now, info.depth_title, jitter, info.render)
    } else {
        None
    };
    let matched_view = depth_serial
        .and_then(|serial| associate_view(info.render, jitter, now, serial))
        .or_else(|| reflection.as_ref().and_then(|h| h.view))
        .map(|v| (v, true))
        .or_else(|| depth_serial.and_then(|serial| recent_surface_view(info.render, now, serial)).map(|v| (v, false)));
    let Some((view, exact_jitter)) = matched_view else {
        return fallback("the title camera does not match the upscale jitter and viewport");
    };
    let mut held = Vec::new();
    let mut hit_distance = None;
    let hit_owners = reflection.as_ref().map(|h| h.resources[1].get() as usize);
    if hit::requested() && map.converts() && map.specular_motion.is_none() {
        let found = match reflection {
            Some(hit::Matched { resources: [distance, owners], stamp, .. }) => (|| {
                let half = info.render.map(|pixels| pixels.div_ceil(2));
                let validate = |texture: &ID3D12Resource, format, size: [u32; 2]| {
                    // SAFETY: a live texture.
                    let desc = unsafe { texture.GetDesc() };
                    if desc.Format != format
                        || desc.Width != u64::from(size[0])
                        || desc.Height != size[1]
                        || desc.SampleDesc.Count != 1
                        || desc.DepthOrArraySize != 1
                        || desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
                    {
                        return Err(format!(
                            "specular hit distance: unexpected tile input {}x{} format {}",
                            desc.Width, desc.Height, desc.Format.0
                        ));
                    }
                    Ok(())
                };
                validate(info.primary_depth, DXGI_FORMAT_R32G8X24_TYPELESS, info.render)?;
                let (distance, _) = prepared_texture(host, distance.get() as usize, "specular hit distance", &mut held, half)?;
                // SAFETY: live texture.
                let desc = unsafe { distance.GetDesc() };
                let grid = if desc.Width == u64::from(info.render[0]) && desc.Height == info.render[1] {
                    info.render
                } else {
                    half
                };
                validate(&distance, DXGI_FORMAT_R16G16_FLOAT, grid)?;
                let (owners, _) = prepared_texture(host, owners.get() as usize, "specular hit distance", &mut held, grid)?;
                validate(&owners, DXGI_FORMAT_R32_UINT, grid)?;
                Ok(convert::HitInputs {
                    textures: [distance, owners, info.primary_depth.clone()],
                    stamp,
                })
            })(),
            None => Err("specular hit distance: no reflection tile binding matches the upscale depth and size".to_owned()),
        };
        match found {
            Ok(textures) => {
                once!(info, "Ray Reconstruction: bound reflection tile hit distance");
                hit_distance = Some(textures);
            }
            // At 1:1 the first G-buffer can precede its optional reflection tile.
            // Use the regular no-hit path instead of allocating SR for one frame.
            // A present but invalid binding still takes the startup fallback.
            Err(_) if info.native && hit_owners.is_none() && USED.load(Relaxed) == 0 => {
                once!(info, "Ray Reconstruction: starting at native resolution before the first reflection tile");
            }
            Err(why) if USED.load(Relaxed) == 0 => return fallback(&why),
            Err(why) => tracing::debug!("Ray Reconstruction: transient {why}; keeping RR active"),
        }
    }

    if map.converts() {
        let mut done: Vec<(usize, ID3D12Resource)> = Vec::new();
        let mut input = |slot: usize, name: &str| -> Result<convert::Input, String> {
            let texture = match done.iter().find(|d| d.0 == slot) {
                Some((_, texture)) => texture.clone(),
                None => {
                    let (texture, _) = prepared(host, &bound, slot, name, &mut held, info.render)?;
                    done.push((slot, texture.clone()));
                    texture
                }
            };
            Ok(convert::Input { texture, view_format: map.pass[slot] })
        };
        let inputs = match (|| -> Result<_, String> {
            Ok([
                input(map.albedo, "diffuse albedo")?,
                input(map.normals, "normals")?,
                input(map.roughness_slot(), "roughness")?,
                input(map.specular, "specular")?,
            ])
        })() {
            Ok(inputs) => inputs,
            Err(why) => return fallback(&why),
        };
        if let Some(why) = map.plain_normals_refused(convert::view_format(&inputs[1]).0 as u32) {
            return fallback(&format!("normals (slot {}): {why}", map.normals));
        }
        let mut specular_motion = None;
        if let Some(slot) = map.specular_motion {
            let (texture, _) = match prepared(host, &bound, slot, "specular motion vectors", &mut held, info.render) {
                Ok(p) => p,
                Err(why) => return fallback(&why),
            };
            // SAFETY: live texture.
            let desc = unsafe { texture.GetDesc() };
            if let Some(why) = refuse(Check::Motion, desc.Format.0 as u32) {
                return fallback(&format!("specular motion vectors (slot {slot}): {why}"));
            }
            specular_motion = Some(texture);
        }
        // Keep the three shared guides writable until both optional passes have
        // finished. Restore them even if a layer was stale or failed to record.
        let water_guides = hit_distance.is_some() && water::requested();
        let glass_guides = hit_distance.is_some() && glass::requested();
        let leave_writable = water_guides || glass_guides;
        crate::cardzones::own(host, "layer: RR convert");
        let made = match convert::record(
            host,
            info.render,
            jitter,
            convert::Kinds::of(map),
            &inputs,
            hit_distance.as_ref(),
            Some(view),
            leave_writable,
        ) {
            Ok(made) => made,
            Err(why) => return fallback(&format!("the conversion pass: {why}")),
        };
        if water_guides {
            match water::apply(host, info.render, &made, Some(view), info.primary_depth, &mut held, FRESH_FRAMES) {
                Ok(true) => once!(info, "Ray Reconstruction: guides of the water surface"),
                Ok(false) => {}
                Err(why) => once!(warn, "Ray Reconstruction: {why}"),
            }
        }
        let mut glass_layer = None;
        if glass_guides {
            match glass::apply(host, info.render, &made, Some(view), info.primary_depth, &mut held, FRESH_FRAMES) {
                Ok(Some(layer)) => {
                    once!(info, "Ray Reconstruction: guides of glass");
                    glass_layer = Some(layer);
                }
                Ok(None) => {}
                Err(why) => once!(warn, "Ray Reconstruction: {why}"),
            }
        }
        if leave_writable {
            crate::cardzones::own(host, "layer: RR finish");
            convert::finish_writable(host, &made);
        }
        let [diffuse_albedo, specular_albedo, normals, hit_tex] = made;
        let mut guides = Guides {
            diffuse_albedo,
            specular_albedo,
            normals,
            roughness: None,
            specular_hit_distance: hit_distance.is_some().then_some(hit_tex),
            specular_motion,
            glass_layer,
            hit_owners,
            view,
            packed: true,
            _held: held,
        };
        if exact_jitter {
            attach_specular_motion(host, info, &mut guides);
        }
        return Some(guides);
    }

    // Direct (unconverted) G-buffer path.
    let take_slot = |slot: usize, name: &str, check: Check, held: &mut Vec<crate::resource::Held>| -> Result<ID3D12Resource, String> {
        let (texture, _) = prepared(host, &bound, slot, name, held, info.render)?;
        // SAFETY: live texture.
        let desc = unsafe { texture.GetDesc() };
        if let Some(why) = refuse(check, desc.Format.0 as u32) {
            return Err(format!("{name} (slot {slot}): {why}"));
        }
        Ok(texture)
    };
    let diffuse_albedo = match take_slot(map.albedo, "diffuse albedo", Check::Albedo, &mut held) {
        Ok(t) => t,
        Err(why) => return fallback(&why),
    };
    let specular_albedo = match take_slot(map.specular, "specular albedo", Check::Albedo, &mut held) {
        Ok(t) => t,
        Err(why) => return fallback(&why),
    };
    let normals = match take_slot(map.normals, "normals", Check::Normals, &mut held) {
        Ok(t) => t,
        Err(why) => return fallback(&why),
    };
    let roughness = match map.roughness {
        Roughness::Packed => None,
        Roughness::Slot(slot) | Roughness::Gloss(slot) => {
            match take_slot(slot, "roughness", Check::Roughness, &mut held) {
                Ok(t) => Some(t),
                Err(why) => return fallback(&why),
            }
        }
    };
    let specular_motion = match map.specular_motion {
        Some(slot) => match take_slot(slot, "specular motion vectors", Check::Motion, &mut held) {
            Ok(t) => Some(t),
            Err(why) => return fallback(&why),
        },
        None => None,
    };
    Some(Guides {
        diffuse_albedo,
        specular_albedo,
        normals,
        roughness,
        specular_hit_distance: None,
        specular_motion,
        glass_layer: None,
        hit_owners: None,
        view,
        packed: map.roughness == Roughness::Packed,
        _held: held,
    })
}

/// Last camera view observed by RR, paired with its dispatch sequence number.
static LAST_VIEW: Mutex<Option<(u64, View)>> = Mutex::new(None);

/// Converts NGX pixel-space motion scale (`MV.Scale.X/Y`) into the UV-space scale expected by
/// `specular_motion.rs` (`motion_out * MV.Scale == prev_px - curr_px`).
fn specular_mvec_scale(pixel_scale: [f32; 2], render: [u32; 2]) -> [f32; 2] {
    [0, 1].map(|i| {
        let scale = if pixel_scale[i] == 0.0 { 1.0 } else { pixel_scale[i] };
        scale / render[i].max(1) as f32
    })
}

/// Builds specular motion vectors from the converted hit distance and reflected-object
/// transforms, replacing `specular_hit_distance` when successful.
fn attach_specular_motion(host: &crate::host::HostList, info: &DispatchInfo<'_>, guides: &mut Guides) {
    // A missed guide, skipped dispatch or SR fallback breaks reprojection.
    let seq = info.dispatch_number;
    let previous = {
        let mut last = LAST_VIEW.lock().unwrap_or_else(|e| e.into_inner());
        let prev = last.filter(|(prev_seq, _)| prev_seq.wrapping_add(1) == seq).map(|(_, v)| v);
        *last = Some((seq, guides.view));
        prev
    };
    if guides.specular_motion.is_some() {
        return;
    }
    let Some(hit_tex) = guides.specular_hit_distance.as_ref() else {
        return;
    };
    let prior = previous.filter(|_| !info.reset && !switching(true));
    let mvec_scale = specular_mvec_scale(info.mvec_scale, info.render);
    crate::cardzones::own(host, "layer: RR object motion");
    let recorded = object_motion::prepare(host, info.render, &guides.view, prior.as_ref(), guides.hit_owners)
        .ok_or_else(|| String::from("no buffers for the reflected objects' transforms"))
        .and_then(|object| {
            crate::cardzones::own(host, "layer: RR specular motion");
            specular_motion::record(
                host,
                info.render,
                guides.glass_layer.as_ref(),
                info.primary_depth,
                info.primary_motion,
                hit_tex,
                &guides.normals,
                &guides.view,
                prior.as_ref().unwrap_or(&guides.view),
                mvec_scale,
                &object,
            )
        });
    match recorded {
        Ok(motion) => {
            guides.specular_motion = Some(motion);
            guides.specular_hit_distance = None;
            once!(info, "Ray Reconstruction: tagged specular motion vectors");
        }
        Err(why) => once!(warn, "Ray Reconstruction: specular motion unavailable, hit distance tagged: {why}"),
    }
}

fn warn_undenoised_fallback() {
    once!(
        warn,
        "Ray Reconstruction: DLSS Super Resolution is running on an undenoised picture because the title's reflection and shadow denoisers were disabled at startup"
    );
}

fn fallback(why: &str) -> Option<Guides> {
    FELL_BACK.fetch_add(1, Relaxed);
    // A successful RR frame ends the previous fallback episode, even if the next reason is identical.
    static LAST: Mutex<(u64, String)> = Mutex::new((0, String::new()));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let used = USED.load(Relaxed);
    if last.0 != used || last.1 != why {
        tracing::warn!(
            used,
            fell_back = FELL_BACK.load(Relaxed),
            "Ray Reconstruction: {why}; DLSS Super Resolution upscales this frame"
        );
        last.0 = used;
        why.clone_into(&mut last.1);
    }
    warn_undenoised_fallback();
    None
}

/// An NGX call failed for Ray Reconstruction: fall back to DLSS SR for this frame, and after
/// [`GIVE_UP_AFTER`] consecutive failures give up Ray Reconstruction for the run.
pub(super) fn failed(why: &str) {
    let _ = fallback(&format!("NGX refused it: {why}"));
    if FAILED_IN_A_ROW.fetch_add(1, Relaxed) + 1 >= GIVE_UP_AFTER && !GIVEN_UP.swap(true, Relaxed) {
        tracing::warn!(
            "Ray Reconstruction: {GIVE_UP_AFTER} evaluations in a row refused; off for this run, DLSS SR upscales"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a D3D12 adapter and isolated pipeline caches"]
    fn reflection_pipelines_can_warm_before_the_first_frame() {
        let device = &crate::host::host().unwrap().device;
        for _ in 0..2 {
            assert!(energy::warm());
            assert!(object_motion::warm());
            assert!(convert::warm(device));
            assert!(water::warm(device));
            assert!(glass::warm(device));
            assert!(specular_motion::warm(device));
        }
    }

    #[test]
    fn reflection_cells_cover_the_last_pixel_even_at_odd_sizes() {
        let grid = |w, h| reflection_grid([101, 63], &D3D12_RESOURCE_DESC { Width: w, Height: h, ..Default::default() }, "test");
        assert_eq!(grid(101, 63).unwrap(), [101, 63]);
        assert_eq!(grid(51, 32).unwrap(), [51, 32]);
        assert!(grid(50, 31).is_err());
        assert!(grid(51, 63).is_err());
        assert!(grid(102, 64).is_err());
    }

    #[test]
    fn built_in_gbuffer_map_parses() {
        let map = Map::parse(BUILT_IN).unwrap();
        assert_eq!(map.pass, vec![29, 28, 28, 28, 28, 28]);
        assert_eq!(map.albedo, 0);
        assert_eq!(map.specular, 2);
        assert_eq!(map.specular_kind, Specular::F0Squared);
        assert_eq!(map.normals, 1);
        assert_eq!(map.normals_kind, Normals::Oct24);
        assert_eq!(map.roughness, Roughness::Gloss(1));
        assert!(map.converts());
    }

    #[test]
    fn clip_to_previous_reprojects_a_world_point() {
        let projection = [
            [2.0, 0.0, 0.0, 0.0],
            [0.0, 3.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, -1.0],
            [0.0, 0.0, 0.5, 0.0],
        ];
        let current = View {
            world_to_view: IDENTITY,
            view_to_world: IDENTITY,
            position: [-10.0, 0.0, 0.0],
            scale: [2.0, 3.0],
            jitter: [0.0; 2],
            projection,
            inverse_projection: invert(&projection).unwrap(),
        };
        let rotation = [
            [0.0, 0.0, -1.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let previous = View {
            world_to_view: rotation,
            view_to_world: invert(&rotation).unwrap(),
            position: [-12.0, 0.0, 0.0],
            ..current
        };
        let transform = |p: [f32; 4], matrix: [[f32; 4]; 4]| -> [f32; 4] {
            std::array::from_fn(|i| (0..4).map(|k| p[k] * matrix[k][i]).sum())
        };
        // Clip coordinates of world point (13, 1, -4) in current and previous views.
        let a = [6.0, 3.0, 0.5, 4.0];
        let b = [-8.0, 3.0, 0.5, 1.0];
        let mapped = transform(a, current.clip_to_previous(&previous));
        for (actual, expected) in mapped.into_iter().zip(b) {
            assert!((actual - expected).abs() < 1e-4, "{mapped:?} vs {b:?}");
        }
    }

    #[test]
    fn recorded_view_accepts_multi_thread_recording_window() {
        let view = View {
            world_to_view: IDENTITY,
            view_to_world: IDENTITY,
            position: [0.0; 3],
            scale: [1.0, 1.0],
            jitter: [-0.0005, 0.0005],
            projection: IDENTITY,
            inverse_projection: IDENTITY,
        };
        let render = [1920, 1088];
        let jitter = [0.48, 0.272];
        let sample = |frame| RecordedView {
            frame,
            viewport: [1920.0, 1088.0],
            depth: 42,
            view,
            prepass: false,
            consumed: false,
        };
        assert!(sample(100).fits(render, jitter, 104, 42));
        assert!(sample(108).fits(render, jitter, 104, 42));
        assert!(!sample(91).fits(render, jitter, 104, 42));
        assert!(!sample(100).fits(render, [0.0, 0.0], 104, 42));
        assert!(sample(100).fits_surface(render, 104, 42));
        assert!(!sample(100).fits_surface(render, 104, 99));
        assert!(!sample(100).fits_surface([1280, 720], 104, 42));
        let views = VecDeque::from([sample(104)]);
        let reversed = jitter.map(|v| -v);
        assert_eq!(guide_jitter(&views, render, reversed, 104, 42), jitter);
        assert_eq!(guide_jitter(&views, render, jitter, 104, 42), jitter);
        assert_eq!(guide_jitter(&views, render, reversed, 105, 42), reversed);
        assert_eq!(guide_jitter(&views, render, reversed, 104, 43), reversed);
        for first in [true, false] {
            let mut views = VecDeque::new();
            RecordedView::push(&mut views, RecordedView { prepass: first, ..sample(104) });
            RecordedView::push(&mut views, RecordedView { prepass: !first, ..sample(104) });
            assert_eq!(views.len(), 1);
            assert!(!views[0].prepass);
        }
        let current = RecordedView { prepass: true, ..sample(104) };
        assert!(current.rank(104) < sample(103).rank(104));
        assert!(sample(104).rank(104) < current.rank(104));
        assert!(sample(103).rank(104) < sample(105).rank(104));
    }

    #[test]
    fn reflection_keep_mask_matches_quality_tier() {
        set_reflection_quality(0);
        assert_eq!(reflection_keep_mask(), 0x555);
        assert_eq!(reflection_opaque_inv_rate(), 1.0);
        set_reflection_quality(1);
        assert_eq!(reflection_keep_mask(), 0x616);
        assert_eq!(reflection_opaque_inv_rate(), 1.0);
        set_reflection_quality(2);
        assert_eq!(reflection_keep_mask(), 0x777);
        assert_eq!(reflection_opaque_inv_rate(), 1.0);
        set_reflection_quality(3);
        assert_eq!(reflection_keep_mask(), 0x444);
        assert_eq!(reflection_opaque_inv_rate(), 1.0);
        set_reflection_quality(99);
        assert_eq!(reflection_keep_mask(), 0x444);
        assert_eq!(reflection_opaque_inv_rate(), 1.0);
        set_reflection_quality(1);
    }

    #[test]
    fn specular_motion_scale_converts_pixel_scale_to_uv() {
        let uv_tex = specular_mvec_scale([-1920.0, -1088.0], [1920, 1088]);
        assert!((uv_tex[0] + 1.0).abs() < 1e-6);
        assert!((uv_tex[1] + 1.0).abs() < 1e-6);
        let px_tex = specular_mvec_scale([1.0, 1.0], [1920, 1088]);
        assert!((px_tex[0] - 1.0 / 1920.0).abs() < 1e-9);
        assert!((px_tex[1] - 1.0 / 1088.0).abs() < 1e-9);
        let zero_fallback = specular_mvec_scale([0.0, 0.0], [1920, 1088]);
        assert!((zero_fallback[0] - 1.0 / 1920.0).abs() < 1e-9);
        assert!((zero_fallback[1] - 1.0 / 1088.0).abs() < 1e-9);
    }

    #[test]
    fn superblock_s4_subsampling_eighth_and_sixteenth_are_exact() {
        let s4 = |cx: u32, cy: u32, cyc: u32, tag: u32, lx: u32, ly: u32| -> u32 {
            let mut n = ((cx << 16) | cy) ^ 0x9e37_79b9;
            n ^= cyc.wrapping_add(n << 6).wrapping_add(n >> 2);
            n ^= tag.wrapping_add(n << 6).wrapping_add(n >> 2);
            n ^= n >> 16;
            n = n.wrapping_mul(0x21f0_aaad);
            n ^= n >> 15;
            n = n.wrapping_mul(0xf35a_2d97);
            n ^= n >> 15;
            let pairing = ((n & 0xffff) * 3) >> 16;
            let hi_raw = match pairing {
                0 => ly,
                1 => lx,
                _ => lx ^ ly,
            };
            let lo_raw = if pairing == 0 { lx } else { ly };
            let hi = hi_raw ^ ((n >> 16) & 1);
            let flip_lo = if hi == 0 { (n >> 17) & 1 } else { (n >> 18) & 1 };
            (hi << 1) | (lo_raw ^ flip_lo)
        };
        let trace_sub = |x: u32, y: u32, frame: u32, code: u32| -> bool {
            let bx = x >> 1;
            let by = y >> 1;
            let cyc = if code == 6 { frame >> 4 } else { frame >> 3 };
            let q = s4(bx, by, cyc, 0x424c_4b53, x & 1, y & 1);
            let sq = s4(bx >> 1, by >> 1, cyc, 0x5355_5052, bx & 1, by & 1);
            if code == 5 {
                ((sq.wrapping_sub((frame & 1) << 1)) & 3) < 2 && ((q.wrapping_sub(frame >> 1)) & 3) == 0
            } else {
                ((sq.wrapping_sub(frame)) & 3) == 0 && ((q.wrapping_sub(frame >> 2)) & 3) == 0
            }
        };
        for &(code, period, per_frame) in &[(5u32, 8u32, 2u32), (6u32, 16u32, 1u32)] {
            for sby in 0..8u32 {
                for sbx in 0..8u32 {
                    for f in 0..period {
                        let mut c = 0;
                        for dy in 0..4 {
                            for dx in 0..4 {
                                if trace_sub(sbx * 4 + dx, sby * 4 + dy, f, code) {
                                    c += 1;
                                }
                            }
                        }
                        assert_eq!(c, per_frame, "code={code} block=({sbx},{sby}) f={f}");
                    }
                    for dy in 0..4 {
                        for dx in 0..4 {
                            let mut hits = 0;
                            for f in 0..period {
                                if trace_sub(sbx * 4 + dx, sby * 4 + dy, f, code) {
                                    hits += 1;
                                }
                            }
                            assert_eq!(hits, 1, "code={code} px=({},{})", sbx * 4 + dx, sby * 4 + dy);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn block_stratified_s4_subsampling_is_exact_and_isotropic() {
        let trace = |x: u32, y: u32, frame: u32, count: u32| -> bool {
            let bx = x >> 1;
            let by = y >> 1;
            let cycle = frame >> 2;
            let mut n = ((bx << 16) | by) ^ 0x9e37_79b9;
            n ^= cycle.wrapping_add(n << 6).wrapping_add(n >> 2);
            n ^= 0x424c_4b53u32.wrapping_add(n << 6).wrapping_add(n >> 2);
            n ^= n >> 16;
            n = n.wrapping_mul(0x21f0_aaad);
            n ^= n >> 15;
            n = n.wrapping_mul(0xf35a_2d97);
            n ^= n >> 15;
            let pairing = ((n & 0xffff) * 3) >> 16;
            let lx = x & 1;
            let ly = y & 1;
            let hi_raw = match pairing {
                0 => ly,
                1 => lx,
                _ => lx ^ ly,
            };
            let lo_raw = if pairing == 0 { lx } else { ly };
            let hi = hi_raw ^ ((n >> 16) & 1);
            let flip_lo = if hi == 0 { (n >> 17) & 1 } else { (n >> 18) & 1 };
            let lo = lo_raw ^ flip_lo;
            let quarter = (hi << 1) | lo;
            let slot = quarter.wrapping_sub(frame.wrapping_mul(count)) & 3;
            slot < count
        };

        for count in 1..=4 {
            // Every 2x2 block traces exactly `count` of 4 pixels on every frame.
            for frame in 0..12 {
                for by in 0..8 {
                    for bx in 0..8 {
                        let mut n = 0;
                        for dy in 0..2 {
                            for dx in 0..2 {
                                if trace(bx * 2 + dx, by * 2 + dy, frame, count) {
                                    n += 1;
                                }
                            }
                        }
                        assert_eq!(n, count, "block ({bx},{by}) frame {frame} count {count}");
                    }
                }
            }
            // Every pixel is traced exactly `count` times per 4-frame cycle.
            for cycle in 0..3 {
                for y in 0..8 {
                    for x in 0..8 {
                        let mut n = 0;
                        for f in 0..4 {
                            if trace(x, y, cycle * 4 + f, count) {
                                n += 1;
                            }
                        }
                        assert_eq!(n, count, "pixel ({x},{y}) cycle {cycle} count {count}");
                        if count == 2 {
                            assert_ne!(
                                trace(x, y, cycle * 4, 2),
                                trace(x, y, cycle * 4 + 1, 2),
                                "50% must alternate within cycle"
                            );
                        }
                    }
                }
            }
        }
        // At 50% (count = 2), diagonal neighbors must not be biased toward checkerboard (< 50%).
        let mut same_d1 = 0u32;
        let mut tot = 0u32;
        for y in 0..64 {
            for x in 0..64 {
                tot += 1;
                if trace(x, y, 0, 2) == trace(x + 1, y + 1, 0, 2) {
                    same_d1 += 1;
                }
            }
        }
        assert!(same_d1 * 100 < tot * 50, "diagonal correlation too high: {same_d1}/{tot}");
    }
}
