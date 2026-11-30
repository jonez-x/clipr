//! Clipr: nimmt League of Legends im Hintergrund auf und speichert Highlights automatisch als MP4.
//!
//! FFmpeg nimmt Bild (ddagrab + NVENC) in einen 60-s-Ringpuffer aus 2-s-Segmenten auf.
//! Diese App liefert den Spielsound (WASAPI-Loopback), liest die League Live Client API
//! und klebt bei einem Highlight die passenden Segmente verlustfrei zu einem Clip zusammen.
//! Die UI (Slint, Software-Renderer) ist ein Tray-Icon plus Clip-Fenster bei Bedarf.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::{Deserialize, Serialize};
use std::cell::RefCell;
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

mod player;

/// Kommandozeilen-Tool (ffmpeg, ffprobe) ohne aufpoppendes Konsolenfenster.
fn tool(name: &str) -> Command {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = Command::new(name);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

fn ffmpeg() -> Command {
    tool("ffmpeg")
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
    champion_name: String,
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
        .args([
            "-c:v",
            "hevc_nvenc",
            "-preset",
            "p4",
            "-rc",
            "vbr",
            "-cq",
            "25",
            "-b:v",
            "0",
        ])
        .args(["-g", "120", "-c:a", "aac", "-b:a", "160k"])
        .args([
            "-f",
            "segment",
            "-segment_time",
            SEGMENT_SECS,
            "-segment_wrap",
            RING_SEGMENTS,
        ])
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
    let mode = wasapi::StreamMode::PollingShared {
        autoconvert: true,
        buffer_duration_hns: min_period * 10,
    };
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
fn segments_since(
    mut segs: Vec<(PathBuf, SystemTime)>,
    start: SystemTime,
) -> Vec<(PathBuf, SystemTime)> {
    segs.retain(|(_, modified)| *modified >= start);
    segs.sort_by_key(|(_, modified)| *modified);
    segs
}

/// Speichert den Clip und liefert Pfad und Startzeitpunkt (für die Position der Events im Clip).
fn save_clip(
    buffer: &Path,
    clips: &Path,
    start: SystemTime,
    label: &str,
) -> std::io::Result<(PathBuf, SystemTime)> {
    let segs = fs::read_dir(buffer)?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "ts"))
        .filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?)))
        .collect();
    let segs = segments_since(segs, start);
    // Ein Segment wird beim Abschließen geschrieben: sein Inhalt beginnt eine Segmentlänge vorher.
    let clip_start = segs
        .first()
        .ok_or_else(|| std::io::Error::other("keine Aufnahme im Puffer"))?
        .1
        - Duration::from_secs(SEGMENT_SECS.parse().unwrap_or(2));
    let list: String = segs
        .iter()
        .map(|(p, _)| format!("file '{}'\n", p.display()))
        .collect();
    let list_file = buffer.join("clip.txt");
    fs::write(&list_file, list)?;

    let out = clips.join(format!("{}_{label}.mp4", local_timestamp()));
    let status = ffmpeg()
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
        ])
        .arg(&list_file)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(&out)
        .status()?;
    if !status.success() {
        return Err(std::io::Error::other(format!(
            "ffmpeg concat fehlgeschlagen ({status})"
        )));
    }
    // Vorschaubild vom Highlight-Moment (kurz vor dem Nachlauf). Fehlt es, zeigt die UI eine leere Fläche.
    let _ = ffmpeg()
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-sseof",
            "-6",
            "-i",
        ])
        .arg(&out)
        .args(["-frames:v", "1", "-vf", "scale=480:-2", "-q:v", "5"])
        .arg(out.with_extension("jpg"))
        .status();
    Ok((out, clip_start))
}

