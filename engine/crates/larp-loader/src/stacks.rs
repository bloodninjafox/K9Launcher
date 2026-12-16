//! Where every thread is: `LARP_STACKS=<seconds>[,<seconds>...]` prints
//! each thread's unwound stack as `module+rva` that many seconds after
//! [`dump_stacks_on_schedule`], to find what a title waits on.

use std::ffi::c_void;

use windows_sys::Wdk::System::Threading::{
    NtQueryInformationThread, ThreadBasicInformation, ThreadQuerySetWin32StartAddress,
};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, GetThreadDescription, GetThreadTimes, OpenThread,
    ResumeThread, SetThreadAffinityMask, SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION,
    THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
};

use crate::crash::{MAX_FRAMES, locate, unwind_into};

/// Reads `LARP_STACKS` and, if set, starts a thread that prints every
/// thread's stack at each listed time (seconds from now).
pub fn dump_stacks_on_schedule() {
    let Ok(list) = std::env::var("LARP_STACKS") else {
        return;
    };
    let mut times: Vec<f64> = list
        .split(',')
        .filter_map(|t| t.trim().parse().ok())
        .collect();
    times.sort_by(f64::total_cmp);
    let start = std::time::Instant::now();
    std::thread::spawn(move || {
        for t in times {
            let at = std::time::Duration::from_secs_f64(t.max(0.0));
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            dump_stacks();
        }
    });
}

/// `THREAD_BASIC_INFORMATION` (ntddk).
#[repr(C)]
struct BasicInfo {
    exit_status: i32,
    teb: *const usize,
    client_id: [usize; 2],
    affinity: usize,
    priority: i32,
    base_priority: i32,
}

/// How long each thread's processor time is watched before the stacks are
/// taken, how many threads the dump names as the busiest, how many of
/// those are looked at again, how often, and how far apart.
const WATCH_MS: u64 = 250;
const BUSIEST: usize = 10;
const LOOKED_AGAIN: usize = 4;
const LOOKS: usize = 3;
const LOOK_GAP_MS: u64 = 40;
/// The frames printed of a look again.
const LOOK_FRAMES: usize = 14;

/// `GetThreadContext` wants a 16-byte aligned context.
#[repr(C, align(16))]
struct Aligned(CONTEXT);

/// Prints every other thread's stack to stderr. First each thread's
/// processor time is watched for [`WATCH_MS`], and the busiest are named
/// with what they used (kernel and user time), with the console
/// instructions handled meanwhile; the busiest few are looked at again a
/// few times (a thread in one place each time is stuck there, one in
/// different places is working). Each thread is suspended only while its
/// context is read and unwound into a buffer allocated beforehand (it may
/// hold the heap lock).
pub fn dump_stacks() {
    let threads = open_threads();
    let ids: Vec<u32> = threads.iter().map(|&(id, _)| id).collect();
    let before: Vec<Option<(u64, u64)>> = threads.iter().map(|&(_, t)| times_of(t)).collect();
    dump_opened(threads, ids, before);
}

/// Every other thread of this process, opened to be suspended, read and
/// asked its times: (id, handle); the caller closes the handles.
pub(crate) fn open_threads() -> Vec<(u32, HANDLE)> {
    open_threads_for(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION)
}

/// Puts every other thread of this process whose description begins with
/// `prefix` on the processors of `mask`. Of those that were elsewhere until
/// now: the description, and the mask they had. A thread already there is
/// left out, so a caller that comes back finds only the new ones.
pub fn place_threads_named(prefix: &str, mask: usize) -> Vec<(String, usize)> {
    let mut moved = Vec::new();
    for (_, thread) in open_threads_for(THREAD_QUERY_LIMITED_INFORMATION | THREAD_SET_LIMITED_INFORMATION) {
        let name = name_of(thread);
        if name.starts_with(prefix) {
            // SAFETY: a thread of this process, opened to be placed.
            let before = unsafe { SetThreadAffinityMask(thread, mask) };
            if before != 0 && before != mask {
                moved.push((name, before));
            }
        }
        // SAFETY: opened above.
        unsafe { CloseHandle(thread) };
    }
    moved
}

