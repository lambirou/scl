# SCL Windows Launcher

The Windows launcher bundled with **SCL 1.0.1-beta** is a Windows PowerShell 5.1 WPF application. It starts from `launcher.cmd` in the package folder and uses the files placed beside it in `bin`.

The home screen is in French. The **Accueil** tab shows the game folder, the **Profil console** choice, the shader cache status and the direct launch action **Lancer le jeu**. The **Réglages** tab holds the other launcher settings. The **Shaders** tab is the optional manual preparation route. It offers **Préparer les shaders**, shows a progress bar for reading the game files and then for the compiled programs, and can be stopped with **Arrêter la préparation**. The footer reminds the player that **F9** opens Performances and **F10** opens Graphismes during play.

## Install into a complete package

1. Extract the full SCL 1.0.1-beta package into a writable folder.
2. Back up the original script in `bin` before replacing anything. For example, copy `bin\launcher2.ps1` to `bin\launcher2.ps1.bak`.
3. Copy `launcher.ps1`, `launcher2.ps1`, `launch2.ps1`, `launcher-options.json`, `scl-logo.png` and `scl-chip.png` to the package `bin` folder. Copy `launcher.cmd` to the package root.
4. Keep all personal configuration files unchanged.
5. Start the launcher with `launcher.cmd` from the package root.

## Update package for SCL 1.0.0-beta installations

The SCL 1.0.1-beta update ZIP is for an existing SCL 1.0.0-beta installation. It contains a `bin\` folder with the new launcher, assets, engine and shaders, plus `launcher.cmd` and `BUILD.txt` at the root. It contains no user files. Extract it into the existing SCL folder, merge the two `bin\` folders and replace matching files. Keep the runtime DLLs, settings, saves and other personal files already present.

No separate runtime installation is required beyond Windows PowerShell 5.1 and WPF, which ship with Windows.

## Test the UI

Run the UI test from the repository root. Point `-Package` at an extracted complete package.

```powershell
./launcher/test-ui.ps1 -Package 'C:\SCL'
```

The test works in a temporary folder and needs no installed game. It copies the package launch files into that folder, overlays `launcher2.ps1` and the `scl-*.png` images, renders every screen for inspection, and checks that settings save and export correctly. A successful run ends with `Passed` and prints the temporary folder holding the screenshots.

## Files in this folder

- `launcher2.ps1` is the WPF interface script.
- `scl-logo.png` and `scl-chip.png` are the images it displays.
- `test-ui.ps1` renders and checks the interface without a game installation.
