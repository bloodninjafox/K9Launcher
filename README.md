# K9Launcher

K9Launcher runs an Xbox Series title on Windows through a DirectX 12 compatibility engine. Open **K9Launcher.exe** to choose your display, graphics and controls before playing. Press **F9** in game to see native FPS, frame times and memory use.

**Build `16f1e925` · December 24, 2026 · Windows x64 · Experimental**

[**Windows x64 portable ZIP**](https://github.com/bloodninjafox/K9Launcher/releases/download/build-16f1e925/K9Launcher-16f1e925-portable.zip) · [Optional XeSS ZIP](https://github.com/bloodninjafox/K9Launcher/releases/download/build-16f1e925/K9Launcher-16f1e925-XeSS.zip) · [Source ZIP](https://github.com/bloodninjafox/K9Launcher/releases/download/build-16f1e925/K9Launcher-16f1e925-source.zip) · [SHA-256 checksums](https://github.com/bloodninjafox/K9Launcher/releases/download/build-16f1e925/SHA256SUMS.txt)

[**Setup guide**](#setup-guide) · [Download from GTAHub](https://git.gtahub.st/stitch_tha_k9_420/K9Launcher/releases/tag/build-16f1e925) · [Release notes](releases/16f1e925.md) · [Changelog](CHANGELOG.md) · [Build from source](engine/README.md)

> **Bring your own game files.** Choose the complete folder containing `game_scarlett_master.exe`. The downloads contain no game executable, assets, saves or personal settings.

**This release focuses on frame pacing, memory use and reflections.** The new **VIDEO MEMORY** tab lets you adjust the budget and leave headroom for other apps. **SCREEN** now includes VSync. [See what changed](#what-changed-in-16f1e925).

**New installs start at native 1440p with DLAA and frame generation off.** Existing profiles keep their settings, even when you extract the update to a new folder.

## Setup guide

### 1. Install or update

1. Use **Windows 10 or 11 x64** with a DirectX 12 graphics driver. The native DLAA setup below requires a compatible NVIDIA RTX GPU. See [Requirements](#requirements) for CPU and GPU details.
2. Download the **Windows x64 portable ZIP** from [GitHub](https://github.com/bloodninjafox/K9Launcher/releases/tag/build-16f1e925) or [GTAHub](https://git.gtahub.st/stitch_tha_k9_420/K9Launcher/releases/tag/build-16f1e925). Choose `K9Launcher-16f1e925-portable.zip` under the release downloads. The source archives are for developers.
3. Extract the entire ZIP into a writable folder such as `C:\Games\K9Launcher`. Keep `K9Launcher.exe`, `darner.exe`, `shared-scratch.dll`, the other DLLs and the `D3D12`, `nvidia-sdk` and `shader-replace` folders together. Leave the game files in their original location.
4. Open **K9Launcher.exe**. To see settings on every launch, point your desktop shortcut to that file. In **GAME → Browse**, select `game_scarlett_master.exe` in your complete game folder.
5. Connect a controller or enable **CONTROLS → Mouse and keyboard**. In the game, **Enter** maps to **A** and **Backspace** maps to **B**. See [Controls](#controls) for the full layout.

**Upgrading?** Close the game and launcher, extract to a fresh folder and point your shortcut at the new `K9Launcher.exe`. Keep the previous folder until you have checked the update. Your saved settings stay in place. If you use [Apex](APEX.md), update the matching engine in the `anr` folder as well.

### 2. Check the native 1440p defaults

This setup keeps hardware ray tracing and full texture detail. **DLAA** renders at 2560 × 1440 and applies anti-aliasing at that resolution. The portable ZIP includes the required NVIDIA components. You can leave Apex, XeSS and Frame Warp uninstalled.

**First launch on RTX** — Check the settings below. No preset import is needed. If your card does not support DLAA, choose **Upscaler → Off** or install the optional XeSS package and select a compatible mode.

**Existing profile** — To use the same setup, take a screenshot of your current settings and apply the rows in order. Leave your other preferences alone. The **Restore Defaults** button resets unrelated choices and uses the older general settings.

| Tab | Settings |
| --- | --- |
| **PICTURE** | **Console** → Xbox Series X · **Output** → 1440 · **Upscaler** → DLAA · **Sharpen** → Off · **Frame rate** → 60 fps · **Motion blur** → On |
| **FRAMES** | **Frame generation** → Off · **Reflex 2 Frame Warp** → Off · **Reflex** → Off · **Performance panel** → On |
| **LIGHT** | **Ray tracing** → Hardware · **DLSS Ray Reconstruction** → Off |
| **DETAIL** | **Texture detail** → Full |
| **SCREEN** | **Display mode** → Borderless window · **VSync** → Off |
| **ENGINE** | **Async compute** → On · **RAM cache** → On · **Targeted GPU barriers** → On |

Choose **1440** in Output. **1080 to 1440** uses a smaller input image. The **60 fps** setting is a ceiling, and the **Frame generator** selection has no effect while generation is off. If Frame Warp is grayed out with Reflex off, it is inactive. Leave the other options unchanged.

### 3. Start the game and check the result

1. Return to **HOME**. Check for **Series X**, **DLSS DLAA**, **1440**, **FG OFF** and **HW RT**. Press **Play** and let shader preparation finish. A new driver or engine build can require another warm-up.
2. Enter gameplay and press **F9** to show the performance panel if it is hidden. **Last upscale** should show **2560 × 1440 → 2560 × 1440**. A smaller first number means the scene is being enlarged.
3. Travel the same stretch twice. Compare **Native FPS** and the frame-time graph on the second pass. A 30 FPS frame takes about **33.3 ms**. Check how often the graph crosses that line and whether the **50 ms+** counter rises during play. Loading can leave spikes on the graph.

**What to expect.** This profile was measured on build `e708c46a`. On an RTX 5070 Ti with 32 GB of system RAM, two short warm runs on the same shoreline route averaged **33.97 and 36.39 native FPS**. The slowest five-second interval averaged **31.53 FPS**. Neither run had a frame over 50 ms during the measured gameplay intervals. Loading, other scenes and other PCs can behave differently.

### 4. Adjust for your PC or switch back

- **Need more GPU headroom?** Keep Output at 1440 and switch Upscaler to **Quality**. This renders fewer pixels and can soften distant detail. For Intel XeSS, extract the [optional XeSS ZIP](https://github.com/bloodninjafox/K9Launcher/releases/download/build-16f1e925/K9Launcher-16f1e925-XeSS.zip) into the same parent directory, merge the matching folders and check for `libxess.dll` beside `darner.exe`. Reopen K9Launcher.
- **Controls feel delayed?** Try **Reflex On** or **Boost** and compare the same route. The recommended Off setting favors frame pacing on the tested PC.
- **Textures flash or objects disappear?** Turn **ENGINE → Targeted GPU barriers** off, restart and compare the same view. This option is experimental.
- **Going back to your previous setup?** Restore the values from your screenshots. Enable Reflex before Frame Warp if you use it. Set frame generation last. Reopen the game after changes. **Restore Defaults** resets other preferences too.

For optional graphics features, see [Included and optional components](#included-and-optional-components). For startup problems, see [Settings and troubleshooting](#settings-and-troubleshooting).

## What changed in 16f1e925

| Area | What changes during play |
| --- | --- |
| Loading | The engine reuses compatible shader translations across launcher updates. It prepares previously used pipelines first, then up to 128 additional variants for object fades. |
| Memory | Finished command lists let go of idle buffers sooner. If available system RAM drops below 6 GiB, a background worker asks Windows to trim empty pages. It stops at 8 GiB and leaves frequently reused blocks alone. |
| Streaming | Eligible frame data can reach the GPU without an extra CPU copy. Shared or changing data keeps the staging path. Texture upgrades keep the last complete version available while new data arrives. |
| Rendering | Readbacks wait for earlier GPU writes. A shader correction handles inactive pixels at triangle edges. Reflection changes address bright highlights, shadow history and transitions on rough surfaces. |

**Tuning the new controls**

- For tearing, try **SCREEN → VSync → On**. **Half refresh** targets half the display rate, which is 30 FPS on a 60 Hz screen. Frame generation can affect this behavior.
- Under **VIDEO MEMORY**, start with the automatic budget. Increase **VRAM headroom** if other applications compete for memory. A tighter budget can make textures reload more often.
- After updating, let the first shader preparation finish. The translator changed in this build. Future updates can reuse matching translations when the shader code, settings and hardware are compatible.

## Choosing a graphics setup

| Goal | Start here |
| --- | --- |
| A sharp image at your display resolution | Select **This monitor** and **DLAA** on RTX, or **XeSS Native** on compatible hardware. |
| More rendered frames | Start with **Quality**. Try **Balanced** or **Performance** if the GPU is still the limit. Lowering output resolution also reduces the work per frame. |
| Smoother motion | Choose **FRAMES** and enable frame generation on supported hardware. Check the rendered FPS separately with frame generation off. |
| Lower input delay | Try **Reflex** on a supported NVIDIA card. For the experimental Frame Warp path, see the requirements below. |
| Comparing lighting | Enable hardware ray tracing and DLSS, then try **DLSS Ray Reconstruction**. Restart after changing it and compare the same view. |

**This monitor** uses the largest supported output that fits the display holding the launcher when you press Play. Move the launcher to the display you want before starting. **Fast CPU cores** lets you prioritize the game's demanding work on performance cores on supported hybrid processors.

### Included and optional components

The portable build includes DirectX 12 and Visual C++ runtime components, NVIDIA Streamline, DLSS Super Resolution, Frame Generation and Ray Reconstruction. Hardware and driver support still determine which options work.

- **Apex ANR (beta)** is optional. It requires its own matching engine, proxy and model files in the `anr` folder. See the [Apex setup guide](APEX.md). For the standard portable installation, use DLSS, FSR or frame generation Off.
- **Reflex 2 Frame Warp** is experimental. It needs a compatible NVIDIA runtime in the `reflex2` folder next to `darner.exe` (`reflex2\nvngx_latewarp.dll`). Select DLSS, set Reflex to **On** or **Boost**, and turn frame generation **Off**. Without that runtime the launcher skips Frame Warp. Regular Reflex can still be used.

## Requirements

- Windows 10 or 11, 64-bit, with an x86-64-v3 compatible CPU supporting AVX2, FMA and BMI2.
- A DirectX 12 GPU and a current driver. DLSS requires a compatible NVIDIA RTX GPU. DLSS Frame Generation requires an RTX 40 series or newer. AMD GPU coverage is more limited.
- Your own complete game folder, space for shader caches and sufficient system and video memory for the resolution you choose.

## Controls

**Anytime**

| Key | What it does |
| --- | --- |
| Click the game picture | Capture the mouse |
| **F11** or the Windows key | Free the mouse, and press again to capture it. Use F11 when the Windows key doesn't reach the game, for example over Parsec. |
| Alt+Tab | Free the mouse and switch windows |
| F10 | Open or close the settings menu over the game |
| F9 | Show or hide native FPS, frame timing, RAM and VRAM usage |

In **K9 SETTINGS**, use Up and Down to move, Left and Right to adjust, Enter to select and Esc to go back. Tab or Page Up and Page Down switch pages. While the menu is open, the game gets no input.

**Playing with mouse and keyboard** (turn on **Mouse and keyboard** in the launcher's CONTROLS tab)

| Mouse or key | Controller button |
| --- | --- |
| Mouse | Right stick (look) |
| W A S D | Left stick (move) |
| Left click, or X | Right trigger |
| Right click, or Z | Left trigger |
| Shift or Enter | A |
| Space | X |
| R or Backspace | B |
| F | Y |
| Tab, or mouse button 4 | Left bumper |
| Q, or mouse button 5 | Right bumper |
| C | Left stick click |
| Ctrl, or middle click | Right stick click |
| Arrow keys, or 1 2 3 4 | D-pad up, down, left, right |
| E | D-pad right |
| Mouse wheel up / down | D-pad left / right in play. Zoom in / out (right / left trigger) on the map and other paused screens |
| Esc, P or M | Menu |
| V | View |

On-screen prompts show these keys instead of Xbox buttons. A controller works too.

## Settings and troubleshooting

Launcher preferences and logs live in `%LOCALAPPDATA%\revictory`. The most recent run is recorded in `%LOCALAPPDATA%\revictory\logs\launcher-output.txt`. Save a copy before starting the game again.

| Symptom | What to try |
| --- | --- |
| The launcher opens but the game does not | Check the executable selected in **GAME**. Extract a fresh portable ZIP and verify that the **D3D12**, **nvidia-sdk** and **shader-replace** folders are beside `darner.exe`. |
| The game pauses on first launch | Allow shader preparation to finish. Entering the world can also hitch while rendering resources load. |
| Textures flash or disappear | Disable **Targeted GPU barriers** in **ENGINE** and restart. Compare the same scene. |
| Reflections, glass or lighting look wrong | Disable **DLSS Ray Reconstruction** under **LIGHT** and compare. If you use optional add-ons, check the same scene with them disabled. |
| Frame Warp is unavailable | Check the separate runtime, select DLSS, enable Reflex and disable frame generation. |
| Apex reports a missing file or mismatched engine | Select DLSS or disable frame generation, then [update the isolated Apex copy](APEX.md). |
| The RAM figure looks higher than the game process | **System RAM used** covers Windows and all running apps. The VRAM figure uses a separate GPU budget. |
| A graphics change pauses the game | Some in-game settings rebuild the renderer. Wait for the picture to return before changing another setting. |

This is an experimental build. Scene complexity, streaming and ray tracing can still cause stutters, and some foliage and lighting effects may render incorrectly. A steady 30 FPS is not guaranteed.

When [reporting an issue](https://git.gtahub.st/stitch_tha_k9_420/K9Launcher/issues), include the build ID, GPU, driver, resolution, upscaler, frame generation state and steps to reproduce it. Remove private paths from logs and keep game files and saves out of reports.

## Source and release history

The [settings launcher](launcher) starts the [DirectX 12 engine](engine). The [Goose helper](shared-scratch) supplies reusable shader memory. Build IDs are the first eight characters of the engine executable’s SHA-256 hash. The checksum file covers the downloadable archives.

See the [changelog](CHANGELOG.md) for older builds. Download releases from [GitHub](https://github.com/bloodninjafox/K9Launcher/releases) or [GTAHub](https://git.gtahub.st/stitch_tha_k9_420/K9Launcher/releases).

## Credits and license

See the [renderer contributions](engine/NOTICE-RENDERER.md), [streaming changes](engine/NOTICE-STREAMING.md) and [water fixes](engine/NOTICE-WATER.md) for upstream changes adapted to K9Launcher.

- [VIctory](https://github.com/Marvisak/VIctory) by Marvisak and its contributors is the base of the engine.
- [CNF-Larp](https://git.gtahub.st/recklessfish/CNF-Larp) is the fork this engine continues from. It credits [XCL](https://github.com/ivall/xcl) as a behavior reference.
- Pipeline and ray-tracing fixes ported from gamingwithhomie's larp fork (#1277, #1202).
- Additional fixes and references come from the following projects.
  - larpcity's larp.
  - VictoryX.
  - [POLSKAGUROM](https://github.com/polackangry/POLSKAGUROM) (Gimzzy Larp 2.0).
  - GIMZZY's larp v4.0.4, including the paused-state addresses behind the map zoom, from Darner's mouse hook.
  - [VIctoryLarp2077](https://git.gtahub.st/DeV2047/VIctoryLarp2077), including larpcity's NVIDIA static-sampler order fix.
  - Whiplash (clears in groups of 16, save loading).
  - [Freeport](https://github.com/rreeshant-dot/freeport) (smart barriers, ray-query guards, the DirectStorage RAM cache).
  - [Darner](https://git.gtahub.st/TrustNo1/Darner) for the adaptive reflections approach.
  - [larpcity](https://git.gtahub.st/github/git.larpcity.xyz--larpcity--larp) for work on GPU memory, ray tracing and submission timing.
- [ReVIctory](https://github.com/ReTerryDavis/ReVIctory) was the base of earlier K9Launcher builds, and [Leila](https://github.com/tshadofr/Leila) the engine the launcher's menu was first made for.
- The memory helper uses [Goose](https://aardappel.github.io/goose/). Its runtime license is in `licenses/Goose-LICENSE.txt` in the portable ZIP.
- The optional Intel XeSS package carries the Intel Simplified Software License. See the two Intel notices in its `licenses` folder.
- NVIDIA Streamline, DLSS and Reflex are NVIDIA's and keep their own licenses (in the zip's `licenses` and `nvidia-sdk` folders).

Source is GPL-3.0-or-later. See [LICENSE](LICENSE). K9Launcher is not affiliated with the game's developer or publisher, Microsoft or NVIDIA.
