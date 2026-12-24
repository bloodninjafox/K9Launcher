//! Title reflection brightness for Ray Reconstruction's own samples (`LARP_RR_REFLECTION_ENERGY`).
//!
//! The title's opaque reflection chain (its spatial filter and temporal resolve)
//! compresses samples with `x / (1 + s * Y(x))`,
//! averages them, and expands the mean with `/(1 - s * Y)`. That equals the weighted mean
//! `sum(w * x) / sum(w)` with `w(x) = 1 / (1 + s * Y(x))`: a bright sample counts less, while a
//! uniform bright surface keeps its level because all weights match.
//!
//! Under Ray Reconstruction the title filters are off and the plain opaque reflection resolve
//! (`4031c6c05fa7ec48`) stores each pixel's raw traced sample. Without weighting, Ray Reconstruction
//! converges to the plain mean, which is about twice as bright as stock DLSS Super Resolution on
//! floors that reflect a bright exterior source.
//!
//! This pass runs right after `4031c6c05fa7ec48` and applies the two-stage weight normalisation
//! directly to each pixel's own sample of the current frame, with no temporal history:
//!
//! 1. Stage 1 (spatial kernel, `s1 = cb[0x190] * exposure * in_scale`): over a small hashed group `G`
//!    of `K` nearby ray pixels with matching normal and roughness, form the weighted luma mean `A`
//!    and mean weight `mean_G(w1)`.
//! 2. Stage 2 (temporal resolve, `s2 = cb[0x90] * exposure * in_scale`): evaluate `w2(A)` and its
//!    mean `mean_W(w2(A))` over a 9x9 window `W` of matching pixels.
//! 3. Scale the pixel's own sample by `(w1(x) / mean_G(w1)) * (w2(A) / mean_W(w2(A)))`.
//!
//! By symmetry across `G`, the mean of the scaled samples matches the two-stage weighted mean
//! `E[A * w2(A)] / E[w2(A)]` while keeping each pixel's own sample independent of its neighbours.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R32_UINT};

use crate::host::HostList;
use crate::object::This;

/// Views per dispatch: samples, ray words, material (normal + roughness), exposure, scales, frame, lit target.
const RUN: u32 = 7;
const RUNS: u32 = 256;

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=9, b0), DescriptorTable(SRV(t0, numDescriptors=6), UAV(u0))"
cbuffer Set : register(b0) {
    uint flags;
    float cpu_in_scale;
    float cpu_out_scale;
    float cpu_s1_const;
    float cpu_s2_const;
    float cpu_spatial_taps;
    uint win_radius;
    float max_rough_diff;
    float inv_rate;
};
Texture2D<float4> samples : register(t0);
Texture2D<uint> rays : register(t1);
Texture2D<float4> material : register(t2);
Texture2D<float4> exposure : register(t3);
ByteAddressBuffer scales_buf : register(t4);
ByteAddressBuffer frame_buf : register(t5);
RWTexture2D<uint> lit : register(u0);

static const float3 LUMA = float3(0.2125, 0.7154, 0.0721);

groupshared float2 tile_yr[32][32];
// Cache full-precision decoded normals. Requantizing changes the 0.9 surface test.
groupshared float3 tile_n[32][32];
groupshared float w2_tile[24][24];
groupshared float w1m_tile[16][16];
groupshared uint tile_has_traced;
#ifdef SPARSE_RAYS
// At most one entry per inner texel. Only the order of independent workers changes.
groupshared uint tap_count;
groupshared uint tap_indices[24 * 24];
groupshared uint traced_rows[24];
#endif

uint hash_u32(uint x) {
    x ^= x >> 16;
    x *= 0x7feb352du;
    x ^= x >> 15;
    x *= 0x846ca68bu;
    x ^= x >> 16;
    return x;
}

float3 decode_normal(uint p) {
    float2 o = float2(p & 0xfffu, (p >> 12) & 0xfffu) * (2.0 / 4095.0) - 1.0;
    float z = 1.0 - abs(o.x) - abs(o.y);
    float t = saturate(-z);
    o.x += (o.x >= 0.0) ? -t : t;
    o.y += (o.y >= 0.0) ? -t : t;
    return normalize(float3(o.x, o.y, z));
}

// FXC may fold isnan away under its default floating-point rules.
bool has_nan(float3 c) {
    return any((asuint(c) & 0x7fffffffu) > 0x7f800000u);
}

