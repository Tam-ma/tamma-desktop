//! End-to-end `ReadPolicy` + `env_access` + `LaunchEnv` tests for per-run private temp folders
//! and sandboxed `/tmp` classification.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use std::path::PathBuf;
use std::sync::LazyLock;
use tamma_decide::env_floor;
use tamma_providers::approvals::ReadPolicy;
use tamma_providers::driver::ApprovalRequest;

/// Shared state root for this test binary (`env_floor::set_state_root` is process-wide).
static STATE: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = tempfile::tempdir().unwrap().keep();
    let root = tamma_core::paths::canonicalize(&dir).unwrap();
    std::fs::write(root.join("tamma.db"), "sqlite").unwrap();
    env_floor::set_state_root(&root);
    root
});

struct Run {
    wt: PathBuf,
    scratch: PathBuf,
    other_scratch: PathBuf,
    outside: tempfile::TempDir,
}

impl Run {
    fn new(name: &str) -> Self {
        let state = STATE.as_path();
        let wt = state.join("worktrees").join(name);
        let scratch = state.join("worktrees").join("scratch").join(name);
        let other_scratch = state
            .join("worktrees")
            .join("scratch")
            .join(format!("{name}-other"));
        for d in [&wt, &scratch, &other_scratch] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(wt.join("app.js"), "export const x = 1;\n").unwrap();
        std::fs::write(scratch.join("out.txt"), "ok\n").unwrap();
        std::fs::write(other_scratch.join("secret.txt"), "other-run\n").unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("host.txt"), "host\n").unwrap();
        Self {
            wt,
            scratch,
            other_scratch,
            outside,
        }
    }

    fn policy(&self, sandbox_verified: bool) -> ReadPolicy {
        ReadPolicy {
            dial: 75,
            worktree_edits: true,
            commands: vec![
                vec!["npm".into(), "test".into()],
                vec!["npm".into(), "run".into(), "lint".into()],
            ],
            scratch_dir: Some(self.scratch.clone()),
            sandbox_verified,
            ..ReadPolicy::default()
        }
    }
}

fn req(tool: &str, input: serde_json::Value) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "req-1".into(),
        tool_name: tool.into(),
        input,
        tool_use_id: None,
        suggestions: None,
    }
}

