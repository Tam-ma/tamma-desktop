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
