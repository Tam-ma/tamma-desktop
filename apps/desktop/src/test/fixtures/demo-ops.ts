/**
 * The demo daemon's `daemon_call` server. Responses use tammad's exact wire
 * shapes (`worktree.diff`, `pty.*`, `provider.quota.snapshot`, `thread.tree`,
 * `config.*`, `import.*`, …) so the UI's normalizers run identically against
 * demo and live data. Only used while tammad is not attached; always labelled.
 */
import { tutorialLevelsReply } from "./tutorial-matrix";
import type { DaemonOp } from "../../lib/ipc/daemon-ops";
import { encodeB64 } from "../../lib/ipc/daemon-ops";
import { TransportError } from "../../lib/ipc/transport";
import type { DaemonSnapshot, DiffLine, LawhDecision } from "../../lib/ipc/types";
import { DemoConnectors } from "./demo-connectors";
import { DemoBrain } from "./demo-brain";
import { DemoProviders } from "./demo-providers";
import { DemoRequirements } from "./demo-requirements";
import { DemoDevruns } from "./demo-devruns";
import { DemoMcp } from "./demo-mcp";

/** Hosted Lawh origins in the demo (never contacted; the screenshot tool serves the frame). */
export const DEMO_LAWH_APP = "https://lawh.example.invalid";
export const DEMO_LAWH_CONTENT = "https://content.lawh.example.invalid";

const HOUR = 3_600_000;
/** The demo host connection id (stands in for the desktop's tammad connection). */
export const DEMO_CONN = 7;
const OTHER_CONN = 3;

interface DemoTerminal {
  id: string;
  epoch: string;
  program: string;
  cwd: string;
  worktreeId: string | null;
  output: string;
  leaseHolder: number | null;
  leaseFence: number;
  leaseAt: number;
  rows: number;
  cols: number;
  frame: number;
}

const RETAIN = 64 * 1024;

function lineToRow(l: DiffLine): Record<string, unknown> {
  return { kind: l.kind === "add" ? "add" : l.kind === "del" ? "delete" : "context", old_line: l.oldNo, new_line: l.newNo, text: l.text };
}

interface DemoPrompt { role: string; action: string; body: string; stages: string[] }
/** The demo prompt store's index version. */
const DEMO_PROMPT_SEQ = 98;
const demoPrompt = (role: string, action: string, stages: string[], text: string): DemoPrompt => ({
  role,
  action,
  stages,
  body: `---\nvariables: role\nmaxTokens: 8192\nversion: 1\n---\n${text}\n`,
});

/** Demo prompts per `config_prompts` page, so the panel pages as it does against the daemon. */
const DEMO_PROMPT_PAGE = 5;

const DEMO_PROMPTS: readonly DemoPrompt[] = [
  demoPrompt("product_owner", "triage-intake", ["triage"], "You are a {{role}} triaging an incoming request."),
  demoPrompt("architect", "plan-system-design", ["plan"], "You are a {{role}} designing the change."),
  demoPrompt("tester", "write-tests", ["test"], "You are a {{role}} writing tests."),
  demoPrompt("developer", "implement-feature", ["implement"], "You are a {{role}} implementing a feature."),
  demoPrompt("developer", "implement-fix", ["implement"], "You are a {{role}} implementing a bug fix."),
  demoPrompt("senior_developer", "code-review", ["review"], "You are a {{role}} reviewing a change."),
  demoPrompt("tech_writer", "write-user-docs", ["docs"], "You are a {{role}} writing user docs."),
  demoPrompt("product_owner", "review-acceptance", ["accept"], "You are a {{role}} checking acceptance."),
  demoPrompt("developer", "_system", [], "You are an expert software developer."),
];

export class DemoOps {
  /** `daemon.health.check` findings (screenshot scenes; #590). */
  healthFindings: { code: string; detail: string; healable: boolean }[] = [];
  /** What `workflow.status_answer` answers (screenshot harness scenes); null: nothing recorded yet. */
  statusAnswer: Record<string, unknown> | null = null;
  private terminals: DemoTerminal[] = [];
  private nextTerm = 1;
  private fence = 10;
  private imports: { id: string; exportId: string; reauth: { requirement_id: string; integration_kind: string; display_name: string; status: string }[] }[] = [];
  private cancelled = new Set<string>();
  private merged = new Set<string>();
  private forks: { parent: string; id: string; role: string; task: string }[] = [];
  private redeemed = new Set<string>();
  private reviews: { sha: string; body: string; comments: number }[] = [];
  private generation = 4;
  private answerSeqCounter = 0;
  private localConfig = new Map<string, unknown>();
  /** Settings → Automation → Prompts: your own prompt edits (user layer), by `role/action`. */
  private promptEdits = new Map<string, string>();
  /** Per-project prompt edits Tamma keeps in its own settings, by `repo\0role/action`. */
  private projectPromptEdits = new Map<string, string>();
  /** `project.jev_reasoning` per project (off by default). */
  readonly jevReasoning = new Map<string, boolean>();
  private decisionKeyPresent = false;
  private juiceConnected = false;
  private readonly mcp = new DemoMcp();
  private decisionKeyLast4: string | null = null;
  private localServerOn = true;
  private actionOverrides = new Map<string, { level: number; shipped_level: number; min_level: number | null; acknowledged?: string }>();
  private rankings: { role: string; entries: import("../../lib/ipc/daemon-ops").SettingsEntry[] }[] = [];
  private providerTurns = new Map<string, {
    turn_id: string;
    workflow_id: string;
    project_id: string | null;
    sub_thread_id: string | null;
    started_at_ms: number;
    finished_at_ms: number | null;
  }>();
  private readonly connectors: DemoConnectors;
  private readonly providers: DemoProviders;
  private readonly brain: DemoBrain;
  private readonly requirements: DemoRequirements;
  private readonly devruns: DemoDevruns;

  constructor(
    private readonly state: () => DaemonSnapshot,
    private readonly now: () => number,
  ) {
    this.terminals.push(this.makeTerminal("zsh", "/workspace/tamma-desktop", "wt-d5-1", null));
    const agent = this.makeTerminal("pnpm dev", "/workspace/tamma-desktop/apps/desktop", "wt-d5-1", OTHER_CONN);
    agent.output = "\u001b[32m  VITE v8.4.0\u001b[0m  ready in 412 ms\n\n  >  Local:   http://localhost:1420/\n";
    this.terminals.push(agent);
    this.terminals[0]!.output = "tamma-desktop on feat/d5-1 \n$ ";
    this.connectors = new DemoConnectors(now);
    this.providers = new DemoProviders(now);
    this.brain = new DemoBrain(now);
    this.requirements = new DemoRequirements(now);
    this.devruns = new DemoDevruns(now);
  }

  private makeTerminal(program: string, cwd: string, worktreeId: string | null, holder: number | null): DemoTerminal {
    const id = `term-${this.nextTerm++}`;
    return { id, epoch: `ep-${id}`, program, cwd, worktreeId, output: "", leaseHolder: holder, leaseFence: holder ? ++this.fence : 0, leaseAt: this.now(), rows: 24, cols: 80, frame: 0 };
  }

  private term(id: string): DemoTerminal {
    const t = this.terminals.find((x) => x.id === id);
    if (!t) throw new TransportError("DAEMON.RPC_ERROR", `unknown terminal \`${id}\``);
    return t;
  }

  private info(t: DemoTerminal): Record<string, unknown> {
    const head = t.output.length;
    return {
      terminal_id: t.id,
      epoch: t.epoch,
      session_generation: 1,
      pid: 4242,
      cwd: t.cwd,
      program: t.program,
      workflow_id: "wf-d5-1",
      worktree_id: t.worktreeId,
      created_at: new Date(this.now() - HOUR).toISOString(),
      size: { rows: t.rows, cols: t.cols },
      head,
      retained_from: Math.max(0, head - RETAIN),
      lease_fence: t.leaseHolder ? t.leaseFence : null,
      lease_holder: t.leaseHolder,
      exit: null,
    };
  }

