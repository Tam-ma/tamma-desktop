//! A call to one of the person's added MCP servers, made through Tamma's own `tamma` server
//! (`tamma_mcp_call`), is decided by the calling turn's own approvals as
//! `mcp__<server>__<tool>` ([`ActiveTurnRegistry::decide_proxied_tool`]).
//!
//! - Tamma's listing tools (`tamma_mcp_list_servers`, `tamma_mcp_list_tools`) and the request
//!   itself (`tamma_mcp_call`) are level 0: they run at every dial with no model.
//! - A tool the action map does not know (`mcp.unclassified`) goes to the Orchestrator's
//!   model, never straight to the person. The engine decides by the levels of the actions the
//!   model names, and the model's read is remembered for the tool: the next call of it is
//!   answered with no model call.
use super::gridcalc_v0154_orchestrator_tests::Kept;
use super::judged_tests::FakeJudge;
use super::*;
use tamma_decide::approval_memory::ApprovalMemory;

/// The model's list for a call to an MCP tool that only reads.
const READS: &str =
    r#"{"parts":[{"part":1,"actions":[{"action":"mcp.read.unverified","paths":[],"hosts":[]}]}]}"#;
/// The model's list for a call to an MCP tool that changes something (85, above dial 75).
const WRITES: &str =
    r#"{"parts":[{"part":1,"actions":[{"action":"mcp.write.unverified","paths":[],"hosts":[]}]}]}"#;

fn proxied(id: &str, tool: &str, input: Value) -> ApprovalRequest {
    ApprovalRequest {
        request_id: id.into(),
        tool_name: tool.into(),
        input,
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    }
}

impl Run {
    /// An interactive turn of a coding step at `dial`, with `memory`.
    fn proxy_turn(
        &self,
        workflow: &str,
        dial: u8,
        memory: ApprovalMemory,
    ) -> (Arc<LiveTurn>, TurnExecutionContext) {
        let mut spec = serde_json::from_value::<TurnStartSpec>(json!({
            "workflow_id": workflow, "project_id": "proj", "input": "step",
        }))
        .unwrap()
        .turn_spec();
        spec.role = Some("implementer".into());
        spec.stage_id = Some("implement".into());
        spec.cwd = Some(self.root.path().to_path_buf());
        spec.approval_policy = crate::approvals::ReadPolicy {
            dial,
            worktree_edits: true,
            scratch_dir: Some(self.scratch.path().to_path_buf()),
            memory,
            ..Default::default()
        };
        let (turn, exec) = self
            .registry
            .register(
                self.engine.clone(),
                &spec,
                None,
                true,
                Duration::from_secs(2),
                None,
                None,
            )
            .unwrap();
        turn.sandbox.arm_for_tests();
        (turn, exec)
    }

    /// Decides `req` as the turn's own `tamma` server would ask for it; an ask that reaches
    /// the person is denied once carded. Returns the decision, whether a card went up and the
    /// ask's audit.
    fn proxy_ask(&self, turn: &LiveTurn, req: &ApprovalRequest) -> (ApprovalDecision, bool, Value) {
        let token = turn
            .turn_token
            .clone()
            .expect("an interactive turn has a credential");
        let before = self.audits().len();
        let mut carded_once = false;
        let decision = std::thread::scope(|s| {
            let asked = s.spawn(|| {
                self.registry
                    .decide_proxied_tool(&turn.turn_id, &token, req)
                    .expect("the turn's own credential")
            });
            while !asked.is_finished() {
                if carded(turn, &req.request_id) && !turn.lock().pending.is_empty() {
                    carded_once = true;
                    let _ = self.registry.respond(
                        &turn.turn_id,
                        &req.request_id,
                        ApprovalChoice::Deny,
                        Some("the person said no"),
                        "desktop",
                    );
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            asked.join().unwrap()
        });
        let audit = self.audits().get(before).cloned().unwrap_or(Value::Null);
        (decision, carded_once, audit)
    }
}

#[test]
fn tammas_listing_and_call_tools_run_at_level_zero_with_no_model() {
    let run = Run::new();
    let judge = FakeJudge::new(READS);
    run.judged_by(judge.clone(), Duration::from_secs(5));
    let (turn, exec) = run.proxy_turn("wf-mcp-list", 0, ApprovalMemory::default());
    for (i, tool) in [
        "mcp__tamma__tamma_mcp_list_servers",
        "mcp__tamma__tamma_mcp_list_tools",
        "mcp__tamma__tamma_mcp_call",
    ]
    .into_iter()
    .enumerate()
    {
        let req = proxied(&format!("list-{i}"), tool, json!({"server": "notes"}));
        assert_eq!(exec.decide(&req), ApprovalDecision::AllowOnce, "{tool}");
    }
    assert_eq!(judge.calls(), 0);
    assert!(turn.lock().pending.is_empty());
}

#[test]
fn an_unknown_added_tool_goes_to_the_judge_and_its_read_is_remembered() {
    let run = Run::new();
    let kept = Arc::new(Kept::default());
    let memory = ApprovalMemory::new(Some(kept.clone()));
    let judge = FakeJudge::new(READS);
    run.judged_by(judge.clone(), Duration::from_secs(5));

    // Call 1: `notes.list_notes` is on no listed server (`mcp.unclassified`, 101). It goes to
    // the Orchestrator's model, never straight to the person; the model names a read, the
    // engine allows it at dial 75, and the read is kept for the tool.
    let (turn, _exec) = run.proxy_turn("wf-mcp-1", 75, memory.clone());
    let first = proxied("mcp-1", "mcp__notes__list_notes", json!({"limit": 5}));
    let (decision, carded, audit) = run.proxy_ask(&turn, &first);
    assert_eq!(decision, ApprovalDecision::AllowOnce, "{audit:#}");
    assert!(!carded, "the person was asked: {audit:#}");
    assert_eq!(audit["routing"]["rule"], "unclear", "{audit:#}");
    assert_eq!(audit["routing"]["to"], "orchestrator", "{audit:#}");
    assert_eq!(judge.calls(), 1);
    let prompt = judge.seen.lock().unwrap()[0].prompt.clone();
    assert!(prompt.contains("mcp__notes__list_notes"), "{prompt}");
    {
        let rows = kept.rows.lock().unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].0.starts_with("judge:v1:"), "{rows:?}");
        assert!(
            !rows[0].0.contains("notes"),
            "the key is a digest: {rows:?}"
        );
    }

