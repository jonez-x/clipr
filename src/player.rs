//! Eingebauter Clip-Player: FFmpeg dekodiert (HEVC inklusive, ohne Windows-Codec-Erweiterung),
//! Bild als RGBA-Frames in die Slint-UI, Ton per WASAPI. Der Ton gibt den Takt vor.

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::io::Read;
use std::path::Path;
use std::process::{Child, ChildStdout, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Lautstärke der Wiedergabe, 0…1, als f32-Bits (gilt sofort, auch während ein Clip läuft).
static VOLUME: AtomicU32 = AtomicU32::new(0x3f80_0000); // 1.0

pub fn set_volume(v: f32) {
    VOLUME.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
}

#[derive(Clone)]
pub struct ClipInfo {
    pub width: u32,
    pub height: u32,
    pub duration: f64,
    pub fps: f64,
    pub keyframes: Vec<f64>, // Sekunden; FFmpeg kann nur dort sofort mit dem Dekodieren beginnen
}

impl ClipInfo {
    /// Letztes Schlüsselbild bis `t`. Mitten im Block müsste FFmpeg erst bis zu 2 s Bilder dekodieren
    /// (~300 ms), bevor das erste Bild kommt.
    pub fn keyframe_before(&self, t: f64) -> f64 {
        self.keyframes
            .iter()
            .copied()
            .filter(|k| *k <= t)
            .fold(0.0, f64::max)
    }
}

/// `60/1` oder `30000/1001` → Bilder pro Sekunde, für die Anzeige auf 24…60 begrenzt.
fn parse_rate(rate: &str) -> f64 {
    let (n, d) = rate.split_once('/').unwrap_or((rate, "1"));
    let fps = n.parse::<f64>().unwrap_or(30.0) / d.parse::<f64>().unwrap_or(1.0).max(1.0);
    if fps.is_finite() && fps > 0.0 {
        fps.clamp(24.0, 60.0)
    } else {
        30.0
    }
}

/// Schon gelesene Clips: ein Klick auf denselben Clip braucht dann kein ffprobe mehr.
/// Clips ändern sich nach dem Speichern nicht, darum reicht der Pfad als Schlüssel.
static PROBED: Mutex<Vec<(std::path::PathBuf, ClipInfo)>> = Mutex::new(Vec::new());

pub fn probe(path: &Path) -> Option<ClipInfo> {
    if let Some((_, info)) = PROBED.lock().unwrap().iter().find(|(p, _)| p == path) {
        return Some(info.clone());
    }
    let info = probe_file(path)?;
    PROBED
        .lock()
        .unwrap()
        .push((path.to_path_buf(), info.clone()));
    Some(info)
}

fn probe_file(path: &Path) -> Option<ClipInfo> {
    let out = crate::tool("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,avg_frame_rate:format=duration:packet=pts_time,flags",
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
        fps: parse_rate(v["streams"][0]["avg_frame_rate"].as_str().unwrap_or("30/1")),
        keyframes: v["packets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["flags"].as_str().is_some_and(|f| f.starts_with('K')))
            .filter_map(|p| p["pts_time"].as_str()?.parse().ok())
            .collect(),
    })
}

/// Vorschaubild für die Galerie: ein Bild bei `at` Sekunden, 480 px breit.
pub fn thumbnail(path: &Path, at: f64) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    const W: u32 = 480;
    let out = crate::tool("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-hwaccel",
            "auto",
            "-ss",
            &format!("{at:.3}"),
            "-i",
        ])
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &format!("scale={W}:-2:flags=lanczos"),
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-",
        ])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let h = (out.stdout.len() / (W as usize * 4)) as u32;
    (h > 0).then(|| SharedPixelBuffer::clone_from_slice(&out.stdout[..(W * h * 4) as usize], W, h))
}

/// Vorgeladene Startbilder der Highlights des gewählten Spiels: (Clip, Startzeit, Bild).
/// Ein Klick zeigt das Bild sofort, während FFmpeg im Hintergrund startet.
static PRELOADED: Mutex<Vec<(std::path::PathBuf, f64, SharedPixelBuffer<Rgba8Pixel>)>> =
    Mutex::new(Vec::new());
/// Zählt bei jedem neuen Vorladen hoch; ein älterer Vorlade-Thread hört dann auf.
static PRELOAD_RUN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Lädt im Hintergrund für jedes Highlight (Clip, Sekunde im Clip) das Bild, bei dem die Wiedergabe beginnt,
/// in der Größe der Player-Fläche `area`. Ersetzt, was für das vorige Spiel vorgeladen war.
pub fn preload(highlights: Vec<(std::path::PathBuf, f64)>, area: (u32, u32)) {
    let run = PRELOAD_RUN.fetch_add(1, Ordering::Relaxed) + 1;
    PRELOADED.lock().unwrap().clear();
    thread::spawn(move || {
        // shortcut: höchstens 16 Bilder (je ~6 MB bei 1440p), reicht für fast jedes Spiel; sonst nach Bedarf laden.
        for (path, offset) in highlights.into_iter().take(16) {
            if PRELOAD_RUN.load(Ordering::Relaxed) != run {
                return;
            }
            let Some(info) = probe(&path) else { continue };
            let from = info.keyframe_before(offset - 3.0);
            let (w, h) = view_size(&info, area.0, area.1);
            if let Some(img) = frame_at(&path, from, w, h) {
                let mut list = PRELOADED.lock().unwrap();
                if PRELOAD_RUN.load(Ordering::Relaxed) == run {
                    list.push((path, from, img));
                }
            }
        }
    });
}

