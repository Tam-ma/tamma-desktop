//! Fake Linear GraphQL: paginated collections honoring `first` / `after` / `updatedSince`,
//! issue updates, documents, partial errors and a complexity ceiling.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::{json_resp, tick, FakeUser};
use crate::http::HttpResponse;

/// Ids of the seeded demo workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinearDemo {
    pub team: String,
    pub initiative: String,
    pub project: String,
    pub other_project: String,
    pub milestone_alpha: String,
    pub milestone_beta: String,
    pub other_milestone: String,
    pub cycle: String,
    pub state_todo: String,
    pub state_progress: String,
    pub state_review: String,
    pub state_done: String,
    pub label_bug: String,
    pub epic: String,
    pub child_a: String,
    pub child_b: String,
}

#[derive(Debug, Default)]
pub(super) struct Linear {
    /// Collection name → nodes in insertion order.
    cols: BTreeMap<String, Vec<Value>>,
    pub(super) partial: Vec<(String, String)>,
    next_doc: u64,
}

/// Operation name → (collection, root field, incremental).
const LISTS: &[(&str, &str, &str)] = &[
    ("Teams", "teams", "teams"),
    ("WorkflowStates", "workflowStates", "workflowStates"),
    ("IssueLabels", "issueLabels", "issueLabels"),
    ("Initiatives", "initiatives", "initiatives"),
    ("Projects", "projects", "projects"),
    (
        "ProjectMilestones",
        "projectMilestones",
        "projectMilestones",
    ),
    ("Cycles", "cycles", "cycles"),
    ("Issues", "issues", "issues"),
    ("IssueRelations", "issueRelations", "issueRelations"),
    ("Comments", "comments", "comments"),
    ("Documents", "documents", "documents"),
];

impl Linear {
    fn col(&mut self, name: &str) -> &mut Vec<Value> {
        self.cols.entry(name.to_owned()).or_default()
    }

    fn put(&mut self, name: &str, node: Value) {
        let id = node["id"].clone();
        let col = self.col(name);
        col.retain(|n| n["id"] != id);
        col.push(node);
    }

    pub(super) fn get(&self, name: &str, id: &str) -> Option<Value> {
        self.cols.get(name)?.iter().find(|n| n["id"] == id).cloned()
    }

    pub(super) fn all(&self, name: &str) -> Vec<Value> {
        self.cols.get(name).cloned().unwrap_or_default()
    }

    pub(super) fn delete(&mut self, name: &str, id: &str) {
        self.col(name).retain(|n| n["id"] != id);
    }

    fn get_mut(&mut self, name: &str, id: &str) -> Option<&mut Value> {
        self.cols.get_mut(name)?.iter_mut().find(|n| n["id"] == id)
    }

    /// Moves a node to the end of its collection (`orderBy: updatedAt`).
    fn touch(&mut self, name: &str, id: &str) {
        let col = self.col(name);
        if let Some(i) = col.iter().position(|n| n["id"] == id) {
            let n = col.remove(i);
            col.push(n);
        }
    }

    pub(super) fn edit_document(&mut self, id: &str, content: &str, now: &str) {
        if let Some(d) = self.get_mut("documents", id) {
            d["content"] = json!(content);
            d["updatedAt"] = json!(now);
        }
        self.touch("documents", id);
    }

    pub(super) fn rename_issue(&mut self, id: &str, title: &str, now: &str) {
        if let Some(i) = self.get_mut("issues", id) {
            i["title"] = json!(title);
            i["updatedAt"] = json!(now);
        }
        self.touch("issues", id);
    }

    fn state_ref(&self, id: &str) -> Value {
        self.get("workflowStates", id)
            .map(|s| json!({"id": s["id"], "name": s["name"], "type": s["type"]}))
            .unwrap_or(Value::Null)
    }
}

