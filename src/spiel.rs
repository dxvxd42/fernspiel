//! Spielen: Stream im SDL-Fenster (Bild, Ton, Controller) und das Wecken der PS5 davor.
//! Wird von der Kommandozeile (`fernspiel spielen`) und vom Startfenster benutzt.

use crate::config::{self, Konsole};
use crate::einstellungen::{Einstellungen, Stufe};
use crate::{anzeige, dekoder, eingabe, ps5, sitzung, ton};
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

/// Die in den Einstellungen gewählte Konsole (sonst die erste) samt Adresse.
pub fn konsole_laden(einst: &Einstellungen) -> Result<(Konsole, Ipv4Addr), String> {
    let mut alle = config::lade_konsolen(&einst.adresse)?;
    if alle.is_empty() {
        return Err("Noch keine Konsole registriert – in den Einstellungen unter „Konsole hinzufügen“.".into());
    }
    let nr = alle.iter().position(|k| k.kennung() == einst.konsole).unwrap_or(0);
    let konsole = alle.swap_remove(nr);
    if konsole.adresse.trim().is_empty() {
        return Err(format!("Für {} ist keine Adresse eingetragen (Einstellungen → PS5-Adresse).", konsole.name));
    }
    let adresse: Ipv4Addr = konsole
        .adresse
        .trim()
        .parse()
        .map_err(|_| format!("Adresse „{}“ ist keine IPv4-Adresse", konsole.adresse))?;
    Ok((konsole, adresse))
}

/// Weckt die PS5 und wartet, bis sie bereit ist (höchstens 45 s).
/// `melde` bekommt Fortschrittstexte, `abgebrochen` wird zwischendurch gefragt.
pub fn wach_machen(
    log: &mut ps5::Log,
    konsole: &Konsole,
    adresse: Ipv4Addr,
    melde: &mut dyn FnMut(&str),
    abgebrochen: &dyn Fn() -> bool,
) -> Result<(), String> {
    let kennung = konsole.aufweck_kennung()?;
    let vorher = ps5::status(log, adresse, Duration::from_secs(3))?;
    if vorher.as_ref().is_some_and(|s| s.zustand == ps5::Zustand::An) {
        melde("PS5 ist schon wach");
        return Ok(());
    }

    melde(&format!("Wecke {} …", konsole.name));
    let start = Instant::now();
    ps5::wecken(log, adresse, kennung)?;
    while start.elapsed() < Duration::from_secs(45) {
        if abgebrochen() {
            return Err(ABGEBROCHEN.into());
        }
        let status = ps5::status(log, adresse, Duration::from_secs(2))?;
        if status.as_ref().is_some_and(|s| s.zustand == ps5::Zustand::An) {
            melde(&format!("Wach nach {:.1} s", start.elapsed().as_secs_f32()));
            return Ok(());
        }
        melde(&format!("Wecke {} … {} s", konsole.name, start.elapsed().as_secs()));
        std::thread::sleep(Duration::from_millis(500));
    }
    Err("PS5 nach 45 s nicht wach".into())
}

pub const ABGEBROCHEN: &str = "abgebrochen";

/// So lange darf im laufenden Stream nichts ankommen, dann gilt die Verbindung als verloren.
/// libchiaki merkt einen Netzabriss nicht selbst (UDP) und liefe sonst endlos weiter.
const OHNE_SIGNAL_MAX: Duration = Duration::from_secs(10);

/// Merkt sich, wann zuletzt Bild- oder Tonpakete dazugekommen sind.
struct Signalwaechter {
    stand: u64,
    zuletzt: Instant,
}

impl Signalwaechter {
    fn neu(jetzt: Instant) -> Self {
        Signalwaechter { stand: 0, zuletzt: jetzt }
    }
    /// `pakete`: Summe aller bisher empfangenen Bild- und Tonpakete. `true`: Verbindung verloren.
    fn verloren(&mut self, pakete: u64, jetzt: Instant) -> bool {
        if pakete != self.stand {
            self.stand = pakete;
            self.zuletzt = jetzt;
        }
        jetzt.duration_since(self.zuletzt) >= OHNE_SIGNAL_MAX
    }
}

