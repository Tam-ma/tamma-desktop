# Investigation: Agent-to-Agent Thread Messaging UI (`apps/desktop`)

Branch: `feat/agent-thread-messaging`  
Contract: `docs/spec/AGENT-THREAD-MESSAGING.md` (§3.3, §4.2, §4.3, §4.5, §6)  
Scope: `apps/desktop/**` only (daemon crates under `crates/**` are out of scope).

---

## 1. Files, Stores, Components, and Types to Touch (`file:line`)

### Existing files to update

| Area | File & Lines | Current Role & Planned Change |
|---|---|---|
| IPC wire & projection types | `apps/desktop/src/lib/ipc/types.ts:140-182` | Defines `MessageItem`, `DividerItem`, `InterventionItem`, `DecisionItem`, and `OrcItem`. Add `SenderKind`, `ThreadMessage`, `normalizeThreadMessage`, `AgentMessageSentItem`, `AgentWaitItem`, `AgentMessagingSettings`; add optional provenance fields (`senderKind`, `senderThreadId`, `senderAttemptId`, `senderThreadTitle`, `hop`) to `MessageItem` and `SubThreadLine` (`types.ts:185-190`); add agent-messaging event variants to `DaemonEvent` (`types.ts:433-459`). |
| Closed `daemon_call` ops (TS) | `apps/desktop/src/lib/ipc/daemon-ops.ts:52-61` | Defines `DaemonOp` variants (`config_resolve`, `config_layers`, `config_validate`, `config_provenance`). Add `config_set_local` op (`{ op: "config_set_local"; path: string; value: boolean \| number \| string; repo_path?: string; scope?: string; expected_generation?: number }`). |
| Closed `daemon_call` ops (Tauri host) | `apps/desktop/src-tauri/src/daemon_ops.rs:277-297`, `1103-1137` | Defines Rust `DaemonOp` enum and `plan()` mapping to fixed `tammad` JSON-RPC methods. Add `ConfigSetLocal` variant validated and mapped to `"config.set_local"` (matching `SetParams` in `crates/tamma-threads/src/catalog.rs:161-170` and `config_set_local` at `catalog.rs:429-447`). |
| Demo `daemon_call` handler | `apps/desktop/src/lib/ipc/demo-ops.ts:245-260` | Exhaustive `switch (op.op)` for `DaemonOp`. Handle `config_set_local` in-memory and reflect stored local overrides in `config_resolve` (no fake/demo threads or messages added). |
| Pure projection reducer | `apps/desktop/src/lib/stores/reducer.ts:58-124`, `159-315` | Holds `DaemonState`, `initialDaemonState()`, and `applyEvent()`. Add `unreadAgentThreads: Record<string, number>`, `threadTitles: Record<string, string>`, and `agentMessaging: AgentMessagingSettings` to `DaemonState`; handle the new `DaemonEvent` variants (`thread.agent_message.sent`, `thread.agent_wait.started`, `thread.agent_wait.finished`, `thread.message.queued`, `thread.steer.applied`). |
| Live DCB event projection | `apps/desktop/src/lib/stores/projection.ts:29-57`, `227-548`, `564-587` | Maps `StoredEvent` types (`PROJECTED_TYPES`) into `DaemonState`. Project `THREAD.MESSAGE.QUEUED`, `THREAD.STEER.APPLIED`, `THREAD.AGENT_MESSAGE.SENT`, `THREAD.AGENT_WAIT.STARTED`, `THREAD.AGENT_WAIT.FINISHED` and reset new state fields in `resetLiveProjection()`. |
| App-level daemon store | `apps/desktop/src/lib/stores/daemon.svelte.ts:31-196` | Singleton Svelte 5 runes store (`daemon`). Clear unread agent messages in `selectProject()` (`daemon.svelte.ts:149-151`); add `markAgentMessagesRead()`, `hasUnreadAgentMessages()`, `unreadAgentMessageCount()`, `threadTitle()`, `loadAgentMessagingSettings()`, and `setAgentMessaging()` calling `config_set_local`. |
| Main timeline row dispatcher | `apps/desktop/src/lib/components/canvas/OrcRow.svelte:12-34` | Dispatches `OrcItem` kinds (`divider`, `message`, `intervention`, `decision`). Route `message` with `senderKind === "agent"` to `AgentMessageBubble.svelte`, and `agent_sent` / `agent_wait` to `AgentMessageRow.svelte`. |
| Left-nav project/thread list row | `apps/desktop/src/lib/components/nav/ProjectRow.svelte:33-61` | Renders each project's main `orc` thread in the sidebar. Show the unread agent-message dot when `daemon.hasUnreadAgentMessages(project.id)` is true. |
| Thread tree inspector | `apps/desktop/src/lib/components/dock/ThreadTreeInspector.svelte:99-118` | Lists durable threads from `thread.tree`. Show the unread agent-message dot on rows with unread agent messages and mark read on selection. |
| Sub-thread dock tabs | `apps/desktop/src/lib/components/dock/SubThreadDock.svelte:58-68` | Renders active sub-thread tabs. Show the unread agent-message dot on tabs with unread agent messages and clear on selection. |
| Settings view (Config Studio) | `apps/desktop/src/lib/components/views/ConfigStudio.svelte:349-361` | Renders Simple Mode settings sections (`General`, `Model switching`, `Per-task model priority`, `Role allow / deny`, `Desktop app`). Register and render `<AgentsMessagingSection />` as the **Settings → Agents** local section. |
| Design tokens | `apps/desktop/src/app.css:9-135` | Defines Quiet Studio tokens in `@theme` (dark), `:root[data-theme="light"]`, `@media (prefers-color-scheme: light) :root:not([data-theme])`, and `:root[data-theme="high-contrast"]`. Add `--color-agent-msg`, `--color-agent-msg-surface`, and `--color-agent-msg-border` meeting WCAG AA (>= 4.5:1 text) in dark/light and WCAG AAA (>= 7:1) in high-contrast. |
| WCAG contrast gate test | `apps/desktop/src/lib/themes.test.ts:47-79` | Parses `src/app.css` and checks WCAG contrast ratios across dark, light, and high-contrast themes. Extend assertions to verify `agent-msg` against `bg`, `surface`, and `agent-msg-surface`, plus `fg`/`muted` against `agent-msg-surface`. |
| Anti-leak static guard | `apps/desktop/src/lib/anti-leak.test.ts:95-99` | Enforces no Svelte transitions on streaming rows. Extend row component regex to include `AgentMessageBubble` and `AgentMessageRow`. |

