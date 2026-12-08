//! Benchmark run v0.1.48 `roombook-move` (wf-01a24d75-86dc-7570-bc92-32ac5bc1bf15): the shell
//! commands the run asked a person about, decided through the whole approval policy at dial 75
//! (the command map's parts, the read scope and the environment floor), in the turn each one
//! ran in.
//!
//! What the store keeps of a command is its redacted line (`ACT.TOOL.STARTED` `command`: every
//! argument but a plain path is `<arg>`, a heredoc body and any `$(…)` are dropped) and the
//! audited parts (`DECISION.AUDIT.MADE` `shape.parts`, which the request's `shapeKey` hash
//! vouches for). So each input below is rebuilt, and where a rebuilt line reproduces the
//! recorded shape key exactly the test says so:
//!
//! | seq  | time (local) | stage / step            | recorded class         | shape key reproduced |
//! |------|--------------|-------------------------|------------------------|----------------------|
//! | 2417 | 23:02:39     | implement-feature green | fs.write.outside 101   | yes (`h:4b0bb924764b4bcd`, `tee` to `/tmp`) |
//! | 2557 | 23:04:12     | refactor                | shell.opaque 101       | no: parts `[git, wc, ls, sort, <grammar_rejected>, shasum]` |
//! | 2657 | 23:05:52     | refactor                | shell.opaque 101       | no: parts `[printf, sort, <grammar_rejected>, shasum, git, grep]` |
//! | 2713 | 23:06:55     | verify-change verify-7  | fs.write.outside 101   | yes (`mktemp -d "$TMPDIR/…"` then `cat > "$D/…"`) |
//! | 3766 | 23:32:22     | verify-change verify-6  | fs.write.outside 101   | yes (same, with an `echo > file` before the `cat`) |
//! | 3834 | 23:33:52     | verify-change verify-6  | governance.change 101  | no: the audit has no parts (the floor's verdict) |
//! | 3845 | 23:33:58     | verify-change verify-6  | fs.delete.outside 101  | yes (`h:0697459ef4ac48d4`, `rm -rf "$(cat <file>)"`) |
//!
//! The run's own folders sat under Tamma's data home (`~/.tamma-bench/h/<user>/worktrees/<hash>/
//! wf-…` for the worktree, `…/worktrees/scratch/<worktree id>` for the scratch folder the agent
//! saw as `TMPDIR`; the agent made `rb.pIou` and `rbv.UTuf` in it), and the sandbox was verified
//! (`ACT.SANDBOX.CREATED` `verified: true`). A verify-change step is a read-only turn
//! (`reasonCode: read_only_step`); implement-feature and refactor are write turns.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde_json::json;
use tamma_decide::decision::DecisionModule;
use tamma_decide::env_floor;
use tamma_providers::approvals::ReadPolicy;
use tamma_providers::driver::ApprovalRequest;