  handle(op: DaemonOp): unknown {
    switch (op.op) {
      case "worktree_list":
        return {
          worktrees: [
            {
              worktree_id: "wt-d5-1",
              branch: "feat/d5-1-tauri2-svelte5-shell",
              generation: this.generation,
              ownership_state: "active",
              workflow_id: "wf-d5-1",
              dirty: true,
              ahead: 2,
              behind: 0,
              size_bytes: 1_450_000,
              size_approximate: false,
              project_id: "tamma-desktop",
              thread_id: null,
              run_id: "wf-d5-1",
              pr_number: 2,
              pr_url: "https://github.com/Tam-ma/tamma-desktop/pull/2",
            },
          ],
        };
      case "diff_page":
        return this.diffPage(op.checkpoint_id ?? "", op.cursor?.row ?? 0, op.max_rows ?? 400);
      case "checkpoint_restore": {
        if (op.expected_generation !== this.generation) throw new TransportError("DAEMON.CONFLICT", `worktree generation is ${this.generation}, expected ${op.expected_generation}`);
        this.generation += 1;
        return { restored: { checkpoint_id: op.checkpoint_id, generation: this.generation } };
      }
      case "pr_read":
        return {
          pr: { number: op.number, title: "D5-1 native shell & 4-zone layout", state: "open", draft: false, head_sha: "9ba5486c0ffee1234567", base_ref: "main", head_ref: "feat/d5-1-tauri2-svelte5-shell", url: "https://github.com/Tam-ma/tamma-desktop/pull/2" },
          stale: false,
          readiness: { blockers: ["checks pending", "1 review required"] },
          capabilities: { ci_logs: true },
        };
      case "ci_checks":
        return {
          head_sha: "9ba5486c0ffee1234567",
          stale: false,
          checks: [],
          latest: [
            { check_id: "c1", name: "typecheck", status: "completed", conclusion: "success", attempt: 1, rerunnable: true },
            { check_id: "c2", name: "vitest", status: "completed", conclusion: "success", attempt: 1, rerunnable: true },
            { check_id: "c3", name: "cargo test (desktop)", status: "in_progress", conclusion: null, attempt: 1, rerunnable: false },
            { check_id: "c4", name: "gitleaks", status: "completed", conclusion: "success", attempt: 2, rerunnable: true },
          ],
          readiness: { ready: false, blockers: ["checks pending"] },
        };
      case "pr_review": {
        if (!op.confirmed) throw new TransportError("DAEMON.RPC_ERROR", "posting a review requires human confirmation (resend with confirmed: true)");
        this.reviews.push({ sha: op.commit_sha, body: op.body, comments: op.comments.length });
        return { review: { id: `rv-${this.reviews.length}`, commit_sha: op.commit_sha, comments: op.comments.length } };
      }
      case "stack_status":
        return {
          stack: { stack_id: op.stack_id, legs: [{ branch: "feat/d5-1-shell" }, { branch: "feat/d5-4-diff-inspector", pr_number: 3 }, { branch: "feat/d5-5-pty-dock" }] },
          health: "needs_restack",
          observed: [{ branch: "feat/d5-4-diff-inspector", needs_restack: true }],
          prs: [
            { branch: "feat/d5-1-shell", number: 2, state: "open" },
            { branch: "feat/d5-4-diff-inspector", number: 3, state: "draft" },
          ],
        };
      case "pty_list":
        return { terminals: this.terminals.map((t) => this.info(t)) };
      case "pty_spawn": {
        const t = this.makeTerminal("zsh", op.cwd ?? "/workspace/tamma-desktop", op.worktree_id ?? null, null);
        t.output = "$ ";
        this.terminals.push(t);
        return { terminal: this.info(t) };
      }
      case "pty_read": {
        const t = this.term(op.terminal_id);
        const from = op.cursor && op.cursor.epoch === t.epoch ? Math.min(op.cursor.offset, t.output.length) : 0;
        const max = op.max_bytes ?? 64 * 1024;
        const slice = t.output.slice(from, from + max);
        return { terminal_id: t.id, epoch: t.epoch, from, next: from + slice.length, head: t.output.length, retained_from: Math.max(0, t.output.length - RETAIN), data: encodeB64(slice), more: from + slice.length < t.output.length, reset: null };
      }
      case "pty_write": {
        const t = this.term(op.terminal_id);
        if (t.leaseHolder !== DEMO_CONN || op.fence !== t.leaseFence) throw new TransportError("DAEMON.RPC_ERROR", "stale fence: the writer lease is held by another connection");
        t.frame = op.frame;
        t.output += op.data.replace(/\r/g, "\n");
        if (op.data.includes("\r") || op.data.includes("\n")) {
          const cmd = op.data.trim();
          t.output += cmd === "ls" ? "README.md  apps  crates  docs  packages\n$ " : cmd ? `demo: ran \`${cmd}\` (no real shell in demo mode)\n$ ` : "$ ";
        }
        return { accepted: op.data.length, frame: op.frame };
      }
      case "pty_resize": {
        const t = this.term(op.terminal_id);
        if (t.leaseHolder !== DEMO_CONN || op.fence !== t.leaseFence) throw new TransportError("DAEMON.RPC_ERROR", "stale fence");
        t.rows = op.rows;
        t.cols = op.cols;
        return { rows: op.rows, cols: op.cols, frame: op.frame };
      }
      case "pty_lease_acquire": {
        const t = this.term(op.terminal_id);
        if (t.leaseHolder !== null && t.leaseHolder !== DEMO_CONN && !op.takeover) {
          throw new TransportError("DAEMON.RPC_ERROR", "the writer lease is held by another connection (expires in 24000 ms)");
        }
        const tookOver = t.leaseHolder !== null && t.leaseHolder !== DEMO_CONN;
        if (t.leaseHolder !== DEMO_CONN) t.leaseFence = ++this.fence;
        t.leaseHolder = DEMO_CONN;
        t.leaseAt = this.now();
        return { terminal_id: t.id, epoch: t.epoch, session_generation: 1, fence: t.leaseFence, holder: DEMO_CONN, principal: "desktop", ttl_ms: 30_000, took_over: tookOver };
      }
      case "pty_lease_release": {
        const t = this.term(op.terminal_id);
        const released = t.leaseHolder === DEMO_CONN;
        if (released) t.leaseHolder = null;
        return { released };
      }
      case "quota_snapshot":
        return this.quotaSnapshot();
      // The demo has no sign-ins on this computer to offer.
      case "provider_signins_detect":
        return { sign_ins: [] };
      case "provider_account_list":
      case "provider_account_register":
      case "provider_account_remove":
      case "provider_account_credential_set":
      case "provider_account_env_set":
      case "provider_account_env_remove":
      case "provider_account_signout":
      case "provider_setup_check":
      case "provider_login_start":
      case "provider_login_status":
      case "provider_login_cancel":
      case "provider_models_refresh":
        return this.providers.handle(op);
      case "provider_turn_start": {
        const result = this.providers.handle(op);
        const started = result as { turn_id?: unknown; workflow_id?: unknown; started_at_ms?: unknown };
        if (typeof started.turn_id === "string") {
          this.providerTurns.set(started.turn_id, {
            turn_id: started.turn_id,
            workflow_id: typeof started.workflow_id === "string" ? started.workflow_id : op.workflow_id,
            project_id: op.project_id ?? null,
            sub_thread_id: null,
            started_at_ms: typeof started.started_at_ms === "number" ? started.started_at_ms : this.now(),
            finished_at_ms: null,
          });
        }
        return result;
      }
      case "daemon_health_check":
        return { healthy: this.healthFindings.length === 0, findings: this.healthFindings, deep: false };
      case "provider_turn_list": {
        const turns = [...this.providerTurns.values()]
          .sort((a, b) => a.started_at_ms - b.started_at_ms)
          .map((meta) => {
            const page = this.providers.handle({ op: "provider_turn_events", turn_id: meta.turn_id, limit: 0 }) as {
              status?: string;
              pending_approvals?: unknown[];
            };
            const status = page.status ?? "running";
            if (status !== "running" && meta.finished_at_ms === null) {
              meta.finished_at_ms = this.now();
            }
            return {
              turn_id: meta.turn_id,
              workflow_id: meta.workflow_id,
              status,
              project_id: meta.project_id,
              sub_thread_id: meta.sub_thread_id,
              started_at_ms: meta.started_at_ms,
              finished_at_ms: meta.finished_at_ms,
              pending_approvals: Array.isArray(page.pending_approvals) ? page.pending_approvals.length : 0,
            };
          });
        return { turns };
      }
      case "provider_turn_steer":
      case "provider_turn_cancel":
      case "provider_approval_respond":
      case "provider_turn_events":
        return this.providers.handle(op);
      case "quota_probe":
      case "provider_quota_probe":
        return { account: (this.quotaSnapshot().accounts as Record<string, unknown>[]).find((a) => a["instance_id"] === op.instance_id) ?? null };
      case "quota_redeem":
        this.redeemed.add(op.credit_id);
        return { status: "redeemed", credit_id: op.credit_id };
      case "usage_totals":
        return {
          price_table_version: "test-table",
          total: { key: "total", turns: 0, tokens: {}, equivalent_cost_micros: 0, equivalent_cost_usd: "0.000000", price_table_versions: [] },
          groups: Object.fromEntries((op.group_by ?? []).map((g) => [g, []])),
        };
      case "budget_status":
        return {
          currency: "USD",
          totals: {
            actual_usd: { micros: 18_420_000, usd: "18.42" },
            estimated_usd: { micros: 6_310_000, usd: "6.31" },
            imputed_subscription_value_usd: { micros: 412_750_000, usd: "412.75" },
          },
          budgets: [],
          price_book_version: "demo-2026-11",
          note: "imputed_subscription_value_usd is informational and never counts against cash budgets",
        };
      case "routing_switching_set":
        return { revision: 1 };
      case "sandbox_local_server_set":
        this.localServerOn = op.enabled;
        return { enabled: this.localServerOn, reach: "host_loopback" };
      case "sandbox_local_server_get":
        return { enabled: this.localServerOn, reach: "host_loopback" };
      case "governance_install_hosts_list":
        return { default_scope: "project", defaults: ["registry.npmjs.org", "pypi.org"], hosts: [] };
      case "governance_install_hosts_add":
        return {
          entry_id: "ih-demo-1",
          scope: op.scope ?? "project",
          host: op.host,
          port: op.port ?? 443,
          allow_private: op.allow_private === true,
        };
      case "governance_install_hosts_remove":
        return { removed: true };
      case "roles_set":
        for (const r of op.roles) this.rankings = [...this.rankings.filter((x) => x.role !== r.role), r];
        return { revision: 1 };
      case "routing_order_get": {
        const chain = this.rankings.find((x) => x.role === op.role);
        return { revision: this.rankings.length ? 1 : 0, automatic: !chain, chain };
      }
      case "governance_dial_get":
        return {
          value: this.state().autonomy,
          dial_summary: this.state().actionCatalog,
          action_overrides: Object.fromEntries(this.actionOverrides),
        };
      case "governance_action_override_list":
        return { overrides: Object.fromEntries(this.actionOverrides) };
      case "governance_action_override_set": {
        if (op.action_id !== "orc.resolve.ambiguity") {
          throw new Error(`\`${op.action_id}\` uses its built-in level and cannot be overridden locally`);
        }
        const minLevel = 100;
        const shippedLevel = 101;
        if (op.level === null || op.level === shippedLevel) {
          this.actionOverrides.delete(op.action_id);
        } else {
          if (op.level < minLevel || op.level > 101) {
            throw new Error(`\`${op.action_id}\` cannot be overridden below ${minLevel} (got ${op.level})`);
          }
          if (op.level <= 100 && op.acknowledged !== "always-ask-warning/1") {
            throw new Error(`lowering \`${op.action_id}\` from always-ask requires acknowledging \`always-ask-warning/1\``);
          }
          this.actionOverrides.set(op.action_id, {
            level: op.level,
            shipped_level: shippedLevel,
            min_level: 100,
            ...(op.acknowledged ? { acknowledged: op.acknowledged } : {}),
          });
        }
        const entry = this.actionOverrides.get(op.action_id);
        return {
          action_id: op.action_id,
          level: entry?.level ?? shippedLevel,
          shipped_level: shippedLevel,
          min_level: 100,
          source: entry ? "override" : "shipped",
          overrides: Object.fromEntries(this.actionOverrides),
        };
      }
      // Demo mode has finished the automation tutorial, so the screens open for review.
      case "governance_tutorial_status":
        return { version: 1, required_version: 1, completed: true, needs_update: false, completed_version: 1, completed_at: "2026-11-28T09:00:00.000Z", level: this.state().autonomy, automation_paused: false, saved_to: "this_computer" };
      case "governance_tutorial_levels":
        return tutorialLevelsReply();
      case "governance_tutorial_complete":
        return { value: op.level, status: { version: 1, required_version: 1, completed: true, needs_update: false, completed_version: 1, completed_at: "2026-11-28T09:00:00.000Z", level: op.level, automation_paused: false, saved_to: "this_computer" } };
      case "routing_simulate":
        return this.simulate(op.role ?? "coder");
      case "thread_list":
        return { threads: [{ thread_id: "th-orc", parent_thread_id: null, title: "orc · TammaDesktop", project_id: "tamma-desktop" }] };
      case "thread_tree":
        return this.tree();
      case "thread_fork": {
        const id = `th-fork-${this.forks.length + 1}`;
        this.forks.push({ parent: op.parent_thread_id, id, role: op.role, task: op.task });
        return { thread: { thread_id: id, parent_thread_id: op.parent_thread_id, work_state: "working" }, decision: "automated" };
      }
      case "thread_cancel":
        this.cancelled.add(op.thread_id);
        return { thread_id: op.thread_id, work_state: "cancelled" };
      case "thread_merge_back":
        this.merged.add(op.thread_id);
        return { thread_id: op.thread_id, merged: true };
      case "config_resolve": {
        const defaultPoint = () => ({ mode: "off", thresholds: {}, deadline_ms: 1500, retry_budget: 1 });
        const decisions: Record<string, unknown> = {
          consent: this.localConfig.get("decisions.consent") ?? false,
          act_enabled: this.localConfig.get("decisions.act_enabled") ?? false,
        };
        for (const id of ["P3", "P4", "P5", "P6", "P7"]) {
          decisions[id] = this.localConfig.get(`decisions.${id}`) ?? defaultPoint();
        }
        const value: Record<string, unknown> = {
          agents: {
            messaging: {
              enabled: this.localConfig.get("agents.messaging.enabled") ?? true,
              cross_project: this.localConfig.get("agents.messaging.cross_project") ?? false,
            },
          },
          decisions,
          remote: {
            lan: {
              enabled: this.localConfig.get("remote.lan.enabled") ?? false,
              ...(this.localConfig.has("remote.lan.bind") ? { bind: this.localConfig.get("remote.lan.bind") } : {}),
              ...(this.localConfig.has("remote.lan.port") ? { port: this.localConfig.get("remote.lan.port") } : {}),
            },
            relay: {
              enabled: this.localConfig.get("remote.relay.enabled") ?? false,
              url: this.localConfig.get("remote.relay.url") ?? "",
            },
          },
        };
        return {
          digest: "sha256:demo",
          studio: this.localConfig.get("config.studio") ?? this.state().config,
          generation: this.generation,
          valid: true,
          diagnostics: [],
          layers: ["builtin", "global", "repo", "local"],
          ...(op.toml ? { toml: DEMO_TOML } : { value }),
        };
      }
      case "config_layers":
        return { layers: [{ layer: "builtin" }, { layer: "global" }, { layer: "repo" }, { layer: "local" }], order: ["builtin", "global", "repo", "local"] };
      case "config_validate":
        return op.json ? {valid:true, diagnostics:[]} : validateDemoToml(op.content);
      case "config_provenance":
        return demoProvenance(op.path);
      case "config_prompts": {
        // Pages in key order, without prompt text, as the daemon lists them.
        const sorted = DEMO_PROMPTS.map((p) => this.promptEntry(p, op.repo_path)).sort((x, y) => (x.key < y.key ? -1 : 1));
        const rest = sorted.filter((p) => !op.after || p.key > op.after);
        const page = rest.slice(0, DEMO_PROMPT_PAGE);
        const next = rest.length > page.length ? (page.at(-1)?.key ?? null) : null;
        return { source: "r2_store", seq: DEMO_PROMPT_SEQ, prompts: page, next_after: next, stages: [] };
      }
      case "config_prompt": {
        const p = DEMO_PROMPTS.find((x) => x.role === op.role && x.action === op.action);
        if (!p) throw new Error(`unknown prompt ${op.role}/${op.action}`);
        return this.promptDetail(p, op.repo_path);
      }
      case "config_prompt_set": {
        const p = DEMO_PROMPTS.find((x) => x.role === op.role && x.action === op.action);
        if (!p) throw new Error(`unknown prompt ${op.role}/${op.action}`);
        if (op.scope === "project") {
          if (!op.repo_path) throw new Error("scope `project` needs repo_path");
          this.projectPromptEdits.set(`${op.repo_path}\0${op.role}/${op.action}`, op.body);
        } else this.promptEdits.set(`${op.role}/${op.action}`, op.body);
        return this.promptEntry(p, op.repo_path);
      }
      case "config_prompt_reset": {
        const p = DEMO_PROMPTS.find((x) => x.role === op.role && x.action === op.action);
        if (!p) throw new Error(`unknown prompt ${op.role}/${op.action}`);
        if (op.scope === "project") {
          if (!op.repo_path) throw new Error("scope `project` needs repo_path");
          this.projectPromptEdits.delete(`${op.repo_path}\0${op.role}/${op.action}`);
        } else this.promptEdits.delete(`${op.role}/${op.action}`);
        return this.promptEntry(p, op.repo_path);
      }
      case "config_set_local": {
        this.localConfig.set(op.path, op.value);
        return { applied: true, scope: op.scope ?? "local", generation: this.generation, digest: "sha256:demo", provenance: [], diagnostics: [] };
      }
      case "import_legacy":
        return this.importLegacy(op.archive_path, op.dry_run ?? false);
      case "import_status": {
        const last = this.imports.at(-1);
        return { imports: last ? [{ import_id: last.id, export_id: last.exportId, status: "committed", reauth: last.reauth }] : [] };
      }
      case "import_reauth_complete": {
        for (const imp of this.imports) for (const r of imp.reauth) if (r.requirement_id === op.requirement_id) r.status = "completed";
        return { requirement_id: op.requirement_id, status: "completed" };
      }
      case "handoff_plan":
        return {
          handoff_id: `ho-${op.workflow_id}-${op.target_instance_id}`,
          workflow_id: op.workflow_id,
          target_instance_id: op.target_instance_id,
          // A real native thread handle: the UI must summarize it, never show it.
          target_native_thread_id: "native-thread-7f3a9c2e41b8",
          strategy: "summary_replay",
          covered_runs: [41, 42, 43],
          through_ordinal: 43,
          checkpoint_id: "cp-d5-1-7",
          summary: "Outgoing account was wiring the status bar dial (policy.dial.set) and had 2 failing tests in AutonomyDial. Incoming receives the plan, the last diff and the open TODOs.",
          generator: "local-digest-v1",
          status: "planned",
          created_at_ms: this.now(),
        };
      case "document_get":
        return { envelope: { documentId: op.document_id, documentType: "plan", revision: 1, body: {} } };
      case "task_inbox":
        return { tasks: [], pending_count: 0 };
      case "task_respond":
        if (op.response === "escalate") {
          const escId = `task-esc-${op.task_id}`;
          return {
            task: { task_id: op.task_id, state: "resolved", severity: "escalated", revision: op.expected_revision + 1, response: { decision: "escalate" } },
            escalation_task: { task_id: escId, kind: "acceptance", state: "pending", severity: "always_escalate", revision: 1, title: `Needs you: ${op.task_id}`, summary: "Escalated for your decision.", subject: { escalated_from: op.task_id } },
            workflow: { workflow_id: "wf-demo", status: "escalated" },
            resumed: false,
          };
        }
        return { task: { task_id: op.task_id, state: "resolved", revision: op.expected_revision + 1, response: { decision: op.response } }, resumed: true };
      case "document_list":
      case "document_lineage":
      case "connector_account_list":
      case "connector_account_bind":
      case "connector_account_remove":
      case "connector_account_resources":
      case "connector_account_status":
      case "connector_sync_run":
      case "stack_list":
      case "stack_merge":
      case "linear_doc_publish":
      case "linear_doc_reconcile":
      case "lawh_publish_document":
        return this.connectors.handle(op);
      case "requirements_list":
      case "requirements_get":
      case "requirements_resume":
      case "requirements_respond":
      case "requirements_route":
      case "requirements_cancel":
        return this.requirements.handle(op);
      case "devruns_list":
      case "devruns_get":
      case "devruns_resume":
      case "devruns_respond":
      case "devruns_cancel":
      case "devruns_retry":
        return this.devruns.handle(op);
      case "lawh_decisions":
        return this.lawhDecisions(op);
      case "lawh_inbox":
        return this.lawhInbox();
      case "lawh_decision_answer":
        return this.lawhDecisionAnswer(op);
      case "lawh_hosted_status":
      case "lawh_hosted_sync":
        return this.lawhHostedStatus();
      case "lawh_hosted_consent":
        this.lawhOptedIn = op.enabled;
        return this.lawhHostedStatus();
      case "lawh_hosted_export":
        return { path: "~/Downloads/tamma-lawh-export-1765000000.json", pages: 3, bytes: 48_211 };
      case "lawh_hosted_delete_workspace":
      case "lawh_hosted_delete_account":
        this.lawhOptedIn = false;
        return { erased: true, scope: op.op === "lawh_hosted_delete_workspace" ? "workspace" : "account", counts: { pages: 3, answers: 2, comments: 1 }, blobsDeleted: 4, blobsPending: 0, localQueued: 0, optedIn: false };
      case "lawh_hosted_view":
        return this.lawhHostedView(op);
      case "lawh_hosted_open":
        return { url: `${DEMO_LAWH_APP}/auth/handoff?code=w-demo.onetime`, expiresAt: Date.now() + 120_000 };
      case "lawh_comment_post":
        this.lawhComments += 1;
        return { commentId: `cm-demo-${this.lawhComments}`, threadId: `cm-demo-${this.lawhComments}`, fromDecider: true };
      case "brain_status":
      case "brain_workflow_consent":
      case "brain_configure":
      case "brain_device_register":
      case "brain_device_revoke":
      case "brain_run_start":
      case "brain_run_status":
      case "brain_run_list":
      case "brain_run_cancel":
      case "brain_run_pending":
      case "brain_run_respond":
      case "brain_login_start":
      case "brain_login_status":
      case "brain_login_cancel":
      case "brain_logout":
        return this.brain.handle(op);
      case "computer_use_lease_acquire":
      case "computer_use_mode_set":
      case "computer_use_human_input":
      case "computer_use_reconcile":
      case "device_session_resume":
      case "browser_profile_delete":
        // Kernel-verified consent needs the live tammad and this Desktop as its consent surface.
        throw new TransportError("CONSENT.UNAVAILABLE", "native consent actions need a live tammad");
      case "saqr_status":
      case "remote_status":
        return {
          protocol: 1,
          hostId: "host_test",
          signingFingerprint: "",
          noiseFingerprint: "",
          routes: [],
          activeRoute: null,
          routeGeneration: 0,
          sessions: 0,
          devices: { active: 0, revoked: 0, repairRequired: 0, pending: 0 },
          remotePty: false,
        };
      case "remote_config_get":
        return {
          lan: {
            enabled: this.localConfig.get("remote.lan.enabled") ?? false,
            bind: this.localConfig.get("remote.lan.bind") ?? "0.0.0.0",
            port: this.localConfig.get("remote.lan.port") ?? 47321,
          },
          relay: {
            enabled: this.localConfig.get("remote.relay.enabled") ?? false,
            url: this.localConfig.get("remote.relay.url") ?? "https://tamma-relay.tamma.workers.dev",
          },
        };
      case "remote_config_set":
        this.localConfig.set("remote.lan.enabled", op.lan_enabled);
        if (op.lan_bind !== undefined) this.localConfig.set("remote.lan.bind", op.lan_bind);
        if (op.lan_port !== undefined) this.localConfig.set("remote.lan.port", op.lan_port);
        this.localConfig.set("remote.relay.enabled", op.relay_enabled);
        if (op.relay_url !== undefined) this.localConfig.set("remote.relay.url", op.relay_url);
        return {
          lan: {
            enabled: op.lan_enabled,
            bind: this.localConfig.get("remote.lan.bind") ?? "0.0.0.0",
            port: this.localConfig.get("remote.lan.port") ?? 47321,
          },
          relay: {
            enabled: op.relay_enabled,
            url: this.localConfig.get("remote.relay.url") ?? "https://tamma-relay.tamma.workers.dev",
          },
        };
      case "saqr_host_bundle":
        throw new TransportError("SAQR.UNAVAILABLE", "mobile pairing requires a live tammad");
      case "device_pair_start":
        throw new TransportError("SAQR.UNAVAILABLE", "mobile pairing requires a live tammad");
      case "device_pair_pending":
        return { pending: [] };
      case "device_pair_approve":
      case "device_pair_reject":
      case "device_revoke":
      case "device_peer_connect":
      case "device_peer_complete":
        throw new TransportError("SAQR.UNAVAILABLE", "mobile pairing requires a live tammad");
      case "device_list":
        return { devices: [] };
      case "decision_key_set": {
        const trimmed = op.key.trim();
        if (!trimmed) throw new TransportError("DAEMON.INVALID_PARAMS", "decision key must not be empty");
        this.decisionKeyPresent = true;
        this.decisionKeyLast4 = trimmed.length >= 8 ? trimmed.slice(-4) : null;
        return { present: true, last4: this.decisionKeyLast4 };
      }
      case "decision_key_clear":
        this.decisionKeyPresent = false;
        this.decisionKeyLast4 = null;
        return { present: false, last4: null };
      case "decision_key_check":
        return { present: this.decisionKeyPresent, last4: this.decisionKeyLast4 };
      case "project_jev_reasoning_get":
        return { project_id: op.project_id, enabled: this.jevReasoning.get(op.project_id) ?? false };
      case "project_jev_reasoning_set":
        this.jevReasoning.set(op.project_id, op.enabled);
        return { project_id: op.project_id, enabled: op.enabled, generation: 1 };
      case "connector_juice_status":
      case "connector_juice_sign_in_cancel":
        return this.juiceStatus();
      case "connector_juice_sign_in_start":
        throw new TransportError("CONNECTOR.JUICE.SIGN_IN", "Signing in to Juice needs a live tammad.");
      case "connector_juice_key_set":
        if (!op.key.trim().startsWith("ms_live_")) {
          throw new TransportError("CONNECTOR.JUICE.SIGN_IN", "That is not a Juice API key. Keys start with ms_live_.");
        }
        this.juiceConnected = true;
        return this.juiceStatus();
      case "connector_juice_sign_out":
        this.juiceConnected = false;
        return this.juiceStatus();
      case "mcp_servers_list":
      case "mcp_server_add":
      case "mcp_server_update":
      case "mcp_server_remove":
      case "mcp_server_set_enabled":
      case "mcp_servers_import":
      case "mcp_server_test":
      case "mcp_server_oauth_start":
      case "mcp_server_oauth_cancel":
      case "mcp_server_oauth_disconnect":
        return this.mcp.handle(op);
      case "storage_report":
        return { report: demoStorageReport(), measuring: false };
      case "storage_refresh":
        return { measuring: true };
      case "storage_clear_preview":
        if (op.section !== "logs") throw new TransportError("STORAGE.NOT_CLEARABLE", "this is kept and can't be cleared");
        return { token: "demo-preview", section: op.section, row: op.row, kind: op.row, action: "storage.clear.logs", paths: ["~/.tamma/logs/tammad.jsonl.1"], bytes: 16 * MIB, files: 1 };
      case "storage_clear":
        if (op.section !== "logs") throw new TransportError("STORAGE.NOT_CLEARABLE", "this is kept and can't be cleared");
        if (op.token !== "demo-preview") throw new TransportError("STORAGE.PREVIEW_EXPIRED", "preview it again");
        return { action: "storage.clear.logs", section: op.section, row: op.row, bytes_freed: 16 * MIB, items_removed: 1, items_failed: 0, errors: [] };
      case "workflow_status_answer":
        return {
          project_id: op.project_id,
          workflow_id: "wf-status-demo",
          status: "completed",
          answered_at: new Date(this.now()).toISOString(),
          question: "What's the status?",
          claims: [],
          stale_items: [],
          sources_checked: ["event store", "decision board", "workflow runs", "thread history", "approvals"],
          sources_unread: [],
          notes: [],
          computed_check_ok: true,
          link: "tamma://workflow/wf-status-demo",
          ...(this.statusAnswer ?? {}),
        };
      case "decision_key_verify":
        return this.decisionKeyPresent
          ? { valid: true, status: "valid" }
          : { valid: false, status: "missing" };
    }
  }

