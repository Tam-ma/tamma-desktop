/** In-memory transport for component and IPC contract tests. */
import {
  CONTRACTS_PACKAGE_NAME,
  CONTRACTS_VERSION,
  IPC_PROTOCOL_NAME,
  IPC_PROTOCOL_VERSION,
  MAX_IPC_FRAME_BYTES,
  defaultServerProfile,
  negotiate,
  type ClientHello,
  type ServerHello,
} from "@tamma/document-contracts";
import { demoSnapshot } from "./demo-data";
import { DemoOps } from "./demo-ops";
import type { ConnectionInfo, EventSink, Transport, Unsubscribe } from "../../lib/ipc/transport";
import { TransportError } from "../../lib/ipc/transport";
import {
  AUTONOMY_MAX,
  AUTONOMY_MIN,
  type CommandArgs,
  type CommandName,
  type CommandResult,
  type DaemonEvent,
  type DaemonSnapshot,
  type Receipt,
} from "../../lib/ipc/types";

export const DESKTOP_CLIENT_VERSION = "0.1.0";

export const DESKTOP_CAPABILITIES = {
  required: ["event.subscribe"],
  optional: ["orc.send", "subthread.steer", "policy.autonomy", "project.flags"],
} as const;

export function buildClientHello(instanceId: string): ClientHello {
  return {
    method: "daemon.hello",
    protocol: { name: IPC_PROTOCOL_NAME, major: IPC_PROTOCOL_VERSION.major, minor: IPC_PROTOCOL_VERSION.minor },
    contracts: { name: CONTRACTS_PACKAGE_NAME, major: CONTRACTS_VERSION.major, minor: CONTRACTS_VERSION.minor },
    client: { kind: "desktop", version: DESKTOP_CLIENT_VERSION, instanceId },
    encodings: ["json"],
    maxFrameBytes: MAX_IPC_FRAME_BYTES,
    requiredCapabilities: [...DESKTOP_CAPABILITIES.required],
    optionalCapabilities: [...DESKTOP_CAPABILITIES.optional],
  };
}

export interface DemoOptions {
  /** Emit a scripted background stream so the UI feels live. Off in tests. */
  autoplay?: boolean;
  /** Base delay for scripted replies (ms). */
  replyDelayMs?: number;
  now?: () => number;
  /** Optional host-supplied experimental flags (e.g. `["arabic"]`). */
  experimental?: string[];
  /** Optional host OS platform override (e.g. `"macos"`, `"windows"`, `"linux"`). */
  platform?: string;
}

type Timer = ReturnType<typeof setTimeout>;

const AUTOPLAY_SCRIPT: ReadonlyArray<{ subThreadId: string; text: string }> = [
  { subThreadId: "st-astra", text: "Navigation guard: only tauri://localhost (and :1420 in dev) may load." },
  { subThreadId: "st-claude", text: "Dock: 2-up split + maximize wired; collapse shows the live strip." },
  { subThreadId: "st-astra", text: "cargo clippy -D warnings — clean." },
  { subThreadId: "st-claude", text: "Right pane: Auto-open persists across restarts." },
];

export class DemoTransport implements Transport {
  readonly name = "demo";
  private sink: EventSink | null = null;
  private state: DaemonSnapshot;
  private timers = new Set<Timer>();
  private autoplayTimer: ReturnType<typeof setInterval> | null = null;
  private seq = 0;
  private readonly opts: { autoplay: boolean; replyDelayMs: number; now: () => number; experimental?: string[]; platform?: string };

  private readonly ops: DemoOps;

  constructor(options: DemoOptions = {}) {
    this.opts = { autoplay: false, replyDelayMs: 250, now: Date.now, ...options };
    this.state = demoSnapshot(this.opts.now());
    this.ops = new DemoOps(() => this.state, this.opts.now);
  }

  async connect(): Promise<ConnectionInfo> {
    const hello = buildClientHello(crypto.randomUUID());
    const handshake: ServerHello = negotiate(
      hello,
      defaultServerProfile({
        capabilities: ["event.subscribe", ...DESKTOP_CAPABILITIES.optional],
        daemon: { version: "0.0.0-demo", instanceId: "tammad-demo" },
      }),
    );
    if (handshake.outcome !== "accepted") {
      throw new TransportError(handshake.error.code, handshake.error.message);
    }
    return {
      source: "tammad",
      native: false,
      handshake,
      daemonStatus: null,
      note: "Test daemon",
      ...(this.opts.experimental !== undefined ? { experimental: this.opts.experimental } : {}),
      ...(this.opts.platform !== undefined ? { platform: this.opts.platform } : {}),
    };
  }

