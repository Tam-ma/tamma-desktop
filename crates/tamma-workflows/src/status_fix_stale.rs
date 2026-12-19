//! Story D15-26 Part A, step 5 of `status-answer`: `fix-stale`.
//!
//! `reconcile` lists every doc, PR description and label that a live source contradicts. This
//! step updates each one it can update safely, at the edit's own action level, and flags the
//! rest:
//!
//! | stale item | what happens | action |
//! |---|---|---|
//! | a line of a PR description, PR opened by Tamma | the state word in that one line is replaced (a done item's `- [ ]` is ticked) | `forge.pr.edit` |
//! | a line of a PR description, PR opened by someone else | flagged (`not_tammas_pr`): no action lets Tamma rewrite another author's description | none |
//! | a PR label, the project's label for the live state known | the stale label is taken off and the live one put on | `forge.pr.label` |
//! | a PR label, no live label known | flagged (`no_safe_edit`) | none |
//! | a document in the repository | flagged (`doc_needs_review`): changing a tracked file needs a commit and a review, not a bookkeeping edit | none |
//! | anything with no recorded location, or a line the state word cannot be found in | flagged (`no_safe_edit`) | none |
//!
//! Every edit goes through [`Workflows::action_gate_at_revision`], the same gate every other
//! step uses: under the dial it runs at once; above it the person is asked through the normal
//! inbox card (this step never asks anyone itself); denied by policy (`denied`) or declined by
//! the person (`declined`), the item is flagged instead. An edit the forge refuses is flagged
//! (`edit_failed`).
//!
//! Edits are idempotent. Each item's outcome is saved in the step's output, so a step that runs
//! again (after an answer, or a restart) never redoes one; the forge call carries a stable
//! effect key; and the forge reads the pull request first, so an edit it already holds changes
//! nothing (`changed: false`).

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::engine::{load_workflow, Step, WorkflowRow};
use crate::error::Result;
use crate::events::ev;
use crate::governance::Decision;
use crate::ports::{StaleEdit, StaleEditRequest};
use crate::status_answer::{
    StaleSourceFinding, StaleTarget, STALE_FLAGGED_EVENT, STALE_UPDATED_EVENT,
};
use crate::Workflows;

const STAGE_ID: &str = "fix-stale";

/// Longest description line this step rewrites.
const MAX_LINE: usize = 300;

/// What `fix-stale` does with one stale item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StaleFix {
    /// Make `edit`, gated as `action_id`.
    Edit {
        action_id: &'static str,
        edit: StaleEdit,
    },
    /// Only flag it, for `reason` (a closed code).
    Flag { reason: &'static str },
}

/// Decides, without reading anything, what to do with `item`.
pub fn plan_fix(item: &StaleSourceFinding) -> StaleFix {
    let flag = |reason| StaleFix::Flag { reason };
    match &item.target {
        None => flag("no_safe_edit"),
        Some(StaleTarget::Doc { .. }) => flag("doc_needs_review"),
        Some(StaleTarget::PrBody {
            repo,
            number,
            line,
            opened_by_tamma,
        }) => {
            if !opened_by_tamma {
                return flag("not_tammas_pr");
            }
            match updated_line(line, &item.stale_state, &item.live_state) {
                Some(to) => StaleFix::Edit {
                    action_id: "forge.pr.edit",
                    edit: StaleEdit::PrBody {
                        repo: repo.clone(),
                        number: *number,
                        from: line.clone(),
                        to,
                    },
                },
                None => flag("no_safe_edit"),
            }
        }
        Some(StaleTarget::PrLabel {
            repo,
            number,
            label,
            live_label,
        }) => match live_label
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty() && *l != label.trim())
        {
            Some(live) if !label.trim().is_empty() => StaleFix::Edit {
                action_id: "forge.pr.label",
                edit: StaleEdit::PrLabel {
                    repo: repo.clone(),
                    number: *number,
                    remove: label.clone(),
                    add: Some(live.to_owned()),
                },
            },
            _ => flag("no_safe_edit"),
        },
    }
}

