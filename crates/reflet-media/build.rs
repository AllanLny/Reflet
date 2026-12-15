//! Builds the macOS VideoToolbox shim and links its system frameworks.

fn main() {
    println!("cargo:rerun-if-changed=native/video_toolbox.mm");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    cc::Build::new()
        .file("native/video_toolbox.mm")
        .flag("-fobjc-arc")
        .flag("-std=c++17")
        .compile("reflet_video_toolbox");
    println!("cargo:rustc-link-lib=c++");
    for framework in [
        "VideoToolbox",
        "CoreMedia",
        "CoreVideo",
        "CoreFoundation",
        "Foundation",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
