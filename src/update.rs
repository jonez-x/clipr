//! Update-Prüfung: fragt GitHub nach dem neuesten Release, lädt auf Wunsch den Installer,
//! prüft seine SHA-256-Prüfsumme und startet ihn. Neben der lokalen League-API ist das die einzige
//! Netzwerkverbindung von Clipr; sie lässt sich in den Einstellungen abschalten.

use sha2::{Digest, Sha256};
use std::error::Error;
use std::process::Command;
use std::time::Duration;

const LATEST: &str = "https://api.github.com/repos/jonez-x/clipr/releases/latest";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const INSTALLER: &str = "clipr-setup.exe";

#[derive(Clone)]
pub struct Release {
    pub version: String,
    setup_url: String,
    checksum_url: String,
}

fn agent() -> ureq::Agent {
    // Anders als bei der League-API wird das Zertifikat hier geprüft.
    ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .build(),
        )
        .user_agent(format!("Clipr/{CURRENT}"))
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .into()
}

/// `v0.2.0` → (0, 2, 0). Vorabversionen wie `v0.3.0-beta` werden nicht angeboten.
fn parse(version: &str) -> Option<(u32, u32, u32)> {
    let v = version.trim().trim_start_matches('v');
    if v.contains('-') {
        return None;
    }
    let mut parts = v.split('.').map(|p| p.parse().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    matches!((parse(latest), parse(current)), (Some(l), Some(c)) if l > c)
}

/// Gibt es ein neueres Release mit Installer und Prüfsumme?
pub fn check() -> Result<Option<Release>, Box<dyn Error>> {
    #[derive(serde::Deserialize)]
    struct GhRelease {
        tag_name: String,
        assets: Vec<GhAsset>,
    }
    #[derive(serde::Deserialize)]
    struct GhAsset {
        name: String,
        browser_download_url: String,
    }

    let release: GhRelease = agent().get(LATEST).call()?.body_mut().read_json()?;
    if !is_newer(&release.tag_name, CURRENT) {
        return Ok(None);
    }
    let url = |name: &str| {
        release
            .assets
            .iter()
            .find(|a| a.name == name)
            .map(|a| a.browser_download_url.clone())
    };
    Ok(
        match (url(INSTALLER), url(&format!("{INSTALLER}.sha256"))) {
            (Some(setup_url), Some(checksum_url)) => Some(Release {
                version: release.tag_name.trim_start_matches('v').to_string(),
                setup_url,
                checksum_url,
            }),
            _ => None, // Release ohne Installer (noch im Upload): beim nächsten Mal wieder schauen
        },
    )
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Erste Spalte einer `sha256sum`-Zeile: `<hash>  <datei>`.
fn expected_hash(checksum_file: &str) -> String {
    checksum_file
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_lowercase()
}

/// Lädt den Installer, prüft die Prüfsumme und startet ihn. Der Installer beendet Clipr,
/// aktualisiert es und startet es danach wieder (`/LAUNCH=1`, siehe installer/clipr.iss).
pub fn install(release: &Release) -> Result<(), Box<dyn Error>> {
    let agent = agent();
    let checksum = agent
        .get(&release.checksum_url)
        .call()?
        .body_mut()
        .read_to_string()?;
    let setup = agent
        .get(&release.setup_url)
        .call()?
        .body_mut()
        .with_config()
        .limit(200 * 1024 * 1024)
        .read_to_vec()?;
    if sha256_hex(&setup) != expected_hash(&checksum) {
        return Err("Prüfsumme des Installers stimmt nicht, Update abgebrochen".into());
    }
    let path = std::env::temp_dir().join(format!("clipr-setup-{}.exe", release.version));
    std::fs::write(&path, &setup)?;

    // Der Installer muss außerhalb von Cliprs Job laufen, sonst stirbt er mit, sobald er Clipr beendet.
    use std::os::windows::process::CommandExt;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const ARGS: &str = "/SILENT /SUPPRESSMSGBOXES /NORESTART /LAUNCH=1";
    let direct = Command::new(&path)
        .raw_arg(ARGS)
        .creation_flags(CREATE_BREAKAWAY_FROM_JOB)
        .spawn();
    if direct.is_err() {
        // Läuft Clipr selbst in einem fremden Job ohne Ausstiegsrecht (z. B. aus einem Launcher gestartet),
        // startet der Explorer den Installer: der gehört zu keinem Job von Clipr.
        let script = format!(
            "(New-Object -ComObject Shell.Application).ShellExecute('{}', '{ARGS}')",
            path.display().to_string().replace('\'', "''")
        );
        let status = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .creation_flags(CREATE_NO_WINDOW)
            .status()?;
        if !status.success() {
            return Err("Installer ließ sich nicht starten".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    /// Kleiner Webserver, der zwei Anfragen beantwortet: die Prüfsumme und den Installer.
    fn serve(setup: Vec<u8>, checksum: String) -> Release {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let mut stream = stream.unwrap();
                let mut request = String::new();
                BufReader::new(&stream).read_line(&mut request).unwrap();
                let body = if request.contains(".sha256") {
                    checksum.as_bytes()
                } else {
                    &setup[..]
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(body).unwrap();
            }
        });
        Release {
            version: "test".into(),
            setup_url: format!("http://127.0.0.1:{port}/clipr-setup.exe"),
            checksum_url: format!("http://127.0.0.1:{port}/clipr-setup.exe.sha256"),
        }
    }

    #[test]
    fn refuses_installer_with_wrong_checksum() {
        let release = serve(
            b"kein echter Installer".to_vec(),
            format!("{}  clipr-setup.exe", sha256_hex(b"etwas anderes")),
        );
        let err = install(&release).unwrap_err().to_string();
        assert!(err.contains("Prüfsumme"), "{err}");
    }

    /// Echtes Update mit dist\clipr-setup.exe: installiert Clipr und startet es neu.
    /// cargo test installs_update -- --ignored
    #[test]
    #[ignore]
    fn installs_update_from_local_server() {
        let setup =
            std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/dist/clipr-setup.exe")).unwrap();
        let checksum = format!("{}  clipr-setup.exe\n", sha256_hex(&setup));
        install(&serve(setup, checksum)).unwrap();
    }
    #[test]
    fn compares_versions() {
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(
            is_newer("v0.10.0", "0.9.3"),
            "numerisch, nicht alphabetisch"
        );
        assert!(is_newer("v1.0.0", "0.99.99"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("v0.0.9", "0.1.0"));
        assert!(!is_newer("v0.3.0-beta", "0.1.0"), "keine Vorabversionen");
        assert!(!is_newer("kaputt", "0.1.0"));
    }

    #[test]
    fn checks_installer_hash() {
        // SHA-256 von "abc" (bekannter Testvektor)
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            expected_hash(
                "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD  clipr-setup.exe\r\n"
            ),
            sha256_hex(b"abc")
        );
    }
}
