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

const report = (screenName: string, root: ParentNode) =>
  auditControls(root).map((c) => `${screenName}: missing ${c.missing.join(" + ")}: ${c.html}`);

async function renderShell(props: { firstRun?: boolean; transport?: StartTransport } = {}) {
  render(App, { props: { transport: props.transport ?? new DemoTransport({ replyDelayMs: 0 }), firstRun: props.firstRun ?? false } });
  await waitFor(() => expect(screen.getByTestId(props.firstRun ? "welcome" : "orc-stream")).toBeInTheDocument());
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
    expect(screen.getByTestId("left-nav")).toBeInTheDocument();
    expect(report("chat", document.body)).toEqual([]);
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
        problems.push(...report(`settings/${section.id}/${page.id}`, hub));
      }
    }
    expect([...new Set(problems)]).toEqual([]);
  });
});
