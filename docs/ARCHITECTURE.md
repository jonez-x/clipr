# Architecture

Clipr keeps its own code small by letting FFmpeg do the heavy media work. The Rust app adds what FFmpeg can't do: game audio, League and Counter-Strike 2 event detection, clip bookkeeping and the UI.

## Goals

- Under 50 MB of RAM in the background and almost no CPU while you play
- Nothing injected into the game process, so anti-cheat (including Vanguard) has nothing to object to
- Saving a clip takes under a second because it's a remux, never a re-encode
- One folder: `clipr.exe` plus FFmpeg, installed per user by `installer/clipr.iss` (Inno Setup) or used portably from the zip
- A minimal FFmpeg: `scripts/build-ffmpeg.sh` enables only the filters, codecs and formats Clipr calls, about 15 MB instead of several hundred and LGPL-only. The release workflow builds it once and caches it until the script changes.

## Recording pipeline

```
Screen ── ddagrab ──► scale_d3d11 (NV12, optional downscale) ──► hevc_nvenc / hevc_amf / hevc_qsv ──┐
                     (everything stays on the GPU)                                                  ├─► segment muxer
Game audio (+ mic) ── WASAPI (Rust), mixed ── raw PCM over stdin ───────────────────────────────────┘   2 s .ts, 90 s ring
                                                                                   │
League Live Client API ── polled every second ──► highlight? ── wait 5 s ──► concat segments → MP4
```

- **Video:** Clipr finds the game window (League or Counter-Strike 2), works out which monitor it's on and its client area, and passes that region to FFmpeg's `ddagrab`. Without a game window it falls back to the main monitor. `scale_d3d11` converts it to NV12 on the GPU (and scales it down for 1080p or 720p), then the hardware encoder of the detected graphics card (`hevc_nvenc`, `hevc_amf`, or `hevc_qsv` after `hwmap`) encodes it. HEVC is used because H.264 NVENC is limited to 4096 px width, and ultrawide monitors exceed that. The FFmpeg build patches `scale_d3d11` to allocate single textures instead of a texture array, which NVIDIA drivers reject for NV12 render targets.
- **Audio:** with *Nur Spielsound* (the default) only the game process is captured, through WASAPI process loopback; otherwise, or if that fails, everything on the default output device. An optional microphone is captured on its own thread and added sample by sample. The result is streamed to FFmpeg as 48 kHz float PCM. Loopback delivers nothing during silence, so Clipr pads with zeros to keep audio and video in sync. Writing to FFmpeg runs on its own thread with a 200 ms capture buffer, because a blocked write would otherwise drop audio.
- **Ring buffer:** FFmpeg writes 2-second MPEG-TS segments to `%TEMP%\clipr-buffer`, overwriting the oldest after 90 seconds.
- **Clips:** when a highlight the settings ask for happens (or the clip key is pressed), Clipr waits the post-roll (5 s by default), then picks every segment written since the pre-roll (15 s by default) before the event and joins them with FFmpeg's concat demuxer into `Videos\Clipr\<game start>_<champion>\<date>_<highlight>.mp4`, one folder per game. Events close together (a kill followed by a double kill) are merged into one clip.
- **Lifetime:** FFmpeg only runs while a League game or a Counter-Strike 2 match is in progress. A Windows job object ensures it dies with Clipr, even after a crash.

## League event detection

Clipr polls `https://127.0.0.1:2999/liveclientdata/allgamedata`, the official local API the League client provides during a game. It reads the active player, the player list (for team and champion) and the event list.

| Event | Clipped when |
|---|---|
| `ChampionKill` | You are the killer |
| `Multikill` | You are the killer (double to penta) |
| `Ace` | Your team aced |
| `DragonKill`, `BaronKill`, `HeraldKill` | You got the kill or an assist |
| `GameEnd` | Your team won |

Events that already happened when Clipr attaches mid-game are ignored.

## Counter-Strike 2 event detection

CS2 has no API to poll. Instead, Valve's Game State Integration makes the game send its state to a local HTTP address whenever something changes. At startup Clipr reads the Steam path from the registry, finds every library in `libraryfolders.vdf` and writes `gamestate_integration_clipr.cfg` into each CS2 `game\csgo\cfg` folder that lacks it. CS2 then posts JSON to `http://127.0.0.1:47130`, with a fixed token so Clipr ignores other senders.

Highlights come from comparing two consecutive states of your own player:

| Change | Highlight |
|---|---|
| Kills this round go up | Kill, or Doublekill to Quadrakill, or Ace at five |
| Assists go up | Assist |
| Deaths go up | Tod |
| Match reaches `gameover` with your team ahead | Sieg |

Warmup does not count. While you are dead CS2 reports the player you spectate; Clipr ignores those values and starts comparing afresh once you are back. A match counts as over when CS2 is back in the main menu or has not reported for 30 seconds. CS2 has no game clock in its state, so the timeline counts from the start of the recording, and the map name takes the place of the champion.

## Rainbow Six Siege

Siege offers no local API or game state integration, and reading its memory would conflict with BattlEye. Clipr only looks for a running `RainbowSix.exe` (or the Vulkan/DX11 variant) with a visible window, records that window like the other games, and ends the match when the process is gone. Clips come from the clip key.

