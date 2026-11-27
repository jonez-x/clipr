# Thorium – Konzept

Ultra-leichter, komplett freier Auto-Clip-Recorder für Spiele. Keine Paywall, keine Cloud, keine Werbung.

## Entscheidungen

| Thema | Entscheidung |
|---|---|
| Plattform | Windows 10 (2004+) / 11 |
| Sprache | Rust |
| Erstes Spiel | League of Legends |
| Umfang | Aufnehmen, Clips anzeigen, Clips teilen – nur das Nötigste |
| Cloud | Keine eigene. Local-first. |

## Ziele

- < 50 MB RAM im Hintergrund, < 2 % CPU während des Spiels
- Keine Injection in den Spielprozess (Anti-Cheat-sicher, wichtig für Vanguard)
- Clip speichern in < 1 s (nur Remux, kein Re-Encode)
- Eine einzelne `.exe`, kein Installer nötig

## Architektur

```
Windows Graphics Capture ──► D3D11-Textur (bleibt auf GPU)
                                   │
                    Hardware-Encoder (NVENC / AMF / QuickSync via Media Foundation)
                                   │
                    Ringpuffer: encodierte H.264/HEVC-Pakete im RAM (z. B. 30 s)
                                   │   ◄── WASAPI-Audio (Spiel per Prozess-Loopback, Mikro separat)
            Trigger ──────────────►│
   (League-Event / Hotkey)         ▼
                    Remux ab Keyframe → MP4 in der Clip-Bibliothek
```

### MVP-Stand (`src/main.rs`)

Das MVP lässt FFmpeg die schwere Arbeit machen, statt Capture und Encoder selbst zu bauen:

- **Bild:** FFmpeg `ddagrab` (Desktop Duplication, GPU) → `hevc_nvenc` → 2-s-TS-Segmente, 60-s-Ringpuffer auf der Platte (`%TEMP%\thorium-buffer`)
- **Ton:** WASAPI-Loopback in Rust → rohes PCM per stdin an FFmpeg, Stille wird mit Nullen aufgefüllt
- **Highlights:** Polling von `/liveclientdata/allgamedata` jede Sekunde, nahe Events werden zu einem Clip zusammengefasst (15 s vorher, 5 s nachher)
- **Clip:** passende Segmente per FFmpeg-Concat ohne Re-Encode → `Videos\Thorium\<Datum>_<Highlight>.mp4`

- **Spielprotokoll:** pro Match ein JSON in `Videos\Thorium\games\` (Champion, Ergebnis, Spieldauer, jedes Highlight mit Spielzeit, Clip und Position im Clip)
- **UI:** Slint mit Software-Renderer (fluent-dark), Tray-Icon (rot = Aufnahme). Links die Spiele, rechts eingebauter Player, Spielverlauf-Zeitleiste mit einem Punkt pro Highlight und die Highlight-Liste (Kopieren als Datei für Discord, Im Ordner zeigen, Löschen in den Papierkorb). Ca. 30 MB RAM mit offenem Fenster.
- **Player (`src/player.rs`):** FFmpeg dekodiert auf max. 1280 px Breite in RGBA-Frames für die UI, der Ton läuft per WASAPI und gibt den Takt vor. Spulen und Pause starten FFmpeg an der neuen Stelle neu. Läuft nur, solange das Fenster offen ist.

Bewusst noch nicht drin: Autostart mit Windows, Mikrofon, AMD/Intel-Encoder, Spielfenster statt Monitor, eigene Einstellungen.
Später ersetzbar durch den RAM-Ringpuffer mit WGC + Media Foundation, falls FFmpeg als Abhängigkeit stört.

## League-Auto-Clips

Quelle: Riot Live Client Data API, nur lokal, offiziell erlaubt, kein Hooking.
Endpunkte: `/liveclientdata/activeplayername`, `/liveclientdata/eventdata`.

| Event | Wann ein Clip entsteht |
|---|---|
| `ChampionKill` | Du bist der Killer (optional auch: Assist, eigener Tod) |
| `Multikill` | Double / Triple / Quadra / Penta von dir |
| `Ace` | Dein Team aced |
| `DragonKill`, `BaronKill`, `HeraldKill` | Dein Team hat getötet (optional) |
| `GameEnd` | Sieg-Clip |

Nahe beieinander liegende Events (z. B. Kill → Doublekill) werden zu **einem** Clip zusammengefasst.

## Anzeigen & Teilen (Minimal)

- Clip-Liste mit Thumbnail, Champion, Event, Datum
- Abspielen mit dem Standardplayer von Windows
- „Im Explorer zeigen“, „Löschen“
- Teilen: Datei in die Zwischenablage kopieren (zum Einfügen in Discord); optional Discord-Webhook

## Roadmap

1. **MVP:** Capture → Encode → Ringpuffer → Hotkey speichert MP4
2. **v0.2:** League-Events lösen Clips automatisch aus
3. **v0.3:** Tray-UI mit Clip-Liste und Teilen
4. Später: weitere Spiele (CS2 GSI), Linux

## Lizenz

GPL-3.0 – Forks müssen ebenfalls frei bleiben.
