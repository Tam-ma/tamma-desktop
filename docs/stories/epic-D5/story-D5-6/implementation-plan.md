# Implementation Plan — Story D5-6: Command Palette, Keybindings, Themes & Performance Gates

## Scope & Deliverable

Deliver the application-wide command contribution registry and `⌘K`/`Ctrl+K` Palette, scoped/rebindable persisted shortcuts and F6 focus-area state machine, semantic light/dark/system themes with safe VS Code JSON/JSONC import, and reproducible real-WebView CI performance/accessibility gates covering every D5 surface and all product budgets. Include stable IDs/migrations, native-menu coordination, raw trace artifacts and explicit high-refresh verification.

## Pre-Reading

- `docs/stories/epic-D5/story-D5-6/D5-6-command-palette-keybindings-themes-and-perf-gates.md` — acceptance criteria and exact budgets.
- `docs/spec/PRODUCT-SPEC.md` §5 and `docs/architecture/SYSTEM-DESIGN.md` §7 — performance and native resource requirements.
- D5-1 through D5-5 commands/focus/instrumentation/capability surfaces; D1-4/D1-5 CLI/handoff actions and D4-5 governance.
- `packages/design-tokens` existing token structure/import conventions and `packages/client-runtime` telemetry/cursor markers.
- Existing workspace fuzzy-search/editor/keybinding/Markdown/theme parsing/benchmark/browser-automation dependencies and CI runner capabilities confirmed before selection.
- Tauri native menu/accelerator and WKWebView/WebView2/WebKitGTK frame/trace APIs selected by the workspace.

## Design Decisions

- **D1 — Commands are stable contributed descriptors, not arbitrary callbacks in Palette items.** Each descriptor has versioned ID, title/category/icon/keywords, `when`, typed args, default bindings, confirmation/risk and canonical executor. Executors call application/daemon services; dangerous effects are receipted/gated.
- **D2 — Shortcut resolution is scoped and deterministic.** Dialog > focused widget/area > mode > global precedence, with explicit `when` and platform modifier normalization. Same-precedence ambiguous active chords are configuration errors surfaced to the user, not first-registration-wins accidents.
- **D3 — Focus areas are a state machine with logical focus memory.** Default F6/Shift+F6 uses visible enabled areas in canonical order. Each area stores focus by stable item ID; modal traps/restores focus and Palette offers equivalent focus commands.
- **D4 — Themes compile to semantic tokens only.** Built-in and imported themes produce one validated token map plus terminal/syntax/diff palettes. Components never import raw VS Code keys or arbitrary CSS. Status has icon/text/pattern redundancy and accents are contrast-adjusted within semantic constraints.
- **D5 — VS Code import is a bounded data adapter.** JSONC comments/trailing commas are parsed by an approved non-executing parser, file size/depth/string/array limits are enforced, URLs/code/tasks/extensions are ignored/rejected and unsupported keys appear in an import report. No arbitrary file/network access beyond the explicitly selected file.
- **D6 — Performance gates combine absolute SLOs and versioned relative baselines.** Absolute product budgets always apply; a baseline also blocks meaningful regression on the same hardware/build class. Raw traces, variance and p95/p99/max are preserved; retries do not hide failures.
- **D7 — 60 Hz and 120 Hz evidence are separate.** Standard controlled three-OS legs enforce the 60 fps floor and defined dropped-frame scenarios. A real high-refresh leg measures 120 Hz capability; unavailable infrastructure is an unverified gate, not a pass inferred from requestAnimationFrame counts at 60 Hz.
- **D8 — UI telemetry is lightweight and non-sensitive.** Palette/search/focus activity is local metrics unless a canonical command emits its own domain/audit event. Prompts, paths, theme contents and keystrokes are not broad telemetry.

## Implementation Steps

