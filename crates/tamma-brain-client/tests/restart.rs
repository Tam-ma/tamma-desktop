//! The run list after a crash is consumed by the daemon when it advertises recoverable work.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use tamma_brain_client::{
    store::{status::*, NewRun, RunUpdate},
    BrainStore,
};

#[test]
fn recovery_interrupts_each_live_state_and_preserves_its_resume_token() {
    let home = tempfile::tempdir().unwrap();
    let store = BrainStore::open(home.path()).unwrap();
    let live = [RUNNING, AWAITING_CHILDREN, AWAITING_HUMAN];
    let stopped = [
        COMPLETED,
        ESCALATED,
        HALTED,
        CANCELLED,
        FAILED,
        ENTITLEMENT_REQUIRED,
        RETIRED,
        SUSPENDED,
        INTERRUPTED,
    ];
    for state in live.into_iter().chain(stopped) {
        assert!(store
            .insert_run(&NewRun {
                run_id: state,
                parent_run_id: None,
                depth: 0,
                workflow_id: "fixture",
                pack_version: "1",
                workflow_version: "1",
                stage_id: "stage",
                step_seq: 7,
                run_token: "initial",
                delivers_changes: None,
            })
            .unwrap());
        store
            .update_run(
                state,
                &RunUpdate {
                    status: Some(state),
                    run_token: Some("resume"),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    drop(store);
    let store = BrainStore::open(home.path()).unwrap();
    assert_eq!(store.interrupt_live_runs().unwrap(), live.len());
    assert_eq!(store.interrupt_live_runs().unwrap(), 0);
    let rows = store.runs(100, None).unwrap();
    assert_eq!(rows.len(), live.len() + stopped.len());
    for row in rows {
        let old_state = row.run_id.as_str();
        assert_eq!(is_terminal(old_state), stopped.contains(&old_state));
        assert_eq!(
            row.status,
            if live.contains(&old_state) {
                INTERRUPTED
            } else {
                old_state
            }
        );
        assert_eq!(row.run_token.as_deref(), Some("resume"));
        assert_eq!(row.step_seq, 7);
    }
}

#[test]
fn fresh_settings_use_the_advertised_default_origin() {
    let store = BrainStore::open_in_memory().unwrap();
    assert_eq!(
        store.settings().unwrap().brain_url,
        tamma_brain_client::service::default_brain_url()
    );
}
