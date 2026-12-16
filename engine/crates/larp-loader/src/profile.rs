//! Where the busy threads spend their processor time: a sampling profile,
//! said in the log every so often (`LARP_PROFILE`).
//!
//! When requested (`LARP_PROFILE=<seconds>`; unset or 0: never), from
//! [`FIRST_S`] seconds after the start, a profile of [`BURST_MS`]. The
//! threads that used [`BUSY_MS`] of processor time or more over a first
//! [`CHOOSE_MS`] are sampled every [`TICK_MS`]. A sample reads only the
//! thread's instruction pointer: the thread is suspended for
//! `GetThreadContext` of its control registers alone, with no stack walk and
//! nothing that takes a lock in between. A thread that has not run since its
//! last sample (`QueryThreadCycleTime`) is not sampled, and each sample
//! counts the cycles the thread used since, so the shares are of processor
//! time.
//!
//! The log says the shares by module (this program, the title's image, the
//! card driver, the system), the busiest threads with their processor time
//! over the profile, and this program's hottest functions as `module+rva`
//! of each function's start, for `claude-symbolize-stacks.py` to name. A
//! sample is where the thread was, not who called it: the title's image
//! calling this program's code counts as this program. The title's image is
//! counted as a whole, its functions not told apart.
//!
//! A thread found waiting in a system call (its instruction pointer just past
//! a `syscall` of `ntdll.dll` or `win32u.dll`) is counted under that module
//! "in a system call", with the cycles it used since its last sample: they
//! were spent before it began to wait, somewhere a sample without a stack
//! cannot tell. A large share there says the threads run in short bursts
//! between waits. Each busy thread is said with its two largest modules,
//! a sample in a system call there named by the call (the module's `Nt`
//! export whose stub holds the instruction pointer), and a thread without a
//! name by where it started (`module+rva` of its start routine). A line
//! sums the system calls the threads were found in.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_CONTROL_AMD64, GetThreadContext, RtlLookupFunctionEntry,
};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleHandleExW,
    GetModuleHandleW,
};
use windows_sys::Win32::System::Threading::{ResumeThread, SuspendThread};

use crate::crash::locate;
use crate::stacks::{name_of, open_threads, start_of, times_of};

#[link(name = "kernel32")]
unsafe extern "system" {
    /// The processor cycles a thread has used (kernel32).
    fn QueryThreadCycleTime(thread: HANDLE, cycles: *mut u64) -> i32;
}

/// Seconds from the start to the first profile.
const FIRST_S: u64 = 45;
/// How long the busy threads are chosen over, and the processor time a
/// thread must use in it to be sampled.
const CHOOSE_MS: u64 = 200;
const BUSY_MS: f64 = 4.0;
/// The most threads sampled.
const MOST_THREADS: usize = 48;
/// How long a profile samples, and how often.
const BURST_MS: u64 = 2000;
const TICK_MS: u64 = 4;
/// The modules, threads and functions said.
const SAY_MODULES: usize = 10;
const SAY_THREADS: usize = 14;
const SAY_FUNCTIONS: usize = 30;

/// `GetThreadContext` wants a 16-byte aligned context.
#[repr(C, align(16))]
struct Aligned(CONTEXT);

/// Opt-in only: suspending busy threads to sample them disturbs frame pacing.
pub fn profile_on_schedule() {
    let gap: u64 = std::env::var("LARP_PROFILE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    if gap == 0 {
        return;
    }
    tracing::info!(
        "profile: every {gap} s from {FIRST_S} s, the busy threads are sampled for {} s (LARP_PROFILE=0: never)",
        BURST_MS as f64 / 1000.0
    );
    let _ = std::thread::Builder::new().name("larp-profile".into()).spawn(move || {
        std::thread::sleep(Duration::from_secs(FIRST_S));
        let mut n = 0u32;
        loop {
            n += 1;
            let report = profile(Duration::from_millis(BURST_MS));
            say(n, &report);
            std::thread::sleep(Duration::from_secs(gap));
        }
    });
}

