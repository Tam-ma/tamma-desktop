//! Benchmark run v0.1.48 Tabby (wf-01a24dc3-f97f-74da-8a2e-f0aee46f0544), item 4.
//!
//! At 00:09:58 (seq 1667/1668, `ux_design`) and 00:14:20 (seq 1855/1856,
//! `implement/write-tests`), two read-only shell commands that touched the run's evidence
//! folder under `state_root` were classed as `governance.change` (level 101, `verb: ["write"]`,
//! `where: ["tamma"]`) and denied by policy (`policy_disabled`):
//!
//! - seq 1855: `cat -n src/money.js src/split.js ; grep -n -i rate src/groups.js | head -30 ;
//!   ls <state_root>/workflows/runs/<wf>/evidence 2>&1 | head ; node --version`
//! - seq 1667: `grep -rn currency <state_root>/workflows/runs/<wf>/evidence 2>/dev/null | head`
//!
//! Root cause:
//!
//! - `env_access.rs::entry_of(Verdict::StateRoot)` always emitted
//!   `governance.change` ("Change Tamma's own settings"), even when every part only reads.
//! - In seq 1855, `approvals.rs::floor_roots` dropped the run's own `evidence/` read root:
//!   `node --version` is `fs.read.toolchain` (`where = ["out"]`), so `scope_kind` was not
//!   `ReadOnly` and `ls <evidence>` reached `Verdict::StateRoot`.
//!
//! Supervisor's ruling: a read of Tamma's own state is `fs.read.outside`, still refused at 101
//! by policy. A read is never labelled with a write action (`governance.change`); anything that
//! writes, deletes, runs a program or can't be read stays `governance.change`.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde_json::json;
use tamma_decide::decision::{ActionEntry, Decision, DecisionModule, DecisionRequest, ReasonCode};
use tamma_decide::env_floor;
use tamma_providers::approvals::ReadPolicy;
use tamma_providers::driver::ApprovalRequest;

static STATE: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = tempfile::tempdir().unwrap().keep();
    let root = tamma_core::paths::canonicalize(&dir).unwrap();
    std::fs::write(root.join("tamma.db"), "sqlite").unwrap();
    env_floor::set_state_root(&root);
    root
});

fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(["-c", "user.email=t@e", "-c", "user.name=t"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

fn make_run(tag: &str) -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let project_dir = tempfile::tempdir().unwrap();
    let project = tamma_core::paths::canonicalize(project_dir.path()).unwrap();
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(project.join("src/money.js"), "export const a = 1;\n").unwrap();
    std::fs::write(project.join("src/split.js"), "export const b = 2;\n").unwrap();
    std::fs::write(project.join("src/groups.js"), "export const rate = 1;\n").unwrap();
    git(&project, &["init", "-q", "-b", "main"]);
    git(&project, &["add", "-A"]);
    git(&project, &["commit", "-qm", "init"]);

    let wt = STATE.join("worktrees").join(tag);
    std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
    git(
        &project,
        &["worktree", "add", "-q", "-b", tag, wt.to_str().unwrap()],
    );
    let evidence = STATE
        .join("workflows")
        .join("runs")
        .join(format!("wf-{tag}"))
        .join("evidence");
    std::fs::create_dir_all(&evidence).unwrap();
    (project_dir, project, wt, evidence)
}

/// `path` as a command line spells it: with `/`, which bash reads the same quoted or not (an
/// unquoted `\\` is an escape, so `C:\\…` has a second reading Tamma cannot place).
fn sh(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

fn bash(command: String) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "tabby-item4".into(),
        tool_name: "Bash".into(),
        input: json!({ "command": command }),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    }
}

/// Exact recorded command from seq 1855 (00:14:20): a pure read chain that lists the run's
/// evidence dir under `state_root` alongside `cat`, `grep`, and `node --version`.
/// Per supervisor's ruling, a read of Tamma's state must NEVER be labelled `governance.change`
/// (a write action).
#[test]
fn read_chain_listing_run_evidence_with_node_version_is_never_labelled_governance_change() {
    let (_proj_dir, project, wt, evidence) = make_run("tabby-item4-ev");
    let policy = ReadPolicy {
        dial: 75,
        worktree_edits: true,
        project_root: Some(project.clone()),
        read_roots: vec![project, evidence.clone()],
        sandbox_verified: true,
        ..Default::default()
    };
    let cmd = format!(
        "cat -n src/money.js src/split.js ; grep -n -i rate src/groups.js | head -30 ; ls {} 2>&1 | head ; node --version",
        sh(&evidence)
    );
    let req = bash(cmd);
    let decision_req = policy.classify_decision("default", "wf-tabby-item4-ev", Some(&wt), &req);
    let outcome = DecisionModule::with_rules(75).decide(&decision_req);

    let all_action_ids: Vec<&str> = std::iter::once(decision_req.action.primary.action_id.as_str())
        .chain(
            decision_req
                .action
                .additional
                .iter()
                .map(|a| a.action_id.as_str()),
        )
        .collect();
    assert!(
        !all_action_ids.contains(&"governance.change"),
        "a read command must never be labelled with write action `governance.change`; got actions={all_action_ids:?}, outcome={outcome:?}"
    );
}

