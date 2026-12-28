fn main() {
    embed_common_controls_manifest_in_tests();
    tauri_build::build()
}

/// tauri-build embeds the manifest only in the app, and Windows can't start a Tauri executable
/// without version 6 of the common controls.
fn embed_common_controls_manifest_in_tests() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    println!("cargo:rustc-link-arg-tests=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-tests=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' publicKeyToken='6595b64144ccf1df' processorArchitecture='*' language='*'");
}
