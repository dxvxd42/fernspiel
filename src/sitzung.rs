//! Stream-Sitzung mit der PS5 – sichere Hülle um ChiakiSession.
//! Etappe 1: verbinden, Bild-/Tonpakete zählen, optional Rohvideo in Datei schreiben.

use crate::config::Konsole;
use crate::einstellungen::Stufe;
use crate::ps5::{Log, fehler};
use chiaki_sys as c;
use std::ffi::{CStr, CString, c_char, c_void};
use std::fs::File;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use crate::dekoder::{Bild, Dekoder, bild_melden};

/// Höchstens so viele Bilder (zusätzlich zum Ausgleichspuffer) warten auf die Anzeige; ältere werden verworfen.
pub const SCHLANGE_REST: usize = 3;

#[derive(Default)]
pub struct Zaehler {
    pub bilder: AtomicU64,
    pub bytes: AtomicU64,
    pub verloren: AtomicU64,
    pub wiederhergestellt: AtomicU64,
    pub ton_pakete: AtomicU64,
    /// Haptik-Pakete der PS5 (Tonsignal für die Vibration, 3 kHz Stereo), davon mit spürbarer Stärke
    pub haptik_pakete: AtomicU64,
    pub haptik_spuerbar: AtomicU64,
    pub verbunden: AtomicBool,
    /// 0 = keine, 1 = PS5 fragt PIN an, 2 = vorherige PIN war falsch
    pub pin_anfrage: AtomicU8,
    pub ton_format: Mutex<Option<String>>,
    pub ende: Mutex<Option<String>>,
    /// PS5 hat die Sitzung abgelehnt, weil Remote Play noch belegt ist (oft kurz nach der vorigen Sitzung)
    pub belegt: AtomicBool,
    aufnahme: Mutex<Option<File>>,
    dekoder: AtomicPtr<c::ChiakiFfmpegDecoder>,
    /// dekodierte Bilder in Ankunftsreihenfolge, die Anzeige nimmt vorne heraus
    pub schlange: Mutex<VecDeque<Bild>>,
    /// wegen voller Warteschlange verworfene Bilder
    pub zu_alt: AtomicU64,
    /// Ankunftszeit und Größe (Bytes) der Bilder (für die Auswertung der Abstände)
    pub ankunft: Mutex<Vec<(std::time::Instant, usize)>>,
    /// Weitergabe der Opus-Pakete an die Tonausgabe (vor dem Start gesetzt, danach nur gelesen)
    ton_weiter: Option<TonWeiter>,
    /// Controller-Effekte von der PS5, abgeholt von der Hauptschleife
    pub effekte: Mutex<Effekte>,
    /// Zeit, die der Netz-Thread in bilddaten() verbringt (µs): Summe, Maximum, Anzahl > 5 ms / > 20 ms
    pub rueckruf_us_summe: AtomicU64,
    pub rueckruf_us_max: AtomicU64,
    pub rueckruf_ueber_5ms: AtomicU64,
    pub rueckruf_ueber_20ms: AtomicU64,
    /// Ausgleichspuffer in Bildern (vor dem Start gesetzt)
    pub puffer: std::sync::atomic::AtomicUsize,
}

/// Vom Kernel verworfene Pakete auf den UDP-Sockets dieses Prozesses (Spalte „drops“ in /proc/net/udp[6]).
pub fn udp_verworfen() -> u64 {
    let mut inodes = std::collections::HashSet::new();
    if let Ok(fds) = std::fs::read_dir("/proc/self/fd") {
        for fd in fds.flatten() {
            if let Ok(ziel) = std::fs::read_link(fd.path()) {
                let z = ziel.to_string_lossy();
                if let Some(n) = z.strip_prefix("socket:[").and_then(|r| r.strip_suffix(']')) {
                    inodes.insert(n.to_string());
                }
            }
        }
    }
    let mut summe = 0;
    for datei in ["/proc/self/net/udp", "/proc/self/net/udp6"] {
        let Ok(text) = std::fs::read_to_string(datei) else { continue };
        for zeile in text.lines().skip(1) {
            let f: Vec<&str> = zeile.split_whitespace().collect();
            // Spalten: sl local rem st tx:rx tr:tm retrnsmt uid timeout inode ref pointer drops
            if f.len() >= 13 && inodes.contains(f[9]) {
                summe += f[12].parse::<u64>().unwrap_or(0);
            }
        }
    }
    summe
}

