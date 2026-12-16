//! Ported 2026-12-08 from GIMZZY's larp v4.0.4 (GPL-3.0-or-later, as larp). An unset
//! switch reuses (`1`). `report` only counts. `0` or `off` turns it off.
//!
//! `LARP_RT_STRUCT_CACHE=report|verify|1` (6 Dec 2026): a rehydrate of a
//! structure the layer has already built from the same inputs takes the
//! built one instead of a full build on the card.
//!
//! The title loads prebuilt bottom levels (its rehydrate call); the layer
//! builds each in full from the description's inputs ([`super::rehydrated`]),
//! into a range of a slab ([`super::Lease`]) with its positions' copy in the
//! pool ([`super::Range`]). What the host builds depends only on: the
//! D3D12 build flags (the title's), each geometry's description (its flags,
//! formats, counts, stride, corner swap, transform present), each
//! transform's 48 bytes, and the bytes of the vertices (with a quantised
//! geometry's 32-byte header) and indices the descriptions name. The key
//! ([`Key`], 128 bits, two multiply-xorshift lanes) is made of exactly
//! those, with the buffers' addresses left out (a reload elsewhere matches),
//! and made cheap by sampling the buffers' bytes: a buffer up to 8 KiB whole,
//! else its first and last 4 KiB and 32 runs of 256 bytes spread evenly
//! between (at most 16 KiB read per buffer, from title memory). An unwritten
//! piece is read at its system copy, the title bytes that were uploaded, so
//! the same mesh matches after the piece moves. Not keyed (counted, built as
//! before): top levels, structures built with `ALLOW_UPDATE` (an update would
//! write the shared one), a piece a shader was declared to write, a piece
//! address with no live piece, memory the GPU owns that is not a piece's
//! system copy, unreadable descriptions.
//!
//! `report`: keys are kept as `1` would keep them (same bound and age); the
//! rehydrates whose key was kept are counted with their MB (what `1` would
//! not build), and of them those whose buffers moved.
//! `verify`: as `report`, and each keyed rehydrate also hashes its buffers'
//! bytes in full; a kept key whose full hash differs is counted (must be
//! zero: the sampled key took two different inputs as one). Everything is
//! still built.
//! `1`: a rehydrate whose key is kept, and whose structure's build has been
//! sent (the list that built it was submitted), maps the kept structure at
//! its name: the same slab range, positions copy and compacted size, no
//! card work. A range kept here is never built into again in place
//! ([`super::Lease::cached`]).
//!
//! Bound: `LARP_RT_STRUCT_CACHE_MB` (default 1024) of slab ranges and
//! positions copies kept; an entry not used for `LARP_RT_STRUCT_CACHE_SECS`
//! (default 120) goes, at most a few a frame, and the least recently used
//! go past the bound. What
//! it displaces: card memory of structures the title no longer has loaded
//! (the slabs are ray tracing's card memory, `crate::hostmem` RayTracing;
//! the copies hold tiles of the reserved positions' pool). On allocation
//! failure [`with_relief`] retries after releasing cached structures.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use super::{Lease, PostBuild, Range};

pub(crate) const OFF: u8 = 0;
pub(crate) const REPORT: u8 = 1;
pub(crate) const VERIFY: u8 = 2;
pub(crate) const LIVE: u8 = 3;

/// The switch, read once.
pub(crate) fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let text = std::env::var("LARP_RT_STRUCT_CACHE").unwrap_or_default();
        let mode = match text.trim() {
            "0" | "off" => OFF,
            "" | "1" | "on" => LIVE,
            "report" => REPORT,
            "verify" => VERIFY,
            other => {
                tracing::warn!("LARP_RT_STRUCT_CACHE={other} is not report, verify or 1; off");
                OFF
            }
        };
        if mode != OFF {
            tracing::info!(
                mode = if text.trim().is_empty() { "1 (unset)" } else { text.trim() },
                mb = bound() >> 20,
                secs = age().as_secs(),
                "LARP_RT_STRUCT_CACHE: rehydrated structures kept by their inputs"
            );
        }
        mode
    })
}

