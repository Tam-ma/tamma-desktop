use super::*;
use crate::drivers::agy_updates::{HintSource, Listed};

#[test]
fn update_status_distinguishes_an_unread_hint_from_a_completed_empty_lookup() {
    for (listed, read, latest, source, newer) in [
        (None, false, None, None, false),
        (Some(None), true, None, None, false),
        (
            Some(Some(Listed {
                version: "1.9.9".into(),
                source: HintSource::Changelog,
            })),
            true,
            Some("1.9.9"),
            Some("changelog"),
            false,
        ),
        (
            Some(Some(Listed {
                version: "1.10.1".into(),
                source: HintSource::Updater,
            })),
            true,
            Some("1.10.1"),
            Some("updater"),
            true,
        ),
    ] {
        let view = ProviderHub::agy_hint_json(Some("1.10.0".into()), listed);
        assert_eq!(
            view,
            json!({"installed":"1.10.0","hint_read":read,"latest_listed":latest,"listed_source":source,"newer_listed":newer})
        );
    }
}

#[test]
fn suspended_routes_explain_each_exclusion_and_only_watch_accounts_that_can_recover() {
    use Exclusion::*;
    let exclusions = vec![
        UnknownInstance,
        Removed,
        Disabled,
        SignOutPending,
        AuthRequired,
        UnknownDriver,
        RoleDenied {
            role: "reviewer".into(),
        },
        ModelNotServed,
        TierIncompatible {
            required: None,
            actual: Some("large".into()),
        },
        QuotaExhausted {
            window: Some("daily".into()),
            resets_at_ms: Some(4000),
        },
        OverThreshold {
            used_pct: 96.,
            threshold_pct: 95.,
        },
        CircuitOpen { until_ms: 8000 },
        BudgetDenied {
            detail: "limit".into(),
        },
        ActiveSubscriptionHasQuota {
            vendor: "fixture".into(),
        },
        RestrictionsUnenforced,
        CannotRun {
            code: "fixture".into(),
        },
        ContextTooSmall {
            needed_tokens: 50_000,
            window_tokens: 8_192,
        },
        ModelUnavailable { until_ms: 9000 },
    ];
    let mut watched = Vec::new();
    let decisions = exclusions
        .into_iter()
        .enumerate()
        .map(|(i, e)| {
            let id = format!("account-{i}");
            let next = match &e {
                QuotaExhausted { resets_at_ms, .. } => *resets_at_ms,
                CircuitOpen { until_ms } => Some(*until_ms),
                _ => None,
            };
            if next.is_some() {
                watched.push(id.clone());
            }
            CandidateDecision {
                instance_id: id,
                model: "m".into(),
                position: i,
                tier: None,
                eligible: false,
                exclusions: vec![e],
                next_eligible_at_ms: next,
                recovery_trial: false,
            }
        })
        .collect::<Vec<_>>();
    let suspended = suspension("all_candidates_unavailable", "team", &decisions, None, 100);
    assert_eq!(suspended.waiting_on, watched);
    assert_eq!(suspended.next_eligible_at_ms, Some(4000));
    for row in &decisions {
        let detail = match &row.exclusions[0] {
            UnknownInstance => "unknown_instance",
            Removed => "removed",
            Disabled => "disabled",
            SignOutPending => "sign_out_pending",
            AuthRequired => "auth_required",
            UnknownDriver => "unknown_driver",
            RoleDenied { .. } => "denied for `reviewer`",
            ModelNotServed => "model_not_served",
            TierIncompatible { .. } => "outside compatible tier (untiered)",
            QuotaExhausted { .. } => "quota exhausted (daily)",
            OverThreshold { .. } => "96% used",
            CircuitOpen { .. } => "cooling down until",
            BudgetDenied { .. } => "budget veto: limit",
            ActiveSubscriptionHasQuota { .. } => "the active fixture subscription",
            RestrictionsUnenforced => "cannot enforce",
            CannotRun { .. } => "cannot_run",
            ContextTooSmall { .. } => "the prompt needs about 50000 tokens; its context holds 8192",
            ModelUnavailable { .. } => "model unavailable until",
        };
        assert!(
            suspended
                .detail
                .contains(&format!("{} / m: {detail}", row.instance_id)),
            "{detail}"
        );
    }
}