pub struct Optionen {
    pub profil: sitzung::Bildprofil,
    pub vollbild: bool,
    /// Glättung: Anzeige im Bildschirmtakt
    pub takt: bool,
    pub puffer: usize,
    /// Testlauf mit Messausgabe, endet nach so vielen Sekunden ab dem ersten Bild
    pub test_sekunden: Option<u64>,
    /// Vibration aus dem Haptik-Signal erst ab dieser Stärke (0–255)
    pub haptik_schwelle: u8,
    pub trigger: Stufe,
    pub vibration: Stufe,
}

/// Kurzbericht für das Startfenster
pub struct Bericht {
    pub gespielt: Duration,
    pub verloren: u64,
}

/// Stream im SDL-Fenster bis Strg+Q / Fenster schließen / Sitzungsende. Muss im Hauptthread laufen.
/// Die PS5 muss wach sein (siehe `wach_machen`).
pub fn spielen(log: &mut ps5::Log, konsole: &Konsole, opt: &Optionen) -> Result<Bericht, String> {
    use sdl3_sys::everything::*;
    use std::sync::atomic::Ordering::Relaxed;
    let (profil, takt, puffer, test_sekunden) = (&opt.profil, opt.takt, opt.puffer, opt.test_sekunden);
    println!(
        "Profil: {}x{}, {} kbit/s",
        profil.breite, profil.hoehe, profil.bitrate_kbit
    );
    let mut anzeige = anzeige::Anzeige::neu("Fernspiel")?;
    if opt.vollbild {
        anzeige.vollbild_umschalten();
    }
    let mut ton = ton::Ton::neu(log)?;
    let mut eingabe = eingabe::Eingabe::neu()?;
    if eingabe.name.is_none() {
        println!("Kein Controller gefunden – DualSense per USB anschließen (wird auch während des Spielens erkannt)");
    }
    let mut dek = dekoder::Dekoder::neu(log, profil.h265, profil.fps)?;
    let art = if dek.hardware { "VAAPI" } else { "Software" };
    println!("Dekoder: {art}, Anzeige: OpenGL ES, {}, {}", anzeige.weg(), anzeige.takt);
    let info_px = 15.0 * anzeige.skalierung();
    let mut s = match verbinden(log, konsole, profil, &mut anzeige, &mut eingabe, &mut dek, &mut ton, info_px)? {
        Some(s) => s,
        None => {
            // vom Nutzer abgebrochen, bevor die Verbindung stand
            eingabe.effekte_zuruecksetzen();
            return Ok(Bericht { gespielt: Duration::ZERO, verloren: 0 });
        }
    };
    let mut gesendet = 0u64;
    let z = s.zaehler.clone();
    z.puffer.store(puffer, Relaxed);
    let periode = anzeige.periode();
    if takt {
        println!(
            "Glättung an: Anzeige im Bildschirmtakt ({:.2} Hz), Puffer {puffer} Bild(er) (+{:.0} ms Verzögerung)",
            1.0 / periode.as_secs_f64(),
            puffer as f64 * periode.as_secs_f64() * 1000.0
        );
    } else {
        println!("Glättung aus: jedes Bild sofort anzeigen");
    }
    // Im Takt-Modus: Zeitpunkt, zu dem das nächste Übergeben zurückkehren wird (Bildschirm nimmt ab)
    let mut naechster_takt: Option<Instant> = None;
    let (mut takte, mut wiederholt) = (0u64, 0u64);

    let start = Instant::now();
    // Ausgleichspuffer: erst anzeigen, wenn puffer+1 Bilder da sind; läuft die Schlange leer, neu füllen
    let mut gefuellt = false;
    let mut unterlaeufe = 0u64;
    let mut letzte = Instant::now();
    let (mut angezeigt, mut angezeigt_vorher, mut bytes_vorher) = (0u64, 0u64, 0u64);
    let mut laden_summe = Duration::ZERO;
    let mut laden_max = Duration::ZERO;
    let mut abbilden_summe = Duration::ZERO;
    let mut zeichnen_summe = Duration::ZERO;
    let mut zeichnen_max = Duration::ZERO;
    let (mut schlange_summe, mut schlange_max) = (0u64, 0usize);
    const AUFHOLEN_NACH: u32 = 20; // Bildschirmtakte (~1/3 s)
    let (mut zu_lang_seit, mut aufgeholt) = (0u32, 0u64);
    let mut erstes_bild: Option<Duration> = None;
    let mut ergebnis = Ok(());
    let mut signal = Signalwaechter::neu(start);
    // Infoanzeige (F3): Zeilen werden mit der Sekundenmessung erneuert
    // Debug-Build: FERNSPIEL_INFOS=1 blendet die Infoanzeige gleich ein (zum Prüfen per Bildschirmfoto)
    // Haptik → Vibration: alle 30 ms den Mittelwert aller seither angekommenen Pakete senden
    // (chiaki-ng nimmt fest 3 Pakete; unsere Schleife läuft im Bildtakt, so staute sich die Warteschlange → Nachlauf)
    let mut letzte_haptik = Instant::now();
    let mut haptik_an = false;
    let mut haptik_gesendet = 0u64;
    let mut haptik_stau_max = 0usize;
    // Verteilung der gesendeten Werte (0..255) je 30-ms-Takt, zum Einstellen der Schwelle
    let mut haptik_verteilung = [0u64; 8];
    let mut gesendet_verteilung = [0u64; 8];
    // (Stufe laut PS5, wirksame Stufe) – für die Zusammenfassung
    let mut stufen_zuletzt = (Stufe::Stark, Stufe::Stark);
    let mut infos_an = cfg!(debug_assertions) && std::env::var("FERNSPIEL_INFOS").as_deref() == Ok("1");
    let mut info_zeilen: Vec<String> = vec!["Messe …".into()];

    'haupt: loop {
        // Ereignisse (Controller, Tastatur, Fenster) verarbeiten, sobald sie kommen:
        // – Glättung an: bis 2 ms vor dem nächsten Bildschirmtakt, dann zeichnen
        // – Glättung aus: bis ein Bild bereitliegt
        let frist = naechster_takt.map(|t| t.checked_sub(Duration::from_millis(2)).unwrap_or(t));
        loop {
            let warte_ms: i32 = if takt {
                match frist {
                    Some(f) => {
                        let jetzt = Instant::now();
                        if jetzt >= f { 0 } else { ((f - jetzt).as_secs_f64() * 1000.0).ceil() as i32 }
                    }
                    None => 0,
                }
            } else {
                let l = z.schlange.lock().unwrap().len();
                let bereit = if gefuellt { l > 0 } else { l > puffer };
                if bereit { 0 } else { 50 }
            };
            let mut ev: SDL_Event = unsafe { std::mem::zeroed() };
            let hat = if warte_ms > 0 {
                unsafe { SDL_WaitEventTimeout(&mut ev, warte_ms) }
            } else {
                unsafe { SDL_PollEvent(&mut ev) }
            };
            if !hat {
                if warte_ms == 0 || !takt || frist.is_none_or(|f| Instant::now() >= f) {
                    break;
                }
                continue;
            }
            let typ = unsafe { ev.r#type };
            if eingabe.ereignis(&ev) {
                s.controller_senden(&mut eingabe.zustand);
                gesendet += 1;
            }
            if typ == SDL_EVENT_QUIT.0 || typ == SDL_EVENT_WINDOW_CLOSE_REQUESTED.0 {
                break 'haupt;
            } else if typ == SDL_EVENT_KEY_DOWN.0 {
                let k = unsafe { ev.key };
                if k.key == SDLK_F11 && !k.repeat {
                    anzeige.vollbild_umschalten();
                } else if k.key == SDLK_F3 && !k.repeat {
                    infos_an = !infos_an;
                    let raster = if infos_an { crate::infos::rastern(&info_zeilen, info_px) } else { None };
                    anzeige.infos(raster.as_ref());
                } else if k.key == SDLK_Q && (k.r#mod & SDL_KMOD_CTRL) != SDL_Keymod(0) {
                    break 'haupt;
                }
            }
            // Bild-Ereignisse des Dekoders wecken die Schleife nur auf
        }
        {
            let mut e = z.effekte.lock().unwrap();
            // wirksam ist jeweils die schwächere Stufe aus PS5-Einstellung und Fernspiel-Einstellung
            let trigger_stufe = e.ps5_trigger.min(opt.trigger);
            let vibration_stufe = e.ps5_vibration.min(opt.vibration);
            let vibration = vibration_stufe.faktor();
            stufen_zuletzt = (e.ps5_vibration, vibration_stufe);
            if let Some((tl, dl, tr, dr)) = e.trigger.take() {
                if trigger_stufe != Stufe::Aus {
                    // oberes Halbbyte (Vibration) 0: die Vibration wird in Software abgeschwächt
                    eingabe.trigger_setzen(tl, &dl, tr, &dr, trigger_stufe.trigger_byte());
                }
            }
            if let Some((l, r)) = e.rumble.take() {
                eingabe.rumble((l as f32 * vibration) as u8, (r as f32 * vibration) as u8);
            }
            if letzte_haptik.elapsed() >= Duration::from_millis(30) {
                letzte_haptik = Instant::now();
                let n = e.haptik.len();
                haptik_stau_max = haptik_stau_max.max(n);
                let summe: u32 = e.haptik.drain(..).map(u32::from).sum();
                let staerke = if n == 0 { 0 } else { summe / n as u32 };
                let roh = (staerke >> 8).min(255) as u8;
                // Schwelle auf dem Rohsignal (die Stufe ändert nur die Stärke, nicht wie oft es vibriert),
                // danach verstärken: das Signal allein erreicht kaum die halbe Motorkraft
                let b = if roh < opt.haptik_schwelle || vibration_stufe == Stufe::Aus {
                    0
                } else {
                    (roh as f32 * vibration_stufe.haptik_verstaerkung()).round().min(255.0) as u8
                };
                if erstes_bild.is_some() {
                    // Rohstärke vor der Schwelle zählen, damit man die Schwelle daran einstellen kann
                    haptik_verteilung[(8 - roh.leading_zeros() as usize).saturating_sub(1).min(7)] += 1;
                    if b > 0 {
                        gesendet_verteilung[(8 - b.leading_zeros() as usize).saturating_sub(1).min(7)] += 1;
                    }
                }
                if b > 0 || haptik_an {
                    // kurze Dauer, jeden Takt erneuert: endet von selbst, falls das Stopp verloren geht
                    eingabe.rumble_fuer(b, b, 150);
                    haptik_gesendet += 1;
                }
                haptik_an = b > 0;
            }
        }
        let (naechstes, laenge) = {
            let mut q = z.schlange.lock().unwrap();
            let l = q.len();
            if !gefuellt && l > puffer {
                gefuellt = true;
            }
            if !gefuellt {
                (None, l)
            } else if l == 0 {
                gefuellt = false; // Puffer leergelaufen: neu füllen
                unterlaeufe += 1;
                (None, 0)
            } else {
                // Aufholen: Liegt dauerhaft mehr als puffer+1 Bilder bereit, ein altes überspringen,
                // damit keine bleibende Verzögerung entsteht. Kurze Bündel werden weiter geglättet.
                if l >= puffer + 2 {
                    zu_lang_seit += 1;
                    if zu_lang_seit >= AUFHOLEN_NACH {
                        q.pop_front();
                        aufgeholt += 1;
                        zu_lang_seit = 0;
                    }
                } else {
                    zu_lang_seit = 0;
                }
                (q.pop_front(), l)
            }
        };
        if let Some(bild) = naechstes {
            if erstes_bild.is_none() && !infos_an {
                anzeige.infos(None); // „Verbinde …“ ausblenden
            }
            schlange_summe += laenge as u64;
            schlange_max = schlange_max.max(laenge);
            let t = Instant::now();
            if let Err(e) = anzeige.bild_laden(bild) {
                ergebnis = Err(e);
                break;
            }
            let d = t.elapsed();
            laden_summe += d;
            laden_max = laden_max.max(d);
            abbilden_summe += anzeige.abbilden;
            let t = Instant::now();
            anzeige.zeichnen(); // wartet, bis der Bildschirm das vorige Bild abgenommen hat
            if erstes_bild.is_some() {
                takte += 1;
            }
            let d = t.elapsed();
            zeichnen_summe += d;
            zeichnen_max = zeichnen_max.max(d);
            angezeigt += 1;
            if erstes_bild.is_none() {
                erstes_bild = Some(start.elapsed());
                println!("Erstes Bild im Fenster nach {:.1} s", start.elapsed().as_secs_f32());
            }
        } else if takt {
            // kein neues Bild für diesen Takt: altes noch einmal zeigen, damit der Takt weiterläuft
            anzeige.zeichnen();
            if erstes_bild.is_some() {
                takte += 1;
                wiederholt += 1;
            }
        }
        if takt {
            naechster_takt = Some(Instant::now() + periode);
        }
        if let Some(grund) = z.ende.lock().unwrap().clone() {
            ergebnis = Err(format!("Sitzung beendet: {grund}"));
            break;
        }
        match z.pin_anfrage.swap(0, Relaxed) {
            0 => {}
            1 => {
                if let Err(e) = config::lade_pin().and_then(|pin| s.pin_senden(&pin)) {
                    ergebnis = Err(e);
                    break;
                }
            }
            _ => {
                ergebnis = Err("PS5 hat die gespeicherte PIN abgelehnt (~/.config/fernspiel/pin prüfen)".into());
                break;
            }
        }
        if letzte.elapsed() >= Duration::from_secs(1) {
            let dt = letzte.elapsed().as_secs_f64();
            letzte = Instant::now();
            let bytes = z.bytes.load(Relaxed);
            let zeile = format!(
                "{:.0} fps | {:.1} Mbit/s | verloren {} | {art}, {}",
                (angezeigt - angezeigt_vorher) as f64 / dt,
                (bytes - bytes_vorher) as f64 * 8.0 / dt / 1e6,
                z.verloren.load(Relaxed),
                anzeige.weg(),
            );
            anzeige.titel(&format!("Fernspiel – {zeile}"));
            let (rtt_us, verlust) = s.messwerte();
            info_zeilen = vec![
                format!(
                    "{:.0} fps · {:.1} Mbit/s",
                    (angezeigt - angezeigt_vorher) as f64 / dt,
                    (bytes - bytes_vorher) as f64 * 8.0 / dt / 1e6
                ),
                format!("Ping {:.1} ms · Paketverlust {:.1} %", rtt_us as f64 / 1000.0, verlust * 100.0),
                format!("Bilder verloren: {}", z.verloren.load(Relaxed)),
                format!(
                    "{}×{} {} · {art} {}",
                    profil.breite,
                    profil.hoehe,
                    if profil.h265 { "H.265" } else { "H.264" },
                    anzeige.weg()
                ),
                format!("Glättung {} · F3 ausblenden", if takt { "an" } else { "aus" }),
            ];
            if infos_an {
                anzeige.infos(crate::infos::rastern(&info_zeilen, info_px).as_ref());
            }
            if test_sekunden.is_some() {
                println!("{:5.1} s | {zeile}", start.elapsed().as_secs_f32());
            }
            (angezeigt_vorher, bytes_vorher) = (angezeigt, bytes);
        }
        if let (Some(sek), Some(t0)) = (test_sekunden, erstes_bild) {
            if start.elapsed() > t0 + Duration::from_secs(sek) {
                break;
            }
        }
        if signal.verloren(z.bilder.load(Relaxed) + z.ton_pakete.load(Relaxed), Instant::now()) && erstes_bild.is_some() {
            ergebnis = Err(format!(
                "Verbindung zur PS5 verloren ({} s kein Signal) – Netzwerk prüfen",
                OHNE_SIGNAL_MAX.as_secs()
            ));
            break;
        }
        if erstes_bild.is_none() && start.elapsed() > Duration::from_secs(30) {
            ergebnis = Err("nach 30 s noch kein Bild".into());
            break;
        }
    }
    let gespielt = erstes_bild.map(|t| start.elapsed().saturating_sub(t)).unwrap_or_default();
    let udp_drops = sitzung::udp_verworfen(); // vor dem Beenden, solange die Sockets offen sind
    s.beenden(); // Sitzung zuerst, dann Dekoder/Ton/Controller, zuletzt Fenster (SDL_Quit)
    eingabe.effekte_zuruecksetzen(); // Trigger/Vibration aus, damit nichts im Controller hängen bleibt
    drop(dek);
    let ts = ton.statistik();
    let ton_zeile = format!(
        "Ton: {} Pakete, Puffer Ø {:.0} ms, max {} ms, übersprungen {}, geleert {}×, Lücken (Puffer leer) {}",
        ts.pakete.load(Relaxed),
        ts.puffer_summe_ms.load(Relaxed) as f64 / ts.pakete.load(Relaxed).max(1) as f64,
        ts.puffer_max_ms.load(Relaxed),
        ts.uebersprungen.load(Relaxed),
        ts.geleert.load(Relaxed),
        ts.leer_angekommen.load(Relaxed),
    );
    let takte_gesamt: u64 = haptik_verteilung.iter().sum::<u64>().max(1);
    let grenzen = ["0–1", "2–3", "4–7", "8–15", "16–31", "32–63", "64–127", "128–255"];
    let verteilung: Vec<String> = grenzen
        .iter()
        .zip(haptik_verteilung)
        .map(|(g, n)| format!("{g}: {:.1} %", n as f64 * 100.0 / takte_gesamt as f64))
        .collect();
    let gesendet_gesamt: u64 = gesendet_verteilung.iter().sum::<u64>().max(1);
    let gesendet_text: Vec<String> = grenzen
        .iter()
        .zip(gesendet_verteilung)
        .map(|(g, n)| format!("{g}: {:.1} %", n as f64 * 100.0 / gesendet_gesamt as f64))
        .collect();
    let haptik_zeile = format!(
        "Haptik: {} Pakete von der PS5, davon über Rauschen {}, {} Vibrationsbefehle gesendet, Stau max {} Pakete, Schwelle {}\n\
         Vibrationsstufe: PS5 {:?}, Fernspiel {:?} → wirksam {:?} (Verstärkung ×{})\n\
         Haptik-Rohstärke je 30-ms-Takt (0–255, vor der Schwelle, {} Takte): {}\n\
         Gesendete Motorstärke (0–255, {} vibrierende Takte): {}",
        z.haptik_pakete.load(Relaxed),
        z.haptik_spuerbar.load(Relaxed),
        haptik_gesendet,
        haptik_stau_max,
        opt.haptik_schwelle,
        stufen_zuletzt.0,
        opt.vibration,
        stufen_zuletzt.1,
        stufen_zuletzt.1.haptik_verstaerkung(),
        takte_gesamt,
        verteilung.join(" | "),
        gesendet_verteilung.iter().sum::<u64>(),
        gesendet_text.join(" | ")
    );
    let controller_zeile = format!(
        "Controller: {}, {} Eingaben, {} Zustände gesendet, Trigger-Effekte {}, Vibration {}",
        eingabe.name.clone().unwrap_or("keiner".into()),
        eingabe.ereignisse,
        gesendet,
        eingabe.trigger_gesendet,
        eingabe.rumble_gesendet
    );
    drop(ton);
    drop(eingabe);
    drop(anzeige);

    println!("--- Zusammenfassung ---");
    let n = z.bilder.load(Relaxed).max(1);
    println!(
        "Netz: vom Kernel verworfene Pakete (Fernspiel-Sockets): {udp_drops} | Netz-Thread im Bild-Rückruf: Ø {:.2} ms, max {:.1} ms, > 5 ms: {}×, > 20 ms: {}×",
        z.rueckruf_us_summe.load(Relaxed) as f64 / n as f64 / 1000.0,
        z.rueckruf_us_max.load(Relaxed) as f64 / 1000.0,
        z.rueckruf_ueber_5ms.load(Relaxed),
        z.rueckruf_ueber_20ms.load(Relaxed),
    );
    println!("{ton_zeile}");
    println!("{controller_zeile}");
    println!("{haptik_zeile}");
    println!(
        "Empfangen: {} Bilder, angezeigt: {angezeigt}, im Netz verloren: {}, wegen voller Schlange verworfen: {}",
        z.bilder.load(Relaxed),
        z.verloren.load(Relaxed),
        z.zu_alt.load(Relaxed)
    );
    if takt && takte > 0 {
        println!(
            "Bildschirmtakte: {takte}, davon ohne neues Bild (altes doppelt gezeigt = Ruckler): {wiederholt} ({:.1} %), Pufferunterläufe {unterlaeufe}",
            wiederholt as f64 * 100.0 / takte as f64
        );
    }
    let ankunft = z.ankunft.lock().unwrap();
    if ankunft.len() > 120 {
        // ab dem 60. Bild (Anlaufen ausklammern)
        let abst: Vec<f64> = ankunft[60..].windows(2).map(|w| (w[1].0 - w[0].0).as_secs_f64() * 1000.0).collect();
        // Größe des Bildes, das nach dem jeweiligen Abstand ankam
        let groesse: Vec<usize> = ankunft[61..].iter().map(|a| a.1).collect();
        let mittel = |f: &dyn Fn(f64) -> bool| {
            let v: Vec<usize> = abst.iter().zip(&groesse).filter(|(a, _)| f(**a)).map(|(_, g)| *g).collect();
            if v.is_empty() { 0.0 } else { v.iter().sum::<usize>() as f64 / v.len() as f64 / 1024.0 }
        };
        println!(
            "Bildgröße nach Abstand: nach Lücke > 25 ms Ø {:.1} KiB, normal 8–25 ms Ø {:.1} KiB, gebündelt < 8 ms Ø {:.1} KiB",
            mittel(&|a| a > 25.0),
            mittel(&|a| (8.0..=25.0).contains(&a)),
            mittel(&|a| a < 8.0)
        );
        let anteil = |f: &dyn Fn(f64) -> bool| abst.iter().filter(|&&a| f(a)).count() as f64 * 100.0 / abst.len() as f64;
        let mut sortiert = abst.clone();
        sortiert.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "Ankunftsabstände: Median {:.1} ms, < 8 ms (Bündel) {:.1} %, 8–25 ms {:.1} %, > 25 ms (Lücke) {:.1} %, max {:.1} ms",
            sortiert[sortiert.len() / 2],
            anteil(&|a| a < 8.0),
            anteil(&|a| (8.0..=25.0).contains(&a)),
            anteil(&|a| a > 25.0),
            sortiert[sortiert.len() - 1]
        );
    }
    drop(ankunft);
    if angezeigt > 0 {
        println!(
            "Warteschlange beim Abholen: Ø {:.2} Bilder, max {schlange_max} (1 = sofort angezeigt), zum Aufholen übersprungen: {aufgeholt}",
            schlange_summe as f64 / angezeigt as f64
        );
    }
    if angezeigt > 0 {
        println!(
            "Bild bereitstellen: Ø {:.2} ms (davon Abbilden Ø {:.2} ms), max {:.2} ms",
            laden_summe.as_secs_f64() * 1000.0 / angezeigt as f64,
            abbilden_summe.as_secs_f64() * 1000.0 / angezeigt as f64,
            laden_max.as_secs_f64() * 1000.0
        );
        println!(
            "Zeichnen + Übergeben: Ø {:.2} ms, max {:.2} ms",
            zeichnen_summe.as_secs_f64() * 1000.0 / angezeigt as f64,
            zeichnen_max.as_secs_f64() * 1000.0
        );
    }
    let verloren = z.verloren.load(Relaxed);
    ergebnis.map(|_| Bericht { gespielt, verloren })
}

