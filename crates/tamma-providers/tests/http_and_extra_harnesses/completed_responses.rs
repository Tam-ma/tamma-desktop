use super::*;

#[test]
fn terminal_responses_supply_missing_text_without_replaying_streamed_text() {
    for terminal in ["response.completed", "response.incomplete"] {
        for streamed in [false, true] {
            let mut chunks = Vec::new();
            if streamed {
                chunks.push(sse_event(
                    "response.output_text.delta",
                    &json!({"type":"response.output_text.delta","delta":"live"}),
                ));
            }
            let response = json!({"id":"fixture-response","output":[
                {"type":"reasoning","content":[{"type":"output_text","text":"internal"}]},
                {"type":"message"},
                {"type":"message","content":[{"type":"output_text","text":"first "},{"type":"refusal","refusal":"skip"}]},
                {"type":"message","content":[{"type":"output_text","text":"second"}]}
            ]});
            chunks.push(sse_event(
                terminal,
                &json!({"type":terminal,"response":response}),
            ));
            let (base, _rx) = serve(vec![Canned::sse(chunks)]);
            let (_dir, ctx) = mk_ctx("openaiApi", json!({"base_url":base}), Some(CANARY));
            let (sink, exec) = collecting();
            let outcome = http_driver(HttpApi::OpenAi)
                .run_turn_streaming(&ctx, &req("fixture", "hello"), &exec)
                .unwrap();
            let expected = if streamed { "live" } else { "first second" };
            assert_eq!(outcome.output, expected);
            assert_eq!(outcome.usage_id.as_deref(), Some("fixture-response"));
            let displayed: String = sink
                .events()
                .into_iter()
                .filter_map(|event| match event {
                    TurnEvent::TextDelta { text } => Some(text),
                    _ => None,
                })
                .collect();
            assert_eq!(displayed, expected);
        }
    }
}

#[cfg(unix)]
#[test]
fn official_login_classifies_exits_and_exposes_only_the_device_instructions() {
    use tamma_providers::setup::{run_cli_login, LoginProgress};
    let (_dir, ctx) = mk_ctx("codex", json!({}), None);
    for (script, expected) in [
        (
            "echo https://example.invalid/device; echo ABCD-EFGH >&2",
            None,
        ),
        (
            "echo 'unknown command' >&2; exit 2",
            Some(ErrorKind::Unsupported),
        ),
        (
            "echo 'could not finish' >&2; exit 1",
            Some(ErrorKind::AuthExpired),
        ),
    ] {
        let progress = std::cell::RefCell::new(Vec::<LoginProgress>::new());
        let result = run_cli_login(
            &ctx,
            "/bin/sh",
            &["-c".into(), script.into()],
            &TurnControl::new(),
            Duration::from_secs(5),
            &|p| progress.borrow_mut().push(p),
        );
        match expected {
            Some(kind) => assert_eq!(result.unwrap_err().kind, kind),
            None => {
                let outcome = result.unwrap();
                assert!(!outcome.verified);
                let progress = progress.into_inner();
                let last = progress.last().unwrap();
                assert_eq!(
                    last.verification_uri.as_deref(),
                    Some("https://example.invalid/device")
                );
                assert_eq!(last.user_code.as_deref(), Some("ABCD-EFGH"));
            }
        }
    }
}

#[test]
fn response_stream_failures_reach_the_host_with_their_specific_retry_class() {
    for (code, kind) in [
        ("authentication_error", ErrorKind::AuthExpired),
        ("permission_error", ErrorKind::AuthExpired),
        ("invalid_api_key", ErrorKind::AuthExpired),
        ("context_length_exceeded", ErrorKind::ContextOverflow),
        ("insufficient_quota", ErrorKind::QuotaExhausted),
        ("billing_error", ErrorKind::QuotaExhausted),
        ("rate_limit_error", ErrorKind::RateLimited),
        ("overloaded", ErrorKind::Unavailable),
        ("server_error", ErrorKind::Unavailable),
        ("api_error", ErrorKind::Unavailable),
        ("unrecognized", ErrorKind::Unknown),
    ] {
        for event in ["response.failed", "error"] {
            let detail = json!({"code":code,"message":"fixture failure"});
            let frame = if event == "error" {
                json!({"type":event,"error":detail})
            } else {
                json!({"type":event,"response":{"error":detail}})
            };
            let (err, sink) = run_error(
                "openaiApi",
                HttpApi::OpenAi,
                Canned::sse(vec![sse_event(event, &frame)]),
            );
            assert_eq!(err.kind, kind, "{code}");
            assert!(matches!(sink.events().last(),Some(TurnEvent::TurnFailed(e)) if e.kind==kind));
        }
    }
}

