//! D4-1 — daemon-owned document persistence and lineage queries.
//!
//! Envelopes and bodies are immutable per revision (`UNIQUE(lineage_id, revision)`, no
//! in-place payload update path); the mutable `state` column is a derived projection whose
//! history lives in `document_transitions` and the DCB events. A revision is a new row linked
//! by lineage, `parentRevision` and `inputIds`.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::documents::{
    mint_envelope, validate_body, validate_envelope, DocumentEnvelope, DocumentState,
    DocumentTypeKey, NewDocument, Producer, ReferenceSets,
};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::service::{new_id, receipt_lookup, receipt_store, stable_id, Workflows};

/// Largest page any listing returns.
pub const MAX_PAGE: usize = 100;

/// A persisted document with its derived projection fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredDocument {
    pub envelope: DocumentEnvelope,
    pub issue_id: String,
    pub state: DocumentState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    pub correlation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import_source_id: Option<String>,
    pub ord: i64,
    pub updated_at: String,
}

const SELECT_DOC: &str = "SELECT envelope, issue_id, state, outcome, correlation_id,
    import_source_id, ord, updated_at FROM documents";

fn row_to_doc(r: &rusqlite::Row<'_>) -> rusqlite::Result<(String, StoredRow)> {
    Ok((
        r.get(0)?,
        StoredRow {
            issue_id: r.get(1)?,
            state: r.get(2)?,
            outcome: r.get(3)?,
            correlation_id: r.get(4)?,
            import_source_id: r.get(5)?,
            ord: r.get(6)?,
            updated_at: r.get(7)?,
        },
    ))
}

struct StoredRow {
    issue_id: String,
    state: String,
    outcome: Option<String>,
    correlation_id: String,
    import_source_id: Option<String>,
    ord: i64,
    updated_at: String,
}

fn hydrate((envelope, row): (String, StoredRow)) -> Result<StoredDocument> {
    Ok(StoredDocument {
        envelope: serde_json::from_str(&envelope)?,
        issue_id: row.issue_id,
        state: DocumentState::parse(&row.state)
            .ok_or_else(|| WorkflowError::internal("corrupt document state"))?,
        outcome: row.outcome,
        correlation_id: row.correlation_id,
        import_source_id: row.import_source_id,
        ord: row.ord,
        updated_at: row.updated_at,
    })
}

/// Loads one document.
pub(crate) fn get_document(conn: &Connection, id: &str) -> Result<Option<StoredDocument>> {
    conn.query_row(
        &format!("{SELECT_DOC} WHERE document_id = ?1"),
        [id],
        row_to_doc,
    )
    .optional()?
    .map(hydrate)
    .transpose()
}

pub(crate) fn require_document(conn: &Connection, id: &str) -> Result<StoredDocument> {
    get_document(conn, id)?
        .ok_or_else(|| WorkflowError::not_found(format!("document {id} not found")))
}

fn query_docs(
    conn: &Connection,
    sql: &str,
    args: &[&dyn rusqlite::ToSql],
) -> Result<Vec<StoredDocument>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(args, row_to_doc)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(hydrate(r?)?);
    }
    Ok(out)
}

/// Next revision number of a lineage.
pub(crate) fn next_revision(conn: &Connection, lineage_id: &str) -> Result<u32> {
    let max: Option<i64> = conn.query_row(
        "SELECT MAX(revision) FROM documents WHERE lineage_id = ?1",
        [lineage_id],
        |r| r.get(0),
    )?;
    Ok(u32::try_from(max.unwrap_or(0) + 1).unwrap_or(u32::MAX))
}

