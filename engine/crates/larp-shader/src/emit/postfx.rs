//! Optional screen overlay and gradient removal, adapted from TrustNo1/Darner
//! crates/darner-shader/src/emit/postfx.rs at 1d94cb3525b08a42f5db58d7b00833371657a6dd.
//! The composite uses the brightness after these effects to look up exposure in
//! a bilateral grid. Removing an effect from only one side can leave blocks
//! where the sky meets dark objects. The grid follows the selected effects
//! unless LARP_POSTFX_GRID=0 is set for comparison. Both effects stay on by default.
//! The shader cache includes the exact changed words via by_hash::rules_for.

use std::sync::OnceLock;

use crate::gfx10::{self, Fields, Operand};
use crate::native::{HwStage, NativeProgram};

const COMPOSITE: &[u8] = b"Composite";
const GRID: &[u8] = b"ComputeLuminanceBilateralGrid";

#[derive(Clone, Copy)]
struct Settings {
    overlay: bool,
    gradient: bool,
    grid: bool,
}

impl Settings {
    fn read(value: impl Fn(&str) -> Option<std::ffi::OsString>) -> Self {
        Self {
            overlay: value("LARP_NO_SCREEN_OVERLAY").is_some_and(|v| v == "1"),
            gradient: value("LARP_NO_SCREEN_GRADIENT").is_some_and(|v| v == "1"),
            grid: value("LARP_POSTFX_GRID").is_none_or(|v| v != "0"),
        }
    }
}

/// Both the cache lookup and translation call this on the same original program.
pub(super) fn apply(container: &[u8], native: &mut NativeProgram) -> Vec<(usize, u32)> {
    static SETTINGS: OnceLock<Settings> = OnceLock::new();
    let settings = *SETTINGS.get_or_init(|| Settings::read(|name| std::env::var_os(name)));
    let edits = patches(container, native, settings);
    for &(at, word) in &edits {
        native.code[at..at + 4].copy_from_slice(&word.to_le_bytes());
    }
    edits
}

/// Collect every edit before writing any. The grid overlay is identified by
/// the original gradient multiplies even when only the overlay is removed.
fn patches(container: &[u8], native: &NativeProgram, settings: Settings) -> Vec<(usize, u32)> {
    let mut out = Vec::new();
    if !settings.overlay && !settings.gradient {
        return out;
    }
    let name = match native.stage {
        HwStage::Ps if container.len() <= 16_384 => COMPOSITE,
        HwStage::Cs if settings.grid && container.len() <= 65_536 => GRID,
        _ => return out,
    };
    if !container.windows(name.len()).any(|w| w == name) {
        return out;
    }
    let Ok(insns) = gfx10::decode(&native.code) else {
        return out;
    };
    if native.stage == HwStage::Cs {
        let Some(muls) = find_grid_gradient_muls(&insns) else {
            return out;
        };
        if settings.overlay {
            out.extend(find_grid_overlay_branch(&insns, &muls));
        }
        if settings.gradient {
            out.extend(muls);
        }
    } else {
        if settings.overlay {
            out.extend(find_postfx_overlay_branch(native, &insns));
        }
        if settings.gradient {
            out.extend(find_postfx_gradient_muls(native, &insns).into_iter().flatten());
        }
    }
    out
}

/// Composite 97148495 loads the overlay weight at 0x48c in the fourth
/// dword of a load at 0x480. Take its weight-zero path only if nothing
/// changes SCC between the comparison and the conditional branch.
fn find_postfx_overlay_branch(native: &NativeProgram, insns: &[gfx10::Instruction]) -> Option<(usize, u32)> {
    let load = insns.iter().position(|i| {
        i.name() == Some("s_buffer_load_dwordx4")
            && matches!(
                i.fields(native.wave64),
                Fields::Smem {
                    data: Some(Operand::Scalar { dwords: 4, .. }),
                    offset: 1152,
                    ..
                }
            )
    })?;
    let Fields::Smem {
        data: Some(Operand::Scalar { code: d, .. }),
        ..
    } = insns[load].fields(native.wave64)
    else {
        return None;
    };
    let weight = [
        Operand::Scalar {
            code: d.saturating_add(3),
            dwords: 1,
        },
        Operand::Const(128),
    ];
    let cmp = load
        + insns[load..].iter().position(|i| {
            i.name() == Some("s_cmp_eq_u32")
                && matches!(i.fields(native.wave64), Fields::Sop { ref src, .. } if src.as_slice() == weight)
        })?;
    for i in &insns[cmp + 1..] {
        match i.name() {
            Some("s_cbranch_scc1") => {
                let word = *i.words.first()?;
                return Some((i.offset, 0xbf82_0000 | (word & 0xffff)));
            }
            Some(name) if name.starts_with("v_") || name == "s_waitcnt" || name == "s_nop" => {}
            _ => return None,
        }
    }
    None
}

