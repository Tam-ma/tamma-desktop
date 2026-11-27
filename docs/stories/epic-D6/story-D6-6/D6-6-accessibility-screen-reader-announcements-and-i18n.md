# Story D6-6: Accessibility, Screen-Reader Announcements & i18n

Status: drafted

## User Story

As a **user who relies on assistive technology (screen reader, keyboard-only
navigation, reduced motion, large text) — in either theme, including imported
themes, on desktop or phone**,
I want **WCAG 2.1 AA contrast enforced across every theme, a 3-verbosity
screen-reader announcement engine for engine state (quiet/standard/verbose),
`prefers-reduced-motion` honored everywhere, 44 px mobile touch targets, and all
UI strings externalized with CI checks so nothing ships hard-coded**,
So that **I can actually supervise an autonomous drivetrain non-visually —
hearing what the engine did and what needs me at my chosen verbosity — and
every future string, theme, and component keeps these guarantees because CI
refuses to let them regress.**

## Priority

P1 — v1 ships accessible-or-it-doesn't-ship: the a11y gates are DoD blockers
for every D6/D7 UX story (DESIGN-STORIES §6), and this story builds and
enforces the machinery those gates run on. It lags the surface stories only in
*scheduling*, not in contract — its lint pilot ships with D6-1.

## Scope

**In scope:**

- **Contrast enforcement**: the CI contrast suite over both built-in themes,
  every semantic token pair used by components, the VS Code/OpenVSX imported-
  theme verification pass, and the Material You mapping (mobile); the token-
  layer `prefers-reduced-motion` + OS text-scaling behavior.
- The **3-verbosity screen-reader announcement engine** (`announcer`):
  engine-state transitions → announcements at quiet/standard/verbose, dedupe +
  rate limiting, polite/assertive split, verbosity setting UI.
- **Announcement coverage**: mapping every engine event family the UI projects
  (workflow, decision, provider/failover, transport, policy) to announcement
  templates at each verbosity — the coverage table is a fixture and a test.
- **44 px touch targets** (mobile-facing): the RN layout audit + the shared
  components' hit-slop conventions.
- **String externalization + i18n CI**: the string catalog infrastructure, the
  no-inline-strings lint (generalized from D6-1's pilot) across desktop +
  ui-shared + mobile, pseudo-localization build check, and the locale loading
  path (en baseline; mechanism complete, translations future).
- **axe-core + keyboard-only e2e harness** wiring into the shared CI gate (the
  gates' runner).

**Out of scope:**

- Actual translations beyond `en` (mechanism now, languages later).
- Platform screen-reader bug fixes in Tauri/WebKit themselves (upstream; we
  work around and document).
- The mobile app's own a11y implementation (D7-4 — this story ships the twins'
  contracts, the audit tooling, and the shared announcement templates).
- New visual designs (tokens/components already specified).

## Acceptance Criteria

1. **WCAG 2.1 AA contrast, both themes.** The CI contrast suite verifies every
   text token pair ≥ 4.5:1 (≥ 3:1 for large text/UI components) across
   `tamma-dark` and `tamma-light`, including the state-token-on-card surfaces;
   a failure fails the build with the failing token pair named.
2. **Imported-theme verification.** The VS Code/OpenVSX importer's verification
   pass (DESIGN-SYSTEM §3.2) blocks failing themes, lists failing tokens, and
   never silently applies a bad theme; the suite tests the importer against
   deliberately-broken fixtures.
3. **Material You gate.** The Android dynamic-color mapping runs the mobile
   contrast suite; failures fall back to the built-in palette with a Settings
   note (honest, never silent) — tested with low-contrast fixture palettes.
4. **3-verbosity engine.** The announcer exposes quiet/standard/verbose
   (Settings → Accessibility, default standard); engine-state transitions map
   to templates at each level per the coverage fixture; assertive is reserved
   for decision-required and error.
5. **Dedupe + rate limiting.** Repeated identical states collapse; bursts
   coalesce ("…and 12 more events") with max one announcement per 1.5 s under
   burst; no announcement storms during streaming (verified by a burst
   fixture).
6. **Coverage table.** Every event family the UI projects (workflow state,
   phase, decision, escalation, provider switch/failover, quota thresholds,
   transport, policy) has a template at each verbosity — the fixture is the
   test source; a new event family without templates fails CI.
7. **Reduced motion.** `prefers-reduced-motion` collapses every motion to
   ≤ 80 ms fades or none, verified per animated affordance (the D6-5 motion
   lint's reduced-motion mode + visual snapshots).
8. **Touch targets.** The RN layout audit asserts ≥ 44 × 44 px hit areas for
   every interactive element in the shared twins' harness (D6-3/D6-4) — a
   fixture enumeration, same pattern as the desktop sweeps.
9. **String externalization.** No inline user-facing literals in
   `apps/desktop`, `packages/ui-shared`, or the mobile twins — the generalized
   lint fails the build on violations (escape hatch: a justification comment
   for genuinely non-translatable strings, e.g. event type names).
10. **Pseudo-loc build.** A pseudo-localization (`[äüçç ℓöçäℓíẑé∂ …]` expansion
    + brace-lengthening) build renders without truncation/overlap in the
    snapshot suite — catches fixed-width assumptions.
11. **Keyboard-only + axe harness.** The shared CI gate runs axe-core on every
    surface snapshot and the keyboard-only e2e scripts (J-15) as blockers;
    results land in the build report with per-violation pointers.
12. **Text scaling.** OS text-scaling to 200 % reflows without loss (no
    clipped-to-meaningless text; wrap/expand per DESIGN-SYSTEM §2.3) — snapshot
    tests at 100/150/200 %.
13. **Announcement previews.** The Settings a11y page includes a live preview
    of each verbosity level firing on a scripted event set — users can choose
    their level informed, not blind.

## Dependencies

- **D5** — theme pipeline, settings shell, CI perf/visual harness the gate
  plugs into.
- **D6-1..D6-5** — the surfaces + contracts the gates run over (D6-1's lint
  pilot, D6-5's motion lint + FocusService/StreamRenderer are directly
  generalized here).
- **D7-4** — mobile consumption of the RN audit + shared templates.
- **Design corpus** — DESIGN-SYSTEM §2 (tokens/contrast rules), §3 (theme
  importers), §6 (the announcement engine + i18n contract — this story
  implements that section); DESIGN-STORIES §6 (the gates themselves).

## Estimated Effort

6–8 days

## Dev Notes

- The engine's templates live in the string catalog keyed by event family ×
  verbosity — one place to review wording; announcements are i18n strings,
  not afterthoughts (DESIGN-SYSTEM §6.2/§6.3).
- Verbosity mapping is content policy, not code: quiet = human-action-required
  only; standard = + state transitions that change available actions; verbose
  = + narrated engine detail. The fixture table makes the policy reviewable.
- The contrast suite computes from the *emitted* token files (generated
  artifacts), not the source — it tests what ships.
- Tauri/WebKit screen-reader quirks (notably Linux/WebKitGTK) get documented
  workarounds in a `.dev/findings/` entry as they're discovered; the
  announcement engine is the stable layer underneath.
- Pseudo-loc is deliberately aggressive (length + accents + brackets): it's a
  layout test, not a translation preview.
- The a11y gate budget: suite runtime ≤ 3 min in CI (snapshot reuse; the perf
  gate already pays the visual-render cost).

## Change Log

| Date | Version | Changes | Author |
| ---- | ------- | ------- | ------ |
| 2026-11-26 | 1.0.0 | Initial story creation | Design sub-agent |
