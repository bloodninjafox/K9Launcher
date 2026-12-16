# K9Launcher engine

For installation, controls and troubleshooting, see the [player guide](../README.md). The [changelog](../CHANGELOG.md) lists the changes in each release.

## Build on Windows x64

Use Rust 1.98.1 with the MSVC target, Visual Studio C++17 build tools and the Windows SDK with `dxc.exe`. Set `DXC` to a compiler path if needed. The launcher uses the Windows SDK 10.0.26100.0 resource compiler for the paw icon when available. The distributed engine targets x86-64-v3 CPUs.

Run these commands in PowerShell from the repository root.

```powershell
Push-Location engine
try {
    $oldFlags = $env:RUSTFLAGS
    $env:RUSTFLAGS = '-C target-cpu=x86-64-v3'
    cargo build --locked --profile dist -p larp
} finally {
    $env:RUSTFLAGS = $oldFlags
    Pop-Location
}
cargo +1.98.1 build --locked --release --manifest-path launcher/Cargo.toml --bin K9Launcher
```

Start with the matching portable release in a fresh folder for the redistributable runtimes. Copy `engine\target\dist\larp.exe` as `darner.exe` and `launcher\target\release\K9Launcher.exe` as `K9Launcher.exe`. Copy the contents of `engine\target\shader-replace` into `shader-replace`. If you set `CARGO_TARGET_DIR`, look there for the executables. The replacement shader build always writes to `engine\target\shader-replace`.

## Shader sources and memory helper

The [replacement shader guide](shaders/replace/README.md) describes the HLSL bindings. The engine embeds bytecode for exact shader comparison and optional GPU paths. Keep the tracked DXIL files byte-identical. The five ray-generation variants in `shaders/ser` have matching HLSL sources. Their reference compute shaders and the water reference come from `shaders/replace`. Water graph source is in `shaders/graphs`. The opacity micromap probe is under `crates/larp-gpu/src/rt`. The work graphs are opt-in and the micromap probe uses isolated geometry.

To rebuild the optional memory helper, put Goose v2026.6 for Windows x64 on PATH. From the repository root, run `.\shared-scratch\build.ps1`. Copy the resulting `shared-scratch.dll` beside `darner.exe`. The portable ZIP already contains this DLL.

## Credits

- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and its
  contributors is the base of everything here. Licensed GPL-3.0-or-later; so
  is this fork.
- **[XCL](https://github.com/ivall/xcl)** by ivall and its contributors
  (GPL-2.0-only) was used as a reference for how the same title behaves under
  another layer. Fixes inspired by it were written anew in VIctory's code.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