// --- Spielprotokoll: ein JSON pro Match, Grundlage für die Timeline ---

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
struct GameLog {
    id: String, // Startzeit, z. B. 2026-11-27_21-03-10
    champion: String,
    result: String,
    length: f64, // Spielzeit in Sekunden
    events: Vec<LoggedEvent>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct LoggedEvent {
    game_time: f64,
    label: String,
    clip: String, // Dateiname im Clip-Ordner
    offset: f64,  // Sekunden ab Clip-Beginn
}

fn write_log(clips: &Path, log: &GameLog) {
    let dir = clips.join("games");
    let _ = fs::create_dir_all(&dir);
    if let Ok(json) = serde_json::to_vec_pretty(log) {
        let _ = fs::write(dir.join(format!("{}.json", log.id)), json);
    }
}

fn my_champion(game: &Game) -> String {
    let me = &game.active_player;
    game.all_players
        .iter()
        .find(|p| p.is(&me.riot_id) || p.is(&me.summoner_name))
        .map(|p| p.champion_name.clone())
        .unwrap_or_default()
}

/// 754.2 → "12:34"
fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Alle Spiele, neueste zuerst. Clips ohne Spielprotokoll (z. B. aus älteren Versionen) landen in „Einzelne Clips“.
fn load_games(clips: &Path) -> Vec<GameLog> {
    let mut games: Vec<GameLog> = fs::read_dir(clips.join("games"))
        .into_iter()
        .flatten()
        .filter_map(|e| serde_json::from_slice(&fs::read(e.ok()?.path()).ok()?).ok())
        .collect();
    for g in &mut games {
        g.events.retain(|e| clips.join(&e.clip).exists()); // im Explorer gelöschte Clips ausblenden
        g.events.sort_by(|a, b| a.game_time.total_cmp(&b.game_time));
    }
    games.retain(|g| !g.events.is_empty());
    games.sort_by(|a, b| b.id.cmp(&a.id));

    let known: std::collections::HashSet<&str> = games
        .iter()
        .flat_map(|g| g.events.iter().map(|e| e.clip.as_str()))
        .collect();
    let mut loose: Vec<String> = fs::read_dir(clips)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.ends_with(".mp4") && !known.contains(n.as_str()))
        .collect();
    loose.sort_by(|a, b| b.cmp(a));
    if !loose.is_empty() {
        let events = loose
            .into_iter()
            .map(|clip| LoggedEvent {
                game_time: 0.0,
                label: describe(clip.trim_end_matches(".mp4")).0,
                clip,
                offset: 0.0,
            })
            .collect();
        games.push(GameLog {
            events,
            ..Default::default()
        });
    }
    games
}

fn game_title(g: &GameLog) -> String {
    match (g.id.is_empty(), g.champion.is_empty(), g.result.is_empty()) {
        (true, ..) => "Einzelne Clips".into(),
        (_, true, true) => "League-Spiel".into(),
        (_, true, false) => g.result.clone(),
        (_, false, true) => g.champion.clone(),
        _ => format!("{} · {}", g.champion, g.result),
    }
}

fn game_meta(g: &GameLog) -> String {
    let n = g.events.len();
    let count = if n == 1 {
        "1 Highlight".to_string()
    } else {
        format!("{n} Highlights")
    };
    if g.id.is_empty() {
        return count;
    }
    let (_, when) = describe(&format!("{}_x", g.id));
    format!("{when} · {} · {count}", clock(g.length))
}

/// `2026-11-27_21-30-05_Pentakill` → ("Pentakill", "27.11.2026 · 21:30")
fn describe(stem: &str) -> (String, String) {
    let mut parts = stem.splitn(3, '_');
    let (date, time, label) = (parts.next(), parts.next(), parts.next());
    match (date.map(|d| d.split('-').collect::<Vec<_>>()), time, label) {
        (Some(d), Some(t), Some(label)) if d.len() == 3 && t.len() >= 5 => (
            label.to_string(),
            format!("{}.{}.{} · {}", d[2], d[1], d[0], t[..5].replace('-', ":")),
        ),
        _ => (stem.to_string(), String::new()),
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0, 0]).collect() // doppelt nullterminiert, wie Shell-APIs es wollen
}

/// Legt die Datei so in die Zwischenablage wie „Kopieren“ im Explorer, damit Strg+V in Discord sie hochlädt.
fn copy_file_to_clipboard(path: &Path) -> windows::core::Result<()> {
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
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
        let result =
            EmptyClipboard().and_then(|_| SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(mem.0))));
        let _ = CloseClipboard();
        if result.is_err() {
            let _ = GlobalFree(Some(mem)); // gehört nur bei Erfolg der Zwischenablage
        }
        result.map(|_| ())
    }
}

/// In den Papierkorb statt endgültig löschen.
fn recycle(paths: &[PathBuf]) -> bool {
    use windows::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_SILENT, SHFILEOPSTRUCTW, SHFileOperationW,
    };
    let mut from: Vec<u16> = paths
        .iter()
        .flat_map(|p| {
            let mut w = wide(p);
            w.pop();
            w
        })
        .collect();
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
        let Ok(job) = CreateJobObjectW(None, None) else {
            return;
        };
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
    events: Vec<(SystemTime, f64, String)>, // Zeitpunkt, Spielzeit, Label
}

