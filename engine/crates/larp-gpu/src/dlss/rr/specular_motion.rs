//! Specular motion vectors for Ray Reconstruction: the reprojection of the virtual reflection
//! point, including rigid motion of reflected instances.

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{View, convert};
use crate::host::HostList;

const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R32G32_FLOAT;
const NORMAL_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=44, b0), DescriptorTable(SRV(t0, numDescriptors=5), UAV(u0)), UAV(u1), UAV(u2)"
cbuffer Constants : register(b0) {
    uint2 size;
    float2 motion_scale;
    float2 jitter;
    float depth_bias;
    float depth_scale;
    float2 projection_scale;
    float2 rough_range;
    row_major float4x4 clip_to_previous;
    row_major float3x4 world_to_view;
    float3 eye_step;
    // The texels of the hit words; 0: none, no reflected object's motion is read.
    uint hit_texels;
};
Texture2D<float> scene_depth_in : register(t0);
Texture2D<float2> motion_in : register(t1);
Texture2D<float> hit_distance_in : register(t2);
Texture2D<float4> normal_in : register(t3);
RWTexture2D<float2> motion_out : register(u0);
static const float2 ndc_to_uv = float2(0.5, -0.5);

// `moved`: where the virtual point was at the upscaling before, from where it is, in view axes.
float2 virtual_motion(uint2 texel, float hardware_depth, float distance, float2 primary, float3 moved) {
    float2 ndc = ((float2(texel) + 0.5) / size - 0.5) / ndc_to_uv + jitter;
    // The inverse projection maps this clip point to a direction with world w = 0.
    float4 clip = float4(ndc, -depth_bias, 1.0);
    if (distance != 65504.0 && distance != asfloat(0x7f7fffff)) {
        if (!isfinite(distance) || distance <= 0.0 || distance >= 65504.0
                || !isfinite(hardware_depth) || hardware_depth < 0.0 || hardware_depth > 1.0) {
            return primary;
        }
        float primary_z = depth_scale / (hardware_depth + depth_bias);
        if (!isfinite(primary_z) || primary_z <= 0.0) {
            return primary;
        }
        float ray_length = length(float3(ndc / projection_scale, 1.0));
        float virtual_z = primary_z + distance / ray_length;
        clip = float4(ndc * virtual_z, depth_scale - depth_bias * virtual_z, virtual_z)
            + float4(moved.xy * projection_scale, moved.z * depth_bias, -moved.z);
    }
    float4 previous = mul(clip, clip_to_previous);
    if (!all(isfinite(previous)) || previous.w <= 1e-6) {
        return primary;
    }
    float2 delta = previous.xy / previous.w - ndc;
    float2 motion = delta * ndc_to_uv / motion_scale;
    return all(isfinite(motion)) ? motion : primary;
}

Texture2D<uint2> glass_in : register(t4);

// Match the inverted-depth test in glass.rs. A null glass SRV reads zero.
float reflector_depth(uint2 at, float scene) {
    uint2 layer = glass_in.Load(int3(at, 0));
    float pane = asfloat(layer.y);
    return (layer.x & 0xffffff) == 0 || !(pane > 0.0) || pane < scene * 0.999 ? scene : pane;
}
// Three words a texel of the reflection trace's hits (read only).
RWByteAddressBuffer hit_words : register(u1);
// `object_motion.rs`: the count, then each instance's transform now and at the upscaling before.
RWByteAddressBuffer instance_pairs : register(u2);

