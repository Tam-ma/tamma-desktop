#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use tamma_decide::{decision::*, matrix::*};

#[test]
fn every_shipped_alias_resolves_in_the_correct_catalog() {
    let matrix = shipped_matrix();
    for action in &matrix.actions {
        for key in std::iter::once(&action.id).chain(&action.aliases) {
            assert_eq!(matrix.canonical_id(key), Some(action.id.as_str()));
            let (winner, level, source) = matrix
                .highest_effective_level(&[key], &ShippedLevels)
                .unwrap();
            assert_eq!(winner.id, action.id);
            assert_eq!(source, LevelSource::Shipped);
            let abstracted = AbstractContext::from_matrix_action(winner, level, source);
            assert_eq!(abstracted.action_id, action.id);
            assert_eq!(abstracted.shipped_level, action.level);
            for (name, wire) in [
                (
                    abstracted.scope.as_str(),
                    serde_json::json!(action.traits.scope),
                ),
                (
                    abstracted.undo.as_str(),
                    serde_json::json!(action.traits.undo),
                ),
                (
                    abstracted.affects.as_str(),
                    serde_json::json!(action.traits.affects),
                ),
                (
                    abstracted.cost.as_str(),
                    serde_json::json!(action.traits.cost),
                ),
                (source.as_str(), serde_json::json!(source)),
                (
                    abstracted.matched_by.as_str(),
                    serde_json::json!(abstracted.matched_by),
                ),
            ] {
                assert_eq!(wire, name);
            }
        }
    }
    for plumbing in &matrix.plumbing {
        for key in std::iter::once(&plumbing.id).chain(&plumbing.aliases) {
            assert_eq!(matrix.resolve_plumbing(key).unwrap().id, plumbing.id);
            assert_eq!(matrix.canonical_id(key), Some(plumbing.id.as_str()));
            assert!(matrix.canonical_action_id(key).is_none());
        }
    }
    assert!(matrix.resolve("missing").is_none());
    assert!(matrix
        .highest_effective_level(&["fs.read", "missing"], &ShippedLevels)
        .is_none());
}

#[test]
fn forecast_reports_the_step_that_requires_a_person() {
    let kind = DecisionKind::ToolApproval;
    let read = PlannedAction::from_entry("Inspect", kind, ActionEntry::known("fs.read", "Read", 1));
    for action in [
        ActionRef::always_human("manual", "Manual"),
        ActionRef::from_entry(ActionEntry::known("other", "Other", 1).with_out_of_scope(true)),
        ActionRef::from_entry(ActionEntry::known("other", "Other", 1).with_force_human(true, None)),
        ActionRef::single("fs.read", "Read", 1)
            .with_additional(ActionEntry::always_human("manual", "Manual")),
    ] {
        let later = PlannedAction::from_action("Review", kind, action);
        let later = PlannedAction::new("Review", later.request);
        let forecast = forecast_planned_actions(75, &[read.clone(), later]);
        assert_eq!(forecast.verdict, PlanVerdict::AutomaticWithPauses);
        assert_eq!(forecast.pause_steps(), ["Review"]);
    }
}

#[test]
fn shell_consumers_preserve_arguments_and_separators() {
    let script = "echo 'two words' && echo end";
    let parts = shell_parts(script, None, &InheritedEnv::empty_known()).unwrap();
    let joined = join_shell_parts(parts.iter().map(|p| (p.sep, p.text.as_str())));
    let expected = vec![vec!["echo", "two words"], vec!["echo", "end"]];
    assert_eq!(
        shell_part_argvs(&joined, &InheritedEnv::empty_known()).unwrap(),
        expected
    );
    let plain = shell_plain_list(&joined).unwrap();
    assert_eq!(plain[1].sep, "&&");
    assert_eq!(plain[1].words, ["echo", "end"]);
    let clean = shell_without_data_heredocs(script, &InheritedEnv::empty_known()).unwrap();
    assert!(clean.bodies.is_empty());
    assert_eq!(
        shell_part_argvs(&clean.text, &InheritedEnv::empty_known()).unwrap(),
        expected
    );
    let stripped = strip_shell_wrappers(
        ["env", "LC_ALL=C", "echo", "hello"]
            .map(str::to_owned)
            .into(),
    );
    assert_eq!(stripped.argv, ["echo", "hello"]);
}

