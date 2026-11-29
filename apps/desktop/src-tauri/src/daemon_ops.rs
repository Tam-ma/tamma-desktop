//! Closed, typed read/act operations against a live `tammad` (Stories D5-4, D5-5, D9-4,
//! and the Usage & Limits surface).
//!
//! This is deliberately **not** a generic JSON-RPC passthrough: the webview names one
//! [`DaemonOp`] variant, every field is bounded and validated here, and each variant maps to
//! exactly one fixed tammad method. Anything else fails to deserialize. Mutating ops that
//! tammad routes through D4 governance (restore, thread cancel / merge-back, review post,
//! credit redemption) still get the daemon's own confirmation semantics.

use crate::daemon_client::{new_command_id, ClientError};
use crate::daemon_link::Link;
use crate::ipc::CommandError;
use serde::Deserialize;
use serde_json::{json, Map, Value};

const MAX_ID: usize = 128;
const MAX_PATH: usize = 4096;
const MAX_BODY: usize = 16_000;
const MAX_CONFIG: usize = 256 * 1024;
const MAX_PTY_WRITE: usize = 64 * 1024;
const MAX_COMMENTS: usize = 50;

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DiffCursor {
    pub file: u64,
    pub hunk: u64,
    pub row: u64,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PtyCursor {
    pub epoch: String,
    pub offset: u64,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReviewComment {
    pub path: String,
    pub line: u32,
    pub body: String,
}

/// The complete set of operations the desktop may run against tammad.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum DaemonOp {
    // -- D5-4 turn-scoped diffs, checkpoints, PR / CI / stacks -----------------
    WorktreeList {
        #[serde(default)]
        repo_path: Option<String>,
    },
    DiffPage {
        #[serde(default)]
        checkpoint_id: Option<String>,
        #[serde(default)]
        worktree_id: Option<String>,
        #[serde(default)]
        turn_id: Option<String>,
        #[serde(default)]
        cursor: Option<DiffCursor>,
        #[serde(default)]
        max_rows: Option<u32>,
    },
    CheckpointRestore {
        checkpoint_id: String,
        expected_generation: u64,
    },
    PrRead {
        repo: String,
        number: u64,
        #[serde(default)]
        account_id: Option<String>,
    },
    CiChecks {
        repo: String,
        number: u64,
        #[serde(default)]
        account_id: Option<String>,
    },
    PrReview {
        repo: String,
        number: u64,
        /// The head SHA the reviewer actually read (revision-bound review).
        commit_sha: String,
        body: String,
        #[serde(default)]
        comments: Vec<ReviewComment>,
        #[serde(default)]
        account_id: Option<String>,
        #[serde(default)]
        confirmed: bool,
    },
    StackStatus {
        stack_id: String,
    },
    // -- D5-5 PTY terminals ----------------------------------------------------
    PtyList {},
    PtySpawn {
        #[serde(default)]
        worktree_id: Option<String>,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        rows: Option<u16>,
        #[serde(default)]
        cols: Option<u16>,
    },
    PtyRead {
        terminal_id: String,
        #[serde(default)]
        cursor: Option<PtyCursor>,
        #[serde(default)]
        max_bytes: Option<u32>,
    },
    PtyWrite {
        terminal_id: String,
        fence: u64,
        frame: u64,
        data: String,
    },
    PtyResize {
        terminal_id: String,
        fence: u64,
        frame: u64,
        rows: u16,
        cols: u16,
    },
    PtyLeaseAcquire {
        terminal_id: String,
        #[serde(default)]
        takeover: bool,
    },
    PtyLeaseRelease {
        terminal_id: String,
    },
    // -- Usage & Limits ------------------------------------------------------------
    QuotaSnapshot {
        #[serde(default)]
        instance_id: Option<String>,
    },
    QuotaProbe {
        instance_id: String,
    },
    QuotaRedeem {
        instance_id: String,
        credit_id: String,
        #[serde(default)]
        window_id: Option<String>,
    },
    BudgetStatus {
        #[serde(default)]
        scope: Option<String>,
    },
    RoutingSimulate {
        #[serde(default)]
        role: Option<String>,
        #[serde(default)]
        task_type: Option<String>,
        #[serde(default)]
        phase: Option<String>,
        #[serde(default)]
        estimated_input_tokens: Option<u64>,
    },
    // -- D9-4 thread tree, config studio, legacy import -------------------------
    ThreadList {
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        limit: Option<u32>,
    },
    ThreadTree {
        thread_id: String,
    },
    ThreadFork {
        parent_thread_id: String,
        role: String,
        task: String,
        #[serde(default)]
        target_instance_id: Option<String>,
    },
    ThreadCancel {
        thread_id: String,
        #[serde(default)]
        reason: Option<String>,
    },
    ThreadMergeBack {
        thread_id: String,
    },
    ConfigResolve {
        #[serde(default)]
        repo_path: Option<String>,
        #[serde(default)]
        toml: bool,
    },
    ConfigLayers {
        #[serde(default)]
        repo_path: Option<String>,
    },
    ConfigValidate {
        content: String,
        #[serde(default)]
        repo_path: Option<String>,
    },
    ConfigProvenance {
        path: String,
        #[serde(default)]
        repo_path: Option<String>,
    },
    ImportLegacy {
        archive_path: String,
        #[serde(default)]
        dry_run: bool,
    },
    ImportStatus {
        #[serde(default)]
        import_id: Option<String>,
    },
    ImportReauthComplete {
        requirement_id: String,
    },
}

fn bad(message: impl Into<String>) -> CommandError {
    CommandError {
        code: "DAEMON_OP.INVALID".into(),
        message: message.into(),
    }
}

fn id(field: &str, v: &str) -> Result<String, CommandError> {
    let t = v.trim();
    if t.is_empty() || t.len() > MAX_ID || t.chars().any(char::is_control) {
        return Err(bad(format!(
            "{field} must be 1-{MAX_ID} printable characters"
        )));
    }
    Ok(t.to_owned())
}

fn opt_id(field: &str, v: &Option<String>) -> Result<Option<String>, CommandError> {
    v.as_deref().map(|s| id(field, s)).transpose()
}

fn text(field: &str, v: &str, max: usize) -> Result<String, CommandError> {
    if v.len() > max || v.contains('\0') {
        return Err(bad(format!("{field} must be at most {max} bytes")));
    }
    Ok(v.to_owned())
}

fn abs_path(field: &str, v: &str) -> Result<String, CommandError> {
    let p = text(field, v.trim(), MAX_PATH)?;
    let absolute = p.starts_with('/') || (p.len() > 2 && p.as_bytes()[1] == b':');
    if !absolute || p.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(bad(format!(
            "{field} must be an absolute path without `..`"
        )));
    }
    Ok(p)
}

