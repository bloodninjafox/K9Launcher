//! Host pipelines are made by workers, from the start on: every pipeline
//! the list of an earlier run names ([`listed`], `super::created`) and
//! every one the title creates is queued at once, and the title is kept at
//! its menu until the queue is empty ([`holding_input`]), with the count
//! across the top of the picture ([`progress`]). Translating a shader and
//! the host driver's compile take from milliseconds to seconds each, and
//! the title draws with any of its 84,000 pipelines with no word before:
//! made at the first draw, each held the title's thread for its making
//! (one run: 1,050 first uses in 19 minutes of driving, 809 made by
//! title threads).
//!
//! A draw or dispatch whose pipeline is still not made (a first run has no
//! list, and the title creates its second batch 23 s before its world)
//! asks for it ahead of the queue and waits ([`ready`]).
//!
//! A graphics pipeline made before any draw asked for it is released as
//! soon as it is made ([`Pending::make`]): what its making leaves is its
//! cached blob on disk (`super::blobs`), compiled if the host had none or
//! refused the one it had, and the first draw with it makes it again from
//! that blob, in milliseconds, on the thread that asks ([`claim`]). Kept
//! alive, each of the 95,000 held its own cache of the driver's code and
//! its SPIR-V in the host's memory for the whole run (11.7 GB resident in
//! one run, the size of the blobs on disk), for the few thousand a
//! session draws with.
//!
//! A compute pipeline is kept from its making on, as the title holds its
//! own: it creates each of its few thousand before its world. They are the
//! slowest to make again from a blob, a thread that dispatches with one not
//! made makes it itself, and a dispatch dropped meanwhile loses what later
//! passes and frames read ([`Pending::lasting`]).

use std::collections::{HashMap, HashSet, VecDeque};

/// Whether a listed base needs priority warming for an observed quad-mask draw.
/// Only a graphics pipeline whose own key a previous draw masked.
fn warm_quad_variant(has_graphics: bool, key: &str, used: &HashSet<String>) -> bool {
    has_graphics && used.contains(key)
}
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Arc<GraphicsState>>,
    queue_state: AtomicU8,
    // Most listed graphics pipelines only need a disk blob until first draw.
    made: OnceLock<Option<Box<HostPipeline>>>,
    /// What identifies it across runs (shader containers and state).
    key: String,
    /// The frame a draw or dispatch first asked for it in ([`first_ask`]).
    asked: AtomicU64,
    /// It was made with nothing asking for it and released
    /// ([`Pending::make`]): the title's creation of it queues it no more
    /// ([`queue`]), the first draw or dispatch with it does.
    warmed: AtomicBool,
    /// A mandatory draw already exhausted the extended wait for this PSO.
    timed_out: AtomicBool,
    /// Draws and dispatches dropped while it was being made: how many, the
    /// first and the last frame ([`note_dropped`]).
    #[cfg(feature = "diagnostics")]
    dropped: Mutex<Option<(u64, u64, u64)>>,
    /// The quad mask variant of this one's pipeline ([`Pending::quad_of`]),
    /// made with its graphics state.
    base: Option<Arc<Pending>>,
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Arc<GraphicsState>>) -> Pending {
        let key = key_of(shaders.iter().map(|s| (s.stage, s.hash.as_str())), graphics.as_deref());
        Pending {
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            made: OnceLock::new(),
            key,
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            timed_out: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            base: None,
        }
    }

    /// What the quad mask variant of `base`'s host pipeline is made from
    /// (`super::quad_pipeline`): the same shaders and graphics state, and a key
    /// of its own.
    pub(crate) fn quad_of(base: &Arc<Pending>) -> Pending {
        Pending {
            shaders: base.shaders.clone(),
            graphics: None,
            queue_state: AtomicU8::new(NOT_QUEUED),
            made: OnceLock::new(),
            key: quad_key(&base.key),
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            timed_out: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            base: Some(base.clone()),
        }
    }

    /// What identifies it across runs ([`key_of`]).
    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    /// Makes the host pipeline, and keeps it if it is a compute pipeline,
    /// if a draw has asked for it or if it cannot be made (which is kept
    /// as the answer); a graphics pipeline nothing has asked for is
    /// released, its blob on disk, and stands as not queued again. That
    /// choice is made under the queue's lock, where a first ask queues it
    /// ([`start`]): an ask before the choice is seen by it, and one after
    /// finds the pipeline not queued.
    fn make(&self) {
        if self.made.get().is_some() {
            return;
        }
        let host = || match &self.base {
            None => HostPipeline::new(&self.shaders, self.graphics.as_deref(), false),
            Some(base) => {
                let made = HostPipeline::new(&self.shaders, base.graphics.as_deref(), true);
                if let Some(p) = &made {
                    tracing::debug!(shaders = ?self.shaders, pixel_stage_added = p.quad_stage, "quad mask variant: made");
                    #[cfg(feature = "diagnostics")]
                    crate::draw::quad_variant_made(p.quad_stage);
                }
                made
            }
        };
        // A graphics pipeline nothing has asked for is made only for its
        // blob (released below), so not at all when its blob is there
        // already (`super::blobs::unless_on_disk`): at a start after the
        // first, the listed ones were all read and created from their blobs
        // and released again, 102,687 in 43 to 47 s of the menu's hold
        // (two runs: 17 GB of blobs read). A draw asking for it
        // since makes it now; one asking later finds it released.
        let warming = !self.computes() && self.asked.load(Ordering::Relaxed) == u64::MAX;
        let timed = (!warming && self.graphics.is_some() && self.base.is_none() && !setting_up())
            .then(Instant::now);
        let (mut made, passed) = super::blobs::unless_on_disk(warming, host);
        if passed {
            let released = {
                let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                let asked = self.asked.load(Ordering::Relaxed) != u64::MAX;
                if !asked {
                    self.warmed.store(true, Ordering::Relaxed);
                    self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
                }
                !asked
            };
            if released {
                let (lock, done) = &DONE;
                let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
                done.notify_all();
                return;
            }
            made = host();
        }
        let creation = timed.map(|t| t.elapsed());
        let compute = made.is_some() && self.computes();
        let keep = made.is_none() || compute || {
            let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            let asked = self.asked.load(Ordering::Relaxed) != u64::MAX;
            if !asked {
                self.warmed.store(true, Ordering::Relaxed);
                self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
            }
            asked
        };
        if keep {
            if !compute && made.is_some() {
                for shader in &self.shaders {
                    shader.requested.store(true, Ordering::Relaxed);
                }
            }
            let kept = if compute { &KEPT_COMPUTE } else { &KEPT_FOR_DRAWS };
            kept.fetch_add(u64::from(made.is_some()), Ordering::Relaxed);
            let _ = self.made.set(made.map(Box::new));
        } else {
            RELEASED.fetch_add(1, Ordering::Relaxed);
            drop(made);
        }
        {
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            done.notify_all();
        }
        // A prefetch can occupy a driver worker for seconds without a draw waiting on it.
        // Rank it for the next launch only after publishing the PSO and waking waiters.
        if let Some(cost) = creation
            && cost >= Duration::from_millis(30)
            && self.made.get().is_some_and(Option::is_some)
        {
            super::blobs::note_setup(self.key(), cost);
            tracing::debug!(key = %self.key(), us = cost.as_micros() as u64, "slow gameplay pipeline creation");
        }
        #[cfg(feature = "diagnostics")]
        if let Some((count, first, last)) = self.dropped.lock().unwrap_or_else(|e| e.into_inner()).take() {
            tracing::debug!(
                count,
                first,
                last,
                shaders = %self.named(),
                "pipeline: made after draws or dispatches with it were dropped while it was being made"
            );
        }
    }

    /// Whether it is a compute pipeline.
    fn computes(&self) -> bool {
        matches!(self.shaders.as_slice(), [only] if only.stage == "compute")
    }

    /// Whether what a draw or dispatch with it would have written can be
    /// lost for good when it is dropped ([`wait_lasting`]): a dispatch's
    /// results are read by later passes and frames, and the title's
    /// decoration bake draws its characters' skin once, while it loads.
    fn lasting(&self) -> bool {
        self.computes()
            || self.shaders.iter().any(|s| crate::draw::BAKE_PIXEL_SHADERS.contains(&s.hash.as_str()))
    }

    /// Its shaders with the title's names for them, from their containers
    /// (diagnostics).
    #[cfg(feature = "diagnostics")]
    fn named(&self) -> String {
        let named: Vec<String> = self
            .shaders
            .iter()
            .map(|s| format!("{} {} {}", s.stage, s.hash, entry_name(&s.container).unwrap_or("?")))
            .collect();
        named.join(", ")
    }
}

