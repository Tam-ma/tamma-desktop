import { describe, expect, it, vi } from "vitest";
import { modelChoices } from "../config/settings-routing";
import {
  accountChoices,
  changedRoles,
  defaultModelOffered,
  deniedByRules,
  effectiveEntries,
  isRole,
  modelOptions,
  parseRolesView,
  reorderByKey,
  setEntryModel,
  suggestedRankings,
  suggestionFor,
  ROLE_IDS,
} from "./roles";
import { RolesPrompt, ROLES_PAGE } from "./rolesPrompt.svelte";

const claude = { instance_id: "claude-1", model: "sonnet" };
const codex = { instance_id: "codex-1", model: "gpt-5" };

function raw(saved: Partial<Record<string, typeof claude[]>>, extra: Record<string, unknown> = {}) {
  return {
    revision: 4,
    roles: ROLE_IDS.map((id) => ({ id, routing_roles: [], saved: id in saved, entries: saved[id] ?? [], rules: null })),
    suggested: [claude, codex],
    needs_ranking: Object.keys(saved).length < ROLE_IDS.length,
    ...extra,
  };
}

describe("roles", () => {
  it("shows only the roles the daemon lists, in the fixed order with the orchestrator first, and drops older or unknown names", () => {
    const view = parseRolesView({
      ...raw({ orchestrator: [claude] }),
      tier: "lite",
      roles: [
        { id: "researcher", saved: true, entries: [codex] },
        { id: "lead", saved: true, entries: [codex] },
        { id: "triager", saved: true, entries: [codex] },
        { id: "pilot", saved: true },
        { id: "orchestrator", saved: true, entries: [claude] },
      ],
    });
    expect(view.roles.map((r) => r.id)).toEqual(["orchestrator", "researcher"]);
    expect(view.tier).toBe("lite");
    expect(view.revision).toBe(4);
    expect(parseRolesView({ roles: [] }).tier).toBeNull();
    expect(parseRolesView({ roles: [], tier: "pro" }).tier).toBeNull();
  });

  it("knows the 15 canonical roles and no older name", () => {
    expect(ROLE_IDS).toEqual([
      "orchestrator", "product_owner", "developer", "devops", "sre", "tester", "architect", "reviewer",
      "pentester", "tech_writer", "ux_designer", "researcher", "dba", "scrum_master", "support",
    ]);
    for (const old of ["chat", "lead", "writer", "triager", "planner", "security", "implementer"]) expect(isRole(old), old).toBe(false);
  });

  it("moves an entry with the arrow keys, Home and End", () => {
    const list = ["a", "b", "c"];
    expect(reorderByKey(list, 2, "ArrowUp")).toEqual({ list: ["a", "c", "b"], index: 1 });
    expect(reorderByKey(list, 0, "ArrowDown")).toEqual({ list: ["b", "a", "c"], index: 1 });
    expect(reorderByKey(list, 2, "Home")).toEqual({ list: ["c", "a", "b"], index: 0 });
    expect(reorderByKey(list, 0, "End")).toEqual({ list: ["b", "c", "a"], index: 2 });
    expect(reorderByKey(list, 0, "ArrowUp")).toBeNull();
    expect(reorderByKey(list, 1, "Enter")).toBeNull();
  });

  it("applies a role's allow and deny rules exactly as the routing does", () => {
    const choice = { instance_id: "claude-1", vendor: "anthropic", provider: "claude", model: "sonnet" };
    expect(deniedByRules(null, choice)).toBe(false);
    expect(deniedByRules({ allow: [], deny: ["claude/sonnet"] }, choice)).toBe(true);
    expect(deniedByRules({ allow: [], deny: ["anthropic/sonnet"] }, choice)).toBe(true);
    expect(deniedByRules({ allow: ["openai"], deny: [] }, choice)).toBe(true);
    expect(deniedByRules({ allow: ["anthropic"], deny: [] }, choice)).toBe(false);
    // One account only.
    expect(deniedByRules({ allow: [], deny: ["claude/sonnet#claude-2"] }, choice)).toBe(false);
    expect(deniedByRules({ allow: [], deny: ["claude/sonnet#CLAUDE-1"] }, choice)).toBe(true);
    // The account's default model cannot be checked against a model rule: kept out.
    const byDefault = { ...choice, model: "" };
    expect(deniedByRules({ allow: ["claude/sonnet"], deny: [] }, byDefault)).toBe(true);
    expect(deniedByRules({ allow: [], deny: ["claude/opus"] }, byDefault)).toBe(true);
    expect(deniedByRules({ allow: ["claude"], deny: [] }, byDefault)).toBe(false);
    // Model ids that already name their provider.
    const routed = { instance_id: "router-1", vendor: "openrouter", provider: "openrouter", model: "openai/gpt-5" };
    expect(deniedByRules({ allow: ["openai"], deny: [] }, routed)).toBe(false);
    expect(deniedByRules({ allow: [], deny: ["openai/gpt-5"] }, routed)).toBe(true);
    expect(deniedByRules({ allow: ["anthropic"], deny: [] }, routed)).toBe(true);
  });

  it("keeps an unsaved role's shown order saveable, and changed rules travel with their role", () => {
    const view = parseRolesView({
      ...raw({ orchestrator: [claude] }),
      roles: ROLE_IDS.map((id) =>
        id === "developer"
          ? { id, saved: false, entries: [codex], rules: { allow: ["openai"], deny: [] } }
          : { id, saved: id === "orchestrator", entries: id === "orchestrator" ? [claude] : [], rules: null },
      ),
    });
    const developer = view.roles.find((r) => r.id === "developer")!;
    // The order the daemon shows for it is what the page shows (not the suggestion).
    expect(effectiveEntries(developer, view.suggested)).toEqual([codex]);
    // It can be saved as is.
    expect(changedRoles(view, { orchestrator: [claude], developer: [codex] })).toEqual([{ role: "developer", entries: [codex] }]);
    // Accepting the suggestion keeps the order already shown for it.
    expect(suggestedRankings(view).find((r) => r.role === "developer")!.entries).toEqual([codex]);
    // Rules alone change: the ranking is sent as shown, with the new rules.
    const saved = parseRolesView(raw({ orchestrator: [claude], developer: [codex] }));
    expect(changedRoles(saved, { orchestrator: [claude], developer: [codex] }, { developer: { allow: [], deny: ["claude"] } })).toEqual([
      { role: "developer", entries: [codex], rules: { allow: [], deny: ["claude"] } },
    ]);
  });

  it("suggests the orchestrator-first order only for roles without one, and saves only what changed", () => {
    const view = parseRolesView(raw({ orchestrator: [claude], developer: [codex, claude] }));
    expect(view.needsRanking).toBe(true);
    const suggested = suggestedRankings(view);
    expect(suggested.map((r) => r.role)).toEqual(ROLE_IDS.filter((id) => id !== "orchestrator" && id !== "developer"));
    expect(suggested[0]!.entries).toEqual([claude, codex]);
    expect(changedRoles(view, { orchestrator: [claude], developer: [codex, claude] })).toEqual([]);
    expect(changedRoles(view, { orchestrator: [claude], developer: [claude, codex] })).toEqual([{ role: "developer", entries: [claude, codex] }]);
  });
});

