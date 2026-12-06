//! The field allowlist for every remote read (MOBILE-REMOTE §5, MULTI-DEVICE-SYNC §4).
//!
//! A paired device's read reply is rebuilt from named fields only: [`remote_reply`] walks the
//! local read model by the method's [`Shape`] and copies nothing it does not name. A local
//! path, a command line, a context-store reference or a credential in any other field of the
//! row, projection or payload stays on this computer, whatever a later change adds to the
//! local read model. Every kept string is also passed through [`tamma_core::redact::redact`],
//! so a token pasted into a title or message reaches the device as `[REDACTED]`.
//!
//! [`REMOTE_READS`] names the shape of each remote read method, and `NOT_REMOTE_READS` (test only) names
//! every other remote method and why it has none. A test checks the two lists against the
//! Saqr gateway's [`tamma_saqr::allowlist::REMOTE_METHODS`], so a new remote method cannot
//! ship without a decision here.

use serde_json::{Map, Value};

/// How one value of a remote reply is copied.
#[derive(Debug)]
pub(crate) enum Shape {
    /// A JSON scalar (null, boolean, number or string), with strings redacted. An object or
    /// a list in its place is left out.
    Scalar,
    /// A list whose every item is copied by the inner shape.
    List(&'static Shape),
    /// An object of which only the named fields are copied, each by its own shape.
    Fields(&'static [(&'static str, Shape)]),
    /// An object keyed by local ids (a run's outputs by stage id): every entry is copied by
    /// the inner shape, and an entry with nothing left after it is left out.
    Keyed(&'static Shape),
    /// The first shape that matches the value's JSON kind.
    Either(&'static Shape, &'static Shape),
}

use Shape::{Either, Fields, Keyed, List, Scalar};

/// Copies `value` by `shape`, or `None` when its JSON kind does not match the shape. Fields
/// absent from `value` stay absent, so a client sees no new nulls.
pub(crate) fn project(value: &Value, shape: &Shape) -> Option<Value> {
    match (shape, value) {
        (Scalar, Value::String(s)) => Some(Value::String(tamma_core::redact::redact(s))),
        (Scalar, Value::Null | Value::Bool(_) | Value::Number(_)) => Some(value.clone()),
        (List(item), Value::Array(items)) => Some(Value::Array(
            items.iter().filter_map(|v| project(v, item)).collect(),
        )),
        (Fields(fields), Value::Object(obj)) => Some(Value::Object(
            fields
                .iter()
                .filter_map(|(name, shape)| {
                    let v = project(obj.get(*name)?, shape)?;
                    Some(((*name).to_owned(), v))
                })
                .collect::<Map<_, _>>(),
        )),
        (Keyed(entry), Value::Object(obj)) => Some(Value::Object(
            obj.iter()
                .filter_map(|(key, v)| {
                    let v = project(v, entry)?;
                    let empty = v.as_object().is_some_and(Map::is_empty);
                    (!empty).then(|| (tamma_core::redact::redact(key), v))
                })
                .collect(),
        )),
        (Either(first, second), _) => project(value, first).or_else(|| project(value, second)),
        _ => None,
    }
}

/// What a paired device receives for a `method` reply: the reply projected through the
/// method's allowlist, or the reply as is for a method that is not a remote read.
pub(crate) fn remote_reply(method: &str, reply: Value) -> Value {
    match REMOTE_READS.iter().find(|(m, _)| *m == method) {
        Some((_, shape)) => project(&reply, shape).unwrap_or_else(|| Value::Object(Map::new())),
        None => reply,
    }
}