  async subscribe(sink: EventSink): Promise<Unsubscribe> {
    if (this.sink) throw new Error("DemoTransport supports a single app-level subscription");
    this.sink = sink;
    sink({ kind: "snapshot", snapshot: structuredClone(this.state) });
    if (this.opts.autoplay) this.startAutoplay();
    return () => {
      this.sink = null;
      this.stopAutoplay();
    };
  }

  async request<K extends CommandName>(command: K, args: CommandArgs<K>): Promise<CommandResult<K>> {
    // Each branch narrows `args` through the typed command map.
    const result = this.handle(command, args as never);
    return result as CommandResult<K>;
  }

  close(): void {
    this.stopAutoplay();
    for (const t of this.timers) clearTimeout(t);
    this.timers.clear();
    this.sink = null;
  }

  // -------------------------------------------------------------------------

  private handle(command: CommandName, args: never): unknown {
    switch (command) {
      case "gh_cli_status":
        return { available: false, loggedIn: false, login: null, host: "github.com" };
      case "detect_system_tools": {
        const req = (args as CommandArgs<"detect_system_tools"> | undefined)?.tools;
        const ids = req && req.length > 0 ? req : ["git", "node", "npm", "gh"];
        return ids.map((id) => ({
          id,
          binaryName: id === "python" ? "python3" : id,
          installed: true,
          binaryPath: `/usr/bin/${id === "python" ? "python3" : id}`,
          checkedAtMs: Date.now(),
        }));
      }
      case "cli_install_status":
        return {
          platform: "macos",
          bundledAvailable: false,
          bundledPath: null,
          installed: false,
          installedPath: null,
          onPath: false,
          pathHint: 'export PATH="$HOME/.local/bin:$PATH"',
          targetOptions: [
            { id: "local_bin", label: "~/.local/bin/tamma", description: "User directory (no administrator prompt needed)" },
            { id: "usr_local_bin", label: "/usr/local/bin/tamma", description: "Standard system directory (may prompt for your password)" },
          ],
        };
      case "set_project_completed":
        return this.setCompleted(args as CommandArgs<"set_project_completed">);
      case "task_focus":
        return this.taskFocus(args as CommandArgs<"task_focus">);
      case "daemon_call":
        {
          const {op} = args as CommandArgs<"daemon_call">;
          if (op.op === "governance_dial_set") {
            const receipt = this.setAutonomy(op);
            if (receipt.state !== "committed") throw new Error(receipt.reason);
            return {value:this.state.autonomy, policy_generation:this.seq};
          }
          if (op.op === "orc_chat") return this.orcSend({ projectId: op.project_id, text: op.text, commandId: op.command_id });
          if (op.op === "orc_queue_enqueue") {
            this.orcSend({ projectId: op.project_id, text: op.text, commandId: op.command_id });
            return { project_id: op.project_id, queue_id: this.id("queue"), state: "waiting" };
          }
          if (op.op === "orc_queue_list") return { project_id: op.project_id, items: this.chatQueue, ...this.chatPause };
          if (op.op === "thread_send") return { message_id: this.id("msg"), outcome: "queued" };
          if (op.op === "orc_steer_mirror") return this.steer({ subThreadId: op.sub_thread_id, text: op.text });
          return this.ops.handle(op);
        }
      default:
        throw new TransportError(
          "DEMO.NATIVE_UNAVAILABLE",
          `'${command}' needs the native TammaDesktop shell; this is a browser/demo session`,
        );
    }
  }

  private id(prefix: string): string {
    this.seq += 1;
    return `${prefix}-${this.seq}`;
  }

  private receipt(state: Receipt["state"] = "committed", reason?: string): Receipt {
    return reason === undefined ? { commandId: this.id("cmd"), state } : { commandId: this.id("cmd"), state, reason };
  }

  /** What the next `daemon.health.check` reports (screenshot harness scenes; #590). */
  setHealthFindings(findings: { code: string; detail: string; healable: boolean }[]): void {
    this.ops.healthFindings = findings;
  }

