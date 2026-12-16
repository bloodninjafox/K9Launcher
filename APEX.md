# Optional Apex ANR frame generation

The standard [portable download](README.md) works without Apex. Leave frame generation off for native rendering. Apex needs compatible hardware and its own copy of the engine. Use these instructions for the **FG-V.B20 full package** layout.

1. Close the game and launcher. Extract the new K9Launcher portable ZIP into a fresh folder.
2. Create an `anr` folder beside `darner.exe`. Copy `darner.exe`, `shared-scratch.dll`, the `D3D12` folder and the `shader-replace` folder into `anr`. Keep `K9Launcher.exe` in the main folder.
3. From your own Apex FG-V.B20 full package, copy the contents of its `game` directory into `anr`. In that isolated copy, name the package’s `dxgi.dll` proxy `winmm.dll`. Keep the package’s notices and licenses. Leave the main folder and game files unchanged.
4. Check the paths below. In **PICTURE**, select DLAA or a DLSS mode. In **FRAMES**, select **Apex ANR (beta)** as the frame generator and start with **2×**. The engine accepts 2× through 4×. XeSS disables frame generation.
5. Launch through the main **K9Launcher.exe**. When updating K9Launcher, refresh both copies of the engine and its supporting files together.

```text
K9Launcher.exe
darner.exe
anr/
  darner.exe
  shared-scratch.dll
  D3D12/
  shader-replace/
  winmm.dll
  OptiScaler.ini
  OptiScaler/custom/Apex Neural Rendering FG/dlssg/
    nvngx_dlssg.dll
    nr_fg.ini
    kernels/pack.nrx
```

The list shows key files only. Keep the rest of the Apex package together. The launcher checks that both engines match and looks for the required proxy and model files. If the main folder has a ReShade profile, the launcher copies it into the Apex folder at launch.

To switch back, choose **DLSS** as the frame generator or set frame generation to **Off**. Use F9 to compare native FPS separately from generated frames. Apex frame generation and the optional RenoDX neural effect are different features.