/// Sitzung starten und warten, bis sie steht. Das Fenster zeigt solange „Verbinde …“.
/// Ist Remote Play noch von der vorigen Sitzung belegt, wird nach einer Pause erneut versucht.
/// `None`: Nutzer hat abgebrochen (Strg+Q / Fenster schließen).
#[allow(clippy::too_many_arguments)]
fn verbinden(
    log: &mut ps5::Log,
    konsole: &Konsole,
    profil: &sitzung::Bildprofil,
    anzeige: &mut anzeige::Anzeige,
    eingabe: &mut eingabe::Eingabe,
    dek: &mut dekoder::Dekoder,
    ton: &mut ton::Ton,
    info_px: f32,
) -> Result<Option<sitzung::Sitzung>, String> {
    use sdl3_sys::everything::*;
    use std::sync::atomic::Ordering::Relaxed;
    const VERSUCHE: u32 = 5;
    const PAUSE: Duration = Duration::from_secs(4);

    let hinweis = |anzeige: &mut anzeige::Anzeige, text: String| {
        anzeige.infos(crate::infos::rastern(&[text], info_px).as_ref());
        anzeige.zeichnen();
    };
    // Ereignisse abarbeiten; true = Nutzer will abbrechen
    let abbrechen_gewuenscht = |anzeige: &mut anzeige::Anzeige, eingabe: &mut eingabe::Eingabe, warte_ms: i32| -> bool {
        let mut ev: SDL_Event = unsafe { std::mem::zeroed() };
        let mut hat = unsafe { SDL_WaitEventTimeout(&mut ev, warte_ms) };
        while hat {
            eingabe.ereignis(&ev); // Controller anstecken/abziehen mitbekommen, noch nichts senden
            let typ = unsafe { ev.r#type };
            if typ == SDL_EVENT_QUIT.0 || typ == SDL_EVENT_WINDOW_CLOSE_REQUESTED.0 {
                return true;
            }
            if typ == SDL_EVENT_KEY_DOWN.0 {
                let k = unsafe { ev.key };
                if k.key == SDLK_F11 && !k.repeat {
                    anzeige.vollbild_umschalten();
                } else if k.key == SDLK_Q && (k.r#mod & SDL_KMOD_CTRL) != SDL_Keymod(0) {
                    return true;
                }
            }
            hat = unsafe { SDL_PollEvent(&mut ev) };
        }
        false
    };

    for versuch in 1..=VERSUCHE {
        hinweis(anzeige, format!("Verbinde mit {} …", konsole.name));
        let mut s = sitzung::Sitzung::starten(log, konsole, profil, None, Some(dek.ptr()), Some(ton.senke()))?;
        let z = s.zaehler.clone();
        let start = Instant::now();
        loop {
            if abbrechen_gewuenscht(anzeige, eingabe, 50) {
                s.beenden();
                return Ok(None);
            }
            anzeige.zeichnen(); // Fenster lebendig halten (Wayland zeigt sonst nichts)
            match z.pin_anfrage.swap(0, Relaxed) {
                0 => {}
                1 => config::lade_pin().and_then(|pin| s.pin_senden(&pin))?,
                _ => return Err("PS5 hat die gespeicherte PIN abgelehnt (in den Einstellungen prüfen)".into()),
            }
            if z.verbunden.load(Relaxed) {
                return Ok(Some(s));
            }
            if let Some(grund) = z.ende.lock().unwrap().clone() {
                if z.belegt.load(Relaxed) && versuch < VERSUCHE {
                    break; // gleich neu versuchen
                }
                return Err(format!("Sitzung beendet: {grund}"));
            }
            if start.elapsed() > Duration::from_secs(30) {
                return Err("PS5 antwortet nicht (nach 30 s keine Verbindung)".into());
            }
        }
        s.beenden();
        drop(s);
        println!("PS5 meldet Remote Play noch belegt – Versuch {}/{VERSUCHE} in {} s", versuch + 1, PAUSE.as_secs());
        hinweis(anzeige, format!("PS5 noch belegt – neuer Versuch in {} s …", PAUSE.as_secs()));
        let warten = Instant::now();
        while warten.elapsed() < PAUSE {
            if abbrechen_gewuenscht(anzeige, eingabe, 100) {
                return Ok(None);
            }
            anzeige.zeichnen();
        }
    }
    unreachable!("die letzte Runde kehrt immer zurück")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signalwaechter_meldet_erst_nach_der_frist() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut w = Signalwaechter::neu(t0);
        assert!(!w.verloren(5, t0 + s(1)));
        assert!(!w.verloren(5, t0 + s(10))); // erst 9 s ohne neues Paket
        assert!(!w.verloren(6, t0 + s(30))); // Paket kam gerade noch: Frist beginnt neu
        assert!(!w.verloren(6, t0 + s(39)));
        assert!(w.verloren(6, t0 + s(40)));
    }
}
