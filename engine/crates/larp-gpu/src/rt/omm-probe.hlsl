// dxc -T cs_6_9 -E main -O3 -Qstrip_debug -Qstrip_reflect -Fo omm-probe.dxil omm-probe.hlsl
RaytracingAccelerationStructure scene : register(t0);
RWStructuredBuffer<uint> result : register(u0);

[numthreads(32, 1, 1)]
void main(uint3 p : SV_DispatchThreadID) {
    float2 uv = (float2(p.xy) + 0.25) / 32.0;
    RayDesc ray = { float3(uv.x + p.z * 2, uv.y, -1), 0, float3(0, 0, 1), 2 };
    RayQuery<RAY_FLAG_NONE, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> q;
    q.TraceRayInline(scene, 0, 255, ray);
    uint candidate = 0;
    while (q.Proceed()) {
        float2 b = q.CandidateTriangleBarycentrics();
        float3 weights = float3(1 - b.x - b.y, b.xy);
        uint prim = q.CandidatePrimitiveIndex();
        float weight = weights[prim % 3];
        float alpha = prim < 3 ? 220 * (1 - weight) : 255 * weight;
        candidate = 2;
        if (alpha >= 120)
            q.CommitNonOpaqueTriangleHit();
    }
    result[p.x + 32 * p.y + 1024 * p.z] = candidate | uint(q.CommittedStatus() == COMMITTED_TRIANGLE_HIT);
}