#[test]
fn local_listener_registration_ends_after_the_last_guard_drops() {
    use risky_services::{register_tamma_port, runtime_tamma_endpoints};
    let unset = register_tamma_port(0);
    let other = register_tamma_port(50002);
    let first = register_tamma_port(50001);
    let second = register_tamma_port(50001);
    let ports = || runtime_tamma_endpoints(None, &TammaEndpoints::default()).ports;
    assert!(ports().contains(&50001) && ports().contains(&50002));
    assert!(!ports().contains(&0));
    drop(unset);
    drop(first);
    assert!(ports().contains(&50001));
    drop(second);
    assert!(!ports().contains(&50001));
    assert!(ports().contains(&50002));
    drop(other);
    assert!(!ports().contains(&50002));
}

#[test]
fn remembered_public_target_is_extracted_without_contacting_the_service() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = MatchContext::default()
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_home_dir(tmp.path())
        .with_xdg_config_home(tmp.path());
    let parts = shell_net_parts("curl -I https://example.org/status", &ctx);
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].public_targets.len(), 1);
    assert_eq!(parts[0].public_targets[0].host, "example.org");
    assert!(!parts[0].flagged);
    assert!(shell_net_parts("echo nothing", &ctx).is_empty());
}

#[test]
fn service_class_and_caller_reason_round_trip_for_every_wire_value() {
    use tamma_decide::netscan::{CallerAskLevel, CallerAskReason::*};
    use LocalServiceClass::*;
    for class in [Run, Project, Other, Unidentified, Risky, Control, Tamma] {
        let (rank, name) = match class {
            Run => (0, "run"),
            Project => (1, "project"),
            Other => (2, "other"),
            Unidentified => (3, "unidentified"),
            Risky => (4, "risky"),
            Control => (5, "control"),
            Tamma => (6, "tamma"),
        };
        assert_eq!(LocalServiceClass::from_fact_str(name), Some(class));
        assert_eq!(class.strictness_rank(), rank);
        assert_eq!(
            class.stricter(Unidentified),
            if rank < 3 { Unidentified } else { class }
        );
    }
    for reason in [SetCookie, Redirect, AuthChallenge, FlaggedSend] {
        let level = match reason {
            SetCookie | Redirect => CallerAskLevel::Low,
            AuthChallenge | FlaggedSend => CallerAskLevel::High,
        };
        assert_eq!(
            tamma_decide::netscan::CallerAskReason::from_code(reason.code()),
            Some(reason)
        );
        assert_eq!(level, reason.level());
    }
    assert!(LocalServiceClass::from_fact_str("missing").is_none());
    assert!(tamma_decide::netscan::CallerAskReason::from_code("missing").is_none());
}

#[test]
fn unidentified_listeners_use_registered_ports_and_the_shipped_service_table() {
    use LocalServiceClass::*;
    let endpoints = TammaEndpoints {
        ports: vec![54001],
        state_root: None,
    };
    assert_eq!(
        classify_unidentified_port(54001, &endpoints),
        (Tamma, Some("tamma"))
    );
    assert_eq!(
        classify_unidentified_port(54002, &endpoints),
        (Unidentified, None)
    );
    for entry in RISKY_SERVICES {
        for range in entry.ports {
            for port in [range.start, range.end] {
                let found = match_risky_by_port(port).unwrap();
                assert_eq!(
                    classify_unidentified_port(port, &endpoints),
                    (
                        if found.run_owned_ok { Risky } else { Control },
                        Some(found.id)
                    )
                );
            }
        }
    }
    for (range, min, max) in [
        (PortRange::single(80), 80, 80),
        (PortRange::range(100, 103), 100, 103),
    ] {
        assert!(range.contains(min) && range.contains(max));
        assert!(!range.contains(min - 1) && !range.contains(max + 1));
    }
}

