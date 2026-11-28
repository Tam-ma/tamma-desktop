//! Fake Jira Cloud: field discovery, boards and sprints, a small workflow with a
//! transition that requires a resolution, transition execution, sprint moves and JQL search.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::{err_resp, json_resp, query_param, FakeUser};
use crate::http::HttpResponse;

const POINTS: &str = "customfield_10016";
const SPRINT: &str = "customfield_10020";

#[derive(Debug, Default)]
pub(super) struct Jira {
    pub(super) issues: BTreeMap<String, Value>,
    projects: Vec<String>,
}

fn status(name: &str) -> Value {
    let (id, cat) = match name {
        "To Do" => ("1", "new"),
        "In Progress" => ("3", "indeterminate"),
        "In Review" => ("4", "indeterminate"),
        _ => ("5", "done"),
    };
    json!({"id": id, "name": name, "statusCategory": {"key": cat}})
}

/// The transitions available from a status: `(id, name, to, requires_resolution)`.
fn workflow(from: &str) -> Vec<(&'static str, &'static str, &'static str, bool)> {
    match from {
        "To Do" => vec![("11", "Start Progress", "In Progress", false)],
        "In Progress" => vec![
            ("21", "Send to Review", "In Review", false),
            ("12", "Stop Progress", "To Do", false),
        ],
        "In Review" => vec![
            ("31", "Done", "Done", true),
            ("22", "Back to Progress", "In Progress", false),
        ],
        _ => vec![("41", "Reopen", "To Do", false)],
    }
}

fn sprint(id: u64) -> Value {
    match id {
        10 => {
            json!({"id": 10, "name": "Sprint 1", "state": "active", "startDate": "2026-01-05T00:00:00.000Z", "endDate": "2026-01-19T00:00:00.000Z"})
        }
        _ => {
            json!({"id": 11, "name": "Sprint 2", "state": "future", "startDate": null, "endDate": null})
        }
    }
}

fn jira_time(rfc: &str) -> String {
    // 2026-01-01T00:00:01.000Z → 2026-01-01T00:00:01.000+0000
    rfc.trim_end_matches('Z').to_owned() + "+0000"
}

