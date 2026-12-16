//! Guides of the water surface. The title draws its water after the G-buffer pass, so the
//! G-buffer under the sea describes the bed: on the water-deck save of the Chapter 1 set, RR
//! received roughness 0.99, diffuse albedo 0.24 and no hit distance at the water, while depth
//! and motion are those of the waves. The water ray pre-pass (`049459e0c78e0d50`) and its
//! screen-space variant (`11276d0c8bbe180a`) read the water surface itself: an RGBA8 target
//! at table dword 72 (an octahedral normal in 12:12 bits of red, green and blue; roughness
//! `(alpha & 63) / 63` plus the frame constant 0x264, as the prepass reads it at 0x052c), the
//! water depth at dword 24, and they write the reflection ray's distance at dword 120 (x; -1 for
//! a ray that left the scene). Where the water is not behind the upscale's depth, the pass below
//! takes normal and roughness from the water, specular albedo from F0 0.02 (`EnvBRDFApprox2` of
//! [`super::convert`]) and the ray's distance; the specular motion vectors are made from it.
//! On a walk along that deck the water's output error is 0.0263 moving and 0.0143 at rest, against
//! 0.0345 and 0.0239 with the G-buffer's guides. `LARP_RR_WATER_GUIDES=0`: the G-buffer's guides.

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::View;

/// The latest water prepass dispatch: the frame it was recorded for, the water target, depth and
/// ray distance (title resources), and the frame constant 0x264 (GPU buffer or CPU fallback).
#[derive(Clone)]
struct Noted {
    frame: u64,
    target: usize,
    depth: usize,
    hit: usize,
    rough_bias: f32,
    frame_gpu: Option<super::BufferSlice>,
}

static LATEST: Mutex<Option<Noted>> = Mutex::new(None);
static LATEST_OWNER: Mutex<Option<(u64, usize)>> = Mutex::new(None);

pub(crate) fn requested() -> bool {
    super::asked()
}

/// At a water prepass dispatch: its water target, depth and ray distance, and the frame constant
/// 0x264 it adds to the roughness.
pub(crate) fn note(target: usize, depth: usize, hit: usize, rough_bias: f32, frame_gpu: Option<super::BufferSlice>) {
    let frame = crate::queue::presented() + 1;
    *LATEST.lock().unwrap_or_else(|e| e.into_inner()) = Some(Noted { frame, target, depth, hit, rough_bias, frame_gpu });
}

/// At the water reflection resolve (`441c0b3940ddfa2d`): the ray word texture (`R32_UINT`).
pub(crate) fn note_owner(owner: usize) {
    let frame = crate::queue::presented() + 1;
    *LATEST_OWNER.lock().unwrap_or_else(|e| e.into_inner()) = Some((frame, owner));
}

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=16, b0), DescriptorTable(SRV(t0, numDescriptors=6), UAV(u0, numDescriptors=3))"
cbuffer Constants : register(b0) {
    uint width;
    uint height;
    uint camera;
    float rough_bias;
    float3 right;
    float scale_x;
    float3 up;
    float scale_y;
    float3 back;
    uint flags;
};
Texture2D<float4> water_in : register(t0);
Texture2D<float> water_depth_in : register(t1);
Texture2D<float> depth_in : register(t2);
Texture2D<float2> water_hit_in : register(t3);
ByteAddressBuffer frame_buf : register(t4);
Texture2D<uint> water_owner_in : register(t5);
RWTexture2D<float4> specular_out : register(u0);
RWTexture2D<float4> normals_out : register(u1);
RWTexture2D<float> hit_out : register(u2);

