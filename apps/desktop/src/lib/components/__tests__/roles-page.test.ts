import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { WORK_ROLE_IDS } from "../../settings/roles";
import { daemon } from "../../stores/daemon.svelte";
import RolesPanel from "../settings/RolesPanel.svelte";

const claude = { instance_id: "claude-1", model: "sonnet" };
const opus = { instance_id: "claude-1", model: "opus" };
const codex = { instance_id: "codex-1", model: "gpt-5" };

const accounts = {
  accounts: [
    { instance_id: "claude-1", driver: "claudeAgent", vendor: "anthropic", account: "work", models: ["sonnet", "opus"] },
    { instance_id: "codex-1", driver: "codex", vendor: "openai", account: "home", models: ["gpt-5"] },
  ],
};

function rolesView(saved: Partial<Record<string, (typeof claude)[]>>, rules: Record<string, unknown> = {}) {
  return {
    revision: 7,
    roles: WORK_ROLE_IDS.map((id) => ({ id, routing_roles: [], saved: id in saved, entries: saved[id] ?? [], rules: rules[id] ?? null, older_orders: [] })),
    suggested: [claude, codex],
    needs_ranking: Object.keys(saved).length < WORK_ROLE_IDS.length,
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

describe("Settings → Roles", () => {
  it("asks for an order when none is saved and offers the Chat account first", async () => {
    const ops = serve(rolesView({}));
    render(RolesPanel);
    expect(await screen.findByTestId("roles-needs-ranking")).toHaveTextContent("Some kinds of work have no accounts in order yet.");
    const cards = screen.getAllByTestId(/^role-[a-z_]+$/);
    expect(cards[0]).toHaveAttribute("data-testid", "role-chat");
    const chat = within(screen.getByTestId("role-chat"));
    expect(chat.getAllByTestId("role-entry")[0]).toHaveAttribute("aria-label", expect.stringContaining("sonnet"));
    expect(screen.getByTestId("role-chat-unset")).toBeInTheDocument();
    // Nothing is saved until the person says so.
    expect(ops.some((o) => o.op === "roles_set")).toBe(false);
    await fireEvent.click(screen.getByRole("button", { name: "Use the suggested order for them" }));
    await vi.waitFor(() => expect(ops.some((o) => o.op === "roles_set")).toBe(true));
    const set = ops.find((o) => o.op === "roles_set") as Extract<DaemonOp, { op: "roles_set" }>;
    expect(set.expected_revision).toBe(7);
    expect(set.roles.map((r) => r.role)).toEqual([...WORK_ROLE_IDS]);
    expect(set.roles[0]!.entries).toEqual([claude, codex]);
  });

  it("notes the roles an upgrade set up from the person's choices, until they save", async () => {
    const ranked = Object.fromEntries(WORK_ROLE_IDS.map((id) => [id, [claude]]));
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

  it("notes the projects whose own order the upgrade left unused, until they save", async () => {
    const ranked = Object.fromEntries(WORK_ROLE_IDS.map((id) => [id, [claude]]));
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
    expect(set.roles.map((r) => r.role)).toEqual([...WORK_ROLE_IDS]);
  });

  it("reorders with the keyboard, announces the move and saves the new order", async () => {
    const ranked = Object.fromEntries(WORK_ROLE_IDS.map((id) => [id, [claude]]));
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
    const ranked = Object.fromEntries(WORK_ROLE_IDS.map((id) => [id, [claude, codex]]));
    serve(rolesView(ranked, { reviewer: { allow: [], deny: ["openai"] } }));
    render(RolesPanel);
    const reviewer = within(await screen.findByTestId("role-reviewer"));
    expect(screen.getByTestId("role-reviewer-rules")).toHaveTextContent("Never: openai");
    expect(reviewer.getByText(/The reviewer is never the author/)).toBeInTheDocument();
    expect(reviewer.getByText("Not allowed by this role’s rules")).toBeInTheDocument();
    expect(screen.getByTestId("role-developer-rules")).not.toHaveTextContent(/Only:|Never:/);
  });

  it("edits a role's rules inline and saves them with the role's order", async () => {
    const ranked = Object.fromEntries(WORK_ROLE_IDS.map((id) => [id, [claude, codex]]));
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
    const ranked = Object.fromEntries(WORK_ROLE_IDS.map((id) => [id, [claude, codex]]));
    serve(rolesView(ranked));
    render(RolesPanel);
    const developer = within(await screen.findByTestId("role-developer"));
    const remove = developer.getAllByRole("button", { name: /^Remove / })[1]!;
    await fireEvent.keyDown(remove, { key: "Home" });
    await fireEvent.keyDown(remove, { key: "ArrowUp" });
    expect(developer.getAllByTestId("role-entry")[0]).toHaveAttribute("aria-label", expect.stringContaining("sonnet"));
    expect(screen.getByTestId("roles-save")).toBeDisabled();
  });
});