/// Identify the vertical and horizontal RGB multipliers in the composite.
/// The two 16-dword loads at 0x290 and 0x2d0 can occur in either order.
/// Replace six matched multiplies with multiplies by 1.0, retaining the
/// colour and destination of each instruction.
fn find_postfx_gradient_muls(native: &NativeProgram, insns: &[gfx10::Instruction]) -> Option<[(usize, u32); 6]> {
    // The pixel's height and width the lerps are on: v5 and v4 in most
    // variants, other registers in those with more inputs (seen: six of the
    // thirteen composites of a run, whose gradient stayed while the grid's
    // went, and the sky showed the grid's blocks). Those of v5 and v4 first,
    // then every other pair of registers a one-word `v_fmac_f32` lerps on.
    let mut on: Vec<u32> = insns
        .iter()
        .filter_map(|i| match i.words.as_slice() {
            &[w] if w >> 25 == 0x2b => Some((w >> 9) & 0xff),
            _ => None,
        })
        .collect();
    on.sort_unstable();
    on.dedup();
    let mut pairs = vec![(5, 4)];
    pairs.extend(
        on.iter()
            .flat_map(|&v| on.iter().map(move |&h| (v, h)))
            .filter(|&(v, h)| v != h && (v, h) != (5, 4)),
    );
    pairs
        .into_iter()
        .find_map(|(v, h)| gradient_muls_on(native, insns, v, h))
}

/// [`find_postfx_gradient_muls`] with the height's lerps on `v` and the
/// width's on `h`.
fn gradient_muls_on(native: &NativeProgram, insns: &[gfx10::Instruction], v: u32, h: u32) -> Option<[(usize, u32); 6]> {
    let load16 = |i: &gfx10::Instruction, at: i32| {
        i.name() == Some("s_buffer_load_dwordx16")
            && matches!(i.fields(native.wave64), Fields::Smem { data: Some(Operand::Scalar { dwords: 16, .. }), offset, .. } if offset == at)
    };
    // The two loads in either order (0x2d0 first in a variant seen), the
    // multiplies after the later one.
    let top = insns.iter().position(|i| load16(i, 0x290))?;
    let side = insns.iter().position(|i| load16(i, 0x2d0))?;
    let (start, horizontal) = (top.min(side), top.max(side));
    let end = horizontal
        + insns[horizontal..]
            .iter()
            .position(|i| i.name() == Some("s_cbranch_scc1"))?;
    let last_writer = |k: usize, r: u32| (start..k).rev().find(|&j| writes_vgpr(&insns[j], r));
    let lerp_on = |k: usize, r: u32, uv: u32| {
        last_writer(k, r)
            .is_some_and(|j| matches!(insns[j].words.as_slice(), &[w] if w >> 25 == 0x2b && (w >> 9) & 0xff == uv))
    };
    // (vdst, vsrc1, src0 as a VGPR) of a one-word VOP2 v_mul_legacy_f32.
    let mul = |i: &gfx10::Instruction| -> Option<(u32, u32, u32)> {
        let &[w] = i.words.as_slice() else { return None };
        let src0 = w & 0x1ff;
        (i.name() == Some("v_mul_legacy_f32") && w >> 25 == 0x07 && src0 >= 256)
            .then(|| ((w >> 17) & 0xff, (w >> 9) & 0xff, src0 - 256))
    };
    let mut firsts: Vec<(usize, u32, u32)> = Vec::new();
    let mut seconds: Vec<(usize, u32, u32, usize)> = Vec::new();
    for k in horizontal..end {
        let Some((d, s1, s0)) = mul(&insns[k]) else {
            continue;
        };
        let pair = [(s0, s1), (s1, s0)];
        if let Some(&(_, c)) = pair.iter().find(|&&(g, c)| lerp_on(k, g, v) && !lerp_on(k, c, v)) {
            firsts.push((k, d, c));
        } else if let Some((a, j)) = pair.iter().find_map(|&(a, w)| {
            let j = last_writer(k, a)?;
            (lerp_on(k, w, h) && firsts.iter().any(|f| f.0 == j)).then_some((a, j))
        }) {
            seconds.push((k, d, a, j));
        }
    }
    if firsts.len() != 3 || seconds.len() != 3 {
        return None;
    }
    let mut paired: Vec<usize> = seconds.iter().map(|s| s.3).collect();
    paired.sort_unstable();
    paired.dedup();
    if paired.len() != 3 {
        return None;
    }
    const ONE: u32 = 0xf2; // the inline constant 1.0
    let op = |vdst: u32, vsrc1: u32| 0x0e00_0000 | (vdst << 17) | (vsrc1 << 9) | ONE;
    let mut out = [(0, 0); 6];
    for (n, (k, d, src)) in firsts
        .iter()
        .copied()
        .chain(seconds.iter().map(|&(k, d, a, _)| (k, d, a)))
        .enumerate()
    {
        out[n] = (insns[k].offset, op(d, src));
    }
    Some(out)
}

