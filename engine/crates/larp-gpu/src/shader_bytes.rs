use std::cell::RefCell;
use std::ffi::c_void;
use std::ops::{Deref, DerefMut};
use std::sync::{OnceLock, RwLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use windows::Win32::Foundation::{E_FAIL, E_OUTOFMEMORY};
use windows::core::{Error, Result};

use crate::shader_scratch;

const XPRESS_HUFFMAN: u32 = 4;
const MIN_BYTES: usize = 8 << 10;
const MAX_BYTES: usize = shader_scratch::MAX_LEASE_BYTES;
const MIN_SAVINGS: usize = 1024;
static ENABLED: AtomicBool = AtomicBool::new(false);
static PACKED_COUNT: AtomicU64 = AtomicU64::new(0);
static SAVED_BYTES: AtomicU64 = AtomicU64::new(0);
static RESTORES: AtomicU64 = AtomicU64::new(0);
static HEAP_SCRATCH: AtomicU64 = AtomicU64::new(0);

pub(crate) fn init() {
    let mode = std::env::var("LARP_SHADER_BYTECODE").ok();
    let Some(mode @ ("rust" | "goose")) = mode.as_deref() else { return };
    if !shader_scratch::init(mode == "goose") {
        tracing::warn!(mode, "could not initialize shader bytecode scratch");
        return;
    }
    ENABLED.store(true, Relaxed);
    tracing::info!(mode, "shader bytecode compression enabled");
}

pub(crate) fn stats() -> [u64; 4] {
    [&PACKED_COUNT, &SAVED_BYTES, &RESTORES, &HEAP_SCRATCH].map(|count| count.load(Relaxed))
}

pub(crate) struct PackedDxil {
    bytes: RwLock<Option<Box<[u8]>>>,
    original_len: usize,
    digest: blake3::Hash,
    quad: bool,
    restored: OnceLock<Vec<u8>>,
}

impl PackedDxil {
    fn new(bytes: Box<[u8]>, raw: &[u8], quad: bool) -> Self {
        Self {
            bytes: RwLock::new(Some(bytes)),
            original_len: raw.len(),
            digest: blake3::hash(raw),
            quad,
            restored: OnceLock::new(),
        }
    }

    /// Leave a shader alone if a worker is opening its packed bytes.
    pub(crate) fn release(&self) -> Option<usize> {
        self.bytes.try_write().ok()?.take().map(|b| b.len())
    }

    fn reload(&self, load: impl Fn(bool) -> Option<Vec<u8>>) -> Result<Bytecode<'_>> {
        // Serialize only concurrent first uses of this particular shader.
        // Failed attempts leave the cell empty so a later pipeline can retry.
        let _guard = self.bytes.write().unwrap_or_else(|e| e.into_inner());
        if self.restored.get().is_none() {
            let valid = |b: &Vec<u8>| b.len() == self.original_len && blake3::hash(b) == self.digest;
            let bytes = load(false).filter(valid).or_else(|| load(true).filter(valid))
                .ok_or_else(|| Error::from_hresult(E_FAIL))?;
            let _ = self.restored.set(bytes);
            static RELOADED: AtomicU64 = AtomicU64::new(0);
            static RELOADED_BYTES: AtomicU64 = AtomicU64::new(0);
            let reloaded_bytes = RELOADED_BYTES.fetch_add(self.original_len as u64, Relaxed) + self.original_len as u64;
            let reloaded = RELOADED.fetch_add(1, Relaxed) + 1;
            if reloaded.is_power_of_two() {
                tracing::info!(target: "larp_gpu::hostmem", reloaded, reloaded_bytes, "restored cold graphics shader bytecode");
            }
        }
        Ok(Bytecode(Contents::Borrowed(self.restored.get().unwrap())))
    }
}

pub(crate) struct Bytecode<'a>(Contents<'a>);

pub(crate) fn enabled() -> bool {
    ENABLED.load(Relaxed)
}

pub(crate) fn owned(bytes: Vec<u8>) -> Bytecode<'static> {
    Bytecode(Contents::Restored(Scratch::Heap(bytes)))
}

