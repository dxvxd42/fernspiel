//! PSN-Konto-ID per PlayStation-Anmeldung ermitteln (wie chiaki-ng): Anmeldeseite im Browser öffnen, danach die
//! Adresse einfügen, auf die der Browser weiterleitet (enthält `code=…`). Daraus holt Fernspiel bei Sony ein
//! Zugangs-Token und damit die Konto-Nummer. Token werden nicht gespeichert und nie ausgegeben.
//!
//! HTTP über das curl-Programm; alle Werte gehen über stdin (`--config -`), nicht über die Kommandozeile.

use std::io::Write;
use std::process::{Command, Stdio};

// Öffentliche Kennung der Remote-Play-App (aus chiaki-ng, psnaccountid.h)
const CLIENT_ID: &str = "ba495a24-818c-472b-b12d-ff231c1b5745";
const CLIENT_SECRET: &str = "mvaiZkRsAsI1IBkY";
const TOKEN_URL: &str = "https://auth.api.sonyentertainmentnetwork.com/2.0/oauth/token";
const WEITERLEITUNG: &str = "https://remoteplay.dl.playstation.net/remoteplay/redirect";
const SCOPE: &str =
    "psn:clientapp referenceDataService:countryConfig.read pushNotification:webSocket.desktop.connect sessionManager:remotePlaySession.system.update";

pub fn anmelde_url() -> String {
    format!(
        "https://auth.api.sonyentertainmentnetwork.com/2.0/oauth/authorize?service_entity=urn:service-entity:psn\
         &response_type=code&client_id={CLIENT_ID}&redirect_uri={WEITERLEITUNG}&scope={}&request_locale=de_DE\
         &ui=pr&service_logo=ps&layout_type=popup&smcid=remoteplay&prompt=always&PlatformPrivacyWs1=minimal&",
        SCOPE.replace(' ', "%20")
    )
}

/// Öffnet die Anmeldeseite im Standardbrowser.
pub fn anmeldeseite_oeffnen() -> Result<(), String> {
    Command::new("xdg-open")
        .arg(anmelde_url())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Browser nicht geöffnet (xdg-open): {e}"))
}

/// Holt `code` aus der eingefügten Weiterleitungs-Adresse (oder nimmt den Text selbst als Code).
pub fn code_aus_adresse(text: &str) -> Result<String, String> {
    let text = text.trim();
    let code = match text.split_once('?') {
        Some((_, abfrage)) => abfrage
            .split(['&', '#'])
            .find_map(|teil| teil.strip_prefix("code="))
            .ok_or("In der Adresse steht kein „code=…“. Bitte die komplette Adresse nach der Anmeldung einfügen.")?,
        None => text,
    };
    if code.is_empty() || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b)) {
        return Err("Das sieht nicht nach der Weiterleitungs-Adresse aus. Bitte die komplette Adresse einfügen.".into());
    }
    Ok(code.to_string())
}

/// Tauscht den Code gegen ein Token und liest die Konto-Nummer. Ergebnis: PSN-Konto-ID als Base64 (8 Bytes).
pub fn konto_id_holen(code: &str) -> Result<String, String> {
    let code = code_aus_adresse(code)?;
    let antwort = curl(&format!(
        "url = \"{TOKEN_URL}\"\nrequest = \"POST\"\nheader = \"Content-Type: application/x-www-form-urlencoded\"\n\
         data-binary = \"grant_type=authorization_code&code={code}&scope={SCOPE}&redirect_uri={WEITERLEITUNG}&\"\n"
    ))?;
    let token = json_text(&antwort, "access_token")
        .ok_or_else(|| sony_fehler(&antwort, "Sony hat kein Zugangs-Token geliefert"))?;
    if !token.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b)) {
        return Err("Sony hat ein unerwartetes Token geliefert".into());
    }
    let antwort = curl(&format!("url = \"{TOKEN_URL}/{token}\"\n"))?;
    let nummer = json_text(&antwort, "user_id")
        .ok_or_else(|| sony_fehler(&antwort, "Sony hat keine Konto-Nummer geliefert"))?;
    konto_id_aus_nummer(&nummer)
}

