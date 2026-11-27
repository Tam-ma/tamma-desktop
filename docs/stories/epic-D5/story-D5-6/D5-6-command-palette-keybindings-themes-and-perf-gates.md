# Story D5-6: Command Palette, Keybindings, Themes & Performance Gates

Status: drafted

## User Story

As a **keyboard-driven developer working across every Desktop surface**,
I want a `⌘K`/`Ctrl+K` Command Palette covering all commands, rebindable scoped keybindings with F6 area cycling, light/dark/system themes plus safe VS Code theme import, and automated 120 Hz/60 fps performance regression gates,
So that every workflow is fast and accessible on macOS, Windows and Linux without hidden mouse-only actions, unreadable themes, shortcut traps, or rendering regressions.

## Priority

P1 — This cross-cutting story completes the control-plane UX and turns broad performance promises into release evidence. Individual surfaces land basic keyboard support earlier; this story unifies and verifies the whole product.

## Scope

- Implement a context-aware command contribution registry and fuzzy Command Palette for navigation, workflow/decision actions, views/inspectors, providers/cost/pair/replay, settings/themes/help and CLI handoff.
- Implement persisted/rebindable scoped keybindings, conflict/reserved-key handling, import/export/reset, native-menu coordination and default F6/Shift+F6 area cycle with focus restoration.
- Implement semantic dual light/dark/system tokens, high-contrast/reduced-motion behavior and safe local VS Code theme JSON/JSONC import.
- Implement packaged real-WebView performance instrumentation, deterministic large-data fixtures, per-OS/hardware baselines and CI gates for latency, frame, memory and CPU budgets.

Out of scope: executing arbitrary palette commands/scripts, remote theme/package installation, per-pixel duplication of every VS Code theme feature, uncontrolled benchmark claims from developer laptops, and replacing real accessibility/manual review with automated checks alone.

## Acceptance Criteria