/// This process's own folder under `<cargo tmp>/<binary>/`. cargo-nextest runs each test in
/// its own process, all at once, so one shared folder would be emptied under a test still
/// using it. Folders an earlier run left more than an hour ago are removed, so nothing piles up.
fn process_folder(binary: &str) -> PathBuf {
    let parent = Path::new(env!("CARGO_TARGET_TMPDIR")).join(binary);
    if let Ok(entries) = std::fs::read_dir(&parent) {
        for entry in entries.flatten() {
            let stale = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > std::time::Duration::from_secs(3600));
            if stale {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    let dir = parent.join(std::process::id().to_string());
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// This binary's folder: the state root and the project checkout. Both live as long as the
/// process (`env_floor::set_state_root` is set once per process), and a static is never dropped,
/// so a temporary folder would outlive every run. A folder per process in cargo's own temporary
/// folder is used instead ([`process_folder`]): nothing piles up, and `cargo clean` removes it.
static HOME: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = process_folder("roombook_v0148_commands");
    std::fs::create_dir_all(dir.join("state")).unwrap();
    std::fs::create_dir_all(dir.join("project")).unwrap();
    tamma_core::paths::canonicalize(&dir).unwrap()
});

/// Shared state root for this test binary (`env_floor::set_state_root` is process-wide). The
/// run's worktree and scratch folder live under it, as they do in Tamma's data home.
static STATE: LazyLock<PathBuf> = LazyLock::new(|| {
    let root = HOME.join("state");
    std::fs::write(root.join("tamma.db"), "sqlite").unwrap();
    env_floor::set_state_root(&root);
    root
});

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(["-c", "user.email=t@e", "-c", "user.name=t"])
        .args(args)
        .current_dir(dir)
        // A fixture folder that is not a repository yet never finds the checkout around it.
        .env("GIT_CEILING_DIRECTORIES", HOME.as_path())
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// What the live policy decides: the action the decision module audits (the primary action or
/// the environment floor's, whichever is higher), its level, and whether a person is asked at
/// dial 75.
#[derive(Debug)]
struct Verdict {
    action: String,
    level: u8,
    asks: bool,
}

struct Run {
    project: PathBuf,
    worktree: PathBuf,
    scratch: PathBuf,
    base: String,
}

static RUN: LazyLock<Run> = LazyLock::new(|| {
    let project = HOME.join("project");
    for d in ["src", "test", "public"] {
        std::fs::create_dir_all(project.join(d)).unwrap();
    }
    std::fs::write(
        project.join("package.json"),
        r#"{"scripts":{"test":"node --test","lint":"node --check src/move.js"}}"#,
    )
    .unwrap();
    for f in [
        "src/move.js",
        "public/move.js",
        "test/ics-move.test.js",
        "test/spec.test.js",
        "test/store-move.test.js",
    ] {
        std::fs::write(project.join(f), "x\n").unwrap();
    }
    git(&project, &["init", "-q", "-b", "main"]);
    git(&project, &["add", "-A"]);
    git(&project, &["commit", "-qm", "base"]);
    let base = git(&project, &["rev-parse", "HEAD"]).trim().to_owned();
    let worktree = STATE.join("worktrees/aa001d4d8ee138ec/wf-01a24d75");
    let scratch = STATE.join("worktrees/scratch/01a24d7a-5ce2");
    std::fs::create_dir_all(scratch.join("rb.pIou")).unwrap();
    std::fs::create_dir_all(worktree.parent().unwrap()).unwrap();
    git(
        &project,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "roombook",
            worktree.to_str().unwrap(),
        ],
    );
    Run {
        project,
        worktree,
        scratch,
        base,
    }
});

impl Run {
    /// The turn's policy: `edits` is a write turn (implement, refactor), else a read-only one
    /// (verify-change, review). The project's `npm test` and `npm run lint` are confirmed.
    fn policy(&self, edits: bool) -> ReadPolicy {
        ReadPolicy {
            dial: 75,
            worktree_edits: edits,
            commands: vec![
                vec!["npm".into(), "test".into()],
                vec!["npm".into(), "run".into(), "lint".into()],
            ],
            scratch_dir: Some(self.scratch.clone()),
            project_root: Some(self.project.clone()),
            read_roots: vec![self.project.clone()],
            revisions: vec![self.base.clone()],
            sandbox_verified: true,
            declared_checks: true,
            ..Default::default()
        }
    }

    /// Paths are written with `/`, as Git Bash takes them on Windows too: the lines leave them
    /// unquoted, where bash reads a `\` as an escape.
    fn fill(&self, line: &str) -> String {
        let sh = |p: &Path| p.to_str().unwrap().replace('\\', "/");
        line.replace("{TMP}", &sh(&self.scratch))
            .replace("{STATE}", &sh(&STATE))
    }

    fn decide(&self, edits: bool, line: &str) -> Verdict {
        let req = ApprovalRequest {
            request_id: "roombook".into(),
            tool_name: "Bash".into(),
            input: json!({ "command": self.fill(line) }),
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        };
        let policy = self.policy(edits);
        let d = policy.classify_decision("", "", Some(&self.worktree), &req);
        let dec = DecisionModule::with_rules(75).decide(&d);
        let asks = !dec.is_proceed();
        Verdict {
            action: dec.action_id,
            level: dec.level,
            asks,
        }
    }
}

/// A read-only turn (verify-change).
const READ_ONLY: bool = false;
/// A write turn (implement-feature, refactor).
const WRITES: bool = true;

/// The nine test files the run hashed, as the agent listed them (seq 2417: `ls test/ics-move…`).
const TEST_FILES: &str = "test/ics-move.test.js test/spec.test.js test/store-move.test.js";

// ---------------------------------------------------------------------------------------------
// Item 2(d): seq 2713 and 3766, `D=$(mktemp -d "$TMPDIR/…")` then a write into `$D`.
// ---------------------------------------------------------------------------------------------

