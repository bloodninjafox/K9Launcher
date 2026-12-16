//! What each host list has run since its last barriers, for narrowing the
//! title's `SYNC_ALL_SHADING` barriers (`crate::barriers::title_groups`).
//!
//! A barrier of the title's that waits for all shading (`SYNC_ALL_SHADING`)
//! waits for vertex, pixel and compute work alike. When the list has run
//! only compute shaders since the last barrier that drained graphics (or
//! only graphics since the last that drained compute), the wait for the
//! idle side is dropped: compute chains and the graphics work around them
//! overlap. With no shading work left to wait for, the shading part goes,
//! and a global barrier with nothing left before it goes whole. A list
//! starts with every stage counted as busy: the lists before it in a
//! submission may have left any of them running.
//!
//! The tracker is only as good as the stages it is told of: every draw,
//! dispatch and indirect execution of the title's marks its stages
//! (`crate::draw`). Internal passes mark the stages they use. Foreign
//! passes with unknown work count as everything at once
//! ([`crate::host::HostList::mark_all_stages_dirty`]). A barrier recorded
//! without telling the tracker only leaves it counting more work as busy,
//! which narrows less, never wrongly.
//!
//! `LARP_SMART_BARRIERS=0` turns the narrowing off.
//!
//! Ported from Freeport v15 (github.com/rreeshant-dot/freeport, GPL-3.0-or-later),
//! `freeport-gpu-core/src/barrier_scope_core.rs` `ListStageTracker` ("Wave 6"
//! smart barriers) and its tests; adapted to this layer's lists, which are all
//! direct lists.

// D3D12_BARRIER_SYNC bits.
pub(crate) const SYNC_NONE: u32 = 0x0000_0000;
pub(crate) const SYNC_ALL: u32 = 0x0000_0001;
pub(crate) const SYNC_VERTEX_SHADING: u32 = 0x0000_0008;
pub(crate) const SYNC_PIXEL_SHADING: u32 = 0x0000_0010;
pub(crate) const SYNC_DEPTH_STENCIL: u32 = 0x0000_0020;
pub(crate) const SYNC_RENDER_TARGET: u32 = 0x0000_0040;
pub(crate) const SYNC_COMPUTE_SHADING: u32 = 0x0000_0080;
pub(crate) const SYNC_RAYTRACING: u32 = 0x0000_0100;
pub(crate) const SYNC_COPY: u32 = 0x0000_0200;
pub(crate) const SYNC_RESOLVE: u32 = 0x0000_0400;
pub(crate) const SYNC_EXECUTE_INDIRECT: u32 = 0x0000_0800;
pub(crate) const SYNC_ALL_SHADING: u32 = 0x0000_1000;
pub(crate) const SYNC_NON_PIXEL_SHADING: u32 = 0x0000_2000;
pub(crate) const SYNC_BUILD_RTAS: u32 = 0x0080_0000;
pub(crate) const SYNC_COPY_RTAS: u32 = 0x0100_0000;

// D3D12_BARRIER_ACCESS bits.
pub(crate) const ACCESS_COMMON: u32 = 0x0000_0000;
pub(crate) const ACCESS_VERTEX_BUFFER: u32 = 0x0000_0001;
pub(crate) const ACCESS_INDEX_BUFFER: u32 = 0x0000_0004;
pub(crate) const ACCESS_RENDER_TARGET: u32 = 0x0000_0008;
pub(crate) const ACCESS_UNORDERED_ACCESS: u32 = 0x0000_0010;
pub(crate) const ACCESS_DEPTH_STENCIL_WRITE: u32 = 0x0000_0020;
pub(crate) const ACCESS_DEPTH_STENCIL_READ: u32 = 0x0000_0040;
pub(crate) const ACCESS_SHADER_RESOURCE: u32 = 0x0000_0080;
pub(crate) const ACCESS_STREAM_OUTPUT: u32 = 0x0000_0100;
pub(crate) const ACCESS_INDIRECT_ARGUMENT: u32 = 0x0000_0200;
pub(crate) const ACCESS_COPY_DEST: u32 = 0x0000_0400;
pub(crate) const ACCESS_RESOLVE_DEST: u32 = 0x0000_1000;
pub(crate) const ACCESS_RESOLVE_SOURCE: u32 = 0x0000_2000;
pub(crate) const ACCESS_RTAS_WRITE: u32 = 0x0000_8000;
pub(crate) const ACCESS_SHADING_RATE: u32 = 0x0001_0000;
pub(crate) const ACCESS_NO_ACCESS: u32 = 0x8000_0000;

/// The accesses that write.
const ACCESS_WRITE_MASK: u32 = ACCESS_RENDER_TARGET
    | ACCESS_UNORDERED_ACCESS
    | ACCESS_DEPTH_STENCIL_WRITE
    | ACCESS_STREAM_OUTPUT
    | ACCESS_COPY_DEST
    | ACCESS_RESOLVE_DEST
    | ACCESS_RTAS_WRITE;

/// Whether the narrowing is on (`LARP_SMART_BARRIERS=0`, `false`, `off` or
/// `no` turns it off; on by default). Read once.
pub(crate) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_SMART_BARRIERS")
            .ok()
            .is_none_or(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"));
        tracing::info!(smart_barriers = on, "barriers: narrowing the title's all-shading waits to the busy stages");
        on
    })
}

