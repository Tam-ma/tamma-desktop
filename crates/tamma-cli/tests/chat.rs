//! End-to-end integration tests for `tamma chat` against a real `tammad` daemon.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use common::{client, code, give_stdin, stdout_json, tamma_async, tamma_cmd, Home};
use serde_json::{json, Value};
use tamma_cli::governance::{CODE_AGENT_FORBIDDEN, CODE_USER_SESSION_REQUIRED};
use tamma_workflows::ports::{
    ChatReply, RecordingForge, ScriptedAgent, ScriptedChat, ScriptedImplementer, ScriptedRunner,
    ToolCall,
};
use tamma_workflows::Ports;
use tammad::{DaemonConfig, RunningDaemon};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.name", "Tamma Test"]);
    git(dir, &["config", "user.email", "tamma@example.test"]);
    std::fs::write(dir.join("README.md"), "# test\n").unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "--no-verify", "-m", "initial"]);
}

struct ChatFx {
    home: Home,
    fake_home: tempfile::TempDir,
    repo: tempfile::TempDir,
    chat: Arc<ScriptedChat>,
}

impl ChatFx {
    fn unattended() -> Self {
        // Create an empty unattended folder before StateRoot::open populates it.
        let dir = tempfile::Builder::new().prefix("tc").tempdir().unwrap();
        tamma_core::unattended::init(Some(dir.path())).unwrap();
        let root = tamma_core::StateRoot::open(dir.path()).unwrap();
        tamma_workflows::tutorial::testing::seed_finished(&root.path().join("workflows")).unwrap();
        tamma_workflows::role_prompts::testing::seed_system_prompts(root.path()).unwrap();
        let home = Home { dir, root };
        let fake_home = tempfile::Builder::new().prefix("fh").tempdir().unwrap();
        let repo = tempfile::Builder::new().prefix("rp").tempdir().unwrap();
        init_repo(repo.path());
        ChatFx {
            home,
            fake_home,
            repo,
            chat: ScriptedChat::new(),
        }
    }

    async fn start(&self) -> RunningDaemon {
        let mut config = DaemonConfig::new(self.home.root.clone());
        // No user_session_secret => unattended_origin = true for an unattended-marked folder,
        // matching a headless daemon started without Tamma Desktop.
        config.user_session_secret = None;
        config.workflows.ports = Ports {
            agent: ScriptedAgent::new(),
            implementer: ScriptedImplementer::new(),
            runner: ScriptedRunner::new(),
            forge: RecordingForge::new(),
            chat: self.chat.clone(),
            workspace: None,
            hub: None,
            ..Ports::with_agent_pids(tamma_core::agent_pids::AgentPidRegistry::new())
        };
        config.workflow_ports_injected = true;
        config.schedule_tick = None;
        tammad::start(config).await.unwrap()
    }

    async fn run_cli(
        &self,
        args: &[&str],
        stdin: Option<&str>,
        extra_env: &[(&str, &str)],
    ) -> std::process::Output {
        let home = self.home.path().to_path_buf();
        let fake_home = self.fake_home.path().to_path_buf();
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let stdin = stdin.map(str::to_owned);
        let extra_env: Vec<(String, String)> = extra_env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        tokio::task::spawn_blocking(move || {
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let mut cmd = tamma_cmd(&home, &refs);
            cmd.env("HOME", &fake_home)
                .env("USERPROFILE", &fake_home)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            for (k, v) in &extra_env {
                cmd.env(k, v);
            }
            let mut child = cmd.spawn().unwrap();
            give_stdin(
                child.stdin.take().unwrap(),
                stdin.as_deref().unwrap_or_default().as_bytes(),
            );
            child.wait_with_output().unwrap()
        })
        .await
        .unwrap()
    }
}