### New files to create

| File | Purpose |
|---|---|
| `apps/desktop/src/lib/components/canvas/AgentMessageBubble.svelte` | Receiving-side agent message bubble with distinct surface/border tokens and clickable `From agent · <thread title>` chip linking to the sender thread. |
| `apps/desktop/src/lib/components/canvas/AgentMessageRow.svelte` | Sending-side compact timeline row for `Sent to <title> · queued\|steered` (linking to target) and `Waiting on <title>…` (resolving to finished / timed out). |
| `apps/desktop/src/lib/components/views/AgentsMessagingSection.svelte` | Settings → Agents local section with *Let agents message other threads* (`agents.messaging.enabled`, default `true`) and *Allow cross-project messages* (`agents.messaging.cross_project`, default `false`) bound to `config.set_local`. |
| `apps/desktop/src/lib/threads/navigate.ts` | Small helper coordinating `daemon` and `ui` to jump to a referenced thread (project thread, sub-thread dock tab, or thread tree inspector node) and clear unread markers. |
| `apps/desktop/src/lib/components/__tests__/agent-messaging.test.ts` | Vitest suite (using local fixtures only, zero demo data) covering `AgentMessageBubble`, `AgentMessageRow`, unread agent-message dots, `AgentsMessagingSection` (`config.set_local` calls), and `projection`/`reducer`/`daemon` event handling. |

---

## 2. How the Current Timeline Renders Messages and Events

