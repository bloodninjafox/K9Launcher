//! Upload memory for bytes the CPU sends to buffers in the card's memory.
//! A user cuts a piece of `n` bytes, writes the bytes into it, and queues a
//! copy out of it; the submission that takes the copy marks the piece taken
//! by its number. Pieces are cut from arenas of [`ARENA`] bytes, and an arena
//! is cut from again once nothing waits in it and the highest submission
//! that took a piece of it has finished. A piece of more than
//! [`ARENA_PIECE_MOST`] bytes is an upload buffer of its own, which the
//! caller retires once its copy is on a queue.
//!
//! Each user keeps its own [`Staging`] behind its own lock (the buffer
//! objects' uploads, `crate::shadow`; the fed heap, `crate::heapfeed`): the
//! arenas are written only under it.
//!
//! The lock protects the arenas; the host's call that makes upload memory is
//! made with no lock held, since the submitting thread waits for the users'
//! locks. So [`Staging::cut`] never makes memory: where no arena has room
//! and none is free, or the piece is a buffer of its own, it says what is
//! wanted ([`Want`]). The user lets its lock go, has it made
//! ([`Want::make`]), takes the lock again and cuts the piece from what was
//! made ([`Staging::cut_with`]). If another producer already supplied room,
//! the caller releases its redundant allocation outside the lock.
//!
//! What the users keep for it: a piece's bytes are read and its copy queued
//! in one section of the user's lock, the cut included, so that a later
//! copy holds later bytes whichever threads make them.

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::host;

/// Bytes of an upload arena.
const ARENA: u64 = 16 << 20;
/// An upload of more than this gets a buffer of its own.
const ARENA_PIECE_MOST: u64 = 4 << 20;

/// Upload memory cut for one upload: the CPU writes the piece, and the
/// copy of the submission that takes it reads it.
pub(crate) struct Piece {
    pub(crate) buffer: ID3D12Resource,
    /// Where the piece begins in `buffer`.
    pub(crate) offset: u64,
    /// Where the CPU writes it (`buffer`'s mapping at `offset`).
    pub(crate) data: *mut u8,
    /// The arena it was cut from; none for a buffer of its own.
    pub(crate) arena: Option<usize>,
}

/// One arena of upload memory.
struct Arena {
    buffer: ID3D12Resource,
    data: *mut u8,
    /// Bytes cut since it was last (re)started.
    used: u64,
    /// Pieces not yet taken by a submission, including any extensions.
    waiting: u32,
    /// The highest submission that took a piece of it: it is used again
    /// once that one has finished and nothing waits in it.
    sent_in: u64,
}

/// A user's arenas.
pub(crate) struct Staging {
    arenas: Vec<Arena>,
    local_arenas: usize,
    /// Completion in the same fence domain as the values passed to `taken`.
    finished: fn() -> u64,
    /// The arena pieces are cut from now.
    current: Option<usize>,
    /// The name its arenas are given on the host.
    name: &'static str,
    /// Told of every upload buffer made: whether an arena, and its bytes.
    made: fn(bool, u64),
}

// SAFETY: the arenas' mappings are written only by the holder of the
// `Staging` (each user keeps it behind its own lock); D3D12 objects are
// free-threaded.
unsafe impl Send for Staging {}

impl Staging {
    /// No arenas yet. `name`: what its arenas are called on the host;
    /// `made`: told of each upload buffer made (whether an arena, bytes).
    pub(crate) const fn new(name: &'static str, made: fn(bool, u64), local_arenas: usize, finished: fn() -> u64) -> Staging {
        Staging { arenas: Vec::new(), current: None, name, made, local_arenas, finished }
    }

    /// Upload memory for `len` bytes: from an arena, or a buffer of its own
    /// over [`ARENA_PIECE_MOST`]. Makes nothing: where that takes upload
    /// memory not yet made, what is wanted, which the caller makes with its
    /// lock let go and cuts from with [`Staging::cut_with`].
    pub(crate) fn cut(&mut self, len: u64) -> Result<Piece, Want> {
        let (name, made) = (self.name, self.made);
        let want = |own| Want { len, own, name, made, local: !own && self.arenas.len() < self.local_arenas };
        if len > ARENA_PIECE_MOST {
            return Err(want(true));
        }
        let piece = len.max(1).next_multiple_of(16);
        if self.current.is_none_or(|i| self.arenas[i].used + piece > ARENA) {
            let finished = (self.finished)();
            let free = self
                .arenas
                .iter()
                .position(|a| a.waiting == 0 && a.sent_in <= finished);
            let Some(i) = free else {
                return Err(want(false));
            };
            self.arenas[i].used = 0;
            self.current = Some(i);
        }
        Ok(self.cut_current(piece))
    }

