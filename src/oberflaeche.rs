//! Startfenster (Slint): PS5-Status, „Spielen“, Einstellungen.
//!
//! Slint und SDL wollen beide den Hauptthread. Darum nacheinander: Beim Spielen wird das Slint-Fenster
//! versteckt (unter Wayland zerstört Slint es dabei ganz), `run_event_loop` kehrt zurück, der Stream läuft im
//! SDL-Fenster im Hauptthread, danach wird das Startfenster wieder gezeigt und die Schleife neu gestartet.

slint::include_modules!();

use crate::config::{self, Konsole};
use crate::einstellungen::{Einstellungen, Stufe};
use crate::{ps5, spiel};
use std::cell::{Cell, RefCell};
use std::net::Ipv4Addr;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Zwischen Hauptthread und Hintergrund-Threads geteilt
#[derive(Default)]
struct Geteilt {
    /// Statusabfrage aktiv (aus während Wecken und Spielen)
    abfragen: AtomicBool,
    /// Wecken abbrechen
    abbruch: AtomicBool,
    /// Programm endet
    ende: AtomicBool,
    /// Adresse für die Statusabfrage (ändert sich mit den Einstellungen)
    adresse: Mutex<Option<Ipv4Addr>>,
    /// Vom Weck-Thread gesetzt: PS5 ist wach, Hauptthread soll mit dieser Konsole spielen
    auftrag: Mutex<Option<Konsole>>,
}

