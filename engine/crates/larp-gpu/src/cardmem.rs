//! The card's memory as one budget for the whole layer: what the system
//! allows, what the layer aims to stay under, and what each pool may be
//! asked to give up for it.
//!
//! The system accounts a budget of the card's own memory to the process and
//! does not refuse what goes past it: it moves the excess to the PC's
//! memory, the card then reads it from there, and frames take seconds until
//! the device is removed (two release runs on a card with a budget of
//! 7.1 GB, as a Series S: 11.8 and 13.6 GB in use at the removal). Nothing
//! of the title's sizes itself by the host's card (its budgets are constants
//! by console), so the bound is the layer's to keep. `crate::hostmem` is
//! the account of what each pool holds; this module is what is done with it.
//!
//! **The figures.** The system's budget and use ([`figures`]) are asked once
//! a frame and held: every reader in a frame goes by the same figures, and
//! a copy made on a title thread costs no call into the system. The launch
//! may name a lower budget (`larp run --card-budget`, [`ask`]): for a
//! card other programs share, and for a run on a large card that is to
//! behave as a small one.
//!
//! **The target** is the budget less a margin ([`Figures::target`]): the
//! system's budget moves by hundreds of MB while a title runs, and what no
//! pool names (the runtime's and the driver's own) grows with it. The layer
//! aims to keep the use at or under the target. Memory that another part of
//! the process takes on its own, and late, is held back from the target
//! from the start ([`held_back`]): the DLSS 5 add-on beside the engine makes
//! its features and working surfaces (about 1 GB) only when it is turned
//! on, often long after the world loaded. Not held back, the kept textures
//! and the heaps had grown into that room by then, and the heaps' memory
//! does not come back, the kept textures lying among the title's (a run on
//! a 16 GB card: 14.5 GB in use against a budget of 14.8 GB once it was on,
//! with 1.5 GB free inside the streamed textures' heaps).
//!
//! **The classes.** A pool is of one class ([`Class`]), which says what is
//! done with it when the use nears the target, in this order:
//! - a cache is dropped (the kept mip textures, `crate::mips` `Store::trim`;
//!   free space of the layer's heaps);
//! - what can be placed in the PC's memory instead is placed there
//!   ([`may_place`], asked when a copy is made);
//! - the title's own demand is left to the title, which bounds it by its
//!   stream budget: that budget stepped down while the world ran had the
//!   title retry refused loads tens of thousands of times a frame and shed
//!   slowly, so nothing here moves it; the player can ask for coarser
//!   streamed textures (the texture detail, [`ask_texture_drop`]), which the
//!   title then streams by its own level choice;
//! - the rest is required and is never refused.
//!
//! What was given up is counted in every build and said with the account's
//! line ([`line`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::hostmem::Pool;

/// What may be done with a pool's memory when the use nears the target
/// (module comment), in the order it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    /// Held to save work, made again from what the title or the layer still
    /// has: dropped first.
    Cache = 0,
    /// On the card for speed, with a variant in the PC's memory.
    Placeable,
    /// What the title streams, bounded by its own stream budget.
    TitleDemand,
    /// What the title's frame cannot do without.
    Required,
}

/// Every class, in [`Class`]'s order, with its name in the line.
pub(crate) const CLASSES: [(Class, &str); 4] = [
    (Class::Cache, "cache"),
    (Class::Placeable, "placeable"),
    (Class::TitleDemand, "the title's streaming"),
    (Class::Required, "required"),
];

/// The class of `pool`'s memory on the card. The streamed textures are two
/// classes in one pool: the kept ones are a cache, counted apart by the
/// caller (`crate::mips::kept_bytes`).
pub(crate) fn class(pool: Pool) -> Class {
    match pool {
        Pool::Streamed | Pool::Geometry => Class::TitleDemand,
        Pool::Copies | Pool::Bind => Class::Placeable,
        Pool::Textures
        | Pool::FedHeap
        | Pool::RayTracing
        | Pool::FrameGen
        | Pool::Sharpen
        | Pool::Upload
        | Pool::ReadBack
        | Pool::Diagnostics
        | Pool::AliasPool => Class::Required,
    }
}

