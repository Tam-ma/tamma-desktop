//! GitLab and Gitea adapter mappings over a scripted transport (no network).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use tamma_connectors::forge::{adapter, MergeStrategy};
use tamma_connectors::http::{Api, Auth, Budgets, HttpResponse};
use tamma_connectors::ids::ConnectorKind;
use tamma_connectors::testing::Scripted;
use tamma_connectors::vault::Secret;

const HEAD: &str = "abcdefabcdefabcdefabcdefabcdefabcdefabcd";

fn api<'a>(
    t: &'a Scripted,
    secret: &'a Secret,
    budgets: &'a Budgets,
    base: &str,
    auth: Auth,
) -> Api<'a> {
    Api {
        transport: t,
        base: base.into(),
        auth,
        secret,
        budgets,
        budget_key: "test".into(),
    }
}

#[test]
fn gitlab_merge_requests_pipelines_and_guarded_merge() {
    let t = Scripted::new();
    let secret = Secret::new("fake-gitlab-token").unwrap();
    let budgets = Budgets::new();
    let a = api(
        &t,
        &secret,
        &budgets,
        "https://gitlab.example.invalid/api/v4",
        Auth::Bearer,
    );
    let gl = adapter(ConnectorKind::Gitlab).unwrap();
    t.on("GET", "/projects/acme%2Fapp/merge_requests/4", HttpResponse::json(200, &json!({
        "iid": 4, "title": "MR", "state": "opened", "source_branch": "fix", "target_branch": "main",
        "sha": HEAD, "detailed_merge_status": "mergeable", "web_url": "https://gitlab.example.invalid/acme/app/-/merge_requests/4"})));
    let mr = gl.get_pr(&a, "acme/app", 4).unwrap();
    assert_eq!(
        (
            mr.state.as_str(),
            mr.head_sha.as_str(),
            mr.mergeable.as_str()
        ),
        ("open", HEAD, "clean")
    );

    t.on(
        "GET",
        "/pipelines?sha=",
        HttpResponse::json(200, &json!([{"id": 9}])),
    );
    t.on("GET", "/pipelines/9/jobs", HttpResponse::json(200, &json!([
        {"id": 1, "name": "test", "status": "failed"}, {"id": 2, "name": "test", "status": "success"}, {"id": 3, "name": "lint", "status": "running"}])));
    let checks = gl.checks(&a, "acme/app", HEAD).unwrap();
    assert_eq!(checks.len(), 3);
    assert!(checks
        .iter()
        .all(|c| c.rerunnable && c.provider == "gitlab-ci"));
    assert_eq!(checks[0].conclusion.as_deref(), Some("failure"));

    // The provider refuses a moved head: typed head mismatch.
    t.on(
        "PUT",
        "/merge_requests/4/merge",
        HttpResponse::json(
            409,
            &json!({"message": "SHA does not match HEAD of source branch"}),
        ),
    );
    let e = gl
        .merge(&a, "acme/app", 4, HEAD, MergeStrategy::Merge)
        .unwrap_err();
    assert_eq!(e.stable_code(), Some("FORGE.HEAD_MISMATCH"));
    let sent = t
        .requests()
        .into_iter()
        .find(|r| r.method == "PUT")
        .unwrap();
    assert_eq!(
        sent.json_body()["sha"],
        HEAD,
        "expected head is enforced by the provider"
    );
    assert!(gl
        .merge(&a, "acme/app", 4, HEAD, MergeStrategy::Rebase)
        .is_err());
}

#[test]
fn gitea_statuses_and_unsupported_capabilities() {
    let t = Scripted::new();
    let secret = Secret::new("fake-gitea-token").unwrap();
    let budgets = Budgets::new();
    let a = api(
        &t,
        &secret,
        &budgets,
        "https://gitea.example.invalid/api/v1",
        Auth::Token,
    );
    let gt = adapter(ConnectorKind::Gitea).unwrap();
    t.on(
        "GET",
        "/commits/",
        HttpResponse::json(
            200,
            &json!([{"id": 5, "context": "ci/build", "status": "failure"}]),
        ),
    );
    let checks = gt.checks(&a, "acme/app", HEAD).unwrap();
    assert_eq!(checks[0].name, "ci/build");
    assert!(!checks[0].rerunnable);
    assert_eq!(
        gt.job_log(&a, "acme/app", "5").unwrap_err().stable_code(),
        Some("CONNECTOR.UNSUPPORTED")
    );
    assert_eq!(
        gt.rerun_job(&a, "acme/app", "5").unwrap_err().stable_code(),
        Some("CONNECTOR.UNSUPPORTED")
    );
    assert!(!gt.capabilities().ci_logs);

    t.on("POST", "/pulls/2/merge", HttpResponse::new(200, Vec::new()));
    t.on("GET", "/pulls/2", HttpResponse::json(200, &json!({"number": 2, "state": "closed", "merged": true,
        "merge_commit_sha": "1234512345123451234512345123451234512345", "head": {"ref": "fix", "sha": HEAD}, "base": {"ref": "main"}})));
    let out = gt
        .merge(&a, "acme/app", 2, HEAD, MergeStrategy::Squash)
        .unwrap();
    assert!(out.merged);
    let sent = t
        .requests()
        .into_iter()
        .find(|r| r.method == "POST")
        .unwrap();
    assert_eq!(sent.json_body()["head_commit_id"], HEAD);
    assert_eq!(sent.header("authorization"), Some("token fake-gitea-token"));
}

