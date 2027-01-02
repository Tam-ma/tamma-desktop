//! Guarantee 7 (`before-an-ai-starts`): mandatory pre-start look before EVERY AI start —
//! including the Orchestrator — and durable write of the start record BEFORE anything is sent.
//!
//! Rules enforced here:
//! - Checked for BOTH step AIs and the Orchestrator (`is_orchestrator: true`). When anything is
//!   missing for the Orchestrator, its `handover` is taken and it is never started.
//! - A program with an unseen way out of the computer (cannot enforce tools, or non-web step where
//!   built-in web tools cannot be switched off, or unseen shell) is refused and nobody can allow it.
//! - Unseen local reads require the person's explicit yes for `(project_id, program, version)`.
//! - A yes after a person's no to an AI start counts for ONE start only and is consumed inside the
//!   same transaction that writes the start record.
//! - The card before a start ALWAYS includes `"End the run"` (and offers another AI when the brief
//!   is too long for the selected AI).

use rusqlite::{params, Connection, TransactionBehavior};

use crate::error::Result;

use super::one_move::{self, global_run_locks, BegunState};
use super::refusals;

/// Ensures `blocks_v1_ai_starts` and `blocks_v1_local_read_grants` tables exist.
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS blocks_v1_ai_starts (
            start_id TEXT PRIMARY KEY,
            run_id TEXT NOT NULL,
            step_id TEXT NOT NULL,
            is_orchestrator INTEGER NOT NULL DEFAULT 0,
            program TEXT NOT NULL,
            program_version TEXT NOT NULL,
            account_id TEXT NOT NULL,
            work_kind TEXT NOT NULL,
            started_at TEXT NOT NULL,
            finished_at TEXT,
            process_pid INTEGER,
            process_start_time INTEGER
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_local_read_grants (
            project_id TEXT NOT NULL,
            program TEXT NOT NULL,
            program_version TEXT NOT NULL,
            granted_at TEXT NOT NULL,
            PRIMARY KEY (project_id, program, program_version)
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_program_trials (
            program TEXT NOT NULL,
            program_version TEXT NOT NULL,
            tried_ok INTEGER NOT NULL DEFAULT 0,
            tried_at TEXT NOT NULL,
            PRIMARY KEY (program, program_version)
        );",
    )?;
    // Idempotent migration for existing databases created before process tracking columns.
    let mut existing_cols = std::collections::HashSet::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(blocks_v1_ai_starts)")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for col in rows {
            existing_cols.insert(col?);
        }
    }
    if !existing_cols.contains("process_pid") {
        let _ = conn.execute(
            "ALTER TABLE blocks_v1_ai_starts ADD COLUMN process_pid INTEGER",
            [],
        );
    }
    if !existing_cols.contains("process_start_time") {
        let _ = conn.execute(
            "ALTER TABLE blocks_v1_ai_starts ADD COLUMN process_start_time INTEGER",
            [],
        );
    }
    Ok(())
}

/// Verified capabilities of the AI program version selected for a step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramVerification {
    pub program: String,
    pub version: String,
    /// Whether this exact `(program, version)` was tried (with nothing of the project).
    pub version_tried: bool,
    /// Whether Tamma can keep this program to the step's `allowed_tools`.
    pub enforces_tools: bool,
    /// Whether this program disables built-in web tools on non-web steps.
    pub disables_builtin_web_tools: bool,
    /// True if the program has a shell or network channel Tamma cannot see or switch off.
    pub has_unseen_egress: bool,
    /// True if the program can read local files without Tamma seeing each read.
    pub has_unseen_local_reads: bool,
}

/// Inputs inspected under the per-run lock right before an AI (or the Orchestrator) starts.
#[derive(Debug, Clone)]
pub struct PreStartInput {
    pub run_id: String,
    pub project_id: String,
    pub step_id: String,
    pub work_kind: String,
    pub is_orchestrator: bool,
    pub step_allows_web: bool,
    pub account_id: Option<String>,
    pub permission_revoked: bool,
    pub over_spending_limit: bool,
    pub message_waiting: bool,
    pub brief_too_long_for_ai: bool,
    pub has_other_ai_with_larger_window: bool,
    pub program: Option<ProgramVerification>,
}

