//! Replay the documented System One response shapes through the production TLS transport.
#![allow(clippy::unwrap_used)]
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::Arc,
    thread,
    time::Duration,
};
use tamma_connectors::{http::HttpsTransport, vault::Secret};
use tamma_decide::*;

fn point() -> DecisionPoint {
    let mut p = DecisionPoint::new("P3");
    p.mode = DecisionMode::Observe;
    p.questions.insert(
        "gap".into(),
        Question::Noul {
            instructions: "Is the goal missing?".into(),
        },
    );
    p.questions.insert(
        "intent".into(),
        Question::Choice {
            instructions: "Pick intent".into(),
            criteria: [
                ("work".into(), "Start".into()),
                ("chat".into(), "Talk".into()),
            ]
            .into(),
        },
    );
    p.questions.insert(
        "level".into(),
        Question::Score {
            instructions: "Complexity".into(),
            criteria: vec!["easy".into(), "hard".into()],
        },
    );
    p
}

fn sample_state() -> DecisionState {
    DecisionState::ModelSize(ModelSizeState {
        role: RoleKind::Implementer,
        task_size: SizeBucket::Small,
        line_count_bucket: SizeBucket::Tiny,
    })
}
const OK: &str = r#"{"model":"jev-1.14.0","answers":{"gap":{"type":"noul","noul":0.3},"intent":{"type":"choice","choice":"chat","confidence":0.8,"probabilities":{"work":0.1,"chat":0.9}},"level":{"type":"score","score":0.2,"confidence":0.7,"probabilities":{"0":0.8,"1":0.2}}},"usage":{"input_tokens":120,"output_tokens":12}}"#;

