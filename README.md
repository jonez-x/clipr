# Thorium

Ultra-leichter Auto-Clip-Recorder für League of Legends unter Windows. Komplett frei: keine Paywall, keine Cloud, keine Werbung.

Thorium läuft im Tray, nimmt während eines Spiels die letzten 60 Sekunden auf und speichert Highlights automatisch als MP4: eigene Kills, Double- bis Pentakills, Aces, Drachen/Baron/Herald und Siege. Die Clips landen in `Videos\Thorium` und lassen sich in der App abspielen, als Datei kopieren (Strg+V in Discord) oder löschen.

## Voraussetzungen

- Windows 10 (2004+) oder 11
- NVIDIA-Grafikkarte (NVENC); AMD und Intel folgen
- [FFmpeg](https://ffmpeg.org/) im `PATH`, z. B. `winget install Gyan.FFmpeg`

## Bauen

Rust (GNU-Toolchain) und MinGW, z. B. per winget:

```powershell
winget install Rustlang.Rustup BrechtSanders.WinLibs.POSIX.UCRT
rustup default stable-x86_64-pc-windows-gnu
cargo build --release
```

Die App liegt dann in `target\release\thorium.exe`.

Tests: `cargo test`. Die Tests mit echter Aufnahme, Zwischenablage und Papierkorb laufen mit `cargo test -- --ignored`.

## Wie es funktioniert

Siehe [CONCEPT.md](CONCEPT.md).

## Lizenz

[GPL-3.0](LICENSE)
