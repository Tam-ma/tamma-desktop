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
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import App from "../../../App.svelte";
import { auditControls } from "../../../test/a11y";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { StartTransport } from "../../../test/fixtures/start-transport";
import { i18n } from "../../i18n/i18n.svelte";
import { SETTINGS_SECTIONS } from "../../settings/pages";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";
import { WELCOME_STEPS } from "../../welcome/discovery";

/** Audit `root`, failing if it held no controls at all (an empty screen proves nothing). */
function report(screenName: string, root: ParentNode): string[] {
  const { inspected, problems } = auditControls(root);
  expect(inspected, `${screenName}: no interactive controls were inspected`).toBeGreaterThan(0);
  return problems.map((c) => `${screenName}: missing ${c.missing.join(" + ")}: ${c.html}`);
}

/** Render the app and wait until it is connected with its snapshot applied, so lists hold real rows. */
async function renderShell(props: { firstRun?: boolean; transport?: StartTransport } = {}) {
  render(App, { props: { transport: props.transport ?? new DemoTransport({ replyDelayMs: 0 }), firstRun: props.firstRun ?? false } });
  await waitFor(() => expect(daemon.connection.phase).toBe("connected"));
  daemon.flushNow();
  await tick();
  if (!props.transport) await waitFor(() => expect(daemon.state.projects.length).toBeGreaterThan(0));
  await waitFor(() => expect(screen.getByTestId(props.firstRun ? "welcome" : "orc-stream")).toBeInTheDocument());
}

const LOADING = /loading|checking|refreshing/i;

/**
 * Wait for a Settings page to finish loading: no loading status left and the
 * number of controls unchanged across a few polls.
 */
async function settle(root: HTMLElement): Promise<void> {
  let last = -1;
  let steady = 0;
  for (let i = 0; i < 100 && steady < 3; i++) {
    daemon.flushNow();
    await new Promise((r) => setTimeout(r, 20));
    await tick();
    const loading = [...root.querySelectorAll("[role=status], [aria-busy=true]")].some((el) => el.getAttribute("aria-busy") === "true" || LOADING.test(el.textContent ?? ""));
    const count = auditControls(root).inspected;
    steady = !loading && count === last ? steady + 1 : 0;
    last = count;
  }
}

describe("main screens: every interactive control is named and tagged", () => {
  beforeEach(() => {
    localStorage.clear();
    ui.load();
    ui.zen = false;
    ui.closeView();
    i18n.setLocale("en");
    daemon.retry = null;
  });
  afterEach(() => cleanup());

  it("chat and the threads list", async () => {
    await renderShell();
    // The threads list holds the demo's projects, not just its empty state.
    const nav = screen.getByTestId("left-nav");
    expect(within(nav).getAllByTestId(/^project-row/).length).toBeGreaterThan(0);
    expect([...report("threads list", nav), ...report("chat", document.body)]).toEqual([]);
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

  it("Settings, every page", async () => {
    await renderShell();
    const problems: string[] = [];
    for (const section of SETTINGS_SECTIONS) {
      for (const page of section.pages) {
        if (page.experimentalFlag) continue;
        ui.showSettings(section.id, page.id);
        flushSync();
        await tick();
        const hub = await screen.findByTestId("settings-hub");
        await waitFor(() => expect(screen.getByTestId("settings-content")).toHaveAttribute("data-page", page.id));
        const content = screen.getByTestId("settings-content");
        await settle(content);
        // The page's own controls, then the hub around it (navigation, close).
        problems.push(...report(`settings/${section.id}/${page.id}`, content), ...auditControls(hub).problems.map((c) => `settings hub: ${c.html}`));
      }
    }
    expect([...new Set(problems)]).toEqual([]);
  }, 60_000); // Renders every Settings page and waits for each to load; slower than the 5 s default.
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

  it("counts nothing on an empty screen, so a screen audit can't pass vacuously", () => {
    expect(audit(`<p>Nothing to press</p>`).inspected).toBe(0);
  });
});
