//! Guides of glass. The title draws its glass after the G-buffer pass, so at a window RR receives
//! the room behind the pane: on the porch of the bench save's back house, at the panes that
//! reflect a tree, normal (0.01, -1.00, 0.00) against the wall's (1, 0, 0), roughness 0.58,
//! specular albedo 0.14 and no hit distance at 0.98 of the pixels, with specular motion equal to
//! the scene motion.
//! The alpha reflection temporal resolve (`1069ceb574bc92ca`) reads the glass layer that the
//! alpha ray pre-pass (`d2b169b82f67ec5b`) traces from: scene table dword 936, two words a pixel (an octahedral normal
//! in 12:12 bits of the first word's three low bytes, the perceptual roughness in its top byte's
//! low five bits as `n / 31`, the glass depth as the second word), and the glass ray's distance in
//! its table dword 16 (x; below 0 for a ray that left the scene), at render size with the full
//! reflection grid. Where the glass is in front of the upscale's depth, the pass below takes normal
//! and roughness from the glass, specular albedo from F0 0.04 (`EnvBRDFApprox2` of
//! [`super::convert`]) and the ray's distance, and writes the glass depth into the reflector depth
//! that the specular motion pass starts its virtual point at. At the porch window the reflected
//! leaves are about 2 m behind the pane, nearer than the room behind it. With the raw store of the
//! alpha resolve (`reflection_color.rs` in `larp-shader`), the output error at the pane that
//! reflects the far scene is 0.0008 at rest and 0.0099 in a slow pan, against 0.0016 and 0.0156
//! with the G-buffer's guides; at the pane with the near leaves 0.0017 against 0.0042 at rest, and
//! no gain in the pan (0.037 against 0.032). `LARP_RR_GLASS_GUIDES=0`:
//! the G-buffer's guides.

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::View;

/// The latest alpha resolve dispatch: the frame it was recorded for, the glass layer and the ray
/// distance (title resources).
#[derive(Clone, Copy)]
struct Noted {
    frame: u64,
    layer: usize,
    distance: usize,
    owner: Option<usize>,
}

static LATEST: Mutex<Option<Noted>> = Mutex::new(None);

pub(crate) fn requested() -> bool {
    super::asked()
}

