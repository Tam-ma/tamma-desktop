//! What the merge question says about the visual check when it did not run or did not finish
//! (#1233). It only tells the person: a missing check never holds the merge here.

use serde_json::Value;

use crate::engine::WorkflowRow;
use crate::ports::{PortError, NO_ACCOUNT, PROVIDERS_UNAVAILABLE, QUOTA_EXHAUSTED, TURN_CANCELLED};

/// Why the click-through of the app did not run or did not finish.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FlowStop {
    /// The AI turn could not start: Tamma, the account or its tool refused it. Never an
    /// unclear reply, and it says nothing about the change.
    NotStarted,
    /// No AI account could run the turn (out of usage, not signed in).
    NoAccount,
    TimedOut,
    /// The turn was cancelled.
    Stopped,
    /// The turn gave no reply, and the cause is not known for sure.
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
    const ALL: [FlowStop; 10] = [
        FlowStop::NotStarted,
        FlowStop::NoAccount,
        FlowStop::TimedOut,
        FlowStop::Stopped,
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
            FlowStop::Stopped => "stopped",
            FlowStop::TurnFailed => "turn_failed",
            FlowStop::Unclear => "unclear_reply",
            FlowStop::OutOfSteps => "out_of_steps",
            FlowStop::NoPreviewCopy => "no_preview_copy",
            FlowStop::NotAllowed => "not_allowed",
            FlowStop::NotRun => "not_run",
        }
    }

    /// Why the click-through's turn number `turn` gave no reply.
    pub(super) fn of_error(e: &PortError, turn: usize) -> Self {
        match e.reason.as_deref() {
            Some(QUOTA_EXHAUSTED | PROVIDERS_UNAVAILABLE | NO_ACCOUNT) => FlowStop::NoAccount,
            Some(TURN_CANCELLED) => FlowStop::Stopped,
            // A later turn that cannot start leaves a click-through that did run in part.
            _ if turn == 1 && e.never_started() => FlowStop::NotStarted,
            _ => FlowStop::TurnFailed,
        }
    }

    fn sentence(self) -> &'static str {
        match self {
            FlowStop::NotStarted => "The click-through of the app did not run: Tamma could not start the AI turn for it, so this says nothing about the change.",
            FlowStop::NoAccount => "The click-through of the app did not finish: no AI account could run it.",
            FlowStop::TimedOut => "The click-through of the app did not finish: it ran out of time.",
            FlowStop::Stopped => "The click-through of the app was stopped before it finished.",
            FlowStop::TurnFailed => "The click-through of the app did not finish.",
            FlowStop::Unclear => "The click-through of the app did not finish: the AI's answer could not be used.",
            FlowStop::OutOfSteps => "The click-through of the app did not finish: it used all its steps before the end.",
            FlowStop::NoPreviewCopy => "The click-through of the app did not run: Tamma could not make a separate copy of the project for it.",
            FlowStop::NotAllowed => "The click-through of the app did not run: the app is checked at its preview address, and the project's settings do not allow clicking through it there.",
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
            "preview_fingerprint_cap_exceeded" => start_scripts_unread(&out["summary"]),
            "preview_deps_limit" => {
                ": copying the app's packages for it went over Tamma's size or time limit"
            }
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

/// Which limit kept Tamma from reading the scripts it would start the app with, by the words
/// the fingerprint gives it (`PreviewFingerprintResult::CapExceeded`), kept in `summary`.
fn start_scripts_unread(summary: &Value) -> &'static str {
    let summary = summary.as_str().unwrap_or_default();
    if summary.contains("-step safety limit") {
        ": the scripts that start the app call more scripts than Tamma follows"
    } else if summary.contains("s time limit") {
        ": reading the project's package files took too long"
    } else {
        ": Tamma could not tell which files start the app"
    }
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
        cfg.ports.forge = crate::ports::RecordingForge::new();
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
        card_task(s, row, check, None).summary
    }

    fn card_task(
        s: &Workflows,
        row: &WorkflowRow,
        check: Value,
        implement: Option<&Value>,
    ) -> crate::tasks::TaskItem {
        let mut row = row.clone();
        row.outputs.insert("visual_verify".into(), check);
        let step = s
            .run_effect_for(&row, "merge", "effect:forge.pr.merge", implement, None)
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
        task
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

    /// Every reply fails with this error; how many were asked for.
    #[derive(Debug)]
    struct Failing(crate::ports::PortError, std::sync::atomic::AtomicUsize);

    impl crate::ports::ChatModel for Failing {
        fn reply(
            &self,
            _: &crate::ports::ChatRequest,
        ) -> std::result::Result<crate::ports::ChatReply, crate::ports::PortError> {
            self.1.fetch_add(1, Ordering::SeqCst);
            Err(self.0.clone())
        }
    }

    fn failing(reason: &str, data: Option<Value>) -> Arc<Failing> {
        Arc::new(Failing(
            crate::ports::PortError {
                reason: Some(reason.into()),
                data,
                ..crate::ports::PortError::fatal("stopped")
            },
            Default::default(),
        ))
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
        // More than the check ever asks for, however often it tries again.
        for _ in 0..32 {
            factory.account("first").fail_next_turn(error.clone());
        }
        let turns = Arc::new(tamma_providers::turns::ActiveTurnRegistry::new(Arc::new(
            |_| {},
        )));
        Arc::new(crate::ports::HubChat::new(hub, turns))
    }

    #[test]
    fn a_click_through_that_could_not_start_says_nothing_about_the_change() {
        let dir = tempfile::tempdir().unwrap();
        let refused = ProviderError::unsupported("SECRET-ROOTS is set; the turn did not start");
        let (out, text) = checked(hub_failing_with(dir.path(), &refused), Some(PAGE));
        assert_eq!(out["flow_skipped_code"], "turn_not_started", "{out}");
        assert!(
            out["summary"].as_str().unwrap().contains("did not start"),
            "{out}"
        );
        assert!(!out.to_string().contains("fault"), "{out}");
        assert_eq!(
            text,
            format!("{PLAIN} The click-through of the app did not run: Tamma could not start the AI turn for it, so this says nothing about the change.")
        );
        assert!(!out.to_string().contains("SECRET-ROOTS"), "{out}");
    }

    /// Refused after the first turn: the click-through did run in part.
    #[test]
    fn a_later_turn_that_could_not_start_did_not_finish() {
        let refused = crate::ports::PortError {
            data: Some(json!({"not_started": true})),
            ..crate::ports::PortError::retryable("x")
        };
        assert_eq!(FlowStop::of_error(&refused, 1), FlowStop::NotStarted);
        assert_eq!(FlowStop::of_error(&refused, 2), FlowStop::TurnFailed);
    }

    #[test]
    fn a_turn_that_failed_gives_no_reason() {
        let dir = tempfile::tempdir().unwrap();
        let failed = ProviderError::new(ErrorKind::Unknown, "exit 1");
        let (out, text) = checked(hub_failing_with(dir.path(), &failed), Some(PAGE));
        assert_eq!(out["flow_skipped_code"], "turn_failed", "{out}");
        assert_eq!(
            text,
            format!("{PLAIN} The click-through of the app did not finish.")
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

    /// A turn someone stopped is not asked for again, and is not a failure of the AI.
    #[test]
    fn a_stopped_click_through_has_its_own_code_and_sentence() {
        let chat = failing(crate::ports::TURN_CANCELLED, None);
        let (out, text) = checked(chat.clone(), Some(PAGE));
        assert_eq!(out["flow_skipped_code"], "stopped", "{out}");
        assert_eq!(
            text,
            format!("{PLAIN} The click-through of the app was stopped before it finished.")
        );
        assert_eq!(chat.1.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_cause_that_is_not_known_for_sure_gives_no_reason() {
        for reason in [
            crate::ports::DISK_FULL,
            crate::ports::CONTEXT_TOO_SMALL,
            crate::ports::WEAKER_MODEL_ONLY,
        ] {
            let (out, text) = checked(failing(reason, None), Some(PAGE));
            assert_eq!(out["flow_skipped_code"], "turn_failed", "{reason}: {out}");
            assert_eq!(
                text,
                format!("{PLAIN} The click-through of the app did not finish.")
            );
        }
    }

    /// Tamma quits during the click-through: nothing is stored, so the check runs again after
    /// the restart.
    #[test]
    fn a_click_through_that_tamma_quit_stores_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("index.html"), PAGE).unwrap();
        let s = service(
            tmp.path(),
            failing(
                crate::ports::TURN_CANCELLED,
                Some(json!({"daemon_stopping": true})),
            ),
        );
        let row = run_row(
            &s,
            "wf-quit",
            json!({"brief": "Add an item with the Add button", "repo_path": repo, "visual_verify": "enabled"}),
        );
        let Err(e) = s.run_visual_verify(&row, "visual_verify", "implement", "plan", "test_spec")
        else {
            panic!("a check cut short by a quit must not be stored as done");
        };
        assert_eq!(e.stable_code(), Some(crate::ports::DAEMON_STOPPING));
        assert_eq!(events(&s), Vec::<Value>::new());
    }

    /// The payloads of the check's events.
    fn events(s: &Workflows) -> Vec<Value> {
        s.read(|c| {
            let mut rows = c.prepare("SELECT payload FROM outbox WHERE event_type = ?1")?;
            let all = rows
                .query_map([EVENT_VISUAL_VERIFY_COMPLETED], |r| r.get::<_, String>(0))?
                .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
                .collect();
            Ok(all)
        })
        .unwrap()
    }

    #[test]
    fn the_event_carries_the_code() {
        let tmp = tempfile::tempdir().unwrap();
        let s = service(tmp.path(), scripted(&[]));
        let row = run_row(&s, "wf-event", json!({"brief": "x"}));
        let mut result = VisualVerifyResult::skipped_result("wf-event", "x", "y");
        result.skipped = false;
        result.flow_skipped_code = Some(FlowStop::TimedOut.code().into());
        s.tx(|tx| emit_visual_verify_event(tx, &row, "visual_verify", &result))
            .unwrap();
        let sent = events(&s);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["flow_skipped_code"], "timed_out", "{sent:?}");
    }

    /// The automation level allows the merge: no question, so nowhere to say it, and an
    /// unfinished check changes nothing.
    #[test]
    fn a_merge_without_a_person_asks_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let s = service(tmp.path(), scripted(&[]));
        s.governance_dial_set(json!({"value": 100}), "local")
            .unwrap();
        let mut row = run_row(&s, "wf-auto", json!({"brief": "x"}));
        row.outputs.insert(
            "visual_verify".into(),
            json!({"skipped": false, "flow_skipped_code": "timed_out"}),
        );
        assert!(unfinished_note(&row).is_some());
        let step = s
            .run_effect_for(&row, "merge", "effect:forge.pr.merge", None, None)
            .unwrap();
        assert!(matches!(step, crate::engine::Step::Done { .. }));
        let tasks: i64 = s
            .read(|c| Ok(c.query_row("SELECT count(*) FROM tasks", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(tasks, 0);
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

    /// The visual check's sentence comes before what the agent says its tests leave open
    /// (#1234): with a count in the shared text, with its words on this computer's card. Without
    /// anything from the agent the card has no text of its own for this computer.
    #[test]
    fn the_visual_sentence_stands_before_what_the_agent_says_its_tests_leave_open() {
        use crate::devruns::{store, DevStart, Kind};
        const UNFINISHED: &str = "The click-through of the app did not finish: it ran out of time.";
        const AVOIDED: &str = "names over 80 characters are cut; t1 uses a short name";
        let tmp = tempfile::tempdir().unwrap();
        let s = service(tmp.path(), scripted(&[]));
        let mut check =
            serde_json::to_value(VisualVerifyResult::skipped_result("wf", "x", "y")).unwrap();
        check["skipped"] = json!(false);
        check["skip_reason"] = Value::Null;
        check["flow_skipped_reason"] = json!("inconclusive: timed out after 60s");
        check["flow_skipped_code"] = json!("timed_out");

        let ask = |id: &str, said: Value| {
            let row = run_row(&s, id, json!({"brief": "x"}));
            let run = s
                .devrun_start(&DevStart {
                    kind: Kind::Coding,
                    project_id: "proj".into(),
                    thread_id: None,
                    work_workflow_id: id.into(),
                    work_stage: "implement/devrun".into(),
                    parent_run_id: None,
                    request: "x".into(),
                    labels: vec![],
                    worktree: tmp.path().to_path_buf(),
                    origin: "issue".into(),
                    request_id: None,
                    test_command: None,
                    lint_command: None,
                    base_oid: None,
                    single_session: false,
                    direct_fix_reason: None,
                })
                .unwrap();
            s.tx(|tx| {
                let mut facts = store::data(tx, &run)?.facts;
                facts.test_gaps.read(&said, true);
                store::save_facts(tx, &run, &facts)
            })
            .unwrap();
            let implement = json!({"green": {"devrun_id": run}});
            card_task(&s, &row, check.clone(), Some(&implement))
        };

        let both = ask("both", json!({"avoided": [AVOIDED]}));
        assert_eq!(
            both.summary,
            format!("{PLAIN} {UNFINISHED} The agent that wrote the change reports 1 known behaviour its tests stay clear of.")
        );
        let local = both.subject[crate::tasks::LOCAL_SUMMARY].as_str().unwrap();
        assert!(
            local.starts_with(&format!(
                "{PLAIN} {UNFINISHED}\n\nThe agent that wrote the change says: "
            )),
            "{local}"
        );
        assert!(local.ends_with(&format!("\n- {AVOIDED}")), "{local}");

        let only = ask("only", json!({"avoided": []}));
        assert_eq!(only.summary, format!("{PLAIN} {UNFINISHED}"));
        assert_eq!(
            only.subject,
            json!({"kind": "action", "id": "merge", "action_key": "effect:forge.pr.merge"})
        );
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
        let capped = |id: &str, summary: &str| {
            ended(id, &|o| {
                o["skipped"] = json!(true);
                o["skip_reason"] = json!("preview_fingerprint_cap_exceeded");
                o["summary"] = json!(summary);
            })
        };
        assert_eq!(
            capped("cap-steps", "because expanding the preview script graph exceeded the 2048-step safety limit."),
            format!("{PLAIN} The app's screens were not checked: the scripts that start the app call more scripts than Tamma follows.")
        );
        assert_eq!(
            capped("cap-time", "because manifest scan exceeded the 10s time limit while fingerprinting preview manifests."),
            format!("{PLAIN} The app's screens were not checked: reading the project's package files took too long.")
        );
        assert_eq!(
            capped("cap-other", "because workspace selector `/secret` did not resolve"),
            format!("{PLAIN} The app's screens were not checked: Tamma could not tell which files start the app.")
        );
        assert_eq!(
            ended("preview", &|o| o["flow_skipped_code"] = json!("not_allowed")),
            format!("{PLAIN} The click-through of the app did not run: the app is checked at its preview address, and the project's settings do not allow clicking through it there.")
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
