mod anzeige;
mod config;
mod dekoder;
mod eingabe;
mod einstellungen;
mod infos;
mod oberflaeche;
mod ps5;
mod psn;
mod sitzung;
mod spiel;
mod ton;

use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

const HILFE: &str = "Fernspiel – PS5 Remote Play

Aufruf: fernspiel [befehl] [-v]

Ohne Befehl: Startfenster (PS5-Status, Spielen, Einstellungen)

Befehle:
  status   PS5 abfragen (an / Ruhemodus / keine Antwort)
  wecken   PS5 aus dem Ruhemodus holen und warten, bis sie bereit ist
  spielen [sekunden] [--vollbild | --fenster] [--glaettung an|aus] [--720p | --1080p] [--bitrate kbit/s] [--puffer bilder]
          [--trigger aus|schwach|mittel|stark] [--vibration aus|schwach|mittel|stark]
          [--haptik-schwelle 0–255]  Vibration in PS5-Spielen erst ab dieser Stärke (Standard 16; kleiner = mehr Vibration)
           Stream ohne Startfenster. Vorgaben aus den gespeicherten Einstellungen, die Optionen gehen vor.
           Glättung an: zeigt im Bildschirmtakt mit 1 Bild Puffer → gleichmäßiger, +17 ms Verzögerung.
           Glättung aus: jedes Bild sofort zeigen (geringste Verzögerung)
           Im Spiel: F11 Vollbild, F3 Infos, Strg+Q beenden; mit Sekunden: Test mit Messausgabe, endet von selbst
  verbinden [sekunden] [--aufnahme datei.h265]
           Stream-Test: verbinden, Bild/Ton zählen (Standard 15 s), optional Rohvideo speichern

  -v       ausführliches libchiaki-Log";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ausfuehrlich = args.iter().any(|a| a == "-v");
    let aufnahme = args.iter().position(|a| a == "--aufnahme").and_then(|i| args.get(i + 1)).cloned();
    let freie: Vec<&str> = args
        .iter()
        .enumerate()
        .filter(|(i, a)| {
            !a.starts_with('-') && (*i == 0 || !["--aufnahme", "--bitrate", "--puffer", "--glaettung", "--haptik-schwelle", "--trigger", "--vibration"].contains(&args[i - 1].as_str()))
        })
        .map(|(_, a)| a.as_str())
        .collect();
    let befehl = freie.first().copied();
    let wert = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str);

    let ergebnis = match befehl {
        None if !args.iter().any(|a| a == "-h" || a == "--help") => oberflaeche::starten(ausfuehrlich),
        Some("status") => befehl_status(ausfuehrlich),
        Some("wecken") => befehl_wecken(ausfuehrlich),
        Some("spielen") => befehl_spielen(
            ausfuehrlich,
            freie.get(1).and_then(|s| s.parse().ok()),
            |e: &mut einstellungen::Einstellungen| {
                if args.iter().any(|a| a == "--vollbild") {
                    e.vollbild = true;
                }
                if args.iter().any(|a| a == "--fenster") {
                    e.vollbild = false;
                }
                if args.iter().any(|a| a == "--720p") {
                    (e.aufloesung, e.bitrate_kbit) = (720, einstellungen::standard_bitrate(720));
                }
                if args.iter().any(|a| a == "--1080p") {
                    (e.aufloesung, e.bitrate_kbit) = (1080, einstellungen::standard_bitrate(1080));
                }
                if let Some(b) = wert("--bitrate").and_then(|b| b.parse().ok()) {
                    e.bitrate_kbit = b;
                }
                if let Some(s) = wert("--trigger").and_then(einstellungen::Stufe::von_text) {
                    e.trigger = s;
                }
                if let Some(s) = wert("--vibration").and_then(einstellungen::Stufe::von_text) {
                    e.vibration = s;
                }
                if let Some(s) = wert("--haptik-schwelle").and_then(|s| s.parse().ok()) {
                    e.haptik_schwelle = s;
                }
                match wert("--glaettung") {
                    Some("an") => e.glaettung = true,
                    Some("aus") => e.glaettung = false,
                    _ => {}
                }
            },
            wert("--puffer").and_then(|b| b.parse().ok()),
        ),
        Some("verbinden") => {
            let sekunden = freie.get(1).and_then(|s| s.parse().ok()).unwrap_or(15);
            befehl_verbinden(ausfuehrlich, sekunden, aufnahme)
        }
        _ => {
            println!("{HILFE}");
            Ok(())
        }
    };
    if let Err(e) = ergebnis {
        eprintln!("Fehler: {e}");
        std::process::exit(1);
    }
}

