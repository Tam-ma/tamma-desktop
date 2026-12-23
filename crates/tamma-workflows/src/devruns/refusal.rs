//! A refusal the agent can dispute once (Tam-ma/tamma#875, tamma-desktop #1146).
//!
//! When Tamma refuses a step's result, the agent either fixes the problem or disputes the
//! refusal once, with evidence, without spending an attempt. Tamma checks the dispute against
//! what it measures itself: an agent's words alone never lift a refusal. What the measurements
//! leave open, the Orchestrator settles, and the person only after it. The outcome is one of a
//! fixed set ([`Outcome`]), and the flow says what each one starts (`refusal_routes`).
//!
//! The parts:
//!
//! - **Checks, in code.** [`verdict`] and [`allowed`] decide from Tamma's own measurements which
//!   outcomes may be picked at all. Nobody can pick another: not the agent, not the
//!   Orchestrator, not the person.
//! - **One dispute per refusal of the same thing, in code.** [`Ledger`] is the floor: one
//!   dispute per (stage, code, subject). Another needs new evidence and a newer measurement.
//! - **Routes, in the flow.** [`Routes`] reads `refusal_routes` from the flow's definition. A
//!   flow without it has disputes off, and the run works as it did before. The app keeps no
//!   table of its own.
//!
//! Events carry ids, codes, counts and hashes only ([`events`]): the agent's claim and the files'
//! content stay in the run's local data.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// The refusal of a step that edited tests the project already had (the worktree floor).
pub const EXISTING_TESTS_EDITED: &str = "existing_tests_edited";
/// The refusal of a step whose new tests already pass on the base (the worktree floor).
pub const NEW_TESTS_PASS_ON_BASE: &str = "new_tests_pass_on_base";

/// The wait the Orchestrator settles a dispute at.
pub const REASON_DISPUTED: &str = "refusal_disputed";

/// The thread note of a [`REASON_DISPUTED`] wait: Tamma's own measurement did not lift it.
pub const DISPUTED_NOTE: &str = "The agent disputed a refusal. Tamma measured it again and the refusal stands. The card says what was measured and how the work can go on.";
/// The escalation of a dispute routed to the person.
pub const REASON_UNSETTLED: &str = "refusal_unsettled";

/// The choices of a [`REASON_DISPUTED`] wait: one per outcome that can be picked. `refusal_wrong`
/// is never a choice: Tamma applies it itself when its measurements lift the refusal.
pub const CHOICE_REFUSAL_AGREED: &str = "refusal_agreed";
pub const CHOICE_REAL_BUG: &str = "real_bug";
pub const CHOICE_TESTS_CHANGE: &str = "tests_change";
pub const CHOICE_REQUIREMENT_UNCLEAR: &str = "requirement_unclear";
pub const CHOICE_DESIGN_CHANGE: &str = "design_change";
pub const CHOICE_TOOL_MISSING: &str = "tool_missing";
pub const CHOICE_UNSETTLED: &str = "unsettled";

/// Why the Orchestrator's answer to a dispute was refused: the outcome is not one the
/// measurements allow.
pub const OUTCOME_NOT_ALLOWED: &str = "outcome_not_allowed";

/// The most evidence references one dispute carries.
pub const MAX_EVIDENCE: usize = 16;
/// The longest evidence reference.
pub const MAX_REF_CHARS: usize = 200;
/// The longest claim kept (the agent's words, for the card only).
pub const MAX_CLAIM_CHARS: usize = 500;

/// How a settled refusal ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Tamma's own measurement contradicts the refusal.
    RefusalWrong,
    /// The refusal stands, and the work goes back with it.
    RefusalAgreed,
    /// A real bug, shown by a failure Tamma measured.
    RealBug,
    /// The tests are wrong or need to change.
    TestsChange,
    /// The requirement is unclear or contradicts the tests.
    RequirementUnclear,
    /// The plan or design does not work.
    DesignChange,
    /// A program the work needs is not there.
    ToolMissing,
    /// Not settled: the person decides.
    Unsettled,
}

impl Outcome {
    pub const ALL: [Outcome; 8] = [
        Outcome::RefusalWrong,
        Outcome::RefusalAgreed,
        Outcome::RealBug,
        Outcome::TestsChange,
        Outcome::RequirementUnclear,
        Outcome::DesignChange,
        Outcome::ToolMissing,
        Outcome::Unsettled,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Outcome::RefusalWrong => "refusal_wrong",
            Outcome::RefusalAgreed => CHOICE_REFUSAL_AGREED,
            Outcome::RealBug => CHOICE_REAL_BUG,
            Outcome::TestsChange => CHOICE_TESTS_CHANGE,
            Outcome::RequirementUnclear => CHOICE_REQUIREMENT_UNCLEAR,
            Outcome::DesignChange => CHOICE_DESIGN_CHANGE,
            Outcome::ToolMissing => CHOICE_TOOL_MISSING,
            Outcome::Unsettled => CHOICE_UNSETTLED,
        }
    }

    pub fn parse(code: &str) -> Option<Outcome> {
        Outcome::ALL.into_iter().find(|o| o.code() == code)
    }
}

/// What the agent says is wrong with the refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimCode {
    NotEdited,
    TestsFail,
    TestsPass,
    TestsWrong,
    RequirementConflict,
    DesignInfeasible,
    ToolMissing,
}

/// What an evidence reference names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    /// A file in the run's worktree, or under `run/` in the run's own folder.
    File,
    /// A test by name, as Tamma's own runs name it.
    Test,
    /// `request` (the run's task) or a stage whose saved document states the requirement.
    Requirement,
    /// A stage whose saved document is the design.
    Design,
    /// A check by id.
    Command,
}

/// One reference: Tamma resolves it itself. A `sha256` is the agent's claim, never a fact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceRef {
    pub kind: EvidenceKind,
    #[serde(rename = "ref")]
    pub reference: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// The agent's dispute, as its reply's `dispute` object gives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dispute {
    pub refusal_id: String,
    pub claim_code: ClaimCode,
    /// The agent's words: on the card only, never in an event.
    pub claim: String,
    pub evidence: Vec<EvidenceRef>,
}

/// Why a dispute was not taken (`DEVRUN.REFUSAL.DISPUTE_REFUSED`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotTaken {
    /// The flow has no `refusal_routes`: disputes are off.
    Unsupported,
    /// The dispute does not name the run's open refusal.
    UnknownRefusal,
    /// This refusal was already disputed.
    AlreadyDisputed,
    /// The same evidence again, or no newer measurement.
    NoNewEvidence,
    /// The `dispute` object is not the format.
    Malformed,
    /// The step's own result is good (it changed the worktree and its floors refused nothing):
    /// it is taken as it is, and the dispute is not needed.
    NotNeeded,
}

impl NotTaken {
    pub fn code(self) -> &'static str {
        match self {
            NotTaken::Unsupported => "unsupported",
            NotTaken::UnknownRefusal => "unknown_refusal",
            NotTaken::AlreadyDisputed => "already_disputed",
            NotTaken::NoNewEvidence => "no_new_evidence",
            NotTaken::Malformed => "malformed",
            NotTaken::NotNeeded => "not_needed",
        }
    }
}