#[test]
fn compound_step_uses_the_highest_level_of_its_constituent_calls() {
    use std::path::Path;
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let read = base.join("evidence");
    let run = base.join("run");
    std::fs::create_dir(&read).unwrap();
    std::fs::create_dir(&run).unwrap();
    let note = read.join("note.txt");
    std::fs::write(&note, "sample").unwrap();
    let ctx = MatchContext::for_run(&run)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_read_roots([read])
        .with_state_root(base.join("state"))
        .with_facts(
            FactSet::new()
                .with("sample", " YES ")
                .with_bool("sample.flag", true),
        );
    assert_eq!(ctx.facts.get("sample"), Some("yes"));
    assert_eq!(ctx.facts.get("sample.flag"), Some("true"));
    assert!(!is_sensitive_path(Path::new("note.txt")));
    assert!(!git_index_may_hold_secrets(&run, &ctx));
    assert!(git_write::is_git_executable("git"));
    assert!(!git_write::is_git_executable("echo"));
    let calls = [
        ToolCall::Read {
            path: note.to_string_lossy().into_owned(),
        },
        ToolCall::ActionId {
            id: "git.push".into(),
        },
    ];
    let matrix = shipped_matrix();
    let singles = calls
        .each_ref()
        .map(|c| classify_call_with(matrix, &ctx, c, &ShippedLevels));
    assert_eq!(singles[0].action_id, "fs.read");
    let step = classify_step_with(matrix, &ctx, &calls, &ShippedLevels);
    assert_eq!(step.level, singles[0].level.max(singles[1].level));
    assert_eq!(step.parts, 2);
}

#[test]
fn loopback_target_identity_includes_both_address_and_port() {
    use local_hosts::parse_url_target;
    let target = parse_url_target("http://127.0.0.1:52341");
    let listener = RunListenerTarget::from_url(&target).unwrap();
    assert!(listener.matches_url(&target));
    assert!(!listener.matches_url(&parse_url_target("http://127.0.0.1:52342")));
    assert!(RunListenerTarget::from_url(&parse_url_target("https://example.org")).is_none());
    let ctx = MatchContext::default()
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_run_listeners([listener])
        .with_local_service_targets([(listener, LocalServiceClass::Run)])
        .with_resolved_host(" Example.ORG. ", ["192.0.2.1".parse().unwrap()]);
    assert_eq!(ctx.run_listeners, [listener]);
    assert_eq!(
        ctx.local_services.get(&listener),
        Some(&LocalServiceClass::Run)
    );
    assert!(ctx.resolved_hosts.contains_key("example.org"));
}

#[test]
fn digest_only_policy_keeps_registered_identities_separate_from_project_lists() {
    use std::sync::Arc;
    use tamma_decide::netscan::{
        CallerAsk, DigestKind, Digests, HostKey, NetHostSource, NetHosts, NetLists, NetPolicy,
    };
    #[derive(Debug, Default)]
    struct History(std::sync::Mutex<NetLists>);
    impl NetHostSource for History {
        fn lists(&self) -> NetLists {
            self.0.lock().unwrap().clone()
        }
        fn record_caller_ask(&self, host: &HostKey, ask: CallerAsk) -> Option<String> {
            use tamma_decide::netscan::CallerAskLevel;
            let mut lists = self.0.lock().unwrap();
            match ask.level {
                CallerAskLevel::Low => lists.warned.push(host.clone()),
                CallerAskLevel::High => lists.blocked.push(host.clone()),
            };
            Some("entry".into())
        }
    }
    let history = Arc::new(History::default());
    let digests = Arc::new(Digests::generate());
    assert!(digests.is_empty());
    let hosts = NetHosts::new(Some(history.clone()), Some(digests.clone()));
    digests.register(DigestKind::Hostname, "build-fixture");
    let host = HostKey {
        host: "example.org".into(),
        port: None,
    };
    assert_eq!(hosts, hosts.clone());
    assert_ne!(hosts, NetHosts::default());
    assert!(format!("{hosts:?}").contains("digests: true"));
    let file = digests.to_file();
    for diagnostic in [
        format!("{file:?}"),
        format!("{:?}", file.entries[0]),
        format!("{digests:?}"),
    ] {
        assert!(!diagnostic.contains(&file.key));
        assert!(!diagnostic.contains(&file.entries[0].mac));
    }
    assert!(format!("{:?}", file.entries[0]).contains("hostname"));
    let before = hosts.policy();
    history.record_caller_ask(
        &host,
        CallerAsk::new(tamma_decide::netscan::CallerAskReason::SetCookie),
    );
    let current = hosts.policy();
    assert!(before.lists.warned.is_empty());
    assert_eq!(current.lists.warned, [host]);
    let NetPolicy { lists, digests } = hosts.digests_only();
    assert!(lists.warned.is_empty());
    assert_eq!(
        digests.unwrap().lookup("BUILD-FIXTURE"),
        Some(DigestKind::Hostname)
    );
}

