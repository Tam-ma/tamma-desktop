use std::sync::Mutex;

use super::*;
use crate::decision::{
    AbstractContext, ActionCategory, ActionEntry, ActionRef, ChoiceSet, DecisionReason,
    LocalContext, ReasonCode,
};
use crate::matrix::{PartArgs, PartDecision};

fn part(
    command: &str,
    sub: Option<&str>,
    options: &[&str],
    kinds: &[&str],
    action: &str,
) -> PartDecision {
    PartDecision {
        command: command.into(),
        subcommand: sub.map(Into::into),
        action_id: action.into(),
        level: if action == "fs.read" { 1 } else { 85 },
        reason: "map".into(),
        raised_by: None,
        net: None,
        args: PartArgs {
            options: options.iter().map(|s| (*s).to_owned()).collect(),
            arg_kinds: kinds.iter().map(|s| (*s).to_owned()).collect(),
        },
    }
}

/// The gridcalc run's repeated ask, as its audit recorded it: `npm run … | tail -n …`.
fn npm_run_tail() -> Vec<PartDecision> {
    vec![
        part("npm", Some("run"), &[], &["positional"], "shell.run.local"),
        part("tail", None, &["-n"], &["option", "positional"], "fs.read"),
    ]
}

fn request(primary: ActionEntry, parts: Vec<PartDecision>) -> DecisionRequest {
    DecisionRequest {
        project_id: "p".into(),
        run_id: "r".into(),
        kind: DecisionKind::ToolApproval,
        action: ActionRef {
            primary,
            additional: Vec::new(),
            parts,
            net_target: None,
        },
        concrete: LocalContext::default(),
        abstract_view: AbstractContext::new("shell.run.local", ActionCategory::Other, 85),
        choices: ChoiceSet::tool_approval(),
    }
}

fn shell() -> DecisionRequest {
    request(
        ActionEntry::known("shell.run.local", "Run a local command", 85),
        npm_run_tail(),
    )
}

fn ok(req: &DecisionRequest) -> ShapeKey {
    shape_key(req, CwdClass::Run).expect("rememberable")
}

fn refused_because(req: &DecisionRequest) -> NotRememberable {
    shape_key(req, CwdClass::Run).expect_err("must not be remembered")
}

#[test]
fn the_same_shape_has_the_same_key_and_no_values() {
    let a = ok(&shell());
    let b = ok(&shell());
    assert_eq!(a, b);
    assert!(a.key.starts_with("v1:"));
    assert_eq!(a.shape, "npm run <1 arg> · tail -n <1 arg>");
    assert_eq!(a.action_id, "shell.run.local");
}

#[test]
fn options_kinds_actions_cwd_and_step_kind_change_the_key() {
    let base = ok(&shell()).key;
    let mut other_option = shell();
    other_option.action.parts[1].args.options = vec!["-f".into()];
    assert_ne!(ok(&other_option).key, base);

    let mut more_args = shell();
    more_args.action.parts[0]
        .args
        .arg_kinds
        .push("positional".into());
    assert_ne!(ok(&more_args).key, base);

    let mut other_action = shell();
    other_action.action.parts[0].action_id = "test.run".into();
    assert_ne!(ok(&other_action).key, base);

    let scratch = shape_key(&shell(), CwdClass::Scratch).unwrap();
    assert_ne!(scratch.key, base);
    assert!(scratch.shape.ends_with("(in scratch)"));

    let mut read_only = shell();
    read_only.action.primary = read_only
        .action
        .primary
        .clone()
        .with_out_of_scope(true)
        .with_read_only_turn(true);
    let ro = ok(&read_only);
    assert_ne!(ro.key, base);
    assert!(ro.shape.ends_with("(read-only step)"));
}

#[test]
fn a_non_shell_tool_is_keyed_by_its_action() {
    let edit = request(
        ActionEntry::known("fs.write.ci", "Change CI", 85),
        Vec::new(),
    );
    let k = ok(&edit);
    assert_eq!(k.shape, "fs.write.ci");
}

// Each guard below is checked against the same request without the reason, so removing the
// guard fails the test.

#[test]
fn an_always_ask_action_is_never_remembered() {
    let mut req = shell();
    req.action.primary.level = Some(ALWAYS_HUMAN);
    assert_eq!(refused_because(&req), NotRememberable::AlwaysAsk);
    let mut part = shell();
    part.action.parts[0].level = ALWAYS_HUMAN;
    assert_eq!(refused_because(&part), NotRememberable::AlwaysAsk);
}

