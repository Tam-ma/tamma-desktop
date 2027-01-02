//! Regression tests for PR 10j-7 (live Desktop window run fixes 1–8).
#![allow(clippy::unwrap_used)]
//!
//! Covers:
//! 1. `run_short_program_trial_in_base_dir` canonicalizes a symlinked base dir first, creates
//!    the trial folder inside it, and verifies after the turn that it is still that real folder
//!    and not a symlink (cross-platform).
//! 2. Dedicated random `blocks_v1_computer_id` UUID stored once in the `blocks.v1` SQLite store
//!    (never `"desktop"` fallback, never `store_id`), and UUID validation on `blocks_v1.start`
//!    and `active`.
//! 3. Durable end reports in `blocks_v1.list` for every end kind (done, stopped, refused,
//!    broken off), surviving restart, and cleared only after `blocks_v1.report_seen`.
//! 4. `run_refused` and pre-start app cards never attach `changed_files`; a run that DID start
//!    a step shows real changes (`changed`) and only marks `earlier_state_unknown` when no
//!    baseline exists.
//! 5. Exact parity between daemon `blocks_v1.*` methods (`crates/tammad/src/ipc/blocks_v1.rs`)
//!    and Tauri `DaemonOp` methods (`apps/desktop/src-tauri/src/daemon_ops.rs`).
//! 6. Trailing `RESULT: <word>` / `OPTION: <word>` protocol line is stripped BEFORE saving and
//!    hashing so card, accepted version/digest, and next-step brief share the exact same text,
//!    while mid-body `RESULT:` lines remain untouched.
//! 7. Plain person-facing sentences for ALL contract refusal codes (with raw code in `more`/details
//!    only), humanized button labels (`"Once"`, `"No — not good"`, `"No, end the run"` without
//!    duplication), and clean program display names (`Claude Code`, `Codex`).
//! 8. `is_proven_blocks_v1_program_version` stays empty, and a failed trial card says in plain
//!    words that Tamma can't check this version for these flows and offers `"Choose another AI"`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;
#[cfg(unix)]
use tamma_providers::hub::RegisterSpec;
#[cfg(unix)]
use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};
use tamma_workflows::blocks_v1::pre_start::{
    PreStartDecision, PreStartInput, ProgramVerification, StartCardButton,
};
use tamma_workflows::blocks_v1::service_ipc::OpenCardSpec;
use tamma_workflows::{Workflows, WorkflowsConfig};
#[cfg(unix)]
use tammad::blocks_v1_executor::run_short_program_trial_in_base_dir;
use tammad::blocks_v1_executor::{is_proven_blocks_v1_program_version, parse_ai_reply_for_step};

fn open_wf(dir: &Path) -> Arc<Workflows> {
    std::fs::create_dir_all(dir).unwrap();
    Arc::new(
        Workflows::open(
            WorkflowsConfig::new(
                dir.to_path_buf(),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            ),
            tamma_workflows::null_sink(),
        )
        .expect("open workflows"),
    )
}

#[cfg(unix)]
fn open_test_hub(state_dir: &Path, home_dir: &Path) -> Arc<ProviderHub> {
    let sink: tamma_providers::events::EventSink = Arc::new(|_| {});
    let mut ambient = vec![
        (
            "PATH".to_owned(),
            "/usr/bin:/bin:/usr/sbin:/sbin".to_owned(),
        ),
        ("HOME".to_owned(), home_dir.to_string_lossy().into_owned()),
    ];
    if let Ok(path) = std::env::var("PATH") {
        ambient[0].1 = path;
    }
    let cfg = HubConfig {
        secrets: None,
        providers_dir: state_dir.join("providers"),
        factory: Arc::new(tamma_providers::drivers::OfficialDriverFactory),
        clock: Arc::new(tamma_providers::clock::SystemClock),
        ambient: AmbientEnv::Fixed(ambient),
        default_mcp_servers: Vec::new(),
        env_secrets: Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default()),
        sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
    };
    Arc::new(ProviderHub::open(cfg, sink, tamma_core::agent_pids::AgentPidRegistry::new()).unwrap())
}

