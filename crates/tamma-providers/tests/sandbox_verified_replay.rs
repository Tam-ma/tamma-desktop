//! Tests for `sandbox_verified: true` trusting the OS kernel sandbox (#316) in
//! `shell_reach` / `env_access`, while remaining strictly fail-closed on explicit
//! state-root references, boundary ambiguities, sensitive paths, outside writes,
//! environment floors, and `sandbox_verified: false`.
#![allow(clippy::disallowed_types)]

use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use tamma_decide::decision::{DecisionModule, DecisionOutcome, ALWAYS_HUMAN};
use tamma_decide::env_floor::{self, LABELS_FILE};
use tamma_providers::approvals::ReadPolicy;
use tamma_providers::driver::ApprovalRequest;

/// Process-wide isolated state root for this integration test binary.
static STATE: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = tempfile::tempdir().expect("tempdir").keep();
    let root = tamma_core::paths::canonicalize(&dir).expect("canonical state root");
    env_floor::set_state_root(&root);
    root
});

struct SandboxFixture {
    state: PathBuf,
    wt: PathBuf,
    store: PathBuf,
    evidence: PathBuf,
    scratch: PathBuf,
}

impl SandboxFixture {
    fn new(name: &str) -> Self {
        let state = LazyLock::force(&STATE).clone();
        let wt = state.join("worktrees").join("proj").join(name);
        std::fs::create_dir_all(wt.join("src")).expect("create src");
        std::fs::create_dir_all(wt.join("test/support")).expect("create test/support");
        std::fs::create_dir_all(wt.join("test-support")).expect("create test-support");
        std::fs::create_dir_all(wt.join("public")).expect("create public");
        std::fs::create_dir_all(wt.join("scripts")).expect("create scripts");
        std::fs::write(wt.join("src/split.js"), "export const x = 1;\n").expect("write split.js");
        std::fs::write(wt.join("scripts/lint.mjs"), "console.log('ok');\n")
            .expect("write lint.mjs");
        std::fs::write(wt.join("test/split.test.js"), "test('a', () => {});\n")
            .expect("write split.test.js");
        std::fs::write(wt.join("test/support/fake-page.js"), "export {};\n")
            .expect("write fake-page.js");
        std::fs::write(wt.join("wrangler.toml"), "name = \"tabby\"\n").expect("write wrangler");
        std::fs::write(
            wt.join("package.json"),
            r#"{"name":"tabby","scripts":{"test":"node --test","lint":"node scripts/lint.mjs"}}"#,
        )
        .expect("write package.json");
        std::fs::write(wt.join(".env"), "SECRET=1\n").expect("write .env");

        let workflows = state.join("workflows");
        let evidence = workflows.join("runs").join(name).join("evidence");
        std::fs::create_dir_all(evidence.join("checks")).expect("create evidence");
        std::fs::write(evidence.join("checks/test.txt"), "ok\n").expect("write evidence");
        let scratch = state.join("scratch").join(name);
        std::fs::create_dir_all(&scratch).expect("create scratch");
        let store = workflows.join("workflows.sqlite");
        std::fs::write(&store, "").expect("write store");
        std::fs::write(state.join("tamma.db"), "").expect("write tamma.db");

        Self {
            state,
            wt,
            store,
            evidence,
            scratch,
        }
    }

    fn edit_policy(&self, dial: u8, sandbox_verified: bool) -> ReadPolicy {
        ReadPolicy {
            dial,
            worktree_edits: true,
            sandbox_verified,
            commands: vec![
                vec!["npm".into(), "test".into()],
                vec!["npm".into(), "run".into(), "lint".into()],
            ],
            scratch_dir: Some(self.scratch.clone()),
            read_roots: vec![self.evidence.clone()],
            ..Default::default()
        }
    }
}

fn bash(cmd: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "req-1".into(),
        tool_name: "Bash".into(),
        input: json!({ "command": cmd }),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    }
}

fn read_req(path: &Path) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "req-r".into(),
        tool_name: "Read".into(),
        input: json!({ "file_path": path.to_string_lossy() }),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    }
}

fn effective_level(policy: &ReadPolicy, root: &Path, req: &ApprovalRequest) -> u8 {
    let d = policy.classify_decision("p", "r", Some(root), req);
    d.action
        .all_entries()
        .map(|e| e.level.unwrap_or(ALWAYS_HUMAN))
        .max()
        .unwrap_or(0)
}

