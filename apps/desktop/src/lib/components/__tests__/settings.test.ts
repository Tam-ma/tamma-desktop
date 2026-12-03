/**
 * Settings is the single home for configuration (visual system §5.5): a
 * two-level list (section → page), one short page at a time, search that jumps
 * to a page, and older section ids and standalone views that still land on the
 * right page.
 */
import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import App from "../../../App.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { SETTINGS_SECTIONS, resolveSettingsTarget, searchSettings } from "../../settings/pages";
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
    ui.setSettingsSection("providers");
  });

  afterEach(() => cleanup());

  it("opens on Providers → Accounts and walks sections and pages with the keyboard", async () => {
    await renderShell();
    ui.openSettings();
    const hub = await screen.findByTestId("settings-hub");
    at("providers", "accounts");
    expect(within(hub).getByTestId("providers-settings")).toBeInTheDocument();

    // The open section lists its pages; the current page is marked.
    const providers = within(hub).getByTestId("settings-nav-providers");
    expect(providers).toHaveAttribute("aria-expanded", "true");
    expect(within(hub).getByTestId("settings-page-providers-accounts")).toHaveAttribute("aria-current", "page");
    expect(within(hub).queryByTestId("settings-page-agents-autonomy")).toBeNull();

    providers.focus();
    await userEvent.keyboard("{ArrowDown}");
    expect(within(hub).getByTestId("settings-page-providers-accounts")).toHaveFocus();
    await userEvent.keyboard("{ArrowDown}");
    expect(within(hub).getByTestId("settings-page-providers-fallback")).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    at("providers", "fallback");
    expect(screen.getByTestId("settings-page-title")).toHaveTextContent("When one runs out");
    expect(within(screen.getByRole("navigation", { name: "Breadcrumb" })).getByText("Providers")).toBeInTheDocument();

    // A single-page section is itself the page.
    await userEvent.click(within(hub).getByTestId("settings-nav-updates"));
    at("updates", "main");
    expect(within(hub).getByTestId("settings-nav-updates")).toHaveAttribute("aria-current", "page");
    expect(within(hub).queryByTestId("settings-page-providers-accounts")).toBeNull();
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
    await userEvent.click(within(hub).getByTestId("settings-hit-providers-fallback"));
    at("providers", "fallback");
    // Picking a result clears the search and shows the normal list again.
    expect(search).toHaveValue("");
    expect(within(hub).getByTestId("settings-page-providers-fallback")).toHaveAttribute("aria-current", "page");

    await userEvent.click(within(hub).getByRole("button", { name: "Projects" }));
    at("git", "projects");
    expect(within(content()).getByRole("button", {name: "Add project…"})).toBeVisible();
    expect(screen.getByTestId("settings-page-title")).toHaveTextContent("Your projects");
    expect(screen.getByTestId("settings-page-git-worktrees")).toHaveTextContent("Git & worktrees");

    await userEvent.type(search, "worktrees");
    await userEvent.click(within(hub).getByTestId("settings-hit-git-worktrees"));
    at("git", "worktrees");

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
    expect(first("autonomy")).toContain("agents/autonomy");
    expect(first("theme")).toContain("appearance/theme");
    expect(first("shortcuts")).toContain("keybindings/main");
    expect(first("toml")).toContain("advanced/file");
    expect(first("sign in")).toContain("providers/accounts");
    expect(first("roles")).toEqual(["agents/roles"]);
    expect(first("version")).toEqual(expect.arrayContaining(["updates/main", "about/main"]));
  });

  it("search finds Roles under Agents, by its name, what it does and each role's name", async () => {
    const first = (q: string) => searchSettings(q).map((h) => `${h.section}/${h.page}`);
    for (const q of ["roles", "routing", "ranking", "orch", "orchestrator", "chat", "Orchestrator", "ux designer"]) {
      expect(first(q), q).toContain("agents/roles");
      expect(first(q), q).not.toContain("providers/work-roles");
    }
    expect(searchSettings("roles").find((h) => h.page === "roles")).toMatchObject({ section: "agents", sectionLabel: "Agents", pageLabel: "Roles" });

    await renderShell();
    ui.openSettings();
    const hub = await screen.findByTestId("settings-hub");
    await userEvent.type(within(hub).getByTestId("settings-search"), "orchestrator");
    const hit = within(hub).getByTestId("settings-hit-agents-roles");
    expect(hit).toHaveTextContent("Roles");
    expect(hit).toHaveTextContent("Agents");
    await userEvent.click(hit);
    at("agents", "roles");
    const crumbs = within(screen.getByRole("navigation", { name: "Breadcrumb" }));
    expect(crumbs.getByText("Agents")).toBeInTheDocument();
    expect(crumbs.getByText("Roles")).toBeInTheDocument();
    expect(within(hub).getByTestId("settings-page-agents-roles")).toHaveAttribute("aria-current", "page");
    expect(within(hub).queryByTestId("settings-page-providers-work-roles")).toBeNull();
  });

  it("the old Providers → Roles deep link redirects to Agents → Roles", async () => {
    expect(resolveSettingsTarget("providers", "work-roles")).toEqual({ section: "agents", page: "roles" });
    expect(resolveSettingsTarget("agents", "roles")).toEqual({ section: "agents", page: "roles" });

    await renderShell();
    ui.showSettings("providers", "work-roles");
    await screen.findByTestId("settings-hub");
    at("agents", "roles");
    expect(await screen.findByTestId("settings-roles")).toBeInTheDocument();

    // The toggle launcher treats the redirected page as the one already showing.
    ui.openSettings("providers", "work-roles");
    await waitFor(() => expect(screen.queryByTestId("settings-hub")).toBeNull());
  });

  it("Providers keeps the accounts and links to Roles under Agents", async () => {
    await renderShell();
    ui.showSettings("providers", "accounts");
    const hub = await screen.findByTestId("settings-hub");
    expect(within(hub).queryByTestId("settings-page-providers-work-roles")).toBeNull();
    const link = await within(hub).findByTestId("providers-open-roles");
    expect(link).toHaveTextContent("Roles");
    await userEvent.click(link);
    at("agents", "roles");
    expect(await screen.findByTestId("settings-roles")).toBeInTheDocument();
  });

  it("older section ids and the former standalone views land on the right page", async () => {
    expect(resolveSettingsTarget("routing")).toEqual({ section: "advanced", page: "presets" });
    expect(resolveSettingsTarget("general")).toEqual({ section: "appearance", page: "theme" });
    expect(resolveSettingsTarget("projects")).toEqual({ section: "git", page: "projects" });
    expect(resolveSettingsTarget("providers", "no-such-page")).toEqual({ section: "providers", page: "accounts" });
    expect(resolveSettingsTarget("no-such-section")).toEqual({ section: "providers", page: "accounts" });

    await renderShell();
    ui.openSettings("routing");
    await screen.findByTestId("settings-hub");
    at("advanced", "presets");

    ui.openView("connectors");
    await waitFor(() => at("connectors", "main"));
    expect(screen.getByTestId("connectors-view")).toBeInTheDocument();

    ui.openView("keybindings");
    await waitFor(() => at("keybindings", "main"));
    expect(screen.getByTestId("keybindings-editor")).toBeInTheDocument();

    ui.openView("preferences");
    await waitFor(() => at("appearance", "theme"));
    ui.openView("config");
    await waitFor(() => at("advanced", "presets"));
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
    ui.setSettingsSection("agents", "messaging");
    await userEvent.click(within(toolbar).getByRole("button", { name: /^Settings/ }));
    await screen.findByTestId("settings-hub");
    at("agents", "messaging");
    expect(screen.getByTestId("settings-agents")).toBeInTheDocument();
    await userEvent.click(within(toolbar).getByRole("button", { name: /^Settings/ }));
    await waitFor(() => expect(screen.queryByTestId("settings-hub")).toBeNull());
  });

  it("Agents → Autonomy shows the same value as the status bar control, with its explanation", async () => {
    await renderShell();
    ui.showSettings("agents", "autonomy");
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
    at("agents", "autonomy");
    expect(ui.dialOpen).toBe(false);
  });

  it("an unapplied configuration change survives a look at another page", async () => {
    await renderShell();
    ui.showSettings("advanced", "presets");
    const studio = await screen.findByTestId("config-studio");
    await userEvent.click(within(studio).getByRole("radio", { name: /Full Auto/ }));
    expect(within(studio).getByTestId("config-status")).toHaveTextContent(/unapplied change/);

    await userEvent.click(screen.getByTestId("settings-nav-about"));
    at("about", "main");
    expect(screen.getByTestId("settings-about")).toBeInTheDocument();

    await userEvent.click(screen.getByTestId("settings-nav-agents"));
    await userEvent.click(screen.getByTestId("settings-page-agents-approvals"));
    at("agents", "approvals");
    expect(within(screen.getByTestId("config-studio")).getByTestId("config-status")).toHaveTextContent(/unapplied change/);
    await userEvent.click(within(screen.getByTestId("config-studio")).getByRole("button", { name: "Discard" }));
    expect(within(screen.getByTestId("config-studio")).getByTestId("config-status")).toHaveTextContent("All changes saved");
  });

  it("each configuration page shows only its own part of the studio", async () => {
    await renderShell();
    ui.showSettings("providers", "fallback");
    const studio = await screen.findByTestId("config-studio");
    expect(within(studio).getByRole("region", { name: "Model switching" })).toBeInTheDocument();
    expect(within(studio).getByTestId("simulate-routing")).toBeInTheDocument();
    expect(within(studio).queryByRole("region", { name: "Role policy" })).toBeNull();
    expect(within(studio).queryByRole("radiogroup", { name: "Smart presets" })).toBeNull();

    ui.setSettingsSection("advanced", "file");
    await waitFor(() => expect(within(studio).getByRole("textbox", { name: "Config TOML" })).toBeInTheDocument());
    ui.setSettingsSection("advanced", "presets");
    await waitFor(() => expect(within(studio).getByRole("radiogroup", { name: "Smart presets" })).toBeInTheDocument());
    expect(within(studio).queryByRole("textbox", { name: "Config TOML" })).toBeNull();
  });

  it("autonomy has one control: Agents → Approvals no longer carries a second slider", async () => {
    await renderShell();
    ui.showSettings("agents", "approvals");
    const studio = await screen.findByTestId("config-studio");
    const approvals = await within(studio).findByRole("region", { name: "General" });
    expect(within(approvals).getByRole("switch", { name: "Humans approve breaking changes" })).toBeInTheDocument();
    // The draft slider is still in the DOM for the unpaged studio, but not shown or reachable here.
    expect(within(approvals).queryByRole("slider")).toBeNull();
    ui.setSettingsSection("agents", "autonomy");
    expect(await screen.findByTestId("settings-dial-trigger")).toBeInTheDocument();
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
    ui.showSettings("providers", "accounts");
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
    const auto = within(screen.getByTestId("prefs-panels")).getByRole("switch");
    const before = ui.autoOpen;
    await userEvent.click(auto);
    expect(ui.autoOpen).toBe(!before);
    await userEvent.click(auto);

    ui.setSettingsSection("notifications");
    await waitFor(() => expect(within(screen.getByTestId("preferences")).getByTestId("verbosity-preview")).toBeInTheDocument());
  });
});
