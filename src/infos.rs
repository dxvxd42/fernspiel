//! Infoanzeige im Spiel (F3): Textzeilen → RGBA-Bild (vormultipliziertes Alpha) für eine GL-Textur.

use ab_glyph::{Font, FontVec, PxScale, ScaleFont, point};
use std::sync::OnceLock;

/// Fertiges Bild, Zeile 0 oben, Farben mit Alpha vormultipliziert
pub struct Raster {
    pub breite: u32,
    pub hoehe: u32,
    pub rgba: Vec<u8>,
}

const SCHRIFTEN: [&str; 4] = [
    "/usr/share/fonts/noto/NotoSansMono-Regular.ttf",
    "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
    "/usr/share/fonts/liberation/LiberationMono-Regular.ttf",
    "/usr/share/fonts/noto/NotoSans-Regular.ttf",
];

fn schrift() -> Option<&'static FontVec> {
    static SCHRIFT: OnceLock<Option<FontVec>> = OnceLock::new();
    SCHRIFT
        .get_or_init(|| SCHRIFTEN.iter().find_map(|p| FontVec::try_from_vec(std::fs::read(p).ok()?).ok()))
        .as_ref()
}

/// Rastert die Zeilen weiß auf halbdurchsichtigem dunklem Feld mit runden Ecken.
/// `None`, wenn keine der Schriften vorhanden ist.
pub fn rastern(zeilen: &[String], groesse_px: f32) -> Option<Raster> {
    let schrift = schrift()?;
    let skala = PxScale::from(groesse_px);
    let sf = schrift.as_scaled(skala);
    let rand = (groesse_px * 0.75).round();
    let zeilenhoehe = (sf.height() + sf.line_gap()).ceil();

    let textbreite = |zeile: &str| {
        let mut x = 0.0;
        let mut vorher = None;
        for z in zeile.chars() {
            let id = schrift.glyph_id(z);
            if let Some(v) = vorher {
                x += sf.kern(v, id);
            }
            x += sf.h_advance(id);
            vorher = Some(id);
        }
        x
    };
    let breite = (zeilen.iter().map(|z| textbreite(z)).fold(0.0, f32::max) + 2.0 * rand).ceil() as u32;
    let hoehe = (zeilenhoehe * zeilen.len() as f32 + 2.0 * rand - sf.line_gap()).ceil() as u32;
    let mut rgba = vec![0u8; (breite * hoehe * 4) as usize];

    // Hintergrund: Schwarz mit 60 % Deckung, Ecken weich gerundet
    let radius = groesse_px * 0.5;
    for y in 0..hoehe {
        for x in 0..breite {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let dx = (radius - px).max(px - (breite as f32 - radius)).max(0.0);
            let dy = (radius - py).max(py - (hoehe as f32 - radius)).max(0.0);
            let abstand = (dx * dx + dy * dy).sqrt() - radius; // < 0 innen
            let deckung = (0.5 - abstand).clamp(0.0, 1.0) * 0.6;
            rgba[((y * breite + x) * 4 + 3) as usize] = (deckung * 255.0).round() as u8;
        }
    }

    // Text darüber
    for (i, zeile) in zeilen.iter().enumerate() {
        let grundlinie = rand + sf.ascent() + i as f32 * zeilenhoehe;
        let mut x = rand;
        let mut vorher = None;
        for z in zeile.chars() {
            let id = schrift.glyph_id(z);
            if let Some(v) = vorher {
                x += sf.kern(v, id);
            }
            if let Some(umriss) = schrift.outline_glyph(id.with_scale_and_position(skala, point(x, grundlinie))) {
                let grenzen = umriss.px_bounds();
                umriss.draw(|gx, gy, deckung| {
                    let (px, py) = (grenzen.min.x as i32 + gx as i32, grenzen.min.y as i32 + gy as i32);
                    if px < 0 || py < 0 || px >= breite as i32 || py >= hoehe as i32 {
                        return;
                    }
                    let d = deckung.clamp(0.0, 1.0);
                    let i = ((py as u32 * breite + px as u32) * 4) as usize;
                    // Text (leicht gedämpftes Weiß) über den Hintergrund legen, vormultipliziert
                    for k in 0..3 {
                        rgba[i + k] = (235.0 * d + rgba[i + k] as f32 * (1.0 - d)).round() as u8;
                    }
                    rgba[i + 3] = (255.0 * d + rgba[i + 3] as f32 * (1.0 - d)).round() as u8;
                });
            }
            x += sf.h_advance(id);
            vorher = Some(id);
        }
    }
    Some(Raster { breite, hoehe, rgba })
}

#[cfg(test)]
mod tests {
    #[test]
    fn rastert_zeilen() {
        let zeilen: Vec<String> = ["60 fps · 15.2 Mbit/s", "Ping 0.4 ms · Paketverlust 0.0 %", "Bilder verloren: 0"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let b = super::rastern(&zeilen, 18.0).expect("Schrift fehlt");
        assert!(b.breite > 100 && b.hoehe > 50);
        assert_eq!(b.rgba.len(), (b.breite * b.hoehe * 4) as usize);
        // Ecke außen durchsichtig, Mitte des Rands halbdurchsichtig, Text irgendwo hell
        assert_eq!(b.rgba[3], 0);
        assert!(b.rgba.chunks(4).any(|p| p[0] > 200));
        // FERNSPIEL_INFO_BILD=datei.ppm: Bild über Grau gelegt speichern, zum Ansehen
        if let Some(pfad) = std::env::var_os("FERNSPIEL_INFO_BILD") {
            let mut d = format!("P6\n{} {}\n255\n", b.breite, b.hoehe).into_bytes();
            for p in b.rgba.chunks(4) {
                let a = p[3] as f32 / 255.0;
                for k in 0..3 {
                    d.push((p[k] as f32 + 128.0 * (1.0 - a)).round() as u8);
                }
            }
            std::fs::write(pfad, d).unwrap();
        }
    }
}