float3 EnvBRDFApprox2(float3 SpecularColor, float alpha, float NoV) {
    NoV = abs(NoV);
    float4 X;
    X.x = 1.f;
    X.y = NoV;
    X.z = NoV * NoV;
    X.w = NoV * X.z;
    float4 Y;
    Y.x = 1.f;
    Y.y = alpha;
    Y.z = alpha * alpha;
    Y.w = alpha * Y.z;
    float2x2 M1 = float2x2(0.99044f, -1.28514f, 1.29678f, -0.755907f);
    float3x3 M2 = float3x3(1.f, 2.92338f, 59.4188f, 20.3225f, -27.0302f, 222.592f, 121.563f, 626.13f, 316.627f);
    float2x2 M3 = float2x2(0.0365463f, 3.32707f, 9.0632f, -9.04756f);
    float3x3 M4 = float3x3(1.f, 3.59685f, -1.36772f, 9.04401f, -16.3174f, 9.22949f, 5.56589f, 19.7886f, -20.2123f);
    float bias = dot(mul(M1, X.xy), Y.xy) * rcp(dot(mul(M2, X.xyw), Y.xyw));
    float scale = dot(mul(M3, X.xy), Y.xy) * rcp(dot(mul(M4, X.xzw), Y.xyw));
    bias *= saturate(SpecularColor.g * 50);
    return mad(SpecularColor, max(0, scale), max(0, bias));
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) {
        return;
    }
    float4 water = water_in[id.xy];
    float water_depth = water_depth_in[id.xy];
    // Inverted depth: the water is in front of or at the upscale's surface.
    uint mask = (uint)round(saturate(water.a) * 255.0) & 63;
    if (!any(water.rgb) || mask == 0 || !(water_depth > 0.0) || water_depth < depth_in[id.xy] * 0.999) {
        return;
    }
    uint3 b = (uint3)round(saturate(water.rgb) * 255.0);
    uint p = b.x | (b.y << 8) | (b.z << 16);
    float2 e = float2((float)((p >> 12) & 0xfff), (float)(p & 0xfff)) / 2047.5 - 1.0;
    float3 n = float3(e, 1.0 - abs(e.x) - abs(e.y));
    float t = saturate(-n.z);
    n.x -= n.x >= 0.0 ? t : -t;
    n.y -= n.y >= 0.0 ? t : -t;
    n = normalize(n);
    float bias = (flags & 1u) != 0u ? asfloat(frame_buf.Load(0x264u)) : rough_bias;
    if (!isfinite(bias)) {
        bias = 0.0;
    }
    float roughness = saturate(mask / 63.0 + bias);
    float n_dot_v = 0.5;
    if (camera != 0) {
        float2 ndc = float2(((float)id.x + 0.5) / width * 2.0 - 1.0, 1.0 - ((float)id.y + 0.5) / height * 2.0);
        float3 ray = normalize(ndc.x / scale_x * right + ndc.y / scale_y * up - back);
        n_dot_v = saturate(dot(n, -ray));
    }
    uint hw, hh;
    water_hit_in.GetDimensions(hw, hh);
    int2 grid = int2(hw, hh);
    bool full = hw == width && hh == height;
    int2 step = full ? int2(1, 1) : int2(2, 2);
    int2 center = full ? int2(id.xy) : int2(id.xy >> 1);
    float distance = water_hit_in[center].x;
    bool has_owner = (flags & 2u) != 0u;
    // Half-grid rays use bit 29 for skipped cells but do not require the full-grid trace bit.
    uint mask_bits = full ? 0xa0000000u : 0x20000000u;
    uint traced_bits = full ? 0x80000000u : 0u;
    bool center_traced = has_owner ? (water_owner_in[center] & mask_bits) == traced_bits : true;
#ifdef WATER_REPAIR
    bool missing = !center_traced || !isfinite(distance) || distance == 0.0;
    bool defer = missing && (flags & 4u) != 0u;
    if (missing && !defer) {
#else
    if (!center_traced || !isfinite(distance) || distance == 0.0) {
#endif
        distance = 0.0;
        const int2 offsets[24] = {
            int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1),
            int2(-1, -1), int2(1, -1), int2(-1, 1), int2(1, 1),
            int2(-2, 0), int2(2, 0), int2(0, -2), int2(0, 2),
            int2(-2, -1), int2(-2, 1), int2(2, -1), int2(2, 1),
            int2(-1, -2), int2(1, -2), int2(-1, 2), int2(1, 2),
            int2(-2, -2), int2(2, -2), int2(-2, 2), int2(2, 2)
        };
        // Offsets are nearest first. Equal distances keep the first valid hit.
        [loop]
        for (uint i = 0u; i < 24u; ++i) {
            int2 sp = center + offsets[i];
            if (any(sp < 0) || any(sp >= grid)) {
                continue;
            }
            if (has_owner) {
                uint ow = water_owner_in[sp];
                if ((ow & mask_bits) != traced_bits) {
                    continue;
                }
            }
            float d = water_hit_in[sp].x;
            if (d == 0.0 || !isfinite(d)) {
                continue;
            }
            int2 wp = int2(id.xy) + offsets[i] * step;
            if (any(wp < 0) || any(wp >= int2(width, height))) {
                continue;
            }
            float4 nw = water_in[wp];
            uint nmask = (uint)round(saturate(nw.a) * 255.0) & 63;
            if (!any(nw.rgb) || nmask == 0) {
                continue;
            }
            distance = d;
            break;
        }
    }
    specular_out[id.xy] = float4(EnvBRDFApprox2(0.02, roughness * roughness, n_dot_v), 1.0);
    normals_out[id.xy] = float4(n, roughness);
