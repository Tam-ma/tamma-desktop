//! D9-2: local delegation — worktree children, multi-model-family review panels and live
//! provider switches.
//!
//! * **Roles, never accounts.** A delegated child names a role; its turns follow that role's
//!   ranking (Settings → AI accounts → Roles). A `target_instance_id` / `target_model` sent by an older
//!   caller is accepted and ignored, with a one-time notice.
//!
//! * **Local only (ADR-D7).** Every child turn launches through this daemon's provider hub;
//!   a request (or workflow stage) asking for a CI runner fails with
//!   `DELEGATION.CI_DISPATCH_FORBIDDEN` and nothing is created.
//! * **Admission before creation.** Depth, scope, role concurrency, autonomy ceiling, live
//!   governance (catalog floors combined with the D4 Action Catalog — the most restrictive
//!   decision wins) and explicit-target hub admission all run before the child row commits.
//! * **Panels.** Members are pinned to distinct model families drawn from the D3 accounts the
//!   hub admits for the reviewer chain. A failover that collapses two members onto one family
//!   makes the panel undecidable and escalates to a human instead of reporting consensus.

use std::collections::BTreeSet;

use rusqlite::{params, OptionalExtension, Transaction};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tamma_providers::{handoff::SuppliedContext, hub::SwitchRouteSpec};
use uuid::Uuid;

