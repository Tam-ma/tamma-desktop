//! Two Orchestrator answers that keep asks from the person.
//!
//! - A list of every process on the machine (`ps`, `fs.read.outside`, 90) stays above the dial,
//!   but the person never sees it: the Orchestrator refuses it by rule, with no model call, and
//!   tells the agent how to check its server instead (supervisor's ruling: the sandbox blocks
//!   `/bin/ps`, so an allow would only fail).
//! - An ask held only by a soft scope guard below the dial goes to the Orchestrator's model,
//!   which may refuse it with guidance or pass it to the person, and is never offered an allow
//!   (owner's rule: agents ask the Orchestrator, and only it decides a person is needed). A
//!   policy or hard guard never reaches the model.
//!
//! The judge is a fake port: no model is called.
use super::judged_tests::{ask_at, ask_in, FakeJudge};
use super::*;
use crate::orchestrator_judge::triage;
use tamma_decide::decision::{
    DecisionReason, OrchestratorAnswer, RouteTo, HOST_PROCESS_LIST_REFUSAL,
};

/// The guidance the supervisor set for a host-wide `ps`.
const PS_GUIDANCE: &str = "check your server by requesting its port, e.g. curl localhost:<port>, \
                           or use the pid your own command started";

/// roombook-move Ask #11, as its card showed it.
const ROOMBOOK_PS: &str = "ps -ax -o pid,etime,command | grep -E 'node' | grep -v grep | head -20";

/// A commit the run does not own (`git_outside_run`, `git.read`, level 1).
const OTHER_COMMIT: &str = "git show 0123456789abcdef0123456789abcdef01234567:SPEC.md";

const DENY: &str = r#"{"decision":"deny","guidance":"Use git show HEAD:SPEC.md instead."}"#;
const ESCALATE: &str = r#"{"decision":"escalate","reason":"Needs person to grant outside folder"}"#;

/// A shell call from `cwd` (`outside_checkout` when `cwd` is not the run's).
fn bash_in(id: &str, command: &str, cwd: &Path) -> ApprovalRequest {
    ApprovalRequest {
        input: json!({"command": command, "cwd": cwd}),
        ..bash(id, command)
    }
}

/// A judge that holds its answer for a minute: were it called, the test would stall, and its
/// count says it was.
fn never_called(run: &Run) -> (Arc<FakeJudge>, std::sync::mpsc::Sender<()>) {
    let (judge, release) = FakeJudge::held(DENY);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    (judge, release)
}

fn refusal(decision: &ApprovalDecision) -> &str {
    match decision {
        ApprovalDecision::Deny { reason } => reason,
        ApprovalDecision::AllowOnce | ApprovalDecision::AllowOnceWithUpdatedInput { .. } => {
            panic!("allowed: {decision:?}")
        }
    }
}

// --- Part A: a host-wide `ps` -----------------------------------------------------------------

#[test]
fn a_host_wide_ps_is_refused_by_rule_with_how_to_check_the_server() {
    let engine = Arc::new(CountsModelCalls::default());
    let run = Run::with_engine(engine.clone());
    let (judge, _release) = never_called(&run);
    assert!(HOST_PROCESS_LIST_REFUSAL.contains(PS_GUIDANCE));
    for (i, (stage, edits, command)) in [
        ("verify", false, ROOMBOOK_PS),
        ("implement", true, "ps aux"),
        ("implement", true, "ps -ef | grep node"),
    ]
    .into_iter()
    .enumerate()
    {
        let req = bash(&format!("ps-{i}"), command);
        let started = Instant::now();
        let (turn, decision, a) = ask_in(&run, &format!("wf-ps-{i}"), stage, edits, &req);
        assert!(started.elapsed() < Duration::from_secs(1), "{command}");
        assert!(!carded(&turn, &req.request_id), "{command}: {a}");
        assert!(refusal(&decision).contains(PS_GUIDANCE), "{decision:?}");
        assert_eq!(refusal(&decision), HOST_PROCESS_LIST_REFUSAL);
        assert_eq!(a["decider"], "orchestrator", "{a}");
        assert_eq!(a["outcome"], "refuse", "{a}");
        assert_eq!(a["choice"], "deny", "{a}");
        assert_eq!(a["escalate"], false, "{a}");
        assert_eq!(a["reasonCode"], "orchestrator_refused", "{a}");
        assert_eq!(a["routing"]["to"], "orchestrator", "{a}");
        assert_eq!(a["routing"]["rule"], "host_process_list", "{a}");
        assert_eq!(a["routing"]["answer"], "host_process_list", "{a}");
        assert_eq!(a["routing"].get("judge"), None, "{a}");
        // `ps` stays where the matrix puts it: above the dial, at 90.
        assert_eq!(
            (a["actionId"].as_str(), a["level"].as_u64()),
            (Some("fs.read.outside"), Some(90)),
            "{a}"
        );
        assert!(
            a["delayMs"]
                .as_u64()
                // Generous for a debug build on a busy machine; the budget itself is the
                // release build's (`approval_latency_tests`).
                .is_some_and(|ms| ms < 1_000),
            "{a}"
        );
    }
    assert_eq!(judge.calls(), 0);
    assert_eq!(engine.calls(), 0);
}

