//! The launcher: what `K9Launcher.exe` shows when it is started without
//! arguments (from Explorer, next to the game). It chooses what a run gets
//! ([`choices`]), translates shaders and warms pipelines, and starts the game;
//! each of these is this same executable with the arguments
//! `scripts/play.ps1` gives it.

mod choices;
mod cursor_host;
mod saves;
mod window;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write as _};
use std::time::{Duration, Instant};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr::null;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::{Context, Result};
use choices::Choices;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    TerminateJobObject,
};
#[cfg(test)]
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_CONSOLE, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, GetExitCodeProcess, INFINITE,
    PROCESS_INFORMATION, STARTUPINFOW, WaitForSingleObject,
};

const TITLE: &str = "game_scarlett_master.exe";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CANCELLED_CODE: u32 = 0xC000_013A;
static BUSY: AtomicBool = AtomicBool::new(false);
static CANCELLED: AtomicBool = AtomicBool::new(false);
static PROBE_SEQ: AtomicU64 = AtomicU64::new(0);
static ACTIVE_JOB: Mutex<Option<usize>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CacheCounts {
    shaders_fresh: bool,
    shaders_any: bool,
    shaders_count: usize,
    used_total: usize,
    used_missing: usize,
    known_total: usize,
    known_missing: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CacheHealth {
    Checking,
    Cold,
    Warm(CacheCounts),
}


#[derive(Clone, Debug, PartialEq, Eq)]
struct Progress {
    step: usize,
    steps: usize,
    title: String,
    done: usize,
    total: usize,
    detail: String,
}

fn fmt_num(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        let left = s.len() - i;
        if i > 0 && left.is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn fmt_elapsed(secs: u64) -> String {
    if secs >= 60 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}


fn parse_progress(line: &str, job: Job, step: usize, steps: usize) -> Option<Progress> {
    let parts: Vec<&str> = line.strip_prefix("PROGRESS ")?.split_whitespace().collect();
    match parts.as_slice() {
        ["shaders", files_done, files_total, shaders_done, elapsed] => {
            let files_done: usize = files_done.parse().ok()?;
            let files_total: usize = files_total.parse().ok()?;
            let shaders_done: usize = shaders_done.parse().ok()?;
            let elapsed: u64 = elapsed.parse().ok()?;
            let detail = if files_total == 0 {
                "Scanning game files...".to_owned()
            } else {
                format!(
                    "{} shaders cached  \u{00b7}  {} / {} files  \u{00b7}  {}",
                    fmt_num(shaders_done),
                    fmt_num(files_done),
                    fmt_num(files_total),
                    fmt_elapsed(elapsed)
                )
            };
            Some(Progress {
                step,
                steps,
                title: job.name().to_owned(),
                done: files_done,
                total: files_total,
                detail,
            })
        }
        ["warm", done, total, cached, compiled, elapsed] => {
            let done: usize = done.parse().ok()?;
            let total: usize = total.parse().ok()?;
            let cached: usize = cached.parse().ok()?;
            let compiled: usize = compiled.parse().ok()?;
            let elapsed: u64 = elapsed.parse().ok()?;
            let detail = if total == 0 {
                "All pipelines already up to date".to_owned()
            } else {
                format!(
                    "{} / {}  \u{00b7}  {} cached, {} compiled  \u{00b7}  {}",
                    fmt_num(done),
                    fmt_num(total),
                    fmt_num(cached),
                    fmt_num(compiled),
                    fmt_elapsed(elapsed)
                )
            };
            Some(Progress {
                step,
                steps,
                title: job.name().to_owned(),
                done,
                total,
                detail,
            })
        }
        _ => None,
    }
}

/// Shader-prep lines from `darner preload`. Step 0 is the quiet start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Prep {
    step: usize,
    done: u64,
    total: u64,
    since: Option<Instant>,
}

const PREP_STEPS: [&str; 3] = ["Translating shaders", "Building pipelines", "Storing them for loading"];

fn count_of(line: &str) -> Option<(u64, u64)> {
    let (done, rest) = line.split_once(" of ")?;
    let total: String = rest.chars().take_while(char::is_ascii_digit).collect();
    Some((done.trim().parse().ok()?, total.parse().ok()?))
}

fn number_before(line: &str, word: &str) -> Option<u64> {
    let before = &line[..line.find(word)?];
    let digits: String = before.trim_end().chars().rev().take_while(char::is_ascii_digit).collect();
    digits.chars().rev().collect::<String>().parse().ok()
}

fn note_prep(line: &str, p: &mut Prep) {
    let at = |step: usize, done: u64, total: u64, p: &mut Prep| {
        if p.step != step {
            p.since = None;
        }
        if p.since.is_none() && done > 0 {
            p.since = Some(Instant::now());
        }
        (p.step, p.done, p.total) = (step, done, total);
    };
    if let Some(rest) = line.strip_prefix("pipeline warm: ") {
        if let Some((done, total)) = count_of(rest.trim()) {
            at(if rest.contains("in the library") { 3 } else { 2 }, done, total, p);
        }
    } else if let Some(rest) = line.split_once(" shaders in the cache, file ").map(|(_, r)| r) {
        if let Some((file, files)) = count_of(rest) {
            at(1, file, files, p);
        }
    } else if line.contains(" pipelines known, ") {
        at(2, 0, number_before(line, " to make").unwrap_or(0), p);
    } else if line.starts_with("host pipeline library: making ") || line.starts_with("into the pipeline library: ") {
        at(3, 0, number_before(line, " pipelines").unwrap_or(0), p);
    } else if let Some((done, total)) = count_of(line)
        && line.split_once(" of ").is_some_and(|(n, _)| n.bytes().all(|b| b.is_ascii_digit()))
    {
        at(if line.contains(" in the library") { 3 } else { 2 }, done, total, p);
    }
}

fn time_left(p: &Prep, now: Instant) -> Option<String> {
    let secs = now.duration_since(p.since?).as_secs_f64();
    if secs < 8.0 || p.done == 0 || p.total <= p.done {
        return None;
    }
    let left = secs * (p.total - p.done) as f64 / p.done as f64;
    Some(if left < 90.0 { "about a minute left".to_owned() } else { format!("about {:.0} min left", left / 60.0) })
}

fn prep_view(p: &Prep) -> Progress {
    if p.step == 0 {
        return Progress {
            step: 1,
            steps: 1,
            title: "Preparing shaders".to_owned(),
            done: 0,
            total: 0,
            detail: "Reading what is already made".to_owned(),
        };
    }
    let name = PREP_STEPS.get(p.step - 1).copied().unwrap_or("Preparing shaders");
    let detail = if p.total == 0 {
        "Counting".to_owned()
    } else {
        let what = if p.step == 1 { "files" } else { "pipelines" };
        let mut count = format!(
            "{} of {} {what}  ({}%)",
            fmt_num(p.done as usize),
            fmt_num(p.total as usize),
            p.done * 100 / p.total
        );
        if let Some(left) = time_left(p, Instant::now()) {
            count.push_str("  \u{00b7}  ");
            count.push_str(&left);
        }
        count
    };
    Progress {
        step: p.step,
        steps: PREP_STEPS.len(),
        title: name.to_owned(),
        done: p.done as usize,
        total: p.total as usize,
        detail,
    }
}

fn engine_home() -> Result<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").context("no LOCALAPPDATA")?;
    Ok(PathBuf::from(local).join("leila-engine"))
}

