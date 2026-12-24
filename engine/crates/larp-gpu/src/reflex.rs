//! Reflex (NVIDIA's low latency mode): the driver holds the title's update
//! thread at the start of a game tick until the card can take the frame that
//! tick makes, so the frame's input is read as late as it can be and no
//! frame waits in the queue behind another.
//!
//! The driver needs two things from an application: a call in which it may
//! sleep, just before a frame's simulation reads its input, and markers that
//! say where a frame's simulation, its submission and its present begin and
//! end, each with the frame's number. The title has neither (a console has
//! no such driver), so the layer gives both from what it knows of the
//! title's frame:
//!
//! - The sleep and the simulation's markers stand around the title's
//!   in-game tick (`larp_game::hooks::Hooks::ingame_tick`), on its update
//!   thread: the tick runs the job graph that reads the pads, updates the
//!   game, then waits for the render thread and builds the frame's draws.
//! - The submission begins where the title's submit thread begins a frame
//!   (the origin event, [`crate::frame`]) and ends after the final list is
//!   sent. Present markers bracket the swap chain call. With generation the
//!   first picture sent for this frame carries its number, not a later
//!   picture shown by the pacer.
//!
//! A frame's number is given at its tick and has to stand on its present,
//! which another thread makes a tick or two later. It goes there with the
//! frame, by the three places where the title hands a frame on:
//!
//! - The update thread flips the frame heaps once in the tick, when the
//!   render thread has finished the frame before and before it is let into
//!   this one ([`frame_built`]): the tick's number waits there for the
//!   render thread. A number still waiting from an earlier flip is of a
//!   frame the render thread never began.
//! - The render thread begins a frame by posting its token item to the
//!   submit thread ([`frame_posted`], `Hooks::post_frame_token`): the
//!   number joins a queue in the items' order, or with no number waiting
//!   (a frame no tick built: the loading screen) a new one does.
//! - The submit thread runs that item as the origin event and takes the
//!   queue's oldest number; the present that follows carries it.
//!
//! A tick that builds no frame (a change of the game's state) marks a
//! simulation whose number no present takes.
//!
//! The calls are NVAPI's (`nvapi64.dll`): the driver's own on Windows, and
//! under Proton dxvk-nvapi's, which hands them to vkd3d-proton's low latency
//! device (`VK_NV_low_latency2`). dxvk-nvapi numbers the frames anew in the
//! order it first sees each; vkd3d-proton takes the number 0 as none,
//! expects the presents' numbers to rise, and gives each submission the
//! lowest number of a simulation start above the last present's end. Numbers
//! from one counter, first marked at their ticks and presented in the ticks'
//! order, meet all of it; where frames of ticks and frames of none mix (into
//! and out of the loading screen) a present can come out of order, and
//! vkd3d-proton then leaves it without a number.
//!
//! The mode is asked for ([`set`]: off, on, or on with boost, which also
//! holds the card at its highest clock whatever the load) by the layer's
//! settings, at the start and from its menu while the title runs. What is
//! asked for is given to the driver by the title's thread that next comes
//! to a tick, an origin event or a present, so these calls are first made
//! where the host device is sure to be there. Under Proton NVAPI is not
//! loaded at all while the mode stays off; on Windows the driver profile
//! has loaded it before the device (`crate::nvprofile`).

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex, OnceLock, PoisonError};
use std::time::Instant;

use windows::core::Interface;

/// NVAPI's functions, by their numbers for `nvapi_QueryInterface`.
const INITIALIZE: u32 = 0x0150_E828;
const SET_SLEEP_MODE: u32 = 0xAC1C_A9E0;
const SLEEP: u32 = 0x852C_D1D2;
const SET_LATENCY_MARKER: u32 = 0xD998_4C05;

/// `NV_SET_SLEEP_MODE_PARAMS_V1`.
#[repr(C)]
struct SleepMode {
    version: u32,
    low_latency: u8,
    boost: u8,
    /// The shortest frame the driver's sleep allows, 0 for no limit.
    minimum_interval_us: u32,
    use_markers: u8,
    use_min_queue_time: u8,
    reserved: [u8; 30],
}

