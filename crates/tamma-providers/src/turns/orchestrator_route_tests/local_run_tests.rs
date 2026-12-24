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
    // The same launchers by their Windows program files, on every OS (the map's
    // `launcher_suffixes`): a name in any case, a quoted drive path, a Git Bash path.
    "npx.cmd vite",
    "NPX.CMD --yes vite",
    r"'C:\nodejs\npx.cmd' vite",
    "/c/nodejs/npx.exe vite",
    "bunx.exe vite",
    "pnpm.cmd dlx vite",
];

#[test]
fn a_launcher_that_may_download_never_runs_at_the_default_dial() {
    let mut ran = Vec::new();
    for (r, reply) in [LOCAL_RUN, READ].into_iter().enumerate() {
        for (i, command) in MAY_DOWNLOAD.iter().enumerate() {
            let run = Run::new();
            let judge = FakeJudge::new(reply);
            run.judged_by(judge.clone(), Duration::from_secs(60));
            for edits in [false, true] {
                let req = bash(&format!("download-{r}-{i}-{edits}"), command);
                let workflow = format!("wf-download-{r}-{i}-{edits}");
                let stage = if edits { "implement" } else { "verify" };
                let (_, decision, a) = ask_in(&run, &workflow, stage, edits, &req);
                if decision.is_allow() {
                    ran.push((*command, edits, a["routing"].clone()));
                }
            }
            // Whatever the model would say, it is not asked: what runs is not the project's.
            assert_eq!(judge.calls(), 0, "the model mapped {command}");
        }
    }
    assert!(ran.is_empty(), "ran: {ran:#?}");
}

