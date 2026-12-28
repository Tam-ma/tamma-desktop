//! `connector.sync.run` and `tracker.linear.*` (D8-4): resumable cursor sync of the Linear
//! graph into the offline cache, cached navigation, and governed issue updates validated
//! against the cached hierarchy.

use std::collections::HashSet;

use rusqlite::{params, Connection};
use serde::Deserialize;
use serde_json::{json, Value};

use super::accounts::{Account, Sel};
use super::{parse, Commit, Connectors, Mutation, NonRepoService, RepoGuardProof};
use crate::cache::{self, Entity, IssueFilter};
use crate::error::{codes, ConnectorError, Result};
use crate::events::ev;
use crate::ids::{validate_remote_id, LINEAR_GRAPHQL_URL};
use crate::linear::{self as model, Stream, ISSUE_STREAM, STREAMS};

const RESOURCE: &str = "linear";
/// Safety bound on pages per stream per run (a later run resumes from the cursor).
const MAX_PAGES: usize = 200;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SyncParams {
    #[serde(flatten)]
    sel: Sel,
    /// `linear`, `repo:<owner/name>`, `github_project:<node id>` or `jira_project:<KEY>`.
    resource: String,
    /// Discard incremental watermarks and sweep everything again.
    #[serde(default)]
    full: bool,
    /// Limit the run to these Linear streams.
    #[serde(default)]
    streams: Option<Vec<String>>,
    #[serde(default)]
    max_pages: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphParams {
    #[serde(flatten)]
    sel: Sel,
    /// Entity to navigate from (initiative, project, milestone, cycle, team or issue id or key).
    #[serde(default)]
    root: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IssueListParams {
    #[serde(flatten)]
    sel: Sel,
    #[serde(default)]
    team_id: Option<String>,
    #[serde(default)]
    linear_project_id: Option<String>,
    #[serde(default)]
    milestone_id: Option<String>,
    #[serde(default)]
    cycle_id: Option<String>,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    label_id: Option<String>,
    #[serde(default)]
    initiative_id: Option<String>,
    /// Workflow state type (`backlog`, `unstarted`, `started`, `completed`, `canceled`).
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IssueUpdateParams {
    #[serde(flatten)]
    sel: Sel,
    /// Issue UUID or identifier (`ENG-12`).
    issue: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    state_id: Option<String>,
    #[serde(default)]
    priority: Option<i64>,
    #[serde(default)]
    estimate: Option<f64>,
    #[serde(default)]
    assignee_id: Option<String>,
    #[serde(default)]
    label_ids: Option<Vec<String>>,
    #[serde(default)]
    milestone_id: Option<String>,
    #[serde(default)]
    cycle_id: Option<String>,
    #[serde(default)]
    parent_id: Option<String>,
    /// Optimistic guard: the cached `updatedAt` the caller saw.
    #[serde(default)]
    expected_version: Option<String>,
    #[serde(default)]
    command_id: Option<String>,
    #[serde(default)]
    confirmed: bool,
}

/// Commits one mapped node (entity, edges and relation projection). Returns `true` if the
/// cached row changed.
pub(crate) fn ingest_node(
    conn: &Connection,
    account_id: &str,
    entity: &Entity,
    edges: &[(String, String, i64)],
    owned: &[&str],
    search: &str,
) -> Result<bool> {
    let changed = cache::upsert(conn, entity, search)?;
    if changed {
        if entity.kind == "relation" {
            if let Some((source, edge, target)) = model::relation_edge(entity) {
                if entity.tombstone {
                    conn.execute(
                        "DELETE FROM tracker_edges WHERE account_id = ?1 AND source_id = ?2 AND edge = ?3 AND target_id = ?4",
                        params![account_id, source, edge, target],
                    )?;
                } else {
                    cache::replace_edges(conn, account_id, &source, &[], &[(edge, target, 0)])?;
                }
            }
        } else {
            cache::replace_edges(conn, account_id, &entity.external_id, owned, edges)?;
        }
    }
    Ok(changed)
}

fn tenant(account: &Account) -> String {
    account
        .installation
        .clone()
        .unwrap_or_else(|| account.host.clone())
}

fn issue_synced(account_id: &str, e: &Entity) -> crate::events::Ev {
    let payload = model::task_payload(account_id, e);
    ev("TASK.ISSUE.SYNCED", payload)
        .tag("accountId", account_id)
        .tag("source", "linear")
}

impl Connectors {
    pub(super) fn sync_run(&self, raw: Value) -> Result<Value> {
        let p: SyncParams = parse(raw)?;
        if p.resource == RESOURCE {
            let account = self.resolve(&p.sel, "linear")?;
            return self.sync_linear(
                &account,
                p.full,
                p.streams.as_deref(),
                p.max_pages.unwrap_or(MAX_PAGES),
            );
        }
        if let Some(repo) = p.resource.strip_prefix("repo:") {
            crate::ids::validate_repo(repo)?;
            let account = self.resolve(&p.sel, "forge")?;
            return self.sync_repo(&account, repo, &p.sel);
        }
        if let Some(project) = p.resource.strip_prefix("github_project:") {
            validate_remote_id("project", project)?;
            let account = self.resolve(&p.sel, "github_projects")?;
            return self.sync_github_project(&account, project, &p.sel);
        }
        if let Some(key) = p.resource.strip_prefix("jira_project:") {
            let account = self.resolve(&p.sel, "jira")?;
            return self.sync_jira_project(&account, key);
        }
        Err(ConnectorError::invalid(format!(
            "unknown sync resource `{}`",
            p.resource
        )))
    }

    /// Removes one synced resource's local sync cursors and cached rows without touching the
    /// connected account, its saved credential, or anything on the remote provider.
    pub(super) fn sync_remove(&self, raw: Value) -> Result<Value> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct SyncRemoveParams {
            account_id: String,
            resource: String,
        }
        let p: SyncRemoveParams = parse(raw)?;
        let account = self.require_account(&p.account_id)?;
        if account.status != "active" {
            return Err(ConnectorError::conflict(
                codes::STALE_GENERATION,
                format!("connector account `{}` was removed", account.account_id),
            ));
        }
        let resource = p.resource.trim().to_owned();
        enum Scope<'a> {
            Repo(&'a str),
            Tenant(&'a str),
            Linear,
        }
        let scope = if resource == RESOURCE {
            Scope::Linear
        } else if let Some(repo) = resource.strip_prefix("repo:") {
            crate::ids::validate_repo(repo)?;
            Scope::Repo(repo)
        } else if let Some(project) = resource.strip_prefix("github_project:") {
            validate_remote_id("project", project)?;
            Scope::Tenant(project)
        } else if let Some(key) = resource.strip_prefix("jira_project:") {
            validate_remote_id("project", key)?;
            Scope::Tenant(key)
        } else {
            return Err(ConnectorError::invalid(format!(
                "unknown sync resource `{resource}`"
            )));
        };

        let (removed_cursors, removed_cached) = self.tx(|tx| {
            let removed_cursors = tx.execute(
                "DELETE FROM sync_cursors WHERE account_id = ?1 AND lower(resource) = lower(?2)",
                params![account.account_id, resource],
            )?;
            let removed_cached = match scope {
                Scope::Repo(repo) => {
                    let prs = tx.execute(
                        "DELETE FROM cached_prs WHERE account_id = ?1 AND lower(repo) = lower(?2)",
                        params![account.account_id, repo],
                    )?;
                    let checks = tx.execute(
                        "DELETE FROM cached_ci_checks WHERE account_id = ?1 AND lower(repo) = lower(?2)",
                        params![account.account_id, repo],
                    )?;
                    prs + checks
                }
                Scope::Tenant(tenant) => tx.execute(
                    "DELETE FROM cached_tracker_entities WHERE account_id = ?1 AND tenant = ?2",
                    params![account.account_id, tenant],
                )?,
                Scope::Linear => {
                    let entities = tx.execute(
                        "DELETE FROM cached_tracker_entities WHERE account_id = ?1",
                        params![account.account_id],
                    )?;
                    let edges = tx.execute(
                        "DELETE FROM tracker_edges WHERE account_id = ?1",
                        params![account.account_id],
                    )?;
                    entities + edges
                }
            };
            ev(
                "CONNECTOR.SYNC.REMOVED",
                json!({
                    "account_id": account.account_id,
                    "resource": resource,
                    "removed_cursors": removed_cursors,
                    "removed_cached_rows": removed_cached,
                }),
            )
            .tag("accountId", &account.account_id)
            .emit(tx)?;
            Ok((removed_cursors, removed_cached))
        })?;

        Ok(json!({
            "removed": true,
            "account_id": account.account_id,
            "resource": resource,
            "removed_cursors": removed_cursors,
            "removed_cached_rows": removed_cached,
        }))
    }

    /// Topology → work items → evidence, each stream resumable from its committed cursor.
    fn sync_linear(
        &self,
        account: &Account,
        full: bool,
        only: Option<&[String]>,
        max_pages: usize,
    ) -> Result<Value> {
        let url = LINEAR_GRAPHQL_URL.to_owned();
        let tenant = tenant(account);
        let budget_key = Self::budget_key(account);
        let mut report = serde_json::Map::new();
        let mut errors: Vec<Value> = Vec::new();
        let mut changed_total = 0usize;
        let mut synced_issues = 0usize;
        for stream in STREAMS {
            if only.is_some_and(|o| !o.iter().any(|s| s == stream.name)) {
                continue;
            }
            match self.sync_stream(account, &url, &tenant, &budget_key, stream, full, max_pages) {
                Ok(s) => {
                    changed_total += s.changed;
                    if stream.kind == "issue" {
                        synced_issues += s.changed;
                    }
                    if !s.errors.is_empty() {
                        errors.push(json!({"stream": stream.name, "errors": s.errors}));
                    }
                    report.insert(
                        stream.name.into(),
                        json!({"pages": s.pages, "seen": s.seen, "changed": s.changed,
                               "tombstoned": s.tombstoned, "complete": s.complete}),
                    );
                }
                Err(e) if e.stable_code() == Some(codes::OFFLINE) && report.is_empty() => {
                    return Err(e)
                }
                Err(e) => {
                    let code = e.stable_code().unwrap_or("error").to_owned();
                    let account_id = account.account_id.clone();
                    let name = stream.name;
                    let message = e.message.clone();
                    self.tx(|tx| cache::fail_cursor(tx, &account_id, RESOURCE, name, &message))?;
                    errors.push(json!({"stream": stream.name, "code": code, "message": e.message}));
                    report.insert(
                        stream.name.into(),
                        json!({"complete": false, "error": code}),
                    );
                }
            }
        }
        let partial = !errors.is_empty();
        let account_id = account.account_id.clone();
        let streams = Value::Object(report.clone());
        let errs = errors.clone();
        self.tx(|tx| {
            ev(
                "CONNECTOR.SYNC.COMMITTED",
                json!({"account_id": account_id, "resource": RESOURCE, "streams": streams,
                       "changed": changed_total, "partial": partial, "errors": errs,
                       "status": if partial { "partial" } else { "committed" }}),
            )
            .tag("accountId", &account_id)
            .emit(tx)
        })?;
        let freshness =
            self.read(|c| cache::freshness(c, &account.account_id, RESOURCE, self.stale_after()))?;
        Ok(json!({
            "resource": RESOURCE,
            "streams": Value::Object(report),
            "changed": changed_total,
            "issues_synced": synced_issues,
            "partial": partial,
            "errors": errors,
            "freshness": freshness,
            "budget": self.budgets.snapshot(&budget_key),
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_stream(
        &self,
        account: &Account,
        url: &str,
        tenant: &str,
        budget_key: &str,
        stream: &Stream,
        full: bool,
        max_pages: usize,
    ) -> Result<StreamReport> {
        let account_id = account.account_id.as_str();
        let prior = self.read(|c| cache::get_cursor(c, account_id, RESOURCE, stream.name))?;
        let resuming = prior
            .as_ref()
            .is_some_and(|c| c.bootstrap_state == "in_progress" && c.cursor.is_some() && !full);
        let mut after: Option<String> = if resuming {
            prior.as_ref().and_then(|c| c.cursor.clone())
        } else {
            None
        };
        let since: Option<String> = if stream.incremental && !full {
            prior
                .as_ref()
                .filter(|c| c.bootstrap_state == "complete")
                .and_then(|c| c.watermark.clone())
        } else {
            None
        };
        let mut watermark = since.clone();
        let mut out = StreamReport::default();
        // A full inventory sweep that started from the first page may tombstone what it missed.
        let sweep = !stream.incremental && !resuming;
        let mut seen: HashSet<String> = HashSet::new();
        let first = stream.page_size();
        loop {
            if out.pages >= max_pages {
                return Ok(out);
            }
            let estimate = stream.estimate(first);
            if estimate > model::MAX_COMPLEXITY {
                return Err(ConnectorError::coded(
                    tamma_core::ErrorCode::Internal,
                    codes::COMPLEXITY,
                    format!("stream `{}` exceeds the complexity ceiling", stream.name),
                ));
            }
            self.budgets.note_complexity(budget_key, estimate);
            let mut vars = json!({"first": first, "after": after});
            if stream.incremental {
                vars["updatedSince"] = json!(since
                    .clone()
                    .unwrap_or_else(|| "1970-01-01T00:00:00.000Z".into()));
            }
            let resp = self.with_api(
                account,
                Some(url),
                RepoGuardProof::for_non_repo_service(NonRepoService::Linear),
                |api| api.graphql(url, stream.operation, stream.query, vars, false),
            )?;
            let conn_v = &resp.data[stream.root];
            if conn_v.is_null() {
                let msg = resp
                    .errors
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "empty response".into());
                return Err(ConnectorError::coded(
                    tamma_core::ErrorCode::Internal,
                    codes::PARTIAL,
                    msg,
                )
                .with_detail(json!({"errors": resp.errors})));
            }
            if !resp.errors.is_empty() {
                out.errors.extend(resp.errors.iter().cloned());
            }
            let nodes: Vec<Value> = conn_v["nodes"].as_array().cloned().unwrap_or_default();
            let has_next = conn_v["pageInfo"]["hasNextPage"].as_bool().unwrap_or(false);
            let end = conn_v["pageInfo"]["endCursor"].as_str().map(str::to_owned);
            let now = tamma_core::now_rfc3339();
            let mut mapped = Vec::with_capacity(nodes.len());
            for node in &nodes {
                if let Some(m) = model::map_node(stream, account_id, tenant, node, &now) {
                    if watermark
                        .as_deref()
                        .is_none_or(|w| m.0.source_version.as_str() > w)
                    {
                        watermark = Some(m.0.source_version.clone());
                    }
                    seen.insert(m.0.external_id.clone());
                    mapped.push(m);
                }
            }
            let complete = !has_next;
            let partial_page = !resp.errors.is_empty();
            let wm = watermark.clone();
            let page_no = out.pages + 1;
            let (changed, tombstoned) = self.tx(|tx| {
                let mut changed = 0usize;
                for (entity, edges, owned, search) in &mapped {
                    if ingest_node(tx, account_id, entity, edges, owned, search)? {
                        changed += 1;
                        if entity.kind == "issue" {
                            issue_synced(account_id, entity).emit(tx)?;
                        }
                    }
                }
                let mut tombstoned = 0usize;
                if complete && sweep && !partial_page && out.errors.is_empty() {
                    let ids: Vec<String> = seen.iter().cloned().collect();
                    tombstoned = cache::tombstone_missing(tx, account_id, stream.kind, &ids)?;
                }
                if complete {
                    cache::commit_cursor(tx, account_id, RESOURCE, stream.name, None, "complete", wm.as_deref(), i64::try_from(mapped.len()).unwrap_or(0), &now)?;
                } else {
                    cache::commit_cursor(tx, account_id, RESOURCE, stream.name, end.as_deref(), "in_progress", None, i64::try_from(mapped.len()).unwrap_or(0), &now)?;
                }
                ev(
                    "TRACKER.LINEAR.PAGE_COMMITTED",
                    json!({"account_id": account_id, "stream": stream.name, "page": page_no,
                           "nodes": mapped.len(), "changed": changed, "complete": complete,
                           "partial": partial_page, "status": if complete { "complete" } else { "in_progress" }}),
                )
                .tag("accountId", account_id)
                .emit(tx)?;
                Ok((changed, tombstoned))
            })?;
            out.pages += 1;
            out.seen += mapped.len();
            out.changed += changed;
            out.tombstoned += tombstoned;
            if complete {
                out.complete = true;
                return Ok(out);
            }
            after = end;
        }
    }

    fn freshness_linear(&self, account: &Account) -> Result<Value> {
        self.read(|c| cache::freshness(c, &account.account_id, RESOURCE, self.stale_after()))
    }

    /// Resolves an id or display key to a cached entity.
    pub(super) fn linear_entity(&self, account: &Account, id_or_key: &str) -> Result<Entity> {
        validate_remote_id("id", id_or_key)?;
        let acct = account.account_id.as_str();
        self.read(|c| {
            let by_id: Option<Entity> = c
                .query_row(
                    "SELECT kind FROM cached_tracker_entities WHERE account_id = ?1 AND external_id = ?2 AND tombstone = 0",
                    params![acct, id_or_key],
                    |r| r.get::<_, String>(0),
                )
                .ok()
                .map(|kind| cache::get(c, acct, &kind, id_or_key))
                .transpose()?
                .flatten();
            match by_id {
                Some(e) => Ok(Some(e)),
                None => cache::get_by_key(c, acct, id_or_key),
            }
        })?
        .ok_or_else(|| ConnectorError::not_found(format!("`{id_or_key}` is not in the offline cache; run connector.sync.run")))
    }

    fn kind_of(c: &Connection, acct: &str, ids: Vec<String>, kind: &str) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        for id in ids {
            if let Some(e) = cache::get(c, acct, kind, &id)? {
                if !e.tombstone {
                    out.push(e.to_json());
                }
            }
        }
        Ok(out)
    }

    pub(super) fn linear_graph(&self, raw: Value) -> Result<Value> {
        let p: GraphParams = parse(raw)?;
        let account = self.resolve(&p.sel, "linear")?;
        let acct = account.account_id.clone();
        let freshness = self.freshness_linear(&account)?;
        let Some(root) = p.root else {
            let topo = self.read(|c| {
                let mut m = serde_json::Map::new();
                for (k, plural) in [
                    ("team", "teams"),
                    ("initiative", "initiatives"),
                    ("project", "projects"),
                    ("milestone", "milestones"),
                    ("cycle", "cycles"),
                    ("label", "labels"),
                    ("state", "states"),
                ] {
                    let items: Vec<Value> = cache::list_kind(c, &acct, k, 1000)?
                        .iter()
                        .map(|e| {
                            let mut v = e.to_json();
                            let rel = match k {
                                "initiative" => Some(("projects", cache::targets(c, &acct, &e.external_id, "contains"))),
                                "project" | "cycle" | "state" | "label" => {
                                    Some(("team_ids", cache::targets(c, &acct, &e.external_id, "team")))
                                }
                                _ => None,
                            };
                            if let Some((name, Ok(ids))) = rel {
                                v[name] = json!(ids);
                            }
                            if k == "milestone" {
                                if let Ok(p) = cache::targets(c, &acct, &e.external_id, "project") {
                                    v["project_id"] = json!(p.first());
                                }
                            }
                            v
                        })
                        .collect();
                    m.insert(plural.into(), json!(items));
                }
                let issues: i64 = c.query_row(
                    "SELECT COUNT(*) FROM cached_tracker_entities WHERE account_id = ?1 AND kind = 'issue' AND tombstone = 0",
                    [&acct],
                    |r| r.get(0),
                )?;
                m.insert("issue_count".into(), json!(issues));
                Ok(Value::Object(m))
            })?;
            return Ok(json!({"graph": topo, "freshness": freshness, "stale": freshness["stale"]}));
        };
        let e = self.linear_entity(&account, &root)?;
        let id = e.external_id.clone();
        let nav = self.read(|c| {
            let mut v = json!({"entity": e.to_json()});
            match e.kind.as_str() {
                "initiative" => {
                    v["projects"] = json!(Self::kind_of(
                        c,
                        &acct,
                        cache::targets(c, &acct, &id, "contains")?,
                        "project"
                    )?);
                }
                "project" => {
                    let srcs = cache::sources(c, &acct, &id, "project")?;
                    v["milestones"] = json!(Self::kind_of(c, &acct, srcs.clone(), "milestone")?);
                    v["issues"] = json!(Self::kind_of(c, &acct, srcs.clone(), "issue")?);
                    v["documents"] = json!(Self::kind_of(c, &acct, srcs, "document")?);
                    v["initiatives"] = json!(Self::kind_of(
                        c,
                        &acct,
                        cache::sources(c, &acct, &id, "contains")?,
                        "initiative"
                    )?);
                    v["teams"] = json!(Self::kind_of(
                        c,
                        &acct,
                        cache::targets(c, &acct, &id, "team")?,
                        "team"
                    )?);
                }
                "milestone" => {
                    v["project"] = json!(Self::kind_of(
                        c,
                        &acct,
                        cache::targets(c, &acct, &id, "project")?,
                        "project"
                    )?
                    .first());
                    v["issues"] = json!(Self::kind_of(
                        c,
                        &acct,
                        cache::sources(c, &acct, &id, "milestone")?,
                        "issue"
                    )?);
                }
                "cycle" => {
                    v["issues"] = json!(Self::kind_of(
                        c,
                        &acct,
                        cache::sources(c, &acct, &id, "cycle")?,
                        "issue"
                    )?);
                }
                "team" => {
                    let srcs = cache::sources(c, &acct, &id, "team")?;
                    v["projects"] = json!(Self::kind_of(c, &acct, srcs.clone(), "project")?);
                    v["cycles"] = json!(Self::kind_of(c, &acct, srcs.clone(), "cycle")?);
                    v["states"] = json!(Self::kind_of(c, &acct, srcs, "state")?);
                }
                "issue" => {
                    v["parent"] = json!(Self::kind_of(
                        c,
                        &acct,
                        cache::targets(c, &acct, &id, "parent")?,
                        "issue"
                    )?
                    .first());
                    v["children"] = json!(Self::kind_of(
                        c,
                        &acct,
                        cache::sources(c, &acct, &id, "parent")?,
                        "issue"
                    )?);
                    v["comments"] = json!(Self::kind_of(
                        c,
                        &acct,
                        cache::sources(c, &acct, &id, "issue")?,
                        "comment"
                    )?);
                    let mut rel = serde_json::Map::new();
                    for edge in ["blocks", "related", "duplicate"] {
                        rel.insert(edge.into(), json!(cache::targets(c, &acct, &id, edge)?));
                        rel.insert(
                            format!("{edge}_by"),
                            json!(cache::sources(c, &acct, &id, edge)?),
                        );
                    }
                    v["relations"] = Value::Object(rel);
                    v["task"] = model::task_payload(&acct, &e);
                }
                _ => {}
            }
            Ok(v)
        })?;
        Ok(json!({"node": nav, "freshness": freshness, "stale": freshness["stale"]}))
    }

    pub(super) fn linear_issue_list(&self, raw: Value) -> Result<Value> {
        let p: IssueListParams = parse(raw)?;
        let account = self.resolve(&p.sel, "linear")?;
        let mut edges = Vec::new();
        for (edge, v) in [
            ("team", &p.team_id),
            ("project", &p.linear_project_id),
            ("milestone", &p.milestone_id),
            ("cycle", &p.cycle_id),
            ("parent", &p.parent_id),
            ("label", &p.label_id),
        ] {
            if let Some(id) = v {
                validate_remote_id(edge, id)?;
                edges.push((edge.to_owned(), id.clone()));
            }
        }
        let acct = account.account_id.clone();
        let limit = p.limit.unwrap_or(100);
        let (items, next) = match &p.initiative_id {
            // Initiative scope expands through its ordered projects.
            Some(init) => {
                validate_remote_id("initiative_id", init)?;
                let projects = self.read(|c| cache::targets(c, &acct, init, "contains"))?;
                let mut all = Vec::new();
                for pid in projects {
                    let mut e2 = edges.clone();
                    e2.push(("project".into(), pid));
                    let f = IssueFilter {
                        kind: "issue".into(),
                        edges: e2,
                        state: p.state.clone(),
                        text: p.query.clone(),
                        after: None,
                        limit: 500,
                    };
                    all.extend(self.read(|c| cache::query(c, &acct, &f))?.0);
                }
                all.sort_by(|a, b| a.external_id.cmp(&b.external_id));
                all.dedup_by(|a, b| a.external_id == b.external_id);
                if let Some(a) = &p.after {
                    all.retain(|e| &e.external_id > a);
                }
                let next = (all.len() > limit).then(|| all[limit - 1].external_id.clone());
                all.truncate(limit);
                (all, next)
            }
            None => {
                let f = IssueFilter {
                    kind: "issue".into(),
                    edges,
                    state: p.state.clone(),
                    text: p.query.clone(),
                    after: p.after.clone(),
                    limit,
                };
                self.read(|c| cache::query(c, &acct, &f))?
            }
        };
        let freshness = self.freshness_linear(&account)?;
        let issues: Vec<Value> = items
            .iter()
            .map(|e| {
                let mut v = e.to_json();
                v["task"] = model::task_payload(&acct, e);
                v
            })
            .collect();
        Ok(
            json!({"issues": issues, "next": next, "freshness": freshness, "stale": freshness["stale"]}),
        )
    }

    /// Validates a planned issue change against the cached hierarchy.
    fn validate_issue_change(
        &self,
        acct: &str,
        issue: &Entity,
        p: &IssueUpdateParams,
    ) -> Result<()> {
        let hierarchy = |msg: String| {
            ConnectorError::coded(
                tamma_core::ErrorCode::InvalidParams,
                codes::TRACKER_HIERARCHY,
                msg,
            )
        };
        let team = issue.fields["team_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let project = issue.fields["project_id"].as_str().map(str::to_owned);
        self.read(|c| {
            if let Some(s) = &p.state_id {
                let st = cache::get(c, acct, "state", s)?.ok_or_else(|| {
                    ConnectorError::not_found(format!("workflow state `{s}` is not cached"))
                })?;
                if !cache::targets(c, acct, &st.external_id, "team")?.contains(&team) {
                    return Err(hierarchy(format!(
                        "state `{}` belongs to another team",
                        st.title
                    )));
                }
            }
            if let Some(m) = &p.milestone_id {
                cache::get(c, acct, "milestone", m)?.ok_or_else(|| {
                    ConnectorError::not_found(format!("milestone `{m}` is not cached"))
                })?;
                let mp = cache::targets(c, acct, m, "project")?;
                if project.as_ref().is_none_or(|pid| !mp.contains(pid)) {
                    return Err(hierarchy(
                        "the milestone belongs to a different project than the issue".into(),
                    ));
                }
            }
            if let Some(cy) = &p.cycle_id {
                cache::get(c, acct, "cycle", cy)?.ok_or_else(|| {
                    ConnectorError::not_found(format!("cycle `{cy}` is not cached"))
                })?;
                if !cache::targets(c, acct, cy, "team")?.contains(&team) {
                    return Err(hierarchy("the cycle belongs to another team".into()));
                }
            }
            if let Some(parent) = &p.parent_id {
                if *parent == issue.external_id {
                    return Err(hierarchy("an issue cannot be its own parent".into()));
                }
                cache::get(c, acct, "issue", parent)?.ok_or_else(|| {
                    ConnectorError::not_found(format!("parent issue `{parent}` is not cached"))
                })?;
                // Walk up from the new parent: reaching the issue would create a cycle.
                let mut cur = parent.clone();
                for _ in 0..64 {
                    match cache::targets(c, acct, &cur, "parent")?.into_iter().next() {
                        Some(up) if up == issue.external_id => {
                            return Err(hierarchy(
                                "the new parent is a descendant of this issue".into(),
                            ))
                        }
                        Some(up) => cur = up,
                        None => break,
                    }
                }
            }
            if let Some(labels) = &p.label_ids {
                for l in labels {
                    cache::get(c, acct, "label", l)?.ok_or_else(|| {
                        ConnectorError::not_found(format!("label `{l}` is not cached"))
                    })?;
                }
            }
            if let Some(pr) = p.priority {
                if !(0..=4).contains(&pr) {
                    return Err(ConnectorError::invalid(
                        "priority must be 0 (none) to 4 (low)",
                    ));
                }
            }
            Ok(())
        })
    }

    pub(super) fn linear_issue_update(&self, raw: Value, principal: &str) -> Result<Value> {
        let raw_params = raw.clone();
        let p: IssueUpdateParams = parse(raw)?;
        let account = self.resolve(&p.sel, "linear")?;
        account.require_writable("graph")?;
        let issue = self.linear_entity(&account, &p.issue)?;
        if issue.kind != "issue" {
            return Err(ConnectorError::invalid(format!(
                "`{}` is a {}, not an issue",
                p.issue, issue.kind
            )));
        }
        if let Some(v) = &p.expected_version {
            if *v != issue.source_version {
                return Err(ConnectorError::conflict(
                    codes::REMOTE,
                    "the issue changed since it was read",
                )
                .with_detail(json!({"cached_version": issue.source_version})));
            }
        }
        self.validate_issue_change(&account.account_id, &issue, &p)?;
        let mut input = serde_json::Map::new();
        let mut put = |k: &str, v: Option<Value>| {
            if let Some(v) = v {
                input.insert(k.into(), v);
            }
        };
        put("title", p.title.clone().map(Value::from));
        put("stateId", p.state_id.clone().map(Value::from));
        put("priority", p.priority.map(Value::from));
        put("estimate", p.estimate.map(Value::from));
        put("assigneeId", p.assignee_id.clone().map(Value::from));
        put("labelIds", p.label_ids.clone().map(|l| json!(l)));
        put(
            "projectMilestoneId",
            p.milestone_id.clone().map(Value::from),
        );
        put("cycleId", p.cycle_id.clone().map(Value::from));
        put("parentId", p.parent_id.clone().map(Value::from));
        if input.is_empty() {
            return Err(ConnectorError::invalid("no issue fields to update"));
        }
        let url = LINEAR_GRAPHQL_URL.to_owned();
        let stream = ISSUE_STREAM;
        let issue_id = issue.external_id.clone();
        let tenant = tenant(&account);
        let account_id = account.account_id.clone();
        let budget_key = Self::budget_key(&account);
        self.mutate(
            Mutation {
                scope: "tracker.linear.issue.update",
                principal,
                command_id: p.command_id.clone(),
                params: &raw_params,
                action_key: "effect:tracker.issue.update",
                confirmed: p.confirmed,
                account: &account,
                target: format!("linear:{}:{}", account.account_id, issue_id),
                metadata: None,
            },
            || {
                self.budgets.note_complexity(&budget_key, model::ISSUE_UPDATE_COST);
                let resp = self.with_api(
                    &account,
                    Some(&url),
                    RepoGuardProof::for_non_repo_service(NonRepoService::Linear),
                    |api| {
                    api.graphql(&url, "IssueUpdate", model::ISSUE_UPDATE, json!({"id": issue_id, "input": Value::Object(input)}), true)
                })?;
                let node = &resp.data["issueUpdate"]["issue"];
                if resp.data["issueUpdate"]["success"].as_bool() != Some(true) || node.is_null() {
                    return Err(ConnectorError::coded(
                        tamma_core::ErrorCode::InvalidParams,
                        codes::REMOTE,
                        resp.errors.first().cloned().unwrap_or_else(|| "Linear rejected the update".into()),
                    ));
                }
                let now = tamma_core::now_rfc3339();
                let (entity, edges, owned, search) = model::map_node(&stream, &account_id, &tenant, node, &now)
                    .ok_or_else(|| ConnectorError::internal("unexpected issue shape"))?;
                let task = model::task_payload(&account_id, &entity);
                let response = json!({"issue": entity.to_json(), "task": task});
                let commit: Commit = Box::new(move |tx| {
                    ingest_node(tx, &account_id, &entity, &edges, &owned, &search)?;
                    issue_synced(&account_id, &entity).emit(tx)?;
                    ev(
                        "TRACKER.MUTATION.SETTLED",
                        json!({"account_id": account_id, "tracker": "linear", "operation": "issue.update",
                               "entity_id": entity.external_id, "key": entity.key, "status": "settled"}),
                    )
                    .tag("accountId", &account_id)
                    .emit(tx)
                });
                Ok((response, commit))
            },
        )
    }
}

#[derive(Debug, Default)]
struct StreamReport {
    pages: usize,
    seen: usize,
    changed: usize,
    tombstoned: usize,
    complete: bool,
    errors: Vec<String>,
}
