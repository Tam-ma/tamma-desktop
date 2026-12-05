//! All published connector methods validate the incoming envelope at the RPC boundary.
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;
use serde_json::json;
use tamma_connectors::METHODS;
use tamma_core::ErrorCode;

#[test]
fn malformed_parameters_cannot_commit_connector_effects() {
    let fx = common::Fx::new();
    for method in METHODS {
        let code = fx
            .svc
            .call(method, "test", json!("invalid parameters"))
            .err()
            .map(|err| err.code);
        assert_eq!(code, Some(ErrorCode::InvalidParams), "{method}");
    }
    assert!(fx.events.lock().unwrap().is_empty());
}

#[test]
fn workflow_reconciliation_reads_the_pr_receipt_and_cached_branch_after_restart() {
    let mut fx = common::Fx::new();
    fx.bind_github("gh", common::GH_TOKEN_A);
    let head = "1".repeat(40);
    fx.fake.gh_set_branch("acme/app", "main", &"0".repeat(40));
    fx.fake.gh_set_branch("acme/app", "fix", &head);
    let pr = fx.call("forge.pr.create",json!({"repo":"acme/app","head":"fix","base":"main","title":"Fix","command_id":"create-one"}));
    let number = pr["pr"]["number"].as_u64().unwrap();
    fx.fake.gh_merge_externally("acme/app", number);
    let merge_sha = "2".repeat(40);
    fx.fake.gh_set_pr_merge_sha("acme/app", number, &merge_sha);
    let read = fx.call("forge.pr.read", json!({"repo":"acme/app","number":number}));
    assert_eq!(read["pr"]["merged"], true);
    assert_eq!(read["pr"]["merge_sha"], merge_sha);
    fx.restart();
    fx.fake.set_offline(true);
    let known = fx.svc.reconcile_workflow_effect("create-one").unwrap();
    assert_eq!(known["reconciled"], true);
    assert_eq!(known["pr"]["number"], pr["pr"]["number"]);
    assert_eq!(known["mode"], "github");
    assert!(fx.svc.reconcile_workflow_effect("unknown").is_none());
    for branch in ["fix", "refs/heads/fix"] {
        let link = fx.svc.cached_pr_for_branch(branch).unwrap().unwrap();
        assert_eq!(json!(link.number), pr["pr"]["number"]);
        assert_eq!(json!(link.url), pr["pr"]["url"]);
    }
    for branch in ["", "missing"] {
        assert!(fx.svc.cached_pr_for_branch(branch).unwrap().is_none());
    }
}

#[test]
fn provider_failure_status_distinguishes_unknown_write_outcomes_from_failed_reads() {
    use tamma_connectors::{
        error::codes,
        http::{status_error, HttpResponse},
    };
    for (status, code) in [
        (400, Some(codes::REMOTE)),
        (401, Some(codes::AUTH_EXPIRED)),
        (403, Some(codes::SCOPE_DENIED)),
        (404, None),
        (405, Some(codes::REMOTE)),
        (409, Some(codes::REMOTE)),
        (422, Some(codes::REMOTE)),
        (429, Some(codes::THROTTLED)),
        (500, Some(codes::REMOTE)),
    ] {
        let response = HttpResponse::json(status, &json!({"message":"fixture"}));
        for mutation in [false, true] {
            let err = status_error(&response, mutation);
            let uncertain = status == 500 && mutation;
            assert_eq!(err.is_uncertain(), uncertain);
            assert_eq!(
                err.stable_code(),
                if uncertain {
                    Some(codes::UNCERTAIN)
                } else {
                    code
                }
            );
            assert_eq!(err.data.unwrap()["status"], status);
        }
    }
    for response in [
        HttpResponse::json(403, &json!({"errorMessages":["Rate limit"]})),
        HttpResponse::new(403, Vec::new()).with_header("x-ratelimit-remaining", "0"),
    ] {
        assert_eq!(
            status_error(&response, false).stable_code(),
            Some(codes::THROTTLED)
        );
    }
}

#[test]
fn workflow_push_rejects_invalid_targets_before_requesting_a_remote() {
    let fx = common::Fx::new();
    let git = tamma_git::Git::system().unwrap();
    let oid = "a".repeat(40);
    for (slug, branch, head) in [
        ("team/app", "refs/heads/main", oid.as_str()),
        ("team/group/app", "refs/heads/tamma/fix", oid.as_str()),
        ("team/app", "refs/heads/tamma/fix", "short"),
    ] {
        let err = fx
            .svc
            .push_workflow_branch("absent", slug, &git, fx.dir.path(), branch, head, "main")
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidParams);
    }
    assert!(fx.fake.requests().is_empty());
}

#[test]
fn connector_kind_selects_the_matching_forge_and_tracker_endpoints() {
    use tamma_connectors::{forge::adapter, ids::ConnectorKind};
    for kind in ConnectorKind::ALL {
        let (wire, host, api, graphql, forge) = match kind {
            ConnectorKind::Github => (
                "github",
                Some("github.com"),
                "https://forge.test/api/v3",
                Some("https://forge.test/api/graphql"),
                true,
            ),
            ConnectorKind::Gitlab => (
                "gitlab",
                Some("gitlab.com"),
                "https://forge.test/api/v4",
                None,
                true,
            ),
            ConnectorKind::Gitea => ("gitea", None, "https://forge.test/api/v1", None, true),
            ConnectorKind::Linear => (
                "linear",
                Some("linear.app"),
                "https://api.linear.app/graphql",
                Some("https://api.linear.app/graphql"),
                false,
            ),
            ConnectorKind::Jira => ("jira", None, "https://forge.test", None, false),
        };
        assert_eq!(ConnectorKind::parse(wire).unwrap(), kind);
        assert_eq!(kind.as_str(), wire);
        assert_eq!(kind.default_host(), host);
        assert_eq!(kind.api_base("forge.test"), api);
        assert_eq!(kind.graphql_url("forge.test").as_deref(), graphql);
        assert_eq!(kind.is_forge(), forge);
        assert_eq!(adapter(kind).map(|a| a.kind()), forge.then_some(kind));
        if let Some(a) = adapter(kind) {
            use tamma_connectors::http::Auth;
            assert_eq!(
                a.auth(None),
                if kind == ConnectorKind::Gitea {
                    Auth::Token
                } else {
                    Auth::Bearer
                }
            );
        }
    }
    assert!(ConnectorKind::parse("unrecognised").is_err());
}