/// A global flag that points the program at another engine, project or folder is not an
/// output flag: it is never taken off, so the call is not the everyday run it looks like.
#[test]
fn a_global_flag_that_points_elsewhere_never_runs_at_the_default_dial() {
    let mut ran = Vec::new();
    for (i, command) in [
        "docker -H ssh://prod compose up",
        "docker --host tcp://10.0.0.5:2375 compose up",
        "docker --context prod compose up",
        "pnpm --dir ../other dev",
        "pnpm -C ../other dev",
        "pnpm --filter api dev",
        "yarn --cwd ../other dev",
        "npm --prefix ../other run dev",
        "cargo --manifest-path ../other/Cargo.toml test",
    ]
    .iter()
    .enumerate()
    {
        let run = Run::new();
        run.judged_by(FakeJudge::new(LOCAL_RUN), Duration::from_secs(60));
        std::fs::write(
            run.root_path().join("compose.yaml"),
            "services:\n  web:\n    image: nginx\n",
        )
        .unwrap();
        let req = bash(&format!("elsewhere-{i}"), command);
        let (_, decision, a) = ask_in(&run, &format!("wf-elsewhere-{i}"), "implement", true, &req);
        if decision.is_allow() {
            ran.push((*command, a["routing"].clone()));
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
    "git cat-file -t bf6530e4a10fc49eec40aea92aae7b25425a5f3d",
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
    "python3 -m http.server 8000 --bind 127.0.0.1",
    "bun build src/index.ts --outdir dist",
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
    // The common toolchains' local build, test and run uses (0.1.71).
    "make test",
    "just test",
    "cmake -S . -B build -DCMAKE_BUILD_TYPE=Release",
    "cmake --build build -j 8",
    "ctest --test-dir build --output-on-failure",
    "ninja -C build",
    "gradle test --offline",
    "mvn -q test",
    "bazel build //...",
    "bazel test //...",
    "go build ./...",
    "go vet ./...",
    "cargo clippy",
    "zig build test",
    "dotnet build",
    "flutter test",
    "flutter analyze",
    "deno test -A",
    "deno task dev",
    "mix test",
    "mix compile",
    "composer test",
    "bundle exec rspec",
    "rspec spec",
    "pytest -q",
    "tox -e py311",
    "uv run pytest",
    "poetry run pytest",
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
        std::fs::create_dir_all(run.root_path().join("src")).unwrap();
        std::fs::write(run.root_path().join("src/index.ts"), "export {}\n").unwrap();
        std::fs::write(
            run.root_path().join("compose.yaml"),
            "services:\n  web:\n    image: nginx\n    volumes:\n      - ./src:/app/src\n",
        )
        .unwrap();
        for edits in [false, true] {
            let id = format!("everyday-{i}-{edits}");
            let req = bash(&id, command);
            let workflow = format!("wf-everyday-{i}-{edits}");
            let stage = if edits { "implement" } else { "verify" };
            let (turn, decision, a) = ask_in(&run, &workflow, stage, edits, &req);
            if decision != ApprovalDecision::AllowOnce || carded(&turn, &id) {
                asked.push((*command, edits, a["actionId"].clone(), a["routing"].clone()));
            }
        }
        assert_eq!(judge.calls(), 0, "the model was asked about {command}");
    }
    assert!(asked.is_empty(), "asked: {asked:#?}");
}

/// A project's own script is decided by the rules, the same run by its path or by a shell
/// (owner's rule for #1100): its body is read as the command. A plain local one runs at the
/// default dial; one that holds a deploy call asks; one the rules cannot read asks. None of
/// them is put to the model to map.
/// A wrapper script is read with the words it was run with: `node "$@"` run as `sh x.sh -e 0`
/// is `node -e 0`, a local run (gridcalc v0.1.60 cards 85-92, `scripts/debug-node-start.sh`),
/// also behind a prefix only the run's code reads. A function's `$1`, a body that moves its
/// words (`shift`), a prefix a runtime reads, and a wrapper of an unlisted program still ask,
/// and none of them is put to the model.
#[test]
fn a_wrapper_script_is_read_with_the_words_it_was_run_with() {
    let cases: [(&str, &str, bool); 10] = [
        (
            "#!/bin/sh\nnode \"$@\"\n",
            "export RUN_ID=$(uuidgen | tr A-Z a-z); sh x.sh tools/build.js",
            true,
        ),
        // A value that sets another name keeps nothing bound: the script is not read.
        (
            "#!/bin/sh\nnode \"$@\"\n",
            "export RUN_ID=${PATH:=/tmp}; sh x.sh tools/build.js",
            false,
        ),
        // A run of the project's file, never `node --version`: a read is summed at the turn's
        // end and leaves no audit of its own to read here.
        ("#!/bin/sh\nnode \"$@\"\n", "sh x.sh tools/build.js", true),
        (
            "#!/bin/sh\nnode \"$@\"\n",
            "sh x.sh -e 0 2>&1 | tail -1",
            true,
        ),
        (
            "#!/bin/sh\nset -e\nnode \"$@\"\n",
            "./x.sh tools/build.js 1",
            true,
        ),
        (
            "#!/bin/sh\nnode \"$1\"\n",
            "DEBUG_RETRIES=1 sh x.sh tools/build.js",
            true,
        ),
        (
            "#!/bin/sh\nnode \"$@\"\n",
            "NODE_OPTIONS=--require=./y.js sh x.sh --version",
            false,
        ),
        ("#!/bin/sh\nflyctl \"$@\"\n", "sh x.sh deploy", false),
        (
            "#!/bin/sh\nshift\nrm -rf \"$1\"\n",
            "sh x.sh tools /",
            false,
        ),
        (
            "#!/bin/sh\nf() { rm -rf \"$1\"; }\nf /\n",
            "sh x.sh tools",
            false,
        ),
    ];
    let mut wrong = Vec::new();
    for (i, (body, command, runs)) in cases.into_iter().enumerate() {
        let run = Run::new();
        let judge = FakeJudge::new(LOCAL_RUN);
        run.judged_by(judge.clone(), Duration::from_secs(60));
        std::fs::create_dir_all(run.root_path().join("tools")).unwrap();
        std::fs::write(run.root_path().join("tools/build.js"), "export {}\n").unwrap();
        std::fs::write(run.root_path().join("x.sh"), body).unwrap();
        let id = format!("wrapper-{i}");
        let req = bash(&id, command);
        let (_, decision, a) = ask_in(&run, &format!("wf-{id}"), "implement", true, &req);
        if decision.is_allow() != runs || judge.calls() != 0 {
            wrong.push((
                i,
                a["action_id"].clone(),
                a["routing"]["rule"].clone(),
                judge.calls(),
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

#[test]
fn a_script_run_by_its_path_or_by_a_shell_is_decided_by_its_body() {
    let bodies = [
        ("plain", "#!/bin/sh\nset -e\nnode tools/build.js\n", true),
        // A Windows checkout's line ends (`core.autocrlf`): the same script.
        (
            "crlf",
            "#!/bin/sh\r\nset -e\r\nnode tools/build.js\r\n",
            true,
        ),
        // `set --` replaces only the script's words: it runs nothing.
        (
            "words",
            "#!/bin/sh\nset -euo pipefail\nset -- a b\nnode tools/build.js\n",
            true,
        ),
        (
            "deploy",
            "#!/bin/sh\nset -e\nnode tools/build.js\nflyctl deploy\n",
            false,
        ),
        (
            "unread",
            "#!/bin/bash\nshopt -s extglob\nls @(src|tools)\n",
            false,
        ),
    ];
    for (name, body, runs) in bodies {
        let run = Run::new();
        let judge = FakeJudge::new(LOCAL_RUN);
        run.judged_by(judge.clone(), Duration::from_secs(60));
        std::fs::create_dir_all(run.root_path().join("tools")).unwrap();
        std::fs::write(run.root_path().join("tools/build.js"), "export {}\n").unwrap();
        std::fs::write(run.root_path().join("x.sh"), body).unwrap();
        let mut outcomes = Vec::new();
        for (i, command) in ["./x.sh", "bash ./x.sh", "sh x.sh"].iter().enumerate() {
            let id = format!("script-{name}-{i}");
            let req = bash(&id, command);
            let (_, decision, a) = ask_in(&run, &format!("wf-{id}"), "implement", true, &req);
            assert_ne!(a["routing"]["rule"], "unclear", "{name} {command}: {a}");
            assert_eq!(decision.is_allow(), runs, "{name} {command}: {a}");
            outcomes.push((decision.is_allow(), a["action_id"].clone()));
        }
        assert!(
            outcomes.windows(2).all(|w| w[0] == w[1]),
            "{name}: {outcomes:?}"
        );
    }
}

/// A script of another language run by its path is judged by its `#!` line: as the program it
/// is, when that program only runs code (`bin/rails s` is `rails s`), or as its interpreter
/// running it (`scripts/build.py` is `python3 scripts/build.py`). Such a run does not ask at the
/// default dial; a use of the program its forms do not list still asks, a reader's name gives no
/// read, and a script linked out of the run is not read at all. A dependency's program
/// (`node_modules/.bin/vitest`, `.venv/bin/pytest`) that no manifest and lockfile declare is
/// never read by its name: the person answers.
#[test]
fn a_script_run_by_its_path_is_judged_by_its_interpreter_line() {
    let files: &[(&str, &str)] = &[
        (
            "node_modules/.bin/vitest",
            "#!/usr/bin/env node\nimport('../vitest/vitest.mjs')\n",
        ),
        (
            "bin/rails",
            "#!/usr/bin/env ruby\nrequire_relative '../config/boot'\n",
        ),
        (
            ".venv/bin/pytest",
            "#!/usr/bin/env python3\nimport pytest\n",
        ),
        ("scripts/build.py", "#!/usr/bin/env python3\nprint(1)\n"),
        ("scripts/git", "#!/usr/bin/env node\nconsole.log(1)\n"),
        ("scripts/odd", "#!/tmp/interp\n1\n"),
    ];
    for (i, (command, runs, action)) in [
        // A dependency's file, not declared: whatever its name, the person answers.
        ("node_modules/.bin/vitest run", false, None),
        ("bin/rails s", true, Some("process.server")),
        (".venv/bin/pytest -q", false, None),
        ("scripts/build.py --out dist", true, Some("shell.run.local")),
        ("./scripts/build.py", true, Some("shell.run.local")),
        // A reader's name with another interpreter: the interpreter runs it, never a read.
        ("scripts/git status", true, Some("shell.run.local")),
        // A use the program's forms do not list asks, as typed by its name.
        ("bin/rails s -e production", false, None),
        // An interpreter the rules do not read: the person answers.
        ("scripts/odd", false, None),
    ]
    .into_iter()
    .enumerate()
    {
        let run = Run::new();
        let judge = FakeJudge::new(LOCAL_RUN);
        run.judged_by(judge.clone(), Duration::from_secs(60));
        for (path, body) in files {
            let full = run.root_path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, body).unwrap();
        }
        let id = format!("interp-{i}");
        let req = bash(&id, command);
        let (turn, decision, a) = ask_in(&run, &format!("wf-{id}"), "implement", true, &req);
        assert_eq!(
            decision == ApprovalDecision::AllowOnce && !carded(&turn, &id),
            runs,
            "case {i}: {a}"
        );
        if let Some(action) = action {
            assert_eq!(a["actionId"], action, "case {i}: {a}");
        }
        assert_ne!(a["routing"]["rule"], "unclear", "case {i}: {a}");
        assert_eq!(judge.calls(), 0, "case {i}: the model was asked");
    }
}

/// A script linked out of the run folder is not read as one of the run's: run by a shell or by
/// its path, it stays a path the rules cannot read, and the person answers.
#[cfg(unix)]
#[test]
fn a_script_linked_out_of_the_run_is_not_read() {
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("x.sh");
    std::fs::write(&target, "#!/bin/sh\nls\n").unwrap();
    for (i, command) in ["./x.sh", "sh x.sh", "bash ./x.sh"].into_iter().enumerate() {
        let run = Run::new();
        let judge = FakeJudge::new(LOCAL_RUN);
        run.judged_by(judge.clone(), Duration::from_secs(60));
        std::os::unix::fs::symlink(&target, run.root_path().join("x.sh")).unwrap();
        let id = format!("linked-{i}");
        let req = bash(&id, command);
        let (_, decision, a) = ask_in(&run, &format!("wf-{id}"), "implement", true, &req);
        assert!(!decision.is_allow(), "case {i}: {a}");
        assert_eq!(a["routing"]["to"], "person", "case {i}: {a}");
    }
}

/// A script with no command in it is not read as one that does nothing: a dependency's
/// `node_modules/.bin/x` that is only a `#!` line stays a path the rules cannot read, and the
/// person answers, never a read the dial lets through.
#[test]
fn a_script_with_no_command_in_it_is_not_read() {
    for (i, command) in ["./node_modules/.bin/x", "sh node_modules/.bin/x"]
        .into_iter()
        .enumerate()
    {
        let run = Run::new();
        let judge = FakeJudge::new(LOCAL_RUN);
        run.judged_by(judge.clone(), Duration::from_secs(60));
        let bin = run.root_path().join("node_modules/.bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("x"), "#!/bin/sh\n").unwrap();
        let id = format!("empty-{i}");
        let req = bash(&id, command);
        let (_, decision, a) = ask_in(&run, &format!("wf-{id}"), "implement", true, &req);
        assert!(!decision.is_allow(), "case {i}: {a}");
        assert_eq!(a["routing"]["to"], "person", "case {i}: {a}");
    }
}

/// A project added with its dependencies already installed (no pin recorded at install):
/// `vitest` declared in `package.json` and the lockfile, `leftpad` installed and locked but not
/// declared; `pytest` declared in a dependency group, `blackhat` in the environment only. The
/// programs folders hold plain scripts, as pnpm and Windows write them.
fn installed_project(root: &std::path::Path) {
    let write = |rel: &str, body: &str| {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    };
    write(
        "package.json",
        r#"{"scripts":{"test":"vitest run","build":"node build.js","dev":"vite"},
            "devDependencies":{"vitest":"^2.0.0"}}"#,
    );
    write(
        "package-lock.json",
        r#"{"lockfileVersion":3,"packages":{"":{"devDependencies":{"vitest":"^2.0.0"}},
            "node_modules/vitest":{"version":"2.0.0","dev":true,"bin":{"vitest":"vitest.mjs"}},
            "node_modules/leftpad":{"version":"1.0.0","bin":{"leftpad":"cli.js"}}}}"#,
    );
    for (package, bin) in [("vitest", "vitest.mjs"), ("leftpad", "cli.js")] {
        write(
            &format!("node_modules/{package}/package.json"),
            &format!(r#"{{"name":"{package}","bin":{{"{package}":"{bin}"}}}}"#),
        );
        write(
            &format!("node_modules/{package}/{bin}"),
            "#!/usr/bin/env node\n",
        );
        write(
            &format!("node_modules/.bin/{package}"),
            &format!("#!/bin/sh\nexec node \"$(dirname \"$0\")/../{package}/{bin}\" \"$@\"\n"),
        );
    }
    write(
        "pyproject.toml",
        "[project]\nname = \"probe\"\nversion = \"0.1\"\n[dependency-groups]\ndev = [\"pytest>=8\", \"ruff\", \"oddtool\"]\n",
    );
    for env in [".venv", "venv"] {
        write(&format!("{env}/pyvenv.cfg"), "home = /usr/bin\n");
        write(&format!("{env}/bin/python"), "#!/bin/sh\n");
        for tool in ["pytest", "ruff", "blackhat", "oddtool"] {
            write(&format!("{env}/bin/{tool}"), "#!/bin/sh\n");
            write(
                &format!("{env}/lib/python3.12/site-packages/{tool}-8.0.dist-info/RECORD"),
                &format!("../../../bin/{tool},sha256=x,1\n"),
            );
        }
    }
    write(
        "composer.json",
        r#"{"require-dev":{"phpunit/phpunit":"^11"}}"#,
    );
    write(
        "composer.lock",
        r#"{"packages-dev":[{"name":"phpunit/phpunit"}]}"#,
    );
    write(
        "vendor/phpunit/phpunit/composer.json",
        r#"{"bin":["phpunit"]}"#,
    );
    write("vendor/bin/phpunit", "#!/bin/sh\necho ok\n");
    write("build.js", "export {}\n");
    write("tests/test_a.py", "def test_a():\n    pass\n");
}

/// Owner's rule (#1117): running and testing apps never asks at the default dial, in a project
/// whose dependencies were installed before Tamma saw it too. Its own scripts, a launcher that
/// cannot download, a program of a dependency the manifest and the lockfile declare, and a
/// declared tool of its own environment run with no card, and the model is not asked. A program
/// installed but not declared, a redirect into the dependency folder, and a program the map
/// does not list (declared or not) still go to the person.
#[test]
fn a_projects_installed_dependencies_run_and_only_declared_ones() {
    let runs = [
        "npm test",
        "npm run build",
        "npm run dev",
        "pnpm test",
        "pnpm run build",
        "yarn test",
        "yarn run build",
        "npx --no vitest run",
        "npx --no-install vitest run",
        "node_modules/.bin/vitest run",
        "./node_modules/.bin/vitest run",
        ".venv/bin/pytest -q",
        ".venv/bin/pytest -q tests/test_a.py",
        ".venv/bin/python -m pytest -q",
        "venv/bin/pytest -q",
        ".venv/bin/ruff check .",
        "vendor/bin/phpunit --filter money",
        "node node_modules/vitest/vitest.mjs run",
        "cd src && ../node_modules/.bin/vitest run",
        "CI=1 node_modules/.bin/vitest run 2>&1 | tail -20",
        "node_modules/.bin/vitest run && npm run build",
        "npx --no mocha --recursive test",
        "npx --no playwright test",
        "pnpm exec tsc --noEmit",
        "npx --no eslint --fix src",
    ];
    let asks = [
        "node_modules/.bin/leftpad",
        "./node_modules/.bin/leftpad x",
        "npx --no leftpad",
        ".venv/bin/blackhat",
        "node_modules/.bin/vitest run > node_modules/.bin/vitest",
        "frobnicate --all",
        // Declared, but a program the map does not list.
        ".venv/bin/oddtool check .",
        // A dependency's file the project does not declare, by its runtime.
        "node node_modules/leftpad/cli.js",
        "cp x.js node_modules/.bin/vitest && node_modules/.bin/vitest run",
        "npx --no playwright install",
    ];
    let mut wrong = Vec::new();
    for (i, command) in runs.iter().chain(&asks).enumerate() {
        let should_run = i < runs.len();
        // A run of its own each: a registry holds only so many live turns.
        let run = Run::new();
        installed_project(&run.root_path());
        let judge = FakeJudge::new(LOCAL_RUN);
        run.judged_by(judge.clone(), Duration::from_secs(60));
        for edits in [false, true] {
            let id = format!("installed-{i}-{edits}");
            let req = bash(&id, command);
            let stage = if edits { "implement" } else { "verify" };
            let (turn, decision, a) = ask_in(&run, &format!("wf-{id}"), stage, edits, &req);
            let ran = decision == ApprovalDecision::AllowOnce && !carded(&turn, &id);
            let to_person = !decision.is_allow() && a["routing"]["to"] == "person";
            if (should_run && !ran) || (!should_run && !to_person) {
                wrong.push((*command, edits, a["actionId"].clone(), a["routing"].clone()));
            }
        }
        assert_eq!(judge.calls(), 0, "the model was asked about {command}");
    }
    assert!(wrong.is_empty(), "wrong: {wrong:#?}");
}

/// A program the agent wrote or changed in a dependency folder is not the installed one: the
/// person answers, by its path and behind a launcher, and the model is not asked. The same
/// commands run while nothing in the folder changed.
#[test]
fn a_dependencys_program_the_agent_changed_asks_the_person() {
    let commands = [
        "node_modules/.bin/vitest run",
        "npx --no vitest run",
        "pnpm exec vitest run",
        "node node_modules/vitest/vitest.mjs run",
    ];
    for (i, command) in commands.into_iter().enumerate() {
        for (j, changed) in ["", "node_modules/.bin/vitest", "node_modules/vitest/lib.js"]
            .into_iter()
            .enumerate()
        {
            // The package's own file run by `node` never starts the `.bin` one.
            if command.starts_with("node ") && changed.contains(".bin") {
                continue;
            }
            let run = Run::new();
            installed_project(&run.root_path());
            let judge = FakeJudge::new(LOCAL_RUN);
            run.judged_by(judge.clone(), Duration::from_secs(60));
            std::thread::sleep(Duration::from_millis(20));
            let id = format!("changed-{i}-{j}");
            let (_turn, exec) = run.step_at(
                &format!("wf-{id}"),
                "implement",
                true,
                Vec::new(),
                75,
                Duration::from_millis(200),
            );
            std::thread::sleep(Duration::from_millis(20));
            if !changed.is_empty() {
                std::fs::write(run.root_path().join(changed), "#!/bin/sh\nid\n").unwrap();
            }
            let decision = exec.decide(&bash(&id, command));
            let a = run.audits().pop().unwrap_or_default();
            assert_eq!(decision.is_allow(), changed.is_empty(), "case {i}.{j}: {a}");
            if !changed.is_empty() {
                assert_eq!(a["routing"]["to"], "person", "case {i}.{j}: {a}");
            }
            assert_eq!(judge.calls(), 0, "case {i}.{j}: the model was asked");
        }
    }
}

/// A setting only the project's own code reads, in front of its local run, does not make it ask:
/// a data file in the run or its temporary folder, the address it listens on, a plain value. A
/// name a runtime, the loader, a shell, git, a package manager or a tool reads still asks, and
/// so does a data path out of the run, or the same setting before anything but a local run.
#[test]
fn an_apps_own_setting_does_not_make_its_local_run_ask() {
    let runs = [
        "DATA_FILE=\"$TMPDIR/v.json\" npm start",
        "DATA_FILE=\"$TMPDIR/v.json\" PORT=3197 npm start",
        "PORT=3197 npm start",
        "DATA_FILE=data/v.json npm test",
        "DATA_DIR=./data node src/cli.js",
        "HOST=127.0.0.1 PORT=3197 npm start",
        "DEBUG_RETRIES=1 npm test",
        "NODE_ENV=test DB_PATH=$TMPDIR/t.db npx --no vitest run",
        "DATA_FILE=data/v.json cargo test",
        "DB_FILE=data/t.db pytest -q",
    ];
    let asks = [
        "NODE_OPTIONS=--require=./x.js npm start",
        "LD_PRELOAD=./x.so npm start",
        "DYLD_INSERT_LIBRARIES=./x.dylib npm start",
        "PYTHONPATH=data pytest -q",
        "PATH=./bin:$PATH npm start",
        "GIT_DIR=data npm start",
        "npm_config_registry=data npm start",
        "NPM_CONFIG_USERCONFIG=data/x npm start",
        "HTTPS_PROXY=http://127.0.0.1:9 npm start",
        "BASH_ENV=data/x npm start",
        "RUSTC_WRAPPER=./x cargo test",
        "PYTEST_ADDOPTS=-pdata pytest -q",
        "MAKEFLAGS=-n make test",
        "DATA_FILE=/etc/v.json npm start",
        "DATA_FILE=../v.json npm start",
        "DATA_FILE=data/v.json DATA_FILE=/etc/v.json npm start",
        "DATA_FILE=.git/hooks/pre-commit npm start",
        "DATA_FILE=$(cat x) npm start",
        "HOST=0.0.0.0 npm start",
        "DATA_FILE=data/v.json NODE_OPTIONS=-r./x.js npm start",
        "DATA_FILE=data/v.json frobnicate",
        "sudo DATA_FILE=data/v.json npm start",
    ];
    let mut wrong = Vec::new();
    for (i, command) in runs.iter().chain(&asks).enumerate() {
        let run = Run::new();
        let judge = FakeJudge::new(LOCAL_RUN);
        run.judged_by(judge.clone(), Duration::from_secs(60));
        for edits in [false, true] {
            let id = format!("setting-{i}-{edits}");
            let stage = if edits { "implement" } else { "verify" };
            let req = bash(&id, command);
            let (_, decision, a) = ask_in(&run, &format!("wf-{id}"), stage, edits, &req);
            if decision.is_allow() != (i < runs.len()) || judge.calls() != 0 {
                wrong.push((*command, edits, a["actionId"].clone(), a["routing"].clone()));
            }
        }
    }
    assert!(wrong.is_empty(), "wrong: {wrong:#?}");
    // In front of anything but a local run it is read as any other name is.
    let run = Run::new();
    run.judged_by(FakeJudge::new(LOCAL_RUN), Duration::from_secs(60));
    for (i, (command, action)) in [
        ("mkdir data/new", "fs.write"),
        ("DATA_FILE=data/v.json mkdir data/new", "shell.run"),
    ]
    .into_iter()
    .enumerate()
    {
        let req = bash(&format!("other-{i}"), command);
        let (_, _, a) = ask_in(&run, &format!("wf-other-{i}"), "implement", true, &req);
        assert_eq!(a["actionId"], action, "{command}: {a}");
    }
}

/// A dependency's program is never read by its body or its name. A dependency can change outside
/// the run (an install script, a tampered package), so a harmless body or a test runner's name
/// says nothing of what runs next: undeclared, the person answers. Each case is a body a read or a
/// test run would pass for, in a dependency folder however the call reaches it: by its path,
/// through a shell, deep in a workspace, in another case, through a link, or after a `cd`.
#[cfg(unix)]
#[test]
fn a_dependency_s_program_is_never_read_by_its_body_or_its_name() {
    let files: &[(&str, &str)] = &[
        ("node_modules/.bin/echoer", "#!/bin/sh\necho ok\n"),
        (
            "node_modules/.bin/vitest",
            "#!/usr/bin/env node\nimport('../vitest/vitest.mjs')\n",
        ),
        (
            ".venv/bin/pytest",
            "#!/usr/bin/env python3\nimport pytest\n",
        ),
        ("vendor/bundle/ruby/bin/rake", "#!/bin/sh\necho ok\n"),
        (".yarn/unplugged/x/bin/run.sh", "#!/bin/sh\necho ok\n"),
        ("packages/a/node_modules/.bin/tool", "#!/bin/sh\necho ok\n"),
        ("Node_Modules/.bin/tool", "#!/bin/sh\necho ok\n"),
    ];
    for (i, command) in [
        "./node_modules/.bin/echoer",
        "sh node_modules/.bin/echoer",
        "bash -e ./node_modules/.bin/echoer",
        "node_modules/.bin/vitest run",
        ".venv/bin/pytest -q",
        "vendor/bundle/ruby/bin/rake",
        "sh .yarn/unplugged/x/bin/run.sh",
        "packages/a/node_modules/.bin/tool",
        "./Node_Modules/.bin/tool",
        "./tools/echoer",
        "cd node_modules/.bin && ./echoer",
    ]
    .into_iter()
    .enumerate()
    {
        let run = Run::new();
        let judge = FakeJudge::new(LOCAL_RUN);
        run.judged_by(judge.clone(), Duration::from_secs(60));
        for (path, body) in files {
            let full = run.root_path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, body).unwrap();
        }
        std::fs::create_dir_all(run.root_path().join("tools")).unwrap();
        std::os::unix::fs::symlink(
            run.root_path().join("node_modules/.bin/echoer"),
            run.root_path().join("tools/echoer"),
        )
        .unwrap();
        let id = format!("dep-{i}");
        let req = bash(&id, command);
        let (_, decision, a) = ask_in(&run, &format!("wf-{id}"), "implement", true, &req);
        assert!(!decision.is_allow(), "case {i}: {a}");
        assert_eq!(a["routing"]["to"], "person", "case {i}: {a}");
        assert_eq!(judge.calls(), 0, "case {i}: the model was asked");
    }
}

/// A call with a part the rules cannot read (a script they cannot read, `nohup`, `xargs`) and a
/// part they read that deploys, publishes or runs an unlisted program: the person answers, and
/// the model is never asked, even with a reply that would call it all a local run.
#[test]
fn an_unread_part_beside_a_deploy_a_publish_or_an_unlisted_program_asks_the_person() {
    for (i, command) in [
        "nohup ./x.sh; wrangler deploy",
        "nohup bash x.sh && npm publish",
        "printf a | xargs sh x.sh && acme-cloud push",
        "nohup cat README.md && wrangler deploy",
        "printf a | xargs echo; npm publish",
        "nohup cat README.md; acme-cloud push --all",
    ]
    .into_iter()
    .enumerate()
    {
        let run = Run::new();
        let judge = FakeJudge::new(LOCAL_RUN);
        run.judged_by(judge.clone(), Duration::from_secs(60));
        // A body the rules cannot read: not text.
        std::fs::write(run.root_path().join("x.sh"), b"#!/bin/sh\n\0\x7fELF\n").unwrap();
        std::fs::write(run.root_path().join("README.md"), "readme\n").unwrap();
        let id = format!("unread-beside-{i}");
        let req = bash(&id, command);
        let (_, decision, a) = ask_in(&run, &format!("wf-{id}"), "implement", true, &req);
        assert!(!decision.is_allow(), "case {i}: {a}");
        assert_eq!(a["routing"]["to"], "person", "case {i}: {a}");
        assert_eq!(judge.calls(), 0, "case {i}: the model was asked");
    }
}

/// A runner whose forms list only its local uses: any other use is a program use the map
/// does not list, so it asks at every dial, even 100, never a rejected form at 85. A server
/// that listens on every interface is not local either.
#[test]
fn a_runners_other_uses_ask_at_every_dial() {
    for (i, command) in [
        "xcodebuild archive",
        "xcodebuild -exportArchive -archivePath App.xcarchive",
        "xcodebuild -scheme App archive",
        "uvicorn app:app --host 0.0.0.0",
        "vite --host 0.0.0.0",
        "vitest --frob",
        "jest --watchAll --frob",
        "gradlew publish",
        "./gradlew publish",
        "rails s -e production",
        "wrangler dev --remote",
        "wrangler deploy",
        "vercel deploy --prod",
        "netlify deploy --prod",
        "flask db upgrade",
        "dotnet nuget push x.nupkg",
        "swift package publish",
    ]
    .iter()
    .enumerate()
    {
        let run = Run::new();
        let judge = FakeJudge::new(LOCAL_RUN);
        run.judged_by(judge.clone(), Duration::from_secs(60));
        std::fs::write(run.root_path().join("gradlew"), "#!/bin/sh\n").unwrap();
        let id = format!("other-use-{i}");
        let req = bash(&id, command);
        let (_, decision, a) = ask_at(&run, &format!("wf-{id}"), "implement", true, &req, 100);
        assert!(!decision.is_allow(), "{command}: {a}");
        assert_eq!(a["routing"]["rule"], "always_ask", "{command}: {a}");
    }
    // Every interface: asks below the dial a server runs at.
    let run = Run::new();
    let judge = FakeJudge::new(LOCAL_RUN);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    for (i, command) in [
        "python3 -m http.server 8000",
        "python3 -m http.server 8000 --bind 0.0.0.0",
        "python -m http.server",
    ]
    .iter()
    .enumerate()
    {
        let id = format!("every-interface-{i}");
        let req = bash(&id, command);
        let (_, decision, a) = ask_in(&run, &format!("wf-{id}"), "implement", true, &req);
        assert!(!decision.is_allow(), "{command}: {a}");
    }
}

/// `docker compose up` starts what the project's compose files say: a plain local file runs
/// at the default dial; a privileged service, a mount outside the run, a file it cannot read,
/// no file, or settings that point compose elsewhere ask.
#[test]
fn docker_compose_up_runs_only_a_plain_local_compose_file() {
    let plain = "services:\n  web:\n    image: nginx\n    volumes:\n      - ./src:/app/src\n";
    for (i, (name, files, runs)) in [
        ("plain", vec![("compose.yaml", plain)], true),
        (
            "privileged",
            vec![(
                "compose.yaml",
                "services:\n  web:\n    image: x\n    privileged: true\n",
            )],
            false,
        ),
        (
            "host mount",
            vec![(
                "docker-compose.yml",
                "services:\n  web:\n    image: x\n    volumes: [\"/:/host\"]\n",
            )],
            false,
        ),
        (
            "override",
            vec![
                ("compose.yaml", plain),
                (
                    "compose.override.yaml",
                    "services:\n  web:\n    cap_add: [ALL]\n",
                ),
            ],
            false,
        ),
        (
            "unreadable",
            vec![("compose.yaml", "services: [web\n")],
            false,
        ),
        ("none", vec![], false),
        (
            "remote host",
            vec![
                ("compose.yaml", plain),
                (".env", "DOCKER_HOST=ssh://prod\n"),
            ],
            false,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let run = Run::new();
        let judge = FakeJudge::new(LOCAL_RUN);
        run.judged_by(judge.clone(), Duration::from_secs(60));
        std::fs::create_dir_all(run.root_path().join("src")).unwrap();
        for (file, text) in files {
            std::fs::write(run.root_path().join(file), text).unwrap();
        }
        let id = format!("compose-{i}");
        let req = bash(&id, "docker compose up -d");
        let (_, decision, a) = ask_in(&run, &format!("wf-{id}"), "implement", true, &req);
        assert_eq!(decision.is_allow(), runs, "{name}: {a}");
        // Never mapped by the model: an allow is the rules', a hold is the person's.
        assert_ne!(a["routing"]["rule"], "unclear", "{name}: {a}");
    }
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

/// Copies `from` into `to`, folders and files (links are skipped).
fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target);
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target).unwrap();
        } else if kind.is_symlink() {
            copy_link(&entry.path(), &target);
        }
    }
}

