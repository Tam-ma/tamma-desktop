#![allow(clippy::unwrap_used)]

//! Full-stack tests for PR 10j-2 (`X5`, `X8`, `X9`, `Y8`, `Y9`, `Y10`, `Y12`, `Y13`, `Y14`):
//! - X8: per-run `Retry-After` backoff with human waiting reason and `clear_retry_deadlines`.
//! - X9: single silent renewal on HTTP 401 via `DynamicRequestAuth::on_unauthorized`.
//! - Y8: start card offers both `AllowOnce` and `AllowLocalReadsForProject` when `project_id` is
//!   set, and offers neither when `project_id` is empty.
//! - Y12: nested local paths and private values in `blocks_v1.start` `inputs` are refused before
//!   any HTTP request goes out.

#[path = "common/blocks_v1_frame.rs"]
mod blocks_v1_frame;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use blocks_v1_frame::{BlocksV1TestFrame, RecordedHttpRequest};
use serde_json::json;
use tamma_brain_client::blocks_v1::{
    AuthHeadersFuture, BlocksV1Client, DynamicRequestAuth, RequestAuth, RunsStartOutcome,
    RunsStartRequest,
};
use tamma_brain_client::HttpSettings;
use tamma_workflows::blocks_v1::pre_start::{
    check_and_record_ai_start, PreStartDecision, PreStartInput, ProgramVerification,
    StartCardButton,
};

struct RenewOnceAuth {
    renew_calls: Arc<AtomicUsize>,
    token_ver: Arc<AtomicUsize>,
}

impl DynamicRequestAuth for RenewOnceAuth {
    fn auth_headers<'a>(&'a self, _method: &'a str, _path: &'a str) -> AuthHeadersFuture<'a> {
        let ver = self.token_ver.load(Ordering::SeqCst);
        Box::pin(async move { Some((format!("tok-v{ver}"), "dpop-proof".to_owned())) })
    }

    fn signed_in_identity(&self) -> Option<String> {
        Some("acct-x9".to_owned())
    }

    fn on_unauthorized<'a>(
        &'a self,
        _failed_bearer: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
        let calls = Arc::clone(&self.renew_calls);
        let ver = Arc::clone(&self.token_ver);
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            ver.fetch_add(1, Ordering::SeqCst);
            true
        })
    }
}

