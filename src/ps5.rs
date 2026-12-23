//! PS5 abfragen (Status) und aufwecken – sichere Hülle um die Discovery-Funktionen von libchiaki.

use chiaki_sys as c;
use std::ffi::{CStr, CString, c_char, c_void};
use std::net::Ipv4Addr;
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zustand {
    An,
    Ruhemodus,
    Unbekannt,
}

#[derive(Debug, Clone)]
pub struct Status {
    pub zustand: Zustand,
    pub name: String,
    pub systemversion: String,
    pub laufendes_spiel: Option<String>,
}

/// libchiaki-Log, das Warnungen und Fehler auf stderr schreibt. Muss so lange leben wie alles, was es nutzt.
pub struct Log(Box<c::ChiakiLog>);

impl Log {
    pub fn neu(ausfuehrlich: bool) -> Self {
        let mut log: Box<c::ChiakiLog> = Box::default();
        let maske = if ausfuehrlich {
            c::CHIAKI_LOG_ALL
        } else {
            (c::CHIAKI_LOG_ERROR | c::CHIAKI_LOG_WARNING) as u32
        };
        unsafe { c::chiaki_log_init(&mut *log, maske, Some(log_ausgabe), std::ptr::null_mut()) };
        Log(log)
    }
    pub fn ptr(&mut self) -> *mut c::ChiakiLog {
        &mut *self.0
    }
}

/// Höchstens so viele libchiaki-Meldungen je Minute ausgeben. Ohne Netz meldet libchiaki sonst rund 12 Fehler
/// je Sekunde und verdrängt damit alles andere aus dem Systemprotokoll.
const MELDUNGEN_JE_MINUTE: u32 = 30;

#[derive(Default)]
struct Drossel {
    beginn: Option<Instant>,
    anzahl: u32,
}

impl Drossel {
    /// (ausgeben?, Zahl der in der vorigen Minute unterdrückten Meldungen)
    fn zulassen(&mut self, jetzt: Instant) -> (bool, u32) {
        let mut unterdrueckt = 0;
        if self.beginn.is_none_or(|b| jetzt.duration_since(b) >= Duration::from_secs(60)) {
            unterdrueckt = self.anzahl.saturating_sub(MELDUNGEN_JE_MINUTE);
            *self = Drossel { beginn: Some(jetzt), anzahl: 0 };
        }
        self.anzahl = self.anzahl.saturating_add(1);
        (self.anzahl <= MELDUNGEN_JE_MINUTE, unterdrueckt)
    }
}

static DROSSEL: Mutex<Drossel> = Mutex::new(Drossel { beginn: None, anzahl: 0 });

unsafe extern "C" fn log_ausgabe(stufe: c::ChiakiLogLevel, text: *const c_char, _user: *mut c_void) {
    let text = unsafe { CStr::from_ptr(text) }.to_string_lossy();
    let zeichen = unsafe { c::chiaki_log_level_char(stufe) } as u8 as char;
    // nur Warnungen und Fehler drosseln; das ausführliche Protokoll ist ausdrücklich gewünscht
    if stufe == c::CHIAKI_LOG_ERROR || stufe == c::CHIAKI_LOG_WARNING {
        let (ausgeben, unterdrueckt) =
            DROSSEL.lock().unwrap_or_else(|e| e.into_inner()).zulassen(Instant::now());
        if unterdrueckt > 0 {
            eprintln!("[chiaki] {unterdrueckt} weitere Meldungen in der letzten Minute unterdrückt");
        }
        if !ausgeben {
            return;
        }
    }
    eprintln!("[chiaki {zeichen}] {text}");
}

pub fn fehler(code: c::ChiakiErrorCode) -> String {
    unsafe { CStr::from_ptr(c::chiaki_error_string(code)) }.to_string_lossy().into_owned()
}

fn text(p: *const c_char) -> String {
    if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() }
}

unsafe extern "C" fn antwort_erhalten(host: *mut c::ChiakiDiscoveryHost, user: *mut c_void) {
    let host = unsafe { &*host };
    let sender = unsafe { &*(user as *const mpsc::Sender<Status>) };
    let zustand = match host.state {
        c::CHIAKI_DISCOVERY_HOST_STATE_READY => Zustand::An,
        c::CHIAKI_DISCOVERY_HOST_STATE_STANDBY => Zustand::Ruhemodus,
        _ => Zustand::Unbekannt,
    };
    let spiel = text(host.running_app_name);
    let _ = sender.send(Status {
        zustand,
        name: text(host.host_name),
        systemversion: text(host.system_version),
        laufendes_spiel: (!spiel.is_empty()).then_some(spiel),
    });
}