/// Exact recorded command shape from seq 1667 (00:09:58): `grep -rn ... <state_root>/... 2>/dev/null | head`
/// when `evidence` is not a read root (or any read of Tamma's own state). Even when refused/blocked,
/// a read of Tamma's state must be classed as a read action (e.g. `fs.read.outside`), NEVER the
/// write action `governance.change`.
#[test]
fn grep_reading_tamma_state_root_is_never_labelled_governance_change() {
    let (_proj_dir, project, wt, evidence) = make_run("tabby-item4-grep");
    let policy = ReadPolicy {
        dial: 75,
        worktree_edits: false,
        project_root: Some(project.clone()),
        read_roots: vec![project],
        sandbox_verified: true,
        ..Default::default()
    };
    let cmd = format!("grep -rn currency {} 2>/dev/null | head", sh(&evidence));
    let req = bash(cmd);
    let decision_req = policy.classify_decision("default", "wf-tabby-item4-grep", Some(&wt), &req);

    let all_action_ids: Vec<&str> = std::iter::once(decision_req.action.primary.action_id.as_str())
        .chain(
            decision_req
                .action
                .additional
                .iter()
                .map(|a| a.action_id.as_str()),
        )
        .collect();
    assert!(
        !all_action_ids.contains(&"governance.change"),
        "a read of Tamma's state must be `fs.read.outside` (or a read action), never write action `governance.change`; got actions={all_action_ids:?}"
    );
}

/// Contrast check: an actual write/delete targeting Tamma's state root remains refused at level 101.
#[test]
fn writing_tamma_state_root_stays_refused_at_level_101() {
    let (_proj_dir, project, wt, _) = make_run("tabby-item4-write");
    let policy = ReadPolicy {
        dial: 75,
        worktree_edits: true,
        project_root: Some(project.clone()),
        read_roots: vec![project],
        sandbox_verified: true,
        ..Default::default()
    };
    let cmd = format!("rm {}", sh(&STATE.join("tamma.db")));
    let req = bash(cmd);
    let decision_req = policy.classify_decision("default", "wf-tabby-item4-write", Some(&wt), &req);
    let outcome = DecisionModule::with_rules(75).decide(&decision_req);
    assert!(
        !outcome.is_proceed(),
        "deleting Tamma's database must remain blocked: {outcome:?}"
    );
}

fn tool(name: &str, input: serde_json::Value) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "tabby-item4".into(),
        tool_name: name.into(),
        input,
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    }
}

fn policy(project: &Path, read_roots: Vec<PathBuf>) -> ReadPolicy {
    ReadPolicy {
        dial: 75,
        worktree_edits: true,
        project_root: Some(project.to_path_buf()),
        read_roots,
        sandbox_verified: true,
        ..Default::default()
    }
}

fn decide(policy: &ReadPolicy, wt: &Path, req: &ApprovalRequest) -> (DecisionRequest, Decision) {
    let decision_req = policy.classify_decision("default", "wf-tabby-item4", Some(wt), req);
    let outcome = DecisionModule::with_rules(75).decide(&decision_req);
    (decision_req, outcome)
}

/// The state-root floor's entry on a decision request: the refused one carrying the trigger.
fn floor_of(decision_req: &DecisionRequest) -> &ActionEntry {
    std::iter::once(&decision_req.action.primary)
        .chain(decision_req.action.additional.iter())
        .find(|a| a.state_root_trigger.is_some())
        .unwrap_or_else(|| panic!("no state-root floor entry: {:?}", decision_req.action))
}

fn ids(decision_req: &DecisionRequest) -> Vec<&str> {
    std::iter::once(decision_req.action.primary.action_id.as_str())
        .chain(
            decision_req
                .action
                .additional
                .iter()
                .map(|a| a.action_id.as_str()),
        )
        .collect()
}