  private juiceStatus(): Record<string, unknown> {
    return {
      connected: this.juiceConnected,
      method: this.juiceConnected ? "api_key" : null,
      sign_in: "idle",
      sign_in_error: null,
      sign_in_message: null,
      store_available: true,
    };
  }

  private promptText(p: DemoPrompt, repo?: string): { edit?: string; projectEdit?: string; body: string } {
    const key = `${p.role}/${p.action}`;
    const edit = this.promptEdits.get(key);
    const projectEdit = repo ? this.projectPromptEdits.get(`${repo}\0${key}`) : undefined;
    return {
      ...(edit !== undefined && { edit }),
      ...(projectEdit !== undefined && { projectEdit }),
      body: projectEdit ?? edit ?? p.body,
    };
  }

  /** A list entry: no prompt text, as `config.prompts` gives it. */
  private promptEntry(p: DemoPrompt, repo?: string): Record<string, unknown> & { key: string } {
    const { edit, projectEdit, body } = this.promptText(p, repo);
    return {
      role: p.role,
      action: p.action,
      key: `roles/${p.role}/${p.action}`,
      source: projectEdit !== undefined ? "project" : edit !== undefined ? "user" : "builtin",
      digest: "sha256:demo",
      size: body.length,
      user_override: edit !== undefined,
      project_override: projectEdit !== undefined,
      front_matter: { variables: [], maxTokens: 8192, version: 1 },
      stages: p.stages,
    };
  }