fn zeige(status: &Option<ps5::Status>, adresse: Ipv4Addr) {
    match status {
        None => println!("{adresse}: keine Antwort (PS5 ganz aus oder nicht erreichbar)"),
        Some(s) => {
            let zustand = match s.zustand {
                ps5::Zustand::An => "an",
                ps5::Zustand::Ruhemodus => "Ruhemodus",
                ps5::Zustand::Unbekannt => "unbekannt",
            };
            print!("{} ({adresse}): {zustand}, System {}", s.name, s.systemversion);
            match &s.laufendes_spiel {
                Some(spiel) => println!(", läuft: {spiel}"),
                None => println!(),
            }
        }
    }
}

fn befehl_status(ausfuehrlich: bool) -> Result<(), String> {
    let (_, adresse) = spiel::konsole_laden(&einstellungen::Einstellungen::laden()?)?;
    let mut log = ps5::Log::neu(ausfuehrlich);
    let status = ps5::status(&mut log, adresse, Duration::from_secs(3))?;
    zeige(&status, adresse);
    Ok(())
}

fn befehl_wecken(ausfuehrlich: bool) -> Result<(), String> {
    let (konsole, adresse) = spiel::konsole_laden(&einstellungen::Einstellungen::laden()?)?;
    let mut log = ps5::Log::neu(ausfuehrlich);
    wach_machen_konsole(&mut log, &konsole, adresse)
}

/// Wecken mit Ausgabe auf der Kommandozeile
fn wach_machen_konsole(log: &mut ps5::Log, konsole: &config::Konsole, adresse: Ipv4Addr) -> Result<(), String> {
    spiel::wach_machen(
        log,
        konsole,
        adresse,
        &mut |text| {
            // „Wecke … 3 s“ ist nur fürs Startfenster gedacht
            if !(text.contains(" … ") && text.ends_with(" s")) {
                println!("{text}");
            }
        },
        &|| false,
    )
}

fn befehl_spielen(
    ausfuehrlich: bool,
    test_sekunden: Option<u64>,
    anpassen: impl FnOnce(&mut einstellungen::Einstellungen),
    puffer: Option<usize>,
) -> Result<(), String> {
    let mut einst = einstellungen::Einstellungen::laden()?;
    anpassen(&mut einst);
    let (konsole, adresse) = spiel::konsole_laden(&einst)?;
    let mut log = ps5::Log::neu(ausfuehrlich);
    wach_machen_konsole(&mut log, &konsole, adresse)?;
    let opt = spiel::Optionen {
        profil: einst.profil(),
        vollbild: einst.vollbild,
        takt: einst.glaettung,
        puffer: puffer.unwrap_or(if einst.glaettung { 1 } else { 0 }),
        haptik_schwelle: einst.haptik_schwelle,
        trigger: einst.trigger,
        vibration: einst.vibration,
        test_sekunden,
    };
    spiel::spielen(&mut log, &konsole, &opt).map(|_| ())
}