#[test]
fn old_roleless_orders_publish_the_inherited_rankings_once() {
    let entry = json!([{"instance_id":"work","model":"fixture"}]);
    let mut chains: ChainConfig = serde_json::from_value(json!({
        "revision":4, "tiers":{}, "chains":{
            "global":{"id":"global","scope":{},"entries":entry},
            "local":{"id":"local","scope":{"project":"sample"},"entries":entry}
        }
    }))
    .unwrap();
    let events = ProviderHub::set_up_roles(&mut chains);
    let (notice, updates) = events.split_last().unwrap();
    assert_eq!(notice.event_type, ev::ROLES_SET_UP);
    assert_eq!(notice.payload["revision"], 5);
    assert_eq!(notice.payload["unusedProjectOrders"], json!(["sample"]));
    assert_eq!(notice.payload["chains"], updates.len());
    assert!(!updates.is_empty());
    for update in updates {
        assert_eq!(update.event_type, ev::CHAIN_UPDATED);
        let chain = &update.payload["chain"];
        let req: RoutingRequest =
            serde_json::from_value(json!({"role":chain["scope"]["role"],"project":"sample"}))
                .unwrap();
        let resolved = chains.resolve(&req).unwrap();
        assert_eq!(resolved.id, update.payload["chainId"].as_str().unwrap());
        assert_eq!(
            serde_json::to_value(&resolved.entries).unwrap(),
            chain["entries"]
        );
        assert_eq!(resolved.entries[0].model, "fixture");
    }
    let mut persisted: ChainConfig =
        serde_json::from_value(serde_json::to_value(chains).unwrap()).unwrap();
    assert_eq!(persisted.roles_setup_unused_projects, ["sample"]);
    assert!(ProviderHub::set_up_roles(&mut persisted).is_empty());
    assert_eq!(persisted.revision, 5);
}

#[test]
fn removing_an_account_scrubs_only_its_rules_redemptions_and_waiting_routes() {
    let mut state = HubState::default();
    let removed = state
        .registry
        .create(
            serde_json::from_value(json!({
                "instance_id":"Work","driver":"codex"
            }))
            .unwrap(),
            1,
        )
        .unwrap()
        .clone();
    let rules = json!({
        "allow":["OpenAI/default#WORK#default","OpenAI/m#backup","OpenAI"],
        "deny":["OpenAI/m#Work","OpenAI/default#backup#default"]
    });
    state.chains = serde_json::from_value(json!({
        "revision":6,"tiers":{}, "default_policy":{"role_models":rules},
        "chains":{"team":{"id":"team","policy":{"role_models":rules},
            "entries":[{"instance_id":"work","model":"m"},{"instance_id":"backup","model":"m"}]}}
    }))
    .unwrap();
    for id in ["WORK", "backup"] {
        state.credits.insert(
            serde_json::from_value(json!({
                "command_id":id,"instance_id":id,"credit_id":"reset","credential_generation":1,
                "status":"uncertain","dispatched":true,"requested_at_ms":2
            }))
            .unwrap(),
        );
        let pick = json!({"instance_id":id,"model":"m","position":0});
        state.routes.insert(id.into(), serde_json::from_value(json!({
            "workflow_id":id,"chain_id":"team","chain_revision":6,"task":"test","request":{},
            "current":pick,"manual_model":true,"via_failover":true,"review_authors":["work","backup"],
            "suspended":{"decisions":[],"reason":"switch_offered","detail":"fixture","at_ms":3,
                "proposed":pick,"waiting_on":["work","backup"]}
        })).unwrap());
    }
    let events = state.forget_account(&removed);
    let persisted: HubState =
        serde_json::from_value(serde_json::to_value(&state).unwrap()).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].payload["chain"],
        serde_json::to_value(&persisted.chains.chains["team"]).unwrap()
    );
    assert_eq!(events[0].payload["revision"], 7);
    let chain = &persisted.chains.chains["team"];
    assert_eq!(chain.entries.len(), 1);
    assert_eq!(chain.entries[0].instance_id, "backup");
    for rules in [
        &chain.policy.role_models,
        &persisted.chains.default_policy.role_models,
    ] {
        let rules = rules.as_ref().unwrap();
        assert_eq!(rules.allow, ["OpenAI/m#backup", "OpenAI"]);
        assert_eq!(rules.deny, ["OpenAI/default#backup#default"]);
    }
    for (id, route) in &persisted.routes {
        let retained = id == "backup";
        assert_eq!(route.current.is_some(), retained);
        assert_eq!(route.manual_model, retained);
        assert_eq!(route.via_failover, retained);
        assert_eq!(
            route.review_authors,
            [
                format!("removed:{}", removed.instance_nonce),
                "backup".into()
            ]
        );
        let waiting = route.suspended.as_ref().unwrap();
        assert_eq!(waiting.waiting_on, ["backup"]);
        assert_eq!(waiting.proposed.is_some(), retained);
        assert_eq!(persisted.credits.blocking(id, "reset").is_some(), retained);
    }
}

