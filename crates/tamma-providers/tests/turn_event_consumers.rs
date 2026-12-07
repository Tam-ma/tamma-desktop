//! Events delivered by the adapter to the turn host, quota view, and retry gate.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use std::sync::Arc;
use tamma_providers::driver::{CollectingSink, TurnEvent, TurnExecutionContext};
use tamma_providers::handoff::SuppliedContext;
use tamma_providers::limits::{status, LimitState};
use tamma_providers::usage::UsageState;

#[test]
fn streamed_limit_and_tool_events_reach_their_separate_consumers() {
    let sink = Arc::new(CollectingSink::new());
    let turn = TurnExecutionContext::new(sink.clone());
    let event = TurnEvent::RateLimitObserved {
        status: "rejected".into(),
        window_id: Some("weekly".into()),
        resets_at_ms: Some(100),
        utilization: None,
    };
    turn.sink.on_event(event.clone());
    assert!(!turn.saw_tool_activity());
    let mut state = UsageState::new(1);
    state.observe_rate_limits(&turn.take_rate_limits(), 10);
    let view = status(&state, &[], 10);
    assert_eq!(
        (view.state, view.window.as_deref(), view.resets_at_ms),
        (LimitState::Out, Some("weekly"), Some(100))
    );
    assert!(turn.take_rate_limits().is_empty());
    let completed = TurnEvent::ToolCallCompleted {
        call_id: "call".into(),
        output: "result".into(),
        is_error: false,
        exit_code: None,
    };
    turn.sink.on_event(completed.clone());
    assert!(turn.saw_tool_activity());
    assert!(turn.take_tool_activity());
    assert!(!turn.take_tool_activity());
    assert_eq!(sink.events(), [event, completed]);
}

#[test]
fn combining_supplied_context_keeps_each_distinct_source_in_the_next_prompt() {
    let previous = SuppliedContext {
        summary: Some("previous summary".into()),
        conversation: Some("shared excerpt".into()),
        findings: vec!["earlier finding".into()],
        ..Default::default()
    };
    let current = SuppliedContext {
        summary: Some("current summary".into()),
        conversation: Some("shared excerpt".into()),
        work_state: Some("in progress".into()),
        findings: vec!["later finding".into()],
        ..Default::default()
    };
    let prompt = current.with_previous(previous).framed();
    assert!(prompt.contains("current summary\nprevious summary"));
    assert_eq!(prompt.matches("shared excerpt").count(), 1);
    for text in [
        "in progress",
        "Finding: earlier finding",
        "Finding: later finding",
    ] {
        assert!(prompt.contains(text));
    }
}

#[test]
fn shell_session_decisions_reach_each_wire_as_one_time_permission() {
    use serde_json::json;
    use tamma_providers::approvals::narrow_session_grant;
    use tamma_providers::driver::{ApprovalDecision, ApprovalRequest};
    use tamma_providers::drivers::{acp::acp_permission_outcome, codex::codex_decision};
    let options = json!([
        {"optionId":"one","kind":"allow_once"},
        {"optionId":"many","kind":"allow_always"},
        {"optionId":"no","kind":"reject_once"}
    ]);
    for tool in ["Bash", "Read"] {
        let input = if tool == "Bash" {
            json!({"command":"pwd"})
        } else {
            json!({"file_path":"fixture.txt"})
        };
        let req: ApprovalRequest =
            serde_json::from_value(json!({"request_id":"fixture","tool_name":tool,"input":input}))
                .unwrap();
        for decision in [
            ApprovalDecision::AllowOnce,
            ApprovalDecision::AllowSession,
            ApprovalDecision::deny("fixture"),
        ] {
            let (acp, codex) = match &decision {
                ApprovalDecision::Deny { .. } => ("no", "decline"),
                ApprovalDecision::AllowSession if tool == "Read" => ("many", "acceptForSession"),
                ApprovalDecision::AllowOnce | ApprovalDecision::AllowSession => ("one", "accept"),
            };
            let outbound = narrow_session_grant(&req, decision);
            assert_eq!(
                acp_permission_outcome(&options, &outbound)["outcome"]["optionId"],
                acp
            );
            assert_eq!(codex_decision(&outbound), codex);
        }
    }
}

#[test]
fn both_stdio_readers_deliver_frames_after_a_partial_line_at_eof() {
    use tamma_providers::drivers::{codex, extra_harnesses};
    let input = b"{\"seq\":1}\r\n{\"seq\":2}";
    for rx in [
        codex::spawn_line_reader(&input[..]),
        extra_harnesses::spawn_line_reader(&input[..]),
    ] {
        let sequence: Vec<_> = rx
            .into_iter()
            .map(|s| {
                serde_json::from_str::<serde_json::Value>(&s).unwrap()["seq"]
                    .as_u64()
                    .unwrap()
            })
            .collect();
        assert_eq!(sequence, [1, 2]);
    }
}