/// The engine records a finished preload as `warmed/<first 16 of blake3(engine)>`.
fn warmed_mark(home: &Path, engine: &Path) -> Option<PathBuf> {
    let bytes = std::fs::read(engine).ok()?;
    let hash = blake3::hash(&bytes).to_hex();
    Some(home.join("warmed").join(&hash[..16]))
}

fn host_pipeline_made(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    for entry in rd.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            if host_pipeline_made(&entry.path()) {
                return true;
            }
        } else if entry.file_name().to_string_lossy().starts_with("host-pipelines.bin")
            && entry.metadata().is_ok_and(|m| m.len() > 0)
        {
            return true;
        }
    }
    false
}

/// True when `play` would otherwise open its own shader window.
fn shaders_need_prep(engine: &Path) -> bool {
    let Ok(home) = engine_home() else { return true };
    match warmed_mark(&home, engine) {
        Some(mark) if mark.is_file() => {
            let pipelines = home.join("cache").join("pipelines");
            pipelines.join("known-pipelines.bin").is_file() && !host_pipeline_made(&pipelines)
        }
        _ => true,
    }
}

fn record_warmup(engine: &Path) {
    let Ok(home) = engine_home() else { return };
    let Some(mark) = warmed_mark(&home, engine) else { return };
    if mark.is_file() {
        return;
    }
    if let Some(parent) = mark.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(mark);
}

/// Terminates the active headless build/warm job tree (if any).
fn cancel() {
    CANCELLED.store(true, Ordering::Release);
    if let Ok(guard) = ACTIVE_JOB.lock()
        && let Some(raw) = *guard
    {
        // SAFETY: valid Job Object handle owned while the child runs.
        unsafe { TerminateJobObject(raw as HANDLE, CANCELLED_CODE) };
    }
}

/// Checks shader & pipeline cache freshness asynchronously for `c`'s settings.
fn probe_cache(window: HWND, c: Choices) {
    let seq = PROBE_SEQ.fetch_add(1, Ordering::AcqRel) + 1;
    let target = window as usize;
    std::thread::spawn(move || {
        let health = probe_cache_sync(&c).unwrap_or(CacheHealth::Cold);
        if PROBE_SEQ.load(Ordering::Acquire) == seq {
            window::cache_updated(target as HWND, health);
        }
    });
}

fn count_files(dir: &Path) -> usize {
    let mut n = 0usize;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                stack.push(entry.path());
            } else {
                n += 1;
            }
        }
    }
    n
}

/// Whether the streamer has its list of pipelines from an earlier run. With
/// it, the game's own start queues every pipeline the list names and keeps
/// the title at its menu until they are made (the engine's
/// `pipeline::make`), so a separate warm, a whole second start of the game
/// before the real one, adds nothing; a new engine build makes them in that
/// start too. Only a first run, with no list, warms on its own.
fn streamer_warm_done(_engine: &Path) -> bool {
    let Ok(home) = engine_home() else { return false };
    let list = home.join("streamer-cache").join("pipelines").join("created-pipelines.bin");
    std::fs::metadata(&list).is_ok_and(|meta| meta.len() > 64)
}

fn probe_cache_sync(_c: &Choices) -> Result<CacheHealth> {
    let local = std::env::var_os("LOCALAPPDATA").context("no LOCALAPPDATA")?;
    let home = PathBuf::from(&local).join("leila-engine");
    if choices::engine_is_streamer(&choices::engine_path()) {
        let list = home.join("streamer-cache").join("pipelines").join("created-pipelines.bin");
        if std::fs::metadata(&list).is_ok_and(|meta| meta.len() > 64) {
            let shaders = count_files(&home.join("streamer-cache").join("shaders"));
            return Ok(CacheHealth::Warm(CacheCounts {
                shaders_fresh: true,
                shaders_any: shaders > 0,
                shaders_count: shaders,
                ..CacheCounts::default()
            }));
        }
        return Ok(CacheHealth::Cold);
    }
    let cache = home.join("cache");
    let count = std::fs::read_dir(&cache).map(|rd| rd.filter(|e| e.is_ok()).count()).unwrap_or(0);
    if count == 0 {
        return Ok(CacheHealth::Cold);
    }
    Ok(CacheHealth::Warm(CacheCounts {
        shaders_fresh: true,
        shaders_any: true,
        shaders_count: count,
        ..CacheCounts::default()
    }))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Job {
    Play,
}

impl Job {
    fn name(self) -> &'static str {
        match self {
            Job::Play => "The game",
        }
    }

    fn arguments(self) -> &'static [&'static str] {
        match self {
            Job::Play => &["run"],
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// The folder settings and logs are kept in.
fn home() -> Result<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").context("no LOCALAPPDATA")?;
    Ok(PathBuf::from(local).join("revictory"))
}

/// The folder this executable is in.
fn here() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default()
}