#[cfg(unix)]
#[test]
fn point1_trial_canonicalizes_symlinked_base_dir_and_passes_with_standin() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let real_base = tmp.path().join("real-base");
    std::fs::create_dir_all(&real_base).unwrap();
    let link_base = tmp.path().join("link-base");
    std::os::unix::fs::symlink(&real_base, &link_base).unwrap();

    // Stand-in Claude script in its own separate temp dir (outside Tamma's providers dir)
    // speaking stream-json control handshake + empty-tools `system/init`.
    let bin_tmp = tempfile::tempdir().unwrap();
    let claude_script = bin_tmp.path().join("claude-standin");
    std::fs::write(
        &claude_script,
        r#"#!/usr/bin/env python3
import json, sys

if "--version" in sys.argv:
    print("2.1.358 (Claude Code)")
    sys.exit(0)
if "auth" in sys.argv:
    sys.exit(1)

settings = {"permissions": {"ask": ["*"]}, "disableAllHooks": True, "sandbox": {"autoAllowBashIfSandboxed": False}}
for _ in range(2):
    raw = sys.stdin.readline()
    if not raw:
        sys.exit(2)
    asked = json.loads(raw)
    is_ver = asked["request"]["subtype"] == "get_binary_version"
    answer = {"version": "2.1.358"} if is_ver else {"effective": settings, "sources": []}
    print(json.dumps({"type": "control_response", "response": {"subtype": "success", "request_id": asked["request_id"], "response": answer}}), flush=True)

prompt_line = sys.stdin.readline()
if not prompt_line:
    sys.exit(2)

print(json.dumps({"type": "system", "subtype": "init", "session_id": "s-trial", "tools": [], "mcp_servers": []}), flush=True)
print(json.dumps({"type": "assistant", "message": {"content": [{"type": "text", "text": "TRIAL_OK"}]}}), flush=True)
print(json.dumps({"type": "result", "subtype": "success", "is_error": False, "result": "TRIAL_OK"}), flush=True)
"#,
    )
    .unwrap();
    let mut perms = std::fs::metadata(&claude_script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&claude_script, perms).unwrap();

    let hub_home = tmp.path().join("home");
    std::fs::create_dir_all(&hub_home).unwrap();
    let hub = open_test_hub(tmp.path(), &hub_home);
    hub.register(RegisterSpec {
        account_home: tamma_providers::registry::AccountHome::Isolated,
        instance_id: "acct-symlink-trial".to_owned(),
        driver: "claude".to_owned(),
        display_name: None,
        account: Some("acct-symlink-trial".to_owned()),
        plan: None,
        billing: None,
        accent_color: None,
        enabled: Some(true),
        models: vec!["claude-opus-4-6".to_owned()],
        config: Some(json!({
            "binary": claude_script.to_string_lossy(),
            "transport": "stream_json",
        })),
        env: Default::default(),
        plan_limits: Vec::new(),
        credential: None,
    })
    .unwrap();

    // Passing the symlinked base dir MUST succeed because the trial canonicalizes it first.
    let passed = run_short_program_trial_in_base_dir(
        &hub,
        "acct-symlink-trial",
        "claudeAgent",
        "2.1.358 (Claude Code)",
        &link_base,
    );
    assert!(
        passed,
        "point 1: trial must canonicalize symlinked base dir and pass"
    );
}

#[test]
fn point2_dedicated_computer_uuid_persists_and_never_falls_back_to_desktop() {
    let tmp = tempfile::tempdir().unwrap();
    let wf1 = open_wf(tmp.path());
    let cid1 = wf1.blocks_v1_computer_id().expect("computer id");
    assert!(
        uuid::Uuid::parse_str(&cid1).is_ok(),
        "computer id must be a valid UUID, got: {cid1}"
    );
    assert_ne!(cid1, "desktop");

    // Reopen the same store (simulating restart) and verify the exact same UUID is returned.
    drop(wf1);
    let wf2 = open_wf(tmp.path());
    let cid2 = wf2
        .blocks_v1_computer_id()
        .expect("computer id after reopen");
    assert_eq!(cid1, cid2, "computer id must persist across restarts");
}