#[test]
fn run_temp_inside_state_root_allows_reads_and_writes_and_blocks_escapes() {
    let run = Run::new("private-temp-1");
    let policy = run.policy(false);
    let scratch = run.scratch.display();

    // Shell reads & writes via $TMPDIR and via the literal resolved scratch_dir path inside state_root.
    for cmd in [
        "echo hi > \"$TMPDIR/new.txt\"".to_owned(),
        "cat \"$TMPDIR/out.txt\"".to_owned(),
        format!("echo hi > '{scratch}/new.txt'"),
        format!("cat '{scratch}/out.txt'"),
        format!(
            "npm test > '{scratch}/red.txt' 2>&1; echo exit=$?; grep -E '^ok' '{scratch}/red.txt'"
        ),
        "npm test > \"$TMPDIR/red.txt\" 2>&1; echo exit=$?; grep -E '^ok' \"$TMPDIR/red.txt\""
            .to_owned(),
    ] {
        let r = req("Bash", json!({ "command": cmd }));
        assert!(
            !policy.refused(Some(&run.wt), &r),
            "should not refuse run temp command: {cmd}"
        );
        assert!(
            policy.allows(Some(&run.wt), &r),
            "should auto-allow run temp command at dial 75: {cmd}"
        );
    }

    // Direct file tools (Read, Write, Edit, Grep, Glob, apply_patch) targeting scratch_dir.
    for r in [
        req("Read", json!({ "file_path": format!("{scratch}/out.txt") })),
        req("Read", json!({ "file_path": "$TMPDIR/out.txt" })),
        req(
            "Write",
            json!({ "file_path": format!("{scratch}/new.txt"), "content": "x" }),
        ),
        req("Edit", json!({ "file_path": format!("{scratch}/out.txt") })),
        req(
            "Grep",
            json!({ "path": format!("{scratch}"), "pattern": "ok" }),
        ),
        req(
            "Glob",
            json!({ "path": format!("{scratch}"), "pattern": "*.txt" }),
        ),
        req(
            "apply_patch",
            json!({ "changes": [{ "path": format!("{scratch}/new.txt"), "kind": {} }] }),
        ),
    ] {
        assert!(
            !policy.refused(Some(&run.wt), &r),
            "should not refuse tool on run temp: {r:?}"
        );
        assert!(
            policy.allows(Some(&run.wt), &r),
            "should allow tool on run temp at dial 75: {r:?}"
        );
    }

    // Another run's scratch dir and Tamma's own state_root DB are STILL refused!
    for r in [
        req(
            "Read",
            json!({ "file_path": run.other_scratch.join("secret.txt") }),
        ),
        req(
            "Bash",
            json!({ "command": format!("cat '{}'", run.other_scratch.join("secret.txt").display()) }),
        ),
        req(
            "Bash",
            json!({ "command": format!("cat '{scratch}/../{}/secret.txt'", run.other_scratch.file_name().unwrap().to_string_lossy()) }),
        ),
        req(
            "Bash",
            json!({ "command": format!("cat '{}'", STATE.join("tamma.db").display()) }),
        ),
    ] {
        assert!(
            policy.refused(Some(&run.wt), &r),
            "must refuse access outside this run's temp: {r:?}"
        );
        assert!(!policy.allows(Some(&run.wt), &r));
    }

    // Symlink escapes out of scratch_dir (to state_root DB and to host outside dir) are blocked.
    #[cfg(unix)]
    {
        let db_link = run.scratch.join("to_db");
        let host_link = run.scratch.join("to_host");
        std::os::unix::fs::symlink(STATE.join("tamma.db"), &db_link).unwrap();
        std::os::unix::fs::symlink(run.outside.path().join("host.txt"), &host_link).unwrap();

        for r in [
            req("Read", json!({ "file_path": db_link })),
            req("Write", json!({ "file_path": db_link, "content": "x" })),
            req("Bash", json!({ "command": "cat \"$TMPDIR/to_db\"" })),
            req(
                "Bash",
                json!({ "command": format!("cat '{scratch}/to_db'") }),
            ),
        ] {
            assert!(
                policy.refused(Some(&run.wt), &r),
                "symlink into state_root must be refused: {r:?}"
            );
            assert!(!policy.allows(Some(&run.wt), &r));
        }
        for r in [
            req("Read", json!({ "file_path": host_link })),
            req("Write", json!({ "file_path": host_link, "content": "x" })),
            req("Bash", json!({ "command": "cat \"$TMPDIR/to_host\"" })),
            req(
                "Bash",
                json!({ "command": format!("echo x > '{scratch}/to_host'") }),
            ),
        ] {
            assert!(
                !policy.allows(Some(&run.wt), &r),
                "symlink out of scratch_dir must not auto-allow: {r:?}"
            );
        }
    }
}

#[test]
fn literal_tmp_asks_when_unsandboxed_and_allows_when_sandboxed() {
    let run = Run::new("private-temp-2");
    let unsandboxed = run.policy(false);
    let sandboxed = run.policy(true);

    let tmp_requests = [
        req(
            "Bash",
            json!({ "command": "npm test > /tmp/tabby-red3.txt 2>&1; echo exit=$?; grep -E '^ok' /tmp/tabby-red3.txt" }),
        ),
        req(
            "Bash",
            json!({ "command": "wc -lc /tmp/tabby-red3.txt; grep -n 'failing tests:' /private/tmp/tabby-red3.txt" }),
        ),
        req("Read", json!({ "file_path": "/tmp/tabby-red3.txt" })),
        req(
            "Read",
            json!({ "file_path": "/private/tmp/tabby-red3.txt" }),
        ),
        req(
            "Write",
            json!({ "file_path": "/tmp/tabby-red3.txt", "content": "x" }),
        ),
        req(
            "Edit",
            json!({ "file_path": "/private/tmp/tabby-red3.txt" }),
        ),
    ];

    for r in &tmp_requests {
        assert!(
            !unsandboxed.allows(Some(&run.wt), r),
            "unsandboxed policy MUST NOT auto-allow literal /tmp: {r:?}"
        );
    }

    #[cfg(not(windows))]
    for r in &tmp_requests {
        assert!(
            sandboxed.allows(Some(&run.wt), r),
            "sandboxed policy should auto-allow literal /tmp: {r:?}"
        );
    }

    // Traversals escaping /tmp MUST STILL ask even when sandboxed.
    for r in [
        req("Read", json!({ "file_path": "/tmp/../etc/passwd" })),
        req("Read", json!({ "file_path": "/tmp/../tmp/tabby-red3.txt" })),
        req(
            "Write",
            json!({ "file_path": "/tmp/../etc/pwn", "content": "x" }),
        ),
        req("Bash", json!({ "command": "cat /tmp/../etc/passwd" })),
        req(
            "Bash",
            json!({ "command": "echo x > /private/tmp/../etc/pwn" }),
        ),
    ] {
        assert!(
            !sandboxed.allows(Some(&run.wt), &r),
            "traversal escaping /tmp MUST NOT auto-allow even when sandboxed: {r:?}"
        );
    }
}

