//! The native Linear GraphQL model.
//!
//! Pinned operation documents, a static complexity estimator that keeps every query at or
//! below Linear's 10,000-point ceiling, and mappers from GraphQL nodes to cached
//! [`Entity`] rows plus typed edges:
//!
//! | Kind | Edges (source → target) |
//! |---|---|
//! | `team` | — |
//! | `state` | `team` |
//! | `label` | `team`, `parent` (label group) |
//! | `initiative` | `contains` → project (ordered) |
//! | `project` | `team` (many) |
//! | `milestone` | `project` |
//! | `cycle` | `team` |
//! | `issue` | `team`, `project`, `milestone`, `cycle`, `parent` (epic), `state`, `label`, `blocks`, `related`, `duplicate` |
//! | `comment` | `issue`, `parent` |
//! | `document` | `project` |
//!
//! Native UUIDs are identities; identifiers like `ENG-12` are display keys. Priorities stay
//! native integers (0 none, 1 urgent, 2 high, 3 normal, 4 low).

use serde_json::{json, Value};

use crate::cache::Entity;

/// Linear's documented per-query complexity ceiling.
pub const MAX_COMPLEXITY: u64 = 10_000;

/// One pinned, paginated list stream.
#[derive(Debug, Clone, Copy)]
pub struct Stream {
    pub name: &'static str,
    pub kind: &'static str,
    pub operation: &'static str,
    /// Root connection field in `data`.
    pub root: &'static str,
    pub query: &'static str,
    /// Estimated points per node (objects = 1, scalars = 0.1, nested connections × first).
    pub node_cost: u64,
    pub desired_page: u64,
    /// Incremental by `updatedAt` (otherwise a full inventory sweep with tombstones).
    pub incremental: bool,
}

impl Stream {
    /// Largest page that keeps the estimate within the ceiling.
    pub fn page_size(&self) -> u64 {
        self.desired_page
            .min((MAX_COMPLEXITY - 1) / self.node_cost.max(1))
            .max(1)
    }

    pub fn estimate(&self, first: u64) -> u64 {
        first * self.node_cost + 1
    }
}

/// The issue stream: synced with the others, and re-read after a single-issue update.
pub const ISSUE_STREAM: Stream = Stream {
    name: "issues",
    kind: "issue",
    operation: "Issues",
    root: "issues",
    query: "query Issues($first: Int!, $after: String, $updatedSince: DateTimeOrDuration) { issues(first: $first, after: $after, orderBy: updatedAt, filter: { updatedAt: { gte: $updatedSince } }) { nodes { id identifier title priority estimate url sortOrder updatedAt state { id name type } team { id } project { id } projectMilestone { id } cycle { id } parent { id } assignee { id name } labels(first: 20) { nodes { id name } } } pageInfo { hasNextPage endCursor } } }",
    node_cost: 10 + 20 * 2,
    desired_page: 100,
    incremental: true,
};

