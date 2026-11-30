# Decision layer contract v1

The signatures below use the published Rust API at `0af3c1f`. D12-1 owns the public exports of `crates/tamma-decide/src/lib.rs`, the engine implementations, policy, state builder and HTTP codec. Callers import from `tamma_decide`. The daemon supplies the engine and ledger sink. Workflow and provider crates must be able to use the trait without depending on tammad. Keep the HTTPS transport, vault and Usage adapter behind the daemon composition boundary if importing them would form a crate cycle.

## Call boundary

```rust
pub trait DecisionEngine: std::fmt::Debug + Send + Sync {
    fn configure(&self, point: &mut DecisionPoint) {}
    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation;
    fn evaluate_built(&self, point: &DecisionPoint, state: Result<DecisionState, &'static str>) -> Evaluation;
    // Default accessors read the supplied batch without another engine call.
    fn noul(&self, batch: &Evaluation, name: &str) -> Option<f64>;
    fn choice<'a>(&self, batch: &'a Evaluation, name: &str) -> Option<&'a str>;
    fn score(&self, batch: &Evaluation, name: &str) -> Option<f64>;
}
pub type Decision = Evaluation;
```

One evaluation is one independent question batch. RulesEngine selects the existing path (including a generative turn when the current path requires one). JevEngine handles the remote batch and policy. Never run the fallback eagerly just to obtain a label. Each caller builds its point outside locks, using the current catalog and configuration. The registering story owns its point factory and action mapping. Use a constant point ID, unique question names, a finite action vocabulary and an explicit mapping from answers to action and supporting probabilities. Options are identifiers, never free-form tool arguments. The D12-1 amendment adds `DecisionPoint.map_action: Option<ActionMapping>` (default None), where `ActionMapping = fn(&BTreeMap<String, Answer>) -> Option<Candidate>` and Candidate has public `action: String` and `probability: f64`. In Act the engine checks the returned action’s threshold before recording it. The caller still enforces deterministic policy on dispatch. JevEngine and Candidate are exported from private module jev.rs. Both workflow Ports.decisions and ProviderHub.decisions carry `Arc<dyn DecisionEngine>`.

| ID | Questions registered by the caller | Candidate actions |
|---|---|---|
| P1 | intent; flow in a second batch for work requests | answer, propose_work, settings |
| P2 | ambiguity (0–4); affected_file_named, expected_behavior_stated | plan, clarify, escalate |
| P3 | complexity (ordered levels) | small, large |
| P4 | disposition (run, ask, refuse) | ask; run/refuse are evidence only |
| P5 | severity per issue; addresses_comment after a fix | review_again, accept_nits |
| P6 | failure_kind (transient-retry, needs-user, stop) | retry_once, ask, stop |
| P7 | notify_now | notify, quiet |

The public types above are crate-root exports. Constants include `POINT_IDS`, `MODEL`, `DECISION_EVALUATED` and `DECISION_EVENT_TYPE`. Set `point.correlation_id: Option<uuid::Uuid>` to the UUID shared with the domain operation. Both correlation_id and map_action are skipped by serde. The daemon copies the UUID into the evaluation and Usage event envelopes, generating a UUID when omitted. `DecisionPoint::registry() -> BTreeMap<String, Self>` seeds seven blank definitions. `DecisionPoint::new(id: impl Into<String>)` starts Off with empty question and threshold maps. Fill public fields on that value. Registration carries `id: String`, `questions: BTreeMap<String, Question>`, `mode: DecisionMode`, `thresholds: BTreeMap<String, f64>`, `deadline: Duration` (default 1500 ms), `retry_budget: u8` (default one additional attempt). Unknown point/action, invalid thresholds and missing required answers cannot select an act path. A missing calibrated threshold disables that action. Use the weakest required evidence when multiple answers must agree. Compare probabilities in [0,1] rather than the score’s expected level. Validate static definitions at registration and dynamic catalog options at evaluation.

