/**
 * Demo daemon for the Wave 13D provider setup / official sign-in / streaming turn ops. The
 * responses use tammad's exact wire shapes (`provider.account.setup.check`,
 * `provider.account.login.*`, `provider.account.models.refresh`, `provider.turn.*`), so the
 * normalizers in `lib/usage/provider-setup` run identically against demo and live data. The
 * demo never asks for, stores or returns a credential.
 */
import type { DaemonOp } from "../../lib/ipc/daemon-ops";
import { TransportError } from "../../lib/ipc/transport";

type ProviderOp = Extract<
  DaemonOp,
  {
    op:
      | "provider_account_list"
      | "provider_account_register"
      | "provider_account_remove"
      | "provider_account_credential_set"
      | "provider_account_env_set"
      | "provider_account_env_remove"
      | "provider_account_signout"
      | "provider_setup_check"
      | "provider_login_start"
      | "provider_login_status"
      | "provider_login_cancel"
      | "provider_models_refresh"
      | "provider_turn_start"
      | "provider_turn_steer"
      | "provider_turn_cancel"
      | "provider_approval_respond"
      | "provider_turn_events";
  }
>;

interface DemoInstance {
  instance_id: string;
  driver: string;
  display_name: string;
  account: string;
  plan: string;
  billing: "subscription" | "api" | "local";
  models: string[];
  base_url: string | null;
  credential_source: "inline" | "env" | null;
  credential_env_var: string | null;
  generation: number;
  removed: boolean;
  /** Plain variables. Secret ones are kept only as names: the demo never holds a value. */
  env?: Record<string, string>;
  secret_env?: string[];
}

interface DemoLogin {
  login_id: string;
  instance_id: string;
  method: string;
  status: "pending" | "completed" | "failed" | "cancelled";
  verification_uri?: string;
  user_code?: string;
  detail: string;
  verified: boolean;
  started_at_ms: number;
  polls: number;
}

interface DemoTurn {
  turn_id: string;
  workflow_id: string;
  status: "running" | "completed" | "failed" | "cancelled";
  events: { seq: number; at_ms: number; event: Record<string, unknown> }[];
  pending: { request: Record<string, unknown>; requested_at_ms: number; expires_at_ms: number }[];
  result: Record<string, unknown> | null;
}

export class DemoProviders {
  private signedIn = new Set<string>(["claude-max"]);
  private logins = new Map<string, DemoLogin>();
  private turns = new Map<string, DemoTurn>();
  private instances = new Map<string, DemoInstance>([
    [
      "claude-max",
      {
        instance_id: "claude-max",
        driver: "claudeAgent",
        display_name: "Claude Max",
        account: "work",
        plan: "Max 5x",
        billing: "subscription",
        models: ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"],
        base_url: null,
        credential_source: null,
        credential_env_var: null,
        generation: 1,
        removed: false,
      },
    ],
    [
      "codex-pro",
      {
        instance_id: "codex-pro",
        driver: "codex",
        display_name: "Codex Pro",
        account: "personal",
        plan: "ChatGPT Pro",
        billing: "subscription",
        models: ["gpt-5.4", "o4-mini"],
        base_url: null,
        credential_source: null,
        credential_env_var: null,
        generation: 1,
        removed: false,
      },
    ],
  ]);
  private next = 1;

  constructor(private readonly now: () => number) {}