/// At an alpha resolve dispatch: its glass layer, the glass ray's distance, and the ray word.
pub(crate) fn note(layer: usize, distance: usize, owner: Option<usize>) {
    let frame = crate::queue::presented() + 1;
    *LATEST.lock().unwrap_or_else(|e| e.into_inner()) = Some(Noted { frame, layer, distance, owner });
}

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=20, b0), DescriptorTable(SRV(t0, numDescriptors=4), UAV(u0, numDescriptors=4))"
cbuffer Constants : register(b0) {
    uint width;
    uint height;
    uint camera;
    float depth_bias;
    float3 right;
    float scale_x;
    float3 up;
    float scale_y;
    float3 back;
    float depth_scale;
    uint distance_width;
    uint distance_height;
    uint has_owner;
    uint pad;
};
Texture2D<uint2> layer_in : register(t0);
Texture2D<float> depth_in : register(t1);
Texture2D<float2> distance_in : register(t2);
Texture2D<uint> owner_in : register(t3);
RWTexture2D<float4> specular_out : register(u0);
RWTexture2D<float4> normals_out : register(u1);
RWTexture2D<float> hit_out : register(u2);
RWTexture2D<float> reflector_out : register(u3);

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
    uint2 layer = layer_in[id.xy];
    float glass_depth = asfloat(layer.y);
    float depth = depth_in[id.xy];
    // Inverted depth: the glass is in front of or at the upscale's surface.
    if ((layer.x & 0xffffff) == 0 || !(glass_depth > 0.0) || glass_depth < depth * 0.999) {
        reflector_out[id.xy] = depth;
        return;
    }
    uint p = layer.x & 0xffffff;
    float2 e = float2((float)(p & 0xfff), (float)((p >> 12) & 0xfff)) / 2047.5 - 1.0;
    float3 n = float3(e, 1.0 - abs(e.x) - abs(e.y));
    float t = saturate(-n.z);
    n.x -= n.x >= 0.0 ? t : -t;
    n.y -= n.y >= 0.0 ? t : -t;
    n = normalize(n);
    float roughness = (float)((layer.x >> 24) & 31) / 31.0;
    float2 ndc = float2(((float)id.x + 0.5) / width * 2.0 - 1.0, 1.0 - ((float)id.y + 0.5) / height * 2.0);
    float n_dot_v = 0.5;
    if (camera != 0) {
        float3 ray = ndc.x / scale_x * right + ndc.y / scale_y * up - back;
        n_dot_v = saturate(dot(n, -normalize(ray)));
    }
    uint2 grid = uint2(distance_width, distance_height);
    bool full = all(grid == uint2(width, height));
    int2 step = full ? int2(1, 1) : int2(2, 2);
    int2 center = int2(full ? id.xy : id.xy >> 1);
    float distance = distance_in[center].x;
    // Half-grid rays use bit 29 for skipped cells but do not require the full-grid trace bit.
    uint mask_bits = full ? 0xa0000000u : 0x20000000u;
    uint traced_bits = full ? 0x80000000u : 0u;
    bool center_traced = has_owner != 0u ? (owner_in[center] & mask_bits) == traced_bits : true;
    if (!center_traced || !isfinite(distance) || distance == 0.0) {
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
            if (any(sp < 0) || any(sp >= int2(grid))) {
                continue;
            }
            if (has_owner != 0u) {
                uint ow = owner_in[sp];
                if ((ow & mask_bits) != traced_bits) {
                    continue;
                }
            }
            float d = distance_in[sp].x;
            if (d == 0.0 || !isfinite(d)) {
                continue;
            }
            int2 lp = int2(id.xy) + offsets[i] * step;
            if (any(lp < 0) || any(lp >= int2(width, height))) {
                continue;
            }
            uint2 nlayer = layer_in[lp];
            float ngdepth = asfloat(nlayer.y);
            if ((nlayer.x & 0xffffff) == 0 || !(ngdepth > 0.0)) {
                continue;
            }
            uint np = nlayer.x & 0xffffff;
            float2 ne = float2((float)(np & 0xfff), (float)((np >> 12) & 0xfff)) / 2047.5 - 1.0;
            float3 nn = float3(ne, 1.0 - abs(ne.x) - abs(ne.y));
            float nt = saturate(-nn.z);
            nn.x -= nn.x >= 0.0 ? nt : -nt;
            nn.y -= nn.y >= 0.0 ? nt : -nt;
            nn = normalize(nn);
            if (dot(n, nn) > 0.95) {
                distance = d;
                break;
            }
        }
    }
    float hit = distance > 0.0 ? distance : (distance == 0.0 ? 0.0 : 65504.0);
    specular_out[id.xy] = float4(EnvBRDFApprox2(0.04, roughness * roughness, n_dot_v), 1.0);
    normals_out[id.xy] = float4(n, roughness);
    hit_out[id.xy] = hit;
    reflector_out[id.xy] = glass_depth;
}
"#;

struct Made {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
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
            .map_err(|e| format!("glass guides: {e}"))?;
        let bytes = code.as_slice();
        // SAFETY: the blob's own bytes; its root signature is inside it.
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes).map_err(|e| format!("glass guides: {e}"))?;
            let pso: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
                ..Default::default()
            }).map_err(|e| format!("glass guides: {e}"))?;
            Ok(Made { root, pso })
        }
    }).as_ref().map_err(Clone::clone)
}

/// The reflector depth texture of [`apply`], made again when the render size changes.
static REFLECTOR: Mutex<Option<([u32; 2], ID3D12Resource)>> = Mutex::new(None);

