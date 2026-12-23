//! Engine 8 in the driver: a step's declared report read from its JSON reply (with one
//! repair turn), and the hashes it locks or matches, computed by the app from saved output.
//! See [`crate::step_output`] for the primitives and the contract they follow.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use zeroize::Zeroizing;

use super::{empty_failed_receipt, CallOutcome, CallStatus, ExactCallExecutor, StepContext};
use crate::fill::LocalStageOutput;
use crate::protocol::{ExactCall, ReceiptStatus, StepDirective, StepReceipt};
use crate::step_output::{self, HashRule, Judged, OutputContract};

/// `(run_id, hash name)` -> the stage whose saved output the hash is of.
pub(super) type HashLocks = Arc<Mutex<HashMap<(String, String), String>>>;

/// Engine 8 for one step: its `output.report` contract and its `hash` rule as the directive
/// declares them, and the hash a `match` step found just before it ran.
pub(super) struct Engine8 {
    pub(super) contract: Option<OutputContract>,
    /// `lock`: the hash name the step's saved output is kept under.
    lock: Option<String>,
    /// `match`: the hash name, and the app's hash of the locking stage's saved output,
    /// recomputed just before the step.
    matched: Option<(String, String)>,
}

/// The app's own hash of `stage_id`'s saved output in `run_id`, when it is there whole.
fn saved_output_hash(exec: &dyn ExactCallExecutor, run_id: &str, stage_id: &str) -> Option<String> {
    match exec.local_stage_output(run_id, stage_id) {
        LocalStageOutput::Present(text) => Some(step_output::output_hash(&text)),
        LocalStageOutput::Missing | LocalStageOutput::Truncated => None,
    }
}

/// Adds a closed reason to the receipt's notes, once.
fn add_note(receipt: &mut StepReceipt, code: &str) {
    match &mut receipt.notes {
        Some(n) if n.split("; ").any(|c| c == code) => {}
        Some(n) => {
            n.push_str("; ");
            n.push_str(code);
        }
        None => receipt.notes = Some(code.to_owned()),
    }
}

impl Engine8 {
    /// Reads the declarations. A `match` step whose locked output cannot be read, or no longer
    /// hashes to the cell's kept value, does not run: its receipt is returned instead (with
    /// the recomputed hash, so the cell fires `hash_changed`).
    pub(super) fn before(
        exec: &dyn ExactCallExecutor,
        run_id: &str,
        directive: &StepDirective,
        locks: &HashLocks,
    ) -> Result<Self, Box<StepReceipt>> {
        let refused = |note: &str| {
            let mut r = empty_failed_receipt(None, None);
            r.notes = Some(note.to_owned());
            Box::new(r)
        };
        let contract = OutputContract::of(directive).map_err(|_| refused("output_invalid"))?;
        let (lock, matched) = match HashRule::of(directive).map_err(|_| refused("hash_missing"))? {
            None => (None, None),
            Some(HashRule::Lock(name)) => (Some(name), None),
            Some(HashRule::Match { name, sha256 }) => {
                let locked_by = locks
                    .lock()
                    .ok()
                    .and_then(|g| g.get(&(run_id.to_owned(), name.clone())).cloned());
                let Some(now) = locked_by.and_then(|stage| saved_output_hash(exec, run_id, &stage))
                else {
                    return Err(refused("hash_missing"));
                };
                if now != sha256 {
                    let mut r = refused("hash_changed");
                    r.hashes.insert(name, now);
                    return Err(r);
                }
                (None, Some((name, now)))
            }
        };
        Ok(Engine8 {
            contract,
            lock,
            matched,
        })
    }

    /// The reply format the step's brief gets for the values its reply must give.
    pub(super) fn reply_format(&self, directive: &StepDirective) -> Option<String> {
        let computed: Vec<String> = directive.expects_review_progress().into_iter().collect();
        self.contract.as_ref()?.reply_format(&computed)
    }

