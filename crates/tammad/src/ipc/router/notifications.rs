//! Resolve the original committed event locally. Its class leaves the daemon, and in `full`
//! context mode a short summary of it too, as untrusted data.
use super::*;
use std::collections::VecDeque;
use tamma_decide::{
    Answer, Candidate, DecisionEngine, DecisionMode, DecisionPoint, DecisionState,
    NotificationClass, NotificationState, Question,
};
use tokio::sync::OnceCell;

/// What a notification does: the action Desktop reads (`notify`, `quiet` or `baseline`) and,
/// when the notification fork (#204) settled it, its level.
type NoticeAction = (&'static str, Option<&'static str>);
type Entry = (uuid::Uuid, Arc<OnceCell<NoticeAction>>);
pub(super) type Cache = Mutex<VecDeque<Entry>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Notice {
    seq: Seq,
    event_id: uuid::Uuid,
}

pub(super) async fn dispatch(
    state: &Arc<ServerState>,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let p: Notice = params(raw)?;
    let Some(wf) = state.workflows.clone() else {
        return Ok(json!({"action":"baseline"}));
    };
    let engine = wf.config().ports.decisions.clone();
    let store = state.store.clone();
    let event = blocking(move || {
        let mut q = EventQuery::after(Seq::new(p.seq.get().saturating_sub(1)).expect("valid seq"));
        q.through_seq = Some(p.seq);
        Ok(store
            .read_page(&q)?
            .events
            .into_iter()
            .find(|e| e.event_id == p.event_id))
    })
    .await?;
    let Some(event) = event else {
        return Ok(json!({"action":"baseline"}));
    };
    let class = match event.event_type.as_str() {
        "THREAD.TURN.COMPLETED" => NotificationClass::Finished,
        "WORKFLOW.STAGE.FAILED" => NotificationClass::Failure,
        "THREAD.STATE.CHANGED" if event.payload["to"] == "waiting_for_approval" => {
            NotificationClass::Approval
        }
        _ => return Ok(json!({"action":"baseline"})),
    };
    let cell = {
        let mut cache = state.notice_cache.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((_, cell)) = cache.iter().find(|(id, _)| *id == event.event_id) {
            cell.clone()
        } else {
            if cache.len() >= 512 {
                let Some(i) = cache.iter().position(|(_, c)| c.initialized()) else {
                    return Ok(json!({"action":"baseline"}));
                };
                cache.remove(i);
            }
            let cell = Arc::new(OnceCell::new());
            cache.push_back((event.event_id, cell.clone()));
            cell
        }
    };
    let summary = summary(&event.payload, class);
    let (action, level) = *cell
        .get_or_init(|| async move {
            tokio::task::spawn_blocking(move || {
                // The notification fork (#204) first; when Jev does not settle it, the P7
                // point and Desktop's own rule decide as before.
                notification_fork(&wf, event.event_id, class, &event.payload).unwrap_or_else(|| {
                    (
                        evaluate(engine.as_ref(), event.event_id, class, &summary),
                        None,
                    )
                })
            })
            .await
            .unwrap_or(("baseline", None))
        })
        .await;
    Ok(match level {
        Some(level) => json!({"action": action, "level": level}),
        None => json!({"action": action}),
    })
}

/// The notification fork (#204): whether to notify, and at what level. Hard caps: a failure or
/// a pending approval always notifies (`normal` or `urgent`); a finished turn may be `quiet`.
/// The rule is `normal`. Jev sees the event's class only; the fork is recorded under the
/// event's run by id. `None` when the rule's level was taken.
fn notification_fork(
    wf: &tamma_workflows::Workflows,
    event_id: uuid::Uuid,
    class: NotificationClass,
    payload: &Value,
) -> Option<NoticeAction> {
    use tamma_workflows::decision::{
        ForkAsk, ForkFacts, WorkflowFork, CHOICE_NORMAL, CHOICE_QUIET, CHOICE_URGENT,
    };
    let allowed: &[&str] = match class {
        NotificationClass::Finished => &[CHOICE_QUIET, CHOICE_NORMAL],
        NotificationClass::Failure | NotificationClass::Approval => &[CHOICE_NORMAL, CHOICE_URGENT],
    };
    let ask =
        ForkAsk::new(WorkflowFork::Notification, allowed, CHOICE_NORMAL)?.with_facts(ForkFacts {
            notification_class: Some(class),
            ..ForkFacts::new(WorkflowFork::Notification)
        });
    let id = |key: &str| payload[key].as_str().unwrap_or_default();
    let run_id = id("workflow_id");
    let project_id = id("project_id");
    let step = wf
        .workflow_fork(project_id, run_id, &format!("notify:{event_id}"), &ask)
        .ok()?;
    if !step.by_jev() {
        return None;
    }
    let action = if step.choice == CHOICE_QUIET {
        "quiet"
    } else {
        "notify"
    };
    Some((action, Some(step.choice)))
}