/// The budget the launch asked for, in bytes; 0: the system's.
static ASKED: AtomicU64 = AtomicU64::new(0);

/// Bytes held back from the target for memory a part of the process that
/// is not the layer's takes on its own and late (module comment, "The
/// target"); set at the launch ([`ask`]).
static HELD_BACK: AtomicU64 = AtomicU64::new(0);

/// What the DLSS 5 add-on takes when it is turned on (a run on a 16 GB card:
/// the card's use rose from 13.4 to 14.5 GB in the half minute it was).
const DLSS5_ADDON: u64 = 1 << 30;

/// What is held back for the run, and for what: `LARP_CARD_HOLD_MB` where
/// set, else the active add-on's allowance.
fn held_back() -> (u64, String) {
    let addon = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("renodx-dlss5.addon64")))
        .filter(|path| path.is_file());
    // K9 turns off the engine's own evaluator even when RenoDX is running.
    // Its temporary second workset needs room during scene transitions.
    let ini = addon.as_ref().and_then(|p| std::fs::read_to_string(p.with_file_name("ReShade.ini")).ok());
    let native = std::env::var("LARP_DLSS5").ok();
    held_for(
        std::env::var("LARP_CARD_HOLD_MB").ok().as_deref(),
        ini.as_deref().and_then(addon_enabled).or(native.as_deref()),
        addon.as_deref(),
    )
}

fn addon_enabled(ini: &str) -> Option<&str> {
    let mut inside = false;
    for line in ini.trim_start_matches('\u{feff}').lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line.eq_ignore_ascii_case("[RenoDX.DLSS5]");
        } else if inside && let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("NeuralUplift") && matches!(value.trim(), "0" | "1")
        {
            return Some(value.trim());
        }
    }
    None
}

fn held_for(hold_mb: Option<&str>, dlss5: Option<&str>, addon: Option<&std::path::Path>) -> (u64, String) {
    if let Some(mb) = hold_mb.and_then(|v| v.trim().parse::<u64>().ok()) {
        return (mb << 20, "LARP_CARD_HOLD_MB".to_owned());
    }
    let off = dlss5.is_some_and(|v| {
        let v = v.trim();
        v == "0" || ["off", "false", "no"].iter().any(|w| v.eq_ignore_ascii_case(w))
    });
    match addon {
        Some(_) if off => (0, String::new()),
        Some(path) => (DLSS5_ADDON, format!("the DLSS 5 add-on beside the engine ({})", path.display())),
        None => (0, String::new()),
    }
}

#[cfg(test)]
mod held_tests {
    use super::{DLSS5_ADDON, addon_enabled, held_for};
    use std::path::Path;

    #[test]
    fn addon_does_not_share_the_engine_switch() {
        let addon = Some(Path::new("renodx-dlss5.addon64"));
        let ini = "\u{feff}[RenoDX.DLSS5]\r\nNeuralUplift = 1\r\n[Other]\r\nNeuralUplift=0";
        let enabled = addon_enabled(ini).or(Some("off"));
        assert_eq!(held_for(None, enabled, addon).0, DLSS5_ADDON);
        assert_eq!(held_for(Some("0"), enabled, addon).0, 0);
        assert_eq!(addon_enabled("[RenoDX.DLSS5]\nNeuralUplift=0"), Some("0"));
        assert_eq!(addon_enabled("[RenoDX.DLSS5]\n[Other]\nNeuralUplift=1"), None);
        assert_eq!(addon_enabled("[RenoDX.DLSS5]\nNeuralUplift=bad"), None);
    }

