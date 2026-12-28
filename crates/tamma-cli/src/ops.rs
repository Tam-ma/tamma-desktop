//! Headless service and scripting commands (D1-2) plus the extended control-plane families
//! (D1-4). Every function is a thin wrapper over one daemon RPC family: the CLI never decides
//! policy, never resolves a decision locally, and never invents values the daemon did not
//! report. Each returns an [`Outcome`] carrying the stable `--json` body and a human view.

use std::fmt::Write as _;
use std::io::{BufRead, IsTerminal, Write as _};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tamma_core::CommandId;

use crate::cli::{
    AccountsAction, AiAction, AiDeviceAction, AiRunAction, ConfigAction, ContextAction, CostArgs,
    DevicesAction, ImportArgs, LawhAction, PairArgs, QuotasArgs, RespondOption, RunArgs, StopArgs,
    StorageAction, StorageArgs, ThreadsAction, WidgetSnapshotArgs,
};
use crate::commands::{Ctx, Outcome};
use crate::exit::{CliError, Exit};
use crate::format;
use crate::session::Session;

// ── shared helpers ──────────────────────────────────────────────────────────────────────────

/// Features the negotiated daemon advertises in its `daemon.hello` acknowledgement.
pub fn features(s: &Session) -> Vec<String> {
    s.client
        .ack
        .as_ref()
        .map(|a| a.capabilities.features.clone())
        .unwrap_or_default()
}

/// Fails with an honest "unsupported" error when the daemon lacks `feature`.
pub fn require(s: &Session, feature: &str, what: &str) -> Result<(), CliError> {
    if features(s).iter().any(|f| f == feature) {
        Ok(())
    } else {
        Err(CliError::unsupported(feature, what))
    }
}

/// First string among `keys` (terminal-safe), or `-`.
pub fn cell(v: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|k| match v.get(*k) {
            Some(Value::String(s)) if !s.is_empty() => Some(format::clean(s)),
            Some(Value::Number(n)) => Some(n.to_string()),
            Some(Value::Bool(b)) => Some(b.to_string()),
            _ => None,
        })
        .unwrap_or_else(|| "-".into())
}

/// Renders `rows` (objects) as a table of `columns` = `(header, candidate keys)`.
pub fn table_of(rows: &[Value], columns: &[(&str, &[&str])], empty: &str) -> String {
    if rows.is_empty() {
        return empty.to_owned();
    }
    let headers: Vec<&str> = columns.iter().map(|(h, _)| *h).collect();
    let body: Vec<Vec<String>> = rows
        .iter()
        .map(|r| columns.iter().map(|(_, keys)| cell(r, keys)).collect())
        .collect();
    format::table(&headers, &body)
}

fn array(v: &Value, key: &str) -> Vec<Value> {
    v.get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn absolute(path: &Path) -> Result<PathBuf, CliError> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    Ok(std::env::current_dir()?.join(path))
}

fn path_string(path: &Path) -> Result<String, CliError> {
    Ok(absolute(path)?.to_string_lossy().into_owned())
}

/// `config set` values: JSON when it parses (`90`, `true`, `{"a":1}`), otherwise a string.
pub fn parse_value(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_owned()))
}

// ── definitions / run / stop ────────────────────────────────────────────────────────────────

pub async fn definitions(ctx: &Ctx) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    require(&s, "workflows", "`tamma definitions`")?;
    let v = format::redacted(&s.client.call("workflow.list", json!({})).await?);
    let defs = array(&v, "definitions");
    let rows: Vec<Vec<String>> = defs
        .iter()
        .map(|d| {
            let stages = d["stages"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(format::clean)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "-".into());
            vec![
                cell(d, &["id"]),
                cell(d, &["title"]),
                stages,
                cell(d, &["description", "summary"]),
            ]
        })
        .collect();
    let human = if rows.is_empty() {
        "no workflow definitions available".to_owned()
    } else {
        format::table(&["ID", "TITLE", "STAGES", "DESCRIPTION"], &rows)
    };
    Ok(Outcome::ok(
        "definitions",
        json!({
            "count": defs.len(),
            "definitions": defs,
        }),
        human,
    ))
}

pub async fn run(ctx: &Ctx, args: &RunArgs) -> Result<Outcome, CliError> {
    if args.list_definitions {
        return definitions(ctx).await;
    }
    let definition = args
        .definition
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CliError::usage(
                "`--definition <ID>` is required (run `tamma definitions` to list available workflow definitions)",
            )
        })?;
    let mut s = ctx.session().await?;
    require(&s, "workflows", "`tamma run`")?;
    let mut params = json!({
        "definition_id": definition,
        "command_id": CommandId::generate().to_string(),
    });
    if let Some(t) = &args.title {
        params["title"] = json!(t);
    }
    if let Some(b) = &args.brief {
        params["brief"] = json!(b);
    }
    if let Some(r) = &args.repo {
        params["repo_path"] = json!(path_string(r)?);
    }
    for (key, argv) in [
        ("test_command", &args.test_command),
        ("lint_command", &args.lint_command),
    ] {
        if !argv.is_empty() {
            // A quoted command is convenient for flags (e.g. "node --test").
            // Multiple argv elements and an existing executable path are already literal.
            let parsed = match argv.as_slice() {
                [one] if one.chars().any(char::is_whitespace) && !Path::new(one).is_file() => {
                    shell_words::split(one)
                        .map_err(|_| CliError::usage(format!("unbalanced quoting in {key}")))?
                }
                _ => argv.clone(),
            };
            params[key] = json!(parsed);
        }
    }
    // The test command is never confirmed here: the run asks the person with the project's
    // card (`--test-command` only suggests one). The lint command is still confirmed here.
    if definition == "adl.issue-to-pr"
        && args.repo.is_some()
        && !args.dry_run
        && args.lint_command.is_empty()
    {
        let config = s
            .client
            .call(
                "config.resolve",
                json!({"repo_path": params["repo_path"], "section": "project"}),
            )
            .await?;
        // Let workflow.start report its typed preflight error before asking about checks.
        if !config["git_identity_warning"].is_string()
            && params["lint_command"].is_null()
            && !config["value"]["lint_command"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
        {
            if let Some(argv) = config["suggested"]["lint_command"].as_array() {
                if std::io::stdin().is_terminal()
                    && confirm(&format!(
                        "Use detected lint_command {} for this run?",
                        json!(argv)
                    ))?
                {
                    params["lint_command"] = json!(argv);
                }
            }
        }
    }
    if let Some(i) = &args.issue {
        params["issue_id"] = json!(i);
    }
    if args.dry_run {
        params["dry_run"] = json!(true);
    }
    if args.no_wait {
        params["wait"] = json!(false);
    }
    if args.no_person {
        params["person"] = json!(false);
    }
    let status = s.client.call("workflow.start", params).await?;
    let wf = cell(&status, &["workflow_id"]);
    let state = cell(&status, &["status"]);
    let stages = array(&status, "stages");
    let mut human = format!("workflow {wf} · {state}");
    for st in &stages {
        let _ = write!(
            human,
            "\n  {:<10} {}",
            cell(st, &["state"]),
            cell(st, &["stage_id"])
        );
    }
    let pending = array(&status, "pending_tasks");
    let waiting_for_decision = state == "waiting" && !pending.is_empty();
    if !pending.is_empty() {
        let _ = write!(
            human,
            "\n{} decision(s) waiting: `tamma inbox --state pending` (or `tamma unattended approvals list` in an unattended folder)",
            pending.len()
        );
    }
    // A run that started cleanly and is legitimately waiting on a person is NOT a governance
    // refusal (exit 9 is reserved strictly for actual governance denials). It succeeds (exit 0,
    // `ok: true`) and reports `state: "waiting_for_decision"` plus `pending_tasks`.
    let exit = if state == "failed" || state == "rejected" {
        // Not done: a failed run, or one that ended not done (such as a project with no
        // confirmed test command and nobody to confirm one).
        Exit::ExecutionFailed
    } else {
        Exit::Ok
    };
    let redacted_status = format::redacted(&status);
    let mut body = json!({"workflowId": wf, "workflow": redacted_status});
    if waiting_for_decision {
        body["state"] = json!("waiting_for_decision");
        body["pending_tasks"] = format::redacted(&json!(pending));
    }
    Ok(Outcome::with_exit("run", body, human, exit))
}

/// Reads one confirmation line from the terminal. Non-interactive callers must pass `--yes`.
fn confirm(prompt: &str) -> Result<bool, CliError> {
    confirm_or(
        prompt,
        "refusing to stop a workflow without confirmation; pass --yes in scripts",
    )
}

