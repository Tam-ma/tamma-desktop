//! Engine 10 integration tests: multi-seat review steps (`seats` + `pass` + `votes`),
//! outbound vote validation, `seats` start capability, and `RunSummary.next_flow` persistence
//! without ever auto-starting the suggested flow.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_brain_client::client::{build_http, HttpSettings, RemoteWorkflowBrain};
use tamma_brain_client::device::DeviceIdentity;
use tamma_brain_client::driver::{
    CallOutcome, CallStatus, ExactCallExecutor, RemoteRunDriver, RetryPolicy, RunOutcome,
    SeatReviewOutcome, StepContext,
};
use tamma_brain_client::protocol::{
    start_capabilities, validate_outbound_votes, ExactCall, IssueContext, ModelTier, NextFlowOffer,
    NextStepRequest, ReceiptStatus, ReviewPassRule, ReviewVotes, Role, StartRunRequest,
    StepDirective, StepReceipt, CAPABILITY_SEATS, HEADER_CLIENT_CAPABILITIES, PROTOCOL_VERSION_V2,
};
use tamma_brain_client::store::BrainStore;
use tamma_core::roles::CanonicalRole;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

struct ScriptedBrain {
    url: String,
    requests: Arc<Mutex<Vec<(String, Value)>>>,
}

impl ScriptedBrain {
    async fn start(responses: Vec<Value>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let reqs_bg = requests.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = match sock.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let head = String::from_utf8_lossy(&buf[..pos]);
                            for line in head.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if buf.len() >= end + content_len {
                            break;
                        }
                    }
                }
                let Some(end) = header_end else { continue };
                let head = String::from_utf8_lossy(&buf[..end]);
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_owned();
                let body: Value =
                    serde_json::from_slice(&buf[end..end + content_len]).unwrap_or(Value::Null);
                reqs_bg.lock().unwrap().push((path, body));

                let next = queue.lock().unwrap().pop_front().unwrap_or_else(|| {
                    json!({
                        "protocol_version": "v2",
                        "run_token": "tok-end",
                        "decision": {
                            "kind": "complete",
                            "body": {
                                "run_id": "run-seats-1",
                                "steps_executed": 1,
                                "receipt_chain_hash": "a".repeat(64)
                            }
                        }
                    })
                });
                let payload = serde_json::to_vec(&next).unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.write_all(&payload).await;
            }
        });
        Self {
            url: format!("http://{addr}"),
            requests,
        }
    }

    fn take_requests(&self) -> Vec<(String, Value)> {
        self.requests.lock().unwrap().clone()
    }
}

fn seat_directive(seats: Vec<CanonicalRole>, pass: Option<ReviewPassRule>) -> StepDirective {
    StepDirective {
        step_id: "step-review-seats".into(),
        step_seq: 1,
        stage_id: "review_trio".into(),
        pack_version: "sample@1.0.0".into(),
        workflow_version: "1.0.0".into(),
        role: Role::Reviewer,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: "Review the sample widget across specialist seats.".into(),
        acceptance_checks: Vec::new(),
        exact_calls: Vec::new(),
        max_retries: 0,
        directive_hash: "b".repeat(64),
        expires_at_ms: u64::MAX,
        watermark_id: "wm-seats".into(),
        review_vote: Some(true),
        output_schema: Some("review_vote".into()),
        labels: Vec::new(),
        step_kind: None,
        narration: None,
        timeout_ms: None,
        poll_interval_ms: None,
        retry_policy: None,
        approval_policy: None,
        reads_stages: Vec::new(),
        output: None,
        hash: None,
        for_each: None,
        brief_fill: None,
        after_calls: None,
        seats,
        pass,
        count_targets: None,
        prompt: None,
    }
}

struct SeatMockExecutor {
    decisions: BTreeMap<CanonicalRole, Option<bool>>,
    seen_roles: Arc<Mutex<Vec<(usize, CanonicalRole, Role)>>>,
    finished: Arc<Mutex<Vec<(bool, ReviewVotes)>>>,
}