/// Remote methods that are not reads of a local read model, and why they need no shape here.
/// Only a test reads it: it is the record that each such method was decided on.
#[cfg(test)]
pub(crate) const NOT_REMOTE_READS: &[(&str, &str)] = &[
    (
        "orc.prompt",
        "write; reply stripped by without_local_proposals",
    ),
    ("orc.steer", "write; delivery receipt only"),
    ("orc.stop", "write; delivery receipt only"),
    (
        "task.respond",
        "write; reply stripped by without_local_task_details",
    ),
    (
        "device.list",
        "answered inside tamma_saqr from its own named device fields",
    ),
    (
        "command.status",
        "answered inside tamma_saqr from stored receipts of remote replies",
    ),
    (
        "peer.message.deliver",
        "desktop peer of the same account, not a read",
    ),
    (
        "peer.message.reply",
        "desktop peer of the same account, not a read",
    ),
    (
        "peer.message.ack",
        "desktop peer of the same account, not a read",
    ),
];

/// Every remote read method and the only fields of its reply that leave this computer.
pub(crate) const REMOTE_READS: &[(&str, &Shape)] = &[
    ("remote.ping", &PING),
    ("events.resume", &EVENTS_RESUME),
    ("thread.list", &THREAD_LIST),
    ("thread.read", &THREAD_READ),
    ("inbox.list", &INBOX_LIST),
    ("workflow.list", &WORKFLOW_LIST),
    ("workflow.read", &WORKFLOW_READ),
    ("diff.read", &DIFF_READ),
    ("quota.read", &QUOTA_READ),
];

const PING: Shape = Fields(&[("ok", Scalar)]);

const EVENTS_RESUME: Shape = Fields(&[
    ("seq", Scalar),
    ("storeId", Scalar),
    ("snapshot", Scalar),
    ("hasMore", Scalar),
    (
        "events",
        List(&Fields(&[
            ("seq", Scalar),
            ("type", Scalar),
            ("subject", Fields(&[("kind", Scalar), ("id", Scalar)])),
        ])),
    ),
]);

/// A thread row of `thread.list`: what the iOS and Android thread lists show (title, project,
/// branch, state, summary) and the ids they link by. iOS drops every thread whose
/// `parent_thread_id` is absent, so it stays, null for a top-level thread. `task`, the thread's
/// opening request in the person's words, stays only because Android shows it when a thread
/// has no summary yet.
const THREAD_LIST: Shape = Fields(&[(
    "threads",
    List(&Fields(&[
        ("thread_id", Scalar),
        ("parent_thread_id", Scalar),
        ("root_workflow_id", Scalar),
        ("project_id", Scalar),
        ("title", Scalar),
        ("branch", Scalar),
        ("work_state", Scalar),
        ("requires_approval", Scalar),
        ("summary", Scalar),
        ("task", Scalar),
    ])),
)]);

/// `thread.read`: the transcript (messages and output text), the attempts that say how long and
/// on which model a turn ran, the sub-threads, and the thread's state and last failure. A
/// thread's context entries, notices, approvals, cleanup outcomes, attempt hand-offs, folder,
/// worktree and options stay on this computer.
const THREAD_READ: Shape = Fields(&[
    (
        "thread",
        Fields(&[
            ("thread_id", Scalar),
            ("work_state", Scalar),
            ("autonomy_level", Scalar),
            ("last_error", Scalar),
            ("updated_at", Scalar),
        ]),
    ),
    (
        "messages",
        List(&Fields(&[
            ("message_id", Scalar),
            ("ordinal", Scalar),
            ("state", Scalar),
            ("mode", Scalar),
            ("sender_kind", Scalar),
            ("text", Scalar),
            ("created_at", Scalar),
        ])),
    ),
    (
        "outputs",
        List(&Fields(&[
            ("output_id", Scalar),
            ("attempt_id", Scalar),
            ("created_at", Scalar),
            (
                "payload",
                Either(
                    &Fields(&[("text", Scalar), ("summary", Scalar), ("message", Scalar)]),
                    &Scalar,
                ),
            ),
        ])),
    ),
    (
        "attempts",
        List(&Fields(&[
            ("attempt_id", Scalar),
            ("model_id", Scalar),
            ("provider_instance_id", Scalar),
            ("started_at", Scalar),
            ("finished_at", Scalar),
        ])),
    ),
    (
        "children",
        List(&Fields(&[
            ("thread_id", Scalar),
            ("role_id", Scalar),
            ("work_state", Scalar),
        ])),
    ),
]);

