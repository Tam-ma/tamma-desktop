//! Non-interactive commands. Each returns an [`Outcome`] carrying both the stable `--json`
//! object and the human rendering; `main` picks one and maps the exit code.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tamma_core::event::tag_keys;
use tamma_core::{EventFilter, Seq, StateRoot, StoredEvent};
use tamma_store::projection::ProjectionRow;

use crate::cli::{AccountsArgs, DesktopArgs, DialArgs, InboxAction, InboxArgs, ReplayArgs};
use crate::exit::{CliError, Exit, JSON_SCHEMA_VERSION};
use crate::model::{self, StateFilter};
use crate::session::{self, Session};
use crate::{desktop, format};

/// Result of one command.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub json: Value,
    pub human: String,
    pub exit: Exit,
}

impl Outcome {
    /// A successful result; `body` fields are merged into the versioned envelope.
    pub fn ok(command: &str, body: Value, human: String) -> Self {
        Self::with_exit(command, body, human, Exit::Ok)
    }

    pub fn with_exit(command: &str, body: Value, human: String, exit: Exit) -> Self {
        let mut json = json!({
            "schema_version": JSON_SCHEMA_VERSION,
            "ok": exit == Exit::Ok,
            "command": command,
        });
        if let (Some(dst), Value::Object(src)) = (json.as_object_mut(), body) {
            dst.extend(src);
        }
        Outcome { json, human, exit }
    }
}

/// Shared invocation context.
#[derive(Debug, Clone)]
pub struct Ctx {
    pub root: StateRoot,
    pub bootstrap: bool,
}

impl Ctx {
    pub async fn session(&self) -> Result<Session, CliError> {
        session::connect(&self.root, self.bootstrap).await
    }
}

fn row_json(row: &ProjectionRow) -> Value {
    json!({
        "id": row.id,
        "status": row.status,
        "state": format::redacted(&row.state),
        "created_seq": row.created_seq,
        "last_seq": row.last_seq,
        "updated_at": row.updated_at,
    })
}

fn daemon_json(status: &Value, session: &Session) -> Value {
    json!({
        "running": true,
        "bootstrapped": session.bootstrapped,
        "pid": status["pid"],
        "version": status["version"],
        "protocol": status["protocol"],
        "store_id": status["store_id"],
        "head": status["head"],
        "uptime_ms": status["uptime_ms"],
        "connections": status["connections"],
        "endpoint": session.info.endpoint,
    })
}

fn is_active(status: &str) -> bool {
    !model::is_resolved(status) && !matches!(status, "paused" | "idle")
}

// ── status ──────────────────────────────────────────────────────────────────────────────────

pub async fn status(ctx: &Ctx, workflow: Option<&str>) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    let daemon = s.client.call("daemon.status", json!({})).await?;
    let m = model::load(&mut s.client).await?;
    let dial = model::read_dial(&mut s.client).await?;
    let pending = m.pending_decisions().len();
    let threads = m.threads();
    let active = threads.iter().filter(|r| is_active(&r.status)).count();
    let providers = m.rows(model::PROVIDERS).count();

    let mut body = json!({
        "daemon": daemon_json(&daemon, &s),
        "client": {"name": session::CLIENT_NAME, "version": env!("CARGO_PKG_VERSION")},
        "autonomy": dial,
        "inbox": {"pending": pending},
        "workflows": {"total": threads.len(), "active": active},
        "providers": {"total": providers},
    });
    let mut human = String::new();
    let _ = writeln!(
        human,
        "tammad   {} ● running (pid {}, protocol {}, up {}){}",
        daemon["version"].as_str().unwrap_or("?"),
        daemon["pid"],
        format::protocol(&daemon["protocol"]),
        format::uptime(daemon["uptime_ms"].as_u64().unwrap_or(0)),
        if s.bootstrapped { " [started now]" } else { "" },
    );
    let _ = writeln!(
        human,
        "store    {} · head {}",
        daemon["store_id"].as_str().unwrap_or("?"),
        m.head
    );
    let _ = writeln!(human, "dial     {} ({})", dial.value, dial.source);
    let _ = writeln!(human, "inbox    {pending} pending decision(s)");
    let _ = writeln!(human, "threads  {} ({active} active)", threads.len());
    let _ = write!(human, "accounts {providers}");

    if let Some(id) = workflow {
        let row = m.row(model::WORKFLOWS, id).ok_or_else(|| {
            CliError::new(Exit::NotFound, format!("unknown workflow `{id}`")).with_workflow(id)
        })?;
        let decisions: Vec<_> = m
            .pending_decisions()
            .into_iter()
            .filter(|d| d.workflow_id.as_deref() == Some(id))
            .collect();
        let _ = write!(
            human,
            "\nworkflow {id} · {} · {} pending decision(s) · last seq {}",
            row.status,
            decisions.len(),
            row.last_seq
        );
        body["workflow"] = row_json(row);
        body["workflow"]["pending_decisions"] = json!(decisions);
        body["workflowId"] = json!(id);
    }
    Ok(Outcome::ok("status", body, human))
}

