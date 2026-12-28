//! `forge.pr.*` and `forge.ci.*` (D8-3): pull request lifecycle, review publication, CI
//! normalization with attempt history, bounded log tailing, selective job rerun and guarded
//! merge — all through the governed mutation protocol.

use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

use super::accounts::{Account, Sel};
use super::{parse, AccessKind, Commit, Connectors, Mutation};
use crate::error::{codes, ConnectorError, Result};
use crate::events::ev;
use crate::forge::{
    adapter, latest_attempts, readiness, CheckRun, ForgeConnector, InlineComment, MergeStrategy,
    NewPr, PrUpdate, PullRequest, Reply, ReviewEvent, ReviewSubmission,
};
use crate::ids::validate_repo;

/// A cached check with its attempt number and observation time.
type CachedCheck = (CheckRun, i64, String);

/// Default and maximum CI log slice.
const LOG_SLICE: usize = 64 * 1024;
const LOG_SLICE_MAX: usize = 256 * 1024;

pub(crate) fn forge_of(account: &Account) -> Result<&'static dyn ForgeConnector> {
    adapter(account.kind).ok_or_else(|| {
        ConnectorError::coded(
            tamma_core::ErrorCode::InvalidParams,
            codes::ACCOUNT_KIND,
            format!("account `{}` is not a forge account", account.account_id),
        )
    })
}

pub(crate) fn upsert_pr(
    conn: &Connection,
    account_id: &str,
    repo: &str,
    pr: &PullRequest,
    now: &str,
) -> Result<bool> {
    let prev: Option<(String, String)> = conn
        .prepare_cached(
            "SELECT head_sha, state FROM cached_prs WHERE account_id = ?1 AND repo = ?2 AND number = ?3",
        )?
        .query_row(params![account_id, repo, pr.number as i64], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    conn.prepare_cached(
        "INSERT INTO cached_prs (account_id, repo, number, title, state, draft, head_ref, head_sha,
            base_ref, merged, merge_sha, mergeable, url, source_version, observed_at, tombstone)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 0)
         ON CONFLICT (account_id, repo, number) DO UPDATE SET title = excluded.title,
            state = excluded.state, draft = excluded.draft, head_ref = excluded.head_ref,
            head_sha = excluded.head_sha, base_ref = excluded.base_ref, merged = excluded.merged,
            merge_sha = excluded.merge_sha, mergeable = excluded.mergeable, url = excluded.url,
            source_version = excluded.source_version, observed_at = excluded.observed_at",
    )?
    .execute(params![
        account_id,
        repo,
        pr.number as i64,
        pr.title,
        pr.state,
        pr.draft,
        pr.head_ref,
        pr.head_sha,
        pr.base_ref,
        pr.merged,
        pr.merge_sha,
        pr.mergeable,
        pr.url,
        pr.updated_at,
        now,
    ])?;
    Ok(prev.is_none_or(|(h, s)| h != pr.head_sha || s != pr.state))
}

pub(crate) fn load_pr(
    conn: &Connection,
    account_id: &str,
    repo: &str,
    number: u64,
) -> Result<Option<(PullRequest, String)>> {
    Ok(conn
        .prepare_cached(
            "SELECT number, title, state, draft, head_ref, head_sha, base_ref, merged, merge_sha,
                    mergeable, url, source_version, observed_at
             FROM cached_prs WHERE account_id = ?1 AND repo = ?2 AND number = ?3",
        )?
        .query_row(params![account_id, repo, number as i64], |r| {
            Ok((
                PullRequest {
                    number: u64::try_from(r.get::<_, i64>(0)?).unwrap_or(0),
                    title: r.get(1)?,
                    body: String::new(),
                    state: r.get(2)?,
                    draft: r.get(3)?,
                    head_ref: r.get(4)?,
                    head_sha: r.get(5)?,
                    base_ref: r.get(6)?,
                    merged: r.get(7)?,
                    merge_sha: r.get(8)?,
                    mergeable: r.get(9)?,
                    url: r.get(10)?,
                    updated_at: r.get(11)?,
                    author: None,
                },
                r.get(12)?,
            ))
        })
        .optional()?)
}

