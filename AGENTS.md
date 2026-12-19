# Repository Guidelines

## Project Structure

SCL is a Rust 2024 workspace. The executable still uses the Cargo package name `larp`. Start in `apps/larp/src/main.rs` for CLI changes. Keep subsystem logic in the corresponding crate under `crates/`, such as `larp-gpu` for graphics, `larp-shader` for shader translation, or `larp-formats` for binary formats.

Replacement shaders live in `shaders/replace/`. Check `locales/` for runtime translations and `launcher/src/locales/` for launcher translations. Document changes to `LARP_*` switches in [the environment variable reference](docs/environment-variables.md).

## Build and Run Locally

Use Windows 10 or 11 x64 with Visual Studio 2022 C++ Build Tools and a Windows SDK containing `dxc.exe`. Use the Rust toolchain pinned in `rust-toolchain.toml`. Run commands from the workspace root.

- `cargo check --workspace` checks all packages during development.
- `cargo build --release -p larp` builds `target\release\larp.exe`.

For a smoke test, copy the executable into `bin\` in a fresh, complete release package. Open `launcher.cmd`, select your local game folder, and choose **Start game**. The executable requires the package’s DLLs and replacement shaders. Keep game files and proprietary SDK binaries out of Git.

## Coding Style

Use four spaces, `snake_case` for functions and modules, and `UpperCamelCase` for types. Rustfmt uses a 100-column limit and field initialization shorthand. Wrap unsafe operations in explicit `unsafe` blocks, even inside unsafe functions.

Run `cargo fmt --all --check` to verify formatting and `cargo clippy --workspace --all-targets` to review lint warnings.

## Testing

Use Rust’s built-in `#[test]` harness. Keep unit tests beside the implementation and public API tests in each crate’s `tests/` directory. Name tests after the expected behavior, such as `volume_depth_pitch_must_cover_the_last_active_row`.

Run `cargo test -p larp-formats --test volume_depth_pitch` for that integration test or `cargo test --workspace` for the full suite. Add a regression test for reproducible bugs.

## Commits and Pull Requests

Recent commits use prefixes such as `fix(gpu):`, `feat:`, and `mnk:`. Choose a relevant scope and summarize the behavior change. In pull requests, link related issues and list checks performed. For rendering changes, include the GPU, driver version, reproduction steps, and comparable screenshots when the difference is visible.
