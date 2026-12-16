// 7c649c422f6208e4, pixel: the final picture's full-screen pass: one triangle (vertex
// program 7affbd5bbaa830f3, which stays the translation) over the 3840x2160 output, no depth test, no blend.
// What the values mean is not read here; the arithmetic is the translation's, which is the console's.
//
// Interface (matches translation 1:1):
// - b0, space0: UserData (12 dwords: ud[2].x = table A, ud[2].y = table B)
// - t252, space1: descriptor table slot lists; t253, space1: per-slot raw view byte shifts
// - s0..s2, space0: immediate static samplers
// - ISG1: SV_Position (reg 0, noperspective), TEXCOORD0 float4 (reg 1, linear), TEXCOORD1 float (reg 2, linear)
// - OSG1: SV_Target0 float4 (reg 0)
//
// Adapted from xander1421/CNF-Larp-Nvidia-Linux, 8cc996b0, keeping K9's original LUT inputs and log2.
// - Sinks the 178-line `_2153` exposure block (B+0x100 2D Sample + 2x B+0x1c0 1D LUT SampleLevel +
//   log2/exp2/med3) inside the `!_565` branch where `_2153` is exclusively consumed, eliminating 3
//   full-screen/LUT texture fetches and ~180 lines of dead work on the main `_565` filmic 3D-LUT path.
// - Sinks the 4K depth fetch `_748` (B+0x400 SampleLevel 0 + rcp) inside `_565 && b60[0] >= 1` where
//   `_748` is exclusively consumed (0 derivative dependency on SampleLevel 0).
// - Deduplicates the A+0x2a0 2D-array blue-noise Load between the `_565` bloom jitter and the final
//   dither pass, and skips early dither loads when uniform bloom jitter is zero.
// - Replaces all HLSL 2021 short-circuit `?:`/`||` legacy-mul, max-neg0, max-zero, sign, and med3
//   sequences with branchless `select`/`|` helpers (collapsing ~95 spurious conditional branches) and
//   folds the 12-branch 3-channel 1D-LUT curve into a 3-line helper sharing one Texture1D handle.
// - Coalesces B+0x60's 10 scalar loads into 2x Load4 + Load2, sinks TEXCOORD1/dither/tabB/r510.w/_2181
//   loads past the tonemapper to shrink peak VGPR live ranges, precomputes `_3881` into 1 VGPR, and
//   removes dead `gl_FragCoord.w` rcp.

cbuffer UserData : register(b0, space0) { uint4 ud[3]; };   // ud[2].x table A (dword 8), .y table B (dword 9)

ByteAddressBuffer _9 : register(t252, space1);    // the tables' lists of view slots
ByteAddressBuffer _10 : register(t253, space1);   // per slot, the raw view's shift

SamplerState _12 : register(s0, space0);
SamplerState _13 : register(s1, space0);
SamplerState _14 : register(s2, space0);

