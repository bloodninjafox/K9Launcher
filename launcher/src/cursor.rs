//! In the game process: a click on the game picture captures the pointer,
//! and the Windows key or F11 lets it go and takes it again. The game's menus
//! and Escape leave it captured; only those keys, or leaving the window
//! (another window taking the focus), let it go.
//!
//! The engine turns cursor motion into the look stick only while
//! `LEILA_MOUSE_CAPTURE=1`. Warping is left off: putting the pointer back on
//! every sample locked this window, and a click that reached the game moved the
//! character during a cutscene. The engaging click is kept here.
//!
//! The Windows key is read by a low-level keyboard hook on a thread of its
//! own ([`start_key_hook`]), not the window's: the window thread presents,
//! and every key the system delivers would wait for it. While the game window
//! is in front, the key toggles the capture and is kept from the system, so
//! the Start menu does not open and the window keeps the focus (Windows-key
//! shortcuts are off while the game is in front; Alt+Tab still leaves it).

#[path = "cursor_policy.rs"]
mod policy;

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::System::Environment::SetEnvironmentVariableW;
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CallWindowProcW, ClipCursor, GetClientRect, GetForegroundWindow, GetMessageW,
    GetParent, GetPropW, LoadCursorW, PostMessageW, SetCursor, SetCursorPos, SetPropW,
    SetWindowLongPtrW, SetWindowsHookExW, ShowCursor, UnhookWindowsHookEx, KBDLLHOOKSTRUCT, MSG,
    WNDPROC, GWLP_WNDPROC, HC_ACTION, IDC_ARROW, WH_KEYBOARD_LL, WM_ACTIVATE,
    WM_APP, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_NCDESTROY, WM_NCMOUSEMOVE, WM_SETCURSOR, WM_SYSKEYDOWN,
};

/// Posted to the game window by the key hook: the Windows key went down.
const WM_K9_TOGGLE: u32 = WM_APP + 0x4b9;

static HELD: AtomicBool = AtomicBool::new(false);
/// The button that will grab, still down. Capture stays off until it comes up,
/// so that click is not a trigger and does not reach the character.
static PENDING: AtomicBool = AtomicBool::new(false);
/// The engine may already have the pointer when the hook attaches. Release on
/// the first window message, not inside the hook, so cursor calls are not made
/// from WH_GETMESSAGE.
static NEED_RELEASE: AtomicBool = AtomicBool::new(false);
static GAME: AtomicUsize = AtomicUsize::new(0);
static DEPTH: AtomicUsize = AtomicUsize::new(0);
/// The key hook's thread was started (once per process).
static KEY_HOOK: AtomicBool = AtomicBool::new(false);
/// The toggle key that is down, as the key hook saw it (0: none): its
/// repeats while held toggle nothing.
static KEY_DOWN: AtomicU32 = AtomicU32::new(0);

#[unsafe(no_mangle)]
pub extern "system" fn DllMain(_: *mut core::ffi::c_void, reason: u32, _: *mut core::ffi::c_void) -> i32 {
    if reason == 0 {
        unclip();
        show_cursor();
    }
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn K9CursorHook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let _ = std::panic::catch_unwind(|| on_message(lparam));
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

fn on_message(lparam: LPARAM) {
    if lparam == 0 {
        return;
    }
    let msg = unsafe { &*(lparam as *const MSG) };
    let hwnd = msg.hwnd;
    if !hwnd.is_null() && unsafe { GetParent(hwnd) }.is_null() && has_engine_proc(hwnd) {
        subclass(hwnd);
    }
}

fn has_engine_proc(hwnd: HWND) -> bool {
    unsafe { !GetPropW(hwnd, windows_sys::w!("leila.wndproc")).is_null() }
}

fn subclass(hwnd: HWND) {
    if !unsafe { GetPropW(hwnd, windows_sys::w!("k9.prev")) }.is_null() {
        GAME.store(hwnd as usize, Ordering::Relaxed);
        return;
    }
    let previous = unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, wndproc as *const () as isize) };
    if previous == 0 {
        return;
    }
    unsafe { SetPropW(hwnd, windows_sys::w!("k9.prev"), previous as *mut _) };
    GAME.store(hwnd as usize, Ordering::Relaxed);
    NEED_RELEASE.store(true, Ordering::Relaxed);
    start_key_hook();
}

/// Starts the thread whose low-level keyboard hook reads the Windows key
/// (the module's text), once. This library is pinned in the game process
/// first: the launcher's message hook can be taken away while the game
/// runs, and the keyboard hook's code must stay.
fn start_key_hook() {
    if KEY_HOOK.swap(true, Ordering::Relaxed) {
        return;
    }
    let Some(module) = this_module(GET_MODULE_HANDLE_EX_FLAG_PIN) else { return };
    let module = module as usize;
    let _ = std::thread::Builder::new().name("k9 capture key".into()).spawn(move || {
        let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_hook), module as HMODULE, 0) };
        if hook.is_null() {
            return;
        }
        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {}
        unsafe { UnhookWindowsHookEx(hook) };
    });
}

/// This library's module, with `flag` (pinning it, say) added to the
/// lookup.
fn this_module(flag: u32) -> Option<HMODULE> {
    let mut module: HMODULE = std::ptr::null_mut();
    let found = unsafe {
        GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | flag, key_hook as *const () as *const u16, &mut module)
    };
    (found != 0 && !module.is_null()).then_some(module)
}