  handle(op: ProviderOp): unknown {
    switch (op.op) {
      case "provider_account_list":
        return [...this.instances.values()]
          .filter((i) => op.include_removed || !i.removed)
          .map((i) => this.instanceView(i));
      case "provider_account_register":
        return this.register(op);
      case "provider_account_remove": {
        const inst = this.instances.get(op.instance_id);
        if (!inst || inst.removed) throw new TransportError("DAEMON.NOT_FOUND", `unknown instance \`${op.instance_id}\``);
        inst.removed = true;
        inst.generation += 1;
        this.signedIn.delete(inst.instance_id);
        return this.instanceView(inst);
      }
      case "provider_account_credential_set": {
        const inst = this.instances.get(op.instance_id);
        if (!inst || inst.removed) throw new TransportError("DAEMON.NOT_FOUND", `unknown instance \`${op.instance_id}\``);
        inst.credential_source = op.credential.source;
        inst.credential_env_var = op.credential.source === "env" ? op.credential.var : null;
        inst.generation += 1;
        this.signedIn.add(inst.instance_id);
        return this.instanceView(inst);
      }
      case "provider_account_env_set":
      case "provider_account_env_remove": {
        const inst = this.instances.get(op.instance_id);
        if (!inst || inst.removed) throw new TransportError("DAEMON.NOT_FOUND", `unknown instance \`${op.instance_id}\``);
        const env = { ...(inst.env ?? {}) };
        delete env[op.name];
        const secrets = (inst.secret_env ?? []).filter((n) => n !== op.name);
        if (op.op === "provider_account_env_set") {
          if (op.secret) secrets.push(op.name);
          else env[op.name] = op.value;
        }
        inst.env = env;
        inst.secret_env = secrets;
        inst.generation += 1;
        return this.instanceView(inst);
      }
      case "provider_account_signout": {
        const inst = this.instances.get(op.instance_id);
        if (!inst || inst.removed) throw new TransportError("DAEMON.NOT_FOUND", `unknown instance \`${op.instance_id}\``);
        this.signedIn.delete(inst.instance_id);
        inst.credential_source = null;
        inst.credential_env_var = null;
        inst.generation += 1;
        return this.instanceView(inst);
      }
      case "provider_setup_check":
        return this.setup(op.instance_id);
      case "provider_login_start":
        return this.loginStart(op.instance_id);
      case "provider_login_status":
        return this.loginStatus(op.login_id, op.instance_id);
      case "provider_login_cancel": {
        const l = this.logins.get(op.login_id);
        if (!l) throw new TransportError("DAEMON.NOT_FOUND", "unknown sign-in");
        if (l.status === "pending") {
          l.status = "cancelled";
          l.detail = "cancelled by operator";
        }
        return { login: this.view(l) };
      }
      case "provider_models_refresh":
        return { instance_id: op.instance_id, models: ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"], changed: false, config_generation: 1 };
      case "provider_turn_start":
        return this.turnStart(op.workflow_id, op.input);
      case "provider_turn_steer": {
        const t = this.turn(op.turn_id);
        if (t.status !== "running") throw new TransportError("DAEMON.CONFLICT", "the turn has finished");
        this.push(t, { type: "steer_queued", bytes: op.input.length });
        return { turn_id: t.turn_id, queued: true };
      }
      case "provider_turn_cancel": {
        const t = this.turn(op.turn_id);
        const running = t.status === "running";
        if (running) this.finish(t, "cancelled");
        return { turn_id: t.turn_id, cancelled: running };
      }
      case "provider_approval_respond": {
        const t = this.turn(op.turn_id);
        const i = t.pending.findIndex((p) => p.request["request_id"] === op.request_id);
        if (i < 0) throw new TransportError("DAEMON.NOT_FOUND", "no pending approval with that request_id (it may have timed out)");
        t.pending.splice(i, 1);
        const denied = op.decision === "deny" || op.decision === "deny_always";
        const decision = denied ? { decision: op.decision, reason: op.reason ?? "denied by the operator" } : { decision: op.decision };
        this.push(t, { type: "approval_resolved", request_id: op.request_id, decision, cause: "operator" });
        this.push(t, { type: "tool_call_completed", call_id: "demo-call", output: denied ? "denied" : "ok", is_error: denied });
        this.push(t, { type: "text_delta", text: denied ? " Skipped the tool." : " Ran the tool." });
        this.finish(t, "completed");
        return { turn_id: t.turn_id, request_id: op.request_id, decision };
      }
      case "provider_turn_events": {
        const t = this.turn(op.turn_id);
        const after = op.after_seq ?? 0;
        const page = t.events.filter((e) => e.seq > after).slice(0, op.limit ?? 256);
        const last = page.at(-1)?.seq ?? after;
        return {
          turn_id: t.turn_id,
          workflow_id: t.workflow_id,
          status: t.status,
          events: page,
          next_after_seq: last,
          has_more: (t.events.at(-1)?.seq ?? 0) > last,
          gap: false,
          dropped: 0,
          pending_approvals: t.pending,
          result: t.result,
        };
      }
    }
  }

  private instanceView(i: DemoInstance): Record<string, unknown> {
    const signedIn = this.signedIn.has(i.instance_id) || i.billing === "local";
    return {
      instance_id: i.instance_id,
      driver: i.driver,
      vendor: i.driver === "claudeAgent" ? "anthropic" : i.driver === "codex" ? "openai" : i.driver,
      display_name: i.display_name,
      account: i.account,
      plan: i.plan,
      billing: i.billing,
      enabled: !i.removed,
      state: i.removed ? "removed" : signedIn ? "active" : "auth_required",
      models: i.models,
      config: i.base_url ? { base_url: i.base_url } : {},
      credential_configured: i.credential_source !== null,
      credential_source: i.credential_source,
      credential_env_var: i.credential_env_var,
      generation: i.generation,
      environment: [
        ...Object.entries(i.env ?? {}).map(([name, value]) => ({ name, secret: false, value })),
        ...(i.secret_env ?? []).map((name) => ({ name, secret: true, set: true })),
      ],
    };
  }

  private register(op: Extract<ProviderOp, { op: "provider_account_register" }>): unknown {
    const id = op.instance_id.trim().toLowerCase();
    if (!id) throw new TransportError("DAEMON_OP.INVALID", "instance_id is required");
    const existing = this.instances.get(id);
    if (existing && !existing.removed) {
      throw new TransportError("DAEMON.CONFLICT", `provider instance \`${id}\` already exists`);
    }
    const billing =
      op.billing ??
      (op.driver === "ollama" || op.driver === "lmstudio"
        ? "local"
        : op.driver === "anthropicApi" || op.driver === "openaiApi" || op.driver === "openrouter"
          ? "api"
          : "subscription");
    const inst: DemoInstance = {
      instance_id: id,
      driver: op.driver,
      display_name: op.display_name?.trim() || id,
      account: op.account?.trim() || "default",
      plan: op.plan?.trim() || (billing === "local" ? "Local" : billing === "api" ? "Pay-as-you-go API" : "Subscription"),
      billing,
      models: op.models ?? [],
      base_url: op.base_url?.trim() || null,
      credential_source: op.credential?.source ?? null,
      credential_env_var: op.credential?.source === "env" ? op.credential.var : null,
      generation: 1,
      removed: false,
    };
    this.instances.set(id, inst);
    if (op.credential || billing === "local") this.signedIn.add(id);
    return this.instanceView(inst);
  }

  private setup(id: string): unknown {
    const inst = this.instances.get(id);
    const driver = inst?.driver ?? "claudeAgent";
    const billing = inst?.billing ?? "subscription";
    const signedIn = this.signedIn.has(id) || billing === "local";
    const pending = [...this.logins.values()].find((l) => l.instance_id === id && l.status === "pending") ?? null;
    return {
      instance_id: id,
      driver,
      provider: driver === "claudeAgent" ? "claude" : driver,
      family: billing === "local" ? "local_inference" : billing === "api" ? "api_key" : "subscription_cli",
      binary: billing === "subscription" ? { program: driver === "codex" ? "codex" : "claude", installed: true, version: "2.1.0", detail: "found on the isolated PATH" } : null,
      profile: { exists: true, writable: true },
      auth: { state: billing === "local" ? "not_required" : signedIn ? "authenticated" : "required", method: signedIn ? (billing === "api" ? "api_key" : "claude.ai") : null, detail: signedIn ? "ready" : "not configured" },
      login: billing === "local" ? "none" : billing === "api" ? "api_key" : "official_cli",
      models: inst?.models.length || 3,
      ready: signedIn,
      steps:
        billing === "api"
          ? [
              { id: "endpoint", title: "Configure endpoint", detail: inst?.base_url ?? "official vendor endpoint", done: true },
              { id: "credential", title: "Bind API key", detail: signedIn ? "API key bound" : "Paste an API key or bind an environment variable", done: signedIn },
            ]
          : billing === "local"
            ? [
                { id: "endpoint", title: "Local server endpoint", detail: inst?.base_url ?? "http://127.0.0.1:11434", done: true },
              ]
            : [
                { id: "binary", title: "Install the official CLI", detail: `${driver === "codex" ? "codex" : "claude"} 2.1.0`, done: true },
                { id: "profile", title: "Isolated profile", detail: "private to this account", done: true },
                { id: "sign_in", title: "Sign in", detail: signedIn ? "signed in" : "run the official sign-in in the account's private profile", done: signedIn },
              ],
      instance_state: signedIn ? "active" : "auth_required",
      health: { status: "healthy", detail: "demo" },
      pending_login: pending ? this.view(pending) : null,
    };
  }

  private view(l: DemoLogin): Record<string, unknown> {
    const { polls: _polls, ...rest } = l;
    return rest;
  }

  private loginStart(id: string): unknown {
    const existing = [...this.logins.values()].find((l) => l.instance_id === id && l.status === "pending");
    if (existing) return { login: this.view(existing), started: false };
    const l: DemoLogin = {
      login_id: `login-${this.next++}`,
      instance_id: id,
      method: "official_cli",
      status: "pending",
      verification_uri: "https://example.com/device",
      user_code: "DEMO-1234",
      detail: "waiting for the browser sign-in",
      verified: false,
      started_at_ms: this.now(),
      polls: 0,
    };
    this.logins.set(l.login_id, l);
    return { login: this.view(l), started: true };
  }

  private loginStatus(loginId?: string, instanceId?: string): unknown {
    const l = loginId ? this.logins.get(loginId) : [...this.logins.values()].reverse().find((x) => x.instance_id === instanceId);
    if (!l) {
      if (loginId) throw new TransportError("DAEMON.NOT_FOUND", "unknown sign-in");
      return { login: null, instance_state: null };
    }
    if (l.status === "pending" && ++l.polls >= 2) {
      l.status = "completed";
      l.verified = true;
      l.detail = "signed in";
      this.signedIn.add(l.instance_id);
    }
    return { login: this.view(l), instance_state: this.signedIn.has(l.instance_id) ? "active" : "auth_required" };
  }

  private turn(id: string): DemoTurn {
    const t = this.turns.get(id);
    if (!t) throw new TransportError("DAEMON.NOT_FOUND", `unknown turn \`${id}\``);
    return t;
  }

  private push(t: DemoTurn, event: Record<string, unknown>): void {
    const seq = (t.events.at(-1)?.seq ?? 0) + 1;
    t.events.push({ seq, at_ms: this.now(), event });
  }

  private finish(t: DemoTurn, status: DemoTurn["status"]): void {
    t.pending = [];
    t.status = status;
    t.result = { status, workflow_id: t.workflow_id };
    this.push(t, { type: "turn_finished", status, result: t.result });
  }

  private turnStart(workflowId: string, input: string): unknown {
    if ([...this.turns.values()].some((t) => t.workflow_id === workflowId && t.status === "running")) {
      throw new TransportError("DAEMON.CONFLICT", `workflow \`${workflowId}\` already has a live turn`);
    }
    const now = this.now();
    const t: DemoTurn = { turn_id: `turn-${this.next++}`, workflow_id: workflowId, status: "running", events: [], pending: [], result: null };
    this.turns.set(t.turn_id, t);
    this.push(t, { type: "turn_started", turn_id: t.turn_id, workflow_id: workflowId, interactive: true, approval_timeout_ms: 300_000 });
    this.push(t, { type: "text_delta", text: `Looking at: ${input.slice(0, 80)}.` });
    const request = { request_id: `approval-${t.turn_id}`, tool_name: "Bash", input: { command: "pnpm test" }, tool_use_id: "demo-call" };
    this.push(t, { type: "approval_requested", ...request });
    t.pending.push({ request, requested_at_ms: now, expires_at_ms: now + 300_000 });
    return { turn_id: t.turn_id, workflow_id: workflowId, status: "running", started_at_ms: now };
  }
}
