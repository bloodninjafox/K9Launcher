# K9Launcher df3b3fde

**December 15, 2026 · Windows x64 · Experimental release**

This update adds three display modes, Intel XeSS and DLSS Ray Reconstruction. It also changes how the engine loads textures and submits draws as you move between areas.

**[Download the portable ZIP](https://git.gtahub.st/stitch_tha_k9_420/K9Launcher/releases/download/build-df3b3fde/K9Launcher-df3b3fde-portable.zip)** · [Optional XeSS ZIP](https://git.gtahub.st/stitch_tha_k9_420/K9Launcher/releases/download/build-df3b3fde/K9Launcher-df3b3fde-XeSS.zip) · [Source ZIP](https://git.gtahub.st/stitch_tha_k9_420/K9Launcher/releases/download/build-df3b3fde/K9Launcher-df3b3fde-source.zip) · [SHA-256 checksums](https://git.gtahub.st/stitch_tha_k9_420/K9Launcher/releases/download/build-df3b3fde/SHA256SUMS.txt)

## Upgrade or install

1. Extract the whole portable ZIP into a fresh folder. Ten replacement shaders changed without changing filenames, so copying only the executables will leave older shaders in use.
2. Open **K9Launcher.exe**. In **GAME**, select **Browse** and choose `game_scarlett_master.exe` from your own complete game folder. The download includes no game files.
3. Check **PICTURE** and **SCREEN**, then press **Play**. Shader preparation can take several minutes on the first launch. Existing settings carry over from `%LOCALAPPDATA%\revictory`.

**Using Intel XeSS?** Download the [Optional XeSS ZIP](https://git.gtahub.st/stitch_tha_k9_420/K9Launcher/releases/download/build-df3b3fde/K9Launcher-df3b3fde-XeSS.zip) as well. Extract both ZIPs into the same parent directory and merge the matching folders. Check that `libxess.dll` sits beside `darner.exe`, then reopen K9Launcher. DLSS and DLAA work with the main portable download alone.

## New controls

- **SCREEN → Display mode** offers Windowed, Borderless window and Fullscreen. If Windows cannot enter fullscreen, the game uses borderless mode. Your chosen rendering resolution stays the same.
- **PICTURE → Upscaler** adds optional Intel XeSS modes from Native through Ultra Performance alongside DLSS and DLAA.
- **LIGHT → DLSS Ray Reconstruction** uses the game's **Reflections** setting to adjust reflection quality. It requires DLSS and hardware ray tracing. The portable ZIP includes the Ray Reconstruction runtime.
- **FRAMES → Reflex 2 Frame Warp** can use late camera input to adjust the scene while keeping the HUD in place. This experiment requires the separate NVIDIA Frame Warp runtime, DLSS, Reflex On or Boost and frame generation Off. The runtime is not bundled.
- **ENGINE → Targeted GPU barriers** lets the engine limit some waits to the buffers being copied. Turn this experimental option off and restart if textures flash or disappear.

## Rendering and stability

- Corrected how the engine reads texture data at uneven byte offsets and handles empty buffer views. Texture copies now retain their resources until the GPU finishes.
- Adjusted pipeline preparation during world loading to reduce missed draws. Fixed ordering between GPU queues and improved how the engine reclaims unused descriptor slots.
- The engine checks the GPU's descriptor limit and reports the difference between reserved space and actual use. A large reservation alone no longer triggers an overflow warning. Rejected writes still produce a warning.
- Updated memory tracking for dedicated and shared GPU memory. Removed two unnecessary GPU transitions when Frame Warp is active.

## Known limitations

Performance varies by scene, especially with ray tracing and high output resolutions. Stable 30 FPS is not guaranteed. Lighting, reflections and foliage can still show artifacts. If reflections look wrong, try switching off Ray Reconstruction first. Frame Warp and the optional RenoDX add-on require separate components.

Engine `df3b3fde` · Settings launcher `7569e06c` · [Previous release](https://git.gtahub.st/stitch_tha_k9_420/K9Launcher/releases/tag/build-1498663c)