enum Contents<'a> {
    Borrowed(&'a [u8]),
    Restored(Scratch),
}

impl Deref for Bytecode<'_> {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match &self.0 {
            Contents::Borrowed(bytes) => bytes,
            Contents::Restored(bytes) => bytes,
        }
    }
}

impl AsRef<[u8]> for Bytecode<'_> {
    fn as_ref(&self) -> &[u8] {
        self
    }
}

enum Scratch {
    Pooled(shader_scratch::Lease),
    Heap(Vec<u8>),
}

impl Scratch {
    fn new(len: usize) -> Option<Self> {
        if let Some(lease) = shader_scratch::lease(len) {
            return Some(Self::Pooled(lease));
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(len).ok()?;
        bytes.resize(len, 0);
        HEAP_SCRATCH.fetch_add(1, Relaxed);
        Some(Self::Heap(bytes))
    }
}

impl Deref for Scratch {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Self::Pooled(bytes) => bytes,
            Self::Heap(bytes) => bytes,
        }
    }
}

impl DerefMut for Scratch {
    fn deref_mut(&mut self) -> &mut [u8] {
        match self {
            Self::Pooled(bytes) => bytes,
            Self::Heap(bytes) => bytes,
        }
    }
}

type Handle = *mut c_void;

#[link(name = "cabinet")]
unsafe extern "system" {
    fn CreateCompressor(algorithm: u32, allocation: *const c_void, out: *mut Handle) -> i32;
    fn CloseCompressor(handle: Handle) -> i32;
    fn Compress(handle: Handle, input: *const u8, len: usize, output: *mut u8, capacity: usize, written: *mut usize) -> i32;
    fn CreateDecompressor(algorithm: u32, allocation: *const c_void, out: *mut Handle) -> i32;
    fn CloseDecompressor(handle: Handle) -> i32;
    fn Decompress(handle: Handle, input: *const u8, len: usize, output: *mut u8, capacity: usize, written: *mut usize) -> i32;
}

struct Codec {
    encoder: Handle,
    decoder: Handle,
}

impl Codec {
    fn new() -> Option<Self> {
        let mut codec = Self { encoder: std::ptr::null_mut(), decoder: std::ptr::null_mut() };
        // SAFETY: each output is a writable handle with the matching close method.
        let ok = unsafe {
            CreateCompressor(XPRESS_HUFFMAN, std::ptr::null(), &mut codec.encoder) != 0
                && CreateDecompressor(XPRESS_HUFFMAN, std::ptr::null(), &mut codec.decoder) != 0
        };
        ok.then_some(codec)
    }

    fn decode(&self, packed: &[u8], output: &mut [u8]) -> bool {
        let mut written = 0;
        // SAFETY: buffers are separate and their full lengths remain live during this call.
        let ok = unsafe {
            Decompress(self.decoder, packed.as_ptr(), packed.len(), output.as_mut_ptr(), output.len(), &mut written)
        };
        ok != 0 && written == output.len()
    }