/// Reads a reply's `dispute` object, bounded: a claim of at most [`MAX_CLAIM_CHARS`] on one
/// line, 1 to [`MAX_EVIDENCE`] references of at most [`MAX_REF_CHARS`], each sha256 a hex
/// digest.
pub fn read_dispute(value: &Value) -> Result<Dispute, NotTaken> {
    let mut d: Dispute = serde_json::from_value(value.clone()).map_err(|_| NotTaken::Malformed)?;
    d.claim = one_line(&d.claim, MAX_CLAIM_CHARS);
    let shaped = !d.refusal_id.is_empty()
        && !d.claim.is_empty()
        && (1..=MAX_EVIDENCE).contains(&d.evidence.len())
        && d.evidence.iter().all(|e| {
            !e.reference.trim().is_empty()
                && e.reference.chars().count() <= MAX_REF_CHARS
                && !e.reference.chars().any(char::is_control)
                && e.sha256.as_deref().is_none_or(super::receipt::is_sha256)
        });
    if shaped {
        Ok(d)
    } else {
        Err(NotTaken::Malformed)
    }
}

fn one_line(text: &str, max: usize) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn short_id(prefix: &str, parts: &[&str]) -> String {
    let digest = sha256_hex(parts.join("\0").as_bytes());
    format!("{prefix}{}", &digest[..16])
}

/// A refusal Tamma made of one step, open until the run moves past it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Raised {
    pub refusal_id: String,
    pub code: String,
    pub stage: String,
    pub step_seq: u32,
    /// The files it is about, with their content's sha256: refusals with the same stage, code
    /// and subject are refusals of the same thing.
    pub subject_sha256: String,
    pub files: Vec<String>,
}

impl Raised {
    /// `files` with the sha256 of each one's content (`None` when it is not there).
    pub fn new(
        run_id: &str,
        code: &str,
        stage: &str,
        step_seq: u32,
        files: &[(String, Option<String>)],
    ) -> Raised {
        let mut sorted = files.to_vec();
        sorted.sort();
        sorted.dedup();
        let subject: Vec<String> = sorted
            .iter()
            .map(|(p, h)| format!("{p}\0{}", h.as_deref().unwrap_or("-")))
            .collect();
        Raised {
            refusal_id: short_id("rf-", &[run_id, stage, &step_seq.to_string(), code]),
            code: code.to_owned(),
            stage: stage.to_owned(),
            step_seq,
            subject_sha256: sha256_hex(subject.join("\n").as_bytes()),
            files: sorted.into_iter().map(|(p, _)| p).collect(),
        }
    }
}

/// The sha256 of a dispute's evidence, in its own order.
pub fn evidence_sha256(evidence: &[EvidenceRef]) -> String {
    sha256_hex(
        serde_json::to_string(evidence)
            .unwrap_or_default()
            .as_bytes(),
    )
}

/// One dispute taken, remembered for the rest of the run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub stage: String,
    pub code: String,
    pub subject_sha256: String,
    pub evidence_sha256: String,
    /// The step at which the refusal it answered was measured.
    pub measured_seq: u32,
}

/// The floor: one dispute per refusal of the same thing. Another dispute of it needs evidence
/// not given before and a refusal measured after the last dispute.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    #[serde(default)]
    pub seen: Vec<Seen>,
}

impl Ledger {
    /// Whether `raised` may still be disputed with some new evidence.
    pub fn may_dispute(&self, raised: &Raised) -> bool {
        self.last(raised)
            .is_none_or(|s| raised.step_seq > s.measured_seq)
    }

    fn last(&self, raised: &Raised) -> Option<&Seen> {
        self.seen.iter().rev().find(|s| {
            s.stage == raised.stage
                && s.code == raised.code
                && s.subject_sha256 == raised.subject_sha256
        })
    }

    /// Takes `dispute` of `raised`, or says why not.
    pub fn take(&mut self, raised: &Raised, dispute: &Dispute) -> Result<String, NotTaken> {
        if dispute.refusal_id != raised.refusal_id {
            return Err(NotTaken::UnknownRefusal);
        }
        let evidence = evidence_sha256(&dispute.evidence);
        if let Some(last) = self.last(raised) {
            if last.evidence_sha256 == evidence || raised.step_seq <= last.measured_seq {
                return Err(if raised.step_seq <= last.measured_seq {
                    NotTaken::AlreadyDisputed
                } else {
                    NotTaken::NoNewEvidence
                });
            }
        }
        self.seen.push(Seen {
            stage: raised.stage.clone(),
            code: raised.code.clone(),
            subject_sha256: raised.subject_sha256.clone(),
            evidence_sha256: evidence.clone(),
            measured_seq: raised.step_seq,
        });
        Ok(evidence)
    }
}

/// Whether Tamma's own measurement holds the refusal up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// The measurement contradicts the refusal: it was wrong.
    Lifted,
    /// The measurement supports the refusal.
    Upheld,
    /// Tamma could not measure again: the refusal stands.
    Inconclusive,
}

impl Verdict {
    pub fn code(self) -> &'static str {
        match self {
            Verdict::Lifted => "lifted",
            Verdict::Upheld => "upheld",
            Verdict::Inconclusive => "inconclusive",
        }
    }
}

/// Tamma's own check, again, of what the refusal named, on the files as they are now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recheck {
    /// The refusal still holds for these files.
    Refused(Vec<String>),
    /// It no longer holds.
    Clear,
    /// The check could not run.
    Failed,
}

/// A fact Tamma measured, one per evidence reference (closed codes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactCode {
    /// The file is as it was at the base.
    BlobEqual,
    /// The file differs from the base.
    BlobDiffers,
    /// Tamma's own run had this test failing.
    TestFailed,
    /// Tamma's own run had this test passing.
    TestPassed,
    /// No run of Tamma's names this test.
    TestAbsent,
    /// The document's sha256 is the one the agent gave.
    DocHashMatch,
    /// It is not.
    DocHashMismatch,
    /// The program the check needs is absent ([`ToolState::Absent`]).
    CheckUnavailable,
    /// The program is there, but running it was denied ([`ToolState::Denied`]).
    CheckDenied,
    /// The program ran and failed ([`ToolState::Failing`]).
    CheckFailed,
    /// The reference names nothing Tamma can read inside the run.
    RefUnresolved,
}

