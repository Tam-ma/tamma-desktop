/**
 * Every interactive control on the main screens has an accessible name and a
 * stable `data-testid` (#240), so accessibility clients and UI-driven runs can
 * find each one. Main screens: Welcome (every step, and Start when Tamma
 * couldn't start), the chat with the threads list, and every Settings page.
 * A new unnamed or untagged control on these screens fails CI.
 */
import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { flushSync, tick } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../../../App.svelte";
import { auditControls, countControls } from "../../../test/a11y";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { StartTransport } from "../../../test/fixtures/start-transport";
import { ar } from "../../i18n/catalog.ar";
import { en } from "../../i18n/catalog.en";
import { i18n } from "../../i18n/i18n.svelte";
import type { ChromePlatform, WindowController } from "../../shell/window-chrome.svelte";
import { SETTINGS_SECTIONS } from "../../settings/pages";
import { requirements } from "../../requirements/requirements.svelte";
import { devruns } from "../../devruns/devruns.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { tutorial } from "../../stores/tutorial.svelte";
import { ui } from "../../stores/ui.svelte";
import { WELCOME_STEPS } from "../../welcome/discovery";

/** Audit `root`, failing if it held no controls at all (an empty screen proves nothing). */
function report(screenName: string, root: ParentNode): string[] {
  const { inspected, problems } = auditControls(root);
  expect(inspected, `${screenName}: no interactive controls were inspected`).toBeGreaterThan(0);
  return problems.map((c) => `${screenName}: missing ${c.missing.join(" + ")}: ${c.html}`);
}

/** Render the app and wait until it is connected with its snapshot applied, so lists hold real rows. */
async function renderShell(props: { firstRun?: boolean; transport?: StartTransport; chrome?: WindowController } = {}) {
  render(App, { props: { transport: props.transport ?? new DemoTransport({ replyDelayMs: 0 }), firstRun: props.firstRun ?? false, ...(props.chrome ? { chrome: props.chrome } : {}) } });
  await waitFor(() => expect(daemon.connection.phase).toBe("connected"));
  daemon.flushNow();
  await tick();
  if (!props.transport) await waitFor(() => expect(daemon.state.projects.length).toBeGreaterThan(0));
  await waitFor(() => expect(screen.getByTestId(props.firstRun ? "welcome" : "orc-stream")).toBeInTheDocument());
}

/** A stand-in window for one platform's chrome; it records the native button labels it was sent. */
function fakeWindow(platform: ChromePlatform) {
  return {
    platform,
    minimize: async () => {},
    toggleMaximize: async () => {},
    close: async () => {},
    isMaximized: async () => false,
    isFullscreen: async () => false,
    labelButtons: vi.fn(async () => {}),
  } satisfies WindowController;
}

const LOADING = /loading|checking|refreshing/i;

let testAbort = new AbortController();

