//! Cloud and deploy command-line tools classify as what they change outside this computer.
//!
//! The command map lists none of them, so before these rules a deploy (`flyctl deploy`,
//! `aws s3 sync`, `gcloud run deploy`) was `ACTION.MISSING`: unread, sent to the
//! Orchestrator's model to map. They are the matrix's remote actions now: a deploy or an apply
//! by its own action, and any other form of these tools as `cloud.cli`. The person answers each
//! at the default dial, and the model is never asked.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/walk_budget.rs"]
mod walk_budget;

use tamma_decide::matrix::{
    check_shell_command, shipped_matrix, ActionWhere, CommandMap, ACTION_MISSING,
};

#[test]
fn each_cloud_cli_resolves_to_its_remote_action() {
    let tmp = tempfile::Builder::new().prefix("cc").tempdir().unwrap();
    let project = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    std::fs::write(project.join("x.yaml"), "kind: Pod\n").unwrap();
    let ctx = walk_budget::for_run(&project).with_project_root(&project);
    let matrix = shipped_matrix();
    let map = CommandMap::builtin_ref();
    let cases = [
        ("flyctl deploy", "deploy.production"),
        ("fly deploy", "deploy.production"),
        ("flyctl secrets set A=b", "cloud.cli"),
        ("vercel deploy", "deploy.production"),
        ("vercel --prod", "deploy.production"),
        ("vercel", "cloud.cli"),
        ("netlify deploy --prod", "deploy.production"),
        ("netlify sites:list", "cloud.cli"),
        ("kubectl apply -f x.yaml", "deploy.production"),
        ("kubectl delete pod web", "infra.destroy"),
        ("kubectl get pods", "cloud.cli"),
        ("helm upgrade web ./chart", "deploy.production"),
        ("helm uninstall web", "infra.destroy"),
        ("helm list", "cloud.cli"),
        ("aws s3 sync . s3://b", "cloud.cli"),
        (
            "aws --profile p lambda update-function-code --function-name f",
            "cloud.cli",
        ),
        ("gcloud run deploy web", "deploy.production"),
        ("gcloud app deploy", "deploy.production"),
        ("gcloud compute instances delete vm", "cloud.cli"),
        ("az webapp up", "deploy.production"),
        ("az group delete -n rg", "cloud.cli"),
        ("heroku container:release web", "deploy.production"),
        ("heroku config:set A=b", "cloud.cli"),
        ("firebase deploy", "deploy.production"),
        ("firebase hosting:disable", "cloud.cli"),
        ("wrangler deploy", "deploy.production"),
        ("wrangler publish", "deploy.production"),
        ("wrangler kv key put k v", "cloud.cli"),
        ("wrangler r2 object delete b/k", "cloud.cli"),
        ("terraform apply", "deploy.production"),
        ("terraform destroy", "infra.destroy"),
        ("terraform plan", "cloud.cli"),
        ("pulumi up", "deploy.production"),
        ("pulumi destroy", "infra.destroy"),
        ("pulumi preview", "cloud.cli"),
    ];
    let mut wrong = Vec::new();
    for (command, want) in cases {
        let cls = check_shell_command(matrix, map, &ctx, command).classification;
        let remote = matrix
            .action_by_id(&cls.action_id)
            .is_some_and(|a| a.where_.contains(&ActionWhere::Remote));
        let missing = cls
            .part_decisions
            .iter()
            .any(|p| p.reason == ACTION_MISSING);
        if cls.action_id != want || !remote || missing || cls.level < 85 {
            wrong.push((command, cls.action_id, cls.level, missing));
        }
    }
    assert!(wrong.is_empty(), "not their remote action: {wrong:#?}");
}

/// The one form of these tools the command map lists keeps its own action: a version check is
/// not raised by the rules above.
#[test]
fn a_listed_version_check_keeps_its_own_action() {
    let tmp = tempfile::Builder::new().prefix("cc").tempdir().unwrap();
    let project = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let ctx = walk_budget::for_run(&project).with_project_root(&project);
    let cls = check_shell_command(
        shipped_matrix(),
        CommandMap::builtin_ref(),
        &ctx,
        "wrangler --version",
    )
    .classification;
    assert_eq!(cls.action_id, "fs.read.toolchain");
}