/// `NV_LATENCY_MARKER_PARAMS_V1`.
#[repr(C)]
struct Marker {
    version: u32,
    frame: u64,
    kind: u32,
    reserved0: u64,
    reserved: [u8; 56],
}

const _: () = assert!(size_of::<SleepMode>() == 44 && size_of::<Marker>() == 88);

/// A structure's version word: its size, and version 1 above it.
pub(crate) const fn version<T>() -> u32 {
    size_of::<T>() as u32 | 1 << 16
}

/// `NV_LATENCY_MARKER_TYPE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
enum Kind {
    SimulationStart = 0,
    SimulationEnd = 1,
    SubmitStart = 2,
    SubmitEnd = 3,
    PresentStart = 4,
    PresentEnd = 5,
}

struct Api {
    /// The host device (it lives as long as the process), as NVAPI takes it.
    device: usize,
    set_sleep_mode: unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32,
    sleep: unsafe extern "C" fn(*mut c_void) -> i32,
    marker: unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32,
}

/// What the driver's low latency mode is asked to be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Mode {
    Off = 0,
    On = 1,
    /// On, and the card held at its highest clock.
    Boost = 2,
}

/// NVAPI's calls, or why there are none; looked for when the mode is first
/// asked to be on.
static API: OnceLock<Result<Api, String>> = OnceLock::new();
/// The mode asked for, the one last given to the driver (`NONE` before the
/// first).
static WANTED: AtomicU8 = AtomicU8::new(Mode::On as u8);
static GIVEN: AtomicU8 = AtomicU8::new(NONE);
/// Last frame invalidated by a mode change. Serialize only mode changes
/// and marker calls, never sleep, frame recording or DXGI Present.
static GIVING: Mutex<u64> = Mutex::new(0);
const NONE: u8 = u8::MAX;

/// Asks for `mode`, from any thread at any time.
pub fn set(mode: Mode) {
    WANTED.store(mode as u8, Relaxed);
}

pub(crate) fn enabled() -> bool {
    WANTED.load(Relaxed) != Mode::Off as u8 && submitting().active
}

/// For the settings menu: how the mode stands now.
pub fn status() -> String {
    let wanted = WANTED.load(Relaxed);
    if GIVEN.load(Relaxed) != wanted {
        return "Given to the driver at the title's next frame.".to_owned();
    }
    match API.get() {
        Some(Err(why)) if wanted != Mode::Off as u8 => format!("Not there: {why}."),
        _ if wanted != Mode::Off as u8 && !submitting().active => "The driver refused the mode.".to_owned(),
        _ => String::new(),
    }
}