fn opt_path(field: &str, v: &Option<String>) -> Result<Option<String>, CommandError> {
    v.as_deref().map(|s| abs_path(field, s)).transpose()
}

fn repo(v: &str) -> Result<String, CommandError> {
    let t = v.trim();
    let ok = t.split('/').count() == 2
        && t.split('/').all(|s| {
            !s.is_empty()
                && s.len() <= 100
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        });
    if !ok {
        return Err(bad("repo must be `owner/name`"));
    }
    Ok(t.to_owned())
}

fn sha(v: &str) -> Result<String, CommandError> {
    let t = v.trim();
    if !(7..=64).contains(&t.len()) || !t.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(bad("commit_sha must be a 7-64 character hex SHA"));
    }
    Ok(t.to_ascii_lowercase())
}

/// Inserts `key` only when the value is present (tammad params deny unknown/null noise).
fn put<T: serde::Serialize>(m: &mut Map<String, Value>, key: &str, v: Option<T>) {
    if let Some(v) = v {
        m.insert(key.to_owned(), json!(v));
    }
}

/// Maps one op to its fixed tammad method and validated params.
pub fn plan(op: &DaemonOp) -> Result<(&'static str, Value), CommandError> {
    let mut m = Map::new();
    let method = match op {
        DaemonOp::WorktreeList { repo_path } => {
            put(&mut m, "repo_path", opt_path("repo_path", repo_path)?);
            "worktree.list"
        }
        DaemonOp::DiffPage {
            checkpoint_id,
            worktree_id,
            turn_id,
            cursor,
            max_rows,
        } => {
            let cp = opt_id("checkpoint_id", checkpoint_id)?;
            let wt = opt_id("worktree_id", worktree_id)?;
            let turn = opt_id("turn_id", turn_id)?;
            if cp.is_none() && (wt.is_none() || turn.is_none()) {
                return Err(bad("pass checkpoint_id, or worktree_id and turn_id"));
            }
            put(&mut m, "checkpoint_id", cp);
            put(&mut m, "worktree_id", wt);
            put(&mut m, "turn_id", turn);
            put(
                &mut m,
                "cursor",
                cursor.map(|c| json!({"file": c.file, "hunk": c.hunk, "row": c.row})),
            );
            put(&mut m, "max_rows", max_rows.map(|n| n.clamp(1, 2000)));
            "worktree.diff"
        }
        DaemonOp::CheckpointRestore {
            checkpoint_id,
            expected_generation,
        } => {
            m.insert(
                "checkpoint_id".into(),
                json!(id("checkpoint_id", checkpoint_id)?),
            );
            m.insert("expected_generation".into(), json!(expected_generation));
            "worktree.restore"
        }
        DaemonOp::PrRead {
            repo: r,
            number,
            account_id,
        } => {
            m.insert("repo".into(), json!(repo(r)?));
            m.insert("number".into(), json!(number));
            put(&mut m, "account_id", opt_id("account_id", account_id)?);
            "forge.pr.read"
        }
        DaemonOp::CiChecks {
            repo: r,
            number,
            account_id,
        } => {
            m.insert("repo".into(), json!(repo(r)?));
            m.insert("number".into(), json!(number));
            put(&mut m, "account_id", opt_id("account_id", account_id)?);
            "forge.ci.checks"
        }
        DaemonOp::PrReview {
            repo: r,
            number,
            commit_sha,
            body,
            comments,
            account_id,
            confirmed,
        } => {
            if comments.len() > MAX_COMMENTS {
                return Err(bad(format!("at most {MAX_COMMENTS} inline comments")));
            }
            let comments = comments
                .iter()
                .map(|c| {
                    Ok(json!({
                        "path": text("comment path", c.path.trim(), 1024)?,
                        "line": c.line.max(1),
                        "body": text("comment body", &c.body, MAX_BODY)?,
                    }))
                })
                .collect::<Result<Vec<_>, CommandError>>()?;
            m.insert("repo".into(), json!(repo(r)?));
            m.insert("number".into(), json!(number));
            m.insert("event".into(), json!("comment"));
            m.insert("commit_sha".into(), json!(sha(commit_sha)?));
            m.insert("body".into(), json!(text("body", body, MAX_BODY)?));
            m.insert("comments".into(), json!(comments));
            m.insert("confirmed".into(), json!(confirmed));
            m.insert("command_id".into(), json!(new_command_id()));
            put(&mut m, "account_id", opt_id("account_id", account_id)?);
            "forge.pr.review"
        }
        DaemonOp::StackStatus { stack_id } => {
            m.insert("stack_id".into(), json!(id("stack_id", stack_id)?));
            "stack.status"
        }
        DaemonOp::PtyList {} => "pty.list",
        DaemonOp::PtySpawn {
            worktree_id,
            cwd,
            rows,
            cols,
        } => {
            let wt = opt_id("worktree_id", worktree_id)?;
            let cwd = opt_path("cwd", cwd)?;
            if wt.is_none() && cwd.is_none() {
                return Err(bad("pass worktree_id or cwd"));
            }
            put(&mut m, "worktree_id", wt);
            put(&mut m, "cwd", cwd);
            put(&mut m, "rows", rows.map(|r| r.clamp(2, 500)));
            put(&mut m, "cols", cols.map(|c| c.clamp(2, 1000)));
            "pty.spawn"
        }
        DaemonOp::PtyRead {
            terminal_id,
            cursor,
            max_bytes,
        } => {
            m.insert("terminal_id".into(), json!(id("terminal_id", terminal_id)?));
            if let Some(c) = cursor {
                m.insert(
                    "cursor".into(),
                    json!({"epoch": id("epoch", &c.epoch)?, "offset": c.offset}),
                );
            }
            put(
                &mut m,
                "max_bytes",
                max_bytes.map(|b| b.clamp(1, 256 * 1024)),
            );
            "pty.read"
        }
        DaemonOp::PtyWrite {
            terminal_id,
            fence,
            frame,
            data,
        } => {
            if data.is_empty() {
                return Err(bad("data must not be empty"));
            }
            m.insert("terminal_id".into(), json!(id("terminal_id", terminal_id)?));
            m.insert("fence".into(), json!(fence));
            m.insert("frame".into(), json!(frame));
            m.insert("data".into(), json!(text("data", data, MAX_PTY_WRITE)?));
            "pty.write"
        }
        DaemonOp::PtyResize {
            terminal_id,
            fence,
            frame,
            rows,
            cols,
        } => {
            m.insert("terminal_id".into(), json!(id("terminal_id", terminal_id)?));
            m.insert("fence".into(), json!(fence));
            m.insert("frame".into(), json!(frame));
            m.insert("rows".into(), json!((*rows).clamp(2, 500)));
            m.insert("cols".into(), json!((*cols).clamp(2, 1000)));
            "pty.resize"
        }
        DaemonOp::PtyLeaseAcquire {
            terminal_id,
            takeover,
        } => {
            m.insert("terminal_id".into(), json!(id("terminal_id", terminal_id)?));
            m.insert("takeover".into(), json!(takeover));
            "pty.lease.acquire"
        }
        DaemonOp::PtyLeaseRelease { terminal_id } => {
            m.insert("terminal_id".into(), json!(id("terminal_id", terminal_id)?));
            "pty.lease.release"
        }
        DaemonOp::QuotaSnapshot { instance_id } => {
            put(&mut m, "instance_id", opt_id("instance_id", instance_id)?);
            "provider.quota.snapshot"
        }
        DaemonOp::QuotaProbe { instance_id } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            "provider.quota.probe"
        }
        DaemonOp::QuotaRedeem {
            instance_id,
            credit_id,
            window_id,
        } => {
            m.insert("command_id".into(), json!(new_command_id()));
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            m.insert("credit_id".into(), json!(id("credit_id", credit_id)?));
            put(&mut m, "window_id", opt_id("window_id", window_id)?);
            "provider.quota.redeem"
        }
        DaemonOp::BudgetStatus { scope } => {
            put(&mut m, "scope", opt_id("scope", scope)?);
            "provider.budget.status"
        }
        DaemonOp::RoutingSimulate {
            role,
            task_type,
            phase,
            estimated_input_tokens,
        } => {
            put(&mut m, "role", opt_id("role", role)?);
            put(&mut m, "task_type", opt_id("task_type", task_type)?);
            put(&mut m, "phase", opt_id("phase", phase)?);
            put(&mut m, "estimated_input_tokens", *estimated_input_tokens);
            "provider.routing.simulate"
        }
        DaemonOp::ThreadList { project_id, limit } => {
            put(&mut m, "project_id", opt_id("project_id", project_id)?);
            put(&mut m, "limit", limit.map(|l| l.clamp(1, 500)));
            "thread.list"
        }
        DaemonOp::ThreadTree { thread_id } => {
            m.insert("thread_id".into(), json!(id("thread_id", thread_id)?));
            "thread.tree"
        }
        DaemonOp::ThreadFork {
            parent_thread_id,
            role,
            task,
            target_instance_id,
        } => {
            m.insert(
                "parent_thread_id".into(),
                json!(id("parent_thread_id", parent_thread_id)?),
            );
            m.insert("role".into(), json!(id("role", role)?));
            m.insert("task".into(), json!(text("task", task.trim(), MAX_BODY)?));
            m.insert(
                "fork_from".into(),
                json!(id("parent_thread_id", parent_thread_id)?),
            );
            m.insert("command_id".into(), json!(new_command_id()));
            put(
                &mut m,
                "target_instance_id",
                opt_id("target_instance_id", target_instance_id)?,
            );
            "thread.delegate"
        }
        DaemonOp::ThreadCancel { thread_id, reason } => {
            m.insert("thread_id".into(), json!(id("thread_id", thread_id)?));
            put(
                &mut m,
                "reason",
                reason
                    .as_deref()
                    .map(|r| text("reason", r, 1000))
                    .transpose()?,
            );
            "thread.cancel"
        }
        DaemonOp::ThreadMergeBack { thread_id } => {
            m.insert("thread_id".into(), json!(id("thread_id", thread_id)?));
            "thread.merge_back"
        }
        DaemonOp::ConfigResolve { repo_path, toml } => {
            put(&mut m, "repo_path", opt_path("repo_path", repo_path)?);
            if *toml {
                m.insert("format".into(), json!("toml"));
            }
            "config.resolve"
        }
        DaemonOp::ConfigLayers { repo_path } => {
            put(&mut m, "repo_path", opt_path("repo_path", repo_path)?);
            "config.layers"
        }
        DaemonOp::ConfigValidate { content, repo_path } => {
            m.insert(
                "content".into(),
                json!(text("content", content, MAX_CONFIG)?),
            );
            m.insert("format".into(), json!("toml"));
            put(&mut m, "repo_path", opt_path("repo_path", repo_path)?);
            "config.validate"
        }
        DaemonOp::ConfigProvenance { path, repo_path } => {
            let p = path.trim();
            if p.is_empty()
                || p.len() > 256
                || !p
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
            {
                return Err(bad("path must be a dotted config key"));
            }
            m.insert("path".into(), json!(p));
            put(&mut m, "repo_path", opt_path("repo_path", repo_path)?);
            "config.provenance"
        }
        DaemonOp::ImportLegacy {
            archive_path,
            dry_run,
        } => {
            m.insert(
                "archive_path".into(),
                json!(abs_path("archive_path", archive_path)?),
            );
            m.insert("dry_run".into(), json!(dry_run));
            "import.legacy_v1"
        }
        DaemonOp::ImportStatus { import_id } => {
            put(&mut m, "import_id", opt_id("import_id", import_id)?);
            "import.status"
        }
        DaemonOp::ImportReauthComplete { requirement_id } => {
            m.insert(
                "requirement_id".into(),
                json!(id("requirement_id", requirement_id)?),
            );
            "import.reauth.complete"
        }
    };
    Ok((method, Value::Object(m)))
}