pub(super) fn seed(l: &mut Linear, clock: &mut u64) -> LinearDemo {
    let team = "lin-team-eng";
    l.put(
        "teams",
        json!({"id": team, "key": "ENG", "name": "Engineering", "updatedAt": tick(clock)}),
    );
    l.put(
        "teams",
        json!({"id": "lin-team-ops", "key": "OPS", "name": "Operations", "updatedAt": tick(clock)}),
    );
    for (id, name, ty, pos) in [
        ("lin-state-backlog", "Backlog", "backlog", 0),
        ("lin-state-todo", "Todo", "unstarted", 1),
        ("lin-state-progress", "In Progress", "started", 2),
        ("lin-state-review", "In Review", "started", 3),
        ("lin-state-done", "Done", "completed", 4),
    ] {
        l.put("workflowStates", json!({"id": id, "name": name, "type": ty, "position": pos, "updatedAt": tick(clock), "team": {"id": team}}));
    }
    l.put("workflowStates", json!({"id": "lin-state-ops-todo", "name": "Todo", "type": "unstarted", "position": 1, "updatedAt": tick(clock), "team": {"id": "lin-team-ops"}}));
    l.put("issueLabels", json!({"id": "lin-label-bug", "name": "bug", "color": "#f00", "isGroup": false, "updatedAt": tick(clock), "team": {"id": team}, "parent": null}));
    l.put("issueLabels", json!({"id": "lin-label-feature", "name": "feature", "color": "#0f0", "isGroup": false, "updatedAt": tick(clock), "team": {"id": team}, "parent": null}));
    l.put("projects", json!({"id": "lin-proj-desktop", "name": "Desktop", "state": "started", "url": "https://linear.app/acme/project/desktop", "targetDate": "2026-03-01", "updatedAt": tick(clock), "teams": {"nodes": [{"id": team}]}}));
    l.put("projects", json!({"id": "lin-proj-infra", "name": "Infra", "state": "planned", "url": "https://linear.app/acme/project/infra", "targetDate": null, "updatedAt": tick(clock), "teams": {"nodes": [{"id": team}]}}));
    l.put("initiatives", json!({"id": "lin-init-launch", "name": "Launch", "status": "Active", "targetDate": "2026-06-01", "updatedAt": tick(clock), "projects": {"nodes": [{"id": "lin-proj-desktop"}]}}));
    l.put("projectMilestones", json!({"id": "lin-ms-alpha", "name": "Alpha", "targetDate": "2026-02-01", "sortOrder": 1.0, "updatedAt": tick(clock), "project": {"id": "lin-proj-desktop"}}));
    l.put("projectMilestones", json!({"id": "lin-ms-beta", "name": "Beta", "targetDate": "2026-03-01", "sortOrder": 2.0, "updatedAt": tick(clock), "project": {"id": "lin-proj-desktop"}}));
    l.put("projectMilestones", json!({"id": "lin-ms-infra", "name": "Infra GA", "targetDate": null, "sortOrder": 1.0, "updatedAt": tick(clock), "project": {"id": "lin-proj-infra"}}));
    l.put("cycles", json!({"id": "lin-cycle-1", "number": 1, "name": null, "startsAt": "2026-01-05", "endsAt": "2026-01-19", "updatedAt": tick(clock), "team": {"id": team}}));
    let issue = |id: &str,
                 ident: &str,
                 title: &str,
                 state: Value,
                 parent: Option<&str>,
                 ms: &str,
                 prio: i64,
                 now: String| {
        json!({
            "id": id, "identifier": ident, "title": title, "priority": prio, "estimate": 3, "url": format!("https://linear.app/acme/issue/{ident}"),
            "sortOrder": 1.0, "updatedAt": now, "state": state, "team": {"id": team}, "project": {"id": "lin-proj-desktop"},
            "projectMilestone": {"id": ms}, "cycle": {"id": "lin-cycle-1"}, "parent": parent.map(|p| json!({"id": p})),
            "assignee": {"id": "lin-user-1", "name": "Ada"}, "labels": {"nodes": [{"id": "lin-label-feature", "name": "feature"}]},
        })
    };
    let todo = l.state_ref("lin-state-todo");
    let progress = l.state_ref("lin-state-progress");
    let n1 = issue(
        "lin-issue-1",
        "ENG-1",
        "Desktop epic",
        progress.clone(),
        None,
        "lin-ms-alpha",
        2,
        tick(clock),
    );
    let n2 = issue(
        "lin-issue-2",
        "ENG-2",
        "Connector accounts",
        progress,
        Some("lin-issue-1"),
        "lin-ms-alpha",
        1,
        tick(clock),
    );
    let n3 = issue(
        "lin-issue-3",
        "ENG-3",
        "Stack merge",
        todo,
        Some("lin-issue-1"),
        "lin-ms-beta",
        3,
        tick(clock),
    );
    l.put("issues", n1);
    l.put("issues", n2);
    l.put("issues", n3);
    l.put("issueRelations", json!({"id": "lin-rel-1", "type": "blocks", "updatedAt": tick(clock), "issue": {"id": "lin-issue-2"}, "relatedIssue": {"id": "lin-issue-3"}}));
    l.put("comments", json!({"id": "lin-comment-1", "body": "Looks good", "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": tick(clock), "user": {"name": "Ada"}, "issue": {"id": "lin-issue-2"}, "parent": null}));
    LinearDemo {
        team: team.into(),
        initiative: "lin-init-launch".into(),
        project: "lin-proj-desktop".into(),
        other_project: "lin-proj-infra".into(),
        milestone_alpha: "lin-ms-alpha".into(),
        milestone_beta: "lin-ms-beta".into(),
        other_milestone: "lin-ms-infra".into(),
        cycle: "lin-cycle-1".into(),
        state_todo: "lin-state-todo".into(),
        state_progress: "lin-state-progress".into(),
        state_review: "lin-state-review".into(),
        state_done: "lin-state-done".into(),
        label_bug: "lin-label-bug".into(),
        epic: "lin-issue-1".into(),
        child_a: "lin-issue-2".into(),
        child_b: "lin-issue-3".into(),
    }
}

