use super::*;

#[test]
fn activity_shows_the_action_label_for_each_recorded_decision() {
    let (_dir, store) = fixture();
    let actions = [
        ("fs.read", "Read project file"),
        ("fs.read.toolchain", "Read installed toolchain files"),
        ("fs.read.outside", "Read file outside the project"),
        ("fs.read.secrets", "Read secret material"),
        ("fs.write", "Edit project file"),
        ("fs.write.outside", "Edit file outside the project"),
        ("fs.write.agent_permissions", "Edit agent permission files"),
        ("shell.run", "Run a command"),
        ("shell.run.elevated", "Run an administrator command"),
        ("shell.run.unsandboxed", "Run a command without the sandbox"),
        ("shell.run.sandboxed", "Run a sandboxed command"),
        ("test.run", "Run tests"),
        ("git.read", "Check repository state"),
        ("git.write.outside", "Change another project's repository"),
        ("git.clone", "Copy a repository into the project"),
        ("git.fetch.foreign", "Pull in another repository"),
        ("tracker.write.outside", "Change another project's issues"),
        ("worktree.create", "Create a working copy"),
        ("git.push", "Push changes"),
        ("git.push.default", "Push changes"),
        ("git.push.force.own", "Force-push changes"),
        ("git.push.force.shared", "Force-push changes"),
        ("forge.pr.create", "Open a pull request"),
        ("forge.pr.merge.non_default", "Merge a pull request"),
        ("forge.pr.merge.default", "Merge a pull request"),
        ("forge.pr.merge.others", "Merge a pull request"),
        ("ci.rerun", "Run checks"),
        ("tracker.issue.update", "Update an issue"),
        ("deploy.production", "Deploy to production"),
        ("message.send.team", "Send an external message"),
        ("message.send.outside", "Send an external message"),
        ("model.turn", "Run an AI turn"),
        ("secret.rotate", "Rotate a credential"),
        ("env.observe.read", "Read logs, metrics or traces"),
        ("env.shell", "Open a server shell"),
        ("env.debug.attach", "Attach a debugger"),
        ("env.db.read", "Read a database"),
        ("env.db.write", "Change a database"),
        ("env.userdata.read", "See real user data"),
        ("env.config.change", "Change hosting or configuration"),
        ("account.switch", "Switch accounts"),
        ("workflow.start", "Control a run"),
        ("workflow.cancel", "Control a run"),
        ("schedule.create", "Control a schedule"),
        ("schedule.update", "Control a schedule"),
        ("schedule.delete", "Control a schedule"),
        ("governance.change", "Change automation settings"),
        ("mcp.unclassified", "Run an unclassified tool"),
        ("thread.message.cross_project", "Message another project"),
        ("peer.message.remote", "Message another computer"),
        ("doc.accept.plan", "Accept plan"),
        ("doc.accept.review", "Accept the change review"),
        ("agent.analyze", "Analyze context"),
        ("agent.plan", "Plan the work"),
        ("agent.design", "Prepare a design"),
        ("agent.implement", "Implement the task"),
        ("agent.review.code", "Review changes"),
        ("agent.write_docs", "Write release notes"),
        ("document-type:future", "Accept a document"),
        ("unrecognized", "An action"),
    ];
    append(
        &store,
        actions
            .iter()
            .map(|(action, _)| {
                case(
                    "DECISION.AUDIT.MADE",
                    json!({
                        "auditId":action, "actionId":action, "decider":"user", "choice":"approve"
                    }),
                )
            })
            .collect(),
    );
    let page = call(
        &store,
        "activity.list",
        Some(json!({"project_id":"p1","limit":200})),
    )
    .unwrap();
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), actions.len());
    for (row, (action, label)) in items.iter().zip(actions.iter().rev()) {
        assert_eq!(row["decision"]["action"], *label, "{action}");
        assert_eq!(row["title"], format!("You decided: {label}"), "{action}");
    }
}

