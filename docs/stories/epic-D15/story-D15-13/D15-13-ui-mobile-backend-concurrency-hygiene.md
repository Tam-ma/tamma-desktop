# Story D15-13: UI, Mobile, Backend Testing, Concurrency & Code Hygiene

**Wave:** 3 · **Priority:** P1 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **`ui-test` (Lite/Full):** Before/after screenshots, pixel baseline diff, responsive viewports, full a11y scan + `developer` fix loop, committed browser e2e, optional `demo-capture` stage.
2. **`mobile-test` (Full):** Wire Desktop `xcode.*` and `device.session.*` (simulator build → launch & shot → UI suite → device matrix → gestures & offline/background).
3. **`backend-test` (Lite/Full):** OpenAPI/Pact contract tests, clean-DB integration (incl. up/down migration), and queue/worker retry/poison-message/idempotency tests (`tester`).
4. **`concurrency` (Lite/Full):** Shared-state audit & sync primitive choice (`architect`) → fix (`developer`) → stress/model-checking/race-detector proof (`tester`); `async` mode proves cancel, timeout, bounded memory, zero async blocking.
5. **`test-plan` (Lite/Full):** Unify SaaS `test-plan-authoring` (41-13) + `exploratory-charter` (41-14 as `mode: exploratory`) and bring to Lite/Full Desktop cell.
6. **`api-migration` & `feature-flag` (Lite/Full):** Call-site inventory → batched codemod/edits → zero old refs + optional shim (`api-migration`); add default-off flag testing both paths / remove flag + dead branch (`feature-flag`).

## Evidence & Contract Test

| Job | Measurable result | Failure case |
|---|---|---|
| `ui-test` | Pixel diff under threshold + 0 blocking a11y violations + e2e `failed == 0` | Unaccepted pixel regression or blocking a11y violation passing |
| `mobile-test` | Simulator build exit 0 + per-device pass matrix via `xcode.*`/`device.session.*` | Signing step running without human escalation or broken simulator launch passing |
| `backend-test` | Computed `test_counts` (`failed == 0`) across contract, clean-DB up/down migration, and queue retry/idempotency suites | Breaking OpenAPI contract, failed down-migration, or duplicate message processing |
| `concurrency` | `stability.race_clean == true` (`-race`/TSan) + async cancel/timeout/bounded-memory tests green | Race warning or unbounded memory growth under slow consumer |
| `test-plan` | `tool_proof` verifies 100% of accepted AC IDs map to strategy lines (0 unknown IDs); `exploratory` mode enforces tools-off charter-only | Unmapped AC, fabricated criterion ID, or exploratory charter claiming live observations |
| `api-migration` | Computed AST/grep check confirms `0` old-API call sites remaining + all batches green | Passing with leftover old-API reference |
| `feature-flag` | `add`: default off + both on/off test paths green; `remove`: `0` flag refs remaining + tests green | Default-on new flag, single-path test, or leftover dead branch |

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-9](../story-D15-9/D15-9-test-authoring-coverage-golden.md)