/// What identifies a title pipeline across runs: its shaders, by stage and
/// container hash, and all its graphics state holds.
pub(crate) fn key_of<'a>(shaders: impl Iterator<Item = (&'a str, &'a str)>, graphics: Option<&GraphicsState>) -> String {
    let mut key = blake3::Hasher::new();
    for (stage, hash) in shaders {
        key.update(stage.as_bytes());
        key.update(hash.as_bytes());
    }
    key.update(graphics.map(|g| g.describe()).unwrap_or_default().as_bytes());
    key.finalize().to_hex()[..32].to_owned()
}

/// The title's name of a shader (`PS_<name>_<hash>_Wrapped`), as its
/// container holds it (diagnostics).
#[cfg(feature = "diagnostics")]
fn entry_name(container: &[u8]) -> Option<&str> {
    const END: &[u8] = b"_Wrapped";
    let end = container.windows(END.len()).position(|w| w == END)? + END.len();
    let start = container[..end]
        .iter()
        .rposition(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
        .map_or(0, |i| i + 1);
    std::str::from_utf8(&container[start..end]).ok()
}

/// A draw or dispatch with `p` was dropped while it was being made
/// (diagnostics): its first such drop is said at once, with the shaders'
/// names; how many there were, and in which frames, when it is made. (The
/// frame lines' counts of drops by reason cover one second in five.)
#[cfg(feature = "diagnostics")]
pub(crate) fn note_dropped(p: &Pending) {
    let frame = crate::frame::current();
    let mut dropped = p.dropped.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((count, _, last)) = dropped.as_mut() {
        *count += 1;
        *last = frame;
        return;
    }
    *dropped = Some((1, frame, frame));
    drop(dropped);
    tracing::debug!(
        frame,
        lasting = p.lasting(),
        shaders = %p.named(),
        "pipeline: a draw or dispatch dropped while it is being made (the first with this pipeline)"
    );
}

/// Why a pipeline has no host pipeline (diagnostics): its shaders that do
/// not translate, else "refused" or "being made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

/// Graphics pipelines kept for the draws that asked for them, compute
/// pipelines (all kept), and the graphics pipelines released as soon as
/// made because nothing had asked ([`Pending::make`]).
static KEPT_FOR_DRAWS: AtomicU64 = AtomicU64::new(0);
static KEPT_COMPUTE: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Waiting allowed per title frame, over all threads.
const WAIT_BUDGET: Duration = Duration::from_millis(500);

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>, indirect: bool) -> Option<&HostPipeline> {
    let frame = crate::frame::current();
    if p.asked.load(Ordering::Relaxed) == u64::MAX
        && p.asked.compare_exchange(u64::MAX, frame, Ordering::Relaxed, Ordering::Relaxed).is_ok()
        && let Some(base) = &p.base
    {
        // The next start makes the variant with its pipeline ([`listed`]).
        super::created::note_quad(&base.key);
    }
    if p.made.get().is_none() {
        start(p, REQUESTED);
        if waits_for_all() && setting_up() {
            // The menu, and the first few seconds of the world: once-work
            // (hair, the sky caches) is issued there and not again.
            wait_for(p, frame);
        } else if waits_for_all() {
            // A quad variant can draw with its base. A missing base would
            // discard the command, including every mesh in an indirect batch.
            let lasting = p.lasting();
            if p.timed_out.load(Ordering::Relaxed) {
                // Repeated waits cannot accelerate a driver call already in flight.
                wait_in_budget(p, frame, RETRY_WAIT);
            } else if waits_in_play(p.base.is_some(), lasting) {
                let began = Instant::now();
                late_play_wait(p, frame);
                if p.graphics.is_some() && p.base.is_none() {
                    // A slow cache hit can spend the time needed by the next
                    // draw. Keep those pipelines as well as the actual misses.
                    let missed = p.made.get().is_none();
                    let waited = began.elapsed();
                    if missed || waited >= Duration::from_millis(1) {
                        super::blobs::note_late(p.key(), missed, waited);
                    }
                    if p.made.get().is_none() && p.warmed.load(Ordering::Relaxed) {
                        let began = Instant::now();
                        let limit = if indirect { CACHED_INDIRECT_WAIT } else { CACHED_DRAW_WAIT };
                        wait_in_budget(p, frame, limit);
                        if p.made.get().is_some_and(Option::is_some) {
                            tracing::info!(target: "larp_gpu::performance", frame, indirect, key = %p.key(),
                                us = began.elapsed().as_micros() as u64, "cached graphics pipeline ready in reserve");
                        }
                    }
                }
                if p.base.is_none() && p.made.get().is_none() {
                    bump(p);
                    wait_in_budget(p, frame, recovery_limit(lasting));
                    if !lasting && p.made.get().is_none() {
                        p.timed_out.store(true, Ordering::Relaxed);
                    }
                    tracing::info!(target: "larp_gpu::performance", frame, indirect, key = %p.key(),
                        us = began.elapsed().as_micros() as u64, ready = p.made.get().is_some_and(Option::is_some),
                        "required pipeline recovery");
                }
            }
        } else {
            wait(p, frame);
            if p.made.get().is_none() && p.lasting() && p.asked.load(Ordering::Relaxed) == frame {
                wait_lasting(p, frame);
            }
        }
    }
    p.made.get()?.as_deref()
}

/// Whether a pipeline met while playing waits in the frame's shared
/// [`PLAY_WAIT`]. A quad mask variant (`quad`) does not, unless what it draws
/// can be lost for good (`lasting`): until the worker makes it, its draw runs
/// with its base pipeline, already made, drawn whole (`quad_pipeline` in
/// `crate::draw`). Waiting for it spent the frame's budget, up to 16 ms of the
/// frame, on a pipeline no draw needed, and left nothing for the pipelines met
/// after it that have no fallback.
fn waits_in_play(quad: bool, lasting: bool) -> bool {
    !quad || lasting
}

/// Protect one-time draws until the world has rendered continuously this long.
const SETUP_FOR: Duration = Duration::from_secs(8);

/// How long one frame waits, in all, for pipelines met after the world is up.
/// Each pipeline used to wait this on its own. A burst then held the picture
/// for this many times over: about 1.5 s and 2.5 s between presents, while
/// the frame's own prepare stayed a few milliseconds.
const PLAY_WAIT: Duration = Duration::from_millis(16);
// Direct draws can use half of the shared reserve for a cache hit in
// progress. Keep the last 4 ms for an indirect command's entire mesh batch.
const CACHED_DRAW_WAIT: Duration = Duration::from_millis(20);
const CACHED_INDIRECT_WAIT: Duration = Duration::from_millis(24);
const RETRY_WAIT: Duration = Duration::from_millis(1);

// Ordinary geometry is submitted again. Compute and one-shot bakes can
// affect every later frame, so they keep the longer recovery window.
fn recovery_limit(lasting: bool) -> Duration {
    if lasting { WAIT_BUDGET } else { Duration::from_millis(50) }
}

/// Charge overlapping recording threads once for the time spent waiting.
struct PlayBudget {
    frame: u64,
    spent: Duration,
    since: Option<Instant>,
    waiting: usize,
}

impl PlayBudget {
    const fn new() -> Self {
        Self { frame: 0, spent: Duration::ZERO, since: None, waiting: 0 }
    }