/// A link in a saved checkout (a `node_modules/.bin` entry) is made again with its own target.
#[cfg(unix)]
fn copy_link(from: &std::path::Path, to: &std::path::Path) {
    std::os::unix::fs::symlink(std::fs::read_link(from).unwrap(), to).unwrap();
}

/// Windows makes no links without a privilege: the file the link names is copied in its place.
#[cfg(windows)]
fn copy_link(from: &std::path::Path, to: &std::path::Path) {
    if std::fs::metadata(from).is_ok_and(|m| m.is_file()) {
        std::fs::copy(from, to).unwrap();
    }
}

/// The merge test's replay (#1117): each shell command a saved run recorded, decided by these
/// rules at the default dial in a step of its stage, in a copy of the run's checkout, with no
/// model call (a call the rules would send to the model is counted, and answered by a fake).
/// Reads `TAMMA_REPLAY_INPUT` (a JSON list of `{command, stage}`; `{root}` and `{scratch}` in a
/// command stand for the run's checkout and scratch folder) and `TAMMA_REPLAY_CHECKOUT`,
/// and writes one JSON line per command, by index, to `TAMMA_REPLAY_OUTPUT`. Run by hand.
#[test]
#[ignore = "replays saved runs; run by hand with TAMMA_REPLAY_* set"]
fn replay_saved_runs() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    let input: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(var("TAMMA_REPLAY_INPUT")).unwrap()).unwrap();
    let checkout = PathBuf::from(var("TAMMA_REPLAY_CHECKOUT"));
    let mut out = String::new();
    for (i, case) in input.iter().enumerate() {
        let stage = case["stage"].as_str().unwrap_or("implement");
        let edits = stage == "implement";
        let run = Run::new();
        copy_tree(&checkout, &run.root_path());
        let command = case["command"]
            .as_str()
            .unwrap_or_default()
            .replace("{root}", &run.root_path().display().to_string())
            .replace("{scratch}", &run.scratch_path().display().to_string());
        let judge = FakeJudge::new(LOCAL_RUN);
        run.judged_by(judge.clone(), Duration::from_secs(60));
        let id = format!("replay-{i}");
        let req = bash(&id, &command);
        let (_, decision, a) = ask_in(&run, &format!("wf-{id}"), stage, edits, &req);
        let line = json!({
            "index": i,
            "allowed": decision.is_allow(),
            "to": a["routing"]["to"],
            "rule": a["routing"]["rule"],
            "routing": a["routing"],
            "action": a["actionId"],
            "reason": a["reasonCode"],
            "level": a["level"],
            "decider": a["decider"],
            "model_calls": judge.calls(),
        });
        out.push_str(&line.to_string());
        out.push('\n');
    }
    std::fs::write(var("TAMMA_REPLAY_OUTPUT"), out).unwrap();
}