impl ExactCallExecutor for SeatMockExecutor {
    fn execute(&self, _ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
        panic!("seat step must dispatch through execute_seat_review");
    }

    fn execute_seat_review(
        &self,
        _ctx: &StepContext<'_>,
        seat_role: CanonicalRole,
        seat_index: usize,
        call: &ExactCall,
    ) -> SeatReviewOutcome {
        let call_role = match call {
            ExactCall::ProviderTurn { role, .. } => *role,
            other => panic!("expected ProviderTurn, got {other:?}"),
        };
        self.seen_roles
            .lock()
            .unwrap()
            .push((seat_index, seat_role, call_role));
        match self.decisions.get(&seat_role).copied().flatten() {
            Some(approved) => SeatReviewOutcome::Voted {
                approved,
                outcome: CallOutcome {
                    status: CallStatus::Succeeded,
                    review_approved: Some(approved),
                    ..Default::default()
                },
            },
            None => SeatReviewOutcome::Undecided {
                outcome: CallOutcome::blocked("seats.no_independent_provider"),
            },
        }
    }

    fn finish_seat_review(
        &self,
        _ctx: &StepContext<'_>,
        passed: bool,
        votes: ReviewVotes,
    ) -> Result<(), &'static str> {
        self.finished.lock().unwrap().push((passed, votes));
        Ok(())
    }
}

fn new_client(url: &str, store: Arc<BrainStore>) -> (tempfile::TempDir, RemoteWorkflowBrain) {
    store.set_enabled(true).unwrap();
    store.accept_workflow_consent().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let vault = tamma_brain_client::MemorySeatVault::new();
    let device = Arc::new(DeviceIdentity::load_or_create(dir.path(), &vault).unwrap());
    let http = build_http(&HttpSettings::default()).unwrap();
    let client = RemoteWorkflowBrain::new(
        http,
        url.to_owned(),
        device,
        Some(Zeroizing::new("test-seat-jwt".into())),
        store,
    );
    (dir, client)
}

fn start_response(directive: &StepDirective) -> Value {
    json!({
        "protocol_version": "v2",
        "run_id": "run-seats-1",
        "pack_version": "sample@1.0.0",
        "workflow_version": "1.0.0",
        "run_token": "tok-0",
        "directive": directive,
        "delivers_changes": false
    })
}

fn complete_response(next_flow: Option<&NextFlowOffer>) -> Value {
    let mut body = json!({
        "run_id": "run-seats-1",
        "steps_executed": 1,
        "receipt_chain_hash": "a".repeat(64),
        "outcome": "succeeded",
        "stage_id": "review_trio"
    });
    if let Some(nf) = next_flow {
        body["next_flow"] = json!(nf);
    }
    json!({
        "protocol_version": "v2",
        "run_token": "tok-final",
        "decision": {
            "kind": "complete",
            "body": body
        }
    })
}

fn start_request(req_id: &str) -> StartRunRequest {
    StartRunRequest {
        workflow_id: "sample-review".into(),
        issue: IssueContext {
            title: "Sample widget review".into(),
            summary: String::new(),
            labels: Vec::new(),
            language: None,
        },
        client_request_id: Some(req_id.into()),
        protocol_version: Some(PROTOCOL_VERSION_V2.into()),
        run_context: Some(tamma_brain_client::protocol::RunContext {
            device_id: "dev-1".into(),
            thread_id: "t-1".into(),
            project_id: None,
            request_id: None,
            origin: tamma_brain_client::protocol::RunOrigin::Chat,
        }),
        capabilities: Some(start_capabilities()),
        follow_up_of: None,
        client_facts: None,
        inputs: BTreeMap::new(),
    }
}

