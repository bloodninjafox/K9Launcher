//! Adapted from Vodka Continued dea345e0. Under physical RAM pressure,
//! ask Windows to trim empty resident blocks from committed game heaps.
//! VirtualUnlock keeps their contents and commit, even on a concurrent write.
//! Sample through the kernel because pages can leave the heap during a walk.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::thread::Thread;
use std::time::Duration;

const KERNEL_PAGE: usize = 4096;
const BLOCK: usize = 64 << 10;
const BLOCK_PAGES: usize = BLOCK / KERNEL_PAGE;
/// Asked about and given back at a time.
const STEP: usize = 1 << 20;
/// Free RAM under which the walks start, and at which they end.
const WANT: u64 = 6 << 30;
const ENOUGH: u64 = 8 << 30;
/// Between two walks while RAM stays short. Doubles up to [`REST_MOST`] while they find little.
const REST: Duration = Duration::from_secs(60);
const REST_MOST: Duration = Duration::from_secs(600);
const LITTLE: u64 = 32 << 20;
const BACK_MOST: u8 = 2;

static WANTED: AtomicBool = AtomicBool::new(false);

fn wanted(previous: bool, headroom: Option<u64>) -> bool {
    headroom.map_or(previous, |physical| physical < if previous { ENOUGH } else { WANT })
}

/// Once a second, with available physical memory. Only wakes the thread.
pub(crate) fn second(headroom: Option<u64>) {
    static THREAD: OnceLock<Option<Thread>> = OnceLock::new();
    let before = WANTED.load(Relaxed);
    let now = wanted(before, headroom);
    WANTED.store(now, Relaxed);
    if !now || before {
        return;
    }
    let thread = THREAD.get_or_init(|| {
        if crate::host::on_wine() || std::env::var_os("LARP_TRIM_EMPTY_PAGES").is_some_and(|v| v == "0") {
            return None;
        }
        let made = std::thread::Builder::new().name("larp-empty-pages".into()).spawn(run);
        made.ok().map(|handle| handle.thread().clone())
    });
    if let Some(thread) = thread {
        thread.unpark();
    }
}

fn run() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_IDLE};
    // SAFETY: a plain call on our own thread.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_IDLE) };
    let mut walk = Walk::default();
    let mut rest = REST;
    loop {
        if !WANTED.load(Relaxed) {
            std::thread::park();
            continue;
        }
        // The title is still filling its heaps.
        if crate::frame::world_progress().is_none() {
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        let mut bytes = 0;
        for (base, len) in crate::regions::committed_heaps() {
            bytes += walk.heap(base, len, || {
                std::thread::sleep(Duration::from_millis(1));
                WANTED.load(Relaxed) && crate::frame::world_progress().is_some()
            });
        }
        if bytes != 0 {
            tracing::info!(eligible_mib = bytes >> 20, "requested working set trim of empty game pages");
        }
        rest = if bytes < LITTLE { (rest * 2).min(REST_MOST) } else { REST };
        // The next time RAM gets short ends the rest early.
        std::thread::park_timeout(rest);
    }
}

struct Walk {
    /// Blocks taken out, by address: how often each was found in RAM again.
    out: HashMap<usize, u8>,
    asked: Vec<[usize; 2]>,
    bytes: Vec<u128>,
}

impl Default for Walk {
    fn default() -> Self {
        Self { out: HashMap::new(), asked: Vec::with_capacity(STEP / KERNEL_PAGE), bytes: vec![0; BLOCK / size_of::<u128>()] }
    }
}

impl Walk {
    /// Takes the empty blocks of `[base, base + len)` out of RAM, and returns
    /// their bytes that were there. `go_on` is asked before each step.
    fn heap(&mut self, base: usize, len: usize, go_on: impl Fn() -> bool) -> u64 {
        let end = base.saturating_add(len) & !(BLOCK - 1);
        let mut at = base.next_multiple_of(BLOCK);
        let mut given = 0;
        while at < end && go_on() {
            let to = at.saturating_add(STEP).min(end);
            given += self.step(at, to);
            at = to;
        }
        given
    }

    fn step(&mut self, from: usize, to: usize) -> u64 {
        if !in_ram(from, to, &mut self.asked) {
            return 0;
        }
        let (mut given, mut start) = (0, None);
        for at in (from..to).step_by(BLOCK) {
            let first = (at - from) / KERNEL_PAGE;
            let present = self.empty(at, first);
            if present == 0 {
                if let Some(start) = start.take() {
                    take_out(start, at);
                }
                continue;
            }
            given += (present * KERNEL_PAGE) as u64;
            start.get_or_insert(at);
        }
        if let Some(start) = start {
            take_out(start, to);
        }
        given
    }

    /// The pages in RAM of the block at `at`, whose answers start at `first`,
    /// if they hold only zeros and the block may go. Else 0.
    fn empty(&mut self, at: usize, first: usize) -> usize {
        const VALID: usize = 1;
        const LOCKED_OR_LARGE: usize = 3 << 22;
        let pages: [usize; BLOCK_PAGES] = std::array::from_fn(|i| self.asked[first + i][1]);
        let present = pages.iter().filter(|&&p| p & VALID != 0).count();
        if present == 0 || pages.iter().any(|&p| p & VALID != 0 && p & LOCKED_OR_LARGE != 0) {
            return 0;
        }
        if self.out.get(&at).is_some_and(|&back| back >= BACK_MOST) {
            return 0;
        }
        let mut i = 0;
        while i < BLOCK_PAGES {
            let run = pages[i..].iter().take_while(|&&p| p & VALID != 0).count();
            // One page first: most blocks in use are told by it.
            let n = if i == 0 { run.min(1) } else { run };
            if n != 0 && !zeros(at + i * KERNEL_PAGE, n * KERNEL_PAGE, &mut self.bytes) {
                return 0;
            }
            i += n.max(1);
        }
        self.out.entry(at).and_modify(|back| *back += 1).or_insert(0);
        present
    }
}