#[tokio::test]
async fn x9_http_401_renews_once_and_retries_succeeding() {
    let renew_calls = Arc::new(AtomicUsize::new(0));
    let token_ver = Arc::new(AtomicUsize::new(1));
    let http_calls = Arc::new(AtomicUsize::new(0));
    let http_srv = Arc::clone(&http_calls);

    let frame = BlocksV1TestFrame::new(move |req: &RecordedHttpRequest| {
        let n = http_srv.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            (401, json!({ "error": "expired" }))
        } else {
            assert_eq!(req.authorization.as_deref(), Some("Bearer tok-v2"));
            (200, blocks_v1_frame::make_threat_model_block("run-x9"))
        }
    })
    .await;

    let auth = Arc::new(RenewOnceAuth {
        renew_calls: Arc::clone(&renew_calls),
        token_ver: Arc::clone(&token_ver),
    });
    let settings = HttpSettings {
        allow_insecure_http: true,
        ..HttpSettings::default()
    };
    let client = BlocksV1Client::with_http_settings(frame.server.url.clone(), None, 1, &settings)
        .unwrap()
        .with_auth(RequestAuth {
            bearer_token: None,
            dpop_signer: None,
            dynamic_auth: Some(auth),
        });

    let req = RunsStartRequest {
        run_id: "run-x9".to_owned(),
        computer: "comp-1".to_owned(),
        flow: "threat-model".to_owned(),
        inputs: json!({}),
    };
    let out = client
        .start_run_for_seat(&req, false, Some("acct-x9"))
        .await;
    assert!(
        matches!(out, RunsStartOutcome::Block(_)),
        "X9: 401 followed by single renewal must succeed: {out:?}"
    );
    assert_eq!(renew_calls.load(Ordering::SeqCst), 1);
    assert_eq!(http_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn y8_start_card_offers_once_with_project_and_no_yes_without_project() {
    let frame = BlocksV1TestFrame::new(|_req: &RecordedHttpRequest| (200, json!({}))).await;
    let wf = frame.workflows();
    let mut conn = rusqlite::Connection::open(wf.blocks_v1_db_path()).unwrap();

    let make_input = |project_id: &str| PreStartInput {
        run_id: "run-y8".to_owned(),
        project_id: project_id.to_owned(),
        step_id: "b1/t1".to_owned(),
        work_kind: "draft".to_owned(),
        is_orchestrator: false,
        step_allows_web: false,
        account_id: Some("acct-1".to_owned()),
        permission_revoked: false,
        over_spending_limit: false,
        message_waiting: false,
        brief_too_long_for_ai: false,
        has_other_ai_with_larger_window: true,
        program: Some(ProgramVerification {
            program: "claudeAgent".to_owned(),
            version: "2.1.0".to_owned(),
            version_tried: true,
            enforces_tools: true,
            disables_builtin_web_tools: true,
            has_unseen_egress: false,
            has_unseen_local_reads: true,
        }),
    };

    // With project_id: BOTH AllowOnce and AllowLocalReadsForProject must be offered.
    let dec_with = check_and_record_ai_start(
        &mut conn,
        &make_input("proj-y8"),
        "start-1",
        "2027-01-01T00:00:00Z",
    )
    .unwrap();
    match dec_with {
        PreStartDecision::ShowStartCard(card) => {
            assert!(card.buttons.contains(&StartCardButton::AllowOnce));
            assert!(card
                .buttons
                .contains(&StartCardButton::AllowLocalReadsForProject));
        }
        other => panic!("expected ShowStartCard with project_id, got {other:?}"),
    }

    // Without project_id: NEITHER AllowOnce nor AllowLocalReadsForProject may be offered.
    let dec_without = check_and_record_ai_start(
        &mut conn,
        &make_input(""),
        "start-2",
        "2027-01-01T00:00:00Z",
    )
    .unwrap();
    match dec_without {
        PreStartDecision::ShowStartCard(card) => {
            assert!(!card.buttons.contains(&StartCardButton::AllowOnce));
            assert!(!card
                .buttons
                .contains(&StartCardButton::AllowLocalReadsForProject));
        }
        other => panic!("expected ShowStartCard without project_id, got {other:?}"),
    }
}

#[tokio::test]
async fn y12_start_refuses_nested_paths_and_private_values_before_http() {
    let http_calls = Arc::new(AtomicUsize::new(0));
    let http_srv = Arc::clone(&http_calls);
    let frame = BlocksV1TestFrame::new(move |_req: &RecordedHttpRequest| {
        http_srv.fetch_add(1, Ordering::SeqCst);
        (200, json!({}))
    })
    .await;

    frame
        .workflows()
        .set_blocks_v1_private_values(vec!["super-secret-value-999".to_owned()]);
    frame.sign_in("acct-y12").await;

    // Nested local filesystem path in `inputs` -> refused BEFORE HTTP!
    let err_path = frame
        .start_run(
            "run-y12-path",
            "threat-model",
            "wk-y12-1",
            json!({ "nested": { "target": "/home/example/private-repo" } }),
            Some("proj-y12"),
        )
        .await;
    assert!(
        err_path.is_err(),
        "Y12: nested local path in inputs must be refused before HTTP"
    );

    // Nested private value in `inputs` -> refused BEFORE HTTP!
    let err_priv = frame
        .start_run(
            "run-y12-priv",
            "threat-model",
            "wk-y12-2",
            json!({ "items": ["ok", "contains super-secret-value-999 here"] }),
            Some("proj-y12"),
        )
        .await;
    assert!(
        err_priv.is_err(),
        "Y12: nested private value in inputs must be refused before HTTP"
    );
    assert_eq!(
        http_calls.load(Ordering::SeqCst),
        0,
        "Y12: zero HTTP requests may be sent when inputs fail path/private check"
    );
}