use crate::config::{self, Resolved};
use crate::error::{codes, Result, ThreadsError};
use crate::events::ev;
use crate::providers::model_family;
use crate::service::{parse, receipt_lookup, receipt_store, Threads};
use crate::tree::{
    clip, desktop_status, enqueue, fail, guard_live, is_terminal, load_thread, notify_parent, now,
    set_state, ThreadRow, THREAD_COLS,
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DelegateParams {
    context: Option<SuppliedContext>,
    parent_thread_id: String,
    role: String,
    task: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    isolation: Option<String>,
    #[serde(default)]
    base_ref: Option<String>,
    #[serde(default)]
    target_instance_id: Option<String>,
    #[serde(default)]
    target_model: Option<String>,
    #[serde(default)]
    autonomy: Option<u8>,
    #[serde(default)]
    requires_approval: Option<bool>,
    #[serde(default)]
    one_shot: Option<bool>,
    /// `async` (default: kick a background drive) or `wait` (drive inline, return settled).
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    fork_from: Option<String>,
    #[serde(default)]
    confirmed: Option<bool>,
    #[serde(default)]
    runner: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    repo_path: Option<String>,
    #[serde(default)]
    command_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PanelParams {
    parent_thread_id: String,
    subject: String,
    #[serde(default)]
    revision: Option<String>,
    #[serde(default)]
    members: Option<u8>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    confirmed: Option<bool>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    command_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CapabilitiesParams {
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    repo_path: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SwitchParams {
    thread_id: String,
    instance_id: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    allow_outside_fallback: bool,
    context: Option<SuppliedContext>,
}

impl SwitchParams {
    fn route_spec(self, row: ThreadRow, role: String) -> SwitchRouteSpec {
        SwitchRouteSpec {
            workflow_id: row.thread_id,
            project_id: row.project_id,
            role,
            stage_id: None,
            target_instance_id: Some(self.instance_id),
            target_model: self.model,
            next_fallback: false,
            allow_outside_fallback: self.allow_outside_fallback,
            authorized_kind: None,
            context: self.context,
        }
    }
}

/// A child to create (shared by delegate and panel).
struct ChildSpec {
    id: String,
    /// Configured persona / catalog role id (`planner`, `implementer`, custom persona, ...).
    role: String,
    /// Effective canonical owner work role whose model list will run this child.
    effective_role: String,
    title: String,
    task: String,
    workspace_mode: String,
    autonomy: u8,
    requires_approval: bool,
    one_shot: bool,
    target_instance_id: Option<String>,
    provider_instance_id: Option<String>,
    model_id: Option<String>,
    panel_id: Option<String>,
    family: Option<String>,
    fork_of: Option<String>,
    fork_point: Option<i64>,
    base_ref: Option<String>,
    /// Another repository of the project this child works in (its `repo_id`), when the
    /// worktree flow allowed it; `None` is its parent's.
    checkout_repo_id: Option<String>,
    /// The repositories whose rules apply on top of the project's: every one its parent works
    /// under, then the one this child works in (empty: the project's rules only).
    rules_repo_ids: Vec<String>,
    brief: String,
}

/// The repositories whose rules apply to `row` on top of the project's (`rules_repo_ids`).
pub(crate) fn rules_repos_of(row: &ThreadRow) -> Vec<String> {
    row.options["rules_repo_ids"]
        .as_array()
        .map(|ids| {
            ids.iter()
                .filter_map(|id| id.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// `parent`'s rule repositories, then `id` when it is not one of them already.
fn with_repo(mut ids: Vec<String>, id: Option<&str>) -> Vec<String> {
    if let Some(id) = id.filter(|id| !ids.iter().any(|x| x == id)) {
        ids.push(id.to_owned());
    }
    ids
}

/// How strict a governance decision is: `automated` < `human` < `denied`. A decision nobody
/// knows counts as `denied` (fail closed).
fn rank(decision: &str) -> u8 {
    match decision {
        "automated" => 0,
        "human" => 1,
        _ => 2,
    }
}

/// The decision of that strictness: an unknown one reads as `denied`.
fn by_rank(rank: u8) -> &'static str {
    match rank {
        0 => "automated",
        1 => "human",
        _ => "denied",
    }
}

/// The stricter of two governance decisions: `denied` beats `human` beats `automated`, and
/// one nobody knows is `denied`.
fn stricter(a: &str, b: &str) -> &'static str {
    by_rank(rank(a).max(rank(b)))
}

/// Whether `role` is defined the same way by the project's rules and every repository's.
pub(crate) fn same_role_everywhere(resolved: &Resolved, targets: &[Resolved], role: &str) -> bool {
    let definition = resolved.role(role);
    targets.iter().all(|there| there.role(role) == definition)
}

fn options_of(spec: &ChildSpec) -> Value {
    let mut o = Map::new();
    if let Some(b) = &spec.base_ref {
        o.insert("base_ref".into(), json!(b));
    }
    if let Some(id) = &spec.checkout_repo_id {
        o.insert("checkout_repo_id".into(), json!(id));
    }
    if !spec.rules_repo_ids.is_empty() {
        o.insert("rules_repo_ids".into(), json!(spec.rules_repo_ids));
    }
    o.insert("effective_role".into(), json!(spec.effective_role));
    o.insert("launch".into(), json!("local"));
    Value::Object(o)
}

/// Inserts a child row + its brief, moves the parent into `waiting_for_children` and emits
/// the admission / creation / desktop spawn events — all inside the caller's transaction.
fn insert_child(
    tx: &Transaction<'_>,
    parent: &mut ThreadRow,
    spec: &ChildSpec,
    admission: &Value,
) -> Result<ThreadRow> {
    let ts = now();
    let ws_state = if spec.workspace_mode == "worktree" {
        "pending"
    } else {
        "ready"
    };
    tx.execute(
        &format!(
            "INSERT INTO threads ({THREAD_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, 'delegated', ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, NULL, ?26, NULL, 'working', ?17, ?18, 1, 0, ?19, ?20, ?21, ?22, ?23, ?24, 0, 0, NULL, NULL, ?25, ?25, NULL)"
        ),
        params![
            spec.id,
            parent.thread_id,
            parent.root_thread_id,
            parent.root_workflow_id,
            parent.project_id,
            spec.role,
            spec.title,
            spec.task,
            spec.provider_instance_id,
            spec.model_id,
            spec.target_instance_id,
            options_of(spec).to_string(),
            spec.workspace_mode,
            ws_state,
            // The project folder stays the child's repository (config and governance resolve
            // from it, so a repository inside the project can only tighten them, at
            // admission); a `shared` child works in its parent's own checkout.
            parent.repo_path,
            spec.base_ref,
            i64::from(spec.autonomy),
            i64::from(parent.depth + 1),
            i64::from(spec.requires_approval),
            i64::from(spec.one_shot),
            spec.panel_id,
            spec.family,
            spec.fork_of,
            spec.fork_point,
            ts,
            parent
                .worktree_path
                .as_ref()
                .filter(|_| spec.workspace_mode == "shared"),
        ],
    )?;
    let child = load_thread(tx, &spec.id)?;
    enqueue(tx, &child, "brief", &spec.brief, "queued")?;
    ev(
        "THREAD.DELEGATION.ADMITTED",
        json!({
            "threadId": child.thread_id,
            "parentThreadId": parent.thread_id,
            "role": spec.effective_role,
            "persona": child.role_id,
            "launch": "local",
            "ciDispatch": false,
            "admission": admission,
        }),
    )
    .tag("threadId", &child.thread_id)
    .tag("parentThreadId", &parent.thread_id)
    .tag("projectId", &child.project_id)
    .emit(tx)?;
    ev(
        "THREAD.CREATE.COMMITTED",
        json!({
            "threadId": child.thread_id,
            "parentThreadId": parent.thread_id,
            "rootThreadId": child.root_thread_id,
            "projectId": child.project_id,
            "kind": child.kind,
            "role": spec.effective_role,
            "persona": child.role_id,
            "title": child.title,
            "workspaceMode": child.workspace_mode,
            "autonomy": child.autonomy_level,
            "depth": child.depth,
            "panelId": child.panel_id,
            "family": child.family,
            "forkOf": child.fork_of,
            "workflowId": child.root_workflow_id,
        }),
    )
    .tag("threadId", &child.thread_id)
    .tag("parentThreadId", &parent.thread_id)
    .tag("projectId", &child.project_id)
    .tag_opt("workflowId", child.root_workflow_id.as_deref())
    .emit(tx)?;
    ev(
        "SUBTHREAD.SPAWN.RECORDED",
        json!({
            "subThreadId": child.thread_id,
            "projectId": child.project_id,
            "agent": spec.effective_role,
            "persona": child.role_id,
            "title": child.title,
            "status": desktop_status(&child.work_state),
            "parentThreadId": parent.thread_id,
        }),
    )
    .tag("threadId", &child.thread_id)
    .tag("projectId", &child.project_id)
    .emit(tx)?;
    if !is_terminal(&parent.work_state) && parent.work_state != "waiting_for_approval" {
        set_state(tx, parent, "waiting_for_children")?;
    }
    Ok(child)
}

impl Threads {
    /// Live governance for `keys`: catalog floors combined with the D4 Action Catalog (effect
    /// keys only). Returns `(decision, escalated_keys)`.
    fn governance_for(&self, resolved: &Resolved, keys: &[String]) -> (&'static str, Vec<String>) {
        let (decision, mut hits) = resolved.governance_decision(keys);
        let mut decision = by_rank(rank(decision));
        for k in keys.iter().filter(|k| k.starts_with("effect:")) {
            let d = self.cfg.governance.decide(k);
            if rank(d) > 0 && !hits.contains(k) {
                hits.push(k.clone());
            }
            decision = stricter(decision, d);
        }
        (decision, hits)
    }

    /// Whether a parked thread may resume on its own: the live config has no governance-floor
    /// violation, its autonomy is still within the floor, and governance still lets its role
    /// run turns without a person. `Ok(Err(reason))` names what changed (plain words).
    pub(crate) fn resume_allowed(
        &self,
        thread_id: &str,
    ) -> Result<std::result::Result<(), &'static str>> {
        let row = self.read(|c| crate::tree::load_thread(c, thread_id))?;
        let Ok(resolved) = self.resolve_for(row.repo_path.as_deref()) else {
            return Ok(Err("the project's settings changed and need fixing first"));
        };
        // The rules of every other repository it works under apply too; the stricter wins.
        let Ok(targets) = self.repo_rules(&row.project_id, &rules_repos_of(&row)) else {
            return Ok(Err(
                "the repository it works in changed and needs a look first",
            ));
        };
        if !same_role_everywhere(&resolved, &targets, &row.role_id) {
            return Ok(Err(
                "the project and the repository it works in define its role differently",
            ));
        }
        let mut keys = vec!["effect:model.turn.run".to_owned()];
        if row.parent_thread_id.is_some() {
            keys.push(format!("agent-action:delegate.{}", row.role_id));
        }
        for rules in std::iter::once(&resolved).chain(&targets) {
            if row.autonomy_level < rules.min_autonomy() {
                return Ok(Err("its automation level is now below the allowed minimum"));
            }
            if row.autonomy_level > rules.max_autonomy() {
                return Ok(Err("its automation level is now above the allowed maximum"));
            }
            match self.governance_for(rules, &keys).0 {
                "denied" => return Ok(Err("the rules no longer allow this work")),
                "human" => return Ok(Err("the rules now need your OK before this work continues")),
                _ => {}
            }
        }
        Ok(Ok(()))
    }

    /// The configs of the repositories whose rules apply on top of the project's, read from
    /// the project's list. A repository no longer in the list, or whose stored folder is no
    /// longer a Git checkout inside the project folder (gone, or swapped for a link that leads
    /// elsewhere), is refused: its rules are never replaced by the defaults.
    pub(crate) fn repo_rules(
        &self,
        project_id: &str,
        repo_ids: &[String],
    ) -> Result<Vec<Resolved>> {
        self.read(|c| self.repo_rules_conn(c, project_id, repo_ids))
    }

    /// [`Self::repo_rules`] on an open connection.
    pub(crate) fn repo_rules_conn(
        &self,
        conn: &rusqlite::Connection,
        project_id: &str,
        repo_ids: &[String],
    ) -> Result<Vec<Resolved>> {
        self.repo_folders_conn(conn, project_id, repo_ids)?
            .iter()
            .map(|live| self.resolve_for_conn(conn, Some(&live.to_string_lossy())))
            .collect()
    }

    /// The live folders of `repo_ids`, checked as [`Self::repo_rules`] says.
    pub(crate) fn repo_folders_conn(
        &self,
        conn: &rusqlite::Connection,
        project_id: &str,
        repo_ids: &[String],
    ) -> Result<Vec<std::path::PathBuf>> {
        repo_ids
            .iter()
            .map(|id| {
                let refuse = |why: &str| ThreadsError::conflict(codes::SCOPE, why.to_owned());
                let (folder, root) = crate::project_repos::recorded_repo(conn, project_id, id)?
                    .ok_or_else(|| refuse("the repository is no longer in the project's list"))?;
                crate::project_repos::live_path(&folder, &root).ok_or_else(|| {
                    refuse("the repository's folder is no longer a checkout inside the project")
                })
            })
            .collect()
    }

    /// [`Self::admit_child`] under the project's rules and every other repository's
    /// (`targets`): each must admit the child, with the same role defined the same way. A
    /// repository can only lower the child's autonomy (its maximum caps it) or raise the floor
    /// it must reach.
    fn admit_under_all(
        &self,
        resolved: &Resolved,
        targets: &[Resolved],
        parent: &ThreadRow,
        role_raw: &str,
        autonomy: Option<u8>,
    ) -> Result<(String, u8)> {
        // A child asked for above a repository's maximum is refused; one that takes its
        // parent's level gets the lower of it and that maximum.
        let cap = targets.iter().map(Resolved::max_autonomy).min();
        let floor = std::iter::once(resolved)
            .chain(targets)
            .map(Resolved::min_autonomy)
            .max()
            .unwrap_or(0);
        let autonomy = match (autonomy, cap) {
            (Some(asked), Some(cap)) if asked > cap => {
                return Err(ThreadsError::invalid_coded(
                    codes::AUTONOMY_FLOOR,
                    format!("child autonomy must be at most {cap} in the repository it works in"),
                ));
            }
            (Some(asked), _) => asked,
            // The repository's maximum is what holds the child below the floor: say so.
            (None, Some(cap)) if cap < parent.autonomy_level && cap < floor => {
                return Err(ThreadsError::invalid_coded(
                    codes::AUTONOMY_FLOOR,
                    format!(
                        "the repository it works in allows autonomy at most {cap}, below the floor of {floor}"
                    ),
                ));
            }
            (None, cap) => cap.map_or(parent.autonomy_level, |cap| parent.autonomy_level.min(cap)),
        };
        let (role, autonomy) = self.admit_child(resolved, parent, role_raw, Some(autonomy))?;
        for there in targets {
            let (role_there, _) = self.admit_child(there, parent, role_raw, Some(autonomy))?;
            if role_there != role
                || !same_role_everywhere(resolved, std::slice::from_ref(there), &role)
            {
                return Err(ThreadsError::conflict(
                    codes::SCOPE,
                    format!(
                        "the project and the repository it works in define the role `{}` differently",
                        clip(role_raw, 64)
                    ),
                ));
            }
        }
        Ok((role, autonomy))
    }

    /// [`Self::admit_governance`] under the project's rules and every other repository's: each
    /// must allow it; the strictest decision is kept.
    fn admit_governance_under_all(
        &self,
        resolved: &Resolved,
        targets: &[Resolved],
        keys: &[String],
        confirmed: bool,
    ) -> Result<Value> {
        let mut kept = self.admit_governance(resolved, keys, confirmed)?;
        for there in targets {
            let there = self.admit_governance(there, keys, confirmed)?;
            let (a, b) = (
                kept["decision"].as_str().unwrap_or("denied"),
                there["decision"].as_str().unwrap_or("denied"),
            );
            if rank(b) > rank(a) {
                kept = there;
            }
        }
        Ok(kept)
    }

    fn admit_governance(
        &self,
        resolved: &Resolved,
        keys: &[String],
        confirmed: bool,
    ) -> Result<Value> {
        let (decision, hits) = self.governance_for(resolved, keys);
        match decision {
            "denied" => Err(ThreadsError::conflict(
                codes::GOV_DENIED,
                "governance denies this delegation",
            )
            .with_detail(json!({"action_keys": hits}))),
            "human" if !confirmed => Err(ThreadsError::conflict(
                codes::GOV_CONFIRM,
                "this delegation needs human confirmation (resend with confirmed: true)",
            )
            .with_detail(json!({"action_keys": hits}))),
            _ => Ok(
                json!({"decision": decision, "confirmed": decision == "human", "action_keys": keys}),
            ),
        }
    }

    /// Shared child admission: parent liveness, depth, role, concurrency and autonomy.
    fn admit_child(
        &self,
        resolved: &Resolved,
        parent: &ThreadRow,
        role_raw: &str,
        autonomy: Option<u8>,
    ) -> Result<(String, u8)> {
        guard_live(parent)?;
        let depth = parent.depth + 1;
        if depth > resolved.max_depth() {
            return Err(ThreadsError::conflict(
                codes::DEPTH,
                format!(
                    "delegation depth {depth} exceeds the configured maximum of {}",
                    resolved.max_depth()
                ),
            ));
        }
        let role = resolved.role_id(role_raw).ok_or_else(|| {
            ThreadsError::invalid(format!(
                "role `{}` is not defined in the catalog",
                clip(role_raw, 64)
            ))
        })?;
        let max = resolved
            .role(&role)
            .and_then(|r| r["max_concurrent_instances"].as_i64())
            .unwrap_or(3);
        let active: i64 = self.read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM threads WHERE root_thread_id = ?1 AND role_id = ?2
                   AND work_state NOT IN ('completed', 'failed', 'cancelled')",
                params![parent.root_thread_id, role],
                |r| r.get(0),
            )?)
        })?;
        if active >= max {
            return Err(ThreadsError::conflict(
                codes::CONCURRENCY,
                format!("role `{role}` already has {active} active instances (limit {max})"),
            ));
        }
        let autonomy = autonomy.unwrap_or(parent.autonomy_level);
        if autonomy < resolved.min_autonomy() || autonomy > parent.autonomy_level {
            return Err(ThreadsError::invalid_coded(
                codes::AUTONOMY_FLOOR,
                format!(
                    "child autonomy must be {}-{} (the governance floor up to the parent's level)",
                    resolved.min_autonomy(),
                    parent.autonomy_level
                ),
            ));
        }
        Ok((role, autonomy))
    }

    // -------------------------------------------------------------- delegate

    pub(crate) fn thread_delegate(&self, raw: Value, _principal: &str) -> Result<Value> {
        let normalized = raw.clone();
        let p: DelegateParams = parse(raw)?;
        if p.runner
            .as_deref()
            .is_some_and(|r| !r.eq_ignore_ascii_case("local"))
        {
            return Err(ThreadsError::conflict(
                codes::CI_DISPATCH,
                "agent turns launch locally through tammad (ADR-D7); CI runners only validate pushed PRs",
            ));
        }
        if let Some(cid) = &p.command_id {
            if let (_, Some(prev)) =
                self.read(|c| receipt_lookup(c, "thread.delegate", cid, &normalized))?
            {
                return Ok(prev);
            }
        }
        let task = p.task.trim().to_owned();
        if task.is_empty() || task.len() > 32 * 1024 {
            return Err(ThreadsError::invalid("task must be 1-32768 bytes"));
        }
        let parent = self.read(|c| load_thread(c, &p.parent_thread_id))?;
        if p.project_id
            .as_ref()
            .is_some_and(|x| *x != parent.project_id)
        {
            return Err(ThreadsError::conflict(
                codes::SCOPE,
                "a child stays in its parent's project",
            ));
        }
        // The worktree flow says which repositories a child may work in.
        let other_repo = match &p.repo_path {
            Some(r) => self.child_repo(&parent, r)?,
            None => None,
        };
        let other_folder = other_repo
            .as_ref()
            .map(|(_, f)| f.to_string_lossy().into_owned());
        let resolved = self.resolve_for(parent.repo_path.as_deref())?;
        // A child in another repository, or under a parent that works in one, must also be
        // admitted by every such repository's own rules: they can only tighten the project's.
        // A child of a thread in one repository that works in another is under both.
        let rules_repo_ids = with_repo(
            rules_repos_of(&parent),
            other_repo.as_ref().map(|(id, _)| id.as_str()),
        );
        let targets = self.repo_rules(&parent.project_id, &rules_repo_ids)?;
        let (role, autonomy) =
            self.admit_under_all(&resolved, &targets, &parent, &p.role, p.autonomy)?;
        parent_checkout_ready(&parent)?;
        // Thread turns carry no tool restriction, so a role marked read-only can still write:
        // with no explicit choice every child gets its own checkout (only `scratch`, no folder
        // at all, is kept from the role). Nothing shares the project's orch worktree.
        let role_mode = resolved
            .role(&role)
            .and_then(|r| r["default_workspace_mode"].as_str());
        let isolation = match (p.isolation.as_deref(), role_mode) {
            (Some("shared"), _) if parent.workspace_mode == "orch" => "worktree".to_owned(),
            (Some(explicit), _) => explicit.to_owned(),
            (None, Some("scratch")) => "scratch".to_owned(),
            (None, _) => "worktree".to_owned(),
        };
        if !matches!(isolation.as_str(), "worktree" | "shared" | "scratch") {
            return Err(ThreadsError::invalid(
                "isolation must be worktree, shared or scratch",
            ));
        }
        // A parent without a repository cannot share or check one out.
        let isolation = if parent.repo_path.is_none() && isolation != "scratch" {
            if p.isolation.is_some() {
                return Err(ThreadsError::conflict(
                    codes::WORKSPACE,
                    "the parent thread has no repository",
                ));
            }
            "scratch".to_owned()
        } else {
            isolation
        };
        // A floor a flow can only tighten: a child in another repository has its own checkout
        // (sharing its parent's would put it in the wrong repository, and without one it would
        // carry a repository it never works in).
        if other_repo.is_some() && isolation != "worktree" {
            return Err(ThreadsError::conflict(
                codes::WORKSPACE,
                "a child in another repository of the project works in its own checkout",
            ));
        }
        // A child that cannot have its checkout is refused, never sent to the project folder.
        if isolation == "worktree" {
            let from = match &other_folder {
                Some(folder) => Some(folder.clone()),
                None => parent.worktree_path.clone().or(parent.repo_path.clone()),
            };
            if let Some(why) = from.as_deref().and_then(|r| self.checkout_blocker(r)) {
                return Err(ThreadsError::conflict(codes::WORKSPACE, why));
            }
        }
        let mut keys = vec![
            "effect:model.turn.run".to_owned(),
            format!("agent-action:delegate.{role}"),
        ];
        if isolation == "worktree" {
            keys.push("effect:worktree.create".into());
        }
        let mut admission = self.admit_governance_under_all(
            &resolved,
            &targets,
            &keys,
            p.confirmed.unwrap_or(false),
        )?;
        // A child whose kind of work nobody ranked never starts: the caller hears it now, after
        // governance has had its say.
        let routing_role = routing_role_of(&resolved, &role);
        let effective_role = tamma_providers::roles::recorded_role(Some(&routing_role));
        self.cfg
            .providers
            .ready(&routing_role, &parent.project_id)?;
        let id = Uuid::now_v7().to_string();
        // An account or model named by an older caller no longer pins the child: the role's
        // ranking decides (and falls back down it).
        let ignored_pin = p.target_instance_id.is_some() || p.target_model.is_some();
        if ignored_pin {
            admission["provider"] = json!({"ignored_pin": true});
        }
        let fork = match &p.fork_from {
            Some(src) => Some(self.fork_point(&parent, src)?),
            None => None,
        };
        let title = p
            .title
            .as_deref()
            .map(|t| clip(t, 200))
            .unwrap_or_else(|| clip(&format!("{role}: {task}"), 120));
        let spec = ChildSpec {
            id: id.clone(),
            role: role.clone(),
            effective_role,
            title,
            task: task.clone(),
            workspace_mode: isolation.clone(),
            autonomy,
            requires_approval: p.requires_approval.unwrap_or(false),
            one_shot: p.one_shot.unwrap_or(true),
            target_instance_id: None,
            provider_instance_id: None,
            model_id: None,
            panel_id: None,
            family: None,
            fork_of: fork.as_ref().map(|f| f.0.clone()),
            fork_point: fork.as_ref().map(|f| f.1),
            base_ref: match p.base_ref.clone() {
                Some(asked) => Some(asked),
                None => self.flow_base_ref(isolation == "worktree"),
            },
            checkout_repo_id: other_repo.map(|(id, _)| id),
            rules_repo_ids,
            brief: crate::tree::with_supplied_context(task, p.context),
        };
        let child = self.tx(|tx| {
            let mut parent = load_thread(tx, &p.parent_thread_id)?;
            guard_live(&parent)?;
            let child = insert_child(tx, &mut parent, &spec, &admission)?;
            if let Some((src, point, payload)) = &fork {
                record_fork(tx, &child, src, *point, payload)?;
            }
            if let Some(cid) = &p.command_id {
                let (d, prev) = receipt_lookup(tx, "thread.delegate", cid, &normalized)?;
                if prev.is_none() {
                    receipt_store(
                        tx,
                        "thread.delegate",
                        cid,
                        &d,
                        &json!({"thread": child.view(), "replayed": true}),
                    )?;
                }
            }
            Ok(child)
        })?;
        // Side effects only after the tree transition committed.
        if child.workspace_mode == "worktree" {
            self.checkout(&child.thread_id);
        }
        if p.mode.as_deref() == Some("wait") {
            self.drive(&child.thread_id)?;
        } else {
            self.kick(&child.thread_id);
        }
        let view = self.read(|c| load_thread(c, &child.thread_id))?.view();
        let mut out = json!({"thread": view, "admission": admission, "launch": "local"});
        if ignored_pin {
            out["ignored_pin"] = json!(true);
            if let Some(notice) = pin_notice_once() {
                out["notice"] = json!(notice);
            }
        }
        Ok(out)
    }

    /// The pinned fork point of `src` (same tree only) plus the context that seeds the fork.
    fn fork_point(&self, parent: &ThreadRow, src: &str) -> Result<(String, i64, Value)> {
        self.read(|c| {
            let source = load_thread(c, src)?;
            if source.root_thread_id != parent.root_thread_id {
                return Err(ThreadsError::conflict(codes::SCOPE, "a fork stays inside its thread tree"));
            }
            let point: i64 = c.query_row(
                "SELECT COALESCE(MAX(ordinal), 0) FROM thread_attempts WHERE thread_id = ?1 AND state = 'completed'",
                [src],
                |r| r.get(0),
            )?;
            let docs = crate::tree::documents_of(c, src)?;
            Ok((
                source.thread_id.clone(),
                point,
                json!({"summary": source.summary, "documents": docs, "role": source.role_id}),
            ))
        })
    }

    /// The other repository of the project a child asks to work in, as `(repo_id, folder)`, or
    /// `None` for its parent's. The worktree flow decides (`child_repos`); a repository the
    /// project did not record, or one no longer inside the project folder, is refused.
    fn child_repo(
        &self,
        parent: &ThreadRow,
        asked: &str,
    ) -> Result<Option<(String, std::path::PathBuf)>> {
        let refuse = || {
            ThreadsError::conflict(
                codes::SCOPE,
                "a child works in its parent's repository or another repository the project recorded",
            )
        };
        let asked = crate::service::canonical_dir(asked, "repo_path")?;
        let Some(parent_repo) = parent.repo_path.as_deref() else {
            return Err(refuse());
        };
        if Some(asked.as_path()) == tamma_core::paths::canonicalize(parent_repo).ok().as_deref() {
            return Ok(None);
        }
        if !self.children_may_leave_home() {
            return Err(refuse());
        }
        let (_, live) = self
            .read(|c| crate::project_repos::live_repos(c, &parent.project_id))
            .map_err(|_| refuse())?;
        let found = live
            .into_iter()
            .find(|(_, f)| *f == asked)
            .ok_or_else(refuse)?;
        Ok(Some(found))
    }

    /// Whether a child may work in another repository of the project: only when the host handed
    /// threads a worktree flow that says so.
    fn children_may_leave_home(&self) -> bool {
        self.cfg.worktree_flow.as_ref().is_some_and(|plan| {
            plan.status.child_repos == tamma_workflows::worktree_flow::ChildRepos::Project
        })
    }

    /// The base a new checkout starts from when the caller names none: the worktree flow's
    /// (`worktree.create`'s `base_ref`), or `HEAD` without one. `None` when the child has no
    /// checkout.
    fn flow_base_ref(&self, checkout: bool) -> Option<String> {
        checkout.then(|| match &self.cfg.worktree_flow {
            Some(plan) => plan.create.base_ref.clone(),
            None => "HEAD".to_owned(),
        })
    }

    /// Why no managed worktree can be made from `path`, or `None` when one can.
    pub(crate) fn checkout_blocker(&self, path: &str) -> Option<&'static str> {
        let path = std::path::Path::new(path);
        let Some(ws) = &self.cfg.workspace else {
            return Some("Git isn't installed on this computer, so Tamma can't give this work its own copy of the project (a worktree).");
        };
        let in_git = ws
            .git()
            .cmd(path)
            .args(["rev-parse", "--is-inside-work-tree"])
            .run_allow_fail()
            .is_ok_and(|o| o.success() && o.text() == "true");
        if !in_git {
            return Some("This project's folder has no Git, so Tamma can't give this work its own copy of the project (a worktree).");
        }
        if ws.git().resolve_commit(path, "HEAD").is_err() {
            return Some("the repository has no commit yet: make a first commit, then try again");
        }
        None
    }

    /// Whether `path` is a project folder without Git. Its threads work in the folder itself,
    /// as with the local thread mode, since no worktree can be made; Tamma never makes a
    /// repository there.
    pub(crate) fn without_git(&self, path: &str) -> bool {
        let path = std::path::Path::new(path);
        match &self.cfg.workspace {
            Some(ws) => !ws
                .git()
                .cmd(path)
                .args(["rev-parse", "--is-inside-work-tree"])
                .run_allow_fail()
                .is_ok_and(|o| o.success() && o.text() == "true"),
            None => !path.join(".git").exists(),
        }
    }

    /// Creates (or re-attempts) a thread's managed worktree after its row committed.
    pub(crate) fn checkout(&self, thread_id: &str) {
        let Some(ws) = self.cfg.workspace.clone() else {
            return;
        };
        let Ok(row) = self.read(|c| load_thread(c, thread_id)) else {
            return;
        };
        if row.workspace_state != "pending" || row.cancel_fenced {
            return;
        }
        // A crash before the side effect (tests): the restart's reconcile makes the checkout.
        if self.faults().hit("checkout.before") {
            return;
        }
        // With a worktree flow from the host, the checkout comes from it.
        let plan = self.cfg.worktree_flow.as_ref();
        // A root thread checks out the project folder; a child, the checkout its parent works
        // in, or another repository of the project the worktree flow let it work in. That one's
        // folder is read from the project's list and checked again here, at use, and the flow
        // must still let a child work there.
        let source = match row.options["checkout_repo_id"].as_str() {
            Some(_) if !self.children_may_leave_home() => {
                Err(tamma_git::GitError::Conflict(format!(
                    "{}: no worktree flow lets a child work outside its parent's repository",
                    codes::SCOPE
                )))
            }
            Some(id) => self
                .read(|c| crate::project_repos::recorded_repo(c, &row.project_id, id))
                .ok()
                .flatten()
                .map(|(folder, root)| (folder, Some(root)))
                .ok_or_else(|| {
                    tamma_git::GitError::Conflict(
                        "the repository is no longer in the project's list".into(),
                    )
                }),
            None => {
                let from = match &row.parent_thread_id {
                    None => row.repo_path.clone(),
                    Some(p) => self
                        .read(|c| load_thread(c, p))
                        .ok()
                        .and_then(|p| p.worktree_path.or(p.repo_path)),
                };
                let Some(from) = from else {
                    return;
                };
                Ok((from, None))
            }
        };
        let origin = || starts_from_origin(&row);
        let mut repo = None;
        let mut local_branch = None;
        let branch_of = |folder: &std::path::Path| {
            ws.git()
                .cmd(folder)
                .args(["symbolic-ref", "-q", "HEAD"])
                .run()
                .ok()
                .map(|o| o.text())
        };
        let prepared = match (plan, source) {
            (_, Err(e)) => Err(e),
            // No flow: the parent's (or the project's) repository, checked out as always.
            (None, Ok((source, _))) => {
                let folder = std::path::Path::new(&source);
                // An earlier attempt may have created it before a crash: adopt the registered
                // record.
                let existing = ws
                    .list(Some(folder))
                    .ok()
                    .and_then(|l| l.into_iter().find(|w| w.workflow_id == row.thread_id));
                local_branch = branch_of(folder);
                // The setup command comes from the project folder's config, whatever the base
                // checkout.
                let setup_root = row.repo_path.clone().unwrap_or_else(|| source.clone());
                let made = match existing {
                    Some(rec) => Ok(rec),
                    None => ws.create_with_setup_root(
                        &tamma_git::CreateRequest {
                            repo_path: folder.to_owned(),
                            workflow_id: row.thread_id.clone(),
                            base_ref: row.base_ref.clone().unwrap_or_else(|| "HEAD".into()),
                            mode: tamma_git::CheckoutMode::Branch,
                            start_from_origin: origin(),
                        },
                        std::path::Path::new(&setup_root),
                    ),
                };
                repo = Some(source);
                made.map(|record| (record, None))
            }
            (Some(plan), Ok((source, recorded_under))) => {
                // The setup command comes from the repository checked out: another repository
                // of the project, or the project folder's config whatever the base checkout.
                let setup_root = match recorded_under {
                    Some(_) => source.clone(),
                    None => row.repo_path.clone().unwrap_or_else(|| source.clone()),
                };
                let checkout = tamma_workflows::worktree_flow::Checkout {
                    trigger: tamma_workflows::worktree_flow::THREAD_CHECKOUT,
                    owner: &row.thread_id,
                    source: std::path::Path::new(&source),
                    recorded_under: recorded_under.as_deref(),
                    project_folder: Some(std::path::Path::new(&setup_root)),
                    base_ref: row.base_ref.as_deref(),
                    origin_setting: &origin,
                    revision: None,
                };
                // The check comes before any Git read of the folder.
                plan.check(&checkout).and_then(|checked| {
                    local_branch = branch_of(checked.source());
                    repo = Some(checked.source().to_string_lossy().into_owned());
                    self.faults().pass("checkout.after_recheck");
                    plan.prepare_checked(&ws, &checkout, &checked)
                        .map(|made| (made.record, Some((plan, made.reused))))
                })
            }
        };
        let _ = self.tx(|tx| {
            let mut row = load_thread(tx, thread_id)?;
            match &prepared {
                Ok((rec, by_flow)) => {
                    let target_branch = if rec.started_from_origin {
                        rec.resolved_base_ref.clone()
                    } else {
                        local_branch.clone()
                    };
                    let path = rec.worktree_path.to_string_lossy().into_owned();
                    tx.execute(
                        "UPDATE threads SET workspace_state = 'ready', worktree_id = ?2, worktree_path = ?3, branch = ?4, options=json_set(options,'$.target_branch',?6), updated_at = ?5 WHERE thread_id = ?1",
                        params![row.thread_id, rec.worktree_id, path, rec.branch, now(),target_branch],
                    )?;
                    let mut payload = json!({
                        "threadId": row.thread_id,
                        "workspaceMode": "worktree",
                        "worktreeId": rec.worktree_id,
                        "branch": rec.branch,
                        "baseOid": rec.resolved_base_oid,
                        "pathLabel": crate::service::path_label(&rec.worktree_path),
                    });
                    if let Some((plan, reused)) = by_flow {
                        payload["flowId"] = json!(plan.flow);
                        payload["flowVersion"] = json!(plan.version.to_string());
                        payload["reused"] = json!(reused);
                    }
                    ev("THREAD.WORKSPACE.READY", payload)
                        .tag("threadId", &row.thread_id)
                        .tag("projectId", &row.project_id)
                        .emit(tx)?;
                }
                Err(e) => {
                    tx.execute(
                        "UPDATE threads SET workspace_state = 'failed' WHERE thread_id = ?1",
                        [&row.thread_id],
                    )?;
                    fail(
                        tx,
                        &mut row,
                        &format!("worktree checkout failed: {e}"),
                        crate::failure::FailureCode::WorkspaceUnavailable,
                    )?;
                }
            }
            Ok(())
        });
        if let (Ok((rec, _)), Some(repo)) = (&prepared, &repo) {
            self.record_hook_baseline(
                thread_id,
                &rec.worktree_path,
                Some(std::path::Path::new(repo)),
            );
        }
    }

    /// Restart: retries checkouts whose intent committed but whose side effect never settled.
    pub(crate) fn reconcile_pending_checkouts(&self) -> Result<usize> {
        let pending: Vec<String> = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT thread_id FROM threads WHERE workspace_mode = 'worktree' AND workspace_state = 'pending'
                   AND cancel_fenced = 0 ORDER BY created_at",
            )?;
            let rows = stmt
                .query_map([], |r| r.get(0))?
                .collect::<std::result::Result<Vec<String>, _>>()?;
            Ok(rows)
        })?;
        for t in &pending {
            self.checkout(t);
        }
        // A project thread whose orch worktree was never attached (a crash, or Git failed) is
        // marked failed; it is attached again on its next use.
        self.tx(|tx| {
            tx.execute(
                "UPDATE threads SET workspace_state = 'failed' WHERE workspace_mode = 'orch' AND worktree_path IS NULL AND workspace_state != 'failed'",
                [],
            )?;
            Ok(())
        })?;
        Ok(pending.len())
    }

    // -------------------------------------------------------------- panel

    pub(crate) fn thread_panel(&self, raw: Value, _principal: &str) -> Result<Value> {
        let normalized = raw.clone();
        let p: PanelParams = parse(raw)?;
        if let Some(cid) = &p.command_id {
            if let (_, Some(prev)) =
                self.read(|c| receipt_lookup(c, "thread.panel", cid, &normalized))?
            {
                return Ok(prev);
            }
        }
        let subject = p.subject.trim().to_owned();
        if subject.is_empty() || subject.len() > 4096 {
            return Err(ThreadsError::invalid("subject must be 1-4096 bytes"));
        }
        let parent = self.read(|c| load_thread(c, &p.parent_thread_id))?;
        let resolved = self.resolve_for(parent.repo_path.as_deref())?;
        let rules_repo_ids = rules_repos_of(&parent);
        let targets = self.repo_rules(&parent.project_id, &rules_repo_ids)?;
        // Every rule set's panel bounds apply: the narrowest range wins.
        let (mut min, mut max, mut distinct) = (0, u64::MAX, false);
        for rules in std::iter::once(&resolved).chain(&targets) {
            let gov = &rules.value["governance"]["panel"];
            min = min.max(gov["min_members"].as_u64().unwrap_or(2));
            max = max.min(gov["max_members"].as_u64().unwrap_or(3));
            distinct |= gov["require_distinct_families"] != json!(false);
        }
        let want = u64::from(p.members.unwrap_or(u8::try_from(min).unwrap_or(u8::MAX)));
        if want < min || want > max {
            return Err(ThreadsError::invalid(format!(
                "a review panel has {min}-{max} members"
            )));
        }
        let (role, autonomy) = self.admit_under_all(
            &resolved,
            &targets,
            &parent,
            p.role.as_deref().unwrap_or("reviewer"),
            None,
        )?;
        // Members share the parent's own managed worktree. When the parent works in the
        // project folder or the project's orch worktree, each member gets its own checkout
        // (their turns can write); when none can be made, the panel is refused.
        parent_checkout_ready(&parent)?;
        let member_mode = match (&parent.repo_path, parent.workspace_mode.as_str()) {
            (None, _) => "scratch",
            (Some(_), mode) if mode != "orch" && parent.worktree_path.is_some() => "shared",
            (Some(repo), _) => {
                let base = parent.worktree_path.as_deref().unwrap_or(repo);
                if let Some(why) = self.checkout_blocker(base) {
                    return Err(ThreadsError::conflict(codes::WORKSPACE, why));
                }
                "worktree"
            }
        };
        let mut keys = vec![
            "effect:model.turn.run".to_owned(),
            format!("agent-action:delegate.{role}"),
        ];
        if member_mode == "worktree" {
            keys.push("effect:worktree.create".into());
        }
        let admission = self.admit_governance_under_all(
            &resolved,
            &targets,
            &keys,
            p.confirmed.unwrap_or(false),
        )?;
        let routing_role = resolved
            .role(&role)
            .and_then(|r| r["routing_role"].as_str().map(str::to_owned))
            .unwrap_or_else(|| role.clone());

        // Members come from the role's ranking, in order, one per model family. Each member's
        // turn starts at its entry and falls back down the same ranking (never a pin).
        let ranking = self
            .cfg
            .providers
            .ranking(&routing_role, &parent.project_id)?;
        if ranking.is_empty() {
            return Err(needs_ranking(&routing_role, &parent.project_id));
        }
        let inventory = self.cfg.providers.inventory()?;
        let mut members: Vec<(String, String, String, String)> = Vec::new(); // (thread, family, instance, model)
        let mut families = BTreeSet::new();
        let mut rejected = Vec::new();
        for (instance, model) in &ranking {
            if u64::try_from(members.len()).unwrap_or(u64::MAX) >= want {
                break;
            }
            let Some(acct) = inventory.iter().find(|a| {
                a["instance_id"]
                    .as_str()
                    .is_some_and(|id| id.eq_ignore_ascii_case(instance))
            }) else {
                rejected.push(
                    json!({"instance_id": instance, "model": model, "code": "unknown_account"}),
                );
                continue;
            };
            if acct["enabled"] == json!(false)
                || matches!(acct["status"].as_str(), Some("exhausted" | "cooldown"))
            {
                rejected
                    .push(json!({"instance_id": instance, "model": model, "code": "unavailable"}));
                continue;
            }
            let fam = model_family(model, acct["vendor"].as_str());
            if distinct && families.contains(&fam) {
                continue;
            }
            families.insert(fam.clone());
            members.push((
                Uuid::now_v7().to_string(),
                fam,
                instance.clone(),
                model.clone(),
            ));
        }
        if u64::try_from(members.len()).unwrap_or(0) < want {
            return Err(ThreadsError::conflict(
                codes::PANEL_INDEPENDENCE,
                format!(
                    "only {} independent model families are admissible for `{role}`; the panel needs {want}",
                    members.len()
                ),
            )
            .with_detail(json!({"families": families, "rejected": rejected})));
        }
        let revision = p
            .revision
            .as_deref()
            .map(|r| clip(r, 120))
            .unwrap_or_else(|| "current".into());
        let rubric_tpl = resolved.value["prompts"]["review/rubric"]["body"]
            .as_str()
            .unwrap_or("Review {{subject}}");
        let brief = config::render(
            rubric_tpl,
            &Map::from_iter([
                ("subject".to_owned(), json!(subject)),
                ("revision".to_owned(), json!(revision)),
            ]),
        )
        .unwrap_or_else(|_| format!("Review {subject}"));
        let panel_id = Uuid::now_v7().to_string();
        let subject_digest = config::sha256_hex(subject.as_bytes());
        let rubric_digest = config::sha256_hex(rubric_tpl.as_bytes());
        let policy = json!({"members": want, "require_distinct_families": distinct, "role": role, "revision": revision});
        let base_ref = self.flow_base_ref(member_mode == "worktree");
        let out = self.tx(|tx| {
            let mut parent = load_thread(tx, &p.parent_thread_id)?;
            guard_live(&parent)?;
            tx.execute(
                "INSERT INTO panels (panel_id, parent_thread_id, subject, subject_digest, rubric_digest, policy, state, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'running', ?7)",
                params![panel_id, parent.thread_id, clip(&subject, 4096), subject_digest, rubric_digest, policy.to_string(), now()],
            )?;
            let effective_role = effective_role_of(&resolved, &role);
            let mut views = Vec::new();
            for (thread, fam, instance, model) in &members {
                let spec = ChildSpec {
                    id: thread.clone(),
                    role: role.clone(),
                    effective_role: effective_role.clone(),
                    title: clip(&format!("review ({fam}): {subject}"), 120),
                    task: clip(&subject, 4096),
                    workspace_mode: member_mode.into(),
                    autonomy,
                    requires_approval: false,
                    one_shot: true,
                    target_instance_id: None,
                    provider_instance_id: Some(instance.clone()),
                    model_id: Some(model.clone()),
                    panel_id: Some(panel_id.clone()),
                    family: Some(fam.clone()),
                    fork_of: None,
                    fork_point: None,
                    base_ref: base_ref.clone(),
                    checkout_repo_id: None,
                    rules_repo_ids: rules_repo_ids.clone(),
                    brief: brief.clone(),
                };
                let child = insert_child(tx, &mut parent, &spec, &admission)?;
                tx.execute(
                    "INSERT INTO panel_members (panel_id, thread_id, family, provider_instance_id, model_id, state) VALUES (?1, ?2, ?3, ?4, ?5, 'running')",
                    params![panel_id, child.thread_id, fam, instance, model],
                )?;
                views.push(json!({"thread_id": child.thread_id, "family": fam, "provider_instance_id": instance, "model_id": model}));
            }
            ev(
                "PANEL.REVIEW.CREATED",
                json!({
                    "panelId": panel_id,
                    "parentThreadId": parent.thread_id,
                    "subjectDigest": subject_digest,
                    "rubricDigest": rubric_digest,
                    "members": members.iter().map(|(t, f, i, m)| json!({"threadId": t, "family": f, "providerInstanceId": i, "model": m})).collect::<Vec<_>>(),
                    "launch": "local",
                }),
            )
            .tag("panelId", &panel_id)
            .tag("threadId", &parent.thread_id)
            .tag("projectId", &parent.project_id)
            .emit(tx)?;
            let response = json!({"panel_id": panel_id, "members": views, "families": families, "admission": admission, "launch": "local"});
            if let Some(cid) = &p.command_id {
                let (d, prev) = receipt_lookup(tx, "thread.panel", cid, &normalized)?;
                if prev.is_none() {
                    receipt_store(tx, "thread.panel", cid, &d, &response)?;
                }
            }
            Ok(response)
        })?;
        for (thread, ..) in &members {
            if member_mode == "worktree" {
                self.checkout(thread);
            }
            if p.mode.as_deref() == Some("wait") {
                self.drive(thread)?;
            } else {
                self.kick(thread);
            }
        }
        let mut out = out;
        out["panel"] = self.read(|c| panel_view(c, &panel_id))?;
        Ok(out)
    }

    // -------------------------------------------------------------- capabilities / switch

    pub(crate) fn thread_capabilities(&self, raw: Value) -> Result<Value> {
        let p: CapabilitiesParams = parse(raw)?;
        let repo = match &p.repo_path {
            Some(r) => Some(
                crate::service::canonical_dir(r, "repo_path")?
                    .to_string_lossy()
                    .into_owned(),
            ),
            None => None,
        };
        let resolved = self.resolve_for(repo.as_deref())?;
        let accounts = self.cfg.providers.inventory()?;
        let families: BTreeSet<String> = accounts
            .iter()
            .flat_map(|a| {
                let vendor = a["vendor"].as_str().map(str::to_owned);
                a["models"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(move |m| m.as_str().map(|m| model_family(m, vendor.as_deref())))
            })
            .collect();
        let roles: Vec<Value> = resolved.value["roles"]
            .as_object()
            .map(|m| {
                m.iter()
                    .filter(|(id, _)| {
                        p.role
                            .as_deref()
                            .is_none_or(|r| resolved.role_id(r).as_deref() == Some(id.as_str()))
                    })
                    .map(|(id, r)| {
                        json!({
                            "id": id,
                            "display_name": r["display_name"],
                            "provider_chain": r["provider_chain"],
                            "routing_role": r["routing_role"],
                            "default_workspace_mode": r["default_workspace_mode"],
                            "max_concurrent_instances": r["max_concurrent_instances"],
                            "produces_documents": r["produces_documents"],
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(json!({
            "launch": "local",
            "ci_agent_dispatch": false,
            "accounts": accounts,
            "families": families,
            "roles": roles,
            "max_depth": resolved.max_depth(),
            "panel": resolved.value["governance"]["panel"],
            "message_modes": ["auto", "queue", "steer", "restart"],
            "workspace_modes": ["worktree", "shared", "scratch"],
        }))
    }

    pub(crate) fn thread_switch_provider(&self, raw: Value) -> Result<Value> {
        let p: SwitchParams = parse(raw)?;
        let row = self.read(|c| load_thread(c, &p.thread_id))?;
        let role = self.switch_role(&row)?;
        self.apply_provider_switch(p.route_spec(row, role))
    }

    fn switch_role(&self, row: &ThreadRow) -> Result<String> {
        guard_live(row)?;
        let resolved = self.resolve_for(row.repo_path.as_deref())?;
        Ok(routing_role_of(&resolved, &row.role_id))
    }

    fn apply_provider_switch(&self, spec: SwitchRouteSpec) -> Result<Value> {
        let id = spec.workflow_id.clone();
        let (result, resume) = self.tx(|tx| {
            let row = load_thread(tx, &id)?;
            if row.project_id != spec.project_id
                || (spec.authorized_kind.is_some() && row.parent_thread_id.is_none())
            {
                return Err(ThreadsError::conflict(
                    codes::SCOPE,
                    "The thread's routing scope changed.",
                ));
            }
            guard_live(&row)?;
            let resolved = self.resolve_for_conn(tx, row.repo_path.as_deref())?;
            if routing_role_of(&resolved, &row.role_id) != spec.role {
                return Err(ThreadsError::conflict(codes::SCOPE, "The thread's routing role changed."));
            }
            let mut result = self.cfg.providers.switch_route(spec)?;
            let instance = result["selected"]["instance_id"]
                .as_str()
                .unwrap_or_default();
            let model = result["selected"]["model"]
                .as_str()
                .filter(|m| !m.is_empty());
            let working = row.work_state == "working" || result["scheduled_for_next_turn"] == true;
            let stalled = row.work_state == "idle"
                && row
                    .last_error
                    .as_deref()
                    .is_some_and(|e| e.starts_with("suspended: "));
            if !working {
                let mut options = row.options.clone();
                if let Some(options) = options.as_object_mut() {
                    options.remove(crate::tree::NEXT_TURN_START);
                }
                tx.execute(
                    "UPDATE threads SET provider_instance_id = ?2, model_id = ?3, options = ?4,
                       last_error = CASE WHEN ?5 THEN NULL ELSE last_error END,
                       last_error_code = CASE WHEN ?5 THEN NULL ELSE last_error_code END, updated_at = ?6
                     WHERE thread_id = ?1",
                    params![
                        row.thread_id,
                        instance,
                        model,
                        options.to_string(),
                        stalled,
                        now()
                    ],
                )?;
                if row.provider_instance_id.as_deref() != Some(instance)
                    || row.model_id.as_deref() != model
                {
                    self.provider_switched(
                        tx,
                        &row,
                        row.provider_instance_id.as_deref().unwrap_or("unassigned"),
                        instance,
                        None,
                        model,
                        "manual",
                        None,
                    )?;
                }
            }
            let provider = json!(instance);
            let model = json!(model);
            result["thread_id"] = json!(id);
            result["provider_instance_id"] = provider;
            result["model_id"] = model;
            result["previous"] = json!(row.provider_instance_id);
            result["scheduled_for_next_turn"] = json!(working);
            let resume = row.work_state == "idle" && (stalled || row.last_error.is_none())
                && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM thread_messages WHERE thread_id = ?1 AND state = 'queued')",
                    [&id], |r| r.get::<_, bool>(0),
                )?;
            Ok((result, resume))
        })?;
        if resume {
            self.resume_one(&id)?;
        }
        Ok(result)
    }
}

impl tamma_workflows::tools::ThreadSwitchSource for Threads {
    fn role(&self, project: &str, thread: &str) -> tamma_workflows::Result<String> {
        let row = self
            .read(|c| load_thread(c, thread))
            .map_err(thread_switch_error)?;
        if row.project_id != project || row.parent_thread_id.is_none() {
            return Err(tamma_workflows::WorkflowError::invalid(
                "Choose a sub-agent thread in the active project.",
            ));
        }
        self.switch_role(&row).map_err(thread_switch_error)
    }

    fn switch(&self, spec: SwitchRouteSpec) -> tamma_workflows::Result<Value> {
        self.apply_provider_switch(spec)
            .map_err(thread_switch_error)
    }
}

fn thread_switch_error(error: ThreadsError) -> tamma_workflows::WorkflowError {
    tamma_workflows::WorkflowError::new(error.code, error.message)
}

/// The notice for an ignored account pin, once per process.
fn pin_notice_once() -> Option<&'static str> {
    static SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if SHOWN.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    tracing::info!("a delegation named an account; it follows the role's ranking instead");
    Some("The account chosen for this work was not used. Work now follows each role's ranking in Settings → AI accounts → Roles.")
}

fn record_fork(
    tx: &Transaction<'_>,
    child: &ThreadRow,
    src: &str,
    point: i64,
    payload: &Value,
) -> Result<()> {
    let transfer_id = Uuid::now_v7().to_string();
    let body = json!({
        "transfer_id": transfer_id,
        "kind": "fork",
        "source_thread_id": src,
        "target_thread_id": child.thread_id,
        "source_point": point,
        "seed": payload,
    });
    tx.execute(
        "INSERT INTO thread_transfers (transfer_id, kind, receipt_key, source_thread_id, target_thread_id, source_point, payload, created_at)
         VALUES (?1, 'fork', ?2, ?3, ?4, ?5, ?6, ?7)",
        params![transfer_id, format!("fork:{src}:{}", child.thread_id), src, child.thread_id, point, body.to_string(), now()],
    )?;
    tx.execute(
        "INSERT INTO thread_context (thread_id, kind, source_thread_id, payload, created_at) VALUES (?1, 'merge_back', ?2, ?3, ?4)",
        params![child.thread_id, src, json!({"summary": payload["summary"], "documents": payload["documents"], "fork_point": point}).to_string(), now()],
    )?;
    ev(
        "THREAD.TRANSFER.COMMITTED",
        json!({"transferId": transfer_id, "kind": "fork", "sourceThreadId": src, "targetThreadId": child.thread_id, "sourcePoint": point}),
    )
    .tag("threadId", &child.thread_id)
    .tag("projectId", &child.project_id)
    .emit(tx)?;
    Ok(())
}

/// The panel's current state + members.
pub(crate) fn panel_view(c: &rusqlite::Connection, panel_id: &str) -> Result<Value> {
    let head: Option<(String, String, String, Option<String>)> = c
        .query_row(
            "SELECT parent_thread_id, state, policy, result FROM panels WHERE panel_id = ?1",
            [panel_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((parent, state, policy, result)) = head else {
        return Err(ThreadsError::not_found("panel does not exist"));
    };
    let mut stmt = c.prepare(
        "SELECT thread_id, family, provider_instance_id, model_id, state, verdict FROM panel_members WHERE panel_id = ?1 ORDER BY thread_id",
    )?;
    let members = stmt
        .query_map([panel_id], |r| {
            Ok(json!({
                "thread_id": r.get::<_, String>(0)?,
                "family": r.get::<_, String>(1)?,
                "provider_instance_id": r.get::<_, String>(2)?,
                "model_id": r.get::<_, String>(3)?,
                "state": r.get::<_, String>(4)?,
                "verdict": r.get::<_, Option<String>>(5)?,
            }))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(json!({
        "panel_id": panel_id,
        "parent_thread_id": parent,
        "state": state,
        "policy": serde_json::from_str::<Value>(&policy).unwrap_or(Value::Null),
        "result": result.and_then(|r| serde_json::from_str::<Value>(&r).ok()),
        "members": members,
    }))
}

/// A member moved to another account mid-review: record it, and if its family now collides
/// with another member's the panel can no longer claim independent consensus.
pub(crate) fn panel_member_family_changed(
    tx: &Transaction<'_>,
    panel_id: &str,
    row: &ThreadRow,
    family: &str,
) -> Result<()> {
    tx.execute(
        "UPDATE panel_members SET family = ?3, provider_instance_id = COALESCE(?4, provider_instance_id), model_id = COALESCE(?5, model_id) WHERE panel_id = ?1 AND thread_id = ?2",
        params![panel_id, row.thread_id, family, row.provider_instance_id, row.model_id],
    )?;
    let collisions: i64 = tx.query_row(
        "SELECT COUNT(*) FROM panel_members WHERE panel_id = ?1 AND thread_id != ?2 AND family = ?3",
        params![panel_id, row.thread_id, family],
        |r| r.get(0),
    )?;
    let state: String = tx.query_row(
        "SELECT state FROM panels WHERE panel_id = ?1",
        [panel_id],
        |r| r.get(0),
    )?;
    if collisions > 0 && state == "running" {
        tx.execute(
            "UPDATE panels SET state = 'undecidable' WHERE panel_id = ?1",
            [panel_id],
        )?;
        ev(
            "PANEL.INDEPENDENCE.LOST",
            json!({"panelId": panel_id, "threadId": row.thread_id, "family": family, "escalation": "human"}),
        )
        .tag("panelId", panel_id)
        .tag("threadId", &row.thread_id)
        .emit(tx)?;
        notify_parent(
            tx,
            row,
            "panel_escalated",
            json!({"panel_id": panel_id, "reason": "family_collision", "family": family}),
        )?;
    }
    Ok(())
}

/// A member settled; once every member has, aggregate the verdicts (never claiming consensus
/// across collapsed families or missing members).
pub(crate) fn panel_member_settled(
    tx: &Transaction<'_>,
    panel_id: &str,
    row: &ThreadRow,
) -> Result<()> {
    let verdict: Option<String> = tx
        .query_row(
            "SELECT payload FROM thread_outputs WHERE thread_id = ?1 AND kind = 'review' ORDER BY output_id DESC LIMIT 1",
            [&row.thread_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|p| serde_json::from_str::<Value>(&p).ok())
        .and_then(|v| v["verdict"].as_str().map(str::to_owned));
    let review: Option<String> = row.summary.clone();
    tx.execute(
        "UPDATE panel_members SET state = ?3, verdict = ?4, review = ?5 WHERE panel_id = ?1 AND thread_id = ?2",
        params![panel_id, row.thread_id, row.work_state, verdict, review],
    )?;
    let (state, parent): (String, String) = tx.query_row(
        "SELECT state, parent_thread_id FROM panels WHERE panel_id = ?1",
        [panel_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if matches!(
        state.as_str(),
        "approved" | "changes_requested" | "escalated"
    ) {
        return Ok(());
    }
    let members: Vec<(String, String, String, Option<String>)> = {
        let mut stmt = tx.prepare("SELECT thread_id, family, state, verdict FROM panel_members WHERE panel_id = ?1 ORDER BY thread_id")?;
        let rows = stmt
            .query_map([panel_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    if members.iter().any(|(_, _, s, _)| !is_terminal(s)) {
        return Ok(());
    }
    let families: BTreeSet<&str> = members.iter().map(|(_, f, _, _)| f.as_str()).collect();
    let all_done = members.iter().all(|(_, _, s, _)| s == "completed");
    let verdicts: Vec<&str> = members
        .iter()
        .filter_map(|(_, _, _, v)| v.as_deref())
        .collect();
    let (outcome, final_state) = if state == "undecidable" || families.len() < members.len() {
        ("undecidable", "escalated")
    } else if !all_done || verdicts.len() < members.len() {
        ("incomplete", "escalated")
    } else if verdicts.iter().all(|v| *v == "approve") {
        ("approved", "approved")
    } else if verdicts.iter().all(|v| *v != "approve") {
        ("changes_requested", "changes_requested")
    } else {
        ("split", "escalated")
    };
    let result = json!({
        "outcome": outcome,
        "independent_families": families.len(),
        "members": members.iter().map(|(t, f, s, v)| json!({"thread_id": t, "family": f, "state": s, "verdict": v})).collect::<Vec<_>>(),
        "escalation": (final_state == "escalated").then_some("human"),
    });
    tx.execute(
        "UPDATE panels SET state = ?2, result = ?3, settled_at = ?4 WHERE panel_id = ?1",
        params![panel_id, final_state, result.to_string(), now()],
    )?;
    ev(
        "PANEL.REVIEW.SETTLED",
        json!({
            "panelId": panel_id,
            "parentThreadId": parent,
            "outcome": outcome,
            "independentFamilies": families.len(),
            "verdicts": members.iter().map(|(_, f, _, v)| json!({"family": f, "verdict": v})).collect::<Vec<_>>(),
            "escalated": final_state == "escalated",
        }),
    )
    .tag("panelId", panel_id)
    .tag("threadId", &parent)
    .emit(tx)?;
    tx.execute(
        "INSERT INTO thread_context (thread_id, kind, source_thread_id, payload, created_at) VALUES (?1, 'panel_result', NULL, ?2, ?3)",
        params![parent, json!({"panel_id": panel_id, "result": result}).to_string(), now()],
    )?;
    Ok(())
}

/// The routing role a thread role runs as (its own name when the config names none).
pub(crate) fn routing_role_of(resolved: &Resolved, role: &str) -> String {
    resolved
        .role(role)
        .and_then(|r| r["routing_role"].as_str().map(str::to_owned))
        .unwrap_or_else(|| role.to_owned())
}

/// Resolves the canonical role whose model list will run `role` under `resolved`.
pub(crate) fn effective_role_of(resolved: &Resolved, role: &str) -> String {
    tamma_providers::roles::recorded_role(Some(&routing_role_of(resolved, role)))
}

/// No ranking is saved for this kind of work: ask, never pick accounts for the person.
fn needs_ranking(routing_role: &str, project_id: &str) -> ThreadsError {
    tamma_providers::roles::needs_ranking(
        Some(project_id),
        &[&tamma_providers::roles::recorded_role(Some(routing_role))],
    )
    .into()
}

/// A child or panel never starts while its parent's own checkout is still missing: it would
/// otherwise land in the project folder.
fn parent_checkout_ready(parent: &ThreadRow) -> Result<()> {
    if matches!(parent.workspace_mode.as_str(), "worktree" | "orch")
        && parent.worktree_path.is_none()
    {
        return Err(ThreadsError::conflict(
            codes::WORKSPACE,
            "the parent's checkout is not ready yet; try again in a moment",
        ));
    }
    Ok(())
}

/// Only a root thread with no requested base starts from the fetched remote default. A
/// delegated child merges back into its parent's local checkout, so it keeps that local base.
pub(crate) fn starts_from_origin(row: &ThreadRow) -> bool {
    row.parent_thread_id.is_none() && row.base_ref.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_decision_nobody_knows_counts_as_the_strictest() {
        assert_eq!(stricter("automated", "human"), "human");
        assert_eq!(stricter("denied", "human"), "denied");
        for unknown in ["", "allowed", "DENIED", "maybe"] {
            assert_eq!(stricter("automated", unknown), "denied", "{unknown}");
            assert_eq!(stricter(unknown, "human"), "denied", "{unknown}");
        }
    }
}
