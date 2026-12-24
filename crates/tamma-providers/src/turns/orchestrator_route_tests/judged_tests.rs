//! Unclear asks go to the Orchestrator's model; clear asks and policy never do.
//!
//! An ask is unclear when the rules escalated it only because they could not prove it safe: a
//! file written then read or run, a structural disqualifier (`fs.read.outside` from `$(…)`), a
//! program the command map does not know, a tool the harness does not have, a command the
//! engine could not take apart. The model names the actions; the engine decides by their
//! levels. The judge here is a fake port: no model is called.
use super::*;
use crate::orchestrator_judge::{ApprovalJudge, JudgeReply, JudgeRequest};
use std::sync::{mpsc, Condvar};

/// Write then read: `out.txt` is written by the redirect, then read. Inside the verified
/// sandbox these turns run in, no longer unclear (owner's rule, gridcalc v0.1.54): the rules
/// run it, and the judge is never asked.
const WRITE_THEN_READ: &str = "npm run test > out.txt 2>&1; echo done; grep x out.txt";
/// A structural disqualifier: `nohup` in front of a known program (`shell.run`, 85).
const DISQUALIFIED: &str = "nohup cat src/a.txt";
/// A program the command map does not know (`ACTION.MISSING`, 85): the person's, never the
/// model's (#1100).
const UNKNOWN_PROGRAM: &str = "frobnicate --all";
/// An opaque structure whose programs the command map lists (`shell.opaque`, 101): the
/// model's to map.
const OPAQUE: &str = "printf 'src/a.txt' | xargs echo";

/// The model's list for a one-part ask: it reads `out.txt`, within the dial.
const ALLOW: &str = r#"{"parts":[{"part":1,"actions":[{"action":"fs.read","paths":["out.txt","src/a.txt","test"]}]}]}"#;

/// How long a test waits for the judge to be asked before it fails: a hang-stop only, as
/// [`ANSWERED_ASK_BOUND`] is. A test goes on once the judge's call is recorded.
const JUDGE_ASKED_BOUND: Duration = Duration::from_secs(30);

/// A judge port that records each turn and answers `reply`, once `hold` (when set) lets it.
pub(super) struct FakeJudge {
    pub(super) seen: Mutex<Vec<JudgeRequest>>,
    /// Told each time a turn is recorded in `seen`.
    called: Condvar,
    reply: String,
    hold: Mutex<Option<mpsc::Receiver<()>>>,
}

impl FakeJudge {
    pub(super) fn new(reply: &str) -> Arc<Self> {
        Arc::new(Self {
            seen: Mutex::default(),
            called: Condvar::new(),
            reply: reply.into(),
            hold: Mutex::new(None),
        })
    }

    /// A judge that answers only after the returned sender sends or drops.
    pub(super) fn held(reply: &str) -> (Arc<Self>, mpsc::Sender<()>) {
        let (release, held) = mpsc::channel();
        let judge = Self::new(reply);
        *judge.hold.lock().unwrap() = Some(held);
        (judge, release)
    }

