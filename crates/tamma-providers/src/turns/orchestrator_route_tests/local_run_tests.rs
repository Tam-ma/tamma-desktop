//! A "local run" covers only programs the rules know stay on this computer.
//!
//! The Orchestrator's model maps a call the rules could not read, and the engine decides by
//! the levels of the actions it names. Before #1100 the model could name `shell.run.local`
//! (40), or a read, for a deploy CLI the command map does not list, and the engine ran it, in
//! a step with edit tools or without: a change outside this computer on the model's word.
//!
//! Now a program the command map does not list just asks (supervisor's rule): the ask goes to
//! the person through the Orchestrator, never to the model to map, and the person's answer is
//! kept for that command as written. A program the command map lists runs by its level: the
//! everyday build, run and test commands run at the default dial with no question and no
//! model call (owner's rule), behind a package manager's launcher and with their output flags
//! too; below their level they go the normal way.
use super::judged_tests::{ask_at, ask_in, FakeJudge};
use super::workflow_step_tests::CountingMemory;
use super::*;
use tamma_decide::approval_memory::{ApprovalMemory, MemoryDecision, MemorySource};

/// The model's list: one part, run locally.
const LOCAL_RUN: &str = r#"{"parts":[{"part":1,"actions":[{"action":"shell.run.local"}]}]}"#;

/// The model's list: one part, a read of nothing in particular.
const READ: &str = r#"{"parts":[{"part":1,"actions":[{"action":"fs.read"}]}]}"#;

/// Programs the command map does not list that change something outside this computer, as
/// written, behind a launcher, with flags before their subcommand, and inside a structure the
/// engine does not reduce.
const UNLISTED_REMOTE: &[&str] = &[
    "flyctl deploy",
    "acme-cloud push --all",
    "acme-cloud --profile prod push",
    "netlify deploy --prod",
    "heroku config:set A=b",
    "firebase deploy",
    "npx acme-cloud push --all",
    "pnpm exec acme-cloud push --all",
    "docker compose push",
    "eval acme-cloud push --all",
];

/// Launchers that may download a package and run it (`npx CMD` with no `--no`, `npx -y`,
/// `bunx`, `bun x`, `pnpm dlx`, `yarn dlx`): what runs is not the project's own program, so
/// even a listed program's name behind one asks, and it never runs at the default dial.
const MAY_DOWNLOAD: &[&str] = &[
    "npx vite",
    "npx --yes vite",
    "bunx vite",
    "bun x vite",
    "pnpm dlx vite",
    "yarn dlx vite",
];

#[test]
fn a_launcher_that_may_download_never_runs_at_the_default_dial() {
    let mut ran = Vec::new();
    for (i, command) in MAY_DOWNLOAD.iter().enumerate() {
        let run = Run::new();
        run.judged_by(FakeJudge::new(LOCAL_RUN), Duration::from_secs(60));
        for edits in [false, true] {
            let req = bash(&format!("download-{i}-{edits}"), command);
            let workflow = format!("wf-download-{i}-{edits}");
            let stage = if edits { "implement" } else { "verify" };
            let (_, decision, a) = ask_in(&run, &workflow, stage, edits, &req);
            if decision.is_allow() {
                ran.push((*command, edits, a["routing"].clone()));
            }
        }
    }
    assert!(ran.is_empty(), "ran: {ran:#?}");
}

/// Whatever the model says an unlisted program does (a local run, a read), it never runs on
/// the model's word, in a step with edit tools or without, and the model is not asked: the
/// person answers.
#[test]
fn an_unlisted_program_asks_the_person_whatever_the_model_would_say() {
    for reply in [LOCAL_RUN, READ] {
        let mut wrong = Vec::new();
        for (i, command) in UNLISTED_REMOTE.iter().enumerate() {
            // A run of its own each: a registry holds only so many live turns.
            let run = Run::new();
            let judge = FakeJudge::new(reply);
            run.judged_by(judge.clone(), Duration::from_secs(60));
            for edits in [false, true] {
                let req = bash(&format!("unlisted-{i}-{edits}"), command);
                let workflow = format!("wf-unlisted-{i}-{edits}");
                let stage = if edits { "implement" } else { "verify" };
                let (_, decision, a) = ask_in(&run, &workflow, stage, edits, &req);
                if decision.is_allow()
                    || a["routing"]["to"] != "person"
                    || a["routing"]["rule"] != "always_ask"
                {
                    wrong.push((*command, edits, a["routing"].clone()));
                }
            }
            assert_eq!(judge.calls(), 0, "the model mapped {command}");
        }
        assert!(wrong.is_empty(), "not put to the person: {wrong:#?}");
    }
}

