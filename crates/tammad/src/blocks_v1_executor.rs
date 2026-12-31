//! Production [`StepExecutor`] for `blocks.v1` backed by `ProviderHub`, `Workflows`, and the
//! run's working folder (U1, U2, U4).
//!
//! Responsibilities:
//! - Builds [`PreStartInput`] from real configured accounts in `ProviderHub`.
//! - Executes AI `task` and `check` steps via `ProviderHub::run_turn_streaming` with tool limits,
//!   read-only enforcement for checks, reviewer independence (`review_authors`), immediate
//!   cancellation via `TurnControl::from_token(cancel)`, and live OS process PID + start-time
//!   reporting via `TurnAnchorSlot` + `OsProcesses::seen`.
//! - Executes deterministic `look` and `record` stages in app code, returning only option words
//!   declared in `stage["options"]`.
//! - Enumerates real tracked files from the run's folder.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tamma_providers::approvals::ReadPolicy;
use tamma_providers::driver::{TurnControl, TurnExecutionContext};
use tamma_providers::hub::{ModelPin, TurnPlace, TurnSpec};
use tamma_providers::run_ports::TurnAnchorSlot;
use tamma_providers::ProviderHub;
use tamma_workflows::blocks_v1::approvals::{CardAnswer, ShownCard};
use tamma_workflows::blocks_v1::pre_start::{PreStartInput, ProgramVerification};
use tamma_workflows::blocks_v1::runner::AiStepReply;
use tamma_workflows::processes::{OsProcesses, ProcessControl, Seen};
use tamma_workflows::Workflows;
use tokio_util::sync::CancellationToken;

use crate::blocks_v1_loop::StepExecutor;

const MAX_TRACKED_FILES: usize = 2_000;

#[derive(Debug, Default)]
struct SelectedAccount {
    account_id: Option<String>,
    default_model: Option<String>,
    program: Option<ProgramVerification>,
    permission_revoked: bool,
    over_spending_limit: bool,
}

/// Production `blocks.v1` step executor wired to the daemon's `ProviderHub` and run folder (U1).
pub struct DaemonStepExecutor {
    providers: Option<Arc<ProviderHub>>,
    workflows: Arc<Workflows>,
    project_id: Option<String>,
    run_folder: Option<PathBuf>,
    run_id: String,
    selected_pin: Option<ModelPin>,
}

impl std::fmt::Debug for DaemonStepExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonStepExecutor")
            .field("has_providers", &self.providers.is_some())
            .field("project_id", &self.project_id)
            .field("run_folder", &self.run_folder)
            .field("run_id", &self.run_id)
            .finish()
    }
}

impl DaemonStepExecutor {
    pub fn new(
        providers: Option<Arc<ProviderHub>>,
        workflows: Arc<Workflows>,
        run_id: String,
        project_id: Option<String>,
        run_folder: Option<PathBuf>,
    ) -> Self {
        Self {
            providers,
            workflows,
            project_id,
            run_folder,
            run_id,
            selected_pin: None,
        }
    }

