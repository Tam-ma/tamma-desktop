# Story D15-13: UI, Mobile, Backend Testing, Concurrency & Code Hygiene Flows

**Wave:** 3 (Testing Breadth, Performance & Databases) · **Priority:** P1 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## User Story

As an **engineer shipping web, mobile, and backend services**,  
I want dedicated testing and code-hygiene flows for UI visual/a11y/e2e, iOS/Android simulators, backend contracts/DB/queues, concurrency/async safety, test plans, API migrations, and feature flags,  
So that every engineering discipline has real automated checks instead of manual guesswork.

## Scope

- **`ui-test` (Lite & Full):** Grow Desktop `visual_verify` into before/after screenshots, pixel visual-regression baseline, responsive viewport checks, full a11y scan + `developer` fix loop, committed browser e2e, and optional `demo-capture` stage.
- **`mobile-test` (Full):** Wire Desktop's existing `xcode.*` and `device.session.*` tools: simulator build (`developer`) → launch & screenshot → UI suite → device matrix → gestures & offline/background (`tester`). (Store signing remains human-gated.)
- **`backend-test` (Lite & Full):** Contract tests (OpenAPI/Pact), clean-DB integration tests (incl. up/down migration check), and queue/worker retry/poison-message/idempotency tests (`tester`).
- **`concurrency` (Lite & Full):** Shared-state audit & sync primitive choice (`architect`) → race/deadlock fix (`developer`) → stress/model-checking/race-detector proof (`tester`); `async` mode proves cancellation, timeouts, backpressure, and zero blocking calls in async paths.
- **`test-plan` (Lite & Full):** Unify SaaS `test-plan-authoring` (Story 41-13) + `exploratory-charter` (Story 41-14 as `mode: exploratory`) and bring to Lite/Full Desktop cell.
- **`api-migration` & `feature-flag` (Lite & Full):** Call-site inventory → batched codemod/edits with zero old refs + optional deprecation shim (`api-migration`); add default-off flag testing both paths / remove flag + dead branch (`feature-flag`).

## Acceptance Criteria

1. `ui-test` computes before/after visual diff and a11y violation counts; `mobile-test` drives real `xcode.*`/`device.session.*` commands.
2. `concurrency` proves race-detector clean or bounded-memory/cancel/timeout pass in its `stability` receipt.
3. `api-migration` proves zero old-API references remain; `feature-flag` tests both on/off branches on add and zero remaining flag refs on remove.

## Contract Test

- **`wave3_testing_breadth_and_hygiene_contract` (all 3 repos):** Validates catalog entries, tier roles (Lite uses only the 9 Lite roles; `mobile-test` is Full-only), `executed_role` per step, and computed `stability`/`tool_proof` receipts for all 7 flows.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-9](../story-D15-9/D15-9-test-authoring-coverage-golden.md)
