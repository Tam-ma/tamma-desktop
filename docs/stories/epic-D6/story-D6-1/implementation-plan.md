# Implementation Plan — Story D6-1: First-Run Welcome & Local Discovery UX

## Scope & Deliverable

When this story is done, `apps/desktop` has a **Welcome window** (own Tauri
webview window, `welcome` route) that: gates on `tammad` readiness with live boot
progress; streams D2 repository-scan results and D3 subscription-CLI/account
health probe results per-source with honest per-item states; assigns account
accent colors + display names through the daemon config surface; creates the
scratch workspace; sets the initial Autonomy Dial (default 70) through the same
policy command D6-2 uses; picks the theme; persists partial completion and is
re-runnable from the palette (`command.welcome.rerun`). The main shell opens (or
focuses) with a contextual Inbox empty state after completion/skip. The daemon
side gains **no new UX-specific logic** — this plan defines the canonical IPC
contract names for the discovery surface (owned by D2/D3) and implements the
client; where a D2/D3 plan lands a different name, the reconciliation rule in D1
below applies.

## Pre-Reading

- `docs/stories/epic-D6/story-D6-1/D6-1-first-run-welcome-and-local-discovery-ux.md`
  — the story (ACs are source of truth)
- `docs/design/DESKTOP-UI-UX-DESIGN.md` §12 (first-run contract), §10.1 (dial
  popover), §14 (perf budgets)
- `docs/design/DESIGN-STORIES.md` J-01 (UX ACs 1–6 copied into the story),
  §5 P-01 prototype, §6 a11y gates
- `docs/design/DESIGN-SYSTEM-AND-COMPONENTS.md` §2 (tokens), §4.3 `AutonomyDial`,
  §4.7 `ProviderAccountChip`, §4.2 `StatePill`, §4.21 `ConnectionStatusDot`
- `docs/architecture/SYSTEM-DESIGN.md` §5 (IPC framing, seq cursors, subscription
  partitioning), §4 (`~/.tamma/` state root — scratch/, config.toml)
- `docs/spec/PRODUCT-SPEC.md` §3.2 (driver/instance separation, account accents),
  §5 (cold-open ≤ 1.0 s p95)
- Sibling plans (lockstep seams defined here): D5's shell/window/palette plan
  (window manager, route table, `CommandRegistry`), D2's daemon IPC + discovery
  plan (readiness events, repo scan), D3's provider supervisor plan (CLI
  detection, health probes, instance config), D4's policy surface plan
  (`POLICY.CHANGED` emit path + action-catalog read model)
- `.dev/` knowledge base conventions from the Tamma repo apply here once
  TammaDesktop grows one (`/bugs`, `/findings`, `/decisions`)

## Design Decisions

- **D1 — Canonical IPC seam names (this plan declares, D2/D3 implement).** The
  client consumes: `daemon.status` (readiness + boot steps, subscription),
  `discovery.repos.scan` (one-shot + `discovery.repos.delta` subscription),
  `discovery.providers.detect` (CLI presence + version), `provider.instances.list`
  (+ `provider.instances.delta`), `provider.instance.health` (probe command),
  `config.providerInstance.set` (accent, displayName), `workspace.scratch.create`,
  `policy.dial.set` (shared with D6-2), `theme.set` (client-local). If D2/D3 plans
  land different names, the **client-side `WelcomeRpc` facade module is the single
  translation point** — one file changes, no feature logic.
- **D2 — The wizard is a projection consumer.** No wizard-owned tables, no
  wizard-owned settings. Step position + drafts live in window-local state
  persisted via Tauri's window state store (`welcome-progress.json` under the
  app's config dir — NOT `~/.tamma/`); every durable fact (project added, accent
  assigned, dial set, scratch created) is a daemon write that emits its DCB event.
  Crash mid-wizard = resume on next launch, nothing half-created (AC9).
- **D3 — Per-source streaming, no waterfall.** The four discovery sources start
  concurrently on step entry; each renders as its results stream (AC10). The UI
  never blocks a step behind the slowest probe: a source in `probing` state shows
  per-item placeholders with hatched `unknown` styling; slow results merge in
  place (stable sort by source, then path/name).
