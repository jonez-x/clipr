//! Counter-Strike 2 über Valves Game State Integration: CS2 schickt seinen Spielstand per HTTP an Clipr,
//! sobald eine Datei in seinem cfg-Ordner das anordnet. Highlights entstehen aus dem Vergleich zweier Stände.

use serde::Deserialize;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

const PORT: u16 = 47130;
const TOKEN: &str = "clipr";
const CONFIG_NAME: &str = "gamestate_integration_clipr.cfg";
/// CS2 meldet sich mindestens alle 10 s (heartbeat); bleibt es länger still, ist es zu.
const STALE: Duration = Duration::from_secs(30);

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct State {
    provider: Provider,
    map: Option<Map>,
    player: Player,
    auth: Auth,
}

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
struct Provider {
    steamid: String,
}

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
struct Map {
    name: String,
    phase: String, // warmup, live, intermission, gameover
    team_ct: Team,
    team_t: Team,
}

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
struct Team {
    score: u32,
}

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
struct Player {
    steamid: String,
    team: String, // CT oder T
    state: PlayerState,
    match_stats: Stats,
}

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
struct PlayerState {
    round_kills: u32,
}

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
struct Stats {
    assists: u32,
    deaths: u32,
}

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
struct Auth {
    token: String,
}

static LATEST: Mutex<Option<(Instant, State)>> = Mutex::new(None);

/// Startet den Empfänger für CS2 und legt die Konfigurationsdatei an, falls CS2 installiert ist.
pub fn init() {
    for dir in config_dirs() {
        let path = dir.join(CONFIG_NAME);
        if !path.exists() {
            let ok = std::fs::write(&path, config()).is_ok();
            crate::log::line(format!(
                "CS2: {} {}",
                if ok {
                    "eingerichtet in"
                } else {
                    "kann nicht schreiben:"
                },
                path.display()
            ));
        }
    }
    let Ok(listener) = TcpListener::bind(("127.0.0.1", PORT)) else {
        crate::log::line(format!(
            "CS2: Port {PORT} belegt, keine Counter-Strike-Highlights"
        ));
        return;
    };
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut reader = BufReader::new(&stream);
            if let Some(state) = read_post(&mut reader).filter(|s| s.auth.token == TOKEN) {
                *LATEST.lock().unwrap() = Some((Instant::now(), state));
            }
            let _ = (&stream)
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
}

/// Ein HTTP-POST, nur so weit gelesen, wie CS2 ihn schickt: Kopfzeilen, dann Content-Length Bytes JSON.
fn read_post(reader: &mut impl BufRead) -> Option<State> {
    let mut length = 0;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let header = line.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; length.min(1 << 20)];
    reader.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

/// Der letzte Stand, solange CS2 läuft und man in einem Match ist (nicht im Hauptmenü).
pub fn latest() -> Option<State> {
    LATEST
        .lock()
        .unwrap()
        .as_ref()
        .filter(|(at, s)| at.elapsed() < STALE && s.map.is_some())
        .map(|(_, s)| s.clone())
}

/// Kartenname für den Spieltitel: `de_dust2` → `Dust2`.
pub fn map_title(s: &State) -> String {
    let name = s.map.as_ref().map_or("", |m| m.name.as_str());
    let short = name.split_once('_').map_or(name, |(_, rest)| rest);
    let mut chars = short.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Endstand, sobald das Match vorbei ist.
pub fn result(s: &State) -> Option<&'static str> {
    let map = s.map.as_ref().filter(|m| m.phase == "gameover")?;
    let (mine, theirs) = match s.player.team.as_str() {
        "CT" => (map.team_ct.score, map.team_t.score),
        "T" => (map.team_t.score, map.team_ct.score),
        _ => return None,
    };
    Some(match mine.cmp(&theirs) {
        std::cmp::Ordering::Greater => "Sieg",
        std::cmp::Ordering::Less => "Niederlage",
        std::cmp::Ordering::Equal => "Unentschieden",
    })
}

#[derive(Default)]
pub struct Watcher {
    last: Option<(u32, u32, u32)>, // Kills dieser Runde, Assists, Tode
    over: bool,
}

impl Watcher {
    /// Neue Highlights seit dem letzten Stand.
    pub fn poll(&mut self, s: &State) -> Vec<String> {
        let mut out = Vec::new();
        if !std::mem::replace(&mut self.over, result(s).is_some()) && result(s) == Some("Sieg") {
            out.push("Sieg".into());
        }
        // Tot und beim Zuschauen zeigt `player` den beobachteten Spieler: dessen Werte nicht vergleichen.
        if s.player.steamid != s.provider.steamid {
            self.last = None;
            return out;
        }
        let now = (
            s.player.state.round_kills,
            s.player.match_stats.assists,
            s.player.match_stats.deaths,
        );
        let Some(prev) = self.last.replace(now) else {
            return out; // erster eigener Stand: nur merken
        };
        if s.map.as_ref().is_none_or(|m| m.phase != "live") {
            return out; // Aufwärmphase zählt nicht
        }
        if now.0 > prev.0 {
            out.push(
                match now.0 {
                    1 => "Kill",
                    2 => "Doublekill",
                    3 => "Triplekill",
                    4 => "Quadrakill",
                    _ => "Ace",
                }
                .into(),
            );
        }
        if now.1 > prev.1 {
            out.push("Assist".into());
        }
        if now.2 > prev.2 {
            out.push("Tod".into());
        }
        out
    }
}

