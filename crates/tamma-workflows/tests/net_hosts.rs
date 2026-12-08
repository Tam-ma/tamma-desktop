//! The secret scan's per-project host store (H6): approved hosts, granted and revoked by the
//! person, and the caller-info warn and block lists. Events carry ids and closed codes, never a
//! host.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::{json, Value};
use tamma_decide::netscan::{CallerAsk, CallerAskReason, HostKey, NetHostSource};
use tamma_workflows::net_hosts::DbNetHosts;

const HOST: &str = "api.vendor-one.example";
const OTHER: &str = "hooks.vendor-two.example";

fn grant(wf: &tamma_workflows::Workflows, project: &str, host: &str, port: Value) -> Value {
    wf.governance_hosts_grant(
        json!({"project_id": project, "kind": "secret", "host": host, "port": port,
               "source_request_id": "req-1"}),
        "local:person",
    )
    .unwrap()
}

fn approved(wf: &tamma_workflows::Workflows, project: &str) -> Vec<HostKey> {
    wf.net_hosts_for(project).policy().lists.approved
}

/// No `NET.*` event names a host, a URL or a request id.
fn assert_no_hosts(h: &Harness) {
    for ty in h.event_types() {
        if !ty.starts_with("NET.") {
            continue;
        }
        for payload in h.events_of(&ty) {
            let text = payload.to_string();
            for needle in [HOST, OTHER, "vendor", "example", "req-1", "http"] {
                assert!(!text.contains(needle), "{ty} names {needle}: {text}");
            }
        }
    }
}

#[test]
fn the_person_grants_and_revokes_a_host_per_project_and_port() {
    let h = Harness::new();
    let wf = h.open();
    let first = grant(&wf, "p1", HOST, Value::Null);
    // Granting again keeps the one row.
    assert_eq!(grant(&wf, "p1", &HOST.to_uppercase(), Value::Null), first);
    grant(&wf, "p1", OTHER, json!(8443));
    let keys = approved(&wf, "p1");
    assert!(keys.contains(&HostKey {
        host: HOST.into(),
        port: None
    }));
    assert!(keys.contains(&HostKey {
        host: OTHER.into(),
        port: Some(8443)
    }));
    // Another project shares nothing.
    assert!(approved(&wf, "p2").is_empty());
    let listed = wf
        .governance_hosts_list(json!({"project_id": "p1"}))
        .unwrap();
    assert_eq!(listed["approved"].as_array().unwrap().len(), 2);
    assert_eq!(listed["approved"][0]["source_request_id"], "req-1");

    let granted = h.events_of("NET.HOST.GRANTED");
    assert_eq!(granted.len(), 2, "an idempotent grant records once");
    assert_eq!(granted[0]["kind"], "secret");
    assert_eq!(granted[1]["port_set"], true);

    // Revoke: gone for the next request, the row kept as history.
    let entry = first["entry_id"].clone();
    wf.governance_hosts_revoke(
        json!({"project_id": "p1", "entry_id": entry}),
        "local:person",
    )
    .unwrap();
    assert!(!approved(&wf, "p1").iter().any(|k| k.host == HOST));
    assert_eq!(h.events_of("NET.HOST.REVOKED").len(), 1);
    // Twice, or from another project: not found.
    assert!(wf
        .governance_hosts_revoke(
            json!({"project_id": "p1", "entry_id": entry}),
            "local:person"
        )
        .is_err());
    let second = approved(&wf, "p1");
    assert_eq!(second.len(), 1);
    let other_entry = wf
        .governance_hosts_list(json!({"project_id": "p1"}))
        .unwrap()["approved"][0]["entry_id"]
        .clone();
    assert!(wf
        .governance_hosts_revoke(
            json!({"project_id": "p2", "entry_id": other_entry}),
            "local:person"
        )
        .is_err());
    // Granting again after a revoke is a new row.
    let again = grant(&wf, "p1", HOST, Value::Null);
    assert_ne!(again, first);
    assert_no_hosts(&h);
}

#[test]
fn internal_addresses_ip_literals_and_tamma_cannot_be_approved_for_secrets() {
    let h = Harness::new();
    let wf = h.open();
    for host in [
        "",
        "localhost",
        "127.0.0.1",
        "10.1.2.3",
        "203.0.113.7",
        "[::1]",
        "printer.local",
        "build.internal",
        "10.0.0.1.nip.io",
        "tamma.dev",
        "api.tamma.dev",
        "no-dot",
        "bad host.example",
    ] {
        assert!(
            wf.governance_hosts_grant(
                json!({"project_id": "p", "kind": "secret", "host": host}),
                "local:person"
            )
            .is_err(),
            "{host:?}"
        );
    }
    for raw in [
        json!({"project_id": "p", "kind": "secret", "host": HOST, "port": 0}),
        json!({"project_id": "p", "kind": "secret", "host": HOST, "port": 70000}),
        json!({"project_id": "p", "kind": "anything", "host": HOST}),
        json!({"kind": "secret", "host": HOST}),
    ] {
        assert!(
            wf.governance_hosts_grant(raw.clone(), "local:person")
                .is_err(),
            "{raw}"
        );
    }
    assert!(approved(&wf, "p").is_empty());
    assert!(h.events_of("NET.HOST.GRANTED").is_empty());
}