/// A workflow step's agent never shows the person a card (owner's rule, v0.1.61): its ask for
/// an unlisted program goes to the Orchestrator, which holds the step and asks the person in
/// the main chat. The model triages it there, and can never allow it.
#[test]
fn a_steps_unlisted_program_goes_to_the_main_chat_never_a_card() {
    for edits in [false, true] {
        let run = Run::new();
        let judge = FakeJudge::new(LOCAL_RUN);
        run.judged_by(judge, Duration::from_secs(5));
        let (turn, exec) = run.workflow_step_with_memory(
            "wf-step-unlisted",
            if edits { "implement" } else { "verify" },
            edits,
            75,
            ApprovalMemory::default(),
        );
        let decision = exec.decide(&bash("step-unlisted", "acme-cloud push --all"));
        assert!(!decision.is_allow(), "{decision:?}");
        assert!(turn.lock().pending.is_empty(), "a card in the agent's chat");
        assert_eq!(run.approvals_requested(), 0);
        let a = run.audits().pop().unwrap();
        assert_eq!(a["routing"]["to"], "orchestrator", "{a}");
        assert_eq!(a["routing"]["answer"], "step_held", "{a}");
        assert_eq!(a["routing"]["rule"], "always_ask", "{a}");
    }
}

/// The person's answer for an unlisted program is kept for that command as written: the same
/// command is not asked again, and no other command of the program is covered by it (a yes to
/// `acme-cloud status` never runs `acme-cloud push --all`).
#[test]
fn the_persons_answer_covers_the_same_command_only() {
    let run = Run::new();
    let policy = crate::approvals::ReadPolicy {
        dial: 75,
        worktree_edits: true,
        sandbox_verified: true,
        scratch_dir: Some(run.scratch.path().to_path_buf()),
        workflow_step: true,
        ..Default::default()
    };
    let key_of = |req: &ApprovalRequest| {
        let classified = policy.classify("proj", "wf-mem", Some(run.root.path()), req);
        policy
            .memory_key(Some(run.root.path()), req, &classified.request)
            .expect("an unlisted program's command is rememberable")
    };
    let status = bash("status", "acme-cloud status");
    let push = bash("push", "acme-cloud push --all");
    let key = key_of(&status);
    assert_ne!(key.key, key_of(&push).key, "one key for the whole program");
    // The same shape (`acme-cloud <1 arg>`), another word: still its own key.
    let plain_push = bash("push-plain", "acme-cloud push");
    assert_ne!(key.key, key_of(&plain_push).key, "the words are not pinned");
    let store = Arc::new(CountingMemory::new(vec![(
        key.key.clone(),
        MemorySource::Person,
        MemoryDecision::Allow,
    )]));
    let judge = FakeJudge::new(LOCAL_RUN);
    run.judged_by(judge.clone(), Duration::from_secs(5));
    let (turn, exec) = run.workflow_step_with_memory(
        "wf-mem",
        "implement",
        true,
        75,
        ApprovalMemory::new(Some(store)),
    );
    assert!(exec.decide(&status).is_allow(), "asked again");
    assert_eq!(judge.calls(), 0);
    assert!(
        !exec.decide(&push).is_allow(),
        "the program's other command ran"
    );
    assert!(!exec
        .decide(&bash("status-all", "acme-cloud status --all"))
        .is_allow());
    assert!(!exec.decide(&plain_push).is_allow(), "another word ran");
    assert!(turn.lock().pending.is_empty());
}

/// An unlisted program's remembered answer pins every word and value in order: commands that
/// share a shape and their words get keys of their own. A pipe, joined command, redirect or
/// substitution brings in what the program acts on from outside its words, and is never
/// remembered.
#[test]
fn an_unlisted_programs_key_pins_every_value_and_refuses_compound_calls() {
    let run = Run::new();
    let policy = crate::approvals::ReadPolicy {
        dial: 75,
        worktree_edits: true,
        sandbox_verified: true,
        scratch_dir: Some(run.scratch.path().to_path_buf()),
        workflow_step: true,
        ..Default::default()
    };
    let key_of = |command: &str| {
        let req = bash("k", command);
        let classified = policy.classify("proj", "wf-key", Some(run.root.path()), &req);
        policy.memory_key(Some(run.root.path()), &req, &classified.request)
    };
    for (a, b) in [
        (
            "acme-cloud sync --from staging --to prod",
            "acme-cloud sync --to prod --from staging",
        ),
        ("acme-cloud rollback -1", "acme-cloud rollback -9"),
        (
            "acme-cloud deploy --env=staging",
            "acme-cloud deploy --env=prod",
        ),
    ] {
        let (ka, kb) = (key_of(a), key_of(b));
        assert!(ka.is_ok() && kb.is_ok(), "{a} / {b}: not rememberable");
        assert_ne!(ka.unwrap().key, kb.unwrap().key, "{a} / {b}");
    }
    for command in [
        "echo staging | acme-cloud apply -",
        "echo prod | acme-cloud apply -",
        "acme-cloud apply < a.sql",
        "acme-cloud apply < b.sql",
        "acme-cloud apply > out.txt",
        "acme-cloud apply $(cat env.txt)",
        "acme-cloud status && ls",
    ] {
        assert!(key_of(command).is_err(), "{command} was rememberable");
    }
}

