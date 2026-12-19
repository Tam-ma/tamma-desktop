/**
 * Settings is the single home for configuration (visual system §5.5): a
 * two-level list (section → page), one short page at a time, search that jumps
 * to a page, and older section ids and standalone views that still land on the
 * right page.
 */
import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../../../App.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { SETTINGS_SECTIONS, allSettings, resolveSettingsTarget, searchSettings } from "../../settings/pages";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";

async function renderShell() {
  render(App, { props: { transport: new DemoTransport({ replyDelayMs: 0 }) } });
  await waitFor(() => expect(screen.getByTestId("orc-stream")).toBeInTheDocument());
}

const content = () => screen.getByTestId("settings-content");
const at = (section: string, page: string) => {
  expect(content()).toHaveAttribute("data-section", section);
  expect(content()).toHaveAttribute("data-page", page);
};

describe("Settings: one home, two levels", () => {
  beforeEach(() => {
    localStorage.clear();
    ui.load();
    ui.zen = false;
    ui.view = "orc";
    ui.setSettingsSection("ai-accounts");
  });

  afterEach(() => cleanup());

  it("opens on AI accounts → Accounts and walks sections and pages with the keyboard", async () => {
    await renderShell();
    ui.openSettings();
    const hub = await screen.findByTestId("settings-hub");
    at("ai-accounts", "accounts");
    expect(within(hub).getByTestId("providers-settings")).toBeInTheDocument();

    // The open section lists its pages; the current page is marked.
    const accounts = within(hub).getByTestId("settings-nav-ai-accounts");
    // Sections cannot collapse, so they carry no expanded state; the open one is highlighted.
    expect(accounts).not.toHaveAttribute("aria-expanded");
    expect(accounts).toHaveAttribute("data-active", "true");
    expect(within(hub).getByTestId("settings-page-ai-accounts-accounts")).toHaveAttribute("aria-current", "page");
    // Other sections' pages are listed too, but not marked.
    expect(within(hub).getByTestId("settings-page-automation-autonomy")).not.toHaveAttribute("aria-current");

    accounts.focus();
    await userEvent.keyboard("{ArrowDown}");
    expect(within(hub).getByTestId("settings-page-ai-accounts-accounts")).toHaveFocus();
    await userEvent.keyboard("{ArrowDown}");
    expect(within(hub).getByTestId("settings-page-ai-accounts-fallback")).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    at("ai-accounts", "fallback");
    expect(screen.getByTestId("settings-page-title")).toHaveTextContent("When one runs out");
    expect(within(screen.getByRole("navigation", { name: "Breadcrumb" })).getByText("AI accounts")).toBeInTheDocument();

    // A single-page section is itself the page.
    await userEvent.click(within(hub).getByTestId("settings-nav-updates"));
    at("updates", "main");
    expect(within(hub).getByTestId("settings-nav-updates")).toHaveAttribute("aria-current", "page");
    expect(within(hub).getByTestId("settings-page-ai-accounts-accounts")).not.toHaveAttribute("aria-current");
  });

  it("every sub-page is always in view: multi-page sections stay expanded and pages show tabs", async () => {
    await renderShell();
    ui.openSettings("updates");
    const hub = await screen.findByTestId("settings-hub");
    for (const section of SETTINGS_SECTIONS) {
      const nav = within(hub).getByTestId(`settings-nav-${section.id}`);
      expect(nav, section.id).not.toHaveAttribute("aria-expanded");
      if (section.pages.length > 1) {
        for (const page of section.pages) expect(within(hub).getByTestId(`settings-page-${section.id}-${page.id}`)).toBeVisible();
      }
    }
    // A single-page section has no tabs.
    expect(screen.queryByTestId("settings-tabs")).toBeNull();

    // A multi-page section shows every page as a tab at the top of the page body.
    ui.setSettingsSection("automation", "messaging");
    const tabs = await screen.findByTestId("settings-tabs");
    expect(within(tabs).getAllByRole("tab").map((t) => t.textContent?.trim())).toEqual(["Autonomy", "Approvals", "Messaging", "Fast decisions (TypeSafe Jev)", "Environments", "Sites and secrets", "Juice budget", "Prompts"]);
    expect(within(tabs).getByTestId("settings-tab-automation-messaging")).toHaveAttribute("aria-selected", "true");
    await userEvent.click(within(tabs).getByTestId("settings-tab-automation-approvals"));
    at("automation", "approvals");
    expect(within(screen.getByTestId("settings-tabs")).getByTestId("settings-tab-automation-approvals")).toHaveAttribute("aria-selected", "true");
  });

  it("a section's heading and tabs keep one width across its pages, on one row, and the open page is scrolled into the sidebar", async () => {
    const scrolled: string[] = [];
    const original = HTMLElement.prototype.scrollIntoView;
    HTMLElement.prototype.scrollIntoView = function (this: HTMLElement) {
      scrolled.push(this.dataset["testid"] ?? "");
    };
    try {
      await renderShell();
      ui.openSettings("automation");
      const header = await screen.findByTestId("settings-page-header");
      const widths = new Set<string>();
      for (const page of ["autonomy", "approvals", "environments", "net-hosts", "design-budget", "prompts"]) {
        ui.setSettingsSection("automation", page);
        await waitFor(() => expect(screen.getByTestId("settings-content")).toHaveAttribute("data-page", page));
        widths.add([...screen.getByTestId("settings-page-header").classList].filter((c) => c.startsWith("max-w-")).join(" "));
      }
      expect([...widths]).toEqual(["max-w-5xl"]);
      expect(header.isConnected).toBe(true);
      const tabs = screen.getByTestId("settings-tabs");
      expect(tabs.className).toContain("flex-nowrap");
      expect(tabs.className).not.toContain("flex-wrap ");

      // Opened by a link far down the list, the page is brought into view in the sidebar.
      ui.setSettingsSection("tamma-ai", "connection");
      await waitFor(() => expect(scrolled).toContain("settings-page-tamma-ai-connection"));
    } finally {
      HTMLElement.prototype.scrollIntoView = original;
    }
  });

  it("page tabs follow the tabs pattern: one Tab stop, arrow keys, Home/End, and a labelled panel", async () => {
    await renderShell();
    ui.openSettings("automation", "autonomy");
    const tab = (id: string) => screen.getByTestId(`settings-tab-automation-${id}`);
    await screen.findByTestId("settings-tabs");
    const panel = screen.getByTestId("settings-page-body");
    expect(panel).toHaveAttribute("role", "tabpanel");
    expect(panel).toHaveAttribute("aria-labelledby", tab("autonomy").id);
    for (const t of screen.getAllByRole("tab")) expect(t).toHaveAttribute("aria-controls", panel.id);
    expect(tab("autonomy")).toHaveAttribute("tabindex", "0");
    expect(tab("approvals")).toHaveAttribute("tabindex", "-1");

    tab("autonomy").focus();
    await userEvent.keyboard("{ArrowRight}");
    at("automation", "approvals");
    await waitFor(() => expect(tab("approvals")).toHaveFocus());
    expect(tab("approvals")).toHaveAttribute("aria-selected", "true");
    expect(tab("autonomy")).toHaveAttribute("tabindex", "-1");
    await userEvent.keyboard("{End}");
    at("automation", "prompts");
    await waitFor(() => expect(tab("prompts")).toHaveFocus());
    await userEvent.keyboard("{ArrowRight}");
    at("automation", "autonomy");
    await userEvent.keyboard("{ArrowLeft}");
    at("automation", "prompts");
    await userEvent.keyboard("{Home}");
    at("automation", "autonomy");
    expect(panel).toHaveAttribute("aria-labelledby", tab("autonomy").id);
  });

  it("Reset on each page only changes that page's own settings", async () => {
    await renderShell();
    ui.showSettings("automation", "autonomy");
    await screen.findByTestId("config-studio");
    // An autonomy level away from the preset's, saved on its own page.
    await daemon.setAutonomy(90, "settings");
    await waitFor(() => expect(screen.getByTestId("config-status")).toHaveTextContent("All changes saved"));
    const pending = async (): Promise<string[]> => {
      ui.setSettingsSection("automation", "autonomy");
      const rail = await screen.findByRole("region", { name: "Pending changes" });
      return [...rail.querySelectorAll("li > span:first-child")].map((el) => (el.textContent ?? "").replace(/:$/, ""));
    };
    for (const [section, page, own] of [
      ["automation", "approvals", "review."],
      ["ai-accounts", "fallback", "switching."],
    ] as const) {
      ui.showSettings(section, page);
      const studio = await screen.findByTestId("config-studio");
      // Make this page's settings differ from the preset so Reset has something to do.
      if (page === "approvals") await userEvent.click(within(studio).getByRole("switch", { name: "Humans approve breaking changes" }));
      else await userEvent.click(within(studio).getByRole("switch", { name: "Switch only between compatible models" }));
      await userEvent.click(within(studio).getByRole("button", { name: /Reset/ }));
      const paths = await pending();
      expect(paths.filter((p) => p !== "preset" && !p.startsWith(own)), `${section}/${page}`).toEqual([]);
      expect(paths, `${section}/${page} never touches the autonomy level`).not.toContain("autonomy");
      await userEvent.click(within(screen.getByTestId("config-studio")).getByRole("button", { name: "Discard" }));
    }
    await daemon.setAutonomy(75, "settings");
  });

  it("When one runs out saves switching settings only, never the rankings", async () => {
    await renderShell();
    ui.showSettings("ai-accounts", "fallback");
    const studio = await screen.findByTestId("config-studio");
    const calls = vi.spyOn(daemon, "call");
    await userEvent.click(within(studio).getByRole("switch", { name: "Switch only between compatible models" }));
    const apply = within(studio).getByRole("button", { name: /^Apply$/ });
    await waitFor(() => expect(apply).toBeEnabled());
    await userEvent.click(apply);
    await waitFor(() => expect(within(studio).getByTestId("config-status")).toHaveTextContent("All changes saved"));
    const ops = calls.mock.calls.map(([op]) => op.op);
    expect(ops).toContain("routing_switching_set");
    expect(ops).not.toContain("routing_order_set");
    const saved = calls.mock.calls.find(([op]) => op.op === "routing_switching_set")![0];
    expect(Object.keys(saved).sort()).toEqual(["expected_revision", "op", "switch_back", "threshold", "within_tier"]);
    calls.mockRestore();
  });

  it("every setting key lives on exactly one page", () => {
    const owners = new Map<string, string[]>();
    for (const { section, page, setting } of allSettings()) owners.set(setting.key, [...(owners.get(setting.key) ?? []), `${section}/${page}`]);
    const duplicated = [...owners].filter(([, pages]) => pages.length !== 1);
    expect(duplicated).toEqual([]);
    // Every page owns at least one setting, so search can reach it.
    for (const section of SETTINGS_SECTIONS) for (const page of section.pages) expect(page.settings.length, `${section.id}/${page.id}`).toBeGreaterThan(0);
  });

  it("each control is shown on exactly one page", async () => {
    await renderShell();
    ui.openSettings();
    await screen.findByTestId("settings-hub");
    // The automation settings that used to appear in more than one place.
    const controls: Record<string, () => boolean> = {
      "autonomy level": () => screen.queryByTestId("settings-dial-trigger") !== null,
      "start from a preset": () => [...document.querySelectorAll('[aria-label="Smart presets"]')].some((el) => !el.closest("[hidden]")),
      "messaging": () => screen.queryByRole("switch", { name: /Let agents message other threads/ }) !== null,
      "breaking changes": () => [...screen.queryAllByRole("switch", { name: "Humans approve breaking changes" })].some((el) => !el.closest("[hidden]")),
      "side panel": () => screen.queryByRole("switch", { name: /Open the side panel by itself|Auto-open the right pane/ }) !== null,
      "describe a change": () => screen.queryAllByTestId("settings-ask").length === 1,
    };
    const seen: Record<string, string[]> = Object.fromEntries(Object.keys(controls).map((k) => [k, []]));
    for (const section of SETTINGS_SECTIONS) {
      for (const page of section.pages) {
        ui.setSettingsSection(section.id, page.id);
        await waitFor(() => at(section.id, page.id));
        for (const [name, present] of Object.entries(controls)) if (present()) seen[name]!.push(`${section.id}/${page.id}`);
      }
    }
    expect(seen["autonomy level"]).toEqual(["automation/autonomy"]);
    expect(seen["start from a preset"]).toEqual(["automation/autonomy"]);
    expect(seen["messaging"]).toEqual(["automation/messaging"]);
    expect(seen["breaking changes"]).toEqual(["automation/approvals"]);
    expect(seen["side panel"]).toEqual(["appearance/window"]);
    // The "Describe a change…" box sits at the top of every page.
    expect(seen["describe a change"]!.length).toBe(SETTINGS_SECTIONS.flatMap((s) => s.pages).length);
  });

  it("mounts every page in the map without an error, each with a heading", async () => {
    await renderShell();
    ui.openSettings();
    await screen.findByTestId("settings-hub");
    for (const section of SETTINGS_SECTIONS) {
      for (const page of section.pages) {
        ui.setSettingsSection(section.id, page.id);
        await waitFor(() => at(section.id, page.id));
        const header = screen.getByTestId("settings-page-header");
        expect(within(header).getAllByText(section.label).length, `${section.id}/${page.id} breadcrumb`).toBeGreaterThan(0);
        const body = screen.getByTestId("settings-page-body");
        const visible = [...body.children].filter((el) => !(el as HTMLElement).hidden);
        expect(visible.length, `${section.id}/${page.id} has content`).toBeGreaterThan(0);
        expect(visible.some((el) => (el.textContent ?? "").trim().length > 0), `${section.id}/${page.id} is not blank`).toBe(true);
      }
    }
    expect(ui.notice).toBeNull();
  });

  it("search jumps straight to a page, across sections", async () => {
    await renderShell();
    ui.openSettings();
    const hub = await screen.findByTestId("settings-hub");
    const search = within(hub).getByTestId("settings-search");

    await userEvent.type(search, "  FALLBACK  ");
    expect(within(hub).queryByTestId("settings-nav-keybindings")).toBeNull();
    await userEvent.click(within(hub).getByTestId("settings-hit-ai-accounts-fallback"));
    at("ai-accounts", "fallback");
    // Picking a result clears the search and shows the normal list again.
    expect(search).toHaveValue("");
    expect(within(hub).getByTestId("settings-page-ai-accounts-fallback")).toHaveAttribute("aria-current", "page");

    await userEvent.click(within(hub).getByTestId("settings-nav-projects"));
    at("projects", "projects");
    expect(within(content()).getByRole("button", {name: "Add project…"})).toBeVisible();
    expect(screen.getByTestId("settings-page-title")).toHaveTextContent("Your projects");
    expect(screen.getByTestId("settings-page-projects-worktrees")).toHaveTextContent("Git & worktrees");

    await userEvent.type(search, "worktrees");
    await userEvent.click(within(hub).getByTestId("settings-hit-projects-worktrees"));
    at("projects", "worktrees");

    // A single setting is found by its own name, wherever it lives.
    await userEvent.type(search, "breaking");
    const breaking = within(hub).getByTestId("settings-hit-automation-approvals-review.human-on-breaking");
    expect(breaking).toHaveTextContent("Humans approve breaking changes");
    expect(breaking).toHaveTextContent("Automation › Approvals");
    await userEvent.click(breaking);
    at("automation", "approvals");

    await userEvent.type(search, "phone");
    await userEvent.click(within(hub).getByTestId("settings-hit-devices-devices"));
    at("devices", "devices");

    await userEvent.type(search, "zzzz-nothing");
    expect(within(hub).getByText("No matching settings.")).toBeInTheDocument();
  });

  it("every page can be found by its own name and by what people call it", () => {
    for (const section of SETTINGS_SECTIONS) {
      for (const page of section.pages) {
        const hits = searchSettings(page.label);
        expect(hits.some((h) => h.section === section.id && h.page === page.id), `${section.label} › ${page.label}`).toBe(true);
      }
    }
    const first = (q: string) => searchSettings(q).map((h) => `${h.section}/${h.page}`);
    expect(first("github")).toContain("connectors/main");
    expect(first("autonomy")).toContain("automation/autonomy");
    expect(first("theme")).toContain("appearance/theme");
    expect(first("shortcuts")).toContain("keybindings/main");
    expect(first("toml")).toContain("advanced/file");
    expect(first("sign in")).toContain("ai-accounts/accounts");
    expect(first("roles")).toContain("ai-accounts/roles");
    expect(first("version")).toEqual(expect.arrayContaining(["updates/main", "about/main"]));
  });

  it("search finds single settings across pages, best matches first", () => {
    const keys = (q: string) => searchSettings(q).filter((h) => h.setting).map((h) => `${h.section}/${h.page}:${h.setting!.key}`);
    // Every setting is found by its own label.
    for (const { section, page, setting } of allSettings()) {
      expect(keys(setting.label), setting.key).toContain(`${section}/${page}:${setting.key}`);
    }
    // One query can reach settings on different pages and sections.
    const preset = keys("preset");
    expect(preset).toContain("automation/autonomy:autonomy.preset");
    const keysQuery = keys("key");
    expect(keysQuery).toEqual(expect.arrayContaining(["ai-accounts/accounts:account.keys", "automation/fast-decisions:fast-decisions.key"]));
    // A setting whose label holds every word comes before page-level matches.
    expect(searchSettings("cross-project messages")[0]?.setting?.key).toBe("messaging.cross-project");
    expect(keys("zzzz-nothing")).toEqual([]);
  });

  it("search finds Roles under AI accounts, by its name, what it does and each role's name", async () => {
    const first = (q: string) => searchSettings(q).map((h) => `${h.section}/${h.page}`);
    for (const q of ["roles", "routing", "ranking", "orch", "orchestrator", "chat", "Orchestrator", "ux designer"]) {
      expect(first(q), q).toContain("ai-accounts/roles");
      expect(first(q), q).not.toContain("automation/roles");
    }
    expect(searchSettings("roles").find((h) => h.page === "roles")).toMatchObject({ section: "ai-accounts", sectionLabel: "AI accounts", pageLabel: "Roles" });

    await renderShell();
    ui.openSettings();
    const hub = await screen.findByTestId("settings-hub");
    await userEvent.type(within(hub).getByTestId("settings-search"), "orchestrator");
    const hit = within(hub).getByTestId("settings-hit-ai-accounts-roles");
    expect(hit).toHaveTextContent("Roles");
    expect(hit).toHaveTextContent("AI accounts");
    await userEvent.click(hit);
    at("ai-accounts", "roles");
    const crumbs = within(screen.getByRole("navigation", { name: "Breadcrumb" }));
    expect(crumbs.getByText("AI accounts")).toBeInTheDocument();
    expect(crumbs.getByText("Roles")).toBeInTheDocument();
    expect(within(hub).getByTestId("settings-page-ai-accounts-roles")).toHaveAttribute("aria-current", "page");
    expect(within(hub).queryByTestId("settings-page-automation-roles")).toBeNull();
  });

  it("the old Providers and Agents → Roles deep links land on AI accounts → Roles", async () => {
    expect(resolveSettingsTarget("providers", "work-roles")).toEqual({ section: "ai-accounts", page: "roles" });
    expect(resolveSettingsTarget("agents", "roles")).toEqual({ section: "ai-accounts", page: "roles" });

    await renderShell();
    ui.showSettings("providers", "work-roles");
    await screen.findByTestId("settings-hub");
    at("ai-accounts", "roles");
    expect(await screen.findByTestId("settings-roles")).toBeInTheDocument();

    // The toggle launcher treats the redirected page as the one already showing.
    ui.openSettings("providers", "work-roles");
    await waitFor(() => expect(screen.queryByTestId("settings-hub")).toBeNull());
  });

  it("AI accounts keeps the accounts and links to its Roles page", async () => {
    await renderShell();
    ui.showSettings("providers", "accounts");
    const hub = await screen.findByTestId("settings-hub");
    const link = await within(hub).findByTestId("providers-open-roles");
    expect(link).toHaveTextContent("Roles");
    await userEvent.click(link);
    at("ai-accounts", "roles");
    expect(await screen.findByTestId("settings-roles")).toBeInTheDocument();
  });

  it("older section ids and the former standalone views land on the right page", async () => {
    expect(resolveSettingsTarget("routing")).toEqual({ section: "automation", page: "autonomy" });
    expect(resolveSettingsTarget("general")).toEqual({ section: "appearance", page: "theme" });
    expect(resolveSettingsTarget("projects")).toEqual({ section: "projects", page: "projects" });
    expect(resolveSettingsTarget("git", "worktrees")).toEqual({ section: "projects", page: "worktrees" });
    expect(resolveSettingsTarget("providers", "fallback")).toEqual({ section: "ai-accounts", page: "fallback" });
    expect(resolveSettingsTarget("providers", "task-models")).toEqual({ section: "ai-accounts", page: "roles" });
    expect(resolveSettingsTarget("agents", "messaging")).toEqual({ section: "automation", page: "messaging" });
    expect(resolveSettingsTarget("advanced", "presets")).toEqual({ section: "automation", page: "autonomy" });
    expect(resolveSettingsTarget("tamma-ai", "main")).toEqual({ section: "tamma-ai", page: "connection" });
    expect(resolveSettingsTarget("ai-accounts", "no-such-page")).toEqual({ section: "ai-accounts", page: "accounts" });
    expect(resolveSettingsTarget("no-such-section")).toEqual({ section: "ai-accounts", page: "accounts" });

    await renderShell();
    ui.openSettings("routing");
    await screen.findByTestId("settings-hub");
    at("automation", "autonomy");

    ui.openView("connectors");
    await waitFor(() => at("connectors", "main"));
    expect(screen.getByTestId("connectors-view")).toBeInTheDocument();

    ui.openView("keybindings");
    await waitFor(() => at("keybindings", "main"));
    expect(screen.getByTestId("keybindings-editor")).toBeInTheDocument();

    ui.openView("preferences");
    await waitFor(() => at("appearance", "theme"));
    ui.openView("config");
    await waitFor(() => at("advanced", "file"));
    // None of them is a separate full-screen view any more.
    expect(screen.getByTestId("global-view")).toHaveAttribute("data-view", "preferences");
  });

  it("the sidebar has no settings entries besides Settings itself", async () => {
    await renderShell();
    const nav = screen.getByTestId("left-nav");
    const toolbar = within(nav).getByRole("toolbar", { name: "Global views" });
    expect(within(toolbar).getAllByRole("button").map((b) => b.textContent?.trim().replace(/\s*\d+$/, ""))).toEqual(["Usage", "Tasks", "Reading", "Settings"]);
    expect(within(nav).queryByRole("button", { name: /^Providers/ })).toBeNull();

    // Settings reopens where you left it, and the button closes it again.
    ui.setSettingsSection("automation", "messaging");
    await userEvent.click(within(toolbar).getByRole("button", { name: /^Settings/ }));
    await screen.findByTestId("settings-hub");
    at("automation", "messaging");
    expect(screen.getByTestId("settings-agents")).toBeInTheDocument();
    await userEvent.click(within(toolbar).getByRole("button", { name: /^Settings/ }));
    await waitFor(() => expect(screen.queryByTestId("settings-hub")).toBeNull());
  });

  it("Automation → Autonomy shows the same value as the status bar control, with its explanation", async () => {
    await renderShell();
    ui.showSettings("automation", "autonomy");
    const page = await screen.findByTestId("settings-autonomy");
    expect(page).toHaveTextContent(/Choose how much Tamma can do without asking/);
    const inSettings = within(page).getByTestId("settings-dial-trigger");
    const inStatusBar = screen.getByTestId("dial-trigger");
    expect(inSettings).toHaveAccessibleName(inStatusBar.getAttribute("aria-label") ?? "");
    expect(inSettings).toHaveAccessibleName(/Autonomy dial 75/);

    // Opening one does not open the other.
    await userEvent.click(inSettings);
    await screen.findByTestId("settings-dial-popover");
    expect(screen.queryByTestId("dial-popover")).toBeNull();
    expect(ui.dialOpen).toBe(false);
    await userEvent.keyboard("{Escape}");
  });

  it("the status-bar Autonomy popover links to its home in Settings", async () => {
    await renderShell();
    await userEvent.click(screen.getByTestId("dial-trigger"));
    await userEvent.click(await screen.findByTestId("dial-open-settings"));
    await screen.findByTestId("settings-hub");
    at("automation", "autonomy");
    expect(ui.dialOpen).toBe(false);
  });

  it("an unapplied configuration change survives a look at another page", async () => {
    await renderShell();
    ui.showSettings("automation", "autonomy");
    const studio = await screen.findByTestId("config-studio");
    await userEvent.click(within(studio).getByRole("radio", { name: /Full Auto/ }));
    expect(within(studio).getByTestId("config-status")).toHaveTextContent(/unapplied change/);

    await userEvent.click(screen.getByTestId("settings-nav-about"));
    at("about", "main");
    expect(screen.getByTestId("settings-about")).toBeInTheDocument();

    await userEvent.click(screen.getByTestId("settings-page-automation-approvals"));
    at("automation", "approvals");
    expect(within(screen.getByTestId("config-studio")).getByTestId("config-status")).toHaveTextContent(/unapplied change/);
    await userEvent.click(within(screen.getByTestId("config-studio")).getByRole("button", { name: "Discard" }));
    expect(within(screen.getByTestId("config-studio")).getByTestId("config-status")).toHaveTextContent("All changes saved");
  });

  it("each configuration page shows only its own part of the studio", async () => {
    await renderShell();
    ui.showSettings("ai-accounts", "fallback");
    const studio = await screen.findByTestId("config-studio");
    expect(within(studio).getByRole("region", { name: "Model switching" })).toBeInTheDocument();
    expect(within(studio).getByTestId("simulate-routing")).toBeInTheDocument();
    expect(within(studio).queryByRole("region", { name: "Role policy" })).toBeNull();
    expect(within(studio).queryByRole("radiogroup", { name: "Smart presets" })).toBeNull();

    ui.setSettingsSection("ai-accounts", "roles");
    await waitFor(() => expect(screen.getByTestId("settings-roles")).toBeInTheDocument());
    expect(within(studio).queryByRole("region", { name: "Model switching" })).toBeNull();

    ui.setSettingsSection("advanced", "file");
    await waitFor(() => expect(within(studio).getByRole("textbox", { name: "Config TOML" })).toBeInTheDocument());
    ui.setSettingsSection("automation", "autonomy");
    await waitFor(() => expect(within(studio).getByRole("radiogroup", { name: "Smart presets" })).toBeInTheDocument());
    expect(within(studio).queryByRole("textbox", { name: "Config TOML" })).toBeNull();
  });

  it("only Roles ranks accounts and models: no other page edits rankings or role rules", async () => {
    await renderShell();
    ui.openSettings();
    await screen.findByTestId("settings-hub");
    const editors: string[] = [];
    for (const section of SETTINGS_SECTIONS) {
      for (const page of section.pages) {
        ui.setSettingsSection(section.id, page.id);
        await waitFor(() => at(section.id, page.id));
        const ranking =
          screen.queryAllByRole("region", { name: /Per-task model priority|Role policy/ }).length +
          screen.queryAllByTestId(/^priority-|^role-/).length;
        if (ranking > 0) editors.push(`${section.id}/${page.id}`);
      }
    }
    expect(editors).toEqual([]);
    expect(SETTINGS_SECTIONS.flatMap((s) => s.pages.map((p) => `${s.id}/${p.id}`))).toContain("ai-accounts/roles");
  });

  it("autonomy has one control: Automation → Approvals carries no slider", async () => {
    await renderShell();
    ui.showSettings("automation", "approvals");
    const studio = await screen.findByTestId("config-studio");
    const approvals = await within(studio).findByRole("region", { name: "Approvals" });
    expect(within(approvals).getByRole("switch", { name: "Humans approve breaking changes" })).toBeInTheDocument();
    expect(document.querySelector('input[type="range"][aria-label="Autonomy"]')).toBeNull();
    ui.setSettingsSection("automation", "autonomy");
    expect(await screen.findByTestId("settings-dial-trigger")).toBeInTheDocument();
  });

  it("Automation → Autonomy shows the built-in levels read-only, with no per-action controls", async () => {
    await renderShell();
    ui.showSettings("automation", "autonomy");
    const levels = await screen.findByTestId("built-in-levels");
    expect(levels).toHaveTextContent("What runs at your automation level");
    expect(within(levels).queryAllByRole("slider")).toEqual([]);
    expect(within(levels).queryAllByRole("button")).toEqual([]);
    expect(within(levels).queryAllByRole("combobox")).toEqual([]);
    expect(within(levels).queryAllByRole("textbox")).toEqual([]);
  });

  it("the Describe a change box at the top of Settings asks Tamma", async () => {
    await renderShell();
    ui.openSettings("about");
    const ask = await screen.findByTestId("settings-ask");
    expect(within(ask).getByRole("textbox", { name: "Describe a change…" })).toBeInTheDocument();
    expect(within(ask).getByRole("button", { name: "Ask Tamma" })).toBeDisabled();
  });

  it("Connectors shows accounts a page at a time", async () => {
    await renderShell();
    ui.showSettings("connectors");
    const view = await screen.findByTestId("connectors-view");
    const pager = await within(view).findByTestId("connectors-pager");
    const cards = () => within(view).queryAllByTestId(/^connector-/).filter((el) => el.tagName === "LI");
    expect(cards().length).toBe(4);
    const first = cards()[0]?.getAttribute("data-testid");
    expect(within(pager).getByRole("button", { name: "Previous" })).toBeDisabled();
    await userEvent.click(within(pager).getByRole("button", { name: "Next" }));
    expect(cards().length).toBeGreaterThan(0);
    expect(cards()[0]?.getAttribute("data-testid")).not.toBe(first);
    expect(within(pager).getByRole("button", { name: "Previous" })).toBeEnabled();
  });

  it("a provider account is two short tabs, not one long form", async () => {
    await renderShell();
    ui.showSettings("ai-accounts", "accounts");
    const panel = await screen.findByTestId("providers-settings");
    const signIn = await within(panel).findByTestId("provider-tab-account");
    expect(signIn).toHaveAttribute("aria-selected", "true");
    expect(within(panel).getByRole("textbox", { name: /Display name/i })).toBeInTheDocument();
    expect(within(panel).queryByText("Refresh models")).toBeNull();

    await userEvent.click(within(panel).getByTestId("provider-tab-models"));
    expect(within(panel).getByTestId("provider-tab-models")).toHaveAttribute("aria-selected", "true");
    expect(within(panel).queryByRole("textbox", { name: /Display name/i })).toBeNull();
    expect(await within(panel).findByText("Refresh models")).toBeInTheDocument();
  });

  it("Appearance and Notifications are split so no page stacks unrelated controls", async () => {
    await renderShell();
    ui.showSettings("appearance", "theme");
    const prefs = await screen.findByTestId("preferences");
    expect(within(prefs).getByRole("radiogroup", { name: "Theme" })).toBeInTheDocument();
    expect(within(prefs).getByTestId("locale-en")).toBeInTheDocument();
    expect(within(prefs).queryByTestId("locale-ar")).toBeNull();
    expect(within(prefs).queryByTestId("prefs-panels")).toBeNull();
    expect(within(prefs).queryByTestId("verbosity-preview")).toBeNull();
    expect(within(prefs).queryByTestId("tamma-ai-panel")).toBeNull();

    ui.setSettingsSection("appearance", "window");
    await waitFor(() => expect(within(screen.getByTestId("preferences")).getByTestId("prefs-panels")).toBeInTheDocument());
    expect(within(screen.getByTestId("preferences")).queryByRole("radiogroup", { name: "Theme" })).toBeNull();
    const auto = within(screen.getByTestId("prefs-panels")).getByRole("switch", { name: /Open the side panel by itself|Auto-open/ });
    const before = ui.autoOpen;
    await userEvent.click(auto);
    expect(ui.autoOpen).toBe(!before);
    await userEvent.click(auto);

    ui.setSettingsSection("notifications");
    await waitFor(() => expect(within(screen.getByTestId("preferences")).getByTestId("verbosity-preview")).toBeInTheDocument());
  });
});