#[test]
fn caller_info_asks_fill_the_warn_and_block_lists() {
    let h = Harness::new();
    let wf = h.open();
    let db = h.config().dir.join("workflows.sqlite");
    let source = DbNetHosts::new(db, "p1");
    let key = |host: &str| HostKey {
        host: host.into(),
        port: Some(443),
    };
    // A cookie: the warn list.
    let first = source
        .record_caller_ask(&key(HOST), CallerAsk::new(CallerAskReason::SetCookie))
        .unwrap();
    let lists = source.lists();
    assert!(lists.warned.iter().any(|k| k.host == HOST));
    assert!(lists.blocked.is_empty());
    // Another low ask stays on the warn list, same entry.
    assert_eq!(
        source
            .record_caller_ask(&key(HOST), CallerAsk::new(CallerAskReason::Redirect))
            .unwrap(),
        first
    );
    // An auth challenge: the block list.
    assert_eq!(
        source
            .record_caller_ask(&key(HOST), CallerAsk::new(CallerAskReason::AuthChallenge))
            .unwrap(),
        first
    );
    // A low ask never moves a site back to warn.
    source
        .record_caller_ask(&key(HOST), CallerAsk::new(CallerAskReason::SetCookie))
        .unwrap();
    let lists = source.lists();
    assert!(lists.blocked.iter().any(|k| k.host == HOST));
    assert!(!lists.warned.iter().any(|k| k.host == HOST));
    // Flagged data sent to a warned site blocks it at once.
    source
        .record_caller_ask(&key(OTHER), CallerAsk::new(CallerAskReason::FlaggedSend))
        .unwrap();
    assert!(source.lists().blocked.iter().any(|k| k.host == OTHER));
    // Per project.
    let p2 = DbNetHosts::new(h.config().dir.join("workflows.sqlite"), "p2");
    assert!(p2.lists().blocked.is_empty() && p2.lists().warned.is_empty());

    let listed = wf
        .governance_hosts_list(json!({"project_id": "p1"}))
        .unwrap();
    let entries = listed["listed"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    let entry = entries.iter().find(|e| e["host"] == HOST).unwrap();
    assert_eq!(entry["list"], "block");
    assert_eq!(entry["reason"], "auth_challenge");
    assert_eq!(entry["asks"], 4);

    // Only the person clears; the next ask starts a fresh entry.
    wf.governance_hosts_clear(
        json!({"project_id": "p1", "entry_id": first}),
        "local:person",
    )
    .unwrap();
    assert!(!source.lists().blocked.iter().any(|k| k.host == HOST));
    assert!(wf
        .governance_hosts_clear(
            json!({"project_id": "p1", "entry_id": first}),
            "local:person"
        )
        .is_err());
    assert_ne!(
        source
            .record_caller_ask(&key(HOST), CallerAsk::new(CallerAskReason::Redirect))
            .unwrap(),
        first
    );
    // A cleared entry id can't be cleared from another project.
    let fresh = wf
        .governance_hosts_list(json!({"project_id": "p1"}))
        .unwrap()["listed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["host"] == HOST)
        .unwrap()["entry_id"]
        .clone();
    assert!(wf
        .governance_hosts_clear(
            json!({"project_id": "p2", "entry_id": fresh}),
            "local:person"
        )
        .is_err());

    // The asks are recorded with closed codes (delivered with the next write).
    wf.governance_hosts_grant(
        json!({"project_id": "p1", "kind": "secret", "host": "api.vendor-three.example"}),
        "local:person",
    )
    .unwrap();
    let asked = h.events_of("NET.CALLER_INFO.ASKED");
    assert!(!asked.is_empty());
    for e in &asked {
        assert!(["warn", "block"].contains(&e["list"].as_str().unwrap()));
        assert!(tamma_workflows::net_hosts::reason_codes().contains(&e["reason"].as_str().unwrap()));
    }
    assert_eq!(h.events_of("NET.CALLER_INFO.CLEARED").len(), 1);
    assert_no_hosts(&h);
}

#[test]
fn an_unreadable_database_makes_every_host_ask() {
    let h = Harness::new();
    let _wf = h.open();
    let source = DbNetHosts::new(h.base.join("missing").join("workflows.sqlite"), "p1");
    assert!(source.lists().unavailable);
}
