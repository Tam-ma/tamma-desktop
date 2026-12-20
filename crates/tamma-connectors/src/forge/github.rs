//! GitHub (github.com and GitHub Enterprise Server) REST adapter.
//!
//! Pulls, reviews and review-comment replies use the REST v3 surface; CI uses check runs for
//! the PR head (`filter=all`, so rerun attempts stay visible). GitHub Actions jobs share their
//! id with their check run, which makes selective job rerun exact; checks from external apps
//! are reported but never rerun here. Merges send `sha`, which GitHub enforces server-side
//! (HTTP 409 when the head moved).

use serde_json::{json, Value};

use super::{
    id_str, merge_refusal, s, unsupported, CheckRun, ForgeCapabilities, ForgeConnector,
    MergeOutcome, MergeStrategy, NewPr, PrUpdate, PullRequest, Reply, ReplyResult, ReviewEvent,
    ReviewResult, ReviewSubmission, Side,
};
use crate::error::{codes, ConnectorError, Result};
use crate::http::{encode_segment, Api, Auth};
use crate::ids::{ConnectorKind, Principal};

#[derive(Debug, Clone, Copy)]
pub struct GitHub;

pub(crate) fn map_pr(v: &Value) -> PullRequest {
    let merged = v["merged"].as_bool().unwrap_or(false) || v["merged_at"].as_str().is_some();
    let state = if merged {
        "merged".to_owned()
    } else {
        s(v, "state")
    };
    let mergeable = match (v["mergeable"].as_bool(), v["mergeable_state"].as_str()) {
        (_, Some("dirty")) | (Some(false), _) => "conflicting",
        (_, Some("blocked")) => "blocked",
        (Some(true), _) => "clean",
        _ => "unknown",
    };
    PullRequest {
        number: v["number"].as_u64().unwrap_or_default(),
        title: s(v, "title"),
        body: s(v, "body"),
        state,
        draft: v["draft"].as_bool().unwrap_or(false),
        head_ref: s(&v["head"], "ref"),
        head_sha: s(&v["head"], "sha"),
        base_ref: s(&v["base"], "ref"),
        merged,
        merge_sha: if merged {
            v["merge_commit_sha"].as_str().map(str::to_owned)
        } else {
            None
        },
        mergeable: mergeable.to_owned(),
        url: s(v, "html_url"),
        updated_at: s(v, "updated_at"),
        author: v["user"]["login"].as_str().map(str::to_owned),
    }
}

fn map_check(v: &Value) -> CheckRun {
    let provider = v["app"]["slug"].as_str().unwrap_or("external").to_owned();
    CheckRun {
        check_id: id_str(&v["id"]),
        name: s(v, "name"),
        status: s(v, "status"),
        conclusion: v["conclusion"].as_str().map(str::to_owned),
        head_sha: s(v, "head_sha"),
        rerunnable: provider == "github-actions",
        provider,
    }
}

impl ForgeConnector for GitHub {
    fn kind(&self) -> ConnectorKind {
        ConnectorKind::Github
    }

    fn capabilities(&self) -> ForgeCapabilities {
        ForgeCapabilities {
            pr_read: true,
            pr_write: true,
            review_inline: true,
            review_reply: true,
            review_resolve: false,
            ci_checks: true,
            ci_logs: true,
            ci_rerun_job: true,
            merge_head_guard: true,
        }
    }

    fn auth(&self, _username: Option<&str>) -> Auth {
        Auth::Bearer
    }

    fn whoami(&self, api: &Api<'_>) -> Result<Principal> {
        let v = api.json("GET", "/user", None)?;
        Ok(Principal {
            id: id_str(&v["id"]),
            login: s(&v, "login"),
        })
    }

    fn create_pr(&self, api: &Api<'_>, repo: &str, pr: &NewPr) -> Result<PullRequest> {
        let body = json!({"title": pr.title, "body": pr.body, "head": pr.head, "base": pr.base, "draft": pr.draft});
        Ok(map_pr(&api.json(
            "POST",
            &format!("/repos/{repo}/pulls"),
            Some(&body),
        )?))
    }

    fn get_pr(&self, api: &Api<'_>, repo: &str, number: u64) -> Result<PullRequest> {
        Ok(map_pr(&api.json(
            "GET",
            &format!("/repos/{repo}/pulls/{number}"),
            None,
        )?))
    }

    fn list_prs(&self, api: &Api<'_>, repo: &str) -> Result<Vec<PullRequest>> {
        let mut out = Vec::new();
        for page in 1..=50u32 {
            let v = api.json(
                "GET",
                &format!("/repos/{repo}/pulls?state=all&per_page=100&page={page}"),
                None,
            )?;
            let items = v.as_array().cloned().unwrap_or_default();
            let n = items.len();
            out.extend(items.iter().map(map_pr));
            if n < 100 {
                break;
            }
        }
        Ok(out)
    }

    fn update_pr(
        &self,
        api: &Api<'_>,
        repo: &str,
        number: u64,
        update: &PrUpdate,
    ) -> Result<PullRequest> {
        let body = serde_json::to_value(update)?;
        Ok(map_pr(&api.json(
            "PATCH",
            &format!("/repos/{repo}/pulls/{number}"),
            Some(&body),
        )?))
    }

