use super::*;

#[cfg(unix)]
#[test]
fn settings_refresh_sees_the_cli_just_installed() {
    use std::os::unix::fs::PermissionsExt;
    if crate::daemon_ops::daemon_op_cases::run_beside_sidecar(
        "cli_install::command_tests::settings_refresh_sees_the_cli_just_installed",
    ) {
        return;
    }
    let bundle = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_owned();
    let home = user_home().unwrap();
    let dest = home.join(".local/bin/tamma");
    assert_eq!(cli_install(None, true).unwrap_err().code, "CLI.NOT_BUNDLED");
    let source = bundle.join("tamma");
    std::fs::write(&source, "fixture CLI").unwrap();
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        cli_install(Some("elsewhere".into()), true)
            .unwrap_err()
            .code,
        "CLI.INVALID_TARGET"
    );
    let install = cli_install(Some("  ".into()), true).unwrap();
    assert!(install.installed && install.on_path);
    assert_eq!(install.installed_path, "~/.local/bin/tamma");
    assert!(install.path_hint.is_none());
    let status = cli_install_status();
    assert_eq!(
        status.installed_path.as_deref(),
        Some(install.installed_path.as_str())
    );
    assert!(status.on_path && status.bundled_available);
    assert_eq!(std::fs::read(&dest).unwrap(), b"fixture CLI");
    std::fs::remove_file(&dest).unwrap();
    std::fs::write(&dest, b"another CLI").unwrap();
    let denied = cli_install(None, true).unwrap_err();
    assert_eq!(denied.code, "CLI.EXISTING_BINARY");
    assert!(denied.message.contains("~/.local/bin/tamma"));
    assert!(!denied.message.contains(home.to_str().unwrap()));
    assert_eq!(std::fs::read(dest).unwrap(), b"another CLI");
}

#[cfg(target_os = "macos")]
#[test]
fn admin_prompt_maps_each_result_to_the_install_response() {
    use std::os::unix::fs::PermissionsExt;
    let name = "cli_install::command_tests::admin_prompt_maps_each_result_to_the_install_response";
    if crate::daemon_ops::daemon_op_cases::run_in_fixture(name) {
        return;
    }
    let bin = PathBuf::from(std::env::var_os("PATH").unwrap());
    let prompt = bin.join("osascript");
    let src = bin.join("fixture file");
    let dest = bin.join("destination");
    assert_eq!(
        install_macos_with_admin_prompt(&src, &dest, Some(&bin))
            .unwrap_err()
            .code,
        "CLI.INSTALL_FAILED"
    );
    for (exit, expected) in [
        (42, Some("CLI.EXISTING_BINARY")),
        (1, Some("CLI.INSTALL_CANCELLED")),
        (0, None),
    ] {
        std::fs::write(&prompt,format!("#!/bin/sh\n[ \"$#\" = 2 ] && [ \"$1\" = -e ] || exit 1\nprintf '%s' \"$2\" > \"$0.received\"\nexit {exit}\n")).unwrap();
        std::fs::set_permissions(&prompt, std::fs::Permissions::from_mode(0o700)).unwrap();
        let result = install_macos_with_admin_prompt(&src, &dest, Some(&bin));
        assert_eq!(result.err().as_ref().map(|e| e.code.as_str()), expected);
        let script = std::fs::read_to_string(bin.join("osascript.received")).unwrap();
        assert!(
            script.starts_with("do shell script ")
                && script.ends_with(" with administrator privileges")
        );
        assert!(script.contains(src.to_str().unwrap()) && script.contains(dest.to_str().unwrap()));
        assert!(!dest.exists());
    }
}

#[test]
fn persisted_path_status_distinguishes_available_and_unlisted_installations() {
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("Tamma/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let cli = bin.join("tamma.exe");
    std::fs::write(&cli, b"cli").unwrap();
    let lookup = |name: &str| (name == "TOOL").then(|| bin.display().to_string());
    assert_eq!(
        resolve_windows_install_status(Some(bin.as_os_str()), None, None, &lookup),
        (Some(cli.clone()), true, None)
    );
    for (raw, reg, listed) in [
        (format!("\"{}\"", bin.display()), WINDOWS_REG_SZ, true),
        (";%TOOL%".into(), WINDOWS_REG_EXPAND_SZ, true),
        ("%TOOL%".into(), WINDOWS_REG_SZ, false),
        (bin.display().to_string(), 17, false),
    ] {
        let (path, on_path, hint) =
            resolve_windows_install_status(None, Some((&raw, reg)), Some(root.path()), &lookup);
        assert_eq!((path, on_path), (Some(cli.clone()), listed));
        assert!(hint
            .unwrap()
            .contains(if listed { "new terminal" } else { "Install" }));
    }
    assert_eq!(
        expand_windows_percent_vars("%missing% %% %open", &lookup),
        "%missing% %% %open"
    );
    assert_eq!(
        decode_windows_utf16_path(&[0, 0xd8]).unwrap_err().code,
        "CLI.INSTALL_FAILED"
    );
}

#[cfg(unix)]
#[test]
fn path_status_resolves_aliases_and_locates_the_appimage_copy_marker() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let bin = local_bin_dir(Some(home)).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let alias = home.join("alias");
    std::os::unix::fs::symlink(&bin, &alias).unwrap();
    assert!(dir_on_path(&bin, Some(alias.as_os_str())));
    assert!(!dir_on_path(&bin, Some(home.join("other").as_os_str())));
    assert!(!dir_on_path(&bin, None));
    assert_eq!(
        appimage_copy_marker(Some(home)),
        Some(home.join(".local/share/tamma/cli-managed-copy.fingerprint"))
    );
    assert_eq!(appimage_copy_marker(None), None);
}