// R9G9B9E5.
uint packed(float3 colour) {
    colour = has_nan(colour) ? 0.0 : clamp(colour, 0.0, 65408.0);
    float top = max(colour.r, max(colour.g, colour.b));
    int exponent = max(-16, int(floor(log2(max(top, 1e-30))))) + 16;
    float unit = exp2(float(exponent) - 24.0);
    if (floor(top / unit + 0.5) >= 512.0) {
        exponent += 1;
        unit *= 2.0;
    }
    uint3 mantissa = uint3(floor(colour / unit + 0.5));
    return mantissa.r | (mantissa.g << 9) | (mantissa.b << 18) | (uint(exponent) << 27);
}

bool traced(uint word) {
    // Cleared direct owners are not traced, even if the budget bit is clear.
    return (flags & 16u) != 0u ? (word & 0xa0000000u) == 0x80000000u
                               : (word & 0x20000000u) == 0u;
}

[RootSignature(RS)]
[numthreads(16, 16, 1)]
void weight_norm(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID, uint3 dtid : SV_DispatchThreadID) {
    uint width, height;
    lit.GetDimensions(width, height);
    uint rays_w, rays_h;
    rays.GetDimensions(rays_w, rays_h);
    bool half_rays = (rays_w != width || rays_h != height);
    int2 dims = int2(width, height);
    int2 base = int2(gid.xy) * 16 - 8;

    // Check only the output tile before fetching its 32x32 neighbourhood.
    uint tid = gtid.y * 16u + gtid.x;
#ifdef SPARSE_RAYS
    if (tid < 24u)
        traced_rows[tid] = 0u;
    if (tid == 0u)
        tap_count = 0u;
#endif
    if (tid == 0u)
        tile_has_traced = 0u;
    uint own_word = 0xffffffffu;
    if (dtid.x < width && dtid.y < height)
        own_word = rays[half_rays ? (dtid.xy >> 1) : dtid.xy];
    GroupMemoryBarrierWithGroupSync();
    if (traced(own_word))
        InterlockedOr(tile_has_traced, 1u);
    GroupMemoryBarrierWithGroupSync();
    // The direct resolve writes raw RGB even for a no-ray owner. Never
    // leave that value behind. Legacy grids still use the title's fill.
    bool direct = (flags & 16u) != 0u;
    if (tile_has_traced == 0u) {
        if (dtid.x < width && dtid.y < height && (direct || own_word != 0xffffffffu))
            lit[dtid.xy] = 0u;
        return;
    }

    float in_scale = (flags & 1u) != 0u ? asfloat(scales_buf.Load(0u)) : cpu_in_scale;
    float out_scale = (flags & 1u) != 0u ? asfloat(scales_buf.Load(4u)) : cpu_out_scale;
    float s1_const = (flags & 2u) != 0u ? asfloat(frame_buf.Load(0x190u)) : cpu_s1_const;
    float s2_const = (flags & 2u) != 0u ? asfloat(frame_buf.Load(0x90u)) : cpu_s2_const;
    float spatial_taps = (flags & 2u) != 0u ? asfloat(frame_buf.Load(0x74u)) : cpu_spatial_taps;

    float exp_v = exposure[uint2(0, 0)].r;
    bool valid_params = isfinite(exp_v) && exp_v > 0.0
        && isfinite(in_scale) && in_scale > 0.0
        && isfinite(out_scale) && out_scale > 0.0
        && isfinite(s1_const) && s1_const >= 0.0
        && isfinite(s2_const) && s2_const > 0.0;
    float s1 = valid_params ? max(s1_const * in_scale * exp_v, 0.0) : 0.0;
    float s2 = valid_params ? max(s2_const * in_scale * exp_v, 0.0) : 0.0;
    float out_mul = valid_params ? (in_scale * out_scale) : 1.0;
    uint group_size = (isfinite(spatial_taps) && spatial_taps >= 1.0)
        ? (1u + min(uint(round(spatial_taps)), 24u))
        : 3u;

    // Step 1: load 32x32 halo of (luma, roughness) and pre-decoded unit normal into group
    // memory. Shifting by (8, 8) mod 32 makes (ox=0, oy=0) land on this thread's own output pixel
    // `dtid.xy`, keeping `own_word` and `own_rgb` in registers for Step 3.
    float3 own_rgb = 0.0;
    [unroll]
    for (uint oy = 0; oy < 32; oy += 16) {
        [unroll]
        for (uint ox = 0; ox < 32; ox += 16) {
            uint lx = (gtid.x + 8u + ox) & 31u;
            uint ly = (gtid.y + 8u + oy) & 31u;
            int2 coord = base + int2(lx, ly);
            bool inside = coord.x >= 0 && coord.y >= 0 && coord.x < dims.x && coord.y < dims.y;
            float2 yr = float2(0.0, -1.0);
            float3 unit_normal = 0.0;
            if (inside) {
                uint word = (ox == 0u && oy == 0u) ? own_word : rays[half_rays ? (uint2(coord) >> 1) : uint2(coord)];
                if (traced(word)) {
                    float3 c = samples[uint2(coord)].rgb;
                    // FP16 sky overflow is bright. Reject partial NaN samples before the sparse boost.
                    c = has_nan(c) ? 0.0 : clamp(c, 0.0, 65504.0);
                    if (ox == 0u && oy == 0u) {
                        own_rgb = c;
                    }
                    float4 mat = material[uint2(coord)];
                    uint3 b = uint3(saturate(mat.rgb) * 255.0 + 0.5);
                    yr = float2(dot(c, LUMA), mat.a);
                    unit_normal = decode_normal(b.r | (b.g << 8) | (b.b << 16));
                }
            }
#ifdef SPARSE_RAYS
            if (lx >= 4u && lx < 28u && ly >= 4u && ly < 28u && !(yr.y < 0.0)) {
                uint slot;
                InterlockedAdd(tap_count, 1u, slot);
                tap_indices[slot] = ly * 32u + lx;
                InterlockedOr(traced_rows[ly - 4u], 1u << (lx - 4u));
            }
#endif
            tile_yr[ly][lx] = yr;
            tile_n[ly][lx] = unit_normal;
        }
    }
    GroupMemoryBarrierWithGroupSync();

    // Step 2: compute w2(A) for the 24x24 inner region and mean_G(w1) for the 16x16 output tile.
#ifdef SPARSE_RAYS
    for (uint idx = tid; idx < tap_count; idx += 256u) {
        uint coord = tap_indices[idx];
        uint lx = coord & 31u;
        uint ly = coord >> 5u;
        uint wx = lx - 4u;
        uint wy = ly - 4u;
        float2 yr0 = tile_yr[ly][lx];
#else
    for (uint idx = tid; idx < 576u; idx += 256u) {
        uint wy = idx / 24u;
        uint wx = idx - wy * 24u;
        uint lx = wx + 4u;
        uint ly = wy + 4u;
        float2 yr0 = tile_yr[ly][lx];
        if (yr0.y < 0.0) {
            w2_tile[wy][wx] = -1.0;
            continue;
        }
#endif
        float y0 = yr0.x;
        float r0 = yr0.y;
        float3 n0 = tile_n[ly][lx];
        float w1_0 = 1.0 / (1.0 + s1 * y0);
        float sum_wy = w1_0 * y0;
        float sum_w1 = w1_0;
        uint cnt = 1u;

        int2 gpos = base + int2(lx, ly);
        uint h0 = hash_u32(uint(gpos.x) * 1973u ^ uint(gpos.y) * 9277u ^ 17u);
        uint next_tap = h0 % 81u;
        uint stride = 11u + 3u * ((h0 >> 8) & 15u);

        for (uint step = 0u; step < 81u && cnt < group_size; ++step) {
            // Advance even on rejected taps. With stride <= 56 one wrap suffices.
            uint k = next_tap;
            next_tap += stride;
            next_tap = next_tap >= 81u ? next_tap - 81u : next_tap;
            if (k == 40u)
                continue;
            uint nx = wx + k % 9u;
            uint ny = wy + k / 9u;
            float2 yrn = tile_yr[ny][nx];
            if (yrn.y < 0.0 || abs(yrn.y - r0) > max_rough_diff)
                continue;
            if (dot(tile_n[ny][nx], n0) < 0.9)
                continue;
            float w1n = 1.0 / (1.0 + s1 * yrn.x);
            sum_wy += w1n * yrn.x;
            sum_w1 += w1n;
            cnt += 1u;
        }
        float a = sum_wy / sum_w1;
        w2_tile[wy][wx] = 1.0 / (1.0 + s2 * a);
        if (wx >= 4u && wx < 20u && wy >= 4u && wy < 20u) {
            w1m_tile[wy - 4u][wx - 4u] = sum_w1 / float(cnt);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    // Step 3: average w2 over the matching window and scale this pixel's own sample.
    // Under fixed-rate sparse sub-sampling, untraced pixels (bit 29) write raw zero with no
    // neighbour copying, and traced pixels scale by `inv_rate = 4 / count` for unbiased energy.
    if (dtid.x >= width || dtid.y >= height)
        return;
    uint lx = gtid.x + 8u;
    uint ly = gtid.y + 8u;
    uint wx = gtid.x + 4u;
    uint wy = gtid.y + 4u;
    float2 yr0 = tile_yr[ly][lx];
    if (yr0.y < 0.0) {
        if (direct || own_word != 0xffffffffu) {
            lit[dtid.xy] = 0u;
        }
        return;
    }
    // Adaptive tiers pass the 2-bit per-pixel rate tag in `own_word` bits 24..25:
    // - flags bit 2 (`adapt_sub`, codes 5..=6): tag 0..3 -> 16x, 8x, 4x, 2x
    // - flags bit 3 (`adapt_hi`, code 7): tag 0..3 -> 4x, 2x, 4/3x, 1x
    uint tag = (own_word >> 24u) & 3u;
    float rate_scale = (flags & 4u) != 0u
        ? exp2(float(4u - tag))
        : ((flags & 8u) != 0u ? (4.0 / float(tag + 1u)) : inv_rate);
    if (!valid_params) {
        lit[dtid.xy] = packed(own_rgb * rate_scale);
        return;
    }

    float y0 = yr0.x;
    float r0 = yr0.y;
    float3 n0 = tile_n[ly][lx];
    int wr = int(min(win_radius, 4u));
    float sum_w2 = 0.0;
    float cnt_w2 = 0.0;
    float peer_max = 0.0;
#ifdef SPARSE_RAYS
    [loop]
#endif
    for (int dy = -wr; dy <= wr; ++dy) {
#ifdef SPARSE_RAYS
        // Visit only initialized weights, still left-to-right for identical sums.
        uint mask = (traced_rows[uint(int(wy) + dy)] >> (wx - uint(wr))) & ((1u << (2 * wr + 1)) - 1u);
        while (mask != 0u) {
            int dx = int(firstbitlow(mask)) - wr;
            mask &= mask - 1u;
#else
        for (int dx = -wr; dx <= wr; ++dx) {
#endif
            float w2n = w2_tile[uint(int(wy) + dy)][uint(int(wx) + dx)];
            uint nx = uint(int(lx) + dx);
            uint ny = uint(int(ly) + dy);
            bool ok = w2n > 0.0 && abs(tile_yr[ny][nx].y - r0) <= max_rough_diff && dot(tile_n[ny][nx], n0) >= 0.9;
            sum_w2 += ok ? w2n : 0.0;
            cnt_w2 += ok ? 1.0 : 0.0;
            if (ok && (dx != 0 || dy != 0))
                peer_max = max(peer_max, tile_yr[ny][nx].x);
        }
    }
    float w1_0 = 1.0 / (1.0 + s1 * y0);
    float w1_m = w1m_tile[gtid.y][gtid.x];
    float w2_0 = w2_tile[wy][wx];
    float w2_m = cnt_w2 > 0.0 ? (sum_w2 / cnt_w2) : w2_0;
    // Do not give an isolated, single-channel flash the full 4-16x sparse
    // boost. Compare only traced samples with matching normals and gloss.
    float peak = max(own_rgb.r, max(own_rgb.g, own_rgb.b));
    bool saturated = peak > 0.75 * (own_rgb.r + own_rgb.g + own_rgb.b);
    if (direct && rate_scale >= 4.0 && saturated && cnt_w2 >= 3.0 && y0 > 4.0 * peer_max)
        rate_scale = max(1.0, rate_scale * (4.0 * peer_max / y0));
    float factor = (w1_0 / w1_m) * (w2_0 / w2_m) * out_mul * rate_scale;
    lit[dtid.xy] = packed(own_rgb * (isfinite(factor) && factor >= 0.0 ? factor : rate_scale));
}
"#;

struct Pass {
    root: ID3D12RootSignature,
    stage: ID3D12PipelineState,
    sparse: Option<ID3D12PipelineState>,
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
}

// SAFETY: immutable, free-threaded D3D12 objects; lists record their uses in the card's order.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

pub(super) fn warm() -> bool {
    pass().is_some()
}

fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = crate::host::host()?;
        let code = super::compile_cs(SOURCE, "weight_norm")
            .inspect_err(|error| tracing::warn!(%error, "Ray Reconstruction: reflection weight pass failed to compile"))
            .ok()?;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // SAFETY: the bytecode carries its root signature and outlives both calls; plain creations and queries.
        unsafe {
            let root = host.device.CreateRootSignature::<ID3D12RootSignature>(0, &code).ok()?;
            let stage = crate::pipeline::host::embedded_compute(&host.device, &root, &code, "energy").ok()?;
            let sparse = super::compile_cs(&format!("#define SPARSE_RAYS\n{SOURCE}"), "weight_norm")
                .and_then(|code| crate::pipeline::host::embedded_compute(&host.device, &root, &code, "energy_sparse")
                    .map_err(|error| error.to_string()))
                .inspect_err(|error| tracing::warn!(%error, "Sparse reflection filter unavailable, using full grid"))
                .ok();
            let views: ID3D12DescriptorHeap = host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: RUN * RUNS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            }).ok()?;
            Some(Pass {
                root,
                stage,
                sparse,
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: host.device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
            })
        }
    }).as_ref()
}