#[test]
fn tabby_red_temp_output_patterns_match_expected_sandbox_and_s1_rules() {
    let run = Run::new("tabby-patterns");
    std::fs::create_dir_all(run.wt.join("test")).unwrap();
    std::fs::write(run.wt.join("test/worker-cache.test.js"), "// test\n").unwrap();

    let unsandboxed = run.policy(false);
    let sandboxed = run.policy(true);
    let wt = run.wt.display();
    let scratch = run.scratch.display();

    // Benchmark #21 pattern: git status/diff + npm test redirected to temp + echo exit + grep.
    let cmd21_tmp = format!(
        "cd '{wt}' && git status --short && git diff --stat --no-ext-diff && npm test > /tmp/tabby-red3.txt 2>&1; echo exit=$?; grep -E '^ok' /tmp/tabby-red3.txt"
    );
    let cmd21_tmpdir = format!(
        "cd '{wt}' && git status --short && git diff --stat --no-ext-diff && npm test > \"$TMPDIR/tabby-red3.txt\" 2>&1; echo exit=$?; grep -E '^ok' \"$TMPDIR/tabby-red3.txt\""
    );
    let cmd21_literal = format!(
        "cd '{wt}' && git status --short && git diff --stat --no-ext-diff && npm test > '{scratch}/tabby-red3.txt' 2>&1; echo exit=$?; grep -E '^ok' '{scratch}/tabby-red3.txt'"
    );
    assert!(!unsandboxed.allows(Some(&run.wt), &req("Bash", json!({ "command": cmd21_tmp }))));
    assert!(unsandboxed.allows(
        Some(&run.wt),
        &req("Bash", json!({ "command": cmd21_tmpdir }))
    ));
    assert!(unsandboxed.allows(
        Some(&run.wt),
        &req("Bash", json!({ "command": cmd21_literal }))
    ));
    #[cfg(not(windows))]
    assert!(sandboxed.allows(Some(&run.wt), &req("Bash", json!({ "command": cmd21_tmp }))));

    // Benchmark #22 pattern: wc + grep on temp output.
    let cmd22_tmp =
        r#"wc -lc /tmp/tabby-red3.txt; grep -n "^tests\|failing tests:" /tmp/tabby-red3.txt"#;
    let cmd22_tmpdir = r#"wc -lc "$TMPDIR/tabby-red3.txt"; grep -n "^tests\|failing tests:" "$TMPDIR/tabby-red3.txt""#;
    assert!(!unsandboxed.allows(Some(&run.wt), &req("Bash", json!({ "command": cmd22_tmp }))));
    assert!(unsandboxed.allows(
        Some(&run.wt),
        &req("Bash", json!({ "command": cmd22_tmpdir }))
    ));
    #[cfg(not(windows))]
    assert!(sandboxed.allows(Some(&run.wt), &req("Bash", json!({ "command": cmd22_tmp }))));

    // S1 safety check: editing a test file, then running npm test, then reading a file still asks.
    let cmd_edit_then_test_then_read = format!(
        "cd '{wt}' && sed -i '' 's/test/x/' test/worker-cache.test.js && npm test > \"$TMPDIR/red.txt\" 2>&1; grep -E '^ok' \"$TMPDIR/red.txt\""
    );
    assert!(!unsandboxed.allows(
        Some(&run.wt),
        &req("Bash", json!({ "command": cmd_edit_then_test_then_read }))
    ));
}