1. **Transport → Store → Projection**:
   - `TauriShell` (`apps/desktop/src/lib/ipc/tauri-transport.ts:19-27`) is the sole `listen()` subscriber (enforced by `anti-leak.test.ts:88-93`). It forwards `DaemonEvent` payloads to `DaemonStore`.
   - `DaemonStore` (`apps/desktop/src/lib/stores/daemon.svelte.ts:69-71`, `96`, `137-140`) batches events through `EventBatcher` (16 ms frame) and calls `applyBatch(this.state, batch)` in `reducer.ts:317-321`.
   - Live `tammad` events arrive wrapped in `{ kind: "tammad.events", events: StoredEvent[], ... }` (`types.ts:454`), routed by `reducer.ts:293-295` into `applyStoredEvents()` (`projection.ts:551-561`), which deduplicates by decimal `seq` and runs `projectStoredEvent()` (`projection.ts:227-548`).
   - `projectStoredEvent()` appends `OrcItem` entries into `state.threads[projectId]` via `pushThread()` (`projection.ts:103-109`), and sub-thread lines into `sub.lines` (`projection.ts:303-333`).
2. **Timeline Rendering**:
   - `CenterCanvas.svelte:23` renders `<OrcThread />` when `ui.view === "orc"`.
   - `OrcThread.svelte:15-23` passes `daemon.activeThread` (`state.threads[activeProjectId]`) into `<VirtualStream>` (`@tanstack/svelte-virtual`), rendering `<OrcRow {item} />` for each `OrcItem`.
   - `OrcRow.svelte:12-34` switches on `item.kind`:
     - `"divider"` (lines 12-17): horizontal task separator.
     - `"message"` (lines 18-25): `<article>` with right-aligned `item.author` label (`text-accent` for `orc`, `text-muted` for `user`) and plain text `<p>`. User messages have no bubble surface — they are plain rows on `bg-bg`.
     - `"intervention"` (lines 26-27): `<InterventionCard card={item} />` (`InterventionCard.svelte:16-34`), styled with `.steer-stripes` and `border-l-2 border-steer`.
     - `"decision"` (lines 28-33): bordered card with Lawh action button.
   - Sub-threads render separately in the bottom dock via `SubThreadDock.svelte:98-112` → `SubThreadView.svelte:38-42` (`VirtualStream` of `SubThreadLine`).

---

## 3. How Settings Sections Are Registered

Settings in Tamma Desktop live in the global view registry (`ui.view`):

1. **Global View Registration**:
   - `UiStore` defines `GlobalView` (`apps/desktop/src/lib/stores/ui.svelte.ts:80-81`) including `"config"` and `"preferences"`.
   - `GlobalView.svelte:21-31` maps each view id to `{ title, subtitle, icon }` and lines `63-81` render the active view component in the center pane while preserving the 4-zone shell.
   - `LeftNav.svelte:23-28` registers the 4 bottom toolbar buttons; the first is `{ view: "config", label: "Settings", title: "Settings · Config Studio", icon: "settings", ... }` (`LeftNav.svelte:24`).
   - `CommandPalette.svelte:35-54` also exposes Settings commands (`Config Studio`, `Keybindings…`, `Preferences`).