  /** One prompt with its text, as `config.prompt` gives it. */
  private promptDetail(p: DemoPrompt, repo?: string): Record<string, unknown> {
    return {
      ...this.promptEntry(p, repo),
      body: this.promptText(p, repo).body,
      front_matter: { variables: ["role"], maxTokens: 8192, version: 1 },
    };
  }

  private decisionView(d: LawhDecision): Record<string, unknown> {
    const threshold = Math.max(1, d.quorum ?? 1);
    const votes = Object.fromEntries(d.options.filter((o) => o.votes > 0).map((o) => [o.id, o.votes]));
    const status = d.lawhStatus ?? (d.lockedOption ? "answered" : "open");
    const rev = d.revision ?? 1;
    const out: Record<string, unknown> = {
      decisionId: d.id,
      pageId: d.pageId ?? `pg-${d.id}`,
      projectId: d.projectId,
      key: d.key ?? d.id,
      status,
      revision: rev,
      digest: `sha256:demo-${d.id}-r${rev}`,
      wording: {
        question: d.title,
        context: d.context ?? "",
        options: d.options.map((o, i) => ({
          id: o.id,
          label: o.label,
          detail: o.detail ?? "",
          cost: "",
          recommended: o.recommended ?? i === 0,
        })),
      },
      threshold,
      answerSeq: d.answerSeq ?? 0,
      votes,
      eligibleDeciders: Math.max(threshold, 3),
      insufficientEligible: false,
    };
    if (d.lockedOption) {
      out["effectiveOption"] = d.lockedOption;
      out["effectiveRevision"] = rev;
    }
    if (d.myVote) out["myVote"] = d.myVote;
    return out;
  }