fn read(name: &str) -> String {
    home().ok().and_then(|h| std::fs::read_to_string(h.join(name)).ok()).unwrap_or_default()
}

/// Environment for a child job: inherits non-`VICTORY_*` variables plus path
/// variables, then applies the chosen launch settings.
fn job_env(job: Job, c: &Choices, dir: &Path, home: &Path, here: &Path, stamp: u64) -> Result<BTreeMap<String, (String, String)>> {
    const PATHS: [&str; 4] = ["VICTORY_CONFIG", "VICTORY_CACHE_DIR", "VICTORY_DATA_DIR", "VICTORY_FIDELITYFX_DIR"];
    let mut env = BTreeMap::new();
    for (k, v) in std::env::vars_os() {
        let name = k.to_string_lossy().into_owned();
        let upper = name.to_uppercase();
        if upper.starts_with("VICTORY_") && !PATHS.contains(&upper.as_str()) {
            continue;
        }
        env.insert(upper, (name, v.to_string_lossy().into_owned()));
    }
    let mut put = |k: &str, v: String| {
        env.insert(k.to_uppercase(), (k.to_owned(), v));
    };
    put("VICTORY_GAME_DIR", dir.to_string_lossy().into_owned());
    let _ = (c, job, stamp, home, here);
    Ok(env)
}