    /// Fills the receipt's `sha256` report fields and its `hashes` with the app's own hashes,
    /// and records a lock. `report_fits` is what the step's reply gave (`None` when no turn
    /// replied: the report is then only what the app computed). A report that does not fit
    /// leaves the receipt without a report, so the cell judges it `output_invalid`.
    pub(super) fn after(
        &self,
        receipt: &mut StepReceipt,
        exec: &dyn ExactCallExecutor,
        run_id: &str,
        stage_id: &str,
        report_fits: Option<bool>,
        locks: &HashLocks,
    ) {
        let succeeded = receipt.status == ReceiptStatus::Succeeded;
        let mut saved: Option<Option<String>> = None;
        let mut saved_hash = || {
            saved
                .get_or_insert_with(|| saved_output_hash(exec, run_id, stage_id))
                .clone()
        };
        let mut fits = true;
        if let Some(contract) = &self.contract {
            let judged = match report_fits {
                Some(fits) => fits,
                None => match contract.judge("", &receipt.report) {
                    Judged::Fits(report) => {
                        receipt.report = report;
                        true
                    }
                    Judged::Repair(_) | Judged::Invalid => false,
                },
            };
            fits = judged
                && contract
                    .fill_hashes(&mut receipt.report, saved_hash().as_deref())
                    .is_ok();
            if !fits && succeeded {
                receipt.report.clear();
                add_note(receipt, "output_invalid");
            }
        }
        if let Some(name) = self.lock.as_ref().filter(|_| succeeded && fits) {
            match saved_hash() {
                Some(sha) => {
                    receipt.hashes.insert(name.clone(), sha);
                    if let Ok(mut g) = locks.lock() {
                        g.insert((run_id.to_owned(), name.clone()), stage_id.to_owned());
                    }
                }
                None => add_note(receipt, "hash_missing"),
            }
        }
        if let Some((name, sha)) = &self.matched {
            receipt.hashes.insert(name.clone(), sha.clone());
        }
    }
}

