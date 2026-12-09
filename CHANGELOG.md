# Changelog

All notable changes to Clipr are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.7.0] - 2026-12-09

### Changed

- The settings have a tab with its icon for every game Clipr found. Each tab has the recording switch, the highlights and the clip length for that game, e.g. deaths on in League but off in CS2. Existing settings are taken over for every game
- Games Clipr did not find are no longer shown greyed out. Under *Hinzufügen* you pick the folder a game is installed in, and it gets its own tab
- TFT 3-star clips can be turned off

## [0.6.1] - 2026-12-08

### Fixed

- Dragging the slider in the player no longer jumps back while the clip is playing
- A League match is no longer split into two entries when the game reconnects or Clipr restarts mid-match. Clipr continues the match it was recording (same champion, no result yet, game time matching the start)

## [0.6.0] - 2026-12-08

### Added

- Teamfight Tactics (the standalone client since patch 18.6): Clipr records TFT matches and saves clips for 3-star units and first place. Clips of won fights can be turned on under *Clips bei → Runden (TFT)*. The highlights come from the log TFT writes itself, so a TFT patch can change them
- *Einstellungen → Spiele aufnehmen* shows the games Clipr found on your PC with their icon. Games it did not find are greyed out


## [0.5.0] - 2026-12-08

### Added

- Rainbow Six Siege: Clipr detects the game, records it in the background and saves a clip when you press the clip key (Alt+F10 by default). Siege has no official interface for game events, so there are no automatic highlights
- Each game in the list shows which game it was, with the real game icon read from your installed game (or a short label like CS2 or R6 until Clipr has found the game)
- Filter the game list by game, once you have clips from more than one
- *Einstellungen → Spiele aufnehmen*: turn recording on or off per game

### Changed

- The status in the title bar names the game being recorded

## [0.4.1] - 2026-12-08

### Changed

- The window is drawn on the graphics card (OpenGL) instead of the CPU, so scrolling, hovering and playback feel smoother, especially in large windows
- Clicking a highlight shows it at once: the start frame of every highlight in the selected game is preloaded, playback starts at the nearest keyframe, and the picture no longer waits for the sound to start
- The player decodes in software: the first frame comes about 130 ms sooner, at the cost of about one CPU core while a clip plays

### Fixed

- Recording silently stopped for the rest of a game when Windows took screen capture away from FFmpeg (`887a0026`, after fullscreen switches, Alt+Tab or UAC prompts). Clipr now restarts FFmpeg when no new video arrives for 8 seconds

## [0.4.0] - 2026-12-08

### Added

- Error log: every game folder gets a `log.txt` with what happened during the match (game detected, recording settings, FFmpeg messages, every highlight, saved or failed clips). The log icon in the game header shows it, *Kopieren* puts it on the clipboard. *Einstellungen → Protokoll* shows Clipr's whole log, also for games where no clip was saved
- Favorites open as a gallery with a preview image per clip; a click plays it, the grid icon brings the gallery back
- Copying a clip for Discord shrinks it to under 20 MB when it is larger, so it can be sent without Nitro. The graphics card re-encodes it with as much bitrate as fits (1080p60 for a typical 30-second clip); progress is shown while it runs

### Fixed

- *Im Ordner zeigen* opened some other folder instead of selecting the clip (since clips are stored in game folders)
- If FFmpeg stopped during a game, nothing more was recorded for the rest of it. Clipr now restarts it
- If FFmpeg could not start once, Clipr stopped watching for games until it was restarted

## [0.3.0] - 2026-12-03

### Added

- Counter-Strike 2 support: kills, double to quadra kills in a round, aces (five kills in a round), assists, deaths and match wins, detected through Valve's Game State Integration. Clipr installs the config file into every CS2 installation it finds in your Steam libraries

## [0.2.0] - 2026-12-02

### Added

- Volume control and mute in the player, remembered between starts
- The game list can be collapsed for a bigger player
- *Jetzt suchen* in the settings checks for updates right away

