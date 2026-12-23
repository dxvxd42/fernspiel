//! Einstellungen in ~/.config/fernspiel/einstellungen.toml (die PIN liegt getrennt in ~/.config/fernspiel/pin).

use crate::sitzung::Bildprofil;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Einstellungen {
    /// 720 oder 1080
    pub aufloesung: u32,
    pub bitrate_kbit: u32,
    /// Anzeige im Bildschirmtakt mit 1 Bild Puffer (+17 ms). Standard aus (Messung 20.12.: bringt wenig).
    pub glaettung: bool,
    pub vollbild: bool,
    /// Früher: Adresse der (einzigen) chiaki-ng-Konsole. Gilt weiter für die erste chiaki-ng-Konsole, bis die
    /// Adresse in den Einstellungen gespeichert wird (dann steht sie in konsolen.toml und dieses Feld wird leer).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub adresse: String,
    /// Gewählte Konsole (`Konsole::kennung`); leer = die erste
    pub konsole: String,
    /// Vibration aus dem Haptik-Signal erst ab dieser Stärke (0–255); darunter liegt das Grundsignal vieler Spiele
    pub haptik_schwelle: u8,
    /// Widerstand der adaptiven Trigger
    pub trigger: Stufe,
    /// Stärke der Vibration
    pub vibration: Stufe,
}

/// Stärkestufe für Trigger und Vibration (wie in den PS5-Einstellungen). Reihenfolge = schwach → stark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stufe {
    Aus,
    Schwach,
    Mittel,
    #[default]
    Stark,
}

impl Stufe {
    /// Wert aus CHIAKI_EVENT_TRIGGER_INTENSITY / _HAPTIC_INTENSITY: 0 = aus, 1 = stark, 2 = mittel, 3 = schwach
    pub fn von_ps5(wert: u32) -> Stufe {
        match wert {
            0 => Stufe::Aus,
            1 => Stufe::Stark,
            2 => Stufe::Mittel,
            _ => Stufe::Schwach,
        }
    }

    /// Index in der Auswahlleiste des Startfensters (Aus, Schwach, Mittel, Stark)
    pub fn index(self) -> i32 {
        self as i32
    }

    pub fn von_index(i: i32) -> Stufe {
        match i {
            0 => Stufe::Aus,
            1 => Stufe::Schwach,
            2 => Stufe::Mittel,
            _ => Stufe::Stark,
        }
    }

    pub fn von_text(t: &str) -> Option<Stufe> {
        match t {
            "aus" => Some(Stufe::Aus),
            "schwach" => Some(Stufe::Schwach),
            "mittel" => Some(Stufe::Mittel),
            "stark" => Some(Stufe::Stark),
            _ => None,
        }
    }

    /// Verstärkung der Vibration aus dem Haptik-Tonsignal (nach der Schwelle). Das Signal ist leise: im Nutzertest
    /// 20.12. lag es auf „Stark“ (damals ×1) nie über 127 von 255, über 64 nur in 1,1 % der Takte → zu schwach
    /// (Nutzer 21.12.). Stark ×2,5 bringt 16–31 → 40–77, 32–63 → 80–157, 64–127 → 160–255.
    pub fn haptik_verstaerkung(self) -> f32 {
        match self {
            Stufe::Aus => 0.0,
            Stufe::Schwach => 0.9,
            Stufe::Mittel => 1.6,
            Stufe::Stark => 2.5,
        }
    }

    /// Faktor für RUMBLE-Ereignisse der PS5 (schon volle Skala, darum höchstens 1)
    pub fn faktor(self) -> f32 {
        match self {
            Stufe::Aus => 0.0,
            Stufe::Schwach => 0.35,
            Stufe::Mittel => 0.6,
            Stufe::Stark => 1.0,
        }
    }

    /// Abschwächung der Trigger-Kraft im DualSense: Byte 36 des Effektpakets („MotorPowerLevel“), 0–7 in Schritten
    /// von 12,5 %. Laut Protokollbeschreibung UNTERES Halbbyte = Trigger, oberes = Vibration.
    /// chiaki-ng schreibt die Trigger-Stufe ins obere Halbbyte (0x60/0x90) – Nutzertest 20.12.: so ändern sich die
    /// Trigger nicht. Daher hier unten.
    pub fn trigger_byte(self) -> u8 {
        let minderung = match self {
            Stufe::Stark => 0,
            Stufe::Mittel => 3,
            Stufe::Schwach | Stufe::Aus => 6,
        };
        minderung
    }
}

