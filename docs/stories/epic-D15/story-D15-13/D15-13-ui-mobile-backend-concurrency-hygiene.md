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

- **Measurable result per job:**
  - `ui-test`: pixel diff under threshold + 0 blocking a11y violations + e2e pass count.
  - `mobile-test`: simulator build exit 0 + per-device pass matrix.
  - `backend-test`: computed `test_counts` for contract, clean-DB up/down migration, and queue redelivery/idempotency suites (`failed == 0`).
  - `test-plan`: computed `tool_proof` asserting 100% of accepted AC IDs map to strategy lines (and zero unknown AC IDs); `exploratory` mode enforces tools-off charter-only contract.
  - `concurrency`: `stability.race_clean == true` (`-race`/TSan) and async cancel/timeout/memory assertions pass.
  - `api-migration` / `feature-flag`: computed grep/AST check proving `0` old-API or removed-flag references + both flag paths tested.
- **Failure cases:** Breaking OpenAPI contract or duplicate message processing in `backend-test`; unmapped or fabricated AC ID in `test-plan`; race warning in `concurrency`; leftover old reference in `api-migration`/`feature-flag`; pixel/a11y regression in `ui-test` all fail closed.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-9](../story-D15-9/D15-9-test-authoring-coverage-golden.md)
