//! DXR 1.2 static cutouts. A linked BLAS must only be read by opt-in
//! shaders with identical alpha semantics. Never publish it in the shared
//! title address table: force-opaque rays cannot undo a transparent OMM.
use super::*;
use crate::hostmem::Pool::RayTracing;

// windows 0.62 has the original union sizes but lacks these DXR 1.2 members.
// Windows SDK 10.0.26100 d3d12.h, D3D12_RAYTRACING_OPACITY_MICROMAP_*.
const ARRAY: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE(2);
const OMM_TRIANGLES: D3D12_RAYTRACING_GEOMETRY_TYPE = D3D12_RAYTRACING_GEOMETRY_TYPE(2);
const OC1_4_STATE: u32 = 2;

#[repr(C)]
struct Histogram {
    count: u32,
    level: u32,
    format: u32,
}
#[repr(C)]
struct ArrayDesc {
    entries: u32,
    histogram: *const Histogram,
    input: u64,
    descs: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE,
}
#[repr(C)]
struct Link {
    indices: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE,
    format: DXGI_FORMAT,
    base: u32,
    array: u64,
}
const _: () = {
    assert!(size_of::<Histogram>() == 12 && size_of::<ArrayDesc>() == 40);
    assert!(size_of::<Link>() == 32 && size_of::<D3D12_RAYTRACING_GEOMETRY_DESC>() == 56);
};

/// One subdivision in OC1 order. For linear alpha the extrema lie on the
/// corners. Keep doubled values to avoid rounding at shared midpoints and
/// leave a full alpha unit around the threshold for interpolation error.
fn bake([w, u, v]: [u8; 3], cutoff: u8) -> u8 {
    let [w, u, v] = [w, u, v].map(i32::from);
    let half = [w + u, u + v, v + w];
    let cells = [
        [2 * w, half[0], half[2]],
        half,
        [2 * u, half[0], half[1]],
        [2 * v, half[1], half[2]],
    ];
    let edge = 2 * i32::from(cutoff);
    let mut bits = 0;
    for (i, a) in cells.into_iter().enumerate() {
        let state = if a.iter().all(|&a| a < edge - 2) {
            0 // transparent
        } else if a.iter().all(|&a| a > edge + 2) {
            1 // opaque
        } else {
            3 // unknown, run the normal shader
        };
        bits |= state << (2 * i);
    }
    bits
}

fn upload(data: &[u8]) -> Option<ID3D12Resource> {
    let (buffer, dst) = host()?.upload_buffer(RayTracing, data.len() as u64)?;
    // SAFETY: fresh upload mapping of exactly this length.
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len()) };
    Some(buffer)
}

fn address(b: &ID3D12Resource) -> u64 {
    // SAFETY: all resources used here are live D3D12 buffers.
    unsafe { b.GetGPUVirtualAddress() }
}

fn build(
    device: &ID3D12Device5,
    list: &HostList,
    inputs: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
) -> Option<ID3D12Resource> {
    let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: descriptors in the caller live through both D3D calls.
    unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info) };
    if info.ResultDataMaxSizeInBytes == 0 {
        return None;
    }
    let target = buffer(info.ResultDataMaxSizeInBytes, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE, "OMM structure")?;
    let scratch = buffer(info.ScratchDataSizeInBytes.max(256), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "OMM scratch")?;
    let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
        DestAccelerationStructureData: address(&target),
        ScratchAccelerationStructureData: address(&scratch),
        Inputs: inputs,
        ..Default::default()
    };
    let l = list.list.cast::<ID3D12GraphicsCommandList4>().ok()?;
    list.keep(&scratch);
    list.keep(&target);
    // SAFETY: prebuild-sized buffers stay live until the list retires.
    unsafe {
        l.BuildRaytracingAccelerationStructure(&desc, None);
        l.ResourceBarrier(&[uav_barrier()]);
    }
    Some(target)
}

