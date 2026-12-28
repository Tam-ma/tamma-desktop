//! D8-1 accounts, D8-2 stacks and D8-3 forge flows against the hermetic fake GitHub.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{contains, rev, stacked_repo, Fixed, Fx, GH_TOKEN_A, GH_TOKEN_B};
use serde_json::json;
use tamma_connectors::Decision;

#[test]
fn two_accounts_on_one_host_resolve_explicitly_and_never_leak_secrets() {
    let fx = Fx::new();
    let a = fx.bind_github("gh-work", GH_TOKEN_A);
    let b = fx.bind_github("gh-oss", GH_TOKEN_B);
    assert_eq!(a["account"]["principal"]["login"], "alice");
    assert_eq!(b["account"]["principal"]["login"], "bob");
    assert_eq!(a["account"]["host"], b["account"]["host"]);

    // Two forge accounts: an unscoped call is ambiguous, never guessed.
    let e = fx.err(
        "forge.pr.list",
        json!({"project_id": "proj", "repo": "acme/app"}),
    );
    assert_eq!(e.stable_code(), Some("CONNECTOR.ACCOUNT.AMBIGUOUS"));
    // A project binding makes the choice explicit.
    fx.call(
        "connector.account.bind",
        json!({"account_id": "gh-oss", "kind": "github", "credential": {"secret": GH_TOKEN_B},
               "scopes": ["repo"], "bindings": [{"project_id": "proj-oss", "purpose": "forge"}]}),
    );
    fx.confirm_repo("proj-oss", "github.com", "acme/app");
    let listed = fx.call(
        "forge.pr.list",
        json!({"project_id": "proj", "repo": "acme/app", "project_id": "proj-oss"}),
    );
    assert_eq!(listed["prs"], json!([]));
    assert!(fx.fake.count("api.github.com/repos/acme/app/pulls") >= 1);

    // Rotation keeps the identity, bumps the generation and prunes the old credential.
    let rotated = fx.call(
        "connector.account.bind",
        json!({"account_id": "gh-oss", "kind": "github", "credential": {"secret": GH_TOKEN_B}, "scopes": ["repo"]}),
    );
    assert!(
        rotated["account"]["generation"].as_u64().unwrap()
            > b["account"]["generation"].as_u64().unwrap()
    );
    assert_eq!(fx.vault.generations("gh-oss").len(), 1);
    // A stale generation fence is refused.
    let e = fx.err(
        "forge.pr.list",
        json!({"project_id": "proj", "repo": "acme/app", "account_id": "gh-oss", "expected_generation": 1}),
    );
    assert_eq!(e.stable_code(), Some("CONNECTOR.BINDING.STALE_GENERATION"));

    let listed = fx.call("connector.account.list", json!({}));
    assert_eq!(listed["accounts"].as_array().unwrap().len(), 2);

    // Remove: later use is fenced.
    fx.call("connector.account.remove", json!({"account_id": "gh-work"}));
    let e = fx.err(
        "forge.pr.list",
        json!({"project_id": "proj", "repo": "acme/app", "account_id": "gh-work"}),
    );
    assert_eq!(e.stable_code(), Some("CONNECTOR.BINDING.STALE_GENERATION"));

    // Secrets: only ever in the authorization header; never in SQLite or events.
    for t in [GH_TOKEN_A, GH_TOKEN_B] {
        assert!(fx.fake.secret_only_in_auth(t));
        assert!(
            !contains(&fx.sqlite_bytes(), t),
            "token persisted in SQLite"
        );
        let events = serde_json::to_string(&*fx.events.lock().unwrap()).unwrap();
        assert!(!events.contains(t), "token leaked into events");
    }
}

