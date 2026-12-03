/**
 * Demo daemon for the Wave 14C Tamma AI ops (`brain.*`). Responses use tammad's exact wire
 * shapes so `lib/brain/tamma-ai` normalizes demo and live data identically. Like the real
 * daemon, Free mode refuses remote runs with `ENTITLEMENT.TAMMA_AI_REQUIRED`, and the demo
 * never asks for, stores or returns a credential or any directive content.
 *
 * Wave 16B: the demo simulates the browser sign-in — `brain_login_start` returns a pending
 * user code and link, and the sign-in is approved on the second `brain_login_status` poll
 * (auto-registering the device when Tamma AI is on).
 */
import type { DaemonOp } from "../../lib/ipc/daemon-ops";
import { TransportError } from "../../lib/ipc/transport";

type BrainOp = Extract<DaemonOp, { op: `brain_${string}` }>;

interface DemoRun {
  run_id: string;
  parent_run_id: string | null;
  depth: number;
  workflow_id: string;
  pack_version: string;
  workflow_version: string;
  status: string;
  stage_id: string | null;
  step_seq: number;
  receipt_chain_hash: string | null;
  escalation_code: string | null;
  escalation_message: string | null;
  last_error_code: string | null;
  created_at: string;
  updated_at: string;
}

interface DemoLogin {
  login_id: string;
  status: "pending" | "completed" | "denied" | "expired" | "failed" | "cancelled";
  user_code?: string;
  verification_uri?: string;
  verification_uri_complete?: string;
  expires_at_ms?: number;
  reason?: string;
  email?: string;
  seat_tier?: string;
  tamma_ai_enabled?: boolean;
  device_registered?: boolean;
}

const DEMO_AUTH_URL = "https://desktop.tamma.dev";
/** Status polls before the demo "user" approves in the browser. */
const DEMO_APPROVE_AFTER_POLLS = 2;

/** Playbooks the demo Brain knows; anything else is a retired version. */
const KNOWN_WORKFLOWS = new Set(["feature.v1", "bugfix.v1", "review.v1"]);

export class DemoBrain {
  private enabled = false;
  private readonly url = "https://brain.tamma.dev";
  private deviceId = "dev-demo0c0ffee";
  private deviceGen = 1;
  private registered = false;
  private engine: "full" | "lite" = "full";
  private signedIn = true;
  private login: DemoLogin | null = null;
  private polls = 0;
  private runs: DemoRun[] = [];
  private seq = 0;

  constructor(private readonly now: () => number) {}

  private iso(): string {
    return new Date(this.now()).toISOString();
  }

  private status(): Record<string, unknown> {
    return {
      mode: this.enabled ? "paid_tamma_ai" : "free_basic_local",
      tamma_ai_enabled: this.enabled,
      workflow_consent: this.workflowConsent,
      brain_url: this.url,
      brain_url_source: "config",
      device_id: this.deviceId,
      key_thumbprint: "q7Xn2c9VdemoThumbprintFv0sKpL3aZ1yR8wE5tUo",
      device_registered: this.registered,
      full_registered: this.registered && this.signedIn,
      signed_in: this.signedIn,
      email: this.signedIn ? "demo@tamma.dev" : null,
      seat_tier: this.signedIn ? "pro" : "free",
      engine: this.signedIn ? this.engine : "lite",
      engine_choice: this.engine,
      engine_choosable: this.signedIn,
      tamma_ai_entitled: this.signedIn,
      seat_refreshable: this.signedIn,
      auth_url: DEMO_AUTH_URL,
      auth_url_source: "default",
      active_login: this.login ? { ...this.login } : null,
      active_runs: 0,
      updated_at: this.iso(),
    };
  }

  private workflowConsent = false;

  private loginFor(id: string | undefined): DemoLogin {
    if (!this.login || (id !== undefined && id !== this.login.login_id)) throw new TransportError("BRAIN.NOT_FOUND", "not found: no sign-in has been started");
    return this.login;
  }

  private finishLogin(l: DemoLogin, status: DemoLogin["status"]): void {
    l.status = status;
    delete l.user_code;
    delete l.verification_uri;
    delete l.verification_uri_complete;
  }

  private run(id: string): DemoRun {
    const r = this.runs.find((x) => x.run_id === id);
    if (!r) throw new TransportError("BRAIN.NOT_FOUND", `not found: brain run \`${id}\``);
    return r;
  }

  private runView(r: DemoRun): Record<string, unknown> {
    const children = this.runs.filter((c) => c.parent_run_id === r.run_id);
    return { ...r, active: false, children: children.map((c) => ({ ...c, active: false })), children_completed: children.filter((c) => c.status === "completed").length };
  }

  private make(workflow: string, parent: string | null, depth: number, status: string): DemoRun {
    this.seq += 1;
    const at = this.iso();
    return {
      run_id: parent ? `${parent}-c${this.seq}` : `run-demo-${this.seq}`,
      parent_run_id: parent,
      depth,
      workflow_id: workflow,
      pack_version: "core@2026.11",
      workflow_version: "3",
      status,
      stage_id: status === "completed" ? "fan-in" : "plan",
      step_seq: status === "completed" ? 2 : 1,
      receipt_chain_hash: status === "completed" ? "9f2c".repeat(16) : null,
      escalation_code: null,
      escalation_message: null,
      last_error_code: null,
      created_at: at,
      updated_at: at,
    };
  }