    fn take(&mut self, frame: u64, now: Instant, limit: Duration) -> Duration {
        if frame < self.frame {
            return Duration::ZERO;
        }
        if frame != self.frame {
            *self = Self { frame, ..Self::new() };
        }
        let active = self.since.map_or(Duration::ZERO, |start| now.saturating_duration_since(start));
        let left = limit.saturating_sub(self.spent + active);
        if !left.is_zero() {
            self.since.get_or_insert(now);
            self.waiting += 1;
        }
        left
    }

    fn finish(&mut self, frame: u64, now: Instant) {
        if self.frame != frame {
            return;
        }
        self.waiting -= 1;
        if self.waiting == 0 && let Some(start) = self.since.take() {
            self.spent += now.saturating_duration_since(start);
        }
    }
}

static PLAY_SPENT: Mutex<PlayBudget> = Mutex::new(PlayBudget::new());

static PLAYING: AtomicBool = AtomicBool::new(false);

// A slow preview lasted through the timer with only 144 rendered frames.
// Require the equivalent of the setup interval at the 30 FPS target as well.
// Once gameplay starts, menus must never re-enable blocking compilation.
fn settled(since: &mut Option<(Instant, u64)>, world: bool, now: Instant, frame: u64) -> bool {
    if !world {
        *since = None;
        return false;
    }
    let (start, first) = *since.get_or_insert((now, frame));
    now.saturating_duration_since(start) >= SETUP_FOR && frame.saturating_sub(first) >= SETUP_FOR.as_secs() * 30
}

pub(crate) fn presented(frame: u64, world: bool) {
    static SINCE: Mutex<Option<(Instant, u64)>> = Mutex::new(None);
    if !PLAYING.load(Ordering::Relaxed)
        && settled(&mut SINCE.lock().unwrap_or_else(|e| e.into_inner()), world, Instant::now(), frame)
    {
        PLAYING.store(true, Ordering::Relaxed);
        crate::frame::mark_world_start(frame);
        super::blobs::flush_graphics();
        tracing::info!(target: "larp_gpu::performance", frame, "world rendering settled, gameplay pipeline budget active");
    }
}

pub(crate) fn setting_up() -> bool {
    holding_input() || !PLAYING.load(Ordering::Relaxed)
}

fn wait_in_budget(p: &Pending, frame: u64, limit: Duration) {
    let (started, left) = {
        let mut budget = PLAY_SPENT.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        (now, budget.take(frame, now, limit))
    };
    if !left.is_zero() {
        until_made(p, left.saturating_sub(started.elapsed()));
        PLAY_SPENT.lock().unwrap_or_else(|e| e.into_inner()).finish(frame, Instant::now());
    }
}

/// Waits for a pipeline met while playing, inside the frame's shared budget.
fn late_play_wait(p: &Arc<Pending>, frame: u64) {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(
            ms = PLAY_WAIT.as_millis() as u64,
            cached_draw_ms = CACHED_DRAW_WAIT.as_millis() as u64,
            cached_indirect_ms = CACHED_INDIRECT_WAIT.as_millis() as u64,
            graphics_limit_ms = recovery_limit(false).as_millis() as u64,
            retry_ms = RETRY_WAIT.as_millis() as u64,
            "pipelines: shared gameplay wait limits"
        );
    });
    wait_in_budget(p, frame, PLAY_WAIT);
    // A bake still unmade is left to the worker. Finishing it here compiles
    // on this thread for as long as the driver takes (the driving gaps).
    if finishes_a_late_bake()
        && p.made.get().is_none()
        && p.lasting()
        && !p.computes()
        && p.asked.load(Ordering::Relaxed) == frame
    {
        wait_lasting(p, frame);
    }
}

/// Whether a bake met while playing is compiled on the recording thread.
/// The once-only hair, sky, and light caches are held by
/// [`setting_up`], not by this.
fn finishes_a_late_bake() -> bool {
    false
}

/// Whether a draw or dispatch whose pipeline is being made waits for it,
/// however long that takes: nothing is dropped for a pipeline that is
/// being made. On where the title's watchdog can be fed
/// ([`feed_watchdog_at`]: this build of the title); otherwise the frame's
/// budget ([`wait`]) and the waits past it ([`wait_lasting`]).
///
/// Two cold runs dropped the first frames of work the title
/// sets up once and then carries from frame to frame (hair strands, the
/// sky's and the lights' caches), and stayed wrong minutes after every
/// pipeline was made (hair broken, the scene darker); a warm run,
/// same build, dropped almost nothing and was right. A warm run's late
/// pipeline is rare (18 first drops in all of it) and costs one load or
/// compile (a tenth of a second mostly; graphics ones are made on the
/// waiting thread), so it is waited for too.
fn waits_for_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = HEARTBEAT.load(Ordering::Relaxed) != 0;
        tracing::info!(
            on,
            "pipelines: draws and dispatches wait for every pipeline being made, however long (where the title's \
             watchdog is fed)"
        );
        on
    })
}

/// The title's watchdog heartbeat (0: not known for this build).
static HEARTBEAT: AtomicUsize = AtomicUsize::new(0);

/// The title's watchdog heartbeat is at `at` (`larp_loader::watchdog_heartbeat`).
pub(crate) fn feed_watchdog_at(at: usize) {
    HEARTBEAT.store(at, Ordering::Relaxed);
    feeder();
}

/// Whether the watchdog is fed for the whole run and not only while a title
/// thread waits for a pipeline: with GPU-based validation on
/// (`LARP_D3D12_GBV` with the debug layer; `crate::host`). Validation
/// patches every shader, a pipeline's first use then takes a third of a
/// second to a second with no title thread in [`wait_for`], and the
/// world's first frame outlasts the watchdog's 30 seconds (one run
/// was ended by the watchdog). A frame's time under validation
/// says nothing the watchdog should judge.
fn feeds_always() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("LARP_D3D12_DEBUG").is_some()
            && std::env::var_os("LARP_D3D12_GBV").is_some()
    })
}

/// Title threads waiting in [`wait_for`] now.
static IN_WAIT: AtomicU64 = AtomicU64::new(0);

/// A stretch of time in which title threads waited for pipelines
/// ([`wait_for`]), from the first wait to the last one's end with less
/// than a second between waits.
struct Episode {
    began: Instant,
    frame: u64,
    /// Library loads and compiles so far when it began, and those made by
    /// title threads ([`MADE_HERE`]).
    made: u64,
    here: u64,
    waits: u64,
    longest: Duration,
    /// When the last wait ended (`None` while one is under way).
    ended: Option<Instant>,
    /// When it was last said while under way ([`tell_episode`]).
    told: Option<Instant>,
}

static EPISODE: Mutex<Option<Episode>> = Mutex::new(None);

/// Library loads and compiles so far.
fn made_so_far() -> u64 {
    super::blobs::MADE.load(Ordering::Relaxed) + super::blobs::LOADED.load(Ordering::Relaxed)
}

