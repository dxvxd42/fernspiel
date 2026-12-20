//! Video-Dekoder: FFmpeg über libchiaki, bevorzugt mit VAAPI (Grafikeinheit).

use crate::ps5::{Log, fehler};
use chiaki_sys as c;
use std::ffi::CString;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// SDL-Ereignisnummer, die gesendet wird, sobald ein neues Bild fertig ist (0 = keins).
pub static BILD_EREIGNIS: AtomicU32 = AtomicU32::new(0);

pub struct Dekoder {
    inner: Box<c::ChiakiFfmpegDecoder>,
    pub hardware: bool,
}

unsafe extern "C" fn nichts_tun(_d: *mut c::ChiakiFfmpegDecoder, _user: *mut std::ffi::c_void) {}

/// Weckt die Hauptschleife (aus jedem Thread aufrufbar).
pub fn bild_melden() {
    let nr = BILD_EREIGNIS.load(Relaxed);
    if nr != 0 {
        let mut ev: sdl3_sys::events::SDL_Event = unsafe { std::mem::zeroed() };
        ev.r#type = nr;
        unsafe { sdl3_sys::events::SDL_PushEvent(&mut ev) };
    }
}

impl Dekoder {
    pub fn neu(log: &mut Log, h265: bool, fps: u32) -> Result<Self, String> {
        let codec = if h265 { c::CHIAKI_CODEC_H265 } else { c::CHIAKI_CODEC_H264 };
        let vaapi = CString::new("vaapi").unwrap();
        for hw in [Some(&vaapi), None] {
            let mut inner: Box<c::ChiakiFfmpegDecoder> = unsafe { Box::new_zeroed().assume_init() };
            let err = unsafe {
                c::chiaki_ffmpeg_decoder_init(
                    &mut *inner,
                    log.ptr(),
                    codec,
                    fps,
                    hw.map_or(std::ptr::null(), |s| s.as_ptr()),
                    std::ptr::null_mut(),
                    // libchiaki ruft diesen Rückruf ohne Nullprüfung auf → leere Funktion statt None.
        // Gemeldet wird erst, wenn das Bild in der Warteschlange liegt (siehe sitzung.rs).
        Some(nichts_tun),
                    std::ptr::null_mut(),
                )
            };
            if err == c::CHIAKI_ERR_SUCCESS {
                return Ok(Dekoder { inner, hardware: hw.is_some() });
            }
            eprintln!(
                "Dekoder {} nicht möglich: {}",
                if hw.is_some() { "VAAPI" } else { "Software" },
                fehler(err)
            );
        }
        Err("kein Video-Dekoder verfügbar".into())
    }

    pub fn ptr(&mut self) -> *mut c::ChiakiFfmpegDecoder {
        &mut *self.inner
    }

    /// Fertiges Bild abholen. Aus dem Netz-Thread direkt nach dem Dekodieren aufrufen.
    pub fn bild_holen(dekoder: *mut c::ChiakiFfmpegDecoder) -> Option<Bild> {
        let mut verloren = 0;
        let f = unsafe { c::chiaki_ffmpeg_decoder_pull_frame(dekoder, &mut verloren) };
        (!f.frame.is_null()).then_some(Bild(f.frame))
    }
}

impl Drop for Dekoder {
    fn drop(&mut self) {
        unsafe { c::chiaki_ffmpeg_decoder_fini(&mut *self.inner) };
    }
}

/// Besitzendes AVFrame.
pub struct Bild(pub *mut c::AVFrame);

// Ein AVFrame darf zwischen Threads weitergereicht werden (Referenzzählung in FFmpeg ist threadsicher).
unsafe impl Send for Bild {}

impl Drop for Bild {
    fn drop(&mut self) {
        unsafe { c::av_frame_free(&mut self.0) };
    }
}
