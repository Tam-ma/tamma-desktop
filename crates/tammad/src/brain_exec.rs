//! The daemon's production [`ExactCallExecutor`] for Tamma AI remote steps.
//!
//! * `provider_turn` — one fenced turn through the [`ProviderHub`] (routing, failover, budget
//!   admission). The Brain's `allowed_tools` / `max_turns` travel as hard restrictions: the
//!   hub routes only to accounts whose driver genuinely enforces them and otherwise fails
//!   closed (`provider_turn.restrictions_unenforced`). The turn is marked `ephemeral`, so
//!   the compiled brief and the model output are kept out of the hub's persisted lineage;
//!   only a SHA-256 digest of the output goes into the receipt. The hub's account list is also the `orc/decide` provider offer.
//! * `verify_gate` — a fixed table of check ids → argv (never a server-supplied command), run
//!   in the first configured workspace root with a timeout; output is discarded.
//! * `git_action` — read-only keys (`status`, `diff_stat`) run locally; every mutating key
//!   is refused (fail closed) because it needs a human approval this path cannot collect.
//! * `mcp_tool` — refused unless the exact `server`/`tool` pair is approved (none by
//!   default): the gate fails closed.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use tamma_brain_client::protocol::{
    DocumentKind, ExactCall, ModelOffer, ModelTier, ProviderOffer, Role,
};
use tamma_brain_client::{Artifact, CallOutcome, CallStatus, ExactCallExecutor, StepContext};
use tamma_providers::driver::{valid_tool_name, MAX_ALLOWED_TOOLS};
use tamma_providers::hub::{TurnSpec, RESTRICTIONS_UNENFORCED};
use tamma_providers::ProviderHub;
use zeroize::Zeroizing;

/// Upper bound for one verification command.
const CHECK_TIMEOUT: Duration = Duration::from_secs(15 * 60);

pub(crate) struct DaemonExecutor {
    hub: Option<Arc<ProviderHub>>,
    workspace_root: Option<PathBuf>,
    approved_mcp: Vec<(String, String)>,
}

impl std::fmt::Debug for DaemonExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonExecutor")
            .field("hub", &self.hub.is_some())
            .field("workspace_root", &self.workspace_root)
            .finish_non_exhaustive()
    }
}

impl DaemonExecutor {
    pub(crate) fn new(hub: Option<Arc<ProviderHub>>, workspace_root: Option<PathBuf>) -> Self {
        DaemonExecutor {
            hub,
            workspace_root,
            approved_mcp: Vec::new(),
        }
    }

    fn provider_turn(
        &self,
        ctx: &StepContext<'_>,
        role: Role,
        allowed_tools: &[String],
        max_turns: u16,
    ) -> CallOutcome {
        let Some(hub) = &self.hub else {
            return CallOutcome::blocked("provider_turn.no_provider_hub");
        };
        let d = ctx.directive;
        let mut input = Zeroizing::new(String::with_capacity(d.compiled_brief.len() + 256));
        input.push_str(&d.compiled_brief);
        if !d.acceptance_checks.is_empty() {
            input.push_str("\n\nAcceptance checks:\n");
            for c in &d.acceptance_checks {
                input.push_str("- ");
                input.push_str(c);
                input.push('\n');
            }
        }
        let mut workflow_id = format!("brain-{}", ctx.run_id);
        workflow_id.truncate(128);
        let spec = TurnSpec {
            required_session: None,
            approval_policy: Default::default(),
            cwd: self.workspace_root.clone(),
            workflow_id,
            input: input.to_string(),
            project_id: None,
            role: Some(role.as_str().to_owned()),
            task_type: None,
            phase: Some(d.stage_id.clone()),
            // A neutral label: the hub would otherwise derive one from the brief.
            task: Some(format!("tamma-ai {} step {}", role.as_str(), d.step_seq)),
            estimated_input_tokens: None,
            max_output_tokens: None,
            checkpoint_id: None,
            review_authors: Vec::new(),
            ephemeral: true,
            mcp_servers: Vec::new(),
            allowed_tools: Some(allowed_tools.to_vec()),
            max_turns: Some(max_turns),
        };
        drop(input);
        let result = hub.run_turn(spec);
        match result {
            Ok(v) => match v.get("status").and_then(Value::as_str) {
                Some("completed") => {
                    let output = Zeroizing::new(
                        v.get("output")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .as_bytes()
                            .to_vec(),
                    );
                    let provider = v
                        .pointer("/selected/instance_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    CallOutcome {
                        artifacts: vec![Artifact {
                            kind: document_kind(role),
                            bytes: output,
                            summary: format!("{} turn output", role.as_str()),
                        }],
                        provider,
                        ..Default::default()
                    }
                }
                Some("failed") => CallOutcome::failed("provider_turn.failed"),
                _ => CallOutcome::blocked("provider_turn.no_route"),
            },
            Err(e) => match e
                .data
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(Value::as_str)
            {
                Some(RESTRICTIONS_UNENFORCED) => CallOutcome::blocked(RESTRICTIONS_UNENFORCED),
                Some(
                    r @ ("provider_turn.invalid_turn_budget"
                    | "provider_turn.invalid_tool_allowlist"),
                ) => CallOutcome::blocked(r),
                // No chain matches this role: nothing can serve the turn locally.
                _ if e.code == tamma_core::ErrorCode::NotFound => {
                    CallOutcome::blocked("provider_turn.no_route")
                }
                _ => CallOutcome::failed(format!("provider_turn.{}", e.code.code())),
            },
        }
    }