/// Update the three writable guides in place after a recent alpha resolve.
/// The caller restores their read states. The returned glass depth is ready to read.
pub(super) fn apply(
    host: &crate::host::HostList,
    render: [u32; 2],
    outputs: &[ID3D12Resource; 4],
    view: Option<View>,
    primary_depth: &ID3D12Resource,
    held: &mut Vec<crate::resource::Held>,
    fresh: u64,
) -> Result<Option<ID3D12Resource>, String> {
    let now = crate::queue::presented() + 1;
    let Some(noted) = *LATEST.lock().unwrap_or_else(|e| e.into_inner()) else { return Ok(None) };
    if !(now.saturating_sub(fresh)..=now.saturating_add(2)).contains(&noted.frame) {
        return Ok(None);
    }
    let name = "glass guides";
    let (layer, _) = super::prepared_texture(host, noted.layer, name, held, render)?;
    let (distance, _) = super::prepared_texture(host, noted.distance, name, held, render.map(|n| n.div_ceil(2)))?;
    // SAFETY: live textures.
    let (of_layer, of_distance) = unsafe { (layer.GetDesc(), distance.GetDesc()) };
    let (DXGI_FORMAT_R32G32_UINT | DXGI_FORMAT_R32G32_TYPELESS, DXGI_FORMAT_R16G16_FLOAT) = (of_layer.Format, of_distance.Format) else {
        return Err(format!("{name}: unexpected formats {:?}", (of_layer.Format.0, of_distance.Format.0)));
    };
    let grid = super::reflection_grid(render, &of_distance, name)?;
    let owner = noted.owner.and_then(|o| super::prepared_texture(host, o, name, held, grid).ok()).map(|(t, _)| t);
    let owner = owner.filter(|t| {
        // SAFETY: live texture.
        let d = unsafe { t.GetDesc() };
        d.Format == DXGI_FORMAT_R32_UINT && d.Width == of_distance.Width && d.Height == of_distance.Height
    });
    let device = &crate::host::host().ok_or("no host device")?.device;
    let made = made(device)?;
    let reflector = {
        let mut target = REFLECTOR.lock().unwrap_or_else(|e| e.into_inner());
        match target.as_ref() {
            Some((size, texture)) if *size == render => texture.clone(),
            _ => {
                let texture = super::convert::texture(device, render, DXGI_FORMAT_R32_FLOAT).map_err(|e| format!("{name}: reflector depth: {e}"))?;
                *target = Some((render, texture.clone()));
                texture
            }
        }
    };
    let mut words = [0u32; 20];
    words[..2].copy_from_slice(&render);
    words[16] = of_distance.Width as u32;
    words[17] = of_distance.Height;
    words[18] = u32::from(owner.is_some());
    if let Some(v) = view.filter(|v| v.scale[0] > 0.0 && v.scale[1] > 0.0 && v.projection[3][2] != 0.0) {
        words[2] = 1;
        words[3] = v.projection[2][2].to_bits();
        for (row, axis) in v.view_to_world.iter().take(3).enumerate() {
            words[4 + row * 4..7 + row * 4].copy_from_slice(&[axis[0], axis[1], axis[2]].map(f32::to_bits));
        }
        (words[7], words[11], words[15]) = (v.scale[0].to_bits(), v.scale[1].to_bits(), v.projection[3][2].to_bits());
    }
    let srv = |format: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
    };
    let slice = super::alloc_descriptors(device, 8).map_err(|e| format!("{name}: {e}"))?;
    // SAFETY: a disjoint slice in our shared ring with views of live textures; the list is open and
    // keeps the textures. Inputs and reflector are readable, the three guides are in UAV state.
    unsafe {
        device.CreateShaderResourceView(&layer, Some(&srv(DXGI_FORMAT_R32G32_UINT)), slice.at(0));
        device.CreateShaderResourceView(primary_depth, Some(&srv(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS)), slice.at(1));
        device.CreateShaderResourceView(&distance, Some(&srv(DXGI_FORMAT_R16G16_FLOAT)), slice.at(2));
        device.CreateShaderResourceView(owner.as_ref(), Some(&srv(DXGI_FORMAT_R32_UINT)), slice.at(3));
        let targets = [&outputs[1], &outputs[2], &outputs[3], &reflector];
        for (i, (texture, format)) in targets.iter().zip([DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_FLOAT]).enumerate() {
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
            };
            device.CreateUnorderedAccessView(*texture, None, Some(&desc), slice.at(4 + i));
        }
        crate::cardzones::own(host, "layer: RR glass guides");
        let list = &host.list;
        let rest = D3D12_RESOURCE_STATES(super::convert::STATE as i32);
        let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        // The shared guides stay writable from conversion through water and
        // glass. Only the separate glass depth texture changes state here.
        list.ResourceBarrier(&[
            super::uav_barrier(targets[0]),
            super::uav_barrier(targets[1]),
            super::uav_barrier(targets[2]),
            crate::host::transition(&reflector, rest, write),
        ]);
        list.SetDescriptorHeaps(&[Some(slice.heap.clone())]);
        list.SetComputeRootSignature(&made.root);
        list.SetPipelineState(&made.pso);
        list.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        list.SetComputeRootDescriptorTable(1, slice.gpu_handle());
        list.Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);
        list.ResourceBarrier(&[crate::host::transition(&reflector, write, rest)]);
        for texture in [&layer, &distance, &reflector] {
            host.keep(texture);
        }
        if let Some(o) = &owner {
            host.keep(o);
        }
    }
    Ok(Some(reflector))
}

#[cfg(all(test, windows))]
mod tests {
    use super::SOURCE;

    #[test]
    fn compiles_glass_guides_shader() {
        let bytecode = super::super::compile_cs(SOURCE, "main")
            .expect("glass guides HLSL must compile");
        assert!(!bytecode.is_empty());
    }
}
