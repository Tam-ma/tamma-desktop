#![allow(clippy::unwrap_used)]

//! Tests for `blocks.v1` PR 10i4b (AA1, AA2, AA4, AA5, AA7, AA8):
//! - AA1: Codex `/bin/zsh -lc '...'` command unwrapping and truthful Codex local-read start card.
//! - AA2: App-supplied secret-path exclusions from ONE shared list on `git diff`/`show`/`log` and
//!   `Grep`, plus refusal of wildcards in path fields.
//! - AA4: `gh` requires `--repo` matching this project, rejects `repo:`/`org:`/`user:` search
//!   qualifiers, and checks EVERY outgoing flag/positional value for private values.
//! - AA5: Safe git `-c` config flags (no hooks, fsmonitor, pager, external diff, attributesfile,
//!   textconv) and single-quoted argv.
//! - AA7: Codex `apply_patch` `changes` object validation.
//! - AA8: Harmless `git log --oneline -20`, `HEAD~1`, `origin/main..HEAD`, `git blame`, project
//!   issue/PR URLs, and `Grep` search text (`process.env`, `obj.key`, `/api/`, `..`) allowed;
//!   every refusal includes 1-sentence guidance.

#[cfg(unix)]
#[path = "common/blocks_v1_frame.rs"]
mod blocks_v1_frame;

use serde_json::{json, Value};
use tamma_providers::approvals::ReadPolicy;
use tamma_providers::driver::{ApprovalDecision, ApprovalHandler, ApprovalRequest};
use tamma_workflows::blocks_v1::pre_start::{
    self, PreStartDecision, PreStartInput, ProgramVerification,
};
use tammad::blocks_v1_executor::{
    build_safe_git_command, secret_git_pathspec_exclusions, BlocksV1StepApprovalHandler,
    ResolvedBlocksV1Tools,
};

#[cfg(unix)]
use blocks_v1_frame::{make_threat_model_block, BlocksV1TestFrame, RecordedHttpRequest};

fn make_req(tool_name: &str, input: Value) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "req-10i4b".to_owned(),
        tool_name: tool_name.to_owned(),
        input,
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    }
}