/// Episodes under a second, and their milliseconds (said in the
/// "host pipelines: all made" line).
static SHORT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Waits for `p` until it is made: on this thread if no worker has taken
/// it, else until the worker is done. The watchdog is fed meanwhile
/// ([`feeder`]).
///
/// A compute pipeline is made here too, not put at the front of the queue
/// for a worker: in one cold run a thread that waited hid the title's next
/// dispatch, so one pipeline was made at a time (240 compute
/// pipelines, one or two in flight, 7 of the 8 workers idle). With every
/// pipeline queued at creation ([`created`]) the workers are all busy, and
/// a pipeline put at the front waited for one of them to come free; made
/// here, the title's next need is a compiler of its own beside the
/// workers. (The budgeted waits leave compute to the workers: a compile
/// can take many seconds, and those waits can end.)
fn wait_for(p: &Arc<Pending>, frame: u64) {
    let _zone = larp_tracy::zone!("pipeline: wait until made");
    feeder();
    if IN_WAIT.fetch_add(1, Ordering::Relaxed) == 0 {
        let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
        match episode.as_mut() {
            Some(e) => e.ended = None,
            None => {
                *episode = Some(Episode {
                    began: Instant::now(),
                    frame,
                    made: made_so_far(),
                    here: MADE_HERE.load(Ordering::Relaxed),
                    waits: 0,
                    longest: Duration::ZERO,
                    ended: None,
                    told: None,
                })
            }
        }
    }
    let started = Instant::now();
    if claim(p) {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineMake, frame);
        make_here(p);
    } else {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineWait, frame);
        let (lock, done) = &DONE;
        let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut said = Duration::from_secs(60);
        while p.made.get().is_none() {
            held = done.wait_timeout(held, Duration::from_secs(1)).unwrap_or_else(|e| e.into_inner()).0;
            if started.elapsed() >= said {
                said *= 2;
                tracing::warn!(
                    s = started.elapsed().as_secs(),
                    being_made = waiting(),
                    shaders = ?p.shaders,
                    "pipeline: a draw or dispatch is still waiting for it"
                );
            }
        }
    }
    let waited = started.elapsed();
    if waited >= Duration::from_millis(1) && !holding_input() && !p.computes()
        && p.made.get().is_some_and(Option::is_some)
    {
        super::blobs::note_setup(p.key(), waited);
    }
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(e) = episode.as_mut() {
        e.waits += 1;
        e.longest = e.longest.max(waited);
        if IN_WAIT.fetch_sub(1, Ordering::Relaxed) == 1 {
            e.ended = Some(Instant::now());
        }
    } else {
        IN_WAIT.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Ends the episode if no wait is under way and the last ended a second
/// ago or more: said in a line if it took a second or more.
fn end_episode() {
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_ref() else { return };
    let Some(ended) = e.ended else { return };
    if IN_WAIT.load(Ordering::Relaxed) != 0 || ended.elapsed() < Duration::from_secs(1) {
        return;
    }
    let took = ended.duration_since(e.began);
    if took >= Duration::from_secs(1) {
        tracing::debug!(
            frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
            first_frame = e.frame,
            s = format_args!("{:.1}", took.as_secs_f64()),
            pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
            waits = e.waits,
            longest_s = format_args!("{:.1}", e.longest.as_secs_f64()),
            still_being_made = waiting(),
            "pipelines: title threads waited for pipelines being made"
        );
    } else {
        SHORT[0].fetch_add(1, Ordering::Relaxed);
        SHORT[1].fetch_add(took.as_millis() as u64, Ordering::Relaxed);
    }
    *episode = None;
}

/// Says an episode under way every 30 s (its end is said by
/// [`end_episode`]; in one run it never ended, and no single wait reached
/// the minute that [`wait_for`] warns at): how long so far, the pipelines
/// made meanwhile (by anyone: loaded or compiled), and who is making what.
fn tell_episode() {
    const EVERY: Duration = Duration::from_secs(30);
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_mut() else { return };
    if e.told.unwrap_or(e.began).elapsed() < EVERY {
        return;
    }
    e.told = Some(Instant::now());
    let workers = WORKERS.load(Ordering::Relaxed);
    let busy = BUSY.load(Ordering::Relaxed);
    tracing::debug!(
        s = e.began.elapsed().as_secs(),
        first_frame = e.frame,
        frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
        pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
        made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
        waits_ended = e.waits,
        title_threads_waiting = IN_WAIT.load(Ordering::Relaxed),
        title_threads_making = HERE_NOW.load(Ordering::Relaxed),
        workers_making = busy,
        workers_idle = workers.saturating_sub(busy),
        being_made = waiting(),
        "pipelines: title threads are waiting for pipelines being made (every 30 s while it lasts)"
    );
}

/// Starts, once, the thread that feeds the title's watchdog twice a second
/// while pipelines are queued or being made ([`WAITING`]) or a title thread
/// waits for one, or all the time ([`feeds_always`]), or while no new frame
/// has started for a few seconds (its heartbeat changes, as when the title
/// advances: the watchdog ends the title after 30 seconds without a change),
/// and ends the wait episodes ([`end_episode`]).
///
/// While the queue is not empty, and not only while a title thread waits
/// in here: at its start the title maps its memory pool for some hundred
/// frames' worth of time without ending a frame, in no call of ours, and
/// that stretch grows with what the workers compile beside it (2.3 s with
/// every pipeline loaded from its blob in one run; with the blobs refused
/// and compiled anew, 88 s in another, and three more were ended by
/// the watchdog 30 s into it with no wait of ours under way).
///
/// A later hitch does the same once every pipeline is already made. One
/// scene entry sat with no new frame for about 30 s and the watchdog
/// thread wrote to address 0 (title+0x2215c35). Feeding while the frame
/// clock is quiet keeps that from ending the run; a true hang still shows
/// up in the stall line.
fn feeder() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("larp-watchdog-feed".into()).spawn(|| {
            let mut fed = false;
            let mut said_quiet = false;
            let mut frame = crate::frame::current();
            let mut quiet_since = std::time::Instant::now();
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let now_frame = crate::frame::current();
                if now_frame != frame {
                    frame = now_frame;
                    quiet_since = std::time::Instant::now();
                    said_quiet = false;
                }
                let at = HEARTBEAT.load(Ordering::Relaxed);
                let making = WAITING.load(Ordering::Relaxed) != 0
                    || IN_WAIT.load(Ordering::Relaxed) != 0
                    || AT_PHASES.load(Ordering::Relaxed);
                // Under the watchdog's 30 one-second looks, with room for
                // the stall line (20 s) to be said first.
                let quiet = quiet_since.elapsed() >= Duration::from_secs(5);
                if at != 0 && (making || feeds_always() || quiet) {
                    // SAFETY: the heartbeat of this build of the title
                    // (`larp_loader::watchdog_heartbeat`), an aligned
                    // 8-byte value in its mapped data; the title only
                    // stores times there and compares them.
                    unsafe { (*(at as *const AtomicU64)).fetch_add(1, Ordering::Relaxed) };
                    FEEDS.fetch_add(1, Ordering::Relaxed);
                    if !fed {
                        fed = true;
                        if feeds_always() {
                            tracing::info!("title's watchdog: fed for the whole run (GPU-based validation is on)");
                        } else if making {
                            tracing::info!("title's watchdog: fed while pipelines are being made");
                        }
                    }
                    if quiet && !making && !feeds_always() && !said_quiet {
                        said_quiet = true;
                        tracing::info!("title's watchdog: fed while no frame is starting");
                    }
                }
                end_episode();
                tell_episode();
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "title's watchdog: no thread to feed it");
        }
    });
}

/// Times the watchdog was fed ([`feeder`]).
static FEEDS: AtomicU64 = AtomicU64::new(0);

/// The waits past the frame's budget ([`wait_lasting`]) go only to work
/// the title asks for once (as first made they did not):
///
/// - Only in the frame a pipeline is first asked for. A program the title
///   runs every frame asks again in the next one and loses one frame's
///   output; one it runs once has no next frame. At world entry in one cold run
///   753 pipelines' lasting work and 562 others
///   were dropped in one frame; "made after drops" showed most of them
///   running every frame (CS_ComputeImposterTransform: 16,294 dispatches
///   dropped over 54 frames), and 15 of the 17 waits were lost, at
///   4 s a frame, until the 60 s the run had were gone.
/// - The pipeline waited for goes to the front of the queue: it waited
///   behind the 1,145 asked for before it, which a 4 s wait cannot outlast.
/// - In place of 60 s per run: waits bank a quarter of the time that
///   passes, up to this, so later once-work (a character baked as it
///   streams in) still finds some, and frames are held for no more than a
///   quarter of any long stretch.
const LASTING_BANK: Duration = Duration::from_secs(8);

/// Puts `p`, asked for and not taken by a worker yet, at the front of the queue.
fn bump(p: &Arc<Pending>) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if p.queue_state.load(Ordering::Relaxed) == REQUESTED {
        // The entry further back is passed over once a worker has taken it.
        queue.requested.push_front(p.clone());
    }
}