/// Where the calls go: Streamline's where it is set up
/// (`crate::streamline`: DLSS frame generation needs Reflex to go through
/// it), else NVAPI's.
#[derive(Clone, Copy)]
enum Backend {
    Nvapi(&'static Api),
    Streamline,
}

fn backend() -> Option<Backend> {
    if crate::streamline::active() {
        return Some(Backend::Streamline);
    }
    API.get()?.as_ref().ok().map(Backend::Nvapi)
}

fn apply_mode() {
    if GIVEN.load(Relaxed) != WANTED.load(Relaxed) {
        give();
    }
}

/// Gives the mode asked for to the driver: one thread at a time.
#[cold]
fn give() {
    let mut invalid_through = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    let wanted = WANTED.load(Relaxed);
    if GIVEN.load(Relaxed) == wanted {
        return;
    }
    // GIVING precedes SUBMITTING. A token in use defers the mode change
    // until the next tick or submission, without waiting on Sleep or Present.
    let Some(last) = submitting().reset() else { return };
    *invalid_through = last;
    let on = wanted != Mode::Off as u8;
    if crate::streamline::active() {
        // Through Streamline, whose markers DLSS-G needs whatever the mode:
        // they are given with the mode off too.
        let given = crate::streamline::reflex_mode(u32::from(wanted));
        if given {
            tracing::info!(
                mode = ?[Mode::Off, Mode::On, Mode::Boost][usize::from(wanted.min(2))],
                "Reflex: through Streamline; the update thread sleeps before each game tick as it says"
            );
        } else {
            tracing::warn!("Reflex: Streamline refused the mode; no sleep and no markers");
        }
        submitting().active = given;
        GIVEN.store(wanted, Relaxed);
        return;
    }
    // Off with NVAPI never loaded: nothing to tell the driver.
    let api = if on { Some(API.get_or_init(load)) } else { API.get() };
    let active = match api {
        None => false,
        Some(Err(why)) => {
            if on {
                tracing::info!("Reflex: not available: {why}");
            }
            false
        }
        Some(Ok(api)) => {
            let boost = wanted == Mode::Boost as u8;
            let mut mode = SleepMode {
                version: version::<SleepMode>(),
                low_latency: u8::from(on),
                boost: u8::from(boost),
                minimum_interval_us: 0,
                // The title submits on a separate thread. Account for overlapping
                // submissions in Boost without relying on cross-thread marker timing.
                use_markers: u8::from(!boost || std::env::var("LARP_REFLEX_MARKER_OPT").is_ok_and(|v| v == "1")),
                use_min_queue_time: u8::from(boost && !std::env::var("LARP_REFLEX_MIN_QUEUE").is_ok_and(|v| v == "0")),
                reserved: [0; 30],
            };
            // SAFETY: the host device and a structure of the version it
            // names. The mode is the device's: a swap chain made later
            // takes it.
            let mut status = unsafe { (api.set_sleep_mode)(api.device as *mut c_void, &mut mode) };
            if status != 0 && mode.use_min_queue_time != 0 {
                // Older drivers can reject a nonzero field in previously reserved space.
                mode.use_min_queue_time = 0;
                mode.use_markers = 1;
                // SAFETY: same device and version as the first call.
                status = unsafe { (api.set_sleep_mode)(api.device as *mut c_void, &mut mode) };
            }
            if status != 0 {
                tracing::warn!(status, "Reflex: NvAPI_D3D_SetSleepMode refused the low latency mode (status -3: the driver has none)");
                false
            } else if on {
                tracing::info!(
                    target: "larp_gpu::performance", boost, markers = mode.use_markers, min_queue = mode.use_min_queue_time,
                    "Reflex: low latency mode on; the update thread sleeps before each game tick for as long as the driver says"
                );
                true
            } else {
                tracing::info!("Reflex: low latency mode off");
                false
            }
        }
    };
    submitting().active = active;
    GIVEN.store(wanted, Relaxed);
}

/// NVAPI's one export, which takes a function's number and returns the
/// function or null.
pub(crate) type Query = unsafe extern "C" fn(u32) -> *mut c_void;

/// NVAPI (`nvapi64.dll`), loaded and initialised: its export, for this
/// module's calls and the driver profile's (`crate::nvprofile`). `Err`
/// where the library or its driver is not there.
pub(crate) fn interface() -> Result<Query, String> {
    static QUERY: OnceLock<Result<Query, String>> = OnceLock::new();
    QUERY
        .get_or_init(|| {
            use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
            let name: Vec<u16> = "nvapi64.dll\0".encode_utf16().collect();
            // SAFETY: a terminated name.
            let module = unsafe { LoadLibraryW(name.as_ptr()) };
            if module.is_null() {
                return Err("no nvapi64.dll: the card's driver is not NVIDIA's".into());
            }
            // SAFETY: a loaded module and a terminated name.
            let query = unsafe { GetProcAddress(module, c"nvapi_QueryInterface".as_ptr().cast()) }
                .ok_or("nvapi64.dll has no nvapi_QueryInterface")?;
            // SAFETY: the export is of that signature.
            let query: Query = unsafe { std::mem::transmute(query) };
            // SAFETY: as above.
            let initialize = unsafe { query(INITIALIZE) };
            if initialize.is_null() {
                return Err("NVAPI has no NvAPI_Initialize".into());
            }
            // SAFETY: NVAPI's initialisation, which takes nothing.
            let status = unsafe { std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> i32>(initialize)() };
            if status != 0 {
                return Err(format!("NvAPI_Initialize: status {status}"));
            }
            Ok(query)
        })
        .clone()
}

fn load() -> Result<Api, String> {
    let host = crate::host::host().ok_or("no host device")?;
    let query = interface()?;
    let find = |id: u32, name: &str| {
        // SAFETY: NVAPI's export ([`Query`]).
        let f = unsafe { query(id) };
        if f.is_null() { Err(format!("NVAPI has no {name}")) } else { Ok(f) }
    };
    // SAFETY: each is NVAPI's function of that number, with its signature
    // from NVAPI's header.
    let (set_sleep_mode, sleep, marker) = unsafe {
        (
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32>(find(
                SET_SLEEP_MODE,
                "NvAPI_D3D_SetSleepMode",
            )?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void) -> i32>(find(SLEEP, "NvAPI_D3D_Sleep")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32>(find(
                SET_LATENCY_MARKER,
                "NvAPI_D3D_SetLatencyMarker",
            )?),
        )
    };
    Ok(Api { device: host.device.as_raw() as usize, set_sleep_mode, sleep, marker })
}

/// A frame's number, and whether a tick gave it.
type Frame = (u64, bool);

/// Frames whose token item the render thread has posted and the submit
/// thread has not run, oldest first, and the frame the submit thread is in.
#[derive(Default)]
struct Submitting {
    active: bool,
    last: u64,
    // Token users reserve the mode, not the mutex, across driver calls.
    users: usize,
    tick: u64,
    flipped: u64,
    built: u64,
    posted: VecDeque<Frame>,
    current: Option<Frame>,
    presenting: u64,
}

/// The render thread ends a frame only when the submit thread has made the
/// present before last (one present is in flight), so more posted frames
/// than this are of items that did not come to the origin event.
const POSTED: usize = 4;

static SUBMITTING: LazyLock<Mutex<Submitting>> = LazyLock::new(Mutex::default);

fn submitting() -> std::sync::MutexGuard<'static, Submitting> {
    SUBMITTING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Read a token and exclude a mode reset in the same critical section.
/// Sleep and Present can overlap, including on different frames.
struct Token<'a> {
    state: &'a Mutex<Submitting>,
    frame: u64,
}

impl<'a> Token<'a> {
    fn acquire(state: &'a Mutex<Submitting>, select: impl FnOnce(&mut Submitting) -> u64) -> Option<Self> {
        let mut frames = state.lock().unwrap_or_else(PoisonError::into_inner);
        let frame = select(&mut frames);
        if frame == 0 {
            return None;
        }
        frames.users += 1;
        Some(Self { state, frame })
    }