// The step of the mirror image of the point the texel's reflection ray hit, back to the upscaling
// before, in view axes: the hit instance's own motion, mirrored at the reflecting surface (after
// RTXPT, Rtxpt/Shaders/PathTracer/PathTracerDenoisingLayersHandleHit.hlsli:275-291). Zero where
// the instance rests, behind glass, and where there is no hit.
float3 reflected_object_motion(uint2 texel, float hardware_depth, float distance, float3 world_normal, bool is_glass) {
    if (hit_texels == 0 || !(distance > 0.0) || distance >= 65504.0 || is_glass) {
        return 0.0;
    }
    // (Each read lies inside its buffer whatever the compiler does with the tests around it: the
    // pairs hold 32768 instances.)
    uint3 hit = hit_words.Load3(12 * min(texel.y * size.x + texel.x, max(hit_texels, 1) - 1));
    uint instance = hit.y >> 17;
    if ((hit.z & 0xa0000000) != 0x80000000 || instance >= instance_pairs.Load(0)) {
        return 0.0;
    }
    float z = depth_scale / (hardware_depth + depth_bias);
    float3x3 to_view = (float3x3)world_to_view;
    float3 normal = mul(world_normal, to_view);
    float squared = dot(normal, normal);
    if (!isfinite(z) || z <= 0.0 || !(squared > 0.5)) {
        return 0.0;
    }
    normal /= sqrt(squared);
    float2 ndc = ((float2(texel) + 0.5) / size - 0.5) / ndc_to_uv + jitter;
    float3 surface = float3(ndc * z / projection_scale, -z);
    float3 ray = normalize(surface);
    if (dot(ray, normal) >= 0.0) {
        return 0.0;
    }
    // The hit, from the eye in world axes: the space of the top level's instances.
    float3 at = mul(to_view, surface + reflect(ray, normal) * distance);
    uint pair = 16 + 96 * instance;
    float4 now[3], before[3];
    for (uint r = 0; r < 3; ++r) {
        now[r] = asfloat(instance_pairs.Load4(pair + 16 * r));
        before[r] = asfloat(instance_pairs.Load4(pair + 48 + 16 * r));
    }
    float3 offset = at - float3(now[0].w, now[1].w, now[2].w);
    float3 c0 = cross(now[1].xyz, now[2].xyz);
    float volume = dot(now[0].xyz, c0);
    if (!(abs(volume) > 1e-12)) {
        return 0.0;
    }
    float3 local = (c0 * offset.x + cross(now[2].xyz, now[0].xyz) * offset.y + cross(now[0].xyz, now[1].xyz) * offset.z) / volume;
    float3 was = float3(dot(before[0].xyz, local) + before[0].w, dot(before[1].xyz, local) + before[1].w,
        dot(before[2].xyz, local) + before[2].w);
    float3 shift = was - at + eye_step;
    float reach = length(shift);
    if (!(reach > 1e-4 * (1.0 + length(at))) || reach > 4.0) {
        return 0.0;
    }
    float3 seen = mul(shift, to_view);
    return seen - 2.0 * normal * dot(normal, seen);
}

groupshared uint tile_has_specular;
groupshared float sm_d[12][12];
groupshared float sm_z[12][12];
groupshared float3 sm_n[12][12];