/// Vorgeladenes Bild, wenn Clip, Startzeit und Größe passen.
pub fn preloaded(path: &Path, from: f64, size: (u32, u32)) -> Option<Image> {
    PRELOADED
        .lock()
        .unwrap()
        .iter()
        .find(|(p, t, img)| p == path && *t == from && (img.width(), img.height()) == size)
        .map(|(_, _, img)| Image::from_rgba8(img.clone()))
}

/// Ein einzelnes Bild bei `at` Sekunden, genau `w`×`h` groß.
fn frame_at(path: &Path, at: f64, w: u32, h: u32) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let out = crate::tool("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-ss",
            &format!("{at:.3}"),
            "-i",
        ])
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &format!("scale={w}:{h}:flags=lanczos"),
        ])
        .args(["-f", "rawvideo", "-pix_fmt", "rgba", "-"])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let len = (w * h * 4) as usize;
    (out.stdout.len() >= len).then(|| SharedPixelBuffer::clone_from_slice(&out.stdout[..len], w, h))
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
    fps: f64,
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
        // Ohne -hwaccel: die GPU-Dekodierung braucht ~130 ms zum Einrichten, und das spürt man bei jedem Klick.
        "-ss",
        &seek,
        "-i",
    ];
    let path_str = path.to_string_lossy();
    video_args.push(&path_str);
    let filter = format!("scale={w}:{h}:flags=lanczos,fps={fps}");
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
    thread::spawn(move || {
        show_frames(
            frames,
            (w, h, fps),
            from,
            still,
            &stop2,
            &clock,
            on_frame,
            on_end,
        )
    });
    Ok(Playback { stop, children })
}

#[allow(clippy::too_many_arguments)]
fn show_frames(
    mut src: ChildStdout,
    (w, h, fps): (u32, u32, f64),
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
        // Das Bild gibt den Takt vor und läuft sofort los; der Ton springt beim Start an dieselbe Stelle.
        // Würde das Bild auf den Ton warten, stünde es nach jedem Klick bis zu einer halben Sekunde still.
        if !still {
            let t0 = *start.get_or_insert_with(|| {
                let t = Instant::now();
                *clock.lock().unwrap() = Some(t);
                t
            });
            let due = t0 + Duration::from_secs_f64(n as f64 / fps);
            let now = Instant::now();
            if now < due {
                thread::sleep(due - now);
            } else if now - due > Duration::from_millis(100) {
                n += 1; // zu spät: Bild auslassen, damit es wieder im Takt ist
                continue;
            }
        }
        let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&buf, w, h);
        let pos = from + n as f64 / fps;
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

    // Warten, bis das erste Bild zu sehen ist, und die seitdem vergangene Zeit im Ton überspringen.
    let t0 = loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        if let Some(t) = *clock.lock().unwrap() {
            break t;
        }
        thread::sleep(Duration::from_millis(2));
    };
    let behind = (t0.elapsed().as_secs_f64() * 48_000.0) as u64 * 8;
    std::io::copy(&mut (&mut src).take(behind), &mut std::io::sink())?;

    let mut buf = Vec::new();
    let mut started = false;
    while !stop.load(Ordering::Relaxed) {
        let frames = client.get_available_space_in_frames()? as usize;
        buf.resize(frames * 8, 0);
        if src.read_exact(&mut buf).is_err() {
            break;
        }
        let volume = f32::from_bits(VOLUME.load(Ordering::Relaxed));
        if volume < 1.0 {
            for sample in buf.as_chunks_mut::<4>().0 {
                *sample = (f32::from_le_bytes(*sample) * volume).to_le_bytes();
            }
        }
        render.write_to_device(&buf, None)?;
        if !started {
            client.start_stream()?;
            started = true;
        }
        let _ = ready.wait_for_event(1000);
    }
    let _ = client.stop_stream();
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "braucht einen echten Clip"]
    fn makes_thumbnail() {
        let clip = std::env::var("CLIPR_TEST_CLIP").unwrap();
        let img = super::thumbnail(std::path::Path::new(&clip), 5.0).unwrap();
        assert_eq!(img.width(), 480);
        assert!(img.height() > 100, "{}", img.height());
        assert!(img.as_bytes().iter().any(|&b| b > 40), "nicht nur schwarz");
    }

    #[test]
    #[ignore = "braucht einen echten Clip"]
    fn probes_real_clip_once() {
        let clip = std::env::var("CLIPR_TEST_CLIP").unwrap();
        let path = std::path::Path::new(&clip);
        let t = std::time::Instant::now();
        let info = super::probe(path).unwrap();
        let first = t.elapsed();
        let t = std::time::Instant::now();
        super::probe(path).unwrap();
        eprintln!(
            "{} Schlüsselbilder, erstes Mal {first:?}, danach {:?}",
            info.keyframes.len(),
            t.elapsed()
        );
        assert!(info.keyframes.len() > 5);
        assert!(t.elapsed() < std::time::Duration::from_millis(5));
    }

    #[test]
    fn finds_keyframe_before() {
        let info = super::ClipInfo {
            width: 1,
            height: 1,
            duration: 30.0,
            fps: 60.0,
            keyframes: vec![0.04, 2.07, 4.12, 6.16],
        };
        assert_eq!(info.keyframe_before(5.0), 4.12);
        assert_eq!(info.keyframe_before(4.12), 4.12);
        assert_eq!(info.keyframe_before(0.0), 0.0);
    }

    #[test]
    fn reads_frame_rates() {
        assert_eq!(super::parse_rate("60/1"), 60.0);
        assert!((super::parse_rate("30000/1001") - 29.97).abs() < 0.01);
        assert_eq!(super::parse_rate("0/0"), 30.0);
        assert_eq!(super::parse_rate("144/1"), 60.0);
    }
}
