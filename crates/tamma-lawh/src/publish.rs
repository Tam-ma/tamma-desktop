//! Atomic `start → upload → commit` publication, reads, search, content URLs and GC.
//!
//! * **start** validates the manifest (NFC paths, bounds, MIME), the base version and pins
//!   same-project *proven* blobs for reuse; a hash alone never grants reuse.
//! * **upload** streams each file through SHA-256, size accounting and the cross-chunk secret
//!   scanner before anything is admitted; a hit fails the whole upload with a sanitized 422 and
//!   removes its staging directory.
//! * **commit** reauthorizes, re-checks the base (409 on a stale base) and commits page,
//!   version, manifest, decision revisions, FTS and outbox in one transaction, keyed by an
//!   idempotency receipt.

use std::collections::{BTreeMap, BTreeSet};

use base64::Engine;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::authz::{
    authorize_project, load_project, project_for, readable_projects, Ctx, Need, Project,
};
use crate::blobs::{decrypt_object, encrypt_object, object_key, staging_key};
use crate::crypto::{ct_eq, mac, sha256_hex};
use crate::decisions::{apply_manifest_decisions, DecisionSpec};
use crate::error::{ErrorKind, LawhError, Result};
use crate::events::ev;
use crate::ids::{check_slug, new_id, ulid};
use crate::paths::{validate_manifest, FileDecl};
use crate::scanner::Scanner;
use crate::search::{fts_query, normalize, query_tokens, score, visible_text};
use crate::service::{str_field, Lawh};

/// Staging lifetime before the reaper may claim an upload.
pub const UPLOAD_TTL_MS: i64 = 30 * 60 * 1000;
/// Maximum signed content URL lifetime (4 hours).
pub const MAX_CONTENT_TTL_MS: i64 = 4 * 60 * 60 * 1000;
const CHUNK: usize = 64 * 1024;

/// Typed provenance recorded only by the internal document publisher path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicationSource {
    pub document_id: String,
    pub document_type: String,
    pub schema_version: i64,
    pub revision: i64,
    pub digest: String,
    pub checkpoint: String,
    pub destination: String,
}

/// `lawh.publish_start` parameters (callers can never smuggle a typed source).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PublishStart {
    #[serde(default)]
    pub project: Option<String>,
    pub page: String,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub expected_base_version: Option<i64>,
    pub files: Vec<FileDecl>,
    #[serde(default)]
    pub decisions: Vec<DecisionSpec>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// One inline file for the one-shot `lawh.publish`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InlineFile {
    pub path: String,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub content_base64: Option<String>,
}

/// `lawh.publish` parameters.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PublishRequest {
    #[serde(default)]
    pub project: Option<String>,
    pub page: String,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub expected_base_version: Option<i64>,
    pub files: Vec<InlineFile>,
    #[serde(default)]
    pub decisions: Vec<DecisionSpec>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StagedRequest {
    page: String,
    title: String,
    summary: String,
    tags: Vec<String>,
    decisions: Vec<DecisionSpec>,
    #[serde(default)]
    source: Option<PublicationSource>,
}

impl InlineFile {
    pub fn bytes(&self) -> Result<Vec<u8>> {
        match (&self.content, &self.content_base64) {
            (Some(c), None) => Ok(c.as_bytes().to_vec()),
            (None, Some(b)) => base64::engine::general_purpose::STANDARD
                .decode(b)
                .map_err(|_| LawhError::invalid("content_base64 is not valid base64")),
            _ => Err(LawhError::invalid(
                "each file needs exactly one of content / content_base64",
            )),
        }
    }
}

fn clean_text(s: &str, max: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .take(max)
        .collect()
}

/// Section anchors (`id` on headings / sections / articles) with their visible titles.
pub fn section_anchors(html: &str) -> Vec<(String, String)> {
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut i = 0;
    while let Some(off) = lower[i..].find('<') {
        let start = i + off;
        let Some(end_off) = lower[start..].find('>') else {
            break;
        };
        let end = start + end_off;
        let tag = &lower[start + 1..end];
        let name: String = tag
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        let anchorable = matches!(
            name.as_str(),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "section" | "article"
        );
        if anchorable {
            if let Some(id_pos) = tag.find(" id=\"") {
                let rest = &html[start + 1 + id_pos + 5..end];
                if let Some(q) = rest.find('"') {
                    let id = rest[..q].to_owned();
                    let title = if name.starts_with('h') {
                        let close = format!("</{name}");
                        lower[end + 1..]
                            .find(&close)
                            .map_or(String::new(), |c| visible_text(&html[end + 1..end + 1 + c]))
                    } else {
                        String::new()
                    };
                    if !id.is_empty() && id.len() <= 128 && seen.insert(id.clone()) {
                        out.push((id, title.chars().take(200).collect()));
                    }
                }
            }
        }
        i = end + 1;
        if out.len() >= 2000 {
            break;
        }
    }
    out
}

impl Lawh {
    // ------------------------------------------------------------------ start

