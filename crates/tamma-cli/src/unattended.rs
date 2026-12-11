//! `tamma unattended …`: set up a new, empty data folder without Tamma Desktop (benchmark kits,
//! CI). Whether a folder is unattended is decided only by [`tamma_core::unattended`]; the
//! daemon makes the same check at start and only then accepts the Fast-decisions key and
//! consent from this client.
//!
//! The steps reuse Desktop's own daemon calls: `brain.auth.set_session` (seat sign-in, as
//! `tamma ai login --token-stdin`), `brain.auth.enroll_test_seat` (an owner-made test seat's
//! one-time enrollment code, bound to a device key made in this folder), `decision.key.set` / `decision.key.verify` (the key in the
//! OS keychain) and `config.set_local decisions.consent`; and, in the shape Desktop sends
//! them, `governance.dial.set` (automation level), `provider.roles.set` (the suggested
//! rankings), `governance.tutorial.complete`, `brain.configure` (Tamma AI on or off) and
//! `brain.workflow_consent`, `brain.configure {engine}` (a paid seat's Tamma AI engine, as
//! Settings → Tamma AI sends it), and `project.jev_reasoning.set` (a project's Jev reasoning
//! switch, as Settings → Projects sends it). Secrets come from a file, stdin or (the key)
//! `TAMMA_JEV_KEY`, never argv, and are never printed.
//!
//! `tamma unattended approvals` answers what waits for a person (tool approvals via
//! `provider.turn.approval.respond`, workflow gates such as push, PR and merge via
//! `task.respond`, of the kinds in `tamma_workflows::tasks::ANSWERABLE_WITHOUT_DESKTOP`) in a
//! folder of unattended origin, also after runs have started, including the project's test
//! command question (`test_command`): the kit's simulated person answers it like any other
//! card, and no kit can set a test command itself. So does `approve-start` (Tamma's proposal
//! to start a run, `orc.approve_start`).
//!
//! Each listed card names its `kind` and the answers it takes (`answers`): `allow` sends
//! `accept`, `deny` sends `reject` and `revise -m <feedback>` sends `request_revision` with the
//! feedback. They are the options the card offers in Desktop
//! (`tamma_workflows::tasks::offered_responses`), less what this client cannot send: no
//! `revise` on an approval gate (it would take it as a denial), and no `allow` where the card
//! needs answers or a chosen option (a clarification, an agent's question) or the person's
//! feedback (a review escalation card, once the review rounds ran out: `revise` grants one more
//! fix round, `deny` stops the work).

use std::io::Read as _;
use std::path::Path;

use serde_json::{json, Value};
use zeroize::Zeroizing;

use crate::cli::{ApprovalAnswer, OnOff, UnattendedAction, UnattendedApprovalsAction};
use crate::commands::{Ctx, Outcome};
use crate::exit::{CliError, Exit};

/// Environment variable the Fast-decisions key may come from.
pub const JEV_KEY_ENV: &str = "TAMMA_JEV_KEY";

/// Largest secret read from a file or stdin.
const MAX_SECRET_BYTES: u64 = 16 * 1024;

fn refused(why: impl std::fmt::Display) -> CliError {
    CliError::new(Exit::Governance, why.to_string())
}

/// `tamma unattended init`: marks `explicit` (from `--home` / `TAMMA_HOME`).
pub fn init(explicit: Option<&Path>) -> Result<Outcome, CliError> {
    let home = tamma_core::unattended::init(explicit).map_err(refused)?;
    Ok(Outcome::ok(
        "unattended.init",
        json!({"home": home, "marker": tamma_core::unattended::MARKER_FILE}),
        format!("marked {} as an unattended data folder", home.display()),
    ))
}

/// Refuses unless `explicit` is an unattended data folder.
pub fn check(explicit: Option<&Path>) -> Result<(), CliError> {
    let home = explicit.ok_or_else(|| refused(tamma_core::unattended::Refusal::DefaultHome))?;
    tamma_core::unattended::check(home).map_err(refused)
}

/// Refuses unless `explicit` began as an unattended data folder (setup open, or sealed once
/// runs started): answering approvals stays open after sealing. The daemon decides again.
pub fn check_origin(explicit: Option<&Path>) -> Result<(), CliError> {
    use tamma_core::unattended::{is_default_home, origin, Refusal};
    let home = explicit.ok_or_else(|| refused(Refusal::DefaultHome))?;
    if is_default_home(home) {
        return Err(refused(Refusal::DefaultHome));
    }
    if !origin(home) {
        return Err(refused(Refusal::NotMarked));
    }
    Ok(())
}