fn client_error(e: ClientError) -> CommandError {
    CommandError {
        code: e.code().to_owned(),
        message: e.to_string(),
    }
}

/// Runs one typed op against the attached tammad.
#[tauri::command]
pub async fn daemon_call(link: Link<'_>, op: DaemonOp) -> Result<Value, CommandError> {
    let (method, params) = plan(&op)?;
    let client = link.client().await.ok_or_else(|| CommandError {
        code: "DAEMON.NOT_CONNECTED".into(),
        message: "tammad is not connected".into(),
    })?;
    client.call(method, params).await.map_err(client_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(v: Value) -> Result<DaemonOp, serde_json::Error> {
        serde_json::from_value(v)
    }

    #[test]
    fn every_op_maps_to_one_fixed_method() {
        let cases = [
            (json!({"op": "pty_list"}), "pty.list"),
            (json!({"op": "worktree_list"}), "worktree.list"),
            (
                json!({"op": "diff_page", "checkpoint_id": "cp-1"}),
                "worktree.diff",
            ),
            (
                json!({"op": "checkpoint_restore", "checkpoint_id": "cp-1", "expected_generation": 3}),
                "worktree.restore",
            ),
            (
                json!({"op": "pr_read", "repo": "acme/app", "number": 7}),
                "forge.pr.read",
            ),
            (
                json!({"op": "ci_checks", "repo": "acme/app", "number": 7}),
                "forge.ci.checks",
            ),
            (
                json!({"op": "stack_status", "stack_id": "s1"}),
                "stack.status",
            ),
            (
                json!({"op": "pty_lease_acquire", "terminal_id": "t1", "takeover": true}),
                "pty.lease.acquire",
            ),
            (
                json!({"op": "pty_lease_release", "terminal_id": "t1"}),
                "pty.lease.release",
            ),
            (json!({"op": "quota_snapshot"}), "provider.quota.snapshot"),
            (json!({"op": "budget_status"}), "provider.budget.status"),
            (
                json!({"op": "routing_simulate", "role": "coder"}),
                "provider.routing.simulate",
            ),
            (
                json!({"op": "thread_tree", "thread_id": "th-1"}),
                "thread.tree",
            ),
            (
                json!({"op": "thread_merge_back", "thread_id": "th-1"}),
                "thread.merge_back",
            ),
            (
                json!({"op": "config_resolve", "toml": true}),
                "config.resolve",
            ),
            (
                json!({"op": "config_validate", "content": "autonomy = 80"}),
                "config.validate",
            ),
            (
                json!({"op": "config_provenance", "path": "routing.default"}),
                "config.provenance",
            ),
            (
                json!({"op": "import_legacy", "archive_path": "/tmp/export.tar", "dry_run": true}),
                "import.legacy_v1",
            ),
            (
                json!({"op": "import_reauth_complete", "requirement_id": "rq-1"}),
                "import.reauth.complete",
            ),
        ];
        for (raw, method) in cases {
            let parsed = op(raw.clone()).unwrap_or_else(|e| panic!("{raw}: {e}"));
            assert_eq!(plan(&parsed).expect("valid op").0, method, "{raw}");
        }
    }

    #[test]
    fn unknown_ops_and_fields_are_rejected() {
        assert!(op(json!({"op": "daemon_shutdown"})).is_err());
        assert!(op(json!({"op": "raw", "method": "daemon.shutdown"})).is_err());
        assert!(op(json!({"op": "pty_list", "method": "daemon.shutdown"})).is_err());
    }

    #[test]
    fn params_are_validated_and_bounded() {
        let diff = op(json!({"op": "diff_page", "worktree_id": "w"})).unwrap();
        assert!(plan(&diff).is_err(), "needs checkpoint_id or worktree+turn");
        let rel = op(json!({"op": "import_legacy", "archive_path": "../etc/passwd"})).unwrap();
        assert!(plan(&rel).is_err());
        let traversal = op(json!({"op": "import_legacy", "archive_path": "/a/../b"})).unwrap();
        assert!(plan(&traversal).is_err());
        let bad_repo = op(json!({"op": "pr_read", "repo": "acme", "number": 1})).unwrap();
        assert!(plan(&bad_repo).is_err());
        let bad_sha = op(
            json!({"op": "pr_review", "repo": "a/b", "number": 1, "commit_sha": "zz", "body": "x"}),
        )
        .unwrap();
        assert!(plan(&bad_sha).is_err());
        let rows =
            op(json!({"op": "diff_page", "checkpoint_id": "c", "max_rows": 999999})).unwrap();
        assert_eq!(plan(&rows).unwrap().1["max_rows"], json!(2000));
    }

    #[test]
    fn review_is_revision_bound_and_receipted() {
        let review = op(json!({
            "op": "pr_review", "repo": "acme/app", "number": 4,
            "commit_sha": "ABCDEF1234", "body": "lgtm",
            "comments": [{"path": "src/a.rs", "line": 3, "body": "nit"}]
        }))
        .unwrap();
        let (method, params) = plan(&review).unwrap();
        assert_eq!(method, "forge.pr.review");
        assert_eq!(params["commit_sha"], json!("abcdef1234"));
        assert_eq!(params["event"], json!("comment"));
        assert!(params["command_id"].as_str().is_some_and(|s| !s.is_empty()));
    }
}