fn bound() -> u64 {
    static MB: OnceLock<u64> = OnceLock::new();
    *MB.get_or_init(|| {
        // 64 MB filled up in play and then let structures go every frame.
        // 128 MB did the same once the world was dense (kept 127.5 of 128,
        // then tens of structures rebuilt each frame). 512 MB filled in a
        // short city session and then let structures go while they were
        // still inside the age window. 1024 MB is the next step and is
        // still a small share of this card's budget. A longer session can
        // still fill it. An explicit `LARP_RT_STRUCT_CACHE_MB` wins.
        std::env::var("LARP_RT_STRUCT_CACHE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(1024)
    }) << 20
}

fn age() -> std::time::Duration {
    static SECS: OnceLock<u64> = OnceLock::new();
    std::time::Duration::from_secs(*SECS.get_or_init(|| {
        // 30 s let a load of structures go together. The frames that then
        // built them again were the slow ones, while the cache was still
        // under its size bound. 120 s keeps a place the player walks back
        // into. An explicit `LARP_RT_STRUCT_CACHE_SECS` wins.
        std::env::var("LARP_RT_STRUCT_CACHE_SECS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(120)
    }))
}

/// How many expired entries one frame may drop. Letting a few hundred go in
/// one call frees their card resources on the same frame that builds the
/// ones still in view.
const AGE_A_FRAME: u32 = 8;

// ---- the key ----

/// Two 64-bit lanes over little-endian words, each its own multiplier and seed.
struct Hasher([u64; 2]);

impl Hasher {
    const K: [u64; 2] = [0x9E37_79B9_7F4A_7C15, 0xC2B2_AE3D_27D4_EB4F];

    fn new(seed: u64) -> Hasher {
        Hasher([seed ^ 0x243F_6A88_85A3_08D3, seed.rotate_left(32) ^ 0x1319_8A2E_0370_7344])
    }

    fn word(&mut self, w: u64) {
        for (h, k) in self.0.iter_mut().zip(Self::K) {
            let x = (*h ^ w).wrapping_mul(k);
            *h = x ^ (x >> 31) ^ (x << 17);
        }
    }

    fn bytes(&mut self, b: &[u8]) {
        let mut chunks = b.chunks_exact(8);
        for c in &mut chunks {
            self.word(u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]));
        }
        let rest = chunks.remainder();
        if !rest.is_empty() {
            let mut w = [0u8; 8];
            w[..rest.len()].copy_from_slice(rest);
            self.word(u64::from_le_bytes(w) ^ ((rest.len() as u64) << 56));
        }
        self.word(b.len() as u64);
    }

    fn finish(&self) -> Key {
        Key(self.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub(super) struct Key([u64; 2]);

/// A rehydrate's key and what goes with it: its bytes in inputs, a hash of its buffers'
/// addresses (to tell a reload elsewhere), and in `verify` the full hash of its buffers.
pub(super) struct Keyed {
    key: Key,
    places: u64,
    full: Option<Key>,
}

/// Why a rehydrate was not keyed.
const W_TOP: usize = 0;
const W_UPDATE: usize = 1;
const W_OWNED: usize = 2;
const W_UNREADABLE: usize = 3;

/// Where the key reads `[at, at + len)`. `in_piece` with `sys` from
/// [`crate::pieces::readable_unwritten`]: None when a shader wrote the piece.
/// `sys_still_piece` when that address is still inside the piece range (no live
/// piece, so the address handed back cannot be read). `owned` for a GPU-owned
/// reservation that is not a piece. `landed` when that piece's latest copy
/// has been taken by a submission (`crate::pieces::upload_landed`).
fn key_address(
    at: u64,
    len: u64,
    in_piece: bool,
    sys: Option<u64>,
    sys_still_piece: bool,
    owned: bool,
    landed: bool,
) -> Result<u64, usize> {
    if len == 0 {
        return Ok(at);
    }
    if in_piece {
        // A build before the copy is submitted reads the previous card
        // bytes and would be reused under this key until the entry ages out.
        if !landed {
            return Err(W_OWNED);
        }
        let Some(sys) = sys else { return Err(W_OWNED) };
        if sys_still_piece {
            return Err(W_OWNED);
        }
        return Ok(sys);
    }
    if owned {
        return Err(W_OWNED);
    }
    Ok(at)
}

/// Address whose bytes the key hashes.
fn bytes_at(at: u64, len: u64) -> Result<u64, usize> {
    if len == 0 {
        return Ok(at);
    }
    if crate::pieces::holds(at, len) {
        let uploaded = crate::pieces::upload_landed(at);
        let sys = crate::pieces::readable_unwritten(at, len, crate::pieces::Reader::Header);
        let still = sys.is_some_and(|s| crate::pieces::holds(s, 1));
        return key_address(at, len, true, sys, still, false, uploaded);
    }
    key_address(at, len, false, None, false, crate::regions::owned(at as usize, len as usize), false)
}

/// Hashes `len` bytes at `at` into `h`: up to 8 KiB whole, else sampled (module comment);
/// `full`: whole, in 64 KiB reads.
fn content(h: &mut Hasher, at: u64, len: u64, full: bool) -> Result<(), usize> {
    let mut buf = Vec::new();
    let mut take = |h: &mut Hasher, from: u64, n: u64| -> Result<(), usize> {
        buf.resize(n as usize, 0);
        if !crate::host::read_into((at + from) as *const u8, &mut buf) {
            return Err(W_UNREADABLE);
        }
        h.word(from);
        h.bytes(&buf);
        Ok(())
    };
    if full || len <= 8 << 10 {
        let mut from = 0;
        while from < len {
            let n = (len - from).min(64 << 10);
            take(h, from, n)?;
            from += n;
        }
    } else {
        take(h, 0, 4 << 10)?;
        let span = len - (8 << 10);
        for k in 0..32u64 {
            let from = (4 << 10) + (span * k / 32) / 256 * 256;
            take(h, from, 256u64.min(len - (4 << 10) - from))?;
        }
        take(h, len - (4 << 10), 4 << 10)?;
    }
    h.word(len);
    Ok(())
}

/// The key of the rehydrate description at `d` ([`super::rehydrated`]: inputs at +8), or why
/// none (counted).
pub(super) fn key(d: u64) -> Option<Keyed> {
    let made = key_of(d);
    match made {
        Ok(k) => {
            add(K_KEYED, 1);
            Some(k)
        }
        Err(w) => {
            add(K_UNKEYED + w, 1);
            None
        }
    }
}

fn key_of(d: u64) -> Result<Keyed, usize> {
    let h = super::header(d + 8).map_err(|_| W_UNREADABLE)?;
    if h.top {
        return Err(W_TOP);
    }
    if h.flags & 0x1 != 0 {
        return Err(W_UPDATE);
    }
    let full = mode() == VERIFY;
    let mut k = Hasher::new(1);
    let mut f = Hasher::new(2);
    let mut places = Hasher::new(3);
    k.word(u64::from(h.flags));
    k.word(u64::from(h.count));
    for i in 0..u64::from(h.count.min(super::MOST_GEOMETRIES)) {
        let g = h.descs + i * 56;
        let mut raw = super::read::<[u64; 7]>(g).ok_or(W_UNREADABLE)?;
        // Key and validate the same snapshot, even when the title updates the descriptor.
        let desc = super::describe_words(raw, 0).map_err(|_| W_UNREADABLE)?;
        // The addresses out: the transform's (+8; its bytes are keyed instead, and whether it
        // is there), the index and vertex buffers' (+32, +40).
        raw[1] = u64::from(raw[1] != 0);
        raw[4] = 0;
        raw[5] = 0;
        for w in raw {
            k.word(w);
        }
        places.word(desc.ib);
        places.word(desc.vb);
        if desc.transform != 0 {
            let t = super::read::<[u64; 6]>(desc.transform).ok_or(W_UNREADABLE)?;
            for w in t {
                k.word(w);
            }
        }
        if desc.vertices > 0 {
            let len = u64::from(desc.vertices - 1) * desc.stride + super::vertex_bytes(desc.vertex_format);
            let (at, len) = if desc.vertex_format == 16 {
                (desc.vb.checked_sub(super::HEADER).ok_or(W_UNREADABLE)?, len + super::HEADER)
            } else {
                (desc.vb, len)
            };
            let at = bytes_at(at, len)?;
            content(&mut k, at, len, false)?;
            if full {
                content(&mut f, at, len, true)?;
            }
        }
        let indices = match desc.index_format {
            0 => 0,
            57 => u64::from(desc.indices) * 2,
            42 => u64::from(desc.indices) * 4,
            _ => crate::bvh::packed_indices(desc.ib),
        };
        if desc.index_format != 0 {
            if indices == 0 {
                return Err(W_UNREADABLE);
            }
            let ib = bytes_at(desc.ib, indices)?;
            content(&mut k, ib, indices, false)?;
            if full {
                content(&mut f, ib, indices, true)?;
            }
        }
    }
    Ok(Keyed { key: k.finish(), places: places.finish().0[0], full: full.then(|| f.finish()) })
}

// ---- the cache ----

struct Entry {
    /// Slab range and positions copy bytes it holds (in `report` and `verify`, what `1` would).
    bytes: u64,
    used: std::time::Instant,
    places: u64,
    full: Option<Key>,
    kept: Option<Kept>,
}

/// What `1` keeps of a built structure.
struct Kept {
    lease: Arc<Lease>,
    range: Option<Arc<Range>>,
    compacted: Option<(Arc<PostBuild>, u32)>,
    compactable: bool,
    /// The list that built it was submitted.
    sent: Arc<AtomicBool>,
}

// SAFETY: D3D12 objects are free-threaded; the post-build mapping is only read.
unsafe impl Send for Kept {}

#[derive(Default)]
struct Cache {
    by_key: HashMap<Key, Entry>,
    // Both expiration and capacity eviction use the same oldest entry.
    // Include the key because multiple builds can share a timestamp.
    by_age: BTreeSet<(std::time::Instant, Key)>,
    bytes: u64,
    /// Limit age-based retirements to one batch per frame.
    last_age_frame: Option<u64>,
}

impl Cache {
    fn touch(&mut self, key: Key, now: std::time::Instant) -> Option<&Entry> {
        let entry = self.by_key.get_mut(&key)?;
        if now > entry.used {
            self.by_age.remove(&(entry.used, key));
            entry.used = now;
            self.by_age.insert((now, key));
        }
        Some(entry)
    }

    fn insert(&mut self, key: Key, entry: Entry, limit: u64) -> Vec<Entry> {
        let mut gone = Vec::new();
        let used = entry.used;
        self.bytes += entry.bytes;
        if let Some(old) = self.by_key.insert(key, entry) {
            self.by_age.remove(&(old.used, key));
            self.bytes -= old.bytes;
            gone.push(old);
        }
        self.by_age.insert((used, key));
        while self.bytes > limit {
            gone.push(self.pop_oldest());
            add(K_EVICTED, 1);
        }
        gone
    }

    fn pop_oldest(&mut self) -> Entry {
        let (_, key) = self.by_age.pop_first().expect("nonempty RT cache");
        let entry = self.by_key.remove(&key).expect("indexed RT structure");
        self.bytes -= entry.bytes;
        entry
    }

    fn take_for_room(&mut self, bytes: u64) -> Vec<Entry> {
        let target = self.bytes.saturating_sub(bytes.max(self.bytes / 8));
        if target == 0 {
            self.bytes = 0;
            self.by_age.clear();
            return self.by_key.drain().map(|(_, e)| e).collect();
        }
        let mut gone = Vec::new();
        while self.bytes > target {
            gone.push(self.pop_oldest());
        }
        gone
    }
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut Cache) -> R) -> R {
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    f(c.get_or_insert_with(Cache::default))
}

/// What a hit maps at the name.
pub(super) struct Hit {
    pub(super) lease: Arc<Lease>,
    pub(super) range: Option<Arc<Range>>,
    pub(super) compacted: Option<(Arc<PostBuild>, u32)>,
    pub(super) compactable: bool,
}

/// Before the rehydrate of `keyed` is built: in `1`, the kept structure if there is one whose
/// build was sent; in `report` and `verify`, counted (and compared) only. `None`: build it.
pub(super) fn look(keyed: &Keyed) -> Option<Hit> {
    let now = std::time::Instant::now();
    let (hit, gone) = with(|c| {
        let gone = age_out(c, now, crate::frame::current());
        let Some(e) = c.touch(keyed.key, now) else {
            add(K_MISSES, 1);
            return (None, gone);
        };
        if e.places != keyed.places {
            add(K_HITS_MOVED, 1);
        }
        if let (Some(a), Some(b)) = (&e.full, &keyed.full) {
            add(K_COMPARED, 1);
            if a != b {
                add(K_MISMATCH, 1);
            }
        }
        let hit = match &e.kept {
            Some(k) if k.sent.load(Ordering::Acquire) => Some(Hit {
                lease: k.lease.clone(),
                range: k.range.clone(),
                compacted: k.compacted.clone(),
                compactable: k.compactable,
            }),
            Some(_) => {
                add(K_UNSENT, 1);
                None
            }
            None => None,
        };
        add(K_HITS, 1);
        add(K_HIT_BYTES, e.bytes);
        (hit, gone)
    });
    drop(gone);
    if hit.is_some() {
        add(K_REUSED, 1);
    }
    hit
}

/// After the rehydrate of `keyed` was recorded for the structure now at `dest` (`l`: the
/// title's host list it was recorded for, whose submission sends it): kept.
pub(super) fn built(l: &crate::host::HostList, dest: u64, keyed: Keyed, result_bytes: u64) {
    let now = std::time::Instant::now();
    let kept = if mode() == LIVE {
        let m = super::map_read();
        let Some(s) = m.as_ref().and_then(|m| m.get(&dest)).filter(|s| !s.top && !s.updatable) else { return };
        let Some(lease) = s.lease.clone() else { return };
        lease.cached.store(true, Ordering::Relaxed);
        let sent = Arc::new(AtomicBool::new(false));
        Some(Kept { lease, range: s.range.clone(), compacted: s.compacted.clone(), compactable: s.compactable, sent })
    } else {
        None
    };
    if let Some(k) = &kept {
        let sent = k.sent.clone();
        l.defer_host(move || sent.store(true, Ordering::Release));
    }
    let bytes = kept.as_ref().map_or(result_bytes, |k| k.lease.len + k.range.as_ref().map_or(0, |r| r.len));
    let gone = with(|c| {
        add(K_KEPT, 1);
        c.insert(keyed.key, Entry { bytes, used: now, places: keyed.places, full: keyed.full, kept }, bound())
    });
    // (ranges and leases go back outside the cache's lock)
    drop(gone);
}

/// Entries not used for [`age`] taken out (given back by the caller, outside the lock).
/// At most [`AGE_A_FRAME`] a frame, oldest first. The rest wait for a later frame.
fn age_out(c: &mut Cache, now: std::time::Instant, frame: u64) -> Vec<Entry> {
    if c.last_age_frame == Some(frame) {
        return Vec::new();
    }
    c.last_age_frame = Some(frame);
    let mut gone = Vec::new();
    while gone.len() < AGE_A_FRAME as usize
        && c.by_age.first().is_some_and(|&(used, _)| now.saturating_duration_since(used) > age())
    {
        gone.push(c.pop_oldest());
        add(K_AGED, 1);
    }
    gone
}

/// Model releasing cache-only ranges oldest first. Only the entries in the
/// first usable hole have to go, regardless of how many others were tried.
fn position_victims(
    mut free: super::Runs, bytes: u64, candidates: impl Iterator<Item = (Key, u64, u64)>,
) -> Vec<Key> {
    let mut tried = Vec::new();
    for (key, at, len) in candidates {
        tried.push((key, at));
        let (start, size) = free.give(at, len);
        if size >= bytes {
            return tried.into_iter()
                .filter_map(|(k, a)| (start <= a && a < start + bytes).then_some(k))
                .collect();
        }
    }
    Vec::new()
}

fn free_positions(bytes: u64) -> Option<Vec<Entry>> {
    // Freeze the candidate set while sampling free space. Never wait on
    // either lock and leave the real allocation to the pool on retry.
    let mut guard = CACHE.try_lock().ok()?;
    let c = guard.as_mut()?;
    let free = super::POOL.try_lock().ok()?.as_ref()?.free.clone();
    if free.0.values().any(|&n| n >= bytes) {
        return None;
    }
    let candidates = c.by_age.iter().filter_map(|&(_, key)| {
        let range = c.by_key[&key].kept.as_ref()?.range.as_ref()?;
        (Arc::strong_count(range) == 1).then_some((key, range.at, range.len))
    });
    let keys = position_victims(free, bytes, candidates);
    let mut gone = Vec::with_capacity(keys.len());
    for key in keys {
        let entry = c.by_key.remove(&key).expect("indexed RT structure");
        c.by_age.remove(&(entry.used, key));
        c.bytes -= entry.bytes;
        gone.push(entry);
    }
    Some(gone)
}

pub(super) fn with_relief<T>(bytes: u64, positions: bool, mut allocate: impl FnMut() -> Option<T>) -> Option<T> {
    let result = allocate();
    if result.is_some() || mode() != LIVE {
        return result;
    }
    if positions && let Some(gone) = free_positions(bytes) && !gone.is_empty() {
        add(K_RELIEVED, gone.len() as u64);
        add(K_TARGETED, gone.len() as u64);
        drop(gone);
        if let Some(value) = allocate() {
            return Some(value);
        }
    }
    for ask in [bytes.max(1), u64::MAX] {
        let gone = CACHE.try_lock().ok()?.as_mut()?.take_for_room(ask);
        if gone.is_empty() {
            break;
        }
        if ask == u64::MAX {
            add(K_FLUSHES, 1);
        }
        add(K_RELIEVED, gone.len() as u64);
        // Destructors return memory to the pool and slabs outside the cache lock.
        drop(gone);
        if let Some(value) = allocate() {
            return Some(value);
        }
    }
    None
}

// ---- counts ----

const K_KEYED: usize = 0;
const K_UNKEYED: usize = 1; // + a `W_`
const K_MISSES: usize = 5;
const K_HITS: usize = 6;
const K_HIT_BYTES: usize = 7;
const K_HITS_MOVED: usize = 8;
const K_REUSED: usize = 9;
const K_UNSENT: usize = 10;
const K_KEPT: usize = 11;
const K_EVICTED: usize = 12;
const K_AGED: usize = 13;
const K_RELIEVED: usize = 14;
const K_COMPARED: usize = 15;
/// Must be zero (`verify`).
const K_MISMATCH: usize = 16;
const K_TARGETED: usize = 17;
const K_FLUSHES: usize = 18;
static K: [AtomicU64; 19] = [const { AtomicU64::new(0) }; 19];

fn add(at: usize, n: u64) {
    K[at].fetch_add(n, Ordering::Relaxed);
}

/// The line, per frame (every build; only with the switch set).
pub(crate) fn log(frames: f64) {
    let k = K.each_ref().map(|c| c.swap(0, Ordering::Relaxed));
    let m = mode();
    if m == OFF {
        return;
    }
    if k[K_RELIEVED] != 0 {
        tracing::info!(evicted = k[K_RELIEVED], targeted = k[K_TARGETED], full_flushes = k[K_FLUSHES],
            "RT allocation pressure since last report");
    }
    let (entries, bytes) = {
        let c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        c.as_ref().map_or((0, 0), |c| (c.by_key.len(), c.bytes))
    };
    let f = |i: usize| k[i] as f64 / frames.max(1.0);
    tracing::info!(
        "LARP_RT_STRUCT_CACHE={} per frame: rehydrates keyed {:.2}, not keyed {:.2} (top level {:.2}, with ALLOW_UPDATE \
         {:.2}, buffers in GPU-owned memory or pieces {:.2}, unreadable {:.2}); key kept (a rebuild {} reuse) {:.2}, \
         {:.2} MB, of them the buffers moved {:.2}; reused {:.2}, kept but its build not sent yet {:.2}; new {:.2}; \
         let go: past the bound {:.2}, aged {:.2}, for room {:.2}; kept now {} ({:.1} MB of {} MB); full hashes \
         compared {:.2}; must be 0: same key, other inputs {}",
        match m {
            REPORT => "report",
            VERIFY => "verify",
            _ => "1",
        },
        f(K_KEYED),
        f(K_UNKEYED) + f(K_UNKEYED + 1) + f(K_UNKEYED + 2) + f(K_UNKEYED + 3),
        f(K_UNKEYED + W_TOP),
        f(K_UNKEYED + W_UPDATE),
        f(K_UNKEYED + W_OWNED),
        f(K_UNKEYED + W_UNREADABLE),
        if m == LIVE { "taken as" } else { "that would" },
        f(K_HITS),
        f(K_HIT_BYTES) / 1048576.0,
        f(K_HITS_MOVED),
        f(K_REUSED),
        f(K_UNSENT),
        f(K_MISSES),
        f(K_EVICTED),
        f(K_AGED),
        f(K_RELIEVED),
        entries,
        bytes as f64 / 1048576.0,
        bound() >> 20,
        f(K_COMPARED),
        k[K_MISMATCH],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remember(c: &mut Cache, id: u64, used: std::time::Instant) {
        let bytes = id + 1;
        c.insert(Key([id, 0]), Entry { bytes, used, places: 0, full: None, kept: None }, u64::MAX);
    }

    #[test]
    fn positions_only_evict_entries_that_complete_the_hole() {
        let free = super::super::Runs(std::collections::BTreeMap::from([(16, 16), (48, 16)]));
        let entries = [(Key([0, 0]), 96, 16), (Key([1, 0]), 0, 16), (Key([2, 0]), 32, 16)];
        assert_eq!(position_victims(free.clone(), 64, entries.into_iter()), [Key([1, 0]), Key([2, 0])]);
        // Missing (pinned) span at 32..48 prevents joining the two holes.
        assert!(position_victims(free.clone(), 64, entries.into_iter().take(2)).is_empty());
        assert_eq!(position_victims(free, 32, entries.into_iter()), [Key([1, 0])]);
    }

    #[test]
    fn pressure_preserves_recent_hits_until_a_full_release_is_needed() {
        let mut c = Cache::default();
        let t = std::time::Instant::now();
        for id in 0..8 {
            remember(&mut c, id, t);
        }
        c.touch(Key([0, 0]), t + std::time::Duration::from_secs(1)).unwrap();
        let gone = c.take_for_room(1);
        assert_eq!(gone.iter().map(|e| e.bytes).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(c.bytes, 31);
        assert_eq!(c.take_for_room(9).len(), 2);
        assert_eq!(c.bytes, 22);
        assert!(c.by_key.contains_key(&Key([0, 0])));
        assert_eq!(c.take_for_room(u64::MAX).len(), 4);
        assert!(c.by_age.is_empty() && c.by_key.is_empty() && c.bytes == 0);
        assert!(c.take_for_room(1).is_empty());
    }

    #[test]
    fn eviction_respects_hits_replacements_and_equal_timestamps() {
        let mut c = Cache::default();
        let t = std::time::Instant::now();
        let later = t + std::time::Duration::from_secs(1);
        for id in 0..3 {
            remember(&mut c, id, t);
        }
        c.touch(Key([0, 0]), later).unwrap();
        remember(&mut c, 0, later);
        let new = Entry { bytes: 4, used: later, places: 0, full: None, kept: None };
        let gone = c.insert(Key([3, 0]), new, 5);
        assert_eq!(gone.iter().map(|e| e.bytes).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(c.bytes, 5);
        assert_eq!(c.by_age.len(), 2);
        assert!(c.by_key.contains_key(&Key([0, 0])));
        assert_eq!(age_out(&mut c, later + age() + std::time::Duration::from_secs(1), 1).len(), 2);
        assert_eq!(c.bytes, 0);
        assert!(c.by_age.is_empty() && c.by_key.is_empty());
    }

    #[test]
    fn aging_retires_only_eight_oldest_entries_per_frame() {
        let mut c = Cache::default();
        let start = std::time::Instant::now();
        let now = start + age() + std::time::Duration::from_secs(20);
        for id in 0..10 {
            remember(&mut c, id, start + std::time::Duration::from_secs(id));
        }
        remember(&mut c, 10, now);

        let gone = age_out(&mut c, now, 0);
        assert_eq!(gone.iter().map(|e| e.bytes).collect::<Vec<_>>(), (1..=8).collect::<Vec<_>>());
        assert_eq!(c.bytes, 9 + 10 + 11);
        assert_eq!(c.by_key.len(), 3);
        assert!(age_out(&mut c, now, 0).is_empty());
        assert_eq!(c.bytes, 9 + 10 + 11);

        let gone = age_out(&mut c, now, 1);
        assert_eq!(gone.iter().map(|e| e.bytes).collect::<Vec<_>>(), vec![9, 10]);
        assert_eq!(c.bytes, 11);
        assert_eq!(c.by_key.len(), 1);
        assert!(c.by_key.contains_key(&Key([10, 0])));
    }

    #[test]
    fn an_empty_aging_pass_is_not_repeated_until_the_next_frame() {
        let mut c = Cache::default();
        let start = std::time::Instant::now();
        assert!(age_out(&mut c, start, 7).is_empty());
        remember(&mut c, 0, start);
        let expired = start + age() + std::time::Duration::from_secs(1);
        assert!(age_out(&mut c, expired, 7).is_empty());
        assert_eq!(c.bytes, 1);
        assert_eq!(age_out(&mut c, expired, 8).len(), 1);
        assert_eq!(c.bytes, 0);
        assert!(c.by_key.is_empty());
    }

    #[test]
    fn an_unwritten_piece_is_keyed_from_its_system_copy() {
        let sys = 0x1000u64;
        let piece = 0xE000_0000u64;
        assert_eq!(key_address(piece, 64, true, Some(sys), false, false, true), Ok(sys));
        assert_eq!(key_address(piece, 64, true, Some(sys), false, false, false), Err(W_OWNED));
        assert_eq!(key_address(piece, 64, true, None, false, false, true), Err(W_OWNED));
        assert_eq!(key_address(piece, 64, true, Some(piece), true, false, true), Err(W_OWNED));
        assert_eq!(key_address(0x2000, 64, false, None, false, true, false), Err(W_OWNED));
        assert_eq!(key_address(0x2000, 64, false, None, false, false, false), Ok(0x2000));
        assert_eq!(key_address(piece, 0, true, None, true, true, false), Ok(piece));
    }
}