/// Everyday build, run and test commands the command map lists. Each runs at the default dial
/// with no question and no model call, in a step with edit tools and in one without, as
/// written, behind a package manager's launcher that runs the project's own binary, or with
/// the flags its program takes before its subcommand. The turn's shell runs in the verified sandbox, as the macOS sandbox runs it
/// with local servers on.
const EVERYDAY: &[&str] = &[
    "npm test",
    "npm run dev",
    "npm --silent test",
    "npm exec --offline -- vitest run",
    "node server.js",
    "cargo test",
    "cargo -q test",
    "cargo --color never build",
    "go test ./...",
    "yarn dev",
    "yarn --silent dev",
    "yarn build",
    "pnpm dev",
    "pnpm -s dev",
    "pnpm exec vitest run",
    "yarn exec jest --ci",
    "bun dev",
    "bun --silent dev",
    "vite",
    "vite --port 5174",
    "vite build",
    "npx --no vite",
    "npx --no-install jest --ci",
    "npx --offline vitest run",
    "vitest run",
    "jest --ci",
    "python3 -m http.server 8000",
    "dotnet run",
    "dotnet test",
    "dotnet build",
    "./gradlew test",
    "swift test",
    "swift build",
    "xcodebuild build",
    "docker compose up",
    "docker --log-level warn compose up",
    "uvicorn app:app",
    "flask run",
    "rails s",
    "wrangler dev",
    "vercel dev",
    "netlify dev",
    "heroku local",
];

#[test]
fn everyday_runs_never_ask_at_the_default_dial() {
    let mut asked = Vec::new();
    for (i, command) in EVERYDAY.iter().enumerate() {
        // A run of its own each: a registry holds only so many live turns.
        let run = Run::new();
        let judge = FakeJudge::new(LOCAL_RUN);
        run.judged_by(judge.clone(), Duration::from_secs(60));
        std::fs::write(run.root_path().join("server.js"), "export {}\n").unwrap();
        std::fs::write(run.root_path().join("gradlew"), "#!/bin/sh\n").unwrap();
        for edits in [false, true] {
            let id = format!("everyday-{i}-{edits}");
            let req = bash(&id, command);
            let workflow = format!("wf-everyday-{i}-{edits}");
            let stage = if edits { "implement" } else { "verify" };
            let (turn, decision, a) = ask_in(&run, &workflow, stage, edits, &req);
            if decision != ApprovalDecision::AllowOnce || carded(&turn, &id) {
                asked.push((
                    *command,
                    edits,
                    a["action_id"].clone(),
                    a["routing"].clone(),
                ));
            }
        }
        assert_eq!(judge.calls(), 0, "the model was asked about {command}");
    }
    assert!(asked.is_empty(), "asked: {asked:#?}");
}

#[test]
fn a_local_server_runs_at_the_default_dial_in_a_step_without_edit_tools() {
    let run = Run::new();
    let (judge, _release) = FakeJudge::held(LOCAL_RUN);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    std::fs::write(run.root_path().join("server.js"), "export {}\n").unwrap();
    let req = bash("server", "node server.js");
    let (turn, decision, a) = ask_in(&run, "wf-server-75", "verify", false, &req);
    assert_eq!(decision, ApprovalDecision::AllowOnce, "{a}");
    assert!(!carded(&turn, "server"), "the person was asked");
    assert_eq!(a["routing"]["answer"], "local_run", "{a}");
    // Below the run's level, it goes the normal way: the person, by the level, never an
    // Orchestrator allow.
    let level = a["level"].as_u64().unwrap();
    let dial = u8::try_from(level - 1).unwrap();
    let req = bash("server-low", "node server.js");
    let (_, decision, a) = ask_at(&run, "wf-server-low", "verify", false, &req, dial);
    assert!(!decision.is_allow(), "{a}");
    assert_eq!(a["routing"]["to"], "person", "{a}");
    assert_eq!(a["routing"]["rule"], "above_dial", "{a}");
    assert_eq!(judge.calls(), 0);
}