#[test]
fn aa1_aa2_aa4_aa5_aa7_aa8_tool_validation_and_rewrites() {
    let run_dir = tempfile::tempdir().unwrap();
    std::fs::write(run_dir.path().join("README.md"), "# app\n").unwrap();
    std::fs::write(run_dir.path().join(".env"), "SECRET=1\n").unwrap();

    let resolved = ResolvedBlocksV1Tools::from_stage_tools(
        &[
            "read".to_owned(),
            "grep".to_owned(),
            "glob".to_owned(),
            "git_read".to_owned(),
            "forge_read".to_owned(),
            "tracker_read".to_owned(),
        ],
        false,
    )
    .unwrap();
    let handler = BlocksV1StepApprovalHandler::with_scope(
        resolved,
        Some(run_dir.path().to_path_buf()),
        Some("Tam-ma/tamma-desktop".to_owned()),
        vec!["secret-token-445566".to_owned()],
        ReadPolicy::default(),
    );

    // AA2 + AA5: `git diff` returns AllowOnceWithUpdatedInput with safe `-c` flags and `:(exclude)`.
    match handler.decide(&make_req("Bash", json!({"command": "git diff"}))) {
        ApprovalDecision::AllowOnceWithUpdatedInput { updated_input } => {
            let cmd = updated_input["command"].as_str().unwrap();
            assert!(cmd.contains("core.hooksPath=/dev/null"), "cmd={cmd}");
            assert!(cmd.contains("core.fsmonitor=false"), "cmd={cmd}");
            assert!(cmd.contains("core.pager=cat"), "cmd={cmd}");
            assert!(cmd.contains("diff.external="), "cmd={cmd}");
            assert!(cmd.contains("core.attributesfile=/dev/null"), "cmd={cmd}");
            assert!(cmd.contains("--no-ext-diff"), "cmd={cmd}");
            assert!(cmd.contains("--no-textconv"), "cmd={cmd}");
            assert!(cmd.contains("--no-pager"), "cmd={cmd}");
            assert!(cmd.contains(":(icase,exclude).env"), "cmd={cmd}");
            assert!(cmd.contains(":(icase,exclude)**/.env"), "cmd={cmd}");
            assert!(cmd.contains(":(icase,exclude).git"), "cmd={cmd}");
            assert!(cmd.contains(":(icase,exclude)*.pem"), "cmd={cmd}");
        }
        other => panic!("expected AllowOnceWithUpdatedInput for git diff, got {other:?}"),
    }

    // Verify `git diff README.md` moves `README.md` AFTER `--` instead of appending `-- .`.
    match handler.decide(&make_req("Bash", json!({"command": "git diff README.md"}))) {
        ApprovalDecision::AllowOnceWithUpdatedInput { updated_input } => {
            let cmd = updated_input["command"].as_str().unwrap();
            assert!(
                cmd.contains("-- README.md ':(icase,exclude).env'"),
                "expected README.md after --, got cmd={cmd}"
            );
        }
        other => panic!("expected AllowOnceWithUpdatedInput for git diff README.md, got {other:?}"),
    }

    // Verify `secret_git_pathspec_exclusions` & `build_safe_git_command` directly.
    let excl = secret_git_pathspec_exclusions();
    assert!(excl.iter().any(|e| e == ":(icase,exclude).env"));
    assert!(excl.iter().any(|e| e == ":(icase,exclude).git"));
    assert!(excl.iter().any(|e| e == ":(icase,exclude)**/*.key"));
    let safe = build_safe_git_command(&["git".into(), "show".into(), "HEAD".into()], None);
    assert!(safe.contains("core.hooksPath=/dev/null"));
    assert!(safe.contains("--no-textconv"));
    assert!(safe.contains(":(icase,exclude).env"));

    // AA1: Codex `/bin/zsh -lc '...'` wrapper is unwrapped and validated by the same rules.
    assert!(handler
        .decide(&make_req(
            "Bash",
            json!({"command": "/bin/zsh -lc 'git log --oneline -20'"})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "Bash",
            json!({"command": "/bin/zsh -lc 'cat .env'"})
        ))
        .is_allow());

    // AA8: harmless git commands allowed (`-20`, `HEAD~1`, `origin/main..HEAD`, `git blame`).
    assert!(handler
        .decide(&make_req(
            "Bash",
            json!({"command": "git log --oneline -20"})
        ))
        .is_allow());
    assert!(handler
        .decide(&make_req("Bash", json!({"command": "git diff HEAD~1"})))
        .is_allow());
    assert!(handler
        .decide(&make_req(
            "Bash",
            json!({"command": "git log origin/main..HEAD --oneline"})
        ))
        .is_allow());
    assert!(handler
        .decide(&make_req("Bash", json!({"command": "git blame README.md"})))
        .is_allow());
    // `git blame` on a secret file is still refused.
    assert!(!handler
        .decide(&make_req("Bash", json!({"command": "git blame .env"})))
        .is_allow());

    // AA2: wildcards in path fields are refused.
    assert!(!handler
        .decide(&make_req("Read", json!({"file_path": "*.md"})))
        .is_allow());
    assert!(!handler
        .decide(&make_req("Bash", json!({"command": "git diff -- '.en*'"})))
        .is_allow());

    // AA8 + AA2: `Grep` allows harmless search text (`process.env`, `obj.key`, `/api/`, `..`)
    // and attaches app-supplied secret negation glob in `updatedInput`!
    for pat in ["process.env", "obj.key", "/api/", ".."] {
        match handler.decide(&make_req("Grep", json!({"pattern": pat}))) {
            ApprovalDecision::AllowOnceWithUpdatedInput { updated_input } => {
                let glob = updated_input["glob"].as_str().unwrap_or("");
                assert!(
                    glob.starts_with("!{") && glob.contains("**/.[eE][nN][vV]"),
                    "expected case-insensitive secret exclusion glob for pattern `{pat}`, got {glob:?}"
                );
            }
            other => panic!("expected AllowOnceWithUpdatedInput for Grep `{pat}`, got {other:?}"),
        }
    }
    // `Grep` refuses broad/secret-overlapping explicit globs as well as direct secret globs!
    for bad_glob in ["**/.env*", "**/*", "*", "*.json"] {
        assert!(
            !handler
                .decide(&make_req(
                    "Grep",
                    json!({"pattern": "API_KEY", "glob": bad_glob})
                ))
                .is_allow(),
            "expected Grep glob `{bad_glob}` to be refused"
        );
    }

    // AA4 + AA8: `gh` requires `--repo <this-project>`, rejects `repo:`/`org:`/`user:` in search,
    // scrubs EVERY outgoing flag/positional, and allows direct links to this project's issues/PRs.
    assert!(handler
        .decide(&make_req(
            "Bash",
            json!({"command": "gh issue view --repo Tam-ma/tamma-desktop https://github.com/Tam-ma/tamma-desktop/issues/42"})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "Bash",
            json!({"command": "gh issue list --label bug"})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "Bash",
            json!({"command": "gh issue list --repo Tam-ma/tamma-desktop --search \"repo:other/repo bug\""})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "Bash",
            json!({"command": "gh issue list --repo Tam-ma/tamma-desktop --search \"org:other bug\""})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "Bash",
            json!({"command": "gh issue list --repo Tam-ma/tamma-desktop --label secret-token-445566"})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "Bash",
            json!({"command": "gh issue view --repo Tam-ma/tamma-desktop https://github.com/other/repo/issues/1"})
        ))
        .is_allow());

    // AA7: Codex `apply_patch` `changes` object map validated when edits are allowed.
    let edit_resolved =
        ResolvedBlocksV1Tools::from_stage_tools(&["read".to_owned(), "edit".to_owned()], false)
            .unwrap();
    let edit_handler = BlocksV1StepApprovalHandler::with_scope(
        edit_resolved,
        Some(run_dir.path().to_path_buf()),
        None,
        Vec::new(),
        ReadPolicy::default(),
    );
    assert!(edit_handler
        .decide(&make_req(
            "apply_patch",
            json!({"changes": {"README.md": {"type": "update"}}})
        ))
        .is_allow());
    assert!(!edit_handler
        .decide(&make_req(
            "apply_patch",
            json!({"changes": {".env": {"type": "update"}}})
        ))
        .is_allow());
}