describe("suggestions per role", () => {
  const opus = { instance_id: "claude-1", model: "opus" };

  it("reads each role's suggestion, and falls back to the signed-in order without one", () => {
    const view = parseRolesView(
      raw({}, { suggested_by_role: { developer: { entries: [opus, claude], specific: true, label: "Opus 5.5", reason: "Close behind" }, pilot: { entries: [codex] } } }),
    );
    expect(suggestionFor(view, "developer")).toEqual({ entries: [opus, claude], specific: true, label: "Opus 5.5", reason: "Close behind" });
    expect(suggestionFor(view, "tester")).toEqual({ entries: [claude, codex], specific: false, label: null, reason: null });
    expect(Object.keys(view.suggestedByRole)).toEqual(["developer"]);
  });

  it("saves each unset role's own suggestion and never a saved role", () => {
    const view = parseRolesView(raw({ developer: [codex] }, { suggested_by_role: Object.fromEntries(ROLE_IDS.map((id) => [id, { entries: [opus], specific: true }])) }));
    const rankings = suggestedRankings(view);
    expect(rankings.map((r) => r.role)).toEqual(ROLE_IDS.filter((id) => id !== "developer"));
    expect(rankings.every((r) => r.entries[0]!.model === "opus")).toBe(true);
  });
});

