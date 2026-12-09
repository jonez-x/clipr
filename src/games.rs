//! Die unterstützten Spiele: Namen, Erkennung von Rainbow Six Siege und TFT und die Spiel-Icons.
//!
//! Die Icons stammen aus den installierten Spieldateien des Nutzers (nicht aus dem Repo, die Logos gehören
//! Riot, Valve und Ubisoft). Gelesen wird beim Start aus den üblichen Installationsorten und bei jeder Aufnahme
//! aus der laufenden Spieldatei, zwischengespeichert in `%APPDATA%\Clipr\icons`.

use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    League,
    Cs2,
    Siege,
    Tft,
}

pub const ALL: [Kind; 4] = [Kind::League, Kind::Cs2, Kind::Siege, Kind::Tft];

impl Kind {
    /// Kennung im Spielprotokoll (`game.json`).
    pub fn id(self) -> &'static str {
        match self {
            Kind::League => "lol",
            Kind::Cs2 => "cs2",
            Kind::Siege => "r6",
            Kind::Tft => "tft",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::League => "League of Legends",
            Kind::Cs2 => "Counter-Strike 2",
            Kind::Siege => "Rainbow Six Siege",
            Kind::Tft => "Teamfight Tactics",
        }
    }

    /// Nummer für die UI (1…4, 0 = kein Spiel), siehe `GameIcon` in app.slint.
    pub fn ui(self) -> i32 {
        match self {
            Kind::League => 1,
            Kind::Cs2 => 2,
            Kind::Siege => 3,
            Kind::Tft => 4,
        }
    }

    pub fn from_id(id: &str) -> Option<Kind> {
        ALL.into_iter().find(|k| k.id() == id)
    }
}

/// Spiel eines Protokolls. Protokolle vor 0.5.0 kennen ihr Spiel nicht: CS2-Spiele erkennt man an der Karte.
pub fn of_log(game: &str, champion: &str) -> Kind {
    const CS_MAPS: [&str; 12] = [
        "Dust2", "Mirage", "Inferno", "Nuke", "Ancient", "Anubis", "Vertigo", "Overpass", "Train",
        "Office", "Italy", "Cache",
    ];
    Kind::from_id(game).unwrap_or(if CS_MAPS.contains(&champion) {
        Kind::Cs2
    } else {
        Kind::League
    })
}

// --- Rainbow Six Siege: kein offizielles Event-Interface, nur Prozess und Fenster ---

const SIEGE_EXES: [&str; 3] = [
    "RainbowSix.exe",
    "RainbowSix_Vulkan.exe",
    "RainbowSix_DX11.exe",
];

/// Prozess-ID des laufenden Siege (nicht des BattlEye-Starters).
fn siege_pid() -> Option<u32> {
    pid_of(&SIEGE_EXES)
}

/// Erster laufender Prozess mit einem dieser Dateinamen.
fn pid_of(exes: &[&str]) -> Option<u32> {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = None;
        let mut ok = Process32FirstW(snap, &mut entry).is_ok();
        while ok {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if exes.iter().any(|e| e.eq_ignore_ascii_case(&name)) {
                found = Some(entry.th32ProcessID);
                break;
            }
            ok = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = windows::Win32::Foundation::CloseHandle(snap);
        found
    }
}

/// Das größte sichtbare Fenster von Siege; `None`, solange das Spiel nicht läuft.
pub fn siege_window() -> Option<windows::Win32::Foundation::HWND> {
    window_of(siege_pid()?)
}

/// Läuft der TFT-Client? Er läuft auch in der Lobby; ob ein Spiel läuft, steht im Log (siehe tft.rs).
pub fn tft_running() -> bool {
    pid_of(&TFT_EXES).is_some()
}

const TFT_EXES: [&str; 1] = ["TFTClient-Win64-Shipping.exe"];

/// Das Fenster von TFT.
pub fn tft_window() -> Option<windows::Win32::Foundation::HWND> {
    window_of(pid_of(&TFT_EXES)?)
}

/// Größtes sichtbares Fenster eines Prozesses.
fn window_of(pid: u32) -> Option<windows::Win32::Foundation::HWND> {
    use windows::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClientRect, GetWindowThreadProcessId, IsWindowVisible,
    };
    use windows::core::BOOL;
    struct Search {
        pid: u32,
        best: Option<(HWND, i32)>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> BOOL {
        let search = unsafe { &mut *(data.0 as *mut Search) };
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        let mut r = RECT::default();
        if pid == search.pid
            && unsafe { IsWindowVisible(hwnd) }.as_bool()
            && unsafe { GetClientRect(hwnd, &mut r) }.is_ok()
        {
            let area = (r.right - r.left) * (r.bottom - r.top);
            if search.best.is_none_or(|(_, a)| area > a) {
                search.best = Some((hwnd, area));
            }
        }
        true.into()
    }
    let mut search = Search { pid, best: None };
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&mut search as *mut Search as isize));
    }
    search
        .best
        .filter(|(_, area)| *area > 64 * 64)
        .map(|(hwnd, _)| hwnd)
}