/// Buttons that may appear on the card before an AI start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartCardButton {
    AllowOnce,
    AllowLocalReadsForProject,
    ChooseAnotherAi,
    TryAgain,
    EndTheRun,
}

/// Card shown when a step's AI cannot start automatically. Always includes `EndTheRun`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartCard {
    pub reason: String,
    pub buttons: Vec<StartCardButton>,
    /// True when no button may override this refusal (e.g. unseen way out of the computer).
    pub cannot_be_allowed: bool,
    /// Optional project scope for `"Always in this project"` local-read grants (W1a/W9).
    pub project_id: Option<String>,
    /// Optional AI program name for `"Always in this project"` local-read grants.
    pub program: Option<String>,
    /// Optional AI program binary version for `"Always in this project"` local-read grants.
    pub program_version: Option<String>,
    /// Optional AI account ID named by `"Choose another AI"` (BB13).
    pub account_id: Option<String>,
    /// Optional AI model named by `"Choose another AI"` (BB13).
    pub model: Option<String>,
}

impl StartCard {
    pub fn simple(reason: String, buttons: Vec<StartCardButton>, cannot_be_allowed: bool) -> Self {
        Self {
            reason,
            buttons,
            cannot_be_allowed,
            project_id: None,
            program: None,
            program_version: None,
            account_id: None,
            model: None,
        }
    }
}

/// Result of [`check_and_record_ai_start`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreStartDecision {
    /// Start record was written to `blocks_v1_ai_starts` and `BegunState::AiStartWritten` was
    /// persisted BEFORE anything is sent to the AI.
    StartRecorded { start_id: String },
    /// The Orchestrator was blocked by the pre-start look: take its `handover` and never start it.
    UseOrchestratorHandover { reason: String },
    /// Show the start card to the person (always includes `"End the run"`).
    ShowStartCard(StartCard),
    /// Show the `"Who may check"` card to the person when only the author's model is connected
    /// (AA3 / CONTRACT "Who may check": never chosen by a level or Orchestrator).
    ShowWhoChecksCard {
        reason: String,
        is_check_step: bool,
        project_id: Option<String>,
        subject_version_key: String,
    },
    /// The person chose `"I check it myself"` on a `"who_checks"` card: present the check stage's
    /// own options as a person question card so the person decides directly (AA3).
    PersonChecks { stage_id: String },
    /// A message or stop arrived in the last look: handle it before starting any AI.
    DeferredToEvent { reason: &'static str },
}

/// Records the person's explicit yes for unseen local reads on `(project_id, program, version)`.
/// Refuses empty/unknown project or version values so a grant can never apply to a fallback key.
pub fn grant_local_reads(
    conn: &Connection,
    project_id: &str,
    program: &str,
    program_version: &str,
    now: &str,
) -> Result<()> {
    let proj = project_id.trim();
    let prog = program.trim();
    let ver = program_version.trim();
    if proj.is_empty() || prog.is_empty() || ver.is_empty() || ver == "unknown" {
        return Ok(());
    }
    conn.execute(
        "INSERT OR REPLACE INTO blocks_v1_local_read_grants (
            project_id, program, program_version, granted_at
        ) VALUES (?1, ?2, ?3, ?4)",
        params![proj, prog, ver, now],
    )?;
    Ok(())
}

/// Returns whether `(project_id, program, version)` already has the person's yes for unseen local reads.
pub fn has_local_read_grant(
    conn: &Connection,
    project_id: &str,
    program: &str,
    program_version: &str,
) -> Result<bool> {
    let proj = project_id.trim();
    let prog = program.trim();
    let ver = program_version.trim();
    if proj.is_empty() || prog.is_empty() || ver.is_empty() || ver == "unknown" {
        return Ok(false);
    }
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM blocks_v1_local_read_grants
         WHERE project_id = ?1 AND program = ?2 AND program_version = ?3",
        params![proj, prog, ver],
        |r| r.get(0),
    )?;
    Ok(count > 0)
}

/// Records the outcome of a contract trial for `(program, program_version)` (W9, Y5).
/// `tried_ok = true` records `1` (exact proven version); use [`record_real_program_trial`]
/// to record `2` (passed live short contract trial, CONTRACT 114-115).
pub fn record_program_trial(
    conn: &Connection,
    program: &str,
    program_version: &str,
    tried_ok: bool,
    now: &str,
) -> Result<()> {
    record_program_trial_code(conn, program, program_version, i64::from(tried_ok), now)
}

