//! Stitch menu choices for the Leila v2.0.0 engine.
//!
//! Ray tracing on means hardware DXR. The old software builder is never set.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// The folder beside this program's that holds the engine when the two are
/// installed apart (`K9Launcher\` next to `K9LauncherV2\`).
const ENGINE_FOLDER: &str = "K9LauncherV2";

/// `darner.exe` next to this program (the portable zip's layout), else the
/// one in the `K9LauncherV2` folder beside this program's folder.
pub(super) fn engine_path() -> PathBuf {
    let dir = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf)).unwrap_or_default();
    engine_from(&dir)
}

fn engine_from(dir: &Path) -> PathBuf {
    let here = engine_in(dir);
    if here.is_file() {
        return here;
    }
    dir.parent().map(|up| engine_in(&up.join(ENGINE_FOLDER))).unwrap_or(here)
}

pub(super) fn engine_in(dir: &Path) -> PathBuf {
    dir.join("darner.exe")
}

/// The RenoDX DLSS 5 add-on for ReShade, when it is installed beside the
/// engine. It reads its options from ReShade's settings file when the game
/// starts and writes them back there when they are changed in its panel.
const DLSS5_ADDON: &str = "renodx-dlss5.addon64";
/// The add-on's section of ReShade's settings file.
const DLSS5_SECTION: &str = "RenoDX.DLSS5";
/// The DLSS 5 rows and the add-on's names for the same options. Each range
/// is the add-on's own: Strength, Local tone and Detail 0 to 2, passes 1 to
/// 4, Look 0 to 2, model 0 to 3, Skin detail -1 to 1, the white point 0.005
/// to 16, and three switches.
const DLSS5_ADDON_KEYS: [(&str, &str); 11] = [
    ("LARP_DLSS5", "NeuralUplift"),
    ("LARP_DLSS5_STRENGTH", "NRIntensity"),
    ("LARP_DLSS5_PASSES", "NRPasses"),
    ("LARP_DLSS5_STYLE", "NRStyle"),
    ("LARP_DLSS5_PRESET", "NRPreset"),
    ("LARP_DLSS5_TONE", "NRLocalTone"),
    ("LARP_DLSS5_STRUCTURE", "NRLocalStructure"),
    ("LARP_DLSS5_FACES", "NRAutoMask"),
    ("LARP_DLSS5_SKIN", "NRSkinStructure"),
    ("LARP_DLSS5_UI", "NRUICorrection"),
    ("LARP_DLSS5_WHITE", "NRPaperWhiteScale"),
];

/// ReShade's settings file beside the engine, when the RenoDX DLSS 5 add-on
/// is installed there.
pub(super) fn dlss5_addon_ini() -> Option<PathBuf> {
    let dir = engine_path().parent()?.to_path_buf();
    dir.join(DLSS5_ADDON).is_file().then(|| dir.join("ReShade.ini"))
}

/// A `key = value` line's key and value, trimmed, without an inline
/// comment (the engine's settings file, `;` and `#` comments).
fn ini_entry(line: &str) -> Option<(&str, &str)> {
    let t = line.trim();
    if t.is_empty() || t.starts_with([';', '#', '[']) {
        return None;
    }
    let (key, value) = t.split_once('=')?;
    Some((key.trim(), value.split([';', '#']).next().unwrap_or("").trim()))
}

/// `[name]` when `line` is a section header.
fn ini_section(line: &str) -> Option<&str> {
    let t = line.trim();
    t.strip_prefix('[').and_then(|rest| rest.strip_suffix(']'))
}

/// The streamer names its pager hook with this phrase. The Leila binary does not.
pub(super) fn engine_is_streamer(engine: &Path) -> bool {
    let Ok(bytes) = std::fs::read(engine) else {
        return false;
    };
    let mark = b"stream pager";
    bytes.windows(mark.len()).any(|window| window == mark)
}

pub(super) const DLSS_MODES: [&str; 11] = [
    "off",
    "quality",
    "balanced",
    "performance",
    "ultraperformance",
    "dlaa",
    "xess-quality",
    "xess-balanced",
    "xess-performance",
    "xess-ultraperformance",
    "xess-native",
];
pub(super) const DLSS_LABELS: [&str; 11] = [
    "Off",
    "Quality",
    "Balanced",
    "Performance",
    "Ultra Performance",
    "DLAA",
    "XeSS Quality",
    "XeSS Balanced",
    "XeSS Performance",
    "XeSS Ultra Performance",
    "XeSS Native",
];
pub(super) const RESOLUTIONS: [(&str, &str); 5] = [
    ("1080to1440", "1080 to 1440"),
    ("1440", "1440"),
    ("1440to4k", "1440 to 4K"),
    ("4k", "4K"),
    ("monitor", "This monitor"),
];
pub(super) const FG_LABELS: [&str; 6] = ["Off", "2x", "3x", "4x", "5x", "6x"];
pub(super) const FG_TYPES: [&str; 5] = ["auto", "dlss", "fsr", "fsr4", "apex"];
pub(super) const APEX: usize = 4;
pub(super) const FG_TYPE_LABELS: [&str; 4] = ["Auto", "DLSS", "FSR 3", "FSR 4"];
/// Stored fps value, then the label the row shows. 40 is kept from the old menu; 120 is the engine's.
pub(super) const CAPS: [(&str, &str); 7] = [
    ("30", "30 fps"),
    ("40", "40 fps"),
    ("45", "45 fps"),
    ("50", "50 fps"),
    ("60", "60 fps"),
    ("120", "120 fps"),
    ("1000", "Uncapped"),
];

const BLOCKED_EXTRA: [&str; 4] = [
    "LEILA_BVH_BUILDER",
    "LEILA_RT_HARDWARE",
    "LEILA_WATER_LIGHT",
    "LEILA_WAVE_WIDE",
];

/// No-RT exact-64 pair from the engine's own play defaults. Value 1 with ray tracing
/// off washes glass, so it is only sent while hardware ray tracing is on.
const EXACT64_OFF: &str = "71883e40620a567a+7168dd781ca7efb9";
const LEAVE_OUT: &str = "02384a60fda6f2d0,731a39171b568298";

/// One engine setting the menu can step or switch. `quiet` is the choice that is
/// not sent, because the engine already uses it. `on` makes the row a switch.
pub(super) struct Opt {
    pub key: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub choices: &'static [(&'static str, &'static str)],
    pub quiet: u8,
    pub on: Option<u8>,
}

const AUTO_ON_OFF: &[(&str, &str)] = &[("", "Auto"), ("1", "On"), ("0", "Off")];
const OFF_ON: &[(&str, &str)] = &[("", "Off"), ("1", "On")];
const ON_OFF: &[(&str, &str)] = &[("1", "On"), ("", "Off")];
const SHOWN_HIDDEN: &[(&str, &str)] = &[("", "Shown"), ("0", "Hidden")];
const STAGES: &[(&str, &str)] = &[("2", "2"), ("1", "1"), ("0", "Off")];

