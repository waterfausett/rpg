fn main() {
    // Android 15+ devices may use 16 KB memory pages, and Google Play requires native libraries
    // aligned for them. NDK r28+ does this by default; older NDKs (r27 and before) need the flag.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        println!("cargo:rustc-link-arg=-Wl,-z,max-page-size=16384");
    }
    tauri_build::build()
}
