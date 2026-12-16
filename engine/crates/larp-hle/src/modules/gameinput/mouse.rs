//! Mouse and keyboard as one gamepad, the larp-amd layout.
//!
//! Left click is the right trigger, right click the left trigger, WASD is
//! the left stick, and raw mouse motion is the right stick. The launcher's
//! capture hook owns the click that grabs the window and publishes
//! `LEILA_MOUSE_CAPTURE` in this process. Look and the mouse buttons apply
//! only after that hook has released the cursor once and then grabbed it,
//! so the grab click itself is not a trigger. The cursor is clipped to the
//! window while grabbed. The clip is put back when the grab starts and about
//! twice a second after that. Clipping on every raw sample stalled the window
//! thread, which is the thread that presents. The pointer is not warped:
//! warping every sample froze the window.
//!
//! The wheel: each notch is one press the title can read (it reads once a
//! frame), queued behind the one before ([`Wheel`]). In play it is the
//! d-pad's left (up) and right (down). While the title is paused (its pause
//! menu and map, [`title_pause_flags`]) it is the triggers instead, which
//! zoom the map: up the right (in), down the left (out). Paused, the
//! triggers fire nothing.
//!
//! shortcut: no `controls.ini` and no world-map cursor. Rebind by editing
//! `BUTTONS` here, and add the map path when that screen needs the cursor.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::System::Environment::GetEnvironmentVariableW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows_sys::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RID_INPUT, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{ClipCursor, GetClientRect};

use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, RIGHT, RIGHT_SHOULDER, RIGHT_STICK, UP, VIEW,
    X, Y, KeyState, PadState,
};

const MB_LEFT: i32 = 0x01;
const MB_RIGHT: i32 = 0x02;
const MB_MIDDLE: i32 = 0x04;
const MB_X1: i32 = 0x05;
const MB_X2: i32 = 0x06;

/// The mouse buttons, in the order their presses are kept.
const LATCHED: [i32; 5] = [MB_LEFT, MB_RIGHT, MB_MIDDLE, MB_X1, MB_X2];
/// Raw input's button-down flags, in [`LATCHED`]'s order.
const RAW_DOWN: [u16; 5] = [0x0001, 0x0004, 0x0010, 0x0040, 0x0100];
/// A press shows at least this long from its start.
const PRESS_MIN_MS: u64 = 60;
/// A press the title is handed no reading of shows at most this long, and
/// the release between two presses waits at most half of it (a menu hold
/// empties the readings): a click is not kept for later.
const PRESS_MOST_MS: u64 = 500;
/// Presses waiting behind the one shown, at most.
const QUEUE_MOST: u32 = 4;
/// Each button's presses as the readings show them; only the poll thread
/// keeps them ([`step`]). The title takes the current reading once a frame
/// and walks no history, while the poll thread reads the buttons every
/// 8 ms: a click that went down and up between two of the title's reads
/// was in no reading it took, and one between two polls (a remote-play
/// client can deliver the release right behind the press) in none at all.
/// A press, whether the poll found the button held or raw input saw a
/// click the poll missed, shows until the title has been handed a reading
/// with it and then for a game frame and a quarter ([`hold_ms`]). A press
/// that comes while another still shows waits behind it, with the button
/// shown up between the two until the title has read that, so two quick
/// clicks stay two.
static SHOWN: Mutex<[Button; 5]> = Mutex::new([Button::IDLE; 5]);
/// Button downs raw input saw while the pointer was held (the window's
/// thread counts, the poll compares them with the presses it found).
static RAW_DOWNS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// When the title was first handed a reading with the button down since
/// the press shown began ([`clip_millis`] + 1; 0: not yet).
static SEEN_DOWN: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// The same with the button up, since the release between two presses began.
static SEEN_UP: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// The title's frame interval, a running mean in microseconds (0: none
/// yet), and when it last presented ([`title_presented`]).
static FRAME_US: AtomicU64 = AtomicU64::new(0);
static LAST_PRESENT_US: AtomicU64 = AtomicU64::new(0);
/// Counts for the line every 30 s ([`report`]).
static CLICKS: AtomicU64 = AtomicU64::new(0);
static RECOVERED: AtomicU64 = AtomicU64::new(0);
static EXTENDED: AtomicU64 = AtomicU64::new(0);
static WAITED: AtomicU64 = AtomicU64::new(0);
static UNREAD: AtomicU64 = AtomicU64::new(0);
static FREE: AtomicU64 = AtomicU64::new(0);
static CAPTURES: AtomicU64 = AtomicU64::new(0);
static WAS_GRABBED: AtomicBool = AtomicBool::new(false);
static LAST_REPORT_MS: AtomicU64 = AtomicU64::new(0);
const REPORT_MS: u64 = 30_000;

/// Keys in the order a prompt should name them. The mouse is the right stick,
/// so those four directions are absent and keep the stick picture.
const BUTTONS: &[(u8, u32)] = &[
    (0x1B, MENU),
    (b'P', MENU),
    (b'V', VIEW),
    (b'M', MENU),
    (0x10, A),
    (0x0D, A),
    (0x20, X),
    (b'R', B),
    (0x08, B),
    (b'F', Y),
    (b'E', RIGHT),
    (0x27, RIGHT),
    (0x09, LEFT_SHOULDER),
    (b'Q', RIGHT_SHOULDER),
    (b'C', LEFT_STICK),
    (0x11, RIGHT_STICK),
    (0x26, UP),
    (0x28, DOWN),
    (0x25, LEFT),
    (b'1', UP),
    (b'2', DOWN),
    (b'3', LEFT),
    (b'4', RIGHT),
];

