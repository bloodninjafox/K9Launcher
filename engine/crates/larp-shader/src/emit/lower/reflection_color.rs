use super::*;
use crate::emit::{REFLECTION_KEEP_MASK, USER_REFLECTION_FRAME, USER_REFLECTION_RESOLVE};

const OPAQUE_RESOLVE: [u8; 16] = [
    0xcd, 0x20, 0x65, 0xfd, 0xd2, 0x92, 0x7b, 0x7a, 0x24, 0x73, 0xaa, 0x25, 0xd6, 0x88, 0xcf, 0x14,
];
/// Water reflection temporal resolve (`441c0b3940ddfa2d`).
const WATER_RESOLVE: [u8; 16] = [
    0x5f, 0x1d, 0x2f, 0x31, 0x5d, 0x91, 0xa7, 0x86, 0x18, 0x33, 0x66, 0xa8, 0x09, 0x93, 0xc7, 0x85,
];

/// Alpha reflection temporal resolve (`1069ceb574bc92ca`).
const ALPHA_RESOLVE: [u8; 16] = [
    0x69, 0xc8, 0xca, 0x4f, 0x25, 0x30, 0xb5, 0x64, 0x81, 0x86, 0x1f, 0x58, 0x57, 0x13, 0xbc, 0xe7,
];

/// A reflection resolve whose store takes the current sample: the table dwords of the current
/// color and of the two outputs (one R32_UINT target), and the host word that gives the extent.
#[derive(Clone, Copy)]
pub(super) struct Resolve {
    input: u32,
    outputs: [u32; 2],
    /// The ray word of each texel of the ray grid: -1 without a ray.
    owner: Option<u32>,
    /// The ray word bits of a texel that keeps the resolve's own result.
    filled: u32,
    /// Bit shift inside `REFLECTION_KEEP_MASK` for this resolve's 2x2 sub-sampling count (`1..=4`),
    /// when bit-29 culled pixels should store raw zero and traced pixels should scale by `4 / count`.
    sparse_shift: Option<u32>,
    extent: u32,
}

const OPAQUE: Resolve = Resolve { input: 48, outputs: [120, 136], owner: None, filled: 0, sparse_shift: None, extent: 0 };
/// The water resolve fills each pixel from the ray-grid texel at table dword 72. It takes the
/// ray word's bits 24 and 25 as the pixel of a 2x2 block that traced, which the water prepass
/// leaves 0 on the full grid, so three of four pixels take a random texel within 1.5 texels
/// instead of their own. With Ray Reconstruction each pixel with a ray stores that ray's sample.
/// A texel with bit 29 keeps the resolve's fill (water reflection temporal resolve 0x02b8..0x02f4).
const WATER: Resolve = Resolve { input: 72, outputs: [80, 88], owner: Some(40), filled: 1 << 29, sparse_shift: Some(8), extent: crate::emit::WATER_RESOLVE_EXTENT };
/// The alpha resolve (glass) has the water resolve's table layout. With fixed-rate sub-sampling
/// (`sparse_shift: Some(4)`), bit-29 culled pixels store raw zero instead of a neighbour copy and
/// traced pixels are scaled by `4 / count` so mean glass reflection energy stays unbiased.
const ALPHA: Resolve = Resolve { input: 72, outputs: [80, 88], owner: Some(40), filled: 0, sparse_shift: Some(4), extent: crate::emit::WATER_RESOLVE_EXTENT };

pub fn raw_reflection_for(container: &[u8]) -> bool {
    container.starts_with(b"DXBC")
        && container.get(4..20).and_then(|d| <[u8; 16]>::try_from(d).ok()).and_then(resolve).is_some()
}

fn resolve(digest: [u8; 16]) -> Option<Resolve> {
    if !crate::emit::rr_enabled() {
        return None;
    }
    match digest {
        OPAQUE_RESOLVE => Some(OPAQUE),
        WATER_RESOLVE => Some(WATER),
        ALPHA_RESOLVE => Some(ALPHA),
        _ => None,
    }
}

fn descriptor(parts: &Parts, source: &Source) -> Option<(usize, u32)> {
    let Source::Loaded { load, first } = source else { return None };
    let (_, address) = parts.res.scalar.iter().find(|(site, _)| site == load)?;
    let root = parts.native.layout.get(address.param)?;
    (root.root == RootType::Table && root.slot == 1 && address.dynamic.is_none())
        .then_some((address.param, address.offset / 4 + u32::from(*first)))
}

