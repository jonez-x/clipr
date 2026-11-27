//! autoclip: nimmt League of Legends im Hintergrund auf und speichert Highlights automatisch als MP4.
//!
//! FFmpeg nimmt Bild (ddagrab + NVENC) in einen 60-s-Ringpuffer aus 2-s-Segmenten auf.
//! Diese App liefert den Spielsound (WASAPI-Loopback), liest die League Live Client API
//! und klebt bei einem Highlight die passenden Segmente verlustfrei zu einem Clip zusammen.
//! Die UI (Slint, Software-Renderer) ist ein Tray-Icon plus Clip-Fenster bei Bedarf.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::Deserialize;
use std::collections::VecDeque;
use std::fs;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

slint::include_modules!();

/// FFmpeg ohne aufpoppendes Konsolenfenster.
fn ffmpeg() -> Command {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = Command::new("ffmpeg");
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

const API: &str = "https://127.0.0.1:2999/liveclientdata/allgamedata";
const SEGMENT_SECS: &str = "2";
const RING_SEGMENTS: &str = "30"; // 30 × 2 s = 60 s Puffer
const PRE_ROLL: Duration = Duration::from_secs(15);
const POST_ROLL: Duration = Duration::from_secs(5);
const MAX_MERGE: Duration = Duration::from_secs(40);
const SAMPLE_RATE: usize = 48_000;
const FRAME_BYTES: usize = 8; // f32 × 2 Kanäle

// --- League Live Client API: nur die Felder, die wir brauchen ---

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Game {
    active_player: Player,
    all_players: Vec<Player>,
    events: Events,
    game_data: GameInfo,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Player {
    riot_id: String,
    riot_id_game_name: String,
    summoner_name: String,
    team: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Events {
    #[serde(rename = "Events")]
    list: Vec<Event>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct GameInfo {
    game_time: f64,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "PascalCase")]
struct Event {
    #[serde(rename = "EventID")]
    event_id: u64,
    event_name: String,
    event_time: f64,
    killer_name: String,
    assisters: Vec<String>,
    kill_streak: u32,
    acing_team: String,
    result: String,
}

/// Riot-IDs kommen mal mit, mal ohne `#TAG`.
fn norm(name: &str) -> String {
    name.split('#').next().unwrap_or("").trim().to_lowercase()
}

impl Player {
    fn is(&self, name: &str) -> bool {
        let n = norm(name);
        !n.is_empty()
            && [&self.riot_id, &self.riot_id_game_name, &self.summoner_name]
                .iter()
                .any(|own| norm(own) == n)
    }
}

/// Ist das Event ein Highlight für den eigenen Spieler? Liefert dann das Label für den Dateinamen.
fn highlight(ev: &Event, game: &Game) -> Option<String> {
    let me = &game.active_player;
    let my_team = game
        .all_players
        .iter()
        .find(|p| p.is(&me.riot_id) || p.is(&me.summoner_name))
        .map_or("", |p| p.team.as_str());
    let label = match ev.event_name.as_str() {
        "ChampionKill" if me.is(&ev.killer_name) => "Kill",
        "Multikill" if me.is(&ev.killer_name) => match ev.kill_streak {
            2 => "Doublekill",
            3 => "Triplekill",
            4 => "Quadrakill",
            _ => "Pentakill",
        },
        "Ace" if !my_team.is_empty() && ev.acing_team == my_team => "Ace",
        "DragonKill" | "BaronKill" | "HeraldKill"
            if me.is(&ev.killer_name) || ev.assisters.iter().any(|a| me.is(a)) =>
        {
            ev.event_name.trim_end_matches("Kill")
        }
        "GameEnd" if ev.result == "Win" => "Sieg",
        _ => return None,
    };
    Some(label.to_string())
}

#[derive(Default)]
struct Watcher {
    primed: bool,
    last_id: Option<u64>,
}

impl Watcher {
    /// Neue Highlights seit dem letzten Aufruf, jeweils mit „wie lange her“.
    fn poll(&mut self, game: &Game) -> Vec<(Duration, String)> {
        let new: Vec<&Event> = game
            .events
            .list
            .iter()
            .filter(|e| self.last_id.is_none_or(|last| e.event_id > last))
            .collect();
        if let Some(max) = new.iter().map(|e| e.event_id).max() {
            self.last_id = Some(max);
        }
        // Beim Einstieg mitten im Spiel die alten Events nicht nachträglich clippen.
        if !std::mem::replace(&mut self.primed, true) {
            return vec![];
        }
        new.into_iter()
            .filter_map(|e| {
                let ago = (game.game_data.game_time - e.event_time).max(0.0);
                highlight(e, game).map(|l| (Duration::from_secs_f64(ago), l))
            })
            .collect()
    }
}

// --- Aufnahme ---

fn start_recorder(buffer: &Path) -> std::io::Result<Child> {
    let _ = fs::remove_dir_all(buffer);
    fs::create_dir_all(buffer)?;
    // HEVC statt H.264: H.264-NVENC schafft nur 4096 px Breite, Ultrawide-Monitore sind breiter.
    // shortcut: fest auf NVENC und den Hauptmonitor, für AMD/Intel hevc_amf/hevc_qsv einsetzen.
    let mut child = ffmpeg()
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i", "ddagrab=framerate=60"])
        .args(["-f", "f32le", "-ar", "48000", "-ac", "2", "-i", "pipe:0"])
        .args(["-map", "0:v", "-map", "1:a"])
        .args(["-c:v", "hevc_nvenc", "-preset", "p4", "-rc", "vbr", "-cq", "25", "-b:v", "0"])
        .args(["-g", "120", "-c:a", "aac", "-b:a", "160k"])
        .args(["-f", "segment", "-segment_time", SEGMENT_SECS, "-segment_wrap", RING_SEGMENTS])
        .args(["-reset_timestamps", "1"])
        .arg(buffer.join("seg%02d.ts"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    let stdin = child.stdin.take().expect("stdin ist piped");
    thread::spawn(move || {
        if let Err(e) = pump_audio(stdin) {
            eprintln!("Audio gestoppt: {e}");
        }
    });
    Ok(child)
}

/// Schickt den Systemsound (Loopback des Standard-Ausgabegeräts) als rohes PCM an FFmpeg.
fn pump_audio(mut out: impl Write) -> Result<(), Box<dyn std::error::Error>> {
    wasapi::initialize_mta().ok()?;
    let device = wasapi::DeviceEnumerator::new()?.get_default_device(wasapi::Direction::Render)?;
    let mut client = device.get_iaudioclient()?;
    let format = wasapi::WaveFormat::new(32, 32, wasapi::SampleType::Float, SAMPLE_RATE, 2, None);
    let (_, min_period) = client.get_device_period()?;
    let mode = wasapi::StreamMode::PollingShared { autoconvert: true, buffer_duration_hns: min_period * 10 };
    // Capture auf einem Render-Gerät = Loopback.
    client.initialize_client(&format, wasapi::Direction::Capture, mode, None)?;
    let capture = client.get_audiocaptureclient()?;
    client.start_stream()?;

    let start = Instant::now();
    let mut sent = 0usize; // Frames
    let mut queue = VecDeque::new();
    loop {
        thread::sleep(Duration::from_millis(10));

        loop {
            let before = queue.len();
            capture.read_from_device_to_deque(&mut queue)?;
            if queue.len() == before {
                break;
            }
        }
        // Bei Stille liefert Loopback gar nichts: mit Nullen auffüllen, sonst läuft der Ton dem Bild davon.
        let due = (start.elapsed().as_secs_f64() * SAMPLE_RATE as f64) as usize;
        let have = sent + queue.len() / FRAME_BYTES;
        if due > have + SAMPLE_RATE / 10 {
            queue.resize(queue.len() + (due - have) * FRAME_BYTES, 0);
        }
        let (a, b) = queue.as_slices();
        out.write_all(a)?;
        out.write_all(b)?;
        sent += queue.len() / FRAME_BYTES;
        queue.clear();
    }
}

/// Segmente, die bis `start` oder später geschrieben wurden, in Aufnahme-Reihenfolge.
fn segments_since(mut segs: Vec<(PathBuf, SystemTime)>, start: SystemTime) -> Vec<PathBuf> {
    segs.retain(|(_, modified)| *modified >= start);
    segs.sort_by_key(|(_, modified)| *modified);
    segs.into_iter().map(|(p, _)| p).collect()
}

fn save_clip(buffer: &Path, clips: &Path, start: SystemTime, label: &str) -> std::io::Result<PathBuf> {
    let segs = fs::read_dir(buffer)?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "ts"))
        .filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?)))
        .collect();
    let list: String = segments_since(segs, start)
        .iter()
        .map(|p| format!("file '{}'\n", p.display()))
        .collect();
    let list_file = buffer.join("clip.txt");
    fs::write(&list_file, list)?;

    let out = clips.join(format!("{}_{label}.mp4", local_timestamp()));
    let status = ffmpeg()
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "concat", "-safe", "0", "-i"])
        .arg(&list_file)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(&out)
        .status()?;
    if !status.success() {
        return Err(std::io::Error::other(format!("ffmpeg concat fehlgeschlagen ({status})")));
    }
    // Vorschaubild vom Highlight-Moment (kurz vor dem Nachlauf). Fehlt es, zeigt die UI eine leere Fläche.
    let _ = ffmpeg()
        .args(["-hide_banner", "-loglevel", "error", "-y", "-sseof", "-6", "-i"])
        .arg(&out)
        .args(["-frames:v", "1", "-vf", "scale=480:-2", "-q:v", "5"])
        .arg(out.with_extension("jpg"))
        .status();
    Ok(out)
}