function sleep(ms: number, signal: AbortSignal): Promise<void> {
  if (signal.aborted) return Promise.resolve();
  return new Promise((resolve) => {
    const onAbort = () => {
      clearTimeout(id);
      resolve();
    };
    const id = setTimeout(() => {
      signal.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    signal.addEventListener("abort", onAbort, { once: true });
  });
}

/**
 * Wait for a Settings page to finish loading: no loading status left and the
 * number of controls unchanged across a few polls.
 */
async function settle(root: HTMLElement, signal: AbortSignal = testAbort.signal): Promise<void> {
  let last = -1;
  let steady = 0;
  for (let i = 0; i < 100 && steady < 3 && !signal.aborted; i++) {
    daemon.flushNow();
    await sleep(5, signal);
    if (signal.aborted) return;
    await tick();
    const loading = [...root.querySelectorAll("[role=status], [aria-busy=true]")].some(
      (el) => !el.closest("[hidden]") && (el.getAttribute("aria-busy") === "true" || LOADING.test(el.textContent ?? "")),
    );
    const count = countControls(root);
    steady = !loading && count === last ? steady + 1 : 0;
    last = count;
  }
}

describe("main screens: every interactive control is named and tagged", () => {
  beforeEach(() => {
    testAbort = new AbortController();
    localStorage.clear();
    ui.load();
    ui.zen = false;
    ui.closeView();
    i18n.setLocale("en");
    daemon.retry = null;
    // Each render talks to a fresh demo daemon.
    requirements.reset();
    devruns.reset();
    tutorial.status = null;
  });
  afterEach(() => {
    testAbort.abort();
    cleanup();
    daemon.stop();
    ui.closeView();
  });

  it("chat and the threads list", async () => {
    await renderShell();
    // The threads list holds the demo's projects, not just its empty state.
    const nav = screen.getByTestId("left-nav");
    expect(within(nav).getAllByTestId(/^project-row/).length).toBeGreaterThan(0);
    expect([...report("threads list", nav), ...report("chat", document.body)]).toEqual([]);
  });

  // The shell chrome differs by platform: Windows / Linux draw their own window
  // buttons in the title bar; macOS keeps the native traffic lights.
  it.each<ChromePlatform>(["windows", "linux", "macos"])("title bar and status bar (%s window chrome)", async (platform) => {
    await renderShell({ chrome: fakeWindow(platform) });
    await waitFor(() => expect(screen.getByTestId("title-bar")).toHaveAttribute("data-platform", platform));
    const problems = [...report(`title bar (${platform})`, screen.getByTestId("title-bar")), ...report(`status bar (${platform})`, screen.getByTestId("status-bar"))];
    expect(problems).toEqual([]);
    if (platform === "macos") {
      expect(screen.queryByTestId("window-controls")).toBeNull();
    } else {
      expect(screen.getByTestId("window-minimize")).toHaveAccessibleName(en["window.minimize"]);
      expect(screen.getByTestId("window-maximize")).toHaveAccessibleName(en["window.maximize"]);
      expect(screen.getByTestId("window-close")).toHaveAccessibleName(en["window.close"]);
    }
  });

  it("names the native macOS traffic lights from the catalogue, in the UI's language", async () => {
    const chrome = fakeWindow("macos");
    await renderShell({ chrome });
    await waitFor(() => expect(chrome.labelButtons).toHaveBeenLastCalledWith({ close: en["window.close"], minimize: en["window.minimize"], zoom: en["window.zoom"] }));
    i18n.setExperimental(["arabic"]);
    try {
      i18n.setLocale("ar");
      flushSync();
      await waitFor(() => expect(chrome.labelButtons).toHaveBeenLastCalledWith({ close: ar["window.close"], minimize: ar["window.minimize"], zoom: ar["window.zoom"] }));
    } finally {
      i18n.setLocale("en");
      i18n.setExperimental([]);
    }
  });

  it("Windows window buttons are named in Arabic too", async () => {
    i18n.setExperimental(["arabic"]);
    try {
      i18n.setLocale("ar");
      await renderShell({ chrome: fakeWindow("windows") });
      expect(await screen.findByTestId("window-close")).toHaveAccessibleName(ar["window.close"]);
      expect(screen.getByTestId("window-controls")).toHaveAccessibleName(ar["window.controls"]);
    } finally {
      i18n.setLocale("en");
      i18n.setExperimental([]);
    }
  });

  // The 6 px unnamed "buttons" a UI run reported (#244) were the macOS folder picker's own
  // scroll bars, not Tamma's. Tamma's pane resizers are named from the catalogue, in the UI's
  // language, so an Arabic UI never reads out an English handle.
  it.each(["en", "ar"] as const)("pane resizers are named from the catalogue (%s)", async (locale) => {
    const catalog = locale === "ar" ? ar : en;
    if (locale === "ar") i18n.setExperimental(["arabic"]);
    try {
      i18n.setLocale(locale);
      ui.rightOpen = true;
      await renderShell();
      const handles = {
        "resize-left": catalog["pane.resize.left"],
        "resize-right": catalog["pane.resize.right"],
        "resize-dock": catalog["pane.resize.dock"],
      };
      for (const [testId, name] of Object.entries(handles)) {
        const handle = await screen.findByTestId(testId);
        expect(handle).toHaveAttribute("role", "separator");
        expect(handle).toHaveAccessibleName(name);
      }
    } finally {
      ui.rightOpen = false;
      i18n.setLocale("en");
      i18n.setExperimental([]);
    }
  });

  it("Welcome, every step", async () => {
    await renderShell({ firstRun: true });
    const welcome = screen.getByTestId("welcome");
    const problems: string[] = [];
    for (const step of WELCOME_STEPS) {
      await userEvent.click(within(welcome).getByTestId(`welcome-step-${step}`));
      expect(within(welcome).getByTestId("welcome-step")).toHaveAttribute("data-step", step);
      problems.push(...report(`welcome/${step}`, welcome));
    }
    expect([...new Set(problems)]).toEqual([]);
  });

  it("Welcome → Start when Tamma couldn't start", async () => {
    await renderShell({ firstRun: true, transport: new StartTransport([{ ok: false, code: "START.TIMEOUT", reason: "timed out" }]) });
    const welcome = screen.getByTestId("welcome");
    const details = await within(welcome).findByTestId("welcome-start-details");
    const problems = report("welcome/start-failed", document.body);
    await userEvent.click(details);
    problems.push(...report("welcome/start-failed details", document.body));
    expect(problems).toEqual([]);
  });

  it("Add project, before any project: the dialog button, the typed path field and its button", async () => {
    await renderShell({ firstRun: true });
    // No project yet: Welcome offers Add project (#243).
    daemon.state.projects.splice(0, daemon.state.projects.length, ...daemon.state.projects.filter((p) => p.scratch));
    flushSync();
    const welcome = screen.getByTestId("welcome");
    const pathField = await within(welcome).findByTestId("add-project-path");
    const addPath = within(welcome).getByTestId("add-project-path-submit");
    expect(within(welcome).getByTestId("add-project-prompt")).toBeInTheDocument();
    expect(report("add project", welcome)).toEqual([]);
    expect(pathField).toHaveAccessibleName(en["project.path.label"]);
    expect(addPath).toHaveAccessibleName(en["project.path.add"]);
    i18n.setExperimental(["arabic"]);
    try {
      i18n.setLocale("ar");
      flushSync();
      expect(pathField).toHaveAccessibleName(ar["project.path.label"]);
      expect(addPath).toHaveAccessibleName(ar["project.path.add"]);
      expect(report("add project (ar)", welcome)).toEqual([]);
    } finally {
      i18n.setLocale("en");
      i18n.setExperimental([]);
    }
  });

  it("Settings, every page", async () => {
    const { signal } = testAbort;
    await renderShell();
    const problems: string[] = [];
    for (const section of SETTINGS_SECTIONS) {
      let auditedSidebarForSection = false;
      for (const page of section.pages) {
        if (signal.aborted) return;
        if (page.experimentalFlag) continue;
        ui.showSettings(section.id, page.id);
        flushSync();
        await tick();
        if (signal.aborted) return;
        const hub = await screen.findByTestId("settings-hub");
        await waitFor(() => expect(screen.getByTestId("settings-content")).toHaveAttribute("data-page", page.id));
        const content = screen.getByTestId("settings-content");
        await settle(content, signal);
        if (signal.aborted) return;
        // Audit each page's controls once, and audit the hub sidebar once per expanded section.
        problems.push(...report(`settings/${section.id}/${page.id}`, content));
        if (!auditedSidebarForSection) {
          auditedSidebarForSection = true;
          const sidebar = hub.querySelector("aside");
          if (sidebar) problems.push(...auditControls(sidebar).problems.map((c) => `settings hub: ${c.html}`));
        }
      }
    }
    expect([...new Set(problems)]).toEqual([]);
  }, 60_000); // Renders every Settings page and waits for each to load; slower than the 5 s default.

  // The requirements stage: the thread's status line with Cancel, the question cards with
  // suggested answers, "answer or new request?" for a held message, and the ongoing list.
  it.each(["en", "ar"] as const)("requirements card and the ongoing workflows list (%s)", async (locale) => {
    const catalog = locale === "ar" ? ar : en;
    if (locale === "ar") i18n.setExperimental(["arabic"]);
    try {
      i18n.setLocale(locale);
      await renderShell();
      const card = await screen.findByTestId("requirements-card");
      await waitFor(() => expect(within(card).getAllByTestId("requirements-step-tab").length).toBe(2));
      expect(within(card).getAllByTestId("requirements-question").length).toBe(1);
      await waitFor(() => expect(within(card).getByTestId("requirements-route")).toBeInTheDocument());
      expect(within(card).getByTestId("requirements-status")).toHaveTextContent(catalog["requirements.status.ask"].replace("{round}", "1"));
      expect(within(card).getByTestId("requirements-cancel")).toHaveAccessibleName(catalog["requirements.cancelLabel"]);
      expect(within(card).getAllByTestId("requirements-suggested")[0]).toHaveAccessibleName(catalog["requirements.suggestedLabel"].replace("{option}", "Admins only"));
      expect(within(card).getAllByTestId("requirements-answer")[0]).toHaveAccessibleName(catalog["requirements.answerLabel"].replace("{question}", "Who should be able to export invoices?"));
      expect(within(card).getByTestId("requirements-next")).toHaveAccessibleName(catalog["chat.question.next"]);
      expect(within(card).getByTestId("requirements-route-new")).toHaveAccessibleName(catalog["requirements.route.newRequestLabel"].replace("{message}", "Also, can we add a date filter?"));
      expect(report(`requirements card (${locale})`, card)).toEqual([]);

      const list = screen.getByTestId("nav-ongoing");
      const row = within(list)
        .getAllByTestId("nav-ongoing-row")
        .find((r) => r.dataset["run"] === "req-demo-1")!;
      const name = catalog["requirements.openLabelTitled"]
        .replace("{name}", catalog["requirements.name"])
        .replace("{title}", "Export invoices")
        .replace("{project}", "TammaDesktop")
        .replace("{stage}", catalog["requirements.waitingForYou"]);
      expect(row).toHaveAccessibleName(name);
      expect(report(`ongoing workflows (${locale})`, list)).toEqual([]);

      // Answering step 1, stepping to step 2, and sending moves the card to the document to approve.
      const user = userEvent.setup();
      await user.click(within(card).getAllByTestId("requirements-suggested")[0]!);
      await user.click(within(card).getByTestId("requirements-next"));
      expect(within(card).getByTestId("requirements-back")).toHaveAccessibleName(catalog["chat.question.back"]);
      expect(within(card).getByTestId("requirements-send")).toHaveAccessibleName(catalog["requirements.send"]);
      expect(report(`requirements card step 2 (${locale})`, card)).toEqual([]);
      await user.click(within(card).getByTestId("requirements-send"));
      await waitFor(() => expect(within(card).getByTestId("requirements-document")).toBeInTheDocument());
      expect(within(card).getByTestId("requirements-approve")).toHaveAccessibleName(catalog["requirements.approve"]);
      expect(within(card).getByTestId("requirements-change")).toHaveAccessibleName(catalog["requirements.change"]);
      expect(report(`requirements document (${locale})`, card)).toEqual([]);
      // The change form, opened.
      await user.click(within(card).getByTestId("requirements-change"));
      expect(within(card).getByTestId("requirements-change-text")).toHaveAccessibleName(catalog["requirements.changeLabel"]);
      expect(within(card).getByTestId("requirements-send-change")).toHaveAccessibleName(catalog["requirements.sendChange"]);
      expect(report(`requirements change (${locale})`, card)).toEqual([]);
    } finally {
      i18n.setLocale("en");
      i18n.setExperimental([]);
    }
  });

  // Debugging and test-first coding: the hunt's card (status, stages, evidence, hypotheses,
  // experiments, the wait's choices), the root cause once found, a commit that needs approval
  // as an approval card, and both runs in the ongoing list.
  it.each(["en", "ar"] as const)("debug and coding cards and the ongoing workflows list (%s)", async (locale) => {
    const catalog = locale === "ar" ? ar : en;
    if (locale === "ar") i18n.setExperimental(["arabic"]);
    try {
      i18n.setLocale(locale);
      await renderShell();
      const debugName = catalog["devruns.name.debug"];
      const cards = () => screen.getAllByTestId("devrun-card");
      await waitFor(() => expect(cards().length).toBe(2));
      const hunt = cards().find((c) => c.dataset["kind"] === "debug")!;
      const coding = cards().find((c) => c.dataset["kind"] === "coding")!;
      await waitFor(() => expect(within(hunt).getAllByTestId("devrun-hypothesis").length).toBe(2));
      expect(within(hunt).getByTestId("devrun-status")).toHaveTextContent(catalog["devruns.status.no_root_cause"]);
      expect(within(hunt).getByTestId("devrun-cancel")).toHaveAccessibleName(catalog["devruns.cancelLabel"].replace("{name}", debugName));
      expect(within(hunt).getAllByTestId("devrun-experiment").length).toBe(2);
      expect(within(hunt).getByTestId("devrun-reproduction-toggle")).toHaveAccessibleName(catalog["devruns.reproduction"]);
      expect(within(hunt).getByTestId("devrun-note")).toHaveAccessibleName(catalog["devruns.moreInfo"]);
      const choices = within(hunt).getAllByTestId("devrun-choice");
      expect(choices.map((c) => c.dataset["choice"])).toEqual(["more_info", "escalate"]);
      expect(choices[0]).toHaveAccessibleName(catalog["devruns.choice.more_info"]);
      expect(choices[0]).toBeDisabled();
      expect(report(`debug card (${locale})`, hunt)).toEqual([]);

      // The coding run stopped because its commit needs approval: an approval card.
      const approval = within(coding).getByTestId("devrun-approval");
      expect(approval).toHaveTextContent(catalog["devruns.approval.neededTitle"]);
      expect(within(coding).getByTestId("devrun-tests-written")).toHaveTextContent("3");
      expect(within(coding).getByTestId("devrun-dismiss")).toHaveAccessibleName(catalog["devruns.dismissLabel"].replace("{name}", catalog["devruns.name.coding"]));
      expect(report(`coding card (${locale})`, coding)).toEqual([]);

      const list = screen.getByTestId("nav-ongoing");
      const row = within(list)
        .getAllByTestId("nav-ongoing-row")
        .find((r) => r.dataset["run"] === "dbg-demo-1")!;
      expect(row).toHaveAccessibleName(
        catalog["requirements.openLabelTitled"]
          .replace("{name}", debugName)
          .replace("{title}", "Fix crash on CSV export")
          .replace("{project}", "TammaDesktop")
          .replace("{stage}", catalog["requirements.waitingForYou"]),
      );
      expect(report(`ongoing workflows with debugging (${locale})`, list)).toEqual([]);

      // More information leads to the root cause, shown in the card.
      const user = userEvent.setup();
      await user.type(within(hunt).getByTestId("devrun-note"), "It fails only for invoices from 2019.");
      await user.click(within(hunt).getAllByTestId("devrun-choice")[0]!);
      await waitFor(() => expect(within(hunt).getByTestId("devrun-root-cause")).toBeInTheDocument());
      expect(within(hunt).getByTestId("devrun-root-cause-toggle")).toHaveAccessibleName(catalog["devruns.rootCause"]);
      expect(within(hunt).queryByTestId("devrun-choice")).toBeNull();
      expect(report(`debug card with the root cause (${locale})`, hunt)).toEqual([]);
    } finally {
      i18n.setLocale("en");
      i18n.setExperimental([]);
    }
  });

  // #245: the project's Jev reasoning switch is on the audited Projects page, named in both languages.
  it("Settings → Projects: the Jev reasoning switch is named and tagged, in English and Arabic", async () => {
    await renderShell();
    ui.showSettings("git", "projects");
    flushSync();
    const content = await screen.findByTestId("settings-content");
    await settle(content);
    const toggle = within(content).getByTestId("project-jev-reasoning-tamma-desktop");
    expect(toggle).toHaveAccessibleName(en["project.jevReasoningLabel"].replace("{name}", "TammaDesktop"));
    expect(toggle).toHaveAccessibleDescription(en["project.jevReasoningHint"]);
    expect(report("settings/git/projects", content)).toEqual([]);
    i18n.setExperimental(["arabic"]);
    try {
      i18n.setLocale("ar");
      flushSync();
      await waitFor(() => expect(within(content).getByTestId("project-jev-reasoning-tamma-desktop")).toHaveAccessibleName(ar["project.jevReasoningLabel"].replace("{name}", "TammaDesktop")));
      expect(report("settings/git/projects (ar)", content)).toEqual([]);
    } finally {
      i18n.setLocale("en");
      i18n.setExperimental([]);
    }
  });
});

describe("auditControls catches what it is for", () => {
  afterEach(() => {
    document.body.innerHTML = "";
  });
  const audit = (html: string) => {
    document.body.innerHTML = `<div id="root">${html}</div>`;
    return auditControls(document.getElementById("root")!);
  };

  it("passes a named, tagged control and counts it", () => {
    expect(audit(`<button data-testid="ok">Save</button>`)).toEqual({ inspected: 1, problems: [] });
  });

  it("fails an unnamed control", () => {
    const { inspected, problems } = audit(`<button data-testid="icon-only"><svg aria-hidden="true"></svg></button>`);
    expect(inspected).toBe(1);
    expect(problems).toEqual([expect.objectContaining({ missing: ["name"] })]);
  });

  it("fails an untagged control", () => {
    expect(audit(`<button>Save</button>`).problems).toEqual([expect.objectContaining({ missing: ["testid"] })]);
  });

  it("fails a <summary> without its own label, even with text", () => {
    const { problems } = audit(`<details><summary data-testid="more">More</summary><p>body</p></details>`);
    expect(problems).toEqual([expect.objectContaining({ missing: ["name"] })]);
    expect(audit(`<details><summary aria-label="More" data-testid="more">More</summary></details>`).problems).toEqual([]);
  });

  it("fails icon-only window buttons with no label, like the title bar's before #240", () => {
    const { problems } = audit(
      `<div role="group" aria-label="Window"><button data-testid="window-minimize"><svg aria-hidden="true"></svg></button><button data-testid="window-close"><svg aria-hidden="true"></svg></button></div>`,
    );
    expect(problems.map((p) => p.missing)).toEqual([["name"], ["name"]]);
  });

  it("counts nothing on an empty screen, so a screen audit can't pass vacuously", () => {
    expect(audit(`<p>Nothing to press</p>`).inspected).toBe(0);
  });
});