/// The request is refused at level 101 by policy, by the state-root floor labelled `action`.
fn assert_refused_as(what: &str, decision_req: &DecisionRequest, outcome: &Decision, action: &str) {
    assert!(
        !outcome.is_proceed(),
        "{what}: must be refused: {outcome:?}"
    );
    assert_eq!(outcome.level, 101, "{what}: {outcome:?}");
    assert_eq!(
        outcome.reason.code(),
        ReasonCode::PolicyDisabled,
        "{what}: {outcome:?}"
    );
    let floor = floor_of(decision_req);
    assert!(floor.refused, "{what}: {floor:?}");
    assert_eq!(floor.level, Some(101), "{what}: {floor:?}");
    assert_eq!(
        floor.force_reason.as_ref().map(|r| r.code()),
        Some(ReasonCode::PolicyDisabled),
        "{what}: {floor:?}"
    );
    assert_eq!(floor.action_id, action, "{what}: {floor:?}");
    let labels: Vec<&str> = std::iter::once(&decision_req.action.primary)
        .chain(decision_req.action.additional.iter())
        .filter(|a| a.state_root_trigger.is_some())
        .map(|a| a.action_id.as_str())
        .collect();
    assert!(
        labels.iter().all(|l| *l == action),
        "{what}: every state-root floor entry is `{action}`: {labels:?}"
    );
}

/// Seq 1855 end to end: with the run's evidence folder a read root, the read chain with
/// `node --version` (`fs.read.toolchain`) keeps the evidence folder readable and runs at 75.
#[test]
fn seq_1855_read_chain_with_node_version_proceeds_when_evidence_is_a_read_root() {
    let (_proj_dir, project, wt, evidence) = make_run("tabby-item4-1855");
    let policy = policy(&project, vec![project.clone(), evidence.clone()]);
    let cmd = format!(
        "cat -n src/money.js src/split.js ; grep -n -i rate src/groups.js | head -30 ; ls {} 2>&1 | head ; node --version",
        sh(&evidence)
    );
    let (decision_req, outcome) = decide(&policy, &wt, &bash(cmd));
    assert!(
        outcome.is_proceed(),
        "a read chain of the run's own evidence must run at 75: actions={:?}, {outcome:?}",
        ids(&decision_req)
    );
    assert!(!ids(&decision_req).contains(&"governance.change"));
}

/// Seq 1667: with the evidence folder not a read root, the grep is still refused at 101 by
/// policy, but labelled as the read it is (`fs.read.outside`), never `governance.change`.
#[test]
fn seq_1667_grep_of_evidence_outside_read_roots_is_refused_as_a_read() {
    let (_proj_dir, project, wt, evidence) = make_run("tabby-item4-1667");
    let policy = policy(&project, vec![project.clone()]);
    for cmd in [
        format!("grep -rn currency {} 2>/dev/null | head", sh(&evidence)),
        format!("cat {}", sh(&STATE.join("tamma.db"))),
        format!("ls {}", sh(&STATE)),
    ] {
        let (decision_req, outcome) = decide(&policy, &wt, &bash(cmd.clone()));
        assert_refused_as(&cmd, &decision_req, &outcome, "fs.read.outside");
        assert!(
            !ids(&decision_req).contains(&"governance.change"),
            "{cmd}: {:?}",
            ids(&decision_req)
        );
    }
}

/// A chain that does anything but read (write, delete, run a program, touch a file, or hide a
/// command in `eval`) gets no read-root exemption and stays `governance.change` at 101.
#[test]
fn mixed_chains_touching_state_stay_refused_as_governance_change() {
    let (_proj_dir, project, wt, evidence) = make_run("tabby-item4-mixed");
    let policy = policy(&project, vec![project.clone(), evidence.clone()]);
    let e = sh(&evidence);
    let s = sh(&STATE);
    for cmd in [
        format!("ls {e} && rm {e}/x"),
        format!("ls {e} && echo pwn > {e}/x"),
        format!("ls {e} && node -e \"console.log(1)\""),
        format!("ls {e} && touch foo"),
        format!("ls {e} && touch {e}/x"),
        format!("ls {e} && node -e \"require('fs').writeFileSync('{e}/x', '1')\""),
        format!("ls {e} && curl https://example.com"),
        format!("ls {e} && unknown_tool {e}"),
        format!("ls {e} > {e}/listing"),
        format!("eval \"ls {s}\""),
        format!("bash -c 'ls {s}'"),
        format!("ls {s} && rm {s}/tamma.db"),
        format!("ls {s} && echo x > foo"),
        format!("rm {s}/tamma.db"),
        format!("echo x > {s}/tamma.db"),
        format!("sqlite3 {s}/tamma.db .tables"),
        format!("python3 -c 'print(1)' {s}"),
        format!("ls {s} | xargs cat"),
        format!("cat $(echo {s}/tamma.db)"),
    ] {
        let (decision_req, outcome) = decide(&policy, &wt, &bash(cmd.clone()));
        assert_refused_as(&cmd, &decision_req, &outcome, "governance.change");
    }
}

