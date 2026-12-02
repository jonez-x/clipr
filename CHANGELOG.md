# Changelog

All notable changes to Clipr are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.1.0] - 2026-11-30

First public version.

### Added

- Automatic League of Legends clips for kills, multikills, aces, Dragon/Baron/Herald and victories, detected through the Live Client Data API
- 60-second ring buffer recorded with FFmpeg (`ddagrab` and HEVC NVENC) and game audio through WASAPI loopback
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

[Unreleased]: https://github.com/jonez-x/clipr/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/jonez-x/clipr/releases/tag/v0.1.0