/// Asks which pages of `[from, to)` are in RAM. Does not bring any in.
fn in_ram(from: usize, to: usize, asked: &mut Vec<[usize; 2]>) -> bool {
    use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    asked.clear();
    asked.extend((from..to).step_by(KERNEL_PAGE).map(|at| [at, 0]));
    // SAFETY: our own process; two words an entry, as the call fills them in.
    unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), asked.as_mut_ptr().cast(), size_of_val(&asked[..]) as u32) != 0 }
}

/// Whether `[at, at + len)` could be read and holds only zeros.
fn zeros(at: usize, len: usize, bytes: &mut [u128]) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let bytes = &mut bytes[..len / size_of::<u128>()];
    let mut got = 0;
    // SAFETY: the kernel checks the source, and `bytes` holds `len` bytes.
    let read = unsafe { ReadProcessMemory(GetCurrentProcess(), at as *const _, bytes.as_mut_ptr().cast(), len, &mut got) };
    read != 0 && got == len && bytes.iter().all(|&b| b == 0)
}

fn take_out(from: usize, to: usize) {
    use windows_sys::Win32::System::Memory::VirtualUnlock;
    // SAFETY: changes no bytes and no protection. On memory that is not
    // locked the call fails with ERROR_NOT_LOCKED and has taken the pages out
    // of the working set; on memory that is gone it fails.
    unsafe { VirtualUnlock(from as *const _, to - from) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    };

    /// Not in `windows-sys`. The title's heaps are reserved with it.
    const MEM_WRITE_WATCH: u32 = 0x20_0000;

    struct Heap(usize, usize);

    impl Heap {
        fn new(blocks: usize) -> Self {
            let len = blocks * BLOCK;
            // SAFETY: a fresh allocation of the system's choice.
            let at = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) };
            assert!(!at.is_null());
            // SAFETY: committed above; writing brings each page into RAM.
            unsafe { std::ptr::write_bytes(at.cast::<u8>(), 0, len) };
            Self(at as usize, len)
        }

        fn write(&self, at: usize, byte: u8) {
            // SAFETY: inside the allocation, committed.
            unsafe { ((self.0 + at) as *mut u8).write_volatile(byte) };
        }

        fn read(&self, at: usize) -> u8 {
            // SAFETY: inside the allocation, committed.
            unsafe { ((self.0 + at) as *const u8).read_volatile() }
        }

        fn present(&self, block: usize) -> usize {
            let mut asked = Vec::new();
            let at = self.0 + block * BLOCK;
            assert!(in_ram(at, at + BLOCK, &mut asked));
            asked.iter().filter(|a| a[1] & 1 != 0).count()
        }
    }

    impl Drop for Heap {
        fn drop(&mut self) {
            // SAFETY: the allocation of `new`.
            unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
        }
    }

    #[test]
    fn only_empty_blocks_leave_ram_and_every_byte_stays() {
        let heap = Heap::new(40);
        // First page, a later page and the last byte of three blocks.
        for at in [3 * BLOCK, 17 * BLOCK + 5 * KERNEL_PAGE, 40 * BLOCK - 1] {
            heap.write(at, 0x5a);
        }
        // SAFETY: a block of the heap given back, as the title's allocator does.
        unsafe { VirtualFree((heap.0 + 8 * BLOCK) as *mut _, BLOCK, MEM_DECOMMIT) };
        let given = Walk::default().heap(heap.0, heap.1, || true);
        assert_eq!(given, 36 * BLOCK as u64);
        for block in 0..40 {
            let kept = [3, 17, 39].contains(&block);
            assert_eq!(heap.present(block), if kept { BLOCK_PAGES } else { 0 }, "block {block}");
        }
        for at in [3 * BLOCK, 17 * BLOCK + 5 * KERNEL_PAGE, 40 * BLOCK - 1] {
            assert_eq!(heap.read(at), 0x5a);
        }
        assert_eq!((heap.read(0), heap.read(20 * BLOCK + 9)), (0, 0));
        heap.write(5 * BLOCK, 7);
        assert_eq!(heap.read(5 * BLOCK), 7);
    }

    #[test]
    fn a_block_that_keeps_coming_back_is_left_alone() {
        let heap = Heap::new(2);
        let mut walk = Walk::default();
        for _ in 0..=BACK_MOST {
            heap.write(BLOCK, 0);
            assert!(walk.heap(heap.0, heap.1, || true) > 0);
        }
        heap.write(BLOCK, 0);
        assert_eq!(walk.heap(heap.0, heap.1, || true), 0);
        assert_eq!(heap.present(1), 1);
        // Pages that are out are not brought in by a look.
        assert_eq!(heap.present(0), 0);
        heap.write(0, 0);
        assert_eq!(walk.heap(heap.0, heap.1, || false), 0, "told to stop");
    }

    #[test]
    fn walks_start_under_six_gigabytes_and_end_at_eight() {
        let ram = |n: u64| Some(n);
        assert!(!wanted(false, ram(WANT)));
        assert!(wanted(false, ram(WANT - 1)));
        assert!(wanted(true, ram(ENOUGH - 1)));
        assert!(!wanted(true, ram(ENOUGH)));
        assert!(wanted(true, None) && !wanted(false, None));
    }
}