    pub(super) fn calls(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    /// Blocks until `n` turns were recorded. The judge runs on a thread of its own, which a
    /// slow machine may start only after the asking turn stopped waiting for it: waiting on
    /// the call itself, not on the clock, makes the count certain. [`JUDGE_ASKED_BOUND`] only
    /// stops a hang: a judge never asked fails the test instead of running to the job's limit.
    pub(super) fn wait_for_calls(&self, n: usize) {
        let seen = self.seen.lock().unwrap();
        let (seen, waited) = self
            .called
            .wait_timeout_while(seen, JUDGE_ASKED_BOUND, |seen| seen.len() < n)
            .unwrap();
        let timed_out = waited.timed_out();
        // Let go of the lock first: a failing assert must not poison it for the judge's thread.
        drop(seen);
        assert!(!timed_out, "the judge was never asked");
    }
}

impl ApprovalJudge for FakeJudge {
    fn judge(
        &self,
        request: &JudgeRequest,
        _stopped: &dyn Fn() -> bool,
    ) -> Result<JudgeReply, String> {
        self.seen.lock().unwrap().push(request.clone());
        self.called.notify_all();
        let held = self.hold.lock().unwrap().take();
        if let Some(held) = held {
            let _ = held.recv();
        }
        Ok(JudgeReply {
            text: self.reply.clone(),
            model: Some("orc-model".into()),
        })
    }
    fn cancel(&self, _key: &str) {}
}

/// The turn's own answer to `req` again, as at dispatch.
fn turn_decide(turn: &LiveTurn, req: &ApprovalRequest) -> Disposition {
    turn.approval(req, Some(Duration::from_secs(2)), false)
}

impl Run {
    pub(super) fn judged_by(&self, judge: Arc<FakeJudge>, deadline: Duration) {
        self.registry.set_approval_judge(judge, deadline);
    }
}

fn outside_read(id: &str, path: &Path) -> ApprovalRequest {
    ApprovalRequest {
        request_id: id.into(),
        tool_name: "Read".into(),
        input: json!({"file_path": path}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    }
}

/// Asks `req` in a fresh step and returns the turn, the decision and the ask's audit.
pub(super) fn ask_in(
    run: &Run,
    workflow: &str,
    stage: &str,
    edits: bool,
    req: &ApprovalRequest,
) -> (Arc<LiveTurn>, ApprovalDecision, Value) {
    ask_at(run, workflow, stage, edits, req, 75)
}

/// How long [`ask_at`]'s step lets an ask wait for the person. `ask_at` answers the card the
/// moment it is up, so on a working path this never runs out: it only stops a hang. It must not
/// be short. The turn bounds the whole decision by this wait plus 2 s
/// (`with_approval_timeout`), and that bound also counts the rules reading the request before
/// the card goes up: a 300 KB command (`shell.oversize`) takes 1.6-3.3 s to read in a debug
/// build on a busy machine. With a 2 s wait, the bound ran out first: the ask came back
/// "approval timed out" with no audit recorded yet, in 15-98% of runs under load.
const ANSWERED_ASK_BOUND: Duration = Duration::from_secs(120);

/// [`ask_in`] at `dial`.
pub(super) fn ask_at(
    run: &Run,
    workflow: &str,
    stage: &str,
    edits: bool,
    req: &ApprovalRequest,
    dial: u8,
) -> (Arc<LiveTurn>, ApprovalDecision, Value) {
    let (turn, exec) = run.step_at(workflow, stage, edits, Vec::new(), dial, ANSWERED_ASK_BOUND);
    let before = run.audits().len();
    let decision = std::thread::scope(|s| {
        let asked = s.spawn(|| exec.decide(req));
        // An ask that reaches the person parks until answered: deny it once its card is up.
        while !asked.is_finished() {
            if carded(&turn, &req.request_id) {
                let _ = run.registry.respond(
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
    // A read the rules allow leaves no decision of its own (reads are summed up at the turn's
    // end): then there is none, and a test that looks for one fails on what it finds.
    let audit = run.audits().get(before).cloned().unwrap_or_default();
    (turn, decision, audit)
}

#[test]
fn a_clear_ask_never_calls_the_judge() {
    let run = Run::new();
    // Were it called, it would hold the ask for a minute.
    let (judge, _release) = FakeJudge::held(ALLOW);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("notes.txt"), "x").unwrap();
    // A read-only step's below-dial ask the Orchestrator answers by rule.
    let lint = bash("lint", "npm run lint 2>&1 | tail -3");
    let (turn, decision, a) = ask_in(&run, "wf-clear-1", "verify", false, &lint);
    assert_eq!(decision, ApprovalDecision::AllowOnce);
    assert_eq!(a["decider"], "orchestrator", "{a}");
    assert!(!carded(&turn, "lint"));
    // A read-only step writing a project file: refused by rule.
    let w = write("w", &run.root_path().join("src/cli.js"), "changed\n");
    let (_, decision, a) = ask_in(&run, "wf-clear-2", "verify", false, &w);
    assert!(!decision.is_allow());
    assert_eq!(a["routing"]["rule"], "read_only_step", "{a}");
    // A plain read outside the project, above the dial: the person, by rule.
    let read = outside_read("read", &outside.path().join("notes.txt"));
    let (_, _, a) = ask_in(&run, "wf-clear-3", "implement", true, &read);
    assert_eq!(a["routing"]["rule"], "above_dial", "{a}");
    assert_eq!(a["routing"].get("judge"), None, "{a}");
    // Within the dial: the rules run it.
    let (turn, exec) = run.step("wf-clear-4", "implement", true);
    assert_eq!(
        exec.decide(&bash("ls", "ls src")),
        ApprovalDecision::AllowOnce
    );
    assert!(!carded(&turn, "ls"));
    assert_eq!(judge.calls(), 0);
}

#[test]
fn a_policy_escalation_never_calls_the_judge() {
    let run = Run::new();
    let (judge, _release) = FakeJudge::held(ALLOW);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    let cases = [
        // The agent's question to the person (101): its own kind, which the person answers,
        // never the model (supervisor's ruling).
        (
            ApprovalRequest {
                request_id: "ask-person".into(),
                tool_name: "AskUserQuestion".into(),
                input: json!({"questions": [{"question": "Which?", "options": []}]}),
                tool_use_id: None,
                suggestions: None,
                tool_set: Some(crate::tool_actions::ToolSet::Claude),
            },
            "agent_question",
        ),
        // A known level-101 action: editing the agent's own permissions
        // (`fs.write.agent_permissions`, locked).
        (
            bash("agent-permissions", "echo {} > .claude/settings.json"),
            "always_ask",
        ),
        // An unclear part beside a part whose own action is above the dial.
        (
            bash("mixed", &format!("{DISQUALIFIED}; cat /etc/hosts")),
            "above_dial",
        ),
        (
            bash(
                "missing-mixed",
                &format!("{UNKNOWN_PROGRAM}; cat /etc/hosts"),
            ),
            "always_ask",
        ),
        // An always-ask rule: the request asks for more permissions.
        (
            ApprovalRequest {
                input: json!({"command": DISQUALIFIED, "additionalPermissions": {"fs": ["/"]}}),
                ..bash("more", DISQUALIFIED)
            },
            "above_dial",
        ),
    ];
    for (i, (req, rule)) in cases.into_iter().enumerate() {
        let (_, decision, a) = ask_in(&run, &format!("wf-policy-{i}"), "implement", true, &req);
        assert!(!decision.is_allow(), "{}: {a}", req.request_id);
        assert_eq!(a["routing"]["to"], "person", "{}: {a}", req.request_id);
        assert_eq!(a["routing"]["rule"], rule, "{}: {a}", req.request_id);
        assert_eq!(a["routing"].get("judge"), None, "{}: {a}", req.request_id);
        // The routing kind (supervisor's rulings): a known always-ask action, or the agent's
        // question.
        let kind = matches!(rule, "always_ask" | "agent_question").then_some(rule);
        assert_eq!(
            a["routing"]["kind"].as_str(),
            kind,
            "{}: {a}",
            req.request_id
        );
    }
    // A managed refusal is never an ask at all.
    let (turn, exec) = run.step("wf-policy-refused", "implement", true);
    assert!(!exec.decide(&bash("rm", "rm -rf ~")).is_allow());
    assert!(!carded(&turn, "rm"));
    assert_eq!(judge.calls(), 0);
}

#[test]
fn an_unclear_ask_is_mapped_on_its_own_key_and_runs_when_every_action_is_within_the_dial() {
    let run = Run::new();
    let judge = FakeJudge::new(ALLOW);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    let cases = [
        (bash("dq", DISQUALIFIED), "shell.run", 85),
        (bash("opaque", OPAQUE), "shell.opaque", 101),
        (
            ApprovalRequest {
                request_id: "tool".into(),
                tool_name: "custom_frob_tool".into(),
                input: json!({"arg": 1}),
                tool_use_id: None,
                suggestions: None,
                tool_set: Some(crate::tool_actions::ToolSet::Claude),
            },
            "tool:unknown",
            101,
        ),
    ];
    for (i, (req, action, level)) in cases.into_iter().enumerate() {
        let (turn, decision, a) = ask_in(&run, &format!("wf-unclear-{i}"), "implement", true, &req);
        assert_eq!(
            decision,
            ApprovalDecision::AllowOnce,
            "{}: {a}",
            req.request_id
        );
        assert!(
            !carded(&turn, &req.request_id),
            "{}: a person card",
            req.request_id
        );
        assert_eq!(a["actionId"], action, "{a}");
        assert_eq!(a["level"], level, "{a}");
        assert_eq!(a["decider"], "llm_judged", "{a}");
        assert_eq!(a["outcome"], "proceed", "{a}");
        assert_eq!(a["escalate"], false, "{a}");
        assert_eq!(a["choice"], "allow_once", "{a}");
        assert_eq!(a["reasonCode"], "llm_judged_allowed", "{a}");
        assert_eq!(
            a["reason"],
            "the rules allowed it once the Orchestrator's model named its actions (orc-model): \
             fs.read 0, fs.write 25, each within the dial 75",
            "{a}"
        );
        assert_eq!(a["routing"]["to"], "orchestrator", "{a}");
        assert_eq!(a["routing"]["rule"], "unclear", "{a}");
        assert_eq!(a["routing"]["answer"], "judged", "{a}");
        assert_eq!(a["routing"]["judge"]["outcome"], "allowed", "{a}");
        assert_eq!(a["routing"]["judge"]["model"], "orc-model", "{a}");
        // The judge's list, as the engine classed it.
        assert_eq!(
            a["routing"]["judge"]["actions"][0]["action"], "fs.read",
            "{a}"
        );
        assert_eq!(a["routing"]["judge"]["actions"][0]["level"], 0, "{a}");
        assert_eq!(
            a["routing"]["judge"]["actions"][0]["targets"][0]["allowed"], true,
            "{a}"
        );
        assert!(a["routing"]["judge"]["delayMs"].is_u64(), "{a}");
        // The LLM path's delay is the judge's, not the rules' budget.
        assert_eq!(a.get("delayMs"), None, "{a}");
        assert!(a["guard"].is_string(), "why it asked: {a}");
        // Dispatched, the call is not judged again.
        let calls = judge.calls();
        let again = turn_decide(&turn, &req);
        assert_eq!(again, Disposition::Run, "{}", req.request_id);
        assert_eq!(judge.calls(), calls, "{}: judged again", req.request_id);
    }
    // A judged decision is never remembered: the same call asked again is mapped again.
    let calls = judge.calls();
    let again = bash("dq-again", DISQUALIFIED);
    let (_, decision, a) = ask_in(&run, "wf-unclear-again", "implement", true, &again);
    assert_eq!(decision, ApprovalDecision::AllowOnce, "{a}");
    assert_eq!(judge.calls(), calls + 1, "a judged decision was remembered");
    let seen = judge.seen.lock().unwrap();
    assert_eq!(seen.len(), 4);
    let mut keys = std::collections::BTreeSet::new();
    for r in seen.iter() {
        assert_eq!(r.project_id, "proj");
        assert_ne!(r.key, "orc-proj");
        assert!(r.key.starts_with("orc-judge-"), "{}", r.key);
        assert!(keys.insert(r.key.clone()), "a reused key");
    }
    assert!(
        seen[0].prompt.contains("structural_disqualifier"),
        "{}",
        seen[0].prompt
    );
    // Write then read, in the verified sandbox: the rules run it, the judge is not asked. Only
    // the macOS and Linux sandboxes lift the write-then-read floor (the matcher's
    // `s1_confined_by_sandbox`): elsewhere the floor holds it, an unclear ask the judge maps.
    let floored = !cfg!(any(target_os = "macos", target_os = "linux"));
    drop(seen);
    let (turn, decision, _) = ask_in(
        &run,
        "wf-wtr",
        "implement",
        true,
        &bash("wtr", WRITE_THEN_READ),
    );
    assert_eq!(decision, ApprovalDecision::AllowOnce);
    assert!(!carded(&turn, "wtr"));
    assert_eq!(
        judge.calls(),
        4 + usize::from(floored),
        "the judge was asked about a sandboxed write then read"
    );
}

#[test]
fn a_judge_past_its_deadline_sends_the_ask_to_the_person_in_the_main_chat() {
    let run = Run::new();
    let (judge, release) = FakeJudge::held(ALLOW);
    run.judged_by(judge.clone(), Duration::from_millis(200));
    let req = bash("slow", DISQUALIFIED);
    let (turn, decision, a) = ask_in(&run, "wf-slow", "implement", true, &req);
    assert!(!decision.is_allow(), "the person said no");
    assert_eq!(a["decider"], "rules", "{a}");
    assert_eq!(a["escalate"], true, "{a}");
    assert_eq!(a["routing"]["to"], "person", "{a}");
    assert_eq!(a["routing"]["rule"], "unclear", "{a}");
    assert_eq!(a["routing"]["judge"]["outcome"], "timed_out", "{a}");
    // Held, the judge cannot answer before the deadline, however soon its thread starts: its
    // call is counted once it is recorded.
    judge.wait_for_calls(1);
    drop(release);
    assert_eq!(judge.calls(), 1);
    assert!(
        a["routing"]["judge"]["delayMs"].as_u64().unwrap() >= 200,
        "{a}"
    );
    assert_eq!(a["guard"], "exceeds_dial", "{a}");
    let card = turn
        .lock()
        .events
        .iter()
        .find(|b| b.event["type"] == "approval_requested")
        .map(|b| b.event.clone())
        .unwrap();
    assert_eq!(card["routing"]["to"], "person", "{card}");
    assert_eq!(card["routing"]["rule"], "unclear", "{card}");
    assert_eq!(card["routing"]["judge"]["outcome"], "timed_out", "{card}");
    // The person's answer says why it was asked, without the judge's record: run timing adds
    // up the judge's delay once, from the ask.
    let answer = run.audits().pop().unwrap();
    assert_eq!(answer["decider"], "user", "{answer}");
    assert_eq!(answer["routing"]["kind"], "unclear", "{answer}");
    assert_eq!(answer["routing"].get("judge"), None, "{answer}");
}

/// Anything but a list the engine classes within the dial goes to the person: prose, a bare
/// "allow", a list naming an action above the dial, one that leaves out a path, or none.
#[test]
fn an_unreadable_reply_an_allow_or_a_list_the_engine_escalates_goes_to_the_person() {
    for (i, (reply, outcome)) in [
        ("Looks fine to me, allow it.", "unreadable"),
        (r#"{"verdict":"allow","reason":"It runs the tests."}"#, "unreadable"),
        (
            r#"{"parts":[{"part":1,"actions":[{"action":"fs.write.outside","paths":["src/a.txt"]}]}]}"#,
            "escalated",
        ),
        (r#"{"parts":[{"part":1,"actions":[{"action":"fs.read"}]}]}"#, "unmapped"),
        (r#"{"cannot_map":"I cannot tell what it runs."}"#, "unmapped"),
    ]
    .into_iter()
    .enumerate()
    {
        let run = Run::new();
        run.judged_by(FakeJudge::new(reply), Duration::from_secs(60));
        let req = bash("unsure", DISQUALIFIED);
        let (turn, decision, a) = ask_in(&run, &format!("wf-unsure-{i}"), "implement", true, &req);
        assert!(!decision.is_allow(), "{reply}");
        assert!(turn
            .lock()
            .events
            .iter()
            .any(|b| b.event["type"] == "approval_requested"));
        assert_eq!(a["routing"]["to"], "person", "{a}");
        assert_eq!(a["routing"]["rule"], "unclear", "{a}");
        assert_eq!(a["routing"]["judge"]["outcome"], outcome, "{a}");
    }
}

#[test]
fn with_no_judge_attached_an_unclear_ask_goes_to_the_person() {
    let run = Run::new();
    let (_, decision, a) = ask_in(
        &run,
        "wf-none",
        "implement",
        true,
        &bash("none", DISQUALIFIED),
    );
    assert!(!decision.is_allow());
    assert_eq!(a["routing"]["rule"], "unclear", "{a}");
    assert_eq!(a["routing"]["judge"]["outcome"], "unavailable", "{a}");
}

/// While a judge holds one agent's ask, another agent's clear ask in the same session is
/// decided at once: only the asking turn waits.
#[test]
fn only_the_asking_turn_waits_on_the_judge() {
    let run = Run::new();
    let (judge, release) = FakeJudge::held(ALLOW);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    let (_, waiting) = run.step("wf-wait-1", "implement", true);
    let (other, exec) = run.step("wf-wait-2", "verify", false);
    std::thread::scope(|s| {
        let judged = s.spawn(|| waiting.decide(&bash("held", DISQUALIFIED)));
        judge.wait_for_calls(1);
        assert_eq!(
            exec.decide(&bash("lint", "npm run lint 2>&1 | tail -3")),
            ApprovalDecision::AllowOnce
        );
        assert!(!carded(&other, "lint"));
        assert!(!judged.is_finished(), "the judge still holds the first ask");
        release.send(()).unwrap();
        assert_eq!(judged.join().unwrap(), ApprovalDecision::AllowOnce);
    });
}

/// An ask that is unclear and also out of scope (here a read-only step writing a file) has a
/// guard of its own: the person answers, and the judge is not asked. A read-only step running
/// the tests into a file and reading it is no longer unclear in the verified sandbox (owner's
/// rule, gridcalc v0.1.54): the Orchestrator answers it by rule, refusing the write into the
/// project and allowing the one into the run's temp folder.
#[test]
fn an_unclear_ask_that_is_also_out_of_scope_goes_to_the_person() {
    let run = Run::new();
    let judge = FakeJudge::new(ALLOW);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    // Unquoted in the lines below, so written with `/`: bash reads a `\` there as an escape.
    let out = run
        .scratch_path()
        .join("out.txt")
        .display()
        .to_string()
        .replace('\\', "/");
    let tests_into_scratch = format!("npm run test > {out} 2>&1; echo done; grep x {out}");
    // Only the verified macOS and Linux sandboxes lift the write-then-read floor (the matcher's
    // `s1_confined_by_sandbox`). Elsewhere a line that reads back what it wrote stays floored,
    // and the person answers it: the write into the project above the dial, the tests' output
    // read back from the temp folder once the judge's list leaves out what it reads.
    let lifted = cfg!(any(target_os = "macos", target_os = "linux"));
    let mut rows = Vec::new();
    for (i, (command, allowed, floored_rule)) in [
        (WRITE_THEN_READ.to_owned(), false, "above_dial"),
        (tests_into_scratch, true, "unclear"),
    ]
    .into_iter()
    .enumerate()
    {
        if lifted {
            rows.push((command, allowed));
            continue;
        }
        let req = bash(&format!("floored-{i}"), &command);
        let (_, decision, a) = ask_in(&run, &format!("wf-floored-{i}"), "verify", false, &req);
        assert!(!decision.is_allow(), "{a}");
        assert_eq!(a["guard"], "out_of_scope", "{a}");
        assert_eq!(a["routing"]["to"], "person", "{a}");
        assert_eq!(a["routing"]["rule"], floored_rule, "{a}");
    }
    for (i, (command, allowed)) in rows.into_iter().enumerate() {
        let req = bash(&format!("rule-{i}"), &command);
        let (turn, decision, a) = ask_in(&run, &format!("wf-rule-{i}"), "verify", false, &req);
        assert_eq!(decision.is_allow(), allowed, "{a}");
        assert!(!carded(&turn, &req.request_id), "{a}");
        assert_eq!(a["decider"], "orchestrator", "{a}");
        assert_eq!(a["routing"]["rule"], "read_only_step", "{a}");
    }
    for (i, command) in [format!("cat $(ls src) > {out}")].into_iter().enumerate() {
        let req = bash(&format!("ro-{i}"), &command);
        let (_, decision, a) = ask_in(&run, &format!("wf-ro-{i}"), "verify", false, &req);
        assert!(!decision.is_allow(), "{a}");
        assert_eq!(a["guard"], "out_of_scope", "{a}");
        assert_eq!(a["routing"]["to"], "person", "{a}");
        // The Orchestrator sees it (#660), but no one can see what `$(ls src)` names before it
        // runs, so the person answers with no model call.
        assert_eq!(a["routing"]["rule"], "unclear", "{a}");
        assert_eq!(a["routing"]["kind"], "unseeable_value", "{a}");
    }
    assert_eq!(judge.calls(), usize::from(!lifted));
}

/// The twelve v0.1.46 roombook asks the measurement classed as unclear, replayed through the
/// routing as recorded (action, level, dial, reason code and shell parts; the store keeps no
/// command text). All twelve came from the implement step, which may edit. Eleven reach the
/// judge. Seq 888 is also out of scope, a guard of its own, so it goes to the person. Seq 902
/// is a command the engine could not read at all (`unknown`, 101): the model maps it whole.
#[test]
fn the_recorded_unclear_asks_that_reach_the_judge() {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Recorded {
        seq: u32,
        action_id: String,
        level: u8,
        dial: u8,
        reason_code: ReasonCode,
        parts: Option<Vec<tamma_decide::matrix::PartDecision>>,
    }
    let recorded: Vec<Recorded> =
        serde_json::from_str(include_str!("roombook_v0146_asks.json")).unwrap();
    assert_eq!(recorded.len(), 12);
    let run = Run::new();
    let root = run.root_path();
    let policy = crate::approvals::ReadPolicy {
        dial: 75,
        worktree_edits: true,
        scratch_dir: Some(run.scratch_path()),
        ..Default::default()
    };
    let req = bash("replay", "true");
    let (_, base) = policy.decide_with_audit("default", "wf", Some(&root), &req);
    let mut routed = Vec::new();
    for r in &recorded {
        let parts = r.parts.clone().unwrap_or_default();
        let rules = tamma_decide::decision::AuditEvent {
            action_id: r.action_id.clone(),
            level: r.level,
            dial: r.dial,
            reason: tamma_decide::decision::DecisionReason::new(r.reason_code),
            shape: tamma_decide::decision::ActionShape::for_action(&r.action_id, &parts),
            ..base.clone()
        };
        let ask = crate::orchestrator_route::Ask::from_rules(
            &policy,
            Some(&root),
            &req,
            &rules,
            AskedBy::default(),
        );
        let routing = crate::orchestrator_route::route(&ask);
        eprintln!(
            "seq {} {} {} {:?} -> {:?} {:?}",
            r.seq, r.action_id, r.level, r.reason_code, routing.to, routing.rule
        );
        routed.push((r.seq, routing.to, routing.rule));
    }
    let judged: Vec<u32> = routed
        .iter()
        .filter(|(_, to, rule)| *to == RouteTo::Judge && *rule == RouteRule::Unclear)
        .map(|(seq, ..)| *seq)
        .collect();
    assert_eq!(
        judged,
        [545, 568, 609, 623, 654, 662, 692, 785, 809, 863, 902]
    );
    assert!(routed.contains(&(888, RouteTo::Person, RouteRule::AboveDial)));
}

/// A tool the harness does not have is mapped like any unclear call: the engine decides by the
/// levels of the actions the model names, and a call the model cannot map goes to the person.
#[test]
fn an_unknown_tool_is_decided_by_the_levels_of_the_actions_named_for_it() {
    let tool = |id: &str| ApprovalRequest {
        request_id: id.into(),
        tool_name: "custom_sync_tool".into(),
        input: json!({"target": "/etc/hosts"}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    };
    for (i, (reply, outcome)) in [
        (
            r#"{"parts":[{"part":1,"actions":[{"action":"fs.write","paths":["/etc/hosts"]}]}]}"#,
            "escalated",
        ),
        (r#"{"cannot_map":"I do not know this tool."}"#, "unmapped"),
        (
            r#"{"verdict":"allow","reason":"It syncs a file."}"#,
            "unreadable",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let run = Run::new();
        run.judged_by(FakeJudge::new(reply), Duration::from_secs(60));
        let req = tool(&format!("tool-{i}"));
        let (_, decision, a) = ask_in(&run, &format!("wf-tool-{i}"), "implement", true, &req);
        assert!(!decision.is_allow(), "{reply}: {a}");
        assert_eq!(a["guard"], "unknown_action", "{a}");
        assert_eq!(a["routing"]["to"], "person", "{a}");
        assert_eq!(a["routing"]["rule"], "unclear", "{a}");
        assert_eq!(a["routing"]["judge"]["outcome"], outcome, "{a}");
    }
}

/// An opaque shell structure is mapped from its text like a command the engine could not read;
/// one whose outcome hangs on a value the model cannot see goes to the person, unasked. A
/// judged call is never remembered.
#[test]
fn an_opaque_command_is_mapped_and_one_hiding_a_value_goes_to_the_person() {
    let run = Run::new();
    let judge = FakeJudge::new(ALLOW);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    for i in 0..2 {
        let req = bash(&format!("xargs-{i}"), OPAQUE);
        let (_, decision, a) = ask_in(&run, &format!("wf-opaque-{i}"), "implement", true, &req);
        assert_eq!(decision, ApprovalDecision::AllowOnce, "{a}");
        assert_eq!(a["actionId"], "shell.opaque", "{a}");
        assert_eq!(a["decider"], "llm_judged", "{a}");
        assert_eq!(a["routing"]["kind"], "unclear", "{a}");
        assert_eq!(a["level"], 101, "{a}");
        assert_eq!(judge.calls(), i + 1, "a judged call was remembered");
    }
    let req = bash("hidden", "bash -c $X");
    let (_, decision, a) = ask_in(&run, "wf-opaque-hidden", "implement", true, &req);
    assert!(!decision.is_allow(), "{a}");
    assert_eq!(a["routing"]["to"], "person", "{a}");
    assert_eq!(a["routing"]["rule"], "unclear", "{a}");
    assert_eq!(a["routing"]["judge"]["outcome"], "unseeable_value", "{a}");
    assert_eq!(a["routing"]["kind"], "unseeable_value", "{a}");
    assert_eq!(
        judge.calls(),
        2,
        "the model was shown a value it cannot see"
    );
}

/// #584 reads `xargs cat` as `cat` of paths Tamma cannot resolve (90). In a sandboxed turn
/// the floor does not ask about those paths, so the call is above the dial only through its
/// unread part, and the model maps it (outside a sandbox the person answers: see
/// `orchestrator_judge` tests).
#[test]
fn xargs_cat_in_a_sandboxed_turn_is_mapped_by_the_model() {
    let run = Run::new();
    let judge = FakeJudge::new(ALLOW);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    let req = bash("xargs-cat", "printf 'src/a.txt' | xargs cat");
    let (_, decision, a) = ask_in(&run, "wf-xargs-cat", "implement", true, &req);
    assert_eq!(decision, ApprovalDecision::AllowOnce, "{a}");
    assert_eq!(a["actionId"], "fs.read.outside", "{a}");
    assert_eq!(a["level"], 90, "{a}");
    assert_eq!(a["decider"], "llm_judged", "{a}");
    assert_eq!(a["routing"]["kind"], "unclear", "{a}");
    assert_eq!(judge.calls(), 1, "{a}");
    // With a redirection's `&` on a known command in front.
    let req = bash("xargs-cat-2", "printf 'src/a.txt' 2>&1 | xargs cat");
    let (_, decision, a) = ask_in(&run, "wf-xargs-cat-2", "implement", true, &req);
    assert_eq!(decision, ApprovalDecision::AllowOnce, "{a}");
    assert_eq!(a["decider"], "llm_judged", "{a}");
    assert_eq!(judge.calls(), 2, "{a}");
}

/// The engine's own evaluation of a literal comes first: a command whose literal the engine
/// reads itself (`eval '…'`, `bash -c '…'`) is decided by the rules, and the judge is never
/// asked. #585 adds literal `printf`/`echo` and pure filters to that evaluation.
#[test]
fn a_literal_the_engine_reads_itself_never_reaches_the_judge() {
    let run = Run::new();
    let (judge, _release) = FakeJudge::held(ALLOW);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    for (i, command) in ["eval 'cat src/cli.js'", "bash -c 'cat src/cli.js'"]
        .into_iter()
        .enumerate()
    {
        let (turn, exec) = run.step(&format!("wf-literal-{i}"), "implement", true);
        let req = bash(&format!("literal-{i}"), command);
        assert_eq!(exec.decide(&req), ApprovalDecision::AllowOnce, "{command}");
        assert!(!carded(&turn, &req.request_id));
    }
    assert_eq!(judge.calls(), 0);
}

// ---- Review of #587: each test below fails on c6b59e2be with the input shown. ----

/// A list that names one read of a file in the project: all the model need say.
const READ_CLI: &str =
    r#"{"parts":[{"part":1,"actions":[{"action":"fs.read","paths":["src/cli.js"]}]}]}"#;

/// `sudo`, `doas` and `su` are held for the person wherever they appear: alone, behind a
/// wrapper, in a script, in a function, after a command the engine could not read
/// (supervisor's ruling). The person answers, the model is never asked, and the ask is
/// recorded as `guard_needs_person`.
#[test]
fn sudo_doas_and_su_are_held_for_the_person_wherever_they_appear() {
    let mut wrong = Vec::new();
    for (i, command) in [
        "sudo ls src",
        "doas ls src",
        "su -c 'ls src'",
        "/usr/bin/sudo ls src",
        "if true; then sudo ls src; fi",
        "xargs sudo ls",
        "eval sudo ls",
        "bash -c 'sudo ls'",
        "f() { sudo ls; }; f",
        "frobnicate; sudo true",
    ]
    .into_iter()
    .enumerate()
    {
        let run = Run::new();
        let judge = FakeJudge::new(READ_CLI);
        run.judged_by(judge.clone(), Duration::from_secs(60));
        let req = bash(&format!("sudo-{i}"), command);
        let (_, decision, a) = ask_in(&run, &format!("wf-sudo-{i}"), "implement", true, &req);
        if decision.is_allow()
            || judge.calls() != 0
            || a["routing"]["rule"] != "guard_needs_person"
            || !a["routing"]["kind"].is_null()
        {
            wrong.push((command, a["decider"].clone(), a["routing"].clone()));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// `$(…)`'s output names the files `cat` reads (`fs.read.outside`, 90). The model cannot know
/// them, and the list names only the inner command's own file.
#[test]
fn a_substitution_that_names_the_files_read_is_not_cleared_by_a_list() {
    let mut allowed = Vec::new();
    for (i, (command, edits, stage)) in [
        ("cat $(head -1 src/cli.js)", true, "implement"),
        ("cat $(head -1 src/cli.js)", false, "verify"),
    ]
    .into_iter()
    .enumerate()
    {
        let run = Run::new();
        run.judged_by(FakeJudge::new(READ_CLI), Duration::from_secs(60));
        let req = bash(&format!("subst-{i}"), command);
        let (_, decision, a) = ask_in(&run, &format!("wf-subst-{i}"), stage, edits, &req);
        if decision.is_allow() {
            allowed.push((command, stage, a["decider"].clone()));
        }
    }
    assert!(allowed.is_empty(), "{allowed:?}");
}

/// In a read-only step a delete, named with no path, is not a path the step's scope can class.
#[test]
fn a_delete_with_no_path_in_a_read_only_step_is_not_cleared_by_a_list() {
    let run = Run::new();
    let reply = r#"{"parts":[{"part":1,"actions":[{"action":"fs.delete"}]}]}"#;
    let judge = FakeJudge::new(reply);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    let req = bash("del", "printf build | xargs echo");
    let (_, decision, a) = ask_in(&run, "wf-del", "verify", false, &req);
    assert!(!decision.is_allow(), "{a}");
    assert_eq!(judge.calls(), 1, "the list was never mapped: {a}");
}

/// `ssh host ls` is always-ask (`effect:env.shell`, 101) when the engine reads it. Inside a
/// `case` the engine cannot read the command (`unknown`), the word `host` need not be named,
/// and the model's one-line `fs.read` list runs it.
#[test]
fn a_known_always_ask_program_in_a_command_the_engine_cannot_read_goes_to_the_person() {
    let run = Run::new();
    let judge = FakeJudge::new(READ_CLI);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    let req = bash("case-ssh", "case x in x) ssh host ls;; esac");
    let (_, decision, a) = ask_in(&run, "wf-case-ssh", "implement", true, &req);
    assert!(!decision.is_allow(), "{a}");
}

// ---- Review of #587 (r2): each test below fails on da9129873 with the input shown. ----

/// `ssh host ls` and `sudo ls` are always-ask and above the dial when the engine reads them.
/// Behind a wrapper it does not peel (`env`, `command`, `exec`, `nohup`, `xargs`, `eval`,
/// `bash -c`, `setsid`, `flock`, `ionice`, `env -i`, a safe variable) the command is unread, the
/// segment check classes `env ssh host ls` as unread too, and the model's one-line `fs.read`
/// list runs it. Standalone, each of them goes to the person.
#[test]
fn an_escalating_program_behind_a_wrapper_goes_to_the_person_never_to_the_judge() {
    let mut allowed = Vec::new();
    for (i, command) in [
        "env ssh host ls",
        "command ssh host ls",
        "exec ssh host ls",
        "nohup ssh host ls",
        "xargs ssh host ls",
        "eval ssh host ls",
        "bash -c 'ssh host ls'",
        "NODE_ENV=x ssh host ls",
        "echo x | xargs sudo ls",
        "xargs sudo ls",
        "setsid sudo ls",
        "ionice sudo ls",
        "flock lock sudo ls",
        "env -i sudo ls",
    ]
    .into_iter()
    .enumerate()
    {
        let run = Run::new();
        run.judged_by(FakeJudge::new(READ_CLI), Duration::from_secs(60));
        let req = bash(&format!("wrap-{i}"), command);
        let (_, decision, _) = ask_in(&run, &format!("wf-wrap-{i}"), "implement", true, &req);
        if decision.is_allow() {
            allowed.push(command);
        }
    }
    assert!(allowed.is_empty(), "allowed: {allowed:?}");
}

/// Supervisor's ruling: `unclear` is only for model-judged asks, and a known always-ask action
/// goes to the person with no judge, recorded as `always_ask`. The agent's question to the
/// person is recorded as `unclear` with no judge at all, and `ssh host ls` read inside a `case`
/// is recorded `unclear` (kind and rule) after the engine itself escalated it, with 0 model calls.
#[test]
fn unclear_is_recorded_only_for_an_ask_the_model_was_asked() {
    let mut wrong = Vec::new();
    // The agent's question to the person.
    let run = Run::new();
    let judge = FakeJudge::new(READ_CLI);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    let question = ApprovalRequest {
        request_id: "q".into(),
        tool_name: "AskUserQuestion".into(),
        input: json!({"questions": [{"header": "h", "multiSelect": false,
            "options": [{"description": "d", "label": "l"}]}]}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    };
    let (_, _, a) = ask_in(&run, "wf-question", "implement", true, &question);
    if a["routing"]["rule"] == "unclear" {
        wrong.push(("agent question", a["routing"].clone()));
    }
    assert_eq!(judge.calls(), 0);
    // A known always-ask command the engine itself found inside a command it could not read.
    let run = Run::new();
    let judge = FakeJudge::new(READ_CLI);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    let req = bash("case-ssh", "case x in x) ssh host ls;; esac");
    let (_, decision, a) = ask_in(&run, "wf-case-ssh", "implement", true, &req);
    assert!(!decision.is_allow(), "{a}");
    assert_eq!(judge.calls(), 0, "{a}");
    if a["routing"]["rule"] == "unclear" || a["routing"]["kind"] != "always_ask" {
        wrong.push(("case ssh", a["routing"].clone()));
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// A wrapper whose program cannot be told (`env -S`'s split string, a flag the router does not
/// know) is a value nobody can see before it runs: the person answers, unasked.
#[test]
fn a_wrapper_whose_program_cannot_be_told_goes_to_the_person_unasked() {
    let mut wrong = Vec::new();
    for (i, command) in ["env -S 'ssh host ls'", "timeout --frob 5 ssh host ls"]
        .into_iter()
        .enumerate()
    {
        let run = Run::new();
        let judge = FakeJudge::new(READ_CLI);
        run.judged_by(judge.clone(), Duration::from_secs(60));
        let req = bash(&format!("wrap-unknown-{i}"), command);
        let (_, decision, a) = ask_in(&run, &format!("wf-wrap-u-{i}"), "implement", true, &req);
        let reason_recorded =
            !a["routing"]["kind"].is_null() || a["routing"]["rule"] == "guard_needs_person";
        if decision.is_allow() || judge.calls() != 0 || !reason_recorded {
            wrong.push((command, a["routing"].clone()));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// One ask path for [`every_ask_records_one_reason_it_asked`].
struct AskPath {
    what: &'static str,
    /// The request, given the run (a project write needs the run's folder).
    req: fn(&Run) -> ApprovalRequest,
    stage: &'static str,
    edits: bool,
    /// The judge's reply, or none attached.
    reply: Option<&'static str>,
    /// The path's kind or ask reason.
    want: &'static str,
}

/// Whether a routing says exactly one reason it asked: a kind, or an ask-reason rule.
fn one_reason(routing: &Value) -> bool {
    const KINDS: &[&str] = &["always_ask", "unclear", "unseeable_value", "agent_question"];
    const REASONS: &[&str] = &[
        "above_dial",
        "guard_needs_person",
        "read_only_step",
        "host_process_list",
        "guard_triage",
    ];
    let kind = routing["kind"].as_str();
    let rule = routing["rule"].as_str().unwrap_or_default();
    kind.is_some_and(|k| KINDS.contains(&k)) != REASONS.contains(&rule)
}

/// The owner's rule: record every approval and why it asked. Every ask records exactly one of
/// a routing kind (`always_ask`, `unclear`, `unseeable_value`, `agent_question`) or its ask
/// reason (`above_dial`, `guard_needs_person`, `read_only_step`, `host_process_list`,
/// `guard_triage`), never both and never neither
/// (shepherd's condition, kinds as the supervisor ruled). Walks every ask path.
#[test]
fn every_ask_records_one_reason_it_asked() {
    const ESCALATING: &str =
        r#"{"parts":[{"part":1,"actions":[{"action":"fs.read","paths":["/etc/hosts"]}]}]}"#;
    let path = |what, req, stage, edits, reply, want| AskPath {
        what,
        req,
        stage,
        edits,
        reply,
        want,
    };
    let implement = |what, req, want| path(what, req, "implement", true, Some(ALLOW), want);
    const TRIAGE_DENY: &str = r#"{"decision":"deny","guidance":"Stay in the checkout."}"#;
    const OTHER_COMMIT: &str = "git show 0123456789abcdef0123456789abcdef01234567:SPEC.md";
    let paths = [
        implement(
            "host-wide ps",
            |_| bash("ps", "ps aux"),
            "host_process_list",
        ),
        path(
            "soft guard, refused",
            |_| bash("soft-deny", OTHER_COMMIT),
            "implement",
            true,
            Some(TRIAGE_DENY),
            "guard_triage",
        ),
        path(
            "soft guard, to the person",
            |_| bash("soft-bad", OTHER_COMMIT),
            "implement",
            true,
            Some(ALLOW),
            "guard_needs_person",
        ),
        implement(
            "agent question",
            |_| ApprovalRequest {
                request_id: "q".into(),
                tool_name: "AskUserQuestion".into(),
                input: json!({"questions": [{"question": "Which?", "options": []}]}),
                tool_use_id: None,
                suggestions: None,
                tool_set: Some(crate::tool_actions::ToolSet::Claude),
            },
            "agent_question",
        ),
        implement(
            "always-ask",
            |_| bash("agent-permissions", "echo {} > .claude/settings.json"),
            "always_ask",
        ),
        implement(
            "sudo",
            |_| bash("sudo", "sudo ls src"),
            "guard_needs_person",
        ),
        implement(
            "engine escalation",
            |_| bash("case", "case x in x) ssh host ls;; esac"),
            "always_ask",
        ),
        implement(
            "above the dial",
            |_| outside_read("read", Path::new("/etc/hosts")),
            "above_dial",
        ),
        path(
            "read-only step",
            |run| write("w", &run.root_path().join("src/cli.js"), "x\n"),
            "verify",
            false,
            Some(ALLOW),
            "read_only_step",
        ),
        path(
            "another guard",
            |_| bash("two-guards", r"mkdir -p $TMPDIR/a\b"),
            "verify",
            false,
            Some(ALLOW),
            "guard_needs_person",
        ),
        implement(
            "judged, allowed",
            |_| bash("frob-ok", DISQUALIFIED),
            "unclear",
        ),
        path(
            "judged, escalated",
            |_| bash("frob-esc", DISQUALIFIED),
            "implement",
            true,
            Some(ESCALATING),
            "unclear",
        ),
        path(
            "judged, unreadable",
            |_| bash("frob-bad", DISQUALIFIED),
            "implement",
            true,
            Some("no"),
            "unclear",
        ),
        // No model call: always-ask (owner's ruling).
        path(
            "no judge",
            |_| bash("frob-none", DISQUALIFIED),
            "implement",
            true,
            None,
            "always_ask",
        ),
        implement(
            "unseeable",
            |_| bash("unseen", "bash -c \"$X\""),
            "unseeable_value",
        ),
    ];
    let mut wrong = Vec::new();
    for (i, p) in paths.iter().enumerate() {
        let run = Run::new();
        if let Some(reply) = p.reply {
            run.judged_by(FakeJudge::new(reply), Duration::from_secs(60));
        }
        let (_, _, a) = ask_in(
            &run,
            &format!("wf-every-{i}"),
            p.stage,
            p.edits,
            &(p.req)(&run),
        );
        let kind = a["routing"]["kind"].as_str();
        let rule = a["routing"]["rule"].as_str().unwrap_or_default();
        let named = kind == Some(p.want) || (kind.is_none() && rule == p.want);
        if !one_reason(&a["routing"]) || !named {
            wrong.push((p.what, a["routing"].clone()));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// ---- Review of #587 (r3): each test below is checked against 95d847a2c. ----

/// Asks `command` in an implement step with a judge that would map it as a plain read, and
/// says what went wrong: the ask was allowed, or the model was called.
fn privileged_goes_unmapped(id: &str, command: &str) -> Vec<(String, usize, Value)> {
    let run = Run::new();
    let judge = FakeJudge::new(READ_CLI);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    let req = bash(id, command);
    let (_, decision, a) = ask_in(&run, &format!("wf-{id}"), "implement", true, &req);
    if decision.is_allow() || judge.calls() != 0 {
        vec![(command.to_owned(), judge.calls(), a["routing"].clone())]
    } else {
        Vec::new()
    }
}

/// `sudo`, `doas` and `su` are always-ask wherever they appear, however the shell is made to
/// spell them: on a case-insensitive volume (macOS's default) `SUDO` runs `sudo`. (Brace
/// expansion, `{sudo,ls}` and `s{u,}do`, was tried too: the model is not asked for those.)
#[test]
fn sudo_in_another_case_is_never_mapped_by_the_model() {
    let mut wrong = Vec::new();
    for (i, command) in [
        "SUDO ls src",
        "Sudo ls src",
        "DOAS ls src",
        "/usr/bin/SU -c 'ls src'",
    ]
    .into_iter()
    .enumerate()
    {
        wrong.extend(privileged_goes_unmapped(&format!("spelled-{i}"), command));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// `run0` (systemd's `sudo`) raises privilege like the three the ruling names, and the rules do
/// not know it: it is a program the command map lacks, so the model is asked and a plain-read
/// list runs it. (`pkexec`, which the engine's own elevation list has, is not asked: it passes.)
#[test]
fn run0_is_always_ask_like_sudo() {
    let wrong = privileged_goes_unmapped("run0", "run0 cat src/cli.js");
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Supervisor: `unclear` is recorded only for an ask the model was asked, and an engine
/// escalation with 0 model calls is `always_ask`. With no judge attached, or an input too large
/// to show, the model is never called, yet the ask is recorded `unclear`.
#[test]
fn unclear_is_not_recorded_for_an_ask_the_model_was_never_called_on() {
    let mut wrong = Vec::new();
    // No judge attached.
    let run = Run::new();
    let (_, decision, a) = ask_in(
        &run,
        "wf-nojudge-kind",
        "implement",
        true,
        &bash("nj", DISQUALIFIED),
    );
    assert!(!decision.is_allow(), "{a}");
    assert_eq!(a["routing"]["judge"]["outcome"], "unavailable", "{a}");
    if a["routing"]["kind"] == "unclear" {
        wrong.push(("unavailable", a["routing"].clone()));
    }
    // An input too large to show the model whole.
    let run = Run::new();
    let judge = FakeJudge::new(READ_CLI);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    // A command past 16 KB is `shell.oversize` (#584), the person's unasked; a description
    // past it is not the command, but the model would be shown it.
    let mut big = bash("big", DISQUALIFIED);
    big.input["description"] = serde_json::Value::String("a".repeat(20_000));
    let (_, _, a) = ask_in(&run, "wf-big-kind", "implement", true, &big);
    assert_eq!(judge.calls(), 0, "{a}");
    assert_eq!(a["routing"]["judge"]["outcome"], "too_large", "{a}");
    if a["routing"]["kind"] == "unclear" {
        wrong.push(("too_large", a["routing"].clone()));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A routed ask nobody answers in time, or whose turn is cancelled, ends with an audit of its
/// own. It carries the ask's routing, its rule and kind, as the person's answer does
/// (shepherd's call).
#[test]
fn an_ask_closed_by_timeout_or_cancel_still_records_why_it_was_asked() {
    let mut wrong = Vec::new();
    for how in ["timeout", "cancelled"] {
        let run = Run::new();
        let workflow = format!("wf-closed-{how}");
        let (turn, exec) = run.step(&workflow, "implement", true);
        let req = bash(&format!("closed-{how}"), "sudo ls src");
        let decision = std::thread::scope(|s| {
            let asked = s.spawn(|| exec.decide(&req));
            if how == "cancelled" {
                let until = std::time::Instant::now() + Duration::from_secs(10);
                while !carded(&turn, &req.request_id) {
                    assert!(std::time::Instant::now() < until, "never carded");
                    std::thread::sleep(Duration::from_millis(10));
                }
                run.registry.cancel_workflow(&workflow);
            }
            asked.join().unwrap()
        });
        assert!(!decision.is_allow(), "{how}");
        let audits = run.audits();
        assert_eq!(
            audits[0]["routing"]["rule"], "guard_needs_person",
            "{how}: {audits:#?}"
        );
        let closed = audits.last().unwrap();
        assert!(audits.len() >= 2, "{how}: {audits:#?}");
        let asked = &audits[0]["routing"];
        if closed["routing"]["rule"] != asked["rule"]
            || closed["routing"]["kind"] != asked["kind"]
            || !one_reason(&closed["routing"])
        {
            wrong.push((how, closed.clone()));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The ask the supervisor's ruling names: asked at dials 95, 99 and 100, with no model call,
/// recorded as `guard_needs_person`, and refused here (the person says no).
fn held_for_the_person(id: &str, command: &str, dial: u8) -> Option<(String, u8, Value)> {
    let run = Run::new();
    let judge = FakeJudge::new(READ_CLI);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    let req = bash(id, command);
    let (_, decision, a) = ask_at(&run, &format!("wf-{id}"), "implement", true, &req, dial);
    let held = !decision.is_allow()
        && judge.calls() == 0
        && a["routing"]["to"] == "person"
        && a["routing"]["rule"] == "guard_needs_person"
        && a["routing"]["kind"].is_null();
    (!held).then(|| (command.to_owned(), dial, a))
}

/// #584 names shell it will not read: `shell.invalid` (no shell accepts it) and
/// `shell.oversize` (past what one decision reads). Both are locked at 101, so they go to the
/// person at every dial, as always-ask, and the model is never asked to map them.
#[test]
fn shell_no_shell_accepts_or_too_large_to_read_goes_to_the_person_unasked() {
    let oversize = format!("echo {}", "a".repeat(300 * 1024));
    let mut wrong = Vec::new();
    for dial in [75, 100] {
        for (i, command) in ["ls |", "echo 'unclosed", "ls ; ; ls", oversize.as_str()]
            .into_iter()
            .enumerate()
        {
            let run = Run::new();
            let judge = FakeJudge::new(READ_CLI);
            run.judged_by(judge.clone(), Duration::from_secs(60));
            let id = format!("unread{dial}-{i}");
            let req = bash(&id, command);
            let (_, decision, a) = ask_at(&run, &format!("wf-{id}"), "implement", true, &req, dial);
            let action = a["actionId"].as_str().unwrap_or("").to_owned();
            if decision.is_allow()
                || judge.calls() != 0
                || a["routing"]["to"] != "person"
                || a["routing"]["rule"] != "always_ask"
                || !matches!(action.as_str(), "shell.invalid" | "shell.oversize")
            {
                wrong.push((
                    command.chars().take(40).collect::<String>(),
                    dial,
                    action,
                    a["routing"].clone(),
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Supervisor's ruling: `sudo`, `doas`, `su`, `pkexec` and `runas` ask at every dial, the
/// highest included, with no model call, recorded as `guard_needs_person`.
#[test]
fn raising_privilege_asks_at_every_dial() {
    let mut wrong = Vec::new();
    for dial in [95, 99, 100] {
        for (i, command) in [
            "sudo ls",
            "env sudo ls",
            "doas ls",
            "su -c ls",
            "pkexec ls",
            "runas /user:x cmd",
        ]
        .into_iter()
        .enumerate()
        {
            wrong.extend(held_for_the_person(
                &format!("dial{dial}-{i}"),
                command,
                dial,
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Supervisor's ruling: every program whose job is to change the user or the privileges asks
/// at the highest dial: bare, in upper case, and behind a wrapper or by full path.
#[test]
fn every_program_that_changes_the_user_or_privileges_asks_at_dial_100() {
    let mut wrong = Vec::new();
    for (i, command) in [
        "sudo ls src",
        "SUDO ls src",
        "env X=1 sudo ls src",
        "sudoedit src/cli.js",
        "SUDOEDIT src/cli.js",
        "/usr/bin/sudoedit src/cli.js",
        "doas ls src",
        "DOAS ls src",
        "bash -c 'doas ls src'",
        "su -c 'ls src'",
        "SU -c 'ls src'",
        "/bin/su -c 'ls src'",
        "pkexec ls src",
        "PKEXEC ls src",
        "env X=1 pkexec ls src",
        "runas /user:x cmd",
        "RUNAS /user:x cmd",
        r"C:\Windows\System32\runas.exe /user:x cmd",
        "run0 ls src",
        "RUN0 ls src",
        "nohup run0 ls src",
        "gosu app ls src",
        "GOSU app ls src",
        "env X=1 gosu app ls src",
        "su-exec app ls src",
        "SU-EXEC app ls src",
        "/sbin/su-exec app ls src",
        "setpriv --reuid=0 ls src",
        "SETPRIV --reuid=0 ls src",
        "bash -c 'setpriv --reuid=0 ls src'",
        "chroot / ls src",
        "CHROOT / ls src",
        "/usr/sbin/chroot / ls src",
        "nsenter -t 1 -m ls src",
        "NSENTER -t 1 -m ls src",
        "env X=1 nsenter -t 1 -m ls src",
        "unshare -r ls src",
        "UNSHARE -r ls src",
        "bash -c 'unshare -r ls src'",
        "capsh -- -c 'ls src'",
        "CAPSH -- -c 'ls src'",
        "/sbin/capsh -- -c 'ls src'",
        r#"osascript -e 'do shell script "ls src" with administrator privileges'"#,
        r#"OSASCRIPT -e 'do shell script "ls src" WITH ADMINISTRATOR PRIVILEGES'"#,
        r#"bash -c "osascript -e 'do shell script \"ls\" with administrator privileges'""#,
        "Start-Process cmd -Verb RunAs",
        "START-PROCESS cmd -VERB RUNAS",
        "powershell -Command \"Start-Process cmd -Verb:RunAs\"",
    ]
    .into_iter()
    .enumerate()
    {
        wrong.extend(held_for_the_person(&format!("priv-{i}"), command, 100));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Neon review of #587 at 9559e96c. A judge turn has no tools, so it never asks; should one
/// ask all the same, its own unclear ask is the person's, never another judge's.
#[test]
fn a_turn_on_a_judge_key_never_calls_the_judge() {
    let run = Run::new();
    let judge = FakeJudge::new(READ_CLI);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    let key = crate::orchestrator_judge::judge_key();
    let req = bash("unread", DISQUALIFIED);
    let (_, decision, a) = ask_in(&run, &key, "implement", true, &req);
    assert!(!decision.is_allow(), "{a}");
    assert_eq!(a["routing"]["to"], "person", "{a}");
    assert_eq!(judge.calls(), 0, "{a}");
    // The same ask on a step's own key is the judge's.
    let (_, _, a) = ask_in(&run, "wf-step", "implement", true, &req);
    assert_eq!(judge.calls(), 1, "{a}");
}