/// [`open_threads`] with the rights `access`.
fn open_threads_for(access: u32) -> Vec<(u32, HANDLE)> {
    // SAFETY: plain queries and a snapshot of this process's threads.
    let (me, process, snapshot) = unsafe {
        (
            GetCurrentThreadId(),
            GetCurrentProcessId(),
            CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0),
        )
    };
    if snapshot == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let mut ids = Vec::new();
    // SAFETY: zeroed is a valid THREADENTRY32; its size is set before use.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    // SAFETY: `snapshot` is open; `entry` is sized.
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == process && entry.th32ThreadID != me {
            ids.push(entry.th32ThreadID);
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    // SAFETY: we opened it.
    unsafe { CloseHandle(snapshot) };
    ids.iter()
        .filter_map(|&id| {
            // SAFETY: opens a thread of our own process.
            let thread = unsafe {
                OpenThread(access, 0, id)
            };
            (!thread.is_null()).then_some((id, thread))
        })
        .collect()
}

/// [`dump_stacks`] after the threads are open.
fn dump_opened(threads: Vec<(u32, HANDLE)>, ids: Vec<u32>, before: Vec<Option<(u64, u64)>>) {
    let handled = crate::console_insn::emulated();
    let began = std::time::Instant::now();
    std::thread::sleep(std::time::Duration::from_millis(WATCH_MS));
    let watched = began.elapsed().as_secs_f64() * 1e3;
    let handled = crate::console_insn::emulated() - handled;
    // Kernel and user time of each thread over the watch, in milliseconds.
    let used: Vec<Option<(f64, f64)>> = threads
        .iter()
        .zip(&before)
        .map(|(&(_, t), was)| {
            let (k0, u0) = (*was)?;
            let (k1, u1) = times_of(t)?;
            Some((k1.saturating_sub(k0) as f64 / 1e4, u1.saturating_sub(u0) as f64 / 1e4))
        })
        .collect();
    let mut busiest: Vec<usize> = (0..threads.len()).filter(|&i| used[i].is_some_and(|(k, u)| k + u > 0.0)).collect();
    busiest.sort_unstable_by(|&a, &b| {
        let sum = |i: usize| used[i].map_or(0.0, |(k, u)| k + u);
        sum(b).total_cmp(&sum(a))
    });
    busiest.truncate(BUSIEST);
    eprintln!("larp: stacks of {} threads", ids.len());
    eprintln!("larp: {}", crate::console_insn::summary());
    eprintln!(
        "larp: over {watched:.0} ms before the stacks: {handled} console instructions handled; busiest threads \
         (processor time, kernel + user):"
    );
    for &i in &busiest {
        let (id, thread) = threads[i];
        let (kernel, user) = used[i].unwrap_or_default();
        eprintln!("  {kernel:6.1} + {user:6.1} ms  thread {id} \"{}\"", name_of(thread));
    }
    // A thread busy for a tenth of the watch or more, looked at again.
    let again: Vec<usize> = busiest
        .iter()
        .copied()
        .filter(|&i| used[i].is_some_and(|(k, u)| k + u >= watched / 10.0))
        .take(LOOKED_AGAIN)
        .collect();
    for look in 1..=LOOKS {
        if again.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(LOOK_GAP_MS));
        for &i in &again {
            let (id, thread) = threads[i];
            let (frames, _) = frames_of(thread);
            eprintln!("  thread {id} look {look} of {LOOKS}:");
            for (n, pc) in frames.into_iter().take(LOOK_FRAMES).enumerate() {
                eprintln!("    #{n:<2} {}", locate(pc as usize));
            }
        }
    }
    for (i, &(id, thread)) in threads.iter().enumerate() {
        let (frames, (priority, base)) = frames_of(thread);
        let busy = match used[i] {
            Some((kernel, user)) => format!(", {kernel:.1} + {user:.1} ms busy"),
            None => String::new(),
        };
        eprintln!(
            "  thread {id} \"{}\" start {} priority {priority} (base {base}){busy}",
            name_of(thread),
            locate(start_of(thread))
        );
        for (n, pc) in frames.into_iter().enumerate() {
            eprintln!("    #{n:<2} {}", locate(pc as usize));
        }
    }
    for (_, thread) in threads {
        // SAFETY: we opened it.
        unsafe { CloseHandle(thread) };
    }
}

/// The thread's kernel and user time so far, in 100-nanosecond units.
pub(crate) fn times_of(thread: HANDLE) -> Option<(u64, u64)> {
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: writes four FILETIMEs of ours.
    let ok = unsafe { GetThreadTimes(thread, &mut created, &mut exited, &mut kernel, &mut user) } != 0;
    let value = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    ok.then(|| (value(kernel), value(user)))
}