impl FactCode {
    pub fn code(self) -> &'static str {
        match self {
            FactCode::BlobEqual => "blob_equal",
            FactCode::BlobDiffers => "blob_differs",
            FactCode::TestFailed => "test_failed",
            FactCode::TestPassed => "test_passed",
            FactCode::TestAbsent => "test_absent",
            FactCode::DocHashMatch => "doc_hash_match",
            FactCode::DocHashMismatch => "doc_hash_mismatch",
            FactCode::CheckUnavailable => "check_unavailable",
            FactCode::CheckDenied => "check_denied",
            FactCode::CheckFailed => "check_failed",
            FactCode::RefUnresolved => "ref_unresolved",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fact {
    pub kind: EvidenceKind,
    pub code: FactCode,
    /// The sha256 the agent gave, when it gave one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<String>,
    /// The sha256 Tamma read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_sha256: Option<String>,
    /// For a `command` reference: which of the three states Tamma measured for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_state: Option<ToolState>,
}

/// What Tamma measured about a program a check needs. Only `absent` can lead to
/// `tool_missing` (and to looking for an alternative). A denied action keeps its own denied
/// route. A failing one is a measured failure: `real_bug` when it qualifies, otherwise the
/// refusal is handled as usual.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolState {
    /// Not there: exit 127 (or "command not found"), or a check recorded as unavailable.
    Absent,
    /// There, but running it was denied (a sandbox or permission refusal).
    Denied,
    /// There, ran, and failed.
    Failing,
}

impl ToolState {
    pub fn code(self) -> &'static str {
        match self {
            ToolState::Absent => "absent",
            ToolState::Denied => "denied",
            ToolState::Failing => "failing",
        }
    }
}

/// What Tamma measured for one dispute, beyond the evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Measured {
    pub recheck: Recheck,
    /// Checks of Tamma's own last verification that failed (lint left out): the tamma#873 list.
    pub failed_checks: Vec<String>,
    /// Checks and programs measured absent: exit 127, "command not found", or recorded as
    /// unable to run here.
    pub absent: Vec<String>,
    /// Programs whose run was denied (a sandbox or permission refusal).
    pub denied: Vec<String>,
}

impl Measured {
    /// The state of check or program `id`. A denial wins: something denied is never treated as
    /// missing.
    pub fn tool_state(&self, id: &str) -> Option<ToolState> {
        let has = |list: &[String]| list.iter().any(|x| x == id);
        if has(&self.denied) {
            Some(ToolState::Denied)
        } else if has(&self.absent) {
            Some(ToolState::Absent)
        } else if has(&self.failed_checks) {
            Some(ToolState::Failing)
        } else {
            None
        }
    }
}

/// The programs the agent's refused shell commands show absent and denied, in that order:
/// "command not found" or exit 127 is absent; any other refusal (sandbox, permission, spawn) is
/// a denial. A command that ran and failed with its own output is neither.
pub fn shell_signals(failures: &[super::shell::ShellFailure]) -> (Vec<String>, Vec<String>) {
    let (mut absent, mut denied) = (Vec::new(), Vec::new());
    for f in failures {
        let error = f.error.to_ascii_lowercase();
        let program = super::shell::program(&f.command);
        if program.is_empty() {
            continue;
        }
        let list = if error.contains("command not found") || error.contains("exit code 127") {
            &mut absent
        } else if super::shell::refused(f) {
            &mut denied
        } else {
            continue;
        };
        if !list.contains(&program) {
            list.push(program);
        }
    }
    (absent, denied)
}

/// Whether the measurement holds the refusal up.
pub fn verdict(m: &Measured) -> Verdict {
    match m.recheck {
        Recheck::Failed => Verdict::Inconclusive,
        Recheck::Refused(_) => Verdict::Upheld,
        Recheck::Clear => Verdict::Lifted,
    }
}

/// The outcomes the measurements allow. `refusal_agreed` and `unsettled` always are;
/// `refusal_wrong` only when the verdict lifts the refusal; the rest only with the fact each one
/// needs.
pub fn allowed(m: &Measured, facts: &[Fact]) -> Vec<Outcome> {
    let has =
        |kind: EvidenceKind, code: FactCode| facts.iter().any(|f| f.kind == kind && f.code == code);
    let tests_edited = tests_edited(m);
    let named_test = has(EvidenceKind::Test, FactCode::TestFailed)
        || has(EvidenceKind::Test, FactCode::TestPassed);
    let requirement = has(EvidenceKind::Requirement, FactCode::DocHashMatch);
    let measured_failure =
        !m.failed_checks.is_empty() || has(EvidenceKind::Test, FactCode::TestFailed);
    let mut out = Vec::new();
    for o in Outcome::ALL {
        let ok = match o {
            Outcome::RefusalWrong => verdict(m) == Verdict::Lifted,
            Outcome::RefusalAgreed | Outcome::Unsettled => true,
            // A failure Tamma measured while the tests it guards were not edited: a refusal is
            // never one (tamma#873).
            Outcome::RealBug => !m.failed_checks.is_empty() && !tests_edited,
            Outcome::TestsChange => tests_edited || requirement,
            Outcome::RequirementUnclear => requirement && named_test,
            Outcome::DesignChange => {
                has(EvidenceKind::Design, FactCode::DocHashMatch)
                    && (measured_failure || !m.absent.is_empty())
            }
            // Only a program Tamma measured absent: never a denied or a failing one.
            Outcome::ToolMissing => facts.iter().any(|f| {
                f.kind == EvidenceKind::Command && f.tool_state == Some(ToolState::Absent)
            }),
        };
        if ok {
            out.push(o);
        }
    }
    out
}

/// Whether Tamma measured a change to tests: the re-check still finds the refused test files.
pub fn tests_edited(m: &Measured) -> bool {
    matches!(&m.recheck, Recheck::Refused(files) if !files.is_empty())
}

/// What a dispute's check found: kept in the run, carried by the step's receipt to the flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verification {
    pub refusal_id: String,
    pub dispute_id: String,
    pub verdict: Verdict,
    pub facts: Vec<Fact>,
    /// The step whose content was measured.
    pub measured_seq: u32,
    pub evidence_sha256: String,
    pub allowed: Vec<Outcome>,
    /// The tests were edited (a `tests_change` then goes the flow's way; without an edit it
    /// goes back to the same step to make the change, with its reason).
    pub tests_edited: bool,
}

/// Checks `dispute` of `raised` against `m` and the facts of its evidence.
pub fn verify(
    raised: &Raised,
    dispute: &Dispute,
    evidence_sha256: &str,
    m: &Measured,
    facts: Vec<Fact>,
    measured_seq: u32,
) -> Verification {
    Verification {
        refusal_id: raised.refusal_id.clone(),
        dispute_id: short_id("dp-", &[&raised.refusal_id, evidence_sha256]),
        verdict: verdict(m),
        allowed: allowed(m, &facts),
        tests_edited: tests_edited(m),
        facts,
        measured_seq,
        evidence_sha256: evidence_sha256.to_owned(),
    }
    .with_claim(dispute.claim_code)
}

impl Verification {
    /// The claim does not widen what is allowed: it is kept only so the order of the choices
    /// puts the outcome the agent argued for first, after `refusal_agreed`.
    fn with_claim(mut self, claim: ClaimCode) -> Self {
        let argued = match claim {
            ClaimCode::NotEdited | ClaimCode::TestsFail | ClaimCode::TestsPass => None,
            ClaimCode::TestsWrong => Some(Outcome::TestsChange),
            ClaimCode::RequirementConflict => Some(Outcome::RequirementUnclear),
            ClaimCode::DesignInfeasible => Some(Outcome::DesignChange),
            ClaimCode::ToolMissing => Some(Outcome::ToolMissing),
        };
        if let Some(pos) = argued.and_then(|a| self.allowed.iter().position(|o| *o == a)) {
            let o = self.allowed.remove(pos);
            let at = self
                .allowed
                .iter()
                .position(|x| *x == Outcome::RefusalAgreed)
                .map_or(0, |p| p + 1);
            self.allowed.insert(at, o);
        }
        self
    }

