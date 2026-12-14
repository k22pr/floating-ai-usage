// Embed assets/app.manifest (Windows 8+/10+ compatibility, needed for the layered taskbar bar) and the exe icon.
// app.res is assets/app.rc compiled once with the Windows SDK's rc.exe, so builds need no resource compiler.
fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    println!("cargo:rerun-if-changed=assets/app.manifest");
    println!("cargo:rerun-if-changed=assets/app.res");
    println!("cargo:rustc-link-arg={dir}\\assets\\app.res");
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg=/MANIFESTINPUT:{dir}\\assets\\app.manifest");
}
