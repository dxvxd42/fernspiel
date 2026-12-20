//! Fenster und Bildausgabe: SDL3-Fenster mit OpenGL ES 3.
//!
//! Schneller Weg (ohne Kopie): VAAPI-Fläche → DRM-PRIME (DMA-BUF) → EGL-Bilder → GL-Texturen.
//! Ersatzweg: VAAPI-Fläche in den Arbeitsspeicher kopieren und als Textur hochladen.
//! Farbumrechnung im eigenen Shader: BT.709, begrenzter Wertebereich (so sendet die PS5 SDR).

use crate::dekoder::Bild;
use chiaki_sys as c;
use glow::HasContext;
use sdl3_sys::everything::*;
use std::ffi::{CStr, CString, c_void};

type EglImage = *mut c_void;
// eglCreateImageKHR nimmt EGLint (32 Bit), nicht EGLAttrib wie eglCreateImage aus EGL 1.5
type EglCreateImage = unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut c_void, *const i32) -> EglImage;
type EglGetError = unsafe extern "C" fn() -> i32;
type EglDestroyImage = unsafe extern "C" fn(*mut c_void, EglImage) -> u32;
type GlImageTarget = unsafe extern "C" fn(u32, EglImage);

// EGL-Konstanten (EGL_EXT_image_dma_buf_import[_modifiers])
const EGL_LINUX_DMA_BUF_EXT: u32 = 0x3270;
const EGL_WIDTH: i32 = 0x3057;
const EGL_HEIGHT: i32 = 0x3056;
const EGL_LINUX_DRM_FOURCC_EXT: i32 = 0x3271;
const EGL_DMA_BUF_PLANE0_FD_EXT: i32 = 0x3272;
const EGL_DMA_BUF_PLANE0_OFFSET_EXT: i32 = 0x3273;
const EGL_DMA_BUF_PLANE0_PITCH_EXT: i32 = 0x3274;
const EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT: i32 = 0x3443;
const EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT: i32 = 0x3444;
const EGL_NONE: i32 = 0x3038;
const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

const fn fourcc(s: &[u8; 4]) -> u32 {
    s[0] as u32 | (s[1] as u32) << 8 | (s[2] as u32) << 16 | (s[3] as u32) << 24
}
const DRM_FORMAT_R8: u32 = fourcc(b"R8  ");
const DRM_FORMAT_GR88: u32 = fourcc(b"GR88");

const VERTEX: &str = r#"#version 300 es
out vec2 uv;
void main() {
    // Ein Dreieck, das den Bildbereich abdeckt: Ecken bei p = (0,0), (2,0), (0,2),
    // also weit über den Rand hinaus. Der sichtbare Bereich ist p = 0..1, deshalb
    // gilt uv = p (nicht p/2!), y gespiegelt, weil Bildzeile 0 oben liegt.
    vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    uv = vec2(p.x, 1.0 - p.y);
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}
"#;

const FRAGMENT: &str = r#"#version 300 es
precision mediump float;
in vec2 uv;
out vec4 farbe;
uniform sampler2D tex_y;
uniform sampler2D tex_uv;
void main() {
    float y = (texture(tex_y, uv).r - 16.0 / 255.0) * (255.0 / 219.0);
    vec2 c = (texture(tex_uv, uv).rg - 128.0 / 255.0) * (255.0 / 224.0);
    // BT.709
    vec3 rgb = vec3(
        y + 1.5748 * c.y,
        y - 0.1873 * c.x - 0.4681 * c.y,
        y + 1.8556 * c.x);
    farbe = vec4(clamp(rgb, 0.0, 1.0), 1.0);
}
"#;

// Infoanzeige: fertiges RGBA-Bild (vormultipliziert) 1:1 auf den Bildschirm
const FRAGMENT_INFO: &str = r#"#version 300 es
precision mediump float;
in vec2 uv;
out vec4 farbe;
uniform sampler2D tex;
void main() {
    farbe = texture(tex, uv);
}
"#;