fn gql_err(message: &str) -> HttpResponse {
    json_resp(
        200,
        &json!({"data": null, "errors": [{"message": message}]}),
    )
}

pub(super) fn handle(l: &mut Linear, user: &FakeUser, body: &Value, now: &str) -> HttpResponse {
    let op = body["operationName"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let vars = &body["variables"];
    let partial = l
        .partial
        .iter()
        .position(|(o, _)| *o == op)
        .map(|i| l.partial.remove(i).1);
    if let Some(&(_, collection, root)) = LISTS.iter().find(|(o, _, _)| *o == op) {
        let first = usize::try_from(vars["first"].as_u64().unwrap_or(50)).unwrap_or(50);
        if first > 250 {
            return gql_err("Query too complex: complexity exceeds 10000");
        }
        let since = vars["updatedSince"].as_str().map(str::to_owned);
        let nodes: Vec<Value> = l
            .all(collection)
            .into_iter()
            .filter(|n| {
                since
                    .as_deref()
                    .is_none_or(|s| n["updatedAt"].as_str().unwrap_or_default() >= s)
            })
            .collect();
        let start: usize = vars["after"]
            .as_str()
            .and_then(|a| a.parse().ok())
            .unwrap_or(0);
        let page: Vec<Value> = nodes.iter().skip(start).take(first).cloned().collect();
        let end = start + page.len();
        let mut resp = json!({"data": {root: {"nodes": page, "pageInfo": {"hasNextPage": end < nodes.len(), "endCursor": end.to_string()}}}});
        if let Some(m) = partial {
            resp["errors"] = json!([{"message": m, "path": [root, "nodes", 0]}]);
        }
        return json_resp(200, &resp);
    }
    match op.as_str() {
        "Viewer" => json_resp(
            200,
            &json!({"data": {"viewer": {"id": user.id, "name": user.login, "email": null},
                                                    "organization": {"id": "lin-org-acme", "name": "Acme", "urlKey": "acme"}}}),
        ),
        "IssueUpdate" => {
            let id = vars["id"].as_str().unwrap_or_default().to_owned();
            let input = vars["input"].clone();
            let state = input["stateId"].as_str().map(|s| l.state_ref(s));
            let labels: Option<Vec<Value>> = input["labelIds"].as_array().map(|ids| {
                ids.iter()
                    .filter_map(|i| i.as_str())
                    .filter_map(|i| l.get("issueLabels", i))
                    .map(|lab| json!({"id": lab["id"], "name": lab["name"]}))
                    .collect()
            });
            let Some(issue) = l.get_mut("issues", &id) else {
                return gql_err("Entity not found: Issue");
            };
            if let Some(t) = input["title"].as_str() {
                issue["title"] = json!(t);
            }
            if let Some(s) = state {
                issue["state"] = s;
            }
            for (k, field) in [
                ("projectMilestoneId", "projectMilestone"),
                ("cycleId", "cycle"),
                ("parentId", "parent"),
            ] {
                if let Some(v) = input[k].as_str() {
                    issue[field] = json!({"id": v});
                }
            }
            if let Some(a) = input["assigneeId"].as_str() {
                issue["assignee"] = json!({"id": a, "name": "Assignee"});
            }
            for k in ["priority", "estimate"] {
                if !input[k].is_null() {
                    issue[k] = input[k].clone();
                }
            }
            if let Some(ls) = labels {
                issue["labels"] = json!({"nodes": ls});
            }
            issue["updatedAt"] = json!(now);
            let out = issue.clone();
            l.touch("issues", &id);
            json_resp(
                200,
                &json!({"data": {"issueUpdate": {"success": true, "issue": out}}}),
            )
        }
        "Document" => {
            let id = vars["id"].as_str().unwrap_or_default();
            match l.get("documents", id) {
                Some(d) => json_resp(200, &json!({"data": {"document": d}})),
                None => json_resp(
                    200,
                    &json!({"data": {"document": null}, "errors": [{"message": "Entity not found: Document"}]}),
                ),
            }
        }
        "ProjectDocuments" => {
            let pid = vars["projectId"].as_str().unwrap_or_default();
            let docs: Vec<Value> = l
                .all("documents")
                .into_iter()
                .filter(|d| d["project"]["id"] == pid)
                .collect();
            json_resp(200, &json!({"data": {"documents": {"nodes": docs}}}))
        }
        "DocumentCreate" => {
            let input = &vars["input"];
            let pid = input["projectId"].as_str().unwrap_or_default();
            if l.get("projects", pid).is_none() {
                return gql_err("Entity not found: Project");
            }
            l.next_doc += 1;
            let id = format!("lin-doc-{}", l.next_doc);
            let doc = json!({"id": id, "title": input["title"], "content": input["content"],
                             "url": format!("https://linear.app/acme/document/{id}"), "updatedAt": now,
                             "creator": {"name": user.login}, "project": {"id": pid}});
            l.put("documents", doc.clone());
            json_resp(
                200,
                &json!({"data": {"documentCreate": {"success": true, "document": doc}}}),
            )
        }
        "DocumentUpdate" => {
            let id = vars["id"].as_str().unwrap_or_default().to_owned();
            let input = vars["input"].clone();
            let Some(doc) = l.get_mut("documents", &id) else {
                return gql_err("Entity not found: Document");
            };
            for k in ["title", "content"] {
                if !input[k].is_null() {
                    doc[k] = input[k].clone();
                }
            }
            doc["updatedAt"] = json!(now);
            let out = doc.clone();
            l.touch("documents", &id);
            json_resp(
                200,
                &json!({"data": {"documentUpdate": {"success": true, "document": out}}}),
            )
        }
        other => gql_err(&format!("Unknown operation {other}")),
    }
}