/// `2026-11-27_21-30-05_Pentakill` → ("Pentakill", "27.11.2026 · 21:30")
fn describe(stem: &str) -> (String, String) {
    let mut parts = stem.splitn(3, '_');
    let (date, time, label) = (parts.next(), parts.next(), parts.next());
    match (date.map(|d| d.split('-').collect::<Vec<_>>()), time, label) {
        (Some(d), Some(t), Some(label)) if d.len() == 3 && t.len() >= 5 => {
            (label.to_string(), format!("{}.{}.{} · {}", d[2], d[1], d[0], t[..5].replace('-', ":")))
        }
        _ => (stem.to_string(), String::new()),
    }
}

fn load_clips(dir: &Path) -> Vec<ClipItem> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "mp4"))
        .collect();
    files.sort_by(|a, b| b.cmp(a)); // Dateiname beginnt mit Datum: neueste zuerst
    files
        .into_iter()
        .map(|p| {
            let (title, when) = describe(&p.file_stem().unwrap_or_default().to_string_lossy());
            let mb = fs::metadata(&p).map_or(0.0, |m| m.len() as f64 / 1_048_576.0);
            ClipItem {
                title: title.into(),
                meta: format!("{when} · {mb:.0} MB").into(),
                thumb: slint::Image::load_from_path(&p.with_extension("jpg")).unwrap_or_default(),
                path: p.to_string_lossy().as_ref().into(),
            }
        })
        .collect()
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0, 0]).collect() // doppelt nullterminiert, wie Shell-APIs es wollen
}