/// Gerade angezeigtes Bild: muss leben, solange seine Texturen benutzt werden.
struct Aktuell {
    _bilder: Vec<Bild>,
    egl_bilder: Vec<EglImage>,
}

pub struct Anzeige {
    fenster: *mut SDL_Window,
    gl_kontext: SDL_GLContext,
    gl: glow::Context,
    programm: glow::Program,
    vao: glow::VertexArray,
    tex: [glow::Texture; 2],
    info_programm: glow::Program,
    info_tex: glow::Texture,
    /// Größe der Infoanzeige in Pixeln; None = ausgeblendet
    info_groesse: Option<(i32, i32)>,
    egl_display: *mut c_void,
    egl_create: Option<EglCreateImage>,
    egl_destroy: Option<EglDestroyImage>,
    image_target: Option<GlImageTarget>,
    aktuell: Option<Aktuell>,
    bildgroesse: (i32, i32),
    /// false, sobald der Weg ohne Kopie einmal gescheitert ist
    ohne_kopie: bool,
    pub vollbild: bool,
    /// Zeit für av_hwframe_map beim letzten Bild (enthält das Warten auf den Dekoder)
    pub abbilden: std::time::Duration,
    pub takt: &'static str,
}

fn sdl_fehler(was: &str) -> String {
    format!("{was}: {}", unsafe { CStr::from_ptr(SDL_GetError()) }.to_string_lossy())
}

unsafe fn gl_funktion(name: &str) -> *const c_void {
    let n = CString::new(name).unwrap();
    match unsafe { SDL_GL_GetProcAddress(n.as_ptr()) } {
        Some(f) => f as *const c_void,
        None => std::ptr::null(),
    }
}

unsafe fn egl_funktion(name: &str) -> *const c_void {
    let n = CString::new(name).unwrap();
    match unsafe { SDL_EGL_GetProcAddress(n.as_ptr()) } {
        Some(f) => f as *const c_void,
        None => std::ptr::null(),
    }
}