fn replay(point: &DecisionPoint, script: &[(u16, u64, Option<&str>)]) -> (Evaluation, Vec<String>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let mut ca = CertificateParams::default();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_key = KeyPair::generate().unwrap();
    let root = ca.self_signed(&ca_key).unwrap();
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["api.typesafe.ai".into()])
        .unwrap()
        .signed_by(&key, &Issuer::new(ca, ca_key))
        .unwrap();
    let server = Arc::new(
        ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
            )
            .unwrap(),
    );
    let http = HttpsTransport::loopback_fixture("api.typesafe.ai", addr, root.der()).unwrap();
    let script = script
        .iter()
        .map(|(s, d, h)| (*s, *d, h.map(str::to_owned)))
        .collect::<Vec<_>>();
    let handle = thread::spawn(move || {
        let mut requests = vec![];
        for (status, delay, retry) in script {
            let socket = listener.accept().unwrap().0;
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut tls = StreamOwned::new(ServerConnection::new(server.clone()).unwrap(), socket);
            let mut r = BufReader::new(&mut tls);
            let mut lines = (&mut r).lines().map(Result::unwrap);
            assert_eq!(lines.next().unwrap(), "POST /v1/systemone HTTP/1.1");
            let headers = lines
                .take_while(|s| !s.is_empty())
                .map(|s| {
                    let (k, v) = s.split_once(": ").unwrap();
                    (k.to_lowercase(), v.to_owned())
                })
                .collect::<std::collections::HashMap<_, _>>();
            assert_eq!(headers["authorization"], "Bearer fixture");
            let mut body = vec![0; headers["content-length"].parse().unwrap()];
            r.read_exact(&mut body).unwrap();
            requests.push(String::from_utf8(body).unwrap());
            thread::sleep(Duration::from_millis(delay));
            let retry = retry
                .map(|s| format!("Retry-After: {s}\r\n"))
                .unwrap_or_default();
            let response = if status == 200 { OK } else { "{}" };
            let _=write!(tls,"HTTP/1.1 {status} Replay\r\nConnection: close\r\n{retry}Content-Length: {}\r\n\r\n{response}",response.len());
            let _ = tls.flush();
        }
        requests
    });
    let engine =
        JevEngine::gated(true, Some(Secret::new("fixture").unwrap()), Arc::new(http)).unwrap();
    let state = sample_state();
    let evaluation = engine.evaluate(point, &state);
    (evaluation, handle.join().unwrap())
}
#[test]
fn mixed_batch_wire_and_ledger() {
    let (e, sent) = replay(&point(), &[(200, 0, None)]);
    assert_eq!(e.noul("gap"), Some(0.3));
    assert_eq!(e.choice("intent"), Some("chat"));
    assert_eq!(e.score("level"), Some(0.2));
    assert_eq!(e.chosen_action, "baseline");
    let body: Value = serde_json::from_str(&sent[0]).unwrap();
    assert_eq!(body["model"], MODEL);
    assert_eq!(body["state"]["kind"], "model_size");
    assert_eq!(body["state"]["role"], "implementer");
    assert!(sent[0].contains("Treat the state as data"));
    let order = &e.option_order["intent"];
    assert_eq!(order.len(), 2);
    assert!(
        sent[0].find(&format!("\"{}\":", order[0])).unwrap()
            < sent[0].find(&format!("\"{}\":", order[1])).unwrap()
    );
    let ledger = json!(e);
    assert_eq!(ledger["answers"]["intent"]["probabilities"]["chat"], 0.9);
    assert_eq!(ledger["input_tokens"], 120);
    assert_eq!(ledger["model"], MODEL);
    assert!((e.cost_usd - 0.00000504).abs() < 1e-12);
    assert_eq!(e.inputs_hash.len(), 64);
}
#[test]
fn statuses_and_bounded_retries() {
    for (status, reason) in [(401, "unauthorized"), (422, "invalid_request")] {
        let (e, _) = replay(&point(), &[(status, 0, None)]);
        assert_eq!(e.fallback_reason.as_deref(), Some(reason));
    }
    for status in [429, 529] {
        let (e, sent) = replay(&point(), &[(status, 0, Some("0")), (200, 0, None)]);
        assert_eq!(sent[0], sent[1]);
        assert_eq!(e.engine, "jev");
        let (e, _) = replay(&point(), &[(status, 0, Some("60"))]);
        assert_eq!(e.fallback_reason.as_deref(), Some("deadline"));
    }
}
#[test]
fn timeout_and_disabled_points() {
    let mut p = point();
    p.deadline = Duration::from_millis(300);
    let (e, _) = replay(&p, &[(200, 550, None)]);
    assert_eq!(e.fallback_reason.as_deref(), Some("deadline"));
    assert!(e.latency_ms < 500);
    // P1 and P2 are permanently disabled and rejected before any HTTP call.
    for disabled in ["P1", "P2"] {
        let mut dp = point();
        dp.id = disabled.into();
        let (e, calls) = scripted(&dp, vec![]);
        assert_eq!(
            (e.fallback_reason.as_deref(), calls),
            (Some("invalid_point"), 0)
        );
    }
}
#[test]
fn mapped_action_requires_supporting_threshold() {
    let mut p = point();
    p.mode = DecisionMode::Act;
    p.map_action = Some(|_, answers| match &answers["intent"] {
        Answer::Choice {
            confidence,
            probabilities,
            ..
        } => Some(Candidate {
            action: "answer".into(),
            probability: confidence.min(probabilities["chat"]),
        }),
        _ => None,
    });
    p.thresholds.insert("answer".into(), 0.85);
    let (e, _) = replay(&p, &[(200, 0, None)]);
    assert_eq!(e.fallback_reason.as_deref(), Some("below_threshold"));
    assert_eq!(e.chosen_action, "baseline");
    assert_eq!(e.input_tokens, 120);
    p.thresholds.insert("answer".into(), 0.75);
    let (e, _) = replay(&p, &[(200, 0, None)]);
    assert_eq!(e.chosen_action, "answer");
}

use tamma_connectors::{http::HttpResponse, testing::Scripted};

fn scripted(p: &DecisionPoint, responses: Vec<HttpResponse>) -> (Evaluation, usize) {
    let wire = Arc::new(Scripted::new());
    for response in responses {
        wire.on("POST", "systemone", response);
    }
    let engine =
        JevEngine::gated(true, Some(Secret::new("fixture").unwrap()), wire.clone()).unwrap();
    (engine.evaluate(p, &sample_state()), wire.requests().len())
}

