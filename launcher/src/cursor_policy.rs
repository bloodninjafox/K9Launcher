//! When the pointer is held in the middle of the game window.

/// The keys that free the pointer and capture it again: either Windows key,
/// and F11 for when the Windows key never arrives (a Parsec client keeps it
/// for its own PC). F5 to F10, Home and Insert are taken by the DLSS 5
/// add-on, the engine's panels and menu, ReShade and OptiScaler.
pub const TOGGLE_KEYS: [u32; 3] = [0x5B, 0x5C, 0x7A];

/// One of [`TOGGLE_KEYS`].
#[allow(dead_code)]
pub fn is_toggle_key(vk: u32) -> bool {
    TOGGLE_KEYS.contains(&vk)
}

/// `true` means the pointer stays captured. A click captures it; a toggle
/// key (`toggle`) lets it go when held and captures it when free.
/// The game's menus and Escape change nothing: only the toggle, or the
/// window losing the focus (the caller's), lets it go.
pub fn held_after(held: bool, click: bool, toggle: bool) -> bool {
    if toggle {
        !held
    } else if click {
        true
    } else {
        held
    }
}

#[cfg(test)]
mod tests {
    use super::{held_after, is_toggle_key};

    #[test]
    fn the_windows_keys_and_f11_toggle() {
        assert!(is_toggle_key(0x5B) && is_toggle_key(0x5C) && is_toggle_key(0x7A));
        for taken in [0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x24, 0x2D, 0x7B, b'W' as u32] {
            assert!(!is_toggle_key(taken), "{taken:#x}");
        }
    }

    #[test]
    fn a_click_captures_and_the_windows_key_toggles() {
        assert!(!held_after(false, false, false));
        assert!(held_after(false, true, false));
        assert!(held_after(true, false, false));
        assert!(held_after(true, true, false));
        assert!(!held_after(true, false, true));
        assert!(held_after(false, false, true));
    }
}