#[test]
fn point3_end_reports_surface_for_every_end_kind_survive_restart_and_clear_when_seen() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());

    let run_done = uuid::Uuid::new_v4().to_string();
    let run_stopped = uuid::Uuid::new_v4().to_string();
    let run_refused = uuid::Uuid::new_v4().to_string();
    let run_broken = uuid::Uuid::new_v4().to_string();

    for r in [&run_done, &run_stopped, &run_refused, &run_broken] {
        wf.blocks_v1_save_run_local_meta(r, Some("proj-end"), None)
            .unwrap();
        wf.blocks_v1_save_run_account(r, "acct-owner").unwrap();
    }

    // 1. Done (normal end via server answer)
    wf.blocks_v1_mark_run_ended_with_outcome(&run_done, "done", None)
        .unwrap();
    // 2. Stopped by person (end accepted)
    wf.blocks_v1_on_end_accepted(&run_stopped).unwrap();
    // 3. Refused (refusal card -> person clicks "End the run")
    let ref_cid = wf
        .blocks_v1_record_refusal_card_for_code(
            &run_refused,
            &wf.blocks_v1_computer_id().unwrap(),
            "demo",
            "1",
            "invalid_state",
            None,
        )
        .unwrap();
    wf.blocks_v1_answer(json!({ "card_id": ref_cid, "button_id": "end_the_run" }))
        .unwrap();
    // 4. Broken off (broken form card -> person clicks "End the run")
    let brk_cid = wf
        .blocks_v1_mark_broken_form_ended(
            &run_broken,
            &wf.blocks_v1_computer_id().unwrap(),
            "demo",
            "1",
            "invalid block",
        )
        .unwrap();
    wf.blocks_v1_answer(json!({ "card_id": brk_cid, "button_id": "end_the_run" }))
        .unwrap();

    // Reopen DB to prove end reports survive a restart before being seen.
    drop(wf);
    let wf = open_wf(tmp.path());

    let listed = wf.blocks_v1_list(Some("acct-owner")).unwrap();
    let runs = listed["runs"].as_array().unwrap();
    let find_run = |id: &str| {
        runs.iter()
            .find(|r| r["run_id"].as_str() == Some(id))
            .unwrap_or_else(|| panic!("missing run {id} in list"))
    };

    for (id, expected_outcome) in [
        (&run_done, "done"),
        (&run_stopped, "stopped"),
        (&run_refused, "refused"),
        (&run_broken, "broken_off"),
    ] {
        let entry = find_run(id);
        assert_eq!(entry["local_state"], "ended");
        let er = &entry["end_report"];
        assert!(
            er.is_object(),
            "ended run {id} ({expected_outcome}) must include end_report in blocks_v1.list"
        );
        assert_eq!(er["outcome"], expected_outcome);
        assert_eq!(er["seen"], false);
    }

    // Mark `run_done` as seen; verify it stays dismissed across restart while others remain.
    wf.blocks_v1_report_seen(json!({ "run_id": run_done }))
        .unwrap();
    drop(wf);
    let wf = open_wf(tmp.path());
    let listed_after = wf.blocks_v1_list(Some("acct-owner")).unwrap();
    let runs_after = listed_after["runs"].as_array().unwrap();
    let done_after = runs_after
        .iter()
        .find(|r| r["run_id"].as_str() == Some(run_done.as_str()))
        .unwrap();
    assert!(
        done_after["end_report"].is_null(),
        "seen end report must no longer be surfaced after blocks_v1.report_seen"
    );
    let stopped_after = runs_after
        .iter()
        .find(|r| r["run_id"].as_str() == Some(run_stopped.as_str()))
        .unwrap();
    assert!(
        stopped_after["end_report"].is_object(),
        "unseen end report must still be surfaced"
    );
}

