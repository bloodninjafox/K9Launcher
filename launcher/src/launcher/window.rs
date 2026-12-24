//! The launcher's window, drawn by us (GDI+ for artwork, translucent dusk-plum
//! layers, and vector shapes; GDI for ClearType text). Styled over the Vice
//! City waterfront illustration, with the Stitch paw centered on Home and a
//! persistent bottom launch dock with Play on the right.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use anyhow::Result;
use windows_sys::Win32::Foundation::{
    CloseHandle, COLORREF, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows_sys::Win32::Graphics::Dwm::{DwmFlush, DwmSetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Graphics::GdiPlus::*;
use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::Controls::EM_SETCUEBANNER;
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
    OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_SYSTEM_AWARE, GetDpiForSystem, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, ReleaseCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE, VK_RETURN,
};
use windows_sys::Win32::UI::Shell::SHCreateMemStream;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::choices::{
    APEX, CAPS, Choices, DLSS_LABELS, FG_LABELS, FG_TYPE_LABELS, OPTS, RESOLUTIONS, extra, streamer_only,
};
use super::{
    BUSY, CANCELLED_CODE, CacheHealth, Job, Progress, TITLE, cancel, fmt_num, keep, kept, probe_cache, start, wide,
};

mod intro;

/// GDI+'s 32-bit premultiplied format (missing from windows-sys).
const PIXEL_FORMAT_32BPP_PARGB: i32 = 0x000e_200b;

/// A job is over: its exit code, and what it was.
pub(super) const DONE: u32 = WM_APP + 1;
const MOUSE_LEAVE: u32 = 0x2a3;
const EXE: i32 = 100;

const WIDTH: i32 = 1152;
const HEIGHT: i32 = 648;
const TOP_H: i32 = 52;
const BOTTOM_Y: i32 = 560;
const BOTTOM_H: i32 = HEIGHT - BOTTOM_Y;

// Embedded Vice City waterfront background and the Stitch paw mark.
const BACKGROUND_BYTES: &[u8] = include_bytes!("../../assets/background.jpg");
const LOGO_BYTES: &[u8] = include_bytes!("../../assets/logo.png");
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> HANDLE;
    fn QueryFullProcessImageNameW(process: HANDLE, flags: u32, exe: *mut u16, size: *mut u32) -> i32;
}

// GTA VI dusk violet-plum palette (matched to the in-game F1 overlay & GTA VI menus).
// 0xRRGGBB for GDI text; 0xAARRGGBB for GDI+ alpha-blended fills & gradients.
const NIGHT_RGB: u32 = 0x161022;
const FIELD_RGB: u32 = 0x231736;
const INK: u32 = 0xfff6eb;
const SUBTEXT: u32 = 0xeee4ef;
const DIM: u32 = 0xd0c2d6;
const FAINT: u32 = 0xb9a9c2;
const INK_DARK: u32 = 0x181020;

const ROSE: u32 = 0xffbfd2;
const ROSE_TOGGLE: u32 = 0xf898b6;
const ROSE_BRIGHT: u32 = 0xff72a8;
const ROSE_HOT: u32 = 0xff8bbd;
const ORANGE: u32 = 0xff9e5c;
const ORANGE_HOT: u32 = 0xffb77d;
const TEAL: u32 = 0x44daca;
const AMBER: u32 = 0xffc660;
const CLOSE_HOT: u32 = 0xd9385e;

const TOP_BAR_ARGB: u32 = 0xd8171124;
const BOTTOM_BAR_ARGB: u32 = 0xe8140d20;
const SHELL_TOP_ARGB: u32 = 0xf01d172b;
const SHELL_BOT_ARGB: u32 = 0xf02d2038;
const HAIRLINE_ARGB: u32 = 0x2cffffff;
const HAIRLINE_SOFT_ARGB: u32 = 0x1effffff;
const BORDER_CRISP_ARGB: u32 = 0x44ffffff;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tab {
    Home,
    Picture,
    Dlss5,
    Light,
    Memory,
    Frames,
    Display,
    Stats,
    Controls,
    Engine,
    Game,
}

impl Tab {
    const ALL: [Tab; 11] = [
        Tab::Home,
        Tab::Picture,
        Tab::Dlss5,
        Tab::Light,
        Tab::Memory,
        Tab::Frames,
        Tab::Display,
        Tab::Stats,
        Tab::Controls,
        Tab::Engine,
        Tab::Game,
    ];

