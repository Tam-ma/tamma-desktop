/// Drops a fresh fixture's lock guard during unwinding to simulate its owner stopping.
pub(crate) fn interrupt_lock_owner<G>(acquire: impl FnOnce() -> G) {
    let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = acquire();
        panic!("fixture worker interrupted");
    }));
    assert!(interrupted.is_err());
}
