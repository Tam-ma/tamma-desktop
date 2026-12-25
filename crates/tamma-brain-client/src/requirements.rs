//! `desktop-requirements`: the server holds the requirements policy; every stage runs on this
//! computer. Every call but cancel needs Tamma AI on (see [`BrainService::check_can_run`]).
//! The calls here carry only opaque ids, question fingerprints, choices and the document's
//! digest: never the request text, the answers or the document (the start's issue title is
//! the fixed [`REQUEST_TITLE`]).

use crate::engine::{Engine, Route};
use crate::error::{BrainClientError, BrainResult};
use crate::protocol::{
    ActiveRunsRequest, ActiveRunsResponse, AnsweredBy, CancelRunRequest, IssueContext,
    NextStepRequest, NextStepResponse, RespondRequest, ResumeState, RunContext, StartRunRequest,
    StartRunResponse, PROTOCOL_VERSION_V2,
};
use crate::service::BrainService;

/// The server workflow that gathers a work request's requirements.
pub const DESKTOP_REQUIREMENTS_WORKFLOW_ID: &str = "desktop-requirements";
/// The workflow a finished requirements run names next.
pub const DESKTOP_ISSUE_CYCLE_WORKFLOW_ID: &str = "desktop-issue-cycle";
/// The issue title every requirements start sends (the request itself stays here).
pub const REQUEST_TITLE: &str = "Desktop request";

/// The start body of a requirements run.
pub fn start_request(context: RunContext, client_request_id: &str) -> StartRunRequest {
    StartRunRequest {
        workflow_id: DESKTOP_REQUIREMENTS_WORKFLOW_ID.to_owned(),
        issue: IssueContext {
            title: REQUEST_TITLE.to_owned(),
            summary: String::new(),
            labels: Vec::new(),
            language: None,
        },
        client_request_id: Some(client_request_id.to_owned()),
        protocol_version: Some(PROTOCOL_VERSION_V2.to_owned()),
        run_context: Some(context),
        // Requirements runs defer no review findings. A step reads the saved results of the
        // run's own stages it names (`reads_stages`).
        capabilities: Some(vec![
            crate::protocol::CAPABILITY_OPTIONAL_MAX_TURNS.to_owned(),
            crate::protocol::CAPABILITY_READS_STAGES.to_owned(),
            crate::protocol::CAPABILITY_REQUIREMENTS_SETTLED_BY.to_owned(),
        ]),
        follow_up_of: None,
        client_facts: None,
        inputs: std::collections::BTreeMap::new(),
    }
}

/// Builds the idempotency key for `POST /v1/workflows/respond`, scoped to `run_id` so two
/// runs whose waits share a per-run wait id (such as `wait-approve-1`) never collide. An
/// automatic answer has a key of its own: the server may give its wait back for the person,
/// whose same choice must not get the automatic answer's reply again.
pub fn respond_client_request_id(
    run_id: &str,
    wait_id: &str,
    choice: &str,
    answered_by: Option<AnsweredBy>,
) -> String {
    let choice = match answered_by {
        Some(AnsweredBy::User) => choice.to_owned(),
        Some(AnsweredBy::Auto) | None => format!("{choice}:auto"),
    };
    let direct = format!("{run_id}:{wait_id}:{choice}");
    if direct.len() <= 128 {
        return direct;
    }
    let digest = crate::device::sha256_hex(format!("{run_id}\0{wait_id}\0{choice}").as_bytes());
    format!("req-respond-{}", &digest[..32])
}

impl BrainService {
    /// Whether a requirements run can start on the server now (Tamma AI on, signed in, this
    /// device registered, the notice accepted) on the full Brain: Lite does not serve
    /// `desktop-requirements`, so a free seat, or a paid one that chose Lite, gathers
    /// requirements on this computer. No network I/O.
    pub fn requirements_available(&self) -> bool {
        self.check_can_use(Engine::Full).is_ok()
            && self
                .store()
                .settings()
                .is_ok_and(|s| s.route().engine() == Engine::Full)
    }

    /// `POST /v1/workflows/start` for `desktop-requirements`. `client_request_id` makes a
    /// retry return the same run.
    pub async fn requirements_start(
        &self,
        context: RunContext,
        client_request_id: &str,
    ) -> BrainResult<StartRunResponse> {
        self.check_can_use(Engine::Full)?;
        if !context.is_bounded() {
            return Err(BrainClientError::Invalid(
                "the run context has an empty or overlong id".into(),
            ));
        }
        let client = self.client()?;
        let route = client.route().await?;
        if route != Route::Full {
            return Err(BrainClientError::Invalid(
                "Tamma AI Lite does not gather requirements; they are gathered on this computer"
                    .into(),
            ));
        }
        let started = client
            .start_run_on(route, &start_request(context, client_request_id))
            .await?;
        self.report_engine(
            DESKTOP_REQUIREMENTS_WORKFLOW_ID,
            route,
            &started.run_id,
            &started.run_token,
        );
        Ok(started)
    }