/// The classes of GPU work a list's tracker counts.
pub(crate) mod list_stage {
    /// Vertex, pixel and mesh shading (draws).
    pub(crate) const GFX_SHADING: u8 = 1 << 0;
    /// Compute shading (dispatches, ray queries in compute shaders).
    pub(crate) const COMPUTE: u8 = 1 << 1;
    /// Render target and depth-stencil output.
    pub(crate) const RT_DS: u8 = 1 << 2;
    /// Copies and resolves.
    pub(crate) const COPY_RESOLVE: u8 = 1 << 3;
    /// Indirect argument fetch.
    pub(crate) const INDIRECT: u8 = 1 << 4;
    /// Ray-tracing structure builds and copies.
    pub(crate) const RTAS: u8 = 1 << 5;
    /// Every class: a list's state when it opens.
    pub(crate) const ALL: u8 = 0x3F;
}

const _: () = {
    assert!(
        (list_stage::GFX_SHADING
            | list_stage::COMPUTE
            | list_stage::RT_DS
            | list_stage::COPY_RESOLVE
            | list_stage::INDIRECT
            | list_stage::RTAS)
            == list_stage::ALL
    );
};

/// What narrowing a barrier's `sync_before` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NarrowOutcome {
    /// Left as it was: no all-shading wait, or both sides busy.
    Unchanged,
    /// All shading became compute shading.
    NarrowedToCompute,
    /// All shading became vertex and pixel shading.
    NarrowedToGraphics,
    /// No shading work to wait for: the all-shading bit went.
    ElidedAllShading,
}

/// Eight 6-bit masks of [`list_stage`] classes in one word (kept in an
/// `AtomicU64` on the list):
/// - `exec_shading` (0..6): run since last drained ahead of all shading
/// - `write_srv_shading` (6..12): writes not yet made visible to shader reads
/// - `write_uav_shading` (12..18): writes not yet made visible to unordered access
/// - `write_other_shading` (18..24): writes not yet made visible to other shading accesses
/// - `exec_all` (24..30): run since last drained ahead of everything
/// - `write_all` (30..36): writes not yet made visible to everything
/// - `exec_indirect` (36..42): run since last drained ahead of indirect fetch
/// - `write_indirect` (42..48): writes not yet made visible to indirect fetch
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ListStageTracker {
    bits: u64,
}

impl ListStageTracker {
    const LANE_MASK: u64 = list_stage::ALL as u64;
    const SHIFT_EXEC_SHADING: u32 = 0;
    const SHIFT_WRITE_SRV_SHADING: u32 = 6;
    const SHIFT_WRITE_UAV_SHADING: u32 = 12;
    const SHIFT_WRITE_OTHER_SHADING: u32 = 18;
    const SHIFT_EXEC_ALL: u32 = 24;
    const SHIFT_WRITE_ALL: u32 = 30;
    const SHIFT_EXEC_INDIRECT: u32 = 36;
    const SHIFT_WRITE_INDIRECT: u32 = 42;
    const ALL_LANES_FULL: u64 = (Self::LANE_MASK << Self::SHIFT_EXEC_SHADING)
        | (Self::LANE_MASK << Self::SHIFT_WRITE_SRV_SHADING)
        | (Self::LANE_MASK << Self::SHIFT_WRITE_UAV_SHADING)
        | (Self::LANE_MASK << Self::SHIFT_WRITE_OTHER_SHADING)
        | (Self::LANE_MASK << Self::SHIFT_EXEC_ALL)
        | (Self::LANE_MASK << Self::SHIFT_WRITE_ALL)
        | (Self::LANE_MASK << Self::SHIFT_EXEC_INDIRECT)
        | (Self::LANE_MASK << Self::SHIFT_WRITE_INDIRECT);

    /// A list just opened: everything counted busy and unflushed.
    #[must_use]
    pub(crate) const fn initial() -> Self {
        Self { bits: Self::ALL_LANES_FULL }
    }

    #[must_use]
    pub(crate) const fn to_u64(self) -> u64 {
        self.bits
    }

    #[must_use]
    pub(crate) const fn from_u64(bits: u64) -> Self {
        Self { bits: bits & Self::ALL_LANES_FULL }
    }

    const fn lane(self, shift: u32) -> u8 {
        ((self.bits >> shift) & Self::LANE_MASK) as u8
    }

    /// `stages` ran (and wrote, with `writes`).
    #[must_use]
    pub(crate) const fn mark_stages(self, stages: u8, writes: bool) -> Self {
        let s = (stages & list_stage::ALL) as u64;
        let mut bits = self.bits
            | (s << Self::SHIFT_EXEC_SHADING)
            | (s << Self::SHIFT_EXEC_ALL)
            | (s << Self::SHIFT_EXEC_INDIRECT);
        if writes {
            bits |= (s << Self::SHIFT_WRITE_SRV_SHADING)
                | (s << Self::SHIFT_WRITE_UAV_SHADING)
                | (s << Self::SHIFT_WRITE_OTHER_SHADING)
                | (s << Self::SHIFT_WRITE_ALL)
                | (s << Self::SHIFT_WRITE_INDIRECT);
        }
        Self { bits }
    }

    /// Render-target and depth writes do not imply shader stores.
    #[must_use]
    pub(crate) const fn mark_graphics(self, shader_writes: bool, indirect: bool) -> Self {
        let other = list_stage::RT_DS | if indirect { list_stage::INDIRECT } else { 0 };
        self.mark_stages(other, true).mark_stages(list_stage::GFX_SHADING, shader_writes)
    }

