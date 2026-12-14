// Embed assets/app.manifest (Windows 8+/10+ compatibility, needed for the layered taskbar bar).
fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    println!("cargo:rerun-if-changed=assets/app.manifest");
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg=/MANIFESTINPUT:{dir}\\assets\\app.manifest");
}