ByteAddressBuffer heap_bab(uint i) { ByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
#define CB4(off) asfloat(cb.Load4(min(cb_base + (off##u), 2147483584u)))
#define CB1(off) asfloat(cb.Load(min(cb_base + (off##u), 2147483584u)))
Texture2D<float4> heap_tex2d(uint i) { Texture2D<float4> r = ResourceDescriptorHeap[i]; return r; }
Buffer<float4> heap_buf(uint i) { Buffer<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture1D<float4> heap_tex1d(uint i) { Texture1D<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture3D<float4> heap_tex3d(uint i) { Texture3D<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture2DArray<float4> heap_tex2darr(uint i) { Texture2DArray<float4> r = ResourceDescriptorHeap[i]; return r; }

// Branchless exact console primitives (0-ULP, preserves -0/+0 and NaN semantics without CFG branches).
float mul_leg(float a, float b)
{
    precise float p = a * b;
    return select((a == 0.0f) | (b == 0.0f), 0.0f, p);
}

float3 mul_leg3(float3 a, float3 b)
{
    precise float3 p = a * b;
    return select((a == 0.0f) | (b == 0.0f), 0.0f, p);
}

float3 mul_leg3s(float s, float3 v)
{
    precise float3 p = s * v;
    return select((s == 0.0f) | (v == 0.0f), 0.0f, p);
}

float3 max_neg0_3(float a, float3 b)
{
    uint ua = asuint(a);
    uint3 ub = asuint(b);
    return select(((ua | ub) & 2147483647u) == 0u, asfloat(ua & ub), max(a, b));
}

float max_zero(float x) { return select(x > 0.0f, x, 0.0f); }
float3 max_zero3(float3 x) { return select(x > 0.0f, x, 0.0f); }

float sign_nonzero(float x)
{
    return select((0.0f < x) | (0.0f > x), asfloat(1065353216u | (2147483648u & asuint(x))), 0.0f);
}

float med3_exact(float a, float b, float c)
{
    bool any_nan = ((asuint(a) & 2147483647u) > 2139095040u)
                 | ((asuint(b) & 2147483647u) > 2139095040u)
                 | ((asuint(c) & 2147483647u) > 2139095040u);
    float mn = min(a, b);
    return select(any_nan, min(mn, c), max(mn, min(max(a, b), c)));
}

float eval_curve_1d(
    float x, float lo, float hi, float yLo, float yHi, float2 slopes,
    float scale, float bias, Texture1D<float4> lut)
{
    if (lo > x)
    {
        precise float d = x - lo;
        return mad(slopes.x, d, yLo);
    }
    if (hi < x)
    {
        precise float d = x - hi;
        return mad(slopes.y, d, yHi);
    }
    return lut.SampleLevel(_13, mad(scale, x, bias), 0.0f).x;
}

struct SPIRV_Cross_Input
{
    float4 gl_FragCoord : SV_Position;
    float4 TEXCOORD : TEXCOORD0;
    float TEXCOORD_1 : TEXCOORD1;
};

struct SPIRV_Cross_Output
{
    float4 SV_Target : SV_Target0;
};

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    const float2 uv = stage_input.TEXCOORD.xy;
    const float tc_z = stage_input.TEXCOORD.z;
    const uint4 _498 = ud[2];
    const uint _515 = _498.x;
    const uint _499 = _498.y;

    // Coalesce contiguous Table B descriptor words (each +32 B console entry = +4 B in _9):
    //   tabB_096: +96 (b60), +128 (tex_b80), +160 (vig_lut1d), +192 (lut3d_2)
    //   tabB_1216: +1216 (scene), +1248 (bloom), +1280 (cb500), +1312 (cb520)
    const uint tb_base = (_499 >> 5u) << 2u;
    const uint ta_base = (_515 >> 5u) << 2u;
    const uint  scene_slot = _9.Load(tb_base + 152u); // +1216 (scene)
    const uint  cb_word    = _9.Load(tb_base + 168u); // +1344 (cb540)
    const bool  cb_hi     = (cb_word >> 31u) != 0u;
    const uint  cb_base   = select(cb_hi, cb_word << 4u, 0u);
    const uint  cb_slot   = min(select(cb_hi, 606783u, cb_word), 999999u);
    ByteAddressBuffer cb = heap_bab(cb_slot);

    const bool _565 = cb.Load(min(cb_base + 1300u, 2147483584u)) != 0u;

    // Issue primary scene color sample early to overlap latency with uniform gradient setup.
    const float3 scene_rgb = heap_tex2d(min(scene_slot, 999999u)).Sample(_13, uv).xyz;

    // Uniform 2D screen-space color gradient endpoints (Table B +0x80 texels (2,0) & (3,0)).
    Texture2D<float4> tex_b80 = heap_tex2d(min(_9.Load(tb_base + 16u), 999999u));
    const float3 t20 = tex_b80.Load(int3(2, 0, 0)).xyz;
    const float3 t30 = tex_b80.Load(int3(3, 0, 0)).xyz;

    const float4 _665 = CB4(656);
    const float4 _685 = CB4(672);
    const float4 _705 = CB4(688);
    const float4 _725 = CB4(704);
    const float4 _838 = CB4(720);
    const float4 _858 = CB4(736);
    const float4 _878 = CB4(752);
    const float4 _898 = CB4(768);
    const float4 _620 = CB4(784);
    const float  _769 = CB1(800);

    // Vertical gradient (uniform endpoints -> 3-channel per-pixel eval).
    const float3 v0 = max_neg0_3(_769, mad(_725.z, t20.x, _665.xyz));
    const float3 v1 = max_neg0_3(_769, mad(_725.w, t20.y, _685.xyz));
    const float3 v2 = max_neg0_3(_769, mad(_838.x, t20.z, _705.xyz));
    precise float3 v_mid_sum = v2 + v0;
    const float3 v_mid = mad(_620.z, mad(v_mid_sum, 0.5f, -v1), v1);
    precise float3 v_lo_d = v_mid - v0;
    precise float3 v_hi_d = v2 - v_mid;

    precise float _29 = uv.y - _685.w;
    const float _737 = saturate(_29);
    precise float _31 = saturate(mul_leg(_725.x, _737)) - _705.w;
    const float _744 = saturate(_31);
    precise float _36 = _665.w + saturate(mul_leg(_725.y, uv.y));
    const float _789 = saturate(_36);
    const float3 v_lo = mad(v_lo_d, _789, v0);
    precise float3 v_diff = mad(v_hi_d, _744, v_mid) - v_lo;
    const float3 v_grad = mad(v_diff, uv.y, v_lo);

    // Horizontal gradient (uniform endpoints -> 3-channel per-pixel eval).
    const float3 h0 = max_neg0_3(_769, mad(_898.w, t30.x, _838.yzw));
    const float3 h1 = max_neg0_3(_769, mad(_620.x, t30.y, _858.yzw));
    const float3 h2 = max_neg0_3(_769, mad(_620.y, t30.z, _878.yzw));
    precise float3 h_mid_sum = h2 + h0;
    const float3 h_mid = mad(_620.w, mad(h_mid_sum, 0.5f, -h1), h1);
    precise float3 h_lo_d = h_mid - h0;
    precise float3 h_hi_d = h2 - h_mid;

    precise float _50 = uv.x - _878.x;
    const float _963 = saturate(_50);
    precise float _54 = saturate(mul_leg(_898.y, _963)) - _898.x;
    const float _972 = saturate(_54);
    precise float _56 = _858.x + saturate(mul_leg(_898.z, uv.x));
    const float _983 = saturate(_56);
    const float3 h_lo = mad(h_lo_d, _983, h0);
    precise float3 h_diff = mad(h_hi_d, _972, h_mid) - h_lo;
    const float3 h_grad = mad(h_diff, uv.x, h_lo);

    float3 col = mul_leg3(mul_leg3(v_grad, scene_rgb), h_grad);

    // Shared falloff for blend overlay (0x26c) and tint (0x260).
    const float  _2185 = CB1(620);
    float falloff = 0.0f;
    [branch]
    if (asuint(_2185) != 0u)
    {
        const float4 _1228 = CB4(592);
        const float4 _1248 = CB4(624);
        const float4 _1262 = CB4(640);
        precise float _78 = uv.x - _1228.x;
        precise float _79 = uv.y - _1228.y;
        const float _1272 = mad(_1248.w, _79, mul_leg(_1248.z, _78));
        const float _1273 = mad(_1248.y, _79, mul_leg(_1248.x, _78));
        const float _1277 = mul_leg(_1228.w, _1272);
        const float _1281 = mul_leg(_1228.z, _1273);
        const float _1283 = mad(_1281, _1281, mad(_1277, _1277, -_1262.x));
        const float _1293 = max_zero(mul_leg(_1262.w, _1283));
        float _1330;
        if (1.0f > _1293)
        {
            precise float _86 = (-10.0f) * _1293;
            precise float _87 = 1.0f - exp2(_86);
            _1330 = _87;
        }
        else
        {
            precise float _88 = (-2.0f) + _1293;
            precise float _89 = (-1.0f) + _1293;
            precise float _90 = 10.0f * _88;
            precise float _91 = 0.9980499744415283203125f + select(0.0f < _89, exp2(_90), 0.0f);
            _1330 = _91;
        }
        falloff = mul_leg(_2185, _1330);
    }

    const float2 _1094 = CB4(80).xy;
    [branch]
    if (asuint(_1094.x) != 0u)
    {
        const float _1356 = saturate(mad(saturate(falloff), _1094.y, _1094.x));
        const float3 _1359 = heap_tex2d(min(_9.Load(tb_base + 144u), 999999u)).Sample(_13, uv).xyz;
        precise float3 d = _1359 - col;
        col = mad(d, _1356, col);
    }

    // Exposure scale from Table A +0x80 + pre-tonemap luma.
    const uint _1377 = _9.Load(ta_base + 16u);
    const float _1392 = asfloat(heap_bab(min(_1377, 999999u)).Load(_10.Load(min(_1377, 2097151u) << 2u)));
    float3 exp_col = mul_leg3s(_1392, col);
    precise float _99 = 0.7153999805450439453125f * exp_col.y;
    const float _1412 = mad(0.07209999859333038330078125f, exp_col.z, mad(0.2125000059604644775390625f, exp_col.x, _99));

    // Precompute scotopic blend weight into 1 VGPR instead of holding _101 + _102 across tonemapping.
    precise float _100 = 0.039999999105930328369140625f + _1412;
    precise float _101 = 1.0f / _100;
    precise float _102 = 0.039999999105930328369140625f * _101;
    const float2 _3830 = CB4(1120).xy;
    const float _3881 = saturate(mad(select(_101 == 0.0f, 0.0f, _102), _3830.x, _3830.y));

    float3 tinted = exp_col;
    if (asuint(_2185) != 0u)
    {
        const float3 _2181_xyz = CB4(608).xyz;
        tinted = mad(mad(_2181_xyz, exp_col, -exp_col), falloff, exp_col);
    }

    float cached_dither0 = 0.0f;
    bool has_cached_dither0 = false;

    float3 mapped;
    [branch]
    if (_565)
    {
        const float4 r500 = CB4(1280);
        const bool use_curve = asuint(r500.x) != 0u;

        // Optional local exposure / bilateral grid (0x3c0).
        float local_exp = 1.0f;
        const float4 _2503 = CB4(960);
        [branch]
        if (asuint(_2503.x) != 0u)
        {
            const float2 t40_yz = tex_b80.Load(int3(4, 0, 0)).yz;
            precise float _160 = 9.9999999392252902907785028219223e-09f + t40_yz.x;
            precise float _161 = 9.9999999392252902907785028219223e-09f + t40_yz.y;
            const float _2517 = log2(_160);
            precise float _162 = log2(_161) - _2517;
            precise float _166 = 1.0f / max(9.9999999392252902907785028219223e-09f, _162);

            const float _2515 = log2(tc_z);
            precise float _159 = 9.9999999392252902907785028219223e-09f + _1412;
            const float _2516 = log2(_159);
            precise float _163 = _2516 - _2517;
            precise float _164 = _2515 + _2516;
            precise float _165 = 0.96875f * _163;
            const float2 _2532 = heap_tex3d(min(_9.Load(tb_base + 148u), 999999u)).Sample(_13, float3(uv, mad(_165, _166, 0.015625f))).xy;
            const float _2538 = heap_tex2d(min(_9.Load(tb_base + 116u), 999999u)).Sample(_13, uv).x;
            precise float _167 = 1.0f / _2532.y;
            const float _2547 = select(0.001000000047497451305389404296875f > _2532.y, _2538, mul_leg(_2532.x, _167));
            precise float _169 = _2538 - _2547;
            precise float _170 = _2547 + _2515;
            precise float _171 = (-2.4739310741424560546875f) - _164;
            const float _2548 = mad(CB1(976), _169, _170);
            precise float _172 = 2.4739310741424560546875f + _2548;
            precise float _173 = _164 - _2548;
            local_exp = exp2(mad(select(0.0f < _172, _2503.z, _2503.y), _172, mad(_2503.w, _173, _171)));
        }

        const float2 _2604 = CB4(64).xy;
        const float4 r520 = CB4(1312);
        const uint3 tabB_1248 = _9.Load3(tb_base + 156u); // +1248 (bloom), +1280 (cb500), +1312 (cb520)
        const uint _2653 = tabB_1248.z; // B +1312
        const bool _2655 = (_2653 >> 31u) != 0u;
        const uint _2659 = min(select(_2655, 606783u, _2653), 999999u);
        const uint _2663 = min(select(_2655, _2653 << 4u, 0u) + 64u, 2147483584u) & ~3u;
        const float2 _2670 = asfloat(heap_bab(_2659).Load2(_2663));
        const float jitter_x = mul_leg(_2670.x, _2604.y);
        const float jitter_y = mul_leg(_2670.y, _2604.y);

        float2 bloom_uv = uv;
        if ((jitter_x != 0.0f) | (jitter_y != 0.0f))
        {
            const uint _2561 = _9.Load(ta_base + 24u);
            const uint _2673 = heap_bab(min(_2561, 999999u)).Load(1520u + _10.Load(min(_2561, 2097151u) << 2u)) & 31u;
            Texture2DArray<float4> dither_tex = heap_tex2darr(min(_9.Load(ta_base + 84u), 999999u));
            const uint2 dither_xy = uint2(stage_input.gl_FragCoord.xy) & 63u;
            if (jitter_x != 0.0f)
            {
                cached_dither0 = mad(dither_tex.Load(int4(dither_xy.x, dither_xy.y, _2673, 0)).x, 2.0f, -1.0f);
                has_cached_dither0 = true;
                bloom_uv.x = mad(jitter_x, cached_dither0, uv.x);
            }
            if (jitter_y != 0.0f)
            {
                const float dither1 = mad(dither_tex.Load(int4(dither_xy.y, dither_xy.x, _2673, 0)).x, 2.0f, -1.0f);
                bloom_uv.y = mad(jitter_y, dither1, uv.y);
            }
        }
        const float3 _2707 = heap_tex2d(min(tabB_1248.x, 999999u)).Sample(_14, bloom_uv).xyz;
        const float3 combined = mad(_2604.x, mul_leg3s(_1392, _2707), mul_leg3s(local_exp, tinted));
        float3 hdr_rgb = max_zero3(mul_leg3s(tc_z, combined));

        [branch]
        if (asuint(r520.y) != 0u)
        {
            const float p_exp = CB1(1308);
            const float p_scale = r520.x;
            precise float inv_scale = 1.0f / p_scale;
            const float3 l = log2(mul_leg3s(inv_scale, hdr_rgb));
            const float3 e = exp2(mul_leg3s(p_exp, l));
            hdr_rgb = mul_leg3s(p_scale, e);
        }

        [branch]
        if (use_curve)
        {
            const float4 _2854 = CB4(1328);
            const float2 r540 = CB4(1344).xy;
            Texture1D<float4> lut2c0 = heap_tex1d(min(_9.Load(tb_base + 88u), 999999u));
            hdr_rgb.x = eval_curve_1d(hdr_rgb.x, _2854.x, _2854.y, _2854.z, _2854.w, r540, r500.y, r500.z, lut2c0);
            hdr_rgb.y = eval_curve_1d(hdr_rgb.y, _2854.x, _2854.y, _2854.z, _2854.w, r540, r500.y, r500.z, lut2c0);
            hdr_rgb.z = eval_curve_1d(hdr_rgb.z, _2854.x, _2854.y, _2854.z, _2854.w, r540, r500.y, r500.z, lut2c0);
        }

        precise float _201 = 0.00310505204834043979644775390625f + hdr_rgb.x;
        precise float _202 = 0.00310505204834043979644775390625f + hdr_rgb.z;
        precise float _203 = 0.00310505204834043979644775390625f + hdr_rgb.y;

        float3 lut_rgb = heap_tex3d(min(_9.Load(tb_base + 72u), 999999u)).SampleLevel(
            _13,
            float3(
                mad(0.069264076650142669677734375f, log2(_201), 0.5922052860260009765625f),
                mad(0.069264076650142669677734375f, log2(_203), 0.5922052860260009765625f),
                mad(0.069264076650142669677734375f, log2(_202), 0.5922052860260009765625f)),
            0.0f).xyz;

        // Optional depth-graded secondary 3D LUTs (Table B +0x60; coalesced loads + sunk depth fetch _748).
        const uint _3100 = _9.Load(tb_base + 12u);
        ByteAddressBuffer b60 = heap_bab(min(_3100, 999999u));
        const uint _3207 = _10.Load(min(_3100, 2097151u) << 2u);
        [branch]
        if (int(b60.Load(_3207)) >= 1)
        {
            // Sunk 4K depth fetch (B+0x400, SampleLevel 0): skipped entirely when b60[0] < 1 or !_565.
            const float4 _647 = CB4(0);
            precise float _28 = _647.w + 1.0f;
            precise float _32 = _28 - heap_tex2d(min(_9.Load(tb_base + 128u), 999999u)).SampleLevel(_12, uv, 0.0f).x;
            precise float _33 = 1.0f / _32;
            const float _748 = mul_leg(_647.z, _33);

            const float4 b60_16 = asfloat(b60.Load4(16u + _3207)); // 16, 20, 24, 28
            const float4 b60_32 = asfloat(b60.Load4(32u + _3207)); // 32, 36, 40, 44
            const float2 b60_48 = asfloat(b60.Load2(48u + _3207)); // 48, 52

            const float3 _3189 = heap_tex3d(min(_9.Load(tb_base + 96u), 999999u)).SampleLevel(
                _13, mad(0.96969699859619140625f, lut_rgb, 0.01515151560306549072265625f), 0.0f).xyz;

            precise float _204 = _748 - b60_16.x;
            precise float _205 = _748 - b60_16.z;
            precise float _209 = mul_leg(-b60_16.w, _205) + 1.0f;
            precise float _210 = select(b60_16.z > _748, saturate(mul_leg(_204, b60_16.y)), saturate(_209)) + b60_32.x;
            const float _3304 = saturate(_210);
            precise float3 d1 = _3189 - lut_rgb;
            const float3 mid_lut = mad(d1, _3304, lut_rgb);

            const float3 _3316 = heap_tex2d(min(_9.Load(tb_base + 140u), 999999u)).Sample(_13, uv).xyz;
            const float3 _3331 = heap_tex3d(min(_9.Load(tb_base + 24u), 999999u)).SampleLevel(
                _13, mad(0.96969699859619140625f, mid_lut, 0.01515151560306549072265625f), 0.0f).xyz;

            precise float _211 = _748 - b60_32.y;
            precise float _216 = _748 - b60_32.w;
            precise float _219 = mul_leg(-b60_48.x, _216) + 1.0f;
            precise float _220 = select(b60_32.w > _748, saturate(mul_leg(_211, b60_32.z)), saturate(_219)) + b60_48.y;
            const float _3337 = saturate(_220);

            const float _3341 = mad(0.072200000286102294921875f, _3316.z, mad(0.2125999927520751953125f, _3316.x, mul_leg(0.715200006961822509765625f, _3316.y)));
            precise float3 d2 = _3331 - mid_lut;
            lut_rgb = mad(mul_leg3s(_3337, d2), _3341, mid_lut);
        }

        // Final output 3D LUT (Table B +0x3e0).
        precise float3 shifted = (-0.4183773100376129150390625f) + lut_rgb;
        precise float _231 = 1.0f / r520.z;
        precise float _235 = r520.z + (-1.0f);
        const float _3374 = mul_leg(_235, _231);
        const float _3376 = select(_231 == 0.0f, 0.0f, 0.5f * _231);
        precise float3 e14 = 14.0f * shifted;
        const float3 lut_coord = mad(_3374, mad(0.071428574621677398681640625f, log2(mad(0.180000007152557373046875f, exp2(e14), 1.0000000116860974230803549289703e-07f)), 0.59508669376373291015625f), _3376);
        mapped = heap_tex3d(min(_9.Load(tb_base + 124u), 999999u)).SampleLevel(_13, lut_coord, 0.0f).xyz;
    }
    else
    {
        // Legacy SDR tonemap path: sunk `_2153` exposure calculation (skipped completely when `_565`).
        const uint2 tabB_000 = _9.Load2(tb_base); // +0 (exp_buf), +32 (curve_buf)
        const bool _738 = cb.Load(min(cb_base + 1040u, 2147483584u)) != 0u;
        float2 exp_w;
        if (_738)
        {
            exp_w = heap_buf(min(tabB_000.x, 999999u)).Load(0u).xy;
        }
        else
        {
            exp_w = CB4(992).zw;
        }
        const float _1459 = saturate(exp_w.x);
        const float _1504 = saturate(exp_w.y);

        float _2354;
        [branch]
        if ((asuint(_1504) | asuint(_1459)) == 0u)
        {
            _2354 = tc_z;
        }
        else
        {
            float4 r400 = 0.0f;
            float4 r380 = 0.0f;
            float  r390 = 0.0f;
            uint   t1c0 = 0u;
            if (_738)
            {
                r400 = CB4(1024);
                if (asuint(r400.w) == 0u)
                {
                    t1c0 = min(_9.Load(tb_base + 56u), 999999u);
                }
            }
            else
            {
                r380 = CB4(896);
                r390 = CB1(912);
            }
            const float3 _1532 = heap_tex2d(min(_9.Load(tb_base + 32u), 999999u)).Sample(_13, uv).xyz;
            const float3 _1558 = CB4(1072).xyz;
            const float3 s1532 = mul_leg3s(_1392, _1532);
            const float _1575 = mad(0.07209999859333038330078125f, s1532.z, mad(0.2125000059604644775390625f, s1532.x, mul_leg(0.7153999805450439453125f, s1532.y)));
            const float _1590 = med3_exact(_1575, _1558.y, _1558.z);

            const float4 _1695 = CB4(1008);
            const float4 _1860 = CB4(1056);
            float _1872;
            float _2109;
            if (_738)
            {
                precise float _110 = 1.0f / max(9.9999999747524270787835121154785e-07f, _1590);
                const float _1759 = log2(mul_leg(r400.x, _110));
                precise float _122 = 1.0f / max(9.9999999747524270787835121154785e-07f, _1412);
                const float _1987 = log2(mul_leg(r400.x, _122));

                float _1805f;
                float _2082f;
                if (asuint(r400.w) == 0u)
                {
                    Texture1D<float4> lut1c0 = heap_tex1d(t1c0);
                    precise float _112 = _1695.y - _1695.x;
                    precise float _113 = 1.0f / _112;
                    precise float _114 = med3_exact(_1759, _1695.x, _1695.y) - _1695.x;
                    const float _1788 = lut1c0.SampleLevel(_13, mul_leg(_114, _113), 0.0f).x;
                    _1805f = med3_exact(_1788, _1695.z, _1695.w);

                    precise float _126 = med3_exact(_1987, _1695.x, _1695.y) - _1695.x;
                    const float _2065 = lut1c0.SampleLevel(_13, mul_leg(_126, _113), 0.0f).x;
                    _2082f = med3_exact(_2065, _1695.z, _1695.w);
                }
                else
                {
                    _1805f = r400.z;
                    _2082f = r400.z;
                }
                _1872 = mad(r400.y, _1805f, _1759);
                _2109 = mad(r400.y, _2082f, _1987);
            }
            else
            {
                precise float _107 = r380.w + _1590;
                const float _1631 = log2(_107);
                precise float _108 = r380.z + mad(r390, _1590, -10.0f);
                _1872 = mad(r380.y, mul_leg(0.693147182464599609375f, _1631), _108);

                precise float _119 = r380.w + _1412;
                const float _1951 = log2(_119);
                precise float _121 = r380.z + mad(r390, _1412, -10.0f);
                _2109 = mad(r380.y, mul_leg(0.693147182464599609375f, _1951), _121);
            }

            const float _1886 = med3_exact(_1872, _1860.x, _1860.y);
            precise float _117 = _1860.z + mad(mul_leg(_1860.w, abs(_1886)), sign_nonzero(_1886), _1886);
            const float tc_1 = stage_input.TEXCOORD_1;
            precise float _118 = med3_exact(_117, _1860.x, _1860.y) - tc_1;
            const float _1912 = mad(_1459, _118, tc_1);

            const float _2119 = med3_exact(_2109, _1860.x, _1860.y);
            precise float _129 = _1860.z + mad(mul_leg(_1860.w, abs(_2119)), sign_nonzero(_2119), _2119);
            precise float _130 = med3_exact(_129, _1860.x, _1860.y) - _1912;
            _2354 = exp2(mad(_1504, _130, _1912));
        }

        Buffer<float4> curve_buf = heap_buf(min(tabB_000.y, 999999u));
        const float3 _2349 = curve_buf.Load(0u).xyz;
        const float4 _2371 = curve_buf.Load(1u);
        const float3 x = max_zero3(mul_leg3s(_2354, tinted));
        precise float3 inv_den = 1.0f / mad(mad(x, _2349.x, _2349.y), x, _2371.z);
        const float3 curved = mad(mad(mad(x, _2349.x, _2371.x), x, _2371.y), inv_den, -_2371.w);
        mapped = saturate(mul_leg3s(_2349.z, curved));
    }

    // Vignette / color mask (0x220).
    const float4 _3442 = CB4(544);
    float3 vig_rgb = mapped;
    [branch]
    if (asuint(_3442.w) != 0u)
    {
        const float4 _3482 = CB4(528);
        const float4 _3502 = CB4(560);
        const float4 _3519 = CB4(576);
        precise float _238 = uv.x - _3482.x;
        precise float _239 = uv.y - _3482.y;
        const float _3542 = mad(_3502.w, _239, mul_leg(_3502.z, _238));
        const float _3543 = mad(_3502.y, _239, mul_leg(_3502.x, _238));
        const float _3547 = mul_leg(_3482.w, _3542);
        const float _3551 = mul_leg(_3482.z, _3543);
        const float _3553 = mad(_3551, _3551, mad(_3547, _3547, -_3519.x));
        const float _3561 = heap_tex1d(min(_9.Load(tb_base + 20u), 999999u)).Sample(_13, saturate(mul_leg(_3553, _3519.w))).w;
        const float _3567 = mul_leg(_3442.w, _3561);
        const float _3521 = _3519.z;
        const bool _3563 = _3521 > 1.0f;

        [branch]
        if (_3563)
        {
            precise float3 inv_m = 1.0f / (_3521 + mapped);
            const float3 comp = mul_leg3(mapped, inv_m);
            precise float3 d = clamp(_3442.xyz, 0.0f, 0.5f) - comp;
            const float3 blended = mad(d, _3567, comp);
            precise float3 one_m = 1.0f - blended;
            const float3 num = mul_leg3s(_3521, blended);
            precise float3 inv_om = 1.0f / max(9.9999999747524270787835121154785e-07f, one_m);
            vig_rgb = mul_leg3(num, inv_om);
        }
        else
        {
            precise float3 d = _3442.xyz - mapped;
            vig_rgb = mad(d, _3567, mapped);
        }
    }

    // Open constant view at Table B +0x500 once (serves sRGB OETF when !_565 and final saturate flag).
    const uint _4012 = _9.Load(tb_base + 160u); // B +1280
    const bool _4014 = (_4012 >> 31u) != 0u;
    const uint _4016 = select(_4014, _4012 << 4u, 0u);
    ByteAddressBuffer cb500 = heap_bab(min(select(_4014, 606783u, _4012), 999999u));

    float3 oetf_rgb = vig_rgb;
    [branch]
    if (!_565)
    {
        const float  _3720 = asfloat(cb500.Load(min(_4016 + 44u, 2147483584u)));
        const float3 _3733 = asfloat(cb500.Load3(min(_4016 + 48u, 2147483584u)));
        const float3 lin_part = mul_leg3s(_3720, vig_rgb);
        const float3 pow_part = mad(exp2(mul_leg3s(_3733.x, log2(vig_rgb))), _3733.y, -_3733.z);
        oetf_rgb = select(0.003130800090730190277099609375f > vig_rgb, lin_part, pow_part);
    }

    // Scotopic / rod desaturation (0x450 / 0x460).
    precise float _278 = 0.514900028705596923828125f * oetf_rgb.x;
    precise float _279 = 0.265399992465972900390625f * oetf_rgb.x;
    precise float _280 = 0.02480000071227550506591796875f * oetf_rgb.x;
    const float _3859 = mad(0.1606999933719635009765625f, oetf_rgb.z, mad(0.324400007724761962890625f, oetf_rgb.y, _278));
    const float _3861 = mad(0.06419999897480010986328125f, oetf_rgb.z, mad(0.67040002346038818359375f, oetf_rgb.y, _279));
    const float _3863 = mad(0.85039997100830078125f, oetf_rgb.z, mad(0.1247999966144561767578125f, oetf_rgb.y, _280));
    const float _3875 = max_zero(_3861);
    precise float _281 = 1.0f / max(0.00999999977648258209228515625f, _3859);
    precise float _282 = max_zero(_3863) + _3875;
    const float _3884 = mad(mad(_282, _281, 1.0f), 1.33000004291534423828125f, -1.67999994754791259765625f);
    const float4 _3816 = CB4(1104);
    const float _3892 = mul_leg(_3816.w, mul_leg(_3884, _3875));
    float3 out_rgb = mad(mad(_3892, _3816.xyz, -oetf_rgb), _3881, oetf_rgb);

    // Optional lens / screen overlay (0x480 / 0x490).
    const float4 _3852 = CB4(1152);
    [branch]
    if (asuint(_3852.w) != 0u)
    {
        const float4 _3932 = CB4(1168);
        precise float _288 = 0.5f - _3852.y;
        precise float _289 = 0.5f - _3852.x;
        precise float _290 = _3932.y - _3932.x;
        precise float _291 = _3932.z - _3932.w;
        precise float _292 = (-0.5f) + uv.x;
        precise float _293 = (-0.5f) + uv.y;
        precise float _294 = 1.0f / mad(_290, uv.x, _3932.x);
        precise float _297 = 1.0f / mad(_291, uv.y, _3932.w);
        const float3 _3962 = heap_tex2d(min(_9.Load(tb_base + 132u), 999999u)).Sample(
            _13, float2(mad(mul_leg(_3852.z, _292), _297, _289), mad(mul_leg(_3852.z, _293), _294, _288))).xyz;
        precise float3 d = _3962 - out_rgb;
        out_rgb = mad(_3852.w, d, out_rgb);
    }

    // Output luma, blue-noise dither (reusing cached sample from bloom when available), and optional saturate.
    const float3 _4053 = CB4(384).xyz;
    const float luma = mad(0.07209999859333038330078125f, out_rgb.z, mad(0.2125000059604644775390625f, out_rgb.x, mul_leg(0.7153999805450439453125f, out_rgb.y)));
    const bool _4076 = cb500.Load(min(_4016 + 12u, 2147483584u)) == 0u;
    float _4077 = cached_dither0;
    if (!has_cached_dither0)
    {
        const uint _2561 = _9.Load(ta_base + 24u);
        const uint _2673 = heap_bab(min(_2561, 999999u)).Load(1520u + _10.Load(min(_2561, 2097151u) << 2u)) & 31u;
        Texture2DArray<float4> dither_tex = heap_tex2darr(min(_9.Load(ta_base + 84u), 999999u));
        const uint2 dither_xy = uint2(stage_input.gl_FragCoord.xy) & 63u;
        _4077 = mad(dither_tex.Load(int4(dither_xy.x, dither_xy.y, _2673, 0)).x, 2.0f, -1.0f);
    }

    SPIRV_Cross_Output stage_output;
    [branch]
    if (_4076)
    {
        stage_output.SV_Target = saturate(float4(mad(_4053, _4077, out_rgb), luma));
    }
    else
    {
        precise float _302 = 1.0f - abs(_4077);
        precise float _303 = 1.0f - sqrt(_302);
        const float tri_noise = mul_leg(_303, sign_nonzero(_4077));
        stage_output.SV_Target = float4(mad(_4053, tri_noise, out_rgb), luma);
    }
    return stage_output;
}
