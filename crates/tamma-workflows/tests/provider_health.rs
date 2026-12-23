//! Provider problems reach the person as the Orchestrator's normal chat message, in the
//! project they last wrote in, saying what Tamma does about it, and never twice for the same
//! account state.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::json;
use tamma_providers::health::{AccountHealth, HealthIssue, NamedAccount};
use tamma_workflows::ports::ChatReply;
use tamma_workflows::provider_health::{ProviderNotice, ToldNotice, WorkStop};
use tamma_workflows::Workflows;

fn named(id: &str) -> NamedAccount {
    NamedAccount {
        account_id: id.into(),
        provider: id.split('-').next().unwrap().into(),
        account: id.into(),
    }
}

fn kimi_out() -> AccountHealth {
    AccountHealth {
        account: named("kimi-code"),
        enabled: true,
        issue: Some(HealthIssue::Out),
        code: None,
        resets_at_ms: Some(1_797_620_400_000),
        other_ready: false,
    }
}

fn out() -> ProviderNotice {
    ProviderNotice::issue(&kimi_out(), HealthIssue::Out)
}

fn chat(h: &Harness, wf: &Workflows, project: &str) {
    h.chat.push(ChatReply {
        models: Default::default(),
        text: "Sure.".into(),
        tool_calls: Vec::new(),
        provider_instance_id: Some("scripted".into()),
        output_tokens: 3,
    });
    wf.orc_chat(
        json!({"text": "hello", "project_id": project}),
        "local:test",
    )
    .unwrap();
}

fn health_messages(h: &Harness) -> Vec<serde_json::Value> {
    h.events_of("ORC.MESSAGE.APPENDED")
        .into_iter()
        .filter(|m| m["kind"] == "provider.health")
        .collect()
}

#[test]
fn nothing_is_posted_before_the_person_has_chatted() {
    let h = Harness::new();
    let wf = h.open();
    assert_eq!(wf.post_provider_notice(&out()).unwrap(), None);
    assert!(health_messages(&h).is_empty());
}

#[test]
fn the_notice_goes_to_the_chat_the_person_last_used_and_names_where_work_moved() {
    tamma_providers::limits::set_local_offset_secs(0);
    let h = Harness::new();
    let wf = h.open();
    chat(&h, &wf, "proj-old");
    chat(&h, &wf, "proj-now");
    let id = wf
        .post_provider_notice(&ProviderNotice::MovedOff {
            account: named("kimi-code"),
            issue: WorkStop::Out,
            code: None,
            resets_at_ms: Some(1_797_620_400_000),
            to: named("claude-msd"),
            model: "sonnet".into(),
            role: "reviewer".into(),
            chain: "reviewer-ranking".into(),
        })
        .unwrap()
        .expect("posted");
    let msgs = health_messages(&h);
    assert_eq!(msgs.len(), 1, "one place, not every project: {msgs:?}");
    let m = &msgs[0];
    assert_eq!(m["projectId"], "proj-now");
    assert_eq!(m["author"], "orc");
    assert_eq!(m["messageId"], id.as_str());
    assert_eq!(
        m["text"],
        "kimi-code is out until Dec 18 19:00; I'll use claude-msd (sonnet) for reviewer steps meanwhile."
    );
    assert_eq!(m["providerHealth"]["event"], "out");
    assert_eq!(m["providerHealth"]["to"]["accountId"], "claude-msd");
    assert_eq!(m["providerHealth"]["toModel"], "sonnet");
    assert_eq!(m["providerHealth"]["role"], "reviewer");
    assert_eq!(
        wf.provider_notice_last("KIMI-CODE").unwrap().as_deref(),
        Some("out:moved:reviewer:claude-msd:sonnet")
    );
}