- **D4 — Health states are a closed vocabulary.** `detected | not-detected` for
  CLIs; `logged-in | expired | error | unknown` for accounts — mapped from D3's
  probe result with the daemon's reason string carried verbatim into the row's
  error state. The wizard renders exactly these; no client-side inference of
  health from anything else.
- **D5 — Credential hygiene is structural.** The client only ever receives health
  *status*, never credential payloads (D3's probe RPC returns status + reason
  only). The AC4 test plants a token-shaped string in the deepest log surface and
  asserts absence — belt over the structural braces.
- **D6 — The dial write is D6-2's command, used once.** `policy.dial.set` carries
  `{value, surface: "welcome"}`; the daemon emits `POLICY.CHANGED` with old/new
  values. The wizard does NOT implement a local "onboarding default" write.
  Initial value offered: 70 (supervised baseline — PRODUCT-SPEC §3.1).
- **D7 — Re-run is idempotent.** `command.welcome.rerun` reopens the wizard,
  which re-reads current state: configured items render as "configured" with
  edit affordances; nothing is re-created (story Dev Note).
- **D8 — Window lifecycle.** The Welcome window is a separate Tauri window
  (`welcome`) created by the shell's window manager on `first-run-detected`
  (no completed marker in daemon config projection). Closing it early (X button)
  = skip (AC9): the marker `onboarding.completed` is written only when the user
  finishes OR explicitly skips; window-close without a choice lands "resume"
  semantics on next launch.
