//! K9 performance HUD. F9 toggles sampling, LARP_PERF_OVERLAY starts it open.
//! Frame pacing uses the title timer, independent of generated presents.
//! Refresh only four times a second and never lock the submission path.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Toggles of the panel so far, odd while it shows; [`UNREAD`] until the
/// environment was read.
static TOGGLES: AtomicU32 = AtomicU32::new(UNREAD);
const UNREAD: u32 = u32::MAX;

/// [`TOGGLES`], read from the environment the first time.
pub(crate) fn toggles() -> u32 {
    let t = TOGGLES.load(Ordering::Acquire);
    if t != UNREAD {
        return t;
    }
    let on = std::env::var("LARP_PERF_OVERLAY").is_ok_and(|v| !matches!(v.trim(), "" | "0"));
    let _ = TOGGLES.compare_exchange(UNREAD, u32::from(on), Ordering::AcqRel, Ordering::Acquire);
    TOGGLES.load(Ordering::Acquire)
}

/// Shows the panel if it is hidden, hides it if it shows.
pub fn toggle() {
    toggles();
    // Under the sampler's lock, so that a panel being made as it is hidden
    // is not shown after.
    let _sampler = sampler::lock();
    if TOGGLES.fetch_add(1, Ordering::AcqRel).wrapping_add(1) % 2 == 0 {
        super::hide_corner();
    }
}

/// Swap chain presents so far, on either path (the title's frames, and
/// frame generation's own with them).
static PRESENTS: AtomicU64 = AtomicU64::new(0);

/// A swap chain present was made.
pub(crate) fn presented() {
    PRESENTS.fetch_add(1, Ordering::Relaxed);
}

/// Frames shown by a present beyond the one it was given: those Streamline's
/// frame generation adds to it.
pub(crate) fn presented_more(n: u64) {
    PRESENTS.fetch_add(n, Ordering::Relaxed);
}

// Only the host meter writes these averages, once per second.
static SAMPLE: [AtomicU32; 5] = [const { AtomicU32::new(f32::NAN.to_bits()) }; 5];

pub(crate) fn second(busy: f64, copied: f64, draws: f64, submit: f64, wait: f64) {
    for (v, value) in SAMPLE.iter().zip([busy, copied, draws, submit, wait]) {
        v.store((value as f32).to_bits(), Ordering::Relaxed);
    }
}

pub(crate) use sampler::frame;

mod sampler {
    use std::collections::VecDeque;
    use std::sync::{Mutex, MutexGuard};
    use std::time::{Duration, Instant};

    use super::super::{Band, Panel, Row, Span, Tone};
    use super::{Ordering, PRESENTS, SAMPLE, TOGGLES, toggles};
    use crate::hostmem::{Place, Pool};

    /// The panel's width in characters. The graph has a bar for each three
    /// pixels of it before scaling ([`GRAPH`] frames).
    const COLUMNS: u16 = 32;
    const TARGET: f32 = 1000.0 / 30.0;
    const GRAPH: usize = COLUMNS as usize * 4;
    /// How often the panel is made anew.
    const REFRESH: Duration = Duration::from_millis(250);
    /// The frames the rate and the time are of: the last second's.
    const RATE_OVER_MS: f32 = 1000.0;
    /// The frames the lows and the longest frame are of: the last minute's.
    const LOWS_OVER_MS: f32 = 60_000.0;
    /// The lows have a figure from this many frames on.
    const LOWS_LEAST: usize = 100;
    /// The samples of the presents' count the presented rate is over (the
    /// last second's, at [`REFRESH`]).
    const PRESENT_SAMPLES: usize = 5;

