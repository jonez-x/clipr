# Contributing to Clipr

Thanks for helping. Issues and pull requests in English or German are both fine.

## Ways to help

- **Report a bug:** use the [bug report form](https://github.com/jonez-x/clipr/issues/new?template=bug_report.yml) and include your Windows version, GPU and what you saw.
- **Suggest a feature:** use the [feature request form](https://github.com/jonez-x/clipr/issues/new?template=feature_request.yml). Clipr aims to stay small, so describe the problem before the solution.
- **Send a pull request:** for anything bigger than a small fix, open an issue first so we can agree on the approach.

## Development setup

Clipr is Windows-only. You need:

- **Rust** (stable): `winget install Rustlang.Rustup`
- **FFmpeg** on your `PATH`, with `ddagrab` and NVENC: `winget install Gyan.FFmpeg`
- A **C toolchain**, one of:
  - MSVC (the Rust default): install the "Desktop development with C++" workload from the Visual Studio Build Tools
  - GNU, if you'd rather skip Visual Studio: `rustup default stable-x86_64-pc-windows-gnu` plus `winget install BrechtSanders.WinLibs.POSIX.UCRT`

Then:

```powershell
cargo run            # debug build with a console for log output
cargo build --release
```

## Before you open a pull request

CI runs these, so run them locally first:

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Some tests need real hardware (screen capture, GPU encoder, clipboard, recycle bin) and are ignored by default. Run them when you touch those areas:

```powershell
cargo test -- --ignored
```

## Code guidelines

- **Small and fast beats feature-rich.** Clipr should stay light: no new dependency for a few lines of code, and nothing that runs while it isn't needed.
- **Comments explain why**, not what.
- **Mark known limits** with `shortcut: <limit>, <when to upgrade>` so they can be found later.
- **New logic comes with a test**, at least for parsers, branching and anything touching files.
- **UI:** the interface lives in [`ui/app.slint`](ui/app.slint). Colours come from the `Theme` global. Icons are [Lucide](https://lucide.dev) SVGs in `ui/icons/` with stroke width 1.5. The fonts are IBM Plex Sans and Plex Mono, embedded from `ui/fonts/`.

## Project layout

| Path | What's in it |
|---|---|
| `src/main.rs` | League API, recording loop, clip saving, game log, UI wiring |
| `src/player.rs` | Built-in clip player (FFmpeg frames plus WASAPI audio) |
| `ui/app.slint` | The whole interface |
| `docs/ARCHITECTURE.md` | How the pieces fit together |

## Commits and releases

- Write commit messages in the imperative ("Add AMD encoder"), with the why in the body when it isn't obvious.
- Add user-facing changes to [CHANGELOG.md](CHANGELOG.md) under *Unreleased*.
- Before a real release, run the *Release* workflow by hand in the Actions tab: it builds and signs everything and attaches the files to the run without publishing anything.
- Releases are cut by pushing a tag like `v0.2.0`. The release workflow builds the app, bundles FFmpeg and publishes the installer and the portable zip.
- To build the installer locally, install [Inno Setup](https://jrsoftware.org/isinfo.php) (`winget install JRSoftware.InnoSetup`) and run `iscc /DAppVersion=0.1.0 /DFfmpegDir=<folder with ffmpeg.exe> /DFfmpegLicense=<FFmpeg license file> installer\clipr.iss`. The result is `dist\clipr-setup.exe`.
- The bundled FFmpeg is a minimal build with only what Clipr uses. `scripts/build-ffmpeg.sh <output folder>` builds it: in Git Bash with MinGW on `PATH` (about 5 minutes), or on Linux with `CROSS=x86_64-w64-mingw32-`. When Clipr starts using a new FFmpeg filter, codec or format, add it to that script and to the component check in `.github/workflows/release.yml`.

By contributing you agree that your contributions are licensed under the [GPL-3.0](LICENSE).
