//! Probe actual fixture executables and check the response consumed by the settings panel.
use super::*;
use serde_json::json;

#[cfg(unix)]
fn program(path: &Path, body: &str) {
    // Written so that nothing (not even a child another test forks) holds it open for writing:
    // a refused exec must never stand in for the probe's own answer.
    tamma_core::spawn_retry::write_executable(path, format!("#!/bin/sh\n{body}\n")).unwrap();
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
    assert_eq!(
        failed["auth_detail"],
        "`--version` failed (exit code 19): release"
    );
    assert!(failed.get("version").is_none());
    tamma_core::spawn_retry::write_executable(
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

/// The app's own check logs where it looked, once per change: one `provider lookup` entry in
/// its log with each place tried as an array, the same check again adds nothing, and no
/// variable's value (a key, a token) is in it.
#[cfg(unix)]
#[test]
fn the_app_logs_where_it_looked_once_per_change_without_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = home.join("logs").join(LOOKUP_LOG_FILE);
    set_lookup_log(log.clone());
    // Shaped like a key, built here so no scanner reads it as a real one.
    let secret = ["sk-", "ant-api03-", &"desktoplookup".repeat(3)].concat();
    let env = vec![
        ("PATH".into(), format!("{}:relative/bin", bin.display())),
        ("HOME".into(), home.display().to_string()),
        ("ANTHROPIC_API_KEY".into(), secret.clone()),
    ];
    let entries = || -> Vec<serde_json::Value> {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            // Other tests check Claude in their own folders meanwhile: only this one's.
            .filter(|l: &serde_json::Value| {
                l["fields"]["driver"] == "claudeAgent"
                    && l["fields"]["tried"].as_array().is_some_and(|t| {
                        let mine = bin.display().to_string();
                        t.iter()
                            .any(|s| s["path"].as_str().is_some_and(|p| p.starts_with(&mine)))
                    })
            })
            .collect()
    };

    let missing = detect_driver_in_env("claudeAgent", None, &env, 1);
    assert!(!missing.installed);
    assert_eq!(
        missing.auth_detail,
        "`claude` wasn't found on this computer. If it's installed, choose the file."
    );
    // The desktop host's copy of the text stays the daemon's, word for word.
    assert_eq!(
        missing.auth_detail,
        tamma_providers::detect::not_found_detail("claude")
    );
    detect_driver_in_env("claudeAgent", None, &env, 2);
    let logged = entries();
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!(logged[0]["level"], "WARN");
    assert_eq!(logged[0]["fields"]["message"], "provider lookup");
    assert_eq!(logged[0]["fields"]["outcome"], "not found");
    let tried = logged[0]["fields"]["tried"].as_array().expect("an array");
    let result_for = |tried: &[serde_json::Value], path: &str| {
        tried
            .iter()
            .find(|t| t["path"] == path)
            .unwrap_or_else(|| panic!("{path} not in {tried:?}"))["result"]
            .clone()
    };
    assert_eq!(result_for(tried, &bin.display().to_string()), "not found");
    assert_eq!(
        result_for(tried, "relative/bin"),
        "skipped: not a full path on this computer (relative, a network share or a device)"
    );

    // Installed since: logged once more, ending where it was found.
    program(&bin.join("claude"), "echo '2.3.4 (Claude Code)'");
    detect_driver_in_env("claudeAgent", None, &env, 3);
    detect_driver_in_env("claudeAgent", None, &env, 4);
    let logged = entries();
    assert_eq!(logged.len(), 2, "{logged:?}");
    assert_eq!(logged[1]["level"], "INFO");
    assert_eq!(logged[1]["fields"]["outcome"], "found; version 2.3.4");
    let tried = logged[1]["fields"]["tried"].as_array().unwrap();
    assert_eq!(tried.last().unwrap()["result"], "found");

    let text = std::fs::read_to_string(&log).unwrap();
    assert!(!text.contains(&secret), "{text}");
    assert!(!text.contains("ANTHROPIC_API_KEY"), "{text}");
}

/// The app reads the live `Path` from the registry (the person's and the machine's): built as
/// the app builds it ([`init_tool_lookup`]) but started with only the system folders on `PATH`,
/// every usable registry folder is in the tool `PATH`. It fails if reading the registry does.
/// Folders are compared as Windows compares them (`…\dotnet\` is `…\DotNet`).
#[cfg(windows)]
#[test]
fn windows_lookups_read_the_registry_path() {
    let root = std::env::var("SystemRoot").unwrap();
    let system_only = format!(r"{root}\system32;{root}");
    let excluded = tamma_core::tool_path::excluded_roots();
    let resolver = tamma_core::tool_path::Resolver::from_vars(
        |k| {
            if k.eq_ignore_ascii_case("PATH") {
                Some(system_only.clone())
            } else {
                std::env::var(k).ok()
            }
        },
        &excluded,
        Some(std::sync::Arc::new(tamma_core::tool_path::SystemRegistry)),
    )
    .expect("a resolver on Windows");
    let merged = resolver.resolve().entries;
    let registry =
        tamma_core::tool_path::registry_path(&tamma_core::tool_path::SystemRegistry, &|k| {
            std::env::var(k).ok()
        })
        .expect("the registry's Path");
    let usable: Vec<PathBuf> = tamma_core::tool_path::split(&registry)
        .into_iter()
        .map(|d| tamma_core::tool_path::normalized_entry(&d))
        .filter(|d| tamma_core::tool_path::usable_entry(d, &excluded))
        .filter(|d| {
            !tamma_core::tool_path::same_entry(d, Path::new(&format!(r"{root}\system32")))
                && !tamma_core::tool_path::same_entry(d, Path::new(&root))
        })
        .collect();
    assert!(!usable.is_empty(), "{registry}");
    for dir in usable {
        assert!(
            merged
                .iter()
                .any(|m| tamma_core::tool_path::same_entry(m, &dir)),
            "{} missing from {merged:?}",
            dir.display()
        );
    }
    // The app's own tool PATH holds them too.
    init_tool_lookup();
    let env = lookup_env();
    let path = env
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
        .map(|(_, v)| tamma_core::tool_path::split(v))
        .expect("a PATH");
    for dir in &merged {
        assert!(
            path.iter()
                .any(|p| tamma_core::tool_path::same_entry(p, dir)),
            "{} missing from {path:?}",
            dir.display()
        );
    }
}

/// The real Claude Code, installed by the "Provider detection (Windows)" job into
/// `CLAUDE_INSTALL_DIR` (a folder not on this test's `PATH`), found and run by the app's own
/// check exactly as Settings calls it, with where it looked in the app's log. In the
/// `npm-custom-prefix` and `native-registry-only` legs only the registry names the folder.
#[cfg(windows)]
#[test]
#[ignore = "requires Claude Code installed by the Windows CI job"]
fn windows_claude_installed_by_ci_is_found_and_run() {
    let dir = PathBuf::from(std::env::var("CLAUDE_INSTALL_DIR").expect("CLAUDE_INSTALL_DIR"));
    let inherited = std::env::var("PATH").unwrap_or_default();
    assert!(
        !tamma_core::tool_path::split(&inherited).iter().any(
            |p| tamma_core::tool_path::same_entry(
                &tamma_core::tool_path::normalized_entry(p),
                &dir
            )
        ),
        "the test's own PATH must not name {}",
        dir.display()
    );
    let logs = tempfile::tempdir().unwrap();
    let log = logs.path().join(LOOKUP_LOG_FILE);
    init_tool_lookup();
    set_lookup_log(log.clone());
    let env = lookup_env();
    let det = detect_driver_in_env("claudeAgent", None, &env, 1);
    println!("{det:?}");
    assert!(det.installed, "{det:?}");
    let found = det.binary_path.clone().expect("a path");
    assert!(
        found
            .to_ascii_lowercase()
            .starts_with(&dir.display().to_string().to_ascii_lowercase()),
        "found {found}, not in {}",
        dir.display()
    );
    assert!(
        det.version
            .as_deref()
            .is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit())),
        "{det:?}"
    );
    let text = std::fs::read_to_string(&log).expect("the app's log");
    println!("desktop log: {text}");
    let entry: serde_json::Value = text
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .find(|l| l["fields"]["driver"] == "claudeAgent")
        .expect("a provider lookup entry");
    assert!(entry["fields"]["outcome"]
        .as_str()
        .unwrap()
        .starts_with("found; version "));
    let tried = entry["fields"]["tried"].as_array().expect("an array");
    assert_eq!(tried.last().unwrap()["result"], "found", "{entry}");
}

/// A program whose first start waits longer than the first try allows (the antivirus scan of
/// a fresh download): Desktop's own check runs it again once and reads its version.
#[cfg(unix)]
#[test]
fn a_version_check_that_times_out_on_a_first_start_is_tried_again_once() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let warm = dir.path().join("warm");
    let cold = dir.path().join("cold");
    program(
        &cold,
        &format!(
            // The marker first: a first try stopped before it would make the retry the slow one.
            "if [ ! -e '{w}' ]; then : > '{w}'; echo run >> '{r}'; exec sleep 5; fi\necho run >> '{r}'\necho 1.2.3",
            r = runs.display(),
            w = warm.display()
        ),
    );
    let out = run_version_probe(&cold, &[], Duration::from_secs(1)).unwrap();
    assert!(!out.timed_out);
    assert_eq!(
        parse_cli_version(&out.stdout, &out.stderr, out.success).as_deref(),
        Some("1.2.3")
    );
    assert_eq!(std::fs::read_to_string(&runs).unwrap().lines().count(), 2);
}