fn confirm_or(prompt: &str, refusal: &str) -> Result<bool, CliError> {
    if !std::io::stdin().is_terminal() {
        return Err(CliError::usage(refusal));
    }
    eprint!("{prompt} [y/N] ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes" | "YES"))
}

pub async fn stop(ctx: &Ctx, args: &StopArgs, json_mode: bool) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    require(&s, "workflows", "`tamma stop`")?;
    let wf = args.workflow_id.as_str();
    if !args.yes {
        if json_mode {
            return Err(CliError::usage("`tamma stop --json` requires --yes"));
        }
        // The CLI runtime is single-threaded and idle while the user answers.
        let ok = confirm(&format!(
            "Cancel workflow {}? The daemon keeps running.",
            format::clean(wf)
        ))?;
        if !ok {
            return Ok(Outcome::with_exit(
                "stop",
                json!({"workflowId": wf, "cancelled": false}),
                "not cancelled".into(),
                Exit::Interrupted,
            ));
        }
    }
    let mut params = json!({
        "workflow_id": wf,
        "command_id": CommandId::generate().to_string(),
    });
    if let Some(r) = &args.reason {
        params["reason"] = json!(r);
    }
    let result = s
        .client
        .call("workflow.cancel", params)
        .await
        .map_err(|e| CliError::from(e).with_workflow(wf))?;
    let human = format!(
        "cancelled {} (receipt {})",
        format::clean(wf),
        cell(&result, &["command_id", "receipt", "status"])
    );
    Ok(Outcome::ok(
        "stop",
        json!({"workflowId": wf, "cancelled": true, "receipt": format::redacted(&result)}),
        human,
    ))
}

// ── config ──────────────────────────────────────────────────────────────────────────────────

pub async fn config(ctx: &Ctx, action: &ConfigAction) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    require(&s, "config", "`tamma config`")?;
    let repo = |r: &Option<PathBuf>| -> Result<Option<String>, CliError> {
        r.as_deref().map(path_string).transpose()
    };
    match action {
        ConfigAction::Resolve { repo: r, section } => {
            let mut p = json!({});
            if let Some(r) = repo(r)? {
                p["repo_path"] = json!(r);
            }
            if let Some(sec) = section {
                p["section"] = json!(sec);
            }
            let v = format::redacted(&s.client.call("config.resolve", p).await?);
            let human =
                serde_json::to_string_pretty(v.get("config").unwrap_or(&v)).unwrap_or_default();
            Ok(Outcome::ok("config.resolve", json!({"resolved": v}), human))
        }
        ConfigAction::Layers { repo: r } => {
            let mut p = json!({});
            if let Some(r) = repo(r)? {
                p["repo_path"] = json!(r);
            }
            let v = format::redacted(&s.client.call("config.layers", p).await?);
            let layers = match v.get("layers") {
                Some(Value::Array(a)) => a.clone(),
                Some(Value::Object(m)) => m
                    .iter()
                    .map(|(k, l)| {
                        let mut l = l.clone();
                        if l.get("layer").is_none() {
                            l["layer"] = json!(k);
                        }
                        l
                    })
                    .collect(),
                _ => Vec::new(),
            };
            let human = table_of(
                &layers,
                &[
                    ("LAYER", &["layer", "name", "scope"]),
                    ("SOURCE", &["source", "path", "origin"]),
                    ("STATUS", &["status", "present", "loaded"]),
                ],
                "no configuration layers",
            );
            Ok(Outcome::ok("config.layers", json!({"layers": v}), human))
        }
        ConfigAction::Validate { repo: r, file } => {
            let mut p = json!({});
            if let Some(r) = repo(r)? {
                p["repo_path"] = json!(r);
            }
            if let Some(f) = file {
                let content = std::fs::read_to_string(f).map_err(|e| {
                    CliError::new(Exit::Config, format!("cannot read {}: {e}", f.display()))
                })?;
                p["content"] = json!(content);
                p["format"] = json!("toml");
            }
            let v = s.client.call("config.validate", p).await?;
            let valid = v["valid"].as_bool().unwrap_or(false);
            let diagnostics = array(&v, "diagnostics");
            let mut human = if valid {
                "configuration is valid".to_owned()
            } else {
                "configuration is INVALID".to_owned()
            };
            for d in &diagnostics {
                let _ = write!(
                    human,
                    "\n  {} {}",
                    cell(d, &["severity", "level"]),
                    cell(d, &["message", "detail"])
                );
            }
            Ok(Outcome::with_exit(
                "config.validate",
                json!({"valid": valid, "diagnostics": format::redacted(&json!(diagnostics))}),
                human,
                if valid { Exit::Ok } else { Exit::Config },
            ))
        }
        ConfigAction::Set { .. } => {
            crate::governance::require_desktop_app("change configuration settings")?;
            unreachable!()
        }
    }
}

// ── import ──────────────────────────────────────────────────────────────────────────────────

pub async fn import(ctx: &Ctx, args: &ImportArgs) -> Result<Outcome, CliError> {
    let archive = absolute(&args.archive)?;
    if !archive.is_file() {
        return Err(CliError::new(
            Exit::NotFound,
            format!("archive {} does not exist", archive.display()),
        ));
    }
    let mut s = ctx.session().await?;
    require(&s, "threads", "`tamma import`")?;
    let v = format::redacted(
        &s.client
            .call(
                "import.legacy_v1",
                json!({"archive_path": archive.to_string_lossy(), "dry_run": args.dry_run}),
            )
            .await?,
    );
    let human = format!(
        "{} import {} · status {} · export {}",
        if args.dry_run { "dry-run" } else { "committed" },
        cell(&v, &["import_id", "importId"]),
        cell(&v, &["status"]),
        cell(&v, &["export_id", "exportId"]),
    );
    Ok(Outcome::ok(
        "import",
        json!({"dry_run": args.dry_run, "import": v}),
        human,
    ))
}

// ── threads ─────────────────────────────────────────────────────────────────────────────────

fn tree_lines(node: &Value, depth: usize, out: &mut String) {
    let _ = writeln!(
        out,
        "{}{} {} [{}] {}",
        "  ".repeat(depth),
        if depth == 0 { "●" } else { "└" },
        cell(node, &["thread_id"]),
        cell(node, &["status", "work_state"]),
        cell(node, &["title", "role_id"]),
    );
    for child in array(node, "children") {
        tree_lines(&child, depth + 1, out);
    }
}

pub async fn threads_action(ctx: &Ctx, action: &ThreadsAction) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    require(&s, "threads", "`tamma threads`")?;
    match action {
        ThreadsAction::Send {
            thread_id,
            text,
            mode,
        } => {
            let v = format::redacted(
                &s.client
                    .call(
                        "thread.send",
                        json!({"thread_id":thread_id,"text":text,"mode":mode}),
                    )
                    .await?,
            );
            Ok(Outcome::ok(
                "thread.send",
                v.clone(),
                cell(&v, &["outcome"]),
            ))
        }
        ThreadsAction::Wait { thread_id, timeout } => {
            let v = format::redacted(
                &s.client
                    .call(
                        "thread.wait",
                        json!({"thread_id":thread_id,"timeout_ms":timeout}),
                    )
                    .await?,
            );
            let human = if v.get("workflow_id").is_some() {
                let wf = cell(&v, &["workflow_id"]);
                let status = cell(&v, &["status", "work_state"]);
                let mut line = format!("workflow {wf} · {status}");
                let stage = cell(&v, &["stage"]);
                if stage != "-" {
                    let _ = write!(line, " · stage {stage}");
                }
                if v["timed_out"] == true {
                    line.push_str(" (timed out)");
                }
                line
            } else {
                v.to_string()
            };
            Ok(Outcome::ok("thread.wait", v, human))
        }
        ThreadsAction::List => unreachable!("`threads list` is served by commands::threads"),
        ThreadsAction::Tree { thread_id } => {
            let v = format::redacted(
                &s.client
                    .call("thread.tree", json!({"thread_id": thread_id}))
                    .await?,
            );
            let root = v.get("tree").or_else(|| v.get("root")).unwrap_or(&v);
            let mut human = String::new();
            tree_lines(root, 0, &mut human);
            Ok(Outcome::ok(
                "threads.tree",
                json!({"threadId": thread_id, "tree": v}),
                human.trim_end().to_owned(),
            ))
        }
        ThreadsAction::Delegate {
            parent,
            role,
            task,
            title,
            isolation,
        } => {
            let mut p = json!({"parent_thread_id": parent, "role": role, "task": task});
            if let Some(t) = title {
                p["title"] = json!(t);
            }
            if let Some(i) = isolation {
                p["isolation"] = json!(i);
            }
            let v = format::redacted(&s.client.call("thread.delegate", p).await?);
            Ok(Outcome::ok(
                "threads.delegate",
                json!({"parentThreadId": parent, "child": v}),
                format!(
                    "delegated to {} ({})",
                    cell(&v, &["thread_id", "child_thread_id"]),
                    format::clean(role)
                ),
            ))
        }
        ThreadsAction::Steer { thread_id, text } => {
            let v = format::redacted(
                &s.client
                    .call(
                        "thread.steer",
                        json!({"thread_id": thread_id, "text": text}),
                    )
                    .await?,
            );
            Ok(Outcome::ok(
                "threads.steer",
                json!({"threadId": thread_id, "result": v}),
                format!("steer queued for {}", format::clean(thread_id)),
            ))
        }
    }
}