1. **Define command/keybinding/focus contracts.** Inventory all D5/D1/D4 commands and create stable versioned descriptors, categories/keywords/when/args/risk/confirmation/executor, scope/precedence/chord schema, focus-area IDs and accessibility labels. Add CI drift requiring user-visible commands to be registered.
2. **Implement command registry and Palette.** Add context evaluation, fuzzy search/recent/frequent/context rank, grouped results, keyboard/mouse/screen-reader behavior, typed argument pickers/forms, disabled reasons, dangerous confirmation, pending/receipt/denied/conflict/unknown result and native-menu/Open-in-terminal integration.
3. **Implement keybinding storage/resolution/editor.** Normalize macOS/Windows/Linux modifiers, persist bindings by command ID/scope/when, resolve deterministic precedence, detect conflicts/reserved keys, implement non-executing capture mode, search/edit/reset/export/import/migration and coordinate native menu accelerators without double firing.
4. **Implement F6 focus manager.** Add visible-area registry/order, F6/Shift+F6 default commands, last-logical-focus memory by stable IDs, hidden-area skip/announcement, modal capture/restore, terminal/Composer/editor input safeguards and Palette focus alternatives. Verify responsive layouts and closed drawers.
5. **Implement semantic design-token runtime.** Audit/replace hardcoded component colors with shared light/dark/system semantic tokens for surfaces/text/borders/focus/ten inbox states/decisions/diff/graphs/charts/terminal/preview/device; add high-contrast/forced-colors/reduced-motion and contrast-safe accents without reload.
6. **Implement VS Code theme importer.** Add explicit local file selection, JSON/JSONC bounded parse, supported color/token/TextMate mapping, fallback/unsupported report, sanitized metadata, preview/revert/delete and persisted imported theme IDs. Add prototype-pollution/URL/code/CSS injection and cross-theme visual tests.
7. **Add shared performance instrumentation.** Instrument command/Palette/workflow switch milestones, daemon commit-to-render markers, frame/long-task/input latency, Worker/diff/Chat/Timeline/DAG/PTY/preview/device metrics and native full-process-tree RSS/CPU. Attach build/WebView/hardware/fixture hashes and retain raw traces.
8. **Build deterministic fixture/workload suite.** Generate controlled projects/inbox, 100k-event Timeline, large DAG/document chains, streaming Chat/PTY, 5k-line unified/split diffs and preview/device frame scenarios; define warm-up, scripted input/scroll, sample counts, frame-dropped accounting and return-to-idle assertions. Use no external network/provider dependency in benchmarks.
9. **Implement per-OS CI gates/baselines.** Run signed packaged WKWebView/WebView2/WebKitGTK benchmarks on controlled hosts; enforce all absolute latency/RSS budgets and 60 fps/zero-dropped controlled diff scenario, add real 120 Hz leg, compare approved relative regression threshold/variance and upload environment/raw traces/flamegraphs for failure diagnosis. Do not auto-update baselines on failure.
10. **Run accessibility/visual/whole-app verification.** Execute frontend/Rust/workspace standard checks, unit/component/keyboard/focus/theme/security tests, axe-like automated checks supported by existing tooling plus manual screen-reader/zoom/forced-colors review, three-WebView visual snapshots and representative command/receipt/governance E2E with restart/update persistence.
11. **Verify release evidence and cleanup.** Inspect packaged results for every target OS/hardware class, record any unsupported high-refresh/platform gate explicitly, ensure benchmarks leave no generated repository artifacts/daemons/worktrees and no heavy pane remains subscribed after return to idle.

## Data/Schemas

```text
CommandDescriptor {
  id, version, title, category, keywords, when,
  argsSchema?, risk: read|mutate|destructive,
  confirmation?: ConfirmationSpec, defaultBindings: KeyBinding[],
  executorKind: navigation|daemon_rpc|native_command
}

KeyBinding {
  commandId, chord, platform?: macos|windows|linux|all,
  scope: global|sidebar|inbox|canvas|composer|diff|terminal|preview|device|dialog,
  when?, source: default|user|imported
}

ThemeDefinition {
  themeId, displayName, kind: builtin|vscode_import,
  base: light|dark, semanticTokens: Record<SemanticToken, ColorValue>,
  syntaxPalette, terminalPalette, sourceMetadata?,
  unsupportedKeys: string[]
}

PerformanceRun {
  runId, buildSha, appVersion, webviewVersion, os, hardwareClass,
  refreshHz, fixtureSha256, scenario, warmupSpec, sampleCount,
  latencies: PercentileMetrics, frames: { total, dropped, p95FrameMs, p99FrameMs, maxFrameMs },
  rssByComponent, cpuByComponent, traceArtifactUri, baselineVersion
}
```

User keybindings/themes persist in daemon config/projections or bounded user blobs, not workspace repo config unless explicitly exported. Theme source is data-only. Benchmark artifact URIs are CI storage references; raw trace/result files are not committed to the product repository by test runs.

## Events

- Canonical command execution emits existing `CLI.COMMAND.*` where applicable, `WORKFLOW.*`, `DECISION.*`, `ACTION.*`, `PROVIDER.*`, `PR.*`, `PTY.*`, etc.; Palette adds no success event of its own for consequential effects.
- `KEYBINDING.UPDATED|IMPORTED|RESET` — command/scope/source and conflict count, never captured text input beyond the intended chord.
- `THEME.IMPORTED|APPLIED|REVERTED|DELETED` — theme ID/base/source hash/unsupported count, no arbitrary source payload.
- `UI.PALETTE.OPENED|COMMAND_SELECTED` and `UI.FOCUS_AREA.CHANGED` are optional bounded local metrics, not DCB workflow history.
- Performance regressions are CI results/notifications, not fabricated domain events. No raw prompts/keystrokes/theme file paths in broad telemetry.

## TDD Test Plan

