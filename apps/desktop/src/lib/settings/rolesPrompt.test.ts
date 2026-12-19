import { beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../i18n/i18n.svelte";
import type { DaemonOp } from "../ipc/daemon-ops";
import { TransportError } from "../ipc/transport";
import { ROLE_IDS } from "./roles";
import { NEEDS_RANKING, RolesPrompt, ROLES_PAGE, needsRanking } from "./rolesPrompt.svelte";

const entry = { instance_id: "claude-1", model: "sonnet" };

function view(ranked: boolean) {
  return {
    revision: 4,
    roles: ROLE_IDS.map((id) => ({ id, routing_roles: [], saved: ranked, entries: ranked ? [entry] : [], rules: null })),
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
  return { ops, showSettings, prompt: new RolesPrompt({ call }, { showSettings, notice: null }) };
}

const refusal = () => new TransportError(NEEDS_RANKING, "Choose which accounts do each kind of work in Settings → AI accounts → Roles.");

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
    expect(set.roles.map((r) => r.role)).toEqual([...ROLE_IDS]);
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
    expect(showSettings).toHaveBeenCalledWith("ai-accounts", ROLES_PAGE);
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

describe("The note after an upgrade set up new roles", () => {
  const setUp = { ...view(true), setup_notice: ["developer", "reviewer", "ux_designer"] };

  function announcer(raw: unknown, store = new Map<string, string>()) {
    const ui = { showSettings: vi.fn(), notice: null as { level: "info" | "error"; message: string } | null };
    const seen = { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => void store.set(k, v) };
    const prompt = new RolesPrompt({ call: vi.fn().mockResolvedValue(raw) }, ui, seen);
    return { ui, prompt, store };
  }

  it("says once that the new roles came from the person's choices, pointing to Roles", async () => {
    const { ui, prompt, store } = announcer(setUp);
    await prompt.announceSetup();
    expect(ui.notice).toEqual({ level: "info", message: "We set up the new roles from your existing choices; review them in Roles." });
    // The same setup is never announced twice on this computer.
    const again = announcer(setUp, store);
    await again.prompt.announceSetup();
    expect(again.ui.notice).toBeNull();
  });

  it("says once that older steps' orders were merged into one role, pointing to Roles", async () => {
    const merged = { ...view(true), merged: [{ role: "developer", project: null, orders: [{ from: "implementer", entries: [entry] }, { from: "debugger", entries: [entry] }] }] };
    const { ui, prompt, store } = announcer(merged);
    await prompt.announceSetup();
    expect(ui.notice).toEqual({ level: "info", message: "We merged older steps' orders into one ranking for: Developer. Check them in Roles." });
    const again = announcer(merged, store);
    await again.prompt.announceSetup();
    expect(again.ui.notice).toBeNull();
  });

  it("says once that a project's own order is no longer used when no role was set up", async () => {
    const { ui, prompt, store } = announcer({ ...view(true), setup_unused_projects: ["shop"] });
    await prompt.announceSetup();
    expect(ui.notice).toEqual({ level: "info", message: "Some projects had their own order of accounts for all their work. The roles now decide; review them in Roles." });
    const again = announcer({ ...view(true), setup_unused_projects: ["shop"] }, store);
    await again.prompt.announceSetup();
    expect(again.ui.notice).toBeNull();
  });

  it("says both when roles were set up and a project's own order is no longer used", async () => {
    const { ui, prompt } = announcer({ ...setUp, setup_unused_projects: ["shop"] });
    await prompt.announceSetup();
    expect(ui.notice).toEqual({
      level: "info",
      message:
        "We set up the new roles from your existing choices; review them in Roles. Some projects had their own order of accounts for all their work. The roles now decide; review them in Roles.",
    });
  });

  it("says nothing when no role was set up, or when the roles cannot be read", async () => {
    const quiet = announcer(view(true));
    await quiet.prompt.announceSetup();
    expect(quiet.ui.notice).toBeNull();
    const ui = { showSettings: vi.fn(), notice: null };
    const failing = new RolesPrompt({ call: vi.fn().mockRejectedValue(new Error("offline")) }, ui, null);
    await failing.announceSetup();
    expect(ui.notice).toBeNull();
  });
  it("says once that a signed-in account was added as the last fallback, with a link to Roles", async () => {
    const appended = { ...view(true), revision: 9, appended: [{ instance_id: "hamza", account: "hamza", work_roles: [...ROLE_IDS], revision: 9 }] };
    const { ui, prompt, store } = announcer(appended);
    await prompt.announceSetup();
    expect(ui.notice).toMatchObject({ level: "info", message: "Added hamza as the last fallback in 15 roles.", action: { label: "Open Roles" } });
    (ui.notice as unknown as { action: { run: () => void } }).action.run();
    expect(ui.showSettings).toHaveBeenCalledWith("ai-accounts", ROLES_PAGE);
    // Once per append on this computer.
    const again = announcer(appended, store);
    await again.prompt.announceSetup();
    expect(again.ui.notice).toBeNull();
    // A later append is announced; one role reads in the singular.
    const later = announcer({ ...appended, appended: [...appended.appended, { instance_id: "codex", account: "Codex (home)", work_roles: ["developer"], revision: 11 }] }, store);
    await later.prompt.announceSetup();
    expect(later.ui.notice).toMatchObject({ message: "Added Codex (home) as the last fallback in 1 role." });
  });
});