// ── inbox respond ───────────────────────────────────────────────────────────────────────────

/// Live Task View rows (`task.inbox`) when the daemon serves workflows; empty otherwise.
pub async fn task_rows(s: &mut Session, state: &str) -> Result<Vec<Value>, CliError> {
    if !features(s).iter().any(|f| f == "workflows") {
        return Ok(Vec::new());
    }
    let v = s
        .client
        .call("task.inbox", json!({"state": state, "limit": 200}))
        .await?;
    Ok(array(&v, "tasks"))
}

pub async fn inbox_respond(
    ctx: &Ctx,
    id: &str,
    option: RespondOption,
    feedback: Option<&str>,
    revision: Option<i64>,
) -> Result<Outcome, CliError> {
    if matches!(option, RespondOption::Revise | RespondOption::Reject)
        && feedback.is_none_or(|f| f.trim().is_empty())
    {
        return Err(CliError::usage(format!(
            "--option {} requires feedback (-m)",
            match option {
                RespondOption::Revise => "revise",
                _ => "reject",
            }
        )));
    }
    let _ = (ctx, id, revision);
    crate::governance::require_desktop_app("respond to approval tasks")?;
    unreachable!()
}

// ── accounts setup / login / models / probe (Wave 13D) ──────────────────────────────────────

/// `tamma accounts <action>`.
pub async fn accounts_action(ctx: &Ctx, action: &AccountsAction) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    require(&s, "providers", "`tamma accounts`")?;
    match action {
        AccountsAction::Setup { id } => account_setup(&mut s, id).await,
        AccountsAction::Login {
            id,
            no_wait,
            status,
            timeout,
        } => account_login(&mut s, id, *no_wait, *status, *timeout).await,
        AccountsAction::Models { id, refresh } => account_models(&mut s, id, *refresh).await,
        AccountsAction::Probe { id } => account_probe(&mut s, id).await,
    }
}

async fn account_setup(s: &mut Session, id: &str) -> Result<Outcome, CliError> {
    let v = format::redacted_leaves(
        &s.client
            .call("provider.account.setup.check", json!({"instance_id": id}))
            .await?,
    );
    let ready = v["ready"] == true;
    let mut human = format!(
        "{} · {} · {}",
        cell(&v, &["instance_id"]),
        cell(&v, &["provider"]),
        if ready { "ready" } else { "needs setup" }
    );
    if let Some(b) = v.get("binary").filter(|b| b.is_object()) {
        let _ = write!(
            human,
            "\n  binary    {} {}",
            cell(b, &["program"]),
            cell(b, &["version", "detail"])
        );
    }
    if let Some(e) = v.get("endpoint").filter(|e| e.is_object()) {
        let _ = write!(human, "\n  endpoint  {}", cell(e, &["base_url", "detail"]));
    }
    let _ = write!(
        human,
        "\n  sign-in   {} ({})",
        cell(&v["auth"], &["state"]),
        cell(&v["auth"], &["detail"])
    );
    let steps = array(&v, "steps");
    for st in &steps {
        let done = st["done"] == true;
        let _ = write!(
            human,
            "\n  [{}] {} — {}",
            if done { "x" } else { " " },
            cell(st, &["title"]),
            cell(st, &["detail"])
        );
    }
    Ok(Outcome::ok("accounts.setup", json!({"setup": v}), human))
}

fn login_line(login: &Value) -> String {
    let mut line = format!(
        "sign-in {} · {}",
        cell(login, &["login_id"]),
        cell(login, &["status"])
    );
    let detail = cell(login, &["detail"]);
    if detail != "-" {
        let _ = write!(line, " · {detail}");
    }
    line
}

async fn account_login(
    s: &mut Session,
    id: &str,
    no_wait: bool,
    status_only: bool,
    timeout_secs: u64,
) -> Result<Outcome, CliError> {
    let mut login = if status_only {
        s.client
            .call("provider.account.login.status", json!({"instance_id": id}))
            .await?["login"]
            .clone()
    } else {
        s.client
            .call("provider.account.login.start", json!({"instance_id": id}))
            .await?["login"]
            .clone()
    };
    let login_id = login["login_id"].as_str().unwrap_or_default().to_owned();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);
    let mut shown = false;
    loop {
        // The device-flow page and code are meant for the operator; show them once, on stderr.
        if !shown && (login.get("verification_uri").is_some() || login.get("user_code").is_some()) {
            shown = true;
            let mut msg = String::from("Finish signing in");
            if let Some(uri) = login["verification_uri"].as_str() {
                let _ = write!(msg, " at {}", format::clean(uri));
            }
            if let Some(user_code) = login["user_code"].as_str() {
                let _ = write!(msg, " with code {}", format::clean(user_code));
            }
            eprintln!("{msg}");
        }
        let pending = login["status"] == "pending";
        if !pending || no_wait || status_only || std::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        login = s
            .client
            .call(
                "provider.account.login.status",
                json!({"login_id": login_id}),
            )
            .await?["login"]
            .clone();
    }
    let login = format::redacted_leaves(&login);
    let exit = match login["status"].as_str() {
        Some("completed") => Exit::Ok,
        Some("pending") if no_wait || status_only => Exit::Ok,
        Some("pending") => Exit::Unavailable,
        Some(_) => Exit::Auth,
        None => Exit::NotFound,
    };
    let human = if login.is_null() {
        "no sign-in attempt recorded for this account".to_owned()
    } else {
        login_line(&login)
    };
    Ok(Outcome::with_exit(
        "accounts.login",
        json!({"login": login}),
        human,
        exit,
    ))
}

async fn account_models(s: &mut Session, id: &str, refresh: bool) -> Result<Outcome, CliError> {
    let (models, changed) = if refresh {
        let v = s
            .client
            .call(
                "provider.account.models.refresh",
                json!({"instance_id": id}),
            )
            .await?;
        (v["models"].clone(), v.get("changed").cloned())
    } else {
        let v = s
            .client
            .call("provider.account.status", json!({"instance_id": id}))
            .await?;
        (v["account"]["models"].clone(), None)
    };
    let list: Vec<String> = models
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(format::clean)
                .collect()
        })
        .unwrap_or_default();
    let mut human = if list.is_empty() {
        "no models recorded (try `--refresh`)".to_owned()
    } else {
        list.join("\n")
    };
    if changed == Some(Value::Bool(true)) {
        human.push_str("\n(catalog updated)");
    }
    Ok(Outcome::ok(
        "accounts.models",
        json!({"instance_id": id, "models": list, "refreshed": refresh, "changed": changed}),
        human,
    ))
}

/// Tier of a usage window by provenance: 1 live probe, 2 observed telemetry, 3 local plan.
pub fn window_tier(w: &Value) -> u8 {
    match w["provenance"].as_str() {
        Some("passive_telemetry") => 2,
        Some("local_plan_limit") => 3,
        _ => 1,
    }
}

