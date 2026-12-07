use super::*;

#[test]
fn long_cooldowns_are_returned_and_truncated_bodies_report_an_interrupted_response() {
    for short in [false, true] {
        let mut exchange = Exchange::new("GET /user", "fake.test", "fixture", json!({"ok":true}));
        if short {
            exchange.missing_bytes = 6;
        } else {
            exchange.status = 429;
            exchange.headers = "Retry-After: 8\r\n".into();
        }
        let (transport, server) = replay(vec![exchange]);
        let request = HttpRequest {
            method: "GET".into(),
            url: "https://fake.test/user".into(),
            headers: vec![("Authorization".into(), "fixture".into())],
            body: None,
        };
        let result = transport.send(&request);
        if short {
            assert!(
                matches!(result,Err(TransportError::LostAfterSend(m)) if m.contains("interrupted"))
            );
        } else {
            assert!(result.is_ok_and(|r| r.status == 429 && r.header("retry-after") == Some("8")));
        }
        server.join().unwrap();
    }
}

#[test]
fn invalid_client_configuration_is_reported_as_offline() {
    assert!(
        matches!(build_client(builder().user_agent("invalid\nvalue")),Err(TransportError::Offline(m)) if m=="HTTPS client unavailable")
    );
}