pub async fn run(ctx: &Ctx, action: &UnattendedAction) -> Result<Outcome, CliError> {
    match action {
        UnattendedAction::Init => Err(CliError::internal(
            "`unattended init` runs before the state root is resolved",
        )),
        UnattendedAction::Signin {
            token_file,
            token_stdin,
            argv_secret,
        } => {
            no_argv_secret(argv_secret)?;
            let token = read_secret(
                token_file.as_deref(),
                *token_stdin,
                None,
                "seat token",
                "--token-file PATH or --token-stdin",
            )?;
            if !looks_like_seat(&token) {
                return Err(CliError::new(Exit::Auth, "the seat token is not valid"));
            }
            signin(ctx, token).await
        }
        UnattendedAction::Enroll {
            code_file,
            code_stdin,
            label,
            argv_secret,
        } => {
            no_argv_secret(argv_secret)?;
            // Never from the environment: only a file or stdin.
            let code = read_secret(
                code_file.as_deref(),
                *code_stdin,
                None,
                "enrollment code",
                "--code-file PATH or --code-stdin",
            )?;
            if !looks_like_enrollment_code(&code) {
                return Err(CliError::new(
                    Exit::Auth,
                    "the enrollment code is not valid",
                ));
            }
            enroll(ctx, code, label.clone()).await
        }
        UnattendedAction::DecisionsKey {
            key_file,
            key_stdin,
            no_verify,
            argv_secret,
        } => {
            no_argv_secret(argv_secret)?;
            let key = read_secret(
                key_file.as_deref(),
                *key_stdin,
                Some(JEV_KEY_ENV),
                "Fast-decisions key",
                "--key-file PATH, --key-stdin or TAMMA_JEV_KEY",
            )?;
            if !plain_token(&key) {
                return Err(CliError::new(
                    Exit::Auth,
                    "the Fast-decisions key is not valid",
                ));
            }
            decisions_key(ctx, key, !*no_verify).await
        }
        UnattendedAction::DecisionsConsent => {
            let mut s = ctx.session().await?;
            s.client
                .call(
                    "config.set_local",
                    json!({"path": "decisions.consent", "value": true}),
                )
                .await
                .map_err(|e| classify(e.into()))?;
            Ok(Outcome::ok(
                "unattended.decisions_consent",
                json!({"consent": true}),
                "Fast-decisions consent given".into(),
            ))
        }
        UnattendedAction::AutomationLevel { level } => {
            let level = automation_level(*level)?;
            let mut s = ctx.session().await?;
            let v = s
                .client
                .call(
                    "governance.dial.set",
                    json!({"value": level, "surface": "cli"}),
                )
                .await
                .map_err(|e| classify(e.into()))?;
            Ok(Outcome::ok(
                "unattended.automation_level",
                json!({"value": v["value"]}),
                format!("automation level set to {level}"),
            ))
        }
        UnattendedAction::Ranking { .. } => ranking(ctx).await,
        UnattendedAction::Tutorial { level, .. } => tutorial(ctx, *level).await,
        UnattendedAction::BrainConfigure { tamma_ai } => {
            let on = *tamma_ai == OnOff::On;
            let mut s = ctx.session().await?;
            crate::ops::require(&s, "brain", "`tamma unattended brain-configure`")?;
            let v = s
                .client
                .call("brain.configure", json!({"tamma_ai_enabled": on}))
                .await
                .map_err(|e| classify(e.into()))?;
            let mut data = json!({
                "tamma_ai_enabled": v["tamma_ai_enabled"],
                "mode": v["mode"],
                "device_registered": v["device_registered"],
            });
            let mut human = format!("Tamma AI {}", if on { "on" } else { "off" });
            if let Some(code) = v["auto_register_error"].as_str() {
                data["auto_register_error"] = json!(code);
                human.push_str(&format!("; registering this device failed ({code})"));
            }
            Ok(Outcome::ok("unattended.brain_configure", data, human))
        }
        UnattendedAction::Engine { engine } => {
            let engine = engine.as_str();
            let mut s = ctx.session().await?;
            crate::ops::require(&s, "brain", "`tamma unattended engine`")?;
            let v = s
                .client
                .call("brain.configure", json!({"engine": engine}))
                .await
                .map_err(|e| classify(e.into()))?;
            // Never report success for a choice that was not stored.
            if v["engine_choice"] != json!(engine) {
                return Err(CliError::new(
                    Exit::Config,
                    "the Tamma AI engine did not change",
                ));
            }
            let mut data = json!({
                "engine_choice": v["engine_choice"],
                "engine": v["engine"],
                "seat_tier": v["seat_tier"],
            });
            let mut human = format!("Tamma AI engine set to {engine}");
            if v["engine_choosable"] == json!(false) && v["signed_in"] == json!(true) {
                human.push_str(" (a free seat always uses Lite)");
            }
            if let Some(code) = v["auto_register_error"].as_str() {
                data["auto_register_error"] = json!(code);
                human.push_str(&format!("; registering this device for it failed ({code})"));
            }
            Ok(Outcome::ok("unattended.engine", data, human))
        }
        UnattendedAction::WorkflowConsent => {
            let mut s = ctx.session().await?;
            crate::ops::require(&s, "brain", "`tamma unattended workflow-consent`")?;
            s.client
                .call("brain.workflow_consent", json!({}))
                .await
                .map_err(|e| classify(e.into()))?;
            let mut data = json!({"accepted": true});
            let mut human = String::from("Tamma AI workflow consent given");
            let status = s
                .client
                .call("brain.status", json!({}))
                .await
                .map_err(|e| classify(e.into()))?;
            let needs_full = status["seat_tier"].as_str().is_some_and(|t| t != "free")
                && status["engine"] == json!("lite")
                && status["full_registered"] != json!(true);
            if status["tamma_ai_enabled"] == json!(true)
                && status["signed_in"] == json!(true)
                && status["tamma_ai_entitled"] == json!(true)
                && (status["device_registered"] != json!(true) || needs_full)
            {
                match s.client.call("brain.device.register", json!({})).await {
                    Ok(_) => data["device_registered"] = json!(true),
                    Err(e) => {
                        let e = classify(e.into());
                        let code = e
                            .daemon_code
                            .unwrap_or_else(|| "BRAIN.UNAVAILABLE".to_owned());
                        data["auto_register_error"] = json!(code);
                        human.push_str(&format!("; registering this device failed ({code})"));
                    }
                }
            }
            Ok(Outcome::ok("unattended.workflow_consent", data, human))
        }
        UnattendedAction::JevReasoning { project, state } => {
            let project = project.trim();
            if project.is_empty() {
                return Err(CliError::usage("give the project's id with --project"));
            }
            let on = *state == OnOff::On;
            let mut s = ctx.session().await?;
            let v = s
                .client
                .call(
                    "project.jev_reasoning.set",
                    json!({"project_id": project, "enabled": on}),
                )
                .await
                .map_err(|e| classify(e.into()))?;
            // Never report success for a switch that is not in the state asked for.
            if v["enabled"] != json!(on) {
                return Err(CliError::new(
                    Exit::Config,
                    "Jev reasoning did not change: the project's Tamma settings have errors",
                ));
            }
            Ok(Outcome::ok(
                "unattended.jev_reasoning",
                json!({"project_id": v["project_id"], "enabled": v["enabled"]}),
                format!(
                    "Jev reasoning {} for project {project}",
                    if v["enabled"] == true { "on" } else { "off" }
                ),
            ))
        }
        UnattendedAction::Approvals { action } => approvals(ctx, action).await,
        UnattendedAction::ApproveStart {
            project,
            proposal,
            proposal_flag,
        } => {
            let proposal = proposal
                .as_deref()
                .or(proposal_flag.as_deref())
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .ok_or_else(|| {
                    CliError::usage("give the proposal's id as PROPOSAL or --proposal ID")
                })?;
            let mut s = ctx.session().await?;
            let v = s
                .client
                .call(
                    "orc.approve_start",
                    json!({"project_id": project, "proposal_id": proposal}),
                )
                .await
                .map_err(|e| answer_refused(e.into()))?;
            Ok(Outcome::ok(
                "unattended.approve_start",
                json!({"workflow_id": v["workflow_id"], "status": v["status"]}),
                format!("started {}", crate::ops::cell(&v, &["workflow_id"])),
            ))
        }
    }
}