/// Persists a new immutable revision.
pub(crate) fn insert_document(
    conn: &Connection,
    env: &DocumentEnvelope,
    issue_id: &str,
    correlation_id: &str,
    state: DocumentState,
    import_source_id: Option<&str>,
    now: &str,
) -> Result<()> {
    let ord: i64 = conn.query_row("SELECT COALESCE(MAX(ord), 0) + 1 FROM documents", [], |r| {
        r.get(0)
    })?;
    let inserted = conn.execute(
        "INSERT INTO documents (document_id, lineage_id, revision, document_type, workflow_id,
            issue_id, repo_id, correlation_id, state, content_digest, envelope, import_source_id,
            ord, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14)
         ON CONFLICT DO NOTHING",
        params![
            env.document_id,
            env.lineage_id,
            env.revision,
            env.document_type.wire(),
            env.workflow_id,
            issue_id,
            env.repo_id,
            correlation_id,
            state.as_str(),
            env.content_digest,
            serde_json::to_string(env)?,
            import_source_id,
            ord,
            now,
        ],
    )?;
    if inserted == 0 {
        return Err(WorkflowError::coded(
            tamma_core::ErrorCode::Conflict,
            "DOCUMENT.REVISION.EXISTS",
            format!(
                "document {} or revision {} of lineage {} already exists",
                env.document_id, env.revision, env.lineage_id
            ),
        ));
    }
    for input in &env.input_ids {
        conn.execute(
            "INSERT OR IGNORE INTO document_inputs (document_id, input_id) VALUES (?1, ?2)",
            params![env.document_id, input],
        )?;
    }
    if env.document_type == DocumentTypeKey::Review {
        let s = &env.body["subject"];
        conn.execute(
            "INSERT INTO document_subjects (review_document_id, subject_kind, subject_id, subject_revision)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                env.document_id,
                s["kind"].as_str().unwrap_or_default(),
                s["id"].as_str().unwrap_or_default(),
                s["revision"].as_str().unwrap_or_default()
            ],
        )?;
    }
    conn.execute(
        "INSERT INTO document_transitions (document_id, from_state, to_state, reason, at)
         VALUES (?1, NULL, ?2, 'recorded', ?3)",
        params![env.document_id, state.as_str(), now],
    )?;
    Ok(())
}

/// Applies a legal state transition (illegal jumps fail naming both states).
pub(crate) fn set_state(
    conn: &Connection,
    document_id: &str,
    to: DocumentState,
    reason: &str,
    outcome: Option<&str>,
    now: &str,
) -> Result<DocumentState> {
    let from = require_document(conn, document_id)?.state;
    if from == to {
        return Ok(from);
    }
    from.transition(to)?;
    conn.execute(
        "UPDATE documents SET state = ?2, outcome = COALESCE(?3, outcome), updated_at = ?4
         WHERE document_id = ?1",
        params![document_id, to.as_str(), outcome, now],
    )?;
    conn.execute(
        "INSERT INTO document_transitions (document_id, from_state, to_state, reason, at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![document_id, from.as_str(), to.as_str(), reason, now],
    )?;
    Ok(from)
}

/// Standard document event payload (store key `document_id` + `status`).
pub(crate) fn doc_payload(env: &DocumentEnvelope, state: DocumentState, extra: Value) -> Value {
    let mut p = json!({
        "document_id": env.document_id,
        "status": state.as_str(),
        "document_type": env.document_type.wire(),
        "lineage_id": env.lineage_id,
        "revision": env.revision,
        "workflow_id": env.workflow_id,
        "issue_id": env.issue_id,
        "content_digest": env.content_digest,
    });
    if let (Some(o), Value::Object(e)) = (p.as_object_mut(), extra) {
        o.extend(e);
    }
    p
}