    /// What the panel is made from, kept while it shows.
    pub(super) struct Sampler {
        /// The [`TOGGLES`] it was started at: shown again, it starts anew.
        toggles: u32,
        last: Instant,
        /// The last frames' times, milliseconds, oldest first.
        times: VecDeque<f32>,
        /// The times of the last [`LOWS_OVER_MS`] of frames, oldest first,
        /// and their sum.
        minute: VecDeque<f32>,
        minute_ms: f32,
        refreshed: Option<Instant>,
        /// The presents' count at the last refreshes, oldest first.
        presents: VecDeque<(Instant, u64)>,
    }

    static SAMPLER: Mutex<Option<Sampler>> = Mutex::new(None);

    pub(super) fn lock() -> MutexGuard<'static, Option<Sampler>> {
        SAMPLER.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// One of the title's frames reached the host's present (on either
    /// path).
    pub(crate) fn frame() {
        if toggles() % 2 == 0 {
            return;
        }
        let mut held = lock();
        let t = TOGGLES.load(Ordering::Acquire);
        if t % 2 == 0 {
            return;
        }
        let now = Instant::now();
        if held.as_ref().is_none_or(|s| s.toggles != t) {
            *held = Some(Sampler {
                toggles: t,
                last: now,
                times: VecDeque::with_capacity(GRAPH + 1),
                minute: VecDeque::new(),
                minute_ms: 0.0,
                refreshed: None,
                presents: VecDeque::with_capacity(PRESENT_SAMPLES + 1),
            });
        }
        let s = held.as_mut().expect("made above");
        if s.refreshed.is_some() {
            let ms = now.duration_since(s.last).as_secs_f32() * 1000.0;
            s.times.push_back(ms);
            if s.times.len() > GRAPH {
                s.times.pop_front();
            }
            s.minute.push_back(ms);
            s.minute_ms += ms;
            while s.minute.len() > 1 && s.minute_ms - s.minute[0] >= LOWS_OVER_MS {
                s.minute_ms -= s.minute.pop_front().unwrap_or(0.0);
            }
        }
        s.last = now;
        if s.refreshed
            .is_some_and(|at| now.duration_since(at) < REFRESH)
        {
            return;
        }
        s.refreshed = Some(now);
        s.presents
            .push_back((now, PRESENTS.load(Ordering::Relaxed)));
        if s.presents.len() > PRESENT_SAMPLES {
            s.presents.pop_front();
        }
        super::super::show_in_corner(s.panel());
    }

    fn span(column: u16, text: impl Into<String>, tone: Tone) -> Span {
        Span {
            column,
            text: text.into(),
            tone,
        }
    }

    /// A span that ends at the panel's right edge.
    fn right(text: impl Into<String>, tone: Tone) -> Span {
        let text = text.into();
        span(
            COLUMNS.saturating_sub(text.chars().count() as u16),
            text,
            tone,
        )
    }

    /// A row of a label at the left and its value at the right.
    fn line(label: &str, value: impl Into<String>, tone: Tone) -> Row {
        Row {
            band: Band::Plain,
            spans: vec![span(0, label, Tone::Text), right(value, tone)],
        }
    }

    fn section(label: &str, detail: impl Into<String>) -> Row {
        Row {
            band: Band::Selected,
            spans: vec![
                span(0, label, Tone::Rgb([255, 191, 210])),
                right(detail, Tone::Text),
            ],
        }
    }

    fn gb(bytes: u64) -> f64 {
        bytes as f64 / f64::from(1u32 << 30)
    }

    fn system_ram_row(sample: Option<(u64, u64)>) -> Row {
        let value = match sample {
            Some((used, total)) if total >= 999 << 30 => {
                format!("{:.1} / {:.1} TB", gb(used) / 1024.0, gb(total) / 1024.0)
            }
            Some((used, total)) => format!("{:.1} / {:.1} GB", gb(used), gb(total)),
            None => "-".into(),
        };
        line("System RAM used", value, Tone::Heading)
    }

    /// A size as the pools' rows give it: GB with a decimal from 1 GB on,
    /// else MB.
    fn size(bytes: u64) -> String {
        if bytes >= 1 << 30 {
            format!("{:.1} GB", gb(bytes))
        } else {
            format!("{} MB", bytes >> 20)
        }
    }

