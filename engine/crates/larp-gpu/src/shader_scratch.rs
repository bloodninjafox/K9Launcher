use std::ops::{Deref, DerefMut};
use std::os::windows::ffi::OsStrExt;
use std::ptr::{NonNull, null_mut};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

const CHUNK_BYTES: usize = 16 * 1024;
pub(crate) const MAX_LEASE_BYTES: usize = 512 * 1024;
const BANK_BYTES: usize = CHUNK_BYTES * u64::BITS as usize;
const ARENA_BYTES: usize = 2 * BANK_BYTES;
const _: () = assert!(MAX_LEASE_BYTES.div_ceil(CHUNK_BYTES) < u64::BITS as usize);

struct Pool {
    base: NonNull<u8>,
    available: AtomicU64,
}

// SAFETY: the arena has process lifetime. Only leases access its bytes and
// each set bit can be claimed by just one worker at a time.
unsafe impl Send for Pool {}
// SAFETY: distinct leases cover disjoint slots; releasing a slot publishes
// those byte writes before another worker can claim it.
unsafe impl Sync for Pool {}

static POOL: OnceLock<Option<[Pool; 2]>> = OnceLock::new();
const HISTORY: usize = 1 << 18;
static STREAM: OnceLock<&'static [AtomicU8]> = OnceLock::new();

/// Only an admission hint. Callers must check the complete key on every hit.
pub fn admit_stream_record(tag: u64, decoded: bool, len: u32) -> bool {
    let Some(table) = STREAM.get() else { return true };
    let class = usize::from(decoded) * 32 + len.max(1).ilog2() as usize;
    let policy = table[class].load(Ordering::Relaxed);
    if policy == 0 { return true; }
    let cell = &table[64 + (tag as usize & (HISTORY - 1))];
    remember(cell, policy, (tag >> 56) as u8)
}

fn remember(cell: &AtomicU8, policy: u8, tag: u8) -> bool {
    // Every cell belongs to one locked cache shard (same low fingerprint bits).
    // For third-use admission, pack the second sighting into the top bit.
    let previous = cell.load(Ordering::Relaxed);
    let tag = if policy == 2 { tag & 0x7f } else { tag }.max(1);
    if policy == 2 && previous == tag {
        cell.store(tag | 0x80, Ordering::Relaxed);
        return false;
    }
    if previous == (if policy == 2 { tag | 0x80 } else { tag }) {
        return true;
    }
    cell.store(tag, Ordering::Relaxed);
    false
}

#[test]
fn goose_admission_keeps_second_and_third_use_distinct() {
    for tag in 0..=u8::MAX {
        for policy in [1, 2] {
            let cell = AtomicU8::new(0);
            assert!(!remember(&cell, policy, tag));
            assert_eq!(remember(&cell, policy, tag), policy == 1);
            assert!(remember(&cell, policy, tag));
            assert!(remember(&cell, policy, tag));
            assert!(!remember(&cell, policy, tag ^ 64));
            assert!(!remember(&cell, policy, tag));
        }
    }
}

/// Called on the game/device owner before starting pipeline workers.
pub(crate) fn init(use_goose: bool) -> bool {
    POOL.get_or_init(|| {
        let base = if use_goose {
            goose_base()?
        } else {
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(ARENA_BYTES).ok()?;
            bytes.resize(ARENA_BYTES, 0u8);
            NonNull::from(bytes.leak()).cast()
        };
        Some(std::array::from_fn(|i| Pool {
            // SAFETY: each bank occupies exactly half the verified allocation.
            base: unsafe { base.add(i * BANK_BYTES) },
            available: AtomicU64::new(u64::MAX),
        }))
    })
    .is_some()
}

/// A bounded, nonblocking scratch lease. Contents may be from a previous use.
pub(crate) fn lease(len: usize) -> Option<Lease> {
    if len == 0 || len > MAX_LEASE_BYTES {
        return None;
    }
    let pools = POOL.get()?.as_ref()?;
    let first = usize::from(len > 2 * CHUNK_BYTES);
    claim(&pools[first], len).or_else(|| claim(&pools[1 - first], len))
}

