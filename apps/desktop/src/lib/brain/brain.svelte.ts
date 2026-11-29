/**
 * Wave 14C Tamma AI state shared by the Preferences panel and the status-bar mode pill.
 * Only typed `brain_*` daemon ops are sent; none carries a credential (sign-in happens with
 * `tamma ai login --token-stdin`, inside tammad).
 */
import type { DaemonOp } from "../ipc/daemon-ops";
import { toTransportError } from "../ipc/transport";
import { daemon } from "../stores/daemon.svelte";
import { guidanceFor, normalizeBrainRun, normalizeBrainStatus, type BrainGuidance, type BrainRun, type BrainStatus } from "./tamma-ai";

export interface BrainFailure {
  code: string;
  message: string;
  guidance: BrainGuidance;
}

class TammaAiStore {
  status = $state<BrainStatus | null>(null);
  failure = $state<BrainFailure | null>(null);
  busy = $state(false);
  lastRun = $state<BrainRun | null>(null);

  private async call(op: DaemonOp): Promise<unknown> {
    return daemon.request("daemon_call", { op });
  }

  private fail(e: unknown): void {
    const t = toTransportError(e);
    this.failure = { code: t.code, message: t.message, guidance: guidanceFor(t.code) };
  }

  /** Runs one op with busy / failure bookkeeping, then refreshes status. */
  private async act(op: DaemonOp): Promise<unknown> {
    this.busy = true;
    this.failure = null;
    try {
      const out = await this.call(op);
      await this.refresh();
      return out;
    } catch (e) {
      this.fail(e);
      return null;
    } finally {
      this.busy = false;
    }
  }

  async refresh(): Promise<void> {
    try {
      this.status = normalizeBrainStatus(await this.call({ op: "brain_status" }));
    } catch (e) {
      // A daemon without `brain.*` simply hides the Tamma AI surfaces.
      this.status = null;
      const t = toTransportError(e);
      if (guidanceFor(t.code)) this.fail(e);
    }
  }

  async setEnabled(on: boolean): Promise<void> {
    await this.act({ op: "brain_configure", tamma_ai_enabled: on });
  }

  async setUrl(url: string): Promise<void> {
    await this.act({ op: "brain_configure", brain_url: url });
  }

  async register(): Promise<void> {
    await this.act({ op: "brain_device_register", label: "Tamma Desktop" });
  }

  async revoke(): Promise<void> {
    await this.act({ op: "brain_device_revoke" });
  }

  /** Starts a server-side playbook (never a workflow definition) and loads its status. */
  async startRun(workflowId: string, title: string): Promise<void> {
    const started = (await this.act({ op: "brain_run_start", workflow_id: workflowId, title })) as { run_id?: unknown } | null;
    const runId = typeof started?.run_id === "string" ? started.run_id : null;
    if (!runId) return;
    try {
      const run = normalizeBrainRun(await this.call({ op: "brain_run_status", run_id: runId }));
      this.lastRun = run;
      const code = run.errorCode;
      if (code && guidanceFor(code)) this.failure = { code, message: code, guidance: guidanceFor(code) };
    } catch (e) {
      this.fail(e);
    }
  }

  reset(): void {
    this.status = null;
    this.failure = null;
    this.busy = false;
    this.lastRun = null;
  }
}

export const tammaAi = new TammaAiStore();
