//! Clips für Discord: ohne Nitro sind Uploads auf 20 MB begrenzt. Größere Clips werden auf der Grafikkarte
//! neu kodiert, mit genau so viel Bitrate, wie in 20 MB passt; bei wenig Bitrate kleiner und mit 30 fps.

use crate::{Vendor, chosen_vendor, ffmpeg, load_settings, player};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;

const LIMIT: u64 = 20 * 1000 * 1000;
const AUDIO_KBPS: u32 = 128;

/// Liefert die Datei für die Zwischenablage und ob sie verkleinert wurde.
/// `progress` bekommt 0…100, während FFmpeg arbeitet.
pub fn shrink(path: &Path, progress: impl Fn(u32)) -> std::io::Result<(PathBuf, bool)> {
    if std::fs::metadata(path)?.len() <= LIMIT {
        return Ok((path.to_path_buf(), false));
    }
    let dir = std::env::temp_dir().join("clipr-discord");
    std::fs::create_dir_all(&dir)?;
    let out = dir.join(path.file_name().unwrap_or_default());
    if std::fs::metadata(&out).is_ok_and(|m| m.len() <= LIMIT && m.len() > 0) {
        return Ok((out, true)); // schon einmal verkleinert
    }
    let info =
        player::probe(path).ok_or_else(|| std::io::Error::other("Clip lässt sich nicht lesen"))?;
    let vendor = chosen_vendor(&load_settings());
    // 3 % Luft für den MP4-Container; wird es trotzdem zu groß, mit weniger Bitrate noch einmal.
    let mut budget = 0.97;
    for _ in 0..3 {
        let kbps = video_kbps(LIMIT as f64 * budget, info.duration);
        encode(path, &out, &info, vendor, kbps, &progress)?;
        if std::fs::metadata(&out)?.len() <= LIMIT {
            return Ok((out, true));
        }
        budget *= 0.85;
    }
    let _ = std::fs::remove_file(&out);
    Err(std::io::Error::other("Clip passt nicht in 20 MB"))
}

/// Videobitrate, die zusammen mit dem Ton in `bytes` passt.
fn video_kbps(bytes: f64, duration: f64) -> u32 {
    let total = bytes * 8.0 / 1000.0 / duration.max(1.0);
    (total as u32).saturating_sub(AUDIO_KBPS).max(300)
}

/// Höhe und Bildrate passend zur Bitrate: lieber 720p scharf als 1440p matschig.
fn target(kbps: u32, height: u32, fps: f64) -> (u32, u32) {
    let h = match kbps {
        6000.. => 1440,
        3500.. => 1080,
        1800.. => 720,
        _ => 540,
    };
    (
        h.min(height),
        if kbps < 1800 { 30 } else { fps.round() as u32 },
    )
}

fn encode(
    input: &Path,
    out: &Path,
    info: &player::ClipInfo,
    vendor: Vendor,
    kbps: u32,
    progress: &impl Fn(u32),
) -> std::io::Result<()> {
    let (h, fps) = target(kbps, info.height, info.fps);
    let (b, max, buf) = (
        format!("{kbps}k"),
        format!("{}k", kbps * 3 / 2),
        format!("{}k", kbps * 2),
    );
    let rate: Vec<&str> = match vendor {
        Vendor::Nvidia => vec![
            "-c:v",
            "hevc_nvenc",
            "-preset",
            "p5", // p7 braucht doppelt so lange und sieht bei dieser Bitrate kaum besser aus
            "-tune",
            "hq",
            "-multipass",
            "qres",
            "-rc",
            "vbr",
        ],
        Vendor::Amd => vec!["-c:v", "hevc_amf", "-quality", "quality", "-rc", "vbr_peak"],
        Vendor::Intel => vec!["-c:v", "hevc_qsv", "-preset", "slower"],
    };
    let mut child = ffmpeg()
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-hwaccel",
            "auto",
            "-i",
        ])
        .arg(input)
        .args([
            "-vf",
            &format!("scale=-2:{h}:flags=lanczos,fps={fps},format=nv12"),
        ])
        .args(&rate)
        .args([
            "-b:v",
            &b,
            "-maxrate",
            &max,
            "-bufsize",
            &buf,
            "-g",
            &(fps * 2).to_string(),
        ])
        .args([
            "-c:a",
            "aac",
            "-b:a",
            &format!("{AUDIO_KBPS}k"),
            "-movflags",
            "+faststart",
        ])
        .args(["-progress", "pipe:1", "-nostats"])
        .arg(out)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().expect("stdout ist piped");
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        if let Some(us) = line
            .strip_prefix("out_time_us=")
            .and_then(|v| v.parse::<f64>().ok())
        {
            progress((us / 1e6 / info.duration * 100.0).clamp(0.0, 99.0) as u32);
        }
    }
    let result = child.wait_with_output()?;
    if !result.status.success() {
        let _ = std::fs::remove_file(out);
        return Err(std::io::Error::other(format!(
            "FFmpeg: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_bitrate_and_size() {
        // 30 s in 20 MB: gut 5 Mbit/s, also 1080p mit voller Bildrate
        let kbps = video_kbps(LIMIT as f64 * 0.97, 30.0);
        assert!((5000..5100).contains(&kbps), "{kbps}");
        assert_eq!(target(kbps, 1440, 60.0), (1080, 60));
        // langer Clip: wenig Bitrate, kleiner und 30 fps; nie größer als das Original
        assert_eq!(
            target(video_kbps(LIMIT as f64, 120.0), 1440, 60.0),
            (540, 30)
        );
        assert_eq!(target(9000, 720, 60.0), (720, 60));
    }
}

#[cfg(test)]
mod try_real {
    #[test]
    #[ignore = "braucht einen echten Clip und die Grafikkarte"]
    fn shrinks_real_clip() {
        let clip = std::env::var("CLIPR_TEST_CLIP").unwrap();
        let t = std::time::Instant::now();
        let (out, shrunk) =
            super::shrink(std::path::Path::new(&clip), |p| eprint!("{p} ")).unwrap();
        let size = std::fs::metadata(&out).unwrap().len();
        eprintln!("\n{} {shrunk} {size} in {:?}", out.display(), t.elapsed());
        assert!(size <= super::LIMIT);
    }
}
