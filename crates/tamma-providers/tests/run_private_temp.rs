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

    fn policy(&self, sandbox_verified: bool, private_tmp_mounted: bool) -> ReadPolicy {
        ReadPolicy {
            dial: 75,
            worktree_edits: true,
            commands: vec![
                vec!["npm".into(), "test".into()],
                vec!["npm".into(), "run".into(), "lint".into()],
            ],
            scratch_dir: Some(self.scratch.clone()),
            sandbox_verified,
            private_tmp_mounted,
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
    let policy = run.policy(false, false);
    let scratch = run.scratch.display();

    // Shell reads & writes via $TMPDIR and via the literal resolved scratch_dir path inside state_root.
    for cmd in [
        "echo hi > \"$TMPDIR/new.txt\"".to_owned(),
        "cat \"$TMPDIR/out.txt\"".to_owned(),
        format!("echo hi > '{scratch}/new.txt'"),
        format!("cat '{scratch}/out.txt'"),
        format!("npm test > '{scratch}/red.txt' 2>&1"),
        "npm test > \"$TMPDIR/red.txt\" 2>&1".to_owned(),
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

    // Direct file tools (Read, Write, Edit, Grep, Glob, apply_patch) targeting resolved scratch_dir.
    for r in [
        req("Read", json!({ "file_path": format!("{scratch}/out.txt") })),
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
            "Grep",
            json!({ "path": format!("{scratch}"), "pattern": "ok", "glob": "*.txt" }),
        ),
        req(
            "Grep",
            json!({ "path": format!("{scratch}"), "pattern": "ok", "glob": ".env.example" }),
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

    // Direct non-shell tools MUST NOT expand `$TMPDIR`/`$TEMP`/`$TMP`.
    for r in [
        req("Read", json!({ "file_path": "$TMPDIR/out.txt" })),
        req(
            "Write",
            json!({ "file_path": "$TMPDIR/new.txt", "content": "x" }),
        ),
        req("Grep", json!({ "path": "$TMPDIR", "pattern": "ok" })),
        req("Glob", json!({ "path": "$TMPDIR", "pattern": "*.txt" })),
    ] {
        assert!(
            !policy.allows(Some(&run.wt), &r),
            "direct non-shell tool must not expand $TMPDIR: {r:?}"
        );
    }

    // Grep/Glob filter arguments targeting sensitive/secret files MUST hit fs.read.secrets (101)
    // and never auto-allow, even when `path` is inside the run or scratch_dir AND even when only
    // `.env.example` currently exists on disk.
    std::fs::write(run.scratch.join(".env.example"), "FOO=example\n").unwrap();
    for r in [
        req(
            "Grep",
            json!({ "path": format!("{scratch}"), "pattern": "KEY", "glob": ".env" }),
        ),
        req(
            "Grep",
            json!({ "path": format!("{scratch}"), "pattern": "KEY", "glob": ".env*" }),
        ),
        req(
            "Grep",
            json!({ "path": format!("{scratch}"), "pattern": "KEY", "glob": "*.pem" }),
        ),
        req(
            "Grep",
            json!({ "path": format!("{scratch}"), "pattern": "KEY", "glob": "**/.env*" }),
        ),
        req(
            "Grep",
            json!({ "path": format!("{scratch}"), "pattern": "KEY", "glob": "{.env,out.txt}" }),
        ),
        req(
            "Glob",
            json!({ "path": format!("{scratch}"), "pattern": ".env" }),
        ),
        req(
            "Glob",
            json!({ "path": format!("{scratch}"), "pattern": ".env*" }),
        ),
        req(
            "Glob",
            json!({ "path": format!("{scratch}"), "pattern": "**/.env*" }),
        ),
        req(
            "Glob",
            json!({ "path": format!("{scratch}"), "pattern": "*.pem" }),
        ),
        req(
            "Glob",
            json!({ "path": format!("{scratch}"), "pattern": "id_rsa" }),
        ),
    ] {
        let dec = policy.classify_decision("p", "r", Some(&run.wt), &r);
        assert_eq!(
            dec.action.primary.action_id, "fs.read.secrets",
            "Grep/Glob secret filter must classify as fs.read.secrets: {r:?}"
        );
        assert_eq!(dec.action.primary.level, Some(101));
        assert!(
            !policy.allows(Some(&run.wt), &r),
            "Grep/Glob secret filter must not auto-allow: {r:?}"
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
fn literal_tmp_requires_both_sandbox_verified_and_private_tmp_mounted() {
    let run = Run::new("private-temp-2");
    let unsandboxed = run.policy(false, false);
    let sandboxed_no_mount = run.policy(true, false);
    let sandboxed_mounted = run.policy(true, true);

    let tmp_requests = [
        req(
            "Bash",
            json!({ "command": "npm test > /tmp/tabby-red3.txt 2>&1" }),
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

    for (label, policy) in [
        ("unsandboxed", &unsandboxed),
        ("sandboxed_no_mount", &sandboxed_no_mount),
    ] {
        for r in &tmp_requests {
            assert!(
                !policy.allows(Some(&run.wt), r),
                "{label} policy MUST NOT auto-allow literal /tmp: {r:?}"
            );
        }
    }

    #[cfg(not(windows))]
    for r in &tmp_requests {
        assert!(
            sandboxed_mounted.allows(Some(&run.wt), r),
            "sandboxed + private_tmp_mounted policy should auto-allow literal /tmp: {r:?}"
        );
    }

    // Traversals escaping /tmp and secret Grep/Glob under /tmp MUST STILL ask even when mounted.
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
        req(
            "Grep",
            json!({ "path": "/tmp", "pattern": "KEY", "glob": ".env" }),
        ),
    ] {
        assert!(
            !sandboxed_mounted.allows(Some(&run.wt), &r),
            "traversal/secret under /tmp MUST NOT auto-allow even when mounted: {r:?}"
        );
    }
}

#[test]
fn tabby_red_temp_output_patterns_match_expected_sandbox_and_s1_rules() {
    let run = Run::new("tabby-patterns");
    std::fs::create_dir_all(run.wt.join("test")).unwrap();
    std::fs::write(run.wt.join("test/worker-cache.test.js"), "// test\n").unwrap();

    let unsandboxed = run.policy(false, false);
    let sandboxed_no_mount = run.policy(true, false);
    let sandboxed_mounted = run.policy(true, true);
    let wt = run.wt.display();
    let scratch = run.scratch.display();

    // Benchmark #21 pattern: git status/diff + npm test redirected to temp + echo exit + grep.
    // Because `test.run` is NOT in `S1_IN_RUN_ACTIONS`, chaining `npm test > ...; grep <file>`
    // stays S1-guarded (asks at 85) regardless of temp path, whereas running `npm test > <temp>`
    // without a trailing file-opening read allows with `$TMPDIR` (and with `/tmp` when mounted).
    let cmd21_tmp = format!(
        "cd '{wt}' && git status --short && git diff --stat --no-ext-diff && npm test > /tmp/tabby-red3.txt 2>&1; echo exit=$?; grep -E '^ok' /tmp/tabby-red3.txt"
    );
    let cmd21_tmpdir = format!(
        "cd '{wt}' && git status --short && git diff --stat --no-ext-diff && npm test > \"$TMPDIR/tabby-red3.txt\" 2>&1; echo exit=$?; grep -E '^ok' \"$TMPDIR/tabby-red3.txt\""
    );
    let cmd21_literal = format!(
        "cd '{wt}' && git status --short && git diff --stat --no-ext-diff && npm test > '{scratch}/tabby-red3.txt' 2>&1; echo exit=$?; grep -E '^ok' '{scratch}/tabby-red3.txt'"
    );
    for cmd in [&cmd21_tmp, &cmd21_tmpdir, &cmd21_literal] {
        assert!(!unsandboxed.allows(Some(&run.wt), &req("Bash", json!({ "command": cmd }))));
        assert!(!sandboxed_no_mount.allows(Some(&run.wt), &req("Bash", json!({ "command": cmd }))));
        assert!(!sandboxed_mounted.allows(Some(&run.wt), &req("Bash", json!({ "command": cmd }))));
    }

    // Separate test redirect without trailing file-opening read:
    let cmd21_split_tmp = format!(
        "cd '{wt}' && git status --short && git diff --stat --no-ext-diff && npm test > /tmp/tabby-red3.txt 2>&1"
    );
    let cmd21_split_tmpdir = format!(
        "cd '{wt}' && git status --short && git diff --stat --no-ext-diff && npm test > \"$TMPDIR/tabby-red3.txt\" 2>&1"
    );
    assert!(!unsandboxed.allows(
        Some(&run.wt),
        &req("Bash", json!({ "command": cmd21_split_tmp }))
    ));
    assert!(!sandboxed_no_mount.allows(
        Some(&run.wt),
        &req("Bash", json!({ "command": cmd21_split_tmp }))
    ));
    assert!(unsandboxed.allows(
        Some(&run.wt),
        &req("Bash", json!({ "command": cmd21_split_tmpdir }))
    ));
    #[cfg(not(windows))]
    assert!(sandboxed_mounted.allows(
        Some(&run.wt),
        &req("Bash", json!({ "command": cmd21_split_tmp }))
    ));

    // Benchmark #22 pattern: wc + grep on temp output.
    let cmd22_tmp =
        r#"wc -lc /tmp/tabby-red3.txt; grep -n "^tests\|failing tests:" /tmp/tabby-red3.txt"#;
    let cmd22_tmpdir = r#"wc -lc "$TMPDIR/tabby-red3.txt"; grep -n "^tests\|failing tests:" "$TMPDIR/tabby-red3.txt""#;
    assert!(!unsandboxed.allows(Some(&run.wt), &req("Bash", json!({ "command": cmd22_tmp }))));
    assert!(
        !sandboxed_no_mount.allows(Some(&run.wt), &req("Bash", json!({ "command": cmd22_tmp })))
    );
    assert!(unsandboxed.allows(
        Some(&run.wt),
        &req("Bash", json!({ "command": cmd22_tmpdir }))
    ));
    #[cfg(not(windows))]
    assert!(sandboxed_mounted.allows(Some(&run.wt), &req("Bash", json!({ "command": cmd22_tmp }))));

    // S1 safety check: editing a test file, then running npm test, then reading a file still asks
    // unsandboxed.
    let cmd_edit_then_test_then_read = format!(
        "cd '{wt}' && sed -i '' 's/test/x/' test/worker-cache.test.js && npm test > \"$TMPDIR/red.txt\" 2>&1; grep -E '^ok' \"$TMPDIR/red.txt\""
    );
    assert!(!unsandboxed.allows(
        Some(&run.wt),
        &req("Bash", json!({ "command": cmd_edit_then_test_then_read }))
    ));
}