fn load_prs_for_head(
    conn: &Connection,
    account_id: &str,
    repo: &str,
    head_ref: &str,
) -> Result<Vec<PullRequest>> {
    let mut stmt = conn.prepare_cached(
        "SELECT number, title, state, draft, head_ref, head_sha, base_ref, merged, merge_sha,
                mergeable, url, source_version
         FROM cached_prs
         WHERE account_id = ?1 AND repo = ?2 AND head_ref = ?3 AND tombstone = 0
         ORDER BY number",
    )?;
    let rows = stmt.query_map(params![account_id, repo, head_ref], |r| {
        Ok(PullRequest {
            number: u64::try_from(r.get::<_, i64>(0)?).unwrap_or(0),
            title: r.get(1)?,
            body: String::new(),
            state: r.get(2)?,
            draft: r.get(3)?,
            head_ref: r.get(4)?,
            head_sha: r.get(5)?,
            base_ref: r.get(6)?,
            merged: r.get(7)?,
            merge_sha: r.get(8)?,
            mergeable: r.get(9)?,
            url: r.get(10)?,
            updated_at: r.get(11)?,
            author: None,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn pr_json(pr: &PullRequest) -> Value {
    serde_json::to_value(pr).unwrap_or(Value::Null)
}

/// Upserts observed checks, assigning attempt numbers per `(head, name)`. Returns the rows
/// that changed (new attempt or new status) for `CI.ATTEMPT.CHANGED`.
fn ingest_checks(
    conn: &Connection,
    account_id: &str,
    repo: &str,
    checks: &[CheckRun],
    now: &str,
) -> Result<Vec<(CheckRun, i64)>> {
    let mut changed = Vec::new();
    // Oldest provider ids first so attempts are numbered in creation order.
    let mut ordered: Vec<&CheckRun> = checks.iter().collect();
    ordered.sort_by(|a, b| (a.check_id.len(), &a.check_id).cmp(&(b.check_id.len(), &b.check_id)));
    for c in ordered {
        let prev: Option<(String, Option<String>, i64)> = conn
            .prepare_cached(
                "SELECT status, conclusion, attempt FROM cached_ci_checks
                 WHERE account_id = ?1 AND repo = ?2 AND check_id = ?3",
            )?
            .query_row(params![account_id, repo, c.check_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        let attempt = match &prev {
            Some((_, _, a)) => *a,
            None => {
                let n: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM cached_ci_checks
                     WHERE account_id = ?1 AND repo = ?2 AND head_sha = ?3 AND name = ?4",
                    params![account_id, repo, c.head_sha, c.name],
                    |r| r.get(0),
                )?;
                n + 1
            }
        };
        conn.prepare_cached(
            "INSERT INTO cached_ci_checks (account_id, repo, head_sha, check_id, name, attempt, status,
                conclusion, provider, rerunnable, required, observed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1, ?11)
             ON CONFLICT (account_id, repo, check_id) DO UPDATE SET status = excluded.status,
                conclusion = excluded.conclusion, observed_at = excluded.observed_at",
        )?
        .execute(params![
            account_id, repo, c.head_sha, c.check_id, c.name, attempt, c.status, c.conclusion,
            c.provider, c.rerunnable, now
        ])?;
        let differs = prev.is_none_or(|(s, conc, _)| s != c.status || conc != c.conclusion);
        if differs {
            changed.push((c.clone(), attempt));
        }
    }
    Ok(changed)
}

fn cached_checks(
    conn: &Connection,
    account_id: &str,
    repo: &str,
    sha: &str,
) -> Result<Vec<CachedCheck>> {
    let mut stmt = conn.prepare_cached(
        "SELECT check_id, name, status, conclusion, head_sha, provider, rerunnable, attempt, observed_at
         FROM cached_ci_checks WHERE account_id = ?1 AND repo = ?2 AND head_sha = ?3
         ORDER BY name, attempt",
    )?;
    let rows = stmt.query_map(params![account_id, repo, sha], |r| {
        Ok((
            CheckRun {
                check_id: r.get(0)?,
                name: r.get(1)?,
                status: r.get(2)?,
                conclusion: r.get(3)?,
                head_sha: r.get(4)?,
                provider: r.get(5)?,
                rerunnable: r.get(6)?,
            },
            r.get(7)?,
            r.get(8)?,
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn check_json(c: &CheckRun, attempt: i64) -> Value {
    json!({
        "check_id": c.check_id, "job_id": c.check_id, "name": c.name, "attempt": attempt,
        "status": c.status, "conclusion": c.conclusion, "head_sha": c.head_sha,
        "provider": c.provider, "rerunnable": c.rerunnable, "external": !c.rerunnable,
    })
}

#[derive(Debug, Deserialize)]
struct PrCreateParams {
    #[serde(flatten)]
    sel: Sel,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    head: Option<String>,
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    stack_id: Option<String>,
    #[serde(default)]
    command_id: Option<String>,
    #[serde(default)]
    confirmed: bool,
}

#[derive(Debug, Deserialize)]
struct PrRef {
    #[serde(flatten)]
    sel: Sel,
    repo: String,
    #[serde(default)]
    number: Option<u64>,
    #[serde(default)]
    sha: Option<String>,
    #[serde(default)]
    refresh: Option<bool>,
    #[serde(default)]
    state: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ReviewParams {
    #[serde(flatten)]
    sel: Sel,
    repo: String,
    number: u64,
    event: ReviewEvent,
    #[serde(default)]
    body: String,
    /// The head SHA the reviewer read.
    commit_sha: String,
    #[serde(default)]
    base_sha: Option<String>,
    #[serde(default)]
    comments: Vec<InlineComment>,
    #[serde(default)]
    command_id: Option<String>,
    #[serde(default)]
    confirmed: bool,
}

#[derive(Debug, Deserialize)]
struct RespondParams {
    #[serde(flatten)]
    sel: Sel,
    repo: String,
    number: u64,
    thread_id: String,
    body: String,
    #[serde(default)]
    resolve: bool,
    #[serde(default)]
    command_id: Option<String>,
    #[serde(default)]
    confirmed: bool,
}

/// One line of a description to replace.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LineReplace {
    from: String,
    to: String,
}

#[derive(Debug, Deserialize)]
struct PrEditParams {
    #[serde(flatten)]
    sel: Sel,
    repo: String,
    number: u64,
    replace: LineReplace,
    #[serde(default)]
    command_id: Option<String>,
    #[serde(default)]
    confirmed: bool,
}

#[derive(Debug, Deserialize)]
struct PrLabelsParams {
    #[serde(flatten)]
    sel: Sel,
    repo: String,
    number: u64,
    #[serde(default)]
    add: Vec<String>,
    #[serde(default)]
    remove: Vec<String>,
    #[serde(default)]
    command_id: Option<String>,
    #[serde(default)]
    confirmed: bool,
}

/// Longest description line `forge.pr.edit` replaces, and longest label name.
const MAX_EDIT_LINE: usize = 1000;
const MAX_LABEL: usize = 100;
const MAX_LABELS: usize = 20;

fn validate_line(field: &str, line: &str) -> Result<()> {
    if line.contains(['\n', '\r']) || line.len() > MAX_EDIT_LINE {
        return Err(ConnectorError::invalid(format!(
            "`{field}` must be one line of at most {MAX_EDIT_LINE} bytes"
        )));
    }
    Ok(())
}

/// `body` with the one line equal to `from` (its line ending, `\r` included, apart and kept)
/// replaced by `to`. `None` when no line equals it; an error when more than one does.
fn replace_whole_line(body: &str, from: &str, to: &str) -> Result<Option<String>> {
    let mut out = String::with_capacity(body.len() + to.len());
    let mut hits = 0;
    for seg in body.split_inclusive('\n') {
        // Only the last segment can end without `\n`, and then perhaps with a lone `\r`.
        let eol = ["\r\n", "\n", "\r"]
            .into_iter()
            .find(|e| seg.ends_with(e))
            .unwrap_or("");
        let content = &seg[..seg.len() - eol.len()];
        if content == from {
            hits += 1;
            out.push_str(to);
            out.push_str(eol);
        } else {
            out.push_str(seg);
        }
    }
    match hits {
        0 => Ok(None),
        1 => Ok(Some(out)),
        _ => Err(ConnectorError::invalid(
            "the line is in the description more than once; nothing was changed",
        )),
    }
}

fn validate_labels(field: &str, labels: &[String]) -> Result<()> {
    if labels.len() > MAX_LABELS
        || labels
            .iter()
            .any(|l| l.trim().is_empty() || l.len() > MAX_LABEL || l.chars().any(char::is_control))
    {
        return Err(ConnectorError::invalid(format!(
            "`{field}` takes at most {MAX_LABELS} label names of 1-{MAX_LABEL} printable bytes"
        )));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
struct MergeParams {
    #[serde(flatten)]
    sel: Sel,
    repo: String,
    number: u64,
    expected_head_sha: String,
    #[serde(default)]
    strategy: MergeStrategy,
    #[serde(default)]
    command_id: Option<String>,
    #[serde(default)]
    confirmed: bool,
}

#[derive(Debug, Deserialize)]
struct LogParams {
    #[serde(flatten)]
    sel: Sel,
    repo: String,
    job_id: String,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    max_bytes: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct RerunParams {
    #[serde(flatten)]
    sel: Sel,
    repo: String,
    job_id: String,
    #[serde(default)]
    command_id: Option<String>,
    #[serde(default)]
    confirmed: bool,
}

fn validate_sha(field: &str, sha: &str) -> Result<()> {
    if sha.len() >= 7 && sha.len() <= 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(ConnectorError::invalid(format!(
            "`{field}` must be a hex commit id"
        )))
    }
}

fn validate_job(job: &str) -> Result<()> {
    if !job.is_empty()
        && job.len() <= 64
        && job
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        Ok(())
    } else {
        Err(ConnectorError::invalid("invalid `job_id`"))
    }
}

impl Connectors {
    /// Creates (or reconciles to an existing open) PR for one head.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_one_pr(
        &self,
        principal: &str,
        account: &Account,
        project_id: Option<&str>,
        run_id: Option<&str>,
        repo: &str,
        new: NewPr,
        stack: Option<(String, String)>,
        command_id: Option<String>,
        confirmed: bool,
    ) -> Result<Value> {
        let forge = forge_of(account)?;
        account.require_writable("pull_requests")?;
        let list_proof = self.guard_repo_access(
            account,
            project_id,
            run_id,
            repo,
            None,
            "forge.pr.create",
            AccessKind::Write,
        )?;
        let create_proof = self.guard_repo_access(
            account,
            project_id,
            run_id,
            repo,
            None,
            "forge.pr.create",
            AccessKind::Write,
        )?;
        let params =
            json!({"repo": repo, "pr": new, "stack": stack, "account_id": account.account_id});
        let stack_json = stack
            .as_ref()
            .map(|(s, b)| json!({"stack_id": s, "branch": b}));
        let target = format!("pr:{}:{repo}:{}:{}", account.account_id, new.head, new.base);
        let metadata = Some(json!({
            "repo": repo,
            "head": new.head,
            "base": new.base,
            "stack": stack_json,
            "project_id": project_id,
            "run_id": run_id,
        }));
        let account_id = account.account_id.clone();
        let repo_s = repo.to_owned();
        let mut list_proof = Some(list_proof);
        let mut create_proof = Some(create_proof);
        self.mutate(
            Mutation {
                scope: "forge.pr.create",
                principal,
                command_id,
                params: &params,
                action_key: "effect:forge.pr.create",
                confirmed,
                account,
                target,
                metadata,
            },
            move || {
                let lp = list_proof
                    .take()
                    .ok_or_else(|| ConnectorError::internal("missing repo guard proof"))?;
                // Lookup-before-create: an earlier lost response already produced this PR.
                let existing = self.with_api(account, None, lp, |api| forge.list_prs(api, &repo_s))?;
                let (pr, reconciled) = match existing
                    .into_iter()
                    .find(|p| p.state == "open" && p.head_ref == new.head && p.base_ref == new.base)
                {
                    Some(p) => (p, true),
                    None => {
                        let cp = create_proof
                            .take()
                            .ok_or_else(|| ConnectorError::internal("missing repo guard proof"))?;
                        (
                            self.with_api(account, None, cp, |api| {
                                forge.create_pr(api, &repo_s, &new)
                            })?,
                            false,
                        )
                    }
                };
                let response = json!({"pr": pr_json(&pr), "reconciled": reconciled, "stack": stack.as_ref().map(|(s, b)| json!({"stack_id": s, "branch": b}))});
                let commit: Commit = Box::new(move |tx| {
                    let now = tamma_core::now_rfc3339();
                    upsert_pr(tx, &account_id, &repo_s, &pr, &now)?;
                    if let Some((stack_id, branch)) = &stack {
                        tx.execute(
                            "UPDATE stack_legs SET pr_number = ?3 WHERE stack_id = ?1 AND branch = ?2",
                            params![stack_id, branch, pr.number as i64],
                        )?;
                        tx.execute(
                            "UPDATE stacks SET account_id = ?2, forge_repo = ?3, updated_at = ?4 WHERE stack_id = ?1",
                            params![stack_id, account_id, repo_s, now],
                        )?;
                    }
                    ev(
                        "PR.LINK.CHANGED",
                        json!({
                            "account_id": account_id, "repo": repo_s, "number": pr.number,
                            "head_ref": pr.head_ref, "head_sha": pr.head_sha, "base_ref": pr.base_ref,
                            "status": "linked", "reconciled": reconciled,
                            "stack_id": stack.as_ref().map(|(s, _)| s.clone()),
                        }),
                    )
                    .tag("accountId", &account_id)
                    .tag("repo", &repo_s)
                    .tag("stackId", stack.as_ref().map(|(s, _)| s.as_str()).unwrap_or(""))
                    .emit(tx)?;
                    Ok(())
                });
                Ok((response, commit))
            },
        )
    }

    pub(super) fn pr_create(&self, raw: Value, principal: &str) -> Result<Value> {
        let p: PrCreateParams = parse(raw)?;
        let account = self.resolve(&p.sel, "forge")?;
        if let Some(stack_id) = &p.stack_id {
            let stack = self.load_stack(stack_id)?;
            let repo = p
                .repo
                .clone()
                .or_else(|| stack.forge_repo.clone())
                .ok_or_else(|| ConnectorError::invalid("`repo` is required"))?;
            validate_repo(&repo)?;
            // Root-first: each leg targets its parent branch.
            let mut created = Vec::new();
            for leg in &stack.legs {
                if p.head.as_ref().is_some_and(|h| *h != leg.branch) {
                    continue;
                }
                if leg.pr_number.is_some() && p.head.is_none() {
                    continue;
                }
                let new = NewPr {
                    title: p
                        .title
                        .clone()
                        .filter(|_| p.head.is_some())
                        .unwrap_or_else(|| leg.branch.clone()),
                    body: p.body.clone().unwrap_or_default(),
                    head: leg.branch.clone(),
                    base: leg.parent_branch.clone(),
                    draft: p.draft,
                };
                let cid = p.command_id.as_ref().map(|c| format!("{c}:{}", leg.branch));
                created.push(self.create_one_pr(
                    principal,
                    &account,
                    p.sel.project_id.as_deref(),
                    p.sel.run_id.as_deref(),
                    &repo,
                    new,
                    Some((stack.stack_id.clone(), leg.branch.clone())),
                    cid,
                    p.confirmed,
                )?);
            }
            return Ok(json!({"stack_id": stack.stack_id, "created": created}));
        }
        let repo = p
            .repo
            .clone()
            .ok_or_else(|| ConnectorError::invalid("`repo` is required"))?;
        validate_repo(&repo)?;
        let (Some(head), Some(base)) = (p.head.clone(), p.base.clone()) else {
            return Err(ConnectorError::invalid(
                "`head` and `base` are required without `stack_id`",
            ));
        };
        crate::stack::validate_branch(&head)?;
        crate::stack::validate_branch(&base)?;
        let new = NewPr {
            title: p.title.clone().unwrap_or_else(|| head.clone()),
            body: p.body.clone().unwrap_or_default(),
            head,
            base,
            draft: p.draft,
        };
        self.create_one_pr(
            principal,
            &account,
            p.sel.project_id.as_deref(),
            p.sel.run_id.as_deref(),
            &repo,
            new,
            None,
            p.command_id,
            p.confirmed,
        )
    }

    /// Fresh PR read (falls back to the cache when offline).
    pub(crate) fn fetch_pr(
        &self,
        account: &Account,
        repo: &str,
        number: u64,
        project_id: Option<&str>,
        run_id: Option<&str>,
    ) -> Result<(PullRequest, bool)> {
        let forge = forge_of(account)?;
        let proof = self.guard_repo_access(
            account,
            project_id,
            run_id,
            repo,
            None,
            "forge.pr.read",
            AccessKind::Read,
        )?;
        match self.with_api(account, None, proof, |api| forge.get_pr(api, repo, number)) {
            Ok(pr) => {
                let now = tamma_core::now_rfc3339();
                self.tx(|tx| {
                    upsert_pr(tx, &account.account_id, repo, &pr, &now)?;
                    Ok(())
                })?;
                Ok((pr, false))
            }
            Err(e) if e.stable_code() == Some(codes::OFFLINE) => {
                let cached = self.read(|c| load_pr(c, &account.account_id, repo, number))?;
                cached.map(|(pr, _)| (pr, true)).ok_or(e)
            }
            Err(e) => Err(e),
        }
    }

    pub(super) fn pr_read(&self, raw: Value) -> Result<Value> {
        let p: PrRef = parse(raw)?;
        validate_repo(&p.repo)?;
        let number = p
            .number
            .ok_or_else(|| ConnectorError::invalid("`number` is required"))?;
        let account = self.resolve(&p.sel, "forge")?;
        let (pr, stale) = self.fetch_pr(
            &account,
            &p.repo,
            number,
            p.sel.project_id.as_deref(),
            p.sel.run_id.as_deref(),
        )?;
        let checks = self.read(|c| cached_checks(c, &account.account_id, &p.repo, &pr.head_sha))?;
        let runs: Vec<CheckRun> = checks.iter().map(|(c, _, _)| c.clone()).collect();
        Ok(json!({
            "pr": pr_json(&pr),
            "stale": stale,
            "readiness": {"blockers": readiness(&pr, &runs, &pr.head_sha)},
            "capabilities": forge_of(&account)?.capabilities(),
        }))
    }

    pub(super) fn pr_list(&self, raw: Value) -> Result<Value> {
        let p: PrRef = parse(raw)?;
        validate_repo(&p.repo)?;
        let account = self.resolve(&p.sel, "forge")?;
        let proof = self.guard_repo_access(
            &account,
            p.sel.project_id.as_deref(),
            p.sel.run_id.as_deref(),
            &p.repo,
            None,
            "forge.pr.list",
            AccessKind::Read,
        )?;
        let mut stale = false;
        if p.refresh.unwrap_or(true) {
            match self.sync_repo_with_proof(&account, &p.repo, proof) {
                Ok(_) => {}
                Err(e) if e.stable_code() == Some(codes::OFFLINE) => stale = true,
                Err(e) => return Err(e),
            }
        }
        let prs = self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT number FROM cached_prs WHERE account_id = ?1 AND repo = ?2 AND tombstone = 0
                 AND (?3 IS NULL OR state = ?3) ORDER BY number",
            )?;
            let numbers: Vec<i64> = stmt
                .query_map(params![account.account_id, p.repo, p.state], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let mut out = Vec::new();
            for n in numbers {
                if let Some((pr, observed)) = load_pr(
                    c,
                    &account.account_id,
                    &p.repo,
                    u64::try_from(n).unwrap_or(0),
                )? {
                    let mut v = pr_json(&pr);
                    v["observed_at"] = json!(observed);
                    out.push(v);
                }
            }
            Ok(out)
        })?;
        let freshness = self.read(|c| {
            crate::cache::freshness(
                c,
                &account.account_id,
                &format!("repo:{}", p.repo),
                self.stale_after(),
            )
        })?;
        Ok(
            json!({"prs": prs, "stale": stale || freshness["stale"].as_bool().unwrap_or(true), "freshness": freshness}),
        )
    }

    /// Refreshes every PR of a repository into the cache.
    pub(crate) fn sync_repo(&self, account: &Account, repo: &str, sel: &Sel) -> Result<Value> {
        let proof = self.guard_repo_access(
            account,
            sel.project_id.as_deref(),
            sel.run_id.as_deref(),
            repo,
            None,
            "connector.sync.run",
            AccessKind::Read,
        )?;
        self.sync_repo_with_proof(account, repo, proof)
    }

    fn sync_repo_with_proof(
        &self,
        account: &Account,
        repo: &str,
        proof: super::RepoGuardProof,
    ) -> Result<Value> {
        let forge = forge_of(account)?;
        let prs = self.with_api(account, None, proof, |api| forge.list_prs(api, repo))?;
        let now = tamma_core::now_rfc3339();
        let resource = format!("repo:{repo}");
        let n = prs.len();
        self.tx(|tx| {
            let mut changed = 0;
            for pr in &prs {
                if upsert_pr(tx, &account.account_id, repo, pr, &now)? {
                    changed += 1;
                }
            }
            crate::cache::commit_cursor(tx, &account.account_id, &resource, "pull_requests", None, "complete", None, 0, &now)?;
            ev(
                "CONNECTOR.SYNC.COMMITTED",
                json!({"account_id": account.account_id, "resource": resource,
                       "streams": {"pull_requests": n}, "changed": changed, "partial": false, "status": "committed"}),
            )
            .tag("accountId", &account.account_id)
            .tag("repo", repo)
            .emit(tx)?;
            Ok(())
        })?;
        Ok(json!({"resource": resource, "pull_requests": n}))
    }

    pub(super) fn pr_review(&self, raw: Value, principal: &str) -> Result<Value> {
        let raw_params = raw.clone();
        let p: ReviewParams = parse(raw)?;
        validate_repo(&p.repo)?;
        validate_sha("commit_sha", &p.commit_sha)?;
        let account = self.resolve(&p.sel, "forge")?;
        let forge = forge_of(&account)?;
        account.require_writable(if p.comments.is_empty() {
            "pull_requests"
        } else {
            "review_inline"
        })?;
        let write_proof = self.guard_repo_access(
            &account,
            p.sel.project_id.as_deref(),
            p.sel.run_id.as_deref(),
            &p.repo,
            None,
            "forge.pr.review",
            AccessKind::Write,
        )?;
        // Reviewed-head guard before anything is published.
        let (pr, _) = self.fetch_pr(
            &account,
            &p.repo,
            p.number,
            p.sel.project_id.as_deref(),
            p.sel.run_id.as_deref(),
        )?;
        if pr.head_sha != p.commit_sha {
            return Err(ConnectorError::conflict(
                codes::STALE_ANCHOR,
                "the pull request head moved since this review was drafted; re-anchor the comments",
            )
            .with_detail(json!({"reviewed_head": p.commit_sha, "current_head": pr.head_sha})));
        }
        let review = ReviewSubmission {
            event: p.event,
            body: p.body.clone(),
            commit_sha: p.commit_sha.clone(),
            base_sha: p.base_sha.clone(),
            comments: p.comments.clone(),
        };
        let target = format!("pr:{}:{}:{}", account.account_id, p.repo, p.number);
        let account_id = account.account_id.clone();
        let repo = p.repo.clone();
        let number = p.number;
        let mut write_proof = Some(write_proof);
        self.mutate(
            Mutation {
                scope: "forge.pr.review",
                principal,
                command_id: p.command_id.clone(),
                params: &raw_params,
                action_key: "effect:external.message.send",
                confirmed: p.confirmed,
                account: &account,
                target,
                metadata: None,
            },
            || {
                let proof = write_proof
                    .take()
                    .ok_or_else(|| ConnectorError::internal("missing repo guard proof"))?;
                let result = self.with_api(&account, None, proof, |api| {
                    forge.review(api, &repo, number, &review)
                })?;
                let response = json!({"review": result});
                let commit: Commit = Box::new(move |tx| {
                    ev(
                        "PR.REVIEW.POSTED",
                        json!({"account_id": account_id, "repo": repo, "number": number,
                               "review_id": result.id, "state": result.state, "commit_sha": result.commit_sha,
                               "inline_comments": result.comment_ids.len()}),
                    )
                    .tag("accountId", &account_id)
                    .tag("repo", &repo)
                    .emit(tx)
                });
                Ok((response, commit))
            },
        )
    }

    pub(super) fn pr_respond(&self, raw: Value, principal: &str) -> Result<Value> {
        let raw_params = raw.clone();
        let p: RespondParams = parse(raw)?;
        validate_repo(&p.repo)?;
        crate::ids::validate_remote_id("thread_id", &p.thread_id)?;
        let account = self.resolve(&p.sel, "forge")?;
        let forge = forge_of(&account)?;
        account.require_writable(if p.resolve {
            "review_resolve"
        } else {
            "review_reply"
        })?;
        let reply = Reply {
            thread_id: p.thread_id.clone(),
            body: p.body.clone(),
            resolve: p.resolve,
        };
        let target = format!("thread:{}:{}:{}", account.account_id, p.repo, p.thread_id);
        let account_id = account.account_id.clone();
        let (repo, number) = (p.repo.clone(), p.number);
        let write_proof = self.guard_repo_access(
            &account,
            p.sel.project_id.as_deref(),
            p.sel.run_id.as_deref(),
            &p.repo,
            None,
            "forge.pr.respond",
            AccessKind::Write,
        )?;
        let mut write_proof = Some(write_proof);
        self.mutate(
            Mutation {
                scope: "forge.pr.respond",
                principal,
                command_id: p.command_id.clone(),
                params: &raw_params,
                action_key: "effect:external.message.send",
                confirmed: p.confirmed,
                account: &account,
                target,
                metadata: None,
            },
            || {
                let proof = write_proof
                    .take()
                    .ok_or_else(|| ConnectorError::internal("missing repo guard proof"))?;
                let r = self.with_api(&account, None, proof, |api| {
                    forge.reply(api, &repo, number, &reply)
                })?;
                let response = json!({"reply": r});
                let thread = reply.thread_id.clone();
                let commit: Commit = Box::new(move |tx| {
                    ev(
                        "PR.REPLY.POSTED",
                        json!({"account_id": account_id, "repo": repo, "number": number,
                               "thread_id": thread, "comment_id": r.id, "resolved": r.resolved}),
                    )
                    .tag("accountId", &account_id)
                    .tag("repo", &repo)
                    .emit(tx)
                });
                Ok((response, commit))
            },
        )
    }

    /// Whether this computer's connector opened pull request `number` of `repo` with
    /// `account_id`: a `forge.pr.create` it recorded that created the pull request (see
    /// [`Self::own_pr_branches`]).
    pub fn pr_created_here(&self, account_id: &str, repo: &str, number: u64) -> Result<bool> {
        Ok(self.own_pr_branches(account_id, repo, number)?.is_some())
    }

    /// The `(head, base)` branches pull request `number` of `repo` was opened with, when this
    /// computer's connector opened it with `account_id`: a `forge.pr.create` receipt that
    /// names the pull request and did not adopt it. A pull request found already open on the
    /// branches (`reconciled`) may be someone else's, so it does not count, nor does a
    /// create whose reply was lost and was later settled by finding the pull request.
    fn own_pr_branches(
        &self,
        account_id: &str,
        repo: &str,
        number: u64,
    ) -> Result<Option<(String, String)>> {
        let prefix = format!("pr:{account_id}:{repo}:");
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT m.target, r.response FROM receipts r
                 JOIN outbox_mutations m ON m.scope = r.scope AND m.command_id = r.command_id
                 WHERE r.scope = 'forge.pr.create' AND m.account_id = ?1
                   AND substr(m.target, 1, length(?2)) = ?2",
            )?;
            let rows = stmt
                .query_map(params![account_id, prefix], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(rows.into_iter().find_map(|(target, response)| {
                let v = serde_json::from_str::<Value>(&response).ok()?;
                if v["pr"]["number"].as_u64() != Some(number)
                    || v["reconciled"].as_bool() != Some(false)
                {
                    return None;
                }
                // `pr:{account}:{repo}:{head}:{base}`; a branch name has no `:`.
                let (head, base) = target.get(prefix.len()..)?.split_once(':')?;
                Some((head.to_owned(), base.to_owned()))
            }))
        })
    }

    /// Replaces one line of the description of a pull request this connector opened. Not an
    /// RPC method: only the workflow runtime calls it, after its own action gate allowed the
    /// edit (`forge.pr.edit`, which covers the run's own pull request only).
    ///
    /// `replace.from` must equal one whole line of the description (a trailing `\r` is
    /// ignored), exactly once. When no line equals it (already replaced, or changed by
    /// someone else) nothing is written and `changed` is false. The description is read
    /// again just before the write, and the write is refused when it moved meanwhile.
    pub fn workflow_pr_edit(&self, raw: Value) -> Result<Value> {
        self.pr_edit(raw, "workflow")
    }

    /// Takes labels off and puts existing labels on a pull request. Not an RPC method: only
    /// the workflow runtime calls it, after its own action gate allowed it (`forge.pr.label`).
    /// A label the repository does not have is refused (never created); labels compare
    /// without case; labels someone else put on stay.
    pub fn workflow_pr_labels(&self, raw: Value) -> Result<Value> {
        self.pr_labels(raw, "workflow")
    }

    fn pr_edit(&self, raw: Value, principal: &str) -> Result<Value> {
        let raw_params = raw.clone();
        let p: PrEditParams = parse(raw)?;
        validate_repo(&p.repo)?;
        validate_line("replace.from", &p.replace.from)?;
        validate_line("replace.to", &p.replace.to)?;
        if p.replace.from.trim().is_empty() || p.replace.from == p.replace.to {
            return Err(ConnectorError::invalid(
                "`replace.from` must be a non-empty line that differs from `replace.to`",
            ));
        }
        let account = self.resolve(&p.sel, "forge")?;
        let forge = forge_of(&account)?;
        account.require_writable("pull_requests")?;
        let not_own = || {
            ConnectorError::conflict(
                codes::NOT_OWN_PR,
                "Tamma did not open this pull request; its description is not Tamma's to edit",
            )
        };
        let (head, base) = self
            .own_pr_branches(&account.account_id, &p.repo, p.number)?
            .ok_or_else(not_own)?;
        self.guard_repo_access(
            &account,
            p.sel.project_id.as_deref(),
            p.sel.run_id.as_deref(),
            &p.repo,
            None,
            "forge.pr.edit",
            AccessKind::Write,
        )?;
        let target = format!("pr:{}:{}:{}", account.account_id, p.repo, p.number);
        let account_id = account.account_id.clone();
        let (repo, number) = (p.repo.clone(), p.number);
        self.mutate(
            Mutation {
                scope: "forge.pr.edit",
                principal,
                command_id: p.command_id.clone(),
                params: &raw_params,
                action_key: "forge.pr.edit",
                confirmed: p.confirmed,
                account: &account,
                target,
                metadata: Some(json!({"repo": repo, "number": number})),
            },
            || {
                let read = || {
                    let proof = self.guard_repo_access(
                        &account,
                        p.sel.project_id.as_deref(),
                        p.sel.run_id.as_deref(),
                        &repo,
                        None,
                        "forge.pr.edit",
                        AccessKind::Write,
                    )?;
                    self.with_api(&account, None, proof, |api| {
                        forge.get_pr(api, &repo, number)
                    })
                };
                let pr = read()?;
                // The number alone is not enough: the live pull request must still be the
                // one Tamma opened, on the same branches and by the bound account.
                // The sign-in name as issues.rs reads it; a blank one matches no author.
                let own = account.principal_login.trim();
                let by_account = !own.is_empty()
                    && pr
                        .author
                        .as_deref()
                        .is_some_and(|a| a.trim().eq_ignore_ascii_case(own));
                if !by_account || pr.head_ref != head || pr.base_ref != base {
                    return Err(not_own());
                }
                let Some(body) = replace_whole_line(&pr.body, &p.replace.from, &p.replace.to)?
                else {
                    let response = json!({"pr": pr_json(&pr), "changed": false});
                    let commit: Commit = Box::new(|_| Ok(()));
                    return Ok((response, commit));
                };
                // Narrow the window between this read and the write: a description that
                // moved since it was read is not overwritten.
                let again = read()?;
                if again.updated_at != pr.updated_at || again.body != pr.body {
                    return Err(ConnectorError::conflict(
                        codes::PR_CHANGED,
                        "the pull request changed while it was being edited; nothing was written",
                    ));
                }
                let update = PrUpdate {
                    body: Some(body),
                    ..PrUpdate::default()
                };
                let proof = self.guard_repo_access(
                    &account,
                    p.sel.project_id.as_deref(),
                    p.sel.run_id.as_deref(),
                    &repo,
                    None,
                    "forge.pr.edit",
                    AccessKind::Write,
                )?;
                let pr = self.with_api(&account, None, proof, |api| {
                    forge.update_pr(api, &repo, number, &update)
                })?;
                let response = json!({"pr": pr_json(&pr), "changed": true});
                let commit: Commit = Box::new(move |tx| {
                    upsert_pr(tx, &account_id, &repo, &pr, &tamma_core::now_rfc3339())?;
                    Ok(())
                });
                Ok((response, commit))
            },
        )
    }

    fn pr_labels(&self, raw: Value, principal: &str) -> Result<Value> {
        let raw_params = raw.clone();
        let p: PrLabelsParams = parse(raw)?;
        validate_repo(&p.repo)?;
        validate_labels("add", &p.add)?;
        validate_labels("remove", &p.remove)?;
        if p.add.is_empty() && p.remove.is_empty() {
            return Err(ConnectorError::invalid("pass `add` or `remove`"));
        }
        let account = self.resolve(&p.sel, "forge")?;
        let forge = forge_of(&account)?;
        account.require_writable("pull_requests")?;
        self.guard_repo_access(
            &account,
            p.sel.project_id.as_deref(),
            p.sel.run_id.as_deref(),
            &p.repo,
            None,
            "forge.pr.labels",
            AccessKind::Write,
        )?;
        let target = format!("pr:{}:{}:{}", account.account_id, p.repo, p.number);
        let (repo, number) = (p.repo.clone(), p.number);
        self.mutate(
            Mutation {
                scope: "forge.pr.labels",
                principal,
                command_id: p.command_id.clone(),
                params: &raw_params,
                action_key: "forge.pr.label",
                confirmed: p.confirmed,
                account: &account,
                target,
                metadata: Some(json!({"repo": repo, "number": number})),
            },
            || {
                let api = |f: &dyn Fn(&crate::http::Api<'_>) -> Result<Vec<String>>| {
                    let proof = self.guard_repo_access(
                        &account,
                        p.sel.project_id.as_deref(),
                        p.sel.run_id.as_deref(),
                        &repo,
                        None,
                        "forge.pr.labels",
                        AccessKind::Write,
                    )?;
                    self.with_api(&account, None, proof, |a| f(a))
                };
                let had = api(&|a| forge.pr_labels(a, &repo, number))?;
                let on =
                    |labels: &[String], l: &str| labels.iter().any(|h| h.eq_ignore_ascii_case(l));
                let to_add: Vec<String> = p.add.iter().filter(|l| !on(&had, l)).cloned().collect();
                let to_remove: Vec<&String> = p.remove.iter().filter(|l| on(&had, l)).collect();
                if to_add.is_empty() && to_remove.is_empty() {
                    let response = json!({"labels": had, "changed": false});
                    let commit: Commit = Box::new(|_| Ok(()));
                    return Ok((response, commit));
                }
                // GitHub creates a missing label when it is put on: never here.
                for l in &to_add {
                    let proof = self.guard_repo_access(
                        &account,
                        p.sel.project_id.as_deref(),
                        p.sel.run_id.as_deref(),
                        &repo,
                        None,
                        "forge.pr.labels",
                        AccessKind::Write,
                    )?;
                    if !self.with_api(&account, None, proof, |a| {
                        forge.repo_label_exists(a, &repo, l)
                    })? {
                        return Err(ConnectorError::conflict(
                            codes::LABEL_MISSING,
                            "the repository has no such label; none was created",
                        ));
                    }
                }
                let mut labels = had;
                // Once something was written, a refused step leaves the swap half done (both
                // labels on): that is retried, and the next pass finishes it.
                let mut wrote = false;
                if !to_add.is_empty() {
                    labels = api(&|a| forge.add_pr_labels(a, &repo, number, &to_add))?;
                    if !to_add.iter().all(|l| on(&labels, l)) {
                        return Err(ConnectorError::coded(
                            tamma_core::ErrorCode::Internal,
                            codes::UNCERTAIN,
                            "the provider did not report the label as added",
                        ));
                    }
                    wrote = true;
                }
                for l in to_remove {
                    labels =
                        match api(&|a| forge.remove_pr_label(a, &repo, number, l)) {
                            Ok(labels) => labels,
                            Err(_) if wrote => return Err(ConnectorError::coded(
                                tamma_core::ErrorCode::Internal,
                                codes::UNCERTAIN,
                                "a label was changed but another could not be removed; try again",
                            )),
                            Err(e) => return Err(e),
                        };
                    if on(&labels, l) {
                        return Err(ConnectorError::coded(
                            tamma_core::ErrorCode::Internal,
                            codes::UNCERTAIN,
                            "the provider did not report the label as removed",
                        ));
                    }
                    wrote = true;
                }
                let response = json!({"labels": labels, "changed": true});
                let commit: Commit = Box::new(|_| Ok(()));
                Ok((response, commit))
            },
        )
    }

    /// Fresh checks for a head: cached with attempt numbers, change events emitted.
    pub(crate) fn refresh_checks(
        &self,
        account: &Account,
        repo: &str,
        sha: &str,
        project_id: Option<&str>,
        run_id: Option<&str>,
    ) -> Result<(Vec<CachedCheck>, bool)> {
        let forge = forge_of(account)?;
        let proof = self.guard_repo_access(
            account,
            project_id,
            run_id,
            repo,
            None,
            "forge.ci.checks",
            AccessKind::Read,
        )?;
        let stale = match self.with_api(account, None, proof, |api| forge.checks(api, repo, sha)) {
            Ok(runs) => {
                let now = tamma_core::now_rfc3339();
                self.tx(|tx| {
                    let changed = ingest_checks(tx, &account.account_id, repo, &runs, &now)?;
                    for (c, attempt) in changed {
                        ev(
                            "CI.ATTEMPT.CHANGED",
                            json!({"account_id": account.account_id, "repo": repo, "head_sha": c.head_sha,
                                   "check_id": c.check_id, "name": c.name, "attempt": attempt,
                                   "status": c.status, "conclusion": c.conclusion, "provider": c.provider}),
                        )
                        .tag("accountId", &account.account_id)
                        .tag("repo", repo)
                        .emit(tx)?;
                    }
                    Ok(())
                })?;
                false
            }
            Err(e) if e.stable_code() == Some(codes::OFFLINE) => true,
            Err(e) => return Err(e),
        };
        Ok((
            self.read(|c| cached_checks(c, &account.account_id, repo, sha))?,
            stale,
        ))
    }

    pub(super) fn ci_checks(&self, raw: Value) -> Result<Value> {
        let p: PrRef = parse(raw)?;
        validate_repo(&p.repo)?;
        let account = self.resolve(&p.sel, "forge")?;
        let (sha, pr) = match (p.number, &p.sha) {
            (Some(n), _) => {
                let (pr, _) = self.fetch_pr(
                    &account,
                    &p.repo,
                    n,
                    p.sel.project_id.as_deref(),
                    p.sel.run_id.as_deref(),
                )?;
                (pr.head_sha.clone(), Some(pr))
            }
            (None, Some(sha)) => {
                validate_sha("sha", sha)?;
                (sha.clone(), None)
            }
            (None, None) => return Err(ConnectorError::invalid("pass `number` or `sha`")),
        };
        let (rows, stale) = self.refresh_checks(
            &account,
            &p.repo,
            &sha,
            p.sel.project_id.as_deref(),
            p.sel.run_id.as_deref(),
        )?;
        let runs: Vec<CheckRun> = rows.iter().map(|(c, _, _)| c.clone()).collect();
        let latest: Vec<Value> = latest_attempts(&runs)
            .into_iter()
            .map(|c| {
                let attempt = rows
                    .iter()
                    .find(|(r, _, _)| r.check_id == c.check_id)
                    .map_or(1, |(_, a, _)| *a);
                check_json(c, attempt)
            })
            .collect();
        let mut out = json!({
            "head_sha": sha,
            "stale": stale,
            "checks": rows.iter().map(|(c, a, _)| check_json(c, *a)).collect::<Vec<_>>(),
            "latest": latest,
        });
        if let Some(pr) = pr {
            let blockers = readiness(&pr, &runs, &pr.head_sha);
            out["readiness"] = json!({"ready": blockers.is_empty(), "blockers": blockers});
        }
        Ok(out)
    }

    pub(super) fn ci_logs(&self, raw: Value) -> Result<Value> {
        let p: LogParams = parse(raw)?;
        validate_repo(&p.repo)?;
        validate_job(&p.job_id)?;
        let account = self.resolve(&p.sel, "forge")?;
        let forge = forge_of(&account)?;
        if !forge.capabilities().ci_logs {
            return Err(crate::forge::unsupported(account.kind, "CI job logs"));
        }
        let proof = self.guard_repo_access(
            &account,
            p.sel.project_id.as_deref(),
            p.sel.run_id.as_deref(),
            &p.repo,
            None,
            "forge.ci.logs",
            AccessKind::Read,
        )?;
        let full = self.with_api(&account, None, proof, |api| {
            forge.job_log(api, &p.repo, &p.job_id)
        })?;
        // Signed URLs and credentials never leave the daemon.
        let text = tamma_core::redact::redact(&full);
        let total = text.len();
        let max = p.max_bytes.unwrap_or(LOG_SLICE).clamp(1, LOG_SLICE_MAX);
        let requested = p.offset.unwrap_or(0);
        let (start, reset) = if requested > total {
            (0, true)
        } else {
            (requested, false)
        };
        let mut start = start;
        while start < total && !text.is_char_boundary(start) {
            start += 1;
        }
        let mut end = (start + max).min(total);
        while end > start && !text.is_char_boundary(end) {
            end -= 1;
        }
        let attempt: Option<i64> = self.read(|c| {
            Ok(c.query_row(
                "SELECT attempt FROM cached_ci_checks WHERE account_id = ?1 AND repo = ?2 AND check_id = ?3",
                params![account.account_id, p.repo, p.job_id],
                |r| r.get(0),
            )
            .optional()?)
        })?;
        Ok(json!({
            "job_id": p.job_id,
            "attempt": attempt,
            "offset": start,
            "next_offset": end,
            "total_bytes": total,
            "eof": end >= total,
            "reset": reset,
            "data": &text[start..end],
        }))
    }

    pub(super) fn ci_rerun(&self, raw: Value, principal: &str) -> Result<Value> {
        let raw_params = raw.clone();
        let p: RerunParams = parse(raw)?;
        validate_repo(&p.repo)?;
        validate_job(&p.job_id)?;
        let account = self.resolve(&p.sel, "forge")?;
        let forge = forge_of(&account)?;
        account.require_writable("ci_rerun_job")?;
        let cached: Option<(String, String, i64, bool)> = self.read(|c| {
            Ok(c.query_row(
                "SELECT name, head_sha, attempt, rerunnable FROM cached_ci_checks
                 WHERE account_id = ?1 AND repo = ?2 AND check_id = ?3",
                params![account.account_id, p.repo, p.job_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?)
        })?;
        let (name, head, attempt, rerunnable) = cached.ok_or_else(|| {
            ConnectorError::not_found("unknown job; refresh forge.ci.checks first")
        })?;
        if !rerunnable {
            return Err(ConnectorError::unsupported(
                "this check is reported by an external provider; rerun it there",
            ));
        }
        let target = format!("job:{}:{}:{}", account.account_id, p.repo, p.job_id);
        let account_id = account.account_id.clone();
        let repo = p.repo.clone();
        let job = p.job_id.clone();
        let write_proof = self.guard_repo_access(
            &account,
            p.sel.project_id.as_deref(),
            p.sel.run_id.as_deref(),
            &p.repo,
            None,
            "forge.ci.rerun",
            AccessKind::Write,
        )?;
        let mut write_proof = Some(write_proof);
        self.mutate(
            Mutation {
                scope: "forge.ci.rerun",
                principal,
                command_id: p.command_id.clone(),
                params: &raw_params,
                action_key: "effect:ci.run.trigger",
                confirmed: p.confirmed,
                account: &account,
                target,
                metadata: None,
            },
            || {
                let proof = write_proof
                    .take()
                    .ok_or_else(|| ConnectorError::internal("missing repo guard proof"))?;
                self.with_api(&account, None, proof, |api| {
                    forge.rerun_job(api, &repo, &job)
                })?;
                let response = json!({"requested": true, "job_id": job, "name": name, "head_sha": head, "previous_attempt": attempt});
                let commit: Commit = Box::new(move |tx| {
                    ev(
                        "CI.RERUN.REQUESTED",
                        json!({"account_id": account_id, "repo": repo, "job_id": job, "name": name,
                               "head_sha": head, "previous_attempt": attempt}),
                    )
                    .tag("accountId", &account_id)
                    .tag("repo", &repo)
                    .emit(tx)
                });
                Ok((response, commit))
            },
        )
    }

    /// Guarded merge of one PR: fresh readiness, provider-enforced expected head.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn merge_one(
        &self,
        principal: &str,
        account: &Account,
        project_id: Option<&str>,
        run_id: Option<&str>,
        repo: &str,
        number: u64,
        expected_head_sha: &str,
        strategy: MergeStrategy,
        command_id: Option<String>,
        confirmed: bool,
        fault_point: &'static str,
    ) -> Result<Value> {
        let forge = forge_of(account)?;
        account.require_writable("merge")?;
        let write_proof = self.guard_repo_access(
            account,
            project_id,
            run_id,
            repo,
            None,
            "forge.pr.merge",
            AccessKind::Write,
        )?;
        let account_id = account.account_id.clone();
        let params = json!({"repo": repo, "number": number, "expected_head_sha": expected_head_sha, "strategy": strategy, "account_id": account_id});
        if let Some(cid) = command_id.as_deref() {
            if let Some(replayed) =
                self.replay_or_validate_forge_command("forge.pr.merge", cid, &params)?
            {
                // A receipt an earlier version kept for an answer that merged nothing is not
                // a merge either.
                if replayed["merged"] != true {
                    return Err(ConnectorError::conflict(
                        codes::NOT_MERGEABLE,
                        "the provider answered without merging the pull request",
                    ));
                }
                return Ok(replayed);
            }
        }
        let (pr, stale) = self.fetch_pr(account, repo, number, project_id, run_id)?;
        if stale {
            return Err(ConnectorError::coded(
                tamma_core::ErrorCode::Internal,
                codes::OFFLINE,
                "merge readiness needs a fresh provider observation",
            ));
        }
        if pr.merged {
            // A merge of another head is not the reviewed change landing.
            if pr.head_sha != expected_head_sha {
                return Err(ConnectorError::conflict(
                    codes::HEAD_MISMATCH,
                    "the pull request was merged at a different head than the one reviewed",
                )
                .with_detail(
                    json!({"expected_head_sha": expected_head_sha, "merged_head_sha": pr.head_sha}),
                ));
            }
            // Positive reconciliation: an earlier (possibly lost) merge already landed.
            return Ok(
                json!({"merged": true, "already_merged": true, "merge_sha": pr.merge_sha, "expected_head_sha": expected_head_sha, "pr": pr_json(&pr)}),
            );
        }
        let (rows, _) = self.refresh_checks(account, repo, &pr.head_sha, project_id, run_id)?;
        let runs: Vec<CheckRun> = rows.iter().map(|(c, _, _)| c.clone()).collect();
        let blockers = readiness(&pr, &runs, expected_head_sha);
        self.tx(|tx| {
            ev(
                "PR.READINESS.CHANGED",
                json!({"account_id": account_id, "repo": repo, "number": number, "head_sha": pr.head_sha,
                       "expected_head_sha": expected_head_sha, "ready": blockers.is_empty(), "blockers": blockers}),
            )
            .tag("accountId", &account_id)
            .tag("repo", repo)
            .emit(tx)
        })?;
        if !blockers.is_empty() {
            let code = if blockers.iter().any(|b| b == "head_mismatch") {
                codes::HEAD_MISMATCH
            } else {
                codes::NOT_READY
            };
            return Err(ConnectorError::conflict(
                code,
                format!("pull request #{number} is not ready to merge"),
            )
            .with_detail(json!({"blockers": blockers, "head_sha": pr.head_sha})));
        }
        let target = format!("pr:{account_id}:{repo}:{number}");
        let metadata = Some(json!({
            "repo": repo,
            "number": number,
            "expected_head_sha": expected_head_sha,
            "strategy": strategy,
            "project_id": project_id,
            "run_id": run_id,
        }));
        let repo_s = repo.to_owned();
        let expected = expected_head_sha.to_owned();
        let mut write_proof = Some(write_proof);
        self.mutate(
            Mutation {
                scope: "forge.pr.merge",
                principal,
                command_id,
                params: &params,
                action_key: "effect:forge.pr.merge",
                confirmed,
                account,
                target,
                metadata,
            },
            move || {
                let proof = write_proof
                    .take()
                    .ok_or_else(|| ConnectorError::internal("missing repo guard proof"))?;
                let outcome = self.with_api(account, None, proof, |api| {
                    forge.merge(api, &repo_s, number, &expected, strategy)
                })?;
                // Only the provider's own "merged" counts: an answer that merged nothing is a
                // refusal, never a settled merge.
                if !outcome.merged {
                    return Err(ConnectorError::conflict(
                        codes::NOT_MERGEABLE,
                        "the provider answered without merging the pull request",
                    ));
                }
                if self.faults().hit(fault_point) {
                    return Err(ConnectorError::coded(
                        tamma_core::ErrorCode::Internal,
                        codes::UNCERTAIN,
                        "simulated crash after the merge was dispatched",
                    ));
                }
                let response = json!({"merged": outcome.merged, "merge_sha": outcome.sha, "expected_head_sha": expected});
                let commit: Commit = Box::new(move |tx| {
                    let now = tamma_core::now_rfc3339();
                    tx.execute(
                        "UPDATE cached_prs SET merged = 1, state = 'merged', merge_sha = ?4, observed_at = ?5
                         WHERE account_id = ?1 AND repo = ?2 AND number = ?3",
                        params![account_id, repo_s, number as i64, outcome.sha, now],
                    )?;
                    ev(
                        "PR.MERGE.SETTLED",
                        json!({"account_id": account_id, "repo": repo_s, "number": number,
                               "merged": outcome.merged, "merge_sha": outcome.sha,
                               "expected_head_sha": expected, "strategy": strategy.as_str()}),
                    )
                    .tag("accountId", &account_id)
                    .tag("repo", &repo_s)
                    .emit(tx)
                });
                Ok((response, commit))
            },
        )
    }

    pub(super) fn pr_merge(&self, raw: Value, principal: &str) -> Result<Value> {
        let p: MergeParams = parse(raw)?;
        validate_repo(&p.repo)?;
        validate_sha("expected_head_sha", &p.expected_head_sha)?;
        let account = self.resolve(&p.sel, "forge")?;
        self.merge_one(
            principal,
            &account,
            p.sel.project_id.as_deref(),
            p.sel.run_id.as_deref(),
            &p.repo,
            p.number,
            &p.expected_head_sha,
            p.strategy,
            p.command_id,
            p.confirmed,
            "forge.merge.after_dispatch",
        )
    }

    /// Reconciles a workflow forge effect (`forge.pr.create` or `forge.pr.merge`) by its
    /// stable `command_id` (`effect_key`). First checks settled receipts; if an earlier
    /// dispatch crashed, had an uncertain response, or was settled by an older version
    /// without a stored receipt, repairs/reconciles it durably into `receipts` before
    /// returning the authoritative result.
    pub fn reconcile_workflow_effect(&self, command_id: &str) -> Option<Value> {
        let receipt: Option<(String, String)> = self
            .read(|c| {
                Ok(c.query_row(
                    "SELECT scope, response FROM receipts
                     WHERE command_id = ?1 AND scope IN ('forge.pr.create', 'forge.pr.merge')
                     LIMIT 1",
                    [command_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?)
            })
            .ok()
            .flatten();
        if let Some((scope, raw)) = receipt {
            let val: Value = serde_json::from_str(&raw).ok()?;
            return Some(self.enrich_workflow_receipt(&scope, command_id, val));
        }

        let row = self.load_outbox_forge_row(None, command_id, true)?;
        let scope = row.scope.clone();
        let receipt = self.reconcile_outbox_row(command_id, row)?;
        Some(self.enrich_workflow_receipt(&scope, command_id, receipt))
    }

    /// Upgrade repair path for receiptless `settled` forge outbox rows written by older
    /// versions. Inserts a durable receipt when the settled effect can be unambiguously
    /// identified from `cached_prs` or the forge API.
    pub(super) fn repair_settled_forge_receipt(&self, scope: &str, command_id: &str) -> bool {
        let Some(row) = self.load_outbox_forge_row(Some(scope), command_id, false) else {
            return false;
        };
        if row.state != "settled" {
            return false;
        }
        self.reconcile_outbox_row(command_id, row).is_some()
    }

    fn load_outbox_forge_row(
        &self,
        scope: Option<&str>,
        command_id: &str,
        include_in_flight: bool,
    ) -> Option<OutboxForgeRow> {
        self.read(|c| {
            let row: Option<(String, String, String, String, String, Option<String>)> =
                match (scope, include_in_flight) {
                    (Some(s), false) => c
                        .query_row(
                            "SELECT scope, account_id, target, payload_digest, state, metadata
                             FROM outbox_mutations
                             WHERE scope = ?1 AND command_id = ?2 AND state = 'settled'
                             LIMIT 1",
                            params![s, command_id],
                            |r| {
                                Ok((
                                    r.get(0)?,
                                    r.get(1)?,
                                    r.get(2)?,
                                    r.get(3)?,
                                    r.get(4)?,
                                    r.get(5)?,
                                ))
                            },
                        )
                        .optional()?,
                    (Some(s), true) => c
                        .query_row(
                            "SELECT scope, account_id, target, payload_digest, state, metadata
                             FROM outbox_mutations
                             WHERE scope = ?1 AND command_id = ?2
                               AND state IN ('dispatched', 'uncertain', 'settled')
                             LIMIT 1",
                            params![s, command_id],
                            |r| {
                                Ok((
                                    r.get(0)?,
                                    r.get(1)?,
                                    r.get(2)?,
                                    r.get(3)?,
                                    r.get(4)?,
                                    r.get(5)?,
                                ))
                            },
                        )
                        .optional()?,
                    (None, _) => c
                        .query_row(
                            "SELECT scope, account_id, target, payload_digest, state, metadata
                             FROM outbox_mutations
                             WHERE command_id = ?1
                               AND scope IN ('forge.pr.create', 'forge.pr.merge')
                               AND state IN ('dispatched', 'uncertain', 'settled')
                             LIMIT 1",
                            [command_id],
                            |r| {
                                Ok((
                                    r.get(0)?,
                                    r.get(1)?,
                                    r.get(2)?,
                                    r.get(3)?,
                                    r.get(4)?,
                                    r.get(5)?,
                                ))
                            },
                        )
                        .optional()?,
                };
            Ok(row.map(
                |(scope, account_id, target, payload_digest, state, metadata_raw)| OutboxForgeRow {
                    scope,
                    account_id,
                    target,
                    payload_digest,
                    state,
                    metadata: metadata_raw.and_then(|raw| serde_json::from_str(&raw).ok()),
                },
            ))
        })
        .ok()
        .flatten()
    }

    fn enrich_workflow_receipt(&self, scope: &str, command_id: &str, mut val: Value) -> Value {
        let meta: Option<(String, String)> = self
            .read(|c| {
                Ok(c.query_row(
                    "SELECT account_id, target FROM outbox_mutations
                     WHERE scope = ?1 AND command_id = ?2",
                    params![scope, command_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?)
            })
            .ok()
            .flatten();
        if let Some(obj) = val.as_object_mut() {
            obj.insert("mode".into(), json!("github"));
            obj.insert("reconciled".into(), json!(true));
            if let Some(sha) = obj
                .get("expected_head_sha")
                .and_then(Value::as_str)
                .map(str::to_owned)
            {
                obj.entry("head".to_owned()).or_insert_with(|| json!(sha));
            }
            if let Some((account_id, target)) = meta {
                obj.entry("account_id".to_owned())
                    .or_insert_with(|| json!(account_id));
                if let Some((repo, tail)) = parse_pr_target(&account_id, &target) {
                    obj.entry("repo".to_owned()).or_insert_with(|| json!(repo));
                    if scope == "forge.pr.merge" {
                        if let Ok(number) = tail.parse::<u64>() {
                            obj.entry("pr_number".to_owned())
                                .or_insert_with(|| json!(number));
                            let cached: Option<(String, String)> = self
                                .read(|c| {
                                    Ok(c.query_row(
                                        "SELECT base_ref, head_sha FROM cached_prs
                                         WHERE account_id = ?1 AND repo = ?2 AND number = ?3",
                                        params![account_id, repo, number as i64],
                                        |r| Ok((r.get(0)?, r.get(1)?)),
                                    )
                                    .optional()?)
                                })
                                .ok()
                                .flatten();
                            if let Some((base_ref, head_sha)) = cached {
                                obj.entry("base".to_owned())
                                    .or_insert_with(|| json!(base_ref));
                                obj.entry("head".to_owned())
                                    .or_insert_with(|| json!(head_sha));
                            }
                        }
                    }
                }
            }
            if scope == "forge.pr.merge" {
                let pr_base = obj
                    .get("pr")
                    .and_then(|p| p.get("base_ref"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let pr_head = obj
                    .get("pr")
                    .and_then(|p| p.get("head_sha"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                if let Some(base_ref) = pr_base {
                    obj.entry("base".to_owned())
                        .or_insert_with(|| json!(base_ref));
                }
                if let Some(head_sha) = pr_head {
                    obj.entry("head".to_owned())
                        .or_insert_with(|| json!(head_sha));
                }
            }
        }
        val
    }

    fn reconcile_outbox_row(&self, command_id: &str, row: OutboxForgeRow) -> Option<Value> {
        let is_settled_repair = row.state == "settled";
        let (repo, tail) = parse_pr_target(&row.account_id, &row.target)?;
        let repo = repo.to_owned();
        let tail = tail.to_owned();

        match row.scope.as_str() {
            "forge.pr.merge" => {
                let number: u64 = tail.parse().ok()?;
                let pr = if is_settled_repair {
                    let cached = self
                        .read(|c| load_pr(c, &row.account_id, &repo, number))
                        .ok()
                        .flatten()
                        .map(|(pr, _)| pr)
                        .filter(|pr| pr.merged);
                    match cached {
                        Some(pr) => pr,
                        None => {
                            let account = self.require_account(&row.account_id).ok()?;
                            let proj = row
                                .metadata
                                .as_ref()
                                .and_then(|m| m.get("project_id"))
                                .and_then(Value::as_str);
                            let run = row
                                .metadata
                                .as_ref()
                                .and_then(|m| m.get("run_id"))
                                .and_then(Value::as_str);
                            let (pr, stale) =
                                self.fetch_pr(&account, &repo, number, proj, run).ok()?;
                            if stale || !pr.merged {
                                return None;
                            }
                            pr
                        }
                    }
                } else {
                    let account = self.require_account(&row.account_id).ok()?;
                    let proj = row
                        .metadata
                        .as_ref()
                        .and_then(|m| m.get("project_id"))
                        .and_then(Value::as_str);
                    let run = row
                        .metadata
                        .as_ref()
                        .and_then(|m| m.get("run_id"))
                        .and_then(Value::as_str);
                    let (pr, stale) = self.fetch_pr(&account, &repo, number, proj, run).ok()?;
                    if stale || !pr.merged {
                        return None;
                    }
                    pr
                };
                let expected_head = row
                    .metadata
                    .as_ref()
                    .and_then(|m| m.get("expected_head_sha"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| pr.head_sha.clone());
                // A merge of another head is not this command's merge.
                if pr.head_sha != expected_head {
                    return None;
                }
                let receipt_response = json!({
                    "merged": true,
                    "already_merged": true,
                    "merge_sha": pr.merge_sha,
                    "expected_head_sha": expected_head,
                    "pr": pr_json(&pr),
                });
                let response_text = serde_json::to_string(&receipt_response).ok()?;
                let now = tamma_core::now_rfc3339();
                let canonical = self
                    .tx(|tx| {
                        let inserted = tx.execute(
                            "INSERT INTO receipts (scope, command_id, digest, response, created_at)
                             VALUES (?1, ?2, ?3, ?4, ?5)
                             ON CONFLICT (scope, command_id) DO NOTHING",
                            params![
                                row.scope,
                                command_id,
                                row.payload_digest,
                                response_text,
                                now
                            ],
                        )?;
                        tx.execute(
                            "UPDATE outbox_mutations SET state = 'settled', updated_at = ?3
                             WHERE scope = ?1 AND command_id = ?2",
                            params![row.scope, command_id, now],
                        )?;
                        if inserted == 0 {
                            let existing_raw: String = tx.query_row(
                                "SELECT response FROM receipts
                                 WHERE scope = ?1 AND command_id = ?2",
                                params![row.scope, command_id],
                                |r| r.get(0),
                            )?;
                            Ok(serde_json::from_str(&existing_raw)?)
                        } else {
                            Ok(receipt_response)
                        }
                    })
                    .ok()?;
                Some(canonical)
            }
            "forge.pr.create" => {
                let (target_head, target_base) = parse_pr_create_tail(&tail);
                let head = row
                    .metadata
                    .as_ref()
                    .and_then(|m| m.get("head"))
                    .and_then(Value::as_str)
                    .unwrap_or(target_head)
                    .to_owned();
                let base = row
                    .metadata
                    .as_ref()
                    .and_then(|m| m.get("base"))
                    .and_then(Value::as_str)
                    .or(target_base)
                    .map(str::to_owned);
                let stack_val = row
                    .metadata
                    .as_ref()
                    .and_then(|m| m.get("stack"))
                    .cloned()
                    .unwrap_or(Value::Null);

                let pr = if is_settled_repair {
                    let cached_all = self
                        .read(|c| load_prs_for_head(c, &row.account_id, &repo, &head))
                        .ok()?;
                    let cached_matching: Vec<PullRequest> = cached_all
                        .into_iter()
                        .filter(|p| base.as_deref().is_none_or(|b| p.base_ref == b))
                        .collect();
                    if cached_matching.len() == 1 {
                        cached_matching.into_iter().next()?
                    } else if cached_matching.len() > 1 {
                        return None;
                    } else {
                        let account = self.require_account(&row.account_id).ok()?;
                        let proj = row
                            .metadata
                            .as_ref()
                            .and_then(|m| m.get("project_id"))
                            .and_then(Value::as_str);
                        let run = row
                            .metadata
                            .as_ref()
                            .and_then(|m| m.get("run_id"))
                            .and_then(Value::as_str);
                        let proof = self
                            .guard_repo_access(
                                &account,
                                proj,
                                run,
                                &repo,
                                None,
                                "forge.pr.list",
                                AccessKind::Read,
                            )
                            .ok()?;
                        let forge = forge_of(&account).ok()?;
                        let prs = self
                            .with_api(&account, None, proof, |api| forge.list_prs(api, &repo))
                            .ok()?;
                        select_pr_for_settled_create(prs, &head, base.as_deref())?
                    }
                } else {
                    let required_base = base.as_deref()?;
                    let account = self.require_account(&row.account_id).ok()?;
                    let proj = row
                        .metadata
                        .as_ref()
                        .and_then(|m| m.get("project_id"))
                        .and_then(Value::as_str);
                    let run = row
                        .metadata
                        .as_ref()
                        .and_then(|m| m.get("run_id"))
                        .and_then(Value::as_str);
                    let proof = self
                        .guard_repo_access(
                            &account,
                            proj,
                            run,
                            &repo,
                            None,
                            "forge.pr.list",
                            AccessKind::Read,
                        )
                        .ok()?;
                    let forge = forge_of(&account).ok()?;
                    let prs = self
                        .with_api(&account, None, proof, |api| forge.list_prs(api, &repo))
                        .ok()?;
                    select_open_pr_for_uncertain_create(prs, &head, required_base)?
                };

                let receipt_response = json!({
                    "pr": pr_json(&pr),
                    "reconciled": true,
                    "stack": stack_val,
                });
                let response_text = serde_json::to_string(&receipt_response).ok()?;
                let stack_link = stack_val.as_object().and_then(|o| {
                    Some((
                        o.get("stack_id")?.as_str()?.to_owned(),
                        o.get("branch")?.as_str()?.to_owned(),
                    ))
                });
                let now = tamma_core::now_rfc3339();
                let canonical = self
                    .tx(|tx| {
                        upsert_pr(tx, &row.account_id, &repo, &pr, &now)?;
                        if let Some((stack_id, branch)) = &stack_link {
                            tx.execute(
                                "UPDATE stack_legs SET pr_number = ?3
                                 WHERE stack_id = ?1 AND branch = ?2",
                                params![stack_id, branch, pr.number as i64],
                            )?;
                            tx.execute(
                                "UPDATE stacks SET account_id = ?2, forge_repo = ?3, updated_at = ?4
                                 WHERE stack_id = ?1",
                                params![stack_id, row.account_id, repo, now],
                            )?;
                        }
                        let inserted = tx.execute(
                            "INSERT INTO receipts (scope, command_id, digest, response, created_at)
                             VALUES (?1, ?2, ?3, ?4, ?5)
                             ON CONFLICT (scope, command_id) DO NOTHING",
                            params![
                                row.scope,
                                command_id,
                                row.payload_digest,
                                response_text,
                                now
                            ],
                        )?;
                        tx.execute(
                            "UPDATE outbox_mutations SET state = 'settled', updated_at = ?3
                             WHERE scope = ?1 AND command_id = ?2",
                            params![row.scope, command_id, now],
                        )?;
                        if inserted == 0 {
                            let existing_raw: String = tx.query_row(
                                "SELECT response FROM receipts
                                 WHERE scope = ?1 AND command_id = ?2",
                                params![row.scope, command_id],
                                |r| r.get(0),
                            )?;
                            Ok(serde_json::from_str(&existing_raw)?)
                        } else {
                            Ok(receipt_response)
                        }
                    })
                    .ok()?;
                Some(canonical)
            }
            _ => None,
        }
    }
}

struct OutboxForgeRow {
    scope: String,
    account_id: String,
    target: String,
    payload_digest: String,
    state: String,
    metadata: Option<Value>,
}

fn parse_pr_target<'a>(account_id: &str, target: &'a str) -> Option<(&'a str, &'a str)> {
    let prefix = format!("pr:{account_id}:");
    let rest = target.strip_prefix(&prefix)?;
    rest.split_once(':')
}

fn parse_pr_create_tail(tail: &str) -> (&str, Option<&str>) {
    match tail.split_once(':') {
        Some((head, base)) => (head, Some(base)),
        None => (tail, None),
    }
}

fn select_pr_for_settled_create(
    prs: Vec<PullRequest>,
    head: &str,
    base: Option<&str>,
) -> Option<PullRequest> {
    let mut matching: Vec<PullRequest> = prs
        .into_iter()
        .filter(|p| p.head_ref == head && base.is_none_or(|b| p.base_ref == b))
        .collect();
    if matching.len() == 1 {
        matching.pop()
    } else {
        None
    }
}

fn select_open_pr_for_uncertain_create(
    prs: Vec<PullRequest>,
    head: &str,
    base: &str,
) -> Option<PullRequest> {
    let mut open: Vec<PullRequest> = prs
        .into_iter()
        .filter(|p| p.state == "open" && p.head_ref == head && p.base_ref == base)
        .collect();
    if open.len() == 1 {
        open.pop()
    } else {
        None
    }
}
