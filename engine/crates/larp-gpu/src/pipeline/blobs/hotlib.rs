//! Small D3D12 library for requested pipelines. A miss or a busy library
//! always falls through to the normal per-pipeline blob path.
use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    ID3D12Device, ID3D12Device1, ID3D12PipelineLibrary, ID3D12PipelineState,
};
use windows::core::{Interface, PCWSTR};

const FILE: &str = "hot-library.bin";
const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_ENTRIES: usize = 2048;
const TAG: &[u8; 8] = b"K9HOT001";
type Key = [u8; 32];
// Existing checksummed blob envelope + version, key count and compute budget.
const PREFIX: usize = super::HEADER + TAG.len() + 8;

static INSTANCE: OnceLock<Option<Mutex<Library>>> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static STORED: AtomicU64 = AtomicU64::new(0);
static PENDING: AtomicU64 = AtomicU64::new(0);

struct Library {
    lib: ID3D12PipelineLibrary,
    // D3D12 may retain the input bytes. The library must be dropped first.
    _backing: Vec<u8>,
    keys: HashSet<Key>,
    used: usize,
    compute: usize,
    dirty: bool,
}

fn file_size(count: usize, bytes: usize) -> Option<usize> {
    if count == 0 || count > MAX_ENTRIES || bytes == 0 {
        return None;
    }
    let size = (PREFIX + count * size_of::<Key>()).checked_add(bytes)?;
    (size <= MAX_BYTES).then_some(size)
}

fn decode(buf: &[u8]) -> Option<(HashSet<Key>, usize, &[u8])> {
    if buf.len() <= PREFIX || buf.len() > MAX_BYTES || !super::valid_blob(buf) {
        return None;
    }
    let data = &buf[super::HEADER..];
    if &data[..8] != TAG {
        return None;
    }
    let count = u32::from_le_bytes(data[8..12].try_into().ok()?) as usize;
    let compute = u32::from_le_bytes(data[12..16].try_into().ok()?) as usize;
    if count == 0 || count > MAX_ENTRIES || compute > MAX_BYTES / 4 {
        return None;
    }
    let (index, bytes) = data[16..].split_at_checked(count * size_of::<Key>())?;
    let keys: HashSet<Key> = index
        .chunks_exact(32)
        .filter_map(|k| k.try_into().ok())
        .collect();
    (keys.len() == count && !bytes.is_empty()).then_some((keys, compute, bytes))
}

fn buffer(size: usize) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(size).ok()?;
    buf.resize(size, 0);
    Some(buf)
}

fn restore(device: &ID3D12Device1, path: &Path) -> Option<Library> {
    let mut file = std::fs::File::open(path).ok()?;
    let size = usize::try_from(file.metadata().ok()?.len()).ok()?;
    if !(PREFIX + 1..=MAX_BYTES).contains(&size) {
        return None;
    }
    let mut buf = buffer(size)?;
    file.read_exact(&mut buf).ok()?;
    let (keys, compute, bytes) = decode(&buf)?;
    // SAFETY: the validated backing buffer stays allocated and immutable.
    let lib = unsafe { device.CreatePipelineLibrary(bytes) }.ok()?;
    tracing::info!(size, entries = keys.len(), "restored hot pipeline library");
    Some(Library {
        lib,
        _backing: buf,
        keys,
        used: size,
        compute,
        dirty: false,
    })
}

fn open(device: &ID3D12Device) -> Option<Mutex<Library>> {
    if std::env::var("LARP_HOT_PIPELINE_LIBRARY").as_deref() == Ok("0")
        || std::env::var("LARP_WARM_ONLY").as_deref() == Ok("1")
    {
        return None;
    }
    let device = device.cast::<ID3D12Device1>().ok()?;
    let path = super::entries()?.join(FILE);
    if let Some(saved) = restore(&device, &path) {
        return Some(Mutex::new(saved));
    }
    // SAFETY: an empty blob requests a new library, including after a driver change.
    let lib = unsafe { device.CreatePipelineLibrary(&[]) }.ok()?;
    Some(Mutex::new(Library {
        lib,
        _backing: Vec::new(),
        keys: HashSet::new(),
        used: PREFIX,
        compute: 0,
        dirty: false,
    }))
}