pub(super) fn table(parts: &Parts, digest: [u8; 16]) -> Option<(usize, Resolve)> {
    let resolve = resolve(digest)?;
    if parts.native.stage != HwStage::Cs {
        return None;
    }
    let mut matched = [false; 2];
    let mut input = None;
    for desc in parts.res.descriptors.iter().filter(|desc| desc.role == Role::Resource) {
        let inst = parts.p.blocks.get(desc.site.0)?.insts.get(desc.site.1)?;
        if inst.name() == "image_store" {
            for leaf in desc.source.leaves() {
                if let Some((_, dword)) = descriptor(parts, leaf)
                    && let Some(slot) = resolve.outputs.iter().position(|&slot| slot == dword)
                {
                    matched[slot] = true;
                }
            }
        } else if inst.name().starts_with("image_")
            && let Some((param, dword)) = descriptor(parts, &desc.source)
            && dword == resolve.input
        {
            input = Some(param);
        }
    }
    matched.into_iter().all(|found| found).then_some((input?, resolve))
}

impl Lower<'_> {
    pub(super) fn current_reflection_store(
        &mut self, site: Site, src: &Source, cs: &[V], guard: Option<V>, _inst: &Inst, _reg: u8,
    ) -> Result<Option<V>, Why> {
        let Some((table, resolve)) = self.resolve_store else { return Ok(guard) };
        let leaves = src.leaves();
        let slots: Vec<u32> = leaves.iter().filter_map(|leaf| descriptor(self.x, leaf).map(|(_, slot)| slot)).collect();
        if leaves.is_empty() || slots.len() != leaves.len() || slots.iter().any(|slot| !resolve.outputs.contains(slot)) {
            return Ok(guard);
        }
        let c = self.cur;
        let extent = self.host_word(RootType::Other(USER_REFLECTION_RESOLVE), 1, resolve.extent);
        let half = self.s.m.i32(16);
        let bits = self.s.m.i32(0xffff);
        let width = self.s.m.bin(c, Bin::And, extent, bits);
        let height = self.s.m.bin(c, Bin::LShr, extent, half);
        let within_x = self.s.m.cmp(c, pred::IULT, cs[0], width);
        let within_y = self.s.m.cmp(c, pred::IULT, cs[1], height);
        let replace = self.s.m.bin(c, Bin::And, within_x, within_y);
        let Val::I32(base) = self.user(table, 0) else { return Err("the reflection color table") };
        let iu = self.s.m.undef(self.s.t.i32);
        let zero = self.s.m.i32(0);
        let keep_mask = resolve
            .sparse_shift
            .map(|_| self.host_word(RootType::Other(USER_REFLECTION_FRAME), 0, REFLECTION_KEEP_MASK));
        let (replace, owner_word) = match resolve.owner {
            Some(slot) => {
                let i32t = self.s.t.i32;
                let offset = self.s.m.i32(4 * slot);
                let address = self.s.m.bin(c, Bin::Add, base, offset);
                let index = self.heap_slot(RootType::Table, address, false);
                self.slot_entries.insert((1, slot / 8));
                let source = self.s.heap_handle(c, index, false, false, (2, 0x405));
                let ret = self.s.m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
                let word = self.s.op(c, "textureLoad.i32", Attr::ReadOnly, ret, 66, &[source, zero, cs[0], cs[1], iu, iu, iu, iu]);
                let m = &mut self.s.m;
                let word = m.extract(c, word, 0);
                let (none, filled) = (m.i32(u32::MAX), m.i32(resolve.filled));
                let traced = m.cmp(c, pred::NE, word, none);
                let flag = m.bin(c, Bin::And, word, filled);
                let not_filled = m.cmp(c, pred::EQ, flag, zero);
                let own = if let (Some(shift), Some(mask)) = (resolve.sparse_shift, keep_mask) {
                    let shift_v = m.i32(shift);
                    let seven = m.i32(7);
                    let shifted = m.bin(c, Bin::LShr, mask, shift_v);
                    let count = m.bin(c, Bin::And, shifted, seven);
                    let has_count = m.cmp(c, pred::NE, count, zero);
                    m.bin(c, Bin::Or, not_filled, has_count)
                } else {
                    not_filled
                };
                let own = m.bin(c, Bin::And, traced, own);
                (m.bin(c, Bin::And, replace, own), Some(word))
            }
            None => (replace, None),
        };
        let active = guard.map_or(replace, |guard| self.s.m.bin(c, Bin::And, guard, replace));
        let at = self.begin_guarded(Some(active));
        let c = self.cur;
        let offset = self.s.m.i32(4 * resolve.input);
        let address = self.s.m.bin(c, Bin::Add, base, offset);
        let index = self.heap_slot(RootType::Table, address, false);
        self.slot_entries.insert((1, resolve.input / 8));
        let source = self.s.heap_handle(c, index, false, false, (2, 0x409));
        let color = self.s.op(c, "textureLoad.f32", Attr::ReadOnly, self.s.t.res_ret, 66,
            &[source, zero, cs[0], cs[1], iu, iu, iu, iu]);
        let mut channels = [0, 1, 2].map(|i| self.s.m.extract(c, color, i));
        if let (Some(shift), Some(mask), Some(word)) = (resolve.sparse_shift, keep_mask, owner_word) {
            let m = &mut self.s.m;
            let shift_v = m.i32(shift);
            let seven = m.i32(7);
            let one_i = m.i32(1);
            let two_i = m.i32(2);
            let three_i = m.i32(3);
            let four_i = m.i32(4);
            let five_i = m.i32(5);
            let six_i = m.i32(6);
            let bit29 = m.i32(0x2000_0000);
            let shifted = m.bin(c, Bin::LShr, mask, shift_v);
            let count = m.bin(c, Bin::And, shifted, seven);
            let has_count = m.cmp(c, pred::NE, count, zero);
            let not_four = m.cmp(c, pred::NE, count, four_i);
            let is_sparse = m.bin(c, Bin::And, has_count, not_four);
            let is_one = m.cmp(c, pred::EQ, count, one_i);
            let is_two = m.cmp(c, pred::EQ, count, two_i);
            let is_three = m.cmp(c, pred::EQ, count, three_i);
            let is_five = m.cmp(c, pred::EQ, count, five_i);
            let is_six = m.cmp(c, pred::EQ, count, six_i);
            let is_adapt_sub = m.bin(c, Bin::Or, is_five, is_six);
            let is_adapt_hi = m.cmp(c, pred::EQ, count, seven);
            let one_f = m.f32(1.0f32.to_bits());
            let zero_f = m.f32(0.0f32.to_bits());
            let s_three = m.f32((4.0f32 / 3.0f32).to_bits());
            let s_two = m.f32(2.0f32.to_bits());
            let s_one = m.f32(4.0f32.to_bits());
            let s_eight = m.f32(8.0f32.to_bits());
            let s_sixteen = m.f32(16.0f32.to_bits());
            let traced_scale = m.select(c, is_three, s_three, one_f);
            let traced_scale = m.select(c, is_two, s_two, traced_scale);
            let traced_scale = m.select(c, is_one, s_one, traced_scale);
            // Codes 5..=6 (low/medium adaptive): tag 0..=3 -> {16, 8, 4, 2}.
            // Code 7 (high adaptive): tag 0..=3 -> {4, 2, 4/3, 1}.
            let twenty_four = m.i32(24);
            let tag_sh = m.bin(c, Bin::LShr, word, twenty_four);
            let tag = m.bin(c, Bin::And, tag_sh, three_i);
            let tag_is_1 = m.cmp(c, pred::EQ, tag, one_i);
            let tag_is_2 = m.cmp(c, pred::EQ, tag, two_i);
            let tag_is_3 = m.cmp(c, pred::EQ, tag, three_i);
            let sub_scale = m.select(c, tag_is_1, s_eight, s_sixteen);
            let sub_scale = m.select(c, tag_is_2, s_one, sub_scale);
            let sub_scale = m.select(c, tag_is_3, s_two, sub_scale);
            let hi_scale = m.select(c, tag_is_1, s_two, s_one);
            let hi_scale = m.select(c, tag_is_2, s_three, hi_scale);
            let hi_scale = m.select(c, tag_is_3, one_f, hi_scale);
            let traced_scale = m.select(c, is_adapt_sub, sub_scale, traced_scale);
            let traced_scale = m.select(c, is_adapt_hi, hi_scale, traced_scale);
            let culled_bit = m.bin(c, Bin::And, word, bit29);
            let is_culled = m.cmp(c, pred::NE, culled_bit, zero);
            let zero_out = m.bin(c, Bin::And, is_sparse, is_culled);
            let scale = m.select(c, zero_out, zero_f, traced_scale);
            let water = resolve.sparse_shift == WATER.sparse_shift;
            let scale = if water {
                // Only hardware rays participate in budget culling. Screen and sky hits keep unit gain.
                let bit31 = m.i32(0x8000_0000);
                let ray = m.bin(c, Bin::And, word, bit31);
                let hardware = m.cmp(c, pred::NE, ray, zero);
                // Reject the whole sample before RGB9E5 can turn a bad channel into a coloured flash.
                let high = m.f32(48.0f32.to_bits());
                let low = m.f32((-65000.0f32).to_bits());
                let valid = channels.map(|v| {
                    let below = m.cmp(c, pred::OLT, v, high);
                    let above = m.cmp(c, pred::OGT, v, low);
                    m.bin(c, Bin::And, below, above)
                });
                let rg = m.bin(c, Bin::And, valid[0], valid[1]);
                let rgb = m.bin(c, Bin::And, rg, valid[2]);
                channels = channels.map(|v| m.select(c, rgb, v, zero_f));
                m.select(c, hardware, scale, one_f)
            } else {
                scale
            };
            channels = channels.map(|ch| m.bin(c, Bin::Mul, ch, scale));
            if water {
                // Limit only amplified outliers, scaling RGB together to preserve hue.
                let limit = m.f32(24.0f32.to_bits());
                let [r, g, b] = channels;
                let red = m.cmp(c, pred::OGT, r, g);
                let rg = m.select(c, red, r, g);
                let blue = m.cmp(c, pred::OGT, b, rg);
                let peak = m.select(c, blue, b, rg);
                let boosted = m.cmp(c, pred::OGT, scale, one_f);
                let over = m.cmp(c, pred::OGT, peak, limit);
                let clip = m.bin(c, Bin::And, boosted, over);
                let divisor = m.select(c, clip, peak, limit);
                let gain = m.bin(c, Bin::SDiv, limit, divisor);
                let gain = m.select(c, clip, gain, one_f);
                channels = channels.map(|v| m.bin(c, Bin::Mul, v, gain));
            }
        }
        let word = self.reflection_rgb9e5(channels);
        let output = self.handle(site, src, false, (0x1002, 0x405))?;
        let all_channels = self.s.m.i8(15);
        self.s.op(c, "textureStore.i32", Attr::NoUnwind, self.s.t.void, 67,
            &[output, cs[0], cs[1], iu, word, word, word, word, all_channels]);
        self.end_guarded(at, &[]);
        let c = self.cur;
        let yes = self.s.m.bool(true);
        let original = self.s.m.bin(c, Bin::Xor, replace, yes);
        Ok(Some(guard.map_or(original, |g| self.s.m.bin(c, Bin::And, g, original))))
    }

    fn reflection_rgb9e5(&mut self, rgb: [V; 3]) -> V {
        let c = self.cur;
        let m = &mut self.s.m;
        let i32t = self.s.t.i32;
        let f32t = self.s.t.f32;
        let zero = m.f32(0);
        let limit = m.f32(65408.0f32.to_bits());
        let rgb = rgb.map(|channel| {
            let positive = m.cmp(c, pred::OGT, channel, zero);
            let channel = m.select(c, positive, channel, zero);
            let over = m.cmp(c, pred::OGT, channel, limit);
            m.select(c, over, limit, channel)
        });
        let rg = m.cmp(c, pred::OGT, rgb[0], rgb[1]);
        let top = m.select(c, rg, rgb[0], rgb[1]);
        let blue = m.cmp(c, pred::OGT, rgb[2], top);
        let top = m.select(c, blue, rgb[2], top);
        let mantissa_bits = m.i32(23);
        let top_bits = m.cast(c, Cast::Bitcast, top, i32t);
        let exponent = m.bin(c, Bin::LShr, top_bits, mantissa_bits);
        let bias = m.i32(111);
        let small = m.cmp(c, pred::IULT, exponent, bias);
        let unbiased = m.bin(c, Bin::Sub, exponent, bias);
        let zero_word = m.i32(0);
        let exponent = m.select(c, small, zero_word, unbiased);
        let scale_bias = m.i32(151);
        let scale = |m: &mut super::super::bitcode::Module, exponent| {
            let bits = m.bin(c, Bin::Sub, scale_bias, exponent);
            let bits = m.bin(c, Bin::Shl, bits, mantissa_bits);
            m.cast(c, Cast::Bitcast, bits, f32t)
        };
        let initial_scale = scale(m, exponent);
        let mantissa = m.bin(c, Bin::Mul, top, initial_scale);
        let rounding = m.f32(511.5f32.to_bits());
        let advance = m.cmp(c, pred::OGE, mantissa, rounding);
        let advance = m.cast(c, Cast::ZExt, advance, i32t);
        let exponent = m.bin(c, Bin::Add, exponent, advance);
        let scale = scale(m, exponent);
        let half = m.f32(0.5f32.to_bits());
        let mantissas = rgb.map(|channel| {
            let mantissa = m.bin(c, Bin::Mul, channel, scale);
            let rounded = m.bin(c, Bin::Add, mantissa, half);
            m.cast(c, Cast::FpToUi, rounded, i32t)
        });
        let green_shift = m.i32(9);
        let blue_shift = m.i32(18);
        let exp_shift = m.i32(27);
        let green = m.bin(c, Bin::Shl, mantissas[1], green_shift);
        let blue = m.bin(c, Bin::Shl, mantissas[2], blue_shift);
        let exponent = m.bin(c, Bin::Shl, exponent, exp_shift);
        let rg = m.bin(c, Bin::Or, mantissas[0], green);
        let rgb = m.bin(c, Bin::Or, rg, blue);
        m.bin(c, Bin::Or, rgb, exponent)
    }
}
