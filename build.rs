//! Embeds the application icon and version metadata into the Windows binary.
//!
//! `winresource` is always compiled (it is tiny and host-independent), but the
//! resource is only generated when the *target* OS is Windows, so cross builds
//! and non-Windows builds are unaffected.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir =
        std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is always set by Cargo");
    let icon = std::path::Path::new(&manifest_dir)
        .join("assets")
        .join("icon.ico");
    let description =
        std::env::var("CARGO_PKG_DESCRIPTION").unwrap_or_else(|_| "rust-ssh".to_string());

    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon(icon.to_str().expect("icon path is valid UTF-8"))
        .set("ProductName", "rust-ssh")
        .set("FileDescription", &description)
        .set("OriginalFilename", "rust-ssh.exe");

    // Only the application binary carries the icon; helper binaries such as
    // `gen-docs` stay plain console executables.
    resource
        .compile_for("rust-ssh")
        .expect("failed to compile the Windows icon resource (is windres/rc.exe available?)");
}
