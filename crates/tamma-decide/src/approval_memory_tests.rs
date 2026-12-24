use std::sync::Mutex;

use super::*;
use crate::decision::{
    AbstractContext, ActionCategory, ActionEntry, ActionRef, ChoiceSet, DecisionKind,
    DecisionReason, LocalContext, ReasonCode, ALWAYS_HUMAN,
};
use crate::matrix::PartDecision;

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
        options: options.iter().map(|s| (*s).to_owned()).collect(),
        arg_kinds: kinds.iter().map(|s| (*s).to_owned()).collect(),
        opaque_cause: None,
        text: None,
        prefixed: false,
        positionals: Vec::new(),
        inline_code: false,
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
            secret_token: None,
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

/// The reason the deterministic rules give at dial 0, as the gate reads it.
fn rules_reason(req: &DecisionRequest) -> ReasonCode {
    crate::decision::DecisionModule::with_rules(0)
        .decide_with_audit(req)
        .1
        .reason
        .code()
}

fn ok(req: &DecisionRequest) -> ShapeKey {
    rememberable_key(req, CwdClass::Run, "", rules_reason(req)).expect("rememberable")
}

fn refused_because(req: &DecisionRequest) -> NotRememberable {
    rememberable_key(req, CwdClass::Run, "", rules_reason(req)).expect_err("must not be remembered")
}

#[test]
fn the_same_shape_has_the_same_key_and_no_values() {
    let a = ok(&shell());
    let b = ok(&shell());
    assert_eq!(a, b);
    assert!(a.key.starts_with("v2:"));
    assert_eq!(a.shape, "npm run <1 arg> · tail -n <1 arg>");
    assert_eq!(a.action_id, "shell.run.local");
}

#[test]
fn options_kinds_actions_cwd_and_step_kind_change_the_key() {
    let base = ok(&shell()).key;
    let mut other_option = shell();
    other_option.action.parts[1].options = vec!["-f".into()];
    assert_ne!(ok(&other_option).key, base);

    let mut more_args = shell();
    more_args.action.parts[0]
        .arg_kinds
        .push("positional".into());
    assert_ne!(ok(&more_args).key, base);

    let mut other_action = shell();
    other_action.action.parts[0].action_id = "test.run".into();
    assert_ne!(ok(&other_action).key, base);

    let scratch = shape_key(&shell(), CwdClass::Scratch, "").unwrap();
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
}

#[test]
fn unknown_tools_and_actions_are_never_remembered() {
    // As the gate builds them: an unknown tool has no level; an unclassified MCP tool and a
    // shell part whose folder or target is unknown sit at 101.
    let req = request(ActionEntry::unknown("tool:unknown", "Run tool"), Vec::new());
    assert_eq!(refused_because(&req), NotRememberable::UnknownAction);
    for id in ["mcp.unclassified", "unknown"] {
        let req = request(ActionEntry::known(id, "x", ALWAYS_HUMAN), Vec::new());
        assert_eq!(refused_because(&req), NotRememberable::AlwaysAsk, "{id}");
    }
    let req = request(ActionEntry::unknown("fs.write", "x"), Vec::new());
    assert_eq!(refused_because(&req), NotRememberable::UnknownAction);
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
    assert_eq!(refused_because(&forced), NotRememberable::GuardNeedsPerson);

    let mut refused = shell();
    refused.action.primary = refused.action.primary.clone().with_refused(true, None);
    assert_eq!(refused_because(&refused), NotRememberable::GuardNeedsPerson);

    let mut scope = shell();
    scope.action.primary = scope.action.primary.clone().with_out_of_scope(true);
    assert_eq!(refused_because(&scope), NotRememberable::GuardNeedsPerson);
}

/// A wildcard, `.` or `..` stands for every file it matches: `rm -r *` must not share a key
/// with `rm -r a`.
#[test]
fn a_wildcard_or_dot_argument_is_never_remembered() {
    let with = |words: &[&str]| {
        let mut req = shell();
        req.action.parts[0].positionals = words.iter().map(|w| (*w).to_owned()).collect();
        req
    };
    ok(&with(&["a", "sub/b.js", "-", "a..b", "x:y", "./a"]));
    for word in [
        "*",
        "b*",
        "a?",
        "[ab]",
        ".",
        "..",
        "./",
        "../..",
        "sub/*.js",
        "{a,b}",
        "a{1..9}",
        "~",
        "~/x",
        "$DIR",
        "${DIR}/a",
        ":/",
        ":(top)",
        ":/src",
        "../a",
        "../package.json",
        "sub/../../a",
        "..\\a",
    ] {
        assert_eq!(
            refused_because(&with(&[word])),
            NotRememberable::WideArgument,
            "{word}"
        );
    }
}