    pub fn publish_start(
        &self,
        ctx: &Ctx,
        req: PublishStart,
        source: Option<PublicationSource>,
    ) -> Result<Value> {
        check_slug("page", &req.page)?;
        let files = validate_manifest(&req.files)?;
        crate::decisions::validate_specs(&req.decisions)?;
        if req.tags.len() > 20 {
            return Err(LawhError::invalid("at most 20 tags"));
        }
        let project_ref = req.project.clone().unwrap_or_else(|| "default".into());
        let now = self.now();
        let out = self.tx(|tx| {
            let project = project_for(tx, ctx, &project_ref, Need::Publish)?;
            let current = current_version(tx, ctx.tid(), &project.project_id, &req.page)?;
            check_base(req.expected_base_version, current)?;
            let upload_id = new_id("up", now);
            let staged = StagedRequest {
                page: req.page.clone(),
                title: clean_text(&req.title, 300),
                summary: clean_text(&req.summary, 2000),
                tags: req.tags.iter().map(|t| clean_text(t, 64)).collect(),
                decisions: req.decisions.clone(),
                source: source.clone(),
            };
            tx.execute(
                "INSERT INTO uploads (tenant_id, upload_id, project_id, page_slug, actor, base_version, stage_generation, state, request, created_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, 'staging', ?7, ?8, ?9)",
                params![ctx.tid(), upload_id, project.project_id, req.page, ctx.actor.id(), req.expected_base_version, serde_json::to_string(&staged)?, now, now + UPLOAD_TTL_MS],
            )?;
            let mut needed = Vec::new();
            let mut reused = Vec::new();
            for f in &files {
                // Reuse only after this project's own prior proof of the bytes.
                let proof: Option<String> = tx
                    .query_row(
                        "SELECT p.object_id FROM blob_proofs p JOIN blobs b ON b.tenant_id = p.tenant_id AND b.sha256 = p.sha256 AND b.object_id = p.object_id
                         WHERE p.tenant_id = ?1 AND p.project_id = ?2 AND p.sha256 = ?3 AND b.size = ?4",
                        params![ctx.tid(), project.project_id, f.sha256, i64::try_from(f.size).unwrap_or(i64::MAX)],
                        |r| r.get(0),
                    )
                    .optional()?;
                let (state, oid) = match proof {
                    Some(oid) => {
                        reused.push(f.path.clone());
                        ("reused", Some(oid))
                    }
                    None => {
                        needed.push(f.path.clone());
                        ("pending", None)
                    }
                };
                tx.execute(
                    "INSERT INTO upload_files (tenant_id, upload_id, path, sha256, size, mime, object_id, state) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![ctx.tid(), upload_id, f.path, f.sha256, i64::try_from(f.size).unwrap_or(i64::MAX), f.mime, oid, state],
                )?;
            }
            Ok(json!({"uploadId": upload_id, "stageGeneration": 1, "needed": needed, "reused": reused, "expiresAt": now + UPLOAD_TTL_MS, "baseVersion": current}))
        })?;
        Ok(out)
    }

    // ------------------------------------------------------------------ upload

    pub(crate) fn rpc_publish_upload(&self, ctx: &Ctx, p: Value) -> Result<Value> {
        let upload_id = str_field(&p, "upload_id")?;
        let file: InlineFile = serde_json::from_value(json!({
            "path": p.get("path").cloned().unwrap_or(Value::Null),
            "content": p.get("content").cloned().unwrap_or(Value::Null),
            "content_base64": p.get("content_base64").cloned().unwrap_or(Value::Null),
        }))
        .map_err(|_| LawhError::invalid("upload needs path and content / content_base64"))?;
        let bytes = file.bytes()?;
        self.publish_upload(ctx, &upload_id, &file.path, &bytes)
    }

