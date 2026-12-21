<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/images/scl.svg#still">
  <img src="docs/images/scl.svg" alt="SCL — Scarlett Compatibility Layer">
</picture>

**SCL runs Xbox Series X|S titles natively on Windows** using your own local files. You need Windows 10 or 11 x64 and an **AMD Radeon RDNA 2 or newer** GPU (RX 6000, 7000 or 9000 series).

## Download · v1.0.1-beta

| Windows x64 | What's included | Size | Verify |
| :--- | :--- | ---: | :--- |
| **[Download full ZIP](https://github.com/lambirou/scl/releases/download/v1.0.1-beta/scl-1.0.1-beta-win-x64-full.zip)** | Launcher, runtime DLLs, SCL and shaders | 73.2 MB | [SHA-256](https://github.com/lambirou/scl/releases/download/v1.0.1-beta/scl-1.0.1-beta-win-x64-full.zip.sha256) |
| **[Download update ZIP](https://github.com/lambirou/scl/releases/download/v1.0.1-beta/scl-1.0.1-beta-win-x64-update.zip)** | Launcher, engine and shaders for existing installations | 12.6 MB | [SHA-256](https://github.com/lambirou/scl/releases/download/v1.0.1-beta/scl-1.0.1-beta-win-x64-update.zip.sha256) |

[Release notes](https://github.com/lambirou/scl/releases/tag/v1.0.1-beta) · [First launch](#first-launch) · [Updating](#updating) · [How it works](#how-it-works) · [Troubleshooting](#troubleshooting) · [Build from source](#building-from-source)

## First launch

1. Extract the **full ZIP** into a writable folder. Open `scl\launcher.cmd`.
2. On the **Accueil** screen, click the folder icon and select the folder containing your game files. No game files are included.
3. Choose a console profile under **Profil console**. Try **Series S** for lower texture detail on cards with 8–10 GB of VRAM or **Series X** for higher detail on cards with 12 GB or more. Use the **Réglages** tab for the other launcher settings.
4. Prepare the shaders manually or launch directly. To prepare them first, open the **Shaders** tab and click **Préparer les shaders**. The progress bar first shows the reading step and then the number of compiled programs. You can stop the preparation with **Arrêter la préparation**. To launch straight away, click **Lancer le jeu** on the **Accueil** screen and let the first start build the shaders.

During play, press <kbd>F9</kbd> to open the performance overlay and check frame rate and memory use or <kbd>F10</kbd> to open the graphics overlay and change graphics settings. The launcher footer keeps these two reminders visible, with **F9 Performances** and **F10 Graphismes**.

## Updating

Close SCL and back up your installation, especially `data\` (saves and settings). Extract the **update ZIP** into your existing `scl\` folder. Replace `launcher.cmd` and `BUILD.txt`, merge the `bin\` folders and replace matching files. Keep your runtime DLLs and personal files.

To check the installed version, run `.\bin\scl.exe --version` from the SCL folder. This release prints `scl 1.0.1-beta`.

## How it works

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/images/pipeline.svg#still">
  <img src="docs/images/pipeline.svg" alt="SCL translates calls and shaders from your local files for Direct3D 12 on AMD Radeon. Later launches reuse shaders from the disk cache.">
</picture>

SCL handles console API calls on Windows and translates shaders for Direct3D 12. It stores compiled shaders and pipelines in `cache\`, separate from your saves. Changes to the translator or graphics driver can trigger a rebuild.

## Troubleshooting

| Symptom | What to try |
| :--- | :--- |
| Missing DLLs or launcher | Extract the **full ZIP** into a fresh folder. The update requires an existing installation. |
| Windows selects integrated graphics | In **Settings → System → Display → Graphics**, add `bin\scl.exe` and choose **High performance**. |
| Graphics device removed or VRAM exhausted | Try **Series S** and close other GPU-intensive applications. |
| Memory allocation fails | Set the Windows page file to **System managed size**. |
| Unsupported GPU | RX 5000, Vega and Polaris cards predate RDNA 2. SCL requires a newer Radeon GPU. |

Still stuck? Check the [troubleshooting guide](docs/troubleshooting-and-crashes.md) or [report an issue](https://github.com/lambirou/scl/issues/new/choose) with your GPU, driver version, CPU, RAM and console profile. Run `.\bin\scl.exe zip-logs` from the SCL folder and review the archive for personal information before sharing it.

> [!WARNING]
> Download builds from [GitHub Releases](https://github.com/lambirou/scl/releases). Compare the ZIP's SHA-256 hash with the linked checksum. Never run scripts or commands posted in issue comments.

## Documentation

[Controls and input](docs/controls-and-input.md) · [Environment variables](docs/environment-variables.md) · [Benchmarking](docs/benchmark.md) · [FAQ](docs/faq.md)

## Building from source

Install the Rust toolchain pinned in [rust-toolchain.toml](rust-toolchain.toml), Visual Studio 2022 C++ Build Tools and the Windows SDK with `dxc.exe`. From the repository root on Windows x64, run

```powershell
cargo build --release --locked -p scl
```

Copy `target\release\scl.exe` and the matching `target\shader-replace\` directory into the full package's `bin\` folder. Keep the runtime DLLs in place.

---

**GPL-3.0-or-later** · [License](LICENSE) · [Third-party notices](NOTICE)

SCL is an independent project. No game developer or publisher endorses it or is affiliated with it.