/// Emits a `DOCUMENT.*` event tagged with the document's anchors.
pub(crate) fn emit_doc(
    conn: &Connection,
    ty: &'static str,
    env: &DocumentEnvelope,
    state: DocumentState,
    extra: Value,
) -> Result<()> {
    ev(ty, doc_payload(env, state, extra))
        .tag("documentId", &env.document_id)
        .tag("workflowId", &env.workflow_id)
        .tag("issueId", env.issue_id.as_deref().unwrap_or_default())
        .tag("repoId", env.repo_id.as_deref().unwrap_or_default())
        .emit(conn)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisterParams {
    #[serde(default)]
    envelope: Option<Value>,
    #[serde(default)]
    document_type: Option<String>,
    #[serde(default)]
    body: Option<Value>,
    #[serde(default)]
    issue_id: Option<String>,
    #[serde(default)]
    workflow_id: Option<String>,
    #[serde(default)]
    repo_id: Option<String>,
    #[serde(default)]
    producer: Option<Producer>,
    #[serde(default)]
    input_ids: Vec<String>,
    #[serde(default)]
    supersedes_document_id: Option<String>,
    #[serde(default)]
    correlation_id: Option<String>,
    #[serde(default)]
    import_source_id: Option<String>,
    #[serde(default)]
    refs: ReferenceSets,
    #[serde(default)]
    command_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ValidateParams {
    #[serde(default)]
    envelope: Option<Value>,
    #[serde(default)]
    document_type: Option<String>,
    #[serde(default)]
    body: Option<Value>,
    #[serde(default)]
    refs: ReferenceSets,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GetParams {
    document_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    #[serde(default)]
    issue_id: Option<String>,
    #[serde(default)]
    workflow_id: Option<String>,
    #[serde(default)]
    document_type: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    after: Option<i64>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LineageParams {
    #[serde(default)]
    document_id: Option<String>,
    #[serde(default)]
    issue_id: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

pub(crate) fn parse<T: serde::de::DeserializeOwned>(raw: Value) -> Result<T> {
    let raw = if raw.is_null() { json!({}) } else { raw };
    serde_json::from_value(raw).map_err(|e| WorkflowError::invalid(format!("invalid params: {e}")))
}

/// Refuses a plan or test spec over the prompt bound (see
/// [`crate::documents::MAX_PROMPT_DOCUMENT_BYTES`]).
fn within_prompt_budget(key: DocumentTypeKey, body: &Value) -> Result<()> {
    match crate::documents::prompt_budget_violation(key, body) {
        Some(v) => Err(violations_error(
            &crate::documents::ValidationReport::from_violations(vec![v]),
        )),
        None => Ok(()),
    }
}

fn violations_error(report: &crate::documents::ValidationReport) -> WorkflowError {
    WorkflowError::coded(
        tamma_core::ErrorCode::InvalidParams,
        "DOCUMENT.VALIDATE.FAILED",
        format!(
            "document failed deterministic validation ({} violation(s))",
            report.violations.len()
        ),
    )
    .with_data(json!({"code": "DOCUMENT.VALIDATE.FAILED", "violations": report.violations}))
}

impl Workflows {
    /// `document.validate`: deterministic, side-effect free.
    pub fn document_validate(&self, raw: Value) -> Result<Value> {
        let p: ValidateParams = parse(raw)?;
        let report = match (p.envelope, p.document_type, p.body) {
            (Some(env), None, None) => validate_envelope(&env, &p.refs),
            (None, Some(t), Some(body)) => {
                validate_body(DocumentTypeKey::parse(&t)?, &body, &p.refs)
            }
            _ => {
                return Err(WorkflowError::invalid(
                    "pass either `envelope` or `document_type` + `body`",
                ))
            }
        };
        Ok(serde_json::to_value(report)?)
    }

    /// `document.register`: validates and persists a new immutable revision (daemon-minted
    /// identity and digest), or imports a complete contract envelope preserving its IDs.
    pub fn document_register(&self, raw: Value) -> Result<Value> {
        let normalized = raw.clone();
        let p: RegisterParams = parse(raw)?;
        let now = self.now();
        self.tx(|tx| {
            let receipt = match &p.command_id {
                Some(cid) => Some((
                    cid.clone(),
                    receipt_lookup(tx, "document.register", cid, &normalized)?,
                )),
                None => None,
            };
            if let Some((_, (_, Some(previous)))) = &receipt {
                return Ok(previous.clone());
            }
            let correlation = p.correlation_id.clone().unwrap_or_else(new_id);
            let (env, issue_id, import) = if let Some(envelope) = &p.envelope {
                if p.document_type.is_some() || p.body.is_some() {
                    return Err(WorkflowError::invalid(
                        "pass either `envelope` or `document_type` + `body`",
                    ));
                }
                let report = validate_envelope(envelope, &p.refs);
                if !report.ok {
                    return Err(violations_error(&report));
                }
                let env: DocumentEnvelope = serde_json::from_value(envelope.clone())?;
                within_prompt_budget(env.document_type, &env.body)?;
                if let Some(existing) = get_document(tx, &env.document_id)? {
                    if existing.envelope == env {
                        return Ok(json!({"document": existing, "replayed": true}));
                    }
                    return Err(WorkflowError::conflict(format!(
                        "document {} already exists with different content",
                        env.document_id
                    )));
                }
                let issue = env
                    .issue_id
                    .clone()
                    .unwrap_or_else(|| format!("local-{}", new_id()));
                let import = p
                    .import_source_id
                    .clone()
                    .unwrap_or_else(|| env.document_id.clone());
                (env, issue, Some(import))
            } else {
                let (Some(t), Some(body)) = (&p.document_type, &p.body) else {
                    return Err(WorkflowError::invalid(
                        "pass either `envelope` or `document_type` + `body`",
                    ));
                };
                let key = DocumentTypeKey::parse(t)?;
                let report = validate_body(key, body, &p.refs);
                if !report.ok {
                    return Err(violations_error(&report));
                }
                within_prompt_budget(key, body)?;
                for (field, v) in [
                    ("issue_id", &p.issue_id),
                    ("workflow_id", &p.workflow_id),
                    ("repo_id", &p.repo_id),
                ] {
                    if let Some(v) = v {
                        stable_id(field, v)?;
                    }
                }
                for input in &p.input_ids {
                    stable_id("input_ids", input)?;
                }
                let prev = match &p.supersedes_document_id {
                    Some(id) => Some(require_document(tx, id)?),
                    None => None,
                };
                if let Some(prev) = &prev {
                    if prev.envelope.document_type != key {
                        return Err(WorkflowError::invalid(
                            "a revision must keep its document type",
                        ));
                    }
                }
                let issue_id = p
                    .issue_id
                    .clone()
                    .or_else(|| prev.as_ref().map(|d| d.issue_id.clone()))
                    .unwrap_or_else(|| format!("local-{}", new_id()));
                let workflow_id = p
                    .workflow_id
                    .clone()
                    .or_else(|| prev.as_ref().map(|d| d.envelope.workflow_id.clone()))
                    .unwrap_or_else(|| "local-manual".into());
                let lineage = prev
                    .as_ref()
                    .map_or_else(new_id, |d| d.envelope.lineage_id.clone());
                let revision = next_revision(tx, &lineage)?;
                let mut inputs = p.input_ids.clone();
                if let Some(prev) = &prev {
                    if !inputs.contains(&prev.envelope.document_id) {
                        inputs.push(prev.envelope.document_id.clone());
                    }
                }
                let doc = NewDocument {
                    document_type: key,
                    body: body.clone(),
                    workflow_id,
                    issue_id: issue_id.clone(),
                    repo_id: p
                        .repo_id
                        .clone()
                        .or_else(|| prev.as_ref().and_then(|d| d.envelope.repo_id.clone())),
                    producer: p.producer.clone().unwrap_or(Producer {
                        role: "user".into(),
                        action: "register".into(),
                    }),
                    input_ids: inputs,
                };
                (
                    mint_envelope(&doc, new_id(), lineage, revision, now.clone()),
                    issue_id,
                    p.import_source_id.clone(),
                )
            };
            insert_document(
                tx,
                &env,
                &issue_id,
                &correlation,
                DocumentState::Validated,
                import.as_deref(),
                &now,
            )?;
            emit_doc(
                tx,
                "DOCUMENT.REGISTER.RECORDED",
                &env,
                DocumentState::Validated,
                json!({"correlation_id": correlation, "import_source_id": import}),
            )?;
            let stored = require_document(tx, &env.document_id)?;
            let response = json!({"document": stored, "replayed": false});
            if let Some((cid, (digest, None))) = &receipt {
                receipt_store(tx, "document.register", cid, digest, &response)?;
            }
            Ok(response)
        })
    }

    /// `document.get`.
    pub fn document_get(&self, raw: Value) -> Result<Value> {
        let p: GetParams = parse(raw)?;
        let doc = self.read(|c| require_document(c, &p.document_id))?;
        Ok(serde_json::to_value(doc)?)
    }

    /// `document.list`: bounded keyset pages ordered by commit order.
    pub fn document_list(&self, raw: Value) -> Result<Value> {
        let p: ListParams = parse(raw)?;
        let limit = p.limit.unwrap_or(50).clamp(1, MAX_PAGE);
        let kind = p
            .document_type
            .as_deref()
            .map(DocumentTypeKey::parse)
            .transpose()?;
        if let Some(s) = &p.state {
            DocumentState::parse(s)
                .ok_or_else(|| WorkflowError::invalid(format!("unknown state `{s}`")))?;
        }
        let docs = self.read(|c| {
            query_docs(
                c,
                &format!(
                    "{SELECT_DOC} WHERE ord > ?1
                       AND (?2 IS NULL OR issue_id = ?2) AND (?3 IS NULL OR workflow_id = ?3)
                       AND (?4 IS NULL OR document_type = ?4) AND (?5 IS NULL OR state = ?5)
                     ORDER BY ord LIMIT ?6"
                ),
                &[
                    &p.after.unwrap_or(0),
                    &p.issue_id,
                    &p.workflow_id,
                    &kind.map(|k| k.wire()),
                    &p.state,
                    &i64::try_from(limit + 1).unwrap_or(101),
                ],
            )
        })?;
        let has_more = docs.len() > limit;
        let docs: Vec<StoredDocument> = docs.into_iter().take(limit).collect();
        let next = docs.last().map(|d| d.ord);
        Ok(json!({"documents": docs, "has_more": has_more, "next_after": next}))
    }

    /// `document.lineage`: revision chain, parents (inputs), children, Reviews of the document
    /// and its workflow/correlation context — or every document anchored to an issue.
    pub fn document_lineage(&self, raw: Value) -> Result<Value> {
        let p: LineageParams = parse(raw)?;
        let limit = p.limit.unwrap_or(MAX_PAGE).clamp(1, MAX_PAGE);
        let lim = i64::try_from(limit).unwrap_or(100);
        self.read(|c| match (&p.document_id, &p.issue_id) {
            (Some(id), None) => {
                let doc = require_document(c, id)?;
                let revisions = query_docs(
                    c,
                    &format!("{SELECT_DOC} WHERE lineage_id = ?1 ORDER BY revision LIMIT ?2"),
                    &[&doc.envelope.lineage_id, &lim],
                )?;
                let parents = query_docs(
                    c,
                    &format!("{SELECT_DOC} WHERE document_id IN (SELECT input_id FROM document_inputs WHERE document_id = ?1) ORDER BY ord LIMIT ?2"),
                    &[id, &lim],
                )?;
                let children = query_docs(
                    c,
                    &format!("{SELECT_DOC} WHERE document_id IN (SELECT document_id FROM document_inputs WHERE input_id = ?1) ORDER BY ord LIMIT ?2"),
                    &[id, &lim],
                )?;
                let reviews = query_docs(
                    c,
                    &format!("{SELECT_DOC} WHERE document_id IN (SELECT review_document_id FROM document_subjects WHERE subject_id = ?1) ORDER BY ord LIMIT ?2"),
                    &[id, &lim],
                )?;
                let transitions = {
                    let mut stmt = c.prepare(
                        "SELECT from_state, to_state, reason, at FROM document_transitions WHERE document_id = ?1 ORDER BY id",
                    )?;
                    let rows = stmt.query_map([id], |r| {
                        Ok(json!({"from": r.get::<_, Option<String>>(0)?, "to": r.get::<_, String>(1)?, "reason": r.get::<_, String>(2)?, "at": r.get::<_, String>(3)?}))
                    })?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()?
                };
                Ok(json!({
                    "document": doc,
                    "issue_id": doc.issue_id,
                    "workflow_id": doc.envelope.workflow_id,
                    "correlation_id": doc.correlation_id,
                    "revisions": revisions,
                    "parents": parents,
                    "children": children,
                    "reviews": reviews,
                    "transitions": transitions,
                }))
            }
            (None, Some(issue)) => {
                stable_id("issue_id", issue)?;
                let docs = query_docs(
                    c,
                    &format!("{SELECT_DOC} WHERE issue_id = ?1 ORDER BY ord LIMIT ?2"),
                    &[issue, &(lim + 1)],
                )?;
                let has_more = docs.len() > limit;
                let docs: Vec<StoredDocument> = docs.into_iter().take(limit).collect();
                Ok(json!({"issue_id": issue, "documents": docs, "has_more": has_more}))
            }
            _ => Err(WorkflowError::invalid("pass exactly one of `document_id` or `issue_id`")),
        })
    }
}
