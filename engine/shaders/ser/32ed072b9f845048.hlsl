uint K9Octant(float3 dir)
{
    uint3 bits = asuint(dir) >> 31u;
    return bits.x | (bits.y << 1u) | (bits.z << 2u);
}
ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);
cbuffer _36_38 : register(b0, space0)
{
    float4 _38_m0[3] : packoffset(c0);
};


uniform RaytracingAccelerationStructure _32 : register(t248, space1);


Buffer<float4> heap_Buffer_float4(uint i) { Buffer<float4> r = ResourceDescriptorHeap[NonUniformResourceIndex(i)]; return r; }
ByteAddressBuffer heap_ByteAddressBuffer(uint i) { ByteAddressBuffer r = ResourceDescriptorHeap[NonUniformResourceIndex(i)]; return r; }
RWByteAddressBuffer heap_RWByteAddressBuffer(uint i) { RWByteAddressBuffer r = ResourceDescriptorHeap[NonUniformResourceIndex(i)]; return r; }

static uint3 gl_WorkGroupID;
static uint gl_LocalInvocationIndex;


static RayQuery<RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_CULL_BACK_FACING_TRIANGLES> _241;

uint spvPackHalf2x16(float2 value)
{
    uint2 Packed = f32tof16(value);
    return Packed.x | (Packed.y << 16);
}

float2 spvUnpackHalf2x16(uint value)
{
    return f16tof32(uint2(value & 0xffff, value >> 16));
}

void comp_main()
{
    uint4 _51 = asuint(_38_m0[1u]);
    uint _56 = 0u;
    uint _64 = _51.y;
    uint _67 = ((gl_WorkGroupID.x + _51.z) << 5u) + (((_56 & 4294967264u) + gl_LocalInvocationIndex) % 32u);
    uint _264;
    if (0u != (asuint(heap_Buffer_float4(min(asuint(asfloat(table_lists.Load<uint>((min(((_64 >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 999999u)).Load(min((_67 >> 5u), 134217727u)).x) & (1u << (_67 & 31u))))
    {
        uint _108 = min((((_51.x + 160u) >> 5u) << 2u), 2147483584u);
        uint _113 = asuint(asfloat(table_lists.Load<uint>((_108 >> 2u) * 4 + 0)));
        uint _114 = min(_113, 999999u);
        uint _125 = asuint(asfloat(view_shifts.Load<uint>((min((min(_113, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
        uint _126 = _67 * 512u;
        uint _128 = _126 + _125;
        uint _132 = min(((_128 < _125) ? _126 : _128), 2147483584u) >> 2u;
        float4 _145 = asfloat(uint4(heap_ByteAddressBuffer(_114).Load<uint>(_132 * 4 + 0), heap_ByteAddressBuffer(_114).Load<uint>((_132 + 1u) * 4 + 0), heap_ByteAddressBuffer(_114).Load<uint>((_132 + 2u) * 4 + 0), heap_ByteAddressBuffer(_114).Load<uint>((_132 + 3u) * 4 + 0)));
        float _146 = _145.x;
        float _147 = _145.y;
        float _148 = _145.z;
        float2 _156 = spvUnpackHalf2x16((asuint(_145.w) >> 16u) & 65535u);
        float _157 = _156.x;
        uint _159 = _126 + 20u;
        uint _165 = asuint(asfloat(table_lists.Load<uint>((_108 >> 2u) * 4 + 0)));
        uint _173 = asuint(asfloat(view_shifts.Load<uint>((min((min(_165, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
        uint _174 = _159 + _173;
        uint _177 = min(_165, 999999u);
        uint _180 = min(((_174 < _173) ? _159 : _174), 2147483584u) >> 2u;
        float2 _188 = asfloat(uint2(heap_ByteAddressBuffer(_177).Load<uint>(_180 * 4 + 0), heap_ByteAddressBuffer(_177).Load<uint>((_180 + 1u) * 4 + 0)));
        uint _190 = asuint(_188.x);
        float2 _194 = spvUnpackHalf2x16(_190 >> 16u);
        float _195 = _194.x;
        float2 _198 = spvUnpackHalf2x16(_190);
        float _199 = _198.x;
        float2 _201 = spvUnpackHalf2x16(asuint(_188.y));
        float _202 = _201.x;
        float _204 = rsqrt(mad(_202, _202, mad(_199, _199, mad(_195, _195, 0.0f))));
        float _205 = mad(_204, _199, 0.0f);
        float _206 = mad(_204, _195, 0.0f);
        float _207 = mad(_204, _202, 0.0f);
        bool _251;
        float _253;
        if (((((((0.0f <= _157) && (!(isnan(_146) || isnan(_146)))) && (!(isnan(_147) || isnan(_147)))) && (!(isnan(_148) || isnan(_148)))) && (!(isnan(_205) || isnan(_205)))) && (!(isnan(_206) || isnan(_206)))) && (!(isnan(_207) || isnan(_207))))
        {
            RayDesc _1ident = {float3(_146, _147, _148), 0.0f, float3(_205, _206, _207), _157};

            dx::MaybeReorderThread(K9Octant(_1ident.Direction), 3u);
            _241.TraceRayInline(_32, 17u, 213u, _1ident);
            bool _247;
            do
            {
                _247 = _241.Proceed();
            } while (_247);
            uint _248 = _241.CommittedStatus();
            float _250 = _241.CommittedRayT();
            _251 = _248 == 1u;
            _253 = _250;
        }
        else
        {
            _251 = false;
            _253 = 0.0f;
        }
        precise float _259 = 0.039999999105930328369140625f + asfloat(_251 ? asuint(_253) : asuint(_157));
        _264 = (0u != uint(_251)) ? asuint(_259) : 2139095039u;
    }
    else
    {
        _264 = 2139095039u;
    }
    uint _265 = _67 * 8u;
    uint _271 = asuint(asfloat(table_lists.Load<uint>((min((((_64 + 64u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    uint _279 = asuint(asfloat(view_shifts.Load<uint>((min((min(_271, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    uint _280 = _265 + _279;
    uint _283 = min(_271, 999999u);
    heap_RWByteAddressBuffer(_283).Store<uint>((min(((_280 < _279) ? _265 : _280), 2147483584u) >> 2u) * 4 + 0, _264);
}

[shader("raygeneration")]
void K9RayGen()
{
    uint3 id = DispatchRaysIndex();
    gl_WorkGroupID = uint3(id.x >> 5, id.y, id.z);
    gl_LocalInvocationIndex = id.x & 31u;
    comp_main();
}
