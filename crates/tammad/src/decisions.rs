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
    DecisionEngine, DecisionMode, DecisionPoint, DecisionState, Evaluation, JevEngine,
    ReasoningAnswer, ReasoningError, ReasoningRequest, RulesEngine, DECISION_EVALUATED,
    DEFAULT_NOUL_CERTAINTY,
};
use tamma_store::{AppendRequest, Store};

#[derive(Debug, Default)]
enum KeyCache {
    #[default]
    Unloaded,
    Absent,
    Loaded(Secret),
}

fn key_last4(secret: &Secret) -> Option<String> {
    let chars: Vec<char> = secret.expose().chars().collect();
    if chars.len() < 8 {
        return None;
    }
    Some(chars[chars.len() - 4..].iter().collect())
}

#[derive(Debug)]
pub(crate) struct DecisionService {
    vault: Arc<dyn SecretVault>,
    transport: Arc<dyn HttpTransport>,
    store: Store,
    catalog: std::sync::OnceLock<std::sync::Weak<tamma_threads::Threads>>,
    key_cache: Mutex<KeyCache>,
    pricing: tamma_providers::pricing::Pricing,
}
impl DecisionService {
    pub fn new(config: &DaemonConfig, store: Store) -> Self {
        let root = config.state_root.path();
        let scope = hex::encode(Sha256::digest(root.as_os_str().as_encoded_bytes()));
        let vault: Arc<dyn SecretVault> = config
            .connectors
            .vault
            .clone()
            .unwrap_or_else(|| Arc::new(keychain::Keychain(scope)));
        Self {
            vault,
            transport: config.connectors.transport.clone(),
            store,
            catalog: Default::default(),
            key_cache: Mutex::default(),
            pricing: tamma_providers::pricing::Pricing::load(&config.providers.providers_dir)
                .unwrap_or_default(),
        }
    }
    pub fn attach_catalog(&self, catalog: &Arc<tamma_threads::Threads>) {
        let _ = self.catalog.set(Arc::downgrade(catalog));
    }
    fn settings(&self) -> Option<tamma_decide::DecisionSettings> {
        self.catalog.get()?.upgrade()?.decision_settings()
    }
    pub fn has_consent(&self) -> bool {
        self.settings().is_some_and(|s| s.consent)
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
        let loaded = self.key().ok().flatten();
        let mut cache = self.key_cache.lock().unwrap_or_else(|p| p.into_inner());
        *cache = match loaded {
            Some(secret) => KeyCache::Loaded(secret),
            None => KeyCache::Absent,
        };
    }
    fn cached_key(&self) -> Option<Secret> {
        let mut cache = self.key_cache.lock().unwrap_or_else(|p| p.into_inner());
        match &*cache {
            KeyCache::Loaded(secret) => Some(secret.clone()),
            KeyCache::Absent => None,
            KeyCache::Unloaded => {
                let loaded = self.key().ok().flatten();
                *cache = match loaded.clone() {
                    Some(secret) => KeyCache::Loaded(secret),
                    None => KeyCache::Absent,
                };
                loaded
            }
        }
    }
    fn update(&self, key: Option<Secret>) -> tamma_connectors::Result<Option<String>> {
        let mut cache = self.key_cache.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(secret) = &key {
            self.vault.stage("jev", 1, secret)?;
        } else {
            self.vault.prune("jev", None)?;
        }
        let last4 = key.as_ref().and_then(key_last4);
        *cache = match key {
            Some(secret) => KeyCache::Loaded(secret),
            None => KeyCache::Absent,
        };
        Ok(last4)
    }
    fn key_status(&self) -> tamma_connectors::Result<(bool, Option<String>)> {
        let key = self.key()?;
        let last4 = key.as_ref().and_then(key_last4);
        let present = key.is_some();
        let mut cache = self.key_cache.lock().unwrap_or_else(|p| p.into_inner());
        *cache = match key {
            Some(secret) => KeyCache::Loaded(secret),
            None => KeyCache::Absent,
        };
        Ok((present, last4))
    }
    fn verify_key(&self) -> tamma_connectors::Result<(bool, &'static str)> {
        let key = self.key()?;
        {
            let mut cache = self.key_cache.lock().unwrap_or_else(|p| p.into_inner());
            *cache = match key.clone() {
                Some(secret) => KeyCache::Loaded(secret),
                None => KeyCache::Absent,
            };
        }
        let Some(secret) = key else {
            return Ok((false, "missing"));
        };
        let outcome = JevEngine::check_key(&secret, self.transport.as_ref());
        Ok((outcome.is_valid(), outcome.as_str()))
    }
    fn record(&self, point: &DecisionPoint, e: &Evaluation, usage: &UsageRow<'_>) -> bool {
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
            events.push(event(tamma_providers::events::TURN_COMPLETED,json!({"accountId":"TypeSafe/Jev","model":e.model,"usage":{"input_tokens":e.input_tokens,"output_tokens":e.output_tokens.unwrap_or(0),"cost_usd":e.cost_usd}})));
            events.push(event(
                tamma_providers::events::TURN_USAGE_RECORDED,
                json!(decision_usage_record(&self.pricing, correlation, e, usage)),
            ));
        }
        self.store.append(AppendRequest::events(events)).is_ok()
    }
}
/// Who a Jev call's usage row belongs to: fixed fast decisions (`decisions`) or the
/// orchestrator's reasoning step (`jev`, with its project and run).
pub(crate) struct UsageRow<'a> {
    pub role: &'static str,
    pub scope: &'a tamma_decide::UsageScope,
}
const FAST_DECISIONS: UsageRow<'static> = UsageRow {
    role: "decisions",
    scope: &tamma_decide::UsageScope {
        project_id: None,
        run_id: None,
    },
};