#[test]
fn draft_creation_and_base_updates_use_provider_field_names() {
    use tamma_connectors::forge::{NewPr, PrUpdate};
    let draft = NewPr {
        title: "Fix".into(),
        body: "Description".into(),
        head: "topic".into(),
        base: "main".into(),
        draft: true,
    };
    for (kind, route, method, created, updated, request, change, auth) in [
        (
            ConnectorKind::Gitlab,
            "/projects/acme%2Fapp/merge_requests",
            "PUT",
            json!({"iid":12,"target_branch":"main"}),
            json!({"iid":12,"target_branch":"release"}),
            json!({"title":"Draft: Fix","source_branch":"topic","target_branch":"main","description":"Description"}),
            json!({"target_branch":"release"}),
            Auth::Bearer,
        ),
        (
            ConnectorKind::Gitea,
            "/repos/acme/app/pulls",
            "PATCH",
            json!({"number":12,"base":{"ref":"main"}}),
            json!({"number":12,"base":{"ref":"release"}}),
            json!({"title":"WIP: Fix","head":"topic","base":"main","body":"Description"}),
            json!({"base":"release"}),
            Auth::Token,
        ),
    ] {
        let t = Scripted::new();
        let secret = Secret::new("fixture").unwrap();
        let budgets = Budgets::new();
        let forge = adapter(kind).unwrap();
        assert_eq!(forge.auth(None), auth);
        let api = api(&t, &secret, &budgets, "https://forge.invalid", auth);
        t.on("POST", route, HttpResponse::json(201, &created));
        let pr = forge.create_pr(&api, "acme/app", &draft).unwrap();
        assert_eq!(pr.number, 12);
        assert_eq!(pr.base_ref, "main");
        t.on(
            method,
            &format!("{route}/12"),
            HttpResponse::json(200, &updated),
        );
        let moved = forge
            .update_pr(
                &api,
                "acme/app",
                pr.number,
                &PrUpdate {
                    base: Some("release".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(moved.base_ref, "release");
        let sent = t.requests();
        assert_eq!(sent[0].json_body(), request);
        assert_eq!(sent[1].json_body(), change);
    }
}

#[test]
fn gitlab_reviews_bind_both_diff_sides_and_resolve_the_returned_discussion() {
    use tamma_connectors::forge::{Reply, ReviewSubmission};
    let t = Scripted::new();
    let secret = Secret::new("fixture").unwrap();
    let budgets = Budgets::new();
    let gl = adapter(ConnectorKind::Gitlab).unwrap();
    let api = api(
        &t,
        &secret,
        &budgets,
        "https://forge.invalid",
        gl.auth(None),
    );
    t.on(
        "GET",
        "/merge_requests/4",
        HttpResponse::json(200, &json!({"iid":4,"sha":HEAD})),
    );
    for id in ["old", "new"] {
        t.on(
            "POST",
            "/discussions",
            HttpResponse::json(201, &json!({"id":id})),
        );
    }
    t.on("POST", "/approve", HttpResponse::json(200, &json!({})));
    let review: ReviewSubmission = serde_json::from_value(json!({
        "event": "approve", "body": "", "commit_sha": HEAD, "base_sha": "base",
        "comments": [
            {"side":"left","path":"removed","line":4,"body":"a"},
            {"side":"right","path":"added","line":7,"body":"b"}
        ]
    }))
    .unwrap();
    let result = gl.review(&api, "acme/app", 4, &review).unwrap();
    assert_eq!(result.state, "approved");
    assert_eq!(result.comment_ids, ["old", "new"]);
    let sent = t.requests();
    let left = sent[1].json_body();
    let right = sent[2].json_body();
    assert_eq!(left["position"]["old_line"], 4);
    assert_eq!(left["position"]["old_path"], "removed");
    assert_eq!(right["position"]["new_line"], 7);
    assert_eq!(right["position"]["new_path"], "added");
    for side in [left, right] {
        assert_eq!(side["position"]["head_sha"], HEAD);
        assert_eq!(side["position"]["base_sha"], "base");
    }
    assert_eq!(sent[3].json_body()["sha"], HEAD);
    t.on(
        "POST",
        "/discussions/new/notes",
        HttpResponse::json(201, &json!({"id":17})),
    );
    t.on(
        "PUT",
        "/discussions/new?resolved=true",
        HttpResponse::json(200, &json!({})),
    );
    let reply = gl
        .reply(
            &api,
            "acme/app",
            4,
            &Reply {
                thread_id: result.comment_ids[1].clone(),
                body: "fixed".into(),
                resolve: true,
            },
        )
        .unwrap();
    assert_eq!(reply.id, "17");
    assert!(reply.resolved);
    t.on(
        "GET",
        "/jobs/17/trace",
        HttpResponse::new(200, b"build: passed".to_vec()),
    );
    assert_eq!(gl.job_log(&api, "acme/app", "17").unwrap(), "build: passed");
    t.on(
        "POST",
        "/jobs/17/retry",
        HttpResponse::json(201, &json!({"id":18})),
    );
    gl.rerun_job(&api, "acme/app", "17").unwrap();
}

#[test]
fn gitea_reviews_preserve_commit_and_line_side_for_each_decision() {
    use tamma_connectors::forge::{Reply, ReviewSubmission};
    let t = Scripted::new();
    let secret = Secret::new("fixture").unwrap();
    let budgets = Budgets::new();
    let gt = adapter(ConnectorKind::Gitea).unwrap();
    let api = api(
        &t,
        &secret,
        &budgets,
        "https://forge.invalid",
        gt.auth(None),
    );
    for (decision, wire) in [
        ("approve", "APPROVED"),
        ("request_changes", "REQUEST_CHANGES"),
        ("comment", "COMMENT"),
    ] {
        let review: ReviewSubmission = serde_json::from_value(json!({
            "event": decision, "body": "review", "commit_sha": HEAD,
            "comments": [
                {"side":"left","path":"a","line":2,"body":"old"},
                {"side":"right","path":"b","line":3,"body":"new"}
            ]
        }))
        .unwrap();
        t.on(
            "POST",
            "/pulls/4/reviews",
            HttpResponse::json(200, &json!({"id":11,"state":wire,"commit_id":HEAD})),
        );
        let result = gt.review(&api, "acme/app", 4, &review).unwrap();
        assert_eq!(result.id, "11");
        assert_eq!(result.commit_sha, HEAD);
        let sent = t.requests().pop().unwrap().json_body();
        assert_eq!(sent["event"], wire);
        assert_eq!(sent["commit_id"], HEAD);
        assert_eq!(sent["comments"][0]["old_position"], 2);
        assert_eq!(sent["comments"][1]["new_position"], 3);
        t.on(
            "POST",
            "/pulls/4/reviews",
            HttpResponse::json(422, &json!({})),
        );
        assert_eq!(
            gt.review(&api, "acme/app", 4, &review)
                .unwrap_err()
                .stable_code(),
            Some("FORGE.STALE_ANCHOR")
        );
    }
    assert_eq!(
        gt.reply(
            &api,
            "acme/app",
            4,
            &Reply {
                thread_id: "11".into(),
                body: "done".into(),
                resolve: true
            }
        )
        .unwrap_err()
        .stable_code(),
        Some("CONNECTOR.UNSUPPORTED")
    );
}

#[test]
fn provider_review_and_merge_failures_retain_the_right_recovery_action() {
    use tamma_connectors::forge::{ReviewEvent, ReviewSubmission};
    let script = Scripted::new();
    let secret = Secret::new("fixture").unwrap();
    let budget = Budgets::new();
    let api = api(
        &script,
        &secret,
        &budget,
        "https://fixture.invalid",
        Auth::Bearer,
    );
    let gh = adapter(ConnectorKind::Github).unwrap();
    let review = ReviewSubmission {
        event: ReviewEvent::Comment,
        body: "Review".into(),
        commit_sha: HEAD.into(),
        base_sha: None,
        comments: vec![],
    };
    for (status, code) in [(422, "FORGE.STALE_ANCHOR"), (500, "CONNECTOR.UNCERTAIN")] {
        script.on("POST", "/reviews", HttpResponse::json(status, &json!({})));
        let failure = gh.review(&api, "acme/app", 4, &review).err().unwrap();
        assert!(failure.stable_code() == Some(code));
    }
    let gt = adapter(ConnectorKind::Gitea).unwrap();
    script.on("POST", "/merge", HttpResponse::json(409, &json!({})));
    let failure = gt
        .merge(&api, "acme/app", 4, HEAD, MergeStrategy::Merge)
        .err()
        .unwrap();
    assert!(
        failure.stable_code() == Some("FORGE.HEAD_MISMATCH")
            && failure.data.unwrap()["expected_head_sha"] == HEAD
    );
    script.on(
        "GET",
        "/statuses",
        HttpResponse::json(200, &json!([{"id":5,"context":"ci","state":"warning"}])),
    );
    let runs = gt.checks(&api, "acme/app", HEAD).unwrap();
    assert!(
        runs.len() == 1
            && runs[0].conclusion.as_deref() == Some("neutral")
            && runs[0].status == "completed"
    );
}