    // Call 2, another turn, the same tool: answered from the kept read, with no model call.
    let (turn, _exec) = run.proxy_turn("wf-mcp-2", 75, memory.clone());
    let second = proxied("mcp-2", "mcp__notes__list_notes", json!({"limit": 9}));
    let (decision, carded, audit) = run.proxy_ask(&turn, &second);
    assert_eq!(decision, ApprovalDecision::AllowOnce, "{audit:#}");
    assert!(!carded);
    assert_eq!(judge.calls(), 1, "the model was asked again: {audit:#}");
    assert_eq!(audit["remembered"]["source"], "orchestrator", "{audit:#}");

    // Another tool of the same server is its own: the model is asked about it.
    let (turn, _exec) = run.proxy_turn("wf-mcp-3", 75, memory);
    let other = proxied("mcp-3", "mcp__notes__search_notes", json!({}));
    let (decision, _, _) = run.proxy_ask(&turn, &other);
    assert_eq!(decision, ApprovalDecision::AllowOnce);
    assert_eq!(judge.calls(), 2);
}

#[test]
fn a_change_the_judge_names_above_the_dial_goes_to_the_person_and_is_not_remembered() {
    let run = Run::new();
    let kept = Arc::new(Kept::default());
    let memory = ApprovalMemory::new(Some(kept.clone()));
    let judge = FakeJudge::new(WRITES);
    run.judged_by(judge.clone(), Duration::from_secs(5));
    let (turn, _exec) = run.proxy_turn("wf-mcp-w", 75, memory);
    let req = proxied("mcp-w", "mcp__notes__add_note", json!({"text": "hello"}));
    let (decision, carded, audit) = run.proxy_ask(&turn, &req);
    assert!(!decision.is_allow(), "{audit:#}");
    assert!(carded, "a change above the dial is the person's: {audit:#}");
    assert_eq!(judge.calls(), 1, "the model mapped it first");
    assert!(kept.rows.lock().unwrap().is_empty(), "only a read is kept");
}

#[test]
fn only_the_turns_own_credential_reaches_its_approvals() {
    let run = Run::new();
    let (turn, _exec) = run.proxy_turn("wf-mcp-auth", 75, ApprovalMemory::default());
    let req = proxied("mcp-auth", "mcp__notes__list_notes", json!({}));
    assert!(run
        .registry
        .decide_proxied_tool(&turn.turn_id, "not-the-credential", &req)
        .is_none());
    assert!(run
        .registry
        .decide_proxied_tool("no-such-turn", "x", &req)
        .is_none());
    let token = turn.turn_token.clone().unwrap();
    assert!(run
        .registry
        .authenticate_proxy_turn(&turn.turn_id, &token)
        .is_some());
    // Not a stage or thread turn: its credential reaches added servers, never the
    // Orchestrator's ask or the designer's tools.
    assert!(run
        .registry
        .authenticate_running_turn(&turn.turn_id, &token)
        .is_none());
    ActiveTurnRegistry::finish(&turn, &Ok(json!({"status": "completed"})));
    assert!(run
        .registry
        .decide_proxied_tool(&turn.turn_id, &token, &req)
        .is_none());
}