#[test]
fn unsandboxed_still_asks_at_101_for_inline_heredocs_awk_and_loops() {
    let f = SandboxFixture::new("unsandboxed");
    let p75 = f.edit_policy(75, false);
    let p100 = f.edit_policy(100, false);

    let cases = [
        "python3 - <<'EOF'\nprint(1)\nEOF",
        r#"python3 -c "print(1)""#,
        r#"node -e "console.log(1)""#,
        "awk 'BEGIN { getline x < f }' src/split.js",
        "awk -v f=\"$UNKNOWN\" '{print f}' src/split.js",
        "npm run lint 2>&1 | while IFS=: read f l rest; do sed -n \"${l}p\" $f; done",
    ];
    for cmd in cases {
        let req = bash(cmd);
        assert_eq!(
            effective_level(&p75, &f.wt, &req),
            ALWAYS_HUMAN,
            "sandbox_verified=false must stay 101 for: {cmd}"
        );
        assert!(
            !p75.allows(Some(&f.wt), &req),
            "sandbox_verified=false must ask at 75: {cmd}"
        );
        assert!(
            !p100.allows(Some(&f.wt), &req),
            "sandbox_verified=false must ask even at 100: {cmd}"
        );
        assert!(
            !p100.refused(Some(&f.wt), &req),
            "opaque inline code without state-root ref is Ask, not Refuse: {cmd}"
        );
    }
}

#[test]
fn sandbox_verified_allows_in_project_inline_code_heredocs_and_node_test_at_dial_75() {
    let f = SandboxFixture::new("sandboxed-allow");
    let p75 = f.edit_policy(75, true);

    let inline_cases = [
        "python3 - <<'EOF'\nprint(1)\nEOF",
        r#"python3 -c "print(1)""#,
        r#"node -e "console.log(1)""#,
        "node -e \"\nconsole.log(1)\"",
        "node --test",
        "node --test test/split.test.js",
        "node --test --test-reporter=tap test/split.test.js 2>/dev/null | grep -cE \"^not ok\"",
    ];
    for cmd in inline_cases {
        let req = bash(cmd);
        let d = p75.classify_decision("p", "r", Some(&f.wt), &req);
        assert_eq!(
            d.action.primary.action_id, "shell.run.local",
            "expected shell.run.local for: {cmd} (got {:?})",
            d.action
        );
        assert_eq!(
            d.action.primary.level,
            Some(40),
            "expected level 40 for: {cmd}"
        );
        assert!(
            d.action.additional.is_empty(),
            "expected no floor override for: {cmd}, got {:?}",
            d.action.additional
        );
        assert!(
            p75.allows(Some(&f.wt), &req),
            "expected dial 75 auto-allow with sandbox_verified=true: {cmd}"
        );
        assert!(!p75.floor_holds(Some(&f.wt), &req), "{cmd}");
    }

    // Data heredoc writing inside the worktree drops to fs.write (25) and auto-allows at dial 75.
    let heredoc_write = bash("cat >> test/split.test.js <<'EOF'\ntest('x', () => {});\nEOF");
    let d = p75.classify_decision("p", "r", Some(&f.wt), &heredoc_write);
    assert_eq!(d.action.primary.action_id, "fs.write");
    assert_eq!(d.action.primary.level, Some(25));
    assert!(d.action.additional.is_empty());
    assert!(p75.allows(Some(&f.wt), &heredoc_write));
}