const LEFT_TRIGGER_KEY: u8 = b'Z';
const RIGHT_TRIGGER_KEY: u8 = b'X';

static RAW_DX: AtomicI32 = AtomicI32::new(0);
static RAW_DY: AtomicI32 = AtomicI32::new(0);
/// Wheel counts from the window's thread, not yet taken by the poll.
static WHEEL: AtomicI32 = AtomicI32::new(0);
/// The wheel's notches as presses; only the poll thread steps it.
static WHEEL_PRESSES: Mutex<Wheel> = Mutex::new(Wheel::IDLE);
/// Wheel notches since the last report: given as the triggers (the title
/// paused), and as the d-pad.
static NOTCHES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The title's paused-state bytes, by address, with their names.
static PAUSE_FLAGS: OnceLock<Vec<(usize, &'static str)>> = OnceLock::new();

/// One notch of the wheel, as `WM_MOUSEWHEEL` counts.
const NOTCH: i32 = 120;
/// Notches waiting behind the press shown, at most.
const NOTCHES_MOST: i32 = 8;
/// A notch's press shows at least this long.
const NOTCH_MIN_MS: u64 = 70;

/// The wheel's notches as presses the title can read. The title takes one
/// reading a frame, so a press of one 8 ms poll was in no reading it took
/// most of the time. Each notch is a press of a game frame and a quarter
/// ([`hold_ms`], at least [`NOTCH_MIN_MS`]), then a release as long before
/// the next, so two notches stay two presses. With no release (`gap` 0)
/// notches the same way run on as one hold, as zooming wants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Wheel {
    /// Counts short of a whole notch (a fine wheel's), up positive.
    rest: i32,
    /// Whole notches waiting, up positive.
    waiting: i32,
    /// The press showing: up, and until when (ms).
    press: Option<(bool, u64)>,
    /// No press starts before this (ms).
    free_at: u64,
}

impl Wheel {
    const IDLE: Wheel = Wheel { rest: 0, waiting: 0, press: None, free_at: 0 };

    /// `delta` counts turned, up positive. A turn the other way drops what
    /// is waiting of the turn before.
    fn turn(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        let before = if self.waiting != 0 { self.waiting } else { self.rest };
        if before != 0 && (before > 0) != (delta > 0) {
            self.waiting = 0;
            self.rest = 0;
        }
        self.rest += delta;
        let whole = self.rest / NOTCH;
        self.rest -= whole * NOTCH;
        self.waiting = (self.waiting + whole).clamp(-NOTCHES_MOST, NOTCHES_MOST);
    }

    /// The press to show at `now` (ms): up (`Some(true)`), down, or none;
    /// a press `pulse` ms long, then `gap` ms released. Whether a waiting
    /// notch began its press here goes with it.
    fn step(&mut self, now: u64, pulse: u64, gap: u64) -> (Option<bool>, bool) {
        if let Some((up, until)) = self.press {
            if now < until {
                return (Some(up), false);
            }
            self.press = None;
            self.free_at = until + gap;
        }
        if self.waiting != 0 && now >= self.free_at {
            let up = self.waiting > 0;
            self.waiting -= if up { 1 } else { -1 };
            self.press = Some((up, now + pulse));
            return (Some(up), true);
        }
        (None, false)
    }
}

/// The title's paused-state bytes (`larp_game::hooks::Pause`), by address,
/// with their names: those on readable memory are kept.
pub(super) fn title_pause_flags(flags: Vec<(usize, &'static str)>) {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
    };
    let readable = |at: usize| {
        // SAFETY: a query of our own process's memory into a local.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
        // SAFETY: as above.
        let got = unsafe { VirtualQuery(at as *const _, &mut info, size) };
        got == size
            && info.State == MEM_COMMIT
            && info.Protect & (PAGE_NOACCESS | PAGE_GUARD) == 0
    };
    let kept: Vec<_> = flags.into_iter().filter(|&(at, _)| readable(at)).collect();
    println!(
        "input          wheel: zooms with the triggers while the title is paused (its map), the d-pad otherwise ({} of the title's paused-state bytes readable)",
        kept.len()
    );
    let _ = PAUSE_FLAGS.set(kept);
}

/// The name of the first of the title's paused-state bytes that is set, if
/// one is: the title is paused or on a screen of its own.
pub(super) fn title_paused() -> Option<&'static str> {
    // SAFETY: bytes of the title's image found readable at the start; the
    // image stays mapped while the title runs.
    PAUSE_FLAGS.get()?.iter().find(|&&(at, _)| unsafe { (at as *const u8).read_volatile() } != 0).map(|&(_, name)| name)
}
static WINDOW: AtomicUsize = AtomicUsize::new(0);
static REGISTERED: AtomicBool = AtomicBool::new(false);
static CLIPPED: AtomicBool = AtomicBool::new(false);
/// When the clip was last applied, in milliseconds since the first check.
static LAST_CLIP_MS: AtomicU64 = AtomicU64::new(0);
/// How often a grab refreshes the clip. The capture hook clears it once, on
/// the grab, and a moved window needs the new edges. Not on every sample.
const CLIP_AGAIN_MS: u64 = 500;
static CLIP_LOCK: Mutex<()> = Mutex::new(());
/// The capture hook sets the env to 0 when it attaches, then to 1 when the
/// cursor is actually held. The launcher's startup value is 1 and is not a grab.
static SEEN_FREE: AtomicBool = AtomicBool::new(false);

