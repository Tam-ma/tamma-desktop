import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { ROLE_IDS } from "../../settings/roles";
import { daemon } from "../../stores/daemon.svelte";
import { rolesPrompt } from "../../stores/rolesPrompt.svelte";
import RolesPanel from "../settings/RolesPanel.svelte";
import RolesPromptDialog from "../settings/RolesPrompt.svelte";

const claude = { instance_id: "claude-1", model: "sonnet" };
const opus = { instance_id: "claude-1", model: "opus" };
const codex = { instance_id: "codex-1", model: "gpt-5" };

const accounts = {
  accounts: [
    {
      instance_id: "claude-1", driver: "claudeAgent", vendor: "anthropic", account: "work", billing: "subscription", models: ["sonnet", "opus"], default_model: "opus",
      model_prices: { sonnet: { model: "claude-sonnet-5-5", input: 2, output: 10 }, opus: { model: "claude-opus-5-5", input: 4, output: 20 } },
    },
    { instance_id: "codex-1", driver: "codex", vendor: "openai", account: "home", billing: "api", models: ["gpt-5"], model_prices: {} },
  ],
};

function rolesView(saved: Partial<Record<string, (typeof claude)[]>>, rules: Record<string, unknown> = {}) {
  return {
    revision: 7,
    roles: ROLE_IDS.map((id) => ({ id, routing_roles: [], saved: id in saved, entries: saved[id] ?? [], rules: rules[id] ?? null })),
    suggested: [claude, codex],
    needs_ranking: Object.keys(saved).length < ROLE_IDS.length,
  };
}

function serve(view: unknown) {
  const ops: DaemonOp[] = [];
  vi.spyOn(daemon, "call").mockImplementation(async (op: DaemonOp) => {
    ops.push(op);
    if (op.op === "roles_get") return view;
    if (op.op === "provider_account_list") return accounts;
    if (op.op === "roles_set") return { revision: 8 };
    throw new Error(`unexpected ${op.op}`);
  });
  return ops;
}

