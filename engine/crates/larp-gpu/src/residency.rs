//! WDDM video memory residency priorities (`ID3D12Device1::SetResidencyPriority`).
//!
//! Every D3D12 heap and committed resource starts at
//! `D3D12_RESIDENCY_PRIORITY_NORMAL`. Near the card's budget the video memory
//! manager then treats render targets, depth buffers, frame generation
//! surfaces and the layer's working buffers like cold streamed textures and
//! staging memory, and may move hot frame resources to the PC's memory, read
//! across PCIe from then on.
//!
//! Four tiers, inside D3D12's guaranteed range (`LOW` to `HIGH`; `MAXIMUM` is
//! not guaranteed everywhere):
//!
//! - [`Priority::Critical`] (`HIGH`): committed render targets and depth
//!   textures, depth twins, frame generation, sharpening and DLSS 5 surfaces,
//!   and the card's heaps of placed buffers.
//! - [`Priority::Elevated`] (between `NORMAL` and `HIGH`): committed
//!   unordered-access textures and card buffers, heaps used whole by one
//!   such buffer, and CPU-visible card memory (`GPU_UPLOAD`).
//! - untouched `NORMAL`: read-only and streamed textures, so the manager
//!   trims cold streamed textures before hot targets.
//! - [`Priority::Low`] (`LOW`): the PC's memory: upload, read-back and
//!   shared buffers and heaps.
//!
//! Applied where the layer counts what it makes (`crate::hostmem`'s
//! `committed` and `heap`, `crate::heaps`' heaps), so a new committed
//! resource or heap gets its tier without a call of its own. Never on placed
//! resources (D3D12 takes the priority of their heap).
//!
//! Ported 2026-12-07 from VictoryX 2026.12.08-r6
//! (github.com/VictoryX-dev/VictoryX, `vx-gpu/src/residency.rs`,
//! GPL-3.0-or-later), its tiers kept; placed where this engine counts its
//! memory instead of at each creation. On by default;
//! `LARP_RESIDENCY_PRIORITY=0` (or `off`, `false`, `no`) leaves every
//! priority at the default.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows::Win32::Foundation::{E_NOINTERFACE, E_NOTIMPL};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_CPU_PAGE_PROPERTY_NOT_AVAILABLE, D3D12_CPU_PAGE_PROPERTY_UNKNOWN, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_CUSTOM, D3D12_HEAP_TYPE_GPU_UPLOAD, D3D12_MEMORY_POOL_L1, D3D12_RESIDENCY_PRIORITY,
    D3D12_RESIDENCY_PRIORITY_HIGH, D3D12_RESIDENCY_PRIORITY_LOW, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
    D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, ID3D12Device1,
    ID3D12Pageable,
};
use windows::core::Interface;

use crate::hostmem::{Place, Pool};

/// Between `D3D12_RESIDENCY_PRIORITY_NORMAL` (`0x7800_0000`) and
/// `D3D12_RESIDENCY_PRIORITY_HIGH` (`0xA001_0000`).
const PRIORITY_ELEVATED: D3D12_RESIDENCY_PRIORITY = D3D12_RESIDENCY_PRIORITY(0x9000_0000_u32 as i32);

/// A residency tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Priority {
    Critical,
    Elevated,
    Low,
}

impl Priority {
    const fn raw(self) -> D3D12_RESIDENCY_PRIORITY {
        match self {
            Self::Critical => D3D12_RESIDENCY_PRIORITY_HIGH,
            Self::Elevated => PRIORITY_ELEVATED,
            Self::Low => D3D12_RESIDENCY_PRIORITY_LOW,
        }
    }

    const fn bucket(self) -> usize {
        match self {
            Self::Critical => 0,
            Self::Elevated => 1,
            Self::Low => 2,
        }
    }
}

/// Priorities set by tier (`[Critical, Elevated, Low]`), then failures.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Cleared once the runtime says the call is not there.
static SUPPORTED: AtomicBool = AtomicBool::new(true);

fn flag_on(value: Option<&std::ffi::OsStr>) -> bool {
    value.and_then(|v| v.to_str()).map(str::trim).is_none_or(|v| {
        v != "0" && !v.eq_ignore_ascii_case("off") && !v.eq_ignore_ascii_case("false") && !v.eq_ignore_ascii_case("no")
    })
}

/// Whether priorities are set (`LARP_RESIDENCY_PRIORITY`, on by default).
fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = flag_on(std::env::var_os("LARP_RESIDENCY_PRIORITY").as_deref());
        tracing::info!(on, "residency: tiered video memory residency priorities (LARP_RESIDENCY_PRIORITY)");
        on
    })
}