/// seq 2713 (23:06:55, verify-change, 6785 bytes). Recorded parts, exactly:
/// `mktemp -d <option> <positional>=shell.run | echo <positional>=fs.read | cat=fs.write.outside
/// | >=fs.write.outside | node <positional> <positional> <positional>=shell.run`.
/// The agent made `rbv.UTuf` in its scratch folder (`ACT.TOOL.STARTED` 2726: its Write of
/// `verify.mjs` into `…/worktrees/scratch/<id>/rbv.UTuf/`). This line reproduces the recorded
/// shape key; the script body is a placeholder (a heredoc body is not recorded).
///
/// The folder `mktemp -d "$TMPDIR/rbv.XXXXXX"` makes is inside the scratch folder, so the `cat >`
/// into it is a write in the run's own folder, as `D=$(mktemp -d)` (no template) already reads.
/// It was read as a write outside the checkout, 101.
#[test]
fn d1_a_write_into_a_folder_mktemp_made_in_the_scratch_folder_is_not_outside() {
    let run = &*RUN;
    let line = "D=$(mktemp -d \"$TMPDIR/rbv.XXXXXX\"); echo \"$D\"; cat > \"$D/verify.mjs\" <<'EOT'\nconsole.log(1)\nEOT\nnode \"$D/verify.mjs\" a b";
    let line = line.replace("\\n", "\n");
    // The same line without a template reads as a write in the run's folder.
    let bare = line.replace("mktemp -d \"$TMPDIR/rbv.XXXXXX\"", "mktemp -d");
    let ok = run.decide(READ_ONLY, &bare);
    assert_eq!(ok.action, "shell.run.local", "{ok:?}");
    let got = run.decide(READ_ONLY, &line);
    assert!(
        got.action != "fs.write.outside" && got.level < 101,
        "a folder made in $TMPDIR is in the run: got {got:?}"
    );
}