/// Topology first, then work items, then evidence (D8-4 D2: the UI marks coverage while the
/// issue graph hydrates).
pub const STREAMS: &[Stream] = &[
    Stream {
        name: "teams",
        kind: "team",
        operation: "Teams",
        root: "teams",
        query: "query Teams($first: Int!, $after: String) { teams(first: $first, after: $after) { nodes { id key name updatedAt } pageInfo { hasNextPage endCursor } } }",
        node_cost: 2,
        desired_page: 100,
        incremental: false,
    },
    Stream {
        name: "workflow_states",
        kind: "state",
        operation: "WorkflowStates",
        root: "workflowStates",
        query: "query WorkflowStates($first: Int!, $after: String) { workflowStates(first: $first, after: $after) { nodes { id name type position updatedAt team { id } } pageInfo { hasNextPage endCursor } } }",
        node_cost: 3,
        desired_page: 250,
        incremental: false,
    },
    Stream {
        name: "labels",
        kind: "label",
        operation: "IssueLabels",
        root: "issueLabels",
        query: "query IssueLabels($first: Int!, $after: String) { issueLabels(first: $first, after: $after) { nodes { id name color isGroup updatedAt team { id } parent { id } } pageInfo { hasNextPage endCursor } } }",
        node_cost: 4,
        desired_page: 250,
        incremental: false,
    },
    Stream {
        name: "initiatives",
        kind: "initiative",
        operation: "Initiatives",
        root: "initiatives",
        query: "query Initiatives($first: Int!, $after: String) { initiatives(first: $first, after: $after) { nodes { id name status targetDate updatedAt projects(first: 50) { nodes { id } } } pageInfo { hasNextPage endCursor } } }",
        node_cost: 2 + 50,
        desired_page: 50,
        incremental: false,
    },
    Stream {
        name: "projects",
        kind: "project",
        operation: "Projects",
        root: "projects",
        query: "query Projects($first: Int!, $after: String) { projects(first: $first, after: $after) { nodes { id name state url targetDate updatedAt teams(first: 20) { nodes { id } } } pageInfo { hasNextPage endCursor } } }",
        node_cost: 2 + 20,
        desired_page: 100,
        incremental: false,
    },
    Stream {
        name: "milestones",
        kind: "milestone",
        operation: "ProjectMilestones",
        root: "projectMilestones",
        query: "query ProjectMilestones($first: Int!, $after: String) { projectMilestones(first: $first, after: $after) { nodes { id name targetDate sortOrder updatedAt project { id } } pageInfo { hasNextPage endCursor } } }",
        node_cost: 3,
        desired_page: 250,
        incremental: false,
    },
    Stream {
        name: "cycles",
        kind: "cycle",
        operation: "Cycles",
        root: "cycles",
        query: "query Cycles($first: Int!, $after: String) { cycles(first: $first, after: $after) { nodes { id number name startsAt endsAt updatedAt team { id } } pageInfo { hasNextPage endCursor } } }",
        node_cost: 3,
        desired_page: 250,
        incremental: false,
    },
    ISSUE_STREAM,
    Stream {
        name: "relations",
        kind: "relation",
        operation: "IssueRelations",
        root: "issueRelations",
        query: "query IssueRelations($first: Int!, $after: String) { issueRelations(first: $first, after: $after) { nodes { id type updatedAt issue { id } relatedIssue { id } } pageInfo { hasNextPage endCursor } } }",
        node_cost: 3,
        desired_page: 250,
        incremental: false,
    },
    Stream {
        name: "comments",
        kind: "comment",
        operation: "Comments",
        root: "comments",
        query: "query Comments($first: Int!, $after: String, $updatedSince: DateTimeOrDuration) { comments(first: $first, after: $after, filter: { updatedAt: { gte: $updatedSince } }) { nodes { id body createdAt updatedAt user { name } issue { id } parent { id } } pageInfo { hasNextPage endCursor } } }",
        node_cost: 5,
        desired_page: 100,
        incremental: true,
    },
    Stream {
        name: "documents",
        kind: "document",
        operation: "Documents",
        root: "documents",
        query: "query Documents($first: Int!, $after: String, $updatedSince: DateTimeOrDuration) { documents(first: $first, after: $after, filter: { updatedAt: { gte: $updatedSince } }) { nodes { id title content url updatedAt creator { name } project { id } } pageInfo { hasNextPage endCursor } } }",
        node_cost: 4,
        desired_page: 50,
        incremental: true,
    },
];

pub const VIEWER: &str =
    "query Viewer { viewer { id name email } organization { id name urlKey } }";

pub const ISSUE_UPDATE: &str = "mutation IssueUpdate($id: String!, $input: IssueUpdateInput!) { issueUpdate(id: $id, input: $input) { success issue { id identifier title priority estimate url sortOrder updatedAt state { id name type } team { id } project { id } projectMilestone { id } cycle { id } parent { id } assignee { id name } labels(first: 20) { nodes { id name } } } } }";

pub const DOCUMENT: &str = "query Document($id: String!) { document(id: $id) { id title content url updatedAt creator { name } project { id } } }";

pub const PROJECT_DOCUMENTS: &str = "query ProjectDocuments($projectId: ID!, $first: Int!) { documents(first: $first, filter: { project: { id: { eq: $projectId } } }) { nodes { id title content url updatedAt creator { name } project { id } } } }";

pub const DOCUMENT_CREATE: &str = "mutation DocumentCreate($input: DocumentCreateInput!) { documentCreate(input: $input) { success document { id title content url updatedAt creator { name } project { id } } } }";

pub const DOCUMENT_UPDATE: &str = "mutation DocumentUpdate($id: String!, $input: DocumentUpdateInput!) { documentUpdate(id: $id, input: $input) { success document { id title content url updatedAt creator { name } project { id } } } }";

/// Complexity estimates for the single-shot operations.
pub const ISSUE_UPDATE_COST: u64 = 60;
pub const DOCUMENT_COST: u64 = 5;
pub const PROJECT_DOCUMENTS_FIRST: u64 = 100;

pub(crate) fn sid(v: &Value, k: &str) -> String {
    v[k]["id"].as_str().unwrap_or_default().to_owned()
}

fn st(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or_default().to_owned()
}

