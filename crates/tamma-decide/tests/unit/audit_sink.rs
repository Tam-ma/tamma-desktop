use super::*;

#[test]
fn audit_reader_sees_events_before_and_after_an_interrupted_writer() {
    let sink = CollectingAuditSink::new();
    let first = AuditEvent::read_only_summary("p", "r", "fs.read", "Read", 10, 50, 1);
    let second = AuditEvent::read_only_summary("p", "r", "fs.read", "Read", 10, 50, 2);
    sink.emit(&first);
    let stop = std::panic::catch_unwind(|| {
        let _locked = sink.events.lock().unwrap();
        panic!("interrupted audit access")
    });
    assert!(stop.is_err());
    sink.emit(&second);
    let saved = sink.events();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0].to_payload(), first.to_payload());
    assert_eq!(saved[1].to_payload(), second.to_payload());
}