#[test]
fn unknown_tools_and_actions_are_never_remembered() {
    for id in ["unknown", "tool:unknown", "mcp.unclassified"] {
        let req = request(ActionEntry::known(id, "x", 85), Vec::new());
        assert_eq!(
            refused_because(&req),
            NotRememberable::UnknownAction,
            "{id}"
        );
    }
    let req = request(ActionEntry::unknown("fs.write", "x"), Vec::new());
    assert_eq!(refused_because(&req), NotRememberable::UnknownAction);
    let mut part = shell();
    part.action.parts[0].action_id = "unknown".into();
    assert_eq!(refused_because(&part), NotRememberable::UnknownAction);
}

#[test]
fn opaque_shell_is_never_remembered() {
    let req = request(ActionEntry::known(SHELL_OPAQUE, "x", 95), npm_run_tail());
    assert_eq!(refused_because(&req), NotRememberable::Opaque);
    let mut part = shell();
    part.action.parts[1].reason = SHELL_OPAQUE.into();
    assert_eq!(refused_because(&part), NotRememberable::Opaque);
    for placeholder in ["<grammar_rejected>", "<script>", "<other>", "<unread>"] {
        let mut p = shell();
        p.action.parts[0].command = placeholder.into();
        assert_eq!(
            refused_because(&p),
            NotRememberable::Opaque,
            "{placeholder}"
        );
    }
}

#[test]
fn action_missing_is_never_remembered() {
    let mut req = shell();
    req.action.parts[0].reason = ACTION_MISSING.into();
    assert_eq!(refused_because(&req), NotRememberable::ActionMissing);
}

#[test]
fn an_env_floor_raise_is_never_remembered() {
    let mut req = shell();
    req.action.additional.push(ActionEntry::known(
        "env.staging.write",
        "Change staging",
        90,
    ));
    assert_eq!(refused_because(&req), NotRememberable::Raised);
}

#[test]
fn a_raised_part_is_never_remembered() {
    for by in [
        "outside",
        "network",
        "secret",
        "no_sandbox",
        "write_then_read",
    ] {
        let mut req = shell();
        req.action.parts[0].raised_by = Some(by.into());
        assert_eq!(refused_because(&req), NotRememberable::RaisedBy, "{by}");
    }
}

#[test]
fn forced_refused_and_out_of_scope_entries_are_never_remembered() {
    let mut forced = shell();
    forced.action.primary = forced.action.primary.clone().with_force_human(
        true,
        Some(DecisionReason::new(ReasonCode::PolicyHumanRequired)),
    );
    assert_eq!(refused_because(&forced), NotRememberable::ForceHuman);

    let mut refused = shell();
    refused.action.primary = refused.action.primary.clone().with_refused(true, None);
    assert_eq!(refused_because(&refused), NotRememberable::Refused);

    let mut scope = shell();
    scope.action.primary = scope.action.primary.clone().with_out_of_scope(true);
    assert_eq!(refused_because(&scope), NotRememberable::OutOfScope);
}

#[test]
fn a_change_of_folder_is_never_remembered() {
    let mut req = shell();
    req.action
        .parts
        .insert(0, part("cd", None, &[], &["positional"], "fs.read"));
    assert_eq!(refused_because(&req), NotRememberable::ChangesDirectory);
}

/// A remembered `curl https://a.example` must never answer `curl https://b.example`: the host
/// is a value, so nothing that reaches a host, URL or page is remembered by shape.
#[test]
fn nothing_that_reaches_a_host_is_remembered() {
    // The guard's control: the same request without the network facts is remembered.
    let curl = || {
        request(
            ActionEntry::known("shell.run.local", "Run a local command", 85),
            vec![part(
                "curl",
                None,
                &["-s"],
                &["option", "positional"],
                "shell.run.local",
            )],
        )
    };
    ok(&curl());

    let mut target = curl();
    target.action.net_target = Some(crate::matrix::NetTargetEvent {
        class: "public".into(),
        kind: None,
        method: "read".into(),
        ident: "none".into(),
        ident_result: "ok".into(),
        family: "v4".into(),
        port_class: None,
    });
    assert_eq!(refused_because(&target), NotRememberable::Network);

    let mut scanned = curl();
    scanned.action.parts[0].net = Some(
        serde_json::from_value(serde_json::json!({"host_class": "unknown", "targets": 1})).unwrap(),
    );
    assert_eq!(refused_because(&scanned), NotRememberable::Network);

    for action in [
        "web.fetch",
        "web.search",
        "net.download",
        "browser.open.public",
    ] {
        let req = request(ActionEntry::known(action, "reach", 40), Vec::new());
        assert_eq!(refused_because(&req), NotRememberable::Network, "{action}");
    }
    let mut part_reaches = curl();
    part_reaches.action.parts[0].action_id = "net.request.send".into();
    assert_eq!(refused_because(&part_reaches), NotRememberable::Network);
}

