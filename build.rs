fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap() != "windows" {
        return;
    }
    for f in [
        "native/encoder.c",
        "native/motion.h",
        "native/nv_start.h",
        "native/hardware.c",
        "native/player.c",
        "native/release.c",
        "native/amf",
        "native/vpl",
        "native/nvEncodeAPI.h",
        "assets/flashback.rc",
        "assets/flashback.ico",
        "assets/armed.ico",
        "assets/record.ico",
        "assets/manifest.xml",
    ] {
        println!("cargo:rerun-if-changed={f}");
    }
    println!("cargo:rustc-link-lib=dxguid");
    cc::Build::new()
        .file("native/encoder.c")
        .file("native/hardware.c")
        .file("native/player.c")
        .file("native/release.c")
        .include("native")
        .compile("flashback_nv");
    if std::env::var("CARGO_CFG_TARGET_ENV").unwrap() == "msvc" {
        println!("cargo:rustc-link-lib=d3dcompiler");
    } else {
        println!("cargo:rustc-link-lib=d3dcompiler_47");
    }
    if std::path::Path::new("assets/flashback.rc").exists() {
        embed_resource::compile("assets/flashback.rc", embed_resource::NONE)
            .manifest_required()
            .unwrap();
    }
}