/// A profile: processor cycles sampled by module, by thread and by
/// function of this program.
#[derive(Default)]
pub(crate) struct Report {
    /// Its length, the threads sampled, the samples taken.
    pub(crate) took: Duration,
    pub(crate) threads: usize,
    pub(crate) samples: usize,
    /// Cycles of every sample.
    pub(crate) total: u64,
    /// Cycles by module name, most first.
    pub(crate) modules: Vec<(String, u64)>,
    /// Cycles by function of this program (its start), most first.
    pub(crate) functions: Vec<(u64, u64)>,
    /// The threads sampled, busiest first: (id, name, kernel and user ms
    /// over the profile, cycles sampled, its cycles by module (a system
    /// call by its name), most first, where it started as `module+rva`).
    pub(crate) busiest: Vec<(u32, String, f64, f64, u64, Vec<(String, u64)>, String)>,
    /// Cycles of the samples found in a system call, by the call, most
    /// first.
    pub(crate) calls: Vec<(String, u64)>,
}

/// Takes a profile of `length` (the module's text).
pub(crate) fn profile(length: Duration) -> Report {
    let threads = open_threads();
    let chosen = busy(&threads);
    let mut report = sample(&chosen, length);
    for (_, thread) in threads {
        // SAFETY: we opened it.
        unsafe { CloseHandle(thread) };
    }
    report.busiest.truncate(SAY_THREADS);
    report
}

/// Of `threads`, those that use [`BUSY_MS`] or more over [`CHOOSE_MS`],
/// busiest first, at most [`MOST_THREADS`].
fn busy(threads: &[(u32, HANDLE)]) -> Vec<(u32, HANDLE)> {
    let before: Vec<Option<(u64, u64)>> = threads.iter().map(|&(_, t)| times_of(t)).collect();
    std::thread::sleep(Duration::from_millis(CHOOSE_MS));
    let mut used: Vec<(f64, (u32, HANDLE))> = threads
        .iter()
        .zip(&before)
        .filter_map(|(&(id, t), was)| {
            let (k0, u0) = (*was)?;
            let (k1, u1) = times_of(t)?;
            let ms = (k1.saturating_sub(k0) + u1.saturating_sub(u0)) as f64 / 1e4;
            (ms >= BUSY_MS).then_some((ms, (id, t)))
        })
        .collect();
    used.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
    used.into_iter().take(MOST_THREADS).map(|(_, thread)| thread).collect()
}

/// The cycles `thread` has used, if it says.
fn cycles(thread: HANDLE) -> Option<u64> {
    let mut n = 0u64;
    // SAFETY: writes one count of ours.
    (unsafe { QueryThreadCycleTime(thread, &mut n) } != 0).then_some(n)
}

/// The instruction pointer of `thread`, suspended only while its control
/// registers are read.
fn pointer_of(thread: HANDLE, context: &mut Aligned) -> Option<u64> {
    context.0.ContextFlags = CONTEXT_CONTROL_AMD64;
    // SAFETY: suspends, reads and resumes a thread that is not this one;
    // nothing in between allocates or takes a lock.
    unsafe {
        if SuspendThread(thread) == u32::MAX {
            return None;
        }
        let read = GetThreadContext(thread, &mut context.0) != 0;
        ResumeThread(thread);
        read.then_some(context.0.Rip)
    }
}