#[test]
fn shell_part_and_target_metadata_reach_the_decision_audit_payload() {
    let tmp = tempfile::tempdir().unwrap();
    let probe: NetTargetEvent = serde_json::from_value(serde_json::json!({
        "class":"public","method":"read","ident":"none","ident_result":"no_listener","family":"v4"
    }))
    .unwrap();
    let ctx = MatchContext::for_run(tmp.path())
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_home_dir(tmp.path())
        .with_net_target(probe.clone());
    let classified = classify_call_with_map(
        shipped_matrix(),
        &ctx,
        &ToolCall::Bash {
            command: "curl https://example.org/".into(),
        },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    );
    assert_eq!(classified.net_target.as_ref(), Some(&probe));
    assert!(!classified.part_decisions.is_empty());
    let mut action = ActionRef::single(&classified.action_id, "Fetch", classified.level)
        .with_parts(classified.part_decisions);
    action.net_target = classified.net_target;
    let request = PlannedAction::from_action("Fetch", DecisionKind::ToolApproval, action).request;
    let (_, audit) = DecisionModule::with_rules(75).decide_with_audit(&request);
    let payload = audit.to_payload();
    assert_eq!(payload["shape"]["parts"][0]["command"], "curl");
    assert_eq!(payload["net_target"], serde_json::to_value(probe).unwrap());
}

#[test]
fn network_host_class_codes_match_serialized_facts() {
    use tamma_decide::netscan::HostClass::*;
    for class in [Known, Approved, Unknown, Internal, Tamma] {
        let code = match class {
            Known => "known",
            Approved => "approved",
            Unknown => "unknown",
            Internal => "internal",
            Tamma => "tamma",
        };
        assert_eq!(class.code(), code);
        let wire = serde_json::to_value(class).unwrap();
        assert_eq!(wire, code);
        assert_eq!(
            serde_json::from_value::<tamma_decide::netscan::HostClass>(wire).unwrap(),
            class
        );
    }
}

#[test]
fn an_explicit_local_service_class_can_raise_the_review_level_of_a_project_status_request() {
    use local_hosts::parse_url_target;
    let tmp = tempfile::tempdir().unwrap();
    let ctx = MatchContext::for_run(tmp.path())
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_home_dir(tmp.path());
    let url = "http://127.0.0.1:52341/status";
    let target = RunListenerTarget::from_url(&parse_url_target(url)).unwrap();
    let ctx = ctx.with_local_service_targets([(target, LocalServiceClass::Project)]);
    let matrix = shipped_matrix();
    let call = ToolCall::Bash {
        command: format!("curl -q {url}"),
    };
    for (fact, action) in [
        (None, "net.request.local.project"),
        (Some("risky"), "net.request.local.service"),
        (Some("control"), "net.request.local.control"),
        (Some("tamma"), "net.request.local.tamma"),
    ] {
        let mut input = ctx.clone();
        if let Some(fact) = fact {
            input.facts.set("local.service", fact);
        }
        let result = classify_call_with_map(
            matrix,
            &input,
            &call,
            CommandMap::builtin_ref(),
            &ShippedLevels,
        );
        assert_eq!(result.action_id, action, "{fact:?}");
        assert_eq!(result.level, matrix.action_by_id(action).unwrap().level);
    }
}

#[test]
fn a_relay_listener_on_a_registered_service_port_inherits_only_a_control_plane_classification() {
    use risky_services::{classify_tcp_listener, ListenerFacts};
    let endpoints = TammaEndpoints::default();
    for entry in RISKY_SERVICES {
        for port in entry.ports.iter().map(|r| r.start) {
            let listed = match_risky_by_port(port).unwrap();
            let facts = ListenerFacts {
                port,
                exe_name: Some("ssh"),
                descends_from_agent: false,
                descends_from_daemon: false,
                started_after_run: None,
                started_before_run: None,
                same_uid: None,
                cwd_in_run_or_scratch: false,
                cwd_in_project_or_worktree: false,
            };
            let expected = if listed.run_owned_ok {
                (LocalServiceClass::Unidentified, Some("relay"))
            } else {
                (LocalServiceClass::Control, Some(listed.id))
            };
            assert_eq!(
                classify_tcp_listener(&facts, &endpoints),
                expected,
                "{port}"
            );
        }
    }
}
