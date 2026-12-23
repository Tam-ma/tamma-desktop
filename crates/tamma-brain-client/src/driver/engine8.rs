//! Engine 8 in the driver: a step's declared report read from its JSON reply (with one
//! repair turn), and the hashes it locks or matches, computed by the app from saved output.
//! See [`crate::step_output`] for the primitives and the contract they follow.

use zeroize::Zeroizing;

use super::{empty_failed_receipt, CallOutcome, CallStatus, ExactCallExecutor, StepContext};
use crate::fill::LocalStageOutput;
use crate::protocol::{
    file_issue, ExactCall, ReceiptStatus, StagePromptPart, StepDirective, StepReceipt,
};
use crate::step_output::{self, HashRule, Judged, OutputContract};

/// A `match` step's hash: its name, the stage that locked it (as the executor keeps it), and
/// the app's hash of that stage's saved output, recomputed just before the step.
struct Matched {
    name: String,
    stage: String,
    sha: String,
}

/// Engine 8 for one step: its `output.report` contract and its `hash` rule as the directive
/// declares them, the hash a `match` step found just before it ran, and how its replies fared.
pub(super) struct Engine8 {
    pub(super) contract: Option<OutputContract>,
    /// `lock`: the hash name the step's saved output is kept under.
    lock: Option<String>,
    matched: Option<Matched>,
    /// `match`: the locking stage's saved output exactly as it was hashed. The step's brief and
    /// params fill from these bytes, never from a second read.
    snapshot: Option<(String, LocalStageOutput)>,
    /// The step's one repair turn is spent.
    repaired: bool,
    /// Whether every reply so far gave a report that fits (`None`: no turn replied).
    report_ok: Option<bool>,
}

/// The app's own hash of `stage_id`'s saved output in `run_id`, and that output, when it is
/// there whole.
fn saved_output(
    exec: &dyn ExactCallExecutor,
    run_id: &str,
    stage_id: &str,
) -> Option<(String, LocalStageOutput)> {
    match exec.local_stage_output(run_id, stage_id) {
        LocalStageOutput::Present(text) => Some((
            step_output::output_hash(&text),
            LocalStageOutput::Present(text),
        )),
        LocalStageOutput::Missing | LocalStageOutput::Truncated => None,
    }
}

