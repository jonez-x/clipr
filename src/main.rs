//! Clipr: nimmt League of Legends, Counter-Strike 2, Rainbow Six Siege und Teamfight Tactics im Hintergrund auf und speichert Highlights automatisch als MP4.
//!
//! FFmpeg nimmt Bild (ddagrab + NVENC) in einen 60-s-Ringpuffer aus 2-s-Segmenten auf.
//! Diese App liefert den Spielsound (WASAPI-Loopback), liest die League Live Client API
//! und klebt bei einem Highlight die passenden Segmente verlustfrei zu einem Clip zusammen.
//! Die UI (Slint, Software-Renderer) ist ein Tray-Icon plus Clip-Fenster bei Bedarf.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

slint::include_modules!();

mod cs2;
mod discord;
mod games;
mod hotkey;
mod log;
mod player;
mod tft;
mod update;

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
const RING_SEGMENTS: &str = "45"; // 45 × 2 s = 90 s Puffer: reicht für 30 s Vorlauf + 40 s Zusammenfassen + 15 s Nachlauf
const MAX_MERGE: Duration = Duration::from_secs(40);
const GAME_OVER_AFTER: u32 = 5; // so viele API-Fehlschläge in Folge gelten als Spielende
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
    victim_name: String,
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
        "ChampionKill" if ev.assisters.iter().any(|a| me.is(a)) => "Assist",
        "ChampionKill" if me.is(&ev.victim_name) => "Tod",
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

/// Ausschnitt eines Monitors, wie `ddagrab` ihn erwartet.
#[derive(Debug, PartialEq)]
struct Region {
    output: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

/// Rechteck als (links, oben, rechts, unten) in Desktop-Pixeln.
type Rect = (i32, i32, i32, i32);

/// Fensterinhalt relativ zum Monitor, auf den Monitor begrenzt und mit geraden Maßen (für den Encoder).
fn crop_to_monitor(window: Rect, monitor: Rect, output: u32) -> Option<Region> {
    let (l, t) = (window.0.max(monitor.0), window.1.max(monitor.1));
    let (r, b) = (window.2.min(monitor.2), window.3.min(monitor.3));
    let (w, h) = ((r - l) & !1, (b - t) & !1);
    (w >= 64 && h >= 64).then_some(Region {
        output,
        x: l - monitor.0,
        y: t - monitor.1,
        w,
        h,
    })
}

/// Fenster des laufenden Spiels: League (nicht der Client), Counter-Strike 2, Rainbow Six Siege oder TFT.
fn game_window() -> Option<windows::Win32::Foundation::HWND> {
    use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
    use windows::core::w;
    unsafe {
        FindWindowW(w!("RiotWindowClass"), None)
            .or_else(|_| FindWindowW(None, w!("League of Legends (TM) Client")))
            .or_else(|_| FindWindowW(None, w!("Counter-Strike 2")))
            .ok()
            .or_else(games::siege_window)
            .or_else(games::tft_window)
    }
}

/// Sucht das Spielfenster, damit nur das Spiel aufgenommen wird und nicht Discord oder der Browser daneben.
/// shortcut: Bereich wird beim Spielstart festgelegt, Verschieben des Fensters im Spiel wird nicht nachgeführt.
fn game_region() -> Option<Region> {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    use windows::Win32::Graphics::Gdi::{
        ClientToScreen, MONITOR_DEFAULTTONEAREST, MonitorFromWindow,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    let hwnd = game_window()?;
    unsafe {
        let mut client = RECT::default();
        GetClientRect(hwnd, &mut client).ok()?;
        let mut origin = POINT::default();
        ClientToScreen(hwnd, &mut origin).as_bool().then_some(())?;
        let window = (
            origin.x,
            origin.y,
            origin.x + client.right,
            origin.y + client.bottom,
        );

        // ddagrab zählt die Ausgänge der ersten Grafikkarte: den passenden zum Fenster suchen.
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let adapter = CreateDXGIFactory1::<IDXGIFactory1>()
            .ok()?
            .EnumAdapters1(0)
            .ok()?;
        (0..16).find_map(|i| {
            let desc = adapter.EnumOutputs(i).ok()?.GetDesc().ok()?;
            let m = desc.DesktopCoordinates;
            (desc.Monitor == monitor)
                .then(|| crop_to_monitor(window, (m.left, m.top, m.right, m.bottom), i))?
        })
    }
}

fn start_recorder(buffer: &Path, settings: &Settings) -> std::io::Result<Child> {
    let _ = fs::remove_dir_all(buffer);
    fs::create_dir_all(buffer)?;
    let fps = if settings.fps == 30 { 30 } else { 60 };
    let region = game_region();
    let grab = match &region {
        Some(r) => format!(
            "ddagrab=framerate={fps}:output_idx={}:offset_x={}:offset_y={}:video_size={}x{}",
            r.output, r.x, r.y, r.w, r.h
        ),
        None => format!("ddagrab=framerate={fps}"), // kein Spielfenster gefunden: ganzer Hauptmonitor
    };
    // Auf der Grafikkarte nach NV12 wandeln (und auf Wunsch verkleinern): alle drei Encoder nehmen das direkt,
    // die CPU fasst kein Bild an.
    let height = [0, 1080, 720][settings.resolution.clamp(0, 2) as usize];
    // Breite folgt dem Seitenverhältnis, gerade für den Encoder; nur verkleinern, nie vergrößern.
    let scale = if height > 0 && region.as_ref().is_none_or(|r| r.h > height) {
        format!("scale_d3d11=width=trunc(iw*{height}/ih/2)*2:height={height}:format=nv12")
    } else {
        "scale_d3d11=format=nv12".into()
    };
    // HEVC statt H.264: H.264-NVENC schafft nur 4096 px Breite, Ultrawide-Monitore sind breiter.
    let vendor = chosen_vendor(settings);
    let filter = match vendor {
        Vendor::Intel => format!("{scale},hwmap=derive_device=qsv,format=qsv"),
        _ => scale,
    };
    log::line(format!(
        "Aufnahme startet: {} ({}), Bereich {}, {fps} fps, Höhe {}, Qualität {}, Ton {}{}",
        vendor.name(),
        if settings.encoder == 0 {
            "automatisch"
        } else {
            "gewählt"
        },
        region
            .as_ref()
            .map_or("ganzer Hauptmonitor".into(), |r| format!(
                "Monitor {} {}x{} bei {},{}",
                r.output, r.w, r.h, r.x, r.y
            )),
        if height > 0 {
            height.to_string()
        } else {
            "nativ".into()
        },
        settings.quality,
        if settings.game_audio_only {
            "nur Spiel"
        } else {
            "alles"
        },
        if settings.microphone {
            " + Mikrofon"
        } else {
            ""
        },
    ));
    let mut child = ffmpeg()
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i", &grab])
        .args(["-f", "f32le", "-ar", "48000", "-ac", "2", "-i", "pipe:0"])
        .args(["-map", "0:v", "-map", "1:a", "-vf", &filter])
        .args(vendor.encoder_args(settings.quality, 2 * fps))
        .args(["-c:a", "aac", "-b:a", "160k"])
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
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr = child.stderr.take().expect("stderr ist piped");
    thread::spawn(move || {
        use std::io::BufRead;
        for l in std::io::BufReader::new(stderr)
            .lines()
            .map_while(Result::ok)
        {
            log::line(format!("FFmpeg: {l}"));
        }
    });
    let stdin = child.stdin.take().expect("stdin ist piped");
    let game_only = settings.game_audio_only;
    let mic = settings.microphone.then(|| settings.mic_device.clone());
    thread::spawn(move || {
        if let Err(e) = pump_audio(stdin, game_only, mic) {
            log::line(format!("Audio gestoppt: {e}"));
        }
    });
    Ok(child)
}

/// Schickt den Ton als rohes PCM an FFmpeg: den Spielsound (nur das Spiel oder alles, was Windows ausgibt)
/// und auf Wunsch das Mikrofon dazugemischt. `mic`: Geräte-ID, leer = Standardmikrofon.
fn pump_audio(
    mut out: impl Write + Send + 'static,
    game_only: bool,
    mic: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    // Schreiben an FFmpeg kann kurz blockieren. Läuft es im selben Thread wie das Lesen, läuft der
    // WASAPI-Puffer über und Ton geht verloren (hörbar als Abhacken). Darum eigener Schreib-Thread.
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        for chunk in rx {
            if out.write_all(&chunk).is_err() {
                break; // FFmpeg beendet
            }
        }
    });
    let mic = mic.map(|id| {
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let weak = Arc::downgrade(&queue);
        thread::spawn(move || capture_microphone(&id, weak));
        queue
    });

    wasapi::initialize_mta().ok()?;
    let start = Instant::now();
    let mut sent = 0usize; // Frames
    loop {
        match capture_output(&tx, start, &mut sent, game_only, mic.as_deref()) {
            Ok(()) => return Ok(()), // Schreib-Thread ist weg, FFmpeg wurde beendet
            Err(e) => log::line(format!("Audiogerät gewechselt oder weg, öffne neu: {e}")),
        }
        // Headset eingesteckt, Gerät gewechselt oder getrennt: Stille liefern, bis ein Gerät da ist,
        // sonst laufen Ton und Bild auseinander. Danach das neue Standardgerät öffnen.
        thread::sleep(Duration::from_millis(500));
        let due = frames_due(start);
        if due > sent {
            if tx.send(vec![0; (due - sent) * FRAME_BYTES]).is_err() {
                return Ok(());
            }
            sent = due;
        }
    }
}

fn frames_due(start: Instant) -> usize {
    (start.elapsed().as_secs_f64() * SAMPLE_RATE as f64) as usize
}

fn stream_format() -> wasapi::WaveFormat {
    wasapi::WaveFormat::new(32, 32, wasapi::SampleType::Float, SAMPLE_RATE, 2, None)
}