- **Command registry drift/coverage** — stable unique IDs, every surface action registered, valid executor/when/args/risk/bindings, context enable/disable reasons, dangerous confirmation and canonical receipt/denial/conflict/unknown outcomes.
- **Palette component/E2E** — `⌘K`/`Ctrl+K`, fuzzy/recent/context ranking, keyboard/mouse/screen-reader, typed args, recent settings after restart, open latency <50 ms and no direct privileged executor bypass.
- **Keybinding parser/resolver** — cross-platform modifiers/chords, scoped/when precedence, dialog vs editor/terminal input, conflicts/ambiguity/reserved keys, capture no-execute, native-menu no-double-fire, import/export/reset/migration/persistence.
- **F6 state-machine/E2E** — forward/reverse canonical order, hidden/disabled skip, logical item focus restoration, modal trap/restore, responsive panes, rebound F6/Palette alternatives and no destructive input leakage.
- **Theme token/contrast tests** — every surface light/dark/system/high-contrast/forced-colors/reduced-motion, status color independence, focus/diff/inbox/provider accents/terminal/chart contrast and no-reload switching.
- **VS Code importer security/fixtures** — JSON/JSONC/comments/trailing commas, valid popular-shape fixtures, unsupported fallback/report, size/depth caps, prototype pollution, HTML/CSS/script/URL/tasks/extensions/code injection and preview/revert/delete/no network/fs beyond selection.
- **Performance micro/workload validation** — deterministic fixture hashes, instrumentation clock/marker correctness, dropped-frame definition, subscription cleanup/return idle and benchmark itself leaves no repo artifacts/processes.
- **Real WebView performance legs** — packaged three-OS cold-open/event/Palette/switch/RSS, 100k events/large DAG/docs/streaming/5k-line unified/split diff, 60 fps floor, controlled zero-dropped scroll and real 120 Hz capability; raw traces/variance/relative baseline regression fail appropriately.
- **Accessibility/visual/manual matrix** — automated rules plus keyboard-only all commands, screen-reader announcements, zoom/reflow, focus visibility, forced colors/reduced motion and three-WebView light/dark/imported-theme snapshots.
- **Whole-app security/governance E2E** — representative commands from every surface/default/rebound/native menu/handoff with actual daemon receipts and mandatory human floors; theme/keybinding import cannot call shell/fs/keychain/network or alter policy outside intended RPC.

## DoD

| AC | Satisfied by | Verified by |
|---|---|---|
| 1 — all-surface Palette/registry | Steps 1–2 | Registry drift/coverage and Palette E2E |
| 2 — contextual canonical commands | Step 2 | When/args/risk/receipt/governance tests |
| 3 — safe rebindable keybindings | Step 3 | Parser/scope/conflict/capture/native-menu/persistence tests |
| 4 — reliable F6/focus | Step 4 | State-machine/responsive/modal/input-safety E2E |
| 5 — readable semantic themes | Step 5 | Contrast/color-independence/all-surface visual audit |
| 6 — safe deterministic VS Code import | Step 6 | Fixture/mapping/fallback/security/no-effect tests |
| 7 — reproducible end-to-end telemetry | Steps 7–8 | Instrumentation/fixture/raw-trace validation |
| 8 — absolute/regression/60/120 gates | Step 9 | Controlled packaged three-OS + high-refresh CI evidence |
| 9 — keyboard/theme/perf quality | Steps 8–10 | Accessibility/visual/return-to-idle/raw-failure diagnostics |
| 10 — no command/import bypass | Steps 10–11 | Whole-app receipt/policy/security/restart/update E2E |

## Risks & Mitigations

- **A new surface ships mouse-only or absent from Palette.** Mitigation: stable command registry coverage/drift checks, surface contribution review and keyboard E2E in the story DoD.
- **Shortcut conflicts silently trigger the wrong action.** Mitigation: deterministic scoped resolver, ambiguity errors, non-executing capture and native-menu double-fire tests.
- **Imported theme injects CSS/code or destroys contrast.** Mitigation: data-only bounded adapter to semantic tokens, security corpus, contrast validation/fallback and preview/revert.
- **Average FPS hides visible jank.** Mitigation: raw frame distributions/p95/p99/max/dropped counts/long tasks, deterministic scripted scroll and no redefining metrics post-run.
- **CI hardware/WebView changes create false regressions or hides real ones.** Mitigation: hardware/WebView/build/fixture identity, versioned same-class baselines, variance/sample reporting and explicit baseline review.
- **120 Hz gate is marked passed on a 60 Hz runner.** Mitigation: verify actual display/compositor sampling/refresh capability and report unverified if dedicated infrastructure is absent.
- **Benchmarks leave artifacts/processes and pollute later runs.** Mitigation: isolated temporary TAMMA_HOME/projects/worktrees, teardown checks, CI artifacts outside repo and return-to-idle assertions.
- **Command Palette becomes a privileged effect bypass.** Mitigation: executor only calls canonical daemon/native services with receipts/confirmations/D4-5 gates and adversarial cross-surface tests.
