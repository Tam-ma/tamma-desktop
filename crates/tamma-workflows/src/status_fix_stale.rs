//! Story D15-26 Part A, step 5 of `status-answer`: `fix-stale`.
//!
//! `reconcile` lists every doc, PR description and label that a live source contradicts. This
//! step updates each one it can update safely, at the edit's own action level, and flags the
//! rest.
//!
//! **Not fed in production yet.** Only a stale item that names where it lives
//! ([`StaleTarget`]) can be edited, and today's `gather` sets no target: it reads pull requests
//! from this computer's linked records only, never their descriptions or labels. Until a live
//! reader sets targets, every stale item is flagged (`no_safe_edit`), as before. The edit path
//! below is what that reader will feed.
//!
//! | stale item | what happens | action |
//! |---|---|---|
//! | one line of the description of a PR Tamma opened | the state word in that line is replaced once (a done item's `- [ ]` is ticked) | `forge.pr.edit` |
//! | one line of another author's PR description | flagged (`not_tammas_pr`): the matrix's `pr.author` fact is not `run`, so no action covers it | none |
//! | a PR label, the project's label for the live state known | the stale label is taken off and the live one put on (an existing label only) | `forge.pr.label` |
//! | a PR label, no live label known | flagged (`no_safe_edit`) | none |
//! | a document in the repository | flagged (`doc_needs_review`): changing a tracked file needs a commit and a review, not a bookkeeping edit | none |
//! | anything with no recorded location, or a line with no single safe state word | flagged (`no_safe_edit`) | none |
//!
//! Each edit is classified against the shipped action matrix with its facts (`pr.author`,
//! read from the forge connector's own record of the pull requests it opened), then goes
//! through [`Workflows::action_gate_at_revision`], the same gate every other step uses: under
//! the dial it runs at once; above it the person is asked through the normal inbox card (this
//! step never asks anyone itself); denied (`denied`, by the gate or by the connector's
//! governance) or declined by the person (`declined`), the item is flagged instead. The forge
//! connector checks authorship again at the write.
//!
//! An edit the forge refuses is flagged (`edit_failed`, `label_missing`, `not_tammas_pr`). An
//! edit whose outcome is unknown (`edit_uncertain`) or whose pull request moved between the
//! read and the write (`changed_meanwhile`) is recorded and left open: the next pass of the
//! step checks the pull request again with a new effect key.
//!
//! Edits are idempotent. Each item's outcome is saved in the step's output, so a step that runs
//! again (after an answer, or a restart) never redoes a finished one; the forge call carries a
//! stable effect key; and the forge reads the pull request first, so an edit it already holds
//! changes nothing (`changed: false`).

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tamma_decide::matrix::{classify_call, shipped_matrix, MatchContext, ToolCall};

use crate::engine::{load_workflow, Step, WorkflowRow};
use crate::error::Result;
use crate::events::ev;
use crate::governance::Decision;
use crate::ports::{PortError, StaleEdit, StaleEditRequest};
use crate::status_answer::{
    StaleSourceFinding, StaleTarget, STALE_FLAGGED_EVENT, STALE_UPDATED_EVENT,
};
use crate::Workflows;

/// The prefix of this primitive's effect keys and card ids (stable, whatever the flow names the
/// step).
const KEY_PREFIX: &str = "fix-stale";

/// Longest description line this step reads or writes.
const MAX_LINE: usize = 300;

/// Longest state word this step puts in a line.
const MAX_STATE: usize = 64;

/// The matrix `stage(...)` names of the two edits.
const PR_EDIT_STAGE: &str = "status_fix_stale.pr_edit";
const PR_LABEL_STAGE: &str = "status_fix_stale.pr_label";

/// What `fix-stale` does with one stale item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StaleFix {
    /// Make `edit`, which the matrix must classify as `action_id`.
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
        Some(StaleTarget::PrBody { repo, number, line }) => {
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
            .filter(|l| !l.is_empty() && !l.eq_ignore_ascii_case(label.trim()))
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

/// A state word this step will match or write: letters, digits, spaces, `_` and `-`.
fn plain_state(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty()
        && s.len() <= MAX_STATE
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '-'))
}

