//! Pins the state root for the whole process (`set_state_root`), so it runs in a binary of its
//! own: `environment_labels.rs` reads the default profile.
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