/// `line` with the stale state word replaced by the live one (`_` read as a space too), and a
/// done item's open checkbox ticked. `None` when nothing in the line names the stale state, or
/// the line is not a single short line.
pub fn updated_line(line: &str, stale_state: &str, live_state: &str) -> Option<String> {
    if line.trim().is_empty() || line.contains('\n') || line.len() > MAX_LINE {
        return None;
    }
    let stale = stale_state.trim();
    let live = live_state.trim().replace('_', " ");
    if stale.is_empty() || live.is_empty() {
        return None;
    }
    let spaced = stale.replace('_', " ");
    let mut out = None;
    for needle in [stale, spaced.as_str()] {
        if let Some(replaced) = replace_word(line, needle, &live) {
            out = Some(replaced);
            break;
        }
    }
    let mut out = out?;
    let done = matches!(
        live_state.trim().to_ascii_lowercase().as_str(),
        "done" | "completed" | "merged" | "decided" | "closed"
    );
    if done {
        if let Some(i) = out.find("[ ]") {
            if out[..i]
                .trim()
                .trim_start_matches(['-', '*'])
                .trim()
                .is_empty()
            {
                out.replace_range(i..i + 3, "[x]");
            }
        }
    }
    (out != line).then_some(out)
}

/// Replaces every whole-word, ASCII-case-insensitive `needle` in `hay` with `with`.
fn replace_word(hay: &str, needle: &str, with: &str) -> Option<String> {
    let lower = hay.to_ascii_lowercase();
    let n = needle.to_ascii_lowercase();
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let mut out = String::with_capacity(hay.len());
    let mut last = 0;
    let mut found = false;
    let mut from = 0;
    while let Some(off) = lower[from..].find(&n) {
        let start = from + off;
        let end = start + n.len();
        if !word(hay[..start].chars().next_back()) && !word(hay[end..].chars().next()) {
            out.push_str(&hay[last..start]);
            out.push_str(with);
            last = end;
            found = true;
        }
        from = end;
    }
    found.then(|| {
        out.push_str(&hay[last..]);
        out
    })
}

/// A stable id for `item` and the fix planned for it: the same stale item with the same fix
/// gets the same id in every pass of the step.
fn fingerprint(item: &StaleSourceFinding, fix: &StaleFix) -> String {
    let planned = match fix {
        StaleFix::Edit { action_id, edit } => json!({"action": action_id, "edit": edit}),
        StaleFix::Flag { reason } => json!({"flag": reason}),
    };
    let key = json!({
        "entity": item.entity_key,
        "stale": item.stale_source_id,
        "live": item.live_source_id,
        "live_state": item.live_state,
        "fix": planned,
    });
    let digest = Sha256::digest(key.to_string().as_bytes());
    hex::encode(&digest[..8])
}

/// The base payload every `STATUS.STALE.*` event carries. No field is ever null.
fn base_payload(wf: &WorkflowRow, item: &StaleSourceFinding) -> Map<String, Value> {
    let mut p = Map::new();
    p.insert("projectId".into(), json!(wf.project_id));
    p.insert("workflowId".into(), json!(wf.workflow_id));
    p.insert("entityKey".into(), json!(item.entity_key));
    p.insert("staleSourceId".into(), json!(item.stale_source_id));
    p.insert("staleLink".into(), json!(item.stale_link));
    p.insert("liveSourceId".into(), json!(item.live_source_id));
    p.insert("liveLink".into(), json!(item.live_link));
    p.insert("liveState".into(), json!(item.live_state));
    p
}

/// How the gate answered for one edit: `decision` as ACT-EVENTS names it.
struct Gated {
    action_id: &'static str,
    level: u8,
    decision: &'static str,
}

impl Gated {
    fn insert_into(&self, p: &mut Map<String, Value>) {
        p.insert("actionId".into(), json!(self.action_id));
        p.insert("level".into(), json!(self.level));
        p.insert("decision".into(), json!(self.decision));
        // Tamma's gate decided, or a person answered its card.
        p.insert("decidedBy".into(), json!("tamma"));
    }
}

/// One item's result in this pass.
enum Outcome {
    Updated {
        gated: Gated,
        changed: bool,
    },
    Flagged {
        reason: &'static str,
        gated: Option<Gated>,
    },
    Waiting {
        bookmark_id: String,
    },
}

