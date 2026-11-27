# Implementation Plan — Story D6-6: Accessibility, Screen-Reader Announcements & i18n

## Scope & Deliverable

When this story is done, TammaDesktop's accessibility and i18n machinery is
real and enforced: the **CI contrast suite** (both built-in themes, the
imported-theme verification pass, the Material You mapping); the
**3-verbosity announcement engine** (`packages/client-runtime/src/a11y/
announcer.ts` + the event-family × verbosity coverage fixture + the Settings
verbosity UI with live preview); **reduced-motion + text-scaling** behavior in
the token layer with snapshot verification; the **44 px RN layout audit** for
the shared twins; the **generalized no-inline-strings lint** (desktop +
ui-shared + mobile twins) and the **pseudo-localization build check**; and the
**axe-core + keyboard-only harness** wired into the shared CI gate. The gates
defined in DESIGN-STORIES §6 become build blockers run by this machinery.

## Pre-Reading

- `docs/stories/epic-D6/story-D6-6/D6-6-accessibility-screen-reader-announcements-and-i18n.md`
- `docs/design/DESIGN-SYSTEM-AND-COMPONENTS.md` §2 (token contrast rules),
  §3 (theme importers + Material You), §6 (announcement engine contract,
  i18n contract) — the implemented spec
- `docs/design/DESIGN-STORIES.md` §6 (the a11y gates), J-15, §5 prototypes
- `docs/design/DESKTOP-UI-UX-DESIGN.md` §13 (keyboard), §14.5 (motion)
- `docs/spec/PRODUCT-SPEC.md` §5 (NFRs)
- Sibling plans: D6-1 (lint pilot — generalized here), D6-2/D6-3/D6-4
  (surfaces whose announcements/meters are covered), D6-5 (motion lint +
  FocusService — the reduced-motion layer builds on it), D5 (theme pipeline,
  settings shell, CI harness), D7-4 (mobile consumption)

## Design Decisions

- **D1 — Gates run on generated artifacts.** The contrast suite loads the
  emitted `tokens.css`/`tokens.rn.ts` (build outputs), resolves every semantic
  pair the components declare (a component-token usage map generated from the
  component sources), and computes ratios — testing what ships, not what's
  authored. Failures name the token pair and the surfaces using it.
- **D2 — The announcer is a projection consumer with a policy table.** It
  subscribes to the same summary projections the UI does; the event-family →
  (quiet|standard|verbose) template mapping lives in
  `a11n-coverage.fixture.ts` (eventFamily × verbosity → catalog key +
  interpolation fields). Unknown families fail the coverage test (AC6).
  Dedupe/rate-limit per DESIGN-SYSTEM §6.2 (identity collapse + 1.5 s window +
  burst coalescing suffix).
- **D3 — Verbosity is one setting, three consumers.** Desktop announcer,
  mobile announcer (D7-4 wraps the same table via `ui-shared`), and the
  Settings preview all read the one persisted setting; changing it never
  requires a restart (live subscription).
