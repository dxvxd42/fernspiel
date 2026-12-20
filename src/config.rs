//! Liest die bestehende chiaki-ng-Registrierung aus ~/.config/Chiaki/Chiaki.conf (Qt-INI-Format).

use std::collections::HashMap;
use std::path::PathBuf;

/// Eine bei der PS5 registrierte Konsole. Enthält Geheimnisse: nie ausgeben oder loggen.
pub struct Konsole {
    pub name: String,
    pub adresse: String,
    pub ziel: i32,
    pub regist_key: Vec<u8>,
    pub rp_key: Vec<u8>,
    pub rp_key_type: i32,
    pub server_mac: Vec<u8>,
}

impl Konsole {
    /// Kennung fürs Aufwecken: der regist key als Hex-Zahl gelesen (wie in chiaki-ng).
    pub fn aufweck_kennung(&self) -> Result<u64, String> {
        let ende = self.regist_key.iter().position(|&b| b == 0).unwrap_or(self.regist_key.len());
        let text = std::str::from_utf8(&self.regist_key[..ende]).map_err(|_| "regist key ist kein Text")?;
        if text.is_empty() || text.len() > 8 {
            return Err("regist key hat falsche Länge".into());
        }
        u64::from_str_radix(text, 16).map_err(|_| "regist key ist keine Hex-Zahl".into())
    }
}

pub fn pfad() -> PathBuf {
    let basis = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").expect("HOME fehlt")).join(".config"));
    basis.join("Chiaki/Chiaki.conf")
}

fn pin_pfad() -> PathBuf {
    pfad().parent().unwrap().parent().unwrap().join("fernspiel/pin")
}

pub fn pin_gesetzt() -> bool {
    pin_pfad().exists()
}

pub fn pin_pruefen(pin: &str) -> Result<(), String> {
    if pin.len() != 4 || !pin.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Die Anmelde-PIN muss genau 4 Ziffern haben.".into());
    }
    Ok(())
}

/// Schreibt die PIN nur für den Nutzer lesbar (600), auch wenn die Datei schon mit anderen Rechten existiert.
pub fn speichere_pin(pin: &str) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    pin_pruefen(pin)?;
    let pfad = pin_pfad();
    std::fs::create_dir_all(pfad.parent().unwrap()).map_err(|e| format!("{}: {e}", pfad.display()))?;
    let mut datei = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&pfad)
        .map_err(|e| format!("{}: {e}", pfad.display()))?;
    datei
        .set_permissions(std::fs::Permissions::from_mode(0o600))
        .and_then(|_| datei.write_all(format!("{pin}\n").as_bytes()))
        .map_err(|e| format!("{}: {e}", pfad.display()))
}

/// Anmelde-PIN der PS5 aus ~/.config/fernspiel/pin (4 Ziffern). Datei muss nur für den Nutzer lesbar sein.
pub fn lade_pin() -> Result<String, String> {
    use std::os::unix::fs::PermissionsExt;
    let pfad = pin_pfad();
    let meta = std::fs::metadata(&pfad).map_err(|_| {
        format!("PS5 verlangt die Anmelde-PIN, aber {} fehlt (4 Ziffern hineinschreiben, chmod 600)", pfad.display())
    })?;
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(format!("{} ist für andere lesbar: chmod 600 ausführen", pfad.display()));
    }
    let pin = std::fs::read_to_string(&pfad).map_err(|e| format!("{}: {e}", pfad.display()))?;
    let pin = pin.trim().to_string();
    if pin.len() != 4 || !pin.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("{} muss genau 4 Ziffern enthalten", pfad.display()));
    }
    Ok(pin)
}

pub fn lade_konsolen() -> Result<Vec<Konsole>, String> {
    let pfad = pfad();
    let text = std::fs::read_to_string(&pfad).map_err(|e| format!("{} nicht lesbar: {e}", pfad.display()))?;
    let abschnitte = parse_ini(&text);

    let leer = HashMap::new();
    let registriert = gruppiere(abschnitte.get("registered_hosts").unwrap_or(&leer));
    let manuell = gruppiere(abschnitte.get("manual_hosts").unwrap_or(&leer));

    let mut konsolen = Vec::new();
    for felder in registriert {
        let wert = |k: &str| felder.get(k).cloned().unwrap_or_default();
        let text = |k: &str| String::from_utf8_lossy(&wert(k)).into_owned();
        let zahl = |k: &str| text(k).trim().parse::<i32>().unwrap_or(0);
        let server_mac = wert("server_mac");
        // Adresse: manueller Eintrag mit derselben MAC, sonst erster manueller Eintrag.
        let adresse = manuell
            .iter()
            .find(|m| m.get("registered_mac") == Some(&server_mac))
            .or(manuell.first())
            .and_then(|m| m.get("host"))
            .map(|h| String::from_utf8_lossy(h).into_owned())
            .ok_or("keine Adresse der PS5 in [manual_hosts]")?;
        konsolen.push(Konsole {
            name: text("server_nickname"),
            adresse,
            ziel: zahl("target"),
            regist_key: wert("rp_regist_key"),
            rp_key: wert("rp_key"),
            rp_key_type: zahl("rp_key_type"),
            server_mac,
        });
    }
    if konsolen.is_empty() {
        return Err("keine registrierte Konsole in der chiaki-ng-Konfiguration".into());
    }
    Ok(konsolen)
}