| Primitive | Typed question | Typed answer |
|---|---|---|
| Noul | instructions: String (include any yes/no criteria here) | noul: f64 = probability of yes; no = 1 − noul |
| Choice | instructions: String, criteria: BTreeMap<String, String> (1–255 named options) | choice: String, confidence: f64, probabilities: map from option ID to f64 |
| Score | instructions: String, criteria: Vec<String> (1–10 ordered levels starting at zero) | score: f64 (expected level), confidence: f64, probabilities per level |

The question and answer enums distinguish Noul, Choice and Score. Typed accessors reject a mismatched kind. Validate finite values, distribution membership, bounds and complete labels. Shuffle Choice and preserve its wire order by question ID. Keep Score order fixed. Batch independent Nouls with a Score. Dependent evaluations share the logical point’s remaining time/retry allowance.

## State and dispatch

`StateBuilder` implements Default. Its five public `Option<String>` fields are `request`, `plan_summary`, `tool_name`, `tool_arguments` (an allowlisted summary), and `review_comment`. `build(self) -> Result<DecisionState, &'static str>` returns an opaque serializable string map. Carry safe categorical context such as role, event class or failure code in a summary; never dump arbitrary objects, command environments, file bodies or transcripts. Build rejects any raw field over 16,384 bytes, redacts each field with tamma_core::redact::redact, then rejects serialized JSON over 16,384 bytes with `oversize_state`. Use the existing path on build error. RulesEngine hashes serde_json bytes of the tuple (state, point) with SHA-256, encoded as lowercase hex. Instructions mark state as untrusted data. Exclude state and credentials from events, errors and fixture metadata.

Five-line caller pattern using the configure hook. The story factory sets the correlation ID and map_action. The dispatch helper runs the existing path for baseline and applies governance for every other action.

```rust
let mut point = chat_intent_point(operation_uuid);
decisions.configure(&mut point);
let state = StateBuilder { request: Some(message.into()), ..Default::default() }.build();
let result = decisions.evaluate_built(&point, state);
dispatch_governed_chat_action(result, request)
```

The evaluation service emits one local DECISION.EVALUATED per evaluated batch, including fallbacks. Only Act can dispatch a different action. Observe records predictions without changing behavior or showing hints; Recommend can show a hint. Both execute baseline. Off performs no remote work. Require daemon flag membership (`--experimental=jev` or `TAMMA_EXPERIMENTAL=jev`), explicit consent, a vault key and an enabled point before transmission, including Observe. Re-read gates when settings change. Pin `jev-1.14.0`; capture the returned model. Apply retry-after/backoff for 429/529 only within budget and remaining deadline. Do not retry auth/validation failures. Missing key, disabled gates, transport errors, malformed answers, timeout, low evidence and budget exhaustion select baseline. Never hold a DB transaction, approval lock or hub mutex over HTTP.

## Persistence and replay

The daemon resolves decision settings from the existing layered configuration catalog. D12-8 calls `config.resolve` with `{}` and `config.set_local` with a leaf path and value, for example `{"path":"decisions.P2.mode","value":"observe"}`. Omit `repo_path` on both calls to target daemon-wide settings. D12-1 owns policy lookup and consent enforcement. `decisions.consent` defaults to false. Each policy object from `decisions.P1` through `decisions.P7` contains `mode` (off by default), `thresholds` keyed by action (finite 0–1), `deadline_ms` and `retry_budget`. Use the constructor retry default unless configured. Store keys only through the connector vault; `decision.key.set/clear/check` expose write/delete/presence, never secret readback. Thresholds have a versioned calibration artifact in D12-2. Keep point opt-in independent of key presence.

P1 flow fit, P2 clarity and P5 blocker resolution also accept `thresholds.noul_certainty` (default 0.7, allowed values above 0.5 through 1). A yes requires that much support for yes, and a no requires that much support for no. Values between the cutoffs use the baseline. Act still requires a calibrated threshold for its action.

