//! A RAM cache in front of DirectStorage reads from files: the bytes a
//! request decoded to (or read, without decoding). Entries hold either an
//! owned payload or a record in the decoded-result store ([`super::store`]).
//!
//! Keyed by what decides the bytes, as the store is: the file (its path's
//! hash, size and modification time), the source offset and size, the size
//! between the zlib and BCPack stages (with zlib), the decoding bits of the
//! options and the destination size. A request from title memory is never
//! cached, and a failed one never stored.
//!
//! Sixteen shards, each an LRU list behind its own lock, held only to look
//! up or insert (no payload copy or file read under the lock). A shard
//! holds up to a sixteenth of the cap; an entry up to 32 MiB (or half a
//! shard). When the PC's free physical memory runs low ([`Band::Watch`])
//! the shards trim to half and inserts must fit there; when it runs very
//! low ([`Band::High`]) they empty and take nothing.
//!
//! `LARP_DSTORAGE_RAM_CACHE_MIB`: off when unset. The launcher's `auto` takes 2 GiB on a PC
//! with 28 to 44 GiB of RAM, an eighth of RAM up to 8 GiB on a larger one,
//! nothing on a smaller one; a number of MiB takes that, at most half the
//! RAM and leaving 6 GiB, at most 32 GiB; `0`, `off`, `false` or `no` turns
//! the cache off.
//!
//! Ported from Freeport v15 (github.com/rreeshant-dot/freeport,
//! GPL-3.0-or-later): `freeport-hle/src/modules/dstorage/ram_cache.rs` and
//! `freeport-gpu-core/src/dstorage_ram_cache_core.rs`, with its tests.
//! Changed here: on by default with smaller automatic sizes, the pressure
//! bands read from the PC's free memory, and no check that can panic in a
//! worker.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use super::{BCPACK, MEMORY_SOURCE, Request, ZLIB, store};

/// Shards (a power of two).
const SHARDS: usize = 16;
/// The largest cap, 32 GiB.
const MOST_MIB: u64 = 32_768;
/// The largest entry.
const MOST_ENTRY_BYTES: u64 = 32 << 20;
/// The most entries one insert evicts.
const MOST_EVICTIONS: usize = 128;
/// Bound the work under one pressure-trim lock. A larger entry goes alone.
const TRIM_BATCH: usize = 64;
const TRIM_BATCH_BYTES: u64 = 4 << 20;
/// The most entries in a shard.
const MOST_SLOTS: usize = 65_536;
/// Physical memory always left outside the cache.
const HEADROOM_BYTES: u64 = 6 << 30;
/// The most of physical memory the cache may take, in percent.
const MOST_PERCENT: u64 = 50;
/// `auto`: at least this much RAM for any cache (28 GiB: a 32 GiB PC
/// reports a little less), and from this much the larger size.
const AUTO_SMALL_PC: u64 = 28 << 30;
const AUTO_LARGE_PC: u64 = 44 << 30;
const AUTO_SMALL_MIB: u64 = 2_048;
const AUTO_MOST_MIB: u64 = 8_192;
/// How often the counts are said, and the bands looked at again.
const REPORT_MS: u64 = 60_000;
const TRIM_MS: u64 = 1_000;
const BAND_MS: u64 = 250;
const TRIM_WATCH: u64 = u64::MAX - 1;
const TRIM_HIGH: u64 = u64::MAX;
/// Free physical memory under which the cache halves, and empties.
const WATCH_FREE_BYTES: u64 = 6 << 30;
const HIGH_FREE_BYTES: u64 = 3 << 30;

const NONE: u32 = u32::MAX;

const _: () = assert!(SHARDS.is_power_of_two());
const _: () = assert!(MOST_SLOTS < NONE as usize);
const _: () = assert!(AUTO_SMALL_MIB < AUTO_MOST_MIB && AUTO_MOST_MIB <= MOST_MIB);

/// How much free physical memory the PC has.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Band {
    /// Plenty: the whole cap.
    Normal,
    /// Low: half the cap.
    Watch,
    /// Very low: nothing.
    High,
}

/// What decides a request's bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Key {
    path_hash: u64,
    file_size: u64,
    file_time: u64,
    offset: u64,
    source_size: u32,
    intermediate_size: u32,
    destination_size: u32,
    decoding: u32,
}