/// Quotes one Windows command-line argument per `CommandLineToArgvW` rules.
#[cfg(test)]
fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| matches!(c, ' ' | '\t' | '\n' | '\x0b' | '"')) {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut slashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => slashes += 1,
            '"' => {
                for _ in 0..(slashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                slashes = 0;
            }
            _ => {
                for _ in 0..slashes {
                    out.push('\\');
                }
                slashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..(slashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Builds a sorted UTF-16 `KEY=VALUE\0...\0\0` block for `CreateProcessW`
/// with `CREATE_UNICODE_ENVIRONMENT`.
#[cfg(test)]
fn env_block(env: &BTreeMap<String, (String, String)>) -> Vec<u16> {
    let mut out = Vec::new();
    for (k, v) in env.values() {
        out.extend(k.encode_utf16());
        out.push(b'=' as u16);
        out.extend(v.encode_utf16());
        out.push(0);
    }
    if out.is_empty() {
        out.push(0);
    }
    out.push(0);
    out
}

/// Spawns `exe` with `args` in a brand-new visible console window without
/// inheriting the parent's (possibly detached or ConPTY) standard handles,
/// which avoids `ERROR_NOT_SUPPORTED (os error 50)` from `CreateProcessW`.
#[cfg(test)]
fn run_in_new_console(
    exe: &Path,
    args: &[&str],
    env: &BTreeMap<String, (String, String)>,
    cwd: &Path,
) -> std::io::Result<u32> {
    let exe_str = exe.to_string_lossy();
    let app = wide(&exe_str);
    let mut cmdline_str = quote_arg(&exe_str);
    for arg in args {
        cmdline_str.push(' ');
        cmdline_str.push_str(&quote_arg(arg));
    }
    let mut cmdline = wide(&cmdline_str);
    let mut env_buf = env_block(env);
    let cwd_buf = (!cwd.as_os_str().is_empty()).then(|| wide(&cwd.to_string_lossy()));
    let cwd_ptr = cwd_buf.as_ref().map_or(null(), |v| v.as_ptr());

    let startup = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: valid NUL-terminated UTF-16 buffers, `bInheritHandles = 0`, and
    // `dwFlags = 0` so Windows gives the child fresh console stdio handles.
    let ok = unsafe {
        CreateProcessW(
            app.as_ptr(),
            cmdline.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NEW_CONSOLE | CREATE_UNICODE_ENVIRONMENT,
            env_buf.as_mut_ptr().cast(),
            cwd_ptr,
            &startup,
            &mut info,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: valid process and thread handles returned by `CreateProcessW`.
    unsafe {
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = u32::MAX;
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hThread);
        CloseHandle(info.hProcess);
        Ok(code)
    }
}

fn frame_warp_runtime(engine: &Path) -> bool {
    engine.with_file_name("reflex2").join("nvngx_latewarp.dll").is_file()
}

// Only reuse a successful local conversion test on the same GPU model and driver.
fn verified_rtz(engine: &Path) -> bool {
    let Ok(stamp) = std::fs::read_to_string(engine.with_file_name("rtz-verified.txt")) else { return false };
    let Some(root) = std::env::var_os("SystemRoot") else { return false };
    let Ok(info) = Command::new(Path::new(&root).join("System32/nvidia-smi.exe"))
        .args(["--query-gpu=pci.device_id,driver_version", "--format=csv,noheader,nounits"])
        .creation_flags(CREATE_NO_WINDOW)
        .output() else { return false };
    let gpu = String::from_utf8_lossy(&info.stdout);
    info.status.success() && gpu.lines().count() == 1 && gpu.starts_with("0x") && gpu.trim() == stamp.trim()
}

// The Windows loader resolves winmm before main. Only the Apex copy of the
// engine lives beside OptiScaler, leaving the standard renderer untouched.
fn apex_engine(engine: &Path) -> Result<PathBuf> {
    let dir = engine.with_file_name("anr");
    let exe = choices::engine_in(&dir);
    let model = dir.join("OptiScaler/custom/Apex Neural Rendering FG/dlssg");
    for file in [exe.clone(), dir.join("winmm.dll"), dir.join("OptiScaler.ini"),
                 model.join("nvngx_dlssg.dll"), model.join("nr_fg.ini"), model.join("kernels/pack.nrx")] {
        anyhow::ensure!(file.is_file(), "Apex needs {}. Repair Apex or switch generators under Frames.", file.display());
    }
    anyhow::ensure!(
        blake3::hash(&std::fs::read(&exe)?) == blake3::hash(&std::fs::read(engine)?),
        "Apex needs the matching K9 engine. Update Apex or switch generators under Frames."
    );
    let ini = engine.with_file_name("ReShade.ini");
    if ini.is_file() {
        std::fs::copy(ini, dir.join("ReShade.ini")).context("Could not sync the Apex graphics settings")?;
    }
    Ok(exe)
}

/// The engine, started with the menu's choices. Its own shader window is not used.
fn play_command(c: &Choices, game: &Path, engine: &Path, warm: bool) -> Result<Command> {
    anyhow::ensure!(engine.is_file(), "The game engine was not found at {}", engine.display());
    let streamer = choices::engine_is_streamer(engine);
    let apex = c.apex_active() && !warm;
    let mut cmd = if apex {
        anyhow::ensure!(streamer, "Apex requires the K9 streaming engine.");
        Command::new(apex_engine(engine)?)
    } else {
        Command::new(engine)
    };
    if streamer {
        cmd.args(c.streamer_args(game));
        // Off and unsupported modes must also suppress an inherited opt-in.
        cmd.env_remove("LARP_RR");
        cmd.env_remove("LARP_APEX_FG");
        cmd.env_remove("LARP_FRAME_WARP").env_remove("LARP_REFLEX2");
        if std::env::var_os("LARP_SHADER_BYTECODE").is_none() && engine.with_file_name("shared-scratch.dll").is_file() {
            cmd.env("LARP_SHADER_BYTECODE", "goose");
        }
        for (key, value) in c.streamer_env() {
            if key == "LARP_FRAME_WARP" && !frame_warp_runtime(&engine) {
                continue;
            }
            cmd.env(key, value);
        }
        if apex {
            cmd.env("LARP_APEX_FG", "1");
            let sdk = choices::streamline_dir().context("Apex requires the NVIDIA Streamline runtime.")?;
            for file in ["sl.interposer.dll", "sl.dlss_g.dll", "sl.reflex.dll", "nvngx_dlssg.dll"] {
                anyhow::ensure!(sdk.join(file).is_file(), "Apex requires {file} in {}", sdk.display());
            }
            cmd.env("LARP_STREAMLINE_DIR", sdk);
        }
        // An inherited warning filter otherwise hides both periodic frame reports.
        if std::env::var_os("LARP_LOG").is_none()
            && std::env::var("RUST_LOG").is_ok_and(|v| v.trim().eq_ignore_ascii_case("warn"))
        {
            cmd.env("LARP_LOG", "warn,larp_gpu::performance=info");
        }
        // The RenoDX add-on does DLSS 5 when it is installed (the DLSS 5 rows
        // are written to its settings by `keep`); the engine's own stays off.
        if choices::dlss5_addon_ini().is_some() {
            cmd.env("LARP_DLSS5", "off");
        }
        cmd.env_remove("LARP_F16_RTZ_CHECKED");
        if std::env::var_os("LARP_F16_RTZ_CHECKED").is_none() && verified_rtz(engine) {
            cmd.env("LARP_F16_RTZ_CHECKED", "1");
        }
        cmd.env_remove("LARP_RT_WHOLE");
    } else {
        cmd.args(c.play_args(game));
    }
    if let Some(dir) = Path::new(cmd.get_program()).parent().map(Path::to_owned) {
        cmd.current_dir(dir);
    }
    Ok(cmd)
}

/// Guard that binds a spawned child to a kill-on-close Job Object and exposes
/// it in [`ACTIVE_JOB`] so [`cancel`] kills the entire process tree.
struct JobGuard(HANDLE);

impl JobGuard {
    fn attach(process: HANDLE) -> Option<Self> {
        // SAFETY: standard Win32 Job Object creation and assignment.
        unsafe {
            let h = CreateJobObjectW(null(), null());
            if h.is_null() {
                return None;
            }
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let _ = SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            let _ = AssignProcessToJobObject(h, process);
            if let Ok(mut slot) = ACTIVE_JOB.lock() {
                *slot = Some(h as usize);
            }
            Some(Self(h))
        }
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        if let Ok(mut slot) = ACTIVE_JOB.lock()
            && *slot == Some(self.0 as usize)
        {
            *slot = None;
        }
        // SAFETY: owned handle returned by `CreateJobObjectW`.
        unsafe { CloseHandle(self.0) };
    }
}

/// Runs a headless shader-translation or pipeline-warming child process with
/// piped output, streaming live `PROGRESS` lines into the launcher UI while
/// mirroring normal output into `launcher-output.txt`.
fn run_with_progress(
    job: Job,
    step: usize,
    steps: usize,
    exe: &Path,
    env: &BTreeMap<String, (String, String)>,
    here: &Path,
    log_path: &Path,
    append_log: bool,
    window: HWND,
) -> Result<u32> {
    let mut cmd = Command::new(exe);
    cmd.args(job.arguments()).arg("--progress");
    cmd.env_clear();
    for (k, v) in env.values() {
        cmd.env(k, v);
    }
    if !here.as_os_str().is_empty() {
        cmd.current_dir(here);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd.spawn().with_context(|| format!("{} could not be started", job.name()))?;
    let _job_guard = JobGuard::attach(child.as_raw_handle() as HANDLE);
    if CANCELLED.load(Ordering::Acquire) {
        cancel();
    }

    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(append_log)
        .truncate(!append_log)
        .open(log_path)?;
    let log = std::sync::Arc::new(Mutex::new(log_file));
    if let Ok(mut f) = log.lock() {
        let _ = writeln!(f, "=== {} ===", job.name());
    }

    // Drain stderr on a helper thread so the pipe can never deadlock.
    let stderr_handle = child.stderr.take().map(|err| {
        let log = std::sync::Arc::clone(&log);
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if let Ok(mut f) = log.lock() {
                    let _ = writeln!(f, "{line}");
                }
            }
        })
    });

    window::progress(
        window,
        Some(Progress {
            step,
            steps,
            title: job.name().to_owned(),
            done: 0,
            total: 0,
            detail: "Starting...".to_owned(),
        }),
    );

    if let Some(out) = child.stdout.take() {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if let Some(p) = parse_progress(&line, job, step, steps) {
                window::progress(window, Some(p));
            } else if let Ok(mut f) = log.lock() {
                let _ = writeln!(f, "{line}");
            }
        }
    }
    if let Some(h) = stderr_handle {
        let _ = h.join();
    }
    let code = child.wait()?.code().unwrap_or(-1) as u32;
    Ok(if CANCELLED.load(Ordering::Acquire) { CANCELLED_CODE } else { code })
}

/// Runs `preload <game folder> --all` and draws its stdout in this window.
/// The engine's own shader window is never started.
fn run_preload(engine: &Path, game_dir: &Path, log_path: &Path, window: HWND) -> Result<u32> {
    let mut prep = Prep::default();
    window::progress(window, Some(prep_view(&prep)));
    let mut cmd = Command::new(engine);
    cmd.arg("preload").arg(game_dir).arg("--all");
    cmd.env_remove("LEILA_LOG_FILE");
    if let Some(dir) = engine.parent() {
        cmd.current_dir(dir);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    let mut child = cmd.spawn().context("Shader preparation could not be started")?;
    let _job_guard = JobGuard::attach(child.as_raw_handle() as HANDLE);
    if CANCELLED.load(Ordering::Acquire) {
        cancel();
    }

    let log_file = std::fs::OpenOptions::new().create(true).append(true).open(log_path)?;
    let log = std::sync::Arc::new(Mutex::new(log_file));
    if let Ok(mut f) = log.lock() {
        let _ = writeln!(f, "=== Preparing shaders ===");
    }
    let stderr_handle = child.stderr.take().map(|err| {
        let log = std::sync::Arc::clone(&log);
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if let Ok(mut f) = log.lock() {
                    let _ = writeln!(f, "{line}");
                }
            }
        })
    });

    let mut painted = Instant::now() - Duration::from_secs(1);
    if let Some(out) = child.stdout.take() {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            let before = (prep.step, prep.done, prep.total);
            note_prep(&line, &mut prep);
            if (prep.step, prep.done, prep.total) != before && painted.elapsed() >= Duration::from_millis(100) {
                window::progress(window, Some(prep_view(&prep)));
                painted = Instant::now();
            }
            if let Ok(mut f) = log.lock() {
                let _ = writeln!(f, "{line}");
            }
        }
    }
    window::progress(window, Some(prep_view(&prep)));
    if let Some(h) = stderr_handle {
        let _ = h.join();
    }
    let code = child.wait()?.code().unwrap_or(-1) as u32;
    Ok(if CANCELLED.load(Ordering::Acquire) { CANCELLED_CODE } else { code })
}