/// Every player setting that is not already a dedicated row (output, DLSS, frame
/// generation, frame rate, console, ray tracing, mouse). Presets are not here:
/// Ultra turns ray tracing off and forces Series S, so it is not a one-click.
pub(super) const OPTS: &[Opt] = &[
    Opt { key: "LEILA_DLSS_PRESET", label: "DLSS model", help: "Which look NVIDIA uses when it enlarges the picture. Default already matches your picture mode. Change it only if the picture looks wrong.", choices: &[("", "Default"), ("auto", "Auto (by mode)"), ("k", "K"), ("j", "J"), ("m", "M"), ("l", "L")], quiet: 0, on: None },
    Opt { key: "LEILA_SHARPEN", label: "Sharpen amount", help: "Makes edges look crisper. Off is the normal picture. A higher number makes edges harsher, and can look grainy.", choices: &[("0", "Off"), ("0.05", "0.05"), ("0.1", "0.1"), ("0.15", "0.15"), ("0.2", "0.2"), ("0.25", "0.25"), ("0.3", "0.3"), ("0.35", "0.35"), ("0.4", "0.4"), ("0.45", "0.45"), ("0.5", "0.5"), ("0.55", "0.55"), ("0.6", "0.6"), ("0.65", "0.65"), ("0.7", "0.7"), ("0.75", "0.75"), ("0.8", "0.8"), ("0.85", "0.85"), ("0.9", "0.9"), ("0.95", "0.95"), ("1", "1.0"), ("1.1", "1.1"), ("1.2", "1.2"), ("1.3", "1.3"), ("1.4", "1.4"), ("1.5", "1.5"), ("1.6", "1.6"), ("1.7", "1.7"), ("1.8", "1.8"), ("1.9", "1.9"), ("2", "2.0 max")], quiet: 0, on: None },
    Opt { key: "LEILA_SHARPENER", label: "Sharpener", help: "Which tool does the sharpening. NIS is NVIDIA's and follows edges. CAS also sharpens fine detail, and only on a normal picture, not a brighter HDR one.", choices: &[("", "NIS"), ("cas", "CAS")], quiet: 0, on: None },
    Opt { key: "LEILA_MENU_S_RES", label: "Series S size", help: "How big the world is drawn when Console is Series S. Match DLSS follows your picture mode. This row stays dim until you choose Series S.", choices: &[("", "Match DLSS"), ("720", "1280x720"), ("626", "1113x626"), ("540", "960x540"), ("360", "640x360")], quiet: 0, on: None },
    Opt { key: "LEILA_MENU_S_OUT", label: "Picture size", help: "How big the window is on Series S, when DLSS is on. 1920x1080 is the game's own size. A larger one needs DLSS. This row stays dim until Series S is chosen.", choices: &[("", "1920x1080"), ("1440", "2560x1440"), ("4k", "3840x2160")], quiet: 0, on: None },
    Opt { key: "LEILA_AMBIENT", label: "Light estimate", help: "Simpler light for shade, used when traced light is not running. Higher is brighter in the shade. Hardware ray tracing does not use this.", choices: &[("0.8", "0.8"), ("1", "1"), ("0.5", "0.5"), ("", "Off")], quiet: 0, on: None },
    Opt { key: "LEILA_AMBIENT_SPECULAR", label: "Reflection estimate", help: "A stand-in shine on reflections when traced light is off. It can tint them odd colors, so leave it off. Hardware ray tracing ignores it.", choices: ON_OFF, quiet: 1, on: Some(0) },
    Opt { key: "LEILA_AMBIENT_AIR", label: "Fog cap", help: "How bright fog and haze are allowed to get. Lower stops the fog from glowing. None lets the game decide. 1 is the normal cap.", choices: &[("0.5", "0.5"), ("0.6", "0.6"), ("0.75", "0.75"), ("1", "1"), ("1.5", "1.5"), ("2", "2"), ("", "None")], quiet: 3, on: None },
    Opt { key: "LEILA_PROBE_NEUTRAL", label: "Neutral probe light", help: "Fills empty light with plain gray instead of a color tint. Default leaves it to the game. It does nothing while ray tracing is on.", choices: &[("", "Default"), ("0.3", "On"), ("0", "Off")], quiet: 0, on: None },
    Opt { key: "LEILA_SHADOW_LIFT", label: "Gray shadow lift", help: "Brightens dark parts of the picture before the menus are drawn. 0% is off. Higher lifts more shadow, and it changes right away.", choices: &[("0", "0% off"), ("0.03", "10%"), ("0.06", "20%"), ("0.09", "30%"), ("0.12", "40%"), ("0.15", "50%"), ("0.18", "60%"), ("0.21", "70%"), ("0.24", "80%"), ("0.27", "90%"), ("0.3", "100%")], quiet: 0, on: None },
    Opt { key: "LEILA_WATER_LIGHT", label: "Water light", help: "Gives the water extra light from how deep it is. Leave this off. On this PC, turning it on can draw dark blocks in the water.", choices: OFF_ON, quiet: 0, on: Some(1) },
    Opt { key: "LEILA_LEAVE_OUT", label: "Heat haze and faces", help: "Skips two effects that can smear faces and heat haze. Left out is safer and a little faster. Run plays both, which is slower and can smear the picture.", choices: &[(LEAVE_OUT, "Left out"), ("", "Run (slower)")], quiet: 0, on: None },
    Opt { key: "LEILA_PAINTED_EVERY", label: "Repainted textures", help: "How often the game rechecks pictures it paints itself, such as clothes or signs. Off is the normal check. More often shows changes sooner and costs speed.", choices: &[("", "Off"), ("1", "Every frame"), ("4", "Every 4 frames")], quiet: 0, on: None },
    Opt { key: "LEILA_TEXTURE_QUALITY", label: "Texture quality", help: "How sharp surfaces look up close. Full is the sharpest and uses the most graphics memory. Lower looks softer and uses less. A change needs a restart.", choices: &[("", "Full"), ("high", "High"), ("medium", "Medium"), ("half", "Half"), ("low", "Low (quarter)")], quiet: 0, on: None },
    Opt { key: "LEILA_VRAM_BUDGET_MB", label: "Video memory limit", help: "How much graphics-card memory the game tries to use. Auto uses what the card has. A lower number leaves room for other programs, and pictures may show up later.", choices: &[("", "Auto"), ("4096", "4 GB"), ("6144", "6 GB"), ("8192", "8 GB"), ("10240", "10 GB"), ("12288", "12 GB")], quiet: 0, on: None },
    Opt { key: "LEILA_INPLACE_VIEW", label: "Card reads game memory", help: "Off copies the game's memory, which is the safe way. Part lets the graphics card read some of it where it sits. That uses less computer memory and may not suit every card.", choices: &[("", "Off (copies)"), ("1", "Part"), ("2", "Part and buffers")], quiet: 0, on: None },
    Opt { key: "LEILA_SOFT_VIEWS", label: "Soft views", help: "Keeps a safe copy of memory the game looks at twice, so a scene cut does not freeze the game. Leave this on.", choices: &[("copies", "On"), ("", "Off")], quiet: 0, on: Some(0) },
    Opt { key: "LEILA_TEXTURE_NO_WAIT", label: "Texture no wait", help: "Shows a surface while its picture is still loading, instead of waiting. The game hitches less, and a surface can look blurry for a moment. Leave this on.", choices: ON_OFF, quiet: 0, on: Some(0) },
    Opt { key: "LEILA_WC_NO_BACK", label: "Skip big copy-backs", help: "Leaves big pictures on the graphics card instead of copying them back to the computer every frame. That is faster. Turn it off only if part of the picture goes missing.", choices: ON_OFF, quiet: 0, on: Some(0) },
    Opt { key: "LEILA_MOVIE_GATE", label: "Pause frame gen in movies", help: "Pauses invented frames while a movie plays. In the open world the game is often near a movie, so On can leave those frames off almost the whole time.", choices: OFF_ON, quiet: 0, on: Some(1) },
    Opt { key: "LEILA_MFG_UNLOCKER", label: "MFG unlocker", help: "A mod that tries to invent extra frames on older NVIDIA cards (RTX 20 and 30). This PC does not need it. Leave it off. NVIDIA does not support it.", choices: OFF_ON, quiet: 0, on: Some(1) },
    Opt { key: "LEILA_FORCE_MFG_RTX40", label: "Force 3x on RTX 40", help: "A mod that tries to invent three frames for every real one on RTX 40 cards. Motion can be less even than 2x. This PC does not need it. Leave it off.", choices: OFF_ON, quiet: 0, on: Some(1) },
    Opt { key: "LEILA_FPS_LINE", label: "FPS at the top", help: "A small line at the top of the screen with how many frames a second you get, and how long each one takes. On is the normal setting.", choices: &[("1", "On"), ("0", "Off")], quiet: 0, on: Some(0) },
    Opt { key: "LEILA_HUD_SIDE", label: "FPS and stats position", help: "Which corner the frame-rate line and the numbers sit in. Top left is normal. Use top right if the game already puts something on the left.", choices: &[("left", "Top left"), ("right", "Top right")], quiet: 0, on: None },
    Opt { key: "LEILA_FULLSCREEN", label: "Fullscreen", help: "On fills the screen with a window that has no border. Off is a normal window you can move. Off is the usual setting.", choices: OFF_ON, quiet: 0, on: Some(1) },
    Opt { key: "LEILA_HDR", label: "HDR", help: "A brighter picture with more color range. Turn HDR on in Windows first, or the screen stays ordinary. Off is the usual picture.", choices: OFF_ON, quiet: 0, on: Some(1) },
    Opt { key: "LEILA_PANEL", label: "Stats panel", help: "A box of numbers: speed, the graphics card, and memory. It stays off until you turn it on. In the game, F3 shows or hides it.", choices: &[("0", "Off"), ("1", "On")], quiet: 0, on: Some(1) },
    Opt { key: "LEILA_PANEL_SEE", label: "See-through", help: "How much of the game shows through the numbers box. The writing stays solid. Solid is the normal look, and it changes right away.", choices: &[("", "Solid"), ("25", "25%"), ("50", "50%"), ("75", "75%")], quiet: 0, on: None },
    Opt { key: "LEILA_PANEL_FPS", label: "FPS and frame time", help: "The speed numbers on the box: frames a second, how long a frame takes, and the slowest recent frame, which is where a stutter shows up.", choices: SHOWN_HIDDEN, quiet: 0, on: Some(0) },
    Opt { key: "LEILA_PANEL_GAME", label: "Console and build", help: "Which console the game thinks it is running as, Series X or Series S, and which version of the runner this is.", choices: SHOWN_HIDDEN, quiet: 0, on: Some(0) },
    Opt { key: "LEILA_PANEL_PICTURE", label: "Resolution, DLSS, rays", help: "The size the game draws, the size you see, NVIDIA's picture mode, invented frames, and whether ray tracing is on.", choices: SHOWN_HIDDEN, quiet: 0, on: Some(0) },
    Opt { key: "LEILA_PANEL_GPU", label: "GPU time and draws", help: "How long the graphics card works on each frame, and how much it draws. If the card stays busy, that is what limits your speed.", choices: SHOWN_HIDDEN, quiet: 0, on: Some(0) },
    Opt { key: "LEILA_PANEL_MEMORY", label: "Game RAM and VRAM", help: "How much computer memory the game uses, and how much graphics-card memory it uses out of what Windows gives the card.", choices: SHOWN_HIDDEN, quiet: 0, on: Some(0) },
    Opt { key: "LEILA_PANEL_CPU", label: "CPU use and free RAM", help: "How busy the processor is, for the game and for the whole PC, plus how much computer memory is still free.", choices: SHOWN_HIDDEN, quiet: 0, on: Some(0) },
    Opt { key: "LEILA_PANEL_SPECS", label: "PC specs", help: "Your processor and its speed, your memory, and your graphics card, written on the numbers box.", choices: SHOWN_HIDDEN, quiet: 0, on: Some(0) },
    Opt { key: "LEILA_PANEL_GRAPHS", label: "Graphs", help: "Charts of the last two minutes: speed, processor use, and memory. Shown is the normal choice.", choices: SHOWN_HIDDEN, quiet: 0, on: Some(0) },
    Opt { key: "LEILA_PANEL_COST", label: "What the panel costs", help: "How much time the numbers box itself uses each frame. Only for testing. Leave it off.", choices: OFF_ON, quiet: 0, on: Some(1) },
    Opt { key: "LEILA_CONTROLS", label: "Controls", help: "Which button pictures the game shows. Auto uses a controller, or the keyboard when mouse and keyboard is on. DualSense shows PlayStation buttons.", choices: &[("", "Auto"), ("keyboard", "Keyboard"), ("gamepad", "Gamepad"), ("dualsense", "DualSense")], quiet: 0, on: None },
    Opt { key: "LEILA_VEHICLE_AUTO_CENTER", label: "Vehicle auto-center", help: "On swings the camera back behind a car you are driving. Off leaves the camera where you turned it. Off is the usual setting.", choices: OFF_ON, quiet: 0, on: Some(1) },
    Opt { key: "LEILA_KEY_STICK_MENU", label: "Map key speed", help: "How fast the keyboard moves on the map and in menus. 0.5 is the normal speed. 1 is full speed. Walking controls are not changed.", choices: &[("0.25", "0.25"), ("0.4", "0.4"), ("", "0.5"), ("0.75", "0.75"), ("1", "1 full")], quiet: 2, on: None },
    Opt { key: "LEILA_EARLY_DEPTH", label: "Early depth test", help: "Skips coloring things that are hidden behind something else, the way the console does. That is faster. Leave this on. Off is only for testing.", choices: ON_OFF, quiet: 0, on: Some(0) },
    Opt { key: "LEILA_RELAY", label: "Relay", help: "Sends the game's drawing to the graphics card from a helper. 2 is the normal, faster setting. Lower it if you see broken triangles.", choices: STAGES, quiet: 0, on: None },
    Opt { key: "LEILA_CARD_STEPS", label: "Card steps", help: "Does some waiting on the graphics card instead of on the computer. 2 is the normal, faster setting. Lower it if the picture breaks.", choices: STAGES, quiet: 0, on: None },
    Opt { key: "LEILA_PLACED_FILLS", label: "Constants after copies", help: "Lets a fill use what was just copied, straight from the card, without waiting. It can be faster. Leave it off unless the picture is already broken.", choices: OFF_ON, quiet: 0, on: Some(1) },
    Opt { key: "LEILA_NARROW_BARRIERS", label: "Narrow GPU barriers", help: "The graphics card waits only for the work it actually needs, which can be faster. Leave it off. If you try it and the picture breaks, turn it off again.", choices: OFF_ON, quiet: 0, on: Some(1) },
    Opt { key: "LEILA_INDIRECT_BATCH", label: "Indirect batch", help: "Groups draws that the graphics card figures out by itself. 2 groups more and is faster. Lower it if parts of the picture disappear.", choices: STAGES, quiet: 0, on: None },
    Opt { key: "LEILA_CARD_BUFFERS_MIN_KB", label: "Card compares from", help: "The smallest piece of game memory checked for changes on the graphics card. 64 KB checks more there: less processor work, more card memory. That is normal.", choices: &[("64", "64 KB"), ("1024", "1024 KB")], quiet: 0, on: None },
    Opt { key: "LEILA_PORT_CONSTANTS", label: "Constants heap in place", help: "Keeps the game's small list of graphics numbers where it already sits. Leave this where it is. Change it only if the picture breaks, then put it back.", choices: OFF_ON, quiet: 0, on: Some(1) },
    Opt { key: "LEILA_THIN", label: "Thin lists", help: "Records the game's draw calls on helper threads, which is usually faster. Invented frames need this, or Async submit. Leave this on.", choices: ON_OFF, quiet: 0, on: Some(0) },
    Opt { key: "LEILA_JOIN_PARTS", label: "Join parts", help: "How many pieces of work are sent to the graphics card at once. 8 sends fewer, bigger pieces and uses less processor time. 1 sends them one at a time.", choices: &[("8", "8"), ("1", "1 (off)")], quiet: 0, on: None },
    Opt { key: "LEILA_ASYNC_SUBMIT", label: "Async submit", help: "Sends work to the graphics card from a helper, in order. That lets invented frames run when Thin lists is off. Leave this off.", choices: OFF_ON, quiet: 0, on: Some(1) },
    Opt { key: "LEILA_DUE_INDEX", label: "Due textures first", help: "Sorts the picture queue so a frame only checks pictures that are due, instead of every picture. On shortens the long hitch when a street loads a lot of pictures. Off is the old check of the whole queue. Leave this off: on, pictures show up late or not at all.", choices: OFF_ON, quiet: 0, on: Some(1) },
    Opt { key: "LEILA_TEXSPK_PASS_MS", label: "Texture upload cap", help: "How long one frame may spend putting pictures on the card. Off is the usual choice: a cutscene can finish the pictures it needs, instead of leaving them blank and loading them much later. 8 ms is shorter and can hitch less, and pictures show up late. Turn a cap on only if a busy street stutters while pictures are already on time.", choices: &[("0", "Off"), ("8", "8 ms"), ("4", "4 ms"), ("16", "16 ms")], quiet: 0, on: Some(0) },
    Opt { key: "LEILA_TEXBACK_SAME", label: "Copy changed bytes", help: "When the game reads a picture back from the graphics card, only the bytes that changed are copied. That is less work for the processor. Off copies the whole picture. Turn it off if a surface stays on an old picture.", choices: OFF_ON, quiet: 0, on: Some(1) },
    Opt { key: "LEILA_KEEP_RAM_GB", label: "Keep game in RAM", help: "Keeps at least this much of the game's memory in the computer's RAM, so Windows does not push it to the disk. That avoids long stretches at half speed. 8 GB leaves room for the rest of this PC. Off lets Windows decide. A number this PC cannot spare is refused.", choices: &[("", "Off"), ("8", "8 GB"), ("12", "12 GB")], quiet: 0, on: None },
    Opt { key: "LEILA_FAST_CORES", label: "Fast CPU cores", help: "This processor has fast cores and slow cores. Frame threads: the game's threads use the fast cores first and move to the slow ones only when every fast core is busy. Helpers too and Background too keep all of the game's threads on the fast cores only, as before. Off uses any core.", choices: &[("", "Frame threads"), ("2", "Helpers too"), ("3", "Background too"), ("0", "Off")], quiet: 0, on: None },
    Opt { key: "LEILA_SCRATCH_CARD", label: "Scratch on the card", help: "A trial for this NVIDIA card. Lists used while drawing stay in graphics memory the processor can write, which can shorten the time spent preparing a frame. Force tries that on other cards too. Off keeps the lists in computer memory. Turn it off if the picture breaks.", choices: &[("", "Off"), ("1", "On"), ("force", "Force")], quiet: 0, on: None },
    Opt { key: "LEILA_TEXTURE_ROOM_PERCENT", label: "Memory tier", help: "Holds the graphics card to 82 percent of the memory Windows gives it. That free part is for the driver and for pictures still loading, and pictures stay whole. On is the usual choice. Off uses the engine's 90 percent line, so more pictures sit on the card.", choices: &[("82", "On"), ("90", "Off")], quiet: 0, on: Some(0) },
    Opt { key: "LEILA_ASK_FAST", label: "Quick memory check", help: "Checks which memory the game changed without stopping every processor to answer. That wait is the long stutter. On is the usual choice. Off uses the older check, which can hitch harder. Turn it off if the picture breaks.", choices: ON_OFF, quiet: 0, on: Some(0) },
    Opt { key: "LEILA_ASK_LINE", label: "Check ahead", help: "Does that memory check while the previous frame is still finishing, so the frame you are waiting on does not have to. On is the usual choice. Turn it off if a frame is missing parts of the world.", choices: ON_OFF, quiet: 0, on: Some(0) },
    Opt { key: "LEILA_XMEM_SEC_COMMIT", label: "Whole ray memory", help: "Gives the game's memory sections their full space when they are created, including the memory ray tracing builds into. On is the usual choice. A new area then does not stop to claim each piece. Off claims each piece as it is used. Turn it off if Windows says the computer is out of memory.", choices: ON_OFF, quiet: 0, on: Some(0) },
    Opt { key: "LEILA_TEXTURE_CATCHUP_FULL", label: "Full card catch-up", help: "Keeps updating pictures after the card is past its memory line. A cutscene or a fast drive otherwise leaves roads and trees blank for minutes, because those pictures are already on the card and only need a refresh. On is the usual choice. A busy moment can hitch while they catch up. Turn it off if the street stutters and the pictures are already there.", choices: ON_OFF, quiet: 0, on: Some(0) },
    Opt { key: "LEILA_REFRESH_WITHIN", label: "Skip repeated copies", help: "Skips a second copy of the same memory in one frame when an earlier copy already covers it. That is less processor work on a busy street. On is the usual choice. Turn it off if a surface stays on an old picture.", choices: ON_OFF, quiet: 0, on: Some(0) },
    Opt { key: "LEILA_DIRECT_DYNAMIC_CBV", label: "Direct constants", help: "Writes the small number lists a draw needs straight into the card's view list, instead of copying them over. That is a little less processor work on every draw. On is the usual choice. Turn it off if the picture breaks.", choices: ON_OFF, quiet: 0, on: Some(0) },
    // DLSS 5 (NVIDIA DLSS Neural Rendering). Sent as LARP_DLSS5* by
    // `streamer_env`, only while DLSS and this switch are both on.
    Opt { key: "LARP_DLSS5", label: "DLSS 5", help: "NVIDIA's neural rendering. After DLSS enlarges the picture, an AI model redraws its light, skin and surfaces. It needs DLSS on, an RTX card and NVIDIA's DLSS 5 file, and it costs graphics time. With the RenoDX DLSS 5 add-on beside the engine, these rows set the add-on's options, and changes made in its in-game panel show here after the game. Off is the normal picture.", choices: OFF_ON, quiet: 0, on: Some(1) },
    Opt { key: "LARP_DLSS5_STRENGTH", label: "Strength", help: "How strongly DLSS 5 reworks the picture. 1 is NVIDIA's normal amount. Lower keeps more of the game's own look. 2 is the strongest.", choices: &[("0.25", "0.25"), ("0.5", "0.5"), ("0.75", "0.75"), ("1", "1 normal"), ("1.25", "1.25"), ("1.5", "1.5"), ("1.75", "1.75"), ("2", "2 max")], quiet: 3, on: None },
    Opt { key: "LARP_DLSS5_STYLE", label: "Look", help: "The look DLSS 5 aims for. Default lets NVIDIA choose. Natural and Cinematic ask for that look instead.", choices: &[("0", "Default"), ("1", "Natural"), ("2", "Cinematic")], quiet: 0, on: None },
    Opt { key: "LARP_DLSS5_PRESET", label: "DLSS 5 model", help: "Which of NVIDIA's DLSS 5 models runs. Default lets NVIDIA choose. Try another only if the picture looks wrong.", choices: &[("0", "Default"), ("1", "Preset 1"), ("2", "Preset 2"), ("3", "Preset 3")], quiet: 0, on: None },
    Opt { key: "LARP_DLSS5_TONE", label: "Local tone", help: "How much DLSS 5 changes light and shade, area by area. 1 is normal. Lower keeps the game's own lighting. Higher deepens it.", choices: DLSS5_AMOUNTS, quiet: 6, on: None },
    Opt { key: "LARP_DLSS5_STRUCTURE", label: "Detail", help: "How much DLSS 5 reworks fine detail, such as cloth, stone and skin. 1 is normal. Lower leaves surfaces closer to the game's. Higher adds more.", choices: DLSS5_AMOUNTS, quiet: 6, on: None },
    Opt { key: "LARP_DLSS5_FACES", label: "Character mask", help: "Lets DLSS 5 find people, so Skin detail applies to their skin. It also shifts the rest of the picture's brightness slightly. Off is the normal setting.", choices: OFF_ON, quiet: 0, on: Some(1) },
    Opt { key: "LARP_DLSS5_SKIN", label: "Skin detail", help: "How much DLSS 5 reworks the skin of the people Character mask finds. Stock is NVIDIA's own amount, and 0 changes skin the least. It does nothing while Character mask is off.", choices: &[("-1", "Stock"), ("0", "0"), ("0.25", "0.25"), ("0.5", "0.5"), ("0.75", "0.75"), ("1", "1")], quiet: 0, on: None },
    Opt { key: "LARP_DLSS5_UI", label: "Menu correction", help: "NVIDIA's fix for menus and text drawn under DLSS 5. Leave it off unless the on-screen text looks wrong with DLSS 5 on.", choices: OFF_ON, quiet: 0, on: Some(1) },
    Opt { key: "LARP_DLSS5_WHITE", label: "HDR white point", help: "This game's DLSS gives a bright HDR picture, which DLSS 5 sees through a normal-range copy. This is how bright the game's white is taken to be. If DLSS 5 lifts the shadows or makes them grainy, lower it. If bright areas lose detail, raise it.", choices: &[("1", "1"), ("1.5", "1.5"), ("2", "2"), ("2.5375", "2.54 normal"), ("3", "3"), ("4", "4"), ("6", "6"), ("8", "8")], quiet: 3, on: None },
    // NVIDIA Reflex (the streamer's own). Frame generation runs on it.
    Opt { key: "LARP_REFLEX", label: "Reflex", help: "NVIDIA's low-latency mode. Frames don't wait in line before they reach the screen, so the controls answer sooner. Frame generation needs it. Boost also keeps the graphics card at full speed. Off adds delay. On is the usual choice.", choices: &[("on", "On"), ("boost", "Boost"), ("off", "Off")], quiet: 0, on: None },
    // The streamer's own, sent by `streamer_env` only when not the quiet
    // step (an empty value is the engine's own default): `STREAMER_ONLY`.
    Opt { key: "LARP_SUBRENDER_WORKERS", label: "Render workers", help: "CPU threads that record drawing commands. Five keeps the original thread count. Auto uses up to eight on supported builds. More threads can compete with streaming and simulation.", choices: &[("", "Auto"), ("5", "5"), ("6", "6"), ("7", "7"), ("8", "8")], quiet: 0, on: None },
    Opt { key: "LARP_PRESENT_SIZE", label: "Full-size window", help: "Sends the whole picture to the window even when the window is smaller, such as 4K in a 1080p window or over Parsec. Off shrinks it to the window first, which saves graphics time. On keeps every pixel, for recording or screenshots.", choices: &[("", "Off"), ("picture", "On")], quiet: 0, on: Some(1) },
    Opt { key: "LARP_PERF_OVERLAY", label: "Performance panel", help: "Shows the frame rate, frame times, graphics load and memory in the top left corner from the start. F9 shows or hides it in the game either way.", choices: OFF_ON_EMPTY, quiet: 0, on: Some(1) },
    Opt { key: "LARP_DLSS_MIP_BIAS", label: "DLSS texture sharpness", help: "How sharp textures are drawn before DLSS enlarges the picture. Auto matches the DLSS mode, as NVIDIA advises. Lower numbers are sharper and can shimmer. Off draws them as if DLSS were off, which looks softer.", choices: &[("", "Auto"), ("off", "Off"), ("-0.5", "-0.5"), ("-1", "-1"), ("-1.5", "-1.5"), ("-2", "-2")], quiet: 0, on: None },
    Opt { key: "LARP_KEEP_GAME_TAA", label: "Game smoothing", help: "Keeps the game's own edge smoothing on under DLSS. Leave it on: off makes shadows blocky. Try off only to compare.", choices: &[("", "On"), ("0", "Off")], quiet: 0, on: Some(0) },
    Opt { key: "LARP_DLSS_REACTIVE", label: "DLSS smoke mask", help: "Tells DLSS where smoke, sparks and fire are, so they do not smear or leave trails. On is the usual choice. Off leaves it out.", choices: &[("", "On"), ("off", "Off")], quiet: 0, on: Some(0) },
    Opt { key: "LARP_MOUSE_SENS", label: "Mouse speed", help: "How fast the camera turns with the mouse in this engine. 1 is normal. It multiplies the game's own look speed.", choices: &[("0.5", "0.5"), ("0.75", "0.75"), ("", "1 normal"), ("1.25", "1.25"), ("1.5", "1.5"), ("2", "2"), ("3", "3")], quiet: 2, on: None },
    // The game's own settings, kept in the engine's settings file
    // (`TITLE_SETTINGS`), not sent as environment variables.
    Opt { key: "LARP_TITLE_MOTION_BLUR", label: "Motion blur", help: "The game's motion blur. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: &[("default", "Game's own"), ("off", "Off"), ("on", "On")], quiet: 0, on: None },
    Opt { key: "LARP_TITLE_MOTION_BLUR_SCALE", label: "Motion blur strength", help: "How long the motion blur's streaks are. 1 is the game's normal. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: &[("default", "Game's own"), ("0.25", "0.25"), ("0.5", "0.5"), ("0.75", "0.75"), ("1", "1 normal"), ("1.5", "1.5"), ("2", "2")], quiet: 0, on: None },
    Opt { key: "LARP_TITLE_GAMMA", label: "Brightness", help: "The picture's gamma. 15 is the game's normal; lower is darker, higher is brighter. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: &[("default", "Game's own"), ("0", "0"), ("1", "1"), ("2", "2"), ("3", "3"), ("4", "4"), ("5", "5"), ("6", "6"), ("7", "7"), ("8", "8"), ("9", "9"), ("10", "10"), ("11", "11"), ("12", "12"), ("13", "13"), ("14", "14"), ("15", "15 normal"), ("16", "16"), ("17", "17"), ("18", "18"), ("19", "19"), ("20", "20"), ("21", "21"), ("22", "22"), ("23", "23"), ("24", "24"), ("25", "25"), ("26", "26"), ("27", "27"), ("28", "28"), ("29", "29"), ("30", "30")], quiet: 0, on: None },
    Opt { key: "LARP_TITLE_SUN_SHADOWS", label: "Sun shadows", help: "Quality of the sun's shadows. Untested on this engine: the game reads it, but what it changes here is not confirmed. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: TITLE_QUALITY, quiet: 0, on: None },
    Opt { key: "LARP_TITLE_LOCAL_SHADOWS", label: "Lamp shadows", help: "Quality of the shadows that street lamps, headlights and other local lights cast. Untested on this engine: the game reads it, but what it changes here is not confirmed. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: TITLE_QUALITY, quiet: 0, on: None },
    Opt { key: "LARP_TITLE_SOFT_SHADOWS", label: "Soft shadows", help: "How soft shadow edges are. Untested on this engine: the game reads it, but what it changes here is not confirmed. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: TITLE_QUALITY, quiet: 0, on: None },
    Opt { key: "LARP_TITLE_SEE_THROUGH_SHADOWS", label: "See-through shadows", help: "Quality of the shadows of fences, leaves and other surfaces light passes through. Untested on this engine: the game reads it, but what it changes here is not confirmed. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: TITLE_QUALITY, quiet: 0, on: None },
    Opt { key: "LARP_TITLE_GI", label: "Global illumination", help: "Quality of the light that bounces off surfaces. Untested on this engine: the game reads it, but what it changes here is not confirmed. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: TITLE_QUALITY, quiet: 0, on: None },
    Opt { key: "LARP_TITLE_REFLECTIONS", label: "Reflections", help: "Quality of reflections. Untested on this engine: the game reads it, but what it changes here is not confirmed. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: TITLE_QUALITY, quiet: 0, on: None },
    Opt { key: "LARP_TITLE_VOLUMETRICS", label: "Fog and light shafts", help: "Quality of fog, haze and light shafts. Untested on this engine: the game reads it, but what it changes here is not confirmed. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: TITLE_QUALITY, quiet: 0, on: None },
    Opt { key: "LARP_TITLE_RT_SUN", label: "Ray-traced sun shadows", help: "Quality of the sun's ray-traced shadows. Untested on this engine: the game reads it, but what it changes here is not confirmed. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: TITLE_QUALITY, quiet: 0, on: None },
    Opt { key: "LARP_TITLE_RT_LOCAL", label: "Ray-traced lamp shadows", help: "Quality of local lights' ray-traced shadows. Untested on this engine: the game reads it, but what it changes here is not confirmed. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: TITLE_QUALITY, quiet: 0, on: None },
    Opt { key: "LARP_TITLE_RT_MOVING", label: "Ray-traced moving shadows", help: "Ray-traced shadows of people and cars that move. Untested on this engine: the game reads it, but what it changes here is not confirmed. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: &[("default", "Game's own"), ("off", "Off"), ("on", "On")], quiet: 0, on: None },
    Opt { key: "LARP_TITLE_OBJECT_DISTANCE", label: "Object detail distance", help: "How far away objects keep their detail. 1 is the game's normal; higher costs more processor and graphics time. Untested on this engine: the game reads it, but what it changes here is not confirmed. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: TITLE_DISTANCE, quiet: 0, on: None },
    Opt { key: "LARP_TITLE_GRASS_DISTANCE", label: "Grass distance", help: "How far away grass is drawn in detail. 1 is the game's normal. Untested on this engine: the game reads it, but what it changes here is not confirmed. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: TITLE_DISTANCE, quiet: 0, on: None },
    Opt { key: "LARP_TITLE_TEXTURE_DISTANCE", label: "Texture detail distance", help: "How far away textures stay sharp. 1 is the game's normal; higher uses more graphics memory. Untested on this engine: the game reads it, but what it changes here is not confirmed. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: TITLE_DISTANCE, quiet: 0, on: None },
    Opt { key: "LARP_TITLE_TEXTURE_STREAMING", label: "Texture streaming", help: "Quality of the texture streaming. Untested on this engine: the game reads it, but what it changes here is not confirmed. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: TITLE_QUALITY, quiet: 0, on: None },
    Opt { key: "LARP_TITLE_TEXTURE_LOADS", label: "Texture loads a frame", help: "How many textures can sharpen each frame. More fills in blurry textures sooner and can hitch on a fast drive. Untested on this engine: the game reads it, but what it changes here is not confirmed. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: &[("default", "Game's own"), ("1", "1"), ("2", "2"), ("5", "5"), ("10", "10"), ("20", "20"), ("40", "40")], quiet: 0, on: None },
    Opt { key: "LARP_TITLE_HD_CARS", label: "High-detail cars", help: "How many cars are drawn in high detail at once. Untested on this engine: the game reads it, but what it changes here is not confirmed. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: &[("default", "Game's own"), ("0", "0"), ("1", "1"), ("2", "2"), ("3", "3"), ("4", "4"), ("6", "6"), ("8", "8")], quiet: 0, on: None },
    Opt { key: "LARP_TITLE_TREES", label: "Trees", help: "Quality of trees. Untested on this engine: the game reads it, but what it changes here is not confirmed. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: TITLE_QUALITY, quiet: 0, on: None },
    Opt { key: "LARP_TITLE_WATER", label: "Water", help: "Quality of water. Untested on this engine: the game reads it, but what it changes here is not confirmed. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: TITLE_QUALITY, quiet: 0, on: None },
    Opt { key: "LARP_TITLE_PARTICLES", label: "Particles", help: "Quality of smoke, sparks, dust and other particles. Untested on this engine: the game reads it, but what it changes here is not confirmed. Game's own leaves the game's value. The in-game F10 menu has the same setting; what you pick there shows here after you play.", choices: TITLE_QUALITY, quiet: 0, on: None },
    Opt { key: "LARP_DLSS5_PASSES", label: "DLSS 5 passes", help: "How many times DLSS 5 runs on each frame. Each extra pass runs the model again on the last pass's picture, for a stronger look. 1 is the normal single pass. Each extra pass costs about as much graphics time as the first, and more graphics memory, so 2 or more lowers the frame rate. The strength of passes 2 to 4 is set in the add-on's in-game panel. Only the RenoDX DLSS 5 add-on reads this.", choices: &[("1", "1 normal"), ("2", "2"), ("3", "3"), ("4", "4 max")], quiet: 0, on: None },
    Opt { key: "LARP_DSTORAGE_RAM_CACHE_MIB", label: "RAM cache", help: "Reuses decoded game data in system RAM. Auto follows your graphics profile and system memory. Manual sizes are upper limits. The cache can shrink when Windows needs memory.", choices: &[("", "Off"), ("auto", "Auto"), ("256", "256 MiB"), ("512", "512 MiB"), ("768", "768 MiB"), ("1024", "1 GiB"), ("2048", "2 GiB"), ("4096", "4 GiB")], quiet: 0, on: None },
    Opt { key: "LARP_WINDOW_MODE", label: "Display mode", help: "Applies when you next press Play. Windowed has a title bar and borders. Borderless window fills the monitor without borders. Fullscreen asks Windows for fullscreen presentation; borderless is used if it is unavailable. Your rendering resolution stays the same.", choices: &[("windowed", "Windowed"), ("borderless", "Borderless window"), ("fullscreen", "Fullscreen")], quiet: 0, on: None },
    Opt { key: "LARP_TARGETED_BARRIERS", label: "Targeted GPU barriers", help: "Experimental. Limits some GPU waits to the buffers being copied. Turn off if textures flicker or disappear. Applies on the next launch.", choices: OFF_ON_EMPTY, quiet: 0, on: Some(1) },
    Opt { key: "LARP_RR", label: "DLSS Ray Reconstruction", help: "Experimental adaptive reflections use the game's reflection quality. Choose Reflections on this tab to adjust it. Requires hardware ray tracing and NVIDIA DLSS. Applies on the next launch.", choices: OFF_ON_EMPTY, quiet: 0, on: Some(1) },
    Opt { key: "LARP_FRAME_WARP", label: "Reflex 2 Frame Warp", help: "Experimental. Uses late camera input to reduce aiming delay. Requires the NVIDIA Frame Warp runtime, DLSS, Reflex On or Boost and frame generation Off. Applies on the next launch.", choices: OFF_ON_EMPTY, quiet: 0, on: Some(1) },
    Opt { key: "LARP_VSYNC", label: "VSync", help: "Off lets the game present frames as soon as they are ready. On waits for the next monitor refresh. Half refresh waits for every second refresh, up to 30 FPS on a 60 Hz display. DLSS frame generation may use full refresh instead. Applies on the next launch.", choices: &[("0", "Off"), ("1", "On"), ("2", "Half refresh")], quiet: 0, on: None },
    Opt { key: "K9_CARD_BUDGET_MB", label: "Video memory budget", help: "Sets a lower working budget for the renderer when other apps share your GPU. Windows can still assign less. This is a target, not a hard limit. Auto follows Windows.", choices: &[("", "Auto"), ("4096", "4 GiB"), ("6144", "6 GiB"), ("8192", "8 GiB"), ("10240", "10 GiB"), ("12288", "12 GiB"), ("14336", "14 GiB"), ("16384", "16 GiB"), ("20480", "20 GiB"), ("24576", "24 GiB"), ("32768", "32 GiB")], quiet: 0, on: None },
    Opt { key: "LARP_CARD_HOLD_MB", label: "VRAM headroom", help: "Leaves extra room inside the budget for add-ons. Auto accounts for the DLSS 5 add-on. More headroom can cause extra texture uploads. The engine limits this to a quarter of the budget.", choices: &[("", "Auto"), ("0", "None"), ("512", "512 MiB"), ("1024", "1 GiB"), ("1536", "1.5 GiB"), ("2048", "2 GiB")], quiet: 0, on: None },
    Opt { key: "LARP_RT_STRUCT_CACHE_MB", label: "Ray tracing cache", help: "Keeps recently used geometry ready for ray tracing. Auto uses 1 GiB. Smaller caches free memory but can cause rebuilds while driving.", choices: &[("", "Auto"), ("512", "512 MiB"), ("768", "768 MiB"), ("1024", "1 GiB"), ("1536", "1.5 GiB"), ("2048", "2 GiB")], quiet: 0, on: None },
    Opt { key: "LARP_MIP_SOFT_CAP", label: "Trim idle textures", help: "Reclaims old, unused texture copies when the cache grows. Keeps the selected texture quality. Revisiting an area may require another upload. Auto follows the rendering profile.", choices: AUTO_ON_OFF, quiet: 0, on: None },
    Opt { key: "LARP_ALIAS_SHARE", label: "Share GPU allocations", help: "Experimental. Lets compatible resources reuse GPU memory. Try Off if objects flicker or textures go missing. Auto uses your graphics profile and GPU budget.", choices: AUTO_ON_OFF, quiet: 0, on: None },
    Opt { key: "LARP_RESIDENCY_PRIORITY", label: "GPU memory priority", help: "Asks Windows to keep frequently used GPU resources in video memory first. Auto uses the engine default, which enables priorities on supported devices.", choices: AUTO_ON_OFF, quiet: 0, on: None },
    Opt { key: "LARP_D16_BIAS", label: "Headlight shadow fix", help: "Corrects shadow depth when the game uses a 16-bit shadow map. Auto enables the fix. Try Off if headlight shadows appear detached from objects.", choices: AUTO_ON_OFF, quiet: 0, on: None },
    Opt { key: "LARP_DSTORAGE_CACHE_GB", label: "Disk cache limit", help: "Limits new decoded texture data kept on disk between runs. Auto allows up to 256 GiB. Lowering this limit leaves existing files in place. Read only stops new entries.", choices: &[("", "Auto"), ("0", "Read only"), ("8", "8 GiB"), ("16", "16 GiB"), ("32", "32 GiB"), ("64", "64 GiB"), ("128", "128 GiB"), ("256", "256 GiB")], quiet: 0, on: None },
];

/// An off-on switch whose off step sends nothing.
const OFF_ON_EMPTY: &[(&str, &str)] = &[("", "Off"), ("1", "On")];

/// Rows only the streamer reads. Each is sent by `streamer_env` when its step
/// has a value; Leila's page leaves them out.
pub(super) const STREAMER_ONLY: [&str; 20] = [
    "LARP_SUBRENDER_WORKERS",
    "LARP_PRESENT_SIZE",
    "LARP_PERF_OVERLAY",
    "LARP_DLSS_MIP_BIAS",
    "LARP_KEEP_GAME_TAA",
    "LARP_DLSS_REACTIVE",
    "LARP_MOUSE_SENS",
    "LARP_DSTORAGE_RAM_CACHE_MIB",
    "LARP_WINDOW_MODE",
    "LARP_TARGETED_BARRIERS",
    "LARP_RR",
    "LARP_FRAME_WARP",
    "LARP_VSYNC",
    "LARP_CARD_HOLD_MB",
    "LARP_RT_STRUCT_CACHE_MB",
    "LARP_MIP_SOFT_CAP",
    "LARP_ALIAS_SHARE",
    "LARP_RESIDENCY_PRIORITY",
    "LARP_D16_BIAS",
    "LARP_DSTORAGE_CACHE_GB",
];

/// The game's quality levels as the engine's settings file writes them.
const TITLE_QUALITY: &[(&str, &str)] =
    &[("default", "Game's own"), ("low", "Low"), ("medium", "Medium"), ("high", "High"), ("ultra", "Ultra")];

/// A detail distance scale.
const TITLE_DISTANCE: &[(&str, &str)] = &[
    ("default", "Game's own"),
    ("0.25", "0.25"),
    ("0.5", "0.5"),
    ("0.75", "0.75"),
    ("1", "1 normal"),
    ("1.5", "1.5"),
    ("2", "2"),
    ("4", "4"),
];

/// The game's own settings the engine puts into the title: each row, its key
/// in the engine's settings file (`<data>\<title id>\settings.ini`, which the
/// engine's F10 menu writes too), and whether that key is on the file's
/// `[picture]` page (read in the title's code) or its `[untested]` one. A
/// row's values are the file's own, and `default` leaves the title's value.
const TITLE_SETTINGS: [(&str, &str, bool); 22] = [
    ("LARP_TITLE_MOTION_BLUR", "motion_blur", true),
    ("LARP_TITLE_MOTION_BLUR_SCALE", "motion_blur_scale", true),
    ("LARP_TITLE_GAMMA", "gamma", true),
    ("LARP_TITLE_SUN_SHADOWS", "directional_shadow_quality", false),
    ("LARP_TITLE_LOCAL_SHADOWS", "local_shadow_quality", false),
    ("LARP_TITLE_SOFT_SHADOWS", "shadow_soft_shadows", false),
    ("LARP_TITLE_SEE_THROUGH_SHADOWS", "shadow_alpha_shadow_quality", false),
    ("LARP_TITLE_GI", "global_illumination_quality", false),
    ("LARP_TITLE_REFLECTIONS", "reflection_quality", false),
    ("LARP_TITLE_VOLUMETRICS", "volumetrics_quality", false),
    ("LARP_TITLE_RT_SUN", "rt_directional_shadows", false),
    ("LARP_TITLE_RT_LOCAL", "rt_local_shadows", false),
    ("LARP_TITLE_RT_MOVING", "rt_dynamic_shadows", false),
    ("LARP_TITLE_OBJECT_DISTANCE", "lod_scale", false),
    ("LARP_TITLE_GRASS_DISTANCE", "grass_lod", false),
    ("LARP_TITLE_TEXTURE_DISTANCE", "tex_lod_scale_global", false),
    ("LARP_TITLE_TEXTURE_STREAMING", "texture_streaming_quality", false),
    ("LARP_TITLE_TEXTURE_LOADS", "max_tex_upgrades_per_frame", false),
    ("LARP_TITLE_HD_CARS", "vehicle_hd_count", false),
    ("LARP_TITLE_TREES", "tree_quality", false),
    ("LARP_TITLE_WATER", "water_quality", false),
    ("LARP_TITLE_PARTICLES", "particle_quality", false),
];

/// A row only the streamer reads: an engine switch or one of the game's own
/// settings. Leila's page leaves them out.
pub(super) fn streamer_only(key: &str) -> bool {
    key == "K9_CARD_BUDGET_MB" || STREAMER_ONLY.contains(&key) || key.starts_with("LARP_TITLE_")
}

/// The engine's settings file for the game, once the engine has made it at
/// the game's first start (the launcher never makes it).
pub(super) fn title_settings_ini() -> Option<PathBuf> {
    let data = leila_home().ok()?.join("data");
    std::fs::read_dir(data).ok()?.flatten().map(|e| e.path().join("settings.ini")).find(|p| p.is_file())
}

/// Local tone and Detail: 0 to 2, where 1 is NVIDIA's own.
const DLSS5_AMOUNTS: &[(&str, &str)] = &[("0", "0"), ("0.25", "0.25"), ("0.45", "0.45"), ("0.5", "0.5"), ("0.7", "0.7"), ("0.75", "0.75"), ("1", "1 normal"), ("1.25", "1.25"), ("1.5", "1.5"), ("1.75", "1.75"), ("2", "2 max")];

/// The DLSS 5 rows after its switch, in the order the engine reads them.
pub(super) const DLSS5_SETTINGS: [&str; 9] = [
    "LARP_DLSS5_STRENGTH",
    "LARP_DLSS5_STYLE",
    "LARP_DLSS5_PRESET",
    "LARP_DLSS5_TONE",
    "LARP_DLSS5_STRUCTURE",
    "LARP_DLSS5_FACES",
    "LARP_DLSS5_SKIN",
    "LARP_DLSS5_UI",
    "LARP_DLSS5_WHITE",
];

pub(super) const TUNE_N: usize = OPTS.len();

pub(super) fn tune_default() -> [u8; TUNE_N] {
    let mut tune = [0u8; TUNE_N];
    for (i, opt) in OPTS.iter().enumerate() {
        tune[i] = opt.quiet;
    }
    tune
}

pub(super) fn opt_at(key: &str) -> usize {
    OPTS.iter().position(|o| o.key == key).unwrap_or(0)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Choices {
    pub exe: String,
    pub res: usize,
    pub dlss: usize,
    pub dlss_fg: usize,
    /// Frames per second asked of the title. `1000` is Leila's uncapped value.
    pub fps: String,
    pub series_s: bool,
    /// Hardware DXR. Software tracing is `software_rt`, and only when this is off.
    pub ray_tracing: bool,
    pub software_rt: bool,
    pub pool_small: bool,
    pub skip_asserts: bool,
    pub skip_intro: bool,
    pub mnk: bool,
    pub mouse_capture: bool,
    pub ime_english: bool,
    /// Index into [`FG_TYPES`]. DLSS is the NVIDIA default.
    pub fg_type: usize,
    /// Index into each [`OPTS`] choice list. Quiet entries are not sent.
    pub tune: [u8; TUNE_N],
    /// Saved typed overrides. The menu no longer asks for names; a leftover line still applies.
    pub extra: String,
}

impl Default for Choices {
    fn default() -> Self {
        Choices {
            exe: String::new(),
            res: 0,
            dlss: 3,
            dlss_fg: 1,
            fps: "60".into(),
            series_s: false,
            ray_tracing: true,
            software_rt: false,
            pool_small: true,
            skip_asserts: true,
            skip_intro: true,
            mnk: true,
            mouse_capture: true,
            ime_english: true,
            fg_type: 1,
            tune: tune_default(),
            extra: String::new(),
        }
    }
}

pub(super) fn lines(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect()
}

pub(super) fn with_line(text: &str, key: &str, value: &str) -> String {
    let mut out: Vec<&str> =
        text.lines().filter(|l| l.split_once('=').is_none_or(|(k, _)| k.trim() != key)).collect();
    let line = format!("{key}={value}");
    out.push(&line);
    out.join("\n") + "\n"
}

fn without_line(text: &str, key: &str) -> String {
    let out: Vec<&str> =
        text.lines().filter(|l| l.split_once('=').is_none_or(|(k, _)| k.trim() != key)).collect();
    if out.is_empty() {
        String::new()
    } else {
        out.join("\n") + "\n"
    }
}

fn on(map: &BTreeMap<String, String>, key: &str, unset: bool) -> bool {
    map.get(key).map_or(unset, |v| v == "1")
}

/// The old menu stored a frame interval in milliseconds. 33.333 was its
/// untouched default. An explicit fps selection takes priority.
fn fps_from_saved(own: &BTreeMap<String, String>, menu: &BTreeMap<String, String>) -> String {
    if let Some(fps) = own.get("fps") {
        if CAPS.iter().any(|(v, _)| v == fps) || fps.parse::<u32>().is_ok() {
            return fps.clone();
        }
    }
    let Some(ms) = menu.get("frame_interval_ms").and_then(|v| v.parse::<f64>().ok()) else {
        return "60".into();
    };
    if (ms - 22.222).abs() < 0.05 {
        "45".into()
    } else if (ms - 20.0).abs() < 0.05 {
        "50".into()
    } else if (ms - 25.0).abs() < 0.05 {
        "40".into()
    } else if ms <= 0.05 {
        "1000".into()
    } else if (ms - 8.333).abs() < 0.05 {
        "120".into()
    } else if (ms - 16.667).abs() < 0.05 {
        "60".into()
    } else {
        // 33.333 was the old menu default, not a separate 30 fps choice.
        "60".into()
    }
}

/// Sizes the title will actually open. Anything else is snapped to one of these.
const PICTURE_SIZES: [(u32, u32); 5] =
    [(3840, 2160), (2560, 1440), (1920, 1080), (1664, 936), (1280, 720)];

/// The largest picture size that fits the monitor the launcher window is on.
pub(super) fn monitor_picture() -> String {
    let (mw, mh) = monitor_span().unwrap_or((1920, 1080));
    let (w, h) = PICTURE_SIZES
        .into_iter()
        .filter(|(w, h)| *w <= mw && *h <= mh)
        .max_by_key(|(w, h)| w.saturating_mul(*h))
        .unwrap_or((1280, 720));
    format!("{w}x{h}")
}

/// The monitor under the foreground window, in pixels. None when it cannot be read.
fn monitor_span() -> Option<(u32, u32)> {
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromWindow,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    unsafe {
        let hwnd = GetForegroundWindow();
        let flag = if hwnd.is_null() { MONITOR_DEFAULTTOPRIMARY } else { MONITOR_DEFAULTTONEAREST };
        let monitor = MonitorFromWindow(hwnd, flag);
        if monitor.is_null() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..std::mem::zeroed()
        };
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return None;
        }
        let w = info.rcMonitor.right.saturating_sub(info.rcMonitor.left);
        let h = info.rcMonitor.bottom.saturating_sub(info.rcMonitor.top);
        (w >= 640 && h >= 480).then_some((w as u32, h as u32))
    }
}

/// The paw beside this program. The engine loads it itself (`LEILA_ICON`).
fn paw_icon_file() -> Option<String> {
    beside_launcher("paw.ico").map(|path| path.to_string_lossy().into_owned())
}

/// A file beside this program, when it is there.
fn beside_launcher(name: &str) -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let path = exe.parent()?.join(name);
    path.is_file().then_some(path)
}

impl Choices {
    /// Saved profiles omit switches at their quiet value. Only a new profile
    /// should inherit these settings, never a missing key in an existing one.
    pub(super) fn native_1440() -> Self {
        Self::read(
            "res=1440\nfps=60\nseries_s=0\nray_tracing=1\n\
             LARP_REFLEX=off\nLARP_PERF_OVERLAY=1\nLARP_TITLE_MOTION_BLUR=on\n\
             LARP_WINDOW_MODE=borderless\nLARP_SUBRENDER_WORKERS=5\n\
             LARP_DSTORAGE_RAM_CACHE_MIB=auto\nLARP_TARGETED_BARRIERS=1\n",
            "dlss_enabled=1\ndlss_mode=dlaa\ndlss_framegen=0\n",
        )
    }

    pub(super) fn read(own: &str, menu: &str) -> Choices {
        let (own, menu) = (lines(own), lines(menu));
        let mut c = Choices::default();
        c.exe = own.get("exe").cloned().unwrap_or_default();
        c.extra = own.get("extra").cloned().unwrap_or_default();
        if c.extra.contains("VICTORY_") && !c.extra.contains("LEILA_") {
            c.extra.clear();
        }
        c.series_s = on(&own, "series_s", c.series_s);
        c.ray_tracing = on(&own, "ray_tracing", c.ray_tracing);
        c.software_rt = on(&own, "software_rt", c.software_rt);
        c.pool_small = on(&own, "pool_small", c.pool_small);
        c.skip_asserts = on(&own, "skip_asserts", c.skip_asserts);
        c.skip_intro = on(&own, "skip_intro", c.skip_intro);
        c.mnk = on(&own, "mnk", c.mnk);
        c.mouse_capture = on(&own, "mouse_capture", c.mouse_capture);
        c.ime_english = on(&own, "ime_english", c.ime_english);
        if let Some(kind) = own.get("fg_type") {
            c.fg_type = FG_TYPES.iter().position(|k| k == kind).unwrap_or(c.fg_type);
        }
        for (i, opt) in OPTS.iter().enumerate() {
            if let Some(v) = own.get(opt.key) {
                if let Some(at) = opt.choices.iter().position(|(val, _)| *val == v) {
                    c.tune[i] = at as u8;
                }
            }
        }
        if !own.contains_key("LARP_WINDOW_MODE") && own.get("LEILA_FULLSCREEN").is_some_and(|v| v == "1") {
            c.tune[opt_at("LARP_WINDOW_MODE")] = 1;
        }
        if let Some(res) = own.get("res") {
            c.res = RESOLUTIONS.iter().position(|(k, _)| k == res).unwrap_or(0);
        }
        c.dlss = if menu.get("dlss_enabled").is_some_and(|v| v == "0") {
            0
        } else {
            menu.get("dlss_mode").and_then(|v| DLSS_MODES.iter().position(|k| k == v)).unwrap_or(c.dlss)
        };
        c.dlss_fg = menu.get("dlss_framegen").and_then(|v| v.parse::<usize>().ok()).map_or(0, |v| {
            if (2..=6).contains(&v) {
                v - 1
            } else if v == 1 {
                1
            } else {
                0
            }
        });
        c.fps = fps_from_saved(&own, &menu);
        c
    }

    pub(super) fn own(&self) -> String {
        let bit = |b: bool| if b { "1" } else { "0" };
        let res = RESOLUTIONS.get(self.res).map_or("1080to1440", |(k, _)| *k);
        let all = [
            ("exe", self.exe.as_str()),
            ("res", res),
            ("fps", self.fps.as_str()),
            ("series_s", bit(self.series_s)),
            ("ray_tracing", bit(self.ray_tracing)),
            ("software_rt", bit(self.software_rt)),
            ("pool_small", bit(self.pool_small)),
            ("skip_asserts", bit(self.skip_asserts)),
            ("skip_intro", bit(self.skip_intro)),
            ("mnk", bit(self.mnk)),
            ("mouse_capture", bit(self.mouse_capture)),
            ("ime_english", bit(self.ime_english)),
            ("fg_type", self.fg_key()),
            ("extra", self.extra.as_str()),
        ];
        let mut text: String =
            all.iter().map(|(k, v)| format!("{k}={}\n", v.replace(['\r', '\n'], " "))).collect();
        for (i, opt) in OPTS.iter().enumerate() {
            let at = self.tune[i] as usize;
            if at == opt.quiet as usize && opt.key != "LARP_WINDOW_MODE" {
                continue;
            }
            let value = opt.choices.get(at).map_or("", |(v, _)| *v);
            text.push_str(&format!("{}={}\n", opt.key, value.replace(['\r', '\n'], " ")));
        }
        text
    }

    pub(super) fn menu(&self, old: &str) -> String {
        let mut text = with_line(old, "dlss_enabled", if self.dlss == 0 { "0" } else { "1" });
        text = with_line(&text, "dlss_mode", DLSS_MODES[self.dlss.min(DLSS_MODES.len() - 1)]);
        let fg = if self.dlss_fg == 0 { 0 } else { self.dlss_fg + 1 };
        text = with_line(&text, "dlss_framegen", &fg.to_string());
        text = with_line(&text, "fsr_profile", "off");
        text = with_line(&text, "fsr_framegen", "0");
        let ms = match self.fps.as_str() {
            "30" => "33.333",
            "40" => "25.000",
            "45" => "22.222",
            "50" => "20.000",
            "60" => "16.667",
            "120" => "8.333",
            _ => "0.000",
        };
        with_line(&text, "frame_interval_ms", ms)
    }

    fn dlss_mode(&self) -> &'static str {
        DLSS_MODES[self.dlss.min(DLSS_MODES.len() - 1)]
    }

    /// Intel XeSS is one of the steps after DLAA. DLSS stays the default.
    pub(super) fn xess(&self) -> bool {
        self.dlss != 0 && self.dlss_mode().starts_with("xess-")
    }

    /// The old engine's `--dlss` names. A XeSS step is the matching DLSS
    /// size there, because that engine has no XeSS.
    fn leila_dlss_mode(&self) -> &'static str {
        match self.dlss_mode() {
            "xess-quality" => "quality",
            "xess-balanced" => "balanced",
            "xess-performance" => "performance",
            "xess-ultraperformance" => "ultraperformance",
            "xess-native" => "dlaa",
            other => other,
        }
    }

    /// Folder that holds `libxess.dll`, beside the engine.
    fn xess_dir() -> Option<PathBuf> {
        let dir = engine_path().parent()?.to_path_buf();
        dir.join("libxess.dll").is_file().then_some(dir)
    }

    fn res_key(&self) -> &'static str {
        RESOLUTIONS.get(self.res).map_or("1080to1440", |(k, _)| *k)
    }

    /// The Leila engine (`darner play`) takes 1440, 1080to1440 and 4k only.
    /// 1440 to 4K is its 4k: the stock 3840x2160 output, whose own upscaler
    /// draws the scene at two thirds of it, 2560x1440. This monitor uses the
    /// nearest of those to the screen the window is on.
    fn leila_res(&self) -> &'static str {
        match self.res_key() {
            "1440to4k" => "4k",
            "monitor" => match monitor_picture().as_str() {
                "3840x2160" => "4k",
                "2560x1440" => "1440",
                _ => "1080to1440",
            },
            key => key,
        }
    }

    /// The DLSS mode that sets the scene's size. 1440 to 4K always draws a
    /// 2560x1440 scene for a 3840x2160 picture, which is Quality's share,
    /// whatever the DLSS row says. Otherwise the row's own mode.
    fn scene_mode(&self) -> &'static str {
        if self.res_key() == "1440to4k" && self.dlss != 0 {
            "quality"
        } else {
            self.dlss_mode()
        }
    }

    fn fps_arg(&self) -> &str {
        if CAPS.iter().any(|(v, _)| *v == self.fps) {
            &self.fps
        } else {
            "60"
        }
    }

    fn fg_key(&self) -> &'static str {
        FG_TYPES.get(self.fg_type).copied().unwrap_or("dlss")
    }

    fn framegen_times(&self) -> u32 {
        if self.dlss == 0 || self.dlss_fg == 0 {
            0
        } else {
            (self.dlss_fg + 1) as u32
        }
    }

    /// Arguments for `darner.exe play`. Hardware ray tracing when the switch is on.
    pub(super) fn play_args(&self, game: &Path) -> Vec<String> {
        let mut args = vec![
            "play".into(),
            game.display().to_string(),
            "--res".into(),
            self.leila_res().into(),
            "--dlss".into(),
            self.leila_dlss_mode().into(),
            "--fps".into(),
            self.fps_arg().into(),
            "--fg-type".into(),
            self.fg_key().into(),
        ];
        if self.series_s {
            args.push("--series-s".into());
        }
        let times = self.framegen_times();
        if times >= 2 {
            args.push("--framegen".into());
            args.push(times.to_string());
        }
        let mut set = |k: &str, v: &str| {
            args.push("--set".into());
            args.push(format!("{k}={v}"));
        };
        if self.ray_tracing {
            set("LEILA_HW_RT", "1");
            set("LEILA_MENU_RT", "hardware");
            set("LEILA_EXACT64", "1");
        } else if self.software_rt {
            set("LEILA_HW_RT", "0");
            set("LEILA_MENU_RT", "software");
            set("LEILA_BVH_BUILDER", "1");
            set("LEILA_EXACT64", EXACT64_OFF);
        } else {
            set("LEILA_HW_RT", "0");
            set("LEILA_MENU_RT", "off");
            set("LEILA_EXACT64", EXACT64_OFF);
        }
        set("LEILA_POOL_SMALL", if self.pool_small { "1" } else { "0" });
        set("LEILA_SKIP_TITLE_ASSERTS", if self.skip_asserts { "1" } else { "0" });
        set("LEILA_SKIP_BINK", if self.skip_intro { "1" } else { "0" });
        set("LEILA_MNK", if self.mnk { "1" } else { "0" });
        set("LEILA_MOUSE_CAPTURE", if self.mouse_capture { "1" } else { "0" });
        set("LEILA_IME_ENGLISH", if self.ime_english { "1" } else { "0" });
        set("LEILA_MENU_RES", self.leila_res());
        set("LEILA_MENU_CONSOLE", if self.series_s { "series-s" } else { "series-x" });
        set("LEILA_MENU_DLSS", self.leila_dlss_mode());
        set("LEILA_MENU_FRAMEGEN", &times.to_string());
        set("LEILA_MENU_FG_TYPE", self.fg_key());
        set("LEILA_MENU_FPS", self.fps_arg());
        set("LEILA_MENU_SETTINGS_VERSION", "2");
        set("LEILA_MENU_AUTO_OFFERED", "1");
        if let Some(dir) = streamline_dir() {
            set("LEILA_STREAMLINE_DIR", &dir.to_string_lossy());
        }
        for (k, v) in extra(&self.extra) {
            set(&k, &v);
        }
        for (i, opt) in OPTS.iter().enumerate() {
            let at = self.tune[i] as usize;
            if at == opt.quiet as usize || sent_after_the_loop(opt.key) {
                continue;
            }
            let value = opt.choices.get(at).map_or("", |(v, _)| *v);
            set(opt.key, value);
        }
        // The stick reads the pointer each sample. Warping it back on every sample
        // locked the window, so the hook hides the pointer and leaves it where it is.
        self.set_mouse_look(&mut set);
        // Core Ultra 9 285K: the game pins its busiest threads to processors
        // 0-7, and on this chip those numbers include slow cores. `fast` puts
        // them on the eight fast cores. Leaving it to Windows was the better
        // measured choice on a 13900K, where 0-7 are already fast.
        set("LEILA_TITLE_AFFINITY", "fast");
        set("LEILA_TITLE_SLOW_SPREAD", "1");
        // 82% of the card's budget is the memory-tier ceiling. The engine
        // already places textures and keeps the spare for the driver.
        let room = self.memory_tier_percent();
        set("LEILA_TEXTURE_ROOM_PERCENT", room);
        set("LEILA_TEX_PARK_PERCENT", room);
        // The submitting thread's write-watch reset stops every processor.
        // On asks without that reset. The engine already has the path; Off
        // leaves the key unset, which is the engine's older ask.
        if self.ask_fast_on() {
            set("LEILA_ASK_FAST", "1");
        }
        // The card waits on this thread. The check for the frames already
        // lined up runs beside the one being finished.
        if self.ask_line_on() {
            set("LEILA_ASK_LINE", "1");
        }
        // Sections are reserved and committed per view unless this is set.
        // On commits each section when it is made, which is this engine's
        // whole-memory path for the pools ray tracing builds into.
        if self.whole_sections_on() {
            set("LEILA_XMEM_SEC_COMMIT", "1");
        }
        // The engine bakes an 8 ms cap. Off has to send 0 or that cap stays
        // and a cutscene's pictures wait for later frames.
        if self.texture_cap_off() {
            set("LEILA_TEXSPK_PASS_MS", "0");
        }
        // The card past its line used to keep the short upload window, so
        // pictures already on the card stayed due for minutes.
        if self.catchup_full_on() {
            set("LEILA_TEXTURE_CATCHUP_FULL", "1");
        }
        if self.refresh_within_on() {
            set("LEILA_REFRESH_WITHIN", "1");
        }
        if self.direct_constants_on() {
            set("LEILA_DIRECT_DYNAMIC_CBV", "1");
        }
        // The engine loads this in its own process. A handle made here is not valid there.
        if let Some(icon) = paw_icon_file() {
            set("LEILA_ICON", &icon);
        }
        // Stops `play` from opening its own shader window. This menu runs preload itself.
        set("LEILA_FIRST_START_PRELOAD", "0");
        args
    }

    /// Arguments for the streamer binary (`larp run`). It has no `play` command
    /// and does not read `LEILA_*` keys. The title's own stream budget is left
    /// alone: a lower budget would drop texture levels.
    pub(super) fn streamer_args(&self, game: &Path) -> Vec<String> {
        let console = if self.series_s { "series-s" } else { "series-x" };
        let mut args = vec![
            "run".into(),
            game.display().to_string(),
            "--execute".into(),
            "--console".into(),
            console.into(),
        ];
        let budget = self.tune_raw("K9_CARD_BUDGET_MB");
        if !budget.is_empty() {
            args.extend(["--card-budget".into(), budget.into()]);
        }
        if self.skip_intro {
            args.push("--".into());
            args.push("-skipToIIS".into());
        }
        args
    }

    /// Environment the streamer actually applies. Hardware ray tracing is the
    /// host path when the card can do it. This binary has no off switch, and
    /// `LARP_RT_WHOLE` is not set.
    pub(super) fn streamer_env(&self) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        env.insert("LARP_FRAME_RATE".into(), self.fps_arg().into());
        env.insert("LARP_RESOLUTION".into(), self.streamer_resolution().into());
        if self.dlss == 0 {
            env.insert("LARP_UPSCALER".into(), "off".into());
        } else if self.xess() {
            env.insert("LARP_UPSCALER".into(), "xess".into());
            env.insert("LARP_UPSCALER_SCALE".into(), self.streamer_scale().into());
            if let Some(dir) = Self::xess_dir() {
                env.insert("LARP_XESS_PATH".into(), dir.to_string_lossy().into_owned());
            }
        } else {
            env.insert("LARP_UPSCALER".into(), "dlss".into());
            env.insert("LARP_UPSCALER_SCALE".into(), self.streamer_scale().into());
            env.insert("LARP_DLSS_PRESET".into(), self.streamer_preset().into());
        }
        // DLSS 5 runs on DLSS's enlarged picture, so it needs DLSS on.
        if self.dlss5() {
            env.insert("LARP_DLSS5".into(), "on".into());
            for key in DLSS5_SETTINGS {
                env.insert(key.into(), self.tune_value(key).into());
            }
        } else {
            env.insert("LARP_DLSS5".into(), "off".into());
        }
        env.insert("LARP_FRAME_GENERATION".into(), self.streamer_framegen().into());
        env.insert("LARP_FRAME_GENERATOR".into(), self.streamer_generator().into());
        let scene_1440 = self.res_key() == "1440" && !self.series_s;
        let native_1440 = scene_1440 && self.streamer_framegen() == "off";
        let mode = self.scene_mode();
        if scene_1440 && (self.streamer_framegen() == "off" || self.apex_active()) {
            for (key, value) in [("LARP_PRESENT_SIZE", "scene"), ("LARP_SCENE_UI_BOX", "1")] {
                if std::env::var_os(key).is_none() {
                    env.insert(key.into(), value.into());
                }
            }
        }
        if native_1440 {
            if mode == "quality" && std::env::var_os("LARP_ALIAS_SHARE").is_none() {
                env.insert("LARP_ALIAS_SHARE".into(), "1".into());
            }
            if matches!(mode, "quality" | "dlaa") && std::env::var_os("LARP_MIP_SOFT_CAP").is_none() {
                env.insert("LARP_MIP_SOFT_CAP".into(), "1".into());
            }
            if mode == "dlaa" {
                // On this route a second direct queue costs more in fence waits than it overlaps.
                for key in ["LARP_BATCH_SPLIT", "LARP_ONE_QUEUE"] {
                    if std::env::var_os(key).is_none() {
                        env.insert(key.into(), "1".into());
                    }
                }
            }
        }
        if scene_1440 && mode == "quality" && self.fg_key() == "dlss"
            && self.streamer_framegen() == "2x" && self.tune_value("LARP_REFLEX") == "boost"
            && std::env::var_os("LARP_REFLEX_MARKER_OPT").is_none()
        {
            env.insert("LARP_REFLEX_MARKER_OPT".into(), "1".into());
        }
        env.insert("LARP_SHARPENING".into(), self.streamer_sharpen());
        env.insert("LARP_REFLEX".into(), self.tune_value("LARP_REFLEX").into());
        env.insert("K9_INITIAL_MOTION_BLUR".into(), self.tune_raw("LARP_TITLE_MOTION_BLUR").into());
        for key in STREAMER_ONLY {
            if key == "LARP_RR" && !self.ray_reconstruction_available() {
                continue;
            }
            if key == "LARP_DSTORAGE_RAM_CACHE_MIB" && std::env::var_os(key).is_some() {
                continue;
            }
            if key == "LARP_FRAME_WARP" && self.frame_warp_requirement().is_some() {
                continue;
            }
            let value = self.tune_raw(key);
            if !value.is_empty() {
                let value = if key == "LARP_DSTORAGE_RAM_CACHE_MIB" && value == "auto" && native_1440 {
                    match mode {
                        "dlaa" => "768",
                        "xess-quality" => "1024",
                        _ => value,
                    }
                } else {
                    value
                };
                env.insert(key.into(), value.into());
            }
        }
        env.insert("LARP_PROMPTS".into(), self.streamer_prompts().into());
        env.insert("LARP_TEXTURE_DETAIL".into(), self.streamer_texture().into());
        env.insert("LARP_CORES".into(), self.streamer_cores().into());
        // A freeze of 1.5 s or more is written to the log with every thread's
        // stack (a few a run), so what holds the game can be read afterwards.
        // World entry's own hitch stays under it.
        env.insert("LARP_STALL_MS".into(), "1500".into());
        if self.skip_asserts {
            env.insert("LEILA_SKIP_TITLE_ASSERTS".into(), "1".into());
        }
        if let Ok(home) = leila_home() {
            env.insert("LARP_DATA_DIR".into(), home.join("data").to_string_lossy().into_owned());
            env.insert(
                "LARP_CACHE_DIR".into(),
                home.join("streamer-cache").to_string_lossy().into_owned(),
            );
        }
        if let Some(dir) = streamline_dir() {
            env.insert("LARP_DLSS_PATH".into(), dir.to_string_lossy().into_owned());
        }
        if let Some(icon) = paw_icon_file() {
            env.insert("LEILA_ICON".into(), icon);
        }
        // card-times.on beside the launcher: the next play logs where the card's
        // time went. The engine sums it by pass and prints the heaviest after
        // each frame-rate line. Delete the file to leave frames untimed.
        if beside_launcher("card-times.on").is_some() {
            env.insert("LARP_CARD_TIMES".into(), "1".into());
        }
        if let Some(names) = beside_launcher("shader-names.txt") {
            env.insert("LARP_SHADER_NAMES".into(), names.to_string_lossy().into_owned());
        }
        env
    }

    /// 1080-to-1440 and 1440 both ask the title for 2560x1440. 4K and
    /// 1440 to 4K are 3840x2160. This monitor is the largest size the title
    /// can show that fits the screen the launcher window is on.
    fn streamer_resolution(&self) -> String {
        match self.res_key() {
            "4k" | "1440to4k" => "3840x2160".into(),
            "monitor" => monitor_picture(),
            _ => "2560x1440".into(),
        }
    }

    /// A fraction of the output size. The streamer does not accept the mode's name here.
    fn streamer_scale(&self) -> &'static str {
        match self.scene_mode().trim_start_matches("xess-") {
            "quality" => "0.667",
            "balanced" => "0.58",
            "ultraperformance" => "0.333",
            "dlaa" | "native" => "1",
            _ => "0.5",
        }
    }

    /// The DLSS model row. Default and Auto follow the picture mode, as the
    /// row says: K at DLAA, Quality and Balanced, M at Performance, L at Ultra
    /// Performance. Left unset, the streamer runs M at every mode, the heavier
    /// model at DLAA. A letter is sent as it is.
    pub(super) fn streamer_preset(&self) -> &'static str {
        let at = self.tune[opt_at("LEILA_DLSS_PRESET")] as usize;
        match OPTS[opt_at("LEILA_DLSS_PRESET")].choices.get(at).map_or("", |(v, _)| *v) {
            "k" => "K",
            "j" => "J",
            "m" => "M",
            "l" => "L",
            _ => match self.scene_mode() {
                "performance" => "M",
                "ultraperformance" => "L",
                _ => "K",
            },
        }
    }

    /// Button pictures. Auto shows key caps while Mouse and keyboard is on,
    /// and the title's controller buttons while it is off. Keyboard, Gamepad,
    /// and DualSense send that step.
    fn streamer_prompts(&self) -> &'static str {
        match self.tune_raw("LEILA_CONTROLS") {
            "keyboard" => "keyboard",
            "gamepad" => "gamepad",
            "dualsense" => "dualsense",
            _ => {
                if self.mnk {
                    "keyboard"
                } else {
                    "gamepad"
                }
            }
        }
    }

    /// The fast-cores row. Off lets the title's threads run on every core
    /// (`free`). Every other step binds them, with the frame threads, to the
    /// fast cores (`fast`, the streamer's default): it has no separate helper
    /// or background steps.
    fn streamer_cores(&self) -> &'static str {
        let at = self.tune[opt_at("LEILA_FAST_CORES")] as usize;
        match OPTS[opt_at("LEILA_FAST_CORES")].choices.get(at).map_or("", |(v, _)| *v) {
            "0" => "free",
            "" => "prefer",
            _ => "fast",
        }
    }

    /// The streamer stops at 4x. A 5x or 6x menu step is sent as 4x.
    pub(super) fn streamer_framegen(&self) -> &'static str {
        // Frame generation is DLSS or FSR. A XeSS step leaves it off.
        if self.xess() {
            return "off";
        }
        match self.framegen_times() {
            0 | 1 => "off",
            _ if self.streamer_generator() == "fsr" => "2x",
            2 => "2x",
            3 => "3x",
            _ => "4x",
        }
    }

    pub(super) fn apex_active(&self) -> bool {
        self.fg_type == APEX && self.streamer_framegen() != "off"
    }

    /// Apex intercepts the Streamline DLSS-G input in its own runtime folder.
    pub(super) fn streamer_generator(&self) -> &'static str {
        match self.fg_key() {
            "fsr" | "fsr4" => "fsr",
            _ => "dlss",
        }
    }

    /// This build takes 0 to 1. Off is the quiet sharpen step.
    /// DLSS 5 is switched on and DLSS, which it needs, is on too.
    pub(super) fn dlss5(&self) -> bool {
        self.dlss != 0 && !self.xess() && self.tune_value("LARP_DLSS5") == "1"
    }

    /// Keep this preference when another upscaler temporarily disables it.
    pub(super) fn ray_reconstruction_available(&self) -> bool {
        self.ray_tracing && self.dlss != 0 && !self.xess()
    }

    pub(super) fn frame_warp_requirement(&self) -> Option<&'static str> {
        if self.dlss == 0 || self.xess() {
            Some("Select DLSS on Picture")
        } else if self.streamer_framegen() != "off" {
            Some("Turn frame generation off")
        } else if self.tune_value("LARP_REFLEX") == "off" {
            Some("Set Reflex to On or Boost")
        } else {
            None
        }
    }

    /// The engine's settings file `old` with the game-setting rows' values:
    /// a key the file has gets its row's value in its line's place, and a
    /// key it lacks is added at the end of its section (the section at the
    /// end of the file) unless its row is at `default`, which a missing key
    /// means anyway. Every other line stays, and the line endings are kept.
    pub(super) fn title_settings_text(&self, old: &str) -> String {
        let nl = if old.contains("\r\n") { "\r\n" } else { "\n" };
        let mut lines: Vec<String> = old.lines().map(str::to_owned).collect();
        for (row, key, picture) in TITLE_SETTINGS {
            let value = self.tune_raw(row);
            let line = format!("{key} = {value}");
            if let Some(i) = lines.iter().rposition(|l| ini_entry(l).is_some_and(|(k, _)| k == key)) {
                lines[i] = line;
                continue;
            }
            if value == "default" {
                continue;
            }
            let header = if picture { "[picture]" } else { "[untested]" };
            match lines.iter().position(|l| l.trim() == header) {
                Some(start) => {
                    let end = lines[start + 1..]
                        .iter()
                        .position(|l| l.trim().starts_with('['))
                        .map_or(lines.len(), |n| start + 1 + n);
                    let after = (start + 1..end).rev().find(|&i| ini_entry(&lines[i]).is_some()).unwrap_or(start);
                    lines.insert(after + 1, line);
                }
                None => {
                    lines.push(String::new());
                    lines.push(header.to_owned());
                    lines.push(line);
                }
            }
        }
        let mut text = lines.join(nl);
        text.push_str(nl);
        text
    }

    /// The game-setting rows from the engine's settings file `text`, as its
    /// F10 menu left it: a value of a row's (by name or number, case
    /// ignored) picks that step, and so does a level's number where the row
    /// names its levels (low 0 to ultra 3, off 0 and on 1, as the engine
    /// reads them); a missing key or a value the row lacks leaves it.
    pub(super) fn take_title_settings(&mut self, text: &str) {
        for (key, value) in text.lines().filter_map(ini_entry) {
            let Some((row, _, _)) = TITLE_SETTINGS.iter().find(|(_, k, _)| *k == key) else { continue };
            let i = opt_at(row);
            let choices = OPTS[i].choices;
            let number = value.parse::<f64>().ok();
            let named = choices[1..].iter().all(|(v, _)| v.parse::<f64>().is_err());
            let at = choices
                .iter()
                .position(|(v, _)| {
                    v.eq_ignore_ascii_case(value)
                        || number.is_some_and(|n| v.parse::<f64>().is_ok_and(|w| (w - n).abs() < 1e-4))
                })
                .or_else(|| {
                    let n = number.filter(|n| named && n.fract() == 0.0 && *n >= 0.0)?;
                    Some(n as usize + 1).filter(|&at| at < choices.len())
                });
            if let Some(at) = at {
                self.tune[i] = at as u8;
            }
        }
    }

    /// The chosen step's value of `key`'s row as it is, "" for none.
    fn tune_raw(&self, key: &str) -> &'static str {
        let i = opt_at(key);
        OPTS[i].choices.get(self.tune[i] as usize).map_or("", |(v, _)| *v)
    }

    /// The value the chosen step of `key`'s row stands for. A switch that is
    /// off is "0", so the engine is always told.
    fn tune_value(&self, key: &str) -> &'static str {
        let i = opt_at(key);
        let at = self.tune[i] as usize;
        match OPTS[i].choices.get(at).map_or("", |(v, _)| *v) {
            "" => "0",
            value => value,
        }
    }

    /// ReShade's settings `old` with the add-on's DLSS 5 options set from the
    /// DLSS 5 rows. Every other line stays as it was; a missing option is
    /// added at the end of the add-on's section, and a missing section at the
    /// end of the file. The line endings are kept.
    pub(super) fn dlss5_addon_text(&self, old: &str) -> String {
        let nl = if old.contains("\r\n") { "\r\n" } else { "\n" };
        let mut wanted: Vec<(&str, &str)> =
            DLSS5_ADDON_KEYS.iter().map(|(row, key)| (*key, self.tune_value(row))).collect();
        // Only the native DLSS-G provider exposes the verified pre-interpolation hook.
        if self.dlss5() && self.tune_value("LARP_DLSS5_PASSES") == "1"
            && self.streamer_framegen() != "off"
            && self.streamer_generator() == "dlss" && !self.apex_active()
        {
            for key in ["NRPresentPreFg", "NRPresentPreFgContract"] {
                if !old.lines().any(|l| l.split_once('=').is_some_and(|(k, _)| k.trim() == key)) {
                    wanted.push((key, "1"));
                }
            }
        }
        let mut written = vec![false; wanted.len()];
        let mut out: Vec<String> = Vec::new();
        // The options not met yet, before the blank lines that end the section.
        let rest = |out: &mut Vec<String>, written: &mut Vec<bool>| {
            let mut at = out.len() - out.iter().rev().take_while(|l| l.trim().is_empty()).count();
            for (i, (key, value)) in wanted.iter().enumerate() {
                if !written[i] {
                    out.insert(at, format!("{key}={value}"));
                    at += 1;
                    written[i] = true;
                }
            }
        };
        let (mut inside, mut seen) = (false, false);
        for line in old.lines() {
            if let Some(name) = ini_section(line) {
                if inside {
                    rest(&mut out, &mut written);
                }
                inside = name == DLSS5_SECTION;
                seen |= inside;
                out.push(line.to_owned());
                continue;
            }
            if inside {
                let key = line.split_once('=').map(|(k, _)| k.trim());
                if let Some(i) = key.and_then(|k| wanted.iter().position(|(w, _)| *w == k)) {
                    out.push(format!("{}={}", wanted[i].0, wanted[i].1));
                    written[i] = true;
                    continue;
                }
            }
            out.push(line.to_owned());
        }
        if inside {
            rest(&mut out, &mut written);
        }
        if !seen {
            if out.last().is_some_and(|l| !l.trim().is_empty()) {
                out.push(String::new());
            }
            out.push(format!("[{DLSS5_SECTION}]"));
            rest(&mut out, &mut written);
        }
        let mut text = out.join(nl);
        text.push_str(nl);
        text
    }

    /// The add-on's DLSS 5 options from ReShade's settings `text`, into the
    /// DLSS 5 rows: each row takes the step nearest the value (its panel can
    /// set values between the rows' steps). A missing option leaves its row.
    pub(super) fn take_dlss5_addon(&mut self, text: &str) {
        let mut inside = false;
        for line in text.lines() {
            if let Some(name) = ini_section(line) {
                inside = name == DLSS5_SECTION;
                continue;
            }
            let Some((key, value)) = line.split_once('=').filter(|_| inside) else { continue };
            let Some((row, _)) = DLSS5_ADDON_KEYS.iter().find(|(_, k)| *k == key.trim()) else { continue };
            let Ok(value) = value.trim().parse::<f64>() else { continue };
            let i = opt_at(row);
            let far = |choice: &str| (choice.parse::<f64>().unwrap_or(0.0) - value).abs();
            if let Some((at, _)) =
                OPTS[i].choices.iter().enumerate().min_by(|(_, a), (_, b)| far(a.0).total_cmp(&far(b.0)))
            {
                self.tune[i] = at as u8;
            }
        }
    }

    fn streamer_sharpen(&self) -> String {
        let at = self.tune[opt_at("LEILA_SHARPEN")] as usize;
        let raw = OPTS[opt_at("LEILA_SHARPEN")].choices.get(at).map_or("0", |(v, _)| *v);
        let n: f64 = raw.parse().unwrap_or(0.0);
        if n < 0.05 {
            "off".into()
        } else {
            format!("{:.1}", n.min(1.0))
        }
    }

    /// Full is this build's sharpest. High is the same. Medium is one level down.
    fn streamer_texture(&self) -> &'static str {
        let at = self.tune[opt_at("LEILA_TEXTURE_QUALITY")] as usize;
        let raw = OPTS[opt_at("LEILA_TEXTURE_QUALITY")].choices.get(at).map_or("", |(v, _)| *v);
        match raw {
            "medium" => "1",
            "half" | "low" => "2",
            _ => "full",
        }
    }

    /// 82 while Memory tier is on, 90 while it is off. Both are sent, because
    /// 82 is not the engine's own line and would otherwise be left unset.
    fn memory_tier_percent(&self) -> &'static str {
        let at = self.tune[opt_at("LEILA_TEXTURE_ROOM_PERCENT")];
        if at == 0 { "82" } else { "90" }
    }

    /// On unless the Frames row is switched off. The On choice is quiet, so
    /// the options loop would not send it.
    fn ask_fast_on(&self) -> bool {
        self.tune[opt_at("LEILA_ASK_FAST")] == 0
    }

    /// On unless the Frames row is switched off. Quiet On is not sent by the loop.
    fn ask_line_on(&self) -> bool {
        self.tune[opt_at("LEILA_ASK_LINE")] == 0
    }

    /// On unless the Light row is switched off. Quiet On is not sent by the loop.
    fn whole_sections_on(&self) -> bool {
        self.tune[opt_at("LEILA_XMEM_SEC_COMMIT")] == 0
    }

    /// Off sends 0. The quiet On value is 0, so the options loop would skip it
    /// and the engine would keep its baked 8 ms cap.
    fn texture_cap_off(&self) -> bool {
        self.tune[opt_at("LEILA_TEXSPK_PASS_MS")] == 0
    }

    fn catchup_full_on(&self) -> bool {
        self.tune[opt_at("LEILA_TEXTURE_CATCHUP_FULL")] == 0
    }

    fn refresh_within_on(&self) -> bool {
        self.tune[opt_at("LEILA_REFRESH_WITHIN")] == 0
    }

    fn direct_constants_on(&self) -> bool {
        self.tune[opt_at("LEILA_DIRECT_DYNAMIC_CBV")] == 0
    }

    /// Stick look when capture is on. The pointer is not warped. A free pointer
    /// keeps the direct camera.
    fn set_mouse_look(&self, set: &mut impl FnMut(&str, &str)) {
        if self.mouse_capture {
            set("LEILA_NATIVE_MOUSE", "0");
            set("LEILA_MOUSE_WARP", "0");
        } else {
            set("LEILA_NATIVE_MOUSE", "1");
            set("LEILA_MOUSE_WARP", "0");
        }
    }

    /// Writes the same locks into Leila's settings file so a later run matches the menu.
    pub(super) fn write_engine_settings(&self) -> Result<()> {
        let home = leila_home()?;
        std::fs::create_dir_all(&home)?;
        let path = home.join("leila-settings.txt");
        let old = std::fs::read_to_string(&path).unwrap_or_default();
        let mut text = if old.contains("LEILA_MENU_SETTINGS_VERSION") {
            old.replace(
                "# K9 Launcher on Leila v2.0.0. Hardware ray tracing, DLSS, frame generation from the Stitch menu.\n",
                "# Stitch K9 Launcher. Hardware ray tracing, DLSS, and frame generation from this menu.\n",
            )
            .replace(
                "# K9 Launcher V2 on Leila v2.0.0. Hardware ray tracing, DLSS performance, frame generation off.\n",
                "# Stitch K9 Launcher. Hardware ray tracing, DLSS performance, frame generation off.\n",
            )
        } else {
            format!(
                "# Stitch K9 Launcher. Hardware ray tracing, DLSS, and frame generation from this menu.\n{old}"
            )
        };
        let mut pairs: Vec<(String, String)> = vec![
            ("LEILA_MENU_SETTINGS_VERSION".into(), "2".into()),
            ("LEILA_MENU_RES".into(), self.leila_res().into()),
            ("LEILA_MENU_CONSOLE".into(), if self.series_s { "series-s" } else { "series-x" }.into()),
            ("LEILA_MENU_DLSS".into(), self.dlss_mode().into()),
            ("LEILA_MENU_FRAMEGEN".into(), self.framegen_times().to_string()),
            ("LEILA_MENU_FG_TYPE".into(), self.fg_key().into()),
            ("LEILA_MENU_FPS".into(), self.fps_arg().into()),
            ("LEILA_POOL_SMALL".into(), if self.pool_small { "1" } else { "0" }.into()),
            ("LEILA_SKIP_TITLE_ASSERTS".into(), if self.skip_asserts { "1" } else { "0" }.into()),
            ("LEILA_SKIP_BINK".into(), if self.skip_intro { "1" } else { "0" }.into()),
            ("LEILA_MNK".into(), if self.mnk { "1" } else { "0" }.into()),
            ("LEILA_MOUSE_CAPTURE".into(), if self.mouse_capture { "1" } else { "0" }.into()),
            ("LEILA_IME_ENGLISH".into(), if self.ime_english { "1" } else { "0" }.into()),
            ("LEILA_MENU_AUTO_OFFERED".into(), "1".into()),
        ];
        if self.ray_tracing {
            pairs.push(("LEILA_MENU_RT".into(), "hardware".into()));
            pairs.push(("LEILA_HW_RT".into(), "1".into()));
            pairs.push(("LEILA_EXACT64".into(), "1".into()));
        } else if self.software_rt {
            pairs.push(("LEILA_MENU_RT".into(), "software".into()));
            pairs.push(("LEILA_HW_RT".into(), "0".into()));
            pairs.push(("LEILA_BVH_BUILDER".into(), "1".into()));
            pairs.push(("LEILA_EXACT64".into(), EXACT64_OFF.into()));
        } else {
            pairs.push(("LEILA_MENU_RT".into(), "off".into()));
            pairs.push(("LEILA_HW_RT".into(), "0".into()));
            pairs.push(("LEILA_EXACT64".into(), EXACT64_OFF.into()));
        }
        // No graphics card is named here: without LEILA_ADAPTER the engine
        // takes its own default card, and a LEILA_ADAPTER line already in the
        // file is kept.
        pairs.extend(extra(&self.extra));
        for opt in OPTS {
            text = without_line(&text, opt.key);
        }
        if self.ray_tracing || !self.software_rt {
            text = without_line(&text, "LEILA_BVH_BUILDER");
        }
        for (i, opt) in OPTS.iter().enumerate() {
            let at = self.tune[i] as usize;
            if at == opt.quiet as usize || sent_after_the_loop(opt.key) {
                continue;
            }
            let value = opt.choices.get(at).map_or("", |(v, _)| *v);
            pairs.push((opt.key.to_owned(), value.to_owned()));
        }
        if self.mouse_capture {
            pairs.push(("LEILA_NATIVE_MOUSE".into(), "0".into()));
            pairs.push(("LEILA_MOUSE_WARP".into(), "0".into()));
        } else {
            pairs.push(("LEILA_NATIVE_MOUSE".into(), "1".into()));
            pairs.push(("LEILA_MOUSE_WARP".into(), "0".into()));
        }
        pairs.push(("LEILA_TITLE_AFFINITY".into(), "fast".into()));
        pairs.push(("LEILA_TITLE_SLOW_SPREAD".into(), "1".into()));
        let room = self.memory_tier_percent();
        pairs.push(("LEILA_TEXTURE_ROOM_PERCENT".into(), room.into()));
        pairs.push(("LEILA_TEX_PARK_PERCENT".into(), room.into()));
        if self.ask_fast_on() {
            pairs.push(("LEILA_ASK_FAST".into(), "1".into()));
        }
        if self.ask_line_on() {
            pairs.push(("LEILA_ASK_LINE".into(), "1".into()));
        }
        if self.whole_sections_on() {
            pairs.push(("LEILA_XMEM_SEC_COMMIT".into(), "1".into()));
        }
        if self.texture_cap_off() {
            pairs.push(("LEILA_TEXSPK_PASS_MS".into(), "0".into()));
        }
        if self.catchup_full_on() {
            pairs.push(("LEILA_TEXTURE_CATCHUP_FULL".into(), "1".into()));
        }
        if self.refresh_within_on() {
            pairs.push(("LEILA_REFRESH_WITHIN".into(), "1".into()));
        }
        if self.direct_constants_on() {
            pairs.push(("LEILA_DIRECT_DYNAMIC_CBV".into(), "1".into()));
        }
        text = without_line(&text, "LEILA_REFRESH_ADD_SIFT");
        text = without_line(&text, "LEILA_DUE_INDEX");
        for (k, v) in &pairs {
            text = with_line(&text, k, v);
        }
        text = stitch_header(&text);
        std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    }
}

/// Quiet On values the options loop must not send. Play and the settings
/// file set them afterward, so Off can omit the key.
fn sent_after_the_loop(key: &str) -> bool {
    key == "LEILA_TEXTURE_ROOM_PERCENT"
        || key == "LEILA_ASK_FAST"
        || key == "LEILA_ASK_LINE"
        || key == "LEILA_XMEM_SEC_COMMIT"
        || key == "LEILA_TEXTURE_CATCHUP_FULL"
        || key == "LEILA_REFRESH_WITHIN"
        || key == "LEILA_DIRECT_DYNAMIC_CBV"
        // The streamer's own (DLSS 5): `streamer_env` sends them, never Leila's files.
        || key.starts_with("LARP_")
}

fn stitch_header(text: &str) -> String {
    let brands = ["leila", "darner", "revictory", "victory"];
    let mut out = String::new();
    let mut named = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            let lower = trimmed.to_ascii_lowercase();
            if brands.iter().any(|brand| lower.contains(brand)) {
                continue;
            }
            if lower.contains("stitch") {
                named = true;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    if !named {
        out.insert_str(0, "# Stitch K9 Launcher.\n");
    }
    out
}

fn leila_home() -> Result<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").context("no LOCALAPPDATA")?;
    Ok(PathBuf::from(local).join("leila-engine"))
}

pub(super) fn streamline_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(streamline_in)) {
        if dir.join("sl.interposer.dll").is_file() {
            return Some(dir);
        }
    }
    let local = std::env::var_os("LOCALAPPDATA")?;
    let dir = PathBuf::from(local).join("leila-engine").join("nvidia-sdk").join("Streamline").join("bin").join("x64");
    dir.join("sl.interposer.dll").is_file().then_some(dir)
}