/// Legt die Datei so in die Zwischenablage wie „Kopieren“ im Explorer, damit Strg+V in Discord sie hochlädt.
fn copy_file_to_clipboard(path: &Path) -> windows::core::Result<()> {
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GHND, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::System::Ole::CF_HDROP;
    use windows::Win32::UI::Shell::DROPFILES;

    let name = wide(path);
    let header = std::mem::size_of::<DROPFILES>();
    unsafe {
        let mem: HGLOBAL = GlobalAlloc(GHND, header + name.len() * 2)?;
        let ptr = GlobalLock(mem) as *mut u8;
        let drop = ptr as *mut DROPFILES;
        (*drop).pFiles = header as u32;
        (*drop).fWide = true.into();
        std::ptr::copy_nonoverlapping(name.as_ptr() as *const u8, ptr.add(header), name.len() * 2);
        let _ = GlobalUnlock(mem);

        OpenClipboard(None)?;
        let result = EmptyClipboard().and_then(|_| SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(mem.0))));
        let _ = CloseClipboard();
        if result.is_err() {
            let _ = GlobalFree(Some(mem)); // gehört nur bei Erfolg der Zwischenablage
        }
        result.map(|_| ())
    }
}

/// In den Papierkorb statt endgültig löschen.
fn recycle(paths: &[PathBuf]) -> bool {
    use windows::Win32::UI::Shell::{FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_SILENT, SHFILEOPSTRUCTW, SHFileOperationW};
    let mut from: Vec<u16> = paths.iter().flat_map(|p| {
        let mut w = wide(p);
        w.pop();
        w
    }).collect();
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: windows::core::PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT).0 as u16,
        ..Default::default()
    };
    unsafe { SHFileOperationW(&mut op) == 0 }
}

