//! GitLab (SaaS and self-managed) REST v4 adapter.
//!
//! Merge requests map to [`PullRequest`] (`iid` is the number). Inline review uses positioned
//! discussions anchored to `base_sha`/`head_sha`; replies and resolution use native discussion
//! ids. CI maps the latest pipeline for the head SHA to its jobs (`include_retried=true`, so
//! retried attempts stay visible); a job retry targets exactly one job. Merges send `sha`,
//! which GitLab enforces (HTTP 409 when the source branch moved).

use serde_json::{json, Value};

use super::{
    id_str, merge_refusal, s, CheckRun, ForgeCapabilities, ForgeConnector, MergeOutcome,
    MergeStrategy, NewPr, PrUpdate, PullRequest, Reply, ReplyResult, ReviewEvent, ReviewResult,
    ReviewSubmission, Side,
};
use crate::error::{codes, ConnectorError, Result};
use crate::http::{encode_segment, Api, Auth};
use crate::ids::{ConnectorKind, Principal};

#[derive(Debug, Clone, Copy)]
pub struct GitLab;

fn project(repo: &str) -> String {
    format!("/projects/{}", encode_segment(repo))
}

pub(crate) fn map_mr(v: &Value) -> PullRequest {
    let state = match v["state"].as_str() {
        Some("opened") => "open",
        Some("merged") => "merged",
        _ => "closed",
    };
    let mergeable = match v["detailed_merge_status"]
        .as_str()
        .or_else(|| v["merge_status"].as_str())
    {
        Some("mergeable" | "can_be_merged") => "clean",
        Some("broken_status" | "conflict" | "cannot_be_merged") => "conflicting",
        Some("not_approved" | "blocked_status" | "discussions_not_resolved") => "blocked",
        _ => "unknown",
    };
    PullRequest {
        number: v["iid"].as_u64().unwrap_or_default(),
        title: s(v, "title"),
        body: s(v, "description"),
        state: state.to_owned(),
        draft: v["draft"].as_bool().unwrap_or(false),
        head_ref: s(v, "source_branch"),
        head_sha: v["sha"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| s(&v["diff_refs"], "head_sha")),
        base_ref: s(v, "target_branch"),
        merged: state == "merged",
        merge_sha: v["merge_commit_sha"]
            .as_str()
            .or_else(|| v["squash_commit_sha"].as_str())
            .map(str::to_owned),
        mergeable: mergeable.to_owned(),
        url: s(v, "web_url"),
        updated_at: s(v, "updated_at"),
        // Not read: only GitHub pull requests are edited (`forge.pr.edit`).
        author: None,
    }
}

fn job_status(raw: &str) -> (&'static str, Option<&'static str>) {
    match raw {
        "success" => ("completed", Some("success")),
        "failed" => ("completed", Some("failure")),
        "canceled" => ("completed", Some("cancelled")),
        "skipped" => ("completed", Some("skipped")),
        "manual" => ("completed", Some("action_required")),
        "running" => ("in_progress", None),
        _ => ("queued", None),
    }
}

impl ForgeConnector for GitLab {
    fn kind(&self) -> ConnectorKind {
        ConnectorKind::Gitlab
    }