### Changed

- Clips are stored in one folder per game (`<start>_<champion>`), with the game log next to them. Clips from 0.1.0 show up under *Einzelne Clips*
- The player shows clips at their own frame rate (up to 60 fps) instead of 30
- Higher recording quality: *Hoch* now records at about twice the bitrate

### Fixed

- After moving or resizing the window, buttons stopped reacting until the next click

## [0.1.0] - 2026-12-02

First public version.

### Added

- Automatic League of Legends clips for kills, multikills, aces, Dragon/Baron/Herald and victories, detected through the Live Client Data API
- 90-second ring buffer recorded with FFmpeg (`ddagrab` and hardware HEVC) and game audio through WASAPI
- Lossless clip saving by stitching buffer segments, with a thumbnail per clip
- Game log per match: champion, result, duration and every highlight with its game time
- Desktop app with system tray, game list, built-in player and match timeline
- Copy a clip as a file for Discord, show it in Explorer, or move it to the recycle bin
- Frameless window with rounded corners on Windows 11 and keyboard shortcuts (Space, ←, →, Ctrl+C)
- Logo and app icon; the tray icon's dot turns red while recording
- Records only the League game window instead of the whole monitor
- Event icons on the match timeline (kill, multikill, ace, Dragon, Baron, Herald, victory)
- Embedded IBM Plex Sans and Plex Mono fonts
- Light and dark mode, following Windows or chosen in the settings
- Calmer game list: champion and result, highlights as small icons, start time
- Short transitions that cost nothing at rest: content fades in on game change, timeline markers rise in, the settings dialog fades and lifts, buttons give on press, and the recording dot sends out a ring when recording starts or a clip is saved
- Single instance: starting Clipr again brings the running window to the front
- Survives switching or unplugging the audio output device during a game
- A short hiccup of the League API no longer ends the recording
- Installer (`clipr-setup.exe`): per-user install without admin rights, Start menu entry, optional start with Windows (quietly in the tray via `--tray`), in-place updates and a clean uninstall that keeps your clips
- In-app updates: a daily check against GitHub releases (can be turned off), and an *Update* button that downloads the installer, verifies its SHA-256 and restarts Clipr
- Privacy policy, shown by the installer before installing, and a code signing policy for SignPath Foundation
- Minimal LGPL FFmpeg build with only what Clipr uses: the installer shrinks from 121.5 MB to 9.5 MB and clips decode slightly faster
- Games grouped by day, a favorites list, and deleting a whole game
- Favorite clips (star or F key), which are never deleted automatically
- Optional storage limit that deletes the oldest clips once exceeded
- Settings for which highlights get a clip, including assists and deaths (off by default)
- Adjustable clip length: 5 to 30 seconds before the highlight, 2 to 15 after
- Clip key (Alt+F10 by default, or Alt+F9, Ctrl+Shift+S, or off) that saves the last seconds at any time during a game
- AMD (`hevc_amf`) and Intel (`hevc_qsv`) encoders, picked automatically from the graphics card or chosen by hand
- Recording resolution (as the game, 1080p, 720p), 30 or 60 fps and three quality levels; scaling runs on the GPU
- Game sound only: records just League through Windows' process loopback, so Discord and music stay out (on by default)
- Optional microphone recording with device choice, mixed into the clip's audio
- Choose where clips are stored
- Start with Windows can now be switched in the app

[Unreleased]: https://github.com/jonez-x/clipr/compare/v0.7.0...HEAD
[0.7.0]: https://github.com/jonez-x/clipr/compare/v0.6.1...v0.7.0
[0.6.1]: https://github.com/jonez-x/clipr/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/jonez-x/clipr/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/jonez-x/clipr/compare/v0.4.1...v0.5.0
[0.4.1]: https://github.com/jonez-x/clipr/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/jonez-x/clipr/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/jonez-x/clipr/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/jonez-x/clipr/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/jonez-x/clipr/releases/tag/v0.1.0