/// Inline code is a value the shape can't see: `python3 -c 'print(1)'` keys as `python3 -c
/// <1 arg>`, as any other program would.
#[test]
fn inline_code_is_never_remembered() {
    let with = |program: &str, option: &str| {
        let mut req = shell();
        req.action.parts[0].command = program.to_owned();
        req.action.parts[0].options = vec![option.to_owned()];
        req
    };
    ok(&with("python3", "-v"));
    ok(&with("node", "-c"));
    for (program, option) in [
        ("python3", "-c"),
        ("python", "-c"),
        ("node", "-e"),
        ("node", "--eval"),
        ("perl", "-e"),
        ("perl", "-E"),
        ("node", "-p"),
        ("node", "--print"),
    ] {
        assert_eq!(
            refused_because(&with(program, option)),
            NotRememberable::InlineCode,
            "{program} {option}"
        );
    }
    // A `*.eval` or `*.stdin` form of the command map (`echo … | python3 -`).
    let mut stdin = shell();
    stdin.action.parts[0].inline_code = true;
    assert_eq!(refused_because(&stdin), NotRememberable::InlineCode);
    // An interpreter given `-` reads its program from stdin; a script file does not.
    let program = |command: &str, words: &[&str]| {
        let mut req = shell();
        req.action.parts[0].command = command.to_owned();
        req.action.parts[0].positionals = words.iter().map(|w| (*w).to_owned()).collect();
        req
    };
    ok(&program("python", &["a.py"]));
    ok(&program("cat", &["-"]));
    for command in ["python", "python3", "node", "perl"] {
        assert_eq!(
            refused_because(&program(command, &["-"])),
            NotRememberable::InlineCode,
            "{command} -"
        );
    }
    // Review 5: a `--opt=value` value comes ahead of the `-`, and `uv`/`poetry` hand
    // `python` its code with `-c` or `-`; a script through them is still remembered.
    assert_eq!(
        refused_because(&program("node", &["module", "-", "arg1"])),
        NotRememberable::InlineCode
    );
    ok(&program("uv", &["python", "scripts/seed.py", "--small"]));
    ok(&program("poetry", &["python3", "scripts/seed.py"]));
    for (command, words) in [
        ("uv", ["python", "-c"]),
        ("uv", ["python3", "-"]),
        ("poetry", ["python", "-c"]),
        ("poetry", ["python", "-"]),
    ] {
        assert_eq!(
            refused_because(&program(command, &words)),
            NotRememberable::InlineCode,
            "{command} {words:?}"
        );
    }
}

/// `npm test` in `sub` reads `sub/package.json`: each working folder is its own key.
#[test]
fn the_working_folder_is_in_the_key() {
    let at =
        |folder| rememberable_key(&shell(), CwdClass::Run, folder, rules_reason(&shell())).unwrap();
    assert_ne!(at("").key, at("sub").key);
    assert_ne!(at("sub").key, at("sub/deeper").key);
    assert!(at("sub").shape.ends_with("(in sub)"), "{}", at("sub").shape);
}

/// `FOO=1 ls` and `PATH=/tmp ls` read as the same `ls`: the variable's value is not in the
/// shape, and it can change what runs.
#[test]
fn a_variable_or_wrapper_in_front_is_never_remembered() {
    ok(&shell());
    let mut req = shell();
    req.action.parts[0].prefixed = true;
    assert_eq!(refused_because(&req), NotRememberable::Prefixed);
}