// The mean distance of the 5x5 neighbours on the same surface (depth within 2 %, normals within
// 25 degrees), after RTXPT's DenoiseSpecHitT (Rtxpt/ProcessingPasses/DenoisingGuidesBaker.hlsl:61-125):
// one sampled ray per pixel gives each pixel its own distance, and the vectors made from them
// differ from pixel to pixel. A pixel without a distance takes the neighbours' mean. The far value
// wins where most neighbours have it.
float neighbourhood_distance(uint2 texel, uint2 local, float hardware_depth, float3 n, float distance) {
    float z = depth_scale / (hardware_depth + depth_bias);
    float nn = dot(n, n);
    if (!isfinite(z) || z <= 0.0 || nn < 0.5) {
        return distance;
    }
    float3 view_n = mul(n, (float3x3)world_to_view);
    float2 ndc = ((float2(texel) + 0.5) / size - 0.5) / ndc_to_uv + jitter;
    float3 view_ray = normalize(float3(ndc * z / projection_scale, -z));
    float n_dot_v = abs(dot(view_n, view_ray)) * rsqrt(max(dot(view_n, view_n), 1e-6));
    float depth_tol = (0.02 / max(n_dot_v, 0.15)) * z;
    float sum = 0.0;
    uint count = 0;
    uint far = 0;
    [loop]
    for (int dy = -2; dy <= 2; ++dy) {
        [unroll]
        for (int dx = -2; dx <= 2; ++dx) {
            uint lx = uint(int(local.x) + dx);
            uint ly = uint(int(local.y) + dy);
            float d = sm_d[ly][lx];
            if (!(d > 0.05)) {
                continue;
            }
            float zq = sm_z[ly][lx];
            float3 nq = sm_n[ly][lx];
            if (!isfinite(zq) || abs(zq - z) > depth_tol || dot(n, nq) < 0.9 * sqrt(nn * dot(nq, nq))) {
                continue;
            }
            if (d >= 65504.0) {
                ++far;
            } else {
                sum += d;
                ++count;
            }
        }
    }
    if (far > count) {
        return 65504.0;
    }
    return count > 0 ? sum / count : distance;
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID, uint3 id : SV_DispatchThreadID) {
    uint flat = gtid.y * 8u + gtid.x;
    if (flat == 0u) {
        tile_has_specular = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    bool in_bounds = all(id.xy < size);
    float2 surface_mv = 0.0;
    float depth = 0.0;
    float4 normal = 0.0;
    float surface = 1.0;
    bool is_glass = false;
    if (in_bounds) {
        float2 primary = motion_in.Load(int3(id.xy, 0));
        primary = all(isfinite(primary)) ? primary : 0.0;
        float scene_depth = scene_depth_in.Load(int3(id.xy, 0));
        depth = reflector_depth(id.xy, scene_depth);
        is_glass = scene_depth != depth;
        // On glass, `primary` is the room behind the pane; reproject the pane itself as the surface fallback.
        surface_mv = is_glass ? virtual_motion(id.xy, depth, 1e-4, primary, 0.0) : primary;
        normal = normal_in.Load(int3(id.xy, 0));
        // Roughness from rough_range.x to rough_range.y moves from the virtual-point motion to the
        // surface motion.
        surface = rough_range.y > rough_range.x
            ? saturate((normal.w - rough_range.x) / (rough_range.y - rough_range.x)) : (normal.w >= rough_range.x ? 1.0 : 0.0);
        // Sky has zero roughness but no normal. Its hit needs reprojection, not filtering.
        if (surface < 1.0 && !(dot(normal.xyz, normal.xyz) < 0.5)) {
            InterlockedOr(tile_has_specular, 1u);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    uint2 center = gtid.xy + 2u;
    float distance = in_bounds && (surface < 1.0 || tile_has_specular != 0u) ? hit_distance_in.Load(int3(id.xy, 0)) : 0.0;
    // Matte lanes can still contribute to a reflective neighbour's 5x5 filter.
    if (tile_has_specular != 0u) {
        sm_d[center.y][center.x] = distance;
        sm_z[center.y][center.x] = distance > 0.05 ? depth_scale / (depth + depth_bias) : 0.0;
        sm_n[center.y][center.x] = distance > 0.05 ? normal.xyz : 0.0;
        int2 tile_base = int2(gid.xy) * 8 - 2;
        for (uint idx = flat; idx < 80u; idx += 64u) {
            uint ty = idx < 48u ? idx / 12u + (idx >= 24u ? 8u : 0u) : 2u + (idx - 48u) / 4u;
            uint tx = idx < 48u ? idx % 12u : (idx % 4u) + ((idx & 2u) != 0u ? 8u : 0u);
            int2 at = tile_base + int2(tx, ty);
            if (at.x >= 0 && at.y >= 0 && at.x < int(size.x) && at.y < int(size.y)) {
                float d = hit_distance_in.Load(int3(at, 0));
                sm_d[ty][tx] = d;
                if (d > 0.05) {
                    float scene = scene_depth_in.Load(int3(at, 0));
                    sm_z[ty][tx] = depth_scale / (reflector_depth(at, scene) + depth_bias);
                    sm_n[ty][tx] = normal_in.Load(int3(at, 0)).xyz;
                } else {
                    sm_z[ty][tx] = 0.0;
                    sm_n[ty][tx] = 0.0;
                }
            } else {
                sm_d[ty][tx] = 0.0;
                sm_z[ty][tx] = 0.0;
                sm_n[ty][tx] = 0.0;
            }
        }
        GroupMemoryBarrierWithGroupSync();
    }

    if (!in_bounds) {
        return;
    }
    if (!(surface < 1.0)) {
        motion_out[id.xy] = surface_mv;
        return;
    }
    if (tile_has_specular != 0u) {
        distance = neighbourhood_distance(id.xy, center, depth, normal.xyz, distance);
    }
    float3 moved = reflected_object_motion(id.xy, depth, distance, normal.xyz, is_glass);
    motion_out[id.xy] = lerp(virtual_motion(id.xy, depth, distance, surface_mv, moved), surface_mv, surface);
}
"#;

struct Pipeline {
    root: ID3D12RootSignature,
    state: ID3D12PipelineState,
}

// SAFETY: the pipeline and root signature are immutable and can be used to record lists concurrently.
unsafe impl Send for Pipeline {}
// SAFETY: both objects are immutable after creation.
unsafe impl Sync for Pipeline {}

const WORDS: usize = 28;
/// Perceptual roughness range where virtual-point motion ramps smoothly into surface motion.
/// Covers glossy clearcoat paint and semi-gloss floors (~0.25..0.45) while keeping matte surfaces
/// on primary motion.
const ROUGH_RANGE: [f32; 2] = [0.45, 0.65];
/// [`WORDS`], then the world-to-view rows, the eye's step and whether reflected objects' motion is read.
const OBJECT_WORDS: usize = 44;

fn constants(render: [u32; 2], current: &View, previous: &View, mvec_scale: [f32; 2]) -> Result<[u32; WORDS], String> {
    let matrix = current.clip_to_previous(previous);
    if render.contains(&0) || mvec_scale.iter().any(|v| !v.is_finite() || *v == 0.0)
        || current.scale.iter().any(|v| !v.is_finite() || *v <= 0.0)
        || current.jitter.iter().any(|v| !v.is_finite())
        || !current.projection[2][2].is_finite() || !current.projection[3][2].is_finite()
        || current.projection[3][2] == 0.0
        || matrix.iter().flatten().any(|v| !v.is_finite())
    {
        return Err("virtual reflection motion needs valid camera and motion scales".into());
    }
    let mut constants = [0; WORDS];
    constants[..2].copy_from_slice(&render);
    constants[2..4].copy_from_slice(&mvec_scale.map(f32::to_bits));
    constants[4..6].copy_from_slice(&current.jitter.map(f32::to_bits));
    constants[6] = current.projection[2][2].to_bits();
    constants[7] = current.projection[3][2].to_bits();
    constants[8..10].copy_from_slice(&current.scale.map(f32::to_bits));
    constants[10..12].copy_from_slice(&ROUGH_RANGE.map(f32::to_bits));
    for (out, value) in constants[12..].iter_mut().zip(matrix.into_iter().flatten()) {
        *out = value.to_bits();
    }
    Ok(constants)
}

/// The motion texture of [`record`], made again when the render size changes.
static TARGET: Mutex<Option<([u32; 2], ID3D12Resource)>> = Mutex::new(None);

/// Records a render-size motion texture from inputs already in shader-resource state, with the
/// converted normals and roughness (`normal_roughness`). The optional glass layer selects
/// panes in front of the scene. `object` contains reflected objects' transforms. The returned texture
/// is in [`convert::STATE`].
#[allow(clippy::too_many_arguments)]
pub(in crate::dlss) fn record(
    host: &HostList,
    render: [u32; 2],
    glass: Option<&ID3D12Resource>,
    scene_depth: &ID3D12Resource,
    motion: &ID3D12Resource,
    hit_distance: &ID3D12Resource,
    normal_roughness: &ID3D12Resource,
    current: &View,
    previous: &View,
    mvec_scale: [f32; 2],
    object: &super::object_motion::Pairs,
) -> Result<ID3D12Resource, String> {
    let mut words = [0; OBJECT_WORDS];
    words[..WORDS].copy_from_slice(&constants(render, current, previous, mvec_scale)?);
    for (out, value) in words[WORDS..].iter_mut().zip(current.world_to_view[..3].iter().flatten()) {
        *out = value.to_bits();
    }
    words[40..43].copy_from_slice(&object.eye_step.map(f32::to_bits));
    words[43] = object.texels;
    let device = &crate::host::host().ok_or("no host device")?.device;
    let inputs = input_formats(render, scene_depth, motion, hit_distance)?;
    // SAFETY: the caller holds the converted normal texture.
    let normal = unsafe { normal_roughness.GetDesc() };
    if normal.Format != NORMAL_FORMAT || normal.Width != u64::from(render[0]) || normal.Height != render[1] {
        return Err("reflection motion needs render-size converted normals with roughness".into());
    }
    let output = {
        let mut target = TARGET.lock().unwrap_or_else(|e| e.into_inner());
        match target.as_ref() {
            Some((size, texture)) if *size == render => texture.clone(),
            _ => {
                let texture = convert::texture(device, render, FORMAT).map_err(|e| format!("virtual reflection motion texture: {e}"))?;
                *target = Some((render, texture.clone()));
                texture
            }
        }
    };
    let [depth, motion, hit] = inputs.map(|(t, f)| (Some(t), f));
    record_pass(host, device, render, &[depth, motion, hit, (Some(normal_roughness), NORMAL_FORMAT), (glass, DXGI_FORMAT_R32G32_UINT)], &[&output], &words,
        Some([object.words, object.pairs]))?;
    Ok(output)
}

fn input_formats<'a>(
    render: [u32; 2],
    depth: &'a ID3D12Resource,
    motion: &'a ID3D12Resource,
    hit_distance: &'a ID3D12Resource,
) -> Result<[(&'a ID3D12Resource, DXGI_FORMAT); 3], String> {
    let textures = [depth, motion, hit_distance];
    // SAFETY: the caller holds the input textures.
    let descriptions = textures.map(|texture| unsafe { texture.GetDesc() });
    if descriptions.iter().any(|d| d.Width < u64::from(render[0]) || d.Height < render[1]
        || d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || d.DepthOrArraySize != 1 || d.SampleDesc.Count != 1)
    {
        return Err("reflection motion needs a render-size input region".into());
    }
    let [depth_format, motion_format, hit_format] = descriptions.map(|desc| desc.Format);
    let depth_format = match depth_format {
        DXGI_FORMAT_R32G8X24_TYPELESS => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_R24G8_TYPELESS => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        DXGI_FORMAT_R32_TYPELESS => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R32_FLOAT | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS | DXGI_FORMAT_R24_UNORM_X8_TYPELESS => depth_format,
        _ => return Err("reflection motion needs a readable hardware depth texture".into()),
    };
    if !matches!(motion_format, DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R32G32_FLOAT) || hit_format != DXGI_FORMAT_R32_FLOAT {
        return Err("reflection motion needs float motion and hit-distance textures".into());
    }
    Ok([(depth, depth_format), (motion, motion_format), (hit_distance, hit_format)])
}

pub(super) fn warm(device: &ID3D12Device) -> bool {
    pipeline(device).is_ok()
}

fn pipeline(device: &ID3D12Device) -> Result<&'static Pipeline, String> {
    static PIPELINE: OnceLock<Result<Pipeline, String>> = OnceLock::new();
    PIPELINE.get_or_init(|| Pipeline::new(device)).as_ref().map_err(Clone::clone)
}

fn record_pass(
    host: &HostList,
    device: &ID3D12Device,
    render: [u32; 2],
    inputs: &[(Option<&ID3D12Resource>, DXGI_FORMAT)],
    outputs: &[&ID3D12Resource],
    words: &[u32],
    object: Option<[u64; 2]>,
) -> Result<(), String> {
    let pipeline = pipeline(device)?;
    encode(&host.list, device, pipeline, EncodePass { render, inputs, outputs, words, object })?;
    for (input, _) in inputs {
        if let Some(t) = input {
            host.keep(*t);
        }
    }
    for output in outputs {
        host.keep(*output);
    }
    Ok(())
}

impl Pipeline {
    fn new(device: &ID3D12Device) -> Result<Self, String> {
        let code = super::compile_cs(SOURCE, "main")
            .map_err(|e| format!("reflection motion shader: {e}"))?;
        let bytes = code.as_slice();
        // SAFETY: bytes holds the compiled shader and its embedded root signature.
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)
                .map_err(|e| format!("reflection motion root signature: {e}"))?;
            let state = crate::pipeline::host::embedded_compute(device, &root, bytes, "specular_motion")
                .map_err(|e| format!("reflection motion pipeline: {e}"))?;
            Ok(Self { root, state })
        }
    }
}