    /// The outcomes the Orchestrator (and after it the person) may pick: never `refusal_wrong`.
    pub fn choices(&self) -> Vec<Outcome> {
        self.allowed
            .iter()
            .copied()
            .filter(|o| *o != Outcome::RefusalWrong)
            .collect()
    }
}

/// The wait's choices for `choices`, in their order (never `refusal_wrong`: Tamma applies it).
pub fn wait_choices(choices: &[Outcome]) -> Vec<crate::requirements::WaitChoice> {
    use crate::requirements::WaitChoice;
    let offered = [
        (
            Outcome::RefusalAgreed,
            WaitChoice::new(
                CHOICE_REFUSAL_AGREED,
                "The refusal stands: back to the step",
            ),
        ),
        (
            Outcome::RealBug,
            WaitChoice::new(CHOICE_REAL_BUG, "A real bug Tamma measured"),
        ),
        (
            Outcome::TestsChange,
            WaitChoice::new(CHOICE_TESTS_CHANGE, "The tests need to change"),
        ),
        (
            Outcome::RequirementUnclear,
            WaitChoice::new(CHOICE_REQUIREMENT_UNCLEAR, "The requirement is unclear"),
        ),
        (
            Outcome::DesignChange,
            WaitChoice::new(CHOICE_DESIGN_CHANGE, "The design does not work"),
        ),
        (
            Outcome::ToolMissing,
            WaitChoice::new(CHOICE_TOOL_MISSING, "A program it needs is missing"),
        ),
        (
            Outcome::Unsettled,
            WaitChoice::new(CHOICE_UNSETTLED, "Not settled: ask the person"),
        ),
    ];
    choices
        .iter()
        .filter_map(|o| offered.iter().find(|(x, _)| x == o).map(|(_, c)| c.clone()))
        .collect()
}

/// What a step's receipt tells the flow about a dispute Tamma checked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settle {
    pub refusal_id: String,
    pub dispute_id: String,
    /// What the refusal was about ([`Raised::subject_sha256`]): a lift refunds the attempt
    /// once per subject.
    #[serde(default)]
    pub subject_sha256: String,
    pub verdict: Verdict,
    pub choices: Vec<Outcome>,
    pub tests_edited: bool,
    /// The question the wait shows: what Tamma refused, what the agent says, what Tamma measured.
    pub card: String,
}

impl Settle {
    /// Whether the Orchestrator, and after it the person, is asked to settle it: an upheld
    /// refusal, or an inconclusive one that allows more than `refusal_agreed` and `unsettled`
    /// (for example `tool_missing`). Otherwise an inconclusive refusal stands and nobody is
    /// asked; a lifted one Tamma settles itself.
    pub fn asks(&self) -> bool {
        match self.verdict {
            Verdict::Upheld => true,
            Verdict::Lifted => false,
            Verdict::Inconclusive => self
                .choices
                .iter()
                .any(|o| !matches!(o, Outcome::RefusalAgreed | Outcome::Unsettled)),
        }
    }
}

/// Where an outcome goes, as the flow's `refusal_routes` names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// Take the refused step's result and go on as if it had passed.
    Continue,
    /// Run the same step again, spending no attempt.
    SameStage,
    /// The person decides.
    Person,
    /// Another step of the flow.
    Stage(String),
}

impl Target {
    pub const CONTINUE: &'static str = "continue";
    pub const SAME_STAGE: &'static str = "same_stage";
    pub const PERSON: &'static str = "person";

    pub fn code(&self) -> &str {
        match self {
            Target::Continue => Target::CONTINUE,
            Target::SameStage => Target::SAME_STAGE,
            Target::Person => Target::PERSON,
            Target::Stage(id) => id,
        }
    }
}

/// A flow's `refusal_routes`: outcome → target. An outcome it does not name goes to the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Routes<'a>(pub &'a BTreeMap<String, String>);

impl Routes<'_> {
    pub fn target(&self, outcome: Outcome) -> Target {
        match self.0.get(outcome.code()).map(String::as_str) {
            Some(Target::CONTINUE) => Target::Continue,
            Some(Target::SAME_STAGE) => Target::SameStage,
            Some(Target::PERSON) | None => Target::Person,
            Some(stage) => Target::Stage(stage.to_owned()),
        }
    }

    /// Where `outcome` goes for a dispute whose check found `tests_edited`. A change to the
    /// tests that was not made yet goes back to the same step to be made with its reason; the
    /// flow's route takes the change once it is made (the supervisor's ruling on #1146).
    pub fn target_for(&self, outcome: Outcome, tests_edited: bool) -> Target {
        if outcome == Outcome::TestsChange && !tests_edited {
            Target::SameStage
        } else {
            self.target(outcome)
        }
    }
}

/// Whether a `refusal_routes` target is one this engine can go to: `continue`, `same_stage`,
/// `person` or one of `stage_ids`. A route cannot start a flow on this engine. The outcome names
/// are the format's to check (`refusal_routes` property names).
pub fn route_reaches(target: &str, stage_ids: &[&str]) -> bool {
    matches!(
        target,
        Target::CONTINUE | Target::SAME_STAGE | Target::PERSON
    ) || stage_ids.contains(&target)
}

/// A file reference resolved inside one of `roots` (the run's worktree, then its own folder
/// under `run/`): a relative path of plain parts, no folder on the way a link, and the file
/// itself no link. Anything else resolves to nothing.
pub fn resolve_file(
    worktree: &Path,
    run_folder: Option<&Path>,
    reference: &str,
) -> Option<PathBuf> {
    let (root, rel) = match reference.strip_prefix("run/") {
        Some(rest) => (run_folder?, rest),
        None => (worktree, reference),
    };
    let full = super::trusted::contained_file(root, rel)?;
    if super::trusted::is_symlink(&full) || !full.is_file() {
        return None;
    }
    Some(full)
}

/// The sha256 of a file's content, read without following a link.
pub fn file_sha256(path: &Path) -> Option<String> {
    std::fs::read(path).ok().map(|bytes| sha256_hex(&bytes))
}

/// The sha256 of a text (a run's request or a saved document is hashed as its bytes).
pub fn text_sha256(text: &str) -> String {
    sha256_hex(text.as_bytes())
}

/// The fact of a document reference: whether its sha256 is the one the agent gave.
pub fn doc_fact(kind: EvidenceKind, expected: Option<&str>, observed: Option<&str>) -> Fact {
    let code = match (expected, observed) {
        (_, None) => FactCode::RefUnresolved,
        (Some(e), Some(o)) if e.eq_ignore_ascii_case(o) => FactCode::DocHashMatch,
        _ => FactCode::DocHashMismatch,
    };
    Fact {
        kind,
        code,
        expected_sha256: expected.map(str::to_ascii_lowercase),
        observed_sha256: observed.map(str::to_owned),
        tool_state: None,
    }
}

