//! D1-3: the signed legacy `tamma-local-export-v1.tar.gz` importer.
//!
//! 1. **Verify everything first** ([`archive::verify`]): bounded in-memory staging, safe
//!    paths, the Ed25519 manifest signature from a trusted exporter key, per-component
//!    checksums, schemas, lineage and a secret scan. Any failure is fail-closed: nothing is
//!    committed and `MIGRATION.IMPORT.FAILED` records only the stable code.
//! 2. **One commit**: the import ledger, deterministic source-ID → target-ID mappings,
//!    entities, historic audit events (deterministic event keys) and re-authorization
//!    requirements land in a single transaction with their DCB events.
//! 3. **Idempotent**: re-importing the same archive returns the original receipt (identical
//!    counts and mappings, no new rows or events); the same `export_id` with different
//!    content is a conflict.
//! 4. **No secrets**: provider and integration credentials are never read; each becomes a
//!    re-authorization checklist item.
//! 5. After commit, imported roles and prompt overrides are materialized into the global
//!    config layer; an existing different file is reported as a collision and never
//!    overwritten.

pub mod archive;
pub mod builder;

use std::path::{Path, PathBuf};

use base64::Engine as _;
use rusqlite::{params, OptionalExtension, Transaction};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::error::{codes, Result, ThreadsError};
use crate::events::{derived_uuid, ev};
use crate::service::{parse, Threads};
use crate::tree::now;
use archive::Verified;

/// A trusted exporter public key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedKey {
    pub key_id: String,
    pub public_key: [u8; 32],
}

impl TrustedKey {
    /// From a base64-encoded 32-byte Ed25519 public key.
    pub fn from_base64(key_id: &str, b64: &str) -> Option<Self> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64.trim())
            .ok()?;
        Some(TrustedKey {
            key_id: key_id.to_owned(),
            public_key: <[u8; 32]>::try_from(bytes.as_slice()).ok()?,
        })
    }
}