/// Runs the streamer until its pipeline list is stored, and draws that in
/// this window. The game window stays hidden. Cancel does not start the game.
fn run_streamer_warm(c: &Choices, game: &Path, log_path: &Path, window: HWND) -> Result<u32> {
    let mut prep = Prep::default();
    window::progress(window, Some(prep_view(&prep)));
    let mut cmd = play_command(c, game, &choices::engine_path(), true)?;
    cmd.env("LARP_WARM_ONLY", "1");
    cmd.env_remove("LARP_FRAME_WARP");
    cmd.env_remove("LARP_SKIP_PIPELINE_HOLD");
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    let mut child = cmd.spawn().context("Shader preparation could not be started")?;
    let _job_guard = JobGuard::attach(child.as_raw_handle() as HANDLE);
    if CANCELLED.load(Ordering::Acquire) {
        cancel();
    }
    let log_file = std::fs::OpenOptions::new().create(true).append(true).open(log_path)?;
    let log = std::sync::Arc::new(Mutex::new(log_file));
    if let Ok(mut f) = log.lock() {
        let _ = writeln!(f, "=== Preparing shaders ===");
    }
    let stderr_handle = child.stderr.take().map(|err| {
        let log = std::sync::Arc::clone(&log);
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if let Ok(mut f) = log.lock() {
                    let _ = writeln!(f, "{line}");
                }
            }
        })
    });
    let mut painted = Instant::now() - Duration::from_secs(1);
    if let Some(out) = child.stdout.take() {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            let before = (prep.step, prep.done, prep.total);
            note_prep(&line, &mut prep);
            if (prep.step, prep.done, prep.total) != before && painted.elapsed() >= Duration::from_millis(100) {
                window::progress(window, Some(prep_view(&prep)));
                painted = Instant::now();
            }
            if let Ok(mut f) = log.lock() {
                let _ = writeln!(f, "{line}");
            }
        }
    }
    window::progress(window, Some(prep_view(&prep)));
    if let Some(h) = stderr_handle {
        let _ = h.join();
    }
    let code = child.wait()?.code().unwrap_or(-1) as u32;
    Ok(if CANCELLED.load(Ordering::Acquire) { CANCELLED_CODE } else { code })
}