/// `inbox.list`: each decision card's title, summary, reason and closed codes, the revision a
/// `task.respond` compares against, the subject's kind and revision that tie a diff approval to
/// its run, and a not-done question's failed check ids and whether it asks to confirm. The rest of a card's subject (commands, paths, open work, evidence)
/// stays on this computer.
const INBOX_LIST: Shape = Fields(&[
    ("pending_count", Scalar),
    (
        "tasks",
        List(&Fields(&[
            ("task_id", Scalar),
            ("kind", Scalar),
            ("workflow_id", Scalar),
            ("project_id", Scalar),
            ("title", Scalar),
            ("summary", Scalar),
            ("action_key", Scalar),
            ("reason", Scalar),
            ("severity", Scalar),
            ("revision", Scalar),
            ("state", Scalar),
            ("resolved_by", Scalar),
            ("age_ms", Scalar),
            ("created_at", Scalar),
            ("updated_at", Scalar),
            (
                "subject",
                Fields(&[
                    ("kind", Scalar),
                    ("revision", Scalar),
                    ("failed_checks", List(&Scalar)),
                    ("needs_confirmation", Scalar),
                    ("confirm_completion", Scalar),
                ]),
            ),
        ])),
    ),
]);

/// `workflow.list`: each run's ids, status and current stage, and each definition's title.
const WORKFLOW_LIST: Shape = Fields(&[
    (
        "workflows",
        List(&Fields(&[
            ("workflow_id", Scalar),
            ("definition_id", Scalar),
            ("issue_id", Scalar),
            ("project_id", Scalar),
            ("status", Scalar),
            ("stage", Scalar),
        ])),
    ),
    (
        "definitions",
        List(&Fields(&[("id", Scalar), ("title", Scalar)])),
    ),
]);

/// A review a run hands back: its verdict and issues, never its evidence.
const REVIEW: Shape = Fields(&[
    ("verdict", Scalar),
    (
        "issues",
        List(&Fields(&[
            ("id", Scalar),
            ("severity", Scalar),
            ("description", Scalar),
        ])),
    ),
]);

/// A completion check: its verdict and each check's id, result and reason, never the open work
/// a check found.
const CHECKS: Shape = List(&Fields(&[
    ("id", Scalar),
    ("ok", Scalar),
    ("reason", Scalar),
]));

/// `workflow.read`: the run's status, generation (sent back with a stop) and stages, its
/// completion verdict, and of its outputs only each stage's checkpoint and head (which open the
/// stage's diff), its reviews, and a completion check or repair's verdict. Run parameters,
/// escalations, the evidence of done, review evidence, open work and every other output stay
/// on this computer.
const WORKFLOW_READ: Shape = Fields(&[
    ("workflow_id", Scalar),
    ("definition_id", Scalar),
    ("issue_id", Scalar),
    ("project_id", Scalar),
    ("status", Scalar),
    ("generation", Scalar),
    (
        "stages",
        List(&Fields(&[
            ("stage_id", Scalar),
            ("kind", Scalar),
            ("state", Scalar),
        ])),
    ),
    (
        "completion_check",
        Fields(&[("verdict", Scalar), ("checks", CHECKS)]),
    ),
    (
        "outputs",
        Keyed(&Fields(&[
            ("checkpoint_id", Scalar),
            ("head", Scalar),
            ("pending_review_id", Scalar),
            ("pending_review", REVIEW),
            ("previous_review", REVIEW),
            ("target", Scalar),
            ("repair", REVIEW),
            ("verdict", Scalar),
            ("checks", CHECKS),
        ])),
    ),
]);