/// Reads `import-trust.toml` (`[[keys]] key_id = "…" public_key = "<base64>"`). Missing or
/// malformed files yield no trusted keys (imports then fail closed).
pub fn load_trust_file(path: &Path) -> Vec<TrustedKey> {
    let Ok(content) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(doc) = crate::config::parse_toml(&content, "import-trust.toml") else {
        tracing::warn!("import-trust.toml is malformed; no exporter keys are trusted");
        return Vec::new();
    };
    doc["keys"]
        .as_array()
        .map(|keys| {
            keys.iter()
                .filter_map(|k| {
                    TrustedKey::from_base64(k["key_id"].as_str()?, k["public_key"].as_str()?)
                })
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportParams {
    archive_path: String,
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusParams {
    #[serde(default)]
    import_id: Option<String>,
    #[serde(default)]
    export_id: Option<String>,
    #[serde(default)]
    include_map: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReauthParams {
    requirement_id: String,
}

const ENTITY_KINDS: &[&str] = &[
    "roles",
    "prompt_overrides",
    "conventions",
    "documents",
    "workflows",
    "budgets",
    "action_policies",
    "settings",
];

fn target_id(export_id: &str, kind: &str, source_id: &str) -> String {
    derived_uuid(&["tamma-import-v1", export_id, kind, source_id]).to_string()
}

fn sha(v: &Value) -> String {
    tamma_workflows::canonical::content_digest(v)
}

/// The routing role an imported role inherits from its provider chain.
fn routing_role_for(chain: &str) -> &'static str {
    match chain {
        "coding-primary" => "implementer",
        "review-panel" => "reviewer",
        _ => "planner",
    }
}

/// What materializing imported roles / prompts into the global layer would do.
///
/// Fails (before anything is committed or written) when an imported role cannot be rendered
/// as TOML, rather than materializing an empty role file.
fn materialization_plan(
    global: Option<&Path>,
    v: &Verified,
) -> Result<Vec<(PathBuf, String, Value)>> {
    let Some(g) = global else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for r in v.components.get("roles").into_iter().flatten() {
        let Some(id) = r["id"].as_str() else { continue };
        let chain = r["provider_chain"].as_str().unwrap_or("reasoning-primary");
        let mut role = Map::new();
        role.insert("id".into(), json!(id));
        role.insert("display_name".into(), r["display_name"].clone());
        role.insert(
            "description".into(),
            json!(r["description"].as_str().unwrap_or("Imported legacy role.")),
        );
        role.insert("prompt_template".into(), json!(format!("roles/{id}")));
        role.insert("provider_chain".into(), json!(chain));
        role.insert("routing_role".into(), json!(routing_role_for(chain)));
        role.insert(
            "default_workspace_mode".into(),
            json!(r["default_workspace_mode"]
                .as_str()
                .filter(|m| matches!(*m, "shared" | "worktree" | "scratch"))
                .unwrap_or("shared")),
        );
        role.insert(
            "allowed_tools".into(),
            r.get("allowed_tools").cloned().unwrap_or(json!([])),
        );
        role.insert("denied_tools".into(), json!(["pr_merge", "git_force_push"]));
        role.insert("produces_documents".into(), json!([]));
        role.insert("max_turns".into(), json!(80));
        role.insert(
            "max_concurrent_instances".into(),
            json!(r["max_concurrent_instances"]
                .as_u64()
                .unwrap_or(2)
                .clamp(1, 8)),
        );
        role.insert("mcp_mounts".into(), json!(["tamma-mcp"]));
        role.insert("imported".into(), json!(true));
        let body = crate::config::to_toml(&Value::Object(role)).map_err(|e| {
            ThreadsError::invalid_coded(
                codes::IMPORT_SCHEMA,
                format!("role {id} cannot be written as TOML: {e}"),
            )
        })?;
        out.push((
            g.join("agents").join(format!("{id}.toml")),
            body,
            json!({"kind": "role", "id": id}),
        ));
        let has_prompt = v.components.get("prompt_overrides").is_some_and(|p| {
            p.iter()
                .any(|x| x["id"].as_str() == Some(&format!("roles/{id}")))
        });
        if !has_prompt {
            out.push((
                g.join("templates")
                    .join("prompts")
                    .join("roles")
                    .join(format!("{id}.md")),
                format!(
                    "You are the {}.\n",
                    r["display_name"].as_str().unwrap_or(id)
                ),
                json!({"kind": "prompt", "id": format!("roles/{id}")}),
            ));
        }
    }
    for p in v.components.get("prompt_overrides").into_iter().flatten() {
        let (Some(id), Some(body)) = (p["id"].as_str(), p["body"].as_str()) else {
            continue;
        };
        let rel: PathBuf = id.split('/').collect();
        out.push((
            g.join("templates")
                .join("prompts")
                .join(rel)
                .with_extension("md"),
            body.to_owned(),
            json!({"kind": "prompt", "id": id}),
        ));
    }
    Ok(out)
}

impl Threads {
    pub(crate) fn import_legacy_v1(&self, raw: Value) -> Result<Value> {
        let p: ImportParams = parse(raw)?;
        let path = PathBuf::from(&p.archive_path);
        if !path.is_absolute() {
            return Err(ThreadsError::invalid(
                "archive_path must be an absolute path",
            ));
        }
        let meta = std::fs::metadata(&path)
            .map_err(|_| ThreadsError::invalid("archive_path does not exist"))?;
        if !meta.is_file() {
            return Err(ThreadsError::invalid("archive_path is not a regular file"));
        }
        if meta.len() > archive::MAX_ARCHIVE_BYTES {
            return Err(ThreadsError::invalid_coded(
                codes::IMPORT_ARCHIVE,
                "archive exceeds the size limit",
            ));
        }
        let bytes = std::fs::read(&path)?;
        let verified = match archive::verify(&bytes, &self.cfg.trusted_import_keys) {
            Ok(v) => v,
            Err(e) => {
                let code = e.stable_code().unwrap_or(codes::IMPORT_ARCHIVE).to_owned();
                let archive_sha = crate::config::sha256_hex(&bytes);
                let _ = self.tx(|tx| {
                    ev(
                        "MIGRATION.IMPORT.FAILED",
                        json!({"code": code, "archiveSha256": archive_sha, "committed": false}),
                    )
                    .tag("archiveSha256", &archive_sha)
                    .emit(tx)
                });
                return Err(e);
            }
        };
        let counts: Map<String, Value> = verified
            .components
            .iter()
            .map(|(k, v)| (k.clone(), json!(v.len())))
            .collect();
        if p.dry_run {
            return Ok(json!({
                "verified": true,
                "dry_run": true,
                "export_id": verified.export_id,
                "key_id": verified.key_id,
                "manifest_sha256": verified.manifest_sha256,
                "archive_sha256": verified.archive_sha256,
                "counts": counts,
            }));
        }
        let plan = materialization_plan(self.cfg.global_dir.as_deref(), &verified)?;
        let planned: Vec<Value> = plan
            .iter()
            .map(|(path, body, what)| {
                let state = match std::fs::read_to_string(path) {
                    Err(_) => "write",
                    Ok(existing) if existing == *body => "unchanged",
                    Ok(_) => "collision",
                };
                json!({"kind": what["kind"], "id": what["id"], "action": state})
            })
            .collect();
        let receipt = self.tx(|tx| commit(tx, &verified, &counts, &planned))?;
        // Materialize after the commit; collisions are never overwritten.
        let mut written = 0;
        if receipt["replayed"] != json!(true) {
            for ((path, body, _), planned) in plan.iter().zip(&planned) {
                if planned["action"] == json!("write") && !path.exists() {
                    if let Some(dir) = path.parent() {
                        std::fs::create_dir_all(dir)?;
                    }
                    std::fs::write(path, body)?;
                    written += 1;
                }
            }
        }
        let mut out = receipt;
        out["materialized_files"] = json!(written);
        Ok(out)
    }

    pub(crate) fn import_status(&self, raw: Value) -> Result<Value> {
        let p: StatusParams = parse(raw)?;
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT import_id, export_id, manifest_sha256, status, receipt, started_at, completed_at FROM import_runs
                 WHERE (?1 IS NULL OR import_id = ?1) AND (?2 IS NULL OR export_id = ?2) ORDER BY started_at",
            )?;
            let runs = stmt
                .query_map(params![p.import_id, p.export_id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, Option<String>>(6)?,
                    ))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let mut out = Vec::new();
            for (import_id, export_id, manifest, status, receipt, started, completed) in runs {
                let mut live = Map::new();
                let mut s = c.prepare("SELECT kind, COUNT(*) FROM imported_entities WHERE import_id = ?1 GROUP BY kind ORDER BY kind")?;
                for row in s.query_map([&import_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
                    let (k, n) = row?;
                    live.insert(k, json!(n));
                }
                let events: i64 = c.query_row("SELECT COUNT(*) FROM imported_events WHERE import_id = ?1", [&import_id], |r| r.get(0))?;
                live.insert("events".into(), json!(events));
                let mut s = c.prepare(
                    "SELECT requirement_id, provider_instance_id, integration_kind, display_name, status FROM reauth_requirements WHERE import_id = ?1 ORDER BY requirement_id",
                )?;
                let reauth = s
                    .query_map([&import_id], |r| {
                        Ok(json!({
                            "requirement_id": r.get::<_, String>(0)?,
                            "provider_instance_id": r.get::<_, Option<String>>(1)?,
                            "integration_kind": r.get::<_, String>(2)?,
                            "display_name": r.get::<_, String>(3)?,
                            "status": r.get::<_, String>(4)?,
                        }))
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                let mut entry = json!({
                    "import_id": import_id,
                    "export_id": export_id,
                    "manifest_sha256": manifest,
                    "status": status,
                    "started_at": started,
                    "completed_at": completed,
                    "live_counts": live,
                    "reauth": reauth,
                    "receipt": serde_json::from_str::<Value>(&receipt).unwrap_or(Value::Null),
                });
                if p.include_map {
                    let mut s = c.prepare(
                        "SELECT kind, source_id, target_id, source_sequence, content_sha256 FROM import_source_map WHERE export_id = ?1 ORDER BY kind, source_id",
                    )?;
                    let map = s
                        .query_map([&export_id], |r| {
                            Ok(json!({
                                "kind": r.get::<_, String>(0)?,
                                "source_id": r.get::<_, String>(1)?,
                                "target_id": r.get::<_, String>(2)?,
                                "source_sequence": r.get::<_, Option<i64>>(3)?,
                                "content_sha256": r.get::<_, String>(4)?,
                            }))
                        })?
                        .collect::<std::result::Result<Vec<_>, _>>()?;
                    entry["source_map"] = json!(map);
                }
                out.push(entry);
            }
            Ok(json!({"imports": out}))
        })
    }

    pub(crate) fn import_reauth_complete(&self, raw: Value) -> Result<Value> {
        let p: ReauthParams = parse(raw)?;
        self.tx(|tx| {
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT status, integration_kind FROM reauth_requirements WHERE requirement_id = ?1",
                    [&p.requirement_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((status, kind)) = row else {
                return Err(ThreadsError::not_found("re-authorization requirement does not exist"));
            };
            if status == "completed" {
                return Ok(json!({"requirement_id": p.requirement_id, "status": "completed", "replayed": true}));
            }
            tx.execute(
                "UPDATE reauth_requirements SET status = 'completed', updated_at = ?2 WHERE requirement_id = ?1",
                params![p.requirement_id, now()],
            )?;
            ev(
                "MIGRATION.REAUTH.COMPLETED",
                json!({"requirementId": p.requirement_id, "integrationKind": kind}),
            )
            .tag("requirementId", &p.requirement_id)
            .emit(tx)?;
            Ok(json!({"requirement_id": p.requirement_id, "status": "completed", "replayed": false}))
        })
    }
}

/// The single import commit (or the original receipt on replay).
fn commit(
    tx: &Transaction<'_>,
    v: &Verified,
    counts: &Map<String, Value>,
    planned: &[Value],
) -> Result<Value> {
    let existing: Option<(String, String)> = tx
        .query_row(
            "SELECT manifest_sha256, receipt FROM import_runs WHERE export_id = ?1 AND status = 'completed' ORDER BY started_at LIMIT 1",
            [&v.export_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((manifest, receipt)) = existing {
        if manifest != v.manifest_sha256 {
            return Err(ThreadsError::conflict(
                codes::IMPORT_CONFLICT,
                "this export_id was already imported with different content",
            ));
        }
        let mut r: Value = serde_json::from_str(&receipt)?;
        r["replayed"] = json!(true);
        return Ok(r);
    }
    let import_id =
        derived_uuid(&["tamma-import-run-v1", &v.export_id, &v.manifest_sha256]).to_string();
    let ts = now();
    let mut mapping_digest_input = Vec::new();

    for kind in ENTITY_KINDS {
        for item in v.components.get(*kind).into_iter().flatten() {
            let source = item["id"].as_str().unwrap_or_default();
            let target = target_id(&v.export_id, kind, source);
            let content_sha = sha(item);
            let state = match *kind {
                "workflows" => "imported_paused",
                _ => "imported",
            };
            tx.execute(
                "INSERT INTO import_source_map (export_id, kind, source_id, target_id, source_sequence, content_sha256) VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
                params![v.export_id, kind, source, target, content_sha],
            )?;
            let collision = tx
                .query_row(
                    "SELECT import_id FROM imported_entities WHERE kind = ?1 AND target_id = ?2",
                    params![kind, target],
                    |r| r.get::<_, String>(0),
                )
                .optional()?;
            if collision.is_some() {
                return Err(ThreadsError::conflict(
                    codes::IMPORT_COLLISION,
                    format!("imported {kind} id collides with existing data"),
                ));
            }
            tx.execute(
                "INSERT INTO imported_entities (kind, target_id, import_id, content, content_sha256, state) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![kind, target, import_id, item.to_string(), content_sha, state],
            )?;
            mapping_digest_input.push(json!([kind, source, target, content_sha]));
            if *kind == "workflows" {
                ev(
                    "WORKFLOW.IMPORT.PAUSED",
                    json!({
                        "workflow_id": target,
                        "status": "imported_paused",
                        "sourceId": source,
                        "definitionId": item["definition"]["id"],
                        "version": item["definition"]["version"],
                        "sourceStatus": item["status"],
                        "exportId": v.export_id,
                    }),
                )
                .keyed(derived_uuid(&[
                    "tamma-import-evt-v1",
                    &v.export_id,
                    "workflow",
                    source,
                ]))
                .tag("workflowId", &target)
                .tag("importId", &import_id)
                .emit(tx)?;
            }
        }
    }

    for e in v.components.get("events").into_iter().flatten() {
        let source = e["id"].as_str().unwrap_or_default();
        let seq = i64::try_from(e["sequence"].as_u64().unwrap_or(0)).unwrap_or(0);
        let event_id = derived_uuid(&["tamma-import-evt-v1", &v.export_id, "event", source]);
        let target = event_id.to_string();
        let content_sha = sha(e);
        tx.execute(
            "INSERT INTO import_source_map (export_id, kind, source_id, target_id, source_sequence, content_sha256) VALUES (?1, 'events', ?2, ?3, ?4, ?5)",
            params![v.export_id, source, target, seq, content_sha],
        )?;
        let mut payload = e.get("payload").cloned().unwrap_or(json!({}));
        crate::events::strip_nulls(&mut payload);
        tx.execute(
            "INSERT INTO imported_events (source_event_id, import_id, source_sequence, event_type, occurred_at, payload, tags) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                target,
                import_id,
                seq,
                e["type"].as_str().unwrap_or_default(),
                e["occurred_at"].as_str().unwrap_or_default(),
                payload.to_string(),
                e.get("tags").cloned().unwrap_or(json!({})).to_string()
            ],
        )?;
        mapping_digest_input.push(json!(["events", source, target, content_sha]));
        ev(
            "MIGRATION.EVENT.IMPORTED",
            json!({
                "importId": import_id,
                "sourceEventId": source,
                "sourceSequence": seq,
                "sourceType": e["type"],
                "occurredAt": e["occurred_at"],
                "contentSha256": content_sha,
            }),
        )
        .keyed(event_id)
        .tag("importId", &import_id)
        .emit(tx)?;
    }

    let mut reauth = Vec::new();
    for pr in v.components.get("providers").into_iter().flatten() {
        let source = pr["id"].as_str().unwrap_or_default();
        let requirement = target_id(&v.export_id, "providers", source);
        let kind = crate::tree::clip(pr["integration_kind"].as_str().unwrap_or("provider"), 40);
        let name = crate::tree::clip(pr["display_name"].as_str().unwrap_or(source), 120);
        let instance = pr["provider_instance_id"]
            .as_str()
            .map(|s| crate::tree::clip(s, 64));
        tx.execute(
            "INSERT INTO import_source_map (export_id, kind, source_id, target_id, source_sequence, content_sha256) VALUES (?1, 'providers', ?2, ?3, NULL, ?4)",
            params![v.export_id, source, requirement, sha(pr)],
        )?;
        tx.execute(
            "INSERT INTO reauth_requirements (requirement_id, import_id, provider_instance_id, integration_kind, display_name, status, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6)",
            params![requirement, import_id, instance, kind, name, ts],
        )?;
        mapping_digest_input.push(json!(["providers", source, requirement]));
        ev(
            "MIGRATION.REAUTH.REQUIRED",
            json!({"importId": import_id, "requirementId": requirement, "integrationKind": kind, "displayName": name, "providerInstanceId": instance}),
        )
        .keyed(derived_uuid(&["tamma-import-evt-v1", &v.export_id, "reauth", source]))
        .tag("importId", &import_id)
        .emit(tx)?;
        reauth.push(json!({"requirement_id": requirement, "integration_kind": kind, "display_name": name, "provider_instance_id": instance, "status": "pending"}));
    }

    let mapping_digest = sha(&json!(mapping_digest_input));
    let receipt = json!({
        "import_id": import_id,
        "export_id": v.export_id,
        "key_id": v.key_id,
        "manifest_sha256": v.manifest_sha256,
        "archive_sha256": v.archive_sha256,
        "counts": counts,
        "source_map_digest": mapping_digest,
        "reauth": reauth,
        "materialization": planned,
        "committed_at": ts,
        "replayed": false,
    });
    tx.execute(
        "INSERT INTO import_runs (import_id, export_id, manifest_sha256, archive_sha256, status, receipt, started_at, completed_at) VALUES (?1, ?2, ?3, ?4, 'completed', ?5, ?6, ?6)",
        params![import_id, v.export_id, v.manifest_sha256, v.archive_sha256, receipt.to_string(), ts],
    )?;
    ev(
        "MIGRATION.IMPORT.VERIFIED",
        json!({"importId": import_id, "exportId": v.export_id, "keyId": v.key_id, "manifestSha256": v.manifest_sha256, "archiveSha256": v.archive_sha256}),
    )
    .keyed(derived_uuid(&["tamma-import-evt-v1", &v.export_id, "verified", &v.manifest_sha256]))
    .tag("importId", &import_id)
    .emit(tx)?;
    let config_counts: Map<String, Value> = [
        "roles",
        "prompt_overrides",
        "conventions",
        "action_policies",
        "budgets",
        "settings",
    ]
    .iter()
    .filter_map(|k| counts.get(*k).map(|n| ((*k).to_owned(), n.clone())))
    .collect();
    ev(
        "CONFIG.IMPORT.COMMITTED",
        json!({"importId": import_id, "counts": config_counts, "materialization": planned}),
    )
    .keyed(derived_uuid(&[
        "tamma-import-evt-v1",
        &v.export_id,
        "config",
        &v.manifest_sha256,
    ]))
    .tag("importId", &import_id)
    .emit(tx)?;
    ev(
        "MIGRATION.IMPORT.COMPLETED",
        json!({"importId": import_id, "exportId": v.export_id, "counts": counts, "sourceMapDigest": mapping_digest, "reauthRequired": reauth.len()}),
    )
    .keyed(derived_uuid(&["tamma-import-evt-v1", &v.export_id, "completed", &v.manifest_sha256]))
    .tag("importId", &import_id)
    .emit(tx)?;
    Ok(receipt)
}
