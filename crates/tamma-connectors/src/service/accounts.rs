//! `connector.account.*`: multi-account binding, staged credential rotation, effective
//! binding resolution and capability negotiation (D8-1).

use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::ErrorCode;

use super::{parse, Connectors, NonRepoService, RepoGuardProof};
use crate::cache;
use crate::error::{codes, ConnectorError, Result};
use crate::events::ev;
use crate::forge;
use crate::http::{Api, Auth};
use crate::ids::{
    account_identity, normalize_host, validate_account_id, validate_remote_id, validate_repo,
    ConnectorKind, Principal, LINEAR_GRAPHQL_URL,
};
use crate::vault::{Secret, SecretRef};

/// One bound account (never carries the secret itself).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Account {
    pub account_id: String,
    pub kind: ConnectorKind,
    pub host: String,
    pub api_base: String,
    pub identity: String,
    pub principal_id: String,
    pub principal_login: String,
    pub installation: Option<String>,
    pub username: Option<String>,
    pub label: Option<String>,
    pub credential_kind: String,
    pub scopes: Vec<String>,
    pub vault_ref: Option<SecretRef>,
    pub generation: u64,
    pub auth_status: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
}

pub(super) const SELECT: &str = "SELECT account_id, kind, host, api_base, identity, principal_id,
    principal_login, installation, username, label, credential_kind, scopes, vault_ref,
    generation, auth_status, status, created_at, updated_at FROM connector_accounts";

pub(super) fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Account> {
    let kind: String = r.get(1)?;
    let scopes: String = r.get(11)?;
    let vault: Option<String> = r.get(12)?;
    Ok(Account {
        account_id: r.get(0)?,
        kind: ConnectorKind::parse(&kind).unwrap_or(ConnectorKind::Github),
        host: r.get(2)?,
        api_base: r.get(3)?,
        identity: r.get(4)?,
        principal_id: r.get(5)?,
        principal_login: r.get(6)?,
        installation: r.get(7)?,
        username: r.get(8)?,
        label: r.get(9)?,
        credential_kind: r.get(10)?,
        scopes: serde_json::from_str(&scopes).unwrap_or_default(),
        vault_ref: vault.and_then(|v| serde_json::from_str(&v).ok()),
        generation: u64::try_from(r.get::<_, i64>(13)?).unwrap_or(0),
        auth_status: r.get(14)?,
        status: r.get(15)?,
        created_at: r.get(16)?,
        updated_at: r.get(17)?,
    })
}

pub(crate) fn load(conn: &Connection, account_id: &str) -> Result<Option<Account>> {
    Ok(conn
        .prepare_cached(&format!("{SELECT} WHERE account_id = ?1"))?
        .query_row([account_id], row)
        .optional()?)
}