    #[test]
    fn dlss5_off_holds_nothing_and_the_override_wins() {
        let addon = Some(Path::new("renodx-dlss5.addon64"));
        assert_eq!(held_for(None, None, addon).0, DLSS5_ADDON);
        assert_eq!(held_for(None, Some("on"), addon).0, DLSS5_ADDON);
        assert_eq!(held_for(None, Some("off"), addon).0, 0);
        assert_eq!(held_for(None, Some(" 0 "), addon).0, 0);
        assert_eq!(held_for(None, Some("off"), None).0, 0);
        assert_eq!(held_for(None, None, None).0, 0);
        assert_eq!(held_for(Some("512"), Some("off"), addon).0, 512 << 20);
        assert_eq!(held_for(Some("0"), Some("on"), addon).0, 0);
        assert_eq!(held_for(Some("x"), Some("on"), addon).0, DLSS5_ADDON);
    }
}

/// The launch names a budget of the card's memory (`larp run
/// --card-budget`), in bytes: it takes the place of the system's where it
/// is lower. Call before the title runs.
pub fn ask(budget: Option<u64>) {
    ASKED.store(budget.unwrap_or(0), Relaxed);
    if let Some(b) = budget {
        tracing::info!("card memory: budget {} MB (--card-budget); the lower of it and the system's holds", b >> 20);
    }
    let (held, why) = held_back();
    HELD_BACK.store(held, Relaxed);
    if held == 0
        && std::env::var_os("LARP_CARD_HOLD_MB").is_none()
        && std::env::current_exe().is_ok_and(|exe| exe.with_file_name("renodx-dlss5.addon64").is_file())
    {
        tracing::info!(
            "card memory: nothing held back for the DLSS 5 add-on beside the engine, as the launch has DLSS 5 off (LARP_DLSS5); turned on in its own panel now, it takes its memory from what the system pages out"
        );
    }
    if held > 0 {
        tracing::info!(
            "card memory: {} MB held back from the target for {why}, which takes its memory when it is turned on, so \
             the kept textures and the heaps leave it room (LARP_CARD_HOLD_MB=0 holds none)",
            held >> 20
        );
    }
}

/// The card's memory as the layer goes by it, in bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Figures {
    /// The budget: the system's, or the launch's where that is lower.
    pub(crate) budget: u64,
    /// The system's own budget.
    pub(crate) system: u64,
    /// The card's own memory in use, by the system's count.
    pub(crate) used: u64,
    shared_budget: u64,
    shared_used: u64,
    discrete: bool,
}

impl Figures {
    fn new([system, used, shared_budget, shared_used]: [u64; 4], asked: u64, discrete: bool) -> Self {
        let budget = if asked == 0 { system } else { system.min(asked) };
        Self { system, budget, used, shared_budget, shared_used, discrete }
    }

    pub(crate) fn spill_pressure(&self, used: u64) -> bool {
        self.discrete && self.budget != 0 && self.shared_budget != 0
            && self.shared_used >= self.shared_budget - self.shared_budget / 20
            && used >= self.budget - self.budget / 4
    }

    /// Only the cold texture cache responds to spill. Keep local headroom independent.
    pub(crate) fn trim_bytes(&self) -> u64 {
        let local = self.used.saturating_add(self.reserve()).saturating_sub(self.target());
        if self.spill_pressure(self.used) { local.max(self.reserve()) } else { local }
    }

    fn placement_cap(&self, used: u64) -> u64 {
        if self.spill_pressure(used) { self.budget - self.budget / 4 } else { self.budget / 10 * 8 }
    }

    /// What the layer aims to stay under: the budget less a sixteenth of
    /// it, at least [`MARGIN_LEAST`], and less what is held back
    /// ([`held_back`], at most a quarter of the budget).
    pub(crate) fn target(&self) -> u64 {
        self.budget.saturating_sub((self.budget / 16).max(MARGIN_LEAST)).saturating_sub(self.held())
    }

    /// What is held back from the target ([`held_back`]).
    pub(crate) fn held(&self) -> u64 {
        HELD_BACK.load(Relaxed).min(self.budget / 4)
    }