/// Both buffers are read in traversal. Keep this pair alive for every
/// referencing TLAS, including lists in flight after a scene transition.
pub(super) struct Cutout {
    pub(super) blas: ID3D12Resource,
    _array: ID3D12Resource,
}

/// For an immutable, non-indexed triangle list with unmodulated linear
/// vertex opacity. Textured, animated or force-opaque consumers must use
/// the original build. The caller owns a separate OMM-aware traversal.
pub(super) fn static_cutout(
    device: &ID3D12Device5,
    list: &HostList,
    vertices: &ID3D12Resource,
    alpha: &[[u8; 3]],
    cutoff: u8,
) -> Option<Cutout> {
    let count = u32::try_from(alpha.len()).ok()?;
    let mut caps = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    // SAFETY: a plain query on the same device as the command list.
    unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, (&raw mut caps).cast(), size_of_val(&caps) as u32).ok()?;
        let desc = vertices.GetDesc();
        if caps.RaytracingTier.0 < 12 || count == 0 || count > (1 << 24)
            || desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER || desc.Width != u64::from(count) * 36 {
            return None;
        }
    }
    let mut bytes = alpha.iter().map(|&a| bake(a, cutoff)).collect::<Vec<_>>();
    if bytes.iter().all(|&b| b == 0xff) {
        return None;
    }
    let offset = bytes.len().next_multiple_of(8);
    bytes.resize(offset, 0);
    bytes.reserve(alpha.len() * 8);
    for i in 0..count {
        bytes.extend_from_slice(&i.to_le_bytes());
        bytes.extend_from_slice(&((OC1_4_STATE << 16) | 1).to_le_bytes());
    }
    let data = upload(&bytes)?;
    let gpu = address(&data);
    if gpu % 128 != 0 {
        return None;
    }
    list.keep(&data);
    let histogram = Histogram { count, level: 1, format: OC1_4_STATE };
    let desc = ArrayDesc {
        entries: 1,
        histogram: &histogram,
        input: gpu,
        descs: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: gpu + offset as u64, StrideInBytes: 8 },
    };
    let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: ARRAY,
        NumDescs: 1,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: (&raw const desc).cast() },
        ..Default::default()
    };
    let array = build(device, list, inputs)?;
    let link = Link {
        indices: Default::default(),
        format: DXGI_FORMAT_UNKNOWN,
        base: 0,
        array: address(&array),
    };
    let triangles = D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
        VertexCount: 3 * count,
        VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
        VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: address(vertices), StrideInBytes: 12 },
        ..Default::default()
    };
    let mut geom = D3D12_RAYTRACING_GEOMETRY_DESC { Type: OMM_TRIANGLES, ..Default::default() };
    // SAFETY: OmmTriangles is the two-pointer union member of the SDK's
    // geometry desc. Both pointers remain valid for prebuild and record.
    unsafe {
        (&raw mut geom.Anonymous).cast::<[*const (); 2]>().write([
            (&raw const triangles).cast(), (&raw const link).cast(),
        ]);
    }
    list.keep(vertices);
    let blas = build(device, list, host_inputs(false, 0, 1, &[geom], 0))?;
    Some(Cutout { blas, _array: array })
}