pub(super) fn active(conn: &Connection) -> Result<Vec<Account>> {
    let mut stmt = conn.prepare_cached(&format!(
        "{SELECT} WHERE status = 'active' ORDER BY account_id"
    ))?;
    let rows = stmt.query_map([], row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A negotiated capability.
fn cap(readable: bool, writable: bool, reason: Option<String>) -> Value {
    json!({"readable": readable, "writable": writable, "reason": reason})
}

impl Account {
    /// Effective capabilities: adapter support ∩ declared token scopes.
    pub fn capabilities(&self) -> Value {
        let has = |scope: &str| self.scopes.is_empty() || self.scopes.iter().any(|s| s == scope);
        let missing =
            |scope: &str| (!has(scope)).then(|| format!("token lacks the `{scope}` scope"));
        let observed = self.updated_at.clone();
        let mut caps = serde_json::Map::new();
        match self.kind {
            k if k.is_forge() => {
                let write_scope = match k {
                    ConnectorKind::Gitlab => "api",
                    ConnectorKind::Gitea => "write:repository",
                    _ => "repo",
                };
                let write = has(write_scope);
                if let Some(a) = forge::adapter(k) {
                    let c = a.capabilities();
                    let w = |supported: bool, what: &str| {
                        if !supported {
                            cap(true, false, Some(format!("{k} does not support {what}")))
                        } else {
                            cap(true, write, missing(write_scope))
                        }
                    };
                    caps.insert("pull_requests".into(), w(c.pr_write, "pull request writes"));
                    caps.insert("review_inline".into(), w(c.review_inline, "inline review"));
                    caps.insert("review_reply".into(), w(c.review_reply, "thread replies"));
                    caps.insert(
                        "review_resolve".into(),
                        w(c.review_resolve, "thread resolution"),
                    );
                    caps.insert("ci_checks".into(), cap(c.ci_checks, false, None));
                    caps.insert(
                        "ci_logs".into(),
                        cap(
                            c.ci_logs,
                            false,
                            (!c.ci_logs).then(|| format!("{k} exposes no job logs")),
                        ),
                    );
                    caps.insert(
                        "ci_rerun_job".into(),
                        w(c.ci_rerun_job, "single-job reruns"),
                    );
                    caps.insert(
                        "merge".into(),
                        if c.merge_head_guard {
                            cap(true, write, missing(write_scope))
                        } else {
                            cap(
                                true,
                                false,
                                Some("the provider cannot enforce expected_head_sha".into()),
                            )
                        },
                    );
                }
                if k == ConnectorKind::Github {
                    // Filing, labelling and commenting on issues.
                    caps.insert("issues".into(), cap(true, write, missing(write_scope)));
                    caps.insert(
                        "projects_v2".into(),
                        cap(
                            has("read:project") || has("project"),
                            has("project"),
                            missing("project"),
                        ),
                    );
                }
            }
            ConnectorKind::Linear => {
                caps.insert("graph".into(), cap(true, has("write"), missing("write")));
                caps.insert(
                    "documents".into(),
                    cap(true, has("write"), missing("write")),
                );
            }
            _ => {
                caps.insert("sprints".into(), cap(true, true, None));
                caps.insert("transitions".into(), cap(true, true, None));
            }
        }
        json!({"observed_at": observed, "operations": caps})
    }

    /// Refuses a write when the negotiated capability is not writable.
    pub fn require_writable(&self, operation: &str) -> Result<()> {
        let caps = self.capabilities();
        let c = &caps["operations"][operation];
        if c["writable"].as_bool() == Some(true) {
            return Ok(());
        }
        let reason = c["reason"]
            .as_str()
            .unwrap_or("operation not available")
            .to_owned();
        if reason.contains("scope") {
            Err(
                ConnectorError::coded(ErrorCode::InvalidRequest, codes::SCOPE_DENIED, reason)
                    .with_detail(json!({"operation": operation})),
            )
        } else {
            Err(ConnectorError::unsupported(reason).with_detail(json!({"operation": operation})))
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "account_id": self.account_id,
            "kind": self.kind.as_str(),
            "host": self.host,
            "api_base": self.api_base,
            "principal": {"id": self.principal_id, "login": self.principal_login},
            "installation": self.installation,
            "username": self.username,
            "label": self.label,
            "credential_kind": self.credential_kind,
            "scopes": self.scopes,
            "vault": self.vault_ref.as_ref().map(|r| json!({"backend": r.backend, "generation": r.generation})),
            "generation": self.generation,
            "auth_status": self.auth_status,
            "status": self.status,
            "capabilities": self.capabilities(),
            "created_at": self.created_at,
            "updated_at": self.updated_at,
        })
    }
}

/// Account selection shared by every method: explicit account, project binding or org
/// default, plus an optional generation fence.
#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct Sel {
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub org: Option<String>,
    #[serde(default)]
    pub expected_generation: Option<u64>,
}

/// Which kinds may serve a purpose.
fn purpose_kinds(purpose: &str) -> &'static [ConnectorKind] {
    match purpose {
        "forge" => &[
            ConnectorKind::Github,
            ConnectorKind::Gitlab,
            ConnectorKind::Gitea,
        ],
        "linear" | "publication" => &[ConnectorKind::Linear],
        "github_projects" => &[ConnectorKind::Github],
        "jira" => &[ConnectorKind::Jira],
        _ => &[],
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialSpec {
    #[serde(default = "default_credential_kind")]
    kind: String,
    /// The token itself, or `{provider, reference}` naming where the user keeps it.
    secret: tamma_secrets::SecretInput,
    #[serde(default)]
    username: Option<String>,
}

impl std::fmt::Debug for CredentialSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialSpec")
            .field("kind", &self.kind)
            .field("secret", &"<redacted>")
            .finish()
    }
}

fn default_credential_kind() -> String {
    "pat".into()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BindingSpec {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    org: Option<String>,
    purpose: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BindParams {
    #[serde(default)]
    account_id: Option<String>,
    kind: String,
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    label: Option<String>,
    credential: CredentialSpec,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    bindings: Vec<BindingSpec>,
    #[serde(default)]
    expected_generation: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    #[serde(default)]
    include_removed: bool,
    #[serde(default)]
    kind: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountParams {
    account_id: String,
    #[serde(default)]
    expected_generation: Option<u64>,
    #[serde(default)]
    probe: bool,
}

fn slug(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                c
            } else {
                '-'
            }
        })
        .take(24)
        .collect()
}