    /// The free space the streamed textures' heaps are held at while the
    /// use is near the target (`crate::mips` `Store::trim`): what the
    /// textures of the next frames take with no heap made. A sixteenth of
    /// the budget, between [`RESERVE_LEAST`] and [`RESERVE_MOST`].
    pub(crate) fn reserve(&self) -> u64 {
        (self.budget / 16).clamp(RESERVE_LEAST, RESERVE_MOST)
    }
}

/// The least margin between the budget and the target.
const MARGIN_LEAST: u64 = 256 << 20;
/// The bounds of [`Figures::reserve`].
const RESERVE_LEAST: u64 = 256 << 20;
const RESERVE_MOST: u64 = 1 << 30;

/// How long figures are held when no frame begins (a load).
const HELD: Duration = Duration::from_millis(50);

/// The last look at the system: the frame and the time of it, what it
/// gave, and the bytes of the streamed textures' heaps then.
struct Look {
    frame: u64,
    at: Option<Instant>,
    figures: Option<Figures>,
    heaps: u64,
    placed: u64,
}

static LOOK: Mutex<Look> = Mutex::new(Look { frame: 0, at: None, figures: None, heaps: 0, placed: 0 });

/// The figures of this frame and the streamed textures' heaps' bytes at the
/// look that gave them; the system is asked at the first call of a frame
/// (and after [`HELD`] where none begins). `None`: the system reports none.
fn look() -> std::sync::MutexGuard<'static, Look> {
    let frame = crate::frame::current();
    let mut l = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if l.at.is_some_and(|at| l.frame == frame && at.elapsed() < HELD) {
        return l;
    }
    let asked = ASKED.load(Relaxed);
    l.figures = crate::host::host().and_then(|host| {
        use windows::Win32::Graphics::Direct3D12::{D3D12_FEATURE_ARCHITECTURE, D3D12_FEATURE_DATA_ARCHITECTURE};
        static DISCRETE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let discrete = *DISCRETE.get_or_init(|| {
            let mut arch = D3D12_FEATURE_DATA_ARCHITECTURE::default();
            // SAFETY: node zero and an output buffer for the requested architecture query.
            let ok = unsafe {
                host.device.CheckFeatureSupport(D3D12_FEATURE_ARCHITECTURE, (&raw mut arch).cast(), size_of_val(&arch) as u32)
            };
            ok.is_ok() && !arch.UMA.as_bool()
        });
        Some(Figures::new(host.video_memory()?, asked, discrete))
    });
    l.heaps = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps);
    l.placed = 0;
    (l.frame, l.at) = (frame, Some(Instant::now()));
    add(LOOKS, 1);
    if l.figures.is_some_and(|f| f.used > f.target()) {
        add(LOOKS_OVER, 1);
    }
    l
}

/// The card's memory as the layer goes by it this frame; `None`: the
/// system reports no figures.
pub(crate) fn figures() -> Option<Figures> {
    look().figures
}

// Never block submission on a budget query just to extend a burst.
pub(crate) fn room_for_lists() -> bool {
    let Ok(l) = LOOK.try_lock() else { return false };
    l.at.is_some_and(|t| t.elapsed() < HELD) && l.figures.is_some_and(list_headroom)
}

fn list_headroom(f: Figures) -> bool {
    !f.spill_pressure(f.used) && f.target().saturating_sub(f.used) >= f.reserve()
}

/// The texture detail the player asked for (`larp_game` `settings.rs`
/// `Target::TextureDetail`): how many levels below the title's choice every
/// streamed texture is asked for, 0 to 2. The title's own band choice is
/// replaced whole by one that takes this many bands off its answer
/// (`apps/larp` `hooks.rs` `stream_band`); the title then drops the
/// levels through its own jobs and sets its own views. Textures loaded
/// whole with their resource have no bands and keep every level.
static TEXTURE_DROP: AtomicU64 = AtomicU64::new(0);

