//! Startfenster (Slint): PS5-Status, „Spielen“, Einstellungen.
//!
//! Slint und SDL wollen beide den Hauptthread. Darum nacheinander: Beim Spielen wird das Slint-Fenster
//! versteckt (unter Wayland zerstört Slint es dabei ganz), `run_event_loop` kehrt zurück, der Stream läuft im
//! SDL-Fenster im Hauptthread, danach wird das Startfenster wieder gezeigt und die Schleife neu gestartet.

slint::include_modules!();

use crate::config::{self, Konsole};
use crate::einstellungen::{Einstellungen, Stufe};
use crate::{ps5, psn, spiel};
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
    /// Registrieren abbrechen
    regist_abbruch: AtomicBool,
    /// Ergebnis des Registrier-Threads (abgeholt im Callback `registriert`)
    regist_ergebnis: Mutex<Option<Result<Konsole, String>>>,
    /// Ergebnis der PSN-Abfrage (abgeholt im Callback `psn_geholt`)
    psn_ergebnis: Mutex<Option<Result<String, String>>>,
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
    // Konsolen, wie sie die Einstellungsseite gerade zeigt (gleiche Reihenfolge wie e-konsolen)
    let liste: Rc<RefCell<Vec<Konsole>>> = Rc::default();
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
        let liste = liste.clone();
        fenster.on_einstellungen_oeffnen(move || {
            let f = weak.unwrap();
            let e = einst.borrow();
            liste_laden(&f, &e, &liste, None);
            f.set_e_meldung("".into());
            f.set_e_aufloesung(if e.aufloesung == 720 { 0 } else { 1 });
            f.set_e_trigger(e.trigger.index());
            f.set_e_vibration(e.vibration.index());
            f.set_e_bitrate((e.bitrate_kbit / 1000) as f32);
            f.set_e_glaettung(e.glaettung);
            f.set_e_vollbild(e.vollbild);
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
        let liste = liste.clone();
        fenster.on_einstellungen_speichern(move || {
            let f = weak.unwrap();
            let adresse = f.get_e_adresse().trim().to_string();
            let liste = liste.borrow();
            let gewaehlt = usize::try_from(f.get_e_konsole()).ok().and_then(|i| liste.get(i));
            if gewaehlt.is_some() && adresse.parse::<Ipv4Addr>().is_err() {
                let text = if adresse.is_empty() {
                    "Bitte die Adresse der PS5 eintragen (z. B. 192.168.1.50).".to_string()
                } else {
                    format!("„{adresse}“ ist keine IPv4-Adresse (z. B. 192.168.1.50).")
                };
                f.set_e_fehler(text.into());
                return;
            }
            let pin = f.get_e_pin().trim().to_string();
            if !pin.is_empty() {
                if let Err(e) = config::pin_pruefen(&pin) {
                    f.set_e_fehler(e.into());
                    return;
                }
            }
            // Adressen gehören zur Konsole und liegen in konsolen.toml. Die frühere Einstellung „adresse“ galt für
            // die erste chiaki-ng-Konsole: diese einmal als eigene Fassung mit ihrer Adresse ablegen.
            let alte_adresse = einst.borrow().adresse.clone();
            if !alte_adresse.is_empty() {
                if let Some(erste) = liste.first().filter(|k| !k.eigene) {
                    if let Err(e) = config::eigene_speichern(erste) {
                        f.set_e_fehler(format!("Adresse speichern fehlgeschlagen: {e}").into());
                        return;
                    }
                }
            }
            if let Some(k) = gewaehlt {
                if adresse != k.adresse {
                    let mut k = k.clone();
                    k.adresse = adresse.clone();
                    if let Err(e) = config::eigene_speichern(&k) {
                        f.set_e_fehler(format!("Adresse speichern fehlgeschlagen: {e}").into());
                        return;
                    }
                }
            }
            let neu = Einstellungen {
                aufloesung: if f.get_e_aufloesung() == 0 { 720 } else { 1080 },
                trigger: Stufe::von_index(f.get_e_trigger()),
                vibration: Stufe::von_index(f.get_e_vibration()),
                bitrate_kbit: f.get_e_bitrate().round() as u32 * 1000,
                glaettung: f.get_e_glaettung(),
                vollbild: f.get_e_vollbild(),
                adresse: String::new(),
                konsole: gewaehlt.map(|k| k.kennung()).unwrap_or_default(),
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
            *einst.borrow_mut() = neu;
            f.set_fehler("".into());
            konsole_anzeigen(&f, &einst.borrow(), &geteilt);
            f.set_seite(0);
        });
    }

    // Konsolen: auswählen, entfernen, hinzufügen (registrieren)
    {
        let weak = fenster.as_weak();
        let liste = liste.clone();
        fenster.on_konsole_gewaehlt(move |i| {
            let f = weak.unwrap();
            if let Some(k) = usize::try_from(i).ok().and_then(|i| liste.borrow().get(i).cloned()) {
                f.set_e_adresse(k.adresse.into());
            }
            f.set_e_meldung("".into());
            f.set_e_fehler("".into());
        });
    }
    {
        let weak = fenster.as_weak();
        let einst = einst.clone();
        let liste = liste.clone();
        let geteilt = geteilt.clone();
        fenster.on_konsole_entfernen(move || {
            let f = weak.unwrap();
            let Some(k) = usize::try_from(f.get_e_konsole()).ok().and_then(|i| liste.borrow().get(i).cloned()) else {
                return;
            };
            if !k.eigene {
                return;
            }
            if let Err(e) = config::eigene_entfernen(&k.kennung()) {
                f.set_e_fehler(format!("Entfernen fehlgeschlagen: {e}").into());
                return;
            }
            liste_laden(&f, &einst.borrow(), &liste, Some(&k.kennung()));
            f.set_e_fehler("".into());
            f.set_e_meldung(format!("{} entfernt.", k.name).into());
            konsole_anzeigen(&f, &einst.borrow(), &geteilt);
        });
    }
    {
        let weak = fenster.as_weak();
        fenster.on_konsole_hinzufuegen(move || {
            let f = weak.unwrap();
            let konto = config::psn_konto();
            let hinweis = if konto.is_empty() {
                "Unbekannt – unten per PlayStation-Anmeldung holen"
            } else if config::chiaki_psn_konto().as_deref() == Some(konto.as_str()) {
                "Aus chiaki-ng übernommen"
            } else {
                "Von der letzten Registrierung"
            };
            f.set_k_konto_hinweis(hinweis.into());
            f.set_k_konto(konto.into());
            f.set_k_adresse("".into());
            f.set_k_code("".into());
            f.set_k_fehler("".into());
            f.set_seite(2);
        });
    }
    {
        let weak = fenster.as_weak();
        let geteilt = geteilt.clone();
        fenster.on_registrieren(move || {
            let f = weak.unwrap();
            if f.get_k_beschaeftigt() {
                return;
            }
            let adresse_text = f.get_k_adresse().trim().to_string();
            let Ok(adresse) = adresse_text.parse::<Ipv4Addr>() else {
                f.set_k_fehler(format!("„{adresse_text}“ ist keine IPv4-Adresse (z. B. 192.168.1.50).").into());
                return;
            };
            let geprueft = config::code_pruefen(&f.get_k_code())
                .and_then(|code| config::psn_konto_pruefen(&f.get_k_konto()).map(|konto| (code, konto)));
            let (code, konto) = match geprueft {
                Ok(w) => w,
                Err(e) => {
                    f.set_k_fehler(e.into());
                    return;
                }
            };
            f.set_k_fehler("".into());
            f.set_k_beschaeftigt(true);
            geteilt.regist_abbruch.store(false, Relaxed);
            let weak = weak.clone();
            let geteilt = geteilt.clone();
            std::thread::spawn(move || {
                let mut log = ps5::Log::neu(ausfuehrlich);
                let ergebnis = ps5::registrieren(&mut log, adresse, konto, code, &|| geteilt.regist_abbruch.load(Relaxed))
                    .map(|mut k| {
                        k.adresse = adresse.to_string();
                        k
                    });
                *geteilt.regist_ergebnis.lock().unwrap() = Some(ergebnis);
                let _ = weak.upgrade_in_event_loop(|f| f.invoke_registriert());
            });
        });
    }
    // PSN-Konto-ID per Anmeldung bei PlayStation
    {
        let weak = fenster.as_weak();
        fenster.on_psn_oeffnen(move || {
            let f = weak.unwrap();
            f.set_p_fehler(match psn::anmeldeseite_oeffnen() {
                Ok(()) => "".into(),
                Err(e) => format!("{e}. Adresse zum Kopieren: {}", psn::anmelde_url()).into(),
            });
        });
    }
    {
        let weak = fenster.as_weak();
        let geteilt = geteilt.clone();
        fenster.on_psn_holen(move || {
            let f = weak.unwrap();
            if f.get_p_beschaeftigt() {
                return;
            }
            let adresse = f.get_p_adresse().to_string();
            if let Err(e) = psn::code_aus_adresse(&adresse) {
                f.set_p_fehler(e.into());
                return;
            }
            f.set_p_fehler("".into());
            f.set_p_beschaeftigt(true);
            let weak = weak.clone();
            let geteilt = geteilt.clone();
            std::thread::spawn(move || {
                *geteilt.psn_ergebnis.lock().unwrap() = Some(psn::konto_id_holen(&adresse));
                let _ = weak.upgrade_in_event_loop(|f| f.invoke_psn_geholt());
            });
        });
    }
    {
        let weak = fenster.as_weak();
        let geteilt = geteilt.clone();
        fenster.on_psn_geholt(move || {
            let f = weak.unwrap();
            let Some(ergebnis) = geteilt.psn_ergebnis.lock().unwrap().take() else { return };
            f.set_p_beschaeftigt(false);
            match ergebnis {
                Ok(konto) => {
                    let _ = config::psn_konto_speichern(&konto);
                    f.set_k_konto(konto.into());
                    f.set_k_konto_hinweis("Per PlayStation-Anmeldung geholt".into());
                    f.set_p_adresse("".into());
                    f.set_seite(2);
                }
                Err(e) => f.set_p_fehler(e.into()),
            }
        });
    }
    {
        let geteilt = geteilt.clone();
        fenster.on_registrieren_abbrechen(move || geteilt.regist_abbruch.store(true, Relaxed));
    }
    {
        // im Hauptthread: Ergebnis des Registrier-Threads übernehmen
        let weak = fenster.as_weak();
        let einst = einst.clone();
        let liste = liste.clone();
        let geteilt = geteilt.clone();
        fenster.on_registriert(move || {
            let f = weak.unwrap();
            let Some(ergebnis) = geteilt.regist_ergebnis.lock().unwrap().take() else { return };
            f.set_k_beschaeftigt(false);
            let k = match ergebnis {
                Ok(k) => k,
                Err(e) if e == spiel::ABGEBROCHEN => {
                    f.set_k_fehler("".into());
                    return;
                }
                Err(e) => {
                    f.set_k_fehler(e.into());
                    return;
                }
            };
            if let Err(e) = config::eigene_speichern(&k) {
                f.set_k_fehler(format!("Registriert, aber Speichern fehlgeschlagen: {e}").into());
                return;
            }
            let _ = config::psn_konto_speichern(&f.get_k_konto()); // nur zum Vorausfüllen beim nächsten Mal
            // neue Konsole gleich auswählen (nur diese Einstellung, ungespeicherte Änderungen der Seite bleiben offen)
            let mut e = einst.borrow().clone();
            e.konsole = k.kennung();
            let gespeichert = e.speichern();
            *einst.borrow_mut() = e;
            liste_laden(&f, &einst.borrow(), &liste, None);
            f.set_e_fehler(match gespeichert {
                Ok(()) => "".into(),
                Err(e) => format!("Auswahl nicht gespeichert: {e}").into(),
            });
            f.set_e_meldung(format!("{} hinzugefügt und ausgewählt.", k.name).into());
            konsole_anzeigen(&f, &einst.borrow(), &geteilt);
            f.set_seite(1);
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
    // FERNSPIEL_SEITE=2: „Konsole hinzufügen“, 3: „PSN-Konto-ID holen“
    if matches!(std::env::var("FERNSPIEL_SEITE").as_deref(), Ok("1") | Ok("2")) {
        fenster.invoke_einstellungen_oeffnen();
    }
    if matches!(std::env::var("FERNSPIEL_SEITE").as_deref(), Ok("2") | Ok("3")) {
        fenster.invoke_konsole_hinzufuegen();
    }
    // FERNSPIEL_SEITE=3: „PSN-Konto-ID holen“
    if std::env::var("FERNSPIEL_SEITE").as_deref() == Ok("3") {
        fenster.set_seite(3);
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

/// Konsolenliste der Einstellungsseite neu laden. Gewählt wird `bevorzugt` (falls vorhanden), sonst die Konsole
/// aus den Einstellungen, sonst die erste. Setzt auch das Adressfeld.
fn liste_laden(f: &Startfenster, einst: &Einstellungen, liste: &RefCell<Vec<Konsole>>, bevorzugt: Option<&str>) {
    let alle = match config::lade_konsolen(&einst.adresse) {
        Ok(a) => a,
        Err(e) => {
            f.set_e_fehler(e.into());
            Vec::new()
        }
    };
    let finde = |kennung: &str| alle.iter().position(|k| k.kennung() == kennung);
    let nr = bevorzugt.and_then(finde).or_else(|| finde(&einst.konsole)).unwrap_or(0);
    let zeilen: Vec<KonsoleZeile> = alle
        .iter()
        .map(|k| KonsoleZeile { name: k.name.clone().into(), adresse: k.adresse.clone().into(), eigene: k.eigene })
        .collect();
    f.set_e_konsolen(Rc::new(slint::VecModel::from(zeilen)).into());
    f.set_e_konsole(if alle.is_empty() { -1 } else { nr as i32 });
    f.set_e_adresse(alle.get(nr).map(|k| k.adresse.clone()).unwrap_or_default().into());
    *liste.borrow_mut() = alle;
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
