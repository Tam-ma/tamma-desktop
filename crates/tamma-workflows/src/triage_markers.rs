//! Local ownership and stale-marker cleanup for Desktop's `tamma:triaging` marker.
//!
//! The Brain cell keeps `desktop-triage` runs for 48h under its retention policy. If a run
//! expires or is purged before its `triage.unmark` step executes, Desktop removes **only**
//! the `tamma:triaging` marker that Desktop itself set — leaving human-added labels (and any
//! `tamma:triaging` label Desktop did not set) untouched.
//!
//! Post-cleanup behavior follows Tam-ma/tamma PR #608:
//! - On **resume**, a missing/expired cell run halts (`run_expired`) after removing the marker,
//!   rather than silently resuming dead state. If marker removal fails, the run escalates with
//!   `marker_not_removed` and keeps the ownership row for retry.
//! - On **nudge**, removing the stale marker clears `tamma:triaging` (`SkipTriage` / `is_busy`)
//!   so the project's next watcher pass sees the issue as untriaged again without starting work.

use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use serde_json::json;

use crate::error::Result;
use crate::events::ev;
use crate::issues::{IssueChange, IssueContext, IssueRef, Tracker, TRIAGING_LABEL};
use crate::service::{stable_id, CellRunPresence, Workflows};

/// One `tamma:triaging` marker that Desktop itself set for a `desktop-triage` cell run.
///
/// Metadata only: stores the run ID, project ID, issue reference and tracker — never issue
/// titles, bodies, comments or file paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TriageMarker {
    pub run_id: String,
    pub project_id: String,
    pub issue: String,
    pub tracker: Tracker,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Which Desktop path triggered stale-marker reconciliation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TriageReconcileTrigger {
    Resume,
    Nudge,
}

impl TriageReconcileTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            TriageReconcileTrigger::Resume => "resume",
            TriageReconcileTrigger::Nudge => "nudge",
        }
    }
}

/// What the triage decision (Tam-ma/tamma PR #608) says to do after removing a stale marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MissingRunAction {
    /// On resume: the expired cell run halts (`run_expired`) after unmarking.
    HaltExpired,
    /// On nudge: removing `tamma:triaging` returns the issue to untriaged for the next pass.
    RequeueUntriaged,
}

impl MissingRunAction {
    pub fn as_str(self) -> &'static str {
        match self {
            MissingRunAction::HaltExpired => "halt_expired",
            MissingRunAction::RequeueUntriaged => "requeue_untriaged",
        }
    }
}

/// Outcome of checking one `desktop-triage` run's local `tamma:triaging` marker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum TriageReconcileOutcome {
    /// Desktop did not set a marker for this run; no tracker mutation was made.
    NotOwned,
    /// The cell still has this run; the marker was kept.
    Kept { run_id: String },
    /// Cell presence could not be determined (offline/transient error); marker kept.
    SkippedUnknown { run_id: String },
    /// The cell reported the run is gone; Desktop removed its own `tamma:triaging` marker.
    Removed {
        run_id: String,
        issue: String,
        action: MissingRunAction,
    },
    /// The cell reported the run is gone, but removing the marker failed (kept for retry).
    RemovalFailed {
        run_id: String,
        issue: String,
        error: String,
    },
}

fn parse_tracker(raw: &str) -> Tracker {
    match raw {
        "linear" => Tracker::Linear,
        "local" => Tracker::Local,
        _ => Tracker::Github,
    }
}

fn row_to_marker(r: &rusqlite::Row<'_>) -> rusqlite::Result<TriageMarker> {
    let tracker: String = r.get(3)?;
    Ok(TriageMarker {
        run_id: r.get(0)?,
        project_id: r.get(1)?,
        issue: r.get(2)?,
        tracker: parse_tracker(&tracker),
        workflow_id: r.get(4)?,
        created_at: r.get(5)?,
        updated_at: r.get(6)?,
    })
}

const SELECT_MARKER: &str =
    "SELECT run_id, project_id, issue, tracker, workflow_id, created_at, updated_at
     FROM triage_markers";