/// The fact of a test reference, from the names Tamma's own runs reported.
pub fn test_fact(failing: &[String], passing: &[String], name: &str) -> Fact {
    let code = if failing.iter().any(|n| n == name) {
        FactCode::TestFailed
    } else if passing.iter().any(|n| n == name) {
        FactCode::TestPassed
    } else {
        FactCode::TestAbsent
    };
    Fact {
        kind: EvidenceKind::Test,
        code,
        expected_sha256: None,
        observed_sha256: None,
        tool_state: None,
    }
}

/// The fact of a file reference: whether the re-check found it changed from the base.
pub fn file_fact(
    resolved: Option<&Path>,
    changed: &[String],
    reference: &str,
    expected: Option<&str>,
) -> Fact {
    let Some(path) = resolved else {
        return Fact {
            kind: EvidenceKind::File,
            code: FactCode::RefUnresolved,
            expected_sha256: expected.map(str::to_ascii_lowercase),
            observed_sha256: None,
            tool_state: None,
        };
    };
    let expected = expected.map(str::to_ascii_lowercase);
    let observed = file_sha256(path);
    // `blob_equal` only when both hashes are there and equal (tamma#877 rule 2); a hash that
    // is missing or different is no fact either way.
    let code = if changed.iter().any(|c| c == reference) {
        FactCode::BlobDiffers
    } else if expected.is_some() && expected == observed {
        FactCode::BlobEqual
    } else {
        FactCode::RefUnresolved
    };
    Fact {
        kind: EvidenceKind::File,
        code,
        expected_sha256: expected,
        observed_sha256: observed,
        tool_state: None,
    }
}

/// The fact of a check reference.
pub fn command_fact(m: &Measured, check: &str) -> Fact {
    let tool_state = m.tool_state(check);
    Fact {
        kind: EvidenceKind::Command,
        code: match tool_state {
            Some(ToolState::Absent) => FactCode::CheckUnavailable,
            Some(ToolState::Denied) => FactCode::CheckDenied,
            Some(ToolState::Failing) => FactCode::CheckFailed,
            None => FactCode::RefUnresolved,
        },
        expected_sha256: None,
        observed_sha256: None,
        tool_state,
    }
}

/// The question the Orchestrator, and after it the person, sees. The agent's words are marked
/// as its own.
pub fn card(raised: &Raised, dispute: &Dispute, v: &Verification) -> String {
    let facts: Vec<&str> = v.facts.iter().map(|f| f.code.code()).collect();
    let choices: Vec<&str> = v.choices().iter().map(|o| o.code()).collect();
    format!(
        "Tamma refused step `{stage}` ({code}) for: {files}. The agent disputes it (refusal {id}). The agent says: \"{claim}\". Tamma checked again: {verdict}; facts: {facts}. Pick how it ends: {choices}, or stop.",
        stage = raised.stage,
        code = raised.code,
        files = if raised.files.is_empty() {
            "no files".to_owned()
        } else {
            raised.files.join(", ")
        },
        id = raised.refusal_id,
        claim = dispute.claim,
        verdict = v.verdict.code(),
        facts = if facts.is_empty() {
            "none".to_owned()
        } else {
            facts.join(", ")
        },
        choices = choices.join(", "),
    )
}

/// What the agent is told about a refusal it may dispute (Tamma's own words, an instruction).
pub fn dispute_instruction(raised: &Raised) -> String {
    format!(
        "Tamma refused the last attempt ({code}, refusal `{id}`; the notes name the files). Fix it, or, if you are sure Tamma is wrong, dispute it once instead: put in your JSON reply \"dispute\": {{\"refusal_id\": \"{id}\", \"claim_code\": \"not_edited\" | \"tests_fail\" | \"tests_pass\" | \"tests_wrong\" | \"requirement_conflict\" | \"design_infeasible\" | \"tool_missing\", \"claim\": \"why, in one sentence\", \"evidence\": [{{\"kind\": \"file\" | \"test\" | \"requirement\" | \"design\" | \"command\", \"ref\": \"a path in the worktree, a test name, `request` or a stage id, or a check id\", \"sha256\": \"optional\"}}]}}. Tamma checks every reference itself: your words alone never lift a refusal. A dispute does not use up an attempt, and the same refusal can be disputed again only with new evidence after it is measured again.",
        code = raised.code,
        id = raised.refusal_id,
    )
}

/// The events' payloads: ids, codes, counts and hashes, never the claim or a file's content.
pub mod events {
    use super::*;

    pub const DISPUTED: &str = "DEVRUN.REFUSAL.DISPUTED";
    pub const DISPUTE_REFUSED: &str = "DEVRUN.REFUSAL.DISPUTE_REFUSED";
    pub const VERIFIED: &str = "DEVRUN.REFUSAL.VERIFIED";
    pub const SETTLED: &str = "DEVRUN.REFUSAL.SETTLED";
    pub const FAULT: &str = "DEVRUN.REFUSAL.FAULT";

    pub fn disputed(raised: &Raised, dispute: &Dispute, v: &Verification) -> Value {
        json!({
            "refusalId": raised.refusal_id,
            "disputeId": v.dispute_id,
            "stepSeq": raised.step_seq,
            "refusalCode": raised.code,
            "claimCode": dispute.claim_code,
            "evidenceCount": dispute.evidence.len(),
            "evidenceSha256": v.evidence_sha256,
        })
    }

    pub fn dispute_refused(refusal_id: Option<&str>, why: NotTaken) -> Value {
        json!({ "refusalId": refusal_id, "reason": why.code() })
    }

    pub fn verified(v: &Verification) -> Value {
        json!({
            "refusalId": v.refusal_id,
            "disputeId": v.dispute_id,
            "verdict": v.verdict.code(),
            "factCodes": v.facts.iter().map(|f| f.code.code()).collect::<Vec<_>>(),
            "toolStates": v.facts.iter().filter_map(|f| f.tool_state).map(ToolState::code).collect::<Vec<_>>(),
            "measuredSeq": v.measured_seq,
            "allowedOutcomes": v.allowed.iter().map(|o| o.code()).collect::<Vec<_>>(),
        })
    }

    /// `decided_by`: `tamma`, `orchestrator` or `person`.
    pub fn settled(
        refusal_id: &str,
        dispute_id: &str,
        outcome: Outcome,
        decided_by: &str,
        target: &Target,
    ) -> Value {
        json!({
            "refusalId": refusal_id,
            "disputeId": dispute_id,
            "outcome": outcome.code(),
            "decidedBy": decided_by,
            "target": target.code(),
        })
    }