/// In grid fd055897 each channel of a sampled colour is multiplied by a
/// lerp on one position register and then a lerp on another. Require a
/// unique pair per channel and the same two registers on all channels.
fn find_grid_gradient_muls(insns: &[gfx10::Instruction]) -> Option<[(usize, u32); 6]> {
    let last_writer = |k: usize, r: u32| (0..k).rev().find(|&j| writes_vgpr(&insns[j], r));
    // The register a one-word `v_fmac_f32` that last wrote `r` lerps on.
    let lerp_on = |k: usize, r: u32| {
        last_writer(k, r).and_then(|j| match insns[j].words.as_slice() {
            &[w] if w >> 25 == 0x2b => Some((w >> 9) & 0xff),
            _ => None,
        })
    };
    let sampled =
        |k: usize, r: u32| last_writer(k, r).is_some_and(|j| insns[j].words.first().is_some_and(|w| w >> 26 == 0x3c));
    let mul = |i: &gfx10::Instruction| -> Option<(u32, u32, u32)> {
        let &[w] = i.words.as_slice() else { return None };
        let src0 = w & 0x1ff;
        (i.name() == Some("v_mul_legacy_f32") && w >> 25 == 0x07 && src0 >= 256)
            .then(|| ((w >> 17) & 0xff, (w >> 9) & 0xff, src0 - 256))
    };
    // (index, vdst, colour, lerp register) and (index, vdst, product, its first's index, lerp register).
    let mut firsts: Vec<(usize, u32, u32, u32)> = Vec::new();
    let mut seconds: Vec<(usize, u32, u32, usize, u32)> = Vec::new();
    for k in 0..insns.len() {
        let Some((d, s1, s0)) = mul(&insns[k]) else {
            continue;
        };
        let pair = [(s0, s1), (s1, s0)];
        if let Some((c, x)) = pair
            .iter()
            .find_map(|&(g, c)| Some((c, lerp_on(k, g).filter(|_| sampled(k, c))?)))
        {
            firsts.push((k, d, c, x));
        } else if let Some((a, j, y)) = pair.iter().find_map(|&(a, h)| {
            let j = last_writer(k, a)?;
            firsts.iter().any(|f| f.0 == j).then_some(())?;
            Some((a, j, lerp_on(k, h)?))
        }) {
            seconds.push((k, d, a, j, y));
        }
    }
    if firsts.len() != 3 || seconds.len() != 3 {
        return None;
    }
    let (x, y) = (firsts[0].3, seconds[0].4);
    if x == y || firsts.iter().any(|f| f.3 != x) || seconds.iter().any(|s| s.4 != y) {
        return None;
    }
    let mut paired: Vec<usize> = seconds.iter().map(|s| s.3).collect();
    paired.sort_unstable();
    paired.dedup();
    if paired.len() != 3 {
        return None;
    }
    const ONE: u32 = 0xf2; // the inline constant 1.0
    let op = |vdst: u32, vsrc1: u32| 0x0e00_0000 | (vdst << 17) | (vsrc1 << 9) | ONE;
    let mut out = [(0, 0); 6];
    for (n, (k, d, src)) in firsts
        .iter()
        .map(|&(k, d, c, _)| (k, d, c))
        .chain(seconds.iter().map(|&(k, d, a, _, _)| (k, d, a)))
        .enumerate()
    {
        out[n] = (insns[k].offset, op(d, src));
    }
    Some(out)
}