// ── daemon ──────────────────────────────────────────────────────────────────────────────────

fn not_running(root: &StateRoot) -> Value {
    json!({"daemon": {"running": false, "state_root": root.path()}})
}

pub async fn daemon_status(ctx: &Ctx) -> Result<Outcome, CliError> {
    let mut s = match session::try_attach(&ctx.root).await {
        Ok(s) => s,
        Err(e) if e.is_protocol_mismatch() => return Err(e),
        Err(_) => {
            return Ok(Outcome::with_exit(
                "daemon.status",
                not_running(&ctx.root),
                "tammad ○ stopped".into(),
                Exit::Unavailable,
            ))
        }
    };
    let status = s.client.call("daemon.status", json!({})).await?;
    let compat = session::Compatibility::check(&s.info);
    let mut human = format!(
        "tammad {} ● running (pid {}, protocol {}, up {}, {} connection(s), head {})",
        status["version"].as_str().unwrap_or("?"),
        status["pid"],
        format::protocol(&status["protocol"]),
        format::uptime(status["uptime_ms"].as_u64().unwrap_or(0)),
        status["connections"],
        status["head"].as_str().unwrap_or("0"),
    );
    if let Some(advice) = compat.advice() {
        let _ = write!(human, "\nwarning: {advice}");
    }
    let mut daemon = daemon_json(&status, &s);
    daemon["features"] = json!(crate::ops::features(&s));
    daemon["state_root"] = json!(ctx.root.path());
    Ok(Outcome::ok(
        "daemon.status",
        json!({"daemon": daemon, "compatibility": compat}),
        human,
    ))
}

pub async fn daemon_ping(ctx: &Ctx) -> Result<Outcome, CliError> {
    let started = Instant::now();
    let mut s = session::try_attach(&ctx.root).await?;
    let connect_us = started.elapsed().as_micros();
    let t = Instant::now();
    let pong = s.client.call("daemon.ping", json!({})).await?;
    let rtt_us = t.elapsed().as_micros();
    let human = format!(
        "pong from tammad {} in {:.2} ms (connect + hello {:.2} ms)",
        s.info.version,
        rtt_us as f64 / 1000.0,
        connect_us as f64 / 1000.0
    );
    Ok(Outcome::ok(
        "daemon.ping",
        json!({
            "pong": pong["pong"],
            "time": pong["time"],
            "rtt_us": rtt_us as u64,
            "connect_us": connect_us as u64,
            "pid": s.info.pid,
        }),
        human,
    ))
}

pub async fn daemon_start(ctx: &Ctx) -> Result<Outcome, CliError> {
    let (s, state) = match session::try_attach(&ctx.root).await {
        Ok(s) => (s, "already_running"),
        Err(e) if e.is_protocol_mismatch() => return Err(e),
        Err(_) => {
            let s = session::bootstrap(&ctx.root).await?;
            let state = if s.bootstrapped {
                "started"
            } else {
                "already_running"
            };
            (s, state)
        }
    };
    let compat = session::Compatibility::check(&s.info);
    let human = format!(
        "tammad {} (pid {}, {})",
        state.replace('_', " "),
        s.info.pid,
        s.info.endpoint.display()
    );
    Ok(Outcome::ok(
        "daemon.start",
        json!({
            "status": state,
            "pid": s.info.pid,
            "version": s.info.version,
            "endpoint": s.info.endpoint,
            "store_id": s.info.store_id,
            "compatibility": compat,
        }),
        human,
    ))
}

/// `daemon restart`: graceful stop (if running) then a fresh single-launcher start.
pub async fn daemon_restart(ctx: &Ctx) -> Result<Outcome, CliError> {
    let stopped = daemon_stop(ctx).await?;
    let previous_pid = stopped.json["pid"].clone();
    let mut started = daemon_start(ctx).await?;
    started.json["command"] = json!("daemon.restart");
    started.json["previous_pid"] = previous_pid;
    started.json["status"] = json!("restarted");
    started.human = format!("{} · {}", stopped.human, started.human);
    Ok(started)
}

