<div align="center">

<img src="assets/logo/clipr.svg" width="96" height="96" alt="Clipr logo">

# Clipr

**Ultra-lightweight, open-source auto-clip recorder for League of Legends, Teamfight Tactics, Counter-Strike 2 and Rainbow Six Siege.**
No paywall. No cloud. No ads. No account.

[![CI](https://github.com/jonez-x/clipr/actions/workflows/ci.yml/badge.svg)](https://github.com/jonez-x/clipr/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/jonez-x/clipr?sort=semver)](https://github.com/jonez-x/clipr/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/jonez-x/clipr/total)](https://github.com/jonez-x/clipr/releases)
[![License: GPL-3.0](https://img.shields.io/github/license/jonez-x/clipr)](LICENSE)

</div>

Clipr sits in your system tray and keeps the last 90 seconds of your game in a rolling buffer. When you get a kill, a multikill, an ace, an objective or a win, it saves that moment as an MP4. No hotkey needed, though Alt+F10 saves a clip whenever you want one. Afterwards you can watch every highlight on a timeline of the match and share it to Discord with one click.

## Features

- **Automatic highlights:** kills, double to penta kills, aces, Dragon/Baron/Herald and victories, detected through Riot's official Live Client Data API
- **Counter-Strike 2:** kills, multikills in a round, aces and match wins, detected through Valve's official Game State Integration
- **Teamfight Tactics:** 3-star units, first place and, if you want, won fights, read from the log TFT writes itself
- **Rainbow Six Siege:** recorded in the background, saved with the clip key. Siege has no official event interface, so highlights are not detected automatically
- **Sorted by game:** every match shows its game's icon, and the list can be filtered by game
- **Light on resources:** around 30 MB of RAM, the GPU does the encoding (NVIDIA, AMD or Intel), and saving a clip is a lossless remux that takes under a second
- **Match timeline:** every game gets a timeline with an icon per highlight, plus a built-in player
- **Light and dark mode:** follows Windows, or pick one in the settings
- **Only the game:** Clipr records just the game window, not Discord or your browser next to it
- **Favorites and storage limit:** star the clips you want to keep, and let Clipr delete the oldest ones once a size limit is reached
- **One-click sharing:** copy a clip as a file and paste it into Discord with Ctrl+V. Clips over 20 MB are shrunk automatically so they fit without Nitro
- **Favorites gallery:** star the best clips and browse them as a grid of previews
- **Error log per game:** if something goes wrong, copy the log from the app and attach it to an issue
- **Anti-cheat friendly:** Clipr never injects into or reads from the game process. It captures the screen through the Windows Desktop Duplication API.
- **Local only:** clips stay in `Videos\Clipr`. No telemetry, no uploads. The only request to the internet is an optional daily update check against GitHub ([privacy policy](PRIVACY.md)).
- **One-click updates:** when a new version is out, an *Update* button appears in the title bar

## Install

1. Download [`clipr-setup.exe`](https://github.com/jonez-x/clipr/releases/latest/download/clipr-setup.exe) from the latest release and run it. No admin rights needed, FFmpeg is included.
2. Keep *Start with Windows* checked, so Clipr waits quietly in the tray and records every game.
3. Play League, Teamfight Tactics, Counter-Strike 2 or Rainbow Six Siege. The tray icon's dot turns red while Clipr is recording.

For Counter-Strike 2, Clipr places a small file, `gamestate_integration_clipr.cfg`, in the game's `cfg` folder when it starts. If CS2 was already running, restart it once.

To update, click *Update* in the title bar when it appears, or run the newer installer over the old one. Uninstalling from *Settings → Apps* keeps your clips in `Videos\Clipr`. Prefer no installer? [`clipr-windows-x64.zip`](https://github.com/jonez-x/clipr/releases/latest/download/clipr-windows-x64.zip) is the portable version.

**Requirements:** Windows 10 (version 2004 or later) or Windows 11, and a graphics card with hardware HEVC encoding: NVIDIA (GTX 950 or newer), AMD (RX 400 or newer) or Intel (6th generation or newer). AMD and Intel are untested so far; please report how they work.

> [!TIP]
> Run the game in **borderless** (windowed fullscreen) mode. Exclusive fullscreen can stop screen capture on some systems.

## Usage

| Action | How |
|---|---|
| Open the clip library | Left-click the tray icon |
| Play or pause | <kbd>Space</kbd> or click the video |
| Previous or next highlight | <kbd>←</kbd> / <kbd>→</kbd> |
| Copy the clip for Discord | <kbd>Ctrl</kbd>+<kbd>C</kbd>, then paste in Discord |
| Mark as favorite | <kbd>F</kbd> or the star. Favorites are never deleted automatically |
| Set a storage limit | Gear icon in the title bar |
| Quit | Right-click the tray icon → *Beenden* |

The interface is currently in German. Translations are welcome, see [CONTRIBUTING.md](CONTRIBUTING.md).

## How it works

FFmpeg captures the game window with `ddagrab` and encodes on the GPU into 2-second segments, forming a 90-second ring buffer. Clipr supplies the game audio (and optionally your microphone) through WASAPI, polls the League client's local API once per second (Counter-Strike 2 sends its game state to Clipr instead), and stitches the matching segments into a clip without re-encoding. More detail is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Roadmap

- [x] AMD (AMF) and Intel (Quick Sync) encoders
- [x] Start with Windows
- [x] Microphone track
- [x] More settings (clip length, quality, which events to clip)
- [ ] English UI and translations
- [x] Counter-Strike 2
- [x] Rainbow Six Siege (clip key only)
- [x] Teamfight Tactics
- [ ] More games

Have an idea? [Open a feature request](https://github.com/jonez-x/clipr/issues/new?template=feature_request.yml).

## Build from source

You need Rust (stable) and FFmpeg on your `PATH`:

```powershell
winget install Rustlang.Rustup Gyan.FFmpeg
cargo build --release
```

The binary is `target\release\clipr.exe`. The full development setup, including the GNU toolchain, is in [CONTRIBUTING.md](CONTRIBUTING.md).

## Contributing

Bug reports, ideas and pull requests are welcome. Please read [CONTRIBUTING.md](CONTRIBUTING.md) and follow the [Code of Conduct](CODE_OF_CONDUCT.md). Report security issues privately as described in [SECURITY.md](SECURITY.md).

## Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org). Signing is applied for and not active yet, so current releases are unsigned.

- **Committers and reviewers:** [jonez-x](https://github.com/jonez-x)
- **Approvers:** [jonez-x](https://github.com/jonez-x)

Signed files are built only by the [release workflow](.github/workflows/release.yml) from the tagged source. Details are in the full [code signing policy](docs/CODE_SIGNING.md).

## Privacy

Clipr sends no data anywhere. The only connection to the internet is an optional daily update check against GitHub, which you can turn off in the settings. See the [privacy policy](PRIVACY.md).

## License

Clipr is licensed under the [GNU General Public License v3.0](LICENSE). It builds on:

- [FFmpeg](https://ffmpeg.org) for capture, encoding and decoding, shipped as a minimal LGPL build made by [scripts/build-ffmpeg.sh](scripts/build-ffmpeg.sh)
- [Slint](https://slint.dev) for the UI (used under GPL-3.0)
- [Lucide](https://lucide.dev) icons (ISC, see [ui/icons/LICENSE](ui/icons/LICENSE))
- [IBM Plex](https://github.com/IBM/plex) fonts, embedded (SIL OFL 1.1, see [ui/fonts/OFL.txt](ui/fonts/OFL.txt))

---

<sub>Clipr isn't endorsed by Riot Games and doesn't reflect the views or opinions of Riot Games or anyone officially involved in producing or managing Riot Games properties. Riot Games, and all associated properties are trademarks or registered trademarks of Riot Games, Inc.</sub>