/// `diff.read`: each file's path and hunks with their rows, and the cursor of the next page.
/// Object ids, modes, sizes and segment attribution stay on this computer.
const DIFF_READ: Shape = Fields(&[
    ("checkpoint_id", Scalar),
    (
        "files",
        List(&Fields(&[
            ("path", Scalar),
            (
                "hunks",
                List(&Fields(&[
                    ("old_start", Scalar),
                    ("old_lines", Scalar),
                    ("new_start", Scalar),
                    ("new_lines", Scalar),
                    ("section", Scalar),
                    (
                        "rows",
                        List(&Fields(&[
                            ("kind", Scalar),
                            ("old_line", Scalar),
                            ("new_line", Scalar),
                            ("text", Scalar),
                        ])),
                    ),
                ])),
            ),
        ])),
    ),
    (
        "next_cursor",
        Fields(&[("file", Scalar), ("hunk", Scalar), ("row", Scalar)]),
    ),
]);

const MONEY: Shape = Fields(&[("micros", Scalar), ("usd", Scalar)]);

/// `quota.read`: each account's name, provider, availability and limit windows, and the cost
/// totals. Credential generations, plans, model lists, budgets and reservations stay on this
/// computer.
const QUOTA_READ: Shape = Fields(&[
    (
        "accounts",
        List(&Fields(&[
            ("instance_id", Scalar),
            ("unavailable", Scalar),
            (
                "projection",
                Fields(&[("account", Scalar), ("provider", Scalar)]),
            ),
            (
                "windows",
                List(&Fields(&[
                    ("kind", Scalar),
                    ("window_duration_mins", Scalar),
                    ("used_percent", Scalar),
                    ("resets_at_ms", Scalar),
                ])),
            ),
        ])),
    ),
    (
        "cost",
        Fields(&[(
            "totals",
            Fields(&[
                ("actual_usd", MONEY),
                ("estimated_usd", MONEY),
                ("imputed_subscription_value_usd", MONEY),
            ]),
        )]),
    ),
]);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeSet;

    /// A GitHub-token-shaped value, assembled at run time so no credential literal is in the
    /// source.
    fn token() -> String {
        ["gh", "p_", &"Q7x".repeat(12)].concat()
    }

    const HOST: &str = "build-7.corp.internal";
    /// A home-folder path, split so the repo's personal-path guard does not match the source.
    const PATH: &str = concat!("/Us", "ers/someone/Code/secret-repo/src/main.rs");
    const COMMAND: &str = "cargo run --release -- --db /var/lib/app.db";
    const CTX: &str = "ctx:v1:blob-7f3a9c";

    /// What an agent did on this computer, as an ACT.* payload records it.
    fn act() -> Value {
        json!({"host": HOST, "path": PATH, "command": COMMAND, "context": CTX, "auth": token()})
    }

    /// Adds local-only fields to every object in `v`, at every depth: a remote reply that
    /// passed any unnamed field through would carry one of them.
    fn poison(v: &mut Value) {
        match v {
            Value::Object(obj) => {
                obj.values_mut().for_each(poison);
                obj.insert("act".into(), act());
                obj.insert("context_ref".into(), json!(CTX));
                obj.insert("credential".into(), json!(token()));
                obj.insert("cwd".into(), json!(PATH));
                obj.insert("command_line".into(), json!(COMMAND));
                obj.insert("host".into(), json!(HOST));
            }
            Value::Array(items) => items.iter_mut().for_each(poison),
            _ => {}
        }
    }

    /// Each remote read's local reply as the daemon builds it, with local detail in the
    /// fields the local model really has, and a token in one field the remote keeps.
    fn local_replies() -> Vec<(&'static str, Value)> {
        let tok = token();
        vec![
            ("remote.ping", json!({"ok": true})),
            (
                "events.resume",
                json!({"seq": 9, "storeId": "s-1", "snapshot": false, "hasMore": false,
                       "events": [{"seq": 9, "type": "THREAD.MESSAGE.APPENDED",
                                   "subject": {"kind": "thread", "id": "t-1"},
                                   "payload": act()}]}),
            ),
            (
                "thread.list",
                json!({"threads": [{
                    "thread_id": "t-1", "parent_thread_id": null, "root_thread_id": "t-1",
                    "project_id": "p-1", "title": format!("Fix login {tok}"),
                    "task": "Fix the login page", "repo_path": PATH, "worktree_path": PATH,
                    "options": {"env": {"TOKEN": tok}, "cwd": PATH}, "branch": "fix/login",
                    "work_state": "working", "status": "running", "last_error": COMMAND,
                    "panel_id": CTX, "waiting_on": [act()],
                }]}),
            ),
            (
                "thread.read",
                json!({
                    "thread": {"thread_id": "t-1", "work_state": "failed", "repo_path": PATH,
                               "worktree_path": PATH, "options": act(), "task": COMMAND,
                               "last_error": format!("auth failed {tok}"),
                               "autonomy_level": 40},
                    "children": [{"thread_id": "t-2", "role_id": "coder", "work_state": "idle"}],
                    "messages": [{"message_id": "m-1", "state": "delivered", "text": "Hello",
                                  "body": "Hello", "sender_thread_id": "t-9",
                                  "sender_attempt_id": "a-9", "hop": 1}],
                    "attempts": [{"attempt_id": "a-1", "model_id": "opus",
                                  "handoff": act(), "switched_from": HOST, "tokens": 5}],
                    "notices": [{"notice_id": 1, "payload": act()}],
                    "context": [{"entry_id": 1, "kind": "ref", "payload": {"ref": CTX}}],
                    "outputs": [{"output_id": 3, "kind": "act", "payload": act()},
                                {"output_id": 4, "payload": {"text": "Done", "detail": act()}},
                                {"output_id": 5, "payload": "Plain"}],
                    "approvals": [{"approval_id": "ap-1", "question": COMMAND}],
                    "cleanup": [{"cancel_id": "c-1", "detail": act()}],
                }),
            ),
            (
                "inbox.list",
                json!({"pending_count": 1, "tasks": [{
                    "task_id": "k-1", "kind": "action", "workflow_id": "w-1",
                    "project_id": "p-1", "bookmark_id": CTX, "issue_id": "i-1",
                    "title": format!("Approve {tok}"), "summary": "Push the branch",
                    "revision": 2, "state": "pending", "age_ms": 5,
                    "subject": {"kind": "diff", "revision": "abc", "candidates": [COMMAND],
                                "lint_candidates": [COMMAND], "open": [PATH], "repo": PATH},
                    "response": act(), "options": [{"id": "x", "label": COMMAND}],
                }]}),
            ),
            (
                "workflow.list",
                json!({"workflows": [{"workflow_id": "w-1", "definition_id": "adl.plan",
                                      "status": "running", "stage": "plan",
                                      "coding": {"run_id": "r-1",
                                                 "last_error_data": act()}}],
                       "definitions": [{"id": "adl.plan", "title": format!("Plan {tok}"),
                                        "description": COMMAND, "stages": ["plan"]}]}),
            ),
            (
                "workflow.read",
                json!({
                    "workflow_id": "w-1", "status": "waiting", "generation": 3,
                    "correlation_id": CTX, "graph": [act()], "escalation": act(),
                    "stages": [{"stage_id": "implement", "state": "running",
                                "role": "coder", "failure": act(), "document_id": CTX}],
                    "outputs": {"implement": {"checkpoint_id": "cp-1", "head": "abc",
                                              "worktree_path": PATH,
                                              "pending_review": {"verdict": "request_changes",
                                                  "issues": [], "evidence": {"run_commands": [COMMAND],
                                                  "excerpts": [{"file": PATH}]}}},
                                "done_evidence": {"commands": [COMMAND], "cwd": PATH},
                                "note": format!("token {tok}")},
                    "completion_check": {"checks": [{"open": [PATH]}]},
                    "review_history": [act()], "pending_tasks": [act()],
                }),
            ),
            (
                "diff.read",
                json!({
                    "checkpoint_id": "cp-1", "layout": "unified",
                    "attribution": {"by": HOST}, "segments": [{"repo": PATH}],
                    "files": [{"path": "src/lib.rs", "old_oid": CTX, "new_mode": "100644",
                               "hunks": [{"old_start": 1, "old_lines": 1, "new_start": 1,
                                          "new_lines": 2, "section": "fn main",
                                          "rows": [{"kind": "add", "old_line": null,
                                                    "new_line": 2,
                                                    "text": format!("let t = \"{tok}\";")}]}]}],
                    "next_cursor": {"file": 1, "hunk": 0, "row": 0},
                }),
            ),
            (
                "quota.read",
                json!({
                    "accounts": [{
                        "instance_id": "work", "credential_generation": 4,
                        "unavailable": {"reason": "cannot_run", "code": COMMAND},
                        "projection": {"account": format!("me {tok}"), "provider": "Claude",
                                       "credentialGeneration": 4, "models": [HOST],
                                       "billing": act()},
                        "windows": [{"kind": "session", "window_duration_mins": 300,
                                     "used_percent": 12.5, "provenance": act()}],
                        "runtime": act(),
                    }],
                    "cost": {"currency": "USD",
                             "totals": {"actual_usd": {"micros": 10, "usd": "0.00"}},
                             "budgets": [act()], "reservations": [act()]},
                }),
            ),
        ]
    }

    fn assert_nothing_local(method: &str, out: &Value) {
        let text = out.to_string();
        for leaked in [HOST, PATH, COMMAND, CTX, &token(), "/var/lib/app.db"] {
            assert!(!text.contains(leaked), "{method} leaked {leaked:?}: {text}");
        }
    }

    /// The local reply of `method`, as is and poisoned at every depth, leaves out every
    /// local-only value on its way to a remote.
    fn assert_leak_free(method: &str) {
        let (_, mut reply) = local_replies()
            .into_iter()
            .find(|(m, _)| *m == method)
            .expect("a leak fixture for each remote read");
        assert_nothing_local(method, &remote_reply(method, reply.clone()));
        poison(&mut reply);
        assert_nothing_local(method, &remote_reply(method, reply));
    }

    macro_rules! leak_tests {
        ($($name:ident => $method:literal),* $(,)?) => {
            $(#[test]
            fn $name() {
                assert_leak_free($method);
            })*

            #[test]
            fn every_remote_read_has_a_leak_test() {
                let tested: BTreeSet<&str> = [$($method),*].into_iter().collect();
                let fixtures: BTreeSet<&str> = local_replies().iter().map(|(m, _)| *m).collect();
                let listed: BTreeSet<&str> = REMOTE_READS.iter().map(|(m, _)| *m).collect();
                assert_eq!(tested, listed, "every remote read needs a leak test here");
                assert_eq!(fixtures, listed, "every remote read needs a leak fixture here");
            }
        };
    }

    leak_tests! {
        remote_ping_leaks_nothing_local => "remote.ping",
        events_resume_leaks_nothing_local => "events.resume",
        thread_list_leaks_nothing_local => "thread.list",
        thread_read_leaks_nothing_local => "thread.read",
        inbox_list_leaks_nothing_local => "inbox.list",
        workflow_list_leaks_nothing_local => "workflow.list",
        workflow_read_leaks_nothing_local => "workflow.read",
        diff_read_leaks_nothing_local => "diff.read",
        quota_read_leaks_nothing_local => "quota.read",
    }

    #[test]
    fn every_remote_method_is_a_shaped_read_or_named_as_not_a_read() {
        let gateway: Vec<&str> = tamma_saqr::allowlist::REMOTE_METHODS
            .iter()
            .map(|(m, _)| *m)
            .collect();
        let reads: Vec<&str> = REMOTE_READS.iter().map(|(m, _)| *m).collect();
        let others: Vec<&str> = NOT_REMOTE_READS.iter().map(|(m, _)| *m).collect();
        let mut decided: Vec<&str> = reads.iter().chain(&others).copied().collect();
        decided.sort_unstable();
        let unique: BTreeSet<&str> = decided.iter().copied().collect();
        assert_eq!(unique.len(), decided.len(), "a method is listed twice");
        let gateway: BTreeSet<&str> = gateway.into_iter().collect();
        assert_eq!(
            gateway, unique,
            "each remote method needs a field allowlist in REMOTE_READS, or a reason in \
             NOT_REMOTE_READS"
        );
    }

    #[test]
    fn what_the_shipped_remote_screens_read_survives() {
        let replies: std::collections::HashMap<_, _> = local_replies().into_iter().collect();
        let out = |m: &str| remote_reply(m, replies[m].clone());

        let threads = out("thread.list");
        let row = &threads["threads"][0];
        // iOS drops a thread whose `parent_thread_id` is absent rather than null.
        assert_eq!(row.get("parent_thread_id"), Some(&Value::Null));
        assert_eq!(row["title"], "Fix login [REDACTED]");
        assert_eq!(row["task"], "Fix the login page");
        assert_eq!(row["branch"], "fix/login");
        assert!(row.get("repo_path").is_none() && row.get("options").is_none());

        let read = out("thread.read");
        assert_eq!(
            read["thread"],
            json!({"thread_id": "t-1", "work_state": "failed",
                   "last_error": "auth failed [REDACTED]", "autonomy_level": 40})
        );
        assert_eq!(
            read["messages"],
            json!([{"message_id": "m-1", "state": "delivered", "text": "Hello"}])
        );
        assert_eq!(
            read["outputs"],
            json!([{"output_id": 3, "payload": {}},
                   {"output_id": 4, "payload": {"text": "Done"}},
                   {"output_id": 5, "payload": "Plain"}])
        );
        assert_eq!(read["children"][0]["role_id"], "coder");
        for local in ["notices", "context", "approvals", "cleanup"] {
            assert!(read.get(local).is_none(), "{local}");
        }

        let inbox = out("inbox.list");
        assert_eq!(
            inbox["tasks"][0]["subject"],
            json!({"kind": "diff", "revision": "abc"})
        );
        assert_eq!(inbox["tasks"][0]["revision"], 2);

        let run = out("workflow.read");
        assert_eq!(
            run["outputs"],
            json!({"implement": {"checkpoint_id": "cp-1", "head": "abc",
                   "pending_review": {"verdict": "request_changes", "issues": []}}})
        );
        assert_eq!(
            run["stages"],
            json!([{"stage_id": "implement", "state": "running"}])
        );
        assert_eq!(run["generation"], 3);

        let diff = out("diff.read");
        assert_eq!(
            diff["files"][0]["hunks"][0]["rows"][0]["text"],
            "let t = \"[REDACTED]\";"
        );
        assert_eq!(diff["next_cursor"], json!({"file": 1, "hunk": 0, "row": 0}));

        let quota = out("quota.read");
        let account = &quota["accounts"][0];
        assert!(
            account.get("unavailable").is_none(),
            "an object is not a scalar"
        );
        assert_eq!(
            account["projection"],
            json!({"account": "me [REDACTED]", "provider": "Claude"})
        );
        assert_eq!(account["windows"][0]["window_duration_mins"], 300);
        assert_eq!(
            quota["cost"],
            json!({"totals": {"actual_usd": {"micros": 10, "usd": "0.00"}}})
        );

        let events = out("events.resume");
        assert_eq!(
            events,
            json!({"seq": 9, "storeId": "s-1", "snapshot": false, "hasMore": false,
                   "events": [{"seq": 9, "type": "THREAD.MESSAGE.APPENDED",
                               "subject": {"kind": "thread", "id": "t-1"}}]})
        );
        assert_eq!(out("remote.ping"), json!({"ok": true}));
    }

    #[test]
    fn a_reply_that_is_not_an_object_reaches_a_remote_as_an_empty_one() {
        assert_eq!(remote_reply("thread.list", json!([PATH])), json!({}));
    }

    #[test]
    fn a_method_that_is_not_a_read_passes_through_unchanged() {
        let reply = json!({"work_state": "working", "mode": "steer"});
        assert_eq!(remote_reply("orc.steer", reply.clone()), reply);
    }
}
