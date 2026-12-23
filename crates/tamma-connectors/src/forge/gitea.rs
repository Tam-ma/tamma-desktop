//! Gitea / Forgejo REST v1 adapter.
//!
//! Pulls, reviews with inline comments and guarded merges (`head_commit_id`, enforced by the
//! server since Gitea 1.17 / all Forgejo releases) are supported. CI is read from commit
//! statuses; the public API exposes neither per-job logs nor per-job reruns, and has no
//! endpoint to reply to a single review thread, so those capabilities are reported as
//! unsupported instead of being approximated.

use serde_json::{json, Value};

use super::{
    id_str, merge_refusal, s, unsupported, CheckRun, ForgeCapabilities, ForgeConnector,
    MergeOutcome, MergeStrategy, NewPr, PrUpdate, PullRequest, Reply, ReplyResult, ReviewEvent,
    ReviewResult, ReviewSubmission,
};
use crate::error::{codes, ConnectorError, Result};
use crate::http::{Api, Auth};
use crate::ids::{ConnectorKind, Principal};

#[derive(Debug, Clone, Copy)]
pub struct Gitea;

fn map_pull(v: &Value) -> PullRequest {
    let merged = v["merged"].as_bool().unwrap_or(false);
    PullRequest {
        number: v["number"].as_u64().unwrap_or_default(),
        title: s(v, "title"),
        body: s(v, "body"),
        state: if merged {
            "merged".into()
        } else {
            s(v, "state")
        },
        draft: v["draft"].as_bool().unwrap_or(false),
        head_ref: s(&v["head"], "ref"),
        head_sha: s(&v["head"], "sha"),
        base_ref: s(&v["base"], "ref"),
        merged,
        // An open pull request can carry a trial-merge SHA: only a merged one names its merge.
        merge_sha: if merged {
            v["merge_commit_sha"].as_str().map(str::to_owned)
        } else {
            None
        },
        mergeable: match v["mergeable"].as_bool() {
            Some(true) => "clean",
            Some(false) => "conflicting",
            None => "unknown",
        }
        .to_owned(),
        url: s(v, "html_url"),
        updated_at: s(v, "updated_at"),
        // Not read: only GitHub pull requests are edited (`forge.pr.edit`).
        author: None,
    }
}

impl ForgeConnector for Gitea {
    fn kind(&self) -> ConnectorKind {
        ConnectorKind::Gitea
    }

    fn capabilities(&self) -> ForgeCapabilities {
        ForgeCapabilities {
            pr_read: true,
            pr_write: true,
            review_inline: true,
            review_reply: false,
            review_resolve: false,
            ci_checks: true,
            ci_logs: false,
            ci_rerun_job: false,
            merge_head_guard: true,
        }
    }

    fn auth(&self, _username: Option<&str>) -> Auth {
        Auth::Token
    }

    fn whoami(&self, api: &Api<'_>) -> Result<Principal> {
        let v = api.json("GET", "/user", None)?;
        Ok(Principal {
            id: id_str(&v["id"]),
            login: s(&v, "login"),
        })
    }

    fn create_pr(&self, api: &Api<'_>, repo: &str, pr: &NewPr) -> Result<PullRequest> {
        let title = if pr.draft {
            format!("WIP: {}", pr.title)
        } else {
            pr.title.clone()
        };
        let body = json!({"head": pr.head, "base": pr.base, "title": title, "body": pr.body});
        Ok(map_pull(&api.json(
            "POST",
            &format!("/repos/{repo}/pulls"),
            Some(&body),
        )?))
    }

    fn get_pr(&self, api: &Api<'_>, repo: &str, number: u64) -> Result<PullRequest> {
        Ok(map_pull(&api.json(
            "GET",
            &format!("/repos/{repo}/pulls/{number}"),
            None,
        )?))
    }

    fn list_prs(&self, api: &Api<'_>, repo: &str) -> Result<Vec<PullRequest>> {
        let v = api.json(
            "GET",
            &format!("/repos/{repo}/pulls?state=all&limit=50"),
            None,
        )?;
        Ok(v.as_array()
            .map(|a| a.iter().map(map_pull).collect())
            .unwrap_or_default())
    }

    fn update_pr(
        &self,
        api: &Api<'_>,
        repo: &str,
        number: u64,
        update: &PrUpdate,
    ) -> Result<PullRequest> {
        let body = serde_json::to_value(update)?;
        Ok(map_pull(&api.json(
            "PATCH",
            &format!("/repos/{repo}/pulls/{number}"),
            Some(&body),
        )?))
    }