/// Does `jobs` one after the other, up to the first that fails.
fn start(window: HWND, jobs: Vec<Job>, c: Choices) {
    if BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    CANCELLED.store(false, Ordering::Release);
    let target = window as usize;
    let prep_steps = jobs.iter().filter(|j| **j != Job::Play).count();
    std::thread::spawn(move || {
        let (mut code, mut last) = (0u32, Job::Play);
        let mut prep_idx = 0usize;
        for job in jobs {
            if CANCELLED.load(Ordering::Acquire) {
                code = CANCELLED_CODE;
                break;
            }
            last = job;
            if job != Job::Play {
                prep_idx += 1;
            }
            window::status(target as HWND, &format!("{} ...", job.name()));
            match one(job, prep_idx, prep_steps, &c, target as HWND) {
                Ok(0) => {}
                Ok(failed) => {
                    code = failed;
                    break;
                }
                Err(e) => {
                    code = u32::MAX;
                    window::say(target as HWND, &format!("{e:#}"));
                    break;
                }
            }
        }
        window::progress(target as HWND, None);
        BUSY.store(false, Ordering::Release);
        window::done(target as HWND, code, last);
    });
}

fn one(job: Job, step: usize, steps: usize, c: &Choices, window: HWND) -> Result<u32> {
    let game = Path::new(&c.exe);
    let dir = game.parent().filter(|p| p.is_dir()).context("The game's executable was not found.")?;
    let home = home()?;
    std::fs::create_dir_all(home.join("logs"))?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
    let here = here();
    let env = job_env(job, c, dir, &home, &here, stamp)?;
    let log_path = home.join("logs").join("launcher-output.txt");
    if job == Job::Play {
        let engine = choices::engine_path();
        anyhow::ensure!(engine.is_file(), "The game engine was not found at {}", engine.display());
        // Keep the previous run before truncating the live log, including crash logs.
        if log_path.is_file() {
            let archive_stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
            let archive = log_path.with_file_name(format!("play-before-{archive_stamp}.txt"));
            let mut prior = std::fs::File::open(&log_path)?;
            let mut saved = std::fs::OpenOptions::new().write(true).create_new(true).open(archive)?;
            std::io::copy(&mut prior, &mut saved)?;
        }
        let engine_hash = blake3::hash(&std::fs::read(&engine)?);
        let mut log = std::fs::File::create(&log_path)?;
        writeln!(log, "K9Launcher run {stamp}; engine={} blake3={engine_hash}", engine.display())?;
        writeln!(log, "{}\n{}", c.own(), c.menu(""))?;
        drop(log);
        let streamer = choices::engine_is_streamer(&engine);
        if streamer && !streamer_warm_done(&engine) {
            window::status(window, "Preparing shaders...");
            let code = run_streamer_warm(c, game, &log_path, window)?;
            if code == CANCELLED_CODE || CANCELLED.load(Ordering::Acquire) {
                return Ok(CANCELLED_CODE);
            }
            if code != 0 {
                window::say(
                    window,
                    "Shader preparation stopped before the cache was ready. The game was not started.",
                );
                return Ok(code);
            }
            record_warmup(&engine);
        } else if !streamer && shaders_need_prep(&engine) {
            window::status(window, "Preparing shaders...");
            let code = run_preload(&engine, dir, &log_path, window)?;
            if code == CANCELLED_CODE || CANCELLED.load(Ordering::Acquire) {
                return Ok(CANCELLED_CODE);
            }
            if code == 0 {
                record_warmup(&engine);
            }
        }
        window::progress(window, None);
        window::status(window, "Starting the game...");
        let mut cmd = play_command(c, game, &engine, false)?;
        if streamer {
            cmd.env("LARP_SKIP_PIPELINE_HOLD", "1");
            cmd.env_remove("LARP_WARM_ONLY");
        }
        let out = std::fs::OpenOptions::new().create(true).append(true).open(&log_path)?;
        if c.apex_active() {
            writeln!(&out, "Apex Neural Rendering FG requested via {}", Path::new(cmd.get_program()).display())?;
        }
        cmd.stdin(Stdio::null()).stdout(out.try_clone()?).stderr(out).creation_flags(CREATE_NO_WINDOW);
        let mut child = cmd.spawn().context("The game could not be started")?;
        window::hide(window);
        let cursor = c.mouse_capture.then(|| cursor_host::watch(child.id(), &log_path));
        let stop_brand = std::sync::Arc::new(AtomicBool::new(false));
        let stop_flag = std::sync::Arc::clone(&stop_brand);
        std::thread::spawn(move || window::brand_until(&stop_flag));
        let code = child.wait()?.code().unwrap_or(-1) as u32;
        stop_brand.store(true, Ordering::Relaxed);
        drop(cursor);
        Ok(if CANCELLED.load(Ordering::Acquire) { CANCELLED_CODE } else { code })
    } else {
        let exe = std::env::current_exe()?;
        run_with_progress(job, step, steps, &exe, &env, &here, &log_path, step > 1, window)
    }
}