struct LookFilter {
    vx: f32,
    vy: f32,
    last: Option<Instant>,
    last_motion: Option<Instant>,
}

static LOOK: Mutex<LookFilter> = Mutex::new(LookFilter {
    vx: 0.0,
    vy: 0.0,
    last: None,
    last_motion: None,
});

fn sensitivity() -> f32 {
    static SENS: OnceLock<f32> = OnceLock::new();
    *SENS.get_or_init(|| {
        std::env::var("LARP_MOUSE_SENS")
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > 0.05)
            .unwrap_or(1.0)
    })
}

/// True only while the capture hook is holding the cursor.
fn grabbed() -> bool {
    let mut buf = [0u16; 4];
    let name = windows_sys::w!("LEILA_MOUSE_CAPTURE");
    // SAFETY: `name` is a constant wide string and `buf` is writable.
    let n = unsafe { GetEnvironmentVariableW(name, buf.as_mut_ptr(), buf.len() as u32) };
    let on = n == 1 && buf[0] == u16::from(b'1');
    if !on {
        SEEN_FREE.store(true, Ordering::Relaxed);
        return false;
    }
    SEEN_FREE.load(Ordering::Relaxed)
}

fn key_held(keys: &[KeyState], vk: u8) -> bool {
    // The host reports left/right modifiers, not the generic virtual keys.
    match vk {
        0x10 => keys.iter().any(|k| matches!(k.virtual_key, 0x10 | 0xA0 | 0xA1)),
        0x11 => keys.iter().any(|k| matches!(k.virtual_key, 0x11 | 0xA2 | 0xA3)),
        0x12 => keys.iter().any(|k| matches!(k.virtual_key, 0x12 | 0xA4 | 0xA5)),
        _ => keys.iter().any(|k| k.virtual_key == vk),
    }
}

fn mouse_down(vk: i32) -> bool {
    // SAFETY: a plain key-state query.
    let down = unsafe { GetAsyncKeyState(vk) };
    down < 0
}

/// A press shown: from which poll and time, whether it is the press the
/// hand still holds, and whether it showed after the hand let go (or was
/// never held at a poll).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Shown {
    poll: u64,
    at: u64,
    live: bool,
    extended: bool,
}

/// One button's presses ([`SHOWN`]).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Button {
    polls: u64,
    held_last: bool,
    /// Presses the poll found starting.
    edges: u64,
    /// Presses put in for clicks raw input saw and the poll never found held.
    recovered: u64,
    shown: Option<Shown>,
    /// The release between two presses: since which poll, and when.
    gap: Option<(u64, u64)>,
    queued: u32,
    /// Whether the newest press waiting is one the hand held.
    queued_live: bool,
}

impl Button {
    const IDLE: Button = Button {
        polls: 0,
        held_last: false,
        edges: 0,
        recovered: 0,
        shown: None,
        gap: None,
        queued: 0,
        queued_live: false,
    };
}

/// What one poll of a button did.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Change {
    /// A press began (its sightings start over).
    started: bool,
    /// The release between two presses began (its sightings start over).
    gap_started: bool,
    clicks: u64,
    recovered: u64,
    extended: u64,
    waited: u64,
    unread: u64,
}

/// One poll of one button at `now`: `held` as the poll found it, `raw` the
/// downs raw input has counted, `seen_down` and `seen_up` as [`SEEN_DOWN`]
/// and [`SEEN_UP`] hold them, `hold` how long a press shows after the title
/// first read it. Returns whether the button shows down.
fn step(b: &mut Button, held: bool, raw: u64, now: u64, seen_down: u64, seen_up: u64, hold: u64) -> (bool, Change) {
    let mut c = Change::default();
    b.polls += 1;
    let poll = b.polls;
    let edge = held && !b.held_last;
    b.held_last = held;
    if edge {
        b.edges += 1;
    }
    // Clicks raw input saw that the poll never found held, counted only
    // while the button is up: a press raw input has before the poll finds
    // it held, or after, is the same click.
    let missed = if held { 0 } else { raw.saturating_sub(b.edges + b.recovered) };
    b.recovered += missed;
    c.recovered = missed;
    c.clicks = missed + u64::from(edge);
    // The missed clicks came first; a held press is the newest.
    for live in (0..missed).map(|_| false).chain(edge.then_some(true)) {
        if b.shown.is_none() && b.gap.is_none() && b.queued == 0 {
            b.shown = Some(Shown { poll, at: now, live, extended: !live });
            c.started = true;
        } else if b.queued < QUEUE_MOST {
            b.queued += 1;
            b.queued_live = live;
            c.waited += 1;
        }
    }
    // Held with nothing shown or waiting: held when the pointer was taken.
    if held && b.shown.is_none() && b.gap.is_none() && b.queued == 0 {
        b.shown = Some(Shown { poll, at: now, live: true, extended: false });
        c.started = true;
    }
    if let Some(mut s) = b.shown
        && s.poll < poll
    {
        s.live &= held;
        let seen = (seen_down != 0).then(|| seen_down - 1);
        let age = now.saturating_sub(s.at);
        let done = !s.live
            && match seen {
                Some(t) => age >= PRESS_MIN_MS && now.saturating_sub(t) >= hold,
                None => age >= PRESS_MOST_MS,
            };
        if done {
            c.extended += u64::from(s.extended);
            c.unread += u64::from(seen.is_none());
            b.shown = None;
            b.gap = Some((poll, now));
            c.gap_started = true;
        } else {
            s.extended |= !s.live;
            b.shown = Some(s);
        }
    }
    if b.shown.is_none() {
        if let Some((since, at)) = b.gap
            && since < poll
            && (seen_up != 0 || now.saturating_sub(at) >= PRESS_MOST_MS / 2)
        {
            b.gap = None;
        }
        if b.gap.is_none() && b.queued > 0 {
            b.queued -= 1;
            let live = b.queued == 0 && b.queued_live && held;
            b.shown = Some(Shown { poll, at: now, live, extended: !live });
            c.started = true;
        }
    }
    (b.shown.is_some(), c)
}