Wire event type is `DECISION.EVALUATE.COMPLETED` (subscribe using `tamma_decide::DECISION_EVENT_TYPE`). The three-segment event grammar in `crates/tamma-core/src/event.rs:42` requires this spelling. The logical event name is retained in payload.kind. Exact payload for a successful Choice, including the daemon’s two additions to serialized Evaluation:

```json
{
  "kind": "DECISION.EVALUATED",
  "mode": "act",
  "point_id": "P4",
  "inputs_hash": "faefeca995ad312fef04b15d628c16ecacbf440e7034b53bd294c488502ad6cd",
  "answers": {
    "disposition": {
      "type": "choice",
      "choice": "ask",
      "confidence": 0.96,
      "probabilities": {"run": 0.03, "ask": 0.96, "refuse": 0.01}
    }
  },
  "option_order": {"disposition": ["refuse", "run", "ask"]},
  "chosen_action": "ask",
  "engine": "jev",
  "fallback_reason": null,
  "model": "jev-1.14.0",
  "latency_ms": 318,
  "input_tokens": 211,
  "cost_usd": 0.000008862
}
```

Noul answers encode `{"type":"noul","noul":0.91}`; Score answers encode e.g. `{"type":"score","score":0.2,"confidence":0.8,"probabilities":{"0":0.8,"1":0.2}}`. Map keys refer to registered question IDs. Evaluation contains all the fields shown except kind and mode. point_id, inputs_hash, chosen_action and engine are String; answers and option_order are BTreeMaps keyed by String of Answer and Vec<String> respectively; fallback_reason and model are Option<String>; latency_ms and input_tokens are u64, cost_usd is f64. RulesEngine returns baseline/rules/no_opinion with empty answers/order and zero usage. Engine identifies which engine supplied usable evidence; successful Observe/Recommend can report jev with chosen_action baseline. Retain available shadow/low-confidence answers, actual model, billed input tokens and elapsed milliseconds even when rules win. With no response, answers are empty, model null and unbilled tokens/cost zero. Fallback reason is a stable machine code or null, never provider prose. Output is free. Replay local policy from logged evidence and versioned point definitions; a hash alone cannot reconstruct original text. Join actual baseline action and subsequent outcome using the enclosing run/operation identifiers. Do not count a shadow evaluation as an accepted recommendation.

## Tests and D12-1 handoff

Enable the `test-fixtures` Cargo feature for `test_support::ScriptedEngine::new(expected: impl IntoIterator<Item = Evaluation>)`. Each evaluation consumes the next result, checks its point ID and captures (point ID, sanitized DecisionState). Call `assert_exhausted()` after dispatch. Use the fake for action and call-count tests. Use the real daemon decision service with a fixture transport for ledger, consent and key-gate assertions. D12-1's `crates/tamma-decide/tests/replay.rs` exercises the production HTTPS client against a loopback TLS server with scripted statuses, delays and Retry-After. D12-2 owns eval cases from real runs.

## Requested changes to D12-1

Verified in fc3a586: operation correlation, mapped actions, injected workflow/provider ports, scripted engine and audited build rejection. Pass the result of build directly into evaluate_built so an oversized state produces a baseline event with an empty inputs_hash and no rejected bytes.

Verified in 0af3c1f: `DecisionEngine::configure(&self, point: &mut DecisionPoint)` has a default no-op implementation. The daemon implementation applies the configured policy when gates permit. `DaemonConfig.decision_engine: Option<Arc<dyn DecisionEngine>>` enables daemon integration tests. Use the production service for tests of its own recording or gates.

D12-1 will add `role_model_pair(&self, role: &str) -> Option<(String, String)>` for P3's configured small/large pair at `decisions.P3.role_models`. P3 can build against the other verified interfaces while this accessor lands.