#[test]
fn only_tool_approvals_are_remembered() {
    let mut req = shell();
    req.kind = DecisionKind::PlanAcceptance;
    assert_eq!(refused_because(&req), NotRememberable::NotToolApproval);
}

/// In-memory source: rows of (key, source, decision).
#[derive(Debug, Default)]
struct Rows(Mutex<Vec<(String, MemorySource, MemoryDecision)>>);

impl ApprovalMemorySource for Rows {
    fn lookup(&self, key: &str, sources: &[MemorySource]) -> Option<Remembered> {
        let rows = self.0.lock().unwrap();
        sources.iter().find_map(|s| {
            rows.iter()
                .enumerate()
                .rev()
                .find(|(_, (k, src, _))| k == key && src == s)
                .map(|(i, (_, src, d))| Remembered {
                    entry_id: format!("am-{i}"),
                    decision: *d,
                    source: *src,
                })
        })
    }

    fn remember(&self, e: &NewMemory<'_>) -> Option<String> {
        let mut rows = self.0.lock().unwrap();
        rows.push((e.key.key.clone(), e.source, e.decision));
        Some(format!("am-{}", rows.len() - 1))
    }
}

#[test]
fn a_persons_ask_reads_only_the_persons_decisions() {
    let rows = Arc::new(Rows::default());
    let memory = ApprovalMemory::new(Some(rows.clone()));
    let key = ok(&shell());
    let orch = NewMemory {
        key: &key,
        decision: MemoryDecision::Allow,
        source: MemorySource::Orchestrator,
        decided_by: "orchestrator",
        source_request_id: Some("r1"),
    };
    assert_eq!(memory.remember(&orch).as_deref(), Some("am-0"));
    // The Orchestrator's own decision never answers an ask that goes to the person.
    let asked = answer_from_memory_or_route(&memory, Some(&key), MemorySource::Person, || "asked");
    assert_eq!(asked, Answer::Routed("asked"));
    // It does answer the Orchestrator.
    let by_orch =
        answer_from_memory_or_route(&memory, Some(&key), MemorySource::Orchestrator, || "asked");
    assert!(matches!(by_orch, Answer::Remembered(r) if r.source == MemorySource::Orchestrator));
    // A person's refusal comes first for both.
    let person = NewMemory {
        decision: MemoryDecision::Deny,
        source: MemorySource::Person,
        decided_by: "desktop",
        ..orch
    };
    memory.remember(&person);
    for answerer in [MemorySource::Person, MemorySource::Orchestrator] {
        let got = answer_from_memory_or_route(&memory, Some(&key), answerer, || "asked");
        assert_eq!(
            got,
            Answer::Remembered(Remembered {
                entry_id: "am-1".into(),
                decision: MemoryDecision::Deny,
                source: MemorySource::Person,
            })
        );
    }
}

#[test]
fn no_key_or_no_memory_always_routes() {
    let rows = Arc::new(Rows::default());
    let memory = ApprovalMemory::new(Some(rows));
    let key = ok(&shell());
    memory.remember(&NewMemory {
        key: &key,
        decision: MemoryDecision::Allow,
        source: MemorySource::Person,
        decided_by: "desktop",
        source_request_id: None,
    });
    assert_eq!(
        answer_from_memory_or_route(&memory, None, MemorySource::Person, || 7),
        Answer::Routed(7)
    );
    assert_eq!(
        answer_from_memory_or_route(
            &ApprovalMemory::default(),
            Some(&key),
            MemorySource::Person,
            || 7
        ),
        Answer::Routed(7)
    );
    assert!(ApprovalMemory::default()
        .remember(&NewMemory {
            key: &key,
            decision: MemoryDecision::Allow,
            source: MemorySource::Person,
            decided_by: "desktop",
            source_request_id: None,
        })
        .is_none());
}