/// A draw or dispatch keeps what it would write when its pipeline is still
/// being made:
///
/// - A graphics pipeline no worker has taken yet is made by the title's
///   thread that waits for it, within the frame's wait ([`wait`]), not
///   behind the queued ones. In one run the workers were
///   at the compute programs a change had made new (1,757 queued), and the
///   decoration bake's first draw (`PS_BakeDecorations`) waited
///   its 500 ms for one of them to come free and was dropped: its pipeline
///   was made 0.8 s after its first bind, the driver's part in 11 ms.
///   Graphics pipelines took a driver at most 2.1 s in those runs
///   (90% under 0.45 s); compute pipelines up to 14 s (90% under 2.6 s),
///   and are left to the workers.
/// - A draw or dispatch whose loss lasts ([`Pending::lasting`]) waits on
///   past the frame's wait ([`wait_lasting`]).
///
/// Takes `p` from the queue for the calling thread to make, if it is queued
/// and no worker has taken it ([`Queue::pop`] passes it over then); whether
/// it did.
fn claim(p: &Pending) -> bool {
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let state = p.queue_state.load(Ordering::Relaxed);
    if state != QUEUED && state != REQUESTED {
        return false;
    }
    p.queue_state.store(MAKING, Ordering::Relaxed);
    true
}

/// Makes `p` on this thread ([`claim`]ed): counted as a worker counts it,
/// and the last one made says the queue ran out as a worker would (in one run
/// title threads made the last ones of world entry, and the "all
/// made" line after it never came).
fn make_here(p: &Pending) {
    HERE_NOW.fetch_add(1, Ordering::Relaxed);
    p.make();
    HERE_NOW.fetch_sub(1, Ordering::Relaxed);
    MADE_HERE.fetch_add(1, Ordering::Relaxed);
    finished();
}

/// Pipelines made by the title's threads that waited for them ([`claim`]).
static MADE_HERE: AtomicU64 = AtomicU64::new(0);
/// Title threads making a pipeline now ([`make_here`]), workers making one
/// now, and workers started ([`workers`]).
static HERE_NOW: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicU64 = AtomicU64::new(0);
static WORKERS: AtomicU64 = AtomicU64::new(0);

/// Pipelines being made now, by workers and by title threads.
pub(crate) fn making_now() -> u64 {
    BUSY.load(Ordering::Relaxed) + HERE_NOW.load(Ordering::Relaxed)
}

/// What all of a frame's waits past its budget may take ([`wait_lasting`]).
const LASTING_FRAME: Duration = Duration::from_secs(4);

/// Waits on for `p` after the frame's budget ([`wait`]) when what its draw
/// or dispatch writes would be lost for good: up to [`LASTING_FRAME`] for
/// all of a frame's such waits together, and what is banked
/// ([`LASTING_BANK`]), so no frame is held anywhere near the title's watchdog (about 30 s
/// without its main thread advancing, `larp-loader` `hooks`). A compute
/// pipeline is waited for, not made here: one can take a driver many
/// seconds, and a wait can end.
fn wait_lasting(p: &Arc<Pending>, frame: u64) {
    let _zone = larp_tracy::zone!("pipeline: wait past the frame's budget");
    /// The frame `frame_spent` is of; what was taken of it; what is
    /// banked ([`LASTING_BANK`]) and when that was last counted.
    struct Spent {
        frame: u64,
        frame_spent: Duration,
        bank: Option<(Duration, Instant)>,
    }
    static SPENT: Mutex<Spent> = Mutex::new(Spent {
        frame: u64::MAX,
        frame_spent: Duration::ZERO,
        bank: None,
    });
    let left = {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame != frame {
            (spent.frame, spent.frame_spent) = (frame, Duration::ZERO);
        }
        let now = Instant::now();
        let (banked, at) = spent.bank.unwrap_or((LASTING_BANK, now));
        let room = (banked + now.duration_since(at) / 4).min(LASTING_BANK);
        spent.bank = Some((room, now));
        let left = LASTING_FRAME.saturating_sub(spent.frame_spent).min(room);
        spent.frame_spent += left;
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = banked.saturating_sub(left);
        }
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    if !p.computes() && claim(p) {
        make_here(p);
    } else {
        bump(p);
        until_made(p, left);
    }
    let waited = started.elapsed().min(left);
    {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame == frame {
            spent.frame_spent = spent.frame_spent.saturating_sub(left - waited);
        }
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = (*banked + (left - waited)).min(LASTING_BANK);
        }
    }
    let kept = p.made.get().is_some();
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::debug!(
            frame,
            ms = waited.as_millis() as u64,
            kept,
            "pipeline: a draw or dispatch whose loss would last waited for it past the frame's budget (the first)"
        );
    });
    KEPT[usize::from(!kept)].fetch_add(1, Ordering::Relaxed);
    KEPT_MS.fetch_add(waited.as_millis() as u64, Ordering::Relaxed);
}

/// Waits past the frames' budgets ([`wait_lasting`]) that ended with the
/// pipeline made, and those that did not; and their milliseconds.
static KEPT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static KEPT_MS: AtomicU64 = AtomicU64::new(0);

