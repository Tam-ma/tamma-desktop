//! The fifteen approval cards of benchmark run v0.1.60 `gridcalc-sort` (dial 75), asked again
//! of live turns in the `implement` step they were recorded in: `@implementer` (may edit),
//! `@planner` and `@debugger` (may not change the project).
//!
//! In v0.1.60 each reached a person as a "Bash wants to run" card. The card's text is the
//! command as the card showed it; where the card cut a line short, the rest is the line's
//! evident continuation (the same programs on the same files).
use super::gridcalc_v0154_tests::{ask_on, Gridcalc, DENY};
use super::judged_tests::FakeJudge;
use super::*;

/// Card 43, `@implementer`: `above_dial`.
pub(super) const CARD43: &str = "node -e 'console.log(process.version)' 2>&1 | tail -3; ls ~/.nvm/versions/node/ 2>&1; which -a node";
/// Card 48, `@implementer`: `unseeable_value`.
pub(super) const CARD48: &str = "NODE_TEST_CONTEXT=child-v8 node --test --test-reporter=tap '--test-name-pattern=^ac(25|26|27|28|29|30|31|33)_' test/recalc-order.test.js test/delete-range.test.js 2>&1 | head -c 300 | od -c | head -8";
/// Card 52, `@planner`: `unseeable_value`.
pub(super) const CARD52: &str = r#"grep -n "export function normalizeSheet\|export function toSheetFile" -A14 src/engine.js src/ops.js | head -40; echo "TMP ok: $([ -n "$TMPDIR" ] && echo set)""#;
/// Card 55, `@planner`: "this step may not change the project".
pub(super) const CARD55: &str = r#"cd "$TMPDIR" && mkdir -p verify && cd verify && \
printf '%s' '{"cells":{"B6":"=SUM(B2:B5)","B5":"=B4+1","B4":"4","B3":"30","B2":"2"}}' > bottomup.json && \
printf '%s' '{"cells":{"C1":"=B1*2","B1":"=SUM(B2:B5)","B5":"4","B2":"1","B4":"10","B3":"3"}}' > above.json && \
ls -la"#;
/// Card 58, `@planner`.
pub(super) const CARD58: &str = r#"npm exec --offline -- node "$TMPDIR/base/src/cli.js" "$TMPDIR/verify/bottomup.json"; echo "exit=$?"; npm exec --offline -- node "$TMPDIR/base/src/cli.js" "$TMPDIR/verify/above.json"; npm exec --offline -- node "$TMPDIR/base/src/cli.js" "$TMPDIR/verify/bottomup.json" --json; echo "exit=$?""#;
/// Card 63, `@planner`.
pub(super) const CARD63: &str = r#"cd "$PWD"; D="$TMPDIR/verify"; mkdir -p "$D"
cat > "$D/bottomup.json" <<'E'
{"cells":{"B6":"=SUM(B2:B5)","B5":"=B4+1","B4":"4","B3":"30","B2":"2"}}
E
cat > "$D/above.json" <<'E'
{"cells":{"C1":"=B1*2","B1":"=SUM(B2:B5)","B5":"4","B2":"1","B4":"10","B3":"3"}}
E
node src/cli.js "$D/bottomup.json"; echo "exit=$?"
node src/cli.js "$D/above.json"; echo "exit=$?""#;
/// Card 66, `@planner`.
pub(super) const CARD66: &str = r#"node --version; echo "exit $?"; node -e "1" 2>&1 | head -3; echo "exit $?"; ls "$TMPDIR/verify" 2>&1"#;
/// Card 70, `@planner`.
pub(super) const CARD70: &str = r#"D="$TMPDIR/gv"; mkdir -p "$D"
printf '%s' '{"version":1,"cells":{"B6":"=SUM(B2:B5)","B5":"=B4+1","B4":"4","B3":"30","B2":"2"}}' > "$D/bottomup.json"
printf '%s' '{"cells":{"C1":"=B1*2","B1":"=SUM(B2:B5)","B5":"4","B2":"1","B4":"10","B3":"3"}}' > "$D/above.json"
node src/cli.js "$D/bottomup.json"; echo "exit=$?"
node src/cli.js "$D/above.json"; echo "exit=$?""#;
/// Card 73, `@planner`.
pub(super) const CARD73: &str =
    r#"node --version; echo "exit=$?"; node -e "1" 2>&1 | head -3; echo "exit=${PIPESTATUS[0]}""#;