/// An automation level the app allows (the dial's range).
fn automation_level(level: u32) -> Result<u8, CliError> {
    use tamma_workflows::governance::{DIAL_MAX, DIAL_MIN};
    u8::try_from(level)
        .ok()
        .filter(|l| (DIAL_MIN..=DIAL_MAX).contains(l))
        .ok_or_else(|| {
            CliError::usage(format!(
                "the automation level must be {DIAL_MIN}-{DIAL_MAX}"
            ))
        })
}

/// Saves, for every kind of work without a ranking, the order Desktop's "Use the suggested
/// order" saves: the order already shown for it, else the suggested one.
async fn ranking(ctx: &Ctx) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    crate::ops::require(&s, "providers", "`tamma unattended ranking`")?;
    let view = s
        .client
        .call("provider.roles.get", json!({}))
        .await
        .map_err(|e| classify(e.into()))?;
    let entries = |v: &Value| -> Vec<Value> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let id = e["instance_id"].as_str()?;
                Some(json!({"instance_id": id, "model": e["model"].as_str().unwrap_or("")}))
            })
            .collect()
    };
    let suggested = entries(&view["suggested"]);
    let roles: Vec<Value> = view["roles"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["saved"] != true)
        .filter_map(|r| {
            let shown = entries(&r["entries"]);
            let list = if shown.is_empty() {
                suggested.clone()
            } else {
                shown
            };
            let role = r["id"].as_str()?;
            (!list.is_empty()).then(|| json!({"role": role, "entries": list}))
        })
        .collect();
    let saved: Vec<Value> = roles.iter().map(|r| r["role"].clone()).collect();
    if roles.is_empty() {
        if view["needs_ranking"] == true {
            return Err(CliError::new(
                Exit::Config,
                "there is nothing to rank yet: sign in to an AI provider account first",
            ));
        }
        return Ok(Outcome::ok(
            "unattended.ranking",
            json!({"saved": saved}),
            "every kind of work already has a ranking".into(),
        ));
    }
    let mut params = json!({"roles": roles});
    if let Some(rev) = view["revision"].as_u64() {
        params["expected_revision"] = json!(rev);
    }
    s.client
        .call("provider.roles.set", params)
        .await
        .map_err(|e| classify(e.into()))?;
    let n = saved.len();
    Ok(Outcome::ok(
        "unattended.ranking",
        json!({"saved": saved}),
        format!("saved the suggested order for {n} kind(s) of work"),
    ))
}

/// Finishes the automation tutorial with every statement ticked, at `level` (default: the
/// current automation level, so an earlier `automation-level` is kept).
async fn tutorial(ctx: &Ctx, level: Option<u32>) -> Result<Outcome, CliError> {
    use tamma_workflows::tutorial::{STATEMENTS, TUTORIAL_VERSION};
    let level = level.map(automation_level).transpose()?;
    let mut s = ctx.session().await?;
    let level = match level {
        Some(l) => l,
        None => {
            let dial = s
                .client
                .call("governance.dial.get", json!({}))
                .await
                .map_err(|e| classify(e.into()))?;
            let current = dial["value"].as_u64().and_then(|v| u32::try_from(v).ok());
            automation_level(current.unwrap_or(u32::MAX))
                .map_err(|_| CliError::internal("the daemon sent no automation level"))?
        }
    };
    let at = tamma_core::now_rfc3339();
    let ticks: Vec<Value> = STATEMENTS
        .iter()
        .map(|(screen, statement)| json!({"screen": screen, "statement": statement, "at": at}))
        .collect();
    let v = s
        .client
        .call(
            "governance.tutorial.complete",
            json!({"version": TUTORIAL_VERSION, "level": level, "ticks": ticks}),
        )
        .await
        .map_err(|e| classify(e.into()))?;
    Ok(Outcome::ok(
        "unattended.tutorial",
        json!({"completed": v["status"]["completed"], "value": v["value"]}),
        format!("automation tutorial finished (level {level})"),
    ))
}

/// The escalation card a diff review opens once its fix rounds are spent (#235): Request
/// revision grants one more round with the person's feedback, Reject stops the work.
fn review_escalation(task: &Value) -> bool {
    task["kind"] == "escalation"
        && task["reason"] == tamma_workflows::documents::LifecycleOutcome::RoundsExhausted.as_str()
        && task["subject"]["kind"] == "stage"
}

/// `card` on a listed row for a [`review_escalation`] card.
const REVIEW_ESCALATION_CARD: &str = "review_escalation";

/// The answers a waiting task's card takes: the options the card offers
/// (`tasks::offered_responses`, as Desktop shows them), less what this client cannot send.
fn task_answers(t: &Value) -> Vec<ApprovalAnswer> {
    use ApprovalAnswer::{Allow, Deny, Revise};
    let offered = tamma_workflows::tasks::offered_responses(t);
    let kind = t["kind"].as_str().unwrap_or_default();
    [
        ("accept", Allow),
        ("request_revision", Revise),
        ("reject", Deny),
    ]
    .into_iter()
    .filter(|(id, _)| offered.iter().any(|o| o == id))
    .map(|(_, a)| a)
    // An approval gate takes anything but accept as a denial: a revision would stop it.
    .filter(|a| !(*a == Revise && kind == "action"))
    // A clarification needs its answers and an agent's question one of its options, and
    // this client sends neither: only a reply in your own words. A review escalation
    // (#238) grants another round only with the person's feedback.
    .filter(|a| {
        !(*a == Allow
            && (kind == "clarification"
                || kind == tamma_workflows::orc::agent::HELP_GATE
                || review_escalation(t)))
    })
    .collect()
}