/// Records the outcome of a real short contract trial (CONTRACT 114-115, Y5): `2` when the
/// trial passed (tools off, empty folder untouched, clean turn) or `0` when it failed.
pub fn record_real_program_trial(
    conn: &Connection,
    program: &str,
    program_version: &str,
    passed: bool,
    now: &str,
) -> Result<()> {
    record_program_trial_code(
        conn,
        program,
        program_version,
        if passed { 2 } else { 0 },
        now,
    )
}

fn record_program_trial_code(
    conn: &Connection,
    program: &str,
    program_version: &str,
    code: i64,
    now: &str,
) -> Result<()> {
    let prog = program.trim();
    let ver = program_version.trim();
    if prog.is_empty() || ver.is_empty() || ver == "unknown" {
        return Ok(());
    }
    conn.execute(
        "INSERT OR REPLACE INTO blocks_v1_program_trials (
            program, program_version, tried_ok, tried_at
        ) VALUES (?1, ?2, ?3, ?4)",
        params![prog, ver, code, now],
    )?;
    Ok(())
}

/// Returns whether `(program, program_version)` has any recorded trial (passing or failed) (W9).
pub fn has_any_program_trial(
    conn: &Connection,
    program: &str,
    program_version: &str,
) -> Result<bool> {
    let prog = program.trim();
    let ver = program_version.trim();
    if prog.is_empty() || ver.is_empty() || ver == "unknown" {
        return Ok(false);
    }
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM blocks_v1_program_trials
         WHERE program = ?1 AND program_version = ?2",
        params![prog, ver],
        |r| r.get(0),
    )?;
    Ok(count > 0)
}

/// Returns whether `(program, program_version)` has a passing contract trial on record (W9).
pub fn has_passed_program_trial(
    conn: &Connection,
    program: &str,
    program_version: &str,
) -> Result<bool> {
    let prog = program.trim();
    let ver = program_version.trim();
    if prog.is_empty() || ver.is_empty() || ver == "unknown" {
        return Ok(false);
    }
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM blocks_v1_program_trials
         WHERE program = ?1 AND program_version = ?2 AND tried_ok >= 1",
        params![prog, ver],
        |r| r.get(0),
    )?;
    Ok(count > 0)
}

/// Returns whether `(program, program_version)` passed a real short contract trial (`tried_ok = 2`,
/// Y5, CONTRACT 114-115).
pub fn has_passed_real_program_trial(
    conn: &Connection,
    program: &str,
    program_version: &str,
) -> Result<bool> {
    let prog = program.trim();
    let ver = program_version.trim();
    if prog.is_empty() || ver.is_empty() || ver == "unknown" {
        return Ok(false);
    }
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM blocks_v1_program_trials
         WHERE program = ?1 AND program_version = ?2 AND tried_ok = 2",
        params![prog, ver],
        |r| r.get(0),
    )?;
    Ok(count > 0)
}

/// Returns whether `(program, program_version)` has a recorded failed contract trial (`tried_ok = 0`,
/// Y5).
pub fn has_failed_program_trial(
    conn: &Connection,
    program: &str,
    program_version: &str,
) -> Result<bool> {
    let prog = program.trim();
    let ver = program_version.trim();
    if prog.is_empty() || ver.is_empty() || ver == "unknown" {
        return Ok(false);
    }
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM blocks_v1_program_trials
         WHERE program = ?1 AND program_version = ?2 AND tried_ok = 0",
        params![prog, ver],
        |r| r.get(0),
    )?;
    Ok(count > 0)
}

/// Formats an AI program and version cleanly for person-facing cards (no raw driver IDs or
/// duplicated CLI prefixes/suffixes).
pub fn display_program_name(program: &str, version: &str) -> String {
    let ver = version.trim();
    let (label, clean_ver) = match program {
        "claudeAgent" => {
            let stripped = ver
                .strip_suffix("(Claude Code)")
                .map(str::trim)
                .unwrap_or(ver);
            ("Claude Code", stripped)
        }
        "codex" => {
            let stripped = ver.strip_prefix("codex-cli").map(str::trim).unwrap_or(ver);
            ("Codex", stripped)
        }
        "cursor" => ("Cursor", ver),
        "gemini" => ("Gemini", ver),
        "opencode" => ("OpenCode", ver),
        "pi" => ("Pi", ver),
        other => (other, ver),
    };
    if clean_ver.is_empty() || clean_ver == "unknown" {
        label.to_owned()
    } else {
        format!("{label} {clean_ver}")
    }
}