#[test]
fn revoked_credentials_mark_the_account_expired() {
    let fx = Fx::new();
    fx.bind_github("gh", GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    fx.fake.revoke_token(GH_TOKEN_A);
    let e = fx.err(
        "forge.pr.list",
        json!({"project_id": "proj", "repo": "acme/app"}),
    );
    assert_eq!(e.stable_code(), Some("CONNECTOR.AUTH.EXPIRED"));
    let status = fx.call("connector.account.status", json!({"account_id": "gh"}));
    assert_eq!(status["account"]["auth_status"], "expired");
}

#[test]
fn pr_lifecycle_checks_rerun_and_guarded_merge() {
    let fx = Fx::new();
    fx.bind_github("gh", GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    let head = "1111111111111111111111111111111111111111";
    fx.fake.gh_set_branch(
        "acme/app",
        "main",
        "0000000000000000000000000000000000000000",
    );
    fx.fake.gh_set_branch("acme/app", "fix", head);
    let pr = fx.call(
        "forge.pr.create",
        json!({"project_id": "proj", "repo": "acme/app", "head": "fix", "base": "main", "title": "Fix", "command_id": "pr-1"}),
    );
    let number = pr["pr"]["number"].as_u64().unwrap();
    // Replay is idempotent; a different payload with the same id is refused.
    let again = fx.call(
        "forge.pr.create",
        json!({"project_id": "proj", "repo": "acme/app", "head": "fix", "base": "main", "title": "Fix", "command_id": "pr-1"}),
    );
    assert_eq!(again["replayed"], true);
    let e = fx.err(
        "forge.pr.create",
        json!({"project_id": "proj", "repo": "acme/app", "head": "fix", "base": "main", "title": "Other", "command_id": "pr-1"}),
    );
    assert_eq!(e.stable_code(), Some("CONNECTOR.COMMAND_ID_REUSE"));

    // Review anchored to a stale head is refused before anything is published.
    let e = fx.err(
        "forge.pr.review",
        json!({"project_id": "proj", "repo": "acme/app", "number": number, "event": "comment", "body": "x",
               "commit_sha": "2222222222222222222222222222222222222222"}),
    );
    assert_eq!(e.stable_code(), Some("FORGE.STALE_ANCHOR"));
    let review = fx.call(
        "forge.pr.review",
        json!({"project_id": "proj", "repo": "acme/app", "number": number, "event": "approve", "body": "LGTM", "commit_sha": head,
               "comments": [{"path": "a.txt", "line": 1, "side": "right", "body": "nit"}]}),
    );
    assert_eq!(review["review"]["state"], "APPROVED");

    // CI: a failing Actions job and an external status; selective rerun of the job only.
    let job = fx.fake.gh_add_check(
        "acme/app",
        head,
        "test",
        Some("failure"),
        true,
        "step 1\nerror: boom token=fake-gh-token-alpha-0001\n",
    );
    fx.fake.gh_add_check(
        "acme/app",
        head,
        "external/lint",
        Some("success"),
        false,
        "",
    );
    let checks = fx.call(
        "forge.ci.checks",
        json!({"project_id": "proj", "repo": "acme/app", "sha": head, "number": number}),
    );
    assert!(checks["readiness"]["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b == "check_failed:test"));
    let logs = fx.call(
        "forge.ci.logs",
        json!({"project_id": "proj", "repo": "acme/app", "job_id": job.to_string()}),
    );
    let text = logs["data"].as_str().unwrap();
    assert!(text.contains("error: boom"));
    assert!(!text.contains(GH_TOKEN_A), "log tail must be redacted");
    let external = fx
        .fake
        .gh_checks("acme/app", head)
        .into_iter()
        .find(|c| !c.actions)
        .unwrap();
    let e = fx.err(
        "forge.ci.rerun",
        json!({"project_id": "proj", "repo": "acme/app", "job_id": external.id.to_string()}),
    );
    assert_eq!(e.stable_code(), Some("CONNECTOR.UNSUPPORTED"));
    fx.call(
        "forge.ci.rerun",
        json!({"project_id": "proj", "repo": "acme/app", "job_id": job.to_string()}),
    );
    assert_eq!(fx.fake.count(&format!("/actions/jobs/{job}/rerun")), 1);
    let rerun = fx
        .fake
        .gh_checks("acme/app", head)
        .into_iter()
        .rfind(|c| c.name == "test")
        .unwrap();
    fx.fake.gh_complete_check(rerun.id, "success");
    let checks = fx.call(
        "forge.ci.checks",
        json!({"project_id": "proj", "repo": "acme/app", "sha": head, "number": number}),
    );
    assert_eq!(checks["readiness"]["blockers"], json!([]));
    let latest = checks["latest"].as_array().unwrap();
    let test = latest.iter().find(|c| c["name"] == "test").unwrap();
    assert_eq!(test["attempt"], 2);
    assert!(fx.types().iter().any(|t| t == "CI.ATTEMPT.CHANGED"));
    assert!(fx.types().iter().any(|t| t == "CI.RERUN.REQUESTED"));

    // Merge: the wrong expected head is refused locally; a lost response is uncertain and
    // reconciled from a fresh read instead of being retried blindly.
    let e = fx.err(
        "forge.pr.merge",
        json!({"project_id": "proj", "repo": "acme/app", "number": number, "expected_head_sha": "3333333333333333333333333333333333333333"}),
    );
    assert_eq!(e.stable_code(), Some("FORGE.HEAD_MISMATCH"));
    fx.fake.lose_after_apply("/merge");
    let e = fx.err(
        "forge.pr.merge",
        json!({"project_id": "proj", "repo": "acme/app", "number": number, "expected_head_sha": head, "command_id": "m-1"}),
    );
    assert_eq!(e.stable_code(), Some("CONNECTOR.UNCERTAIN"));
    // The retry reads the provider first and reconciles the landed merge.
    let merged = fx.call(
        "forge.pr.merge",
        json!({"project_id": "proj", "repo": "acme/app", "number": number, "expected_head_sha": head, "command_id": "m-1"}),
    );
    assert_eq!(merged["merged"], true);
    assert_eq!(merged["already_merged"], true);
    let status = fx.call("connector.account.status", json!({"account_id": "gh"}));
    assert!(
        status["mutations"].to_string().contains("uncertain"),
        "the lost merge response is recorded as uncertain"
    );
    assert_eq!(
        fx.fake.gh_pr("acme/app", number).unwrap().merge_attempts,
        1,
        "never merged twice"
    );
}

#[test]
fn human_governance_requires_confirmation_and_denied_blocks() {
    let fx = Fx::with(Decision::Human);
    fx.bind_github("gh", GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    fx.fake.gh_set_branch(
        "acme/app",
        "main",
        "0000000000000000000000000000000000000000",
    );
    fx.fake.gh_set_branch(
        "acme/app",
        "fix",
        "1111111111111111111111111111111111111111",
    );
    let params = json!({"project_id": "proj", "repo": "acme/app", "head": "fix", "base": "main"});
    let e = fx.err("forge.pr.create", params.clone());
    assert_eq!(e.stable_code(), Some("GOVERNANCE.CONFIRMATION_REQUIRED"));
    assert_eq!(
        fx.fake
            .count("POST https://api.github.com/repos/acme/app/pulls"),
        0
    );
    let mut confirmed = params;
    confirmed["confirmed"] = json!(true);
    fx.call("forge.pr.create", confirmed);

    let denied = Fx::with(Decision::Denied);
    denied.bind_github("gh", GH_TOKEN_A);
    denied.confirm_repo("proj", "github.com", "acme/app");
    let e = denied.err(
        "forge.pr.create",
        json!({"project_id": "proj", "repo": "acme/app", "head": "fix", "base": "main", "confirmed": true}),
    );
    assert_eq!(e.stable_code(), Some("GOVERNANCE.DENIED"));
    let _ = Fixed(Decision::Automated);
}

#[test]
fn unpublished_parent_stack_links_prs_and_resumes_an_interrupted_merge() {
    let mut fx = Fx::new();
    fx.bind_github("gh", GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    let repo = stacked_repo(fx.dir.path());
    let repo_s = repo.to_string_lossy().to_string();
    let (a, b) = (rev(&repo, "feat-a"), rev(&repo, "feat-b"));

    // feat-a exists only locally: the stack still forms from the local parent.
    let created = fx.call(
        "stack.create",
        json!({"repo_path": repo_s, "trunk": "main", "account_id": "gh", "repo": "acme/app",
               "legs": [{"branch": "feat-b", "parent": "feat-a"}, {"branch": "feat-a", "parent": "main"}]}),
    );
    let stack = &created["stack"];
    let stack_id = stack["stack_id"].as_str().unwrap().to_owned();
    assert_eq!(stack["legs"][0]["branch"], "feat-a", "root-first order");
    assert_eq!(created["observed"][0]["published"], false);
    let status = fx.call("stack.status", json!({"stack_id": stack_id}));
    assert_eq!(status["health"], "clean");

    // Publish (the fake remote learns the branches), then link PRs root-first.
    fx.fake
        .gh_set_branch("acme/app", "main", &rev(&repo, "main"));
    fx.fake.gh_set_branch("acme/app", "feat-a", &a);
    fx.fake.gh_set_branch("acme/app", "feat-b", &b);
    let linked = fx.call(
        "forge.pr.create",
        json!({"stack_id": stack_id, "project_id": "proj", "command_id": "stack-prs"}),
    );
    let created_prs = linked["created"].as_array().unwrap();
    assert_eq!(created_prs.len(), 2);
    let (pa, pb) = (
        created_prs[0]["pr"]["number"].as_u64().unwrap(),
        created_prs[1]["pr"]["number"].as_u64().unwrap(),
    );
    assert_eq!(fx.fake.gh_pr("acme/app", pb).unwrap().base_ref, "feat-a");
    assert_eq!(fx.of_type("PR.LINK.CHANGED").len(), 2);

    // Interrupt the stack merge right after the first leg's merge is dispatched.
    fx.faults.arm("stack.merge.after_dispatch", 1);
    let e = fx.err(
        "stack.merge",
        json!({"stack_id": stack_id, "project_id": "proj"}),
    );
    assert_eq!(e.stable_code(), Some("CONNECTOR.UNCERTAIN"));
    assert!(
        fx.fake.gh_pr("acme/app", pa).unwrap().merged,
        "leg 1 landed remotely"
    );
    fx.restart();

    // A moved branch is drift: the resumed merge pauses instead of merging unverified code.
    let done = fx.call(
        "stack.merge",
        json!({"stack_id": stack_id, "project_id": "proj"}),
    );
    assert_eq!(
        done["status"], "merged",
        "resumed stack merge did not finish"
    );
    assert_eq!(done["reconciled"], json!(["feat-a"]));
    let b_pr = fx.fake.gh_pr("acme/app", pb).unwrap();
    assert!(b_pr.merged);
    assert_eq!(
        b_pr.base_ref, "main",
        "child retargeted to trunk before merge"
    );
    assert_eq!(
        fx.fake.gh_pr("acme/app", pa).unwrap().merge_attempts,
        1,
        "leg 1 never re-merged"
    );
    let progressed = fx.of_type("BRANCH_STACK.MERGE.PROGRESSED");
    assert!(progressed
        .iter()
        .any(|p| p["merge_state"] == "merged" && p["reconciled"] == true));
}

#[test]
fn stack_merge_verifies_heads_and_restack_rebases_children() {
    let fx = Fx::new();
    fx.bind_github("gh", GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    let repo = stacked_repo(fx.dir.path());
    let repo_s = repo.to_string_lossy().to_string();
    let created = fx.call(
        "stack.create",
        json!({"repo_path": repo_s, "trunk": "main", "account_id": "gh", "repo": "acme/app",
               "legs": [{"branch": "feat-a"}, {"branch": "feat-b", "parent": "feat-a"}]}),
    );
    let stack_id = created["stack"]["stack_id"].as_str().unwrap().to_owned();
    fx.fake
        .gh_set_branch("acme/app", "main", &rev(&repo, "main"));
    fx.fake
        .gh_set_branch("acme/app", "feat-a", &rev(&repo, "feat-a"));
    fx.fake
        .gh_set_branch("acme/app", "feat-b", &rev(&repo, "feat-b"));
    fx.call(
        "forge.pr.create",
        json!({"stack_id": stack_id, "project_id": "proj"}),
    );

    // The remote PR head moves (someone pushed): the merge pauses on head mismatch.
    fx.fake.gh_set_branch(
        "acme/app",
        "feat-a",
        "4444444444444444444444444444444444444444",
    );
    let paused = fx.call(
        "stack.merge",
        json!({"stack_id": stack_id, "project_id": "proj"}),
    );
    assert_eq!(paused["status"], "paused");
    assert_eq!(paused["reason"], "head_mismatch");
    fx.fake
        .gh_set_branch("acme/app", "feat-a", &rev(&repo, "feat-a"));

    // Trunk advances locally: feat-a needs a restack; plan, then execute with CAS.
    common::git(&repo, &["checkout", "-q", "main"]);
    std::fs::write(repo.join("main.txt"), "m\n").unwrap();
    common::git(&repo, &["add", "."]);
    common::git(&repo, &["commit", "-q", "-m", "main moves"]);
    let status = fx.call("stack.status", json!({"stack_id": stack_id}));
    assert_eq!(status["health"], "needs_restack");
    let plan = fx.call(
        "stack.restack",
        json!({"stack_id": stack_id, "dry_run": true}),
    );
    assert_eq!(plan["plan"].as_array().unwrap().len(), 2);
    let gen = status["stack"]["generation"].as_u64().unwrap();
    let done = fx.call(
        "stack.restack",
        json!({"stack_id": stack_id, "expected_generation": gen}),
    );
    assert_eq!(done["restacked"].as_array().unwrap().len(), 2);
    let main = rev(&repo, "main");
    assert_eq!(common::git(&repo, &["merge-base", "main", "feat-b"]), main);
    let e = fx.err(
        "stack.restack",
        json!({"stack_id": stack_id, "expected_generation": gen}),
    );
    assert_eq!(e.stable_code(), Some("STACK.STALE_GENERATION"));
    assert_eq!(
        fx.call("stack.status", json!({"stack_id": stack_id}))["health"],
        "clean"
    );

    // An unpublished rewrite: the PR head no longer matches the local tip → paused, not merged.
    let paused = fx.call(
        "stack.merge",
        json!({"stack_id": stack_id, "project_id": "proj"}),
    );
    assert_eq!(paused["reason"], "head_mismatch");
    assert!(!fx.fake.gh_pr("acme/app", 1).unwrap().merged);
    let listed = fx.call("stack.list", json!({"repo_path": repo_s}));
    assert_eq!(listed["stacks"].as_array().unwrap().len(), 1);
}

#[test]
fn only_real_rebase_conflicts_are_restack_conflicts() {
    let fx = Fx::new();
    let repo = stacked_repo(fx.dir.path());
    let repo_s = repo.to_string_lossy().to_string();
    let created = fx.call(
        "stack.create",
        json!({"repo_path": repo_s, "trunk": "main", "legs": [{"branch": "feat-a"}]}),
    );
    let stack_id = created["stack"]["stack_id"].as_str().unwrap().to_owned();
    // Trunk edits the same file feat-a added: a genuine conflict.
    common::git(&repo, &["checkout", "-q", "main"]);
    std::fs::write(repo.join("a.txt"), "trunk\n").unwrap();
    common::git(&repo, &["add", "."]);
    common::git(&repo, &["commit", "-q", "-m", "conflicting"]);
    let before = rev(&repo, "feat-a");
    let e = fx.err("stack.restack", json!({"stack_id": stack_id}));
    assert_eq!(e.stable_code(), Some("STACK.RESTACK_CONFLICT"));
    assert_eq!(
        e.data.as_ref().unwrap()["conflicted_paths"],
        json!(["a.txt"])
    );
    assert_eq!(
        rev(&repo, "feat-a"),
        before,
        "a failed restack never moves the branch"
    );
}

#[test]
fn restack_blocks_secrets_on_either_side_before_creating_a_worktree() {
    let fx = Fx::new();
    let repo = stacked_repo(fx.dir.path());
    let scratch = fx.dir.path().join("restack-scratch");
    let git = tamma_git::Git::system().unwrap();
    let base = rev(&repo, "main");
    let original = rev(&repo, "feat-a");
    for side in ["feat-a", "main"] {
        common::git(&repo, &["checkout", "-q", side]);
        std::fs::write(repo.join(".env"), "test fixture").unwrap();
        common::git(&repo, &["add", ".env"]);
        common::git(&repo, &["commit", "-qm", "fixture addition"]);
        common::git(&repo, &["rm", ".env"]);
        common::git(&repo, &["commit", "-qm", "fixture removal"]);
        let tip = rev(&repo, "feat-a");
        let target = rev(&repo, "main");
        let err = tamma_connectors::stack::restack_leg(
            &git, &repo, &scratch, "feat-a", &tip, &base, &target,
        )
        .unwrap_err();
        assert_eq!(err.stable_code(), Some("REPO.BLOCKED_SECRET"));
        assert!(!err.data.unwrap().to_string().contains(".env"));
        assert_eq!(rev(&repo, "feat-a"), tip);
        assert!(!scratch.exists());
        if side == "feat-a" {
            common::git(&repo, &["reset", "--hard", &original]);
        }
    }
}

#[test]
fn restack_refuses_repository_checkout_and_merge_drivers() {
    let fx = Fx::new();
    let repo = stacked_repo(fx.dir.path());
    let scratch = fx.dir.path().join("restack-scratch");
    let git = tamma_git::Git::system().unwrap();
    let base = rev(&repo, "main");
    let tip = rev(&repo, "feat-a");
    for setting in ["filter.fixture.smudge", "merge.fixture.driver"] {
        common::git(&repo, &["config", setting, "cat"]);
        let err = tamma_connectors::stack::restack_leg(
            &git, &repo, &scratch, "feat-a", &tip, &base, &base,
        )
        .unwrap_err();
        assert!(err.to_string().contains("checkout filter or merge driver"));
        assert_eq!(rev(&repo, "feat-a"), tip);
        assert!(!scratch.exists());
        common::git(&repo, &["config", "--unset", setting]);
    }
}