    /// `SYNC_ALL_SHADING` in `sync_before` narrowed to the shading stages
    /// still busy or unflushed for `(access_before, sync_after,
    /// access_after)`, and what was done.
    #[must_use]
    pub(crate) const fn narrow_sync_before(
        self,
        sync_before: u32,
        access_before: u32,
        sync_after: u32,
        access_after: u32,
    ) -> (u32, NarrowOutcome) {
        const GFX_ONLY_ACCESS: u32 = ACCESS_VERTEX_BUFFER
            | ACCESS_INDEX_BUFFER
            | ACCESS_RENDER_TARGET
            | ACCESS_DEPTH_STENCIL_WRITE
            | ACCESS_DEPTH_STENCIL_READ
            | ACCESS_STREAM_OUTPUT
            | ACCESS_RESOLVE_DEST
            | ACCESS_RESOLVE_SOURCE
            | ACCESS_SHADING_RATE;
        const PURE_SHADING_SYNC: u32 = SYNC_VERTEX_SHADING
            | SYNC_PIXEL_SHADING
            | SYNC_COMPUTE_SHADING
            | SYNC_RAYTRACING
            | SYNC_ALL_SHADING
            | SYNC_NON_PIXEL_SHADING;

        if sync_before == SYNC_NONE || (sync_before & SYNC_ALL) != 0 || (sync_before & SYNC_ALL_SHADING) == 0 {
            return (sync_before, NarrowOutcome::Unchanged);
        }
        if access_before != ACCESS_NO_ACCESS && (access_before & GFX_ONLY_ACCESS) != 0 {
            return (sync_before, NarrowOutcome::Unchanged);
        }

        let ab_writes = access_before == ACCESS_COMMON
            || (access_before != ACCESS_NO_ACCESS && (access_before & ACCESS_WRITE_MASK) != 0);
        let pure_shading_after =
            sync_after != SYNC_NONE && (sync_after & SYNC_ALL) == 0 && (sync_after & !PURE_SHADING_SYNC) == 0;
        let indirect_or_shading_after = sync_after != SYNC_NONE
            && (sync_after & SYNC_ALL) == 0
            && (sync_after & SYNC_EXECUTE_INDIRECT) != 0
            && (sync_after & !(PURE_SHADING_SYNC | SYNC_EXECUTE_INDIRECT)) == 0;

        let relevant = if pure_shading_after {
            let mut r = self.lane(Self::SHIFT_EXEC_SHADING);
            if ab_writes {
                if access_after == ACCESS_COMMON {
                    r |= self.lane(Self::SHIFT_WRITE_SRV_SHADING)
                        | self.lane(Self::SHIFT_WRITE_UAV_SHADING)
                        | self.lane(Self::SHIFT_WRITE_OTHER_SHADING);
                } else {
                    if (access_after & ACCESS_SHADER_RESOURCE) != 0 {
                        r |= self.lane(Self::SHIFT_WRITE_SRV_SHADING);
                    }
                    if (access_after & ACCESS_UNORDERED_ACCESS) != 0 {
                        r |= self.lane(Self::SHIFT_WRITE_UAV_SHADING);
                    }
                    if (access_after & !(ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS | ACCESS_NO_ACCESS)) != 0 {
                        r |= self.lane(Self::SHIFT_WRITE_OTHER_SHADING);
                    }
                }
            }
            r
        } else if indirect_or_shading_after {
            // The title's execute-indirect waits are widened with compute
            // shading for the clamp (`crate::barriers` `Read::widen`): the
            // shading lanes count too whenever a shading bit is after.
            let mut r = self.lane(Self::SHIFT_EXEC_INDIRECT);
            if ab_writes {
                r |= self.lane(Self::SHIFT_WRITE_INDIRECT);
            }
            if (sync_after & PURE_SHADING_SYNC) != 0 {
                r |= self.lane(Self::SHIFT_EXEC_SHADING);
                if ab_writes {
                    if access_after == ACCESS_COMMON {
                        r |= self.lane(Self::SHIFT_WRITE_SRV_SHADING)
                            | self.lane(Self::SHIFT_WRITE_UAV_SHADING)
                            | self.lane(Self::SHIFT_WRITE_OTHER_SHADING);
                    } else {
                        if (access_after & ACCESS_SHADER_RESOURCE) != 0 {
                            r |= self.lane(Self::SHIFT_WRITE_SRV_SHADING);
                        }
                        if (access_after & ACCESS_UNORDERED_ACCESS) != 0 {
                            r |= self.lane(Self::SHIFT_WRITE_UAV_SHADING);
                        }
                        if (access_after
                            & !(ACCESS_SHADER_RESOURCE
                                | ACCESS_UNORDERED_ACCESS
                                | ACCESS_INDIRECT_ARGUMENT
                                | ACCESS_NO_ACCESS))
                            != 0
                        {
                            r |= self.lane(Self::SHIFT_WRITE_OTHER_SHADING);
                        }
                    }
                }
            }
            r
        } else {
            let e = self.lane(Self::SHIFT_EXEC_ALL);
            if ab_writes { e | self.lane(Self::SHIFT_WRITE_ALL) } else { e }
        };

        // All shading covers vertex, pixel, mesh, compute and ray-tracing
        // shaders, never structure builds (those need BUILD_RTAS or ALL).
        let has_compute = (relevant & list_stage::COMPUTE) != 0;
        let has_gfx = (relevant & list_stage::GFX_SHADING) != 0;
        let rest = sync_before & !SYNC_ALL_SHADING;
        match (has_compute, has_gfx) {
            (true, true) => (sync_before, NarrowOutcome::Unchanged),
            (true, false) => (rest | SYNC_COMPUTE_SHADING, NarrowOutcome::NarrowedToCompute),
            (false, true) => (rest | SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING, NarrowOutcome::NarrowedToGraphics),
            (false, false) => (rest, NarrowOutcome::ElidedAllShading),
        }
    }

