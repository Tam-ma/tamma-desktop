//! `tamma watch-commands`: every shell command part that resolved to `unknown`, `shell.opaque`,
//! `ACTION.MISSING` or `shell.run` with no specific command-map entry, by shape and count.
//!
//! It reads the tool-approval audits (`DECISION.AUDIT.MADE`) from the local event store, or
//! from exported `events.json` files (`--from`). Each audit's shape lists the request's parts
//! by program, subcommand, action and reason only: no arguments, paths, hosts or URLs. These
//! are the commands whose shape Tamma can't trust, so it never remembers an answer for them
//! (`tamma_decide::approval_memory`); the fix for each is a command-map entry or a parser fix.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tamma_core::{EventFilter, EventType, Seq};

use crate::commands::{Ctx, Outcome};
use crate::exit::CliError;

const AUDIT: &str = "DECISION.AUDIT.MADE";

/// Why a part is on the watch list.
fn watched(part: &Value) -> Option<&'static str> {
    let action = part["action_id"].as_str().unwrap_or("");
    let reason = part["reason"].as_str().unwrap_or("");
    match (action, reason) {
        (_, "ACTION.MISSING") => Some("action_missing"),
        ("shell.opaque", _) | (_, "shell.opaque") => Some("opaque"),
        ("unknown", _) => Some("unknown"),
        // `map` is a command-map entry; anything else under `shell.run` is the fallback.
        ("shell.run", r) if r != "map" => Some("shell_run_unmapped"),
        _ => None,
    }
}

/// One watched shape.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Shape {
    pub why: &'static str,
    pub command: String,
    pub subcommand: Option<String>,
    pub action_id: String,
    pub reason: String,
}

/// How often a shape came up: in how many asks (audits) and in how many runs.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Count {
    pub audits: u64,
    pub runs: BTreeSet<String>,
}

/// Tallies watched parts over tool-approval audit payloads. An audit counts a shape once,
/// however many of its parts have it.
pub(crate) fn tally<'a>(payloads: impl IntoIterator<Item = &'a Value>) -> BTreeMap<Shape, Count> {
    let mut out: BTreeMap<Shape, Count> = BTreeMap::new();
    for p in payloads {
        if p["decisionKind"] != "tool_approval" {
            continue;
        }
        let run = p["runId"].as_str().unwrap_or("").to_owned();
        let mut shapes = BTreeSet::new();
        let parts = p["shape"]["parts"].as_array().cloned().unwrap_or_default();
        for part in &parts {
            if let Some(why) = watched(part) {
                shapes.insert(Shape {
                    why,
                    command: part["command"].as_str().unwrap_or("").to_owned(),
                    subcommand: part["subcommand"].as_str().map(str::to_owned),
                    action_id: part["action_id"].as_str().unwrap_or("").to_owned(),
                    reason: part["reason"].as_str().unwrap_or("").to_owned(),
                });
            }
        }
        // An unknown request with no parts (a tool Tamma does not know).
        if parts.is_empty() && p["actionId"] == "unknown" {
            shapes.insert(Shape {
                why: "unknown",
                command: String::new(),
                subcommand: None,
                action_id: "unknown".into(),
                reason: String::new(),
            });
        }
        for s in shapes {
            let c = out.entry(s).or_default();
            c.audits += 1;
            if !run.is_empty() {
                c.runs.insert(run.clone());
            }
        }
    }
    out
}

fn rows(tally: &BTreeMap<Shape, Count>) -> Vec<(Shape, Count)> {
    let mut rows: Vec<_> = tally.iter().map(|(s, c)| (s.clone(), c.clone())).collect();
    rows.sort_by(|a, b| b.1.audits.cmp(&a.1.audits).then_with(|| a.0.cmp(&b.0)));
    rows
}

