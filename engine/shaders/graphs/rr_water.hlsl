// dxc -T lib_6_8 -HV 2021 -O3 -Fo rr_water.dxil rr_water.hlsl
// Only non-empty 32x32 tiles pay for repair. Match water.rs nearest-first
// ordering and owner bits exactly. Each cell has a single writer.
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


struct Grid { uint3 groups : SV_DispatchGrid; };
struct Missing {uint2 tile;};
groupshared uint needed;

[Shader("node")]
[NodeLaunch("broadcasting")]
[NodeIsProgramEntry]
[NodeMaxDispatchGrid(128, 128, 1)]
[NumThreads(16,16,1)]
void Water(DispatchNodeInputRecord<Grid> input, uint3 gid : SV_GroupID, uint3 tid : SV_GroupThreadID,
    [MaxRecords(1)] NodeOutput<Missing> Repair) {
    if (!any(tid)) needed = 0;
    GroupMemoryBarrierWithGroupSync();
    uint2 at = gid.xy*32 + tid.xy;
    bool miss = false;
    [unroll] for (int i=0; i<4; i++) {
        uint2 xy = at + uint2(i%2, i/2)*16;
        if (xy.x < width && xy.y < height && hit_out[xy] == -1.0) miss = true;
    }
    if (WaveActiveAnyTrue(miss) && WaveIsFirstLane()) InterlockedOr(needed, 1u);
    GroupMemoryBarrierWithGroupSync();
    GroupNodeOutputRecords<Missing> requests = Repair.GetGroupNodeOutputRecords(needed);
    if (needed && !any(tid)) requests.Get().tile = gid.xy;
    requests.OutputComplete();
}

[Shader("node")]
[NodeLaunch("broadcasting")]
[NodeDispatchGrid(2, 2, 1)]
[NumThreads(16, 16, 1)]
void Repair(DispatchNodeInputRecord<Missing> input, uint3 tid : SV_DispatchThreadID) {
    uint3 id = uint3(input.Get().tile*32,0) + tid;
    if (id.x>=width || id.y>=height || hit_out[id.xy] != -1.0) return;
    uint hw, hh;
    water_hit_in.GetDimensions(hw, hh);
    int2 grid = int2(hw, hh);
    bool full = hw == width && hh == height;
    int2 step = full ? int2(1, 1) : int2(2, 2);
    int2 center = full ? int2(id.xy) : int2(id.xy >> 1);
    bool has_owner = (flags & 2u) != 0u;
    // Half-grid rays use bit 29 for skipped cells but do not require the full-grid trace bit.
    uint mask_bits = full ? 0xa0000000u : 0x20000000u;
    uint traced_bits = full ? 0x80000000u : 0u;
    float distance = 0.0;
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
    hit_out[id.xy] = distance < 0.0 ? 65504.0 : (distance > 0.0 ? distance : 0.0);
}