  private lawhComments = 0;

  /** The demo account turned web decisions on (the demo shows the Decisions tab). */
  private lawhOptedIn = true;

  /** Hosted Lawh (signed in): the demo workspace is linked, online and fully synced. */
  private lawhHostedStatus(): unknown {
    return { configured: true, signedIn: true, optedIn: this.lawhOptedIn, linked: this.lawhOptedIn, online: true, live: true, pending: 0, blocked: 0, failed: 0, appOrigin: DEMO_LAWH_APP, contentOrigin: DEMO_LAWH_CONTENT };
  }

  private lawhHostedView(op: Extract<DaemonOp, { op: "lawh_hosted_view" }>): unknown {
    const d = this.state().decisions.find((x) => (x.pageId ?? `pg-${x.id}`) === op.page);
    return {
      state: "hosted",
      pageId: op.page,
      project: "default",
      page: op.page,
      version: d?.revision ?? 1,
      onHosted: true,
      online: true,
      pending: 0,
      blocked: 0,
      contentOrigin: DEMO_LAWH_CONTENT,
      contentUrl: `${DEMO_LAWH_CONTENT}/s/${op.page}/index.html`,
      webUrl: `${DEMO_LAWH_APP}/t/w-demo/p/default/pages/${op.page}`,
    };
  }