#[test]
fn the_same_state_is_never_reported_twice_in_a_row() {
    let h = Harness::new();
    let wf = h.open();
    chat(&h, &wf, "proj");
    assert!(wf.post_provider_notice(&out()).unwrap().is_some());
    let ready = ProviderNotice::issue(
        &AccountHealth {
            other_ready: true,
            ..kimi_out()
        },
        HealthIssue::Out,
    );
    assert!(wf.post_provider_notice(&ready).unwrap().is_none());
    let back = ProviderNotice::Back {
        account: named("kimi-code"),
        switched_back: true,
    };
    assert!(wf.post_provider_notice(&back).unwrap().is_some());
    assert!(wf.post_provider_notice(&back).unwrap().is_none());
    // Out again after it was back: news.
    assert!(wf.post_provider_notice(&out()).unwrap().is_some());
    let texts: Vec<_> = health_messages(&h)
        .iter()
        .map(|m| m["text"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(texts.len(), 3, "{texts:?}");
    assert_eq!(texts[1], "kimi-code is back; switching back to it.");
    assert!(
        texts[0].contains("no other ranked account is ready"),
        "{texts:?}"
    );
}

#[test]
fn the_dedupe_survives_a_restart() {
    let h = Harness::new();
    {
        let wf = h.open();
        chat(&h, &wf, "proj");
        assert!(wf.post_provider_notice(&out()).unwrap().is_some());
    }
    let wf = h.open();
    assert!(wf.post_provider_notice(&out()).unwrap().is_none());
    assert_eq!(health_messages(&h).len(), 1);
}

#[test]
fn every_notice_told_is_kept_for_a_restart_in_order_with_its_ranking() {
    let h = Harness::new();
    let wf = h.open();
    assert!(wf.provider_notice_states().unwrap().is_empty());
    chat(&h, &wf, "proj");
    assert!(wf.post_provider_notice(&out()).unwrap().is_some());
    let back = ProviderNotice::Back {
        account: named("kimi-code"),
        switched_back: false,
    };
    assert!(wf.post_provider_notice(&back).unwrap().is_some());
    let gemini = ProviderNotice::issue(
        &AccountHealth {
            account: named("gemini-ultra"),
            enabled: true,
            issue: Some(HealthIssue::Unreachable),
            code: None,
            resets_at_ms: None,
            other_ready: false,
        },
        HealthIssue::Unreachable,
    );
    assert!(wf.post_provider_notice(&gemini).unwrap().is_some());
    let model_out = ProviderNotice::ModelOut {
        account: named("claude"),
        from_model: "sonnet".into(),
        resets_at_ms: Some(1_797_620_400_000),
        to: named("claude"),
        to_model: "opus".into(),
        role: "reviewer".into(),
        chain: "shop-reviewers".into(),
    };
    assert!(wf.post_provider_notice(&model_out).unwrap().is_some());
    let wf = h.open();
    let told = |id: &str, state: &str, chain: Option<&str>, resets: Option<i64>| ToldNotice {
        account_id: id.into(),
        state: state.into(),
        chain: chain.map(str::to_owned),
        resets_at_ms: resets,
    };
    assert_eq!(
        wf.provider_notice_states().unwrap(),
        vec![
            told("kimi-code", "out", None, Some(1_797_620_400_000)),
            told("kimi-code", "back", None, None),
            told("gemini-ultra", "unreachable", None, None),
            told(
                "claude",
                "model_out:sonnet:reviewer:claude:opus",
                Some("shop-reviewers"),
                Some(1_797_620_400_000)
            ),
        ]
    );
}

#[test]
fn restrictions_skipped_posts_plain_notice_and_dedupes_across_roles() {
    let h = Harness::new();
    let wf = h.open();
    chat(&h, &wf, "proj");
    let planner = ProviderNotice::RestrictionsSkipped {
        from: named("codex"),
        from_model: "gpt-6.2-astra".into(),
        to: named("claude-Hamza"),
        to_model: "opus".into(),
        role: "planner".into(),
    };
    let implementer = ProviderNotice::RestrictionsSkipped {
        from: named("codex"),
        from_model: "gpt-6.2-astra".into(),
        to: named("claude-Hamza"),
        to_model: "opus".into(),
        role: "implementer".into(),
    };
    assert!(wf.post_provider_notice(&planner).unwrap().is_some());
    // Same skipped account+model -> same fallback account+model doesn't spam a second message.
    assert!(wf.post_provider_notice(&implementer).unwrap().is_none());

    // Changing the destination model on the same fallback account (e.g. Opus -> Sonnet -> Opus)
    // MUST notify on each real change while deduping consecutive identical destinations.
    let sonnet = ProviderNotice::RestrictionsSkipped {
        from: named("codex"),
        from_model: "gpt-6.2-astra".into(),
        to: named("claude-Hamza"),
        to_model: "sonnet".into(),
        role: "tester".into(),
    };
    assert!(wf.post_provider_notice(&sonnet).unwrap().is_some());
    assert!(wf.post_provider_notice(&sonnet).unwrap().is_none());
    let back_to_opus = ProviderNotice::RestrictionsSkipped {
        from: named("codex"),
        from_model: "gpt-6.2-astra".into(),
        to: named("claude-Hamza"),
        to_model: "opus".into(),
        role: "repairer".into(),
    };
    assert!(wf.post_provider_notice(&back_to_opus).unwrap().is_some());

    let msgs = health_messages(&h);
    assert_eq!(msgs.len(), 3, "{msgs:?}");
    let text = msgs[0]["text"].as_str().unwrap();
    assert!(text.contains("codex (gpt-6.2-astra)"), "{text}");
    assert!(text.contains("planner"), "{text}");
    assert!(text.contains("tool allowlists or turn limits"), "{text}");
    assert!(text.contains("claude-Hamza (opus)"), "{text}");
    assert_eq!(msgs[0]["providerHealth"]["event"], "restrictions_skipped");
    assert_eq!(msgs[0]["providerHealth"]["fromModel"], "gpt-6.2-astra");
    assert_eq!(msgs[0]["providerHealth"]["toModel"], "opus");
    assert_eq!(msgs[0]["providerHealth"]["role"], "planner");

    let text2 = msgs[1]["text"].as_str().unwrap();
    assert!(text2.contains("claude-Hamza (sonnet)"), "{text2}");
    assert_eq!(msgs[1]["providerHealth"]["toModel"], "sonnet");

    let text3 = msgs[2]["text"].as_str().unwrap();
    assert!(text3.contains("claude-Hamza (opus)"), "{text3}");
    assert_eq!(msgs[2]["providerHealth"]["toModel"], "opus");
}

fn model_out(to_model: &str, chain: &str) -> ProviderNotice {
    ProviderNotice::ModelOut {
        account: named("claude"),
        from_model: "sonnet".into(),
        resets_at_ms: Some(1_797_620_400_000),
        to: named("claude"),
        to_model: to_model.into(),
        role: "reviewer".into(),
        chain: chain.into(),
    }
}

#[test]
fn a_move_told_again_is_posted_again_for_the_notifier_decides() {
    let h = Harness::new();
    let wf = h.open();
    chat(&h, &wf, "proj");
    // The same move twice in a row: the notifier found it news again (a new window, or its
    // ranking ran its first choice since), so the store posts it.
    assert!(wf
        .post_provider_notice(&model_out("opus", "shop-reviewers"))
        .unwrap()
        .is_some());
    assert!(wf
        .post_provider_notice(&model_out("opus", "shop-reviewers"))
        .unwrap()
        .is_some());
    assert_eq!(health_messages(&h).len(), 2);
    // An issue is still posted once.
    assert!(wf.post_provider_notice(&out()).unwrap().is_some());
    assert!(wf.post_provider_notice(&out()).unwrap().is_none());
}

#[test]
fn a_restart_reads_each_rankings_last_move_until_it_ran_its_first_choice() {
    let h = Harness::new();
    let wf = h.open();
    chat(&h, &wf, "proj");
    for n in [
        model_out("haiku", "shop-reviewers"),
        model_out("opus", "shop-reviewers"),
        model_out("opus", "blog-reviewers"),
    ] {
        assert!(wf.post_provider_notice(&n).unwrap().is_some());
    }
    let chains = |wf: &Workflows| -> Vec<(Option<String>, String)> {
        wf.provider_notice_states()
            .unwrap()
            .into_iter()
            .map(|t| (t.chain, t.state))
            .collect()
    };
    let opus = "model_out:sonnet:reviewer:claude:opus".to_owned();
    // Only each ranking's last move.
    assert_eq!(
        chains(&h.open()),
        vec![
            (Some("shop-reviewers".into()), opus.clone()),
            (Some("blog-reviewers".into()), opus.clone()),
        ]
    );
    // The shop ranking ran its first choice again: its moves are over, after a restart too.
    wf.provider_moves_ended("shop-reviewers").unwrap();
    let ended = h.events_of("PROVIDER_HEALTH.MOVES.ENDED");
    assert_eq!(ended.len(), 1, "the end of the moves is recorded");
    assert_eq!(ended[0]["chainId"], "shop-reviewers");
    assert!(ended[0]["throughSeq"].as_i64().unwrap() > 0, "{}", ended[0]);
    assert_eq!(
        chains(&h.open()),
        vec![(Some("blog-reviewers".into()), opus.clone())]
    );
    // A move told after that is current again.
    assert!(wf
        .post_provider_notice(&model_out("opus", "shop-reviewers"))
        .unwrap()
        .is_some());
    assert_eq!(
        chains(&h.open()),
        vec![
            (Some("blog-reviewers".into()), opus.clone()),
            (Some("shop-reviewers".into()), opus),
        ]
    );
}

#[test]
fn a_restart_keeps_an_accounts_back_after_its_older_moves() {
    let h = Harness::new();
    let wf = h.open();
    chat(&h, &wf, "proj");
    let moved = ProviderNotice::MovedOff {
        account: named("kimi-code"),
        issue: WorkStop::Out,
        code: None,
        resets_at_ms: None,
        to: named("claude"),
        model: "sonnet".into(),
        role: "reviewer".into(),
        chain: "shop-reviewers".into(),
    };
    let back = ProviderNotice::Back {
        account: named("kimi-code"),
        switched_back: false,
    };
    for n in [&moved, &back, &out()] {
        assert!(wf.post_provider_notice(n).unwrap().is_some());
    }
    // The move, then the "back" that ended it, then the newer issue: in that order.
    let states: Vec<String> = h
        .open()
        .provider_notice_states()
        .unwrap()
        .into_iter()
        .map(|t| t.state)
        .collect();
    assert_eq!(
        states,
        vec!["out:moved:reviewer:claude:sonnet", "back", "out"]
    );
}