enum Update {
    Recording(bool),
    Saved(String),
    Error(String),
}

/// Läuft im Hintergrund-Thread: wartet auf League, nimmt auf und speichert Highlights.
fn record_loop(clips: PathBuf, notify: impl Fn(Update)) {
    let buffer = std::env::temp_dir().join("clipr-buffer");
    // Die API läuft nur lokal mit Riots selbstsigniertem Zertifikat.
    // shortcut: Prüfung aus statt riotgames.pem zu pinnen, okay solange nur 127.0.0.1 angefragt wird.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .disable_verification(true)
                .build(),
        )
        .timeout_global(Some(Duration::from_secs(2)))
        .build()
        .into();

    let mut recorder: Option<Child> = None;
    let mut watcher = Watcher::default();
    let mut pending: Option<Pending> = None;
    let mut log: Option<GameLog> = None;
    let save =
        |log: &mut Option<GameLog>, p: Pending| match save_clip(&buffer, &clips, p.start, &p.label)
        {
            Ok((path, clip_start)) => {
                if let Some(log) = log.as_mut() {
                    let clip = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    for (at, game_time, label) in p.events {
                        let offset = at
                            .duration_since(clip_start)
                            .unwrap_or_default()
                            .as_secs_f64();
                        log.events.push(LoggedEvent {
                            game_time,
                            label,
                            clip: clip.clone(),
                            offset,
                        });
                    }
                    write_log(&clips, log);
                }
                notify(Update::Saved(p.label));
            }
            Err(e) => notify(Update::Error(format!("Clip fehlgeschlagen: {e}"))),
        };

    loop {
        let game = agent
            .get(API)
            .call()
            .and_then(|mut r| r.body_mut().read_json::<Game>());
        match game {
            Ok(game) => {
                if recorder.is_none() {
                    match start_recorder(&buffer) {
                        Ok(child) => {
                            recorder = Some(child);
                            watcher = Watcher::default();
                            log = Some(GameLog {
                                id: local_timestamp(),
                                ..Default::default()
                            });
                            notify(Update::Recording(true));
                        }
                        Err(e) => {
                            notify(Update::Error(format!(
                                "FFmpeg startet nicht, ist es installiert? ({e})"
                            )));
                            return;
                        }
                    }
                }
                if let Some(log) = log.as_mut() {
                    log.length = game.game_data.game_time;
                    if log.champion.is_empty() {
                        log.champion = my_champion(&game);
                    }
                    if let Some(end) = game.events.list.iter().find(|e| e.event_name == "GameEnd") {
                        log.result = if end.result == "Win" {
                            "Sieg"
                        } else {
                            "Niederlage"
                        }
                        .into();
                    }
                }
                for (ago, label) in watcher.poll(&game) {
                    let now = Instant::now();
                    let at = SystemTime::now() - ago;
                    let event = (
                        at,
                        game.game_data.game_time - ago.as_secs_f64(),
                        label.clone(),
                    );
                    match &mut pending {
                        // Kill → Doublekill → Ace: ein Clip statt drei.
                        Some(p) if p.first.elapsed() < MAX_MERGE => {
                            p.deadline = now + POST_ROLL;
                            p.label = label;
                            p.events.push(event);
                        }
                        _ => {
                            if let Some(p) = pending.take() {
                                save(&mut log, p);
                            }
                            pending = Some(Pending {
                                start: at - PRE_ROLL,
                                first: now,
                                deadline: now + POST_ROLL,
                                label,
                                events: vec![event],
                            });
                        }
                    }
                }
            }
            Err(_) => {
                if let Some(mut child) = recorder.take() {
                    if let Some(p) = pending.take() {
                        save(&mut log, p);
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    // Endstand (Länge, Ergebnis) festhalten, aber nur für Spiele mit Highlights.
                    if let Some(l) = log.take().filter(|l| !l.events.is_empty()) {
                        write_log(&clips, &l);
                    }
                    notify(Update::Recording(false));
                }
            }
        }
        if pending
            .as_ref()
            .is_some_and(|p| Instant::now() >= p.deadline)
        {
            save(&mut log, pending.take().unwrap());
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

/// Zustand im UI-Thread: geladene Spiele und die laufende Wiedergabe.
#[derive(Default)]
struct State {
    games: Vec<GameLog>,
    clip: Option<(PathBuf, player::ClipInfo)>,
    playback: Option<player::Playback>,
}

struct App {
    window: slint::Weak<AppWindow>,
    clips: PathBuf,
    state: RefCell<State>,
}

impl App {
    fn window(&self) -> AppWindow {
        self.window
            .upgrade()
            .expect("Fenster lebt so lange wie die App")
    }

    /// Spiele neu einlesen und die Auswahl möglichst behalten.
    fn reload(self: &Rc<Self>) {
        let games = load_games(&self.clips);
        let w = self.window();
        w.set_games(
            Rc::new(slint::VecModel::from(
                games
                    .iter()
                    .map(|g| GameItem {
                        title: game_title(g).into(),
                        meta: describe(&format!("{}_x", g.id)).1.into(),
                    })
                    .collect::<Vec<_>>(),
            ))
            .into(),
        );
        let keep = w
            .get_selected_game()
            .clamp(0, games.len().saturating_sub(1) as i32);
        self.state.borrow_mut().games = games;
        self.select_game(keep, false);
    }

    fn select_game(self: &Rc<Self>, index: i32, reset: bool) {
        let w = self.window();
        let state = self.state.borrow();
        let Some(game) = state.games.get(index as usize) else {
            return;
        };
        w.set_selected_game(index);
        w.set_game_title(game_title(game).into());
        w.set_game_meta(game_meta(game).into());
        // Ohne Spielprotokoll gibt es keine Spielzeit: dann die Clips gleichmäßig auf der Leiste verteilen.
        let timed = game.length > 0.0;
        w.set_game_length(
            if timed {
                clock(game.length)
            } else {
                String::new()
            }
            .into(),
        );
        let n = game.events.len() as f64;
        let events: Vec<EventItem> = game
            .events
            .iter()
            .enumerate()
            .map(|(i, e)| EventItem {
                time: if timed {
                    clock(e.game_time)
                } else {
                    String::new()
                }
                .into(),
                label: e.label.clone().into(),
                path: self.clips.join(&e.clip).to_string_lossy().as_ref().into(),
                offset: e.offset as f32,
                pos: if timed {
                    (e.game_time / game.length).clamp(0.0, 1.0)
                } else {
                    (i as f64 + 0.5) / n
                } as f32,
            })
            .collect();
        let count = events.len() as i32;
        w.set_events(Rc::new(slint::VecModel::from(events)).into());
        drop(state);
        let current = w.get_selected_event();
        if reset || current < 0 || current >= count {
            self.select_event(if count > 0 { 0 } else { -1 }, false);
        }
    }

    /// Lädt den Clip des Highlights; `play` startet kurz vor dem Moment, sonst nur ein Standbild.
    fn select_event(self: &Rc<Self>, index: i32, play: bool) {
        let w = self.window();
        w.set_selected_event(index);
        let mut state = self.state.borrow_mut();
        state.playback = None;
        w.set_playing(false);
        let Some(event) = state
            .games
            .get(w.get_selected_game() as usize)
            .and_then(|g| g.events.get(index as usize))
            .cloned()
        else {
            w.set_frame(Default::default());
            w.set_duration(0.0);
            w.set_position(0.0);
            w.set_clip_marks(Default::default());
            state.clip = None;
            return;
        };
        let path = self.clips.join(&event.clip);
        let Some(info) = player::probe(&path) else {
            drop(state);
            show_notice(&w, "Clip lässt sich nicht lesen");
            return;
        };
        let game = &state.games[w.get_selected_game() as usize];
        let marks: Vec<f32> = game
            .events
            .iter()
            .filter(|e| e.clip == event.clip && info.duration > 0.0)
            .map(|e| (e.offset / info.duration).clamp(0.0, 1.0) as f32)
            .collect();
        w.set_clip_marks(Rc::new(slint::VecModel::from(marks)).into());
        w.set_duration(info.duration as f32);
        state.clip = Some((path, info));
        drop(state);
        let from = (event.offset - 3.0).max(0.0); // direkt vor die Aktion springen
        self.play_from(from, play);
    }

    fn play_from(self: &Rc<Self>, from: f64, play: bool) {
        let w = self.window();
        let mut state = self.state.borrow_mut();
        state.playback = None; // alte Wiedergabe stoppen, bevor die neue startet
        let Some((path, info)) = &state.clip else {
            return;
        };
        w.set_position(from as f32);
        let weak = self.window.clone();
        let on_frame = move |img: slint::Image, pos: f64| {
            if let Some(w) = weak.upgrade() {
                w.set_frame(img);
                w.set_position(pos as f32);
            }
        };
        let weak = self.window.clone();
        let on_end = move || {
            if let Some(w) = weak.upgrade() {
                w.set_playing(false);
            }
        };
        match player::start(path, info, from, !play, on_frame, on_end) {
            Ok(p) => {
                state.playback = Some(p);
                w.set_playing(play);
            }
            Err(e) => {
                drop(state);
                show_notice(&w, &format!("Wiedergabe fehlgeschlagen: {e}"));
            }
        }
    }

    fn toggle_play(self: &Rc<Self>) {
        let w = self.window();
        if w.get_playing() {
            self.state.borrow_mut().playback = None;
            w.set_playing(false);
        } else {
            let pos = w.get_position() as f64;
            let at_end = pos >= w.get_duration() as f64 - 0.2;
            self.play_from(if at_end { 0.0 } else { pos }, true);
        }
    }

    fn stop(&self) {
        self.state.borrow_mut().playback = None;
        if let Some(w) = self.window.upgrade() {
            w.set_playing(false);
        }
    }
}

/// Windows 11: abgerundete Ecken und Schatten auch ohne Systemrahmen.
/// winit legt das native Fenster erst einige Event-Runden nach `show()` an: so lange nachfragen (max. 2 s).
fn round_corners(window: &AppWindow) {
    try_round_corners(window.as_weak(), 40);
}

fn try_round_corners(weak: slint::Weak<AppWindow>, tries_left: u32) {
    use windows::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    slint::Timer::single_shot(Duration::from_millis(50), move || {
        match weak.upgrade().and_then(|w| hwnd(&w)) {
            Some(hwnd) => {
                let pref = DWMWCP_ROUND;
                unsafe {
                    let _ = DwmSetWindowAttribute(
                        hwnd,
                        DWMWA_WINDOW_CORNER_PREFERENCE,
                        &pref as *const _ as *const _,
                        std::mem::size_of_val(&pref) as u32,
                    );
                }
            }
            None if tries_left > 0 => try_round_corners(weak, tries_left - 1),
            None => {}
        }
    });
}

fn hwnd(window: &AppWindow) -> Option<windows::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match window
        .window()
        .window_handle()
        .window_handle()
        .ok()?
        .as_raw()
    {
        RawWindowHandle::Win32(h) => Some(windows::Win32::Foundation::HWND(h.hwnd.get() as *mut _)),
        _ => None,
    }
}

/// Übergibt einen Mausdruck an Windows, als wäre er auf Titelleiste oder Rahmen gefallen.
fn native_frame_drag(window: &AppWindow, hit_test: usize) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
    use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_NCLBUTTONDOWN};
    let Some(hwnd) = hwnd(window) else { return };
    unsafe {
        let _ = ReleaseCapture();
        SendMessageW(
            hwnd,
            WM_NCLBUTTONDOWN,
            Some(WPARAM(hit_test)),
            Some(LPARAM(0)),
        );
    }
}