/// The buttons raw input's `flags` press, in [`LATCHED`]'s order.
fn raw_downs(flags: u16) -> [bool; 5] {
    RAW_DOWN.map(|bit| flags & bit != 0)
}

/// How long a press shows after the title first read it: a game frame and a
/// quarter and a poll, so a frame the title reads at one moment and acts on
/// at another still has it.
fn hold_ms() -> u64 {
    let frame = FRAME_US.load(Ordering::Relaxed) / 1000;
    let frame = if frame == 0 { 33 } else { frame };
    (frame * 5 / 4 + 8).clamp(40, 200)
}

/// After each of the title's presents: its frame interval.
pub(super) fn title_presented() {
    static START: OnceLock<Instant> = OnceLock::new();
    let now = START.get_or_init(Instant::now).elapsed().as_micros() as u64 + 1;
    let last = LAST_PRESENT_US.swap(now, Ordering::Relaxed);
    let gap = now.saturating_sub(last);
    if last == 0 || !(2_000..=250_000).contains(&gap) {
        return;
    }
    let mean = FRAME_US.load(Ordering::Relaxed);
    FRAME_US.store(if mean == 0 { gap } else { (mean * 7 + gap) / 8 }, Ordering::Relaxed);
}

/// The title was handed `pad` (a reading of a pad the stand-in feeds): the
/// first sighting of each button down, or up, since the poll last cleared it.
pub(super) fn seen(pad: &PadState) {
    let shows = [
        pad.right_trigger >= 0.5,
        pad.left_trigger >= 0.5,
        pad.buttons & RIGHT_STICK != 0,
        pad.buttons & LEFT_SHOULDER != 0,
        pad.buttons & RIGHT_SHOULDER != 0,
    ];
    let mut now = 0;
    for (i, down) in shows.into_iter().enumerate() {
        let first = if down { &SEEN_DOWN[i] } else { &SEEN_UP[i] };
        if first.load(Ordering::Relaxed) == 0 {
            if now == 0 {
                now = clip_millis() + 1;
            }
            let _ = first.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed);
        }
    }
}

/// Each button down for this poll ([`step`]).
fn buttons_down(now: u64) -> [bool; 5] {
    let hold = hold_ms();
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    let mut down = [false; 5];
    for (i, &vk) in LATCHED.iter().enumerate() {
        let held = mouse_down(vk);
        let raw = RAW_DOWNS[i].load(Ordering::Relaxed);
        let seen_down = SEEN_DOWN[i].load(Ordering::Relaxed);
        let seen_up = SEEN_UP[i].load(Ordering::Relaxed);
        let (on, c) = step(&mut shown[i], held, raw, now, seen_down, seen_up, hold);
        if c.started {
            SEEN_DOWN[i].store(0, Ordering::Relaxed);
        }
        if c.gap_started {
            SEEN_UP[i].store(0, Ordering::Relaxed);
        }
        CLICKS.fetch_add(c.clicks, Ordering::Relaxed);
        RECOVERED.fetch_add(c.recovered, Ordering::Relaxed);
        EXTENDED.fetch_add(c.extended, Ordering::Relaxed);
        WAITED.fetch_add(c.waited, Ordering::Relaxed);
        UNREAD.fetch_add(c.unread, Ordering::Relaxed);
        down[i] = on;
    }
    down
}

/// Not grabbed: nothing shown or owed, and a button held when the pointer
/// is taken is no new click.
fn drop_presses() {
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    for (i, &vk) in LATCHED.iter().enumerate() {
        shown[i] = Button { held_last: mouse_down(vk), ..Button::IDLE };
        RAW_DOWNS[i].store(0, Ordering::Relaxed);
    }
    *WHEEL_PRESSES.lock().unwrap_or_else(|e| e.into_inner()) = Wheel::IDLE;
    WHEEL.store(0, Ordering::Relaxed);
}

/// Every 30 s with clicks in them: how they went.
fn report(now: u64) {
    let last = LAST_REPORT_MS.load(Ordering::Relaxed);
    if now.saturating_sub(last) < REPORT_MS
        || LAST_REPORT_MS.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err()
    {
        return;
    }
    let take = |n: &AtomicU64| n.swap(0, Ordering::Relaxed);
    let (clicks, recovered, extended, waited, unread) =
        (take(&CLICKS), take(&RECOVERED), take(&EXTENDED), take(&WAITED), take(&UNREAD));
    let (free, captures) = (take(&FREE), take(&CAPTURES));
    let (zooms, dpad) = (take(&NOTCHES[0]), take(&NOTCHES[1]));
    if clicks == 0 && free == 0 && captures == 0 && zooms == 0 && dpad == 0 {
        return;
    }
    tracing::info!(
        "mouse: {clicks} clicks in the last 30 s: {recovered} too short for the 8 ms poll (from raw input), \
         {extended} held down for the game past their release until it read them, {waited} waited for the \
         game to see the button up before them, {unread} never read by the game; the pointer taken {captures} \
         times and {free} clicks while it was free (a left click there takes it and is not a trigger); wheel \
         notches {zooms} as the triggers (the title paused: its map zooms) and {dpad} as the d-pad; game \
         frame {} ms, a read press held {} ms",
        FRAME_US.load(Ordering::Relaxed) / 1000,
        hold_ms()
    );
}

