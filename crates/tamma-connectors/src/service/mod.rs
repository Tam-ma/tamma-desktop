//! The [`Connectors`] service object the daemon owns.
//!
//! Every JSON method runs synchronously on a daemon blocking thread. Network calls happen
//! outside the cache lock; cache rows, receipts and their DCB events commit together in one
//! transaction and are then drained to the event store.
//!
//! Effects follow one durable protocol ([`Connectors::mutate`]):
//! 1. a repeated `command_id` with the same normalized params returns the stored receipt
//!    (a different payload is refused as ID reuse; an unresolved ambiguous dispatch is
//!    reported as uncertain instead of being retried blindly);
//! 2. the Action Catalog decides (`automated`, `human` → requires `confirmed: true` from the
//!    human caller, `denied`);
//! 3. the mutation is admitted durably with the account generation and an entity lease;
//! 4. the account generation is rechecked at dispatch (a relink quarantines the intent);
//! 5. the provider call runs; success commits cache + receipt + `CONNECTOR.MUTATION.SETTLED`
//!    atomically, a lost response marks the mutation `uncertain`.

mod accounts;
mod forge;
mod git_push;
mod issues;
mod juice;
mod linear;
mod publish;
mod repo_guard;
mod stacks;
mod trackers;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use tamma_core::ErrorCode;

use crate::error::{codes, ConnectorError, Result};
use crate::events::{self, ev, EventSink};
use crate::http::{now_epoch_secs, Api, Auth, Budgets, HttpTransport, UnconfiguredTransport};
use crate::ids::ConnectorKind;
use crate::vault::{FileVault, Secret, SecretRef, SecretVault};

pub(crate) use accounts::Account;
pub use repo_guard::ConfirmedProjectRepo;
pub(crate) use repo_guard::{AccessKind, NonRepoService, RepoGuardProof};

/// Read-only link to a pull request already stored in the local connector cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedPrLink {
    pub number: u64,
    pub url: String,
}

/// The routing decision for one governed action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Automated,
    Human,
    Denied,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Decision::Automated => "automated",
            Decision::Human => "human",
            Decision::Denied => "denied",
        }
    }
}

/// The Action Catalog port (the daemon wires the D4 autonomy policy in).
pub trait Governance: Send + Sync + std::fmt::Debug {
    fn decide(&self, action_key: &str) -> Decision;

    /// The decision for an effect on one connector account. The daemon raises it with the
    /// environment access floor for the account's label; it never lowers [`Self::decide`].
    fn decide_for(&self, action_key: &str, _account_id: &str) -> Decision {
        self.decide(action_key)
    }
}

/// Fail-safe default: every effect needs an explicit human confirmation.
#[derive(Debug, Default)]
pub struct ConfirmAll;

impl Governance for ConfirmAll {
    fn decide(&self, _action_key: &str) -> Decision {
        Decision::Human
    }
}

/// Test-only crash injection points.
pub const FAULT_POINTS: &[&str] = &[
    "forge.merge.after_dispatch",
    "stack.merge.after_dispatch",
    "publish.create.after_dispatch",
];

/// Armed fault points (each hit consumes one arm).
#[derive(Debug, Default)]
pub struct Faults {
    armed: Mutex<HashMap<String, u32>>,
}

impl Faults {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn arm(&self, point: &str, times: u32) {
        self.armed
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(point.to_owned(), times);
    }

    pub(crate) fn hit(&self, point: &str) -> bool {
        let mut map = self.armed.lock().unwrap_or_else(|p| p.into_inner());
        match map.get_mut(point) {
            Some(n) if *n > 0 => {
                *n -= 1;
                true
            }
            _ => false,
        }
    }
}

/// Connector runtime settings.
#[derive(Debug, Clone)]
pub struct ConnectorsConfig {
    /// `TAMMA_HOME/connectors`.
    pub root: PathBuf,
    pub transport: Arc<dyn HttpTransport>,
    /// Secret backend. Default: the OS keychain through `secrets` (older `0600` files under
    /// `root/vault` keep resolving until migrated), or the file vault alone without `secrets`.
    pub vault: Option<Arc<dyn SecretVault>>,
    /// Secret providers (OS keychain, 1Password) for the default vault.
    pub secrets: Option<Arc<tamma_secrets::SecretRegistry>>,
    pub governance: Arc<dyn Governance>,
    pub faults: Arc<Faults>,
    /// Shares per-repository locks with the worktree service when present.
    pub workspace: Option<Arc<tamma_git::Workspace>>,
    /// Where the Juice sign-in is kept: the operating system's credential store. `None` means
    /// Juice cannot be signed in (there is no file fallback for this credential).
    pub juice_vault: Option<Arc<dyn SecretVault>>,
    /// Cached data older than this is labeled stale.
    pub stale_after_secs: u64,
    /// Entity lease for one in-flight mutation.
    pub lease_secs: u64,
}