  private lawhDecisions(op: Extract<DaemonOp, { op: "lawh_decisions" }>): unknown {
    const list = this.state()
      .decisions.filter((d) => {
        if (op.project && d.projectId !== op.project) return false;
        if (op.page && (d.pageId ?? `pg-${d.id}`) !== op.page) return false;
        const st = d.lawhStatus ?? (d.lockedOption ? "answered" : "open");
        if (op.status && st !== op.status) return false;
        return true;
      })
      .map((d) => this.decisionView(d));
    return { decisions: list };
  }

  private lawhInbox(): unknown {
    const items = this.state()
      .decisions.filter((d) => (d.lawhStatus ?? (d.lockedOption ? "answered" : "open")) !== "answered" && d.lawhStatus !== "withdrawn")
      .map((d) => ({
        ...this.decisionView(d),
        inboxState: d.myVote ? "waiting_for_others" : "actionable",
      }));
    const actionable = items.filter((i) => i.inboxState === "actionable").length;
    return { items, actionable, waiting: items.length - actionable };
  }

  private lawhDecisionAnswer(op: Extract<DaemonOp, { op: "lawh_decision_answer" }>): unknown {
    const d = this.state().decisions.find((x) => x.id === op.decision_id);
    if (!d) throw new TransportError("DAEMON.RPC_ERROR", "not found");
    const rev = d.revision ?? 1;
    const seq = d.answerSeq ?? 0;
    const st = d.lawhStatus ?? (d.lockedOption ? "answered" : "open");
    if (st === "withdrawn") throw new TransportError("DAEMON.CONFLICT", "decision was withdrawn");
    if (op.revision !== rev) throw new TransportError("DAEMON.CONFLICT", "decision moved to a newer revision");
    if (op.expected_seq !== seq) throw new TransportError("DAEMON.CONFLICT", "another answer was recorded first");

    const threshold = Math.max(1, d.quorum ?? 1);
    if (op.option_id !== undefined) {
      const opt = d.options.find((o) => o.id === op.option_id);
      if (!opt) throw new TransportError("DAEMON.RPC_ERROR", "unknown option for this revision");
      if (d.myVote !== op.option_id) {
        const prev = d.options.find((o) => o.id === d.myVote);
        if (prev) prev.votes = Math.max(0, prev.votes - 1);
        opt.votes += 1;
        d.myVote = op.option_id;
      }
    } else if (threshold > 1) {
      throw new TransportError("DAEMON.RPC_ERROR", "an option is required when agreement needs more than one decider");
    }

    d.answerSeq = seq + 1;
    let settled = false;
    if (op.option_id !== undefined) {
      const chosen = d.options.find((o) => o.id === op.option_id);
      const reaches = (chosen?.votes ?? 0) >= threshold;
      const differs = st !== "answered" || d.lockedOption !== op.option_id;
      if (reaches && differs) {
        d.lockedOption = op.option_id;
        d.status = "decided";
        d.lawhStatus = "answered";
        settled = true;
        const proj = this.state().projects.find((p) => p.id === d.projectId);
        if (proj) proj.pendingDecisions = this.state().decisions.filter((x) => x.projectId === proj.id && x.status === "pending").length;
      }
    }
    this.answerSeqCounter += 1;
    return {
      ...this.decisionView(d),
      answerId: `an-demo-${this.answerSeqCounter}`,
      settled,
    };
  }