    fn pr_labels(&self, api: &Api<'_>, repo: &str, number: u64) -> Result<Vec<String>> {
        // A pull request's labels are its issue's.
        let v = api.json("GET", &format!("/repos/{repo}/issues/{number}"), None)?;
        Ok(label_names(&v))
    }

    fn repo_label_exists(&self, api: &Api<'_>, repo: &str, name: &str) -> Result<bool> {
        match api.json(
            "GET",
            &format!("/repos/{repo}/labels/{}", encode_segment(name)),
            None,
        ) {
            Ok(v) => Ok(v["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))),
            Err(e) if e.code == tamma_core::ErrorCode::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn add_pr_labels(
        &self,
        api: &Api<'_>,
        repo: &str,
        number: u64,
        labels: &[String],
    ) -> Result<Vec<String>> {
        // POST adds to the labels already there (a PATCH of the whole set would overwrite a
        // label someone put on meanwhile).
        let v = api.json(
            "POST",
            &format!("/repos/{repo}/issues/{number}/labels"),
            Some(&json!({"labels": labels})),
        )?;
        Ok(label_list(&v))
    }

    fn remove_pr_label(
        &self,
        api: &Api<'_>,
        repo: &str,
        number: u64,
        name: &str,
    ) -> Result<Vec<String>> {
        match api.json(
            "DELETE",
            &format!(
                "/repos/{repo}/issues/{number}/labels/{}",
                encode_segment(name)
            ),
            None,
        ) {
            Ok(v) => Ok(label_list(&v)),
            // Already off: read what is there.
            Err(e) if e.code == tamma_core::ErrorCode::NotFound => {
                self.pr_labels(api, repo, number)
            }
            Err(e) => Err(e),
        }
    }

    fn review(
        &self,
        api: &Api<'_>,
        repo: &str,
        number: u64,
        review: &ReviewSubmission,
    ) -> Result<ReviewResult> {
        let event = match review.event {
            ReviewEvent::Approve => "APPROVE",
            ReviewEvent::RequestChanges => "REQUEST_CHANGES",
            ReviewEvent::Comment => "COMMENT",
        };
        let comments: Vec<Value> = review
            .comments
            .iter()
            .map(|c| {
                json!({
                    "path": c.path,
                    "line": c.line,
                    "side": if c.side == Side::Left { "LEFT" } else { "RIGHT" },
                    "body": c.body,
                })
            })
            .collect();
        let body = json!({"commit_id": review.commit_sha, "body": review.body, "event": event, "comments": comments});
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
                        "the reviewed head is no longer the pull request head; re-anchor the review",
                    )
                } else {
                    e
                }
            })?;
        Ok(ReviewResult {
            id: id_str(&v["id"]),
            state: s(&v, "state"),
            commit_sha: s(&v, "commit_id"),
            comment_ids: v["comment_ids"]
                .as_array()
                .map(|a| a.iter().map(id_str).collect())
                .unwrap_or_default(),
        })
    }

    fn reply(&self, api: &Api<'_>, repo: &str, number: u64, reply: &Reply) -> Result<ReplyResult> {
        if reply.resolve {
            return Err(unsupported(
                self.kind(),
                "resolving review threads through the REST adapter",
            ));
        }
        let v = api.json(
            "POST",
            &format!(
                "/repos/{repo}/pulls/{number}/comments/{}/replies",
                reply.thread_id
            ),
            Some(&json!({"body": reply.body})),
        )?;
        Ok(ReplyResult {
            id: id_str(&v["id"]),
            resolved: false,
        })
    }

    fn merge(
        &self,
        api: &Api<'_>,
        repo: &str,
        number: u64,
        expected_head_sha: &str,
        strategy: MergeStrategy,
    ) -> Result<MergeOutcome> {
        let body = json!({"sha": expected_head_sha, "merge_method": strategy.as_str()});
        let v = api
            .json(
                "PUT",
                &format!("/repos/{repo}/pulls/{number}/merge"),
                Some(&body),
            )
            .map_err(|e| merge_refusal(e, expected_head_sha))?;
        Ok(MergeOutcome {
            merged: v["merged"].as_bool().unwrap_or(false),
            sha: v["sha"].as_str().map(str::to_owned),
        })
    }

    fn checks(&self, api: &Api<'_>, repo: &str, sha: &str) -> Result<Vec<CheckRun>> {
        let v = api.json(
            "GET",
            &format!("/repos/{repo}/commits/{sha}/check-runs?filter=all&per_page=100"),
            None,
        )?;
        Ok(v["check_runs"]
            .as_array()
            .map(|a| a.iter().map(map_check).collect())
            .unwrap_or_default())
    }

    fn job_log(&self, api: &Api<'_>, repo: &str, job_id: &str) -> Result<String> {
        api.text(&format!("/repos/{repo}/actions/jobs/{job_id}/logs"))
    }

    fn rerun_job(&self, api: &Api<'_>, repo: &str, job_id: &str) -> Result<()> {
        api.json(
            "POST",
            &format!("/repos/{repo}/actions/jobs/{job_id}/rerun"),
            Some(&json!({})),
        )?;
        Ok(())
    }
}

/// The label names of a GitHub label list (`[{"name": …}]`).
fn label_list(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l["name"].as_str().map(str::to_owned))
        .collect()
}

/// The label names of a GitHub issue or pull request object.
fn label_names(v: &Value) -> Vec<String> {
    v["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l["name"].as_str().map(str::to_owned))
        .collect()
}