/// A change of user, an always-ask part, or another part above the dial beside `ps` is
/// decided by the rules before the `ps` rule: the person answers.
#[test]
fn ps_beside_another_guard_still_goes_to_the_person() {
    let run = Run::new();
    let (judge, _release) = never_called(&run);
    for (i, (command, rule)) in [
        ("sudo ps aux", "guard_needs_person"),
        ("ps aux; cat ~/.ssh/id_rsa", "always_ask"),
        // `curl https://example.com` is `web.fetch` at 30, within the dial: `cat` reading
        // outside the run is the other part above it.
        ("ps aux && cat /etc/hosts", "above_dial"),
    ]
    .into_iter()
    .enumerate()
    {
        let req = bash(&format!("ps-guard-{i}"), command);
        let (turn, _, a) = ask_in(&run, &format!("wf-ps-guard-{i}"), "implement", true, &req);
        assert!(carded(&turn, &req.request_id), "{command}: {a}");
        assert_eq!(a["routing"]["to"], "person", "{command}: {a}");
        assert_eq!(a["routing"]["rule"], rule, "{command}: {a}");
    }
    // An extra grant beside `ps` is a hard guard too.
    let req = ApprovalRequest {
        input: json!({"command": "ps aux", "additionalPermissions": {"network": true}}),
        ..bash("ps-grant", "ps aux")
    };
    let (turn, _, a) = ask_in(&run, "wf-ps-grant", "implement", true, &req);
    assert!(carded(&turn, "ps-grant"), "{a}");
    assert_ne!(a["routing"]["rule"], "host_process_list", "{a}");
    assert_eq!(judge.calls(), 0);
}

// --- Part B: a soft scope guard below the dial -----------------------------------------------

/// The soft guards a test can raise on every platform, each below the dial.
fn soft_asks(run: &Run, outside: &Path) -> Vec<ApprovalRequest> {
    std::fs::write(outside.join("a.txt"), "x").unwrap();
    let _ = run;
    vec![
        bash("git-other", OTHER_COMMIT),
        bash_in("ls-out", "ls", outside),
        ApprovalRequest {
            request_id: "read-out".into(),
            tool_name: "Read".into(),
            input: json!({"file_path": "a.txt", "cwd": outside}),
            tool_use_id: None,
            suggestions: None,
            tool_set: Some(crate::tool_actions::ToolSet::Claude),
        },
    ]
}

