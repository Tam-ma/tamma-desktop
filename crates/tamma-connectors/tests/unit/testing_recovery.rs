use super::*;

#[test]
fn interrupted_fake_workers_keep_queued_responses_and_request_history() {
    let fake = FakeProviders::new();
    crate::poison_test_lock(&fake.state);
    fake.set_offline(true);
    let req = HttpRequest {
        method: "GET".into(),
        url: "https://fixture.invalid/resource".into(),
        headers: vec![],
        body: None,
    };
    assert!(matches!(fake.send(&req), Err(TransportError::Offline(_))));
    let script = Scripted::new();
    crate::poison_test_lock(&script.queue);
    crate::poison_test_lock(&script.log);
    script.on(
        "GET",
        "resource",
        HttpResponse::json(201, &serde_json::Value::Null),
    );
    assert!(matches!(script.send(&req),Ok(r) if r.status==201));
    assert!(matches!(script.send(&req),Ok(r) if r.status==404));
    assert_eq!(script.requests().len(), 2);
}
