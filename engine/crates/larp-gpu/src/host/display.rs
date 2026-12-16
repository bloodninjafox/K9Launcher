//! Display changes are applied between presents, with generation paused.
//! Window styles are changed by the thread that owns the window.

use super::*;
use std::sync::atomic::AtomicBool;

const NONE: u32 = u32::MAX;
const STYLE_MESSAGE: u32 = WM_APP + 0x3a1;
static REQUESTED: AtomicU32 = AtomicU32::new(NONE);
static CURRENT: AtomicU32 = AtomicU32::new(Mode::Windowed as u32);
static FULLSCREEN: AtomicBool = AtomicBool::new(false);
static STYLE_RESULT: AtomicU32 = AtomicU32::new(NONE);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Windowed,
    Borderless,
    Fullscreen,
}

impl Mode {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "windowed" => Some(Self::Windowed),
            "borderless" => Some(Self::Borderless),
            "fullscreen" => Some(Self::Fullscreen),
            _ => None,
        }
    }

    fn from_request(value: u32) -> Option<Self> {
        [Self::Windowed, Self::Borderless, Self::Fullscreen]
            .into_iter()
            .find(|m| *m as u32 == value)
    }

    fn toggled(self, configured: Self) -> Self {
        if self != Self::Windowed {
            Self::Windowed
        } else if configured == Self::Fullscreen {
            Self::Fullscreen
        } else {
            Self::Borderless
        }
    }
}

fn configured() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        // A shader warm belongs to the launcher's progress window.
        if std::env::var("LARP_WARM_ONLY").ok().as_deref() == Some("1") {
            return Mode::Windowed;
        }
        let value = std::env::var("LARP_WINDOW_MODE").unwrap_or_default();
        Mode::parse(&value).unwrap_or_else(|| {
            tracing::warn!(%value, "LARP_WINDOW_MODE is unknown; using windowed");
            Mode::Windowed
        })
    })
}

pub(super) fn fullscreen() -> bool {
    FULLSCREEN.load(Ordering::Acquire)
}

pub(super) struct State {
    mode: Mode,
    pending: Option<Mode>,
    pub(super) fullscreen: bool,
    pub(super) resize: bool,
}

impl State {
    pub(super) fn new() -> Self {
        REQUESTED.store(configured() as u32, Ordering::Release);
        Self {
            mode: Mode::Windowed,
            pending: None,
            fullscreen: false,
            resize: false,
        }
    }
}

pub(super) fn toggle() {
    let mode = Mode::from_request(CURRENT.load(Ordering::Acquire))
        .unwrap_or(Mode::Windowed)
        .toggled(configured());
    REQUESTED.store(mode as u32, Ordering::Release);
}

pub(super) fn window_message(hwnd: HWND, message: u32, wparam: usize) -> Option<isize> {
    (message == STYLE_MESSAGE && hwnd.0 as usize == SHOWN_IN.load(Ordering::Acquire)).then(|| {
        let applied = super::set_borderless(hwnd, wparam != 0);
        STYLE_RESULT.store(applied as u32, Ordering::Release);
        applied as isize
    })
}

fn queue_style(hwnd: HWND, borderless: bool) -> bool {
    STYLE_RESULT.store(NONE, Ordering::Release);
    // Never block a renderer that the title's window thread may be waiting
    // for. Presents remain paused until the owner acknowledges the message.
    unsafe { PostMessageW(Some(hwnd), STYLE_MESSAGE, WPARAM(borderless as usize), LPARAM(0)) }.is_ok()
}

fn query(chain: &IDXGISwapChain3) -> windows::core::Result<bool> {
    let mut on = windows::core::BOOL(0);
    // SAFETY: a live chain and a stack result that outlives the call.
    unsafe { chain.GetFullscreenState(Some(&mut on), None)? };
    Ok(on.as_bool())
}

impl Presenter {
    fn remember_fullscreen(&mut self, on: bool) {
        self.display.resize |= self.display.fullscreen != on;
        self.display.fullscreen = on;
        FULLSCREEN.store(on, Ordering::Release);
    }

    fn change_fullscreen(&mut self, on: bool) -> windows::core::Result<()> {
        // Flip-model chains require ResizeBuffers after either transition,
        // even if width and height stay the same. Preserve creation flags.
        self.display.resize = true;
        let changed = unsafe { self.swap_chain.SetFullscreenState(on, None) };
        let actual = query(&self.swap_chain);
        // If querying fails after a transition, omit ALLOW_TEARING until a
        // later query establishes the state; it is invalid in fullscreen.
        self.remember_fullscreen(actual.as_ref().copied().unwrap_or(true));
        changed?;
        if actual? != on {
            return Err(windows::core::Error::from_hresult(DXGI_ERROR_NOT_CURRENTLY_AVAILABLE));
        }
        Ok(())
    }