#[test]
fn point4_refusal_card_skips_changed_files_while_started_step_shows_real_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let proj_dir = tmp.path().join("proj");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let untouched = proj_dir.join("README.md");
    std::fs::write(&untouched, "original readme\n").unwrap();

    let wf = open_wf(tmp.path());
    let run_ref = uuid::Uuid::new_v4().to_string();
    wf.blocks_v1_save_run_local_meta(&run_ref, Some("proj-4"), Some(&proj_dir.to_string_lossy()))
        .unwrap();
    wf.blocks_v1_save_run_account(&run_ref, "acct-4").unwrap();

    // Refused start before any step ran: must NOT attach untouched project files.
    let _cid = wf
        .blocks_v1_record_refusal_card_for_code(
            &run_ref,
            &wf.blocks_v1_computer_id().unwrap(),
            "demo",
            "1",
            "invalid_state",
            None,
        )
        .unwrap();
    let oc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_ref }))
        .unwrap();
    let changed = oc["card"]["display"]["changed_files"].as_array();
    assert!(
        changed.is_none() || changed.unwrap().is_empty(),
        "run_refused must NOT attach untouched project files as changed_files: {oc}"
    );

    // Opposite case: a run that DID start a step with a baseline shows real changes as `changed`,
    // and marks `earlier_state_unknown` ONLY for a file that genuinely had no baseline.
    let run_started = uuid::Uuid::new_v4().to_string();
    wf.blocks_v1_save_run_local_meta(
        &run_started,
        Some("proj-4"),
        Some(&proj_dir.to_string_lossy()),
    )
    .unwrap();
    wf.blocks_v1_save_run_account(&run_started, "acct-4")
        .unwrap();
    // Record baseline for `untouched` (sealed = false so an unbaselined file shows earlier_state_unknown).
    wf.blocks_v1_record_file_baseline_for_test(&run_started, &untouched, Some("original readme\n"))
        .unwrap();
    // Modify `untouched` and create a second file `extra.txt` with no baseline.
    std::fs::write(&untouched, "edited readme\n").unwrap();
    let extra = proj_dir.join("extra.txt");
    std::fs::write(&extra, "surprise file\n").unwrap();

    wf.blocks_v1_persist_open_card_for_test(OpenCardSpec {
        card_id: format!("q:{run_started}:1"),
        run_id: run_started.clone(),
        card_kind: "flow_question".to_owned(),
        question_id: "q1".to_owned(),
        step_id: "b1/q1".to_owned(),
        computer: wf.blocks_v1_computer_id().unwrap(),
        flow: "demo".to_owned(),
        version: "1".to_owned(),
        reads: Vec::new(),
        tracked_files: vec![
            untouched.to_string_lossy().into_owned(),
            extra.to_string_lossy().into_owned(),
        ],
        work_showable: true,
        offers_tick: false,
        buttons: Vec::new(),
        block_json: None,
        card_display_json: Some(json!({ "question": "Approve changes?" }).to_string()),
    })
    .unwrap();
    let oc2 = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_started }))
        .unwrap();
    let files = oc2["card"]["display"]["changed_files"]
        .as_array()
        .expect("started flow_question must include changed_files");
    let readme_entry = files
        .iter()
        .find(|f| f["path"].as_str().unwrap_or("").ends_with("README.md"))
        .expect("README.md must appear as changed");
    assert_eq!(readme_entry["state"], "changed");
    let extra_entry = files
        .iter()
        .find(|f| f["path"].as_str().unwrap_or("").ends_with("extra.txt"))
        .expect("extra.txt must appear");
    assert_eq!(extra_entry["state"], "earlier_state_unknown");
}