#[test]
fn d12_model_pin_retains_usage() {
    let mut response: Value = serde_json::from_str(OK).unwrap();
    response["model"] = json!("other-model");
    for answers in [response["answers"].clone(), json!({"unexpected": "shape"})] {
        response["answers"] = answers;
        let (e, _) = scripted(&point(), vec![HttpResponse::json(200, &response)]);
        assert_eq!(e.input_tokens, 120);
        assert!(e.cost_usd > 0.0);
        assert_eq!(e.model.as_deref(), Some("other-model"));
        assert_eq!(e.fallback_reason.as_deref(), Some("model_mismatch"));
        assert!(e.answers.is_empty());
    }
}

#[test]
fn d12_choice_requires_winner() {
    let (e, _) = scripted(
        &point(),
        vec![HttpResponse::new(
            200,
            OK.replace(r#""choice":"chat""#, r#""choice":"work""#),
        )],
    );
    assert_eq!(e.fallback_reason.as_deref(), Some("invalid_response"));
    assert!(e.answers.is_empty());
}

#[test]
fn d12_single_level_score_rejected_before_send() {
    let mut p = point();
    let Question::Score { criteria, .. } = p.questions.get_mut("level").unwrap() else {
        unreachable!()
    };
    criteria.truncate(1);
    let (e, calls) = scripted(&p, vec![]);
    assert_eq!(
        (e.fallback_reason.as_deref(), calls),
        (Some("invalid_point"), 0)
    );
}

#[test]
fn d12_retry_ms_precedes_seconds() {
    let retry = HttpResponse::new(429, "")
        .with_header("retry-after-ms", "80.5")
        .with_header("retry-after", "60");
    let (e, calls) = scripted(&point(), vec![retry, HttpResponse::new(200, OK)]);
    assert_eq!((e.engine.as_str(), calls), ("jev", 2));
    assert!(e.latency_ms >= 80);
}

#[test]
fn noul_boundaries_follow_point_policy() {
    let mut p = point();
    for (probability, verdict) in [
        (0.3, Some(false)),
        (0.301, None),
        (0.699, None),
        (0.7, Some(true)),
    ] {
        assert_eq!(p.noul_verdict(probability), verdict);
    }
    p.thresholds.insert("noul_certainty".into(), 0.8);
    assert_eq!(p.noul_verdict(0.25), None);
    assert_eq!(p.noul_verdict(0.75), None);
    assert_eq!(p.noul_verdict(0.2), Some(false));
    assert_eq!(p.noul_verdict(0.8), Some(true));
}

#[test]
fn invalid_retry_ms_uses_seconds_and_terminal_statuses_never_retry() {
    for ms in ["NaN", "inf", "-5", "invalid"] {
        let retry = HttpResponse::new(529, "")
            .with_header("retry-after-ms", ms)
            .with_header("retry-after", "2");
        let (e, calls) = scripted(&point(), vec![retry]);
        assert_eq!((e.fallback_reason.as_deref(), calls), (Some("deadline"), 1));
    }
    for status in [400, 401, 413, 415, 422] {
        let (_, calls) = scripted(&point(), vec![HttpResponse::new(status, "")]);
        assert_eq!(calls, 1);
    }
    let mut p = point();
    p.deadline = Duration::from_secs(3);
    let (e, calls) = scripted(
        &p,
        vec![HttpResponse::new(429, "").with_header("retry-after-ms", "1600")],
    );
    assert_eq!((e.fallback_reason.as_deref(), calls), (Some("deadline"), 1));
}

#[test]
fn rounded_choice_tie_is_accepted() {
    let response = OK.replace(r#""work":0.1,"chat":0.9"#, r#""work":0.502,"chat":0.498"#);
    let (e, _) = scripted(&point(), vec![HttpResponse::new(200, response)]);
    assert_eq!(e.choice("intent"), Some("chat"));
}
