#![allow(clippy::unwrap_used)]
use tamma_decide::env_floor::*;

#[test]
fn live_floor_reads_the_saved_labels_from_the_installed_root() {
    let tmp = tempfile::tempdir().unwrap();
    set_state_root(tmp.path());
    assert_eq!(state_root().as_deref(), Some(tmp.path()));
    let path = labels_path().unwrap();
    assert_eq!(path, tmp.path().join(LABELS_FILE));
    let action = EnvAction::DbWrite;
    let labels = EnvLabels {
        targets: vec![EnvLabel {
            kind: TargetKind::Connector,
            name: "account".into(),
            environment: Environment::Dev,
            read_only_role: false,
            redacting: false,
        }],
    };
    save_labels(&path, &labels).unwrap();
    assert_eq!(
        live_connector_floor(action.action_key(), "ACCOUNT"),
        floor(action, Environment::Dev, FloorContext::default())
    );
    assert_eq!(
        live_connector_floor(action.action_key(), "unknown"),
        floor(action, Environment::Prod, FloorContext::default())
    );
    assert_eq!(live_command_floor("echo hello", Place::default()), None);
}

#[test]
fn discovery_reads_the_selected_home_and_ordered_kube_files() {
    const CHILD: &str = "TAMMA_TEST_DISCOVERY_FIXTURE";
    if std::env::var_os(CHILD).is_some() {
        assert_eq!(discover_ssh_hosts(), ["first", "second"]);
        assert_eq!(discover_kube_contexts(), ["one", "two"]);
        assert_eq!(kube_current_context().as_deref(), Some("one"));
        assert!(Ambient::from_process(true).kube_env);
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let ssh = tmp.path().join(".ssh");
    std::fs::create_dir(&ssh).unwrap();
    std::fs::write(
        ssh.join("config"),
        "Host first *.invalid\nHost FIRST second\n",
    )
    .unwrap();
    let files = ["one", "two"].map(|name| {
        let path = tmp.path().join(name);
        std::fs::write(
            &path,
            format!("contexts:\n- name: {name}\ncurrent-context: {name}\n"),
        )
        .unwrap();
        path
    });
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "discovery_reads_the_selected_home_and_ordered_kube_files",
        ])
        .env(CHILD, "1")
        .env("HOME", tmp.path())
        .env("USERPROFILE", tmp.path())
        .env("KUBECONFIG", std::env::join_paths(files).unwrap())
        .status()
        .unwrap();
    assert!(result.success());
}

#[test]
fn label_choices_use_the_same_names_as_the_persisted_environment() {
    for env in Environment::ALL {
        assert_eq!(serde_json::to_value(env).unwrap(), env.as_str());
        assert_eq!(
            serde_json::from_value::<Environment>(serde_json::json!(env.as_str())).unwrap(),
            env
        );
    }
}

#[test]
fn labels_and_discovery_use_the_default_profile_until_a_state_root_is_pinned() {
    const CHILD: &str = "TAMMA_TEST_LABELS_PROFILE";
    if let Some(profile) = std::env::var_os(CHILD) {
        let profile = std::path::PathBuf::from(profile);
        let root = if let Some(explicit) = std::env::var_os("TAMMA_HOME") {
            std::path::PathBuf::from(explicit)
        } else {
            profile.join(".tamma")
        };
        assert_eq!(labels_path(), Some(root.join(LABELS_FILE)));
        let ctx = tamma_decide::matrix::MatchContext::default();
        let canonical = tamma_core::paths::canonicalize(&profile).unwrap();
        assert_eq!(ctx.home_dir.as_deref(), Some(canonical.as_path()));
        assert_eq!(
            ctx.xdg_config_home.as_deref(),
            Some(canonical.join(".kube").as_path())
        );
        assert_eq!(discover_kube_contexts(), ["sample"]);
        assert_eq!(kube_current_context().as_deref(), Some("sample"));
        assert!(live_command_floor("kubectl get pods", Place::default()).is_some());
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let kube = tmp.path().join(".kube");
    std::fs::create_dir(&kube).unwrap();
    std::fs::write(
        kube.join("config"),
        "contexts:\n- name: sample\ncurrent-context: sample\n",
    )
    .unwrap();
    for explicit in [None, Some(tmp.path().join("state"))] {
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "labels_and_discovery_use_the_default_profile_until_a_state_root_is_pinned",
        ])
        .env(CHILD, tmp.path())
        .env_remove("KUBECONFIG")
        .env_remove("HOME")
        .env_remove("TAMMA_HOME")
        .env("USERPROFILE", tmp.path())
        .env("XDG_CONFIG_HOME", &kube);
        if let Some(root) = explicit {
            cmd.env("TAMMA_HOME", root);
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
fn label_save_failures_preserve_existing_files_and_directories() {
    let dir = tempfile::tempdir().unwrap();
    let existing = dir.path().join("existing");
    std::fs::write(&existing, "keep").unwrap();
    let labels = EnvLabels::default();
    assert!(save_labels(std::path::Path::new(""), &labels)
        .unwrap_err()
        .contains("no folder"));
    assert!(save_labels(&existing.join(LABELS_FILE), &labels).is_err());
    assert_eq!(std::fs::read_to_string(&existing).unwrap(), "keep");
    let target = dir.path().join("occupied");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("keep"), "unchanged").unwrap();
    assert!(save_labels(&target, &labels).is_err());
    assert_eq!(
        std::fs::read_to_string(target.join("keep")).unwrap(),
        "unchanged"
    );
}

#[test]
#[ignore = "BUG: an unsuccessful environment-label rename leaves a temporary copy of the labels"]
fn a_failed_label_replacement_removes_its_temporary_file() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join(LABELS_FILE);
    std::fs::create_dir(&destination).unwrap();
    assert!(save_labels(&destination, &EnvLabels::default()).is_err());
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path != &destination)
        .collect();
    assert!(
        leftovers.is_empty(),
        "temporary files left after failed replacement: {leftovers:?}"
    );
}