impl Key {
    fn fingerprint(&self) -> u64 {
        let mut h = self.path_hash ^ self.offset.rotate_left(17);
        h ^= u64::from(self.source_size) | (u64::from(self.destination_size) << 32);
        h ^= u64::from(self.decoding).rotate_left(9);
        // SplitMix64's finaliser, for neighbouring offsets.
        h = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h = (h ^ (h >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        h ^ (h >> 31)
    }

    fn shard(&self) -> usize {
        (self.fingerprint() as usize) & (SHARDS - 1)
    }

    fn large_plain(&self) -> bool {
        self.decoding == 0 && ((128 << 10)..=(8 << 20)).contains(&self.destination_size)
    }
}

/// What an insert did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Insert {
    Inserted { evicted: u32, evicted_bytes: u64 },
    AlreadyThere,
    /// Empty, larger than an entry may be, or not made room for.
    TooLarge,
    /// Free memory is low.
    Pressure,
    /// The shard has no room for another entry.
    Full,
}

/// The cap in bytes `LARP_DSTORAGE_RAM_CACHE_MIB`'s value `raw` asks for on
/// a PC with `physical` bytes of RAM (see the module's notes); 0 for off.
fn cap_bytes(raw: Option<&str>, physical: Option<u64>) -> u64 {
    let s = raw.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("off");
    if ["0", "off", "false", "no"].iter().any(|off| s.eq_ignore_ascii_case(off)) {
        return 0;
    }
    let asked = if s.eq_ignore_ascii_case("auto") {
        match physical {
            Some(p) if p >= AUTO_LARGE_PC => (p / 8).min(AUTO_MOST_MIB << 20),
            Some(p) if p >= AUTO_SMALL_PC => AUTO_SMALL_MIB << 20,
            _ => return 0,
        }
    } else {
        match s.parse::<u64>() {
            Ok(mib) if mib > 0 => mib.saturating_mul(1 << 20),
            _ => return 0,
        }
    };
    let bound = match physical {
        Some(p) if p > 0 => {
            let percent = ((u128::from(p) * u128::from(MOST_PERCENT)) / 100) as u64;
            percent.min(p.saturating_sub(HEADROOM_BYTES))
        }
        _ => MOST_MIB << 20,
    };
    asked.min(MOST_MIB << 20).min(bound)
}

/// A shard's byte cap in band `band`.
const fn band_cap(cap: u64, band: Band) -> u64 {
    match band {
        Band::Normal => cap,
        Band::Watch => cap / 2,
        Band::High => 0,
    }
}

#[derive(Clone)]
pub(crate) enum Bytes {
    Owned(Arc<[u8]>),
    Backed(store::Backed),
}

impl Bytes {
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Owned(bytes) => bytes.len(),
            Self::Backed(record) => record.len(),
        }
    }
}

struct Slot {
    key: Key,
    data: Option<Bytes>,
    len: u64,
    prev: u32,
    next: u32,
}

/// One shard: an LRU list over a slot table, with an index by key.
struct Shard {
    cap: u64,
    used: u64,
    backed: u64,
    large_plain: u64,
    live: u32,
    /// Most recently used.
    head: u32,
    /// Least recently used.
    tail: u32,
    slots: Vec<Slot>,
    free: Vec<u32>,
    index: HashMap<Key, u32>,
    recent: Box<[u64]>,
}

impl Shard {
    fn new(cap: u64) -> Self {
        Self {
            cap, used: 0, backed: 0, large_plain: 0, live: 0, head: NONE, tail: NONE, slots: Vec::new(), free: Vec::new(),
            index: HashMap::new(), recent: vec![0; 4096].into_boxed_slice(),
        }
    }

    // Adapted from amer 43caa0d5. Under pressure a large, single-use read
    // should not evict hot assets. A tag collision never serves cached bytes.
    fn admit(&mut self, key: Key, band: Band) -> bool {
        if band != Band::Watch || key.destination_size <= 64 << 10 || self.used * 5 < band_cap(self.cap, band) * 3 {
            return true;
        }
        let tag = key.fingerprint();
        let i = (tag as usize / SHARDS) % self.recent.len();
        std::mem::replace(&mut self.recent[i], tag) == tag
    }

    /// The largest entry the shard takes.
    fn most_entry(&self) -> u64 {
        (self.cap / 2).min(MOST_ENTRY_BYTES)
    }

    /// The entry for `key`, made the most recently used.
    fn get(&mut self, key: &Key) -> Option<Bytes> {
        let &at = self.index.get(key)?;
        self.to_head(at);
        self.slots[at as usize].data.clone()
    }

    #[cfg(test)]
    fn insert(&mut self, key: Key, data: Bytes, band: Band) -> Insert {
        self.insert_retiring(key, &mut Some(data), band, &mut Vec::new())
    }

    fn insert_retiring(&mut self, key: Key, pending: &mut Option<Bytes>, band: Band, retired: &mut Vec<Bytes>) -> Insert {
        let cap = band_cap(self.cap, band);
        if cap == 0 {
            return Insert::Pressure;
        }
        let len = pending.as_ref().map_or(0, |data| data.len() as u64);
        if len == 0 || len > self.most_entry() || len > cap {
            return Insert::TooLarge;
        }
        if let Some(&at) = self.index.get(&key) {
            self.to_head(at);
            return Insert::AlreadyThere;
        }
        let (mut evicted, mut evicted_bytes) = (0u32, 0u64);
        let need = self.used.saturating_add(len).saturating_sub(cap);
        let need_slot = self.free.is_empty() && self.slots.len() >= MOST_SLOTS;
        let mut at = self.tail;
        // A bounded admission that cannot fit must leave its would-be victims intact.
        while evicted_bytes < need || (need_slot && evicted == 0) {
            if at == NONE || evicted as usize == MOST_EVICTIONS {
                if evicted_bytes >= need {
                    return Insert::Full;
                }
                return if band == Band::Watch { Insert::Pressure } else { Insert::TooLarge };
            }
            let victim = &self.slots[at as usize];
            evicted_bytes += victim.len;
            evicted += 1;
            at = victim.prev;
        }
        for _ in 0..evicted {
            retired.extend(self.remove(self.tail).1);
        }
        if matches!(pending.as_ref(), Some(Bytes::Backed(_))) {
            self.backed += len;
        }
        if key.large_plain() {
            self.large_plain += len;
        }
        let slot = Slot { key, data: pending.take(), len, prev: NONE, next: NONE };
        let at = match self.free.pop() {
            Some(at) => {
                self.slots[at as usize] = slot;
                at
            }
            None => {
                self.slots.push(slot);
                (self.slots.len() - 1) as u32
            }
        };
        self.link_head(at);
        self.index.insert(key, at);
        self.used += len;
        self.live += 1;
        Insert::Inserted { evicted, evicted_bytes }
    }

