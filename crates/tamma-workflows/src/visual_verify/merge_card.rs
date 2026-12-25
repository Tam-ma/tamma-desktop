//! What the merge question says about the visual check when it did not run or did not finish
//! (#1233). It only tells the person: a missing check never holds the merge here.

use serde_json::Value;

use crate::engine::WorkflowRow;
use crate::ports::{
    PortError, NO_ACCOUNT, PROVIDERS_UNAVAILABLE, QUOTA_EXHAUSTED, WEAKER_MODEL_ONLY,
};

/// Why the click-through of the app did not run or did not finish.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FlowStop {
    /// Tamma could not start the AI turn: a fault in Tamma, never an unclear reply.
    NotStarted,
    /// No AI account could run the turn (out of usage, not signed in, none ranked).
    NoAccount,
    TimedOut,
    /// The turn started and ended without a reply.
    TurnFailed,
    /// A reply came, but not one the check can use.
    Unclear,
    /// Every turn or action was used before the end.
    OutOfSteps,
    /// The app could not be started in a separate copy of the project.
    NoPreviewCopy,
    /// The project's settings do not allow a click-through on this page.
    NotAllowed,
    /// Not run for another reason.
    NotRun,
}

impl FlowStop {
    const ALL: [FlowStop; 9] = [
        FlowStop::NotStarted,
        FlowStop::NoAccount,
        FlowStop::TimedOut,
        FlowStop::TurnFailed,
        FlowStop::Unclear,
        FlowStop::OutOfSteps,
        FlowStop::NoPreviewCopy,
        FlowStop::NotAllowed,
        FlowStop::NotRun,
    ];

    /// The stable code stored with the result and sent in its event.
    pub(super) fn code(self) -> &'static str {
        match self {
            FlowStop::NotStarted => "turn_not_started",
            FlowStop::NoAccount => "no_account",
            FlowStop::TimedOut => "timed_out",
            FlowStop::TurnFailed => "turn_failed",
            FlowStop::Unclear => "unclear_reply",
            FlowStop::OutOfSteps => "out_of_steps",
            FlowStop::NoPreviewCopy => "no_preview_copy",
            FlowStop::NotAllowed => "not_allowed",
            FlowStop::NotRun => "not_run",
        }
    }

    pub(super) fn of_error(e: &PortError) -> Self {
        match e.reason.as_deref() {
            Some(
                QUOTA_EXHAUSTED
                | PROVIDERS_UNAVAILABLE
                | NO_ACCOUNT
                | WEAKER_MODEL_ONLY
                | tamma_providers::roles::NEEDS_RANKING,
            ) => FlowStop::NoAccount,
            _ if e.never_started() => FlowStop::NotStarted,
            _ => FlowStop::TurnFailed,
        }
    }

    fn sentence(self) -> &'static str {
        match self {
            FlowStop::NotStarted => "The click-through of the app did not finish: Tamma could not start the AI turn that does it. This is a fault in Tamma, not in the change.",
            FlowStop::NoAccount => "The click-through of the app did not finish: no AI account could run it.",
            FlowStop::TimedOut => "The click-through of the app did not finish: it ran out of time.",
            FlowStop::TurnFailed => "The click-through of the app did not finish: the AI stopped before it answered.",
            FlowStop::Unclear => "The click-through of the app did not finish: the AI's answer could not be used.",
            FlowStop::OutOfSteps => "The click-through of the app did not finish: it used all its steps before the end.",
            FlowStop::NoPreviewCopy => "The click-through of the app did not run: Tamma could not make a separate copy of the project for it.",
            FlowStop::NotAllowed => "The click-through of the app did not run: the project's settings do not allow it on this page.",
            FlowStop::NotRun => "The click-through of the app did not run.",
        }
    }
}