## Teamfight Tactics

Since patch 18.6 TFT runs in its own client (`TFTClient-Win64-Shipping.exe`) and the Live Client API on port 2999 is gone. `tft.rs` tails `%LOCALAPPDATA%\TFT\Saved\Logs\TFT.log`: a match runs from `Session for teamfighttactics… updated phase from … to Gameplay` until the phase changes again. Highlights are the voice lines the client logs (`Trigger[Audio.Event.VO.Army.Round.UnitCombatVictory]` for a won fight, `…StarUp.3Star`), timed by the log's UTC timestamps. At the end the placement comes from `TFTEoGStats.json`, matched to the player's PUUID from the log; in Double Up it is the team's place. Riot does not document any of this, so a patch can break the highlights; detection of the running client and the clip key do not depend on it.

## Games and icons

Each `game.json` stores its game (`lol`, `cs2`, `r6`, `tft`). Logs from before 0.5.0 have none; they count as CS2 when the title is a CS2 map, otherwise as League. The icons are not shipped with Clipr: at startup it extracts them from the usual install locations (Riot Games folder, Steam libraries, Ubisoft Connect's registry entry) and, when a game is recorded for the first time, from the running game's executable. They are cached as raw RGBA in `%APPDATA%\Clipr\icons`. A game with a cached icon counts as installed and gets its own tab in the settings, with its recording switch, highlights and clip length (stored per game in `settings.json` under `games`). Games without an icon are listed under *Hinzufügen*: the user picks a folder, Clipr searches it up to five levels deep for the game's executable and caches its icon. Without an icon the list shows a short label.

## Game log

Each match gets a `game.json` in its folder next to its clips. It holds the champion, the result, the game length and every highlight with its game time, clip file and offset within the clip. The timeline in the UI is built from these files. Clips without a game log, for example from 0.1.0, appear under *Einzelne Clips*.

## Error log

`log::line` writes a timestamped line to `%APPDATA%\Clipr\clipr.log` (rotated to `clipr.old.log` at 2 MB) and, while a game is recorded, to that game's buffer, which is saved as `log.txt` next to `game.json`. It records the recording settings, every FFmpeg stderr line, each highlight (and whether it was clipped), saved and failed clips, and the end of the game. If FFmpeg exits during a game, or writes no new segment for 8 seconds (ddagrab can lose the desktop with `DXGI_ERROR_ACCESS_LOST` and keep running without frames), Clipr logs it and starts FFmpeg again.

## Sharing to Discord

Copying a clip larger than 20 MB re-encodes it into `%TEMP%\clipr-discord` first. The video bitrate is what fits into 97 % of 20 MB next to 128 kbit/s AAC; the height follows from it (1440p from 6 Mbit/s, 1080p from 3.5, 720p from 1.8, otherwise 540p at 30 fps), never larger than the original. Decoding is in software or `-hwaccel auto`, encoding on the same GPU encoder as recording (NVENC preset p5 with quarter-resolution multipass). If the file still ends up too large, it is encoded again with 15 % less bitrate.

## Favorites and storage limit

Favorites are a list of clip paths, relative to the clip folder, in `Videos\Clipr\favorites.json`. The storage limit lives in `%APPDATA%\Clipr\settings.json`. After every saved clip, at startup and when the limit changes, Clipr adds up the size of all clips and permanently deletes the oldest ones until everything fits. Favorites and the newest clip are never deleted. Deleting a game by hand moves its clips to the recycle bin instead.

## Updates (`src/update.rs`)

15 seconds after startup and then once a day, Clipr asks the GitHub API for the latest release and compares its tag with its own version. Pre-releases are ignored. If a newer release has `clipr-setup.exe` and `clipr-setup.exe.sha256`, the title bar shows an *Update* button. Clicking it downloads both, refuses the installer unless the hash matches, and starts it with `/SILENT /LAUNCH=1`: the installer stops Clipr, replaces it, keeps the chosen options and starts it again. The installer runs outside Clipr's job object (or, if that's not allowed, is started through Explorer), so it survives Clipr exiting.

## User interface

- **Slint** with the software renderer: no GPU context, low memory use, and it only redraws when something changes.
- **Frameless window:** moving and resizing are handed to Windows through `WM_NCLBUTTONDOWN`, so snapping works as usual. On Windows 11, DWM rounds the corners.
- **Tray icon:** grey while waiting, red while recording. Closing the window hides it to the tray and stops playback.

## Built-in player (`src/player.rs`)

One FFmpeg process decodes the clip, scaled to the exact size of the player area with Lanczos, into raw RGBA frames for the UI. A second one decodes the audio into PCM for WASAPI. The audio clock drives the video, and late frames are dropped to catch up. Seeking and pausing simply restart both processes at the new position. Nothing runs while the window is closed.

## Known limits

- The AMD and Intel paths are built and checked in CI but not yet tested on real hardware.
- The game window's region is fixed when the game starts. Moving the window mid-game isn't followed, and windows placed on top of the game are recorded too.
- Microphone and game audio run on separate clocks; the microphone is kept within 200 ms instead of being resampled.
- The interface is German only.