impl ConnectorsConfig {
    pub fn new(root: PathBuf) -> Self {
        ConnectorsConfig {
            root,
            transport: Arc::new(UnconfiguredTransport),
            vault: None,
            secrets: None,
            governance: Arc::new(ConfirmAll),
            faults: Faults::new(),
            workspace: None,
            juice_vault: None,
            stale_after_secs: 15 * 60,
            lease_secs: 120,
        }
    }

    pub fn for_state_root(root: &tamma_core::StateRoot) -> Self {
        Self::new(root.path().join("connectors"))
    }
}

/// Method prefixes served by the connector runtime.
pub const METHODS: &[&str] = &[
    "connector.account.bind",
    "connector.account.list",
    "connector.account.remove",
    "connector.account.status",
    "connector.account.resources",
    "connector.project_repo.confirm",
    "connector.project_repo.get",
    "connector.project_repo.list",
    "connector.project_repo.remove",
    "connector.project_local_only.set",
    "connector.project_local_only.get",
    "connector.project_local_only.list",
    "connector.repo_consent.record",
    "connector.sync.run",
    "connector.sync.remove",
    "stack.create",
    "stack.list",
    "stack.status",
    "stack.restack",
    "stack.merge",
    "forge.pr.create",
    "forge.pr.read",
    "forge.pr.list",
    "forge.pr.review",
    "forge.pr.respond",
    "forge.pr.merge",
    "forge.ci.checks",
    "forge.ci.logs",
    "forge.ci.rerun",
    "tracker.issue.read",
    "tracker.issue.update",
    "tracker.issue.create",
    "tracker.issue.search",
    "tracker.issue.find_marked",
    "tracker.github.repo_id",
    "tracker.linear.graph",
    "tracker.linear.issue.list",
    "tracker.linear.issue.update",
    "tracker.linear.doc.publish",
    "tracker.linear.doc.reconcile",
    "tracker.github_projects.fields",
    "tracker.github_projects.update",
    "tracker.jira.sprints",
    "tracker.jira.transitions",
    "tracker.jira.transition",
    "connector.juice.status",
    "connector.juice.sign_in.start",
    "connector.juice.sign_in.cancel",
    "connector.juice.key.set",
    "connector.juice.sign_out",
];

/// The connector runtime.
pub struct Connectors {
    cfg: ConnectorsConfig,
    conn: Mutex<Connection>,
    sink: EventSink,
    vault: Arc<dyn SecretVault>,
    budgets: Budgets,
    git: Option<tamma_git::Git>,
    locks: tamma_git::RepoLocks,
    flush_lock: Mutex<()>,
    credential_change: Mutex<()>,
    /// Supplies accepted D4 documents for publication (`None` → repository sources only).
    documents: Mutex<Option<DocumentSource>>,
    juice: Arc<crate::juice::Juice>,
}

/// Loads a stored D4 document by id (`document.get` shape).
pub type DocumentSource = Arc<dyn Fn(&str) -> Result<Value> + Send + Sync>;

impl std::fmt::Debug for Connectors {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connectors")
            .field("root", &self.cfg.root)
            .field("vault", &self.vault.backend())
            .finish_non_exhaustive()
    }
}

pub(crate) fn parse<T: DeserializeOwned>(raw: Value) -> Result<T> {
    let raw = if raw.is_null() { json!({}) } else { raw };
    serde_json::from_value(raw).map_err(|e| ConnectorError::invalid(format!("invalid params: {e}")))
}

/// A durable cache commit run after a successful remote effect.
pub(crate) type Commit = Box<dyn FnOnce(&Transaction<'_>) -> Result<()> + Send>;

/// One governed, idempotent effect.
#[derive(Debug)]
pub(crate) struct Mutation<'a> {
    pub scope: &'static str,
    pub principal: &'a str,
    pub command_id: Option<String>,
    pub params: &'a Value,
    pub action_key: &'static str,
    pub confirmed: bool,
    pub account: &'a Account,
    pub target: String,
    pub metadata: Option<Value>,
}

impl Connectors {
    pub fn open(cfg: ConnectorsConfig, sink: EventSink) -> Result<Self> {
        std::fs::create_dir_all(&cfg.root)?;
        let conn = crate::db::open(&cfg.root.join("connectors.sqlite"))?;
        let vault: Arc<dyn SecretVault> = match (&cfg.vault, &cfg.secrets) {
            (Some(v), _) => v.clone(),
            (None, Some(registry)) => Arc::new(crate::vault::KeychainVault::open(
                registry.clone(),
                Arc::new(FileVault::open(cfg.root.join("vault"))?),
                cfg.root.join("vault-index"),
            )?),
            (None, None) => Arc::new(FileVault::open(cfg.root.join("vault"))?),
        };
        let git = match &cfg.workspace {
            Some(ws) => Some(ws.git().clone()),
            None => tamma_git::Git::system().ok(),
        };
        let juice = crate::juice::Juice::new(cfg.transport.clone(), cfg.juice_vault.clone());
        let svc = Connectors {
            juice,
            cfg,
            conn: Mutex::new(conn),
            sink,
            vault,
            budgets: Budgets::new(),
            git,
            locks: tamma_git::RepoLocks::new(),
            flush_lock: Mutex::new(()),
            credential_change: Mutex::new(()),
            documents: Mutex::new(None),
        };
        Ok(svc)
    }