describe("an entry's model", () => {
  const choices = modelChoices({
    accounts: [
      { instance_id: "claude-1", driver: "claudeAgent", vendor: "anthropic", account: "work", billing: "subscription", models: ["sonnet", "opus"] },
      { instance_id: "codex-1", driver: "codex", vendor: "openai", account: "home", models: ["gpt-5"] },
    ],
  });

  it("changes in place, keeping the position and the account; an empty model is the account's default", () => {
    const list = [codex, claude, { instance_id: "codex-1", model: "" }];
    expect(setEntryModel(list, 1, "opus")).toEqual([codex, { instance_id: "claude-1", model: "opus" }, list[2]]);
    expect(setEntryModel(list, 1, "")).toEqual([codex, { instance_id: "claude-1", model: "" }, list[2]]);
    expect(list[1]).toEqual(claude);
  });

  it("offers the account's own models that the list does not already use, keeping the current one", () => {
    const list = [claude, { instance_id: "claude-1", model: "opus" }];
    expect(modelOptions("claude-1", choices, list, "sonnet")).toEqual(["sonnet"]);
    expect(modelOptions("claude-1", choices, [], undefined)).toEqual(["sonnet", "opus"]);
    expect(modelOptions("claude-1", choices, [{ instance_id: "claude-1", model: "retired" }], "retired")).toEqual(["retired", "sonnet", "opus"]);
    expect(modelOptions("claude-1", choices)).not.toContain("");
  });

  it("offers the default model only on an account that has one, once per list", () => {
    const list = [claude];
    expect(defaultModelOffered("claude-1", choices, list)).toBe(true);
    expect(defaultModelOffered("claude-1", choices, [{ instance_id: "claude-1", model: "" }])).toBe(false);
    expect(defaultModelOffered("claude-1", choices, [{ instance_id: "claude-1", model: "" }], "")).toBe(true);
    // An API-key account has no default model to fall back to.
    expect(defaultModelOffered("codex-1", choices, [])).toBe(false);
    expect(accountChoices(choices)).toEqual([
      { instance_id: "claude-1", label: "Claude (work)" },
      { instance_id: "codex-1", label: "Codex (home)" },
    ]);
  });
});

describe("the first-run question", () => {
  const ui = () => ({ showSettings: vi.fn(), notice: null });

  it("lets the run start when every role has an order", async () => {
    const call = vi.fn().mockResolvedValue(raw(Object.fromEntries(ROLE_IDS.map((id) => [id, [claude]]))));
    const prompt = new RolesPrompt({ call }, ui());
    await expect(prompt.ensure()).resolves.toBe(true);
    expect(prompt.open).toBe(false);
  });

  it("asks when no order is saved, and saves the suggested order only when accepted", async () => {
    const call = vi.fn().mockResolvedValueOnce(raw({})).mockResolvedValueOnce({ revision: 5 });
    const prompt = new RolesPrompt({ call }, ui());
    const answer = prompt.ensure();
    await vi.waitFor(() => expect(prompt.open).toBe(true));
    expect(call).toHaveBeenCalledTimes(1);
    await prompt.useSuggested();
    await expect(answer).resolves.toBe(true);
    const op = call.mock.calls[1]![0];
    expect(op.op).toBe("roles_set");
    expect(op.expected_revision).toBe(4);
    expect(op.roles).toHaveLength(ROLE_IDS.length);
    expect(op.roles[0]).toEqual({ role: "orchestrator", entries: [claude, codex] });
  });

  it("choosing in Settings opens Roles and holds the run; nothing is saved", async () => {
    const call = vi.fn().mockResolvedValue(raw({}));
    const nav = ui();
    const prompt = new RolesPrompt({ call }, nav);
    const answer = prompt.ensure();
    await vi.waitFor(() => expect(prompt.open).toBe(true));
    prompt.chooseInSettings();
    await expect(answer).resolves.toBe(false);
    expect(nav.showSettings).toHaveBeenCalledWith("ai-accounts", ROLES_PAGE);
    expect(call).toHaveBeenCalledTimes(1);
  });
});