/// A typed edge: `(edge kind, target id, position)`.
pub type Edge = (String, String, i64);
/// A mapped node: entity, edges, owned edge kinds and search text.
pub type Mapped = (Entity, Vec<Edge>, Vec<&'static str>, String);

/// Maps one GraphQL node to an entity, its edges (`(edge, target, position)`), the edge kinds
/// it owns, and its search text.
pub fn map_node(
    stream: &Stream,
    account_id: &str,
    tenant: &str,
    node: &Value,
    now: &str,
) -> Option<Mapped> {
    let id = node["id"].as_str()?.to_owned();
    let version = node["updatedAt"]
        .as_str()
        .unwrap_or("1970-01-01T00:00:00.000Z")
        .to_owned();
    let mut edges: Vec<(String, String, i64)> = Vec::new();
    let one = |edges: &mut Vec<(String, String, i64)>, edge: &str, target: String| {
        if !target.is_empty() {
            edges.push((edge.to_owned(), target, 0));
        }
    };
    let (key, title, state, fields, owned): (
        Option<String>,
        String,
        Option<String>,
        Value,
        Vec<&'static str>,
    ) = match stream.kind {
        "team" => (
            Some(st(node, "key")),
            st(node, "name"),
            None,
            json!({}),
            vec![],
        ),
        "state" => {
            one(&mut edges, "team", sid(node, "team"));
            (
                None,
                st(node, "name"),
                Some(st(node, "type")),
                json!({"type": node["type"], "position": node["position"]}),
                vec!["team"],
            )
        }
        "label" => {
            one(&mut edges, "team", sid(node, "team"));
            one(&mut edges, "parent", sid(node, "parent"));
            (
                None,
                st(node, "name"),
                None,
                json!({"color": node["color"], "is_group": node["isGroup"]}),
                vec!["team", "parent"],
            )
        }
        "initiative" => {
            for (i, p) in node["projects"]["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                if let Some(pid) = p["id"].as_str() {
                    edges.push((
                        "contains".into(),
                        pid.to_owned(),
                        i64::try_from(i).unwrap_or(0),
                    ));
                }
            }
            (
                None,
                st(node, "name"),
                Some(st(node, "status")),
                json!({"target_date": node["targetDate"]}),
                vec!["contains"],
            )
        }
        "project" => {
            for t in node["teams"]["nodes"].as_array().into_iter().flatten() {
                one(&mut edges, "team", st(t, "id"));
            }
            (
                None,
                st(node, "name"),
                Some(st(node, "state")),
                json!({"url": node["url"], "target_date": node["targetDate"]}),
                vec!["team"],
            )
        }
        "milestone" => {
            one(&mut edges, "project", sid(node, "project"));
            (
                None,
                st(node, "name"),
                None,
                json!({"target_date": node["targetDate"], "sort_order": node["sortOrder"]}),
                vec!["project"],
            )
        }
        "cycle" => {
            one(&mut edges, "team", sid(node, "team"));
            (
                None,
                node["name"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("Cycle {}", node["number"])),
                None,
                json!({"number": node["number"], "starts_at": node["startsAt"], "ends_at": node["endsAt"]}),
                vec!["team"],
            )
        }
        "issue" => {
            for (edge, field) in [
                ("team", "team"),
                ("project", "project"),
                ("milestone", "projectMilestone"),
                ("cycle", "cycle"),
                ("state", "state"),
            ] {
                one(&mut edges, edge, sid(node, field));
            }
            let parent = sid(node, "parent");
            if !parent.is_empty() {
                let pos = node["sortOrder"].as_f64().map_or(0, |f| f as i64);
                edges.push(("parent".into(), parent, pos));
            }
            let labels: Vec<Value> = node["labels"]["nodes"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for l in &labels {
                one(&mut edges, "label", st(l, "id"));
            }
            (
                Some(st(node, "identifier")),
                st(node, "title"),
                Some(
                    node["state"]["type"]
                        .as_str()
                        .unwrap_or("unstarted")
                        .to_owned(),
                ),
                json!({
                    "identifier": node["identifier"],
                    "priority": node["priority"].as_i64().unwrap_or(0),
                    "estimate": node["estimate"],
                    "url": node["url"],
                    "state_id": node["state"]["id"],
                    "state_name": node["state"]["name"],
                    "assignee": node["assignee"]["name"],
                    "assignee_id": node["assignee"]["id"],
                    "labels": labels.iter().map(|l| l["name"].clone()).collect::<Vec<_>>(),
                    "label_ids": labels.iter().map(|l| l["id"].clone()).collect::<Vec<_>>(),
                    "team_id": node["team"]["id"],
                    "project_id": node["project"]["id"],
                    "milestone_id": node["projectMilestone"]["id"],
                    "cycle_id": node["cycle"]["id"],
                    "parent_id": node["parent"]["id"],
                }),
                vec![
                    "team",
                    "project",
                    "milestone",
                    "cycle",
                    "state",
                    "parent",
                    "label",
                ],
            )
        }
        "relation" => {
            let issue = sid(node, "issue");
            let related = sid(node, "relatedIssue");
            let ty = st(node, "type");
            (
                None,
                format!("{issue} {ty} {related}"),
                Some(ty.clone()),
                json!({"type": ty, "issue_id": issue, "related_issue_id": related}),
                vec![],
            )
        }
        "comment" => {
            one(&mut edges, "issue", sid(node, "issue"));
            one(&mut edges, "parent", sid(node, "parent"));
            (
                None,
                tamma_core::redact::sanitize(node["body"].as_str().unwrap_or(""), 120),
                None,
                json!({"body": node["body"], "author": node["user"]["name"], "created_at": node["createdAt"]}),
                vec!["issue", "parent"],
            )
        }
        "document" => {
            one(&mut edges, "project", sid(node, "project"));
            (
                None,
                st(node, "title"),
                None,
                json!({
                    "content": node["content"],
                    "url": node["url"],
                    "creator": node["creator"]["name"],
                    "project_id": node["project"]["id"],
                }),
                vec!["project"],
            )
        }
        _ => return None,
    };
    let search = format!("{} {}", key.clone().unwrap_or_default(), title);
    Some((
        Entity {
            account_id: account_id.to_owned(),
            tenant: tenant.to_owned(),
            kind: stream.kind.to_owned(),
            external_id: id,
            key,
            title,
            state,
            source_version: version,
            fields,
            observed_at: now.to_owned(),
            tombstone: false,
        },
        edges,
        owned,
        search,
    ))
}

/// Relation edges are owned by the source issue but arrive in their own stream.
pub fn relation_edge(entity: &Entity) -> Option<(String, String, String)> {
    let f = &entity.fields;
    let ty = match f["type"].as_str()? {
        "blocks" => "blocks",
        "duplicate" => "duplicate",
        "related" => "related",
        _ => return None,
    };
    Some((
        f["issue_id"].as_str()?.to_owned(),
        ty.to_owned(),
        f["related_issue_id"].as_str()?.to_owned(),
    ))
}

/// Linear priority (0-4) → desktop priority.
pub fn desktop_priority(p: i64) -> &'static str {
    match p {
        1 => "urgent",
        2 => "high",
        3 => "medium",
        4 => "low",
        _ => "none",
    }
}