/// Von der PS5 angeforderte DualSense-Effekte (nur der jeweils neueste zählt).
pub struct Effekte {
    /// (Typ links, Daten links, Typ rechts, Daten rechts)
    pub trigger: Option<(u8, [u8; 10], u8, [u8; 10])>,
    /// (links/tief, rechts/hoch), je 0..255
    pub rumble: Option<(u8, u8)>,
    /// Intensität laut PS5-Einstellung: -1 = aus, sonst Wert fürs DualSense-Effektpaket (wie chiaki-ng)
    /// Stufen laut PS5-Einstellungen (kommen als Ereignis beim Verbinden)
    pub ps5_trigger: Stufe,
    pub ps5_vibration: Stufe,
    /// Stärke je Haptik-Paket (0..65535), älteste vorne; die Hauptschleife mittelt alle 30 ms
    pub haptik: VecDeque<u16>,
}

impl Default for Effekte {
    fn default() -> Self {
        Effekte {
            trigger: None,
            rumble: None,
            ps5_trigger: Stufe::Stark,
            ps5_vibration: Stufe::Stark,
            haptik: VecDeque::with_capacity(HAPTIK_PUFFER),
        }
    }
}

const HAPTIK_PUFFER: usize = 20;
/// Darunter gilt das Haptik-Signal als Rauschen (wie chiaki-ng)
const HAPTIK_MINDEST: u32 = 100;

/// Stärke eines Haptik-Pakets (16-Bit-Stereo-PCM) für die Vibration, wie chiaki-ng („Normal“):
/// mittlerer Betrag ×2 je Seite, Rauschen bis 100 → 0, das Maximum beider Seiten.
/// Anders als chiaki-ng KEIN Anheben kleiner Werte auf 512: das machte aus dem leisen Grundsignal vieler Spiele
/// ein Dauerbrummen (Nutzer 20.12.). Ob es vibriert, entscheidet die Schwelle in der Spielschleife.
pub fn haptik_staerke(pcm: &[u8]) -> u16 {
    let werte = pcm.len() / 4;
    if werte == 0 {
        return 0;
    }
    let (mut links, mut rechts) = (0u32, 0u32);
    for s in pcm.chunks_exact(4) {
        links += (i16::from_le_bytes([s[0], s[1]]).unsigned_abs() as u32) * 2;
        rechts += (i16::from_le_bytes([s[2], s[3]]).unsigned_abs() as u32) * 2;
    }
    let staerke = |summe: u32| {
        let mittel = summe / werte as u32;
        if mittel <= HAPTIK_MINDEST { 0 } else { mittel.min(u16::MAX as u32) }
    };
    staerke(links).max(staerke(rechts)) as u16
}


#[derive(Clone, Copy)]
struct TonWeiter(c::ChiakiAudioSink);
// Die Senke zeigt auf Daten, die länger leben als die Sitzung und threadsicher sind (siehe ton.rs).
unsafe impl Send for TonWeiter {}
unsafe impl Sync for TonWeiter {}

pub struct Bildprofil {
    pub breite: u32,
    pub hoehe: u32,
    pub fps: u32,
    pub bitrate_kbit: u32,
    pub h265: bool,
}

impl Default for Bildprofil {
    fn default() -> Self {
        // wie chiaki-ng-Voreinstellung für PS5 im Heimnetz
        Bildprofil { breite: 1920, hoehe: 1080, fps: 60, bitrate_kbit: 15000, h265: true }
    }
}

pub struct Sitzung {
    session: Box<c::ChiakiSession>,
    pub zaehler: Arc<Zaehler>,
    _host: CString,
    beendet: bool,
}