/// Prozess-ID des Spiels, über sein Fenster.
fn game_pid() -> Option<u32> {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let hwnd = game_window()?;
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

/// Nimmt den Spielton auf, bis das Gerät wechselt oder verschwindet (dann `Err`).
/// Nur-Spiel nutzt Windows' Prozess-Loopback (ab Windows 10 2004); geht das nicht, alles vom Standardgerät.
/// `Ok` heißt: der Schreib-Thread ist weg, die Aufnahme ist vorbei.
fn capture_output(
    tx: &std::sync::mpsc::Sender<Vec<u8>>,
    start: Instant,
    sent: &mut usize,
    game_only: bool,
    mic: Option<&Mutex<VecDeque<f32>>>,
) -> Result<(), Box<dyn std::error::Error>> {
    let enumerator = wasapi::DeviceEnumerator::new()?;
    let buffer_duration_hns = 2_000_000; // 200 ms Puffer: genug Reserve, falls ein Durchlauf länger dauert
    let process = game_only.then(game_pid).flatten().and_then(|pid| {
        let mut client = wasapi::AudioClient::new_application_loopback_client(pid, true).ok()?;
        // Prozess-Loopback geht nur ereignisgesteuert; gelesen wird trotzdem im Takt unten.
        let mode = wasapi::StreamMode::EventsShared {
            autoconvert: true,
            buffer_duration_hns,
        };
        client
            .initialize_client(&stream_format(), wasapi::Direction::Capture, mode, None)
            .ok()?;
        let event = client.set_get_eventhandle().ok()?;
        Some((client, event))
    });
    // Beim Prozess-Loopback folgt Windows selbst dem Standardgerät, sonst müssen wir nachsehen.
    let (client, _event, watched) = match process {
        Some((client, event)) => (client, Some(event), None),
        None => {
            let device = enumerator.get_default_device(wasapi::Direction::Render)?;
            let mut client = device.get_iaudioclient()?;
            let mode = wasapi::StreamMode::PollingShared {
                autoconvert: true,
                buffer_duration_hns,
            };
            // Capture auf einem Render-Gerät = Loopback.
            client.initialize_client(&stream_format(), wasapi::Direction::Capture, mode, None)?;
            (client, None, Some(device.get_id()?))
        }
    };
    let capture = client.get_audiocaptureclient()?;
    client.start_stream()?;

    let mut queue = VecDeque::new();
    for tick in 1u32.. {
        thread::sleep(Duration::from_millis(10));
        // Wechselt nur das Standardgerät, liefert das alte weiter Daten (aber ohne Spielton): darum nachsehen.
        if tick % 200 == 0
            && let Some(id) = &watched
            && enumerator
                .get_default_device(wasapi::Direction::Render)?
                .get_id()?
                != *id
        {
            return Err("Standardgerät gewechselt".into());
        }
        loop {
            let before = queue.len();
            capture.read_from_device_to_deque(&mut queue)?;
            if queue.len() == before {
                break;
            }
        }
        // Bei Stille liefert Loopback gar nichts: mit Nullen auffüllen, sonst läuft der Ton dem Bild davon.
        let due = frames_due(start);
        let have = *sent + queue.len() / FRAME_BYTES;
        if due > have + SAMPLE_RATE / 10 {
            queue.resize(queue.len() + (due - have) * FRAME_BYTES, 0);
        }
        *sent += queue.len() / FRAME_BYTES;
        let mut chunk: Vec<u8> = queue.drain(..).collect();
        if let Some(mic) = mic {
            mix(&mut chunk, &mut mic.lock().unwrap());
        }
        if tx.send(chunk).is_err() {
            return Ok(());
        }
    }
    Ok(())
}

/// Addiert Mikrofon-Samples auf den Spielton (beides f32). Fehlt Mikrofonton, bleibt der Rest, wie er ist.
fn mix(chunk: &mut [u8], mic: &mut VecDeque<f32>) {
    for sample in chunk.as_chunks_mut::<4>().0 {
        let Some(m) = mic.pop_front() else { break };
        *sample = (f32::from_le_bytes(*sample) + m)
            .clamp(-1.0, 1.0)
            .to_le_bytes();
    }
}

/// Liest das Mikrofon nach `queue`, solange die Aufnahme sie hält. Gerät weg: neu versuchen.
/// shortcut: Mikrofon und Spielton laufen auf getrennten Uhren; mehr als 200 ms Vorsprung werden verworfen
/// statt nachgeregelt, reicht für Clips von unter zwei Minuten.
fn capture_microphone(id: &str, queue: std::sync::Weak<Mutex<VecDeque<f32>>>) {
    let _ = wasapi::initialize_mta();
    let limit = SAMPLE_RATE * 2 / 5; // 200 ms in Samples (Stereo)
    let run = || -> Result<(), Box<dyn std::error::Error>> {
        let enumerator = wasapi::DeviceEnumerator::new()?;
        let device = if id.is_empty() {
            enumerator.get_default_device(wasapi::Direction::Capture)?
        } else {
            enumerator.get_device(id)?
        };
        let mut client = device.get_iaudioclient()?;
        let mode = wasapi::StreamMode::PollingShared {
            autoconvert: true,
            buffer_duration_hns: 2_000_000,
        };
        client.initialize_client(&stream_format(), wasapi::Direction::Capture, mode, None)?;
        let capture = client.get_audiocaptureclient()?;
        client.start_stream()?;
        let mut bytes = VecDeque::new();
        loop {
            thread::sleep(Duration::from_millis(10));
            capture.read_from_device_to_deque(&mut bytes)?;
            let Some(queue) = queue.upgrade() else {
                return Ok(());
            };
            let mut q = queue.lock().unwrap();
            let whole = bytes.len() / 4 * 4;
            let raw: Vec<u8> = bytes.drain(..whole).collect();
            q.extend(
                raw.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes(*b)),
            );
            let excess = q.len().saturating_sub(limit);
            q.drain(..excess);
        }
    };
    while queue.strong_count() > 0 {
        if let Err(e) = run() {
            log::line(format!("Mikrofon: {e}"));
            thread::sleep(Duration::from_secs(1));
        }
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

/// So lange darf FFmpeg ohne neues Segment bleiben, bevor die Aufnahme als hängend gilt (3 Segmente).
const STALL: Duration = Duration::from_secs(8);

/// Wie lange das neueste Segment im Puffer her ist; `None`, wenn es noch keins gibt.
fn newest_segment_age(buffer: &Path) -> Option<Duration> {
    fs::read_dir(buffer)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "ts"))
        .filter_map(|e| e.metadata().ok()?.modified().ok())
        .max()
        .map(|t| t.elapsed().unwrap_or_default())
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
    let list: String = segs.iter().map(|(p, _)| concat_line(p)).collect();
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
        .output()?;
    if !status.status.success() {
        return Err(std::io::Error::other(format!(
            "ffmpeg concat fehlgeschlagen ({}): {}",
            status.status,
            String::from_utf8_lossy(&status.stderr).trim()
        )));
    }
    Ok((out, clip_start))
}

/// Eine Zeile für FFmpegs concat-Liste. Ein `'` im Pfad (z. B. im Windows-Benutzernamen) muss als `'\''` stehen.
fn concat_line(path: &Path) -> String {
    format!(
        "file '{}'\n",
        path.display().to_string().replace('\'', r"'\''")
    )
}

// --- Spielprotokoll: ein JSON pro Match, Grundlage für die Timeline ---

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(default)]
struct GameLog {
    id: String,   // Startzeit, z. B. 2026-11-27_21-03-10
    game: String, // lol, cs2, r6 (leer bei Protokollen vor 0.5.0, siehe games::of_log)
    champion: String,
    result: String,
    length: f64, // Spielzeit in Sekunden
    events: Vec<LoggedEvent>,
    folder: String, // Unterordner im Clip-Ordner, z. B. 2026-11-27_21-03-10_Ahri
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct LoggedEvent {
    game_time: f64,
    label: String,
    clip: String, // Pfad relativ zum Clip-Ordner, z. B. 2026-11-27_21-03-10_Ahri/2026-11-27_21-10-00_Kill.mp4
    offset: f64,  // Sekunden ab Clip-Beginn
}

/// Ein Ordner pro Spiel, benannt nach Start und Champion: so findet man Clips auch im Explorer.
fn game_folder(log: &GameLog) -> String {
    let champion = if log.champion.is_empty() {
        "Spiel"
    } else {
        &log.champion
    };
    format!("{}_{champion}", log.id)
}

const GAME_LOG: &str = "game.json";

/// Das Protokoll liegt im Ordner des Spiels, neben seinen Clips.
fn write_log(clips: &Path, log: &GameLog) {
    if log.folder.is_empty() {
        return; // noch kein Clip, also auch kein Ordner
    }
    let dir = clips.join(&log.folder);
    let _ = fs::create_dir_all(&dir);
    if let Ok(json) = serde_json::to_vec_pretty(log) {
        let _ = write_atomic(&dir.join(GAME_LOG), &json);
    }
    let _ = fs::write(dir.join(GAME_TEXT_LOG), log::game_text());
}

/// Fehlerprotokoll eines Spiels, neben game.json.
const GAME_TEXT_LOG: &str = "log.txt";

/// Alle Clips im Clip-Ordner und eine Ebene darunter (Spielordner), als relative Pfade mit `/`.
fn all_clips(clips: &Path) -> Vec<(String, PathBuf)> {
    let mp4s = |dir: &Path, prefix: &str| -> Vec<(String, PathBuf)> {
        fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let path = e.ok()?.path();
                let name = path.file_name()?.to_str()?.to_string();
                name.ends_with(".mp4")
                    .then(|| (format!("{prefix}{name}"), path))
            })
            .collect()
    };
    let mut list = mp4s(clips, "");
    for dir in fs::read_dir(clips).into_iter().flatten().flatten() {
        if dir.path().is_dir()
            && let Some(name) = dir.file_name().to_str()
        {
            list.extend(mp4s(&dir.path(), &format!("{name}/")));
        }
    }
    list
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
fn load_games(clips: &Path, favorites: &HashSet<String>) -> Vec<GameLog> {
    let mut games: Vec<GameLog> = fs::read_dir(clips)
        .into_iter()
        .flatten()
        .filter_map(|e| serde_json::from_slice(&fs::read(e.ok()?.path().join(GAME_LOG)).ok()?).ok())
        .collect();
    for g in &mut games {
        g.events.retain(|e| clips.join(&e.clip).exists()); // im Explorer gelöschte Clips ausblenden
        g.events.sort_by(|a, b| a.game_time.total_cmp(&b.game_time));
    }
    games.retain(|g| !g.events.is_empty());
    games.sort_by(|a, b| b.id.cmp(&a.id));

    let known: HashSet<&str> = games
        .iter()
        .flat_map(|g| g.events.iter().map(|e| e.clip.as_str()))
        .collect();
    let mut loose: Vec<String> = all_clips(clips)
        .into_iter()
        .map(|(rel, _)| rel)
        .filter(|rel| !known.contains(rel.as_str()))
        .collect();
    loose.sort_by(|a, b| b.cmp(a));
    if !loose.is_empty() {
        let events = loose
            .into_iter()
            .map(|clip| LoggedEvent {
                game_time: 0.0,
                label: describe(
                    &Path::new(&clip)
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy(),
                )
                .0,
                clip,
                offset: 0.0,
            })
            .collect();
        games.push(GameLog {
            events,
            ..Default::default()
        });
    }

    // Favoriten als eigene Liste ganz oben: ein Eintrag pro Clip, neueste zuerst.
    let mut favs: Vec<LoggedEvent> = Vec::new();
    for e in games.iter().flat_map(|g| &g.events) {
        if favorites.contains(&e.clip) && !favs.iter().any(|f| f.clip == e.clip) {
            favs.push(LoggedEvent {
                game_time: 0.0,
                ..e.clone()
            });
        }
    }
    if !favs.is_empty() {
        favs.sort_by(|a, b| b.clip.cmp(&a.clip));
        games.insert(
            0,
            GameLog {
                id: FAVORITES.into(),
                events: favs,
                ..Default::default()
            },
        );
    }
    games
}

/// Welche Clips „Spiel löschen“ in den Papierkorb schiebt, und wie viele Favoriten bleiben.
/// Bleibt keiner, darf auch das Spielprotokoll weg.
fn game_deletion(game: &GameLog, favorites: &HashSet<String>) -> (Vec<String>, usize) {
    let mut clips: Vec<&String> = game.events.iter().map(|e| &e.clip).collect();
    clips.sort();
    clips.dedup(); // mehrere Highlights können im selben Clip liegen
    let (kept, doomed): (Vec<&String>, Vec<&String>) =
        clips.into_iter().partition(|c| favorites.contains(*c));
    (doomed.into_iter().cloned().collect(), kept.len())
}

/// Kennung der Favoriten-Liste, kein echtes Spiel.
const FAVORITES: &str = "favorites";

/// Nach dem Neueinlesen dasselbe Spiel wieder auswählen, auch wenn sich seine Position verschoben hat
/// (neue Favoriten-Liste oben, neues Spiel, gelöschtes Spiel). Gibt es es nicht mehr: gleiche Position.
fn keep_selection(old_id: Option<&str>, old_index: i32, games: &[GameLog]) -> i32 {
    old_id
        .and_then(|id| games.iter().position(|g| g.id == id))
        .map_or(old_index, |i| i as i32)
        .clamp(0, games.len().saturating_sub(1) as i32)
}

/// Überschrift eines Spiels: der Champion. Das Ergebnis steht getrennt daneben.
fn game_title(g: &GameLog) -> String {
    match () {
        _ if g.id == FAVORITES => "Favoriten".into(),
        _ if g.id.is_empty() => "Einzelne Clips".into(),
        _ if g.champion.is_empty() => games::of_log(&g.game, &g.champion).name().into(),
        _ => g.champion.clone(),
    }
}

/// Spiel als Nummer für die UI; 0 für Favoriten und einzelne Clips.
fn game_kind_ui(g: &GameLog) -> i32 {
    if g.id.is_empty() || g.id == FAVORITES {
        0
    } else {
        games::of_log(&g.game, &g.champion).ui()
    }
}

/// Echte Spiel-Icons in die UI, soweit Clipr sie schon gefunden hat; sonst zeigt sie ein Kürzel.
fn show_game_icons(w: &AppWindow) {
    let icons = w.global::<GameIcons>();
    let image = |k| {
        games::icon(k)
            .map(slint::Image::from_rgba8)
            .unwrap_or_default()
    };
    icons.set_league(image(games::Kind::League));
    icons.set_cs2(image(games::Kind::Cs2));
    icons.set_siege(image(games::Kind::Siege));
    icons.set_tft(image(games::Kind::Tft));
    // Installiert heißt: Clipr hat die Spieldatei gefunden und ihr Icon gelesen.
    let (found, missing): (Vec<_>, Vec<_>) = games::ALL
        .into_iter()
        .partition(|k| games::icon(*k).is_some());
    let ui = |v: Vec<games::Kind>| -> slint::ModelRc<i32> {
        Rc::new(slint::VecModel::from(
            v.into_iter().map(games::Kind::ui).collect::<Vec<_>>(),
        ))
        .into()
    };
    w.set_found_games(ui(found));
    w.set_missing_games(ui(missing));
}

/// Startzeit eines Spiels, z. B. `21:03`; leer ohne Spielprotokoll.
fn game_time(g: &GameLog) -> String {
    describe(&format!("{}_x", g.id))
        .1
        .split_once(" · ")
        .map(|(_, t)| t.to_string())
        .unwrap_or_default()
}

fn game_meta_count(g: &GameLog) -> String {
    match g.events.len() {
        1 => "1 Highlight".into(),
        n => format!("{n} Highlights"),
    }
}