    /// `POST /v1/workflows/next-step` with a stage's receipt.
    pub async fn requirements_next_step(
        &self,
        req: &NextStepRequest,
    ) -> BrainResult<NextStepResponse> {
        self.check_can_continue(Some(&req.run_token))?;
        self.client()?.next_step(req).await
    }

    /// `POST /v1/workflows/respond` with the choice and approver only (the answers stay here).
    pub async fn requirements_respond(
        &self,
        run_id: &str,
        run_token: &str,
        wait_id: &str,
        choice: &str,
        answered_by: Option<AnsweredBy>,
    ) -> BrainResult<NextStepResponse> {
        let req = RespondRequest {
            run_token: run_token.to_owned(),
            wait_id: Some(wait_id.to_owned()),
            choice: Some(choice.to_owned()),
            answer: None,
            answered_by,
            reason_code: None,
            resume_state: None,
            client_request_id: Some(respond_client_request_id(
                run_id,
                wait_id,
                choice,
                answered_by,
            )),
        };
        self.check_can_continue(Some(run_token))?;
        self.client()?.respond(&req).await
    }

    /// `POST /v1/workflows/respond` with a `resume_state`: asks where the run of a step whose
    /// answer was lost is now. A run that has ended answers with its ending.
    pub async fn requirements_resume(&self, run_token: &str) -> BrainResult<NextStepResponse> {
        let req = RespondRequest {
            run_token: run_token.to_owned(),
            wait_id: None,
            choice: None,
            answer: None,
            answered_by: None,
            reason_code: None,
            resume_state: Some(ResumeState::Interrupted),
            client_request_id: None,
        };
        self.check_can_continue(Some(run_token))?;
        self.client()?.respond(&req).await
    }

    /// `POST /v1/workflows/cancel`: the server answers `halt` with code `cancelled`. Ending a
    /// run is cleanup, so it needs only the session: it still goes out after Tamma AI is
    /// turned off.
    pub async fn requirements_cancel(&self, run_token: &str) -> BrainResult<NextStepResponse> {
        self.client()?
            .cancel_run(&CancelRunRequest {
                run_token: run_token.to_owned(),
            })
            .await
    }