/// Fragt die PS5 direkt an ihrer Adresse ab (kein Broadcast). `None`: keine Antwort (aus oder nicht erreichbar).
pub fn status(log: &mut Log, adresse: Ipv4Addr, wartezeit: Duration) -> Result<Option<Status>, String> {
    let (sender, empfaenger) = mpsc::channel::<Status>();
    let sender = Box::new(sender);
    let mut discovery: Box<c::ChiakiDiscovery> = Box::default();
    let mut thread: Box<c::ChiakiDiscoveryThread> = Box::default();

    let err = unsafe { c::chiaki_discovery_init(&mut *discovery, log.ptr(), libc::AF_INET as c::sa_family_t) };
    if err != c::CHIAKI_ERR_SUCCESS {
        return Err(format!("Discovery-Start fehlgeschlagen: {}", fehler(err)));
    }
    let user = &*sender as *const mpsc::Sender<Status> as *mut c_void;
    let err = unsafe {
        c::chiaki_discovery_thread_start_oneshot(&mut *thread, &mut *discovery, Some(antwort_erhalten), user)
    };
    if err != c::CHIAKI_ERR_SUCCESS {
        unsafe { c::chiaki_discovery_fini(&mut *discovery) };
        return Err(format!("Discovery-Thread fehlgeschlagen: {}", fehler(err)));
    }

    let ziel = libc::sockaddr_in {
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: (c::CHIAKI_DISCOVERY_PORT_PS5 as u16).to_be(),
        sin_addr: libc::in_addr { s_addr: u32::from(adresse).to_be() },
        sin_zero: [0; 8],
    };
    let mut paket = c::ChiakiDiscoveryPacket {
        cmd: c::CHIAKI_DISCOVERY_CMD_SRCH,
        protocol_version: c::CHIAKI_DISCOVERY_PROTOCOL_VERSION_PS5.as_ptr() as *mut c_char,
        user_credential: 0,
    };
    // Die PS5 antwortet nicht immer auf das erste Paket: bis zu dreimal fragen.
    let versuche = 3;
    let mut ergebnis = None;
    for _ in 0..versuche {
        let err = unsafe {
            c::chiaki_discovery_send(
                &mut *discovery,
                &mut paket,
                &ziel as *const libc::sockaddr_in as *mut c::sockaddr,
                std::mem::size_of::<libc::sockaddr_in>(),
            )
        };
        if err != c::CHIAKI_ERR_SUCCESS {
            ergebnis = Some(Err(format!("Senden fehlgeschlagen: {}", fehler(err))));
            break;
        }
        if let Ok(status) = empfaenger.recv_timeout(wartezeit / versuche) {
            ergebnis = Some(Ok(Some(status)));
            break;
        }
    }

    unsafe {
        c::chiaki_discovery_thread_stop(&mut *thread);
        c::chiaki_discovery_fini(&mut *discovery);
    }
    drop(sender); // erst nach dem Beenden des Threads freigeben
    ergebnis.unwrap_or(Ok(None))
}

/// Schickt das Aufweck-Paket an die PS5.
pub fn wecken(log: &mut Log, adresse: Ipv4Addr, kennung: u64) -> Result<(), String> {
    let host = CString::new(adresse.to_string()).unwrap();
    let err = unsafe { c::chiaki_discovery_wakeup(log.ptr(), std::ptr::null_mut(), host.as_ptr(), kennung, true) };
    if err != c::CHIAKI_ERR_SUCCESS {
        return Err(format!("Aufwecken fehlgeschlagen: {}", fehler(err)));
    }
    Ok(())
}

// ---------- Registrieren („Gerät verknüpfen“) ----------

type RegistErgebnis = Result<crate::config::Konsole, String>;

