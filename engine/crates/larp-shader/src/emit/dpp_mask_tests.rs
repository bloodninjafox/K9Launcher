//! Compile and host-acceptance coverage of the split-wave DPP row-mask path.
//! This exercises the real GFX10 decoder, IR and DXIL emitter. It does not
//! dispatch the shader or verify the resulting values in console lanes 32..63.

use super::{HostShader, host::Host, lower, validator::Validator};
use crate::gfx10::{Dpp, Fields};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, ir, resource, structure};

fn masked_store() -> NativeProgram {
    let words: [u32; 11] = [
        0xBE85_0380, // s_mov_b32 s5, 0
        0x3D << 26 | 0x02 << 18 | 8 << 6 | 2,
        125 << 25,   // s_load_dwordx4 s[8:11], s[4:5], 0
        0x7E0C_0280, // v_mov_b32 v6, 0
        0x7E0E_0281, // v_mov_b32 v7, 1
        0x7E0C_02FA, // v_mov_b32_dpp v6, v7
        0xCF00_E407, // quad_perm:[0,1,2,3], row_mask:0xc, bank_mask:0xf
        0x340A_0082, // v_lshlrev_b32 v5, 2, v0 (per-thread byte offset)
        0x38 << 26 | 0x1C << 18 | 1 << 12,
        0x80 << 24 | 2 << 16 | 6 << 8 | 5, // buffer_store_dword v6, v5, s[8:11], 0 offen
        0xBF81_0000,                       // s_endpgm
    ];
    NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 16,
        layout: vec![RootParam {
            root: RootType::Table,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data: 4,
            slot: 1,
        }],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1,
            threads: [64, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

#[test]
#[ignore = "requires dxil.dll and an SM 6.6 D3D12 adapter; run this focused test with --ignored --test-threads=1"]
fn split_wave_dpp_row_mask_emits_valid_host_pipeline() {
    let native = masked_store();
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("decode GFX10 into IR");
    assert!(
        p.blocks.iter().flat_map(|b| &b.insts).any(|i| matches!(
            &i.fields,
            Fields::Valu(v) if matches!(v.dpp, Some(Dpp::Row { row_mask: 0xC, bank_mask: 0xF, .. }))
        )),
        "the fixture must contain the upper-half DPP row mask"
    );
    let st = structure::structure(&p).expect("structure the DPP program");
    let res =
        resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track the output UAV");
    let io = io::raise(&p, &native).expect("raise compute inputs");

    // The isolated test asks for the actual NVIDIA lowering path even on
    // an adapter that can also run waves of 64. Restore the previous mode.
    struct HostWave(bool);
    impl Drop for HostWave {
        fn drop(&mut self) {
            lower::set_host_max_wave(if self.0 { 32 } else { 0 });
        }
    }
    let restore = HostWave(lower::host_uses_wave32());
    lower::set_host_max_wave(32);
    let lowered = lower::lower(&lower::Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    })
    .expect("lower a masked wave64 program for two host waves");
    drop(restore);
    assert_eq!(
        lowered.wave_size,
        Some(32),
        "the fixture must exercise split-wave lowering"
    );
    let mut shader = HostShader {
        stage: HwStage::Cs,
        dxil: lowered.dxil,
        user_data: lowered.user_data,
        samplers: lowered.samplers,
        static_samplers: Vec::new(),
        root_cbvs: lowered.root_cbvs,
        root_srvs: lowered.root_srvs,
        root_uavs: lowered.root_uavs,
        root_indexed_views: res.root_indexed_views,
        half_views: lowered.half_views,
        half_accesses: lowered.half_accesses,
        lds_meetings: lowered.lds_meetings,
        constant_reads: lowered.constant_reads,
        slot_views: lowered.slot_views,
    };
    let mut validator =
        Validator::load(Validator::default_path().as_deref()).expect("load dxil.dll");
    validator
        .validate(&mut shader.dxil)
        .expect("validate the emitted DPP DXIL");
    let host = Host::new().expect("create an SM 6.6 D3D12 device");
    host.compute_pipeline(&shader)
        .expect("host accepts the emitted DPP pipeline");
}