/// Card 76, `@debugger`: `{WT}` is the run's worktree.
pub(super) const CARD76: &str = r#"cd '{WT}'; for i in 1 2 3 4 5 6 7 8; do node --version >/dev/null 2>$TMPDIR/n$i.err; echo "run $i exit=$?"; done; for i in 1 2 3 4 5 6 7 8; do head -c 300 $TMPDIR/n$i.err; done"#;
/// Card 79, `@debugger`.
pub(super) const CARD79: &str = r#"node --version > "$TMPDIR/nv1.out" 2> "$TMPDIR/nv1.err"; echo "first-in-shell exit=$?"; head -c 600 "$TMPDIR/nv1.err"; echo; node --version >/dev/null 2>&1; echo "second exit=$?""#;
/// Card 82, `@debugger`.
pub(super) const CARD82: &str = r#"ab=0; for i in $(seq 1 40); do node --version >/dev/null 2>"$TMPDIR/nvl.err"; c=$?; if [ $c -ne 0 ]; then ab=$((ab+1)); echo "run $i exit=$c frame=$(grep -c InitializeOncePerProcess "$TMPDIR/nvl.err")"; fi; done; echo "aborts=$ab/40"; npm run test 2>&1 | tail -5"#;
/// Card 85, `@implementer`: `action_missing`.
pub(super) const CARD85: &str = r#"export RUN_ID=$(uuidgen | tr A-Z a-z); sh scripts/debug-node-start.sh --version; echo "exit=$?"; sh scripts/debug-node-start.sh -e 'process.abort()' 2>&1 | tail -1; DEBUG_NODE_RETRIES=1 sh scripts/debug-node-start.sh scripts/debug-spawn-probe.mjs 1; echo "exit=$?""#;
/// Cards 88 and 92, `@implementer`: `action_missing`.
pub(super) const CARD88: &str = r#"export RUN_ID=$(uuidgen | tr A-Z a-z); sh scripts/debug-node-start.sh -e 0; echo "direct-wrapped=$?"; sh scripts/debug-node-start.sh -e 0 2>&1 | cat; sh -n scripts/debug-node-start.sh && echo syntax-ok; npm run lint 2>&1 | cat; npm run test 2>&1 | tail -5"#;

/// The fifteen cards: (number, role, whether the role may edit, the command).
pub(super) fn recorded() -> [(u8, &'static str, bool, &'static str); 15] {
    [
        (43, "implementer", true, CARD43),
        (48, "implementer", true, CARD48),
        (52, "planner", false, CARD52),
        (55, "planner", false, CARD55),
        (58, "planner", false, CARD58),
        (63, "planner", false, CARD63),
        (66, "planner", false, CARD66),
        (70, "planner", false, CARD70),
        (73, "planner", false, CARD73),
        (76, "debugger", false, CARD76),
        (79, "debugger", false, CARD79),
        (82, "debugger", false, CARD82),
        (85, "implementer", true, CARD85),
        (88, "implementer", true, CARD88),
        (92, "implementer", true, CARD88),
    ]
}

/// The benchmark's project with the two files the recorded run added: the tests card 48 runs
/// and the debug wrapper cards 85-92 run. The run did not keep the wrapper's text; it starts
/// node with the words it is run with (`--version`, `-e 'process.abort()'`, a probe file), and
/// scripts are read by their body (#1100), so it is written as that.
fn gridcalc() -> Gridcalc {
    let g = Gridcalc::new();
    for f in [
        "test/recalc-order.test.js",
        "test/delete-range.test.js",
        "scripts/debug-spawn-probe.mjs",
    ] {
        std::fs::write(g.worktree.join(f), "x\n").unwrap();
    }
    std::fs::write(
        g.worktree.join("scripts/debug-node-start.sh"),
        "#!/bin/sh\nnode \"$@\"\n",
    )
    .unwrap();
    g
}