    /// Upload memory for `len` bytes from `made` (a [`Want`]'s, made with
    /// no lock held): a buffer of its own is the piece; an arena is added
    /// to the arenas, becomes the current one if that has no room for the
    /// piece, and the piece is cut from the current one. `Err(made)`, with
    /// nothing changed, where `made` cannot hold the piece (an arena for a
    /// piece over [`ARENA_PIECE_MOST`], a buffer of its own shorter than
    /// `len`): never for the `len` of the [`Want`] it was made for. The
    /// caller drops it with its lock let go.
    pub(crate) fn cut_with(&mut self, len: u64, made: Made) -> Result<Piece, Made> {
        if made.own {
            if made.len < len {
                return Err(made);
            }
            return Ok(Piece { buffer: made.buffer, offset: 0, data: made.data, arena: None });
        }
        if len > ARENA_PIECE_MOST {
            return Err(made);
        }
        self.arenas.push(Arena { buffer: made.buffer, data: made.data, used: 0, waiting: 0, sent_in: 0 });
        let piece = len.max(1).next_multiple_of(16);
        if self.current.is_none_or(|i| self.arenas[i].used + piece > ARENA) {
            self.current = Some(self.arenas.len() - 1);
        }
        Ok(self.cut_current(piece))
    }

    /// [`Staging::cut_with`] of `made` where there is some and it holds the
    /// piece, else [`Staging::cut`]. What of `made` is not used stays in it,
    /// for the caller to drop with its lock let go.
    pub(crate) fn cut_from(&mut self, len: u64, made: &mut Option<Made>) -> Result<Piece, Want> {
        // Allocation dropped the producer lock. Recheck before keeping another 16 MiB.
        if made.as_ref().is_some_and(|m| !m.own) && let Ok(piece) = self.cut(len) {
            return Ok(piece);
        }
        match made.take().map(|m| self.cut_with(len, m)) {
            Some(Ok(piece)) => Ok(piece),
            Some(Err(m)) => {
                *made = Some(m);
                self.cut(len)
            }
            None => self.cut(len),
        }
    }

    /// A piece of `piece` bytes (on 16) from the current arena, which has
    /// room for it.
    fn cut_current(&mut self, piece: u64) -> Piece {
        let i = self.current.expect("an arena with room is current");
        let a = &mut self.arenas[i];
        let at = a.used;
        a.used += piece;
        a.waiting += 1;
        // SAFETY: inside the arena's mapping (`ARENA` bytes).
        Piece { buffer: a.buffer.clone(), offset: at, data: unsafe { a.data.add(at as usize) }, arena: Some(i) }
    }

    /// Extend a piece still held by the same unsent batch. All of its ranges
    /// retire together, so the original waiting count and resource suffice.
    pub(crate) fn extend_pending(&mut self, i: usize, len: u64) -> Option<(u64, *mut u8)> {
        if self.current != Some(i) || len > ARENA_PIECE_MOST {
            return None;
        }
        let a = &mut self.arenas[i];
        let at = a.used;
        let end = at + len.max(1).next_multiple_of(16);
        if end > ARENA || a.waiting == 0 {
            return None;
        }
        a.used = end;
        // SAFETY: this tail is within the mapping and has never been handed out.
        Some((at, unsafe { a.data.add(at as usize) }))
    }

    /// A piece cut from arena `arena` (a [`Piece`]'s) is taken by
    /// submission `number`: the arena is used again once that one has
    /// finished. Nothing for a buffer of its own.
    pub(crate) fn taken(&mut self, arena: Option<usize>, number: u64) {
        if let Some(i) = arena {
            let a = &mut self.arenas[i];
            a.waiting = a.waiting.saturating_sub(1);
            a.sent_in = a.sent_in.max(number);
        }
    }
}

/// Upload memory a [`Staging::cut`] wants made: an arena, or a buffer of
/// its own of `len` bytes.
pub(crate) struct Want {
    len: u64,
    own: bool,
    local: bool,
    name: &'static str,
    made: fn(bool, u64),
}