fn befehl_verbinden(ausfuehrlich: bool, sekunden: u64, aufnahme: Option<String>) -> Result<(), String> {
    use std::sync::atomic::Ordering::Relaxed;
    let (konsole, adresse) = spiel::konsole_laden(&einstellungen::Einstellungen::laden()?)?;
    let mut log = ps5::Log::neu(ausfuehrlich);
    wach_machen_konsole(&mut log, &konsole, adresse)?;

    let datei = match &aufnahme {
        Some(p) => Some(std::fs::File::create(p).map_err(|e| format!("{p}: {e}"))?),
        None => None,
    };
    let profil = sitzung::Bildprofil::default();
    println!(
        "Verbinde mit {} ({}x{}, {} fps, {} kbit/s, {}) …",
        konsole.name,
        profil.breite,
        profil.hoehe,
        profil.fps,
        profil.bitrate_kbit,
        if profil.h265 { "H.265" } else { "H.264" }
    );
    let start = Instant::now();
    let mut s = sitzung::Sitzung::starten(&mut log, &konsole, &profil, datei, None, None)?;
    let z = s.zaehler.clone();

    let mut verbunden_nach = None;
    let mut erstes_bild_nach = None;
    let (mut bilder_vorher, mut bytes_vorher) = (0, 0);
    let mut letzte = Instant::now();
    let mut ergebnis = Ok(());
    loop {
        std::thread::sleep(Duration::from_millis(100));
        if verbunden_nach.is_none() && z.verbunden.load(Relaxed) {
            verbunden_nach = Some(start.elapsed());
            println!("Verbunden nach {:.1} s", start.elapsed().as_secs_f32());
        }
        if erstes_bild_nach.is_none() && z.bilder.load(Relaxed) > 0 {
            erstes_bild_nach = Some(start.elapsed());
            println!("Erstes Bild nach {:.1} s", start.elapsed().as_secs_f32());
        }
        match z.pin_anfrage.swap(0, Relaxed) {
            0 => {}
            1 => match config::lade_pin() {
                Ok(pin) => {
                    println!("PS5 fragt nach der Anmelde-PIN – sende gespeicherte PIN");
                    if let Err(e) = s.pin_senden(&pin) {
                        ergebnis = Err(e);
                        break;
                    }
                }
                Err(e) => {
                    ergebnis = Err(e);
                    break;
                }
            },
            _ => {
                ergebnis = Err("PS5 hat die gespeicherte PIN abgelehnt (~/.config/fernspiel/pin prüfen)".into());
                break;
            }
        }
        if let Some(grund) = z.ende.lock().unwrap().clone() {
            ergebnis = Err(format!("Sitzung beendet: {grund}"));
            break;
        }
        if letzte.elapsed() >= Duration::from_secs(1) {
            let dt = letzte.elapsed().as_secs_f64();
            letzte = Instant::now();
            let (bilder, bytes) = (z.bilder.load(Relaxed), z.bytes.load(Relaxed));
            println!(
                "{:5.1} s | {:5.1} Bilder/s | {:6.1} Mbit/s | verloren {} | Ton-Pakete {}",
                start.elapsed().as_secs_f32(),
                (bilder - bilder_vorher) as f64 / dt,
                (bytes - bytes_vorher) as f64 * 8.0 / dt / 1e6,
                z.verloren.load(Relaxed),
                z.ton_pakete.load(Relaxed),
            );
            (bilder_vorher, bytes_vorher) = (bilder, bytes);
        }
        let grenze = verbunden_nach.unwrap_or(Duration::from_secs(20)) + Duration::from_secs(sekunden);
        if start.elapsed() > grenze {
            break;
        }
    }
    s.beenden();

    println!("--- Zusammenfassung ---");
    println!("Bilder empfangen: {}", z.bilder.load(Relaxed));
    println!("Verlorene Bilder: {}", z.verloren.load(Relaxed));
    println!("Wiederhergestellt: {}", z.wiederhergestellt.load(Relaxed));
    println!("Ton: {} Pakete, {}", z.ton_pakete.load(Relaxed), z.ton_format.lock().unwrap().clone().unwrap_or("kein Format erhalten".into()));
    if let Some(p) = aufnahme {
        println!("Rohvideo gespeichert: {p}");
    }
    if verbunden_nach.is_none() && ergebnis.is_ok() {
        return Err("keine Verbindung zustande gekommen".into());
    }
    ergebnis
}