#[test]
fn replayed_audit_reasons_keep_the_recorded_levels_and_count() {
    use ReasonCode::*;
    let reasons = [
        WithinDial,
        ExceedsDial,
        ReadOnlySummary,
        UnknownAction,
        AlwaysHuman,
        OutOfScope,
        PolicyHumanRequired,
        PolicyDisabled,
        NoLegalChoice,
        BaselineIllegal,
        DeciderTightened,
        DeciderRefused,
        DeciderOverrodeLooser,
        DeciderOverrodeInvalid,
        DeciderDeferred,
        FastDecisionsDisabled,
        FastDecisionsTightened,
        FastDecisionsChosen,
        FastDecisionsFallback,
        NonInteractiveRefused,
        HumanResolved,
        ApprovalTimeout,
        TurnCancelled,
        ChannelClosed,
        HelpRequiresHuman,
        FailureRequiresReview,
        CompletionNeedsVerification,
        OutsideProject,
        RunNotFinished,
        ActionMissing,
        RememberedDecision,
        BudgetRule,
        OrchestratorAllowed,
        OrchestratorRefused,
        LlmJudgedAllowed,
        ForkRule,
    ];
    let (_dir, store) = fixture();
    append(
        &store,
        reasons
            .iter()
            .map(|reason| {
                case(
                    "DECISION.AUDIT.MADE",
                    json!({
                        "reasonCode":reason, "level":81, "dial":53, "count":7
                    }),
                )
            })
            .collect(),
    );
    let page = call(
        &store,
        "activity.list",
        Some(json!({"project_id":"p1","limit":100})),
    )
    .unwrap();
    let rows = page["items"].as_array().unwrap();
    assert_eq!(rows.len(), reasons.len());
    for (row, reason) in rows.iter().zip(reasons.iter().rev()) {
        let expected = match reason {
            WithinDial => "within your automation level 53",
            ExceedsDial => "action level 81 is above your automation level 53",
            ReadOnlySummary => "automatically allowed 7 read-only action(s) during this turn",
            UnknownAction => "this unfamiliar action needs your approval",
            AlwaysHuman => "this action always needs your approval",
            OutOfScope => "this action is outside the allowed scope",
            PolicyHumanRequired => "your settings require your approval",
            PolicyDisabled => "this action is turned off by your settings",
            NoLegalChoice => "no automatic choice is allowed at your automation level",
            BaselineIllegal => "the standard choice is not allowed at your automation level",
            DeciderTightened => "Tamma chose a more careful option",
            DeciderRefused => "Tamma refused this action",
            DeciderOverrodeLooser => "Tamma kept the more careful standard choice",
            DeciderOverrodeInvalid => {
                "Tamma kept the standard choice because the suggested option was not valid"
            }
            DeciderDeferred => "Tamma used its standard rules",
            FastDecisionsDisabled => "fast decisions are not allowed to act",
            FastDecisionsTightened => "fast decisions chose a more careful option",
            FastDecisionsChosen => "fast decisions selected an automatic option",
            FastDecisionsFallback => {
                "fast decisions were unavailable, so Tamma used its standard rules"
            }
            NonInteractiveRefused => "this action needs an interactive approval",
            HumanResolved => "you resolved this decision",
            ApprovalTimeout => "the approval request timed out",
            TurnCancelled => "the turn stopped before approval",
            ChannelClosed => "the approval request closed before an answer",
            HelpRequiresHuman => "this needs your choice",
            FailureRequiresReview => "this failure needs your review",
            CompletionNeedsVerification => "completion needs your verification",
            OutsideProject => {
                "this changes another project; that project's own thread does it instead"
            }
            RunNotFinished => "a run that is not finished still uses this working copy",
            ActionMissing => {
                "Tamma does not know this command yet (ACTION.MISSING), so it asks you"
            }
            RememberedDecision => "answered from a decision you remembered for this project",
            BudgetRule => "your monthly Juice budget answered this",
            OrchestratorAllowed => "Tamma allowed it for the agent because it fits the step",
            OrchestratorRefused => {
                "Tamma refused it for the agent because it does not fit the step"
            }
            LlmJudgedAllowed => {
                "Tamma's rules allowed it for the agent once its model named what the command does"
            }
            ForkRule => "the run took the step its normal rule takes",
        };
        assert_eq!(row["decision"]["reason"], expected);
        assert!(row["detail"].as_str().unwrap().ends_with(expected));
    }
}

#[test]
fn activity_rebuilds_action_shapes_and_keeps_only_known_shell_parts() {
    let (_dir, store) = fixture();
    let shape = ActionShape::for_action("git.read", &[]).unwrap();
    let mut audit = json!({"actionId":"git.read","level":19,"shape":shape});
    audit["shape"]["app"] = json!("stale-application");
    let part = |command: &str, sub: Option<&str>, id: &str| json!({"command":command,"subcommand":sub,"action_id":id,"level":19,"reason":"map"});
    audit["shape"]["parts"] = json!([
        part("git", Some("status"), "git.read"),
        part("bad word", None, "git.read"),
        part("cargo", None, "not-an-action"),
        part("pwd", None, "fs.read")
    ]);
    append(&store, vec![case("DECISION.AUDIT.MADE", audit)]);
    let result = call(&store, "activity.list", Some(json!({"project_id":"p1"}))).unwrap();
    let row = &result["items"][0]["decision"];
    assert_eq!(row["shape"], shape.display("git.read", 19));
    assert_eq!(row["cost"], shape.cost.as_str());
    assert_eq!(row["scope"], shape.scope.as_str());
    assert_eq!(
        row["parts"],
        json!(["git status: git.read (19)", "pwd: fs.read (19)"])
    );
}

