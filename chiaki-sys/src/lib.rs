//! Rohe Anbindung an libchiaki. Sichere Hüllen liegen im Hauptprogramm.
#![allow(non_upper_case_globals, non_camel_case_types, non_snake_case, dead_code)]
#![allow(clippy::all)]

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));