async fn account_probe(s: &mut Session, id: &str) -> Result<Outcome, CliError> {
    let v = format::redacted_leaves(
        &s.client
            .call("provider.quota.probe", json!({"instance_id": id}))
            .await?,
    );
    let usage = &v["usage"];
    let windows = array(usage, "windows");
    let mut human = format!(
        "{} · {}",
        cell(usage, &["instance_id"]),
        cell(usage, &["status"])
    );
    if usage["probe_supported"] == false {
        human.push_str(" · no quiet quota endpoint (Tier 1 unsupported)");
    }
    for tier in 1..=3_u8 {
        let rows: Vec<Vec<String>> = windows
            .iter()
            .filter(|w| window_tier(w) == tier)
            .map(|w| {
                let pct = w["used_percent"]
                    .as_f64()
                    .map_or_else(|| "-".to_owned(), |p| format!("{p:.0}%"));
                vec![
                    cell(w, &["label", "id"]),
                    cell(w, &["kind"]),
                    pct,
                    cell(w, &["resets_at_ms"]),
                ]
            })
            .collect();
        let name = match tier {
            1 => "Tier 1 · Live",
            2 => "Tier 2 · Observed",
            _ => "Tier 3 · Local Plan",
        };
        let _ = write!(human, "\n{name}");
        if rows.is_empty() {
            human.push_str("\n  (none)");
        } else {
            let _ = write!(
                human,
                "\n{}",
                format::table(&["WINDOW", "KIND", "USED", "RESETS (ms)"], &rows)
            );
        }
    }
    if let Some(rt) = usage.get("runtime").filter(|r| r.is_object()) {
        let _ = write!(human, "\nruntime {}", format::clean(&rt.to_string()));
    }
    Ok(Outcome::ok("accounts.probe", json!({"probe": v}), human))
}

// ── quotas / cost ───────────────────────────────────────────────────────────────────────────

pub async fn quotas(ctx: &Ctx, args: &QuotasArgs) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    require(&s, "providers", "`tamma quotas`")?;
    let mut p = json!({});
    if let Some(i) = &args.instance {
        p["instance_id"] = json!(i);
    }
    let v = format::redacted_leaves(&s.client.call("provider.quota.snapshot", p).await?);
    let mut rows = Vec::new();
    for acct in array(&v, "accounts")
        .into_iter()
        .chain(array(&v, "instances"))
    {
        let windows = array(&acct, "windows");
        if windows.is_empty() {
            rows.push(acct.clone());
        }
        for w in windows {
            let mut r = w.clone();
            r["instance_id"] = acct.get("instance_id").cloned().unwrap_or(Value::Null);
            rows.push(r);
        }
    }
    let human = table_of(
        &rows,
        &[
            ("INSTANCE", &["instance_id", "instanceId"]),
            ("WINDOW", &["window", "kind", "name"]),
            ("USED %", &["used_pct", "percent", "utilization"]),
            ("RESETS", &["resets_at", "reset_at"]),
            ("STATUS", &["status", "probe_status", "source"]),
        ],
        "no quota observations (probe accounts with `tamma accounts --usage`)",
    );
    Ok(Outcome::ok("quotas", json!({"quotas": v}), human))
}

/// Content-free usage & limits widget snapshot (`provider.usage.widget`), with offline cache fallback.
pub async fn widget_snapshot(ctx: &Ctx, args: &WidgetSnapshotArgs) -> Result<Outcome, CliError> {
    let snap = match ctx.session().await {
        Ok(mut s) => {
            require(&s, "providers", "`tamma widget snapshot`")?;
            s.client
                .call("provider.usage.widget", json!({ "refresh": args.refresh }))
                .await?
        }
        Err(err) => {
            let path = ctx.root.path().join("widget-snapshot.v1.json");
            let bytes = std::fs::read(&path).map_err(|_| err)?;
            let mut cached: Value = serde_json::from_slice(&bytes).map_err(|e| {
                CliError::new(
                    Exit::Integrity,
                    format!("invalid cached widget snapshot: {e}"),
                )
            })?;
            if let Some(obj) = cached.as_object_mut() {
                obj.insert("freshness".into(), json!("offline"));
            }
            cached
        }
    };
    let rows = array(&snap, "accounts");
    let human = table_of(
        &rows,
        &[
            ("ACCOUNT", &["label", "id"]),
            ("PROVIDER", &["provider"]),
            ("STATE", &["state"]),
            ("LEFT %", &["remaining_percent"]),
            ("WINDOW", &["window_label"]),
        ],
        "no provider accounts reported yet",
    );
    Ok(Outcome::ok("widget.snapshot", snap, human))
}

/// Cost bucket names in the 3-bucket ledger.
pub const COST_BUCKETS: [&str; 3] = ["actual", "estimated", "imputed"];

const COST_BUCKET_KEYS: [(&str, &str); 3] = [
    ("actual", "actual_usd"),
    ("estimated", "estimated_usd"),
    ("imputed", "imputed_subscription_value_usd"),
];

fn format_micros_usd(m: i64) -> String {
    let sign = if m < 0 { "-" } else { "" };
    let a = m.unsigned_abs();
    format!("{sign}{}.{:06}", a / 1_000_000, a % 1_000_000)
}