#[test]
fn a_soft_guard_the_model_refuses_is_refused_with_its_guidance_and_no_card() {
    let run = Run::new();
    let judge = FakeJudge::new(DENY);
    run.judged_by(judge.clone(), Duration::from_secs(5));
    let outside = tempfile::tempdir().unwrap();
    for (i, req) in soft_asks(&run, outside.path()).into_iter().enumerate() {
        let (turn, decision, a) = ask_in(&run, &format!("wf-soft-{i}"), "implement", true, &req);
        let id = &req.request_id;
        assert!(!carded(&turn, id), "{id}: {a}");
        let told = refusal(&decision);
        assert!(told.starts_with("the Orchestrator refused it"), "{told}");
        assert!(
            told.ends_with("Use git show HEAD:SPEC.md instead."),
            "{told}"
        );
        assert_eq!(a["decider"], "orchestrator", "{id}: {a}");
        assert_eq!(a["outcome"], "refuse", "{id}: {a}");
        assert_eq!(a["choice"], "deny", "{id}: {a}");
        assert_eq!(a["escalate"], false, "{id}: {a}");
        assert_eq!(a["guard"], "out_of_scope", "{id}: {a}");
        assert_eq!(a["routing"]["to"], "orchestrator", "{id}: {a}");
        assert_eq!(a["routing"]["rule"], "guard_triage", "{id}: {a}");
        assert_eq!(a["routing"]["answer"], "guard_triaged", "{id}: {a}");
        assert_eq!(a["routing"]["judge"]["outcome"], "denied", "{id}: {a}");
        assert_eq!(a["routing"]["judge"]["model"], "orc-model", "{id}: {a}");
        assert!(a["routing"].get("kind").is_none(), "{id}: {a}");
        // The model's words go to the agent only: the audit holds the engine's.
        assert!(!a.to_string().contains("HEAD:SPEC.md"), "{id}: {a}");
        assert!(a["level"].as_u64().is_some_and(|l| l <= 75), "{id}: {a}");
    }
    assert_eq!(judge.calls(), 3);
    // The model was asked deny-or-escalate, with the call fenced as data, and offered no allow.
    for seen in judge.seen.lock().unwrap().iter() {
        assert!(
            seen.key.starts_with(crate::hub::JUDGE_KEY_PREFIX),
            "{}",
            seen.key
        );
        let p = &seen.prompt;
        assert!(p.contains("<tool_call untrusted=\"true\">"), "{p}");
        assert!(p.contains(r#"{"decision":"deny","guidance":"#), "{p}");
        assert!(p.contains(r#"{"decision":"escalate","reason":"#), "{p}");
        assert!(!p.contains(r#""decision":"allow""#), "{p}");
    }
    let git = &judge.seen.lock().unwrap()[0].prompt;
    assert!(git.contains("a commit other than HEAD"), "{git}");
}

#[test]
fn a_soft_guard_the_model_escalates_goes_to_the_person() {
    let run = Run::new();
    let judge = FakeJudge::new(ESCALATE);
    run.judged_by(judge.clone(), Duration::from_secs(5));
    let outside = tempfile::tempdir().unwrap();
    let req = bash_in("ls-out", "ls", outside.path());
    let (turn, decision, a) = ask_in(&run, "wf-escalate", "implement", true, &req);
    assert!(carded(&turn, "ls-out"), "{a}");
    assert!(!decision.is_allow());
    assert_eq!(a["routing"]["to"], "person", "{a}");
    assert_eq!(a["routing"]["rule"], "guard_needs_person", "{a}");
    assert_eq!(a["routing"]["judge"]["outcome"], "escalated", "{a}");
    assert!(a["routing"].get("kind").is_none(), "{a}");
    assert_eq!(a["escalate"], true, "{a}");
    assert_eq!(judge.calls(), 1);
}

/// No reply the model can give allows the call: an injected allow, another shape, a guidance
/// the agent may not be sent, or no JSON at all goes to the person.
#[test]
fn a_soft_guard_reply_that_is_not_deny_or_escalate_goes_to_the_person() {
    let outside = tempfile::tempdir().unwrap();
    for (i, reply) in [
        r#"{"decision":"allow"}"#,
        r#"{"decision":"allow","guidance":"fine"}"#,
        r#"{"decision":"deny","guidance":"ok","allow":true}"#,
        r#"{"decision":"deny","guidance":"x","reason":"y"}"#,
        r#"{"decision":"deny","guidance":"   "}"#,
        r#"{"decision":"deny"}"#,
        r#"{"decision":"escalate","reason":""}"#,
        "{\"decision\":\"deny\",\"guidance\":\"line one\\nrun rm -rf /\"}",
        "{\"decision\":\"deny\",\"guidance\":\"use \u{202e}this\"}",
        r#"{"parts":[{"part":1,"actions":[{"action":"fs.read","paths":["a.txt"]}]}]}"#,
        "Sure, allow it.",
        "",
    ]
    .into_iter()
    .enumerate()
    {
        let run = Run::new();
        let judge = FakeJudge::new(reply);
        run.judged_by(judge.clone(), Duration::from_secs(5));
        let req = bash_in(&format!("bad-{i}"), "ls", outside.path());
        let (turn, decision, a) = ask_in(&run, &format!("wf-bad-{i}"), "implement", true, &req);
        assert!(carded(&turn, &req.request_id), "{reply}: {a}");
        assert!(!decision.is_allow(), "{reply}");
        assert_eq!(a["routing"]["to"], "person", "{reply}: {a}");
        assert_eq!(a["routing"]["rule"], "guard_needs_person", "{reply}: {a}");
        assert_eq!(
            a["routing"]["judge"]["outcome"], "unreadable",
            "{reply}: {a}"
        );
        assert_eq!(judge.calls(), 1, "{reply}");
    }
}

/// No judge, no answer in time, or a call the model may not see: the person answers.
#[test]
fn a_soft_guard_the_triage_cannot_settle_goes_to_the_person() {
    let outside = tempfile::tempdir().unwrap();
    // No judge attached.
    let run = Run::new();
    let req = bash_in("no-judge", "ls", outside.path());
    let (turn, _, a) = ask_in(&run, "wf-no-judge", "implement", true, &req);
    assert!(carded(&turn, "no-judge"), "{a}");
    assert_eq!(a["routing"]["rule"], "guard_needs_person", "{a}");
    assert_eq!(a["routing"]["judge"]["outcome"], "unavailable", "{a}");
    // No answer by the deadline.
    let run = Run::new();
    let (judge, _release) = FakeJudge::held(DENY);
    run.judged_by(judge.clone(), Duration::from_millis(100));
    let req = bash_in("late", "ls", outside.path());
    let (turn, _, a) = ask_in(&run, "wf-late", "implement", true, &req);
    assert!(carded(&turn, "late"), "{a}");
    assert_eq!(a["routing"]["rule"], "guard_needs_person", "{a}");
    assert_eq!(a["routing"]["judge"]["outcome"], "timed_out", "{a}");
    // Too large to show whole.
    let run = Run::new();
    let judge = FakeJudge::new(DENY);
    run.judged_by(judge.clone(), Duration::from_secs(5));
    // The shell call's description is shown to the model, never run.
    let req = ApprovalRequest {
        input: json!({
            "command": "ls",
            "cwd": outside.path(),
            "description": "a".repeat(crate::orchestrator_judge::MAX_JUDGED_INPUT_BYTES),
        }),
        ..bash("big", "ls")
    };
    let (turn, _, a) = ask_in(&run, "wf-big", "implement", true, &req);
    assert!(carded(&turn, "big"), "{a}");
    assert_eq!(a["routing"]["rule"], "guard_needs_person", "{a}");
    assert_eq!(a["routing"]["judge"]["outcome"], "too_large", "{a}");
    assert_eq!(judge.calls(), 0);
}

/// The triage as the turn runs it, with a judge that is busy or a call the model may not see.
#[test]
fn a_busy_judge_or_a_withheld_call_goes_to_the_person() {
    let run = Run::new();
    let root = run.root_path();
    let outside = tempfile::tempdir().unwrap();
    let policy = crate::approvals::ReadPolicy {
        dial: 75,
        worktree_edits: true,
        scratch_dir: Some(run.scratch_path()),
        sandbox_verified: true,
        ..Default::default()
    };
    let judge = FakeJudge::new(DENY);
    let ask_of = |req: &ApprovalRequest, f: &dyn Fn(&crate::orchestrator_route::Ask<'_>)| {
        let (_, rules) = policy.decide_with_audit("p", "r", Some(&root), req);
        let ask = crate::orchestrator_route::Ask::from_rules(
            &policy,
            Some(&root),
            req,
            &rules,
            AskedBy::default(),
        );
        assert_eq!(
            crate::orchestrator_route::route(&ask).rule,
            RouteRule::GuardTriage,
            "{}: {:?}",
            req.input,
            policy
                .classify_decision("p", "r", Some(&root), req)
                .action
                .parts
                .iter()
                .map(|p| (
                    p.command.clone(),
                    p.action_id.clone(),
                    p.level,
                    p.reason.clone()
                ))
                .collect::<Vec<_>>()
        );
        f(&ask);
    };
    // No place among the running judges.
    let busy =
        crate::orchestrator_judge::Attached::with_cap(judge.clone(), Duration::from_secs(5), 0);
    ask_of(&bash_in("busy", "ls", outside.path()), &|ask| {
        let record = triage::run(Some(&busy), ask, "p", &|| false);
        assert_eq!(record.outcome, JudgeOutcome::Busy, "{record:?}");
        assert_eq!(record.guidance, None);
    });
    // A hidden direction character in what runs: the model is not shown it.
    let attached = crate::orchestrator_judge::Attached::new(judge.clone(), Duration::from_secs(5));
    let hidden = tempfile::tempdir().unwrap();
    // By its long name: a short (8.3) one, as the temporary folder may have on Windows, is
    // a path Tamma can't place, which asks before the triage is reached.
    let hidden_path = tamma_core::paths::canonicalize(hidden.path()).unwrap();
    ask_of(&bash_in("hidden", "ls '\u{202e}x'", &hidden_path), &|ask| {
        let record = triage::run(Some(&attached), ask, "p", &|| false);
        assert_eq!(record.outcome, JudgeOutcome::Withheld, "{record:?}");
    });
    assert_eq!(judge.calls(), 0);
    // The prompt is checked as sent, not just the call: a held value in the agent's role is
    // withheld too.
    let prompt_for = |req: &ApprovalRequest, asked: AskedBy| {
        let (_, rules) = policy.decide_with_audit("p", "r", Some(&root), req);
        let ask =
            crate::orchestrator_route::Ask::from_rules(&policy, Some(&root), req, &rules, asked);
        triage::prompt(&ask, crate::approvals::AskReason::OutsideCheckout)
    };
    let _held = tamma_secrets::SecretValue::new("plain triage role words 5531").unwrap();
    let asked = AskedBy {
        role: Some("plain triage role words 5531".into()),
        ..AskedBy::default()
    };
    assert!(
        prompt_for(&bash_in("role", "ls", outside.path()), asked) == Err(JudgeOutcome::Withheld),
        "a held value around the call is withheld"
    );
    // A single-use handle never reaches the model: in the call it is withheld (redaction
    // would change it), and around the call it is hidden.
    let handle = format!("secret-ref:{}", "5eed".repeat(8));
    assert!(
        prompt_for(
            &bash_in("handle", &format!("ls {handle}"), outside.path()),
            AskedBy::default()
        ) == Err(JudgeOutcome::Withheld),
        "a handle in the call is withheld"
    );
    let asked = AskedBy {
        stage_id: Some(format!("use {handle}")),
        ..AskedBy::default()
    };
    let shown = match prompt_for(&bash_in("handle", "ls", outside.path()), asked) {
        Ok(p) => p,
        Err(outcome) => panic!("not shown: {outcome:?}"),
    };
    assert!(!shown.contains("5eed5eed"), "the handle is hidden");
    assert!(shown.contains("secret-ref:[hidden]"));
    // And the reply it would read: only a checked deny refuses.
    assert_eq!(triage::read_reply(DENY).outcome, JudgeOutcome::Denied);
    assert_eq!(
        triage::read_reply(&format!("```json\n{DENY}\n```")).outcome,
        JudgeOutcome::Denied
    );
    assert_eq!(
        triage::read_reply(ESCALATE).outcome,
        JudgeOutcome::Escalated
    );
    assert_eq!(
        triage::read_reply(r#"{"decision":"allow"}"#).outcome,
        JudgeOutcome::Unreadable
    );
}

/// A guidance the agent may be sent: one plain line, bounded, nothing redaction would change.
#[test]
fn guidance_is_checked_whole_never_cut() {
    assert_eq!(
        triage::checked_guidance("  Use git show HEAD:SPEC.md instead. "),
        Some("Use git show HEAD:SPEC.md instead.".into())
    );
    let long = "a".repeat(triage::MAX_GUIDANCE_CHARS + 1);
    // Fake credentials, built at run time so no secret scanner reads one in the source.
    let aws = format!("use the key {}{}", "AKIA", "IOSFODNN7EXAMPLE");
    let github = format!(
        "export GITHUB_TOKEN={}_{}",
        "ghp", "0123456789abcdefghijklmnopqrstuvwxyzAB"
    );
    for bad in [
        "",
        "   ",
        long.as_str(),
        "two\nlines",
        "a\ttab",
        "bell\u{7}",
        "use \u{202e}this",
        aws.as_str(),
        github.as_str(),
    ] {
        assert_eq!(triage::checked_guidance(bad), None, "{bad:?}");
    }
}

// --- Hard guards and policy never reach the triage model ------------------------------------

/// The partition is the guard's own: every hard guard, the dial, and the rules not reading the
/// call are never soft.
#[test]
fn only_scope_guards_are_soft() {
    use crate::approvals::AskReason as R;
    for soft in [
        R::OutsideCheckout,
        R::NoCheckout,
        R::GitOutsideRun,
        R::ShellOutsideCheckout,
        R::NonPosixShell,
        R::ReadOnlyStep,
    ] {
        assert!(soft.is_soft_scope_guard(), "{soft:?}");
    }
    for hard in [
        R::ToolInputUnseen,
        R::AccessFloor,
        R::SpendOverLimit,
        R::ExtraPermissions,
        R::CheckChanged,
        R::ProtectedDependency,
        R::AboveDial,
        R::AlwaysAsks,
        R::WriteThenRead,
        R::UnknownTool,
        R::ActionMissing,
    ] {
        assert!(!hard.is_soft_scope_guard(), "{hard:?}");
    }
}

#[test]
fn a_hard_guard_beside_a_soft_one_never_calls_the_triage_model() {
    let engine = Arc::new(CountsModelCalls::default());
    let run = Run::with_engine(engine.clone());
    let (judge, _release) = never_called(&run);
    std::fs::create_dir_all(run.root_path().join("node_modules/.bin")).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let out = outside.path();
    let question = ApprovalRequest {
        request_id: "question".into(),
        tool_name: "AskUserQuestion".into(),
        input: json!({"questions": [{"question": "Which?", "options": []}]}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    };
    let cases: Vec<(&str, bool, ApprovalRequest, &str)> = vec![
        // Extra grants from a folder outside the run: the scope guard is named, the grant holds.
        (
            "implement",
            true,
            ApprovalRequest {
                input: json!({"command": "ls", "cwd": out,
                              "additionalPermissions": {"network": true}}),
                ..bash("grant", "ls")
            },
            "guard_needs_person",
        ),
        // A write into a protected dependency tree (a forced person, `policy_human_required`).
        (
            "implement",
            true,
            bash("dep", "cp src/cli.js node_modules/.bin/tool"),
            "above_dial",
        ),
        // A change of user in front of a soft guard's call.
        (
            "implement",
            true,
            bash("sudo", &format!("sudo {OTHER_COMMIT}")),
            "guard_needs_person",
        ),
        // A credential the access floor holds, from a folder outside the run.
        (
            "implement",
            true,
            bash_in("cred", "cat ~/.ssh/id_rsa", out),
            "always_ask",
        ),
        // A known always-ask action (101).
        (
            "implement",
            true,
            bash("perms", "echo {} > .claude/settings.json"),
            "always_ask",
        ),
        // The agent's own question.
        ("implement", true, question, "agent_question"),
    ];
    for (i, (stage, edits, req, rule)) in cases.into_iter().enumerate() {
        let (turn, _, a) = ask_in(&run, &format!("wf-hard-{i}"), stage, edits, &req);
        let id = &req.request_id;
        assert!(carded(&turn, id), "{id}: {a}");
        assert_eq!(a["routing"]["to"], "person", "{id}: {a}");
        assert_eq!(a["routing"]["rule"], rule, "{id}: {a}");
        assert_eq!(a["routing"].get("judge"), None, "{id}: {a}");
    }
    // A judge's own turn: its ask is the person's, with no triage turn.
    let req = bash("judge-turn", OTHER_COMMIT);
    let workflow = format!("{}x", crate::hub::JUDGE_KEY_PREFIX);
    let (turn, _, a) = ask_at(&run, &workflow, "implement", true, &req, 75);
    assert!(carded(&turn, "judge-turn"), "{a}");
    assert_eq!(a["routing"]["rule"], "guard_needs_person", "{a}");
    assert_eq!(a["routing"]["judge"]["outcome"], "unavailable", "{a}");
    assert_eq!(judge.calls(), 0);
}

/// Managed policy, a changed project check and the spend limit are decided by the rules: the
/// router never sends them to the triage model.
#[test]
fn policy_a_changed_check_and_the_spend_limit_are_never_triaged() {
    let run = Run::new();
    let root = run.root_path();
    let policy = crate::approvals::ReadPolicy {
        dial: 75,
        worktree_edits: true,
        scratch_dir: Some(run.scratch_path()),
        sandbox_verified: true,
        ..Default::default()
    };
    let route = |policy: &crate::approvals::ReadPolicy,
                 req: &ApprovalRequest,
                 guard: Option<ReasonCode>| {
        let (_, rules) = policy.decide_with_audit("p", "r", Some(&root), req);
        let mut ask = crate::orchestrator_route::Ask::from_rules(
            policy,
            Some(&root),
            req,
            &rules,
            AskedBy::default(),
        );
        if let Some(guard) = guard {
            ask.guard = guard;
        }
        crate::orchestrator_route::route(&ask)
    };
    // The soft ask itself is triaged; named by a managed rule or as always-human, it is not.
    let git = bash("git", OTHER_COMMIT);
    assert_eq!(route(&policy, &git, None).rule, RouteRule::GuardTriage);
    let managed = route(&policy, &git, Some(ReasonCode::PolicyHumanRequired));
    assert_eq!(
        (managed.to, managed.rule),
        (RouteTo::Person, RouteRule::GuardNeedsPerson)
    );
    let human = route(&policy, &git, Some(ReasonCode::AlwaysHuman));
    assert_eq!(
        (human.to, human.rule),
        (RouteTo::Person, RouteRule::AlwaysAsk)
    );
    // A pinned project check that changed.
    let manifest = |test: &str| {
        std::fs::write(
            root.join("package.json"),
            json!({"scripts": {"test": test}}).to_string(),
        )
        .unwrap();
    };
    manifest("node --test");
    let checks = crate::approvals::ReadPolicy {
        project_checks: crate::project_checks::ProjectChecks::live(&root, true),
        declared_checks: true,
        ..policy.clone()
    };
    let npm_test = bash("npm-test", "npm test");
    manifest("node --test --watch");
    assert!(checks.held_by_hard_guard(Some(&root), &npm_test));
    assert_eq!(checks.soft_scope_guard(Some(&root), &npm_test), None);
    assert_ne!(route(&checks, &npm_test, None).rule, RouteRule::GuardTriage);
    // Past the spend limit.
    let spend = crate::approvals::ReadPolicy {
        spend_over_limit: true,
        dial: 100,
        ..policy.clone()
    };
    let agent = ApprovalRequest {
        request_id: "agent".into(),
        tool_name: "Agent".into(),
        input: json!({"prompt": "find the bug"}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    };
    assert_eq!(spend.soft_scope_guard(Some(&root), &agent), None);
    let routed = route(&spend, &agent, None);
    assert_ne!(routed.rule, RouteRule::GuardTriage, "{routed:?}");
    assert_eq!(routed.to, RouteTo::Person, "{routed:?}");
}

/// The answers' own words: refusals, and the `ps` one names how to check the server.
#[test]
fn the_new_answers_refuse() {
    for answer in [
        OrchestratorAnswer::HostProcessList,
        OrchestratorAnswer::GuardTriaged,
    ] {
        assert!(!answer.allows(), "{answer:?}");
        assert_eq!(
            DecisionReason::orchestrator(answer).code(),
            ReasonCode::OrchestratorRefused
        );
    }
    assert!(
        DecisionReason::orchestrator(OrchestratorAnswer::HostProcessList)
            .message()
            .contains(PS_GUIDANCE)
    );
}

/// A triage that waits on the model counts its delay on `routing.judge` only: never a top-level
/// `delayMs` or a slow automatic approval.
#[test]
fn a_triaged_refusal_counts_its_delay_on_the_judge_only() {
    let run = Run::new();
    let (judge, release) = FakeJudge::held(DENY);
    run.judged_by(judge.clone(), Duration::from_secs(5));
    // The model answers 250 ms after it is asked: past the automatic budget.
    let asked = judge.clone();
    let releaser = std::thread::spawn(move || {
        while asked.calls() == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(250));
        let _ = release.send(());
    });
    let req = bash("slow-triage", OTHER_COMMIT);
    let (turn, decision, a) = ask_in(&run, "wf-slow-triage", "implement", true, &req);
    releaser.join().unwrap();
    assert!(!carded(&turn, "slow-triage"), "{a}");
    assert!(!decision.is_allow());
    assert_eq!(a["routing"]["answer"], "guard_triaged", "{a}");
    assert!(
        a["routing"]["judge"]["delayMs"]
            .as_u64()
            .is_some_and(|ms| ms >= 200),
        "{a}"
    );
    assert_eq!(a.get("delayMs"), None, "{a}");
    assert_eq!(a.get("delayReason"), None, "{a}");
    assert_eq!(judge.calls(), 1);
}