    pub(super) fn fallback_borderless(&mut self) -> bool {
        if let Err(e) = self.change_fullscreen(false) {
            self.display.mode = if self.display.fullscreen {
                Mode::Fullscreen
            } else {
                Mode::Borderless
            };
            CURRENT.store(self.display.mode as u32, Ordering::Release);
            tracing::warn!(error = %e, "display mode: could not leave fullscreen; waiting for a safe resize");
            return false;
        }
        // Fullscreen is entered only after the owner has made the window
        // borderless. DXGI returns to that style when fullscreen is left.
        self.display.mode = Mode::Borderless;
        CURRENT.store(self.display.mode as u32, Ordering::Release);
        tracing::warn!("display mode: fullscreen unavailable; using borderless presentation");
        true
    }

    pub(super) fn update_display_mode(&mut self) -> bool {
        if let Some(wanted) = self.display.pending {
            let result = STYLE_RESULT.swap(NONE, Ordering::AcqRel);
            if result == NONE {
                return false;
            }
            self.display.pending = None;
            if result == 0 {
                tracing::warn!(retained = ?self.display.mode, "display mode: window style could not be changed");
                return true;
            }
            self.finish_display_mode(wanted);
            return true;
        }
        let request = Mode::from_request(REQUESTED.swap(NONE, Ordering::AcqRel));
        let actual = query(&self.swap_chain).unwrap_or(self.display.fullscreen);
        let changed = actual != self.display.fullscreen;
        if !changed && request.is_none_or(|m| m == self.display.mode) {
            return true;
        }
        // No queued copy or generated present may still use the old buffers
        // while DXGI or the owner thread changes the display state.
        settle_now(WHY_SYNC);
        crate::dlssfg::before_resize();
        self.remember_fullscreen(actual);
        if changed {
            // Every fullscreen entry started from a borderless window.
            self.display.mode = if actual { Mode::Fullscreen } else { Mode::Borderless };
            CURRENT.store(self.display.mode as u32, Ordering::Release);
        }
        let wanted = request.unwrap_or(if actual { Mode::Fullscreen } else { Mode::Borderless });
        if changed && request.is_none() {
            tracing::info!(
                fullscreen = actual,
                "display mode: Windows changed the swap chain's fullscreen state"
            );
        }
        if actual && wanted != Mode::Fullscreen {
            if let Err(e) = self.change_fullscreen(false) {
                self.display.mode = if self.display.fullscreen {
                    Mode::Fullscreen
                } else {
                    Mode::Borderless
                };
                CURRENT.store(self.display.mode as u32, Ordering::Release);
                tracing::warn!(error = %e, "display mode: leaving fullscreen failed; keeping its current state");
                return true;
            }
            self.display.mode = Mode::Borderless;
            CURRENT.store(self.display.mode as u32, Ordering::Release);
        }
        if !queue_style(self.hwnd, wanted != Mode::Windowed) {
            tracing::warn!(retained = ?self.display.mode, "display mode: window thread could not be reached");
            return true;
        }
        self.display.pending = Some(wanted);
        false
    }

    fn finish_display_mode(&mut self, wanted: Mode) {
        self.display.mode = if wanted == Mode::Windowed {
            Mode::Windowed
        } else {
            Mode::Borderless
        };
        CURRENT.store(self.display.mode as u32, Ordering::Release);
        if wanted == Mode::Fullscreen && !self.display.fullscreen {
            if let Err(e) = self.change_fullscreen(true) {
                tracing::warn!(error = %e, "display mode: Windows refused fullscreen presentation");
                let _ = self.fallback_borderless();
                return;
            }
            // D3D12's DXGI fullscreen state uses Windows fullscreen
            // optimisations; it does not promise legacy exclusive ownership.
            tracing::info!("display mode: DXGI fullscreen presentation enabled (Windows fullscreen optimisations)");
        }
        self.display.mode = wanted;
        CURRENT.store(wanted as u32, Ordering::Release);
        tracing::info!(mode = ?wanted, "display mode: applied");
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        // DXGI requires a windowed chain before its final release.
        if self.display.fullscreen {
            let _ = unsafe { self.swap_chain.SetFullscreenState(false, None) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Mode;

    #[test]
    fn launch_modes_are_explicit_and_invalid_values_are_rejected() {
        assert_eq!(Mode::parse(""), Some(Mode::Windowed));
        assert_eq!(Mode::parse("windowed"), Some(Mode::Windowed));
        assert_eq!(Mode::parse(" Borderless "), Some(Mode::Borderless));
        assert_eq!(Mode::parse("FULLSCREEN"), Some(Mode::Fullscreen));
        assert_eq!(Mode::parse("on"), None);
        assert_eq!(Mode::parse("exclusive"), None);
        assert_eq!(Mode::from_request(super::NONE), None);
    }

    #[test]
    fn alt_enter_leaves_fullscreen_and_restores_the_launch_preference() {
        assert_eq!(Mode::Fullscreen.toggled(Mode::Fullscreen), Mode::Windowed);
        assert_eq!(Mode::Windowed.toggled(Mode::Fullscreen), Mode::Fullscreen);
        assert_eq!(Mode::Borderless.toggled(Mode::Fullscreen), Mode::Windowed);
        assert_eq!(Mode::Windowed.toggled(Mode::Windowed), Mode::Borderless);
        assert_eq!(Mode::Windowed.toggled(Mode::Borderless), Mode::Borderless);
        assert_eq!(Mode::Borderless.toggled(Mode::Borderless), Mode::Windowed);
    }
}
