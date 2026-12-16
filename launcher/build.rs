use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let assets = manifest.join("assets");
    let ico = assets.join("paw.ico");
    let rc = assets.join("paw.rc");
    let res = assets.join("paw.res");
    println!("cargo:rerun-if-changed={}", ico.display());
    println!("cargo:rerun-if-changed={}", rc.display());
    let rc_exe = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\rc.exe");
    if rc_exe.is_file() && ico.is_file() {
        let status = Command::new(&rc_exe)
            .arg("/nologo")
            .arg(format!("/fo{}", res.display()))
            .arg(&rc)
            .status()
            .expect("rc.exe could not be started");
        if !status.success() {
            panic!("rc.exe could not build the paw icon");
        }
        println!("cargo:rustc-link-arg-bin=K9Launcher={}", res.display());
    }
}