    /// After a global barrier was recorded: the stages it drained are idle,
    /// and their writes visible to the accesses after it.
    #[must_use]
    pub(crate) const fn record_barrier(self, sync_before: u32, access_before: u32, sync_after: u32, access_after: u32) -> Self {
        self.record_barrier_inner(sync_before, access_before, sync_after, access_after, true)
    }

    /// After a texture's barrier was recorded: the stages it drained are
    /// idle, but only that texture's writes were flushed, so no write lane
    /// clears.
    #[must_use]
    pub(crate) const fn record_execution_barrier(self, sync_before: u32, sync_after: u32) -> Self {
        self.record_barrier_inner(sync_before, ACCESS_NO_ACCESS, sync_after, ACCESS_NO_ACCESS, false)
    }

    const fn record_barrier_inner(
        self,
        sync_before: u32,
        access_before: u32,
        sync_after: u32,
        access_after: u32,
        flushes_global_writes: bool,
    ) -> Self {
        if sync_before == SYNC_NONE || sync_after == SYNC_NONE {
            return self;
        }
        let drained: u8 = if (sync_before & SYNC_ALL) != 0 {
            list_stage::ALL
        } else {
            let mut d = 0u8;
            if (sync_before & SYNC_ALL_SHADING) != 0 {
                d |= list_stage::GFX_SHADING | list_stage::COMPUTE;
            }
            if (sync_before & SYNC_COMPUTE_SHADING) != 0 {
                d |= list_stage::COMPUTE;
            }
            if (sync_before & (SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING)) == (SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING) {
                d |= list_stage::GFX_SHADING;
            }
            if (sync_before & (SYNC_RENDER_TARGET | SYNC_DEPTH_STENCIL)) == (SYNC_RENDER_TARGET | SYNC_DEPTH_STENCIL) {
                d |= list_stage::RT_DS;
            }
            if (sync_before & (SYNC_COPY | SYNC_RESOLVE)) == (SYNC_COPY | SYNC_RESOLVE) {
                d |= list_stage::COPY_RESOLVE;
            }
            if (sync_before & SYNC_EXECUTE_INDIRECT) != 0 {
                d |= list_stage::INDIRECT;
            }
            if (sync_before & (SYNC_BUILD_RTAS | SYNC_COPY_RTAS)) == (SYNC_BUILD_RTAS | SYNC_COPY_RTAS) {
                d |= list_stage::RTAS;
            }
            d
        };
        if drained == 0 {
            return self;
        }

        let covers_shading_after = (sync_after & (SYNC_ALL | SYNC_ALL_SHADING)) != 0
            || (sync_after & (SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING | SYNC_COMPUTE_SHADING))
                == (SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING | SYNC_COMPUTE_SHADING);
        let covers_indirect_after = (sync_after & (SYNC_ALL | SYNC_EXECUTE_INDIRECT)) != 0;
        let covers_all_after = (sync_after & SYNC_ALL) != 0;
        let ab_writes = flushes_global_writes
            && (access_before == ACCESS_COMMON
                || (access_before != ACCESS_NO_ACCESS && (access_before & ACCESS_WRITE_MASK) != 0));

        let d = drained as u64;
        let mut bits = self.bits;
        if covers_shading_after {
            bits &= !(d << Self::SHIFT_EXEC_SHADING);
            if ab_writes {
                if access_after == ACCESS_COMMON {
                    bits &= !((d << Self::SHIFT_WRITE_SRV_SHADING)
                        | (d << Self::SHIFT_WRITE_UAV_SHADING)
                        | (d << Self::SHIFT_WRITE_OTHER_SHADING));
                } else {
                    if (access_after & ACCESS_SHADER_RESOURCE) != 0 {
                        bits &= !(d << Self::SHIFT_WRITE_SRV_SHADING);
                    }
                    if (access_after & ACCESS_UNORDERED_ACCESS) != 0 {
                        bits &= !(d << Self::SHIFT_WRITE_UAV_SHADING);
                    }
                    if (access_after & !(ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS | ACCESS_NO_ACCESS)) != 0 {
                        bits &= !(d << Self::SHIFT_WRITE_OTHER_SHADING);
                    }
                }
            }
        }
        if covers_indirect_after {
            bits &= !(d << Self::SHIFT_EXEC_INDIRECT);
            if ab_writes && (access_after == ACCESS_COMMON || (access_after & ACCESS_INDIRECT_ARGUMENT) != 0) {
                bits &= !(d << Self::SHIFT_WRITE_INDIRECT);
            }
        }
        if covers_all_after {
            bits &= !(d << Self::SHIFT_EXEC_ALL);
            if ab_writes && access_after == ACCESS_COMMON {
                bits &= !(d << Self::SHIFT_WRITE_ALL);
            }
        }
        Self { bits }
    }
}

const _: () = {
    assert!(ListStageTracker::initial().to_u64() == 0x0000_FFFF_FFFF_FFFF);
    assert!(ListStageTracker::from_u64(u64::MAX).to_u64() == ListStageTracker::initial().to_u64());
};