/// Alle Kindprozesse (FFmpeg) sterben mit der App, auch bei einem Absturz.
fn kill_children_on_exit() {
    use windows::Win32::System::JobObjects::*;
    use windows::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let Ok(job) = CreateJobObjectW(None, None) else { return };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let _ = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const _,
            std::mem::size_of_val(&info) as u32,
        );
        let _ = AssignProcessToJobObject(job, GetCurrentProcess());
        // Das Handle bleibt bewusst offen: es schließt erst mit dem Prozess und reißt dann FFmpeg mit.
    }
}

fn local_timestamp() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

struct Pending {
    start: SystemTime,
    first: Instant,
    deadline: Instant,
    label: String,
}

enum Update {
    Recording(bool),
    Saved(String),
    Error(String),
}

/// Läuft im Hintergrund-Thread: wartet auf League, nimmt auf und speichert Highlights.
fn record_loop(clips: PathBuf, notify: impl Fn(Update)) {
    let buffer = std::env::temp_dir().join("autoclip-buffer");
    // Die API läuft nur lokal mit Riots selbstsigniertem Zertifikat.
    // shortcut: Prüfung aus statt riotgames.pem zu pinnen, okay solange nur 127.0.0.1 angefragt wird.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).disable_verification(true).build())
        .timeout_global(Some(Duration::from_secs(2)))
        .build()
        .into();

    let mut recorder: Option<Child> = None;
    let mut watcher = Watcher::default();
    let mut pending: Option<Pending> = None;
    let save = |p: Pending| match save_clip(&buffer, &clips, p.start, &p.label) {
        Ok(_) => notify(Update::Saved(p.label)),
        Err(e) => notify(Update::Error(format!("Clip fehlgeschlagen: {e}"))),
    };

    loop {
        let game = agent.get(API).call().and_then(|mut r| r.body_mut().read_json::<Game>());
        match game {
            Ok(game) => {
                if recorder.is_none() {
                    match start_recorder(&buffer) {
                        Ok(child) => {
                            recorder = Some(child);
                            watcher = Watcher::default();
                            notify(Update::Recording(true));
                        }
                        Err(e) => {
                            notify(Update::Error(format!("FFmpeg startet nicht, ist es installiert? ({e})")));
                            return;
                        }
                    }
                }
                for (ago, label) in watcher.poll(&game) {
                    let now = Instant::now();
                    match &mut pending {
                        // Kill → Doublekill → Ace: ein Clip statt drei.
                        Some(p) if p.first.elapsed() < MAX_MERGE => {
                            p.deadline = now + POST_ROLL;
                            p.label = label;
                        }
                        _ => {
                            if let Some(p) = pending.take() {
                                save(p);
                            }
                            let at = SystemTime::now() - ago;
                            pending = Some(Pending { start: at - PRE_ROLL, first: now, deadline: now + POST_ROLL, label });
                        }
                    }
                }
            }
            Err(_) => {
                if let Some(mut child) = recorder.take() {
                    if let Some(p) = pending.take() {
                        save(p);
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    notify(Update::Recording(false));
                }
            }
        }
        if pending.as_ref().is_some_and(|p| Instant::now() >= p.deadline) {
            save(pending.take().unwrap());
        }
        thread::sleep(Duration::from_secs(1));
    }
}

fn show_notice(window: &AppWindow, text: &str) {
    window.set_notice(text.into());
    let weak = window.as_weak();
    slint::Timer::single_shot(Duration::from_secs(3), move || {
        if let Some(w) = weak.upgrade() {
            w.set_notice("".into());
        }
    });
}

fn refresh(window: &AppWindow, clips: &Path) {
    window.set_clips(Rc::new(slint::VecModel::from(load_clips(clips))).into());
}

fn main() -> Result<(), slint::PlatformError> {
    kill_children_on_exit();
    let clips = PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join("Videos").join("Autoclip");
    let _ = fs::create_dir_all(&clips);

    let window = AppWindow::new()?;
    let tray = Tray::new()?;
    refresh(&window, &clips);

    window.on_play(|path| {
        let _ = Command::new("explorer").arg(path.as_str()).spawn();
    });
    window.on_reveal(|path| {
        let _ = Command::new("explorer").raw_arg(format!("/select,\"{path}\"")).spawn();
    });
    let dir = clips.clone();
    window.on_open_folder(move || {
        let _ = Command::new("explorer").arg(&dir).spawn();
    });
    let weak = window.as_weak();
    window.on_copy(move |path| {
        let Some(w) = weak.upgrade() else { return };
        match copy_file_to_clipboard(Path::new(path.as_str())) {
            Ok(()) => show_notice(&w, "Kopiert, mit Strg+V in Discord einfügen"),
            Err(e) => show_notice(&w, &format!("Kopieren fehlgeschlagen: {e}")),
        }
    });
    let (weak, dir) = (window.as_weak(), clips.clone());
    window.on_remove(move |path| {
        let Some(w) = weak.upgrade() else { return };
        let mp4 = PathBuf::from(path.as_str());
        let thumb = mp4.with_extension("jpg");
        let files: Vec<PathBuf> = [mp4, thumb].into_iter().filter(|p| p.exists()).collect();
        show_notice(&w, if recycle(&files) { "In den Papierkorb verschoben" } else { "Löschen fehlgeschlagen" });
        refresh(&w, &dir);
    });

    let (weak, dir) = (window.as_weak(), clips.clone());
    tray.on_show_window(move || {
        if let Some(w) = weak.upgrade() {
            refresh(&w, &dir); // Clips können inzwischen im Explorer gelöscht oder hinzugefügt worden sein
            let _ = w.show();
        }
    });
    tray.on_quit(|| {
        let _ = slint::quit_event_loop();
    });

    let (weak, tray_weak, dir) = (window.as_weak(), tray.as_weak(), clips.clone());
    thread::spawn(move || {
        record_loop(dir.clone(), move |update| {
            let (dir, tray_weak) = (dir.clone(), tray_weak.clone());
            let _ = weak.upgrade_in_event_loop(move |w| {
                match update {
                    Update::Recording(on) => {
                        w.set_recording(on);
                        w.set_status(if on { "Aufnahme läuft" } else { "Wartet auf ein League-Spiel" }.into());
                        if let Some(t) = tray_weak.upgrade() {
                            t.set_recording(on);
                        }
                    }
                    Update::Saved(label) => {
                        refresh(&w, &dir);
                        show_notice(&w, &format!("{label} gespeichert"));
                    }
                    Update::Error(msg) => w.set_status(msg.into()),
                }
            });
        })
    });

    window.show()?;
    tray.show()?;
    slint::run_event_loop_until_quit()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
        "activePlayer": {"riotId": "Jonas#EUW", "riotIdGameName": "Jonas", "summonerName": "Jonas#EUW"},
        "allPlayers": [
            {"riotId": "Jonas#EUW", "riotIdGameName": "Jonas", "team": "ORDER"},
            {"riotId": "Gegner#EUW", "riotIdGameName": "Gegner", "team": "CHAOS"}
        ],
        "events": {"Events": [
            {"EventID": 0, "EventName": "GameStart", "EventTime": 0.1},
            {"EventID": 1, "EventName": "ChampionKill", "EventTime": 100.0, "KillerName": "Jonas", "VictimName": "Gegner", "Assisters": []},
            {"EventID": 2, "EventName": "ChampionKill", "EventTime": 110.0, "KillerName": "Gegner", "VictimName": "Jonas", "Assisters": []},
            {"EventID": 3, "EventName": "Multikill", "EventTime": 101.0, "KillerName": "jonas", "KillStreak": 2},
            {"EventID": 4, "EventName": "DragonKill", "EventTime": 120.0, "KillerName": "Gegner", "Assisters": ["Jonas#EUW"]},
            {"EventID": 5, "EventName": "Ace", "EventTime": 130.0, "AcingTeam": "CHAOS"},
            {"EventID": 6, "EventName": "GameEnd", "EventTime": 140.0, "Result": "Win"}
        ]},
        "gameData": {"gameTime": 141.0}
    }"#;

    #[test]
    fn finds_own_highlights_only() {
        let game: Game = serde_json::from_str(SAMPLE).unwrap();
        let labels: Vec<_> = game.events.list.iter().filter_map(|e| highlight(e, &game)).collect();
        assert_eq!(labels, ["Kill", "Doublekill", "Dragon", "Sieg"]);
    }

    #[test]
    fn watcher_skips_history_then_reports_new() {
        let mut game: Game = serde_json::from_str(SAMPLE).unwrap();
        let mut w = Watcher::default();
        assert!(w.poll(&game).is_empty(), "alte Events beim Einstieg ignorieren");
        assert!(w.poll(&game).is_empty(), "nichts doppelt melden");
        game.events.list.push(Event { event_id: 7, event_name: "ChampionKill".into(), event_time: 139.0, killer_name: "Jonas".into(), ..Default::default() });
        let hits = w.poll(&game);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0], (Duration::from_secs(2), "Kill".to_string()));
    }

    /// Echte Aufnahme mit Bildschirm, GPU und Sound: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn records_and_saves_a_clip() {
        let dir = std::env::temp_dir().join("autoclip-smoke");
        let buffer = dir.join("buffer");
        fs::create_dir_all(&dir).unwrap();
        let start = SystemTime::now();
        let mut child = start_recorder(&buffer).unwrap();
        thread::sleep(Duration::from_secs(7));
        let clip = save_clip(&buffer, &dir, start, "Smoke").unwrap();
        let _ = child.kill();
        assert!(fs::metadata(&clip).unwrap().len() > 100_000, "Clip zu klein: {}", clip.display());
    }

    /// Echte Zwischenablage und echter Papierkorb: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn copies_and_recycles_files() {
        let file = std::env::temp_dir().join("autoclip-clipboard-test.mp4");
        fs::write(&file, b"test").unwrap();
        copy_file_to_clipboard(&file).unwrap();
        let out = Command::new("powershell")
            .args(["-NoProfile", "-Command", "Get-Clipboard -Format FileDropList"])
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("autoclip-clipboard-test.mp4"));
        assert!(recycle(&[file.clone()]));
        assert!(!file.exists());
    }

    #[test]
    fn describes_clip_names() {
        assert_eq!(describe("2026-11-27_21-30-05_Pentakill"), ("Pentakill".into(), "27.11.2026 · 21:30".into()));
        assert_eq!(describe("eigenes-video"), ("eigenes-video".into(), String::new()));
    }

    #[test]
    fn picks_segments_from_start_in_order() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let s = |n: &str, secs: u64| (PathBuf::from(n), t + Duration::from_secs(secs));
        // Ringpuffer ist übergelaufen: seg00 ist das neueste.
        let segs = vec![s("seg00", 8), s("seg01", 2), s("seg02", 4), s("seg03", 6)];
        let picked = segments_since(segs, t + Duration::from_secs(3));
        assert_eq!(picked, [PathBuf::from("seg02"), PathBuf::from("seg03"), PathBuf::from("seg00")]);
    }
}