impl Workflows {
    pub(crate) fn status_fix_stale(&self, wf: &WorkflowRow) -> Result<Step> {
        let stale_items: Vec<StaleSourceFinding> = wf
            .outputs
            .get("answer")
            .and_then(|v| v.get("stale_items"))
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        // Outcomes saved by an earlier pass of this step (an answered card, a restart).
        let mut items: Map<String, Value> = wf
            .outputs
            .get(STAGE_ID)
            .and_then(|v| v.get("items"))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();

        let mut waiting_on: Option<String> = None;
        for item in &stale_items {
            let fix = plan_fix(item);
            let fp = fingerprint(item, &fix);
            if items
                .get(&fp)
                .and_then(|v| v["outcome"].as_str())
                .is_some_and(|o| o != "waiting")
            {
                continue;
            }
            let asked_before = items.get(&fp).is_some_and(|v| v["outcome"] == "waiting");
            let outcome = match &fix {
                StaleFix::Flag { reason } => Outcome::Flagged {
                    reason,
                    gated: None,
                },
                StaleFix::Edit { action_id, edit } => {
                    self.fix_stale_edit(wf, item, &fp, action_id, edit, asked_before)?
                }
            };
            let record = match &outcome {
                Outcome::Waiting { bookmark_id } => {
                    waiting_on.get_or_insert_with(|| bookmark_id.clone());
                    json!({"entity_key": item.entity_key, "outcome": "waiting", "bookmark_id": bookmark_id})
                }
                Outcome::Updated { gated, changed } => json!({
                    "entity_key": item.entity_key,
                    "outcome": if *changed { "updated" } else { "already_current" },
                    "action_id": gated.action_id,
                    "decision": gated.decision,
                }),
                Outcome::Flagged { reason, gated } => {
                    let mut v = json!({"entity_key": item.entity_key, "outcome": "flagged", "reason": reason});
                    if let Some(g) = gated {
                        v["action_id"] = json!(g.action_id);
                        v["decision"] = json!(g.decision);
                    }
                    v
                }
            };
            items.insert(fp, record);
            // The event and the saved outcome commit together, so a pass that runs again
            // neither records an item twice nor loses one.
            let state = json!({"items": items});
            let now = self.now();
            self.tx(|tx| {
                match &outcome {
                    Outcome::Waiting { .. } => {}
                    Outcome::Updated { gated, changed } => {
                        let mut p = base_payload(wf, item);
                        gated.insert_into(&mut p);
                        p.insert("changed".into(), json!(changed));
                        ev(STALE_UPDATED_EVENT, Value::Object(p))
                            .tag("projectId", &wf.project_id)
                            .tag("workflowId", &wf.workflow_id)
                            .emit(tx)?;
                    }
                    Outcome::Flagged { reason, gated } => {
                        let mut p = base_payload(wf, item);
                        p.insert("reason".into(), json!(reason));
                        p.insert("suggestedAction".into(), json!(item.suggested_action));
                        if let Some(g) = gated {
                            g.insert_into(&mut p);
                        }
                        ev(STALE_FLAGGED_EVENT, Value::Object(p))
                            .tag("projectId", &wf.project_id)
                            .tag("workflowId", &wf.workflow_id)
                            .emit(tx)?;
                    }
                }
                let current = load_workflow(tx, &wf.workflow_id)?;
                let mut outputs = current.outputs.clone();
                outputs.insert(STAGE_ID.to_owned(), state.clone());
                tx.execute(
                    "UPDATE workflows SET outputs = ?2, updated_at = ?3 WHERE workflow_id = ?1",
                    rusqlite::params![wf.workflow_id, serde_json::to_string(&outputs)?, now],
                )?;
                Ok(())
            })?;
        }

        if let Some(bookmark_id) = waiting_on {
            return Ok(Step::Waiting {
                bookmark_id,
                kind: "action".into(),
            });
        }

        let count = |o: &str| items.values().filter(|v| v["outcome"] == o).count();
        let (updated, current, flagged) =
            (count("updated"), count("already_current"), count("flagged"));
        let follow_ups: Vec<&StaleSourceFinding> = stale_items
            .iter()
            .filter(|item| {
                let fp = fingerprint(item, &plan_fix(item));
                items.get(&fp).is_some_and(|v| v["outcome"] == "flagged")
            })
            .collect();
        Ok(Step::Done {
            capture: Some(json!({
                "owner_role": "orchestrator",
                "bookkeeping": true,
                "updated": updated,
                "flagged": flagged,
            })),
            document_id: None,
            output: Some(json!({
                "updated_count": updated,
                "already_current_count": current,
                "flagged_count": flagged,
                "follow_ups": follow_ups,
                "items": items,
            })),
        })
    }

