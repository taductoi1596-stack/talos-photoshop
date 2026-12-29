//! Windows only: embed the app icon and version info (VERSIONINFO) into `photocraft.exe`.
//!
//! On every other target this does nothing. A missing resource compiler is a warning, so a
//! cross-compile from macOS or Linux still links, unless `TALOS_PHOTOSHOP_REQUIRE_WINRES=1` (set by the
//! release workflow) turns it into an error.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/app-icon/talos-photoshop.ico");
    println!("cargo:rerun-if-env-changed=TALOS_PHOTOSHOP_REQUIRE_WINRES");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../../assets/app-icon/talos-photoshop.ico")
        .set("ProductName", "Talos Photoshop")
        .set("FileDescription", "Talos Photoshop image editor")
        .set("CompanyName", "Talos-photoshop")
        .set("LegalCopyright", "Copyright (c) Talos-photoshop. MIT OR Apache-2.0.")
        .set("OriginalFilename", "talos-photoshop.exe")
        .set("InternalName", "talos-photoshop");
    if let Err(e) = res.compile() {
        if std::env::var_os("TALOS_PHOTOSHOP_REQUIRE_WINRES").is_some() {
            panic!("embedding Windows resources failed: {e}");
        }
        println!("cargo:warning=talos-photoshop.exe built without icon/version resources: {e}");
    }
}
