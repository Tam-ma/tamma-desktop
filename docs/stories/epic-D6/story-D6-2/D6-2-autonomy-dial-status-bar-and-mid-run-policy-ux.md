# Story D6-2: Autonomy Dial Status Bar & Mid-Run Policy UX

Status: drafted

## User Story

As a **supervising user of the autonomous drivetrain (often mid-run, often
distracted)**,
I want **a persistent, non-hideable status bar carrying a continuously adjustable
Autonomy Dial (70–100) with always-escalate policy tick marks, a mid-run
`POLICY.CHANGED` toast whenever policy shifts under running workflows, and a
non-hideable escalation badge for pending decisions**,
So that **I always know — at a glance, from any surface — how much autonomy the
system currently has, exactly what the next notch of autonomy buys or costs, when
a running workflow will re-read changed policy, and when a human decision is
waiting; and so that no combination of theming, density settings, or window
state can hide those facts from me.**

## Priority

P0 — the dial is the product's central trust control (PRODUCT-SPEC §3.1: "autonomy
is a dial, not a mode"); the status bar is its permanent home and the escalation
badge is the attention contract's anchor (DESKTOP §10). Without this story the
dial exists as config but not as UX.

## Scope

**In scope:**

- The persistent bottom status bar (28 px, non-hideable) as specified in DESKTOP
  §10: compact Autonomy Dial, always-escalate tick indicator, escalation badge ⚑,
  quota failover indicator (visual slot; data wiring shared with D6-4), transport
  + daemon health + IPC latency readouts.
- The full `AutonomyDial` popover: 70–100 slider, always-escalate class tick
  marks with labels, live effect summary, per-document-type override list with
  jump-to-edit, keyboard operation, live SR value announcements.
- Mid-run `POLICY.CHANGED` toast: fires when dial/overrides/acceptance-rules
  change while ≥ 1 workflow is running; names affected workflows and the
  next-gate re-read semantics; auditable.
- The non-hideable escalation badge: mirrors pending-decision count everywhere
  (status bar, tray, window title region), immune to snooze/theme/density.
- Dial edits from the status bar popover only through the daemon's policy command
  (`policy.dial.set`) with receipts; no optimistic value.

**Out of scope:**

- The dial's *policy semantics* — always-escalate floor enforcement, per-type
  overrides storage, acceptance-rules model (D4 owns; this story renders and
  writes through its seams).
- The quota bars' data plumbing and failover banner UX (D6-4 — this story only
  reserves the status-bar layout slot and renders `QuotaBar`/`FailoverNotice`
  shells with honest `unknown` states until D6-4 lands).
- Mobile dial editing (D7-4/D7-5 Settings — same component, RN twin).
- Escalation *routing* (who decides — D4).

## Acceptance Criteria

1. **Persistent & non-hideable.** The status bar renders in every window state
   (maximized, compact, all canvas modes, inspector collapsed) at ≥ 28 px; there
   is no setting, theme, or command that hides it. A layout test enumerates the
   states and asserts presence.
2. **Dial always visible.** The compact dial (value + mini-gauge) is permanently
   in the status bar; one interaction (click or `⌘L`) opens the popover; the
   popover closes with snap (0 ms) and returns focus to the invoker.
3. **Continuous 70–100 slider.** The popover slider adjusts any integer value
   70–100 via pointer drag, arrow keys (±1, ⇧ ±5), and direct typed entry; each
   change commits through `policy.dial.set` and renders the daemon's confirmed
   value (never optimistic; the ≤ 50 ms round-trip makes pending visually
   momentary).
4. **Always-escalate tick marks.** The slider renders one labeled notch per
   always-escalate action class at the level from which the class is permitted;
   below its notch a class is always-escalate. Ticks come from the D4
   action-catalog read model — never hardcoded in the client. If the catalog
   changes, the ticks change on next popover open (no restart).
5. **The floor cannot be visually lied about.** The popover cannot render a state
   implying an always-escalate class is auto-approved when the catalog says
   otherwise; the effect-summary line is generated from the same read model as
   the ticks (one source, two renderings — pinned by a consistency test).
6. **Live effect summary.** The popover shows a one-line summary of what the
   current value means ("at 82: reviews auto-accepted, deployments escalate"),
   generated from the read model, refreshed when the dial or catalog changes.