  handle(op: BrainOp): unknown {
    switch (op.op) {
      case "brain_status":
        return this.status();
      case "brain_workflow_consent":
        this.workflowConsent = true;
        return { accepted: true };
      case "brain_configure":
        if (op.tamma_ai_enabled !== undefined) this.enabled = op.tamma_ai_enabled;
        if (op.engine !== undefined) this.engine = op.engine;
        return this.status();
      case "brain_device_register":
        if (!this.enabled) throw new TransportError("ENTITLEMENT.TAMMA_AI_REQUIRED", "Tamma AI is off");
        this.registered = true;
        return { device_id: this.deviceId, key_thumbprint: "q7Xn2c9VdemoThumbprintFv0sKpL3aZ1yR8wE5tUo", registered_at_ms: this.now(), device_registered: true };
      case "brain_device_revoke":
        if (!this.enabled) throw new TransportError("ENTITLEMENT.TAMMA_AI_REQUIRED", "Tamma AI is off");
        this.registered = false;
        return { device_id: op.device_id ?? this.deviceId, revoked: true, this_device: op.device_id === undefined };
      case "brain_run_start": {
        if (!this.enabled) throw new TransportError("ENTITLEMENT.TAMMA_AI_REQUIRED", "Tamma AI is off: remote workflows need Tamma AI");
        if (!this.registered) throw new TransportError("BRAIN.DEVICE_NOT_REGISTERED", "this device is not registered with Tamma AI");
        if (!KNOWN_WORKFLOWS.has(op.workflow_id)) {
          const r = this.make(op.workflow_id, null, 0, "retired");
          r.last_error_code = "WORKFLOW.VERSION_RETIRED";
          this.runs.unshift(r);
          return { run_id: r.run_id, status: "running", workflow_id: r.workflow_id, pack_version: r.pack_version, workflow_version: r.workflow_version };
        }
        const root = this.make(op.workflow_id, null, 0, "completed");
        this.runs.unshift(root, this.make("implement.child.v1", root.run_id, 1, "completed"), this.make("implement.child.v1", root.run_id, 1, "completed"));
        return { run_id: root.run_id, status: "running", workflow_id: root.workflow_id, pack_version: root.pack_version, workflow_version: root.workflow_version };
      }
      case "brain_run_status":
        return this.runView(this.run(op.run_id));
      case "brain_run_list": {
        const rows = this.runs.slice(0, Math.max(1, Math.min(op.limit ?? 50, 200)));
        return { count: rows.length, runs: rows.map((r) => ({ ...r, active: false })) };
      }
      case "brain_run_cancel": {
        const r = this.run(op.run_id);
        const live = r.status === "running" || r.status === "awaiting_children";
        if (live) r.status = "cancelled";
        return { run_id: r.run_id, cancelled: live };
      }
      case "brain_run_pending":
        // The demo Brain never pauses a run on a question.
        return { count: 0, pending: [] };
      case "brain_run_respond":
        throw new TransportError("NOT_FOUND", `no question is waiting on run \`${op.run_id}\``);
      case "brain_login_start": {
        if (this.login?.status === "pending") return { ...this.login };
        this.seq += 1;
        this.polls = 0;
        const code = "TAMA-D3MO";
        this.login = {
          login_id: `login-demo-${this.seq}`,
          status: "pending",
          user_code: code,
          verification_uri: `${DEMO_AUTH_URL}/device`,
          verification_uri_complete: `${DEMO_AUTH_URL}/device?user_code=${code}`,
          expires_at_ms: this.now() + 600_000,
        };
        return { ...this.login };
      }
      case "brain_login_status": {
        const l = this.loginFor(op.login_id);
        if (l.status === "pending") {
          this.polls += 1;
          if (this.polls >= DEMO_APPROVE_AFTER_POLLS) {
            this.signedIn = true;
            this.registered = this.enabled;
            this.finishLogin(l, "completed");
            l.email = "demo@tamma.dev";
            l.seat_tier = "pro";
            l.tamma_ai_enabled = true;
            l.device_registered = this.registered;
          }
        }
        return { ...l };
      }
      case "brain_login_cancel": {
        const l = this.loginFor(op.login_id);
        const live = l.status === "pending";
        if (live) this.finishLogin(l, "cancelled");
        return { ...l, cancelled: live };
      }
      case "brain_logout": {
        const was = this.signedIn;
        if (this.login?.status === "pending") this.finishLogin(this.login, "cancelled");
        this.signedIn = false;
        this.registered = false;
        if (was) {
          this.deviceGen += 1;
          this.deviceId = `dev-demo0c0ffee-${this.deviceGen}`;
        }
        return { ...this.status(), signed_out: was, revoked: was };
      }
    }
  }
}
