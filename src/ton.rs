//! Ton: Opus (libchiaki) → SDL3-Audiostream. Kleiner Puffer, damit der Ton nicht hinterherläuft.

use crate::ps5::Log;
use chiaki_sys as c;
use sdl3_sys::everything::*;
use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering::Relaxed};

/// Liegt mehr Ton im Puffer, wird das neue Paket übersprungen (baut Verzögerung langsam ab).
const PUFFER_ZIEL_MS: u32 = 40;
/// Liegt mehr Ton im Puffer (z. B. nach Netzaussetzer), wird der Puffer ganz geleert.
const PUFFER_MAX_MS: u32 = 100;

#[derive(Default)]
pub struct TonStatistik {
    pub pakete: AtomicU64,
    pub puffer_summe_ms: AtomicU64,
    pub puffer_max_ms: AtomicU32,
    pub geleert: AtomicU64,
    pub uebersprungen: AtomicU64,
    pub leer_angekommen: AtomicU64,
}

struct Innen {
    stream: AtomicPtr<SDL_AudioStream>,
    bytes_pro_ms: AtomicU32,
    kanaele: AtomicU32,
    stat: TonStatistik,
}

pub struct Ton {
    opus: Box<c::ChiakiOpusDecoder>,
    innen: Box<Innen>,
}

unsafe extern "C" fn einstellungen(kanaele: u32, rate: u32, user: *mut c_void) {
    let innen = unsafe { &*(user as *const Innen) };
    if !innen.stream.load(Relaxed).is_null() {
        return;
    }
    let spec = SDL_AudioSpec { format: SDL_AUDIO_S16, channels: kanaele as i32, freq: rate as i32 };
    let stream = unsafe { SDL_OpenAudioDeviceStream(SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK, &spec, None, std::ptr::null_mut()) };
    if stream.is_null() {
        let f = unsafe { std::ffi::CStr::from_ptr(SDL_GetError()) }.to_string_lossy();
        eprintln!("Tonausgabe konnte nicht geöffnet werden: {f}");
        return;
    }
    unsafe { SDL_ResumeAudioStreamDevice(stream) };
    innen.kanaele.store(kanaele, Relaxed);
    innen.bytes_pro_ms.store(rate * kanaele * 2 / 1000, Relaxed);
    innen.stream.store(stream, Relaxed);
}

unsafe extern "C" fn samples(buf: *mut i16, anzahl: usize, user: *mut c_void) {
    let innen = unsafe { &*(user as *const Innen) };
    let stream = innen.stream.load(Relaxed);
    let bpm = innen.bytes_pro_ms.load(Relaxed);
    if stream.is_null() || bpm == 0 {
        return;
    }
    let s = &innen.stat;
    s.pakete.fetch_add(1, Relaxed);
    let gepuffert_ms = unsafe { SDL_GetAudioStreamQueued(stream) }.max(0) as u32 / bpm;
    if gepuffert_ms == 0 {
        s.leer_angekommen.fetch_add(1, Relaxed); // Puffer war leer → es gab eine Lücke im Ton
    }
    s.puffer_summe_ms.fetch_add(gepuffert_ms as u64, Relaxed);
    s.puffer_max_ms.fetch_max(gepuffert_ms, Relaxed);
    // Bytes = Samples je Kanal × Kanäle × 2 Byte
    let bytes = (anzahl * innen.kanaele.load(Relaxed) as usize * 2) as i32;
    if gepuffert_ms > PUFFER_MAX_MS {
        unsafe { SDL_ClearAudioStream(stream) };
        s.geleert.fetch_add(1, Relaxed);
    } else if gepuffert_ms > PUFFER_ZIEL_MS {
        s.uebersprungen.fetch_add(1, Relaxed);
        return;
    }
    unsafe { SDL_PutAudioStreamData(stream, buf as *const c_void, bytes) };
}

impl Ton {
    /// Nach Anzeige::neu aufrufen (SDL ist dann gestartet), vor ihr freigeben.
    pub fn neu(log: &mut Log) -> Result<Self, String> {
        unsafe {
            // 480 Samples = 10 ms bei 48 kHz, so groß sind auch die Opus-Pakete der PS5
            SDL_SetHint(SDL_HINT_AUDIO_DEVICE_SAMPLE_FRAMES, c"480".as_ptr());
            // SDL 3.4 verklemmt sich mit seiner PipeWire-Anbindung, wenn sich das Standard-Tongerät ändert
            // (z. B. Kopfhörer eingesteckt): Ton und Hauptthread hängen. Mit der PulseAudio-Anbindung
            // (läuft über pipewire-pulse) tritt das nicht auf → bevorzugen, sonst Standard.
            SDL_SetHint(SDL_HINT_AUDIO_DRIVER, c"pulseaudio".as_ptr());
            if !SDL_InitSubSystem(SDL_INIT_AUDIO) {
                SDL_ResetHint(SDL_HINT_AUDIO_DRIVER);
                if !SDL_InitSubSystem(SDL_INIT_AUDIO) {
                    return Err("SDL-Audio konnte nicht gestartet werden".into());
                }
            }
            let t = SDL_GetCurrentAudioDriver();
            let treiber = if t.is_null() { "?".into() } else { std::ffi::CStr::from_ptr(t).to_string_lossy().into_owned() };
            println!("Tonausgabe über SDL-Treiber: {treiber}");
        }
        let innen = Box::new(Innen {
            stream: AtomicPtr::new(std::ptr::null_mut()),
            bytes_pro_ms: AtomicU32::new(0),
            kanaele: AtomicU32::new(0),
            stat: TonStatistik::default(),
        });
        let mut opus: Box<c::ChiakiOpusDecoder> = unsafe { Box::new_zeroed().assume_init() };
        unsafe { c::chiaki_opus_decoder_init(&mut *opus, log.ptr()) };
        // entspricht chiaki_opus_decoder_set_cb (static inline)
        opus.settings_cb = Some(einstellungen);
        opus.frame_cb = Some(samples);
        opus.cb_user = &*innen as *const Innen as *mut c_void;
        Ok(Ton { opus, innen })
    }

    /// Senke für die Sitzung: nimmt Opus-Pakete entgegen.
    pub fn senke(&mut self) -> c::ChiakiAudioSink {
        let mut sink: c::ChiakiAudioSink = unsafe { std::mem::zeroed() };
        unsafe { c::chiaki_opus_decoder_get_sink(&mut *self.opus, &mut sink) };
        sink
    }

    pub fn statistik(&self) -> &TonStatistik {
        &self.innen.stat
    }
}

impl Drop for Ton {
    fn drop(&mut self) {
        let stream = self.innen.stream.swap(std::ptr::null_mut(), Relaxed);
        unsafe {
            if !stream.is_null() {
                SDL_DestroyAudioStream(stream);
            }
            c::chiaki_opus_decoder_fini(&mut *self.opus);
        }
    }
}