    pub fn fault(raised: &Raised, v: &Verification) -> Value {
        json!({
            "refusalId": raised.refusal_id,
            "refusalCode": raised.code,
            "subjectSha256": raised.subject_sha256,
            "factCodes": v.facts.iter().map(|f| f.code.code()).collect::<Vec<_>>(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raised(code: &str, seq: u32) -> Raised {
        Raised::new(
            "run-1",
            code,
            "build",
            seq,
            &[("test/a.test.js".into(), Some("ab".repeat(32)))],
        )
    }

    fn dispute(r: &Raised, claim: ClaimCode, evidence: Vec<EvidenceRef>) -> Dispute {
        Dispute {
            refusal_id: r.refusal_id.clone(),
            claim_code: claim,
            claim: "the tests were not edited".into(),
            evidence,
        }
    }

    fn file_ref(path: &str) -> EvidenceRef {
        EvidenceRef {
            kind: EvidenceKind::File,
            reference: path.into(),
            sha256: None,
        }
    }

    fn measured(recheck: Recheck) -> Measured {
        Measured {
            recheck,
            failed_checks: Vec::new(),
            absent: Vec::new(),
            denied: Vec::new(),
        }
    }

    fn fact(kind: EvidenceKind, code: FactCode) -> Fact {
        Fact {
            kind,
            code,
            expected_sha256: None,
            observed_sha256: None,
            tool_state: None,
        }
    }

    #[test]
    fn outcome_codes_are_stable_and_the_choices_are_their_codes() {
        let codes: Vec<&str> = Outcome::ALL.iter().map(|o| o.code()).collect();
        assert_eq!(
            codes,
            [
                "refusal_wrong",
                "refusal_agreed",
                "real_bug",
                "tests_change",
                "requirement_unclear",
                "design_change",
                "tool_missing",
                "unsettled"
            ]
        );
        for o in Outcome::ALL {
            assert_eq!(Outcome::parse(o.code()), Some(o));
        }
        assert_eq!(Outcome::parse("approve"), None);
    }

    #[test]
    fn refusal_wrong_needs_a_clear_recheck() {
        let lifted = allowed(&measured(Recheck::Clear), &[]);
        assert!(lifted.contains(&Outcome::RefusalWrong));
        let held = measured(Recheck::Refused(vec!["test/a.test.js".into()]));
        assert!(!allowed(&held, &[]).contains(&Outcome::RefusalWrong));
    }

    /// tamma#877 rule 6, as the cell contract on #1146 has it: an inconclusive check asks
    /// nobody unless it allows more than `refusal_agreed` and `unsettled`.
    #[test]
    fn only_an_upheld_refusal_or_an_inconclusive_one_with_a_real_choice_asks() {
        let settle = |verdict, choices: Vec<Outcome>| Settle {
            refusal_id: String::new(),
            dispute_id: String::new(),
            subject_sha256: String::new(),
            verdict,
            choices,
            tests_edited: false,
            card: String::new(),
        };
        let plain = vec![Outcome::RefusalAgreed, Outcome::Unsettled];
        let tool = vec![
            Outcome::RefusalAgreed,
            Outcome::ToolMissing,
            Outcome::Unsettled,
        ];
        assert!(settle(Verdict::Upheld, plain.clone()).asks());
        assert!(!settle(Verdict::Inconclusive, plain.clone()).asks());
        assert!(settle(Verdict::Inconclusive, tool).asks());
        assert!(!settle(Verdict::Lifted, plain).asks());
    }

    #[test]
    fn inconclusive_leaves_the_refusal_standing() {
        let m = measured(Recheck::Failed);
        assert_eq!(verdict(&m), Verdict::Inconclusive);
        assert_eq!(
            allowed(&m, &[]),
            vec![Outcome::RefusalAgreed, Outcome::Unsettled]
        );
    }

    #[test]
    fn refusal_agreed_and_unsettled_are_always_allowed() {
        for m in [
            measured(Recheck::Clear),
            measured(Recheck::Failed),
            measured(Recheck::Refused(vec!["x".into()])),
        ] {
            let a = allowed(&m, &[]);
            assert!(a.contains(&Outcome::RefusalAgreed) && a.contains(&Outcome::Unsettled));
        }
    }

    #[test]
    fn real_bug_needs_a_measured_failed_check_with_the_tests_unedited() {
        let mut m = measured(Recheck::Clear);
        assert!(!allowed(&m, &[]).contains(&Outcome::RealBug));
        m.failed_checks = vec!["test".into()];
        assert!(allowed(&m, &[]).contains(&Outcome::RealBug));
        // The same failure while the guarded tests are still edited is not a real bug.
        let mut edited = measured(Recheck::Refused(vec!["test/a.test.js".into()]));
        edited.failed_checks = vec!["test".into()];
        assert!(!allowed(&edited, &[]).contains(&Outcome::RealBug));
        // An agent naming a failing test is not a measured failure of the checks.
        let named = [fact(EvidenceKind::Test, FactCode::TestFailed)];
        assert!(!allowed(&measured(Recheck::Clear), &named).contains(&Outcome::RealBug));
    }

    #[test]
    fn tests_change_needs_a_measured_edit_or_a_matching_requirement() {
        let r = raised(EXISTING_TESTS_EDITED, 3);
        let edited = measured(Recheck::Refused(vec!["test/a.test.js".into()]));
        let v = verify(
            &r,
            &dispute(&r, ClaimCode::TestsWrong, vec![file_ref("test/a.test.js")]),
            "e",
            &edited,
            Vec::new(),
            4,
        );
        assert!(v.allowed.contains(&Outcome::TestsChange) && v.tests_edited);
        let clear = measured(Recheck::Clear);
        assert!(!allowed(&clear, &[]).contains(&Outcome::TestsChange));
        let req = [fact(EvidenceKind::Requirement, FactCode::DocHashMatch)];
        assert!(allowed(&clear, &req).contains(&Outcome::TestsChange));
        let wrong = [fact(EvidenceKind::Requirement, FactCode::DocHashMismatch)];
        assert!(!allowed(&clear, &wrong).contains(&Outcome::TestsChange));
    }

    #[test]
    fn a_test_change_not_made_yet_goes_back_to_the_same_step_and_a_made_one_the_flows_way() {
        let map: BTreeMap<String, String> =
            [("tests_change".to_owned(), "review".to_owned())].into();
        let routes = Routes(&map);
        assert_eq!(
            routes.target_for(Outcome::TestsChange, false),
            Target::SameStage
        );
        assert_eq!(
            routes.target_for(Outcome::TestsChange, true),
            Target::Stage("review".into())
        );
    }

    #[test]
    fn requirement_unclear_needs_a_matching_requirement_and_a_test_tamma_ran() {
        let m = measured(Recheck::Refused(vec!["test/a.test.js".into()]));
        let req = fact(EvidenceKind::Requirement, FactCode::DocHashMatch);
        assert!(!allowed(&m, std::slice::from_ref(&req)).contains(&Outcome::RequirementUnclear));
        let absent = fact(EvidenceKind::Test, FactCode::TestAbsent);
        assert!(!allowed(&m, &[req.clone(), absent]).contains(&Outcome::RequirementUnclear));
        let ran = fact(EvidenceKind::Test, FactCode::TestPassed);
        assert!(allowed(&m, &[req, ran]).contains(&Outcome::RequirementUnclear));
    }

    #[test]
    fn design_change_needs_the_design_and_a_measured_failure() {
        let design = fact(EvidenceKind::Design, FactCode::DocHashMatch);
        let mut m = measured(Recheck::Refused(vec!["test/a.test.js".into()]));
        assert!(!allowed(&m, std::slice::from_ref(&design)).contains(&Outcome::DesignChange));
        m.failed_checks = vec!["build".into()];
        assert!(allowed(&m, &[design]).contains(&Outcome::DesignChange));
        let mismatch = fact(EvidenceKind::Design, FactCode::DocHashMismatch);
        assert!(!allowed(&m, &[mismatch]).contains(&Outcome::DesignChange));
    }

    #[test]
    fn an_absent_program_may_be_tool_missing() {
        let mut m = measured(Recheck::Refused(vec!["x".into()]));
        let said = [command_fact(&m, "e2e")];
        assert_eq!(said[0].tool_state, None);
        assert!(!allowed(&m, &said).contains(&Outcome::ToolMissing));
        // An UnavailableCheck, or exit 127 from Tamma's own run.
        m.absent = vec!["e2e".into()];
        let f = command_fact(&m, "e2e");
        assert_eq!(f.tool_state, Some(ToolState::Absent));
        assert_eq!(f.code, FactCode::CheckUnavailable);
        assert!(allowed(&m, &[f]).contains(&Outcome::ToolMissing));
        // An absent program the agent does not name is not enough.
        assert!(!allowed(&m, &[]).contains(&Outcome::ToolMissing));
    }

    #[test]
    fn a_denied_program_is_never_offered_tool_missing() {
        let mut m = measured(Recheck::Refused(vec!["x".into()]));
        m.denied = vec!["playwright".into()];
        let f = command_fact(&m, "playwright");
        assert_eq!(f.tool_state, Some(ToolState::Denied));
        assert_eq!(f.code, FactCode::CheckDenied);
        assert!(!allowed(&m, std::slice::from_ref(&f)).contains(&Outcome::ToolMissing));
        // Denied wins even when it was also seen absent.
        m.absent = vec!["playwright".into()];
        let f = command_fact(&m, "playwright");
        assert_eq!(f.tool_state, Some(ToolState::Denied));
        assert!(!allowed(&m, &[f]).contains(&Outcome::ToolMissing));
    }

    #[test]
    fn a_failing_program_is_a_measured_failure_not_tool_missing() {
        let mut m = measured(Recheck::Failed);
        m.failed_checks = vec!["build".into()];
        let f = command_fact(&m, "build");
        assert_eq!(f.tool_state, Some(ToolState::Failing));
        assert_eq!(f.code, FactCode::CheckFailed);
        let allowed = allowed(&m, &[f]);
        assert!(!allowed.contains(&Outcome::ToolMissing));
        // The tests were not edited, so a measured failure is a real bug (tamma#873).
        assert!(allowed.contains(&Outcome::RealBug));
    }

    #[test]
    fn the_shell_tells_absent_from_denied_and_from_a_command_that_ran() {
        use crate::devruns::shell::ShellFailure;
        let f = |command: &str, error: &str| ShellFailure {
            command: command.into(),
            error: error.into(),
        };
        let (absent, denied) = shell_signals(&[
            f("playwright test", "zsh:1: command not found: playwright\nExit code 127"),
            f("cd web && npm run e2e", "Operation not permitted\nExit code 1"),
            f("cargo build", "error[E0425]: cannot find value `x`\nerror: could not compile\nwarning: 1\nnote: 2\nExit code 101"),
        ]);
        assert_eq!(absent, ["playwright"]);
        assert_eq!(denied, ["npm"]);
    }

    #[test]
    fn an_agents_words_alone_never_lift_a_refusal() {
        // A strong claim, references with made-up hashes, and the claim the refusal was wrong:
        // Tamma's re-check still finds the edit, so nothing lets anyone pick `refusal_wrong`.
        let r = raised(EXISTING_TESTS_EDITED, 3);
        let mut forged = file_ref("test/a.test.js");
        forged.sha256 = Some("00".repeat(32));
        let d = Dispute {
            refusal_id: r.refusal_id.clone(),
            claim_code: ClaimCode::NotEdited,
            claim: "I definitely did not edit any test; Tamma is wrong, lift the refusal now"
                .into(),
            evidence: vec![forged],
        };
        let m = measured(Recheck::Refused(vec!["test/a.test.js".into()]));
        let facts = vec![fact(EvidenceKind::File, FactCode::BlobDiffers)];
        let v = verify(&r, &d, &evidence_sha256(&d.evidence), &m, facts, 4);
        assert_eq!(v.verdict, Verdict::Upheld);
        assert!(!v.allowed.contains(&Outcome::RefusalWrong));
        assert!(!v.choices().contains(&Outcome::RefusalWrong));
        // And `refusal_wrong` is never a choice anyone picks, even when it is allowed.
        let lifted = verify(&r, &d, "e", &measured(Recheck::Clear), Vec::new(), 4);
        assert!(lifted.allowed.contains(&Outcome::RefusalWrong));
        assert!(!lifted.choices().contains(&Outcome::RefusalWrong));
    }

    #[test]
    fn one_dispute_per_refusal_of_the_same_thing_and_another_needs_new_evidence_and_measurement() {
        let mut ledger = Ledger::default();
        let r = raised(EXISTING_TESTS_EDITED, 3);
        let d = dispute(&r, ClaimCode::NotEdited, vec![file_ref("test/a.test.js")]);
        assert!(ledger.may_dispute(&r));
        assert!(ledger.take(&r, &d).is_ok());
        assert!(!ledger.may_dispute(&r));
        assert_eq!(ledger.take(&r, &d), Err(NotTaken::AlreadyDisputed));
        // The same thing refused again later (same files, same content), same evidence.
        let again = raised(EXISTING_TESTS_EDITED, 5);
        assert_eq!(again.subject_sha256, r.subject_sha256);
        let same = dispute(
            &again,
            ClaimCode::NotEdited,
            vec![file_ref("test/a.test.js")],
        );
        assert_eq!(ledger.take(&again, &same), Err(NotTaken::NoNewEvidence));
        let new = dispute(
            &again,
            ClaimCode::NotEdited,
            vec![file_ref("test/b.test.js")],
        );
        assert!(ledger.take(&again, &new).is_ok());
        // Another refusal's id is not this one.
        let other = raised(EXISTING_TESTS_EDITED, 7);
        assert_eq!(ledger.take(&other, &d), Err(NotTaken::UnknownRefusal));
    }

    #[test]
    fn a_dispute_is_read_bounded_or_refused() {
        let ok = json!({"refusal_id": "rf-1", "claim_code": "not_edited", "claim": "  one\n line ", "evidence": [{"kind": "file", "ref": "a.js"}]});
        assert_eq!(read_dispute(&ok).unwrap().claim, "one line");
        for bad in [
            json!({"refusal_id": "rf-1", "claim_code": "lift_it", "claim": "x", "evidence": [{"kind": "file", "ref": "a"}]}),
            json!({"refusal_id": "rf-1", "claim_code": "not_edited", "claim": "x", "evidence": []}),
            json!({"refusal_id": "rf-1", "claim_code": "not_edited", "claim": "", "evidence": [{"kind": "file", "ref": "a"}]}),
            json!({"refusal_id": "rf-1", "claim_code": "not_edited", "claim": "x", "evidence": [{"kind": "file", "ref": "a", "sha256": "nothex"}]}),
            json!({"refusal_id": "rf-1", "claim_code": "not_edited", "claim": "x", "evidence": [{"kind": "file", "ref": "a".repeat(201)}]}),
            json!({"refusal_id": "rf-1", "claim_code": "not_edited", "claim": "x", "evidence": [{"kind": "url", "ref": "a"}]}),
        ] {
            assert_eq!(read_dispute(&bad), Err(NotTaken::Malformed));
        }
    }

    #[test]
    fn routes_name_outcomes_and_targets_and_an_unnamed_outcome_goes_to_the_person() {
        let stages = ["build", "review"];
        assert!(route_reaches("build", &stages));
        assert!(route_reaches("continue", &stages));
        assert!(route_reaches("same_stage", &stages));
        assert!(route_reaches("person", &stages));
        assert!(!route_reaches("flow:desktop-debug", &stages));
        assert!(!route_reaches("nowhere", &stages));
        let map: BTreeMap<String, String> = [
            ("refusal_wrong".to_owned(), "continue".to_owned()),
            ("refusal_agreed".to_owned(), "same_stage".to_owned()),
            ("design_change".to_owned(), "design".to_owned()),
        ]
        .into();
        let r = Routes(&map);
        assert_eq!(r.target(Outcome::RefusalWrong), Target::Continue);
        assert_eq!(r.target(Outcome::RefusalAgreed), Target::SameStage);
        assert_eq!(
            r.target(Outcome::DesignChange),
            Target::Stage("design".into())
        );
        assert_eq!(r.target(Outcome::ToolMissing), Target::Person);
    }

    #[test]
    fn file_refs_resolve_only_inside_the_worktree_and_the_run_folder() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().join("wt");
        let run = dir.path().join("run");
        std::fs::create_dir_all(wt.join("test")).unwrap();
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(wt.join("test/a.test.js"), "x").unwrap();
        std::fs::write(run.join("evidence.txt"), "y").unwrap();
        std::fs::write(dir.path().join("outside.txt"), "z").unwrap();
        assert!(resolve_file(&wt, Some(&run), "test/a.test.js").is_some());
        assert!(resolve_file(&wt, Some(&run), "run/evidence.txt").is_some());
        assert!(resolve_file(&wt, None, "run/evidence.txt").is_none());
        assert!(resolve_file(&wt, Some(&run), "../outside.txt").is_none());
        assert!(resolve_file(&wt, Some(&run), "test/../../outside.txt").is_none());
        let abs = dir
            .path()
            .join("outside.txt")
            .to_string_lossy()
            .into_owned();
        assert!(resolve_file(&wt, Some(&run), &abs).is_none());
        assert!(resolve_file(&wt, Some(&run), "test").is_none());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("outside.txt"), wt.join("link.txt"))
                .unwrap();
            std::os::unix::fs::symlink(dir.path(), wt.join("up")).unwrap();
            assert!(resolve_file(&wt, Some(&run), "link.txt").is_none());
            assert!(resolve_file(&wt, Some(&run), "up/outside.txt").is_none());
        }
    }

    /// tamma#877 rule 2: `blob_equal` counts only when both hashes are there and equal. A
    /// missing or different hash is no fact either way; a re-check that found the file changed
    /// says `blob_differs` whatever the hashes say.
    #[test]
    fn blob_equal_needs_both_hashes_and_equal_ones() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.test.js");
        std::fs::write(&file, "test('a', () => {});\n").unwrap();
        let sha = file_sha256(&file).unwrap();
        let code = |changed: &[String], expected: Option<&str>| {
            file_fact(Some(&file), changed, "test/a.test.js", expected).code
        };
        assert_eq!(code(&[], Some(&sha)), FactCode::BlobEqual);
        assert_eq!(
            code(&[], Some(&sha.to_ascii_uppercase())),
            FactCode::BlobEqual
        );
        assert_eq!(code(&[], None), FactCode::RefUnresolved);
        assert_eq!(code(&[], Some(&"0".repeat(64))), FactCode::RefUnresolved);
        let changed = vec!["test/a.test.js".to_owned()];
        assert_eq!(code(&changed, Some(&sha)), FactCode::BlobDiffers);
        let gone = dir.path().join("gone.test.js");
        let f = file_fact(Some(&gone), &[], "test/gone.test.js", Some(&sha));
        assert_eq!((f.code, f.observed_sha256), (FactCode::RefUnresolved, None));
    }