fn push_reply(chat: &ScriptedChat, text: &str, tool_calls: Vec<ToolCall>) {
    chat.push(ChatReply {
        models: Default::default(),
        text: text.to_owned(),
        tool_calls,
        provider_instance_id: None,
        output_tokens: 5,
    });
}

fn start_call(checks_confirmed: bool) -> ToolCall {
    let mut args = json!({
        "definition_id": "adl.issue-to-pr",
        "title": "Fix unit test",
        "brief": "Fix the failing unit test.",
        "test_command": ["npm", "run", "test"],
        "lint_command": ["npm", "run", "lint"],
    });
    if checks_confirmed {
        args["checks_confirmed"] = json!(true);
    }
    ToolCall {
        tool: "workflow.start".into(),
        args,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_returns_proposal_id_and_chains_into_unattended_approve_start() {
    let fx = ChatFx::unattended();
    let daemon = fx.start().await;

    // Register the repository through the CLI.
    let added = fx
        .run_cli(
            &["project", "add", fx.repo.path().to_str().unwrap(), "--json"],
            None,
            &[],
        )
        .await;
    assert_eq!(
        code(&added),
        0,
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );
    let project_id = stdout_json(&added)["project_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Turn 1 (JSON): Orchestrator proposes starting a workflow -> returns reply + proposal_id.
    push_reply(&fx.chat, "", vec![start_call(false)]);
    push_reply(
        &fx.chat,
        "I prepared a Fix and merge run. Approve the proposal to start.",
        vec![],
    );
    let out = fx
        .run_cli(
            &[
                "chat",
                "--project",
                &project_id,
                "Fix the failing unit test",
                "--json",
            ],
            None,
            &[],
        )
        .await;
    assert_eq!(code(&out), 0, "{}", String::from_utf8_lossy(&out.stderr));
    let body = stdout_json(&out);
    assert_eq!(body["ok"], true);
    assert_eq!(body["command"], "chat");
    assert_eq!(body["project_id"], project_id);
    assert_eq!(
        body["reply"],
        "I prepared a Fix and merge run. Approve the proposal to start."
    );
    let proposal_id = body["proposal_id"]
        .as_str()
        .expect("top-level proposal_id must be present")
        .to_owned();
    assert!(!proposal_id.is_empty());
    assert_eq!(body["proposal"]["proposal_id"], proposal_id);
    assert_eq!(body["proposal"]["flow_kind"], "adl.issue-to-pr");
    assert_eq!(body["proposal"]["flow_title"], "Fix and merge");
    assert!(body["workflow_id"].is_null());
    assert!(body["chat"]["tool_results"].is_array());

    // Human output on a second proposal clearly prints reply, proposal_id, and approve-start hint.
    push_reply(&fx.chat, "", vec![start_call(false)]);
    push_reply(&fx.chat, "Ready when you approve.", vec![]);
    let human_out = fx
        .run_cli(
            &[
                "chat",
                "--project",
                &project_id,
                "Actually include docs too",
            ],
            None,
            &[],
        )
        .await;
    assert_eq!(
        code(&human_out),
        0,
        "{}",
        String::from_utf8_lossy(&human_out.stderr)
    );
    let human_text = String::from_utf8_lossy(&human_out.stdout);
    assert!(
        human_text.contains("Ready when you approve."),
        "{human_text}"
    );
    assert!(human_text.contains("proposal_id:"), "{human_text}");
    assert!(
        human_text.contains(&format!(
            "tamma unattended approve-start --project {project_id} --proposal "
        )),
        "{human_text}"
    );

    // History reports the latest pending proposal_id before approval.
    let hist = fx
        .run_cli(
            &["chat", "--project", &project_id, "--history", "--json"],
            None,
            &[],
        )
        .await;
    assert_eq!(code(&hist), 0, "{}", String::from_utf8_lossy(&hist.stderr));
    let hist_json = stdout_json(&hist);
    assert_eq!(hist_json["command"], "chat.history");
    let latest_proposal = hist_json["pending_proposal_id"]
        .as_str()
        .expect("history must report pending proposal_id")
        .to_owned();
    assert_ne!(
        latest_proposal, proposal_id,
        "second proposal superseded first"
    );
    assert!(hist_json["count"].as_u64().unwrap() >= 4);

    // Chain directly into `tamma unattended approve-start --project <id> --proposal <proposal_id>`.
    let approved = fx
        .run_cli(
            &[
                "unattended",
                "approve-start",
                "--project",
                &project_id,
                "--proposal",
                &latest_proposal,
                "--json",
            ],
            None,
            &[],
        )
        .await;
    assert_eq!(
        code(&approved),
        0,
        "stderr={} stdout={}",
        String::from_utf8_lossy(&approved.stderr),
        String::from_utf8_lossy(&approved.stdout)
    );
    let approved_json = stdout_json(&approved);
    let started_wf = approved_json["workflow_id"]
        .as_str()
        .expect("approve-start must return workflow_id")
        .to_owned();
    assert!(!started_wf.is_empty());

    // Confirm workflow exists in the daemon and history cleared pending_proposal_id.
    let mut c = client(&daemon).await;
    let workflows = c.call("workflow.list", json!({})).await.unwrap();
    assert!(
        workflows["workflows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["workflow_id"] == started_wf),
        "{workflows}"
    );
    let hist_after = fx
        .run_cli(
            &["chat", "--project", &project_id, "--history", "--json"],
            None,
            &[],
        )
        .await;
    assert_eq!(code(&hist_after), 0);
    assert!(stdout_json(&hist_after)["pending_proposal_id"].is_null());

    // Status reflects the turns taken by this project's Orchestrator.
    let status = fx
        .run_cli(
            &["chat", "--project", &project_id, "--status", "--json"],
            None,
            &[],
        )
        .await;
    assert_eq!(
        code(&status),
        0,
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    let status_json = stdout_json(&status);
    assert_eq!(status_json["command"], "chat.status");
    assert!(status_json["status"]["turns"].as_u64().unwrap() >= 2);

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_yes_confirms_checks_and_starts_workflow_returning_workflow_id() {
    let fx = ChatFx::unattended();
    let daemon = fx.start().await;

    let added = fx
        .run_cli(
            &["project", "add", fx.repo.path().to_str().unwrap(), "--json"],
            None,
            &[],
        )
        .await;
    assert_eq!(code(&added), 0);
    let project_id = stdout_json(&added)["project_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Turn 1: Orchestrator proposes start and asks permission for the check commands.
    push_reply(&fx.chat, "", vec![start_call(false)]);
    push_reply(
        &fx.chat,
        "Before starting, I need your OK on the two checks: npm run test and npm run lint. Can it use both?",
        vec![],
    );
    let first = fx
        .run_cli(
            &[
                "chat",
                "--project",
                &project_id,
                "Build the feature",
                "--json",
            ],
            None,
            &[],
        )
        .await;
    assert_eq!(
        code(&first),
        0,
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let first_json = stdout_json(&first);
    assert!(first_json["proposal_id"].is_string(), "{first_json}");
    assert!(first_json["workflow_id"].is_null(), "{first_json}");

    // Turn 2: Person replies "yes" in chat -> Orchestrator starts the workflow directly
    // (a single completed `workflow.start` announces itself in plain code without a 2nd AI round).
    push_reply(&fx.chat, "", vec![start_call(true)]);
    let second = fx
        .run_cli(
            &["chat", "--project", &project_id, "yes", "--json"],
            None,
            &[],
        )
        .await;
    assert_eq!(
        code(&second),
        0,
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let second_json = stdout_json(&second);
    let workflow_id = second_json["workflow_id"]
        .as_str()
        .expect("chat `yes` starting a run must return top-level workflow_id")
        .to_owned();
    assert!(!workflow_id.is_empty());
    let reply_text = second_json["reply"].as_str().unwrap_or_default();
    assert!(
        reply_text.starts_with("Started ") && reply_text.contains(&workflow_id),
        "expected plain-code start announcement naming {workflow_id}, got: {reply_text:?}"
    );
    assert!(second_json["proposal_id"].is_null(), "{second_json}");

    let mut c = client(&daemon).await;
    let workflows = c.call("workflow.list", json!({})).await.unwrap();
    assert!(
        workflows["workflows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["workflow_id"] == workflow_id),
        "{workflows}"
    );

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_word_messages_stdin_redaction_and_governance_boundaries() {
    let fx = ChatFx::unattended();
    let daemon = fx.start().await;

    let added = fx
        .run_cli(
            &["project", "add", fx.repo.path().to_str().unwrap(), "--json"],
            None,
            &[],
        )
        .await;
    assert_eq!(code(&added), 0);
    let project_id = stdout_json(&added)["project_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Words that match flag names (`status`, `history`) are sent as chat messages, never misparsed.
    // `status` is a status question, so the status-answer job answers it from records (no model
    // turn).
    let status_msg = fx
        .run_cli(
            &["chat", "--project", &project_id, "status", "--json"],
            None,
            &[],
        )
        .await;
    assert_eq!(
        code(&status_msg),
        0,
        "{}",
        String::from_utf8_lossy(&status_msg.stderr)
    );
    assert_eq!(stdout_json(&status_msg)["command"], "chat");
    let status_reply = stdout_json(&status_msg)["reply"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(
        status_reply.starts_with("**Live status**"),
        "`status` goes to the status-answer job: {status_reply}"
    );

    push_reply(&fx.chat, "Here is a summary.", vec![]);
    let history_msg = fx
        .run_cli(
            &["chat", "--project", &project_id, "history", "--json"],
            None,
            &[],
        )
        .await;
    assert_eq!(code(&history_msg), 0);
    assert_eq!(stdout_json(&history_msg)["command"], "chat");
    assert_eq!(stdout_json(&history_msg)["reply"], "Here is a summary.");

    // `--stdin`, implicit piped stdin, and default project resolution work seamlessly.
    push_reply(&fx.chat, "Got stdin message.", vec![]);
    let stdin_msg = fx
        .run_cli(
            &["chat", "--stdin", "--json"],
            Some("Message from stdin\n"),
            &[],
        )
        .await;
    assert_eq!(
        code(&stdin_msg),
        0,
        "{}",
        String::from_utf8_lossy(&stdin_msg.stderr)
    );
    let stdin_json = stdout_json(&stdin_msg);
    assert_eq!(stdin_json["project_id"], project_id);
    assert_eq!(stdin_json["reply"], "Got stdin message.");

    push_reply(&fx.chat, "Got piped message.", vec![]);
    let piped_msg = fx
        .run_cli(
            &[
                "chat",
                "--project",
                &project_id,
                "--command-id",
                "cmd-pipe-1",
                "--json",
            ],
            Some("Piped without flag\n"),
            &[],
        )
        .await;
    assert_eq!(
        code(&piped_msg),
        0,
        "{}",
        String::from_utf8_lossy(&piped_msg.stderr)
    );
    let piped_json = stdout_json(&piped_msg);
    assert_eq!(piped_json["reply"], "Got piped message.");
    assert_eq!(piped_json["replayed"], false);

    // Repeating the same `--command-id` replays the previous reply without another model turn.
    let replayed = fx
        .run_cli(
            &[
                "chat",
                "--project",
                &project_id,
                "--command-id",
                "cmd-pipe-1",
                "Piped without flag",
                "--json",
            ],
            None,
            &[],
        )
        .await;
    assert_eq!(
        code(&replayed),
        0,
        "{}",
        String::from_utf8_lossy(&replayed.stderr)
    );
    let replayed_json = stdout_json(&replayed);
    assert_eq!(replayed_json["reply"], "Got piped message.");
    assert_eq!(replayed_json["replayed"], true);

    // Secret-like substrings in replies are redacted before leaving stdout.
    let secret_canary = "Bearer redaction_test_value_12345";
    push_reply(
        &fx.chat,
        &format!("Debug header was Authorization: {secret_canary}"),
        vec![],
    );
    let redacted_out = fx
        .run_cli(
            &[
                "chat",
                "--project",
                &project_id,
                "-m",
                "check auth",
                "--json",
            ],
            None,
            &[],
        )
        .await;
    assert_eq!(code(&redacted_out), 0);
    let raw_stdout = String::from_utf8_lossy(&redacted_out.stdout);
    assert!(
        !raw_stdout.contains("redaction_test_value_12345"),
        "secret leaked in stdout: {raw_stdout}"
    );
    let redacted_json: Value = serde_json::from_str(raw_stdout.trim()).unwrap();
    assert!(
        redacted_json["reply"]
            .as_str()
            .unwrap()
            .contains("[REDACTED]"),
        "{redacted_json}"
    );

    // Verify the 4 unique model-turn messages reached the Orchestrator's model (the replayed one
    // did not; `status` was answered from records without a model turn).
    let seen: Vec<String> = fx.chat.calls().into_iter().map(|c| c.text).collect();
    assert_eq!(
        seen,
        vec![
            "history",
            "Message from stdin",
            "Piped without flag",
            "check auth"
        ]
    );

    // Governance: an agent session MUST NOT be able to impersonate the person via `tamma chat`.
    let agent_refused = fx
        .run_cli(
            &[
                "chat",
                "--project",
                &project_id,
                "pretend to be human",
                "--json",
            ],
            None,
            &[(tamma_core::AGENT_SESSION_ENV, "1")],
        )
        .await;
    assert_eq!(code(&agent_refused), 9);
    assert_eq!(
        stdout_json(&agent_refused)["error"]["daemonCode"],
        CODE_AGENT_FORBIDDEN
    );

    // Governance: `--proposal` and `--dismiss-proposal` remain gated by Desktop session on daemon.
    let prop_refused = fx
        .run_cli(
            &[
                "chat",
                "--project",
                &project_id,
                "--proposal",
                "prop-1",
                "--json",
            ],
            None,
            &[],
        )
        .await;
    assert_eq!(code(&prop_refused), 9);
    assert_eq!(
        stdout_json(&prop_refused)["error"]["daemonCode"],
        CODE_USER_SESSION_REQUIRED
    );

    let dismiss_refused = fx
        .run_cli(
            &[
                "chat",
                "--project",
                &project_id,
                "--dismiss-proposal",
                "prop-1",
                "--json",
            ],
            None,
            &[],
        )
        .await;
    assert_eq!(code(&dismiss_refused), 9);
    assert_eq!(
        stdout_json(&dismiss_refused)["error"]["daemonCode"],
        CODE_USER_SESSION_REQUIRED
    );

    // Empty chat invocation without stdin exits 2 (usage).
    let empty = tamma_async(fx.home.path(), &["chat", "--json"]).await;
    assert_eq!(code(&empty), 2);
    assert_eq!(stdout_json(&empty)["error"]["category"], "usage");

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_ignores_readonly_workflow_status_and_refuses_ambiguous_projects() {
    let fx = ChatFx::unattended();
    let daemon = fx.start().await;

    let added = fx
        .run_cli(
            &["project", "add", fx.repo.path().to_str().unwrap(), "--json"],
            None,
            &[],
        )
        .await;
    assert_eq!(code(&added), 0);
    let project_id = stdout_json(&added)["project_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Start a real workflow directly (without an open requirements chat gate) so
    // `workflow.status` returns a completed result containing `workflow_id`.
    let mut c = client(&daemon).await;
    let started = c
        .call(
            "workflow.start",
            json!({
                "definition_id": "adl.issue-to-pr",
                "project_id": project_id,
                "title": "Existing run",
                "command_id": tamma_core::CommandId::generate().to_string(),
            }),
        )
        .await
        .unwrap();
    let existing_wf = started["workflow_id"].as_str().unwrap().to_owned();

    // Turn with read-only `workflow.status` alone: `workflow_id` must stay null.
    push_reply(
        &fx.chat,
        "",
        vec![ToolCall {
            tool: "workflow.status".into(),
            args: json!({"workflow_id": existing_wf}),
        }],
    );
    push_reply(&fx.chat, "Run 1 is in progress.", vec![]);
    let status_turn = fx
        .run_cli(
            &[
                "chat",
                "--project",
                &project_id,
                "Look up run 1 for me.",
                "--json",
            ],
            None,
            &[],
        )
        .await;
    assert_eq!(
        code(&status_turn),
        0,
        "{}",
        String::from_utf8_lossy(&status_turn.stderr)
    );
    let status_json = stdout_json(&status_turn);
    assert_eq!(
        status_json["chat"]["tool_results"][0]["tool"],
        "workflow.status"
    );
    assert_eq!(
        status_json["chat"]["tool_results"][0]["status"],
        "completed"
    );
    assert_eq!(
        status_json["chat"]["tool_results"][0]["result"]["workflow_id"],
        existing_wf
    );
    assert!(
        status_json["workflow_id"].is_null(),
        "workflow.status must not populate top-level workflow_id: {status_json}"
    );
    assert!(status_json["proposal_id"].is_null(), "{status_json}");

    // Turn with `workflow.status` (completed) + `workflow.start` (approval_required):
    // must expose `proposal_id` and keep `workflow_id` null!
    push_reply(
        &fx.chat,
        "",
        vec![
            ToolCall {
                tool: "workflow.status".into(),
                args: json!({"workflow_id": existing_wf}),
            },
            start_call(false),
        ],
    );
    push_reply(&fx.chat, "Checked run 1 and proposed run 2.", vec![]);
    let mixed = fx
        .run_cli(
            &[
                "chat",
                "--project",
                &project_id,
                "Check run 1 and propose run 2",
                "--json",
            ],
            None,
            &[],
        )
        .await;
    assert_eq!(
        code(&mixed),
        0,
        "{}",
        String::from_utf8_lossy(&mixed.stderr)
    );
    let mixed_json = stdout_json(&mixed);
    assert_eq!(
        mixed_json["chat"]["tool_results"][0]["result"]["workflow_id"],
        existing_wf
    );
    assert!(
        mixed_json["proposal_id"].is_string(),
        "expected proposal_id: {mixed_json}"
    );
    assert!(
        mixed_json["workflow_id"].is_null(),
        "workflow.status must not leak workflow_id beside a proposal: {mixed_json}"
    );

    // Register a second project: omitting `--project` must fail with usage error instead of
    // silently routing to `"default"`.
    let repo2 = tempfile::Builder::new().prefix("r2").tempdir().unwrap();
    init_repo(repo2.path());
    let added2 = fx
        .run_cli(
            &["project", "add", repo2.path().to_str().unwrap(), "--json"],
            None,
            &[],
        )
        .await;
    assert_eq!(code(&added2), 0);

    let ambiguous = fx
        .run_cli(&["chat", "hello without project", "--json"], None, &[])
        .await;
    assert_eq!(
        code(&ambiguous),
        2,
        "ambiguous multi-project chat must exit 2: stdout={} stderr={}",
        String::from_utf8_lossy(&ambiguous.stdout),
        String::from_utf8_lossy(&ambiguous.stderr)
    );
    let amb_json = stdout_json(&ambiguous);
    assert_eq!(amb_json["error"]["category"], "usage");
    assert!(
        amb_json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--project"),
        "{amb_json}"
    );

    daemon.shutdown().await;
}
