# Fernspiel

PS5 Remote Play für Linux – ein Klick, und das Spiel läuft im Vollbild.

Fernspiel ist eine kleine, schlanke Alternative zur Oberfläche von [chiaki-ng](https://github.com/streetpea/chiaki-ng).
Das PS5-Protokoll kommt aus libchiaki (chiaki-ng), alles andere ist neu in Rust geschrieben:

- **Startfenster** (Slint): Zustand der PS5 (an / Ruhemodus / nicht erreichbar), großer „Spielen“-Knopf.
  Ein Klick weckt die PS5, verbindet und startet den Stream.
- **Bild**: Hardware-Dekodierung per VAAPI ohne Kopie (DMA-BUF → EGL → OpenGL ES), H.265, bis 1080p60.
- **Ton**: Opus → SDL3, kleiner Puffer (≈ 20–40 ms).
- **DualSense**: Tasten, Sticks, adaptive Trigger, Vibration (auch die Haptik von PS5-Spielen, umgerechnet in Rumble).
  Trigger-Widerstand und Vibration einstellbar (Aus / Schwach / Mittel / Stark).
- **Im Spiel**: F11 Vollbild, F3 Infoanzeige (fps, Bitrate, Ping, Paketverlust), Strg+Q zurück zum Startfenster.

Persönliches Projekt, auf einem Linux-Laptop mit AMD-Grafik unter KDE Plasma (Wayland) entwickelt und getestet.
Andere Systeme können funktionieren, sind aber nicht geprüft.

## Voraussetzungen

- Die PS5 ist bereits mit **chiaki-ng** registriert und als manueller Host mit fester IP eingetragen.
  Fernspiel übernimmt die Registrierung aus `~/.config/Chiaki/Chiaki.conf` und registriert nicht selbst.
- Linux mit VAAPI-fähiger Grafik, SDL3, FFmpeg, Opus, OpenSSL, protobuf.
- Rust (Edition 2024), CMake, Python mit `protobuf` und `setuptools` (für den Bau von libchiaki).

Unter Arch Linux etwa:

```sh
sudo pacman -S rust cmake python-protobuf python-setuptools sdl3 ffmpeg opus openssl
```

## Bauen

```sh
git clone https://github.com/dxvxd42/fernspiel.git
cd fernspiel
git submodule update --init third_party/chiaki-ng
git -C third_party/chiaki-ng submodule update --init third-party/nanopb third-party/jerasure third-party/gf-complete
cargo build --release
```

Ein Menüeintrag liegt in `paket/fernspiel.desktop` (erwartet `fernspiel` im `PATH`).

## Benutzen

```sh
./target/release/fernspiel            # Startfenster
./target/release/fernspiel status     # PS5 abfragen
./target/release/fernspiel spielen    # direkt spielen, ohne Startfenster
./target/release/fernspiel --help     # alle Befehle und Optionen
```

Einstellungen (Auflösung, Bitrate, Glättung, Vollbild, Trigger, Vibration, PS5-Adresse) speichert das Startfenster in
`~/.config/fernspiel/einstellungen.toml`. Verlangt die PS5 beim Verbinden die Anmelde-PIN des Benutzers, liest
Fernspiel sie aus `~/.config/fernspiel/pin` (im Startfenster einstellbar, nur für den eigenen Benutzer lesbar).

Für einen ruckelfreien Stream ist ein LAN-Kabel deutlich besser als WLAN.

## Lizenz

AGPL-3.0-only, wegen libchiaki aus chiaki-ng (siehe [LICENSE](LICENSE)).

Fernspiel ist kein Produkt von Sony und steht in keiner Verbindung zu Sony Interactive Entertainment.
„PlayStation“, „PS5“ und „DualSense“ sind Marken von Sony Interactive Entertainment.