fn keys_for(bit: u32) -> Vec<u8> {
    let mut found = Vec::new();
    for &(vk, bound) in BUTTONS {
        if bound == bit && !found.contains(&vk) {
            found.push(vk);
        }
    }
    found
}

fn then(mut first: Vec<u8>, more: &[u8]) -> Vec<u8> {
    for &vk in more {
        if !first.contains(&vk) {
            first.push(vk);
        }
    }
    first
}

/// What the key-cap prompts name, first key first.
pub fn bound_keys() -> Vec<(larp_core::pad::PadControl, Vec<u8>)> {
    use larp_core::pad::PadControl as C;
    vec![
        (C::Menu, keys_for(MENU)),
        (C::View, keys_for(VIEW)),
        (C::A, keys_for(A)),
        (C::B, keys_for(B)),
        (C::X, keys_for(X)),
        (C::Y, keys_for(Y)),
        (C::Up, keys_for(UP)),
        (C::Down, keys_for(DOWN)),
        (C::Left, keys_for(LEFT)),
        (C::Right, keys_for(RIGHT)),
        (C::LeftShoulder, then(keys_for(LEFT_SHOULDER), &[MB_X1 as u8])),
        (C::RightShoulder, then(keys_for(RIGHT_SHOULDER), &[MB_X2 as u8])),
        (C::LeftStick, keys_for(LEFT_STICK)),
        (C::RightStick, then(keys_for(RIGHT_STICK), &[MB_MIDDLE as u8])),
        (C::LeftTrigger, then(vec![MB_RIGHT as u8], &[LEFT_TRIGGER_KEY])),
        (C::RightTrigger, then(vec![MB_LEFT as u8], &[RIGHT_TRIGGER_KEY])),
        (C::LeftStickUp, vec![b'W']),
        (C::LeftStickDown, vec![b'S']),
        (C::LeftStickLeft, vec![b'A']),
        (C::LeftStickRight, vec![b'D']),
    ]
}

/// Radial deadzone clear: the game ignores a right stick inside about 0.24,
/// so a short mouse move is lifted to that floor without changing its angle.
fn radial_clear(vx: f32, vy: f32) -> (f32, f32) {
    let length = vx.hypot(vy);
    if length <= 0.001 {
        return (0.0, 0.0);
    }
    let gain = (0.24 + 0.76 * length.min(1.0)) / length;
    ((vx * gain).clamp(-1.0, 1.0), (vy * gain).clamp(-1.0, 1.0))
}

fn smooth_mouse_stick(dx: f32, dy: f32) -> (f32, f32) {
    let now = Instant::now();
    let (vx, vy) = {
        let mut f = LOOK.lock().unwrap_or_else(|e| e.into_inner());
        let dt = f
            .last
            .replace(now)
            .map(|t| now.duration_since(t).as_secs_f32())
            .unwrap_or(0.004)
            .clamp(0.001, 0.05);
        if dx != 0.0 || dy != 0.0 {
            f.last_motion = Some(now);
        }
        if f.last_motion.is_none_or(|t| now.duration_since(t).as_millis() >= 40) {
            f.vx = 0.0;
            f.vy = 0.0;
            return (0.0, 0.0);
        }
        let weight = 1.0 - (-dt / 0.020).exp();
        let scale = sensitivity() * 0.00125 / dt;
        f.vx += weight * (dx * scale - f.vx);
        f.vy += weight * (-dy * scale - f.vy);
        (f.vx, f.vy)
    };
    radial_clear(vx, vy)
}

fn reset_look() {
    RAW_DX.store(0, Ordering::Relaxed);
    RAW_DY.store(0, Ordering::Relaxed);
    WHEEL.store(0, Ordering::Relaxed);
    if let Ok(mut f) = LOOK.lock() {
        f.vx = 0.0;
        f.vy = 0.0;
        f.last = None;
        f.last_motion = None;
    }
}

fn clip_to_window(hwnd: HWND) {
    let mut rc = RECT::default();
    // SAFETY: `hwnd` is the title window this process created.
    unsafe {
        if GetClientRect(hwnd, &mut rc) == 0 {
            return;
        }
        let mut tl = POINT { x: rc.left, y: rc.top };
        let mut br = POINT { x: rc.right, y: rc.bottom };
        if ClientToScreen(hwnd, &mut tl) == 0 || ClientToScreen(hwnd, &mut br) == 0 {
            return;
        }
        let clip = RECT { left: tl.x, top: tl.y, right: br.x, bottom: br.y };
        ClipCursor(&clip);
    }
}

fn clip_millis() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Whether this poll should call `ClipCursor`. A grab that already clipped
/// this window waits out [`CLIP_AGAIN_MS`]. Calling it on every raw sample
/// held the thread that presents.
fn clip_due(grab: bool, have: bool, age_ms: u64) -> bool {
    grab && (!have || age_ms >= CLIP_AGAIN_MS)
}

