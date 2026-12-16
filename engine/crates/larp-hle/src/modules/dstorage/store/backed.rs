//! Reuse a verified record from the read-only startup prefix on a RAM-cache hit.

use std::fs::File;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{
    AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};

use windows_sys::Win32::Foundation::{FreeLibrary, GENERIC_READ, HMODULE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, ReOpenFile,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

use super::{Files, HEADER, Loc, READER, RECORD_HEAD, Stored, read_all_at};

const MIN_BACKED: u32 = 128 << 10;
const MAX_BACKED: u32 = 8 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Backed {
    offset: u64,
    len: u32,
    crc: u32,
}

impl Backed {
    pub(super) fn checked(loc: Loc) -> Option<Self> {
        let record = Self::within(loc, PREFIX.get()?.end)?;
        ELIGIBLE.fetch_add(1, Relaxed);
        Some(record)
    }

    fn within(loc: Loc, end: u64) -> Option<Self> {
        if !(MIN_BACKED..=MAX_BACKED).contains(&loc.len) || loc.offset < HEADER {
            return None;
        }
        let offset = loc
            .offset
            .checked_add(RECORD_HEAD as u64 + u64::from(loc.path_len))?;
        (offset.checked_add(u64::from(loc.len))? <= end).then_some(Self {
            offset,
            len: loc.len,
            crc: loc.crc,
        })
    }

    pub(crate) fn len(self) -> usize {
        self.len as usize
    }

    pub(crate) fn read(self) -> Option<Stored> {
        let prefix = PREFIX.get()?;
        let len = self.len();
        let stored = READER.with(|cell| {
            let mut reader = cell.borrow_mut();
            let mut record = std::mem::take(&mut reader.scratch);
            if record.len() < len {
                if record.try_reserve_exact(len - record.len()).is_err() {
                    reader.return_scratch(record);
                    return None;
                }
                record.resize(len, 0);
            }
            let out = &mut record[..len];
            let read = if let Some(goose) = &prefix.goose {
                goose.copy(self.offset, out)
            } else {
                if reader.backed.is_none() {
                    reader.backed = reopen(&prefix.anchor);
                }
                reader
                    .backed
                    .as_ref()
                    .is_some_and(|file| read_all_at(file, out, self.offset).is_ok())
            };
            if !read || zlib_rs::crc32::crc32(0, out) != self.crc {
                reader.return_scratch(record);
                return None;
            }
            Some(Stored {
                record,
                start: 0,
                end: len,
                backing: Some(self),
            })
        });
        if stored.is_some() {
            HITS.fetch_add(1, Relaxed);
            BYTES.fetch_add(u64::from(self.len), Relaxed);
        } else {
            FALLBACKS.fetch_add(1, Relaxed);
        }
        stored
    }
}

struct Prefix {
    // Retains the store writer's no-share-write and no-share-delete policy.
    // Only that writer can change this file, and it only appends after end.
    anchor: File,
    end: u64,
    goose: Option<Goose>,
}

static PREFIX: OnceLock<Prefix> = OnceLock::new();
static ELIGIBLE: AtomicU64 = AtomicU64::new(0);
static HITS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);
static FALLBACKS: AtomicU64 = AtomicU64::new(0);

pub(super) fn init(files: &Files) {
    let mode = std::env::var_os("LARP_DSTORAGE_BACKING");
    let Some(mode @ ("rust" | "goose")) = mode.as_deref().and_then(|s| s.to_str()) else {
        return;
    };
    let end = files.data_end;
    if end <= HEADER || end > i64::MAX as u64 {
        tracing::info!(mode, "dstorage backing: no usable startup records");
        return;
    }
    let Ok(anchor) = files.data.try_clone() else {
        tracing::warn!(mode, "dstorage backing: could not retain the startup file");
        return;
    };
    let goose = if mode == "goose" {
        let Some(goose) = Goose::open(&anchor, end as i64) else {
            tracing::warn!(
                mode,
                "dstorage backing: could not open the Goose reader DLL or readers"
            );
            return;
        };
        Some(goose)
    } else {
        if reopen(&anchor).is_none() {
            tracing::warn!(
                mode,
                "dstorage backing: could not open an independent Rust reader"
            );
            return;
        }
        None
    };
    tracing::info!(
        mode,
        startup_bytes = end,
        minimum_bytes = MIN_BACKED,
        readers = goose.as_ref().map(|goose| goose.readers.len()),
        "dstorage backing: enabled"
    );
    let _ = PREFIX.set(Prefix { anchor, end, goose });
}

pub(super) fn stats() -> (u64, u64, u64, u64) {
    (ELIGIBLE.load(Relaxed), HITS.load(Relaxed), BYTES.load(Relaxed), FALLBACKS.load(Relaxed))
}