  private diffPage(checkpointId: string, startRow: number, maxRows: number): unknown {
    const diff = this.state().diffs[0];
    // Flatten every row with its file/hunk position, then serve one window of it.
    type Flat = { fi: number; hi: number; row: Record<string, unknown> };
    const hunkMeta = new Map<string, Record<string, unknown>>();
    const flat: Flat[] = [];
    diff?.files.forEach((f, fi) => {
      let hi = -1;
      for (const l of f.lines) {
        if (l.kind === "hunk") {
          hi += 1;
          const m = /-(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))?/.exec(l.text);
          hunkMeta.set(`${fi}:${hi}`, { index: hi, old_start: Number(m?.[1] ?? 0), old_lines: Number(m?.[2] ?? 0), new_start: Number(m?.[3] ?? 0), new_lines: Number(m?.[4] ?? 0), section: l.text.split("@@")[2]?.trim() ?? "", row_offset: 0 });
        } else flat.push({ fi, hi: Math.max(0, hi), row: lineToRow(l) });
      }
    });
    const window = flat.slice(startRow, startRow + maxRows);
    const files = new Map<number, Record<string, unknown>>();
    for (const { fi, hi, row } of window) {
      const f = diff?.files[fi];
      if (!f) continue;
      let file = files.get(fi);
      if (!file) {
        file = { segment: 0, path: f.path, old_path: null, status: f.status, binary: false, too_large: false, truncated: false, hunks: [] as Record<string, unknown>[] };
        files.set(fi, file);
      }
      const hunks = file["hunks"] as Record<string, unknown>[];
      let hunk = hunks.find((h) => h["index"] === hi);
      if (!hunk) {
        hunk = { ...hunkMeta.get(`${fi}:${hi}`), complete: true, rows: [] as unknown[] };
        hunks.push(hunk);
      }
      (hunk["rows"] as unknown[]).push(row);
    }
    const end = startRow + window.length;
    const nextFlat = flat[end];
    return {
      checkpoint_id: checkpointId || "cp-turn-7",
      layout: "unified",
      attribution: checkpointId === "cp-turn-5" ? { status: "uncertain", reasons: ["a base transition during the turn was not observed"] } : { status: "clean", reasons: [] },
      segments: [],
      total_files: diff?.files.length ?? 0,
      files: [...files.values()],
      // The demo cursor's `row` is a global row offset; tammad's cursor is opaque to the UI.
      next_cursor: nextFlat ? { file: nextFlat.fi, hunk: nextFlat.hi, row: end } : null,
    };
  }

  private quotaSnapshot(): { accounts: unknown[] } {
    const now = this.now();
    const acct = (id: string, provider: string, account: string, plan: string, driver: string, env: string, status: string, windows: unknown[], credits: unknown[] = [], unavailable = false) => ({
      instance_id: id,
      status,
      stale: false,
      unavailable,
      checked_at_ms: now - 4 * 60_000,
      windows,
      reset_credits: credits.filter((c) => !this.redeemed.has(String((c as { id: string }).id))),
      projection: { provider, account, plan, driver, environment: env },
    });
    const w = (id: string, kind: string, label: string, used: number, resetsInH: number | null, scope: string | null = null) => ({
      id,
      kind,
      label,
      used_percent: used,
      resets_at_ms: resetsInH === null ? null : now + resetsInH * HOUR,
      model_scope: scope,
      badge: "live",
    });
    return {
      accounts: [
        acct("claude:work", "claude", "Max · work", "Max 20×", "Claude Code OAuth", "MacBook Pro", "active", [w("s", "session", "5-hour session", 62, 2.4), w("wk", "weekly", "7-day weekly", 41, 98), w("opus", "weekly", "Opus weekly", 58, 98, "opus")], [{ id: "cr-1", label: "Weekly reset", window_id: "wk", expires_at_ms: now + 20 * 24 * HOUR }]),
        acct("claude:personal", "claude", "Max · personal", "Max 5×", "Claude Code OAuth", "Build VPS", "standby", [w("s", "session", "5-hour session", 35, 0.8), w("wk", "weekly", "7-day weekly", 100, 30), w("opus", "weekly", "Opus weekly", 100, 30, "opus")]),
        acct("codex:pro", "codex", "Pro", "Pro", "ChatGPT sign-in", "MacBook Pro", "standby", [w("s", "session", "5-hour session", 28, 1.1), w("wk", "weekly", "7-day weekly", 33, 140)], [{ id: "cr-2", label: "Session reset", window_id: "s", expires_at_ms: null }, { id: "cr-3", label: "Session reset", window_id: "s", expires_at_ms: null }]),
        acct("codex:team", "codex", "Team", "Team", "API key", "Build VPS", "standby", [w("wk", "weekly", "7-day weekly", 12, 60)]),
        acct("gemini:ultra", "gemini", "Ultra", "AI Ultra", "Google sign-in", "MacBook Pro", "cooldown", [w("s", "session", "Daily", 0, null)], [], true),
        acct("kimi:team", "kimi", "Team", "Team", "API key", "Build VPS", "standby", [w("s", "session", "Daily requests", 12, 3), w("mo", "monthly", "Monthly", 46, 240)]),
        acct("opencode:go", "opencode", "Go", "Go", "OpenCode API key", "Build VPS", "standby", [w("s", "session", "5-hour session", 8, 4.2), w("wk", "weekly", "7-day weekly", 21, 110), w("mo", "monthly", "Monthly", 30, 400)]),
        acct("cursor:pro", "cursor", "Pro", "Pro", "Cursor sign-in", "MacBook Pro", "standby", [w("mo", "monthly", "Monthly (Auto + API)", 64, 300)]),
      ],
    };
  }

  private simulate(role: string): unknown {
    const exhausted = role === "reviewer";
    return {
      workflow_id: "simulation",
      status: exhausted ? "switched" : "selected",
      selected: exhausted ? { instance_id: "codex:pro", model: "astra-codex-2", tier: "frontier", position: 2 } : { instance_id: "claude:work", model: "claude-opus-5-5", tier: "frontier", position: 1 },
      switch: exhausted ? { from: "claude:work", reason: "quota_exhausted" } : null,
      suspension: null,
      chain_id: `chain-${role}`,
      chain_revision: 3,
      decisions: [
        { position: 1, instance_id: "claude:work", model: "claude-opus-5-5", tier: "frontier", eligible: !exhausted, exclusions: exhausted ? [{ reason: "session window at 100%" }] : [] },
        { position: 1, instance_id: "claude:personal", model: "claude-opus-5-5", tier: "frontier", eligible: false, exclusions: [{ reason: "weekly quota exhausted" }], next_eligible_at_ms: this.now() + 30 * HOUR },
        { position: 2, instance_id: "codex:pro", model: "astra-codex-2", tier: "frontier", eligible: true, exclusions: [] },
        { position: 3, instance_id: "gemini:ultra", model: "gemini-3-pro", tier: "frontier", eligible: false, exclusions: [{ reason: "circuit open (probe failed)" }] },
      ],
      dry_run: true,
    };
  }

  private tree(): unknown {
    const st = (id: string, fallback: string) => (this.cancelled.has(id) ? "cancelled" : this.merged.has(id) ? "completed" : fallback);
    const node = (id: string, title: string, role: string, state: string, provider: string | null, model: string | null, mode: string, branch: string | null, depth: number, children: unknown[] = [], panel: string | null = null) => ({
      thread_id: id,
      title,
      role_id: role,
      work_state: st(id, state),
      status: st(id, state) === "working" || st(id, state) === "idle" ? "running" : st(id, state).startsWith("waiting") ? "waiting" : st(id, state) === "failed" ? "error" : "done",
      provider_instance_id: provider,
      model_id: model,
      workspace_mode: mode,
      branch,
      panel_id: panel,
      depth,
      children,
    });
    const forks = this.forks.map((f) => node(f.id, `Fork · ${f.task}`, f.role, "working", "claude:work", "claude-sonnet-5-5", "shared", null, 2));
    return {
      threads: 9 + forks.length,
      root: node("th-orc", "orc · TammaDesktop", "orchestrator", "waiting_for_children", "claude:work", "claude-opus-5-5", "shared", null, 0, [
        node("th-astra", "Rust shell & IPC", "coder", "working", "codex:pro", "astra-codex-2", "worktree", "tamma/th-astra", 1, [node("th-astra-tests", "Lifecycle tests", "tester", "completed", "codex:pro", "astra-codex-2", "worktree", "tamma/th-astra-tests", 2)]),
        node("th-claude", "Svelte 4-zone layout", "coder", "working", "claude:work", "claude-sonnet-5-5", "worktree", "tamma/th-claude", 1, forks),
        node("th-kimi", "IPC batching", "coder", "waiting_for_approval", "kimi:team", "kimi-k3", "shared", null, 1),
        node("th-review-claude", "Review D5-1 (claude)", "reviewer", "completed", "claude:personal", "claude-opus-5-5", "shared", null, 1, [], "panel-d5-1"),
        node("th-review-codex", "Review D5-1 (codex)", "reviewer", "working", "codex:pro", "astra-codex-2", "shared", null, 1, [], "panel-d5-1"),
        node("th-review-gemini", "Review D5-1 (gemini)", "reviewer", "failed", "gemini:ultra", "gemini-3-pro", "shared", null, 1, [], "panel-d5-1"),
      ]),
    };
  }

  private importLegacy(path: string, dryRun: boolean): unknown {
    if (!/\.(tar|tgz|tamma-export)$/.test(path)) throw new TransportError("DAEMON.RPC_ERROR", "IMPORT.SIGNATURE_INVALID: the archive is not a signed Legacy Export v1 bundle");
    const counts = { roles: 6, prompt_overrides: 3, conventions: 4, documents: 12, workflows: 5, budgets: 2, action_policies: 9, settings: 1 };
    const base = { verified: true, export_id: "exp-2026-10-31", key_id: "legacy-signing-key-1", manifest_sha256: "a1b2c3", archive_sha256: "d4e5f6", counts };
    if (dryRun) return { ...base, dry_run: true };
    const id = `imp-${this.imports.length + 1}`;
    const reauth = [
      { requirement_id: `${id}-claude`, integration_kind: "provider", display_name: "Claude · Max work", status: "pending" },
      { requirement_id: `${id}-github`, integration_kind: "forge", display_name: "GitHub · Tam-ma", status: "pending" },
      { requirement_id: `${id}-linear`, integration_kind: "tracker", display_name: "Linear · Tamma", status: "pending" },
    ];
    this.imports.push({ id, exportId: base.export_id, reauth });
    return { ...base, dry_run: false, import_id: id, reauth, planned: [{ kind: "roles", id: "reviewer", action: "write" }, { kind: "settings", id: "global", action: "collision" }], materialized_files: 35 };
  }
}