    /// A pool's colour, distinct from the others' on the panel's dark
    /// ground.
    fn colour(pool: Pool) -> [u8; 3] {
        match pool {
            Pool::Streamed => [86, 156, 255],
            Pool::Textures => [255, 146, 72],
            Pool::Copies => [96, 206, 124],
            Pool::FedHeap => [236, 206, 76],
            Pool::Geometry => [184, 124, 255],
            Pool::RayTracing => [255, 98, 124],
            Pool::Bind => [80, 214, 214],
            Pool::FrameGen => [244, 124, 206],
            Pool::Sharpen => [140, 232, 176],
            Pool::Upload => [168, 196, 92],
            Pool::ReadBack => [204, 164, 126],
            Pool::Diagnostics => [164, 164, 196],
            Pool::AliasPool => [226, 232, 120],
        }
    }

    /// The free space of the layer's heaps, what is under [`ROW_LEAST`]
    /// together, and the card's memory no pool names.
    const FREE: [u8; 3] = [112, 132, 162];
    const OTHER: [u8; 3] = [136, 140, 150];
    const UNNAMED: [u8; 3] = [131, 119, 156];

    /// A pool with less than this on the card has no row of its own.
    const ROW_LEAST: u64 = 64 << 20;

    /// The card's memory by the layer's pools, under the `VRAM` row: a bar
    /// of the pools and the free space of the layer's heaps stacked,
    /// largest first, and the memory no pool names after them, on a scale
    /// whose whole width is the larger of `budget` and `used` (or of what
    /// the pools hold), with a mark at the budget; then, largest first, a
    /// row for each of these of [`ROW_LEAST`] or more and its size,
    /// with a bar of its share of the same scale
    /// under it; the smaller ones, whatever they are, in one row.
    fn memory(rows: &mut Vec<Row>, budget: u64, used: u64) {
        let a = crate::hostmem::now();
        let mut parts: Vec<(&str, u64, [u8; 3])> = a
            .largest(Place::Card)
            .into_iter()
            .map(|(p, bytes)| (p.name(), bytes, colour(p)))
            .collect();
        if a.free[Place::Card as usize] > 0 {
            parts.push(("Free in heaps", a.free[Place::Card as usize], FREE));
        }
        parts.sort_by_key(|&(_, bytes, _)| std::cmp::Reverse(bytes));
        let named = a.total(Place::Card);
        let unnamed = used.saturating_sub(named);
        let scale = budget.max(used).max(named).max(1);
        let share =
            |bytes: u64| (u128::from(bytes) * u128::from(u16::MAX) / u128::from(scale)) as u16;
        let meter = |parts: Vec<(u16, [u8; 3])>, mark: Option<u16>, thick: u8| Row {
            band: Band::Meter { parts, mark, thick },
            spans: Vec::new(),
        };
        let stacked = parts
            .iter()
            .map(|&(_, bytes, c)| (share(bytes), c))
            .chain([(share(unnamed), UNNAMED)])
            .collect();
        rows.push(meter(stacked, Some(share(budget)), 4));
        if unnamed > 0 {
            let at = parts
                .iter()
                .position(|p| p.1 < unnamed)
                .unwrap_or(parts.len());
            parts.insert(at, ("Untracked", unnamed, UNNAMED));
        }
        let small: u64 = parts.iter().filter(|p| p.1 < ROW_LEAST).map(|p| p.1).sum();
        parts.retain(|p| p.1 >= ROW_LEAST);
        if small > 0 {
            parts.push(("Other allocations", small, OTHER));
        }
        for (name, bytes, c) in parts {
            let mut label = name.to_string();
            label[..1].make_ascii_uppercase();
            let spans = vec![
                span(0, label, Tone::Text),
                right(size(bytes), Tone::Heading),
            ];
            rows.push(Row {
                band: Band::Plain,
                spans,
            });
            rows.push(meter(vec![(share(bytes), c)], None, 2));
        }
    }