/// The card's label and recommendation for each answer this client can send, in the card's order.
fn answer_options(t: &Value, answers: &[ApprovalAnswer]) -> Value {
    use ApprovalAnswer::{Allow, Deny, Revise};
    let options = tamma_workflows::tasks::offered_options(t);
    json!(options
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| {
            let answer = match o["id"].as_str()? {
                "accept" => Allow,
                "request_revision" => Revise,
                "reject" => Deny,
                _ => return None,
            };
            answers.contains(&answer).then(|| {
                json!({
                    "answer": answer.as_str(),
                    "label": o["label"],
                    "recommended": o["recommended"] == true,
                })
            })
        })
        .collect::<Vec<_>>())
}

/// One table cell for a card's options: `allow: Confirm and re-check (recommended) | revise: Check again`.
fn labelled(options: &[Value]) -> String {
    options
        .iter()
        .map(|o| {
            let answer = o["answer"].as_str().unwrap_or_default();
            let label = o["label"].as_str().unwrap_or_default();
            let mark = if o["recommended"] == true {
                " (recommended)"
            } else {
                ""
            };
            format!("{answer}: {label}{mark}")
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

fn answer_names(answers: &[ApprovalAnswer]) -> Value {
    json!(answers.iter().map(|a| a.as_str()).collect::<Vec<_>>())
}

/// The answers a listed row takes (its `answers`).
fn listed_answers(item: &Value) -> Vec<&str> {
    item["answers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// Why `answer` refuses `decision` on `item` (a row as `list` shows it), with the commands
/// that apply; `None` when the card takes it.
fn wrong_answer(item: &Value, decision: ApprovalAnswer) -> Option<String> {
    let takes = listed_answers(item);
    if takes.contains(&decision.as_str()) {
        return None;
    }
    let id = crate::ops::cell(item, &["id"]);
    let what = if item["type"] == "tool" {
        "a tool approval".to_owned()
    } else if item["card"] == REVIEW_ESCALATION_CARD {
        "this review escalation card (the review rounds ran out)".to_owned()
    } else {
        format!("this {} card", crate::ops::cell(item, &["kind"]))
    };
    let commands: Vec<String> = takes
        .iter()
        .map(|a| match *a {
            "revise" => format!("`tamma unattended approvals answer {id} revise -m <feedback>`"),
            other => format!("`tamma unattended approvals answer {id} {other}`"),
        })
        .collect();
    let how = if commands.is_empty() {
        "answer it in Tamma Desktop".to_owned()
    } else {
        format!("answer it with {}", commands.join(" or "))
    };
    Some(format!("{what} takes no `{}`: {how}", decision.as_str()))
}

/// One thing waiting for a person: a workflow gate (`task`) or a tool approval (`tool`).
async fn pending(s: &mut crate::session::Session) -> Result<Vec<Value>, CliError> {
    let mut out = Vec::new();
    for t in crate::ops::task_rows(s, "pending")
        .await
        .map_err(answer_refused)?
    {
        // Only what the daemon lets this client answer (the same list): never an
        // automation-level request (setup) or a peer message, which stay Desktop's.
        let kind = t["kind"].as_str().unwrap_or_default();
        if !tamma_workflows::tasks::ANSWERABLE_WITHOUT_DESKTOP.contains(&kind) {
            continue;
        }
        let mut row = json!({
            "id": t["task_id"],
            "type": "task",
            "kind": t["kind"],
            "action": t["action_key"],
            "title": t["title"],
            "revision": t["revision"],
        });
        if review_escalation(&t) {
            row["card"] = json!(REVIEW_ESCALATION_CARD);
        }
        let answers = task_answers(&t);
        row["answers"] = answer_names(&answers);
        // What each answer means on Desktop's card, and which one it recommends: the answer
        // names alone do not say that `allow` on a not-done card confirms a run command.
        row["options"] = answer_options(&t, &answers);
        // A drop card quotes what the person asked and why it would be left out: the person
        // cannot choose Keep or Drop from the title alone.
        if kind == tamma_workflows::asked::TASK_KIND {
            row["summary"] = t["summary"].clone();
        }
        // A test command card: the commands found in the project, as text to answer with
        // (`answer <id> allow -m "<command>"`). Shown on this computer only.
        if kind == tamma_workflows::test_command::KIND {
            let suggested: Vec<String> = t["subject"]["candidates"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| serde_json::from_value::<Vec<String>>(c.clone()).ok())
                .map(shell_words::join)
                .collect();
            row["suggestion"] = json!(suggested.first());
            row["suggested"] = json!(suggested);
        }
        out.push(row);
    }
    out.extend(tool_approvals(s, None).await?);
    Ok(out)
}

/// The model turns' tool calls waiting for the person's answer (in `project_id`'s turns when
/// given): each as an approvals row (`id` = `<turn>:<request>`). The tool's input is never in it.
pub(crate) async fn tool_approvals(
    s: &mut crate::session::Session,
    project_id: Option<&str>,
) -> Result<Vec<Value>, CliError> {
    let mut out = Vec::new();
    if crate::ops::features(s).iter().any(|f| f == "providers") {
        let turns = s
            .client
            .call("provider.turn.list", json!({}))
            .await
            .map_err(|e| answer_refused(e.into()))?;
        for turn in turns["turns"].as_array().into_iter().flatten() {
            let Some(turn_id) = turn["turn_id"].as_str() else {
                continue;
            };
            if turn["pending_approvals"].as_u64().unwrap_or(0) == 0 {
                continue;
            }
            if project_id.is_some_and(|p| turn["project_id"].as_str() != Some(p)) {
                continue;
            }
            // Only what is waiting, never the event page (`after_seq` past the end).
            let v = s
                .client
                .call(
                    "provider.turn.events",
                    json!({"turn_id": turn_id, "after_seq": u64::MAX, "limit": 1}),
                )
                .await
                .map_err(|e| answer_refused(e.into()))?;
            for p in v["pending_approvals"].as_array().into_iter().flatten() {
                let Some(request_id) = p["request"]["request_id"].as_str() else {
                    continue;
                };
                // The tool's input is untrusted and may hold anything: never shown.
                let mut row = json!({
                    "id": format!("{turn_id}:{request_id}"),
                    "type": "tool",
                    "kind": "tool",
                    "turn_id": turn_id,
                    "request_id": request_id,
                    "tool": p["request"]["tool_name"],
                    "expires_at_ms": p["expires_at_ms"],
                });
                row["answers"] = answer_names(&[ApprovalAnswer::Allow, ApprovalAnswer::Deny]);
                out.push(row);
            }
        }
    }
    Ok(out)
}

async fn approvals(ctx: &Ctx, action: &UnattendedApprovalsAction) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    let waiting = pending(&mut s).await?;
    match action {
        UnattendedApprovalsAction::List => {
            // The answers as one cell (`revise|deny`): the JSON keeps them as a list.
            let rows: Vec<Value> = waiting
                .iter()
                .map(|w| {
                    let mut r = w.clone();
                    r["answers"] = json!(listed_answers(w).join("|"));
                    // With the card's labels when it has them:
                    // `allow: Confirm and re-check (recommended) | revise: Check again`.
                    if let Some(options) = w["options"].as_array().filter(|o| !o.is_empty()) {
                        r["answers"] = json!(labelled(options));
                    }
                    r
                })
                .collect();
            let human = crate::ops::table_of(
                &rows,
                &[
                    ("ID", &["id"]),
                    ("TYPE", &["type"]),
                    ("KIND", &["card", "kind"]),
                    ("WHAT", &["tool", "action", "kind"]),
                    ("ANSWERS", &["answers"]),
                    ("TITLE", &["title"]),
                    ("SUGGESTED", &["suggestion"]),
                ],
                "nothing is waiting for an answer",
            );
            Ok(Outcome::ok(
                "unattended.approvals.list",
                json!({"approvals": waiting}),
                human,
            ))
        }
        UnattendedApprovalsAction::Answer {
            id,
            decision,
            reason,
        } => {
            let decision = *decision;
            let reason = reason.as_deref().map(str::trim).filter(|r| !r.is_empty());
            let Some(item) = waiting.iter().find(|w| w["id"] == id.as_str()) else {
                return Err(CliError::new(
                    Exit::NotFound,
                    "nothing waiting has that id (it may have been answered or timed out); see                      `tamma unattended approvals list`",
                ));
            };
            if let Some(why) = wrong_answer(item, decision) {
                return Err(CliError::usage(why));
            }
            // After the card's answers, so a card that takes no `revise` says so first.
            if decision == ApprovalAnswer::Revise && reason.is_none() {
                return Err(CliError::usage(
                    "`revise` sends feedback for the revision: give it with `-m <feedback>` \
                     (`--message`), not empty",
                ));
            }
            let allow = decision == ApprovalAnswer::Allow;
            if item["type"] == "tool" {
                let mut params = json!({
                    "turn_id": item["turn_id"],
                    "request_id": item["request_id"],
                    "decision": if allow { "allow_once" } else { "deny" },
                });
                if let Some(r) = reason {
                    params["reason"] = json!(r);
                }
                s.client
                    .call("provider.turn.approval.respond", params)
                    .await
                    .map_err(|e| answer_refused(e.into()))?;
            } else {
                let mut params = json!({
                    "task_id": item["id"],
                    "expected_revision": item["revision"],
                    "command_id": tamma_core::CommandId::generate().to_string(),
                    "response": match decision {
                        ApprovalAnswer::Allow => "accept",
                        ApprovalAnswer::Deny => "reject",
                        ApprovalAnswer::Revise => "request_revision",
                    },
                    "wait": false,
                });
                if let Some(r) = reason {
                    params["feedback"] = json!(r);
                }
                s.client
                    .call("task.respond", params)
                    .await
                    .map_err(|e| answer_refused(e.into()))?;
            }
            let word = match decision {
                ApprovalAnswer::Allow => "allowed",
                ApprovalAnswer::Deny => "denied",
                ApprovalAnswer::Revise => "revised",
            };
            Ok(Outcome::ok(
                "unattended.approvals.answer",
                json!({"id": item["id"], "type": item["type"], "decision": word}),
                format!("{word} {}", crate::ops::cell(item, &["id"])),
            ))
        }
    }
}

/// Like [`classify`], for answering approvals: the daemon decided at start whether this
/// folder is of unattended origin.
fn answer_refused(e: CliError) -> CliError {
    let mut e = classify(e);
    if e.daemon_code.as_deref() == Some(tammad::CODE_USER_SESSION_REQUIRED) {
        e.message = "the running daemon does not take answers from this client: the folder was                      not an unattended data folder when it started, or Tamma Desktop has opened                      it"
        .into();
    }
    e
}

async fn signin(ctx: &Ctx, token: Zeroizing<String>) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    crate::ops::require(&s, "brain", "`tamma unattended signin`")?;
    let params = json!({"seat_jwt": token.as_str(), "auto_register_device": true});
    drop(token);
    let v = s
        .client
        .call("brain.auth.set_session", params)
        .await
        .map_err(|e| classify(e.into()))?;
    if let Some(code) = v["auto_register_error"].as_str() {
        let mut e = CliError::new(
            Exit::Internal,
            format!("signed in, but registering this device failed ({code})"),
        );
        e.daemon_code = Some(code.to_owned());
        return Err(classify(e));
    }
    let body = json!({
        "signed_in": v["signed_in"],
        "seat_tier": v["seat_tier"],
        "tamma_ai_enabled": v["tamma_ai_enabled"],
        "device_registered": v["device_registered"],
    });
    let tier = v["seat_tier"].as_str().unwrap_or("free").to_owned();
    Ok(Outcome::ok(
        "unattended.signin",
        body,
        format!("signed in ({tier} seat)"),
    ))
}

async fn enroll(
    ctx: &Ctx,
    code: Zeroizing<String>,
    label: Option<String>,
) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    crate::ops::require(&s, "brain", "`tamma unattended enroll`")?;
    let mut params = json!({"enrollment_code": code.as_str()});
    drop(code);
    if let Some(l) = label {
        params["label"] = json!(l);
    }
    let v = s
        .client
        .call("brain.auth.enroll_test_seat", params)
        .await
        .map_err(|e| classify(e.into()))?;
    if let Some(code) = v["auto_register_error"].as_str() {
        let mut e = CliError::new(
            Exit::Internal,
            format!("enrolled, but registering this device failed ({code})"),
        );
        e.daemon_code = Some(code.to_owned());
        return Err(classify(e));
    }
    let body = json!({
        "signed_in": v["signed_in"],
        "test_seat": true,
        "seat_tier": v["seat_tier"],
        "tamma_ai_enabled": v["tamma_ai_enabled"],
        "device_registered": v["device_registered"],
        "device_id": v["device_id"],
    });
    let tier = v["seat_tier"].as_str().unwrap_or("free").to_owned();
    Ok(Outcome::ok(
        "unattended.enroll",
        body,
        format!("test seat enrolled on this machine ({tier} seat)"),
    ))
}

async fn decisions_key(
    ctx: &Ctx,
    key: Zeroizing<String>,
    verify: bool,
) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    let params: Value = json!({"key": key.as_str()});
    drop(key);
    let stored = s.client.call("decision.key.set", params).await;
    let stored = stored.map_err(|e| {
        let e = classify(e.into());
        if e.exit == Exit::Usage {
            CliError::new(Exit::Auth, "the Fast-decisions key is not valid")
        } else {
            e
        }
    })?;
    let mut body = json!({"present": stored["present"], "last4": stored["last4"]});
    if !verify {
        return Ok(Outcome::ok(
            "unattended.decisions_key",
            body,
            "Fast-decisions key stored (not checked)".into(),
        ));
    }
    let checked = s
        .client
        .call("decision.key.verify", json!({}))
        .await
        .map_err(|e| classify(e.into()))?;
    let status = checked["status"]
        .as_str()
        .unwrap_or("unreachable")
        .to_owned();
    body["status"] = json!(status);
    match status.as_str() {
        "valid" => Ok(Outcome::ok(
            "unattended.decisions_key",
            body,
            "Fast-decisions key stored and checked".into(),
        )),
        "rejected" | "missing" => Err(CliError::new(
            Exit::Auth,
            "the Fast-decisions service rejected the key",
        )),
        _ => {
            let mut e = CliError::new(
                Exit::Network,
                format!("the key is stored but could not be checked ({status}); try again"),
            );
            e.retryable = true;
            Err(e)
        }
    }
}

/// Maps the daemon's answer to the documented `tamma unattended` exit codes.
fn classify(mut e: CliError) -> CliError {
    let code = e.daemon_code.clone().unwrap_or_default();
    let exit = match code.as_str() {
        tammad::CODE_USER_SESSION_REQUIRED => {
            e.message = "the running daemon does not accept unattended setup here: the folder \
                         was not unattended when it started (restart it after `tamma unattended \
                         init`), Tamma Desktop has opened it, or an agent has already run"
                .into();
            Exit::Governance
        }
        tammad::CODE_AGENT_FORBIDDEN => Exit::Governance,
        // `jev-reasoning on` for a project whose Tamma settings have errors.
        c if c.starts_with("CONFIG.") => Exit::Config,
        tammad::CODE_KEYCHAIN_UNAVAILABLE | crate::exit::BRAIN_KEYCHAIN_UNAVAILABLE => {
            Exit::Keychain
        }
        "BRAIN.INVALID_INPUT"
        | "BRAIN.UNAUTHORIZED"
        | "BRAIN.FORBIDDEN"
        | "BRAIN.NOT_SIGNED_IN" => Exit::Auth,
        c if c.starts_with("ENTITLEMENT.") => Exit::Auth,
        "BRAIN.UNREACHABLE" | "BRAIN.UNAVAILABLE" | "BRAIN.RATE_LIMITED" | "BRAIN.HTTP_ERROR" => {
            Exit::Network
        }
        c if c.starts_with("CELL.") => Exit::Network,
        _ => return e,
    };
    e.exit = exit;
    e.retryable = exit == Exit::Network;
    e
}

/// Refuses every `tamma unattended` command inside an agent session (a process Tamma started
/// for an agent): setup is for the kit, never for the agents it benchmarks.
pub fn refuse_agent_session() -> Result<(), CliError> {
    if crate::governance::is_agent_session() {
        let mut e = CliError::new(
            Exit::Governance,
            "agent sessions cannot run `tamma unattended`",
        );
        e.daemon_code = Some(tammad::CODE_AGENT_FORBIDDEN.to_owned());
        return Err(e);
    }
    Ok(())
}

/// Refuses a secret given on the command line, before anything else is checked.
pub fn refuse_argv_secret(action: &UnattendedAction) -> Result<(), CliError> {
    match action {
        UnattendedAction::Signin { argv_secret, .. }
        | UnattendedAction::Enroll { argv_secret, .. }
        | UnattendedAction::DecisionsKey { argv_secret, .. } => no_argv_secret(argv_secret),
        UnattendedAction::Init
        | UnattendedAction::DecisionsConsent
        | UnattendedAction::AutomationLevel { .. }
        | UnattendedAction::Ranking { .. }
        | UnattendedAction::Tutorial { .. }
        | UnattendedAction::BrainConfigure { .. }
        | UnattendedAction::Engine { .. }
        | UnattendedAction::WorkflowConsent
        | UnattendedAction::JevReasoning { .. }
        | UnattendedAction::Approvals { .. }
        | UnattendedAction::ApproveStart { .. } => Ok(()),
    }
}

fn no_argv_secret(argv: &[String]) -> Result<(), CliError> {
    if argv.is_empty() {
        Ok(())
    } else {
        // Never echo what was given: it may be the secret.
        Err(CliError::usage(
            "secrets are never accepted on the command line; use a file, stdin or the \
             environment (see --help)",
        ))
    }
}

/// Reads one secret from `file`, stdin, or `env` (in that order of the flags given).
fn read_secret(
    file: Option<&Path>,
    stdin: bool,
    env: Option<&str>,
    what: &str,
    how: &str,
) -> Result<Zeroizing<String>, CliError> {
    let mut raw = Zeroizing::new(String::new());
    if let Some(path) = file {
        std::fs::File::open(path)
            .and_then(|f| f.take(MAX_SECRET_BYTES + 1).read_to_string(&mut raw))
            .map_err(|e| CliError::usage(format!("cannot read the {what} file: {e}")))?;
    } else if stdin {
        std::io::stdin()
            .take(MAX_SECRET_BYTES + 1)
            .read_to_string(&mut raw)
            .map_err(|e| CliError::usage(format!("cannot read the {what} from stdin: {e}")))?;
    } else if let Some(value) = env.and_then(|name| std::env::var(name).ok()) {
        raw = Zeroizing::new(value);
    } else {
        return Err(CliError::usage(format!("give the {what} with {how}")));
    }
    if raw.len() as u64 > MAX_SECRET_BYTES {
        return Err(CliError::new(Exit::Auth, format!("the {what} is too long")));
    }
    let trimmed = Zeroizing::new(raw.trim().to_owned());
    if trimmed.is_empty() {
        return Err(CliError::usage(format!("the {what} is empty")));
    }
    Ok(trimmed)
}

/// One line with no spaces or control characters.
fn plain_token(value: &str) -> bool {
    !value.is_empty() && !value.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// A test-seat enrollment code: `tse_` and 43 base64url characters.
fn looks_like_enrollment_code(value: &str) -> bool {
    value.len() == 47
        && value.starts_with("tse_")
        && value[4..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A seat token is a compact JWT: three non-empty dot-separated parts.
fn looks_like_seat(value: &str) -> bool {
    plain_token(value) && {
        let parts: Vec<&str> = value.split('.').collect();
        parts.len() == 3 && parts.iter().all(|p| !p.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seat_and_key_shapes() {
        assert!(looks_like_seat("test-seat-token.e30.sig"));
        assert!(!looks_like_seat("test-seat-token"));
        assert!(!looks_like_seat("a..c"));
        assert!(!looks_like_seat("a.b c.d"));
        assert!(plain_token("test-jev-key"));
        assert!(!plain_token("test jev key"));
        assert!(!plain_token("test\njev"));
    }

    #[test]
    fn automation_levels_are_the_dials_range() {
        assert_eq!(automation_level(0).unwrap(), 0);
        assert_eq!(automation_level(100).unwrap(), 100);
        for bad in [101, 255, 256, u32::MAX] {
            assert_eq!(automation_level(bad).unwrap_err().exit, Exit::Usage);
        }
    }

    #[test]
    fn argv_secrets_are_refused_without_echo() {
        let e = no_argv_secret(&["test-seat-token".into()]).unwrap_err();
        assert_eq!(e.exit, Exit::Usage);
        assert!(!e.message.contains("test-seat-token"));
        assert!(no_argv_secret(&[]).is_ok());
    }

    #[test]
    fn daemon_codes_map_to_documented_exits() {
        let with = |code: &str| {
            let mut e = CliError::new(Exit::Internal, "x");
            e.daemon_code = Some(code.into());
            classify(e).exit
        };
        assert_eq!(with(tammad::CODE_USER_SESSION_REQUIRED), Exit::Governance);
        assert_eq!(with(tammad::CODE_KEYCHAIN_UNAVAILABLE), Exit::Keychain);
        assert_eq!(with("DECISION.KEYCHAIN_UNAVAILABLE"), Exit::Keychain);
        // A device registration that failed on the keychain after sign-in
        // (`auto_register_error`).
        assert_eq!(with("BRAIN.KEYCHAIN_UNAVAILABLE"), Exit::Keychain);
        assert_eq!(with("BRAIN.INVALID_INPUT"), Exit::Auth);
        assert_eq!(with("BRAIN.UNREACHABLE"), Exit::Network);
        assert_eq!(with("BRAIN.UNAVAILABLE"), Exit::Network);
        assert_eq!(with("CELL.UNAVAILABLE"), Exit::Network);
        assert_eq!(with("CELL.UPSTREAM_ERROR"), Exit::Network);
        assert_eq!(with("ENTITLEMENT.TAMMA_AI_REQUIRED"), Exit::Auth);
        assert_eq!(with(tammad::CODE_AGENT_FORBIDDEN), Exit::Governance);
        assert_eq!(with("CONFIG.VALIDATION_FAILED"), Exit::Config);
        assert_eq!(with("OTHER.CODE"), Exit::Internal);
    }

    /// A listed row for inbox task `t`, as `pending` builds it.
    fn row(t: &Value) -> Value {
        let mut r = json!({"id": "task-1", "type": "task", "kind": t["kind"]});
        if review_escalation(t) {
            r["card"] = json!(REVIEW_ESCALATION_CARD);
        }
        r["answers"] = answer_names(&task_answers(t));
        r
    }

    fn answers(t: &Value) -> Value {
        row(t)["answers"].clone()
    }

    #[test]
    fn a_not_done_card_lists_what_each_answer_does_and_which_is_recommended() {
        // A run command that needs the person's confirmation: `allow` confirms it. Without
        // the labels a kit answered `revise` each time, and no code change can confirm it.
        let t = json!({"kind": "escalation", "reason": "not done",
                       "subject": {"kind": "not_done", "failed_checks": ["run_command"],
                                   "needs_confirmation": true, "retry_recommended": true}});
        let options = answer_options(&t, &task_answers(&t));
        assert_eq!(
            options,
            json!([
                {"answer": "allow", "label": "Confirm and re-check", "recommended": true},
                {"answer": "revise", "label": "Check again", "recommended": false},
                {"answer": "deny", "label": "Stop run", "recommended": false},
            ])
        );
        assert_eq!(
            labelled(options.as_array().unwrap()),
            "allow: Confirm and re-check (recommended) | revise: Check again | deny: Stop run"
        );
        // An answer this client cannot send is not listed: a review escalation takes no allow.
        let review = json!({"kind": "escalation", "reason": "RoundsExhausted",
                            "subject": {"kind": "stage", "id": "implement", "review_rounds": 2}});
        let listed = answer_options(&review, &task_answers(&review));
        assert!(
            listed
                .as_array()
                .unwrap()
                .iter()
                .all(|o| o["answer"] != "allow"),
            "{listed}"
        );
    }

    #[test]
    fn review_escalation_cards_take_revise_or_deny() {
        let task = json!({"kind": "escalation", "reason": "RoundsExhausted",
                          "summary": "Review: overflow. Request another fix round, or reject to stop this work.",
                          "subject": {"kind": "stage", "id": "implement", "review_rounds": 2}});
        assert!(review_escalation(&task));
        // A document whose review rounds ran out, or another escalation, is not one.
        for other in [
            json!({"kind": "escalation", "reason": "RoundsExhausted", "subject": {"kind": "lifecycle", "id": "run-1"}}),
            json!({"kind": "escalation", "reason": "NeedsPerson", "subject": {"kind": "stage"}}),
            json!({"kind": "action", "reason": "RoundsExhausted", "subject": {"kind": "stage"}}),
        ] {
            assert!(!review_escalation(&other), "{other}");
        }
        let r = row(&task);
        assert_eq!(r["answers"], json!(["revise", "deny"]));
        assert_eq!(wrong_answer(&r, ApprovalAnswer::Revise), None);
        assert_eq!(wrong_answer(&r, ApprovalAnswer::Deny), None);
        let why = wrong_answer(&r, ApprovalAnswer::Allow).unwrap();
        assert!(why.starts_with("this review escalation card"), "{why}");
        assert!(
            why.contains("approvals answer task-1 revise -m <feedback>")
                && why.contains("approvals answer task-1 deny"),
            "{why}"
        );
    }

    /// Escalations that cannot be approved as they are (the card offers no accept) take only
    /// a revision or a stop; those that can take all three.
    #[test]
    fn escalations_take_allow_only_when_their_card_offers_it() {
        let cannot = [
            // A devrun stage that stopped (`engine::devrun_escalation`).
            json!({"kind": "escalation", "reason": "budget_exhausted",
                   "subject": {"kind": "stage", "id": "implement", "evidence": {"can_accept": false}}}),
            // A document that ran out of repairs without a well-formed draft.
            json!({"kind": "escalation", "reason": "ValidationExhausted",
                   "subject": {"kind": "lifecycle", "id": "run-1", "evidence": {"can_accept": false}}}),
        ];
        for t in cannot {
            assert_eq!(answers(&t), json!(["revise", "deny"]), "{t}");
            let why = wrong_answer(&row(&t), ApprovalAnswer::Allow).unwrap();
            assert!(
                why.contains("revise -m <feedback>") && why.contains("deny`"),
                "{why}"
            );
        }
        let can = [
            json!({"kind": "escalation", "reason": "ValidationExhausted",
                   "subject": {"kind": "lifecycle", "id": "run-1", "evidence": {"can_accept": true}}}),
            json!({"kind": "escalation", "reason": "NeedsPerson", "subject": {"kind": "lifecycle", "id": "run-1"}}),
            json!({"kind": "escalation", "reason": "RoundsExhausted", "subject": {"kind": "lifecycle", "id": "run-1"}}),
            // A not-done card offers "Accept as is" (or Confirm and re-check / Confirm completion).
            json!({"kind": "escalation", "reason": "not done",
                   "subject": {"kind": "not_done", "needs_confirmation": false, "confirm_completion": false}}),
            json!({"kind": "escalation", "reason": "not done",
                   "subject": {"kind": "not_done", "needs_confirmation": true}}),
            json!({"kind": "escalation", "reason": "not done",
                   "subject": {"kind": "not_done", "confirm_completion": true}}),
        ];
        for t in can {
            assert_eq!(answers(&t), json!(["allow", "revise", "deny"]), "{t}");
        }
    }

    #[test]
    fn other_cards_list_the_answers_they_take() {
        // An approval gate takes a revision as a denial: allow or deny only.
        let gate = json!({"kind": "action", "reason": "Your approval is required.", "subject": {}});
        assert_eq!(answers(&gate), json!(["allow", "deny"]));
        assert_eq!(
            wrong_answer(&row(&gate), ApprovalAnswer::Revise).unwrap(),
            "this action card takes no `revise`: answer it with \
             `tamma unattended approvals answer task-1 allow` or \
             `tamma unattended approvals answer task-1 deny`"
        );
        // A clarification needs its answers, an agent's question one of its options.
        let clarification = json!({"kind": "clarification", "subject": {}});
        let help =
            json!({"kind": "help", "subject": {"options": [{"id": "accept", "label": "Go"}]}});
        for t in [clarification, help] {
            assert_eq!(answers(&t), json!(["revise", "deny"]), "{t}");
            assert!(wrong_answer(&row(&t), ApprovalAnswer::Allow).is_some());
        }
        let acceptance = json!({"kind": "acceptance", "subject": {}});
        assert_eq!(answers(&acceptance), json!(["allow", "revise", "deny"]));
        let test_command = json!({"kind": "test_command", "subject": {}});
        assert_eq!(answers(&test_command), json!(["allow", "revise", "deny"]));
        let reviewer = json!({"kind": "reviewer", "subject": {}});
        assert_eq!(answers(&reviewer), json!(["allow", "deny"]));
        let tool =
            json!({"id": "turn:req", "type": "tool", "kind": "tool", "answers": ["allow", "deny"]});
        assert_eq!(
            wrong_answer(&tool, ApprovalAnswer::Revise).unwrap(),
            "a tool approval takes no `revise`: answer it with \
             `tamma unattended approvals answer turn:req allow` or \
             `tamma unattended approvals answer turn:req deny`"
        );
        assert_eq!(wrong_answer(&tool, ApprovalAnswer::Allow), None);
    }
}
