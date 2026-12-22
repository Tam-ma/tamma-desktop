---
schema: 1
kind: pr
pr: 1072
title: Show Claude per-model weekly limits and reset times across chat, picker, Settings, and usage widget
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Added end-to-end support for displaying Claude CLI-reported per-model weekly limits (`seven_day_<model>`) and reset times across `tamma-providers` and Desktop UI:
- Parsed per-model `seven_day_<model>` keys in `claude_usage_snapshot` (skipping non-model buckets `seven_day_oauth_apps`/`seven_day_cowork` and omitting missing/null `utilization`), preserved `weekly:<model>` window IDs and model scopes on `rate_limit_event` rejections, and tracked rejected events without utilization in `UsageState.rejected_windows` rather than fabricating `100%`.
- Isolated model-scoped exhaustion in `UsageWindow::counts_for_every_model`, `UsageState::blocks` / `meters`, `limits::status`, `ProviderHub::account_status`, `widget_snapshot.rs`, and `widget-snapshot.ts` so Opus exhaustion never marks Sonnet or the whole account exhausted and unknown exhausted utilization never fabricates `0%`.
- Restricted `widget-snapshot.v1.json` `model_weekly_limits` strictly to validated Claude scopes with derived display labels.
- Updated `ComposerModelPicker.svelte`, `AccountLimits.svelte`, `UsageWidgetPopover.svelte`, and `UsageMiniWidget.svelte` (plus EN/AR i18n keys) so chat/picker show only the selected Claude model (and nothing about Claude while another provider is selected), Settings/widget show every Claude model with its own weekly limit, and exhaustion links to `https://claude.ai/settings/usage` only for the selected account with exact reset times.

## What we learned
- `UsageWindow::counts_for_every_model` previously checked only `group`, not `model_scope`, and `UsageState::meters`, `ProviderHub::account_status`, and `widget_snapshot.rs` treated any `hard_block` as account-wide. Checking `model_scope.is_none()` / `b.model.is_none()` across all four projections is required so per-model exhaustion stays isolated to that model family.
- `observe_rate_limits` previously synthesized `used_percent = 100.0` on `"rejected"` events with `utilization: None`, and `limits::status` / `widget_snapshot` fabricated `100%` / `0%` on turn-error blocks without reported utilization. Separating `rejected_windows` and preserving `Option<f64>` prevents invented percentages from leaking into UI or pooled headroom.
- `is_claude_limit_notice` previously allowed only a single qualifier word before `limit` and omitted `haiku`, so `"You've hit your Opus weekly limit"` fell through as an ordinary reply instead of `QuotaExhausted`.

## Keep doing
- Never copy untrusted provider window labels into lock-screen `widget-snapshot.v1.json`; validate scopes strictly and derive display labels deterministically.
- Keep `rejected_windows` filtered by `resets_at_ms > now` both at serialization (`hub.rs`) and in UI helpers so expired rejections never linger as stale warnings.