pub fn starten(ausfuehrlich: bool) -> Result<(), String> {
    let fenster = Startfenster::new().map_err(|e| format!("Startfenster: {e}"))?;
    // erst nach dem ersten Fenster möglich (Plattform muss stehen), wirkt beim show()
    slint::set_xdg_app_id("fernspiel").map_err(|e| format!("Slint: {e}"))?;
    let geteilt = Arc::new(Geteilt::default());

    let einst = match Einstellungen::laden() {
        Ok(e) => e,
        Err(e) => {
            fenster.set_fehler(format!("Einstellungen nicht lesbar, nehme Standardwerte: {e}").into());
            Einstellungen::default()
        }
    };
    fenster.set_profil_text(einst.kurztext().into());
    let einst = Rc::new(RefCell::new(einst));
    konsole_anzeigen(&fenster, &einst.borrow(), &geteilt);

    // Statusabfrage im Hintergrund
    {
        let weak = fenster.as_weak();
        let geteilt = geteilt.clone();
        geteilt.abfragen.store(true, Relaxed);
        std::thread::spawn(move || status_schleife(weak, geteilt, ausfuehrlich));
    }

    // Spielen: wecken im Hintergrund, dann Fenster verstecken → Hauptthread spielt
    {
        let weak = fenster.as_weak();
        let einst = einst.clone();
        let geteilt = geteilt.clone();
        fenster.on_verbinden(move || {
            let f = weak.unwrap();
            if f.get_beschaeftigt() {
                return;
            }
            let (konsole, adresse) = match spiel::konsole_laden(&einst.borrow()) {
                Ok(k) => k,
                Err(e) => {
                    f.set_fehler(e.into());
                    return;
                }
            };
            f.set_fehler("".into());
            f.set_letzte_sitzung("".into());
            f.set_meldung("Verbinde …".into());
            f.set_beschaeftigt(true);
            geteilt.abfragen.store(false, Relaxed);
            geteilt.abbruch.store(false, Relaxed);
            let weak = weak.clone();
            let geteilt = geteilt.clone();
            std::thread::spawn(move || weck_thread(weak, geteilt, konsole, adresse, ausfuehrlich));
        });
    }
    {
        let weak = fenster.as_weak();
        let geteilt = geteilt.clone();
        fenster.on_abbrechen(move || {
            let f = weak.unwrap();
            geteilt.abbruch.store(true, Relaxed);
            geteilt.auftrag.lock().unwrap().take();
            f.set_beschaeftigt(false);
            f.set_meldung("".into());
            geteilt.abfragen.store(true, Relaxed);
        });
    }

    // Einstellungen
    {
        let weak = fenster.as_weak();
        let einst = einst.clone();
        fenster.on_einstellungen_oeffnen(move || {
            let f = weak.unwrap();
            let e = einst.borrow();
            f.set_e_aufloesung(if e.aufloesung == 720 { 0 } else { 1 });
            f.set_e_trigger(e.trigger.index());
            f.set_e_vibration(e.vibration.index());
            f.set_e_bitrate((e.bitrate_kbit / 1000) as f32);
            f.set_e_glaettung(e.glaettung);
            f.set_e_vollbild(e.vollbild);
            // die tatsächlich benutzte Adresse zeigen (eigene oder aus der chiaki-ng-Registrierung)
            let adresse = if e.adresse.is_empty() { registrierte_adresse() } else { e.adresse.clone() };
            f.set_e_adresse(adresse.into());
            f.set_e_pin("".into());
            f.set_e_pin_gesetzt(config::pin_gesetzt());
            f.set_e_fehler("".into());
            f.set_seite(1);
        });
    }
    {
        let weak = fenster.as_weak();
        let einst = einst.clone();
        let geteilt = geteilt.clone();
        fenster.on_einstellungen_speichern(move || {
            let f = weak.unwrap();
            let mut adresse = f.get_e_adresse().trim().to_string();
            if !adresse.is_empty() && adresse.parse::<Ipv4Addr>().is_err() {
                f.set_e_fehler(format!("„{adresse}“ ist keine IPv4-Adresse (z. B. 192.168.1.50).").into());
                return;
            }
            if adresse == registrierte_adresse() {
                adresse.clear(); // gleich der Registrierung: nichts Eigenes speichern
            }
            let pin = f.get_e_pin().trim().to_string();
            if !pin.is_empty() {
                if let Err(e) = config::pin_pruefen(&pin) {
                    f.set_e_fehler(e.into());
                    return;
                }
            }
            let neu = Einstellungen {
                aufloesung: if f.get_e_aufloesung() == 0 { 720 } else { 1080 },
                trigger: Stufe::von_index(f.get_e_trigger()),
                vibration: Stufe::von_index(f.get_e_vibration()),
                bitrate_kbit: f.get_e_bitrate().round() as u32 * 1000,
                glaettung: f.get_e_glaettung(),
                vollbild: f.get_e_vollbild(),
                adresse,
                // (noch) nicht im Startfenster einstellbar: beibehalten
                haptik_schwelle: einst.borrow().haptik_schwelle,
            };
            if let Err(e) = neu.speichern() {
                f.set_e_fehler(format!("Speichern fehlgeschlagen: {e}").into());
                return;
            }
            if !pin.is_empty() {
                if let Err(e) = config::speichere_pin(&pin) {
                    f.set_e_fehler(format!("PIN speichern fehlgeschlagen: {e}").into());
                    return;
                }
            }
            f.set_e_pin("".into());
            f.set_profil_text(neu.kurztext().into());
            let adresse_neu = neu.adresse != einst.borrow().adresse;
            *einst.borrow_mut() = neu;
            if adresse_neu {
                konsole_anzeigen(&f, &einst.borrow(), &geteilt);
            }
            f.set_seite(0);
        });
    }

    // Fenster schließen beendet das Programm (verstecken zum Spielen nicht)
    let geschlossen = Rc::new(Cell::new(false));
    {
        let geschlossen = geschlossen.clone();
        let geteilt = geteilt.clone();
        fenster.window().on_close_requested(move || {
            geschlossen.set(true);
            geteilt.abbruch.store(true, Relaxed);
            slint::CloseRequestResponse::HideWindow
        });
    }

    #[cfg(debug_assertions)]
    let _schnappschuss = test_schnappschuss(&fenster);

    let mut ergebnis = Ok(());
    loop {
        if let Err(e) = fenster.show() {
            ergebnis = Err(format!("Startfenster zeigen: {e}"));
            break;
        }
        if let Err(e) = slint::run_event_loop() {
            ergebnis = Err(format!("Slint: {e}"));
            break;
        }
        if geschlossen.get() {
            break;
        }
        let Some(konsole) = geteilt.auftrag.lock().unwrap().take() else { break };

        let e = einst.borrow().clone();
        let opt = spiel::Optionen {
            profil: e.profil(),
            vollbild: e.vollbild,
            takt: e.glaettung,
            puffer: if e.glaettung { 1 } else { 0 },
            haptik_schwelle: e.haptik_schwelle,
            trigger: e.trigger,
            vibration: e.vibration,
            // Debug-Build: FERNSPIEL_TEST_SEKUNDEN=n beendet den Stream nach n Sekunden (mit Messausgabe)
            test_sekunden: if cfg!(debug_assertions) {
                std::env::var("FERNSPIEL_TEST_SEKUNDEN").ok().and_then(|s| s.parse().ok())
            } else {
                None
            },
        };
        let mut log = ps5::Log::neu(ausfuehrlich);
        match spiel::spielen(&mut log, &konsole, &opt) {
            Ok(b) => {
                let s = b.gespielt.as_secs();
                let text = if b.gespielt.is_zero() {
                    "Verbindung abgebrochen".to_string()
                } else {
                    format!("Letzte Sitzung: {}:{:02} min · {} Bilder verloren", s / 60, s % 60, b.verloren)
                };
                fenster.set_letzte_sitzung(text.into());
                fenster.set_fehler("".into());
            }
            Err(e) => fenster.set_fehler(e.into()),
        }
        fenster.set_beschaeftigt(false);
        fenster.set_meldung("".into());
        fenster.set_zustand(PsZustand::Suche);
        geteilt.abfragen.store(true, Relaxed);
    }
    geteilt.ende.store(true, Relaxed);
    ergebnis
}