/// A short summary of the event the notification is about.
fn summary(p: &Value, class: NotificationClass) -> String {
    fn s(v: &Value) -> Option<&str> {
        v.as_str().map(str::trim).filter(|s| !s.is_empty())
    }
    match class {
        NotificationClass::Finished => match (s(&p["summary"]), s(&p["model"])) {
            (Some(summary), _) => format!("An agent turn finished: {summary}"),
            (None, Some(model)) => format!("An agent turn finished ({model})."),
            (None, None) => "An agent turn finished.".into(),
        },
        NotificationClass::Failure => {
            let stage = s(&p["stage_id"]).unwrap_or("A step");
            let failure = &p["failure"];
            match (s(&failure["code"]), s(&failure["message"])) {
                (Some(code), Some(message)) => format!("{stage} failed ({code}): {message}"),
                (_, Some(message)) => format!("{stage} failed: {message}"),
                (Some(code), None) => format!("{stage} failed ({code})."),
                (None, None) => format!("{stage} failed."),
            }
        }
        NotificationClass::Approval => "An agent is waiting for approval.".into(),
    }
}

fn evaluate(
    engine: &dyn DecisionEngine,
    correlation: uuid::Uuid,
    class: NotificationClass,
    summary: &str,
) -> &'static str {
    let mut point = DecisionPoint::new("P7");
    point.correlation_id = Some(correlation);
    point.questions.insert(
        "notify_now".into(),
        Question::Noul {
            instructions: tamma_decide::point_text::P7_NOTIFY_NOW.into(),
        },
    );
    point.map_action = Some(|_, answers| {
        let Answer::Noul { noul } = answers.get("notify_now")? else {
            return None;
        };
        Some(Candidate {
            action: if *noul >= 0.5 { "notify" } else { "quiet" }.into(),
            probability: noul.max(1.0 - noul),
        })
    });
    engine.configure(&mut point);
    if point.mode == DecisionMode::Off {
        return "baseline";
    }
    point.context =
        tamma_decide::point_context::PointContext::p7(engine.context_mode(None), summary);
    let state = DecisionState::Notification(NotificationState { event_class: class });
    let result = engine.evaluate(&point, &state);
    let action = match (point.mode, result.chosen_action.as_str(), class) {
        (DecisionMode::Act, "quiet", NotificationClass::Finished) => "quiet",
        (DecisionMode::Act, "notify", _) => "notify",
        _ => "baseline",
    };
    // Desktop's own rule always notifies, so only a quiet answer changes what happens.
    if action == "quiet" {
        engine.outcome_changed(correlation, &result.inputs_hash);
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use tamma_decide::{test_support::ScriptedEngine, ContextMode, RulesEngine};

    /// Answers every evaluation like the rules engine, remembering the context sent.
    fn engine(mode: ContextMode) -> ScriptedEngine {
        let mut point = DecisionPoint::new("P7");
        point.questions.insert(
            "notify_now".into(),
            Question::Noul {
                instructions: String::new(),
            },
        );
        let state = DecisionState::Notification(NotificationState {
            event_class: NotificationClass::Failure,
        });
        ScriptedEngine::new([RulesEngine.evaluate(&point, &state)]).with_mode(mode)
    }

    #[derive(Debug)]
    struct Observing(ScriptedEngine);
    impl DecisionEngine for Observing {
        fn configure(&self, point: &mut DecisionPoint) {
            point.mode = DecisionMode::Observe;
        }
        fn context_mode(&self, run_id: Option<&str>) -> ContextMode {
            self.0.context_mode(run_id)
        }
        fn evaluate(
            &self,
            point: &DecisionPoint,
            state: &DecisionState,
        ) -> tamma_decide::Evaluation {
            self.0.evaluate(point, state)
        }
    }

    #[test]
    fn full_mode_sends_the_event_summary_and_abstract_mode_none() {
        let payload = json!({"stage_id": "implement",
            "failure": {"code": "test_failed", "message": "2 tests failed in cart"}});
        let summary = summary(&payload, NotificationClass::Failure);
        assert_eq!(
            summary,
            "implement failed (test_failed): 2 tests failed in cart"
        );
        let full = Observing(engine(ContextMode::Full));
        evaluate(
            &full,
            uuid::Uuid::now_v7(),
            NotificationClass::Failure,
            &summary,
        );
        let sent = full.0.contexts.lock().unwrap()[0].clone().unwrap();
        assert_eq!(sent.get("summary"), Some(summary.as_str()));
        let none = Observing(engine(ContextMode::Abstract));
        evaluate(
            &none,
            uuid::Uuid::now_v7(),
            NotificationClass::Failure,
            &summary,
        );
        assert_eq!(none.0.contexts.lock().unwrap()[0], None);
        assert_eq!(
            super::summary(&json!({}), NotificationClass::Approval),
            "An agent is waiting for approval."
        );
    }
    #[derive(Debug)]
    struct Answering(Option<Answer>);
    impl DecisionEngine for Answering {
        fn configure(&self, point: &mut DecisionPoint) {
            point.mode = DecisionMode::Act;
        }
        fn evaluate(
            &self,
            point: &DecisionPoint,
            state: &DecisionState,
        ) -> tamma_decide::Evaluation {
            let mut result = RulesEngine.evaluate(point, state);
            let answers = self
                .0
                .clone()
                .map(|a| ("notify_now".into(), a))
                .into_iter()
                .collect();
            if let Some(candidate) = point.map_action.unwrap()(point, &answers) {
                if let Some(Answer::Noul { noul }) = self.0.as_ref() {
                    assert_eq!(candidate.probability, noul.max(1.0 - noul));
                }
                result.chosen_action = candidate.action;
            } else {
                result.chosen_action = "baseline".into();
            }
            result
        }
    }

    #[test]
    fn a_notification_answer_reaches_the_action_for_the_committed_event_class() {
        use NotificationClass::{Approval, Failure, Finished};
        let id = uuid::Uuid::now_v7();
        for (noul, class, action) in [
            (0.25, Finished, "quiet"),
            (0.25, Failure, "baseline"),
            (0.25, Approval, "baseline"),
            (0.5, Finished, "notify"),
            (0.75, Failure, "notify"),
        ] {
            assert_eq!(
                evaluate(
                    &Answering(Some(Answer::Noul { noul })),
                    id,
                    class,
                    "fixture"
                ),
                action
            );
        }
        for answer in [
            None,
            Some(Answer::Choice {
                choice: "quiet".into(),
                confidence: 1.0,
                probabilities: Default::default(),
            }),
        ] {
            assert_eq!(
                evaluate(&Answering(answer), id, Finished, "fixture"),
                "baseline"
            );
        }
    }

    /// An acting Jev that always picks `pick` for the decision module.
    #[derive(Debug)]
    struct Picks(&'static str);
    impl DecisionEngine for Picks {
        fn decision_module_act_enabled(&self) -> bool {
            true
        }
        fn evaluate(
            &self,
            point: &DecisionPoint,
            state: &DecisionState,
        ) -> tamma_decide::Evaluation {
            let mut e = RulesEngine.evaluate(point, state);
            let choice = |c: &str| Answer::Choice {
                choice: c.into(),
                confidence: 0.9,
                probabilities: std::collections::BTreeMap::from([(c.to_owned(), 0.95)]),
            };
            e.engine = "jev".into();
            e.fallback_reason = None;
            e.chosen_action = self.0.into();
            e.answers = std::collections::BTreeMap::from([
                ("escalate".to_owned(), choice("proceed")),
                ("choice".to_owned(), choice(self.0)),
            ]);
            e
        }
    }

    fn workflows(pick: &'static str) -> (tempfile::TempDir, tamma_workflows::Workflows) {
        let dir = tempfile::tempdir().unwrap();
        let root = tamma_core::StateRoot::open(&dir.path().join("state")).unwrap();
        let mut cfg = crate::DaemonConfig::new(root);
        cfg.workflows.ports.decisions = Arc::new(Picks(pick));
        let wf =
            tamma_workflows::Workflows::open(cfg.workflows, tamma_workflows::null_sink()).unwrap();
        (dir, wf)
    }

    /// #204: the notification fork offers only the levels its class allows. A failure or an
    /// approval always notifies; only a finished turn may be quiet.
    #[test]
    fn the_notification_fork_keeps_failures_and_approvals_loud() {
        let payload = json!({"workflow_id": "wf-1", "project_id": "p1"});
        let cases = [
            (
                "quiet",
                NotificationClass::Finished,
                Some(("quiet", Some("quiet"))),
            ),
            ("quiet", NotificationClass::Failure, None),
            ("quiet", NotificationClass::Approval, None),
            (
                "urgent",
                NotificationClass::Approval,
                Some(("notify", Some("urgent"))),
            ),
            ("urgent", NotificationClass::Finished, None),
            ("normal", NotificationClass::Failure, None),
        ];
        for (pick, class, expected) in cases {
            let (_dir, wf) = workflows(pick);
            assert_eq!(
                notification_fork(&wf, uuid::Uuid::now_v7(), class, &payload),
                expected,
                "{pick} for {class:?}"
            );
        }
    }
}