/// Immediately after those multiplies, an s_cbranch_vccnz skips the
/// screen texture sample and blend. Require a complete block with the
/// expected sample, falloff and lerps before making that skip unconditional.
fn find_grid_overlay_branch(insns: &[gfx10::Instruction], muls: &[(usize, u32); 6]) -> Option<(usize, u32)> {
    let last = muls.iter().map(|&(at, _)| at).max()?;
    let k = insns.iter().position(|i| i.offset == last)?;
    let branch = insns.get(k + 1)?;
    let &[w] = branch.words.as_slice() else { return None };
    if w >> 16 != 0xbf87 {
        return None;
    }
    let target = branch.offset as i64 + 4 + 4 * i64::from(w as u16 as i16);
    let following = &insns[k + 2..];
    let over = &following[..following.partition_point(|i| (i.offset as i64) < target)];
    if over
        .last()
        .is_none_or(|i| i.offset as i64 + 4 * i.words.len() as i64 != target)
    {
        return None;
    }
    let samples = over.iter().filter(|i| i.name() == Some("image_sample_lz")).count();
    let lerps = over.iter().filter(|i| i.name() == Some("v_fmac_f32")).count();
    let exps = over.iter().filter(|i| i.name() == Some("v_exp_f32")).count();
    (samples == 1 && lerps >= 3 && exps == 2).then(|| (branch.offset, 0xbf82_0000 | (w & 0xffff)))
}