unsafe extern "C" fn regist_ereignis(ereignis: *mut c::ChiakiRegistEvent, user: *mut c_void) {
    let ereignis = unsafe { &*ereignis };
    let sender = unsafe { &*(user as *const mpsc::Sender<RegistErgebnis>) };
    let ergebnis = match ereignis.type_ {
        c::CHIAKI_REGIST_EVENT_TYPE_FINISHED_SUCCESS if !ereignis.registered_host.is_null() => {
            let h = unsafe { &*ereignis.registered_host };
            let name_bytes: Vec<u8> = h.server_nickname.iter().take_while(|&&b| b != 0).map(|&b| b as u8).collect();
            let name = String::from_utf8_lossy(&name_bytes).into_owned();
            Ok(crate::config::Konsole {
                name: if name.is_empty() { "PS5".into() } else { name },
                adresse: String::new(),
                ziel: h.target as i32,
                regist_key: h.rp_regist_key.iter().map(|&b| b as u8).collect(),
                rp_key: h.rp_key.to_vec(),
                rp_key_type: h.rp_key_type as i32,
                server_mac: h.server_mac.to_vec(),
                eigene: true,
            })
        }
        c::CHIAKI_REGIST_EVENT_TYPE_FINISHED_CANCELED => Err(crate::spiel::ABGEBROCHEN.into()),
        _ => Err("Registrierung fehlgeschlagen. Ist der Code noch gültig (er läuft nach etwa 5 Minuten ab) und \
                  stimmen Adresse und PSN-Konto-ID?"
            .into()),
    };
    let _ = sender.send(ergebnis);
}

/// Registriert Fernspiel bei der PS5 mit dem 8-stelligen Code aus „Remote Play → Gerät verknüpfen“.
/// Die PS5 muss eingeschaltet sein. `abgebrochen` wird zwischendurch gefragt.
pub fn registrieren(
    log: &mut Log,
    adresse: Ipv4Addr,
    psn_konto: [u8; 8],
    code: u32,
    abgebrochen: &dyn Fn() -> bool,
) -> RegistErgebnis {
    let host = CString::new(adresse.to_string()).expect("IPv4-Text ohne Nullbyte");
    let mut info: c::ChiakiRegistInfo = unsafe { std::mem::zeroed() };
    info.target = c::CHIAKI_TARGET_PS5_1;
    info.host = host.as_ptr();
    info.broadcast = false;
    info.psn_online_id = std::ptr::null();
    info.psn_account_id = psn_konto;
    info.pin = code;
    info.console_pin = 0; // Anmelde-PIN bleibt in ~/.config/fernspiel/pin
    info.holepunch_info = std::ptr::null_mut();
    info.rudp = std::ptr::null_mut();

    let (sender, empfaenger) = mpsc::channel::<RegistErgebnis>();
    let sender = Box::new(sender);
    // libchiaki behält den Zeiger auf das Regist-Objekt (Thread) → fester Platz im Speicher
    let mut regist: Box<c::ChiakiRegist> = Box::new(unsafe { std::mem::zeroed() });
    let fehlercode = unsafe {
        c::chiaki_regist_start(
            &mut *regist,
            log.ptr(),
            &info,
            Some(regist_ereignis),
            &*sender as *const mpsc::Sender<RegistErgebnis> as *mut c_void,
        )
    };
    if fehlercode != c::CHIAKI_ERR_SUCCESS {
        return Err(format!("Registrierung nicht gestartet: {}", fehler(fehlercode)));
    }
    let mut gestoppt = false;
    // libchiaki meldet immer genau ein Ende (Erfolg, Fehler oder abgebrochen); eigene Zeitgrenzen hat es selbst
    let ergebnis = loop {
        match empfaenger.recv_timeout(Duration::from_millis(100)) {
            Ok(e) => break e,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !gestoppt && abgebrochen() {
                    unsafe { c::chiaki_regist_stop(&mut *regist) };
                    gestoppt = true;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break Err("Registrierung ohne Ergebnis beendet".into()),
        }
    };
    // wartet auf das Ende des Threads; erst danach dürfen Sender, Info und Host freigegeben werden
    unsafe { c::chiaki_regist_fini(&mut *regist) };
    drop(sender);
    drop(host);
    ergebnis
}

#[cfg(test)]
mod drossel_tests {
    use super::*;

    #[test]
    fn drossel_begrenzt_und_meldet_den_rest() {
        let t0 = Instant::now();
        let mut d = Drossel::default();
        let durch = (0..100).filter(|_| d.zulassen(t0).0).count();
        assert_eq!(durch, MELDUNGEN_JE_MINUTE as usize);
        assert_eq!(d.zulassen(t0 + Duration::from_secs(60)), (true, 100 - MELDUNGEN_JE_MINUTE));
        assert_eq!(d.zulassen(t0 + Duration::from_secs(61)), (true, 0));
    }
}
