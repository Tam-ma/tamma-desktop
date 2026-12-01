import { beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../i18n/i18n.svelte";
import type { DaemonOp } from "../ipc/daemon-ops";
import { TransportError } from "../ipc/transport";
import { WORK_ROLE_IDS } from "./roles";
import { NEEDS_RANKING, RolesPrompt, ROLES_PAGE, needsRanking } from "./rolesPrompt.svelte";

const entry = { instance_id: "claude-1", model: "sonnet" };

function view(ranked: boolean) {
  return {
    revision: 4,
    roles: WORK_ROLE_IDS.map((id) => ({ id, routing_roles: [], saved: ranked, entries: ranked ? [entry] : [], rules: null, older_orders: [] })),
    suggested: [entry],
    needs_ranking: !ranked,
  };
}

function setup(roles: () => Promise<unknown>) {
  const ops: DaemonOp[] = [];
  const call = vi.fn(async (op: DaemonOp) => {
    ops.push(op);
    if (op.op === "roles_get") return roles();
    if (op.op === "roles_set") return { revision: 5 };
    throw new Error(`unexpected ${op.op}`);
  });
  const showSettings = vi.fn();
  return { ops, showSettings, prompt: new RolesPrompt({ call }, { showSettings }) };
}

const refusal = () => new TransportError(NEEDS_RANKING, "Choose which accounts do each kind of work in Settings → Providers → Roles.");

beforeEach(() => i18n.setLocale("en"));

describe("The Roles question before work starts", () => {
  it("lets the run start at once when every role has a ranking, asking for the run's project", async () => {
    const { ops, prompt } = setup(async () => view(true));
    expect(await prompt.ensure("shop")).toBe(true);
    expect(prompt.open).toBe(false);
    expect(ops).toEqual([{ op: "roles_get", project_id: "shop" }]);
  });

  it("asks when a role has no ranking, and starts once the suggested order is saved", async () => {
    const { ops, prompt } = setup(async () => view(false));
    const go = prompt.ensure();
    await vi.waitFor(() => expect(prompt.open).toBe(true));
    await prompt.useSuggested();
    expect(await go).toBe(true);
    const set = ops.find((o) => o.op === "roles_set") as Extract<DaemonOp, { op: "roles_set" }>;
    expect(set.expected_revision).toBe(4);
    expect(set.roles.map((r) => r.role)).toEqual([...WORK_ROLE_IDS]);
  });

  it("does not start when the roles cannot be read: it says why and offers Settings", async () => {
    const { showSettings, prompt } = setup(async () => {
      throw new TransportError("DAEMON.UNAVAILABLE", "not reachable");
    });
    const go = prompt.ensure("shop");
    await vi.waitFor(() => expect(prompt.open).toBe(true));
    expect(prompt.view).toBeNull();
    expect(prompt.error).toContain("not reachable");
    // Nothing is saved without a view; the only way forward is the Roles page.
    await prompt.useSuggested();
    expect(prompt.open).toBe(true);
    prompt.chooseInSettings();
    expect(showSettings).toHaveBeenCalledWith("providers", ROLES_PAGE);
    expect(await go).toBe(false);
  });

  it("turns a refused start into the question, for the refused project", async () => {
    const { ops, prompt } = setup(async () => view(false));
    expect(needsRanking(refusal())).toBe(true);
    expect(prompt.handle(refusal(), "shop")).toBe(true);
    await vi.waitFor(() => expect(prompt.open).toBe(true));
    expect(ops[0]).toEqual({ op: "roles_get", project_id: "shop" });
    prompt.dismiss();
    expect(prompt.open).toBe(false);
  });

  it("leaves every other failure to its caller", () => {
    const { ops, prompt } = setup(async () => view(false));
    expect(prompt.handle(new TransportError("DAEMON.CONFLICT", "busy"))).toBe(false);
    expect(prompt.handle(new Error("boom"))).toBe(false);
    expect(prompt.open).toBe(false);
    expect(ops).toEqual([]);
  });
});
