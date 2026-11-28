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
import { demoSnapshot } from "./demo-data";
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

  constructor(options: DemoOptions = {}) {
    this.opts = { autoplay: false, replyDelayMs: 250, now: Date.now, ...options };
    this.state = demoSnapshot(this.opts.now());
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

  private setAutonomy({ value }: CommandArgs<"set_autonomy">): Receipt {
    if (!Number.isInteger(value) || value < AUTONOMY_MIN || value > AUTONOMY_MAX) {
      return this.receipt("denied", `autonomy must be an integer within ${AUTONOMY_MIN}-${AUTONOMY_MAX}`);
    }
    this.state.autonomy = value;
    this.emit({ kind: "autonomy", value });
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
      const q = this.state.quota;
      if (q.sessionPct !== null && q.sessionPct < 95) {
        q.sessionPct += 1;
        this.emit({ kind: "quota", quota: { ...q, level: q.sessionPct >= 90 ? "warn" : "ok" } });
      }
    }, 4000);
  }

  private stopAutoplay(): void {
    if (this.autoplayTimer !== null) clearInterval(this.autoplayTimer);
    this.autoplayTimer = null;
  }
}