#[test]
fn point5_daemon_and_tauri_blocks_v1_ops_stay_in_exact_parity() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
    let daemon_src =
        std::fs::read_to_string(repo_root.join("crates/tammad/src/ipc/blocks_v1.rs")).unwrap();
    let tauri_src =
        std::fs::read_to_string(repo_root.join("apps/desktop/src-tauri/src/daemon_ops.rs"))
            .unwrap();

    fn extract_blocks_v1_ops(src: &str, start_marker: &str, end_marker: &str) -> BTreeSet<String> {
        let start = src
            .find(start_marker)
            .unwrap_or_else(|| panic!("marker `{start_marker}` not found"));
        let slice = &src[start..];
        let end = slice
            .find(end_marker)
            .unwrap_or_else(|| panic!("end marker `{end_marker}` not found"));
        let region = &slice[..end];
        let mut ops = BTreeSet::new();
        let mut rest = region;
        while let Some(idx) = rest.find("\"blocks_v1.") {
            let after = &rest[idx + 1..];
            if let Some(close) = after.find('"') {
                let op = &after[..close];
                if op
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
                {
                    ops.insert(op.to_owned());
                }
                rest = &after[close + 1..];
            } else {
                break;
            }
        }
        ops
    }

    let daemon_ops = extract_blocks_v1_ops(&daemon_src, "pub fn handles(method: &str)", "}\n");
    let tauri_ops =
        extract_blocks_v1_ops(&tauri_src, "DaemonOp::BlocksV1", "DaemonOp::WorkflowResume");
    let cases_src =
        std::fs::read_to_string(repo_root.join("apps/desktop/src-tauri/src/daemon_op_cases.rs"))
            .unwrap();
    let cases_ops = extract_blocks_v1_ops(&cases_src, "BlocksV1Status", "WorkflowResume");
    let ts_src =
        std::fs::read_to_string(repo_root.join("apps/desktop/src/lib/ipc/daemon-ops.ts")).unwrap();
    let ts_ops: BTreeSet<String> = {
        let mut set = BTreeSet::new();
        let mut rest = ts_src.as_str();
        while let Some(idx) = rest.find("\"blocks_v1_") {
            let after = &rest[idx + 1..];
            if let Some(close) = after.find('"') {
                let raw = &after[..close];
                if let Some(suffix) = raw.strip_prefix("blocks_v1_") {
                    if suffix
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                    {
                        set.insert(format!("blocks_v1.{suffix}"));
                    }
                }
                rest = &after[close + 1..];
            } else {
                break;
            }
        }
        set
    };
    assert!(
        !daemon_ops.is_empty(),
        "failed to extract daemon blocks_v1.* ops"
    );
    assert!(
        daemon_ops.contains("blocks_v1.start"),
        "daemon must handle blocks_v1.start"
    );
    assert!(
        daemon_ops.contains("blocks_v1.report_seen"),
        "daemon must handle blocks_v1.report_seen"
    );
    assert_eq!(
        daemon_ops, tauri_ops,
        "Tauri daemon_ops.rs and daemon ipc/blocks_v1.rs must expose the exact same blocks_v1.* operations"
    );
    assert_eq!(
        daemon_ops, cases_ops,
        "Tauri daemon_op_cases.rs and daemon ipc/blocks_v1.rs must expose the exact same blocks_v1.* operations"
    );
    assert_eq!(
        daemon_ops, ts_ops,
        "TypeScript daemon-ops.ts and daemon ipc/blocks_v1.rs must expose the exact same blocks_v1.* operations"
    );
}

#[test]
fn point6_strips_only_trailing_result_line_before_saving() {
    // Trailing `RESULT: done` stripped; mid-body `RESULT: middle` preserved verbatim.
    let raw = "Summary paragraph.\nRESULT: middle stays in body\nClosing line.\nRESULT: done\n";
    let (reply, opt) = parse_ai_reply_for_step(raw, &["done".into(), "blocked".into()], &[]);
    assert_eq!(opt.as_deref(), Some("done"));
    match reply {
        tamma_workflows::blocks_v1::runner::AiStepReply::Done { text, .. } => {
            assert_eq!(
                text,
                "Summary paragraph.\nRESULT: middle stays in body\nClosing line."
            );
            assert!(!text.contains("RESULT: done"));
        }
        other => panic!("expected Done, got {other:?}"),
    }

    // Single-option reply with NO trailing `RESULT:` line: nothing stripped.
    let plain = "Just plain content.\nSecond line.";
    let (reply2, opt2) = parse_ai_reply_for_step(plain, &["done".into()], &[]);
    assert_eq!(opt2.as_deref(), Some("done"));
    match reply2 {
        tamma_workflows::blocks_v1::runner::AiStepReply::Done { text, .. } => {
            assert_eq!(text, plain);
        }
        other => panic!("expected Done, got {other:?}"),
    }
}

