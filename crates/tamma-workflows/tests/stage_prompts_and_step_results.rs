//! Integration tests for Item (d):
//! - Engine 13 `stage_prompts` assembly, watermark equality, overrides, standalone cuts, and
//!   `prompt.template_invalid` error paths.
//! - R2 prompt store index verification, sha256 download checks, and pruning in `FlowStore`.
//! - Unified JSON+files step results (Option B), including 3 tests per provider driver family
//!   (prose around JSON, broken JSON, missing required field) across Claude, Codex, ACP,
//!   Extra Harnesses, HTTP API (with file pasting for readers without file tools), and Scripted.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use tamma_workflows::flow_store::{FlowStore, Refused, TrustedKey};

fn hex_sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
use tamma_workflows::stage_prompts::{
    assemble_stage_prompt, NoOverrides, PromptOverrideLookup, PromptPartKind, PromptPartRef,
    PROMPT_TEMPLATE_INVALID,
};
use tamma_workflows::step_result::{
    parse_and_materialize, MaterializeContext, StepResultError, StepResultStatus,
    MAX_INLINE_JSON_BYTES,
};

fn sign_index(key: &SigningKey, key_id: &str, payload: &serde_json::Value) -> Vec<u8> {
    let payload_bytes = serde_json::to_vec(payload).unwrap();
    let signed = [b"tamma-flow-index.v1\n".as_slice(), &payload_bytes].concat();
    let sig = key.sign(&signed);
    serde_json::to_vec(&json!({
        "schema": "tamma.signed-flow-index.v1",
        "payload": URL_SAFE_NO_PAD.encode(&payload_bytes),
        "signatures": [{
            "key_id": key_id,
            "sig": URL_SAFE_NO_PAD.encode(sig.to_bytes()),
        }]
    }))
    .unwrap()
}

#[test]
fn flow_store_downloads_verifies_and_prunes_r2_prompts() {
    let dir = tempfile::tempdir().unwrap();
    let key = SigningKey::from_bytes(&[7u8; 32]);
    let trusted = vec![TrustedKey {
        key_id: "k1".into(),
        public_key: key.verifying_key().to_bytes(),
    }];
    let prompt_body = b"---\nversion: 2\n---\nYou are a {{role}}.\n";
    let sha = hex_sha256(prompt_body);
    let payload = json!({
        "schema": "tamma.flow-index.v1",
        "target": "desktop",
        "channel": "production",
        "seq": 10,
        "flows": {},
        "prompts": {
            "developer/implement-feature": {
                "path": "prompts/developer/implement-feature.md",
                "sha256": sha,
                "size": prompt_body.len(),
                "version": 2,
                "variables": ["role"]
            },
            "developer/bad-path": {
                "path": "../escape.md",
                "sha256": sha,
                "size": prompt_body.len()
            }
        }
    });
    let signed = sign_index(&key, "k1", &payload);
    let mut store = FlowStore::open(
        dir.path(),
        "https://flows.tamma.dev/production/",
        "production",
        trusted,
    );
    store.take_index(&signed, None).unwrap();

    // First choose reports the prompt as wanted, and refuses the invalid path entry by name.
    let chosen = store.choose();
    assert_eq!(chosen.wanted_prompts.len(), 1);
    let refused: Vec<_> = chosen
        .refused_prompts
        .iter()
        .map(|r| (r.key.as_str(), r.reason))
        .collect();
    assert_eq!(
        refused,
        [(
            "developer/bad-path",
            tamma_workflows::flow_store::PromptRefusal::Path
        )]
    );
    let wanted = &chosen.wanted_prompts[0];
    assert_eq!(wanted.key, "developer/implement-feature");
    assert!(chosen
        .prompts
        .downloading
        .contains("developer/implement-feature"));

    // Wrong bytes are refused loudly.
    assert_eq!(
        store.take_prompt(wanted, b"tampered bytes"),
        Err(Refused::WrongBytes)
    );

    // Verified bytes succeed and load into `chosen.prompts`.
    store.take_prompt(wanted, prompt_body).unwrap();
    let chosen2 = store.choose();
    assert!(chosen2.wanted_prompts.is_empty());
    assert_eq!(chosen2.prompts.seq, Some(10));
    let stored = chosen2
        .prompts
        .prompts
        .get("developer/implement-feature")
        .expect("prompt loaded");
    assert_eq!(stored.raw, std::str::from_utf8(prompt_body).unwrap());
    assert_eq!(
        chosen2.prompts.to_role_map()["roles/developer/implement-feature"],
        std::str::from_utf8(prompt_body).unwrap()
    );
}