/// Fakten im Spielkopf, in der UI mit Abstand nebeneinander statt mit Punkten getrennt.
/// Das Datum fehlt bewusst: es steht schon als Überschrift in der Seitenleiste.
fn game_facts(g: &GameLog) -> Vec<String> {
    let count = game_meta_count(g);
    if g.id.is_empty() || g.id == FAVORITES {
        return vec![count];
    }
    [
        g.result.clone(),
        game_time(g),
        format!("{} Spielzeit", clock(g.length)),
        count,
    ]
    .into_iter()
    .filter(|f| !f.is_empty())
    .collect()
}
/// Rückt Punkte auf der Zeitleiste auseinander, die sich sonst überdecken (Kill und Doublekill
/// im Abstand von Sekunden). positions ist aufsteigend, 0…1; gap ist der Mindestabstand.
/// Reicht der Platz nicht für alle, werden sie gleichmäßig verteilt.
fn spread(mut positions: Vec<f64>, gap: f64) -> Vec<f64> {
    let n = positions.len();
    if n < 2 {
        return positions;
    }
    if gap * (n - 1) as f64 > 1.0 {
        return (0..n).map(|i| i as f64 / (n - 1) as f64).collect();
    }
    for i in 1..n {
        positions[i] = positions[i].max(positions[i - 1] + gap); // nach rechts schieben
    }
    positions[n - 1] = positions[n - 1].min(1.0);
    for i in (0..n - 1).rev() {
        positions[i] = positions[i].min(positions[i + 1] - gap); // am rechten Rand zurückschieben
    }
    positions
}

/// Icon-Nummer für die UI (siehe `Icons.event` in app.slint).
fn event_kind(label: &str) -> i32 {
    match label {
        "Kill" => 0,
        "Doublekill" | "Triplekill" | "Quadrakill" | "Pentakill" => 1,
        "Ace" => 2,
        "Dragon" => 3,
        "Baron" => 4,
        "Herald" => 5,
        "Sieg" => 6,
        "Assist" => 7,
        "Tod" => 8,
        _ => 9, // manueller Clip, unbekannt
    }
}

/// Lokales Datum als `YYYY-MM-DD`, wie es auch in Clip- und Spielnamen steht.
fn local_date(t: SystemTime) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    // FILETIME zählt 100-ns-Schritte seit 1601
    let ticks = t
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
        / 100
        + 116_444_736_000_000_000;
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        let _ = FileTimeToSystemTime(&ft, &mut utc);
        let _ = SystemTimeToTzSpecificLocalTime(None, &utc, &mut local);
    }
    format!("{:04}-{:02}-{:02}", local.wYear, local.wMonth, local.wDay)
}

/// Überschrift für eine Gruppe von Spielen in der Seitenleiste.
fn day_label(id: &str, today: &str, yesterday: &str) -> String {
    match id.get(..10) {
        _ if id == FAVORITES => String::new(),
        None => "Ohne Spielprotokoll".into(),
        Some(d) if d == today => "Heute".into(),
        Some(d) if d == yesterday => "Gestern".into(),
        Some(d) => format!("{}.{}.{}", &d[8..10], &d[5..7], &d[..4]),
    }
}

// --- Favoriten und Speicherlimit ---

/// Schreibt erst eine Temp-Datei und benennt sie dann um. Wer gleichzeitig liest (z. B. das Speicherlimit
/// die Favoriten) oder bei Stromausfall, sieht nie eine halb geschriebene oder leere Datei.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(tmp, path)
}

fn load_favorites(clips: &Path) -> HashSet<String> {
    fs::read(clips.join("favorites.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_favorites(clips: &Path, favorites: &HashSet<String>) {
    let mut list: Vec<&String> = favorites.iter().collect();
    list.sort();
    if let Ok(json) = serde_json::to_vec_pretty(&list) {
        let _ = write_atomic(&clips.join("favorites.json"), &json);
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
struct Settings {
    storage_limit_gb: f64, // 0 = kein Limit
    check_updates: bool,
    theme: i32, // 0 wie Windows, 1 hell, 2 dunkel

    // Highlights und Clip-Länge je Spiel, nach `Kind::id`; fehlt ein Spiel, gelten die Standardwerte
    games: BTreeMap<String, GameClips>,

    // Bild: Encoder 0 automatisch, 1 NVIDIA, 2 AMD, 3 Intel; Auflösung 0 nativ, 1 1080p, 2 720p;
    // Qualität 0 hoch, 1 mittel, 2 niedrig
    encoder: i32,
    resolution: i32,
    fps: u32,
    quality: i32,

    // Ton
    game_audio_only: bool,
    microphone: bool,
    mic_device: String, // Geräte-ID, leer = Standardmikrofon

    // Welche Spiele aufgenommen werden
    record_league: bool,
    record_cs2: bool,
    record_siege: bool,
    record_tft: bool,

    // Taste für manuellen Clip: 0 aus, 1 Alt+F10, 2 Alt+F9, 3 Strg+Umschalt+S
    hotkey: i32,
    // Ablage der Clips, leer = Videos\Clipr
    clips_dir: String,
    // Player
    volume: f32,
    sidebar: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            storage_limit_gb: 0.0,
            check_updates: true,
            theme: 0,
            games: BTreeMap::new(),
            encoder: 0,
            resolution: 0,
            fps: 60,
            quality: 0,
            game_audio_only: true,
            microphone: false,
            mic_device: String::new(),
            record_league: true,
            record_cs2: true,
            record_siege: true,
            record_tft: true,
            hotkey: 1,
            clips_dir: String::new(),
            volume: 1.0,
            sidebar: true,
        }
    }
}

impl Settings {
    fn clips(&self, kind: games::Kind) -> GameClips {
        self.games.get(kind.id()).cloned().unwrap_or_default()
    }
}

/// Welche Highlights eines Spiels einen Clip auslösen und wie lang er wird. Die Feldnamen sind die der
/// Einstellungen vor 0.7.0, so lassen sich alte Einstellungen direkt übernehmen.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
struct GameClips {
    clip_kills: bool,
    clip_multikills: bool,
    clip_aces: bool,
    clip_objectives: bool,
    clip_victory: bool,
    clip_assists: bool,
    clip_deaths: bool,
    clip_rounds: bool,      // TFT: gewonnene Kämpfe
    clip_three_stars: bool, // TFT
    // Sekunden vor und nach dem Highlight
    pre_roll: u32,
    post_roll: u32,
}

impl Default for GameClips {
    fn default() -> Self {
        GameClips {
            clip_kills: true,
            clip_multikills: true,
            clip_aces: true,
            clip_objectives: true,
            clip_victory: true,
            clip_assists: false,
            clip_deaths: false,
            clip_rounds: false,
            clip_three_stars: true,
            pre_roll: 15,
            post_roll: 5,
        }
    }
}

impl GameClips {
    /// Soll dieses Highlight einen Clip auslösen? Manuelle Clips immer.
    fn wants(&self, label: &str) -> bool {
        match label {
            "Kill" => self.clip_kills,
            "Doublekill" | "Triplekill" | "Quadrakill" | "Pentakill" => self.clip_multikills,
            "Ace" => self.clip_aces,
            "Dragon" | "Baron" | "Herald" => self.clip_objectives,
            "Sieg" => self.clip_victory,
            "Assist" => self.clip_assists,
            "Tod" => self.clip_deaths,
            "Runde" => self.clip_rounds,
            "3 Sterne" => self.clip_three_stars,
            _ => true,
        }
    }

    /// Vorlauf und Nachlauf, auf das begrenzt, was der Ringpuffer hält.
    fn roll(&self) -> (Duration, Duration) {
        (
            Duration::from_secs(self.pre_roll.clamp(5, 30) as u64),
            Duration::from_secs(self.post_roll.clamp(2, 15) as u64),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Vendor {
    Nvidia,
    Amd,
    Intel,
}

impl Vendor {
    fn name(self) -> &'static str {
        match self {
            Vendor::Nvidia => "NVIDIA",
            Vendor::Amd => "AMD",
            Vendor::Intel => "Intel",
        }
    }

    /// Hardware-Encoder und Qualitätsparameter (Qualität 0 hoch, 1 mittel, 2 niedrig).
    fn encoder_args(self, quality: i32, gop: u32) -> Vec<String> {
        let q = [19, 23, 28][quality.clamp(0, 2) as usize].to_string();
        let gop = gop.to_string();
        let args: Vec<&str> = match self {
            Vendor::Nvidia => vec![
                "-c:v",
                "hevc_nvenc",
                "-preset",
                "p4",
                "-rc",
                "vbr",
                "-cq",
                &q,
                "-b:v",
                "0",
            ],
            Vendor::Amd => vec![
                "-c:v", "hevc_amf", "-quality", "balanced", "-rc", "cqp", "-qp_i", &q, "-qp_p", &q,
            ],
            Vendor::Intel => vec![
                "-c:v",
                "hevc_qsv",
                "-preset",
                "medium",
                "-global_quality",
                &q,
            ],
        };
        args.into_iter()
            .chain(["-g", &gop])
            .map(String::from)
            .collect()
    }
}

/// Hersteller der ersten Grafikkarte (die, deren Bildschirme ddagrab aufnimmt).
fn gpu_vendor() -> Option<Vendor> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    let desc = unsafe {
        CreateDXGIFactory1::<IDXGIFactory1>()
            .ok()?
            .EnumAdapters1(0)
            .ok()?
            .GetDesc1()
            .ok()?
    };
    match desc.VendorId {
        0x10DE => Some(Vendor::Nvidia),
        0x1002 | 0x1022 => Some(Vendor::Amd),
        0x8086 => Some(Vendor::Intel),
        _ => None,
    }
}

/// Encoder laut Einstellung; „automatisch“ nimmt die erkannte Grafikkarte, sonst NVIDIA.
fn chosen_vendor(settings: &Settings) -> Vendor {
    match settings.encoder {
        1 => Vendor::Nvidia,
        2 => Vendor::Amd,
        3 => Vendor::Intel,
        _ => gpu_vendor().unwrap_or(Vendor::Nvidia),
    }
}

/// Aufnahmegeräte als (ID, Name), für die Mikrofonauswahl.
fn microphones() -> Vec<(String, String)> {
    let _ = wasapi::initialize_mta();
    let Ok(collection) = wasapi::DeviceEnumerator::new()
        .and_then(|e| e.get_device_collection(wasapi::Direction::Capture))
    else {
        return Vec::new();
    };
    let count = collection.get_nbr_devices().unwrap_or(0);
    (0..count)
        .filter_map(|i| {
            let device = collection.get_device_at_index(i).ok()?;
            Some((device.get_id().ok()?, device.get_friendlyname().ok()?))
        })
        .collect()
}

fn default_clips_dir() -> PathBuf {
    PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default())
        .join("Videos")
        .join("Clipr")
}

/// Clip-Datei zu einem Pfad aus dem Spielprotokoll (`Spielordner/Clip.mp4`), mit `\\` wie Windows es erwartet.
fn clip_path(rel: &str) -> PathBuf {
    clips_dir().join(rel.replace('/', "\\"))
}

/// Aktueller Clip-Ordner aus den Einstellungen (wird zur Laufzeit geändert, darum jedes Mal frisch).
fn clips_dir() -> PathBuf {
    let custom = load_settings().clips_dir;
    let dir = if custom.trim().is_empty() {
        default_clips_dir()
    } else {
        PathBuf::from(custom)
    };
    let _ = fs::create_dir_all(&dir);
    dir
}

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Startet Clipr mit Windows? Derselbe Eintrag wie im Installer, damit beide zusammenpassen.
fn autostart_enabled() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::{HSTRING, w};
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(RUN_KEY),
            w!("Clipr"),
            RRF_RT_REG_SZ,
            None,
            None,
            None,
        )
        .is_ok()
    }
}

fn set_autostart(on: bool) {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW,
    };
    use windows::core::{HSTRING, w};
    unsafe {
        if on {
            let exe = std::env::current_exe().unwrap_or_default();
            let value: Vec<u16> = format!("\"{}\" --tray", exe.display())
                .encode_utf16()
                .chain([0])
                .collect();
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(RUN_KEY),
                w!("Clipr"),
                REG_SZ.0,
                Some(value.as_ptr() as *const _),
                (value.len() * 2) as u32,
            );
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN_KEY), w!("Clipr"));
        }
    }
}

/// Windows-Dialog „Ordner auswählen“. `None`, wenn abgebrochen.
fn pick_folder(start: &Path) -> Option<PathBuf> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows::Win32::UI::Shell::{
        FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName,
        SIGDN_FILESYSPATH,
    };
    use windows::core::HSTRING;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        dialog
            .SetOptions(dialog.GetOptions().ok()? | FOS_PICKFOLDERS)
            .ok()?;
        if let Ok(item) =
            SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(start.as_os_str()), None)
        {
            let _ = dialog.SetFolder(&item);
        }
        dialog.Show(None).ok()?;
        let path = dialog
            .GetResult()
            .ok()?
            .GetDisplayName(SIGDN_FILESYSPATH)
            .ok()?;
        let result = PathBuf::from(path.to_string().ok()?);
        windows::Win32::System::Com::CoTaskMemFree(Some(path.0 as *const _));
        Some(result)
    }
}

/// Dunkel oder hell: die eigene Wahl, sonst die Einstellung „App-Modus“ von Windows.
fn use_dark(settings: &Settings) -> bool {
    match settings.theme {
        1 => false,
        2 => true,
        _ => windows_prefers_dark(),
    }
}

fn windows_prefers_dark() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;
    let mut light: u32 = 1;
    let mut size = std::mem::size_of::<u32>() as u32;
    let found = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut light as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    // Ohne den Eintrag (ältere Windows-Versionen) dunkel: Clipr läuft meist neben einem Spiel.
    found.is_err() || light == 0
}