/// The usage record for one Jev call, priced like any other turn.
pub(crate) fn decision_usage_record(
    pricing: &tamma_providers::pricing::Pricing,
    correlation: uuid::Uuid,
    e: &Evaluation,
    usage: &UsageRow<'_>,
) -> tamma_providers::turn_usage::TurnUsageRecord {
    use tamma_providers::turn_usage::{
        price_turn, ModelSource, TokenCount, TurnFacts, TurnTokens, UsageSource,
    };
    let (model, model_source) = match e.model.as_deref().filter(|m| !m.trim().is_empty()) {
        Some(m) => (m.to_owned(), ModelSource::Reported),
        None => ("jev-default".to_owned(), ModelSource::Unresolved),
    };
    let now = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0),
    )
    .unwrap_or(0);
    price_turn(
        pricing,
        TurnFacts {
            turn_id: format!("decision:{correlation}:{}", e.inputs_hash),
            at_ms: now,
            project_id: usage.scope.project_id.clone(),
            run_id: usage.scope.run_id.clone().filter(|r| !r.is_empty()),
            role: usage.role.into(),
            agent_id: "jev".into(),
            account_id: "TypeSafe/Jev".into(),
            provider: "typesafe".into(),
            billing: "api".into(),
            model,
            model_source,
            tokens: TurnTokens {
                input: TokenCount::reported(e.input_tokens),
                output: TokenCount(e.output_tokens),
                cache_read: TokenCount::NOT_REPORTED,
                cache_write: TokenCount::NOT_REPORTED,
                reasoning: TokenCount::NOT_REPORTED,
            },
            usage_source: UsageSource::Turn,
            duration_ms: Some(e.latency_ms),
            provider_reported_cost_micros: None,
            // One request per decision.
            single_request: true,
        },
    )
}