/// Waits until `p` is made or `left` has passed.
fn until_made(p: &Pending, left: Duration) {
    let started = Instant::now();
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while p.made.get().is_none() {
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// The key of the quad mask variant of the pipeline with `key`.
fn quad_key(key: &str) -> String {
    blake3::hash(format!("{key} quad mask").as_bytes()).to_hex()[..32].to_owned()
}

/// Title pipelines by key: the title's creation of one the list named
/// gets the one queued or made already, and so does a second creation of
/// the same.
static SHARED: Mutex<Option<HashMap<String, Arc<Pending>>>> = Mutex::new(None);

/// The one pipeline with `p`'s key.
pub(crate) fn shared(p: Pending) -> Arc<Pending> {
    let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    shared.get_or_insert_with(HashMap::new).entry(p.key.clone()).or_insert_with(|| Arc::new(p)).clone()
}

fn env_is(key: &str) -> bool {
    std::env::var(key).ok().as_deref() == Some("1")
}

fn warm_only() -> bool {
    env_is("LARP_WARM_ONLY")
}

fn say_warm(line: &str) {
    if !warm_only() {
        return;
    }
    println!("{line}");
    let _ = std::io::Write::flush(&mut std::io::stdout());
}

/// Writes blobs still queued, then the creation list, then ends the warm.
fn finish_warm(made: u64) {
    let began = Instant::now();
    while super::blobs::writes_left() > 0 && began.elapsed() < Duration::from_secs(180) {
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = super::created::save();
    say_warm(&format!("pipeline warm: {made} of {made} in the library"));
    let _ = std::io::Write::flush(&mut std::io::stdout());
    std::process::exit(if made == 0 { 3 } else { 0 });
}

/// Promote even a queued or in-flight warm-up before it releases the PSO.
/// Never synchronously compile on the bind path.
pub(super) fn prefetch_bound(p: &Arc<Pending>, frame: u64) {
    if p.graphics.is_none() || p.base.is_some() || p.shaders.is_empty() {
        return;
    }
    if p.made.get().is_none() && workers()
        && p.asked.compare_exchange(u64::MAX, frame, Ordering::Relaxed, Ordering::Relaxed).is_ok()
    {
        start(p, REQUESTED);
    }
    // A warm driver cache can hide which PSOs the next cold run will need.
    // First bind runs only once per title pipeline, including cache hits.
    if !setting_up() {
        super::blobs::note_late(p.key(), false, Duration::ZERO);
    }
}

/// Hands `p` to the workers unless it is queued or made, or one of its
/// shaders is skipped (`LARP_SKIP_PIPELINES`).
fn queue(p: &Arc<Pending>) {
    // One made and released already has its blob: its first draw makes it.
    if p.warmed.load(Ordering::Relaxed) {
        return;
    }
    if super::skipped_shader(&p.shaders).is_none() && !p.shaders.is_empty() {
        start(p, QUEUED);
    }
}

/// At the title's creation of a pipeline: the one with its key, queued for
/// the workers. The first creation starts the listed ones ([`listed`]).
pub(crate) fn created(p: Pending) -> Arc<Pending> {
    static LISTED: std::sync::Once = std::sync::Once::new();
    LISTED.call_once(listed);
    CREATED[usize::from(p.computes())].fetch_add(1, Ordering::Relaxed);
    let p = shared(p);
    queue(&p);
    p
}

/// Queues every pipeline the list of earlier runs names
/// (`super::created`), on a thread of its own, and starts the progress
/// ([`progress`]). The title creates its first pipelines in its first
/// seconds, before its menu; from then the workers have the whole set, the
/// second batch included, which the title itself creates only when its
/// world loads.
///
/// Warm all observed masks first. Queue a small extra batch of likely fades
/// after the recorded work, favoring draws that have already caused a wait.
/// Broad target matching once queued 13,723 variants and stalled play.
fn listed() {
    HOLD.store(true, Ordering::Relaxed);
    let spawned = std::thread::Builder::new().name("larp-pipelines-listed".into()).spawn(|| {
        let began = Instant::now();
        let list = super::created::list();
        let containers = super::created::containers(&list);
        // Report actual indexed containers without recursively counting loose cache files.
        if warm_only() && !containers.is_empty() {
            let n = containers.len();
            say_warm(&format!("{n} shaders in the cache, file {n} of {n}"));
        }
        say_warm(&format!("{} pipelines known, {} to make", list.len(), list.len()));
        let with_variant = super::created::quads();
        let (late, setup) = super::blobs::late_graphics();
        let mut retained = 0;
        let mut retained_setup = 0;
        let mut retained_bases = 0;
        let mut warm = |p: &Arc<Pending>, masked_base: bool| {
            let gameplay = late.contains(p.key());
            let startup = setup.contains(p.key());
            // A recorded fade needs the base PSO before its variant. Keep a
            // bounded set resident even after its entry leaves the late list.
            let base = masked_base && !gameplay && !startup && retained_bases < 768;
            if (gameplay || startup || base) && !p.computes() && !p.shaders.is_empty()
                && super::skipped_shader(&p.shaders).is_none()
            {
                // A real request keeps the PSO alive instead of just checking for its blob.
                let _ = p.asked.compare_exchange(u64::MAX, 0, Ordering::Relaxed, Ordering::Relaxed);
                start(p, REQUESTED);
                retained += u64::from(gameplay);
                retained_setup += u64::from(startup && !gameplay);
                retained_bases += u64::from(base);
            } else {
                queue(p);
            }
        };
        let [mut queued, mut variants, mut without_shader] = [0u64; 3];
        let listed_count = list.len();
        const MAX_FADE_GUESSES: usize = 128;
        let mut fades = [Vec::new(), Vec::new()];
        for listed in list {
            let shaders: Option<Vec<Arc<Shader>>> = listed
                .shaders
                .iter()
                .map(|(_, hash)| containers.get(hash).cloned())
                .collect();
            let Some(shaders) = shaders else {
                without_shader += 1;
                continue;
            };
            let p = shared(Pending::new(shaders, listed.graphics));
            let masked = warm_quad_variant(p.graphics.is_some(), p.key(), &with_variant);
            warm(&p, masked);
            queued += 1;
            if masked {
                warm(&shared(Pending::quad_of(&p)), false);
                variants += 1;
            } else if let Some(g) = &p.graphics {
                let stage = |name| listed.shaders.iter().any(|&(s, _)| s == name);
                if g.fade_layout(stage("mesh"), stage("pixel")) {
                    let recent = late.contains(p.key()) || setup.contains(p.key());
                    let batch = &mut fades[usize::from(!recent)];
                    if batch.len() < MAX_FADE_GUESSES {
                        batch.push(p);
                    }
                }
            }
        }
        let mut extra = 0;
        for p in fades.into_iter().flatten().take(MAX_FADE_GUESSES) {
            queue(&shared(Pending::quad_of(&p)));
            extra += 1;
        }
        tracing::info!(
            listed = listed_count,
            extra_fade_variants = extra,
            queued,
            quad_mask_variants = variants,
            retained_late_graphics = retained,
            retained_setup_graphics = retained_setup,
            retained_mask_bases = retained_bases,
            without_a_stored_shader = without_shader,
            ms = began.elapsed().as_millis() as u64,
            "pipelines: those of the title's creations in earlier runs are queued"
        );
        LISTED_COUNT.store(queued, Ordering::Relaxed);
        LISTED_QUEUED.store(true, Ordering::Relaxed);
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread to queue the listed ones");
        LISTED_QUEUED.store(true, Ordering::Relaxed);
    }
    progress();
}

/// Whether [`listed`] has queued all it had.
static LISTED_QUEUED: AtomicBool = AtomicBool::new(false);

/// Whether the title is kept at its menu ([`holding_input`]).
static HOLD: AtomicBool = AtomicBool::new(false);

/// Whether the title gets no input yet: from its first creation of a
/// pipeline until the workers' queue has been empty for [`HOLD_EMPTY`]
/// ([`HOLD_EMPTY_LISTED`] when a list of earlier runs was queued) with the
/// listed pipelines queued. The title's menu shows and its world
/// does not start; the menu's own first batch is created within 4 s of
/// the first creation (58,003 graphics pipelines), far
/// faster than the workers make it, so a queue that long empty has no
/// more coming before a button is pressed. Held once: the pipelines the title creates
/// later (the second batch of a first run, with no list; tens in play)
/// are made beside the title.
pub fn holding_input() -> bool {
    HOLD.load(Ordering::Relaxed)
}

const HOLD_EMPTY: Duration = Duration::from_secs(3);

/// [`HOLD_EMPTY`] in a run whose list of earlier runs named pipelines
/// ([`listed`]): the title's menu batch is in that list, so it is queued
/// before the queue first empties and nothing more comes from the menu;
/// the 3 s only kept the title at its menu after its last pipeline was
/// made (one run: the queue empty at 47.8 s, input given at 50.8 s).
const HOLD_EMPTY_LISTED: Duration = Duration::from_millis(500);

/// How many pipelines [`listed`] queued from the list of earlier runs.
static LISTED_COUNT: AtomicU64 = AtomicU64::new(0);

/// Whether the title stands in [`wait_until_all_made`] (its watchdog is
/// fed meanwhile, [`feeder`]).
static AT_PHASES: AtomicBool = AtomicBool::new(false);

/// Returns when no pipeline is queued or being made: called on the
/// title's thread where the title itself waits for all its pipeline jobs,
/// at the end of the routine that builds its render phases
/// (`frame_render_phases_create`).
/// That routine's constructors create the
/// title's second batch, some 23,500 pipelines, after the start is
/// pressed, and then wait with no limit for the console's compiles; here
/// a creation returns at once, so that wait is over at once and the world
/// started 23 s later with the batch still being made. In a run whose
/// list named the batch ([`listed`]) the queue is empty by then, and this
/// returns at once; in a first run the title stands on its loading screen
/// until the batch is made, the count at the top ([`progress`]).
pub fn wait_until_all_made() {
    let began = Instant::now();
    let waiting = WAITING.load(Ordering::Relaxed);
    feeder();
    AT_PHASES.store(true, Ordering::Relaxed);
    while WAITING.load(Ordering::Relaxed) > 0 {
        std::thread::sleep(Duration::from_millis(50));
    }
    AT_PHASES.store(false, Ordering::Relaxed);
    tracing::info!(
        queued_at_its_start = waiting,
        ms = began.elapsed().as_millis() as u64,
        "pipelines: the title's render phases are built, it was held until every queued pipeline was made"
    );
}

/// Pipelines made of those ever queued (by workers and by title threads).
static FINISHED: AtomicU64 = AtomicU64::new(0);

/// One left the queue made.
fn finished() {
    FINISHED.fetch_add(1, Ordering::Relaxed);
    if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
        say_drained();
    }
}

/// Starts the thread that shows the queue's progress across the top of
/// the picture while pipelines are being made, a bar and "made / of" for
/// the batch since the queue was last empty (while the title is held, and
/// later for a batch of [`SHOWN_FROM`] or more), and that ends the hold.
fn progress() {
    /// A batch smaller than this after the hold is not shown: a handful
    /// made in play would flash the bar.
    const SHOWN_FROM: u64 = 10;
    let spawned = std::thread::Builder::new().name("larp-pipelines-progress".into()).spawn(|| {
        let started = Instant::now();
        // What was finished when the batch began, and since when the queue is empty.
        let mut batch_from = FINISHED.load(Ordering::Relaxed);
        let mut empty_since: Option<Instant> = None;
        let mut shown: Option<(u64, u64)> = None;
        let mut release_cold = !std::env::var("LARP_RELEASE_COLD_DXIL").is_ok_and(|v| v == "0");
        let mut try_history = true;
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let waiting = WAITING.load(Ordering::Relaxed);
            let made = FINISHED.load(Ordering::Relaxed).saturating_sub(batch_from);
            let of = made + waiting;
            let hold = HOLD.load(Ordering::Relaxed);
            if waiting == 0 {
                let since = *empty_since.get_or_insert_with(Instant::now);
                let grace = if LISTED_COUNT.load(Ordering::Relaxed) > 0 { HOLD_EMPTY_LISTED } else { HOLD_EMPTY };
                if hold && LISTED_QUEUED.load(Ordering::Relaxed) && since.elapsed() >= grace {
                    if warm_only() {
                        if made > 0 || started.elapsed() >= Duration::from_secs(180) {
                            finish_warm(made);
                        }
                    } else {
                        HOLD.store(false, Ordering::Relaxed);
                        tracing::info!(made, "pipelines: every queued one is made, the title gets its input");
                    }
                }
                if !HOLD.load(Ordering::Relaxed) {
                    if release_cold && since.elapsed() >= HOLD_EMPTY_LISTED {
                        if crate::frame::world_progress().is_some() {
                            release_cold = false;
                            super::release_cold_graphics(false);
                        } else if try_history && LISTED_QUEUED.load(Ordering::Relaxed) {
                            try_history = false;
                            super::release_cold_graphics(true);
                        }
                    }
                    batch_from = FINISHED.load(Ordering::Relaxed);
                    if shown.take().is_some() {
                        crate::overlay::hide_top();
                    }
                    continue;
                }
            } else {
                empty_since = None;
            }
            if warm_only() && of > 0 {
                say_warm(&format!("pipeline warm: {made} of {of}"));
            }
            if !warm_only() && (hold || of >= SHOWN_FROM) && shown != Some((made, of)) {
                shown = Some((made, of));
                crate::overlay::show_at_top(progress_panel(made, of));
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread for their progress, the title is not held at its menu");
        HOLD.store(false, Ordering::Relaxed);
    }
}

/// The progress panel: the count, and a bar under it.
fn progress_panel(made: u64, of: u64) -> crate::overlay::Panel {
    use crate::overlay::{Band, Panel, Row, Span, Tone};
    const COLUMNS: u16 = 40;
    let count = format!("{made} / {of}");
    let filled = if of == 0 { u16::MAX } else { (made * u64::from(u16::MAX) / of) as u16 };
    Panel {
        columns: COLUMNS,
        rows: vec![
            Row {
                band: Band::Plain,
                spans: vec![
                    Span { column: 0, text: "Compiling pipelines".into(), tone: Tone::Text },
                    Span { column: COLUMNS - count.len() as u16, text: count, tone: Tone::Value },
                ],
            },
            Row { band: Band::Meter { parts: vec![(filled, [120, 170, 255])], mark: None, thick: 4 }, spans: Vec::new() },
        ],
    }
}

/// Title pipelines created (with shaders): graphics and mesh, compute.
static CREATED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Waits for `p` while frame `frame` has budget left ([`WAIT_BUDGET`]).
///
/// The frame's budget is one for all threads together: a thread that
/// waits takes what is left of it and gives back what it did not use.
/// Counted only when a wait had ended, the budget was one per thread: each
/// of the title's five recording threads began its first wait of a frame
/// with nothing counted yet and waited the whole half second, 2.5 s of
/// waiting in every frame in which pipelines were being made (several runs:
/// "2504 ms waiting for pipelines" in each such frame).
fn wait(p: &Pending, frame: u64) {
    let _zone = larp_tracy::zone!("pipeline: wait in the frame's budget");
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now).
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    let left = {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let left = WAIT_BUDGET.saturating_sub(spent.1);
        spent.1 += left;
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    // (A graphics pipeline takes a driver well under the budget mostly;
    // one made here can take longer, and the frame's budget is spent then.)
    if !p.computes() && claim(p) {
        make_here(p);
    } else {
        until_made(p, left);
    }
    let waited = started.elapsed().min(left);
    {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            spent.1 = spent.1.saturating_sub(left - waited);
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        started.elapsed().as_micros() as u64,
    );
}

/// Where a pipeline stands with the makers.
const NOT_QUEUED: u8 = 0;
/// Listed, or created by the title, and asked for by nothing yet.
const QUEUED: u8 = 1;
/// A draw or dispatch asks for it now ([`ready`]): ahead of the queued.
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

struct Queue {
    queued: VecDeque<Arc<Pending>>,
    requested: VecDeque<Arc<Pending>>,
}

impl Queue {
    const fn new() -> Self {
        Self {
            queued: VecDeque::new(),
            requested: VecDeque::new(),
        }
    }

    /// Queues a pipeline, or puts a queued one among those asked for.
    /// Returns whether it is new to the queue, or `None` if nothing changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED {
            self.requested.push_back(p.clone());
        } else {
            self.queued.push_back(p.clone());
        }
        Some(prev == NOT_QUEUED)
    }

    fn pop(&mut self) -> Option<Arc<Pending>> {
        // A requested entry can have been claimed by a title thread ([`claim`]).
        let requested = std::iter::from_fn(|| self.requested.pop_front())
            .find(|p| p.queue_state.load(Ordering::Relaxed) == REQUESTED);
        // A queued entry can have been asked for since, and claimed.
        let p = requested.or_else(|| {
            std::iter::from_fn(|| self.queued.pop_front()).find(|p| p.queue_state.load(Ordering::Relaxed) == QUEUED)
        })?;
        p.queue_state.store(MAKING, Ordering::Relaxed);
        Some(p)
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

/// Queues `p`, or puts it ahead of the queued for a draw that asks. Queue
/// changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    // An ask looks under the lock ([`Queue::push`]): a worker may be about
    // to release the pipeline it is making ([`Pending::make`]).
    if priority != REQUESTED && p.queue_state.load(Ordering::Relaxed) >= priority {
        return;
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            p.make();
        }
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(new) = queue.push(p, priority) {
        if new {
            PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
        }
        AVAILABLE.notify_one();
    }
}

fn next() -> Arc<Pending> {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(p) = queue.pop() {
            return p;
        }
        queue = AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner());
    }
}

/// How many workers make pipelines: three quarters of the logical
/// processors, 2 to 24. A worker is busy for the whole of a compile (the
/// driver's compiler runs on the calling thread), and the whole set is
/// made while the title stands at its menu ([`holding_input`]), where it
/// has little to do itself. On a 32-thread PC (16 cores) the
/// driver's compiles run side by side, at a cost each: the 176 compute
/// pipelines over 0.2 s that one run made one or two at a time took 344 s
/// there, 427 s with eight in flight (1.24 times as long each)
/// and 710 s with 24 (an offline warm of that time on an empty cache, our
/// translation on the same threads, 2.06 times): 8 / 1.24 = 6.5 and
/// 24 / 2.06 = 11.7 compiles' worth at once. Offline, 32 threads made the
/// 83,579 listed pipelines anew in 253 s.
fn worker_count() -> usize {
    let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
    let workers = (logical * 3 / 4).clamp(2, 24);
    tracing::info!(workers, "host pipeline workers: started");
    workers
}

/// Starts the workers ([`worker_count`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        let workers = worker_count();
        for i in 0..workers {
            let spawned = std::thread::Builder::new()
                .name(format!("larp-pipelines-{i}"))
                .spawn(|| {
                    // Below the title's own threads (loading, recording).
                    // SAFETY: a plain call on our own thread.
                    unsafe {
                        use windows::Win32::System::Threading::*;
                        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                    }
                    loop {
                        let asked = Instant::now();
                        let p = next();
                        let began = Instant::now();
                        BUSY.fetch_add(1, Ordering::Relaxed);
                        p.make();
                        BUSY.fetch_sub(1, Ordering::Relaxed);
                        let ns = |d: Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
                        WORKER_NS[0].fetch_add(ns(began - asked), Ordering::Relaxed);
                        WORKER_NS[1].fetch_add(ns(began.elapsed()), Ordering::Relaxed);
                        finished();
                    }
                });
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "host pipeline workers: one not started");
            } else {
                WORKERS.fetch_add(1, Ordering::Relaxed);
                running = true;
            }
        }
        running
    })
}

