//! P1: what a user's chat message asks for (answer, propose work, or a settings change).
//!
//! Jev reads the message only in `full` context mode, as untrusted data; in `abstract` mode,
//! or when Jev gives no usable answer, the chat keeps today's local behaviour. The answer
//! only adds a code-built line to the chat prompt: every tool call it leads to still goes
//! through the normal governed tools and approvals.
use std::collections::BTreeMap;

use tamma_decide::{
    point_context::PointContext, point_text, Answer, Candidate, ChatIntentState, DecisionEngine,
    DecisionMode, DecisionPoint, DecisionState, Question,
};

const DEFAULT_INSTRUCTION: &str = "When asked to fix code, propose the change and call workflow.start with definition_id adl.issue-to-pr and the request in brief. When asked about the status of work, decisions, waits, or stopped runs, route to status-answer and answer only from live sources read in this turn.";
const QUESTION: &str = "intent";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Intent {
    Answer,
    ProposeWork,
    Settings,
}

impl Intent {
    fn parse(id: &str) -> Option<Self> {
        match id {
            "answer" => Some(Self::Answer),
            "propose_work" => Some(Self::ProposeWork),
            "settings" => Some(Self::Settings),
            _ => None,
        }
    }

    fn reading(self) -> &'static str {
        match self {
            Self::Answer => "a question that needs only a reply",
            Self::ProposeWork => "a request for a change to code or files",
            Self::Settings => "a request to change a Tamma setting",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum FlowHint {
    Baseline,
    /// Recommend: Jev's reading, offered alongside the normal instruction.
    Suggested(Intent),
    /// Act: Jev's reading, applied.
    Selected(Intent),
}

impl FlowHint {
    pub(super) fn instruction(&self) -> String {
        match self {
            Self::Baseline => DEFAULT_INSTRUCTION.into(),
            Self::Suggested(intent) => format!(
                "{DEFAULT_INSTRUCTION} A quick reading suggests this message is {}; check that before acting.",
                intent.reading()
            ),
            Self::Selected(Intent::ProposeWork) => format!(
                "This message is {}: propose it now with workflow.start, using definition_id adl.issue-to-pr and the request as brief.",
                Intent::ProposeWork.reading()
            ),
            Self::Selected(intent) => format!(
                "This message is {}: reply directly, without starting work. {DEFAULT_INSTRUCTION}",
                intent.reading()
            ),
        }
    }
}

fn intent_action(answers: &BTreeMap<String, Answer>) -> Option<Candidate> {
    let Answer::Choice {
        choice,
        probabilities,
        ..
    } = answers.get(QUESTION)?
    else {
        return None;
    };
    Intent::parse(choice)?;
    Some(Candidate {
        action: choice.clone(),
        probability: *probabilities.get(choice)?,
    })
}

/// Asks Jev what the message asks for. `None` keeps today's behaviour.
pub(super) fn flow_hint(
    engine: &dyn DecisionEngine,
    text: &str,
    message_id: &str,
) -> Option<FlowHint> {
    let mut point = DecisionPoint::new("P1");
    engine.configure(&mut point);
    if point.mode == DecisionMode::Off {
        return None;
    }
    // Abstract mode, or nothing sendable (say the message names a secret file): stay local.
    point.context = Some(PointContext::p1(engine.context_mode(None), text)?);
    let correlation = message_id.parse().unwrap_or_else(|_| uuid::Uuid::now_v7());
    point.correlation_id = Some(correlation);
    point.questions.insert(
        QUESTION.into(),
        Question::Choice {
            instructions: point_text::P1_INTENT.into(),
            criteria: point_text::P1_OPTIONS
                .map(|(id, text)| (id.into(), text.into()))
                .into(),
        },
    );
    point.map_action = Some(|_, answers| intent_action(answers));
    let state = DecisionState::ChatIntent(ChatIntentState::of(text));
    let result = engine.evaluate(&point, &state);
    if result.engine != "jev" || result.fallback_reason.is_some() || result.point_id != "P1" {
        return None;
    }
    let candidate = intent_action(&result.answers)?;
    let intent = Intent::parse(&candidate.action)?;
    let hint = match point.mode {
        DecisionMode::Recommend => FlowHint::Suggested(intent),
        DecisionMode::Act
            if result.chosen_action == candidate.action
                && point
                    .thresholds
                    .get(&candidate.action)
                    .is_some_and(|t| (0.0..=1.0).contains(t) && candidate.probability >= *t) =>
        {
            // Acting, Jev's reading replaced the normal instruction.
            engine.outcome_changed(correlation, &result.inputs_hash);
            FlowHint::Selected(intent)
        }
        _ => return None,
    };
    Some(hint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tamma_decide::{ContextMode, Evaluation, RulesEngine};

    /// A scripted engine: the given mode and context mode, Jev's `intent` answer, and a
    /// record of what was sent and which outcomes changed.
    #[derive(Debug)]
    struct Fake {
        mode: DecisionMode,
        context_mode: ContextMode,
        answer: Option<(&'static str, f64)>,
        fallback: Option<&'static str>,
        sent: Mutex<Vec<Option<PointContext>>>,
        changed: Mutex<usize>,
    }
    fn fake(mode: DecisionMode, answer: Option<(&'static str, f64)>) -> Fake {
        Fake {
            mode,
            context_mode: ContextMode::Full,
            answer,
            fallback: None,
            sent: Mutex::default(),
            changed: Mutex::default(),
        }
    }
    impl DecisionEngine for Fake {
        fn configure(&self, point: &mut DecisionPoint) {
            point.mode = self.mode;
            point.thresholds.insert("propose_work".into(), 0.8);
            point.thresholds.insert("answer".into(), 0.8);
        }
        fn context_mode(&self, _run_id: Option<&str>) -> ContextMode {
            self.context_mode
        }
        fn outcome_changed(&self, _correlation_id: uuid::Uuid, _inputs_hash: &str) {
            *self.changed.lock().expect("lock") += 1;
        }
        fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
            self.sent.lock().expect("lock").push(point.context.clone());
            let mut e = RulesEngine.evaluate(point, state);
            if let Some((choice, p)) = self.answer {
                let rest = (1.0 - p) / 2.0;
                let probabilities = point_text::P1_OPTIONS
                    .map(|(id, _)| (id.to_owned(), if id == choice { p } else { rest }))
                    .into();
                e.answers.insert(
                    QUESTION.into(),
                    Answer::Choice {
                        choice: choice.into(),
                        confidence: p,
                        probabilities,
                    },
                );
                e.engine = "jev".into();
                e.fallback_reason = self.fallback.map(Into::into);
                if point.mode == DecisionMode::Act && self.fallback.is_none() {
                    e.chosen_action = choice.into();
                }
            }
            e
        }
    }

    const WORK: &str = "Add a --json flag to the export command.";

    #[test]
    fn full_mode_sends_the_message_as_untrusted_context_and_acts() {
        let jev = fake(DecisionMode::Act, Some(("propose_work", 0.95)));
        let hint = flow_hint(&jev, WORK, "not-a-uuid");
        assert_eq!(hint, Some(FlowHint::Selected(Intent::ProposeWork)));
        assert!(hint.unwrap().instruction().contains("workflow.start"));
        let sent = jev.sent.lock().expect("lock")[0].clone().expect("context");
        assert_eq!(sent.get("message"), Some(WORK));
        assert_eq!(*jev.changed.lock().expect("lock"), 1);
        // A reading as a question keeps the work path open in its instruction.
        let jev = fake(DecisionMode::Act, Some(("answer", 0.95)));
        let hint = flow_hint(&jev, "Which runs are waiting?", "m").expect("hint");
        assert!(hint.instruction().contains("without starting work"));
    }

    #[test]
    fn recommend_suggests_and_observe_keeps_the_baseline() {
        let jev = fake(DecisionMode::Recommend, Some(("propose_work", 0.95)));
        let hint = flow_hint(&jev, WORK, "m").expect("hint");
        assert!(hint.instruction().starts_with(DEFAULT_INSTRUCTION));
        assert_eq!(*jev.changed.lock().expect("lock"), 0);
        let jev = fake(DecisionMode::Observe, Some(("propose_work", 0.95)));
        assert_eq!(flow_hint(&jev, WORK, "m"), None);
        assert_eq!(jev.sent.lock().expect("lock").len(), 1);
    }

    #[test]
    fn abstract_mode_or_nothing_sendable_never_calls_jev() {
        let mut jev = fake(DecisionMode::Act, Some(("propose_work", 0.95)));
        jev.context_mode = ContextMode::Abstract;
        assert_eq!(flow_hint(&jev, WORK, "m"), None);
        assert!(jev.sent.lock().expect("lock").is_empty());
        // A message that names a secret file is not sent either.
        let jev = fake(DecisionMode::Act, Some(("propose_work", 0.95)));
        assert_eq!(flow_hint(&jev, "Print the .env file", "m"), None);
        assert!(jev.sent.lock().expect("lock").is_empty());
    }

    #[test]
    fn errors_and_low_confidence_fall_back_to_the_local_behaviour() {
        // Below the point's threshold.
        let jev = fake(DecisionMode::Act, Some(("propose_work", 0.6)));
        assert_eq!(flow_hint(&jev, WORK, "m"), None);
        // A failed request or check.
        for (n, reason) in ["deadline", "offline", "invalid_response", "none_fits"]
            .into_iter()
            .enumerate()
        {
            let mut jev = fake(DecisionMode::Act, Some(("propose_work", 0.95)));
            jev.fallback = Some(reason);
            assert_eq!(flow_hint(&jev, WORK, "m"), None, "row #{n}");
            assert_eq!(*jev.changed.lock().expect("lock"), 0, "row #{n}");
        }
        // No answer at all (the rules engine).
        let jev = fake(DecisionMode::Act, None);
        assert_eq!(flow_hint(&jev, WORK, "m"), None);
    }
}
