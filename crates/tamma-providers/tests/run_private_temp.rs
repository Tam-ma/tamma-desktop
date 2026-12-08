//! End-to-end `ReadPolicy` + `env_access` + `LaunchEnv` tests for per-run private temp folders
//! and sandboxed `/tmp` classification.
#![allow(clippy::disallowed_types)]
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
        tool_set: None,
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
    // Chaining `npm test > <temp>; grep <temp>` stays S1-guarded (asks at 85) without the
    // sandbox. Inside the verified sandbox the confirmed check's write into the run's temp
    // folder counts as an in-run write, so the read after it runs.
    let cmd21_tmp = format!(
        "cd '{wt}' && git status --short && git diff --stat --no-ext-diff && npm test > /tmp/tabby-red3.txt 2>&1; echo exit=$?; grep -E '^ok' /tmp/tabby-red3.txt"
    );
    let cmd21_tmpdir = format!(
        "cd '{wt}' && git status --short && git diff --stat --no-ext-diff && npm test > \"$TMPDIR/tabby-red3.txt\" 2>&1; echo exit=$?; grep -E '^ok' \"$TMPDIR/tabby-red3.txt\""
    );
    let cmd21_literal = format!(
        "cd '{wt}' && git status --short && git diff --stat --no-ext-diff && npm test > '{scratch}/tabby-red3.txt' 2>&1; echo exit=$?; grep -E '^ok' '{scratch}/tabby-red3.txt'"
    );
    let allows = |p: &ReadPolicy, cmd: &str| {
        p.allows(Some(&run.wt), &req("Bash", json!({ "command": cmd })))
    };
    // Without the sandbox the write-then-read floor holds for each.
    for cmd in [&cmd21_tmp, &cmd21_tmpdir, &cmd21_literal] {
        assert!(!allows(&unsandboxed, cmd), "{cmd}");
    }
    // Inside it the check's redirect into the run's own scratch folder (`$TMPDIR`, or its literal
    // path), then a read of it, runs. Inside the verified macOS or Linux sandbox the
    // write-then-read floor no longer applies at all (owner's rule, gridcalc v0.1.54), so the
    // `/tmp` line turns on where `/tmp` is: the shared one is a write outside the run and still
    // asks; the run's private mounted `/tmp` is its own temp output, and the line runs.
    // Only those sandboxes are proven to keep a link a part of the line makes from leading the
    // read out of the run: elsewhere the floor stays (the matcher's `s1_confined_by_sandbox`).
    let spared = cfg!(any(target_os = "macos", target_os = "linux"));
    assert!(!allows(&sandboxed_no_mount, &cmd21_tmp));
    assert_eq!(
        allows(&sandboxed_mounted, &cmd21_tmp),
        spared,
        "{cmd21_tmp}"
    );
    for sandboxed in [&sandboxed_no_mount, &sandboxed_mounted] {
        assert_eq!(allows(sandboxed, &cmd21_tmpdir), spared, "{cmd21_tmpdir}");
        assert_eq!(allows(sandboxed, &cmd21_literal), spared, "{cmd21_literal}");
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

#[cfg(unix)]
#[test]
fn mounted_tmp_read_translates_to_scratch_not_host_tmp_and_fails_closed_without_scratch() {
    use std::os::unix::fs::symlink;

    let run = Run::new("mounted-tmp-read");
    let mounted = run.policy(true, true);

    // Create a benign file on the HOST `/tmp`, and put an escaping symlink with the SAME name
    // inside `run.scratch`. `Read /tmp/<name>` must inspect `run.scratch/<name>`, NOT host `/tmp`.
    let host_benign = tempfile::Builder::new()
        .prefix("tamma-pr377-benign-")
        .tempfile_in("/tmp")
        .unwrap();
    let escape_name = host_benign.path().file_name().unwrap().to_string_lossy();
    std::fs::write(host_benign.path(), "benign on host\n").unwrap();
    symlink(
        run.outside.path().join("host.txt"),
        run.scratch.join(escape_name.as_ref()),
    )
    .unwrap();

    let escape_req = req(
        "Read",
        json!({ "file_path": format!("/tmp/{escape_name}") }),
    );
    let escape_dec = mounted.classify_decision("p", "r", Some(&run.wt), &escape_req);
    assert_eq!(escape_dec.action.primary.level, Some(101));
    assert!(escape_dec.action.primary.out_of_scope);
    assert!(escape_dec.action.primary.force_human);
    assert!(
        !mounted.allows(Some(&run.wt), &escape_req),
        "Read /tmp/<name> must catch escaping symlink inside scratch even when host /tmp/<name> is benign"
    );

    // Same setup for a symlink inside `run.scratch` pointing to a protected `.env` inside `scratch`.
    let host_benign_env = tempfile::Builder::new()
        .prefix("tamma-pr377-env-")
        .tempfile_in("/tmp")
        .unwrap();
    let env_alias_name = host_benign_env
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy();
    std::fs::write(host_benign_env.path(), "benign on host\n").unwrap();
    std::fs::write(run.scratch.join(".env"), "SECRET=1\n").unwrap();
    symlink(
        run.scratch.join(".env"),
        run.scratch.join(env_alias_name.as_ref()),
    )
    .unwrap();

    let env_req = req(
        "Read",
        json!({ "file_path": format!("/tmp/{env_alias_name}") }),
    );
    let env_dec = mounted.classify_decision("p", "r", Some(&run.wt), &env_req);
    assert_eq!(env_dec.action.primary.action_id, "fs.read.secrets");
    assert_eq!(env_dec.action.primary.level, Some(101));
    assert!(
        !mounted.allows(Some(&run.wt), &env_req),
        "Read /tmp/<alias> must catch symlink to scratch/.env even when host /tmp/<alias> is benign"
    );

    // Symlink + `..` traversal inside scratch (`scratch/dir_link -> outside/sub`, reading
    // `/tmp/dir_link/../host.txt`) must NOT lexically collapse away `dir_link`.
    let outside_sub = run.outside.path().join("sub");
    std::fs::create_dir_all(&outside_sub).unwrap();
    symlink(&outside_sub, run.scratch.join("dir_link")).unwrap();
    let dotdot_req = req("Read", json!({ "file_path": "/tmp/dir_link/../host.txt" }));
    let dotdot_dec = mounted.classify_decision("p", "r", Some(&run.wt), &dotdot_req);
    assert_eq!(dotdot_dec.action.primary.level, Some(101));
    assert!(dotdot_dec.action.primary.out_of_scope);
    assert!(dotdot_dec.action.primary.force_human);
    assert!(!mounted.allows(Some(&run.wt), &dotdot_req));

    // Conversely, a benign file inside `run.scratch` stays allowed even if host `/tmp/<name>` is
    // an unrelated symlink pointing outside.
    let host_link_path = std::path::PathBuf::from(format!(
        "/tmp/tamma-pr377-host-symlink-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&host_link_path);
    symlink(run.outside.path().join("host.txt"), &host_link_path).unwrap();
    struct RemoveOnDrop(std::path::PathBuf);
    impl Drop for RemoveOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = RemoveOnDrop(host_link_path.clone());
    let benign_name = host_link_path.file_name().unwrap().to_string_lossy();
    std::fs::write(run.scratch.join(benign_name.as_ref()), "safe\n").unwrap();
    let benign_req = req(
        "Read",
        json!({ "file_path": format!("/tmp/{benign_name}") }),
    );
    assert!(
        mounted.allows(Some(&run.wt), &benign_req),
        "Read /tmp/<benign> must inspect scratch rather than an unrelated host /tmp symlink"
    );

    // Without a validated scratch dir, `private_tmp_mounted: true` MUST fail closed (never read
    // host `/tmp` or classify `/tmp/...` as in-run).
    let mut no_scratch = run.policy(true, true);
    no_scratch.scratch_dir = None;
    let missing_req = req(
        "Read",
        json!({ "file_path": format!("/tmp/{escape_name}") }),
    );
    let missing_dec = no_scratch.classify_decision("p", "r", Some(&run.wt), &missing_req);
    assert_eq!(missing_dec.action.primary.action_id, "fs.read.outside");
    assert_eq!(missing_dec.action.primary.level, Some(90));
    assert!(missing_dec.action.primary.out_of_scope);
    assert!(!no_scratch.allows(Some(&run.wt), &missing_req));
}

#[cfg(unix)]
#[test]
fn mounted_tmp_grep_and_glob_preserve_dotdot_symlinks_and_fail_closed_without_scratch() {
    use std::os::unix::fs::symlink;

    let run = Run::new("mounted-tmp-search");
    let mounted = run.policy(true, true);

    // Symlink to an outside subdirectory: `/tmp/dir_link/..` resolves to `run.outside`, NOT
    // `run.scratch` — lexical collapse would hide the escape.
    let outside_sub = run.outside.path().join("sub");
    std::fs::create_dir_all(&outside_sub).unwrap();
    symlink(&outside_sub, run.scratch.join("dir_link")).unwrap();

    let mut mounted_100 = mounted.clone();
    mounted_100.dial = 100;
    for r in [
        req(
            "Grep",
            json!({ "path": "/tmp/dir_link/..", "pattern": "host" }),
        ),
        req(
            "Glob",
            json!({ "path": "/tmp/dir_link/..", "pattern": "*.txt" }),
        ),
    ] {
        let dec = mounted.classify_decision("p", "r", Some(&run.wt), &r);
        assert!(
            dec.action.primary.is_unknown() || dec.action.primary.level == Some(101),
            "symlink + .. escape out of mounted /tmp must fail closed as unknown/101: {r:?} -> {:?}",
            dec.action.primary
        );
        assert!(
            !mounted.allows(Some(&run.wt), &r) && !mounted_100.allows(Some(&run.wt), &r),
            "Grep/Glob /tmp/dir_link/.. must not auto-allow at any dial: {r:?}"
        );
    }

    // Internal symlink + `..` landing in a directory with `.env`: `/tmp/inner_link/..` resolves to
    // `scratch/secret_parent` (which holds `.env`), NOT `scratch` root.
    let secret_parent = run.scratch.join("secret_parent");
    let leaf = secret_parent.join("leaf");
    std::fs::create_dir_all(&leaf).unwrap();
    std::fs::write(secret_parent.join(".env"), "API_KEY=secret\n").unwrap();
    symlink(&leaf, run.scratch.join("inner_link")).unwrap();

    for r in [
        req(
            "Grep",
            json!({ "path": "/tmp/inner_link/..", "pattern": "API_KEY" }),
        ),
        req(
            "Glob",
            json!({ "path": "/tmp/inner_link/..", "pattern": "*" }),
        ),
    ] {
        let dec = mounted.classify_decision("p", "r", Some(&run.wt), &r);
        assert!(
            dec.action.primary.is_unknown() || dec.action.primary.level == Some(101),
            "internal symlink + .. into dir with .env must fail closed as unknown/101: {r:?} -> {:?}",
            dec.action.primary
        );
        assert!(
            !mounted.allows(Some(&run.wt), &r) && !mounted_100.allows(Some(&run.wt), &r),
            "Grep/Glob /tmp/inner_link/.. into dir with .env must not auto-allow: {r:?}"
        );
    }

    // Missing/invalid `scratch_dir` with `private_tmp_mounted: true` MUST fail closed (never
    // allow Grep/Glob without running a protection scan).
    let mut no_scratch = run.policy(true, true);
    no_scratch.scratch_dir = None;
    let mut no_scratch_100 = no_scratch.clone();
    no_scratch_100.dial = 100;
    for r in [
        req("Grep", json!({ "path": "/tmp", "pattern": "ok" })),
        req("Glob", json!({ "path": "/tmp", "pattern": "*.txt" })),
    ] {
        let dec = no_scratch.classify_decision("p", "r", Some(&run.wt), &r);
        assert!(
            dec.action.primary.is_unknown() || dec.action.primary.level.unwrap_or(0) >= 90,
            "missing scratch with private_tmp_mounted must fail closed: {r:?} -> {:?}",
            dec.action.primary
        );
        assert!(
            !no_scratch.allows(Some(&run.wt), &r) && !no_scratch_100.allows(Some(&run.wt), &r),
            "Grep/Glob /tmp without validated scratch must never auto-allow: {r:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn mounted_tmp_never_consults_host_tmp_for_matcher_scope_or_env_floor() {
    use std::os::unix::fs::symlink;

    struct RemoveOnDrop(Vec<std::path::PathBuf>);
    impl Drop for RemoveOnDrop {
        fn drop(&mut self) {
            for p in &self.0 {
                let _ = std::fs::remove_file(p);
            }
        }
    }

    let run = Run::new("mounted-tmp-env-floor");
    let mounted = run.policy(true, true);
    let pid = std::process::id();

    // (1) Host `/tmp` symlinks pointing to protected/secret targets (an `id_rsa` secret file,
    // Tamma's `state_root/tamma.db`, and Tamma's `state_root` dir) MUST NOT poison benign
    // `Read`, `Grep`, or `Glob` requests whose real targets in `run.scratch` are clean.
    let secret_ssh = run.outside.path().join(".ssh");
    std::fs::create_dir_all(&secret_ssh).unwrap();
    let fake_id_rsa = secret_ssh.join("id_rsa");
    std::fs::write(&fake_id_rsa, "PRIVATE KEY\n").unwrap();

    let host_to_secret = std::path::PathBuf::from(format!("/tmp/tamma-pr377-host-secret-{pid}"));
    let host_to_db = std::path::PathBuf::from(format!("/tmp/tamma-pr377-host-db-{pid}"));
    let host_to_state_dir =
        std::path::PathBuf::from(format!("/tmp/tamma-pr377-host-statedir-{pid}"));
    for p in [&host_to_secret, &host_to_db, &host_to_state_dir] {
        let _ = std::fs::remove_file(p);
    }
    let _cleanup = RemoveOnDrop(vec![
        host_to_secret.clone(),
        host_to_db.clone(),
        host_to_state_dir.clone(),
    ]);
    symlink(&fake_id_rsa, &host_to_secret).unwrap();
    symlink(STATE.join("tamma.db"), &host_to_db).unwrap();
    symlink(STATE.as_path(), &host_to_state_dir).unwrap();

    let secret_name = host_to_secret.file_name().unwrap().to_string_lossy();
    let db_name = host_to_db.file_name().unwrap().to_string_lossy();
    let dir_name = host_to_state_dir.file_name().unwrap().to_string_lossy();

    std::fs::write(run.scratch.join(secret_name.as_ref()), "clean file\n").unwrap();
    std::fs::write(run.scratch.join(db_name.as_ref()), "clean file\n").unwrap();
    let clean_dir = run.scratch.join(dir_name.as_ref());
    std::fs::create_dir_all(&clean_dir).unwrap();
    std::fs::write(clean_dir.join("note.txt"), "hello\n").unwrap();

    for r in [
        req(
            "Read",
            json!({ "file_path": format!("/tmp/{secret_name}") }),
        ),
        req("Read", json!({ "file_path": format!("/tmp/{db_name}") })),
        req(
            "Grep",
            json!({ "path": format!("/tmp/{dir_name}"), "pattern": "hello" }),
        ),
        req(
            "Glob",
            json!({ "path": format!("/tmp/{dir_name}"), "pattern": "*.txt" }),
        ),
    ] {
        assert!(
            !mounted.refused(Some(&run.wt), &r),
            "host /tmp symlink to protected/state target must NOT refuse benign scratch request: {r:?}"
        );
        assert!(
            mounted.allows(Some(&run.wt), &r),
            "host /tmp symlink to protected/state target must NOT block benign scratch request: {r:?}"
        );
    }

    // (2) Symlinks inside `run.scratch` pointing to Tamma's protected state root MUST trigger
    // the environment floor's hard refusal for `Read`, `Grep`, and `Glob` on `/tmp/<name>`
    // (including `<symlink>/..` traversals).
    let state_sub = STATE.join("sub-probe");
    std::fs::create_dir_all(&state_sub).unwrap();
    symlink(STATE.join("tamma.db"), run.scratch.join("to_state_db")).unwrap();
    symlink(STATE.as_path(), run.scratch.join("to_state_dir")).unwrap();
    symlink(&state_sub, run.scratch.join("to_state_sub")).unwrap();

    for r in [
        req("Read", json!({ "file_path": "/tmp/to_state_db" })),
        req(
            "Grep",
            json!({ "path": "/tmp/to_state_dir", "pattern": "sqlite" }),
        ),
        req(
            "Glob",
            json!({ "path": "/tmp/to_state_dir", "pattern": "*" }),
        ),
        req(
            "Grep",
            json!({ "path": "/tmp/to_state_sub/..", "pattern": "sqlite" }),
        ),
        req(
            "Glob",
            json!({ "path": "/tmp/to_state_sub/..", "pattern": "*" }),
        ),
    ] {
        assert!(
            mounted.refused(Some(&run.wt), &r),
            "scratch symlink into Tamma state root must trigger env_access hard refusal: {r:?}"
        );
        let dec = mounted.classify_decision("p", "r", Some(&run.wt), &r);
        assert!(
            dec.action.additional.iter().any(|e| e.refused),
            "decision must carry refused env_access floor entry: {r:?} -> {:?}",
            dec.action.additional
        );
        assert!(!mounted.allows(Some(&run.wt), &r));
    }

    // (3) With `scratch_dir: None` and `private_tmp_mounted: true`, even when host `/tmp/<name>`
    // symlinks to Tamma's state root, we fail closed directly without canonicalizing host `/tmp`.
    let mut no_scratch = run.policy(true, true);
    no_scratch.scratch_dir = None;
    let mut no_scratch_100 = no_scratch.clone();
    no_scratch_100.dial = 100;
    for r in [
        req("Read", json!({ "file_path": format!("/tmp/{db_name}") })),
        req(
            "Grep",
            json!({ "path": format!("/tmp/{dir_name}"), "pattern": "x" }),
        ),
        req(
            "Glob",
            json!({ "path": format!("/tmp/{dir_name}"), "pattern": "*" }),
        ),
    ] {
        assert!(
            !no_scratch.allows(Some(&run.wt), &r) && !no_scratch_100.allows(Some(&run.wt), &r),
            "missing scratch must fail closed at every dial: {r:?}"
        );
        assert!(
            no_scratch.floor_holds(Some(&run.wt), &r),
            "missing scratch must hold on floor without touching host /tmp: {r:?}"
        );
        assert!(
            !no_scratch.refused(Some(&run.wt), &r),
            "missing scratch must NOT inspect host /tmp symlink: {r:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn grep_pattern_matching_tmp_stays_in_repo_and_multitarget_patch_preserves_state_refusal() {
    let run = Run::new("mounted-tmp-grep-and-patch");
    let mounted = run.policy(true, true);
    let mut no_scratch = run.policy(true, true);
    no_scratch.scratch_dir = None;

    // (a) `Grep` searching the repo worktree for regex pattern `"/tmp/foo"` must NOT rewrite
    // `pattern` or treat `.` as a mounted scratch path.
    for (label, policy) in [("with_scratch", &mounted), ("without_scratch", &no_scratch)] {
        for r in [
            req("Grep", json!({ "pattern": "/tmp/foo" })),
            req("Grep", json!({ "path": ".", "pattern": "/tmp/foo" })),
        ] {
            assert!(
                policy.in_scope(Some(&run.wt), &r),
                "{label}: Grep with pattern /tmp/foo must stay in scope: {r:?}"
            );
            assert!(
                !policy.refused(Some(&run.wt), &r),
                "{label}: Grep with pattern /tmp/foo must not be refused: {r:?}"
            );
            assert!(
                policy.allows(Some(&run.wt), &r),
                "{label}: Grep with pattern /tmp/foo in repo must auto-allow: {r:?}"
            );
        }
    }

    // (b) Multi-target `apply_patch` touching `/tmp/a` (with missing scratch) AND
    // `state_root/tamma.db` MUST still trigger the `env_access` hard refusal rather than
    // downgrading to human approval.
    let db = STATE.join("tamma.db").to_string_lossy().into_owned();
    for patch in [
        req(
            "apply_patch",
            json!({
                "changes": [
                    { "path": "/tmp/a", "kind": {} },
                    { "path": db, "kind": {} }
                ]
            }),
        ),
        req(
            "apply_patch",
            json!({
                "changes": [
                    { "path": "/tmp/a", "kind": { "move_path": STATE.join("tamma.db") } }
                ]
            }),
        ),
    ] {
        assert!(
            no_scratch.refused(Some(&run.wt), &patch),
            "multi-target apply_patch touching /tmp/a + state_root/tamma.db must be hard-refused: {patch:?}"
        );
        let dec = no_scratch.classify_decision("p", "r", Some(&run.wt), &patch);
        assert!(
            dec.action.additional.iter().any(|e| e.refused),
            "decision must carry refused env_access floor entry: {patch:?} -> {:?}",
            dec.action.additional
        );
        assert!(!no_scratch.allows(Some(&run.wt), &patch));
    }

    // (c) Single-target write / apply_patch touching `/tmp/a` with missing scratch uses the valid
    // matrix action id `"fs.write.outside"` (never nonexistent `"fs.edit.outside"`).
    for r in [
        req("Write", json!({ "file_path": "/tmp/a", "content": "x" })),
        req(
            "apply_patch",
            json!({ "changes": [{ "path": "/tmp/a", "kind": {} }] }),
        ),
    ] {
        let dec = no_scratch.classify_decision("p", "r", Some(&run.wt), &r);
        assert_eq!(
            dec.action.primary.action_id, "fs.write.outside",
            "missing-scratch write fallback must use matrix id fs.write.outside: {r:?}"
        );
        assert!(dec.action.primary.out_of_scope);
        assert!(!no_scratch.allows(Some(&run.wt), &r));
    }
}
