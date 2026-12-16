//! Optional SM 6.8 work graphs. The entry takes one uint3 SV_DispatchGrid record.
//! Each graph owns its backing allocation and stays on a single renderer queue.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{Interface, PCWSTR, w};

pub(crate) struct WorkGraph {
    state: ID3D12StateObject,
    program: D3D12_PROGRAM_IDENTIFIER,
    entry: u32,
    backing: Option<ID3D12Resource>,
    bytes: u64,
    queue: OnceLock<D3D12_COMMAND_LIST_TYPE>,
    recorded: AtomicBool,
}

impl WorkGraph {
    pub(crate) fn new(
        device: &ID3D12Device,
        root: &ID3D12RootSignature,
        library: &[u8],
        entry: PCWSTR,
    ) -> Option<Self> {
        let mut caps = D3D12_FEATURE_DATA_D3D12_OPTIONS21::default();
        // SAFETY: the structure and its size correspond to OPTIONS21.
        unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS21,
                std::ptr::from_mut(&mut caps).cast(),
                size_of_val(&caps) as u32,
            ).ok()?;
        }
        if caps.WorkGraphsTier == D3D12_WORK_GRAPHS_TIER_NOT_SUPPORTED {
            return None;
        }
        let device: ID3D12Device5 = device.cast().ok()?;
        let library = D3D12_DXIL_LIBRARY_DESC {
            DXILLibrary: D3D12_SHADER_BYTECODE {
                pShaderBytecode: library.as_ptr().cast(),
                BytecodeLength: library.len(),
            },
            ..Default::default()
        };
        let global = D3D12_GLOBAL_ROOT_SIGNATURE {
            // SAFETY: borrowed during CreateStateObject. The binding uses ManuallyDrop.
            pGlobalRootSignature: unsafe { std::mem::transmute_copy(root) },
        };
        let graph = D3D12_WORK_GRAPH_DESC {
            ProgramName: w!("K9Graph"),
            Flags: D3D12_WORK_GRAPH_FLAG_INCLUDE_ALL_AVAILABLE_NODES,
            ..Default::default()
        };
        fn part<T>(kind: D3D12_STATE_SUBOBJECT_TYPE, data: &T) -> D3D12_STATE_SUBOBJECT {
            D3D12_STATE_SUBOBJECT { Type: kind, pDesc: std::ptr::from_ref(data).cast() }
        }
        let parts = [
            part(D3D12_STATE_SUBOBJECT_TYPE_DXIL_LIBRARY, &library),
            part(D3D12_STATE_SUBOBJECT_TYPE_GLOBAL_ROOT_SIGNATURE, &global),
            part(D3D12_STATE_SUBOBJECT_TYPE_WORK_GRAPH, &graph),
        ];
        let desc = D3D12_STATE_OBJECT_DESC {
            Type: D3D12_STATE_OBJECT_TYPE_EXECUTABLE,
            NumSubobjects: parts.len() as u32,
            pSubobjects: parts.as_ptr(),
        };
        // SAFETY: all three typed subobjects and their source data outlive creation.
        let state: ID3D12StateObject = unsafe { device.CreateStateObject(&desc) }
            .inspect_err(|e| tracing::warn!(%e, "Work graph unavailable, keeping compute"))
            .ok()?;
        let props: ID3D12WorkGraphProperties = state.cast().ok()?;
        let ids: ID3D12StateObjectProperties1 = state.cast().ok()?;
        let mut req = D3D12_WORK_GRAPH_MEMORY_REQUIREMENTS::default();
        // SAFETY: names are static wide strings. Check all indices before using them.
        let (program, entry) = unsafe {
            let index = props.GetWorkGraphIndex(graph.ProgramName);
            if index == u32::MAX {
                return None;
            }
            let node = props.GetEntrypointIndex(index, D3D12_NODE_ID { Name: entry, ArrayIndex: 0 });
            if node == u32::MAX || props.GetEntrypointRecordSizeInBytes(index, node) != 12 {
                return None;
            }
            props.GetWorkGraphMemoryRequirements(index, &mut req);
            (ids.GetProgramIdentifier(graph.ProgramName), node)
        };
        if program.OpaqueData == [0; 4] {
            return None;
        }
        let bytes = req.MaxSizeInBytes;
        let backing = if bytes > 0 {
            Some(crate::dlss::rr::uav_buffer(&device, bytes)?)
        } else {
            None
        };
        tracing::info!(target: "larp_gpu::performance", bytes, "Work graph ready");
        Some(Self { state, program, entry, backing, bytes, queue: OnceLock::new(), recorded: AtomicBool::new(false) })
    }

    /// The caller binds the same compute root and descriptors as its fallback.
    pub(crate) fn dispatch(&self, host: &crate::host::HostList, grid: [u32; 3]) -> bool {
        let [x, y, z] = grid;
        if !(1..=512).contains(&x) || !(1..=512).contains(&y) || z != 1 {
            return false;
        }
        let Ok(list) = host.list.cast::<ID3D12GraphicsCommandList10>() else { return false };
        // SAFETY: DispatchGraph copies the record now. The host list retains the graph for
        // GPU execution. Reinitialize because recording and submission order can differ.
        unsafe {
            let queue = list.GetType();
            if !matches!(queue, D3D12_COMMAND_LIST_TYPE_DIRECT | D3D12_COMMAND_LIST_TYPE_COMPUTE)
                || *self.queue.get_or_init(|| queue) != queue
            {
                return false;
            }
            host.keep(&self.state);
            let mut memory = D3D12_GPU_VIRTUAL_ADDRESS_RANGE::default();
            if let Some(backing) = &self.backing {
                host.keep(backing);
                list.ResourceBarrier(&[crate::dlss::rr::uav_barrier(backing)]);
                memory.StartAddress = backing.GetGPUVirtualAddress();
                memory.SizeInBytes = self.bytes;
            }
            list.SetProgram(&D3D12_SET_PROGRAM_DESC {
                Type: D3D12_PROGRAM_TYPE_WORK_GRAPH,
                Anonymous: D3D12_SET_PROGRAM_DESC_0 {
                    WorkGraph: D3D12_SET_WORK_GRAPH_DESC {
                        ProgramIdentifier: self.program,
                        Flags: D3D12_SET_WORK_GRAPH_FLAG_INITIALIZE,
                        BackingMemory: memory,
                        ..Default::default()
                    },
                },
            });
            list.DispatchGraph(&D3D12_DISPATCH_GRAPH_DESC {
                Mode: D3D12_DISPATCH_MODE_NODE_CPU_INPUT,
                Anonymous: D3D12_DISPATCH_GRAPH_DESC_0 {
                    NodeCPUInput: D3D12_NODE_CPU_INPUT {
                        EntrypointIndex: self.entry,
                        NumRecords: 1,
                        pRecords: grid.as_ptr().cast(),
                        RecordStrideInBytes: size_of_val(&grid) as u64,
                    },
                },
            });
        }
        if !self.recorded.swap(true, Relaxed) {
            tracing::info!(target: "larp_gpu::performance", ?grid, "Work graph dispatch recorded");
        }
        true
    }
}