/// Whether the title's band choice is the layer's (`stream_band` placed).
static TEXTURE_DROP_PLACED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The player's texture detail: `levels` below the title's choice.
pub fn ask_texture_drop(levels: u32) {
    let levels = levels.min(MOST_TEXTURE_DROP);
    if TEXTURE_DROP.swap(u64::from(levels), Relaxed) != u64::from(levels) {
        tracing::info!("card memory: streamed textures {levels} levels below the title's choice");
    }
}

/// The most levels [`ask_texture_drop`] takes: the bands are four, and the
/// coarsest stays.
const MOST_TEXTURE_DROP: u32 = 2;

/// The levels below the title's choice; read at every band the title
/// chooses.
pub fn texture_drop() -> u32 {
    TEXTURE_DROP.load(Relaxed) as u32
}

/// The title's band choice is the layer's: [`ask_texture_drop`] reaches it.
pub fn texture_drop_placed() {
    TEXTURE_DROP_PLACED.store(true, Relaxed);
}

/// The texture detail's line for the menu: empty when it takes effect.
pub fn texture_drop_status() -> String {
    if TEXTURE_DROP_PLACED.load(Relaxed) {
        String::new()
    } else {
        "not in effect: the title's band choice is not the layer's on this build".to_owned()
    }
}

/// Whether the streamed textures' heaps may grow by `bytes`: the use, with
/// what those heaps grew by since the frame's look, stays at or under the
/// target. With no figures, they may.
pub(crate) fn may_grow(bytes: u64) -> bool {
    let (Some(f), at_look) = ({ let l = look(); (l.figures, l.heaps) }) else { return true };
    let grown = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps.saturating_sub(at_look));
    f.used.saturating_add(grown).saturating_add(bytes) <= f.target()
}

/// Whether a copy of title memory of `bytes` may be made in the card's
/// memory instead of the PC's (`crate::shadow`): with it the use stays
/// under four fifths of the budget. Copies are made as the world loads,
/// before its textures and targets are on the card: the fifth is theirs.
/// With no figures, it may. What was allowed since the frame's look is
/// counted with the use: a load makes many copies between two looks.
pub(crate) fn may_place(bytes: u64) -> bool {
    // Reserve under the same lock that advances the sample and resets its total.
    let mut l = look();
    let Some(f) = l.figures else { return true };
    reserve_placement(&mut l.placed, f, bytes)
}

fn reserve_placement(placed: &mut u64, f: Figures, bytes: u64) -> bool {
    let Some(used) = f.used.checked_add(*placed) else { return false };
    if used.checked_add(bytes).is_none_or(|sum| sum > f.placement_cap(used)) {
        return false;
    }
    *placed += bytes;
    true
}

// A decision lasts for the whole placement. Once sharing starts, later
// placements also share so a change in the DXGI budget cannot split a pool.
static SHARED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn share_pool() -> bool {
    SHARED.load(Relaxed)
}

/// Some(0) always shares, None uses separate allocations, otherwise
/// compare the measured size of the placement to the limit in bytes.
pub(crate) fn pool_limit() -> Option<u64> {
    static RULE: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    if share_pool() {
        return Some(0);
    }
    if let Some(rule) = RULE.get() {
        return *rule;
    }
    let rule = match std::env::var("LARP_ALIAS_SHARE").as_deref() {
        Ok("1" | "on" | "true" | "yes") => Some(0),
        Ok("0" | "off" | "false" | "no") => None,
        _ => {
            let f = figures()?;
            let nvidia = f.discrete && larp_shader::emit::host_nvidia() && !crate::host::on_wine();
            pool_limit_for(f.budget, nvidia)
        }
    };
    *RULE.get_or_init(|| rule)
}

fn pool_limit_for(budget: u64, nvidia: bool) -> Option<u64> {
    if budget < SHARE_UNDER {
        Some(0)
    } else if nvidia && budget < 16 << 30 {
        Some(budget / 5)
    } else {
        None
    }
}

