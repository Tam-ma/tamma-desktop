//! Builds signed `tamma-local-export-v1` archives (test fixtures and the legacy exporter
//! contract). Deterministic: identical inputs produce identical bytes.

use std::collections::BTreeMap;

use base64::Engine as _;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::archive::{signing_payload, FORMAT, FORMAT_VERSION};

/// An export under construction.
#[derive(Debug, Clone)]
pub struct ExportBuilder {
    pub export_id: String,
    pub created_at: String,
    pub components: BTreeMap<String, Vec<Value>>,
}

impl ExportBuilder {
    pub fn new(export_id: &str) -> Self {
        ExportBuilder {
            export_id: export_id.to_owned(),
            created_at: "2026-01-15T09:30:00Z".into(),
            components: BTreeMap::new(),
        }
    }

    pub fn component(mut self, kind: &str, items: Vec<Value>) -> Self {
        self.components.insert(kind.to_owned(), items);
        self
    }

    /// `(path, bytes)` entries — the manifest first — signed with `key`.
    pub fn entries(&self, key: &SigningKey, key_id: &str) -> Vec<(String, Vec<u8>)> {
        let mut files = Vec::new();
        let mut listed = Vec::new();
        for (kind, items) in &self.components {
            let body = serde_json::to_vec_pretty(&json!({"schema_version": 1, "items": items}))
                .unwrap_or_default();
            listed.push(json!({
                "path": format!("components/{kind}.json"),
                "kind": kind,
                "schema_version": 1,
                "bytes": body.len(),
                "entities": items.len(),
                "sha256": hex::encode(Sha256::digest(&body)),
            }));
            files.push((format!("components/{kind}.json"), body));
        }
        let mut manifest = json!({
            "format": FORMAT,
            "format_version": FORMAT_VERSION,
            "export_id": self.export_id,
            "created_at": self.created_at,
            "source": {"product_version": "0.9.4-legacy", "schema_versions": {"local_store": 7}},
            "components": listed,
        });
        let payload = signing_payload(&manifest);
        let sig = key.sign(&payload);
        manifest["signature"] = json!({
            "algorithm": "ed25519",
            "key_id": key_id,
            "canonical_digest": format!("sha256:{}", hex::encode(Sha256::digest(&payload))),
            "value": base64::engine::general_purpose::STANDARD.encode(sig.to_bytes()),
        });
        let mut out = vec![(
            "manifest.json".to_owned(),
            serde_json::to_vec_pretty(&manifest).unwrap_or_default(),
        )];
        out.extend(files);
        out
    }

    /// The signed `.tar.gz` bytes.
    pub fn build(&self, key: &SigningKey, key_id: &str) -> Vec<u8> {
        pack(&self.entries(key, key_id))
    }
}

/// Packs `(path, bytes)` entries into a deterministic `.tar.gz`.
pub fn pack(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut tar = tar::Builder::new(gz);
    for (path, body) in entries {
        let mut h = tar::Header::new_gnu();
        h.set_size(body.len() as u64);
        h.set_mode(0o644);
        h.set_mtime(0);
        h.set_entry_type(tar::EntryType::Regular);
        let _ = tar.append_data(&mut h, path, body.as_slice());
    }
    // Finishing writes to a gzip encoder over an in-memory vector, which cannot fail.
    let gz = tar.into_inner().expect("an in-memory tar finishes");
    gz.finish().unwrap_or_default()
}

/// A representative legacy export: two custom roles, prompt overrides, conventions, typed
/// documents with lineage, a workflow, budgets, action policies, historic audit events and
/// two provider integrations whose secrets must be re-authorized.
pub fn sample(export_id: &str) -> ExportBuilder {
    ExportBuilder::new(export_id)
        .component(
            "roles",
            vec![
                json!({"id": "release-captain", "display_name": "Release Captain", "description": "Coordinates release trains.", "provider_chain": "reasoning-primary", "default_workspace_mode": "shared", "max_concurrent_instances": 2, "allowed_tools": ["read", "git.status"]}),
                json!({"id": "qa-lead", "display_name": "QA Lead", "description": "Owns the regression plan.", "provider_chain": "review-panel", "default_workspace_mode": "worktree", "max_concurrent_instances": 2}),
            ],
        )
        .component(
            "prompt_overrides",
            vec![
                json!({"id": "roles/release-captain", "body": "You are the release captain for {{project}}. Keep the train on schedule.\n"}),
                json!({"id": "roles/qa-lead", "body": "You own regression quality. Report risks first.\n"}),
            ],
        )
        .component(
            "conventions",
            vec![json!({"id": "commit-style", "body": "Use conventional commits (feat, fix, chore).\n"})],
        )
        .component(
            "documents",
            vec![
                json!({"id": "doc-prd-1", "type": "findings", "title": "Payments revamp findings", "version": 1, "body": {"summary": "Unify checkout flows."}}),
                json!({"id": "doc-arch-1", "type": "design", "title": "Payments design", "version": 2, "parent_id": "doc-prd-1", "body": {"summary": "Event-sourced ledger."}}),
            ],
        )
        .component(
            "workflows",
            vec![json!({"id": "legacy-release", "status": "running", "definition": {"id": "legacy-release", "version": 3, "stages": [{"id": "plan", "kind": "produce", "role": "release-captain", "document": "plan"}, {"id": "verify", "kind": "review", "role": "qa-lead", "document": "review", "depends_on": ["plan"]}]}})],
        )
        .component(
            "budgets",
            vec![json!({"id": "budget-monthly", "scope": "workspace", "limit_usd": 250.0, "period": "monthly"})],
        )
        .component(
            "action_policies",
            vec![
                json!({"id": "pol-merge", "action_key": "effect:forge.pr.merge", "decision": "human"}),
                json!({"id": "pol-push", "action_key": "effect:git.push", "decision": "automated"}),
            ],
        )
        .component(
            "events",
            vec![
                json!({"id": "evt-0001", "sequence": 1, "type": "WORKFLOW.RUN.STARTED", "occurred_at": "2025-11-02T10:00:00Z", "payload": {"workflow": "legacy-release"}}),
                json!({"id": "evt-0002", "sequence": 2, "type": "APPROVAL.REQUEST.GRANTED", "occurred_at": "2025-11-02T11:00:00Z", "payload": {"action": "effect:forge.pr.merge"}}),
                json!({"id": "evt-0003", "sequence": 3, "type": "WORKFLOW.RUN.COMPLETED", "occurred_at": "2025-11-03T09:00:00Z", "payload": {"workflow": "legacy-release"}}),
            ],
        )
        .component(
            "providers",
            vec![
                json!({"id": "prov-claude-work", "provider_instance_id": "claude-work", "integration_kind": "provider", "display_name": "Claude (work)", "secret_requirements": ["oauth_login"]}),
                json!({"id": "int-linear", "integration_kind": "tracker", "display_name": "Linear workspace", "secret_requirements": ["api_key_ref"]}),
            ],
        )
        .component("settings", vec![json!({"id": "set-theme", "key": "ui.theme", "value": "dark"})])
}
