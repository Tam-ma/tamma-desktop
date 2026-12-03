/**
 * Wave 14C Tamma AI state shared by the Preferences panel and the status-bar mode pill.
 * Only typed `brain_*` daemon ops are sent; none carries a credential.
 *
 * Wave 16B sign-in: `signIn()` asks tammad to start the browser device flow, exposes the
 * user code + verification link, and polls `brain_login_status` until the sign-in finishes.
 * The device code, seat value and refresh value stay inside tammad.
 */
import { focusMainWindow } from "../shell/focus-window";
import { openExternal } from "../shell/open-external";
import { i18n } from "../i18n/i18n.svelte";
import type { DaemonOp } from "../ipc/daemon-ops";
import { toTransportError } from "../ipc/transport";
import { daemon } from "../stores/daemon.svelte";
import { rolesPrompt } from "../stores/rolesPrompt.svelte";
import { ui } from "../stores/ui.svelte";
import { guidanceFor, normalizeBrainLogin, normalizeBrainRun, normalizeBrainStatus, normalizeBrainWaits, type BrainEngine, type BrainGuidance, type BrainLogin, type BrainRun, type BrainStatus, type BrainWait } from "./tamma-ai";

/** Label sent with a sign-in started from the Desktop. */
const DESKTOP_LABEL = "Tamma Desktop";

export interface BrainFailure {
  code: string;
  message: string;
  guidance: BrainGuidance;
}

export interface StartRunOptions {
  summary?: string;
  labels?: string[];
  language?: string;
}

class TammaAiStore {
  status = $state<BrainStatus | null>(null);
  failure = $state<BrainFailure | null>(null);
  busy = $state(false);
  lastRun = $state<BrainRun | null>(null);
  /** The current (or last finished) browser sign-in. */
  login = $state<BrainLogin | null>(null);
  /** Questions and approvals paused runs wait on (read from tammad; never stored). */
  waits = $state<BrainWait[]>([]);
  /** Interval between pending-question checks (local IPC only; tests shorten it). */
  waitPollMs = 3000;
  /** Interval between sign-in status polls (tests shorten it). */
  pollMs = 1500;
  private timer: ReturnType<typeof setTimeout> | null = null;

  private async call(op: DaemonOp): Promise<unknown> {
    return daemon.request("daemon_call", { op });
  }