/// The workers' time since the start, in ns: waiting for a pipeline to
/// make, and making them (of which the translations' and the host's are
/// `TRANSLATION_NS` and the blobs' counts). Read by [`say_drained`].
static WORKER_NS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: the "host pipelines: all made" line, after
/// a batch of 10 or more.
fn say_drained() {
    use super::blobs::{LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::debug!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed),
            kept_for_draws = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
            kept_compute = KEPT_COMPUTE.load(Ordering::Relaxed),
            released_unasked = RELEASED.load(Ordering::Relaxed),
            not_made_blob_on_disk = super::blobs::PASSED_OVER.load(Ordering::Relaxed),
            lasting_waits_kept = KEPT[0].load(Ordering::Relaxed),
            lasting_waits_lost = KEPT[1].load(Ordering::Relaxed),
            lasting_wait_ms = KEPT_MS.load(Ordering::Relaxed),
            created_graphics = CREATED[0].load(Ordering::Relaxed),
            created_compute = CREATED[1].load(Ordering::Relaxed),
            short_wait_episodes = SHORT[0].load(Ordering::Relaxed),
            short_wait_episode_ms = SHORT[1].load(Ordering::Relaxed),
            watchdog_feeds = FEEDS.load(Ordering::Relaxed),
            resident_gb = format_args!("{:.1}", crate::host::private_resident() as f64 / 1e9),
            workers_waiting_s = WORKER_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            workers_making_s = WORKER_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            translating_s = super::TRANSLATION_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            waiting_for_translations_s =
                super::TRANSLATION_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            "host pipelines: all made"
        );
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{SETUP_FOR, settled, warm_quad_variant};

    #[test]
    fn only_observed_masks_get_priority() {
        let used = ["used"].into_iter().map(str::to_owned).collect();
        assert!(warm_quad_variant(true, "used", &used));
        assert!(!warm_quad_variant(true, "same-targets-never-masked", &used));
        assert!(!warm_quad_variant(false, "used", &used));
    }

    #[test]
    fn a_preview_and_loading_screen_do_not_spend_world_setup_time() {
        let mut since = None;
        let start = std::time::Instant::now();
        assert!(!settled(&mut since, true, start, 1));
        assert!(!settled(&mut since, false, start + Duration::from_secs(4), 140));
        assert!(!settled(&mut since, true, start + SETUP_FOR, 310));
        assert!(settled(&mut since, true, start + SETUP_FOR * 2, 550));
    }

    #[test]
    fn a_slow_preview_cannot_exhaust_setup_on_wall_time_alone() {
        let mut since = None;
        let start = std::time::Instant::now();
        assert!(!settled(&mut since, true, start, 1547));
        assert!(!settled(&mut since, true, start + SETUP_FOR, 1691));
        assert!(settled(&mut since, true, start + Duration::from_secs(12), 1787));
    }

    #[test]
    fn a_bake_met_while_playing_is_not_compiled_on_the_recording_thread() {
        assert!(!super::finishes_a_late_bake());
    }

    #[test]
    fn a_quad_variant_met_while_playing_leaves_the_frames_wait_to_others() {
        use super::waits_in_play;
        // Pipelines with nothing to fall back on wait as before.
        assert!(waits_in_play(false, false));
        assert!(waits_in_play(false, true));
        // A variant draws with its base meanwhile; one whose output lasts still waits.
        assert!(!waits_in_play(true, false));
        assert!(waits_in_play(true, true));
    }

    #[test]
    fn repeated_driver_timeouts_cannot_spend_the_whole_frame() {
        use super::{CACHED_INDIRECT_WAIT, PlayBudget, RETRY_WAIT, WAIT_BUDGET, recovery_limit};
        let mut budget = PlayBudget::new();
        let t = std::time::Instant::now();
        let limit = recovery_limit(false);
        assert_eq!(recovery_limit(true), WAIT_BUDGET);
        assert_eq!(limit.as_millis(), 50);
        assert_eq!(budget.take(1, t, CACHED_INDIRECT_WAIT), CACHED_INDIRECT_WAIT);
        budget.finish(1, t + CACHED_INDIRECT_WAIT);
        assert_eq!(budget.take(1, t + CACHED_INDIRECT_WAIT, limit), limit - CACHED_INDIRECT_WAIT);
        budget.finish(1, t + limit);
        assert!(budget.take(1, t + limit, limit).is_zero());
        assert_eq!(budget.take(2, t + limit, RETRY_WAIT).as_millis(), 1);
        assert!(budget.take(2, t + limit + RETRY_WAIT, RETRY_WAIT).is_zero());
    }

    #[test]
    fn required_draws_can_recover_after_indirect_reserve_without_restarting_the_clock() {
        use super::{CACHED_INDIRECT_WAIT, PlayBudget, WAIT_BUDGET};
        let mut budget = PlayBudget::new();
        let t = std::time::Instant::now();
        assert_eq!(budget.take(7, t, CACHED_INDIRECT_WAIT), CACHED_INDIRECT_WAIT);
        budget.finish(7, t + CACHED_INDIRECT_WAIT);
        assert_eq!(budget.take(7, t + CACHED_INDIRECT_WAIT, WAIT_BUDGET), WAIT_BUDGET - CACHED_INDIRECT_WAIT);
        assert!(budget.take(7, t + WAIT_BUDGET, WAIT_BUDGET).is_zero());
        budget.finish(7, t + WAIT_BUDGET);
        assert!(budget.take(7, t + WAIT_BUDGET, WAIT_BUDGET).is_zero());
    }

    #[test]
    fn a_frames_late_compiles_share_one_wait() {
        let mut budget = super::PlayBudget::new();
        let start = std::time::Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let cap = super::PLAY_WAIT;
        assert_eq!(budget.take(1, at(0), cap), cap);
        assert_eq!(budget.take(1, at(2), cap), Duration::from_millis(14));
        budget.finish(1, at(4));
        budget.finish(1, at(6));
        assert_eq!(budget.take(1, at(9), cap), Duration::from_millis(10));
        assert_eq!(budget.take(1, at(19), cap), Duration::ZERO);
        assert_eq!(budget.take(2, at(20), cap), cap);
        budget.finish(1, at(21));
        assert_eq!(budget.take(1, at(22), cap), Duration::ZERO);
        assert_eq!(budget.take(2, at(23), cap), Duration::from_millis(13));
        budget.finish(2, at(24));
        budget.finish(2, at(36));
        assert_eq!(budget.take(2, at(37), cap), Duration::ZERO);
    }

    #[test]
    fn cached_draws_share_the_reserve_and_leave_time_for_indirect() {
        let mut budget = super::PlayBudget::new();
        let start = std::time::Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let limit = super::CACHED_INDIRECT_WAIT;
        assert_eq!(budget.take(1, start, super::PLAY_WAIT), super::PLAY_WAIT);
        budget.finish(1, at(16));
        assert_eq!(budget.take(1, at(17), super::CACHED_DRAW_WAIT), Duration::from_millis(4));
        assert_eq!(budget.take(1, at(18), super::PLAY_WAIT), Duration::ZERO);
        assert_eq!(budget.take(1, at(20), limit), Duration::from_millis(5));
        budget.finish(1, at(21));
        assert_eq!(budget.take(1, at(21), super::CACHED_DRAW_WAIT), Duration::ZERO);
        budget.finish(1, at(25));
        assert_eq!(budget.take(1, at(26), limit), Duration::ZERO);
    }
}