2. **Sections Inside Settings (`ConfigStudio.svelte`)**:
   - `ConfigStudio.svelte:267-360` renders stacked `<section class="card p-4" aria-label="…">` cards in Simple Mode:
     - `General` (`ConfigStudio.svelte:268-283`)
     - `Model switching` (`ConfigStudio.svelte:285-293`)
     - `Per-task model priority` (`ConfigStudio.svelte:295-318`)
     - `Role allow / deny` (`ConfigStudio.svelte:320-347`)
     - `Desktop app` (`ConfigStudio.svelte:349-360`) — an immediate-persist local/native section (uses `<Toggle>` and calls IPC directly without waiting for Config Studio's TOML Apply).
   - **Settings → Agents** fits directly as a dedicated `<AgentsMessagingSection />` card inside `ConfigStudio.svelte` (Simple Mode), using the existing `<Toggle>` primitive (`apps/desktop/src/lib/components/primitives/Toggle.svelte:1-28`) and persisting each toggle immediately to `tammad`'s local catalog layer via `daemon_call` `{ op: "config_set_local", path: "agents.messaging.<key>", value }`.

---

## 4. How T3 Code Renders Agent-Sent Thread Messages

Inspected `/Users/mahmouddarwish/Code/t3code/apps/web/src` and its shared presentation helper:

1. **Message Model (`types.ts`)**:
   - `/Users/mahmouddarwish/Code/t3code/apps/web/src/types.ts:75-92`: `ChatMessage` carries `createdBy?: OrchestrationV2Actor`, `creationSource?: OrchestrationV2CreationSource`, `senderThreadId?: ThreadId` (line 86), and `linkedSender?: OrchestrationV2LinkedSender` (line 87).
   - `/Users/mahmouddarwish/Code/t3code/apps/web/src/session-logic.ts:648` preserves `senderThreadId` when projecting timeline items into chat messages.
2. **Attribution Classification (`userMessage.ts`)**:
   - `/Users/mahmouddarwish/Code/t3code/packages/client-runtime/src/userMessage.ts:62-119`: `resolveUserMessagePresentation()` inspects `message.role === "user"` and `message.createdBy === "agent"`: when `creationSource === "server"` it returns `attribution: "t3code"`, otherwise `attribution: "agent"` (lines 111-116).
   - `resolveUserMessageGrouping()` (`userMessage.ts:125-131`) refuses to group agent-attributed messages with user messages (`attribution === null` required), keeping them visually distinct from user bubbles.
   - `composerPromptHistory.ts:175` excludes messages with `attribution !== null` from the user's Up-arrow prompt history.
3. **Timeline Rendering (`TimelineUserMessageRow.tsx`)**:
   - `/Users/mahmouddarwish/Code/t3code/apps/web/src/components/chat/TimelineUserMessageRow.tsx:467-471`: derives `senderRef` from `row.message.linkedSender ?? scopeThreadRef(ctx.activeThreadEnvironmentId, row.message.senderThreadId)`.
   - `TimelineUserMessageRow.tsx:496-509`: checks `const folded = userMessage.attribution === "agent"`, resolves `senderShell` via `useQuietThreadShell(folded ? senderRef : null)`, computes `senderTitle` and `senderLabel` (falling back to `"Agent"`), and `canOpenSender`.
   - `TimelineUserMessageRow.tsx:904-972`: stamps `data-user-message-attribution="agent"` (line 906), renders an accessible `<MessageAuthorHeading>` naming `senderLabel` (lines 955-961), and renders `<FoldedMessageHeader icon={MessagesSquareIcon} label={senderLabel} summary={foldSummary} ... />` (`TimelineUserMessageRow.tsx:404-440`, `963-972`) so agent messages fold to a single header line and never visually blend in with the user's own messages.
   - `TimelineUserMessageRow.tsx:853-860`: renders an `Open thread` `<InlineButton>` calling `ctx.onOpenThread(senderRef.threadId, senderRef.environmentId)` to jump straight to the sender thread.
4. **Queued Agent Messages (`QueuedRunsControl.tsx`)**:
   - `/Users/mahmouddarwish/Code/t3code/apps/web/src/components/chat/QueuedRunsControl.tsx:468-535`: applies the same `resolveUserMessagePresentation()` + `senderThreadId` lookup (`lines 471-482`) and renders a dashed queued bubble with `<FoldedMessageHeader>` (`lines 526-535`) plus an `Open thread` button (`lines 581-591`).
5. **Contrast with Tamma Desktop's Spec**:
   - T3 Code folds agent messages into a collapsed user-aligned row with a separate `Open thread` action on hover.
   - Per `docs/spec/AGENT-THREAD-MESSAGING.md` §3.3, Tamma Desktop intentionally makes provenance always visible upfront:
     - **Receiving side**: distinct tinted bubble (never styled like a user row/bubble) with a prominent clickable header chip `From agent · <thread title>` linking directly to the sender thread, and body visible immediately.
     - **Sending side**: dedicated compact timeline rows (`Sent to <thread title> · queued|steered` and `Waiting on <thread title>…`), plus an unread agent-message dot in the thread list.

---

## 5. Exact Implementation Plan

1. **Wire types & Tauri `config.set_local` bridge**:
   - Update `apps/desktop/src/lib/ipc/types.ts` with `SenderKind`, `ThreadMessage`, `normalizeThreadMessage`, `AgentMessageSentItem`, `AgentWaitItem`, `AgentMessagingSettings`, extended `MessageItem`/`SubThreadLine`/`OrcItem`, and new `DaemonEvent` variants.
   - Add `config_set_local` to `apps/desktop/src/lib/ipc/daemon-ops.ts`, `apps/desktop/src-tauri/src/daemon_ops.rs` (with unit tests in `daemon_ops.rs`), and `apps/desktop/src/lib/ipc/demo-ops.ts`.
2. **Daemon store, reducer, and DCB projection**:
   - Extend `DaemonState` in `apps/desktop/src/lib/stores/reducer.ts` with `unreadAgentThreads`, `threadTitles`, and `agentMessaging`.
   - Project `THREAD.MESSAGE.QUEUED`, `THREAD.STEER.APPLIED`, `THREAD.AGENT_MESSAGE.SENT`, `THREAD.AGENT_WAIT.STARTED`, and `THREAD.AGENT_WAIT.FINISHED` in `apps/desktop/src/lib/stores/projection.ts` (and matching direct `DaemonEvent` cases in `reducer.ts`).
   - Add `markAgentMessagesRead`, `hasUnreadAgentMessages`, `unreadAgentMessageCount`, `threadTitle`, `loadAgentMessagingSettings`, and `setAgentMessaging` to `apps/desktop/src/lib/stores/daemon.svelte.ts`, clearing unread dots on `selectProject()`.
   - Add `apps/desktop/src/lib/threads/navigate.ts` to jump to sender/target threads and clear unread state.
3. **Design tokens & contrast gate**:
   - Add `--color-agent-msg`, `--color-agent-msg-surface`, and `--color-agent-msg-border` to `apps/desktop/src/app.css` across dark, light, `@media (prefers-color-scheme: light)`, and high-contrast themes.
   - Extend `apps/desktop/src/lib/themes.test.ts` to assert WCAG AA (>= 4.5:1) for dark/light and WCAG AAA (>= 7:1) for high-contrast on all new tokens.
4. **UI components**:
   - Create `AgentMessageBubble.svelte` (distinct bubble + `From agent · <thread title>` clickable chip linking to sender thread, never styled like a user message).
   - Create `AgentMessageRow.svelte` (`Sent to <title> · queued|steered` linking to target, and `Waiting on <title>…` resolving to finished/timed out).
   - Wire both into `OrcRow.svelte`.
   - Add unread agent-message dots to `ProjectRow.svelte`, `ThreadTreeInspector.svelte`, and `SubThreadDock.svelte`.
   - Create `AgentsMessagingSection.svelte` with *Let agents message other threads* (`agents.messaging.enabled`, default on) and *Allow cross-project messages* (`agents.messaging.cross_project`, default off) calling `config_set_local`, and mount it in `ConfigStudio.svelte`.
5. **Tests & verification gates**:
   - Add `apps/desktop/src/lib/components/__tests__/agent-messaging.test.ts` (local fixtures only, no demo data) testing:
     - `AgentMessageBubble` chip, distinct styling, and sender thread link click.
     - `AgentMessageRow` for queued, steered, waiting, finished, and timed-out states + target link.
     - Unread agent-message dot in thread list appearing on incoming agent message and clearing on selection.
     - `AgentsMessagingSection` defaults and calling `config.set_local` (`agents.messaging.enabled`, `agents.messaging.cross_project`).
     - Live DCB event projection (`THREAD.MESSAGE.QUEUED`, `THREAD.STEER.APPLIED`, `THREAD.AGENT_MESSAGE.SENT`, `THREAD.AGENT_WAIT.STARTED/FINISHED`) and `normalizeThreadMessage` snake_case/camelCase parsing.
   - Extend `apps/desktop/src/lib/anti-leak.test.ts` and `apps/desktop/src/lib/themes.test.ts`.
   - Run `pnpm -C apps/desktop typecheck`, `pnpm -C apps/desktop test`, and `cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml` (for the `daemon_ops.rs` unit tests).
   - Pull `--no-rebase`, commit only our explicit files, and push to `origin feat/agent-thread-messaging`.
