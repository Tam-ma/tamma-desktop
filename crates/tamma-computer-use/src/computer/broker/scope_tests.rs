use super::*;
#[test]
fn missing_scope_cannot_be_revalidated() {
    let broker = ComputerUseBroker::new(
        Arc::new(super::super::UnattachedDesktop),
        Auditor::new(crate::memory_sink().0, Arc::new(crate::ManualClock::new(0))),
        SafetyMode::ScopedLeases,
        Arc::new(AtomicBool::new(false)),
    );
    let e = broker
        .check_scope(&mut State::default(), "lost")
        .unwrap_err();
    assert_eq!(e.code, codes::LEASE_REQUIRED);
    assert_eq!(e.kind, ErrorKind::Forbidden);
}