/// Engine 8: reads a provider turn's declared report from its JSON reply. When it does not
/// fit, the turn runs once more with a note naming each problem. Returns the outcome and
/// whether its report fits.
pub(super) fn report_from_reply(
    exec: &dyn ExactCallExecutor,
    ctx: &StepContext<'_>,
    call: &ExactCall,
    contract: &OutputContract,
    mut o: CallOutcome,
) -> (CallOutcome, bool) {
    let mut repaired = false;
    loop {
        if o.status != CallStatus::Succeeded {
            return (o, false);
        }
        let reply = Zeroizing::new(
            o.artifacts
                .first()
                .map(|a| String::from_utf8_lossy(&a.bytes).into_owned())
                .unwrap_or_default(),
        );
        match contract.judge(&reply, &o.report) {
            Judged::Fits(report) => {
                o.result = contract.result(&report).or(o.result.take());
                o.report = report;
                return (o, true);
            }
            Judged::Repair(problems) if !repaired => {
                repaired = true;
                let mut directive = ctx.directive.clone();
                directive
                    .compiled_brief
                    .push_str(&step_output::repair_note(&problems));
                let repair = StepContext {
                    run_id: ctx.run_id,
                    depth: ctx.depth,
                    directive: &directive,
                    cancel: ctx.cancel,
                };
                o = exec.execute(&repair, call);
            }
            Judged::Repair(_) | Judged::Invalid => {
                o.report.clear();
                o.note.get_or_insert_with(|| "output_invalid".to_owned());
                return (o, false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::Artifact;
    use crate::protocol::{DocumentKind, ModelTier, ReportValue, Role};
    use serde_json::{json, Value};

    /// Saved outputs by stage, and the replies its turns give, in order.
    #[derive(Default)]
    struct Fake {
        saved: HashMap<String, LocalStageOutput>,
        replies: Mutex<Vec<&'static str>>,
        briefs: Mutex<Vec<String>>,
    }

    impl ExactCallExecutor for Fake {
        fn execute(&self, ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
            self.briefs
                .lock()
                .unwrap()
                .push(ctx.directive.compiled_brief.clone());
            let reply = self.replies.lock().unwrap().remove(0);
            CallOutcome {
                artifacts: vec![Artifact {
                    kind: DocumentKind::Plan,
                    bytes: Zeroizing::new(reply.as_bytes().to_vec()),
                    summary: "turn".into(),
                }],
                ..Default::default()
            }
        }

        fn local_stage_output(&self, _run_id: &str, stage_id: &str) -> LocalStageOutput {
            self.saved
                .get(stage_id)
                .cloned()
                .unwrap_or(LocalStageOutput::Missing)
        }
    }

    fn directive(output: Option<Value>, hash: Option<Value>) -> StepDirective {
        let mut d: StepDirective = serde_json::from_value(json!({
            "step_id": "s", "step_seq": 1, "stage_id": "draft", "pack_version": "p",
            "workflow_version": "1", "role": "planner", "compiled_brief": "brief",
            "acceptance_checks": [], "max_retries": 0, "directive_hash": "0",
            "expires_at_ms": 0, "watermark_id": "w",
        }))
        .unwrap();
        d.output = output;
        d.hash = hash;
        d
    }

    fn succeeded() -> StepReceipt {
        let mut r = empty_failed_receipt(None, None);
        r.status = ReceiptStatus::Succeeded;
        r
    }

    fn turn() -> ExactCall {
        ExactCall::ProviderTurn {
            role: Role::Planner,
            tier: ModelTier::Balanced,
            allowed_tools: Vec::new(),
            max_turns: None,
            timeout_ms: None,
            skill: None,
        }
    }

    #[test]
    fn malformed_declarations_refuse_the_step_before_it_runs() {
        let fake = Fake::default();
        let locks = HashLocks::default();
        let bad_output = directive(Some(json!({"report": {"a": {"text": true}}})), None);
        let r = Engine8::before(&fake, "run", &bad_output, &locks)
            .err()
            .unwrap();
        assert_eq!(
            (r.status, r.notes.as_deref()),
            (ReceiptStatus::Failed, Some("output_invalid"))
        );
        let bad_hash = directive(None, Some(json!({"lock": "Not An Id"})));
        let r = Engine8::before(&fake, "run", &bad_hash, &locks)
            .err()
            .unwrap();
        assert_eq!(r.notes.as_deref(), Some("hash_missing"));
    }

    #[test]
    fn a_match_without_a_readable_lock_does_not_run() {
        let sha = step_output::output_hash("draft text");
        let m = directive(None, Some(json!({"match": "proposal", "sha256": sha})));
        let locks = HashLocks::default();
        let mut fake = Fake::default();
        // Nothing locked `proposal` in this run.
        let r = Engine8::before(&fake, "run", &m, &locks).err().unwrap();
        assert_eq!(r.notes.as_deref(), Some("hash_missing"));
        assert!(r.hashes.is_empty());
        // Locked, but the saved output was cut when stored: it cannot be hashed whole.
        locks
            .lock()
            .unwrap()
            .insert(("run".into(), "proposal".into()), "draft".into());
        fake.saved
            .insert("draft".into(), LocalStageOutput::Truncated);
        let r = Engine8::before(&fake, "run", &m, &locks).err().unwrap();
        assert_eq!(r.notes.as_deref(), Some("hash_missing"));
        // Another run never sees this run's lock.
        fake.saved.insert(
            "draft".into(),
            LocalStageOutput::Present("draft text".into()),
        );
        assert!(Engine8::before(&fake, "other-run", &m, &locks).is_err());
        let e = Engine8::before(&fake, "run", &m, &locks).ok().unwrap();
        assert_eq!(e.matched, Some(("proposal".to_owned(), sha.clone())));
        // The step's receipt carries that recomputed hash, whatever its status.
        let mut r = empty_failed_receipt(None, None);
        e.after(&mut r, &fake, "run", "apply", None, &locks);
        assert_eq!(r.hashes.get("proposal"), Some(&sha));
    }

    #[test]
    fn a_lock_without_saved_output_reports_no_hash() {
        let d = directive(None, Some(json!({"lock": "proposal"})));
        let locks = HashLocks::default();
        let fake = Fake::default();
        let e = Engine8::before(&fake, "run", &d, &locks).ok().unwrap();
        assert_eq!(e.reply_format(&d), None);
        let mut r = succeeded();
        e.after(&mut r, &fake, "run", "draft", None, &locks);
        assert!(r.hashes.is_empty());
        assert_eq!(r.notes.as_deref(), Some("hash_missing"));
        assert!(locks.lock().unwrap().is_empty());
        // A failed step locks nothing and says nothing more.
        let mut failed = empty_failed_receipt(None, None);
        e.after(&mut failed, &fake, "run", "draft", None, &locks);
        assert!(failed.hashes.is_empty() && failed.notes.is_none());
    }

    #[test]
    fn an_app_computed_report_and_sha256_fields_need_no_reply() {
        let d = directive(
            Some(
                json!({"report": {"outcome": {"enum": ["no-remote", "pushed"]},
                                   "digest": {"sha256": true}}}),
            ),
            Some(json!({"lock": "proposal"})),
        );
        let locks = HashLocks::default();
        let mut fake = Fake::default();
        fake.saved
            .insert("draft".into(), LocalStageOutput::Present("saved".into()));
        let e = Engine8::before(&fake, "run", &d, &locks).ok().unwrap();
        let sha = step_output::output_hash("saved");
        // No turn replied: the report is what the app put there, and the hashes are its own.
        let mut r = succeeded();
        r.report
            .insert("outcome".into(), ReportValue::Text("no-remote".into()));
        e.after(&mut r, &fake, "run", "draft", None, &locks);
        assert_eq!(
            r.report.get("digest"),
            Some(&ReportValue::Text(sha.clone()))
        );
        assert_eq!(r.hashes.get("proposal"), Some(&sha));
        assert!(r.notes.is_none());
        assert_eq!(
            locks
                .lock()
                .unwrap()
                .get(&("run".into(), "proposal".into())),
            Some(&"draft".to_owned())
        );
        // Without the app's value the report does not fit: no report, no lock.
        let mut missing = succeeded();
        missing.notes = Some("step.failed".into());
        e.after(&mut missing, &fake, "run", "draft", None, &locks);
        assert!(missing.report.is_empty() && missing.hashes.is_empty());
        assert_eq!(
            missing.notes.as_deref(),
            Some("step.failed; output_invalid")
        );
        // A sha256 field needs a saved output to hash.
        let mut unsaved = succeeded();
        unsaved
            .report
            .insert("outcome".into(), ReportValue::Text("pushed".into()));
        e.after(&mut unsaved, &Fake::default(), "run", "draft", None, &locks);
        assert!(unsaved.report.is_empty());
        assert_eq!(unsaved.notes.as_deref(), Some("output_invalid"));
    }

    #[test]
    fn an_app_computed_report_names_its_result_and_an_invalid_one_names_none() {
        let d = directive(
            Some(json!({"report": {"outcome": {"enum": ["no-remote", "pushed"]}},
                        "result_from": "outcome"})),
            None,
        );
        let locks = HashLocks::default();
        let fake = Fake::default();
        let e = Engine8::before(&fake, "run", &d, &locks).ok().unwrap();
        // A non-provider step (git-commit-push's push without a remote) reports `outcome`.
        let mut r = succeeded();
        r.report
            .insert("outcome".into(), ReportValue::Text("no-remote".into()));
        e.after(&mut r, &fake, "run", "push", None, &locks);
        assert_eq!(r.result.as_deref(), Some("no-remote"));
        // With `result_from`, the receipt's result is that field or nothing: an executor's
        // own result never goes with a report that does not fit.
        let mut wrong = succeeded();
        wrong.result = Some("pushed".into());
        wrong
            .report
            .insert("outcome".into(), ReportValue::Text("rebased".into()));
        e.after(&mut wrong, &fake, "run", "push", None, &locks);
        assert!(wrong.report.is_empty());
        assert_eq!(wrong.result, None);
        let mut other = succeeded();
        other.result = Some("pushed".into());
        other
            .report
            .insert("outcome".into(), ReportValue::Text("no-remote".into()));
        e.after(&mut other, &fake, "run", "push", None, &locks);
        assert_eq!(other.result.as_deref(), Some("no-remote"));
    }

    #[test]
    fn a_reply_gets_one_repair_turn_and_a_failed_turn_reports_nothing() {
        let d = directive(
            Some(json!({"report": {"verdict": {"enum": ["good", "poor"]}},
                        "result_from": "verdict"})),
            None,
        );
        let contract = OutputContract::of(&d).unwrap().unwrap();
        let cancel = tokio_util::sync::CancellationToken::new();
        let ctx = StepContext {
            run_id: "run",
            depth: 0,
            directive: &d,
            cancel: &cancel,
        };
        let fake = Fake {
            replies: Mutex::new(vec![r#"{"verdict": "great"}"#, r#"{"verdict": "poor"}"#]),
            ..Default::default()
        };
        let first = fake.execute(&ctx, &turn());
        let (o, fits) = report_from_reply(&fake, &ctx, &turn(), &contract, first);
        assert!(fits);
        assert_eq!(o.result.as_deref(), Some("poor"));
        let briefs = fake.briefs.lock().unwrap().clone();
        assert_eq!(briefs.len(), 2);
        assert!(briefs[1].starts_with("brief") && briefs[1].contains("\"verdict\" must be one of"));

        let failed = CallOutcome::failed("provider_turn.failed");
        let (o, fits) = report_from_reply(&fake, &ctx, &turn(), &contract, failed);
        assert!(!fits);
        assert_eq!(o.note.as_deref(), Some("provider_turn.failed"));
    }
}