#[test]
fn aa1_codex_local_read_start_card_states_exact_disclosure_and_never_auto_allows() {
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    tamma_workflows::blocks_v1::pre_start::ensure_tables(&conn).unwrap();
    tamma_workflows::blocks_v1::one_move::ensure_tables(&conn).unwrap();
    tamma_workflows::blocks_v1::refusals::ensure_tables(&conn).unwrap();
    tamma_workflows::blocks_v1::service_ipc::ensure_tables(&conn).unwrap();

    let input = PreStartInput {
        run_id: "run-aa1-codex-card".to_owned(),
        project_id: "proj-aa1".to_owned(),
        step_id: "b1/draft".to_owned(),
        work_kind: "write".to_owned(),
        is_orchestrator: false,
        step_allows_web: false,
        account_id: Some("acct-codex".to_owned()),
        permission_revoked: false,
        over_spending_limit: false,
        message_waiting: false,
        brief_too_long_for_ai: false,
        has_other_ai_with_larger_window: false,
        program: Some(ProgramVerification {
            program: "codex".to_owned(),
            version: "0.180.0".to_owned(),
            version_tried: true,
            enforces_tools: true,
            disables_builtin_web_tools: true,
            has_unseen_egress: false,
            has_unseen_local_reads: true,
        }),
    };
    let dec = pre_start::check_and_record_ai_start(&mut conn, &input, "start-1", "t0").unwrap();
    match dec {
        PreStartDecision::ShowStartCard(card) => {
            assert!(
                card.reason
                    .contains("can read other files of this computer without asking"),
                "expected truthful Codex disclosure, got {:?}",
                card.reason
            );
        }
        other => panic!("expected ShowStartCard for Codex local reads, got {other:?}"),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn aa2_aa5_full_stack_claude_receives_rewritten_updated_input_with_secret_exclusions() {
    let run_id = "run-10i4b-updated-input";
    let mut block = make_threat_model_block(run_id);
    // Grant `git_read` and `grep` to `draft` so stand-in Claude can request both through real
    // `StreamJsonWire` -> `BlocksV1StepApprovalHandler`!
    block["definition"]["inside"]["stages"][0]["allowed_tools"] =
        json!(["read", "grep", "glob", "git_read"]);

    let frame = BlocksV1TestFrame::new(move |req: &RecordedHttpRequest| {
        if req.path.ends_with("/runs/start") || req.path.ends_with("/where") {
            (200, block.clone())
        } else {
            (200, json!({}))
        }
    })
    .await;

    let readme = frame.run_dir.join("README.md");
    std::fs::write(&readme, "# sample\n").unwrap();
    let tool_log = frame.bin_dir.path().join("10i4b-updated-input.jsonl");
    let log_json = serde_json::to_string(&tool_log.to_string_lossy().as_ref()).unwrap();
    let standin = blocks_v1_frame::write_standin_script(
        frame.bin_dir.path(),
        "standin-10i4b",
        &format!(
            r#"#!/usr/bin/env python3
import json, sys

if "--version" in sys.argv:
    print("claude 2.1.358")
    sys.exit(0)

if "auth" in sys.argv:
    sys.exit(1)

settings = {{"permissions": {{"ask": ["*"]}}, "disableAllHooks": True, "sandbox": {{"autoAllowBashIfSandboxed": False}}}}
for _ in range(2):
    raw = sys.stdin.readline()
    if not raw:
        sys.exit(2)
    asked = json.loads(raw)
    version = asked["request"]["subtype"] == "get_binary_version"
    answer = {{"version": "2.1.358"}} if version else {{"effective": settings, "sources": []}}
    print(json.dumps({{"type": "control_response", "response": {{"subtype": "success", "request_id": asked["request_id"], "response": answer}}}}), flush=True)

prompt_line = sys.stdin.readline()
if not prompt_line:
    sys.exit(2)

if "Contract trial:" in prompt_line:
    print(json.dumps({{"type": "system", "subtype": "init", "session_id": "sess-10i4b-trial", "tools": []}}), flush=True)
    print(json.dumps({{"type": "result", "subtype": "success", "is_error": False, "session_id": "sess-10i4b-trial", "result": "TRIAL_OK"}}), flush=True)
    sys.exit(0)

if "DRAFT_STEP" in prompt_line:
    for req_id, tool_name, inp in [
        ("req-git-1", "Bash", {{"command": "git diff"}}),
        ("req-grep-1", "Grep", {{"pattern": "process.env"}}),
    ]:
        print(json.dumps({{
            "type": "control_request",
            "request_id": req_id,
            "request": {{
                "subtype": "can_use_tool",
                "tool_name": tool_name,
                "input": inp,
            }},
        }}), flush=True)
        resp_line = sys.stdin.readline()
        with open({log_json}, "a", encoding="utf-8") as f:
            f.write(resp_line)
    text = "Draft complete\nRESULT: done"
else:
    text = "Review complete\nRESULT: ok"

print(json.dumps({{
    "type": "result",
    "subtype": "success",
    "is_error": False,
    "session_id": "sess-10i4b",
    "result": text,
}}), flush=True)
"#
        ),
    );

    frame.sign_in("acct-10i4b").await;
    frame.register_claude_account("acct-only", &standin, vec!["claude-opus-4-6".to_owned()]);
    frame.set_single_model_rankings("acct-only", "claude-opus-4-6");

    let _ = frame
        .start_run(
            run_id,
            "threat-model",
            "wk-10i4b",
            json!({}),
            Some("proj-10i4b"),
        )
        .await
        .unwrap();

    let _ = frame.sweep().await;
    let start_cid = frame.open_card(run_id).await["card"]["card_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = frame.click(&start_cid, "always_in_project", None).await;
    let _ = frame.sweep().await;

    let logged = std::fs::read_to_string(&tool_log).unwrap();
    let lines: Vec<Value> = logged
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "expected 2 tool responses, got {lines:?}");

    // 1. `git diff` response carries safe git `-c` config and `:(exclude).env` in `updatedInput`!
    let git_resp = &lines[0]["response"]["response"];
    assert_eq!(git_resp["behavior"], "allow");
    let rewritten_cmd = git_resp["updatedInput"]["command"].as_str().unwrap();
    assert!(
        rewritten_cmd.contains("core.hooksPath=/dev/null"),
        "rewritten_cmd={rewritten_cmd}"
    );
    assert!(
        rewritten_cmd.contains(":(icase,exclude).env"),
        "rewritten_cmd={rewritten_cmd}"
    );

    // 2. `Grep` (`process.env`) response carries `!{...**/.[eE][nN][vV]...}` in `updatedInput.glob`!
    let grep_resp = &lines[1]["response"]["response"];
    assert_eq!(grep_resp["behavior"], "allow");
    let rewritten_glob = grep_resp["updatedInput"]["glob"].as_str().unwrap();
    assert!(
        rewritten_glob.starts_with("!{") && rewritten_glob.contains("**/.[eE][nN][vV]"),
        "rewritten_glob={rewritten_glob}"
    );
}