impl Workflows {
    /// Sets Desktop's `tamma:triaging` marker on `issue` and records local ownership under
    /// `run_id` only when this call actually adds the marker.
    ///
    /// If `run_id` already owns a row, returns that existing row idempotently. If the issue
    /// already carries `tamma:triaging` (e.g. set manually by a person or another runner), does
    /// not claim ownership and returns `Ok(None)` so cleanup will never remove someone else's
    /// marker.
    pub fn triage_marker_set(
        &self,
        project_id: &str,
        issue: &IssueRef,
        run_id: &str,
        workflow_id: Option<&str>,
    ) -> Result<Option<TriageMarker>> {
        stable_id("project_id", project_id)?;
        stable_id("run_id", run_id)?;
        if let Some(wf_id) = workflow_id {
            stable_id("workflow_id", wf_id)?;
        }
        if let Some(existing) = self.triage_marker_for_run(run_id)? {
            return Ok(Some(existing));
        }
        let ctx = IssueContext {
            project_id: project_id.to_owned(),
            repo_path: self.known_project_folder(project_id)?,
            tracked_repos: Vec::new(),
        };
        let sources = self.issue_sources();
        let resolved = sources.resolve(&ctx, issue);
        let current = sources
            .read(&ctx, &resolved)
            .map_err(|e| crate::error::WorkflowError::invalid(e.message))?;
        let already_marked = current.triaging
            || current
                .labels
                .iter()
                .any(|l| l.eq_ignore_ascii_case(TRIAGING_LABEL));
        if already_marked {
            return Ok(None);
        }
        let change = IssueChange {
            triaging: Some(true),
            ..IssueChange::default()
        };
        sources
            .update(
                &ctx,
                &resolved,
                &change,
                &format!("triage-mark:{run_id}"),
                true,
            )
            .map_err(|e| crate::error::WorkflowError::invalid(e.message))?;

        let stored_issue = resolved.to_arg();
        let tracker = resolved.tracker.as_str();
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "INSERT INTO triage_markers (run_id, project_id, issue, tracker, workflow_id, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
                 ON CONFLICT(run_id) DO UPDATE SET
                     project_id = excluded.project_id,
                     issue = excluded.issue,
                     tracker = excluded.tracker,
                     workflow_id = COALESCE(excluded.workflow_id, triage_markers.workflow_id),
                     updated_at = excluded.updated_at",
                params![run_id, project_id, stored_issue, tracker, workflow_id, now],
            )?;
            let marker = tx.query_row(
                &format!("{SELECT_MARKER} WHERE run_id = ?1"),
                [run_id],
                row_to_marker,
            )?;
            Ok(Some(marker))
        })
    }

    /// Removes Desktop's own `tamma:triaging` marker for `run_id` and deletes its ownership row.
    ///
    /// Returns `Ok(false)` without touching the tracker if Desktop did not record a marker for
    /// `run_id`.
    pub fn triage_marker_clear(&self, run_id: &str) -> Result<bool> {
        let Some(marker) = self.triage_marker_for_run(run_id)? else {
            return Ok(false);
        };
        let issue = IssueRef::stored(marker.tracker, &marker.issue)?;
        let ctx = IssueContext {
            project_id: marker.project_id.clone(),
            repo_path: self.known_project_folder(&marker.project_id)?,
            tracked_repos: Vec::new(),
        };
        let change = IssueChange {
            triaging: Some(false),
            ..IssueChange::default()
        };
        self.issue_sources()
            .update(
                &ctx,
                &issue,
                &change,
                &format!("triage-unmark:{run_id}"),
                true,
            )
            .map_err(|e| crate::error::WorkflowError::invalid(e.message))?;
        self.tx(|tx| {
            tx.execute("DELETE FROM triage_markers WHERE run_id = ?1", [run_id])?;
            Ok(())
        })?;
        Ok(true)
    }

    /// Looks up the locally owned `tamma:triaging` marker for one Brain cell run.
    pub fn triage_marker_for_run(&self, run_id: &str) -> Result<Option<TriageMarker>> {
        self.read(|c| {
            Ok(c.query_row(
                &format!("{SELECT_MARKER} WHERE run_id = ?1"),
                [run_id],
                row_to_marker,
            )
            .optional()?)
        })
    }

    /// Looks up the locally owned `tamma:triaging` marker linked to a workflow run.
    pub fn triage_marker_for_workflow(&self, workflow_id: &str) -> Result<Option<TriageMarker>> {
        self.read(|c| {
            Ok(c.query_row(
                &format!("{SELECT_MARKER} WHERE workflow_id = ?1"),
                [workflow_id],
                row_to_marker,
            )
            .optional()?)
        })
    }

    /// Lists every `tamma:triaging` marker owned by Desktop in `project_id`.
    pub fn triage_markers_for_project(&self, project_id: &str) -> Result<Vec<TriageMarker>> {
        stable_id("project_id", project_id)?;
        self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "{SELECT_MARKER} WHERE project_id = ?1 ORDER BY created_at, run_id"
            ))?;
            let rows = stmt
                .query_map([project_id], row_to_marker)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// Reconciles one `desktop-triage` marker on resume or nudge.
    ///
    /// If the cell reports the run is missing (`CellRunPresence::Missing`), removes **only**
    /// Desktop's `tamma:triaging` marker (never touching labels a person added) and returns the
    /// PR #608 follow-up action for `trigger`. If the run still exists or presence is unknown,
    /// the marker is kept untouched.
    pub fn reconcile_triage_marker(
        &self,
        run_id: &str,
        trigger: TriageReconcileTrigger,
    ) -> Result<TriageReconcileOutcome> {
        let Some(marker) = self.triage_marker_for_run(run_id)? else {
            return Ok(TriageReconcileOutcome::NotOwned);
        };
        let presence = match self.cloud.get() {
            Some(cloud) => match cloud.cell_run_presence(run_id) {
                Ok(p) => p,
                Err(_) => CellRunPresence::Unknown,
            },
            None => CellRunPresence::Unknown,
        };
        match presence {
            CellRunPresence::Exists => {
                return Ok(TriageReconcileOutcome::Kept {
                    run_id: marker.run_id,
                });
            }
            CellRunPresence::Unknown => {
                return Ok(TriageReconcileOutcome::SkippedUnknown {
                    run_id: marker.run_id,
                });
            }
            CellRunPresence::Missing => {}
        }

        let issue_ref = IssueRef::stored(marker.tracker, &marker.issue)?;
        let ctx = IssueContext {
            project_id: marker.project_id.clone(),
            repo_path: self.known_project_folder(&marker.project_id)?,
            tracked_repos: Vec::new(),
        };
        // Remove ONLY `tamma:triaging`; leave every label a person added untouched.
        let change = IssueChange {
            triaging: Some(false),
            ..IssueChange::default()
        };
        if let Err(err) = self.issue_sources().update(
            &ctx,
            &issue_ref,
            &change,
            &format!("triage-unmark:{}", marker.run_id),
            true,
        ) {
            return Ok(TriageReconcileOutcome::RemovalFailed {
                run_id: marker.run_id,
                issue: marker.issue,
                error: tamma_core::redact::sanitize(&err.message, 200),
            });
        }

        let action = match trigger {
            TriageReconcileTrigger::Resume => MissingRunAction::HaltExpired,
            TriageReconcileTrigger::Nudge => MissingRunAction::RequeueUntriaged,
        };
        self.tx(|tx| {
            tx.execute(
                "DELETE FROM triage_markers WHERE run_id = ?1",
                [&marker.run_id],
            )?;
            ev(
                "TRIAGE.MARKER.CLEANED",
                json!({
                    "projectId": marker.project_id,
                    "runId": marker.run_id,
                    "tracker": marker.tracker.as_str(),
                    "trigger": trigger.as_str(),
                    "action": action.as_str(),
                    "reason": "run_expired",
                }),
            )
            .tag("projectId", &marker.project_id)
            .emit(tx)?;
            Ok(())
        })?;

        Ok(TriageReconcileOutcome::Removed {
            run_id: marker.run_id,
            issue: marker.issue,
            action,
        })
    }

    /// Reconciles every Desktop-owned `tamma:triaging` marker in `project_id`.
    pub fn reconcile_project_triage_markers(
        &self,
        project_id: &str,
        trigger: TriageReconcileTrigger,
    ) -> Result<Vec<TriageReconcileOutcome>> {
        let markers = self.triage_markers_for_project(project_id)?;
        let mut outcomes = Vec::with_capacity(markers.len());
        for marker in markers {
            outcomes.push(self.reconcile_triage_marker(&marker.run_id, trigger)?);
        }
        Ok(outcomes)
    }
}
