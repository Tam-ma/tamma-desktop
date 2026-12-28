//! Fake GitHub: pull requests, reviews, guarded merges, check runs with job logs and
//! single-job reruns, and Projects v2 fields/items over GraphQL.

use std::collections::{BTreeMap, HashMap};

use serde_json::{json, Value};

use super::{err_resp, fake_sha, json_resp, query_param, FakeUser};
use crate::http::HttpResponse;

/// A fake pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhPr {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub open: bool,
    pub draft: bool,
    pub head_ref: String,
    pub head_sha: String,
    pub base_ref: String,
    pub merged: bool,
    pub merge_sha: Option<String>,
    pub updated_at: String,
    pub merge_attempts: u32,
    pub labels: Vec<String>,
    /// How many PATCH requests reached it (for idempotency tests).
    pub patches: u32,
    /// Someone else edits the description once this many more reads have been served.
    pub edited_after_reads: Option<u32>,
    /// The login that opened it.
    pub author: String,
    /// Taking this label off is refused (`422`) this many more times.
    pub label_removal_refused: Option<(String, u32)>,
}

/// A fake check run (a GitHub Actions job when `actions`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhCheck {
    pub id: u64,
    pub name: String,
    pub head_sha: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub actions: bool,
    pub log: String,
}

/// A fake issue with its comments and the pull requests that mention it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhIssue {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub open: bool,
    pub labels: Vec<String>,
    /// The login that opened it.
    pub author: String,
    /// `(author, body)` in posting order.
    pub comments: Vec<(String, String)>,
    /// Pull request numbers (same repository) that cross-reference the issue.
    pub linked_prs: Vec<u64>,
    pub updated_at: String,
    /// How many PATCH requests changed it (for idempotency tests).
    pub patches: u32,
}

#[derive(Debug, Default)]
struct Repo {
    branches: HashMap<String, String>,
    prs: BTreeMap<u64, GhPr>,
    reviews: u64,
    issues: BTreeMap<u64, GhIssue>,
    /// Open Dependabot alert numbers with their update times.
    alerts: BTreeMap<u64, String>,
    next_comment: u64,
    /// The repository's labels. GitHub creates a missing one when it is put on an issue.
    labels: Vec<String>,
}

#[derive(Debug, Default)]
struct Project {
    title: String,
    fields: Vec<Value>,
    items: Vec<Value>,
}

#[derive(Debug, Default)]
pub(super) struct GitHub {
    repos: HashMap<String, Repo>,
    checks: Vec<(String, GhCheck)>,
    next_check: u64,
    projects: HashMap<String, Project>,
    /// The merge endpoint answers `200` with `"merged": false` and merges nothing.
    pub(super) merge_answers_unmerged: bool,
}

fn pr_json(repo: &str, p: &GhPr) -> Value {
    json!({
        "number": p.number, "title": p.title, "body": p.body,
        "state": if p.open { "open" } else { "closed" },
        "draft": p.draft, "merged": p.merged,
        "merged_at": if p.merged { json!(p.updated_at) } else { Value::Null },
        "merge_commit_sha": p.merge_sha,
        "mergeable": true, "mergeable_state": "clean",
        "head": {"ref": p.head_ref, "sha": p.head_sha},
        "base": {"ref": p.base_ref},
        "user": {"login": p.author},
        "html_url": format!("https://github.com/{repo}/pull/{}", p.number),
        "updated_at": p.updated_at,
        "labels": p.labels.iter().map(|l| json!({"name": l})).collect::<Vec<_>>(),
    })
}

fn issue_json(repo: &str, i: &GhIssue) -> Value {
    json!({
        "number": i.number, "title": i.title, "body": i.body,
        "state": if i.open { "open" } else { "closed" },
        "labels": i.labels.iter().map(|l| json!({"name": l})).collect::<Vec<_>>(),
        "user": {"login": i.author},
        "html_url": format!("https://github.com/{repo}/issues/{}", i.number),
        "updated_at": i.updated_at,
    })
}

fn check_json(c: &GhCheck) -> Value {
    json!({
        "id": c.id, "name": c.name, "head_sha": c.head_sha, "status": c.status,
        "conclusion": c.conclusion,
        "app": {"slug": if c.actions { "github-actions" } else { "external-ci" }},
    })
}

impl GitHub {
    pub(super) fn set_branch(&mut self, repo: &str, branch: &str, sha: &str, now: &str) {
        let r = self.repos.entry(repo.to_owned()).or_default();
        r.branches.insert(branch.to_owned(), sha.to_owned());
        for p in r.prs.values_mut() {
            if p.open && p.head_ref == branch && p.head_sha != sha {
                p.head_sha = sha.to_owned();
                p.updated_at = now.to_owned();
            }
        }
    }