    fn verify_gate(&self, ctx: &StepContext<'_>, checks: &[String]) -> CallOutcome {
        let Some(root) = &self.workspace_root else {
            return CallOutcome::blocked("verify_gate.no_workspace");
        };
        let mut tests: Option<bool> = None;
        let mut lint: Option<bool> = None;
        let mut report = String::new();
        for check in checks.iter().take(16) {
            let Some((family, argv)) = check_command(root, check) else {
                return CallOutcome::blocked("verify_gate.unknown_check");
            };
            let passed = run_bounded(root, &argv, ctx).unwrap_or(false);
            if ctx.cancel.is_cancelled() {
                return CallOutcome::failed("verify_gate.cancelled");
            }
            let slot = if family == "lint" {
                &mut lint
            } else {
                &mut tests
            };
            *slot = Some(slot.unwrap_or(true) && passed);
            report.push_str(&format!(
                "{}: {}\n",
                sanitize_id(check),
                if passed { "pass" } else { "fail" }
            ));
        }
        let ok = tests.unwrap_or(true) && lint.unwrap_or(true);
        CallOutcome {
            status: if ok {
                CallStatus::Succeeded
            } else {
                CallStatus::NeedsRevision
            },
            artifacts: vec![Artifact {
                kind: DocumentKind::TestReport,
                bytes: Zeroizing::new(report.into_bytes()),
                summary: "verification gate results".into(),
            }],
            tests_passed: tests,
            lint_passed: lint,
            ..Default::default()
        }
    }

    fn git_action(&self, ctx: &StepContext<'_>, key: &str) -> CallOutcome {
        let argv: &[&str] = match key {
            "status" => &["git", "status", "--porcelain"],
            "diff_stat" => &["git", "diff", "--stat"],
            _ => return CallOutcome::blocked("git_action.requires_approval"),
        };
        let Some(root) = &self.workspace_root else {
            return CallOutcome::blocked("git_action.no_workspace");
        };
        let argv: Vec<String> = argv.iter().map(|s| (*s).to_owned()).collect();
        match run_bounded(root, &argv, ctx) {
            Some(true) => CallOutcome::default(),
            _ => CallOutcome::failed("git_action.failed"),
        }
    }
}