    fn capabilities(&self) -> ForgeCapabilities {
        ForgeCapabilities {
            pr_read: true,
            pr_write: true,
            review_inline: true,
            review_reply: true,
            review_resolve: true,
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
            login: s(&v, "username"),
        })
    }

    fn create_pr(&self, api: &Api<'_>, repo: &str, pr: &NewPr) -> Result<PullRequest> {
        let body = json!({
            "source_branch": pr.head, "target_branch": pr.base,
            "title": if pr.draft { format!("Draft: {}", pr.title) } else { pr.title.clone() },
            "description": pr.body,
        });
        Ok(map_mr(&api.json(
            "POST",
            &format!("{}/merge_requests", project(repo)),
            Some(&body),
        )?))
    }

    fn get_pr(&self, api: &Api<'_>, repo: &str, number: u64) -> Result<PullRequest> {
        Ok(map_mr(&api.json(
            "GET",
            &format!("{}/merge_requests/{number}", project(repo)),
            None,
        )?))
    }

    fn list_prs(&self, api: &Api<'_>, repo: &str) -> Result<Vec<PullRequest>> {
        let v = api.json(
            "GET",
            &format!("{}/merge_requests?state=all&per_page=100", project(repo)),
            None,
        )?;
        Ok(v.as_array()
            .map(|a| a.iter().map(map_mr).collect())
            .unwrap_or_default())
    }

    fn update_pr(
        &self,
        api: &Api<'_>,
        repo: &str,
        number: u64,
        update: &PrUpdate,
    ) -> Result<PullRequest> {
        let mut body = json!({});
        if let Some(t) = &update.title {
            body["title"] = json!(t);
        }
        if let Some(d) = &update.body {
            body["description"] = json!(d);
        }
        if let Some(b) = &update.base {
            body["target_branch"] = json!(b);
        }
        Ok(map_mr(&api.json(
            "PUT",
            &format!("{}/merge_requests/{number}", project(repo)),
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
        let mr = self.get_pr(api, repo, number)?;
        if mr.head_sha != review.commit_sha {
            return Err(ConnectorError::conflict(
                codes::STALE_ANCHOR,
                "the reviewed head is no longer the merge request head; re-anchor the review",
            ));
        }
        let base = project(repo);
        let mut comment_ids = Vec::new();
        for c in &review.comments {
            let base_sha = review.base_sha.clone().unwrap_or_default();
            let position = if c.side == Side::Left {
                json!({"position_type": "text", "base_sha": base_sha, "start_sha": base_sha, "head_sha": review.commit_sha, "old_path": c.path, "old_line": c.line})
            } else {
                json!({"position_type": "text", "base_sha": base_sha, "start_sha": base_sha, "head_sha": review.commit_sha, "new_path": c.path, "new_line": c.line})
            };
            let d = api.json(
                "POST",
                &format!("{base}/merge_requests/{number}/discussions"),
                Some(&json!({"body": c.body, "position": position})),
            )?;
            comment_ids.push(id_str(&d["id"]));
        }
        if !review.body.is_empty() {
            api.json(
                "POST",
                &format!("{base}/merge_requests/{number}/notes"),
                Some(&json!({"body": review.body})),
            )?;
        }
        let state = match review.event {
            ReviewEvent::Approve => {
                api.json(
                    "POST",
                    &format!("{base}/merge_requests/{number}/approve"),
                    Some(&json!({"sha": review.commit_sha})),
                )?;
                "approved"
            }
            ReviewEvent::RequestChanges => "changes_requested",
            ReviewEvent::Comment => "commented",
        };
        Ok(ReviewResult {
            id: format!(
                "mr-{number}-{}",
                review.commit_sha.chars().take(12).collect::<String>()
            ),
            state: state.to_owned(),
            commit_sha: review.commit_sha.clone(),
            comment_ids,
        })
    }

    fn reply(&self, api: &Api<'_>, repo: &str, number: u64, reply: &Reply) -> Result<ReplyResult> {
        let base = format!(
            "{}/merge_requests/{number}/discussions/{}",
            project(repo),
            encode_segment(&reply.thread_id)
        );
        let v = api.json(
            "POST",
            &format!("{base}/notes"),
            Some(&json!({"body": reply.body})),
        )?;
        if reply.resolve {
            api.json("PUT", &format!("{base}?resolved=true"), Some(&json!({})))?;
        }
        Ok(ReplyResult {
            id: id_str(&v["id"]),
            resolved: reply.resolve,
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
        if strategy == MergeStrategy::Rebase {
            return Err(super::unsupported(
                self.kind(),
                "rebase merges through the merge endpoint (configure the project merge method)",
            ));
        }
        let body = json!({"sha": expected_head_sha, "squash": strategy == MergeStrategy::Squash});
        let v = api
            .json(
                "PUT",
                &format!("{}/merge_requests/{number}/merge", project(repo)),
                Some(&body),
            )
            .map_err(|e| merge_refusal(e, expected_head_sha))?;
        let mr = map_mr(&v);
        Ok(MergeOutcome {
            merged: mr.merged,
            sha: mr.merge_sha,
        })
    }

    fn checks(&self, api: &Api<'_>, repo: &str, sha: &str) -> Result<Vec<CheckRun>> {
        let base = project(repo);
        let pipelines = api.json(
            "GET",
            &format!("{base}/pipelines?sha={sha}&per_page=1"),
            None,
        )?;
        let Some(pipeline) = pipelines.as_array().and_then(|a| a.first()) else {
            return Ok(Vec::new());
        };
        let jobs = api.json(
            "GET",
            &format!(
                "{base}/pipelines/{}/jobs?include_retried=true&per_page=100",
                id_str(&pipeline["id"])
            ),
            None,
        )?;
        Ok(jobs
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|j| {
                        let (status, conclusion) = job_status(j["status"].as_str().unwrap_or(""));
                        CheckRun {
                            check_id: id_str(&j["id"]),
                            name: s(j, "name"),
                            status: status.to_owned(),
                            conclusion: conclusion.map(str::to_owned),
                            head_sha: sha.to_owned(),
                            provider: "gitlab-ci".to_owned(),
                            rerunnable: true,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    fn job_log(&self, api: &Api<'_>, repo: &str, job_id: &str) -> Result<String> {
        api.text(&format!("{}/jobs/{job_id}/trace", project(repo)))
    }

    fn rerun_job(&self, api: &Api<'_>, repo: &str, job_id: &str) -> Result<()> {
        api.json(
            "POST",
            &format!("{}/jobs/{job_id}/retry", project(repo)),
            Some(&json!({})),
        )?;
        Ok(())
    }
}