/// What narrowing did to one batch, for the log.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Narrowed {
    pub(crate) to_compute: u32,
    pub(crate) to_graphics: u32,
    pub(crate) elided_globals: u32,
    pub(crate) elided_textures: u32,
}

/// One global barrier of the title's (`sync` and `access`: before and
/// after) narrowed against `tracker`, the list's state before it: whether
/// it is kept (it goes when nothing is left before it). Counted in `n`.
pub(crate) fn narrow_global(tracker: ListStageTracker, sync: &mut [u32; 2], access: &[u32; 2], n: &mut Narrowed) -> bool {
    let (narrowed, outcome) = tracker.narrow_sync_before(sync[0], access[0], sync[1], access[1]);
    match outcome {
        NarrowOutcome::Unchanged => {}
        NarrowOutcome::NarrowedToCompute => {
            sync[0] = narrowed;
            n.to_compute += 1;
        }
        NarrowOutcome::NarrowedToGraphics => {
            sync[0] = narrowed;
            n.to_graphics += 1;
        }
        NarrowOutcome::ElidedAllShading => {
            if narrowed == SYNC_NONE {
                n.elided_globals += 1;
                return false;
            }
            sync[0] = narrowed;
        }
    }
    true
}

/// One texture barrier of the title's (`sync`, `access` and `layout`:
/// before and after; `flags`) narrowed against `tracker`: whether it is
/// kept (it goes when nothing is left before it, it changes no layout and
/// discards nothing). Counted in `n`.
pub(crate) fn narrow_texture(
    tracker: ListStageTracker,
    sync: &mut [u32; 2],
    access: &mut [u32; 2],
    layout: &[u32; 2],
    flags: u32,
    n: &mut Narrowed,
) -> bool {
    let (narrowed, outcome) = tracker.narrow_sync_before(sync[0], access[0], sync[1], access[1]);
    match outcome {
        NarrowOutcome::Unchanged => {}
        NarrowOutcome::NarrowedToCompute => {
            sync[0] = narrowed;
            n.to_compute += 1;
        }
        NarrowOutcome::NarrowedToGraphics => {
            sync[0] = narrowed;
            n.to_graphics += 1;
        }
        NarrowOutcome::ElidedAllShading => {
            if narrowed == SYNC_NONE && layout[0] == layout[1] && flags == 0 {
                n.elided_textures += 1;
                return false;
            }
            sync[0] = narrowed;
            if narrowed == SYNC_NONE {
                // D3D12: no sync before goes with no access before.
                access[0] = ACCESS_NO_ACCESS;
            }
        }
    }
    true
}

/// [`narrow_global`] and [`narrow_texture`] over a batch, for the tests:
/// which are kept, in `keep_global` and `keep_texture`.
#[cfg(test)]
fn narrow_batch(
    tracker: ListStageTracker,
    globals: &mut [([u32; 2], [u32; 2])],
    keep_global: &mut [bool],
    textures: &mut [([u32; 2], [u32; 2], [u32; 2], u32)],
    keep_texture: &mut [bool],
) -> Narrowed {
    let mut n = Narrowed::default();
    for ((sync, access), keep) in globals.iter_mut().zip(keep_global.iter_mut()) {
        *keep = narrow_global(tracker, sync, access, &mut n);
    }
    for ((sync, access, layout, flags), keep) in textures.iter_mut().zip(keep_texture.iter_mut()) {
        *keep = narrow_texture(tracker, sync, access, layout, *flags, &mut n);
    }
    n
}

