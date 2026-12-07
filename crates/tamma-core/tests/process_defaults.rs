#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use std::{path::PathBuf, process::Command};
use tamma_core::StateRoot;

#[test]
fn default_state_root_uses_the_profile_or_reports_missing_home() {
    const CASE: &str = "TAMMA_TEST_DEFAULT_STATE_ROOT_CASE";
    if let Ok(case) = std::env::var(CASE) {
        match case.as_str() {
            "profile" => {
                let profile = PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
                let root = StateRoot::resolve().unwrap();
                assert_eq!(
                    root.path(),
                    std::fs::canonicalize(profile.join(".tamma")).unwrap()
                );
                assert!(root.logs_dir().is_dir());
            }
            "missing" => assert!(StateRoot::resolve()
                .unwrap_err()
                .to_string()
                .contains("cannot determine home directory")),
            _ => panic!("unexpected case"),
        }
        return;
    }
    let profile = tempfile::tempdir().unwrap();
    for case in ["profile", "missing"] {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "default_state_root_uses_the_profile_or_reports_missing_home",
        ])
        .env(CASE, case)
        .env_remove("TAMMA_HOME")
        .env_remove("HOME")
        .env_remove("USERPROFILE");
        if case == "profile" {
            cmd.env("USERPROFILE", profile.path());
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}

#[test]
fn preparing_a_child_without_a_cached_path_prefers_its_last_path_entry() {
    use tamma_core::tool_path::{apply_to_vars, sanitize};
    let bin = if cfg!(windows) {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32")
    } else {
        PathBuf::from("/usr/bin")
    };
    let last = bin.to_string_lossy().into_owned();
    let mut vars = vec![
        ("PATH".into(), "relative".into()),
        ("KEEP".into(), "yes".into()),
        ("Path".into(), last.clone()),
    ];
    apply_to_vars(&mut vars);
    assert_eq!(
        vars,
        [
            ("KEEP".into(), "yes".into()),
            ("PATH".into(), sanitize(&last))
        ]
    );
}

#[test]
fn manager_folders_use_the_resolvers_xdg_setting_for_mise() {
    use tamma_core::tool_path::Resolver;
    let dir = tempfile::tempdir().unwrap();
    let resolver = Resolver {
        inherited: None,
        home: None,
        shell: None,
        npm_prefix: None,
        excluded: vec![],
        shell_env: vec![],
        timeout: std::time::Duration::ZERO,
        registry: None,
        windows: None,
        manager_vars: vec![("XDG_DATA_HOME", dir.path().to_string_lossy().into_owned())],
    };
    assert!(resolver
        .known_dirs()
        .contains(&dir.path().join("mise/shims")));
}

#[test]
fn the_current_integration_binary_is_recognized_before_any_keychain_operation() {
    use tamma_core::os_keychain::{is_test_binary_path, is_test_harness};
    let exe = std::env::current_exe().unwrap();
    assert!(is_test_binary_path(&exe), "{}", exe.display());
    assert!(is_test_harness());
}

#[cfg(target_os = "macos")]
#[test]
fn a_gui_launch_chooses_the_configured_shell_or_the_default_zsh() {
    use std::path::Path;
    use tamma_core::tool_path::Resolver;
    const CASE: &str = "TAMMA_TEST_GUI_SHELL";
    if let Ok(expected) = std::env::var(CASE) {
        let resolver = Resolver::from_process(&[], None).unwrap();
        assert_eq!(resolver.shell.as_deref(), Some(Path::new(&expected)));
        return;
    }
    for shell in [Some("/bin/bash"), None] {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "a_gui_launch_chooses_the_configured_shell_or_the_default_zsh",
            ])
            .env("PATH", "/usr/bin:/bin")
            .env(CASE, shell.unwrap_or("/bin/zsh"))
            .env_remove("SHELL");
        if let Some(shell) = shell {
            child.env("SHELL", shell);
        }
        let output = child.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}

#[test]
fn registry_path_uses_the_process_folder_when_both_registry_scopes_omit_it() {
    use std::{sync::Arc, time::Duration};
    use tamma_core::tool_path::{EnvScope, LoginShell, MemoryRegistry, Resolver};

    const CASE: &str = "TAMMA_TEST_REGISTRY_PROCESS_PATH";
    if std::env::var_os(CASE).is_none() {
        let folder = tempfile::tempdir().unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "registry_path_uses_the_process_folder_when_both_registry_scopes_omit_it",
            ])
            .env(CASE, folder.path())
            .env("TAMMA_TEST_INSTALL_FOLDER", folder.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        return;
    }
    let registry = Arc::new(MemoryRegistry::default());
    registry.set(EnvScope::User, "Path", "%TAMMA_TEST_INSTALL_FOLDER%", true);
    let resolver = Resolver {
        inherited: None,
        home: None,
        shell: None,
        npm_prefix: None,
        excluded: vec![],
        shell_env: vec![],
        timeout: Duration::ZERO,
        registry: Some(registry),
        windows: None,
        manager_vars: vec![],
    };
    let folder = std::env::var(CASE).unwrap();
    assert!(matches!(resolver.resolve().login_shell, LoginShell::Found(value) if value == folder));
}
