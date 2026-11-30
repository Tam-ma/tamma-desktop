//! Local decision service. Credential operations and evaluation run on blocking workers.
mod keychain;
use crate::{
    ipc::{
        router::{params, ServerState},
        rpc::RpcError,
    },
    DaemonConfig,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use tamma_connectors::{
    http::HttpTransport,
    vault::{Secret, SecretRef, SecretVault},
};
use tamma_core::{ErrorCode, EventType, NewEvent};
use tamma_decide::{
    DecisionEngine, DecisionMode, DecisionPoint, DecisionState, Evaluation, JevEngine, RulesEngine,
    DECISION_EVALUATED,
};
use tamma_store::{AppendRequest, Store};

#[derive(Debug)]
pub(crate) struct DecisionService {
    enabled: bool,
    vault: Arc<dyn SecretVault>,
    transport: Arc<dyn HttpTransport>,
    store: Store,
    catalog: std::sync::OnceLock<std::sync::Weak<tamma_threads::Threads>>,
    engine: Mutex<Option<Arc<JevEngine>>>,
}
impl DecisionService {
    pub fn new(config: &DaemonConfig, store: Store) -> Self {
        let root = config.state_root.path();
        let scope = hex::encode(Sha256::digest(root.as_os_str().as_encoded_bytes()));
        Self {
            enabled: config.jev_enabled,
            vault: Arc::new(keychain::Keychain(scope)),
            transport: config.connectors.transport.clone(),
            store,
            catalog: Default::default(),
            engine: Mutex::default(),
        }
    }
    pub fn attach_catalog(&self, catalog: &Arc<tamma_threads::Threads>) {
        let _ = self.catalog.set(Arc::downgrade(catalog));
    }
    fn settings(&self) -> Option<tamma_decide::DecisionSettings> {
        self.catalog.get()?.upgrade()?.decision_settings()
    }
    fn key(&self) -> tamma_connectors::Result<Option<Secret>> {
        let r = SecretRef {
            backend: self.vault.backend().into(),
            account_id: "jev".into(),
            generation: 1,
        };
        match self.vault.resolve("jev", &r) {
            Ok(s) => Ok(Some(s)),
            Err(e) if e.code == ErrorCode::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    pub fn initialize(&self) {
        if self.enabled {
            let mut engine = self.engine.lock().unwrap_or_else(|p| p.into_inner());
            *engine = JevEngine::gated(true, self.key().ok().flatten(), self.transport.clone())
                .map(Arc::new);
        }
    }
    fn update(&self, key: Option<Secret>) -> tamma_connectors::Result<()> {
        let mut engine = self.engine.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(secret) = &key {
            self.vault.stage("jev", 1, secret)?;
        } else {
            self.vault.prune("jev", None)?;
        }
        *engine = JevEngine::gated(self.enabled, key, self.transport.clone()).map(Arc::new);
        Ok(())
    }
    fn record(&self, point: &DecisionPoint, e: &Evaluation) -> bool {
        let correlation = point.correlation_id.unwrap_or_else(uuid::Uuid::now_v7);
        let event = |name: &str, payload: Value| {
            let mut event =
                NewEvent::new(EventType::parse(name).expect("static event name"), payload);
            event.correlation_id = Some(correlation);
            event
        };
        let mut payload = json!(e);
        payload["mode"] = json!(point.mode);
        payload["kind"] = json!(DECISION_EVALUATED);
        let mut events = vec![event(tamma_decide::DECISION_EVENT_TYPE, payload)];
        if e.input_tokens > 0 {
            events.push(event(tamma_providers::events::TURN_COMPLETED,json!({"accountId":"TypeSafe/Jev","model":e.model,"usage":{"input_tokens":e.input_tokens,"output_tokens":0,"cost_usd":e.cost_usd}})));
        }
        self.store.append(AppendRequest::events(events)).is_ok()
    }
}
impl DecisionEngine for DecisionService {
    fn configure(&self, point: &mut DecisionPoint) {
        if self.enabled {
            if let Some(settings) = self.settings().filter(|s| s.consent) {
                if let Some(policy) = settings.points.get(&point.id) {
                    policy.apply(point);
                    return;
                }
            }
        }
        tamma_decide::PointPolicy::default().apply(point);
    }
    fn evaluate_built(
        &self,
        point: &DecisionPoint,
        state: Result<DecisionState, &'static str>,
    ) -> Evaluation {
        match state {
            Ok(state) => self.evaluate(point, &state),
            Err(_) => {
                let rejected = RulesEngine::rejected_state(point);
                if !self.record(point, &rejected) {
                    tracing::warn!("decision ledger unavailable");
                }
                rejected
            }
        }
    }
    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        let mut result = RulesEngine.evaluate(point, state);
        result.fallback_reason = if !self.enabled {
            Some("flag_off".into())
        } else if point.mode == DecisionMode::Off {
            Some("point_off".into())
        } else {
            let engine = self
                .engine
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            if let Some(engine) = engine {
                match self.settings() {
                    Some(settings) if settings.consent => {
                        let mut effective = point.clone();
                        let policy = settings.points.get(&point.id);
                        if let Some(policy) = policy {
                            effective.mode = effective.mode.min(policy.mode);
                            effective.deadline = effective
                                .deadline
                                .min(std::time::Duration::from_millis(policy.deadline_ms));
                            effective.retry_budget =
                                effective.retry_budget.min(policy.retry_budget);
                            effective.thresholds.retain(|action, value| {
                                if let Some(floor) = policy.thresholds.get(action) {
                                    *value = value.max(*floor);
                                    true
                                } else {
                                    false
                                }
                            });
                            result = engine.evaluate(&effective, state);
                            result.fallback_reason.take()
                        } else {
                            Some("invalid_point".into())
                        }
                    }
                    _ => Some("consent_required".into()),
                }
            } else {
                Some("missing_key".into())
            }
        };
        if !self.record(point, &result) {
            tracing::warn!("decision ledger unavailable");
            result.chosen_action = "baseline".into();
            result.engine = "rules".into();
            result.fallback_reason = Some("ledger_unavailable".into());
        }
        result
    }
}
pub(crate) async fn dispatch(
    state: &ServerState,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let svc = state
        .decisions
        .clone()
        .ok_or_else(|| RpcError::new(ErrorCode::Internal, "decision service unavailable"))?;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Set {
        key: String,
    }
    enum Op {
        Set(Secret),
        Clear,
        Check,
    }
    let op = match method {
        "decision.key.set" => Op::Set(
            Secret::new(
                params::<Set>(raw)
                    .map_err(|_| {
                        RpcError::new(ErrorCode::InvalidParams, "expected a decision key")
                    })?
                    .key,
            )
            .map_err(|e| RpcError::new(e.code, e.message))?,
        ),
        "decision.key.clear" => Op::Clear,
        "decision.key.check" => Op::Check,
        _ => {
            return Err(RpcError::new(
                ErrorCode::MethodNotFound,
                "unknown decision key method",
            ))
        }
    };
    tokio::task::spawn_blocking(move || {
        let present = match op {
            Op::Set(key) => svc.update(Some(key)).map(|()| true),
            Op::Clear => svc.update(None).map(|()| false),
            Op::Check => svc.key().map(|k| k.is_some()),
        }
        .map_err(|e| RpcError::new(e.code, e.message))?;
        Ok(json!({"present":present}))
    })
    .await
    .map_err(|_| RpcError::new(ErrorCode::Internal, "decision credential task failed"))?
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use tamma_connectors::{http::HttpResponse, testing::Scripted, vault::MemoryVault};
    use tamma_core::{Seq, StateRoot};
    use tamma_decide::{Question, StateBuilder, DECISION_EVENT_TYPE};

    #[test]
    fn gates_key_lifecycle_and_correlated_usage() {
        let dir = tempfile::tempdir().unwrap();
        let root = StateRoot::open(dir.path()).unwrap();
        let store = Store::open(&root, Default::default()).unwrap();
        let config = DaemonConfig::new(root);
        let wire = Arc::new(Scripted::new());
        let mut service = DecisionService::new(&config, store.clone());
        service.vault = Arc::new(MemoryVault::default());
        let catalog = Arc::new(
            tamma_threads::Threads::open(config.threads.clone(), tamma_threads::null_sink())
                .unwrap(),
        );
        service.attach_catalog(&catalog);
        service.transport = wire.clone();
        service.enabled = false;
        let mut point = DecisionPoint::new("P2");
        point.mode = DecisionMode::Observe;
        point.correlation_id = Some(uuid::Uuid::now_v7());
        point.questions.insert(
            "gap".into(),
            Question::Noul {
                instructions: "Missing goal?".into(),
            },
        );
        let state = StateBuilder::default().build().unwrap();
        service
            .update(Some(Secret::new("fixture").unwrap()))
            .unwrap();
        assert!(service.engine.lock().unwrap().is_none());
        assert_eq!(
            service.evaluate(&point, &state).fallback_reason.as_deref(),
            Some("flag_off")
        );
        service.update(None).unwrap();
        service.enabled = true;
        service.initialize();
        assert!(service.engine.lock().unwrap().is_none());
        assert_eq!(
            service.evaluate(&point, &state).fallback_reason.as_deref(),
            Some("missing_key")
        );
        service
            .update(Some(Secret::new("fixture").unwrap()))
            .unwrap();
        assert_eq!(
            service.evaluate(&point, &state).fallback_reason.as_deref(),
            Some("consent_required")
        );
        for (path, value) in [
            ("decisions.consent", json!(true)),
            ("decisions.P2.mode", json!("observe")),
        ] {
            catalog
                .call(
                    "config.set_local",
                    "test",
                    json!({"path":path,"value":value}),
                )
                .unwrap();
        }
        service.configure(&mut point);
        assert_eq!(point.mode, DecisionMode::Observe);
        point.mode = DecisionMode::Off;
        assert_eq!(
            service.evaluate(&point, &state).fallback_reason.as_deref(),
            Some("point_off")
        );
        assert!(wire.requests().is_empty());
        point.mode = DecisionMode::Observe;
        wire.on("POST","/systemone",HttpResponse::json(200,&json!({"answers":{"gap":{"type":"noul","noul":0.75}},"model":"jev-1.14.0","usage":{"input_tokens":250}})));
        assert_eq!(service.evaluate(&point, &state).noul("gap"), Some(0.75));
        assert_eq!(wire.requests().len(), 1);
        let events = store
            .read_page(&tamma_store::EventQuery::after(Seq::ZERO))
            .unwrap()
            .events;
        let ledger = &events[events.len() - 2];
        assert_eq!(ledger.event_type.as_str(), DECISION_EVENT_TYPE);
        assert_eq!(ledger.payload["kind"], DECISION_EVALUATED);
        assert_eq!(ledger.payload["mode"], "observe");
        assert_eq!(ledger.payload["chosen_action"], "baseline");
        let usage = events.last().unwrap();
        assert_eq!(Some(usage.correlation_id), point.correlation_id);
        assert_eq!(ledger.correlation_id, usage.correlation_id);
        assert_eq!(usage.payload["usage"]["input_tokens"], 250);
        assert_eq!(
            usage.payload["usage"]["cost_usd"],
            ledger.payload["cost_usd"]
        );
        assert!(!json!(events).to_string().contains("fixture"));
    }
}