    impl Sampler {
        fn panel(&self) -> Panel {
            let mut rows = vec![Row {
                band: Band::Title,
                spans: vec![
                    span(3, "K9 LAUNCHER", Tone::Heading),
                    right("PERFORMANCE    F9", Tone::Rgb([255, 191, 210])),
                ],
            }];
            let mut n = 0;
            let mut sum = 0.0;
            for &ms in self.times.iter().rev() {
                if sum >= RATE_OVER_MS {
                    break;
                }
                n += 1;
                sum += ms;
            }
            let ms = sum / n.max(1) as f32;
            let rate = if ms > 0.0 {
                format!("{:.1}", 1000.0 / ms)
            } else {
                "-".into()
            };
            let time = if ms > 0.0 {
                format!("{ms:.1} ms")
            } else {
                "-".into()
            };
            rows.push(Row {
                band: Band::Head,
                spans: vec![
                    span(
                        0,
                        rate,
                        if ms > TARGET {
                            Tone::Fixed
                        } else {
                            Tone::Value
                        },
                    ),
                    right(time, Tone::Heading),
                ],
            });
            // Fixed scale keeps the 30 FPS budget halfway up, even after a loading stall.
            let bars = self
                .times
                .iter()
                .map(|&ms| {
                    let tone = if ms >= 50.0 {
                        Tone::Accent
                    } else if ms > TARGET {
                        Tone::Later
                    } else {
                        Tone::Value
                    };
                    ((ms * 127.5 / TARGET).clamp(1.0, 255.0) as u8, tone)
                })
                .collect();
            rows.push(Row {
                band: Band::Bars(bars),
                spans: vec![],
            });
            let secs = (self.minute_ms / 1000.0).ceil().clamp(1.0, 60.0);
            rows.push(section("FRAME PACING", format!("LAST {secs:.0} S")));
            let mut slow: Vec<f32> = self.minute.iter().copied().collect();
            let missed = slow.iter().filter(|&&t| t > TARGET).count();
            let budget = if slow.is_empty() {
                "Sampling".into()
            } else {
                format!(
                    "{:.0}% within 33.3 ms",
                    100.0 * (slow.len() - missed) as f32 / slow.len() as f32
                )
            };
            rows.push(line(
                "30 FPS target",
                budget,
                if missed > slow.len() / 20 {
                    Tone::Fixed
                } else {
                    Tone::Value
                },
            ));
            let lows = if slow.len() >= LOWS_LEAST {
                slow.sort_unstable_by(|a, b| b.total_cmp(a));
                let low = |den| {
                    let k = slow.len().div_ceil(den);
                    1000.0 * k as f32 / slow[..k].iter().sum::<f32>().max(0.001)
                };
                format!("{:.1} / {:.1} FPS", low(100), low(1000))
            } else {
                "Sampling".into()
            };
            rows.push(line("1% / 0.1% low", lows, Tone::Heading));
            let peak = slow.iter().copied().fold(0.0f32, f32::max);
            let spikes = slow.iter().filter(|&&t| t >= 50.0).count();
            rows.push(line(
                "50 ms+ / worst",
                format!("{spikes} / {peak:.1} ms"),
                if peak >= 50.0 {
                    Tone::Fixed
                } else {
                    Tone::Text
                },
            ));

            let [busy, copied, draws, submit, wait] = SAMPLE
                .each_ref()
                .map(|v| f32::from_bits(v.load(Ordering::Relaxed)));
            let load = if busy.is_finite() {
                format!("Queues  {busy:.0}%")
            } else {
                let load = super::super::worker::gpu();
                if load.is_finite() { format!("GPU 3D  {load:.0}%") } else { "GPU 3D  -".into() }
            };
            rows.push(section("RENDERING", load));
            let ([w, h, x, y], rr) = crate::dlss::last_dispatch();
            if w != 0 && h != 0 && x != 0 && y != 0 {
                rows.push(line(
                    if rr { "Last DLSS RR" } else { "Last upscale" },
                    format!("{w}x{h} > {x}x{y}"),
                    Tone::Heading,
                ));
            }
            if let (Some(&(t0, c0)), Some(&(t1, c1))) =
                (self.presents.front(), self.presents.back())
            {
                if crate::dlssfg::generated_each() > 0 && t1 > t0 {
                    let fps = c1.saturating_sub(c0) as f64 / t1.duration_since(t0).as_secs_f64();
                    rows.push(line("With frame gen", format!("{fps:.1} FPS"), Tone::Value));
                }
            }
            if draws.is_finite() {
                rows.push(line("Draws / frame", format!("{draws:.0}"), Tone::Heading));
                rows.push(line(
                    "Submit / GPU wait",
                    format!("{submit:.1} / {wait:.1} ms"),
                    Tone::Heading,
                ));
                rows.push(line(
                    "Copied / frame",
                    format!("{copied:.1} MB"),
                    Tone::Heading,
                ));
            }
            let [peak, refused] = crate::descriptor::host::DEVICE_WRITES
                .each_ref()
                .map(|v| v.load(Ordering::Relaxed));
            let limit = larp_shader::emit::view_title_limit();
            let warn = refused > 0 || peak * 10 >= u64::from(limit) * 9;
            rows.push(line(
                "View heap peak",
                format!("{peak} / {limit}"),
                if warn { Tone::Fixed } else { Tone::Text },
            ));
            if refused > 0 {
                rows.push(line("Refused writes", refused.to_string(), Tone::Accent));
            }
            let [made, loaded, making, waiting] = crate::pipeline::host_counts();
            rows.push(line(
                "Pipelines",
                format!("{} ready", made + loaded),
                Tone::Heading,
            ));
            if waiting > 0 {
                rows.push(line(
                    "Compiling",
                    format!("{making} now, {} queued", waiting.saturating_sub(making)),
                    Tone::Fixed,
                ));
            }
            rows.push(section(
                "MEMORY",
                format!("K9 RAM  {:.1} GB", gb(crate::host::private_resident())),
            ));
            rows.push(system_ram_row(super::super::worker::ram()));
            if let Some([local, shared]) = crate::host::host().and_then(|h| h.video_memory_groups())
            {
                let [budget, used, ..] = local;
                let target = crate::cardmem::figures().map_or(budget, |f| f.target());
                let tone = if used > target {
                    Tone::Fixed
                } else {
                    Tone::Value
                };
                rows.push(line(
                    "VRAM / budget",
                    format!("{:.1} / {:.1} GB", gb(used), gb(budget)),
                    tone,
                ));
                memory(&mut rows, budget, used);
                rows.push(line("VRAM target", size(target), Tone::Text));
                if shared[1] >= 1 << 29 {
                    rows.push(line(
                        "Shared",
                        format!("{:.1} / {:.1} GB", gb(shared[1]), gb(shared[0])),
                        Tone::Text,
                    ));
                }
            }
            Panel {
                columns: COLUMNS,
                rows,
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn system_ram_shows_used_and_total_without_overlapping() {
            for (sample, expected) in [
                (None, "-"),
                (Some((37 << 29, 32 << 30)), "18.5 / 32.0 GB"),
                (Some((128 << 30, 256 << 30)), "128.0 / 256.0 GB"),
                (Some((1 << 39, 1 << 40)), "0.5 / 1.0 TB"),
            ] {
                let row = system_ram_row(sample);
                let label = &row.spans[0];
                let value = &row.spans[1];
                assert_eq!(label.text, "System RAM used");
                assert_eq!(value.text, expected);
                assert!(label.text.len() < usize::from(value.column));
                assert_eq!(usize::from(value.column) + expected.len(), usize::from(COLUMNS));
            }
        }
    }
}