impl Jira {
    pub(super) fn seed(&mut self, key: &str, a: &str, b: &str) {
        self.projects.push(key.to_owned());
        for (n, title, st, at, prio) in [
            (1, "Wire sprint board", "To Do", a, "High"),
            (2, "Validate transitions", "In Progress", b, "Medium"),
        ] {
            let k = format!("{key}-{n}");
            self.issues.insert(
                k.clone(),
                json!({
                    "id": format!("{}", 10000 + n), "key": k,
                    "fields": {
                        "summary": title, "status": status(st), "priority": {"name": prio},
                        "assignee": {"displayName": "Grace"}, "labels": ["backend"], "parent": null,
                        "issuetype": {"name": "Story"}, "project": {"key": key},
                        "description": {"type": "doc", "version": 1, "content": [{"type": "paragraph", "content": [{"type": "text", "text": "ADF body"}]}]},
                        "updated": jira_time(at), POINTS: 3.0, SPRINT: [sprint(10)],
                    }
                }),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle(
    j: &mut Jira,
    user: &FakeUser,
    host: &str,
    method: &str,
    path: &str,
    query: &str,
    body: &Value,
    now: &str,
) -> HttpResponse {
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (method, parts.as_slice()) {
        ("GET", ["rest", "api", "3", "myself"]) => json_resp(
            200,
            &json!({"accountId": user.id, "displayName": user.login, "self": format!("https://{host}/rest/api/3/user")}),
        ),
        ("GET", ["rest", "api", "3", "field"]) => json_resp(
            200,
            &json!([
                {"id": "summary", "name": "Summary", "schema": {"type": "string", "system": "summary"}},
                {"id": "resolution", "name": "Resolution", "schema": {"type": "resolution", "system": "resolution"}},
                {"id": POINTS, "name": "Story point estimate", "schema": {"type": "number", "custom": "com.pyxis.greenhopper.jira:jsw-story-points"}},
                {"id": SPRINT, "name": "Sprint", "schema": {"type": "array", "custom": "com.pyxis.greenhopper.jira:gh-sprint"}},
            ]),
        ),
        ("GET", ["rest", "agile", "1.0", "board"]) => {
            let key = query_param(query, "projectKeyOrId").unwrap_or_default();
            let boards: Vec<Value> = if j.projects.contains(&key) {
                vec![json!({"id": 1, "name": format!("{key} board"), "type": "scrum"})]
            } else {
                vec![]
            };
            json_resp(200, &json!({"values": boards, "isLast": true}))
        }
        ("GET", ["rest", "agile", "1.0", "board", "1", "sprint"]) => json_resp(
            200,
            &json!({"values": [sprint(10), sprint(11)], "isLast": true}),
        ),
        ("POST", ["rest", "agile", "1.0", "sprint", id, "issue"]) => {
            let Ok(sid) = id.parse::<u64>() else {
                return err_resp(404, "sprint not found");
            };
            if sid != 10 && sid != 11 {
                return err_resp(404, "sprint not found");
            }
            for k in body["issues"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if let Some(i) = j.issues.get_mut(k) {
                    i["fields"][SPRINT] = json!([sprint(sid)]);
                    i["fields"]["updated"] = json!(jira_time(now));
                }
            }
            HttpResponse::new(204, Vec::new())
        }
        ("GET", ["rest", "api", "3", "issue", key, "transitions"]) => {
            let Some(i) = j.issues.get(*key) else {
                return err_resp(404, "Issue does not exist");
            };
            let from = i["fields"]["status"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let ts: Vec<Value> = workflow(&from)
                .into_iter()
                .map(|(id, name, to, res)| {
                    let mut fields = json!({});
                    if res {
                        fields["resolution"] = json!({"required": true, "hasDefaultValue": false,
                            "allowedValues": [{"id": "10000", "name": "Done"}, {"id": "10001", "name": "Won't Do"}]});
                    }
                    json!({"id": id, "name": name, "to": status(to), "fields": fields})
                })
                .collect();
            json_resp(200, &json!({"transitions": ts}))
        }
        ("POST", ["rest", "api", "3", "issue", key, "transitions"]) => {
            let Some(i) = j.issues.get_mut(*key) else {
                return err_resp(404, "Issue does not exist");
            };
            let from = i["fields"]["status"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let tid = body["transition"]["id"].as_str().unwrap_or_default();
            let Some((_, _, to, res)) = workflow(&from).into_iter().find(|t| t.0 == tid) else {
                return err_resp(400, "Transition id is not valid for this issue");
            };
            if res
                && !matches!(
                    body["fields"]["resolution"]["id"].as_str(),
                    Some("10000" | "10001")
                )
            {
                return err_resp(400, "Field 'resolution' is required");
            }
            i["fields"]["status"] = status(to);
            i["fields"]["updated"] = json!(jira_time(now));
            HttpResponse::new(204, Vec::new())
        }
        ("GET", ["rest", "api", "3", "issue", key]) => match j.issues.get(*key) {
            Some(i) => json_resp(200, i),
            None => err_resp(404, "Issue does not exist"),
        },
        ("POST", ["rest", "api", "3", "search", "jql"]) => {
            let jql = body["jql"].as_str().unwrap_or_default();
            let max = usize::try_from(body["maxResults"].as_u64().unwrap_or(50)).unwrap_or(50);
            let start: usize = body["nextPageToken"]
                .as_str()
                .and_then(|t| t.parse().ok())
                .unwrap_or(0);
            let all: Vec<Value> = j
                .issues
                .values()
                .filter(|i| {
                    i["fields"]["project"]["key"]
                        .as_str()
                        .is_some_and(|k| jql.contains(&format!("\"{k}\"")))
                })
                .cloned()
                .collect();
            let page: Vec<Value> = all.iter().skip(start).take(max).cloned().collect();
            let end = start + page.len();
            let last = end >= all.len();
            json_resp(
                200,
                &json!({"issues": page, "isLast": last, "nextPageToken": if last { Value::Null } else { json!(end.to_string()) }}),
            )
        }
        _ => err_resp(404, "Not Found"),
    }
}