fn main() -> Result<(), slint::PlatformError> {
    kill_children_on_exit();
    let clips = PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default())
        .join("Videos")
        .join("Clipr");
    let _ = fs::create_dir_all(&clips);

    let window = AppWindow::new()?;
    let tray = Tray::new()?;
    let app = Rc::new(App {
        window: window.as_weak(),
        clips: clips.clone(),
        state: RefCell::default(),
    });
    app.reload();

    let a = app.clone();
    window.on_select_game(move |i| a.select_game(i, true));
    let a = app.clone();
    window.on_select_event(move |i| a.select_event(i, true));
    let a = app.clone();
    window.on_toggle_play(move || a.toggle_play());
    let a = app.clone();
    window.on_seek(move |pos| {
        let playing = a.window().get_playing();
        a.play_from(pos as f64, playing);
    });
    window.on_reveal(|path| {
        let _ = Command::new("explorer")
            .raw_arg(format!("/select,\"{path}\""))
            .spawn();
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
    let a = app.clone();
    window.on_remove(move |path| {
        a.stop(); // FFmpeg hält die Datei offen, solange sie läuft
        let mp4 = PathBuf::from(path.as_str());
        let files: Vec<PathBuf> = [mp4.clone(), mp4.with_extension("jpg")]
            .into_iter()
            .filter(|p| p.exists())
            .collect();
        let ok = recycle(&files);
        a.reload();
        show_notice(
            &a.window(),
            if ok {
                "In den Papierkorb verschoben"
            } else {
                "Löschen fehlgeschlagen"
            },
        );
    });
    let a = app.clone();
    window.window().on_close_requested(move || {
        a.stop(); // versteckt im Tray soll nichts mehr dekodieren
        slint::CloseRequestResponse::HideWindow
    });

    let (a, weak) = (app.clone(), window.as_weak());
    tray.on_show_window(move || {
        if let Some(w) = weak.upgrade() {
            a.reload(); // Clips können inzwischen im Explorer gelöscht oder hinzugefügt worden sein
            let _ = w.show();
            round_corners(&w);
        }
    });
    tray.on_quit(|| {
        let _ = slint::quit_event_loop();
    });

    let (weak, tray_weak, dir) = (window.as_weak(), tray.as_weak(), clips.clone());
    thread::spawn(move || {
        record_loop(dir, move |update| {
            let tray_weak = tray_weak.clone();
            let _ = weak.upgrade_in_event_loop(move |w| match update {
                Update::Recording(on) => {
                    w.set_recording(on);
                    w.set_status(
                        if on {
                            "Aufnahme läuft"
                        } else {
                            "Wartet auf ein League-Spiel"
                        }
                        .into(),
                    );
                    if let Some(t) = tray_weak.upgrade() {
                        t.set_recording(on);
                    }
                }
                Update::Saved(label) => {
                    w.invoke_reload();
                    show_notice(&w, &format!("{label} gespeichert"));
                }
                Update::Error(msg) => w.set_status(msg.into()),
            });
        })
    });
    let a = app.clone();
    window.on_reload(move || a.reload());

    let a = app.clone();
    window.on_step(move |delta| {
        let w = a.window();
        let next = w.get_selected_event() + delta;
        if (0..slint::Model::row_count(&w.get_events()) as i32).contains(&next) {
            a.select_event(next, true);
        }
    });

    // Eigene Titelleiste: Verschieben und Größe ändern übernimmt Windows selbst (inkl. Andocken an Bildschirmränder).
    const HTCAPTION: usize = 2;
    let weak = window.as_weak();
    window.on_drag_window(move || {
        if let Some(w) = weak.upgrade() {
            native_frame_drag(&w, HTCAPTION);
        }
    });
    let weak = window.as_weak();
    window.on_resize(move |direction| {
        // Reihenfolge wie in der UI: O, N, NO, NW, S, SO, SW, W → Windows-Hit-Test-Codes
        const HIT: [usize; 8] = [11, 12, 14, 13, 15, 17, 16, 10];
        if let Some(w) = weak.upgrade() {
            native_frame_drag(&w, HIT[direction.clamp(0, 7) as usize]);
        }
    });
    let weak = window.as_weak();
    window.on_minimize(move || {
        if let Some(w) = weak.upgrade() {
            w.window().set_minimized(true);
        }
    });
    let weak = window.as_weak();
    window.on_toggle_maximize(move || {
        if let Some(w) = weak.upgrade() {
            let max = !w.window().is_maximized();
            w.window().set_maximized(max);
            w.set_zoomed(max);
        }
    });
    let a = app.clone();
    window.on_close_window(move || {
        a.stop(); // versteckt im Tray soll nichts mehr dekodieren
        let _ = a.window().hide();
    });

    window.show()?;
    round_corners(&window);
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
        let labels: Vec<_> = game
            .events
            .list
            .iter()
            .filter_map(|e| highlight(e, &game))
            .collect();
        assert_eq!(labels, ["Kill", "Doublekill", "Dragon", "Sieg"]);
    }

    #[test]
    fn watcher_skips_history_then_reports_new() {
        let mut game: Game = serde_json::from_str(SAMPLE).unwrap();
        let mut w = Watcher::default();
        assert!(
            w.poll(&game).is_empty(),
            "alte Events beim Einstieg ignorieren"
        );
        assert!(w.poll(&game).is_empty(), "nichts doppelt melden");
        game.events.list.push(Event {
            event_id: 7,
            event_name: "ChampionKill".into(),
            event_time: 139.0,
            killer_name: "Jonas".into(),
            ..Default::default()
        });
        let hits = w.poll(&game);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0], (Duration::from_secs(2), "Kill".to_string()));
    }

    /// Echte Aufnahme mit Bildschirm, GPU und Sound: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn records_and_saves_a_clip() {
        let dir = std::env::temp_dir().join("clipr-smoke");
        let buffer = dir.join("buffer");
        fs::create_dir_all(&dir).unwrap();
        let start = SystemTime::now();
        let mut child = start_recorder(&buffer).unwrap();
        thread::sleep(Duration::from_secs(7));
        let (clip, _) = save_clip(&buffer, &dir, start, "Smoke").unwrap();
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            fs::metadata(&clip).unwrap().len() > 100_000,
            "Clip zu klein: {}",
            clip.display()
        );
    }

    /// Echte Zwischenablage und echter Papierkorb: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn copies_and_recycles_files() {
        let file = std::env::temp_dir().join("clipr-clipboard-test.mp4");
        fs::write(&file, b"test").unwrap();
        copy_file_to_clipboard(&file).unwrap();
        let out = Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "Get-Clipboard -Format FileDropList",
            ])
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("clipr-clipboard-test.mp4"));
        assert!(recycle(std::slice::from_ref(&file)));
        assert!(!file.exists());
    }

    #[test]
    fn describes_clip_names() {
        assert_eq!(
            describe("2026-11-27_21-30-05_Pentakill"),
            ("Pentakill".into(), "27.11.2026 · 21:30".into())
        );
        assert_eq!(
            describe("eigenes-video"),
            ("eigenes-video".into(), String::new())
        );
    }

    #[test]
    fn picks_segments_from_start_in_order() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let s = |n: &str, secs: u64| (PathBuf::from(n), t + Duration::from_secs(secs));
        // Ringpuffer ist übergelaufen: seg00 ist das neueste.
        let segs = vec![s("seg00", 8), s("seg01", 2), s("seg02", 4), s("seg03", 6)];
        let picked = segments_since(segs, t + Duration::from_secs(3));
        assert_eq!(picked, [s("seg02", 4), s("seg03", 6), s("seg00", 8)]);
    }

    #[test]
    fn formats_game_clock_and_titles() {
        assert_eq!(clock(754.9), "12:34");
        assert_eq!(clock(5.0), "0:05");
        let mut g = GameLog {
            id: "2026-11-27_21-03-10".into(),
            length: 1930.0,
            ..Default::default()
        };
        assert_eq!(game_title(&g), "League-Spiel");
        g.champion = "Ahri".into();
        g.result = "Sieg".into();
        assert_eq!(game_title(&g), "Ahri · Sieg");
        g.events.push(LoggedEvent {
            game_time: 1.0,
            label: "Kill".into(),
            clip: "a.mp4".into(),
            offset: 15.0,
        });
        assert_eq!(game_meta(&g), "27.11.2026 · 21:03 · 32:10 · 1 Highlight");
    }

    #[test]
    fn loads_games_and_loose_clips() {
        let dir = std::env::temp_dir().join("clipr-library-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for name in [
            "2026-11-27_21-10-00_Kill.mp4",
            "2026-11-27_21-20-00_Ace.mp4",
            "2026-01-01_10-00-00_Alt.mp4",
        ] {
            fs::write(dir.join(name), b"").unwrap();
        }
        let ev = |t: f64, l: &str, c: &str| LoggedEvent {
            game_time: t,
            label: l.into(),
            clip: c.into(),
            offset: 15.0,
        };
        let log = GameLog {
            id: "2026-11-27_21-03-10".into(),
            champion: "Ahri".into(),
            result: "Sieg".into(),
            length: 1900.0,
            // unsortiert und mit einem Clip, der inzwischen gelöscht wurde
            events: vec![
                ev(900.0, "Ace", "2026-11-27_21-20-00_Ace.mp4"),
                ev(300.0, "Kill", "2026-11-27_21-10-00_Kill.mp4"),
                ev(400.0, "Weg", "weg.mp4"),
            ],
        };
        write_log(&dir, &log);

        let games = load_games(&dir);
        assert_eq!(games.len(), 2);
        let labels: Vec<_> = games[0].events.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, ["Kill", "Ace"]);
        assert_eq!(game_title(&games[1]), "Einzelne Clips");
        assert_eq!(games[1].events[0].label, "Alt");
    }
}
