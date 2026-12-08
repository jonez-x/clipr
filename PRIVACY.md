# Privacy policy

Clipr runs entirely on your computer. It has no account, no telemetry, no analytics and no uploads.

## What stays on your computer

- **Recordings:** the rolling buffer in `%TEMP%\clipr-buffer` and your clips in `Videos\Clipr`
- **Game logs:** champion, result, game length and highlight times, in a `game.json` inside each game's folder in `Videos\Clipr`
- **Favorites and settings:** `Videos\Clipr\favorites.json` and `%APPDATA%\Clipr\settings.json`

- **Microphone:** only if you turn on *Mikrofon aufnehmen* in the settings, and only while a game is being recorded. It ends up in your clips and nowhere else.
- **Teamfight Tactics:** Clipr reads the log and end-of-game statistics TFT writes to `%LOCALAPPDATA%\TFT\Saved\Logs` on your PC. Nothing from them leaves your PC.
- **Game icons:** Clipr reads the icon of each installed game from the game's own program file and keeps a copy in `%APPDATA%\Clipr\icons`.
- **Error log:** Clipr keeps a log in `%APPDATA%\Clipr\clipr.log` and a `log.txt` in each game folder. It contains file paths (and so your Windows user name), game and recording details, never audio or video. It stays on your computer unless you copy it and send it yourself.

Clipr never sends any of this anywhere. Sharing a clip only copies the file to your clipboard; where you paste it is up to you.

## Network connections

Clipr makes exactly two kinds of connections:

1. **League of Legends client, on your own computer.** During a game Clipr reads the local Live Client Data API at `https://127.0.0.1:2999`. This connection never leaves your computer.
   For Counter-Strike 2 it is the other way round: the game sends its state to Clipr at `http://127.0.0.1:47130`, which only accepts connections from your own computer. Clipr writes the file `gamestate_integration_clipr.cfg` into CS2's `cfg` folder to set this up; delete it to turn it off.
2. **Update check, to GitHub.** At startup and once a day, Clipr asks `api.github.com` whether a newer release of Clipr exists. The request contains only what every web request contains (your IP address and a `Clipr/<version>` user agent). GitHub's privacy statement applies: <https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement>. A new version is downloaded only when you click *Update*.

You can turn off the update check in Clipr's settings (gear icon → *Nach Updates suchen*). Clipr then makes no connection to the internet at all.

## Third-party components

The bundled FFmpeg runs locally and makes no network connections. Clipr's FFmpeg build has networking disabled at compile time.

## Contact

Questions about privacy: open an issue at <https://github.com/jonez-x/clipr/issues> or report privately as described in [SECURITY.md](SECURITY.md).