    /// Gates and, when allowed, makes one edit.
    fn fix_stale_edit(
        &self,
        wf: &WorkflowRow,
        item: &StaleSourceFinding,
        fp: &str,
        action_id: &'static str,
        edit: &StaleEdit,
        asked_before: bool,
    ) -> Result<Outcome> {
        let resolved = self.read(|c| crate::policy::decide(c, action_id))?;
        let level = resolved.min_autonomy;
        let (repo, number) = edit.pull_request();
        let (title, summary) = match edit {
            StaleEdit::PrBody { from, to, .. } => (
                format!("Update the description of {repo}#{number}"),
                format!(
                    "The status answer found this pull request's description out of date ({} says '{}'). This changes one line:\n- {from}\n+ {to}",
                    item.live_link, item.live_state
                ),
            ),
            StaleEdit::PrLabel { remove, add, .. } => (
                format!("Change a label on {repo}#{number}"),
                format!(
                    "The status answer found this pull request's label out of date ({} says '{}'). This takes off '{remove}'{}.",
                    item.live_link,
                    item.live_state,
                    add.as_deref()
                        .map(|a| format!(" and puts on '{a}'"))
                        .unwrap_or_default()
                ),
            ),
        };
        let stage = format!("{STAGE_ID}.{fp}");
        let subject = json!({
            "kind": "action",
            "id": stage,
            "action_key": action_id,
            "link": item.stale_link,
        });
        let gate =
            self.action_gate_at_revision(wf, &stage, action_id, &title, &summary, subject, fp);
        let gated = |decision| Gated {
            action_id,
            level,
            decision,
        };
        match gate {
            Err(e) if e.stable_code() == Some("GOVERNANCE.DENIED") => Ok(Outcome::Flagged {
                reason: "denied",
                gated: Some(gated("denied")),
            }),
            Err(e) => Err(e),
            Ok(Some(Step::Waiting { bookmark_id, .. })) => Ok(Outcome::Waiting { bookmark_id }),
            Ok(Some(_)) => Ok(Outcome::Flagged {
                reason: "declined",
                gated: Some(gated("denied")),
            }),
            Ok(None) => {
                let decision = if asked_before || resolved.decision != Decision::Automated {
                    "asked"
                } else {
                    "auto"
                };
                let req = StaleEditRequest {
                    effect_key: format!("{}:{STAGE_ID}:{fp}", wf.workflow_id),
                    project_id: wf.project_id.clone(),
                    workflow_id: wf.workflow_id.clone(),
                    repo_path: wf.params["repo_path"]
                        .as_str()
                        .map(std::path::PathBuf::from),
                    edit: edit.clone(),
                };
                match self.cfg.ports.forge.edit_stale(&req) {
                    Ok(v) => Ok(Outcome::Updated {
                        gated: gated(decision),
                        changed: v["changed"].as_bool().unwrap_or(true),
                    }),
                    Err(_) => {
                        // The forge's message can name an account: it stays out of the log.
                        tracing::warn!(
                            workflow_id = %wf.workflow_id,
                            action_id,
                            "status-answer: a stale item could not be edited; flagged instead"
                        );
                        Ok(Outcome::Flagged {
                            reason: "edit_failed",
                            gated: Some(gated(decision)),
                        })
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::RecordingForge;
    use crate::status_answer::DEFINITION_ID;
    use crate::{null_sink, WorkflowsConfig};
    use std::sync::Arc;

    const REPO: &str = "Tam-ma/tamma-desktop";
    const PENDING_LINE: &str = "- [ ] D15-26 status answer: pending";
    const DONE_LINE: &str = "- [x] D15-26 status answer: done";

    struct Fx {
        _dir: tempfile::TempDir,
        wfs: Workflows,
        forge: Arc<RecordingForge>,
    }

    fn fx(dial: u8) -> Fx {
        let dir = tempfile::tempdir().unwrap();
        crate::tutorial::testing::seed_finished(dir.path()).unwrap();
        let forge = RecordingForge::new();
        forge.seed_pr(
            REPO,
            894,
            &format!("Summary\n\n{PENDING_LINE}\n"),
            &["status: in progress"],
        );
        let mut cfg = WorkflowsConfig::new(
            dir.path().to_path_buf(),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        cfg.ports.forge = forge.clone();
        let wfs = Workflows::open(cfg, null_sink()).unwrap();
        wfs.governance_dial_set(json!({"value": dial}), "local:test")
            .unwrap();
        Fx {
            _dir: dir,
            wfs,
            forge,
        }
    }

    fn live() -> Value {
        json!({
            "source_id": "run-d15-26",
            "read_in_run_id": "",
            "entity_key": "issue:D15-26",
            "kind": "workflow_runs",
            "tier": "live",
            "seq": 2,
            "recorded_at": "2026-12-18T12:00:00Z",
            "state": "done",
            "title": "D15-26",
            "summary": "merged",
            "waiting_on": null,
            "link": "tamma://workflow/run-d15-26"
        })
    }

    fn stale(id: &str, target: Value) -> Value {
        json!({
            "source_id": id,
            "read_in_run_id": "",
            "entity_key": "issue:D15-26",
            "kind": "pull_requests",
            "tier": "doc_or_pr_body",
            "seq": 1,
            "recorded_at": "2026-12-18T10:00:00Z",
            "state": "pending",
            "title": "PR #894",
            "summary": "PR body lists it as pending",
            "waiting_on": null,
            "link": format!("https://github.com/{REPO}/pull/894"),
            "target": target,
        })
    }

    fn pr_body_target() -> Value {
        json!({"kind": "pr_body", "repo": REPO, "number": 894, "line": PENDING_LINE, "opened_by_tamma": true})
    }

    fn label_target() -> Value {
        json!({"kind": "pr_label", "repo": REPO, "number": 894, "label": "status: in progress", "live_label": "status: done"})
    }

    fn run(f: &Fx, sources: Vec<Value>) -> (String, String) {
        let started = f
            .wfs
            .workflow_start(
                json!({
                    "definition_id": DEFINITION_ID,
                    "project_id": "proj-1",
                    "issue_id": format!("status-{}", uuid::Uuid::new_v4()),
                    "input": {"question": "Is D15-26 done?", "external_sources": sources},
                }),
                "user:owner",
            )
            .unwrap();
        let id = started["workflow_id"].as_str().unwrap().to_owned();
        let status = f.wfs.drive(&id).unwrap();
        (id, status)
    }

    fn row(f: &Fx, id: &str) -> WorkflowRow {
        f.wfs.read(|c| load_workflow(c, id)).unwrap()
    }

    /// `STATUS.STALE.*` payloads of this run, oldest first.
    fn events(f: &Fx, id: &str, ty: &str) -> Vec<Value> {
        f.wfs
            .read(|c| {
                let mut stmt =
                    c.prepare("SELECT payload FROM outbox WHERE event_type = ?1 ORDER BY rowid")?;
                let rows = stmt
                    .query_map([ty], |r| r.get::<_, String>(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .unwrap()
            .into_iter()
            .map(|p| serde_json::from_str::<Value>(&p).unwrap())
            .filter(|p| p["workflowId"] == id)
            .collect()
    }

    fn tasks(f: &Fx, id: &str) -> Vec<Value> {
        f.wfs.task_inbox(json!({"workflow_id": id})).unwrap()["tasks"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn answer(f: &Fx, task: &Value, response: &str) {
        f.wfs
            .task_respond(
                json!({
                    "task_id": task["task_id"],
                    "expected_revision": task["revision"],
                    "command_id": format!("cmd-{}-{response}", task["task_id"].as_str().unwrap()),
                    "response": response,
                }),
                "local:test",
            )
            .unwrap();
    }

    fn body(f: &Fx) -> String {
        f.forge.pr(REPO, 894).unwrap().0
    }

    #[test]
    fn an_edit_under_the_dial_runs_at_once_without_asking() {
        let f = fx(100);
        let (id, status) = run(&f, vec![live(), stale("pr-894-body", pr_body_target())]);
        assert_eq!(status, "completed");
        assert_eq!(body(&f), format!("Summary\n\n{DONE_LINE}\n"));
        assert!(tasks(&f, &id).is_empty(), "nobody is asked");
        let updated = events(&f, &id, STALE_UPDATED_EVENT);
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0]["actionId"], "forge.pr.edit");
        assert_eq!(updated[0]["decision"], "auto");
        assert_eq!(updated[0]["decidedBy"], "tamma");
        assert_eq!(updated[0]["level"], 60);
        assert_eq!(updated[0]["changed"], true);
        assert!(events(&f, &id, STALE_FLAGGED_EVENT).is_empty());
        let out = &row(&f, &id).outputs[STAGE_ID];
        assert_eq!(out["updated_count"], 1);
        assert_eq!(out["flagged_count"], 0);
        // The edit went to the forge once, with the run's stable key.
        let edits = f.forge.stale_edits();
        assert_eq!(edits.len(), 1);
        assert!(edits[0]
            .0
            .effect_key
            .starts_with(&format!("{id}:fix-stale:")));
    }

    #[test]
    fn an_edit_above_the_dial_asks_through_the_inbox_and_one_under_it_is_not_held_back() {
        // Dial 58: a label (55) is under it, a description edit (60) above it.
        let f = fx(58);
        let (id, status) = run(
            &f,
            vec![
                live(),
                stale("pr-894-body", pr_body_target()),
                stale("pr-894-label", label_target()),
            ],
        );
        assert_eq!(status, "waiting");
        // The label changed at once; the description waits for the person.
        let (now, labels) = f.forge.pr(REPO, 894).unwrap();
        assert_eq!(labels, vec!["status: done".to_owned()]);
        assert!(now.contains(PENDING_LINE));
        let open = tasks(&f, &id);
        assert_eq!(open.len(), 1, "one inbox card, from the normal action gate");
        assert_eq!(open[0]["kind"], "action");
        assert_eq!(open[0]["action_key"], "forge.pr.edit");
        let first = events(&f, &id, STALE_UPDATED_EVENT);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["actionId"], "forge.pr.label");
        assert_eq!(first[0]["decision"], "auto");

        answer(&f, &open[0], "accept");
        assert_eq!(row(&f, &id).status, "completed");
        assert_eq!(body(&f), format!("Summary\n\n{DONE_LINE}\n"));
        let all = events(&f, &id, STALE_UPDATED_EVENT);
        assert_eq!(all.len(), 2, "each edit is recorded once");
        assert_eq!(all[1]["actionId"], "forge.pr.edit");
        assert_eq!(all[1]["decision"], "asked");
        assert_eq!(row(&f, &id).outputs[STAGE_ID]["updated_count"], 2);
    }

    #[test]
    fn a_declined_edit_is_flagged_and_nothing_is_changed() {
        let f = fx(50);
        let (id, status) = run(&f, vec![live(), stale("pr-894-body", pr_body_target())]);
        assert_eq!(status, "waiting");
        let open = tasks(&f, &id);
        assert_eq!(open.len(), 1);
        answer(&f, &open[0], "reject");
        let done = row(&f, &id);
        assert_eq!(
            done.status, "completed",
            "a declined edit does not stop the run"
        );
        assert!(body(&f).contains(PENDING_LINE));
        assert!(f.forge.stale_edits().is_empty());
        assert!(events(&f, &id, STALE_UPDATED_EVENT).is_empty());
        let flagged = events(&f, &id, STALE_FLAGGED_EVENT);
        assert_eq!(flagged.len(), 1);
        assert_eq!(flagged[0]["reason"], "declined");
        assert_eq!(flagged[0]["decision"], "denied");
        assert_eq!(flagged[0]["actionId"], "forge.pr.edit");
        assert_eq!(done.outputs[STAGE_ID]["flagged_count"], 1);
        assert_eq!(
            done.outputs[STAGE_ID]["follow_ups"][0]["stale_source_id"],
            "pr-894-body"
        );
    }

    #[test]
    fn an_edit_the_policy_denies_is_flagged() {
        let f = fx(100);
        let (id, _) = run(&f, vec![live()]);
        let wf = row(&f, &id);
        let item = StaleSourceFinding {
            entity_key: "issue:D15-26".into(),
            stale_source_id: "pr-894-body".into(),
            stale_link: format!("https://github.com/{REPO}/pull/894"),
            stale_claim: String::new(),
            live_source_id: "run-d15-26".into(),
            live_link: "tamma://workflow/run-d15-26".into(),
            live_state: "done".into(),
            suggested_action: String::new(),
            stale_state: "pending".into(),
            target: None,
        };
        let edit = StaleEdit::PrBody {
            repo: REPO.into(),
            number: 894,
            from: PENDING_LINE.into(),
            to: DONE_LINE.into(),
        };
        // An action the policy does not know is denied by the gate itself.
        let out = f
            .wfs
            .fix_stale_edit(&wf, &item, "fp", "forge.pr.no_such_action", &edit, false)
            .unwrap();
        assert!(matches!(
            out,
            Outcome::Flagged {
                reason: "denied",
                gated: Some(Gated {
                    decision: "denied",
                    ..
                })
            }
        ));
        assert!(f.forge.stale_edits().is_empty());
    }

    #[test]
    fn nothing_stale_changes_nothing() {
        let f = fx(100);
        let (id, status) = run(&f, vec![live()]);
        assert_eq!(status, "completed");
        assert!(f.forge.stale_edits().is_empty());
        assert!(events(&f, &id, STALE_UPDATED_EVENT).is_empty());
        assert!(events(&f, &id, STALE_FLAGGED_EVENT).is_empty());
        assert!(tasks(&f, &id).is_empty());
        let out = &row(&f, &id).outputs[STAGE_ID];
        assert_eq!(out["updated_count"], 0);
        assert_eq!(out["flagged_count"], 0);
    }

    #[test]
    fn edits_are_idempotent() {
        let f = fx(100);
        let sources = vec![
            live(),
            stale("pr-894-body", pr_body_target()),
            stale("pr-894-label", label_target()),
        ];
        let (id, _) = run(&f, sources.clone());
        let after_first = f.forge.pr(REPO, 894).unwrap();
        assert_eq!(f.forge.stale_edits().len(), 2);

        // The step running again in the same run (a restart, an answered card) redoes nothing.
        let wf = row(&f, &id);
        assert!(matches!(
            f.wfs.status_fix_stale(&wf).unwrap(),
            Step::Done { .. }
        ));
        assert_eq!(f.forge.stale_edits().len(), 2);
        assert_eq!(events(&f, &id, STALE_UPDATED_EVENT).len(), 2);

        // A second question that still reads the old text finds the pull request already
        // current: nothing changes.
        let (second, _) = run(&f, sources);
        assert_eq!(f.forge.pr(REPO, 894).unwrap(), after_first);
        let again = events(&f, &second, STALE_UPDATED_EVENT);
        assert_eq!(again.len(), 2);
        assert!(again.iter().all(|e| e["changed"] == false));
        assert_eq!(
            row(&f, &second).outputs[STAGE_ID]["already_current_count"],
            2
        );
        assert_eq!(body(&f).matches("[x]").count(), 1);
    }

    #[test]
    fn docs_other_authors_prs_and_unknown_locations_are_only_flagged() {
        let f = fx(100);
        let not_ours = json!({"kind": "pr_body", "repo": REPO, "number": 894, "line": PENDING_LINE, "opened_by_tamma": false});
        let mut doc = stale(
            "story-doc",
            json!({"kind": "doc", "path": "docs/stories/epic-D15/story-D15-26/D15-26-status-answer-and-right-pane-overview.md"}),
        );
        doc["entity_key"] = json!("issue:D15-26");
        let mut nowhere = stale("old-label", Value::Null);
        nowhere.as_object_mut().unwrap().remove("target");
        let (id, status) = run(
            &f,
            vec![live(), stale("pr-894-body", not_ours), doc, nowhere],
        );
        assert_eq!(status, "completed");
        assert!(f.forge.stale_edits().is_empty());
        assert!(tasks(&f, &id).is_empty());
        let mut reasons: Vec<String> = events(&f, &id, STALE_FLAGGED_EVENT)
            .iter()
            .map(|e| e["reason"].as_str().unwrap().to_owned())
            .collect();
        reasons.sort();
        assert_eq!(
            reasons,
            ["doc_needs_review", "no_safe_edit", "not_tammas_pr"]
        );
    }

    #[test]
    fn the_state_word_is_replaced_as_a_whole_word_only() {
        assert_eq!(
            updated_line("- [ ] D15-26: pending", "pending", "done").as_deref(),
            Some("- [x] D15-26: done")
        );
        assert_eq!(
            updated_line(
                "Status: Awaiting owner approval",
                "awaiting_owner_approval",
                "decided"
            )
            .as_deref(),
            Some("Status: decided")
        );
        // "pending" inside another word is not the state.
        assert_eq!(updated_line("Status: unpending", "pending", "done"), None);
        assert_eq!(updated_line("no state here", "pending", "done"), None);
        assert_eq!(updated_line("two\nlines pending", "pending", "done"), None);
        // A running item's checkbox stays open.
        assert_eq!(
            updated_line("- [ ] D15: pending", "pending", "running").as_deref(),
            Some("- [ ] D15: running")
        );
    }
}