/// Samples `chosen` for `length` (the module's text), then puts each
/// sample to its module and, in this program, its function.
fn sample(chosen: &[(u32, HANDLE)], length: Duration) -> Report {
    let ticks = (length.as_millis() as u64 / TICK_MS).max(1) as usize;
    // (thread index, instruction pointer, cycles), room made beforehand.
    let mut samples: Vec<(usize, u64, u64)> = Vec::with_capacity(ticks * chosen.len());
    let mut last: Vec<Option<u64>> = chosen.iter().map(|&(_, t)| cycles(t)).collect();
    let times: Vec<Option<(u64, u64)>> = chosen.iter().map(|&(_, t)| times_of(t)).collect();
    // SAFETY: zeroed is a valid CONTEXT.
    let mut context = Aligned(unsafe { std::mem::zeroed() });
    let start = Instant::now();
    let tick = Duration::from_millis(TICK_MS);
    let mut next = start + tick;
    while start.elapsed() < length {
        for (i, &(_, thread)) in chosen.iter().enumerate() {
            let Some(now) = cycles(thread) else { continue };
            let ran = now.saturating_sub(last[i].unwrap_or(now));
            last[i] = Some(now);
            if ran == 0 || samples.len() == samples.capacity() {
                continue;
            }
            if let Some(rip) = pointer_of(thread, &mut context) {
                samples.push((i, rip, ran));
            }
        }
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
        next += tick;
    }
    let took = start.elapsed();
    let mut report = Report { took, threads: chosen.len(), samples: samples.len(), ..Report::default() };
    // SAFETY: this program's own module.
    let program = unsafe { GetModuleHandleW(std::ptr::null()) } as u64;
    // Module by page, and the program's functions, each looked up once.
    let mut module_of_page: HashMap<u64, String> = HashMap::new();
    let mut by_module: HashMap<String, u64> = HashMap::new();
    let mut by_function: HashMap<u64, u64> = HashMap::new();
    let mut by_thread = vec![0u64; chosen.len()];
    let mut thread_modules: Vec<HashMap<String, u64>> = vec![HashMap::new(); chosen.len()];
    let mut by_call: HashMap<String, u64> = HashMap::new();
    let mut exports: HashMap<usize, Vec<(u32, String)>> = HashMap::new();
    let program_name = module_name(program);
    for &(i, rip, ran) in &samples {
        report.total += ran;
        by_thread[i] += ran;
        let mut module = module_of_page.entry(rip >> 12).or_insert_with(|| module_name(rip)).clone();
        if in_system_call(&module, rip) {
            let call = system_call(rip, &mut exports).unwrap_or_else(|| format!("{module} in a system call"));
            *by_call.entry(call.clone()).or_default() += ran;
            *thread_modules[i].entry(call).or_default() += ran;
            module.push_str(" in a system call");
        } else {
            *thread_modules[i].entry(module.clone()).or_default() += ran;
        }
        if module == program_name {
            let mut base = 0u64;
            // SAFETY: looks up the unwind entry over an address of this
            // program, whose thread runs again.
            let entry = unsafe { RtlLookupFunctionEntry(rip, &mut base, std::ptr::null_mut()) };
            // SAFETY: an entry the lookup returned.
            let function = if entry.is_null() { rip } else { base + u64::from(unsafe { (*entry).BeginAddress }) };
            *by_function.entry(function).or_default() += ran;
        }
        *by_module.entry(module).or_default() += ran;
    }
    report.modules = by_module.into_iter().collect();
    report.modules.sort_unstable_by_key(|m| std::cmp::Reverse(m.1));
    report.calls = by_call.into_iter().collect();
    report.calls.sort_unstable_by_key(|c| std::cmp::Reverse(c.1));
    report.functions = by_function.into_iter().collect();
    report.functions.sort_unstable_by_key(|f| std::cmp::Reverse(f.1));
    let mut busiest: Vec<(u32, String, f64, f64, u64, Vec<(String, u64)>, String)> = chosen
        .iter()
        .zip(thread_modules)
        .enumerate()
        .map(|(i, (&(id, thread), modules))| {
            let (k, u) = match (times[i], times_of(thread)) {
                (Some((k0, u0)), Some((k1, u1))) => {
                    (k1.saturating_sub(k0) as f64 / 1e4, u1.saturating_sub(u0) as f64 / 1e4)
                }
                _ => (0.0, 0.0),
            };
            let mut modules: Vec<(String, u64)> = modules.into_iter().collect();
            modules.sort_unstable_by_key(|m| std::cmp::Reverse(m.1));
            (id, name_of(thread), k, u, by_thread[i], modules, locate(start_of(thread)))
        })
        .collect();
    busiest.sort_unstable_by(|a, b| (b.2 + b.3).total_cmp(&(a.2 + a.3)));
    report.busiest = busiest;
    report
}

/// The name of the module holding `address` ("darner.exe"), or "other".
/// Whether a thread of `module` stopped at `rip` waits in a system call:
/// the instruction before is a `syscall` (0F 05). Only the system's own
/// modules are read, where the stubs that make the calls are.
fn in_system_call(module: &str, rip: u64) -> bool {
    if !(module.eq_ignore_ascii_case("ntdll.dll") || module.eq_ignore_ascii_case("win32u.dll")) {
        return false;
    }
    // SAFETY: the two bytes before an instruction pointer inside a loaded
    // system module, whose code stays mapped and readable.
    unsafe { std::ptr::read_unaligned((rip - 2) as *const [u8; 2]) == [0x0F, 0x05] }
}