/// A part no map entry reads keys only on its program and argument count, so `node /tmp/a.js`
/// would answer `node a.js`.
#[test]
fn a_part_no_map_entry_reads_is_never_remembered() {
    ok(&shell());
    for reason in ["map.unlisted_option", "map.positional_kind_failed"] {
        let mut req = shell();
        req.action.parts[0].reason = reason.into();
        assert_eq!(refused_because(&req), NotRememberable::Unmapped, "{reason}");
    }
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

/// The path is a value: a remembered read of one file outside the project must never answer a
/// read of another.
#[test]
fn nothing_outside_the_project_is_remembered() {
    ok(&shell());
    assert_eq!(
        shape_key(&shell(), CwdClass::Outside, "").unwrap_err(),
        NotRememberable::OutsideProject
    );
    for action in ["fs.read.outside", "fs.write.outside", "fs.delete.outside"] {
        let req = request(ActionEntry::known(action, "outside", 90), Vec::new());
        assert_eq!(
            refused_because(&req),
            NotRememberable::OutsideProject,
            "{action}"
        );
        let mut part = shell();
        part.action.parts[1].action_id = action.into();
        assert_eq!(
            refused_because(&part),
            NotRememberable::OutsideProject,
            "{action}"
        );
    }
}

/// `rm -rv x` and `rm -rf x` read as the same shape (`rm <other> <1 arg>`: the command map never
/// keeps a bundle of short options, which could carry a value), so remembering one would answer
/// the other. A part with an option the shape could not read is never remembered; the options
/// it can read keep their own keys.
#[test]
fn a_key_never_widens_across_options_it_cannot_read() {
    let rm = |options: &[&str]| {
        request(
            ActionEntry::known("fs.delete", "Delete files", 50),
            vec![part(
                "rm",
                None,
                options,
                &["option", "positional"],
                "fs.delete",
            )],
        )
    };
    // As the command map reads `rm -rv x` and `rm -rf x`.
    assert_eq!(
        refused_because(&rm(&["<other>"])),
        NotRememberable::UnreadOption
    );
    // Options it reads one by one each make their own key.
    let r = ok(&rm(&["-r"]));
    let rf = ok(&rm(&["-f", "-r"]));
    let rv = ok(&rm(&["-r", "-v"]));
    assert_ne!(r.key, rf.key);
    assert_ne!(rv.key, rf.key);
    assert_eq!(rf.shape, "rm -f -r <1 arg>");
}

/// Memory is consulted only after the always-ask and guard rules: it answers an ask the rules
/// escalated for being above the dial, or a read-only step's out-of-scope command, and nothing
/// else.
#[test]
fn memory_answers_only_an_ask_above_the_dial() {
    let req = shell();
    assert_eq!(
        escalation_is_rememberable(ReasonCode::ExceedsDial, &req),
        Ok(())
    );
    for (reason, why) in [
        (
            ReasonCode::PolicyHumanRequired,
            NotRememberable::GuardNeedsPerson,
        ),
        (
            ReasonCode::OutsideProject,
            NotRememberable::GuardNeedsPerson,
        ),
        (ReasonCode::OutOfScope, NotRememberable::GuardNeedsPerson),
        (ReasonCode::WithinDial, NotRememberable::GuardNeedsPerson),
        (ReasonCode::NoLegalChoice, NotRememberable::GuardNeedsPerson),
        (ReasonCode::AlwaysHuman, NotRememberable::AlwaysAsk),
        (ReasonCode::UnknownAction, NotRememberable::UnknownAction),
        // Held for an unlisted program, but no part names one: nothing to pin.
        (ReasonCode::ActionMissing, NotRememberable::ActionMissing),
    ] {
        assert_eq!(
            escalation_is_rememberable(reason, &req),
            Err(why),
            "{reason:?}"
        );
    }
    let mut read_only = shell();
    read_only.action.primary = read_only
        .action
        .primary
        .clone()
        .with_out_of_scope(true)
        .with_read_only_turn(true);
    assert_eq!(
        escalation_is_rememberable(ReasonCode::OutOfScope, &read_only),
        Ok(())
    );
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

/// F4 (review of #581): the key holds the action but not its level. A decision made when the
/// action sat at 85 still answers it after a release or a resolver puts it at 95; there is no
/// level in the stored row to compare either.
#[test]
fn review581_an_action_whose_level_rose_has_another_key() {
    let mut risen = shell();
    risen.action.primary.level = Some(95);
    for p in &mut risen.action.parts {
        p.level = 95;
    }
    assert_ne!(ok(&risen).key, ok(&shell()).key);
}

/// Each level is in the key on its own: a tool's action (no parts) and one shell part.
#[test]
fn the_action_level_and_each_part_level_are_in_the_key() {
    let edit = |level| {
        request(
            ActionEntry::known("fs.write.ci", "Change CI", level),
            Vec::new(),
        )
    };
    assert_ne!(ok(&edit(85)).key, ok(&edit(95)).key);
    let mut part_rose = shell();
    part_rose.action.parts[1].level = 30;
    assert_ne!(ok(&part_rose).key, ok(&shell()).key);
}

/// Review of #1100 (supervisor's rule 1): the person's answer for a program the command map
/// does not list is remembered for that command as written, never for the program. `acme-cloud
/// status` and `acme-cloud push` share a shape (`acme-cloud <1 arg>`), but not a key; the same
/// words keep theirs, and the shape shown holds no value.
#[test]
fn an_unlisted_programs_answer_is_kept_for_its_words_only() {
    // One part per command, as the engine writes it: its text as written, its words split.
    let part_of = |text: &str| {
        let words: Vec<&str> = text.split_whitespace().skip(1).collect();
        let options: Vec<&str> = words
            .iter()
            .copied()
            .filter(|w| w.starts_with('-'))
            .collect();
        let mut p = part("acme-cloud", None, &options, &[], "shell.run");
        p.reason = crate::matrix::ACTION_MISSING.into();
        p.arg_kinds = words
            .iter()
            .map(|w| {
                if w.starts_with('-') {
                    "option"
                } else {
                    "positional"
                }
            })
            .map(str::to_owned)
            .collect();
        p.positionals = words
            .iter()
            .filter(|w| !w.starts_with('-'))
            .map(|w| (*w).to_owned())
            .collect();
        p.text = Some(text.to_owned());
        p
    };
    let held = |parts: Vec<PartDecision>| {
        let mut req = request(ActionEntry::known("shell.run", "Run a command", 85), parts);
        req.action.primary = req
            .action
            .primary
            .clone()
            .with_force_human(true, Some(DecisionReason::new(ReasonCode::ActionMissing)));
        req
    };
    let unlisted = |text: &str| held(vec![part_of(text)]);
    let status = unlisted("acme-cloud status");
    assert_eq!(rules_reason(&status), ReasonCode::ActionMissing);
    let key = ok(&status);
    assert_eq!(key, ok(&unlisted("acme-cloud status")));
    assert_ne!(key.key, ok(&unlisted("acme-cloud push")).key);
    assert_ne!(key.key, ok(&unlisted("acme-cloud status --all")).key);
    assert_eq!(key.shape, "acme-cloud <1 arg>");
    // Every word and value, in order: pairs that share a shape and the same words.
    for (a, b) in [
        (
            "acme-cloud sync --from staging --to prod",
            "acme-cloud sync --from prod --to staging",
        ),
        (
            "acme-cloud sync --from staging --to prod",
            "acme-cloud sync --to prod --from staging",
        ),
        ("acme-cloud rollback -1", "acme-cloud rollback -9"),
        (
            "acme-cloud deploy --env=staging",
            "acme-cloud deploy --env=prod",
        ),
        ("acme-cloud scale web 2", "acme-cloud scale web 20"),
    ] {
        assert_ne!(ok(&unlisted(a)).key, ok(&unlisted(b)).key, "{a} / {b}");
    }
    // The folder it runs in is its own key.
    let req = unlisted("acme-cloud status");
    let top = shape_key(&req, CwdClass::Run, "").unwrap();
    let sub = shape_key(&req, CwdClass::Run, "services/api").unwrap();
    assert_ne!(top.key, sub.key);
    // A pipe, a joined command, a redirect or a substitution is never remembered: what it
    // acts on comes from outside its words (`echo staging | …` and `echo prod | …`, `< a.sql`
    // and `< b.sql`).
    let mut echo = part("echo", None, &[], &["positional"], "fs.read");
    echo.text = Some("echo prod".into());
    let piped = held(vec![echo, part_of("acme-cloud apply -")]);
    assert_eq!(refused_because(&piped), NotRememberable::UnlistedCompound);
    for text in [
        "acme-cloud apply < a.sql",
        "acme-cloud apply < b.sql",
        "acme-cloud apply > out.txt",
        "acme-cloud apply 2>&1",
        "acme-cloud apply `cat env`",
        "acme-cloud apply (x)",
        "acme-cloud apply a; ls",
        "acme-cloud apply a\nls",
    ] {
        assert_eq!(
            refused_because(&unlisted(text)),
            NotRememberable::UnlistedCompound,
            "{text}"
        );
    }
    // No text to pin: never remembered.
    let mut blank = unlisted("acme-cloud status");
    blank.action.parts[0].text = None;
    assert_eq!(refused_because(&blank), NotRememberable::UnlistedCompound);
    // Held for an unlisted program, with no part that names one: nothing to pin.
    let mut bare = unlisted("acme-cloud status");
    bare.action.parts[0].reason = "rule".into();
    assert_eq!(refused_because(&bare), NotRememberable::ActionMissing);
}