/// Keeps what the window shows. (What the game's menu saved meanwhile is read
/// again when a run is over, before the window can be used.)
fn keep(c: &Choices) -> Result<()> {
    let home = home()?;
    std::fs::create_dir_all(&home)?;
    std::fs::write(home.join("launcher.txt"), c.own())?;
    std::fs::write(home.join("overlay.txt"), c.menu(&read("overlay.txt")))?;
    c.write_engine_settings()?;
    if let Some(ini) = choices::dlss5_addon_ini() {
        // ReShade's own file: a read that fails for any reason other than a
        // missing file writes nothing, so its other settings are never lost.
        let old = match std::fs::read_to_string(&ini) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(anyhow::anyhow!("{}: {e}", ini.display())),
        };
        let new = c.dlss5_addon_text(&old);
        if new != old {
            std::fs::write(&ini, new)?;
        }
    }
    // The game's own settings, in the engine's file beside the saves. Its F10
    // menu writes there too; `kept` reads that back after every run, and the
    // window cannot be closed while the game runs.
    if let Some(ini) = choices::title_settings_ini() {
        let old = std::fs::read_to_string(&ini).map_err(|e| anyhow::anyhow!("{}: {e}", ini.display()))?;
        let new = c.title_settings_text(&old);
        if new != old {
            std::fs::write(&ini, new)?;
        }
    }
    Ok(())
}

fn new_profile(local: &Path, title: Option<&Path>, addon: Option<&Path>) -> bool {
    title.is_none()
        && addon.is_none_or(|p| matches!(p.try_exists(), Ok(false)))
        && ["revictory/launcher.txt", "revictory/overlay.txt", "leila-engine/leila-settings.txt"]
            .iter()
            .all(|file| matches!(local.join(file).try_exists(), Ok(false)))
}

/// What was kept. A game in this folder wins. Otherwise a saved game is
/// used, and if that file is gone the game is taken from the folder above
/// or from a Game folder.
fn kept() -> Choices {
    let title = choices::title_settings_ini();
    let addon = choices::dlss5_addon_ini();
    let fresh = std::env::var_os("LOCALAPPDATA")
        .is_some_and(|dir| new_profile(Path::new(&dir), title.as_deref(), addon.as_deref()));
    let mut c = if fresh {
        Choices::native_1440()
    } else {
        Choices::read(&read("launcher.txt"), &read("overlay.txt"))
    };
    // What the add-on's in-game panel saved wins over the launcher's copy.
    if let Some(text) = addon.and_then(|ini| std::fs::read_to_string(ini).ok()) {
        c.take_dlss5_addon(&text);
    }
    // So does what the engine's F10 menu saved of the game's own settings.
    if let Some(text) = title.and_then(|ini| std::fs::read_to_string(ini).ok()) {
        c.take_title_settings(&text);
    }
    let dir = here();
    let beside = dir.join(TITLE);
    if beside.is_file() {
        c.exe = beside.to_string_lossy().into_owned();
    } else if !Path::new(&c.exe).is_file() {
        c.exe = nearby_game(&dir).map(|path| path.to_string_lossy().into_owned()).unwrap_or_default();
    }
    if choices::engine_is_streamer(&choices::engine_path()) {
        c.ray_tracing = true;
        c.software_rt = false;
        if !matches!(c.fg_type, 2 | choices::APEX) {
            c.fg_type = 1;
        }
        if c.dlss_fg > 3 {
            c.dlss_fg = 3;
        }
    }
    c
}

/// `game_scarlett_master.exe` one folder up, or in a Game folder next to
/// this program. Used when the launcher was unpacked as its own folder.
fn nearby_game(dir: &Path) -> Option<PathBuf> {
    let mut places = Vec::new();
    if let Some(parent) = dir.parent() {
        places.push(parent.join(TITLE));
        places.push(parent.join("Game").join(TITLE));
    }
    places.push(dir.join("Game").join(TITLE));
    places.into_iter().find(|path| path.is_file())
}

/// Shows the launcher until it is closed.
pub(crate) fn run() -> Result<()> {
    window::run()
}

#[cfg(test)]
#[path = "cursor_policy.rs"]
mod cursor_policy;

#[cfg(test)]
mod prep_tests {
    use super::*;