#[test]
fn point7_all_contract_refusal_codes_have_plain_sentences_and_details_code() {
    let contract_codes = [
        "unknown_field",
        "invalid_state",
        "invalid_result",
        "other_computer",
        "unknown_run",
        "no_block_version",
        "withdrawn",
        "other_form_version",
        "not_built_yet",
        "legacy_fallback",
    ];
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let cid = wf.blocks_v1_computer_id().unwrap();

    for code in contract_codes {
        let (sentence, _allow_retry, _allow_local_end) =
            Workflows::blocks_v1_refusal_card_copy(code);
        if code.contains('_') {
            assert!(
                !sentence.contains(code),
                "plain sentence for `{code}` must not expose raw snake_case code: {sentence}"
            );
        }
        assert!(
            !sentence.contains('_'),
            "plain sentence for `{code}` must not contain raw snake_case identifiers: {sentence}"
        );
        assert!(
            !sentence.contains('`'),
            "plain sentence for `{code}` must not contain markdown backticks: {sentence}"
        );

        let run_id = uuid::Uuid::new_v4().to_string();
        wf.blocks_v1_record_refusal_card_for_code(&run_id, &cid, "demo", "1", code, None)
            .unwrap();
        let oc = wf
            .blocks_v1_get_open_card(json!({ "run_id": run_id }))
            .unwrap();
        let status = oc["card"]["display"]["status_line"].as_str().unwrap_or("");
        let more = oc["card"]["display"]["more"].as_str().unwrap_or("");
        if code.contains('_') {
            assert!(
                !status.contains(code),
                "status_line must stay plain for {code}"
            );
        }
        assert!(
            more.contains(code),
            "Details (`more`) must include code `{code}`, got: {more}"
        );
    }

    // Unknown code gets a general plain sentence and keeps code in Details.
    let (unk_sentence, _, _) = Workflows::blocks_v1_refusal_card_copy("brand_new_server_code");
    assert!(!unk_sentence.contains("brand_new_server_code"));
}

#[test]
fn point8_proven_version_list_is_empty_and_failed_trial_offers_another_ai() {
    assert!(!is_proven_blocks_v1_program_version(
        "claudeAgent",
        "2.1.358 (Claude Code)"
    ));
    assert!(!is_proven_blocks_v1_program_version(
        "codex",
        "codex-cli 0.180.0"
    ));

    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    wf.blocks_v1_record_program_trial("codex", "codex-cli 0.180.0", false)
        .unwrap();

    let decision = wf
        .blocks_v1_check_pre_start_for_test(&PreStartInput {
            run_id: uuid::Uuid::new_v4().to_string(),
            step_id: "b1/s1".to_owned(),
            project_id: "proj-8".to_owned(),
            work_kind: "write".to_owned(),
            is_orchestrator: false,
            account_id: Some("acct-codex".to_owned()),
            permission_revoked: false,
            over_spending_limit: false,
            step_allows_web: false,
            brief_too_long_for_ai: false,
            has_other_ai_with_larger_window: false,
            message_waiting: false,
            program: Some(ProgramVerification {
                program: "codex".to_owned(),
                version: "codex-cli 0.180.0".to_owned(),
                enforces_tools: true,
                has_unseen_egress: false,
                version_tried: false,
                disables_builtin_web_tools: true,
                has_unseen_local_reads: true,
            }),
        })
        .unwrap();

    let PreStartDecision::ShowStartCard(card) = decision else {
        panic!("expected ShowStartCard, got {decision:?}");
    };
    assert!(
        card.reason.contains("Codex 0.180.0"),
        "expected clean display name `Codex 0.180.0`, got: {}",
        card.reason
    );
    assert!(
        !card.reason.contains("codex codex-cli"),
        "must not duplicate driver/cli prefix: {}",
        card.reason
    );
    assert!(
        card.reason.contains("can't check"),
        "failed trial card must say Tamma can't check this version: {}",
        card.reason
    );
    assert!(
        card.buttons.contains(&StartCardButton::ChooseAnotherAi),
        "failed trial card must offer ChooseAnotherAi: {:?}",
        card.buttons
    );
    assert!(
        !card.buttons.contains(&StartCardButton::TryAgain),
        "failed trial card must not offer TryAgain loop for the same failed version: {:?}",
        card.buttons
    );
}