export const DEMO_TOML = `# Resolved Tamma config (builtin < global < repo < local)
autonomy = 75

[switching]
failover_at_pct = 90
auto_return_on_recovery = true

[review]
min_reviewers = 2

[routing]
default = "frontier"
`;

/** A tiny line-oriented TOML checker for the demo (tammad runs the real parser). */
export function validateDemoToml(content: string): unknown {
  const diagnostics: Record<string, unknown>[] = [];
  let section = "";
  content.split("\n").forEach((raw, i) => {
    const line = raw.trim();
    if (!line || line.startsWith("#")) return;
    const sec = /^\[([A-Za-z0-9_.-]+)\]$/.exec(line);
    if (sec) {
      section = sec[1] ?? "";
      return;
    }
    const kv = /^([A-Za-z0-9_-]+)\s*=\s*(.+)$/.exec(line);
    if (!kv) {
      diagnostics.push({ severity: "error", code: "CONFIG.PARSE_ERROR", path: "", message: `expected \`key = value\`, found \`${line.slice(0, 40)}\``, file: "candidate.toml", line: i + 1 });
      return;
    }
    const key = section ? `${section}.${kv[1]}` : (kv[1] ?? "");
    const value = (kv[2] ?? "").trim();
    if (key === "autonomy" && !(Number(value) >= 0 && Number(value) <= 100)) {
      diagnostics.push({ severity: "error", code: "CONFIG.OUT_OF_RANGE", path: key, message: "autonomy must be within 0-100", layer: "local", file: "candidate.toml", line: i + 1 });
    }
    if (key === "switching.failover_at_pct" && !(Number(value) >= 50 && Number(value) <= 100)) {
      diagnostics.push({ severity: "error", code: "CONFIG.OUT_OF_RANGE", path: key, message: "failover_at_pct must be within 50-100", layer: "local", file: "candidate.toml", line: i + 1 });
    }
  });
  return { valid: diagnostics.length === 0, digest: "sha256:candidate", diagnostics, round_trip: true };
}

const PROVENANCE: Record<string, { layer: string; value: unknown }[]> = {
  "config.autonomy": [{layer:"builtin", value:75}],
  autonomy: [
    { layer: "builtin", value: 80 },
    { layer: "global", value: 75 },
  ],
  "switching.failover_at_pct": [{ layer: "builtin", value: 90 }],
  "switching.auto_return_on_recovery": [
    { layer: "builtin", value: false },
    { layer: "repo", value: true },
  ],
  "review.min_reviewers": [
    { layer: "builtin", value: 1 },
    { layer: "repo", value: 2 },
    { layer: "local", value: 2 },
  ],
  "routing.default": [
    { layer: "builtin", value: "balanced" },
    { layer: "global", value: "frontier" },
  ],
};

const MIB = 1024 * 1024;

/** Settings → Storage in demo mode: one of each kind of section. */
function demoStorageReport(): unknown {
  const row = (id: string, kind: string, bytes: number, extra: Record<string, unknown> = {}) => ({ id, kind, bytes, files: 1, durable: false, ...extra });
  const kept = { durable: true };
  return {
    measured_at: "2026-11-28T09:00:00.000Z",
    took_ms: 840,
    total_bytes: 1262 * MIB,
    sections: [
      {
        id: "event_store", status: "measured", kept_forever: true, bytes: 412 * MIB,
        rows: [row("database", "event_database", 412 * MIB, { ...kept, path: "~/.tamma/tamma.db" })],
        detail: {
          events: 184_220,
          growth: { days_7: { cutoff: "2026-11-21T09:00:00Z", events: 9_310, payload_bytes: 21 * MIB }, days_30: { cutoff: "2026-10-29T09:00:00Z", events: 41_877, payload_bytes: 96 * MIB } },
          families: [
            { family: "PROVIDER_RUN", events: 92_004, payload_bytes: 201 * MIB },
            { family: "WORKFLOW", events: 40_118, payload_bytes: 88 * MIB },
            { family: "GIT", events: 22_870, payload_bytes: 31 * MIB },
          ],
        },
      },
      {
        id: "worktrees", status: "measured", kept_forever: false, bytes: 610 * MIB,
        rows: [
          row("worktree:wt-1", "worktree", 402 * MIB, { ...kept, label: "tamma/run-41", group: "TammaDesktop", path: "~/.tamma/worktrees/repo/run-41", note: "run_active" }),
          row("worktree:wt-2", "worktree", 208 * MIB, { label: "tamma/run-38", group: "TammaDesktop", path: "~/.tamma/worktrees/repo/run-38", note: "run_finished", clear_action: "storage.clear.worktree" }),
        ],
      },
      {
        id: "logs", status: "measured", kept_forever: false, bytes: 240 * MIB,
        rows: [
          row("daemon_log", "daemon_log", 9 * MIB, { path: "~/.tamma/logs/tammad.jsonl", clear_action: "storage.clear.logs" }),
          row("old_logs", "old_logs", 231 * MIB, { path: "~/.tamma/logs", clear_action: "storage.clear.logs" }),
        ],
      },
      { id: "context_store", status: "planned", kept_forever: false, bytes: 0, rows: [], detail: { fields: ["live", "archived", "total", "size_cap"] } },
    ],
  };
}

export function demoProvenance(path: string): unknown {
  const chain = PROVENANCE[path] ?? [];
  return { path, found: chain.length > 0, value: chain.at(-1)?.value ?? null, winning_layer: chain.at(-1)?.layer ?? null, leaves: {}, chain };
}