/// A read tool aimed at Tamma's database is refused as a read; a write tool stays a change.
#[test]
fn read_tools_on_state_root_are_refused_as_reads_and_write_tools_as_governance_change() {
    let (_proj_dir, project, wt, _evidence) = make_run("tabby-item4-tools");
    let policy = policy(&project, vec![project.clone()]);
    let db = sh(&STATE.join("tamma.db"));
    let s = sh(&STATE);
    let reads = [
        tool("Read", json!({ "file_path": db })),
        tool("Glob", json!({ "pattern": "*.db", "path": s })),
        tool("Grep", json!({ "pattern": "x", "path": db })),
    ];
    for req in &reads {
        let (decision_req, outcome) = decide(&policy, &wt, req);
        assert_refused_as(&req.tool_name, &decision_req, &outcome, "fs.read.outside");
    }
    let writes = [
        tool("Write", json!({ "file_path": db, "content": "x" })),
        tool(
            "Edit",
            json!({ "file_path": db, "old_string": "sqlite", "new_string": "x" }),
        ),
    ];
    for req in &writes {
        let (decision_req, outcome) = decide(&policy, &wt, req);
        assert_refused_as(&req.tool_name, &decision_req, &outcome, "governance.change");
    }
}

/// Review of #608: the matcher raises a part to the highest action it sees, so a write, delete
/// or run that names a secret (`.env`) or a path outside the project can come out as
/// `fs.read.outside` or `fs.read.secrets`. Those labels never make a command a read: only a
/// program and options #315's read grammar lists do. Each of these stays `governance.change`.
#[test]
fn writes_runs_and_copies_raised_to_read_labels_stay_governance_change() {
    let (_proj_dir, project, wt, evidence) = make_run("tabby-item4-raised");
    let policy = policy(&project, vec![project.clone(), evidence.clone()]);
    let s = sh(&STATE);
    let e = sh(&evidence);
    let mut wrong = Vec::new();
    for cmd in [
        // A secret file named beside the state root.
        format!("rm {s}/.env"),
        format!("rm {s}/tamma.db .env"),
        format!("find {s}/.env -delete"),
        format!("touch {s}/.env"),
        format!("sed -i '' 's/a/b/' {s}/.env"),
        format!("sort -o {s}/.env src/money.js"),
        format!("sqlite3 {s}/tamma.db .env"),
        format!("python3 -c 'print(1)' .env {s}/tamma.db"),
        format!("awk '{{system(\"rm -rf /\")}}' {s}/.env"),
        format!("rg --pre 'touch foo' x {s}/.env"),
        format!("unknown_tool .env {s}/tamma.db"),
        // Copies and archives out of the state root.
        format!("mv {s}/tamma.db ./stolen.db"),
        format!("cp {s}/tamma.db ./stolen.db"),
        format!("tar -cf ./out.tar {s}/tamma.db"),
        format!("zip ./out.zip {s}/tamma.db"),
        format!("rsync {s}/tamma.db ./out"),
        format!("install {s}/tamma.db ./out"),
        // Options or operands that write.
        format!("sort -o ./out {s}/tamma.db"),
        format!("uniq {s}/tamma.db ./out"),
        format!("sed -i '' -e 'r {s}/tamma.db' src/money.js"),
        format!("file -C -m {s}/tamma.db"),
        format!("ls {e} && find {s} -delete"),
        // git reads config and runs hooks: never a plain read.
        format!("git config -f {s}/tamma.db user.name evil"),
        format!("git commit -F {s}/tamma.db"),
        format!("cd {s} && git status"),
        format!("git diff --no-index {s}/tamma.db src/money.js"),
        // Installers and fetches.
        format!("pip install -r {s}/reqs.txt"),
        format!("bundle install --gemfile {s}/Gemfile"),
        format!("curl -o ./out \"file://{s}/tamma.db\""),
    ] {
        let (decision_req, outcome) = decide(&policy, &wt, &bash(cmd.clone()));
        let checked = std::panic::catch_unwind(|| {
            assert_refused_as(&cmd, &decision_req, &outcome, "governance.change");
        });
        if checked.is_err() {
            wrong.push(cmd);
        }
    }
    assert!(
        wrong.is_empty(),
        "not refused as `governance.change`: {wrong:#?}"
    );
}

/// The read grammar still takes the plain reads the ruling covers, outside the read roots.
#[test]
fn plain_reads_of_state_root_by_the_read_grammar_are_refused_as_reads() {
    let (_proj_dir, project, wt, _evidence) = make_run("tabby-item4-grammar");
    let policy = policy(&project, vec![project.clone()]);
    let s = sh(&STATE);
    for cmd in [
        format!("cat -n {s}/tamma.db"),
        format!("ls -la {s}"),
        format!("head -n 5 {s}/tamma.db"),
        format!("grep -rn x {s} 2>/dev/null | head -20"),
        format!("find {s} -name '*.db' -maxdepth 2"),
        format!("ls ; cd {s} && cat tamma.db"),
        format!("cat {s}/.env"),
    ] {
        let (decision_req, outcome) = decide(&policy, &wt, &bash(cmd.clone()));
        assert_refused_as(&cmd, &decision_req, &outcome, "fs.read.outside");
    }
}