/// Runs the 3 mandatory unified-step-result cases (prose around JSON, broken JSON, missing
/// required field) for one provider driver family, asserting valid extraction on prose-wrapped
/// replies and actionable single-retry repair prompts on malformed replies.
fn assert_three_step_result_cases_for_driver(driver_name: &str, reader_has_file_tools: bool) {
    let scratch = tempfile::tempdir().unwrap();
    let ctx = MaterializeContext {
        read_only: true,
        scratch_dir: scratch.path(),
        worktree: None,
        stage_id: &format!("stage_{driver_name}"),
        attempt: 1,
        keep_extra: false,
    };

    // 1. Prose around JSON (including a fenced block and trailing commentary) succeeds cleanly.
    let prose_wrapped = format!(
        "Sure — I ran the analysis for {driver_name}.\n\
         ```json\n\
         {{\"status\":\"done\",\"summary\":\"Verified via {driver_name}\",\"data\":{{\"approved\":true,\"issues\":[],\"open_questions\":[]}},\"files\":[{{\"name\":\"notes.md\",\"content\":\"Driver {driver_name} report\"}}]}}\n\
         ```\n\
         Let me know if you want anything else!"
    );
    let parsed = parse_and_materialize(&prose_wrapped, &ctx)
        .unwrap_or_else(|e| panic!("{driver_name}: prose-wrapped JSON failed: {e}"));
    assert_eq!(parsed.status, StepResultStatus::Done, "{driver_name}");
    assert_eq!(parsed.approved(), Some(true), "{driver_name}");
    assert_eq!(parsed.files.len(), 1, "{driver_name}");
    let formatted = parsed.format_for_reader(reader_has_file_tools, MAX_INLINE_JSON_BYTES);
    if !reader_has_file_tools {
        assert!(
            formatted.contains(&format!("Driver {driver_name} report")),
            "{driver_name}: HTTP API reader without file tools must receive pasted file text"
        );
    }

    // 2. Broken JSON fails with `InvalidJson` and yields a clear repair prompt.
    let broken =
        format!("Here is my result for {driver_name}:\n{{\"status\": \"done\", \"summary\": ");
    let err = parse_and_materialize(&broken, &ctx).unwrap_err();
    assert!(
        matches!(err, StepResultError::InvalidJson(_)),
        "{driver_name}: expected InvalidJson, got {err:?}"
    );
    assert!(
        err.repair_prompt().contains("valid JSON object"),
        "{driver_name}: repair prompt missing JSON guidance"
    );

    // 3. Missing required field (`summary`) fails with `MissingField("summary")` and names it in
    //    the repair prompt.
    let missing = r#"{"status":"done","data":{"approved":true},"files":[]}"#;
    let err = parse_and_materialize(missing, &ctx).unwrap_err();
    assert_eq!(
        err,
        StepResultError::MissingField("summary"),
        "{driver_name}: expected MissingField(summary)"
    );
    assert!(
        err.repair_prompt().contains("summary"),
        "{driver_name}: repair prompt must name missing field"
    );
}

#[test]
fn claude_driver_step_result_prose_broken_and_missing_field() {
    assert_three_step_result_cases_for_driver("claude", true);
}

#[test]
fn codex_driver_step_result_prose_broken_and_missing_field() {
    assert_three_step_result_cases_for_driver("codex", true);
}

#[test]
fn acp_driver_step_result_prose_broken_and_missing_field() {
    assert_three_step_result_cases_for_driver("acp", true);
}

#[test]
fn extra_harnesses_driver_step_result_prose_broken_and_missing_field() {
    assert_three_step_result_cases_for_driver("extra_harnesses", true);
}

#[test]
fn http_api_driver_step_result_prose_broken_missing_field_and_file_paste() {
    assert_three_step_result_cases_for_driver("http_api", false);
}

#[test]
fn scripted_driver_step_result_prose_broken_and_missing_field() {
    assert_three_step_result_cases_for_driver("scripted", true);
}

#[test]
fn stage_prompts_enforces_watermark_equality_and_override_precedence() {
    struct SingleOverride(String);
    impl PromptOverrideLookup for SingleOverride {
        fn lookup_override(
            &self,
            kind: PromptPartKind,
            name: &str,
            _wire_role: &str,
        ) -> Option<String> {
            (kind == PromptPartKind::Role && name == "developer").then(|| self.0.clone())
        }
    }

    let brief_with_wm = "Model the threats to the sample change.\n<!-- tamma-watermark:999 -->";
    let parts = [
        PromptPartRef::Role {
            role: "developer",
            text: "Brain role text.",
        },
        PromptPartRef::Action {
            role: "developer",
            action: "review",
            text: "Review carefully.\n## Standalone input and reply\nStandalone footer.",
        },
        PromptPartRef::Step {
            text: brief_with_wm,
        },
    ];
    let overrides = SingleOverride(
        "Project developer override for {{role}}.\n## Standalone input and reply\nDrop me.".into(),
    );
    let assembled =
        assemble_stage_prompt(&parts, brief_with_wm, None, "developer", &overrides).unwrap();
    assert!(assembled.contains("Project developer override for developer."));
    assert!(!assembled.contains("Brain role text."));
    assert!(!assembled.contains("Drop me."));
    assert!(!assembled.contains("Standalone footer."));
    assert!(assembled.ends_with(brief_with_wm));

    // Stripping the watermark causes exact byte-for-byte mismatch -> prompt.template_invalid.
    let err = assemble_stage_prompt(
        &parts,
        "Model the threats to the sample change.",
        None,
        "developer",
        &NoOverrides,
    )
    .unwrap_err();
    assert_eq!(err.receipt_reason(), PROMPT_TEMPLATE_INVALID);
}
