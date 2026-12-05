use super::*;
use tamma_core::StateRoot;

use crate::test_support::poison;

#[test]
fn a_worker_failure_preserves_the_selected_run_and_the_credential_read_by_the_next_step() {
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let store = Store::open(&root, Default::default()).unwrap();
    let mut cfg = DaemonConfig::new(root);
    cfg.decision_vault = Some(Arc::new(tamma_connectors::vault::MemoryVault::new()));
    let svc = DecisionService::new(&cfg, store).with_benchmark(true);
    poison(&svc.key_cache);
    svc.initialize();
    assert_eq!(svc.key_status().unwrap(), (false, None));
    svc.update(Some(Secret::new("fixture-only-4312").unwrap()))
        .unwrap();
    assert_eq!(svc.cached_key().unwrap().expose(), "fixture-only-4312");
    assert_eq!(svc.key_status().unwrap(), (true, Some("4312".into())));
    svc.update(None).unwrap();
    assert_eq!(svc.verify_key().unwrap(), (false, "missing"));
    assert!(svc.cached_key().is_none());

    poison(&svc.runs);
    let full: RunJev = serde_json::from_value(json!({})).unwrap();
    let private: RunJev = serde_json::from_value(json!({"context_mode":"abstract"})).unwrap();
    svc.start_run("first", &full).unwrap();
    svc.start_run("second", &full).unwrap();
    svc.start_run("first", &private).unwrap();
    svc.enter_run(Some("second"));
    assert_eq!(svc.context_mode(None), ContextMode::Full);
    assert_eq!(svc.context_mode(Some("first")), ContextMode::Abstract);
    assert_eq!(
        svc.jev_calls("first").unwrap()["settings"]["context_mode"],
        "abstract"
    );
    svc.enter_run(Some("first"));
    assert_eq!(svc.context_mode(None), ContextMode::Abstract);
    svc.enter_run(None);
    assert!(svc.benchmark_run(None).is_none());
}