#[test]
fn unreported_and_zero_token_fields_survive_record_serialization() {
    use serde_json::json;
    use tamma_providers::turn_usage::TokenCount;
    for (wire, value) in [
        (json!(null), None),
        (json!("not_reported"), None),
        (json!(0), Some(0)),
        (json!(u64::MAX), Some(u64::MAX)),
    ] {
        let count: TokenCount = serde_json::from_value(wire).unwrap();
        assert_eq!(count.get(), value);
        assert_eq!(
            serde_json::to_value(count).unwrap(),
            value.map_or(json!("not_reported"), |n| json!(n))
        );
    }
    for invalid in [json!(-1), json!(0.5), json!("0"), json!({})] {
        assert!(serde_json::from_value::<TokenCount>(invalid).is_err());
    }
}

#[test]
fn host_and_adapter_share_the_same_cancel_signal_and_process_anchor() {
    use tamma_providers::driver::TurnControl;
    use tamma_providers::run_ports::TurnAnchorSlot;
    use tokio_util::sync::CancellationToken;
    let token = CancellationToken::new();
    let ctrl = TurnControl::from_token(token.clone());
    assert!(!ctrl.is_cancelled());
    token.cancel();
    assert!(ctrl.is_cancelled());
    let slot = TurnAnchorSlot::new();
    let turn =
        TurnExecutionContext::new(Arc::new(CollectingSink::new())).with_agent_anchor(slot.clone());
    assert!(turn.agent_anchor().is_none());
    assert!(turn.sandbox_controller().receipt().is_none());
    turn.record_agent_pid(std::process::id());
    let anchor = slot.get().unwrap();
    assert_eq!(anchor.pid, std::process::id());
    assert_eq!(turn.agent_anchor(), Some(anchor));
}

#[test]
fn diagnostic_and_reviewer_codes_keep_their_wire_spellings() {
    use tamma_providers::roles::ReviewerIndependence;
    use tamma_providers::run_ports::{IdentBackend, IdentResult};
    use tamma_providers::shell_git_guard::Blocked;
    macro_rules! check_codes {
        ($name:ident, $method:ident, $( $variant:ident $(( $field:literal ))? => $wire:literal ),+ $(,)?) => {{
            let cases = [$($name::$variant $(($field))?),+];
            for case in cases {
                let expected = match case { $($name::$variant $((check_codes!(@field $field)))? => $wire),+ };
                assert_eq!(case.$method(), expected);
            }
        }};
        (@field $unused:literal) => { _ };
    }
    check_codes!(IdentBackend, as_str, Libproc => "libproc", Procfs => "procfs", Lsof => "lsof", TcpTable => "tcp_table", None => "none");
    check_codes!(IdentResult, as_str, Ok => "ok", Timeout => "timeout", Denied => "denied", NoListener => "no_listener", Error => "error");
    check_codes!(ReviewerIndependence, wire, CrossProvider => "cross_provider", CrossModel => "cross_model", FreshSession => "fresh_session", WeakFallback => "weak_fallback");
    check_codes!(Blocked, code, SecretStaged(1) => "secret_staged", SecretPushed(2) => "secret_pushed", Unreadable => "unreadable", CheckFailed => "check_failed");
}

#[test]
fn reset_time_labels_use_the_captured_offset_across_midnight() {
    use tamma_providers::limits::{capture_local_offset, local_time_label, set_local_offset_secs};
    capture_local_offset();
    for (offset, expected) in [
        (3600, "Jan 1 01:00"),
        (-3600, "Dec 31 23:00"),
        (0, "Jan 1 00:00"),
    ] {
        set_local_offset_secs(offset);
        assert_eq!(local_time_label(0), expected);
    }
}

#[test]
fn tool_lookup_deduplicates_every_result_for_the_supplied_path() {
    use tamma_providers::detect::{
        log_lookup, log_tool_lookup, resolve_executable_in_env, search_dirs, LOGGED_TOOLS,
    };
    let dir = tempfile::tempdir().unwrap();
    let env = vec![("PATH".into(), dir.path().to_string_lossy().into_owned())];
    use tamma_providers::detect::HostOs;
    let host = match HostOs::current() {
        HostOs::Windows => "windows",
        HostOs::MacOs => "macos",
        HostOs::Linux => "linux",
    };
    if cfg!(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux"
    )) {
        assert_eq!(host, std::env::consts::OS);
    }
    let searched = search_dirs(&env, cfg!(windows));
    log_tool_lookup(&env);
    for tool in LOGGED_TOOLS {
        let resolved = resolve_executable_in_env(tool, &env, cfg!(windows));
        assert!(
            !log_lookup(tool, "", resolved.as_deref(), &searched),
            "{tool}"
        );
    }
}

#[test]
fn unused_run_folders_have_no_attributed_ports() {
    use tamma_providers::{own_scope, run_ports};
    let dir = tempfile::tempdir().unwrap();
    let root = own_scope::resolved(dir.path());
    let scratch = root.join("unused");
    assert!(run_ports::listening(&root, Some(&scratch)).is_empty());
}
