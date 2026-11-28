/**
 * Typed wire contract between the Svelte UI, the Tauri host (`src-tauri/src/ipc.rs`)
 * and `tammad`. Shell types mirror the Rust serde shapes exactly; daemon types are
 * the UI-side projection the D1-1 client will deliver (served by the demo
 * transport until then).
 */

// ---------------------------------------------------------------------------
// Shell (native host) types — mirror src-tauri/src/{ipc,lifecycle,deep_link}.rs
// ---------------------------------------------------------------------------

export type LifecycleState =
  | "starting"
  | "connecting"
  | "ready"
  | "background"
  | "closing"
  | "detached"
  | "daemon_draining"
  | "daemon_stopping"
  | "failed";

export type CloseBehavior = "hide" | "destroy";

export type MenuAction =
  | "open"
  | "new_workflow"
  | "inbox"
  | "command_palette"
  | "settings"
  | "open_in_terminal"
  | "stop_daemon"
  | "quit_ui";

export interface NewWorkflowPrefill {
  repo?: string;
  issue?: string;
  workflow?: string;
  prompt?: string;
  provider?: string;
  autonomy?: number;
  source?: string;
}

export type DeepLinkRoute =
  | { route: "new"; prefill: NewWorkflowPrefill }
  | { route: "workflow"; workflowId: string; view: "thread" | "pr" }
  | { route: "inbox"; decisionId?: string }
  | { route: "decision"; decisionId: string }
  | { route: "pair"; sessionId: string }
  | { route: "settings" };

export interface ShellInfo {
  appVersion: string;
  platform: string;
  eventChannel: string;
  closeBehavior: CloseBehavior;
  lifecycle: LifecycleState;
}

export interface DaemonStatus {
  connected: boolean;
  endpoint: string;
  endpointPresent: boolean;
  reason: string | null;
  lifecycle: LifecycleState;
}

export type ExternalTarget = { kind: "url"; url: string } | { kind: "simulator" };

export interface CommandError {
  code: string;
  message: string;
}

// ---------------------------------------------------------------------------
// Daemon projection types
// ---------------------------------------------------------------------------

export type ProjectStatus = "running" | "waiting_decision" | "idle";

export interface PrPill {
  number: number;
  state: "draft" | "open" | "merged" | "closed";
  checks: "passing" | "failing" | "pending";
  url: string;
}

export interface Project {
  id: string;
  name: string;
  /** Project-less scratch workspace (promotable later, D5-2). */
  scratch: boolean;
  branch: string | null;
  pr: PrPill | null;
  status: ProjectStatus;
  currentTask: string;
  activeSubThreads: number;
  pendingDecisions: number;
  /** Manually flagged by the user; never auto-hidden. */
  completed: boolean;
}

export interface MessageItem {
  kind: "message";
  id: string;
  role: "user" | "orc" | "system";
  author: string;
  text: string;
  at: number;
  streaming: boolean;
}

export interface DividerItem {
  kind: "divider";
  id: string;
  taskId: string;
  label: string;
  at: number;
}

/** A direct user↔sub-thread exchange, silently mirrored into `orc`'s context. */
export interface InterventionItem {
  kind: "intervention";
  id: string;
  subThreadId: string;
  agent: string;
  userText: string;
  agentReply: string;
  at: number;
  /** True unless the user explicitly mentioned `@orc` (or it escalated). */
  silent: boolean;
  orcTokens: number;
}

export interface DecisionItem {
  kind: "decision";
  id: string;
  decisionId: string;
  title: string;
  severity: "normal" | "always_escalate";
  at: number;
}

export type OrcItem = MessageItem | DividerItem | InterventionItem | DecisionItem;

export type SubThreadStatus = "running" | "waiting" | "error" | "done";

export interface SubThreadLine {
  id: string;
  who: "agent" | "user" | "tool";
  text: string;
  at: number;
}

export interface SubThreadMeta {
  id: string;
  projectId: string;
  agent: string;
  title: string;
  status: SubThreadStatus;
}

export interface SubThread extends SubThreadMeta {
  lines: SubThreadLine[];
}

export interface QuotaState {
  provider: string;
  account: string;
  /** null = unknown while probing; never a fake number. */
  sessionPct: number | null;
  weeklyPct: number | null;
  level: "ok" | "warn" | "critical" | "unknown";
}