    /// Unlink a bounded batch. The caller drops its Arc references after
    /// releasing the shard lock. Any outstanding read keeps its own Arc.
    fn trim_batch(&mut self, target: u64, retired: &mut [Option<Bytes>]) -> (u32, u64) {
        let (mut n, mut bytes) = (0u32, 0u64);
        for entry in retired {
            if self.used <= target || self.tail == NONE {
                break;
            }
            if n != 0 && bytes + self.slots[self.tail as usize].len > TRIM_BATCH_BYTES {
                break;
            }
            let (len, data) = self.remove(self.tail);
            *entry = data;
            n += 1;
            bytes += len;
        }
        (n, bytes)
    }

    fn link_head(&mut self, at: u32) {
        let old = self.head;
        self.slots[at as usize].prev = NONE;
        self.slots[at as usize].next = old;
        if old != NONE {
            self.slots[old as usize].prev = at;
        } else {
            self.tail = at;
        }
        self.head = at;
    }

    fn unlink(&mut self, at: u32) {
        let (prev, next) = (self.slots[at as usize].prev, self.slots[at as usize].next);
        if prev != NONE {
            self.slots[prev as usize].next = next;
        } else {
            self.head = next;
        }
        if next != NONE {
            self.slots[next as usize].prev = prev;
        } else {
            self.tail = prev;
        }
        self.slots[at as usize].prev = NONE;
        self.slots[at as usize].next = NONE;
    }

    fn to_head(&mut self, at: u32) {
        if self.head != at {
            self.unlink(at);
            self.link_head(at);
        }
    }

    /// Unlink an entry and transfer its ownership to the caller.
    fn remove(&mut self, at: u32) -> (u64, Option<Bytes>) {
        self.unlink(at);
        let slot = &mut self.slots[at as usize];
        let (key, len) = (slot.key, slot.len);
        let data = slot.data.take();
        slot.len = 0;
        self.index.remove(&key);
        self.free.push(at);
        self.used = self.used.saturating_sub(len);
        if matches!(&data, Some(Bytes::Backed(_))) {
            self.backed -= len;
        }
        if key.large_plain() {
            self.large_plain -= len;
        }
        self.live = self.live.saturating_sub(1);
        (len, data)
    }

    /// The list, the index and the counts agree (the tests).
    #[cfg(test)]
    fn check(&self) {
        assert!(self.used <= self.cap);
        assert_eq!(self.live as usize, self.index.len());
        assert_eq!(self.live as usize + self.free.len(), self.slots.len());
        let (mut count, mut bytes, mut backed, mut at, mut prev) = (0u32, 0u64, 0u64, self.head, NONE);
        while at != NONE {
            assert!(count < self.live, "a cycle");
            let slot = &self.slots[at as usize];
            assert_eq!(slot.prev, prev);
            assert_eq!(slot.data.as_ref().map(|d| d.len() as u64), Some(slot.len));
            assert_eq!(self.index.get(&slot.key).copied(), Some(at));
            bytes += slot.len;
            if matches!(&slot.data, Some(Bytes::Backed(_))) {
                backed += slot.len;
            }
            count += 1;
            (prev, at) = (at, slot.next);
        }
        assert_eq!(prev, self.tail);
        assert_eq!((count, bytes), (self.live, self.used));
        assert_eq!(backed, self.backed);
        let large_plain = self.slots.iter()
            .filter(|s| s.data.is_some() && s.key.large_plain())
            .map(|s| s.len)
            .sum::<u64>();
        assert_eq!(self.large_plain, large_plain);
    }
}

struct Cache {
    cap: u64,
    shard_cap: u64,
    most_entry: u64,
    started: Instant,
    shards: [Mutex<Shard>; SHARDS],
    hits: AtomicU64,
    hit_bytes: AtomicU64,
    large_plain_hit_bytes: AtomicU64,
    misses: AtomicU64,
    stored: AtomicU64,
    evicted: AtomicU64,
    pressure: AtomicU64,
    deferred: AtomicU64,
    too_large: AtomicU64,
    said_ms: AtomicU64,
    trimmed_ms: AtomicU64,
}

fn cache() -> Option<&'static Cache> {
    static CACHE: OnceLock<Option<Cache>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let raw = std::env::var("LARP_DSTORAGE_RAM_CACHE_MIB").ok();
            let physical = memory().map(|m| m.0);
            let cap = cap_bytes(raw.as_deref(), physical);
            let shard_cap = cap / SHARDS as u64;
            if shard_cap == 0 {
                tracing::info!(
                    asked = raw.as_deref().unwrap_or("auto"),
                    "dstorage RAM cache: off (LARP_DSTORAGE_RAM_CACHE_MIB, or too little RAM for auto)"
                );
                return None;
            }
            let shards = std::array::from_fn(|_| Mutex::new(Shard::new(shard_cap)));
            let most_entry = (shard_cap / 2).min(MOST_ENTRY_BYTES);
            tracing::info!(
                cap_mib = cap >> 20,
                ram_gib = physical.map(|p| p >> 30),
                "dstorage RAM cache: on (LARP_DSTORAGE_RAM_CACHE_MIB=0 turns it off)"
            );
            Some(Cache {
                cap,
                shard_cap,
                most_entry,
                started: Instant::now(),
                shards,
                hits: AtomicU64::new(0),
                hit_bytes: AtomicU64::new(0),
                large_plain_hit_bytes: AtomicU64::new(0),
                misses: AtomicU64::new(0),
                stored: AtomicU64::new(0),
                evicted: AtomicU64::new(0),
                pressure: AtomicU64::new(0),
                deferred: AtomicU64::new(0),
                too_large: AtomicU64::new(0),
                said_ms: AtomicU64::new(0),
                trimmed_ms: AtomicU64::new(0),
            })
        })
        .as_ref()
}