impl DecisionEngine for DecisionService {
    fn reason(
        &self,
        request: &ReasoningRequest,
        usage: &tamma_decide::UsageScope,
    ) -> Result<ReasoningAnswer, ReasoningError> {
        let start = std::time::Instant::now();
        if !self.has_consent() {
            return Err(ReasoningError::NoConsent);
        }
        let engine = JevEngine::gated(true, self.cached_key(), self.transport.clone())
            .ok_or(ReasoningError::NoKey)?;
        let mut point = request.point();
        point.correlation_id = Some(uuid::Uuid::now_v7());
        let result = engine.evaluate_since(&point, &request.state(), start);
        let row = UsageRow {
            role: "jev",
            scope: usage,
        };
        if !self.record(&point, &result, &row) {
            tracing::warn!("decision ledger unavailable");
            return Err(ReasoningError::Unavailable("ledger_unavailable".into()));
        }
        request.answer(&result)
    }
    fn decision_module_act_enabled(&self) -> bool {
        self.settings().is_some_and(|s| s.consent && s.act_enabled) && self.cached_key().is_some()
    }
    fn role_model_pair(&self, role: &str) -> Option<(String, String)> {
        let settings = self.settings().filter(|s| s.consent)?;
        self.cached_key()?;
        let pair = settings.points.get("P3")?.role_models.get(role)?;
        Some((pair.small.clone(), pair.large.clone()))
    }
    fn configure(&self, point: &mut DecisionPoint) {
        if let Some(settings) = self.settings().filter(|s| s.consent) {
            if let Some(policy) = settings.points.get(&point.id) {
                policy.apply(point);
                return;
            }
        }
        tamma_decide::PointPolicy::default().apply(point);
    }
    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        let start = std::time::Instant::now();
        let mut effective = point.clone();
        let configured = (|| -> Result<JevEngine, &'static str> {
            if point.mode == DecisionMode::Off {
                return Err("point_off");
            }
            let settings = self
                .settings()
                .filter(|s| s.consent)
                .ok_or("consent_required")?;
            if point.id == tamma_decide::DECISION_MODULE_POINT_ID {
                if !settings.act_enabled {
                    return Err("act_disabled");
                }
                let engine =
                    JevEngine::gated(settings.consent, self.cached_key(), self.transport.clone())
                        .ok_or("missing_key")?;
                effective.deadline = effective.deadline.min(tamma_decide::MAX_DEADLINE);
                effective.retry_budget = effective.retry_budget.min(1);
                return Ok(engine);
            }
            let policy = settings.points.get(&point.id).ok_or("invalid_point")?;
            let engine =
                JevEngine::gated(settings.consent, self.cached_key(), self.transport.clone())
                    .ok_or("missing_key")?;
            effective.mode = effective.mode.min(policy.mode);
            effective.deadline = effective
                .deadline
                .min(std::time::Duration::from_millis(policy.deadline_ms));
            effective.retry_budget = effective.retry_budget.min(policy.retry_budget);
            // Both the request snapshot and the current policy govern this decision.
            // An omitted Noul threshold has a real default on either side.
            let certainty = "noul_certainty";
            let requested = point.thresholds.get(certainty);
            let current = policy.thresholds.get(certainty);
            effective
                .thresholds
                .retain(|action, value| match policy.thresholds.get(action) {
                    Some(floor) => {
                        *value = value.max(*floor);
                        true
                    }
                    None => false,
                });
            if requested.is_some() || current.is_some() {
                effective.thresholds.insert(
                    certainty.into(),
                    requested
                        .copied()
                        .unwrap_or(DEFAULT_NOUL_CERTAINTY)
                        .max(current.copied().unwrap_or(DEFAULT_NOUL_CERTAINTY)),
                );
            }
            Ok(engine)
        })();
        let mut result = match configured {
            Ok(engine) => engine.evaluate_since(&effective, state, start),
            Err(reason) => {
                let mut e = RulesEngine.evaluate(point, state);
                e.fallback_reason = Some(reason.into());
                e
            }
        };
        result.latency_ms = start.elapsed().as_millis() as u64;
        if !self.record(&effective, &result, &FAST_DECISIONS) {
            tracing::warn!("decision ledger unavailable");
            result.chosen_action = "baseline".into();
            result.engine = "rules".into();
            result.fallback_reason = Some("ledger_unavailable".into());
        }
        result
    }
}
/// `data.code` when the OS credential store cannot be used for the Fast-decisions key.
pub const CODE_KEYCHAIN_UNAVAILABLE: &str = "DECISION.KEYCHAIN_UNAVAILABLE";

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
        Verify,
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
        "decision.key.verify" => Op::Verify,
        _ => {
            return Err(RpcError::new(
                ErrorCode::MethodNotFound,
                "unknown decision key method",
            ))
        }
    };
    tokio::task::spawn_blocking(move || {
        match op {
            Op::Set(key) => svc
                .update(Some(key))
                .map(|last4| json!({"present": true, "last4": last4})),
            Op::Clear => svc
                .update(None)
                .map(|_| json!({"present": false, "last4": null})),
            Op::Check => svc
                .key_status()
                .map(|(present, last4)| json!({"present": present, "last4": last4})),
            Op::Verify => svc
                .verify_key()
                .map(|(valid, status)| json!({"valid": valid, "status": status})),
        }
        .map_err(|e| {
            let internal = e.code == ErrorCode::Internal;
            let err = RpcError::new(e.code, e.message);
            // Only the credential store fails this way here (a missing key is `NotFound`).
            if internal {
                err.with_data(json!({"code": CODE_KEYCHAIN_UNAVAILABLE}))
            } else {
                err
            }
        })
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
    use tamma_decide::{ModelSizeState, Question, RoleKind, SizeBucket, DECISION_EVENT_TYPE};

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
        let mut point = DecisionPoint::new("P3");
        point.mode = DecisionMode::Observe;
        point.correlation_id = Some(uuid::Uuid::now_v7());
        point.questions.insert(
            "gap".into(),
            Question::Noul {
                instructions: "Missing goal?".into(),
            },
        );
        let state = DecisionState::ModelSize(ModelSizeState {
            role: RoleKind::Implementer,
            task_size: SizeBucket::Small,
            line_count_bucket: SizeBucket::Tiny,
        });
        let fake_key = "ts_test_fake_key_9942";
        assert_eq!(
            service
                .update(Some(Secret::new(fake_key).unwrap()))
                .unwrap(),
            Some("9942".into())
        );
        // Key saved, consent off -> blocked with consent_required, zero HTTP calls.
        assert_eq!(
            service.evaluate(&point, &state).fallback_reason.as_deref(),
            Some("consent_required")
        );
        assert!(wire.requests().is_empty());

        // Turn on consent, then clear key -> blocked with missing_key, zero HTTP calls.
        for (path, value) in [
            ("decisions.consent", json!(true)),
            ("decisions.P3.mode", json!("observe")),
            (
                "decisions.P3.role_models.implementer",
                json!({"small":"small-model","large":"large-model"}),
            ),
        ] {
            catalog
                .call(
                    "config.set_local",
                    "test",
                    json!({"path":path,"value":value}),
                )
                .unwrap();
        }
        assert_eq!(service.update(None).unwrap(), None);
        service.initialize();
        assert_eq!(
            service.evaluate(&point, &state).fallback_reason.as_deref(),
            Some("missing_key")
        );
        assert!(service.role_model_pair("implementer").is_none());
        assert!(wire.requests().is_empty());

        // Verify with no key makes zero HTTP requests.
        assert_eq!(service.verify_key().unwrap(), (false, "missing"));
        assert!(wire.requests().is_empty());

        // Save key + consent on -> role_model_pair and evaluate both work without any launch flag.
        assert_eq!(
            service
                .update(Some(Secret::new(fake_key).unwrap()))
                .unwrap(),
            Some("9942".into())
        );
        assert_eq!(service.key_status().unwrap(), (true, Some("9942".into())));
        assert_eq!(
            service.role_model_pair("implementer"),
            Some(("small-model".into(), "large-model".into()))
        );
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
        let ledger = &events[events.len() - 3];
        assert_eq!(ledger.event_type.as_str(), DECISION_EVENT_TYPE);
        assert_eq!(ledger.payload["kind"], DECISION_EVALUATED);
        assert_eq!(ledger.payload["mode"], "observe");
        assert_eq!(ledger.payload["chosen_action"], "baseline");
        let usage = &events[events.len() - 2];
        // Fast decisions are recorded and priced like every other turn.
        let record = events.last().unwrap();
        assert_eq!(
            record.event_type.as_str(),
            tamma_providers::events::TURN_USAGE_RECORDED
        );
        assert_eq!(record.payload["role"], "decisions");
        assert_eq!(record.payload["model"], "jev-1.14.0");
        assert_eq!(record.payload["tokens"]["input"], 250);
        assert_eq!(record.payload["tokens"]["output"], "not_reported");
        assert_eq!(record.payload["cost_basis"], "list_price");
        assert_eq!(record.payload["unit_prices_per_mtok"]["input"], 0.042);
        assert!(record.payload["price_table_version"].is_string());
        assert_eq!(Some(usage.correlation_id), point.correlation_id);
        assert_eq!(ledger.correlation_id, usage.correlation_id);
        assert_eq!(usage.payload["usage"]["input_tokens"], 250);
        assert_eq!(
            usage.payload["usage"]["cost_usd"],
            ledger.payload["cost_usd"]
        );
        assert!(!json!(events).to_string().contains(fake_key));

        // Verify calls free GET /v1/models and handles valid + rejected cleanly.
        wire.on(
            "GET",
            "/v1/models",
            HttpResponse::json(200, &json!({"data": []})),
        );
        assert_eq!(service.verify_key().unwrap(), (true, "valid"));
        wire.on("GET", "/v1/models", HttpResponse::new(401, "{}"));
        assert_eq!(service.verify_key().unwrap(), (false, "rejected"));
        assert_eq!(wire.requests().len(), 3);
        assert_eq!(wire.requests()[1].method, "GET");
        assert_eq!(wire.requests()[1].url, "https://api.typesafe.ai/v1/models");
    }

    #[test]
    fn reasoning_records_a_jev_usage_row_for_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let root = StateRoot::open(dir.path()).unwrap();
        let store = Store::open(&root, Default::default()).unwrap();
        let config = DaemonConfig::new(root);
        let wire = Arc::new(Scripted::new());
        let mut service = DecisionService::new(&config, store.clone());
        service.vault = Arc::new(MemoryVault::default());
        service.transport = wire.clone();
        let catalog = Arc::new(
            tamma_threads::Threads::open(config.threads.clone(), tamma_threads::null_sink())
                .unwrap(),
        );
        service.attach_catalog(&catalog);
        let request = ReasoningRequest::parse(
            json!({"question": "A step failed twice the same way. Retry once more?"}),
        )
        .unwrap();
        let scope = tamma_decide::UsageScope {
            project_id: Some("shop".into()),
            run_id: Some("wf-7".into()),
        };

        // No consent, then no key: typed errors and nothing sent.
        assert_eq!(
            service.reason(&request, &scope),
            Err(ReasoningError::NoConsent)
        );
        catalog
            .call(
                "config.set_local",
                "test",
                json!({"path": "decisions.consent", "value": true}),
            )
            .unwrap();
        service.initialize();
        assert_eq!(service.reason(&request, &scope), Err(ReasoningError::NoKey));
        assert!(wire.requests().is_empty());

        service
            .update(Some(Secret::new("ts_test_fake_key_9942").unwrap()))
            .unwrap();
        wire.on(
            "POST",
            "/systemone",
            HttpResponse::json(
                200,
                &json!({
            "answers": {"answer": {"type": "noul", "noul": 0.2}},
            "model": "jev-1.14.0", "usage": {"input_tokens": 300, "output_tokens": 5}}),
            ),
        );
        let answer = service.reason(&request, &scope).unwrap();
        assert_eq!(answer.yes, Some(0.2));
        assert_eq!(wire.requests().len(), 1);

        let events = store
            .read_page(&tamma_store::EventQuery::after(Seq::ZERO))
            .unwrap()
            .events;
        let record = events.last().unwrap();
        assert_eq!(
            record.event_type.as_str(),
            tamma_providers::events::TURN_USAGE_RECORDED
        );
        let row: tamma_providers::turn_usage::TurnUsageRecord =
            serde_json::from_value(record.payload.clone()).unwrap();
        assert_eq!(row.role, "jev");
        assert_eq!(row.run_id.as_deref(), Some("wf-7"));
        assert_eq!(row.project_id.as_deref(), Some("shop"));
        assert_eq!(row.tokens.input.get(), Some(300));
        assert_eq!(row.tokens.output.get(), Some(5));
        assert!(row.equivalent_cost_micros.is_some_and(|c| c > 0));
        // Per-run totals pick the row up under the `jev` role.
        // Filtering totals by the run returns both the orchestrator's turn and its `jev` call.
        use tamma_providers::turn_usage::{
            price_turn, summarize, GroupBy, ModelSource, TokenCount, TotalsFilter, TurnFacts,
            TurnTokens, UsageSource,
        };
        let orchestrator = price_turn(
            &service.pricing,
            TurnFacts {
                turn_id: "attempt-1".into(),
                at_ms: 0,
                project_id: Some("shop".into()),
                run_id: Some("wf-7".into()),
                role: "orchestrator".into(),
                agent_id: "orc-shop".into(),
                account_id: "claude-work".into(),
                provider: "anthropic".into(),
                billing: "subscription".into(),
                model: "claude-sonnet-4-5".into(),
                model_source: ModelSource::Reported,
                tokens: TurnTokens {
                    input: TokenCount::reported(1_000),
                    output: TokenCount::reported(100),
                    ..TurnTokens::default()
                },
                usage_source: UsageSource::Turn,
                duration_ms: None,
                provider_reported_cost_micros: None,
                single_request: false,
            },
        );
        let filter = TotalsFilter {
            run_id: Some("wf-7".into()),
            ..TotalsFilter::default()
        };
        let totals = summarize([&row, &orchestrator], &filter, &[GroupBy::Role]);
        let roles: Vec<(&str, u64)> = totals.groups[&GroupBy::Role]
            .iter()
            .map(|g| (g.key.as_str(), g.turns))
            .collect();
        assert_eq!(roles, vec![("jev", 1), ("orchestrator", 1)]);
        assert_eq!(totals.total.turns, 2);
        let jev = &totals.groups[&GroupBy::Role][0];
        assert!(jev.equivalent_cost_micros > 0);

        // An empty run id is no run.
        let empty = tamma_decide::UsageScope {
            project_id: None,
            run_id: Some(String::new()),
        };
        let record = decision_usage_record(
            &service.pricing,
            uuid::Uuid::now_v7(),
            &Evaluation {
                engine: "jev".into(),
                input_tokens: 1,
                ..RulesEngine.evaluate(&request.point(), &request.state())
            },
            &UsageRow {
                role: "jev",
                scope: &empty,
            },
        );
        assert_eq!(record.run_id, None);
        // The question text stays out of the ledger.
        assert!(
            !json!(events.iter().map(|e| &e.payload).collect::<Vec<_>>())
                .to_string()
                .contains("Retry once more")
        );
    }

    #[test]
    fn decision_module_act_requires_consent_key_and_toggle() {
        let dir = tempfile::tempdir().unwrap();
        let root = StateRoot::open(dir.path()).unwrap();
        let store = Store::open(&root, Default::default()).unwrap();
        let config = DaemonConfig::new(root);
        let wire = Arc::new(Scripted::new());
        let mut service = DecisionService::new(&config, store);
        service.vault = Arc::new(MemoryVault::default());
        service.transport = wire.clone();
        let catalog = Arc::new(
            tamma_threads::Threads::open(config.threads.clone(), tamma_threads::null_sink())
                .unwrap(),
        );
        service.attach_catalog(&catalog);
        let service = Arc::new(service);

        // Default: consent=false, act_enabled=false, key=absent -> acting is disabled.
        assert!(!service.decision_module_act_enabled());

        // Key + consent, but act_enabled=false -> still disabled.
        service
            .update(Some(Secret::new("ts_test_fake_key_9942").unwrap()))
            .unwrap();
        catalog
            .call(
                "config.set_local",
                "test",
                json!({"path": "decisions.consent", "value": true}),
            )
            .unwrap();
        assert!(!service.decision_module_act_enabled());

        // Turn act_enabled=true -> now active!
        catalog
            .call(
                "config.set_local",
                "test",
                json!({"path": "decisions.act_enabled", "value": true}),
            )
            .unwrap();
        assert!(service.decision_module_act_enabled());

        // Removing key disables acting immediately.
        service.update(None).unwrap();
        assert!(!service.decision_module_act_enabled());

        // Restoring key re-enables; revoking consent disables acting immediately.
        service
            .update(Some(Secret::new("ts_test_fake_key_9942").unwrap()))
            .unwrap();
        assert!(service.decision_module_act_enabled());
        catalog
            .call(
                "config.set_local",
                "test",
                json!({"path": "decisions.consent", "value": false}),
            )
            .unwrap();
        assert!(!service.decision_module_act_enabled());

        // Re-enable consent and run DecisionModule with JevDecider::from_engine.
        catalog
            .call(
                "config.set_local",
                "test",
                json!({"path": "decisions.consent", "value": true}),
            )
            .unwrap();
        wire.on(
            "POST",
            "/systemone",
            HttpResponse::json(
                200,
                &json!({
                    "model": tamma_decide::MODEL,
                    "usage": {"input_tokens": 30},
                    "answers": {
                        "escalate": {
                            "type": "choice",
                            "choice": "escalate",
                            "confidence": 0.9,
                            "probabilities": {"proceed": 0.1, "escalate": 0.9}
                        },
                        "choice": {
                            "type": "choice",
                            "choice": "allow_once",
                            "confidence": 0.9,
                            "probabilities": {"allow_once": 0.9, "deny": 0.1}
                        }
                    }
                }),
            ),
        );
        let req = tamma_decide::decision::DecisionRequest {
            project_id: "proj-1".into(),
            run_id: "run-1".into(),
            kind: tamma_decide::decision::DecisionKind::ToolApproval,
            action: tamma_decide::decision::ActionRef::single(
                "tool:file_read",
                "Read project file",
                75,
            ),
            concrete: tamma_decide::decision::LocalContext::default(),
            abstract_view: tamma_decide::decision::AbstractContext::new(
                "tool:file_read",
                tamma_decide::decision::ActionCategory::CodeRead,
                75,
            ),
            choices: tamma_decide::decision::ChoiceSet::tool_approval(),
        };
        let decider = Arc::new(tamma_decide::decision::JevDecider::from_engine(service));
        let d = tamma_decide::decision::DecisionModule::new(
            85,
            decider,
            Arc::new(tamma_decide::decision::NoopAuditSink),
        )
        .decide(&req);
        assert!(d.escalate);
        assert_eq!(
            d.decider,
            tamma_decide::decision::DeciderKind::FastDecisions
        );
        assert_eq!(wire.requests().len(), 1);
    }

    #[test]
    fn key_last4_omits_short_secrets() {
        assert_eq!(key_last4(&Secret::new("short").unwrap()), None);
        assert_eq!(key_last4(&Secret::new("1234567").unwrap()), None);
        assert_eq!(
            key_last4(&Secret::new("12345678").unwrap()),
            Some("5678".into())
        );
        assert_eq!(
            key_last4(&Secret::new("ts_test_fake_key_9942").unwrap()),
            Some("9942".into())
        );
    }

    #[test]
    fn v0_1_11_persisted_p1_p2_does_not_block_p3_p7_evaluation() {
        let dir = tempfile::tempdir().unwrap();
        let root = StateRoot::open(dir.path()).unwrap();
        let store = Store::open(&root, Default::default()).unwrap();
        let config = DaemonConfig::new(root);
        let wire = Arc::new(Scripted::new());
        let mut service = DecisionService::new(&config, store);
        service.vault = Arc::new(MemoryVault::default());
        service.transport = wire.clone();

        // Seed v0.1.11-shaped global decisions.toml with P1–P7 + consent=true.
        let global_dir = config.threads.global_dir.as_ref().unwrap();
        std::fs::create_dir_all(global_dir).unwrap();
        std::fs::write(
            global_dir.join("decisions.toml"),
            r#"consent = true

[P1]
mode = "act"
thresholds = { propose_work = 0.8 }
deadline_ms = 1500
retry_budget = 1

[P2]
mode = "observe"
thresholds = {}
deadline_ms = 1500
retry_budget = 1

[P3]
mode = "observe"
thresholds = {}
deadline_ms = 1500
retry_budget = 1

[P3.role_models.implementer]
small = "small-model"
large = "large-model"

[P4]
mode = "observe"
thresholds = {}
deadline_ms = 1500
retry_budget = 1

[P5]
mode = "off"
thresholds = {}
deadline_ms = 1500
retry_budget = 1

[P6]
mode = "off"
thresholds = {}
deadline_ms = 1500
retry_budget = 1

[P7]
mode = "off"
thresholds = {}
deadline_ms = 1500
retry_budget = 1
"#,
        )
        .unwrap();

        let catalog = Arc::new(
            tamma_threads::Threads::open(config.threads.clone(), tamma_threads::null_sink())
                .unwrap(),
        );
        service.attach_catalog(&catalog);
        service
            .update(Some(Secret::new("ts_test_fake_key_9942").unwrap()))
            .unwrap();

        assert!(service.has_consent());
        assert_eq!(
            service.role_model_pair("implementer"),
            Some(("small-model".into(), "large-model".into()))
        );

        let mut point = DecisionPoint::new("P3");
        service.configure(&mut point);
        assert_eq!(point.mode, DecisionMode::Observe);
        point.questions.insert(
            "gap".into(),
            Question::Noul {
                instructions: "Test?".into(),
            },
        );
        wire.on(
            "POST",
            "/systemone",
            HttpResponse::json(
                200,
                &json!({"answers": {"gap": {"type": "noul", "noul": 0.8}}, "model": "jev-1.14.0", "usage": {"input_tokens": 100}}),
            ),
        );
        let state = DecisionState::ModelSize(ModelSizeState {
            role: RoleKind::Implementer,
            task_size: SizeBucket::Small,
            line_count_bucket: SizeBucket::Tiny,
        });
        let eval = service.evaluate(&point, &state);
        assert_eq!(eval.engine, "jev");
        assert_eq!(eval.fallback_reason, None);
        assert_eq!(eval.noul("gap"), Some(0.8));
        assert_eq!(wire.requests().len(), 1);
    }
}

#[cfg(test)]
mod gate_tests;
