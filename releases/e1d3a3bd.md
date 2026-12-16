# K9Launcher e1d3a3bd (December 6, 2026)

Engine `darner.exe` e1d3a3bd45b12d0d, launcher `K9Launcher.exe` 8d5ac32700bd3d6e, `k9cursor.dll` bccff6e41a46f68c (first 16 hex digits of each file's SHA-256).

This build replaces the ReVIctory-based engine of builds 7d77e2f9 and 45209b07 with a new engine, a fork of CNF-Larp, and a new native launcher. The old source is still in this repository's history, under the tags `build-7d77e2f9` and `build-45209b07`.

## New

- **Freezes fixed on Intel processors.** The game's AMD-only instructions (`clzero`, `monitorx`/`mwaitx`, `rdpru`) are rewritten in place, so they no longer trap on every use.
- **Hang fixed under load.** Threads waiting on the descriptor table no longer spin on the performance cores and starve the game thread they wait for. Waits now go in steps, over 1,024 locks.
- **Hybrid processors.** Game and frame threads run on the performance cores. Low-priority game threads may use every core. The NVIDIA driver's background shader compiler is moved to the efficiency cores.
- **DLSS and frame generation.** DLSS Super Resolution (Quality to Ultra Performance, and DLAA) with a DLSS model chosen for each mode. DLSS Frame Generation 2x–4x through NVIDIA Streamline, with Reflex.
- **No NVIDIA Profile Inspector steps.** The engine writes the driver's shader heap setting itself.
- **Mouse and keyboard.** Raw mouse look, keyboard prompts, and capture that stays on in menus. The Windows key frees the pointer and captures it again.
- **Audio.** Rewritten XMA decoder, the console's Opus decoder and resampler, reverb convolution, and a fix for a hang when audio setup fails.
- **Build.** x86-64-v3 (AVX2) with whole-program optimization. Pipeline variants no longer stall a frame while they compile.
- **Diagnostics.** F9 performance panel, fps lines in the log, thread stacks logged when a frame stalls 1.5 s, and a sampling CPU profile.

## Known issues

- About 30 fps in the open world on a Core Ultra 9 285K: the game's own processor work is the limit. Frame generation 2x is recommended.
- Windows-key shortcuts are off while the game window is in front.
- More hitches while the NVIDIA driver recompiles shaders after a first start or a driver update.