// --- Icons ---

fn icon_cache(kind: Kind) -> PathBuf {
    crate::settings_path()
        .with_file_name("icons")
        .join(format!("{}.rgba", kind.id()))
}

/// Zwischengespeichertes Icon, falls Clipr das Spiel schon einmal gefunden hat.
pub fn icon(kind: Kind) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let bytes = std::fs::read(icon_cache(kind)).ok()?;
    let (head, pixels) = bytes.split_at_checked(8)?;
    let w = u32::from_le_bytes(head[..4].try_into().ok()?);
    let h = u32::from_le_bytes(head[4..].try_into().ok()?);
    (pixels.len() == (w * h * 4) as usize && w > 0)
        .then(|| SharedPixelBuffer::clone_from_slice(pixels, w, h))
}

/// Sucht Icons für Spiele, die noch keins haben, an den üblichen Installationsorten. Liefert, ob neue dazukamen.
pub fn find_icons() -> bool {
    let mut found = false;
    for kind in ALL {
        if icon_cache(kind).exists() {
            continue;
        }
        if let Some(exe) = install_paths(kind).into_iter().find(|p| p.is_file()) {
            found |= save_icon(kind, &exe);
        }
    }
    found
}

/// Spiel in einem vom Nutzer gewählten Ordner suchen und sein Icon übernehmen; so gilt es als installiert.
pub fn locate(kind: Kind, dir: &Path) -> bool {
    let names: &[&str] = match kind {
        Kind::League => &["LeagueClient.exe", "League of Legends.exe"],
        Kind::Tft => &["TFTClient.exe", "TFTClient-Win64-Shipping.exe"],
        Kind::Cs2 => &["cs2.exe"],
        Kind::Siege => &SIEGE_EXES,
    };
    find_file(dir, names, 5, &mut 5000).is_some_and(|exe| save_icon(kind, &exe))
}

/// Sucht eine der Dateien bis `depth` Ordner tief; `budget` begrenzt die Ordner, falls jemand C:\ wählt.
fn find_file(dir: &Path, names: &[&str], depth: u32, budget: &mut u32) -> Option<PathBuf> {
    *budget = budget.checked_sub(1)?;
    let mut subdirs = Vec::new();
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if names.iter().any(|n| name.eq_ignore_ascii_case(n)) && path.is_file() {
            return Some(path);
        }
        if depth > 0 && entry.file_type().is_ok_and(|t| t.is_dir()) {
            subdirs.push(path);
        }
    }
    subdirs
        .iter()
        .find_map(|d| find_file(d, names, depth - 1, budget))
}

/// Icon aus der laufenden Spieldatei übernehmen (bei Aufnahmebeginn, falls noch keins da ist).
pub fn remember_icon(kind: Kind, pid: u32) -> bool {
    !icon_cache(kind).exists() && exe_of(pid).is_some_and(|exe| save_icon(kind, &exe))
}

fn save_icon(kind: Kind, exe: &Path) -> bool {
    let Some((w, h, rgba)) = extract_icon(exe) else {
        return false;
    };
    let path = icon_cache(kind);
    let _ = std::fs::create_dir_all(path.parent().unwrap_or(&path));
    let mut bytes = Vec::with_capacity(8 + rgba.len());
    bytes.extend(w.to_le_bytes());
    bytes.extend(h.to_le_bytes());
    bytes.extend(rgba);
    std::fs::write(path, bytes).is_ok()
}

/// Übliche Orte der Spieldatei, deren Icon wir zeigen.
fn install_paths(kind: Kind) -> Vec<PathBuf> {
    let libraries = crate::cs2::steam_libraries();
    let steam = |rel: &str| {
        libraries
            .iter()
            .map(|l| l.join("steamapps").join("common").join(rel))
            .collect::<Vec<_>>()
    };
    let riot = |rel: &str| {
        ["C:\\Riot Games", "D:\\Riot Games", "E:\\Riot Games"]
            .into_iter()
            .map(|d| Path::new(d).join(rel))
            .collect::<Vec<_>>()
    };
    match kind {
        Kind::League => riot("League of Legends\\LeagueClient.exe"),
        Kind::Tft => riot("Teamfight Tactics\\Live\\TFTClient.exe"),
        Kind::Cs2 => steam(r"Counter-Strike Global Offensive\game\bin\win64\cs2.exe"),
        Kind::Siege => {
            let mut paths = steam(r"Tom Clancy's Rainbow Six Siege\RainbowSix.exe");
            if let Some(dir) = ubisoft_install(635) {
                paths.push(dir.join("RainbowSix.exe"));
            }
            paths.push(PathBuf::from(
                r"C:\Program Files (x86)\Ubisoft\Ubisoft Game Launcher\games\Tom Clancy's Rainbow Six Siege\RainbowSix.exe",
            ));
            paths
        }
    }
}