fn config() -> String {
    format!(
        r#""Clipr"
{{
    "uri" "http://127.0.0.1:{PORT}"
    "timeout" "1.0"
    "buffer" "0.0"
    "throttle" "0.1"
    "heartbeat" "10.0"
    "auth"
    {{
        "token" "{TOKEN}"
    }}
    "data"
    {{
        "provider" "1"
        "map" "1"
        "player_id" "1"
        "player_state" "1"
        "player_match_stats" "1"
    }}
}}
"#
    )
}

/// cfg-Ordner jeder CS2-Installation in allen Steam-Bibliotheken.
fn config_dirs() -> Vec<PathBuf> {
    steam_libraries()
        .into_iter()
        .map(|lib| lib.join(r"steamapps\common\Counter-Strike Global Offensive\game\csgo\cfg"))
        .filter(|dir| dir.is_dir())
        .collect()
}

/// Alle Steam-Bibliotheken: der Steam-Ordner und die aus libraryfolders.vdf.
pub fn steam_libraries() -> Vec<PathBuf> {
    let Some(steam) = steam_path() else {
        return Vec::new();
    };
    let vdf = std::fs::read_to_string(steam.join("steamapps").join("libraryfolders.vdf"))
        .unwrap_or_default();
    let mut libraries = vec![steam];
    libraries.extend(library_paths(&vdf));
    libraries
}

/// Die `"path"`-Zeilen aus libraryfolders.vdf, z. B. `D:\SteamLibrary`.
fn library_paths(vdf: &str) -> Vec<PathBuf> {
    vdf.lines()
        .filter_map(|l| {
            let rest = l.trim().strip_prefix("\"path\"")?;
            Some(PathBuf::from(
                rest.trim().trim_matches('"').replace(r"\\", r"\"),
            ))
        })
        .collect()
}

fn steam_path() -> Option<PathBuf> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::w;
    let mut buf = [0u16; 512];
    let mut size = (buf.len() * 2) as u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Valve\Steam"),
            w!("SteamPath"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
        .ok()
        .ok()?;
    }
    let len = buf.iter().position(|&c| c == 0)?;
    Some(Path::new(&String::from_utf16_lossy(&buf[..len])).to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(phase: &str, me: bool, kills: u32, assists: u32, deaths: u32) -> State {
        serde_json::from_value(serde_json::json!({
            "provider": { "steamid": "1" },
            "map": { "name": "de_dust2", "phase": phase, "team_ct": { "score": 13 }, "team_t": { "score": 7 } },
            "player": {
                "steamid": if me { "1" } else { "2" },
                "team": "CT",
                "state": { "round_kills": kills },
                "match_stats": { "assists": assists, "deaths": deaths }
            }
        }))
        .unwrap()
    }

    #[test]
    fn finds_highlights_from_state_changes() {
        let mut w = Watcher::default();
        assert!(w.poll(&state("live", true, 0, 0, 0)).is_empty()); // erster Stand
        assert_eq!(w.poll(&state("live", true, 1, 0, 0)), ["Kill"]);
        assert_eq!(w.poll(&state("live", true, 3, 0, 0)), ["Triplekill"]);
        assert_eq!(w.poll(&state("live", true, 3, 1, 1)), ["Assist", "Tod"]);
        // Zuschauen: fremde Werte ignorieren, danach neu einlesen
        assert!(w.poll(&state("live", false, 4, 9, 9)).is_empty());
        assert!(w.poll(&state("live", true, 0, 1, 1)).is_empty());
        assert_eq!(w.poll(&state("live", true, 5, 1, 1)), ["Ace"]);
        // Aufwärmen zählt nicht, Sieg nur einmal
        assert!(w.poll(&state("warmup", true, 6, 1, 1)).is_empty());
        assert_eq!(w.poll(&state("gameover", true, 0, 1, 1)), ["Sieg"]);
        assert!(w.poll(&state("gameover", true, 0, 1, 1)).is_empty());
    }

    #[test]
    fn reads_map_result_and_libraries() {
        let s = state("gameover", true, 0, 0, 0);
        assert_eq!(map_title(&s), "Dust2");
        assert_eq!(result(&s), Some("Sieg"));
        assert_eq!(result(&state("live", true, 0, 0, 0)), None);
        let vdf = "\"0\"\n{\n\t\t\"path\"\t\t\"D:\\\\SteamLibrary\"\n";
        assert_eq!(library_paths(vdf), [PathBuf::from(r"D:\SteamLibrary")]);
    }

    #[test]
    fn parses_http_post() {
        let body = r#"{"auth":{"token":"clipr"},"map":{"name":"de_inferno"}}"#;
        let req = format!(
            "POST / HTTP/1.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let s = read_post(&mut req.as_bytes()).unwrap();
        assert_eq!(s.auth.token, "clipr");
        assert_eq!(map_title(&s), "Inferno");
    }
}
