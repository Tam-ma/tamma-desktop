#![allow(clippy::unwrap_used)]
use tamma_decide::env_floor::*;
use tamma_decide::matrix::host_disk::hermetic_env_os;

#[test]
fn discovery_reads_the_selected_home_and_ordered_kube_files() {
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
    let _env = hermetic_env_os([
        ("HOME", tmp.path().as_os_str().to_owned()),
        ("USERPROFILE", tmp.path().as_os_str().to_owned()),
        ("KUBECONFIG", std::env::join_paths(files).unwrap()),
    ]);
    assert_eq!(discover_ssh_hosts(), ["first", "second"]);
    assert_eq!(discover_kube_contexts(), ["one", "two"]);
    assert_eq!(kube_current_context().as_deref(), Some("one"));
    assert!(Ambient::from_process(true).kube_env);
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

/// No test in this binary pins the state root (`environment_labels_pinned.rs` does, in its own
/// process), so the default profile is read: `$TAMMA_HOME`, or `.tamma` in the home folder
/// `HOME` or, without it, `USERPROFILE` names.
#[test]
fn labels_and_discovery_use_the_default_profile_until_a_state_root_is_pinned() {
    let tmp = tempfile::tempdir().unwrap();
    let kube = tmp.path().join(".kube");
    std::fs::create_dir(&kube).unwrap();
    std::fs::write(
        kube.join("config"),
        "contexts:\n- name: sample\ncurrent-context: sample\n",
    )
    .unwrap();
    let canonical = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let explicit_root = tmp.path().join("state");
    for home in ["HOME", "USERPROFILE"] {
        for explicit in [None, Some(explicit_root.as_path())] {
            let mut vars = vec![
                (home, tmp.path().as_os_str()),
                ("XDG_CONFIG_HOME", kube.as_os_str()),
            ];
            if let Some(root) = explicit {
                vars.push(("TAMMA_HOME", root.as_os_str()));
            }
            let _env = hermetic_env_os(vars);
            let root = explicit.map_or_else(|| tmp.path().join(".tamma"), |r| r.to_path_buf());
            assert_eq!(labels_path(), Some(root.join(LABELS_FILE)), "{home}");
            let ctx = tamma_decide::matrix::MatchContext::default()
                .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known());
            assert_eq!(ctx.home_dir.as_deref(), Some(canonical.as_path()), "{home}");
            assert_eq!(
                ctx.xdg_config_home.as_deref(),
                Some(canonical.join(".kube").as_path())
            );
            assert_eq!(discover_kube_contexts(), ["sample"]);
            assert_eq!(kube_current_context().as_deref(), Some("sample"));
            assert!(live_command_floor("kubectl get pods", Place::default()).is_some());
        }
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
