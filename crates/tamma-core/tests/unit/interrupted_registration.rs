use super::*;

#[test]
fn interrupted_registry_access_preserves_reference_counts_and_later_removal() {
    let registry = AgentPidRegistry::new();
    let first = registry.register(42);
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _locked = registry.pids.lock().unwrap();
        panic!("interrupted registry access")
    }));
    assert!(stopped.is_err());
    let second = registry.register(42);
    assert_eq!(registry.snapshot(), HashSet::from([42]));
    drop(first);
    assert!(registry.contains(42));
    drop(second);
    assert!(!registry.contains(42));
    assert!(registry.snapshot().is_empty());
}