/// Active whenever Ray Reconstruction is enabled.
pub(crate) fn on() -> bool {
    super::asked()
}

/// Ray words texture (`DXGI_FORMAT_R32_UINT`) written by the opaque ray pre-pass (`fd8393c7f4e0e3da`).
static RAYS: AtomicUsize = AtomicUsize::new(0);
static RAN: AtomicU32 = AtomicU32::new(0);

/// Records the ray words texture from the opaque reflection prepass.
pub(crate) fn note_rays(rays: usize) {
    RAYS.store(rays, Relaxed);
}

/// Source of the title's reflection scale and frame constant buffers at `4031c6c05fa7ec48`.
pub(crate) struct Inputs {
    pub scales_gpu: Option<super::BufferSlice>,
    pub frame_gpu: Option<super::BufferSlice>,
    pub in_scale: f32,
    pub out_scale: f32,
    pub s1_const: f32,
    pub s2_const: f32,
    pub spatial_taps: f32,
}

/// Runs the two-stage weight normalisation after `4031c6c05fa7ec48`, updating `lit` in place.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply(
    list: &HostList,
    samples: usize,
    material: usize,
    material_words: Option<[u32; 10]>,
    exposure: usize,
    exposure_words: Option<[u32; 10]>,
    lit: usize,
    c: Inputs,
) -> bool {
    let rays = RAYS.load(Relaxed);
    if rays == 0 {
        return false;
    }
    if c.scales_gpu.is_none()
        && (!c.in_scale.is_finite() || !c.out_scale.is_finite() || c.in_scale <= 0.0 || c.out_scale <= 0.0)
    {
        return false;
    }
    if c.frame_gpu.is_none() && (!c.s1_const.is_finite() || !c.s2_const.is_finite() || c.s2_const <= 0.0) {
        return false;
    }
    let [samples, rays, material, exposure, target] = [samples, rays, material, exposure, lit].map(|t| t as This);
    let (Some(pass), Some(host)) = (pass(), crate::host::host()) else { return false };
    let [Some(to), Some(from), Some(words), Some(mat), Some(light)] =
        [target, samples, rays, material, exposure].map(crate::resource::host_resource) else { return false };
    // SAFETY: live host resources.
    let [to_desc, from_desc, words_desc, mat_desc] = unsafe { [to.GetDesc(), from.GetDesc(), words.GetDesc(), mat.GetDesc()] };
    let rays_ok = (words_desc.Width, words_desc.Height) == (to_desc.Width, to_desc.Height)
        || (words_desc.Width, words_desc.Height) == (to_desc.Width.div_ceil(2), to_desc.Height.div_ceil(2));
    if to_desc.Format != DXGI_FORMAT_R32_UINT
        || from_desc.Format != DXGI_FORMAT_R11G11B10_FLOAT
        || words_desc.Format != DXGI_FORMAT_R32_UINT
        || !rays_ok
        || [from_desc, mat_desc].iter().any(|d| (d.Width, d.Height) != (to_desc.Width, to_desc.Height))
    {
        super::once!(
            warn,
            target = ?(to_desc.Width, to_desc.Height, to_desc.Format.0),
            samples = ?(from_desc.Width, from_desc.Height, from_desc.Format.0),
            rays = ?(words_desc.Width, words_desc.Height, words_desc.Format.0),
            material = ?(mat_desc.Width, mat_desc.Height, mat_desc.Format.0),
            "Ray Reconstruction: reflection weight pass skipped due to mismatched texture size or format"
        );
        return false;
    }

    let win_radius: u32 = 4;

    const READ: u32 = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 as u32;
    for this in [samples, rays, material, exposure] {
        crate::list::uses(list, this, READ);
    }
    crate::list::uses(list, target, D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0 as u32);

    let first = pass.next.fetch_add(1, Relaxed) % RUNS * RUN;
    let cpu = |k: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + ((first + k) * pass.step) as usize };
    let mat_srv = material_words.map(|w| crate::descriptor::host::srv_desc(&w));
    let exp_srv = exposure_words.map(|w| crate::descriptor::host::srv_desc(&w));
    let opaque_code = super::reflection_keep_mask() & 7;
    let adapt_sub = matches!(opaque_code, 5 | 6);
    let adapt_hi = opaque_code == 7;
    let direct = words_desc.Width == to_desc.Width && words_desc.Height == to_desc.Height
        && super::hit::direct_owners(rays, [to_desc.Width as u32, to_desc.Height]);
    let flags = u32::from(c.scales_gpu.is_some())
        | (u32::from(c.frame_gpu.is_some()) << 1)
        | (u32::from(adapt_sub) << 2)
        | (u32::from(adapt_hi) << 3)
        | (u32::from(direct) << 4);
    let inv_rate = super::reflection_opaque_inv_rate();
    let root_constants: [u32; 9] = [
        flags,
        c.in_scale.to_bits(),
        c.out_scale.to_bits(),
        c.s1_const.to_bits(),
        c.s2_const.to_bits(),
        c.spatial_taps.to_bits(),
        win_radius,
        0.1f32.to_bits(),
        inv_rate.to_bits(),
    ];
    let sparse = adapt_sub && pass.sparse.is_some();
    let l = &list.list;
    // SAFETY: an open list; slots of our heap; live resources in the states set above.
    unsafe {
        host.device.CreateShaderResourceView(from, None, cpu(0));
        host.device.CreateShaderResourceView(words, None, cpu(1));
        host.device.CreateShaderResourceView(mat, mat_srv.as_ref().map(|d| d as *const _), cpu(2));
        host.device.CreateShaderResourceView(light, exp_srv.as_ref().map(|d| d as *const _), cpu(3));
        super::write_raw_buffer_srv(&host.device, c.scales_gpu.as_ref(), cpu(4));
        super::write_raw_buffer_srv(&host.device, c.frame_gpu.as_ref(), cpu(5));
        host.device.CreateUnorderedAccessView(to, None, None, cpu(6));
        l.ResourceBarrier(&[super::uav_barrier(to)]);
        l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        l.SetComputeRootSignature(&pass.root);
        l.SetPipelineState(if adapt_sub { pass.sparse.as_ref().unwrap_or(&pass.stage) } else { &pass.stage });
        l.SetComputeRoot32BitConstants(0, root_constants.len() as u32, root_constants.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(first * pass.step) });
        l.Dispatch((to_desc.Width as u32).div_ceil(16), to_desc.Height.div_ceil(16), 1);
        l.ResourceBarrier(&[super::uav_barrier(to)]);
    }
    if let Some(slice) = &c.scales_gpu {
        list.keep(&slice.buffer);
    }
    if let Some(slice) = &c.frame_gpu {
        list.keep(&slice.buffer);
    }
    if RAN.fetch_add(1, Relaxed) == 0 {
        tracing::info!(
            size = ?(to_desc.Width, to_desc.Height),
            gpu_scales = c.scales_gpu.is_some(),
            gpu_frame = c.frame_gpu.is_some(),
            direct,
            win_radius,
            sparse,
            "Ray Reconstruction: two-stage reflection weight normalisation active"
        );
    }
    true
}

#[cfg(all(test, windows))]
mod tests {
    use super::SOURCE;

    #[test]
    fn reflection_taps_keep_the_same_order_including_skips() {
        for start in 0..81 {
            for stride in (11..=56).step_by(3) {
                let mut tap = start;
                for step in 0..81 {
                    assert_eq!(tap, (start + step * stride) % 81);
                    tap += stride;
                    if tap >= 81 { tap -= 81; }
                }
                assert_eq!(tap, start);
            }
        }
    }

    #[test]
    fn compiles_reflection_energy_shader() {
        let bytecode = super::super::compile_cs(SOURCE, "weight_norm")
            .expect("weight_norm HLSL must compile");
        assert!(!bytecode.is_empty());
        let sparse = super::super::compile_cs(&format!("#define SPARSE_RAYS\n{SOURCE}"), "weight_norm")
            .expect("sparse weight_norm HLSL must compile");
        assert!(!sparse.is_empty());
        assert_ne!(bytecode, sparse);
    }
}