impl Want {
    /// Makes it on the host, with no lock of the user's held (the host's
    /// call may wait). `None` if the host made no upload buffer.
    pub(crate) fn make(self) -> Option<Made> {
        let host = host()?;
        let bytes = if self.own { self.len } else { ARENA };
        // Move PCIe traffic to the producer. The copy queue still owns destination ordering.
        let pool = crate::hostmem::Pool::Upload;
        let (buffer, data) = if self.local && crate::cardmem::may_place(bytes)
            && let Some(mapped) = host.card_mapped_buffer(pool, bytes)
        {
            tracing::info!(target: "larp_gpu::performance", bytes, "GPU-local upload arena");
            mapped
        } else {
            host.upload_buffer(pool, bytes)?
        };
        if !self.own {
            let name = self.name;
            crate::host::name(&buffer, || name.into());
        }
        (self.made)(!self.own, bytes);
        Some(Made { buffer, data, own: self.own, len: bytes })
    }
}

/// Upload memory made for a [`Want`], for [`Staging::cut_with`].
pub(crate) struct Made {
    buffer: ID3D12Resource,
    data: *mut u8,
    own: bool,
    len: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    #[ignore = "requires a D3D12 adapter"]
    fn racing_allocations_and_copy_fence_reuse() {
        static DONE: AtomicU64 = AtomicU64::new(0);
        let mut pool = Staging::new("staging test", |_, _| {}, 0, || DONE.load(Ordering::Relaxed));
        let size = ARENA_PIECE_MOST;
        let mut a = pool.cut(size).err().unwrap().make();
        let mut b = pool.cut(size).err().unwrap().make();
        assert!(a.is_some() && b.is_some());
        for (i, pending) in [&mut a, &mut b, &mut None, &mut None].into_iter().enumerate() {
            let piece = pool.cut_from(size, pending).ok().unwrap();
            assert_eq!((piece.arena, piece.offset), (Some(0), i as u64 * size));
        }
        assert!(a.is_none() && b.is_some());
        assert_eq!(pool.arenas.len(), 1);
        for _ in 0..3 { pool.taken(Some(0), 3); }
        DONE.store(3, Ordering::Relaxed);
        assert!(pool.cut(16).is_err(), "one piece still waiting for submission");
        pool.taken(Some(0), 5);
        DONE.store(4, Ordering::Relaxed);
        assert!(pool.cut(16).is_err(), "last copy incomplete");
        DONE.store(5, Ordering::Relaxed);
        assert_eq!(pool.cut(16).ok().unwrap().offset, 0);
    }

    #[test]
    #[ignore = "requires a D3D12 adapter"]
    fn extensions_share_one_pending_piece_but_never_cross_a_fence() {
        static DONE: AtomicU64 = AtomicU64::new(0);
        let mut pool = Staging::new("pending upload test", |_, _| {}, 0, || DONE.load(Ordering::Relaxed));
        let mut made = pool.cut(3).err().unwrap().make();
        let first = pool.cut_from(3, &mut made).ok().unwrap();
        let i = first.arena.unwrap();
        assert!(pool.extend_pending(i, ARENA_PIECE_MOST + 1).is_none());
        let (offset, data) = pool.extend_pending(i, 17).unwrap();
        assert_eq!(offset, 16);
        assert_eq!(data, first.data.wrapping_add(16));
        assert_eq!(pool.arenas[i].used, 48);
        assert_eq!(pool.arenas[i].waiting, 1);
        for _ in 0..3 {
            pool.extend_pending(i, ARENA_PIECE_MOST).unwrap();
        }
        assert!(pool.extend_pending(i, ARENA_PIECE_MOST).is_none());
        pool.taken(Some(i), 4);
        assert!(pool.extend_pending(i, 1).is_none());
        assert!(pool.cut(ARENA_PIECE_MOST).is_err());
        DONE.store(4, Ordering::Relaxed);
        let earlier = pool.cut(ARENA_PIECE_MOST).ok().unwrap();
        assert_eq!(earlier.offset, 0);
        pool.extend_pending(i, ARENA_PIECE_MOST).unwrap();
        let second = pool.cut(ARENA_PIECE_MOST).ok().unwrap();
        assert_eq!((second.arena, second.offset), (Some(i), 2 * ARENA_PIECE_MOST));
        assert_eq!(pool.extend_pending(i, ARENA_PIECE_MOST).unwrap().0, 3 * ARENA_PIECE_MOST);
        assert_eq!(pool.arenas[i].waiting, 2);
        pool.taken(second.arena, 8);
        DONE.store(7, Ordering::Relaxed);
        assert!(pool.cut(16).is_err());
        pool.taken(earlier.arena, 6);
        assert!(pool.cut(16).is_err(), "the later fence must survive out-of-order retirement");
        DONE.store(8, Ordering::Relaxed);
        assert_eq!(pool.cut(16).ok().unwrap().offset, 0);
    }
}
