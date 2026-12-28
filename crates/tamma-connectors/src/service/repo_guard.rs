//! Central pre-network repository guard.
//!
//! Every outbound connector request goes through `Connectors::with_api`, which requires a
//! [`RepoGuardProof`] that can only be constructed in this module. Forge repository reads and
//! writes must pass [`Connectors::guard_repo_access`] before any network call is attempted:
//!
//! - Exact match on `host` + `owner/repo` (and GitHub's stable `repo_id` where present) against
//!   the user-confirmed repository stored for `project_id` in `connectors.sqlite`.
//! - An empty, missing, or merely synced repository is never treated as confirmed.
//! - A foreign or unconfirmed repository requires an explicit per-run consent recorded by the
//!   Desktop user session for that exact `(run_id, host, repo, action)` and `access_kind`.
//! - A `yes` to a read never covers a write; a `no` is remembered for that run and wins.

use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::ErrorCode;

use super::{parse, Account, Connectors};
use crate::error::{codes, ConnectorError, Result};
use crate::events::ev;
use crate::ids::{normalize_host, validate_remote_id, validate_repo};

/// Whether a repository request is a read or a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AccessKind {
    Read,
    Write,
}

impl AccessKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            AccessKind::Read => "read",
            AccessKind::Write => "write",
        }
    }

    fn parse(raw: &str) -> Result<Self> {
        match raw.trim() {
            "read" => Ok(AccessKind::Read),
            "write" => Ok(AccessKind::Write),
            other => Err(ConnectorError::invalid(format!(
                "access must be `read` or `write`, got `{other}`"
            ))),
        }
    }
}

/// Closed list of non-repository connector operations that do not target a specific git repo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NonRepoService {
    Linear,
    Jira,
    AccountResourcesDialog,
    GithubProjectsBoardMetadata,
}

/// Compile-time proof that an outbound API call passed the repository guard.
///
/// The private field prevents any module outside `repo_guard` from fabricating a proof.
#[derive(Debug)]
pub(crate) struct RepoGuardProof {
    _private: (),
}

impl RepoGuardProof {
    pub(crate) fn for_non_repo_service(_service: NonRepoService) -> Self {
        RepoGuardProof { _private: () }
    }
}

/// A user-confirmed repository binding for a project, stored in Tamma's own SQLite DB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmedProjectRepo {
    pub project_id: String,
    pub host: String,
    pub repo: String,
    pub repo_id: Option<u64>,
    pub confirmed_by: String,
    pub confirmed_at: String,
}

