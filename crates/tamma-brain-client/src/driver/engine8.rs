//! Engine 8 in the driver: a step's declared report read from its JSON reply (with the repair
//! turns its flow gives it), and the hashes it locks or matches, computed by the app from
//! saved output. See [`crate::step_output`] for the primitives and the contract they follow.

use zeroize::Zeroizing;

use super::{
    empty_failed_receipt, CallOutcome, CallStatus, ExactCallExecutor, SavedRow, StepContext,
};
use crate::fill::LocalStageOutput;
use crate::protocol::{
    file_issue, ExactCall, ReceiptStatus, StagePromptPart, StepDirective, StepReceipt,
};
use crate::step_output::{self, HashRule, Judged, OutputContract};

/// A `match` step's hash: its name, the saved output that locked it (as the executor keeps
/// it), and the app's hash of that output, recomputed just before the step.
struct Matched {
    name: String,
    row: SavedRow,
    sha: String,
}

/// Engine 8 for one step: its `output` contract and its `hash` rule as the directive
/// declares them, the hash a `match` step found just before it ran, and how its replies fared.
pub(super) struct Engine8 {
    pub(super) contract: Option<OutputContract>,
    /// The declared fields the executor computes itself (never read from a reply).
    computed: Vec<String>,
    step_seq: u32,
    /// `lock`: the hash name the step's saved output is kept under.
    lock: Option<String>,
    matched: Option<Matched>,
    /// `match`: the locking stage's saved output exactly as it was hashed. The step's brief and
    /// params fill from these bytes, never from a second read.
    snapshot: Option<(String, LocalStageOutput)>,
    /// The repair turns the step's replies still have (`output.repair_turns`, in all).
    repairs_left: u8,
    /// Whether every reply so far gave the values the step declares (`None`: no turn replied).
    report_ok: Option<bool>,
    /// The last reply that was read did not fit, and no later one did.
    unfit: bool,
    /// Why the step runs no further call: its report is invalid, or there is nothing to lock.
    stop: Option<&'static str>,
    /// The app's hash of what the step's last turn saved, when a field or the lock needs it and
    /// it is there whole. Read once, at the turn, so the calls after it act on what is reported.
    saved_sha: Option<String>,
    /// The lock is kept, and [`Self::after`] settles it.
    locked: bool,
    /// The role the step's last provider turn ran as: its output is saved under it.
    turn_role: Option<String>,
}

