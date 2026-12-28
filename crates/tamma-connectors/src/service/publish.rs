//! `tracker.linear.doc.*` (D8-4): one-way-authoritative, two-way-aware document publication.
//!
//! The accepted local revision is the only source. A remote edit made since Tamma's last
//! observation is never overwritten: it is retained verbatim as a proposal and the publish is
//! refused until a human resolves it (`keep_local` republishes, `accept_remote` acknowledges
//! the remote body as input for a new local revision, `retain_fork` detaches the mapping).
//! A lost create response is recovered by locating the provenance marker remotely.

use std::path::PathBuf;

use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

use super::accounts::{Account, Sel};
use super::{parse, Commit, Connectors, Mutation, NonRepoService, RepoGuardProof};
use crate::error::{codes, ConnectorError, Result};
use crate::events::ev;
use crate::ids::{validate_remote_id, LINEAR_GRAPHQL_URL};
use crate::linear as model;
use crate::publish::{body_digest, marker_field, render, render_typed, Source};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RepoSource {
    repo_path: PathBuf,
    /// Repository-relative Markdown path.
    path: String,
    /// Commit to publish (default: the accepted ref's tip).
    #[serde(default)]
    revision: Option<String>,
    /// The accepted branch the revision must be reachable from.
    #[serde(default = "default_accepted")]
    accepted_ref: String,
}