pub(super) fn streamline_in(dir: &Path) -> PathBuf {
    dir.join("nvidia-sdk").join("Streamline").join("bin").join("x64")
}

/// Typed overrides. A bare `NAME` is sent as the engine key. Software ray tracing stays out.
pub(super) fn extra(text: &str) -> BTreeMap<String, String> {
    text.split([';', '\n'])
        .filter_map(|part| part.split_once('='))
        .filter_map(|(k, v)| {
            let v = v.trim();
            if v.is_empty() {
                return None;
            }
            let raw = k.trim().to_uppercase();
            if raw.starts_with("VICTORY_") {
                return None;
            }
            let full = if let Some(name) = raw.strip_prefix("LEILA_") {
                if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    return None;
                }
                raw
            } else if !raw.is_empty() && raw.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                format!("LEILA_{raw}")
            } else {
                return None;
            };
            if BLOCKED_EXTRA.contains(&full.as_str()) {
                return None;
            }
            Some((full, v.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_menu_becomes_hardware_ray_tracing() {
        let own = "\
exe=C:\\Games\\game_scarlett_master.exe
ray_tracing=1
skip_intro=1
series_s=0
fast=1
extra=VICTORY_MEMORY_CARD_SHARE=90
";
        let menu = "\
dlss_enabled=1
dlss_mode=performance
dlss_framegen=0
frame_interval_ms=33.333
fsr_profile=off
";
        let c = Choices::read(own, menu);
        assert_eq!(c.dlss, 3);
        assert_eq!(c.fps, "60");
        assert!(c.ray_tracing && c.pool_small && c.skip_asserts && c.mnk && c.skip_intro);
        assert!(c.extra.is_empty());
        let args = c.play_args(Path::new(r"C:\Games\game_scarlett_master.exe"));
        let joined = args.join(" ");
        assert!(joined.contains("--res 1080to1440"));
        assert!(joined.contains("--dlss performance"));
        assert!(joined.contains("--fps 60"));
        assert!(joined.contains("LEILA_HW_RT=1"));
        assert!(joined.contains("LEILA_MENU_RT=hardware"));
        assert!(joined.contains("LEILA_POOL_SMALL=1"));
        assert!(joined.contains("LEILA_EXACT64=1"));
        assert!(joined.contains("LEILA_SKIP_TITLE_ASSERTS=1"));
        assert!(joined.contains("LEILA_SKIP_BINK=1"));
        assert!(!joined.contains("BVH"));
        assert!(!joined.contains("LEILA_RT_HARDWARE"));
        assert!(!joined.contains("WATER_LIGHT"));
        assert!(!joined.contains("WAVE_WIDE"));
        assert!(!joined.contains("--framegen"));
        assert!(joined.contains("LEILA_FIRST_START_PRELOAD=0"));
        assert!(joined.contains("LEILA_TITLE_AFFINITY=fast"));
        assert!(joined.contains("LEILA_TITLE_SLOW_SPREAD=1"));
        assert!(!joined.contains("LEILA_REFRESH_ADD_SIFT"));
        assert!(!joined.contains("LEILA_DUE_INDEX"));
        assert!(!joined.contains("LEILA_SCRATCH_CARD"));
        assert!(!joined.contains("--preload"));
        let again = Choices::read(&c.own(), &c.menu(menu));
        assert_eq!(again.exe, c.exe);
        assert_eq!((again.dlss, again.fps.as_str(), again.ray_tracing), (3, "60", true));
    }

    #[test]
    fn ray_tracing_off_does_not_force_exact64_one() {
        let c = Choices { ray_tracing: false, ..Choices::default() };
        let joined = c.play_args(Path::new("game.exe")).join(" ");
        assert!(joined.contains("LEILA_HW_RT=0"));
        assert!(joined.contains("LEILA_MENU_RT=off"));
        assert!(!joined.contains("LEILA_EXACT64=1"));
        assert!(!joined.contains("BVH"));
    }

    #[test]
    fn extra_cannot_turn_on_the_software_builder() {
        let c = Choices {
            extra: "LEILA_BVH_BUILDER=1; LEILA_POOL_SMALL=0; VICTORY_BVH_BUILDER=1".into(),
            ..Choices::default()
        };
        let joined = c.play_args(Path::new("game.exe")).join(" ");
        assert!(!joined.contains("BVH"));
        assert!(joined.contains("LEILA_POOL_SMALL=0"));
        let bare = extra("POOL_SMALL=0; BVH_BUILDER=1");
        assert_eq!(bare.get("LEILA_POOL_SMALL").map(String::as_str), Some("0"));
        assert!(!bare.contains_key("LEILA_BVH_BUILDER"));
    }

    #[test]
    fn native_profile_round_trips_and_drives_the_engine() {
        let c = Choices::native_1440();
        assert_eq!(c, Choices::read(&c.own(), &c.menu("")));
        assert!(!c.series_s && c.ray_tracing && !c.apex_active());
        let env = c.streamer_env();
        for (key, expected) in [
            ("LARP_RESOLUTION", "2560x1440"),
            ("LARP_UPSCALER", "dlss"),
            ("LARP_UPSCALER_SCALE", "1"),
            ("LARP_FRAME_RATE", "60"),
            ("LARP_FRAME_GENERATION", "off"),
            ("LARP_REFLEX", "off"),
            ("LARP_DLSS5", "off"),
            ("LARP_SHARPENING", "off"),
            ("LARP_TEXTURE_DETAIL", "full"),
            ("LARP_SUBRENDER_WORKERS", "5"),
            ("LARP_WINDOW_MODE", "borderless"),
            ("LARP_PERF_OVERLAY", "1"),
            ("LARP_TARGETED_BARRIERS", "1"),
            ("K9_INITIAL_MOTION_BLUR", "on"),
        ] {
            assert_eq!(env[key], expected, "{key}");
        }
        if std::env::var_os("LARP_DSTORAGE_RAM_CACHE_MIB").is_none() {
            assert_eq!(env["LARP_DSTORAGE_RAM_CACHE_MIB"], "768");
        }
        assert!(!env.contains_key("LARP_RR") && !env.contains_key("LARP_FRAME_WARP"));
    }

    #[test]
    fn sparse_existing_profile_stays_opted_out() {
        let c = Choices::read("res=4k\nfps=40\nLARP_REFLEX=boost\n", "dlss_mode=quality\ndlss_framegen=2\n");
        assert_eq!(c, Choices::read(&c.own(), &c.menu("")));
        assert_eq!(c.res_key(), "4k");
        assert_eq!(c.dlss_mode(), "quality");
        assert_eq!(c.framegen_times(), 2);
        assert_eq!(c.tune_raw("LARP_REFLEX"), "boost");
        for key in ["LARP_DSTORAGE_RAM_CACHE_MIB", "LARP_TARGETED_BARRIERS", "LARP_PERF_OVERLAY"] {
            assert_eq!(c.tune_raw(key), "", "{key}");
        }
    }

    #[test]
    fn defaults_leave_the_optional_switches_off() {
        let joined = Choices::default().play_args(Path::new("game.exe")).join(" ");
        assert!(joined.contains("--fg-type dlss"));
        assert!(joined.contains("LEILA_MENU_FG_TYPE=dlss"));
        assert!(joined.contains("LEILA_MENU_FRAMEGEN=2"));
        assert!(joined.contains("--framegen 2"));
        assert!(joined.contains("LEILA_MOUSE_CAPTURE=1"));
        assert!(joined.contains("LEILA_NATIVE_MOUSE=0"));
        assert!(joined.contains("LEILA_MOUSE_WARP=0"));
        assert!(joined.contains("LEILA_IME_ENGLISH=1"));
        let free = Choices { mouse_capture: false, ..Choices::default() };
        let free_joined = free.play_args(Path::new("game.exe")).join(" ");
        assert!(free_joined.contains("LEILA_MOUSE_CAPTURE=0"));
        assert!(free_joined.contains("LEILA_NATIVE_MOUSE=1"));
        assert!(free_joined.contains("LEILA_MOUSE_WARP=0"));
        assert!(!joined.contains("BVH"));
        assert!(!joined.contains("WATER_LIGHT"));
        assert!(!joined.contains("MFG"));
        assert!(!joined.contains("LEILA_TEXTURE_QUALITY"));
        assert!(joined.contains("LEILA_TEXTURE_ROOM_PERCENT=82"));
        assert!(joined.contains("LEILA_TEX_PARK_PERCENT=82"));
        let mut held = Choices::default();
        held.tune[opt_at("LEILA_TEXTURE_ROOM_PERCENT")] = 1;
        let open = held.play_args(Path::new("game.exe")).join(" ");
        assert!(open.contains("LEILA_TEXTURE_ROOM_PERCENT=90"));
        assert!(open.contains("LEILA_TEX_PARK_PERCENT=90"));
        assert!(!open.contains("LEILA_TEXTURE_ROOM_PERCENT=82"));
        assert!(joined.contains("LEILA_ASK_FAST=1"));
        assert!(joined.contains("LEILA_ASK_LINE=1"));
        let mut asked = Choices::default();
        asked.tune[opt_at("LEILA_ASK_FAST")] = 1;
        let slow = asked.play_args(Path::new("game.exe")).join(" ");
        assert!(!slow.contains("LEILA_ASK_FAST"));
        assert!(slow.contains("LEILA_ASK_LINE=1"));
        let mut behind = Choices::default();
        behind.tune[opt_at("LEILA_ASK_LINE")] = 1;
        let late = behind.play_args(Path::new("game.exe")).join(" ");
        assert!(!late.contains("LEILA_ASK_LINE"));
        assert!(late.contains("LEILA_ASK_FAST=1"));
        assert!(joined.contains("LEILA_XMEM_SEC_COMMIT=1"));
        assert!(joined.contains("LEILA_TEXSPK_PASS_MS=0"));
        let mut capped = Choices::default();
        capped.tune[opt_at("LEILA_TEXSPK_PASS_MS")] = 1;
        let held = capped.play_args(Path::new("game.exe")).join(" ");
        assert!(held.contains("LEILA_TEXSPK_PASS_MS=8"));
        assert!(!held.contains("LEILA_TEXSPK_PASS_MS=0"));
        let mut reserved = Choices::default();
        reserved.tune[opt_at("LEILA_XMEM_SEC_COMMIT")] = 1;
        let pieces = reserved.play_args(Path::new("game.exe")).join(" ");
        assert!(!pieces.contains("LEILA_XMEM_SEC_COMMIT"));
        assert!(pieces.contains("LEILA_ASK_FAST=1"));
        assert!(joined.contains("LEILA_TEXTURE_CATCHUP_FULL=1"));
        assert!(joined.contains("LEILA_REFRESH_WITHIN=1"));
        assert!(joined.contains("LEILA_DIRECT_DYNAMIC_CBV=1"));
        let mut plain = Choices::default();
        plain.tune[opt_at("LEILA_TEXTURE_CATCHUP_FULL")] = 1;
        plain.tune[opt_at("LEILA_REFRESH_WITHIN")] = 1;
        plain.tune[opt_at("LEILA_DIRECT_DYNAMIC_CBV")] = 1;
        let quiet = plain.play_args(Path::new("game.exe")).join(" ");
        assert!(!quiet.contains("LEILA_TEXTURE_CATCHUP_FULL"));
        assert!(!quiet.contains("LEILA_REFRESH_WITHIN"));
        assert!(!quiet.contains("LEILA_DIRECT_DYNAMIC_CBV"));
        assert!(quiet.contains("LEILA_ASK_FAST=1"));
        assert!(!joined.contains("LEILA_VRAM_BUDGET"));
        assert!(!joined.contains("fsr"));
        assert!(joined.contains("--framegen 2"));
    }

    #[test]
    fn software_ray_tracing_is_only_the_explicit_choice() {
        let c = Choices { ray_tracing: false, software_rt: true, ..Choices::default() };
        let joined = c.play_args(Path::new("game.exe")).join(" ");
        assert!(joined.contains("LEILA_BVH_BUILDER=1"));
        assert!(joined.contains("LEILA_MENU_RT=software"));
        assert!(joined.contains("LEILA_HW_RT=0"));
        assert!(!joined.contains("LEILA_HW_RT=1"));
        assert!(!joined.contains("LEILA_EXACT64=1"));
    }

    #[test]
    fn apex_uses_scene_size_without_enabling_native_only_tuning() {
        let mut c = Choices::read("res=1440\nfg_type=apex\nseries_s=0", "dlss_mode=dlaa\ndlss_framegen=2");
        let env = c.streamer_env();
        assert_eq!(env["LARP_FRAME_GENERATION"], "2x");
        for (key, value) in [("LARP_PRESENT_SIZE", "scene"), ("LARP_SCENE_UI_BOX", "1")] {
            assert_eq!(env.get(key).map(String::as_str), std::env::var_os(key).is_none().then_some(value));
        }
        for key in ["LARP_BATCH_SPLIT", "LARP_ALIAS_SHARE", "LARP_MIP_SOFT_CAP"] {
            assert!(!env.contains_key(key));
        }
        c.tune[opt_at("LARP_PRESENT_SIZE")] = 1;
        assert_eq!(c.streamer_env()["LARP_PRESENT_SIZE"], "picture");
        c.tune[opt_at("LARP_PRESENT_SIZE")] = 0;
        c.series_s = true;
        assert!(!c.streamer_env().contains_key("LARP_PRESENT_SIZE"));
    }

    #[test]
    fn apex_persists_but_only_loads_for_active_dlss_generation() {
        let mut c = Choices::read("fg_type=apex", "dlss_mode=dlaa\ndlss_framegen=0");
        assert_eq!(c.fg_type, APEX);
        assert!(!c.apex_active());
        for i in 1..=3 {
            c.dlss_fg = i;
            let again = Choices::read(&c.own(), &c.menu(""));
            assert!(again.apex_active());
            let env = again.streamer_env();
            assert_eq!(env["LARP_FRAME_GENERATOR"], "dlss");
            assert_eq!(env["LARP_FRAME_GENERATION"], format!("{}x", i + 1));
            assert!(!env.contains_key("LARP_FRAME_WARP"));
        }
        for mode in [0, 6] {
            c.dlss = mode;
            assert!(!c.apex_active());
        }
        c.dlss = 5;
        for generator in 0..APEX {
            c.fg_type = generator;
            assert!(!c.apex_active());
        }
    }

    #[test]
    fn a_switch_is_sent_only_after_it_is_moved() {
        let mut c = Choices::default();
        let water = opt_at("LEILA_WATER_LIGHT");
        assert!(!c.play_args(Path::new("game.exe")).join(" ").contains("WATER_LIGHT"));
        c.tune[water] = 1;
        let joined = c.play_args(Path::new("game.exe")).join(" ");
        assert!(joined.contains("LEILA_WATER_LIGHT=1"));
        let again = Choices::read(&c.own(), &c.menu(""));
        assert_eq!(again.tune[water], 1);
        assert_eq!(again.mouse_capture, true);
        assert_eq!(again.fg_type, 1);
        c.dlss_fg = 5;
        assert!(c.play_args(Path::new("game.exe")).join(" ").contains("--framegen 6"));
        assert!(c.play_args(Path::new("game.exe")).join(" ").contains("LEILA_MENU_FRAMEGEN=6"));
    }

    #[test]
    fn player_settings_are_all_accounted_for() {
        let covered = [
            "LEILA_MENU_PRESET",
            "LEILA_MENU_PAGE",
            "LEILA_MENU_RES",
            "LEILA_MENU_S_RES",
            "LEILA_MENU_CONSOLE",
            "LEILA_MENU_S_OUT",
            "LEILA_MENU_DLSS",
            "LEILA_MENU_FRAMEGEN",
            "LEILA_MENU_FG_TYPE",
            "LEILA_MOVIE_GATE",
            "LEILA_MFG_UNLOCKER",
            "LEILA_FORCE_MFG_RTX40",
            "LEILA_MENU_FPS",
            "LEILA_FPS_LINE",
            "LEILA_HUD_SIDE",
            "LEILA_PANEL",
            "LEILA_PANEL_SEE",
            "LEILA_PANEL_FPS",
            "LEILA_PANEL_GAME",
            "LEILA_PANEL_PICTURE",
            "LEILA_PANEL_GPU",
            "LEILA_PANEL_MEMORY",
            "LEILA_PANEL_CPU",
            "LEILA_PANEL_SPECS",
            "LEILA_PANEL_GRAPHS",
            "LEILA_PANEL_COST",
            "LEILA_FULLSCREEN",
            "LEILA_HDR",
            "LEILA_CONTROLS",
            "LEILA_MOUSE_CAPTURE",
            "LEILA_MNK",
            "LEILA_MENU_KEY_BINDINGS",
            "LEILA_VEHICLE_AUTO_CENTER",
            "LEILA_KEY_STICK_MENU",
            "LEILA_IME_ENGLISH",
            "LEILA_ADAPTER",
            "LEILA_DLSS_PRESET",
            "LEILA_SHARPEN",
            "LEILA_SHARPENER",
            "LEILA_AMBIENT",
            "LEILA_SHADOW_LIFT",
            "LEILA_PROBE_NEUTRAL",
            "LEILA_AMBIENT_SPECULAR",
            "LEILA_AMBIENT_AIR",
            "LEILA_MENU_RT",
            "LEILA_WATER_LIGHT",
            "LEILA_LEAVE_OUT",
            "LEILA_EARLY_DEPTH",
            "LEILA_WC_NO_BACK",
            "LEILA_INPLACE_VIEW",
            "LEILA_VRAM_BUDGET_MB",
            "LEILA_SOFT_VIEWS",
            "LEILA_TEXTURE_NO_WAIT",
            "LEILA_TEXTURE_QUALITY",
            "LEILA_PAINTED_EVERY",
            "LEILA_RELAY",
            "LEILA_CARD_STEPS",
            "LEILA_PLACED_FILLS",
            "LEILA_NARROW_BARRIERS",
            "LEILA_INDIRECT_BATCH",
            "LEILA_CARD_BUFFERS_MIN_KB",
            "LEILA_PORT_CONSTANTS",
            "LEILA_THIN",
            "LEILA_JOIN_PARTS",
            "LEILA_ASYNC_SUBMIT",
            "LEILA_MENU_HOME",
            "LEILA_MENU_CACHE_DIR",
        ];
        let quiet = [
            "LEILA_MENU_PRESET",
            "LEILA_MENU_PAGE",
            "LEILA_MENU_RES",
            "LEILA_MENU_CONSOLE",
            "LEILA_MENU_DLSS",
            "LEILA_MENU_FRAMEGEN",
            "LEILA_MENU_FG_TYPE",
            "LEILA_MENU_FPS",
            "LEILA_MOUSE_CAPTURE",
            "LEILA_MNK",
            "LEILA_MENU_KEY_BINDINGS",
            "LEILA_IME_ENGLISH",
            "LEILA_ADAPTER",
            "LEILA_MENU_RT",
            "LEILA_MENU_HOME",
            "LEILA_MENU_CACHE_DIR",
        ];
        for key in covered {
            let in_opts = OPTS.iter().any(|o| o.key == key);
            let elsewhere = quiet.contains(&key);
            assert!(in_opts || elsewhere, "{key}");
        }
    }

    #[test]
    fn frame_warp_preserves_preferences_and_requires_dlss_reflex_and_no_fg() {
        let mut c = Choices { dlss_fg: 0, ..Choices::default() };
        assert!(!c.streamer_env().contains_key("LARP_FRAME_WARP"));
        c.tune[opt_at("LARP_FRAME_WARP")] = 1;
        let mut c = Choices::read(&c.own(), &c.menu(""));
        assert_eq!(c.streamer_env()["LARP_FRAME_WARP"], "1");
        for (fg_type, _) in FG_TYPES.iter().enumerate() {
            c.fg_type = fg_type;
            c.dlss_fg = 1;
            assert!(!c.streamer_env().contains_key("LARP_FRAME_WARP"));
        }
        c.dlss_fg = 0;
        for mode in [0, 6] {
            c.dlss = mode;
            assert!(!c.streamer_env().contains_key("LARP_FRAME_WARP"));
        }
        c.dlss = 3;
        c.tune[opt_at("LARP_REFLEX")] = 2;
        assert!(!c.streamer_env().contains_key("LARP_FRAME_WARP"));
        assert_eq!(c.streamer_env()["LARP_REFLEX"], "off");
        c.tune[opt_at("LARP_REFLEX")] = 1;
        assert_eq!(c.streamer_env()["LARP_FRAME_WARP"], "1");
        assert_eq!(c.streamer_env()["LARP_REFLEX"], "boost");
    }

    #[test]
    fn ray_reconstruction_requires_hardware_rt_and_a_dlss_mode() {
        let mut c = Choices::default();
        assert!(!c.streamer_env().contains_key("LARP_RR"));
        c.tune[opt_at("LARP_RR")] = 1;
        assert!(c.own().lines().any(|s| s == "LARP_RR=1"));
        assert!(!c.play_args(Path::new("game.exe")).iter().any(|arg| arg.contains("LARP_RR")));
        for (i, mode) in DLSS_MODES.iter().enumerate() {
            for hardware in [false, true] {
                c.dlss = i;
                c.ray_tracing = hardware;
                let saved = Choices::read(&c.own(), &c.menu(""));
                assert_eq!(saved.tune[opt_at("LARP_RR")], 1);
                let active = hardware && matches!(*mode, "quality" | "balanced" | "performance" | "ultraperformance" | "dlaa");
                let env = saved.streamer_env();
                assert_eq!(env.get("LARP_RR").map(String::as_str), active.then_some("1"), "{mode} RT {hardware}");
            }
        }
    }

    #[test]
    fn vsync_round_trips_and_reaches_the_renderer() {
        for (setting, want) in [("", "0"), ("invalid", "0"), ("0", "0"), ("1", "1"), ("2", "2")] {
            let c = Choices::read(&format!("LARP_VSYNC={setting}\n"), "");
            let saved = Choices::read(&c.own(), &c.menu(""));
            for pick in [&c, &saved] {
                assert_eq!(pick.streamer_env().get("LARP_VSYNC").map(String::as_str), Some(want));
            }
        }
    }

    #[test]
    fn display_modes_round_trip_and_reach_the_engine() {
        for mode in ["windowed", "borderless", "fullscreen"] {
            let c = Choices::read(&format!("LEILA_FULLSCREEN=1\nLARP_WINDOW_MODE={mode}\n"), "");
            assert_eq!(c.streamer_env().get("LARP_WINDOW_MODE").map(String::as_str), Some(mode));
            let saved = Choices::read(&c.own(), &c.menu(""));
            assert_eq!(saved.streamer_env().get("LARP_WINDOW_MODE").map(String::as_str), Some(mode));
        }
        let old = Choices::read("LEILA_FULLSCREEN=1\n", "");
        assert_eq!(old.streamer_env().get("LARP_WINDOW_MODE").map(String::as_str), Some("borderless"));
        let invalid = Choices::read("LARP_WINDOW_MODE=unknown\n", "");
        assert_eq!(invalid.streamer_env().get("LARP_WINDOW_MODE").map(String::as_str), Some("windowed"));
    }

    #[test]
    fn disk_cache_and_intermediate_frame_limits_round_trip() {
        for fps in ["45", "50"] {
            let c = Choices::read(&format!("fps={fps}\nLARP_DSTORAGE_CACHE_GB=32\nLARP_SUBRENDER_WORKERS=7\nLARP_DSTORAGE_RAM_CACHE_MIB=512\n"), "");
            let menu = c.menu("");
            assert_eq!(Choices::read("", &menu).fps, fps);
            let env = Choices::read(&c.own(), &menu).streamer_env();
            assert_eq!(env["LARP_FRAME_RATE"], fps);
            assert_eq!(env["LARP_DSTORAGE_CACHE_GB"], "32");
            assert_eq!(env["LARP_SUBRENDER_WORKERS"], "7");
            if std::env::var_os("LARP_DSTORAGE_RAM_CACHE_MIB").is_none() {
                assert_eq!(env["LARP_DSTORAGE_RAM_CACHE_MIB"], "512");
            }
        }
    }

    #[test]
    fn manual_video_controls_survive_a_restart_and_override_profile_defaults() {
        let game = Path::new("game.exe");
        let defaults = Choices::default();
        assert!(!defaults.streamer_args(game).iter().any(|a| a == "--card-budget"));
        let c = Choices::read(
            "res=1440\nskip_intro=1\nK9_CARD_BUDGET_MB=12288\nLARP_CARD_HOLD_MB=0\nLARP_RT_STRUCT_CACHE_MB=768\nLARP_D16_BIAS=0\nLARP_MIP_SOFT_CAP=0\nLARP_ALIAS_SHARE=0\nLARP_RESIDENCY_PRIORITY=1\n",
            "dlss_enabled=1\ndlss_mode=quality\ndlss_framegen=0\n",
        );
        let saved = Choices::read(&c.own(), &c.menu(""));
        let args = saved.streamer_args(game);
        let at = args.iter().position(|a| a == "--card-budget").unwrap();
        assert_eq!(args[at + 1], "12288");
        assert_eq!(args[at + 2], "--");
        let env = saved.streamer_env();
        assert!(!env.contains_key("K9_CARD_BUDGET_MB"));
        for key in ["LARP_CARD_HOLD_MB", "LARP_MIP_SOFT_CAP", "LARP_ALIAS_SHARE", "LARP_D16_BIAS"] {
            assert_eq!(env[key], "0", "{key}");
        }
        assert_eq!(env["LARP_RT_STRUCT_CACHE_MB"], "768");
        assert_eq!(env["LARP_RESIDENCY_PRIORITY"], "1");
        let invalid = Choices::read("K9_CARD_BUDGET_MB=2000000\n", "");
        assert!(!invalid.streamer_args(game).iter().any(|a| a == "--card-budget"));
    }

    #[test]
    fn streamer_launch_keeps_the_picture_and_the_saves() {
        let c = Choices::default();
        assert_eq!(
            c.streamer_args(Path::new(r"C:\Games\game_scarlett_master.exe")),
            vec![
                "run".to_owned(),
                r"C:\Games\game_scarlett_master.exe".to_owned(),
                "--execute".to_owned(),
                "--console".to_owned(),
                "series-x".to_owned(),
                "--".to_owned(),
                "-skipToIIS".to_owned(),
            ]
        );
        let series = Choices { series_s: true, skip_intro: false, ..Choices::default() };
        let joined = series.streamer_args(Path::new("game.exe")).join(" ");
        assert!(joined.contains("--console series-s"));
        assert!(!joined.contains("-skipToIIS"));
        assert!(!joined.contains("play "));
        assert!(!joined.contains("--set"));
        assert!(!joined.contains("--stream-budget"));
        assert!(!joined.contains("--card-budget"));

        let env = c.streamer_env();
        assert_eq!(env.get("LARP_FRAME_RATE").map(String::as_str), Some("60"));
        assert_eq!(env.get("LARP_RESOLUTION").map(String::as_str), Some("2560x1440"));
        assert_eq!(env.get("LARP_UPSCALER").map(String::as_str), Some("dlss"));
        assert_eq!(env.get("LARP_UPSCALER_SCALE").map(String::as_str), Some("0.5"));
        assert_eq!(env.get("LARP_FRAME_GENERATION").map(String::as_str), Some("2x"));
        assert_eq!(env.get("LARP_FRAME_GENERATOR").map(String::as_str), Some("dlss"));
        assert_eq!(env.get("LARP_SHARPENING").map(String::as_str), Some("off"));
        assert_eq!(env.get("LARP_REFLEX").map(String::as_str), Some("on"));
        assert_eq!(env.get("LARP_PROMPTS").map(String::as_str), Some("keyboard"));
        let pad = Choices { mnk: false, ..Choices::default() };
        assert_eq!(pad.streamer_env().get("LARP_PROMPTS").map(String::as_str), Some("gamepad"));
        let controls = opt_at("LEILA_CONTROLS");
        let mut pictures = Choices { mnk: false, ..Choices::default() };
        pictures.tune[controls] =
            OPTS[controls].choices.iter().position(|(v, _)| *v == "keyboard").unwrap() as u8;
        assert_eq!(pictures.streamer_env().get("LARP_PROMPTS").map(String::as_str), Some("keyboard"));
        pictures.mnk = true;
        pictures.tune[controls] =
            OPTS[controls].choices.iter().position(|(v, _)| *v == "gamepad").unwrap() as u8;
        assert_eq!(pictures.streamer_env().get("LARP_PROMPTS").map(String::as_str), Some("gamepad"));
        pictures.tune[controls] =
            OPTS[controls].choices.iter().position(|(v, _)| *v == "dualsense").unwrap() as u8;
        assert_eq!(pictures.streamer_env().get("LARP_PROMPTS").map(String::as_str), Some("dualsense"));
        assert!(!env.contains_key("LARP_CARD_TIMES"));
        let reflex = opt_at("LARP_REFLEX");
        let mut latency = Choices::default();
        for (at, want) in [(1u8, "boost"), (2, "off"), (0, "on")] {
            latency.tune[reflex] = at;
            assert_eq!(latency.streamer_env().get("LARP_REFLEX").map(String::as_str), Some(want));
        }
        // Windowed is explicit so an inherited mode cannot override the menu.
        assert_eq!(env.get("LARP_WINDOW_MODE").map(String::as_str), Some("windowed"));
        assert_eq!(env.get("LARP_VSYNC").map(String::as_str), Some("0"));
        // Other streamer-only rows send nothing at their quiet step.
        for key in STREAMER_ONLY {
            if !matches!(key, "LARP_WINDOW_MODE" | "LARP_VSYNC") {
                assert!(!env.contains_key(key), "{key}");
            }
        }
        let mut picked = Choices::default();
        for (key, step, want) in [
            ("LARP_SUBRENDER_WORKERS", 1u8, "5"),
            ("LARP_PRESENT_SIZE", 1, "picture"),
            ("LARP_PERF_OVERLAY", 1, "1"),
            ("LARP_DLSS_MIP_BIAS", 1, "off"),
            ("LARP_KEEP_GAME_TAA", 1, "0"),
            ("LARP_DLSS_REACTIVE", 1, "off"),
            ("LARP_MOUSE_SENS", 5, "2"),
            ("LARP_TARGETED_BARRIERS", 1, "1"),
            ("LARP_RR", 1, "1"),
        ] {
            picked.tune[opt_at(key)] = step;
            assert_eq!(picked.streamer_env().get(key).map(String::as_str), Some(want), "{key}");
        }
        // The game's own settings go to the engine's file, never the environment.
        for (row, _, _) in TITLE_SETTINGS {
            assert!(!picked.streamer_env().contains_key(row), "{row}");
        }
        // Saved by key and read back.
        let again = Choices::read(&picked.own(), &picked.menu(""));
        for key in STREAMER_ONLY {
            assert_eq!(again.tune[opt_at(key)], picked.tune[opt_at(key)], "{key}");
        }
        assert_eq!(env.get("LARP_TEXTURE_DETAIL").map(String::as_str), Some("full"));
        assert_eq!(env.get("LARP_CORES").map(String::as_str), Some("prefer"));
        assert_eq!(env.get("LARP_STALL_MS").map(String::as_str), Some("1500"));
        assert_eq!(env.get("LEILA_SKIP_TITLE_ASSERTS").map(String::as_str), Some("1"));
        let kept = Choices { skip_asserts: false, ..Choices::default() };
        assert!(!kept.streamer_env().contains_key("LEILA_SKIP_TITLE_ASSERTS"));
        assert!(env.get("LARP_DATA_DIR").is_some_and(|p| p.ends_with(r"leila-engine\data")));
        assert!(env.get("LARP_CACHE_DIR").is_some_and(|p| p.ends_with(r"leila-engine\streamer-cache")));
        assert!(!env.contains_key("LARP_RT_WHOLE"));

        let fourk = Choices { res: 2, dlss: 0, fps: "1000".into(), ..Choices::default() };
        let wide = fourk.streamer_env();
        assert_eq!(wide.get("LARP_RESOLUTION").map(String::as_str), Some("3840x2160"));
        assert_eq!(wide.get("LARP_UPSCALER").map(String::as_str), Some("off"));
        assert!(!wide.contains_key("LARP_UPSCALER_SCALE"));
        assert_eq!(wide.get("LARP_FRAME_RATE").map(String::as_str), Some("1000"));

        let mut generated = Choices::default();
        generated.dlss_fg = 5;
        assert_eq!(generated.streamer_env().get("LARP_FRAME_GENERATION").map(String::as_str), Some("4x"));
        generated.dlss_fg = 2;
        assert_eq!(generated.streamer_env().get("LARP_FRAME_GENERATION").map(String::as_str), Some("3x"));
        let mut quality = Choices::default();
        quality.dlss = 1;
        assert_eq!(quality.streamer_env().get("LARP_UPSCALER_SCALE").map(String::as_str), Some("0.667"));

        // DLSS model: Default follows the picture mode; a letter is sent as it is.
        assert_eq!(env.get("LARP_DLSS_PRESET").map(String::as_str), Some("M"));
        assert_eq!(quality.streamer_env().get("LARP_DLSS_PRESET").map(String::as_str), Some("K"));
        let mut dlaa = Choices::default();
        dlaa.dlss = 5;
        assert_eq!(dlaa.streamer_env().get("LARP_DLSS_PRESET").map(String::as_str), Some("K"));
        let mut ultra = Choices::default();
        ultra.dlss = 4;
        assert_eq!(ultra.streamer_env().get("LARP_DLSS_PRESET").map(String::as_str), Some("L"));
        let preset = opt_at("LEILA_DLSS_PRESET");
        let m_at = OPTS[preset].choices.iter().position(|(v, _)| *v == "m").unwrap();
        dlaa.tune[preset] = m_at as u8;
        assert_eq!(dlaa.streamer_env().get("LARP_DLSS_PRESET").map(String::as_str), Some("M"));

        // XeSS is a later step. The saved DLSS default stays DLSS.
        let mut xess = Choices::default();
        assert_eq!(xess.streamer_env().get("LARP_UPSCALER").map(String::as_str), Some("dlss"));
        xess.dlss = DLSS_MODES.iter().position(|k| *k == "xess-quality").unwrap();
        let xenv = xess.streamer_env();
        assert_eq!(xenv.get("LARP_UPSCALER").map(String::as_str), Some("xess"));
        assert_eq!(xenv.get("LARP_UPSCALER_SCALE").map(String::as_str), Some("0.667"));
        assert!(!xenv.contains_key("LARP_DLSS_PRESET"));
        assert_eq!(xenv.get("LARP_FRAME_GENERATION").map(String::as_str), Some("off"));
        assert_eq!(xenv.get("LARP_DLSS5").map(String::as_str), Some("off"));
        assert_eq!(xess.leila_dlss_mode(), "quality");
        let again = Choices::read(&xess.own(), &xess.menu(""));
        assert_eq!(again.dlss, xess.dlss);
        xess.dlss = DLSS_MODES.iter().position(|k| *k == "xess-native").unwrap();
        assert_eq!(xess.streamer_env().get("LARP_UPSCALER_SCALE").map(String::as_str), Some("1"));
        assert_eq!(xess.leila_dlss_mode(), "dlaa");
        assert!(!wide.contains_key("LARP_DLSS_PRESET"));

        // DLSS 5: off by default; on sends every setting; DLSS off turns it off.
        assert_eq!(env.get("LARP_DLSS5").map(String::as_str), Some("off"));
        assert!(!env.contains_key("LARP_DLSS5_STRENGTH"));
        let mut neural = Choices::default();
        let switch = opt_at("LARP_DLSS5");
        neural.tune[switch] = OPTS[switch].choices.iter().position(|(v, _)| *v == "1").unwrap() as u8;
        let on = neural.streamer_env();
        assert_eq!(on.get("LARP_DLSS5").map(String::as_str), Some("on"));
        for (key, want) in [
            ("LARP_DLSS5_STRENGTH", "1"),
            ("LARP_DLSS5_STYLE", "0"),
            ("LARP_DLSS5_PRESET", "0"),
            ("LARP_DLSS5_TONE", "1"),
            ("LARP_DLSS5_STRUCTURE", "1"),
            ("LARP_DLSS5_FACES", "0"),
            ("LARP_DLSS5_SKIN", "-1"),
            ("LARP_DLSS5_UI", "0"),
            ("LARP_DLSS5_WHITE", "2.5375"),
        ] {
            assert_eq!(on.get(key).map(String::as_str), Some(want), "{key}");
        }
        let faces = opt_at("LARP_DLSS5_FACES");
        neural.tune[faces] = 1;
        assert_eq!(neural.streamer_env().get("LARP_DLSS5_FACES").map(String::as_str), Some("1"));
        neural.dlss = 0;
        assert_eq!(neural.streamer_env().get("LARP_DLSS5").map(String::as_str), Some("off"));
        assert!(!neural.streamer_env().contains_key("LARP_DLSS5_FACES"));
        assert!(DLSS5_SETTINGS.iter().all(|key| OPTS[opt_at(key)].key == *key));

        // Fast CPU cores: Off frees the title's threads; Frame threads (the
        // default) prefers the fast cores; the steps between bind them.
        let cores = opt_at("LEILA_FAST_CORES");
        let mut any = Choices::default();
        for (at, (value, _)) in OPTS[cores].choices.iter().enumerate() {
            any.tune[cores] = at as u8;
            let want = match *value {
                "0" => "free",
                "" => "prefer",
                _ => "fast",
            };
            assert_eq!(any.streamer_env().get("LARP_CORES").map(String::as_str), Some(want));
        }

        let mark = std::env::temp_dir().join("k9-streamer-mark-test.bin");
        std::fs::write(&mark, b"xx stream pager yy").unwrap();
        assert!(engine_is_streamer(&mark));
        std::fs::write(&mark, b"leila play").unwrap();
        assert!(!engine_is_streamer(&mark));
        let _ = std::fs::remove_file(mark);
    }

    #[test]
    fn the_engine_beside_the_launcher_wins_over_the_installed_folder() {
        let root = std::env::temp_dir().join(format!("k9-engine-path-{}", std::process::id()));
        let launcher = root.join("K9Launcher");
        let installed = root.join(ENGINE_FOLDER);
        std::fs::create_dir_all(&launcher).unwrap();
        std::fs::create_dir_all(&installed).unwrap();
        assert_eq!(engine_from(&launcher), installed.join("darner.exe"));
        std::fs::write(launcher.join("darner.exe"), b"x").unwrap();
        assert_eq!(engine_from(&launcher), launcher.join("darner.exe"));
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn the_1440_to_4k_choice_draws_1440_and_shows_4k() {
        let at = RESOLUTIONS.iter().position(|(k, _)| *k == "1440to4k").unwrap();
        for dlss in [3, 5] {
            // Performance and DLAA: the scene is 1440 all the same.
            let mut c = Choices::default();
            c.res = at;
            c.dlss = dlss;
            let env = c.streamer_env();
            assert_eq!(env.get("LARP_RESOLUTION").map(String::as_str), Some("3840x2160"));
            assert_eq!(env.get("LARP_UPSCALER_SCALE").map(String::as_str), Some("0.667"));
            assert_eq!(env.get("LARP_DLSS_PRESET").map(String::as_str), Some("K"));
            let joined = c.play_args(Path::new("game.exe")).join(" ");
            assert!(joined.contains("--res 4k"), "{joined}");
            assert!(joined.contains("LEILA_MENU_RES=4k"), "{joined}");
        }
        let mut native = Choices::default();
        native.res = at;
        native.dlss = 0;
        let env = native.streamer_env();
        assert_eq!(env.get("LARP_RESOLUTION").map(String::as_str), Some("3840x2160"));
        assert_eq!(env.get("LARP_UPSCALER").map(String::as_str), Some("off"));
        let mut four_k = Choices::default();
        four_k.res = RESOLUTIONS.iter().position(|(k, _)| *k == "4k").unwrap();
        four_k.dlss = 5;
        assert_eq!(four_k.streamer_env().get("LARP_UPSCALER_SCALE").map(String::as_str), Some("1"));

        let at = RESOLUTIONS.iter().position(|(k, _)| *k == "monitor").unwrap();
        let mut screen = Choices::default();
        screen.res = at;
        assert_eq!(Choices::read(&screen.own(), "").res, at);
        let size = screen.streamer_resolution();
        let mut parts = size.split('x');
        let (w, h) = (parts.next().unwrap().parse::<u32>().unwrap(), parts.next().unwrap().parse::<u32>().unwrap());
        assert!(PICTURE_SIZES.contains(&(w, h)), "{size}");
        assert!(w <= 3840 && h <= 2160);
    }

    fn step(c: &Choices, key: &str) -> &'static str {
        let i = opt_at(key);
        OPTS[i].choices[c.tune[i] as usize].0
    }

    #[test]
    fn reshade_detail_and_tone_survive_a_menu_round_trip() {
        let ini = "[RenoDX.DLSS5]\nNRLocalStructure=0.45\nNRLocalTone=0.7\n";
        let mut c = Choices::default();
        c.take_dlss5_addon(ini);
        let saved = Choices::read(&c.own(), "").dlss5_addon_text(ini);
        assert!(saved.starts_with(ini), "{saved}");
    }

    #[test]
    fn the_dlss5_rows_go_to_the_addon_and_come_back() {
        let ini = "[GENERAL]\r\nPresetPath=.\\ReShadePreset.ini\r\n\r\n[RenoDX.DLSS5]\r\nConfigVersion=10\r\n\
                   NeuralUplift=1\r\nNRIntensity=1\r\nNRStyle=0\r\nNRCodecMode=2\r\nNRPaperWhiteScale=2.5375\r\n\
                   \r\n[STYLE]\r\nAlpha=1.000000\r\n";
        let mut c = Choices::default();
        let set = |c: &mut Choices, key: &str, value: &str| {
            let i = opt_at(key);
            c.tune[i] = OPTS[i].choices.iter().position(|(v, _)| *v == value).unwrap() as u8;
        };
        set(&mut c, "LARP_DLSS5", "1");
        set(&mut c, "LARP_DLSS5_STRENGTH", "1.5");
        set(&mut c, "LARP_DLSS5_PASSES", "2");
        set(&mut c, "LARP_DLSS5_STYLE", "2");
        set(&mut c, "LARP_DLSS5_FACES", "1");
        set(&mut c, "LARP_DLSS5_SKIN", "0.5");
        set(&mut c, "LARP_DLSS5_WHITE", "3");
        let out = c.dlss5_addon_text(ini);
        // Other sections and keys stay, Windows line endings are kept, the
        // rows replace their keys in place and the missing ones join the section.
        assert!(out.starts_with("[GENERAL]\r\nPresetPath=.\\ReShadePreset.ini\r\n"));
        assert!(out.contains("ConfigVersion=10\r\nNeuralUplift=1\r\nNRIntensity=1.5\r\nNRStyle=2\r\nNRCodecMode=2\r\nNRPaperWhiteScale=3\r\n"));
        assert!(out.contains("NRAutoMask=1\r\n") && out.contains("NRSkinStructure=0.5\r\n") && out.contains("NRUICorrection=0\r\n"));
        assert!(out.contains("NRPaperWhiteScale=3\r\nNRPasses=2\r\n"), "{out}");
        assert!(out.ends_with("NRUICorrection=0\r\n\r\n[STYLE]\r\nAlpha=1.000000\r\n"), "{out}");
        assert!(!out.replace("\r\n", "").contains('\n'));
        assert_eq!(out.matches("NRIntensity=").count(), 1);
        let section = out.split("[RenoDX.DLSS5]").nth(1).unwrap().split("[STYLE]").next().unwrap();
        for (_, key) in DLSS5_ADDON_KEYS {
            assert!(section.contains(&format!("\r\n{key}=")), "{key}");
        }
        // Read back, the rows are where they were.
        let mut back = Choices::default();
        back.take_dlss5_addon(&out);
        for (row, _) in DLSS5_ADDON_KEYS {
            assert_eq!(step(&back, row), step(&c, row), "{row}");
        }
        // The in-game panel's own values land on the nearest step; switches read 0/1.
        let mut panel = Choices::default();
        panel.take_dlss5_addon("[RenoDX.DLSS5]\nNeuralUplift=0\nNRIntensity=1.6\nNRLocalTone=0.1\nNRUICorrection=1\nNRPaperWhiteScale=2.6\nNRPasses=3\n");
        assert_eq!(step(&panel, "LARP_DLSS5"), "");
        assert_eq!(step(&panel, "LARP_DLSS5_PASSES"), "3");
        assert_eq!(step(&Choices::default(), "LARP_DLSS5_PASSES"), "1");
        assert_eq!(step(&panel, "LARP_DLSS5_STRENGTH"), "1.5");
        assert_eq!(step(&panel, "LARP_DLSS5_TONE"), "0");
        assert_eq!(step(&panel, "LARP_DLSS5_UI"), "1");
        assert_eq!(step(&panel, "LARP_DLSS5_WHITE"), "2.5375");
        // Keys of other sections are not taken.
        let mut other = Choices::default();
        other.take_dlss5_addon("[GENERAL]\nNRIntensity=2\n");
        assert_eq!(step(&other, "LARP_DLSS5_STRENGTH"), "1");
        // No section yet: it is added at the end.
        let fresh = Choices::default().dlss5_addon_text("[GENERAL]\nA=1\n");
        assert!(fresh.starts_with("[GENERAL]\nA=1\n\n[RenoDX.DLSS5]\nNeuralUplift=0\n"));
    }

    #[test]
    fn pre_fg_defaults_require_native_dlss_generation_and_keep_explicit_overrides() {
        let mut c = Choices::read("fg_type=dlss\nLARP_DLSS5=1", "dlss_mode=dlaa\ndlss_framegen=2");
        let ini = c.dlss5_addon_text("[RenoDX.DLSS5]\nNRHookPoint=2\n");
        assert!(ini.contains("NRPresentPreFg=1\nNRPresentPreFgContract=1"));
        assert_eq!(ini, c.dlss5_addon_text(&ini));
        let opt_out = ini.replace("NRPresentPreFg=1", "NRPresentPreFg=0");
        assert_eq!(opt_out, c.dlss5_addon_text(&opt_out));
        c.fg_type = APEX;
        assert!(!c.dlss5_addon_text("").contains("NRPresentPreFg"));
        c.dlss_fg = 0;
        assert!(!c.dlss5_addon_text("").contains("NRPresentPreFg"));
    }

    #[test]
    fn game_settings_go_to_the_engines_file_and_come_back() {
        let file = "; comment\n[picture]\n\n; Motion blur.\nmotion_blur = default\ngamma = 12 ; mine\n\n[untested]\ndesired_fps = 60\ndirectional_shadow_quality = HIGH\nrt_dynamic_shadows = off\nlod_scale = 1.50\n";
        let mut c = Choices::default();
        c.take_title_settings(file);
        assert_eq!(c.tune_raw("LARP_TITLE_GAMMA"), "12");
        assert_eq!(c.tune_raw("LARP_TITLE_SUN_SHADOWS"), "high");
        assert_eq!(c.tune_raw("LARP_TITLE_RT_MOVING"), "off");
        assert_eq!(c.tune_raw("LARP_TITLE_OBJECT_DISTANCE"), "1.5");
        assert_eq!(c.tune_raw("LARP_TITLE_MOTION_BLUR"), "default");
        // Levels the engine also takes as numbers.
        let mut numbers = Choices::default();
        numbers.take_title_settings("water_quality = 2
rt_dynamic_shadows = 1
tree_quality = 7
");
        assert_eq!(numbers.tune_raw("LARP_TITLE_WATER"), "high");
        assert_eq!(numbers.tune_raw("LARP_TITLE_RT_MOVING"), "on");
        assert_eq!(numbers.tune_raw("LARP_TITLE_TREES"), "default");
        // Unchanged rows give the file back as it was, but for their lines' form.
        let same = c.title_settings_text(file);
        assert!(same.contains("; comment\n[picture]\n\n; Motion blur.\nmotion_blur = default\ngamma = 12\n"));
        assert!(same.contains("desired_fps = 60\n"));
        assert!(same.contains("directional_shadow_quality = high\n"));
        assert!(!same.contains("water_quality"), "a key at default is not added");
        // A new pick goes at the end of its section.
        c.tune[opt_at("LARP_TITLE_MOTION_BLUR")] = 1;
        c.tune[opt_at("LARP_TITLE_WATER")] = 4;
        let out = c.title_settings_text(file);
        assert!(out.contains("motion_blur = off\n"));
        assert!(out.contains("lod_scale = 1.5\nwater_quality = ultra\n"));
        let mut back = Choices::default();
        back.take_title_settings(&out);
        for (row, _, _) in TITLE_SETTINGS {
            assert_eq!(back.tune_raw(row), c.tune_raw(row), "{row}");
        }
        // A file with neither section gets them, and CRLF stays.
        let crlf = Choices { ..c.clone() }.title_settings_text("a = 1\r\n");
        assert!(crlf.contains("\r\n[picture]\r\nmotion_blur = off\r\n"));
        assert!(crlf.contains("[untested]\r\n"));
        assert!(!crlf.replace("\r\n", "").contains('\n'));
    }

    #[test]
    fn every_game_setting_row_is_one_and_offers_default() {
        for (row, key, _) in TITLE_SETTINGS {
            let i = opt_at(row);
            assert_eq!(OPTS[i].key, row, "{key}");
            assert_eq!(OPTS[i].choices[0].0, "default", "{row}");
            assert_eq!(OPTS[i].quiet, 0, "{row}");
            assert!(streamer_only(row));
        }
    }
}
    #[test]
    fn streamer_output_tuning_is_scoped_to_the_tested_profile() {
        let measured = Choices { res: 1, dlss: 1, dlss_fg: 0, ..Choices::default() };
        let env = measured.streamer_env();
        assert_eq!(env["LARP_RESOLUTION"], "2560x1440");
        assert_eq!(env["LARP_FRAME_GENERATION"], "off");
        let tested = [
            ("LARP_ALIAS_SHARE", "1"),
            ("LARP_PRESENT_SIZE", "scene"),
            ("LARP_SCENE_UI_BOX", "1"),
            ("LARP_MIP_SOFT_CAP", "1"),
        ];
        for (key, value) in tested {
            assert_eq!(env.get(key).map(String::as_str), std::env::var_os(key).is_none().then_some(value));
        }
        for other in [
            Choices { res: 3, ..measured.clone() },
            Choices { res: 0, ..measured.clone() },
            Choices { dlss_fg: 1, ..measured.clone() },
            Choices { series_s: true, ..measured },
        ] {
            let env = other.streamer_env();
            for (key, _) in tested {
                assert!(!env.contains_key(key));
            }
        }
    }

    #[test]
    fn presentation_tracks_the_1440_output_independently_of_the_upscaler() {
        for (mode, upscaler, scale) in [("dlaa", "dlss", "1"), ("xess-quality", "xess", "0.667")] {
            let dlss = DLSS_MODES.iter().position(|&item| item == mode).unwrap();
            let mut native = Choices { res: 1, dlss, dlss_fg: 0, ..Choices::default() };
            let env = native.streamer_env();
            assert_eq!(env["LARP_RESOLUTION"], "2560x1440");
            assert_eq!(env["LARP_UPSCALER"], upscaler);
            assert_eq!(env["LARP_UPSCALER_SCALE"], scale);
            assert_eq!(env["LARP_FRAME_GENERATION"], "off");
            for (key, value) in [("LARP_PRESENT_SIZE", "scene"), ("LARP_SCENE_UI_BOX", "1")] {
                assert_eq!(env.get(key).map(String::as_str), std::env::var_os(key).is_none().then_some(value));
            }
            assert!(!env.contains_key("LARP_ALIAS_SHARE"));
            let mip = "LARP_MIP_SOFT_CAP";
            assert_eq!(env.get(mip).map(String::as_str), (mode == "dlaa" && std::env::var_os(mip).is_none()).then_some("1"));
            native.dlss_fg = 1;
            for key in ["LARP_BATCH_SPLIT", "LARP_ONE_QUEUE"] {
                assert_eq!(env.get(key).map(String::as_str), (mode == "dlaa" && std::env::var_os(key).is_none()).then_some("1"));
                assert!(!native.streamer_env().contains_key(key));
            }
            native.dlss_fg = 0;
            native.tune[opt_at("LARP_PRESENT_SIZE")] = 1;
            assert_eq!(native.streamer_env()["LARP_PRESENT_SIZE"], "picture");
        }
    }

    #[test]
    fn dlss_quality_scheduling_preserves_overrides_and_other_profiles() {
        let mut c = Choices::read("res=1440\nseries_s=0\nfg_type=dlss\nLARP_REFLEX=boost", "dlss_enabled=1\ndlss_mode=quality\ndlss_framegen=2");
        let env = c.streamer_env();
        assert_eq!(env["LARP_FRAME_GENERATION"], "2x");
        assert!(!env.contains_key("LARP_BATCH_SPLIT"));
        assert!(!env.contains_key("LARP_ONE_QUEUE"));
        let key = "LARP_REFLEX_MARKER_OPT";
        assert_eq!(env.get(key).map(String::as_str), std::env::var_os(key).is_none().then_some("1"));
        c.fg_type = APEX;
        assert!(!c.streamer_env().contains_key(key));
        c.fg_type = 1;
        c.dlss_fg = 0;
        assert!(!c.streamer_env().contains_key("LARP_REFLEX_MARKER_OPT"));
    }

    #[test]
    fn ram_cache_auto_is_bounded_in_measured_1440_profiles() {
        let key = "LARP_DSTORAGE_RAM_CACHE_MIB";
        let dlss = DLSS_MODES.iter().position(|&mode| mode == "xess-quality").unwrap();
        let mut measured = Choices { res: 1, dlss, dlss_fg: 0, ..Choices::default() };
        assert!(!measured.streamer_env().contains_key(key));
        measured.tune[opt_at(key)] = 1;
        if std::env::var_os(key).is_none() {
            assert_eq!(measured.streamer_env()[key], "1024");
            measured.dlss = DLSS_MODES.iter().position(|&mode| mode == "dlaa").unwrap();
            assert_eq!(measured.streamer_env()[key], "768");
            measured.dlss_fg = 1;
            assert_eq!(measured.streamer_env()[key], "auto");
            measured.dlss_fg = 0;
            let other = Choices { dlss: 1, ..measured };
            assert_eq!(other.streamer_env()[key], "auto");
        }
    }