/// Byte ranges of `line` that are links: a markdown link target `](…)`, an autolink `<…>`,
/// and any word containing `://`. A state word inside one is never replaced.
fn link_spans(line: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut from = 0;
    while let Some(i) = line[from..].find("](") {
        let start = from + i;
        let end = line[start..]
            .find(')')
            .map_or(line.len(), |j| start + j + 1);
        spans.push((start, end));
        from = end;
    }
    let mut from = 0;
    while let Some(i) = line[from..].find('<') {
        let start = from + i;
        let Some(j) = line[start..].find('>') else {
            break;
        };
        spans.push((start, start + j + 1));
        from = start + j + 1;
    }
    let mut start = 0;
    for (i, c) in line.char_indices().chain([(line.len(), ' ')]) {
        if c.is_whitespace() {
            if line[start..i].contains("://") {
                spans.push((start, i));
            }
            start = i + c.len_utf8();
        }
    }
    spans
}

/// `line` with one occurrence of the stale state word replaced by the live one (`_` in the
/// stale state also read as a space), and a done item's open checkbox ticked.
///
/// The word must stand alone (letters, digits, `_` and `-` bound it, so `pending` is not found
/// in `pending-approval`) and never inside a link. When it is found more than once, the one
/// after the line's last `:` is used if it is the only one there; otherwise nothing is
/// changed. `None` when no single safe occurrence exists, when either state holds anything but
/// letters, digits, spaces, `_` and `-`, or when the line (before or after) is not one line of
/// at most 300 bytes.
pub fn updated_line(line: &str, stale_state: &str, live_state: &str) -> Option<String> {
    if line.trim().is_empty() || line.contains(['\n', '\r']) || line.len() > MAX_LINE {
        return None;
    }
    if !plain_state(stale_state) || !plain_state(live_state) {
        return None;
    }
    let stale = stale_state.trim().to_ascii_lowercase();
    let live = live_state.trim().replace('_', " ");
    let lower = line.to_ascii_lowercase();
    let links = link_spans(line);
    let in_link = |i: usize| links.iter().any(|&(a, b)| i >= a && i < b);
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-');

    let mut hits: Vec<(usize, usize)> = Vec::new();
    for needle in [stale.clone(), stale.replace('_', " ")] {
        let mut from = 0;
        while let Some(off) = lower[from..].find(&needle) {
            let start = from + off;
            let end = start + needle.len();
            if !word(line[..start].chars().next_back())
                && !word(line[end..].chars().next())
                && !in_link(start)
                && !hits.contains(&(start, end))
            {
                hits.push((start, end));
            }
            from = end;
        }
    }
    let chosen = match hits.as_slice() {
        [one] => *one,
        [] => return None,
        _ => {
            let colon = line
                .char_indices()
                .filter(|&(i, c)| c == ':' && !in_link(i))
                .map(|(i, _)| i)
                .next_back()?;
            let after: Vec<_> = hits.iter().filter(|&&(s, _)| s > colon).collect();
            match after.as_slice() {
                [one] => **one,
                _ => return None,
            }
        }
    };
    let mut out = format!("{}{live}{}", &line[..chosen.0], &line[chosen.1..]);
    let done = matches!(
        live_state.trim().to_ascii_lowercase().as_str(),
        "done" | "completed" | "merged" | "decided"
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
    (out != line && out.len() <= MAX_LINE).then_some(out)
}

/// The action the shipped matrix classifies a fix-stale edit as, with its facts. `pr_author`
/// is the `pr.author` fact (`run` when Tamma opened the pull request).
fn matrix_action(stage: &str, pr_author: Option<&str>) -> String {
    let mut ctx = MatchContext::default();
    if let Some(author) = pr_author {
        ctx = ctx.with_fact("pr.author", author);
    }
    classify_call(
        shipped_matrix(),
        &ctx,
        &ToolCall::Stage {
            name: stage.to_owned(),
        },
    )
    .action_id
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
fn base_payload(
    wf: &WorkflowRow,
    item: &StaleSourceFinding,
    stamp: &crate::shared_flows::FlowStamp,
) -> Map<String, Value> {
    let mut p = Map::new();
    p.insert("projectId".into(), json!(wf.project_id));
    p.insert("workflowId".into(), json!(wf.workflow_id));
    // The flow and the full version the run pinned (`status.report` is a shared local flow).
    // A run started before it was one pinned no version: the field is left out, never null.
    p.insert("flowId".into(), json!(stamp.flow_id));
    if let Some(version) = &stamp.flow_version {
        p.insert("flowVersion".into(), json!(version));
    }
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
    /// Not known to be done: the next pass checks the pull request again.
    Retry {
        reason: &'static str,
        gated: Option<Gated>,
    },
    Waiting {
        bookmark_id: String,
    },
}

/// What a forge error means for the item. The error's message can name an account, so only
/// its stable code is read.
fn port_outcome(e: &PortError, gated: Option<Gated>) -> Outcome {
    match e.reason.as_deref() {
        Some("GOVERNANCE.DENIED") => Outcome::Flagged {
            reason: "denied",
            gated: gated.map(|g| Gated {
                decision: "denied",
                ..g
            }),
        },
        Some("FORGE.NOT_OWN_PR") => Outcome::Flagged {
            reason: "not_tammas_pr",
            gated,
        },
        Some("FORGE.LABEL_MISSING") => Outcome::Flagged {
            reason: "label_missing",
            gated,
        },
        Some("FORGE.PR_CHANGED") => Outcome::Retry {
            reason: "changed_meanwhile",
            gated,
        },
        Some("CONNECTOR.UNCERTAIN") => Outcome::Retry {
            reason: "edit_uncertain",
            gated,
        },
        _ if e.outcome_unknown => Outcome::Retry {
            reason: "edit_uncertain",
            gated,
        },
        _ => Outcome::Flagged {
            reason: "edit_failed",
            gated,
        },
    }
}

/// An item whose saved outcome is final for this run.
fn finished(record: Option<&Value>) -> bool {
    record
        .and_then(|v| v["outcome"].as_str())
        .is_some_and(|o| !matches!(o, "waiting" | "uncertain"))
}

impl Workflows {
    pub(crate) fn status_fix_stale(
        &self,
        wf: &WorkflowRow,
        stage_id: &str,
        stamp: &crate::shared_flows::FlowStamp,
    ) -> Result<Step> {
        let stale_items: Vec<StaleSourceFinding> =
            crate::status_answer::output_of(wf, "status.answer")
                .and_then(|v| v.get("stale_items"))
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
        // Outcomes saved by an earlier pass of this step (an answered card, a restart).
        let mut items: Map<String, Value> = wf
            .outputs
            .get(stage_id)
            .and_then(|v| v.get("items"))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();

        let mut waiting_on: Option<String> = None;
        for item in &stale_items {
            let fix = plan_fix(item);
            let fp = fingerprint(item, &fix);
            let earlier = items.get(&fp).cloned();
            if finished(earlier.as_ref()) {
                continue;
            }
            let asked_before = earlier
                .as_ref()
                .is_some_and(|v| v["asked"] == true || v["outcome"] == "waiting");
            // A retry after an unknown outcome needs a new effect key: the connector never
            // re-sends a command whose outcome it does not know.
            let attempt = earlier
                .as_ref()
                .and_then(|v| v["attempt"].as_u64())
                .unwrap_or(0)
                + u64::from(
                    earlier
                        .as_ref()
                        .is_some_and(|v| v["outcome"] == "uncertain"),
                );
            let outcome = match &fix {
                StaleFix::Flag { reason } => Outcome::Flagged {
                    reason,
                    gated: None,
                },
                StaleFix::Edit { action_id, edit } => {
                    self.fix_stale_edit(wf, item, &fp, action_id, edit, asked_before, attempt)?
                }
            };
            let mut record = match &outcome {
                Outcome::Waiting { bookmark_id } => {
                    waiting_on.get_or_insert_with(|| bookmark_id.clone());
                    json!({"outcome": "waiting", "bookmark_id": bookmark_id})
                }
                Outcome::Updated { gated, changed } => json!({
                    "outcome": if *changed { "updated" } else { "already_current" },
                    "action_id": gated.action_id,
                    "decision": gated.decision,
                }),
                Outcome::Flagged { reason, gated } | Outcome::Retry { reason, gated } => {
                    let final_ = matches!(outcome, Outcome::Flagged { .. });
                    let mut v = json!({
                        "outcome": if final_ { "flagged" } else { "uncertain" },
                        "reason": reason,
                    });
                    if let Some(g) = gated {
                        v["action_id"] = json!(g.action_id);
                        v["decision"] = json!(g.decision);
                    }
                    v
                }
            };
            record["entity_key"] = json!(item.entity_key);
            record["attempt"] = json!(attempt);
            record["asked"] = json!(asked_before || matches!(outcome, Outcome::Waiting { .. }));
            items.insert(fp, record);
            // The event and the saved outcome commit together, so a pass that runs again
            // neither records an item twice nor loses one.
            let state = json!({"items": items});
            let now = self.now();
            self.tx(|tx| {
                match &outcome {
                    Outcome::Waiting { .. } => {}
                    Outcome::Updated { gated, changed } => {
                        let mut p = base_payload(wf, item, stamp);
                        gated.insert_into(&mut p);
                        p.insert("changed".into(), json!(changed));
                        ev(STALE_UPDATED_EVENT, Value::Object(p))
                            .tag("projectId", &wf.project_id)
                            .tag("workflowId", &wf.workflow_id)
                            .emit(tx)?;
                    }
                    Outcome::Flagged { reason, gated } | Outcome::Retry { reason, gated } => {
                        let mut p = base_payload(wf, item, stamp);
                        p.insert("reason".into(), json!(reason));
                        p.insert(
                            "final".into(),
                            json!(matches!(outcome, Outcome::Flagged { .. })),
                        );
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
                outputs.insert(stage_id.to_owned(), state.clone());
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
        let (updated, current, flagged, uncertain) = (
            count("updated"),
            count("already_current"),
            count("flagged"),
            count("uncertain"),
        );
        let follow_ups: Vec<&StaleSourceFinding> = stale_items
            .iter()
            .filter(|item| {
                let fp = fingerprint(item, &plan_fix(item));
                items
                    .get(&fp)
                    .is_some_and(|v| matches!(v["outcome"].as_str(), Some("flagged" | "uncertain")))
            })
            .collect();
        Ok(Step::Done {
            capture: Some(json!({
                "owner_role": "orchestrator",
                "bookkeeping": true,
                "updated": updated,
                "flagged": flagged,
                "uncertain": uncertain,
            })),
            document_id: None,
            output: Some(json!({
                "updated_count": updated,
                "already_current_count": current,
                "flagged_count": flagged,
                "uncertain_count": uncertain,
                "follow_ups": follow_ups,
                "items": items,
            })),
        })
    }

    /// Classifies, gates and, when allowed, makes one edit.
    #[allow(clippy::too_many_arguments)]
    fn fix_stale_edit(
        &self,
        wf: &WorkflowRow,
        item: &StaleSourceFinding,
        fp: &str,
        action_id: &'static str,
        edit: &StaleEdit,
        asked_before: bool,
        attempt: u64,
    ) -> Result<Outcome> {
        let req = StaleEditRequest {
            effect_key: match attempt {
                0 => format!("{}:{KEY_PREFIX}:{fp}", wf.workflow_id),
                n => format!("{}:{KEY_PREFIX}:{fp}:{n}", wf.workflow_id),
            },
            project_id: wf.project_id.clone(),
            workflow_id: wf.workflow_id.clone(),
            repo_path: wf.params["repo_path"]
                .as_str()
                .map(std::path::PathBuf::from),
            edit: edit.clone(),
        };
        // The matrix decides which action this is, from its facts: a description edit is
        // `forge.pr.edit` only on a pull request Tamma opened (`pr.author = run`).
        let classified = match edit {
            StaleEdit::PrBody { .. } => match self.cfg.ports.forge.pr_opened_by_tamma(&req) {
                Ok(by_tamma) => {
                    matrix_action(PR_EDIT_STAGE, Some(if by_tamma { "run" } else { "other" }))
                }
                Err(e) => return Ok(port_outcome(&e, None)),
            },
            StaleEdit::PrLabel { .. } => matrix_action(PR_LABEL_STAGE, None),
        };
        if classified != action_id {
            return Ok(Outcome::Flagged {
                reason: match edit {
                    StaleEdit::PrBody { .. } => "not_tammas_pr",
                    StaleEdit::PrLabel { .. } => "no_safe_edit",
                },
                gated: None,
            });
        }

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
        let stage = format!("{KEY_PREFIX}.{fp}");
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
                match self.cfg.ports.forge.edit_stale(&req) {
                    Ok(v) => Ok(Outcome::Updated {
                        gated: gated(decision),
                        changed: v["changed"].as_bool().unwrap_or(true),
                    }),
                    Err(e) => {
                        tracing::warn!(
                            workflow_id = %wf.workflow_id,
                            action_id,
                            code = e.reason.as_deref().unwrap_or("none"),
                            "status-answer: a stale item was not edited"
                        );
                        Ok(port_outcome(&e, Some(gated(decision))))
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
            true,
        );
        // Opened by someone else.
        forge.seed_pr(REPO, 77, &format!("{PENDING_LINE}\n"), &[], false);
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
        json!({"kind": "pr_body", "repo": REPO, "number": 894, "line": PENDING_LINE})
    }

    fn label_target() -> Value {
        json!({"kind": "pr_label", "repo": REPO, "number": 894, "label": "status: in progress", "live_label": "status: done"})
    }

    fn run(f: &Fx, sources: Vec<Value>) -> (String, String) {
        let started = f
            .wfs
            .shared_flow_run(
                json!({
                    "flow_id": DEFINITION_ID,
                    "trigger": "person-request",
                    "wait": false,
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

    /// The step's direct call, with the flow and version this run pinned.
    fn fix_stale(f: &Fx, wf: &WorkflowRow) -> Result<Step> {
        let stamp = crate::shared_flows::FlowStamp {
            flow_id: wf.definition_id.clone(),
            flow_version: wf.params["input"]["flow_version"]
                .as_str()
                .map(str::to_owned),
            workflow_id: wf.workflow_id.clone(),
            trigger: wf.params["input"]["trigger"].as_str().map(str::to_owned),
        };
        f.wfs.status_fix_stale(wf, "fix-stale", &stamp)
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
        // The run pinned the shipped version, and the event carries it in full.
        assert_eq!(updated[0]["flowId"], DEFINITION_ID);
        assert_eq!(updated[0]["flowVersion"], "1.0.0");
        assert_eq!(updated[0]["level"], 60);
        assert_eq!(updated[0]["changed"], true);
        assert!(events(&f, &id, STALE_FLAGGED_EVENT).is_empty());
        let out = &row(&f, &id).outputs["fix-stale"];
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
        assert_eq!(row(&f, &id).outputs["fix-stale"]["updated_count"], 2);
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
        assert_eq!(done.outputs["fix-stale"]["flagged_count"], 1);
        assert_eq!(
            done.outputs["fix-stale"]["follow_ups"][0]["stale_source_id"],
            "pr-894-body"
        );
    }

    fn finding(target: Option<StaleTarget>) -> StaleSourceFinding {
        StaleSourceFinding {
            entity_key: "issue:D15-26".into(),
            stale_source_id: "pr-894-body".into(),
            stale_link: format!("https://github.com/{REPO}/pull/894"),
            stale_claim: String::new(),
            live_source_id: "run-d15-26".into(),
            live_link: "tamma://workflow/run-d15-26".into(),
            live_state: "done".into(),
            suggested_action: String::new(),
            stale_state: "pending".into(),
            target,
        }
    }

    fn denied() -> PortError {
        PortError {
            reason: Some("GOVERNANCE.DENIED".into()),
            ..PortError::fatal("`forge.pr.edit` is disabled by the autonomy policy")
        }
    }

    #[test]
    fn edits_the_policy_denies_are_flagged() {
        // The workflow policy never denies a known matrix action (every one can be asked
        // about); the denial that reaches these edits is the forge connector's governance,
        // which refuses with GOVERNANCE.DENIED. Both real actions fall back to a flag.
        let f = fx(100);
        f.forge.fail_next_stale_edit(denied());
        f.forge.fail_next_stale_edit(denied());
        let (id, status) = run(
            &f,
            vec![
                live(),
                stale("pr-894-body", pr_body_target()),
                stale("pr-894-label", label_target()),
            ],
        );
        assert_eq!(status, "completed");
        let pr = f.forge.pr(REPO, 894).unwrap();
        assert!(pr.0.contains(PENDING_LINE));
        assert_eq!(pr.1, ["status: in progress"]);
        let mut flagged: Vec<(String, String, String)> = events(&f, &id, STALE_FLAGGED_EVENT)
            .iter()
            .map(|e| {
                (
                    e["actionId"].as_str().unwrap().to_owned(),
                    e["reason"].as_str().unwrap().to_owned(),
                    e["decision"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        flagged.sort();
        assert_eq!(
            flagged,
            [
                ("forge.pr.edit".into(), "denied".into(), "denied".into()),
                ("forge.pr.label".into(), "denied".into(), "denied".into()),
            ]
        );
        assert!(events(&f, &id, STALE_UPDATED_EVENT).is_empty());
    }

    #[test]
    fn an_edit_the_matrix_classifies_as_another_action_is_flagged() {
        // The matrix, with the edit's facts, decides the action; an edit it does not classify
        // as the planned action is flagged before any gate or write.
        let f = fx(100);
        let (id, _) = run(&f, vec![live()]);
        let wf = row(&f, &id);
        let edit = StaleEdit::PrLabel {
            repo: REPO.into(),
            number: 894,
            remove: "status: in progress".into(),
            add: Some("status: done".into()),
        };
        let out = f
            .wfs
            .fix_stale_edit(&wf, &finding(None), "fp", "forge.pr.label", &edit, false, 0)
            .unwrap();
        assert!(
            matches!(out, Outcome::Updated { .. }),
            "the real action runs"
        );
        let out = f
            .wfs
            .fix_stale_edit(
                &wf,
                &finding(None),
                "fp2",
                "forge.pr.no_such_action",
                &edit,
                false,
                0,
            )
            .unwrap();
        // The matrix classifies the edit as `forge.pr.label`, not the asked id: flagged
        // before any gate or write.
        assert!(matches!(
            out,
            Outcome::Flagged {
                reason: "no_safe_edit",
                gated: None
            }
        ));
        assert_eq!(f.forge.stale_edits().len(), 1);
    }

    #[test]
    fn another_authors_pull_request_is_flagged_without_asking_or_writing() {
        // Dial 0: an edit would ask. Another author's description is never asked about.
        let f = fx(0);
        let target = json!({"kind": "pr_body", "repo": REPO, "number": 77, "line": PENDING_LINE});
        let (id, status) = run(&f, vec![live(), stale("pr-77-body", target)]);
        assert_eq!(status, "completed");
        assert!(tasks(&f, &id).is_empty());
        assert!(f.forge.stale_edits().is_empty());
        assert_eq!(f.forge.pr(REPO, 77).unwrap().0, format!("{PENDING_LINE}\n"));
        let flagged = events(&f, &id, STALE_FLAGGED_EVENT);
        assert_eq!(flagged.len(), 1);
        assert_eq!(flagged[0]["reason"], "not_tammas_pr");
        // And the matrix agrees: with `pr.author = other` no rule makes it `forge.pr.edit`.
        assert_eq!(matrix_action(PR_EDIT_STAGE, Some("run")), "forge.pr.edit");
        assert_ne!(matrix_action(PR_EDIT_STAGE, Some("other")), "forge.pr.edit");
        assert_eq!(matrix_action(PR_LABEL_STAGE, None), "forge.pr.label");
    }

    #[test]
    fn an_unknown_outcome_is_checked_again_on_the_next_pass() {
        let f = fx(100);
        f.forge.fail_next_stale_edit(PortError {
            reason: Some("CONNECTOR.UNCERTAIN".into()),
            outcome_unknown: true,
            ..PortError::fatal("unknown")
        });
        let (id, status) = run(&f, vec![live(), stale("pr-894-body", pr_body_target())]);
        assert_eq!(status, "completed");
        let first = events(&f, &id, STALE_FLAGGED_EVENT);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["reason"], "edit_uncertain");
        assert_eq!(first[0]["final"], false);
        let out = &row(&f, &id).outputs["fix-stale"];
        assert_eq!(out["uncertain_count"], 1);
        assert_eq!(out["flagged_count"], 0);
        assert!(body(&f).contains(PENDING_LINE));

        // The next pass checks again, with a new effect key, and makes the edit.
        let wf = row(&f, &id);
        assert!(matches!(fix_stale(&f, &wf).unwrap(), Step::Done { .. }));
        assert_eq!(body(&f), format!("Summary\n\n{DONE_LINE}\n"));
        let edits = f.forge.stale_edits();
        assert_eq!(edits.len(), 1);
        assert!(edits[0].0.effect_key.ends_with(":1"));
        assert_eq!(events(&f, &id, STALE_UPDATED_EVENT).len(), 1);
    }

    #[test]
    fn a_label_swap_refused_again_on_the_retry_is_flagged_for_good_after_two_passes() {
        let f = fx(100);
        let labels = || f.forge.pr(REPO, 894).unwrap().1;
        let before = labels();
        // Pass 1: the connector added the live label, then its removal of the stale one was
        // refused (half done). Pass 2: refused again, now a plain refusal.
        f.forge.fail_next_stale_edit(PortError {
            reason: Some("CONNECTOR.UNCERTAIN".into()),
            ..PortError::fatal("half done")
        });
        f.forge.fail_next_stale_edit(PortError {
            reason: Some("CONNECTOR.REMOTE_ERROR".into()),
            ..PortError::fatal("refused")
        });
        let (id, status) = run(&f, vec![live(), stale("pr-894-label", label_target())]);
        assert_eq!(status, "completed");
        let first = events(&f, &id, STALE_FLAGGED_EVENT);
        assert_eq!(first.len(), 1);
        assert_eq!(
            (&first[0]["reason"], &first[0]["final"]),
            (&json!("edit_uncertain"), &json!(false))
        );

        let wf = row(&f, &id);
        assert!(matches!(fix_stale(&f, &wf).unwrap(), Step::Done { .. }));
        let flagged = events(&f, &id, STALE_FLAGGED_EVENT);
        assert_eq!(flagged.len(), 2);
        assert_eq!(
            (&flagged[1]["reason"], &flagged[1]["final"]),
            (&json!("edit_failed"), &json!(true))
        );

        // No third pass: the forge would now accept the edit, and it is never asked.
        let wf = row(&f, &id);
        assert!(matches!(fix_stale(&f, &wf).unwrap(), Step::Done { .. }));
        assert!(f.forge.stale_edits().is_empty());
        assert_eq!(labels(), before);
        assert_eq!(events(&f, &id, STALE_FLAGGED_EVENT).len(), 2);
        assert!(events(&f, &id, STALE_UPDATED_EVENT).is_empty());
        let items = row(&f, &id).outputs["fix-stale"]["items"].clone();
        let items = items.as_object().unwrap();
        assert_eq!(items.len(), 1);
        let item = items.values().next().unwrap();
        assert_eq!(
            (&item["outcome"], &item["reason"], &item["attempt"]),
            (&json!("flagged"), &json!("edit_failed"), &json!(1))
        );
    }

    #[test]
    fn forge_refusals_map_to_closed_reasons() {
        let refusal = |code: &str| PortError {
            reason: Some(code.into()),
            ..PortError::fatal("refused")
        };
        let reason = |o: Outcome| match o {
            Outcome::Flagged { reason, .. } => ("flagged", reason),
            Outcome::Retry { reason, .. } => ("retry", reason),
            _ => ("other", ""),
        };
        assert_eq!(
            reason(port_outcome(&refusal("FORGE.LABEL_MISSING"), None)),
            ("flagged", "label_missing")
        );
        assert_eq!(
            reason(port_outcome(&refusal("FORGE.NOT_OWN_PR"), None)),
            ("flagged", "not_tammas_pr")
        );
        assert_eq!(
            reason(port_outcome(&refusal("FORGE.PR_CHANGED"), None)),
            ("retry", "changed_meanwhile")
        );
        assert_eq!(
            reason(port_outcome(&refusal("CONNECTOR.REMOTE_ERROR"), None)),
            ("flagged", "edit_failed")
        );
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
        let out = &row(&f, &id).outputs["fix-stale"];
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
        assert!(matches!(fix_stale(&f, &wf).unwrap(), Step::Done { .. }));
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
            row(&f, &second).outputs["fix-stale"]["already_current_count"],
            2
        );
        assert_eq!(body(&f).matches("[x]").count(), 1);
    }

    #[test]
    fn docs_other_authors_prs_and_unknown_locations_are_only_flagged() {
        let f = fx(100);
        let not_ours = json!({"kind": "pr_body", "repo": REPO, "number": 77, "line": PENDING_LINE});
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
    fn the_state_word_is_replaced_once_as_a_whole_word_outside_links() {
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
        // Not inside another word, and `-` binds a word.
        assert_eq!(updated_line("Status: unpending", "pending", "done"), None);
        assert_eq!(
            updated_line("Status: pending-approval", "pending", "done"),
            None
        );
        assert_eq!(updated_line("no state here", "pending", "done"), None);
        assert_eq!(updated_line("two\nlines pending", "pending", "done"), None);
        // Never inside a link.
        assert_eq!(
            updated_line(
                "- [ ] [pending](https://x.dev/pending): pending",
                "pending",
                "done"
            )
            .as_deref(),
            Some("- [x] [pending](https://x.dev/pending): done"),
        );
        assert_eq!(
            updated_line("See https://x.dev/pending for it", "pending", "done"),
            None
        );
        // Twice: only the single one after the last `:` is replaced; else nothing.
        assert_eq!(
            updated_line("pending work for D15: pending", "pending", "done").as_deref(),
            Some("pending work for D15: done")
        );
        assert_eq!(updated_line("pending and pending", "pending", "done"), None);
        // A running item's checkbox stays open; so does a closed (unmerged) one.
        assert_eq!(
            updated_line("- [ ] D15: pending", "pending", "running").as_deref(),
            Some("- [ ] D15: running")
        );
        assert_eq!(
            updated_line("- [ ] D15: pending", "pending", "closed").as_deref(),
            Some("- [ ] D15: closed")
        );
        // Only plain states; and the new line stays short.
        assert_eq!(updated_line("D15: pending", "pending", "done](x)"), None);
        assert_eq!(updated_line("D15: pending", "pend.ing", "done"), None);
        assert_eq!(
            updated_line("D15: pending", "pending", &"d".repeat(65)),
            None
        );
        let long = format!("{}: pending", "x".repeat(290));
        assert_eq!(updated_line(&long, "pending", &"d".repeat(60)), None);
    }
}