/// Nur Debug-Build, zum Prüfen ohne Klicks und ohne fremde Fenster abzufotografieren:
/// FERNSPIEL_SCHNAPPSCHUSS=datei.ppm schreibt den Fensterinhalt jede Sekunde dorthin,
/// FERNSPIEL_SEITE=1 öffnet gleich die Einstellungen.
#[cfg(debug_assertions)]
fn test_schnappschuss(fenster: &Startfenster) -> Option<slint::Timer> {
    if std::env::var("FERNSPIEL_SEITE").as_deref() == Ok("1") {
        fenster.invoke_einstellungen_oeffnen();
    }
    // FERNSPIEL_AUTOSTART=1: nach 2 s „Spielen“ drücken (nur beim ersten Anzeigen)
    if std::env::var("FERNSPIEL_AUTOSTART").as_deref() == Ok("1") {
        let weak = fenster.as_weak();
        slint::Timer::single_shot(Duration::from_secs(2), move || {
            if let Some(f) = weak.upgrade() {
                f.invoke_verbinden();
            }
        });
    }
    let pfad = std::env::var_os("FERNSPIEL_SCHNAPPSCHUSS")?;
    let weak = fenster.as_weak();
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
        let Some(f) = weak.upgrade() else { return };
        let Ok(bild) = f.window().take_snapshot() else { return };
        let mut daten = format!("P6\n{} {}\n255\n", bild.width(), bild.height()).into_bytes();
        for p in bild.as_slice() {
            daten.extend_from_slice(&[p.r, p.g, p.b]);
        }
        let _ = std::fs::write(&pfad, daten);
    });
    Some(timer)
}

/// Adresse aus der chiaki-ng-Registrierung (leer, wenn keine lesbar)
fn registrierte_adresse() -> String {
    config::lade_konsolen().ok().and_then(|mut k| (!k.is_empty()).then(|| k.remove(0).adresse)).unwrap_or_default()
}