    fn tick(state: &'a Mutex<Submitting>) -> Option<Self> {
        Self::acquire(state, |frames| {
            if !frames.active {
                return 0;
            }
            frames.tick = frames.number();
            frames.tick
        })
    }
}

impl Drop for Token<'_> {
    fn drop(&mut self) {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).users -= 1;
    }
}

/// Since the last line: sleeps, their microseconds and the longest; presents
/// that carried a tick's number and those that carried their own; built
/// frames the render thread did not begin and posted ones the submit thread
/// did not; calls NVAPI refused.
static SLEEPS: AtomicU64 = AtomicU64::new(0);
static SLEPT_US: AtomicU64 = AtomicU64::new(0);
static LONGEST_US: AtomicU64 = AtomicU64::new(0);
static OF_A_TICK: AtomicU64 = AtomicU64::new(0);
static OF_THEIR_OWN: AtomicU64 = AtomicU64::new(0);
static NOT_BEGUN: AtomicU64 = AtomicU64::new(0);
static NOT_RUN: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);

fn mark(frame: u64, kind: Kind) {
    // A mode change may have invalidated the number after it was read.
    let invalid_through = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    if frame <= *invalid_through {
        return;
    }
    let Some(api) = backend() else { return };
    let given = match api {
        Backend::Streamline => crate::streamline::marker(kind as u32, frame),
        Backend::Nvapi(api) => {
            let mut marker = Marker { version: version::<Marker>(), frame, kind: kind as u32, reserved0: 0, reserved: [0; 56] };
            // SAFETY: the host device and a structure of the version it names.
            unsafe { (api.marker)(api.device as *mut c_void, &mut marker) == 0 }
        }
    };
    if !given {
        REFUSED.fetch_add(1, Relaxed);
    }
}