7. **Per-document-type overrides.** The popover lists active overrides
   (type + value) with jump-to-edit into the Settings policy surface (D5
   settings shell); overrides render distinct from the global value.
8. **Mid-run `POLICY.CHANGED` toast.** When dial/override/rules change while
   ≥ 1 workflow is mid-run, a toast appears within 200 ms of the event: the
   change (old → new, what surface made it), the affected running workflow
   names, and "re-reads at next gate" wording. The toast is dismissable; the
   change is permanently auditable in the DCB Events tab (filter
   `POLICY.CHANGED`).
9. **Audited changes.** Every dial/override edit from this surface emits
   `POLICY.CHANGED` (tags: actor, surface `status-bar`, old, new); a test drives
   an edit and asserts the event's presence and shape from the stream.
10. **Non-hideable escalation badge.** The ⚑ badge mirrors the pending-decision
    count, renders in the status bar at all times, is never affected by
    snooze/archive/theme/density, and clicking it focuses the Inbox's first
    pending DecisionCard. Only resolution (or explicit decline) clears it —
    verified by a test that snoozes its card and asserts the badge persists.
11. **Status bar truth readouts.** Transport/daemon-health dot, daemon+webview
    RSS, and IPC latency heartbeat render live; latency is amber past 50 ms and
    red past 150 ms with a diagnostics action (the resource telemetry surface,
    SYSTEM-DESIGN §7).
12. **A11y & keyboard.** The dial is a full `slider` ARIA widget (min 70, max
    100) with live value announcements (verbosity-aware); the popover, badge,
    and toast are announced per the 3-verbosity engine (badge count changes:
    polite; toast: polite; decision-required: assertive); everything is
    keyboard-operable; all strings externalized.
13. **Motion & perf.** No animation on value/badge changes; popover opens in
    ≤ 80 ms; status bar re-renders on its subscriptions only (summary-level
    deltas — SYSTEM-DESIGN §5 partitioning), keeping the 60 fps floor under
    streaming in the canvas above it.

## Dependencies

- **D5** — status bar shell slot, popover/toast framework, settings surface.
- **D4** — policy store + `policy.dial.set` command + `POLICY.CHANGED` event +
  action-catalog/acceptance-rules read model (tick + effect-summary source) +
  per-document-type override storage.
- **D6-1** — initial dial value + the `AutonomyDial` primitive (whichever lands
  first owns the primitive; the other consumes).
- **D6-4** — `QuotaBar`/`FailoverNotice` status-bar slots (shells here, data
  there).
- **D6-3** — DecisionCard (badge deep-links into it).
- **D6-5** — toast framework + focus restoration contract (consumed here, owned
  there if it lands first).
- **Design corpus** — DESKTOP §10 (spec is authoritative), DESIGN-STORIES J-06 +
  P-04 prototype, DESIGN-SYSTEM §4.3 `AutonomyDial`.

## Estimated Effort

4–6 days

## Dev Notes

- The status bar is a **summary-level subscriber only**: `workflow.summary`
  deltas, policy projection, telemetry heartbeat — never per-event streams (the
  canvas owns those). This is what makes "always visible" affordable.
- The dial's write path is the SAME command the Welcome wizard (D6-1) and mobile
  Settings (D7-5) use — `surface` tag distinguishes origin in the audit trail.
  No surface-local policy mutations.
- Mid-run semantics are honest by design: the toast says "re-reads at next
  gate" because running workflows read policy when needed (never cached) —
  PRODUCT-SPEC §3.1. The UI must never imply instantaneous re-leashing.
- The escalation badge is a product invariant, not a component nicety: any PR
  that makes it conditionally rendered fails review (call it out in the
  component doc-comment).
- The effect-summary generator lives client-side but is *data-driven* from the
  read model; when the catalog's vocabulary grows, the generator's templates
  grow in the string catalog — never in component logic.
- Tray + OS notification mirroring of the badge state goes through the Tauri
  tray/notification API with the same count source; OS notification *content*
  rules follow the desktop (local, plaintext — only mobile push is
  content-free).

## Change Log

| Date | Version | Changes | Author |
| ---- | ------- | ------- | ------ |
| 2026-11-26 | 1.0.0 | Initial story creation | Design sub-agent |
