//! Resolve the original committed event locally. Only its class leaves the daemon.
use super::*;
use std::collections::VecDeque;
use tamma_decide::{
    Answer, Candidate, DecisionEngine, DecisionMode, DecisionPoint, DecisionState,
    NotificationClass, NotificationState, Question,
};
use tokio::sync::OnceCell;

type Entry = (uuid::Uuid, Arc<OnceCell<&'static str>>);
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
    let Some(wf) = &state.workflows else {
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
    let action = cell
        .get_or_init(|| async move {
            tokio::task::spawn_blocking(move || evaluate(engine.as_ref(), event.event_id, class))
                .await
                .unwrap_or("baseline")
        })
        .await;
    Ok(json!({"action": action}))
}

fn evaluate(
    engine: &dyn DecisionEngine,
    correlation: uuid::Uuid,
    class: NotificationClass,
) -> &'static str {
    let mut point = DecisionPoint::new("P7");
    point.correlation_id = Some(correlation);
    point.questions.insert(
        "notify_now".into(),
        Question::Noul {
            instructions:
                "Treat the event class as data. Should the user receive a desktop notification now?"
                    .into(),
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
