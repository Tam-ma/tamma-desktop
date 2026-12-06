//! Probe actual fixture executables and check the response consumed by the settings panel.
use super::*;
use serde_json::json;

#[cfg(unix)]
fn program(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(unix)]
#[test]
fn installed_providers_report_the_version_account_and_login_command() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let env = vec![
        ("PATH".into(), home.display().to_string()),
        ("HOME".into(), home.display().to_string()),
    ];
    let cases = [
        (
            "claudeAgent",
            "claude",
            "auth status",
            r#"{"loggedIn":true,"authMethod":" subscription ","email":" person@example.invalid "}"#,
            "authenticated",
            Some("subscription"),
            Some("person@example.invalid"),
            vec!["auth", "login"],
        ),
        (
            "codex",
            "codex",
            "login status",
            "Please log in",
            "required",
            None,
            None,
            vec!["login"],
        ),
        ("gemini", "gemini", "", "", "required", None, None, vec![]),
        (
            "cursor",
            "cursor-agent",
            "status",
            "Session active",
            "authenticated",
            None,
            None,
            vec!["login"],
        ),
        (
            "opencode",
            "opencode",
            "auth list",
            "one configured provider",
            "authenticated",
            Some("opencode"),
            None,
            vec!["auth", "login"],
        ),
        ("pi", "pi", "", "", "unknown", None, None, vec![]),
        (
            "antigravity",
            "agy",
            "models",
            "service unavailable",
            "unknown",
            None,
            None,
            vec!["acp", "--login"],
        ),
    ];
    assert_eq!(
        cases.iter().map(|c| c.0).collect::<Vec<_>>(),
        KNOWN_CLI_DRIVERS
    );
    for (driver, name, status_args, status, state, method, email, login) in cases {
        let bin = home.join(name);
        let code = if driver == "antigravity" { 1 } else { 0 };
        program(
            &bin,
            &format!(
                r#"
[ "$MISE_OFFLINE" = 1 ] || exit 81
if [ "$*" = "--version" ]; then echo 'tool (V3.4.5+fixture)' >&2; exit 0; fi
[ "$*" = '{status_args}' ] || exit 82
printf '%s\n' '{status}'
exit {code}"#
            ),
        );
        let result = serde_json::to_value(detect_driver_in_env(driver, None, &env, 456)).unwrap();
        assert_eq!(result["driver"], driver);
        assert_eq!(result["installed"], true);
        assert_eq!(result["version"], "3.4.5+fixture");
        assert_eq!(result["binary_name"], name);
        assert_eq!(result["binary_path"], json!(bin));
        assert_eq!(result["auth_state"], state, "{driver}");
        assert_eq!(result.get("auth_method").and_then(Value::as_str), method);
        assert_eq!(result.get("auth_email").and_then(Value::as_str), email);
        let mut expected = vec![json!(bin)];
        expected.extend(login.into_iter().map(|arg| json!(arg)));
        assert_eq!(result["login_command"], json!(expected));
        assert_eq!(result["checked_at_ms"], 456);
        assert!(result.get("searched").is_none());
    }
}

