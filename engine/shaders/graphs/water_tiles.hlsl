// Reuse the translated volumetric pass unchanged for all mixed and wet tiles.
#define main water_tile
#include "../replace/6871d6e4b3ac9a10.compute.hlsl"
#undef main

struct Grid { uint3 size : SV_DispatchGrid; };
struct Tile { uint2 pos; };
groupshared uint wet;

[Shader("node")]
[NodeLaunch("broadcasting")]
[NodeDispatchGrid(1,1,1)]
[NumThreads(64,1,1)]
void ShadeWater(DispatchNodeInputRecord<Tile> tile, uint idx : SV_GroupIndex)
{
    water_tile(uint3(tile.Get().pos, 0), idx);
}

[Shader("node")]
[NodeLaunch("broadcasting")]
[NodeIsProgramEntry]
[NodeMaxDispatchGrid(512,512,1)]
[NumThreads(64,1,1)]
void ClassifyWater(DispatchNodeInputRecord<Grid> grid, uint3 gid : SV_GroupID,
                   uint idx : SV_GroupIndex, [MaxRecords(1)] NodeOutput<Tile> ShadeWater)
{
    views_init();
    uint2 p = gid.xy * 8u + uint2(idx & 7u, idx >> 3u);
    Cbv cb = cB_2c0;
    bool live = p.x < uint(cbv_f(cb, 0x10u)) && p.y < uint(cbv_f(cb, 0x14u));
    if (idx == 0) wet = 0;
    GroupMemoryBarrierWithGroupSync();
    if (live) {
        precise float2 uv = (float2(p) + 0.5f) * float2(cbv_f(cb, 0x18u), cbv_f(cb, 0x1cu));
        Texture2D<float4> a = ResourceDescriptorHeap[sB_160];
        Texture2D<float4> b = ResourceDescriptorHeap[sB_100];
        float4 x = a.GatherRed(samp_a, uv);
        float4 y = b.GatherRed(samp_a, uv);
        if (!all(x == 0.0f) || !all(y == 0.0f)) InterlockedOr(wet, 1u);
    }
    GroupMemoryBarrierWithGroupSync();
    uint count = wet;
    GroupNodeOutputRecords<Tile> outTiles = ShadeWater.GetGroupNodeOutputRecords(count);
    if (count != 0) {
        if (idx == 0) outTiles.Get().pos = gid.xy;
    } else if (live) {
        // The original stores only these two targets when both gathers are dry.
        RWTexture2D<float4> scatter = ResourceDescriptorHeap[sB_260];
        RWTexture2D<float4> transmit = ResourceDescriptorHeap[sB_240];
        scatter[p] = float4(0,0,0,0);
        transmit[p] = float4(1,1,1,0);
    }
    outTiles.OutputComplete();
}