    fn prev(self) -> Tab {
        let i = Self::ALL.iter().position(|&t| t == self).unwrap_or(0);
        Self::ALL[(i + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    fn next(self) -> Tab {
        let i = Self::ALL.iter().position(|&t| t == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }

    fn title(self) -> &'static str {
        match self {
            Tab::Home => "",
            Tab::Picture => "PICTURE",
            Tab::Dlss5 => "DLSS 5 NEURAL RENDERING",
            Tab::Light => "LIGHTING",
            // The streamer's page holds the game's detail settings.
            Tab::Memory => if streamer_ui() { "DETAIL" } else { "MEMORY" },
            Tab::Frames => "FRAME GENERATION",
            Tab::Display => "DISPLAY",
            Tab::Stats => if streamer_ui() { "VIDEO MEMORY" } else { "STATS PANEL" },
            Tab::Controls => "CONTROLS",
            Tab::Engine => "ENGINE",
            Tab::Game => "GAME",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Scope {
    Global,
    Tab(Tab),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum What {
    TabHome,
    TabPicture,
    TabDlss5,
    TabLight,
    TabMemory,
    TabFrames,
    TabDisplay,
    TabStats,
    TabControls,
    TabEngine,
    TabGame,
    Minimize,
    Close,
    HomeSummary,
    Res,
    Dlss,
    DlssFg,
    FgType,
    Cap,
    Console,
    RayTracing,
    Mnk,
    Capture,
    Ime,
    PoolSmall,
    SkipAsserts,
    Defaults,
    Browse,
    SkipIntro,
    Bindings,
    ToolsLogs,
    ExportSave,
    ImportSave,
    StatusArea,
    Play,
    Tune(u8),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Tab,
    WinBtn,
    HomePill,
    /// A flat row with `< Value >` stepping.
    Step,
    /// A flat row with a rose-pink pill switch.
    Switch,
    Button,
    BottomLink,
}

struct Widget {
    what: What,
    scope: Scope,
    kind: Kind,
    label: &'static str,
    help: &'static str,
    at: [i32; 4],
}

const fn row_y(i: i32) -> i32 {
    90 + i * 42
}

const fn row(what: What, tab: Tab, kind: Kind, label: &'static str, y: i32, help: &'static str) -> Widget {
    Widget { what, scope: Scope::Tab(tab), kind, label, help, at: [42, y, 640, 40] }
}

const fn tune(i: u8, tab: Tab, y: i32) -> Widget {
    let opt = &OPTS[i as usize];
    let kind = if opt.on.is_some() { Kind::Switch } else { Kind::Step };
    row(What::Tune(i), tab, kind, opt.label, y, opt.help)
}

const fn button(what: What, scope: Scope, label: &'static str, at: [i32; 4], help: &'static str) -> Widget {
    Widget { what, scope, kind: Kind::Button, label, help, at }
}

const fn tab_btn(what: What, label: &'static str, help: &'static str, x: i32, w: i32) -> Widget {
    Widget { what, scope: Scope::Global, kind: Kind::Tab, label, help, at: [x, 12, w, 28] }
}

/// Where the tab strip starts, right of the title, and the space between tabs.
const TAB_X: i32 = 248;
const TAB_GAP: i32 = 6;

const WIDGETS: [Widget; 154] = [
    tab_btn(What::TabHome, "HOME", "Launcher home screen.", TAB_X, 56),
    tab_btn(What::TabPicture, "PICTURE", "Resolution, DLSS, sharpen, and frame rate.", 310, 74),
    tab_btn(What::TabDlss5, "DLSS 5", "NVIDIA DLSS 5 neural rendering: on or off, and its look.", 390, 60),
    tab_btn(What::TabLight, "LIGHT", "Ray tracing and light estimates.", 456, 56),
    tab_btn(What::TabMemory, "MEMORY", "Textures and video memory.", 518, 70),
    tab_btn(What::TabFrames, "FRAMES", "Frame generation.", 594, 66),
    tab_btn(What::TabDisplay, "SCREEN", "Display mode and VSync.", 666, 66),
    tab_btn(What::TabStats, "STATS", "The stats panel.", 738, 56),
    tab_btn(What::TabControls, "CONTROLS", "Mouse, keyboard, and controller prompts.", 800, 84),
    tab_btn(What::TabEngine, "ENGINE", "NVIDIA locks and the advanced switches.", 890, 66),
    tab_btn(What::TabGame, "GAME", "Game path, startup movie, and logs.", 962, 52),
    Widget { what: What::Minimize, scope: Scope::Global, kind: Kind::WinBtn, label: "\u{2014}", help: "Minimize launcher.", at: [1068, 12, 34, 28] },
    Widget { what: What::Close, scope: Scope::Global, kind: Kind::WinBtn, label: "\u{2715}", help: "Save settings and close launcher.", at: [1106, 12, 34, 28] },
    Widget { what: What::HomeSummary, scope: Scope::Tab(Tab::Home), kind: Kind::HomePill, label: "Profile", help: "Your current picture setup. Click it to open Picture and change it.", at: [266, 456, 620, 40] },
    row(What::Res, Tab::Picture, Kind::Step, "Output", row_y(0), "How big the world is drawn, and how big it is shown. This monitor uses the largest size that fits the screen this window is on. 1080 to 1440 draws a 1080 picture and shows it larger. 1440 to 4K draws 2560x1440 and DLSS shows it at 4K. A smaller size is faster."),
    row(What::Dlss, Tab::Picture, Kind::Step, "Upscaler", row_y(1), "Draws a smaller picture and enlarges it. Quality, Balanced, Performance, Ultra Performance, and DLAA are NVIDIA DLSS. The XeSS steps are Intel XeSS. Off draws the full size. Frame generation needs a DLSS step."),
    tune(0, Tab::Picture, row_y(2)),
    tune(1, Tab::Picture, row_y(3)),
    tune(2, Tab::Picture, row_y(4)),
    row(What::Cap, Tab::Picture, Kind::Step, "Frame rate", row_y(5), "The most frames a second the game aims for. 60 matches the game's own speed and keeps frames even. Uncapped takes the limit off, and the opening can look for a different screen speed."),
    row(What::Console, Tab::Picture, Kind::Step, "Console", row_y(6), "Which console the game runs as. Series X is the full, more detailed game. Series S is smaller and faster, and unlocks the two size rows below."),
    tune(3, Tab::Picture, row_y(7)),
    tune(4, Tab::Picture, row_y(8)),
    tune(61, Tab::Picture, row_y(9)),
    // Leila only (hidden with the streamer): moved here so Reflex fits on Frames.
    tune(63, Tab::Picture, row_y(10)),
    // The streamer's own (`STREAMER_ONLY`): left off Leila's page, so they
    // take the last row's place there; the streamer's page packs them.
    tune(78, Tab::Picture, row_y(10)),
    tune(79, Tab::Picture, row_y(10)),
    tune(80, Tab::Picture, row_y(10)),
    tune(82, Tab::Picture, row_y(10)),
    tune(83, Tab::Picture, row_y(10)),
    row(What::RayTracing, Tab::Light, Kind::Step, "Ray tracing", row_y(0), "Traced light, shadows, and reflections. Hardware uses the graphics card and is the normal choice, with clearer glass. Software aims at the same look and is very slow. Off uses simpler light instead."),
    tune(108, Tab::Light, row_y(1)),
    tune(5, Tab::Light, row_y(1)),
    tune(6, Tab::Light, row_y(2)),
    tune(7, Tab::Light, row_y(3)),
    tune(8, Tab::Light, row_y(4)),
    tune(9, Tab::Light, row_y(5)),
    tune(10, Tab::Light, row_y(6)),
    tune(11, Tab::Light, row_y(7)),
    tune(12, Tab::Light, row_y(8)),
    tune(60, Tab::Light, row_y(9)),
    tune(85, Tab::Light, row_y(10)),
    tune(86, Tab::Light, row_y(10)),
    tune(87, Tab::Light, row_y(10)),
    tune(88, Tab::Light, row_y(10)),
    tune(89, Tab::Light, row_y(10)),
    tune(90, Tab::Light, row_y(10)),
    tune(91, Tab::Light, row_y(10)),
    tune(92, Tab::Light, row_y(10)),
    tune(93, Tab::Light, row_y(10)),
    tune(94, Tab::Light, row_y(10)),
    tune(13, Tab::Memory, row_y(0)),
    tune(14, Tab::Memory, row_y(1)),
    tune(15, Tab::Memory, row_y(2)),
    tune(16, Tab::Memory, row_y(3)),
    tune(17, Tab::Memory, row_y(4)),
    tune(18, Tab::Memory, row_y(5)),
    tune(51, Tab::Memory, row_y(6)),
    tune(52, Tab::Memory, row_y(7)),
    tune(53, Tab::Memory, row_y(8)),
    tune(54, Tab::Memory, row_y(9)),
    tune(57, Tab::Memory, row_y(10)),
    tune(95, Tab::Memory, row_y(10)),
    tune(96, Tab::Memory, row_y(10)),
    tune(97, Tab::Memory, row_y(10)),
    tune(98, Tab::Memory, row_y(10)),
    tune(99, Tab::Memory, row_y(10)),
    tune(100, Tab::Memory, row_y(10)),
    tune(101, Tab::Memory, row_y(10)),
    tune(102, Tab::Memory, row_y(10)),
    tune(103, Tab::Memory, row_y(10)),
    row(What::DlssFg, Tab::Frames, Kind::Step, "Frame generation", row_y(0), "Adds made-up frames between the real ones. Motion looks smoother, and controls can feel a little late. 2x is the usual choice. Off leaves every frame to the game. This needs DLSS on."),
    row(What::FgType, Tab::Frames, Kind::Step, "Frame gen type", row_y(1), "Which tool makes those extra frames. DLSS is NVIDIA's and the one for this card. Leave it on DLSS."),
    tune(74, Tab::Frames, row_y(2)),
    tune(109, Tab::Frames, row_y(3)),
    tune(19, Tab::Frames, row_y(3)),
    tune(20, Tab::Frames, row_y(4)),
    tune(21, Tab::Frames, row_y(5)),
    tune(55, Tab::Frames, row_y(6)),
    tune(56, Tab::Frames, row_y(7)),
    tune(58, Tab::Frames, row_y(8)),
    tune(59, Tab::Frames, row_y(9)),
    tune(62, Tab::Frames, row_y(10)),
    tune(77, Tab::Frames, row_y(10)),
    tune(22, Tab::Display, row_y(0)),
    tune(23, Tab::Display, row_y(1)),
    tune(24, Tab::Display, row_y(2)),
    tune(25, Tab::Display, row_y(3)),
    tune(106, Tab::Display, row_y(4)),
    tune(110, Tab::Display, row_y(5)),
    tune(84, Tab::Display, row_y(6)),
    tune(117, Tab::Display, row_y(7)),
    tune(26, Tab::Stats, row_y(0)),
    tune(27, Tab::Stats, row_y(1)),
    tune(28, Tab::Stats, row_y(2)),
    tune(29, Tab::Stats, row_y(3)),
    tune(30, Tab::Stats, row_y(4)),
    tune(31, Tab::Stats, row_y(5)),
    tune(32, Tab::Stats, row_y(6)),
    tune(33, Tab::Stats, row_y(7)),
    tune(34, Tab::Stats, row_y(8)),
    tune(35, Tab::Stats, row_y(9)),
    tune(36, Tab::Stats, row_y(10)),
    tune(111, Tab::Stats, row_y(0)),
    tune(112, Tab::Stats, row_y(1)),
    tune(113, Tab::Stats, row_y(2)),
    tune(114, Tab::Stats, row_y(3)),
    tune(115, Tab::Stats, row_y(4)),
    tune(116, Tab::Stats, row_y(5)),
    tune(37, Tab::Controls, row_y(0)),
    row(What::Mnk, Tab::Controls, Kind::Switch, "Mouse and keyboard", row_y(1), "Play with a mouse and keyboard, and show keyboard prompts. Off is a controller only, with controller prompts."),
    row(What::Capture, Tab::Controls, Kind::Switch, "Mouse capture", row_y(2), "Click the game picture to hide the pointer. The camera turns only while you move the mouse, and that click does not act in the game. The pointer stays captured in the game's menus too. The Windows key or F11 frees it and captures it again (use F11 over Parsec); the Windows key does not open the Start menu while the game is in front. Off leaves the pointer free."),
    row(What::Ime, Tab::Controls, Kind::Switch, "English keyboard", row_y(3), "Uses an English keyboard in the game, so another language does not steal the keys. Leave this on."),
    tune(38, Tab::Controls, row_y(4)),
    tune(39, Tab::Controls, row_y(5)),
    tune(81, Tab::Controls, row_y(10)),
    button(What::Bindings, Scope::Tab(Tab::Controls), "OPEN KEY BINDINGS", [42, row_y(6), 280, 40], "Opens the list of keys. Mouse look speed and up-down invert are saved there. The file appears after the first Play with mouse and keyboard on."),
    row(What::PoolSmall, Tab::Engine, Kind::Switch, "NVIDIA texture steps", row_y(0), "Loads textures in small steps so the graphics card does not hitch. Leave this on. Off uses bigger steps and can stutter or look wrong."),
    row(What::SkipAsserts, Tab::Engine, Kind::Switch, "Skip startup asserts", row_y(1), "Skips a check at the very start that used to stop the game from opening. Leave this on."),
    tune(40, Tab::Engine, row_y(2)),
    tune(41, Tab::Engine, row_y(3)),
    tune(42, Tab::Engine, row_y(4)),
    tune(43, Tab::Engine, row_y(5)),
    tune(44, Tab::Engine, row_y(6)),
    tune(45, Tab::Engine, row_y(7)),
    tune(46, Tab::Engine, row_y(8)),
    tune(47, Tab::Engine, row_y(9)),
    tune(48, Tab::Engine, row_y(10)),
    tune(75, Tab::Engine, row_y(10)),
    tune(76, Tab::Engine, row_y(10)),
    tune(105, Tab::Engine, row_y(10)),
    tune(118, Tab::Engine, row_y(10)),
    tune(107, Tab::Engine, row_y(10)),
    button(What::Browse, Scope::Tab(Tab::Game), "BROWSE", [572, 106, 110, 40], "Pick the game file, game_scarlett_master.exe. Play cannot start until that file is chosen."),
    row(What::SkipIntro, Tab::Game, Kind::Switch, "Skip starting intro", 168, "Skips the movie that plays when the game starts. Story scenes later in the game still play."),
    tune(64, Tab::Dlss5, row_y(0)),
    tune(65, Tab::Dlss5, row_y(1)),
    tune(104, Tab::Dlss5, row_y(10)),
    tune(66, Tab::Dlss5, row_y(2)),
    tune(67, Tab::Dlss5, row_y(3)),
    tune(68, Tab::Dlss5, row_y(4)),
    tune(69, Tab::Dlss5, row_y(5)),
    tune(70, Tab::Dlss5, row_y(6)),
    tune(71, Tab::Dlss5, row_y(7)),
    tune(72, Tab::Dlss5, row_y(8)),
    tune(73, Tab::Dlss5, row_y(9)),
    tune(49, Tab::Game, 210),
    tune(50, Tab::Game, 252),
    button(What::Defaults, Scope::Tab(Tab::Game), "RESTORE DEFAULTS", [42, 294, 280, 40], "Puts the picture back to normal: hardware ray tracing, DLSS performance, 60 frames, 2x DLSS frame generation, and 1080 to 1440. Your game path stays."),
    button(What::ToolsLogs, Scope::Tab(Tab::Game), "OPEN LOGS FOLDER", [42, 346, 240, 40], "Opens the folder of notes the game writes when something goes wrong."),
    button(What::ExportSave, Scope::Tab(Tab::Game), "EXPORT SAVE", [42, 398, 240, 40], "Copies your game save into a zip you choose. Picture settings stay in this launcher. Do this before you play."),
    button(What::ImportSave, Scope::Tab(Tab::Game), "IMPORT SAVE", [294, 398, 240, 40], "Puts a save zip in place of the current one. The save that is here now is kept as a backup. Do this before you play."),
    Widget { what: What::StatusArea, scope: Scope::Global, kind: Kind::BottomLink, label: "System status", help: "Click to open Game or locate the executable.", at: [28, 572, 850, 64] },
    button(What::Play, Scope::Global, "PLAY", [896, 578, 228, 52], "Gets the picture ready in this window, then starts the game. This window comes back when the game ends."),
];

/// Decoded GDI+ bitmaps kept for the process's life.
struct Assets {
    background: usize,
    logo: usize,
}

static ASSETS: OnceLock<Assets> = OnceLock::new();

fn decode_bitmap(bytes: &[u8]) -> (usize, u32, u32) {
    // SAFETY: `SHCreateMemStream` copies `bytes` into an in-memory COM IStream;
    // GDI+ decodes the image and takes its own ref if needed, then we release ours.
    unsafe {
        let stream = SHCreateMemStream(bytes.as_ptr(), bytes.len() as u32);
        if stream.is_null() {
            return (0, 0, 0);
        }
        let mut bmp: *mut GpBitmap = null_mut();
        let ok = GdipCreateBitmapFromStream(stream, &mut bmp) == Ok && !bmp.is_null();
        // Release our IStream reference (COM IUnknown::Release is vtable slot 2).
        let vtbl = *(stream as *const *const *const c_void);
        let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*vtbl.add(2));
        release(stream);
        if !ok {
            return (0, 0, 0);
        }
        let (mut w, mut h) = (0u32, 0u32);
        GdipGetImageWidth(bmp.cast(), &mut w);
        GdipGetImageHeight(bmp.cast(), &mut h);
        (bmp as usize, w, h)
    }
}

fn assets() -> &'static Assets {
    ASSETS.get_or_init(|| {
        let (background, _, _) = decode_bitmap(BACKGROUND_BYTES);
        let (logo, _, _) = decode_bitmap(LOGO_BYTES);
        Assets { background, logo }
    })
}

struct State {
    choices: Choices,
    tab: Tab,
    hot: Option<usize>,
    /// Last focused/hovered setting on the active settings tab (drives both the
    /// GTA VI white selection bar and the right-hand contextual inspector).
    selected: Option<usize>,
    status: String,
    cache: CacheHealth,
    progress: Option<Progress>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static DPI: AtomicU32 = AtomicU32::new(96);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(f)
}

fn px(v: i32) -> i32 {
    v * DPI.load(Ordering::Relaxed) as i32 / 96
}

fn colour(rgb: u32) -> COLORREF {
    (rgb & 0xff) << 16 | rgb & 0xff00 | rgb >> 16
}

fn first_inspectable(tab: Tab, choices: &Choices) -> Option<usize> {
    WIDGETS.iter().position(|w| {
        visible(w, choices) && w.scope == Scope::Tab(tab) && matches!(w.kind, Kind::Step | Kind::Switch | Kind::Button)
    })
}

#[cfg(test)]
thread_local! {
    static STREAMER_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn streamer_ui() -> bool {
    STREAMER_TEST.get()
}

#[cfg(not(test))]
fn streamer_ui() -> bool {
    static ONCE: OnceLock<bool> = OnceLock::new();
    *ONCE.get_or_init(|| super::choices::engine_is_streamer(&super::choices::engine_path()))
}

fn step_tab(tab: Tab, forward: bool) -> Tab {
    if forward { tab.next() } else { tab.prev() }
}

/// Rows this build does not apply stay off the page. Sharpen and texture
/// detail are the two list rows it does read.
fn shown(w: &Widget) -> bool {
    if !streamer_ui() {
        return !matches!(w.what, What::Tune(i) if OPTS.get(i as usize).is_some_and(|opt| streamer_only(opt.key)));
    }
    match w.what {
        What::PoolSmall | What::RayTracing => false,
        What::Tune(i) => OPTS.get(i as usize).is_some_and(|opt| {
            matches!(opt.key, "LEILA_DLSS_PRESET" | "LEILA_SHARPEN" | "LEILA_TEXTURE_QUALITY" | "LARP_REFLEX")
                || opt.key.starts_with("LARP_DLSS5")
                || streamer_only(opt.key)
        }),
        _ => true,
    }
}

fn visible(w: &Widget, c: &Choices) -> bool {
    if !streamer_ui() { return shown(w); }
    if !shown(w) { return false; }
    match w.what {
        What::DlssFg => c.dlss != 0 && !c.xess(),
        What::FgType => c.streamer_framegen() != "off",
        What::Tune(i) => match OPTS[i as usize].key {
            "LEILA_DLSS_PRESET" | "LARP_DLSS_MIP_BIAS" | "LARP_DLSS_REACTIVE" => c.dlss != 0 && !c.xess(),
            "LARP_RR" => c.ray_reconstruction_available(),
            "LARP_FRAME_WARP" => c.frame_warp_requirement().is_none(),
            key if key.starts_with("LARP_DLSS5_") => usable(w.what, c, false),
            _ => true,
        },
        _ => true,
    }
}

fn label_of(w: &Widget) -> &'static str {
    if !streamer_ui() {
        return w.label;
    }
    match w.what {
        What::Tune(i) if OPTS.get(i as usize).is_some_and(|opt| opt.key == "LEILA_TEXTURE_QUALITY") => {
            "Texture detail"
        }
        What::Tune(i) if OPTS.get(i as usize).is_some_and(|opt| opt.key == "LEILA_SHARPEN") => "Sharpen",
        What::FgType => "Frame generator",
        What::TabMemory => "DETAIL",
        What::TabStats => "VRAM",
        _ => w.label,
    }
}

fn help_of(w: &Widget) -> &'static str {
    if !streamer_ui() {
        return w.help;
    }
    match w.what {
        What::Tune(i) if OPTS[i as usize].key == "LEILA_DLSS_PRESET" => "Auto follows the DLSS mode. K is used for DLAA, Quality and Balanced, M for Performance and L for Ultra Performance. A manual choice is sent to NVIDIA at launch.",
        What::TabStats => "Video memory budget, texture reuse and ray tracing cache.",
        What::TabEngine => "Rendering threads, RAM, disk cache and GPU synchronization.",
        What::TabDisplay => "Display mode, VSync, brightness and headlight shadows.",
        What::TabMemory => "Textures, draw distance and scene detail.",
        What::Res => "How big the picture is. This monitor follows the screen this window is on and picks the largest size the game can open that fits it: 1920 by 1080 on this screen. Move the window to another screen before Play and the next game follows that screen. 1080 to 1440 and 1440 both show 2560 by 1440. 1440 to 4K draws 2560 by 1440 and DLSS enlarges it to 3840 by 2160. 4K shows 3840 by 2160.",
        What::Dlss => "Draws a smaller picture and enlarges it. Quality, Balanced, Performance, Ultra Performance, and DLAA are NVIDIA DLSS. The XeSS steps are Intel XeSS, and on an NVIDIA card they use XeSS's DP4a path. Off draws the full size. Frame generation needs a DLSS step.",
        What::DlssFg => "2x inserts one frame between rendered frames. Higher multipliers can add latency. Off displays only rendered frames and leaves the selected generator unloaded.",
        What::FgType => "Apex Neural Rendering (beta) uses DLSS frame generation inputs. Choose DLAA or DLSS on Picture and 2x to 4x here. Generated frames do not increase native FPS.",
        What::RayTracing => "Traced light, shadows, and reflections on the graphics card. This build always does that. It has no off switch.",
        What::Cap => "The most frames a second the game aims for. 60 matches the game's own speed. Uncapped takes the limit off.",
        What::Console => "Which console the game runs as. Series X is the full game. Series S is the smaller one.",
        What::Tune(i) if OPTS.get(i as usize).is_some_and(|opt| opt.key == "LEILA_SHARPEN") => {
            "Makes the upscaled picture crisper. Off is the normal picture. This build uses 0 to 1. A higher step is sent as 1."
        }
        What::Tune(i) if OPTS.get(i as usize).is_some_and(|opt| opt.key == "LEILA_TEXTURE_QUALITY") => {
            "How sharp streamed textures are. Full is the sharpest. One or two levels down uses less graphics memory and looks softer up close."
        }
        _ => w.help,
    }
}

/// Visible rows pack to the top of the page. Buttons keep their places.
fn rect_of(index: usize, choices: &Choices) -> [i32; 4] {
    let w = &WIDGETS[index];
    // Shown tabs close up from the strip's start when some are left out.
    if w.kind == Kind::Tab && streamer_ui() {
        let x = WIDGETS[..index]
            .iter()
            .filter(|other| other.kind == Kind::Tab && shown(other))
            .fold(TAB_X, |x, other| x + other.at[2] + TAB_GAP);
        return [x, w.at[1], w.at[2], w.at[3]];
    }
    if !streamer_ui() || !matches!(w.kind, Kind::Step | Kind::Switch) {
        return w.at;
    }
    let Scope::Tab(tab) = w.scope else { return w.at };
    if tab == Tab::Game {
        return w.at;
    }
    let n = WIDGETS
        .iter()
        .enumerate()
        .filter(|(i, other)| {
            *i <= index
                && other.scope == Scope::Tab(tab)
                && matches!(other.kind, Kind::Step | Kind::Switch)
                && visible(other, choices)
        })
        .count();
    if n == 0 {
        return w.at;
    }
    // Twelve rows on Lighting. Keep the last one above the status bar.
    if tab == Tab::Light {
        return [w.at[0], row_y(0) + 38 * (n as i32 - 1), w.at[2], 36];
    }
    [w.at[0], row_y((n as i32) - 1), w.at[2], w.at[3]]
}

fn texture_steps(c: &Choices) -> (Vec<String>, usize) {
    let names = ["Full", "1 level down", "2 levels down"].map(str::to_owned).to_vec();
    let at = match c.tune[super::choices::opt_at("LEILA_TEXTURE_QUALITY")] {
        2 => 1,
        3 | 4 => 2,
        _ => 0,
    };
    (names, at)
}

/// The texts a [`Kind::Step`] goes through, and which is shown.
fn values(what: What, c: &Choices) -> (Vec<String>, usize) {
    let fixed = |names: &[&str], at: usize| (names.iter().map(|n| (*n).to_owned()).collect(), at);
    match what {
        What::Res => fixed(&RESOLUTIONS.map(|(_, name)| name), c.res.min(RESOLUTIONS.len() - 1)),
        What::Dlss => fixed(&DLSS_LABELS, c.dlss.min(DLSS_LABELS.len() - 1)),
        What::DlssFg if streamer_ui() && c.streamer_generator() == "fsr" => fixed(&["Off", "2x"], c.dlss_fg.min(1)),
        What::Tune(i) if streamer_ui() && OPTS[i as usize].key == "LEILA_DLSS_PRESET" => {
            let idx = c.tune[i as usize].saturating_sub(1);
            fixed(&["Auto", "K", "J", "M", "L"], idx as usize)
        }
        What::DlssFg if streamer_ui() => fixed(&["Off", "2x", "3x", "4x"], c.dlss_fg.min(3)),
        What::DlssFg => fixed(&FG_LABELS, c.dlss_fg.min(FG_LABELS.len() - 1)),
        What::FgType if streamer_ui() => fixed(&["DLSS", "FSR", "Apex ANR (beta)"], match c.fg_type {
            2 | 3 => 1, APEX => 2, _ => 0,
        }),
        What::FgType => fixed(&FG_TYPE_LABELS, c.fg_type.min(FG_TYPE_LABELS.len() - 1)),
        What::Console => fixed(&["Xbox Series X", "Xbox Series S"], usize::from(c.series_s)),
        What::RayTracing if streamer_ui() => fixed(&["Hardware"], 0),
        What::RayTracing => fixed(
            &["Off", "Hardware", "Software"],
            if c.ray_tracing { 1 } else if c.software_rt { 2 } else { 0 },
        ),
        What::Cap => match CAPS.iter().position(|(v, _)| *v == c.fps) {
            Some(at) => fixed(&CAPS.map(|(_, name)| name), at),
            None => {
                let mut all: Vec<String> = CAPS.iter().map(|(_, n)| (*n).to_owned()).collect();
                all.push(format!("{} fps", c.fps));
                let at = all.len() - 1;
                (all, at)
            }
        }
        What::Tune(i)
            if streamer_ui() && OPTS.get(i as usize).is_some_and(|opt| opt.key == "LEILA_TEXTURE_QUALITY") =>
        {
            texture_steps(c)
        }
        What::Tune(i) => OPTS.get(i as usize).map_or((Vec::new(), 0), |opt| {
            let names: Vec<String> = opt.choices.iter().map(|(_, name)| (*name).to_owned()).collect();
            let at = (c.tune[i as usize] as usize).min(names.len().saturating_sub(1));
            (names, at)
        }),
        _ => (Vec::new(), 0),
    }
}

fn choose(what: What, at: usize, c: &mut Choices) {
    match what {
        What::Res => c.res = at.min(RESOLUTIONS.len() - 1),
        What::Dlss => {
            c.dlss = at.min(DLSS_LABELS.len() - 1);
            if c.dlss == 0 && !streamer_ui() {
                c.dlss_fg = 0;
            }
        }
        What::Tune(i) if streamer_ui() && OPTS[i as usize].key == "LEILA_DLSS_PRESET" => {
            c.tune[i as usize] = if at == 0 { 0 } else { (at + 1).min(5) as u8 };
        }
        What::DlssFg if streamer_ui() => c.dlss_fg = at.min(if c.streamer_generator() == "fsr" { 1 } else { 3 }),
        What::DlssFg => c.dlss_fg = at.min(FG_LABELS.len() - 1),
        What::FgType if streamer_ui() => c.fg_type = match at { 1 => 2, 2 => APEX, _ => 1 },
        What::FgType => c.fg_type = at.min(FG_TYPE_LABELS.len() - 1),
        What::Console => c.series_s = at == 1,
        What::RayTracing if streamer_ui() => {
            c.ray_tracing = true;
            c.software_rt = false;
        }
        What::RayTracing => {
            c.ray_tracing = at == 1;
            c.software_rt = at == 2;
        }
        What::Cap => {
            if let Some((v, _)) = CAPS.get(at) {
                c.fps = (*v).to_owned();
            }
        }
        What::Tune(i)
            if streamer_ui() && OPTS.get(i as usize).is_some_and(|opt| opt.key == "LEILA_TEXTURE_QUALITY") =>
        {
            c.tune[i as usize] = match at {
                1 => 2,
                2 => 3,
                _ => 0,
            };
        }
        What::Tune(i) => {
            if let Some(opt) = OPTS.get(i as usize) {
                c.tune[i as usize] = at.min(opt.choices.len().saturating_sub(1)) as u8;
            }
        }
        _ => {}
    }
}

fn is_on(what: What, c: &Choices) -> bool {
    match what {
        What::Mnk => c.mnk,
        What::Capture => c.mouse_capture,
        What::Ime => c.ime_english,
        What::PoolSmall => c.pool_small,
        What::SkipAsserts => c.skip_asserts,
        What::SkipIntro => c.skip_intro,
        What::Tune(i) => OPTS
            .get(i as usize)
            .and_then(|opt| opt.on)
            .is_some_and(|on| c.tune.get(i as usize).is_some_and(|at| *at == on)),
        _ => false,
    }
}

fn toggle(what: What, c: &mut Choices) {
    let flip = |b: &mut bool| *b = !*b;
    match what {
        What::Mnk => flip(&mut c.mnk),
        What::Capture => flip(&mut c.mouse_capture),
        What::Ime => flip(&mut c.ime_english),
        What::PoolSmall => flip(&mut c.pool_small),
        What::SkipAsserts => flip(&mut c.skip_asserts),
        What::SkipIntro => flip(&mut c.skip_intro),
        What::Tune(i) => {
            let Some(on) = OPTS.get(i as usize).and_then(|opt| opt.on) else { return };
            let Some(slot) = c.tune.get_mut(i as usize) else { return };
            let off = u8::from(on == 0);
            *slot = if *slot == on { off } else { on };
        }
        _ => {}
    }
}

/// Whether it can be used: some need the upscaler, some nothing running
/// (except `Play`, which acts as `CANCEL` while a build/warm progress job runs).
fn usable(what: What, c: &Choices, has_progress: bool) -> bool {
    match what {
        What::DlssFg => c.dlss != 0 && !c.xess(),
        What::FgType => !c.xess(),
        What::Tune(i) if OPTS.get(i as usize).is_some_and(|o| o.key == "LEILA_MENU_S_RES" || o.key == "LEILA_MENU_S_OUT") => {
            c.series_s
        }
        What::Tune(i) if OPTS.get(i as usize).is_some_and(|o| o.key == "LARP_RR") => c.ray_reconstruction_available(),
        What::Tune(i) if OPTS.get(i as usize).is_some_and(|o| o.key == "LARP_FRAME_WARP") => c.frame_warp_requirement().is_none(),
        // DLSS 5 needs DLSS; its settings need DLSS 5; skin needs the mask.
        What::Tune(i) if OPTS.get(i as usize).is_some_and(|o| o.key == "LARP_DLSS5") => c.dlss != 0 && !c.xess(),
        What::Tune(i) if OPTS.get(i as usize).is_some_and(|o| o.key == "LARP_DLSS5_SKIN") => {
            c.dlss5() && c.tune[super::choices::opt_at("LARP_DLSS5_FACES")] != 0
        }
        What::Tune(i) if OPTS.get(i as usize).is_some_and(|o| o.key.starts_with("LARP_DLSS5_")) => c.dlss5(),
        What::Play => !BUSY.load(Ordering::Acquire) || has_progress,
        What::ExportSave | What::ImportSave => !has_progress && !BUSY.load(Ordering::Acquire),
        _ => true,
    }
}

fn cache_summary(health: CacheHealth) -> (String, u32) {
    match health {
        CacheHealth::Checking => ("Checking the shader cache...".into(), SUBTEXT),
        CacheHealth::Cold => ("First Play compiles shaders. That start takes a while.".into(), AMBER),
        CacheHealth::Warm(c) => (format!("Shader cache is on disk ({})", fmt_num(c.shaders_count)), TEAL),
    }
}

fn short_profile_summary(c: &Choices) -> String {
    let mut parts: Vec<String> = Vec::new();
    parts.push(if c.series_s { "SERIES S".into() } else { "SERIES X".into() });
    let res = RESOLUTIONS.get(c.res).map_or("1080 TO 1440", |(_, name)| *name);
    if c.dlss == 0 {
        parts.push(format!("NATIVE {}", res.to_ascii_uppercase()));
    } else if c.xess() {
        let label = DLSS_LABELS.get(c.dlss).copied().unwrap_or("XeSS");
        parts.push(label.to_ascii_uppercase());
        parts.push(res.to_ascii_uppercase());
        parts.push("FG OFF".into());
    } else {
        let label = DLSS_LABELS.get(c.dlss).copied().unwrap_or("DLSS");
        parts.push(format!("DLSS {}", label.to_ascii_uppercase()));
        parts.push(res.to_ascii_uppercase());
        let fg = if streamer_ui() { c.streamer_framegen() } else { FG_LABELS.get(c.dlss_fg).copied().unwrap_or("Off") };
        parts.push(if c.apex_active() {
            format!("APEX {}", fg.to_ascii_uppercase())
        } else if c.dlss_fg == 0 {
            "FG OFF".into()
        } else if streamer_ui() && c.streamer_generator() == "fsr" {
            "FSR 2X".into()
        } else {
            format!("FG {}", fg.to_ascii_uppercase())
        });
        if c.dlss5() {
            parts.push("DLSS 5".into());
        }
    }
    let (caps, cap_i) = values(What::Cap, c);
    if let Some(cap) = caps.get(cap_i) {
        parts.push(cap.to_ascii_uppercase());
    }
    parts.push(if c.ray_tracing {
        "HW RT".into()
    } else if c.software_rt {
        "SW RT".into()
    } else {
        "RT OFF".into()
    });
    parts.join("  \u{00b7}  ")
}

/// The shapes and text of one painting pass.
struct Canvas {
    graphics: *mut GpGraphics,
}

impl Canvas {
    fn path(&self, at: [i32; 4], radius: i32, f: impl FnOnce(*mut GpPath)) {
        let [x, y, w, h] = at.map(|v| px(v) as f32);
        let r = (px(radius) as f32).min(w / 2.0).min(h / 2.0);
        let mut path = null_mut();
        // SAFETY: a path of ours, closed, used and released.
        unsafe {
            GdipCreatePath(FillModeAlternate, &mut path);
            if r <= 0.5 {
                let rect = RectF { X: x, Y: y, Width: w, Height: h };
                GdipAddPathRectangle(path, rect.X, rect.Y, rect.Width, rect.Height);
            } else {
                let d = r * 2.0;
                GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
                GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
                GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
                GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
                GdipClosePathFigure(path);
            }
            f(path);
            GdipDeletePath(path);
        }
    }

    fn fill_rect_argb(&self, at: [i32; 4], argb: u32) {
        let [x, y, w, h] = at.map(|v| px(v) as f32);
        let mut brush = null_mut();
        // SAFETY: a brush of ours on a live canvas.
        unsafe {
            GdipCreateSolidFill(argb, &mut brush);
            GdipFillRectangle(self.graphics, brush.cast(), x, y, w, h);
            GdipDeleteBrush(brush.cast());
        }
    }

    fn round_argb(&self, at: [i32; 4], radius: i32, argb: u32) {
        self.path(at, radius, |path| {
            let mut brush = null_mut();
            // SAFETY: a brush of ours on a live canvas.
            unsafe {
                GdipCreateSolidFill(argb, &mut brush);
                GdipFillPath(self.graphics, brush.cast(), path);
                GdipDeleteBrush(brush.cast());
            }
        });
    }

    fn stroke_round_argb(&self, at: [i32; 4], radius: i32, width: f32, argb: u32) {
        self.path(at, radius, |path| {
            let mut pen = null_mut();
            // SAFETY: a pen of ours on a live canvas.
            unsafe {
                GdipCreatePen1(argb, width * DPI.load(Ordering::Relaxed) as f32 / 96.0, UnitPixel, &mut pen);
                GdipDrawPath(self.graphics, pen, path);
                GdipDeletePen(pen);
            }
        });
    }

    fn line_argb(&self, x1: i32, y1: i32, x2: i32, y2: i32, width: f32, argb: u32) {
        let mut pen = null_mut();
        // SAFETY: a pen of ours on a live canvas.
        unsafe {
            GdipCreatePen1(argb, width * DPI.load(Ordering::Relaxed) as f32 / 96.0, UnitPixel, &mut pen);
            GdipDrawLine(self.graphics, pen, px(x1) as f32, px(y1) as f32, px(x2) as f32, px(y2) as f32);
            GdipDeletePen(pen);
        }
    }

    fn gradient_h_argb(&self, at: [i32; 4], radius: i32, left: u32, right: u32) {
        self.path(at, radius, |path| {
            let [x, y, w, _] = at.map(|v| px(v) as f32);
            let (from, to) = (PointF { X: x - 0.5, Y: y }, PointF { X: x + w + 0.5, Y: y });
            let mut brush = null_mut();
            // SAFETY: a brush of ours on a live canvas.
            unsafe {
                GdipCreateLineBrush(&from, &to, left, right, WrapModeTileFlipXY, &mut brush);
                GdipFillPath(self.graphics, brush.cast(), path);
                GdipDeleteBrush(brush.cast());
            }
        });
    }

    fn gradient_v_argb(&self, at: [i32; 4], top: u32, bottom: u32) {
        let [x, y, w, h] = at.map(|v| px(v) as f32);
        let (from, to) = (PointF { X: x, Y: y - 0.5 }, PointF { X: x, Y: y + h + 0.5 });
        let mut brush = null_mut();
        // SAFETY: a brush of ours on a live canvas.
        unsafe {
            GdipCreateLineBrush(&from, &to, top, bottom, WrapModeTileFlipXY, &mut brush);
            GdipFillRectangle(self.graphics, brush.cast(), x, y, w, h);
            GdipDeleteBrush(brush.cast());
        }
    }

    fn gradient_diag_argb(&self, at: [i32; 4], tl: u32, br: u32) {
        let [x, y, w, h] = at.map(|v| px(v) as f32);
        let (from, to) = (PointF { X: x, Y: y }, PointF { X: x + w, Y: y + h });
        let mut brush = null_mut();
        // SAFETY: a brush of ours on a live canvas.
        unsafe {
            GdipCreateLineBrush(&from, &to, tl, br, WrapModeTileFlipXY, &mut brush);
            GdipFillRectangle(self.graphics, brush.cast(), x, y, w, h);
            GdipDeleteBrush(brush.cast());
        }
    }

    /// Signature GTA VI 4-stop white-to-lavender horizontal highlight bar.
    fn selection_bar(&self, at: [i32; 4]) {
        let [x, y, w, h] = at.map(|v| px(v) as f32);
        let (from, to) = (PointF { X: x - 0.5, Y: y }, PointF { X: x + w + 0.5, Y: y });
        let stops: [u32; 4] = [0xfcffffff, 0xf8ffffff, 0xa8eee0f2, 0x7cdec6e4];
        let pos: [f32; 4] = [0.0, 0.56, 0.78, 1.0];
        let mut brush = null_mut();
        // SAFETY: valid 4-stop preset blend on a live GDI+ linear gradient brush.
        unsafe {
            GdipCreateLineBrush(&from, &to, stops[0], stops[3], WrapModeTileFlipXY, &mut brush);
            GdipSetLinePresetBlend(brush, stops.as_ptr(), pos.as_ptr(), stops.len() as i32);
            GdipFillRectangle(self.graphics, brush.cast(), x, y, w, h);
            GdipDeleteBrush(brush.cast());
        }
        self.stroke_round_argb(at, 0, 1.0, 0x70ffffff);
    }

    /// Soft radial dusk-plum backdrop glow behind the centered logo on Home.
    fn radial_glow(&self, cx: f32, cy: f32, rx: f32, ry: f32, center_argb: u32) {
        let k = DPI.load(Ordering::Relaxed) as f32 / 96.0;
        let (cx, cy, rx, ry) = (cx * k, cy * k, rx * k, ry * k);
        let mut path = null_mut();
        let mut brush = null_mut();
        // SAFETY: path + path-gradient brush created, drawn, and deleted here.
        unsafe {
            GdipCreatePath(FillModeAlternate, &mut path);
            GdipAddPathEllipse(path, cx - rx, cy - ry, rx * 2.0, ry * 2.0);
            if GdipCreatePathGradientFromPath(path, &mut brush) == Ok && !brush.is_null() {
                GdipSetPathGradientCenterColor(brush, center_argb);
                let surround = [0x00180e28u32];
                let mut count = 1i32;
                GdipSetPathGradientSurroundColorsWithCount(brush, surround.as_ptr(), &mut count);
                GdipFillPath(self.graphics, brush.cast(), path);
                GdipDeleteBrush(brush.cast());
            }
            GdipDeletePath(path);
        }
    }

    fn circle_argb(&self, cx: i32, cy: i32, r: i32, argb: u32) {
        let (cx, cy, r) = (px(cx) as f32, px(cy) as f32, px(r) as f32);
        let mut brush = null_mut();
        // SAFETY: a brush of ours on a live canvas.
        unsafe {
            GdipCreateSolidFill(argb, &mut brush);
            GdipFillEllipse(self.graphics, brush.cast(), cx - r, cy - r, r * 2.0, r * 2.0);
            GdipDeleteBrush(brush.cast());
        }
    }

    fn triangle_argb(&self, pts: [(f32, f32); 3], argb: u32) {
        let scale = DPI.load(Ordering::Relaxed) as f32 / 96.0;
        let poly = pts.map(|(x, y)| PointF { X: x * scale, Y: y * scale });
        let mut brush = null_mut();
        // SAFETY: 3-point polygon on a live canvas.
        unsafe {
            GdipCreateSolidFill(argb, &mut brush);
            GdipFillPolygon(self.graphics, brush.cast(), poly.as_ptr(), 3, FillModeAlternate);
            GdipDeleteBrush(brush.cast());
        }
    }

    /// Draws the paw mark clipped to a circle so the square plum field becomes a badge.
    fn image_disc(&self, bitmap: usize, at: [i32; 4]) {
        if bitmap == 0 {
            return;
        }
        let [x, y, w, h] = at.map(|v| px(v) as f32);
        // SAFETY: a clip path of ours, drawn, then the clip is cleared.
        unsafe {
            let mut path = null_mut();
            GdipCreatePath(FillModeAlternate, &mut path);
            GdipAddPathEllipse(path, x, y, w, h);
            GdipSetClipPath(self.graphics, path, CombineModeReplace);
            GdipDrawImageRectI(
                self.graphics,
                bitmap as *mut GpImage,
                x.round() as i32,
                y.round() as i32,
                w.round() as i32,
                h.round() as i32,
            );
            GdipResetClip(self.graphics);
            GdipDeletePath(path);
        }
    }

    fn wordmark(&self, text: &str, at: [i32; 4], size: i32, top: u32, bottom: u32) {
        let [x, y, w, h] = at.map(|v| px(v) as f32);
        let scale = DPI.load(Ordering::Relaxed) as f32 / 96.0;
        let mut path = null_mut();
        let mut family = null_mut();
        let mut format = null_mut();
        let mut brush = null_mut();
        let mut pen = null_mut();
        let label = wide(text);
        // SAFETY: all GDI+ objects belong to this draw and are released below.
        unsafe {
            GdipCreatePath(FillModeAlternate, &mut path);
            GdipCreateFontFamilyFromName(wide("Segoe UI").as_ptr(), null_mut(), &mut family);
            GdipCreateStringFormat(0, 0, &mut format);
            GdipSetStringFormatAlign(format, StringAlignmentCenter);
            GdipSetStringFormatLineAlign(format, StringAlignmentCenter);
            GdipAddPathString(path, label.as_ptr(), (label.len() - 1) as i32, family,
                FontStyleBold, px(size) as f32, &RectF { X: x, Y: y, Width: w, Height: h }, format);
            GdipCreatePen1(0xff20182e, 4.0 * scale, UnitPixel, &mut pen);
            GdipSetPenLineJoin(pen, LineJoinRound);
            GdipDrawPath(self.graphics, pen, path);
            GdipSetPenColor(pen, 0xfff5b8ad);
            GdipSetPenWidth(pen, 0.75 * scale);
            GdipDrawPath(self.graphics, pen, path);
            GdipCreateLineBrush(&PointF { X: x, Y: y + h * 0.25 },
                &PointF { X: x, Y: y + h * 0.85 }, top, bottom, WrapModeTileFlipXY, &mut brush);
            GdipFillPath(self.graphics, brush.cast(), path);
            GdipDeleteBrush(brush.cast());
            GdipDeletePen(pen);
            GdipDeleteStringFormat(format);
            GdipDeleteFontFamily(family);
            GdipDeletePath(path);
        }
    }

    fn image(&self, bitmap: usize, at: [i32; 4]) {
        if bitmap == 0 {
            return;
        }
        let [x, y, w, h] = at.map(px);
        // SAFETY: valid process-lifetime GpBitmap drawn onto a live GpGraphics.
        unsafe {
            GdipDrawImageRectI(self.graphics, bitmap as *mut GpImage, x, y, w, h);
        }
    }

    fn text(&self, text: &str, at: [i32; 4], size: i32, weight: i32, rgb: u32, format: DRAW_TEXT_FORMAT) {
        let [x, y, w, h] = at.map(|v| px(v) as f32);
        let mut family = null_mut();
        let mut font = null_mut();
        let mut brush = null_mut();
        let mut layout = null_mut();
        let label = wide(text);
        let face = if weight >= 600 && weight < 700 { "Segoe UI Semibold" } else { "Segoe UI" };
        // Grayscale antialiasing stays clean on the translucent, double-buffered surface.
        unsafe {
            GdipSetTextRenderingHint(self.graphics, TextRenderingHintAntiAliasGridFit);
            GdipCreateFontFamilyFromName(wide(face).as_ptr(), null_mut(), &mut family);
            GdipCreateFont(family, px(size) as f32, if weight >= 700 { FontStyleBold } else { FontStyleRegular }, UnitPixel, &mut font);
            GdipCreateSolidFill(0xff00_0000 | rgb, &mut brush);
            GdipCreateStringFormat(if format & DT_SINGLELINE != 0 { StringFormatFlagsNoWrap } else { 0 }, 0, &mut layout);
            GdipSetStringFormatAlign(layout, if format & DT_CENTER != 0 { StringAlignmentCenter } else if format & DT_RIGHT != 0 { StringAlignmentFar } else { StringAlignmentNear });
            GdipSetStringFormatLineAlign(layout, if format & DT_VCENTER != 0 { StringAlignmentCenter } else { StringAlignmentNear });
            if format & DT_END_ELLIPSIS != 0 { GdipSetStringFormatTrimming(layout, StringTrimmingEllipsisCharacter); }
            GdipDrawString(self.graphics, label.as_ptr(), (label.len() - 1) as i32, font,
                &RectF { X: x, Y: y, Width: w, Height: h }, layout, brush.cast());
            GdipDeleteStringFormat(layout);
            GdipDeleteBrush(brush.cast());
            GdipDeleteFont(font);
            GdipDeleteFontFamily(family);
        }
    }
}

const LINE: DRAW_TEXT_FORMAT = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS;

fn tab_of(what: What) -> Option<Tab> {
    match what {
        What::TabHome => Some(Tab::Home),
        What::TabPicture => Some(Tab::Picture),
        What::TabDlss5 => Some(Tab::Dlss5),
        What::TabLight => Some(Tab::Light),
        What::TabMemory => Some(Tab::Memory),
        What::TabFrames => Some(Tab::Frames),
        What::TabDisplay => Some(Tab::Display),
        What::TabStats => Some(Tab::Stats),
        What::TabControls => Some(Tab::Controls),
        What::TabEngine => Some(Tab::Engine),
        What::TabGame => Some(Tab::Game),
        _ => None,
    }
}

fn draw_top_bar(c: &Canvas, s: &State, a: &Assets) {
    c.fill_rect_argb([0, 0, WIDTH, TOP_H], TOP_BAR_ARGB);
    c.line_argb(0, TOP_H, WIDTH, TOP_H, 1.0, HAIRLINE_ARGB);

    c.image_disc(a.logo, [14, 10, 32, 32]);
    c.text("Stitch K9 Launcher", [54, 12, 188, 28], 14, 700, INK, LINE);

    // Top-bar widgets (GTA VI tab strip and window controls).
    for (n, w) in WIDGETS.iter().enumerate() {
        if !shown(w) || w.scope != Scope::Global || w.at[1] >= TOP_H {
            continue;
        }
        let hot = s.hot == Some(n);
        match w.kind {
            Kind::Tab => {
                let at = rect_of(n, &s.choices);
                let selected = tab_of(w.what) == Some(s.tab);
                if selected {
                    c.round_argb(at, 2, 0xffffffff);
                    c.text(label_of(w), at, 12, 700, INK_DARK, LINE | DT_CENTER);
                } else {
                    c.fill_rect_argb(at, if hot { 0x34ffffff } else { 0x16ffffff });
                    c.text(label_of(w), at, 12, 600, if hot { 0xffffff } else { SUBTEXT }, LINE | DT_CENTER);
                }
            }
            Kind::WinBtn => {
                let bg = if !hot {
                    0x00000000
                } else if w.what == What::Close {
                    0xe800_0000 | CLOSE_HOT
                } else {
                    0x28ffffff
                };
                if bg != 0 {
                    c.round_argb(w.at, 3, bg);
                }
                c.text(w.label, w.at, 13, 600, if hot { 0xffffff } else { SUBTEXT }, LINE | DT_CENTER);
            }
            _ => {}
        }
    }
}

/// Home's paw badge, and its two wordmarks above the profile pill at y 456.
const HOME_MARK: i32 = 220;
const HOME_MX: i32 = (WIDTH - HOME_MARK) / 2;
const HOME_MY: i32 = 92;
const HOME_LOGO_AT: [i32; 4] = [HOME_MX, HOME_MY, HOME_MARK, HOME_MARK];
const HOME_TITLE_AT: [i32; 4] = [HOME_MX - 90, HOME_MY + HOME_MARK + 4, HOME_MARK + 180, 52];
const HOME_SUBTITLE_AT: [i32; 4] = [HOME_MX - 70, HOME_MY + HOME_MARK + 56, HOME_MARK + 140, 32];

fn draw_home(c: &Canvas, s: &State, a: &Assets) {
    home_vignettes(c, 1.0);
    home_glow(c, 1.0, 1.0);
    c.image_disc(a.logo, HOME_LOGO_AT);
    home_title(c);
    home_subtitle(c);
    home_pill(c, s);
}

/// Subtle top and bottom atmospheric dusk-plum vignettes so chrome and dock
/// blend smoothly; `strength` 1 is the page's own.
fn home_vignettes(c: &Canvas, strength: f32) {
    c.gradient_v_argb([0, TOP_H, WIDTH, 68], fade(0x62140c20, strength), 0x00140c20);
    c.gradient_v_argb([0, BOTTOM_Y - 96, WIDTH, 96], 0x00140c20, fade(0x94140c20, strength));
}

/// The rose glow behind the paw, `size` and `strength` 1 being the page's own.
fn home_glow(c: &Canvas, size: f32, strength: f32) {
    let rx = (HOME_MARK / 2 + 36) as f32 * size;
    let ry = (HOME_MARK / 2 + 28) as f32 * size;
    c.radial_glow((WIDTH / 2) as f32, (HOME_MY + HOME_MARK / 2) as f32, rx, ry, fade(0x55ff2f86, strength));
}

fn home_title(c: &Canvas) {
    c.wordmark("STITCH", HOME_TITLE_AT, 46, 0xffff8ec4, 0xffff8a3d);
}

fn home_subtitle(c: &Canvas) {
    c.wordmark("K9 LAUNCHER", HOME_SUBTITLE_AT, 20, 0xff7ef6ef, 0xffffb0c8);
}

fn home_pill(c: &Canvas, s: &State) {
    // Sleek floating launch-profile pill below the logo.
    if let Some((n, pill)) = WIDGETS.iter().enumerate().find(|(_, w)| w.what == What::HomeSummary) {
        let hot = s.hot == Some(n);
        let missing_exe = !Path::new(&s.choices.exe).is_file();
        let bg = if hot { 0xdc241638 } else { 0xc6180f28 };
        let border = if missing_exe {
            0x9000_0000 | AMBER
        } else if hot {
            0xa800_0000 | ROSE
        } else {
            BORDER_CRISP_ARGB
        };
        c.round_argb(pill.at, 4, bg);
        c.stroke_round_argb(pill.at, 4, 1.0, border);
        // Thin signature rose or amber accent bar on the left edge of the pill.
        c.fill_rect_argb(
            [pill.at[0] + 1, pill.at[1] + 5, 3, pill.at[3] - 10],
            0xff00_0000 | if missing_exe { AMBER } else { ROSE_BRIGHT },
        );
        let text = if missing_exe {
            "SELECT GAME_SCARLETT_MASTER.EXE TO PLAY  \u{00b7}  CLICK TO BROWSE".to_owned()
        } else {
            short_profile_summary(&s.choices)
        };
        c.text(&text, [pill.at[0] + 14, pill.at[1], pill.at[2] - 28, pill.at[3]], 12, 600, if missing_exe { AMBER } else { INK }, LINE | DT_CENTER);
    }
}

/// `argb` with its alpha times `k` (0 to 1, more for a brighter glow).
fn fade(argb: u32, k: f32) -> u32 {
    let alpha = ((argb >> 24) as f32 * k).round().clamp(0.0, 255.0) as u32;
    alpha << 24 | argb & 0x00ff_ffff
}

fn draw_inspector(c: &Canvas, s: &State, active_idx: Option<usize>) {
    // Vertical GTA VI divider rule between left list and right inspector.
    c.line_argb(708, TOP_H + 22, 708, BOTTOM_Y - 24, 1.0, HAIRLINE_ARGB);

    let x = 734;
    let w = WIDTH - x - 42;
    let y = TOP_H + 24;

    let Some(wgt) = active_idx.and_then(|i| WIDGETS.get(i)) else {
        return;
    };

    // Uppercase setting heading + signature fading rose-pink rule (exact match to GTA VI Settings).
    c.text(&label_of(wgt).to_ascii_uppercase(), [x, y, w, 26], 16, 700, INK, LINE);
    c.gradient_h_argb([x, y + 30, w, 2], 0, 0xff00_0000 | ROSE_TOGGLE, ROSE_TOGGLE);

    // Description body.
    c.text(help_of(wgt), [x, y + 44, w, 120], 13, 400, SUBTEXT, DT_WORDBREAK);

    // Contextual metadata block underneath a subtle hairline.
    let my = y + 178;
    c.line_argb(x, my, x + w, my, 1.0, HAIRLINE_ARGB);

    let mut meta: Vec<(&str, String, u32)> = Vec::new();
    match wgt.what {
        What::Tune(i) if OPTS.get(i as usize).is_some_and(|opt| opt.key == "LARP_FRAME_WARP") => {
            if let Some(reason) = s.choices.frame_warp_requirement() {
                meta.push(("Needs", reason.into(), AMBER));
            }
            if !super::frame_warp_runtime(&super::choices::engine_path()) {
                meta.push(("Missing", "reflex2\\nvngx_latewarp.dll".into(), AMBER));
            }
        }
        What::Tune(i) if OPTS.get(i as usize).is_some_and(|opt| opt.key == "LARP_RR") => {
            if !s.choices.ray_tracing {
                meta.push(("Needs", "Hardware ray tracing".into(), AMBER));
            } else if s.choices.dlss == 0 || s.choices.xess() {
                meta.push(("Needs", "Select DLSS on Picture".into(), AMBER));
            }
        }
        What::DlssFg if s.choices.xess() => {
            meta.push(("Needs", "A DLSS step. XeSS leaves this off".into(), AMBER));
        }
        What::DlssFg if s.choices.dlss == 0 => {
            meta.push(("Needs", "Turn NVIDIA DLSS on first".into(), AMBER));
        }
        What::Tune(i) if streamer_ui() && OPTS[i as usize].key == "LEILA_DLSS_PRESET" => {
            meta.push(("Requested model", s.choices.streamer_preset().into(), TEAL));
        }
        What::DlssFg | What::FgType if streamer_ui() => {
            let c = &s.choices;
            let mode = c.streamer_framegen();
            let name = if c.apex_active() { "Apex" } else if c.streamer_generator() == "fsr" { "FSR" } else { "DLSS" };
            let request = if mode == "off" { "Off".into() } else { format!("{name} {mode}") };
            meta.push(("Next launch", request, TEAL));
        }
        What::Cap if streamer_ui() => {
            if let std::result::Result::Ok(fps) = s.choices.fps.parse::<u32>() && (1..1000).contains(&fps) {
                meta.push(("Frame budget", format!("{:.2} ms", 1000.0 / f64::from(fps)), TEAL));
            }
            meta.push(("Frame generation", s.choices.streamer_framegen().into(), SUBTEXT));
        }
        What::Cap => {
            meta.push(("60", "Matches the game's own speed".into(), TEAL));
            meta.push(("Uncapped", "Opening may change screen speed".into(), AMBER));
        }
        What::RayTracing if streamer_ui() => {
            meta.push(("Light", "Always on, on the graphics card".into(), TEAL));
            meta.push(("Off", "This build has no off switch".into(), DIM));
        }
        What::RayTracing => {
            let (look, glass, col) = if s.choices.ray_tracing {
                ("Uses the graphics card", "Clearer glass", TEAL)
            } else if s.choices.software_rt {
                ("Very slow", "Ordinary glass", AMBER)
            } else {
                ("Simpler light, no traced rays", "Ordinary glass", DIM)
            };
            meta.push(("Light", look.into(), col));
            meta.push(("Glass", glass.into(), SUBTEXT));
        }
        What::SkipIntro => {
            meta.push(("Opening", "The startup movie is skipped".into(), TEAL));
            meta.push(("Stories", "Scenes later in the game still play".into(), SUBTEXT));
        }
        What::ExportSave | What::ImportSave => {
            meta.push(("When", "Before you play".into(), TEAL));
        }
        What::Browse | What::ToolsLogs => {
            let found = Path::new(&s.choices.exe).is_file();
            meta.push(("Game file", if found { "Found".into() } else { "Not chosen yet".into() }, if found { TEAL } else { AMBER }));
            let (sh_lbl, sh_col) = cache_summary(s.cache);
            meta.push(("Setup", sh_lbl, sh_col));
        }
        What::Tune(i) if OPTS.get(i as usize).is_some_and(|opt| {
            opt.key == "LEILA_MENU_S_RES" || opt.key == "LEILA_MENU_S_OUT"
        }) && !s.choices.series_s =>
        {
            meta.push(("Waits", "Choose Series S on Console first".into(), AMBER));
        }
        _ => {}
    }

    if wgt.kind == Kind::Step {
        let (all, at) = values(wgt.what, &s.choices);
        if let Some(cur) = all.get(at) {
            meta.push(("Now", cur.clone(), INK));
        }
    } else if wgt.kind == Kind::Switch {
        let on = is_on(wgt.what, &s.choices);
        meta.push(("Now", if on { "On".into() } else { "Off".into() }, if on { ROSE } else { DIM }));
    }

    let mut ry = my + 14;
    for (k, v, col) in meta {
        c.text(k, [x, ry, 130, 22], 11, 600, DIM, LINE);
        c.text(&v, [x + 130, ry, w - 130, 22], 12, 600, col, LINE | DT_RIGHT);
        ry += 26;
    }

    // Compact hint footer in the inspector, tailored per tab.
    let footer_hint = match s.tab {
        Tab::Home => "",
        Tab::Game => "Enter launches the game  \u{00b7}  Esc returns Home.",
        _ => "Click a row to toggle or step. Right-click a stepper to step back.",
    };
    c.text(footer_hint, [x, BOTTOM_Y - 56, w, 34], 11, 400, FAINT, DT_WORDBREAK);
}

fn draw_settings_stage(c: &Canvas, s: &State) {
    // Translucent dusk violet-to-plum GTA VI glass wash over the waterfront art.
    c.gradient_diag_argb([0, TOP_H, WIDTH, BOTTOM_Y - TOP_H], SHELL_TOP_ARGB, SHELL_BOT_ARGB);

    // Section heading. The game tab also frames the path field.
    match s.tab {
        Tab::Game => {
            c.text("GAME EXECUTABLE", [42, 64, 640, 22], 13, 700, INK, LINE);
            c.round_argb([42, 106, 518, 40], 3, 0xff00_0000 | FIELD_RGB);
            c.stroke_round_argb([42, 106, 518, 40], 3, 1.0, BORDER_CRISP_ARGB);
        }
        Tab::Home => return,
        other => c.text(other.title(), [42, 64, 640, 22], 13, 700, INK, LINE),
    }

    // Determine which widget is highlighted (hovered tab widget, else remembered selection).
    let active_idx = s
        .hot
        .filter(|&i| WIDGETS[i].scope == Scope::Tab(s.tab) && visible(&WIDGETS[i], &s.choices))
        .or_else(|| s.selected.filter(|&i| WIDGETS[i].scope == Scope::Tab(s.tab) && visible(&WIDGETS[i], &s.choices)))
        .or_else(|| first_inspectable(s.tab, &s.choices));

    let has_progress = s.progress.is_some();
    for (n, w) in WIDGETS.iter().enumerate() {
        if w.scope != Scope::Tab(s.tab) || !visible(w, &s.choices) {
            continue;
        }
        let on = usable(w.what, &s.choices, has_progress);
        let highlighted = active_idx == Some(n);
        let hot = on && s.hot == Some(n);
        let at = rect_of(n, &s.choices);
        let [x, y, wide, h] = at;

        match w.kind {
            Kind::Step => {
                if highlighted {
                    c.selection_bar(at);
                } else {
                    c.line_argb(x, y + h, x + wide, y + h, 1.0, HAIRLINE_ARGB);
                }
                let label_col = if !on {
                    if highlighted { 0x6c5e78 } else { FAINT }
                } else if highlighted {
                    INK_DARK
                } else {
                    INK
                };
                c.text(label_of(w), [x + 12, y, 210, h], 14, if highlighted { 600 } else { 400 }, label_col, LINE);

                let (all, at) = values(w.what, &s.choices);
                let value = all.get(at).map_or("", String::as_str);
                let count = format!("{} / {}", at + 1, all.len().max(1));

                let val_col = if !on {
                    if highlighted { 0x6c5e78 } else { FAINT }
                } else if highlighted {
                    INK_DARK
                } else {
                    INK
                };
                let idx_col = if highlighted { 0x4b3b5a } else { DIM };
                c.text(value, [x + 216, y, wide - 318, h], 13, 600, val_col, LINE | DT_RIGHT);
                c.text(&count, [x + wide - 96, y, 42, h], 12, 400, idx_col, LINE | DT_RIGHT);
                c.text("\u{2039}", [x + wide - 48, y - 2, 20, h], 19, 600, val_col, LINE | DT_CENTER);
                c.text("\u{203a}", [x + wide - 26, y - 2, 20, h], 19, 600, val_col, LINE | DT_CENTER);
            }
            Kind::Switch => {
                if highlighted {
                    c.selection_bar(at);
                } else {
                    c.line_argb(x, y + h, x + wide, y + h, 1.0, HAIRLINE_ARGB);
                }
                let set = is_on(w.what, &s.choices);
                let label_col = if !on {
                    if highlighted { 0x6c5e78 } else { FAINT }
                } else if highlighted {
                    INK_DARK
                } else {
                    INK
                };
                c.text(label_of(w), [x + 12, y, wide - 80, h], 14, if highlighted { 600 } else { 400 }, label_col, LINE);

                // Authentic GTA VI pill toggle (rose-pink track when ON, translucent track when OFF).
                let track = [x + wide - 48, y + (h - 18) / 2, 36, 18];
                let track_fill = if set && on {
                    0xff00_0000 | ROSE_TOGGLE
                } else if highlighted {
                    0x583c2648
                } else {
                    0x2effffff
                };
                let track_border = if set && on {
                    0x902e1426
                } else if highlighted {
                    0x902e1c38
                } else {
                    0x70ffffff
                };
                c.round_argb(track, 9, track_fill);
                c.stroke_round_argb(track, 9, 1.0, track_border);
                let knob_cx = if set { track[0] + track[2] - 9 } else { track[0] + 9 };
                c.circle_argb(knob_cx, track[1] + 9, 6, if on { 0xffffffff } else { 0xff8b7ca1 });
            }
            Kind::Button => {
                let needs_action = false;
                let (fill, border, fg) = if !on {
                    (0x14ffffff, HAIRLINE_SOFT_ARGB, FAINT)
                } else if hot {
                    (0xffffffff, 0xffffffff, INK_DARK)
                } else if needs_action {
                    (0x2800_0000 | AMBER, 0xaa00_0000 | AMBER, AMBER)
                } else {
                    (0x1effffff, BORDER_CRISP_ARGB, INK)
                };
                c.round_argb(at, 3, fill);
                c.stroke_round_argb(at, 3, 1.0, border);
                c.text(w.label, at, 12, 700, fg, LINE | DT_CENTER);
            }
            _ => {}
        }
    }

    draw_inspector(c, s, active_idx);
}

fn draw_bottom_bar(c: &Canvas, s: &State) {
    c.fill_rect_argb([0, BOTTOM_Y, WIDTH, BOTTOM_H], BOTTOM_BAR_ARGB);
    c.line_argb(0, BOTTOM_Y, WIDTH, BOTTOM_Y, 1.0, HAIRLINE_ARGB);
    // Subtle GTA VI rose-pink shimmer accent fading across the left half of the dock edge.
    c.gradient_h_argb([0, BOTTOM_Y + 1, 460, 2], 0, 0x9000_0000 | ROSE_TOGGLE, ROSE_TOGGLE);

    // Left: live system & launcher status strip (status headline + compact status chips + telemetry line).
    let exe_ok = Path::new(&s.choices.exe).is_file();
    let busy = BUSY.load(Ordering::Acquire);
    let is_error = s.status.starts_with("Ended with") || s.status.starts_with("Not started");
    let (dot_col, state_label, state_col) = if busy {
        (ROSE_BRIGHT, "WORKING", ROSE_BRIGHT)
    } else if !exe_ok {
        (AMBER, "GAME MISSING", AMBER)
    } else if is_error {
        (AMBER, "LAST RUN ERROR", AMBER)
    } else {
        (TEAL, "READY TO PLAY", INK)
    };

    if let Some((n, area)) = WIDGETS.iter().enumerate().find(|(_, w)| w.what == What::StatusArea) {
        if let Some(p) = &s.progress {
            // Live embedded progress bar for shader translation & pipeline warming.
            let x = area.at[0] + 6;
            let w = area.at[2] - 16;
            let row1_y = area.at[1] + 2;
            c.circle_argb(x + 4, row1_y + 10, 4, 0xff00_0000 | ROSE_BRIGHT);
            let heading = if p.steps > 1 {
                format!("STEP {}/{}  \u{00b7}  {}", p.step, p.steps, p.title.to_ascii_uppercase())
            } else {
                p.title.to_ascii_uppercase()
            };
            c.text(&heading, [x + 16, row1_y, w - 116, 20], 12, 700, INK, LINE);
            let pct_text = if p.total > 0 {
                format!("{}%", (p.done.min(p.total) * 100) / p.total)
            } else {
                "WORKING".to_owned()
            };
            let pct_col = if p.total > 0 && p.done >= p.total { TEAL } else { ROSE_BRIGHT };
            c.text(&pct_text, [x + w - 96, row1_y, 96, 20], 12, 700, pct_col, LINE | DT_RIGHT);

            let bar = [x, area.at[1] + 27, w, 10];
            c.round_argb(bar, 5, 0x24ffffff);
            c.stroke_round_argb(bar, 5, 1.0, 0x40ffffff);
            let fill_w = if p.total > 0 {
                let ratio = p.done.min(p.total) as f64 / p.total as f64;
                ((w as f64) * ratio).round() as i32
            } else {
                (w / 4).max(40)
            };
            if fill_w > 0 {
                let fill = [bar[0], bar[1], fill_w.clamp(10, w), bar[3]];
                if p.total > 0 && p.done >= p.total {
                    c.round_argb(fill, 5, 0xff00_0000 | TEAL);
                } else {
                    c.gradient_h_argb(fill, 5, 0xff00_0000 | ROSE_BRIGHT, 0xff00_0000 | ORANGE);
                }
            }
            c.text(&p.detail, [x, area.at[1] + 42, w, 20], 12, 400, SUBTEXT, LINE);
        } else {
            let hot = s.hot == Some(n);
            if hot {
                c.round_argb(area.at, 4, 0x14ffffff);
            }
            let row1_y = area.at[1] + 5;
            c.circle_argb(area.at[0] + 10, row1_y + 11, 4, 0xff00_0000 | dot_col);
            c.text(state_label, [area.at[0] + 22, row1_y, 122, 22], 12, 700, state_col, LINE);

            // Compact status badges along row 1.
            let mut cx = area.at[0] + 148;
            let cache_badge = match s.cache {
                CacheHealth::Checking => ("CHECKING...", SUBTEXT, 86),
                CacheHealth::Cold => ("FIRST PLAY", AMBER, 86),
                CacheHealth::Warm(_) => ("CACHE READY", TEAL, 96),
            };
            let badges: [(&str, u32, i32); 3] = [
                cache_badge,
                if s.choices.ray_tracing {
                    ("HW RT", TEAL, 64)
                } else if s.choices.software_rt {
                    ("SW RT", AMBER, 64)
                } else {
                    ("RT OFF", DIM, 64)
                },
                if s.choices.dlss == 0 {
                    ("DLSS OFF", FAINT, 76)
                } else if s.choices.xess() {
                    ("XESS", TEAL, 56)
                } else {
                    ("DLSS", ROSE, 56)
                },
            ];
            for (label, col, bw) in badges {
                let chip = [cx, row1_y + 1, bw, 20];
                c.round_argb(chip, 3, 0x2200_0000 | col);
                c.stroke_round_argb(chip, 3, 1.0, 0x5500_0000 | col);
                c.text(label, chip, 10, 700, col, LINE | DT_CENTER);
                cx += bw + 8;
            }

            // Row 2: hover help, active job / post-run message, cache alert, or live telemetry.
            let has_live_msg = !s.status.is_empty()
                && s.status != "Ready."
                && !s.status.starts_with("Choose the game");
            let hovered_help = s
                .hot
                .map(|idx| &WIDGETS[idx])
                .filter(|w| w.what != What::StatusArea && (w.scope == Scope::Global || s.tab == Tab::Home))
                .map(help_of);

            let (detail, detail_col): (String, u32) = if let Some(help) = hovered_help {
                (help.to_owned(), DIM)
            } else if busy {
                (s.status.clone(), ROSE)
            } else if is_error {
                (s.status.clone(), AMBER)
            } else if has_live_msg {
                (s.status.clone(), TEAL)
            } else if !exe_ok {
                (format!("Click here to locate {TITLE} and enable launch."), AMBER)
            } else if matches!(s.cache, CacheHealth::Cold) {
                let (msg, col) = cache_summary(s.cache);
                (format!("{msg}  \u{00b7}  Click here to open Game & Tools"), col)
            } else {
                let overrides = extra(&s.choices.extra).len();
                let mut parts = vec!["Stitch K9 Launcher".to_owned(), "Game settings are on the tabs".to_owned()];
                if overrides > 0 {
                    parts.push(format!("{overrides} override{}", if overrides == 1 { "" } else { "s" }));
                } else {
                    parts.push("Game binary verified".to_owned());
                }
                (parts.join("  \u{00b7}  "), SUBTEXT)
            };
            c.text(&detail, [area.at[0] + 6, area.at[1] + 34, area.at[2] - 12, 22], 12, 400, detail_col, LINE);
        }
    }

    // Far-right hero PLAY button (or CANCEL while a build/warm job runs).
    if let Some((n, w)) = WIDGETS.iter().enumerate().find(|(_, w)| w.what == What::Play) {
        let has_progress = s.progress.is_some();
        let on = usable(w.what, &s.choices, has_progress);
        let hot = on && s.hot == Some(n);
        if has_progress {
            let (fill, border, fg) = if hot {
                (0xff00_0000 | CLOSE_HOT, 0xffffffff, INK)
            } else {
                (0x3000_0000 | CLOSE_HOT, 0xcc00_0000 | ROSE_BRIGHT, ROSE_BRIGHT)
            };
            c.round_argb(w.at, 4, fill);
            c.stroke_round_argb(w.at, 4, 1.0, border);
            c.text("CANCEL", w.at, 17, 700, fg, LINE | DT_CENTER);
        } else if on {
            let (l, r) = if hot { (ROSE_HOT, ORANGE_HOT) } else { (ROSE_BRIGHT, ORANGE) };
            c.gradient_h_argb(w.at, 4, 0xff00_0000 | l, 0xff00_0000 | r);
            c.stroke_round_argb(w.at, 4, 1.0, if hot { 0x90ffffff } else { 0x44ffffff });
            // Crisp vector play triangle.
            let tx = w.at[0] as f32 + 72.0;
            let ty = w.at[1] as f32 + (w.at[3] as f32) * 0.5;
            c.triangle_argb([(tx, ty - 7.5), (tx, ty + 7.5), (tx + 12.5, ty)], 0xff00_0000 | INK_DARK);
            c.text("PLAY", [w.at[0] + 20, w.at[1], w.at[2] - 20, w.at[3]], 19, 700, INK_DARK, LINE | DT_CENTER);
        } else {
            c.round_argb(w.at, 4, 0xff2b1f3f);
            c.stroke_round_argb(w.at, 4, 1.0, HAIRLINE_ARGB);
            c.text("BUSY...", w.at, 17, 700, FAINT, LINE | DT_CENTER);
        }
    }
}

fn draw(c: &Canvas, s: &State) {
    let a = assets();
    // Full-bleed Vice City sunset waterfront illustration.
    if a.background != 0 {
        c.image(a.background, [0, 0, WIDTH, HEIGHT]);
    } else {
        c.fill_rect_argb([0, 0, WIDTH, HEIGHT], 0xff00_0000 | NIGHT_RGB);
    }

    match s.tab {
        Tab::Home => draw_home(c, s, a),
        _ => draw_settings_stage(c, s),
    }

    draw_top_bar(c, s, a);
    draw_bottom_bar(c, s);

    // Subtle crisp outer border around the frameless window.
    c.stroke_round_argb([0, 0, WIDTH - 1, HEIGHT - 1], 0, 1.0, 0x38ffffff);
}

fn paint(window: HWND) {
    let mut p = PAINTSTRUCT::default();
    // SAFETY: one off-screen painting of our window, blitted once to prevent flicker.
    unsafe {
        let dc = BeginPaint(window, &mut p);
        let (w, h) = (px(WIDTH), px(HEIGHT));
        let memory = CreateCompatibleDC(dc);
        // GDI+ draws straight into the bits of a 32-bit DIB, in its own
        // premultiplied format: no conversion for each shape, as a GDI+
        // canvas over a device bitmap needs. One blit shows it.
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = null_mut();
        let bitmap = CreateDIBSection(memory, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let old = SelectObject(memory, bitmap);
        let mut image = null_mut();
        let mut graphics = null_mut();
        if !bits.is_null()
            && GdipCreateBitmapFromScan0(w, h, w * 4, PIXEL_FORMAT_32BPP_PARGB, bits.cast(), &mut image) == Ok
            && GdipGetImageGraphicsContext(image.cast(), &mut graphics) == Ok
        {
            GdipGraphicsClear(graphics, 0xff00_0000 | NIGHT_RGB);
            GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
            GdipSetPixelOffsetMode(graphics, PixelOffsetModeHighQuality);
            GdipSetInterpolationMode(graphics, InterpolationModeHighQualityBicubic);
            let canvas = Canvas { graphics };
            with(|s| {
                if !intro::frame(&canvas, s, bits.cast(), (w * h) as usize) {
                    draw(&canvas, s);
                }
            });
            GdipDeleteGraphics(graphics);
        }
        if !image.is_null() {
            GdipDisposeImage(image.cast());
        }
        BitBlt(dc, 0, 0, w, h, memory, 0, 0, SRCCOPY);
        SelectObject(memory, old);
        DeleteObject(bitmap);
        DeleteDC(memory);
        EndPaint(window, &p);
    }
}

fn again(window: HWND) {
    // SAFETY: our window.
    unsafe { InvalidateRect(window, null(), 0) };
}

fn sync_edits(window: HWND, tab: Tab) {
    // SAFETY: the path field is shown only on Game.
    unsafe {
        let exe = GetDlgItem(window, EXE);
        if !exe.is_null() {
            ShowWindow(exe, if tab == Tab::Game { SW_SHOW } else { SW_HIDE });
        }
    }
}

fn switch_tab(window: HWND, tab: Tab) {
    let changed = with(|s| {
        if s.tab == tab {
            return false;
        }
        s.tab = tab;
        s.hot = None;
        s.selected = first_inspectable(tab, &s.choices);
        true
    })
    .unwrap_or(false);
    if changed {
        sync_edits(window, tab);
        // SAFETY: return focus to main window so Q/E/Enter/Esc keep working cleanly.
        unsafe { SetFocus(window) };
        again(window);
    }
}

fn text(window: HWND, id: i32) -> String {
    let mut buffer = vec![0u16; 4096];
    // SAFETY: a control of our window, and the buffer's length.
    let n = unsafe { GetWindowTextW(GetDlgItem(window, id), buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..n.max(0) as usize])
}

fn set_text(window: HWND, id: i32, text: &str) {
    // SAFETY: a control of our window, a NUL-terminated text.
    unsafe { SetWindowTextW(GetDlgItem(window, id), wide(text).as_ptr()) };
}

pub(super) fn status(window: HWND, text: &str) {
    with(|s| s.status = text.to_owned());
    again(window);
}

pub(super) fn progress(window: HWND, p: Option<Progress>) {
    with(|s| s.progress = p);
    again(window);
}

pub(super) fn cache_updated(window: HWND, health: CacheHealth) {
    with(|s| s.cache = health);
    again(window);
}

fn refresh_cache(window: HWND) {
    with(|s| s.cache = CacheHealth::Checking);
    again(window);
    probe_cache(window, chosen(window));
}

pub(super) fn say(window: HWND, text: &str) {
    // SAFETY: NUL-terminated texts.
    unsafe { MessageBoxW(window, wide(text).as_ptr(), wide("Stitch K9 Launcher").as_ptr(), MB_OK | MB_ICONWARNING) };
}

pub(super) fn hide(window: HWND) {
    // SAFETY: our window.
    unsafe { ShowWindow(window, SW_HIDE) };
}

pub(super) fn done(window: HWND, code: u32, job: Job) {
    // SAFETY: a message to our window (gone: not delivered).
    unsafe { PostMessageW(window, DONE, code as WPARAM, job as LPARAM) };
}

/// What the window shows, with what is typed in.
fn chosen(window: HWND) -> Choices {
    let exe = text(window, EXE);
    with(|s| {
        s.choices.exe = exe.trim().trim_matches('"').to_owned();
        s.choices.clone()
    })
    .unwrap_or_default()
}

fn show(window: HWND, c: Choices) {
    set_text(window, EXE, &c.exe);
    with(|s| s.choices = c);
    again(window);
}

fn picked_path(file: &[u16]) -> Option<PathBuf> {
    let n = file.iter().position(|&c| c == 0).unwrap_or(0);
    if n == 0 {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(&file[..n])))
}

fn export_save(window: HWND) {
    let mut file = vec![0u16; 1024];
    let preset = wide("stitch-k9-save.zip");
    let n = preset.len().min(file.len());
    file[..n].copy_from_slice(&preset[..n]);
    let filter = wide("Save file\0*.zip\0");
    let title = wide("Export save");
    let ext = wide("zip");
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: window,
        lpstrFilter: filter.as_ptr(),
        lpstrFile: file.as_mut_ptr(),
        nMaxFile: file.len() as u32,
        lpstrTitle: title.as_ptr(),
        lpstrDefExt: ext.as_ptr(),
        Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if unsafe { GetSaveFileNameW(&mut dialog) } == 0 {
        return;
    }
    let Some(path) = picked_path(&file) else { return };
    match super::saves::export_to(&path) {
        Result::Ok(()) => say(window, "Save copied. Picture settings stay in this launcher. You can import that file before you play."),
        Result::Err(err) => say(window, &err),
    }
}

fn import_save(window: HWND) {
    let mut file = vec![0u16; 1024];
    let filter = wide("Save file\0*.zip\0");
    let title = wide("Import save");
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: window,
        lpstrFilter: filter.as_ptr(),
        lpstrFile: file.as_mut_ptr(),
        nMaxFile: file.len() as u32,
        lpstrTitle: title.as_ptr(),
        Flags: OFN_FILEMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if unsafe { GetOpenFileNameW(&mut dialog) } == 0 {
        return;
    }
    let Some(path) = picked_path(&file) else { return };
    let confirm = unsafe {
        MessageBoxW(
            window,
            wide("This replaces the current save. The one that is there now is kept as a backup. Continue?").as_ptr(),
            wide("Stitch K9 Launcher").as_ptr(),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        )
    };
    if confirm != IDYES {
        return;
    }
    match super::saves::import_from(&path) {
        Result::Ok(()) => say(window, "Save imported. It will be there the next time you play."),
        Result::Err(err) => say(window, &err),
    }
}

fn browse(window: HWND) {
    let mut file = vec![0u16; 1024];
    let filter = wide(&format!("The game ({TITLE})\0{TITLE}\0Programs\0*.exe\0"));
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: window,
        lpstrFilter: filter.as_ptr(),
        lpstrFile: file.as_mut_ptr(),
        nMaxFile: file.len() as u32,
        Flags: OFN_FILEMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    // SAFETY: a filled description whose buffers outlive the call.
    if unsafe { GetOpenFileNameW(&mut dialog) } != 0 {
        let n = file.iter().position(|&c| c == 0).unwrap_or(0);
        let picked = String::from_utf16_lossy(&file[..n]);
        set_text(window, EXE, &picked);
        with(|s| {
            s.choices.exe = picked;
            if s.status.starts_with("Choose the game") {
                s.status = "Ready.".to_owned();
            }
        });
        again(window);
    }
}

/// The visible widget at `(x, y)` (96-DPI logical coordinates) for `tab`.
fn under(tab: Tab, x: i32, y: i32, choices: &Choices) -> Option<usize> {
    WIDGETS.iter().enumerate().position(|(n, w)| {
        if !visible(w, choices) || !(w.scope == Scope::Global || w.scope == Scope::Tab(tab)) {
            return false;
        }
        let at = rect_of(n, choices);
        (at[0]..at[0] + at[2]).contains(&x) && (at[1]..at[1] + at[3]).contains(&y)
    })
}

fn pressed(window: HWND, n: usize, x: i32, back: bool) {
    let w = &WIDGETS[n];
    if !with(|s| usable(w.what, &s.choices, s.progress.is_some())).unwrap_or(false) {
        return;
    }
    match w.kind {
        Kind::Tab => {
            if let Some(tab) = tab_of(w.what) {
                switch_tab(window, tab);
            }
            return;
        }
        Kind::WinBtn => {
            // SAFETY: our own window.
            unsafe {
                match w.what {
                    What::Minimize => {
                        ShowWindow(window, SW_MINIMIZE);
                    }
                    What::Close => {
                        PostMessageW(window, WM_CLOSE, 0, 0);
                    }
                    _ => {}
                }
            }
            return;
        }
        Kind::HomePill => {
            let missing = with(|s| !Path::new(&s.choices.exe).is_file()).unwrap_or(false);
            if missing {
                browse(window);
            } else {
                switch_tab(window, Tab::Picture);
            }
            return;
        }
        Kind::BottomLink => {
            if with(|s| s.progress.is_some()).unwrap_or(false) {
                return;
            }
            let missing = with(|s| !Path::new(&s.choices.exe).is_file()).unwrap_or(false);
            if missing {
                browse(window);
            } else {
                switch_tab(window, Tab::Game);
            }
            return;
        }
        Kind::Step => {
            // Clicking the left arrow (`Ã¢â‚¬Â¹`) steps back; clicking the right arrow (`Ã¢â‚¬Âº`) or value steps forward.
            let at = w.at;
            let left_arrow = x >= at[0] + at[2] - 50 && x < at[0] + at[2] - 26;
            let back = back || left_arrow;
            with(|s| {
                s.selected = Some(n);
                let (all, at) = values(w.what, &s.choices);
                let len = all.len().max(1);
                choose(w.what, if back { (at + len - 1) % len } else { (at + 1) % len }, &mut s.choices);
            });
        }
        Kind::Switch => {
            with(|s| {
                s.selected = Some(n);
                toggle(w.what, &mut s.choices);
            });
            let _ = w;
        }
        Kind::Button => act(window, w.what),
    }
    again(window);
}

fn act(window: HWND, what: What) {
    let jobs = match what {
        What::Browse => return browse(window),
        What::Defaults => {
            let exe = chosen(window).exe;
            show(window, Choices { exe, ..Choices::default() });
            refresh_cache(window);
            return;
        }
        What::Bindings => {
            if let Some(local) = std::env::var_os("LOCALAPPDATA") {
                let file = Path::new(&local).join("leila-engine").join("bindings.ini");
                if file.is_file() {
                    let _ = std::process::Command::new("notepad.exe").arg(&file).spawn();
                } else {
                    say(window, "Key bindings are written on the first Play with mouse and keyboard on. That file is not there yet.");
                }
            }
            return;
        }
        What::ToolsLogs => {
            if let Some(local) = std::env::var_os("LOCALAPPDATA") {
                let logs = Path::new(&local).join("leila-engine").join("logs");
                let _ = std::fs::create_dir_all(&logs);
                let _ = std::process::Command::new("explorer.exe").arg(logs).spawn();
            }
            return;
        }
        What::ExportSave => return export_save(window),
        What::ImportSave => return import_save(window),
        What::Play if with(|s| s.progress.is_some()).unwrap_or(false) => {
            cancel();
            status(window, "Cancelling...");
            return;
        }
        What::Play => vec![Job::Play],
        _ => return,
    };
    let c = chosen(window);
    if !Path::new(&c.exe).is_file() {
        return say(window, &format!("Choose the game's {TITLE} first (or put this program into its folder)."));
    }
    if let Err(e) = keep(&c) {
        say(window, &format!("The settings could not be saved: {e:#}"));
    }
    start(window, jobs, c);
}

unsafe extern "system" fn procedure(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let place = || {
        let dpi = DPI.load(Ordering::Relaxed) as i32;
        let [x, y] = [l & 0xffff, l >> 16 & 0xffff].map(|v| i32::from(v as u16 as i16) * 96 / dpi);
        (x, y)
    };
    if intro::running()
        && matches!(message, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_KEYDOWN | WM_SYSKEYDOWN)
    {
        intro::finish(window);
        return 0;
    }
    match message {
        WM_PAINT => {
            paint(window);
            0
        }
        WM_TIMER if w == intro::TIMER => {
            intro::tick(window);
            0
        }
        WM_ERASEBKGND => 1,
        WM_MOUSEMOVE => {
            let (x, y) = place();
            let now = with(|s| under(s.tab, x, y, &s.choices)).flatten();
            let changed = with(|s| {
                let prev = std::mem::replace(&mut s.hot, now);
                if let Some(i) = now
                    && WIDGETS[i].scope == Scope::Tab(s.tab)
                    && matches!(WIDGETS[i].kind, Kind::Step | Kind::Switch | Kind::Button)
                {
                    s.selected = Some(i);
                }
                prev != now
            })
            .unwrap_or(false);
            if changed {
                again(window);
            }
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: window,
                dwHoverTime: 0,
            };
            // SAFETY: a filled description of our window.
            unsafe { TrackMouseEvent(&mut track) };
            0
        }
        MOUSE_LEAVE => {
            with(|s| s.hot = None);
            again(window);
            0
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN => {
            let (x, y) = place();
            // SAFETY: our window.
            unsafe { SetFocus(window) };
            let hit = with(|s| under(s.tab, x, y, &s.choices)).flatten();
            if let Some(n) = hit {
                let back = message == WM_RBUTTONDOWN;
                if !back || WIDGETS[n].kind == Kind::Step {
                    pressed(window, n, x, back);
                }
            } else if message == WM_LBUTTONDOWN && y < TOP_H {
                // Drag the frameless launcher by any empty region of the top bar.
                // SAFETY: standard Win32 title-bar drag initiation for our window.
                unsafe {
                    ReleaseCapture();
                    SendMessageW(window, WM_NCLBUTTONDOWN, HTCAPTION as WPARAM, 0);
                }
            }
            0
        }
        WM_SETCURSOR if (l & 0xffff) as u32 == HTCLIENT => {
            if w as HWND != window {
                // SAFETY: let child EDIT controls keep their I-beam cursor.
                return unsafe { DefWindowProcW(window, message, w, l) };
            }
            let mut at = POINT::default();
            // SAFETY: pointer position in our window's client space.
            let hand = unsafe {
                GetCursorPos(&mut at);
                ScreenToClient(window, &mut at);
                let dpi = DPI.load(Ordering::Relaxed) as i32;
                let (cx, cy) = (at.x * 96 / dpi, at.y * 96 / dpi);
                with(|s| {
                    under(s.tab, cx, cy, &s.choices).is_some_and(|n| {
                        let w = &WIDGETS[n];
                        if w.what == What::StatusArea && s.progress.is_some() {
                            return false;
                        }
                        usable(w.what, &s.choices, s.progress.is_some())
                    })
                })
                .unwrap_or(false)
            };
            // SAFETY: a standard system cursor.
            unsafe { SetCursor(LoadCursorW(null_mut(), if hand { IDC_HAND } else { IDC_ARROW })) };
            1
        }
        WM_CTLCOLOREDIT => {
            static BRUSH: OnceLock<usize> = OnceLock::new();
            // SAFETY: the edit's own device context; a brush for the process's life.
            unsafe {
                SetTextColor(w as HDC, colour(INK));
                SetBkColor(w as HDC, colour(FIELD_RGB));
                *BRUSH.get_or_init(|| CreateSolidBrush(colour(FIELD_RGB)) as usize) as LRESULT
            }
        }
        WM_COMMAND if (w >> 16) as u32 == EN_CHANGE => {
            // Keep bottom bar status live as the user edits the game path.
            let id = (w & 0xffff) as i32;
            if id == EXE {
                let exe = text(window, EXE);
                with(|s| s.choices.exe = exe.trim().trim_matches('"').to_owned());
                again(window);
            }
            0
        }
        WM_KEYDOWN if w == usize::from(VK_RETURN) => {
            if !BUSY.load(Ordering::Acquire) {
                act(window, What::Play);
            }
            0
        }
        WM_KEYDOWN if w == usize::from(VK_ESCAPE) => {
            let on_home = with(|s| s.tab == Tab::Home).unwrap_or(true);
            if on_home {
                // SAFETY: a message to our window.
                unsafe { PostMessageW(window, WM_CLOSE, 0, 0) };
            } else {
                switch_tab(window, Tab::Home);
            }
            0
        }
        WM_KEYDOWN if w == usize::from(b'Q') || w == usize::from(b'E') => {
            if let Some(cur) = with(|s| s.tab) {
                switch_tab(window, step_tab(cur, w != usize::from(b'Q')));
            }
            0
        }
        DONE => {
            let (code, play) = (w as u32, l == Job::Play as LPARAM);
            show(window, kept());
            refresh_cache(window);
            // SAFETY: our window.
            unsafe {
                ShowWindow(window, SW_SHOW);
                SetForegroundWindow(window);
            }
            match code {
                0 => status(window, if play { "The game has ended." } else { "Done." }),
                CANCELLED_CODE => status(window, "Cancelled."),
                u32::MAX => status(window, "Not started."),
                _ => status(window, &format!("Ended with {code:#010X}. Check logs: launcher-output.txt and the newest play log.")),
            }
            0
        }
        WM_CLOSE => {
            if BUSY.load(Ordering::Acquire) {
                let msg = if with(|s| s.progress.is_some()).unwrap_or(false) {
                    "A shader or pipeline build is running. Click CANCEL first, or wait for it to finish."
                } else {
                    "Wait until what is running has ended (or close its window)."
                };
                say(window, msg);
                return 0;
            }
            let _ = keep(&chosen(window));
            // SAFETY: our window.
            unsafe { DestroyWindow(window) };
            0
        }
        WM_DESTROY => {
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            0
        }
        // SAFETY: as the system called us.
        _ => unsafe { DefWindowProcW(window, message, w, l) },
    }
}

/// The editable field (shown only on the tab that owns it).
fn edits(window: HWND) {
    for (id, [x, y, w, h], size, hint) in [
        (EXE, [54, 117, 494, 18], 14, "game_scarlett_master.exe"),
    ] {
        // SAFETY: a control in our window, with a font for the process's life.
        unsafe {
            let edit = CreateWindowExW(
                0,
                wide("EDIT").as_ptr(),
                wide("").as_ptr(),
                WS_CHILD | WS_TABSTOP | ES_AUTOHSCROLL as u32,
                px(x),
                px(y),
                px(w),
                px(h),
                window,
                id as usize as _,
                GetModuleHandleW(null()),
                null(),
            );
            let font = CreateFontW(-px(size), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, wide("Segoe UI").as_ptr());
            SendMessageW(edit, WM_SETFONT, font as usize, 1);
            SendMessageW(edit, EM_SETCUEBANNER, 1, wide(hint).as_ptr() as isize);
            EnableWindow(edit, 1);
        }
    }
}

/// The launcher window's class: also how a second start finds the first.
const CLASS: &str = "K9LauncherWindow";

/// The mutex that keeps the launcher to one at a time in this Windows session.
const ONE_LAUNCHER: &str = "Local\\StitchK9Launcher.OneAtATime";

/// The one-launcher mutex, held while this launcher runs (Windows lets go of
/// it when the process ends, however it ends).
struct OneLauncher(HANDLE);

impl Drop for OneLauncher {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the mutex handle `first_launcher` made, closed once.
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// Whether this is the only launcher running: the mutex `name`, made here, if
/// no other launcher holds it. If one does, `None`, and its window is brought
/// forward (restored if minimised) unless it is hidden while the game runs.
/// A launcher that cannot make the mutex at all still opens, holding nothing.
fn first_launcher(name: &str) -> Option<OneLauncher> {
    let name = wide(name);
    // SAFETY: a NUL-terminated name, default security, not taken (only its
    // existence matters); the last error is read straight after the call.
    let (handle, existed) = unsafe {
        let handle = CreateMutexW(null(), 0, name.as_ptr());
        (handle, GetLastError() == ERROR_ALREADY_EXISTS)
    };
    let one = OneLauncher(handle);
    if !existed {
        return Some(one);
    }
    let class = wide(CLASS);
    // SAFETY: the other launcher's top-level window, if it has made it yet;
    // these calls do nothing to a window that closes meanwhile.
    unsafe {
        let open = FindWindowW(class.as_ptr(), null());
        if !open.is_null() && IsWindowVisible(open) != 0 {
            if IsIconic(open) != 0 {
                ShowWindow(open, SW_RESTORE);
            }
            SetForegroundWindow(open);
        }
    }
    None
}

/// Shows the launcher until it is closed. Only one runs at a time: a second
/// start brings the open one forward ([`first_launcher`]) and ends.
pub(super) fn run() -> Result<()> {
    let Some(_one) = first_launcher(ONE_LAUNCHER) else {
        return Result::Ok(());
    };
    let mut processes = [0u32; 4];
    let mut token = 0;
    let startup = GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
    // SAFETY: a buffer of that length. Started from Explorer the console is
    // ours alone, and not needed. GDI+ for the life of the process.
    unsafe {
        if GetConsoleProcessList(processes.as_mut_ptr(), processes.len() as u32) == 1 {
            FreeConsole();
        }
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
        DPI.store(GetDpiForSystem().max(96), Ordering::Relaxed);
        anyhow::ensure!(GdiplusStartup(&mut token, &startup, null_mut()) == Ok, "GDI+ could not be started");
    }
    let first = kept();
    let ready = if first.exe.is_empty() { "Choose the game's executable to begin." } else { "Ready." };
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(State {
        choices: first.clone(),
        tab: Tab::Home,
        hot: None,
        selected: None,
        status: ready.to_owned(),
        cache: CacheHealth::Checking,
        progress: None,
    });
    let class = wide(CLASS);
    // SAFETY: a window class and frameless launcher window; messages are handled on this thread.
    unsafe {
        let instance = GetModuleHandleW(null());
        let description = WNDCLASSW {
            style: CS_DBLCLKS | CS_DROPSHADOW,
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        anyhow::ensure!(RegisterClassW(&description) != 0, "the launcher's window class was refused");
        let style = WS_POPUP | WS_MINIMIZEBOX | WS_SYSMENU | WS_CLIPCHILDREN;
        let (w, h) = (px(WIDTH), px(HEIGHT));
        let x = (GetSystemMetrics(SM_CXSCREEN) - w) / 2;
        let y = (GetSystemMetrics(SM_CYSCREEN) - h) / 2;
        let name = wide("Stitch K9 Launcher");
        let opening = intro::wanted();
        let ex = if opening { WS_EX_LAYERED } else { 0 };
        let window =
            CreateWindowExW(ex, class.as_ptr(), name.as_ptr(), style, x, y, w, h, null_mut(), null_mut(), instance, null());
        anyhow::ensure!(!window.is_null(), "the launcher's window could not be made");
        let icon = paw_icon();
        if !icon.is_null() {
            SendMessageW(window, WM_SETICON, ICON_BIG as usize, icon as isize);
            SendMessageW(window, WM_SETICON, ICON_SMALL as usize, icon as isize);
            SetClassLongPtrW(window, GCLP_HICON, icon as isize);
            SetClassLongPtrW(window, GCLP_HICONSM, icon as isize);
        }
        // Windows 11 rounded corners + dark dusk-plum border.
        let corner_round = 2i32; // DWMWCP_ROUND
        let border = colour(0x4a2968);
        DwmSetWindowAttribute(window, 33, (&raw const corner_round).cast(), 4);
        DwmSetWindowAttribute(window, 34, (&raw const border).cast(), 4);
        edits(window);
        sync_edits(window, Tab::Home);
        show(window, first);
        refresh_cache(window);
        if opening {
            intro::begin(window);
        }
        ShowWindow(window, SW_SHOW);
        let mut message = MSG::default();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            // Return and Escape in a text field go to the window; Q/E stay free for typing.
            if message.message == WM_KEYDOWN
                && message.hwnd != window
                && (message.wParam == usize::from(VK_RETURN) || message.wParam == usize::from(VK_ESCAPE))
            {
                SendMessageW(window, WM_KEYDOWN, message.wParam, message.lParam);
                continue;
            }
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    Result::Ok(())
}

static PAW_ICON: AtomicUsize = AtomicUsize::new(0);

fn paw_icon() -> HICON {
    let existing = PAW_ICON.load(Ordering::Relaxed);
    if existing != 0 {
        return existing as HICON;
    }
    let bmp = assets().logo as *mut GpBitmap;
    if bmp.is_null() {
        return null_mut();
    }
    let mut icon: HICON = null_mut();
    // SAFETY: the decoded paw bitmap lives for the process, and the icon is kept.
    unsafe {
        if GdipCreateHICONFromBitmap(bmp, &mut icon) == Ok && !icon.is_null() {
            PAW_ICON.store(icon as usize, Ordering::Relaxed);
            icon
        } else {
            null_mut()
        }
    }
}

/// Replaces a visible engine name in the game window's title until `stop`.
/// The engine writes "Leila | 60 FPS | 16.7 MS" about once a second. A name-change
/// hook rewrites that as soon as it lands, so the old name does not stay on screen.
/// The paw is not sent from here: an icon handle belongs to this process, and the
/// engine loads `paw.ico` itself.
pub(super) fn brand_until(stop: &AtomicBool) {
    // SAFETY: an out-of-context hook. Events are queued to this thread; it pumps them below.
    let hook = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_NAMECHANGE,
            EVENT_OBJECT_NAMECHANGE,
            null_mut(),
            Some(on_name),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    while !stop.load(Ordering::Relaxed) {
        brand_process();
        // SAFETY: this thread has no window. The wait wakes when a name change is queued.
        unsafe {
            let _ = MsgWaitForMultipleObjects(0, null(), 0, 40, QS_ALLINPUT);
            let mut message = MSG::default();
            while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
    if !hook.is_null() {
        // SAFETY: the hook installed above, if the call succeeded.
        unsafe { UnhookWinEvent(hook) };
    }
}

fn brand_process() {
    // SAFETY: top-level windows, for as long as the game is running.
    unsafe { EnumWindows(Some(brand_enum), 0) };
}

unsafe extern "system" fn on_name(
    _: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _: u32,
    _: u32,
) {
    if event != EVENT_OBJECT_NAMECHANGE || id_object != 0 || id_child != 0 {
        return;
    }
    brand_hwnd(hwnd);
}

unsafe extern "system" fn brand_enum(hwnd: HWND, _: LPARAM) -> i32 {
    brand_hwnd(hwnd);
    1
}

fn brand_hwnd(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 {
        return;
    }
    let title = String::from_utf16_lossy(&buf[..n as usize]);
    let Some(next) = retitle(&title) else { return };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid == 0 || !is_game_process(pid) {
        return;
    }
    unsafe { SetWindowTextW(hwnd, wide(&next).as_ptr()) };
}

fn is_game_process(pid: u32) -> bool {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(handle);
        if ok == 0 || len == 0 {
            return false;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        let name = path.rsplit(['\\', '/']).next().unwrap_or("");
        name.eq_ignore_ascii_case("darner.exe") || name.eq_ignore_ascii_case("game_scarlett_master.exe")
    }
}

fn skip_version(rest: &str) -> &str {
    let trimmed = rest.trim_start();
    let had_mark = trimmed.starts_with(['v', 'V']);
    let body = trimmed.strip_prefix('v').or_else(|| trimmed.strip_prefix('V')).unwrap_or(trimmed);
    // No version token. Keep the space and whatever follows (" | 60 FPS | 16.7 MS").
    // A bare number is a frame rate ("larp 60 fps"), not a version.
    if !body.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return rest;
    }
    let end = body.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(body.len());
    if !had_mark && !body[..end].contains('.') {
        return rest;
    }
    body[end..].trim_start()
}

/// The game's own caption is "Americas". Drop that word and a following bar.
fn without_americas(title: &str) -> &str {
    let rest = title.trim_start();
    if rest.len() < "americas".len() || !rest[.."americas".len()].eq_ignore_ascii_case("americas") {
        return title;
    }
    let after = &rest["americas".len()..];
    if after.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) {
        return title;
    }
    let after = after.trim_start();
    after.strip_prefix('|').map(str::trim_start).unwrap_or(after)
}

fn retitle(title: &str) -> Option<String> {
    let body = without_americas(title);
    const BRANDS: [&str; 5] = ["revictory", "victory", "leila", "darner", "larp"];
    let lower = body.to_ascii_lowercase();
    if !BRANDS.iter().any(|brand| lower.contains(brand)) {
        if body == title {
            return None;
        }
        let next = if body.is_empty() {
            "Stitch K9 Launcher".to_string()
        } else {
            body.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        return if next.eq_ignore_ascii_case(title) { None } else { Some(next) };
    }
    let mut next = String::new();
    let mut i = 0;
    while i < body.len() {
        let rest = &lower[i..];
        if let Some(brand) = BRANDS.iter().copied().find(|brand| rest.starts_with(brand)) {
            let trimmed = next.trim_end();
            next.truncate(trimmed.len());
            if !next.is_empty() {
                next.push(' ');
            }
            if !next.trim_end().ends_with("Stitch K9 Launcher") {
                next.push_str("Stitch K9 Launcher");
            }
            i += brand.len();
            i = body.len() - skip_version(&body[i..]).len();
        } else {
            let ch = body[i..].chars().next().unwrap();
            next.push(ch);
            i += ch.len_utf8();
        }
    }
    let next = next.split_whitespace().collect::<Vec<_>>().join(" ");
    if next.eq_ignore_ascii_case(title) { None } else { Some(next) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_launcher_is_refused_until_the_first_ends() {
        let name = format!("Local\\StitchK9Launcher.Test.{}", std::process::id());
        let first = first_launcher(&name).expect("the first launcher runs");
        assert!(first_launcher(&name).is_none(), "a second launcher must not open");
        assert!(first_launcher(&name).is_none(), "nor a third");
        drop(first);
        assert!(first_launcher(&name).is_some(), "once the first ends, a new one opens");
    }

    #[test]
    fn other_launcher_names_become_stitch() {
        assert_eq!(retitle("Leila").as_deref(), Some("Stitch K9 Launcher"));
        assert_eq!(retitle("Americas | Leila v2.0.0").as_deref(), Some("Stitch K9 Launcher"));
        assert_eq!(retitle("Americas | Darner v2026.12.03.02").as_deref(), Some("Stitch K9 Launcher"));
        assert_eq!(retitle("Americas").as_deref(), Some("Stitch K9 Launcher"));
        assert_eq!(retitle("AmericasExtra"), None);
        assert_eq!(retitle("ReVIctory").as_deref(), Some("Stitch K9 Launcher"));
        assert_eq!(retitle("Stitch K9 Launcher"), None);
        assert_eq!(
            retitle("Leila | 60 FPS | 16.7 MS").as_deref(),
            Some("Stitch K9 Launcher | 60 FPS | 16.7 MS")
        );
        assert_eq!(
            retitle("Americas | larp 60 fps 16.7 ms/frame 1200 draws/frame").as_deref(),
            Some("Stitch K9 Launcher 60 fps 16.7 ms/frame 1200 draws/frame")
        );
        assert_eq!(retitle("Stitch K9 Launcher | 60 FPS | 16.7 MS"), None);
    }

    #[test]
    fn nothing_lies_over_anything_else_or_outside() {
        for tab in Tab::ALL {
            let visible: Vec<(usize, &Widget)> = WIDGETS
                .iter()
                .enumerate()
                .filter(|(_, w)| (w.scope == Scope::Global || w.scope == Scope::Tab(tab)) && shown(w))
                .collect();
            for (pos, &(n, a)) in visible.iter().enumerate() {
                let [x, y, w, h] = a.at;
                assert!(x >= 0 && y >= 0 && x + w <= WIDTH && y + h <= HEIGHT, "{tab:?} {:?}", a.what);
                for &(_, b) in &visible[pos + 1..] {
                    let apart = x + w <= b.at[0]
                        || b.at[0] + b.at[2] <= x
                        || y + h <= b.at[1]
                        || b.at[1] + b.at[3] <= y;
                    assert!(apart, "{tab:?}: {:?} and {:?}", a.what, b.what);
                }
                assert_eq!(under(tab, x + w / 2, y + h / 2, &Choices::default()), Some(n), "{tab:?} {:?}", a.what);
            }
        }
    }

    #[test]
    fn every_visible_setting_fits_and_receives_its_own_click() {
        STREAMER_TEST.set(true);
        for dlss in [0, 1, 5, 6] {
            for dlss_fg in [0, 1, 3] {
                let mut c = Choices { dlss, dlss_fg, ..Choices::default() };
                c.tune[super::super::choices::opt_at("LARP_DLSS5")] = 1;
                c.tune[super::super::choices::opt_at("LARP_DLSS5_FACES")] = 1;
                for tab in Tab::ALL {
                    for (i, w) in WIDGETS.iter().enumerate() {
                        if w.scope != Scope::Tab(tab) || !matches!(w.kind, Kind::Switch | Kind::Step) || !visible(w, &c) {
                            continue;
                        }
                        let [x, y, width, height] = rect_of(i, &c);
                        assert!(y + height <= BOTTOM_Y, "{}", w.label);
                        assert_eq!(under(tab, x + width - 18, y + height / 2, &c), Some(i), "{}", w.label);
                    }
                }
            }
        }
        STREAMER_TEST.set(false);
    }

    #[test]
    fn mode_dependent_settings_use_only_supported_values() {
        STREAMER_TEST.set(true);
        let mut c = Choices::read("fg_type=dlss", "dlss_mode=quality\ndlss_framegen=4");
        let model = What::Tune(super::super::choices::opt_at("LEILA_DLSS_PRESET") as u8);
        let row = WIDGETS.iter().find(|w| w.what == model).unwrap();
        let generator = WIDGETS.iter().find(|w| w.what == What::FgType).unwrap();
        for (at, expected) in ["K", "K", "J", "M", "L"].into_iter().enumerate() {
            choose(model, at, &mut c);
            assert_eq!(values(model, &c).1, at);
            assert_eq!(c.streamer_env()["LARP_DLSS_PRESET"], expected);
        }
        choose(What::FgType, 1, &mut c);
        assert_eq!(values(What::DlssFg, &c).0, ["Off", "2x"]);
        assert_eq!(c.streamer_env()["LARP_FRAME_GENERATION"], "2x");
        choose(What::FgType, 0, &mut c);
        assert_eq!(c.streamer_framegen(), "4x");
        for step in [0, 6] {
            choose(What::Dlss, step, &mut c);
            assert!(!visible(row, &c) && !visible(generator, &c));
            assert!(!c.streamer_env().contains_key("LARP_DLSS_PRESET"));
        }
        choose(What::Dlss, 1, &mut c);
        assert!(visible(row, &c) && visible(generator, &c));
        assert_eq!(c.streamer_preset(), "L");
        choose(What::DlssFg, 0, &mut c);
        assert!(!visible(generator, &c));
        STREAMER_TEST.set(false);
    }

    #[test]
    fn video_memory_tab_reaches_only_the_current_engines_controls() {
        STREAMER_TEST.set(true);
        assert_eq!(step_tab(Tab::Display, true), Tab::Stats);
        let mut rows = 0;
        for (i, w) in WIDGETS.iter().enumerate() {
            if w.scope != Scope::Tab(Tab::Stats) || !shown(w) {
                continue;
            }
            let [x, y, width, height] = rect_of(i, &Choices::default());
            assert_eq!(y, row_y(rows));
            assert_eq!(under(Tab::Stats, x + width - 30, y + height / 2, &Choices::default()), Some(i));
            rows += 1;
        }
        STREAMER_TEST.set(false);
        assert_eq!(rows, 6);
    }

    #[test]
    fn frame_warp_is_reachable_beside_reflex_on_frames() {
        let key = super::super::choices::opt_at("LARP_FRAME_WARP") as u8;
        let i = WIDGETS.iter().position(|w| w.what == What::Tune(key)).unwrap();
        let w = &WIDGETS[i];
        assert!(!shown(w));
        STREAMER_TEST.set(true);
        assert!(shown(w));
        let mut c = Choices::default();
        assert!(!visible(w, &c));
        choose(What::DlssFg, 0, &mut c);
        let [x, y, width, height] = rect_of(i, &c);
        assert_eq!(under(Tab::Frames, x + width - 30, y + height / 2, &c), Some(i));
        assert!(usable(w.what, &c, false));
        toggle(w.what, &mut c);
        assert_eq!(c.streamer_env()["LARP_FRAME_WARP"], "1");
        toggle(w.what, &mut c);
        assert!(!c.streamer_env().contains_key("LARP_FRAME_WARP"));
        STREAMER_TEST.set(false);
    }

    #[test]
    fn ray_reconstruction_is_reachable_on_the_streamer_light_tab() {
        let key = super::super::choices::opt_at("LARP_RR") as u8;
        let rr = WIDGETS.iter().position(|w| w.what == What::Tune(key)).unwrap();
        assert!(!shown(&WIDGETS[rr]));
        STREAMER_TEST.set(true);
        let mut bottom = 0;
        for (index, w) in WIDGETS.iter().enumerate() {
            if w.scope != Scope::Tab(Tab::Light) || !shown(w) {
                continue;
            }
            let [x, y, width, height] = rect_of(index, &Choices::default());
            assert!(y >= bottom && y + height <= BOTTOM_Y, "{}", w.label);
            assert_eq!(under(Tab::Light, x + width - 30, y + height / 2, &Choices::default()), Some(index));
            bottom = y + height;
        }
        let w = &WIDGETS[rr];
        assert_eq!(w.scope, Scope::Tab(Tab::Light));
        assert!(shown(w));
        assert_eq!(w.label, "DLSS Ray Reconstruction");
        let mut c = Choices::default();
        assert!(usable(w.what, &c, false));
        assert!(!is_on(w.what, &c));
        toggle(w.what, &mut c);
        assert_eq!(c.streamer_env()["LARP_RR"], "1");
        for step in [0, 6] {
            choose(What::Dlss, step, &mut c);
            assert!(!usable(w.what, &c, false));
            assert!(!c.streamer_env().contains_key("LARP_RR"));
        }
        choose(What::Dlss, 2, &mut c);
        assert!(usable(w.what, &c, false));
        toggle(w.what, &mut c);
        assert!(!c.streamer_env().contains_key("LARP_RR"));
        STREAMER_TEST.set(false);
    }

    #[test]
    fn values_are_gone_through() {
        let mut c = Choices::default();
        let mut seen = [false; OPTS.len()];
        for w in &WIDGETS {
            if let What::Tune(i) = w.what {
                assert!(!(seen[i as usize]), "tune {i} is on two rows");
                seen[i as usize] = true;
                assert_eq!(w.label, OPTS[i as usize].label);
                let what = What::Tune(i);
                if w.kind == Kind::Step {
                    let all = values(what, &c).0.len();
                    for at in 0..all {
                        choose(what, at, &mut c);
                        assert_eq!(values(what, &c).1, at, "{}", w.label);
                    }
                } else {
                    let start = is_on(what, &c);
                    toggle(what, &mut c);
                    assert_ne!(is_on(what, &c), start, "{}", w.label);
                    toggle(what, &mut c);
                    assert_eq!(is_on(what, &c), start, "{}", w.label);
                }
            }
        }
        assert!(seen.iter().all(|on| *on), "a setting has no row");
        for what in [What::Res, What::Dlss, What::DlssFg, What::FgType, What::Cap, What::Console, What::RayTracing] {
            let all = values(what, &c).0.len();
            for at in 0..all {
                choose(what, at, &mut c);
                assert_eq!(values(what, &c).1, at, "{what:?}");
            }
        }
        // One of the menu's own is shown, and left by the next press.
        c.fps = "48".into();
        assert_eq!(values(What::Cap, &c).0.last().unwrap(), "48 fps");
        assert_eq!(values(What::RayTracing, &Choices::default()).1, 1);
    }

    #[test]
    fn embedded_assets_decode_and_tabs_render() {
        let mut token = 0;
        let startup = GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
        // SAFETY: initialize GDI+ for headless bitmap verification.
        unsafe {
            assert_eq!(GdiplusStartup(&mut token, &startup, null_mut()), Ok);
        }
        let a = assets();
        assert_ne!(a.background, 0, "embedded background JPEG did not decode");
        assert_ne!(a.logo, 0, "embedded paw mark did not decode");
        let (_, logo_w, logo_h) = decode_bitmap(LOGO_BYTES);
        assert!(logo_w > 200 && logo_h > 100);

        let dump_dir = std::env::var_os("VICTORY_LAUNCHER_SHOTS").map(std::path::PathBuf::from);
        let sample = Choices {
            exe: r"C:\Games\GTA6\game_scarlett_master.exe".into(),
            fps: "60".into(),
            ..Choices::default()
        };

        for tab in Tab::ALL {
            STREAMER_TEST.set(tab == Tab::Light);
            let state = State {
                choices: sample.clone(),
                tab,
                hot: None,
                selected: if tab == Tab::Light {
                    WIDGETS.iter().position(|w| w.label == "DLSS Ray Reconstruction")
                } else {
                    first_inspectable(tab, &sample)
                },
                status: "Ready.".into(),
                cache: CacheHealth::Warm(crate::launcher::CacheCounts {
                    shaders_fresh: true,
                    shaders_any: true,
                    shaders_count: 15_000,
                    used_total: 2_100,
                    used_missing: 0,
                    known_total: 84_000,
                    known_missing: 81_900,
                }),
                progress: None,
            };
            // SAFETY: render into a 32-bit DIB section via our exact `draw()` path.
            unsafe {
                let screen = GetDC(null_mut());
                let dc = CreateCompatibleDC(screen);
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: WIDTH,
                        biHeight: -HEIGHT,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits: *mut c_void = null_mut();
                let dib = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
                assert!(!dib.is_null() && !bits.is_null());
                let old = SelectObject(dc, dib);
                SetBkMode(dc, TRANSPARENT as i32);
                let mut graphics = null_mut();
                assert_eq!(GdipCreateFromHDC(dc, &mut graphics), Ok);
                GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
            GdipSetPixelOffsetMode(graphics, PixelOffsetModeHighQuality);
                GdipSetInterpolationMode(graphics, InterpolationModeHighQualityBicubic);
                let canvas = Canvas { graphics };
                draw(&canvas, &state);
                GdipDeleteGraphics(graphics);
                GdiFlush();

                if let Some(dir) = &dump_dir {
                    let _ = std::fs::create_dir_all(dir);
                    let len = (WIDTH * HEIGHT * 4) as usize;
                    let raw = std::slice::from_raw_parts(bits as *const u8, len);
                    let name = format!("{tab:?}.bgra").to_ascii_lowercase();
                    let _ = std::fs::write(dir.join(name), raw);
                }

                SelectObject(dc, old);
                DeleteObject(dib);
                DeleteDC(dc);
                ReleaseDC(null_mut(), screen);
            }
        }

        // Also exercise the stale-cache alert and live progress bar + CANCEL button paths.
        for extra_state in [
            State {
                choices: sample.clone(),
                tab: Tab::Game,
                hot: None,
                selected: first_inspectable(Tab::Game, &sample),
                status: "Ready.".into(),
                cache: CacheHealth::Cold,
                progress: None,
            },
            State {
                choices: sample,
                tab: Tab::Home,
                hot: None,
                selected: None,
                status: "Warming the pipelines you have used ...".into(),
                cache: CacheHealth::Checking,
                progress: Some(Progress {
                    step: 2,
                    steps: 2,
                    title: "Warming the pipelines you have used".into(),
                    done: 1_280,
                    total: 2_000,
                    detail: "1,280 / 2,000  \u{00b7}  420 cached, 860 compiled  \u{00b7}  14s".into(),
                }),
            },
        ] {
            // SAFETY: headless 32-bit DIB render of the extra UI states.
            unsafe {
                let screen = GetDC(null_mut());
                let dc = CreateCompatibleDC(screen);
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: WIDTH,
                        biHeight: -HEIGHT,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits: *mut c_void = null_mut();
                let dib = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
                assert!(!dib.is_null() && !bits.is_null());
                let old = SelectObject(dc, dib);
                SetBkMode(dc, TRANSPARENT as i32);
                let mut graphics = null_mut();
                assert_eq!(GdipCreateFromHDC(dc, &mut graphics), Ok);
                GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
            GdipSetPixelOffsetMode(graphics, PixelOffsetModeHighQuality);
                GdipSetInterpolationMode(graphics, InterpolationModeHighQualityBicubic);
                let canvas = Canvas { graphics };
                draw(&canvas, &extra_state);
                GdipDeleteGraphics(graphics);
                GdiFlush();
                SelectObject(dc, old);
                DeleteObject(dib);
                DeleteDC(dc);
                ReleaseDC(null_mut(), screen);
            }
        }
    }
}