fn render(tally: &BTreeMap<Shape, Count>) -> (Value, String) {
    let rows = rows(tally);
    let body = json!({"shapes": rows.iter().map(|(s, c)| json!({
        "why": s.why, "command": s.command, "subcommand": s.subcommand,
        "action_id": s.action_id, "reason": s.reason,
        "count": c.audits, "runs": c.runs.len(),
    })).collect::<Vec<_>>()});
    let mut text = if rows.is_empty() {
        "No unknown, opaque or unmapped commands.\n".to_owned()
    } else {
        "count  runs  why                 command                    action           reason\n"
            .to_owned()
    };
    for (s, c) in &rows {
        let command = match &s.subcommand {
            Some(sub) => format!("{} {sub}", s.command),
            None => s.command.clone(),
        };
        text.push_str(&format!(
            "{:>5}  {:>4}  {:<18}  {:<25}  {:<15}  {}\n",
            c.audits,
            c.runs.len(),
            s.why,
            command,
            s.action_id,
            s.reason
        ));
    }
    (body, text)
}

/// The audit payloads in an exported `events.json` (an array of stored events).
pub(crate) fn audits_in_export(path: &Path) -> Result<Vec<Value>, CliError> {
    let events: Vec<Value> = serde_json::from_slice(&std::fs::read(path)?)
        .map_err(|_| CliError::usage("Not an events.json export: expected an array of events"))?;
    Ok(events
        .into_iter()
        .filter(|e| e["type"] == AUDIT || e["event_type"] == AUDIT)
        .map(|mut e| e["payload"].take())
        .collect())
}