#ifdef WATER_REPAIR
    // Converted hit distances are nonnegative. Only these cells need a neighbourhood search.
    hit_out[id.xy] = defer ? -1.0 : distance < 0.0 ? 65504.0 : (distance > 0.0 ? distance : 0.0);
#else
    hit_out[id.xy] = distance < 0.0 ? 65504.0 : (distance > 0.0 ? distance : 0.0);
#endif
}
"#;

struct Made {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    repair: Option<(ID3D12PipelineState, crate::workgraph::WorkGraph)>,
}

// SAFETY: both objects are immutable once made and only referenced while recording.
unsafe impl Send for Made {}
// SAFETY: as above.
unsafe impl Sync for Made {}

pub(super) fn warm(device: &ID3D12Device) -> bool {
    made(device).is_ok()
}

fn made(device: &ID3D12Device) -> Result<&'static Made, String> {
    static MADE: OnceLock<Result<Made, String>> = OnceLock::new();
    MADE.get_or_init(|| {
        let code = super::compile_cs(SOURCE, "main")
            .map_err(|e| format!("water guides: {e}"))?;
        let bytes = code.as_slice();
        // SAFETY: the blob's own bytes; its root signature is inside it.
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes).map_err(|e| format!("water guides: {e}"))?;
            let pso: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
                ..Default::default()
            }).map_err(|e| format!("water guides: {e}"))?;
            // Keep the ordinary shader unchanged. The optional graph only repairs missing
            // distances; computing the BRDF under DXC changed a few half-float results.
            let repair = if std::env::var_os("LARP_RR_WATER_GRAPH").is_some_and(|s| s == "1") {
                repair_pipeline(device, &root)
            } else {
                None
            };
            Ok(Made { root, pso, repair })
        }
    }).as_ref().map_err(Clone::clone)
}

fn repair_pipeline(device: &ID3D12Device, root: &ID3D12RootSignature)
    -> Option<(ID3D12PipelineState, crate::workgraph::WorkGraph)>
{
    let shader = super::compile_cs(&format!("#define WATER_REPAIR 1\n{SOURCE}"), "main").ok()?;
    // SAFETY: the root and shader remain alive until the device has copied the description.
    let pso = unsafe {
        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: shader.as_ptr().cast(), BytecodeLength: shader.len() },
            ..Default::default()
        }).ok()?
    };
    let graph = crate::workgraph::WorkGraph::new(
        device, root, include_bytes!("../../../../../shaders/graphs/rr_water.dxil"), windows::core::w!("Water"),
    )?;
    Some((pso, graph))
}