/// seq 3766 (23:32:22, verify-change, 3510 bytes). Recorded parts, exactly:
/// `mktemp -d <option> <positional>=shell.run | echo <positional>=fs.write | >=fs.write |
/// cat=fs.write.outside | >=fs.write.outside | echo <positional>=fs.read`: an `echo … > file`
/// that is inside, then the `cat >` into `$D` that is read as outside. Reproduces the shape key.
#[test]
fn d2_the_same_with_an_echo_redirect_before_the_cat() {
    let run = &*RUN;
    let line = "D=$(mktemp -d \"$TMPDIR/rb.XXXXXX\"); echo \"x\" > state.json; cat > \"$D/drive.mjs\" <<'EOT'\nx\nEOT\necho \"$D\"";
    let line = line.replace("\\n", "\n");
    let got = run.decide(WRITES, &line);
    assert!(
        got.action != "fs.write.outside" && got.level < 101,
        "got {got:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Item 2(d), seq 3834: `governance.change`. No parts: the environment floor's verdict.
// ---------------------------------------------------------------------------------------------

/// seq 3834 (23:33:52, verify-change, 5290 bytes: 542 more than seq 3823 at 23:33:27, whose
/// parts were `cat <positional>=fs.read | cd=fs.read | node --input-type -e …=shell.run`, 85, and
/// which a person allowed). The audit's `shape` is `{app: tamma, verb: [write], where: [tamma]}`
/// with no parts, and the request's `shapeKey` is `governance.change`: that is
/// `env_access::entry_of(Verdict::StateRoot)`, "Change Tamma's own settings", not a command-map
/// action. The floor gives that verdict for a shell command when
/// - its text, in a heredoc or a quoted script too, holds `TAMMA_HOME`, `TAMMA_STATE_ROOT` or
///   the labels file's name, or
/// - one of its words spells a path under the state root other than the run's own worktree and
///   scratch folder (and the evidence folder, on a read), or
/// - a program in it opens such a path.
///
/// The redacted store cannot say which of the 542 added bytes did it. These cases pin the rule
/// the audit shows: each is governance.change and the run's own folder is not.
#[test]
fn d3_the_floor_names_the_state_root_not_the_command() {
    let run = &*RUN;
    let own =
        "D={TMP}/rb.pIou; cat \"$D/x\"; cd \"$D\" && node --input-type=module -e 'console.log(1)'";
    let ok = run.decide(READ_ONLY, own);
    assert_eq!(ok.action, "shell.run.local", "{ok:?}");
    for line in [
        // The home variable named in a script the shell never expands.
        "D={TMP}/rb.pIou; cd \"$D\" && node --input-type=module -e 'console.log(process.env.TAMMA_HOME)'",
        // The folder that holds this run's scratch folder and every other run's.
        "D={TMP}/rb.pIou; cd \"$D\" && node --input-type=module -e 'import(\"fs\").then(f=>f.readdirSync(\"{STATE}/worktrees/scratch\"))'",
        // The store itself, as an argument of a program.
        "D={TMP}/rb.pIou; cd \"$D\" && node drive.mjs --db {STATE}/tamma.db",
    ] {
        let got = run.decide(READ_ONLY, line);
        assert_eq!(
            (got.action.as_str(), got.level),
            ("governance.change", 101),
            "{line}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Item 2(e), seq 3845: `rm -rf` of a value read from a file.
// ---------------------------------------------------------------------------------------------

/// seq 3845 (23:33:58, verify-change). Recorded parts, exactly: `grep <other> <option>
/// <positional> <positional> <positional>=fs.read | head=fs.read | sed -n <option> <positional>
/// <positional>=fs.read | cat <positional>=fs.read | rm <other> <option> <positional>=
/// fs.delete.outside`, shape key `h:0697459ef4ac48d4`. The `cat` sits between `sed` and `rm`
/// because it is inside the `rm`'s own argument: `rm -rf "$(cat <file>)"` (the display shows
/// `rm -rf <arg>`, a `$(…)` word is always `<arg>`). The target is read from a file when the
/// command runs, so Tamma cannot place it, even if the file is in the scratch folder: "outside"
/// is right, not a defect. This guards it.
#[test]
fn e_rm_of_a_value_read_at_run_time_asks_as_outside() {
    let run = &*RUN;
    let line = "grep -rn \"foo\" src public | head ; sed -n '1,5p' src/move.js ; rm -rf \"$(cat {TMP}/rb.pIou/dir)\"";
    let got = run.decide(READ_ONLY, line);
    assert_eq!(
        (got.action.as_str(), got.level),
        ("fs.delete.outside", 101),
        "{got:?}"
    );
    // The same delete spelled with the scratch folder's own path is a delete in the run (50).
    let spelled = line.replace("\"$(cat {TMP}/rb.pIou/dir)\"", "{TMP}/rb.pIou");
    let got = run.decide(READ_ONLY, &spelled);
    assert_eq!(got.action, "fs.delete.untracked", "{got:?}");
}

// ---------------------------------------------------------------------------------------------
// Item 2(a)-(c): the hash of the test files, `shasum -a 256`.
// ---------------------------------------------------------------------------------------------

/// seq 2557 (23:04:12, refactor) and seq 2657 (23:05:52): every part is a read (`ls`, `sort`,
/// `printf`, `shasum`, `git status`, `grep`), and a `<grammar_rejected>` part made the whole
/// command `shell.opaque` 101, which no dial gives. The recorded display is
/// `git diff --stat <arg> && wc -l src/move.js public/move.js && shasum -a <arg> <arg>`: the
/// `shasum`'s second `<arg>` is a word that holds a command (`$(…)`), and the parts before the
/// rejected one (`ls … | sort`) are what is inside it. The exact text is not recoverable (no
/// rebuilt line reproduces shape keys `h:b89aede272d00f63` / `h:073d265daf3e2f8a`), so this is
/// the same family: `shasum -a 256 $(ls <files> | sort)`.
///
/// A command made only of reads never reads as 101: at worst Tamma cannot place a path and it is
/// a read outside (90).
#[test]
fn bc_a_hash_over_a_listing_is_never_unread_or_opaque_101() {
    let run = &*RUN;
    for line in [
        format!(
            "git diff --stat HEAD && wc -l src/move.js public/move.js && shasum -a 256 $(ls {TEST_FILES} | sort)"
        ),
        format!(
            "shasum -a 256 $(printf '%s\\n' {TEST_FILES} | sort) ; git status --short | grep -v node_modules"
        ),
    ] {
        let got = run.decide(WRITES, &line);
        assert!(
            got.level < 101 && got.action != "shell.opaque" && got.action != "unknown",
            "{line}\n  got {got:?}"
        );
    }
}

/// The same hash when the listing is the run's own literal file names: nothing in it can reach
/// outside, so it runs at dial 75 as the `for` loop over the same names does
/// (`shell_read_chains.rs`, "The test-file hash the agents take"). Still asked on #584's head
/// (read outside, 90).
#[test]
fn bc_a_hash_over_a_listing_of_the_checkouts_own_files_does_not_ask_at_75() {
    let run = &*RUN;
    let line = format!("shasum -a 256 $(ls {TEST_FILES} | sort)");
    let got = run.decide(WRITES, &line);
    assert!(!got.asks, "{got:?}");
}

/// seq 2417 (23:02:39, implement-feature green). Recorded parts, exactly (shape key
/// `h:4b0bb924764b4bcd`): `ls <9 files> | sort | xargs -a <positional> <option> <positional> =
/// shell.opaque | tee <positional>=fs.write.outside | shasum -a … | git diff --stat -- … | git
/// status --short`, with `tee` raised by `outside`: this line reproduces it with the `tee`
/// target at `/tmp/…`. A `tee` to `$TMPDIR` or the scratch folder reads as `fs.write` (25) and
/// only the `xargs` stays. So the recorded outside was the agent's `tee` target, not the
/// scratch folder: "outside" there is right.
///
/// What is not right is `xargs`: `xargs shasum -a 256` runs a program the command map lists as a
/// read, on names it is given. Tamma cannot place the names, so the worst case is a read
/// outside (90), not `shell.opaque` 101.
#[test]
fn a_xargs_over_a_read_only_program_is_a_read_not_opaque_101() {
    let run = &*RUN;
    let ten = format!("ls {TEST_FILES} | sort | xargs shasum -a 256");
    // The `tee` to /tmp is a write outside whatever xargs is: the recorded class, kept.
    let recorded = format!(
        "{ten} | tee /tmp/a.sha | shasum -a 256 ; git diff --stat HEAD -- src ; git status --short"
    );
    let kept = run.decide(WRITES, &recorded);
    assert_eq!(
        (kept.action.as_str(), kept.level),
        ("fs.write.outside", 101),
        "{kept:?}"
    );
    // With the output kept in the scratch folder the only part Tamma cannot read is xargs.
    let inside = format!("{ten} | tee {{TMP}}/a.sha | shasum -a 256");
    let got = run.decide(WRITES, &inside);
    assert!(
        got.action != "shell.opaque" && got.level <= 90,
        "xargs over shasum: got {got:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Item 3: `dangerouslyDisableSandbox` on the project's test command.
// ---------------------------------------------------------------------------------------------

impl Run {
    /// Like [`Run::decide`], with the agent's own `dangerouslyDisableSandbox` flag in the input.
    fn decide_sandbox_off(&self, edits: bool, line: &str) -> Verdict {
        let req = ApprovalRequest {
            request_id: "roombook".into(),
            tool_name: "Bash".into(),
            input: json!({ "command": self.fill(line), "dangerouslyDisableSandbox": true }),
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        };
        let policy = self.policy(edits);
        let d = policy.classify_decision("", "", Some(&self.worktree), &req);
        let dec = DecisionModule::with_rules(75).decide(&d);
        let asks = !dec.is_proceed();
        Verdict {
            action: dec.action_id,
            level: dec.level,
            asks,
        }
    }
}

/// seq 2047 (22:56:26, write-tests red-2, role tester), seq 2622 (23:05:27, refactor-6): the
/// agent put `dangerouslyDisableSandbox: true` in the input of `npm test` itself. Tamma strips
/// the flag and runs the command in its sandbox, so since TAM-96 (#601) the request is the
/// command it carries, not `shell.run.unsandboxed` at 101 (`sandbox_off_request.rs` pins the
/// rule). This pins it for the two recorded commands, as this branch's reader reads them: the
/// flagged form decides exactly as the unflagged one, the confirmed test command, no ask.
#[test]
fn the_recorded_flagged_npm_test_commands_are_the_command_they_carry() {
    let run = &*RUN;
    for (edits, line) in [
        (
            WRITES,
            "npm test > {TMP}/out.txt 2>&1 ; echo $? ; grep -E 'fail' {TMP}/out.txt ; grep -c 'ok' {TMP}/out.txt",
        ),
        (WRITES, "npm test 2>&1 | tail -10"),
    ] {
        let flagged = run.decide_sandbox_off(edits, line);
        let plain = run.decide(edits, line);
        assert_eq!(
            (flagged.action.as_str(), flagged.level, flagged.asks),
            (plain.action.as_str(), plain.level, plain.asks),
            "{line}"
        );
        // The redirect then read is spared the write-then-read floor only where the sandbox is
        // proven to contain the check (macOS and Linux, the matcher's `check_in_run`).
        let floored = line.contains("grep") && !cfg!(any(target_os = "macos", target_os = "linux"));
        assert_eq!(flagged.asks, floored, "{line}: {flagged:?}");
        assert!(flagged.level < 101, "{line}: {flagged:?}");
        assert_ne!(flagged.action, "shell.run.unsandboxed", "{line}");
    }
}

// ---------------------------------------------------------------------------------------------
// The floor's state-root refusal records which trigger fired (supervisor's ruling).
// ---------------------------------------------------------------------------------------------

impl Run {
    /// The decision record of a request the floor refuses as a change to Tamma's own state
    /// (`governance.change`): its trigger, as JSON.
    fn trigger(&self, line: &str) -> serde_json::Value {
        self.tool_trigger(
            "Bash",
            json!({ "command": self.fill(line) }),
            "governance.change",
        )
    }

    /// [`Run::trigger`] for a command that only reads Tamma's own state: refused the same way,
    /// labelled as the read it is (`fs.read.outside`), never `governance.change`.
    fn read_trigger(&self, line: &str) -> serde_json::Value {
        self.tool_trigger(
            "Bash",
            json!({ "command": self.fill(line) }),
            "fs.read.outside",
        )
    }

    /// [`Run::trigger`] for any tool's input, refused as `action`.
    fn tool_trigger(
        &self,
        tool: &str,
        input: serde_json::Value,
        action: &str,
    ) -> serde_json::Value {
        let line = input.to_string();
        let req = ApprovalRequest {
            request_id: "roombook".into(),
            tool_name: tool.into(),
            input,
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        };
        let d = self
            .policy(false)
            .classify_decision("", "", Some(&self.worktree), &req);
        let (_, audit) = DecisionModule::with_rules(75).decide_with_audit(&d);
        assert_eq!(audit.action_id, action, "{line}");
        assert_eq!(audit.level, 101, "{line}");
        // What the store keeps of the decision.
        let payload = audit.to_payload();
        let record = payload.to_string();
        for path in [STATE.to_str().unwrap(), HOME.to_str().unwrap()] {
            assert!(
                !record.contains(path),
                "{line}: the record holds a path: {record}"
            );
        }
        payload["state_root_trigger"].clone()
    }
}

/// Each trigger kind, with the entry it matched (kind and Tamma's own name) and the part.
#[test]
fn the_state_root_refusal_records_which_trigger_fired() {
    let run = &*RUN;
    assert_eq!(
        run.trigger("D={TMP}/rb.pIou; cd \"$D\" && node -e 'console.log(process.env.TAMMA_HOME)'"),
        json!({"kind": "env_var", "entry": {"kind": "variable", "name": "TAMMA_HOME"}, "part": 1})
    );
    assert_eq!(
        run.trigger("D={TMP}/rb.pIou; cd \"$D\" && node drive.mjs --db {STATE}/tamma.db"),
        json!({"kind": "path_word", "entry": {"kind": "file", "name": "tamma.db"}, "part": 1})
    );
    assert_eq!(
        run.read_trigger("cat {STATE}/worktrees/elsewhere/x"),
        json!({"kind": "path_word", "entry": {"kind": "dir", "name": "worktrees"}, "part": 0})
    );
    // A name only the command spells is not kept.
    assert_eq!(
        run.read_trigger("cat {STATE}/zz-not-an-entry"),
        json!({"kind": "path_word", "entry": {"kind": "other"}, "part": 0})
    );
    // No word spells the path: the `cat` opens it from the folder the `cd` moved to.
    assert_eq!(
        run.read_trigger("ls ; cd {STATE}/.. && cat state/tamma.db"),
        json!({"kind": "opened_path", "entry": {"kind": "file", "name": "tamma.db"}, "part": 2})
    );
    // The labels file, by its own name.
    let labels = STATE.join(env_floor::LABELS_FILE);
    assert_eq!(
        run.tool_trigger(
            "Read",
            json!({ "file_path": labels.to_str().unwrap() }),
            "fs.read.outside"
        ),
        json!({"kind": "opened_path", "entry": {"kind": "labels_file", "name": env_floor::LABELS_FILE}})
    );
    // A tool, not a shell, opens it: no part.
    let db = STATE.join("tamma.db");
    assert_eq!(
        run.tool_trigger(
            "Read",
            json!({ "file_path": db.to_str().unwrap() }),
            "fs.read.outside"
        ),
        json!({"kind": "opened_path", "entry": {"kind": "file", "name": "tamma.db"}})
    );
}
