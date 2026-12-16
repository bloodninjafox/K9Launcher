//! Hardware reordering for verified single-wave inline ray queries.
//! Only the five audited DXIL blobs have ray-generation equivalents.
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{Interface, w};

use crate::host::{Host, HostList};

pub(crate) struct RayProgram {
    state: ID3D12StateObject,
    table: ID3D12Resource,
    logged: AtomicBool,
    force: bool,
}

fn variant(hash: &str, original: &[u8]) -> Option<&'static [u8]> {
    macro_rules! variants {
        ($($id:literal),+) => {
            match hash {
                $($id if original == include_bytes!(concat!("../../../shaders/ser/", $id, ".compute.dxil")) =>
                    Some(&include_bytes!(concat!("../../../shaders/ser/", $id, ".dxil"))[..]),)+
                _ => None
            }
        };
    }
    variants!(
        "02737aba304c298a",
        "32ed072b9f845048",
        "47c46db387f30d7e",
        "51ada146938b49a2",
        "645f920002a6a43f"
    )
}

fn dimensions([x, y, z]: [u32; 3]) -> Option<[u32; 3]> {
    // Preserve the original split path and DXR's limit of 2^30 rays.
    if [x, y, z].iter().any(|n| !(1..=65535).contains(n))
        || u64::from(x) * u64::from(y) * u64::from(z) > (1 << 25)
    {
        return None;
    }
    Some([x * 32, y, z])
}

// The shoreline's two-wave shadow dispatch paid for two scope changes
// with almost no rays to regroup. Keep small launches on their bound PSO.
fn worth_reordering([width, height, depth]: [u32; 3], force: bool) -> bool {
    force || u64::from(width) * u64::from(height) * u64::from(depth) >= 256
}

impl RayProgram {
    pub(crate) fn new(
        host: &Host,
        root: &ID3D12RootSignature,
        hash: &str,
        code: &[u8],
    ) -> Option<Box<Self>> {
        let library = variant(hash, code)?;
        let mode = std::env::var("LARP_SER").unwrap_or_default();
        if mode == "0" {
            return None;
        }
        let mut options = [0u32; 4];
        // SAFETY: Agility SDK 620 OPTIONS22 reports actual reordering in its first BOOL.
        unsafe {
            host.device
                .CheckFeatureSupport(D3D12_FEATURE(65), options.as_mut_ptr().cast(), 16)
        }
        .ok()?;
        if options[0] == 0 {
            return None;
        }
        let device: ID3D12Device5 = host.device.cast().ok()?;
        let lib = D3D12_DXIL_LIBRARY_DESC {
            DXILLibrary: D3D12_SHADER_BYTECODE {
                pShaderBytecode: library.as_ptr().cast(),
                BytecodeLength: library.len(),
            },
            ..Default::default()
        };
        let global = D3D12_GLOBAL_ROOT_SIGNATURE {
            // SAFETY: borrowed through CreateStateObject only, as in the compute PSO.
            pGlobalRootSignature: unsafe { std::mem::transmute_copy(root) },
        };
        let config = D3D12_RAYTRACING_SHADER_CONFIG {
            MaxPayloadSizeInBytes: 4,
            MaxAttributeSizeInBytes: 8,
        };
        let pipeline = D3D12_RAYTRACING_PIPELINE_CONFIG {
            MaxTraceRecursionDepth: 1,
        };
        fn part<T>(kind: D3D12_STATE_SUBOBJECT_TYPE, value: &T) -> D3D12_STATE_SUBOBJECT {
            D3D12_STATE_SUBOBJECT {
                Type: kind,
                pDesc: std::ptr::from_ref(value).cast(),
            }
        }
        let parts = [
            part(D3D12_STATE_SUBOBJECT_TYPE_DXIL_LIBRARY, &lib),
            part(D3D12_STATE_SUBOBJECT_TYPE_GLOBAL_ROOT_SIGNATURE, &global),
            part(D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_SHADER_CONFIG, &config),
            part(
                D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_PIPELINE_CONFIG,
                &pipeline,
            ),
        ];
        let desc = D3D12_STATE_OBJECT_DESC {
            Type: D3D12_STATE_OBJECT_TYPE_RAYTRACING_PIPELINE,
            NumSubobjects: parts.len() as u32,
            pSubobjects: parts.as_ptr(),
        };
        // SAFETY: all four typed subobjects are live and immutable through the call.
        let state: ID3D12StateObject = unsafe { device.CreateStateObject(&desc) }
            .inspect_err(|e| tracing::warn!(%e, hash, "SER pipeline unavailable, keeping compute"))
            .ok()?;
        let props: ID3D12StateObjectProperties = state.cast().ok()?;
        // SAFETY: the identifier is owned by the state and copied while it is live.
        let id = unsafe { props.GetShaderIdentifier(w!("K9RayGen")) };
        if id.is_null() {
            return None;
        }
        let (table, data) = host.upload_buffer(crate::hostmem::Pool::RayTracing, 64)?;
        // SAFETY: the upload allocation is mapped, unique and at least 64 bytes.
        unsafe {
            if table.GetGPUVirtualAddress() % 64 != 0 {
                return None;
            }
            std::ptr::copy_nonoverlapping(id.cast::<u8>(), data, 32);
            table.Unmap(0, None);
        }
        tracing::info!(target: "larp_gpu::performance", hash, "SER ray-generation pipeline ready");
        Some(Box::new(Self {
            state,
            table,
            logged: AtomicBool::new(false),
            force: mode == "1",
        }))
    }