/// Name und Adresse der PS5 ins Fenster und an die Statusabfrage
fn konsole_anzeigen(f: &Startfenster, einst: &Einstellungen, geteilt: &Geteilt) {
    match spiel::konsole_laden(einst) {
        Ok((k, adresse)) => {
            f.set_ps5_name(k.name.clone().into());
            *geteilt.adresse.lock().unwrap() = Some(adresse);
        }
        Err(e) => {
            f.set_fehler(e.into());
            *geteilt.adresse.lock().unwrap() = None;
        }
    }
    f.set_zustand(PsZustand::Suche);
    f.set_spiel("".into());
}

fn status_schleife(weak: slint::Weak<Startfenster>, geteilt: Arc<Geteilt>, ausfuehrlich: bool) {
    let mut log = ps5::Log::neu(ausfuehrlich);
    let mut letzte: Option<Instant> = None;
    let mut letzte_adresse = None;
    while !geteilt.ende.load(Relaxed) {
        let adresse = *geteilt.adresse.lock().unwrap();
        let faellig = letzte.is_none_or(|t| t.elapsed() >= Duration::from_secs(3)) || adresse != letzte_adresse;
        if geteilt.abfragen.load(Relaxed) && faellig {
            if let Some(a) = adresse {
                let status = ps5::status(&mut log, a, Duration::from_secs(2));
                // Ergebnis verwerfen, wenn inzwischen gespielt wird oder die Adresse gewechselt hat
                if geteilt.abfragen.load(Relaxed) && *geteilt.adresse.lock().unwrap() == adresse {
                    let _ = weak.upgrade_in_event_loop(move |f| status_zeigen(&f, status));
                }
            }
            letzte = Some(Instant::now());
            letzte_adresse = adresse;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn status_zeigen(f: &Startfenster, status: Result<Option<ps5::Status>, String>) {
    if f.get_beschaeftigt() {
        return;
    }
    match status {
        Ok(Some(s)) => {
            f.set_zustand(match s.zustand {
                ps5::Zustand::An => PsZustand::An,
                ps5::Zustand::Ruhemodus => PsZustand::Ruhemodus,
                ps5::Zustand::Unbekannt => PsZustand::Unbekannt,
            });
            if !s.name.is_empty() {
                f.set_ps5_name(s.name.into());
            }
            f.set_spiel(s.laufendes_spiel.unwrap_or_default().into());
        }
        Ok(None) => {
            f.set_zustand(PsZustand::NichtErreichbar);
            f.set_spiel("".into());
        }
        Err(_) => f.set_zustand(PsZustand::Unbekannt),
    }
}

fn weck_thread(
    weak: slint::Weak<Startfenster>,
    geteilt: Arc<Geteilt>,
    konsole: Konsole,
    adresse: Ipv4Addr,
    ausfuehrlich: bool,
) {
    let mut log = ps5::Log::neu(ausfuehrlich);
    let melde_weak = weak.clone();
    let ergebnis = spiel::wach_machen(
        &mut log,
        &konsole,
        adresse,
        &mut |text| {
            let text = text.to_string();
            let _ = melde_weak.upgrade_in_event_loop(move |f| {
                if f.get_beschaeftigt() {
                    f.set_meldung(text.into());
                }
            });
        },
        &|| geteilt.abbruch.load(Relaxed),
    );
    if geteilt.abbruch.load(Relaxed) {
        return; // Abbrechen hat das Fenster schon zurückgesetzt
    }
    match ergebnis {
        Ok(()) => {
            *geteilt.auftrag.lock().unwrap() = Some(konsole);
            let _ = weak.upgrade_in_event_loop(move |f| {
                // Abbrechen kann den Auftrag inzwischen zurückgenommen haben
                if geteilt.auftrag.lock().unwrap().is_some() {
                    f.set_meldung("Verbinde …".into());
                    let _ = f.hide(); // run_event_loop kehrt zurück, der Hauptthread spielt
                }
            });
        }
        Err(e) => {
            let _ = weak.upgrade_in_event_loop(move |f| {
                f.set_fehler(e.into());
                f.set_beschaeftigt(false);
                f.set_meldung("".into());
                geteilt.abfragen.store(true, Relaxed);
            });
        }
    }
}
