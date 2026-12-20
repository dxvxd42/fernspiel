//! PS5 abfragen (Status) und aufwecken – sichere Hülle um die Discovery-Funktionen von libchiaki.

use chiaki_sys as c;
use std::ffi::{CStr, CString, c_char, c_void};
use std::net::Ipv4Addr;
use std::sync::mpsc;
use std::time::Duration;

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

unsafe extern "C" fn log_ausgabe(stufe: c::ChiakiLogLevel, text: *const c_char, _user: *mut c_void) {
    let text = unsafe { CStr::from_ptr(text) }.to_string_lossy();
    let zeichen = unsafe { c::chiaki_log_level_char(stufe) } as u8 as char;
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