#[test]
fn recorded_answers_keep_the_choice_and_subject_across_activity_formats() {
    let (_dir, store) = fixture();
    let events = [
        ("APPROVAL.RESPOND.COMPLETED", "approval_id", "choice"),
        ("TASK.GATE.RESOLVED", "task_id", "response"),
        ("THREAD.APPROVAL.RESOLVED", "approvalId", "decision"),
        ("READING_ROOM.ANSWER.RECORDED", "decisionId", "option_id"),
    ];
    let choices = [
        ("allow_once", "Allow once"),
        ("allow_session", "Allow for this session"),
        ("deny", "Deny"),
        ("reject", "Deny"),
        ("rejected", "Deny"),
        ("accept", "Accept"),
        ("approve", "Accept"),
        ("approved", "Accept"),
        ("request_revision", "Request changes"),
        ("retry", "Try again"),
        ("debug", "Investigate"),
        ("switch_agent", "Switch agent"),
        ("stop_escalate", "Stop and ask you"),
        ("done", "Done"),
        ("not_finished", "Not finished"),
        ("escalate", "Ask you"),
        ("new-choice", "Chosen option"),
    ];
    for (ty, id, key) in events {
        append(
            &store,
            choices
                .iter()
                .map(|(wire, _)| case(ty, json!({(id):wire,(key):wire})))
                .collect(),
        );
    }
    let page = call(
        &store,
        "activity.list",
        Some(json!({"project_id":"p1","limit":100})),
    )
    .unwrap();
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), events.len() * choices.len());
    for group in items.chunks_exact(choices.len()) {
        for (row, (wire, label)) in group.iter().zip(choices.iter().rev()) {
            assert_eq!(row["decision"]["id"], *wire);
            assert_eq!(row["decision"]["choice"], *label);
            assert_eq!(row["detail"], format!("Your answer: {label}"));
            assert_eq!(row["decision"]["answered_by"], "You");
        }
    }
}

#[test]
fn activity_displays_the_approval_status_recorded_by_the_cli() {
    let (_dir, store) = fixture();
    append(
        &store,
        vec![case(
            "APPROVAL.RESPOND.COMPLETED",
            json!({"approval_id":"example-approval", "status":"approved", "decided_by":"cli"}),
        )],
    );
    let page = call(&store, "activity.list", Some(json!({"project_id":"p1"}))).unwrap();
    let approval = &page["items"][0];
    assert_eq!(approval["decision"]["id"], "example-approval");
    assert_eq!(approval["decision"]["choice"], "Accept");
    assert_eq!(approval["detail"], "Your answer: Accept");
}

#[test]
fn replay_labels_retry_stages_and_preserves_the_linked_pull_request() {
    let (_dir, store) = fixture();
    let stages = [
        ("research-r2", "Research"),
        ("ambiguity", "Clarity check"),
        ("plan", "Plan"),
        ("test_spec-r3", "Test planning"),
        ("test_plan", "Test planning"),
        ("implement", "Implementation"),
        ("diff_review", "Change review"),
        ("review-r12", "Change review"),
        ("push", "Push changes"),
        ("pr", "Open pull request"),
        ("merge", "Merge"),
        ("triage", "Triage"),
        ("plan-rfuture", "Workflow step"),
    ];
    let replay = |project: &str| {
        call(
            &store,
            "activity.replay",
            Some(json!({"project_id":project,"run_id":"r1"})),
        )
        .unwrap()
    };
    assert_eq!(replay("empty"), json!({"steps":[],"truncated":false}));
    let mut events = stages
        .iter()
        .map(|(id, _)| case("WORKFLOW.STAGE.COMPLETED", json!({"stage_id":id})))
        .collect::<Vec<_>>();
    events.push(case(
        "PR.LINK.CHANGED",
        json!({"number":3,"url":"https://forge.example.invalid/project/pull/3"}),
    ));
    append(&store, events);
    let page = replay("p1");
    let steps = page["steps"].as_array().unwrap();
    assert_eq!(steps.len(), stages.len() + 1);
    for (step, (_, title)) in steps.iter().zip(stages) {
        assert_eq!(step["title"], format!("{title} completed"));
    }
    let link = &steps.last().unwrap()["link"];
    assert_eq!(link["kind"], "pr");
    assert_eq!(link["number"], 3);
    assert_eq!(link["url"], "https://forge.example.invalid/project/pull/3");
}

/// Since #578 the Orchestrator answers agents' asks too. An answer from an entry it
/// remembered is Tamma's, never "a decision you remembered".
#[test]
fn a_remembered_answer_says_who_remembered_it() {
    let (_dir, store) = fixture();
    append(
        &store,
        ["person", "orchestrator"]
            .iter()
            .map(|source| {
                case(
                    "DECISION.AUDIT.MADE",
                    json!({
                        "reasonCode": "remembered_decision", "level": 81, "dial": 53,
                        "remembered": {"entryId": "e", "decision": "allow", "source": source},
                    }),
                )
            })
            .collect(),
    );
    let page = call(
        &store,
        "activity.list",
        Some(json!({"project_id":"p1","limit":10})),
    )
    .unwrap();
    let reasons: Vec<&str> = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["decision"]["reason"].as_str().unwrap())
        .collect();
    assert_eq!(
        reasons,
        [
            "answered from a decision Tamma remembered for this project",
            "answered from a decision you remembered for this project",
        ]
    );
}