pub async fn daemon_stop(ctx: &Ctx) -> Result<Outcome, CliError> {
    let mut s = match session::try_attach(&ctx.root).await {
        Ok(s) => s,
        Err(e) if e.is_protocol_mismatch() => return Err(e),
        Err(_) => {
            return Ok(Outcome::ok(
                "daemon.stop",
                json!({"stopped": false, "running": false}),
                "tammad is not running".into(),
            ))
        }
    };
    let pid = s.info.pid;
    s.client.call("daemon.shutdown", json!({})).await?;
    drop(s);
    if !session::wait_for_stop(&ctx.root, Duration::from_secs(20)).await {
        return Err(CliError::unavailable(format!(
            "tammad (pid {pid}) accepted shutdown but has not finished draining"
        )));
    }
    Ok(Outcome::ok(
        "daemon.stop",
        json!({"stopped": true, "running": false, "pid": pid}),
        format!("tammad stopped (pid {pid})"),
    ))
}

// ── inbox ───────────────────────────────────────────────────────────────────────────────────

pub async fn inbox(ctx: &Ctx, args: &InboxArgs) -> Result<Outcome, CliError> {
    if let Some(action) = &args.action {
        match action {
            InboxAction::Approve { .. } => {
                crate::governance::require_desktop_app("approve inbox decisions")?;
            }
            InboxAction::Reject { .. } => {
                crate::governance::require_desktop_app("reject inbox decisions")?;
            }
            InboxAction::Respond {
                id,
                option,
                feedback,
                revision,
            } => {
                return crate::ops::inbox_respond(ctx, id, *option, feedback.as_deref(), *revision)
                    .await;
            }
        }
    }
    let mut s = ctx.session().await?;
    let m = model::load(&mut s.client).await?;

    let filter = StateFilter::parse(&args.state);
    let mut items = m.inbox(&filter);
    // Live Task View rows are authoritative for tasks; projection rows fill in the rest.
    for t in crate::ops::task_rows(&mut s, filter.task_state()).await? {
        let status = model::task_status(&t);
        let Some(id) = t["task_id"].as_str() else {
            continue;
        };
        if !filter.matches(&status) {
            continue;
        }
        items.retain(|i| i.id != id);
        items.push(model::InboxItem {
            id: id.to_owned(),
            kind: "task",
            pill: model::pill_for_status(&status),
            state: status,
            title: model::text(&t, &["title", "summary", "action_key"]).unwrap_or_default(),
            workflow_id: model::text(&t, &["workflow_id"]),
            created_seq: tamma_core::Seq::ZERO,
            last_seq: tamma_core::Seq::ZERO,
            updated_at: model::text(&t, &["updated_at", "created_at"]).unwrap_or_default(),
        });
    }
    if filter.matches("pending") {
        let mut events = Vec::new();
        model::replay_pages(
            &mut s.client,
            crate::chat::question_filter()?,
            tamma_core::Seq::ZERO,
            None,
            None,
            |page| events.extend(page.events.iter().cloned()),
        )
        .await?;
        items.extend(crate::chat::open_questions(&events));
    }
    let pending = items.iter().filter(|i| i.pill == "pending").count();
    let mut human = String::new();
    if items.is_empty() {
        human.push_str("inbox is empty");
    } else {
        let rows: Vec<Vec<String>> = items
            .iter()
            .map(|i| {
                vec![
                    i.id.clone(),
                    i.kind.to_owned(),
                    i.pill.to_owned(),
                    i.workflow_id.clone().unwrap_or_else(|| "-".into()),
                    format::short_time(&i.updated_at),
                    i.title.clone(),
                ]
            })
            .collect();
        human = format::table(
            &["ID", "KIND", "PILL", "WORKFLOW", "UPDATED", "TITLE"],
            &rows,
        );
    }
    Ok(Outcome::ok(
        "inbox",
        json!({
            "state": args.state,
            "pills": model::INBOX_PILLS,
            "count": items.len(),
            "pending": pending,
            "head": m.head,
            "truncated": m.truncated,
            "items": items,
        }),
        human,
    ))
}

// ── dial ────────────────────────────────────────────────────────────────────────────────────

