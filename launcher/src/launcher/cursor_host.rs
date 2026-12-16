//! Loads the pointer hook into the game window the launcher just started.
//! The launcher stays up until that process ends, which keeps the hook loaded.

use std::fs::OpenOptions;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, FreeLibrary, HWND, LPARAM};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClientRect, GetParent, GetPropW, GetWindowThreadProcessId, SetWindowsHookExW,
    UnhookWindowsHookEx, HHOOK, HOOKPROC, WH_GETMESSAGE,
};

const STILL_ACTIVE: u32 = 259;

pub(super) struct Guard {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Hook>>,
}

struct Hook {
    hook: HHOOK,
    module: *mut core::ffi::c_void,
}

unsafe impl Send for Hook {}

impl Drop for Guard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take()
            && let Ok(hook) = thread.join()
        {
            hook.remove();
        }
    }
}

impl Hook {
    fn remove(self) {
        unsafe {
            if !self.hook.is_null() {
                UnhookWindowsHookEx(self.hook);
            }
            if !self.module.is_null() {
                FreeLibrary(self.module);
            }
        }
    }
}

/// Starts watching `pid` for the game window. Drop the guard after the process
/// exits so the hook is removed only once the game is gone.
pub(super) fn watch(pid: u32, log: &Path) -> Guard {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop);
    let log = log.to_path_buf();
    let thread = std::thread::spawn(move || run(pid, &log, &stop_thread));
    Guard { stop, thread: Some(thread) }
}

fn run(pid: u32, log: &Path, stop: &AtomicBool) -> Hook {
    let mut hooked = Hook { hook: std::ptr::null_mut(), module: std::ptr::null_mut() };
    let mut said_wait = false;
    while !stop.load(Ordering::Relaxed) && alive(pid) {
        if hooked.hook.is_null() {
            match install(pid) {
                Ok(hook) => {
                    note(log, "Pointer hook is in the game window.");
                    hooked = hook;
                }
                Err(missed) => {
                    if !said_wait && missed {
                        note(log, "Pointer hook is waiting for the game window.");
                        said_wait = true;
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    if hooked.hook.is_null() {
        note(log, "Pointer hook did not find the game window.");
    }
    hooked
}

fn install(pid: u32) -> Result<Hook, bool> {
    let Some(hwnd) = find_window(pid) else { return Err(true) };
    let mut dll = std::env::current_exe().map_err(|_| false)?;
    dll.set_file_name("k9cursor.dll");
    if !dll.is_file() {
        return Err(false);
    }
    let mut wide: Vec<u16> = dll.as_os_str().encode_wide().collect();
    wide.push(0);
    let module = unsafe { LoadLibraryW(wide.as_ptr()) };
    if module.is_null() {
        return Err(false);
    }
    let proc = unsafe { GetProcAddress(module, c"K9CursorHook".as_ptr().cast()) };
    if proc.is_none() {
        unsafe { FreeLibrary(module) };
        return Err(false);
    }
    let proc: HOOKPROC = unsafe { std::mem::transmute(proc) };
    let mut owner = 0u32;
    let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut owner) };
    let hook = unsafe { SetWindowsHookExW(WH_GETMESSAGE, proc, module, thread) };
    if hook.is_null() {
        unsafe { FreeLibrary(module) };
        return Err(false);
    }
    Ok(Hook { hook, module })
}

fn note(log: &Path, line: &str) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log) {
        let _ = writeln!(file, "{line}");
    }
}

fn alive(pid: u32) -> bool {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(handle, &mut code);
        CloseHandle(handle);
        ok != 0 && code == STILL_ACTIVE
    }
}

fn find_window(pid: u32) -> Option<HWND> {
    FOUND_PID.store(pid, Ordering::Relaxed);
    FOUND_HWND.store(0, Ordering::Relaxed);
    FOUND_AREA.store(0, Ordering::Relaxed);
    unsafe { EnumWindows(Some(enum_window), 0) };
    let hwnd = FOUND_HWND.load(Ordering::Relaxed) as HWND;
    (!hwnd.is_null()).then_some(hwnd)
}

static FOUND_PID: AtomicU32 = AtomicU32::new(0);
static FOUND_HWND: AtomicUsize = AtomicUsize::new(0);
static FOUND_AREA: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn enum_window(hwnd: HWND, _: LPARAM) -> i32 {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid != FOUND_PID.load(Ordering::Relaxed) || !GetParent(hwnd).is_null() {
            return 1;
        }
        if GetPropW(hwnd, windows_sys::w!("leila.wndproc")).is_null() {
            return 1;
        }
        let mut rect = windows_sys::Win32::Foundation::RECT::default();
        if GetClientRect(hwnd, &mut rect) == 0 || rect.right < 320 || rect.bottom < 200 {
            return 1;
        }
        let area = (rect.right as usize).saturating_mul(rect.bottom as usize);
        if area > FOUND_AREA.load(Ordering::Relaxed) {
            FOUND_AREA.store(area, Ordering::Relaxed);
            FOUND_HWND.store(hwnd as usize, Ordering::Relaxed);
        }
        1
    }
}
