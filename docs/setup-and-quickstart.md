# Setup, Quick Start & Save Migration Guide

> **Important:** This repository contains **only** the open-source `scl.exe` compatibility layer (`GPL-3.0-or-later`). It contains **no** game files, assets, or proprietary SDK DLLs.

---

## 1. Prerequisites & Folder Layout

SCL runs only on **Windows 10/11 x64** with an **AMD Radeon RDNA 2 or newer card** (RX 6000, RX 7000, RX 9000). Older AMD cards are not supported.

To run the game, you need **two things**:
1. **Your unpacked game folder** containing `game_scarlett_master.exe`, the `.rpf` archives (`appdata0.rpf`, `common.rpf`, `levels.rpf`, etc.), and `data\ttdb\graphics\ttdb_graphics.ttpf` (`34,411,776` bytes).
2. **The full SCL runtime folder** (which includes `configure.cmd`, `series-s.cmd`, `series-x.cmd`, `options.ini`, `bin\fsr\`, `bin\shader-replace\`, and `bin\SDL3.dll`).

> [!WARNING]
> **Do not run `scl.exe` in an empty folder!**
> Downloading *only* `scl.exe` from GitHub Releases without the base SCL folder structure will fail immediately with:
> `Error: no replacement shaders: none of these folders exists: ...\shader-replace`
> Always extract the base SCL package first, then copy the enhanced `scl.exe` into `SCL\bin\scl.exe` (overwriting the existing file).

Expected `SCL\` folder layout:
```text
SCL\
├── configure.cmd
├── series-s.cmd
├── series-x.cmd
├── options.ini
├── controls.ini          (optional — see docs/controls.example.ini)
├── game-dir.txt          (created by configure.cmd)
├── mods\                 (optional — drop .dll / .asi trainers here)
└── bin\
    ├── scl.exe          <-- replace this with the Enhanced release binary
    ├── launch.ps1
    ├── SDL3.dll
    ├── fsr\
    └── shader-replace\
```

---

## 2. Step-by-Step First Launch

### Step 1 — Point SCL to your game folder
Double-click **`configure.cmd`** inside your `SCL\` folder and select your unpacked game directory (the folder containing `game_scarlett_master.exe`). This writes `game-dir.txt`.

### Step 2 — Laptop / Dual-GPU Users: Force the Dedicated AMD GPU
If your PC has both an integrated GPU and a dedicated AMD Radeon GPU, Windows may route `scl.exe` to the integrated GPU, causing **`exit -1073740791` (`WaterTarget`)** on startup:
1. Open **Windows Settings > System > Display > Graphics**.
2. Click **Add desktop app** and select `SCL\bin\scl.exe`.
3. Set GPU preference to **High Performance** (your dedicated Radeon GPU).

### Step 3 — Choose `series-s.cmd` or `series-x.cmd` by VRAM

| GPU VRAM | Recommended Launcher | Recommended `options.ini` | Recommended `F10` Menu Settings |
|---|---|---|---|
| **16–32 GB** (RX 7900 XTX/XT/GRE, RX 9070 XT, RX 7800 XT) | `series-x.cmd` | `stream_budget = default` | FSR Quality, Frame Gen 2x, Anti-Lag 2 On |
| **12 GB** (RX 6700 XT / 6750 XT, RX 7700 XT, RX 9060 XT 16 GB) | `series-s.cmd` *(or `series-x.cmd` w/ budget)* | `stream_budget = 3000` (if Series X) | FSR Quality or Balanced, Frame Gen 2x |
| **8–10 GB** (RX 6600 / 6600 XT / 6650 XT, RX 7600, RX 9060 XT 8 GB) | **`series-s.cmd`** | `stream_budget = 2500` (8 GB cards: auto ≈2500 if unset) | FSR Quality or Balanced, Frame Gen 2x, Texture Detail Default/-1 |
| **4–6 GB** (RX 6500 XT, RX 6400 — *tight!*) | **`series-s.cmd`** | `stream_budget = 1500` | FSR Performance, Texture Detail -2, close browsers/overlays |

> [!NOTE]
> **Do I always launch via `series-s.cmd` or `series-x.cmd`?**
> Yes! Do **not** double-click `scl.exe` directly — `series-s.cmd` and `series-x.cmd` set `SCL_CACHE_DIR`, `SCL_DATA_DIR`, and `SCL_FSR_PATH`. You can right-click `series-s.cmd` or `series-x.cmd` and click **Send to > Desktop (create shortcut)** for one-click launching.

### Step 4 — Wait for Shader Precompilation at Startup!
On first launch (or after clearing `SCL\cache`), **all keyboard, mouse, and controller input is intentionally held** until the pipeline compilation counter at the top of the window reaches 100%. Once `play.log` prints:
```text
pipelines: every queued one is made, the title gets its input
```
your controller, keyboard, and mouse will immediately work!

---

## 3. Updating GPU Drivers or `scl.exe` (Clearing Shader Cache)

Whenever you:
- Update your **AMD GPU driver**, OR
- Update `scl.exe` to a version with shader translator fixes (such as the **AMD `amdxc64` crash fix**),

**delete the `SCL\cache` folder** before launching! Old cached DXIL/pipeline blobs will otherwise continue to be loaded and can cause stutters or repeat crashes. *(Deleting `SCL\cache` never touches your saves — saves live in `SCL\data`.)*

---

## 4. Migrating Game Saves (Darner / VIctory / FoxHound ↔ SCL)

Saves are **100% compatible** across Darner, VIctory, FoxHound, and SCL because they all use the same Xbox save container format — **as long as you copy BOTH `saves` and `storage` into the exact folder level**:

1. **Close the game completely.**
2. Open your source save directory:
   - **Darner:** `%LOCALAPPDATA%\darner\data\7952987A\`
   - **VIctory / FoxHound:** `%LOCALAPPDATA%\victory\data\7952987A\`
3. Copy **both** the **`saves`** folder and the **`storage`** folder.
4. Paste them directly into **`SCL\data\7952987A\`** so the final paths are:
   - `SCL\data\7952987A\saves\`
   - `SCL\data\7952987A\storage\`

> [!IMPORTANT]
> If you only copy `saves` without `storage`, or accidentally create an extra nested folder (`SCL\data\7952987A\7952987A\saves`), the game will treat the profile as empty, start from scratch, and overwrite it! Always keep a backup copy first.

---

## 5. Using `scl` Inside AmericasLauncher (Optional)

SCL does not require an external launcher, but if you want to build and launch this fork from **AmericasLauncher** (credit to `u/xI_AM_AFRICAx`):

1. Close **AmericasLauncher**.
2. Open `<AmericasLauncher>\Data\runners.json` in Notepad.
3. Add a comma `,` after the last `}` entry before the closing `]`, and add:
   ```json
   {
     "id": "scl",
     "name": "SCL (Enhanced)",
     "gitUrl": "https://github.com/SCL.git",
     "dependencies": [
       { "name": "Git", "wingetId": "Git.Git", "check": "command:git" },
       { "name": "Visual Studio Build Tools (C++)", "wingetId": "Microsoft.VisualStudio.2022.BuildTools", "check": "vsbuildtools" },
       { "name": "Rust (rustup)", "wingetId": "Rustlang.Rustup", "check": "command:rustup" }
     ],
     "buildCommands": [
       "cargo build --release -p scl"
     ],
     "exe": "target\\release\\scl.exe",
     "launchArgs": "run \"{gameExe}\" --execute",
     "notes": "Community Enhanced SCL fork.",
     "recommended": {}
   }
   ```
4. Note that when launching outside `SCL\bin\`, you must also point `SCL_SHADER_REPLACE` and `SCL_FSR_PATH` to the folders from the SCL runtime package.