    pub(crate) fn dispatch(
        &self,
        list: &HostList,
        pso: &ID3D12PipelineState,
        hash: &str,
        groups: [u32; 3],
    ) -> bool {
        let Some([width, height, depth]) = dimensions(groups) else {
            return false;
        };
        if !worth_reordering([width, height, depth], self.force) {
            static SMALL: std::sync::Once = std::sync::Once::new();
            SMALL.call_once(|| tracing::info!(target: "larp_gpu::performance", hash, width, height, depth, "SER small dispatch kept on compute"));
            return false;
        }
        // These kernels use inline queries only. The compute global root and
        // descriptor heaps remain bound. Bridge the change of execution scope.
        crate::barriers::sync_wait(list);
        // SAFETY: compute pipelines retain the state and shader record for all
        // submissions. No hit, miss or callable shader tables are referenced.
        unsafe {
            let rays = D3D12_DISPATCH_RAYS_DESC {
                RayGenerationShaderRecord: D3D12_GPU_VIRTUAL_ADDRESS_RANGE {
                    StartAddress: self.table.GetGPUVirtualAddress(),
                    SizeInBytes: 32,
                },
                Width: width,
                Height: height,
                Depth: depth,
                ..Default::default()
            };
            list.list7.SetPipelineState1(&self.state);
            list.list7.DispatchRays(&rays);
            list.list7.SetPipelineState(pso);
        }
        crate::barriers::sync_wait(list);
        if !self.logged.load(Relaxed) && !self.logged.swap(true, Relaxed) {
            tracing::info!(target: "larp_gpu::performance", hash, width, height, depth, "SER DispatchRays recorded");
        }
        true
    }
}

#[test]
fn small_launches_keep_their_compute_pipeline() {
    assert!(!worth_reordering([64, 1, 1], false));
    assert!(!worth_reordering([224, 1, 1], false));
    assert!(worth_reordering([32, 2, 4], false));
    assert!(worth_reordering([64, 1, 1], true));
}

#[test]
fn exact_code_and_dispatch_limits() {
    assert!(variant("32ed072b9f845048", b"modified").is_none());
    assert!(
        variant(
            "32ed072b9f845048",
            include_bytes!("../../../shaders/ser/32ed072b9f845048.compute.dxil")
        )
        .is_some()
    );
    assert_eq!(dimensions([1, 2, 3]), Some([32, 2, 3]));
    assert_eq!(dimensions([32768, 1024, 1]), Some([1 << 20, 1024, 1]));
    assert!(dimensions([32769, 1024, 1]).is_none());
    assert!(dimensions([0, 1, 1]).is_none());
    assert!(dimensions([65536, 1, 1]).is_none());
}
