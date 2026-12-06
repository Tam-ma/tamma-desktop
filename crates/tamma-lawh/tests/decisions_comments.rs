//! D10-3: decision revision lifecycle, compare-and-swap answers, agreement / Inbox and
//! section-anchored comments.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use serde_json::{json, Value};
use tamma_lawh::ErrorKind;

fn decisions(h: &H, who: &str, ws: &str, page: &str) -> Vec<Value> {
    h.call(
        who,
        "lawh.decisions",
        json!({"workspace": ws, "page": page}),
    )["decisions"]
        .as_array()
        .unwrap()
        .clone()
}

fn by_key<'a>(ds: &'a [Value], key: &str) -> &'a Value {
    ds.iter().find(|d| d["key"] == key).unwrap()
}

fn answer(h: &H, who: &str, ws: &str, d: &Value, option: &str) -> Value {
    h.call(who, "lawh.decision_answer", json!({"workspace": ws, "decision_id": d["decisionId"], "revision": d["revision"], "option_id": option, "expected_seq": d["answerSeq"]}))
}

fn status(h: &H, ws: &str, slug: &str) -> String {
    let pages = h.call("alice", "lawh.pages", json!({"workspace": ws}));
    pages["pages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["slug"] == slug)
        .unwrap()["status"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn decision_transition_matrix() {
    let h = H::new();
    let ws = h.personal("alice");
    let d1 = decision("d1", "Ship it?", &["yes", "no"]);
    let d2 = decision("d2", "Which db?", &["sqlite", "pg"]);
    let d3 = decision("d3", "Rename?", &["keep", "rename"]);
    h.publish(
        "alice",
        &ws,
        "default",
        "spec",
        &page("v1", &[]),
        json!([d1, d2, d3]),
    );
    assert_eq!(status(&h, &ws, "spec"), "in_review");
    let ds = decisions(&h, "alice", &ws, "spec");
    assert!(ds
        .iter()
        .all(|d| d["status"] == "open" && d["revision"] == 1));
    // First option is recommended, nothing preselected.
    assert_eq!(
        by_key(&ds, "d1")["wording"]["options"][0]["recommended"],
        true
    );
    assert!(by_key(&ds, "d1").get("effectiveOption").is_none());
    answer(&h, "alice", &ws, by_key(&ds, "d1"), "yes");

    // Unchanged retains; changed re-revisions open; missing withdraws.
    let d2b = decision("d2", "Which database engine?", &["sqlite", "pg"]);
    h.publish(
        "alice",
        &ws,
        "default",
        "spec",
        &page("v2", &[]),
        json!([d1, d2b]),
    );
    let ds = decisions(&h, "alice", &ws, "spec");
    assert_eq!(
        (
            by_key(&ds, "d1")["status"].as_str(),
            by_key(&ds, "d1")["revision"].as_i64()
        ),
        (Some("answered"), Some(1))
    );
    assert_eq!(
        (
            by_key(&ds, "d2")["status"].as_str(),
            by_key(&ds, "d2")["revision"].as_i64()
        ),
        (Some("open"), Some(2))
    );
    assert_eq!(by_key(&ds, "d3")["status"], "withdrawn");

    // Changed wording on an answered decision → stale with the settled answer still visible.
    let d1b = decision("d1", "Ship it this week?", &["yes", "no"]);
    h.publish(
        "alice",
        &ws,
        "default",
        "spec",
        &page("v3", &[]),
        json!([d1b, d2b, d3]),
    );
    let ds = decisions(&h, "alice", &ws, "spec");
    let s1 = by_key(&ds, "d1");
    assert_eq!(
        (
            s1["status"].as_str(),
            s1["revision"].as_i64(),
            s1["effectiveOption"].as_str()
        ),
        (Some("stale"), Some(2), Some("yes"))
    );
    // Returning key with never-resolved wording → open.
    assert_eq!(by_key(&ds, "d3")["status"], "open");
    let s3 = by_key(&ds, "d3").clone();
    answer(&h, "alice", &ws, &s3, "rename");
    // Withdraw and return with the resolved wording → restored with provenance.
    h.publish(
        "alice",
        &ws,
        "default",
        "spec",
        &page("v4", &[]),
        json!([d1b, d2b]),
    );
    h.publish(
        "alice",
        &ws,
        "default",
        "spec",
        &page("v5", &[]),
        json!([d1b, d2b, d3]),
    );
    let ds = decisions(&h, "alice", &ws, "spec");
    let r3 = by_key(&ds, "d3");
    assert_eq!(
        (r3["status"].as_str(), r3["effectiveOption"].as_str()),
        (Some("answered"), Some("rename"))
    );
    assert_eq!(r3["restoredFrom"], s3["revision"]);
    assert!(r3["revision"].as_i64().unwrap() > s3["revision"].as_i64().unwrap());
    // Settle the rest → decided.
    answer(&h, "alice", &ws, by_key(&ds, "d1"), "no");
    assert_eq!(status(&h, &ws, "spec"), "in_review");
    answer(&h, "alice", &ws, by_key(&ds, "d2"), "pg");
    assert_eq!(status(&h, &ws, "spec"), "decided");
}

#[test]
fn answer_compare_and_swap() {
    let h = H::new();
    let ws = h.team("alice", "acme");
    h.member("alice", &ws, "bob", "decider");
    h.member("alice", &ws, "dave", "decider");
    h.member("alice", &ws, "vic", "viewer");
    h.publish(
        "alice",
        &ws,
        "default",
        "p",
        &page("p", &[]),
        json!([decision("d", "Q?", &["a", "b"])]),
    );
    let d = decisions(&h, "bob", &ws, "p")[0].clone();
    let req = json!({"workspace": ws, "decision_id": d["decisionId"], "revision": 1, "option_id": "a", "expected_seq": 0, "idempotency_key": "bob-1"});
    let first = h.call("bob", "lawh.decision_answer", req.clone());
    assert_eq!(first["answerSeq"], 1);
    // Lost response replay: one answer, stable history.
    let again = h.call("bob", "lawh.decision_answer", req);
    assert_eq!(
        (again["answerSeq"].as_i64(), again["replayed"].as_bool()),
        (Some(1), Some(true))
    );
    let e = h.err("dave", "lawh.decision_answer", json!({"workspace": ws, "decision_id": d["decisionId"], "revision": 1, "option_id": "b", "expected_seq": 0}));
    assert_eq!(
        (e.kind, e.code),
        (ErrorKind::Conflict, "LAWH.DECISION.SEQ_CONFLICT")
    );
    assert_eq!(e.data.unwrap()["answerSeq"], 1);
    let e = h.err("dave", "lawh.decision_answer", json!({"workspace": ws, "decision_id": d["decisionId"], "revision": 9, "option_id": "b", "expected_seq": 1}));
    assert_eq!(e.code, "LAWH.DECISION.REVISION_CONFLICT");
    assert_eq!(h.err("vic", "lawh.decision_answer", json!({"workspace": ws, "decision_id": d["decisionId"], "revision": 1, "option_id": "b", "expected_seq": 1})).kind, ErrorKind::Forbidden);
    let e = h.err("dave", "lawh.decision_answer", json!({"workspace": ws, "decision_id": d["decisionId"], "revision": 1, "option_id": "zzz", "expected_seq": 1}));
    assert_eq!(e.kind, ErrorKind::Invalid);
    // A republish moves the revision under a pending answer → 409.
    h.publish(
        "alice",
        &ws,
        "default",
        "p",
        &page("p2", &[]),
        json!([decision("d", "Q changed?", &["a", "b"])]),
    );
    let e = h.err("dave", "lawh.decision_answer", json!({"workspace": ws, "decision_id": d["decisionId"], "revision": 1, "option_id": "b", "expected_seq": 1}));
    assert_eq!(e.code, "LAWH.DECISION.REVISION_CONFLICT");
    // Answers are append-only at the storage layer.
    let conn = rusqlite::Connection::open(h.dir.path().join("lawh/lawh.sqlite")).unwrap();
    assert!(conn
        .execute("UPDATE decision_answers SET option_id = 'b'", [])
        .is_err());
    assert!(conn.execute("DELETE FROM decision_answers", []).is_err());
}

#[test]
fn agreement_and_inbox() {
    let h = H::new();
    let ws = h.team("alice", "acme");
    for who in ["bob", "dave", "erin"] {
        h.member("alice", &ws, who, "decider");
    }
    h.project("alice", &ws, "two", json!({"agreement_threshold": 2}));
    h.publish(
        "alice",
        &ws,
        "two",
        "p",
        &page("p", &[]),
        json!([decision("d", "Pick", &["a", "b"])]),
    );
    let get = |who: &str| {
        h.call(
            who,
            "lawh.decisions",
            json!({"workspace": ws, "project": "two", "page": "p"}),
        )["decisions"][0]
            .clone()
    };
    let d = get("bob");
    assert_eq!(d["threshold"], 2);
    // Notes-only answers are invalid above threshold 1.
    let e = h.err("bob", "lawh.decision_answer", json!({"workspace": ws, "decision_id": d["decisionId"], "revision": 1, "notes": "hmm", "expected_seq": 0}));
    assert_eq!(e.kind, ErrorKind::Invalid);
    let r = answer(&h, "bob", &ws, &d, "a");
    assert_eq!(
        (r["settled"].as_bool(), r["votes"]["a"].as_i64()),
        (Some(false), Some(1))
    );
    let r = answer(&h, "dave", &ws, &get("dave"), "b");
    assert_eq!(
        r["votes"],
        json!({"a": 1, "b": 1}),
        "split votes stay visible"
    );
    let inbox = |who: &str| h.call(who, "lawh.inbox", json!({"workspace": ws}));
    assert_eq!(inbox("bob")["items"][0]["inboxState"], "waiting_for_others");
    assert_eq!(inbox("erin")["items"][0]["inboxState"], "actionable");
    let r = answer(&h, "erin", &ws, &get("erin"), "a");
    assert_eq!(
        (r["settled"].as_bool(), r["effectiveOption"].as_str()),
        (Some(true), Some("a"))
    );
    assert_eq!(inbox("erin")["items"].as_array().unwrap().len(), 0);
    // The settled answer holds until another option reaches the threshold.
    let r = answer(&h, "dave", &ws, &get("dave"), "b");
    assert_eq!(
        (r["settled"].as_bool(), r["effectiveOption"].as_str()),
        (Some(false), Some("a")),
        "a re-vote below threshold keeps the settled answer"
    );
    let r = answer(&h, "erin", &ws, &get("erin"), "b");
    assert_eq!(r["votes"], json!({"a": 1, "b": 2}));
    assert_eq!(
        (r["settled"].as_bool(), r["effectiveOption"].as_str()),
        (Some(true), Some("b")),
        "b now has two distinct deciders"
    );
    // Removing a decider changes evaluation at the next answer; insufficient voters flagged.
    h.project("alice", &ws, "five", json!({"agreement_threshold": 5}));
    h.publish(
        "alice",
        &ws,
        "five",
        "q",
        &page("q", &[]),
        json!([decision("d", "Pick", &["a"])]),
    );
    let five = h.call(
        "bob",
        "lawh.decisions",
        json!({"workspace": ws, "project": "five", "page": "q"}),
    )["decisions"][0]
        .clone();
    assert_eq!(five["insufficientEligible"], true);
    assert_eq!(five["eligibleDeciders"], 4);
    h.member("alice", &ws, "erin", "none");
    let five = h.call(
        "bob",
        "lawh.decisions",
        json!({"workspace": ws, "project": "five", "page": "q"}),
    )["decisions"][0]
        .clone();
    assert_eq!(five["eligibleDeciders"], 3);
}

#[test]
fn comment_anchor_and_authority() {
    let h = H::new();
    let ws = h.team("alice", "acme");
    h.member("alice", &ws, "bob", "decider");
    h.member("alice", &ws, "carl", "commenter");
    h.member("alice", &ws, "vic", "viewer");
    h.publish(
        "alice",
        &ws,
        "default",
        "doc",
        &page("Doc", &[("intro", "hello"), ("detail", "world")]),
        json!([]),
    );
    h.publish(
        "alice",
        &ws,
        "default",
        "other",
        &page("Other", &[("detail", "x")]),
        json!([]),
    );
    let post = |who: &str, section: &str, client: &str, body: &str| {
        h.lawh.call("lawh.comment_post", who, json!({"workspace": ws, "page": "doc", "version": 1, "section_id": section, "section_title": section, "quote": "hello", "body": body, "client_id": client}))
    };
    let b = post("bob", "intro", "c1", "Please clarify").unwrap();
    assert_eq!(b["fromDecider"], true);
    let c = post("carl", "detail", "c2", "Looks fine").unwrap();
    assert_eq!(c["fromDecider"], false);
    // Client-id retry dedup; reuse with a different body conflicts.
    assert_eq!(
        post("bob", "intro", "c1", "Please clarify").unwrap()["deduplicated"],
        true
    );
    assert_eq!(
        post("bob", "intro", "c1", "Different").unwrap_err().kind,
        ErrorKind::Conflict
    );
    // Forged provenance is not an accepted field.
    let e = h.err("carl", "lawh.comment_post", json!({"workspace": ws, "page": "doc", "body": "x", "client_id": "c3", "from_decider": true}));
    assert_eq!(e.kind, ErrorKind::Invalid);
    assert_eq!(
        post("vic", "intro", "c4", "no").unwrap_err().kind,
        ErrorKind::Forbidden
    );
    // Republish without `intro` → its thread falls under Earlier sections.
    h.publish(
        "alice",
        &ws,
        "default",
        "doc",
        &page("Doc", &[("detail", "moved"), ("new", "n")]),
        json!([]),
    );
    let list = h.call(
        "vic",
        "lawh.comments",
        json!({"workspace": ws, "page": "doc"}),
    );
    let cs = list["comments"].as_array().unwrap();
    let group = |id: &Value| {
        cs.iter().find(|x| x["commentId"] == *id).unwrap()["group"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(group(&b["commentId"]), "earlier_sections");
    assert_eq!(group(&c["commentId"]), "section");
    assert!(cs.iter().all(|x| x["untrusted"] == true));
    // Threads never reattach to another page with the same section id.
    let other = h.call(
        "vic",
        "lawh.comments",
        json!({"workspace": ws, "page": "other"}),
    );
    assert!(other["comments"].as_array().unwrap().is_empty());
    // Replies, resolution authority and tombstones.
    h.call(
        "carl",
        "lawh.comment_reply",
        json!({"workspace": ws, "comment_id": b["commentId"], "body": "+1", "client_id": "r1"}),
    );
    assert_eq!(
        h.err(
            "carl",
            "lawh.comment_resolve",
            json!({"workspace": ws, "comment_id": b["commentId"]})
        )
        .kind,
        ErrorKind::Forbidden
    );
    assert_eq!(
        h.call(
            "bob",
            "lawh.comment_resolve",
            json!({"workspace": ws, "comment_id": b["commentId"]})
        )["state"],
        "resolved"
    );
    assert_eq!(
        h.call(
            "bob",
            "lawh.comment_resolve",
            json!({"workspace": ws, "comment_id": b["commentId"], "resolved": false})
        )["state"],
        "open"
    );
    assert_eq!(
        h.err(
            "carl",
            "lawh.comment_delete",
            json!({"workspace": ws, "comment_id": b["commentId"]})
        )
        .kind,
        ErrorKind::Forbidden
    );
    h.call(
        "bob",
        "lawh.comment_delete",
        json!({"workspace": ws, "comment_id": b["commentId"]}),
    );
    let list = h.call(
        "vic",
        "lawh.comments",
        json!({"workspace": ws, "page": "doc"}),
    );
    let t = list["comments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["commentId"] == b["commentId"])
        .unwrap()
        .clone();
    assert_eq!(
        (t["deleted"].as_bool(), t["body"].as_str()),
        (Some(true), Some(""))
    );
}

#[test]
fn status_filters_follow_answers_in_page_and_workspace_views() {
    let h = H::new();
    let ws = h.personal("alice");
    h.publish(
        "alice",
        &ws,
        "default",
        "plan",
        &page("plan", &[]),
        json!([
            decision("one", "Ready?", &["yes", "no"]),
            decision("two", "Proceed?", &["yes", "no"])
        ]),
    );
    let before = decisions(&h, "alice", &ws, "plan");
    answer(&h, "alice", &ws, by_key(&before, "one"), "yes");
    let after = decisions(&h, "alice", &ws, "plan");
    let one = by_key(&after, "one");
    let two = by_key(&after, "two");
    assert_ne!(one["status"], two["status"]);
    for scope in [
        json!({"workspace":ws}),
        json!({"workspace":ws,"page":"plan"}),
    ] {
        for expected in [one, two] {
            let mut params = scope.clone();
            params["status"] = expected["status"].clone();
            let selected = h.call("alice", "lawh.decisions", params);
            assert_eq!(selected["decisions"], json!([expected]));
        }
    }
}