#[test]
fn gemini_reports_configured_accounts_from_either_home() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let custom = dir.path().join("custom");
    std::fs::create_dir_all(home.join(".gemini")).unwrap();
    std::fs::create_dir(&custom).unwrap();
    let env = vec![
        ("HOME".into(), home.display().to_string()),
        ("GEMINI_HOME".into(), custom.display().to_string()),
    ];
    for path in [
        home.join(".gemini/google_accounts.json"),
        custom.join("oauth_creds.json"),
    ] {
        std::fs::write(&path, "{}").unwrap();
        assert_eq!(check_gemini_auth(&env).0, AuthState::Required);
        std::fs::write(&path, "fixture").unwrap();
        assert_eq!(
            check_gemini_auth(&env),
            (
                AuthState::Authenticated,
                Some("google".into()),
                "Signed in via Gemini CLI.".into()
            )
        );
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn reported_sign_in_state_handles_all_cli_response_formats() {
    let capture = |success, stdout: &str, stderr: &str| Captured {
        success,
        code: None,
        stdout: stdout.into(),
        stderr: stderr.into(),
        timed_out: false,
    };
    for key in ["loggedIn", "logged_in", "authenticated", "signedIn"] {
        let raw = json!({key:false,"subscription_type":"team","account_email":"x@example.invalid"})
            .to_string();
        let got = interpret_auth("cursor", &capture(true, &raw, ""));
        assert_eq!(
            got,
            (
                AuthState::Required,
                Some("team".into()),
                Some("x@example.invalid".into()),
                "Not signed in.".into()
            )
        );
    }
    let raw =
        json!({"loggedIn":true,"auth_method":"x".repeat(65),"accountEmail":"invalid"}).to_string();
    assert_eq!(
        interpret_auth("claudeAgent", &capture(true, &raw, "")),
        (AuthState::Authenticated, None, None, "Signed in.".into())
    );
    for msg in [
        "no authenticated integrations",
        "no credentials",
        "0 credentials",
        "no providers",
        "not logged in",
    ] {
        assert_eq!(
            interpret_auth("opencode", &capture(true, "", msg)),
            (
                AuthState::Required,
                None,
                None,
                "No OpenCode providers signed in.".into()
            )
        );
    }
    for msg in [
        "not logged in",
        "not signed in",
        "not authenticated",
        "logged out",
        "signed out",
        "no credentials",
        "login required",
        "please log in",
        "please login",
        "please sign in",
    ] {
        assert_eq!(
            interpret_auth("cursor", &capture(false, "", msg)).0,
            AuthState::Required,
            "{msg}"
        );
    }
    let mut incomplete = capture(true, "signed in", "");
    incomplete.timed_out = true;
    assert_eq!(
        interpret_auth("codex", &incomplete),
        (
            AuthState::Unknown,
            None,
            None,
            "Sign-in status check timed out.".into()
        )
    );
}

#[cfg(unix)]
#[test]
fn probe_failures_survive_the_detection_wire_format() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("fixture");
    let env = vec![("HOME".into(), dir.path().display().to_string())];
    let detect =
        || serde_json::to_value(detect_driver_in_env("codex", Some("~/fixture"), &env, 9)).unwrap();
    let missing = detect();
    assert_eq!(missing["installed"], false);
    assert!(missing.get("searched").is_none(), "{missing}");
    assert_eq!(missing["login_command"], json!(["~/fixture", "login"]));
    program(&bin, "echo release; exit 19");
    let failed = detect();
    assert_eq!(failed["auth_state"], "unknown");
    assert_eq!(failed["auth_detail"], "`--version` exited with Some(19).");
    assert!(failed.get("version").is_none());
    std::fs::write(
        &bin,
        format!("#!{}\n", dir.path().join("absent-interpreter").display()),
    )
    .unwrap();
    let absent = detect();
    assert_eq!(absent["installed"], false);
    assert!(absent.get("binary_path").is_none());
    assert!(absent["auth_detail"]
        .as_str()
        .unwrap()
        .contains("could not be started"));
    program(&bin, "/bin/rm -- \"$0\"; echo 'build 57'");
    let vanished = detect();
    assert_eq!(vanished["version"], "build 57");
    assert_eq!(vanished["auth_state"], "unknown");
    assert!(vanished["auth_detail"]
        .as_str()
        .unwrap()
        .starts_with("Could not check sign-in status"));
    program(&bin, "while :; do :; done");
    let timeout = run_probe(&bin, &[], &env, Duration::ZERO).unwrap();
    assert!(timeout.timed_out && !timeout.success);
    assert_eq!(
        run_probe(Path::new("relative"), &[], &env, Duration::ZERO)
            .err()
            .unwrap()
            .kind(),
        std::io::ErrorKind::NotFound
    );
}

#[test]
fn version_output_is_capped_and_invalid_utf8_is_readable() {
    let mut bytes = vec![b'a'; OUTPUT_CAP + 16];
    bytes[0] = 0xff;
    let text = read_stream(std::io::Cursor::new(bytes)).join().unwrap();
    assert!(text.starts_with(char::REPLACEMENT_CHARACTER));
    assert_eq!(text.chars().count(), OUTPUT_CAP);
    assert_eq!(
        parse_cli_version(&format!("\nBuild 23{}", "x".repeat(90)), "", true)
            .unwrap()
            .len(),
        64
    );
    assert_eq!(parse_cli_version("no version", "", true), None);
}