impl Sitzung {
    pub fn starten(
        log: &mut Log,
        konsole: &Konsole,
        profil: &Bildprofil,
        aufnahme: Option<File>,
        dekoder: Option<*mut c::ChiakiFfmpegDecoder>,
        ton: Option<c::ChiakiAudioSink>,
    ) -> Result<Self, String> {
        if konsole.regist_key.len() > c::CHIAKI_SESSION_AUTH_SIZE as usize {
            return Err("regist key zu lang".into());
        }
        if konsole.rp_key.len() != 16 {
            return Err(format!("rp key hat {} statt 16 Bytes", konsole.rp_key.len()));
        }
        let host = CString::new(konsole.adresse.clone()).map_err(|_| "Adresse ungültig")?;

        let mut info: c::ChiakiConnectInfo = unsafe { std::mem::zeroed() };
        info.ps5 = true;
        info.host = host.as_ptr();
        for (ziel, &b) in info.regist_key.iter_mut().zip(&konsole.regist_key) {
            *ziel = b as c_char;
        }
        info.morning.copy_from_slice(&konsole.rp_key);
        info.video_profile = c::ChiakiConnectVideoProfile {
            width: profil.breite,
            height: profil.hoehe,
            max_fps: profil.fps,
            bitrate: profil.bitrate_kbit,
            codec: if profil.h265 { c::CHIAKI_CODEC_H265 } else { c::CHIAKI_CODEC_H264 },
        };
        info.video_profile_auto_downgrade = true;
        info.enable_dualsense = true;
        info.packet_loss_max = 0.05;
        info.enable_idr_on_fec_failure = true;

        // Der Dekoder muss länger leben als die Sitzung (beenden() vor dem Dekoder aufrufen).
        let zaehler = Arc::new(Zaehler {
            aufnahme: Mutex::new(aufnahme),
            dekoder: AtomicPtr::new(dekoder.unwrap_or(std::ptr::null_mut())),
            ton_weiter: ton.map(TonWeiter),
            ..Default::default()
        });
        let user = Arc::as_ptr(&zaehler) as *mut c_void;

        let mut session: Box<c::ChiakiSession> = unsafe { Box::new_zeroed().assume_init() };
        let err = unsafe { c::chiaki_session_init(&mut *session, &mut info, log.ptr()) };
        if err != c::CHIAKI_ERR_SUCCESS {
            return Err(format!("Sitzung anlegen fehlgeschlagen: {}", fehler(err)));
        }
        // entspricht den static-inline-Settern aus session.h
        session.event_cb = Some(ereignis);
        session.event_cb_user = user;
        session.video_sample_cb = Some(bilddaten);
        session.video_sample_cb_user = user;
        session.audio_sink = c::ChiakiAudioSink { user, header_cb: Some(ton_kopf), frame_cb: Some(ton_paket) };
        // Vibration in PS5-Spielen kommt als Tonsignal, nicht als RUMBLE-Ereignis
        session.haptics_sink = c::ChiakiAudioSink { user, header_cb: None, frame_cb: Some(haptik_paket) };

        let err = unsafe { c::chiaki_session_start(&mut *session) };
        if err != c::CHIAKI_ERR_SUCCESS {
            unsafe { c::chiaki_session_fini(&mut *session) };
            return Err(format!("Sitzung starten fehlgeschlagen: {}", fehler(err)));
        }
        Ok(Sitzung { session, zaehler, _host: host, beendet: false })
    }

    /// Ping beim Verbindungsaufbau (µs) und aktueller Paketverlust (0..1) laut Staukontrolle von libchiaki.
    pub fn messwerte(&self) -> (u64, f64) {
        // rtt_us steht nach dem Verbindungsaufbau fest; packet_loss schreibt der Staukontroll-Thread laufend
        // (ein double, nur gelesen) → flüchtig lesen
        unsafe {
            (
                std::ptr::read_volatile(&self.session.rtt_us),
                std::ptr::read_volatile(&self.session.stream_connection.congestion_control.packet_loss),
            )
        }
    }

    /// Controller-Zustand an die PS5 senden.
    pub fn controller_senden(&mut self, zustand: &mut c::ChiakiControllerState) {
        unsafe { c::chiaki_session_set_controller_state(&mut *self.session, zustand) };
    }

    /// Antwort auf eine PIN-Anfrage der PS5 (aus dem Hauptthread aufrufen, nicht aus einem Callback).
    pub fn pin_senden(&mut self, pin: &str) -> Result<(), String> {
        let err = unsafe { c::chiaki_session_set_login_pin(&mut *self.session, pin.as_ptr(), pin.len()) };
        if err != c::CHIAKI_ERR_SUCCESS {
            return Err(format!("PIN senden fehlgeschlagen: {}", fehler(err)));
        }
        Ok(())
    }