impl Anzeige {
    pub fn neu(titel: &str) -> Result<Self, String> {
        unsafe {
            // auch unter X11 EGL benutzen (nötig für den DMA-BUF-Import)
            SDL_SetHint(SDL_HINT_VIDEO_FORCE_EGL, c"1".as_ptr());
            // gleiche App-Kennung wie das Startfenster (Wayland app_id, passt zu fernspiel.desktop)
            SDL_SetHint(SDL_HINT_APP_ID, c"fernspiel".as_ptr());
            if !SDL_Init(SDL_INIT_VIDEO | SDL_INIT_EVENTS) {
                return Err(sdl_fehler("SDL-Start"));
            }
            SDL_GL_SetAttribute(SDL_GL_CONTEXT_PROFILE_MASK, SDL_GL_CONTEXT_PROFILE_ES.0 as i32);
            SDL_GL_SetAttribute(SDL_GL_CONTEXT_MAJOR_VERSION, 3);
            SDL_GL_SetAttribute(SDL_GL_CONTEXT_MINOR_VERSION, 0);
            SDL_GL_SetAttribute(SDL_GL_DOUBLEBUFFER, 1);

            let titel = CString::new(titel).unwrap();
            let fenster = SDL_CreateWindow(
                titel.as_ptr(),
                1280,
                720,
                SDL_WINDOW_OPENGL | SDL_WINDOW_RESIZABLE | SDL_WINDOW_HIGH_PIXEL_DENSITY,
            );
            if fenster.is_null() {
                return Err(sdl_fehler("Fenster"));
            }
            let gl_kontext = SDL_GL_CreateContext(fenster);
            if gl_kontext.is_null() {
                return Err(sdl_fehler("OpenGL-ES-Kontext"));
            }
            // VSync: Übergeben wartet, bis der Bildschirm das vorige Bild abgenommen hat
            SDL_GL_SetSwapInterval(1);
            let takt = "VSync";
            let gl = glow::Context::from_loader_function(|n| gl_funktion(n));

            let programm = programm_bauen(&gl, FRAGMENT)?;
            let info_programm = programm_bauen(&gl, FRAGMENT_INFO)?;
            let info_tex = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(info_tex));
            for (p, w) in [
                (glow::TEXTURE_MIN_FILTER, glow::NEAREST),
                (glow::TEXTURE_MAG_FILTER, glow::NEAREST),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, p, w as i32);
            }
            gl.use_program(Some(info_programm));
            gl.uniform_1_i32(gl.get_uniform_location(info_programm, "tex").as_ref(), 0);
            let vao = gl.create_vertex_array()?;
            let mut tex = Vec::new();
            for _ in 0..2 {
                let t = gl.create_texture()?;
                gl.bind_texture(glow::TEXTURE_2D, Some(t));
                for (p, w) in [
                    (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                    (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                    (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                    (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
                ] {
                    gl.tex_parameter_i32(glow::TEXTURE_2D, p, w as i32);
                }
                tex.push(t);
            }
            gl.use_program(Some(programm));
            gl.uniform_1_i32(gl.get_uniform_location(programm, "tex_y").as_ref(), 0);
            gl.uniform_1_i32(gl.get_uniform_location(programm, "tex_uv").as_ref(), 1);

            let egl_display = SDL_EGL_GetCurrentDisplay() as *mut c_void;
            let egl_create = egl_funktion("eglCreateImageKHR");
            let egl_destroy = egl_funktion("eglDestroyImageKHR");
            let image_target = gl_funktion("glEGLImageTargetTexture2DOES");
            let ohne_kopie =
                !egl_display.is_null() && !egl_create.is_null() && !egl_destroy.is_null() && !image_target.is_null();

            let nr = SDL_RegisterEvents(1);
            crate::dekoder::BILD_EREIGNIS.store(nr, std::sync::atomic::Ordering::Relaxed);

            Ok(Anzeige {
                fenster,
                gl_kontext,
                gl,
                programm,
                vao,
                tex: [tex[0], tex[1]],
                info_programm,
                info_tex,
                info_groesse: None,
                egl_display,
                egl_create: (!egl_create.is_null()).then(|| std::mem::transmute(egl_create)),
                egl_destroy: (!egl_destroy.is_null()).then(|| std::mem::transmute(egl_destroy)),
                image_target: (!image_target.is_null()).then(|| std::mem::transmute(image_target)),
                aktuell: None,
                bildgroesse: (0, 0),
                ohne_kopie,
                vollbild: false,
                abbilden: std::time::Duration::ZERO,
                takt,
            })
        }
    }

    /// Dauer eines Bildschirmtakts (aus der Bildwiederholrate, sonst 60 Hz).
    pub fn periode(&self) -> std::time::Duration {
        let hz = unsafe {
            let m = SDL_GetCurrentDisplayMode(SDL_GetDisplayForWindow(self.fenster));
            if m.is_null() { 0.0 } else { (*m).refresh_rate }
        };
        let hz = if hz > 20.0 { hz as f64 } else { 60.0 };
        std::time::Duration::from_secs_f64(1.0 / hz)
    }

    pub fn weg(&self) -> &'static str {
        if self.ohne_kopie { "ohne Kopie" } else { "mit Kopie" }
    }

    pub fn titel(&self, text: &str) {
        let t = CString::new(text).unwrap();
        unsafe { SDL_SetWindowTitle(self.fenster, t.as_ptr()) };
    }

    pub fn vollbild_umschalten(&mut self) {
        self.vollbild = !self.vollbild;
        unsafe {
            SDL_SetWindowFullscreen(self.fenster, self.vollbild);
            if self.vollbild { SDL_HideCursor() } else { SDL_ShowCursor() };
        }
    }

    /// Vergrößerung des Bildschirms (z. B. 1,25), für die Schriftgröße der Infoanzeige
    pub fn skalierung(&self) -> f32 {
        let s = unsafe { SDL_GetWindowDisplayScale(self.fenster) };
        if s > 0.0 { s } else { 1.0 }
    }

    /// Infoanzeige setzen (None = ausblenden). Wird beim nächsten `zeichnen` sichtbar.
    pub fn infos(&mut self, bild: Option<&crate::infos::Raster>) {
        let Some(b) = bild else {
            self.info_groesse = None;
            return;
        };
        unsafe {
            let gl = &self.gl;
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.info_tex));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                b.breite as i32,
                b.hoehe as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&b.rgba)),
            );
        }
        self.info_groesse = Some((b.breite as i32, b.hoehe as i32));
    }

    /// Übernimmt ein dekodiertes Bild in die Texturen.
    pub fn bild_laden(&mut self, bild: Bild) -> Result<(), String> {
        let ist_vaapi = unsafe { (*bild.0).format } == c::AV_PIX_FMT_VAAPI as i32;
        if ist_vaapi && self.ohne_kopie {
            match unsafe { self.laden_ohne_kopie(&bild) } {
                Ok((egl_bilder, drm)) => {
                    // Reihenfolge beim Freigeben: erst DRM-Abbild (schließt die DMA-BUFs), dann VAAPI-Fläche
                    self.ersetzen(Aktuell { _bilder: vec![drm, bild], egl_bilder });
                    return Ok(());
                }
                Err(e) => {
                    eprintln!("Weg ohne Kopie nicht möglich ({e}), weiter mit Kopie");
                    self.ohne_kopie = false;
                }
            }
        }
        unsafe { self.laden_mit_kopie(&bild, ist_vaapi)? };
        self.ersetzen(Aktuell { _bilder: Vec::new(), egl_bilder: Vec::new() });
        Ok(())
    }

    fn ersetzen(&mut self, neu: Aktuell) {
        if let Some(alt) = self.aktuell.replace(neu) {
            self.egl_freigeben(alt);
        }
    }

    fn egl_freigeben(&self, alt: Aktuell) {
        if let Some(destroy) = self.egl_destroy {
            for img in alt.egl_bilder {
                unsafe { destroy(self.egl_display, img) };
            }
        }
    }

    unsafe fn laden_ohne_kopie(&mut self, bild: &Bild) -> Result<(Vec<EglImage>, Bild), String> {
        unsafe {
            let drm = Bild(c::av_frame_alloc());
            (*drm.0).format = c::AV_PIX_FMT_DRM_PRIME as i32;
            let t = std::time::Instant::now();
            let r = c::av_hwframe_map(drm.0, bild.0, c::AV_HWFRAME_MAP_READ as i32);
            self.abbilden = t.elapsed();
            if r < 0 {
                return Err(format!("av_hwframe_map: Fehler {r}"));
            }
            let desk = &*((*drm.0).data[0] as *const c::AVDRMFrameDescriptor);
            let (w, h) = ((*bild.0).width as isize, (*bild.0).height as isize);

            // Ebenen der Reihe nach einsammeln: 1. Helligkeit (R8, volle Größe), 2. Farbe (GR88, halbe Größe)
            let mut ebenen = Vec::new();
            for l in &desk.layers[..desk.nb_layers as usize] {
                for p in &l.planes[..l.nb_planes as usize] {
                    ebenen.push(*p);
                }
            }
            if ebenen.len() != 2 {
                return Err(format!("{} Ebenen statt 2 (nur 8-Bit-NV12 unterstützt)", ebenen.len()));
            }
            let create = self.egl_create.unwrap();
            let target = self.image_target.unwrap();
            let mut egl_bilder = Vec::new();
            for (i, p) in ebenen.iter().enumerate() {
                let obj = &desk.objects[p.object_index as usize];
                let (format, bw, bh) = if i == 0 { (DRM_FORMAT_R8, w, h) } else { (DRM_FORMAT_GR88, w / 2, h / 2) };
                let mut attr: Vec<i32> = vec![
                    EGL_WIDTH, bw as i32,
                    EGL_HEIGHT, bh as i32,
                    EGL_LINUX_DRM_FOURCC_EXT, format as i32,
                    EGL_DMA_BUF_PLANE0_FD_EXT, obj.fd,
                    EGL_DMA_BUF_PLANE0_OFFSET_EXT, p.offset as i32,
                    EGL_DMA_BUF_PLANE0_PITCH_EXT, p.pitch as i32,
                ];
                if obj.format_modifier != DRM_FORMAT_MOD_INVALID {
                    attr.extend([
                        EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT, (obj.format_modifier & 0xffff_ffff) as u32 as i32,
                        EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT, (obj.format_modifier >> 32) as u32 as i32,
                    ]);
                }
                attr.push(EGL_NONE);
                let img = create(self.egl_display, std::ptr::null_mut(), EGL_LINUX_DMA_BUF_EXT, std::ptr::null_mut(), attr.as_ptr());
                if img.is_null() {
                    let code = {
                        let f = egl_funktion("eglGetError");
                        if f.is_null() { 0 } else { std::mem::transmute::<_, EglGetError>(f)() }
                    };
                    self.egl_freigeben(Aktuell { _bilder: Vec::new(), egl_bilder });
                    return Err(format!(
                        "eglCreateImage für Ebene {i} fehlgeschlagen (EGL-Fehler {code:#x}, Format {format:#x}, Modifier {:#x})",
                        obj.format_modifier
                    ));
                }
                self.gl.active_texture(glow::TEXTURE0 + i as u32);
                self.gl.bind_texture(glow::TEXTURE_2D, Some(self.tex[i]));
                target(glow::TEXTURE_2D, img);
                egl_bilder.push(img);
            }
            self.bildgroesse = (w as i32, h as i32);
            Ok((egl_bilder, drm))
        }
    }

    unsafe fn laden_mit_kopie(&mut self, bild: &Bild, ist_vaapi: bool) -> Result<(), String> {
        unsafe {
            let _kopie;
            let mut quelle = bild.0;
            if ist_vaapi {
                let sw = c::av_frame_alloc();
                _kopie = Bild(sw);
                if c::av_hwframe_transfer_data(sw, quelle, 0) < 0 {
                    return Err("VAAPI-Bild konnte nicht übertragen werden".into());
                }
                quelle = sw;
            }
            let f = &*quelle;
            if f.format != c::AV_PIX_FMT_NV12 as i32 {
                let name = c::av_get_pix_fmt_name(f.format);
                let name = if name.is_null() { "?".into() } else { CStr::from_ptr(name).to_string_lossy() };
                return Err(format!("Bildformat {name} wird noch nicht unterstützt"));
            }
            let gl = &self.gl;
            let neu = self.bildgroesse != (f.width, f.height) || self.aktuell.as_ref().is_some_and(|a| !a.egl_bilder.is_empty());
            for i in 0..2 {
                let (w, h, intern, format, bpp) = if i == 0 {
                    (f.width, f.height, glow::R8, glow::RED, 1)
                } else {
                    (f.width / 2, f.height / 2, glow::RG8, glow::RG, 2)
                };
                gl.active_texture(glow::TEXTURE0 + i as u32);
                gl.bind_texture(glow::TEXTURE_2D, Some(self.tex[i]));
                if neu {
                    gl.tex_image_2d(glow::TEXTURE_2D, 0, intern as i32, w, h, 0, format, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
                }
                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, f.linesize[i] / bpp);
                let daten = std::slice::from_raw_parts(f.data[i], (f.linesize[i] * h) as usize);
                gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, w, h, format, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(daten)));
                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
            }
            self.bildgroesse = (f.width, f.height);
        }
        Ok(())
    }

    /// Zeichnet das aktuelle Bild mit Rand (Seitenverhältnis bleibt) und zeigt es an (wartet auf den Bildschirmtakt).
    pub fn zeichnen(&mut self) {
        unsafe {
            let (mut fw, mut fh) = (0, 0);
            SDL_GetWindowSizeInPixels(self.fenster, &mut fw, &mut fh);
            let gl = &self.gl;
            gl.viewport(0, 0, fw, fh);
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            let (bw, bh) = self.bildgroesse;
            if self.aktuell.is_some() && bw > 0 && bh > 0 {
                let skala = (fw as f32 / bw as f32).min(fh as f32 / bh as f32);
                let (w, h) = ((bw as f32 * skala) as i32, (bh as f32 * skala) as i32);
                gl.viewport((fw - w) / 2, (fh - h) / 2, w, h);
                gl.use_program(Some(self.programm));
                gl.bind_vertex_array(Some(self.vao));
                for i in 0..2 {
                    gl.active_texture(glow::TEXTURE0 + i as u32);
                    gl.bind_texture(glow::TEXTURE_2D, Some(self.tex[i]));
                }
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
            }
            if let Some((iw, ih)) = self.info_groesse {
                // oben links mit etwas Abstand (GL zählt y von unten)
                let abstand = (16.0 * self.skalierung()) as i32;
                gl.viewport(abstand, fh - abstand - ih, iw, ih);
                gl.enable(glow::BLEND);
                gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
                gl.use_program(Some(self.info_programm));
                gl.bind_vertex_array(Some(self.vao));
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(glow::TEXTURE_2D, Some(self.info_tex));
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                gl.disable(glow::BLEND);
            }
            #[cfg(debug_assertions)]
            self.test_bild(fw, fh);
            SDL_GL_SwapWindow(self.fenster);
        }
    }

    /// Nur Debug-Build: FERNSPIEL_STREAM_BILD=datei.ppm schreibt etwa jede Sekunde den Fensterinhalt dorthin
    /// (statt eines Bildschirmfotos, das bei verdecktem Fenster etwas anderes zeigen würde).
    /// ACHTUNG: verfälscht Messungen – mit eingeschaltetem Auslesen nur ~40 statt 60 fps (Messung 20.12.).
    /// Nur fürs Bild benutzen, nie gleichzeitig fps messen.
    #[cfg(debug_assertions)]
    fn test_bild(&mut self, fw: i32, fh: i32) {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        static ZAEHLER: AtomicU64 = AtomicU64::new(0);
        let Some(pfad) = std::env::var_os("FERNSPIEL_STREAM_BILD") else { return };
        if ZAEHLER.fetch_add(1, Relaxed) % 60 != 59 {
            return;
        }
        let mut pixel = vec![0u8; (fw * fh * 4) as usize];
        unsafe {
            self.gl.viewport(0, 0, fw, fh);
            self.gl.read_pixels(0, 0, fw, fh, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut pixel)));
        }
        let mut daten = format!("P6\n{fw} {fh}\n255\n").into_bytes();
        for zeile in (0..fh).rev() {
            for p in pixel[(zeile * fw * 4) as usize..((zeile + 1) * fw * 4) as usize].chunks(4) {
                daten.extend_from_slice(&p[..3]);
            }
        }
        let _ = std::fs::write(pfad, daten);
    }
}

unsafe fn programm_bauen(gl: &glow::Context, fragment: &str) -> Result<glow::Program, String> {
    unsafe {
        let programm = gl.create_program()?;
        for (art, quelle) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, fragment)] {
            let s = gl.create_shader(art)?;
            gl.shader_source(s, quelle);
            gl.compile_shader(s);
            if !gl.get_shader_compile_status(s) {
                return Err(format!("Shader: {}", gl.get_shader_info_log(s)));
            }
            gl.attach_shader(programm, s);
        }
        gl.link_program(programm);
        if !gl.get_program_link_status(programm) {
            return Err(format!("Shader-Programm: {}", gl.get_program_info_log(programm)));
        }
        Ok(programm)
    }
}

impl Drop for Anzeige {
    fn drop(&mut self) {
        crate::dekoder::BILD_EREIGNIS.store(0, std::sync::atomic::Ordering::Relaxed);
        if let Some(alt) = self.aktuell.take() {
            self.egl_freigeben(alt);
        }
        unsafe {
            SDL_GL_DestroyContext(self.gl_kontext);
            SDL_DestroyWindow(self.fenster);
            SDL_Quit();
        }
    }
}