fn default_accepted() -> String {
    "HEAD".into()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublishParams {
    #[serde(flatten)]
    sel: Sel,
    /// Linear project that receives the document.
    linear_project_id: String,
    #[serde(default)]
    repo: Option<RepoSource>,
    /// D4 typed document id (must be `accepted`).
    #[serde(default)]
    document_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    command_id: Option<String>,
    #[serde(default)]
    confirmed: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Resolution {
    KeepLocal,
    AcceptRemote,
    RetainFork,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReconcileParams {
    #[serde(flatten)]
    sel: Sel,
    publication_id: String,
    #[serde(default)]
    proposal_id: Option<String>,
    #[serde(default)]
    resolution: Option<Resolution>,
    #[serde(default)]
    command_id: Option<String>,
    #[serde(default)]
    confirmed: bool,
}

#[derive(Debug, Clone)]
struct Publication {
    publication_id: String,
    account_id: String,
    target_scope: String,
    source_key: String,
    remote_document_id: Option<String>,
    title: String,
    last_revision: String,
    remote_version: Option<String>,
    remote_body_digest: Option<String>,
    status: String,
}

impl Publication {
    fn to_json(&self) -> Value {
        json!({
            "publication_id": self.publication_id, "account_id": self.account_id,
            "linear_project_id": self.target_scope, "source_key": self.source_key,
            "remote_document_id": self.remote_document_id, "title": self.title,
            "last_revision": self.last_revision, "remote_version": self.remote_version,
            "status": self.status,
        })
    }
}

const PUB_SELECT: &str =
    "SELECT publication_id, account_id, target_scope, source_key, remote_document_id,
    title, last_revision, remote_version, remote_body_digest, status FROM publications";

fn pub_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Publication> {
    Ok(Publication {
        publication_id: r.get(0)?,
        account_id: r.get(1)?,
        target_scope: r.get(2)?,
        source_key: r.get(3)?,
        remote_document_id: r.get(4)?,
        title: r.get(5)?,
        last_revision: r.get(6)?,
        remote_version: r.get(7)?,
        remote_body_digest: r.get(8)?,
        status: r.get(9)?,
    })
}

fn find_publication(
    c: &Connection,
    account: &str,
    scope: &str,
    key: &str,
) -> Result<Option<Publication>> {
    Ok(c.query_row(
        &format!("{PUB_SELECT} WHERE account_id = ?1 AND target_scope = ?2 AND source_key = ?3"),
        params![account, scope, key],
        pub_row,
    )
    .optional()?)
}

fn load_publication(c: &Connection, id: &str) -> Result<Option<Publication>> {
    Ok(c.query_row(
        &format!("{PUB_SELECT} WHERE publication_id = ?1"),
        [id],
        pub_row,
    )
    .optional()?)
}

fn proposals(c: &Connection, publication_id: &str) -> Result<Vec<Value>> {
    let mut stmt = c.prepare_cached(
        "SELECT proposal_id, remote_version, remote_body, remote_body_digest, base_digest, local_revision, status, created_at
         FROM publication_proposals WHERE publication_id = ?1 ORDER BY created_at, proposal_id",
    )?;
    let rows = stmt.query_map([publication_id], |r| {
        Ok(json!({
            "proposal_id": r.get::<_, String>(0)?, "remote_version": r.get::<_, String>(1)?,
            "remote_body": r.get::<_, String>(2)?, "remote_body_digest": r.get::<_, String>(3)?,
            "base_digest": r.get::<_, String>(4)?, "local_revision": r.get::<_, String>(5)?,
            "status": r.get::<_, String>(6)?, "created_at": r.get::<_, String>(7)?,
        }))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A remote Linear document as observed.
#[derive(Debug, Clone)]
struct Remote {
    id: String,
    content: String,
    version: String,
    url: Option<String>,
}

fn remote_of(node: &Value) -> Option<Remote> {
    Some(Remote {
        id: node["id"].as_str()?.to_owned(),
        content: node["content"].as_str().unwrap_or_default().to_owned(),
        version: node["updatedAt"].as_str().unwrap_or_default().to_owned(),
        url: node["url"].as_str().map(str::to_owned),
    })
}

fn doc_event(p: &Publication, status: &str, revision: &str, extra: Value) -> crate::events::Ev {
    let mut payload = json!({
        "publication_id": p.publication_id, "account_id": p.account_id,
        "linear_project_id": p.target_scope, "source_key": p.source_key,
        "remote_document_id": p.remote_document_id, "revision": revision, "status": status,
    });
    if let (Some(o), Value::Object(e)) = (payload.as_object_mut(), extra) {
        o.extend(e);
    }
    ev("TRACKER.LINEAR.DOCUMENT_CHANGED", payload)
        .tag("accountId", &p.account_id)
        .tag("publicationId", &p.publication_id)
}

impl Connectors {
    /// Builds the canonical source from an accepted repository revision or D4 document.
    fn publication_source(&self, p: &PublishParams) -> Result<Source> {
        match (&p.repo, &p.document_id) {
            (Some(r), None) => {
                let path = r.path.trim_start_matches("./");
                if path.is_empty()
                    || path.starts_with('/')
                    || path.split('/').any(|s| s == "..")
                    || path.chars().any(|c| c.is_whitespace() || c.is_control())
                {
                    return Err(ConnectorError::invalid(
                        "`path` must be a clean repository-relative path",
                    ));
                }
                let git = self.git()?;
                let repo = tamma_git::RepoIdentity::discover(git, &r.repo_path)?;
                let top = repo.toplevel.clone();
                tamma_git::runner::validate_user_ref(&r.accepted_ref)?;
                let accepted = git.resolve_commit(&top, &r.accepted_ref)?.oid;
                let revision = match &r.revision {
                    Some(rev) => {
                        tamma_git::runner::validate_user_ref(rev)?;
                        git.resolve_commit(&top, rev)?.oid
                    }
                    None => accepted.clone(),
                };
                if !git.is_ancestor(&top, &revision, &accepted)? {
                    return Err(ConnectorError::coded(
                        tamma_core::ErrorCode::InvalidRequest,
                        codes::PUBLISH_NOT_ACCEPTED,
                        format!(
                            "revision {revision} is not reachable from the accepted ref `{}`",
                            r.accepted_ref
                        ),
                    ));
                }
                let out = git
                    .cmd(&top)
                    .arg("show")
                    .arg(format!("{revision}:{path}"))
                    .run_allow_fail()?;
                if !out.success() {
                    return Err(ConnectorError::not_found(format!(
                        "`{path}` does not exist at {revision}"
                    )));
                }
                let markdown = out.text();
                let title = p.title.clone().unwrap_or_else(|| {
                    markdown
                        .lines()
                        .find_map(|l| l.strip_prefix("# "))
                        .map(str::to_owned)
                        .unwrap_or_else(|| path.to_owned())
                });
                Ok(Source {
                    key: format!("repo:{}:{path}", repo.repo_id),
                    document_id: path.to_owned(),
                    document_type: "repo_file".into(),
                    schema_version: 1,
                    revision,
                    title,
                    markdown,
                    permalink: None,
                })
            }
            (None, Some(id)) => {
                validate_remote_id("document_id", id)?;
                let source = self.document_source().ok_or_else(|| {
                    ConnectorError::unsupported(
                        "typed document publication needs the workflow runtime",
                    )
                })?;
                let doc = source(id)?;
                let state = doc["state"].as_str().unwrap_or_default();
                if state != "accepted" {
                    return Err(ConnectorError::coded(
                        tamma_core::ErrorCode::InvalidRequest,
                        codes::PUBLISH_NOT_ACCEPTED,
                        format!(
                            "document `{id}` is `{state}`; only accepted revisions are published"
                        ),
                    )
                    .with_detail(json!({"state": state})));
                }
                let env = &doc["envelope"];
                let body = &env["body"];
                let markdown = body["markdown"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| render_typed(body));
                let revision = env["content_digest"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| env["revision"].to_string());
                let lineage = env["lineage_id"].as_str().unwrap_or(id);
                let doc_type = env["document_type"]
                    .as_str()
                    .unwrap_or("document")
                    .to_owned();
                Ok(Source {
                    key: format!("doc:{lineage}"),
                    document_id: id.clone(),
                    title: p
                        .title
                        .clone()
                        .or_else(|| body["title"].as_str().map(str::to_owned))
                        .unwrap_or_else(|| format!("{doc_type} {id}")),
                    document_type: doc_type,
                    schema_version: u32::try_from(env["schema_version"].as_u64().unwrap_or(1))
                        .unwrap_or(1),
                    revision,
                    markdown,
                    permalink: None,
                })
            }
            _ => Err(ConnectorError::invalid(
                "pass exactly one of `repo` or `document_id`",
            )),
        }
    }

    fn fetch_document(&self, account: &Account, url: &str, id: &str) -> Result<Option<Remote>> {
        self.budgets
            .note_complexity(&Self::budget_key(account), model::DOCUMENT_COST);
        let resp = self.with_api(
            account,
            Some(url),
            RepoGuardProof::for_non_repo_service(NonRepoService::Linear),
            |api| api.graphql(url, "Document", model::DOCUMENT, json!({"id": id}), false),
        )?;
        Ok(remote_of(&resp.data["document"]))
    }

    /// Lost-response recovery: a remote document carrying this source's provenance marker.
    fn find_marked(
        &self,
        account: &Account,
        url: &str,
        project: &str,
        document_id: &str,
        ops: &[String],
    ) -> Result<Option<Remote>> {
        let first = model::PROJECT_DOCUMENTS_FIRST;
        self.budgets
            .note_complexity(&Self::budget_key(account), first * 4 + 1);
        let resp = self.with_api(
            account,
            Some(url),
            RepoGuardProof::for_non_repo_service(NonRepoService::Linear),
            |api| {
                api.graphql(
                    url,
                    "ProjectDocuments",
                    model::PROJECT_DOCUMENTS,
                    json!({"projectId": project, "first": first}),
                    false,
                )
            },
        )?;
        Ok(resp.data["documents"]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(remote_of)
            .find(|d| {
                marker_field(&d.content, "document_id").as_deref() == Some(document_id)
                    && marker_field(&d.content, "op").is_some_and(|op| ops.contains(&op))
            }))
    }

    /// Retains a remote edit as a proposal (idempotent per remote body).
    fn retain_proposal(
        &self,
        p: &Publication,
        remote: &Remote,
        local_revision: &str,
        actor: &str,
    ) -> Result<String> {
        let digest = body_digest(&remote.content);
        let base = p.remote_body_digest.clone().unwrap_or_default();
        let now = tamma_core::now_rfc3339();
        let pc = p.clone();
        let remote = remote.clone();
        let local_revision = local_revision.to_owned();
        let actor = actor.to_owned();
        self.tx(move |tx| {
            let existing: Option<String> = tx
                .query_row(
                    "SELECT proposal_id FROM publication_proposals WHERE publication_id = ?1 AND remote_body_digest = ?2",
                    params![pc.publication_id, digest],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = existing {
                return Ok(id);
            }
            let id = format!("prop_{}", uuid::Uuid::now_v7().simple());
            tx.execute(
                "INSERT INTO publication_proposals (proposal_id, publication_id, remote_version, remote_body,
                    remote_body_digest, base_digest, local_revision, actor, status, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'open', ?9)",
                params![id, pc.publication_id, remote.version, remote.content, digest, base, local_revision, actor, now],
            )?;
            tx.execute(
                "UPDATE publications SET status = 'conflict', updated_at = ?2 WHERE publication_id = ?1",
                params![pc.publication_id, now],
            )?;
            doc_event(&pc, "conflict", &local_revision, json!({"proposal_id": id, "remote_version": remote.version})).emit(tx)?;
            Ok(id)
        })
    }

    fn conflict_error(p: &Publication, proposal_id: &str) -> ConnectorError {
        ConnectorError::conflict(
            codes::PUBLISH_CONFLICT,
            "the Linear document was edited remotely since the last publication; the edit was retained as a proposal",
        )
        .with_detail(json!({"publication_id": p.publication_id, "proposal_id": proposal_id}))
    }

    pub(super) fn linear_doc_publish(&self, raw: Value, principal: &str) -> Result<Value> {
        let raw_params = raw.clone();
        let p: PublishParams = parse(raw)?;
        validate_remote_id("linear_project_id", &p.linear_project_id)?;
        let account = self.resolve(&p.sel, "publication")?;
        account.require_writable("documents")?;
        let source = self.publication_source(&p)?;
        let url = LINEAR_GRAPHQL_URL.to_owned();
        let acct = account.account_id.clone();
        let project = p.linear_project_id.clone();
        let mut publication = self.read(|c| find_publication(c, &acct, &project, &source.key))?;
        if publication.is_none() {
            // Lost create response: adopt the marked remote document instead of creating twice.
            // Only a document carrying the op id of a create *this daemon* dispatched with an
            // unknown outcome (same account, project and source key) is adopted; a marker
            // anyone could paste into Linear is never trusted on its own.
            let target = format!("publication:{acct}:{project}:{}", source.key);
            let ambiguous: Vec<String> = self.read(|c| {
                let mut stmt = c.prepare_cached(
                    "SELECT command_id FROM outbox_mutations
                     WHERE scope = 'tracker.linear.doc.publish' AND account_id = ?1 AND target = ?2
                       AND state IN ('uncertain', 'dispatched')",
                )?;
                let rows = stmt.query_map(params![acct, target], |r| r.get(0))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })?;
            let found = if ambiguous.is_empty() {
                None
            } else {
                self.find_marked(&account, &url, &project, &source.document_id, &ambiguous)?
            };
            if let Some(remote) = found {
                let pid = format!("pub_{}", uuid::Uuid::now_v7().simple());
                let now = tamma_core::now_rfc3339();
                // The remote revision claim is not trusted: an unknown revision forces the next
                // publish to compare bodies and republish the accepted source.
                let rev = String::new();
                let rec = Publication {
                    publication_id: pid,
                    account_id: acct.clone(),
                    target_scope: project.clone(),
                    source_key: source.key.clone(),
                    remote_document_id: Some(remote.id.clone()),
                    title: source.title.clone(),
                    last_revision: rev.clone(),
                    remote_version: Some(remote.version.clone()),
                    remote_body_digest: Some(body_digest(&remote.content)),
                    status: "published".into(),
                };
                let r2 = rec.clone();
                let op = marker_field(&remote.content, "op").unwrap_or_default();
                let body = remote.content.clone();
                self.tx(|tx| {
                    tx.execute(
                        "INSERT INTO publications (publication_id, account_id, target_scope, source_key, remote_document_id,
                            title, last_revision, rendered_digest, rendered_body, remote_version, remote_body_digest, op_id,
                            status, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?8, ?11, 'published', ?12)",
                        params![r2.publication_id, r2.account_id, r2.target_scope, r2.source_key, r2.remote_document_id,
                                r2.title, r2.last_revision, r2.remote_body_digest, body, r2.remote_version, op, now],
                    )?;
                    tx.execute(
                        "UPDATE outbox_mutations SET state = 'settled', detail = 'recovered from provenance marker',
                            updated_at = ?3 WHERE scope = 'tracker.linear.doc.publish' AND command_id = ?1 AND target = ?2",
                        params![op, target, now],
                    )?;
                    doc_event(&r2, "recovered", "unknown", json!({})).emit(tx)
                })?;
                publication = Some(rec);
            }
        }
        match publication {
            None => self.publish_create(
                principal,
                &account,
                &url,
                &project,
                &source,
                &raw_params,
                p.command_id,
                p.confirmed,
            ),
            Some(pubrec) => self.publish_update(
                principal,
                &account,
                &url,
                pubrec,
                &source,
                &raw_params,
                p.command_id,
                p.confirmed,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn publish_create(
        &self,
        principal: &str,
        account: &Account,
        url: &str,
        project: &str,
        source: &Source,
        raw_params: &Value,
        command_id: Option<String>,
        confirmed: bool,
    ) -> Result<Value> {
        let op_id = command_id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
        let rendered = render(source, &op_id);
        let account_id = account.account_id.clone();
        let source_c = source.clone();
        let project_s = project.to_owned();
        self.mutate(
            Mutation {
                scope: "tracker.linear.doc.publish",
                principal,
                // The rendered marker's op id is the outbox command id (recovery key).
                command_id: Some(op_id.clone()),
                params: raw_params,
                action_key: "effect:tracker.issue.update",
                confirmed,
                account,
                target: format!("publication:{}:{}:{}", account.account_id, project, source.key),
                metadata: None,
            },
            || {
                self.budgets.note_complexity(&Self::budget_key(account), model::DOCUMENT_COST);
                let input = json!({"title": source_c.title, "content": rendered, "projectId": project_s});
                let resp = self.with_api(
                    account,
                    Some(url),
                    RepoGuardProof::for_non_repo_service(NonRepoService::Linear),
                    |api| {
                        api.graphql(
                            url,
                            "DocumentCreate",
                            model::DOCUMENT_CREATE,
                            json!({"input": input}),
                            true,
                        )
                    },
                )?;
                if self.faults().hit("publish.create.after_dispatch") {
                    return Err(ConnectorError::coded(
                        tamma_core::ErrorCode::Internal,
                        codes::UNCERTAIN,
                        "injected fault: create response lost",
                    ));
                }
                let remote = remote_of(&resp.data["documentCreate"]["document"]).ok_or_else(|| {
                    ConnectorError::coded(
                        tamma_core::ErrorCode::Internal,
                        codes::REMOTE,
                        resp.errors.first().cloned().unwrap_or_else(|| "Linear rejected the document".into()),
                    )
                })?;
                let rec = Publication {
                    publication_id: format!("pub_{}", uuid::Uuid::now_v7().simple()),
                    account_id: account_id.clone(),
                    target_scope: project_s.clone(),
                    source_key: source_c.key.clone(),
                    remote_document_id: Some(remote.id.clone()),
                    title: source_c.title.clone(),
                    last_revision: source_c.revision.clone(),
                    remote_version: Some(remote.version.clone()),
                    remote_body_digest: Some(body_digest(&remote.content)),
                    status: "published".into(),
                };
                let response = json!({"status": "created", "publication": rec.to_json(), "url": remote.url});
                let rendered_digest = body_digest(&rendered);
                let rendered = rendered.clone();
                let op = op_id.clone();
                let commit: Commit = Box::new(move |tx| {
                    tx.execute(
                        "INSERT INTO publications (publication_id, account_id, target_scope, source_key, remote_document_id,
                            title, last_revision, rendered_digest, rendered_body, remote_version, remote_body_digest, op_id,
                            status, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'published', ?13)",
                        params![rec.publication_id, rec.account_id, rec.target_scope, rec.source_key, rec.remote_document_id,
                                rec.title, rec.last_revision, rendered_digest, rendered, rec.remote_version,
                                rec.remote_body_digest, op, tamma_core::now_rfc3339()],
                    )?;
                    doc_event(&rec, "published", &rec.last_revision, json!({"operation": "create"})).emit(tx)
                });
                Ok((response, commit))
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn publish_update(
        &self,
        principal: &str,
        account: &Account,
        url: &str,
        p: Publication,
        source: &Source,
        raw_params: &Value,
        command_id: Option<String>,
        confirmed: bool,
    ) -> Result<Value> {
        if p.status == "forked" {
            return Err(ConnectorError::conflict(
                codes::PUBLISH_CONFLICT,
                "the publication was detached as a fork",
            )
            .with_detail(json!({"publication_id": p.publication_id})));
        }
        let remote_id = p
            .remote_document_id
            .clone()
            .ok_or_else(|| ConnectorError::internal("publication has no remote document"))?;
        let Some(remote) = self.fetch_document(account, url, &remote_id)? else {
            let pc = p.clone();
            self.tx(|tx| {
                tx.execute(
                    "UPDATE publications SET status = 'tombstoned', updated_at = ?2 WHERE publication_id = ?1",
                    params![pc.publication_id, tamma_core::now_rfc3339()],
                )?;
                doc_event(&pc, "tombstoned", &pc.last_revision, json!({})).emit(tx)
            })?;
            return Err(ConnectorError::coded(
                tamma_core::ErrorCode::Conflict,
                codes::PUBLISH_TOMBSTONED,
                "the Linear document was deleted remotely; it is not recreated silently",
            )
            .with_detail(json!({"publication_id": p.publication_id})));
        };
        let remote_digest = body_digest(&remote.content);
        let open: i64 = self.read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM publication_proposals WHERE publication_id = ?1 AND status = 'open'",
                [&p.publication_id],
                |r| r.get(0),
            )?)
        })?;
        if p.remote_body_digest.as_deref() != Some(remote_digest.as_str()) {
            let proposal = self.retain_proposal(&p, &remote, &source.revision, principal)?;
            return Err(Self::conflict_error(&p, &proposal));
        }
        if open > 0 {
            let first = self
                .read(|c| proposals(c, &p.publication_id))?
                .into_iter()
                .find(|x| x["status"] == "open")
                .and_then(|x| x["proposal_id"].as_str().map(str::to_owned))
                .unwrap_or_default();
            return Err(Self::conflict_error(&p, &first));
        }
        if p.last_revision == source.revision && p.status == "published" {
            return Ok(json!({"status": "unchanged", "publication": p.to_json()}));
        }
        let op_id = command_id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
        let rendered = render(source, &op_id);
        let (title, revision) = (source.title.clone(), source.revision.clone());
        self.push_update(
            principal,
            account,
            url,
            p,
            remote_id,
            (title, revision, rendered, op_id),
            raw_params,
            command_id,
            confirmed,
        )
    }

    /// Writes a rendered body over the remote document `remote_id` and records the new baseline.
    #[allow(clippy::too_many_arguments)]
    fn push_update(
        &self,
        principal: &str,
        account: &Account,
        url: &str,
        p: Publication,
        remote_id: String,
        (title, revision, rendered, op_id): (String, String, String, String),
        raw_params: &Value,
        command_id: Option<String>,
        confirmed: bool,
    ) -> Result<Value> {
        self.mutate(
            Mutation {
                scope: "tracker.linear.doc.publish",
                principal,
                command_id,
                params: raw_params,
                action_key: "effect:tracker.issue.update",
                confirmed,
                account,
                target: format!("publication:{}", p.publication_id),
                metadata: None,
            },
            || {
                self.budgets.note_complexity(&Self::budget_key(account), model::DOCUMENT_COST);
                let input = json!({"title": title, "content": rendered});
                let resp = self.with_api(
                    account,
                    Some(url),
                    RepoGuardProof::for_non_repo_service(NonRepoService::Linear),
                    |api| {
                        api.graphql(
                            url,
                            "DocumentUpdate",
                            model::DOCUMENT_UPDATE,
                            json!({"id": remote_id, "input": input}),
                            true,
                        )
                    },
                )?;
                let remote = remote_of(&resp.data["documentUpdate"]["document"]).ok_or_else(|| {
                    ConnectorError::coded(
                        tamma_core::ErrorCode::Internal,
                        codes::REMOTE,
                        resp.errors.first().cloned().unwrap_or_else(|| "Linear rejected the update".into()),
                    )
                })?;
                let mut rec = p.clone();
                rec.last_revision = revision.clone();
                rec.title = title.clone();
                rec.remote_version = Some(remote.version.clone());
                rec.remote_body_digest = Some(body_digest(&remote.content));
                rec.status = "published".into();
                let response = json!({"status": "updated", "publication": rec.to_json(), "url": remote.url});
                let rendered_digest = body_digest(&rendered);
                let rendered = rendered.clone();
                let op = op_id.clone();
                let commit: Commit = Box::new(move |tx| {
                    tx.execute(
                        "UPDATE publications SET title = ?2, last_revision = ?3, rendered_digest = ?4, rendered_body = ?5,
                            remote_version = ?6, remote_body_digest = ?7, op_id = ?8, status = ?9, updated_at = ?10
                         WHERE publication_id = ?1",
                        params![rec.publication_id, rec.title, rec.last_revision, rendered_digest, rendered,
                                rec.remote_version, rec.remote_body_digest, op, rec.status, tamma_core::now_rfc3339()],
                    )?;
                    doc_event(&rec, "published", &rec.last_revision, json!({"operation": "update"})).emit(tx)
                });
                Ok((response, commit))
            },
        )
    }

    pub(super) fn linear_doc_reconcile(&self, raw: Value, principal: &str) -> Result<Value> {
        let raw_params = raw.clone();
        let p: ReconcileParams = parse(raw)?;
        validate_remote_id("publication_id", &p.publication_id)?;
        let mut sel = p.sel.clone();
        let rec = self
            .read(|c| load_publication(c, &p.publication_id))?
            .ok_or_else(|| {
                ConnectorError::not_found(format!("publication `{}` not found", p.publication_id))
            })?;
        if sel.account_id.is_none() {
            sel.account_id = Some(rec.account_id.clone());
        }
        let account = self.resolve(&sel, "publication")?;
        let url = LINEAR_GRAPHQL_URL.to_owned();
        let Some(resolution) = p.resolution else {
            // Detection pass: retain any unobserved remote edit as a proposal.
            let mut detected = None;
            if let Some(rid) = &rec.remote_document_id {
                match self.fetch_document(&account, &url, rid)? {
                    Some(remote) => {
                        if rec.remote_body_digest.as_deref()
                            != Some(body_digest(&remote.content).as_str())
                        {
                            detected = Some(self.retain_proposal(
                                &rec,
                                &remote,
                                &rec.last_revision,
                                principal,
                            )?);
                        }
                    }
                    None if rec.status != "tombstoned" => {
                        let pc = rec.clone();
                        self.tx(|tx| {
                            tx.execute(
                                "UPDATE publications SET status = 'tombstoned', updated_at = ?2 WHERE publication_id = ?1",
                                params![pc.publication_id, tamma_core::now_rfc3339()],
                            )?;
                            doc_event(&pc, "tombstoned", &pc.last_revision, json!({})).emit(tx)
                        })?;
                    }
                    None => {}
                }
            }
            let current = self
                .read(|c| load_publication(c, &p.publication_id))?
                .unwrap_or(rec);
            let props = self.read(|c| proposals(c, &p.publication_id))?;
            return Ok(
                json!({"publication": current.to_json(), "proposals": props, "detected": detected}),
            );
        };
        let proposal_id = p.proposal_id.clone().ok_or_else(|| {
            ConnectorError::invalid("`proposal_id` is required with a resolution")
        })?;
        let props = self.read(|c| proposals(c, &p.publication_id))?;
        let proposal = props
            .iter()
            .find(|x| x["proposal_id"] == proposal_id.as_str() && x["status"] == "open")
            .cloned()
            .ok_or_else(|| {
                ConnectorError::not_found(format!("open proposal `{proposal_id}` not found"))
            })?;
        let settle = |status: &'static str,
                      pubstatus: &'static str,
                      baseline: Option<String>|
         -> Result<()> {
            let pc = rec.clone();
            let pid = proposal_id.clone();
            self.tx(move |tx| {
                tx.execute("UPDATE publication_proposals SET status = ?2 WHERE proposal_id = ?1", params![pid, status])?;
                let open: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM publication_proposals WHERE publication_id = ?1 AND status = 'open'",
                    [&pc.publication_id],
                    |r| r.get(0),
                )?;
                let next = if open > 0 { "conflict" } else { pubstatus };
                tx.execute(
                    "UPDATE publications SET status = ?2, remote_body_digest = COALESCE(?3, remote_body_digest), updated_at = ?4
                     WHERE publication_id = ?1",
                    params![pc.publication_id, next, baseline, tamma_core::now_rfc3339()],
                )?;
                doc_event(&pc, status, &pc.last_revision, json!({"proposal_id": pid})).emit(tx)
            })
        };
        match resolution {
            Resolution::AcceptRemote => {
                // The remote body becomes input for a new accepted revision; the baseline moves so
                // the next publish of that revision is not treated as a conflict.
                settle(
                    "accepted",
                    "awaiting_revision",
                    proposal["remote_body_digest"].as_str().map(str::to_owned),
                )?;
            }
            Resolution::RetainFork => settle("retained", "forked", None)?,
            Resolution::KeepLocal => {
                // Republish the last accepted rendering over the remote edit (governed effect).
                let rendered: String = self.read(|c| {
                    Ok(c.query_row(
                        "SELECT rendered_body FROM publications WHERE publication_id = ?1",
                        [&rec.publication_id],
                        |r| r.get(0),
                    )?)
                })?;
                let rid = rec
                    .remote_document_id
                    .clone()
                    .ok_or_else(|| ConnectorError::internal("no remote document"))?;
                let remote = self.fetch_document(&account, &url, &rid)?.ok_or_else(|| {
                    ConnectorError::coded(
                        tamma_core::ErrorCode::Conflict,
                        codes::PUBLISH_TOMBSTONED,
                        "the remote document was deleted",
                    )
                })?;
                let mut base = rec.clone();
                base.remote_body_digest = Some(body_digest(&remote.content));
                let op = marker_field(&rendered, "op").unwrap_or_default();
                let payload = (rec.title.clone(), rec.last_revision.clone(), rendered, op);
                let out = self.push_update(
                    principal,
                    &account,
                    &url,
                    base,
                    rid,
                    payload,
                    &raw_params,
                    p.command_id.clone(),
                    p.confirmed,
                )?;
                settle("rejected", "published", None)?;
                let current = self.read(|c| load_publication(c, &p.publication_id))?;
                return Ok(
                    json!({"resolution": "keep_local", "result": out, "publication": current.map(|c| c.to_json())}),
                );
            }
        }
        let current = self.read(|c| load_publication(c, &p.publication_id))?;
        Ok(
            json!({"publication": current.map(|c| c.to_json()), "proposals": self.read(|c| proposals(c, &p.publication_id))?}),
        )
    }
}