impl Default for Einstellungen {
    fn default() -> Self {
        Einstellungen {
            aufloesung: 1080,
            bitrate_kbit: 15000,
            glaettung: false,
            vollbild: true,
            adresse: String::new(),
            konsole: String::new(),
            haptik_schwelle: 16,
            trigger: Stufe::Stark,
            vibration: Stufe::Stark,
        }
    }
}

/// Standard-Bitrate je Auflösung (wie chiaki-ng)
pub fn standard_bitrate(aufloesung: u32) -> u32 {
    if aufloesung == 720 { 10000 } else { 15000 }
}

pub fn ordner() -> PathBuf {
    crate::config::pfad().parent().unwrap().parent().unwrap().join("fernspiel")
}

fn pfad() -> PathBuf {
    ordner().join("einstellungen.toml")
}

impl Einstellungen {
    /// Fehlt die Datei, gelten die Standardwerte.
    pub fn laden() -> Result<Self, String> {
        let p = pfad();
        match std::fs::read_to_string(&p) {
            Ok(text) => toml::from_str(&text).map_err(|e| format!("{}: {e}", p.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", p.display())),
        }
    }

    pub fn speichern(&self) -> Result<(), String> {
        let p = pfad();
        std::fs::create_dir_all(ordner()).map_err(|e| format!("{}: {e}", ordner().display()))?;
        let text = toml::to_string(self).map_err(|e| e.to_string())?;
        // erst in eine Nachbardatei schreiben, dann umbenennen: nie eine halbe Datei
        let tmp = p.with_extension("toml.neu");
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &p).map_err(|e| format!("{}: {e}", p.display()))
    }

    pub fn profil(&self) -> Bildprofil {
        let mut profil = Bildprofil::default();
        if self.aufloesung == 720 {
            (profil.breite, profil.hoehe) = (1280, 720);
        }
        profil.bitrate_kbit = self.bitrate_kbit;
        profil
    }

    /// Kurzbeschreibung für das Startfenster, z. B. „1080p · 15 Mbit/s · Vollbild“
    pub fn kurztext(&self) -> String {
        let mut teile = vec![format!("{}p", self.aufloesung), format!("{} Mbit/s", self.bitrate_kbit / 1000)];
        if self.glaettung {
            teile.push("Glättung".into());
        }
        teile.push(if self.vollbild { "Vollbild" } else { "Fenster" }.into());
        teile.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stufen_hin_und_zurueck() {
        let e = Einstellungen { trigger: Stufe::Schwach, vibration: Stufe::Aus, ..Default::default() };
        let text = toml::to_string(&e).unwrap();
        assert!(text.contains("trigger = \"schwach\""), "{text}");
        assert!(text.contains("vibration = \"aus\""), "{text}");
        assert_eq!(toml::from_str::<Einstellungen>(&text).unwrap(), e);
    }

    #[test]
    fn alte_datei_ohne_neue_felder() {
        let alt = "aufloesung = 1080\nbitrate_kbit = 15000\nglaettung = false\nvollbild = true\nadresse = \"\"\n";
        let e: Einstellungen = toml::from_str(alt).unwrap();
        assert_eq!((e.trigger, e.vibration, e.haptik_schwelle), (Stufe::Stark, Stufe::Stark, 16));
    }

    #[test]
    fn schwaechere_stufe_gewinnt() {
        assert_eq!(Stufe::von_ps5(2).min(Stufe::Stark), Stufe::Mittel);
        assert_eq!(Stufe::Stark.min(Stufe::Schwach), Stufe::Schwach);
        assert_eq!(Stufe::von_ps5(0).min(Stufe::Stark), Stufe::Aus);
        for i in 0..4 {
            assert_eq!(Stufe::von_index(i).index(), i);
        }
        assert_eq!((Stufe::Stark.trigger_byte(), Stufe::Mittel.trigger_byte(), Stufe::Schwach.trigger_byte()), (0x00, 0x03, 0x06));
    }
}