pub(crate) fn pool_shared() {
    SHARED.store(true, Relaxed);
}

/// The budget under which the alias pool's host copies share memory
/// ([`share_pool`]): as a Series S, with a host copy each, the layer held
/// 9.4 to 9.7 GB on the card. (The system's budget is under the card's
/// size: a card of 10 GB has about 9.)
const SHARE_UNDER: u64 = 10 << 30;

// What was given up and what went past the target, since the last line.
const LOOKS: usize = 0;
const LOOKS_OVER: usize = 1;
/// Kept textures dropped for the target, and their bytes.
pub(crate) const KEPT_DROPPED: usize = 2;
pub(crate) const KEPT_DROPPED_BYTES: usize = 3;
/// Textures placed in a heap made past the target (no room in the heaps
/// there were), and textures larger than a heap, given one of their own.
pub(crate) const PAST_TARGET: usize = 4;
pub(crate) const OWN_HEAP: usize = 5;
/// Streamed textures placed; those of them placed on 4 KiB, and the bytes
/// that took less than the default alignment would have
/// (`crate::texheap`).
pub(crate) const PLACED: usize = 6;
pub(crate) const PLACED_SMALL: usize = 7;
pub(crate) const PLACED_SMALL_SAVED: usize = 8;
pub(crate) const KEPT_HIT: usize = 9;
pub(crate) const KEPT_MISS: usize = 10;
pub(crate) const KEPT_RECOVERED: usize = 11;
const COUNTS: usize = 12;

static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// Counts `n` of `what` (one of the constants above).
pub(crate) fn add(what: usize, n: u64) {
    COUNT[what].fetch_add(n, Relaxed);
}

/// The budget's part of the account's line (`crate::hostmem` `line`), with
/// `kept` bytes of kept textures and the account `a`; the counts are since
/// the last call.
pub(crate) fn line(a: &crate::hostmem::Account, kept: u64) -> String {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let mb = |b: u64| b >> 20;
    let Some(f) = figures() else {
        return "; the card's budget: the system reports no figures, so nothing is bounded".to_owned();
    };
    let mut by = [0u64; CLASSES.len()];
    for (pool, bytes) in a.largest(crate::hostmem::Place::Card) {
        by[class(pool) as usize] += bytes;
    }
    // The kept textures are the streamed pool's cache; the heaps' free
    // space is nobody's.
    let kept = kept.min(by[Class::TitleDemand as usize]);
    by[Class::TitleDemand as usize] -= kept;
    by[Class::Cache as usize] += kept + a.free[crate::hostmem::Place::Card as usize];
    let named: u64 = by.iter().sum();
    by[Class::Required as usize] += f.used.saturating_sub(named);
    let classes = CLASSES.iter().map(|&(class, name)| format!("{name} {}", mb(by[class as usize]))).collect::<Vec<_>>().join(", ");
    let heaps = crate::texheap::blocks().map_or(String::new(), |[blocks, pooled, all]| {
        format!(
            "; the streamed textures' heaps: {blocks} of {} MB, {} MB in heaps of one texture",
            mb(crate::texheap::BLOCK),
            mb(all.saturating_sub(pooled))
        )
    });
    format!(
        "; the card's budget: target {} of a budget of {}{}{}, the use {} it by {}; by class: {classes} (what no pool names \
         is with the required){heaps}; since the last line: {} of {} looks over the target, {} kept textures dropped for \
         it ({} MB), {} textures placed in a heap made past it, {} given a heap of their own; of {} streamed textures \
         placed {} on 4 KiB, {} MB less than at 64 KiB; shared memory {} of {} MB; mip cache {} idle hits ({} recovered after eviction), {} lookup misses",
        mb(f.target()),
        mb(f.budget),
        if f.budget < f.system { " (--card-budget)" } else { "" },
        if f.held() > 0 { format!(" ({} MB held back for a later user)", mb(f.held())) } else { String::new() },
        if f.used > f.target() { "over" } else { "under" },
        mb(f.used.abs_diff(f.target())),
        c[LOOKS_OVER],
        c[LOOKS],
        c[KEPT_DROPPED],
        mb(c[KEPT_DROPPED_BYTES]),
        c[PAST_TARGET],
        c[OWN_HEAP],
        c[PLACED],
        c[PLACED_SMALL],
        mb(c[PLACED_SMALL_SAVED]),
        mb(f.shared_used),
        mb(f.shared_budget),
        c[KEPT_HIT],
        c[KEPT_RECOVERED],
        c[KEPT_MISS],
    )
}

