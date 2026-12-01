//! Per-project Activity read projection.
//!
//! Only allowlisted, non-secret metadata crosses this boundary. In particular, message bodies,
//! tool arguments and output, failure messages, completion summaries, and unknown payload fields
//! are deliberately never copied into an Activity item.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tamma_core::{ErrorCode, EventFilter, EventType, Seq, StoredEvent};
use tamma_decide::decision::{DeciderKind, DecisionKind, DecisionReason, ReasonCode, ALWAYS_HUMAN};
use tamma_providers::turn_usage::TurnUsageRecord;
use tamma_store::{EventQuery, Store};

use super::router::params;
use super::rpc::RpcError;

const DEFAULT_PAGE: usize = 50;
const MAX_PAGE: usize = 100;
const MAX_REPLAY_STEPS: usize = 500;

const ACTIVITY_TYPES: &[&str] = &[
    "ORC.MESSAGE.SUBMITTED",
    "ORC.MESSAGE.APPENDED",
    "WORKFLOW.RUN.STARTED",
    "WORKFLOW.RUN.WAITING",
    "WORKFLOW.RUN.ESCALATED",
    "WORKFLOW.RUN.RESUMED",
    "WORKFLOW.RUN.COMPLETED",
    "WORKFLOW.RUN.FAILED",
    "WORKFLOW.RUN.CANCELLED",
    "WORKFLOW.RUN.REJECTED",
    "WORKFLOW.STAGE.COMPLETED",
    "WORKFLOW.STAGE.FAILED",
    "WORKFLOW.EFFECT.COMPLETED",
    "SUBTHREAD.SPAWN.RECORDED",
    "SUBTHREAD.STATUS.CHANGED",
    "DECISION.AUDIT.MADE",
    "ORC.TOOL.COMPLETED",
    "ORC.TOOL.APPROVAL_REQUIRED",
    "ORC.TOOL.DENIED",
    "ORC.TOOL.FAILED",
    "APPROVAL.REQUEST.CREATED",
    "APPROVAL.REQUEST.PENDING",
    "APPROVAL.RESPOND.COMPLETED",
    "TASK.GATE.RESOLVED",
    "THREAD.APPROVAL.RESOLVED",
    "READING_ROOM.ANSWER.RECORDED",
    "PROVIDER_RUN.TURN.STREAMED",
    "WORKSPACE.DIFF.CAPTURED",
    "CHECKPOINT.CAPTURE.SUCCEEDED",
    "PR.LINK.CHANGED",
    "PR.MERGE.SETTLED",
    "BRANCH_STACK.MERGE.PROGRESSED",
    "PROVIDER.FAILOVER.SWITCHED",
    "PROVIDER.SWITCHBACK.COMPLETED",
    "PROVIDER.QUOTA.RECOVERED",
    "COST.TURN.RECORDED",
    "WORKFLOW.COMPLETION.CHECKED",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ActivityCategory {
    Message,
    Run,
    Agent,
    Decision,
    Approval,
    Change,
    Error,
    Account,
    Usage,
    Completion,
}

#[derive(Debug, Clone, Serialize)]
struct ActivityLink {
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    checkpoint_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    decision_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    number: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
struct DecisionDetail {
    id: String,
    action: String,
    action_level: u8,
    automation_level: u8,
    choice: Option<String>,
    reason: String,
    answered_by: &'static str,
    outcome: &'static str,
}

#[derive(Debug, Clone, Serialize)]
struct ActivityItem {
    id: String,
    seq: Seq,
    at: String,
    project_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_label: Option<String>,
    category: ActivityCategory,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    tamma_decided: bool,
    done_stamp: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    decision: Option<DecisionDetail>,
    #[serde(skip_serializing_if = "Option::is_none")]
    link: Option<ActivityLink>,
}

#[derive(Debug, Default, Clone)]
struct ProjectionContext {
    run_projects: HashMap<String, String>,
    run_agents: HashMap<String, String>,
    tool_names: HashMap<String, String>,
}

#[derive(Debug, Default)]
struct ActivityCache {
    last: Seq,
    items: Vec<ActivityItem>,
    context: ProjectionContext,
}

type CacheMap = HashMap<String, ActivityCache>;

fn caches() -> std::sync::MutexGuard<'static, CacheMap> {
    static CACHES: OnceLock<Mutex<CacheMap>> = OnceLock::new();
    CACHES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

fn internal(error: impl std::fmt::Display) -> RpcError {
    RpcError::new(ErrorCode::Internal, error.to_string())
}

fn string<'a>(p: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| {
        p.get(*key)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
    })
}

fn number(p: &Map<String, Value>, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|key| p.get(*key).and_then(Value::as_u64))
}

fn tag<'a>(event: &'a StoredEvent, keys: &[&str]) -> Option<&'a str> {
    event.tags.iter().find_map(|tag| {
        keys.iter()
            .any(|key| tag.key == *key)
            .then_some(tag.value.as_str())
            .filter(|v| !v.is_empty())
    })
}

fn run_id(event: &StoredEvent, p: &Map<String, Value>) -> Option<String> {
    string(p, &["runId", "run_id", "workflowId", "workflow_id"])
        .or_else(|| tag(event, &["runId", "workflowId"]))
        .map(str::to_owned)
}

fn project_id(
    event: &StoredEvent,
    p: &Map<String, Value>,
    context: &ProjectionContext,
    run: Option<&str>,
) -> Option<String> {
    string(p, &["projectId", "project_id"])
        .or_else(|| tag(event, &["projectId", "project_id"]))
        .map(str::to_owned)
        .or_else(|| run.and_then(|id| context.run_projects.get(id).cloned()))
}

fn stage_label(stage: &str) -> String {
    let base = stage
        .rsplit_once("-r")
        .filter(|(_, suffix)| suffix.bytes().all(|b| b.is_ascii_digit()))
        .map_or(stage, |(base, _)| base);
    match base {
        "research" => "Research".into(),
        "ambiguity" => "Clarity check".into(),
        "plan" => "Plan".into(),
        "test_spec" | "test_plan" => "Test planning".into(),
        "implement" => "Implementation".into(),
        "diff_review" | "review" => "Change review".into(),
        "push" => "Push changes".into(),
        "pr" => "Open pull request".into(),
        "merge" => "Merge".into(),
        "triage" => "Triage".into(),
        _ => "Workflow step".into(),
    }
}

