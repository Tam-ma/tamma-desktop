//! `stack.*` (D8-2 / D8-3 AC5): branch stacks from local (possibly unpublished) parents,
//! drift detection, CAS restacks and the resumable root-first stack merge.
//!
//! Stack merge progress is persisted per leg (`pending → dispatched → merged`). A leg left
//! `dispatched` by a crash or lost response is reconciled from a fresh provider read before
//! anything else happens, so a resumed merge never repeats a landed leg. Every leg is merged
//! with its recorded tip as the provider-enforced `expected_head_sha`, after verifying both
//! the local branch and the PR head still point at it.

use std::path::PathBuf;

use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use tamma_git::RepoIdentity;

use super::accounts::Sel;
use super::{parse, AccessKind, Connectors};
use crate::error::{codes, ConnectorError, Result};
use crate::events::ev;
use crate::forge::{MergeStrategy, PrUpdate};
use crate::ids::validate_repo;
use crate::stack::{contains, order_legs, restack_leg, tip, LegSpec};

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Leg {
    pub position: i64,
    pub branch: String,
    pub parent_branch: String,
    pub tip_oid: String,
    pub base_oid: String,
    pub pr_number: Option<u64>,
    pub merge_state: String,
    pub merge_sha: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Stack {
    pub stack_id: String,
    pub name: String,
    pub repo_path: PathBuf,
    pub trunk: String,
    pub generation: u64,
    pub status: String,
    pub account_id: Option<String>,
    pub forge_repo: Option<String>,
    pub legs: Vec<Leg>,
}

impl Stack {
    fn to_json(&self) -> Value {
        json!({
            "stack_id": self.stack_id,
            "name": self.name,
            "trunk": self.trunk,
            "generation": self.generation,
            "status": self.status,
            "account_id": self.account_id,
            "repo": self.forge_repo,
            "legs": self.legs.iter().map(|l| json!({
                "position": l.position, "branch": l.branch, "parent": l.parent_branch,
                "tip_oid": l.tip_oid, "base_oid": l.base_oid, "pr_number": l.pr_number,
                "merge_state": l.merge_state, "merge_sha": l.merge_sha,
            })).collect::<Vec<_>>(),
        })
    }

    /// Event payload (no local filesystem paths).
    fn event(&self, status: &str) -> Value {
        json!({
            "stack_id": self.stack_id, "name": self.name, "trunk": self.trunk,
            "generation": self.generation, "status": status, "repo": self.forge_repo,
            "legs": self.legs.iter().map(|l| json!({
                "branch": l.branch, "parent": l.parent_branch, "tip_oid": l.tip_oid,
                "pr_number": l.pr_number, "merge_state": l.merge_state,
            })).collect::<Vec<_>>(),
        })
    }
}

pub(crate) fn load(conn: &Connection, stack_id: &str) -> Result<Option<Stack>> {
    type Head = (
        String,
        String,
        String,
        i64,
        String,
        Option<String>,
        Option<String>,
    );
    let head: Option<Head> = conn
        .query_row(
            "SELECT name, repo_path, trunk, generation, status, account_id, forge_repo FROM stacks WHERE stack_id = ?1",
            [stack_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )
        .optional()?;
    let Some((name, repo_path, trunk, generation, status, account_id, forge_repo)) = head else {
        return Ok(None);
    };
    let mut stmt = conn.prepare_cached(
        "SELECT position, branch, parent_branch, tip_oid, base_oid, pr_number, merge_state, merge_sha
         FROM stack_legs WHERE stack_id = ?1 ORDER BY position",
    )?;
    let legs = stmt
        .query_map([stack_id], |r| {
            Ok(Leg {
                position: r.get(0)?,
                branch: r.get(1)?,
                parent_branch: r.get(2)?,
                tip_oid: r.get(3)?,
                base_oid: r.get(4)?,
                pr_number: r
                    .get::<_, Option<i64>>(5)?
                    .and_then(|n| u64::try_from(n).ok()),
                merge_state: r.get(6)?,
                merge_sha: r.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Some(Stack {
        stack_id: stack_id.to_owned(),
        name,
        repo_path: PathBuf::from(repo_path),
        trunk,
        generation: u64::try_from(generation).unwrap_or(0),
        status,
        account_id,
        forge_repo,
        legs,
    }))
}

fn save_legs(conn: &Connection, s: &Stack, now: &str) -> Result<()> {
    conn.execute(
        "UPDATE stacks SET generation = ?2, status = ?3, account_id = ?4, forge_repo = ?5, updated_at = ?6
         WHERE stack_id = ?1",
        params![s.stack_id, i64::try_from(s.generation).unwrap_or(0), s.status, s.account_id, s.forge_repo, now],
    )?;
    for l in &s.legs {
        conn.execute(
            "UPDATE stack_legs SET tip_oid = ?3, base_oid = ?4, pr_number = ?5, merge_state = ?6, merge_sha = ?7
             WHERE stack_id = ?1 AND branch = ?2",
            params![
                s.stack_id,
                l.branch,
                l.tip_oid,
                l.base_oid,
                l.pr_number.map(|n| n as i64),
                l.merge_state,
                l.merge_sha
            ],
        )?;
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateParams {
    repo_path: PathBuf,
    #[serde(default)]
    name: Option<String>,
    trunk: String,
    legs: Vec<LegSpec>,
    #[serde(default)]
    account_id: Option<String>,
    /// Forge repository slug (`owner/name`) the legs' PRs live in.
    #[serde(default)]
    repo: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StackRef {
    stack_id: String,
    #[serde(default)]
    expected_generation: Option<u64>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    adopt_external: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    #[serde(default)]
    repo_path: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MergeParams {
    stack_id: String,
    #[serde(default)]
    account_id: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    strategy: MergeStrategy,
    #[serde(default)]
    expected_generation: Option<u64>,
    #[serde(default)]
    confirmed: bool,
}

impl Connectors {
    pub(crate) fn load_stack(&self, stack_id: &str) -> Result<Stack> {
        crate::ids::validate_remote_id("stack_id", stack_id)?;
        self.read(|c| load(c, stack_id))?
            .ok_or_else(|| ConnectorError::not_found(format!("stack `{stack_id}` not found")))
    }

    fn repo_identity(&self, path: &std::path::Path) -> Result<RepoIdentity> {
        Ok(RepoIdentity::discover(self.git()?, path)?)
    }

    fn check_generation(s: &Stack, expected: Option<u64>) -> Result<()> {
        if let Some(e) = expected {
            if e != s.generation {
                return Err(ConnectorError::conflict(
                    codes::STACK_STALE,
                    format!("stack generation is {}, not {e}", s.generation),
                )
                .with_detail(json!({"generation": s.generation})));
            }
        }
        Ok(())
    }

    pub(super) fn stack_create(&self, raw: Value) -> Result<Value> {
        let p: CreateParams = parse(raw)?;
        if let Some(r) = &p.repo {
            validate_repo(r)?;
        }
        if let Some(a) = &p.account_id {
            let acct = self.resolve(
                &Sel {
                    account_id: Some(a.clone()),
                    ..Sel::default()
                },
                "forge",
            )?;
            drop(acct);
        }
        let ordered = order_legs(&p.trunk, &p.legs)?;
        let git = self.git()?;
        let repo = self.repo_identity(&p.repo_path)?;
        let _guard = self.repo_locks().lock(&repo);
        let top = repo.toplevel.clone();
        let trunk_tip = tip(git, &top, &p.trunk)?;
        let mut tips: Vec<(String, String)> = vec![(p.trunk.clone(), trunk_tip)];
        let mut legs = Vec::new();
        for (i, (branch, parent)) in ordered.iter().enumerate() {
            let leg_tip = tip(git, &top, branch)?;
            // `order_legs` emits every parent (the trunk or an earlier leg) before its child.
            let parent_tip = tips
                .iter()
                .find(|(b, _)| b == parent)
                .map(|(_, t)| t.clone())
                .expect("order_legs places every parent before its child");
            let base = git
                .cmd(&top)
                .args(["merge-base", "--end-of-options", &parent_tip, &leg_tip])
                .run()?
                .text();
            if base.is_empty() {
                return Err(ConnectorError::coded(
                    tamma_core::ErrorCode::InvalidParams,
                    codes::STACK_INVALID,
                    format!("`{branch}` shares no history with `{parent}`"),
                ));
            }
            tips.push((branch.clone(), leg_tip.clone()));
            legs.push(Leg {
                position: i64::try_from(i).unwrap_or(0),
                branch: branch.clone(),
                parent_branch: parent.clone(),
                tip_oid: leg_tip,
                base_oid: base,
                pr_number: None,
                merge_state: "pending".into(),
                merge_sha: None,
            });
        }
        let stack = Stack {
            stack_id: format!("stk_{}", uuid::Uuid::now_v7().simple()),
            name: p.name.clone().unwrap_or_else(|| ordered[0].0.clone()),
            repo_path: top.clone(),
            trunk: p.trunk.clone(),
            generation: 1,
            status: "open".into(),
            account_id: p.account_id.clone(),
            forge_repo: p.repo.clone(),
            legs,
        };
        let now = tamma_core::now_rfc3339();
        self.tx(|tx| {
            tx.execute(
                "INSERT INTO stacks (stack_id, name, repo_path, trunk, generation, status, account_id, forge_repo, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 1, 'open', ?5, ?6, ?7, ?7)",
                params![
                    stack.stack_id,
                    stack.name,
                    stack.repo_path.to_string_lossy(),
                    stack.trunk,
                    stack.account_id,
                    stack.forge_repo,
                    now
                ],
            )?;
            for l in &stack.legs {
                tx.execute(
                    "INSERT INTO stack_legs (stack_id, position, branch, parent_branch, tip_oid, base_oid, merge_state)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending')",
                    params![stack.stack_id, l.position, l.branch, l.parent_branch, l.tip_oid, l.base_oid],
                )?;
            }
            ev("BRANCH_STACK.STATE.CHANGED", stack.event("created"))
                .tag("stackId", &stack.stack_id)
                .tag("repoId", &repo.repo_id)
                .emit(tx)?;
            Ok(())
        })?;
        let observed = self.observe(&stack)?;
        Ok(json!({"stack": stack.to_json(), "observed": observed}))
    }

    pub(super) fn stack_list(&self, raw: Value) -> Result<Value> {
        let p: ListParams = parse(raw)?;
        let filter = match &p.repo_path {
            Some(path) => Some(
                self.repo_identity(path)?
                    .toplevel
                    .to_string_lossy()
                    .into_owned(),
            ),
            None => None,
        };
        let ids: Vec<String> = self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT stack_id FROM stacks WHERE (?1 IS NULL OR repo_path = ?1) ORDER BY created_at, stack_id",
            )?;
            let rows = stmt.query_map([&filter], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })?;
        let mut out = Vec::new();
        for id in ids {
            if let Some(s) = self.read(|c| load(c, &id))? {
                out.push(s.to_json());
            }
        }
        Ok(json!({"stacks": out}))
    }

    /// Fresh local observations: current tips, drift and restack needs per leg.
    fn observe(&self, s: &Stack) -> Result<Vec<Value>> {
        let git = self.git()?;
        let top = &s.repo_path;
        let trunk_tip = tip(git, top, &s.trunk)?;
        let mut out = Vec::new();
        for l in &s.legs {
            let current = tip(git, top, &l.branch).ok();
            let parent_tip = if l.parent_branch == s.trunk {
                Some(trunk_tip.clone())
            } else {
                tip(git, top, &l.parent_branch).ok()
            };
            let drift = current.as_deref() != Some(l.tip_oid.as_str());
            let needs_restack = match (&parent_tip, &current) {
                (Some(pt), Some(ct)) if l.merge_state != "merged" => !contains(git, top, pt, ct)?,
                _ => false,
            };
            out.push(json!({
                "branch": l.branch, "recorded_tip": l.tip_oid, "current_tip": current,
                "parent_tip": parent_tip, "drift": drift, "needs_restack": needs_restack,
                "published": git.cmd(top).args(["for-each-ref", "--format=%(upstream)", "--"]).arg(format!("refs/heads/{}", l.branch)).run().map(|o| !o.text().is_empty()).unwrap_or(false),
            }));
        }
        Ok(out)
    }

    pub(super) fn stack_status(&self, raw: Value) -> Result<Value> {
        let p: StackRef = parse(raw)?;
        let s = self.load_stack(&p.stack_id)?;
        let observed = self.observe(&s)?;
        let any = |k: &str| observed.iter().any(|o| o[k].as_bool() == Some(true));
        let health = if s.status == "merged" {
            "merged"
        } else if any("drift") {
            "drift"
        } else if any("needs_restack") {
            "needs_restack"
        } else {
            "clean"
        };
        let prs: Vec<Value> = match (&s.account_id, &s.forge_repo) {
            (Some(a), Some(r)) => s
                .legs
                .iter()
                .filter_map(|l| l.pr_number.map(|n| (l, n)))
                .filter_map(|(l, n)| {
                    self.read(|c| super::forge::load_pr(c, a, r, n))
                        .ok()
                        .flatten()
                        .map(|(pr, observed)| json!({"branch": l.branch, "number": n, "state": pr.state, "head_sha": pr.head_sha, "base_ref": pr.base_ref, "observed_at": observed}))
                })
                .collect(),
            _ => Vec::new(),
        };
        Ok(json!({"stack": s.to_json(), "health": health, "observed": observed, "prs": prs}))
    }

    pub(super) fn stack_restack(&self, raw: Value) -> Result<Value> {
        let p: StackRef = parse(raw)?;
        let mut s = self.load_stack(&p.stack_id)?;
        Self::check_generation(&s, p.expected_generation)?;
        let git = self.git()?;
        let repo = self.repo_identity(&s.repo_path)?;
        let _guard = self.repo_locks().lock(&repo);
        let top = s.repo_path.clone();
        let trunk_tip = tip(git, &top, &s.trunk)?;
        // External ref changes are new observations that invalidate the plan.
        for l in s.legs.iter_mut() {
            if l.merge_state == "merged" {
                continue;
            }
            let current = tip(git, &top, &l.branch)?;
            if current != l.tip_oid {
                if !p.adopt_external {
                    return Err(ConnectorError::conflict(
                        codes::STACK_DRIFT,
                        format!(
                            "`{}` moved outside the stack; pass adopt_external to accept it",
                            l.branch
                        ),
                    )
                    .with_detail(
                        json!({"branch": l.branch, "recorded": l.tip_oid, "current": current}),
                    ));
                }
                l.tip_oid = current;
            }
        }
        let mut new_tips: Vec<(String, String)> = vec![(s.trunk.clone(), trunk_tip)];
        let mut plan = Vec::new();
        let mut done = Vec::new();
        let mut failure: Option<ConnectorError> = None;
        let mut rewritten: Vec<String> = Vec::new();
        let scratch = self.scratch_dir();
        for idx in 0..s.legs.len() {
            let l = s.legs[idx].clone();
            if l.merge_state == "merged" {
                new_tips.push((l.branch.clone(), l.tip_oid.clone()));
                continue;
            }
            let parent_tip = new_tips
                .iter()
                .find(|(b, _)| *b == l.parent_branch)
                .map(|(_, t)| t.clone())
                .unwrap_or_else(|| l.base_oid.clone());
            let parent_planned = rewritten.contains(&l.parent_branch);
            if !parent_planned && contains(git, &top, &parent_tip, &l.tip_oid)? {
                new_tips.push((l.branch.clone(), l.tip_oid.clone()));
                continue;
            }
            rewritten.push(l.branch.clone());
            plan.push(json!({"branch": l.branch, "onto": if parent_planned && p.dry_run { json!(format!("new tip of {}", l.parent_branch)) } else { json!(parent_tip) }, "from_base": l.base_oid, "tip": l.tip_oid}));
            if p.dry_run || failure.is_some() {
                new_tips.push((l.branch.clone(), l.tip_oid.clone()));
                continue;
            }
            match restack_leg(
                git,
                &top,
                &scratch,
                &l.branch,
                &l.tip_oid,
                &l.base_oid,
                &parent_tip,
            ) {
                Ok(r) => {
                    s.legs[idx].tip_oid = r.new_tip.clone();
                    s.legs[idx].base_oid = parent_tip.clone();
                    new_tips.push((l.branch.clone(), r.new_tip.clone()));
                    done.push(json!(r));
                }
                Err(e) => {
                    new_tips.push((l.branch.clone(), l.tip_oid.clone()));
                    failure = Some(e);
                }
            }
        }
        if p.dry_run {
            return Ok(json!({"stack": s.to_json(), "plan": plan, "dry_run": true}));
        }
        if !done.is_empty() || p.adopt_external {
            s.generation += 1;
            s.status = if failure.is_some() {
                "restack_conflict".into()
            } else {
                "open".into()
            };
            let now = tamma_core::now_rfc3339();
            self.tx(|tx| {
                save_legs(tx, &s, &now)?;
                ev(
                    "BRANCH_STACK.STATE.CHANGED",
                    s.event(if failure.is_some() {
                        "restack_conflict"
                    } else {
                        "restacked"
                    }),
                )
                .tag("stackId", &s.stack_id)
                .tag("repoId", &repo.repo_id)
                .emit(tx)
            })?;
        }
        if let Some(e) = failure {
            return Err(e.with_detail(json!({"restacked": done, "generation": s.generation})));
        }
        Ok(json!({"stack": s.to_json(), "plan": plan, "restacked": done}))
    }

    fn record_leg(
        &self,
        s: &mut Stack,
        idx: usize,
        state: &str,
        merge_sha: Option<String>,
        extra: Value,
    ) -> Result<()> {
        s.legs[idx].merge_state = state.to_owned();
        if merge_sha.is_some() {
            s.legs[idx].merge_sha = merge_sha;
        }
        let now = tamma_core::now_rfc3339();
        let leg = s.legs[idx].clone();
        let stack = s.clone();
        self.tx(|tx| {
            save_legs(tx, &stack, &now)?;
            let mut payload = json!({
                "stack_id": stack.stack_id, "branch": leg.branch, "pr_number": leg.pr_number,
                "merge_state": leg.merge_state, "merge_sha": leg.merge_sha, "expected_head_sha": leg.tip_oid,
            });
            if let (Some(o), Value::Object(e)) = (payload.as_object_mut(), extra) {
                o.extend(e);
            }
            ev("BRANCH_STACK.MERGE.PROGRESSED", payload)
                .tag("stackId", &stack.stack_id)
                .emit(tx)
        })
    }

    fn pause(&self, s: &mut Stack, reason: &str, detail: Value) -> Result<Value> {
        s.status = "paused".into();
        let now = tamma_core::now_rfc3339();
        let stack = s.clone();
        self.tx(|tx| {
            save_legs(tx, &stack, &now)?;
            let mut payload = stack.event("paused");
            payload["reason"] = json!(reason);
            ev("BRANCH_STACK.STATE.CHANGED", payload)
                .tag("stackId", &stack.stack_id)
                .emit(tx)
        })?;
        Ok(json!({"status": "paused", "reason": reason, "detail": detail, "stack": s.to_json()}))
    }

    pub(super) fn stack_merge(&self, raw: Value, principal: &str) -> Result<Value> {
        let p: MergeParams = parse(raw)?;
        let mut s = self.load_stack(&p.stack_id)?;
        Self::check_generation(&s, p.expected_generation)?;
        let account_id = p
            .account_id
            .clone()
            .or_else(|| s.account_id.clone())
            .ok_or_else(|| {
                ConnectorError::invalid("the stack has no forge account; pass account_id")
            })?;
        let account = self.resolve(
            &Sel {
                account_id: Some(account_id),
                ..Sel::default()
            },
            "forge",
        )?;
        let repo = s
            .forge_repo
            .clone()
            .ok_or_else(|| ConnectorError::invalid("the stack has no linked forge repository"))?;
        self.guard_repo_access(
            &account,
            p.project_id.as_deref(),
            p.run_id.as_deref(),
            &repo,
            None,
            "stack.merge",
            AccessKind::Write,
        )?;
        let governance = self.govern("effect:forge.pr.merge", p.confirmed)?;
        let forge = super::forge::forge_of(&account)?;
        if !forge.capabilities().merge_head_guard {
            return Err(ConnectorError::unsupported(
                "managed merge needs a provider-enforced head guard",
            ));
        }
        let git = self.git()?;
        let top = s.repo_path.clone();
        s.status = "merging".into();
        let mut reconciled = Vec::new();
        for idx in 0..s.legs.len() {
            let leg = s.legs[idx].clone();
            if leg.merge_state == "merged" {
                continue;
            }
            let Some(number) = leg.pr_number else {
                return self.pause(&mut s, "no_pr", json!({"branch": leg.branch}));
            };
            // Resume: a leg whose merge outcome is unknown is reconciled before anything else.
            if leg.merge_state == "dispatched" {
                let (pr, _) = self.fetch_pr(
                    &account,
                    &repo,
                    number,
                    p.project_id.as_deref(),
                    p.run_id.as_deref(),
                )?;
                if pr.merged {
                    self.record_leg(
                        &mut s,
                        idx,
                        "merged",
                        pr.merge_sha.clone(),
                        json!({"reconciled": true}),
                    )?;
                    reconciled.push(leg.branch.clone());
                    continue;
                }
                s.legs[idx].merge_state = "pending".into();
            }
            let local = tip(git, &top, &leg.branch)?;
            if local != leg.tip_oid {
                return self.pause(
                    &mut s,
                    "drift",
                    json!({"branch": leg.branch, "recorded": leg.tip_oid, "current": local}),
                );
            }
            let (pr, _) = self.fetch_pr(
                &account,
                &repo,
                number,
                p.project_id.as_deref(),
                p.run_id.as_deref(),
            )?;
            if pr.merged {
                self.record_leg(
                    &mut s,
                    idx,
                    "merged",
                    pr.merge_sha.clone(),
                    json!({"external": true}),
                )?;
                continue;
            }
            if pr.head_sha != leg.tip_oid {
                return self.pause(&mut s, "head_mismatch", json!({"branch": leg.branch, "expected_head_sha": leg.tip_oid, "pr_head_sha": pr.head_sha}));
            }
            let parent_landed = leg.parent_branch == s.trunk
                || s.legs
                    .iter()
                    .any(|l| l.branch == leg.parent_branch && l.merge_state == "merged");
            if !parent_landed {
                return self.pause(
                    &mut s,
                    "parent_not_merged",
                    json!({"branch": leg.branch, "parent": leg.parent_branch}),
                );
            }
            if leg.parent_branch != s.trunk && p.strategy != MergeStrategy::Merge {
                // Squash / rebase parents rewrite history the child still contains.
                return self.pause(
                    &mut s,
                    "restack_required",
                    json!({"branch": leg.branch, "strategy": p.strategy.as_str()}),
                );
            }
            if pr.base_ref != s.trunk {
                // Retarget the child onto the landed base and re-observe.
                let update = PrUpdate {
                    base: Some(s.trunk.clone()),
                    ..PrUpdate::default()
                };
                let proof = self.guard_repo_access(
                    &account,
                    p.project_id.as_deref(),
                    p.run_id.as_deref(),
                    &repo,
                    None,
                    "stack.merge",
                    AccessKind::Write,
                )?;
                let pr2 = self.with_api(&account, None, proof, |api| {
                    forge.update_pr(api, &repo, number, &update)
                })?;
                let now = tamma_core::now_rfc3339();
                self.tx(|tx| {
                    super::forge::upsert_pr(tx, &account.account_id, &repo, &pr2, &now)?;
                    ev(
                        "PR.LINK.CHANGED",
                        json!({"account_id": account.account_id, "repo": repo, "number": number,
                               "head_ref": pr2.head_ref, "head_sha": pr2.head_sha, "base_ref": pr2.base_ref,
                               "status": "retargeted", "stack_id": s.stack_id}),
                    )
                    .tag("accountId", &account.account_id)
                    .tag("stackId", &s.stack_id)
                    .emit(tx)
                })?;
            }
            self.record_leg(&mut s, idx, "dispatched", None, json!({}))?;
            match self.merge_one(
                principal,
                &account,
                p.project_id.as_deref(),
                p.run_id.as_deref(),
                &repo,
                number,
                &leg.tip_oid,
                p.strategy,
                None,
                true,
                "stack.merge.after_dispatch",
            ) {
                Ok(r) => {
                    let sha = r["merge_sha"].as_str().map(str::to_owned);
                    self.record_leg(&mut s, idx, "merged", sha, json!({}))?;
                }
                Err(e) if e.is_uncertain() => {
                    s.status = "interrupted".into();
                    let now = tamma_core::now_rfc3339();
                    let stack = s.clone();
                    self.tx(|tx| save_legs(tx, &stack, &now))?;
                    return Err(e.with_detail(json!({"stack_id": s.stack_id, "branch": leg.branch, "resume": "call stack.merge again"})));
                }
                Err(e) => {
                    s.legs[idx].merge_state = "pending".into();
                    let detail = json!({"branch": leg.branch, "code": e.stable_code(), "message": e.message, "data": e.data});
                    return self.pause(&mut s, "not_ready", detail);
                }
            }
        }
        s.status = "merged".into();
        s.generation += 1;
        let now = tamma_core::now_rfc3339();
        let stack = s.clone();
        self.tx(|tx| {
            save_legs(tx, &stack, &now)?;
            ev("BRANCH_STACK.STATE.CHANGED", stack.event("merged"))
                .tag("stackId", &stack.stack_id)
                .emit(tx)
        })?;
        Ok(
            json!({"status": "merged", "stack": s.to_json(), "reconciled": reconciled, "governance": governance}),
        )
    }
}
