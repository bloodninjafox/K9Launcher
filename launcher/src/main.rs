#![windows_subsystem = "windows"]

mod launcher;

fn main() {
    if let Err(err) = launcher::run() {
        let _ = std::fs::write(
            std::env::temp_dir().join("k9launcher-menu-error.txt"),
            format!("{err:#}\r\n"),
        );
        std::process::exit(1);
    }
}