/// The list's state after a batch was recorded: global barriers drain
/// stages and flush their writes, texture barriers drain stages only.
pub(crate) fn after_batch(
    tracker: ListStageTracker,
    globals: impl IntoIterator<Item = ([u32; 2], [u32; 2])>,
    textures: impl IntoIterator<Item = [u32; 2]>,
) -> ListStageTracker {
    let mut next = tracker;
    for (sync, access) in globals {
        next = next.record_barrier(sync[0], access[0], sync[1], access[1]);
    }
    for sync in textures {
        next = next.record_execution_barrier(sync[0], sync[1]);
    }
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graphics_without_stores_still_runs_and_writes_targets() {
        use list_stage::*;
        let idle = ListStageTracker::initial().record_barrier(SYNC_ALL, ACCESS_COMMON, SYNC_ALL, ACCESS_COMMON);
        let scope = |t: ListStageTracker| t.narrow_sync_before(
            SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE,
        ).0;
        let drain = |t: ListStageTracker| t.record_execution_barrier(SYNC_ALL_SHADING, SYNC_ALL_SHADING);
        for indirect in [false, true] {
            let other = RT_DS | if indirect { INDIRECT } else { 0 };
            let draw = idle.mark_graphics(false, indirect);
            assert_eq!(draw, idle.mark_stages(other, true).mark_stages(GFX_SHADING, false));
            assert_eq!(scope(draw), SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING);
            assert_eq!(scope(drain(draw)), SYNC_NONE);
            let writer = idle.mark_graphics(true, indirect);
            assert_eq!(writer, idle.mark_stages(other | GFX_SHADING, true));
            assert_eq!(scope(drain(writer.mark_graphics(false, indirect))), SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING);
            assert_eq!(scope(drain(draw.mark_stages(COMPUTE, true))), SYNC_COMPUTE_SHADING);
        }
    }

    #[test]
    fn internal_passes_preserve_pending_work_without_reviving_drained_stages() {
        use list_stage::*;
        let idle = ListStageTracker::initial().record_barrier(SYNC_ALL, ACCESS_COMMON, SYNC_ALL, ACCESS_COMMON);
        let wait = |t: ListStageTracker| t.narrow_sync_before(
            SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE,
        ).0;
        let plane = GFX_SHADING | RT_DS | COPY_RESOLVE;
        let build = RTAS | COMPUTE | COPY_RESOLVE;
        let graphics = idle.mark_stages(plane, true);
        let compute = idle.mark_stages(build, true);
        assert_eq!(wait(graphics), SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING);
        assert_eq!(wait(compute), SYNC_COMPUTE_SHADING);
        assert_eq!(wait(graphics.mark_stages(build, true)), SYNC_ALL_SHADING);
        assert_eq!(wait(compute.mark_stages(plane, true)), SYNC_ALL_SHADING);
    }

    #[test]
    fn list_stage_tracker_narrows_compute_and_gfx_chains_safely() {
        // 1. A fresh list counts everything busy.
        let mut t = ListStageTracker::initial();
        let (sb, out) =
            t.narrow_sync_before(SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE);
        assert_eq!(sb, SYNC_ALL_SHADING);
        assert_eq!(out, NarrowOutcome::Unchanged);
        t = t.record_barrier(sb, ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE);

        // 2. A compute dispatch after a shading drain: compute only.
        t = t.mark_stages(list_stage::COMPUTE, true);
        let (sb2, out2) =
            t.narrow_sync_before(SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE);
        assert_eq!(sb2, SYNC_COMPUTE_SHADING);
        assert_eq!(out2, NarrowOutcome::NarrowedToCompute);
        t = t.record_barrier(sb2, ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE);

        // 3. Graphics writes flushed for shader reads only, not for unordered
        //    access: an unordered-access to unordered-access barrier keeps all shading.
        t = t.mark_stages(list_stage::COMPUTE, true);
        let (sb3, out3) =
            t.narrow_sync_before(SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS);
        assert_eq!(sb3, SYNC_ALL_SHADING);
        assert_eq!(out3, NarrowOutcome::Unchanged);
        t = t.record_barrier(sb3, ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS);
        t = t.mark_stages(list_stage::COMPUTE, true);
        let (sb4, out4) =
            t.narrow_sync_before(SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS);
        assert_eq!(sb4, SYNC_COMPUTE_SHADING);
        assert_eq!(out4, NarrowOutcome::NarrowedToCompute);

        // 4. The first execute-indirect wait keeps all shading; once flushed,
        //    a compute cull before execute-indirect narrows.
        let ind_after = SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING;
        let ind_access = ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE;
        let (sb_ind, out_ind) = t.narrow_sync_before(SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, ind_after, ind_access);
        assert_eq!(sb_ind, SYNC_ALL_SHADING);
        assert_eq!(out_ind, NarrowOutcome::Unchanged);
        t = t.record_barrier(sb_ind, ACCESS_UNORDERED_ACCESS, ind_after, ind_access);
        t = t.mark_stages(list_stage::COMPUTE, true);
        let (sb_ind2, out_ind2) = t.narrow_sync_before(SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, ind_after, ind_access);
        assert_eq!(sb_ind2, SYNC_COMPUTE_SHADING);
        assert_eq!(out_ind2, NarrowOutcome::NarrowedToCompute);

        // 5. Graphics after a shading drain narrows to vertex and pixel.
        let mut tg = ListStageTracker::initial();
        tg = tg.record_barrier(SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE);
        tg = tg.mark_stages(list_stage::GFX_SHADING, true);
        let (sb_gfx, out_gfx) =
            tg.narrow_sync_before(SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE);
        assert_eq!(sb_gfx, SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING);
        assert_eq!(out_gfx, NarrowOutcome::NarrowedToGraphics);
        tg = tg.record_barrier(sb_gfx, ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE);

        // 6. No shading since the last drain: the all-shading bit goes.
        let (sb_noop, out_noop) =
            tg.narrow_sync_before(SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE, SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS);
        assert_eq!(sb_noop, SYNC_NONE);
        assert_eq!(out_noop, NarrowOutcome::ElidedAllShading);

        // 7. A texture's barrier never clears other resources' write lanes.
        let mut tt = tg;
        tt = tt.mark_stages(list_stage::COMPUTE, true);
        tt = tt.record_execution_barrier(SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING);
        let (sb_tex, out_tex) =
            tt.narrow_sync_before(SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE);
        assert_eq!(sb_tex, SYNC_COMPUTE_SHADING);
        assert_eq!(out_tex, NarrowOutcome::NarrowedToCompute);
    }

    #[test]
    fn marking_everything_busy_stops_all_narrowing() {
        // Foreign passes count as everything (`mark_all_stages_dirty`).
        let mut t = ListStageTracker::initial();
        t = t.record_barrier(SYNC_ALL, ACCESS_COMMON, SYNC_ALL, ACCESS_COMMON);
        assert_eq!(t.to_u64(), 0);
        t = ListStageTracker::initial();
        for (ab, sa, aa) in [
            (ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE),
            (ACCESS_SHADER_RESOURCE, SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS),
            (ACCESS_UNORDERED_ACCESS, SYNC_EXECUTE_INDIRECT, ACCESS_INDIRECT_ARGUMENT),
            (ACCESS_COMMON, SYNC_COPY, ACCESS_COPY_DEST),
        ] {
            assert_eq!(t.narrow_sync_before(SYNC_ALL_SHADING, ab, sa, aa).1, NarrowOutcome::Unchanged);
        }
    }

    #[test]
    fn graphics_only_accesses_and_full_waits_are_never_narrowed() {
        let mut t = ListStageTracker::initial();
        t = t.record_barrier(SYNC_ALL, ACCESS_COMMON, SYNC_ALL, ACCESS_COMMON);
        // A render target before, or SYNC_ALL: left alone even on an idle list.
        assert_eq!(
            t.narrow_sync_before(SYNC_ALL_SHADING, ACCESS_RENDER_TARGET, SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE).1,
            NarrowOutcome::Unchanged
        );
        assert_eq!(
            t.narrow_sync_before(SYNC_ALL, ACCESS_COMMON, SYNC_ALL, ACCESS_COMMON).1,
            NarrowOutcome::Unchanged
        );
        // Bits beside all shading are kept.
        let (sb, out) = t.narrow_sync_before(
            SYNC_ALL_SHADING | SYNC_COPY,
            ACCESS_UNORDERED_ACCESS,
            SYNC_ALL_SHADING,
            ACCESS_SHADER_RESOURCE,
        );
        assert_eq!((sb, out), (SYNC_COPY, NarrowOutcome::ElidedAllShading));
    }

    #[test]
    fn batches_drop_only_barriers_left_with_nothing() {
        let mut t = ListStageTracker::initial();
        t = t.record_barrier(SYNC_ALL, ACCESS_COMMON, SYNC_ALL, ACCESS_COMMON);
        let mut globals = [
            ([SYNC_ALL_SHADING, SYNC_ALL_SHADING], [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE]),
            ([SYNC_ALL_SHADING | SYNC_COPY, SYNC_ALL_SHADING], [ACCESS_COMMON, ACCESS_COMMON]),
        ];
        let mut keep_g = [true; 2];
        let mut textures = [
            // Same layout, no flags: dropped.
            ([SYNC_ALL_SHADING, SYNC_ALL_SHADING], [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE], [3, 3], 0),
            // A layout change stays, with no sync or access before.
            ([SYNC_ALL_SHADING, SYNC_ALL_SHADING], [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE], [3, 6], 0),
        ];
        let mut keep_t = [true; 2];
        let n = narrow_batch(t, &mut globals, &mut keep_g, &mut textures, &mut keep_t);
        assert_eq!(keep_g, [false, true]);
        assert_eq!(globals[1].0[0], SYNC_COPY);
        assert_eq!(keep_t, [false, true]);
        assert_eq!(textures[1].0[0], SYNC_NONE);
        assert_eq!(textures[1].1[0], ACCESS_NO_ACCESS);
        assert_eq!((n.elided_globals, n.elided_textures), (1, 1));
        // With compute busy nothing is dropped and all shading narrows.
        let busy = t.mark_stages(list_stage::COMPUTE, true);
        let mut globals = [([SYNC_ALL_SHADING, SYNC_ALL_SHADING], [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE])];
        let mut keep_g = [true];
        let n = narrow_batch(busy, &mut globals, &mut keep_g, &mut [], &mut []);
        assert_eq!(keep_g, [true]);
        assert_eq!(globals[0].0[0], SYNC_COMPUTE_SHADING);
        assert_eq!(n.to_compute, 1);
        let after = after_batch(busy, globals, []);
        assert_eq!(
            after.narrow_sync_before(SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE).1,
            NarrowOutcome::ElidedAllShading
        );
    }

    #[test]
    fn list_stage_tracker_randomized_history_oracle_and_mutation_proof() {
        // A per-command history: every stage run and write, and which
        // barriers ordered and flushed it.
        #[derive(Clone, Copy)]
        struct Cmd {
            stage: u8,
            exec_synced_shading: bool,
            exec_synced_indirect: bool,
            exec_synced_all: bool,
            write_synced_srv: bool,
            write_synced_uav: bool,
            write_synced_other: bool,
            write_synced_indirect: bool,
            write_synced_all: bool,
        }
        fn fresh(stage: u8, synced: bool) -> Cmd {
            Cmd {
                stage,
                exec_synced_shading: false,
                exec_synced_indirect: false,
                exec_synced_all: false,
                write_synced_srv: synced,
                write_synced_uav: synced,
                write_synced_other: synced,
                write_synced_indirect: synced,
                write_synced_all: synced,
            }
        }
        fn sync_covers_stage(sync: u32, stage: u8) -> bool {
            if (sync & SYNC_ALL) != 0 {
                return true;
            }
            match stage {
                list_stage::GFX_SHADING => {
                    (sync & SYNC_ALL_SHADING) != 0
                        || (sync & (SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING)) == (SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING)
                }
                list_stage::COMPUTE => (sync & (SYNC_ALL_SHADING | SYNC_COMPUTE_SHADING)) != 0,
                _ => false,
            }
        }
        fn run_oracle(seed: u64, mutate_drop_uav_vis: bool, mutate_tex_clears_writes: bool) -> Result<(), &'static str> {
            let mut rng = seed;
            let mut next = || {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                rng
            };
            let mut tracker = ListStageTracker::initial();
            // Unknown work of the lists before (graphics and compute, with writes).
            let mut history = vec![fresh(list_stage::GFX_SHADING, false), fresh(list_stage::COMPUTE, false)];
            let barriers: [(u32, u32, u32, u32, bool); 9] = [
                (SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE, true),
                (SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, true),
                (SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE, SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, true),
                (SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, SYNC_EXECUTE_INDIRECT, ACCESS_INDIRECT_ARGUMENT, true),
                (
                    SYNC_ALL_SHADING,
                    ACCESS_UNORDERED_ACCESS,
                    SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING,
                    ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE,
                    true,
                ),
                (SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, SYNC_COPY, 0x0000_0800, true),
                (SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET, SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE, false),
                (SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE, false),
                (SYNC_ALL, ACCESS_COMMON, SYNC_ALL, ACCESS_COMMON, true),
            ];
            for _ in 0..3_000 {
                let r = next();
                if (r & 3) != 0 {
                    let stage = match (r >> 2) % 4 {
                        0 => list_stage::COMPUTE,
                        1 => list_stage::GFX_SHADING,
                        2 => list_stage::RTAS,
                        _ => list_stage::COPY_RESOLVE,
                    };
                    let writes = ((r >> 5) & 1) != 0;
                    tracker = tracker.mark_stages(stage, writes);
                    if stage == list_stage::COMPUTE || stage == list_stage::GFX_SHADING {
                        history.push(fresh(stage, !writes));
                    }
                } else {
                    let (sb, ab, sa, aa, is_global) = barriers[((r >> 4) as usize) % barriers.len()];
                    let (mut narrowed, _) = tracker.narrow_sync_before(sb, ab, sa, aa);
                    if mutate_drop_uav_vis
                        && sb == SYNC_ALL_SHADING
                        && ab == ACCESS_UNORDERED_ACCESS
                        && aa == ACCESS_UNORDERED_ACCESS
                    {
                        narrowed = SYNC_COMPUTE_SHADING;
                    }
                    let ab_writes = ab == ACCESS_COMMON || (ab != ACCESS_NO_ACCESS && (ab & ACCESS_WRITE_MASK) != 0);
                    let pure_shading = sa == SYNC_ALL_SHADING;
                    let ind_only = sa == SYNC_EXECUTE_INDIRECT;
                    let ind_and_cs = sa == (SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING);
                    for cmd in &history {
                        if !sync_covers_stage(sb, cmd.stage) {
                            continue;
                        }
                        let needs_sync = if pure_shading {
                            !cmd.exec_synced_shading
                                || (ab_writes
                                    && ((aa == ACCESS_SHADER_RESOURCE && !cmd.write_synced_srv)
                                        || (aa == ACCESS_UNORDERED_ACCESS && !cmd.write_synced_uav)
                                        || (aa == ACCESS_COMMON
                                            && (!cmd.write_synced_srv || !cmd.write_synced_uav || !cmd.write_synced_other))))
                        } else if ind_only {
                            !cmd.exec_synced_indirect || (ab_writes && !cmd.write_synced_indirect)
                        } else if ind_and_cs {
                            !cmd.exec_synced_indirect
                                || !cmd.exec_synced_shading
                                || (ab_writes && (!cmd.write_synced_indirect || !cmd.write_synced_srv))
                        } else {
                            !cmd.exec_synced_all || (ab_writes && !cmd.write_synced_all)
                        };
                        if needs_sync && !sync_covers_stage(narrowed, cmd.stage) {
                            return Err("missed required producer stage in narrowed sync_before");
                        }
                    }
                    let covers_shading = sa == SYNC_ALL_SHADING || sa == SYNC_ALL;
                    let covers_indirect = (sa & (SYNC_ALL | SYNC_EXECUTE_INDIRECT)) != 0;
                    let covers_all = sa == SYNC_ALL;
                    for cmd in &mut history {
                        if sync_covers_stage(narrowed, cmd.stage) {
                            if covers_shading {
                                cmd.exec_synced_shading = true;
                                if is_global && ab_writes {
                                    if aa == ACCESS_COMMON || (aa & ACCESS_SHADER_RESOURCE) != 0 {
                                        cmd.write_synced_srv = true;
                                    }
                                    if aa == ACCESS_COMMON || (aa & ACCESS_UNORDERED_ACCESS) != 0 {
                                        cmd.write_synced_uav = true;
                                    }
                                    if aa == ACCESS_COMMON {
                                        cmd.write_synced_other = true;
                                    }
                                }
                            }
                            if covers_indirect {
                                cmd.exec_synced_indirect = true;
                                if is_global && ab_writes && (aa == ACCESS_COMMON || (aa & ACCESS_INDIRECT_ARGUMENT) != 0) {
                                    cmd.write_synced_indirect = true;
                                }
                            }
                            if covers_all {
                                cmd.exec_synced_all = true;
                                if is_global && ab_writes && aa == ACCESS_COMMON {
                                    cmd.write_synced_all = true;
                                }
                            }
                        }
                    }
                    tracker = if is_global || mutate_tex_clears_writes {
                        tracker.record_barrier(narrowed, ab, sa, aa)
                    } else {
                        tracker.record_execution_barrier(narrowed, sa)
                    };
                }
            }
            Ok(())
        }

        assert_eq!(run_oracle(0x5EED_6A01, false, false), Ok(()));
        assert_eq!(run_oracle(0x5EED_6A02, false, false), Ok(()));
        assert_eq!(run_oracle(0x5EED_6A03, false, false), Ok(()));
        // Mutations: ignoring unordered-access visibility, or clearing write
        // lanes on a texture's barrier, are caught.
        assert!(run_oracle(0x5EED_6A01, true, false).is_err());
        assert!(run_oracle(0x5EED_6A01, false, true).is_err());
    }
}