impl ConfirmedProjectRepo {
    pub fn to_json(&self) -> Value {
        json!({
            "project_id": self.project_id,
            "host": self.host,
            "repo": self.repo,
            "repo_id": self.repo_id,
            "confirmed_by": self.confirmed_by,
            "confirmed_at": self.confirmed_at,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmProjectRepoParams {
    project_id: String,
    #[serde(default)]
    host: Option<String>,
    repo: String,
    #[serde(default)]
    repo_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GetProjectRepoParams {
    project_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordRepoConsentParams {
    run_id: String,
    #[serde(default)]
    host: Option<String>,
    repo: String,
    action: String,
    access: String,
    decision: String,
}

fn norm_repo(repo: &str) -> String {
    repo.trim().to_ascii_lowercase()
}

fn norm_host(host: &str) -> Result<String> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Err(ConnectorError::invalid("host must not be empty"));
    }
    normalize_host(trimmed)
}

impl Connectors {
    /// Returns the user-confirmed repository for `project_id`, if any.
    pub fn confirmed_project_repo(&self, project_id: &str) -> Result<Option<ConfirmedProjectRepo>> {
        let pid = project_id.trim();
        if pid.is_empty() {
            return Ok(None);
        }
        self.read(|c| {
            let row = c
                .query_row(
                    "SELECT project_id, host, repo, repo_id, confirmed_by, confirmed_at
                     FROM project_confirmed_repos
                     WHERE project_id = ?1",
                    [pid],
                    |r| {
                        let repo_id: Option<i64> = r.get(3)?;
                        Ok(ConfirmedProjectRepo {
                            project_id: r.get(0)?,
                            host: r.get(1)?,
                            repo: r.get(2)?,
                            repo_id: repo_id.and_then(|v| u64::try_from(v).ok()),
                            confirmed_by: r.get(4)?,
                            confirmed_at: r.get(5)?,
                        })
                    },
                )
                .optional()?;
            Ok(row)
        })
    }

    /// `connector.project_repo.confirm`: records the person-confirmed repository for a project.
    pub(super) fn project_repo_confirm(&self, raw: Value, principal: &str) -> Result<Value> {
        let p: ConfirmProjectRepoParams = parse(raw)?;
        validate_remote_id("project_id", &p.project_id)?;
        validate_repo(&p.repo)?;
        let host = norm_host(p.host.as_deref().unwrap_or("github.com"))?;
        let now = tamma_core::now_rfc3339();
        let repo_id_i64 = p
            .repo_id
            .map(|v| i64::try_from(v).map_err(|_| ConnectorError::invalid("repo_id out of range")))
            .transpose()?;
        let confirmed = ConfirmedProjectRepo {
            project_id: p.project_id.clone(),
            host: host.clone(),
            repo: p.repo.clone(),
            repo_id: p.repo_id,
            confirmed_by: principal.to_owned(),
            confirmed_at: now.clone(),
        };
        self.tx(|tx| {
            tx.execute(
                "INSERT INTO project_confirmed_repos
                 (project_id, host, repo, repo_id, confirmed_by, confirmed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (project_id) DO UPDATE SET
                   host = excluded.host,
                   repo = excluded.repo,
                   repo_id = excluded.repo_id,
                   confirmed_by = excluded.confirmed_by,
                   confirmed_at = excluded.confirmed_at",
                params![
                    confirmed.project_id,
                    confirmed.host,
                    confirmed.repo,
                    repo_id_i64,
                    confirmed.confirmed_by,
                    confirmed.confirmed_at,
                ],
            )?;
            ev(
                "CONNECTOR.PROJECT_REPO.CONFIRMED",
                json!({
                    "project_id": confirmed.project_id,
                    "host": confirmed.host,
                    "repo": confirmed.repo,
                    "repo_id": confirmed.repo_id,
                }),
            )
            .tag("projectId", &confirmed.project_id)
            .emit(tx)?;
            Ok(())
        })?;
        Ok(json!({ "confirmed": confirmed.to_json() }))
    }

    /// `connector.project_repo.get`: reads the confirmed repository for a project.
    pub(super) fn project_repo_get(&self, raw: Value) -> Result<Value> {
        let p: GetProjectRepoParams = parse(raw)?;
        validate_remote_id("project_id", &p.project_id)?;
        let confirmed = self.confirmed_project_repo(&p.project_id)?;
        Ok(json!({
            "project_id": p.project_id,
            "confirmed": confirmed.map(|c| c.to_json()),
        }))
    }

    /// `connector.project_repo.list`: lists all confirmed project repositories across projects.
    pub(super) fn project_repo_list(&self, raw: Value) -> Result<Value> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct EmptyParams {}
        let _: EmptyParams = parse(raw)?;
        let rows: Vec<ConfirmedProjectRepo> = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT project_id, host, repo, repo_id, confirmed_by, confirmed_at
                 FROM project_confirmed_repos
                 ORDER BY project_id ASC",
            )?;
            let mapped = stmt.query_map([], |r| {
                let repo_id: Option<i64> = r.get(3)?;
                Ok(ConfirmedProjectRepo {
                    project_id: r.get(0)?,
                    host: r.get(1)?,
                    repo: r.get(2)?,
                    repo_id: repo_id.and_then(|v| u64::try_from(v).ok()),
                    confirmed_by: r.get(4)?,
                    confirmed_at: r.get(5)?,
                })
            })?;
            Ok(mapped.collect::<rusqlite::Result<_>>()?)
        })?;
        Ok(json!({
            "repos": rows.into_iter().map(|r| r.to_json()).collect::<Vec<_>>(),
        }))
    }

    /// `connector.project_repo.remove`: removes a project's confirmed repository locally
    /// without touching any connected account, credential, or remote provider.
    pub(super) fn project_repo_remove(&self, raw: Value) -> Result<Value> {
        let p: GetProjectRepoParams = parse(raw)?;
        validate_remote_id("project_id", &p.project_id)?;
        let removed = self.tx(|tx| {
            let n = tx.execute(
                "DELETE FROM project_confirmed_repos WHERE project_id = ?1",
                params![p.project_id],
            )?;
            ev(
                "CONNECTOR.PROJECT_REPO.REMOVED",
                json!({
                    "project_id": p.project_id,
                    "removed": n > 0,
                }),
            )
            .tag("projectId", &p.project_id)
            .emit(tx)?;
            Ok(n > 0)
        })?;
        Ok(json!({
            "project_id": p.project_id,
            "removed": removed,
        }))
    }

    /// Returns whether the person chose "Work only on this computer" (remembered) for `project_id`.
    pub fn is_project_local_only(&self, project_id: &str) -> Result<bool> {
        let project_id = project_id.trim();
        if project_id.is_empty() {
            return Ok(false);
        }
        self.read(|c| {
            let found: Option<String> = c
                .query_row(
                    "SELECT project_id FROM project_local_only WHERE project_id = ?1",
                    [project_id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(found.is_some())
        })
    }

    /// `connector.project_local_only.set`: remembers or clears "Work only on this computer"
    /// for a project locally (zero network calls).
    pub(super) fn project_local_only_set(&self, raw: Value, principal: &str) -> Result<Value> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct SetLocalOnlyParams {
            project_id: String,
            local_only: bool,
        }
        let p: SetLocalOnlyParams = parse(raw)?;
        validate_remote_id("project_id", &p.project_id)?;
        let now = tamma_core::now_rfc3339();
        self.tx(|tx| {
            if p.local_only {
                tx.execute(
                    "INSERT INTO project_local_only (project_id, set_by, set_at)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT (project_id) DO UPDATE SET
                       set_by = excluded.set_by,
                       set_at = excluded.set_at",
                    params![p.project_id, principal, now],
                )?;
            } else {
                tx.execute(
                    "DELETE FROM project_local_only WHERE project_id = ?1",
                    params![p.project_id],
                )?;
            }
            ev(
                "CONNECTOR.PROJECT_LOCAL_ONLY.SET",
                json!({
                    "project_id": p.project_id,
                    "local_only": p.local_only,
                }),
            )
            .tag("projectId", &p.project_id)
            .emit(tx)?;
            Ok(())
        })?;
        Ok(json!({
            "project_id": p.project_id,
            "local_only": p.local_only,
        }))
    }

    /// `connector.project_local_only.get`: reads remembered local-only mode for a project.
    pub(super) fn project_local_only_get(&self, raw: Value) -> Result<Value> {
        let p: GetProjectRepoParams = parse(raw)?;
        validate_remote_id("project_id", &p.project_id)?;
        let local_only = self.is_project_local_only(&p.project_id)?;
        Ok(json!({
            "project_id": p.project_id,
            "local_only": local_only,
        }))
    }

    /// `connector.project_local_only.list`: lists all projects with remembered local-only mode.
    pub(super) fn project_local_only_list(&self, raw: Value) -> Result<Value> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct EmptyParams {}
        let _: EmptyParams = parse(raw)?;
        let projects: Vec<String> = self.read(|c| {
            let mut stmt =
                c.prepare("SELECT project_id FROM project_local_only ORDER BY project_id ASC")?;
            let mapped = stmt.query_map([], |r| r.get(0))?;
            Ok(mapped.collect::<rusqlite::Result<_>>()?)
        })?;
        Ok(json!({ "projects": projects }))
    }

    /// `connector.repo_consent.record`: records one per-run consent decision (`allow` or `deny`)
    /// for one `(host, repo, action, access)`. A prior `deny` for the run always wins.
    pub(super) fn repo_consent_record(&self, raw: Value, principal: &str) -> Result<Value> {
        let p: RecordRepoConsentParams = parse(raw)?;
        validate_remote_id("run_id", &p.run_id)?;
        validate_repo(&p.repo)?;
        validate_remote_id("action", &p.action)?;
        let host = norm_host(p.host.as_deref().unwrap_or("github.com"))?;
        let access = AccessKind::parse(&p.access)?;
        let decision = match p.decision.trim() {
            "allow" => "allow",
            "deny" => "deny",
            other => {
                return Err(ConnectorError::invalid(format!(
                    "decision must be `allow` or `deny`, got `{other}`"
                )))
            }
        };
        let repo_norm = norm_repo(&p.repo);
        let now = tamma_core::now_rfc3339();
        self.tx(|tx| {
            // A remembered `deny` for this run and repo+action (or wildcard) cannot be overridden.
            let existing_deny: Option<String> = tx
                .query_row(
                    "SELECT decision FROM run_repo_consents
                     WHERE run_id = ?1 AND host = ?2 AND repo = ?3
                       AND (action = ?4 OR action = '*') AND decision = 'deny'
                     LIMIT 1",
                    params![p.run_id, host, repo_norm, p.action],
                    |r| r.get(0),
                )
                .optional()?;
            if existing_deny.is_some() && decision == "allow" {
                return Err(ConnectorError::coded(
                    ErrorCode::InvalidRequest,
                    codes::REPO_DENIED,
                    format!(
                        "access to `{}` for `{}` was already refused for this run",
                        p.repo, p.action
                    ),
                )
                .with_detail(json!({
                    "run_id": p.run_id,
                    "host": host,
                    "repo": p.repo,
                    "action": p.action,
                })));
            }
            tx.execute(
                "INSERT INTO run_repo_consents
                 (run_id, host, repo, action, access_kind, decision, decided_by, decided_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT (run_id, host, repo, action) DO UPDATE SET
                   access_kind = excluded.access_kind,
                   decision = excluded.decision,
                   decided_by = excluded.decided_by,
                   decided_at = excluded.decided_at",
                params![
                    p.run_id,
                    host,
                    repo_norm,
                    p.action,
                    access.as_str(),
                    decision,
                    principal,
                    now,
                ],
            )?;
            ev(
                "CONNECTOR.REPO_CONSENT.RECORDED",
                json!({
                    "run_id": p.run_id,
                    "host": host,
                    "repo": repo_norm,
                    "action": p.action,
                    "access": access.as_str(),
                    "decision": decision,
                }),
            )
            .tag("runId", &p.run_id)
            .emit(tx)?;
            Ok(())
        })?;
        Ok(json!({
            "recorded": true,
            "run_id": p.run_id,
            "host": host,
            "repo": p.repo,
            "action": p.action,
            "access": access.as_str(),
            "decision": decision,
        }))
    }

    /// Central pre-network repository guard for every forge read and write.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn guard_repo_access(
        &self,
        account: &Account,
        project_id: Option<&str>,
        run_id: Option<&str>,
        repo: &str,
        repo_id: Option<u64>,
        action: &'static str,
        access: AccessKind,
    ) -> Result<RepoGuardProof> {
        validate_repo(repo)?;
        let host = norm_host(&account.host)?;
        let repo_norm = norm_repo(repo);
        let run_id = run_id.map(str::trim).filter(|s| !s.is_empty());
        let project_id = project_id.map(str::trim).filter(|s| !s.is_empty());

        // 1. A remembered `deny` for this run always wins (even before checking project confirmation).
        if let Some(rid) = run_id {
            let denied: Option<String> = self.read(|c| {
                Ok(c.query_row(
                    "SELECT decision FROM run_repo_consents
                     WHERE run_id = ?1 AND host = ?2 AND repo = ?3
                       AND (action = ?4 OR action = '*') AND decision = 'deny'
                     LIMIT 1",
                    params![rid, host, repo_norm, action],
                    |r| r.get(0),
                )
                .optional()?)
            })?;
            if denied.is_some() {
                return Err(ConnectorError::coded(
                    ErrorCode::InvalidRequest,
                    codes::REPO_DENIED,
                    format!("`{action}` on `{host}/{repo}` was refused for this run"),
                )
                .with_detail(json!({
                    "host": host,
                    "repo": repo,
                    "action": action,
                    "access": access.as_str(),
                    "run_id": rid,
                })));
            }
        }

        // 2. Check the project's confirmed repository (exact host + owner/repo + repo_id if known).
        let confirmed = match project_id {
            Some(pid) => self.confirmed_project_repo(pid)?,
            None => None,
        };
        if let Some(c) = &confirmed {
            let host_matches = c.host.eq_ignore_ascii_case(&host);
            let repo_matches = c.repo.eq_ignore_ascii_case(repo);
            if host_matches && repo_matches {
                if let (Some(expected_id), Some(actual_id)) = (c.repo_id, repo_id) {
                    if expected_id != actual_id {
                        return Err(ConnectorError::coded(
                            ErrorCode::InvalidRequest,
                            codes::REPO_ID_MISMATCH,
                            format!(
                                "repository `{host}/{repo}` has a different GitHub id ({actual_id}) than the confirmed repository ({expected_id}); confirm before continuing"
                            ),
                        )
                        .with_detail(json!({
                            "host": host,
                            "repo": repo,
                            "action": action,
                            "access": access.as_str(),
                            "expected_repo_id": expected_id,
                            "actual_repo_id": actual_id,
                        })));
                    }
                }
                return Ok(RepoGuardProof { _private: () });
            }
        }

        // 3. Check per-run explicit `allow` for this exact (run_id, host, repo, action, access_kind).
        //    A `yes` to a read never covers a write.
        if let Some(rid) = run_id {
            let allowed: Option<String> = self.read(|c| {
                Ok(c.query_row(
                    "SELECT access_kind FROM run_repo_consents
                     WHERE run_id = ?1 AND host = ?2 AND repo = ?3
                       AND action = ?4 AND decision = 'allow'
                     LIMIT 1",
                    params![rid, host, repo_norm, action],
                    |r| r.get(0),
                )
                .optional()?)
            })?;
            if allowed.as_deref() == Some(access.as_str()) {
                return Ok(RepoGuardProof { _private: () });
            }
        }

        // 4. Fail closed BEFORE any network request.
        let message = match &confirmed {
            None => format!(
                "`{action}` ({}) on `{host}/{repo}` requires explicit confirmation. Confirm `{repo}` for this project in Settings → Connectors.",
                access.as_str()
            ),
            Some(c) => format!(
                "`{action}` ({}) on `{host}/{repo}` requires explicit confirmation (confirmed project repository is `{}/{}`). Change the confirmed repository in Settings → Connectors.",
                access.as_str(),
                c.host,
                c.repo
            ),
        };
        Err(ConnectorError::coded(
            ErrorCode::InvalidRequest,
            codes::REPO_CONSENT_REQUIRED,
            message,
        )
        .with_detail(json!({
            "host": host,
            "repo": repo,
            "action": action,
            "access": access.as_str(),
            "project_id": project_id,
            "run_id": run_id,
            "confirmed_repo": confirmed.as_ref().map(|c| format!("{}/{}", c.host, c.repo)),
        })))
    }

    /// Verifies that a remote repository's returned stable id (when present) matches the
    /// project's confirmed `repo_id` (when present).
    pub(crate) fn verify_response_repo_id(
        &self,
        project_id: Option<&str>,
        host: &str,
        repo: &str,
        actual_repo_id: u64,
    ) -> Result<()> {
        let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        let Some(c) = self.confirmed_project_repo(pid)? else {
            return Ok(());
        };
        if c.host.eq_ignore_ascii_case(host) && c.repo.eq_ignore_ascii_case(repo) {
            if let Some(expected_id) = c.repo_id {
                if expected_id != actual_repo_id {
                    return Err(ConnectorError::coded(
                        ErrorCode::InvalidRequest,
                        codes::REPO_ID_MISMATCH,
                        format!(
                            "repository `{host}/{repo}` returned id {actual_repo_id}, expected {expected_id}"
                        ),
                    )
                    .with_detail(json!({
                        "host": host,
                        "repo": repo,
                        "expected_repo_id": expected_id,
                        "actual_repo_id": actual_repo_id,
                    })));
                }
            }
        }
        Ok(())
    }
}
