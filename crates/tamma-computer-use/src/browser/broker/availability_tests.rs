use super::*;
use crate::{memory_sink, ManualClock};
#[test]
fn missing_adapter_and_closed_session_have_distinct_results() {
    let dir = tempfile::tempdir().unwrap();
    let profiles = Arc::new(ProfileRegistry::open(dir.path()).unwrap());
    let mut broker = BrowserBroker::new(
        profiles,
        vec![],
        Auditor::new(memory_sink().0, Arc::new(ManualClock::new(0))),
    );
    let kind = BackendKind::WryChild;
    broker.backends.remove(&kind);
    let caps = broker.backend_capabilities(kind);
    assert_eq!(caps.backend, kind);
    assert!(!caps.available);
    let error = broker.opened_session("closed", caps).unwrap_err();
    assert_eq!(error.kind, crate::ErrorKind::NotFound);
    assert_eq!(error.message, "session closed");
}