  private fail(e: unknown): void {
    // A run refused because some work has no ranked accounts asks who does it.
    if (rolesPrompt.handle(e)) return;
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
      const st = normalizeBrainStatus(await this.call({ op: "brain_status" }));
      this.status = st;
      // Re-attach to a sign-in started earlier (e.g. the panel was closed meanwhile).
      if (st.activeLogin?.status === "pending" && this.timer === null) {
        this.login = st.activeLogin;
        this.schedulePoll();
      }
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

  /** A paid seat's engine for new runs (tammad registers this computer for it if needed). */
  async setEngine(engine: BrainEngine): Promise<void> {
    await this.act({ op: "brain_configure", engine });
  }

  async register(acceptNotice = false): Promise<void> {
    if (acceptNotice && !(await this.act({ op: "brain_workflow_consent" }))) return;
    await this.act({ op: "brain_device_register", label: "Tamma Desktop" });
  }

  async revoke(): Promise<void> {
    await this.act({ op: "brain_device_revoke" });
  }

  /** Starts a server-side playbook (never a workflow definition) and loads its status. */
  async startRun(workflowId: string, title: string, opts: StartRunOptions = {}): Promise<BrainRun | null> {
    const summary = opts.summary?.trim();
    const labels = opts.labels?.map((l) => l.trim()).filter((l) => l.length > 0);
    const op: DaemonOp = {
      op: "brain_run_start",
      workflow_id: workflowId.trim(),
      title: title.trim(),
      ...(summary ? { summary } : {}),
      ...(labels && labels.length > 0 ? { labels } : {}),
    };
    const started = (await this.act(op)) as { run_id?: unknown } | null;
    const runId = typeof started?.run_id === "string" ? started.run_id : null;
    if (!runId) return null;
    return this.refreshRun(runId);
  }

  /** Reads confirmed run metadata (`brain_run_status`) from tammad. */
  async refreshRun(runId?: string): Promise<BrainRun | null> {
    const id = runId ?? this.lastRun?.runId;
    if (!id) return null;
    try {
      const run = normalizeBrainRun(await this.call({ op: "brain_run_status", run_id: id }));
      this.lastRun = run;
      const code = run.errorCode;
      if (code) this.failure = { code, message: code, guidance: guidanceFor(code) };
      return run;
    } catch (e) {
      this.fail(e);
      return null;
    }
  }

  /** Cancels a running remote workflow (`brain_run_cancel`) and refreshes its status. */
  async cancelRun(runId?: string): Promise<boolean> {
    const id = runId ?? this.lastRun?.runId;
    if (!id) return false;
    const out = (await this.act({ op: "brain_run_cancel", run_id: id })) as { cancelled?: unknown } | null;
    await this.refreshRun(id);
    return out?.cancelled === true;
  }

  /** Reads every open question or approval of paused runs (`brain_run_pending`). */
  async loadWaits(): Promise<BrainWait[]> {
    try {
      this.waits = normalizeBrainWaits(await this.call({ op: "brain_run_pending" }));
    } catch {
      this.waits = [];
    }
    return this.waits;
  }

  /**
   * Answers one wait. The answer text goes to tammad, which sends it to Tamma AI's respond and
   * nowhere else. Returns whether it was accepted.
   */
  async respond(wait: BrainWait, choice: string, answer?: string): Promise<boolean> {
    const text = answer?.trim();
    try {
      await this.call({
        op: "brain_run_respond",
        run_id: wait.runId,
        wait_id: wait.waitId,
        choice,
        ...(text ? { answer: text } : {}),
      });
      this.waits = this.waits.filter((w) => w.runId !== wait.runId || w.waitId !== wait.waitId);
      if (this.lastRun) void this.refreshRun(this.lastRun.runId);
      return true;
    } catch (e) {
      this.fail(e);
      return false;
    }
  }

  /** Keeps `waits` current while Tamma AI is on. Returns a stop function. */
  watchWaits(): () => void {
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const tick = async () => {
      if (stopped) return;
      if (this.status?.enabled) await this.loadWaits();
      else this.waits = [];
      if (!stopped) timer = setTimeout(() => void tick(), this.waitPollMs);
    };
    void tick();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }

  private stopPolling(): void {
    if (this.timer !== null) clearTimeout(this.timer);
    this.timer = null;
  }

  private schedulePoll(): void {
    this.stopPolling();
    this.timer = setTimeout(() => {
      this.timer = null;
      void this.pollLogin();
    }, this.pollMs);
  }

  /** One `brain_login_status` poll; keeps polling while pending. */
  async pollLogin(): Promise<void> {
    const current = this.login;
    if (!current) return;
    try {
      const next = normalizeBrainLogin(await this.call({ op: "brain_login_status", login_id: current.loginId }));
      if (this.login?.loginId !== current.loginId) return;
      this.login = next;
      if (next?.status === "pending") {
        const nextUrl = next.verificationUriComplete ?? next.verificationUri;
        const prevUrl = current.verificationUriComplete ?? current.verificationUri;
        if (nextUrl && (nextUrl !== prevUrl || next.userCode !== current.userCode)) {
          void openExternal(nextUrl).catch(() => {});
        }
        this.schedulePoll();
      } else {
        await this.refresh();
        if (current.status === "pending" && next?.status === "completed") {
          void focusMainWindow().catch(() => {});
          const email = next.email ?? this.status?.email ?? null;
          ui.notice = {
            level: "info",
            message: email
              ? i18n.t("tammaAi.signIn.confirmed", { email })
              : i18n.t("tammaAi.signIn.confirmedNoEmail"),
          };
        }
      }
    } catch (e) {
      this.fail(e);
    }
  }

  /** Starts the browser sign-in (one at a time; a pending one is reused by tammad). */
  async signIn(): Promise<void> {
    this.busy = true;
    this.failure = null;
    try {
      this.login = normalizeBrainLogin(await this.call({ op: "brain_login_start", label: DESKTOP_LABEL }));
      if (this.login?.status === "pending") {
        this.schedulePoll();
        const url = this.login.verificationUriComplete ?? this.login.verificationUri;
        // The manual link and user code remain available if the browser cannot launch.
        if (url) await openExternal(url).catch(() => {});
      }
    } catch (e) {
      this.fail(e);
    } finally {
      this.busy = false;
    }
  }

  async cancelSignIn(): Promise<void> {
    const current = this.login;
    this.stopPolling();
    if (!current) return;
    try {
      this.login = normalizeBrainLogin(await this.call({ op: "brain_login_cancel", login_id: current.loginId }));
    } catch (e) {
      this.fail(e);
    }
  }

  /** Signs out: tammad revokes the refresh value at the identity portal and clears the session. */
  async signOut(): Promise<void> {
    this.stopPolling();
    await this.act({ op: "brain_logout" });
    this.login = null;
    this.lastRun = null;
  }

  reset(): void {
    this.stopPolling();
    this.status = null;
    this.failure = null;
    this.busy = false;
    this.lastRun = null;
    this.login = null;
    this.waits = [];
    this.pollMs = 1500;
  }
}

export const tammaAi = new TammaAiStore();