type Abschnitt = HashMap<String, Vec<u8>>;

fn parse_ini(text: &str) -> HashMap<String, Abschnitt> {
    let mut alle: HashMap<String, Abschnitt> = HashMap::new();
    let mut aktuell = String::from("General");
    for zeile in text.lines() {
        let zeile = zeile.trim();
        if zeile.is_empty() || zeile.starts_with(';') || zeile.starts_with('#') {
            continue;
        }
        if let Some(name) = zeile.strip_prefix('[').and_then(|z| z.strip_suffix(']')) {
            aktuell = name.to_string();
            continue;
        }
        if let Some((schluessel, wert)) = zeile.split_once('=') {
            alle.entry(aktuell.clone())
                .or_default()
                .insert(schluessel.trim().to_string(), qt_wert(wert.trim()));
        }
    }
    alle
}

/// `1\host=…`, `2\host=…` → eine Liste von Feldern je Nummer (Qt-Arrays).
fn gruppiere(abschnitt: &Abschnitt) -> Vec<Abschnitt> {
    let mut nach_nr: Vec<(u32, Abschnitt)> = Vec::new();
    for (schluessel, wert) in abschnitt {
        let Some((nr, feld)) = schluessel.split_once('\\') else { continue };
        let Ok(nr) = nr.parse::<u32>() else { continue };
        match nach_nr.iter_mut().find(|(n, _)| *n == nr) {
            Some((_, felder)) => {
                felder.insert(feld.to_string(), wert.clone());
            }
            None => nach_nr.push((nr, HashMap::from([(feld.to_string(), wert.clone())]))),
        }
    }
    nach_nr.sort_by_key(|(n, _)| *n);
    nach_nr.into_iter().map(|(_, f)| f).collect()
}

/// Entschlüsselt einen Qt-INI-Wert: Anführungszeichen, Escapes (\xHH, \0 …) und @ByteArray(…).
fn qt_wert(roh: &str) -> Vec<u8> {
    let roh = roh.strip_prefix('"').and_then(|r| r.strip_suffix('"')).unwrap_or(roh);
    let b = roh.as_bytes();
    let mut aus = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' || i + 1 >= b.len() {
            aus.push(b[i]);
            i += 1;
            continue;
        }
        i += 1;
        match b[i] {
            b'x' => {
                i += 1;
                let mut wert: u32 = 0;
                while i < b.len() && b[i].is_ascii_hexdigit() {
                    wert = wert * 16 + (b[i] as char).to_digit(16).unwrap();
                    i += 1;
                }
                aus.push(wert as u8);
            }
            b'0'..=b'7' => {
                let mut wert: u32 = 0;
                while i < b.len() && (b'0'..=b'7').contains(&b[i]) {
                    wert = wert * 8 + (b[i] - b'0') as u32;
                    i += 1;
                }
                aus.push(wert as u8);
            }
            c => {
                aus.push(match c {
                    b'a' => 0x07,
                    b'b' => 0x08,
                    b'f' => 0x0c,
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'v' => 0x0b,
                    other => other,
                });
                i += 1;
            }
        }
    }
    match aus.strip_prefix(b"@ByteArray(").and_then(|r| r.strip_suffix(b")")) {
        Some(inhalt) => inhalt.to_vec(),
        None => aus,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytearray_mit_escapes() {
        assert_eq!(qt_wert(r"@ByteArray(1a2b3c4d\0\0\0\0)"), b"1a2b3c4d\0\0\0\0");
        assert_eq!(qt_wert(r"@ByteArray(\x1f\x80Z\0)"), vec![0x1f, 0x80, b'Z', 0]);
        assert_eq!(qt_wert(r#""@ByteArray(a=b)""#), b"a=b");
        assert_eq!(qt_wert("192.168.1.50"), b"192.168.1.50");
    }

    #[test]
    fn aufweck_kennung() {
        let k = Konsole {
            name: String::new(),
            adresse: String::new(),
            ziel: 0,
            regist_key: b"1a2b3c4d\0\0\0\0".to_vec(),
            rp_key: vec![],
            rp_key_type: 0,
            server_mac: vec![],
        };
        assert_eq!(k.aufweck_kennung().unwrap(), 0x1a2b3c4d);
    }
}

#[cfg(test)]
mod abgleich {
    /// Manuell: `cargo test schluessel_pruefsummen -- --ignored --nocapture` (gibt nur Länge + Prüfsumme aus)
    #[test]
    #[ignore]
    fn schluessel_pruefsummen() {
        let k = super::lade_konsolen().unwrap().remove(0);
        for (name, b) in [("rp_key", &k.rp_key), ("rp_regist_key", &k.regist_key)] {
            let out = std::process::Command::new("sha256sum")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .and_then(|mut p| {
                    use std::io::Write;
                    p.stdin.take().unwrap().write_all(b)?;
                    p.wait_with_output()
                })
                .unwrap();
            println!("{name} len={} sha={}", b.len(), &String::from_utf8_lossy(&out.stdout)[..16]);
        }
    }
}