#[tokio::test]
async fn majority_seat_panel_tallies_votes_advertises_capability_and_offers_next_flow_without_starting(
) {
    let directive = seat_directive(
        vec![
            CanonicalRole::Reviewer,
            CanonicalRole::Tester,
            CanonicalRole::Architect,
        ],
        Some(ReviewPassRule::Majority),
    );
    let offer = NextFlowOffer {
        workflow_id: "sample-release".into(),
        version: "1.0.0".into(),
    };
    let brain = ScriptedBrain::start(vec![
        start_response(&directive),
        complete_response(Some(&offer)),
    ])
    .await;

    let store = Arc::new(BrainStore::open_in_memory().unwrap());
    let (_dir, client) = new_client(&brain.url, store.clone());
    let mut decisions = BTreeMap::new();
    decisions.insert(CanonicalRole::Reviewer, Some(true));
    decisions.insert(CanonicalRole::Tester, Some(true));
    decisions.insert(CanonicalRole::Architect, Some(false));
    let seen_roles = Arc::new(Mutex::new(Vec::new()));
    let finished = Arc::new(Mutex::new(Vec::new()));
    let exec = Arc::new(SeatMockExecutor {
        decisions,
        seen_roles: seen_roles.clone(),
        finished: finished.clone(),
    });
    let driver = RemoteRunDriver::new(client, store.clone(), exec, CancellationToken::new())
        .with_retry(RetryPolicy {
            attempts: 1,
            base: std::time::Duration::from_millis(1),
            max: std::time::Duration::from_millis(1),
        });
    let (started, inserted) = driver.start(&start_request("req-seats-1")).await.unwrap();
    assert!(inserted);
    let outcome = driver
        .drive(
            started.run_id.clone(),
            started.run_token,
            started.directive,
            0,
        )
        .await;
    assert!(matches!(outcome, RunOutcome::Completed { .. }));

    // Start capability `seats` advertised on v2 start and header.
    assert!(start_capabilities().iter().any(|c| c == CAPABILITY_SEATS));
    assert!(HEADER_CLIENT_CAPABILITIES.contains(CAPABILITY_SEATS));

    // Only one `/start` and one `/next-step`: `next_flow` is NEVER auto-started.
    let reqs = brain.take_requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].0, "/v1/workflows/start");
    assert!(reqs[0].1["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "seats"));
    assert_eq!(reqs[1].0, "/v1/workflows/next-step");

    // All three seats ran in order with their canonical roles.
    assert_eq!(
        *seen_roles.lock().unwrap(),
        vec![
            (0, CanonicalRole::Reviewer, Role::Reviewer),
            (1, CanonicalRole::Tester, Role::Tester),
            (2, CanonicalRole::Architect, Role::Architect),
        ]
    );

    // Receipt reports approved + votes summing to 3.
    let r = &reqs[1].1["receipt"];
    assert_eq!(r["status"], "succeeded");
    assert_eq!(r["result"], "approved");
    assert_eq!(r["review_approved"], true);
    assert_eq!(
        r["votes"],
        json!({"approved": 2, "rejected": 1, "undecided": 0})
    );
    assert_eq!(
        *finished.lock().unwrap(),
        vec![(
            true,
            ReviewVotes {
                approved: 2,
                rejected: 1,
                undecided: 0,
            }
        )]
    );

    // `next_flow` was persisted on the run record so the UI can offer it to the person.
    let row = store.run(&started.run_id).unwrap().unwrap();
    assert_eq!(row.next_flow, Some(offer));
}

#[tokio::test]
async fn all_pass_rule_rejects_when_any_seat_is_undecided_and_ignores_invalid_next_flow() {
    let directive = seat_directive(
        vec![
            CanonicalRole::Reviewer,
            CanonicalRole::Pentester,
            CanonicalRole::Dba,
        ],
        Some(ReviewPassRule::All),
    );
    // Invalid next_flow (whitespace/punctuation) must be dropped, never stored.
    let invalid_offer = NextFlowOffer {
        workflow_id: "bad flow id!".into(),
        version: "1.0.0".into(),
    };
    let brain = ScriptedBrain::start(vec![
        start_response(&directive),
        complete_response(Some(&invalid_offer)),
    ])
    .await;

    let store = Arc::new(BrainStore::open_in_memory().unwrap());
    let (_dir, client) = new_client(&brain.url, store.clone());
    let mut decisions = BTreeMap::new();
    decisions.insert(CanonicalRole::Reviewer, Some(true));
    decisions.insert(CanonicalRole::Pentester, Some(true));
    decisions.insert(CanonicalRole::Dba, None); // unfillable non-author seat -> undecided
    let seen_roles = Arc::new(Mutex::new(Vec::new()));
    let finished = Arc::new(Mutex::new(Vec::new()));
    let exec = Arc::new(SeatMockExecutor {
        decisions,
        seen_roles: seen_roles.clone(),
        finished: finished.clone(),
    });
    let driver = RemoteRunDriver::new(client, store.clone(), exec, CancellationToken::new())
        .with_retry(RetryPolicy {
            attempts: 1,
            base: std::time::Duration::from_millis(1),
            max: std::time::Duration::from_millis(1),
        });
    let (started, _) = driver.start(&start_request("req-seats-2")).await.unwrap();
    let outcome = driver
        .drive(
            started.run_id.clone(),
            started.run_token,
            started.directive,
            0,
        )
        .await;
    assert!(matches!(outcome, RunOutcome::Completed { .. }));

    let reqs = brain.take_requests();
    assert_eq!(reqs.len(), 2);
    let r = &reqs[1].1["receipt"];
    assert_eq!(r["status"], "succeeded");
    assert_eq!(r["result"], "rejected");
    assert_eq!(r["review_approved"], false);
    assert_eq!(
        r["votes"],
        json!({"approved": 2, "rejected": 0, "undecided": 1})
    );
    assert_eq!(
        *finished.lock().unwrap(),
        vec![(
            false,
            ReviewVotes {
                approved: 2,
                rejected: 0,
                undecided: 1,
            }
        )]
    );
    let row = store.run(&started.run_id).unwrap().unwrap();
    assert_eq!(row.next_flow, None);
}

#[tokio::test]
async fn invalid_seat_directive_rejects_upfront_with_zero_turns_and_no_votes() {
    // Duplicate seat role must be rejected before executing any seat.
    let directive = seat_directive(
        vec![CanonicalRole::Reviewer, CanonicalRole::Reviewer],
        Some(ReviewPassRule::Majority),
    );
    let brain =
        ScriptedBrain::start(vec![start_response(&directive), complete_response(None)]).await;

    let store = Arc::new(BrainStore::open_in_memory().unwrap());
    let (_dir, client) = new_client(&brain.url, store.clone());
    let seen_roles = Arc::new(Mutex::new(Vec::new()));
    let finished = Arc::new(Mutex::new(Vec::new()));
    let exec = Arc::new(SeatMockExecutor {
        decisions: BTreeMap::new(),
        seen_roles: seen_roles.clone(),
        finished: finished.clone(),
    });
    let driver = RemoteRunDriver::new(client, store, exec, CancellationToken::new()).with_retry(
        RetryPolicy {
            attempts: 1,
            base: std::time::Duration::from_millis(1),
            max: std::time::Duration::from_millis(1),
        },
    );
    let (started, _) = driver.start(&start_request("req-seats-3")).await.unwrap();
    let outcome = driver
        .drive(started.run_id, started.run_token, started.directive, 0)
        .await;
    assert!(matches!(outcome, RunOutcome::Completed { .. }));

    assert!(seen_roles.lock().unwrap().is_empty());
    assert!(finished.lock().unwrap().is_empty());
    let reqs = brain.take_requests();
    let r = &reqs[1].1["receipt"];
    assert_eq!(r["status"], "failed");
    assert!(r.get("votes").is_none());
    assert!(r.get("result").is_none());
}

#[tokio::test]
async fn next_step_client_rejects_malformed_outbound_votes() {
    assert!(validate_outbound_votes(
        ReviewVotes {
            approved: 2,
            rejected: 1,
            undecided: 0,
        },
        Some("approved"),
    )
    .is_ok());
    assert!(validate_outbound_votes(
        ReviewVotes {
            approved: 1,
            rejected: 1,
            undecided: 0,
        },
        Some("rejected"),
    )
    .is_ok());
    // Zero-total panels are rejected on outbound receipts.
    assert!(validate_outbound_votes(
        ReviewVotes {
            approved: 0,
            rejected: 0,
            undecided: 0,
        },
        Some("rejected"),
    )
    .is_err());
    // `approved` with 1/6 fails both Majority and All -> rejected.
    assert!(validate_outbound_votes(
        ReviewVotes {
            approved: 1,
            rejected: 5,
            undecided: 0,
        },
        Some("approved"),
    )
    .is_err());
    // Unanimous approval with `rejected` is inconsistent with both pass rules -> rejected.
    assert!(validate_outbound_votes(
        ReviewVotes {
            approved: 3,
            rejected: 0,
            undecided: 0,
        },
        Some("rejected"),
    )
    .is_err());
    assert!(validate_outbound_votes(
        ReviewVotes {
            approved: 0,
            rejected: 2,
            undecided: 0,
        },
        Some("approved"),
    )
    .is_err());
    assert!(validate_outbound_votes(
        ReviewVotes {
            approved: 7,
            rejected: 0,
            undecided: 0,
        },
        Some("approved"),
    )
    .is_err());
    assert!(validate_outbound_votes(
        ReviewVotes {
            approved: 1,
            rejected: 0,
            undecided: 0,
        },
        Some("progress"),
    )
    .is_err());

    // End-to-end client check: `next_step` refuses invalid votes before network I/O.
    let store = Arc::new(BrainStore::open_in_memory().unwrap());
    let (_dir, client) = new_client("http://127.0.0.1:9", store);
    let err = client
        .next_step(&NextStepRequest {
            run_token: "tok".into(),
            step_seq: 1,
            stage_id: "review_trio".into(),
            receipt: StepReceipt {
                status: ReceiptStatus::Succeeded,
                documents: Vec::new(),
                tests_passed: None,
                lint_passed: None,
                review_approved: Some(true),
                changed: None,
                notes: None,
                child_summaries: Vec::new(),
                triage: None,
                action_outcome: None,
                action_key: None,
                requirements: None,
                debug: None,
                coding: None,
                review_issues: None,
                filed_issue: None,
                executed_role: None,
                acceptance: None,
                result: None, // missing result with votes -> invalid
                report: BTreeMap::new(),
                hashes: BTreeMap::new(),
                items: None,
                calls: None,
                reason_code: None,
                votes: Some(ReviewVotes {
                    approved: 2,
                    rejected: 0,
                    undecided: 0,
                }),
                targets: None,
            },
        })
        .await
        .unwrap_err();
    assert!(
        matches!(err, tamma_brain_client::BrainClientError::Invalid(_)),
        "expected Invalid error, got {err:?}"
    );
}

#[test]
fn pass_rule_strict_majority_and_all_edge_cases() {
    // 2 seats: majority requires > 1 (so 2/2); 1/2 is rejected.
    assert!(!ReviewPassRule::Majority.passes(
        ReviewVotes {
            approved: 1,
            rejected: 1,
            undecided: 0,
        },
        2,
    ));
    assert!(ReviewPassRule::Majority.passes(
        ReviewVotes {
            approved: 2,
            rejected: 0,
            undecided: 0,
        },
        2,
    ));
    // 3 seats: 2 approved + 1 undecided passes majority, fails all.
    let two_of_three = ReviewVotes {
        approved: 2,
        rejected: 0,
        undecided: 1,
    };
    assert!(ReviewPassRule::Majority.passes(two_of_three, 3));
    assert!(!ReviewPassRule::All.passes(two_of_three, 3));
    // Mismatched total never passes.
    assert!(!ReviewPassRule::Majority.passes(two_of_three, 4));
    assert!(!ReviewPassRule::All.passes(
        ReviewVotes {
            approved: 0,
            rejected: 0,
            undecided: 0,
        },
        0,
    ));
}