    /// `POST /v1/workflows/active`: the seat's unfinished root runs, narrowed by the filters.
    pub async fn requirements_active(
        &self,
        req: &ActiveRunsRequest,
    ) -> BrainResult<ActiveRunsResponse> {
        // `/workflows/active` is served by the full Brain only.
        self.check_can_use(Engine::Full)?;
        self.client()?.active_runs(req).await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::protocol::{
        ActiveRunsResponse, Decision, DocumentKind, DocumentSummary, ReceiptStatus,
        RequirementsReceipt, RequirementsVerdict, RunOrigin, StepReceipt, WaitQuestion,
    };
    use serde_json::json;

    fn context() -> RunContext {
        RunContext {
            device_id: "dev-1".into(),
            thread_id: "t-0123".into(),
            project_id: Some("p-4567".into()),
            request_id: Some("r-89ab".into()),
            origin: RunOrigin::Chat,
        }
    }

    #[test]
    fn the_start_carries_only_ids_and_the_fixed_title() {
        let body = serde_json::to_value(start_request(context(), "req-1")).unwrap();
        assert_eq!(
            body,
            json!({
                "workflow_id": "desktop-requirements",
                "issue": {"title": "Desktop request", "summary": "", "labels": []},
                "client_request_id": "req-1",
                "protocol_version": "v2",
                "capabilities": ["optional_max_turns", "reads_stages", "requirements_settled_by"],
                "run_context": {"device_id": "dev-1", "thread_id": "t-0123",
                    "project_id": "p-4567", "request_id": "r-89ab", "origin": "chat"},
            })
        );
        crate::client::validate_start(&start_request(context(), "req-1")).unwrap();
    }

    #[test]
    fn a_run_context_needs_v2_and_bounded_ids() {
        let mut req = start_request(context(), "req-1");
        req.protocol_version = None;
        assert!(crate::client::validate_start(&req).is_err());
        let mut ctx = context();
        ctx.thread_id = String::new();
        assert!(crate::client::validate_start(&start_request(ctx, "req-1")).is_err());
        let mut ctx = context();
        ctx.device_id = "x".repeat(300);
        assert!(!ctx.is_bounded());
    }

    #[test]
    fn requirements_receipts_and_decisions_round_trip() {
        let receipt = StepReceipt {
            status: ReceiptStatus::Succeeded,
            documents: vec![DocumentSummary {
                kind: DocumentKind::Other,
                sha256: "a".repeat(64),
                byte_len: 12,
                summary: String::new(),
            }],
            requirements: Some(RequirementsReceipt {
                verdict: Some(RequirementsVerdict::Clarify),
                questions: Some(vec![WaitQuestion {
                    id: None,
                    text: "Who can export?".into(),
                    options: vec!["Admins".into()],
                }]),
                new_questions: Some(false),
                cause_unknown: None,
                settled_by: None,
            }),
            ..serde_json::from_value(json!({"status": "succeeded"})).unwrap()
        };
        let v = serde_json::to_value(&receipt).unwrap();
        assert_eq!(v["requirements"]["verdict"], "clarify");
        assert_eq!(v["requirements"]["questions"][0]["options"][0], "Admins");
        assert_eq!(
            v["documents"][0],
            json!({"kind": "other", "sha256": "a".repeat(64), "byte_len": 12})
        );
        assert!(v.get("notes").is_none());

        let wait: Decision = serde_json::from_value(json!({"kind": "await_human", "body": {
            "wait_id": "w-1", "step_seq": 3, "stage_id": "ask", "kind": "question",
            "question": "Answer the questions", "options": [{"id": "answer", "label": "Answer"}],
            "expires_at_ms": 5, "questions": [{"id": "q1", "text": "Who?", "options": ["A"]}]}}))
        .unwrap();
        let Decision::AwaitHuman(w) = wait else {
            panic!("await_human")
        };
        assert_eq!(w.questions[0].id.as_deref(), Some("q1"));

        let done: Decision = serde_json::from_value(json!({"kind": "complete", "body": {
            "run_id": "run-1", "steps_executed": 4, "receipt_chain_hash": "c",
            "document": {"kind": "other", "sha256": "a", "byte_len": 1}, "assumed": true,
            "next_workflow_id": "desktop-issue-cycle", "stage_id": "approve"}}))
        .unwrap();
        let Decision::Complete(s) = done else {
            panic!("complete")
        };
        assert_eq!(
            s.next_workflow_id.as_deref(),
            Some(DESKTOP_ISSUE_CYCLE_WORKFLOW_ID)
        );
        assert_eq!(s.assumed, Some(true));

        let halt: Decision = serde_json::from_value(
            json!({"kind": "halt", "body": {"code": "cancelled", "message": "x"}}),
        )
        .unwrap();
        assert!(
            matches!(halt, Decision::Halt(h) if h.code == crate::protocol::HaltCode::Cancelled)
        );

        let active: ActiveRunsResponse = serde_json::from_value(json!({"protocol_version": "v2",
            "runs": [{"run_id": "run-1", "workflow_id": "desktop-requirements", "stage_id": "ask",
              "waiting_for": "human", "round": 2, "wait": {"wait_id": "w-1", "stage_id": "ask",
              "kind": "question", "question": "Q", "questions": [{"text": "Who?"}]},
              "run_context": {"device_id": "dev-1", "thread_id": "t-0123", "origin": "issue"}}]}))
        .unwrap();
        assert_eq!(active.runs[0].round, 2);
        assert_eq!(active.runs[0].wait.as_ref().unwrap().questions.len(), 1);
    }

    #[test]
    fn respond_client_request_id_includes_run_id_and_stays_within_limit() {
        let person = Some(AnsweredBy::User);
        let a = respond_client_request_id("run-1", "wait-approve-1", "approve", person);
        let b = respond_client_request_id("run-2", "wait-approve-1", "approve", person);
        assert_ne!(a, b);
        assert_eq!(a, "run-1:wait-approve-1:approve");
        assert_eq!(b, "run-2:wait-approve-1:approve");

        for run in ["run-1", &"r".repeat(120)] {
            let id = |by| respond_client_request_id(run, "wait-1", "answer", by);
            assert_ne!(id(person), id(Some(AnsweredBy::Auto)));
            assert_eq!(id(None), id(Some(AnsweredBy::Auto)));
        }

        let long = respond_client_request_id(&"r".repeat(120), "wait-approve-1", "approve", person);
        assert!(long.len() <= 128, "len={}", long.len());
        assert_ne!(
            long,
            respond_client_request_id(&"s".repeat(120), "wait-approve-1", "approve", person)
        );
    }
}
