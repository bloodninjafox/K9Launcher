//! Kerosene (github.com/ACDevkit/Kerosene, MIT), the story-mode menu that
//! runs on ViceHook, when the player has installed it themselves: before each
//! run its menu is put on F12, in the launcher's colours, and its other
//! hotkeys are moved off the keys K9 and the DLSS 5 add-on use. Nothing of
//! Kerosene's is shipped or started here; its files are only configured.
//!
//! Kerosene names the program it runs in `darner*.exe` a darner layer, so
//! under this engine its automatic keys are F6 (menu), F10, F9, F11 and F5,
//! every one taken by K9 (F9, F10, F11) or the add-on (F5, F6), and it keeps
//! F1, F2, F3, F7 and F8 for darner.

use std::path::{Path, PathBuf};

/// The theme's file in Kerosene's `themes` folder, and its picture.
const THEME_FILE: &str = "k9.ini";
const LOGO_FILE: &str = "k9\\logo.png";
const LOGO: &[u8] = include_bytes!("../../assets/kerosene-k9-logo.png");

/// Kerosene in the launcher's colours (`window.rs`: night, field, ink, rose,
/// orange, teal), in its theme format (`themes\README.txt` in its folder).
const THEME: &[&str] = &[
    "# K9: Kerosene in the K9 launcher's colours.",
    "# The K9 launcher writes this file every time it starts the game, so a change here is lost:",
    "# copy it under another name (and change name =) to make your own.",
    "name = K9",
    "base = Vice Violet",
    "",
    "accent  = #FF72A8",
    "accent2 = #FF9E5C",
    "",
    "banner_top    = #2A1E3A",
    "banner_bottom = #161022",
    "title_bar     = #171124F0",
    "breadcrumb    = #231736F0",
    "panel         = #161022E6",
    "row_stripe    = #FFFFFF0A",
    "description   = #1D172BF0",
    "footer        = #140D20F0",
    "scrollbar     = #2B1F3F",
    "text          = #FFF6EB",
    "text_selected = #181020",
    "text_dim      = #D0C2D6",
    "text_muted    = #B9A9C2",
    "text_shadow   = #00000090",
    "toggle_on     = #FF72A8",
    "toggle_off    = #8B7CA1",
    "toggle_track  = #2B1F3F",
    "badge_exp     = #FFC660",
    "badge_na      = #8B7CA1",
    "selection_color = #FF72A8",
    "",
    "# The launcher's crisp hairline frame, with a soft rose glow",
    "border_color = #FFFFFF44",
    "border_width = 1",
    "glow_color   = #FF72A838",
    "glow_size    = 14",
    "",
    "# The K9 paw in the banner, plain page titles like the launcher's, and no",
    "# Kerosene name: neither its site nor its version in the banner",
    "logo_image = k9\\logo.png",
    "logo_scale = 1.0",
    "page_title_images = 0",
    "show_site = 0",
    "show_version = 0",
];

/// The menu key the player asked for.
const MENU_KEY: (&str, &str) = ("menu_key", "F12");

/// Kerosene's other hotkeys and the key each gets when it has none it can
/// keep here.
const HOTKEYS: [(&str, &str); 4] =
    [("noclip_key", "F4"), ("first_person_key", "End"), ("ghost_key", "Delete"), ("clean_key", "Num -")];

/// Keys Kerosene takes (its key names) that nothing else has under this
/// engine: not K9's F9 to F11, the F10 menu's Page Up and Down, the add-on's
/// Home, F5 and F6, darner's F1 to F3, F7 and F8, nor the menu's F12.
const SPARE: [&str; 9] = ["F4", "End", "Delete", "Num -", "Num +", "Num *", "Num /", "Scroll Lock", "Pause"];

/// Kerosene's own folder (`Kerosene` beside `Kerosene.asi`) when it is where
/// the larp loader beside the engine finds it: a `mods` folder beside the
/// engine's folder (larp's layout, the engine's folder standing for `bin`) or
/// inside it.
pub(super) fn data_dir() -> Option<PathBuf> {
    let dir = super::choices::engine_path().parent()?.to_path_buf();
    let mut mods = vec![dir.join("mods")];
    if let Some(up) = dir.parent() {
        mods.push(up.join("mods"));
    }
    mods.into_iter().find(|m| m.join("Kerosene.asi").is_file()).map(|m| m.join("Kerosene"))
}

/// The theme, its picture and the settings, written into Kerosene's folder
/// `dir`. A file already as wanted is not written again.
pub(super) fn sync(dir: &Path) -> std::io::Result<()> {
    let themes = dir.join("themes");
    std::fs::create_dir_all(themes.join("k9"))?;
    write_if_changed(&themes.join(THEME_FILE), THEME.join("\r\n").as_bytes())?;
    write_if_changed(&themes.join(LOGO_FILE), LOGO)?;
    let ini = dir.join("settings.ini");
    // A read that fails for any reason other than a missing file writes
    // nothing, so Kerosene's other settings are never lost.
    let old = match std::fs::read_to_string(&ini) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    write_if_changed(&ini, settings_text(&old).as_bytes())
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if std::fs::read(path).is_ok_and(|have| have == bytes) {
        return Ok(());
    }
    std::fs::write(path, bytes)
}

