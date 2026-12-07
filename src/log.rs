//! Protokoll zur Fehlersuche: alles landet in `%APPDATA%\Clipr\clipr.log`, und was während eines Spiels
//! passiert, zusätzlich als `log.txt` im Ordner des Spiels. Nutzer können es kopieren und schicken.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

const MAX_BYTES: u64 = 2 << 20; // dann wird clipr.log zu clipr.old.log, damit es nicht endlos wächst

/// Zeilen des laufenden Spiels; `None` zwischen den Spielen.
static GAME: Mutex<Option<String>> = Mutex::new(None);

pub fn path() -> PathBuf {
    crate::settings_path().with_file_name("clipr.log")
}

pub fn line(msg: impl AsRef<str>) {
    let text = format!("{}  {}\n", crate::local_timestamp(), msg.as_ref());
    eprint!("{text}");
    if let Some(game) = GAME.lock().unwrap().as_mut() {
        game.push_str(&text);
    }
    let path = path();
    let _ = fs::create_dir_all(path.parent().unwrap_or(&path));
    if fs::metadata(&path).is_ok_and(|m| m.len() > MAX_BYTES) {
        let _ = fs::rename(&path, path.with_file_name("clipr.old.log"));
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(text.as_bytes());
    }
}

/// Ab jetzt zählt alles zum neuen Spiel.
pub fn start_game() {
    *GAME.lock().unwrap() = Some(String::new());
}

pub fn end_game() {
    *GAME.lock().unwrap() = None;
}

/// Bisheriges Protokoll des laufenden Spiels.
pub fn game_text() -> String {
    GAME.lock().unwrap().clone().unwrap_or_default()
}

/// Das ganze Protokoll von Clipr, die neuesten 200 KB.
pub fn app_text() -> String {
    let bytes = fs::read(path()).unwrap_or_default();
    let tail = &bytes[bytes.len().saturating_sub(200_000)..];
    String::from_utf8_lossy(tail).into_owned()
}