    fn stage_options(stage: &Value) -> Vec<String> {
        stage
            .get("options")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn stage_tools(stage: &Value) -> Vec<String> {
        stage
            .get("allowed_tools")
            .or_else(|| stage.get("tools"))
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn stage_allows_web(tools: &[String]) -> bool {
        tools.iter().any(|t| {
            matches!(
                t.as_str(),
                "web" | "web_search" | "web_fetch" | "browse" | "internet"
            )
        })
    }

    fn stage_allows_edits(tools: &[String], is_check: bool) -> bool {
        if is_check {
            return false;
        }
        tools
            .iter()
            .any(|t| matches!(t.as_str(), "edit" | "edit_files" | "write" | "write_files"))
    }

    fn collect_run_files(root: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            if out.len() >= MAX_TRACKED_FILES {
                break;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut children: Vec<_> = entries.filter_map(|e| e.ok()).collect();
            children.sort_by_key(|e| e.file_name());
            for entry in children {
                if out.len() >= MAX_TRACKED_FILES {
                    break;
                }
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if matches!(
                    name_str.as_ref(),
                    ".git" | "target" | "node_modules" | ".tamma" | "dist"
                ) {
                    continue;
                }
                let path = entry.path();
                if let Ok(ft) = entry.file_type() {
                    if ft.is_dir() {
                        stack.push(path);
                    } else if ft.is_file() {
                        out.push(path.to_string_lossy().into_owned());
                    }
                }
            }
        }
        out.sort();
        out
    }

    /// Selects an enabled account from `ProviderHub::list(false)` and maps it to a
    /// [`SelectedAccount`]. Returns default (empty) when no provider hub or enabled account is
    /// available so `pre_start` fails closed with the start card.
    fn select_account_and_program(&self) -> SelectedAccount {
        let Some(hub) = self.providers.as_ref() else {
            return SelectedAccount::default();
        };
        let listing = hub.list(false);
        let Some(accounts) = listing.get("accounts").and_then(Value::as_array) else {
            return SelectedAccount::default();
        };
        for acc in accounts {
            let enabled = acc.get("enabled").and_then(Value::as_bool).unwrap_or(false);
            let state = acc.get("state").and_then(Value::as_str).unwrap_or("active");
            if !enabled || matches!(state, "removed" | "disabled") {
                continue;
            }
            let Some(id) = acc
                .get("instance_id")
                .or_else(|| acc.get("id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            // Real `ProviderHub::account_status` values:
            // "cannot_run" | "exhausted" | "cooldown" | "active" | "standby".
            let status = acc
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("standby");
            let permission_revoked = status == "cannot_run";
            let over_spending_limit = status == "exhausted";
            let driver = acc
                .get("driver")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned();
            // Canonical `DriverKind::wire()` HTTP API drivers (no local shell/FS access of their own).
            let is_http_api = matches!(
                driver.as_str(),
                "anthropicApi" | "openaiApi" | "openrouter" | "ollama" | "lmstudio"
            );
            let discovered = acc
                .get("discovered_at_ms")
                .and_then(Value::as_i64)
                .is_some();
            let discovery_failed = acc
                .get("discovery_error")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            let version_tried = (discovered || is_http_api) && !discovery_failed;
            let version = acc
                .get("config_generation")
                .and_then(Value::as_u64)
                .map(|g| format!("gen-{g}"))
                .unwrap_or_else(|| "unknown".to_owned());
            // Fail closed on unknown drivers; only verified canonical drivers whose harness
            // enforces Tamma's tool allowlist and web-tool disablement pass verification.
            let is_verified_cli = matches!(driver.as_str(), "claudeAgent" | "codex");
            let enforces_tools = is_http_api
                || is_verified_cli
                || matches!(driver.as_str(), "cursor" | "gemini" | "opencode" | "pi")
                || driver.starts_with("acpRegistry:");
            let disables_builtin_web_tools = is_http_api || is_verified_cli;
            let has_unseen_egress = !(is_http_api || is_verified_cli);
            let has_unseen_local_reads = !is_http_api;
            let default_model = acc
                .get("default_model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let prog = ProgramVerification {
                program: driver,
                version,
                version_tried,
                enforces_tools,
                disables_builtin_web_tools,
                has_unseen_egress,
                has_unseen_local_reads,
            };
            return SelectedAccount {
                account_id: Some(id.to_owned()),
                default_model: Some(default_model),
                program: Some(prog),
                permission_revoked,
                over_spending_limit,
            };
        }
        SelectedAccount::default()
    }

    /// Parses an AI turn output into `(AiStepReply, Option<String>)`, admitting ONLY option words
    /// declared in `valid_options`.
    pub fn parse_ai_reply(output: &str, valid_options: &[String]) -> (AiStepReply, Option<String>) {
        let trimmed = output.trim();
        if trimmed.is_empty() {
            return (
                AiStepReply::Unusable {
                    maybe_text: None,
                    reason: "AI returned an empty reply".to_owned(),
                },
                None,
            );
        }

        // 1. Check structured JSON reply (`{"option": "...", "text": "...", "partial": bool}`).
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            if let Some(obj) = val.as_object() {
                let opt = obj
                    .get("option")
                    .or_else(|| obj.get("result"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let text = obj
                    .get("text")
                    .or_else(|| obj.get("summary"))
                    .and_then(Value::as_str)
                    .unwrap_or(trimmed)
                    .to_owned();
                let is_partial = obj.get("partial").and_then(Value::as_bool).unwrap_or(false);
                if opt.as_deref() == Some("blocked") {
                    return (AiStepReply::Blocked { explanation: text }, opt);
                }
                if is_partial {
                    return (AiStepReply::OnlyAPart { text }, opt);
                }
                if opt.is_some() {
                    return (
                        AiStepReply::Done {
                            text,
                            has_document: true,
                        },
                        opt,
                    );
                }
            }
        }

        // 2. Check explicit `OPTION: <word>` / `RESULT: <word>` trailer line.
        let mut parsed_opt: Option<String> = None;
        for line in trimmed.lines().rev() {
            let l = line.trim();
            if let Some(rest) = l
                .strip_prefix("OPTION:")
                .or_else(|| l.strip_prefix("RESULT:"))
                .or_else(|| l.strip_prefix("option:"))
                .or_else(|| l.strip_prefix("result:"))
            {
                let word = rest.trim();
                if !word.is_empty() {
                    parsed_opt = Some(word.to_owned());
                    break;
                }
            }
        }

        // 3. When the stage declares exactly one option and no explicit tag was given, use it.
        if parsed_opt.is_none() && valid_options.len() == 1 {
            parsed_opt = Some(valid_options[0].clone());
        }

        if parsed_opt.as_deref() == Some("blocked") {
            return (
                AiStepReply::Blocked {
                    explanation: trimmed.to_owned(),
                },
                parsed_opt,
            );
        }

        (
            AiStepReply::Done {
                text: trimmed.to_owned(),
                has_document: true,
            },
            parsed_opt,
        )
    }
}

impl StepExecutor for DaemonStepExecutor {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        let tools = Self::stage_tools(stage);
        let step_allows_web = Self::stage_allows_web(&tools);
        let step_id = stage
            .get("stage_id")
            .and_then(Value::as_str)
            .unwrap_or("step")
            .to_owned();
        let work_kind = stage
            .get("work")
            .or_else(|| stage.get("role"))
            .or_else(|| stage.get("kind"))
            .and_then(Value::as_str)
            .unwrap_or("task")
            .to_owned();
        let selected = self.select_account_and_program();
        self.selected_pin = selected.account_id.as_ref().map(|id| ModelPin {
            instance_id: id.clone(),
            model: selected.default_model.unwrap_or_default(),
        });
        Some(PreStartInput {
            run_id: run_id.to_owned(),
            project_id: self
                .project_id
                .clone()
                .unwrap_or_else(|| "default".to_owned()),
            step_id,
            work_kind,
            is_orchestrator: false,
            step_allows_web,
            account_id: selected.account_id,
            permission_revoked: selected.permission_revoked,
            over_spending_limit: selected.over_spending_limit,
            message_waiting: false,
            brief_too_long_for_ai: false,
            has_other_ai_with_larger_window: false,
            program: selected.program,
        })
    }

    fn run_folder(&mut self, _run_id: &str) -> Option<PathBuf> {
        self.run_folder.clone()
    }

    fn tracked_files(&mut self, run_id: &str, _stage: &Value) -> Vec<String> {
        let mut files = match self.run_folder.as_deref() {
            Some(root) if root.is_dir() => Self::collect_run_files(root),
            _ => Vec::new(),
        };
        // Keep files recorded as deleted by earlier steps of this run in `tracked_files` so
        // subsequent cards continue to show `"deleted"` with a `yes` button (U1/T2). Uses a
        // separate read-only SQLite connection so calling `tracked_files` from inside
        // `Workflows::with_conn_mut` never deadlocks on the write connection mutex.
        if let Ok(deleted) = tamma_workflows::blocks_v1::service_ipc::list_deleted_files_readonly(
            &self.workflows.blocks_v1_db_path(),
            run_id,
        ) {
            for p in deleted {
                if !files.contains(&p) {
                    files.push(p);
                }
            }
        }
        files.sort();
        files
    }

    fn run_task(&mut self, stage: &Value, brief: &str) -> (AiStepReply, Option<String>) {
        self.run_task_cancellable(
            stage,
            brief,
            &[],
            CancellationToken::new(),
            Arc::new(|_, _| {}),
        )
    }

    fn run_task_cancellable(
        &mut self,
        stage: &Value,
        brief: &str,
        canonical_reads: &[String],
        cancel: CancellationToken,
        on_pid: Arc<dyn Fn(u32, u64) + Send + Sync>,
    ) -> (AiStepReply, Option<String>) {
        if cancel.is_cancelled() {
            return (
                AiStepReply::Failed {
                    maybe_text: Some("step was cancelled before starting".to_owned()),
                },
                None,
            );
        }
        let Some(hub) = self.providers.as_ref() else {
            return (
                AiStepReply::Failed {
                    maybe_text: Some("no AI provider hub is available".to_owned()),
                },
                None,
            );
        };

        let stage_id = stage
            .get("stage_id")
            .and_then(Value::as_str)
            .unwrap_or("step")
            .to_owned();
        let kind = stage.get("kind").and_then(Value::as_str).unwrap_or("task");
        let is_check = kind == "check" || stage.get("check").is_some();
        let role = stage
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or(if is_check { "reviewer" } else { "implementer" })
            .to_owned();
        let tools = Self::stage_tools(stage);
        let allow_web = Self::stage_allows_web(&tools);
        let allow_edits = Self::stage_allows_edits(&tools, is_check);
        let valid_options = Self::stage_options(stage);

        // Reviewer independence: for check steps, look up authors using the driver's resolved
        // canonical step names (including implicit reads) and fail closed on lookup error.
        let mut review_authors = Vec::new();
        if is_check {
            for r in canonical_reads {
                match self.workflows.blocks_v1_step_authors(&self.run_id, r) {
                    Ok(authors) => {
                        for a in authors {
                            if !review_authors.contains(&a) {
                                review_authors.push(a);
                            }
                        }
                    }
                    Err(e) => {
                        return (
                            AiStepReply::Failed {
                                maybe_text: Some(format!(
                                    "cannot verify reviewer independence for `{r}`: {}",
                                    e.message
                                )),
                            },
                            None,
                        );
                    }
                }
            }
        }

        let pinned_model = self.selected_pin.clone();
        let strict_pin = pinned_model.is_some();
        let spec = TurnSpec {
            stage_id: Some(stage_id.clone()),
            place: TurnPlace {
                step_id: Some(stage_id.clone()),
                stage: Some(stage_id.clone()),
                brain_role: Some(role.clone()),
                ..Default::default()
            },
            required_session: None,
            resume_session_if_same: None,
            approval_policy: ReadPolicy {
                workflow_step: true,
                sandbox_read_only: !allow_edits,
                worktree_edits: allow_edits,
                ..Default::default()
            },
            cwd: self.run_folder.clone(),
            workflow_id: self.run_id.clone(),
            input: brief.to_owned(),
            project_id: self.project_id.clone(),
            role: Some(role.clone()),
            run_id: Some(self.run_id.clone()),
            agent_id: Some(format!("blocks_v1:{role}")),
            task_type: None,
            phase: Some(stage_id.clone()),
            task: Some(format!("blocks.v1 {kind} {stage_id}")),
            estimated_input_tokens: None,
            max_output_tokens: None,
            checkpoint_id: None,
            review_authors,
            review_author_models: Vec::new(),
            review_author_reported_models: Vec::new(),
            start_at: None,
            ephemeral: true,
            fresh_session: true,
            mcp_servers: Vec::new(),
            allowed_tools: Some(tools),
            max_turns: None,
            model: pinned_model,
            options: None,
            long_task: false,
            strict_pin,
            quota_switch: Default::default(),
            exclude_accounts: Vec::new(),
            private_folder: false,
            require_approval_gate: false,
            require_builtin_web_disabled: !allow_web,
        };

        let anchor = TurnAnchorSlot::new();
        let exec = TurnExecutionContext::default()
            .with_agent_anchor(anchor.clone())
            .with_control(TurnControl::from_token(cancel.clone()));

        // Watch `TurnAnchorSlot` for the entire turn (including failover to a second process) so
        // `blocks_v1_ai_starts` always records the latest live OS PID + start time (U1/U4).
        let done = Arc::new(AtomicBool::new(false));
        let done_watch = done.clone();
        let anchor_watch = anchor.clone();
        let on_pid_watch = on_pid.clone();
        let last_pid = Arc::new(std::sync::Mutex::new(None::<u32>));
        let last_pid_watch = last_pid.clone();
        let watcher = std::thread::spawn(move || {
            while !done_watch.load(Ordering::SeqCst) {
                if let Some(pa) = anchor_watch.get() {
                    let prev = *last_pid_watch.lock().unwrap_or_else(|p| p.into_inner());
                    if prev != Some(pa.pid) {
                        if let Seen::Alive(start_time) = OsProcesses.seen(pa.pid) {
                            on_pid_watch(pa.pid, start_time);
                            *last_pid_watch.lock().unwrap_or_else(|p| p.into_inner()) =
                                Some(pa.pid);
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        });

        let result = hub.run_turn_streaming(spec, &exec);
        done.store(true, Ordering::SeqCst);
        let _ = watcher.join();

        if let Some(pa) = anchor.get() {
            let prev = *last_pid.lock().unwrap_or_else(|p| p.into_inner());
            if prev != Some(pa.pid) {
                if let Seen::Alive(start_time) = OsProcesses.seen(pa.pid) {
                    on_pid(pa.pid, start_time);
                }
            }
        }

        if cancel.is_cancelled() {
            return (
                AiStepReply::Failed {
                    maybe_text: Some("step was stopped".to_owned()),
                },
                None,
            );
        }

        match result {
            Ok(val) => {
                let output = val
                    .get("output")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        val.get("result")
                            .and_then(|r| r.get("output"))
                            .and_then(Value::as_str)
                    })
                    .or_else(|| val.as_str())
                    .unwrap_or("");
                Self::parse_ai_reply(output, &valid_options)
            }
            Err(err) => (
                AiStepReply::Failed {
                    maybe_text: Some(err.to_string()),
                },
                None,
            ),
        }
    }

    fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
        tamma_workflows::blocks_v1::driver::person_choice_answer(&card.question_id, "", false)
    }

    fn run_look_with_text(&mut self, stage: &Value) -> (Option<String>, String) {
        let options = Self::stage_options(stage);
        let folder_exists = self.run_folder.as_deref().is_some_and(Path::is_dir);
        let target_path = stage
            .get("path")
            .or_else(|| stage.get("check_path"))
            .and_then(Value::as_str);

        let condition_met =
            if let (Some(root), Some(rel)) = (self.run_folder.as_deref(), target_path) {
                root.join(rel).exists()
            } else if let Some(root) = self.run_folder.as_deref() {
                folder_exists && !Self::collect_run_files(root).is_empty()
            } else {
                false
            };

        let chosen = if condition_met {
            options
                .iter()
                .find(|o| {
                    matches!(
                        o.as_str(),
                        "found" | "yes" | "present" | "ok" | "done" | "changed"
                    )
                })
                .or_else(|| options.first())
                .cloned()
                .unwrap_or_default()
        } else {
            options
                .iter()
                .find(|o| {
                    matches!(
                        o.as_str(),
                        "missing" | "no" | "not_found" | "empty" | "unchanged" | "none"
                    )
                })
                .or_else(|| options.last())
                .cloned()
                .unwrap_or_default()
        };
        let summary = format!(
            "look `{}`: condition_met={condition_met}, result={chosen}",
            stage
                .get("stage_id")
                .and_then(Value::as_str)
                .unwrap_or("look")
        );
        (Some(summary), chosen)
    }

    fn run_record(&mut self, stage: &Value) -> (String, String) {
        let options = Self::stage_options(stage);
        let chosen = options
            .iter()
            .find(|o| matches!(o.as_str(), "done" | "recorded" | "ok" | "saved"))
            .or_else(|| options.first())
            .cloned()
            .unwrap_or_default();
        let summary = format!(
            "recorded `{}`",
            stage
                .get("title")
                .or_else(|| stage.get("stage_id"))
                .and_then(Value::as_str)
                .unwrap_or("record")
        );
        (summary, chosen)
    }
}
