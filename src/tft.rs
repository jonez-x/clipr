//! Teamfight Tactics. Seit Patch 18.6 hat TFT einen eigenen Client ohne Live Client API; Spielstand und
//! Highlights kommen aus dem Log, das TFT selbst schreibt (`%LOCALAPPDATA%\TFT\Saved\Logs\TFT.log`), die
//! Platzierung aus `TFTEoGStats.json` daneben.
//! shortcut: Riot garantiert das Log-Format nicht. Ändert ein Patch die Zeilen, bleiben Aufnahme und Clip-Taste,
//! nur die automatischen Clips fehlen; dann die Muster unten an ein neues Log anpassen.

use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn logs() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join(r"TFT\Saved\Logs")
}

#[derive(Default)]
pub struct Tick {
    pub highlights: Vec<(Duration, String)>, // wie lange her, Name
    pub result: Option<String>,              // „Platz 3“, sobald das Spiel vorbei ist
}

/// Liest das TFT-Log Stück für Stück mit.
#[derive(Default)]
pub struct Watcher {
    pos: u64,
    read_once: bool,
    in_game: bool,
    me: String, // eigene PUUID, für die Platzierung
    last: Option<(String, SystemTime)>,
}

impl Watcher {
    /// `Some`, solange ein Spiel läuft, und einmal beim Spielende (mit Platzierung).
    pub fn poll(&mut self) -> Option<Tick> {
        let mut file = std::fs::File::open(logs().join("TFT.log")).ok()?;
        let len = file.metadata().ok()?.len();
        if len < self.pos {
            self.pos = 0; // TFT neu gestartet, neues Log
        }
        let mut bytes = Vec::new();
        file.seek(SeekFrom::Start(self.pos)).ok()?;
        file.read_to_end(&mut bytes).ok()?;
        let complete = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        self.pos += complete as u64;
        // Beim ersten Lesen nur den Stand nachholen, alte Highlights nicht clippen.
        let history = !std::mem::replace(&mut self.read_once, true);
        let was = self.in_game;
        let mut tick = Tick::default();
        for line in String::from_utf8_lossy(&bytes[..complete]).lines() {
            self.read(line, history, &mut tick);
        }
        if was && !self.in_game {
            if let Some(place) = placement(&self.me) {
                tick.result = Some(format!("Platz {place}"));
                if place == 1 {
                    tick.highlights.push((Duration::ZERO, "Sieg".into()));
                }
            }
            return Some(tick);
        }
        self.in_game.then_some(tick)
    }

    fn read(&mut self, line: &str, history: bool, tick: &mut Tick) {
        if let Some(i) = line.find("/summoners/puuid/") {
            self.me = line[i + 17..].split('/').next().unwrap_or_default().into();
        }
        if line.contains("Session for teamfighttactics") && line.contains("updated phase from") {
            self.in_game = line
                .split(" to ")
                .nth(1)
                .is_some_and(|to| to.starts_with("Gameplay"));
        }
        if history || !self.in_game || !line.contains("Trigger[") {
            return; // „… was blocked“-Zeilen nennen dasselbe Ereignis, gespielt wird nur ein Trigger
        }
        let label = if line.contains("Audio.Event.VO.Army.Round.UnitCombatVictory") {
            "Runde"
        } else if line.contains("Audio.Event.VO.Unit.StarUp.3Star") {
            "3 Sterne"
        } else {
            return;
        };
        let now = SystemTime::now();
        let at = timestamp(line).filter(|t| *t <= now).unwrap_or(now);
        // Mehrere Einheiten jubeln über denselben Sieg.
        if self.last.as_ref().is_some_and(|(l, t)| {
            l == label && at.duration_since(*t).unwrap_or_default() < Duration::from_secs(10)
        }) {
            return;
        }
        self.last = Some((label.into(), at));
        let ago = now
            .duration_since(at)
            .unwrap_or_default()
            .min(Duration::from_secs(20));
        tick.highlights.push((ago, label.into()));
    }
}

/// Zeitstempel einer Logzeile (`[2026.11.04-17.31.52:146]`, UTC).
fn timestamp(line: &str) -> Option<SystemTime> {
    let s = line.get(1..24)?;
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (h, mi, se, ms) = (n(11..13)?, n(14..16)?, n(17..19)?, n(20..23)?);
    let days = days_from_civil(y, mo, d);
    let ms = ((days * 24 + h) * 60 + mi) * 60_000 + se * 1000 + ms;
    Some(UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).ok()?))
}