#[cfg(test)]
mod placement_budget_tests {
    use super::*;

    #[test]
    fn list_bursts_keep_the_texture_reserve_and_respect_shared_pressure() {
        let gib = 1u64 << 30;
        let f = Figures::new([16 * gib, 12 * gib, 8 * gib, gib], 0, true);
        assert!(list_headroom(f));
        assert!(!list_headroom(Figures { used: f.target() - f.reserve() + 1, ..f }));
        assert!(!list_headroom(Figures { shared_used: 8 * gib, ..f }));
        assert!(!list_headroom(Figures { budget: 0, ..f }));
    }

    #[test]
    fn shared_pressure_counts_prior_reservations_without_capping_local_headroom() {
        const MB: u64 = 1 << 20;
        let tight = Figures::new([12000 * MB, 5999 * MB, 1000 * MB, 950 * MB], 8000 * MB, true);
        let mut placed = 0;
        assert!(reserve_placement(&mut placed, tight, MB));
        assert!(!reserve_placement(&mut placed, tight, 1));
        assert_eq!(placed, MB);
        let at_limit = Figures { used: 6000 * MB, ..tight };
        assert!(at_limit.trim_bytes() > 0);
        assert_eq!(tight.trim_bytes(), 0);
        for calm in [
            Figures { shared_used: 949 * MB, ..at_limit },
            Figures { discrete: false, ..at_limit },
            Figures { shared_budget: 0, ..at_limit },
        ] {
            assert_eq!(calm.target(), tight.target());
            assert!(!calm.spill_pressure(calm.used));
            assert!(reserve_placement(&mut placed, calm, MB));
        }
        // A single request starting below 75% may cross that line, up to 80%.
        let mut placed = 0;
        assert!(reserve_placement(&mut placed, tight, 401 * MB));
        assert!(!reserve_placement(&mut placed, tight, 1));
    }

    #[test]
    fn nvidia_large_pool_threshold_is_one_fifth_below_sixteen_gib() {
        let budget = 11229 << 20;
        let limit = pool_limit_for(budget, true).unwrap();
        assert_eq!(limit, budget / 5);
        assert!(2774 << 20 > limit);
        assert!(1800 << 20 < limit);
        assert_eq!(pool_limit_for(budget, false), None);
        assert_eq!(pool_limit_for(16 << 30, true), None);
        assert_eq!(pool_limit_for(9 << 30, false), Some(0));
    }

    #[test]
    fn only_one_racing_request_can_take_the_last_bytes() {
        let placed = Mutex::new(0);
        let f = Figures::new([30, 16, 0, 0], 0, true);
        let barrier = std::sync::Barrier::new(8);
        let winners = std::thread::scope(|s| {
            let workers: Vec<_> = (0..8).map(|_| s.spawn(|| {
                barrier.wait();
                reserve_placement(&mut placed.lock().unwrap(), f, 8)
            })).collect();
            workers.into_iter().map(|w| usize::from(w.join().unwrap())).sum::<usize>()
        });
        assert_eq!(winners, 1);
        let mut placed = placed.into_inner().unwrap();
        assert_eq!(placed, 8);
        assert!(!reserve_placement(&mut placed, Figures { used: 25, ..f }, 0));
        assert!(!reserve_placement(&mut placed, f, u64::MAX));
        assert_eq!(placed, 8);
    }
}
