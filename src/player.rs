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

pub struct ClipInfo {
    pub width: u32,
    pub height: u32,
    pub duration: f64,
    pub fps: f64,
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

pub fn probe(path: &Path) -> Option<ClipInfo> {
    let out = crate::tool("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,avg_frame_rate:format=duration",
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
        "-hwaccel",
        "auto",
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
            let due = t0 + Duration::from_secs_f64(n as f64 / fps);
            let now = Instant::now();
            if now < due {
                thread::sleep(due - now);
            } else if now - due > Duration::from_millis(100) {
                n += 1; // zu spät: Bild auslassen, damit es zum Ton aufschließt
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
            *clock.lock().unwrap() = Some(Instant::now());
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
    fn reads_frame_rates() {
        assert_eq!(super::parse_rate("60/1"), 60.0);
        assert!((super::parse_rate("30000/1001") - 29.97).abs() < 0.01);
        assert_eq!(super::parse_rate("0/0"), 30.0);
        assert_eq!(super::parse_rate("144/1"), 60.0);
    }
}