/// Tage seit dem 1.1.1970 (Howard Hinnant, days_from_civil).
pub fn days_from_civil(y: i64, mo: i64, d: i64) -> i64 {
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}

/// Eigene Platzierung aus der Endstatistik; in Double Up die des Teams.
fn placement(me: &str) -> Option<u32> {
    let path = logs().join("TFTEoGStats.json");
    let fresh = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().unwrap_or_default() < Duration::from_secs(600));
    if !fresh || me.is_empty() {
        return None;
    }
    let stats: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let place = stats["statsBlock"]["players"]
        .as_array()?
        .iter()
        .find(|p| p["PUUID"] == me)?["ffaStanding"]
        .as_u64()? as u32;
    let double_up = stats["queueType"]
        .as_str()
        .unwrap_or_default()
        .contains("DOUBLE_UP");
    Some(if double_up { place.div_ceil(2) } else { place })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_game_and_highlights_from_log_lines() {
        let mut w = Watcher::default();
        let mut tick = Tick::default();
        for line in [
            "[2026.11.04-17.30.31:961][162]RGIOPHttp: UTFTSummonerService::GetSummonerJwtByPuuid: Query Start | GET https://euw-red.lol.sgp.pvp.net/summoner-ledge/v1/regions/EUW1/summoners/puuid/ad7d7d0d-7744-5614-8a7c-45247e2dd663/jwt | Sessi",
            "[2026.11.04-17.30.32:438][190]RGIOPRiotGamesApiInternal: product-session: Session for teamfighttactics.live updated phase from None to Gameplay after 1464402608ms.",
            "[2026.11.04-17.31.52:146][657]TFT: [Client] TFTAudioEventSubsystem: Trigger[Audio.Event.VO.Army.Round.UnitCombatVictory] Actor[TFTCharacter_1 {DA_18_Cassiopeia}] Plays Event",
            "[2026.11.04-17.31.53:000][657]TFT: [Client] TFTAudioEventSubsystem: Trigger[Audio.Event.VO.Army.Round.UnitCombatVictory] Actor[TFTCharacter_2 {DA_18_Sett}] Plays Event",
            "[2026.11.04-17.32.57:361][565]TFT: [Client] TFTAudioEventSubsystem: Actor[TFTCharacter_3 {DA_18_Caitlyn}] and Event[Audio.Event.VO.Unit.StarUp.3Star] was blocked by InterruptChannel[AC_VO_Round]",
            "[2026.11.04-17.33.00:000][565]TFT: [Client] TFTAudioEventSubsystem: Trigger[Audio.Event.VO.Unit.StarUp.3Star] Actor[TFTCharacter_3 {DA_18_Caitlyn}] Plays Event",
        ] {
            w.read(line, false, &mut tick);
        }
        assert!(w.in_game);
        assert_eq!(w.me, "ad7d7d0d-7744-5614-8a7c-45247e2dd663");
        let labels: Vec<_> = tick.highlights.iter().map(|(_, l)| l.as_str()).collect();
        assert_eq!(labels, ["Runde", "3 Sterne"]);
        w.read(
            "[2026.11.04-17.57.12:000][1]RGIOPRiotGamesApiInternal: product-session: Session for teamfighttactics.live updated phase from Gameplay to Idle after 5ms.",
            false,
            &mut tick,
        );
        assert!(!w.in_game);
    }

    #[test]
    fn parses_log_timestamps_as_utc() {
        let t = timestamp("[2026.11.04-17.31.52:146][657]TFT").unwrap();
        assert_eq!(
            t.duration_since(UNIX_EPOCH).unwrap().as_millis(),
            1_793_813_512_146
        );
    }

    #[test]
    #[ignore = "liest das TFT-Log auf diesem PC"]
    fn reads_the_local_log() {
        let mut w = Watcher::default();
        let tick = w.poll();
        eprintln!(
            "im Spiel: {}, ich: {}, {:?}",
            w.in_game,
            w.me,
            tick.map(|t| t.result)
        );
    }
}
