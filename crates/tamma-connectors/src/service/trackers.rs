//! `tracker.github_projects.*` and `tracker.jira.*` (D8-5): metadata discovery, typed GitHub
//! Projects v2 field updates and Jira transitions validated against metadata discovered
//! immediately before dispatch, plus the project syncs that feed `TASK.ISSUE.SYNCED`.

use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{json, Value};

use super::accounts::{Account, Sel};
use super::{parse, AccessKind, Commit, Connectors, Mutation, NonRepoService, RepoGuardProof};
use crate::cache::{self, Entity};
use crate::error::{codes, ConnectorError, Result};
use crate::events::ev;
use crate::github_projects::{self as ghp, FieldValue, ProjectField};
use crate::http::{encode_segment, Api};
use crate::ids::{github_graphql_url, validate_remote_id};
use crate::jira::{self, FieldContext};

const ITEMS_PAGE: u64 = 50;
const JIRA_PAGE: u64 = 100;
const JIRA_MAX_PAGES: usize = 50;
const JIRA_BASE_FIELDS: &[&str] = &[
    "summary",
    "status",
    "priority",
    "assignee",
    "labels",
    "parent",
    "issuetype",
    "description",
    "project",
    "updated",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FieldsParams {
    #[serde(flatten)]
    sel: Sel,
    /// Projects v2 node id (`PVT_…`).
    gh_project_id: String,
    #[serde(default)]
    refresh: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GhUpdateParams {
    #[serde(flatten)]
    sel: Sel,
    gh_project_id: String,
    item_id: String,
    field_id: String,
    value: FieldValue,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    command_id: Option<String>,
    #[serde(default)]
    confirmed: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SprintParams {
    #[serde(flatten)]
    sel: Sel,
    project_key: String,
    #[serde(default)]
    board_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TransitionsParams {
    #[serde(flatten)]
    sel: Sel,
    issue_key: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TransitionParams {
    #[serde(flatten)]
    sel: Sel,
    issue_key: String,
    #[serde(default)]
    transition_id: Option<String>,
    /// Target status name (resolved against the discovered transitions).
    #[serde(default)]
    to_status: Option<String>,
    #[serde(default)]
    fields: Option<Value>,
    /// Optimistic guard on the current status name.
    #[serde(default)]
    expected_status: Option<String>,
    /// Also move the issue into this sprint.
    #[serde(default)]
    sprint_id: Option<u64>,
    #[serde(default)]
    command_id: Option<String>,
    #[serde(default)]
    confirmed: bool,
}

fn gh_task_payload(account_id: &str, e: &Entity) -> Value {
    let f = &e.fields;
    let task_id = format!("github:{}", e.external_id);
    json!({
        "task_id": task_id,
        "taskId": task_id,
        "title": e.title,
        "status": f["status"],
        "priority": "none",
        "projectId": f["project_id"],
        "milestoneId": f["iteration_id"],
        "source": "github",
        "url": f["url"],
        "assignee": f["assignees"].get(0),
        "labels": f["labels"],
        "issueKey": e.key,
        "issueId": e.external_id,
        "accountId": account_id,
    })
}

fn map_item(
    account_id: &str,
    project: &str,
    item: &Value,
    fields: &[ProjectField],
    now: &str,
) -> Option<Entity> {
    let id = item["id"].as_str()?.to_owned();
    let content = &item["content"];
    let values = ghp::item_values(item);
    let iteration = fields
        .iter()
        .find(|f| f.data_type == "ITERATION")
        .and_then(|f| values[&f.id]["iteration_id"].as_str().map(str::to_owned));
    let key = match (
        content["repository"]["nameWithOwner"].as_str(),
        content["number"].as_u64(),
    ) {
        (Some(r), Some(n)) => Some(format!("{r}#{n}")),
        _ => None,
    };
    Some(Entity {
        account_id: account_id.to_owned(),
        tenant: project.to_owned(),
        kind: "gh_project_item".into(),
        external_id: id,
        key,
        title: content["title"].as_str().unwrap_or_default().to_owned(),
        state: content["state"].as_str().map(str::to_owned),
        source_version: item["updatedAt"]
            .as_str()
            .unwrap_or("1970-01-01T00:00:00Z")
            .to_owned(),
        fields: json!({
            "project_id": project,
            "repo": content["repository"]["nameWithOwner"],
            "content_id": content["id"],
            "content_type": content["__typename"],
            "url": content["url"],
            "values": values,
            "status": ghp::desktop_status(item, fields),
            "iteration_id": iteration,
            "assignees": content["assignees"]["nodes"].as_array().map(|a| a.iter().map(|x| x["login"].clone()).collect::<Vec<_>>()).unwrap_or_default(),
            "labels": content["labels"]["nodes"].as_array().map(|a| a.iter().map(|x| x["name"].clone()).collect::<Vec<_>>()).unwrap_or_default(),
        }),
        observed_at: now.to_owned(),
        tombstone: false,
    })
}

fn metadata_entity(
    account_id: &str,
    tenant: &str,
    kind: &str,
    id: &str,
    title: &str,
    fields: Value,
    now: &str,
) -> Entity {
    Entity {
        account_id: account_id.to_owned(),
        tenant: tenant.to_owned(),
        kind: kind.to_owned(),
        external_id: id.to_owned(),
        key: None,
        title: title.to_owned(),
        state: None,
        source_version: "0".into(),
        fields,
        observed_at: now.to_owned(),
        tombstone: false,
    }
}

fn synced(account_id: &str, payload: Value, source: &str) -> crate::events::Ev {
    ev("TASK.ISSUE.SYNCED", payload)
        .tag("accountId", account_id)
        .tag("source", source)
}

/// Read-only POST (search APIs): a lost response is never an uncertain effect.
fn post_read(api: &Api<'_>, path: &str, body: &Value) -> Result<Value> {
    let resp = api.send_checked("POST", path, Some(body), false)?;
    resp.parse_json()
}

/// Effect POST whose success response may be empty (`204`).
fn post_effect(api: &Api<'_>, path: &str, body: &Value) -> Result<()> {
    api.send_checked("POST", path, Some(body), true)?;
    Ok(())
}

impl Connectors {
    /// Discovers project fields (fresh), caching them for offline reads.
    fn discover_project(
        &self,
        account: &Account,
        project: &str,
    ) -> Result<(String, Vec<ProjectField>, bool)> {
        let url = github_graphql_url(&account.host);
        let resp = self.with_api(
            account,
            Some(&url),
            RepoGuardProof::for_non_repo_service(NonRepoService::GithubProjectsBoardMetadata),
            |api| {
                api.graphql(
                    &url,
                    "ProjectFields",
                    ghp::PROJECT_FIELDS,
                    json!({"id": project}),
                    false,
                )
            },
        );
        match resp {
            Ok(r) => {
                if r.data.is_null() && !r.errors.is_empty() {
                    return Err(ConnectorError::coded(
                        tamma_core::ErrorCode::Internal,
                        codes::REMOTE,
                        r.errors.join("; "),
                    ));
                }
                let (title, fields) = ghp::parse_fields(&r.data)?;
                let now = tamma_core::now_rfc3339();
                let acct = account.account_id.clone();
                let entity = metadata_entity(
                    &acct,
                    project,
                    "gh_project",
                    project,
                    &title,
                    json!({"fields": fields}),
                    &now,
                );
                self.tx(|tx| {
                    if cache::upsert(tx, &entity, &title)? {
                        ev(
                            "TRACKER.METADATA.CHANGED",
                            json!({"account_id": acct, "tracker": "github_projects", "scope": project,
                                   "title": title, "fields": fields.len(), "status": "discovered"}),
                        )
                        .tag("accountId", &acct)
                        .emit(tx)?;
                    }
                    Ok(())
                })?;
                Ok((title, fields, false))
            }
            Err(e) if e.stable_code() == Some(codes::OFFLINE) => {
                let cached = self
                    .read(|c| cache::get(c, &account.account_id, "gh_project", project))?
                    .ok_or(e)?;
                let fields: Vec<ProjectField> =
                    serde_json::from_value(cached.fields["fields"].clone())?;
                Ok((cached.title, fields, true))
            }
            Err(e) => Err(e),
        }
    }

    pub(super) fn gh_project_fields(&self, raw: Value) -> Result<Value> {
        let p: FieldsParams = parse(raw)?;
        validate_remote_id("gh_project_id", &p.gh_project_id)?;
        let account = self.resolve(&p.sel, "github_projects")?;
        let (title, fields, stale) = if p.refresh == Some(false) {
            let cached = self
                .read(|c| cache::get(c, &account.account_id, "gh_project", &p.gh_project_id))?
                .ok_or_else(|| ConnectorError::not_found("project fields are not cached"))?;
            (
                cached.title.clone(),
                serde_json::from_value(cached.fields["fields"].clone())?,
                true,
            )
        } else {
            self.discover_project(&account, &p.gh_project_id)?
        };
        let typed: Vec<Value> = fields
            .iter()
            .map(|f| json!({"id": f.id, "name": f.name, "data_type": f.data_type, "writable": f.writable(), "options": f.options}))
            .collect();
        Ok(
            json!({"project": {"id": p.gh_project_id, "title": title}, "fields": typed, "stale": stale,
                  "capability": account.capabilities()["operations"]["projects_v2"]}),
        )
    }

    pub(super) fn sync_github_project(
        &self,
        account: &Account,
        project: &str,
        sel: &Sel,
    ) -> Result<Value> {
        let (_, fields, stale) = self.discover_project(account, project)?;
        if stale {
            return Err(ConnectorError::coded(
                tamma_core::ErrorCode::Internal,
                codes::OFFLINE,
                "provider is unreachable",
            ));
        }
        let url = github_graphql_url(&account.host);
        let resource = format!("github_project:{project}");
        let acct = account.account_id.clone();
        let mut after: Option<String> = None;
        let (mut seen, mut changed, mut filtered, mut pages) = (0usize, 0usize, 0usize, 0usize);
        loop {
            let resp = self.with_api(
                account,
                Some(&url),
                RepoGuardProof::for_non_repo_service(NonRepoService::GithubProjectsBoardMetadata),
                |api| {
                    api.graphql(
                        &url,
                        "ProjectItems",
                        ghp::PROJECT_ITEMS,
                        json!({"id": project, "first": ITEMS_PAGE, "after": after}),
                        false,
                    )
                },
            )?;
            let conn_v = &resp.data["node"]["items"];
            if conn_v.is_null() {
                return Err(ConnectorError::coded(
                    tamma_core::ErrorCode::Internal,
                    codes::PARTIAL,
                    resp.errors.join("; "),
                ));
            }
            let now = tamma_core::now_rfc3339();
            let mut items = Vec::new();
            for node in conn_v["nodes"].as_array().into_iter().flatten() {
                let Some(e) = map_item(&acct, project, node, &fields, &now) else {
                    continue;
                };
                let allowed = e.fields["repo"]
                    .as_str()
                    .filter(|r| !r.is_empty())
                    .is_some_and(|item_repo| {
                        self.guard_repo_access(
                            account,
                            sel.project_id.as_deref(),
                            sel.run_id.as_deref(),
                            item_repo,
                            None,
                            "tracker.github_projects.read",
                            AccessKind::Read,
                        )
                        .is_ok()
                    });
                if allowed {
                    items.push(e);
                } else {
                    filtered += 1;
                }
            }
            let has_next = conn_v["pageInfo"]["hasNextPage"].as_bool().unwrap_or(false);
            let end = conn_v["pageInfo"]["endCursor"].as_str().map(str::to_owned);
            seen += items.len();
            pages += 1;
            changed += self.tx(|tx| {
                let mut n = 0;
                for e in &items {
                    let search = format!("{} {}", e.key.clone().unwrap_or_default(), e.title);
                    if cache::upsert(tx, e, &search)? {
                        n += 1;
                        synced(&acct, gh_task_payload(&acct, e), "github_projects").emit(tx)?;
                    }
                }
                let state = if has_next { "in_progress" } else { "complete" };
                cache::commit_cursor(
                    tx,
                    &acct,
                    &resource,
                    "items",
                    if has_next { end.as_deref() } else { None },
                    state,
                    None,
                    i64::try_from(items.len()).unwrap_or(0),
                    &now,
                )?;
                Ok(n)
            })?;
            if !has_next || pages >= 200 {
                break;
            }
            after = end;
        }
        let res = resource.clone();
        self.tx(|tx| {
            ev(
                "CONNECTOR.SYNC.COMMITTED",
                json!({"account_id": acct, "resource": res, "streams": {"items": seen},
                       "changed": changed, "partial": false, "status": "committed"}),
            )
            .tag("accountId", &acct)
            .emit(tx)
        })?;
        Ok(json!({
            "resource": resource,
            "items": seen,
            "changed": changed,
            "filtered_foreign_items": filtered,
            "pages": pages,
        }))
    }

    pub(super) fn gh_project_update(&self, raw: Value, principal: &str) -> Result<Value> {
        let raw_params = raw.clone();
        let p: GhUpdateParams = parse(raw)?;
        for (f, v) in [
            ("gh_project_id", &p.gh_project_id),
            ("item_id", &p.item_id),
            ("field_id", &p.field_id),
        ] {
            validate_remote_id(f, v)?;
        }
        let account = self.resolve(&p.sel, "github_projects")?;
        account.require_writable("projects_v2")?;
        // Check the target item's repository BEFORE any write mutation leaves the machine.
        // If the caller explicitly named a foreign repo, fail closed immediately with zero
        // network calls. Otherwise ALWAYS resolve the item's actual repository from cache or
        // GitHub (`ITEM_REPO`) so a caller cannot spoof `repo` to write to a foreign item.
        let url = github_graphql_url(&account.host);
        if let Some(claimed) = p.repo.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let _ = self.guard_repo_access(
                &account,
                p.sel.project_id.as_deref(),
                p.sel.run_id.as_deref(),
                claimed,
                None,
                "tracker.github_projects.update",
                AccessKind::Write,
            )?;
        }
        let item_repo = if let Some(cached) =
            self.read(|c| cache::get(c, &account.account_id, "gh_project_item", &p.item_id))?
        {
            cached.fields["repo"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| {
                    ConnectorError::coded(
                        tamma_core::ErrorCode::InvalidRequest,
                        codes::REPO_CONSENT_REQUIRED,
                        "project item has no repository; confirm before modifying",
                    )
                })?
        } else {
            let resp = self.with_api(
                &account,
                Some(&url),
                RepoGuardProof::for_non_repo_service(NonRepoService::GithubProjectsBoardMetadata),
                |api| {
                    api.graphql(
                        &url,
                        "ProjectItemRepo",
                        ghp::ITEM_REPO,
                        json!({"id": p.item_id}),
                        false,
                    )
                },
            )?;
            resp.data["node"]["content"]["repository"]["nameWithOwner"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| {
                    ConnectorError::coded(
                        tamma_core::ErrorCode::InvalidRequest,
                        codes::REPO_CONSENT_REQUIRED,
                        "project item repository could not be confirmed; confirm before modifying",
                    )
                })?
        };
        if let Some(claimed) = p.repo.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !claimed.eq_ignore_ascii_case(&item_repo) {
                return Err(ConnectorError::coded(
                    tamma_core::ErrorCode::InvalidRequest,
                    codes::REPO_CONSENT_REQUIRED,
                    format!(
                        "project item belongs to `{item_repo}`, not `{claimed}`; confirm before modifying"
                    ),
                ));
            }
        }
        let write_proof = self.guard_repo_access(
            &account,
            p.sel.project_id.as_deref(),
            p.sel.run_id.as_deref(),
            &item_repo,
            None,
            "tracker.github_projects.update",
            AccessKind::Write,
        )?;
        // Validate against metadata discovered now, never against a stale schema.
        let (_, fields, stale) = self.discover_project(&account, &p.gh_project_id)?;
        if stale {
            return Err(ConnectorError::coded(
                tamma_core::ErrorCode::Internal,
                codes::OFFLINE,
                "field metadata cannot be refreshed offline",
            ));
        }
        let field = fields
            .iter()
            .find(|f| f.id == p.field_id)
            .cloned()
            .ok_or_else(|| {
                ConnectorError::coded(tamma_core::ErrorCode::InvalidParams, codes::TRACKER_INVALID, format!("field `{}` is not on this project", p.field_id))
                    .with_detail(json!({"fields": fields.iter().map(|f| json!({"id": f.id, "name": f.name})).collect::<Vec<_>>()}))
            })?;
        let value = ghp::validate_value(&field, &p.value)?;
        let acct = account.account_id.clone();
        let (project, item) = (p.gh_project_id.clone(), p.item_id.clone());
        let mut write_proof = Some(write_proof);
        self.mutate(
            Mutation {
                scope: "tracker.github_projects.update",
                principal,
                command_id: p.command_id.clone(),
                params: &raw_params,
                action_key: "effect:tracker.issue.update",
                confirmed: p.confirmed,
                account: &account,
                target: format!("ghp:{}:{}:{}", acct, project, item),
                metadata: None,
            },
            || {
                let (op, query, root, input) = match &value {
                    Some(v) => ("UpdateProjectV2ItemFieldValue", ghp::UPDATE_FIELD, "updateProjectV2ItemFieldValue",
                                json!({"projectId": project, "itemId": item, "fieldId": field.id, "value": v})),
                    None => ("ClearProjectV2ItemFieldValue", ghp::CLEAR_FIELD, "clearProjectV2ItemFieldValue",
                             json!({"projectId": project, "itemId": item, "fieldId": field.id})),
                };
                let proof = write_proof.take().ok_or_else(|| ConnectorError::internal("missing repo guard proof"))?;
                let resp = self.with_api(&account, Some(&url), proof, |api| api.graphql(&url, op, query, json!({"input": input}), true))?;
                let updated = &resp.data[root]["projectV2Item"];
                if updated["id"].as_str().is_none() {
                    return Err(ConnectorError::coded(
                        tamma_core::ErrorCode::InvalidParams,
                        codes::REMOTE,
                        resp.errors.first().cloned().unwrap_or_else(|| "GitHub rejected the field update".into()),
                    ));
                }
                let version = updated["updatedAt"].as_str().unwrap_or_default().to_owned();
                // `value` is `None` only for a clear; text, number and date echo their input.
                let typed = match (&p.value, &value) {
                    (FieldValue::SingleSelectOptionId(o), _) => json!({"single_select_option_id": o, "name": field.options.iter().find(|x| &x.id == o).map(|x| x.name.clone())}),
                    (FieldValue::IterationId(i), _) => json!({"iteration_id": i, "title": field.options.iter().find(|x| &x.id == i).map(|x| x.name.clone())}),
                    (_, Some(v)) => v.clone(),
                    (_, None) => Value::Null,
                };
                let response = json!({"item_id": item, "field": {"id": field.id, "name": field.name, "data_type": field.data_type},
                                      "value": typed, "updated_at": version});
                let (acct, project, item, field) = (acct.clone(), project.clone(), item.clone(), field.clone());
                let fields_c = fields.clone();
                let commit: Commit = Box::new(move |tx| {
                    if let Some(mut e) = cache::get(tx, &acct, "gh_project_item", &item)? {
                        let values = &mut e.fields["values"];
                        if typed.is_null() {
                            if let Some(o) = values.as_object_mut() {
                                o.remove(&field.id);
                            }
                        } else {
                            values[&field.id] = typed.clone();
                        }
                        e.fields["status"] = json!(status_from_values(&e.fields["values"], &fields_c, e.state.as_deref()));
                        if field.data_type == "ITERATION" {
                            e.fields["iteration_id"] = typed["iteration_id"].clone();
                        }
                        if !version.is_empty() {
                            e.source_version = version.clone();
                        }
                        e.observed_at = tamma_core::now_rfc3339();
                        let search = format!("{} {}", e.key.clone().unwrap_or_default(), e.title);
                        cache::upsert(tx, &e, &search)?;
                        synced(&acct, gh_task_payload(&acct, &e), "github_projects").emit(tx)?;
                    }
                    ev(
                        "TRACKER.MUTATION.SETTLED",
                        json!({"account_id": acct, "tracker": "github_projects", "operation": "field.update",
                               "entity_id": item, "field_id": field.id, "scope": project, "status": "settled"}),
                    )
                    .tag("accountId", &acct)
                    .emit(tx)
                });
                Ok((response, commit))
            },
        )
    }

    // ---- Jira ---------------------------------------------------------------------------

    /// Discovers (and caches) the site's story-point / sprint field context.
    fn jira_context(&self, account: &Account, refresh: bool) -> Result<FieldContext> {
        let acct = account.account_id.clone();
        if !refresh {
            if let Some(e) = self.read(|c| cache::get(c, &acct, "jira_fields", "site"))? {
                if let Ok(ctx) = serde_json::from_value::<CtxRow>(e.fields.clone()) {
                    return Ok(FieldContext {
                        story_points_field: ctx.story_points_field,
                        sprint_field: ctx.sprint_field,
                    });
                }
            }
        }
        let fields = self.with_api(
            account,
            None,
            RepoGuardProof::for_non_repo_service(NonRepoService::Jira),
            |api| api.json("GET", "/rest/api/3/field", None),
        )?;
        let ctx = jira::discover_fields(&fields);
        let now = tamma_core::now_rfc3339();
        let entity = metadata_entity(
            &acct,
            &account.host,
            "jira_fields",
            "site",
            "fields",
            json!(ctx),
            &now,
        );
        self.tx(|tx| {
            if cache::upsert(tx, &entity, "fields")? {
                ev(
                    "TRACKER.METADATA.CHANGED",
                    json!({"account_id": acct, "tracker": "jira", "scope": "fields",
                           "story_points_field": ctx.story_points_field, "sprint_field": ctx.sprint_field, "status": "discovered"}),
                )
                .tag("accountId", &acct)
                .emit(tx)?;
            }
            Ok(())
        })?;
        Ok(ctx)
    }

    pub(super) fn jira_sprints(&self, raw: Value) -> Result<Value> {
        let p: SprintParams = parse(raw)?;
        validate_project_key(&p.project_key)?;
        let account = self.resolve(&p.sel, "jira")?;
        let ctx = self.jira_context(&account, true)?;
        let boards = self.with_api(
            &account,
            None,
            RepoGuardProof::for_non_repo_service(NonRepoService::Jira),
            |api| {
                api.json(
                    "GET",
                    &format!(
                        "/rest/agile/1.0/board?projectKeyOrId={}",
                        encode_segment(&p.project_key)
                    ),
                    None,
                )
            },
        )?;
        let boards: Vec<Value> = boards["values"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|b| json!({"id": b["id"], "name": b["name"], "type": b["type"]}))
            .collect();
        let board = match p.board_id {
            Some(id) => boards
                .iter()
                .find(|b| b["id"].as_u64() == Some(id))
                .cloned()
                .ok_or_else(|| {
                    ConnectorError::not_found(format!(
                        "board {id} is not on project {}",
                        p.project_key
                    ))
                })?,
            None => boards
                .iter()
                .find(|b| b["type"] == "scrum")
                .or_else(|| boards.first())
                .cloned()
                .ok_or_else(|| ConnectorError::not_found("the project has no boards"))?,
        };
        let board_id = board["id"].as_u64().unwrap_or_default();
        let sprints = if board["type"] == "kanban" {
            Vec::new()
        } else {
            let v = self.with_api(
                &account,
                None,
                RepoGuardProof::for_non_repo_service(NonRepoService::Jira),
                |api| {
                    api.json(
                        "GET",
                        &format!("/rest/agile/1.0/board/{board_id}/sprint?state=active,future"),
                        None,
                    )
                },
            )?;
            v["values"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|s| json!({"id": s["id"], "name": s["name"], "state": s["state"], "start_date": s["startDate"], "end_date": s["endDate"]}))
                .collect()
        };
        let acct = account.account_id.clone();
        let now = tamma_core::now_rfc3339();
        let meta = metadata_entity(
            &acct,
            &account.host,
            "jira_board",
            &board_id.to_string(),
            board["name"].as_str().unwrap_or_default(),
            json!({"project_key": p.project_key, "sprints": sprints}),
            &now,
        );
        self.tx(|tx| {
            if cache::upsert(tx, &meta, "board")? {
                ev(
                    "TRACKER.METADATA.CHANGED",
                    json!({"account_id": acct, "tracker": "jira", "scope": format!("board:{board_id}"),
                           "sprints": meta.fields["sprints"].as_array().map_or(0, Vec::len), "status": "discovered"}),
                )
                .tag("accountId", &acct)
                .emit(tx)?;
            }
            Ok(())
        })?;
        Ok(json!({"boards": boards, "board": board, "sprints": sprints, "fields": ctx}))
    }

    fn discover_transitions(&self, account: &Account, key: &str) -> Result<Vec<jira::Transition>> {
        let v = self.with_api(
            account,
            None,
            RepoGuardProof::for_non_repo_service(NonRepoService::Jira),
            |api| {
                api.json(
                    "GET",
                    &format!(
                        "/rest/api/3/issue/{}/transitions?expand=transitions.fields",
                        encode_segment(key)
                    ),
                    None,
                )
            },
        )?;
        Ok(jira::parse_transitions(&v))
    }

    pub(super) fn jira_transitions(&self, raw: Value) -> Result<Value> {
        let p: TransitionsParams = parse(raw)?;
        jira::validate_key(&p.issue_key)?;
        let account = self.resolve(&p.sel, "jira")?;
        let ts = self.discover_transitions(&account, &p.issue_key)?;
        Ok(json!({"issue_key": p.issue_key, "transitions": ts}))
    }

    fn fetch_jira_issue(&self, account: &Account, key: &str, ctx: &FieldContext) -> Result<Value> {
        let mut fields: Vec<String> = JIRA_BASE_FIELDS.iter().map(|s| (*s).to_owned()).collect();
        fields.extend(ctx.story_points_field.clone());
        fields.extend(ctx.sprint_field.clone());
        self.with_api(
            account,
            None,
            RepoGuardProof::for_non_repo_service(NonRepoService::Jira),
            |api| {
                api.json(
                    "GET",
                    &format!(
                        "/rest/api/3/issue/{}?fields={}",
                        encode_segment(key),
                        fields.join(",")
                    ),
                    None,
                )
            },
        )
    }

    pub(super) fn jira_transition(&self, raw: Value, principal: &str) -> Result<Value> {
        let raw_params = raw.clone();
        let p: TransitionParams = parse(raw)?;
        jira::validate_key(&p.issue_key)?;
        let account = self.resolve(&p.sel, "jira")?;
        account.require_writable("transitions")?;
        let ctx = self.jira_context(&account, false)?;
        // Rediscover immediately before dispatch: workflows and screens change.
        let available = self.discover_transitions(&account, &p.issue_key)?;
        let chosen = available
            .iter()
            .find(|t| match (&p.transition_id, &p.to_status) {
                (Some(id), _) => &t.id == id,
                (None, Some(name)) => t.to_status.eq_ignore_ascii_case(name) || t.name.eq_ignore_ascii_case(name),
                (None, None) => false,
            })
            .cloned()
            .ok_or_else(|| {
                ConnectorError::coded(
                    tamma_core::ErrorCode::Conflict,
                    codes::TRANSITION_UNAVAILABLE,
                    "the requested transition is not available for this issue now",
                )
                .with_detail(json!({"available": available.iter().map(|t| json!({"id": t.id, "name": t.name, "to": t.to_status})).collect::<Vec<_>>()}))
            })?;
        let fields = p.fields.clone().unwrap_or_else(|| json!({}));
        if !fields.is_object() {
            return Err(ConnectorError::invalid("`fields` must be an object"));
        }
        jira::validate_transition(&chosen, &fields)?;
        let current = self.fetch_jira_issue(&account, &p.issue_key, &ctx)?;
        if let Some(expected) = &p.expected_status {
            let now_status = current["fields"]["status"]["name"]
                .as_str()
                .unwrap_or_default();
            if !now_status.eq_ignore_ascii_case(expected) {
                return Err(ConnectorError::conflict(
                    codes::REMOTE,
                    format!("issue status is `{now_status}`, not `{expected}`"),
                )
                .with_detail(json!({"status": now_status})));
            }
        }
        if let Some(sprint) = p.sprint_id {
            let known = self.read(|c| sprint_known(c, &account.account_id, sprint))?;
            if !known {
                return Err(ConnectorError::coded(
                    tamma_core::ErrorCode::InvalidParams,
                    codes::TRACKER_INVALID,
                    format!("sprint {sprint} was not discovered; call tracker.jira.sprints first"),
                ));
            }
        }
        let acct = account.account_id.clone();
        let key = p.issue_key.clone();
        let site = account.host.clone();
        self.mutate(
            Mutation {
                scope: "tracker.jira.transition",
                principal,
                command_id: p.command_id.clone(),
                params: &raw_params,
                action_key: "effect:tracker.issue.update",
                confirmed: p.confirmed,
                account: &account,
                target: format!("jira:{acct}:{key}"),
                metadata: None,
            },
            || {
                let mut body = json!({"transition": {"id": chosen.id}});
                if fields.as_object().is_some_and(|o| !o.is_empty()) {
                    body["fields"] = fields.clone();
                }
                self.with_api(
                    &account,
                    None,
                    RepoGuardProof::for_non_repo_service(NonRepoService::Jira),
                    |api| post_effect(api, &format!("/rest/api/3/issue/{}/transitions", encode_segment(&key)), &body),
                )?;
                if let Some(sprint) = p.sprint_id {
                    self.with_api(
                        &account,
                        None,
                        RepoGuardProof::for_non_repo_service(NonRepoService::Jira),
                        |api| post_effect(api, &format!("/rest/agile/1.0/sprint/{sprint}/issue"), &json!({"issues": [key]})),
                    )?;
                }
                let fresh = self.fetch_jira_issue(&account, &key, &ctx)?;
                let now = tamma_core::now_rfc3339();
                let entity = jira::map_issue(&acct, &site, &fresh, &ctx, &now).ok_or_else(|| ConnectorError::internal("unexpected Jira issue shape"))?;
                let task = jira::task_payload(&acct, &entity);
                let response = json!({"issue": entity.to_json(), "task": task, "transition": {"id": chosen.id, "name": chosen.name, "to": chosen.to_status}});
                let (acct, chosen) = (acct.clone(), chosen.clone());
                let commit: Commit = Box::new(move |tx| {
                    let search = format!("{} {}", entity.key.clone().unwrap_or_default(), entity.title);
                    cache::upsert(tx, &entity, &search)?;
                    synced(&acct, jira::task_payload(&acct, &entity), "jira").emit(tx)?;
                    ev(
                        "TRACKER.MUTATION.SETTLED",
                        json!({"account_id": acct, "tracker": "jira", "operation": "transition",
                               "entity_id": entity.external_id, "key": entity.key, "transition_id": chosen.id,
                               "to_status": chosen.to_status, "status": "settled"}),
                    )
                    .tag("accountId", &acct)
                    .emit(tx)
                });
                Ok((response, commit))
            },
        )
    }

    pub(super) fn sync_jira_project(&self, account: &Account, key: &str) -> Result<Value> {
        validate_project_key(key)?;
        let ctx = self.jira_context(account, false)?;
        let mut fields: Vec<String> = JIRA_BASE_FIELDS.iter().map(|s| (*s).to_owned()).collect();
        fields.extend(ctx.story_points_field.clone());
        fields.extend(ctx.sprint_field.clone());
        let resource = format!("jira_project:{key}");
        let acct = account.account_id.clone();
        let mut token: Option<String> = None;
        let (mut seen, mut changed, mut pages) = (0usize, 0usize, 0usize);
        loop {
            let body = json!({"jql": format!("project = \"{key}\" ORDER BY updated ASC"), "fields": fields,
                              "maxResults": JIRA_PAGE, "nextPageToken": token});
            let v = self.with_api(
                account,
                None,
                RepoGuardProof::for_non_repo_service(NonRepoService::Jira),
                |api| post_read(api, "/rest/api/3/search/jql", &body),
            )?;
            let now = tamma_core::now_rfc3339();
            let issues: Vec<Entity> = v["issues"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|i| jira::map_issue(&acct, &account.host, i, &ctx, &now))
                .collect();
            let next = v["nextPageToken"].as_str().map(str::to_owned);
            let done = next.is_none() || v["isLast"].as_bool() == Some(true);
            seen += issues.len();
            pages += 1;
            changed += self.tx(|tx| {
                let mut n = 0;
                for e in &issues {
                    let search = format!("{} {}", e.key.clone().unwrap_or_default(), e.title);
                    if cache::upsert(tx, e, &search)? {
                        n += 1;
                        synced(&acct, jira::task_payload(&acct, e), "jira").emit(tx)?;
                    }
                }
                let state = if done { "complete" } else { "in_progress" };
                cache::commit_cursor(
                    tx,
                    &acct,
                    &resource,
                    "issues",
                    if done { None } else { next.as_deref() },
                    state,
                    None,
                    i64::try_from(issues.len()).unwrap_or(0),
                    &now,
                )?;
                Ok(n)
            })?;
            if done || pages >= JIRA_MAX_PAGES {
                break;
            }
            token = next;
        }
        let res = resource.clone();
        self.tx(|tx| {
            ev(
                "CONNECTOR.SYNC.COMMITTED",
                json!({"account_id": acct, "resource": res, "streams": {"issues": seen},
                       "changed": changed, "partial": false, "status": "committed"}),
            )
            .tag("accountId", &acct)
            .emit(tx)
        })?;
        Ok(json!({"resource": resource, "issues": seen, "changed": changed, "pages": pages}))
    }
}

#[derive(Debug, Deserialize)]
struct CtxRow {
    story_points_field: Option<String>,
    sprint_field: Option<String>,
}

fn status_from_values(
    values: &Value,
    fields: &[ProjectField],
    state: Option<&str>,
) -> &'static str {
    let item = json!({
        "fieldValues": {"nodes": fields.iter().filter_map(|f| {
            let v = &values[&f.id];
            v["name"].as_str().map(|n| json!({"__typename": "ProjectV2ItemFieldSingleSelectValue", "name": n, "optionId": v["single_select_option_id"], "field": {"id": f.id, "name": f.name}}))
        }).collect::<Vec<_>>()},
        "content": {"state": state},
    });
    ghp::desktop_status(&item, fields)
}

fn sprint_known(c: &Connection, account_id: &str, sprint: u64) -> Result<bool> {
    Ok(cache::list_kind(c, account_id, "jira_board", 500)?
        .iter()
        .any(|b| {
            b.fields["sprints"]
                .as_array()
                .is_some_and(|s| s.iter().any(|x| x["id"].as_u64() == Some(sprint)))
        }))
}

fn validate_project_key(key: &str) -> Result<()> {
    let ok = !key.is_empty()
        && key.len() <= 32
        && key
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && key.as_bytes()[0].is_ascii_uppercase();
    if ok {
        Ok(())
    } else {
        Err(ConnectorError::invalid(
            "`project_key` must be an uppercase Jira project key",
        ))
    }
}

#[cfg(test)]
mod redaction_tests {
    use super::*;
    use crate::testing::{assert_redacted_failure, Scripted};

    #[test]
    fn jira_search_error_redacts_credentials() {
        assert_redacted_failure(&Scripted::new(), "POST", "/search", |api| {
            post_read(api, "/search", &json!({})).map(drop)
        });
    }

    #[test]
    fn jira_effect_error_redacts_credentials() {
        assert_redacted_failure(&Scripted::new(), "POST", "/transitions", |api| {
            post_effect(api, "/transitions", &json!({}))
        });
    }
}