/// Exercises the same renderer allocation, command and synchronization path
/// as a real static cutout without changing a title BLAS or pipeline.
pub(super) fn probe(device: &ID3D12Device5) -> Option<(usize, usize)> {
    const MASKS: [[u8; 3]; 6] = [
        [0, 220, 220], [220, 0, 220], [220, 220, 0],
        [255, 0, 0], [0, 255, 0], [0, 0, 255],
    ];
    const RAYS: usize = MASKS.len() * 32 * 32;
    const BYTES: u64 = RAYS as u64 * 4;
    let host = host()?;
    let list = host.new_list().ok()?;
    let mut pos = Vec::new();
    for i in 0..MASKS.len() {
        let x = (i * 2) as f32;
        for f in [x, 0., 0., x + 1., 0., 0., x, 1., 0.] {
            pos.extend_from_slice(&f.to_le_bytes());
        }
    }
    let verts = upload(&pos)?;
    let cutout = static_cutout(device, &list, &verts, &MASKS, 120)?;
    let mut instance = [0u8; 64];
    for offset in [0, 20, 40] {
        instance[offset..offset + 4].copy_from_slice(&1f32.to_le_bytes());
    }
    instance[51] = 255;
    instance[56..].copy_from_slice(&address(&cutout.blas).to_le_bytes());
    let instances = upload(&instance)?;
    let tlas = build(device, &list, host_inputs(true, 0, 1, &[], address(&instances)))?;

    let root = crate::host::root_signature_from_params(device, &[
        crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
        crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
    ]).ok()?;
    let code = include_bytes!("omm-probe.dxil");
    // SAFETY: the embedded cs_6_9 shader uses RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS.
    // The root is borrowed until PSO creation returns.
    let pso: ID3D12PipelineState = unsafe {
        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        })
    }.ok()?;
    let out = buffer(BYTES, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "OMM query results")?;
    let read = host.read_back_buffer(RayTracing, BYTES)?;
    // SAFETY: the six dispatch slices index exactly RAYS dwords. All resources
    // and the linked array live until execute has waited for the graphics queue.
    unsafe {
        let l = &list.list;
        l.SetComputeRootSignature(&root);
        l.SetPipelineState(&pso);
        l.SetComputeRootShaderResourceView(0, address(&tlas));
        l.SetComputeRootUnorderedAccessView(1, address(&out));
        l.Dispatch(1, 32, MASKS.len() as u32);
        l.ResourceBarrier(&[transition(&out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        l.CopyBufferRegion(&read, 0, &out, 0, BYTES);
    }
    list.close();
    host.execute(&[&list]);
    let mut ptr = std::ptr::null_mut();
    // SAFETY: completed readback with BYTES bytes, mapped only for this comparison.
    unsafe { read.Map(0, None, Some(&mut ptr)).ok()? };
    let mut mismatches = 0;
    let mut classified = 0;
    // SAFETY: read remains mapped until after the last element is inspected.
    let values = unsafe { std::slice::from_raw_parts(ptr.cast::<u32>(), RAYS) };
    for (ray, &value) in values.iter().enumerate() {
        let x = 4 * (ray % 32) + 1;
        let y = 4 * (ray / 32 % 32) + 1;
        let expected = if x + y < 128 {
            let tri = ray / 1024;
            let weights = [128 - x - y, x, y];
            let alpha = MASKS[tri].iter().zip(weights).map(|(&a, w)| a as usize * w).sum::<usize>();
            classified += usize::from(value & 2 == 0);
            u32::from(alpha >= 120 * 128)
        } else { 0 };
        mismatches += usize::from(value & 1 != expected || value > 3);
    }
    // SAFETY: the CPU did not write to the readback buffer.
    unsafe { read.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 })) };
    tracing::info!(rays = RAYS, classified, mismatches, "DXR 1.2 static opacity micromap probe");
    Some((classified, mismatches))
}

#[cfg(test)]
#[path = "../../../../apps/larp/src/agility.rs"]
mod agility;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniform_and_uncertain_alpha() {
        assert_eq!(bake([0; 3], 120), 0);
        assert_eq!(bake([255; 3], 120), 0x55);
        for value in 119..=121 {
            assert_eq!(bake([value; 3], 120), 0xff);
        }
        assert_eq!(bake([0, 220, 220], 120), 0xfc);
        assert_eq!(bake([255, 0, 0], 120), 0xfd);
    }

    #[test]
    #[ignore = "requires DXR 1.2, Shader Model 6.9 and Agility 620"]
    fn static_cutout_gpu() {
        let device = host().expect("D3D12 host").device.cast::<ID3D12Device5>().unwrap();
        let (classified, mismatches) = probe(&device).expect("DXR 1.2 OMM probe");
        println!("6144 rays, {classified} direct classifications, {mismatches} mismatched rays");
        assert!(classified > 0);
        assert_eq!(mismatches, 0);
    }
}