  /** What the next `workflow.status_answer` answers (fields over the demo default). */
  setStatusAnswer(answer: Record<string, unknown> | null): void {
    this.ops.statusAnswer = answer;
  }

  /** The demo coding run waits on the person over a change to its frozen tests. */
  waitOnRedEdit(): void {
    this.ops.devruns.waitOnRedEdit();
  }

  /** What `orc.queue.list` answers (the demo reads every message at once, so it is empty). */
  chatQueue: Record<string, unknown>[] = [];
  /** Why the queue is paused (`paused`, `resumes_itself`), when it is. */
  chatPause: Record<string, unknown> = {};

  /** Delivers one engine event as if tammad sent it (screenshot harness scenes). */
  inject(event: DaemonEvent): void {
    this.emit(event);
  }

  private emit(event: DaemonEvent): void {
    this.sink?.(event);
  }

  private later(ms: number, fn: () => void): void {
    const t = setTimeout(() => {
      this.timers.delete(t);
      fn();
    }, ms);
    this.timers.add(t);
  }

  private orcSend({ projectId, text, commandId }: { projectId: string; text: string; commandId?: string | undefined }): Receipt {
    const trimmed = text.trim();
    if (!trimmed) return this.receipt("denied", "empty message");
    if (!this.state.projects.some((p) => p.id === projectId)) return this.receipt("denied", "unknown project");
    const now = this.opts.now();
    this.emit({
      kind: "orc.item",
      projectId,
      item: { kind: "message", id: commandId ?? this.id("u"), role: "user", author: "you", text: trimmed, at: now, streaming: false },
    });
    const replyId = this.id("orc");
    this.later(this.opts.replyDelayMs, () => {
      this.emit({
        kind: "orc.item",
        projectId,
        item: { kind: "message", id: replyId, role: "orc", author: "orc", text: "", at: this.opts.now(), streaming: true },
      });
      const words = `Acknowledged. I'll fold that into the current plan and report back here.`.split(" ");
      words.forEach((w, i) => {
        this.later(this.opts.replyDelayMs + i * 40, () =>
          this.emit({
            kind: "orc.delta",
            projectId,
            itemId: replyId,
            text: (i === 0 ? "" : " ") + w,
            done: i === words.length - 1,
          }),
        );
      });
    });
    return this.receipt();
  }

  private steer({ subThreadId, text }: { subThreadId: string; text: string }): Receipt {
    const sub = this.state.subThreads.find((s) => s.id === subThreadId);
    const trimmed = text.trim();
    if (!sub) return this.receipt("denied", "unknown sub-thread");
    if (!trimmed) return this.receipt("denied", "empty message");
    const now = this.opts.now();
    this.emit({ kind: "subthread.line", subThreadId, line: { id: this.id("sl"), who: "user", text: trimmed, at: now } });
    const reply = `On it — adjusting per your note.`;
    const mentionsOrc = /(^|\s)@orc\b/i.test(trimmed);
    this.later(this.opts.replyDelayMs, () => {
      this.emit({ kind: "subthread.line", subThreadId, line: { id: this.id("sl"), who: "agent", text: reply, at: this.opts.now() } });
      // Mirror without an orc turn (unless @orc is named). Not free: the sub-agent spends tokens.
      this.emit({
        kind: "steer.mirrored",
        projectId: sub.projectId,
        card: {
          kind: "intervention",
          id: this.id("iv"),
          subThreadId,
          agent: sub.agent,
          userText: trimmed,
          agentReply: reply,
          at: this.opts.now(),
          silent: !mentionsOrc,
          orcTokens: mentionsOrc ? 412 : 0,
        },
      });
    });
    return this.receipt();
  }

  private setAutonomy({ value, surface }: {value:number; surface?: string}): Receipt {
    if (!Number.isInteger(value) || value < AUTONOMY_MIN || value > AUTONOMY_MAX) {
      return this.receipt("denied", `autonomy must be an integer within ${AUTONOMY_MIN}-${AUTONOMY_MAX}`);
    }
    const old = this.state.autonomy;
    this.state.autonomy = value;
    // Same audited family as tammad's `POLICY.AUTONOMY.CHANGED` (surface-tagged).
    const change = { id: this.id("pol"), at: this.opts.now(), old, new: value, surface: surface ?? "desktop", actor: "you" };
    (this.state.policyHistory ??= []).push(change);
    this.emit({ kind: "policy.changed", change });
    return this.receipt();
  }