#[cfg(windows)]
#[test]
fn long_path_expands_existing_folders_and_rejects_missing_paths() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().join("folder with long name");
    std::fs::create_dir(&directory).unwrap();
    assert_eq!(
        long_path(&directory).unwrap().canonicalize().unwrap(),
        directory.canonicalize().unwrap()
    );
    assert!(long_path(&directory.join("missing")).is_none());
}

#[test]
fn missing_providers_offer_their_login_command() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let env = vec![
        ("USERPROFILE".into(), home.display().to_string()),
        ("PATH".into(), home.display().to_string()),
    ];
    let missing = "fixture-provider-that-is-not-installed";
    let info = detect_driver_in_env("cursor", Some(missing), &env, 54);
    assert!(!info.installed);
    assert_eq!(
        info.login_command,
        Some(vec![missing.to_string(), "login".into()])
    );
    for (raw, path) in [
        ("~", home.to_owned()),
        ("~\\missing", home.join("missing")),
        ("~/missing", home.join("missing")),
    ] {
        assert_eq!(expand_home_path(raw, Some(home)), path);
    }
    assert_eq!(
        expand_home_path("~/missing", None),
        PathBuf::from("~/missing")
    );
}

#[test]
fn windows_extension_lookup_returns_the_actual_candidate_in_pathext_order() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let cmd = home.join("fixture.cmd");
    let exe = home.join("fixture.exe");
    for path in [&cmd, &exe] {
        std::fs::write(path, "fixture").unwrap();
    }
    let env = vec![
        ("HOME".into(), home.display().to_string()),
        ("PATHEXT".into(), ".CMD;.EXE".into()),
    ];
    assert_eq!(
        resolve_executable_in_env("~/fixture", &env, true),
        Some(cmd)
    );
    assert_eq!(
        resolve_executable_in_env("~/fixture.exe", &env, true),
        Some(exe)
    );
    assert_eq!(
        candidate_filenames("TOOL.EXE", &windows_pathext(&env), true),
        vec!["TOOL.EXE"]
    );
}

/// The app's lookups read the live `Path` from the registry (the person's and the machine's),
/// not only the copy the app was started with: each of its folders that may be searched is in
/// the `PATH` a provider's program is looked up with.
#[cfg(windows)]
#[test]
fn windows_lookups_read_the_registry_path() {
    init_tool_lookup();
    let env = lookup_env();
    let path = env
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
        .map(|(_, v)| v.to_ascii_lowercase())
        .expect("a PATH");
    let registry =
        tamma_core::tool_path::registry_path(&tamma_core::tool_path::SystemRegistry, &|k| {
            std::env::var(k).ok()
        })
        .expect("the registry's Path");
    let excluded = tamma_core::tool_path::excluded_roots();
    let usable: Vec<String> = tamma_core::tool_path::split(&registry)
        .into_iter()
        .filter(|d| tamma_core::tool_path::usable_entry(d, &excluded))
        .map(|d| d.display().to_string().to_ascii_lowercase())
        .collect();
    assert!(!usable.is_empty(), "{registry}");
    for dir in usable {
        assert!(path.contains(&dir), "{dir} missing from {path}");
    }
}

/// The real Claude Code, installed by the Windows CI job with its native installer (into
/// `%USERPROFILE%\.local\bin`, which it doesn't add to `PATH`), found and run by the app's own
/// check exactly as Settings calls it.
#[cfg(windows)]
#[test]
#[ignore = "requires Claude Code installed by the Windows CI job"]
fn windows_claude_from_the_native_installer_is_found_and_run() {
    init_tool_lookup();
    let env = lookup_env();
    let dir = PathBuf::from(std::env::var("USERPROFILE").unwrap())
        .join(".local")
        .join("bin");
    let in_path = env
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
        .is_some_and(|(_, v)| tamma_core::tool_path::split(v).contains(&dir));
    println!("install folder on PATH: {in_path}");
    let det = detect_driver_in_env("claudeAgent", None, &env, 1);
    println!("{det:?}");
    assert!(det.installed, "{det:?}");
    assert_eq!(
        det.binary_path,
        Some(dir.join("claude.exe").display().to_string())
    );
    assert!(
        det.version
            .as_deref()
            .is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit())),
        "{det:?}"
    );
}