fn agent_id_for_stage(stage: &str) -> &'static str {
    match stage {
        "research" => "researcher",
        "ambiguity" => "analyst",
        "plan" => "planner",
        "test_spec" | "test_plan" => "tester",
        "implement" => "implementer",
        "diff_review" | "review" => "reviewer",
        "push" | "pr" | "merge" => "forge",
        "triage" => "triager",
        _ => "agent",
    }
}

fn canonical_agent(raw: &str) -> String {
    match raw {
        "orc" => "orchestrator".into(),
        "developer" => "implementer".into(),
        "qa" => "tester".into(),
        other => other.into(),
    }
}

fn agent_label(id: &str) -> String {
    match id {
        "orchestrator" | "orc" | "jev" | "decisions" => "Tamma".into(),
        "implementer" | "developer" => "Developer".into(),
        "reviewer" => "Reviewer".into(),
        "tester" | "qa" => "Tester".into(),
        "planner" => "Planner".into(),
        "architect" => "Architect".into(),
        "repairer" => "Fixer".into(),
        "researcher" => "Researcher".into(),
        "analyst" => "Analyst".into(),
        "forge" => "Release agent".into(),
        "triager" => "Triage agent".into(),
        _ => "Agent".into(),
    }
}

fn safe_action_label(raw: Option<&str>) -> String {
    raw.filter(|label| (1..=160).contains(&label.len()) && !label.chars().any(char::is_control))
        .unwrap_or("An action")
        .to_owned()
}

fn choice_label(choice: Option<&str>) -> Option<String> {
    let label = match choice? {
        "allow_once" => "Allow once",
        "allow_session" => "Allow for this session",
        "deny" | "reject" | "rejected" => "Deny",
        "accept" | "approve" | "approved" => "Accept",
        "request_revision" => "Request changes",
        "retry" => "Try again",
        "debug" => "Investigate",
        "switch_agent" => "Switch agent",
        "stop_escalate" => "Stop and ask you",
        "done" => "Done",
        "not_finished" => "Not finished",
        "escalate" => "Ask you",
        _ => "Chosen option",
    };
    Some(label.into())
}

fn decision_reason(code: Option<&str>, level: u8, dial: u8, count: u32) -> String {
    let parsed = code
        .and_then(|raw| serde_json::from_value::<ReasonCode>(Value::String(raw.to_owned())).ok());
    match parsed {
        Some(ReasonCode::WithinDial) => DecisionReason::within_dial(dial).message().into(),
        Some(ReasonCode::ExceedsDial) => DecisionReason::exceeds_dial(level, dial).message().into(),
        Some(ReasonCode::ReadOnlySummary) => {
            DecisionReason::read_only_summary(count).message().into()
        }
        Some(code) => code.default_template().into(),
        None => "The reason was not recorded.".into(),
    }
}