/// The hash of the output saved as `row` in `run_id` as a receipt may carry it, and that output,
/// when it is there whole. The hash is the one the cell holds, `held`, when that is of this output
/// ([`ExactCallExecutor::is_held_hash`]): the cell takes no other for it, and learns nothing from
/// its own. Else it is [`ExactCallExecutor::sent_hash`].
fn saved_output(
    exec: &dyn ExactCallExecutor,
    run_id: &str,
    row: &SavedRow,
    held: Option<&str>,
) -> Option<(String, LocalStageOutput)> {
    match exec.saved_step_output(run_id, row) {
        LocalStageOutput::Present(text) => {
            let own = step_output::output_hash(&text);
            let sha = match held.filter(|held| exec.is_held_hash(run_id, &own, held)) {
                Some(held) => held.to_owned(),
                None => exec.sent_hash(run_id, &own)?,
            };
            Some((sha, LocalStageOutput::Present(text)))
        }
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

/// The notes an executor gives a turn it did not run because a `match` step's locked output
/// changed or cannot be read whole at the time of the turn.
const HASH_NOTES: [&str; 2] = ["hash_changed", "hash_missing"];

impl Engine8 {
    /// A step this client cannot run under engine 8 yet: a seats or `for_each` step that
    /// declares `output` or `hash`, or any step with `output.local` `sections` or `documents`.
    /// It is refused before any call runs (`blocked`, `unsupported`), never run without its
    /// declarations.
    pub(super) fn unsupported(directive: &StepDirective) -> Option<StepReceipt> {
        let repeats =
            !directive.seats.is_empty() || directive.pass.is_some() || directive.for_each.is_some();
        let list = step_output::declared_local_list(directive);
        if let Some(field) = list {
            tracing::warn!(
                stage = %directive.stage_id,
                field,
                "this app cannot check this output.local field; the step does not run"
            );
        }
        if list.is_none() && !(repeats && (directive.output.is_some() || directive.hash.is_some()))
        {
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
        let contract = OutputContract::read(directive).map_err(|why| {
            tracing::warn!(
                stage = %directive.stage_id,
                field = why.field.as_deref(),
                reason = why.reason,
                "the step's output declaration cannot be used; the step does not run"
            );
            exec.on_output_refused(run_id, &directive.stage_id, &why);
            refused("output_invalid")
        })?;
        let mut e = Engine8 {
            repairs_left: contract.as_ref().map_or(0, |c| c.repair_turns),
            contract,
            computed: directive.expects_review_progress().into_iter().collect(),
            step_seq: directive.step_seq,
            lock: None,
            matched: None,
            snapshot: None,
            report_ok: None,
            unfit: false,
            stop: None,
            saved_sha: None,
            locked: false,
            turn_role: None,
        };
        match HashRule::of(directive).map_err(|_| refused("hash_missing"))? {
            None => {}
            Some(HashRule::Lock(name)) => e.lock = Some(name),
            Some(HashRule::Match { name, sha256 }) => {
                let Some((row, (now, text))) = exec.hash_lock(run_id, &name).and_then(|row| {
                    saved_output(exec, run_id, &row, Some(&sha256)).map(|o| (row, o))
                }) else {
                    return Err(refused("hash_missing"));
                };
                if now != sha256 {
                    let mut r = refused("hash_changed");
                    r.hashes.insert(name, now);
                    return Err(r);
                }
                e.snapshot = Some((row.stage_id.clone(), text));
                e.matched = Some(Matched {
                    name,
                    row,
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
    pub(super) fn reply_format(&self) -> Option<String> {
        self.contract.as_ref()?.reply_format(&self.computed)
    }

    /// Recomputes a `match` step's hash. `Err` names why a turn must not run (or did not): the
    /// output changed (the receipt then carries the new hash) or cannot be read whole (it
    /// carries none).
    fn recheck(&mut self, exec: &dyn ExactCallExecutor, run_id: &str) -> Result<(), &'static str> {
        let Some(m) = self.matched.as_mut() else {
            return Ok(());
        };
        match saved_output(exec, run_id, &m.row, Some(&m.sha)) {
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

    /// Whether the step runs no further call: a turn's reply did not fit and has no repair left,
    /// or what the turn saved lacks a local field or cannot be hashed for the report or the lock.
    pub(super) fn stops_calls(&self) -> bool {
        self.stop.is_some()
    }

    fn reply_fits(&mut self) {
        self.report_ok.get_or_insert(true);
    }

    /// The step's report is invalid for `code`, and the turn's outcome says nothing of it but
    /// that: no value and no result of the executor's goes with it.
    fn invalidate(&mut self, o: &mut CallOutcome, code: &'static str) {
        self.report_ok = Some(false);
        self.stop = Some(code);
        o.report.clear();
        o.result = None;
        o.note.get_or_insert_with(|| code.to_owned());
        // The cell has no report to judge then, so the call itself fails.
        if self.contract.as_ref().is_some_and(|c| c.local_only()) {
            o.status = CallStatus::Failed;
        }
    }

    /// Takes a provider turn's outcome: reads its declared report ([`Self::read_reply`]), then
    /// reads once what the turn saved, when the step needs it: a later step reads the local
    /// fields there, not in the reply, and a `sha256` field and the lock, kept here, are its
    /// hash. Output that is not there whole, or without a local field within its caps, or a lock
    /// that cannot be kept, stops the step here, before a later call acts on a step that cannot
    /// count.
    pub(super) fn report_from_reply(
        &mut self,
        exec: &dyn ExactCallExecutor,
        ctx: &StepContext<'_>,
        call: &ExactCall,
        o: CallOutcome,
    ) -> CallOutcome {
        let mut o = self.read_reply(exec, ctx, call, o);
        self.saved_sha = None;
        let contract = self.contract.as_ref();
        let has_local = contract.is_some_and(|c| !c.local.is_empty());
        let report_needs = contract.is_some_and(|c| c.needs_hash());
        if o.status != CallStatus::Succeeded
            || self.stops_calls()
            || !(has_local || report_needs || self.lock.is_some())
        {
            return o;
        }
        let row = self.row(&ctx.directive.stage_id);
        let saved = row
            .as_ref()
            .and_then(|row| saved_output(exec, ctx.run_id, row, None));
        let keeps_local = match (&saved, contract) {
            (Some((_, LocalStageOutput::Present(text))), Some(c)) => c.keeps_local(text),
            _ => !has_local,
        };
        self.saved_sha = saved.map(|(sha, _)| sha);
        if !keeps_local {
            tracing::warn!(
                stage = %ctx.directive.stage_id,
                "the step's local fields are not whole in its saved output"
            );
        }
        if !keeps_local || (self.saved_sha.is_none() && report_needs) {
            self.invalidate(&mut o, "output_invalid");
            return o;
        }
        if let Some(name) = &self.lock {
            let kept = self.saved_sha.is_some()
                && row.is_some_and(|row| exec.keep_hash_lock(ctx.run_id, name, &row).is_ok());
            if kept {
                self.locked = true;
            } else {
                self.stop = Some("hash_missing");
                o.note.get_or_insert_with(|| "hash_missing".to_owned());
            }
        }
        o
    }

    /// The row the step's last turn is saved as, when one ran.
    fn row(&self, stage_id: &str) -> Option<SavedRow> {
        self.turn_role.as_ref().map(|role| SavedRow {
            stage_id: stage_id.to_owned(),
            step_seq: self.step_seq,
            role: role.clone(),
        })
    }

    /// Reads a provider turn's declared report from its JSON reply and holds its local fields to
    /// their caps. When it does not fit and the step has a repair turn left, one more turn
    /// corrects the reply, with a note naming each problem and no tool to repeat the step's
    /// work with ([`ExactCallExecutor::correct_reply`]; a `match` step rechecks its hash first).
    /// Any reply that does not fit makes the step's report invalid; when the step declares only
    /// local fields, the cell has no report to judge, so the call fails here. A turn that did
    /// not succeed is not read: only the values the executor
    /// computed are kept, for the cell to route on. A turn the executor refused because the
    /// locked output changed under it gets the hash recomputed, for the receipt.
    fn read_reply(
        &mut self,
        exec: &dyn ExactCallExecutor,
        ctx: &StepContext<'_>,
        call: &ExactCall,
        mut o: CallOutcome,
    ) -> CallOutcome {
        if let ExactCall::ProviderTurn { role, .. } = call {
            self.turn_role = Some(role.as_str().to_owned());
        }
        let contract = self.contract.clone();
        loop {
            if o.note.as_deref().is_some_and(|n| HASH_NOTES.contains(&n)) {
                if let Err(code) = self.recheck(exec, ctx.run_id) {
                    o.note = Some(code.to_owned());
                }
            }
            let Some(contract) = contract.as_ref() else {
                return o;
            };
            if o.status != CallStatus::Succeeded {
                o.report = contract
                    .computed_values(&o.report, &self.computed)
                    .unwrap_or_default();
                return o;
            }
            let reply = Zeroizing::new(
                o.artifacts
                    .first()
                    .map(|a| String::from_utf8_lossy(&a.bytes).into_owned())
                    .unwrap_or_default(),
            );
            self.unfit = true;
            match contract.judge(&reply, &o.report, &self.computed) {
                Judged::Fits(report) => {
                    self.unfit = false;
                    o.result = contract.result(&report).or(o.result.take());
                    o.report = report;
                    self.reply_fits();
                    return o;
                }
                Judged::Repair(problems) if self.repairs_left > 0 => {
                    self.repairs_left -= 1;
                    if let Err(code) = self.recheck(exec, ctx.run_id) {
                        o.status = CallStatus::Failed;
                        o.note = None;
                        self.invalidate(&mut o, code);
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
                    let Some(corrected) = exec.correct_reply(&repair, call, &reply) else {
                        self.invalidate(&mut o, "output_invalid");
                        return o;
                    };
                    o = corrected;
                }
                Judged::Repair(_) | Judged::Invalid => {
                    self.invalidate(&mut o, "output_invalid");
                    return o;
                }
            }
        }
    }

    /// Whether what a turn that was not read saved (it failed, or it sends the step back) has
    /// every local field within its caps, or there is none to hold to.
    fn saved_fits(
        &self,
        exec: &dyn ExactCallExecutor,
        run_id: &str,
        row: Option<&SavedRow>,
    ) -> bool {
        let Some(contract) = self.contract.as_ref().filter(|c| !c.local.is_empty()) else {
            return true;
        };
        match row.map(|row| exec.saved_step_output(run_id, row)) {
            Some(LocalStageOutput::Present(text)) => contract.keeps_local(&text),
            _ => false,
        }
    }

    /// A step with local fields sends no digest and no length its reply could be found from by
    /// trying texts: each document gets the hash under the run's key and a fixed length. With
    /// `nothing` (the reply does not fit), or without a key, the digest is a fixed one too. The
    /// cell needs both fields, and counts a document only with a length above 0.
    fn seal(
        &self,
        receipt: &mut StepReceipt,
        exec: &dyn ExactCallExecutor,
        run_id: &str,
        nothing: bool,
    ) {
        if self.contract.as_ref().is_none_or(|c| c.local.is_empty()) {
            return;
        }
        for doc in &mut receipt.documents {
            doc.byte_len = 1;
            doc.sha256 = (!nothing)
                .then(|| exec.sent_hash(run_id, &doc.sha256))
                .flatten()
                .unwrap_or_else(|| "0".repeat(64));
        }
    }

    /// Fills the receipt's `sha256` report fields and its `hashes` with the app's own hashes
    /// of the step turn's saved output, and settles the lock of exactly that output. On a
    /// succeeded receipt, a report that does not fit (any reply's, or, when no turn replied,
    /// what the app computed) leaves it without a report or a result, so the cell judges it
    /// `output_invalid`; a step with only local fields has no report the cell could miss, so its
    /// receipt says `failed` itself. A receipt that did not succeed keeps only the values the
    /// app computed (the cell routes a step it sends back on them), and none when the report is
    /// invalid. With `result_from`, the result is that field or nothing. The hash is the one
    /// taken at the turn ([`Self::report_from_reply`]). The saved output of a reply that does not
    /// fit is dropped, however the step ended, also when the turn that should correct it failed.
    /// The documents of a step with local fields say nothing of its reply ([`Self::seal`]).
    pub(super) fn after(
        &self,
        receipt: &mut StepReceipt,
        exec: &dyn ExactCallExecutor,
        run_id: &str,
        stage_id: &str,
    ) {
        let succeeded = receipt.status == ReceiptStatus::Succeeded;
        let mut fits = true;
        if let Some(contract) = &self.contract {
            if succeeded {
                let judged = match self.report_ok {
                    Some(ok) => ok,
                    // No turn replied, so nothing gave the local fields.
                    None if !contract.local.is_empty() => false,
                    // Every value is the app's own (git-commit-push's `outcome`), and each
                    // must be there and fit.
                    None => match contract.computed_values(&receipt.report, &contract.app_fields())
                    {
                        Some(report) => {
                            receipt.report = report;
                            true
                        }
                        None => false,
                    },
                };
                fits = judged
                    && contract
                        .fill_hashes(&mut receipt.report, self.saved_sha.as_deref())
                        .is_ok();
                if !fits {
                    receipt.report.clear();
                    receipt.result = None;
                    add_note(receipt, "output_invalid");
                    if contract.local_only() {
                        receipt.status = ReceiptStatus::Failed;
                    }
                }
            } else if self.report_ok == Some(false) {
                receipt.report.clear();
                receipt.result = None;
            } else {
                receipt.report = contract
                    .computed_values(&receipt.report, &self.computed)
                    .unwrap_or_default();
            }
            if contract.result_from.is_some() {
                receipt.result = contract.result(&receipt.report);
            }
        }
        // No later step reads an output that did not fit.
        let row = self.row(stage_id);
        let dropped = !fits
            || self.report_ok == Some(false)
            || self.unfit
            || (!succeeded && !self.saved_fits(exec, run_id, row.as_ref()));
        if dropped {
            if let Some(row) = &row {
                exec.drop_step_output(run_id, row);
            }
        }
        self.seal(receipt, exec, run_id, dropped);
        if let Some(code) = self.stop {
            add_note(receipt, code);
        }
        if let Some(name) = &self.lock {
            let counts = succeeded && fits && !self.stops_calls();
            if self.locked {
                // A lock that is not settled still is of this output, and the next lock of the
                // name still finds what was there before, so the step's result stands.
                if let Err(e) = exec.settle_hash_lock(run_id, name, counts) {
                    tracing::warn!(stage = %stage_id, error = %e, "could not settle a hash lock");
                }
            }
            match &self.saved_sha {
                Some(sha) if self.locked && counts => {
                    receipt.hashes.insert(name.clone(), sha.clone());
                }
                _ if succeeded && fits => add_note(receipt, "hash_missing"),
                _ => {}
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

    /// Saved outputs by row, the hash locks kept with them, and the turns its calls give, in
    /// order.
    #[derive(Default)]
    struct Fake {
        saved: HashMap<(String, u32, String), LocalStageOutput>,
        locks: Mutex<HashMap<(String, String), SavedRow>>,
        /// The store refuses to keep a lock.
        no_store: bool,
        /// How the steps that locked ended.
        settled: Mutex<Vec<(String, bool)>>,
        replies: Mutex<Vec<CallOutcome>>,
        briefs: Mutex<Vec<String>>,
        /// The rows it was told to drop.
        dropped: Mutex<Vec<SavedRow>>,
        /// There is no key to hash with for a receipt.
        no_key: bool,
        /// The stages refused for their declaration, with the field at fault.
        refused: Mutex<Vec<(String, Option<String>)>>,
    }

    fn sent_hash(sha256: &str) -> String {
        crate::device::sha256_hex(format!("the run's key {sha256}").as_bytes())
    }

    /// The hash of `text` as a receipt may carry it.
    fn sent(text: &str) -> String {
        sent_hash(&step_output::output_hash(text))
    }

    fn row(stage: &str, seq: u32, role: &str) -> SavedRow {
        SavedRow {
            stage_id: stage.into(),
            step_seq: seq,
            role: role.into(),
        }
    }

    fn reply(text: &str) -> CallOutcome {
        CallOutcome {
            artifacts: vec![Artifact {
                kind: DocumentKind::Plan,
                bytes: Zeroizing::new(text.as_bytes().to_vec()),
                summary: "turn".into(),
            }],
            ..Default::default()
        }
    }

    impl Fake {
        fn save(&mut self, row: &SavedRow, output: LocalStageOutput) {
            self.saved.insert(
                (row.stage_id.clone(), row.step_seq, row.role.clone()),
                output,
            );
        }

        fn locked(&self, run_id: &str, name: &str) -> Option<SavedRow> {
            self.hash_lock(run_id, name)
        }
    }

    impl ExactCallExecutor for Fake {
        fn execute(&self, ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
            self.briefs
                .lock()
                .unwrap()
                .push(ctx.directive.compiled_brief.clone());
            self.replies.lock().unwrap().remove(0)
        }

        fn saved_step_output(&self, _run_id: &str, row: &SavedRow) -> LocalStageOutput {
            self.saved
                .get(&(row.stage_id.clone(), row.step_seq, row.role.clone()))
                .cloned()
                .unwrap_or(LocalStageOutput::Missing)
        }

        fn sent_hash(&self, _run_id: &str, sha256: &str) -> Option<String> {
            (!self.no_key).then(|| sent_hash(sha256))
        }

        fn on_output_refused(&self, _run_id: &str, stage_id: &str, why: &step_output::Refused) {
            self.refused
                .lock()
                .unwrap()
                .push((stage_id.into(), why.field.clone()));
        }

        fn drop_step_output(&self, _run_id: &str, row: &SavedRow) {
            self.dropped.lock().unwrap().push(row.clone());
        }

        fn keep_hash_lock(&self, run_id: &str, name: &str, row: &SavedRow) -> BrainResult<()> {
            if self.no_store {
                return Err(BrainClientError::Local("no store".into()));
            }
            self.locks
                .lock()
                .unwrap()
                .insert((run_id.into(), name.into()), row.clone());
            Ok(())
        }

        fn settle_hash_lock(&self, _: &str, name: &str, succeeded: bool) -> BrainResult<()> {
            self.settled.lock().unwrap().push((name.into(), succeeded));
            Ok(())
        }

        fn hash_lock(&self, run_id: &str, name: &str) -> Option<SavedRow> {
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

    /// Runs one provider turn of the step through engine 8, as the driver does.
    fn run_turn(e: &mut Engine8, fake: &Fake, d: &StepDirective) -> CallOutcome {
        let cancel = tokio_util::sync::CancellationToken::new();
        let ctx = StepContext {
            run_id: "run",
            depth: 0,
            directive: d,
            cancel: &cancel,
        };
        let first = fake.execute(&ctx, &turn());
        e.report_from_reply(fake, &ctx, &turn(), first)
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
        let bad_local = directive(Some(json!({"local": {"a": {"max_chars": 0}}})), None);
        let r = Engine8::before(&fake, "run", &bad_local).err().unwrap();
        assert_eq!(r.notes.as_deref(), Some("output_invalid"));
        assert_eq!(
            *fake.refused.lock().unwrap(),
            [
                ("draft".to_owned(), Some("a".to_owned())),
                ("draft".to_owned(), Some("a".to_owned())),
            ],
            "the person is told which field of the flow is at fault"
        );
        let bad_hash = directive(None, Some(json!({"lock": "Not An Id"})));
        let r = Engine8::before(&fake, "run", &bad_hash).err().unwrap();
        assert_eq!(r.notes.as_deref(), Some("hash_missing"));
    }

    #[test]
    fn a_match_without_a_readable_lock_does_not_run() {
        let sha = sent("draft text");
        let m = directive(None, Some(json!({"match": "proposal", "sha256": sha})));
        let mut fake = Fake::default();
        let draft = row("draft", 1, "planner");
        // Nothing locked `proposal` in this run.
        let r = Engine8::before(&fake, "run", &m).err().unwrap();
        assert_eq!(r.notes.as_deref(), Some("hash_missing"));
        assert!(r.hashes.is_empty());
        // Locked, but the saved output was cut when stored: it cannot be hashed whole.
        fake.keep_hash_lock("run", "proposal", &draft).unwrap();
        fake.save(&draft, LocalStageOutput::Truncated);
        let r = Engine8::before(&fake, "run", &m).err().unwrap();
        assert_eq!(r.notes.as_deref(), Some("hash_missing"));
        // Another run never sees this run's lock.
        fake.save(&draft, LocalStageOutput::Present("draft text".into()));
        // A later output of the same stage (an app call after the turn) is not the locked one.
        fake.save(
            &row("draft", 1, "app"),
            LocalStageOutput::Present("checks".into()),
        );
        assert!(Engine8::before(&fake, "other-run", &m).is_err());
        let e = Engine8::before(&fake, "run", &m).ok().unwrap();
        let m = e.matched.as_ref().unwrap();
        assert_eq!((m.name.as_str(), &m.row), ("proposal", &draft));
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
        let mut fake = Fake {
            replies: Mutex::new(vec![reply("done"), reply("done"), reply("done")]),
            ..Default::default()
        };
        let mut e = Engine8::before(&fake, "run", &d).ok().unwrap();
        assert_eq!(e.reply_format(), None);
        // No turn ran: there is no saved output of the step's to lock.
        let mut r = succeeded();
        e.after(&mut r, &fake, "run", "draft");
        assert!(r.hashes.is_empty());
        assert_eq!(r.notes.as_deref(), Some("hash_missing"));
        // A turn ran, but only an app call after it saved anything.
        fake.save(
            &row("draft", 1, "app"),
            LocalStageOutput::Present("checks".into()),
        );
        run_turn(&mut e, &fake, &d);
        let mut r = succeeded();
        e.after(&mut r, &fake, "run", "draft");
        assert!(r.hashes.is_empty());
        assert_eq!(r.notes.as_deref(), Some("hash_missing"));
        assert_eq!(fake.locked("run", "proposal"), None);
        // A failed step locks nothing and says nothing more.
        let mut e = Engine8::before(&fake, "run", &d).ok().unwrap();
        let mut failed = empty_failed_receipt(None, None);
        e.after(&mut failed, &fake, "run", "draft");
        assert!(failed.hashes.is_empty() && failed.notes.is_none());
        // A lock the store cannot keep is no lock: no hash for the cell to keep either.
        fake.no_store = true;
        fake.save(
            &row("draft", 1, "planner"),
            LocalStageOutput::Present("saved".into()),
        );
        run_turn(&mut e, &fake, &d);
        assert!(e.saved_sha.is_some(), "there is an output to lock");
        assert!(e.stops_calls(), "no later call runs");
        let mut r = succeeded();
        e.after(&mut r, &fake, "run", "draft");
        assert!(r.hashes.is_empty());
        assert_eq!(r.notes.as_deref(), Some("hash_missing"));
        assert!(fake.settled.lock().unwrap().is_empty());
    }

    #[test]
    fn sha256_fields_and_the_lock_take_the_turns_own_saved_output() {
        let d = directive(
            Some(json!({"report": {"digest": {"sha256": true}}})),
            Some(json!({"lock": "proposal"})),
        );
        let turned = row("draft", 1, "planner");
        let mut fake = Fake {
            replies: Mutex::new(vec![reply("the plan")]),
            ..Default::default()
        };
        fake.save(&turned, LocalStageOutput::Present("the plan".into()));
        fake.save(
            &row("draft", 1, "app"),
            LocalStageOutput::Present("checks".into()),
        );
        let mut e = Engine8::before(&fake, "run", &d).ok().unwrap();
        let o = run_turn(&mut e, &fake, &d);
        let mut r = build_receipt_of(o);
        e.after(&mut r, &fake, "run", "draft");
        let sha = sent("the plan");
        assert_eq!(
            r.report.get("digest"),
            Some(&ReportValue::Text(sha.clone()))
        );
        assert_eq!(r.hashes.get("proposal"), Some(&sha));
        assert!(r.notes.is_none());
        assert_eq!(fake.locked("run", "proposal"), Some(turned));
        assert_eq!(*fake.settled.lock().unwrap(), [("proposal".into(), true)]);
        // Without a saved output to hash, a sha256 field does not fit.
        let nothing_saved = Fake {
            replies: Mutex::new(vec![reply("the plan")]),
            ..Default::default()
        };
        let mut e = Engine8::before(&nothing_saved, "run", &d).ok().unwrap();
        let o = run_turn(&mut e, &nothing_saved, &d);
        assert!(e.stops_calls());
        let mut unsaved = build_receipt_of(o);
        e.after(&mut unsaved, &nothing_saved, "run", "draft");
        assert!(unsaved.report.is_empty());
        assert_eq!(unsaved.notes.as_deref(), Some("output_invalid"));
    }

    /// Without `result_from`, an executor's own result goes with no report that does not fit.
    #[test]
    fn an_invalid_report_keeps_no_result_of_the_executors() {
        for (output, text) in [
            (json!({"report": {"kind": {"enum": ["bug"]}}}), "no json"),
            (
                json!({"report": {"kind": {"enum": ["bug"]}, "digest": {"sha256": true}}}),
                r#"{"kind": "bug"}"#,
            ),
        ] {
            let d = directive(Some(output), None);
            let own_result = || {
                let mut o = reply(text);
                o.result = Some("approved".into());
                o
            };
            // The second one's output is not saved, so there is no hash for `digest`.
            let fake = Fake {
                replies: Mutex::new(vec![own_result(), own_result()]),
                ..Default::default()
            };
            let mut e = Engine8::before(&fake, "run", &d).ok().unwrap();
            let o = run_turn(&mut e, &fake, &d);
            assert_eq!(o.result, None);
            for status in [ReceiptStatus::Succeeded, ReceiptStatus::Failed] {
                // An earlier call of the step may have given the receipt one, too.
                let mut r = build_receipt_of(CallOutcome::default());
                r.status = status;
                r.result = Some("approved".into());
                e.after(&mut r, &fake, "run", "draft");
                assert!(r.report.is_empty());
                assert_eq!(r.result, None, "{status:?}");
                assert_eq!(r.notes.as_deref(), Some("output_invalid"));
            }
        }
    }

    fn build_receipt_of(o: CallOutcome) -> StepReceipt {
        crate::driver::build_receipt(vec![o])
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
        assert_eq!(wrong.notes.as_deref(), Some("output_invalid"));
        // Without the app's value there is no report either.
        let mut missing = succeeded();
        e.after(&mut missing, &fake, "run", "push");
        assert!(missing.report.is_empty() && missing.result.is_none());
        assert_eq!(missing.notes.as_deref(), Some("output_invalid"));
        let mut other = succeeded();
        other.result = Some("pushed".into());
        other
            .report
            .insert("outcome".into(), ReportValue::Text("no-remote".into()));
        e.after(&mut other, &fake, "run", "push");
        assert_eq!(other.result.as_deref(), Some("no-remote"));
    }

    #[test]
    fn a_reply_gets_its_repair_turns_and_a_failed_turn_is_not_read() {
        let d = directive(
            Some(json!({"report": {"verdict": {"enum": ["good", "poor"]}},
                        "result_from": "verdict"})),
            None,
        );
        let fake = Fake {
            replies: Mutex::new(vec![
                reply(r#"{"verdict": "great"}"#),
                reply(r#"{"verdict": "poor"}"#),
            ]),
            ..Default::default()
        };
        let mut e = Engine8::before(&fake, "run", &d).ok().unwrap();
        let o = run_turn(&mut e, &fake, &d);
        assert_eq!(e.report_ok, Some(true));
        assert_eq!(o.result.as_deref(), Some("poor"));
        let briefs = fake.briefs.lock().unwrap().clone();
        assert_eq!(briefs.len(), 2);
        assert!(briefs[1].starts_with("brief") && briefs[1].contains("\"verdict\" must be one of"));

        // A turn that did not succeed is not read, and does not judge the step's replies.
        fake.replies
            .lock()
            .unwrap()
            .push(CallOutcome::failed("provider_turn.failed"));
        let o = run_turn(&mut e, &fake, &d);
        assert_eq!(e.report_ok, Some(true));
        assert_eq!(o.note.as_deref(), Some("provider_turn.failed"));
        assert!(o.report.is_empty());
    }

    #[test]
    fn the_flow_names_how_many_repair_turns_a_step_gets() {
        for (turns, replies) in [(0_u64, 1_usize), (2, 3)] {
            let d = directive(
                Some(json!({"report": {"verdict": {"enum": ["good", "poor"]}},
                            "repair_turns": turns})),
                None,
            );
            let fake = Fake {
                replies: Mutex::new((0..4).map(|_| reply("no json")).collect()),
                ..Default::default()
            };
            let mut e = Engine8::before(&fake, "run", &d).ok().unwrap();
            let o = run_turn(&mut e, &fake, &d);
            assert_eq!(
                fake.briefs.lock().unwrap().len(),
                replies,
                "repair_turns {turns}"
            );
            assert_eq!(o.note.as_deref(), Some("output_invalid"));
            assert_eq!(e.report_ok, Some(false));
        }
    }

    #[test]
    fn a_step_with_only_local_fields_fails_when_its_reply_never_fits() {
        const CANARY: &str = "CANARY-LOCAL-TEXT";
        let d = directive(
            Some(json!({"local": {"summary": {"max_chars": 5}}})),
            Some(json!({"lock": "proposal"})),
        );
        let bad = json!({"summary": CANARY}).to_string();
        let fake = Fake {
            replies: Mutex::new(vec![reply(&bad), reply(&bad)]),
            ..Default::default()
        };
        let mut e = Engine8::before(&fake, "run", &d).ok().unwrap();
        let o = run_turn(&mut e, &fake, &d);
        assert_eq!(o.status, CallStatus::Failed);
        let mut r = build_receipt_of(o);
        e.after(&mut r, &fake, "run", "draft");
        assert_eq!(r.status, ReceiptStatus::Failed);
        assert_eq!(r.notes.as_deref(), Some("output_invalid"));
        assert!(r.hashes.is_empty(), "nothing is locked");
        assert_eq!(
            *fake.dropped.lock().unwrap(),
            [row("draft", 1, "planner")],
            "no later step reads it"
        );
        assert!(
            !serde_json::to_string(&r).unwrap().contains("CANARY"),
            "the receipt carries no local text"
        );
        // A step whose calls gave no reply at all never passes either.
        let e = Engine8::before(&fake, "run", &d).ok().unwrap();
        let mut r = succeeded();
        e.after(&mut r, &fake, "run", "draft");
        assert_eq!(r.status, ReceiptStatus::Failed);
        assert_eq!(r.notes.as_deref(), Some("output_invalid"));
    }

    #[test]
    fn a_step_sent_back_keeps_the_values_the_app_computed_for_the_cell_to_route_on() {
        let d = directive(
            Some(
                json!({"report": {"progress": {"enum": ["approved", "progress", "stuck"]},
                                   "edits": {"count": true}},
                        "result_from": "progress"}),
            ),
            None,
        );
        let mut sent_back = reply("Changes needed: no JSON here");
        sent_back.status = CallStatus::NeedsRevision;
        sent_back
            .report
            .insert("progress".into(), ReportValue::Text("stuck".into()));
        sent_back.result = Some("stuck".into());
        let fake = Fake {
            replies: Mutex::new(vec![sent_back]),
            ..Default::default()
        };
        let mut e = Engine8::before(&fake, "run", &d).ok().unwrap();
        let o = run_turn(&mut e, &fake, &d);
        assert_eq!(fake.briefs.lock().unwrap().len(), 1, "no repair turn");
        assert_eq!(o.note, None);
        let mut r = build_receipt_of(o);
        assert_eq!(r.status, ReceiptStatus::NeedsRevision);
        e.after(&mut r, &fake, "run", "review");
        assert_eq!(
            r.report,
            std::collections::BTreeMap::from([(
                "progress".to_owned(),
                ReportValue::Text("stuck".into())
            )])
        );
        assert_eq!(r.result.as_deref(), Some("stuck"));
        assert_eq!(r.notes, None);
    }

    #[test]
    fn a_turn_the_executor_refused_for_a_changed_lock_carries_the_new_hash() {
        let sha = sent("draft text");
        let m = directive(None, Some(json!({"match": "proposal", "sha256": sha})));
        let draft = row("draft", 1, "planner");
        let mut fake = Fake {
            replies: Mutex::new(vec![CallOutcome::failed("hash_changed")]),
            ..Default::default()
        };
        fake.keep_hash_lock("run", "proposal", &draft).unwrap();
        fake.save(&draft, LocalStageOutput::Present("draft text".into()));
        let mut e = Engine8::before(&fake, "run", &m).ok().unwrap();
        // Changed after the check, before the turn read it.
        fake.save(&draft, LocalStageOutput::Present("edited".into()));
        let o = run_turn(&mut e, &fake, &m);
        assert_eq!(o.note.as_deref(), Some("hash_changed"));
        let mut r = build_receipt_of(o);
        e.after(&mut r, &fake, "run", "apply");
        assert_eq!(r.hashes.get("proposal"), Some(&sent("edited")));
    }

    /// A lock from before the update is held by the cell as the output's own hash. The cell takes
    /// a `match` only with the value it holds, so an unchanged output says that one again. Any
    /// other output is refused, and says the hash under the run's key only.
    #[test]
    fn a_lock_from_before_the_key_still_matches_its_own_output_only() {
        let old = step_output::output_hash("draft text");
        let m = directive(None, Some(json!({"match": "proposal", "sha256": old})));
        let draft = row("draft", 1, "planner");
        let mut fake = Fake {
            replies: Mutex::new(vec![reply("applied"), CallOutcome::failed("hash_changed")]),
            ..Default::default()
        };
        fake.keep_hash_lock("run", "proposal", &draft).unwrap();
        fake.save(&draft, LocalStageOutput::Present("draft text".into()));
        let mut e = Engine8::before(&fake, "run", &m).ok().unwrap();
        let mut r = build_receipt_of(run_turn(&mut e, &fake, &m));
        e.after(&mut r, &fake, "run", "apply");
        assert_eq!(r.status, ReceiptStatus::Succeeded);
        assert_eq!(r.hashes.get("proposal"), Some(&old));

        // Changed after the check, before the turn read it.
        let mut e = Engine8::before(&fake, "run", &m).ok().unwrap();
        fake.save(&draft, LocalStageOutput::Present("edited".into()));
        let mut r = build_receipt_of(run_turn(&mut e, &fake, &m));
        e.after(&mut r, &fake, "run", "apply");
        assert_eq!(r.hashes.get("proposal"), Some(&sent("edited")));

        // Changed before the step.
        let r = Engine8::before(&fake, "run", &m).err().unwrap();
        assert_eq!(r.notes.as_deref(), Some("hash_changed"));
        assert_eq!(r.hashes.get("proposal"), Some(&sent("edited")));
    }

    /// Nothing on the receipt of a step with local fields can be found by trying texts: no hash of
    /// its own, no length. Without a key to hash with, the step fails.
    #[test]
    fn a_receipt_has_no_digest_or_length_a_short_local_text_can_be_found_from() {
        let text = json!({"answer": "yes"}).to_string();
        let own = step_output::output_hash(&text);
        for no_key in [false, true] {
            let d = directive(
                Some(json!({"local": {"answer": {"max_chars": 5}},
                            "report": {"digest": {"sha256": true}}})),
                Some(json!({"lock": "proposal"})),
            );
            let mut fake = Fake {
                replies: Mutex::new(vec![reply(&text)]),
                no_key,
                ..Default::default()
            };
            fake.save(
                &row("draft", 1, "planner"),
                LocalStageOutput::Present(text.clone()),
            );
            let mut e = Engine8::before(&fake, "run", &d).ok().unwrap();
            let mut r = build_receipt_of(run_turn(&mut e, &fake, &d));
            e.after(&mut r, &fake, "run", "draft");
            assert!(!serde_json::to_string(&r).unwrap().contains(&own), "{r:?}");
            assert_eq!(r.documents.len(), 1);
            assert_eq!(r.documents[0].byte_len, 1);
            if no_key {
                assert_eq!(r.notes.as_deref(), Some("output_invalid"));
                assert!(r.hashes.is_empty() && r.report.is_empty());
                assert_eq!(r.documents[0].sha256, "0".repeat(64));
            } else {
                assert_eq!(r.documents[0].sha256, sent(&text));
                assert_eq!(r.hashes["proposal"], sent(&text));
                assert_eq!(r.report["digest"], ReportValue::Text(sent(&text)));
            }
        }
    }

    /// However a step ends, output with a local field over its cap does not stay: a repair turn
    /// that failed, and a turn that sends the step back and is never read. One within its caps
    /// stays, for the step that answers it.
    #[test]
    fn output_over_a_local_cap_never_stays_saved() {
        let d = directive(Some(json!({"local": {"answer": {"max_chars": 5}}})), None);
        let long = json!({"answer": "far too long"}).to_string();
        let short = json!({"answer": "yes"}).to_string();
        let sent_back = |text: &str| CallOutcome {
            status: CallStatus::NeedsRevision,
            ..reply(text)
        };
        for (case, replies, saved, dropped) in [
            (
                "the repair turn failed",
                vec![reply(&long), CallOutcome::failed("provider_turn.failed")],
                &long,
                true,
            ),
            ("sent back, too long", vec![sent_back(&long)], &long, true),
            ("sent back, fits", vec![sent_back(&short)], &short, false),
        ] {
            let mut fake = Fake {
                replies: Mutex::new(replies),
                ..Default::default()
            };
            fake.save(
                &row("draft", 1, "planner"),
                LocalStageOutput::Present(saved.clone()),
            );
            let mut e = Engine8::before(&fake, "run", &d).ok().unwrap();
            let mut r = build_receipt_of(run_turn(&mut e, &fake, &d));
            assert_ne!(r.status, ReceiptStatus::Succeeded, "{case}");
            e.after(&mut r, &fake, "run", "draft");
            assert_eq!(!fake.dropped.lock().unwrap().is_empty(), dropped, "{case}");
            for doc in &r.documents {
                assert_eq!(doc.sha256 == "0".repeat(64), dropped, "{case}");
            }
        }
    }

    /// What was saved decides, not the reply: one that was cut when stored, or saved as a pointer
    /// to a file without the local fields, fails the step.
    #[test]
    fn local_fields_must_be_whole_in_the_saved_output() {
        let text = json!({"plan": "Item 1"}).to_string();
        let pointer = json!({"status": "done", "summary": "s", "full_json_path": "/r.json"});
        for (saved, kept) in [
            (LocalStageOutput::Present(text.clone()), true),
            (LocalStageOutput::Truncated, false),
            (LocalStageOutput::Missing, false),
            (LocalStageOutput::Present(pointer.to_string()), false),
            (
                LocalStageOutput::Present(json!({"plan": "too long a text"}).to_string()),
                false,
            ),
        ] {
            for report in [None, Some(json!({"ok": {"bool": true}}))] {
                let mut output = json!({"local": {"plan": {"max_chars": 9}}});
                if let Some(report) = &report {
                    output["report"] = report.clone();
                }
                let d = directive(Some(output), None);
                let fake_reply = reply(&json!({"plan": "Item 1", "ok": true}).to_string());
                let mut fake = Fake {
                    replies: Mutex::new(vec![fake_reply]),
                    ..Default::default()
                };
                fake.save(&row("draft", 1, "planner"), saved.clone());
                let mut e = Engine8::before(&fake, "run", &d).ok().unwrap();
                let mut r = build_receipt_of(run_turn(&mut e, &fake, &d));
                e.after(&mut r, &fake, "run", "draft");
                assert_eq!(r.report.is_empty(), !kept || report.is_none());
                assert_eq!(
                    r.notes.as_deref(),
                    (!kept).then_some("output_invalid"),
                    "{saved:?}"
                );
                if report.is_none() {
                    assert_eq!(r.status == ReceiptStatus::Succeeded, kept, "{saved:?}");
                }
                assert_eq!(fake.dropped.lock().unwrap().is_empty(), kept);
            }
        }
    }
}
