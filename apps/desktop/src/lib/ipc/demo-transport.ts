/**
 * In-process demo daemon used when `tammad` is not reachable (plain `pnpm dev`,
 * tests, or the native shell before the D1-1 client lands). It performs a real
 * `daemon.hello` negotiation via `@tamma/document-contracts`, then emits events
 * through the same single-sink contract as the real transport. The UI always
 * labels this source as demo data.
 */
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
import { proposeConfig } from "../config/assist";
import { validateConfig } from "../config/studio";
import { demoSnapshot } from "./demo-data";
import { DemoOps } from "./demo-ops";
import type { ConnectionInfo, EventSink, Transport, Unsubscribe } from "./transport";
import { TransportError } from "./transport";
import {
  AUTONOMY_MAX,
  AUTONOMY_MIN,
  type CommandArgs,
  type CommandName,
  type CommandResult,
  type DaemonEvent,
  type DaemonSnapshot,
  type Receipt,
} from "./types";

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
  private readonly opts: Required<DemoOptions>;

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
    return { source: "demo", native: false, handshake, daemonStatus: null, note: "Demo data — tammad is not connected" };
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
      case "orc_send":
        return this.orcSend(args as CommandArgs<"orc_send">);
      case "subthread_steer":
        return this.steer(args as CommandArgs<"subthread_steer">);
      case "set_autonomy":
        return this.setAutonomy(args as CommandArgs<"set_autonomy">);
      case "set_project_completed":
        return this.setCompleted(args as CommandArgs<"set_project_completed">);
      case "lawh_vote":
        return this.lawhVote(args as CommandArgs<"lawh_vote">);
      case "lawh_lock":
        return this.lawhLock(args as CommandArgs<"lawh_lock">);
      case "config_apply":
        return this.configApply(args as CommandArgs<"config_apply">);
      case "config_ask_orc":
        return this.configAsk(args as CommandArgs<"config_ask_orc">);
      case "task_focus":
        return this.taskFocus(args as CommandArgs<"task_focus">);
      case "daemon_call":
        return this.ops.handle((args as CommandArgs<"daemon_call">).op);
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

  private orcSend({ projectId, text }: CommandArgs<"orc_send">): Receipt {
    const trimmed = text.trim();
    if (!trimmed) return this.receipt("denied", "empty message");
    if (!this.state.projects.some((p) => p.id === projectId)) return this.receipt("denied", "unknown project");
    const now = this.opts.now();
    this.emit({
      kind: "orc.item",
      projectId,
      item: { kind: "message", id: this.id("u"), role: "user", author: "you", text: trimmed, at: now, streaming: false },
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

  private steer({ subThreadId, text }: CommandArgs<"subthread_steer">): Receipt {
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
      // Silent mirror: absorbed into orc's context with zero orc turns/tokens
      // unless the user explicitly addressed @orc.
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

  private setAutonomy({ value, surface }: CommandArgs<"set_autonomy">): Receipt {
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

  private lawhVote({ decisionId, optionId }: CommandArgs<"lawh_vote">): Receipt {
    const d = this.state.decisions.find((x) => x.id === decisionId);
    if (!d) return this.receipt("denied", "unknown decision");
    if (d.lockedOption) return this.receipt("denied", "decision is locked");
    const opt = d.options.find((o) => o.id === optionId);
    if (!opt) return this.receipt("denied", "unknown option");
    if (d.myVote !== optionId) {
      const prev = d.options.find((o) => o.id === d.myVote);
      if (prev) prev.votes = Math.max(0, prev.votes - 1);
      opt.votes += 1;
      d.myVote = optionId;
    }
    this.emit({ kind: "lawh.decision", decision: structuredClone(d) });
    return this.receipt();
  }

  private lawhLock({ decisionId, optionId }: CommandArgs<"lawh_lock">): Receipt {
    const d = this.state.decisions.find((x) => x.id === decisionId);
    if (!d) return this.receipt("denied", "unknown decision");
    if (d.lockedOption) return this.receipt("denied", "decision is already locked");
    if (!d.options.some((o) => o.id === optionId)) return this.receipt("denied", "unknown option");
    d.lockedOption = optionId;
    d.status = "decided";
    this.emit({ kind: "lawh.decision", decision: structuredClone(d) });
    const project = this.state.projects.find((p) => p.id === d.projectId);
    if (project && project.pendingDecisions > 0) {
      project.pendingDecisions -= 1;
      this.emit({ kind: "project.upsert", project: { ...project } });
    }
    return this.receipt();
  }

  private configApply({ config }: CommandArgs<"config_apply">): Receipt {
    const issues = validateConfig(config);
    if (issues.length > 0) return this.receipt("denied", issues[0]?.message ?? "invalid config");
    this.state.config = structuredClone(config);
    this.emit({ kind: "config", config: structuredClone(config) });
    for (const p of this.state.proposals) {
      if (p.status === "pending" && JSON.stringify(p.config) === JSON.stringify(config)) {
        p.status = "applied";
        this.emit({ kind: "config.proposal", proposal: structuredClone(p) });
      }
    }
    if (config.autonomy !== this.state.autonomy) {
      this.state.autonomy = config.autonomy;
      this.emit({ kind: "autonomy", value: config.autonomy });
    }
    return this.receipt();
  }

  private configAsk({ prompt }: CommandArgs<"config_ask_orc">): Receipt {
    const trimmed = prompt.trim();
    if (!trimmed) return this.receipt("denied", "empty request");
    const result = proposeConfig(this.state.config, trimmed);
    const proposal = {
      id: this.id("cfgp"),
      prompt: trimmed,
      summary:
        result.changes.length === 0
          ? "orc found nothing to change for that request."
          : `orc proposes ${result.changes.length} change${result.changes.length === 1 ? "" : "s"}.`,
      changes: result.changes,
      config: result.config,
      notUnderstood: result.notUnderstood,
      status: "pending" as const,
      at: this.opts.now(),
    };
    this.state.proposals.push(proposal);
    this.later(this.opts.replyDelayMs, () => this.emit({ kind: "config.proposal", proposal: structuredClone(proposal) }));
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