export interface LawhDecision {
  id: string;
  projectId: string;
  title: string;
  summary: string;
  url: string;
  status: "pending" | "decided";
  at: number;
}

export interface PreviewState {
  url: string;
  port: number;
  status: "starting" | "ready" | "stopped";
}

export interface SimulatorState {
  name: string;
  platform: "ios" | "android";
  status: "booting" | "booted" | "shutdown";
}

export interface DaemonSnapshot {
  projects: Project[];
  activeProjectId: string | null;
  threads: Record<string, OrcItem[]>;
  subThreads: SubThread[];
  quota: QuotaState;
  autonomy: number;
  decisions: LawhDecision[];
  preview: PreviewState | null;
  simulator: SimulatorState | null;
}

/** Command receipts are honest: the UI only reflects committed state from events. */
export interface Receipt {
  commandId: string;
  state: "committed" | "denied" | "unknown";
  reason?: string;
}

// ---------------------------------------------------------------------------
// The single multiplexed event union (daemon + `shell.*` host events)
// ---------------------------------------------------------------------------

export type DaemonEvent =
  | { kind: "snapshot"; snapshot: DaemonSnapshot }
  | { kind: "project.upsert"; project: Project }
  | { kind: "orc.item"; projectId: string; item: OrcItem }
  | { kind: "orc.delta"; projectId: string; itemId: string; text: string; done: boolean }
  | { kind: "subthread.upsert"; subThread: SubThreadMeta }
  | { kind: "subthread.line"; subThreadId: string; line: SubThreadLine }
  | { kind: "steer.mirrored"; projectId: string; card: InterventionItem }
  | { kind: "quota"; quota: QuotaState }
  | { kind: "autonomy"; value: number }
  | { kind: "lawh.decision"; decision: LawhDecision }
  | { kind: "preview.started"; preview: PreviewState }
  | { kind: "simulator.booted"; simulator: SimulatorState }
  | { kind: "shell.lifecycle"; state: LifecycleState }
  | { kind: "shell.deep_link"; route: DeepLinkRoute; requiresConfirmation: boolean }
  | { kind: "shell.deep_link_rejected"; code: string; message: string }
  | { kind: "shell.menu"; action: MenuAction };

export type DaemonEventKind = DaemonEvent["kind"];

// ---------------------------------------------------------------------------
// Typed command map
// ---------------------------------------------------------------------------

type NoArgs = Record<string, never>;

export interface CommandMap {
  // Native host commands (src-tauri/src/ipc.rs)
  shell_info: { args: NoArgs; result: ShellInfo };
  daemon_status: { args: NoArgs; result: DaemonStatus };
  validate_deep_link: { args: { url: string }; result: DaemonEvent };
  quit_ui: { args: NoArgs; result: null };
  stop_daemon: { args: { confirmed: boolean }; result: null };
  open_externally: { args: { target: ExternalTarget }; result: null };
  set_close_behavior: { args: { behavior: CloseBehavior }; result: CloseBehavior };
  // tammad commands (D1-1 client; served by the demo daemon until then)
  orc_send: { args: { projectId: string; text: string }; result: Receipt };
  subthread_steer: { args: { subThreadId: string; text: string }; result: Receipt };
  set_autonomy: { args: { value: number }; result: Receipt };
  set_project_completed: { args: { projectId: string; completed: boolean }; result: Receipt };
}

export type CommandName = keyof CommandMap;
export type CommandArgs<K extends CommandName> = CommandMap[K]["args"];
export type CommandResult<K extends CommandName> = CommandMap[K]["result"];

export const SHELL_COMMANDS = [
  "shell_info",
  "daemon_status",
  "validate_deep_link",
  "quit_ui",
  "stop_daemon",
  "open_externally",
  "set_close_behavior",
] as const satisfies readonly CommandName[];

export type ShellCommand = (typeof SHELL_COMMANDS)[number];

export function isShellCommand(name: CommandName): name is ShellCommand {
  return (SHELL_COMMANDS as readonly string[]).includes(name);
}

export const AUTONOMY_MIN = 70;
export const AUTONOMY_MAX = 100;