pub(crate) async fn run(ctx: &Ctx, from: &[PathBuf]) -> Result<Outcome, CliError> {
    let mut payloads = Vec::new();
    if from.is_empty() {
        let mut session = ctx.session().await?;
        let status = session.client.call("daemon.status", json!({})).await?;
        let through: Seq = serde_json::from_value(status["head"].clone())
            .map_err(|_| CliError::internal("Invalid replay head"))?;
        let filter = EventFilter {
            types: vec![EventType::parse(AUDIT)?],
            ..Default::default()
        };
        crate::model::replay_pages(
            &mut session.client,
            filter,
            Seq::ZERO,
            Some(through),
            None,
            |page| payloads.extend(page.events.iter().map(|e| e.payload.clone())),
        )
        .await?;
    } else {
        for path in from {
            payloads.extend(audits_in_export(path)?);
        }
    }
    let (body, text) = render(&tally(&payloads));
    Ok(Outcome::ok("watch-commands", body, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tool-approval audits copied from the 2026-12-06 benchmark exports (gridcalc-sort run
    /// `wf-01a24a21…`, gridcalc's later run `wf-01a24adf…`, tabby-currency run `wf-01a24980…`):
    /// the fields the query reads, parts in their recorded order. The tabby audit keeps its
    /// first four parts.
    fn recorded() -> Vec<Value> {
        let audit = |run: &str, action: &str, parts: Value| {
            json!({"decisionKind": "tool_approval", "runId": run, "actionId": action,
                   "shape": {"parts": parts}})
        };
        let gridcalc = "wf-01a24a21-66d7-713c-b818-c0ff037b3d4d";
        vec![
            audit(
                gridcalc,
                "shell.run",
                json!([
                    {"action_id": "git.read", "command": "git", "level": 1, "reason": "map", "subcommand": "status"},
                    {"action_id": "test.run", "command": "npm", "level": 30, "reason": "map", "subcommand": "test"},
                    {"action_id": "fs.read", "command": "tail", "level": 1, "reason": "map"},
                    {"action_id": "shell.run.local", "command": "npm", "level": 40, "reason": "map", "subcommand": "run"},
                    {"action_id": "shell.run", "command": "<script>", "level": 85, "raised_by": "write_then_read", "reason": "map.s1_write_then_read"},
                ]),
            ),
            audit(
                gridcalc,
                "shell.opaque",
                json!([
                    {"action_id": "shell.opaque", "command": "<grammar_rejected>", "level": 101, "reason": "shell.opaque"},
                    {"action_id": "fs.read", "command": "tail", "level": 1, "reason": "map"},
                    {"action_id": "fs.read", "command": "sed", "level": 1, "reason": "map"},
                ]),
            ),
            audit(
                "wf-01a24980-d714-7201-a7b9-5c122933a6cf",
                "fs.read.outside",
                json!([
                    {"action_id": "shell.run.local", "command": "node", "level": 40, "reason": "map"},
                    {"action_id": "fs.read", "command": "grep", "level": 1, "reason": "map"},
                    {"action_id": "shell.run", "command": "<other>", "level": 85, "reason": "ACTION.MISSING"},
                    {"action_id": "fs.read.outside", "command": "cat", "level": 90, "reason": "map.structural_disqualifier"},
                ]),
            ),
            // An unknown tool: the audit has no shape.
            json!({"decisionKind": "tool_approval", "runId": "wf-01a24adf-4f3e-7385-b4c8-9d0ec9a2b7c6",
                   "actionId": "unknown"}),
            // A read outside the project maps to its own action, so it is not listed.
            audit(
                gridcalc,
                "fs.read.outside",
                json!([
                    {"action_id": "fs.read", "command": "printf", "level": 1, "reason": "map"},
                    {"action_id": "fs.read.outside", "command": "cat", "level": 90, "reason": "map.structural_disqualifier"},
                    {"action_id": "fs.read.outside", "command": "cat", "level": 90, "reason": "map.structural_disqualifier"},
                ]),
            ),
            // Another gridcalc ask with the same rejected shell: counts twice, in one run.
            audit(
                gridcalc,
                "shell.opaque",
                json!([
                    {"action_id": "shell.opaque", "command": "<grammar_rejected>", "level": 101, "reason": "shell.opaque"},
                    {"action_id": "shell.opaque", "command": "<grammar_rejected>", "level": 101, "reason": "shell.opaque"},
                ]),
            ),
            json!({"decisionKind": "review_acceptance", "actionId": "unknown"}),
        ]
    }

    #[test]
    fn counts_each_watched_shape_once_per_ask_with_its_runs() {
        let audits = recorded();
        let t = tally(&audits);
        let get = |why: &str, command: &str| {
            t.iter()
                .find(|(s, _)| s.why == why && s.command == command)
                .map(|(_, c)| (c.audits, c.runs.len()))
        };
        // Two asks had the grammar-rejected part, in one run; the repeated part counts once.
        assert_eq!(get("opaque", "<grammar_rejected>"), Some((2, 1)));
        assert_eq!(get("action_missing", "<other>"), Some((1, 1)));
        assert_eq!(get("shell_run_unmapped", "<script>"), Some((1, 1)));
        assert_eq!(get("unknown", ""), Some((1, 1)));
        // Mapped parts, including a read outside the project, are never listed.
        assert_eq!(t.len(), 4, "{t:?}");
        let (body, text) = render(&t);
        assert_eq!(body["shapes"][0]["command"], "<grammar_rejected>");
        assert_eq!(body["shapes"][0]["count"], 2);
        assert!(text.contains("map.s1_write_then_read"));
    }

    #[test]
    fn reads_an_export_and_ignores_other_events() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.json");
        let mut events: Vec<Value> = recorded()
            .into_iter()
            .map(|p| json!({"type": AUDIT, "payload": p}))
            .collect();
        events.push(json!({"type": "POLICY.AUTONOMY.CHANGED", "payload": {"value": 75}}));
        std::fs::write(&path, serde_json::to_vec(&events).unwrap()).unwrap();
        let audits = audits_in_export(&path).unwrap();
        assert_eq!(audits.len(), recorded().len());
        assert_eq!(tally(&audits), tally(&recorded()));
        std::fs::write(&path, b"{}").unwrap();
        assert!(audits_in_export(&path).is_err());
    }

    #[test]
    fn nothing_watched_says_so() {
        let (body, text) = render(&BTreeMap::new());
        assert_eq!(body["shapes"], json!([]));
        assert!(text.starts_with("No unknown"));
    }
}
