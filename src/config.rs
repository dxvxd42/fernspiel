//! Registrierte Konsolen: eigene aus ~/.config/fernspiel/konsolen.toml (in Fernspiel registriert) und die
//! bestehende chiaki-ng-Registrierung aus ~/.config/Chiaki/Chiaki.conf (Qt-INI-Format).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// Eine bei der PS5 registrierte Konsole. Enthält Geheimnisse: nie ausgeben oder loggen.
#[derive(Clone)]
pub struct Konsole {
    pub name: String,
    pub adresse: String,
    pub ziel: i32,
    pub regist_key: Vec<u8>,
    pub rp_key: Vec<u8>,
    pub rp_key_type: i32,
    pub server_mac: Vec<u8>,
    /// In Fernspiel registriert (konsolen.toml), sonst aus chiaki-ng übernommen
    pub eigene: bool,
}

impl Konsole {
    /// Eindeutige Kennung für die Auswahl in den Einstellungen: die MAC-Adresse als Hex (sonst der Name)
    pub fn kennung(&self) -> String {
        if self.server_mac.is_empty() { self.name.clone() } else { hex(&self.server_mac) }
    }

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

/// Alle Konsolen: zuerst die aus chiaki-ng, dann die eigenen. Eine eigene mit derselben MAC ersetzt die aus
/// chiaki-ng an ihrer Stelle. `alte_adresse` (frühere Einstellung „adresse“) gilt für die erste chiaki-ng-Konsole,
/// solange es von ihr keine eigene Fassung gibt.
pub fn lade_konsolen(alte_adresse: &str) -> Result<Vec<Konsole>, String> {
    let mut alle = chiaki_konsolen().unwrap_or_default();
    if let Some(erste) = alle.first_mut() {
        if !alte_adresse.trim().is_empty() {
            erste.adresse = alte_adresse.trim().to_string();
        }
    }
    for k in lade_eigene()? {
        match alle.iter_mut().find(|a| a.kennung() == k.kennung()) {
            Some(platz) => *platz = k,
            None => alle.push(k),
        }
    }
    Ok(alle)
}

fn chiaki_ini() -> Result<HashMap<String, Abschnitt>, String> {
    let pfad = pfad();
    let text = std::fs::read_to_string(&pfad).map_err(|e| format!("{} nicht lesbar: {e}", pfad.display()))?;
    Ok(parse_ini(&text))
}

/// Registrierung aus chiaki-ng. Fehlt eine Adresse, bleibt sie leer (in den Einstellungen nachtragen).
pub fn chiaki_konsolen() -> Result<Vec<Konsole>, String> {
    let abschnitte = chiaki_ini()?;
    let leer = HashMap::new();
    let registriert = gruppiere(abschnitte.get("registered_hosts").unwrap_or(&leer));
    let manuell = gruppiere(abschnitte.get("manual_hosts").unwrap_or(&leer));

    let mut konsolen = Vec::new();
    for felder in registriert {
        let wert = |k: &str| felder.get(k).cloned().unwrap_or_default();
        let text = |k: &str| String::from_utf8_lossy(&wert(k)).into_owned();
        let zahl = |k: &str| text(k).trim().parse::<i32>().unwrap_or(0);
        let server_mac = wert("server_mac");
        // Adresse: manueller Eintrag mit derselben MAC, sonst (nur bei einer einzigen Konsole) der erste manuelle
        let adresse = manuell
            .iter()
            .find(|m| m.get("registered_mac") == Some(&server_mac))
            .and_then(|m| m.get("host"))
            .map(|h| String::from_utf8_lossy(h).into_owned());
        konsolen.push(Konsole {
            name: text("server_nickname"),
            adresse: adresse.unwrap_or_default(),
            ziel: zahl("target"),
            regist_key: wert("rp_regist_key"),
            rp_key: wert("rp_key"),
            rp_key_type: zahl("rp_key_type"),
            server_mac,
            eigene: false,
        });
    }
    if konsolen.len() == 1 && konsolen[0].adresse.is_empty() {
        if let Some(h) = manuell.first().and_then(|m| m.get("host")) {
            konsolen[0].adresse = String::from_utf8_lossy(h).into_owned();
        }
    }
    Ok(konsolen)
}

/// PSN-Konto-ID (Base64) aus chiaki-ng, falls dort gespeichert
pub fn chiaki_psn_konto() -> Option<String> {
    let abschnitte = chiaki_ini().ok()?;
    let wert = abschnitte.get("settings")?.get("psn_account_id")?;
    let text = String::from_utf8_lossy(wert).trim().to_string();
    (!text.is_empty()).then_some(text)
}

// ---------- eigene Konsolen (in Fernspiel registriert) ----------

#[derive(Default, Serialize, Deserialize)]
struct EigeneDatei {
    /// PSN-Konto-ID (Base64) der letzten Registrierung, zum Vorausfüllen
    #[serde(default, skip_serializing_if = "String::is_empty")]
    psn_konto: String,
    #[serde(default, rename = "konsole")]
    konsolen: Vec<EigenerEintrag>,
}

#[derive(Serialize, Deserialize)]
struct EigenerEintrag {
    name: String,
    adresse: String,
    ziel: i32,
    /// Bytes als Hex
    mac: String,
    regist_key: String,
    rp_key: String,
    rp_key_type: i32,
}

fn eigene_pfad() -> PathBuf {
    pfad().parent().unwrap().parent().unwrap().join("fernspiel/konsolen.toml")
}

fn lade_eigene_datei() -> Result<EigeneDatei, String> {
    let p = eigene_pfad();
    match std::fs::read_to_string(&p) {
        Ok(text) => toml::from_str(&text).map_err(|e| format!("{}: {e}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(EigeneDatei::default()),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

fn speichere_eigene_datei(datei: &EigeneDatei) -> Result<(), String> {
    let text = toml::to_string(datei).map_err(|e| e.to_string())?;
    schreibe_geheim(&eigene_pfad(), text.as_bytes())
}

pub fn lade_eigene() -> Result<Vec<Konsole>, String> {
    let p = eigene_pfad();
    let fehler = |was: &str| format!("{}: {was} ist kein gültiger Hex-Wert", p.display());
    lade_eigene_datei()?
        .konsolen
        .into_iter()
        .map(|e| {
            Ok(Konsole {
                name: e.name,
                adresse: e.adresse,
                ziel: e.ziel,
                regist_key: aus_hex(&e.regist_key).ok_or_else(|| fehler("regist_key"))?,
                rp_key: aus_hex(&e.rp_key).ok_or_else(|| fehler("rp_key"))?,
                rp_key_type: e.rp_key_type,
                server_mac: aus_hex(&e.mac).ok_or_else(|| fehler("mac"))?,
                eigene: true,
            })
        })
        .collect()
}

/// Legt die Konsole in konsolen.toml ab; eine mit derselben Kennung wird ersetzt.
pub fn eigene_speichern(k: &Konsole) -> Result<(), String> {
    let mut datei = lade_eigene_datei()?;
    let eintrag = EigenerEintrag {
        name: k.name.clone(),
        adresse: k.adresse.clone(),
        ziel: k.ziel,
        mac: hex(&k.server_mac),
        regist_key: hex(&k.regist_key),
        rp_key: hex(&k.rp_key),
        rp_key_type: k.rp_key_type,
    };
    let kennung = k.kennung();
    match datei.konsolen.iter_mut().find(|e| kennung_von(e) == kennung) {
        Some(platz) => *platz = eintrag,
        None => datei.konsolen.push(eintrag),
    }
    speichere_eigene_datei(&datei)
}

pub fn eigene_entfernen(kennung: &str) -> Result<(), String> {
    let mut datei = lade_eigene_datei()?;
    datei.konsolen.retain(|e| kennung_von(e) != kennung);
    speichere_eigene_datei(&datei)
}

fn kennung_von(e: &EigenerEintrag) -> String {
    if e.mac.is_empty() { e.name.clone() } else { e.mac.to_lowercase() }
}

/// PSN-Konto-ID zum Vorausfüllen: die zuletzt in Fernspiel benutzte, sonst die aus chiaki-ng
pub fn psn_konto() -> String {
    lade_eigene_datei()
        .ok()
        .map(|d| d.psn_konto)
        .filter(|k| !k.is_empty())
        .or_else(chiaki_psn_konto)
        .unwrap_or_default()
}

pub fn psn_konto_speichern(konto: &str) -> Result<(), String> {
    let mut datei = lade_eigene_datei()?;
    datei.psn_konto = konto.trim().to_string();
    speichere_eigene_datei(&datei)
}

/// PSN-Konto-ID (Base64) → 8 Bytes
pub fn psn_konto_pruefen(konto: &str) -> Result<[u8; 8], String> {
    let falsch = || "Die PSN-Konto-ID muss 8 Bytes in Base64 sein (12 Zeichen, meist mit „=“ am Ende).".to_string();
    let bytes = aus_base64(konto.trim()).ok_or_else(falsch)?;
    bytes.try_into().map_err(|_| falsch())
}

/// Code von der PS5 („Gerät verknüpfen“): genau 8 Ziffern
pub fn code_pruefen(code: &str) -> Result<u32, String> {
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    if code.len() != 8 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Der Code von der PS5 hat genau 8 Ziffern.".into());
    }
    code.parse().map_err(|_| "Code ungültig".into())
}

/// Schreibt eine Datei nur für den Nutzer lesbar (600): erst Nachbardatei, dann umbenennen (nie eine halbe Datei).
fn schreibe_geheim(pfad: &std::path::Path, inhalt: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let fehler = |e: std::io::Error| format!("{}: {e}", pfad.display());
    std::fs::create_dir_all(pfad.parent().unwrap()).map_err(fehler)?;
    let tmp = pfad.with_extension("neu");
    let mut datei =
        std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp).map_err(fehler)?;
    datei.set_permissions(std::fs::Permissions::from_mode(0o600)).map_err(fehler)?;
    datei.write_all(inhalt).and_then(|_| datei.sync_all()).map_err(fehler)?;
    std::fs::rename(&tmp, pfad).map_err(fehler)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn aus_hex(t: &str) -> Option<Vec<u8>> {
    if t.len() % 2 != 0 {
        return None;
    }
    (0..t.len()).step_by(2).map(|i| u8::from_str_radix(t.get(i..i + 2)?, 16).ok()).collect()
}

fn aus_base64(t: &str) -> Option<Vec<u8>> {
    let t = t.trim_end_matches('=');
    let mut aus = Vec::new();
    let (mut puffer, mut bits) = (0u32, 0);
    for c in t.bytes() {
        let wert = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32;
        puffer = (puffer << 6) | wert;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            aus.push((puffer >> bits) as u8);
            puffer &= (1 << bits) - 1;
        }
    }
    Some(aus)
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
            eigene: false,
        };
        assert_eq!(k.aufweck_kennung().unwrap(), 0x1a2b3c4d);
    }

    #[test]
    fn hex_und_base64() {
        assert_eq!(hex(&[0x00, 0xab, 0x10]), "00ab10");
        assert_eq!(aus_hex("00ab10").unwrap(), vec![0x00, 0xab, 0x10]);
        assert!(aus_hex("0g").is_none());
        assert!(aus_hex("abc").is_none());
        // 8 Bytes ↔ 12 Zeichen Base64
        assert_eq!(aus_base64("AAECAwQFBgc=").unwrap(), vec![0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(psn_konto_pruefen(" AAECAwQFBgc= ").unwrap(), [0, 1, 2, 3, 4, 5, 6, 7]);
        assert!(psn_konto_pruefen("AAECAwQF").is_err());
        assert!(psn_konto_pruefen("AAEC*wQFBgc=").is_err());
        assert_eq!(code_pruefen("1234 5678").unwrap(), 12345678);
        assert!(code_pruefen("1234567").is_err());
    }
}

#[cfg(test)]
mod abgleich {
    /// Manuell: `cargo test psn_konto_lesbar -- --ignored` (gibt die ID nicht aus)
    #[test]
    #[ignore]
    fn psn_konto_lesbar() {
        let konto = super::psn_konto();
        assert!(!konto.is_empty(), "keine PSN-Konto-ID gefunden");
        assert!(super::psn_konto_pruefen(&konto).is_ok(), "PSN-Konto-ID nicht als 8 Bytes lesbar");
        let alle = super::lade_konsolen("").unwrap();
        assert!(alle.iter().all(|k| !k.kennung().is_empty()));
    }

    /// Manuell: `cargo test schluessel_pruefsummen -- --ignored --nocapture` (gibt nur Länge + Prüfsumme aus)
    #[test]
    #[ignore]
    fn schluessel_pruefsummen() {
        let k = super::lade_konsolen("").unwrap().remove(0);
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

#[cfg(test)]
mod speicher_test {
    /// Manuell, allein laufen lassen (setzt XDG_CONFIG_HOME):
    /// `FERNSPIEL_TEST_ORDNER=/leerer/ordner cargo test eigene_konsolen_ablauf -- --ignored`
    #[test]
    #[ignore]
    fn eigene_konsolen_ablauf() {
        use std::os::unix::fs::PermissionsExt;
        let ordner = std::path::PathBuf::from(std::env::var("FERNSPIEL_TEST_ORDNER").expect("FERNSPIEL_TEST_ORDNER"));
        unsafe { std::env::set_var("XDG_CONFIG_HOME", &ordner) };
        std::fs::create_dir_all(ordner.join("Chiaki")).unwrap();
        std::fs::write(
            ordner.join("Chiaki/Chiaki.conf"),
            "[registered_hosts]\n1\\server_nickname=PS5-TEST\n1\\server_mac=@ByteArray(\\x1\\x2\\x3\\x4\\x5\\x6)\n\
             1\\rp_regist_key=@ByteArray(1a2b3c4d\\0\\0\\0\\0\\0\\0\\0\\0)\n1\\rp_key=@ByteArray(0123456789abcdef)\n\
             1\\target=1000100\n1\\rp_key_type=0\nsize=1\n\
             [manual_hosts]\n1\\host=192.168.1.50\n1\\registered_mac=@ByteArray(\\x1\\x2\\x3\\x4\\x5\\x6)\nsize=1\n\
             [settings]\npsn_account_id=AAECAwQFBgc=\n",
        )
        .unwrap();

        let alle = super::lade_konsolen("192.168.1.77").unwrap();
        assert_eq!(alle.len(), 1);
        assert_eq!((alle[0].adresse.as_str(), alle[0].eigene), ("192.168.1.77", false));
        assert_eq!(alle[0].kennung(), "010203040506");
        assert_eq!(super::psn_konto(), "AAECAwQFBgc=");

        // neue Konsole
        let mut neu = alle[0].clone();
        neu.name = "PS5-NEU".into();
        neu.server_mac = vec![0xa, 0xb, 0xc, 0xd, 0xe, 0xf];
        neu.adresse = "192.168.1.60".into();
        neu.eigene = true;
        super::eigene_speichern(&neu).unwrap();
        let datei = ordner.join("fernspiel/konsolen.toml");
        assert_eq!(std::fs::metadata(&datei).unwrap().permissions().mode() & 0o777, 0o600);
        let alle = super::lade_konsolen("").unwrap();
        assert_eq!(alle.iter().map(|k| k.name.as_str()).collect::<Vec<_>>(), ["PS5-TEST", "PS5-NEU"]);
        assert_eq!(alle[1].regist_key, neu.regist_key);
        assert_eq!(alle[1].rp_key, neu.rp_key);
        assert_eq!(alle[1].aufweck_kennung().unwrap(), 0x1a2b3c4d);

        // Adresse der chiaki-ng-Konsole ändern → eigene Fassung an derselben Stelle
        let mut kopie = alle[0].clone();
        kopie.adresse = "192.168.1.51".into();
        super::eigene_speichern(&kopie).unwrap();
        let alle = super::lade_konsolen("192.168.1.99").unwrap();
        assert_eq!(alle.len(), 2);
        assert_eq!((alle[0].adresse.as_str(), alle[0].eigene), ("192.168.1.51", true));

        // dieselbe Konsole erneut registriert → ersetzt, nicht doppelt
        let mut wieder = neu.clone();
        wieder.adresse = "192.168.1.61".into();
        super::eigene_speichern(&wieder).unwrap();
        let alle = super::lade_konsolen("").unwrap();
        assert_eq!(alle.len(), 2);
        assert_eq!(alle[1].adresse, "192.168.1.61");

        // Fassung entfernen → chiaki-ng-Eintrag kommt zurück; neue entfernen → weg
        super::eigene_entfernen("010203040506").unwrap();
        super::eigene_entfernen("0a0b0c0d0e0f").unwrap();
        let alle = super::lade_konsolen("").unwrap();
        assert_eq!(alle.len(), 1);
        assert_eq!((alle[0].adresse.as_str(), alle[0].eigene), ("192.168.1.50", false));

        super::psn_konto_speichern("BwYFBAMCAQA=").unwrap();
        assert_eq!(super::psn_konto(), "BwYFBAMCAQA=");
    }
}