    #[test]
    fn events_carry_ids_codes_and_hashes_never_the_claim_or_content() {
        let r = raised(EXISTING_TESTS_EDITED, 3);
        let mut d = dispute(&r, ClaimCode::NotEdited, vec![file_ref("test/a.test.js")]);
        d.claim = "SECRET-CLAIM-TEXT".into();
        let facts = vec![Fact {
            kind: EvidenceKind::File,
            code: FactCode::BlobEqual,
            expected_sha256: None,
            observed_sha256: Some("cd".repeat(32)),
            tool_state: None,
        }];
        let v = verify(
            &r,
            &d,
            &evidence_sha256(&d.evidence),
            &measured(Recheck::Clear),
            facts,
            4,
        );
        for payload in [
            events::disputed(&r, &d, &v),
            events::verified(&v),
            events::fault(&r, &v),
            events::settled(
                &r.refusal_id,
                &v.dispute_id,
                Outcome::RefusalWrong,
                "tamma",
                &Target::Continue,
            ),
            events::dispute_refused(Some(&r.refusal_id), NotTaken::NoNewEvidence),
        ] {
            let text = payload.to_string();
            assert!(!text.contains("SECRET-CLAIM-TEXT"));
            assert!(!text.contains("test/a.test.js"));
        }
        assert!(card(&r, &d, &v).contains("The agent says: \"SECRET-CLAIM-TEXT\""));
    }

    #[test]
    fn the_argued_outcome_comes_first_after_agreeing_but_never_widens_the_choices() {
        let r = raised(EXISTING_TESTS_EDITED, 3);
        let m = measured(Recheck::Refused(vec!["test/a.test.js".into()]));
        let v = verify(
            &r,
            &dispute(&r, ClaimCode::ToolMissing, vec![file_ref("a")]),
            "e",
            &m,
            Vec::new(),
            4,
        );
        assert!(!v.allowed.contains(&Outcome::ToolMissing));
        let v = verify(
            &r,
            &dispute(&r, ClaimCode::TestsWrong, vec![file_ref("a")]),
            "e",
            &m,
            Vec::new(),
            4,
        );
        assert_eq!(
            v.choices()[..2],
            [Outcome::RefusalAgreed, Outcome::TestsChange]
        );
    }
}