/// The thread's frames and its current and base scheduling priority (0-31).
fn frames_of(thread: HANDLE) -> (Vec<u64>, (i32, i32)) {
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    let mut info: BasicInfo = BasicInfo {
        exit_status: 0,
        teb: std::ptr::null(),
        client_id: [0; 2],
        affinity: 0,
        priority: 0,
        base_priority: 0,
    };
    // SAFETY: writes `info`, whose layout and size are the system's.
    let status = unsafe {
        NtQueryInformationThread(
            thread,
            ThreadBasicInformation,
            (&raw mut info).cast(),
            size_of::<BasicInfo>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status != 0 || info.teb.is_null() {
        return (frames, (0, 0));
    }
    // SAFETY: the TEB of a live thread of this process: its NT_TIB holds
    // the stack base at +8 and the stack limit at +0x10.
    let (high, low) = unsafe { (info.teb.add(1).read(), info.teb.add(2).read()) };
    // SAFETY: zeroed is a valid CONTEXT.
    let mut context = Aligned(unsafe { std::mem::zeroed() });
    context.0.ContextFlags = CONTEXT_FULL_AMD64;
    // SAFETY: suspends, reads and resumes a thread that is not this one;
    // nothing between suspend and resume allocates or takes a lock the
    // thread could hold besides the unwinder's own.
    unsafe {
        if SuspendThread(thread) == u32::MAX {
            return (frames, (info.priority, info.base_priority));
        }
        if GetThreadContext(thread, &mut context.0) != 0 {
            unwind_into(context.0, low, high, &mut frames);
        }
        ResumeThread(thread);
    }
    (frames, (info.priority, info.base_priority))
}

pub(crate) fn start_of(thread: HANDLE) -> usize {
    let mut start = 0usize;
    // SAFETY: writes one pointer-sized start address.
    unsafe {
        NtQueryInformationThread(
            thread,
            ThreadQuerySetWin32StartAddress,
            (&raw mut start).cast(),
            size_of::<usize>() as u32,
            std::ptr::null_mut(),
        )
    };
    start
}

pub(crate) fn name_of(thread: HANDLE) -> String {
    let mut name = std::ptr::null_mut();
    // SAFETY: the system allocates the string; we free it with LocalFree.
    unsafe {
        if GetThreadDescription(thread, &mut name) < 0 || name.is_null() {
            return String::new();
        }
        let len = (0..).take_while(|&i| *name.add(i) != 0).count();
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
        LocalFree(name.cast::<c_void>());
        text
    }
}

#[cfg(test)]
mod tests {
    /// What a dump says with one thread spinning (`cargo test -p
    /// larp-loader --lib dump -- --ignored --nocapture`).
    #[test]
    #[ignore = "prints a dump to look at"]
    fn a_dump_names_the_busy_thread_first() {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let spin = stop.clone();
        let busy = std::thread::Builder::new()
            .name("spinner".into())
            .spawn(move || {
                let mut n = 0u64;
                while !spin.load(std::sync::atomic::Ordering::Relaxed) {
                    n = std::hint::black_box(n.wrapping_add(1));
                }
                n
            })
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        super::dump_stacks();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        busy.join().unwrap();
    }
    /// Threads placed by their description: each one named so is moved
    /// once, with the mask it had; one named otherwise is left alone; a
    /// second pass finds nothing new.
    #[test]
    fn threads_are_placed_by_their_description() {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
        let (mut allowed, mut system) = (0usize, 0usize);
        // SAFETY: plain query of this process.
        assert_ne!(unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut allowed, &mut system) }, 0);
        let last = 1usize << (usize::BITS - 1 - allowed.leading_zeros());
        if last == allowed {
            eprintln!("one processor: nothing to move a thread off");
            return;
        }
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let waiters: Vec<_> = ["placement test 1", "placement test 2", "left alone"]
            .into_iter()
            .map(|name| {
                let stop = stop.clone();
                std::thread::Builder::new()
                    .name(name.into())
                    .spawn(move || {
                        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                            std::thread::sleep(std::time::Duration::from_millis(1));
                        }
                    })
                    .unwrap()
            })
            .collect();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut moved = super::place_threads_named("placement test", last);
        moved.sort();
        let again = super::place_threads_named("placement test", last);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        for waiter in waiters {
            waiter.join().unwrap();
        }
        assert_eq!(
            moved,
            vec![("placement test 1".to_owned(), allowed), ("placement test 2".to_owned(), allowed)]
        );
        assert!(again.is_empty(), "{again:?}");
    }
}