/// The system call a thread stopped at `rip` (just past a `syscall`, in a
/// system module) waits in: the module's `Nt` export whose stub holds `rip`,
/// as `module!NtName`. `exports` keeps each module's table once read.
fn system_call(rip: u64, exports: &mut HashMap<usize, Vec<(u32, String)>>) -> Option<String> {
    let mut module = std::ptr::null_mut();
    // SAFETY: looks up the module holding `rip`; no reference is taken.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            rip as *const u16,
            &mut module,
        )
    };
    if found == 0 {
        return None;
    }
    let base = module as usize;
    let table = exports.entry(base).or_insert_with(|| nt_exports(base));
    let rva = u32::try_from(rip as usize - base).ok()?;
    let at = table.partition_point(|e| e.0 <= rva).checked_sub(1)?;
    let name = module_name(rip);
    let short = name.strip_suffix(".dll").unwrap_or(&name);
    Some(format!("{short}!{}", table[at].1))
}

/// The exports of the loaded system module at `base` whose names begin
/// with `Nt` (its system call stubs), as (rva, name) by rva.
fn nt_exports(base: usize) -> Vec<(u32, String)> {
    // SAFETY: `base` is a loaded module's image: its headers and export
    // directory are mapped and readable for as long as it stays loaded,
    // and system modules stay. Offsets are the PE format's (PE32+).
    unsafe {
        let read32 = |at: usize| std::ptr::read_unaligned((base + at) as *const u32);
        let read16 = |at: usize| std::ptr::read_unaligned((base + at) as *const u16);
        let nt = read32(0x3c) as usize;
        if read32(nt) != 0x4550 || read16(nt + 24) != 0x20b {
            return Vec::new();
        }
        let directory = read32(nt + 24 + 112) as usize;
        if directory == 0 {
            return Vec::new();
        }
        let names = read32(directory + 24) as usize;
        let functions = read32(directory + 28) as usize;
        let name_rvas = read32(directory + 32) as usize;
        let ordinals = read32(directory + 36) as usize;
        let mut table: Vec<(u32, String)> = (0..names)
            .filter_map(|n| {
                let name = std::ffi::CStr::from_ptr((base + read32(name_rvas + 4 * n) as usize) as *const i8);
                let name = name.to_str().ok()?;
                if !name.starts_with("Nt") {
                    return None;
                }
                let ordinal = read16(ordinals + 2 * n) as usize;
                Some((read32(functions + 4 * ordinal), name.to_owned()))
            })
            .collect();
        table.sort_unstable();
        table
    }
}

fn module_name(address: u64) -> String {
    let at = locate(address as usize);
    match at.split_once('+') {
        Some((module, _)) if !module.starts_with("0x") => module.to_owned(),
        _ => "other".to_owned(),
    }
}

/// A share of `total` as a percentage.
fn share(n: u64, total: u64) -> f64 {
    if total == 0 { 0.0 } else { n as f64 * 100.0 / total as f64 }
}