  private setCompleted({ projectId, completed }: CommandArgs<"set_project_completed">): Receipt {
    const project = this.state.projects.find((p) => p.id === projectId);
    if (!project) return this.receipt("denied", "unknown project");
    if (project.scratch) return this.receipt("denied", "scratch cannot be flagged completed");
    project.completed = completed;
    this.emit({ kind: "project.upsert", project: { ...project } });
    return this.receipt();
  }

  private taskFocus({ taskId, projectId }: CommandArgs<"task_focus">): Receipt {
    const task = this.state.tasks.find((t) => t.id === taskId);
    const project = this.state.projects.find((p) => p.id === projectId);
    if (!task) return this.receipt("denied", "unknown task");
    if (!project) return this.receipt("denied", "unknown project");
    const now = this.opts.now();
    this.emit({ kind: "orc.item", projectId, item: { kind: "divider", id: this.id("div"), taskId, label: `Task · ${taskId} ${task.title}`, at: now } });
    project.currentTask = `${taskId} · ${task.title}`;
    project.status = "running";
    this.emit({ kind: "project.upsert", project: { ...project } });
    const replyId = this.id("orc");
    this.later(this.opts.replyDelayMs, () =>
      this.emit({
        kind: "orc.item",
        projectId,
        item: { kind: "message", id: replyId, role: "orc", author: "orc", text: `Focusing on ${taskId}: ${task.title}. Pulling the issue context and planning sub-threads now.`, at: this.opts.now(), streaming: false },
      }),
    );
    if (task.status === "todo" || task.status === "backlog") {
      task.status = "in_progress";
      this.emit({ kind: "task.upsert", task: { ...task } });
    }
    return this.receipt();
  }

  /** Quota climbs on the active account; at the failover threshold the demo
   * daemon fails over, then switches back once the window "recovers". */
  private quotaTick(): void {
    const active = this.state.accounts.find((a) => a.status === "active");
    if (!active || active.live.pct === null) return;
    const primary = this.state.accounts[0];
    const backup = this.state.accounts.find((a) => a.id !== active.id && a.status === "standby");
    if (active === primary && active.live.pct >= this.state.config.switching.failoverAtPct && backup) {
      active.status = "exhausted";
      backup.status = "active";
      this.emit({ kind: "account.upsert", account: structuredClone(active) });
      this.emit({ kind: "account.upsert", account: structuredClone(backup) });
      this.emit({ kind: "failover", entry: { id: this.id("fo"), at: this.opts.now(), from: active.id, to: backup.id, reason: "exhausted", task: "D5-1 layout" } });
      this.recoverIn = 3;
      return;
    }
    if (this.recoverIn !== null && primary) {
      this.recoverIn -= 1;
      if (this.recoverIn <= 0 && this.state.config.switching.autoReturnOnRecovery) {
        this.recoverIn = null;
        active.status = "standby";
        primary.status = "active";
        primary.live = { ...primary.live, pct: 4 };
        this.emit({ kind: "account.upsert", account: structuredClone(active) });
        this.emit({ kind: "account.upsert", account: structuredClone(primary) });
        this.emit({ kind: "failover", entry: { id: this.id("fo"), at: this.opts.now(), from: active.id, to: primary.id, reason: "recovered", task: "D5-1 layout" } });
        return;
      }
    }
    if (active.live.pct < 99) {
      active.live = { ...active.live, pct: active.live.pct + 1, observedAt: this.opts.now() };
      this.emit({ kind: "account.upsert", account: structuredClone(active) });
    }
  }

  private recoverIn: number | null = null;

  private startAutoplay(): void {
    let i = 0;
    this.autoplayTimer = setInterval(() => {
      const step = AUTOPLAY_SCRIPT[i % AUTOPLAY_SCRIPT.length];
      i += 1;
      if (!step) return;
      this.emit({
        kind: "subthread.line",
        subThreadId: step.subThreadId,
        line: { id: this.id("auto"), who: "agent", text: step.text, at: this.opts.now() },
      });
      this.quotaTick();
    }, 4000);
  }

  private stopAutoplay(): void {
    if (this.autoplayTimer !== null) clearInterval(this.autoplayTimer);
    this.autoplayTimer = null;
  }
}