/// The low-level keyboard hook: a toggle key (either Windows key, or F11),
/// while the game window is in front, toggles the capture (on the window's
/// thread, by a posted message) and goes no further. Keys a program types
/// count too: Parsec and other remote-control tools send every key that way,
/// and nothing here types keys of its own.
unsafe extern "system" fn key_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lparam != 0 {
        let key = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        if policy::is_toggle_key(key.vkCode) {
            let down = matches!(wparam as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            if !down {
                let _ = KEY_DOWN.compare_exchange(key.vkCode, 0, Ordering::Relaxed, Ordering::Relaxed);
            }
            let game = GAME.load(Ordering::Relaxed) as HWND;
            if !game.is_null() && unsafe { GetForegroundWindow() } == game {
                if down && KEY_DOWN.swap(key.vkCode, Ordering::Relaxed) != key.vkCode {
                    unsafe { PostMessageW(game, WM_K9_TOGGLE, 0, 0) };
                }
                return 1;
            }
        }
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

fn grabbing() -> bool {
    HELD.load(Ordering::Relaxed) || PENDING.load(Ordering::Relaxed)
}

unsafe extern "system" fn wndproc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if DEPTH.fetch_add(1, Ordering::Relaxed) > 0 {
        let result = if grabbing() && is_mouse_move(message) {
            0
        } else if grabbing() && message == WM_SETCURSOR {
            unsafe { SetCursor(std::ptr::null_mut()) };
            1
        } else {
            forward(hwnd, message, wparam, lparam)
        };
        DEPTH.fetch_sub(1, Ordering::Relaxed);
        return result;
    }
    let result = std::panic::catch_unwind(|| dispatch(hwnd, message, wparam, lparam));
    DEPTH.fetch_sub(1, Ordering::Relaxed);
    result.unwrap_or_else(|_| forward(hwnd, message, wparam, lparam))
}

fn is_mouse_move(message: u32) -> bool {
    message == WM_MOUSEMOVE || message == WM_NCMOUSEMOVE
}

fn dispatch(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if NEED_RELEASE.swap(false, Ordering::Relaxed) {
        release(hwnd);
    }
    if message == WM_NCDESTROY {
        PENDING.store(false, Ordering::Relaxed);
        release(hwnd);
        return forward(hwnd, message, wparam, lparam);
    }
    let click = message == WM_LBUTTONDOWN || message == WM_LBUTTONDBLCLK;
    let up = message == WM_LBUTTONUP;
    let inactive = message == WM_KILLFOCUS || (message == WM_ACTIVATE && (wparam & 0xffff) == 0);
    let held = HELD.load(Ordering::Relaxed);
    if message == WM_K9_TOGGLE {
        PENDING.store(false, Ordering::Relaxed);
        if policy::held_after(held, false, true) {
            grab();
        } else {
            release(hwnd);
        }
        return 0;
    } else if inactive {
        PENDING.store(false, Ordering::Relaxed);
        release(hwnd);
    } else if click && !held && policy::held_after(held, true, false) {
        // Keep the click. The game reads it as a button and, in a cutscene, was
        // moving the character with it.
        PENDING.store(true, Ordering::Relaxed);
        unsafe { SetCapture(hwnd) };
        return 0;
    } else if up && PENDING.swap(false, Ordering::Relaxed) {
        unsafe { ReleaseCapture() };
        grab();
        return 0;
    } else if is_mouse_move(message) && grabbing() {
        return 0;
    } else if message == WM_SETCURSOR && grabbing() {
        unsafe { SetCursor(std::ptr::null_mut()) };
        return 1;
    } else if message == WM_SETCURSOR {
        unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_ARROW)) };
        return 1;
    }
    forward(hwnd, message, wparam, lparam)
}

/// Captures the pointer: hidden, and its motion the look stick.
fn grab() {
    HELD.store(true, Ordering::Relaxed);
    set_capture(true);
    hide_cursor();
    // Leave the clip. Clearing it here made the engine call ClipCursor
    // on every mouse sample, and that stalled the picture.
}

fn forward(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(previous) = previous(hwnd) else { return 0 };
    unsafe { CallWindowProcW(Some(previous), hwnd, message, wparam, lparam) }
}

fn previous(hwnd: HWND) -> WNDPROC {
    let raw = unsafe { GetPropW(hwnd, windows_sys::w!("k9.prev")) };
    unsafe { std::mem::transmute(raw) }
}

fn release(hwnd: HWND) {
    HELD.store(false, Ordering::Relaxed);
    set_capture(false);
    unclip();
    show_cursor();
    let _ = center(hwnd);
    unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_ARROW)) };
}

fn set_capture(on: bool) {
    let value = if on { windows_sys::w!("1") } else { windows_sys::w!("0") };
    unsafe { SetEnvironmentVariableW(windows_sys::w!("LEILA_MOUSE_CAPTURE"), value) };
}

fn center(hwnd: HWND) -> bool {
    let Some((x, y, _, _)) = client_screen(hwnd) else { return false };
    unsafe { SetCursorPos(x, y) != 0 }
}

fn client_screen(hwnd: HWND) -> Option<(i32, i32, RECT, POINT)> {
    let mut area = RECT::default();
    let mut origin = POINT::default();
    unsafe {
        if GetClientRect(hwnd, &mut area) == 0 || ClientToScreen(hwnd, &mut origin) == 0 {
            return None;
        }
    }
    if area.right <= 1 || area.bottom <= 1 {
        return None;
    }
    let x = origin.x + area.right / 2;
    let y = origin.y + area.bottom / 2;
    Some((x, y, area, origin))
}

fn unclip() {
    unsafe { ClipCursor(std::ptr::null()) };
}

fn show_cursor() {
    for _ in 0..32 {
        if unsafe { ShowCursor(1) } >= 0 {
            break;
        }
    }
}

fn hide_cursor() {
    for _ in 0..32 {
        if unsafe { ShowCursor(0) } < 0 {
            break;
        }
    }
}