- **D4 — The strings lint is generic and escape-hatched.** Generalized ESLint
  rule (from D6-1's pilot): JSX text + template literals in render paths must
  resolve through the catalog; non-translatable exceptions (event type names,
  mono identifiers) require a `// i18n-skip: <reason>` comment, which a
  companion test enumerates and reviews (the enumeration is grep-able in
  review).
- **D5 — Pseudo-loc is a build mode, not a test fixture duplication.** The
  catalog loader accepts a transform (pseudo-loc enabled via env in the
  snapshot suite); all existing snapshots run once more under expansion —
  layout breakage = truncation/overlap detection in the snapshot comparator,
  not eyeballing.
- **D6 — Reduced-motion lands in the token layer.** A motion-preference
  hook resolves the effective duration/easing set (tokens → 0/80 ms fades);
  components consume the resolved values, so no component branches on the
  media query. The D6-5 motion lint's reduced-motion mode verifies the
  collapse per affordance.
- **D7 — The RN layout audit reuses the twins' contract harness.** The
  harness (D6-3/D6-4) renders each twin at reference widths and walks the
  accessibility tree measuring hit rectangles (44 × 44 enforcement) — same
  fixtures, one runner, CI-blocking.

## Implementation Steps

1. **CREATE `packages/design-tokens/scripts/contrast-audit.ts`** — loads
   generated tokens + the component-token usage map; computes WCAG ratios;
   emits a JUnit-style report; wire into CI. **D1.**
2. **EXTEND the theme importer (D5's pipeline)** — the verification pass
   (blocking, failing-token list, preview-only application) per DESIGN-SYSTEM
   §3.2; the mobile Material You mapping + fallback note. **AC2/3.**
3. **CREATE `packages/client-runtime/src/a11y/announcer.ts`** — the engine:
   summary-projection subscription, policy table resolution, dedupe/rate
   limit/coalesce, polite/assertive routing, live setting subscription. **D2.**
4. **CREATE `a11y-coverage.fixture.ts`** (eventFamily × verbosity → catalog
   keys) + `a11y.coverage.test.ts` (unknown family fails; every projected
   family covered); seed the full family list from D6-2..D6-4's event
   consumption tables.
5. **CREATE the announcement catalog entries** (`locales/en.json` keys) for
   the full coverage table — wording reviewed against the verbosity policy
   (Dev Notes in the story).
6. **CREATE `apps/desktop/src/features/settings/AccessibilitySettings.tsx`** —
   verbosity setting + live preview (scripted event set firing through the
   real announcer), reduced-motion status, text-scaling note. **AC13.**
7. **CREATE the motion-preference resolution layer** (tokens + hook) and
   MIGRATE animated affordances (D6-5's utilities) onto it; reduced-motion
   snapshot suite per affordance. **AC7.**
8. **GENERALIZE the strings lint** (D4) across `apps/desktop`, `ui-shared`,
   mobile twins + the `i18n-skip` companion test; migrate any stragglers the
   sweep finds. **AC9.**
9. **CREATE the pseudo-loc build mode** (D5) + snapshot re-run with
   truncation/overlap detection. **AC10.**
10. **CREATE the RN layout audit runner** (D7) over the twins' contract
    harness; fixture enumeration of interactive elements. **AC8.**
11. **WIRE the shared CI gate** — axe-core on every surface snapshot +
    keyboard-only e2e scripts (J-15, from D6-5) as blockers; build-report
    output with per-violation pointers; text-scaling snapshots at 100/150/200
    %. **AC11/12.**

## Data & Schemas

- **No daemon schema changes.** The verbosity setting persists client-side
  (app settings, not `~/.tamma/` policy — it's a display preference).
- **Artifacts:** `tokens.css`/`tokens.rn.ts` (existing generators), the new
  component-token usage map (generated), the contrast report, the coverage
  fixture, the pseudo-loc catalog transform.

## Events

- **Consumed (the announcer's inputs):** the same summary projections as the
  UI — `WORKFLOW.*` state/phase deltas, `TASK.*`/`APPROVAL.*` (decision
  required/resolved), `PROVIDER.INSTANCE.SWITCHED`, `PROVIDER.FAILOVER.*`,
  quota threshold crossings, `TRANSPORT.*`, `POLICY.CHANGED`. The coverage
  fixture enumerates exactly these families (D2).
- **Emitted:** none (a11y is a client-side projection consumer).

## TDD Test Plan

The suites ARE the deliverable's proof; fixtures drive coverage.

- **`contrast-audit.test.ts`** — built-in themes pass; a deliberately-broken
  token fixture fails with the pair named; state-token-on-card surfaces
  included; runs against generated artifacts (regenerates first). **AC1.**
- **`importer-verification.test.ts`** — broken VS Code theme fixtures
  (low-contrast `editor.foreground`, indistinguishable states) are blocked
  with listed tokens; preview-only; good fixture applies. **AC2.**
- **`material-you.test.ts`** — low-contrast dynamic palette falls back to the
  built-in palette + Settings note rendered. **AC3.**
- **`announcer.test.ts`** — fixture event streams: quiet receives only
  decision/error; standard + state transitions; verbose + narrated detail;
  assertive only for decision-required/error; dedupe (identical repeat
  collapses); burst coalesces with the suffix; rate limit 1/1.5 s. **AC4/5.**
- **`a11y.coverage.test.ts`** — every family in the projected-event
  enumeration has three templates; a synthetic unknown family fails the
  suite (canary). **AC6.**
- **`reduced-motion.test.ts`** — per-affordance snapshots under the
  preference: durations collapse (≤ 80 ms fades or none); the allow-listed
  amber pulse is the sole exception (justified). **AC7.**
- **`rn-layout-audit.test.ts`** — every interactive twin element ≥ 44 × 44
  hit rect at reference widths; an under-sized fixture control fails (canary).
  **AC8.**
- **`strings-lint.test.ts`** — the generalized lint passes clean across
  packages; a planted literal fails; `i18n-skip` entries enumerated with
  reasons. **AC9.**
- **`pseudo-loc.test.ts`** — snapshot suite under expansion: zero
  truncation/overlap detections; a fixed-width fixture layout fails (canary).
  **AC10.**
- **`a11y-gate.test.ts` + `keyboard.e2e.ts`** — axe-core per surface snapshot
  (zero critical violations); J-15 keyboard-only loop green; report shape.
  **AC11.**
- **`text-scaling.test.ts`** — 100/150/200 % snapshots: no clipped-to-
  meaningless text (comparator flags ellipsized interactive labels). **AC12.**
- **`verbosity-preview.test.tsx`** — the Settings preview fires the scripted
  set through the real engine at each level. **AC13.**

## Definition of Done (DoD)

| AC | Satisfied by step(s) | Verified by |
|---|---|---|
| 1 WCAG AA both themes | 1 | `contrast-audit.test.ts` |
| 2 imported-theme verification | 2 | `importer-verification.test.ts` |
| 3 Material You gate | 2 | `material-you.test.ts` |
| 4 3-verbosity engine | 3, 5, 6 | `announcer.test.ts` |
| 5 dedupe + rate limit | 3 | `announcer.test.ts` |
| 6 coverage table | 4 | `a11y.coverage.test.ts` |
| 7 reduced motion | 7 | `reduced-motion.test.ts` |
| 8 touch targets | 10 | `rn-layout-audit.test.ts` |
| 9 string externalization | 8 | `strings-lint.test.ts` |
| 10 pseudo-loc build | 9 | `pseudo-loc.test.ts` |
| 11 axe + keyboard harness | 11 | `a11y-gate.test.ts`, `keyboard.e2e.ts` |
| 12 text scaling | 11 | `text-scaling.test.ts` |
| 13 announcement previews | 6 | `verbosity-preview.test.tsx` |

## Risks & Mitigations

- **WebView/OS screen-reader variance makes "announced correctly" hard to
  assert end-to-end.** Mitigation: the announcer's output region is
  deterministic (announcement queue asserted directly); on-device SR manual
  checks are a documented checklist (`.dev/findings/` entries per OS), while
  CI asserts the layer we control.
- **Contrast suite false positives on decorative pairs.** Mitigation: the
  component-token usage map is generated from components (only used pairs
  audited); decorative usages are marked in the map with a reason (enumerated,
  reviewable).
- **Pseudo-loc snapshot churn.** Mitigation: expansion transform is
  deterministic and versioned; snapshots regenerate on transform bump only.
- **Lint strictness slows surface development.** Mitigation: the catalog API
  is ergonomic (typed keys + autocomplete); the escape hatch is explicit and
  reviewed; D6-1's pilot already proved the workflow.
- **Coverage fixture drift as new event families appear (D7 especially).**
  Mitigation: the canary test + a review item in the D7-4/D7-5 plans to
  extend the fixture with their families (lockstep notes present there).

## Effort Breakdown

| Step(s) | Work | Days |
|---|---|---|
| 1–2 | contrast audit + importer verification + Material You | 1.25 |
| 3–5 | announcer engine + coverage fixture + catalog | 1.25 |
| 6–7 | settings UI + motion resolution layer | 0.75 |
| 8–9 | strings lint + pseudo-loc | 1.0 |
| 10–11 | RN audit + CI gate wiring + scaling snapshots | 1.5 |
| — | full suite runs green in CI (budget ≤ 3 min) | 0.5 |
| **Total** | | **6.25** (story estimate: 6–8 days) |