impl Connectors {
    /// Verifies a credential and returns the authenticated principal and tenant.
    fn probe_identity(
        &self,
        kind: ConnectorKind,
        host: &str,
        api_base: &str,
        auth: Auth,
        secret: &Secret,
    ) -> Result<(Principal, Option<String>)> {
        let api = Api {
            transport: &*self.cfg.transport,
            base: api_base.to_owned(),
            auth,
            secret,
            budgets: &self.budgets,
            budget_key: format!("{kind}|{host}|probe"),
        };
        // Every forge kind has an adapter; the other kinds are probed here.
        if let Some(a) = forge::adapter(kind) {
            return Ok((a.whoami(&api)?, None));
        }
        match kind {
            ConnectorKind::Linear => {
                let r = api.graphql(api_base, "Viewer", crate::linear::VIEWER, json!({}), false)?;
                let id = r.data["viewer"]["id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                if id.is_empty() {
                    return Err(ConnectorError::coded(
                        ErrorCode::InvalidRequest,
                        codes::AUTH_EXPIRED,
                        "Linear did not return a viewer for this credential",
                    ));
                }
                Ok((
                    Principal {
                        id,
                        login: r.data["viewer"]["name"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                    },
                    r.data["organization"]["id"].as_str().map(str::to_owned),
                ))
            }
            _ => {
                let v = api.json("GET", "/rest/api/3/myself", None)?;
                Ok((
                    Principal {
                        id: v["accountId"].as_str().unwrap_or_default().to_owned(),
                        login: v["displayName"].as_str().unwrap_or_default().to_owned(),
                    },
                    Some(host.to_owned()),
                ))
            }
        }
    }

    pub(super) fn account_bind(&self, raw: Value, principal: &str) -> Result<Value> {
        let p: BindParams = parse(raw)?;
        let kind = ConnectorKind::parse(&p.kind)?;
        let host = match (&p.host, kind.default_host()) {
            (Some(h), _) => normalize_host(h)?,
            (None, Some(d)) => d.to_owned(),
            (None, None) => {
                return Err(ConnectorError::invalid(format!(
                    "`host` is required for {kind}"
                )))
            }
        };
        if !matches!(p.credential.kind.as_str(), "pat" | "oauth" | "app") {
            return Err(ConnectorError::invalid(
                "credential.kind must be pat, oauth or app",
            ));
        }
        let username = p
            .credential
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if kind == ConnectorKind::Jira && username.is_none() {
            return Err(ConnectorError::invalid(
                "Jira credentials need `username` (the account email)",
            ));
        }
        if let Some(id) = &p.account_id {
            validate_account_id(id)?;
        }
        for s in &p.scopes {
            validate_remote_id("scopes", s)?;
        }
        let (secret, adopted) = match &p.credential.secret {
            tamma_secrets::SecretInput::Plain(v) => (Secret::new(v.clone())?, None),
            tamma_secrets::SecretInput::Reference(r) => {
                (self.vault.read_reference(r)?, Some(r.clone()))
            }
        };
        let api_base = kind.api_base(&host);
        let auth = match kind {
            ConnectorKind::Github | ConnectorKind::Gitlab => Auth::Bearer,
            ConnectorKind::Gitea => Auth::Token,
            ConnectorKind::Linear if p.credential.kind == "oauth" => Auth::Bearer,
            ConnectorKind::Linear => Auth::Raw,
            ConnectorKind::Jira => Auth::Basic {
                username: username.clone().unwrap_or_default(),
            },
        };
        let (who, installation) = self.probe_identity(kind, &host, &api_base, auth, &secret)?;
        if who.id.is_empty() {
            return Err(ConnectorError::coded(
                ErrorCode::InvalidRequest,
                codes::AUTH_EXPIRED,
                "the provider did not identify the credential's principal",
            ));
        }
        // Defense in depth: never persist or emit provider-returned identity fields that echo the
        // submitted secret (ignore `installation` when it is simply the caller-supplied host).
        let raw_secret = secret.expose();
        let echoes_secret = |field: &str| {
            !field.is_empty()
                && (field == raw_secret || (raw_secret.len() >= 8 && field.contains(raw_secret)))
        };
        let remote_installation = installation.as_deref().filter(|inst| *inst != host);
        if echoes_secret(&who.id)
            || echoes_secret(&who.login)
            || remote_installation.is_some_and(echoes_secret)
        {
            return Err(ConnectorError::coded(
                ErrorCode::InvalidRequest,
                codes::REMOTE,
                "the provider returned an invalid account identity",
            ));
        }
        let identity = account_identity(kind, &host, &who.id, installation.as_deref());
        // Existing account: the explicit id, else the same remote identity (rotation).
        let existing = self.read(|c| {
            if let Some(id) = &p.account_id {
                return load(c, id);
            }
            Ok(active(c)?.into_iter().find(|a| a.identity == identity))
        })?;
        if let Some(e) = &existing {
            if e.status == "removing" {
                return Err(ConnectorError::conflict(
                    codes::CLEANUP_FAILED,
                    "finish disconnecting this account before reconnecting",
                ));
            }
            if e.status == "active" && e.identity != identity && p.account_id.is_none() {
                return Err(ConnectorError::conflict(
                    codes::STALE_GENERATION,
                    "identity mismatch",
                ));
            }
            if let Some(expected) = p.expected_generation {
                if expected != e.generation {
                    return Err(ConnectorError::conflict(
                        codes::STALE_GENERATION,
                        format!("account generation is {}, not {expected}", e.generation),
                    )
                    .with_detail(json!({"generation": e.generation})));
                }
            }
        }
        // Another live account already owns this identity under a different id.
        let clash = self.read(|c| Ok(active(c)?.into_iter().find(|a| a.identity == identity)))?;
        if let (Some(c), Some(id)) = (&clash, &p.account_id) {
            if &c.account_id != id {
                return Err(ConnectorError::conflict(
                    codes::ACCOUNT_AMBIGUOUS,
                    format!("this principal is already bound as `{}`", c.account_id),
                ));
            }
        }
        let account_id = match (&existing, &p.account_id) {
            (Some(e), _) => e.account_id.clone(),
            (None, Some(id)) => id.clone(),
            (None, None) => {
                let base = format!("{}.{}", kind, slug(&who.login));
                let mut candidate = base.clone();
                let mut n = 2;
                while self.read(|c| load(c, &candidate))?.is_some() {
                    candidate = format!("{base}-{n}");
                    n += 1;
                }
                candidate
            }
        };
        validate_account_id(&account_id)?;
        let generation = existing.as_ref().map_or(1, |e| e.generation + 1);
        // Stage the new credential before the registry points at it.
        let vault_ref = match &adopted {
            Some(r) => self.vault.adopt(&account_id, generation, r)?,
            None => self.vault.stage(&account_id, generation, &secret)?,
        };
        let now = tamma_core::now_rfc3339();
        let status = if existing.as_ref().is_some_and(|e| e.status == "active") {
            if existing.as_ref().is_some_and(|e| e.identity != identity) {
                "relinked"
            } else {
                "rotated"
            }
        } else {
            "bound"
        };
        let created_at = existing
            .as_ref()
            .map_or(now.clone(), |e| e.created_at.clone());
        self.tx(|tx| {
            tx.execute(
                "INSERT INTO connector_accounts (account_id, kind, host, api_base, identity,
                    principal_id, principal_login, installation, username, label, credential_kind,
                    scopes, vault_ref, generation, auth_status, status, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, 'ok', 'active', ?15, ?16)
                 ON CONFLICT (account_id) DO UPDATE SET kind = excluded.kind, host = excluded.host,
                    api_base = excluded.api_base, identity = excluded.identity,
                    principal_id = excluded.principal_id, principal_login = excluded.principal_login,
                    installation = excluded.installation, username = excluded.username,
                    label = COALESCE(excluded.label, connector_accounts.label),
                    credential_kind = excluded.credential_kind, scopes = excluded.scopes,
                    vault_ref = excluded.vault_ref, generation = excluded.generation,
                    auth_status = 'ok', status = 'active', updated_at = excluded.updated_at",
                params![
                    account_id,
                    kind.as_str(),
                    host,
                    api_base,
                    identity,
                    who.id,
                    who.login,
                    installation,
                    username,
                    p.label,
                    p.credential.kind,
                    serde_json::to_string(&p.scopes)?,
                    serde_json::to_string(&vault_ref)?,
                    i64::try_from(generation).unwrap_or(i64::MAX),
                    created_at,
                    now,
                ],
            )?;
            if status == "relinked" {
                // Intents admitted under the previous principal are fenced.
                tx.execute(
                    "UPDATE outbox_mutations SET state = 'quarantined', updated_at = ?2
                     WHERE account_id = ?1 AND state IN ('admitted', 'dispatched')",
                    params![account_id, now],
                )?;
            }
            for b in &p.bindings {
                let (scope_kind, scope_id) = match (&b.project_id, &b.org) {
                    (Some(pid), None) => ("project", pid.clone()),
                    (None, Some(org)) => ("org", org.clone()),
                    _ => return Err(ConnectorError::invalid("each binding needs exactly one of project_id or org")),
                };
                validate_remote_id("binding scope", &scope_id)?;
                if !purpose_kinds(&b.purpose).contains(&kind) {
                    return Err(ConnectorError::invalid(format!(
                        "a {kind} account cannot serve purpose `{}`",
                        b.purpose
                    )));
                }
                tx.execute(
                    "INSERT INTO project_bindings (scope_kind, scope_id, purpose, account_id, generation, updated_at)
                     VALUES (?1, ?2, ?3, ?4, 1, ?5)
                     ON CONFLICT (scope_kind, scope_id, purpose) DO UPDATE SET
                        account_id = excluded.account_id,
                        generation = project_bindings.generation + 1,
                        updated_at = excluded.updated_at",
                    params![scope_kind, scope_id, b.purpose, account_id, now],
                )?;
            }
            ev(
                "CONNECTOR.ACCOUNT.CHANGED",
                json!({
                    "account_id": account_id, "kind": kind.as_str(), "host": host,
                    "principal_login": who.login, "status": status, "generation": generation,
                    "actor": principal, "bindings": p.bindings.len(),
                }),
            )
            .tag("accountId", &account_id)
            .emit(tx)?;
            Ok(())
        })?;
        // Only now retire older credential generations — surface cleanup failures instead of
        // silently leaving stale secrets on disk.
        let account = self
            .read(|c| load(c, &account_id))?
            .ok_or_else(|| ConnectorError::internal("account vanished"))?;
        if let Err(e) = self.vault.prune(&account_id, Some(generation)) {
            tracing::warn!(error = %e, account_id = %account_id, "pruning old credential generations failed");
            return Err(ConnectorError::coded(
                ErrorCode::Internal,
                codes::CLEANUP_FAILED,
                "the new credential was saved, but the previous saved credential could not be removed; reconnect again to retry cleanup",
            )
            .with_detail(json!({"account": account.to_json(), "status": status})));
        }
        Ok(json!({"account": account.to_json(), "status": status}))
    }