impl ExactCallExecutor for DaemonExecutor {
    fn provider_offers(&self) -> Vec<ProviderOffer> {
        let Some(hub) = &self.hub else {
            return Vec::new();
        };
        let listed = hub.list(false);
        listed
            .get("accounts")
            .and_then(Value::as_array)
            .map(|accounts| {
                accounts
                    .iter()
                    .filter(|a| a.get("enabled").and_then(Value::as_bool).unwrap_or(false))
                    .filter_map(|a| {
                        let provider = a.get("instance_id")?.as_str()?.to_owned();
                        let healthy = !matches!(
                            a.get("status").and_then(Value::as_str),
                            Some("exhausted" | "cooldown")
                        );
                        let models = a
                            .get("models")
                            .and_then(Value::as_array)
                            .map(|ms| {
                                ms.iter()
                                    .filter_map(|m| {
                                        m.as_str()
                                            .or_else(|| m.get("model_id").and_then(Value::as_str))
                                            .or_else(|| m.get("id").and_then(Value::as_str))
                                    })
                                    .take(32)
                                    .map(|id| ModelOffer {
                                        model_id: id.to_owned(),
                                        tier: ModelTier::Balanced,
                                        cost_weight: None,
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        Some(ProviderOffer {
                            provider,
                            healthy,
                            models,
                        })
                    })
                    .take(16)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn execute(&self, ctx: &StepContext<'_>, call: &ExactCall) -> CallOutcome {
        if ctx.cancel.is_cancelled() {
            return CallOutcome::failed("cancelled");
        }
        match call {
            ExactCall::ProviderTurn {
                role,
                allowed_tools,
                max_turns,
                ..
            } => match turn_restriction_gap(allowed_tools, *max_turns) {
                Some(reason) => CallOutcome::blocked(reason),
                None => self.provider_turn(ctx, *role, allowed_tools, *max_turns),
            },
            ExactCall::VerifyGate {
                required_checks, ..
            } => self.verify_gate(ctx, required_checks),
            ExactCall::GitAction { action_key } => self.git_action(ctx, action_key),
            ExactCall::McpTool { server, tool, .. } => {
                if self
                    .approved_mcp
                    .iter()
                    .any(|(s, t)| s == server && t == tool)
                {
                    // Approved tools are executed by the provider harness itself through the
                    // injected MCP bridge; locally we only record the approval.
                    CallOutcome::default()
                } else {
                    CallOutcome::blocked("mcp_tool.not_approved")
                }
            }
        }
    }
}

fn document_kind(role: Role) -> DocumentKind {
    match role {
        Role::Planner => DocumentKind::Plan,
        Role::Implementer | Role::Repairer => DocumentKind::Patch,
        Role::Reviewer => DocumentKind::Review,
        Role::Tester => DocumentKind::TestReport,
        Role::Orchestrator => DocumentKind::Summary,
    }
}

fn sanitize_id(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || "-_.:".contains(*c))
        .take(64)
        .collect()
}

/// Fixed check table. Returns the check family (`tests` | `lint`) and argv.
fn check_command(root: &Path, check: &str) -> Option<(&'static str, Vec<String>)> {
    let rust = root.join("Cargo.toml").is_file();
    let node = root.join("package.json").is_file();
    let argv: &[&str] = match check {
        "cargo_test" => &["cargo", "test", "--quiet"],
        "cargo_clippy" => &["cargo", "clippy", "--quiet", "--", "-D", "warnings"],
        "pnpm_test" => &["pnpm", "test"],
        "pnpm_lint" => &["pnpm", "lint"],
        "tests" if rust => &["cargo", "test", "--quiet"],
        "tests" if node => &["pnpm", "test"],
        "lint" if rust => &["cargo", "clippy", "--quiet", "--", "-D", "warnings"],
        "lint" if node => &["pnpm", "lint"],
        _ => return None,
    };
    let family = if check.contains("lint") || check.contains("clippy") {
        "lint"
    } else {
        "tests"
    };
    Some((family, argv.iter().map(|s| (*s).to_owned()).collect()))
}

/// Runs `argv` in `cwd` with output discarded, honouring cancellation and a timeout.
fn run_bounded(cwd: &Path, argv: &[String], ctx: &StepContext<'_>) -> Option<bool> {
    let (program, args) = argv.split_first()?;
    let mut child = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status.success()),
            Ok(None) => {}
            Err(_) => return None,
        }
        if ctx.cancel.is_cancelled() || started.elapsed() > CHECK_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Some(false);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The reason a ProviderTurn is malformed, if any. `allowed_tools` (empty = no tools) and
/// `max_turns` are restrictions, never hints: they are validated here and then enforced by
/// the hub's routing (only enforcing drivers) — never dropped.
fn turn_restriction_gap(allowed_tools: &[String], max_turns: u16) -> Option<&'static str> {
    if max_turns == 0 {
        return Some("provider_turn.invalid_turn_budget");
    }
    if allowed_tools.len() > MAX_ALLOWED_TOOLS || !allowed_tools.iter().all(|t| valid_tool_name(t))
    {
        return Some("provider_turn.invalid_tool_allowlist");
    }
    None
}

pub(crate) struct ChatPlanner {
    pub service: Arc<tamma_brain_client::BrainService>,
    pub hub: Option<Arc<ProviderHub>>,
    pub runtime: tokio::runtime::Handle,
}

fn workflow_error(e: tamma_brain_client::BrainClientError) -> tamma_workflows::WorkflowError {
    let code = e.stable_code().replacen("BRAIN.", "TAMMA_AI.", 1);
    tamma_workflows::WorkflowError::coded(tamma_core::ErrorCode::InvalidRequest, &code, "Tamma AI")
}

impl tamma_workflows::service::CloudPlanner for ChatPlanner {
    fn enabled(&self) -> tamma_workflows::Result<bool> {
        self.service.planning_enabled().map_err(workflow_error)
    }

    fn start(
        &self,
        workflow: &tamma_workflows::engine::WorkflowRow,
        playbook: &str,
    ) -> tamma_workflows::Result<String> {
        let request = workflow.params["brief"].as_str().unwrap_or_default();
        let mut chars = request.chars();
        let title: String = chars
            .by_ref()
            .take(tamma_brain_client::protocol::limits::MAX_TITLE_CHARS)
            .collect();
        let summary: String = chars.collect();
        let params = tamma_brain_client::RunStartParams {
            workflow_id: playbook.to_owned(),
            issue: tamma_brain_client::service::IssueParams {
                title,
                summary: Some(summary),
                labels: None,
                language: None,
            },
            client_request_id: Some(workflow.workflow_id.clone()),
            wait: false,
        };
        let root = workflow.params["repo_path"].as_str().map(PathBuf::from);
        let exec = Arc::new(DaemonExecutor::new(self.hub.clone(), root));
        let run = self
            .runtime
            .block_on(self.service.run_from_chat(params, exec))
            .map_err(workflow_error)?;
        run["run_id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| tamma_workflows::WorkflowError::invalid("Missing run ID"))
    }

    fn status(&self, run_id: &str) -> tamma_workflows::Result<String> {
        let run = self
            .service
            .run_status(tamma_brain_client::RunIdParams {
                run_id: run_id.into(),
            })
            .map_err(workflow_error)?;
        Ok(run["status"].as_str().unwrap_or("failed").to_owned())
    }

    fn cancel(&self, run_id: &str) -> tamma_workflows::Result<()> {
        self.service
            .run_cancel(tamma_brain_client::RunIdParams {
                run_id: run_id.into(),
            })
            .map_err(workflow_error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_turn_restrictions_fail_closed() {
        let read = vec!["read".to_owned()];
        assert_eq!(
            turn_restriction_gap(&read, 0),
            Some("provider_turn.invalid_turn_budget")
        );
        assert_eq!(
            turn_restriction_gap(&[String::new()], 2),
            Some("provider_turn.invalid_tool_allowlist")
        );
        assert_eq!(
            turn_restriction_gap(&["Bash(rm -rf /)".to_owned()], 2),
            Some("provider_turn.invalid_tool_allowlist")
        );
        assert_eq!(
            turn_restriction_gap(&vec!["read".to_owned(); 65], 2),
            Some("provider_turn.invalid_tool_allowlist")
        );
        // Well-formed restrictions pass on to the hub, which enforces them by routing.
        assert_eq!(turn_restriction_gap(&read, 4), None);
        assert_eq!(turn_restriction_gap(&[], 1), None);
    }

    #[test]
    fn check_table_is_fixed_and_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        assert!(check_command(dir.path(), "tests").is_none(), "no manifest");
        assert!(check_command(dir.path(), "rm -rf /").is_none());
        std::fs::write(dir.path().join("Cargo.toml"), "").unwrap();
        let (family, argv) = check_command(dir.path(), "lint").unwrap();
        assert_eq!(family, "lint");
        assert_eq!(argv[0], "cargo");
        let (family, _) = check_command(dir.path(), "tests").unwrap();
        assert_eq!(family, "tests");
        assert_eq!(sanitize_id("a b;c"), "abc");
    }
}
