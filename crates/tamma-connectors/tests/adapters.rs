//! GitLab and Gitea adapter mappings over a scripted transport (no network).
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
