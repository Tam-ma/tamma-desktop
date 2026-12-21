# Tamma Usage & Limits Widgets — Specification & Architecture

> Visual design direction (Dark + Light, English LTR + Arabic RTL): https://lawh.hamzalabs.dev/p/tamma/usage-widgets

## 1. Purpose

Give Tamma Desktop users an at-a-glance, always-accurate view of remaining AI provider quota, reset timers, and API-equivalent spend across all configured provider accounts (Claude, Codex, Antigravity, OpenCode, Kimi, Z.ai) without switching windows or opening a browser:

1. **Shared Daemon Contract & Local Snapshot** (`tamma-providers`, `tammad`, `tamma-cli`)
2. **In-App Tamma Desktop** — compact StatusBar usage popover + detachable/pinnable floating mini-widget (`apps/desktop`)
3. **macOS** — native SwiftUI WidgetKit (`systemSmall`, `systemMedium`, `systemLarge` with interactive refresh) + Menu Bar popover (`apps/widgets/macos`)
4. **Windows** — native .NET 9 WPF borderless floating desktop mini-widget + System Tray + Windows 11 Widgets Board Adaptive Card v1.5 (`apps/widgets/windows`)
5. **iOS / iPadOS** — Home Screen (`systemSmall`, `systemMedium`, `systemLarge`) & Lock Screen (`accessoryCircular`, `accessoryRectangular`) WidgetKit widgets (`apps/ios`)
6. **Android** — Jetpack Glance responsive AppWidget (`apps/android`)

## 2. Privacy & Security Invariants

1. **Strictly content-free:** Widgets are visible on lock screens, desktops, and notification centers. A widget snapshot **never** contains prompts, message text, thread titles, repository names, file paths, account emails, API keys, OAuth tokens, or raw error stack traces.
2. **Zero unauthenticated network ports:** Desktop OS widgets (macOS / Windows) do **not** open a localhost HTTP server. Instead:
   - `tammad` writes an atomic, owner-only (`0600` on Unix) snapshot file `<state_root>/widget-snapshot.v1.json` on every `limits_tick`, `provider.quota.probe`, `provider.limits.try_again`, and `provider.usage.widget` call.
   - On-demand refresh calls `tamma widget snapshot --refresh --json` over `tammad`'s authenticated local IPC transport (Unix domain socket / Windows named pipe).
   - Mobile companions (iOS / Android) receive the exact same `WidgetSnapshotV1` object inside the existing E2EE Saqr `quota.read` response (`result.widget`) and persist it to the App Group (`group.app.tamma.companion`) or private `SharedPreferences` (`tamma.widget`).
3. **Unknown is never `0%`:** Accounts with no reported quota window carry `remaining_percent: null` and `state: "unknown"`, rendered with a dashed/hatched ring or pill (`—`), never as `0%` or `Exhausted`.
4. **API-equivalent cost transparency:** Spend figures reflect stored `COST.TURN.RECORDED` equivalent costs (`api_equivalent` / `estimated` / `not_reported`), never plan subscription prices, and carry the concise note *"API-equivalent usage, not plan pricing."*

## 3. Canonical Schema (`WidgetSnapshotV1`)

```json
{
  "version": 1,
  "generated_at_ms": 1797856000000,
  "freshness": "live",
  "pooled_remaining_percent": 78,
  "next_reset_at_ms": 1797864100000,
  "accounts": [
    {
      "id": "claude-max",
      "provider": "claude",
      "label": "Claude Max",
      "state": "active",
      "remaining_percent": 78,
      "used_percent": 22.0,
      "window_label": "5h",
      "resets_at_ms": 1797864100000,
      "stale": false
    }
  ],
  "spend": {
    "today_usd": 2.49,
    "week_usd": 18.40,
    "today_tokens": 412000,
    "week_tokens": 3100000,
    "basis": "api_equivalent",
    "today_share_of_week": 0.135
  }
}
```

### Account Ordering (3-Tier)

1. **Active & Low** (`state` is `"active"` or `"low"`): sorted by soonest upcoming `resets_at_ms` ascending (missing reset last), tie-break by case-insensitive `label`, then `id`.
2. **Unknown** (`state` is `"unknown"`): sorted by case-insensitive `label`, then `id`.
3. **Exhausted** (`state` is `"exhausted"`): sorted by case-insensitive `label`, then `id`.

### Account State Mapping

- `exhausted`: `LimitState::Out`, `hard_block` active, or binding `remaining_percent == 0`
- `unknown`: `LimitState::Unknown` or binding `used_pct` is `None` (and not `Out`)
- `low`: `LimitState::Near` or `remaining_percent <= 25`
- `active`: otherwise (`remaining_percent > 25`)

### Freshness Mapping

- `offline`: daemon unreachable (cached file fallback)
- `stale`: any reporting account has `stale == true`, or `now_ms - generated_at_ms > 10 min`
- `live`: otherwise

## 4. Quiet Studio Visual System (All 5 Surfaces)

| Role | Dark | Light |
|---|---|---|
| Canvas | `#0e0f11` | `#f3f3f5` |
| Surface | `#141518` | `#ffffff` |
| Raised / Tile | `#1b1c20` | `#f8f8fa` |
| Widget Small / Medium / Large | `#22222a` / `#1b1b1f` / `#101016` | `#ffffff` |
| Separator / Border | `#2a2b30` | `#e5e5e8` |
| Track (Bar / Ring) | `#202027` / `#303038` | `#eeeeee` |
| Primary Text | `#f5f5f8` | `#0e0f11` |
| Secondary / Muted Text | `#88888e` / `#66666d` | `#77777f` / `#8c8c96` |
| Accent / Teal | `#8f7ff7` / `#3cc9b6` | `#8f7ff7` / `#3cc9b6` |
| Healthy / Warning / Exhausted / Unknown | `#5ccb8a` / `#e8b65a` / `#f07a7a` / `#88888e` | `#21874c` / `#a66f12` / `#c23b3b` / `#77777f` |

- **Radii:** Small `10px`, Compact `14px`, Medium/Large `18px`, Tiles `12px`, Pills `999px`.
- **Typography:** Inter (Latin), IBM Plex Sans Arabic (Arabic RTL), system monospace with tabular figures (`tabular-nums`) for percentages, countdowns, and currency/token figures.
- **Localization:** Full English (`LTR`) and Arabic (`RTL`) mirroring across every platform.

## 5. Delivery Plan (4 Focused PRs)

1. **PR 1 (`feat/usage-widgets-core-desktop`):** `WidgetSnapshotV1`, `provider.usage.widget` RPC, atomic `widget-snapshot.v1.json`, `saqr` `quota.read` `widget` field, `tamma widget snapshot` CLI, and in-app Desktop StatusBar Usage Popover + Pinned Mini-Widget.
2. **PR 2 (`feat/usage-widgets-macos`):** Native macOS WidgetKit (`systemSmall`/`systemMedium`/`systemLarge`) + Menu Bar app under `apps/widgets/macos/`.
3. **PR 3 (`feat/usage-widgets-windows`):** Native Windows .NET 9 WPF floating desktop widget + System Tray + Windows 11 Adaptive Card v1.5 under `apps/widgets/windows/`.
4. **PR 4 (`feat/usage-widgets-mobile`):** Native iOS Home/Lock Screen WidgetKit (`TammaUsageWidget`) under `apps/ios/` and Android Jetpack Glance `UsageGlanceWidget` under `apps/android/`.