/// The title's update thread is about to run a game tick: the driver's
/// sleep, then the simulation of a new frame begins.
pub fn tick_begin() {
    apply_mode();
    let Some(token) = Token::tick(&SUBMITTING) else { return };
    let frame = token.frame;
    if let Some(api) = backend() {
        let _zone = larp_tracy::zone!("Reflex: the driver's sleep before the game tick");
        let before = Instant::now();
        let slept_ok = match api {
            Backend::Streamline => crate::streamline::reflex_sleep(frame),
            // SAFETY: the host device.
            Backend::Nvapi(api) => unsafe { (api.sleep)(api.device as *mut c_void) == 0 },
        };
        if !slept_ok {
            REFUSED.fetch_add(1, Relaxed);
        }
        let slept = before.elapsed().as_micros() as u64;
        SLEEPS.fetch_add(1, Relaxed);
        SLEPT_US.fetch_add(slept, Relaxed);
        LONGEST_US.fetch_max(slept, Relaxed);
    }
    mark(frame, Kind::SimulationStart);
}

/// The game tick [`tick_begin`] opened has returned.
pub fn tick_end() {
    apply_mode();
    let frame = std::mem::take(&mut submitting().tick);
    if frame != 0 {
        mark(frame, Kind::SimulationEnd);
    }
}

/// The update thread flips the frame heaps: the tick it is in has a frame
/// for the render thread. Outside a tick (the title's start and end) and at
/// a tick's second flip, nothing.
pub fn frame_built() {
    let mut frames = submitting();
    let frame = frames.tick;
    if frame == 0 || frames.flipped == frame {
        return;
    }
    frames.flipped = frame;
    if std::mem::replace(&mut frames.built, frame) != 0 {
        NOT_BEGUN.fetch_add(1, Relaxed);
    }
}

/// The render thread posts a frame's token item, with the token the frame's
/// record has: 0 for a new frame, whose item the submit thread runs as the
/// origin event. A record that has its token is shown again with no origin
/// event; its present takes a number of its own.
pub fn frame_posted(token: u64) {
    let mut submitting = submitting();
    let built = std::mem::take(&mut submitting.built);
    if token != 0 {
        NOT_BEGUN.fetch_add(u64::from(built != 0), Relaxed);
        return;
    }
    if !submitting.active {
        return;
    }
    let frame = if built != 0 { (built, true) } else { (submitting.number(), false) };
    submitting.posted.push_back(frame);
    while submitting.posted.len() > POSTED {
        submitting.posted.pop_front();
        NOT_RUN.fetch_add(1, Relaxed);
    }
}

/// The title's submit thread begins a frame at the origin event: the oldest
/// posted one, or with none posted one of its own.
pub(crate) fn submit_begin() {
    apply_mode();
    let frame = submitting().begin_submission();
    if frame != 0 {
        mark(frame, Kind::SubmitStart);
    }
}

impl Submitting {
    fn begin_submission(&mut self) -> u64 {
        if !self.active {
            return 0;
        }
        let frame = self.posted.pop_front().unwrap_or_else(|| (self.number(), false));
        self.current = Some(frame);
        frame.0
    }

    fn number(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    fn reset(&mut self) -> Option<u64> {
        if self.users != 0 {
            return None;
        }
        // Never reuse a number, including after a refused mode change.
        *self = Self { last: self.last, ..Self::default() };
        Some(self.last)
    }

    fn take_frame(&mut self) -> Frame {
        if !self.active {
            return (0, false);
        }
        let frame = self.current.take().unwrap_or_else(|| (self.number(), false));
        self.presenting = frame.0;
        frame
    }
}

/// The title frame reserved for composition, Streamline tags and one DXGI call.
pub(crate) struct Presentation<'a> {
    frame: u64,
    token: Option<Token<'a>>,
    state: &'a Mutex<Submitting>,
    marker: &'a dyn Fn(u64, Kind),
    submitted: bool,
}