#[test]
fn approval_and_offer_notices_name_the_candidate_even_when_selection_is_absent() {
    let selection = Selection {
        instance_id: "backup".into(),
        model: "m".into(),
        position: 0,
        tier: None,
    };
    for (reason, no_selection) in [
        ("approval_required", "a target"),
        (SWITCH_OFFERED, "the next account"),
    ] {
        for pick in [None, Some(selection.clone())] {
            let expected = if pick.is_some() {
                "`backup`"
            } else {
                no_selection
            };
            let view = suspension(reason, "team", &[], pick.clone(), 3);
            assert!(view.detail.contains(expected), "{}", view.detail);
            assert_eq!(view.proposed, pick);
            assert!(view.waiting_on.is_empty());
        }
    }
}

#[test]
fn routing_request_carries_the_default_chat_role_and_work_id() {
    for (role, expected) in [(None, "orchestrator"), (Some("reviewer"), "reviewer")] {
        let spec: RouteSpec = serde_json::from_value(
            json!({"workflow_id":"workflow","role":role,"project_id":"project"}),
        )
        .unwrap();
        let req = spec.request();
        assert_eq!(req.work_id.as_deref(), Some("workflow"));
        assert_eq!(req.project.as_deref(), Some("project"));
        assert_eq!(req.role.as_deref(), Some(expected));
    }
}

/// P0 #1: every shape of a reply with nothing to read is empty (#540, round 3), and a reply
/// with anything to read is not.
#[test]
fn a_reply_with_nothing_to_read_is_contentless_in_every_shape() {
    for empty in [
        "",
        " \n\t ",
        "{}",
        "[]",
        "null",
        "```",
        "```\n```",
        "```text\n```",
        "\u{200B}",
        "\u{FEFF}",
        "\u{200B}\u{200C}\u{200D}\u{2060}",
        "[\"\"]",
        "[null]",
        "{\"result\":\"\"}",
        "{\"text\":\"\"}",
        "[{\"type\":\"text\",\"text\":\"\"}]",
        "<think></think>",
        "<think> \n </think>\n```\n```",
        "```json\n{\"result\": \"  \"}\n```",
        "{\"content\":[{\"type\":\"text\",\"text\":\"\"}]}",
        // A fenced block of only whitespace: the fences are all it says.
        "```\n   \n```",
        "~~~\n~~~",
        "~~~python\n~~~",
        "<THINK></THINK>",
        "<thinking>\n</thinking>",
        "<Thinking> </Thinking><think></think>",
        "\u{200E}\u{00AD}\u{180E}",
        "\u{200F}\u{061C}\u{202A}\u{202B}\u{202C}\u{202D}\u{202E}",
        "\u{2066}\u{2067}\u{2068}\u{2069}\u{2061}\u{2062}\u{2063}\u{2064}",
        "\u{034F}\u{115F}\u{1160}\u{3164}\u{FFA0}\u{2800}",
        // Text holders with no text in them.
        "{\"content\":[]}",
        "[{\"content\":[]}]",
        "{\"result\":{\"content\":[]}}",
        "{\"text\":null}",
        "{\"result\":null}",
        "{\"content\":null,\"type\":\"text\"}",
        "{\"type\":\"text\"}",
        "{\"content\":{}}",
        // Terminal escapes and control characters.
        "\u{1b}[0m",
        "\u{1b}[1;32m\u{1b}[0m\n",
        "\u{0}",
        "\u{1b}\u{7}\u{7f}",
        // A window title (OSC) and a charset reset.
        "\u{1b}]0;window title\u{7}",
        "\u{1b}]2;title\u{1b}\\\u{1b}[0m",
        "\u{1b}(B\u{1b}[m",
        // Nested empty think blocks.
        "<think><think> </think></think>",
        "<thinking><think></think>\n</thinking>",
        "{\"result\":{\"text\":\" \"}}",
    ] {
        assert!(contentless(empty), "{empty:?} has nothing to read");
    }
    for real in [
        "Done.",
        "0",
        "false",
        "{\"result\":\"ok\"}",
        "[{\"type\":\"text\",\"text\":\"Fixed it.\"}]",
        "```rust\nfn main() {}\n```",
        "<think>plan</think>",
        "<think></think>Done.",
        "<think>unclosed",
        "\u{200B}ok",
        // A structured answer of "none" is read by the caller (a panel member's review).
        "{\"verdict\":null,\"findings\":[]}",
        "{\"verdict\":null}",
        "{\"findings\":[]}",
        // `{}` in a named field is an answer, as `[]` is.
        "{\"issues\":{}}",
        "{\"issues\":[]}",
        "\u{1b}[1mDone\u{1b}[0m",
        // A CSI cut short keeps the text after it.
        "\u{1b}[日本語",
        "\u{1b}[ ご確認ください",
        "\u{1b}[12\n中文回复",
        "\u{1b}[日",
        // A charset designation ends in an ASCII byte; other text after `ESC (` is kept.
        "\u{1b}(日",
        "\u{1b}(😀",
        "\u{1b})日本語",
        // An OSC with no end on its line is text.
        "\u{1b}]0;not a title",
        "<think><think>plan</think></think>",
        // A `type` field alone is something to read; only a text part's tag is not.
        "{\"type\":\"bug\"}",
        // A fence with code on the same line is content.
        "```ls -la```",
        "```json {\"a\":1}```",
        "~~~ls~~~",
        "<think> </think>Done.",
        "<thinking>why</thinking>",
    ] {
        assert!(!contentless(real), "{real:?} has something to read");
    }
}