pub(super) struct Entry {
    lock: &'static Mutex<Library>,
    key: Key,
    wide: [u16; 33],
}

pub(super) fn lookup(device: &ID3D12Device, name: &str) -> Option<Entry> {
    super::dir()?;
    let lock = INSTANCE.get_or_init(|| open(device)).as_ref()?;
    let key: Key = name.as_bytes().try_into().ok()?;
    let mut wide = [0; 33];
    for (out, byte) in wide.iter_mut().zip(key) {
        *out = u16::from(byte);
    }
    Some(Entry { lock, key, wide })
}

// Reserve at least three quarters for graphics and streams; compute PSOs
// are preloaded en masse. Exact serialization size is checked again at save.
fn admit(
    count: usize,
    used: usize,
    compute: usize,
    bytes: usize,
    is_compute: bool,
) -> Option<(usize, usize)> {
    let charge = bytes.max(32 * 1024).checked_add(size_of::<Key>())?;
    let used = used.checked_add(charge)?;
    let compute = if is_compute {
        compute.checked_add(charge)?
    } else {
        compute
    };
    (count < MAX_ENTRIES && used <= MAX_BYTES && compute <= MAX_BYTES / 4)
        .then_some((used, compute))
}

impl Entry {
    pub(super) fn load(
        &self,
        load: impl FnOnce(&ID3D12PipelineLibrary, PCWSTR) -> windows::core::Result<ID3D12PipelineState>,
    ) -> Option<ID3D12PipelineState> {
        // Also serializes concurrent loads of the same PSO, as required by D3D12.
        let guard = self.lock.try_lock().ok()?;
        if guard.keys.contains(&self.key) {
            let _call = super::call(
                "hot load",
                std::str::from_utf8(&self.key).unwrap_or_default(),
            );
            if let Ok(pso) = load(&guard.lib, PCWSTR(self.wide.as_ptr())) {
                if HITS.fetch_add(1, Relaxed) == 0 {
                    tracing::info!("first pipeline loaded from the hot library");
                }
                return Some(pso);
            }
        }
        MISSES.fetch_add(1, Relaxed);
        None
    }

    pub(super) fn store(&self, pso: &ID3D12PipelineState, bytes: usize, is_compute: bool) {
        let Ok(mut guard) = self.lock.try_lock() else {
            return;
        };
        let Some((used, compute)) = admit(
            guard.keys.len(),
            guard.used,
            guard.compute,
            bytes,
            is_compute,
        ) else {
            return;
        };
        if guard.keys.contains(&self.key) {
            return;
        }
        // SAFETY: a live PSO from this device and a terminated stack key.
        if unsafe { guard.lib.StorePipeline(PCWSTR(self.wide.as_ptr()), pso) }.is_ok() {
            guard.keys.insert(self.key);
            guard.used = used;
            guard.compute = compute;
            guard.dirty = true;
            STORED.fetch_add(1, Relaxed);
        }
    }
}

fn snapshot(lib: &Library) -> Option<Vec<u8>> {
    // SAFETY: the caller has exclusive library access until Serialize completes.
    let bytes = unsafe { lib.lib.GetSerializedSize() };
    let total = file_size(lib.keys.len(), bytes)?;
    let mut buf = buffer(total)?;
    let data = &mut buf[super::HEADER..];
    data[..8].copy_from_slice(TAG);
    data[8..12].copy_from_slice(&(lib.keys.len() as u32).to_le_bytes());
    data[12..16].copy_from_slice(&(lib.compute as u32).to_le_bytes());
    let (index, payload) = data[16..].split_at_mut(lib.keys.len() * size_of::<Key>());
    for (out, key) in index.chunks_exact_mut(32).zip(&lib.keys) {
        out.copy_from_slice(key);
    }
    // SAFETY: payload is exactly the driver-reported serialized size.
    unsafe { lib.lib.Serialize(payload) }.ok()?;
    Some(buf)
}