    #[test]
    fn warm_lines_move_the_dock() {
        let mut prep = Prep::default();
        note_prep("19150 shaders in the cache, file 19150 of 19150", &mut prep);
        assert_eq!((prep.step, prep.done, prep.total), (1, 19150, 19150));
        note_prep("74349 pipelines known, 74349 to make", &mut prep);
        assert_eq!((prep.step, prep.done, prep.total), (2, 0, 74349));
        note_prep("pipeline warm: 10 of 74349", &mut prep);
        assert_eq!((prep.step, prep.done, prep.total), (2, 10, 74349));
        note_prep("pipeline warm: 74349 of 74349 in the library", &mut prep);
        assert_eq!((prep.step, prep.done, prep.total), (3, 74349, 74349));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_run_requires_all_profile_files_to_be_absent() {
        let dir = std::env::temp_dir().join(format!("k9-profile-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let addon = dir.join("ReShade.ini");
        assert!(new_profile(&dir, None, Some(&addon)));
        assert!(!new_profile(&dir, Some(Path::new("settings.ini")), None));
        for file in ["revictory/launcher.txt", "revictory/overlay.txt", "leila-engine/leila-settings.txt", "ReShade.ini"] {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "").unwrap();
            assert!(!new_profile(&dir, None, Some(&addon)), "{file}");
            std::fs::remove_file(path).unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_apex_cannot_silently_launch_a_different_generator() {
        let path = std::env::temp_dir().join(format!("missing-k9-{}/darner.exe", std::process::id()));
        assert!(apex_engine(&path).is_err());
    }

    #[test]
    #[ignore = "requires a locally qualified NVIDIA test fixture"]
    fn verified_conversion_matches_for_warmup_and_gameplay() {
        let engine = PathBuf::from(std::env::var_os("K9_RTZ_TEST_ENGINE").unwrap());
        let c = Choices::read("fg_type=dlss", "dlss_mode=quality\ndlss_framegen=2");
        for warm in [true, false] {
            let cmd = play_command(&c, Path::new("game_scarlett_master.exe"), &engine, warm).unwrap();
            assert!(cmd.get_envs().any(|(k,v)| k == "LARP_F16_RTZ_CHECKED" && v == Some("1".as_ref())));
        }
        assert!(!verified_rtz(&engine.join("unqualified/darner.exe")));
    }

    #[test]
    #[ignore = "requires the staged Apex and Streamline runtimes"]
    fn staged_apex_selects_the_proxy_only_for_gameplay() {
        let engine = PathBuf::from(std::env::var_os("K9_ANR_TEST_ENGINE").unwrap());
        let game = Path::new("game_scarlett_master.exe");
        let mut c = Choices::read("fg_type=apex", "dlss_mode=dlaa\ndlss_framegen=2");
        let proxy = engine.with_file_name("anr").join("darner.exe");
        let play = play_command(&c, game, &engine, false).unwrap();
        assert_eq!(play.get_program(), proxy.as_os_str());
        let apex_enabled = |cmd: &Command| cmd.get_envs().any(|(k, v)| k == "LARP_APEX_FG" && v.is_some_and(|v| v == "1"));
        assert!(apex_enabled(&play));
        assert_eq!(play.get_current_dir(), proxy.parent());
        let warm = play_command(&c, game, &engine, true).unwrap();
        assert_eq!(warm.get_program(), engine.as_os_str());
        assert!(!apex_enabled(&warm));
        c.dlss_fg = 0;
        let off = play_command(&c, game, &engine, false).unwrap();
        assert_eq!(off.get_program(), engine.as_os_str());
        assert!(!apex_enabled(&off));
    }

    #[test]
    fn a_game_one_folder_up_is_used_when_none_is_saved() {
        let root = std::env::temp_dir().join(format!("k9-near-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game_dir = root.join("GameFiles");
        let pack = game_dir.join("K9");
        std::fs::create_dir_all(&pack).unwrap();
        let game = game_dir.join(TITLE);
        std::fs::write(&game, b"x").unwrap();
        assert_eq!(nearby_game(&pack).as_deref(), Some(game.as_path()));
        assert!(nearby_game(&game_dir).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn quotes_windows_arguments_and_builds_env_block() {
        assert_eq!(quote_arg("warm"), "warm");
        assert_eq!(quote_arg("--used"), "--used");
        assert_eq!(quote_arg(r"C:\My Games\victory.exe"), r#""C:\My Games\victory.exe""#);
        assert_eq!(quote_arg(r#"a "b" c\"#), r#""a \"b\" c\\""#);

        let mut env = BTreeMap::new();
        env.insert("B".into(), ("B".into(), "2".into()));
        env.insert("A".into(), ("a".into(), "1".into()));
        let block = env_block(&env);
        let decoded = String::from_utf16(&block).unwrap();
        assert_eq!(decoded, "a=1\0B=2\0\0");
    }

    #[test]
    fn spawns_child_in_new_console_without_os_error_50() {
        let mut env = BTreeMap::new();
        for (k, v) in std::env::vars_os() {
            let name = k.to_string_lossy().into_owned();
            env.insert(name.to_uppercase(), (name, v.to_string_lossy().into_owned()));
        }
        let comspec = std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into());
        let code = run_in_new_console(Path::new(&comspec), &["/c", "exit", "0"], &env, Path::new(""))
            .expect("CreateProcessW with CREATE_NEW_CONSOLE should not fail with os error 50");
        assert_eq!(code, 0);
    }

    #[test]
    fn parses_progress_lines() {
        let p = parse_progress("PROGRESS shaders 18 42 14200 12", Job::Play, 1, 2).unwrap();
        assert_eq!((p.step, p.steps, p.done, p.total), (1, 2, 18, 42));
        assert!(p.detail.contains("14,200") && p.detail.contains("18 / 42") && p.detail.contains("12s"));

        let w = parse_progress("PROGRESS warm 1280 2000 420 860 75", Job::Play, 2, 2).unwrap();
        assert_eq!((w.done, w.total), (1280, 2000));
        assert!(w.detail.contains("1,280 / 2,000") && w.detail.contains("420 cached") && w.detail.contains("1m 15s"));

        let mut prep = Prep::default();
        let start = prep_view(&prep);
        assert_eq!(start.title, "Preparing shaders");
        assert_eq!(start.detail, "Reading what is already made");
        note_prep("25000 shaders in the cache, file 812 of 2410 (33 %), 41 % of bytes), 173 s", &mut prep);
        assert_eq!((prep.step, prep.done, prep.total), (1, 812, 2410));
        let files = prep_view(&prep);
        assert_eq!((files.step, files.steps, files.done, files.total), (1, 3, 812, 2410));
        assert_eq!(files.title, "Translating shaders");
        assert!(files.detail.contains("812 of 2,410 files"));
        note_prep("83559 pipelines known, 83559 to warm, named in 2.1 s; 62500 to make, 10 processes", &mut prep);
        assert_eq!((prep.step, prep.done, prep.total), (2, 0, 62500));
        note_prep("3000 of 62500, 95 s", &mut prep);
        assert_eq!((prep.step, prep.done, prep.total), (2, 3000, 62500));
        assert_eq!(prep_view(&prep).title, "Building pipelines");
        note_prep("into the pipeline library: 5595 pipelines", &mut prep);
        assert_eq!((prep.step, prep.done, prep.total), (3, 0, 5595));
        note_prep("1000 of 5595 in the library, 12 s", &mut prep);
        assert_eq!((prep.step, prep.done, prep.total), (3, 1000, 5595));
        let store = prep_view(&prep);
        assert_eq!(store.title, "Storing them for loading");
        assert!(store.detail.contains("1,000 of 5,595 pipelines"));
    }
}