/// What the visual check of `wf` left unchecked, for the merge question, in fixed plain words:
/// the stored reasons can hold paths and provider messages. `None` when it finished, when the
/// flow has no visual check, and when there was nothing to check or the person turned it off.
pub(crate) fn unfinished_note(wf: &WorkflowRow) -> Option<String> {
    let out = wf.outputs.get("visual_verify")?;
    if out["skipped"] == true {
        let why = match out["skip_reason"].as_str().unwrap_or_default() {
            "disabled_by_project_config" | "no_ui_detected" => return None,
            "no_app_to_test" => ": Tamma found no page to open",
            "headless_browser_unavailable" => ": there is no browser on this computer for it",
            "headless_browser_failed_to_start" => ": the browser for it did not start",
            "preview_fingerprint_cap_exceeded" => {
                ": the project is too large for Tamma to start the app by itself"
            }
            "preview_deps_limit" => ": the app's packages are too large to copy for it",
            _ => "",
        };
        return Some(format!("The app's screens were not checked{why}."));
    }
    let setup_failed = |f: &Value| f["check"] == "setup";
    if out["findings"]
        .as_array()
        .is_some_and(|f| f.iter().any(setup_failed))
    {
        return Some("The app's screens were not checked: the app did not open.".into());
    }
    if let Some(code) = out["flow_skipped_code"].as_str() {
        let stop = FlowStop::ALL.into_iter().find(|s| s.code() == code);
        return Some(stop.unwrap_or(FlowStop::NotRun).sentence().into());
    }
    // Stored before codes existed.
    let reason = out["flow_skipped_reason"].as_str()?;
    Some(if reason.starts_with("inconclusive") {
        "The click-through of the app did not finish.".into()
    } else {
        FlowStop::NotRun.sentence().into()
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::super::*;
    use tamma_computer_use::browser::{backend::DomNode, BackendKind, FakeBrowserBackend};
    use tamma_computer_use::{memory_sink, Backends, ManualClock, NativeRuntime, RuntimeConfig};
    use tamma_providers::driver::{ErrorKind, ProviderError};
    use tamma_providers::drivers::ScriptedFactory;

    const PLAIN: &str = "This adds the reviewed commit to the project’s base branch.";
    const PAGE: &str = "<html><body><button id=add>Add</button></body></html>";
    const CLICK: &str = r#"{"done":false,"actions":[{"kind":"click","target":"Add"}]}"#;
    const PASS: &str = r#"{"done":true,"passed":true,"summary":"Clicked Add."}"#;

    /// Level 90: the visual check runs by itself, the merge still asks the person.
    fn service(dir: &Path, chat: Arc<dyn crate::ports::ChatModel>) -> Workflows {
        let fake = FakeBrowserBackend::new(BackendKind::HeadlessChromium);
        fake.set_console(vec![]);
        fake.set_network(vec![]);
        fake.set_snapshot(vec![DomNode {
            node_id: "add".into(),
            role: "button".into(),
            name: "Add".into(),
            value: None,
            input_type: None,
            autocomplete: None,
            field_name: "add".into(),
        }]);
        let mut rt = RuntimeConfig::new(dir.join("native"));
        let mut backends = Backends::platform_default();
        backends.browser = vec![Arc::new(fake)];
        rt.backends = backends;
        rt.clock = Arc::new(ManualClock::new(0));
        let mut cfg = crate::WorkflowsConfig::new(
            dir.join("workflows"),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        cfg.ports.native = Some(Arc::new(NativeRuntime::open(rt, memory_sink().0).unwrap()));
        cfg.ports.chat = chat;
        let s = Workflows::open(cfg, Arc::new(|_| Ok(()))).unwrap();
        let ticks: Vec<Value> = crate::tutorial::STATEMENTS
            .iter()
            .map(|(a, b)| json!({"screen": a, "statement": b, "at": "2026-12-01T10:00:00Z"}))
            .collect();
        s.governance_tutorial_complete(
            json!({"version": crate::tutorial::TUTORIAL_VERSION, "level": 90, "ticks": ticks}),
            "local",
        )
        .unwrap();
        s
    }

    fn run_row(s: &Workflows, id: &str, params: Value) -> WorkflowRow {
        s.tx(|tx| {
            tx.execute(
                "INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id, project_id, correlation_id, status, stage_index, generation, dry_run, params, graph, accepted, outputs, escalation, occurrence_id, created_at, updated_at)
                 VALUES (?1, 'adl.issue-to-pr', 1, 'I', 'proj', 'corr', 'running', 0, 1, 0, ?2, '[]', '{}', '{}', NULL, NULL, '2026-12-18T00:00:00Z', '2026-12-18T00:00:00Z')",
                rusqlite::params![id, params.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
        s.read(|c| crate::engine::load_workflow(c, id)).unwrap()
    }

    /// Asks the merge question after a visual check that ended as `check`; the card's body.
    fn card(s: &Workflows, row: &WorkflowRow, check: Value) -> String {
        let mut row = row.clone();
        row.outputs.insert("visual_verify".into(), check);
        let step = s
            .run_effect_for(&row, "merge", "effect:forge.pr.merge", None, None)
            .unwrap();
        let crate::engine::Step::Waiting { bookmark_id, .. } = step else {
            panic!("a missing check must not hold or skip the merge question");
        };
        let task = s
            .read(|c| crate::tasks::task_for_bookmark(c, &bookmark_id))
            .unwrap()
            .unwrap();
        assert_eq!(
            task.title,
            "Merge the reviewed change into the base branch?"
        );
        task.summary
    }

    /// Runs the visual check on a small static page; its stored result and the card's body.
    fn checked(chat: Arc<dyn crate::ports::ChatModel>, page: Option<&str>) -> (Value, String) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        if let Some(page) = page {
            std::fs::write(repo.join("index.html"), page).unwrap();
        }
        let s = service(tmp.path(), chat);
        let row = run_row(
            &s,
            "wf-card",
            json!({"brief": "Add an item with the Add button", "repo_path": repo, "visual_verify": "enabled"}),
        );
        let crate::engine::Step::Done {
            output: Some(out), ..
        } = s
            .run_visual_verify(&row, "visual_verify", "implement", "plan", "test_spec")
            .unwrap()
        else {
            panic!("the visual check must end");
        };
        assert_eq!(out["blocks_completion"], false, "{out}");
        let text = card(&s, &row, out.clone());
        (out, text)
    }

    fn scripted(replies: &[&str]) -> Arc<dyn crate::ports::ChatModel> {
        let chat = crate::ports::ScriptedChat::new();
        for text in replies {
            chat.push(crate::ports::ChatReply {
                text: (*text).into(),
                tool_calls: Vec::new(),
                provider_instance_id: Some("scripted".into()),
                output_tokens: 1,
                models: Default::default(),
            });
        }
        chat
    }

    /// The real hub, whose only account fails every turn with `error`.
    fn hub_failing_with(dir: &Path, error: &ProviderError) -> Arc<dyn crate::ports::ChatModel> {
        use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};
        let factory = ScriptedFactory::new();
        let hub = Arc::new(
            ProviderHub::open(
                HubConfig {
                    providers_dir: dir.join("providers"),
                    factory: factory.clone(),
                    clock: Arc::new(tamma_providers::clock::SystemClock),
                    ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                    default_mcp_servers: Vec::new(),
                    secrets: None,
                    env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
                    sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
                },
                Arc::new(|_| {}),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        );
        let spec = |v: Value| serde_json::from_value(v).unwrap();
        hub.register(spec(json!({
            "instance_id": "first", "driver": "claude", "account": "first",
            "account_home": "isolated", "display_name": "Tool", "models": ["m"],
        })))
        .unwrap();
        hub.set_chain(
            serde_json::from_value(json!({"chain": {
                "id": "desktop-orchestrator", "scope": {"role": "orchestrator"},
                "entries": [{"instance_id": "first", "model": "m"}]
            }}))
            .unwrap(),
        )
        .unwrap();
        for _ in 0..2 {
            factory.account("first").fail_next_turn(error.clone());
        }
        let turns = Arc::new(tamma_providers::turns::ActiveTurnRegistry::new(Arc::new(
            |_| {},
        )));
        Arc::new(crate::ports::HubChat::new(hub, turns))
    }

    #[test]
    fn a_click_through_tamma_could_not_start_is_named_as_tammas_fault() {
        let dir = tempfile::tempdir().unwrap();
        let refused = ProviderError::unsupported("SECRET-ROOTS is set; the turn did not start");
        let (out, text) = checked(hub_failing_with(dir.path(), &refused), Some(PAGE));
        assert_eq!(out["flow_skipped_code"], "turn_not_started", "{out}");
        assert!(
            out["summary"].as_str().unwrap().contains("fault in Tamma"),
            "{out}"
        );
        assert_eq!(
            text,
            format!("{PLAIN} The click-through of the app did not finish: Tamma could not start the AI turn that does it. This is a fault in Tamma, not in the change.")
        );
        assert!(!out.to_string().contains("SECRET-ROOTS"), "{out}");
    }

    #[test]
    fn a_turn_that_started_and_failed_is_not_called_tammas_fault() {
        let dir = tempfile::tempdir().unwrap();
        let failed = ProviderError::new(ErrorKind::Unknown, "exit 1");
        let (out, text) = checked(hub_failing_with(dir.path(), &failed), Some(PAGE));
        assert_eq!(out["flow_skipped_code"], "turn_failed", "{out}");
        assert_eq!(
            text,
            format!("{PLAIN} The click-through of the app did not finish: the AI stopped before it answered.")
        );
    }

    #[test]
    fn a_click_through_without_a_usable_account_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let out_of_usage = ProviderError::quota(
            "weekly",
            tamma_providers::usage::WindowKind::Weekly,
            Some(i64::MAX / 2),
        );
        let (out, text) = checked(hub_failing_with(dir.path(), &out_of_usage), Some(PAGE));
        assert_eq!(out["flow_skipped_code"], "no_account", "{out}");
        assert_eq!(
            text,
            format!(
                "{PLAIN} The click-through of the app did not finish: no AI account could run it."
            )
        );
    }

    #[test]
    fn an_unclear_reply_has_its_own_code_and_sentence() {
        let (out, text) = checked(scripted(&["I looked at it.", "All good!"]), Some(PAGE));
        assert_eq!(out["flow_skipped_code"], "unclear_reply", "{out}");
        assert_eq!(
            text,
            format!("{PLAIN} The click-through of the app did not finish: the AI's answer could not be used.")
        );
    }

    #[test]
    fn no_page_to_open_is_said_on_the_card() {
        let (out, text) = checked(scripted(&[]), None);
        assert_eq!(out["skip_reason"], "no_app_to_test", "{out}");
        assert_eq!(
            text,
            format!("{PLAIN} The app's screens were not checked: Tamma found no page to open.")
        );
    }

    #[test]
    fn a_full_pass_leaves_the_card_as_it_was() {
        let (out, text) = checked(scripted(&[CLICK, PASS]), Some(PAGE));
        assert_eq!(out["passed"], true, "{out}");
        assert_eq!(text, PLAIN);
    }

    /// Stored results: a timeout, one written before codes existed, an app that did not open
    /// (accepted earlier by the person), and the ends that leave nothing unchecked.
    #[test]
    fn the_card_reads_the_stored_result() {
        let tmp = tempfile::tempdir().unwrap();
        let s = service(tmp.path(), scripted(&[]));
        let mut finished = VisualVerifyResult::skipped_result("wf", "x", "y");
        finished.skipped = false;
        finished.skip_reason = None;
        let ended = |id: &str, change: &dyn Fn(&mut Value)| {
            let row = run_row(&s, id, json!({"brief": "x"}));
            let mut out = serde_json::to_value(&finished).unwrap();
            change(&mut out);
            card(&s, &row, out)
        };
        assert_eq!(
            ended("timeout", &|o| {
                o["flow_skipped_reason"] = json!("inconclusive: timed out after 60s");
                o["flow_skipped_code"] = json!("timed_out");
            }),
            format!("{PLAIN} The click-through of the app did not finish: it ran out of time.")
        );
        assert_eq!(
            ended("older", &|o| o["flow_skipped_reason"] =
                json!("inconclusive: /secret/path")),
            format!("{PLAIN} The click-through of the app did not finish.")
        );
        assert_eq!(
            ended(
                "setup",
                &|o| o["findings"] = json!([{"id": "vf-1", "check": "setup",
                "severity": "blocking", "message": "port 1", "accepted": true}])
            ),
            format!("{PLAIN} The app's screens were not checked: the app did not open.")
        );
        assert_eq!(
            ended("no-flow", &|o| o["flow_no_flow"] = json!(true)),
            PLAIN
        );
        for code in ["disabled_by_project_config", "no_ui_detected"] {
            assert_eq!(
                ended(code, &|o| {
                    o["skipped"] = json!(true);
                    o["skip_reason"] = json!(code);
                }),
                PLAIN
            );
        }
    }
}