- **D9 — A11y + i18n from day one.** The wizard uses the announcement engine
  (D6-6's `announcer` — stub `quiet/standard/verbose` pass-through here) and the
  string catalog; no literals. The wizard is the *first* fully-externalized
  surface, making it the pilot for the D6-6 CI lint.

## Implementation Steps

1. **CREATE `packages/contracts/src/rpc/welcome.ts`** (or extend the contracts
   package's discovery section): request/response types for the D1 seam set —
   `DaemonStatus`, `DiscoveredRepo {path, name, defaultBranch, health:
   'ok'|'dirty'|'invalid', reason?}`, `ProviderCliDetection {driver, detected,
   version?}`, `ProviderInstanceSummary {instanceId, driver, displayName,
   accent?, health: 'logged-in'|'expired'|'error'|'unknown', reason?}`,
   `WelcomeProgress {steps: StepState[]}`. Zod schemas (the repo's wire-contract
   convention) + generated TS types.
2. **CREATE `apps/desktop/src/features/welcome/WelcomeRpc.ts`** — the facade (D1):
   typed client methods over the shared connection manager, one method per seam,
   all subscription-shape-aware (callback + unsubscribe). Single translation
   point for name drift.
3. **CREATE `apps/desktop/src/features/welcome/WelcomeWindow.tsx` + `steps/`** —
   stepper shell: `DaemonGateStep`, `ReposStep`, `AccountsStep`, `ScratchStep`,
   `DialStep`, `ThemeStep`, `DoneStep`. Region landmarks + focus management per
   the shell's focus service; `StatePill`/`ConnectionStatusDot` for states;
   per-source streaming per D3.
4. **CREATE `apps/desktop/src/features/welcome/useWelcomeProgress.ts`** — local
   persistence (Tauri store): step states, drafts, resume logic (D2/D8).
5. **CREATE `apps/desktop/src/features/welcome/AccountAccentPicker.tsx`** —
   `ProviderAccountChip` + accent palette (account1..8 tokens) + display-name
   field; saves via `config.providerInstance.set`; optimistic-free (renders the
   daemon's confirmation event).
6. **CREATE `apps/desktop/src/features/welcome/DialIntro.tsx`** — the `AutonomyDial`
   primitive (from the design-system package, built here if D5/D6-2 have not
   landed it yet — see Risks) at default 70 with tick marks + effect summary +
   confirm button → `policy.dial.set`.
7. **CREATE `apps/desktop/src/features/welcome/ScratchCreate.tsx`** — name input +
   honest "project-less, promotable later" copy + create via
   `workspace.scratch.create`; error path renders daemon reason verbatim.
8. **MODIFY the shell (D5 seam): window manager + route table** — register the
   `welcome` window, `first-run-detected` trigger, and `command.welcome.rerun`
   palette entry; MODIFY the Inbox empty state to include the contextual
   "daemon starting / discovery running / nothing needs you" variants the final
   step lands on (AC12, feeds D6-5).
9. **CREATE `apps/desktop/src/features/welcome/strings.ts`** + catalog entries in
   `packages/design-tokens/locales/en.json` for every wizard string incl. SR
   announcements (D9).
10. **CREATE tests** (TDD plan below) + the `story-D6-1/design-review.md` P-01
    walkthrough note (pre-work gate — recorded before implementation, committed
    with it).

## Data & Schemas

- **No daemon schema changes.** Consumed projections: `projects`,
  `provider_instances` (accent/displayName columns are D3's), scratch registry
  (D2's), policy store (D4's).
- **Client-local:** app-config-dir `welcome-progress.json`
  `{version: 1, completedSteps: string[], drafts: {repos: string[], accents:
  Record<instanceId, number>, dial?: number, scratchName?: string}, skipped:
  boolean}` — versioned, migrated forward-only, deleted on completion.
- **Wire schemas** as in step 1; all frames respect the 1 MiB cap and seq-cursor
  subscription model (SYSTEM-DESIGN §5).

## Events

Daemon-side DCB events (emitted by the owning epics; the wizard only *renders*
their projections — listed here for the test fixtures):

- **Consumed:** `DAEMON.READY` (boot steps), `DISCOVERY.REPO.FOUND` /
  `DISCOVERY.REPO.INVALID`, `PROVIDER.CLI.DETECTED` /
  `PROVIDER.CLI.ABSENT`, `PROVIDER.INSTANCE.CONFIGURED` (accent/name),
  `PROVIDER.INSTANCE.HEALTH.*` (`CHECKED` / `EXPIRED` / `ERROR`),
  `WORKSPACE.SCRATCH.CREATED`, `POLICY.CHANGED` (the initial dial write),
  `PROJECT.REGISTERED`.
- **Emitted by this story:** none (the wizard writes only through daemon
  commands; every durable change is one of the events above with a
  `surface: "welcome"` tag where the daemon supports it).
- **Explicitly NOT emitted:** anything containing probe responses, paths scanned
  beyond repo roots, or health reason strings that could embed secrets — the
  daemon's redaction rules apply before IPC (SYSTEM-DESIGN §6.1).

## TDD Test Plan

Vitest + React Testing Library for the wizard; Playwright (tauri-driver) for the
window-level e2e; contract tests via the shared Zod schemas against recorded
fixtures.

- **`DaemonGateStep.test.tsx`** — renders boot steps live from a scripted
  `daemon.status` stream; failure state shows the daemon error + retry; the shell
  is never mounted before `ready`. **AC1.**
- **`ReposStep.test.tsx`** — streaming rows appear per delta (not blocked on the
  last); invalid repo rows show reason + re-link; add/ignore persists through the
  daemon facade (mocked); stable ordering while results stream. **AC2, AC10.**
- **`AccountsStep.test.tsx`** — CLI detected/not-detected per fixture; account
  health states render the closed vocabulary; "sign in" opens the D3 guidance
  action; a planted `sk-...`-shaped token in any fixture appears in NO rendered
  output, no console/log capture, and no persisted progress file. **AC3, AC4.**
- **`AccountAccentPicker.test.tsx`** — pick accent + name → `config.
  providerInstance.set` called once; the confirmation event re-renders the chip
  (no optimistic state); conflict (daemon error) renders verbatim. **AC5.**
- **`ScratchCreate.test.tsx`** — success path calls `workspace.scratch.create`
  and shows the created path; failure path renders the daemon reason and asserts
  no partial state persisted. **AC6.**
- **`DialIntro.test.tsx`** — defaults to 70; tick marks render from the
  action-catalog fixture; confirm → `policy.dial.set` with
  `{value, surface: 'welcome'}`; cancel leaves policy untouched (no event). **AC7.**
- **`ThemeStep.test.tsx`** — theme applies live within the step; persists via the
  client theme service. **AC8.**
- **`WelcomeProgress.test.tsx`** — skip-every-step lands the shell with the
  contextual empty state; partial completion resumes on the first incomplete
  step; `welcome-progress.json` deleted on completion. **AC9.**
- **`WelcomeRpc.contract.test.ts`** — Zod round-trip of every seam response
  against fixtures; unknown health enum values fail closed (render as `unknown`,
  never crash). **D1, D4.**
- **`welcome.a11y.test.tsx`** — keyboard-only completion script (Tab/Esc/arrows,
  F6 contract within the window); announcement snapshots at all three verbosity
  settings for: source discovery completed, step error, wizard done; axe-core
  pass on every step. **AC11.**
- **`welcome.e2e.ts` (Playwright/tauri-driver, smoke)** — cold first-run: daemon
  boot → complete happy path with mocked-fast probes → main shell; wall-clock
  gate `open → first interactive step ≤ 1.0 s` (p95 over 20 runs, CI perf
  harness). **AC10, AC12.**
- **`strings.test.ts`** — the wizard render tree contains zero non-catalog
  literals (the D6-6 lint pilot). **AC11.**

## Definition of Done (DoD)

| AC | Satisfied by step(s) | Verified by |
|---|---|---|
| 1 daemon-ready gating | 3 (DaemonGateStep), 8 | `DaemonGateStep.test.tsx` |
| 2 repo discovery rows + honest failures | 3, 1, 2 | `ReposStep.test.tsx` |
| 3 CLI/account discovery + guidance | 3, 1, 2 | `AccountsStep.test.tsx` |
| 4 credential hygiene | 5 (structural) + tests | `AccountsStep.test.tsx` (planted token) |
| 5 accent assignment | 5 | `AccountAccentPicker.test.tsx` |
| 6 scratch creation | 7 | `ScratchCreate.test.tsx` |
| 7 initial dial | 6 | `DialIntro.test.tsx` |
| 8 theme pick | 3 (ThemeStep) | `ThemeStep.test.tsx` |
| 9 skippable/resumable + rerun | 4, 8 | `WelcomeProgress.test.tsx` |
| 10 perf + streaming | 2, 3 | `welcome.e2e.ts` |
| 11 keyboard/a11y/i18n | 3, 9 | `welcome.a11y.test.tsx`, `strings.test.ts` |
| 12 honest states gallery | all steps + 8 | review in P-08 walkthrough note |

## Risks & Mitigations

- **D2/D3/D4 seam names drift (parallel epic authoring).** Mitigation: D1's
  single facade + contract-first types; reconciliation is one file; contract
  tests fail loudly on shape drift.
- **`AutonomyDial` primitive may not exist yet (D6-2 parallel).** Mitigation: the
  primitive's spec is in the design-system doc; this story may land it first in
  `packages/design-tokens`-adjacent component package — D6-2 then consumes
  (lockstep note in both plans, same rule as epic-39's "whichever lands first").
- **Health probes are slow/flaky on real machines (network, CLI quirks).**
  Mitigation: per-source streaming (D3) + honest `unknown` states + retry affordance;
  the e2e perf gate runs against mocked-fast probes with a separate
  manual-soak checklist for real CLIs.
- **Separate Tauri window adds cold-start cost vs the 1.0 s budget.** Mitigation:
  the window is lightweight (no inspector/canvas bundles — route-level code
  splitting); budget measured open→interactive, not process start (the daemon is
  already booting in parallel).
- **Wizard strings pilot the i18n lint before D6-6's tooling exists.** Mitigation:
  the lint lands as a minimal ESLint rule in this story (template-literal + JSX
  text ban within `features/welcome/**`), then D6-6 generalizes it — the pilot
  is explicitly in scope (D9).

## Effort Breakdown

| Step(s) | Work | Days |
|---|---|---|
| 1–2 | contracts + RPC facade | 0.5 |
| 3–4 | stepper shell + progress persistence | 1.0 |
| 5–7 | accounts/accent, dial intro, scratch | 1.5 |
| 8–9 | shell wiring + strings pilot | 0.5 |
| 10 | full test suites + e2e perf gate | 1.25 |
| — | P-01 prototype walkthrough + review note | 0.5 |
| **Total** | | **5.25** (story estimate: 5–7 days) |