/// Whether `i` may write VGPR `r` (by encoding; memory loads counted as
/// writing four registers, so that a doubt never makes a match).
fn writes_vgpr(i: &gfx10::Instruction, r: u32) -> bool {
    let Some(&w) = i.words.first() else {
        return false;
    };
    let w1 = i.words.get(1).copied().unwrap_or(0);
    let span = |base: u32, n: u32| (base..base + n).contains(&r);
    if w >> 31 == 0 {
        // VOP2, VOP1 (0x3f; v_readfirstlane writes an SGPR), VOPC (0x3e: VCC).
        return match w >> 25 {
            0x3e => false,
            0x3f => (w >> 9) & 0xff != 2 && (w >> 17) & 0xff == r,
            _ => (w >> 17) & 0xff == r,
        };
    }
    match w >> 26 {
        0x35 => (w >> 16) & 0x3ff >= 0x100 && w & 0xff == r, // VOP3 (compares write SGPRs)
        0x33 => w & 0xff == r,                               // VOP3P
        0x32 => (w >> 18) & 0xff == r,                       // VINTRP
        0x3c => span((w1 >> 8) & 0xff, ((w >> 8) & 0xf).count_ones().max(1)), // MIMG
        0x38 => span((w1 >> 8) & 0xff, 4),                   // MUBUF / MTBUF
        0x36 | 0x37 => span(w1 >> 24, 4),                    // DS, FLAT / GLOBAL
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENDPGM: u32 = 0xbf81_0000;
    const NOP: u32 = 0xbf80_0000;
    const WAIT: u32 = 0xbf8c_0000;
    const SCC1: u32 = 0xbf85_0000;
    const OVERLAY: Settings = Settings {
        overlay: true,
        gradient: false,
        grid: true,
    };
    const GRADIENT: Settings = Settings {
        overlay: false,
        gradient: true,
        grid: true,
    };
    const BOTH: Settings = Settings {
        overlay: true,
        gradient: true,
        grid: true,
    };

    fn program(stage: HwStage, words: &[u32]) -> NativeProgram {
        NativeProgram {
            stage,
            wave64: true,
            vgprs: 64,
            layout: Vec::new(),
            used: Vec::new(),
            io: Default::default(),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        }
    }

    /// `s_buffer_load_dwordx4` (op 10) or `x16` (op 12) into `s[sdata..]`.
    fn load(op: u32, sdata: u32, offset: u32) -> [u32; 2] {
        [0xf400_0000 | op << 18 | sdata << 6, 0xfa00_0000 | offset]
    }

    /// A guard: the load, the wait, `s_cmp_eq_u32 s11, 0`, a branch of
    /// `skip` dwords, and room for it to land in.
    fn guarded(offset: u32, skip: u32) -> NativeProgram {
        let mut words = load(10, 8, offset).to_vec();
        words.extend([WAIT, 0xbf06_800b, SCC1 | skip]);
        words.resize(words.len() + skip as usize, NOP);
        words.push(ENDPGM);
        program(HwStage::Ps, &words)
    }

    /// One-word VOP2 with a VGPR `src0`: `v_mul_legacy_f32` 7, `v_fmac_f32` 43.
    fn vop2(op: u32, vdst: u32, src0: u32, vsrc1: u32) -> u32 {
        op << 25 | vdst << 17 | vsrc1 << 9 | (256 + src0)
    }

    /// The composite's gradient: lerps on v5 into v10..13 and on v4 into
    /// v13..16, the colour v0..3 multiplied by both.
    fn composite() -> NativeProgram {
        composite_on(5, 4)
    }

    /// As [`composite`], the height's lerps on `v` and the width's on `h`.
    fn composite_on(v: u32, h: u32) -> NativeProgram {
        let mut words = load(12, 16, 0x290).to_vec();
        words.extend(load(12, 32, 0x2d0));
        words.push(WAIT);
        for c in 0..3 {
            words.push(vop2(43, 10 + c, 20, v));
            words.push(vop2(43, 13 + c, 21, h));
        }
        for c in 0..3 {
            words.push(vop2(7, 30 + c, 10 + c, c));
            words.push(vop2(7, 33 + c, 30 + c, 13 + c));
        }
        words.extend([SCC1, ENDPGM]);
        program(HwStage::Ps, &words)
    }

    /// The grid's copy: the colour sampled into v0..3 (`image_sample`),
    /// lerps on v40 and v41.
    fn grid() -> NativeProgram {
        let mut words = vec![0xf080_0708, 0x0000_0008, WAIT];
        for c in 0..3 {
            words.push(vop2(43, 10 + c, 20, 40));
            words.push(vop2(43, 13 + c, 21, 41));
        }
        for c in 0..3 {
            words.push(vop2(7, 30 + c, 10 + c, c));
            words.push(vop2(7, 33 + c, 30 + c, 13 + c));
        }
        words.push(ENDPGM);
        program(HwStage::Cs, &words)
    }

    fn names(p: &NativeProgram, at: &[(usize, u32)]) -> Vec<&'static str> {
        let insns = gfx10::decode(&p.code).unwrap();
        at.iter()
            .map(|&(a, _)| insns.iter().find(|i| i.offset == a).unwrap().name().unwrap())
            .collect()
    }

    fn edits(p: &NativeProgram, settings: Settings) -> Vec<(usize, u32)> {
        patches(if p.stage == HwStage::Cs { GRID } else { COMPOSITE }, p, settings)
    }

    fn grid_with_overlay() -> NativeProgram {
        let mut p = grid();
        p.code.truncate(p.code.len() - 4);
        let words = [
            0xbf87_0007, // s_cbranch_vccnz over the entire blend
            0x7e00_4b00,
            0x7e00_4b00, // two v_exp_f32
            0xf09c_0708,
            0x0000_0008, // image_sample_lz
            vop2(43, 20, 1, 5),
            vop2(43, 21, 2, 5),
            vop2(43, 22, 3, 5),
            ENDPGM,
        ];
        p.code.extend(words.into_iter().flat_map(u32::to_le_bytes));
        p
    }

    #[test]
    fn the_grid_follows_only_the_effects_selected() {
        let p = grid_with_overlay();
        let at = grid().code.len() - 4;
        let overlay = (at, 0xbf82_0007);
        assert_eq!(edits(&p, OVERLAY), [overlay]);
        let gradient = edits(&p, GRADIENT);
        assert_eq!(gradient.len(), 6);
        let mut both = vec![overlay];
        both.extend(gradient);
        assert_eq!(edits(&p, BOTH), both);
        let mut patched = p.clone();
        for (at, word) in both {
            patched.code[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
        let decoded = gfx10::decode(&patched.code).unwrap();
        assert_eq!(decoded[decoded.len() - 2].name(), Some("s_branch"));
        assert_eq!(decoded.last().unwrap().name(), Some("s_endpgm"));
    }

    #[test]
    fn defaults_keep_both_effects_and_grid_can_be_opted_out() {
        let p = grid_with_overlay();
        let untouched = Settings::read(|_| None);
        assert!(edits(&p, untouched).is_empty());
        assert!(edits(&composite(), untouched).is_empty());
        let enabled = Settings::read(|k| k.starts_with("LARP_NO_SCREEN_").then(|| "1".into()));
        assert_eq!(edits(&p, enabled).len(), 7);
        let off = Settings::read(|k| Some(if k == "LARP_POSTFX_GRID" { "0" } else { "1" }.into()));
        assert!(edits(&p, off).is_empty());
        assert_eq!(edits(&composite(), off).len(), 6);
        assert_eq!(edits(&guarded(1152, 7), off).len(), 1);
    }

    #[test]
    fn wrong_names_stages_sizes_and_incomplete_blends_are_left_alone() {
        let mut p = grid_with_overlay();
        assert!(patches(COMPOSITE, &p, BOTH).is_empty());
        assert!(patches(GRID, &composite(), BOTH).is_empty());
        let mut large = GRID.to_vec();
        large.resize(65_537, 0);
        assert!(patches(&large, &p, BOTH).is_empty());
        let first_exp = grid().code.len();
        p.code[first_exp..first_exp + 4].copy_from_slice(&NOP.to_le_bytes());
        assert!(edits(&p, OVERLAY).is_empty());
        p.code.pop();
        assert!(edits(&p, BOTH).is_empty());
    }

    #[test]
    fn the_overlay_blend_is_branched_over() {
        let p = guarded(1152, 7);
        assert_eq!(edits(&p, OVERLAY), [(16, 0xbf82_0007)]);
        assert!(edits(&guarded(1156, 7), OVERLAY).is_empty());
    }

    #[test]
    fn the_gradient_multiplies_become_multiplies_by_one() {
        for mut p in [composite(), grid()] {
            let found = edits(&p, GRADIENT);
            assert_eq!(found.len(), 6);
            assert_eq!(names(&p, &found), ["v_mul_legacy_f32"; 6]);
            // src0 is the inline 1.0, vsrc1 what was multiplied.
            assert!(found.iter().all(|&(_, w)| w & 0x1ff == 0xf2));
            let sources: Vec<u32> = found.iter().map(|&(_, w)| (w >> 9) & 0xff).collect();
            assert_eq!(sources, [0, 1, 2, 30, 31, 32]);
            for &(at, word) in &found {
                p.code[at..at + 4].copy_from_slice(&word.to_le_bytes());
            }
            assert_eq!(names(&p, &found), ["v_mul_legacy_f32"; 6]);
        }
    }

    /// A composite with more inputs has the pixel's place in other
    /// registers; its gradient goes too (else the grid's goes alone and the
    /// sky shows the grid's blocks).
    #[test]
    fn the_gradient_is_found_on_any_two_position_registers() {
        for (v, h) in [(9, 6), (4, 5), (40, 41)] {
            let p = composite_on(v, h);
            let found = edits(&p, GRADIENT);
            assert_eq!(found.len(), 6, "lerps on v{v} and v{h}");
            let sources: Vec<u32> = found.iter().map(|&(_, w)| (w >> 9) & 0xff).collect();
            assert_eq!(sources, [0, 1, 2, 30, 31, 32]);
        }
        // The same register for both is no gradient.
        assert!(edits(&composite_on(9, 9), GRADIENT).is_empty());
    }

    #[test]
    fn a_gradient_short_of_three_channels_is_left_alone() {
        let mut p = grid();
        // The last multiply becomes `s_nop`.
        let last = p.code.len() - 8;
        p.code[last..last + 4].copy_from_slice(&NOP.to_le_bytes());
        assert!(edits(&p, GRADIENT).is_empty());
    }
}
