# K9Launcher changelog

Build IDs match the first eight characters of `darner.exe`’s SHA-256 hash. Older notes describe the controls and requirements of their own builds.

## [16f1e925](releases/16f1e925.md) · December 24, 2026

- Release completed command lists’ buffer references sooner and trim empty working-set pages only under RAM pressure.
- Use direct uploads for final frame ranges of at least 4 KiB when the mapping is unique and supported. Retain staging for other ranges.
- Order GPU writes before CPU readback and handle inactive pixel lanes in shader minimum and maximum reductions.
- Reuse compatible shader translations, skip known texture databases during automatic discovery and prepare a bounded set of extra object-fade pipelines.
- Improve temporal lighting history on compatible hardware, clamp overflowing reflections and preserve gradual transitions on rough materials.
- Add VSync, video memory and cache controls. Improve texture recovery, water reflections and pipeline retention since the previous public build.

## [6b928226](releases/6b928226.md) · December 16, 2026

- Start new profiles at native 1440p with DLAA, hardware ray tracing and full texture detail. Frame generation, Reflex, Frame Warp, Ray Reconstruction and the optional neural pass start off.
- Enable the F9 panel, borderless mode, async compute, the RAM cache and targeted GPU barriers on first launch.
- Carry the selected motion blur setting into the first game session. Existing profiles continue to use saved settings. See the [setup guide](README.md#setup-guide) to apply the same choices manually.

## [e708c46a](releases/e708c46a.md) · December 16, 2026

- Add the [native 1440p setup guide](README.md#setup-guide) for existing and new installations. It covers DLAA, frame pacing, F9 checks and how to restore previous settings.
- Composite the 4K interface into a 1440p output on supported display paths.
- Show native FPS, frame pacing, system RAM and GPU memory in the redesigned F9 panel.
- Reuse memory for shader decompression and reduce pressure during resource transfers.
- Add the optional Apex ANR frame generator and pre-interpolation processing for compatible NVIDIA DLSS-G configurations.
- Select hardware shader execution reordering for eligible ray workloads.

## [df3b3fde](releases/df3b3fde.md) · December 15, 2026

Added display modes, optional Intel XeSS, DLSS Ray Reconstruction, adaptive reflections and experimental Frame Warp support. Updated texture transfers and GPU resource tracking.

## [1498663c](releases/1498663c.md) · December 9, 2026

Added monitor-based output selection and DLAA. Improved reuse of ray-tracing structures.

## [579d08e1](https://git.gtahub.st/stitch_tha_k9_420/K9Launcher/releases/tag/build-579d08e1) · December 7, 2026

Fixed glass flicker and duplicate game startup.

## [e1d3a3bd](releases/e1d3a3bd.md) · December 6, 2026

Updated the launcher and compatibility engine.

## [45209b07](releases/45209b07.md) · December 4, 2026

Introduced the paw-print settings screen and settings-first startup.

## [7d77e2f9](releases/7d77e2f9.md) · December 4, 2026

First experimental Windows portable release.
