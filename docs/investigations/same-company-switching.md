# Same-company account switching

Investigation against main at `5fbb33b`, before implementation.

- `crates/tamma-providers/src/chains.rs:55–83,444–451` defines a configurable blanket exclusion for another subscription from the same company. Opting in also permits switches before exhaustion.
- `crates/tamma-providers/src/usage.rs:438–455,489–506,555–573` distinguishes passive telemetry from a hard block. A reached upstream quota or a provider quota error creates a model-aware block.
- `crates/tamma-providers/src/hub.rs:773–900` evaluates manual targets independently and uses the same automatic candidate decisions for recovery, thresholds and blocked accounts. Initial admission prefers any candidate below threshold, which can bypass the first same-company account.
- `crates/tamma-providers/src/hub.rs:744–748` resolves configured and signed-in fallback entries before applying the same admission logic.

Use the active entry's quota exclusion to authorize an automatic move to a sibling subscription. Preserve account order when thresholds differ, keep the selected account across recovery, retain manual selection and existing cross-company and API-key policies. Read legacy settings on restart and exercise admission through daemon and provider tests.