/// Kerosene's settings `old` with the menu on F12, every other hotkey on a
/// key of its own that nothing else here has (a key the player picked is kept
/// when it is one), and, the first time only, the K9 theme picked (marked
/// `k9_theme = 1`; a theme picked in Kerosene after that is kept). Every other
/// line stays as it was, and the line endings are kept. Kerosene reads
/// `key = value` lines, spaces trimmed, the last of a key winning.
pub(super) fn settings_text(old: &str) -> String {
    let nl = if old.contains('\n') && !old.contains("\r\n") { "\n" } else { "\r\n" };
    let mut lines: Vec<String> = old.lines().map(str::to_owned).collect();
    let key_of = |line: &str| -> Option<String> {
        let t = line.trim();
        if t.is_empty() || t.starts_with(['#', ';', '[']) {
            return None;
        }
        t.split_once('=').map(|(k, _)| k.trim().to_owned())
    };
    let get = |lines: &[String], key: &str| -> Option<String> {
        lines
            .iter()
            .rev()
            .find(|l| key_of(l).as_deref() == Some(key))
            .and_then(|l| l.split_once('=').map(|(_, v)| v.trim().to_owned()))
    };
    let set = |lines: &mut Vec<String>, key: &str, value: &str| {
        let line = format!("{key} = {value}");
        let mut found = false;
        for l in lines.iter_mut().filter(|l| key_of(l).as_deref() == Some(key)) {
            *l = line.clone();
            found = true;
        }
        if !found {
            let at = lines.len() - lines.iter().rev().take_while(|l| l.trim().is_empty()).count();
            lines.insert(at, line);
        }
    };
    set(&mut lines, MENU_KEY.0, MENU_KEY.1);
    // A spare key the player picked is kept; two hotkeys never share one.
    let spare = |v: &str| SPARE.iter().find(|s| s.eq_ignore_ascii_case(v.trim())).copied();
    let mut used: Vec<&str> = Vec::new();
    let mut kept = [None; HOTKEYS.len()];
    for (i, (key, _)) in HOTKEYS.iter().enumerate() {
        if let Some(s) = get(&lines, key).as_deref().and_then(spare).filter(|s| !used.contains(s)) {
            kept[i] = Some(s);
            used.push(s);
        }
    }
    for (i, (key, ours)) in HOTKEYS.iter().enumerate() {
        let value = match kept[i] {
            Some(s) => s,
            None => {
                let s = std::iter::once(*ours).chain(SPARE).find(|s| !used.contains(s)).unwrap_or(ours);
                used.push(s);
                s
            }
        };
        set(&mut lines, key, value);
    }
    if get(&lines, "k9_theme").is_none() {
        set(&mut lines, "theme_file", THEME_FILE);
        // Kerosene starts in its Christmas theme once unless this is set.
        set(&mut lines, "holiday_2026", "1");
        set(&mut lines, "k9_theme", "1");
    }
    let mut text = lines.join(nl);
    text.push_str(nl);
    text
}

#[cfg(test)]
mod tests {
    use super::settings_text;

    fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
        text.lines().rev().find_map(|l| l.split_once('=').filter(|(k, _)| k.trim() == key).map(|(_, v)| v.trim()))
    }

    #[test]
    fn a_new_file_gets_f12_the_spare_keys_and_the_theme() {
        let text = settings_text("");
        assert_eq!(value(&text, "menu_key"), Some("F12"));
        assert_eq!(value(&text, "noclip_key"), Some("F4"));
        assert_eq!(value(&text, "first_person_key"), Some("End"));
        assert_eq!(value(&text, "ghost_key"), Some("Delete"));
        assert_eq!(value(&text, "clean_key"), Some("Num -"));
        assert_eq!(value(&text, "theme_file"), Some("k9.ini"));
        assert_eq!(value(&text, "holiday_2026"), Some("1"));
        assert!(text.ends_with("\r\n"));
    }

    #[test]
    fn keys_k9_uses_move_and_spare_picks_stay() {
        let old = "menu_key=F6\nnoclip_key=F11\nfirst_person_key=num +\nghost_key=F9\nclean_key=auto\nmenu_x=0.1\n";
        let text = settings_text(old);
        assert_eq!(value(&text, "menu_key"), Some("F12"));
        assert_eq!(value(&text, "noclip_key"), Some("F4"));
        assert_eq!(value(&text, "first_person_key"), Some("Num +"));
        assert_eq!(value(&text, "ghost_key"), Some("Delete"));
        assert_eq!(value(&text, "clean_key"), Some("Num -"));
        assert_eq!(value(&text, "menu_x"), Some("0.1"));
        assert!(!text.contains('\r'));
    }

    #[test]
    fn two_hotkeys_never_share_a_key() {
        let text = settings_text("noclip_key = End\nfirst_person_key = auto\n");
        assert_eq!(value(&text, "noclip_key"), Some("End"));
        assert_eq!(value(&text, "first_person_key"), Some("F4"));
        assert_eq!(value(&text, "ghost_key"), Some("Delete"));
        assert_eq!(value(&text, "clean_key"), Some("Num -"));
    }

    #[test]
    fn a_theme_picked_after_the_first_run_is_kept() {
        let once = settings_text("");
        let changed = once.replace("theme_file = k9.ini", "theme_file = midnight_gold.ini");
        let again = settings_text(&changed);
        assert_eq!(value(&again, "theme_file"), Some("midnight_gold.ini"));
        assert_eq!(settings_text(&again), again);
    }
}