/// Linear workflow-state type → desktop task status.
pub fn desktop_status(state_type: &str, state_name: &str) -> &'static str {
    match state_type {
        "backlog" | "triage" => "backlog",
        "started" if state_name.to_ascii_lowercase().contains("review") => "in_review",
        "started" => "in_progress",
        "completed" | "canceled" => "done",
        _ => "todo",
    }
}

/// `TASK.ISSUE.SYNCED` payload for a cached Linear issue.
pub fn task_payload(account_id: &str, e: &Entity) -> Value {
    let f = &e.fields;
    let task_id = format!("linear:{}", e.external_id);
    json!({
        "task_id": task_id,
        "taskId": task_id,
        "title": format!("{} {}", e.key.clone().unwrap_or_default(), e.title).trim(),
        "status": desktop_status(e.state.as_deref().unwrap_or(""), f["state_name"].as_str().unwrap_or("")),
        "priority": desktop_priority(f["priority"].as_i64().unwrap_or(0)),
        "milestoneId": f["milestone_id"],
        "projectId": f["project_id"],
        "source": "linear",
        "url": f["url"],
        "assignee": f["assignee"],
        "labels": f["labels"],
        "issueKey": e.key,
        "issueId": e.external_id,
        "accountId": account_id,
        "nativePriority": f["priority"],
        "parentId": f["parent_id"],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_stream_fits_the_complexity_ceiling() {
        for s in STREAMS {
            let first = s.page_size();
            assert!(s.estimate(first) <= MAX_COMPLEXITY, "{}", s.name);
            assert!(first >= 1);
        }
    }

    const _: () = assert!(ISSUE_UPDATE_COST < MAX_COMPLEXITY);

    #[test]
    fn priorities_are_preserved_natively() {
        let stream = &ISSUE_STREAM;
        for p in 0..=4 {
            let node = json!({"id": format!("i{p}"), "identifier": "ENG-1", "title": "t", "priority": p, "updatedAt": "2026-01-01T00:00:00.000Z", "state": {"id": "s", "type": "started", "name": "In Review"}});
            let (e, ..) = map_node(stream, "a", "w", &node, "now").unwrap();
            assert_eq!(e.fields["priority"], p);
            let task = task_payload("a", &e);
            assert_eq!(task["nativePriority"], p);
            assert_eq!(task["status"], "in_review");
        }
        assert_eq!(desktop_priority(3), "medium");
    }
}