pub(crate) fn format_cost_human(v: &Value) -> String {
    let mut human = String::new();
    for (label, wire) in COST_BUCKET_KEYS {
        let amount = v
            .pointer(&format!("/totals/{wire}/usd"))
            .or_else(|| v.pointer(&format!("/spend/{label}/usd")))
            .or_else(|| v.pointer(&format!("/{label}/usd")))
            .and_then(Value::as_str)
            .map(|s| {
                if s.starts_with('$') {
                    s.to_owned()
                } else {
                    format!("${s}")
                }
            })
            .unwrap_or_else(|| "unavailable".to_owned());
        let _ = writeln!(human, "{label:<10} {amount}");
    }
    let budgets = array(v, "budgets");
    if !budgets.is_empty() {
        let rows: Vec<Value> = budgets
            .into_iter()
            .map(|b| {
                let inner = b.get("budget").unwrap_or(&b);
                let cap = inner
                    .get("hard_limit_micros")
                    .and_then(Value::as_i64)
                    .map(|m| format!("${}", format_micros_usd(m)))
                    .or_else(|| {
                        b.get("cap_usd")
                            .or_else(|| b.get("limit_usd"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| "-".to_owned());
                let spent = b
                    .get("spent_usd")
                    .and_then(Value::as_str)
                    .map(|s| format!("${s}"))
                    .or_else(|| b.get("state").or_else(|| b.get("status")).and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_else(|| "-".to_owned());
                json!({
                    "scope": inner.get("scope").or_else(|| b.get("scope")),
                    "period": inner.get("period").or_else(|| b.get("period")).or_else(|| b.get("window")),
                    "cap": cap,
                    "spent": spent,
                })
            })
            .collect();
        human.push_str(&table_of(
            &rows,
            &[
                ("SCOPE", &["scope"]),
                ("PERIOD", &["period"]),
                ("CAP", &["cap"]),
                ("SPENT", &["spent"]),
            ],
            "",
        ));
    }
    human.trim_end().to_owned()
}

pub async fn cost(ctx: &Ctx, args: &CostArgs) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    require(&s, "providers", "`tamma cost`")?;
    let mut p = json!({});
    if let Some(sc) = &args.scope {
        p["scope"] = json!(sc);
    }
    let v = format::redacted(&s.client.call("provider.budget.status", p).await?);
    let human = format_cost_human(&v);
    Ok(Outcome::ok(
        "cost",
        json!({"buckets": COST_BUCKETS, "budget": v}),
        human,
    ))
}

// ── storage ─────────────────────────────────────────────────────────────────────────────────

/// Daemon feature that serves `storage.*`.
pub const STORAGE_FEATURE: &str = "storage";

/// `1.5 GB`, `320 KB`, `12 B` (powers of 1024).
pub(crate) fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// The report as text: the total, then each section's rows with what clears them.
pub(crate) fn format_storage_human(v: &Value) -> String {
    let report = &v["report"];
    if report.is_null() {
        return "Measuring now; run `tamma storage` again in a moment.".into();
    }
    let mut out = format!(
        "Total {} (measured {}{})\n",
        human_bytes(report["total_bytes"].as_u64().unwrap_or(0)),
        format::clean(report["measured_at"].as_str().unwrap_or("")),
        if v["measuring"] == true {
            "; measuring again now"
        } else {
            ""
        },
    );
    for section in array(report, "sections") {
        let id = section["id"].as_str().unwrap_or("");
        let _ = write!(
            out,
            "\n{id}  {}",
            human_bytes(section["bytes"].as_u64().unwrap_or(0))
        );
        match section["status"].as_str() {
            Some("planned") => out.push_str("  (planned)"),
            Some("unavailable") => out.push_str("  (unavailable)"),
            _ => {}
        }
        if section["kept_forever"] == true {
            out.push_str("  kept forever: Tamma's long-term memory, append-only");
        }
        out.push('\n');
        for row in array(&section, "rows") {
            let name = match (row["group"].as_str(), row["label"].as_str()) {
                (Some(g), Some(l)) => format!("{g} · {l}"),
                (None, Some(l)) => format!("{} {l}", row["kind"].as_str().unwrap_or("")),
                _ => row["kind"].as_str().unwrap_or("").to_owned(),
            };
            let clear = match row["clear_action"].as_str() {
                Some(_) => format!(
                    "clear: tamma storage clear {id} {}",
                    format::clean(row["id"].as_str().unwrap_or(""))
                ),
                None => "kept".into(),
            };
            let _ = writeln!(
                out,
                "  {:<40} {:>10}  {}{}",
                format::clean(&name),
                human_bytes(row["bytes"].as_u64().unwrap_or(0)),
                clear,
                row["note"]
                    .as_str()
                    .map(|n| format!(" ({n})"))
                    .unwrap_or_default(),
            );
        }
    }
    out
}

/// What a clear freed, and what it couldn't remove.
pub(crate) fn format_cleared_human(v: &Value) -> String {
    let mut out = format!(
        "{}: freed {}",
        format::clean(v["action"].as_str().unwrap_or("")),
        human_bytes(v["bytes_freed"].as_u64().unwrap_or(0))
    );
    let failed = v["items_failed"].as_u64().unwrap_or(0);
    if failed > 0 {
        out.push_str(&format!("; {failed} couldn't be removed:"));
        for e in array(v, "errors") {
            out.push_str(&format!("\n  {}", format::clean(e.as_str().unwrap_or(""))));
        }
    }
    out
}

pub async fn storage(ctx: &Ctx, args: &StorageArgs, json_mode: bool) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    require(&s, STORAGE_FEATURE, "`tamma storage`")?;
    match &args.action {
        None => {
            let v = s.client.call("storage.report", json!({})).await?;
            let human = format_storage_human(&v);
            Ok(Outcome::ok("storage", v, human))
        }
        Some(StorageAction::Refresh) => {
            let v = s.client.call("storage.refresh", json!({})).await?;
            Ok(Outcome::ok(
                "storage.refresh",
                v,
                "Measuring in the background; run `tamma storage` to see the numbers.".into(),
            ))
        }
        Some(StorageAction::Clear { section, row, yes }) => {
            if json_mode && !yes {
                return Err(CliError::usage(
                    "`tamma storage clear --json` requires --yes",
                ));
            }
            let target = json!({"section": section, "row": row});
            let plan = s
                .client
                .call("storage.clear.preview", target.clone())
                .await?;
            let bytes = human_bytes(plan["bytes"].as_u64().unwrap_or(0));
            if !yes {
                eprintln!(
                    "{} will remove:",
                    format::clean(plan["action"].as_str().unwrap_or(""))
                );
                for p in array(&plan, "paths") {
                    eprintln!("  {}", format::clean(p.as_str().unwrap_or("")));
                }
                if plan["note"] == "run_unfinished" {
                    eprintln!("This run didn't finish. Its branch stays.");
                }
                let ignored: Vec<String> = array(&plan, "ignored")
                    .iter()
                    .filter_map(|p| p.as_str().map(format::clean))
                    .collect();
                if !ignored.is_empty() {
                    let total = plan["ignored_total"].as_u64().unwrap_or(0) as usize;
                    let more = match total.saturating_sub(ignored.len()) {
                        0 => String::new(),
                        n => format!(" and {n} more"),
                    };
                    eprintln!(
                        "Files that Git ignores are deleted too: {}{more}",
                        ignored.join(", ")
                    );
                }
                let ok = confirm_or(
                    &format!("Clear {bytes}?"),
                    "refusing to clear without confirmation; pass --yes in scripts",
                )?;
                if !ok {
                    return Ok(Outcome::with_exit(
                        "storage.clear",
                        json!({"cleared": false, "plan": plan}),
                        "nothing cleared".into(),
                        Exit::Interrupted,
                    ));
                }
            }
            // The clear confirms this preview: only what it listed may go.
            let confirmed = json!({
                "section": section,
                "row": row,
                "token": plan["token"].as_str().unwrap_or(""),
            });
            let v = s.client.call("storage.clear", confirmed).await?;
            Ok(Outcome::ok(
                "storage.clear",
                v.clone(),
                format_cleared_human(&v),
            ))
        }
    }
}

// ── pair / devices ──────────────────────────────────────────────────────────────────────────

/// Daemon feature that serves pairing and the device registry (`tamma-saqr`).
pub const PAIRING_FEATURE: &str = "saqr";

pub async fn pair(ctx: &Ctx, args: &PairArgs) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    require(&s, PAIRING_FEATURE, "`tamma pair`")?;
    let v = s.client.call("device.pair.start", json!({})).await?;
    // The invitation URI is a bearer secret while valid: only shown when explicitly requested.
    // The 4-character confirmation code exists only once the phone has scanned it, so it is
    // compared later, when the person approves the phone in Tamma Desktop.
    let mut body = json!({
        "sessionId": v["invitationId"],
        "expiresAt": v["expiresAt"],
        "hostId": v["hostId"],
        "signingFingerprint": v["signingFingerprint"],
        "noiseFingerprint": v["noiseFingerprint"],
        "confirmation": Value::Null,
    });
    let mut human = format!(
        "pairing invitation {} · host {} · expires {}\n\
         scan it on the phone, then approve the phone in Tamma Desktop if its 4-character code \
         is the same as on the phone",
        cell(&v, &["invitationId"]),
        cell(&v, &["signingFingerprint"]),
        v["expiresAt"]
    );
    if args.show_payload {
        body["payload"] = v["uri"].clone();
        let _ = write!(human, "\n{}", cell(&v, &["uri"]));
    }
    Ok(Outcome::ok("pair", body, human))
}

pub async fn devices(ctx: &Ctx, action: &DevicesAction) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    require(&s, PAIRING_FEATURE, "`tamma devices`")?;
    match action {
        DevicesAction::List => {
            let v = format::redacted(&s.client.call("device.list", json!({})).await?);
            let devices = array(&v, "devices");
            let p = format::redacted(&s.client.call("device.pair.pending", json!({})).await?);
            let pending = array(&p, "pending");
            let mut human = table_of(
                &devices,
                &[
                    ("DEVICE", &["deviceId", "device_id"]),
                    ("NAME", &["label", "name"]),
                    ("PLATFORM", &["platform"]),
                    ("STATE", &["status", "state"]),
                ],
                "no paired devices",
            );
            if !pending.is_empty() {
                let _ = write!(
                    human,
                    "\n\npending approval (compare CODE with the phone):\n{}",
                    table_of(
                        &pending,
                        &[
                            ("REQUEST", &["requestId"]),
                            ("DEVICE", &["deviceId"]),
                            ("NAME", &["label"]),
                            ("CODE", &["sas"]),
                        ],
                        "",
                    )
                );
            }
            Ok(Outcome::ok(
                "devices.list",
                json!({"count": devices.len(), "devices": devices, "pending": pending}),
                human,
            ))
        }
        DevicesAction::Approve { .. } => {
            crate::governance::require_desktop_app("approve device pairing")?;
            unreachable!()
        }
        DevicesAction::Revoke { id } => {
            let v = s
                .client
                .call("device.revoke", json!({"deviceId": id}))
                .await?;
            Ok(Outcome::ok(
                "device.revoke",
                json!({"deviceId": id, "state": "revoked", "result": format::redacted(&v)}),
                format!("revoked {}", format::clean(id)),
            ))
        }
    }
}

// ── lawh ────────────────────────────────────────────────────────────────────────────────────

fn with_workspace(mut p: Value, workspace: Option<&String>) -> Value {
    if let Some(w) = workspace {
        p["workspace"] = json!(w);
    }
    p
}