fn publish(dir: &Path, mut buf: Vec<u8>) -> io::Result<()> {
    let header = super::header(&buf[super::HEADER..]);
    buf[..super::HEADER].copy_from_slice(&header);
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{FILE}.{}.tmp", std::process::id()));
    {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(&buf)?;
    }
    std::fs::rename(tmp, dir.join(FILE))
}

fn flush() {
    let Some(lock) = INSTANCE.get().and_then(Option::as_ref) else {
        return;
    };
    let Some(dir) = super::entries() else { return };
    let Ok(mut guard) = lock.lock() else { return };
    if !guard.dirty {
        return;
    }
    let Some(buf) = snapshot(&guard) else {
        tracing::debug!("hot pipeline library exceeded budget or could not serialize");
        return;
    };
    guard.dirty = false;
    guard.used = guard.used.max(buf.len());
    drop(guard);
    if let Err(error) = publish(&dir, buf) {
        tracing::warn!(%error, "hot pipeline library write failed");
        if let Ok(mut guard) = lock.lock() {
            guard.dirty = true;
        }
    }
}

pub(super) fn save() {
    flush();
    PENDING.fetch_sub(1, Relaxed);
}

pub(super) fn enqueue() {
    if STORED.load(Relaxed) != 0 {
        PENDING.fetch_add(1, Relaxed);
        if !super::send(super::Job::HotLibrary) {
            PENDING.fetch_sub(1, Relaxed);
        }
    }
}

pub(super) fn checkpoint() {
    static SENT: AtomicBool = AtomicBool::new(false);
    if STORED.load(Relaxed) != 0 && !SENT.swap(true, Relaxed) {
        enqueue();
    }
}

pub(super) fn pending() -> u64 {
    PENDING.load(Relaxed)
}

pub(super) fn stats() -> (u64, u64, u64) {
    (
        HITS.load(Relaxed),
        MISSES.load(Relaxed),
        STORED.load(Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_limit_includes_index_and_header() {
        let bytes = MAX_BYTES - PREFIX - MAX_ENTRIES * size_of::<Key>();
        assert_eq!(file_size(MAX_ENTRIES, bytes), Some(MAX_BYTES));
        assert_eq!(file_size(MAX_ENTRIES, bytes + 1), None);
        assert_eq!(file_size(MAX_ENTRIES + 1, 1), None);
        assert_eq!(file_size(1, usize::MAX), None);
        assert_eq!(file_size(1, 0), None);
    }

    #[test]
    fn compute_cannot_exhaust_graphics_budget() {
        assert!(admit(1, MAX_BYTES / 4, MAX_BYTES / 4, 1, true).is_none());
        assert!(admit(1, MAX_BYTES / 4, MAX_BYTES / 4, 1, false).is_some());
        assert!(admit(MAX_ENTRIES, 0, 0, 1, false).is_none());
        assert!(admit(0, 0, 0, usize::MAX, false).is_none());
    }

    #[test]
    fn index_survives_reload_and_corruption_is_rejected() {
        let mut data = TAG.to_vec();
        data.extend(1u32.to_le_bytes());
        data.extend(123u32.to_le_bytes());
        data.extend([b'a'; 32]);
        data.extend(b"driver");
        let wrap = |data: &[u8]| [super::super::header(data).as_slice(), data].concat();
        let mut buf = wrap(&data);
        let (keys, compute, bytes) = decode(&buf).unwrap();
        assert!(keys.contains(&[b'a'; 32]));
        assert_eq!(compute, 123);
        assert_eq!(bytes, b"driver");
        buf[PREFIX] ^= 1;
        assert!(decode(&buf).is_none());
        assert!(decode(&wrap(&data[..48])).is_none());
        data[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode(&wrap(&data)).is_none());
    }
}
