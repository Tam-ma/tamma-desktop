# Story D6-1: First-Run Welcome & Local Discovery UX

Status: drafted

## User Story

As a **new TammaDesktop user starting the app for the first time (or re-running
onboarding on a new machine)**,
I want **a Welcome window that automatically discovers my local repositories, my
installed subscription CLIs (Claude, Codex, Antigravity, Kimi, GLM, OpenCode,
Cursor, Gemini) and each account's health, walks me through accent-assigning my
accounts, creates my scratch project, and sets my initial Autonomy Dial**,
So that **I go from zero to a working supervised autonomy setup in under five
minutes without hand-editing config files — while seeing honest per-source
discovery states and never exposing or storing credentials anywhere but the OS
keychain.**

## Priority

P0 — the first ten minutes decide adoption; every other D6 surface is reached
*through* the state this flow creates (accounts, dial, project, scratch). It also
produces the account accents and dial default that D6-2/D6-4 render everywhere.

## Scope

**In scope:**

- The Welcome window (separate from the main shell): stepper with per-source
  discovery, account health actions, accent assignment, scratch creation, initial
  dial, theme pick, daemon-ready gating.
- The desktop client's consumption of D2's local-discovery RPC: repositories scan,
  subscription-CLI detection, per-account health probing (via D3's provider
  supervisor), and `tammad` readiness subscription.
- Scratch project creation and first-workspace registration UX (promotion itself
  is J-14/D5 switcher; here only creation + the affordance).
- Re-run affordance (`command.welcome.rerun` in the palette) and "resume
  onboarding" state after a partial first run.
- The honest-state rendering for every discovery item: found · logged-in ·
  expired · absent · unknown · error(with daemon reason).

**Out of scope:**

- The discovery *engine* (D2/D3 own the RPCs and probes — this story defines the
  UX contract and consumes them).
- OAuth/login flows inside the app (the wizard deep-links to CLI login commands /
  guidance; account linking itself is D3).
- Mobile onboarding (D7-4 pairs a phone to an *existing* host; nothing here).
- Autonomy dial *policy* semantics (D6-2; here only the initial-value UX).

## Acceptance Criteria

1. **Daemon-ready gating.** The Welcome window opens only after `tammad` reports
   ready over IPC; until then the window shows an honest "daemon starting…" state
   with live boot progress (steps reported by the daemon), not a blank or fake
   shell. If the daemon fails to start, the failure renders the daemon's error and
   a retry/diagnose action.
2. **Repo discovery.** The wizard lists repositories discovered by the D2 scan
   (path, default branch, health chip) with per-row actions: add as project /
   ignore. Rows that fail validation (not a git repo, path missing) show the exact
   daemon reason and an "re-link" affordance — never silent exclusion.
3. **CLI & account discovery.** For each subscription CLI
   (claude/codex/antigravity/kimi/glm/opencode/cursor/gemini) the wizard shows
   detected/not-detected with version; per detected driver, configured
   `ProviderInstanceId`s render with health (logged-in · expired · error) and a
   "sign in" guidance action (opens the D3-provided login command/URL — the
   wizard never collects credentials).
4. **Credential hygiene.** No credential material (tokens, keys, cookies) is ever
   displayed, logged, or written by the wizard; everything stays in the OS
   keychain via D3. A test plants a fake token in a probe response and asserts it
   never appears in any UI state, log line, or DCB event payload.
5. **Accent assignment.** The user can assign each account an accent color
   (account1..8 tokens) and display name; both persist via the daemon's config
   surface (`PROVIDER.INSTANCE.CONFIGURED` event) and render immediately in the
   ProviderAccountChip used later by composer/status bar.
6. **Scratch project.** One click creates the scratch workspace
   (`~/.tamma/scratch/…`) with the chosen name; the wizard states plainly that
   scratch is project-less and promotable later. Failure renders the daemon error
   verbatim and leaves nothing half-created.
7. **Initial Autonomy Dial.** The dial step defaults to 70, shows the live effect
   summary and always-escalate tick marks (per DESKTOP §10.1), and requires an
   explicit confirm. The value lands through the policy surface and is audited as
   `POLICY.CHANGED` (initial: 70 → chosen).
8. **Theme pick.** Light/dark/system choice (the imported-theme path is
   Settings, not the wizard); the choice applies to the wizard immediately
   (live preview within the step).
9. **Skippable & resumable.** Every step is skippable; partial completion
   persists (resume lands on the first incomplete step). Skipping everything
   still lands in the main shell with a contextual Inbox empty state and a
   palette command to re-run the wizard.
10. **Perf.** Welcome window open → first interactive step ≤ 1.0 s (p95) after
    daemon-ready; each discovery step renders streaming results as they arrive
    (per-source progress), never blocking on the slowest source.
11. **Keyboard & a11y.** The whole wizard is completable keyboard-only
    (J-15 contract), screen-reader announcements follow the 3-verbosity engine
    (discovery completion, per-step errors), and all copy is externalized (no
    inline strings).
12. **Honest states gallery.** Every async path in the wizard renders an explicit
    state (probing / unknown / error-with-reason); the wizard's states are added
    to the P-08 empty/error states prototype review.

## Dependencies

- **D5** — shell/window scaffolding, palette registry, theme pipeline.
- **D2** — `tammad` readiness subscription, repository scan RPC, scratch
  registry, config surface.
- **D3** — CLI detection, per-instance health probing, accent/name persistence
  (`PROVIDER.INSTANCE.*` events).
- **D4** — autonomy dial policy surface (`POLICY.CHANGED` emit path, always-
  escalate tick data from the acceptance-rules/action-catalog read model).
- **Design corpus** — DESKTOP §12 (first-run contract), DESIGN-STORIES J-01 +
  P-01 prototype, DESIGN-SYSTEM primitives (`AutonomyDial`, `ProviderAccountChip`,
  `StatePill`, `ConnectionStatusDot`).
- **Feeds** — D6-2 (dial rendering everywhere), D6-4 (account switcher),
  D6-5 (empty states seeded by the final step), D7-4 (nothing directly).

## Estimated Effort

5–7 days

## Dev Notes

- The wizard is a **projection consumer, not a state owner**: everything it shows
  is discovery-RPC output + config events; wizard-local state is only step
  position and draft choices. Crashing mid-wizard loses nothing durable.
- Discovery RPCs are partitioned per source (repos / CLIs / accounts / health) so
  the UI streams each independently (SYSTEM-DESIGN §5 subscription partitioning).
  Do not serialize behind the slowest probe.
- The initial dial write is the *same* policy command as D6-2's dial edit — one
  write path, one audit family. The wizard must not implement a parallel
  "onboarding-only" policy setter.
- The P-01 prototype walkthrough is a pre-work gate for this story (DESIGN-STORIES
  §5); record the review note in `story-D6-1/design-review.md`.
- Re-run semantics: the wizard is idempotent over existing state — discovered
  items already configured show as "configured" with edit affordances rather than
  duplicate creation.
- Copy tone: short, honest, no marketing. Every error string is the daemon's own
  reason, prefixed with context ("account health probe failed: <reason>").

## Change Log

| Date | Version | Changes | Author |
| ---- | ------- | ------- | ------ |
| 2026-11-26 | 1.0.0 | Initial story creation | Design sub-agent |