/// The prompt estimate rounds up: four ASCII characters a token, and a token for every other
/// character, so CJK text is never under-counted.
#[test]
fn the_prompt_estimate_rounds_toward_more_tokens() {
    assert_eq!(estimate_tokens(""), 1);
    assert_eq!(estimate_tokens("abcd"), 1);
    assert_eq!(estimate_tokens("abcde"), 2);
    assert_eq!(estimate_tokens("你好世界"), 4);
    assert_eq!(estimate_tokens("ab你好"), 3);
    assert_eq!(estimate_tokens(&"x".repeat(40_000)), 10_000);
}

/// Every format character, control character (other than whitespace) and blank character is
/// invisible, alone or around whitespace; a visible character next to one is still read.
#[test]
fn every_invisible_character_is_taken_out() {
    let mut all: Vec<char> = FORMAT_CHARS
        .iter()
        .flat_map(|(lo, hi)| *lo..=*hi)
        .chain(BLANK_CHARS.iter().copied())
        .collect();
    all.extend(
        (0u32..0x20)
            .chain(0x7f..0xa0)
            .filter_map(char::from_u32)
            .filter(|c| !c.is_whitespace()),
    );
    assert!(all.len() > 150, "{}", all.len());
    for c in all {
        assert!(contentless(&c.to_string()), "U+{:04X}", c as u32);
        assert!(contentless(&format!(" {c}\n{c} ")), "U+{:04X}", c as u32);
        assert!(!contentless(&format!("{c}ok")), "U+{:04X}", c as u32);
    }
}

/// Stripping is one pass: tens of thousands of think blocks or escapes, as a looping model
/// can produce, are read in well under a second each.
#[test]
fn stripping_a_looping_reply_is_linear() {
    let n = 20_000;
    let cases = [
        ("<think></think>".repeat(n), true),
        (format!("{}</think>", "<think>".repeat(n)), false),
        (format!("{}x", "</think>".repeat(n)), false),
        ("\u{1b}]0;".repeat(n), false),
        ("\u{1b}[".repeat(n), true),
        (
            format!("{}{}", "<think>".repeat(n), "</think>".repeat(n)),
            true,
        ),
        // Terminated OSCs on one line, each ended by BEL or by `ESC \`.
        ("\u{1b}]0;x\u{7}".repeat(50_000), true),
        ("\u{1b}]0;x\u{1b}\\".repeat(50_000), true),
    ];
    for (text, empty) in cases {
        let started = std::time::Instant::now();
        assert_eq!(contentless(&text), empty, "{}", &text[..20]);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "{} took {:?}",
            &text[..20],
            started.elapsed()
        );
    }
}

#[test]
fn a_charset_designation_ends_in_an_ascii_byte() {
    let visible = |text: &str| -> String {
        super::without_ansi_escapes(text)
            .chars()
            .filter(|c| !super::invisible(*c))
            .collect()
    };
    assert_eq!(visible("\u{1b}(B\u{1b})0done"), "done");
    for (text, kept) in [
        ("\u{1b}(日", "(日"),
        ("\u{1b}(😀", "(😀"),
        ("\u{1b})日本語", ")日本語"),
        ("\u{1b}[日", "日"),
    ] {
        assert_eq!(visible(text), kept, "{text:?}");
    }
}