fn sync_clip(grab: bool) {
    let hwnd = WINDOW.load(Ordering::Relaxed) as HWND;
    if hwnd.is_null() {
        return;
    }
    if !grab {
        if CLIPPED.swap(false, Ordering::Relaxed) {
            // SAFETY: a process-wide cursor clip.
            unsafe { ClipCursor(std::ptr::null()) };
            LAST_CLIP_MS.store(0, Ordering::Relaxed);
            reset_look();
        }
        return;
    }
    let now = clip_millis();
    let have = CLIPPED.load(Ordering::Relaxed);
    let age = now.saturating_sub(LAST_CLIP_MS.load(Ordering::Relaxed));
    if !clip_due(true, have, age) {
        return;
    }
    let _guard = CLIP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let now = clip_millis();
    let have = CLIPPED.load(Ordering::Relaxed);
    let age = now.saturating_sub(LAST_CLIP_MS.load(Ordering::Relaxed));
    if !clip_due(true, have, age) {
        return;
    }
    clip_to_window(hwnd);
    CLIPPED.store(true, Ordering::Relaxed);
    LAST_CLIP_MS.store(now, Ordering::Relaxed);
}

fn register_raw(hwnd: HWND) {
    if REGISTERED.swap(true, Ordering::Relaxed) {
        return;
    }
    let rid = RAWINPUTDEVICE {
        usUsagePage: 0x01,
        usUsage: 0x02,
        dwFlags: 0,
        hwndTarget: hwnd,
    };
    // SAFETY: one device record for this window.
    let ok = unsafe { RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32) };
    if ok == 0 {
        REGISTERED.store(false, Ordering::Relaxed);
        tracing::warn!("mouse: RegisterRawInputDevices failed");
    }
}

