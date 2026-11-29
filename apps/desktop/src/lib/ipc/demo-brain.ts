/**
 * Demo daemon for the Wave 14C Tamma AI ops (`brain.*`). Responses use tammad's exact wire
 * shapes so `lib/brain/tamma-ai` normalizes demo and live data identically. Like the real
 * daemon, Free mode refuses remote runs with `ENTITLEMENT.TAMMA_AI_REQUIRED`, and the demo
 * never asks for, stores or returns a credential or any directive content.
 */
import type { DaemonOp } from "./daemon-ops";
import { TransportError } from "./transport";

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

/** Playbooks the demo Brain knows; anything else is a retired version. */
const KNOWN_WORKFLOWS = new Set(["feature.v1", "bugfix.v1", "review.v1"]);

export class DemoBrain {
  private enabled = false;
  private url = "https://brain.tamma.dev";
  private registered = false;
  private readonly signedIn = true;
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
      brain_url: this.url,
      brain_url_source: "config",
      device_id: "dev-demo0c0ffee",
      key_thumbprint: "q7Xn2c9VdemoThumbprintFv0sKpL3aZ1yR8wE5tUo",
      device_registered: this.registered,
      signed_in: this.signedIn,
      seat_tier: this.signedIn ? "pro" : "free",
      active_runs: 0,
      updated_at: this.iso(),
    };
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
      case "brain_configure":
        if (op.brain_url !== undefined) {
          const u = op.brain_url.trim();
          const loopback = u.startsWith("http://127.0.0.1") || u.startsWith("http://localhost") || u.startsWith("http://[::1]");
          if (!u.startsWith("https://") && !loopback) throw new TransportError("BRAIN.INVALID_URL", "invalid Brain URL: must use https://");
          this.url = u.replace(/\/$/, "");
        }
        if (op.tamma_ai_enabled !== undefined) this.enabled = op.tamma_ai_enabled;
        return this.status();
      case "brain_device_register":
        if (!this.enabled) throw new TransportError("ENTITLEMENT.TAMMA_AI_REQUIRED", "Tamma AI is off");
        this.registered = true;
        return { device_id: "dev-demo0c0ffee", key_thumbprint: "q7Xn2c9VdemoThumbprintFv0sKpL3aZ1yR8wE5tUo", registered_at_ms: this.now(), device_registered: true };
      case "brain_device_revoke":
        if (!this.enabled) throw new TransportError("ENTITLEMENT.TAMMA_AI_REQUIRED", "Tamma AI is off");
        this.registered = false;
        return { device_id: op.device_id ?? "dev-demo0c0ffee", revoked: true, this_device: op.device_id === undefined };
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
    }
  }
}
