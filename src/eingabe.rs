//! Controller: SDL3-Gamepad (DualSense) → ChiakiControllerState.
//! Belegung nach Position wie bei chiaki-ng: unten = ✕, rechts = ○, links = □, oben = △.

use chiaki_sys as c;
use sdl3_sys::everything::*;
use std::ffi::CStr;

pub struct Eingabe {
    pad: *mut SDL_Gamepad,
    pub zustand: c::ChiakiControllerState,
    pub name: Option<String>,
    pub ereignisse: u64,
    pub trigger_gesendet: u64,
    pub rumble_gesendet: u64,
}

/// Trigger-Effekttyp „aus“ (setzt Widerstand/Vibration im Trigger zurück)
pub const TRIGGER_AUS: u8 = 0x05;

impl Eingabe {
    /// Nach Anzeige::neu aufrufen.
    pub fn neu() -> Result<Self, String> {
        unsafe {
            // Controller auch bedienen, wenn das Fenster gerade nicht im Vordergrund ist
            SDL_SetHint(SDL_HINT_JOYSTICK_ALLOW_BACKGROUND_EVENTS, c"1".as_ptr());
            if !SDL_InitSubSystem(SDL_INIT_GAMEPAD) {
                return Err("SDL-Gamepad konnte nicht gestartet werden".into());
            }
        }
        let mut zustand: c::ChiakiControllerState = unsafe { std::mem::zeroed() };
        unsafe { c::chiaki_controller_state_set_idle(&mut zustand) };
        let mut e = Eingabe {
            pad: std::ptr::null_mut(),
            zustand,
            name: None,
            ereignisse: 0,
            trigger_gesendet: 0,
            rumble_gesendet: 0,
        };
        // schon angeschlossene Controller kommen auch als GAMEPAD_ADDED-Ereignis; zur Sicherheit direkt öffnen
        unsafe {
            let mut n = 0;
            let ids = SDL_GetGamepads(&mut n);
            if !ids.is_null() {
                if n > 0 {
                    e.oeffnen(*ids);
                }
                SDL_free(ids as *mut _);
            }
        }
        Ok(e)
    }

    fn oeffnen(&mut self, id: SDL_JoystickID) {
        if !self.pad.is_null() {
            return;
        }
        let pad = unsafe { SDL_OpenGamepad(id) };
        if pad.is_null() {
            return;
        }
        self.pad = pad;
        let n = unsafe { SDL_GetGamepadName(pad) };
        let name = if n.is_null() { "Controller".into() } else { unsafe { CStr::from_ptr(n) }.to_string_lossy().into_owned() };
        println!("Controller verbunden: {name}");
        self.name = Some(name);
    }

    fn ist_dualsense(&self) -> bool {
        !self.pad.is_null() && unsafe { SDL_GetGamepadType(self.pad) } == SDL_GAMEPAD_TYPE_PS5
    }

    /// Adaptive Trigger setzen: rohes DualSense-Effektpaket (Aufbau wie DS5EffectsState_t in SDL/chiaki-ng).
    pub fn trigger_setzen(&mut self, typ_l: u8, daten_l: &[u8; 10], typ_r: u8, daten_r: &[u8; 10], staerke: u8) {
        if !self.ist_dualsense() {
            return;
        }
        let mut p = [0u8; 47];
        p[0] |= 0x04 | 0x08; // Freigabe: linker + rechter Trigger
        p[1] |= 0x40; // Freigabe: Intensität
        p[10] = typ_r; // rechter Trigger: Byte 10..21
        p[11..21].copy_from_slice(daten_r);
        p[21] = typ_l; // linker Trigger: Byte 21..32
        p[22..32].copy_from_slice(daten_l);
        p[36] = staerke; // rgucUnknown1[4]: Intensität
        if unsafe { SDL_SendGamepadEffect(self.pad, p.as_ptr() as *const _, p.len() as i32) } {
            self.trigger_gesendet += 1;
        }
    }

    /// Vibration (0..255 je Motor) bis zum nächsten Befehl, höchstens 5 s; SDL übernimmt die DualSense-Besonderheiten.
    pub fn rumble(&mut self, links: u8, rechts: u8) {
        self.rumble_fuer(links, rechts, 5000);
    }

    /// Vibration, die nach `dauer_ms` von selbst endet (falls ein Stopp-Befehl unterwegs verloren geht).
    pub fn rumble_fuer(&mut self, links: u8, rechts: u8, dauer_ms: u32) {
        if self.pad.is_null() {
            return;
        }
        if unsafe { SDL_RumbleGamepad(self.pad, (links as u16) << 8, (rechts as u16) << 8, dauer_ms) } {
            self.rumble_gesendet += 1;
        }
    }

    /// Effekte zurücksetzen, damit der Controller nach dem Spielen nicht verspannt/vibrierend bleibt.
    pub fn effekte_zuruecksetzen(&mut self) {
        self.trigger_setzen(TRIGGER_AUS, &[0; 10], TRIGGER_AUS, &[0; 10], 0);
        self.rumble(0, 0);
    }