/// Appends `text` to the step's brief and, when it carries an engine 13 prompt, to that
/// prompt's step part, which must stay equal to the brief byte for byte.
pub(super) fn append_to_brief(directive: &mut StepDirective, text: &str) {
    directive.compiled_brief.push_str(text);
    if let Some(prompt) = directive.prompt.as_mut() {
        for part in &mut prompt.parts {
            if let StagePromptPart::Step { text: step } = part {
                step.push_str(text);
            }
        }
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
    /// A step this client cannot run under engine 8 yet: a seats or `for_each` step that
    /// declares `output` or `hash`, or any step with `output.local` caps. It is refused before
    /// any call runs (`blocked`, `unsupported`), never run without its declarations.
    pub(super) fn unsupported(directive: &StepDirective) -> Option<StepReceipt> {
        let repeats =
            !directive.seats.is_empty() || directive.pass.is_some() || directive.for_each.is_some();
        let local = directive
            .output
            .as_ref()
            .is_some_and(|o| o.get("local").is_some());
        if !local && !(repeats && (directive.output.is_some() || directive.hash.is_some())) {
            return None;
        }
        let mut r = empty_failed_receipt(None, None);
        r.status = ReceiptStatus::Blocked;
        r.notes = Some(file_issue::UNSUPPORTED.to_owned());
        Some(r)
    }

    /// Reads the declarations. A `match` step whose locked output cannot be read, or no longer
    /// hashes to the cell's kept value, does not run: its receipt is returned instead (with
    /// the recomputed hash, so the cell fires `hash_changed`). The output is read once; the
    /// step fills from [`Self::take_snapshot`].
    pub(super) fn before(
        exec: &dyn ExactCallExecutor,
        run_id: &str,
        directive: &StepDirective,
    ) -> Result<Self, Box<StepReceipt>> {
        let refused = |note: &str| {
            let mut r = empty_failed_receipt(None, None);
            r.notes = Some(note.to_owned());
            Box::new(r)
        };
        let contract = OutputContract::of(directive).map_err(|_| refused("output_invalid"))?;
        let mut e = Engine8 {
            contract,
            lock: None,
            matched: None,
            snapshot: None,
            repaired: false,
            report_ok: None,
        };
        match HashRule::of(directive).map_err(|_| refused("hash_missing"))? {
            None => {}
            Some(HashRule::Lock(name)) => e.lock = Some(name),
            Some(HashRule::Match { name, sha256 }) => {
                let Some((stage, (now, text))) = exec
                    .hash_lock(run_id, &name)
                    .and_then(|stage| saved_output(exec, run_id, &stage).map(|o| (stage, o)))
                else {
                    return Err(refused("hash_missing"));
                };
                if now != sha256 {
                    let mut r = refused("hash_changed");
                    r.hashes.insert(name, now);
                    return Err(r);
                }
                e.snapshot = Some((stage.clone(), text));
                e.matched = Some(Matched {
                    name,
                    stage,
                    sha: now,
                });
            }
        }
        Ok(e)
    }

    /// The locking stage's saved output exactly as the `match` hashed it, for the step's fill.
    pub(super) fn take_snapshot(&mut self) -> Option<(String, LocalStageOutput)> {
        self.snapshot.take()
    }

    /// The reply format the step's brief gets for the values its reply must give.
    pub(super) fn reply_format(&self, directive: &StepDirective) -> Option<String> {
        let computed: Vec<String> = directive.expects_review_progress().into_iter().collect();
        self.contract.as_ref()?.reply_format(&computed)
    }

    /// Recomputes a `match` step's hash before it runs another turn. `Err` names why the turn
    /// must not run: the output changed (the receipt then carries the new hash) or cannot be
    /// read whole (it carries none).
    fn recheck(&mut self, exec: &dyn ExactCallExecutor, run_id: &str) -> Result<(), &'static str> {
        let Some(m) = self.matched.as_mut() else {
            return Ok(());
        };
        match saved_output(exec, run_id, &m.stage) {
            Some((now, _)) if now == m.sha => Ok(()),
            Some((now, _)) => {
                m.sha = now;
                Err("hash_changed")
            }
            None => {
                self.matched = None;
                Err("hash_missing")
            }
        }
    }

    fn reply_fits(&mut self, fits: bool) {
        self.report_ok = Some(self.report_ok.unwrap_or(true) && fits);
    }

    /// Reads a provider turn's declared report from its JSON reply. When it does not fit and
    /// the step's one repair turn is not spent, the turn runs once more with a note naming each
    /// problem (a `match` step rechecks its hash first). Any reply that does not fit makes the
    /// step's report invalid.
    pub(super) fn report_from_reply(
        &mut self,
        exec: &dyn ExactCallExecutor,
        ctx: &StepContext<'_>,
        call: &ExactCall,
        mut o: CallOutcome,
    ) -> CallOutcome {
        let Some(contract) = self.contract.clone() else {
            return o;
        };
        loop {
            if o.status != CallStatus::Succeeded {
                self.reply_fits(false);
                return o;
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
                    self.reply_fits(true);
                    return o;
                }
                Judged::Repair(problems) if !self.repaired => {
                    self.repaired = true;
                    if let Err(code) = self.recheck(exec, ctx.run_id) {
                        o.report.clear();
                        o.status = CallStatus::Failed;
                        o.note = Some(code.to_owned());
                        self.reply_fits(false);
                        return o;
                    }
                    let mut directive = ctx.directive.clone();
                    append_to_brief(&mut directive, &step_output::repair_note(&problems));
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
                    self.reply_fits(false);
                    return o;
                }
            }
        }
    }

    /// Fills the receipt's `sha256` report fields and its `hashes` with the app's own hashes,
    /// and keeps a lock with the run's saved outputs. A report that does not fit (any reply's,
    /// or, when no turn replied, what the app computed) leaves the receipt without a report or
    /// a result, so the cell judges it `output_invalid`. With `result_from`, the result is that
    /// field or nothing.
    pub(super) fn after(
        &self,
        receipt: &mut StepReceipt,
        exec: &dyn ExactCallExecutor,
        run_id: &str,
        stage_id: &str,
    ) {
        let succeeded = receipt.status == ReceiptStatus::Succeeded;
        let mut saved: Option<Option<String>> = None;
        let mut saved_hash = || {
            saved
                .get_or_insert_with(|| saved_output(exec, run_id, stage_id).map(|(sha, _)| sha))
                .clone()
        };
        let mut fits = true;
        if let Some(contract) = &self.contract {
            let judged = match self.report_ok {
                Some(ok) => ok,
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
            if !fits {
                receipt.report.clear();
                if succeeded {
                    add_note(receipt, "output_invalid");
                }
            }
            if contract.result_from.is_some() {
                receipt.result = contract.result(&receipt.report);
            }
        }
        if let Some(name) = self.lock.as_ref().filter(|_| succeeded && fits) {
            match saved_hash() {
                Some(sha) if exec.keep_hash_lock(run_id, name, stage_id).is_ok() => {
                    receipt.hashes.insert(name.clone(), sha);
                }
                _ => add_note(receipt, "hash_missing"),
            }
        }
        if let Some(m) = &self.matched {
            receipt.hashes.insert(m.name.clone(), m.sha.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::Artifact;
    use crate::error::{BrainClientError, BrainResult};
    use crate::protocol::{DocumentKind, ModelTier, ReportValue, Role};
    use serde_json::{json, Value};
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// Saved outputs by stage, the hash locks kept with them, and the replies its turns give,
    /// in order.
    #[derive(Default)]
    struct Fake {
        saved: HashMap<String, LocalStageOutput>,
        locks: Mutex<HashMap<(String, String), String>>,
        /// The store refuses to keep a lock.
        no_store: bool,
        replies: Mutex<Vec<&'static str>>,
        briefs: Mutex<Vec<String>>,
    }

    impl Fake {
        fn locked(&self, run_id: &str, name: &str) -> Option<String> {
            self.hash_lock(run_id, name)
        }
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

        fn keep_hash_lock(&self, run_id: &str, name: &str, stage_id: &str) -> BrainResult<()> {
            if self.no_store {
                return Err(BrainClientError::Local("no store".into()));
            }
            self.locks
                .lock()
                .unwrap()
                .insert((run_id.into(), name.into()), stage_id.into());
            Ok(())
        }

        fn hash_lock(&self, run_id: &str, name: &str) -> Option<String> {
            self.locks
                .lock()
                .unwrap()
                .get(&(run_id.to_owned(), name.to_owned()))
                .cloned()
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
    fn text_added_to_the_brief_goes_to_the_prompts_step_part_too() {
        let mut d = directive(None, None);
        append_to_brief(&mut d, "\nplain");
        assert_eq!(d.compiled_brief, "brief\nplain");
        d.prompt = Some(crate::protocol::StagePrompt {
            parts: vec![
                StagePromptPart::Role {
                    role: "planner".into(),
                    text: "You plan.".into(),
                },
                StagePromptPart::Step {
                    text: d.compiled_brief.clone(),
                },
            ],
        });
        append_to_brief(&mut d, "\nReply format: ...");
        let prompt = d.prompt.as_ref().unwrap();
        assert_eq!(prompt.validate(&d.compiled_brief), Ok(()));
        assert!(matches!(
            &prompt.parts[0],
            StagePromptPart::Role { text, .. } if text == "You plan."
        ));
    }

    #[test]
    fn malformed_declarations_refuse_the_step_before_it_runs() {
        let fake = Fake::default();
        let bad_output = directive(Some(json!({"report": {"a": {"text": true}}})), None);
        let r = Engine8::before(&fake, "run", &bad_output).err().unwrap();
        assert_eq!(
            (r.status, r.notes.as_deref()),
            (ReceiptStatus::Failed, Some("output_invalid"))
        );
        let bad_hash = directive(None, Some(json!({"lock": "Not An Id"})));
        let r = Engine8::before(&fake, "run", &bad_hash).err().unwrap();
        assert_eq!(r.notes.as_deref(), Some("hash_missing"));
    }

    #[test]
    fn a_match_without_a_readable_lock_does_not_run() {
        let sha = step_output::output_hash("draft text");
        let m = directive(None, Some(json!({"match": "proposal", "sha256": sha})));
        let mut fake = Fake::default();
        // Nothing locked `proposal` in this run.
        let r = Engine8::before(&fake, "run", &m).err().unwrap();
        assert_eq!(r.notes.as_deref(), Some("hash_missing"));
        assert!(r.hashes.is_empty());
        // Locked, but the saved output was cut when stored: it cannot be hashed whole.
        fake.keep_hash_lock("run", "proposal", "draft").unwrap();
        fake.saved
            .insert("draft".into(), LocalStageOutput::Truncated);
        let r = Engine8::before(&fake, "run", &m).err().unwrap();
        assert_eq!(r.notes.as_deref(), Some("hash_missing"));
        // Another run never sees this run's lock.
        fake.saved.insert(
            "draft".into(),
            LocalStageOutput::Present("draft text".into()),
        );
        assert!(Engine8::before(&fake, "other-run", &m).is_err());
        let e = Engine8::before(&fake, "run", &m).ok().unwrap();
        let m = e.matched.as_ref().unwrap();
        assert_eq!((m.name.as_str(), m.stage.as_str()), ("proposal", "draft"));
        assert_eq!(m.sha, sha);
        assert_eq!(
            e.snapshot.as_ref().map(|(stage, _)| stage.as_str()),
            Some("draft"),
            "the step fills from the bytes it hashed"
        );
        // The step's receipt carries that recomputed hash, whatever its status.
        let mut r = empty_failed_receipt(None, None);
        e.after(&mut r, &fake, "run", "apply");
        assert_eq!(r.hashes.get("proposal"), Some(&sha));
    }

    #[test]
    fn a_lock_without_saved_output_reports_no_hash() {
        let d = directive(None, Some(json!({"lock": "proposal"})));
        let fake = Fake::default();
        let e = Engine8::before(&fake, "run", &d).ok().unwrap();
        assert_eq!(e.reply_format(&d), None);
        let mut r = succeeded();
        e.after(&mut r, &fake, "run", "draft");
        assert!(r.hashes.is_empty());
        assert_eq!(r.notes.as_deref(), Some("hash_missing"));
        assert_eq!(fake.locked("run", "proposal"), None);
        // A failed step locks nothing and says nothing more.
        let mut failed = empty_failed_receipt(None, None);
        e.after(&mut failed, &fake, "run", "draft");
        assert!(failed.hashes.is_empty() && failed.notes.is_none());
        // A lock the store cannot keep is no lock: no hash for the cell to keep either.
        let mut saved = Fake {
            no_store: true,
            ..Default::default()
        };
        saved
            .saved
            .insert("draft".into(), LocalStageOutput::Present("saved".into()));
        let mut r = succeeded();
        e.after(&mut r, &saved, "run", "draft");
        assert!(r.hashes.is_empty());
        assert_eq!(r.notes.as_deref(), Some("hash_missing"));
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
        let mut fake = Fake::default();
        fake.saved
            .insert("draft".into(), LocalStageOutput::Present("saved".into()));
        let e = Engine8::before(&fake, "run", &d).ok().unwrap();
        let sha = step_output::output_hash("saved");
        // No turn replied: the report is what the app put there, and the hashes are its own.
        let mut r = succeeded();
        r.report
            .insert("outcome".into(), ReportValue::Text("no-remote".into()));
        e.after(&mut r, &fake, "run", "draft");
        assert_eq!(
            r.report.get("digest"),
            Some(&ReportValue::Text(sha.clone()))
        );
        assert_eq!(r.hashes.get("proposal"), Some(&sha));
        assert!(r.notes.is_none());
        assert_eq!(fake.locked("run", "proposal").as_deref(), Some("draft"));
        // Without the app's value the report does not fit: no report, no lock.
        let mut missing = succeeded();
        missing.notes = Some("step.failed".into());
        e.after(&mut missing, &fake, "run", "draft");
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
        e.after(&mut unsaved, &Fake::default(), "run", "draft");
        assert!(unsaved.report.is_empty());
        assert_eq!(unsaved.notes.as_deref(), Some("output_invalid"));
    }

    #[test]
    fn an_app_computed_report_names_its_result_and_an_invalid_one_names_none() {
        let d = directive(
            Some(
                json!({"report": {"outcome": {"enum": ["no-remote", "pushed"]}},
                        "result_from": "outcome"}),
            ),
            None,
        );
        let fake = Fake::default();
        let e = Engine8::before(&fake, "run", &d).ok().unwrap();
        // A non-provider step (git-commit-push's push without a remote) reports `outcome`.
        let mut r = succeeded();
        r.report
            .insert("outcome".into(), ReportValue::Text("no-remote".into()));
        e.after(&mut r, &fake, "run", "push");
        assert_eq!(r.result.as_deref(), Some("no-remote"));
        // With `result_from`, the receipt's result is that field or nothing: an executor's
        // own result never goes with a report that does not fit.
        let mut wrong = succeeded();
        wrong.result = Some("pushed".into());
        wrong
            .report
            .insert("outcome".into(), ReportValue::Text("rebased".into()));
        e.after(&mut wrong, &fake, "run", "push");
        assert!(wrong.report.is_empty());
        assert_eq!(wrong.result, None);
        let mut other = succeeded();
        other.result = Some("pushed".into());
        other
            .report
            .insert("outcome".into(), ReportValue::Text("no-remote".into()));
        e.after(&mut other, &fake, "run", "push");
        assert_eq!(other.result.as_deref(), Some("no-remote"));
    }

    #[test]
    fn a_reply_gets_one_repair_turn_and_a_failed_turn_reports_nothing() {
        let d = directive(
            Some(json!({"report": {"verdict": {"enum": ["good", "poor"]}},
                        "result_from": "verdict"})),
            None,
        );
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
        let mut e = Engine8::before(&fake, "run", &d).ok().unwrap();
        let first = fake.execute(&ctx, &turn());
        let o = e.report_from_reply(&fake, &ctx, &turn(), first);
        assert_eq!(e.report_ok, Some(true));
        assert_eq!(o.result.as_deref(), Some("poor"));
        let briefs = fake.briefs.lock().unwrap().clone();
        assert_eq!(briefs.len(), 2);
        assert!(briefs[1].starts_with("brief") && briefs[1].contains("\"verdict\" must be one of"));

        let failed = CallOutcome::failed("provider_turn.failed");
        let o = e.report_from_reply(&fake, &ctx, &turn(), failed);
        assert_eq!(
            e.report_ok,
            Some(false),
            "a failed turn spoils the step's report"
        );
        assert_eq!(o.note.as_deref(), Some("provider_turn.failed"));
    }
}
