//! Eingebauter Clip-Player: FFmpeg dekodiert (HEVC inklusive, ohne Windows-Codec-Erweiterung),
//! Bild als RGBA-Frames in die Slint-UI, Ton per WASAPI. Der Ton gibt den Takt vor.

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::io::Read;
use std::path::Path;
use std::process::{Child, ChildStdout, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const FPS: f64 = 30.0;

pub struct ClipInfo {
    pub width: u32,
    pub height: u32,
    pub duration: f64,
}

pub fn probe(path: &Path) -> Option<ClipInfo> {
    let out = crate::tool("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height:format=duration",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    Some(ClipInfo {
        width: v["streams"][0]["width"].as_u64()? as u32,
        height: v["streams"][0]["height"].as_u64()? as u32,
        duration: v["format"]["duration"].as_str()?.parse().ok()?,
    })
}

/// Bildgröße, die genau in die Player-Fläche passt (Seitenverhältnis bleibt, nie größer als das Original).
/// Der Software-Renderer skaliert nur grob, darum dekodiert FFmpeg gleich in Anzeigegröße.
pub fn view_size(info: &ClipInfo, box_w: u32, box_h: u32) -> (u32, u32) {
    let scale = (box_w as f64 / info.width as f64)
        .min(box_h as f64 / info.height as f64)
        .min(1.0);
    let even = |v: f64| ((v / 2.0).round() as u32 * 2).max(2);
    (
        even(info.width as f64 * scale),
        even(info.height as f64 * scale),
    )
}

/// Eine laufende Wiedergabe. Fallenlassen stoppt sie.
pub struct Playback {
    stop: Arc<AtomicBool>,
    children: Vec<Child>,
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for c in &mut self.children {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Startet bei `from` Sekunden. `still` zeigt nur ein Standbild (Vorschau, Spulen im Pausenzustand).
/// `on_frame(bild, position)` und `on_end()` laufen im UI-Thread.
pub fn start(
    path: &Path,
    size: (u32, u32),
    from: f64,
    still: bool,
    on_frame: impl Fn(Image, f64) + Send + Clone + 'static,
    on_end: impl FnOnce() + Send + 'static,
) -> std::io::Result<Playback> {
    let (w, h) = size;
    let stop = Arc::new(AtomicBool::new(false));
    let clock: Arc<Mutex<Option<Instant>>> = Arc::default();
    let seek = format!("{from:.3}");

    let mut video_args = vec![
        "-hide_banner",
        "-loglevel",
        "error",
        "-hwaccel",
        "auto",
        "-ss",
        &seek,
        "-i",
    ];
    let path_str = path.to_string_lossy();
    video_args.push(&path_str);
    let filter = format!("scale={w}:{h}:flags=lanczos,fps={FPS}");
    video_args.extend(["-an", "-vf", &filter, "-f", "rawvideo", "-pix_fmt", "rgba"]);
    if still {
        video_args.extend(["-frames:v", "1"]);
    }
    video_args.push("-");
    let mut video = crate::tool("ffmpeg")
        .args(&video_args)
        .stdout(Stdio::piped())
        .stdin(Stdio::null())
        .spawn()?;
    let frames = video.stdout.take().expect("stdout ist piped");
    let mut children = vec![video];

    if !still {
        let mut audio = crate::tool("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-ss", &seek, "-i"])
            .arg(path)
            .args(["-vn", "-f", "f32le", "-ar", "48000", "-ac", "2", "-"])
            .stdout(Stdio::piped())
            .stdin(Stdio::null())
            .spawn()?;
        let samples = audio.stdout.take().expect("stdout ist piped");
        children.push(audio);
        let (stop, clock) = (stop.clone(), clock.clone());
        thread::spawn(move || {
            let _ = play_audio(samples, &stop, &clock); // ohne Tonspur oder Gerät läuft das Bild allein weiter
        });
    }

    let stop2 = stop.clone();
    thread::spawn(move || show_frames(frames, w, h, from, still, &stop2, &clock, on_frame, on_end));
    Ok(Playback { stop, children })
}

#[allow(clippy::too_many_arguments)]
fn show_frames(
    mut src: ChildStdout,
    w: u32,
    h: u32,
    from: f64,
    still: bool,
    stop: &Arc<AtomicBool>,
    clock: &Mutex<Option<Instant>>,
    on_frame: impl Fn(Image, f64) + Send + Clone + 'static,
    on_end: impl FnOnce() + Send + 'static,
) {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let mut start: Option<Instant> = None;
    let mut n = 0u32;
    while !stop.load(Ordering::Relaxed) && src.read_exact(&mut buf).is_ok() {
        if !still {
            // Takt vom Ton übernehmen; kommt der nicht binnen 500 ms, läuft das Bild nach eigener Uhr.
            let t0 = *start.get_or_insert_with(|| {
                let waited = Instant::now();
                loop {
                    if let Some(t) = *clock.lock().unwrap() {
                        return t;
                    }
                    if waited.elapsed() > Duration::from_millis(500) || stop.load(Ordering::Relaxed)
                    {
                        return Instant::now();
                    }
                    thread::sleep(Duration::from_millis(5));
                }
            });
            let due = t0 + Duration::from_secs_f64(n as f64 / FPS);
            let now = Instant::now();
            if now < due {
                thread::sleep(due - now);
            } else if now - due > Duration::from_millis(100) {
                n += 1; // zu spät: Bild auslassen, damit es zum Ton aufschließt
                continue;
            }
        }
        let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&buf, w, h);
        let pos = from + n as f64 / FPS;
        let (cb, stop) = (on_frame.clone(), stop.clone());
        let _ = slint::invoke_from_event_loop(move || {
            if !stop.load(Ordering::Relaxed) {
                cb(Image::from_rgba8(pixels), pos);
            }
        });
        n += 1;
    }
    if !still && !stop.load(Ordering::Relaxed) {
        let _ = slint::invoke_from_event_loop(on_end);
    }
}

fn play_audio(
    mut src: ChildStdout,
    stop: &AtomicBool,
    clock: &Mutex<Option<Instant>>,
) -> Result<(), Box<dyn std::error::Error>> {
    wasapi::initialize_mta().ok()?;
    let device = wasapi::DeviceEnumerator::new()?.get_default_device(wasapi::Direction::Render)?;
    let mut client = device.get_iaudioclient()?;
    let format = wasapi::WaveFormat::new(32, 32, wasapi::SampleType::Float, 48_000, 2, None);
    let (default_period, _) = client.get_device_period()?;
    let mode = wasapi::StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: default_period * 4,
    };
    client.initialize_client(&format, wasapi::Direction::Render, mode, None)?;
    let ready = client.set_get_eventhandle()?;
    let render = client.get_audiorenderclient()?;

    let mut buf = Vec::new();
    let mut started = false;
    while !stop.load(Ordering::Relaxed) {
        let frames = client.get_available_space_in_frames()? as usize;
        buf.resize(frames * 8, 0);
        if src.read_exact(&mut buf).is_err() {
            break;
        }
        render.write_to_device(&buf, None)?;
        if !started {
            client.start_stream()?;
            *clock.lock().unwrap() = Some(Instant::now());
            started = true;
        }
        let _ = ready.wait_for_event(1000);
    }
    let _ = client.stop_stream();
    Ok(())
}