fn show_game_clips(w: &AppWindow, c: &GameClips) {
    w.set_clip_kills(c.clip_kills);
    w.set_clip_multikills(c.clip_multikills);
    w.set_clip_aces(c.clip_aces);
    w.set_clip_objectives(c.clip_objectives);
    w.set_clip_victory(c.clip_victory);
    w.set_clip_assists(c.clip_assists);
    w.set_clip_deaths(c.clip_deaths);
    w.set_clip_rounds(c.clip_rounds);
    w.set_clip_three_stars(c.clip_three_stars);
    w.set_pre_roll(c.pre_roll as i32);
    w.set_post_roll(c.post_roll as i32);
}

fn settings_path() -> PathBuf {
    PathBuf::from(std::env::var("APPDATA").unwrap_or_default())
        .join("Clipr")
        .join("settings.json")
}

fn load_settings() -> Settings {
    fs::read(settings_path())
        .ok()
        .and_then(|b| parse_settings(&b))
        .unwrap_or_default()
}

/// Einstellungen vor 0.7.0 galten für alle Spiele: dann bekommt jedes Spiel diese Werte.
fn parse_settings(bytes: &[u8]) -> Option<Settings> {
    let json: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let mut s: Settings = serde_json::from_value(json.clone()).ok()?;
    if s.games.is_empty() {
        let old: GameClips = serde_json::from_value(json).unwrap_or_default();
        s.games = games::ALL
            .iter()
            .map(|k| (k.id().to_string(), old.clone()))
            .collect();
    }
    Some(s)
}

fn save_settings(s: &Settings) {
    let path = settings_path();
    let _ = fs::create_dir_all(path.parent().unwrap_or(Path::new(".")));
    if let Ok(json) = serde_json::to_vec_pretty(s) {
        let _ = write_atomic(&path, &json);
    }
}

/// Clips mit Größe (inkl. Vorschaubild), sortiert nach Name = nach Aufnahmezeit.
fn clip_sizes(clips: &Path) -> Vec<(String, u64)> {
    let mut list: Vec<(String, u64)> = all_clips(clips)
        .into_iter()
        .filter_map(|(name, path)| {
            let thumb = fs::metadata(path.with_extension("jpg")).map_or(0, |m| m.len());
            Some((name, fs::metadata(&path).ok()?.len() + thumb))
        })
        .collect();
    list.sort();
    list
}

/// Welche Clips weg müssen, damit alles in `limit` Bytes passt: die ältesten zuerst,
/// Favoriten nie, und der neueste Clip bleibt immer (sonst verschwindet er gleich nach dem Speichern).
fn over_limit(clips: &[(String, u64)], favorites: &HashSet<String>, limit: u64) -> Vec<String> {
    let mut total: u64 = clips.iter().map(|c| c.1).sum();
    let mut doomed = Vec::new();
    for (name, size) in clips.iter().take(clips.len().saturating_sub(1)) {
        if total <= limit {
            break;
        }
        if !favorites.contains(name) {
            total -= size;
            doomed.push(name.clone());
        }
    }
    doomed
}

/// Setzt das eingestellte Speicherlimit durch. Löscht endgültig, denn der Papierkorb würde keinen Platz freigeben.
fn enforce_limit(clips: &Path) -> usize {
    let settings = load_settings();
    if settings.storage_limit_gb <= 0.0 {
        return 0;
    }
    let limit = (settings.storage_limit_gb * 1e9) as u64;
    let doomed = over_limit(&clip_sizes(clips), &load_favorites(clips), limit);
    doomed
        .iter()
        .filter(|name| {
            let mp4 = clips.join(name);
            let ok = fs::remove_file(&mp4).is_ok(); // schlägt fehl, solange der Player die Datei offen hat
            if ok {
                let _ = fs::remove_file(mp4.with_extension("jpg"));
            }
            ok
        })
        .count()
}

fn gigabytes(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9).replace('.', ",")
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
    use windows::Win32::System::Ole::CF_HDROP;
    use windows::Win32::UI::Shell::DROPFILES;
    let header = std::mem::size_of::<DROPFILES>();
    let mut bytes = vec![0u8; header];
    bytes[..4].copy_from_slice(&(header as u32).to_le_bytes()); // pFiles
    bytes[header - 4..].copy_from_slice(&1u32.to_le_bytes()); // fWide
    bytes.extend(wide(path).iter().flat_map(|c| c.to_le_bytes()));
    bytes.extend([0, 0]); // Liste endet mit einem zweiten Nullzeichen
    set_clipboard(CF_HDROP.0 as u32, &bytes)
}

fn copy_text_to_clipboard(text: &str) -> windows::core::Result<()> {
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    let bytes: Vec<u8> = text
        .encode_utf16()
        .chain([0])
        .flat_map(|c| c.to_le_bytes())
        .collect();
    set_clipboard(CF_UNICODETEXT.0 as u32, &bytes)
}