/// The PC's physical memory and free physical memory, in bytes.
#[cfg(windows)]
fn memory() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut mem = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: `dwLength` is the struct's size; Windows fills it.
    (unsafe { GlobalMemoryStatusEx(&mut mem) } != 0).then_some((mem.ullTotalPhys, mem.ullAvailPhys))
}

#[cfg(not(windows))]
fn memory() -> Option<(u64, u64)> {
    None
}

fn pressure_band(previous: Band, free: u64, cap: u64) -> Band {
    // Releasing half the cache can itself take us back over the threshold.
    // Leave room to refill before raising the cap again.
    let refill = (cap / 2).min(1 << 30);
    if free < HIGH_FREE_BYTES || (previous == Band::High && free < HIGH_FREE_BYTES + refill) {
        Band::High
    } else if free < WATCH_FREE_BYTES || (previous != Band::Normal && free < WATCH_FREE_BYTES + refill) {
        Band::Watch
    } else {
        Band::Normal
    }
}

/// The band free physical memory is in, looked at again at most every
/// [`BAND_MS`].
fn band(c: &Cache) -> Band {
    static BAND: AtomicU64 = AtomicU64::new(0);
    static AT: AtomicU64 = AtomicU64::new(u64::MAX);
    let now = c.started.elapsed().as_millis() as u64;
    let at = AT.load(Relaxed);
    let previous = match BAND.load(Relaxed) {
        0 => Band::Normal,
        1 => Band::Watch,
        _ => Band::High,
    };
    if (at == u64::MAX || now.saturating_sub(at) >= BAND_MS)
        && AT.compare_exchange(at, now, Relaxed, Relaxed).is_ok()
        && let Some((_, free)) = memory()
    {
        let next = pressure_band(previous, free, c.cap);
        BAND.store(next as u64, Relaxed);
        return next;
    }
    previous
}

/// Starts the cache (its line in the log at the start).
pub(crate) fn init() {
    let _ = cache();
}

/// The key of a request from file `file`; `None` with the cache off, from
/// title memory, or with nothing to read.
pub(crate) fn key_of(request: &Request, file: Option<&store::FileId>) -> Option<Key> {
    cache()?;
    if request.options & MEMORY_SOURCE != 0 {
        return None;
    }
    let file = file?;
    let decoding = request.options & (ZLIB | BCPACK);
    let destination_size = if decoding == 0 { request.source_size } else { request.destination_size };
    if destination_size == 0 {
        return None;
    }
    Some(Key {
        path_hash: file.path_hash(),
        file_size: file.size(),
        file_time: file.time(),
        offset: request.offset,
        source_size: request.source_size,
        intermediate_size: if decoding & ZLIB != 0 { request.intermediate_size } else { 0 },
        destination_size,
        decoding: decoding as u32,
    })
}

/// Whether bytes of length `len` would be taken now (before copying them).
pub(crate) fn would_take(len: usize) -> bool {
    cache().is_some_and(|c| len != 0 && (len as u64) <= c.most_entry && band(c) != Band::High)
}

// Watch halves the budget. Don't let one-off reads bypass the stream history
// just when memory gets tight. Keep small decoded blocks to avoid decoding again.
fn use_stream_history(key: Key, pressure: Band) -> bool {
    match pressure {
        Band::Normal => true,
        Band::Watch => key.decoding == 0 || key.destination_size >= 16 << 10,
        Band::High => false,
    }
}

/// The key eligible for a fill and any cached bytes. No key means skip the copy into the cache.
pub(crate) fn lookup(key: Option<Key>) -> (Option<Key>, Option<Bytes>) {
    let (Some(key), Some(c)) = (key, cache()) else { return (None, None) };
    trim_if_low(c);
    say(c);
    let pressure = band(c);
    let mut shard = c.shards[key.shard()].lock().unwrap_or_else(|e| e.into_inner());
    let found = shard.get(&key);
    let defer = found.is_none() && {
        // Record the first miss in both histories so a second read can qualify.
        let local = shard.admit(key, pressure);
        let stream = !use_stream_history(key, pressure)
            || larp_gpu::admit_stream_record(key.fingerprint(), key.decoding != 0, key.destination_size);
        !local || !stream
    };
    drop(shard);
    trace_request(key);
    match &found {
        Some(bytes) => {
            c.hits.fetch_add(1, Relaxed);
            c.hit_bytes.fetch_add(bytes.len() as u64, Relaxed);
            if key.large_plain() {
                c.large_plain_hit_bytes.fetch_add(bytes.len() as u64, Relaxed);
            }
        }
        None => {
            c.misses.fetch_add(1, Relaxed);
            if defer {
                c.deferred.fetch_add(1, Relaxed);
                return (None, None);
            }
        }
    }
    (Some(key), found)
}

fn trace_request(key: Key) {
    use std::io::{BufWriter, Write};
    static LOG: OnceLock<Option<Mutex<BufWriter<std::fs::File>>>> = OnceLock::new();
    static RECORDS: AtomicU64 = AtomicU64::new(0);
    if let Some(log) = LOG.get_or_init(|| {
        let path = std::env::var_os("LARP_STREAM_TRACE")?;
        Some(Mutex::new(BufWriter::new(std::fs::File::create_new(path).ok()?)))
    }) {
        if RECORDS.fetch_add(1, Relaxed) >= 262_144 {
            return;
        }
        let mut record = [0u8; 16];
        record[..8].copy_from_slice(&key.fingerprint().to_le_bytes());
        record[8..12].copy_from_slice(&key.destination_size.to_le_bytes());
        record[12..].copy_from_slice(&key.decoding.to_le_bytes());
        let _ = log.lock().unwrap_or_else(|e| e.into_inner()).write_all(&record);
    }
}