/// Runs the mandatory pre-start look for BOTH step AIs and the Orchestrator under the per-run lock
/// inside an immediate SQLite transaction.
///
/// When allowed, consumes any single-start yes grant, inserts the durable `blocks_v1_ai_starts`
/// row, and updates `one_move` state to `BegunState::AiStartWritten` atomically before returning
/// [`PreStartDecision::StartRecorded`].
pub fn check_and_record_ai_start(
    conn: &mut Connection,
    input: &PreStartInput,
    start_id: &str,
    now: &str,
) -> Result<PreStartDecision> {
    check_and_record_ai_start_inner(conn, input, start_id, now, false)
}

/// Internal entry point used by [`super::runner::BlockRunner`] so test-only fault injection
/// (`RunnerFaults::skip_late_no_hold`) can verify that removing the late-no hold turns playback
/// tests red. Production callers always use [`check_and_record_ai_start`].
#[cfg(any(test, feature = "test-fixtures"))]
pub(crate) fn check_and_record_ai_start_with_faults(
    conn: &mut Connection,
    input: &PreStartInput,
    start_id: &str,
    now: &str,
    skip_late_no_hold: bool,
) -> Result<PreStartDecision> {
    check_and_record_ai_start_inner(conn, input, start_id, now, skip_late_no_hold)
}