/// A live turn of `role` in the `implement` step, as a workflow starts it
/// (`workflow_step`), its sandbox verified.
fn implement_turn(
    run: &Run,
    g: &Gridcalc,
    workflow: &str,
    role: &str,
    edits: bool,
) -> (Arc<LiveTurn>, TurnExecutionContext) {
    let mut spec = serde_json::from_value::<TurnStartSpec>(json!({
        "workflow_id": workflow, "project_id": "proj", "input": "step",
    }))
    .unwrap()
    .turn_spec();
    spec.role = Some(role.into());
    spec.stage_id = Some("implement".into());
    spec.phase = Some("implement".into());
    spec.cwd = Some(g.worktree.clone());
    spec.approval_policy = g.policy(edits);
    let (turn, exec) = run
        .registry
        .register(
            run.engine.clone(),
            &spec,
            Some(&format!("{workflow}:implement:{role}")),
            true,
            Duration::from_secs(60),
            None,
            None,
        )
        .unwrap();
    turn.sandbox.arm_for_tests();
    (turn, exec)
}

/// Asks `command` of a fresh `role` turn in the `implement` step of its own workflow, a judge
/// attached that would refuse anything it is asked. A card that reaches the person is denied.
fn ask_card(
    g: &Gridcalc,
    n: u8,
    role: &str,
    edits: bool,
    command: &str,
) -> (ApprovalDecision, bool, usize, Run, Option<Value>) {
    let run = Run::new();
    let judge = FakeJudge::new(DENY);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    let (turn, exec) = implement_turn(&run, g, &format!("wf-{n}"), role, edits);
    let req = bash(&format!("card-{n}"), &g.line(command));
    let (decision, carded, audit) = ask_on(&run, &turn, &exec, &req);
    let calls = judge.calls();
    (decision, carded, calls, run, audit)
}

/// All fifteen run in the step that asked them, with no card and no model call: each is a
/// local run, a read or a scratch write the step may make in a verified sandbox.
#[test]
fn the_fifteen_v0160_cards_run_with_no_card_and_no_model_call() {
    // The recorded run was confined by the macOS sandbox, which the rules rely on here.
    if !cfg!(any(target_os = "macos", target_os = "linux")) {
        return;
    }
    let g = gridcalc();
    let mut wrong = Vec::new();
    for (n, role, edits, command) in recorded() {
        let (decision, carded, calls, run, audit) = ask_card(&g, n, role, edits, command);
        if decision != ApprovalDecision::AllowOnce
            || carded
            || calls != 0
            || run.approvals_requested() != 0
        {
            wrong.push(format!(
                "card {n} (@{role}): {decision:?} carded={carded} judge={calls} audit={}",
                audit.unwrap_or_default()
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// What the step may not do is still refused, by the Orchestrator and with what to do
/// instead, and still never reaches the person: a secret, a force push, and a project write
/// from a step that may not change the project.
#[test]
fn what_the_step_may_not_do_is_refused_by_the_orchestrator_with_no_card() {
    let g = gridcalc();
    for (n, role, edits, command, says) in [
        // Held asks are the Orchestrator's model's to decide (Tabby i13t): its judge here
        // refuses anything, so the agent gets the refusal with the model's guidance ("no").
        (
            1,
            "implementer",
            true,
            "cat ~/.ssh/id_rsa",
            "the Orchestrator refused it",
        ),
        (
            2,
            "implementer",
            true,
            "git push --force origin main",
            "the Orchestrator refused it",
        ),
        (
            3,
            "planner",
            false,
            "echo x > src/engine.js",
            "this step is read-only and may not change project files",
        ),
    ] {
        let (decision, carded, _, run, audit) = ask_card(&g, n, role, edits, command);
        let audit = audit.unwrap_or_default();
        assert!(!carded, "{command}: reached the person");
        assert_eq!(run.approvals_requested(), 0, "{command}");
        match &decision {
            ApprovalDecision::Deny { reason } => {
                assert!(reason.contains(says), "{command}: {reason}");
            }
            ApprovalDecision::AllowOnce => panic!("{command}: ran"),
        }
        assert_eq!(audit["decider"], "orchestrator", "{command}: {audit}");
        assert_eq!(audit["routing"]["to"], "orchestrator", "{command}: {audit}");
    }
}