    fn pack(&self, raw: &[u8], quad: bool) -> Option<PackedDxil> {
        // A larger result would be discarded anyway. Avoid a separate size probe.
        let mut encoded = Scratch::new(raw.len().checked_sub(MIN_SAVINGS)?)?;
        let mut written = 0;
        // SAFETY: encoded is initialized scratch, exclusively borrowed for this call.
        let valid = unsafe {
            Compress(self.encoder, raw.as_ptr(), raw.len(), encoded.as_mut_ptr(), encoded.len(), &mut written)
        };
        if valid == 0 || written == 0 || written > encoded.len() {
            return None;
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(written).ok()?;
        bytes.extend_from_slice(&encoded[..written]);
        drop(encoded);
        let mut round_trip = Scratch::new(raw.len())?;
        if !self.decode(&bytes, &mut round_trip) || &*round_trip != raw {
            return None;
        }
        Some(PackedDxil::new(bytes.into_boxed_slice(), raw, quad))
    }
}

impl Drop for Codec {
    fn drop(&mut self) {
        // SAFETY: this thread owns both handles and all calls using them have returned.
        unsafe {
            if !self.encoder.is_null() { CloseCompressor(self.encoder); }
            if !self.decoder.is_null() { CloseDecompressor(self.decoder); }
        }
    }
}

thread_local! {
    static CODEC: RefCell<Option<Codec>> = const { RefCell::new(None) };
}

fn with_codec<T>(f: impl FnOnce(&Codec) -> Option<T>) -> Option<T> {
    CODEC.with_borrow_mut(|codec| {
        if codec.is_none() {
            *codec = Codec::new();
        }
        f(codec.as_ref()?)
    })
}

pub(crate) fn pack(raw: &mut Vec<u8>, quad: bool) -> Option<PackedDxil> {
    if !ENABLED.load(Relaxed) || !(MIN_BYTES..=MAX_BYTES).contains(&raw.len()) {
        return None;
    }
    let packed = with_codec(|codec| codec.pack(raw, quad))?;
    PACKED_COUNT.fetch_add(1, Relaxed);
    let encoded_len = packed.bytes.read().ok()?.as_ref()?.len();
    SAVED_BYTES.fetch_add((raw.len() - encoded_len) as u64, Relaxed);
    *raw = Vec::new();
    Some(packed)
}

pub(crate) fn open<'a>(raw: &'a [u8], packed: Option<&'a PackedDxil>, container: &[u8]) -> Result<Bytecode<'a>> {
    let Some(packed) = packed else { return Ok(Bytecode(Contents::Borrowed(raw))) };
    if let Some(bytes) = packed.restored.get() {
        return Ok(Bytecode(Contents::Borrowed(bytes)));
    }
    let guard = packed.bytes.read().unwrap_or_else(|e| e.into_inner());
    let Some(bytes) = guard.as_ref() else {
        drop(guard);
        return packed.reload(|direct| {
            let shader = match (direct, packed.quad) {
                (false, false) => crate::shader_cache::host_shader(container).ok()?,
                (false, true) => crate::shader_cache::host_shader_quad_masked(container).ok()?,
                (true, false) => larp_shader::emit::translate(container).ok()?,
                (true, true) => larp_shader::emit::translate_quad_masked(container).ok()?,
            };
            Some(shader.dxil)
        });
    };
    let mut scratch = Scratch::new(packed.original_len).ok_or_else(|| Error::from_hresult(E_OUTOFMEMORY))?;
    if with_codec(|codec| codec.decode(bytes, &mut scratch).then_some(())).is_none() {
        return Err(Error::from_hresult(E_FAIL));
    }
    RESTORES.fetch_add(1, Relaxed);
    Ok(Bytecode(Contents::Restored(scratch)))
}

#[test]
fn cold_graphics_bytes_skip_active_readers_and_reload_once() {
    let raw = b"graphics DXIL";
    let packed = PackedDxil::new(Box::new([1, 2, 3]), raw, true);
    let reader = packed.bytes.read().unwrap();
    assert_eq!(packed.release(), None);
    drop(reader);
    assert_eq!(packed.release(), Some(3));
    assert_eq!(packed.release(), None);
    assert!(packed.reload(|_| Some(vec![0; raw.len()])).is_err());
    let code = packed.reload(|direct| Some(if direct { raw.to_vec() } else { vec![0; raw.len()] })).unwrap();
    assert_eq!(&*code, raw);
    assert_eq!(&*open(&[], Some(&packed), &[]).unwrap(), raw);
    assert_eq!(&*packed.reload(|_| panic!("unexpected second reload")).unwrap(), raw);
}

#[test]
fn cold_graphics_cache_hit_skips_translation() {
    let raw = b"original DXIL";
    let packed = PackedDxil::new(Box::new([1]), raw, false);
    assert_eq!(packed.release(), Some(1));
    let code = packed.reload(|direct| {
        assert!(!direct);
        Some(raw.to_vec())
    }).unwrap();
    assert_eq!(&*code, raw);
}