struct EncodePass<'a> {
    render: [u32; 2],
    inputs: &'a [(Option<&'a ID3D12Resource>, DXGI_FORMAT)],
    outputs: &'a [&'a ID3D12Resource],
    words: &'a [u32],
    object: Option<[u64; 2]>,
}

fn encode(
    list: &ID3D12GraphicsCommandList,
    device: &ID3D12Device,
    pipeline: &Pipeline,
    pass: EncodePass<'_>,
) -> Result<(), String> {
    let EncodePass { render, inputs, outputs, words, object } = pass;
    let slice = super::alloc_descriptors(device, (inputs.len() + outputs.len()) as u32)
        .map_err(|e| format!("reflection motion descriptors: {e}"))?;
    // SAFETY: the open list reads prepared inputs from a disjoint slice in our shared ring.
    // The caller keeps the textures alive through execution.
    unsafe {
        for (i, &(texture, format)) in inputs.iter().enumerate() {
            let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV {
                    MipLevels: 1, ..Default::default()
                } },
            };
            device.CreateShaderResourceView(texture, Some(&srv), slice.at(i));
        }
        let rest = D3D12_RESOURCE_STATES(convert::STATE as i32);
        let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        for (i, &texture) in outputs.iter().enumerate() {
            device.CreateUnorderedAccessView(texture, None::<&ID3D12Resource>, None, slice.at(inputs.len() + i));
            list.ResourceBarrier(&[crate::host::transition(texture, rest, write)]);
        }
        list.SetDescriptorHeaps(&[Some(slice.heap.clone())]);
        list.SetComputeRootSignature(&pipeline.root);
        list.SetPipelineState(&pipeline.state);
        list.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        list.SetComputeRootDescriptorTable(1, slice.gpu_handle());
        // (The hit words and the pairs of transforms: `object_motion.rs`.)
        for (i, at) in object.into_iter().flatten().enumerate() {
            list.SetComputeRootUnorderedAccessView(2 + i as u32, at);
        }
        list.Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);
        for &texture in outputs {
            list.ResourceBarrier(&[crate::host::transition(texture, write, rest)]);
        }
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use super::super::{IDENTITY, invert};

    #[test]
    fn compiles_virtual_reflection_motion_shader_and_checks_scale() {
        let bytecode = super::super::compile_cs(SOURCE, "main")
            .expect("specular_motion HLSL must compile");
        assert!(!bytecode.is_empty());
        let projection = [
            [1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, -1.0], [0.0, 0.0, 1.0, 0.0],
        ];
        let view = View {
            world_to_view: IDENTITY, view_to_world: IDENTITY, position: [0.0; 3], scale: [1.0; 2],
            jitter: [0.0; 2], projection, inverse_projection: invert(&projection).unwrap(),
        };
        assert!(constants([3, 1], &view, &view, [1.0 / 3.0, -1.0]).is_ok());
        assert!(constants([3, 1], &view, &view, [0.0, 1.0]).is_err());
    }
}