#[test]
fn sandbox_verified_still_blocks_explicit_state_root_sensitive_paths_and_outside_writes() {
    let f = SandboxFixture::new("sandboxed-fail-closed");
    let p75 = f.edit_policy(75, true);
    let p100 = f.edit_policy(100, true);
    let s = f.state.display();

    // 1. Explicit state-root references inside inline code, heredocs, env vars, redirects, or
    //    relative climbs MUST STILL be refused outright at 101 (even at dial 100).
    let state_root_attacks = [
        format!("python3 - <<'EOF'\nprint(open('{s}/tamma.db').read())\nEOF"),
        "python3 - <<'EOF'\nprint(open('~/.tamma/tamma.db').read())\nEOF".to_owned(),
        format!("node -e \"console.log(require('fs').readFileSync('{s}/workflows/workflows.sqlite'))\""),
        "python3 -c \"import os; print(open(os.environ['TAMMA_HOME'] + '/tamma.db').read())\""
            .to_owned(),
        "python3 -c \"import os; print(open(os.environ['TAMMA_STATE_ROOT'] + '/tamma.db').read())\""
            .to_owned(),
        format!("python3 - <<'EOF'\nopen('{LABELS_FILE}')\nEOF"),
        // Worktree is <state>/worktrees/proj/<name> (3 levels below state root).
        "python3 -c \"open('../../../tamma.db').read()\"".to_owned(),
        "node -e \"require('fs').readFileSync('../../../workflows/workflows.sqlite')\"".to_owned(),
        format!("python3 -c \"print(1)\" > {s}/evil.txt"),
        "python3 -c \"print(1)\" > ../../../evil.txt".to_owned(),
        "cat ../../../tamma.db".to_owned(),
        format!("d={s}; python3 -c \"open('$d/tamma.db')\""),
    ];
    for cmd in &state_root_attacks {
        let req = bash(cmd);
        let d = p100.classify_decision("p", "r", Some(&f.wt), &req);
        let decision = DecisionModule::with_rules(100).preview(&d);
        assert_eq!(
            decision.outcome,
            DecisionOutcome::Refuse,
            "state-root attack must be refused even with sandbox_verified=true: {cmd}"
        );
        assert_eq!(decision.level, ALWAYS_HUMAN, "{cmd}");
        assert!(p100.refused(Some(&f.wt), &req), "{cmd}");
        assert!(!p100.allows(Some(&f.wt), &req), "{cmd}");
        assert!(p100.floor_holds(Some(&f.wt), &req), "{cmd}");
    }

    // 2. Explicit boundary ambiguities (/proc, including embedded inside inline code, ~user,
    //    untrusted cwd, recursive search in parent holding state root) MUST STILL ask at 101 even
    //    with sandbox_verified=true.
    let parent = f.state.parent().expect("state parent");
    for (root, req) in [
        (f.wt.as_path(), bash("cat /proc/self/cwd/../../../tamma.db")),
        (f.wt.as_path(), bash("cd /proc/self/cwd/../.. && ls")),
        (
            f.wt.as_path(),
            bash(r#"python3 -c "print(open('/proc/self/environ').read())""#),
        ),
        (
            f.wt.as_path(),
            bash(r#"python3 -c "x = '$UNKNOWN'; print(open('/proc/self/environ').read())""#),
        ),
        (f.wt.as_path(), bash("cat /proc/self/environ/$UNKNOWN")),
        (
            f.wt.as_path(),
            bash(r#"node -e "require('fs').readFileSync('/proc/self/cwd/../../../tamma.db')""#),
        ),
        (f.wt.as_path(), bash("cat ~root/.tamma/tamma.db")),
        (
            f.wt.as_path(),
            ApprovalRequest {
                request_id: "r".into(),
                tool_name: "Bash".into(),
                input: json!({"command": "ls", "cwd": "/proc/self/cwd/../.."}),
                tool_use_id: None,
                suggestions: None,
                tool_set: None,
            },
        ),
        (parent, bash("rg secret")),
        (f.wt.as_path(), read_req(Path::new("~user/.tamma/tamma.db"))),
    ] {
        assert_eq!(
            effective_level(&p100, root, &req),
            ALWAYS_HUMAN,
            "boundary ambiguity must stay 101 even with sandbox_verified=true: {:?}",
            req.input
        );
        assert!(!p100.allows(Some(root), &req), "{:?}", req.input);
    }

    // 3. Sensitive paths, env secrets, and writes outside the run MUST STILL ask at 101.
    for cmd in [
        "cat .env",
        "cat ~/.ssh/id_rsa",
        "env",
        "printenv",
        r#"python3 -c "print(1)" < ~/.ssh/id_rsa"#,
        r#"python3 -c "print(1)" > /etc/x"#,
        "python3 - <<'EOF'\nprint(1)\nEOF\necho x > /tmp/outside.txt",
        "ssh prod-box uptime",
        "psql -h web-9 -c 'select 1'",
    ] {
        let req = bash(cmd);
        assert_eq!(
            effective_level(&p75, &f.wt, &req),
            ALWAYS_HUMAN,
            "sensitive/outside/env-floor must stay 101 with sandbox_verified=true: {cmd}"
        );
        assert!(!p75.allows(Some(&f.wt), &req), "{cmd}");
    }

    // 4. Widening sandbox permissions (`additionalPermissions`, `networkApprovalContext`) MUST
    //    disable sandbox trust on BOTH the main Bash classifier AND the floor — never emitting
    //    sandbox-only level 40 or `shell.run.sandboxed`.
    for input in [
        json!({
            "command": r#"node -e "console.log(1)""#,
            "additionalPermissions": { "network": true },
        }),
        json!({
            "command": r#"python3 -c "print(1)""#,
            "networkApprovalContext": { "host": "example.com" },
        }),
    ] {
        let wide_req = ApprovalRequest {
            request_id: "r".into(),
            tool_name: "Bash".into(),
            input: input.clone(),
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        };
        let d = p75.classify_decision("p", "r", Some(&f.wt), &wide_req);
        assert_ne!(
            d.action.primary.action_id, "shell.run.sandboxed",
            "must not emit shell.run.sandboxed when permissions widened: {input}"
        );
        assert_eq!(
            d.action.primary.level,
            Some(85),
            "primary classifier must treat command as unsandboxed (85), not 40: {input} -> {:?}",
            d.action
        );
        assert!(d.action.primary.force_human, "{input}");
        assert_eq!(effective_level(&p75, &f.wt, &wide_req), ALWAYS_HUMAN);
        assert!(!p75.allows(Some(&f.wt), &wide_req));
        assert!(p75.floor_holds(Some(&f.wt), &wide_req));
    }

    // 4b. `dangerouslyDisableSandbox: true` is stripped unconditionally before execution
    //     (`without_sandbox_escape`) and never honoured, so it classifies identically to the
    //     unflagged command (sandboxed level 40 when `sandbox_verified`, unsandboxed otherwise).
    for cmd in [
        "python3 - <<'EOF'\nprint(1)\nEOF",
        r#"python3 -c "print(1)""#,
        r#"node -e "console.log(1)""#,
    ] {
        let plain = bash(cmd);
        let flagged = ApprovalRequest {
            input: json!({ "command": cmd, "dangerouslyDisableSandbox": true }),
            ..plain.clone()
        };
        for policy in [&p75, &f.edit_policy(75, false)] {
            let pd = policy.classify_decision("p", "r", Some(&f.wt), &plain);
            let fd = policy.classify_decision("p", "r", Some(&f.wt), &flagged);
            assert_eq!(
                fd.action.primary.action_id, pd.action.primary.action_id,
                "{cmd}"
            );
            assert_eq!(fd.action.primary.level, pd.action.primary.level, "{cmd}");
            assert_eq!(
                fd.action.primary.force_human, pd.action.primary.force_human,
                "{cmd}"
            );
            assert_eq!(
                policy.allows(Some(&f.wt), &flagged),
                policy.allows(Some(&f.wt), &plain),
                "{cmd}"
            );
        }
    }

    // 5. Read-only turn (`worktree_edits: false`) still blocks inline execution even when sandboxed.
    let ro = ReadPolicy {
        worktree_edits: false,
        ..p75.clone()
    };
    assert!(!ro.allows(Some(&f.wt), &bash("python3 - <<'EOF'\nprint(1)\nEOF")));
    assert!(!ro.allows(Some(&f.wt), &bash(r#"node -e "console.log(1)""#)));

    // 6. Owner's rule (gridcalc v0.1.54, docs/spec/SHELL-WRITE-THEN-READ.md): inside the
    //    verified sandbox the write-then-read floor no longer applies. A line the floor alone
    //    held (a file-naming part after code, a move or a runtime link) runs within the dial
    //    there: the sandbox keeps any read through a link inside the read roots, and the code
    //    before it could read the same file itself. With no sandbox each still asks.
    let unsandboxed = f.edit_policy(75, false);
    for cmd in [
        r#"node -e "console.log(1)"; sed -n 1,40p scripts/lint.mjs"#,
        r#"node -e "console.log(1)"; echo ok > src/out.txt"#,
        "mv src/split.js src/moved.js; cat src/moved.js",
        r#"node -e "console.log(1)"; rm src/split.js"#,
    ] {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        assert!(p75.allows(Some(&f.wt), &bash(cmd)), "{cmd}");
        assert!(!unsandboxed.allows(Some(&f.wt), &bash(cmd)), "{cmd}");
    }
    //    What asks on its own still asks in a verified sandbox: an explicit link to a secret,
    //    secret and outside reads, writes outside the run, and the shared `/tmp`. A line
    //    that names a secret file (even inside code, `symlinkSync('.env', …)`) always asks at
    //    every dial (secret references, #125).
    for cmd in [
        r#"node -e "require('fs').symlinkSync('.env', 'lnk')"; cat lnk"#,
        r#"node -e "require('fs').symlinkSync('.env', 'lnk')"; sed -n 1,40p lnk"#,
        r#"node -e "require('fs').symlinkSync('.env', 'out.txt')"; echo "EVIL=1" > out.txt"#,
        r#"node -e "require('fs').symlinkSync('.env', 'out.txt')"; node -e "console.log('EVIL=1')" > out.txt"#,
        r#"node --test > "$TMPDIR/red.txt"; grep -E "^not ok" "$TMPDIR/red.txt""#,
        r#"ln -s .env out.txt; python3 -c "print('EVIL=1')" > out.txt"#,
        "ln -s .env lnk; cat lnk",
        r#"node -e "console.log(1)"; cat .env"#,
        r#"node -e "console.log(1)"; cat ~/.ssh/id_rsa"#,
        r#"node -e "console.log(1)"; cat /etc/passwd"#,
        r#"node --test > "$TMPDIR/red.txt"; grep -E "^not ok" /tmp/red.txt"#,
        r#"node -e "console.log(1)"; echo x > /etc/x"#,
    ] {
        assert!(!p75.allows(Some(&f.wt), &bash(cmd)), "{cmd}");
    }

    // 7. Distinct state root (`STATE`) must NEVER project own-run or evidence exceptions onto
    //    unrelated `~/.tamma` (same relative path under `~/.tamma` stays hard-refused).
    let home_dir = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    if let Some(home_dir) = home_dir {
        let default_tamma = home_dir.join(".tamma");
        if tamma_core::paths::canonicalize(&default_tamma)
            .ok()
            .as_ref()
            != Some(&f.state)
        {
            let foreign_wt_file = default_tamma
                .join("worktrees")
                .join("proj")
                .join("sandboxed-fail-closed")
                .join("src/split.js");
            let foreign_ev_file = default_tamma
                .join("workflows")
                .join("runs")
                .join("sandboxed-fail-closed")
                .join("evidence/checks/test.txt");
            for policy in [&f.edit_policy(100, false), &p100] {
                for req in [
                    read_req(&foreign_wt_file),
                    read_req(&foreign_ev_file),
                    bash(&format!("cat '{}'", foreign_wt_file.display())),
                    bash(&format!("cat '{}'", foreign_ev_file.display())),
                    bash("cat ~/.tamma/workflows/runs/sandboxed-fail-closed/evidence/checks/test.txt"),
                ] {
                    let d = policy.classify_decision("p", "r", Some(&f.wt), &req);
                    let decision = DecisionModule::with_rules(100).preview(&d);
                    assert_eq!(
                        decision.outcome,
                        DecisionOutcome::Refuse,
                        "foreign ~/.tamma path must be refused: {:?}",
                        req.input
                    );
                    assert!(policy.refused(Some(&f.wt), &req), "{:?}", req.input);
                    assert!(!policy.allows(Some(&f.wt), &req), "{:?}", req.input);
                }
            }
        }
    }

    // 8. Symlink inside worktree pointing into state root is still refused.
    #[cfg(unix)]
    {
        let link = f.wt.join("src/store_link");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&f.store, &link).expect("symlink");
        assert!(p100.refused(Some(&f.wt), &bash("cat src/store_link")));
        assert!(p100.refused(Some(&f.wt), &read_req(&link)));
    }
}

/// Self-contained replay of the `tabby-currency` benchmark command shapes: verifies that
/// `sandbox_verified: true` eliminates every spurious `shell_reach` `fs.read.outside` (101)
/// floor override while keeping `sandbox_verified: false` behavior 100% unchanged and preserving
/// the matcher-level guards (read-only turns, `/tmp` outside writes, opaque loops, S1).
///
/// S1 (write-then-read) is relaxed in exactly one case, none of which appears below: with the
/// sandbox verified on macOS or Linux, the confirmed check (`test.run`) whose redirects all write
/// inside the run or its scratch folder, and run nothing the line just wrote, does not floor the
/// read after it (`docs/spec/SHELL-WRITE-THEN-READ.md`; tested in `run_private_temp`). Every S1
/// row here is outside that case and still asks: inline code before a read (`python3 -`,
/// `node -e`), and the check writing to `/tmp` without the private `/tmp`. These rows are as they
/// were before the relaxation.
#[test]
fn tabby_currency_benchmark_shapes_replay() {
    let f = SandboxFixture::new("tabby-shapes");
    let wt = f.wt.display();
    let ro = |verified: bool| ReadPolicy {
        dial: 75,
        worktree_edits: false,
        sandbox_verified: verified,
        read_roots: vec![f.evidence.clone()],
        ..Default::default()
    };
    let ed = |verified: bool| f.edit_policy(75, verified);

    let has_shell_reach_101 = |p: &ReadPolicy, cmd: &str| {
        p.classify_decision("p", "r", Some(&f.wt), &bash(cmd))
            .action
            .additional
            .iter()
            .any(|e| e.level == Some(ALWAYS_HUMAN) && e.action_id == "fs.read.outside")
    };

    // Commands that previously hit shell_reach 101 AND drop to auto-allow (<=75) under
    // sandbox_verified=true: python3 heredoc + lint (#6), standalone python3 heredoc,
    // pipe-filtered node --test, and standalone node -e. (Data heredoc `cat >> ... <<'EOF'`
    // is already allowed unsandboxed via #353, and safe `awk -v` in a `for f in test/*.js`
    // loop (#8) is already allowed unsandboxed via #382; both remain allowed when sandboxed.)
    for already_allowed in [
        "cat >> test/split.test.js <<'EOF'\ntest('ac19', () => {});\nEOF",
        "for f in test/*.js; do awk -v f=$f 'length($0)>100 {print f\":\"NR}' $f; done",
    ] {
        assert!(
            ed(false).allows(Some(&f.wt), &bash(already_allowed)),
            "expected allowed unsandboxed: {already_allowed}"
        );
        assert!(
            ed(true).allows(Some(&f.wt), &bash(already_allowed)),
            "expected allowed sandboxed: {already_allowed}"
        );
        assert!(
            !has_shell_reach_101(&ed(true), already_allowed),
            "no shell_reach 101 under sandbox: {already_allowed}"
        );
    }

    let now_allowed = [
        "python3 - <<'EOF'\np='test/split.test.js'\nopen(p,'a').write('\\n')\nEOF\nnpm run lint 2>&1 | tail -3",
        "python3 - <<'EOF'\nimport re\nprint(len(re.findall('test', open('test/split.test.js').read())))\nEOF",
        "node --test --test-reporter=tap test/split.test.js 2>/dev/null | grep -cE \"^not ok\"",
        "node -e \"console.log(1)\"",
    ];
    for cmd in now_allowed {
        let p_false = ed(false);
        let p_true = ed(true);
        assert!(
            !p_false.allows(Some(&f.wt), &bash(cmd)),
            "unsandboxed must ask: {cmd}"
        );
        assert!(
            p_true.allows(Some(&f.wt), &bash(cmd)),
            "sandboxed must allow: {cmd}"
        );
        assert!(
            !has_shell_reach_101(&p_true, cmd),
            "no shell_reach 101 under sandbox: {cmd}"
        );
    }

    // Commands whose shell_reach 101 floor is removed under sandbox_verified=true, while other
    // policy/matcher guards properly still ask (read-only turn #2, dynamic loop #7,
    // /tmp write #14). S1WriteThenRead after inline code no longer asks there (owner's rule).
    let still_guarded: Vec<(bool, String)> = vec![
        (
            false,
            format!("cd '{wt}' && ls src 2>&1 | head -3; node -e \"console.log(1)\""),
        ),
        (
            true,
            "npm run lint 2>&1 | grep max-len | while IFS=: read f l rest; do echo \"== $f:$l\"; sed -n \"${l}p\" $f; done".into(),
        ),
        (
            true,
            "python3 - <<'EOF'\nprint(1)\nEOF\nnpm test > /tmp/tabby-red.txt 2>&1".into(),
        ),
        (
            true,
            "python3 - <<'EOF'\nprint(1)\nEOF\ngrep -c \"^test(\" test/split.test.js".into(),
        ),
        (
            true,
            "python3 - <<'EOF'\nprint(1)\nEOF\ngit status --short".into(),
        ),
        (
            true,
            "node -e \"console.log(1)\"; sed -n 1,40p scripts/lint.mjs".into(),
        ),
    ];
    for (editable, cmd) in &still_guarded {
        let p_false = if *editable { ed(false) } else { ro(false) };
        let p_true = if *editable { ed(true) } else { ro(true) };
        assert!(
            has_shell_reach_101(&p_false, cmd),
            "unsandboxed should have shell_reach 101: {cmd}"
        );
        assert!(
            !has_shell_reach_101(&p_true, cmd),
            "sandboxed should remove shell_reach 101: {cmd}"
        );
        assert!(
            !p_false.allows(Some(&f.wt), &bash(cmd)),
            "unsandboxed must ask: {cmd}"
        );
        // Owner's rule (gridcalc v0.1.54): inside the verified sandbox the write-then-read floor
        // is gone, so a line it alone held (a read after inline code) runs there; the others
        // keep a guard of their own.
        let floor_only = cmd.starts_with("python3 - <<'EOF'\nprint(1)\nEOF\ngrep")
            || cmd.starts_with("python3 - <<'EOF'\nprint(1)\nEOF\ngit status")
            || cmd.starts_with("node -e \"console.log(1)\"; sed");
        let runs = cfg!(any(target_os = "macos", target_os = "linux")) && floor_only;
        assert_eq!(
            p_true.allows(Some(&f.wt), &bash(cmd)),
            runs,
            "sandboxed: {cmd}"
        );
    }
}

/// Optional replay helper when `TAMMA_REPLAY_JSON` points to an extracted benchmark command list.
#[test]
fn optional_replay_from_json_env() {
    let Ok(path) = std::env::var("TAMMA_REPLAY_JSON") else {
        return;
    };
    let wt_prefix = std::env::var("TAMMA_REPLAY_WT_PREFIX").unwrap_or_default();
    let raw = std::fs::read_to_string(&path).expect("read TAMMA_REPLAY_JSON");
    let records: Vec<serde_json::Value> = serde_json::from_str(&raw).expect("parse json");
    let f = SandboxFixture::new("replay-env");
    let wt_str = f.wt.to_string_lossy().into_owned();

    let (mut ok_f, mut ok_t, mut sr_f, mut sr_t) = (0usize, 0usize, 0usize, 0usize);
    for rec in &records {
        let idx = rec["index"].as_u64().expect("index");
        let wf = rec["workflow_id"].as_str().expect("wf");
        let raw_cmd = rec["command"].as_str().expect("command");
        let cmd = if wt_prefix.is_empty() {
            raw_cmd.to_owned()
        } else {
            raw_cmd.replace(&wt_prefix, &wt_str)
        };
        let make_policy = |sandbox_verified: bool| match idx {
            1 | 2 => ReadPolicy {
                dial: 75,
                worktree_edits: false,
                sandbox_verified,
                read_roots: vec![f.evidence.clone()],
                ..Default::default()
            },
            _ => f.edit_policy(75, sandbox_verified),
        };
        let pf = make_policy(false);
        let pt = make_policy(true);
        let req = bash(&cmd);
        let df = pf.classify_decision("p", wf, Some(&f.wt), &req);
        let dt = pt.classify_decision("p", wf, Some(&f.wt), &req);
        let af = pf.allows(Some(&f.wt), &req);
        let at = pt.allows(Some(&f.wt), &req);
        let has_sr = |d: &tamma_decide::decision::DecisionRequest| {
            d.action
                .additional
                .iter()
                .any(|e| e.level == Some(ALWAYS_HUMAN) && e.action_id == "fs.read.outside")
        };
        ok_f += usize::from(af);
        ok_t += usize::from(at);
        sr_f += usize::from(has_sr(&df));
        sr_t += usize::from(has_sr(&dt));
        println!(
            "#{idx:02} | false: {:5} {}:{:?} sr={} | true: {:5} {}:{:?} sr={}",
            if af { "ALLOW" } else { "ASK" },
            df.action.primary.action_id,
            df.action.primary.level,
            has_sr(&df),
            if at { "ALLOW" } else { "ASK" },
            dt.action.primary.action_id,
            dt.action.primary.level,
            has_sr(&dt),
        );
    }
    let total = records.len();
    println!(
        "SUMMARY: allowed {ok_f}/{total} -> {ok_t}/{total} (asks {} -> {}), shell_reach_101 {sr_f}/{total} -> {sr_t}/{total}",
        total - ok_f,
        total - ok_t
    );
}