#[cfg(unix)]
#[test]
fn invalid_paths_are_refused_before_requesting_administrator_permission() {
    use std::os::unix::ffi::OsStrExt;
    let invalid = Path::new(OsStr::from_bytes(b"invalid-\xff"));
    for (source, dest) in [
        (invalid, Path::new("/bin/tamma")),
        (Path::new("/bundle"), invalid),
        (Path::new("/bundle"), Path::new("/")),
        (Path::new("/bundle"), Path::new("/bad\nname")),
    ] {
        assert_eq!(
            build_macos_admin_shell_script(source, dest)
                .unwrap_err()
                .code,
            "CLI.INVALID_PATH"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn system_install_preserves_foreign_files_and_reports_publish_errors() {
    let test = "cli_install::command_tests::system_install_preserves_foreign_files_and_reports_publish_errors";
    if crate::daemon_ops::daemon_op_cases::run_beside_sidecar(test) {
        return;
    }
    let bundle = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_owned();
    let bin = bundle.join("system-bin");
    let source = bundle.join("tamma");
    std::fs::write(&source, "fixture CLI").unwrap();
    let install = || cli_install_to(Some("usr_local_bin".into()), true, &bin);
    let result = install().unwrap();
    assert!(result.installed);
    assert_eq!(result.installed_path, "/usr/local/bin/tamma");
    assert_eq!(std::fs::read_link(bin.join("tamma")).unwrap(), source);
    std::fs::remove_file(bin.join("tamma")).unwrap();
    std::fs::write(bin.join("tamma"), "independent").unwrap();
    assert_eq!(install().unwrap_err().code, "CLI.EXISTING_BINARY");
    assert_eq!(std::fs::read(bin.join("tamma")).unwrap(), b"independent");
    std::fs::remove_dir_all(&bin).unwrap();
    std::fs::write(&bin, "not a directory").unwrap();
    assert_eq!(install().unwrap_err().code, "CLI.INSTALL_FAILED");
}

#[cfg(target_os = "linux")]
#[test]
fn appimage_install_refreshes_its_owned_copy_and_displays_the_path_hint() {
    let test="cli_install::command_tests::appimage_install_refreshes_its_owned_copy_and_displays_the_path_hint";
    if crate::daemon_ops::daemon_op_cases::run_beside_sidecar(test) {
        return;
    }
    let bundle = std::env::current_exe().unwrap();
    let source = bundle.with_file_name("tamma");
    let home = user_home().unwrap();
    std::env::set_var("APPIMAGE", bundle.with_file_name("fixture.AppImage"));
    std::env::set_var("PATH", bundle.parent().unwrap());
    std::fs::write(&source, b"previous").unwrap();
    let first = cli_install(None, true).unwrap();
    assert!(!first.on_path);
    assert_eq!(
        first.path_hint.as_deref(),
        Some(r#"export PATH="$HOME/.local/bin:$PATH""#)
    );
    let destination = home.join(".local/bin/tamma");
    assert!(!destination.is_symlink());
    assert_eq!(std::fs::read(&destination).unwrap(), b"previous");
    std::fs::write(&source, b"replacement").unwrap();
    assert!(cli_install(None, true).unwrap().installed);
    assert_eq!(std::fs::read(&destination).unwrap(), b"replacement");
    assert_eq!(
        std::fs::read_to_string(appimage_copy_marker(Some(&home)).unwrap())
            .unwrap()
            .trim(),
        file_fingerprint(&destination).unwrap()
    );
}

#[cfg(unix)]
#[test]
fn install_rejects_a_parentless_destination_before_staging_a_file() {
    let result = publish_unix_install(Path::new("fixture"), Path::new("/"), false, None, false);
    assert!(matches!(result,Err(UnixInstallError::ExistingForeign(p)) if p==Path::new("/")));
}

#[cfg(unix)]
#[test]
fn settings_displays_the_exact_shell_hint_for_an_unlisted_install() {
    let name="cli_install::command_tests::settings_displays_the_exact_shell_hint_for_an_unlisted_install";
    if crate::daemon_ops::daemon_op_cases::run_beside_sidecar(name) {
        return;
    }
    let source = std::env::current_exe().unwrap().with_file_name("tamma");
    std::fs::write(&source, "bundled fixture").unwrap();
    std::env::set_var("PATH", "");
    let installed = cli_install(None, true).unwrap();
    assert!(!installed.on_path);
    assert_eq!(
        installed.path_hint.as_deref(),
        Some("export PATH=\"$HOME/.local/bin:$PATH\"")
    );
    assert_eq!(
        std::fs::read_link(user_home().unwrap().join(".local/bin/tamma")).unwrap(),
        source
    );
}

#[cfg(unix)]
#[test]
fn bundled_cli_without_a_home_returns_the_install_location_error() {
    let test =
        "cli_install::command_tests::bundled_cli_without_a_home_returns_the_install_location_error";
    if crate::daemon_ops::daemon_op_cases::run_beside_sidecar(test) {
        return;
    }
    let bin = std::env::current_exe().unwrap().with_file_name("tamma");
    std::fs::write(&bin, "fixture").unwrap();
    std::env::remove_var("HOME");
    let err = cli_install(None, true).unwrap_err();
    assert_eq!(err.code, "CLI.INVALID_PATH");
    assert!(err.message.contains("home directory"));
}