fn check_and_record_ai_start_inner(
    conn: &mut Connection,
    input: &PreStartInput,
    start_id: &str,
    now: &str,
    skip_late_no_hold: bool,
) -> Result<PreStartDecision> {
    global_run_locks().with_lock(&input.run_id, || {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        // 1. Check stop / late-no hold / waiting message first (highest priority).
        let mut move_state = one_move::load_state(&tx, &input.run_id)?;
        if move_state.stopped_by_person {
            return Ok(PreStartDecision::DeferredToEvent {
                reason: "stopped_by_person",
            });
        }
        if move_state.late_no_hold && !skip_late_no_hold {
            return Ok(PreStartDecision::DeferredToEvent {
                reason: "late_no_hold",
            });
        }
        if matches!(move_state.begun, BegunState::RunAlreadyFinished) {
            return Ok(PreStartDecision::DeferredToEvent {
                reason: "run_already_finished",
            });
        }
        if input.message_waiting || move_state.pending_message.is_some() {
            if input.is_orchestrator {
                return Ok(PreStartDecision::UseOrchestratorHandover {
                    reason: "a message is waiting before the Orchestrator starts".to_owned(),
                });
            }
            return Ok(PreStartDecision::DeferredToEvent {
                reason: "message_waiting",
            });
        }

        // 1b. X1: an unanswered open card means waiting — never start any AI while a person
        // card is open and unanswered.
        if !skip_late_no_hold {
            let has_open_card: bool = tx
                .query_row(
                    "SELECT 1 FROM blocks_v1_open_cards WHERE run_id = ?1 AND answered = 0 LIMIT 1",
                    params![&input.run_id],
                    |_| Ok(true),
                )
                .ok()
                .unwrap_or(false);
            if has_open_card {
                return Ok(PreStartDecision::DeferredToEvent {
                    reason: "unanswered_open_card",
                });
            }
        }

        // 1c. CC6: an unfinished AI start from an earlier attempt whose outcome was never saved
        // blocks any new AI start and shows a card — never start a second AI by itself.
        let has_unfinished_start: bool = tx
            .query_row(
                "SELECT 1 FROM blocks_v1_ai_starts WHERE run_id = ?1 AND finished_at IS NULL LIMIT 1",
                params![&input.run_id],
                |_| Ok(true),
            )
            .ok()
            .unwrap_or(false);
        if has_unfinished_start {
            return Ok(if input.is_orchestrator {
                PreStartDecision::UseOrchestratorHandover {
                    reason: "an earlier AI start did not finish saving".to_owned(),
                }
            } else {
                PreStartDecision::ShowStartCard(StartCard::simple(
                    "an earlier AI start did not finish saving".to_owned(),
                    vec![StartCardButton::TryAgain, StartCardButton::EndTheRun],
                    false,
                ))
            });
        }

        // Helper: for Orchestrator, any unmet prerequisite takes its `handover`.
        let block = |reason: String, buttons: Vec<StartCardButton>, cannot_be_allowed: bool| {
            if input.is_orchestrator {
                PreStartDecision::UseOrchestratorHandover { reason }
            } else {
                PreStartDecision::ShowStartCard(StartCard::simple(
                    reason,
                    buttons,
                    cannot_be_allowed,
                ))
            }
        };

        // 2. Permission, account, and spending limit.
        if input.permission_revoked {
            return Ok(block(
                "permission for this AI was taken back".to_owned(),
                vec![StartCardButton::TryAgain, StartCardButton::EndTheRun],
                false,
            ));
        }
        let Some(account_id) = input.account_id.as_deref().filter(|s| !s.is_empty()) else {
            return Ok(block(
                "no connected AI account is available".to_owned(),
                vec![StartCardButton::ChooseAnotherAi, StartCardButton::EndTheRun],
                false,
            ));
        };
        if input.over_spending_limit {
            return Ok(block(
                "spending limit reached".to_owned(),
                vec![StartCardButton::AllowOnce, StartCardButton::EndTheRun],
                false,
            ));
        }

        // 3. Program verification: unseen way out of the computer CANNOT be allowed by anyone.
        let Some(prog) = input.program.as_ref() else {
            return Ok(block(
                "no verified AI program is available".to_owned(),
                vec![StartCardButton::ChooseAnotherAi, StartCardButton::EndTheRun],
                true,
            ));
        };
        let prog_display = display_program_name(&prog.program, &prog.version);
        if !prog.enforces_tools || prog.has_unseen_egress {
            return Ok(block(
                format!(
                    "{prog_display} cannot be kept to this step's tools or has an unseen way out of the computer"
                ),
                vec![StartCardButton::ChooseAnotherAi, StartCardButton::EndTheRun],
                true,
            ));
        }
        if !prog.version_tried {
            let trial_failed =
                has_failed_program_trial(&tx, &prog.program, &prog.version).unwrap_or(false);
            let (reason, buttons) = if trial_failed {
                (
                    format!(
                        "Tamma can't check {prog_display} for these flows. Choose another AI program to continue."
                    ),
                    vec![StartCardButton::ChooseAnotherAi, StartCardButton::EndTheRun],
                )
            } else {
                (
                    format!(
                        "{prog_display} has not been proven yet for this step's tools"
                    ),
                    vec![
                        StartCardButton::TryAgain,
                        StartCardButton::ChooseAnotherAi,
                        StartCardButton::EndTheRun,
                    ],
                )
            };
            if input.is_orchestrator {
                return Ok(PreStartDecision::UseOrchestratorHandover { reason });
            }
            return Ok(PreStartDecision::ShowStartCard(StartCard {
                reason,
                buttons,
                cannot_be_allowed: true,
                project_id: (!input.project_id.trim().is_empty())
                    .then(|| input.project_id.trim().to_owned()),
                program: Some(prog.program.clone()),
                program_version: Some(prog.version.clone()),
                account_id: input.account_id.clone(),
                model: None,
            }));
        }
        if !input.step_allows_web && !prog.disables_builtin_web_tools {
            return Ok(block(
                format!(
                    "{prog_display} cannot switch off its built-in web tools for a non-web step"
                ),
                vec![StartCardButton::ChooseAnotherAi, StartCardButton::EndTheRun],
                true,
            ));
        }

        // 4. Context too long for the selected AI.
        if input.brief_too_long_for_ai {
            let mut buttons = Vec::new();
            if input.has_other_ai_with_larger_window {
                buttons.push(StartCardButton::ChooseAnotherAi);
            }
            buttons.push(StartCardButton::EndTheRun);
            return Ok(block(
                "the text for this step is too long for the selected AI".to_owned(),
                buttons,
                false,
            ));
        }

        // 5. Unseen local reads require explicit yes for (project, program, version) or a
        // single-start yes ("Once") when a real `project_id` is present (Y8).
        let can_grant_project = !input.project_id.trim().is_empty()
            && !prog.version.trim().is_empty()
            && prog.version.trim() != "unknown";
        let has_once_yes = can_grant_project
            && refusals::has_single_start_yes(&tx, &input.run_id, &input.work_kind)?;
        if prog.has_unseen_local_reads
            && !has_once_yes
            && !has_local_read_grant(&tx, &input.project_id, &prog.program, &prog.version)?
        {
            let reason = if prog.program.eq_ignore_ascii_case("codex") {
                format!(
                    "{prog_display} can read other files of this computer without asking, apart from Tamma's closed list, and can read issues and pull requests without Tamma seeing each read"
                )
            } else {
                format!(
                    "{prog_display} can read project files, issues, and pull requests without Tamma seeing each read"
                )
            };
            if input.is_orchestrator {
                return Ok(PreStartDecision::UseOrchestratorHandover { reason });
            }
            let mut buttons = Vec::new();
            if can_grant_project {
                // Y8: offer both "Once" and "Always in this project" when `project_id` is set;
                // without `project_id`, no yes button is offered.
                buttons.push(StartCardButton::AllowOnce);
                buttons.push(StartCardButton::AllowLocalReadsForProject);
            }
            buttons.push(StartCardButton::ChooseAnotherAi);
            buttons.push(StartCardButton::EndTheRun);
            return Ok(PreStartDecision::ShowStartCard(StartCard {
                reason,
                buttons,
                cannot_be_allowed: false,
                project_id: can_grant_project.then(|| input.project_id.trim().to_owned()),
                program: Some(prog.program.clone()),
                program_version: Some(prog.version.clone()),
                account_id: input.account_id.clone(),
                model: None,
            }));
        }

        // 6. Prior person `no` to this work kind requires a fresh single-start yes.
        // If the list of noes cannot be read, NO AI starts and the person gets a card with
        // "Try again" / "End the run" (CONTRACT line 130).
        let requires_person = match refusals::ai_start_requires_person(&tx, &input.run_id, &input.work_kind) {
            Ok(v) => v,
            Err(_) => {
                return Ok(block(
                    "the list of noes cannot be read right now".to_owned(),
                    vec![StartCardButton::TryAgain, StartCardButton::EndTheRun],
                    false,
                ));
            }
        };
        if requires_person {
            let consumed =
                refusals::consume_single_start_yes(&tx, &input.run_id, &input.work_kind)?;
            if !consumed {
                return Ok(block(
                    format!(
                        "you previously said no to {} work in this run",
                        input.work_kind
                    ),
                    vec![StartCardButton::AllowOnce, StartCardButton::EndTheRun],
                    false,
                ));
            }
        } else {
            // Even without a prior `no`, a single-start yes is consumed on this ONE start so it
            // can never carry over to a later visit of the block.
            let _ = refusals::consume_single_start_yes(&tx, &input.run_id, &input.work_kind)?;
        }

        // 7. Write the durable start record and mark `BegunState::AiStartWritten` atomically
        // BEFORE anything is sent to the AI.
        tx.execute(
            "INSERT INTO blocks_v1_ai_starts (
                start_id, run_id, step_id, is_orchestrator, program, program_version,
                account_id, work_kind, started_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                start_id,
                input.run_id,
                input.step_id,
                i64::from(input.is_orchestrator),
                prog.program,
                prog.version,
                account_id,
                input.work_kind,
                now,
            ],
        )?;
        // S1: never overwrite `ReportMayHaveGoneOut` or `RunAlreadyFinished` with `AiStartWritten`
        // when a later block's AI starts; otherwise a late-No against the earlier block could
        // wrongly think no report went out.
        if !matches!(
            move_state.begun,
            BegunState::ReportMayHaveGoneOut { .. } | BegunState::RunAlreadyFinished
        ) {
            move_state.begun = BegunState::AiStartWritten {
                step_id: input.step_id.clone(),
            };
            one_move::save_state(&tx, &move_state, now)?;
        }
        tx.commit()?;

        Ok(PreStartDecision::StartRecorded {
            start_id: start_id.to_owned(),
        })
    })
}