impl<'a> Presentation<'a> {
    fn begin(state: &'a Mutex<Submitting>, marker: &'a dyn Fn(u64, Kind)) -> Self {
        let (frame, ticked) = state.lock().unwrap_or_else(PoisonError::into_inner).take_frame();
        if frame != 0 {
            if ticked { &OF_A_TICK } else { &OF_THEIR_OWN }.fetch_add(1, Relaxed);
        }
        Self { frame, token: None, state, marker, submitted: false }
    }

    fn id(&self) -> u64 {
        if self.frame != 0 && self.state.lock().unwrap_or_else(PoisonError::into_inner).presenting == self.frame {
            self.frame
        } else {
            0
        }
    }

    /// Pins the mode from Streamline tagging through PresentEnd. A reset
    /// before tagging leaves both the tags and the markers without a token.
    pub(crate) fn pin(&mut self) -> u64 {
        if self.token.is_none() && self.frame != 0 {
            self.token = Token::acquire(self.state, |frames| {
                if frames.presenting == self.frame { self.frame } else { 0 }
            });
        }
        self.token.as_ref().map_or(0, |token| token.frame)
    }

    /// Ends submission after the last composition list has been sent.
    pub(crate) fn submitted(&mut self) {
        // Order: Host::submitted (for a copy), then the frame lock. Release
        // the frame lock before mark takes GIVING and rechecks the number.
        if !self.submitted && self.id() != 0 {
            (self.marker)(self.frame, Kind::SubmitEnd);
        }
        self.submitted = true;
    }

    /// Brackets only the swap chain call, even on a failed HRESULT.
    pub(crate) fn present<R>(&mut self, call: impl FnOnce() -> R) -> R {
        if self.pin() == 0 {
            self.clear();
            return call();
        }
        (self.marker)(self.frame, Kind::PresentStart);
        let result = call();
        (self.marker)(self.frame, Kind::PresentEnd);
        self.clear();
        result
    }

    fn clear(&mut self) {
        if self.frame != 0 {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.presenting == self.frame {
                state.presenting = 0;
            }
            self.frame = 0;
        }
        self.token = None;
    }
}

impl Drop for Presentation<'_> {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Reserves the submit thread's frame without ending its submission.
pub(crate) fn presentation() -> Presentation<'static> {
    apply_mode();
    Presentation::begin(&SUBMITTING, &mark)
}

/// Mark a final list only after its signal succeeds, before registering the fence wait.
pub(crate) fn before_fence<T, E>(
    signal: Result<T, E>,
    reflex: Option<&mut Presentation<'_>>,
    register: impl FnOnce(T) -> Result<(), E>,
) -> Result<(), E> {
    let value = signal?;
    if let Some(frame) = reflex {
        frame.submitted();
    }
    register(value)
}

/// Catch-up and paced pictures have no frame of their own to mark.
pub(crate) fn present<R>(frame: Option<&mut Presentation<'_>>, call: impl FnOnce() -> R) -> R {
    match frame {
        Some(frame) => frame.present(call),
        None => call(),
    }
}