fn on_raw(lparam: isize, grab: bool) {
    let mut raw = std::mem::MaybeUninit::<RAWINPUT>::zeroed();
    let mut size = size_of::<RAWINPUT>() as u32;
    // SAFETY: `lparam` is the `HRAWINPUT` the system passed with `WM_INPUT`.
    let got = unsafe {
        GetRawInputData(
            lparam as HRAWINPUT,
            RID_INPUT,
            raw.as_mut_ptr().cast(),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if got == u32::MAX || got == 0 {
        return;
    }
    let raw = unsafe { raw.assume_init() };
    if raw.header.dwType != RIM_TYPEMOUSE {
        return;
    }
    let mouse = unsafe { raw.data.mouse };
    // SAFETY: the button flags are the union's 16-bit view for a mouse.
    let flags = unsafe { mouse.Anonymous.Anonymous.usButtonFlags };
    let downs = raw_downs(flags);
    if !grab {
        FREE.fetch_add(downs.iter().filter(|&&d| d).count() as u64, Ordering::Relaxed);
        return;
    }
    for (i, down) in downs.into_iter().enumerate() {
        if down {
            RAW_DOWNS[i].fetch_add(1, Ordering::Relaxed);
        }
    }
    if (mouse.usFlags & MOUSE_MOVE_ABSOLUTE) == 0 {
        RAW_DX.fetch_add(mouse.lLastX, Ordering::Relaxed);
        RAW_DY.fetch_add(mouse.lLastY, Ordering::Relaxed);
    }
}

/// A window message from the title's procedure. Mouse moves are not read
/// here: the capture hook eats them. Relative motion arrives as raw input.
pub(crate) fn on_message(hwnd: HWND, message: u32, wparam: usize, lparam: isize) {
    if hwnd.is_null() {
        return;
    }
    WINDOW.store(hwnd as usize, Ordering::Relaxed);
    register_raw(hwnd);
    let grab = grabbed();
    sync_clip(grab);
    const WM_MOUSEWHEEL: u32 = 0x020A;
    const WM_INPUT: u32 = 0x00FF;
    if message == WM_INPUT {
        on_raw(lparam, grab);
    } else if message == WM_MOUSEWHEEL && grab {
        let delta = ((wparam >> 16) as u16) as i16;
        WHEEL.fetch_add(i32::from(delta), Ordering::Relaxed);
    }
}

/// The stand-in pad: keyboard always, mouse while the window is holding the cursor.
pub(super) fn pad(keys: &[KeyState]) -> PadState {
    let grab = grabbed();
    sync_clip(grab);
    if grab != WAS_GRABBED.swap(grab, Ordering::Relaxed) && grab {
        CAPTURES.fetch_add(1, Ordering::Relaxed);
    }
    let now = clip_millis();
    report(now);
    let on = |vk: u8| if key_held(keys, vk) { 1.0 } else { 0.0 };
    let mut buttons = BUTTONS.iter().filter(|(vk, _)| on(*vk) != 0.0).fold(0, |all, (_, bit)| all | bit);
    let (mut left_trigger, mut right_trigger) = (on(LEFT_TRIGGER_KEY), on(RIGHT_TRIGGER_KEY));
    let (mut rx, mut ry) = (on(b'L') - on(b'J'), on(b'I') - on(b'K'));
    if grab {
        let [left, right, middle, x1, x2] = buttons_down(now);
        if left {
            right_trigger = 1.0;
        }
        if right {
            left_trigger = 1.0;
        }
        if middle {
            buttons |= RIGHT_STICK;
        }
        if x1 {
            buttons |= LEFT_SHOULDER;
        }
        if x2 {
            buttons |= RIGHT_SHOULDER;
        }
        // The wheel: paused, the triggers (the map zooms, up in), one hold
        // while notches go on; in play the d-pad, a press each.
        let paused = title_paused();
        let hold = hold_ms().max(NOTCH_MIN_MS);
        let (notch, began) = {
            let mut wheel = WHEEL_PRESSES.lock().unwrap_or_else(|e| e.into_inner());
            wheel.turn(WHEEL.swap(0, Ordering::Relaxed));
            wheel.step(now, hold, if paused.is_some() { 0 } else { hold })
        };
        if began {
            NOTCHES[usize::from(paused.is_none())].fetch_add(1, Ordering::Relaxed);
            static SAID: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
            if !SAID[usize::from(paused.is_none())].swap(true, Ordering::Relaxed) {
                match paused {
                    Some(why) => tracing::info!(
                        "mouse: a wheel notch while the title is paused ({why}) is the triggers: up zooms its map in, down out (said once)"
                    ),
                    None => tracing::info!("mouse: a wheel notch in play is the d-pad: up left, down right (said once)"),
                }
            }
        }
        match (notch, paused) {
            (Some(true), Some(_)) => right_trigger = 1.0,
            (Some(false), Some(_)) => left_trigger = 1.0,
            (Some(true), None) => buttons |= LEFT,
            (Some(false), None) => buttons |= RIGHT,
            (None, _) => {}
        }
        let dx = RAW_DX.swap(0, Ordering::Relaxed) as f32;
        let dy = RAW_DY.swap(0, Ordering::Relaxed) as f32;
        let (mx, my) = smooth_mouse_stick(dx, dy);
        if mx != 0.0 {
            rx = mx;
        }
        if my != 0.0 {
            ry = my;
        }
    } else {
        drop_presses();
    }
    PadState {
        buttons,
        left_trigger,
        right_trigger,
        left_x: on(b'D') - on(b'A'),
        left_y: on(b'W') - on(b'S'),
        right_x: rx,
        right_y: ry,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(control: larp_core::pad::PadControl) -> Vec<u8> {
        bound_keys()
            .into_iter()
            .find(|(c, _)| *c == control)
            .map(|(_, keys)| keys)
            .unwrap_or_default()
    }

    #[test]
    fn prompts_name_the_mouse_buttons_and_leave_the_look_stick() {
        use larp_core::pad::PadControl as C;
        assert_eq!(listed(C::RightTrigger), vec![0x01, b'X']);
        assert_eq!(listed(C::LeftTrigger), vec![0x02, b'Z']);
        assert_eq!(listed(C::LeftStickUp), vec![b'W']);
        assert_eq!(listed(C::A), vec![0x10, 0x0D]);
        assert_eq!(listed(C::LeftStick), vec![b'C']);
        assert_eq!(listed(C::RightStick), vec![0x11, 0x04]);
        assert_eq!(listed(C::X), vec![0x20]);
        assert!(listed(C::RightStickUp).is_empty());
    }

    /// Steps `w` every 8 ms from `from` to `to` (exclusive): what showed at each.
    fn wheel_run(w: &mut Wheel, from: u64, to: u64, pulse: u64, gap: u64) -> Vec<(u64, Option<bool>)> {
        (from..to).step_by(8).map(|t| (t, w.step(t, pulse, gap).0)).collect()
    }

    fn shown_while(run: &[(u64, Option<bool>)], up: bool) -> Vec<u64> {
        run.iter().filter(|(_, s)| *s == Some(up)).map(|(t, _)| *t).collect()
    }

    #[test]
    fn a_wheel_notch_is_one_press_the_title_can_read() {
        let mut w = Wheel::IDLE;
        w.turn(NOTCH);
        let run = wheel_run(&mut w, 0, 400, 70, 70);
        assert_eq!(shown_while(&run, true), (0..70).step_by(8).collect::<Vec<_>>());
        assert!(shown_while(&run, false).is_empty());
        assert_eq!(w.waiting, 0);
    }

    #[test]
    fn notches_in_play_are_presses_with_a_release_between() {
        let mut w = Wheel::IDLE;
        w.turn(-2 * NOTCH);
        let run = wheel_run(&mut w, 0, 400, 70, 70);
        let down = shown_while(&run, false);
        // 0..70 pressed, 70..144 released (the next poll at or after 140), 144..214 pressed.
        assert_eq!(down.first(), Some(&0));
        assert!(down.contains(&64) && !down.contains(&72) && !down.contains(&136));
        assert!(down.contains(&144) && down.contains(&208) && !down.contains(&216));
    }

    #[test]
    fn notches_while_paused_run_on_as_one_hold() {
        let mut w = Wheel::IDLE;
        w.turn(3 * NOTCH);
        let run = wheel_run(&mut w, 0, 400, 70, 0);
        let up = shown_while(&run, true);
        // Three presses of 70 ms back to back: every poll up to 216 shows it.
        assert_eq!(up, (0..216).step_by(8).collect::<Vec<_>>());
    }

    #[test]
    fn a_turn_the_other_way_drops_what_waits() {
        let mut w = Wheel::IDLE;
        w.turn(5 * NOTCH);
        assert_eq!(w.waiting, 5);
        w.turn(-NOTCH);
        assert_eq!((w.waiting, w.rest), (-1, 0));
    }

    #[test]
    fn a_fine_wheel_adds_up_to_notches_and_the_queue_is_bounded() {
        let mut w = Wheel::IDLE;
        for _ in 0..3 {
            w.turn(40);
        }
        assert_eq!((w.waiting, w.rest), (1, 0));
        w.turn(100 * NOTCH);
        assert_eq!(w.waiting, NOTCHES_MOST);
    }

    #[test]
    fn a_grabbed_cursor_is_not_clipped_on_every_poll() {
        assert!(!clip_due(false, false, 1_000));
        assert!(clip_due(true, false, 0));
        assert!(!clip_due(true, true, 0));
        assert!(!clip_due(true, true, CLIP_AGAIN_MS - 1));
        assert!(clip_due(true, true, CLIP_AGAIN_MS));
    }

    #[test]
    fn a_short_stick_clears_the_deadzone_without_turning() {
        let (x, y) = radial_clear(0.1, 0.0);
        assert!((x - 0.316).abs() < 0.001, "{x}");
        assert_eq!(y, 0.0);
        let (x, y) = radial_clear(3.0, 0.0);
        assert_eq!((x, y), (1.0, 0.0));
    }

    /// Polls every 8 ms from `from` to `to` (exclusive) with the button as
    /// `held` gives it, the title reading at `reads` (ms) what the last poll
    /// showed; the times it showed down.
    fn run(b: &mut Button, raw: &dyn Fn(u64) -> u64, held: &dyn Fn(u64) -> bool, reads: &[u64], to: u64) -> Vec<u64> {
        let (mut seen_down, mut seen_up, mut shown_last) = (0, 0, false);
        let mut down = Vec::new();
        let mut t = 0;
        while t < to {
            // The title's reads since the last poll saw what it showed.
            for &r in reads.iter().filter(|&&r| r + 8 > t && r <= t && t > 0) {
                let first = if shown_last { &mut seen_down } else { &mut seen_up };
                if *first == 0 {
                    *first = r + 1;
                }
            }
            let (on, c) = step(b, held(t), raw(t), t, seen_down, seen_up, 53);
            if c.started {
                seen_down = 0;
            }
            if c.gap_started {
                seen_up = 0;
            }
            if on {
                down.push(t);
            }
            shown_last = on;
            t += 8;
        }
        down
    }

    #[test]
    fn a_held_button_shows_as_held() {
        let mut b = Button::IDLE;
        let down = run(&mut b, &|t| u64::from(t >= 40), &|t| (40..240).contains(&t), &[60, 96, 132, 168, 204], 400);
        assert_eq!(down.first(), Some(&40));
        assert_eq!(down.last(), Some(&232));
        assert_eq!(b.recovered, 0);
    }

    #[test]
    fn a_short_click_stays_down_until_the_title_has_read_it() {
        let mut b = Button::IDLE;
        // Held at one poll (16), the title reads at 30: shown until 30 + 53.
        let down = run(&mut b, &|t| u64::from(t >= 16), &|t| t == 16, &[30, 66, 102], 200);
        assert_eq!(down.first(), Some(&16));
        assert_eq!(down.last(), Some(&80));
    }

    #[test]
    fn a_click_between_two_polls_comes_from_raw_input() {
        let mut b = Button::IDLE;
        // Never held at a poll; raw input counted it by 20.
        let down = run(&mut b, &|t| u64::from(t >= 20), &|_| false, &[50, 86, 122], 200);
        assert_eq!(down.first(), Some(&24));
        assert!(down.contains(&96) && !down.contains(&104), "{down:?}");
        assert_eq!(b.recovered, 1);
        // Raw input late, the poll first: one click, not two.
        let mut b = Button::IDLE;
        let down = run(&mut b, &|t| u64::from(t >= 60), &|t| (16..48).contains(&t), &[30, 66, 102], 300);
        assert_eq!(b.recovered, 0);
        assert_eq!(down.first(), Some(&16));
        assert!(down.iter().all(|&t| t < 100), "{down:?}");
    }

    #[test]
    fn two_quick_clicks_stay_two() {
        let mut b = Button::IDLE;
        // Clicks at 0-16 and 48-64: the second waits for the title to see
        // the button up after the first.
        let down = run(&mut b, &|t| 1 + u64::from(t >= 48), &|t| t < 16 || (48..64).contains(&t), &[10, 46, 82, 118, 154, 190], 400);
        let gaps = down.windows(2).filter(|w| w[1] - w[0] > 8).count();
        assert_eq!(gaps, 1, "{down:?}");
        assert_eq!(b.edges, 2);
    }

    #[test]
    fn a_press_never_read_is_not_kept() {
        let mut b = Button::IDLE;
        let down = run(&mut b, &|t| u64::from(t >= 8), &|t| t == 8, &[], 1_000);
        assert_eq!(down.last(), Some(&504));
    }

    #[test]
    fn raw_flags_name_the_buttons() {
        assert_eq!(raw_downs(0x0001), [true, false, false, false, false]);
        assert_eq!(raw_downs(0x0002), [false; 5]);
        assert_eq!(raw_downs(0x0004 | 0x0100), [false, true, false, false, true]);
    }

    #[test]
    fn a_reading_marks_the_buttons_it_shows() {
        // X2 only: no other test reads it.
        SEEN_DOWN[4].store(0, Ordering::Relaxed);
        SEEN_UP[4].store(0, Ordering::Relaxed);
        seen(&PadState { buttons: RIGHT_SHOULDER, ..Default::default() });
        assert_ne!(SEEN_DOWN[4].load(Ordering::Relaxed), 0);
        assert_eq!(SEEN_UP[4].load(Ordering::Relaxed), 0);
        seen(&PadState::default());
        assert_ne!(SEEN_UP[4].load(Ordering::Relaxed), 0);
    }

    #[test]
    fn shift_matches_either_side() {
        let keys = [KeyState { virtual_key: 0xA0, ..Default::default() }];
        assert!(key_held(&keys, 0x10));
        assert!(!key_held(&keys, 0xA1));
        let pad = pad(&keys);
        assert_eq!(pad.buttons & A, A);
        assert_eq!(pad.left_y, 0.0);
    }
}
