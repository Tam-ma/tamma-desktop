//! Run the build script with Cargo's target environment, substituting only the compiler.
#![allow(clippy::disallowed_types)]
include!("../../../../build-support/windows_resources.rs");

mod embed_resource {
    use std::path::Path;
    pub const NONE: () = ();

    pub struct Compilation;
    pub fn compile(path: &Path, _: ()) -> Compilation {
        // The resource compiler must receive the file that was just written.
        assert_eq!(
            path,
            Path::new(&std::env::var_os("OUT_DIR").unwrap()).join("tammad-resources.rc")
        );
        assert!(path.is_file());
        Compilation
    }
    impl Compilation {
        pub fn manifest_optional(self) -> Result<(), &'static str> {
            if std::env::var_os("TAMMA_TEST_RESOURCE_ERROR").is_some() {
                Err("fixture compiler error")
            } else {
                Ok(())
            }
        }
    }
}

#[test]
fn cargo_target_selects_the_script_and_surfaces_compiler_failure() {
    const CHILD: &str = "TAMMA_TEST_RESOURCE_BUILD";
    if std::env::var_os(CHILD).is_some() {
        embed_windows_resources("tammad", "Background service");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let manifest = temp.path().join("crates/tammad");
    std::fs::create_dir_all(&manifest).unwrap();
    let icon_dir = temp.path().join("apps/desktop/src-tauri/icons");
    std::fs::create_dir_all(&icon_dir).unwrap();
    let icon = icon_dir.join("icon.ico");
    std::fs::write(&icon, b"fixture").unwrap();
    let cases = [
        ("macos", None, None),
        ("windows", None, None),
        (
            "windows",
            Some("compiler"),
            Some("could not embed the Windows icon in tammad.exe: fixture compiler error"),
        ),
        ("windows", Some("manifest"), Some("CARGO_MANIFEST_DIR")),
        ("windows", Some("icon"), Some("missing app icon")),
        ("windows", Some("version"), Some("CARGO_PKG_VERSION")),
        ("windows", Some("out"), Some("OUT_DIR")),
        (
            "windows",
            Some("write"),
            Some("write the Windows resource script"),
        ),
        ("windows", Some("version_parts"), None),
    ];
    for (os, fault, expected_error) in cases {
        let out = tempfile::tempdir_in(temp.path()).unwrap();
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "cargo_target_selects_the_script_and_surfaces_compiler_failure",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env("CARGO_CFG_TARGET_OS", os)
        .env("OUT_DIR", out.path())
        .env("CARGO_MANIFEST_DIR", &manifest)
        .env("CARGO_PKG_VERSION", "1.2.3-preview")
        .env("CARGO_PKG_VERSION_MAJOR", "1")
        .env("CARGO_PKG_VERSION_MINOR", "2")
        .env("CARGO_PKG_VERSION_PATCH", "3")
        .env_remove("TAMMA_TEST_RESOURCE_ERROR");
        match fault {
            Some("compiler") => {
                cmd.env("TAMMA_TEST_RESOURCE_ERROR", "1");
            }
            Some("manifest") => {
                cmd.env_remove("CARGO_MANIFEST_DIR");
            }
            Some("icon") => {
                cmd.env("CARGO_MANIFEST_DIR", temp.path().join("absent"));
            }
            Some("version") => {
                cmd.env_remove("CARGO_PKG_VERSION");
            }
            Some("out") => {
                cmd.env_remove("OUT_DIR");
            }
            Some("write") => {
                cmd.env("OUT_DIR", &icon);
            }
            Some("version_parts") => {
                cmd.env_remove("CARGO_PKG_VERSION_MAJOR")
                    .env("CARGO_PKG_VERSION_MINOR", "invalid");
            }
            None => {}
            Some(other) => panic!("unknown fixture {other}"),
        }
        let result = cmd.output().unwrap();
        assert_eq!(
            result.status.success(),
            expected_error.is_none(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let directives = String::from_utf8_lossy(&result.stdout);
        assert!(
            directives.contains("cargo:rerun-if-changed=../../build-support/resource_script.rs")
        );
        let rc = out.path().join("tammad-resources.rc");
        if let Some(message) = expected_error {
            assert!(
                String::from_utf8_lossy(&result.stderr).contains(message),
                "{fault:?}"
            );
        }
        if os == "windows" && (expected_error.is_none() || fault == Some("compiler")) {
            let script = std::fs::read_to_string(rc).unwrap();
            let icon_path = manifest
                .join("../../apps/desktop/src-tauri/icons/icon.ico")
                .display()
                .to_string();
            assert!(directives.contains(&format!("cargo:rerun-if-changed={icon_path}")));
            assert!(script.contains(&format!("1 ICON \"{}\"", icon_path.replace('\\', "/"))));
            let numeric_version = if fault == Some("version_parts") {
                "0,0,3,0"
            } else {
                "1,2,3,0"
            };
            assert!(script.contains(&format!("FILEVERSION {numeric_version}")));
            assert!(script.contains(r#"VALUE "FileVersion", "1.2.3-preview""#));
        } else {
            assert!(!rc.exists());
        }
    }
}