/// The log's line of what was counted since the last, while the mode is on.
pub(crate) fn line() {
    if !submitting().active {
        return;
    }
    let sleeps = SLEEPS.swap(0, Relaxed);
    let slept = SLEPT_US.swap(0, Relaxed);
    tracing::info!(
        target: "larp_gpu::performance",
        "Reflex since the last line: {} sleeps before a game tick, {:.1} ms on average, the longest {:.1} ms; presents with a tick's frame number {} and with one of their own {}; built frames the render thread did not begin {} and posted ones the submit thread did not {}; calls refused {}",
        sleeps,
        slept as f64 / 1e3 / sleeps.max(1) as f64,
        LONGEST_US.swap(0, Relaxed) as f64 / 1e3,
        OF_A_TICK.swap(0, Relaxed),
        OF_THEIR_OWN.swap(0, Relaxed),
        NOT_BEGUN.swap(0, Relaxed),
        NOT_RUN.swap(0, Relaxed),
        REFUSED.swap(0, Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn reflex_markers_bracket_present_after_submission_with_one_fg_token() {
        let state = Mutex::new(Submitting {
            active: true,
            last: 42,
            posted: VecDeque::from([(41, true), (42, false)]),
            ..Default::default()
        });
        assert_eq!(state.lock().unwrap().begin_submission(), 41);
        let events = RefCell::new(Vec::new());
        let mark = |frame, kind| events.borrow_mut().push((frame, kind));
        let mut present = Presentation::begin(&state, &mark);
        assert!(events.borrow().is_empty(), "copy list still recording: {events:?}");
        present.submitted();
        assert_eq!(*events.borrow(), [(41, Kind::SubmitEnd)]);
        assert_eq!(present.pin(), 41, "Streamline needs the same token before Present");
        let result = present.present(|| {
            assert_eq!(*events.borrow(), [(41, Kind::SubmitEnd), (41, Kind::PresentStart)]);
            assert_eq!(state.lock().unwrap().presenting, 41);
            -1
        });
        assert_eq!(result, -1);
        assert_eq!(present.id(), 0);
        assert_eq!(*events.borrow(), [(41, Kind::SubmitEnd), (41, Kind::PresentStart), (41, Kind::PresentEnd)]);
        assert_eq!(state.lock().unwrap().begin_submission(), 42);
    }

    #[test]
    fn reflex_mode_change_discards_posted_current_and_presenting_frames() {
        let state = Mutex::new(Submitting {
            active: true,
            last: 46,
            tick: 46,
            flipped: 45,
            built: 45,
            posted: VecDeque::from([(43, true), (44, false)]),
            current: Some((41, true)),
            ..Default::default()
        });
        let old = Presentation::begin(&state, &|_, _| {});
        assert_eq!(old.id(), 41);
        {
            let mut frames = state.lock().unwrap();
            frames.current = Some((42, false));
            assert_eq!(frames.reset(), Some(46));
            assert_eq!(frames.take_frame(), (0, false), "inactive frames have no token");
            frames.active = true;
            assert!(frames.posted.is_empty(), "old tokens survived Off -> On: {:?}", frames.posted);
            assert_eq!(frames.current, None);
            assert_eq!((frames.tick, frames.flipped, frames.built, frames.presenting), (0, 0, 0, 0));
            assert_eq!(frames.begin_submission(), 47, "first new submission must get a fresh number");
        }
        let fresh = Presentation::begin(&state, &|_, _| {});
        assert_eq!(old.id(), 0);
        drop(old);
        assert_eq!(fresh.id(), 47);
    }

    #[test]
    fn reflex_mode_reset_cannot_split_sleep_tags_and_present_from_their_tokens() {
        let state = Mutex::new(Submitting { active: true, last: 61, current: Some((61, true)), ..Default::default() });
        let reset = || {
            std::thread::scope(|scope| {
                scope
                    .spawn(|| state.try_lock().expect("no frame mutex across a driver call").reset())
                    .join()
                    .unwrap()
            })
        };
        let events = RefCell::new(Vec::new());
        let mark = |frame, kind| events.borrow_mut().push((frame, kind));
        let mut present = Presentation::begin(&state, &mark);
        present.submitted();
        let sleep = Token::tick(&state).expect("active tick");
        assert_eq!(reset(), None, "between reading the tick and calling Sleep");
        assert_eq!(sleep.frame, 62);
        let tag = present.pin();
        drop(sleep);
        assert_eq!(reset(), None, "between reading the token and tagging");
        assert_eq!(tag, 61);
        present.present(|| {
            assert_eq!(reset(), None, "during DXGI Present");
        });
        assert_eq!(*events.borrow(), [(61, Kind::SubmitEnd), (tag, Kind::PresentStart), (tag, Kind::PresentEnd)]);
        let mut stale = Presentation::begin(&state, &mark);
        assert_eq!(reset(), Some(63), "reset must make progress after both calls");
        assert!(Token::tick(&state).is_none());
        assert_eq!(stale.pin(), 0, "reset before tagging");
        assert_eq!(stale.present(|| 17), 17);
        assert_eq!(stale.frame, 0, "clear immediately, before Drop");
        assert_eq!(events.borrow().len(), 3);
    }

    #[test]
    fn reflex_submit_end_precedes_synchronous_fence_wait_only_on_success() {
        let state = Mutex::new(Submitting { active: true, ..Default::default() });
        let events = RefCell::new(Vec::new());
        let mark = |frame, kind| events.borrow_mut().push((frame, kind));
        let mut present = Presentation::begin(&state, &mark);
        let failed = before_fence(Err("signal"), Some(&mut present), |()| panic!("wait after failed signal"));
        assert_eq!(failed, Err("signal"));
        assert!(events.borrow().is_empty());
        before_fence(
            Ok::<_, ()>(19),
            Some(&mut present),
            |value| {
                assert_eq!(value, 19);
                assert_eq!(*events.borrow(), [(1, Kind::SubmitEnd)], "before fence wait registration");
                Ok(())
            },
        )
        .unwrap();
        present.present(|| ());
        assert_eq!(*events.borrow(), [(1, Kind::SubmitEnd), (1, Kind::PresentStart), (1, Kind::PresentEnd)]);
    }

    #[test]
    fn reflex_manual_generation_skips_catch_up_and_keeps_fallback_token() {
        let state = Mutex::new(Submitting { active: true, last: 70, ..Default::default() });
        let events = RefCell::new(Vec::new());
        let mark = |id, kind| events.borrow_mut().push((id, kind));
        let mut frame = Presentation::begin(&state, &mark);
        before_fence(Ok::<_, ()>(()), None, |()| Ok(())).unwrap();
        present(None, || ());
        assert!(events.borrow().is_empty(), "previous picture consumed this frame: {events:?}");
        before_fence(Ok::<_, ()>(()), None, |()| Ok(())).unwrap();
        assert_eq!(frame.id(), 71);
        assert!(events.borrow().is_empty(), "generation is not the display list");
        before_fence(Ok::<_, ()>(()), Some(&mut frame), |()| {
            assert_eq!(*events.borrow(), [(71, Kind::SubmitEnd)], "before fence wait and the Present turn");
            Ok(())
        })
        .unwrap();
        present(Some(&mut frame), || {
            assert_eq!(*events.borrow(), [(71, Kind::SubmitEnd), (71, Kind::PresentStart)]);
        });
        present(None, || ());
        assert_eq!(*events.borrow(), [(71, Kind::SubmitEnd), (71, Kind::PresentStart), (71, Kind::PresentEnd)]);
        let fallback = Presentation::begin(&state, &mark);
        assert_eq!(fallback.id(), 72);
        drop(fallback);
        assert_eq!(events.borrow().len(), 3, "failed composition has no final signal");
        assert_eq!(state.lock().unwrap().presenting, 0);
    }

    #[test]
    fn reflex_abort_after_generation_wait_has_no_submit_end() {
        let state = Mutex::new(Submitting { active: true, ..Default::default() });
        let events = RefCell::new(Vec::new());
        let mark = |id, kind| events.borrow_mut().push((id, kind));
        let mut frame = Presentation::begin(&state, &mark);
        assert_eq!(frame.id(), 1);
        before_fence(Ok::<_, ()>(()), None, |()| {
            assert!(events.borrow().is_empty(), "preparation wait");
            Ok(())
        })
        .unwrap();
        // GetBuffer can fail before the display list runs. A failed
        // signal for that list must leave the same cleanup to Drop.
        let failed = before_fence(Err("signal"), Some(&mut frame), |()| panic!("wait after failed signal"));
        assert_eq!(failed, Err("signal"));
        drop(frame);
        assert!(events.borrow().is_empty(), "aborted frame: {events:?}");
        assert_eq!(state.lock().unwrap().presenting, 0);
        let mut next = Presentation::begin(&state, &mark);
        before_fence(Ok::<_, ()>(()), Some(&mut next), |()| Ok(())).unwrap();
        assert_eq!(*events.borrow(), [(2, Kind::SubmitEnd)]);
    }
}