/// A failed read may race with replacement of this key. Remove only the
/// backing record that the caller actually received.
pub(crate) fn forget_backing(key: Key, record: store::Backed) {
    let Some(c) = cache() else { return };
    let mut shard = c.shards[key.shard()].lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&at) = shard.index.get(&key)
        && matches!(&shard.slots[at as usize].data, Some(Bytes::Backed(current)) if *current == record)
    {
        shard.remove(at);
    }
}

/// Keeps a copy of `bytes` for `key`, if it fits now.
pub(crate) fn put(key: Key, bytes: &[u8]) {
    let Some(c) = cache() else { return };
    if !would_take(bytes.len()) {
        if band(c) == Band::High {
            c.pressure.fetch_add(1, Relaxed);
            trim_if_low(c);
        } else {
            c.too_large.fetch_add(1, Relaxed);
        }
        return;
    }
    put_arc(key, Arc::from(bytes));
}

/// Keeps `bytes` for `key`, if they fit now.
pub(crate) fn put_arc(key: Key, bytes: Arc<[u8]>) {
    put_entry(key, Bytes::Owned(bytes));
}

/// Keeps a reference to a decoded store record, charged at its decoded size.
pub(crate) fn put_backed(key: Key, record: store::Backed) {
    put_entry(key, Bytes::Backed(record));
}

fn put_entry(key: Key, bytes: Bytes) {
    let Some(c) = cache() else { return };
    if band(c) == Band::High {
        c.pressure.fetch_add(1, Relaxed);
        trim_if_low(c);
        return;
    }
    thread_local! {
        static RETIRED: std::cell::Cell<Vec<Bytes>> = const { std::cell::Cell::new(Vec::new()) };
    }
    let mut pending = Some(bytes);
    let done = RETIRED.with(|scratch| {
        let mut retired = scratch.take();
        let result = {
            let mut shard = c.shards[key.shard()].lock().unwrap_or_else(|e| e.into_inner());
            match band(c) {
                Band::High => Insert::Pressure,
                Band::Watch if shard.used > band_cap(c.shard_cap, Band::Watch) => Insert::Pressure,
                pressure => shard.insert_retiring(key, &mut pending, pressure, &mut retired),
            }
        };
        retired.clear();
        scratch.set(retired);
        result
    });
    match done {
        Insert::Inserted { evicted, .. } => {
            c.stored.fetch_add(1, Relaxed);
            c.evicted.fetch_add(u64::from(evicted), Relaxed);
        }
        Insert::AlreadyThere => {}
        Insert::TooLarge | Insert::Full => {
            c.too_large.fetch_add(1, Relaxed);
        }
        Insert::Pressure => {
            c.pressure.fetch_add(1, Relaxed);
            trim_if_low(c);
        }
    }
    say(c);
}

/// Return entries evicted, bytes evicted and bytes left in the shard.
/// Limit a sweep to the initial count so a pressure recovery and concurrent
/// new inserts cannot keep the trimming worker here indefinitely.
fn trim_to(shard: &Mutex<Shard>, target: u64) -> (u32, u64, u64) {
    let lock = || shard.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = lock();
    let limit = state.live;
    let (mut n, mut bytes) = (0u32, 0u64);
    loop {
        let mut retired = [const { None }; TRIM_BATCH];
        let room = TRIM_BATCH.min((limit - n) as usize);
        let (count, freed) = state.trim_batch(target, &mut retired[..room]);
        n += count;
        bytes += freed;
        let held = state.used;
        drop(state);
        drop(retired);
        if count == 0 || held <= target || n == limit {
            return (n, bytes, held);
        }
        state = lock();
    }
}

/// Schedule at most one pressure sweep. Freeing many decoded blocks can
/// take longer than a read, so a sweep has its own worker.
fn trim_if_low(c: &'static Cache) {
    let requested = match band(c) {
        Band::Normal => return,
        Band::Watch => TRIM_WATCH,
        Band::High => TRIM_HIGH,
    };
    let now = c.started.elapsed().as_millis() as u64;
    let last = c.trimmed_ms.load(Relaxed);
    if last == TRIM_WATCH && requested == TRIM_HIGH {
        // A Watch sweep already owns the worker. Ask it to check again
        // before clearing the request, so earlier shards also see High.
        let _ = c.trimmed_ms.compare_exchange(last, requested, Relaxed, Relaxed);
        return;
    }
    if now.saturating_sub(last) < TRIM_MS || c.trimmed_ms.compare_exchange(last, requested, Relaxed, Relaxed).is_err() {
        return;
    }
    static TRIM: OnceLock<Option<std::sync::mpsc::SyncSender<()>>> = OnceLock::new();
    let worker = TRIM.get_or_init(|| {
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        match std::thread::Builder::new().name("dstorage cache trim".into()).spawn(move || {
            while receive.recv().is_ok() {
                sweep(c);
            }
        }) {
            Ok(_) => Some(send),
            Err(error) => {
                tracing::warn!(%error, "dstorage RAM cache trim worker could not start");
                None
            }
        }
    });
    if worker.as_ref().is_none_or(|send| matches!(send.try_send(()), Err(std::sync::mpsc::TrySendError::Disconnected(())))) {
        sweep(c);
    }
}

fn sweep(c: &Cache) {
    let now = c.started.elapsed().as_millis() as u64;
    let mut request = c.trimmed_ms.load(Relaxed);
    loop {
        let pressure = band(c);
        if pressure != Band::Normal {
            trim_shards(c, pressure);
        }
        match c.trimmed_ms.compare_exchange(request, now, Relaxed, Relaxed) {
            Ok(_) => return,
            Err(pending) => request = pending,
        }
    }
}