    /// Verarbeitet ein SDL-Ereignis. true = Zustand hat sich geändert (an die PS5 senden).
    pub fn ereignis(&mut self, ev: &SDL_Event) -> bool {
        let typ = unsafe { ev.r#type };
        let z = &mut self.zustand;
        if typ == SDL_EVENT_GAMEPAD_ADDED.0 {
            self.oeffnen(unsafe { ev.gdevice.which });
            false
        } else if typ == SDL_EVENT_GAMEPAD_REMOVED.0 {
            let id = unsafe { ev.gdevice.which };
            if !self.pad.is_null() && unsafe { SDL_GetGamepadID(self.pad) } == id {
                unsafe { SDL_CloseGamepad(self.pad) };
                self.pad = std::ptr::null_mut();
                println!("Controller getrennt: {}", self.name.take().unwrap_or_default());
                unsafe { c::chiaki_controller_state_set_idle(z) };
                return true;
            }
            false
        } else if typ == SDL_EVENT_GAMEPAD_BUTTON_DOWN.0 || typ == SDL_EVENT_GAMEPAD_BUTTON_UP.0 {
            let b = unsafe { ev.gbutton };
            let bit = match SDL_GamepadButton(b.button as i32) {
                SDL_GAMEPAD_BUTTON_SOUTH => c::CHIAKI_CONTROLLER_BUTTON_CROSS,
                SDL_GAMEPAD_BUTTON_EAST => c::CHIAKI_CONTROLLER_BUTTON_MOON,
                SDL_GAMEPAD_BUTTON_WEST => c::CHIAKI_CONTROLLER_BUTTON_BOX,
                SDL_GAMEPAD_BUTTON_NORTH => c::CHIAKI_CONTROLLER_BUTTON_PYRAMID,
                SDL_GAMEPAD_BUTTON_DPAD_LEFT => c::CHIAKI_CONTROLLER_BUTTON_DPAD_LEFT,
                SDL_GAMEPAD_BUTTON_DPAD_RIGHT => c::CHIAKI_CONTROLLER_BUTTON_DPAD_RIGHT,
                SDL_GAMEPAD_BUTTON_DPAD_UP => c::CHIAKI_CONTROLLER_BUTTON_DPAD_UP,
                SDL_GAMEPAD_BUTTON_DPAD_DOWN => c::CHIAKI_CONTROLLER_BUTTON_DPAD_DOWN,
                SDL_GAMEPAD_BUTTON_LEFT_SHOULDER => c::CHIAKI_CONTROLLER_BUTTON_L1,
                SDL_GAMEPAD_BUTTON_RIGHT_SHOULDER => c::CHIAKI_CONTROLLER_BUTTON_R1,
                SDL_GAMEPAD_BUTTON_LEFT_STICK => c::CHIAKI_CONTROLLER_BUTTON_L3,
                SDL_GAMEPAD_BUTTON_RIGHT_STICK => c::CHIAKI_CONTROLLER_BUTTON_R3,
                SDL_GAMEPAD_BUTTON_START => c::CHIAKI_CONTROLLER_BUTTON_OPTIONS,
                SDL_GAMEPAD_BUTTON_BACK => c::CHIAKI_CONTROLLER_BUTTON_SHARE,
                SDL_GAMEPAD_BUTTON_TOUCHPAD => c::CHIAKI_CONTROLLER_BUTTON_TOUCHPAD,
                SDL_GAMEPAD_BUTTON_GUIDE => c::CHIAKI_CONTROLLER_BUTTON_PS,
                _ => return false, // z. B. Mikrofon-Taste: noch nicht belegt
            } as u32;
            if b.down { z.buttons |= bit } else { z.buttons &= !bit }
            self.ereignisse += 1;
            true
        } else if typ == SDL_EVENT_GAMEPAD_AXIS_MOTION.0 {
            let a = unsafe { ev.gaxis };
            match SDL_GamepadAxis(a.axis as i32) {
                SDL_GAMEPAD_AXIS_LEFTX => z.left_x = a.value,
                SDL_GAMEPAD_AXIS_LEFTY => z.left_y = a.value,
                SDL_GAMEPAD_AXIS_RIGHTX => z.right_x = a.value,
                SDL_GAMEPAD_AXIS_RIGHTY => z.right_y = a.value,
                // SDL: 0..32767, PS5: 0..255
                SDL_GAMEPAD_AXIS_LEFT_TRIGGER => z.l2_state = (a.value.max(0) >> 7) as u8,
                SDL_GAMEPAD_AXIS_RIGHT_TRIGGER => z.r2_state = (a.value.max(0) >> 7) as u8,
                _ => return false,
            }
            self.ereignisse += 1;
            true
        } else {
            false
        }
    }
}

impl Drop for Eingabe {
    fn drop(&mut self) {
        if !self.pad.is_null() {
            self.effekte_zuruecksetzen();
            unsafe { SDL_CloseGamepad(self.pad) };
        }
    }
}