    /// Wires the accepted-document source (the daemon passes the D4 runtime).
    pub fn set_document_source(&self, source: DocumentSource) {
        *self.documents.lock().unwrap_or_else(|p| p.into_inner()) = Some(source);
    }

    pub fn handles(method: &str) -> bool {
        METHODS.contains(&method)
    }

    /// Dispatches one JSON-RPC method.
    pub fn call(&self, method: &str, principal: &str, raw: Value) -> Result<Value> {
        // Staging and pruning span two stores and must be serialized with each other.
        let _credential_change = matches!(
            method,
            "connector.account.bind" | "connector.account.remove"
        )
        .then(|| {
            self.credential_change
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        });
        match method {
            "connector.account.bind" => self.account_bind(raw, principal),
            "connector.account.list" => self.account_list(raw),
            "connector.account.remove" => self.account_remove(raw),
            "connector.account.status" => self.account_status(raw),
            "connector.account.resources" => self.account_resources(raw),
            "connector.project_repo.confirm" => self.project_repo_confirm(raw, principal),
            "connector.project_repo.get" => self.project_repo_get(raw),
            "connector.project_repo.list" => self.project_repo_list(raw),
            "connector.project_repo.remove" => self.project_repo_remove(raw),
            "connector.project_local_only.set" => self.project_local_only_set(raw, principal),
            "connector.project_local_only.get" => self.project_local_only_get(raw),
            "connector.project_local_only.list" => self.project_local_only_list(raw),
            "connector.repo_consent.record" => self.repo_consent_record(raw, principal),
            "connector.sync.run" => self.sync_run(raw),
            "connector.sync.remove" => self.sync_remove(raw),
            "stack.create" => self.stack_create(raw),
            "stack.list" => self.stack_list(raw),
            "stack.status" => self.stack_status(raw),
            "stack.restack" => self.stack_restack(raw),
            "stack.merge" => self.stack_merge(raw, principal),
            "forge.pr.create" => self.pr_create(raw, principal),
            "forge.pr.read" => self.pr_read(raw),
            "forge.pr.list" => self.pr_list(raw),
            "forge.pr.review" => self.pr_review(raw, principal),
            "forge.pr.respond" => self.pr_respond(raw, principal),
            "forge.pr.merge" => self.pr_merge(raw, principal),
            "forge.ci.checks" => self.ci_checks(raw),
            "forge.ci.logs" => self.ci_logs(raw),
            "forge.ci.rerun" => self.ci_rerun(raw, principal),
            "tracker.issue.read" => self.issue_read(raw),
            "tracker.issue.update" => self.issue_update(raw, principal),
            "tracker.issue.create" => self.issue_create(raw, principal),
            "tracker.issue.search" => self.issue_search(raw),
            "tracker.issue.find_marked" => self.issue_find_marked(raw),
            "tracker.github.repo_id" => self.github_repo_id(raw),
            "tracker.linear.graph" => self.linear_graph(raw),
            "tracker.linear.issue.list" => self.linear_issue_list(raw),
            "tracker.linear.issue.update" => self.linear_issue_update(raw, principal),
            "tracker.linear.doc.publish" => self.linear_doc_publish(raw, principal),
            "tracker.linear.doc.reconcile" => self.linear_doc_reconcile(raw, principal),
            "tracker.github_projects.fields" => self.gh_project_fields(raw),
            "tracker.github_projects.update" => self.gh_project_update(raw, principal),
            "tracker.jira.sprints" => self.jira_sprints(raw),
            "tracker.jira.transitions" => self.jira_transitions(raw),
            "tracker.jira.transition" => self.jira_transition(raw, principal),
            "connector.juice.status" => self.juice_status(raw),
            "connector.juice.sign_in.start" => self.juice_sign_in_start(raw),
            "connector.juice.sign_in.cancel" => self.juice_sign_in_cancel(raw),
            "connector.juice.key.set" => self.juice_key_set(raw),
            "connector.juice.sign_out" => self.juice_sign_out(raw),
            other => Err(ConnectorError::new(
                ErrorCode::MethodNotFound,
                format!("unknown method `{other}`"),
            )),
        }
    }

    /// Restart recovery: ambiguous in-flight mutations become `uncertain` (never retried
    /// blindly) and committed events are redelivered.
    pub fn recover(&self) -> Result<Value> {
        let now = tamma_core::now_rfc3339();
        let uncertain = self.tx(|tx| {
            let n = tx.execute(
                "UPDATE outbox_mutations SET state = 'uncertain', updated_at = ?1
                 WHERE state = 'dispatched'",
                [&now],
            )?;
            tx.execute(
                "UPDATE outbox_mutations SET state = 'failed', updated_at = ?1
                 WHERE state = 'admitted'",
                [&now],
            )?;
            Ok(n)
        })?;
        Ok(json!({"uncertain_mutations": uncertain}))
    }