fn trim_shards(c: &Cache, band: Band) {
    let started = Instant::now();
    let target = band_cap(c.shard_cap, band);
    let (mut n, mut bytes, mut held) = (0u64, 0u64, 0u64);
    for shard in &c.shards {
        let (en, eb, left) = trim_to(shard, target);
        n += u64::from(en);
        bytes += eb;
        held += left;
    }
    if bytes > 0 {
        c.evicted.fetch_add(n, Relaxed);
        tracing::info!(
            target: "larp_gpu::performance",
            ?band,
            evicted = n,
            freed_mib = bytes >> 20,
            held_mib = held >> 20,
            trim_us = started.elapsed().as_micros() as u64,
            "dstorage RAM cache: trimmed, the PC's free memory is low"
        );
    }
}

/// The counts, said at most every [`REPORT_MS`].
fn say(c: &Cache) {
    let now = c.started.elapsed().as_millis() as u64;
    let last = c.said_ms.load(Relaxed);
    if now.saturating_sub(last) < REPORT_MS || c.said_ms.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let (hits, misses, stored) = (c.hits.load(Relaxed), c.misses.load(Relaxed), c.stored.load(Relaxed));
    if hits == 0 && misses == 0 && stored == 0 {
        return;
    }
    let (held, backed, large_plain) = c.shards.iter().fold((0, 0, 0), |(held, backed, large_plain), shard| {
        let shard = shard.lock().unwrap_or_else(|e| e.into_inner());
        (held + shard.used, backed + shard.backed, large_plain + shard.large_plain)
    });
    let percent = if hits + misses > 0 { hits as f64 * 100.0 / (hits + misses) as f64 } else { 0.0 };
    let (disk_store_hits, backing_eligible, backing_hits, backing_served_bytes, backing_fallbacks) = store::backing_stats();
    tracing::info!(
        target: "larp_gpu::performance",
        hits,
        misses,
        hit_percent = format_args!("{percent:.1}"),
        served_mib = c.hit_bytes.load(Relaxed) >> 20,
        stored,
        evicted = c.evicted.load(Relaxed),
        skipped_low_memory = c.pressure.load(Relaxed),
        deferred_large = c.deferred.load(Relaxed),
        too_large = c.too_large.load(Relaxed),
        held_mib = held >> 20,
        held_owned_bytes = held - backed,
        held_backed_bytes = backed,
        large_plain_held_bytes = large_plain,
        large_plain_served_bytes = c.large_plain_hit_bytes.load(Relaxed),
        disk_store_hits,
        backing_eligible,
        backing_hits,
        backing_served_bytes,
        backing_fallbacks,
        cap_mib = c.cap >> 20,
        "dstorage RAM cache"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;

    fn owned(data: Bytes) -> Arc<[u8]> {
        match data {
            Bytes::Owned(bytes) => bytes,
            Bytes::Backed(_) => panic!("expected an owned payload"),
        }
    }

    fn key(id: u64) -> Key {
        Key {
            path_hash: 0x1234_5678 ^ id.wrapping_mul(0x9e37_79b9),
            file_size: 4 * GIB,
            file_time: 1_700_000_000,
            offset: id * 65_536,
            source_size: 32_768,
            intermediate_size: 48_000,
            destination_size: 65_536,
            decoding: 0x3,
        }
    }

    #[test]
    fn the_cap_defaults_to_auto_and_stays_inside_the_pc() {
        for off in [Some("0"), Some("off"), Some("FALSE"), Some("no"), Some("bogus")] {
            assert_eq!(cap_bytes(off, Some(64 * GIB)), 0);
        }
        // Unset (or empty) is off.
        assert_eq!(cap_bytes(None, Some(32 * GIB)), 0);
        assert_eq!(cap_bytes(Some(""), Some(32 * GIB)), 0);
        assert_eq!(cap_bytes(Some("auto"), Some(16 * GIB)), 0);
        assert_eq!(cap_bytes(Some("auto"), Some(31 * GIB)), 2 * GIB);
        assert_eq!(cap_bytes(Some("AUTO"), Some(48 * GIB)), 6 * GIB);
        assert_eq!(cap_bytes(Some("auto"), Some(64 * GIB)), 8 * GIB);
        assert_eq!(cap_bytes(Some("auto"), Some(128 * GIB)), 8 * GIB);
        assert_eq!(cap_bytes(Some("auto"), None), 0);
        // A number: at most half the RAM, 6 GiB left, 32 GiB.
        assert_eq!(cap_bytes(Some("8192"), Some(64 * GIB)), 8 * GIB);
        assert_eq!(cap_bytes(Some("24576"), Some(32 * GIB)), 16 * GIB);
        assert_eq!(cap_bytes(Some("8192"), Some(8 * GIB)), 2 * GIB);
        assert_eq!(cap_bytes(Some("999999"), Some(256 * GIB)), MOST_MIB * MIB);
    }

    #[test]
    fn watch_preserves_history_for_plain_and_large_decoded_reads() {
        let small = Key { destination_size: (16 << 10) - 1, ..key(7) };
        assert!(use_stream_history(small, Band::Normal));
        assert!(!use_stream_history(small, Band::Watch));
        assert!(use_stream_history(Key { decoding: 0, ..small }, Band::Watch));
        assert!(use_stream_history(Key { destination_size: 16 << 10, ..small }, Band::Watch));
        assert!(!use_stream_history(key(7), Band::High));
    }

    #[test]
    fn only_large_cold_reads_wait_for_reuse_in_a_pressured_shard() {
        let mut s = Shard::new(128 * MIB);
        let large = Key { destination_size: 256 << 10, ..key(7) };
        assert!(s.admit(large, Band::Watch));
        s.used = 40 * MIB;
        assert!(s.admit(key(42), Band::Watch));
        assert!(s.admit(large, Band::Normal));
        assert!(!s.admit(large, Band::Watch));
        assert!(s.admit(large, Band::Watch));
        assert!(s.get(&large).is_none());
    }

    #[test]
    fn trimming_does_not_immediately_reopen_the_cache() {
        let cap = 2 << 30;
        let mut band = Band::Normal;
        for free in [WATCH_FREE_BYTES - 1, WATCH_FREE_BYTES + (cap / 2) - 1, WATCH_FREE_BYTES] {
            band = pressure_band(band, free, cap);
            assert_eq!(band, Band::Watch);
        }
        assert_eq!(pressure_band(band, WATCH_FREE_BYTES + cap / 2, cap), Band::Normal);
        assert_eq!(pressure_band(band, HIGH_FREE_BYTES - 1, cap), Band::High);
        assert_eq!(pressure_band(Band::High, HIGH_FREE_BYTES + 1, cap), Band::High);
        assert_eq!(pressure_band(Band::High, HIGH_FREE_BYTES + cap / 2, cap), Band::Watch);
        assert_eq!(pressure_band(Band::High, WATCH_FREE_BYTES + (1 << 30), 32 << 30), Band::Normal);
    }

    #[test]
    fn a_shard_evicts_the_least_recently_used_and_trims() {
        let mut shard = Shard::new(1024);
        let (k1, k2, k3) = (key(1), key(2), key(3));
        assert_eq!(shard.insert(k1, Bytes::Owned(Arc::from(vec![1u8; 400])), Band::Normal), Insert::Inserted { evicted: 0, evicted_bytes: 0 });
        assert_eq!(shard.insert(k2, Bytes::Owned(Arc::from(vec![2u8; 400])), Band::Normal), Insert::Inserted { evicted: 0, evicted_bytes: 0 });
        // k1 used: k2 is the least recent.
        assert_eq!(shard.get(&k1).map(owned).as_deref(), Some(&[1u8; 400][..]));
        assert_eq!(shard.insert(k1, Bytes::Owned(Arc::from(vec![1u8; 400])), Band::Normal), Insert::AlreadyThere);
        assert_eq!(shard.used, 800);
        assert_eq!(shard.insert(k3, Bytes::Owned(Arc::from(vec![3u8; 400])), Band::Normal), Insert::Inserted { evicted: 1, evicted_bytes: 400 });
        assert!(shard.get(&k2).is_none());
        assert_eq!(shard.get(&k1).map(owned).as_deref(), Some(&[1u8; 400][..]));
        assert_eq!(shard.get(&k3).map(owned).as_deref(), Some(&[3u8; 400][..]));
        shard.check();
        // Low memory: half (k1 goes, k3 stays).
        let locked = Mutex::new(shard);
        assert_eq!(trim_to(&locked, band_cap(1024, Band::Watch)), (1, 400, 400));
        let mut shard = locked.into_inner().unwrap();
        assert!(shard.get(&k3).is_some());
        shard.check();
        // Very low: nothing taken, everything trimmed.
        assert_eq!(shard.insert(k2, Bytes::Owned(Arc::from(vec![2u8; 200])), Band::High), Insert::Pressure);
        let locked = Mutex::new(shard);
        assert_eq!(trim_to(&locked, band_cap(1024, Band::High)), (1, 400, 0));
        let mut shard = locked.into_inner().unwrap();
        assert_eq!((shard.used, shard.live), (0, 0));
        shard.check();
        // An entry above half the shard is too large.
        assert_eq!(shard.insert(k1, Bytes::Owned(Arc::from(vec![1u8; 513])), Band::Normal), Insert::TooLarge);
    }

    #[test]
    fn admission_keeps_the_lru_intact_when_the_candidate_needs_too_many_victims() {
        for (band, rejection) in [(Band::Normal, Insert::TooLarge), (Band::Watch, Insert::Pressure)] {
            let mut shard = Shard::new(512);
            let count = band_cap(512, band);
            for id in 0..count {
                assert!(matches!(shard.insert(key(id), Bytes::Owned(Arc::from([0])), band), Insert::Inserted { evicted: 0, .. }));
            }
            let mut candidate = Some(Bytes::Owned(Arc::from(vec![1; MOST_EVICTIONS + 1])));
            let mut retired = Vec::new();
            assert_eq!(shard.insert_retiring(key(count), &mut candidate, band, &mut retired), rejection);
            assert!(candidate.is_some() && retired.is_empty());
            assert_eq!(shard.used, count);
            let mut at = shard.tail;
            for id in 0..count {
                let slot = &shard.slots[at as usize];
                assert_eq!(slot.key, key(id));
                at = slot.prev;
            }
            assert_eq!(at, NONE);
            shard.check();

            let Some(Bytes::Owned(oldest)) = &shard.slots[shard.tail as usize].data else { panic!("missing oldest payload") };
            let oldest = Arc::downgrade(oldest);
            let mut candidate = Some(Bytes::Owned(Arc::from(vec![1; MOST_EVICTIONS])));
            assert_eq!(
                shard.insert_retiring(key(count), &mut candidate, band, &mut retired),
                Insert::Inserted { evicted: MOST_EVICTIONS as u32, evicted_bytes: MOST_EVICTIONS as u64 },
            );
            assert!(candidate.is_none());
            assert_eq!(retired.len(), MOST_EVICTIONS);
            assert_eq!(oldest.strong_count(), 1);
            retired.clear();
            assert_eq!(oldest.strong_count(), 0);
            assert_eq!(shard.slots[shard.tail as usize].key, key(MOST_EVICTIONS as u64));
            shard.check();
        }
    }

    #[test]
    fn pressure_trim_limits_each_batch_but_reaches_the_target() {
        let mut shard = Shard::new(1024);
        let count = (2 * TRIM_BATCH + 7) as u32;
        for id in 0..count {
            let data = Bytes::Owned(Arc::from([id as u8]));
            assert!(matches!(shard.insert(key(id.into()), data, Band::Normal), Insert::Inserted { .. }));
        }
        // A request already using key 0 keeps its data, even after the
        // cache drops its last reference. Touching it also changes the LRU.
        let read = owned(shard.get(&key(0)).unwrap());
        let locked = Mutex::new(shard);
        assert_eq!(trim_to(&locked, 1), (count - 1, u64::from(count - 1), 1));
        {
            let mut shard = locked.lock().unwrap();
            shard.check();
            assert!(Arc::ptr_eq(&read, &owned(shard.get(&key(0)).unwrap())));
        }
        assert_eq!(trim_to(&locked, 0), (1, 1, 0));
        assert_eq!(Arc::strong_count(&read), 1);
        assert_eq!(&*read, &[0]);
        let mut shard = locked.into_inner().unwrap();
        shard.check();
        assert!(matches!(shard.insert(key(42), Bytes::Owned(Arc::from([9])), Band::Normal), Insert::Inserted { .. }));
        shard.check();
        assert_eq!(shard.slots.len(), count as usize);
    }

    #[test]
    fn large_pressure_evictions_transfer_ownership_before_freeing() {
        let mut shard = Shard::new(16 * MIB);
        let big = TRIM_BATCH_BYTES + 1;
        for (id, size) in [(1, 1), (2, big), (3, 1)] {
            let bytes = Bytes::Owned(Arc::from(vec![0; size as usize]));
            assert!(matches!(shard.insert(key(id), bytes, Band::Normal), Insert::Inserted { .. }));
        }
        let locked = Mutex::new(shard);
        let mut retired = [const { None }; TRIM_BATCH];
        for expected in [1, big, 1] {
            let mut shard = locked.lock().unwrap();
            let tail = &shard.slots[shard.tail as usize];
            let Some(Bytes::Owned(bytes)) = &tail.data else { panic!("expected an owned payload") };
            let weak = Arc::downgrade(bytes);
            assert_eq!(shard.trim_batch(0, &mut retired), (1, expected));
            shard.check();
            drop(shard);
            assert_eq!(weak.strong_count(), 1);
            drop(retired[0].take());
            assert_eq!(weak.strong_count(), 0);
        }
        assert_eq!(trim_to(&locked, 0), (0, 0, 0));
    }

    #[test]
    fn random_use_matches_a_byte_oracle_through_band_changes() {
        let shards: Vec<_> = (0..SHARDS).map(|_| Mutex::new(Shard::new(4096))).collect();
        let mut oracle: HashMap<Key, Vec<u8>> = HashMap::new();
        let mut rng: u64 = 0xD570_CA5E_2026_1208;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let mut hits = 0u64;
        for step in 0..2_500u32 {
            let band = match step % 500 {
                0..=399 => Band::Normal,
                400..=474 => Band::Watch,
                _ => Band::High,
            };
            if step % 100 == 0 {
                for shard in &shards {
                    let _ = trim_to(shard, band_cap(4096, band));
                    shard.lock().unwrap().check();
                }
            }
            let id = next() % 180;
            let k = key(id);
            let mut shard = shards[k.shard()].lock().unwrap();
            if let Some(cached) = shard.get(&k).map(owned) {
                assert_eq!(&*cached, oracle[&k].as_slice(), "wrong bytes at step {step}");
                hits += 1;
            } else {
                let len = ((next() % 1_536) + 64) as usize;
                let bytes: Vec<u8> = (0..len).map(|i| ((id as usize).wrapping_mul(31) ^ i ^ (i >> 5)) as u8).collect();
                if matches!(shard.insert(k, Bytes::Owned(Arc::from(bytes.as_slice())), band), Insert::Inserted { .. }) {
                    oracle.insert(k, bytes);
                }
            }
            if step % 50 == 0 {
                shard.check();
            }
        }
        assert!(hits > 200, "the workload hits ({hits})");
        for shard in &shards {
            shard.lock().unwrap().check();
        }
    }

    #[test]
    fn decoding_and_the_middle_size_are_part_of_the_key() {
        let mut shard = Shard::new(4096);
        let mut raw = key(7);
        raw.decoding = 0;
        let mut zlib = raw;
        zlib.decoding = 1;
        let mut zlib_other = zlib;
        zlib_other.intermediate_size += 16;
        assert!(matches!(shard.insert(raw, Bytes::Owned(Arc::from(vec![0xAAu8; 256])), Band::Normal), Insert::Inserted { .. }));
        assert!(shard.get(&zlib).is_none());
        assert!(matches!(shard.insert(zlib, Bytes::Owned(Arc::from(vec![0xBBu8; 256])), Band::Normal), Insert::Inserted { .. }));
        assert!(shard.get(&zlib_other).is_none());
        assert_eq!(shard.get(&raw).map(owned).as_deref(), Some(&[0xAAu8; 256][..]));
        assert_eq!(shard.get(&zlib).map(owned).as_deref(), Some(&[0xBBu8; 256][..]));
        shard.check();
    }
}