fn claim(pool: &'static Pool, len: usize) -> Option<Lease> {
    let chunks = len.div_ceil(CHUNK_BYTES);
    let mut mask = 0;
    pool.available
        .fetch_update(Ordering::Acquire, Ordering::Relaxed, |available| {
            // A start survives each shift only if the entire run is free.
            let mut starts = available;
            let mut run = 1;
            while run < chunks && starts != 0 {
                let step = run.min(chunks - run);
                starts &= starts >> step;
                run += step;
            }
            let start = starts.trailing_zeros();
            if start == u64::BITS {
                return None;
            }
            mask = ((1u64 << chunks) - 1) << start;
            Some(available & !mask)
        })
        .ok()?;
    Some(Lease { pool, mask, len })
}

pub(crate) struct Lease {
    pool: &'static Pool,
    mask: u64,
    len: usize,
}

impl Lease {
    fn pointer(&self) -> *mut u8 {
        // SAFETY: the first set bit is the start of this lease's claimed run.
        unsafe {
            self.pool
                .base
                .as_ptr()
                .add(self.mask.trailing_zeros() as usize * CHUNK_BYTES)
        }
    }
}

impl Deref for Lease {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: the initialized slot remains leased for the life of this borrow.
        unsafe { std::slice::from_raw_parts(self.pointer(), self.len) }
    }
}

impl DerefMut for Lease {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: the lease uniquely owns this slot, and this borrow is exclusive.
        unsafe { std::slice::from_raw_parts_mut(self.pointer(), self.len) }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.pool.available.fetch_or(self.mask, Ordering::Release);
    }
}

struct Library(HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: this guard owns one LoadLibraryExW reference.
        unsafe { FreeLibrary(self.0) };
    }
}

fn goose_base() -> Option<NonNull<u8>> {
    let path = std::env::current_exe()
        .ok()?
        .with_file_name("shared-scratch.dll");
    if !path.is_absolute() {
        return None;
    }
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the path is absolute and NUL terminated. DLL dependency search
    // is restricted to the executable's directory and System32.
    let module = unsafe {
        LoadLibraryExW(
            path.as_ptr(),
            null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return None;
    }
    let library = Library(module);
    type Init = unsafe extern "C" fn(i32, *mut *mut std::ffi::c_char);
    type Exit = unsafe extern "C" fn();
    type Open = unsafe extern "C" fn() -> u64;
    type Size = unsafe extern "C" fn() -> i64;
    // SAFETY: these ABI signatures come from the Goose slab's generated header.
    let (init, exit, open, size): (Init, Exit, Open, Size) = unsafe {
        (
            std::mem::transmute(GetProcAddress(library.0, c"goose_init".as_ptr().cast())?),
            std::mem::transmute(GetProcAddress(library.0, c"goose_exit".as_ptr().cast())?),
            std::mem::transmute(GetProcAddress(library.0, c"k9_slab_open".as_ptr().cast())?),
            std::mem::transmute(GetProcAddress(library.0, c"k9_slab_size".as_ptr().cast())?),
        )
    };
    // SAFETY: init and open run once on the owner thread. Open supplies an
    // initialized banks. Workers use the leased bytes without calling Goose.
    let base = unsafe {
        init(0, null_mut());
        let address = open() as *mut u8;
        if size() == ARENA_BYTES as i64 {
            NonNull::new(address)
        } else {
            None
        }
    };
    if base.is_some() {
        // Only the Goose owner thread can call its exports. The optional
        // history is disjoint from leases and stays fixed for the DLL lifetime.
        unsafe {
            if let (Some(open), Some(size)) = (
                GetProcAddress(library.0, c"k9_stream_open".as_ptr().cast()),
                GetProcAddress(library.0, c"k9_stream_size".as_ptr().cast()),
            ) {
                let open: Open = std::mem::transmute(open);
                let size: Size = std::mem::transmute(size);
                let address = open() as *const AtomicU8;
                if !address.is_null() && size() == (64 + HISTORY) as i64 {
                    let table = std::slice::from_raw_parts(address, 64 + HISTORY);
                    let _ = STREAM.set(table);
                    let third_use = table[..64].iter().filter(|v| v.load(Ordering::Relaxed) == 2).count();
                    tracing::info!(target: "larp_gpu::shader_bytes", third_use, "Goose stream history active");
                }
            }
        }
        // The arena and DLL stay live until process teardown, like the pipeline workers.
        std::mem::forget(library);
    } else {
        // SAFETY: the owner is still here and no lease was ever published.
        unsafe { exit() };
    }
    base
}