/// Installationsordner eines Ubisoft-Connect-Spiels (Siege hat die Nummer 635).
fn ubisoft_install(id: u32) -> Option<PathBuf> {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::{HSTRING, w};
    let key = HSTRING::from(format!(
        r"SOFTWARE\WOW6432Node\Ubisoft\Launcher\Installs\{id}"
    ));
    let mut buf = [0u16; 512];
    let mut size = (buf.len() * 2) as u32;
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &key,
            w!("InstallDir"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
        .ok()
        .ok()?;
    }
    let len = buf.iter().position(|&c| c == 0)?;
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

fn exe_of(pid: u32) -> Option<PathBuf> {
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::core::PWSTR;
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = windows::Win32::Foundation::CloseHandle(process);
        ok.ok()?;
        Some(PathBuf::from(String::from_utf16_lossy(
            &buf[..len as usize],
        )))
    }
}

/// Erstes Icon der Datei in 64 px als RGBA.
fn extract_icon(exe: &Path) -> Option<(u32, u32, Vec<u8>)> {
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC,
        GetDIBits, GetObjectW, ReleaseDC,
    };
    use windows::Win32::UI::Shell::SHDefExtractIconW;
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
    use windows::core::HSTRING;
    const SIZE: u32 = 64;
    unsafe {
        let mut icon = HICON::default();
        SHDefExtractIconW(
            &HSTRING::from(exe.as_os_str()),
            0,
            0,
            Some(&mut icon),
            None,
            SIZE,
        )
        .ok()
        .ok()?;
        let mut info = ICONINFO::default();
        let got = GetIconInfo(icon, &mut info);
        let _ = DestroyIcon(icon);
        got.ok()?;
        let mut bm = BITMAP::default();
        GetObjectW(
            info.hbmColor.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut _),
        );
        let (w, h) = (bm.bmWidth.max(0) as u32, bm.bmHeight.max(0) as u32);
        let mut header = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // von oben nach unten
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(None);
        let lines = GetDIBits(
            dc,
            info.hbmColor,
            0,
            h,
            Some(pixels.as_mut_ptr() as *mut _),
            &mut header,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, dc);
        let _ = DeleteObject(info.hbmColor.into());
        let _ = DeleteObject(info.hbmMask.into());
        if lines == 0 || w == 0 {
            return None;
        }
        let opaque = pixels.chunks(4).all(|p| p[3] == 0); // alte Icons ohne Alphakanal
        for p in pixels.chunks_mut(4) {
            p.swap(0, 2); // BGRA → RGBA
            if opaque {
                p[3] = 255;
            }
        }
        Some((w, h, pixels))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_games_of_old_logs() {
        assert_eq!(of_log("", "Ahri"), Kind::League);
        assert_eq!(of_log("", "Mirage"), Kind::Cs2);
        assert_eq!(of_log("r6", ""), Kind::Siege);
        assert_eq!(Kind::from_id("cs2"), Some(Kind::Cs2));
    }

    #[test]
    fn finds_window_of_a_running_process() {
        // Siege gibt es hier nicht; die Suche nach Prozess und Fenster ist dieselbe, also mit dem Explorer prüfen.
        let pid = pid_of(&["explorer.exe"]).expect("Explorer läuft");
        assert!(window_of(pid).is_some());
        assert_eq!(pid_of(&["gibt-es-nicht.exe"]), None);
        assert_eq!(siege_window(), None);
    }

    #[test]
    #[ignore = "sucht installierte Spiele auf diesem PC"]
    fn finds_installed_game_icons() {
        find_icons();
        for kind in ALL {
            eprintln!(
                "{}: {:?}",
                kind.name(),
                icon(kind).map(|i| (i.width(), i.height()))
            );
        }
    }

    #[test]
    fn finds_the_game_file_in_subfolders() {
        let root = std::env::temp_dir().join("clipr-locate-test");
        let deep = root.join(r"game\bin\win64");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("CS2.exe"), b"").unwrap();
        let found = find_file(&root, &["cs2.exe"], 5, &mut 100);
        assert_eq!(found, Some(deep.join("CS2.exe")));
        assert!(find_file(&root, &["cs2.exe"], 1, &mut 100).is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    #[ignore = "liest ein Icon aus einer Windows-Datei"]
    fn extracts_an_icon() {
        let (w, h, rgba) = extract_icon(Path::new(r"C:\Windows\explorer.exe")).unwrap();
        assert!(w >= 32 && h >= 32, "{w}x{h}");
        assert!(rgba.chunks(4).any(|p| p[3] > 0));
    }
}
