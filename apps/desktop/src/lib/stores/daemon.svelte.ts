/**
 * Singleton, app-level multiplexed IPC store (Svelte 5 runes).
 *
 * Anti-leak rule #1: this store owns the ONLY event subscription. Components
 * read reactive projections and call typed commands; they never `listen()`.
 * Incoming events are coalesced by an {@link EventBatcher} (16 ms, widening to
 * 33 ms during bursts) and applied in one pass, so a burst of N events costs
 * one reactive update.
 */
import type { ConnectionInfo, Transport, Unsubscribe } from "../ipc/transport";
import { toTransportError } from "../ipc/transport";
import type { CommandArgs, CommandName, CommandResult, DaemonEvent, Receipt, SubThread } from "../ipc/types";
import { EventBatcher, type BatcherOptions } from "./batcher";
import { applyBatch, initialDaemonState, type DaemonState, type Effect } from "./reducer";

export type ConnectionPhase = "idle" | "connecting" | "connected" | "error";

export interface ConnectionState {
  phase: ConnectionPhase;
  source: ConnectionInfo["source"] | null;
  native: boolean;
  note: string;
  daemonVersion: string | null;
  capabilities: string[];
  error: string | null;
}

export type EffectListener = (effect: Effect) => void;

export class DaemonStore {
  state = $state<DaemonState>(initialDaemonState());
  connection = $state<ConnectionState>({
    phase: "idle",
    source: null,
    native: false,
    note: "",
    daemonVersion: null,
    capabilities: [],
    error: null,
  });

  activeProject = $derived(this.state.projects.find((p) => p.id === this.state.activeProjectId) ?? null);
  activeThread = $derived(this.state.activeProjectId ? (this.state.threads[this.state.activeProjectId] ?? []) : []);
  projectSubThreads = $derived(this.state.subThreads.filter((s) => s.projectId === this.state.activeProjectId));
  activeSubThreads = $derived(this.projectSubThreads.filter((s) => s.status !== "done"));
  doneSubThreads = $derived(this.projectSubThreads.filter((s) => s.status === "done"));
  activeProjects = $derived(this.state.projects.filter((p) => !p.scratch && !p.completed));
  completedProjects = $derived(this.state.projects.filter((p) => !p.scratch && p.completed));
  scratch = $derived(this.state.projects.find((p) => p.scratch) ?? null);
  pendingDecisions = $derived(this.state.decisions.filter((d) => d.status === "pending"));

  private transport: Transport | null = null;
  private unsubscribe: Unsubscribe | null = null;
  private starting: Promise<void> | null = null;
  private batcher: EventBatcher<DaemonEvent>;
  private listeners = new Set<EffectListener>();
  /** Number of live transport subscriptions; must never exceed 1. */
  subscriptionCount = 0;

  constructor(batcherOptions: BatcherOptions = {}) {
    this.batcher = new EventBatcher<DaemonEvent>((batch) => this.flush(batch), batcherOptions);
  }

  get batchStats() {
    return this.batcher.stats;
  }

  /** Idempotent: repeated calls share one connection and one subscription. */
  start(transport: Transport): Promise<void> {
    if (this.starting) return this.starting;
    this.transport = transport;
    this.connection.phase = "connecting";
    this.starting = (async () => {
      try {
        const info = await transport.connect();
        this.connection.source = info.source;
        this.connection.native = info.native;
        this.connection.note = info.note;
        // Lifecycle events emitted during connect precede our subscription.
        if (info.daemonStatus) this.state.lifecycle = info.daemonStatus.lifecycle;
        if (info.handshake.outcome === "accepted") {
          this.connection.daemonVersion = info.handshake.daemon.version;
          this.connection.capabilities = info.handshake.capabilities;
        }
        this.unsubscribe = await transport.subscribe((e) => this.batcher.push(e));
        this.subscriptionCount += 1;
        this.connection.phase = "connected";
      } catch (e) {
        this.connection.phase = "error";
        this.connection.error = toTransportError(e).message;
      }
    })();
    return this.starting;
  }

  stop(): void {
    this.batcher.drain();
    if (this.unsubscribe) {
      this.unsubscribe();
      this.subscriptionCount -= 1;
    }
    this.unsubscribe = null;
    this.transport?.close();
    this.transport = null;
    this.starting = null;
    this.connection.phase = "idle";
  }

  /** Apply everything queued immediately (tests, teardown). */
  flushNow(): void {
    this.batcher.drain();
  }

  onEffect(listener: EffectListener): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  private flush(batch: DaemonEvent[]): void {
    const effects = applyBatch(this.state, batch);
    for (const effect of effects) for (const l of this.listeners) l(effect);
  }

  // ---------------------------------------------------------------- commands

  async request<K extends CommandName>(command: K, args: CommandArgs<K>): Promise<CommandResult<K>> {
    if (!this.transport) throw new Error("daemon store is not started");
    return this.transport.request(command, args);
  }

  selectProject(projectId: string): void {
    if (this.state.projects.some((p) => p.id === projectId)) this.state.activeProjectId = projectId;
  }

  /** Not optimistic: the message appears when the daemon's event arrives. */
  sendOrc(text: string): Promise<Receipt> {
    const projectId = this.state.activeProjectId;
    if (!projectId) return Promise.resolve({ commandId: "local", state: "denied", reason: "no project selected" });
    return this.request("orc_send", { projectId, text });
  }

  steerSubThread(subThreadId: string, text: string): Promise<Receipt> {
    return this.request("subthread_steer", { subThreadId, text });
  }

  setAutonomy(value: number): Promise<Receipt> {
    return this.request("set_autonomy", { value });
  }

  setProjectCompleted(projectId: string, completed: boolean): Promise<Receipt> {
    return this.request("set_project_completed", { projectId, completed });
  }

  subThread(id: string | null): SubThread | null {
    return id ? (this.state.subThreads.find((s) => s.id === id) ?? null) : null;
  }
}

/** The app-wide singleton. */
export const daemon = new DaemonStore();