/// Update the three writable guides in place after a recent water prepass.
/// The caller restores their read states after the last layer.
pub(super) fn apply(
    host: &crate::host::HostList,
    render: [u32; 2],
    outputs: &[ID3D12Resource; 4],
    view: Option<View>,
    primary_depth: &ID3D12Resource,
    held: &mut Vec<crate::resource::Held>,
    fresh: u64,
) -> Result<bool, String> {
    let now = crate::queue::presented() + 1;
    let Some(noted) = LATEST.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return Ok(false) };
    if !(now.saturating_sub(fresh)..=now.saturating_add(2)).contains(&noted.frame) {
        return Ok(false);
    }
    let name = "water guides";
    let (target, _) = super::prepared_texture(host, noted.target, name, held, render)?;
    let (depth, _) = super::prepared_texture(host, noted.depth, name, held, render)?;
    let (hit, _) = super::prepared_texture(host, noted.hit, name, held, render.map(|n| n.div_ceil(2)))?;
    // SAFETY: live textures.
    let (of_target, of_depth, of_hit) = unsafe { (target.GetDesc(), depth.GetDesc(), hit.GetDesc()) };
    let formats = [of_target.Format, of_depth.Format, of_hit.Format];
    let [DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_TYPELESS, DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R16G16_FLOAT] = formats else {
        return Err(format!("{name}: unexpected formats {:?}", formats.map(|f| f.0)));
    };
    let grid = super::reflection_grid(render, &of_hit, name)?;
    let owner = LATEST_OWNER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .filter(|(frame, _)| *frame == noted.frame)
        .and_then(|(_, o)| super::prepared_texture(host, o, name, held, grid).ok())
        .map(|(t, _)| t)
        .filter(|t| {
            // SAFETY: live texture.
            let d = unsafe { t.GetDesc() };
            d.Format == DXGI_FORMAT_R32_UINT && d.Width == of_hit.Width && d.Height == of_hit.Height
        });
    let device = &crate::host::host().ok_or("no host device")?.device;
    let made = made(device)?;
    let mut words = [0u32; 16];
    words[..2].copy_from_slice(&render);
    words[3] = noted.rough_bias.to_bits();
    if let Some(v) = view.filter(|v| v.scale[0] > 0.0 && v.scale[1] > 0.0) {
        words[2] = 1;
        for (row, axis) in v.view_to_world.iter().take(3).enumerate() {
            words[4 + row * 4..7 + row * 4].copy_from_slice(&[axis[0], axis[1], axis[2]].map(f32::to_bits));
        }
        (words[7], words[11]) = (v.scale[0].to_bits(), v.scale[1].to_bits());
    }
    words[15] = u32::from(noted.frame_gpu.is_some()) | (u32::from(owner.is_some()) << 1);
    let srv = |format: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
    };
    let slice = super::alloc_descriptors(device, 9).map_err(|e| format!("{name}: {e}"))?;
    // SAFETY: a disjoint slice in our shared ring with views of live textures; the list is open and
    // keeps the textures. Inputs are readable and the three guides are still in UAV state.
    unsafe {
        device.CreateShaderResourceView(&target, Some(&srv(DXGI_FORMAT_R8G8B8A8_UNORM)), slice.at(0));
        device.CreateShaderResourceView(&depth, Some(&srv(DXGI_FORMAT_R32_FLOAT)), slice.at(1));
        device.CreateShaderResourceView(primary_depth, Some(&srv(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS)), slice.at(2));
        device.CreateShaderResourceView(&hit, Some(&srv(DXGI_FORMAT_R16G16_FLOAT)), slice.at(3));
        super::write_raw_buffer_srv(device, noted.frame_gpu.as_ref(), slice.at(4));
        device.CreateShaderResourceView(owner.as_ref(), Some(&srv(DXGI_FORMAT_R32_UINT)), slice.at(5));
        let targets = [&outputs[1], &outputs[2], &outputs[3]];
        for (i, (texture, format)) in targets.iter().zip([DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R32_FLOAT]).enumerate() {
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
            };
            device.CreateUnorderedAccessView(*texture, None, Some(&desc), slice.at(6 + i));
        }
        crate::cardzones::own(host, "layer: RR water guides");
        let list = &host.list;
        // Conversion leaves the three shared guides writable. Order only
        // their writes before the water pass.
        list.ResourceBarrier(&targets.map(super::uav_barrier));
        list.SetDescriptorHeaps(&[Some(slice.heap.clone())]);
        list.SetComputeRootSignature(&made.root);
        list.SetComputeRootDescriptorTable(1, slice.gpu_handle());
        let draw = |pso: &ID3D12PipelineState, constants: &[u32; 16]| {
            list.SetPipelineState(pso);
            list.SetComputeRoot32BitConstants(0, 16, constants.as_ptr().cast(), 0);
            list.Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);
        };
        let mut repaired = false;
        if let Some((prepare, graph)) = &made.repair && render.iter().all(|d| (1..=4096).contains(d)) {
            let mut deferred = words;
            deferred[15] |= 4;
            draw(prepare, &deferred);
            list.ResourceBarrier(&[super::uav_barrier(targets[2])]);
            repaired = graph.dispatch(host, [render[0].div_ceil(32), render[1].div_ceil(32), 1]);
            if !repaired {
                // Re-run the original pass to replace every deferred hit on unsupported lists.
                list.ResourceBarrier(&targets.map(super::uav_barrier));
            }
        }
        if !repaired {
            draw(&made.pso, &words);
        }
        for texture in [&target, &depth, &hit] {
            host.keep(texture);
        }
        if let Some(o) = &owner {
            host.keep(o);
        }
        if let Some(slice) = &noted.frame_gpu {
            host.keep(&slice.buffer);
        }
    }
    Ok(true)
}

#[cfg(all(test, windows))]
mod tests {
    use super::SOURCE;

    #[test]
    fn compiles_water_guides_shader() {
        let bytecode = super::super::compile_cs(SOURCE, "main")
            .expect("water guides HLSL must compile");
        assert!(!bytecode.is_empty());
        let deferred = super::super::compile_cs(&format!("#define WATER_REPAIR 1\n{SOURCE}"), "main")
            .expect("deferred water repair must compile");
        assert_ne!(bytecode, deferred);
    }
}