1. **The Palette covers all surfaces through one registry.** `⌘K` on macOS and `Ctrl+K` on Windows/Linux opens a searchable/fuzzy, keyboard- and mouse-accessible palette with recent/frequent/contextual ranking. Versioned command IDs cover project/scratch/workflow/inbox actions, Chat/Timeline/DAG/Documents, diff/comment/PR/CI/merge, PTY/preview/device, decisions, dial/providers/accounts/cost/budget/pair/replay, Open in terminal/Desktop handoff, themes/keybindings/settings/update/help and diagnostics.
2. **Commands are contextual, inspectable and canonical.** Availability/when-clauses reflect selection, pending decisions, platform capabilities and policy; disabled commands explain why rather than disappearing unpredictably or reporting fake success. Argument commands use typed pickers/forms and dangerous commands show exact subject/consequences/confirmation. Execution calls canonical daemon services with command IDs/receipts and surfaces pending/denied/conflict/unknown outcomes; Palette UI has no privileged direct effect path.
3. **Keybindings are rebindable and conflict-safe.** Users can view/search/default-reset, capture and edit chords per command and scope (`global`, project sidebar, inbox, canvas/mode, Composer, diff, terminal, preview, device, dialog), with platform-normalized modifiers and documented `when` precedence. Capture mode does not execute the bound action; conflicts/reserved OS/browser/WebView shortcuts are warned or blocked according to policy, ambiguous same-scope bindings cannot silently pick one, and bindings import/export/validate/persist across restart.
4. **F6 area cycling never strands focus.** Default F6 cycles forward and Shift+F6 backward through visible Project Sidebar → Workflow Inbox → Central Canvas → Composer → Right Inspector → Status Bar, skipping hidden/disabled areas with an accessible announcement. Each area restores its last logical focused item/selection, dialogs capture and restore focus correctly, terminal/editor/text input cannot accidentally trigger destructive shortcuts, and equivalent Palette commands provide focus access when F6 is rebound/unavailable.
5. **Semantic themes remain readable in light, dark and system modes.** All surfaces use shared semantic color/type/spacing/motion tokens rather than hardcoded status colors; light/dark/system switching applies without reload and preserves selection, focus, diffs, ten inbox states, provider accents, charts, terminal and preview/device framing. Text/non-text contrast, focus indicators and color-independent status/icon/label cues meet WCAG AA targets, with reduced-motion/high-contrast/forced-colors accommodations.
6. **VS Code theme import is safe and deterministic.** Explicit local `.json`/UTF-8 JSONC theme files are size/depth-capped and parsed without evaluating code or fetching URLs. Supported `colors`, semantic/token/textMate settings map through a documented adapter to Tamma semantic tokens/editor/diff/terminal palettes; unsupported keys are reported and use intentional fallback rather than arbitrary CSS injection. Imported metadata/name/author is sanitized, source content cannot access files/network/Tauri APIs, and users can preview/revert/delete imported themes.
7. **Performance instrumentation is end-to-end and reproducible.** Packaged app benchmarks run in real WKWebView/WebView2/WebKitGTK on controlled per-OS hardware with deterministic daemon/project/workflow fixtures, defined warm-up, foreground state, sample counts and raw frame/long-task/input/IPC/RSS/CPU traces. Metrics include component attribution and p50/p95/p99/max, not just an average that hides jank; results and environment/version/fixture hashes are retained as CI artifacts.
8. **Absolute and regression budgets are release gates.** CI enforces cold open ≤1.0 s p95, daemon-event-to-render ≤50 ms p95, Palette open <50 ms, cached workflow switch <100 ms, idle Desktop+daemon ≤180 MiB and daemon ≤40 MiB. It covers 100k-event Timeline, large DAG/doc lineage, active Chat/PTY streams, inbox/project lists and 5k-line unified/split diff: standard legs enforce 60 fps floor, dedicated high-refresh legs prove 120 Hz capability, and the controlled 5k-line scroll release scenario has zero dropped frames. Versioned baselines also fail statistically significant regressions beyond the approved threshold even when an absolute limit still passes.
9. **Keyboard/theme/performance quality is verified across surfaces.** Automated and manual-accessibility checks cover Palette/commands/conflicts/F6/dialog/focus restoration, screen-reader names/state/result announcements, zoom/reflow, reduced motion, forced colors, light/dark/imported themes and visual regressions in all three WebViews. Performance tests include subscription cleanup and return-to-idle after closing heavy panes; failures produce actionable traces rather than repeated-until-pass flakiness.
10. **Whole-app E2E proves no shortcut or command bypass.** Packaged tests execute representative commands from every surface with default/rebound/imported settings, native menus and CLI/Desktop handoff, verify daemon receipts/governance and persistence across update/restart, and run standard frontend/Rust/workspace checks. Command/theme import cannot invoke shell/fs/keychain/network or alter policy except through the intended governed command.

## Dependencies

- **Prerequisite:** D5-1 through D5-5 surfaces/capabilities and their basic keyboard/instrumentation hooks; D1-5 handoff; D4-5 command authorization; packages/design-tokens and client-runtime telemetry.
- **CI infrastructure:** Controlled macOS/Windows/Linux performance hosts, high-refresh-capable runner/display harness and signed packaged builds.
- **Related:** D6 visual/accessibility polish consumes these tokens/contracts but cannot lower contrast/performance or introduce unregistered commands silently.

## Estimated Effort

6–8 days

## Dev Notes

- Command IDs are stable API. Labels/keybindings may change without breaking persisted user settings; removing/renaming an ID needs migration/deprecation handling.
- F6 is about logical focus areas, not a DOM index loop. Hidden responsive areas and modal focus need explicit state-machine behavior.
- VS Code themes are data, not extensions. Do not import extension code, arbitrary CSS, remote URLs or workspace settings with command/task side effects.
- Performance CI must pin hardware/WebView/build/fixture conditions and retain raw traces. If dedicated 120 Hz infrastructure is unavailable, mark that release gate unverified rather than extrapolating from a 60 Hz run.
- A zero-dropped-frame scenario needs a deterministic scripted scroll and frame accounting method documented per WebView; do not redefine dropped frames after seeing results.
