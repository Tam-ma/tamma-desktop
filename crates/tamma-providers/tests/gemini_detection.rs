#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used)]
use std::{fs, os::unix::fs::PermissionsExt};
use tamma_providers::{detect::detect_driver, setup::AuthState, DriverKind};

#[test]
fn gemini_sign_in_is_detected_in_the_selected_fixture_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let program = root.join("gemini");
    fs::write(
        &program,
        "#!/bin/sh\n[ \"$1\" = --version ] && echo '0.3.1'\n",
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let home = root.join("home");
    let default = home.join(".gemini");
    let custom = root.join("separate");
    fs::create_dir_all(&default).unwrap();
    fs::create_dir_all(&custom).unwrap();
    let mut env = vec![
        ("HOME".into(), home.display().to_string()),
        ("PATH".into(), root.display().to_string()),
    ];
    let read = |env: &[(String, String)]| {
        let report = detect_driver(
            &DriverKind::Gemini,
            program.to_str(),
            env,
            Some(&root),
            123,
            &tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        assert!(report.installed);
        assert_eq!(report.version.as_deref(), Some("0.3.1"));
        (report.auth_state, report.auth_method)
    };
    assert_eq!(read(&env), (AuthState::Required, None));
    fs::write(default.join("google_accounts.json"), br#"["fixture"]"#).unwrap();
    assert_eq!(
        read(&env),
        (AuthState::Authenticated, Some("google".into()))
    );
    env.push(("GEMINI_HOME".into(), custom.display().to_string()));
    fs::write(custom.join("oauth_creds.json"), b"{}").unwrap();
    assert_eq!(read(&env), (AuthState::Required, None));
    fs::write(custom.join("oauth_creds.json"), br#"{"fixture":true}"#).unwrap();
    assert_eq!(
        read(&env),
        (AuthState::Authenticated, Some("google".into()))
    );
}