fn run_link(run: &Option<String>) -> Option<ActivityLink> {
    run.as_ref().map(|id| ActivityLink {
        kind: "run",
        run_id: Some(id.clone()),
        checkpoint_id: None,
        decision_id: None,
        url: None,
        repo: None,
        number: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn item(
    event: &StoredEvent,
    project_id: String,
    run: Option<String>,
    agent: Option<String>,
    category: ActivityCategory,
    title: impl Into<String>,
    detail: Option<String>,
) -> ActivityItem {
    let agent = agent.map(|id| canonical_agent(&id));
    ActivityItem {
        id: event.event_id.to_string(),
        seq: event.seq,
        at: event.recorded_at.clone(),
        project_id,
        run_id: run,
        agent_label: agent.as_deref().map(agent_label),
        agent_id: agent,
        category,
        title: title.into(),
        detail,
        tamma_decided: false,
        done_stamp: false,
        decision: None,
        link: None,
    }
}

fn tool_kind(name: &str) -> Option<(&'static str, &'static str)> {
    match name.to_ascii_lowercase().as_str() {
        "edit" | "write" | "multiedit" | "notebookedit" | "file_write" => {
            Some(("Edited project files", "Edit failed"))
        }
        "bash" | "shell" | "shell_execute" => Some(("Ran a command", "Command failed")),
        _ => None,
    }
}

fn project_event(context: &mut ProjectionContext, event: &StoredEvent) -> Option<ActivityItem> {
    let p = event.payload.as_object()?;
    let ty = event.event_type.as_str();
    let run = run_id(event, p);
    if let (Some(run), Some(project)) = (
        run.as_deref(),
        string(p, &["projectId", "project_id"]).or_else(|| tag(event, &["projectId"])),
    ) {
        context
            .run_projects
            .insert(run.to_owned(), project.to_owned());
    }
    let project = project_id(event, p, context, run.as_deref())?;
    let stage = string(p, &["stage_id", "stageId"]);
    if let (Some(run), Some(stage)) = (run.as_deref(), stage) {
        context
            .run_agents
            .insert(run.to_owned(), agent_id_for_stage(stage).into());
    }
    let payload_agent = string(p, &["role", "agent"])
        .map(str::to_owned)
        .or_else(|| {
            run.as_ref()
                .and_then(|id| context.run_agents.get(id).cloned())
        });
    let stage_detail = stage.map(|id| format!("Step: {}", stage_label(id)));
    let is_tamma_ai = p.get("source").and_then(Value::as_str) == Some("tamma_ai")
        || string(p, &["definition_id"]).is_some_and(|id| id.starts_with("tamma-ai."));

    let mut out = match ty {
        "ORC.MESSAGE.SUBMITTED" => item(
            event,
            project,
            run,
            None,
            ActivityCategory::Message,
            "You sent a message",
            None,
        ),
        "ORC.MESSAGE.APPENDED" => item(
            event,
            project,
            run,
            Some("orchestrator".into()),
            ActivityCategory::Message,
            "Tamma replied",
            None,
        ),
        "WORKFLOW.RUN.STARTED" => item(
            event,
            project,
            run,
            Some("orchestrator".into()),
            ActivityCategory::Run,
            "Run started",
            None,
        ),
        "WORKFLOW.RUN.WAITING" => item(
            event,
            project,
            run,
            payload_agent,
            ActivityCategory::Run,
            if is_tamma_ai {
                "Tamma AI paused the run"
            } else {
                "Run is waiting"
            },
            stage_detail,
        ),
        "WORKFLOW.RUN.ESCALATED" => item(
            event,
            project,
            run,
            payload_agent,
            ActivityCategory::Run,
            "Run needs you",
            stage_detail,
        ),
        "WORKFLOW.RUN.RESUMED" => item(
            event,
            project,
            run,
            payload_agent.or_else(|| Some("orchestrator".into())),
            ActivityCategory::Run,
            if is_tamma_ai {
                "Tamma AI resumed the run"
            } else {
                "Run resumed"
            },
            stage_detail,
        ),
        "WORKFLOW.RUN.COMPLETED" => item(
            event,
            project,
            run,
            Some("orchestrator".into()),
            ActivityCategory::Run,
            if p.get("dry_run").and_then(Value::as_bool) == Some(true) {
                "Run preview completed"
            } else {
                "Run completed"
            },
            None,
        ),
        "WORKFLOW.RUN.FAILED" => item(
            event,
            project,
            run,
            payload_agent,
            ActivityCategory::Error,
            "Run failed",
            stage_detail,
        ),
        "WORKFLOW.RUN.CANCELLED" => item(
            event,
            project,
            run,
            Some("orchestrator".into()),
            ActivityCategory::Run,
            "Run stopped",
            None,
        ),
        "WORKFLOW.RUN.REJECTED" => item(
            event,
            project,
            run,
            payload_agent,
            ActivityCategory::Run,
            "Run was rejected",
            stage_detail,
        ),
        "WORKFLOW.STAGE.COMPLETED" => {
            let label = stage_label(stage.unwrap_or(""));
            item(
                event,
                project,
                run,
                payload_agent,
                ActivityCategory::Run,
                format!("{label} completed"),
                None,
            )
        }
        "WORKFLOW.STAGE.FAILED" => {
            let label = stage_label(stage.unwrap_or(""));
            item(
                event,
                project,
                run,
                payload_agent,
                ActivityCategory::Error,
                format!("{label} failed"),
                None,
            )
        }
        "SUBTHREAD.SPAWN.RECORDED" => {
            let label = payload_agent.unwrap_or_else(|| "agent".into());
            let title = format!("{} started working", agent_label(&canonical_agent(&label)));
            item(
                event,
                project,
                run,
                Some(label),
                ActivityCategory::Agent,
                title,
                None,
            )
        }
        "SUBTHREAD.STATUS.CHANGED" => {
            if run.is_some() {
                return None;
            }
            let label = payload_agent.unwrap_or_else(|| "agent".into());
            let who = agent_label(&canonical_agent(&label));
            let (category, title) = match p.get("status").and_then(Value::as_str) {
                Some("error") => (
                    ActivityCategory::Error,
                    format!("{who} stopped with an error"),
                ),
                Some("done") => (ActivityCategory::Agent, format!("{who} finished")),
                Some("waiting") => (ActivityCategory::Agent, format!("{who} is waiting")),
                _ => (ActivityCategory::Agent, format!("{who} is working")),
            };
            item(event, project, run, Some(label), category, title, None)
        }
        "WORKFLOW.EFFECT.COMPLETED" => {
            let action = string(p, &["action_key", "actionKey"]).unwrap_or("");
            let title = match action {
                "effect:git.push" => "Changes pushed",
                "effect:forge.pr.create" => "Pull request opened",
                "effect:forge.pr.merge" => "Pull request merged",
                "effect:worktree.create" => "Working copy created",
                "tool:test_run" | "effect:ci.run.trigger" => "Checks ran",
                _ => "Agent action completed",
            };
            item(
                event,
                project,
                run,
                payload_agent,
                ActivityCategory::Change,
                title,
                stage_detail,
            )
        }
        "DECISION.AUDIT.MADE" => {
            let kind = string(p, &["decisionKind"])
                .and_then(|raw| {
                    serde_json::from_value::<DecisionKind>(Value::String(raw.into())).ok()
                })
                .unwrap_or(DecisionKind::ToolApproval);
            let action = safe_action_label(string(p, &["actionLabel"]));
            let level = number(p, &["level"])
                .and_then(|v| u8::try_from(v).ok())
                .unwrap_or(ALWAYS_HUMAN);
            let dial = number(p, &["dial"])
                .and_then(|v| u8::try_from(v).ok())
                .unwrap_or(0);
            let count = number(p, &["count"])
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(1);
            let decider = string(p, &["decider"])
                .and_then(|raw| {
                    serde_json::from_value::<DeciderKind>(Value::String(raw.into())).ok()
                })
                .unwrap_or(DeciderKind::Rules);
            let answered_by = if decider == DeciderKind::User {
                "You"
            } else {
                "Tamma automatically"
            };
            let choice = choice_label(string(p, &["choice"]));
            let reason = decision_reason(string(p, &["reasonCode"]), level, dial, count);
            let outcome = match p.get("outcome").and_then(Value::as_str) {
                Some("escalate") => "Needs you",
                Some("refuse") => "Refused",
                _ => "Proceed",
            };
            let category = if kind == DecisionKind::ToolApproval {
                ActivityCategory::Approval
            } else {
                ActivityCategory::Decision
            };
            let title = if decider == DeciderKind::User {
                format!("You decided: {action}")
            } else {
                format!("Tamma decided: {action}")
            };
            let answer = choice.clone().unwrap_or_else(|| outcome.into());
            let detail = Some(format!("{answered_by} · {answer} · {reason}"));
            let mut decision = item(
                event,
                project,
                run,
                Some("orchestrator".into()),
                category,
                title,
                detail,
            );
            decision.tamma_decided = decider != DeciderKind::User;
            decision.decision = Some(DecisionDetail {
                id: string(p, &["auditId"])
                    .map(str::to_owned)
                    .unwrap_or_else(|| event.event_id.to_string()),
                action,
                action_level: level,
                automation_level: dial,
                choice,
                reason,
                answered_by,
                outcome,
            });
            decision
        }
        "ORC.TOOL.APPROVAL_REQUIRED" | "APPROVAL.REQUEST.CREATED" | "APPROVAL.REQUEST.PENDING" => {
            item(
                event,
                project,
                run,
                Some("orchestrator".into()),
                ActivityCategory::Approval,
                "Approval was requested",
                None,
            )
        }
        "ORC.TOOL.COMPLETED" => item(
            event,
            project,
            run,
            Some("orchestrator".into()),
            ActivityCategory::Change,
            "Tamma completed an action",
            None,
        ),
        "ORC.TOOL.DENIED" => item(
            event,
            project,
            run,
            Some("orchestrator".into()),
            ActivityCategory::Approval,
            "Tamma did not allow an action",
            None,
        ),
        "ORC.TOOL.FAILED" => item(
            event,
            project,
            run,
            Some("orchestrator".into()),
            ActivityCategory::Error,
            "Tamma could not complete an action",
            None,
        ),
        "APPROVAL.RESPOND.COMPLETED"
        | "TASK.GATE.RESOLVED"
        | "THREAD.APPROVAL.RESOLVED"
        | "READING_ROOM.ANSWER.RECORDED" => {
            let choice = choice_label(string(
                p,
                &["choice", "decision", "response", "optionId", "option_id"],
            ));
            let decision_id = string(p, &["approvalId", "approval_id", "task_id", "decisionId"])
                .map(str::to_owned);
            let mut approval = item(
                event,
                project,
                run,
                Some("orchestrator".into()),
                ActivityCategory::Approval,
                "You answered an approval",
                choice
                    .clone()
                    .map(|answer| format!("Your answer: {answer}")),
            );
            approval.decision = decision_id.map(|id| DecisionDetail {
                id,
                action: "Approval".into(),
                action_level: 0,
                automation_level: 0,
                choice,
                reason: "Resolved by you.".into(),
                answered_by: "You",
                outcome: "Answered",
            });
            approval
        }
        "PROVIDER_RUN.TURN.STREAMED" => {
            let nested = p.get("event")?.as_object()?;
            match nested.get("type").and_then(Value::as_str)? {
                "tool_call_started" => {
                    let call = string(nested, &["call_id"])?;
                    let name = string(nested, &["name"])?;
                    tool_kind(name)?;
                    context.tool_names.insert(call.into(), name.into());
                    return None;
                }
                "tool_call_completed" => {
                    let call = string(nested, &["call_id"])?;
                    let name = context.tool_names.get(call)?.clone();
                    let (success, failure) = tool_kind(&name)?;
                    let failed = nested.get("is_error").and_then(Value::as_bool) == Some(true);
                    item(
                        event,
                        project,
                        run,
                        payload_agent,
                        if failed {
                            ActivityCategory::Error
                        } else {
                            ActivityCategory::Change
                        },
                        if failed { failure } else { success },
                        None,
                    )
                }
                "approval_requested" => item(
                    event,
                    project,
                    run,
                    payload_agent,
                    ActivityCategory::Approval,
                    "Approval was requested",
                    None,
                ),
                _ => return None,
            }
        }
        "WORKSPACE.DIFF.CAPTURED" | "CHECKPOINT.CAPTURE.SUCCEEDED" => {
            let checkpoint = string(p, &["checkpoint_id", "checkpointId"])?.to_owned();
            let mut change = item(
                event,
                project,
                run,
                payload_agent,
                ActivityCategory::Change,
                "Changes saved",
                Some("Open the saved diff to review this turn.".into()),
            );
            change.link = Some(ActivityLink {
                kind: "diff",
                run_id: change.run_id.clone(),
                checkpoint_id: Some(checkpoint),
                decision_id: None,
                url: None,
                repo: None,
                number: None,
            });
            change
        }
        "PR.LINK.CHANGED" => {
            let number = number(p, &["number", "pr_number"]);
            let repo = string(p, &["repo"]).map(str::to_owned);
            let detail = match (number, repo.as_deref()) {
                (Some(number), Some(repo)) => Some(format!("Pull request #{number} · {repo}")),
                (Some(number), None) => Some(format!("Pull request #{number}")),
                _ => repo.clone(),
            };
            let mut pr = item(
                event,
                project,
                run,
                payload_agent.or_else(|| Some("forge".into())),
                ActivityCategory::Change,
                "Pull request linked",
                detail,
            );
            pr.link = Some(ActivityLink {
                kind: "pr",
                run_id: pr.run_id.clone(),
                checkpoint_id: None,
                decision_id: None,
                url: string(p, &["url"]).map(str::to_owned),
                repo,
                number,
            });
            pr
        }
        "PR.MERGE.SETTLED" => {
            let merged = p.get("merged").and_then(Value::as_bool) == Some(true);
            let number = number(p, &["number", "pr_number"]);
            let repo = string(p, &["repo"]).map(str::to_owned);
            let mut pr = item(
                event,
                project,
                run,
                payload_agent.or_else(|| Some("forge".into())),
                if merged {
                    ActivityCategory::Change
                } else {
                    ActivityCategory::Error
                },
                if merged {
                    "Pull request merged"
                } else {
                    "Pull request merge was not completed"
                },
                number.map(|number| format!("Pull request #{number}")),
            );
            pr.link = Some(ActivityLink {
                kind: "pr",
                run_id: pr.run_id.clone(),
                checkpoint_id: None,
                decision_id: None,
                url: string(p, &["url"]).map(str::to_owned),
                repo,
                number,
            });
            pr
        }
        "BRANCH_STACK.MERGE.PROGRESSED" => {
            let merged = p.get("merge_state").and_then(Value::as_str) == Some("merged");
            item(
                event,
                project,
                run,
                payload_agent.or_else(|| Some("forge".into())),
                if merged {
                    ActivityCategory::Change
                } else {
                    ActivityCategory::Run
                },
                if merged {
                    "Pull request merged"
                } else {
                    "Branch stack merge progressed"
                },
                number(p, &["pr_number"]).map(|number| format!("Pull request #{number}")),
            )
        }
        "PROVIDER.FAILOVER.SWITCHED" | "PROVIDER.SWITCHBACK.COMPLETED" => {
            let from = string(p, &["from", "switchedFrom"]);
            let to = string(p, &["to", "accountId"]);
            item(
                event,
                project,
                run,
                Some("orchestrator".into()),
                ActivityCategory::Account,
                "Tamma switched accounts",
                match (from, to) {
                    (Some(from), Some(to)) => Some(format!("From {from} to {to}")),
                    (None, Some(to)) => Some(format!("Now using {to}")),
                    _ => None,
                },
            )
        }
        "PROVIDER.QUOTA.RECOVERED" => {
            let to = string(p, &["accountId"])?;
            let from = string(p, &["switchedFrom"])?;
            item(
                event,
                project,
                run,
                Some("orchestrator".into()),
                ActivityCategory::Account,
                "Tamma switched back to an account",
                Some(format!("From {from} to {to}")),
            )
        }
        "COST.TURN.RECORDED" => {
            let record = serde_json::from_value::<TurnUsageRecord>(event.payload.clone()).ok()?;
            let tokens = [
                record.tokens.input.get(),
                record.tokens.output.get(),
                record.tokens.cache_read.get(),
                record.tokens.cache_write.get(),
                record.tokens.reasoning.get(),
            ]
            .into_iter()
            .flatten()
            .fold(0u64, u64::saturating_add);
            let mut detail = format!("{tokens} reported tokens");
            if let Some(cost) = record.equivalent_cost_usd.as_deref() {
                detail.push_str(&format!(" · about ${cost} at API prices"));
            } else {
                detail.push_str(" · cost not reported");
            }
            item(
                event,
                project,
                run,
                Some(record.role),
                ActivityCategory::Usage,
                "Turn usage",
                Some(detail),
            )
        }
        "WORKFLOW.COMPLETION.CHECKED" => {
            let done = p.get("verdict").and_then(Value::as_str) == Some("all_done");
            let checks = p
                .get("checks")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let mut completion = item(
                event,
                project,
                run,
                Some("orchestrator".into()),
                ActivityCategory::Completion,
                if done {
                    "Done — everything you asked for is finished"
                } else {
                    "Completion checked — some work remains"
                },
                Some(format!("{checks} completion checks recorded")),
            );
            completion.done_stamp = done;
            completion.tamma_decided = true;
            completion
        }
        _ => return None,
    };

    if out.link.is_none()
        && matches!(
            out.category,
            ActivityCategory::Run | ActivityCategory::Error
        )
    {
        out.link = run_link(&out.run_id);
    }
    Some(out)
}

fn refresh(store: &Store, cache: &mut ActivityCache) -> Result<(), RpcError> {
    let head = store.head().map_err(internal)?;
    if cache.last > head {
        *cache = ActivityCache::default();
    }
    if cache.last == head {
        return Ok(());
    }
    let types: Vec<EventType> = ACTIVITY_TYPES
        .iter()
        .filter_map(|raw| EventType::parse(raw).ok())
        .collect();
    loop {
        let mut query = EventQuery::after(cache.last);
        query.filter = EventFilter {
            types: types.clone(),
            tags: Vec::new(),
        };
        let page = store.read_page(&query).map_err(internal)?;
        for event in &page.events {
            if let Some(item) = project_event(&mut cache.context, event) {
                cache.items.push(item);
            }
        }
        let next = page.next_after_seq.max(cache.last);
        cache.last = next;
        if !page.has_more || next >= head || page.events.is_empty() && next >= page.head {
            break;
        }
    }
    cache.last = head;
    Ok(())
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FilterKind {
    #[default]
    All,
    Decisions,
    Approvals,
    Changes,
    Errors,
}

#[derive(Debug, Deserialize)]
struct Filters {
    project_id: String,
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    kind: FilterKind,
    #[serde(default)]
    only_tamma: bool,
}

#[derive(Debug, Deserialize)]
struct ListParams {
    #[serde(flatten)]
    filters: Filters,
    #[serde(default)]
    before_seq: Option<Seq>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct UpdatesParams {
    #[serde(flatten)]
    filters: Filters,
    #[serde(default)]
    after_seq: Seq,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct ReplayParams {
    project_id: String,
    run_id: String,
    #[serde(default)]
    through_seq: Option<Seq>,
}

#[derive(Debug, Deserialize)]
struct ReplayStateParams {
    run_id: String,
    seq: Seq,
}

fn matches(item: &ActivityItem, filters: &Filters) -> bool {
    if item.project_id != filters.project_id
        || filters
            .run_id
            .as_ref()
            .is_some_and(|id| item.run_id.as_ref() != Some(id))
        || filters
            .agent
            .as_ref()
            .is_some_and(|id| item.agent_id.as_ref() != Some(id))
        || filters.only_tamma && !item.tamma_decided
    {
        return false;
    }
    match filters.kind {
        FilterKind::All => true,
        FilterKind::Decisions => matches!(
            item.category,
            ActivityCategory::Decision | ActivityCategory::Completion
        ),
        FilterKind::Approvals => item.category == ActivityCategory::Approval,
        FilterKind::Changes => item.category == ActivityCategory::Change,
        FilterKind::Errors => item.category == ActivityCategory::Error,
    }
}

fn facets(cache: &ActivityCache, project_id: &str) -> Value {
    let mut runs = BTreeMap::<String, String>::new();
    let mut agents = BTreeMap::<String, String>::new();
    for item in cache
        .items
        .iter()
        .filter(|item| item.project_id == project_id)
    {
        if let Some(run) = &item.run_id {
            runs.entry(run.clone())
                .or_insert_with(|| format!("Run {run}"));
        }
        if let (Some(id), Some(label)) = (&item.agent_id, &item.agent_label) {
            agents.insert(id.clone(), label.clone());
        }
    }
    let rows = |map: BTreeMap<String, String>| {
        map.into_iter()
            .map(|(id, label)| json!({"id": id, "label": label}))
            .collect::<Vec<_>>()
    };
    json!({"runs": rows(runs), "agents": rows(agents)})
}

fn list(cache: &ActivityCache, p: ListParams) -> Value {
    let limit = p.limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
    let mut matching = cache
        .items
        .iter()
        .rev()
        .filter(|item| matches(item, &p.filters))
        .filter(|item| p.before_seq.is_none_or(|before| item.seq < before))
        .take(limit + 1)
        .cloned()
        .collect::<Vec<_>>();
    let has_more = matching.len() > limit;
    matching.truncate(limit);
    let next_before_seq = has_more
        .then(|| matching.last().map(|item| item.seq))
        .flatten();
    json!({
        "items": matching,
        "has_more": has_more,
        "next_before_seq": next_before_seq,
        "head": cache.last,
        "facets": facets(cache, &p.filters.project_id),
    })
}

fn updates(cache: &ActivityCache, p: UpdatesParams) -> Value {
    let limit = p.limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
    let mut matching = cache
        .items
        .iter()
        .filter(|item| item.seq > p.after_seq && matches(item, &p.filters))
        .take(limit + 1)
        .cloned()
        .collect::<Vec<_>>();
    let has_more = matching.len() > limit;
    matching.truncate(limit);
    let next_after_seq = if has_more {
        matching.last().map_or(p.after_seq, |item| item.seq)
    } else {
        cache.last.max(p.after_seq)
    };
    json!({
        "items": matching,
        "has_more": has_more,
        "next_after_seq": next_after_seq,
        "head": cache.last,
        "facets": facets(cache, &p.filters.project_id),
    })
}

fn replay(cache: &ActivityCache, p: ReplayParams) -> Value {
    let filters = Filters {
        project_id: p.project_id,
        run_id: Some(p.run_id),
        agent: None,
        kind: FilterKind::All,
        only_tamma: false,
    };
    let steps = cache
        .items
        .iter()
        .filter(|item| p.through_seq.is_none_or(|through| item.seq <= through))
        .filter(|item| matches(item, &filters))
        .take(MAX_REPLAY_STEPS + 1)
        .cloned()
        .collect::<Vec<_>>();
    let truncated = steps.len() > MAX_REPLAY_STEPS;
    json!({
        "steps": steps.into_iter().take(MAX_REPLAY_STEPS).collect::<Vec<_>>(),
        "truncated": truncated,
    })
}

fn replay_state(store: &Store, p: ReplayStateParams) -> Result<Value, RpcError> {
    let (snapshot, digest) = store.state_at(p.seq).map_err(internal)?;
    let run = snapshot
        .tables
        .iter()
        .find(|table| table.name == "workflows")
        .and_then(|table| table.rows.iter().find(|row| row.id == p.run_id))
        .map(|row| {
            let state = row.state.as_object();
            let stage = state.and_then(|state| string(state, &["stage_id"]));
            let status = match row.status.as_str() {
                "running" => "Running",
                "waiting" => "Waiting",
                "escalated" => "Needs you",
                "completed" => "Completed",
                "dry_run_completed" => "Preview completed",
                "failed" => "Failed",
                "cancelled" => "Stopped",
                "rejected" => "Rejected",
                _ => "State recorded",
            };
            json!({
                "id": row.id,
                "status": status,
                "stage": stage.map(stage_label),
            })
        });
    Ok(json!({"seq": snapshot.head, "state_digest": digest, "run": run}))
}

fn call(store: &Store, method: &str, raw: Option<Value>) -> Result<Value, RpcError> {
    if method == "activity.replay_state" {
        return replay_state(store, params(raw)?);
    }
    let key = format!("{}|{}", store.store_id(), store.db_path().display());
    let mut all = caches();
    let cache = all.entry(key).or_default();
    refresh(store, cache)?;
    match method {
        "activity.list" => Ok(list(cache, params(raw)?)),
        "activity.updates" => Ok(updates(cache, params(raw)?)),
        "activity.replay" => Ok(replay(cache, params(raw)?)),
        other => Err(RpcError::new(
            ErrorCode::MethodNotFound,
            format!("unknown method `{other}`"),
        )),
    }
}

pub(crate) async fn dispatch(
    state: &Arc<super::router::ServerState>,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let store = state.store.clone();
    let method = method.to_owned();
    tokio::task::spawn_blocking(move || call(&store, &method, raw))
        .await
        .map_err(|_| RpcError::new(ErrorCode::Internal, "activity read task failed"))?
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use tamma_core::{EventType, NewEvent};
    use tamma_providers::pricing::Pricing;
    use tamma_providers::turn_usage::{
        price_turn, ModelSource, TokenCount, TurnFacts, TurnTokens, UsageSource,
    };
    use tamma_store::{AppendRequest, StoreConfig};

    fn stored(ty: &str, payload: Value) -> StoredEvent {
        StoredEvent {
            seq: Seq::new(1).unwrap(),
            event_id: uuid::Uuid::now_v7(),
            event_type: EventType::parse(ty).unwrap(),
            schema_version: 1,
            recorded_at: "2026-01-01T00:00:00Z".into(),
            correlation_id: uuid::Uuid::now_v7(),
            causation_id: None,
            command_id: None,
            payload,
            tags: Vec::new(),
        }
    }

    fn payload(extra: Value) -> Value {
        let mut base = json!({"project_id": "p1", "workflow_id": "r1"});
        if let (Some(base), Value::Object(extra)) = (base.as_object_mut(), extra) {
            base.extend(extra);
        }
        base
    }

    fn case(ty: &str, extra: Value) -> StoredEvent {
        stored(ty, payload(extra))
    }

    fn usage() -> Value {
        json!(price_turn(
            &Pricing::shipped(),
            TurnFacts {
                turn_id: "t1".into(),
                at_ms: 1_767_225_600_000,
                project_id: Some("p1".into()),
                run_id: Some("r1".into()),
                role: "implementer".into(),
                agent_id: "a1".into(),
                account_id: "work".into(),
                provider: "test".into(),
                billing: "api".into(),
                model: "claude-sonnet-4-5".into(),
                model_source: ModelSource::Reported,
                tokens: TurnTokens {
                    input: TokenCount::reported(100),
                    output: TokenCount::reported(20),
                    cache_read: TokenCount::reported(0),
                    cache_write: TokenCount::reported(0),
                    reasoning: TokenCount::NOT_REPORTED,
                },
                usage_source: UsageSource::Turn,
                duration_ms: Some(10),
                provider_reported_cost_micros: None,
                single_request: true,
            },
        ))
    }

    fn fixture() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_at(
            &dir.path().join("activity.db"),
            &dir.path().join("blobs"),
            StoreConfig::default(),
        )
        .unwrap();
        (dir, store)
    }

    fn append(store: &Store, events: Vec<StoredEvent>) {
        store
            .append(AppendRequest::events(
                events
                    .into_iter()
                    .map(|event| NewEvent::new(event.event_type, event.payload))
                    .collect(),
            ))
            .unwrap();
    }

    #[test]
    fn every_supported_event_kind_maps_to_plain_text() {
        let mut context = ProjectionContext::default();
        let mut cases = vec![
            case("ORC.MESSAGE.SUBMITTED", json!({"text": "private body"})),
            case("ORC.MESSAGE.APPENDED", json!({"text": "private reply"})),
            case("WORKFLOW.RUN.STARTED", json!({})),
            case("WORKFLOW.RUN.WAITING", json!({"stage_id": "plan"})),
            case(
                "WORKFLOW.RUN.WAITING",
                json!({"stage_id": "plan", "source": "tamma_ai"}),
            ),
            case("WORKFLOW.RUN.ESCALATED", json!({"stage_id": "review"})),
            case("WORKFLOW.RUN.RESUMED", json!({"stage_id": "plan"})),
            case("WORKFLOW.RUN.COMPLETED", json!({})),
            case("WORKFLOW.RUN.FAILED", json!({"message": "private failure"})),
            case(
                "WORKFLOW.RUN.CANCELLED",
                json!({"reason": "private reason"}),
            ),
            case("WORKFLOW.RUN.REJECTED", json!({})),
            case("WORKFLOW.STAGE.COMPLETED", json!({"stage_id": "implement"})),
            case("WORKFLOW.STAGE.FAILED", json!({"stage_id": "implement"})),
            case(
                "WORKFLOW.EFFECT.COMPLETED",
                json!({"action_key": "effect:git.push"}),
            ),
            case("SUBTHREAD.SPAWN.RECORDED", json!({"agent": "implementer"})),
            stored(
                "SUBTHREAD.STATUS.CHANGED",
                json!({"projectId": "p1", "agent": "implementer", "status": "error"}),
            ),
            case(
                "DECISION.AUDIT.MADE",
                json!({
                    "auditId": "a1", "decisionKind": "tool_approval",
                    "actionLabel": "Edit project file", "level": 75, "dial": 80,
                    "outcome": "proceed", "choice": "allow_once", "decider": "fast_decisions",
                    "reasonCode": "fast_decisions_chosen", "reason": "untrusted free text"
                }),
            ),
            case("ORC.TOOL.COMPLETED", json!({})),
            case("ORC.TOOL.APPROVAL_REQUIRED", json!({})),
            case("ORC.TOOL.DENIED", json!({})),
            case("ORC.TOOL.FAILED", json!({})),
            case("APPROVAL.REQUEST.CREATED", json!({})),
            case("APPROVAL.REQUEST.PENDING", json!({})),
            case(
                "APPROVAL.RESPOND.COMPLETED",
                json!({"decision": "approved"}),
            ),
            case(
                "TASK.GATE.RESOLVED",
                json!({"response": "accept", "task_id": "task1"}),
            ),
            case(
                "THREAD.APPROVAL.RESOLVED",
                json!({"decision": "approved", "approvalId": "a1"}),
            ),
            case(
                "READING_ROOM.ANSWER.RECORDED",
                json!({"optionId": "accept", "decisionId": "d1"}),
            ),
            case(
                "PROVIDER_RUN.TURN.STREAMED",
                json!({"event": {"type": "tool_call_started", "call_id": "call1", "name": "Edit", "input": {"secret": "not copied"}}}),
            ),
            case(
                "PROVIDER_RUN.TURN.STREAMED",
                json!({"event": {"type": "tool_call_completed", "call_id": "call1", "is_error": false, "output": {"bytes": 100}}}),
            ),
            case(
                "PROVIDER_RUN.TURN.STREAMED",
                json!({"event": {"type": "approval_requested", "input": {"bytes": 100}}}),
            ),
            case("WORKSPACE.DIFF.CAPTURED", json!({"checkpoint_id": "cp1"})),
            case(
                "CHECKPOINT.CAPTURE.SUCCEEDED",
                json!({"checkpoint_id": "cp1"}),
            ),
            case("PR.LINK.CHANGED", json!({"number": 7, "repo": "acme/app"})),
            case(
                "PR.MERGE.SETTLED",
                json!({"number": 7, "repo": "acme/app", "merged": true}),
            ),
            case(
                "BRANCH_STACK.MERGE.PROGRESSED",
                json!({"pr_number": 7, "merge_state": "merged"}),
            ),
            case(
                "PROVIDER.FAILOVER.SWITCHED",
                json!({"from": "one", "to": "two"}),
            ),
            case(
                "PROVIDER.SWITCHBACK.COMPLETED",
                json!({"from": "two", "to": "one"}),
            ),
            case(
                "PROVIDER.QUOTA.RECOVERED",
                json!({"switchedFrom": "two", "accountId": "one"}),
            ),
            case("COST.TURN.RECORDED", usage()),
            case(
                "WORKFLOW.COMPLETION.CHECKED",
                json!({"verdict": "all_done", "checks": [{"id": "tests", "ok": true}], "summary": "private summary"}),
            ),
        ];
        let seen = cases
            .iter()
            .map(|event| event.event_type.as_str().to_owned())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            seen,
            ACTIVITY_TYPES.iter().map(|ty| (*ty).to_owned()).collect()
        );

        for event in &mut cases {
            let projected = project_event(&mut context, event);
            if event.event_type.as_str() == "PROVIDER_RUN.TURN.STREAMED"
                && event.payload["event"]["type"] == "tool_call_started"
            {
                assert!(
                    projected.is_none(),
                    "tool starts are context, not timeline rows"
                );
                continue;
            }
            let projected =
                projected.unwrap_or_else(|| panic!("{} was not projected", event.event_type));
            assert!(!projected.title.trim().is_empty());
            let shown = json!({
                "title": projected.title,
                "detail": projected.detail,
                "agent": projected.agent_label,
                "decision": projected.decision,
            })
            .to_string()
            .to_ascii_lowercase();
            for banned in [
                "workflow.",
                "orc.",
                "decision.audit",
                "provider_run",
                "tammad",
                "daemon",
                "orchestrat",
                "brain",
                "private body",
                "private reply",
                "private failure",
                "private reason",
                "untrusted free text",
                "private summary",
                "not copied",
            ] {
                assert!(
                    !shown.contains(banned),
                    "{} leaked {banned:?}: {shown}",
                    event.event_type
                );
            }
        }
    }

    #[test]
    fn filters_paging_live_updates_and_replay_use_committed_history() {
        let (_dir, store) = fixture();
        append(
            &store,
            vec![
                case("WORKFLOW.RUN.STARTED", json!({"status": "running"})),
                case(
                    "WORKFLOW.STAGE.COMPLETED",
                    json!({"status": "running", "stage_id": "implement"}),
                ),
                case(
                    "DECISION.AUDIT.MADE",
                    json!({"auditId": "auto", "decisionKind": "plan_acceptance", "actionLabel": "Accept plan", "level": 75, "dial": 80, "outcome": "proceed", "choice": "accept", "decider": "rules", "reasonCode": "within_dial"}),
                ),
                case(
                    "DECISION.AUDIT.MADE",
                    json!({"auditId": "human", "decisionKind": "tool_approval", "actionLabel": "Run a command", "level": 85, "dial": 80, "outcome": "proceed", "choice": "allow_once", "decider": "user", "reasonCode": "human_resolved"}),
                ),
                case(
                    "CHECKPOINT.CAPTURE.SUCCEEDED",
                    json!({"checkpoint_id": "cp1"}),
                ),
                case(
                    "WORKFLOW.RUN.FAILED",
                    json!({"status": "failed", "stage_id": "implement"}),
                ),
                stored(
                    "WORKFLOW.RUN.STARTED",
                    json!({"project_id": "p2", "workflow_id": "r2", "status": "running"}),
                ),
            ],
        );
        let base = |extra: Value| {
            let mut base = json!({"project_id": "p1", "limit": 2});
            base.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            base
        };
        let first = call(&store, "activity.list", Some(base(json!({})))).unwrap();
        assert_eq!(first["items"].as_array().unwrap().len(), 2);
        assert_eq!(first["items"][0]["seq"], "6");
        assert_eq!(first["items"][1]["seq"], "5");
        assert_eq!(first["has_more"], true);
        let second = call(
            &store,
            "activity.list",
            Some(base(
                json!({"before_seq": first["next_before_seq"].clone()}),
            )),
        )
        .unwrap();
        assert_eq!(second["items"][0]["seq"], "4");
        assert_eq!(second["items"][1]["seq"], "3");
        let third = call(
            &store,
            "activity.list",
            Some(base(
                json!({"before_seq": second["next_before_seq"].clone()}),
            )),
        )
        .unwrap();
        assert_eq!(third["items"][0]["seq"], "2");
        assert_eq!(third["items"][1]["seq"], "1");
        assert_eq!(third["has_more"], false);

        for (kind, seq) in [
            ("decisions", "3"),
            ("approvals", "4"),
            ("changes", "5"),
            ("errors", "6"),
        ] {
            let page = call(
                &store,
                "activity.list",
                Some(base(json!({"kind": kind, "limit": 20}))),
            )
            .unwrap();
            let items = page["items"].as_array().unwrap();
            assert!(
                items.iter().any(|item| item["seq"] == seq),
                "{kind}: {items:?}"
            );
        }
        let automatic = call(
            &store,
            "activity.list",
            Some(base(json!({"only_tamma": true, "limit": 20}))),
        )
        .unwrap();
        assert_eq!(automatic["items"].as_array().unwrap().len(), 1);
        assert_eq!(automatic["items"][0]["decision"]["id"], "auto");
        let agent = call(
            &store,
            "activity.list",
            Some(base(json!({"agent": "implementer", "limit": 20}))),
        )
        .unwrap();
        assert!(agent["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["agent_id"] == "implementer"));
        let other = call(
            &store,
            "activity.list",
            Some(json!({"project_id": "p2", "limit": 20})),
        )
        .unwrap();
        assert_eq!(other["items"].as_array().unwrap().len(), 1);

        let replay = call(
            &store,
            "activity.replay",
            Some(json!({"project_id": "p1", "run_id": "r1"})),
        )
        .unwrap();
        assert_eq!(replay["steps"].as_array().unwrap().len(), 6);
        assert_eq!(replay["steps"][0]["seq"], "1");
        assert_eq!(replay["steps"][5]["seq"], "6");
        let state = call(
            &store,
            "activity.replay_state",
            Some(json!({"run_id": "r1", "seq": "2"})),
        )
        .unwrap();
        assert_eq!(state["run"]["status"], "Running");
        assert_eq!(state["run"]["stage"], "Implementation");
        assert_eq!(
            state["state_digest"],
            call(
                &store,
                "activity.replay_state",
                Some(json!({"run_id": "r1", "seq": "2"}))
            )
            .unwrap()["state_digest"]
        );

        append(
            &store,
            vec![case(
                "ORC.MESSAGE.APPENDED",
                json!({"text": "not rendered"}),
            )],
        );
        let live = call(
            &store,
            "activity.updates",
            Some(json!({"project_id": "p1", "after_seq": first["head"].clone()})),
        )
        .unwrap();
        assert_eq!(live["items"].as_array().unwrap().len(), 1);
        assert_eq!(live["items"][0]["title"], "Tamma replied");
        assert_eq!(live["has_more"], false);
        let quiet = call(
            &store,
            "activity.updates",
            Some(json!({"project_id": "p1", "after_seq": live["next_after_seq"].clone()})),
        )
        .unwrap();
        assert!(quiet["items"].as_array().unwrap().is_empty());
    }

    #[test]
    fn completion_appears_when_available_and_fake_secret_fields_are_never_rendered() {
        let (_dir, store) = fixture();
        const MARKER: &str = "sk_test_FAKE_ACTIVITY_MARKER_NEVER_RENDER";
        append(
            &store,
            vec![case(
                "ORC.MESSAGE.SUBMITTED",
                json!({"text": MARKER, "secret_value": MARKER, "nested": {"credential": MARKER}}),
            )],
        );
        let before = call(&store, "activity.list", Some(json!({"project_id": "p1"}))).unwrap();
        assert!(!before.to_string().contains(MARKER));
        assert!(!before.to_string().contains("done_stamp\":true"));
        let head = before["head"].clone();

        append(
            &store,
            vec![case(
                "WORKFLOW.COMPLETION.CHECKED",
                json!({"verdict": "all_done", "checks": [], "summary": MARKER, "unexpected_secret": MARKER}),
            )],
        );
        let after = call(
            &store,
            "activity.updates",
            Some(json!({"project_id": "p1", "after_seq": head})),
        )
        .unwrap();
        assert_eq!(after["items"][0]["done_stamp"], true);
        assert_eq!(
            after["items"][0]["title"],
            "Done — everything you asked for is finished"
        );
        assert!(!after.to_string().contains(MARKER));
    }
}
