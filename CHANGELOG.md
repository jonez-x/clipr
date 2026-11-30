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

[Unreleased]: https://github.com/jonez-x/clipr/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/jonez-x/clipr/releases/tag/v0.1.0