    pub fn beenden(&mut self) {
        if self.beendet {
            return;
        }
        self.beendet = true;
        unsafe {
            c::chiaki_session_stop(&mut *self.session);
            c::chiaki_session_join(&mut *self.session);
            c::chiaki_session_fini(&mut *self.session);
        }
        self.zaehler.schlange.lock().unwrap().clear();
        if let Some(mut f) = self.zaehler.aufnahme.lock().unwrap().take() {
            let _ = f.flush();
        }
    }
}

impl Drop for Sitzung {
    fn drop(&mut self) {
        self.beenden();
    }
}

fn zaehler<'a>(user: *mut c_void) -> &'a Zaehler {
    unsafe { &*(user as *const Zaehler) }
}

unsafe extern "C" fn ereignis(ev: *mut c::ChiakiEvent, user: *mut c_void) {
    let ev = unsafe { &*ev };
    let z = zaehler(user);
    match ev.type_ {
        c::CHIAKI_EVENT_CONNECTED => z.verbunden.store(true, Relaxed),
        c::CHIAKI_EVENT_QUIT => {
            let quit = unsafe { ev.__bindgen_anon_1.quit };
            let grund = unsafe { CStr::from_ptr(c::chiaki_quit_reason_string(quit.reason)) }.to_string_lossy();
            let text = if quit.reason_str.is_null() {
                grund.into_owned()
            } else {
                format!("{grund}: {}", unsafe { CStr::from_ptr(quit.reason_str) }.to_string_lossy())
            };
            if quit.reason == c::CHIAKI_QUIT_REASON_SESSION_REQUEST_RP_IN_USE {
                z.belegt.store(true, Relaxed);
            }
            *z.ende.lock().unwrap() = Some(text);
        }
        c::CHIAKI_EVENT_TRIGGER_EFFECTS => {
            let t = unsafe { ev.__bindgen_anon_1.trigger_effects };
            let mut e = z.effekte.lock().unwrap();
            if e.ps5_trigger != Stufe::Aus {
                e.trigger = Some((t.type_left, t.left, t.type_right, t.right));
            }
        }
        c::CHIAKI_EVENT_RUMBLE => {
            let r = unsafe { ev.__bindgen_anon_1.rumble };
            let mut e = z.effekte.lock().unwrap();
            if e.ps5_vibration != Stufe::Aus {
                e.rumble = Some((r.left, r.right));
            }
        }
        c::CHIAKI_EVENT_TRIGGER_INTENSITY | c::CHIAKI_EVENT_HAPTIC_INTENSITY => {
            let stufe = Stufe::von_ps5(unsafe { ev.__bindgen_anon_1.intensity } as u32);
            let mut e = z.effekte.lock().unwrap();
            if ev.type_ == c::CHIAKI_EVENT_TRIGGER_INTENSITY {
                e.ps5_trigger = stufe;
            } else {
                e.ps5_vibration = stufe;
            }
        }
        c::CHIAKI_EVENT_LOGIN_PIN_REQUEST => {
            let falsch = unsafe { ev.__bindgen_anon_1.login_pin_request.pin_incorrect };
            z.pin_anfrage.store(if falsch { 2 } else { 1 }, Relaxed);
        }
        _ => {}
    }
}

unsafe extern "C" fn bilddaten(
    buf: *mut u8,
    len: usize,
    verloren: i32,
    wiederhergestellt: bool,
    user: *mut c_void,
) -> bool {
    let z = zaehler(user);
    let beginn = std::time::Instant::now();
    let ergebnis = bilddaten_innen(z, buf, len, verloren, wiederhergestellt);
    let us = beginn.elapsed().as_micros() as u64;
    z.rueckruf_us_summe.fetch_add(us, Relaxed);
    z.rueckruf_us_max.fetch_max(us, Relaxed);
    if us > 5_000 {
        z.rueckruf_ueber_5ms.fetch_add(1, Relaxed);
    }
    if us > 20_000 {
        z.rueckruf_ueber_20ms.fetch_add(1, Relaxed);
    }
    ergebnis
}

