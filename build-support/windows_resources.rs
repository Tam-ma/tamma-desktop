include!("resource_script.rs");

// Shared by the `tammad` and `tamma` build scripts (`include!`d, so it is not a crate).
//
// On Windows it embeds Tamma's app icon (`apps/desktop/src-tauri/icons/icon.ico`, the same file
// Tauri embeds in the desktop app) and version details in the exe. Without it Explorer, Task
// Manager and the installed app folder show both programs with Windows' generic program icon.
// On every other platform it does nothing.

/// `bin` is the exe's file name without `.exe`; `description` is what Task Manager shows.
fn embed_windows_resources(bin: &str, description: &str) {
    use std::{env, fs, path::PathBuf};

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../build-support/windows_resources.rs");
    println!("cargo:rerun-if-changed=../../build-support/resource_script.rs");
    // Build scripts run on the build machine: the target OS comes from Cargo, not `cfg`.
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let icon = manifest_dir.join("../../apps/desktop/src-tauri/icons/icon.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    assert!(icon.is_file(), "missing app icon at {}", icon.display());
    // Forward slashes: the resource compilers read a backslash in a string as an escape.
    let icon = icon.display().to_string().replace('\\', "/");

    let version = env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION");
    let number = |name: &str| {
        env::var(name)
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or(0)
    };
    let (major, minor, patch) = (
        number("CARGO_PKG_VERSION_MAJOR"),
        number("CARGO_PKG_VERSION_MINOR"),
        number("CARGO_PKG_VERSION_PATCH"),
    );

    let rc = resource_script(bin, description, &icon, &version, [major, minor, patch]);
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let rc_path = out_dir.join(format!("{bin}-resources.rc"));
    fs::write(&rc_path, rc).expect("write the Windows resource script");
    // Links the compiled resources into this package's binaries only (not its tests).
    if let Err(err) = embed_resource::compile(&rc_path, embed_resource::NONE).manifest_optional() {
        panic!("could not embed the Windows icon in {bin}.exe: {err}");
    }
}