/// Marks a recorded AI start as finished.
pub fn mark_ai_start_finished(conn: &Connection, start_id: &str, now: &str) -> Result<()> {
    conn.execute(
        "UPDATE blocks_v1_ai_starts SET finished_at = ?2 WHERE start_id = ?1",
        params![start_id, now],
    )?;
    Ok(())
}

/// Sentinel `(process_pid, process_start_time)` written for a direct HTTP API turn that has no
/// local child OS process ("no process: gone after a restart", W10).
pub const NO_PROCESS_PID: u32 = 0;
pub const NO_PROCESS_START_TIME: u64 = 0;

/// Persists the OS process ID and start time for an active `blocks_v1_ai_starts` row so a
/// restart can verify whether the exact earlier process is still running or gone (U4, W10).
/// Returns an error if no matching `start_id` row was updated.
pub fn record_ai_start_process(
    conn: &Connection,
    start_id: &str,
    pid: u32,
    start_time: u64,
) -> Result<()> {
    let updated = conn.execute(
        "UPDATE blocks_v1_ai_starts
         SET process_pid = ?2, process_start_time = ?3
         WHERE start_id = ?1",
        params![start_id, i64::from(pid), start_time as i64],
    )?;
    if updated == 0 {
        return Err(rusqlite::Error::QueryReturnedNoRows.into());
    }
    Ok(())
}