fn set_clipboard(format: u32, bytes: &[u8]) -> windows::core::Result<()> {
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GHND, GlobalAlloc, GlobalLock, GlobalUnlock};
    unsafe {
        let mem: HGLOBAL = GlobalAlloc(GHND, bytes.len())?;
        let ptr = GlobalLock(mem) as *mut u8;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let _ = GlobalUnlock(mem);

        OpenClipboard(None)?;
        let result = EmptyClipboard().and_then(|_| SetClipboardData(format, Some(HANDLE(mem.0))));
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
        // BREAKAWAY_OK: der Update-Installer darf den Job verlassen, um Clipr zu beenden und zu ersetzen.
        info.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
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

/// Sekunden einer Startzeit wie `2026-11-27_21-03-10` (Ortszeit, nur für Abstände).
fn stamp_secs(id: &str) -> Option<i64> {
    let n = |r: std::ops::Range<usize>| id.get(r)?.parse::<i64>().ok();
    let days = tft::days_from_civil(n(0..4)?, n(5..7)?, n(8..10)?);
    Some(((days * 24 + n(11..13)?) * 60 + n(14..16)?) * 60 + n(17..19)?)
}

/// Das letzte Spiel, falls das gerade erkannte dasselbe ist: Clipr wurde neu gestartet, oder die Live Client
/// API hat länger nicht geantwortet (Reconnect, Absturz). Dann geht es im selben Eintrag weiter statt in einem neuen.
/// Sicher daran zu erkennen: gleicher Champion, noch kein Ergebnis, und die Spielzeit passt zur Startzeit.
fn torn_game(clips: &Path, new: &GameLog, game_time: f64) -> Option<GameLog> {
    let last = load_games(clips, &HashSet::new())
        .into_iter()
        .find(|g| !g.folder.is_empty())?; // neuestes Spiel mit eigenem Ordner
    let since_start = stamp_secs(&new.id)? - stamp_secs(&last.id)?;
    let same = games::of_log(&last.game, &last.champion) == games::Kind::League
        && last.champion == new.champion
        && last.result.is_empty()
        && game_time >= last.length
        && (since_start as f64 - game_time).abs() < 5.0 * 60.0; // Ladebildschirm, Pausen
    same.then_some(last)
}

struct Pending {
    start: SystemTime,
    first: Instant,
    deadline: Instant,
    label: String,
    events: Vec<(SystemTime, f64, String)>, // Zeitpunkt, Spielzeit, Label
}

/// Plant ein neues Highlight ein. Kommt es, solange der laufende Clip noch offen ist, wird es angehängt
/// (Kill → Doublekill → Ace: ein Clip statt drei). Sonst beginnt ein neuer Clip, und der alte kommt
/// zum Speichern zurück.
fn plan_highlight(
    pending: &mut Option<Pending>,
    now: Instant,
    at: SystemTime,
    game_time: f64,
    label: String,
    (pre, post): (Duration, Duration),
) -> Option<Pending> {
    let event = (at, game_time, label.clone());
    if let Some(p) = pending
        .as_mut()
        .filter(|p| now.duration_since(p.first) < MAX_MERGE)
    {
        p.deadline = now + post;
        p.label = label;
        p.events.push(event);
        return None;
    }
    pending.replace(Pending {
        start: at - pre,
        first: now,
        deadline: now + post,
        label,
        events: vec![event],
    })
}

enum Update {
    Recording(Option<games::Kind>), // welches Spiel gerade aufgenommen wird
    Saved(String),
    Error(String),
    Notice(String),
}

/// Läuft im Hintergrund-Thread: wartet auf League oder CS2, nimmt auf und speichert Highlights.
/// `hotkeys` liefert den Zeitpunkt jedes Drucks auf die Clip-Taste.
fn record_loop(notify: impl Fn(Update), hotkeys: std::sync::mpsc::Receiver<SystemTime>) {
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
    let mut cs_watcher = cs2::Watcher::default();
    let mut started = Instant::now(); // CS2 hat keine Spielzeit: Sekunden seit Aufnahmebeginn
    let mut pending: Option<Pending> = None;
    let mut log: Option<GameLog> = None;
    let mut misses = 0u32; // Fehlversuche in Folge
    let mut clock: Option<(f64, SystemTime)> = None; // letzte Spielzeit und wann sie galt
    let mut start_failed = false; // FFmpeg-Startfehler nur einmal melden, nicht jede Sekunde
    let mut recorder_since = Instant::now(); // wann FFmpeg zuletzt gestartet wurde
    let save = |log: &mut Option<GameLog>, p: Pending| {
        let folder = log.as_mut().map_or(String::new(), |l| {
            if l.folder.is_empty() {
                l.folder = game_folder(l);
            }
            l.folder.clone()
        });
        let dir = clips_dir().join(&folder);
        let _ = fs::create_dir_all(&dir);
        match save_clip(&buffer, &dir, p.start, &p.label) {
            Ok((path, clip_start)) => {
                log::line(format!("Clip gespeichert: {}", path.display()));
                if let Some(log) = log.as_mut() {
                    let file = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    let clip = if folder.is_empty() {
                        file
                    } else {
                        format!("{folder}/{file}")
                    };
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
                    write_log(&clips_dir(), log);
                }
                enforce_limit(&clips_dir()); // neuer Clip kann das Speicherlimit überschreiten
                notify(Update::Saved(p.label));
            }
            Err(e) => {
                log::line(format!("Clip fehlgeschlagen ({}): {e}", p.label));
                notify(Update::Error(format!("Clip fehlgeschlagen: {e}")));
            }
        }
    };

    /// Was gerade läuft. Siege meldet keine Ereignisse, dort gibt es nur die Clip-Taste.
    enum Source {
        League(Box<Game>),
        Cs(cs2::State),
        Siege,
        Tft(tft::Tick),
    }
    let mut tft_watcher = tft::Watcher::default();
    loop {
        let wanted = load_settings();
        // Immer mitlesen, auch wenn TFT nicht aufgenommen wird: sonst kämen beim Einschalten alte Highlights.
        let tft = games::tft_running().then(|| tft_watcher.poll()).flatten();
        let source = wanted
            .record_league
            .then(|| {
                agent
                    .get(API)
                    .call()
                    .and_then(|mut r| r.body_mut().read_json::<Game>())
                    .ok()
            })
            .flatten()
            .map(|g| Source::League(Box::new(g)))
            .or_else(|| {
                wanted
                    .record_cs2
                    .then(cs2::latest)
                    .flatten()
                    .map(Source::Cs)
            })
            .or_else(|| {
                (wanted.record_siege && games::siege_window().is_some()).then_some(Source::Siege)
            })
            .or_else(|| wanted.record_tft.then_some(tft).flatten().map(Source::Tft));
        match &source {
            Some(src) => {
                let kind = match src {
                    Source::League(_) => games::Kind::League,
                    Source::Cs(_) => games::Kind::Cs2,
                    Source::Siege => games::Kind::Siege,
                    Source::Tft(_) => games::Kind::Tft,
                };
                misses = 0;
                // FFmpeg kann mitten im Spiel aussteigen (Vollbildwechsel, Grafiktreiber): neu starten,
                // sonst nimmt Clipr den Rest des Spiels nichts mehr auf.
                if let Some(status) = recorder.as_mut().and_then(|c| c.try_wait().ok().flatten()) {
                    log::line(format!("FFmpeg unerwartet beendet ({status}), starte neu"));
                    recorder = None;
                }
                // Verliert ddagrab den Bildschirm (887a0026 bei Vollbildwechsel, Alt+Tab, UAC), läuft FFmpeg
                // weiter, schreibt aber nichts mehr. Dann hilft nur ein Neustart.
                if recorder.is_some()
                    && recorder_since.elapsed() > STALL
                    && newest_segment_age(&buffer).is_none_or(|age| age > STALL)
                    && let Some(mut child) = recorder.take()
                {
                    log::line(format!(
                        "Aufnahme hängt, seit {} s kein neues Bild, starte FFmpeg neu",
                        STALL.as_secs()
                    ));
                    let _ = child.kill();
                    let _ = child.wait();
                }
                if recorder.is_none() {
                    let new_game = log.is_none();
                    if new_game && !start_failed {
                        log::start_game();
                        log::line(format!("Spiel erkannt: {}", kind.name()));
                    }
                    match start_recorder(&buffer, &load_settings()) {
                        Ok(child) => {
                            start_failed = false;
                            recorder = Some(child);
                            recorder_since = Instant::now();
                            if new_game {
                                watcher = Watcher::default();
                                cs_watcher = cs2::Watcher::default();
                                started = Instant::now();
                                log = Some(GameLog {
                                    id: local_timestamp(),
                                    game: kind.id().into(),
                                    ..Default::default()
                                });
                                if let Some(pid) = game_pid() {
                                    games::remember_icon(kind, pid); // echtes Spiel-Icon für die Liste
                                }
                                notify(Update::Recording(Some(kind)));
                            }
                        }
                        Err(e) => {
                            if !std::mem::replace(&mut start_failed, true) {
                                log::line(format!("FFmpeg startet nicht: {e}"));
                                notify(Update::Error(format!(
                                    "FFmpeg startet nicht, ist es installiert? ({e})"
                                )));
                            }
                            if new_game {
                                log::end_game();
                            }
                        }
                    }
                }
                // Alle Spiele auf dasselbe bringen: Spielzeit, Titel, Ergebnis, neue Highlights.
                let (time, title, result, found) = match src {
                    Source::League(game) => (
                        game.game_data.game_time,
                        my_champion(game),
                        game.events
                            .list
                            .iter()
                            .find(|e| e.event_name == "GameEnd")
                            .map(|end| {
                                if end.result == "Win" {
                                    "Sieg"
                                } else {
                                    "Niederlage"
                                }
                            }),
                        watcher.poll(game),
                    ),
                    Source::Cs(state) => (
                        started.elapsed().as_secs_f64(),
                        cs2::map_title(state),
                        cs2::result(state),
                        cs_watcher
                            .poll(state)
                            .into_iter()
                            .map(|label| (Duration::ZERO, label))
                            .collect(),
                    ),
                    Source::Siege => (
                        started.elapsed().as_secs_f64(),
                        String::new(),
                        None,
                        Vec::new(),
                    ),
                    Source::Tft(tick) => (
                        started.elapsed().as_secs_f64(),
                        String::new(),
                        tick.result.as_deref(),
                        tick.highlights.clone(),
                    ),
                };
                clock = Some((time, SystemTime::now()));
                if let Some(log) = log.as_mut() {
                    log.length = time;
                    if log.champion.is_empty() {
                        log.champion = title;
                        if kind == games::Kind::League
                            && let Some(prev) = torn_game(&clips_dir(), log, time)
                        {
                            log::line(format!("Setze das abgerissene Spiel von {} fort", prev.id));
                            *log = prev;
                        }
                    }
                    if let Some(result) = result {
                        log.result = result.into();
                    }
                }
                let settings = load_settings().clips(kind);
                for (ago, label) in found {
                    if !settings.wants(&label) {
                        log::line(format!("Highlight {label}: in den Einstellungen aus"));
                        continue;
                    }
                    log::line(format!("Highlight {label} bei {}", crate::clock(time)));
                    let game_time = time - ago.as_secs_f64();
                    let at = SystemTime::now() - ago;
                    if let Some(done) = plan_highlight(
                        &mut pending,
                        Instant::now(),
                        at,
                        game_time,
                        label,
                        settings.roll(),
                    ) {
                        save(&mut log, done);
                    }
                }
            }
            // Ein Ruckler oder eine langsame Antwort ist noch kein Spielende: sonst ginge der Puffer verloren
            // und das Spiel zerfiele in zwei Einträge.
            None if {
                misses = misses.saturating_add(1);
                misses < GAME_OVER_AFTER
            } => {}
            None => {
                clock = None;
                if let Some(mut child) = recorder.take() {
                    log::line("Spiel vorbei");
                    if let Some(p) = pending.take() {
                        save(&mut log, p);
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    // Endstand (Länge, Ergebnis) festhalten, aber nur für Spiele mit Highlights.
                    match log.take() {
                        Some(l) if !l.events.is_empty() => write_log(&clips_dir(), &l),
                        _ => log::line("Keine Clips in diesem Spiel"),
                    }
                    log::end_game();
                    notify(Update::Recording(None));
                }
            }
        }
        for at in hotkeys.try_iter() {
            match clock.filter(|_| recorder.is_some()) {
                Some((time, when)) => {
                    let game_time = time
                        + at.duration_since(when)
                            .map_or_else(|e| -e.duration().as_secs_f64(), |d| d.as_secs_f64());
                    let kind = log
                        .as_ref()
                        .map_or(games::Kind::League, |l| games::of_log(&l.game, &l.champion));
                    let roll = load_settings().clips(kind).roll();
                    let label = "Clip".to_string();
                    log::line("Clip-Taste gedrückt");
                    if let Some(done) =
                        plan_highlight(&mut pending, Instant::now(), at, game_time, label, roll)
                    {
                        save(&mut log, done);
                    }
                    notify(Update::Notice("Clip wird gespeichert".into()));
                }
                None => notify(Update::Notice("Kein Spiel läuft, nichts zu clippen".into())),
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

/// Schon dekodierte Vorschaubilder der Galerie, nach Clip-Pfad.
static THUMBNAILS: Mutex<
    std::collections::BTreeMap<String, slint::SharedPixelBuffer<slint::Rgba8Pixel>>,
> = Mutex::new(std::collections::BTreeMap::new());

fn thumbnail_cache(clip: &str) -> Option<slint::SharedPixelBuffer<slint::Rgba8Pixel>> {
    THUMBNAILS.lock().unwrap().get(clip).cloned()
}

/// Zustand im UI-Thread: geladene Spiele und die laufende Wiedergabe.
#[derive(Default)]
struct State {
    games: Vec<GameLog>,
    game_clips: BTreeMap<String, GameClips>, // Kopie, solange die Einstellungen offen sind
    clip: Option<(PathBuf, player::ClipInfo)>,
    playback: Option<player::Playback>,
}

struct App {
    window: slint::Weak<AppWindow>,
    state: RefCell<State>,
    resize_timer: slint::Timer,
}

impl App {
    fn window(&self) -> AppWindow {
        self.window
            .upgrade()
            .expect("Fenster lebt so lange wie die App")
    }

    /// Spiele neu einlesen und die Auswahl möglichst behalten.
    fn reload(self: &Rc<Self>) {
        let favorites = load_favorites(&clips_dir());
        let mut games = load_games(&clips_dir(), &favorites);
        let w = self.window();
        // Filter nach Spiel; Favoriten und einzelne Clips bleiben immer sichtbar.
        let mut present: Vec<i32> = games.iter().map(game_kind_ui).filter(|k| *k > 0).collect();
        present.sort();
        present.dedup();
        let filter = w.get_game_filter();
        if !present.contains(&filter) {
            w.set_game_filter(0);
        }
        let filter = w.get_game_filter();
        games.retain(|g| filter == 0 || game_kind_ui(g) == 0 || game_kind_ui(g) == filter);
        w.set_present_games(Rc::new(slint::VecModel::from(present)).into());
        let now = SystemTime::now();
        let (today, yesterday) = (
            local_date(now),
            local_date(now - Duration::from_secs(86_400)),
        );
        let mut previous = String::new();
        let items: Vec<GameItem> = games
            .iter()
            .map(|g| {
                // Überschrift nur beim ersten Spiel eines Tages
                let day = day_label(&g.id, &today, &yesterday);
                let header = if day != previous {
                    day.clone()
                } else {
                    String::new()
                };
                previous = day;
                // Highlights als Mini-Icons statt als Text; was nicht passt, wird zu „+n“
                const SHOWN: usize = 7;
                let kinds: Vec<i32> = g
                    .events
                    .iter()
                    .take(SHOWN)
                    .map(|e| event_kind(&e.label))
                    .collect();
                GameItem {
                    game: game_kind_ui(g),
                    title: game_title(g).into(),
                    result: g.result.clone().into(),
                    time: game_time(g).into(),
                    kinds: Rc::new(slint::VecModel::from(kinds)).into(),
                    more: g.events.len().saturating_sub(SHOWN) as i32,
                    header: header.into(),
                    favorites: g.id == FAVORITES,
                }
            })
            .collect();
        w.set_games(Rc::new(slint::VecModel::from(items)).into());
        let old_index = w.get_selected_game();
        let old_id = self
            .state
            .borrow()
            .games
            .get(old_index as usize)
            .map(|g| g.id.clone());
        let keep = keep_selection(old_id.as_deref(), old_index, &games);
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
        w.set_game_kind(game_kind_ui(game));
        w.set_game_facts(
            Rc::new(slint::VecModel::from(
                game_facts(game)
                    .into_iter()
                    .map(Into::into)
                    .collect::<Vec<slint::SharedString>>(),
            ))
            .into(),
        );
        w.set_game_deletable(!game.id.is_empty() && game.id != FAVORITES);
        w.set_game_has_log(
            !game.folder.is_empty() && clips_dir().join(&game.folder).join(GAME_TEXT_LOG).exists(),
        );
        // Startbilder schon jetzt im Hintergrund laden: dann zeigt ein Klick auf ein Highlight sofort etwas.
        player::preload(
            game.events
                .iter()
                .map(|e| (clip_path(&e.clip), e.offset))
                .collect(),
            self.player_area(),
        );
        let favorites_list = game.id == FAVORITES;
        // Galerie öffnen, sobald man zu den Favoriten wechselt (auch beim Start), nicht bei jedem Neueinlesen
        if reset || favorites_list != w.get_is_favorites() {
            w.set_gallery_open(favorites_list);
        }
        w.set_is_favorites(favorites_list);
        if favorites_list {
            self.fill_gallery(&game.events);
        }
        let favorites = load_favorites(&clips_dir());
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
        let positions: Vec<f64> = (0..game.events.len())
            .map(|i| match timed {
                true => (game.events[i].game_time / game.length).clamp(0.0, 1.0),
                false => (i as f64 + 0.5) / n,
            })
            .collect();
        // Die Leiste ist so breit wie der Player; ein Punkt ist 28 px breit, plus 2 px Luft.
        let track = (w.get_screen_width() as f64 - 28.0).max(100.0);
        let positions = spread(positions, 30.0 / track);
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
                kind: event_kind(&e.label),
                favorite: favorites.contains(&e.clip),
                path: clip_path(&e.clip).to_string_lossy().as_ref().into(),
                offset: e.offset as f32,
                pos: positions[i] as f32,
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

    /// Kacheln für die Favoriten-Galerie. Die Vorschaubilder dekodiert ein Hintergrund-Thread nacheinander.
    fn fill_gallery(&self, events: &[LoggedEvent]) {
        let w = self.window();
        let items: Vec<GalleryItem> = events
            .iter()
            .map(|e| GalleryItem {
                image: thumbnail_cache(&e.clip)
                    .map(slint::Image::from_rgba8)
                    .unwrap_or_default(),
                label: e.label.clone().into(),
                date: describe(
                    &Path::new(&e.clip)
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy(),
                )
                .1
                .into(),
            })
            .collect();
        w.set_gallery(Rc::new(slint::VecModel::from(items)).into());
        let jobs: Vec<(usize, String, f64)> = events
            .iter()
            .enumerate()
            .filter(|(_, e)| thumbnail_cache(&e.clip).is_none())
            .map(|(i, e)| (i, e.clip.clone(), e.offset))
            .collect();
        let weak = self.window.clone();
        thread::spawn(move || {
            for (i, clip, offset) in jobs {
                let Some(pixels) = player::thumbnail(&clip_path(&clip), offset) else {
                    continue;
                };
                THUMBNAILS
                    .lock()
                    .unwrap()
                    .insert(clip.clone(), pixels.clone());
                let weak = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    use slint::Model;
                    let Some(w) = weak.upgrade() else { return };
                    let model = w.get_gallery();
                    // Die Galerie kann inzwischen neu befüllt sein: nur setzen, wenn die Kachel noch passt.
                    if let Some(mut item) = model.row_data(i)
                        && w.get_events()
                            .row_data(i)
                            .is_some_and(|e| e.path == clip_path(&clip).to_string_lossy().as_ref())
                    {
                        item.image = slint::Image::from_rgba8(pixels);
                        model.set_row_data(i, item);
                    }
                });
            }
        });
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
        let path = clips_dir().join(&event.clip);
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
        let from = info.keyframe_before(event.offset - 3.0); // kurz vor die Aktion springen
        state.clip = Some((path, info));
        drop(state);
        self.play_from(from, play);
    }

    /// Physische Pixel der Player-Fläche, damit das Bild 1:1 und nicht grob hochskaliert erscheint.
    fn player_area(&self) -> (u32, u32) {
        let w = self.window();
        let sf = w.window().scale_factor();
        match (
            (w.get_screen_width() * sf) as u32,
            (w.get_screen_height() * sf) as u32,
        ) {
            (bw, bh) if bw > 0 && bh > 0 => (bw, bh),
            _ => (1280, 720),
        }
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
                if !w.get_scrubbing() {
                    w.set_position(pos as f32); // sonst springt der gezogene Regler zurück
                }
            }
        };
        let weak = self.window.clone();
        let on_end = move || {
            if let Some(w) = weak.upgrade() {
                w.set_playing(false);
            }
        };
        let (bw, bh) = self.player_area();
        let size = player::view_size(info, bw, bh);
        if let Some(img) = player::preloaded(path, from, size) {
            w.set_frame(img); // sofort, FFmpeg liefert die nächsten Bilder gleich nach
        }
        match player::start(path, size, info.fps, from, !play, on_frame, on_end) {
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

    fn toggle_favorite(self: &Rc<Self>, path: &str) {
        let Some(name) = Path::new(path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
        else {
            return;
        };
        let mut favorites = load_favorites(&clips_dir());
        // Favoriten merken sich den Pfad relativ zum Clip-Ordner, wie das Spielprotokoll
        let name = Path::new(path)
            .strip_prefix(clips_dir())
            .map_or(name, |rel| rel.to_string_lossy().replace('\\', "/"));
        let added = favorites.insert(name.clone());
        if !added {
            favorites.remove(&name);
        }
        save_favorites(&clips_dir(), &favorites);
        self.reload();
        show_notice(
            &self.window(),
            if added {
                "Zu Favoriten hinzugefügt"
            } else {
                "Aus Favoriten entfernt"
            },
        );
    }

    /// Verschiebt alle Clips des Spiels in den Papierkorb. Favoriten bleiben, dann bleibt auch das Spiel.
    fn delete_game(self: &Rc<Self>) {
        let w = self.window();
        let Some(game) = self
            .state
            .borrow()
            .games
            .get(w.get_selected_game() as usize)
            .cloned()
        else {
            return;
        };
        self.stop(); // FFmpeg hält den gerade gezeigten Clip offen
        let (doomed, kept) = game_deletion(&game, &load_favorites(&clips_dir()));
        let files: Vec<PathBuf> = doomed
            .iter()
            .flat_map(|c| {
                let mp4 = clips_dir().join(c);
                [mp4.with_extension("jpg"), mp4]
            })
            .filter(|p| p.exists())
            .collect();
        let ok = files.is_empty() || recycle(&files);
        if ok && kept == 0 {
            let dir = clips_dir().join(&game.folder);
            let _ = fs::remove_file(dir.join(GAME_LOG));
            let _ = fs::remove_dir(dir); // nur wenn leer
        }
        w.set_selected_event(-1);
        self.reload();
        show_notice(
            &w,
            &match (ok, kept) {
                (false, _) => "Löschen fehlgeschlagen".to_string(),
                (true, 0) => "Spiel in den Papierkorb verschoben".to_string(),
                (true, n) => format!("Spiel gelöscht, {n} Favorit(en) behalten"),
            },
        );
    }

    fn open_settings(&self) {
        let w = self.window();
        let s = load_settings();
        w.set_theme_mode(s.theme);
        w.set_update_status("".into());
        // Highlights je Spiel: bearbeitet wird eine Kopie, gespeichert erst mit „Speichern“
        let clips = games::ALL
            .iter()
            .map(|k| (k.id().to_string(), s.clips(*k)))
            .collect();
        self.state.borrow_mut().game_clips = clips;
        // Erst das erste gefundene Spiel zeigen; ohne eins gleich „Hinzufügen“
        let first = slint::Model::row_data(&w.get_found_games(), 0).unwrap_or(0);
        w.set_settings_game(0);
        self.pick_settings_game(first);
        w.set_hotkey(s.hotkey);
        w.set_record_league(s.record_league);
        w.set_record_cs2(s.record_cs2);
        w.set_record_siege(s.record_siege);
        w.set_record_tft(s.record_tft);
        // Aufnahme
        w.set_encoder(s.encoder);
        w.set_gpu_name(gpu_vendor().map_or("nicht erkannt", Vendor::name).into());
        w.set_resolution(s.resolution);
        w.set_fps(s.fps as i32);
        w.set_quality(s.quality);
        // Ton
        w.set_game_audio_only(s.game_audio_only);
        w.set_microphone(s.microphone);
        let mics = microphones();
        let index = mics
            .iter()
            .position(|(id, _)| *id == s.mic_device)
            .map_or(0, |i| i + 1);
        let names: Vec<slint::SharedString> = std::iter::once("Standardmikrofon".into())
            .chain(mics.iter().map(|(_, name)| name.as_str().into()))
            .collect();
        w.set_mic_devices(Rc::new(slint::VecModel::from(names)).into());
        w.set_mic_index(index as i32);
        // Speicher und System
        w.set_clips_folder(clips_dir().to_string_lossy().as_ref().into());
        w.set_limit_enabled(s.storage_limit_gb > 0.0);
        w.set_limit_gb(if s.storage_limit_gb > 0.0 {
            s.storage_limit_gb.round() as i32
        } else {
            50
        });
        let used: u64 = clip_sizes(&clips_dir()).iter().map(|c| c.1).sum();
        w.set_storage_used(format!("Belegt: {}", gigabytes(used)).into());
        w.set_autostart(autostart_enabled());
        w.set_check_updates(s.check_updates);
        w.set_settings_open(true);
    }

    /// Die Highlights des gerade gezeigten Spiels in die Kopie übernehmen.
    fn keep_game_clips(&self) {
        let w = self.window();
        if let Some(kind) = games::ALL
            .into_iter()
            .find(|k| k.ui() == w.get_settings_game())
        {
            let c = GameClips {
                clip_kills: w.get_clip_kills(),
                clip_multikills: w.get_clip_multikills(),
                clip_aces: w.get_clip_aces(),
                clip_objectives: w.get_clip_objectives(),
                clip_victory: w.get_clip_victory(),
                clip_assists: w.get_clip_assists(),
                clip_deaths: w.get_clip_deaths(),
                clip_rounds: w.get_clip_rounds(),
                clip_three_stars: w.get_clip_three_stars(),
                pre_roll: w.get_pre_roll().clamp(5, 30) as u32,
                post_roll: w.get_post_roll().clamp(2, 15) as u32,
            };
            self.state
                .borrow_mut()
                .game_clips
                .insert(kind.id().into(), c);
        }
    }

    /// In den Einstellungen ein anderes Spiel wählen.
    /// In den Einstellungen ein anderes Spiel wählen; 0 ist „Spiel hinzufügen“.
    fn pick_settings_game(&self, ui: i32) {
        self.keep_game_clips();
        let w = self.window();
        w.set_settings_game(ui);
        if let Some(kind) = games::ALL.into_iter().find(|k| k.ui() == ui) {
            let c = self.state.borrow().game_clips.get(kind.id()).cloned();
            show_game_clips(&w, &c.unwrap_or_default());
        }
    }

    /// Ein nicht erkanntes Spiel über seinen Ordner hinzufügen.
    fn locate_game(&self, ui: i32) {
        let w = self.window();
        let Some(kind) = games::ALL.into_iter().find(|k| k.ui() == ui) else {
            return;
        };
        let Some(dir) = pick_folder(Path::new("C:\\")) else {
            return;
        };
        if games::locate(kind, &dir) {
            show_game_icons(&w);
            self.pick_settings_game(ui);
        } else {
            show_notice(
                &w,
                &format!("{} nicht in diesem Ordner gefunden", kind.name()),
            );
        }
    }

    fn choose_folder(&self) {
        let w = self.window();
        if let Some(dir) = pick_folder(Path::new(w.get_clips_folder().as_str())) {
            w.set_clips_folder(dir.to_string_lossy().as_ref().into());
        }
    }

    fn apply_settings(self: &Rc<Self>) {
        let w = self.window();
        let mics = microphones();
        let folder = w.get_clips_folder().to_string();
        let settings = Settings {
            storage_limit_gb: if w.get_limit_enabled() {
                w.get_limit_gb().max(1) as f64
            } else {
                0.0
            },
            check_updates: w.get_check_updates(),
            theme: w.get_theme_mode(),
            games: {
                self.keep_game_clips();
                self.state.borrow().game_clips.clone()
            },
            encoder: w.get_encoder(),
            resolution: w.get_resolution(),
            fps: if w.get_fps() == 30 { 30 } else { 60 },
            quality: w.get_quality(),
            game_audio_only: w.get_game_audio_only(),
            microphone: w.get_microphone(),
            mic_device: match w.get_mic_index() {
                i if i > 0 => mics
                    .get(i as usize - 1)
                    .map(|(id, _)| id.clone())
                    .unwrap_or_default(),
                _ => String::new(),
            },
            hotkey: w.get_hotkey(),
            record_league: w.get_record_league(),
            record_cs2: w.get_record_cs2(),
            record_siege: w.get_record_siege(),
            record_tft: w.get_record_tft(),
            // Standardordner nicht fest eintragen, damit er mit dem Benutzerprofil wandert
            clips_dir: if Path::new(&folder) == default_clips_dir() {
                String::new()
            } else {
                folder
            },
            ..load_settings() // Player-Zustand (Lautstärke, Seitenleiste) bleibt
        };
        save_settings(&settings);
        set_autostart(w.get_autostart());
        hotkey::register(settings.hotkey);
        w.set_dark(use_dark(&settings));
        self.stop(); // ein laufender Clip ließe sich nicht löschen
        let deleted = enforce_limit(&clips_dir());
        w.set_settings_open(false);
        self.reload();
        show_notice(
            &w,
            &match deleted {
                0 => "Einstellungen gespeichert".to_string(),
                1 => "Gespeichert, 1 alter Clip gelöscht".to_string(),
                n => format!("Gespeichert, {n} alte Clips gelöscht"),
            },
        );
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
    use windows::Win32::Foundation::{LPARAM, POINT, WPARAM};
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SendMessageW, WM_NCLBUTTONDOWN};
    let Some(hwnd) = hwnd(window) else { return };
    unsafe {
        let _ = ReleaseCapture();
        // Kehrt erst zurück, wenn Windows' Verschiebe-/Größen-Schleife vorbei ist.
        SendMessageW(
            hwnd,
            WM_NCLBUTTONDOWN,
            Some(WPARAM(hit_test)),
            Some(LPARAM(0)),
        );
    }
    // Die Schleife schluckt das Loslassen der Maustaste. Ohne Nachreichen hält Slint die Taste für gedrückt:
    // Titelleiste bzw. Rand behalten den Zeiger, und Knöpfe reagieren nicht mehr. Nachgereicht wird nach
    // diesem Event, weil wir gerade mitten in Slints Event-Verarbeitung stecken.
    let weak = window.as_weak();
    slint::Timer::single_shot(Duration::ZERO, move || {
        let Some(w) = weak.upgrade() else { return };
        let mut p = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut p);
            let _ = ScreenToClient(hwnd, &mut p);
        }
        let scale = w.window().scale_factor();
        let position = slint::LogicalPosition::new(p.x as f32 / scale, p.y as f32 / scale);
        w.window()
            .dispatch_event(slint::platform::WindowEvent::PointerReleased {
                position,
                button: slint::platform::PointerEventButton::Left,
            });
        w.window()
            .dispatch_event(slint::platform::WindowEvent::PointerMoved { position });
    });
}

/// Nur eine Instanz darf aufnehmen, sonst schreiben zwei FFmpeg in denselben Puffer.
/// Läuft Clipr schon, weckt ein zweiter Start nur dessen Fenster und liefert `None`.
/// Sonst kommt das Weck-Signal zurück, auf das die laufende Instanz wartet.
fn claim_single_instance() -> Option<isize> {
    use windows::Win32::Foundation::{
        ERROR_ALREADY_EXISTS, GetLastError, SetLastError, WIN32_ERROR,
    };
    use windows::Win32::System::Threading::{CreateEventW, CreateMutexW, SetEvent};
    use windows::core::w;
    unsafe {
        let wake = CreateEventW(None, false, false, w!("Local\\Clipr.Show")).ok()?;
        SetLastError(WIN32_ERROR(0));
        // Das Handle bleibt bewusst offen: die Sperre gilt, solange der Prozess lebt.
        if CreateMutexW(None, true, w!("Local\\Clipr.Instance")).is_ok()
            && GetLastError() == ERROR_ALREADY_EXISTS
        {
            let _ = SetEvent(wake);
            return None;
        }
        Some(wake.0 as isize) // als Zahl, damit es in den Warte-Thread wandern darf
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let Some(wake) = claim_single_instance() else {
        return Ok(()); // die laufende Instanz zeigt jetzt ihr Fenster
    };
    kill_children_on_exit();

    let window = AppWindow::new()?;
    window.set_app_version(update::CURRENT.into());
    let settings = load_settings();
    window.set_dark(use_dark(&settings));
    window.set_volume(settings.volume);
    window.set_sidebar_open(settings.sidebar);
    player::set_volume(settings.volume);
    window.on_volume_changed(player::set_volume);
    let weak = window.as_weak();
    window.on_save_view(move || {
        if let Some(w) = weak.upgrade() {
            save_settings(&Settings {
                volume: w.get_volume(),
                sidebar: w.get_sidebar_open(),
                ..load_settings()
            });
        }
    });
    let tray = Tray::new()?;
    let app = Rc::new(App {
        window: window.as_weak(),
        state: RefCell::default(),
        resize_timer: slint::Timer::default(),
    });
    enforce_limit(&clips_dir()); // Limit kann seit dem letzten Start gesenkt oder überschritten worden sein
    app.reload();
    show_game_icons(&window);
    let weak = window.as_weak();
    thread::spawn(move || {
        if games::find_icons() {
            let _ = weak.upgrade_in_event_loop(|w| show_game_icons(&w));
        }
    });
    let a = app.clone();
    window.on_filter_games(move |kind| {
        a.window().set_game_filter(kind);
        a.reload();
    });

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
    let a = app.clone();
    window.on_open_gallery_item(move |i| {
        a.window().set_gallery_open(false);
        a.select_event(i, true);
    });
    let a = app.clone();
    window.on_show_game_log(move || {
        let w = a.window();
        let state = a.state.borrow();
        let Some(game) = state.games.get(w.get_selected_game() as usize) else {
            return;
        };
        let text = fs::read_to_string(clips_dir().join(&game.folder).join(GAME_TEXT_LOG))
            .unwrap_or_default();
        w.set_log_title(
            format!("Protokoll: {} {}", game_title(game), game_time(game))
                .trim()
                .into(),
        );
        w.set_log_text(text.into());
        w.set_log_open(true);
    });
    let weak = window.as_weak();
    window.on_show_app_log(move || {
        let Some(w) = weak.upgrade() else { return };
        w.set_log_title("Protokoll von Clipr".into());
        w.set_log_text(log::app_text().into());
        w.set_settings_open(false);
        w.set_log_open(true);
    });
    let weak = window.as_weak();
    window.on_copy_log(move || {
        let Some(w) = weak.upgrade() else { return };
        let text = format!("Clipr {}\n{}", update::CURRENT, w.get_log_text());
        match copy_text_to_clipboard(&text) {
            Ok(()) => show_notice(&w, "Protokoll kopiert"),
            Err(e) => show_notice(&w, &format!("Kopieren fehlgeschlagen: {e}")),
        }
    });
    window.on_reveal(|path| {
        let _ = Command::new("explorer")
            .raw_arg(format!("/select,\"{path}\""))
            .spawn();
    });
    window.on_open_folder(|| {
        let _ = Command::new("explorer").arg(clips_dir()).spawn();
    });
    let weak = window.as_weak();
    static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    window.on_copy(move |path| {
        let Some(w) = weak.upgrade() else { return };
        if BUSY.swap(true, std::sync::atomic::Ordering::Relaxed) {
            show_notice(&w, "Verkleinere noch den vorigen Clip");
            return;
        }
        let weak = weak.clone();
        // Fortschritt und Ergebnis kommen aus dem Arbeits-Thread in den UI-Thread.
        let progress = {
            let weak = weak.clone();
            move |pct: u32| {
                let weak = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak.upgrade() {
                        w.set_notice(format!("Für Discord verkleinern … {pct} %").into());
                    }
                });
            }
        };
        let path = PathBuf::from(path.as_str());
        thread::spawn(move || {
            let result = discord::shrink(&path, progress);
            let _ = slint::invoke_from_event_loop(move || {
                BUSY.store(false, std::sync::atomic::Ordering::Relaxed);
                let Some(w) = weak.upgrade() else { return };
                let text = match result.and_then(|(file, shrunk)| {
                    copy_file_to_clipboard(&file).map_err(std::io::Error::other)?;
                    Ok(shrunk)
                }) {
                    Ok(false) => "Kopiert, mit Strg+V in Discord einfügen".to_string(),
                    Ok(true) => {
                        "Auf unter 20 MB verkleinert und kopiert, mit Strg+V in Discord einfügen"
                            .to_string()
                    }
                    Err(e) => {
                        log::line(format!("Kopieren für Discord fehlgeschlagen: {e}"));
                        format!("Kopieren fehlgeschlagen: {e}")
                    }
                };
                show_notice(&w, &text);
            });
        });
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
            w.set_dark(use_dark(&load_settings())); // Windows-Modus kann sich geändert haben
            let _ = w.show();
            round_corners(&w);
        }
    });
    tray.on_quit(|| {
        let _ = slint::quit_event_loop();
    });

    // Ein zweiter Start von Clipr soll das Fenster dieser Instanz zeigen (wie ein Klick aufs Tray-Icon).
    let tray_weak = tray.as_weak();
    thread::spawn(move || {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};
        loop {
            unsafe { WaitForSingleObject(HANDLE(wake as *mut _), INFINITE) };
            let _ = tray_weak.upgrade_in_event_loop(|t| t.invoke_show_window());
        }
    });

    let (pressed, hotkeys) = std::sync::mpsc::channel();
    hotkey::init(pressed);
    cs2::init();
    hotkey::register(load_settings().hotkey);
    let (weak, tray_weak) = (window.as_weak(), tray.as_weak());
    thread::spawn(move || {
        record_loop(
            move |update| {
                let tray_weak = tray_weak.clone();
                let _ = weak.upgrade_in_event_loop(move |w| match update {
                    Update::Recording(kind) => {
                        let on = kind.is_some();
                        w.set_recording(on);
                        w.set_recording_game(kind.map_or(0, games::Kind::ui));
                        w.set_status(
                            kind.map_or("Wartet auf ein Spiel".into(), |k| {
                                format!("Nimmt {} auf", k.name())
                            })
                            .into(),
                        );
                        show_game_icons(&w); // bei der ersten Aufnahme eines Spiels kommt sein Icon dazu
                        if let Some(t) = tray_weak.upgrade() {
                            t.set_recording(on);
                        }
                    }
                    Update::Saved(label) => {
                        w.invoke_reload();
                        w.set_clip_saved(w.get_clip_saved() + 1); // Ring am Aufnahme-Punkt
                        show_notice(&w, &format!("{label} gespeichert"));
                    }
                    Update::Error(msg) => w.set_status(msg.into()),
                    Update::Notice(msg) => show_notice(&w, &msg),
                });
            },
            hotkeys,
        )
    });
    // Update-Prüfung: 15 s nach dem Start, danach täglich, nur wenn in den Einstellungen erlaubt.
    let found: Arc<Mutex<Option<update::Release>>> = Arc::default();
    let (weak, found_bg) = (window.as_weak(), found.clone());
    thread::spawn(move || {
        thread::sleep(Duration::from_secs(15));
        loop {
            if load_settings().check_updates
                && let Ok(Some(release)) = update::check()
            {
                let version = release.version.clone();
                *found_bg.lock().unwrap() = Some(release);
                let _ = weak.upgrade_in_event_loop(move |w| w.set_update_version(version.into()));
            }
            thread::sleep(Duration::from_secs(24 * 60 * 60));
        }
    });
    // „Jetzt suchen“ in den Einstellungen: dieselbe Prüfung, Ergebnis direkt im Dialog.
    let (weak, found_now) = (window.as_weak(), found.clone());
    window.on_check_update_now(move || {
        let Some(w) = weak.upgrade() else { return };
        w.set_update_status("Suche …".into());
        let (weak, found) = (weak.clone(), found_now.clone());
        thread::spawn(move || {
            let result = update::check();
            let status = match &result {
                Ok(Some(r)) => format!("Clipr {} ist da, oben auf Update klicken", r.version),
                Ok(None) => "Clipr ist aktuell".to_string(),
                Err(_) => "GitHub nicht erreichbar".to_string(),
            };
            let version = match result {
                Ok(Some(release)) => {
                    let v = release.version.clone();
                    *found.lock().unwrap() = Some(release);
                    v
                }
                _ => String::new(),
            };
            let _ = weak.upgrade_in_event_loop(move |w| {
                w.set_update_status(status.into());
                if !version.is_empty() {
                    w.set_update_version(version.into());
                }
            });
        });
    });
    let weak = window.as_weak();
    window.on_install_update(move || {
        let Some(w) = weak.upgrade() else { return };
        let Some(release) = found.lock().unwrap().clone() else {
            return;
        };
        w.set_updating(true);
        show_notice(&w, &format!("Lade Clipr {} …", release.version));
        let weak = weak.clone();
        thread::spawn(move || {
            let result = update::install(&release).map_err(|e| e.to_string());
            let _ = weak.upgrade_in_event_loop(move |w| match result {
                // Der Installer ersetzt Clipr und startet es danach neu.
                Ok(()) => {
                    let _ = slint::quit_event_loop();
                }
                Err(e) => {
                    w.set_updating(false);
                    show_notice(&w, &format!("Update fehlgeschlagen: {e}"));
                }
            });
        });
    });

    let a = app.clone();
    window.on_reload(move || a.reload());
    let a = app.clone();
    window.on_toggle_favorite(move |path| a.toggle_favorite(&path));
    let a = app.clone();
    window.on_delete_game(move || a.delete_game());
    let a = app.clone();
    window.on_open_settings(move || a.open_settings());
    let a = app.clone();
    window.on_apply_settings(move || a.apply_settings());
    let a = app.clone();
    window.on_choose_folder(move || a.choose_folder());
    let a = app.clone();
    window.on_pick_settings_game(move |ui| a.pick_settings_game(ui));
    let a = app.clone();
    window.on_locate_game(move |ui| a.locate_game(ui));
    // Nach Maximieren oder Größerziehen: kurz warten, bis die Größe steht, dann an gleicher Stelle neu dekodieren.
    let weak_app = Rc::downgrade(&app);
    window.on_screen_resized(move || {
        let Some(a) = weak_app.upgrade() else { return };
        let weak_app = Rc::downgrade(&a);
        a.resize_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(250),
            move || {
                let Some(a) = weak_app.upgrade() else { return };
                if a.state.borrow().clip.is_some() {
                    let w = a.window();
                    a.select_game(w.get_selected_game(), false); // Zeitleisten-Abstände für die neue Breite
                    a.play_from(w.get_position() as f64, w.get_playing());
                }
            },
        );
    });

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

    // Beim Autostart mit Windows (`--tray`) still im Tray starten, sonst gleich das Fenster zeigen.
    if !std::env::args().any(|a| a == "--tray") {
        window.show()?;
        round_corners(&window);
    }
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
            {"EventID": 6, "EventName": "GameEnd", "EventTime": 140.0, "Result": "Win"},
            {"EventID": 7, "EventName": "ChampionKill", "EventTime": 125.0, "KillerName": "Mitspieler", "VictimName": "Gegner", "Assisters": ["Jonas"]}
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
        assert_eq!(
            labels,
            ["Kill", "Tod", "Doublekill", "Dragon", "Sieg", "Assist"]
        );
        // Tode und Assists sind anfangs aus
        let wanted: Vec<_> = labels
            .iter()
            .filter(|l| GameClips::default().wants(l))
            .collect();
        assert_eq!(wanted, ["Kill", "Doublekill", "Dragon", "Sieg"]);
    }

    #[test]
    fn mixes_microphone_into_game_audio() {
        let mut chunk: Vec<u8> = [0.25f32, 0.9, -0.5]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let mut mic = VecDeque::from([0.5f32, 0.5]);
        mix(&mut chunk, &mut mic);
        let out: Vec<f32> = chunk
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        assert_eq!(out, [0.75, 1.0, -0.5]); // begrenzt auf 1.0, ohne Mikrofonton unverändert
        assert!(mic.is_empty());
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
            event_id: 8,
            event_name: "ChampionKill".into(),
            event_time: 139.0,
            killer_name: "Jonas".into(),
            ..Default::default()
        });
        let hits = w.poll(&game);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0], (Duration::from_secs(2), "Kill".to_string()));
    }

    /// Prozess-Loopback (Nur-Spielsound) und Mikrofon an echten Geräten: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn opens_process_loopback_and_microphone() {
        wasapi::initialize_mta().ok().unwrap();
        let mut client =
            wasapi::AudioClient::new_application_loopback_client(std::process::id(), true).unwrap();
        let mode = wasapi::StreamMode::EventsShared {
            autoconvert: true,
            buffer_duration_hns: 2_000_000,
        };
        client
            .initialize_client(&stream_format(), wasapi::Direction::Capture, mode, None)
            .unwrap();
        let _event = client.set_get_eventhandle().unwrap();
        client.start_stream().unwrap();

        let mics = microphones();
        assert!(!mics.is_empty(), "kein Mikrofon gefunden");
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let weak = Arc::downgrade(&queue);
        let id = mics[0].0.clone();
        thread::spawn(move || capture_microphone(&id, weak));
        thread::sleep(Duration::from_millis(500));
        assert!(!queue.lock().unwrap().is_empty(), "Mikrofon liefert nichts");
    }

    /// Echte Aufnahme mit Bildschirm, GPU und Sound: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn records_and_saves_a_clip() {
        let dir = std::env::temp_dir().join("clipr-smoke");
        let buffer = dir.join("buffer");
        fs::create_dir_all(&dir).unwrap();
        let start = SystemTime::now();
        let mut child = start_recorder(&buffer, &Settings::default()).unwrap();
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
    fn storage_limit_deletes_oldest_but_keeps_favorites_and_newest() {
        let clips: Vec<(String, u64)> = ["a.mp4", "b.mp4", "c.mp4", "d.mp4"]
            .iter()
            .map(|n| (n.to_string(), 10))
            .collect();
        let none = HashSet::new();
        assert!(over_limit(&clips, &none, 40).is_empty(), "passt genau");
        assert_eq!(over_limit(&clips, &none, 25), ["a.mp4", "b.mp4"]);
        let fav: HashSet<String> = ["a.mp4".to_string()].into();
        assert_eq!(
            over_limit(&clips, &fav, 25),
            ["b.mp4", "c.mp4"],
            "Favorit wird übersprungen"
        );
        // Limit kleiner als alles: der neueste Clip bleibt trotzdem
        assert_eq!(over_limit(&clips, &none, 0), ["a.mp4", "b.mp4", "c.mp4"]);
    }

    #[test]
    fn continues_a_torn_league_game() {
        let clips = std::env::temp_dir().join("clipr-torn-test");
        let _ = fs::remove_dir_all(&clips);
        let old = GameLog {
            id: "2026-12-08_17-56-47".into(),
            game: "lol".into(),
            champion: "Dr. Mundo".into(),
            length: 11.0 * 60.0,
            events: vec![LoggedEvent {
                game_time: 300.0,
                label: "Kill".into(),
                clip: "a/k.mp4".into(),
                offset: 1.0,
            }],
            folder: "a".into(),
            ..Default::default()
        };
        fs::create_dir_all(clips.join("a")).unwrap();
        fs::write(clips.join("a/k.mp4"), b"").unwrap();
        write_log(&clips, &old);
        let new = |id: &str, champion: &str| GameLog {
            id: id.into(),
            champion: champion.into(),
            ..Default::default()
        };
        // 13 Minuten nach dem Start, Spielzeit 12:40: dasselbe Spiel
        let torn = torn_game(&clips, &new("2026-12-08_18-09-47", "Dr. Mundo"), 760.0);
        assert_eq!(torn.map(|g| g.folder), Some("a".into()));
        // anderer Champion, oder ein neues Spiel kurz nach dem alten (Spielzeit passt nicht zum Abstand)
        assert!(torn_game(&clips, &new("2026-12-08_18-09-47", "Sion"), 760.0).is_none());
        assert!(torn_game(&clips, &new("2026-12-08_18-40-00", "Dr. Mundo"), 700.0).is_none());
        let _ = fs::remove_dir_all(&clips);
    }

    #[test]
    fn clip_paths_use_windows_separators() {
        // Explorers /select findet Dateien mit `/` im Pfad nicht und öffnet dann irgendeinen Ordner.
        let p = clip_path("2026-12-07_17-25-32_Sejuani/2026-12-07_17-55-58_Sieg.mp4");
        assert!(!p.to_string_lossy().contains('/'), "{}", p.display());
        assert!(p.ends_with(
            Path::new("2026-12-07_17-25-32_Sejuani").join("2026-12-07_17-55-58_Sieg.mp4")
        ));
    }

    #[test]
    fn favorites_appear_as_their_own_list_on_top() {
        let dir = std::env::temp_dir().join("clipr-favorites-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for name in [
            "2026-11-27_21-10-00_Kill.mp4",
            "2026-11-27_21-10-05_Doublekill.mp4",
        ] {
            fs::write(dir.join(name), b"").unwrap();
        }
        let fav: HashSet<String> = ["2026-11-27_21-10-05_Doublekill.mp4".to_string()].into();
        let games = load_games(&dir, &fav);
        assert_eq!(game_title(&games[0]), "Favoriten");
        assert_eq!(games[0].events.len(), 1);
        assert_eq!(games[0].events[0].label, "Doublekill");
        assert_eq!(
            game_title(&games[1]),
            "Einzelne Clips",
            "Favorit bleibt auch in seinem Spiel"
        );
        assert_eq!(games[1].events.len(), 2);
    }

    #[test]
    fn labels_days_and_event_icons() {
        assert_eq!(
            day_label("2026-11-30_20-00-00", "2026-11-30", "2026-11-29"),
            "Heute"
        );
        assert_eq!(
            day_label("2026-11-29_23-59-00", "2026-11-30", "2026-11-29"),
            "Gestern"
        );
        assert_eq!(
            day_label("2026-11-27_21-03-10", "2026-11-30", "2026-11-29"),
            "27.11.2026"
        );
        assert_eq!(
            day_label("", "2026-11-30", "2026-11-29"),
            "Ohne Spielprotokoll"
        );
        assert_eq!(day_label(FAVORITES, "2026-11-30", "2026-11-29"), "");
        assert_eq!(
            local_date(SystemTime::UNIX_EPOCH + Duration::from_secs(1_764_500_000)).len(),
            10
        );
        assert_eq!(event_kind("Pentakill"), 1);
        assert_eq!(event_kind("Tod"), 8);
        assert_eq!(event_kind("Clip"), 9);
    }

    #[test]
    fn escapes_apostrophes_for_ffmpeg_concat() {
        let line = concat_line(Path::new(r"C:\Users\D'Angelo\Temp\seg01.ts"));
        assert_eq!(line, "file 'C:\\Users\\D'\\''Angelo\\Temp\\seg01.ts'\n");
    }

    #[test]
    fn keeps_the_same_game_selected_when_the_list_shifts() {
        let game = |id: &str| GameLog {
            id: id.into(),
            ..Default::default()
        };
        // Favoriten-Liste taucht oben auf: das angesehene Spiel rutscht von 0 auf 1
        let games = [
            game(FAVORITES),
            game("2026-11-28_00-16"),
            game("2026-11-27_23-43"),
        ];
        assert_eq!(keep_selection(Some("2026-11-28_00-16"), 0, &games), 1);
        // Spiel gelöscht: gleiche Position, also das nächste
        assert_eq!(keep_selection(Some("weg"), 1, &games), 1);
        // Liste kürzer als die alte Position, oder leer
        assert_eq!(keep_selection(None, 7, &games), 2);
        assert_eq!(keep_selection(None, 3, &[]), 0);
    }

    #[test]
    fn deleting_a_game_keeps_favorites() {
        let ev = |clip: &str| LoggedEvent {
            game_time: 0.0,
            label: "Kill".into(),
            clip: clip.into(),
            offset: 0.0,
        };
        let game = GameLog {
            events: vec![ev("a.mp4"), ev("b.mp4"), ev("a.mp4"), ev("c.mp4")],
            ..Default::default()
        };
        let (doomed, kept) = game_deletion(&game, &HashSet::new());
        assert_eq!(
            (doomed, kept),
            (vec!["a.mp4".into(), "b.mp4".into(), "c.mp4".into()], 0),
            "jeder Clip nur einmal"
        );
        let fav: HashSet<String> = ["b.mp4".to_string()].into();
        assert_eq!(
            game_deletion(&game, &fav),
            (vec!["a.mp4".into(), "c.mp4".into()], 1)
        );
    }

    #[test]
    fn takes_old_settings_over_for_every_game() {
        let old = br#"{"clip_deaths": true, "pre_roll": 20, "fps": 30}"#;
        let s = parse_settings(old).unwrap();
        assert_eq!(s.fps, 30);
        for kind in games::ALL {
            let c = s.clips(kind);
            assert!(c.clip_deaths && c.clip_kills);
            assert_eq!((c.pre_roll, c.post_roll), (20, 5));
        }
        // Danach getrennt je Spiel
        let mut s = s;
        s.games.get_mut("cs2").unwrap().clip_deaths = false;
        let s = parse_settings(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert!(!s.clips(games::Kind::Cs2).wants("Tod"));
        assert!(s.clips(games::Kind::League).wants("Tod"));
    }

    #[test]
    fn merges_close_highlights_into_one_clip() {
        let t0 = Instant::now();
        let at = SystemTime::now();
        let mut pending = None;
        let roll = GameClips::default().roll();
        assert!(plan_highlight(&mut pending, t0, at, 100.0, "Kill".into(), roll).is_none());
        // 3 s später: Doublekill hängt sich an, der Clip läuft länger
        assert!(
            plan_highlight(
                &mut pending,
                t0 + Duration::from_secs(3),
                at,
                103.0,
                "Doublekill".into(),
                roll
            )
            .is_none()
        );
        let p = pending.as_ref().unwrap();
        assert_eq!((p.label.as_str(), p.events.len()), ("Doublekill", 2));
        assert_eq!(p.deadline, t0 + Duration::from_secs(3) + roll.1);
        // nach MAX_MERGE: neuer Clip, der alte kommt zum Speichern zurück
        let done =
            plan_highlight(&mut pending, t0 + MAX_MERGE, at, 140.0, "Ace".into(), roll).unwrap();
        assert_eq!(done.events.len(), 2);
        assert_eq!(pending.unwrap().label, "Ace");
    }

    #[test]
    fn spreads_overlapping_timeline_markers() {
        let close = |v: Vec<f64>, want: &[f64]| {
            assert!(
                v.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-9),
                "{v:?} != {want:?}"
            );
        };
        // Kill und Doublekill 3 s auseinander: der zweite rückt auf Mindestabstand
        close(spread(vec![0.30, 0.31, 0.80], 0.05), &[0.30, 0.35, 0.80]);
        // ganz rechts kein Platz: zurückschieben statt über den Rand
        close(spread(vec![0.5, 0.99, 1.0], 0.05), &[0.5, 0.95, 1.0]);
        // weit genug auseinander: unverändert
        close(spread(vec![0.1, 0.5, 0.9], 0.05), &[0.1, 0.5, 0.9]);
        // zu viele für die Breite: gleichmäßig verteilt
        close(spread(vec![0.5; 5], 0.3), &[0.0, 0.25, 0.5, 0.75, 1.0]);
    }

    #[test]
    fn crops_game_window_to_its_monitor() {
        let monitor = (2560, 0, 5120, 1440); // zweiter Monitor rechts
        // Fenster im Fenstermodus: Innenbereich relativ zum Monitor, ungerade Breite wird gerade
        assert_eq!(
            crop_to_monitor((2700, 100, 4621, 1180), monitor, 1),
            Some(Region {
                output: 1,
                x: 140,
                y: 100,
                w: 1920,
                h: 1080
            })
        );
        // Fenster ragt über den Rand: auf den Monitor begrenzt
        assert_eq!(
            crop_to_monitor((2400, -20, 3000, 600), monitor, 1),
            Some(Region {
                output: 1,
                x: 0,
                y: 0,
                w: 440,
                h: 600
            })
        );
        // minimiertes oder winziges Fenster: lieber ganzer Monitor als Briefmarke
        assert_eq!(
            crop_to_monitor((-32000, -32000, -31840, -31972), monitor, 1),
            None
        );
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
        assert_eq!(game_title(&g), "League of Legends");
        assert_eq!(
            game_facts(&g),
            ["21:03", "32:10 Spielzeit", "0 Highlights"],
            "ohne Ergebnis kein leerer Eintrag"
        );
        g.champion = "Ahri".into();
        g.result = "Sieg".into();
        assert_eq!(game_title(&g), "Ahri", "Ergebnis steht getrennt daneben");
        g.events.push(LoggedEvent {
            game_time: 1.0,
            label: "Kill".into(),
            clip: "a.mp4".into(),
            offset: 15.0,
        });
        assert_eq!(
            game_facts(&g),
            ["Sieg", "21:03", "32:10 Spielzeit", "1 Highlight"]
        );
        assert_eq!(game_time(&g), "21:03");
    }

    #[test]
    fn loads_games_and_loose_clips() {
        let dir = std::env::temp_dir().join("clipr-library-test");
        let _ = fs::remove_dir_all(&dir);
        let folder = "2026-11-27_21-03-10_Ahri";
        fs::create_dir_all(dir.join(folder)).unwrap();
        for name in [
            "2026-11-27_21-03-10_Ahri/2026-11-27_21-10-00_Kill.mp4",
            "2026-11-27_21-03-10_Ahri/2026-11-27_21-20-00_Ace.mp4",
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
        let mut log = GameLog {
            id: "2026-11-27_21-03-10".into(),
            champion: "Ahri".into(),
            result: "Sieg".into(),
            length: 1900.0,
            // unsortiert und mit einem Clip, der inzwischen gelöscht wurde
            events: vec![
                ev(
                    900.0,
                    "Ace",
                    "2026-11-27_21-03-10_Ahri/2026-11-27_21-20-00_Ace.mp4",
                ),
                ev(
                    300.0,
                    "Kill",
                    "2026-11-27_21-03-10_Ahri/2026-11-27_21-10-00_Kill.mp4",
                ),
                ev(400.0, "Weg", "2026-11-27_21-03-10_Ahri/weg.mp4"),
            ],
            ..Default::default()
        };
        log.folder = game_folder(&log);
        assert_eq!(log.folder, folder);
        write_log(&dir, &log);
        assert!(dir.join(folder).join(GAME_LOG).exists());

        let games = load_games(&dir, &HashSet::new());
        assert_eq!(games.len(), 2);
        let labels: Vec<_> = games[0].events.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, ["Kill", "Ace"]);
        assert_eq!(game_title(&games[1]), "Einzelne Clips");
        assert_eq!(games[1].events[0].label, "Alt");
    }
}