fn reopen(file: &File) -> Option<File> {
    // SAFETY: the backing prefix owns this valid file handle. Reopening it
    // gives this worker an independent synchronous reader. Opening by path
    // would make the result depend on the current directory entries.
    let handle = unsafe {
        ReOpenFile(
            file.as_raw_handle(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            0,
        )
    };
    (handle != INVALID_HANDLE_VALUE).then(|| unsafe { File::from_raw_handle(handle) })
}

type GooseInit = unsafe extern "C" fn(i32, *mut *mut i8);
type GooseExit = unsafe extern "C" fn();
type GooseOpen = unsafe extern "C" fn(u64, i64) -> u64;
type GooseClose = unsafe extern "C" fn(u64) -> i32;
type GooseCopy = unsafe extern "C" fn(u64, i64, i64, u64) -> i32;

struct Library(HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: this owns one LoadLibraryExW reference.
        unsafe { FreeLibrary(self.0) };
    }
}

struct Goose {
    // These native tokens own separate file handles. They and the module
    // remain live with PREFIX until process teardown.
    readers: Vec<u64>,
    copy: GooseCopy,
    free: AtomicU64,
}

impl Goose {
    fn open(file: &File, end: i64) -> Option<Self> {
        let path = match std::env::var_os("LARP_DSTORAGE_GOOSE_DLL") {
            Some(path) => PathBuf::from(path),
            None => std::env::current_exe()
                .ok()?
                .with_file_name("goose-buffered.dll"),
        };
        if !path.is_absolute() {
            return None;
        }
        let path: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: absolute, NUL-terminated local path. Dependency lookup is restricted to its folder and System32.
        let module = unsafe {
            LoadLibraryExW(
                path.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return None;
        }
        let library = Library(module);
        // SAFETY: these symbols are the C ABI of the lab's buffered reader.
        // Resolve them before starting the Goose runtime on this writer thread.
        let (init, exit, open, close, copy): (
            GooseInit,
            GooseExit,
            GooseOpen,
            GooseClose,
            GooseCopy,
        ) = unsafe {
            (
                std::mem::transmute(GetProcAddress(library.0, c"goose_init".as_ptr().cast())?),
                std::mem::transmute(GetProcAddress(library.0, c"goose_exit".as_ptr().cast())?),
                std::mem::transmute(GetProcAddress(library.0, c"k9_map_open".as_ptr().cast())?),
                std::mem::transmute(GetProcAddress(library.0, c"k9_map_close".as_ptr().cast())?),
                std::mem::transmute(GetProcAddress(library.0, c"k9_map_copy".as_ptr().cast())?),
            )
        };
        let parallelism = std::thread::available_parallelism().map_or(4, |n| n.get());
        let workers =
            super::super::dstorage_workers_for(super::super::total_ram_gib(), parallelism);
        let mut readers = Vec::with_capacity(workers);
        // SAFETY: initialization and token creation run on the same owner thread.
        unsafe { init(0, std::ptr::null_mut()) };
        for _ in 0..workers {
            let reader = unsafe { open(file.as_raw_handle() as u64, end) };
            if reader == 0 {
                for reader in readers {
                    unsafe { close(reader) };
                }
                unsafe { exit() };
                return None;
            }
            readers.push(reader);
        }
        // Only the stack-independent native copy export is called from the workers.
        // Keep the successful LoadLibraryExW reference while those workers may read.
        std::mem::forget(library);
        let free = u64::MAX >> (u64::BITS as usize - readers.len());
        Some(Self {
            readers,
            copy,
            free: AtomicU64::new(free),
        })
    }

    fn copy(&self, offset: u64, out: &mut [u8]) -> bool {
        let Ok(free) = self.free.fetch_update(Acquire, Relaxed, |free| {
            (free != 0).then(|| free & free.wrapping_sub(1))
        }) else {
            return false;
        };
        let slot = free.trailing_zeros();
        // SAFETY: the leased token is open and exclusive, with an initialized
        // destination borrowed until the synchronous native copy returns.
        let status = unsafe {
            (self.copy)(
                self.readers[slot as usize],
                offset as i64,
                out.len() as i64,
                out.as_mut_ptr() as u64,
            )
        };
        self.free.fetch_or(1 << slot, Release);
        status == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backing_requires_a_complete_startup_record_within_the_size_band() {
        let loc = Loc {
            offset: HEADER,
            path_len: 48,
            len: MIN_BACKED,
            crc: 17,
        };
        let offset = loc.offset + RECORD_HEAD as u64 + u64::from(loc.path_len);
        let end = offset + u64::from(loc.len);
        assert_eq!(
            Backed::within(loc, end),
            Some(Backed {
                offset,
                len: MIN_BACKED,
                crc: 17
            })
        );
        assert_eq!(Backed::within(loc, end - 1), None);
        for len in [MIN_BACKED - 1, MAX_BACKED + 1] {
            assert_eq!(Backed::within(Loc { len, ..loc }, u64::MAX), None);
        }
        assert_eq!(
            Backed::within(
                Loc {
                    offset: u64::MAX,
                    ..loc
                },
                u64::MAX
            ),
            None
        );
    }
}