pub async fn lawh(ctx: &Ctx, action: &LawhAction) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    require(&s, "lawh", "`tamma lawh`")?;
    match action {
        LawhAction::Pages {
            workspace,
            status,
            limit,
        } => {
            let mut p = json!({});
            if let Some(st) = status {
                p["status"] = json!(st);
            }
            if let Some(l) = limit {
                p["limit"] = json!(l);
            }
            let v = format::redacted(
                &s.client
                    .call("lawh.pages", with_workspace(p, workspace.as_ref()))
                    .await?,
            );
            let pages = array(&v, "pages");
            let human = table_of(
                &pages,
                &[
                    ("PAGE", &["pageId", "page_id", "id"]),
                    ("TITLE", &["title", "slug"]),
                    ("STATUS", &["status"]),
                    ("VERSION", &["version", "currentVersion"]),
                ],
                "no pages",
            );
            Ok(Outcome::ok(
                "lawh.pages",
                json!({"count": pages.len(), "pages": pages}),
                human,
            ))
        }
        LawhAction::Decisions {
            workspace,
            page,
            status,
        } => {
            let mut p = json!({});
            if let Some(pg) = page {
                p["page"] = json!(pg);
            }
            if let Some(st) = status {
                p["status"] = json!(st);
            }
            let v = format::redacted(
                &s.client
                    .call("lawh.decisions", with_workspace(p, workspace.as_ref()))
                    .await?,
            );
            let decisions = array(&v, "decisions");
            let human = table_of(
                &decisions,
                &[
                    ("DECISION", &["decisionId"]),
                    ("PAGE", &["pageId"]),
                    ("KEY", &["key"]),
                    ("STATUS", &["status"]),
                    ("REV", &["revision"]),
                    ("SEQ", &["answerSeq"]),
                ],
                "no decisions",
            );
            Ok(Outcome::ok(
                "lawh.decisions",
                json!({"count": decisions.len(), "decisions": decisions}),
                human,
            ))
        }
        LawhAction::Answer { .. } => {
            crate::governance::require_desktop_app("answer decisions")?;
            unreachable!()
        }
        LawhAction::Comments { page, workspace } => {
            let v = format::redacted(
                &s.client
                    .call(
                        "lawh.comments",
                        with_workspace(json!({"page": page}), workspace.as_ref()),
                    )
                    .await?,
            );
            let threads = array(&v, "threads");
            let comments = if threads.is_empty() {
                array(&v, "comments")
            } else {
                threads
            };
            let human = table_of(
                &comments,
                &[
                    ("COMMENT", &["commentId", "threadId", "id"]),
                    ("SECTION", &["sectionId", "section"]),
                    ("AUTHOR", &["author", "authorName"]),
                    ("STATE", &["state", "status"]),
                    ("BODY", &["body", "text"]),
                ],
                "no comments",
            );
            Ok(Outcome::ok(
                "lawh.comments",
                json!({"page": page, "count": comments.len(), "comments": v}),
                human,
            ))
        }
    }
}

// ── ai (Tamma AI remote Brain) ──────────────────────────────────────────────────────────────

/// Environment variable carrying the seat sign-in value for `tamma ai login`.
pub const SEAT_ENV: &str = "TAMMA_SEAT_JWT";

fn ai_mode_line(v: &Value) -> String {
    let paid = v["tamma_ai_enabled"] == true;
    let mut human = if paid {
        "Tamma AI: ON — remote workflows via the cloud Brain".to_owned()
    } else {
        "Tamma AI: OFF — Free, Basic Local Orchestrator ($0 cloud usage)".to_owned()
    };
    let _ = write!(
        human,
        "\n  brain     {}\n  device    {} ({})\n  signed in {} · registered {} · seat {}\n  active    {} run(s)",
        cell(v, &["brain_url"]),
        cell(v, &["device_id"]),
        cell(v, &["key_thumbprint"]),
        cell(v, &["signed_in"]),
        cell(v, &["device_registered"]),
        cell(v, &["seat_tier"]),
        cell(v, &["active_runs"]),
    );
    human
}

/// Reads the seat sign-in value from stdin or `TAMMA_SEAT_JWT` (never from argv).
fn read_seat_value(from_stdin: bool) -> Result<zeroize::Zeroizing<String>, CliError> {
    use std::io::Read as _;
    let raw = if from_stdin {
        let mut buf = zeroize::Zeroizing::new(String::new());
        std::io::stdin()
            .take(8 * 1024)
            .read_to_string(&mut buf)
            .map_err(|e| CliError::usage(format!("reading stdin: {e}")))?;
        buf
    } else {
        match std::env::var(SEAT_ENV) {
            Ok(v) => zeroize::Zeroizing::new(v),
            Err(_) => {
                return Err(CliError::usage(format!(
                    "pass --token-stdin (and pipe the seat value) or set {SEAT_ENV}"
                )))
            }
        }
    };
    let trimmed = zeroize::Zeroizing::new(raw.trim().to_owned());
    if trimmed.is_empty() {
        return Err(CliError::usage("the seat sign-in value is empty"));
    }
    Ok(trimmed)
}

/// Largest answer text `tamma ai run respond` reads (Tamma AI accepts 4000 characters).
const MAX_ANSWER_BYTES: u64 = 16 * 1024;

/// Reads the answer text for `tamma ai run respond` from a file or stdin (never from argv).
fn read_answer(
    file: Option<&Path>,
    from_stdin: bool,
) -> Result<Option<zeroize::Zeroizing<String>>, CliError> {
    use std::io::Read as _;
    let mut buf = zeroize::Zeroizing::new(String::new());
    match (file, from_stdin) {
        (Some(path), _) => {
            std::fs::File::open(path)
                .and_then(|f| f.take(MAX_ANSWER_BYTES + 1).read_to_string(&mut buf))
                .map_err(|e| CliError::usage(format!("reading the answer file: {e}")))?;
        }
        (None, true) => {
            std::io::stdin()
                .take(MAX_ANSWER_BYTES + 1)
                .read_to_string(&mut buf)
                .map_err(|e| CliError::usage(format!("reading stdin: {e}")))?;
        }
        (None, false) => return Ok(None),
    }
    if buf.len() as u64 > MAX_ANSWER_BYTES {
        return Err(CliError::usage("the answer is too long"));
    }
    let trimmed = zeroize::Zeroizing::new(buf.trim().to_owned());
    Ok((!trimmed.is_empty()).then_some(trimmed))
}

fn pending_rows(pending: &[Value]) -> String {
    table_of(
        pending,
        &[
            ("RUN", &["run_id"]),
            ("WAIT", &["wait_id"]),
            ("KIND", &["kind"]),
            ("STAGE", &["stage_id"]),
            ("ACTION", &["action_key"]),
        ],
        "nothing is waiting",
    )
}

fn run_rows(runs: &[Value]) -> String {
    table_of(
        runs,
        &[
            ("RUN", &["run_id"]),
            ("PARENT", &["parent_run_id"]),
            ("DEPTH", &["depth"]),
            ("WORKFLOW", &["workflow_id"]),
            ("STATUS", &["status"]),
            ("STAGE", &["stage_id"]),
            ("ERROR", &["last_error_code", "escalation_code"]),
        ],
        "no remote runs",
    )
}

fn run_exit(status: &str) -> Exit {
    match status {
        "completed"
        | "running"
        | "awaiting_children"
        | "awaiting_human"
        | "awaiting_repo_confirm"
        | "awaiting_test_command" => Exit::Ok,
        "escalated" => Exit::Governance,
        "suspended" => Exit::Unavailable,
        "cancelled" => Exit::Interrupted,
        _ => Exit::ExecutionFailed,
    }
}

fn ai_run_error_detail(code: Option<&str>) -> Option<&'static str> {
    match code {
        Some("BRAIN.NO_WORKSPACE") => {
            Some("Choose a project folder before running this Tamma AI step.")
        }
        Some("BRAIN.RESTRICTIONS_UNENFORCED") => Some(
            "Choose a provider account that can enforce this step’s allowed tools and turn limit.",
        ),
        _ => None,
    }
}