beforeEach(() => {
  i18n.setExperimental([]);
  i18n.setLocale("en");
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("Settings → AI accounts → Roles", () => {
  it("shows a card for each role the tier's flows use and none for the others", async () => {
    // Local tier today: 11 of the 15 roles (no sre, dba, scrum_master or support).
    const shown = ["orchestrator", "product_owner", "developer", "devops", "tester", "architect", "reviewer", "pentester", "tech_writer", "ux_designer", "researcher"];
    const all = rolesView(Object.fromEntries(ROLE_IDS.map((id) => [id, [claude]])));
    const ops = serve({ ...all, tier: "local", needs_ranking: false, roles: all.roles.filter((r) => shown.includes(r.id)) });
    render(RolesPanel);
    await screen.findByTestId("role-orchestrator");
    const cards = screen.getAllByTestId(/^role-[a-z_]+$/).map((c) => c.getAttribute("data-testid")).filter((id) => id !== "role-entry");
    expect(cards).toEqual(shown.map((id) => `role-${id}`));
    expect(ops.some((o) => o.op === "roles_set")).toBe(false);
  });

  it("asks for an order when none is saved and offers the orchestrator account first", async () => {
    const ops = serve(rolesView({}));
    render(RolesPanel);
    expect(await screen.findByTestId("roles-needs-ranking")).toHaveTextContent("Some kinds of work have no accounts in order yet.");
    const cards = screen.getAllByTestId(/^role-[a-z_]+$/);
    expect(cards[0]).toHaveAttribute("data-testid", "role-orchestrator");
    const chat = within(screen.getByTestId("role-orchestrator"));
    expect(chat.getAllByTestId("role-entry")[0]).toHaveAttribute("aria-label", expect.stringContaining("sonnet"));
    expect(screen.getByTestId("role-orchestrator-unset")).toBeInTheDocument();
    // Nothing is saved until the person says so.
    expect(ops.some((o) => o.op === "roles_set")).toBe(false);
    await fireEvent.click(screen.getByRole("button", { name: "Use all suggestions" }));
    await vi.waitFor(() => expect(ops.some((o) => o.op === "roles_set")).toBe(true));
    const set = ops.find((o) => o.op === "roles_set") as Extract<DaemonOp, { op: "roles_set" }>;
    expect(set.expected_revision).toBe(7);
    expect(set.roles.map((r) => r.role)).toEqual([...ROLE_IDS]);
    expect(set.roles[0]!.entries).toEqual([claude, codex]);
  });

  it("notes the roles an upgrade set up from the person's choices, until they save", async () => {
    const ranked = Object.fromEntries(ROLE_IDS.map((id) => [id, [claude]]));
    const ops = serve({ ...rolesView(ranked), setup_notice: ["developer", "ux_designer"] });
    render(RolesPanel);
    const note = await screen.findByTestId("roles-setup-notice");
    expect(note).toHaveTextContent("Set up from your existing choices");
    expect(note).toHaveTextContent("UX designer");
    expect(screen.queryByTestId("roles-needs-ranking")).toBeNull();
    expect(screen.queryByTestId("roles-unused-project-orders")).toBeNull();
    // Every role is saved, yet Save keeps the set-up roles (which retires the note).
    const save = screen.getByTestId("roles-save");
    expect(save).toBeEnabled();
    await fireEvent.click(save);
    await vi.waitFor(() => expect(ops.some((o) => o.op === "roles_set")).toBe(true));
    const set = ops.find((o) => o.op === "roles_set") as Extract<DaemonOp, { op: "roles_set" }>;
    expect(set.roles).toEqual([
      { role: "developer", entries: [claude] },
      { role: "ux_designer", entries: [claude] },
    ]);
  });

  it("shows each older step's order an upgrade merged into one role, until they save", async () => {
    const ranked = Object.fromEntries(ROLE_IDS.map((id) => [id, [claude, codex]]));
    const merged = [
      {
        role: "developer",
        project: null,
        orders: [
          { from: "implementer", entries: [claude, codex] },
          { from: "debugger", entries: [codex, claude] },
        ],
      },
    ];
    const ops = serve({ ...rolesView(ranked), needs_ranking: false, merged });
    render(RolesPanel);
    const note = await screen.findByTestId("roles-merged-notice");
    expect(note).toHaveTextContent("We merged 2 step orders into Developer.");
    expect(note).toHaveTextContent("a limit set on any of them still holds");
    expect(note).toHaveTextContent("Before, implementer: Claude (work) → Codex (home)");
    expect(note).toHaveTextContent("Before, debugger: Codex (home) → Claude (work)");
    // Saving keeps the merged ranking (which retires the note).
    const save = screen.getByTestId("roles-save");
    expect(save).toBeEnabled();
    await fireEvent.click(save);
    await vi.waitFor(() => expect(ops.some((o) => o.op === "roles_set")).toBe(true));
    const set = ops.find((o) => o.op === "roles_set") as Extract<DaemonOp, { op: "roles_set" }>;
    expect(set.roles).toEqual([{ role: "developer", entries: [claude, codex] }]);
  });

  it("names the project of a merged ranking, in Arabic too", async () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    const ranked = Object.fromEntries(ROLE_IDS.map((id) => [id, [claude]]));
    const merged = [{ role: "developer", project: "shop", orders: [{ from: "implementer", entries: [claude] }, { from: "repairer", entries: [claude] }] }];
    serve({ ...rolesView(ranked), needs_ranking: false, merged });
    render(RolesPanel);
    const note = await screen.findByTestId("roles-merged-notice");
    expect(note).toHaveTextContent("دمجنا 2 ترتيبات خطوات");
    expect(note).toHaveTextContent("shop");
  });

  it("notes the projects whose own order the upgrade left unused, until they save", async () => {
    const ranked = Object.fromEntries(ROLE_IDS.map((id) => [id, [claude]]));
    const ops = serve({ ...rolesView(ranked), setup_unused_projects: ["shop", "blog"] });
    render(RolesPanel);
    const note = await screen.findByTestId("roles-unused-project-orders");
    expect(note).toHaveTextContent("shop · blog");
    expect(note).toHaveTextContent("no longer used");
    expect(screen.queryByTestId("roles-setup-notice")).toBeNull();
    // Saving the roles as they are confirms them for every project and hides the note.
    const save = screen.getByTestId("roles-save");
    expect(save).toBeEnabled();
    await fireEvent.click(save);
    await vi.waitFor(() => expect(ops.some((o) => o.op === "roles_set")).toBe(true));
    const set = ops.find((o) => o.op === "roles_set") as Extract<DaemonOp, { op: "roles_set" }>;
    expect(set.roles.map((r) => r.role)).toEqual([...ROLE_IDS]);
  });

  it("reorders with the keyboard, announces the move and saves the new order", async () => {
    const ranked = Object.fromEntries(ROLE_IDS.map((id) => [id, [claude]]));
    const ops = serve(rolesView({ ...ranked, developer: [claude, opus, codex] }));
    render(RolesPanel);
    const developer = within(await screen.findByTestId("role-developer"));
    expect(screen.queryByTestId("roles-needs-ranking")).toBeNull();
    const save = screen.getByTestId("roles-save");
    expect(save).toBeDisabled();

    await fireEvent.keyDown(developer.getAllByTestId("role-entry")[2]!, { key: "Home" });
    await vi.waitFor(() => expect(developer.getAllByTestId("role-entry")[0]).toHaveAttribute("aria-label", expect.stringContaining("gpt-5")));
    expect(document.activeElement).toBe(developer.getAllByTestId("role-entry")[0]);
    expect(screen.getByTestId("roles-announcement")).toHaveTextContent("moved to position 1 of 3");
    await fireEvent.keyDown(developer.getAllByTestId("role-entry")[0]!, { key: "ArrowDown" });

    await fireEvent.click(save);
    await vi.waitFor(() => expect(ops.some((o) => o.op === "roles_set")).toBe(true));
    const set = ops.find((o) => o.op === "roles_set") as Extract<DaemonOp, { op: "roles_set" }>;
    expect(set.roles).toEqual([{ role: "developer", entries: [claude, codex, opus] }]);
  });

  it("shows a role's allow and deny rules and the reviewer rule", async () => {
    const ranked = Object.fromEntries(ROLE_IDS.map((id) => [id, [claude, codex]]));
    serve(rolesView(ranked, { reviewer: { allow: [], deny: ["openai"] } }));
    render(RolesPanel);
    const reviewer = within(await screen.findByTestId("role-reviewer"));
    expect(screen.getByTestId("role-reviewer-rules")).toHaveTextContent("Never: openai");
    expect(reviewer.getByText(/The reviewer is never the author/)).toBeInTheDocument();
    expect(reviewer.getByText("Not allowed by this role’s rules")).toBeInTheDocument();
    expect(screen.getByTestId("role-developer-rules")).not.toHaveTextContent(/Only:|Never:/);
  });

  it("edits a role's rules inline and saves them with the role's order", async () => {
    const ranked = Object.fromEntries(ROLE_IDS.map((id) => [id, [claude, codex]]));
    const ops = serve(rolesView(ranked));
    render(RolesPanel);
    const developer = within(await screen.findByTestId("role-developer"));
    const edit = screen.getByTestId("role-developer-edit-rules");
    expect(edit).toHaveAttribute("aria-expanded", "false");
    expect(edit).toHaveAccessibleName("Edit rules for Developer");
    await fireEvent.click(edit);
    expect(edit).toHaveAttribute("aria-expanded", "true");
    const editor = within(screen.getByTestId("role-developer-rules-editor"));
    expect(editor.getByText("No rules: any account in the list can do this work.")).toBeInTheDocument();

    const never = editor.getByRole("combobox", { name: "Add a rule to “Never” for Developer" });
    const openai = within(never).getAllByRole("option").find((o) => /^(openai|codex)$/.test((o as HTMLOptionElement).value))! as HTMLOptionElement;
    await fireEvent.change(never, { target: { value: openai.value } });
    expect(screen.getByTestId("role-developer-rules")).toHaveTextContent(`Never: ${openai.value}`);
    expect(developer.getByText("Not allowed by this role’s rules")).toBeInTheDocument();

    await fireEvent.click(screen.getByTestId("roles-save"));
    await vi.waitFor(() => expect(ops.some((o) => o.op === "roles_set")).toBe(true));
    const set = ops.find((o) => o.op === "roles_set") as Extract<DaemonOp, { op: "roles_set" }>;
    expect(set.roles).toEqual([{ role: "developer", entries: [claude, codex], rules: { allow: [], deny: [openai.value] } }]);
  });

  it("keys pressed on an entry's buttons never reorder the list", async () => {
    const ranked = Object.fromEntries(ROLE_IDS.map((id) => [id, [claude, codex]]));
    serve(rolesView(ranked));
    render(RolesPanel);
    const developer = within(await screen.findByTestId("role-developer"));
    const remove = developer.getAllByRole("button", { name: /^Remove / })[1]!;
    await fireEvent.keyDown(remove, { key: "Home" });
    await fireEvent.keyDown(remove, { key: "ArrowUp" });
    expect(developer.getAllByTestId("role-entry")[0]).toHaveAttribute("aria-label", expect.stringContaining("sonnet"));
    expect(screen.getByTestId("roles-save")).toBeDisabled();
  });
  it("names every role card and says in one line what that role does; the orchestrator shows as Orchestrator", async () => {
    serve(rolesView(Object.fromEntries(ROLE_IDS.map((id) => [id, [claude]]))));
    render(RolesPanel);
    await screen.findByTestId("role-orchestrator");
    for (const id of ROLE_IDS) {
      expect(screen.getByTestId(`role-${id}-name`).textContent?.trim(), id).toBeTruthy();
      const description = screen.getByTestId(`role-${id}-description`).textContent?.trim() ?? "";
      expect(description.length, `${id} has a description`).toBeGreaterThan(10);
      expect(description, `${id} has its own description`).not.toBe(screen.getByTestId(`role-${id}-name`).textContent?.trim());
    }
    expect(screen.getByTestId("role-orchestrator-name")).toHaveTextContent(/^Orchestrator$/);
    expect(screen.getByTestId("role-orchestrator-description")).toHaveTextContent("The agent you talk to; plans, starts workflows and hands work to the other roles.");
  });

  it("changes an entry's model in place: same position, same account", async () => {
    const ranked = Object.fromEntries(ROLE_IDS.map((id) => [id, [claude]]));
    const ops = serve(rolesView({ ...ranked, developer: [codex, claude] }));
    render(RolesPanel);
    const developer = within(await screen.findByTestId("role-developer"));
    const picker = developer.getAllByTestId("role-entry-model")[1]! as HTMLSelectElement;
    expect(picker).toHaveAccessibleName("Model for Claude (work)");
    // The account's models plus its default; nothing from another account.
    // Each with its cost mark; the default model is priced as the model it stands for (opus).
    expect(within(picker).getAllByRole("option").map((o) => o.textContent)).toEqual(["Default model $$", "sonnet $$", "opus $$"]);
    expect(within(picker).getByRole("option", { name: "opus $$" })).toHaveAttribute("title", expect.stringContaining("$4 in / $20 out per million tokens"));
    expect(within(picker).getByRole("option", { name: "opus $$" })).toHaveAttribute("title", expect.stringContaining("relative quota use"));
    // An API-key account has no default model to offer; gpt-5 has no known price, so no mark.
    const gpt = developer.getAllByTestId("role-entry-model")[0]!;
    expect(within(gpt).getAllByRole("option").map((o) => o.textContent)).toEqual(["gpt-5"]);
    expect(gpt).toHaveAttribute("title", "price unknown");
    expect(picker.value).toBe("m:sonnet");

    await fireEvent.change(picker, { target: { value: "m:opus" } });
    const entries = developer.getAllByTestId("role-entry");
    expect(entries).toHaveLength(2);
    expect(entries[0]).toHaveAttribute("aria-label", expect.stringContaining("gpt-5"));
    expect(entries[1]).toHaveAttribute("aria-label", "2. Claude (work) · opus");
    expect(screen.getByTestId("roles-announcement")).toHaveTextContent("Claude (work) now uses opus.");
    await vi.waitFor(() => expect(document.activeElement).toBe(developer.getAllByTestId("role-entry-model")[1]));

    await fireEvent.click(screen.getByTestId("roles-save"));
    await vi.waitFor(() => expect(ops.some((o) => o.op === "roles_set")).toBe(true));
    const set = ops.find((o) => o.op === "roles_set") as Extract<DaemonOp, { op: "roles_set" }>;
    expect(set.roles).toEqual([{ role: "developer", entries: [codex, opus] }]);
  });

  it("\"Default model\" clears the entry's model, and a model another entry uses is not offered", async () => {
    const ranked = Object.fromEntries(ROLE_IDS.map((id) => [id, [claude]]));
    const ops = serve(rolesView({ ...ranked, reviewer: [opus, codex, claude] }));
    render(RolesPanel);
    const reviewer = within(await screen.findByTestId("role-reviewer"));
    const picker = reviewer.getAllByTestId("role-entry-model")[0]! as HTMLSelectElement;
    expect(within(picker).getAllByRole("option").map((o) => o.textContent)).toEqual(["Default model $$", "opus $$"]);

    await fireEvent.change(picker, { target: { value: "m:" } });
    expect(reviewer.getAllByTestId("role-entry")[0]).toHaveAttribute("aria-label", "1. Claude (work) · default model");
    await fireEvent.click(screen.getByTestId("roles-save"));
    await vi.waitFor(() => expect(ops.some((o) => o.op === "roles_set")).toBe(true));
    const set = ops.find((o) => o.op === "roles_set") as Extract<DaemonOp, { op: "roles_set" }>;
    expect(set.roles).toEqual([{ role: "reviewer", entries: [{ instance_id: "claude-1", model: "" }, codex, claude] }]);
  });

  it("the Add button asks for the account, then its model, and adds the entry at the end", async () => {
    const ranked = Object.fromEntries(ROLE_IDS.map((id) => [id, [claude]]));
    const ops = serve(rolesView({ ...ranked, tester: [claude] }));
    render(RolesPanel);
    const tester = within(await screen.findByTestId("role-tester"));
    const add = tester.getByRole("button", { name: "Add account or model to Tester" });
    expect(add).toHaveTextContent("Add account or model");
    expect(tester.queryByTestId("role-tester-add-model")).toBeNull();

    await fireEvent.click(add);
    const account = await tester.findByRole("combobox", { name: "Choose an account to add to Tester" });
    await vi.waitFor(() => expect(document.activeElement).toBe(account));
    expect(tester.queryByTestId("role-tester-add-model")).toBeNull();
    await fireEvent.change(account, { target: { value: "codex-1" } });
    const model = tester.getByRole("combobox", { name: "Choose a model of Codex (home) to add to Tester" });
    expect(within(model).getAllByRole("option").map((o) => o.textContent)).toEqual(["Model", "gpt-5"]);
    await fireEvent.change(model, { target: { value: "m:gpt-5" } });

    expect(tester.queryByTestId("role-tester-adder")).toBeNull();
    const entries = tester.getAllByTestId("role-entry");
    expect(entries.map((e) => e.getAttribute("aria-label"))).toEqual(["1. Claude (work) · sonnet", "2. Codex (home) · gpt-5"]);
    expect(screen.getByTestId("roles-announcement")).toHaveTextContent("Codex (home) · gpt-5 added at position 2.");

    await fireEvent.click(screen.getByTestId("roles-save"));
    await vi.waitFor(() => expect(ops.some((o) => o.op === "roles_set")).toBe(true));
    const set = ops.find((o) => o.op === "roles_set") as Extract<DaemonOp, { op: "roles_set" }>;
    expect(set.roles).toEqual([{ role: "tester", entries: [claude, codex] }]);
  });

  it("Escape closes the Add picker without adding anything", async () => {
    const ranked = Object.fromEntries(ROLE_IDS.map((id) => [id, [claude]]));
    serve(rolesView(ranked));
    render(RolesPanel);
    const writer = within(await screen.findByTestId("role-tech_writer"));
    await fireEvent.click(writer.getByTestId("role-tech_writer-add"));
    await fireEvent.keyDown(writer.getByTestId("role-tech_writer-add-account"), { key: "Escape" });
    expect(writer.queryByTestId("role-tech_writer-adder")).toBeNull();
    expect(writer.getAllByTestId("role-entry")).toHaveLength(1);
    await vi.waitFor(() => expect(document.activeElement).toBe(writer.getByTestId("role-tech_writer-add")));
    expect(screen.getByTestId("roles-save")).toBeDisabled();
  });
  it("shows each role's suggestion with its cost mark and reason; Use puts it in the list to save", async () => {
    const ranked = Object.fromEntries(ROLE_IDS.map((id) => [id, [claude]]));
    const ops = serve({
      ...rolesView({ ...ranked, developer: [codex] }),
      suggested_by_role: {
        developer: { entries: [opus, claude], specific: true, family: "opus-5.5", label: "Opus 5.5", reason: "Close behind Fable 5.2 at half the price" },
        reviewer: { entries: [codex], specific: false, family: null, label: null, reason: null },
      },
    });
    render(RolesPanel);
    const developer = within(await screen.findByTestId("role-developer"));
    const row = screen.getByTestId("role-developer-suggestion");
    expect(row).toHaveTextContent("Opus 5.5 · Claude (work) · $$ — Close behind Fable 5.2 at half the price");
    expect(within(row).getByTestId("cost-mark")).toHaveAttribute("title", expect.stringContaining("$4 in / $20 out per million tokens"));
    expect(screen.getByTestId("role-reviewer-suggestion")).toHaveTextContent("no specific suggestion · Codex (home) · gpt-5");

    // The saved ranking is shown as saved; nothing changes until Use.
    expect(developer.getAllByTestId("role-entry").map((e) => e.getAttribute("aria-label"))).toEqual(["1. Codex (home) · gpt-5"]);
    await fireEvent.click(screen.getByRole("button", { name: "Use the suggestion for Developer" }));
    expect(developer.getAllByTestId("role-entry").map((e) => e.getAttribute("aria-label"))).toEqual(["1. Claude (work) · opus", "2. Claude (work) · sonnet"]);
    expect(screen.getByTestId("role-developer-use-suggestion")).toBeDisabled();
    expect(ops.some((o) => o.op === "roles_set")).toBe(false);

    await fireEvent.click(screen.getByTestId("roles-save"));
    await vi.waitFor(() => expect(ops.some((o) => o.op === "roles_set")).toBe(true));
    const set = ops.find((o) => o.op === "roles_set") as Extract<DaemonOp, { op: "roles_set" }>;
    expect(set.roles).toEqual([{ role: "developer", entries: [opus, claude] }]);
  });

  it("Use all suggestions fills only the roles without a saved ranking", async () => {
    const saved = { developer: [codex], reviewer: [claude] };
    const byRole = Object.fromEntries(ROLE_IDS.map((id) => [id, { entries: [opus], specific: true, label: "Opus 5.5", reason: "r" }]));
    const ops = serve({ ...rolesView(saved), suggested_by_role: byRole });
    render(RolesPanel);
    const developer = within(await screen.findByTestId("role-developer"));
    // Roles without a ranking show their suggestion; saved ones keep theirs.
    expect(within(screen.getByTestId("role-tester")).getAllByTestId("role-entry").map((e) => e.getAttribute("aria-label"))).toEqual(["1. Claude (work) · opus"]);
    expect(developer.getAllByTestId("role-entry").map((e) => e.getAttribute("aria-label"))).toEqual(["1. Codex (home) · gpt-5"]);

    await fireEvent.click(screen.getByTestId("roles-use-all"));
    await vi.waitFor(() => expect(ops.some((o) => o.op === "roles_set")).toBe(true));
    const set = ops.find((o) => o.op === "roles_set") as Extract<DaemonOp, { op: "roles_set" }>;
    expect(set.roles.map((r) => r.role)).toEqual(ROLE_IDS.filter((id) => !(id in saved)));
    expect(set.roles.every((r) => r.entries.length === 1 && r.entries[0]!.model === "opus")).toBe(true);
  });
  it("the first-run question offers each role its own suggestion and saves those", async () => {
    const byRole = {
      ...Object.fromEntries(ROLE_IDS.map((id) => [id, { entries: [claude], specific: true, label: "Sonnet 5.5", reason: "r" }])),
      developer: { entries: [opus, claude], specific: true, label: "Opus 5.5", reason: "Close behind" },
    };
    const ops = serve({ ...rolesView({ orchestrator: [claude] }), suggested_by_role: byRole });
    render(RolesPromptDialog);
    const started = rolesPrompt.ensure();
    const developer = await screen.findByTestId("roles-prompt-role-developer");
    await vi.waitFor(() => expect(developer).toHaveTextContent("Developer Opus 5.5 · Claude (work) · $$"));
    // The orchestrator has a saved ranking: it is not asked about.
    expect(screen.queryByTestId("roles-prompt-role-orchestrator")).toBeNull();
    await fireEvent.click(screen.getByRole("button", { name: "Use these suggestions" }));
    expect(await started).toBe(true);
    const set = ops.find((o) => o.op === "roles_set") as Extract<DaemonOp, { op: "roles_set" }>;
    expect(set.roles.map((r) => r.role)).toEqual(ROLE_IDS.filter((id) => id !== "orchestrator"));
    expect(set.roles.find((r) => r.role === "developer")!.entries).toEqual([opus, claude]);
  });
});