/// One unfinished AI start row recorded in `blocks_v1_ai_starts` (U4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnfinishedAiStart {
    pub start_id: String,
    pub process_pid: Option<u32>,
    pub process_start_time: Option<u64>,
}

/// Returns all unfinished AI starts for `run_id`.
pub fn list_unfinished_ai_starts(
    conn: &Connection,
    run_id: &str,
) -> Result<Vec<UnfinishedAiStart>> {
    let mut stmt = conn.prepare(
        "SELECT start_id, process_pid, process_start_time
         FROM blocks_v1_ai_starts
         WHERE run_id = ?1 AND finished_at IS NULL
         ORDER BY started_at ASC",
    )?;
    let rows = stmt.query_map(params![run_id], |r| {
        let start_id: String = r.get(0)?;
        let pid: Option<i64> = r.get(1)?;
        let st: Option<i64> = r.get(2)?;
        Ok(UnfinishedAiStart {
            start_id,
            process_pid: pid.and_then(|v| u32::try_from(v).ok()),
            process_start_time: st.map(|v| v as u64),
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Checks every unfinished AI start row for `run_id` against `control` using BOTH saved PID and
/// start time (U4).
///
/// Fail-closed rules:
/// - If any unfinished row has no saved PID or start time -> returns `Ok(false)`.
/// - If `control.seen(pid).gone_for(start_time)` is `false` (still alive with matching start time,
///   or `Seen::Unknown`) -> returns `Ok(false)`.
/// - If every unfinished row is confirmed gone (process missing or PID reused with a different
///   start time) -> marks those rows finished at `now` and returns `Ok(true)`.
pub fn check_unfinished_ai_starts_gone(
    conn: &Connection,
    run_id: &str,
    control: &dyn crate::processes::ProcessControl,
    now: &str,
) -> Result<bool> {
    let unfinished = list_unfinished_ai_starts(conn, run_id)?;
    if unfinished.is_empty() {
        return Ok(true);
    }
    for row in &unfinished {
        let (Some(pid), Some(start_time)) = (row.process_pid, row.process_start_time) else {
            return Ok(false);
        };
        // W10: direct HTTP API turns record `(0, 0)` ("no process: gone after a restart").
        if pid == NO_PROCESS_PID && start_time == NO_PROCESS_START_TIME {
            continue;
        }
        if !control.seen(pid).gone_for(start_time) || control.group_alive(pid) == Some(true) {
            return Ok(false);
        }
    }
    for row in &unfinished {
        mark_ai_start_finished(conn, &row.start_id, now)?;
    }
    Ok(true)
}

/// Lists distinct account IDs that previously authored `step_id` in `run_id`, so a subsequent
/// `check` step can request an independent reviewer account/model.
pub fn list_step_author_accounts(
    conn: &Connection,
    run_id: &str,
    step_id: &str,
) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT account_id
         FROM blocks_v1_ai_starts
         WHERE run_id = ?1 AND step_id = ?2 AND is_orchestrator = 0
         ORDER BY started_at ASC",
    )?;
    let rows = stmt.query_map(params![run_id, step_id], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for row in rows {
        let acc = row?;
        if !acc.is_empty() {
            out.push(acc);
        }
    }
    Ok(out)
}