    /// Drains committed events to the sink in commit order.
    pub fn flush(&self) {
        let _guard = self.flush_lock.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            let batch = match self.read(|c| events::pending(c, 128)) {
                Ok(b) => b,
                Err(_) => return,
            };
            if batch.is_empty() {
                return;
            }
            for (id, e) in batch {
                if let Err(err) = (self.sink)(&e) {
                    tracing::warn!(error = %err, "connector event delivery deferred");
                    return;
                }
                if self.read(|c| events::mark_delivered(c, id)).is_err() {
                    return;
                }
            }
        }
    }

    /// Looks up an already-cached PR for `branch` (accepting either short or `refs/heads/` form).
    /// Reads SQLite only; never makes a network request.
    pub fn cached_pr_for_branch(&self, branch: &str) -> Result<Option<CachedPrLink>> {
        let short = branch.trim_start_matches("refs/heads/");
        if short.is_empty() {
            return Ok(None);
        }
        self.read(|conn| {
            let row: Option<(i64, String)> = conn
                .query_row(
                    "SELECT number, url
                     FROM cached_prs
                     WHERE tombstone = 0 AND head_ref = ?1
                     ORDER BY CASE WHEN state = 'open' THEN 0 ELSE 1 END, observed_at DESC, number DESC
                     LIMIT 1",
                    [short],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            Ok(row.and_then(|(num, url)| {
                let number = u64::try_from(num).ok().filter(|&n| n > 0)?;
                Some(CachedPrLink { number, url })
            }))
        })
    }

    pub(crate) fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        f(&conn)
    }

    /// Runs `f` in one `BEGIN IMMEDIATE` transaction, then drains the event outbox.
    pub(crate) fn tx<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let out = {
            let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let out = f(&tx)?;
            tx.commit()?;
            out
        };
        self.flush();
        Ok(out)
    }

    pub(crate) fn scratch_dir(&self) -> PathBuf {
        self.cfg.root.join("tmp")
    }

    pub(crate) fn git(&self) -> Result<&tamma_git::Git> {
        self.git.as_ref().ok_or_else(|| {
            ConnectorError::internal("system git is unavailable: branch stacks are disabled")
        })
    }

    pub(crate) fn repo_locks(&self) -> &tamma_git::RepoLocks {
        match &self.cfg.workspace {
            Some(ws) => ws.locks(),
            None => &self.locks,
        }
    }

    pub(crate) fn faults(&self) -> &Faults {
        &self.cfg.faults
    }

    pub(crate) fn stale_after(&self) -> u64 {
        self.cfg.stale_after_secs
    }

    pub(crate) fn document_source(&self) -> Option<DocumentSource> {
        self.documents
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn auth_for(account: &Account) -> Auth {
        match account.kind {
            ConnectorKind::Github | ConnectorKind::Gitlab => Auth::Bearer,
            ConnectorKind::Gitea => Auth::Token,
            ConnectorKind::Linear if account.credential_kind == "oauth" => Auth::Bearer,
            ConnectorKind::Linear => Auth::Raw,
            ConnectorKind::Jira => Auth::Basic {
                username: account.username.clone().unwrap_or_default(),
            },
        }
    }

    pub(crate) fn budget_key(account: &Account) -> String {
        format!("{}|{}|{}", account.kind, account.host, account.principal_id)
    }

    fn secret(&self, account: &Account) -> Result<Secret> {
        let reference: &SecretRef = account.vault_ref.as_ref().ok_or_else(|| {
            ConnectorError::coded(
                ErrorCode::InvalidRequest,
                codes::AUTH_EXPIRED,
                format!(
                    "account `{}` has no credential; bind it again",
                    account.account_id
                ),
            )
        })?;
        let secret = self.vault.resolve(&account.account_id, reference)?;
        if reference.reference.is_none() {
            // Best effort: a failed migration leaves the old entry working.
            if let Err(e) = self.migrate_account(account, reference, &secret) {
                tracing::warn!(account_id = %account.account_id, code = ?e.code, "moving a saved credential to the keychain failed");
            }
        }
        Ok(secret)
    }

    /// Moves one account's older file credential into the keychain: copy (verified by reading
    /// back), switch the row only if it still points at the old entry, then delete the file.
    /// Idempotent; an interruption at any step leaves a working credential.
    fn migrate_account(&self, account: &Account, old: &SecretRef, secret: &Secret) -> Result<bool> {
        // Never wait on a bind/remove in progress (it may be the caller); retry on a later use.
        let _change = match self.credential_change.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Ok(false),
        };
        let Some(new) = self.vault.migrate(old, secret)? else {
            return Ok(false);
        };
        let new_json = serde_json::to_string(&new)?;
        let switched = self.tx(|tx| {
            let current: Option<Option<String>> = tx
                .query_row(
                    "SELECT vault_ref FROM connector_accounts WHERE account_id = ?1 AND generation = ?2",
                    rusqlite::params![
                        account.account_id,
                        i64::try_from(old.generation).unwrap_or(i64::MAX)
                    ],
                    |r| r.get(0),
                )
                .optional()?;
            let unchanged = current
                .flatten()
                .and_then(|v| serde_json::from_str::<SecretRef>(&v).ok())
                .is_some_and(|r| &r == old);
            if unchanged {
                tx.execute(
                    "UPDATE connector_accounts SET vault_ref = ?1 WHERE account_id = ?2",
                    rusqlite::params![new_json, account.account_id],
                )?;
            }
            Ok(unchanged)
        })?;
        if switched {
            self.vault.finish_migration(&account.account_id)?;
        }
        Ok(switched)
    }

    /// Startup pass: migrates every older file credential and removes files left behind by an
    /// interrupted migration. Returns how many accounts moved; a failure on one account is
    /// logged and the pass continues (it errs only when nothing moved and something failed).
    pub fn migrate_credentials(&self) -> Result<usize> {
        let accounts = self.read(|c| {
            let mut stmt = c.prepare_cached(&format!(
                "{} WHERE status = 'active' AND vault_ref IS NOT NULL",
                accounts::SELECT
            ))?;
            let rows = stmt.query_map([], accounts::row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        let mut moved = 0;
        let mut first_err = None;
        // One account failing never stops the others; it is retried on the next start.
        for account in accounts {
            let Some(reference) = account.vault_ref.clone() else {
                continue;
            };
            let result = if reference.reference.is_some() {
                self.vault
                    .finish_migration(&account.account_id)
                    .map(|()| false)
            } else {
                self.vault
                    .resolve(&account.account_id, &reference)
                    .and_then(|secret| self.migrate_account(&account, &reference, &secret))
            };
            match result {
                Ok(true) => moved += 1,
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!(account_id = %account.account_id, code = ?e.code, "moving a saved credential to the keychain failed; will retry");
                    first_err.get_or_insert(e);
                }
            }
        }
        match first_err {
            Some(e) if moved == 0 => Err(e),
            _ => Ok(moved),
        }
    }

    /// Runs `f` with the account's authenticated API handle (base defaults to the REST base).
    /// Requires a [`RepoGuardProof`] so no outbound call can bypass the central repository guard.
    pub(crate) fn with_api<T>(
        &self,
        account: &Account,
        base: Option<&str>,
        _proof: RepoGuardProof,
        f: impl FnOnce(&Api<'_>) -> Result<T>,
    ) -> Result<T> {
        let secret = self.secret(account)?;
        let api = Api {
            transport: &*self.cfg.transport,
            base: base.unwrap_or(&account.api_base).to_owned(),
            auth: Self::auth_for(account),
            secret: &secret,
            budgets: &self.budgets,
            budget_key: Self::budget_key(account),
        };
        let r = f(&api);
        if let Err(e) = &r {
            if e.stable_code() == Some(codes::AUTH_EXPIRED) {
                let _ = self.mark_auth(account, "expired");
            }
        }
        r
    }

    fn mark_auth(&self, account: &Account, status: &str) -> Result<()> {
        let now = tamma_core::now_rfc3339();
        self.tx(|tx| {
            let changed = tx.execute(
                "UPDATE connector_accounts SET auth_status = ?2, updated_at = ?3
                 WHERE account_id = ?1 AND auth_status != ?2",
                params![account.account_id, status, now],
            )?;
            if changed > 0 {
                ev(
                    "CONNECTOR.ACCOUNT.CHANGED",
                    json!({
                        "account_id": account.account_id, "kind": account.kind.as_str(),
                        "host": account.host, "status": format!("auth_{status}"),
                        "generation": account.generation,
                    }),
                )
                .tag("accountId", &account.account_id)
                .emit(tx)?;
            }
            Ok(())
        })
    }

    pub(crate) fn validate_command_id(cid: &str) -> Result<()> {
        if cid.is_empty() || cid.len() > 128 || cid.chars().any(char::is_control) {
            return Err(ConnectorError::invalid(
                "command_id must be 1-128 printable characters",
            ));
        }
        Ok(())
    }

    pub(crate) fn mutation_digest(scope: &str, params: &Value) -> Result<String> {
        let mut p = params.clone();
        if let Some(o) = p.as_object_mut() {
            o.remove("confirmed");
            o.remove("command_id");
        }
        Ok(crate::publish::sha256_hex(
            format!("{scope}\n{}", serde_json::to_string(&p)?).as_bytes(),
        ))
    }

    fn check_receipt_in_conn(
        conn: &Connection,
        scope: &str,
        cid: &str,
        digest: &str,
    ) -> Result<Option<Value>> {
        let prior: Option<(String, String)> = conn
            .query_row(
                "SELECT digest, response FROM receipts WHERE scope = ?1 AND command_id = ?2",
                params![scope, cid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((d, response)) = prior {
            if d != digest {
                return Err(ConnectorError::coded(
                    ErrorCode::CommandIdReuse,
                    codes::COMMAND_REUSE,
                    "command_id was already used with different parameters",
                ));
            }
            let mut v: Value = serde_json::from_str(&response)?;
            v["replayed"] = json!(true);
            return Ok(Some(v));
        }
        Ok(None)
    }

    /// Checks receipts and outbox state for a forge command before performing any provider read.
    /// Replays settled receipts offline, repairs receiptless settled rows when unambiguously
    /// identifiable, and refuses changed-parameter reuse on settled or in-flight commands.
    pub(crate) fn replay_or_validate_forge_command(
        &self,
        scope: &'static str,
        cid: &str,
        params: &Value,
    ) -> Result<Option<Value>> {
        Self::validate_command_id(cid)?;
        let digest = Self::mutation_digest(scope, params)?;
        if let Some(replayed) =
            self.read(|c| Self::check_receipt_in_conn(c, scope, cid, &digest))?
        {
            return Ok(Some(replayed));
        }
        let existing: Option<(String, String)> = self.read(|c| {
            Ok(c.query_row(
                "SELECT state, payload_digest FROM outbox_mutations
                 WHERE scope = ?1 AND command_id = ?2",
                params![scope, cid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
        })?;
        if let Some((state, stored_digest)) = existing {
            match state.as_str() {
                "settled" => {
                    if self.repair_settled_forge_receipt(scope, cid) {
                        if let Some(replayed) =
                            self.read(|c| Self::check_receipt_in_conn(c, scope, cid, &digest))?
                        {
                            return Ok(Some(replayed));
                        }
                    }
                    if stored_digest != digest {
                        return Err(ConnectorError::coded(
                            ErrorCode::CommandIdReuse,
                            codes::COMMAND_REUSE,
                            "command_id was already used with different parameters",
                        ));
                    }
                    return Err(ConnectorError::coded(
                        ErrorCode::Conflict,
                        codes::UNCERTAIN,
                        "a previous attempt with this command_id was already settled without a stored receipt; read the resource and retry with a new command_id",
                    ));
                }
                "dispatched" | "uncertain" if stored_digest != digest => {
                    return Err(ConnectorError::coded(
                        ErrorCode::CommandIdReuse,
                        codes::COMMAND_REUSE,
                        "command_id was already used with different parameters",
                    ));
                }
                _ => {}
            }
        }
        Ok(None)
    }

    /// Runs one governed, idempotent effect (see the module docs).
    pub(crate) fn mutate(
        &self,
        m: Mutation<'_>,
        f: impl FnOnce() -> Result<(Value, Commit)>,
    ) -> Result<Value> {
        let digest = Self::mutation_digest(m.scope, m.params)?;
        let is_forge_reconcilable = matches!(m.scope, "forge.pr.create" | "forge.pr.merge");
        if let Some(cid) = &m.command_id {
            Self::validate_command_id(cid)?;
            if let Some(v) = self.read(|c| Self::check_receipt_in_conn(c, m.scope, cid, &digest))? {
                return Ok(v);
            }
            let existing: Option<(String, String)> = self.read(|c| {
                Ok(c.query_row(
                    "SELECT state, payload_digest FROM outbox_mutations
                     WHERE scope = ?1 AND command_id = ?2",
                    params![m.scope, cid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?)
            })?;
            if let Some((state, stored_digest)) = existing {
                match state.as_str() {
                    "dispatched" | "uncertain" => {
                        if stored_digest != digest {
                            return Err(ConnectorError::coded(
                                ErrorCode::CommandIdReuse,
                                codes::COMMAND_REUSE,
                                "command_id was already used with different parameters",
                            ));
                        }
                        return Err(ConnectorError::coded(
                            ErrorCode::Conflict,
                            codes::UNCERTAIN,
                            "a previous attempt with this command_id has an unknown outcome; read the resource and retry with a new command_id",
                        ));
                    }
                    "settled" if is_forge_reconcilable => {
                        if self.repair_settled_forge_receipt(m.scope, cid) {
                            if let Some(v) = self
                                .read(|c| Self::check_receipt_in_conn(c, m.scope, cid, &digest))?
                            {
                                return Ok(v);
                            }
                        }
                        if stored_digest != digest {
                            return Err(ConnectorError::coded(
                                ErrorCode::CommandIdReuse,
                                codes::COMMAND_REUSE,
                                "command_id was already used with different parameters",
                            ));
                        }
                        return Err(ConnectorError::coded(
                            ErrorCode::Conflict,
                            codes::UNCERTAIN,
                            "a previous attempt with this command_id was already settled without a stored receipt; read the resource and retry with a new command_id",
                        ));
                    }
                    _ => {}
                }
            }
        }
        let decision = self
            .cfg
            .governance
            .decide_for(m.action_key, &m.account.account_id);
        let governance = json!({"action_key": m.action_key, "decision": decision.as_str(), "confirmed": m.confirmed});
        match decision {
            Decision::Denied => {
                return Err(ConnectorError::coded(
                    ErrorCode::InvalidRequest,
                    codes::GOV_DENIED,
                    format!("`{}` is disabled by the autonomy policy", m.action_key),
                )
                .with_detail(json!({"action_key": m.action_key})))
            }
            Decision::Human if !m.confirmed => {
                return Err(ConnectorError::coded(
                    ErrorCode::InvalidRequest,
                    codes::GOV_CONFIRM,
                    format!(
                        "`{}` needs a human decision at the current autonomy dial; resend with `confirmed: true`",
                        m.action_key
                    ),
                )
                .with_detail(json!({"action_key": m.action_key, "decision": "human"})))
            }
            _ => {}
        }
        let command_id = m
            .command_id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
        let metadata_text = m.metadata.as_ref().map(serde_json::to_string).transpose()?;
        let now = tamma_core::now_rfc3339();
        let lease_until = i64::try_from(now_epoch_secs() + self.cfg.lease_secs).unwrap_or(i64::MAX);
        let now_secs = i64::try_from(now_epoch_secs()).unwrap_or(0);
        // Admission (durable, with its audit event) before any dispatch.
        let concurrent_replay: Option<Value> = self.tx(|tx| {
            if m.command_id.is_some() {
                if let Some(replayed) =
                    Self::check_receipt_in_conn(tx, m.scope, &command_id, &digest)?
                {
                    return Ok(Some(replayed));
                }
                let existing: Option<(String, String, i64)> = tx
                    .query_row(
                        "SELECT state, payload_digest, lease_until FROM outbox_mutations
                         WHERE scope = ?1 AND command_id = ?2",
                        params![m.scope, command_id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                if let Some((state, stored_digest, existing_lease)) = existing {
                    match state.as_str() {
                        "dispatched" | "uncertain" => {
                            if stored_digest != digest {
                                return Err(ConnectorError::coded(
                                    ErrorCode::CommandIdReuse,
                                    codes::COMMAND_REUSE,
                                    "command_id was already used with different parameters",
                                ));
                            }
                            return Err(ConnectorError::coded(
                                ErrorCode::Conflict,
                                codes::UNCERTAIN,
                                "a previous attempt with this command_id has an unknown outcome; read the resource and retry with a new command_id",
                            ));
                        }
                        "admitted" if existing_lease > now_secs => {
                            return Err(ConnectorError::conflict(
                                codes::IN_FLIGHT,
                                "another mutation of this resource is in flight",
                            ));
                        }
                        "settled" if is_forge_reconcilable => {
                            if stored_digest != digest {
                                return Err(ConnectorError::coded(
                                    ErrorCode::CommandIdReuse,
                                    codes::COMMAND_REUSE,
                                    "command_id was already used with different parameters",
                                ));
                            }
                            return Err(ConnectorError::coded(
                                ErrorCode::Conflict,
                                codes::UNCERTAIN,
                                "a previous attempt with this command_id was already settled without a stored receipt; read the resource and retry with a new command_id",
                            ));
                        }
                        _ => {}
                    }
                }
            }
            let busy: i64 = tx.query_row(
                "SELECT COUNT(*) FROM outbox_mutations
                 WHERE target = ?1 AND state IN ('admitted', 'dispatched') AND lease_until > ?2",
                params![m.target, now_secs],
                |r| r.get(0),
            )?;
            if busy > 0 {
                return Err(ConnectorError::conflict(
                    codes::IN_FLIGHT,
                    "another mutation of this resource is in flight",
                ));
            }
            tx.execute(
                "INSERT INTO outbox_mutations (scope, command_id, actor, action_key, account_id,
                    account_generation, target, payload_digest, governance, state, lease_until,
                    attempts, detail, metadata, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'admitted', ?10, 1, NULL, ?11, ?12, ?12)
                 ON CONFLICT (scope, command_id) DO UPDATE SET
                    actor = excluded.actor,
                    action_key = excluded.action_key,
                    account_id = excluded.account_id,
                    account_generation = excluded.account_generation,
                    target = excluded.target,
                    payload_digest = excluded.payload_digest,
                    governance = excluded.governance,
                    metadata = excluded.metadata,
                    state = 'admitted',
                    detail = NULL,
                    attempts = outbox_mutations.attempts + 1,
                    lease_until = excluded.lease_until,
                    updated_at = excluded.updated_at",
                params![
                    m.scope,
                    command_id,
                    m.principal,
                    m.action_key,
                    m.account.account_id,
                    i64::try_from(m.account.generation).unwrap_or(0),
                    m.target,
                    digest,
                    governance.to_string(),
                    lease_until,
                    metadata_text,
                    now,
                ],
            )?;
            ev(
                "CONNECTOR.MUTATION.ADMITTED",
                json!({"command_id": command_id, "action": m.scope, "account_id": m.account.account_id,
                       "target": m.target, "governance": governance}),
            )
            .tag("accountId", &m.account.account_id)
            .emit(tx)?;
            Ok(None)
        })?;
        if let Some(replayed) = concurrent_replay {
            return Ok(replayed);
        }
        // Dequeue: recheck the binding generation, then dispatch.
        let current = self.read(|c| accounts::load(c, &m.account.account_id))?;
        let fenced = current
            .as_ref()
            .is_none_or(|a| a.generation != m.account.generation || a.status != "active");
        let set_state = |state: &str, detail: Option<&str>| -> Result<()> {
            let now = tamma_core::now_rfc3339();
            self.read(|c| {
                c.execute(
                    "UPDATE outbox_mutations SET state = ?3, detail = COALESCE(?4, detail), updated_at = ?5
                     WHERE scope = ?1 AND command_id = ?2",
                    params![m.scope, command_id, state, detail, now],
                )?;
                Ok(())
            })
        };
        if fenced {
            set_state(
                "quarantined",
                Some("account generation changed before dispatch"),
            )?;
            return Err(ConnectorError::conflict(
                codes::STALE_GENERATION,
                "the account was relinked or removed after this effect was admitted",
            ));
        }
        set_state("dispatched", None)?;
        match f() {
            Ok((response, commit)) => {
                let response_text = serde_json::to_string(&response)?;
                let scope = m.scope;
                let account_id = m.account.account_id.clone();
                let target = m.target.clone();
                let keep_receipt = m.command_id.is_some();
                let cid = command_id.clone();
                let mut final_response = self.tx(move |tx| {
                    commit(tx)?;
                    let now = tamma_core::now_rfc3339();
                    tx.execute(
                        "UPDATE outbox_mutations SET state = 'settled', updated_at = ?3
                         WHERE scope = ?1 AND command_id = ?2",
                        params![scope, cid, now],
                    )?;
                    let stored_response = if keep_receipt {
                        let inserted = tx.execute(
                            "INSERT INTO receipts (scope, command_id, digest, response, created_at)
                             VALUES (?1, ?2, ?3, ?4, ?5)
                             ON CONFLICT (scope, command_id) DO NOTHING",
                            params![scope, cid, digest, response_text, now],
                        )?;
                        if inserted == 0 {
                            let (existing_digest, existing_raw): (String, String) = tx.query_row(
                                "SELECT digest, response FROM receipts
                                 WHERE scope = ?1 AND command_id = ?2",
                                params![scope, cid],
                                |r| Ok((r.get(0)?, r.get(1)?)),
                            )?;
                            if existing_digest != digest {
                                return Err(ConnectorError::coded(
                                    ErrorCode::CommandIdReuse,
                                    codes::COMMAND_REUSE,
                                    "command_id was already used with different parameters",
                                ));
                            }
                            serde_json::from_str(&existing_raw)?
                        } else {
                            response
                        }
                    } else {
                        response
                    };
                    ev(
                        "CONNECTOR.MUTATION.SETTLED",
                        json!({"command_id": cid, "action": scope, "account_id": account_id,
                               "target": target, "outcome": "settled", "governance": governance}),
                    )
                    .tag("accountId", &account_id)
                    .emit(tx)?;
                    Ok(stored_response)
                })?;
                final_response["command_id"] = json!(command_id);
                Ok(final_response)
            }
            Err(e) => {
                let outcome = if e.is_uncertain() {
                    "uncertain"
                } else {
                    "failed"
                };
                let code = e.stable_code().unwrap_or("error").to_owned();
                let scope = m.scope;
                let account_id = m.account.account_id.clone();
                let target = m.target.clone();
                let cid = command_id.clone();
                self.tx(move |tx| {
                    tx.execute(
                        "UPDATE outbox_mutations SET state = ?3, detail = ?4, updated_at = ?5
                         WHERE scope = ?1 AND command_id = ?2 AND state != 'settled'",
                        params![scope, cid, outcome, code, tamma_core::now_rfc3339()],
                    )?;
                    ev(
                        "CONNECTOR.MUTATION.SETTLED",
                        json!({"command_id": cid, "action": scope, "account_id": account_id,
                               "target": target, "outcome": outcome, "error_code": code}),
                    )
                    .tag("accountId", &account_id)
                    .emit(tx)?;
                    Ok(())
                })?;
                Err(e.with_detail(json!({"command_id": command_id})))
            }
        }
    }

    /// Governance check for multi-step effects (stack merge) that do not use [`mutate`].
    pub(crate) fn govern(&self, action_key: &str, confirmed: bool) -> Result<Value> {
        let decision = self.cfg.governance.decide(action_key);
        match decision {
            Decision::Denied => Err(ConnectorError::coded(
                ErrorCode::InvalidRequest,
                codes::GOV_DENIED,
                format!("`{action_key}` is disabled by the autonomy policy"),
            )),
            Decision::Human if !confirmed => Err(ConnectorError::coded(
                ErrorCode::InvalidRequest,
                codes::GOV_CONFIRM,
                format!("`{action_key}` needs a human decision; resend with `confirmed: true`"),
            )
            .with_detail(json!({"action_key": action_key, "decision": "human"}))),
            _ => Ok(
                json!({"action_key": action_key, "decision": decision.as_str(), "confirmed": confirmed}),
            ),
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service_recovery.rs"]
mod service_recovery;
