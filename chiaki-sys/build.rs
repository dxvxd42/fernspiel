use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let src = manifest.join("../third_party/chiaki-ng");
    if !src.join("lib/CMakeLists.txt").exists() {
        panic!("chiaki-ng fehlt: `git submodule update --init --recursive third_party/chiaki-ng` ausführen");
    }

    // Nur libchiaki bauen: keine Qt-Oberfläche, keine CLI, keine Tests, kein Spielen übers Internet.
    let out = cmake::Config::new(&src)
        .profile("Release")
        .define("CHIAKI_ENABLE_TESTS", "OFF")
        .define("CHIAKI_ENABLE_CLI", "OFF")
        .define("CHIAKI_ENABLE_GUI", "OFF")
        .define("CHIAKI_ENABLE_SETSU", "OFF")
        .define("CHIAKI_ENABLE_STEAMDECK_NATIVE", "OFF")
        .define("CHIAKI_ENABLE_STEAM_SHORTCUT", "OFF")
        .define("CHIAKI_ENABLE_RUDP", "OFF")
        .define("CHIAKI_ENABLE_SPEEX", "OFF")
        .define("CHIAKI_ENABLE_PI_DECODER", "OFF")
        .define("CHIAKI_ENABLE_FFMPEG_DECODER", "ON")
        .define("CHIAKI_USE_SYSTEM_CURL", "ON")
        .build_arg("-j8")
        .build_target("chiaki-lib")
        .build();
    let build = out.join("build");

    // Reihenfolge wichtig: wer etwas braucht, steht vor dem, der es liefert.
    for dir in ["lib", "third-party", "third-party/nanopb"] {
        println!("cargo:rustc-link-search=native={}", build.join(dir).display());
    }
    for lib in ["chiaki", "jerasure", "gf_complete", "protobuf-nanopb"] {
        println!("cargo:rustc-link-lib=static={lib}");
    }
    for pkg in ["json-c", "miniupnpc", "libevent", "libcurl", "libcrypto", "libavcodec", "libavutil", "opus"] {
        pkg_config::probe_library(pkg).unwrap_or_else(|e| panic!("{pkg} fehlt: {e}"));
    }

    let bindings = bindgen::Builder::default()
        .header(manifest.join("wrapper.h").to_str().unwrap())
        .clang_arg(format!("-I{}", src.join("lib/include").display()))
        .clang_arg(format!("-I{}", build.join("lib/include").display()))
        .allowlist_function("chiaki_.*")
        .allowlist_type("Chiaki.*")
        .allowlist_var("CHIAKI_.*")
        // FFmpeg-Teile, die für die Bildausgabe gebraucht werden
        .allowlist_function("av_frame_alloc|av_frame_free|av_hwframe_transfer_data|av_hwframe_map|av_get_pix_fmt_name")
        .allowlist_type("AVFrame|AVPixelFormat|AVColorSpace|AVColorRange|AVDRMFrameDescriptor")
        .allowlist_var("AV_HWFRAME_MAP_.*")
        .prepend_enum_name(false)
        .derive_default(true)
        .layout_tests(false)
        .generate()
        .expect("bindgen fehlgeschlagen");
    bindings
        .write_to_file(PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("bindings.rs"))
        .unwrap();

    println!("cargo:rerun-if-changed=wrapper.h");
    println!("cargo:rerun-if-changed=../third_party/chiaki-ng/lib");
}