/// The tier of a committed resource of `desc` made in a heap of `heap`'s
/// properties for `pool`; `None` leaves it at the default.
pub(crate) fn for_committed(pool: Pool, heap: &D3D12_HEAP_PROPERTIES, desc: &D3D12_RESOURCE_DESC) -> Option<Priority> {
    if pool == Pool::Diagnostics {
        return None;
    }
    if crate::hostmem::place_of(heap) == Place::Pc {
        return Some(Priority::Low);
    }
    if matches!(pool, Pool::FrameGen | Pool::Sharpen) {
        return Some(Priority::Critical);
    }
    let flags = desc.Flags;
    let target = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER && flags.0 & target.0 != 0 {
        return Some(Priority::Critical);
    }
    if flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0 || cpu_visible_card(heap) {
        return Some(Priority::Elevated);
    }
    None
}

/// The tier of a heap made for `pool` and used whole by it, at `place`.
pub(crate) fn for_heap(pool: Pool, place: Place) -> Option<Priority> {
    match (place, pool) {
        (_, Pool::Diagnostics) => None,
        (Place::Pc, _) => Some(Priority::Low),
        // The alias pool's heaps and streamed textures keep the default, as
        // VictoryX leaves them.
        (Place::Card, Pool::AliasPool | Pool::Streamed) => None,
        // A buffer over a heap of its own (`Host::uav_buffer_in_heap`).
        (Place::Card, _) => Some(Priority::Elevated),
    }
}

/// Card memory the CPU maps (`GPU_UPLOAD`, or a custom heap in the card's
/// pool with CPU pages).
fn cpu_visible_card(heap: &D3D12_HEAP_PROPERTIES) -> bool {
    heap.Type == D3D12_HEAP_TYPE_GPU_UPLOAD
        || (heap.Type == D3D12_HEAP_TYPE_CUSTOM
            && heap.MemoryPoolPreference == D3D12_MEMORY_POOL_L1
            && heap.CPUPageProperty != D3D12_CPU_PAGE_PROPERTY_NOT_AVAILABLE
            && heap.CPUPageProperty != D3D12_CPU_PAGE_PROPERTY_UNKNOWN)
}

/// Sets `pageable`'s (a committed resource's or a heap's) priority, through
/// the device that made it (never `crate::host::host`, which a resource the
/// host makes while it is being made would wait on).
pub(crate) fn set<T: Interface>(pageable: &T, priority: Priority) {
    if !enabled() || !SUPPORTED.load(Ordering::Relaxed) {
        return;
    }
    let Ok(pageable) = pageable.cast::<ID3D12Pageable>() else {
        return;
    };
    let mut device1: Option<ID3D12Device1> = None;
    // SAFETY: a plain query of a live object into a local.
    let got = unsafe { pageable.GetDevice(&mut device1) };
    let Some(device1) = got.ok().and(device1) else {
        if SUPPORTED.swap(false, Ordering::Relaxed) {
            tracing::info!("residency: no ID3D12Device1; priorities left at the default");
        }
        return;
    };
    let objects = [Some(pageable)];
    let priorities = [priority.raw()];
    // SAFETY: one live pageable and its priority, arrays of one.
    match unsafe { device1.SetResidencyPriority(1, objects.as_ptr(), priorities.as_ptr()) } {
        Ok(()) => {
            COUNTS[priority.bucket()].fetch_add(1, Ordering::Relaxed);
        }
        Err(e) if e.code() == E_NOTIMPL || e.code() == E_NOINTERFACE => {
            if SUPPORTED.swap(false, Ordering::Relaxed) {
                tracing::info!(error = %e, "residency: SetResidencyPriority is not there; priorities left at the default");
            }
        }
        Err(e) => {
            COUNTS[3].fetch_add(1, Ordering::Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::debug!(error = %e, ?priority, "residency: SetResidencyPriority failed (said once)");
            }
        }
    }
}