    /// Streams one declared file into staging (hash, size and secret scan across chunks).
    pub fn publish_upload(
        &self,
        ctx: &Ctx,
        upload_id: &str,
        path: &str,
        bytes: &[u8],
    ) -> Result<Value> {
        let path = crate::paths::normalize_path(path)?;
        let now = self.now();
        let (project_id, sha, size) = self.read(|c| {
            let up = load_upload(c, ctx, upload_id, now)?;
            let project = load_project(c, ctx.tid(), &up.project_id)?.ok_or_else(LawhError::not_found)?;
            authorize_project(c, ctx, &project, Need::Publish)?;
            let row: Option<(String, i64, String)> = c
                .query_row(
                    "SELECT sha256, size, state FROM upload_files WHERE tenant_id = ?1 AND upload_id = ?2 AND path = ?3",
                    params![ctx.tid(), upload_id, path],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let (sha, size, state) = row.ok_or_else(|| LawhError::invalid("path is not declared in this upload"))?;
            if state != "pending" {
                return Err(LawhError::conflict("LAWH.UPLOAD.ALREADY_STAGED", "file already staged"));
            }
            Ok((up.project_id, sha, size))
        })?;
        let mut scanner = Scanner::new();
        let mut hasher = Sha256::new();
        let mut counted: u64 = 0;
        for chunk in bytes.chunks(CHUNK) {
            counted += u64::try_from(chunk.len()).unwrap_or(u64::MAX);
            if counted > crate::paths::MAX_FILE_BYTES {
                break;
            }
            hasher.update(chunk);
            if let Some(class) = scanner.feed(chunk) {
                return self.reject_upload(ctx, upload_id, &project_id, class);
            }
        }
        let digest = hex::encode(hasher.finalize());
        if counted != u64::try_from(size).unwrap_or(0) || !ct_eq(digest.as_bytes(), sha.as_bytes())
        {
            return Err(LawhError::coded_invalid(
                "LAWH.UPLOAD.DIGEST_MISMATCH",
                "bytes do not match the declared size / sha256",
            ));
        }
        let tenant = ctx.tenant.clone();
        let keys = self.keys(&tenant, tenant.sign_epoch)?;
        let oid = ulid(now);
        let sealed = encrypt_object(&keys, ctx.tid(), &sha, &oid, bytes)?;
        self.blobs.put(
            ctx.tid(),
            &staging_key(ctx.tid(), upload_id, &oid)?,
            &sealed,
        )?;
        self.tx(|tx| {
            let changed = tx.execute(
                "UPDATE upload_files SET object_id = ?4, state = 'staged' WHERE tenant_id = ?1 AND upload_id = ?2 AND path = ?3 AND state = 'pending'",
                params![ctx.tid(), upload_id, path, oid],
            )?;
            let live: Option<String> = tx
                .query_row("SELECT state FROM uploads WHERE tenant_id = ?1 AND upload_id = ?2", params![ctx.tid(), upload_id], |r| r.get(0))
                .optional()?;
            if changed != 1 || live.as_deref() != Some("staging") {
                return Err(LawhError::conflict("LAWH.UPLOAD.NOT_STAGING", "upload is no longer staging"));
            }
            Ok(())
        })?;
        Ok(json!({"path": path, "staged": true}))
    }

    fn reject_upload(
        &self,
        ctx: &Ctx,
        upload_id: &str,
        project_id: &str,
        class: &'static str,
    ) -> Result<Value> {
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "UPDATE uploads SET state = 'failed' WHERE tenant_id = ?1 AND upload_id = ?2 AND state = 'staging'",
                params![ctx.tid(), upload_id],
            )?;
            ev("READING_ROOM.UPLOAD.REJECTED", ctx.tid(), json!({"uploadId": upload_id, "ruleClass": class, "projectId": project_id}))
                .project(project_id)
                .by(ctx.actor.kind())
                .emit(tx, now)?;
            Ok(())
        })?;
        self.blobs.remove_staging(ctx.tid(), upload_id)?;
        self.flush();
        Err(LawhError::new(
            ErrorKind::Unprocessable,
            "LAWH.CONTENT.SECRET_DETECTED",
            "upload rejected: key-shaped material detected",
        )
        .with_data(json!({"ruleClass": class})))
    }

    // ------------------------------------------------------------------ commit

    pub(crate) fn rpc_publish_commit(&self, ctx: &Ctx, p: Value) -> Result<Value> {
        let upload_id = str_field(&p, "upload_id")?;
        let key = p
            .get("idempotency_key")
            .and_then(Value::as_str)
            .map(str::to_owned);
        self.publish_commit(ctx, &upload_id, key.as_deref())
    }

    /// Commits a fully staged upload as the next page version.
    pub fn publish_commit(
        &self,
        ctx: &Ctx,
        upload_id: &str,
        idempotency_key: Option<&str>,
    ) -> Result<Value> {
        let now = self.now();
        let request = json!({"upload_id": upload_id});
        let faults = self.cfg.faults.clone();
        let out = self.tx(|tx| {
            let (digest, replay) = Self::receipt_lookup(tx, ctx, "publish.commit", idempotency_key, &request)?;
            if let Some(prev) = replay {
                return Ok(prev);
            }
            let up = load_upload(tx, ctx, upload_id, now)?;
            let project = load_project(tx, ctx.tid(), &up.project_id)?.ok_or_else(LawhError::not_found)?;
            authorize_project(tx, ctx, &project, Need::Publish)?;
            let staged: StagedRequest = serde_json::from_str(&up.request)?;
            let current = current_version(tx, ctx.tid(), &project.project_id, &staged.page)?;
            check_base(up.base_version, current)?;
            let files = upload_files(tx, ctx.tid(), upload_id)?;
            if let Some(f) = files.iter().find(|f| f.state == "pending") {
                return Err(LawhError::coded_invalid("LAWH.UPLOAD.INCOMPLETE", format!("{} files still pending", files.iter().filter(|g| g.state == "pending").count())).with_data(json!({"firstPending": f.path})));
            }
            faults.hit("publish.commit.before_catalog")?;
            let version = current + 1;
            let page_id = upsert_page(tx, ctx, &project, &staged, now)?;
            let mut total: i64 = 0;
            let mut html_text = String::new();
            let mut sections = Vec::new();
            let keys = self.keys_in(tx, &ctx.tenant, ctx.tenant.sign_epoch)?;
            let mut manifest_rows = Vec::new();
            for f in &files {
                let oid = f.object_id.clone().ok_or_else(|| LawhError::internal("staged file without object"))?;
                if f.state == "staged" {
                    let final_key = object_key(ctx.tid(), &f.sha256, &oid)?;
                    self.blobs.promote(ctx.tid(), &staging_key(ctx.tid(), upload_id, &oid)?, &final_key)?;
                    tx.execute(
                        "INSERT INTO blobs (tenant_id, sha256, object_id, size, key_epoch, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![ctx.tid(), f.sha256, oid, f.size, ctx.tenant.sign_epoch, now],
                    )?;
                } else {
                    let still: Option<i64> = tx
                        .query_row("SELECT 1 FROM blobs WHERE tenant_id = ?1 AND sha256 = ?2 AND object_id = ?3", params![ctx.tid(), f.sha256, oid], |r| r.get(0))
                        .optional()?;
                    if still.is_none() {
                        return Err(LawhError::conflict("LAWH.UPLOAD.REUSE_LOST", "a reused object is gone; restart the upload"));
                    }
                }
                tx.execute(
                    "INSERT OR IGNORE INTO blob_proofs (tenant_id, project_id, sha256, object_id) VALUES (?1, ?2, ?3, ?4)",
                    params![ctx.tid(), project.project_id, f.sha256, oid],
                )?;
                total += f.size;
                if f.mime.starts_with("text/html") {
                    let plain = self.load_plain(ctx.tid(), &keys, &f.sha256, &oid, tx)?;
                    let html = String::from_utf8_lossy(&plain).into_owned();
                    if f.path == "index.html" {
                        sections = section_anchors(&html);
                    }
                    html_text.push_str(&visible_text(&html));
                    html_text.push(' ');
                }
                manifest_rows.push((f.path.clone(), f.sha256.clone(), oid, f.size, f.mime.clone()));
            }
            let sections_json: Vec<Value> = sections.iter().map(|(id, t)| json!({"id": id, "title": t})).collect();
            tx.execute(
                "INSERT INTO versions (tenant_id, page_id, version, project_id, total_bytes, file_count, published_by, actor_kind, sections, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![ctx.tid(), page_id, version, project.project_id, total, i64::try_from(files.len()).unwrap_or(0), ctx.actor.id(), ctx.actor.kind(), serde_json::to_string(&sections_json)?, now],
            )?;
            for (path, sha, oid, size, mime) in &manifest_rows {
                tx.execute(
                    "INSERT INTO manifests (tenant_id, page_id, version, path, sha256, object_id, size, mime) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![ctx.tid(), page_id, version, path, sha, oid, size, mime],
                )?;
            }
            if let Some(src) = &staged.source {
                tx.execute(
                    "INSERT INTO publication_sources (tenant_id, page_id, version, document_id, document_type, schema_version, revision, digest, checkpoint, destination)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![ctx.tid(), page_id, version, src.document_id, src.document_type, src.schema_version, src.revision, src.digest, src.checkpoint, src.destination],
                )?;
            }
            let decision_summary = apply_manifest_decisions(tx, ctx, &project, &page_id, version, &staged.decisions, now)?;
            tx.execute(
                "UPDATE pages SET current_version = ?3, title = ?4, summary = ?5, tags = ?6, updated_at = ?7 WHERE tenant_id = ?1 AND page_id = ?2",
                params![ctx.tid(), page_id, version, staged.title, staged.summary, serde_json::to_string(&staged.tags)?, now],
            )?;
            crate::decisions::refresh_page_status(tx, ctx.tid(), &page_id)?;
            index_page(tx, ctx, &project.project_id, &page_id, &staged, &html_text)?;
            tx.execute("UPDATE uploads SET state = 'committed' WHERE tenant_id = ?1 AND upload_id = ?2", params![ctx.tid(), upload_id])?;
            ev("READING_ROOM.VERSION.COMMITTED", ctx.tid(), json!({
                "pageId": page_id, "version": version, "fileCount": files.len(), "totalBytes": total,
                "typed": staged.source.is_some(), "actorKind": ctx.actor.kind(),
            }))
            .project(&project.project_id)
            .tag("pageId", &page_id)
            .by(ctx.actor.kind())
            .emit(tx, now)?;
            crate::hosted::enqueue_publish(tx, ctx.tid(), &page_id, version, now)?;
            if let Some(src) = &staged.source {
                ev("READING_ROOM.LOCAL.PUBLISHED", ctx.tid(), json!({
                    "pageId": page_id, "version": version, "documentId": src.document_id,
                    "documentType": src.document_type, "revision": src.revision, "documentDigest": src.digest,
                }))
                .project(&project.project_id)
                .tag("pageId", &page_id)
                .tag("documentId", &src.document_id)
                .by(ctx.actor.kind())
                .emit(tx, now)?;
            }
            let response = json!({
                "pageId": page_id, "projectId": project.project_id, "slug": staged.page, "version": version,
                "decisions": decision_summary, "sections": sections_json,
            });
            Self::receipt_store(tx, ctx, "publish.commit", idempotency_key, &digest, &response, now)?;
            Ok(response)
        })?;
        self.blobs.remove_staging(ctx.tid(), upload_id)?;
        self.flush();
        Ok(out)
    }

    fn load_plain(
        &self,
        tenant_id: &str,
        keys: &crate::crypto::TenantKeys,
        sha: &str,
        oid: &str,
        conn: &Connection,
    ) -> Result<Vec<u8>> {
        let epoch: i64 = conn.query_row(
            "SELECT key_epoch FROM blobs WHERE tenant_id = ?1 AND sha256 = ?2 AND object_id = ?3",
            params![tenant_id, sha, oid],
            |r| r.get(0),
        )?;
        let stored = self
            .blobs
            .get(tenant_id, &object_key(tenant_id, sha, oid)?)?;
        if i64::from(keys.epoch) == epoch {
            decrypt_object(keys, tenant_id, sha, oid, &stored)
        } else {
            let tenant = self.tenant_by_id_in(conn, tenant_id)?;
            let k = self.keys_in(conn, &tenant, epoch)?;
            decrypt_object(&k, tenant_id, sha, oid, &stored)
        }
    }

    fn tenant_by_id_in(&self, conn: &Connection, tenant_id: &str) -> Result<crate::authz::Tenant> {
        Ok(conn.query_row(
            &format!(
                "SELECT {} FROM tenants WHERE tenant_id = ?1",
                crate::authz::TENANT_COLS
            ),
            [tenant_id],
            crate::authz::tenant_row,
        )?)
    }

    // ------------------------------------------------------------------ one-shot

    /// `lawh.publish`: start + upload every file + commit, under one idempotency key.
    pub fn publish(&self, ctx: &Ctx, req: PublishRequest) -> Result<Value> {
        self.publish_with_source(ctx, req, None)
    }

    pub(crate) fn publish_with_source(
        &self,
        ctx: &Ctx,
        req: PublishRequest,
        source: Option<PublicationSource>,
    ) -> Result<Value> {
        let request = serde_json::to_value(&req)?;
        let key = req.idempotency_key.clone();
        if key.is_some() {
            let replay =
                self.read(|c| Self::receipt_lookup(c, ctx, "publish", key.as_deref(), &request))?;
            if let (_, Some(prev)) = replay {
                return Ok(prev);
            }
        }
        let mut decls = Vec::with_capacity(req.files.len());
        let mut bodies = BTreeMap::new();
        for f in &req.files {
            let bytes = f.bytes()?;
            decls.push(FileDecl {
                path: f.path.clone(),
                size: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
                sha256: sha256_hex(&bytes),
            });
            bodies.insert(crate::paths::normalize_path(&f.path)?, bytes);
        }
        let start = self.publish_start(
            ctx,
            PublishStart {
                project: req.project.clone(),
                page: req.page.clone(),
                title: req.title.clone(),
                summary: req.summary.clone(),
                tags: req.tags.clone(),
                expected_base_version: req.expected_base_version,
                files: decls,
                decisions: req.decisions.clone(),
                idempotency_key: None,
            },
            source,
        )?;
        let upload_id = start["uploadId"].as_str().unwrap_or_default().to_owned();
        for path in start["needed"].as_array().cloned().unwrap_or_default() {
            let path = path.as_str().unwrap_or_default().to_owned();
            let bytes = bodies
                .get(&path)
                .expect("invariant: needed paths come from the published manifest");
            self.publish_upload(ctx, &upload_id, &path, bytes)?;
        }
        let mut out = self.publish_commit(ctx, &upload_id, None)?;
        out["reused"] = start["reused"].clone();
        if key.is_some() {
            let now = self.now();
            self.tx(|tx| {
                let (digest, replay) =
                    Self::receipt_lookup(tx, ctx, "publish", key.as_deref(), &request)?;
                if replay.is_none() {
                    Self::receipt_store(tx, ctx, "publish", key.as_deref(), &digest, &out, now)?;
                }
                Ok(())
            })?;
        }
        Ok(out)
    }

    // ------------------------------------------------------------------ reads

    /// Resolves a page reference (`page_id`, or `project` + slug) inside the tenant.
    pub(crate) fn resolve_page(
        &self,
        conn: &Connection,
        ctx: &Ctx,
        p: &Value,
        need: Need,
    ) -> Result<(Project, PageRow)> {
        let page_ref = str_field(p, "page")?;
        let row = if page_ref.starts_with("pg_") {
            load_page_by_id(conn, ctx.tid(), &page_ref)?
        } else {
            let project_ref = p
                .get("project")
                .and_then(Value::as_str)
                .unwrap_or("default");
            match load_project(conn, ctx.tid(), project_ref)? {
                Some(project) => {
                    load_page_by_slug(conn, ctx.tid(), &project.project_id, &page_ref)?
                }
                None => None,
            }
        };
        let page = row
            .filter(|r| !r.deleted)
            .ok_or_else(LawhError::not_found)?;
        let project =
            load_project(conn, ctx.tid(), &page.project_id)?.ok_or_else(LawhError::not_found)?;
        authorize_project(conn, ctx, &project, need)?;
        Ok((project, page))
    }

    pub fn pages(&self, ctx: &Ctx, p: Value) -> Result<Value> {
        let limit = p
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(50)
            .clamp(1, 200);
        let status = p.get("status").and_then(Value::as_str).map(str::to_owned);
        let project_filter = p.get("project").and_then(Value::as_str).map(str::to_owned);
        self.read(|c| {
            let projects = readable_projects(c, ctx)?;
            let ids: Vec<&str> = projects
                .iter()
                .filter(|pr| project_filter.as_deref().is_none_or(|f| pr.project_id == f || pr.slug == f))
                .map(|pr| pr.project_id.as_str())
                .collect();
            let mut stmt = c.prepare(
                "SELECT page_id, project_id, slug, title, summary, tags, status, current_version, updated_at FROM pages
                 WHERE tenant_id = ?1 AND deleted = 0 AND project_id IN (SELECT value FROM json_each(?2))
                 AND (?3 IS NULL OR status = ?3) ORDER BY updated_at DESC, page_id LIMIT ?4",
            )?;
            let rows = stmt.query_map(params![ctx.tid(), serde_json::to_string(&ids)?, status, i64::try_from(limit).unwrap_or(50)], |r| {
                Ok(json!({
                    "pageId": r.get::<_, String>(0)?, "projectId": r.get::<_, String>(1)?, "slug": r.get::<_, String>(2)?,
                    "title": r.get::<_, String>(3)?, "summary": r.get::<_, String>(4)?,
                    "tags": serde_json::from_str::<Value>(&r.get::<_, String>(5)?).unwrap_or(json!([])),
                    "status": r.get::<_, String>(6)?, "version": r.get::<_, i64>(7)?, "updatedAt": r.get::<_, i64>(8)?,
                }))
            })?;
            let pages: Vec<Value> = rows.collect::<rusqlite::Result<_>>()?;
            let total: i64 = c.query_row(
                "SELECT COUNT(*) FROM pages WHERE tenant_id = ?1 AND deleted = 0 AND project_id IN (SELECT value FROM json_each(?2)) AND (?3 IS NULL OR status = ?3)",
                params![ctx.tid(), serde_json::to_string(&ids)?, status],
                |r| r.get(0),
            )?;
            Ok(json!({"pages": pages, "total": total}))
        })
    }

    /// `lawh.read`: page metadata, one file (default `index.html`), sections and decisions.
    pub fn read_page(&self, ctx: &Ctx, p: Value) -> Result<Value> {
        let path = p
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("index.html")
            .to_owned();
        let path = crate::paths::normalize_path(&path).map_err(|_| LawhError::not_found())?;
        let (project, page, version, file, sections, source) = self.read(|c| {
            let (project, page) = self.resolve_page(c, ctx, &p, Need::Read)?;
            let version = p.get("version").and_then(Value::as_i64).unwrap_or(page.current_version);
            let state: Option<(String, String)> = c
                .query_row(
                    "SELECT state, sections FROM versions WHERE tenant_id = ?1 AND page_id = ?2 AND version = ?3",
                    params![ctx.tid(), page.page_id, version],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (state, sections) = state.ok_or_else(LawhError::not_found)?;
            if state != "live" {
                return Err(LawhError::not_found());
            }
            let file: (String, String, String) = c
                .query_row(
                    "SELECT sha256, object_id, mime FROM manifests WHERE tenant_id = ?1 AND page_id = ?2 AND version = ?3 AND path = ?4",
                    params![ctx.tid(), page.page_id, version, path],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?
                .ok_or_else(LawhError::not_found)?;
            let source: Option<Value> = c
                .query_row(
                    "SELECT document_id, document_type, revision, digest FROM publication_sources WHERE tenant_id = ?1 AND page_id = ?2 AND version = ?3",
                    params![ctx.tid(), page.page_id, version],
                    |r| Ok(json!({"documentId": r.get::<_, String>(0)?, "documentType": r.get::<_, String>(1)?, "revision": r.get::<_, i64>(2)?, "digest": r.get::<_, String>(3)?})),
                )
                .optional()?;
            Ok((project, page, version, file, sections, source))
        })?;
        let (sha, oid, mime) = file;
        let keys = self.keys(&ctx.tenant, ctx.tenant.sign_epoch)?;
        let plain = self.read(|c| self.load_plain(ctx.tid(), &keys, &sha, &oid, c))?;
        let mut out = json!({
            "pageId": page.page_id, "projectId": project.project_id, "slug": page.slug, "title": page.title,
            "status": page.status, "version": version, "currentVersion": page.current_version, "path": path, "mime": mime,
            "sha256": sha, "sections": serde_json::from_str::<Value>(&sections).unwrap_or(json!([])),
        });
        if mime.starts_with("text/") || mime == "application/json" || mime == "image/svg+xml" {
            out["content"] = json!(String::from_utf8_lossy(&plain));
        } else {
            out["contentBase64"] = json!(base64::engine::general_purpose::STANDARD.encode(&plain));
        }
        if let Some(s) = source {
            out["source"] = s;
        }
        Ok(out)
    }

    // ------------------------------------------------------------------ search

    /// Tenant-local search; authorized project / status / tag filters precede the count,
    /// ranking and limit, and ranking uses only authorized text.
    pub fn search(&self, ctx: &Ctx, p: Value) -> Result<Value> {
        let q = str_field(&p, "q")?;
        let limit = usize::try_from(
            p.get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(20)
                .clamp(1, 50),
        )
        .unwrap_or(20);
        let status = p.get("status").and_then(Value::as_str).map(str::to_owned);
        let tag = p.get("tag").and_then(Value::as_str).map(normalize);
        let project_filter = p.get("project").and_then(Value::as_str).map(str::to_owned);
        let tokens = query_tokens(&q);
        let Some(fts) = fts_query(&tokens) else {
            return Ok(json!({"results": [], "total": 0}));
        };
        self.read(|c| {
            let projects = readable_projects(c, ctx)?;
            let ids: Vec<&str> = projects
                .iter()
                .filter(|pr| project_filter.as_deref().is_none_or(|f| pr.project_id == f || pr.slug == f))
                .map(|pr| pr.project_id.as_str())
                .collect();
            let table = &ctx.tenant.fts_table;
            let mut stmt = c.prepare(&format!(
                "SELECT f.page_id, f.project_id, f.title, f.body, f.tags, p.slug, p.title, p.status, p.updated_at
                 FROM {table} f JOIN pages p ON p.tenant_id = ?3 AND p.page_id = f.page_id
                 WHERE {table} MATCH ?1 AND f.project_id IN (SELECT value FROM json_each(?2)) AND p.deleted = 0
                 AND (?4 IS NULL OR p.status = ?4) LIMIT 5000"
            ))?;
            let rows = stmt.query_map(params![fts, serde_json::to_string(&ids)?, ctx.tid(), status], |r| {
                Ok((
                    r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?, r.get::<_, String>(7)?, r.get::<_, i64>(8)?,
                ))
            })?;
            let mut hits = Vec::new();
            for row in rows {
                let (page_id, project_id, ntitle, nbody, ntags, slug, title, pstatus, updated) = row?;
                if let Some(t) = &tag {
                    if !ntags.split(' ').any(|x| x == t) {
                        continue;
                    }
                }
                let s = score(&tokens, &ntitle, &nbody);
                hits.push((s, updated, page_id, project_id, slug, title, pstatus));
            }
            hits.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
            let total = hits.len();
            let results: Vec<Value> = hits
                .into_iter()
                .take(limit)
                .map(|(_, updated, page_id, project_id, slug, title, status)| {
                    json!({"pageId": page_id, "projectId": project_id, "slug": slug, "title": title, "status": status, "updatedAt": updated})
                })
                .collect();
            Ok(json!({"results": results, "total": total}))
        })
    }

    // ------------------------------------------------------------------ content URLs

    pub(crate) fn rpc_content_url(&self, ctx: &Ctx, p: Value) -> Result<Value> {
        let ttl = p
            .get("ttl_ms")
            .and_then(Value::as_i64)
            .unwrap_or(MAX_CONTENT_TTL_MS);
        let (project, page) = self.read(|c| self.resolve_page(c, ctx, &p, Need::Read))?;
        let version = p
            .get("version")
            .and_then(Value::as_i64)
            .unwrap_or(page.current_version);
        self.sign_content_url(ctx, &project.project_id, &page.page_id, version, ttl)
    }

    /// Issues a version-bound bearer token valid for at most four hours.
    pub fn sign_content_url(
        &self,
        ctx: &Ctx,
        project_id: &str,
        page_id: &str,
        version: i64,
        ttl_ms: i64,
    ) -> Result<Value> {
        if !(1..=MAX_CONTENT_TTL_MS).contains(&ttl_ms) {
            return Err(LawhError::invalid("content URL lifetime is 1 ms ..= 4 h"));
        }
        let tenant = self
            .tenant_by_id(ctx.tid())?
            .ok_or_else(LawhError::not_found)?;
        let expiry = self.now() + ttl_ms;
        let keys = self.keys(&tenant, tenant.sign_epoch)?;
        let canon = content_canonical(
            &tenant.tenant_id,
            project_id,
            page_id,
            version,
            expiry,
            tenant.sign_epoch,
            &self.cfg.content_audience,
            tenant.grant_generation,
        );
        let sig = hex::encode(mac(&keys.content_key, &[canon.as_bytes()]));
        let token = format!(
            "v1.{}.{}.{}.{}",
            tenant.sign_epoch, expiry, tenant.grant_generation, sig
        );
        Ok(json!({
            "path": format!("/v/{}/{}/{}/{}/index.html", tenant.tenant_id, project_id, page_id, version),
            "token": token, "expiresAt": expiry, "audience": self.cfg.content_audience,
        }))
    }

    /// Content-origin read: verifies the token over exact coordinates, the current grant
    /// generation, version state, project parent and exact manifest path. Every failure is the
    /// same 404.
    pub fn read_content(
        &self,
        tenant_id: &str,
        project_id: &str,
        page_id: &str,
        version: i64,
        path: &str,
        token: &str,
    ) -> Result<(String, Vec<u8>)> {
        let nf = LawhError::not_found;
        let tenant = self
            .tenant_by_id(tenant_id)?
            .filter(|t| t.state == "active")
            .ok_or_else(nf)?;
        let parts: Vec<&str> = token.split('.').collect();
        if parts.len() != 5 || parts[0] != "v1" {
            return Err(nf());
        }
        let epoch: i64 = parts[1].parse().map_err(|_| nf())?;
        let expiry: i64 = parts[2].parse().map_err(|_| nf())?;
        let grant: i64 = parts[3].parse().map_err(|_| nf())?;
        let now = self.now();
        if expiry <= now
            || expiry > now + MAX_CONTENT_TTL_MS
            || epoch < tenant.verify_epoch
            || epoch > tenant.sign_epoch
        {
            return Err(nf());
        }
        let keys = self.keys(&tenant, epoch)?;
        let canon = content_canonical(
            tenant_id,
            project_id,
            page_id,
            version,
            expiry,
            epoch,
            &self.cfg.content_audience,
            grant,
        );
        let expect = hex::encode(mac(&keys.content_key, &[canon.as_bytes()]));
        if !ct_eq(expect.as_bytes(), parts[4].as_bytes()) || grant != tenant.grant_generation {
            return Err(nf());
        }
        let path = crate::paths::normalize_path(path).map_err(|_| nf())?;
        let (sha, oid, mime) = self.read(|c| {
            let row: Option<(String, String, String)> = c
                .query_row(
                    "SELECT m.sha256, m.object_id, m.mime FROM manifests m
                     JOIN versions v ON v.tenant_id = m.tenant_id AND v.page_id = m.page_id AND v.version = m.version
                     JOIN pages p ON p.tenant_id = v.tenant_id AND p.page_id = v.page_id
                     WHERE m.tenant_id = ?1 AND m.page_id = ?2 AND m.version = ?3 AND m.path = ?4
                     AND v.state = 'live' AND p.deleted = 0 AND p.project_id = ?5 AND v.project_id = ?5",
                    params![tenant_id, page_id, version, path, project_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            row.ok_or_else(nf)
        })?;
        let k = self.keys(&tenant, tenant.sign_epoch)?;
        let plain = self.read(|c| self.load_plain(tenant_id, &k, &sha, &oid, c))?;
        Ok((mime, plain))
    }

    /// Revokes one version (content reads fail immediately).
    pub fn revoke_version(&self, ctx: &Ctx, page_id: &str, version: i64) -> Result<()> {
        let now = self.now();
        self.tx(|tx| {
            let page = load_page_by_id(tx, ctx.tid(), page_id)?.ok_or_else(LawhError::not_found)?;
            let project = load_project(tx, ctx.tid(), &page.project_id)?.ok_or_else(LawhError::not_found)?;
            authorize_project(tx, ctx, &project, Need::Publish)?;
            tx.execute("UPDATE versions SET state = 'revoked' WHERE tenant_id = ?1 AND page_id = ?2 AND version = ?3", params![ctx.tid(), page_id, version])?;
            ev("WORKSPACE.GRANT.CHANGED", ctx.tid(), json!({"change": "version-revoked", "version": version}))
                .project(&project.project_id)
                .tag("pageId", page_id)
                .emit(tx, now)?;
            Ok(())
        })
    }

    // ------------------------------------------------------------------ GC

    /// Reaper: claims abandoned staging uploads by generation and age, removes their staging
    /// objects and any staging directory without a live upload.
    pub fn reap_staging(&self, tenant_id: &str) -> Result<usize> {
        let now = self.now();
        let claimed: Vec<String> = self.tx(|tx| {
            let mut stmt = tx.prepare("SELECT upload_id, stage_generation FROM uploads WHERE tenant_id = ?1 AND state = 'staging' AND expires_at <= ?2")?;
            let rows: Vec<(String, i64)> = stmt.query_map(params![tenant_id, now], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            let mut out = Vec::new();
            for (id, generation) in rows {
                let n = tx.execute(
                    "UPDATE uploads SET state = 'abandoned', stage_generation = stage_generation + 1 WHERE tenant_id = ?1 AND upload_id = ?2 AND state = 'staging' AND stage_generation = ?3",
                    params![tenant_id, id, generation],
                )?;
                if n == 1 {
                    out.push(id);
                }
            }
            Ok(out)
        })?;
        for id in &claimed {
            self.blobs.remove_staging(tenant_id, id)?;
        }
        let live: BTreeSet<String> = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT upload_id FROM uploads WHERE tenant_id = ?1 AND state = 'staging'",
            )?;
            let rows = stmt.query_map([tenant_id], |r| r.get::<_, String>(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })?;
        for dir in self.blobs.list_staging(tenant_id)? {
            if !live.contains(&dir) {
                self.blobs.remove_staging(tenant_id, &dir)?;
            }
        }
        Ok(claimed.len())
    }

    /// Orphan GC for one tenant: deletes catalog blobs with no manifest reference and no live
    /// upload pin, then their exact immutable objects, and reconciles objects on disk with no
    /// catalog row. Traverses only this tenant's catalog and prefix.
    pub fn gc(&self, tenant_id: &str) -> Result<Value> {
        let reaped_uploads = self.reap_staging(tenant_id)?;
        let now = self.now();
        let faults = self.cfg.faults.clone();
        // The catalog lock is held across delete so a concurrent commit cannot pin an object
        // between the reference check and the delete.
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let orphans: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT b.sha256, b.object_id FROM blobs b WHERE b.tenant_id = ?1
                 AND NOT EXISTS (SELECT 1 FROM manifests m WHERE m.tenant_id = b.tenant_id AND m.sha256 = b.sha256 AND m.object_id = b.object_id)
                 AND NOT EXISTS (SELECT 1 FROM upload_files f JOIN uploads u ON u.tenant_id = f.tenant_id AND u.upload_id = f.upload_id
                                 WHERE f.tenant_id = b.tenant_id AND f.sha256 = b.sha256 AND f.object_id = b.object_id AND u.state = 'staging')",
            )?;
            let rows = stmt.query_map([tenant_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for (sha, oid) in &orphans {
            tx.execute(
                "DELETE FROM blob_proofs WHERE tenant_id = ?1 AND sha256 = ?2 AND object_id = ?3",
                params![tenant_id, sha, oid],
            )?;
            tx.execute(
                "DELETE FROM blobs WHERE tenant_id = ?1 AND sha256 = ?2 AND object_id = ?3",
                params![tenant_id, sha, oid],
            )?;
        }
        faults.hit("gc.before_delete")?;
        let known: BTreeSet<String> = {
            let mut stmt =
                tx.prepare("SELECT sha256, object_id FROM blobs WHERE tenant_id = ?1")?;
            let rows = stmt.query_map([tenant_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            let mut set = BTreeSet::new();
            for row in rows {
                let (s, o) = row?;
                set.insert(object_key(tenant_id, &s, &o)?);
            }
            set
        };
        let mut deleted = 0usize;
        for (sha, oid) in &orphans {
            self.blobs
                .delete(tenant_id, &object_key(tenant_id, sha, oid)?)?;
            deleted += 1;
        }
        for key in self.blobs.list_objects(tenant_id)? {
            if !known.contains(&key) {
                self.blobs.delete(tenant_id, &key)?;
                deleted += 1;
            }
        }
        if deleted + reaped_uploads > 0 {
            ev(
                "READING_ROOM.BLOB.REAPED",
                tenant_id,
                json!({"objects": deleted, "uploads": reaped_uploads}),
            )
            .emit(&tx, now)?;
        }
        tx.commit()?;
        drop(conn);
        self.flush();
        Ok(json!({"deletedObjects": deleted, "reapedUploads": reaped_uploads}))
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn content_canonical(
    tenant: &str,
    project: &str,
    page: &str,
    version: i64,
    expiry: i64,
    epoch: i64,
    audience: &str,
    grant: i64,
) -> String {
    format!(
        "lawh-content/v1|{tenant}|{project}|{page}|{version}|{expiry}|{epoch}|{audience}|{grant}"
    )
}

fn check_base(expected: Option<i64>, current: i64) -> Result<()> {
    match expected {
        Some(b) if b != current => Err(LawhError::conflict(
            "LAWH.VERSION.CONFLICT",
            "the page moved past the expected base version",
        )
        .with_data(json!({"currentVersion": current}))),
        _ => Ok(()),
    }
}

fn current_version(
    conn: &Connection,
    tenant_id: &str,
    project_id: &str,
    slug: &str,
) -> Result<i64> {
    Ok(conn
        .query_row(
            "SELECT current_version FROM pages WHERE tenant_id = ?1 AND project_id = ?2 AND slug = ?3",
            params![tenant_id, project_id, slug],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

struct UploadRow {
    project_id: String,
    base_version: Option<i64>,
    request: String,
}

fn load_upload(conn: &Connection, ctx: &Ctx, upload_id: &str, now: i64) -> Result<UploadRow> {
    let row: Option<(String, Option<i64>, String, String, String, i64)> = conn
        .query_row(
            "SELECT project_id, base_version, request, actor, state, expires_at FROM uploads WHERE tenant_id = ?1 AND upload_id = ?2",
            params![ctx.tid(), upload_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    let (project_id, base_version, request, actor, state, expires) =
        row.ok_or_else(LawhError::not_found)?;
    if actor != ctx.actor.id() {
        return Err(LawhError::not_found());
    }
    if state != "staging" || expires <= now {
        return Err(LawhError::conflict(
            "LAWH.UPLOAD.NOT_STAGING",
            "upload is no longer staging",
        ));
    }
    Ok(UploadRow {
        project_id,
        base_version,
        request,
    })
}

struct UploadFile {
    path: String,
    sha256: String,
    size: i64,
    mime: String,
    object_id: Option<String>,
    state: String,
}

fn upload_files(conn: &Connection, tenant_id: &str, upload_id: &str) -> Result<Vec<UploadFile>> {
    let mut stmt = conn.prepare("SELECT path, sha256, size, mime, object_id, state FROM upload_files WHERE tenant_id = ?1 AND upload_id = ?2 ORDER BY path")?;
    let rows = stmt.query_map(params![tenant_id, upload_id], |r| {
        Ok(UploadFile {
            path: r.get(0)?,
            sha256: r.get(1)?,
            size: r.get(2)?,
            mime: r.get(3)?,
            object_id: r.get(4)?,
            state: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A page row.
#[derive(Debug, Clone)]
pub(crate) struct PageRow {
    pub page_id: String,
    pub project_id: String,
    pub slug: String,
    pub title: String,
    pub status: String,
    pub current_version: i64,
    pub deleted: bool,
}

const PAGE_COLS: &str = "page_id, project_id, slug, title, status, current_version, deleted";

fn page_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PageRow> {
    Ok(PageRow {
        page_id: r.get(0)?,
        project_id: r.get(1)?,
        slug: r.get(2)?,
        title: r.get(3)?,
        status: r.get(4)?,
        current_version: r.get(5)?,
        deleted: r.get::<_, i64>(6)? != 0,
    })
}

pub(crate) fn load_page_by_id(
    conn: &Connection,
    tenant_id: &str,
    page_id: &str,
) -> Result<Option<PageRow>> {
    Ok(conn
        .query_row(
            &format!("SELECT {PAGE_COLS} FROM pages WHERE tenant_id = ?1 AND page_id = ?2"),
            params![tenant_id, page_id],
            page_row,
        )
        .optional()?)
}

fn load_page_by_slug(
    conn: &Connection,
    tenant_id: &str,
    project_id: &str,
    slug: &str,
) -> Result<Option<PageRow>> {
    Ok(conn
        .query_row(
            &format!("SELECT {PAGE_COLS} FROM pages WHERE tenant_id = ?1 AND project_id = ?2 AND slug = ?3"),
            params![tenant_id, project_id, slug],
            page_row,
        )
        .optional()?)
}

fn upsert_page(
    conn: &Connection,
    ctx: &Ctx,
    project: &Project,
    staged: &StagedRequest,
    now: i64,
) -> Result<String> {
    if let Some(p) = load_page_by_slug(conn, ctx.tid(), &project.project_id, &staged.page)? {
        return Ok(p.page_id);
    }
    let page_id = new_id("pg", now);
    conn.execute(
        "INSERT INTO pages (tenant_id, page_id, project_id, slug, title, created_by, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
        params![ctx.tid(), page_id, project.project_id, staged.page, staged.title, ctx.actor.id(), now],
    )?;
    Ok(page_id)
}

fn index_page(
    conn: &Connection,
    ctx: &Ctx,
    project_id: &str,
    page_id: &str,
    staged: &StagedRequest,
    text: &str,
) -> Result<()> {
    let table = &ctx.tenant.fts_table;
    let old: Option<i64> = conn
        .query_row(
            "SELECT fts_rowid FROM pages WHERE tenant_id = ?1 AND page_id = ?2",
            params![ctx.tid(), page_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if let Some(rowid) = old {
        conn.execute(&format!("DELETE FROM {table} WHERE rowid = ?1"), [rowid])?;
    }
    let tags = staged
        .tags
        .iter()
        .map(|t| normalize(t))
        .collect::<Vec<_>>()
        .join(" ");
    conn.execute(
        &format!("INSERT INTO {table} (page_id, project_id, title, summary, tags, body) VALUES (?1, ?2, ?3, ?4, ?5, ?6)"),
        params![page_id, project_id, normalize(&staged.title), normalize(&staged.summary), tags, normalize(text)],
    )?;
    let rowid = conn.last_insert_rowid();
    conn.execute(
        "UPDATE pages SET fts_rowid = ?3 WHERE tenant_id = ?1 AND page_id = ?2",
        params![ctx.tid(), page_id, rowid],
    )?;
    Ok(())
}