/// Browser sign-in (`brain.login.*`): prints the link and code on stderr and waits for the
/// daemon's background poller. Nothing secret ever reaches this process.
async fn ai_browser_login(
    s: &mut Session,
    no_wait: bool,
    status_only: bool,
    label: Option<&str>,
    timeout_secs: u64,
) -> Result<Outcome, CliError> {
    let mut login = if status_only {
        s.client.call("brain.login.status", json!({})).await?
    } else {
        let mut p = json!({});
        if let Some(l) = label {
            p["label"] = json!(l);
        }
        s.client.call("brain.login.start", p).await?
    };
    let login_id = login["login_id"].as_str().unwrap_or_default().to_owned();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);
    let mut last_code: Option<String> = None;
    loop {
        if login["status"] == "pending" {
            let user_code = login["user_code"]
                .as_str()
                .map(format::clean)
                .unwrap_or_default();
            if last_code.as_deref() != Some(user_code.as_str()) {
                if last_code.is_some()
                    && matches!(
                        login["reason"].as_str(),
                        Some("device_revoked") | Some("device_key_conflict")
                    )
                {
                    eprintln!("This computer was signed out before; connecting it again…\n");
                }
                last_code = Some(user_code.clone());
                let link = login["verification_uri_complete"]
                    .as_str()
                    .or_else(|| login["verification_uri"].as_str())
                    .map(format::clean)
                    .unwrap_or_default();
                if user_code.is_empty() || link.is_empty() {
                    // A silent sign-in with the stored sign-in: there is no link or code yet.
                    if !no_wait && !status_only {
                        eprintln!("Signing in…");
                    }
                } else {
                    eprintln!("To sign in to Tamma Desktop, open this link in your browser:\n\n    {link}\n\nand confirm the code:  {user_code}\n");
                    if !no_wait && !status_only {
                        eprintln!(
                            "Waiting for approval… (check later with `tamma ai login --status`)"
                        );
                    }
                }
            }
        }
        let pending = login["status"] == "pending";
        if !pending || no_wait || status_only || std::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        login = s
            .client
            .call("brain.login.status", json!({"login_id": login_id}))
            .await?;
    }
    let login = format::redacted_leaves(&login);
    let st = login["status"].as_str().unwrap_or_default().to_owned();
    let exit = match st.as_str() {
        "completed" => Exit::Ok,
        "pending" if no_wait || status_only => Exit::Ok,
        "pending" => Exit::Unavailable,
        _ => Exit::Auth,
    };
    let human = match st.as_str() {
        "completed" => {
            let mut h = format!(
                "signed in to Tamma Desktop · plan {}",
                cell(&login, &["seat_tier"])
            );
            if login["device_registered"] == true {
                h.push_str(" · device registered");
            } else if login["tamma_ai_enabled"] != true {
                h.push_str(" · this plan does not include Tamma AI");
            } else {
                h.push_str(" · run `tamma ai enable` to use Tamma AI");
            }
            h
        }
        "pending" => format!(
            "sign-in {} · waiting for approval",
            cell(&login, &["login_id"])
        ),
        other => {
            let mut h = format!("sign-in {other}");
            let detail = cell(&login, &["reason", "detail"]);
            if detail != "-" {
                let _ = write!(h, " · {detail}");
            }
            h
        }
    };
    Ok(Outcome::with_exit("ai.login", login, human, exit))
}

pub async fn ai(ctx: &Ctx, action: &AiAction) -> Result<Outcome, CliError> {
    // Read local input before touching the daemon so a bad invocation fails fast. Without
    // `--token-stdin` the seat value comes from `TAMMA_SEAT_JWT` when set (CI); otherwise
    // `login` runs the browser sign-in.
    let seat = match action {
        AiAction::Login {
            token_stdin: true, ..
        } => Some(read_seat_value(true)?),
        AiAction::Login {
            status: false,
            no_wait: false,
            label: None,
            ..
        } if std::env::var_os(SEAT_ENV).is_some() => Some(read_seat_value(false)?),
        _ => None,
    };
    let mut s = ctx.session().await?;
    require(&s, "brain", "`tamma ai`")?;
    match action {
        AiAction::Status => {
            let v = s.client.call("brain.status", json!({})).await?;
            let human = ai_mode_line(&v);
            Ok(Outcome::ok("ai.status", v, human))
        }
        AiAction::Enable | AiAction::Disable => {
            crate::governance::require_desktop_app("change Tamma AI settings")?;
            unreachable!()
        }
        AiAction::Login {
            no_wait,
            status,
            label,
            timeout,
            ..
        } if seat.is_none() => {
            ai_browser_login(&mut s, *no_wait, *status, label.as_deref(), *timeout).await
        }
        AiAction::Login { .. } => {
            let Some(seat) = seat else {
                return Err(CliError::internal("seat value missing"));
            };
            let params = json!({"seat_jwt": seat.as_str(), "auto_register_device": true});
            drop(seat);
            let v = s.client.call("brain.auth.set_session", params).await?;
            let mut human = String::from("signed in to Tamma AI");
            if v["device_registered"] == true {
                human.push_str(" · device registered");
            } else if v["tamma_ai_enabled"] != true {
                human.push_str(
                    " · Tamma AI is off (`tamma ai enable`, then `tamma ai device register`)",
                );
            }
            Ok(Outcome::ok("ai.login", v, human))
        }
        AiAction::Logout => {
            let v = s.client.call("brain.logout", json!({})).await?;
            let mut human = String::from("signed out of Tamma Desktop");
            if v["revoked"] == true {
                human.push_str(" · sign-in revoked");
            }
            Ok(Outcome::ok("ai.logout", v, human))
        }
        AiAction::Device { action } => match action {
            AiDeviceAction::Register { label } => {
                let mut p = json!({});
                if let Some(l) = label {
                    p["label"] = json!(l);
                }
                let v = s.client.call("brain.device.register", p).await?;
                let human = format!(
                    "registered device {} ({})",
                    cell(&v, &["device_id"]),
                    cell(&v, &["key_thumbprint"])
                );
                Ok(Outcome::ok("ai.device.register", v, human))
            }
            AiDeviceAction::Revoke { device_id } => {
                let mut p = json!({});
                if let Some(d) = device_id {
                    p["device_id"] = json!(d);
                }
                let v = s.client.call("brain.device.revoke", p).await?;
                let human = if v["revoked"] == true {
                    format!("revoked device {}", cell(&v, &["device_id"]))
                } else {
                    format!("device {} was not active", cell(&v, &["device_id"]))
                };
                Ok(Outcome::ok("ai.device.revoke", v, human))
            }
        },
        AiAction::Run { action } => match action {
            AiRunAction::Start {
                workflow_id,
                title,
                summary,
                labels,
                language: _,
                wait,
                no_person,
            } => {
                let mut issue = json!({"title": title});
                if let Some(sm) = summary {
                    issue["summary"] = json!(sm);
                }
                if !labels.is_empty() {
                    issue["labels"] = json!(labels);
                }
                let v = s
                    .client
                    .call(
                        "brain.run.start",
                        json!({
                            "workflow_id": workflow_id,
                            "issue": issue,
                            "client_request_id": CommandId::generate().to_string(),
                            "wait": wait,
                            "person": !no_person,
                        }),
                    )
                    .await?;
                let st = cell(&v, &["status"]);
                let mut human = match st.as_str() {
                    "awaiting_repo_confirm" => format!(
                        "waiting for repository confirmation · task {}\nConfirm this project's repository in Tamma Desktop to continue this run. It starts once all required repository and test-command confirmations are complete.",
                        cell(&v["repo_confirm"], &["task_id"])
                    ),
                    "awaiting_test_command" => format!(
                        "waiting for the test command · task {}\nConfirm, edit or decline the command that checks work in this project in Tamma Desktop. The run starts once it is confirmed.",
                        cell(&v["test_command"], &["task_id"])
                    ),
                    _ => format!("run {} · {st}", cell(&v, &["run_id"])),
                };
                if v["failed_checks"]
                    .as_array()
                    .is_some_and(|f| f.iter().any(|c| c == "test_command"))
                {
                    let _ = write!(
                        human,
                        "\nThis project has no confirmed test command, so Tamma could not check the work. Confirm one in Tamma Desktop."
                    );
                }
                if let Some(detail) = ai_run_error_detail(v["last_error_code"].as_str()) {
                    let _ = write!(human, "\n{detail}");
                }
                let children = array(&v, "children");
                if !children.is_empty() {
                    let _ = write!(human, "\n{}", run_rows(&children));
                }
                Ok(Outcome::with_exit("ai.run.start", v, human, run_exit(&st)))
            }
            AiRunAction::Status { run_id } => {
                let v = s
                    .client
                    .call("brain.run.status", json!({"run_id": run_id}))
                    .await?;
                let mut rows = vec![v.clone()];
                rows.extend(array(&v, "children"));
                let human = run_rows(&rows);
                Ok(Outcome::ok("ai.run.status", v, human))
            }
            AiRunAction::List { limit } => {
                let mut p = json!({});
                if let Some(l) = limit {
                    p["limit"] = json!(l);
                }
                let v = s.client.call("brain.run.list", p).await?;
                let human = run_rows(&array(&v, "runs"));
                Ok(Outcome::ok("ai.run.list", v, human))
            }
            AiRunAction::Cancel { run_id } => {
                let v = s
                    .client
                    .call("brain.run.cancel", json!({"run_id": run_id}))
                    .await?;
                let human = if v["cancelled"] == true {
                    format!("cancelling {}", format::clean(run_id))
                } else {
                    format!("{} is not running", format::clean(run_id))
                };
                Ok(Outcome::ok("ai.run.cancel", v, human))
            }
            AiRunAction::Pending { run_id } => {
                let mut p = json!({});
                if let Some(id) = run_id {
                    p["run_id"] = json!(id);
                }
                let v = s.client.call("brain.run.pending", p).await?;
                let pending = array(&v, "pending");
                let mut human = pending_rows(&pending);
                for p in &pending {
                    let _ = write!(
                        human,
                        "\n\n{} · {}\n{}",
                        cell(p, &["wait_id"]),
                        cell(p, &["kind"]),
                        format::clean(p["question"].as_str().unwrap_or_default())
                    );
                    for o in array(p, "options") {
                        let _ =
                            write!(human, "\n  {}  {}", cell(&o, &["id"]), cell(&o, &["label"]));
                    }
                }
                Ok(Outcome::ok("ai.run.pending", v, human))
            }
            AiRunAction::Respond {
                run_id,
                wait_id,
                choice,
                answer_file,
                answer_stdin,
                answered_by,
            } => {
                crate::governance::refuse_agent_session("answer a Tamma AI question or approval")?;
                let answer = read_answer(answer_file.as_deref(), *answer_stdin)?;
                let mut p = json!({
                    "run_id": run_id,
                    "wait_id": wait_id,
                    "choice": choice,
                    "answered_by": match answered_by {
                        crate::cli::AnsweredByArg::User => "user",
                        crate::cli::AnsweredByArg::Auto => "auto",
                    },
                });
                if let Some(a) = &answer {
                    p["answer"] = json!(a.as_str());
                }
                drop(answer);
                let res = s.client.call("brain.run.respond", p).await;
                let v = res?;
                let human = format!(
                    "answered {} on {} with {}",
                    format::clean(wait_id),
                    format::clean(run_id),
                    format::clean(choice)
                );
                Ok(Outcome::ok("ai.run.respond", v, human))
            }
            AiRunAction::JevCalls { run_id } => {
                let v = s
                    .client
                    .call("decision.jev_calls", json!({"run_id": run_id}))
                    .await?;
                let mut human = table_of(
                    &array(&v, "calls"),
                    &[
                        ("POINT", &["point"]),
                        ("MODE", &["mode"]),
                        ("CONTEXT", &["context_mode"]),
                        ("ACTION", &["chosen_action"]),
                        ("CHANGED", &["changed_outcome"]),
                        ("FALLBACK", &["fallback_reason"]),
                        ("TOKENS", &["input_tokens"]),
                    ],
                    "no Jev calls",
                );
                let t = &v["totals"];
                let _ = write!(
                    human,
                    "\n{} calls, {} changed the outcome, {} input tokens, ${:.6}",
                    cell(t, &["calls"]),
                    cell(t, &["changed"]),
                    cell(t, &["input_tokens"]),
                    t["cost_usd"].as_f64().unwrap_or(0.0)
                );
                Ok(Outcome::ok("ai.run.jev_calls", v, human))
            }
            AiRunAction::Events { run_id, after } => {
                let mut p = json!({"run_id": run_id});
                if let Some(a) = after {
                    p["after_seq"] = json!(a);
                }
                let v = s.client.call("brain.run.events", p).await?;
                let human = table_of(
                    &array(&v, "events"),
                    &[
                        ("SEQ", &["seq"]),
                        ("KIND", &["kind"]),
                        ("STAGE", &["stage_id", "to_stage"]),
                        ("ACTION", &["action_key"]),
                        ("OUTCOME", &["action_outcome", "outcome"]),
                        ("WAIT", &["wait_id"]),
                    ],
                    "no events",
                );
                Ok(Outcome::ok("ai.run.events", v, human))
            }
        },
    }
}