/// Priorities set so far by tier (`[Critical, Elevated, Low]`) and the
/// failures, for the memory line.
pub(crate) fn counts() -> [u64; 4] {
    std::array::from_fn(|i| COUNTS[i].load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use windows::Win32::Graphics::Direct3D12::{
        D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_GPU_UPLOAD, D3D12_HEAP_TYPE_READBACK,
        D3D12_HEAP_TYPE_UPLOAD, D3D12_RESIDENCY_PRIORITY_HIGH, D3D12_RESIDENCY_PRIORITY_LOW,
        D3D12_RESIDENCY_PRIORITY_MAXIMUM, D3D12_RESIDENCY_PRIORITY_MINIMUM, D3D12_RESIDENCY_PRIORITY_NORMAL,
        D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_FLAGS,
    };

    use super::{Priority, flag_on, for_committed, for_heap};
    use crate::hostmem::{Place, Pool};

    fn heap(kind: windows::Win32::Graphics::Direct3D12::D3D12_HEAP_TYPE) -> D3D12_HEAP_PROPERTIES {
        D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() }
    }

    fn desc(texture: bool, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: if texture { D3D12_RESOURCE_DIMENSION_TEXTURE2D } else { D3D12_RESOURCE_DIMENSION_BUFFER },
            Flags: flags,
            ..Default::default()
        }
    }

    #[test]
    fn on_unless_switched_off() {
        assert!(flag_on(None));
        assert!(flag_on(Some(OsStr::new(""))));
        assert!(flag_on(Some(OsStr::new("1"))));
        for off in ["0", "off", "OFF", "false", "no", " 0 ", "\tfalse "] {
            assert!(!flag_on(Some(OsStr::new(off))), "{off:?}");
        }
    }

    #[test]
    fn tiers_stay_inside_the_guaranteed_range_in_order() {
        let [min, low, normal, elevated, critical, max] = [
            D3D12_RESIDENCY_PRIORITY_MINIMUM,
            Priority::Low.raw(),
            D3D12_RESIDENCY_PRIORITY_NORMAL,
            Priority::Elevated.raw(),
            Priority::Critical.raw(),
            D3D12_RESIDENCY_PRIORITY_MAXIMUM,
        ]
        .map(|p| p.0 as u32);
        assert_eq!(low, D3D12_RESIDENCY_PRIORITY_LOW.0 as u32);
        assert_eq!(critical, D3D12_RESIDENCY_PRIORITY_HIGH.0 as u32);
        assert!(min < low && low < normal && normal < elevated && elevated < critical && critical < max);
    }

    #[test]
    fn committed_resources_get_their_tier() {
        let card = heap(D3D12_HEAP_TYPE_DEFAULT);
        let rt = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
        let ds = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let none = D3D12_RESOURCE_FLAG_NONE;
        // Targets and depth: critical; unordered access: elevated; read-only: default.
        assert_eq!(for_committed(Pool::Textures, &card, &desc(true, rt)), Some(Priority::Critical));
        assert_eq!(for_committed(Pool::Textures, &card, &desc(true, ds)), Some(Priority::Critical));
        assert_eq!(for_committed(Pool::Textures, &card, &desc(true, uav)), Some(Priority::Elevated));
        assert_eq!(for_committed(Pool::Textures, &card, &desc(true, none)), None);
        // Card buffers: elevated when shaders write them, else the default.
        assert_eq!(for_committed(Pool::Copies, &card, &desc(false, uav)), Some(Priority::Elevated));
        assert_eq!(for_committed(Pool::Copies, &card, &desc(false, none)), None);
        // The PC's memory: low, whatever the pool.
        for kind in [D3D12_HEAP_TYPE_UPLOAD, D3D12_HEAP_TYPE_READBACK] {
            assert_eq!(for_committed(Pool::Upload, &heap(kind), &desc(false, none)), Some(Priority::Low));
        }
        // CPU-visible card memory: elevated.
        assert_eq!(
            for_committed(Pool::Copies, &heap(D3D12_HEAP_TYPE_GPU_UPLOAD), &desc(false, none)),
            Some(Priority::Elevated)
        );
        // Frame generation and sharpening surfaces: critical; diagnostics: untouched.
        assert_eq!(for_committed(Pool::FrameGen, &card, &desc(true, none)), Some(Priority::Critical));
        assert_eq!(for_committed(Pool::Sharpen, &card, &desc(true, uav)), Some(Priority::Critical));
        assert_eq!(for_committed(Pool::Diagnostics, &heap(D3D12_HEAP_TYPE_READBACK), &desc(false, none)), None);
    }

    #[test]
    fn whole_heaps_get_their_tier() {
        assert_eq!(for_heap(Pool::FedHeap, Place::Card), Some(Priority::Elevated));
        assert_eq!(for_heap(Pool::Copies, Place::Pc), Some(Priority::Low));
        assert_eq!(for_heap(Pool::AliasPool, Place::Card), None);
        assert_eq!(for_heap(Pool::Diagnostics, Place::Pc), None);
    }
}