    fn review(
        &self,
        api: &Api<'_>,
        repo: &str,
        number: u64,
        review: &ReviewSubmission,
    ) -> Result<ReviewResult> {
        let event = match review.event {
            ReviewEvent::Approve => "APPROVED",
            ReviewEvent::RequestChanges => "REQUEST_CHANGES",
            ReviewEvent::Comment => "COMMENT",
        };
        let comments: Vec<Value> = review
            .comments
            .iter()
            .map(|c| {
                if c.side == super::Side::Left {
                    json!({"path": c.path, "body": c.body, "old_position": c.line})
                } else {
                    json!({"path": c.path, "body": c.body, "new_position": c.line})
                }
            })
            .collect();
        let body = json!({"event": event, "body": review.body, "commit_id": review.commit_sha, "comments": comments});
        let v = api
            .json(
                "POST",
                &format!("/repos/{repo}/pulls/{number}/reviews"),
                Some(&body),
            )
            .map_err(|e| {
                if e.data.as_ref().and_then(|d| d["status"].as_u64()) == Some(422) {
                    ConnectorError::conflict(
                        codes::STALE_ANCHOR,
                        "the reviewed head is no longer the pull request head",
                    )
                } else {
                    e
                }
            })?;
        Ok(ReviewResult {
            id: id_str(&v["id"]),
            state: s(&v, "state"),
            commit_sha: s(&v, "commit_id"),
            comment_ids: Vec::new(),
        })
    }

    fn reply(
        &self,
        _api: &Api<'_>,
        _repo: &str,
        _number: u64,
        _reply: &Reply,
    ) -> Result<ReplyResult> {
        Err(unsupported(
            self.kind(),
            "replying to a single review thread",
        ))
    }

    fn merge(
        &self,
        api: &Api<'_>,
        repo: &str,
        number: u64,
        expected_head_sha: &str,
        strategy: MergeStrategy,
    ) -> Result<MergeOutcome> {
        let body = json!({"Do": strategy.as_str(), "head_commit_id": expected_head_sha});
        api.json(
            "POST",
            &format!("/repos/{repo}/pulls/{number}/merge"),
            Some(&body),
        )
        .map_err(|e| merge_refusal(e, expected_head_sha))?;
        // The merge endpoint returns no body; read the merge commit back.
        let pr = self.get_pr(api, repo, number)?;
        Ok(MergeOutcome {
            merged: pr.merged,
            sha: pr.merge_sha,
        })
    }

    fn checks(&self, api: &Api<'_>, repo: &str, sha: &str) -> Result<Vec<CheckRun>> {
        let v = api.json(
            "GET",
            &format!("/repos/{repo}/commits/{sha}/statuses?limit=50"),
            None,
        )?;
        Ok(v.as_array()
            .map(|a| {
                a.iter()
                    .map(|st| {
                        let (status, conclusion) =
                            match st["status"].as_str().or_else(|| st["state"].as_str()) {
                                Some("success") => ("completed", Some("success")),
                                Some("failure" | "error") => ("completed", Some("failure")),
                                Some("warning") => ("completed", Some("neutral")),
                                _ => ("in_progress", None),
                            };
                        CheckRun {
                            check_id: id_str(&st["id"]),
                            name: s(st, "context"),
                            status: status.to_owned(),
                            conclusion: conclusion.map(str::to_owned),
                            head_sha: sha.to_owned(),
                            provider: "commit-status".to_owned(),
                            rerunnable: false,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    fn job_log(&self, _api: &Api<'_>, _repo: &str, _job_id: &str) -> Result<String> {
        Err(unsupported(self.kind(), "CI job logs"))
    }

    fn rerun_job(&self, _api: &Api<'_>, _repo: &str, _job_id: &str) -> Result<()> {
        Err(unsupported(self.kind(), "rerunning a single CI job"))
    }
}

#[cfg(test)]
mod tests {
    use super::map_pull;
    use serde_json::json;

    /// An open pull request's trial-merge SHA is never taken for a merge.
    #[test]
    fn an_open_pull_request_has_no_merge_sha_even_with_a_trial_merge() {
        let sha = "a".repeat(40);
        let open = map_pull(&json!({"number": 1, "merged": false, "merge_commit_sha": sha}));
        assert!(!open.merged && open.merge_sha.is_none(), "{open:?}");
        let merged = map_pull(&json!({"number": 1, "merged": true, "merge_commit_sha": sha}));
        assert!(merged.merged && merged.merge_sha.as_deref() == Some(sha.as_str()));
    }
}