    pub(super) fn add_check(
        &mut self,
        repo: &str,
        sha: &str,
        name: &str,
        conclusion: Option<&str>,
        actions: bool,
        log: &str,
    ) -> u64 {
        self.next_check += 1;
        let id = 1000 + self.next_check;
        self.checks.push((
            repo.to_owned(),
            GhCheck {
                id,
                name: name.to_owned(),
                head_sha: sha.to_owned(),
                status: if conclusion.is_some() {
                    "completed"
                } else {
                    "in_progress"
                }
                .into(),
                conclusion: conclusion.map(str::to_owned),
                actions,
                log: log.to_owned(),
            },
        ));
        id
    }

    pub(super) fn complete_check(&mut self, id: u64, conclusion: &str) {
        if let Some((_, c)) = self.checks.iter_mut().find(|(_, c)| c.id == id) {
            c.status = "completed".into();
            c.conclusion = Some(conclusion.to_owned());
        }
    }

    pub(super) fn pr(&self, repo: &str, number: u64) -> Option<GhPr> {
        self.repos.get(repo)?.prs.get(&number).cloned()
    }

    pub(super) fn checks_for(&self, repo: &str, sha: &str) -> Vec<GhCheck> {
        self.checks
            .iter()
            .filter(|(r, c)| r == repo && c.head_sha == sha)
            .map(|(_, c)| c.clone())
            .collect()
    }

    pub(super) fn add_repo_label(&mut self, repo: &str, name: &str) {
        let r = self.repos.entry(repo.to_owned()).or_default();
        if !r.labels.iter().any(|l| l.eq_ignore_ascii_case(name)) {
            r.labels.push(name.to_owned());
        }
    }

    pub(super) fn repo_labels(&self, repo: &str) -> Vec<String> {
        self.repos
            .get(repo)
            .map(|r| r.labels.clone())
            .unwrap_or_default()
    }

    pub(super) fn set_pr_text(&mut self, repo: &str, number: u64, body: &str, labels: &[&str]) {
        let p = self
            .repos
            .entry(repo.to_owned())
            .or_default()
            .prs
            .entry(number)
            .or_insert_with(|| GhPr {
                number,
                title: format!("PR {number}"),
                body: String::new(),
                open: true,
                draft: false,
                head_ref: format!("pr-{number}"),
                head_sha: fake_sha(&format!("{repo}#{number}")),
                base_ref: "main".into(),
                merged: false,
                merge_sha: None,
                updated_at: String::new(),
                merge_attempts: 0,
                labels: Vec::new(),
                patches: 0,
                edited_after_reads: None,
                author: "someone-else".into(),
                label_removal_refused: None,
            });
        body.clone_into(&mut p.body);
        p.labels = labels.iter().map(|l| (*l).to_owned()).collect();
    }

    pub(super) fn edit_pr_after_reads(&mut self, repo: &str, number: u64, reads: u32) {
        if let Some(p) = self
            .repos
            .get_mut(repo)
            .and_then(|r| r.prs.get_mut(&number))
        {
            p.edited_after_reads = Some(reads);
        }
    }

    /// Gives pull request `number` (added when missing) other branches and another author,
    /// as a pull request with the same number in a recreated repository would have.
    pub(super) fn replace_pr(
        &mut self,
        repo: &str,
        number: u64,
        head: &str,
        base: &str,
        author: &str,
    ) {
        self.set_pr_text(repo, number, "", &[]);
        if let Some(p) = self
            .repos
            .get_mut(repo)
            .and_then(|r| r.prs.get_mut(&number))
        {
            head.clone_into(&mut p.head_ref);
            base.clone_into(&mut p.base_ref);
            author.clone_into(&mut p.author);
        }
    }

    pub(super) fn refuse_label_removal(
        &mut self,
        repo: &str,
        number: u64,
        label: &str,
        times: u32,
    ) {
        if let Some(p) = self
            .repos
            .get_mut(repo)
            .and_then(|r| r.prs.get_mut(&number))
        {
            p.label_removal_refused = Some((label.to_owned(), times));
        }
    }

    pub(super) fn set_pr_head(&mut self, repo: &str, number: u64, sha: &str) {
        if let Some(p) = self
            .repos
            .get_mut(repo)
            .and_then(|r| r.prs.get_mut(&number))
        {
            sha.clone_into(&mut p.head_sha);
        }
    }