/// Says profile `n` in the log.
fn say(n: u32, report: &Report) {
    let total = report.total;
    let modules: Vec<String> = report
        .modules
        .iter()
        .take(SAY_MODULES)
        .map(|(module, c)| format!("{module} {:.1}%", share(*c, total)))
        .collect();
    tracing::info!(
        "profile {n}: {:.1} s, {} samples of {} busy threads; processor time by module: {}",
        report.took.as_secs_f64(),
        report.samples,
        report.threads,
        modules.join(", ")
    );
    let threads: Vec<String> = report
        .busiest
        .iter()
        .map(|(id, name, k, u, c, modules, start)| {
            let name =
                if name.is_empty() { format!("thread {id} (from {start})") } else { format!("\"{name}\" {id}") };
            let modules: Vec<String> =
                modules.iter().take(2).map(|(m, mc)| format!("{m} {:.0}%", share(*mc, *c))).collect();
            format!("{name} {k:.0}+{u:.0} ms ({:.1}%: {})", share(*c, total), modules.join(", "))
        })
        .collect();
    tracing::info!(
        "profile {n}: busiest threads (processor time over the profile, kernel + user; share of the samples: its \
         two largest modules): {}",
        threads.join("; ")
    );
    if !report.calls.is_empty() {
        let calls: Vec<String> = report
            .calls
            .iter()
            .take(SAY_MODULES)
            .map(|(call, c)| format!("{call} {:.1}%", share(*c, total)))
            .collect();
        tracing::info!(
            "profile {n}: system calls the threads were found waiting in, with the time they ran before (share of \
             all samples): {}",
            calls.join(", ")
        );
    }
    for (part, chunk) in report.functions.chunks(SAY_FUNCTIONS / 2).take(2).enumerate() {
        let functions: Vec<String> = chunk
            .iter()
            .map(|&(function, c)| format!("{:.2}% {}", share(c, total), locate(function as usize)))
            .collect();
        tracing::info!(
            "profile {n}: this program's hottest functions ({} of 2), share of all samples: {}",
            part + 1,
            functions.join(", ")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A profile samples every busy thread of the process: the tests take
    /// theirs one at a time.
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Spins until told to stop: the function a profile must find hottest.
    /// The loop is all its own instructions (a debug build calls out for an
    /// atomic load, which would take the samples).
    #[inline(never)]
    fn spin_here(stop: &std::sync::atomic::AtomicBool) {
        let flag = stop.as_ptr();
        // SAFETY: reads the flag, which outlives the call, until it is set.
        unsafe {
            core::arch::asm!(
                "2:",
                "pause",
                "cmp byte ptr [{flag}], 0",
                "je 2b",
                flag = in(reg) flag,
                options(nostack, readonly),
            );
        }
    }

    /// The start of the function holding `address` (its unwind entry).
    fn start_of_function(address: u64) -> u64 {
        let mut base = 0u64;
        // SAFETY: an address of this program.
        let entry = unsafe { RtlLookupFunctionEntry(address, &mut base, std::ptr::null_mut()) };
        assert!(!entry.is_null());
        // SAFETY: an entry the lookup returned.
        base + u64::from(unsafe { (*entry).BeginAddress })
    }

    /// A thread spinning in one function: the profile chooses it, samples
    /// it most, and names its function as this program's hottest.
    #[test]
    fn a_profile_finds_the_function_a_thread_spins_in() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let spin = stop.clone();
        let busy = std::thread::Builder::new().name("spinner".into()).spawn(move || spin_here(&spin)).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let report = profile(Duration::from_millis(400));
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        busy.join().unwrap();
        let spinner = report.busiest.iter().find(|t| t.1 == "spinner").expect("the spinner is sampled");
        assert!(spinner.2 + spinner.3 > 200.0, "it ran {} + {} ms", spinner.2, spinner.3);
        assert!(report.samples >= 50, "{} samples", report.samples);
        let hottest = report.functions.first().expect("a function of this program");
        assert_eq!(hottest.0, start_of_function(spin_here as *const () as u64));
        assert!(share(hottest.1, report.total) > 50.0, "{:.1}%", share(hottest.1, report.total));
        let program = module_name(spin_here as *const () as u64);
        assert_eq!(report.modules.first().map(|m| m.0.as_str()), Some(program.as_str()));
        eprintln!(
            "{:?}, {} samples of {} threads; modules {:?}; busiest {:?}; hottest {:?}",
            report.took,
            report.samples,
            report.threads,
            report.modules.iter().map(|(m, c)| format!("{m} {:.1}%", share(*c, report.total))).collect::<Vec<_>>(),
            report.busiest.first(),
            report.functions.iter().take(3).map(|&(f, c)| format!("{:.1}% {}", share(c, report.total), locate(f as usize))).collect::<Vec<_>>()
        );
        say(0, &report);
    }
    /// A thread that runs in short bursts and sleeps between them: samples
    /// that find it waiting count under the sleep's system call, and the
    /// thread's own modules say so too.
    #[test]
    fn a_thread_found_waiting_counts_under_a_system_call() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let bursts = stop.clone();
        let busy = std::thread::Builder::new()
            .name("bursts".into())
            .spawn(move || {
                while !bursts.load(std::sync::atomic::Ordering::Relaxed) {
                    let began = Instant::now();
                    while began.elapsed() < Duration::from_millis(1) {
                        std::hint::spin_loop();
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let report = profile(Duration::from_millis(400));
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        busy.join().unwrap();
        let modules: Vec<String> =
            report.modules.iter().map(|(m, c)| format!("{m} {:.1}%", share(*c, report.total))).collect();
        let thread = report.busiest.iter().find(|t| t.1 == "bursts").expect("the bursting thread is sampled");
        let waiting = thread.5.iter().find(|m| m.0.starts_with("ntdll!Nt"));
        assert!(waiting.is_some(), "its modules {:?}; all {modules:?}", thread.5);
        assert!(report.modules.iter().any(|m| m.0 == "ntdll.dll in a system call"), "{modules:?}");
        assert!(report.calls.first().is_some_and(|c| c.0.starts_with("ntdll!Nt")), "{:?}", report.calls);
        eprintln!("modules {modules:?}; the thread's {:?}", thread.5);
        say(0, &report);
    }
}