pub async fn dial(ctx: &Ctx, args: &DialArgs) -> Result<Outcome, CliError> {
    if let Some(value) = args.value {
        crate::governance::ensure_interactive_request()?;
        let mut s = ctx.session().await?;
        let req = model::request_dial_change(&mut s.client, value).await?;
        let dial = model::read_dial(&mut s.client).await?;
        let task_id = req["task_id"].as_str().unwrap_or("pending");
        let desktop_connected = req["desktop_connected"].as_bool().unwrap_or(false);
        let human = if desktop_connected {
            format!(
                "Requested automation level change to {value} — confirm Allow or Deny in Tamma Desktop (request {task_id})."
            )
        } else {
            format!(
                "Tamma Desktop is not running — this change must be confirmed in Tamma Desktop. Open the app to Allow or Deny request {task_id}."
            )
        };
        return Ok(Outcome::ok(
            "dial",
            json!({
                "pending": true,
                "updated": false,
                "taskId": task_id,
                "revision": req["revision"],
                "title": req["title"],
                "desktopConnected": desktop_connected,
                "autonomy": dial,
                "requested": {
                    "value": value,
                },
                "message": human,
            }),
            human,
        ));
    }
    let mut s = ctx.session().await?;
    let dial = model::read_dial(&mut s.client).await?;
    let mut human = format!("dial {} (global, source: {})", dial.value, dial.source);
    let floors = governance_floors(&mut s).await;
    if let Some(f) = floors.as_array().filter(|f| !f.is_empty()) {
        let _ = write!(
            human,
            "\nalways-escalate floors (never lowered by the dial, even at 100): {}",
            f.iter()
                .map(|x| crate::ops::cell(x, &["actionKey", "action_key"]))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    Ok(Outcome::ok(
        "dial",
        json!({"autonomy": dial, "updated": false, "floors": floors}),
        human,
    ))
}

/// Always-escalate / AlwaysHuman floors from the governance policy (`null` when the daemon
/// does not serve governance: unknown, never invented).
async fn governance_floors(s: &mut Session) -> Value {
    if !crate::ops::features(s).iter().any(|f| f == "workflows") {
        return Value::Null;
    }
    match s.client.call("governance.dial.get", json!({})).await {
        Ok(v) => {
            let p = &v["policy"];
            p.get("alwaysEscalate")
                .or_else(|| p.get("always_escalate"))
                .cloned()
                .unwrap_or_else(|| json!([]))
        }
        Err(_) => Value::Null,
    }
}

// ── accounts / threads ──────────────────────────────────────────────────────────────────────

pub async fn accounts(ctx: &Ctx, args: &AccountsArgs) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    let m = model::load(&mut s.client).await?;
    let usage_for = |id: &str| -> Vec<&ProjectionRow> {
        m.rows(model::USAGE)
            .filter(|u| {
                model::text(&u.state, &["provider_instance_id", "providerInstanceId"]).as_deref()
                    == Some(id)
            })
            .collect()
    };
    let mut accounts = Vec::new();
    let mut rows = Vec::new();
    for p in m.rows(model::PROVIDERS) {
        let mut entry = row_json(p);
        let usage = usage_for(&p.id);
        if args.usage {
            entry["usage"] = Value::Array(usage.iter().map(|u| row_json(u)).collect());
        }
        let usage_text = usage
            .iter()
            .map(|u| {
                let window = model::text(&u.state, &["window", "kind"]).unwrap_or(u.id.clone());
                let pct = u.state.get("used_pct").or_else(|| u.state.get("percent"));
                match pct {
                    Some(p) => format!("{window} {p}%"),
                    None => window,
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let mut row = vec![
            p.id.clone(),
            model::text(&p.state, &["provider", "kind"]).unwrap_or_else(|| "-".into()),
            p.status.clone(),
            model::text(&p.state, &["label", "name", "role"]).unwrap_or_default(),
        ];
        if args.usage {
            row.push(if usage_text.is_empty() {
                "-".into()
            } else {
                usage_text
            });
        }
        rows.push(row);
        accounts.push(entry);
    }
    let human = if rows.is_empty() {
        "no provider accounts registered".to_owned()
    } else if args.usage {
        format::table(&["ID", "PROVIDER", "STATUS", "LABEL", "USAGE"], &rows)
    } else {
        format::table(&["ID", "PROVIDER", "STATUS", "LABEL"], &rows)
    };
    Ok(Outcome::ok(
        "accounts",
        json!({"count": accounts.len(), "accounts": accounts}),
        human,
    ))
}

pub async fn threads(ctx: &Ctx) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    let m = model::load(&mut s.client).await?;
    let workflows = m.threads();
    let mut seen = std::collections::HashSet::with_capacity(workflows.len());
    let mut entries: Vec<Value> = Vec::with_capacity(workflows.len());
    let mut rows: Vec<Vec<String>> = Vec::with_capacity(workflows.len());
    for r in &workflows {
        seen.insert(r.id.clone());
        let title = model::text(
            &r.state,
            &["title", "issue", "name", "definition_id", "issue_id"],
        )
        .unwrap_or_default();
        rows.push(vec![
            r.id.clone(),
            "workflow".into(),
            r.status.clone(),
            title,
        ]);
        let mut entry = row_json(r);
        entry["kind"] = json!("workflow");
        entry["workflow_id"] = json!(r.id);
        entries.push(entry);
    }
    if crate::ops::features(&s).iter().any(|f| f == "threads") {
        if let Ok(list) = s.client.call("thread.list", json!({})).await {
            let list = format::redacted(&list);
            if let Some(arr) = list["threads"].as_array() {
                for t in arr {
                    let Some(id) = t["thread_id"].as_str().filter(|id| !id.is_empty()) else {
                        continue;
                    };
                    if !seen.insert(id.to_owned()) {
                        continue;
                    }
                    let status = t["work_state"]
                        .as_str()
                        .or_else(|| t["status"].as_str())
                        .unwrap_or("unknown")
                        .to_owned();
                    let title = t["title"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .or_else(|| t["role_id"].as_str())
                        .unwrap_or_default()
                        .to_owned();
                    rows.push(vec![id.to_owned(), "thread".into(), status.clone(), title]);
                    let mut entry = t.clone();
                    if let Some(obj) = entry.as_object_mut() {
                        obj.insert("id".into(), json!(id));
                        obj.insert("kind".into(), json!("thread"));
                        obj.entry("status").or_insert_with(|| json!(status));
                    }
                    entries.push(entry);
                }
            }
        }
    }
    let human = if rows.is_empty() {
        "no threads or workflows".to_owned()
    } else {
        format::table(&["ID", "KIND", "STATUS", "TITLE"], &rows)
    };
    Ok(Outcome::ok(
        "threads",
        json!({
            "count": entries.len(),
            "threads": entries,
        }),
        human,
    ))
}

// ── replay ──────────────────────────────────────────────────────────────────────────────────

pub async fn replay(ctx: &Ctx, args: &ReplayArgs) -> Result<Outcome, CliError> {
    let wf = args.workflow_id.as_str();
    let filter = EventFilter::tagged(tag_keys::WORKFLOW_ID, wf)
        .map_err(|e| CliError::usage(format!("invalid workflow id: {e}")))?;
    let after = Seq::new(args.after_seq).map_err(|e| CliError::usage(e.to_string()))?;
    let through = args
        .through_seq
        .map(Seq::new)
        .transpose()
        .map_err(|e| CliError::usage(e.to_string()))?;
    if through.is_some_and(|t| t <= after) {
        return Err(CliError::usage(
            "--through-seq must be greater than --after-seq",
        ));
    }
    let mut s = ctx.session().await?;
    let mut events: Vec<StoredEvent> = Vec::new();
    let head = model::replay_pages(&mut s.client, filter, after, through, args.limit, |p| {
        events.extend(p.events.iter().cloned())
    })
    .await?;
    if events.is_empty() && after == Seq::ZERO && through.is_none() {
        return Err(
            CliError::new(Exit::NotFound, format!("no history for workflow `{wf}`"))
                .with_workflow(wf),
        );
    }
    let mut human = format!(
        "replay {wf} · read-only · {} event(s) · head {head}\n",
        events.len()
    );
    for e in &events {
        let _ = writeln!(human, "{}", format::event_line(e));
    }
    let human = human.trim_end().to_owned();
    Ok(Outcome::ok(
        "replay",
        json!({
            "replay": true,
            "workflowId": wf,
            "after_seq": after,
            "through_seq": through,
            "head": head,
            "count": events.len(),
            "events": events.iter().map(format::redacted_event).collect::<Vec<_>>(),
        }),
        human,
    ))
}

// ── desktop ─────────────────────────────────────────────────────────────────────────────────

pub fn desktop(args: &DesktopArgs) -> Result<Outcome, CliError> {
    let url = desktop::route(args.workflow.as_deref())?;
    if !args.no_launch {
        desktop::launch(&url)?;
    }
    let human = if args.no_launch {
        url.clone()
    } else {
        format!("opened {url}")
    };
    let mut body = json!({"route": url, "launched": !args.no_launch});
    if let Some(wf) = &args.workflow {
        body["workflowId"] = json!(wf);
    }
    Ok(Outcome::ok("desktop", body, human))
}