    pub(super) fn account_list(&self, raw: Value) -> Result<Value> {
        let p: ListParams = parse(raw)?;
        let kind = p.kind.as_deref().map(ConnectorKind::parse).transpose()?;
        let accounts = self.read(|c| {
            let mut stmt =
                c.prepare_cached(&format!("{SELECT} ORDER BY kind, host, account_id"))?;
            let rows = stmt.query_map([], row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        let list: Vec<Value> = accounts
            .iter()
            .filter(|a| p.include_removed || a.status != "removed")
            .filter(|a| kind.is_none_or(|k| a.kind == k))
            .map(Account::to_json)
            .collect();
        let bindings =
            self.read(|c| {
                let mut stmt = c.prepare_cached(
                "SELECT scope_kind, scope_id, purpose, account_id, generation FROM project_bindings
                 ORDER BY scope_kind, scope_id, purpose",
            )?;
                let rows = stmt.query_map([], |r| {
                Ok(json!({"scope_kind": r.get::<_, String>(0)?, "scope_id": r.get::<_, String>(1)?,
                          "purpose": r.get::<_, String>(2)?, "account_id": r.get::<_, String>(3)?,
                          "generation": r.get::<_, i64>(4)?}))
            })?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })?;
        Ok(json!({"accounts": list, "bindings": bindings}))
    }

    pub(super) fn account_remove(&self, raw: Value) -> Result<Value> {
        let p: AccountParams = parse(raw)?;
        let account = self.require_account(&p.account_id)?;
        if let Some(expected) = p.expected_generation {
            if expected != account.generation {
                return Err(ConnectorError::conflict(
                    codes::STALE_GENERATION,
                    format!(
                        "account generation is {}, not {expected}",
                        account.generation
                    ),
                ));
            }
        }
        if account.status == "removed" {
            return Ok(
                json!({"removed": true, "account_id": account.account_id, "quarantined_mutations": 0}),
            );
        }
        let stale = || {
            ConnectorError::conflict(codes::STALE_GENERATION, "account changed during disconnect")
        };
        self.tx(|tx| {
            let updated = tx.execute(
                "UPDATE connector_accounts SET status = 'removing', auth_status = 'disconnected', vault_ref = NULL
                 WHERE account_id = ?1 AND generation = ?2 AND status IN ('active', 'removing')",
                params![account.account_id, account.generation],
            )?;
            if updated != 1 { return Err(stale()); }
            Ok(())
        })?;
        if let Err(e) = self.vault.prune(&account.account_id, None) {
            tracing::warn!(error = %e, account_id = %account.account_id, "removing account credentials failed");
            return Err(ConnectorError::coded(
                ErrorCode::Internal,
                codes::CLEANUP_FAILED,
                "could not remove the saved credential for this account; retry disconnecting to finish cleanup",
            ));
        }
        let now = tamma_core::now_rfc3339();
        let quarantined = self.tx(|tx| {
            let updated = tx.execute(
                "UPDATE connector_accounts SET status = 'removed', generation = generation + 1, updated_at = ?2
                 WHERE account_id = ?1 AND generation = ?3 AND status = 'removing'",
                params![account.account_id, now, account.generation],
            )?;
            if updated != 1 { return Err(stale()); }
            tx.execute("DELETE FROM project_bindings WHERE account_id = ?1", [&account.account_id])?;
            let q = tx.execute(
                "UPDATE outbox_mutations SET state = 'quarantined', updated_at = ?2
                 WHERE account_id = ?1 AND state IN ('admitted', 'dispatched')",
                params![account.account_id, now],
            )?;
            ev(
                "CONNECTOR.ACCOUNT.CHANGED",
                json!({"account_id": account.account_id, "kind": account.kind.as_str(),
                       "host": account.host, "status": "removed", "generation": account.generation + 1}),
            )
            .tag("accountId", &account.account_id)
            .emit(tx)?;
            Ok(q)
        })?;
        Ok(
            json!({"removed": true, "account_id": account.account_id, "quarantined_mutations": quarantined}),
        )
    }

    pub(super) fn account_status(&self, raw: Value) -> Result<Value> {
        let p: AccountParams = parse(raw)?;
        let mut account = self.require_account(&p.account_id)?;
        let mut probe = Value::Null;
        if p.probe && account.status == "active" {
            let auth = Self::auth_for(&account);
            let outcome = self.secret(&account).and_then(|s| {
                self.probe_identity(account.kind, &account.host, &account.api_base, auth, &s)
            });
            probe = match outcome {
                Ok((who, _)) if who.id == account.principal_id => {
                    self.mark_auth(&account, "ok")?;
                    json!({"ok": true})
                }
                Ok(_) => {
                    json!({"ok": false, "reason": "the credential now authenticates a different principal"})
                }
                Err(e) => {
                    if e.stable_code() == Some(codes::AUTH_EXPIRED) {
                        self.mark_auth(&account, "expired")?;
                    }
                    json!({"ok": false, "code": e.stable_code(), "reason": e.message})
                }
            };
            account = self.require_account(&p.account_id)?;
        }
        let cursors = self.read(|c| cache::cursors(c, &account.account_id))?;
        let mutations = self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT state, COUNT(*) FROM outbox_mutations WHERE account_id = ?1 GROUP BY state",
            )?;
            let rows = stmt.query_map([&account.account_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?;
            let mut m = serde_json::Map::new();
            for r in rows {
                let (s, n) = r?;
                m.insert(s, json!(n));
            }
            Ok(Value::Object(m))
        })?;
        Ok(json!({
            "account": account.to_json(),
            "probe": probe,
            "sync": cursors,
            "budget": self.budgets.snapshot(&Self::budget_key(&account)),
            "mutations": mutations,
        }))
    }

    /// Discovers syncable repositories or projects for a connected account so the user can
    /// choose what to sync right after connecting.
    pub(super) fn account_resources(&self, raw: Value) -> Result<Value> {
        let p: AccountParams = parse(raw)?;
        let account = self.require_account(&p.account_id)?;
        if account.status != "active" {
            return Err(ConnectorError::conflict(
                codes::STALE_GENERATION,
                format!("connector account `{}` was removed", account.account_id),
            ));
        }
        let mut resources: Vec<Value> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        match account.kind {
            ConnectorKind::Github => {
                const PER_PAGE: usize = 100;
                const MAX_PAGES: usize = 10;
                for page in 1..=MAX_PAGES {
                    let path = format!("/user/repos?per_page={PER_PAGE}&sort=updated&page={page}");
                    let repos = self.with_api(
                        &account,
                        None,
                        RepoGuardProof::for_non_repo_service(
                            NonRepoService::AccountResourcesDialog,
                        ),
                        |api| api.json("GET", &path, None),
                    )?;
                    let Some(items) = repos.as_array() else {
                        break;
                    };
                    for r in items {
                        if let Some(full) = r["full_name"].as_str() {
                            let key = full.to_ascii_lowercase();
                            if validate_repo(full).is_ok() && seen.insert(key) {
                                let mut entry = json!({
                                    "id": format!("repo:{full}"),
                                    "label": full,
                                    "kind": "repo",
                                    "description": r["description"].as_str(),
                                });
                                if let Some(rid) = r["id"].as_u64() {
                                    entry["repo_id"] = json!(rid);
                                }
                                resources.push(entry);
                            }
                        }
                    }
                    if items.len() < PER_PAGE {
                        break;
                    }
                }
                // Best-effort Projects v2 discovery; tokens without project scope still return repos.
                if let Some(gql) = account.kind.graphql_url(&account.host) {
                    const GH_PROJECTS: &str = "query ViewerProjects { viewer { projectsV2(first: 20) { nodes { id title } } } }";
                    if let Ok(resp) = self.with_api(
                        &account,
                        Some(&gql),
                        RepoGuardProof::for_non_repo_service(
                            NonRepoService::AccountResourcesDialog,
                        ),
                        |api| api.graphql(&gql, "ViewerProjects", GH_PROJECTS, json!({}), false),
                    ) {
                        if let Some(nodes) = resp.data["viewer"]["projectsV2"]["nodes"].as_array() {
                            for n in nodes {
                                if let (Some(id), Some(title)) =
                                    (n["id"].as_str(), n["title"].as_str())
                                {
                                    if validate_remote_id("project", id).is_ok() {
                                        resources.push(json!({
                                            "id": format!("github_project:{id}"),
                                            "label": title,
                                            "kind": "github_project",
                                            "description": "GitHub Project",
                                        }));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            ConnectorKind::Gitlab => {
                const PER_PAGE: usize = 100;
                const MAX_PAGES: usize = 10;
                for page in 1..=MAX_PAGES {
                    let path = format!(
                        "/projects?membership=true&per_page={PER_PAGE}&order_by=last_activity_at&page={page}"
                    );
                    let projects = self.with_api(
                        &account,
                        None,
                        RepoGuardProof::for_non_repo_service(
                            NonRepoService::AccountResourcesDialog,
                        ),
                        |api| api.json("GET", &path, None),
                    )?;
                    let Some(items) = projects.as_array() else {
                        break;
                    };
                    for r in items {
                        if let Some(path) = r["path_with_namespace"].as_str() {
                            let key = path.to_ascii_lowercase();
                            if validate_repo(path).is_ok() && seen.insert(key) {
                                let mut entry = json!({
                                    "id": format!("repo:{path}"),
                                    "label": path,
                                    "kind": "repo",
                                    "description": r["description"].as_str(),
                                });
                                if let Some(rid) = r["id"].as_u64() {
                                    entry["repo_id"] = json!(rid);
                                }
                                resources.push(entry);
                            }
                        }
                    }
                    if items.len() < PER_PAGE {
                        break;
                    }
                }
            }
            ConnectorKind::Gitea => {
                const PER_PAGE: usize = 50;
                const MAX_PAGES: usize = 10;
                for page in 1..=MAX_PAGES {
                    let path = format!("/user/repos?limit={PER_PAGE}&page={page}");
                    let repos = self.with_api(
                        &account,
                        None,
                        RepoGuardProof::for_non_repo_service(
                            NonRepoService::AccountResourcesDialog,
                        ),
                        |api| api.json("GET", &path, None),
                    )?;
                    let Some(items) = repos.as_array() else {
                        break;
                    };
                    for r in items {
                        if let Some(full) = r["full_name"].as_str() {
                            let key = full.to_ascii_lowercase();
                            if validate_repo(full).is_ok() && seen.insert(key) {
                                let mut entry = json!({
                                    "id": format!("repo:{full}"),
                                    "label": full,
                                    "kind": "repo",
                                    "description": r["description"].as_str(),
                                });
                                if let Some(rid) = r["id"].as_u64() {
                                    entry["repo_id"] = json!(rid);
                                }
                                resources.push(entry);
                            }
                        }
                    }
                    if items.len() < PER_PAGE {
                        break;
                    }
                }
            }
            ConnectorKind::Linear => {
                let url = LINEAR_GRAPHQL_URL.to_owned();
                const DISCOVER: &str = "query DiscoverResources { teams(first: 50) { nodes { id key name } } projects(first: 50) { nodes { id name } } }";
                let summary = match self.with_api(
                    &account,
                    Some(&url),
                    RepoGuardProof::for_non_repo_service(NonRepoService::AccountResourcesDialog),
                    |api| api.graphql(&url, "DiscoverResources", DISCOVER, json!({}), false),
                ) {
                    Ok(resp) => {
                        let teams: Vec<&str> = resp.data["teams"]["nodes"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|t| t["key"].as_str().or_else(|| t["name"].as_str()))
                            .collect();
                        let project_count = resp.data["projects"]["nodes"]
                            .as_array()
                            .map_or(0, Vec::len);
                        match (teams.is_empty(), project_count) {
                            (false, n) if n > 0 => {
                                Some(format!("Teams: {} · {} projects", teams.join(", "), n))
                            }
                            (false, _) => Some(format!("Teams: {}", teams.join(", "))),
                            (true, n) if n > 0 => Some(format!("{n} projects")),
                            _ => None,
                        }
                    }
                    Err(e) if e.stable_code() == Some(codes::AUTH_EXPIRED) => return Err(e),
                    Err(_) => None,
                };
                resources.push(json!({
                    "id": "linear",
                    "label": "All Linear teams & projects",
                    "kind": "linear",
                    "description": summary,
                }));
            }
            ConnectorKind::Jira => {
                let resp = self.with_api(
                    &account,
                    None,
                    RepoGuardProof::for_non_repo_service(NonRepoService::AccountResourcesDialog),
                    |api| api.json("GET", "/rest/api/3/project/search?maxResults=50", None),
                )?;
                let items = resp["values"]
                    .as_array()
                    .or_else(|| resp.as_array())
                    .cloned()
                    .unwrap_or_default();
                for p in items {
                    if let Some(key) = p["key"].as_str() {
                        let valid_key = !key.is_empty()
                            && key.len() <= 32
                            && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
                        if valid_key {
                            let name = p["name"].as_str().unwrap_or(key);
                            resources.push(json!({
                                "id": format!("jira_project:{key}"),
                                "label": format!("{key} · {name}"),
                                "kind": "jira_project",
                                "description": name,
                            }));
                        }
                    }
                }
            }
        }
        Ok(json!({
            "account_id": account.account_id,
            "kind": account.kind.as_str(),
            "resources": resources,
        }))
    }

    pub(crate) fn require_account(&self, account_id: &str) -> Result<Account> {
        validate_account_id(account_id)?;
        self.read(|c| load(c, account_id))?.ok_or_else(|| {
            ConnectorError::coded(
                ErrorCode::NotFound,
                codes::ACCOUNT_NOT_FOUND,
                format!("connector account `{account_id}` not found"),
            )
        })
    }

    /// Resolves the effective account: explicit id > project binding > org default > the
    /// single active account of a fitting kind. Ambiguity requires an explicit selection.
    pub(crate) fn resolve(&self, sel: &Sel, purpose: &str) -> Result<Account> {
        let kinds = purpose_kinds(purpose);
        let account = if let Some(id) = &sel.account_id {
            self.require_account(id)?
        } else {
            let bound: Option<String> = self.read(|c| {
                for (scope_kind, scope) in [("project", &sel.project_id), ("org", &sel.org)] {
                    if let Some(scope_id) = scope {
                        let hit: Option<String> = c
                            .query_row(
                                "SELECT account_id FROM project_bindings
                                 WHERE scope_kind = ?1 AND scope_id = ?2 AND purpose = ?3",
                                params![scope_kind, scope_id, purpose],
                                |r| r.get(0),
                            )
                            .optional()?;
                        if hit.is_some() {
                            return Ok(hit);
                        }
                    }
                }
                Ok(None)
            })?;
            match bound {
                Some(id) => self.require_account(&id)?,
                None => {
                    let candidates: Vec<Account> = self
                        .read(active)?
                        .into_iter()
                        .filter(|a| kinds.contains(&a.kind))
                        .collect();
                    match <[Account; 1]>::try_from(candidates) {
                        Ok([only]) => only,
                        Err(candidates) if candidates.is_empty() => {
                            return Err(ConnectorError::coded(
                                ErrorCode::NotFound,
                                codes::ACCOUNT_NOT_FOUND,
                                format!("no connector account is bound for `{purpose}`"),
                            ))
                        }
                        Err(candidates) => {
                            return Err(ConnectorError::coded(
                                ErrorCode::InvalidParams,
                                codes::ACCOUNT_AMBIGUOUS,
                                format!("several accounts can serve `{purpose}`; pass account_id or bind the project"),
                            )
                            .with_detail(json!({"candidates": candidates.iter().map(|a| a.account_id.clone()).collect::<Vec<_>>()})))
                        }
                    }
                }
            }
        };
        if account.status != "active" {
            return Err(ConnectorError::conflict(
                codes::STALE_GENERATION,
                format!("connector account `{}` was removed", account.account_id),
            ));
        }
        if !kinds.contains(&account.kind) {
            return Err(ConnectorError::coded(
                ErrorCode::InvalidParams,
                codes::ACCOUNT_KIND,
                format!(
                    "account `{}` is a {} account and cannot serve `{purpose}`",
                    account.account_id, account.kind
                ),
            ));
        }
        if let Some(expected) = sel.expected_generation {
            if expected != account.generation {
                return Err(ConnectorError::conflict(
                    codes::STALE_GENERATION,
                    format!(
                        "account generation is {}, not {expected}",
                        account.generation
                    ),
                )
                .with_detail(json!({"generation": account.generation})));
            }
        }
        Ok(account)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service_accounts_recovery.rs"]
mod service_accounts_recovery;