pub async fn context(ctx: &Ctx, action: &ContextAction) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    match action {
        ContextAction::Search {
            query,
            project,
            all_projects,
            limit,
        } => {
            let project_id = if *all_projects {
                Value::Null
            } else {
                json!(crate::chat::resolve_project(&mut s, project.as_deref()).await?)
            };
            let v = s
                .client
                .call(
                    "context.search",
                    json!({
                        "project_id": project_id,
                        "query": query,
                        "all_projects": all_projects,
                        "limit": limit,
                    }),
                )
                .await?;
            let hits = v["hits"].as_array().cloned().unwrap_or_default();
            let human = if hits.is_empty() {
                format!("No context matches for \"{query}\".")
            } else {
                hits.iter()
                    .map(|h| {
                        let proj = h["project_id"].as_str().unwrap_or("-");
                        let thread = h["thread_key"].as_str().unwrap_or("-");
                        let prov = h["provider_instance_id"].as_str().unwrap_or("");
                        let model = h["model"].as_str().unwrap_or("");
                        let who = match (prov.is_empty(), model.is_empty()) {
                            (false, false) => format!(" [{prov}/{model}]"),
                            (false, true) => format!(" [{prov}]"),
                            _ => String::new(),
                        };
                        let snip = h["snippet"].as_str().unwrap_or("");
                        format!("- {proj} · {thread}{who}: {snip}")
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(Outcome::ok("context.search", v, human))
        }
        ContextAction::Recall {
            project,
            thread,
            no_parent,
        } => {
            let v = s
                .client
                .call(
                    "context.recall",
                    json!({
                        "project_id": project,
                        "thread_key": thread,
                        "include_parent": !no_parent,
                        "format": "markdown",
                    }),
                )
                .await?;
            let human = v["markdown"]
                .as_str()
                .unwrap_or("No stored context found.")
                .to_owned();
            Ok(Outcome::ok("context.recall", v, human))
        }
        ContextAction::Reindex { project } => {
            let v = s
                .client
                .call("context.reindex", json!({ "project_id": project }))
                .await?;
            let projects = v["projects"].as_u64().unwrap_or(0);
            let records = v["records_indexed"].as_u64().unwrap_or(0);
            Ok(Outcome::ok(
                "context.reindex",
                v,
                format!("Reindexed {records} record(s) across {projects} project(s)."),
            ))
        }
        ContextAction::Threads { project, limit } => {
            let v = s
                .client
                .call(
                    "context.threads",
                    json!({ "project_id": project, "limit": limit }),
                )
                .await?;
            let threads = v["threads"].as_array().cloned().unwrap_or_default();
            let human = if threads.is_empty() {
                format!("No context threads recorded for project `{project}`.")
            } else {
                threads
                    .iter()
                    .map(|t| {
                        format!(
                            "- {} ({} records)",
                            t["thread_key"].as_str().unwrap_or("-"),
                            t["record_count"].as_u64().unwrap_or(0)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(Outcome::ok("context.threads", v, human))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_values_parse_as_json_then_string() {
        assert_eq!(parse_value("90"), json!(90));
        assert_eq!(parse_value("true"), json!(true));
        assert_eq!(parse_value("{\"a\":1}"), json!({"a": 1}));
        assert_eq!(parse_value("claude-opus"), json!("claude-opus"));
    }

    #[test]
    fn cells_are_terminal_safe_and_tables_render() {
        let rows = vec![
            json!({"id": "a\u{1b}[2J", "n": 3}),
            json!({"id": "b", "flag": true}),
        ];
        let t = table_of(&rows, &[("ID", &["id"]), ("N", &["n", "flag"])], "empty");
        assert!(!t.contains('\u{1b}'));
        assert!(t.contains("true"));
        assert_eq!(table_of(&[], &[("ID", &["id"])], "empty"), "empty");
        assert_eq!(cell(&json!({}), &["x"]), "-");
    }

    #[test]
    fn respond_options_map_to_task_view_wire_values() {
        assert_eq!(RespondOption::Accept.wire(), "accept");
        assert_eq!(RespondOption::Revise.wire(), "request_revision");
        assert_eq!(RespondOption::Reject.wire(), "reject");
        assert_eq!(RespondOption::Escalate.wire(), "escalate");
    }

    #[test]
    fn format_cost_human_reads_budget_status_totals_and_budgets() {
        let payload = json!({
            "currency": "USD",
            "totals": {
                "actual_usd": { "micros": 1250000, "usd": "1.250000" },
                "estimated_usd": { "micros": 0, "usd": "0.000000" },
                "imputed_subscription_value_usd": { "micros": 420000, "usd": "0.420000" }
            },
            "budgets": [
                {
                    "budget": { "scope": "global", "period": "monthly", "hard_limit_micros": 50000000 },
                    "spent_usd": "1.250000"
                }
            ]
        });
        let human = format_cost_human(&payload);
        assert!(
            !human.contains("unavailable"),
            "unexpected unavailable:\n{human}"
        );
        assert!(human.contains("actual     $1.250000"), "{human}");
        assert!(human.contains("estimated  $0.000000"), "{human}");
        assert!(human.contains("imputed    $0.420000"), "{human}");
        assert!(human.contains("$50.000000"), "{human}");
    }
}