    pub(super) fn set_pr_merge_sha(&mut self, repo: &str, number: u64, sha: &str) {
        if let Some(r) = self.repos.get_mut(repo) {
            if let Some(p) = r.prs.get_mut(&number) {
                p.merge_sha = Some(sha.to_owned());
                let base = p.base_ref.clone();
                r.branches.insert(base, sha.to_owned());
            }
        }
    }

    pub(super) fn merge_external(&mut self, repo: &str, number: u64, now: &str) {
        if let Some(p) = self
            .repos
            .get_mut(repo)
            .and_then(|r| r.prs.get_mut(&number))
        {
            p.open = false;
            p.merged = true;
            p.merge_sha = Some(fake_sha(&format!("{repo}#{number}:{}", p.head_sha)));
            p.updated_at = now.to_owned();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn add_issue(
        &mut self,
        repo: &str,
        number: u64,
        author: &str,
        title: &str,
        body: &str,
        labels: &[&str],
        now: &str,
    ) {
        self.repos
            .entry(repo.to_owned())
            .or_default()
            .issues
            .insert(
                number,
                GhIssue {
                    number,
                    title: title.to_owned(),
                    body: body.to_owned(),
                    open: true,
                    labels: labels.iter().map(|l| (*l).to_owned()).collect(),
                    author: author.to_owned(),
                    comments: Vec::new(),
                    linked_prs: Vec::new(),
                    updated_at: now.to_owned(),
                    patches: 0,
                },
            );
    }

    pub(super) fn issue_mut(&mut self, repo: &str, number: u64) -> Option<&mut GhIssue> {
        self.repos.get_mut(repo)?.issues.get_mut(&number)
    }

    pub(super) fn issue(&self, repo: &str, number: u64) -> Option<GhIssue> {
        self.repos.get(repo)?.issues.get(&number).cloned()
    }

    pub(super) fn add_alert(&mut self, repo: &str, number: u64, now: &str) {
        self.repos
            .entry(repo.to_owned())
            .or_default()
            .alerts
            .insert(number, now.to_owned());
    }

    pub(super) fn add_project(&mut self, id: &str, title: &str) {
        let fields = vec![
            json!({"__typename": "ProjectV2Field", "id": format!("{id}_F_TITLE"), "name": "Title", "dataType": "TITLE"}),
            json!({"__typename": "ProjectV2Field", "id": format!("{id}_F_ASSIGNEES"), "name": "Assignees", "dataType": "ASSIGNEES"}),
            json!({"__typename": "ProjectV2SingleSelectField", "id": format!("{id}_F_STATUS"), "name": "Status", "dataType": "SINGLE_SELECT",
                   "options": [{"id": "opt_todo", "name": "Todo"}, {"id": "opt_progress", "name": "In Progress"}, {"id": "opt_done", "name": "Done"}]}),
            json!({"__typename": "ProjectV2Field", "id": format!("{id}_F_ESTIMATE"), "name": "Estimate", "dataType": "NUMBER"}),
            json!({"__typename": "ProjectV2Field", "id": format!("{id}_F_NOTES"), "name": "Notes", "dataType": "TEXT"}),
            json!({"__typename": "ProjectV2Field", "id": format!("{id}_F_DUE"), "name": "Due", "dataType": "DATE"}),
            json!({"__typename": "ProjectV2IterationField", "id": format!("{id}_F_SPRINT"), "name": "Sprint", "dataType": "ITERATION",
                   "configuration": {"iterations": [{"id": "iter_1", "title": "Sprint 1", "startDate": "2026-01-05", "duration": 14},
                                                     {"id": "iter_2", "title": "Sprint 2", "startDate": "2026-01-19", "duration": 14}],
                                     "completedIterations": []}}),
        ];
        self.projects.insert(
            id.to_owned(),
            Project {
                title: title.to_owned(),
                fields,
                items: Vec::new(),
            },
        );
    }

    pub(super) fn add_item(
        &mut self,
        project: &str,
        item_id: &str,
        repo: &str,
        number: u64,
        title: &str,
        now: &str,
    ) {
        if let Some(p) = self.projects.get_mut(project) {
            let status_field = format!("{project}_F_STATUS");
            p.items.push(json!({
                "id": item_id, "type": "ISSUE", "updatedAt": now,
                "content": {"__typename": "Issue", "id": format!("I_{item_id}"), "number": number, "title": title,
                            "state": "OPEN", "url": format!("https://github.com/{repo}/issues/{number}"),
                            "repository": {"nameWithOwner": repo},
                            "assignees": {"nodes": [{"login": "octo"}]}, "labels": {"nodes": [{"name": "feature"}]}},
                "fieldValues": {"nodes": [
                    {"__typename": "ProjectV2ItemFieldSingleSelectValue", "optionId": "opt_todo", "name": "Todo",
                     "field": {"id": status_field, "name": "Status"}}
                ]},
            }));
        }
    }

    pub(super) fn item_values(&self, project: &str, item_id: &str) -> Value {
        self.projects
            .get(project)
            .and_then(|p| p.items.iter().find(|i| i["id"] == item_id))
            .map(|i| i["fieldValues"]["nodes"].clone())
            .unwrap_or(Value::Null)
    }
}

pub(super) fn handle_rest(
    gh: &mut GitHub,
    user: &FakeUser,
    method: &str,
    path: &str,
    query: &str,
    body: &Value,
    now: &str,
) -> HttpResponse {
    if path == "/user" && method == "GET" {
        return json_resp(
            200,
            &json!({"id": user.id.parse::<u64>().unwrap_or(0), "login": user.login}),
        );
    }
    let Some(rest) = path.strip_prefix("/repos/") else {
        return err_resp(404, "Not Found");
    };
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() == 2 && method == "GET" {
        // `GET /repos/{owner}/{name}`: a stable numeric id derived from the name.
        let repo = format!("{}/{}", parts[0], parts[1]);
        if !gh.repos.contains_key(&repo) {
            return err_resp(404, "Not Found");
        }
        let id = repo.bytes().fold(1_000u64, |h, b| {
            h.wrapping_mul(31).wrapping_add(u64::from(b))
        }) % 1_000_000_000;
        return json_resp(200, &json!({"id": id, "full_name": repo, "name": parts[1]}));
    }
    if parts.len() < 3 {
        return err_resp(404, "Not Found");
    }
    let repo = format!("{}/{}", parts[0], parts[1]);
    let tail: Vec<&str> = parts[2..].to_vec();
    match (method, tail.as_slice()) {
        ("GET", ["pulls"]) => {
            let page: usize = query_param(query, "page")
                .and_then(|p| p.parse().ok())
                .unwrap_or(1);
            let per: usize = query_param(query, "per_page")
                .and_then(|p| p.parse().ok())
                .unwrap_or(30);
            let all: Vec<Value> = gh
                .repos
                .get(&repo)
                .map(|r| r.prs.values().map(|p| pr_json(&repo, p)).collect())
                .unwrap_or_default();
            let page_items: Vec<Value> = all.into_iter().skip((page - 1) * per).take(per).collect();
            json_resp(200, &Value::Array(page_items))
        }
        ("POST", ["pulls"]) => {
            let r = gh.repos.entry(repo.clone()).or_default();
            let head = body["head"].as_str().unwrap_or_default().to_owned();
            let base = body["base"].as_str().unwrap_or_default().to_owned();
            let Some(sha) = r.branches.get(&head).cloned() else {
                return err_resp(
                    422,
                    "Validation Failed: head branch does not exist on the remote",
                );
            };
            if !r.branches.contains_key(&base) {
                return err_resp(
                    422,
                    "Validation Failed: base branch does not exist on the remote",
                );
            }
            if r.prs.values().any(|p| p.open && p.head_ref == head) {
                return err_resp(422, "A pull request already exists for this head");
            }
            let number = r.prs.keys().max().copied().unwrap_or(0) + 1;
            let pr = GhPr {
                number,
                title: body["title"].as_str().unwrap_or_default().to_owned(),
                body: body["body"].as_str().unwrap_or_default().to_owned(),
                open: true,
                draft: body["draft"].as_bool().unwrap_or(false),
                head_ref: head,
                head_sha: sha,
                base_ref: base,
                merged: false,
                merge_sha: None,
                updated_at: now.to_owned(),
                merge_attempts: 0,
                labels: Vec::new(),
                patches: 0,
                edited_after_reads: None,
                author: user.login.clone(),
                label_removal_refused: None,
            };
            let v = pr_json(&repo, &pr);
            r.prs.insert(number, pr);
            json_resp(201, &v)
        }
        (m, ["pulls", n]) => {
            let Some(p) = n
                .parse::<u64>()
                .ok()
                .and_then(|n| gh.repos.get_mut(&repo)?.prs.get_mut(&n))
            else {
                return err_resp(404, "Not Found");
            };
            if m == "GET" {
                match p.edited_after_reads {
                    Some(0) => {
                        p.body.push_str("\nedited by someone else");
                        p.updated_at = now.to_owned();
                        p.edited_after_reads = None;
                    }
                    Some(k) => p.edited_after_reads = Some(k - 1),
                    None => {}
                }
            }
            if m == "PATCH" {
                p.patches += 1;
                if let Some(t) = body["title"].as_str() {
                    p.title = t.to_owned();
                }
                if let Some(b) = body["body"].as_str() {
                    p.body = b.to_owned();
                }
                if let Some(b) = body["base"].as_str() {
                    p.base_ref = b.to_owned();
                }
                p.updated_at = now.to_owned();
            }
            json_resp(200, &pr_json(&repo, p))
        }
        ("PUT", ["pulls", n, "merge"]) => {
            let r = gh.repos.entry(repo.clone()).or_default();
            let Some(p) = n.parse::<u64>().ok().and_then(|n| r.prs.get_mut(&n)) else {
                return err_resp(404, "Not Found");
            };
            p.merge_attempts += 1;
            if !p.open {
                return err_resp(405, "Pull Request is not mergeable");
            }
            if body["sha"].as_str() != Some(p.head_sha.as_str()) {
                return err_resp(
                    409,
                    "Head branch was modified. Review and try the merge again.",
                );
            }
            if gh.merge_answers_unmerged {
                return json_resp(200, &json!({"merged": false, "message": "Not merged"}));
            }
            let sha = fake_sha(&format!("{repo}#{}:{}", p.number, p.head_sha));
            p.open = false;
            p.merged = true;
            p.merge_sha = Some(sha.clone());
            p.updated_at = now.to_owned();
            let base = p.base_ref.clone();
            r.branches.insert(base, sha.clone());
            json_resp(
                200,
                &json!({"merged": true, "sha": sha, "message": "Pull Request successfully merged"}),
            )
        }
        ("POST", ["pulls", n, "reviews"]) => {
            let r = gh.repos.entry(repo.clone()).or_default();
            let Some(p) = n.parse::<u64>().ok().and_then(|n| r.prs.get(&n)) else {
                return err_resp(404, "Not Found");
            };
            if body["commit_id"].as_str() != Some(p.head_sha.as_str()) {
                return err_resp(422, "commit_id is not part of the pull request");
            }
            r.reviews += 1;
            let state = match body["event"].as_str() {
                Some("APPROVE") => "APPROVED",
                Some("REQUEST_CHANGES") => "CHANGES_REQUESTED",
                _ => "COMMENTED",
            };
            let n_comments = body["comments"].as_array().map_or(0, Vec::len) as u64;
            let base = 5000 + r.reviews * 100;
            json_resp(
                200,
                &json!({"id": 900 + r.reviews, "state": state, "commit_id": p.head_sha,
                                   "comment_ids": (1..=n_comments).map(|i| base + i).collect::<Vec<_>>()}),
            )
        }
        ("POST", ["issues"]) => {
            let Some(title) = body["title"].as_str().filter(|t| !t.is_empty()) else {
                return err_resp(422, "title is required");
            };
            let r = gh.repos.entry(repo.clone()).or_default();
            let number = r
                .issues
                .keys()
                .chain(r.prs.keys())
                .max()
                .copied()
                .unwrap_or(0)
                + 1;
            let labels: Vec<String> = body["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| l.as_str().map(str::to_owned))
                .collect();
            let issue = GhIssue {
                number,
                title: title.to_owned(),
                body: body["body"].as_str().unwrap_or_default().to_owned(),
                open: true,
                labels,
                author: user.login.clone(),
                comments: Vec::new(),
                linked_prs: Vec::new(),
                updated_at: String::new(),
                patches: 0,
            };
            let v = issue_json(&repo, &issue);
            r.issues.insert(number, issue);
            json_resp(201, &v)
        }
        ("GET", ["issues"]) => {
            let state = query_param(query, "state").unwrap_or_else(|| "open".into());
            let creator = query_param(query, "creator").map(|c| percent_decode(&c));
            let want: Vec<String> = query_param(query, "labels")
                .map(|l| l.split(',').map(percent_decode).collect())
                .unwrap_or_default();
            let Some(r) = gh.repos.get(&repo) else {
                return json_resp(200, &json!([]));
            };
            let mut items: Vec<Value> = r
                .issues
                .values()
                .filter(|i| match state.as_str() {
                    "open" => i.open,
                    "closed" => !i.open,
                    _ => true,
                })
                .filter(|i| want.iter().all(|w| i.labels.iter().any(|l| l == w)))
                .filter(|i| {
                    creator
                        .as_ref()
                        .is_none_or(|c| i.author.eq_ignore_ascii_case(c))
                })
                .map(|i| issue_json(&repo, i))
                .collect();
            // GitHub lists pull requests as issues too; callers must skip them.
            if creator.is_none() {
                items.extend(r.prs.values().filter(|p| p.open).map(|p| {
                    json!({"number": p.number, "title": p.title, "state": "open", "labels": [],
                           "pull_request": {"url": "pr"}, "updated_at": p.updated_at})
                }));
            }
            // Pages, when the caller asks for one: `per_page` (at most 100) from `page` 1.
            if let Some(page) = query_param(query, "page").and_then(|p| p.parse::<usize>().ok()) {
                let per_page = query_param(query, "per_page")
                    .and_then(|p| p.parse::<usize>().ok())
                    .unwrap_or(30)
                    .clamp(1, 100);
                items = items
                    .into_iter()
                    .skip(page.saturating_sub(1) * per_page)
                    .take(per_page)
                    .collect();
            }
            json_resp(200, &Value::Array(items))
        }
        ("GET", ["labels", name]) => {
            let name = percent_decode(name);
            match gh
                .repos
                .get(&repo)
                .and_then(|r| r.labels.iter().find(|l| l.eq_ignore_ascii_case(&name)))
            {
                Some(l) => json_resp(200, &json!({"name": l})),
                None => err_resp(404, "Not Found"),
            }
        }
        (m @ ("POST" | "DELETE"), ["issues", n, "labels", rest @ ..]) => {
            let Some(r) = gh.repos.get_mut(&repo) else {
                return err_resp(404, "Not Found");
            };
            let Ok(n) = n.parse::<u64>() else {
                return err_resp(404, "Not Found");
            };
            let labels = match (r.prs.get_mut(&n), r.issues.get_mut(&n)) {
                (Some(p), _) => {
                    if let (true, [name], Some((l, times))) =
                        (m == "DELETE", rest, p.label_removal_refused.as_mut())
                    {
                        if *times > 0 && l.eq_ignore_ascii_case(&percent_decode(name)) {
                            *times -= 1;
                            return err_resp(422, "Validation Failed");
                        }
                    }
                    p.patches += 1;
                    &mut p.labels
                }
                (None, Some(i)) => {
                    i.patches += 1;
                    &mut i.labels
                }
                (None, None) => return err_resp(404, "Not Found"),
            };
            if m == "POST" {
                for l in body["labels"].as_array().into_iter().flatten() {
                    let Some(l) = l.as_str() else { continue };
                    if !labels.iter().any(|x| x.eq_ignore_ascii_case(l)) {
                        labels.push(l.to_owned());
                    }
                    if !r.labels.iter().any(|x| x.eq_ignore_ascii_case(l)) {
                        r.labels.push(l.to_owned());
                    }
                }
            } else {
                let [name] = rest else {
                    return err_resp(404, "Not Found");
                };
                let name = percent_decode(name);
                let had = labels.len();
                labels.retain(|x| !x.eq_ignore_ascii_case(&name));
                if labels.len() == had {
                    return err_resp(404, "Label does not exist");
                }
            }
            let out: Vec<Value> = labels.iter().map(|l| json!({"name": l})).collect();
            json_resp(200, &Value::Array(out))
        }
        (m, ["issues", n]) => {
            let Ok(n) = n.parse::<u64>() else {
                return err_resp(404, "Not Found");
            };
            let Some(r) = gh.repos.get_mut(&repo) else {
                return err_resp(404, "Not Found");
            };
            if let Some(p) = r.prs.get_mut(&n) {
                if m == "PATCH" {
                    if let Some(l) = body["labels"].as_array() {
                        p.labels = l
                            .iter()
                            .filter_map(|x| x.as_str().map(str::to_owned))
                            .collect();
                    }
                    p.patches += 1;
                    p.updated_at = now.to_owned();
                }
                let mut v = pr_json(&repo, p);
                v["pull_request"] = json!({"url": "pr"});
                return json_resp(200, &v);
            }
            let Some(i) = r.issues.get_mut(&n) else {
                return err_resp(404, "Not Found");
            };
            if m == "PATCH" {
                if let Some(s) = body["state"].as_str() {
                    i.open = s != "closed";
                }
                if let Some(l) = body["labels"].as_array() {
                    i.labels = l
                        .iter()
                        .filter_map(|x| x.as_str().map(str::to_owned))
                        .collect();
                }
                i.patches += 1;
                i.updated_at = now.to_owned();
            }
            json_resp(200, &issue_json(&repo, i))
        }
        (m, ["issues", n, "comments"]) => {
            let Some(r) = gh.repos.get_mut(&repo) else {
                return err_resp(404, "Not Found");
            };
            let Some(i) = n.parse::<u64>().ok().and_then(|n| r.issues.get_mut(&n)) else {
                return err_resp(404, "Not Found");
            };
            if m == "POST" {
                i.comments.push((
                    user.login.clone(),
                    body["body"].as_str().unwrap_or_default().to_owned(),
                ));
                i.updated_at = now.to_owned();
                r.next_comment += 1;
                return json_resp(
                    201,
                    &json!({"id": 7000 + r.next_comment, "body": body["body"]}),
                );
            }
            let list: Vec<Value> = i
                .comments
                .iter()
                .map(|(a, b)| json!({"user": {"login": a}, "body": b, "created_at": now}))
                .collect();
            json_resp(200, &Value::Array(list))
        }
        ("GET", ["issues", n, "timeline"]) => {
            let Some(r) = gh.repos.get(&repo) else {
                return err_resp(404, "Not Found");
            };
            let Some(i) = n.parse::<u64>().ok().and_then(|n| r.issues.get(&n)) else {
                return err_resp(404, "Not Found");
            };
            let mut events: Vec<Value> = i
                .linked_prs
                .iter()
                .map(|n| {
                    let p = r.prs.get(n);
                    let open = p.is_none_or(|p| p.open);
                    let merged_at = p.filter(|p| p.merged).map(|p| json!(p.updated_at));
                    json!({"event": "cross-referenced", "source": {"issue": {
                        "number": n, "state": if open { "open" } else { "closed" },
                        "html_url": format!("https://github.com/{repo}/pull/{n}"),
                        "repository": {"full_name": repo},
                        "pull_request": {"merged_at": merged_at.unwrap_or(Value::Null)},
                    }}})
                })
                .collect();
            // Ordinary timeline noise the reader must skip.
            events.push(json!({"event": "labeled", "label": {"name": "triage"}}));
            json_resp(200, &Value::Array(events))
        }
        ("GET", ["dependabot", "alerts"]) => {
            let list: Vec<Value> = gh
                .repos
                .get(&repo)
                .map(|r| {
                    r.alerts
                        .iter()
                        .map(|(n, at)| json!({"number": n, "state": "open", "updated_at": at}))
                        .collect()
                })
                .unwrap_or_default();
            json_resp(200, &Value::Array(list))
        }
        ("POST", ["pulls", _, "comments", id, "replies"]) => json_resp(
            201,
            &json!({"id": format!("{id}1").parse::<u64>().unwrap_or(1), "body": body["body"]}),
        ),
        ("GET", ["commits", sha, "check-runs"]) => {
            let runs: Vec<Value> = gh
                .checks
                .iter()
                .filter(|(r, c)| *r == repo && c.head_sha == *sha)
                .map(|(_, c)| check_json(c))
                .collect();
            json_resp(200, &json!({"total_count": runs.len(), "check_runs": runs}))
        }
        ("GET", ["actions", "jobs", id, "logs"]) => match gh
            .checks
            .iter()
            .find(|(r, c)| *r == repo && c.id.to_string() == *id && c.actions)
        {
            Some((_, c)) => HttpResponse::new(200, c.log.clone().into_bytes()),
            None => err_resp(404, "Not Found"),
        },
        ("POST", ["actions", "jobs", id, "rerun"]) => {
            let Some((_, c)) = gh
                .checks
                .iter()
                .find(|(r, c)| *r == repo && c.id.to_string() == *id && c.actions)
                .cloned()
            else {
                return err_resp(404, "Not Found");
            };
            gh.next_check += 1;
            let new = GhCheck {
                id: 1000 + gh.next_check,
                status: "queued".into(),
                conclusion: None,
                log: String::new(),
                ..c
            };
            gh.checks.push((repo, new));
            HttpResponse::new(201, Vec::new())
        }
        _ => err_resp(404, "Not Found"),
    }
}

pub(super) fn handle_graphql(gh: &mut GitHub, body: &Value, now: &str) -> HttpResponse {
    let vars = &body["variables"];
    match body["operationName"].as_str().unwrap_or_default() {
        "ProjectFields" => {
            let id = vars["id"].as_str().unwrap_or_default();
            match gh.projects.get(id) {
                Some(p) => json_resp(
                    200,
                    &json!({"data": {"node": {"id": id, "title": p.title, "number": 1, "fields": {"nodes": p.fields}}}}),
                ),
                None => json_resp(
                    200,
                    &json!({"data": {"node": null}, "errors": [{"message": "Could not resolve to a node"}]}),
                ),
            }
        }
        "ProjectItemRepo" => {
            let id = vars["id"].as_str().unwrap_or_default();
            let found = gh
                .projects
                .values()
                .flat_map(|p| p.items.iter())
                .find(|i| i["id"].as_str() == Some(id))
                .cloned();
            match found {
                Some(item) => json_resp(
                    200,
                    &json!({"data": {"node": {"id": id, "content": item["content"]}}}),
                ),
                None => json_resp(
                    200,
                    &json!({"data": {"node": null}, "errors": [{"message": "Could not resolve to a node"}]}),
                ),
            }
        }
        "ProjectItems" => {
            let id = vars["id"].as_str().unwrap_or_default();
            let Some(p) = gh.projects.get(id) else {
                return json_resp(
                    200,
                    &json!({"data": {"node": null}, "errors": [{"message": "Could not resolve to a node"}]}),
                );
            };
            let first = usize::try_from(vars["first"].as_u64().unwrap_or(50)).unwrap_or(50);
            let start: usize = vars["after"]
                .as_str()
                .and_then(|a| a.parse().ok())
                .unwrap_or(0);
            let page: Vec<Value> = p.items.iter().skip(start).take(first).cloned().collect();
            let end = start + page.len();
            json_resp(
                200,
                &json!({"data": {"node": {"items": {"nodes": page,
                "pageInfo": {"hasNextPage": end < p.items.len(), "endCursor": end.to_string()}}}}}),
            )
        }
        op @ ("UpdateProjectV2ItemFieldValue" | "ClearProjectV2ItemFieldValue") => {
            let input = &vars["input"];
            let (pid, item_id, field_id) = (
                input["projectId"].as_str().unwrap_or_default(),
                input["itemId"].as_str().unwrap_or_default(),
                input["fieldId"].as_str().unwrap_or_default(),
            );
            let Some(p) = gh.projects.get_mut(pid) else {
                return json_resp(
                    200,
                    &json!({"data": null, "errors": [{"message": "project not found"}]}),
                );
            };
            let Some(field) = p.fields.iter().find(|f| f["id"] == field_id).cloned() else {
                return json_resp(
                    200,
                    &json!({"data": null, "errors": [{"message": "field not found"}]}),
                );
            };
            let Some(item) = p.items.iter_mut().find(|i| i["id"] == item_id) else {
                return json_resp(
                    200,
                    &json!({"data": null, "errors": [{"message": "item not found"}]}),
                );
            };
            let fref = json!({"id": field_id, "name": field["name"]});
            let new_node = if op == "ClearProjectV2ItemFieldValue" {
                None
            } else {
                let v = &input["value"];
                let opts = |key: &str| -> Vec<Value> {
                    field[key].as_array().cloned().unwrap_or_else(|| {
                        field["configuration"]["iterations"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default()
                    })
                };
                Some(if let Some(t) = v["text"].as_str() {
                    json!({"__typename": "ProjectV2ItemFieldTextValue", "text": t, "field": fref})
                } else if let Some(n) = v["number"].as_f64() {
                    json!({"__typename": "ProjectV2ItemFieldNumberValue", "number": n, "field": fref})
                } else if let Some(d) = v["date"].as_str() {
                    json!({"__typename": "ProjectV2ItemFieldDateValue", "date": d, "field": fref})
                } else if let Some(o) = v["singleSelectOptionId"].as_str() {
                    let Some(opt) = opts("options").into_iter().find(|x| x["id"] == o) else {
                        return json_resp(
                            200,
                            &json!({"data": null, "errors": [{"message": "invalid option"}]}),
                        );
                    };
                    json!({"__typename": "ProjectV2ItemFieldSingleSelectValue", "optionId": o, "name": opt["name"], "field": fref})
                } else if let Some(i) = v["iterationId"].as_str() {
                    let Some(it) = opts("iterations").into_iter().find(|x| x["id"] == i) else {
                        return json_resp(
                            200,
                            &json!({"data": null, "errors": [{"message": "invalid iteration"}]}),
                        );
                    };
                    json!({"__typename": "ProjectV2ItemFieldIterationValue", "iterationId": i, "title": it["title"], "field": fref})
                } else {
                    return json_resp(
                        200,
                        &json!({"data": null, "errors": [{"message": "invalid value"}]}),
                    );
                })
            };
            let nodes = item["fieldValues"]["nodes"].as_array_mut();
            if let Some(nodes) = nodes {
                nodes.retain(|n| n["field"]["id"] != field_id);
                if let Some(n) = new_node {
                    nodes.push(n);
                }
            }
            item["updatedAt"] = json!(now);
            let root = if op == "ClearProjectV2ItemFieldValue" {
                "clearProjectV2ItemFieldValue"
            } else {
                "updateProjectV2ItemFieldValue"
            };
            json_resp(
                200,
                &json!({"data": {root: {"projectV2Item": {"id": item_id, "updatedAt": now}}}}),
            )
        }
        other => json_resp(
            200,
            &json!({"data": null, "errors": [{"message": format!("unknown operation {other}")}]}),
        ),
    }
}

/// A query value with its `%XX` escapes decoded, as GitHub reads it.
fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