/// Konto-Nummer (Dezimaltext) → 8 Bytes little endian → Base64 (wie chiaki-ng)
pub fn konto_id_aus_nummer(nummer: &str) -> Result<String, String> {
    let n: i64 = nummer.trim().parse().map_err(|_| "Konto-Nummer von Sony ist keine Zahl".to_string())?;
    Ok(base64(&n.to_le_bytes()))
}

fn curl(konfig: &str) -> Result<String, String> {
    let mut kind = Command::new("curl")
        .args(["-sS", "--max-time", "20", "--fail-with-body", "--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("curl nicht startbar: {e}"))?;
    let zugang = format!("user = \"{CLIENT_ID}:{CLIENT_SECRET}\"\n");
    {
        let mut ein = kind.stdin.take().unwrap();
        ein.write_all(zugang.as_bytes())
            .and_then(|_| ein.write_all(konfig.as_bytes()))
            .map_err(|e| format!("curl: {e}"))?;
    }
    let aus = kind.wait_with_output().map_err(|e| format!("curl: {e}"))?;
    let text = String::from_utf8_lossy(&aus.stdout).into_owned();
    if aus.status.success() {
        return Ok(text);
    }
    if aus.status.code() == Some(22) {
        // HTTP-Fehler mit Antwort: Sonys Fehlerbeschreibung zeigen (enthält keine Geheimnisse)
        return Err(sony_fehler(&text, "Sony hat die Anfrage abgelehnt"));
    }
    let fehler = String::from_utf8_lossy(&aus.stderr).trim().to_string();
    Err(format!("Keine Verbindung zu Sony: {fehler}"))
}

fn json_text(json: &str, feld: &str) -> Option<String> {
    let wert: serde_json::Value = serde_json::from_str(json).ok()?;
    match wert.get(feld)? {
        serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn sony_fehler(antwort: &str, standard: &str) -> String {
    let beschreibung = json_text(antwort, "error_description").or_else(|| json_text(antwort, "error"));
    match beschreibung {
        Some(b) => format!("{standard}: {b}. Der Code aus der Adresse gilt nur kurz – Anmeldung wiederholen."),
        None => format!("{standard}. Der Code aus der Adresse gilt nur kurz – Anmeldung wiederholen."),
    }
}

fn base64(bytes: &[u8]) -> String {
    const ZEICHEN: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut aus = String::new();
    for block in bytes.chunks(3) {
        let b = [block[0], *block.get(1).unwrap_or(&0), *block.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for i in 0..4 {
            if i <= block.len() {
                aus.push(ZEICHEN[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                aus.push('=');
            }
        }
    }
    aus
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_finden() {
        assert_eq!(code_aus_adresse(&format!("{WEITERLEITUNG}?code=AbC123&cid=x")).unwrap(), "AbC123");
        assert_eq!(code_aus_adresse(" AbC123 ").unwrap(), "AbC123");
        assert!(code_aus_adresse(&format!("{WEITERLEITUNG}?cid=x")).is_err());
        assert!(code_aus_adresse("code mit \"quote").is_err());
    }

    #[test]
    fn konto_id() {
        // 8 Bytes little endian, Base64 mit Auffüllung (12 Zeichen) – und zurück über config
        assert_eq!(base64(&[0, 1, 2, 3, 4, 5, 6, 7]), "AAECAwQFBgc=");
        assert_eq!(base64(b"Ma"), "TWE=");
        let id = konto_id_aus_nummer("1234567890123456789").unwrap();
        let bytes = crate::config::psn_konto_pruefen(&id).unwrap();
        assert_eq!(i64::from_le_bytes(bytes), 1234567890123456789);
        assert!(anmelde_url().contains("scope=psn:clientapp%20"));
    }
}

#[cfg(test)]
mod netz {
    /// Manuell (fragt Sony mit einem ungültigen Code, sendet keine Nutzerdaten):
    /// `cargo test sony_lehnt_falschen_code_ab -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn sony_lehnt_falschen_code_ab() {
        let fehler = super::konto_id_holen("https://remoteplay.dl.playstation.net/remoteplay/redirect?code=ungueltig123")
            .unwrap_err();
        println!("Fehlertext: {fehler}");
        assert!(!fehler.starts_with("Keine Verbindung"), "{fehler}");
    }
}