#[test]
fn setup_readiness_tracks_each_http_endpoints_actual_requirements() {
    use tamma_providers::setup::{setup_report, AuthState, AuthStatus};
    for (wire, paid) in [
        ("openaiApi", true),
        ("anthropicApi", true),
        ("openrouter", true),
        ("ollama", false),
        ("lmstudio", false),
    ] {
        for valid in [false, true] {
            for bound in [false, true] {
                for verified in [false, true] {
                    let url = if valid {
                        "http://127.0.0.1:3000"
                    } else {
                        "invalid"
                    };
                    let (_dir, ctx) =
                        mk_ctx(wire, json!({"base_url":url}), bound.then_some(CANARY));
                    let state = if !verified {
                        AuthState::Required
                    } else if paid {
                        AuthState::Authenticated
                    } else {
                        AuthState::NotNeeded
                    };
                    let health = tamma_providers::driver::HealthReport {
                        status: HealthStatus::Healthy,
                        version: None,
                        detail: "test".into(),
                    };
                    let report = setup_report(
                        &ctx,
                        &health,
                        AuthStatus::new(
                            state,
                            if verified {
                                "endpoint answered"
                            } else {
                                "fixture"
                            },
                        ),
                    );
                    let step = |id: &str| report.steps.iter().find(|s| s.id == id).map(|s| s.done);
                    assert_eq!(step("endpoint"), Some(valid));
                    assert_eq!(step("bind_credential"), paid.then_some(bound));
                    assert_eq!(step("validate"), paid.then_some(verified));
                    assert_eq!(
                        report.ready,
                        verified && valid && (!paid || bound),
                        "{wire}: {:?}",
                        report.steps
                    );
                    assert_eq!(report.endpoint.unwrap().base_url.is_some(), valid);
                }
            }
        }
    }
}

#[test]
fn model_discovery_distinguishes_an_interrupted_body_from_invalid_catalog_json() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    for (length, kind, detail) in [
        (40, ErrorKind::Unavailable, "the response stream broke"),
        (2, ErrorKind::Unknown, "the endpoint returned invalid JSON"),
    ] {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut lines = BufReader::new(&stream).lines();
            let request = lines.next().unwrap().unwrap();
            for line in lines {
                if line.unwrap().is_empty() {
                    break;
                }
            }
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\nxx"
            )
            .unwrap();
            request
        });
        let (_dir, ctx) = mk_ctx("ollama", json!({"base_url":url}), None);
        let err = http_driver(HttpApi::Ollama)
            .discover_models(&ctx)
            .unwrap_err();
        assert_eq!(server.join().unwrap(), "GET /api/tags HTTP/1.1");
        assert_eq!(err.kind, kind);
        assert_eq!(err.message, detail);
    }
}

#[test]
fn chat_error_shapes_deliver_the_correct_terminal_reason_to_routing() {
    for (value, kind, detail) in [
        (
            json!({"code":"billing_error","message":"quota reached"}),
            ErrorKind::QuotaExhausted,
            "quota reached",
        ),
        (
            json!({"type":"authentication_error","message":"sign in"}),
            ErrorKind::AuthExpired,
            "sign in",
        ),
        (
            json!({"code":702,"message":"fixture error"}),
            ErrorKind::Unknown,
            "702",
        ),
        (
            json!("fixture failure"),
            ErrorKind::Unknown,
            "fixture failure",
        ),
        (
            json!({}),
            ErrorKind::Unknown,
            "the stream reported an error",
        ),
    ] {
        for (wire, api) in [
            ("openrouter", HttpApi::OpenRouter),
            ("lmstudio", HttpApi::LmStudio),
        ] {
            let (err, sink) = run_error(
                wire,
                api,
                Canned::sse(vec![sse_data(&json!({"error":value}))]),
            );
            assert_eq!(err.kind, kind);
            assert!(err.message.contains(detail));
            assert!(err.outcome_uncertain);
            assert!(matches!(sink.events().last(),Some(TurnEvent::TurnFailed(e)) if e == &err));
        }
    }
}