fn bilddaten_innen(z: &Zaehler, buf: *mut u8, len: usize, verloren: i32, wiederhergestellt: bool) -> bool {
    z.ankunft.lock().unwrap().push((std::time::Instant::now(), len));
    z.bilder.fetch_add(1, Relaxed);
    z.bytes.fetch_add(len as u64, Relaxed);
    if verloren > 0 {
        z.verloren.fetch_add(verloren as u64, Relaxed);
    }
    if wiederhergestellt {
        z.wiederhergestellt.fetch_add(1, Relaxed);
    }
    if let Some(f) = z.aufnahme.lock().unwrap().as_mut() {
        let daten = unsafe { std::slice::from_raw_parts(buf, len) };
        let _ = f.write_all(daten);
    }
    let dekoder = z.dekoder.load(Relaxed);
    if !dekoder.is_null() {
        let ok = unsafe { c::chiaki_ffmpeg_decoder_video_sample_cb(buf, len, verloren, wiederhergestellt, dekoder as *mut c_void) };
        // sofort abholen, damit der Dekoder nie voll läuft und nichts wegwirft
        if let Some(bild) = Dekoder::bild_holen(dekoder) {
            let mut schlange = z.schlange.lock().unwrap();
            schlange.push_back(bild);
            while schlange.len() > z.puffer.load(Relaxed) + SCHLANGE_REST {
                schlange.pop_front();
                z.zu_alt.fetch_add(1, Relaxed);
            }
            drop(schlange);
            bild_melden();
        }
        return ok;
    }
    true
}

/// Netz-Thread: ein Haptik-Paket (Rohdaten, nicht kodiert) → Stärke in die Warteschlange
unsafe extern "C" fn haptik_paket(buf: *mut u8, len: usize, user: *mut c_void) {
    let z = zaehler(user);
    z.haptik_pakete.fetch_add(1, Relaxed);
    if buf.is_null() || len == 0 {
        return;
    }
    let staerke = haptik_staerke(unsafe { std::slice::from_raw_parts(buf, len) });
    if staerke > 0 {
        z.haptik_spuerbar.fetch_add(1, Relaxed);
    }
    let mut e = z.effekte.lock().unwrap();
    if e.ps5_vibration == Stufe::Aus {
        return; // Vibration in den PS5-Einstellungen aus
    }
    if e.haptik.len() >= HAPTIK_PUFFER {
        e.haptik.pop_front();
    }
    e.haptik.push_back(staerke);
}

unsafe extern "C" fn ton_kopf(kopf: *mut c::ChiakiAudioHeader, user: *mut c_void) {
    let k = unsafe { &*kopf };
    let z = zaehler(user);
    *z.ton_format.lock().unwrap() =
        Some(format!("{} Kanäle, {} Hz, {} Bit, Rahmen {}", k.channels, k.rate, k.bits, k.frame_size));
    if let Some(TonWeiter(s)) = z.ton_weiter {
        if let Some(f) = s.header_cb {
            unsafe { f(kopf, s.user) };
        }
    }
}

unsafe extern "C" fn ton_paket(buf: *mut u8, len: usize, user: *mut c_void) {
    let z = zaehler(user);
    z.ton_pakete.fetch_add(1, Relaxed);
    if let Some(TonWeiter(s)) = z.ton_weiter {
        if let Some(f) = s.frame_cb {
            unsafe { f(buf, len, s.user) };
        }
    }
}

#[cfg(test)]
mod haptik_tests {
    use super::haptik_staerke;

    fn pcm(links: i16, rechts: i16, n: usize) -> Vec<u8> {
        (0..n).flat_map(|_| [links.to_le_bytes(), rechts.to_le_bytes()].concat()).collect()
    }

    #[test]
    fn stille_und_rauschen_ergeben_null() {
        assert_eq!(haptik_staerke(&pcm(0, 0, 30)), 0);
        assert_eq!(haptik_staerke(&pcm(50, -50, 30)), 0); // ×2 = 100 → noch Rauschen
        assert_eq!(haptik_staerke(&[]), 0);
    }

    #[test]
    fn staerke_wie_chiaki_ng() {
        // mittlerer Betrag ×2, die stärkere Seite zählt, kein Anheben kleiner Werte
        assert_eq!(haptik_staerke(&pcm(60, 0, 30)), 120);
        assert_eq!(haptik_staerke(&pcm(1000, -3000, 30)), 6000);
        assert_eq!(haptik_staerke(&pcm(i16::MIN, 0, 30)), u16::MAX);
        // Vorzeichen egal: abwechselnd ±2000 → Betrag 2000 → 4000
        let mut wechsel = pcm(2000, 0, 15);
        wechsel.extend(pcm(-2000, 0, 15));
        assert_eq!(haptik_staerke(&wechsel), 4000);
    }
}
