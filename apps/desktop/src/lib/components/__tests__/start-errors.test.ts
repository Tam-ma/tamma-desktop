/**
 * Welcome → Start when Tamma couldn't start (#241): the failure shows its code,
 * a one-line reason and a next step from the catalogue (never the raw message),
 * and Retry / Reconnect show progress, then a visible result.
 */
import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../../../App.svelte";
import { StartTransport } from "../../../test/fixtures/start-transport";
import { ar } from "../../i18n/catalog.ar";
import { en } from "../../i18n/catalog.en";
import { i18n } from "../../i18n/i18n.svelte";
import type { Transport } from "../../ipc/transport";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";
import { START_ERROR_CODES, safeDetail, startErrorCode, startErrorCopy } from "../../welcome/start-error";

const next = vi.hoisted(() => ({ transport: null as Transport | null }));
vi.mock("../../ipc/select", async (load) => ({
  ...(await load<typeof import("../../ipc/select")>()),
  selectTransport: () => next.transport,
}));

// Built at runtime so the secret guard never sees a literal home path or address.
const HOME = ["", "Users", "someone"].join("/");
const EMAIL = ["someone", "example.com"].join("@");
const RAW = `failed to start ${HOME}/Applications/Tamma.app/tammad for ${EMAIL}: permission denied`;

async function renderStart(transport: StartTransport) {
  next.transport = transport;
  render(App, { props: { transport, firstRun: true } });
  return screen.findByTestId("welcome");
}

describe("start error model", () => {
  it("has a reason and a next step in English and Arabic for every code", () => {
    for (const code of START_ERROR_CODES) {
      const { reason, next: step } = startErrorCopy(code);
      for (const catalog of [en, ar] as Record<string, string>[]) {
        expect(catalog[reason], `${code} reason`).toBeTruthy();
        expect(catalog[step], `${code} next step`).toBeTruthy();
      }
    }
  });

  it("uses the host's code, and never an unknown or internal one", () => {
    const native = { phase: "connected" as const, native: true, errorCode: null };
    expect(startErrorCode(native, { state: "disconnected", code: "START.TIMEOUT" })).toBe("START.TIMEOUT");
    expect(startErrorCode(native, { state: "disconnected", code: "DAEMON.IO" })).toBe("START.UNKNOWN");
    expect(startErrorCode(native, { state: "disconnected" })).toBe("START.UNKNOWN");
    expect(startErrorCode(native, { state: "draining" })).toBe("START.STOPPING");
    expect(startErrorCode(native, { state: "connected" })).toBeNull();
    expect(startErrorCode({ phase: "connected", native: false, errorCode: null }, null)).toBe("START.DESKTOP_ONLY");
    expect(startErrorCode({ phase: "error", native: false, errorCode: "TRANSPORT.UNKNOWN" }, null)).toBe("START.UNKNOWN");
    expect(startErrorCode({ phase: "connecting", native: true, errorCode: null }, null)).toBeNull();
  });

  it("keeps paths and addresses out of a shown detail", () => {
    const shown = safeDetail(RAW);
    expect(shown).not.toContain(HOME);
    expect(shown).not.toContain(EMAIL);
    expect(shown).toContain("permission denied");
  });
});

describe("Welcome → Start when Tamma couldn't start", () => {
  beforeEach(() => {
    localStorage.clear();
    ui.load();
    ui.closeView();
    i18n.setLocale("en");
    daemon.retry = null;
  });
  afterEach(() => {
    cleanup();
    i18n.setLocale("en");
    daemon.retry = null;
    next.transport = null;
  });

  it("shows the code, the catalogue reason and a next step, never the raw message", async () => {
    const welcome = await renderStart(new StartTransport([{ ok: false, code: "START.LAUNCH_FAILED", reason: RAW }]));
    const reason = await within(welcome).findByTestId("welcome-start-reason");
    expect(reason).toHaveAttribute("data-code", "START.LAUNCH_FAILED");
    expect(within(reason).getByTestId("welcome-start-code")).toHaveTextContent("START.LAUNCH_FAILED");
    expect(reason).toHaveTextContent(en["startError.launchFailed.reason"]);
    expect(within(welcome).getByTestId("welcome-start-next")).toHaveTextContent(en["startError.launchFailed.next"]);
    expect(welcome.textContent).not.toContain(HOME);
    expect(welcome.textContent).not.toContain(EMAIL);

    // The details disclosure is a named button; its detail is still scrubbed.
    const details = within(welcome).getByRole("button", { name: "Show details" });
    expect(details).toHaveAttribute("aria-expanded", "false");
    await userEvent.click(details);
    expect(within(welcome).getByRole("button", { name: "Hide details" })).toHaveAttribute("aria-expanded", "true");
    const body = within(welcome).getByTestId("welcome-start-details-body");
    expect(body).toHaveTextContent("START.LAUNCH_FAILED");
    expect(body.textContent).not.toContain(HOME);
    expect(body.textContent).not.toContain(EMAIL);
  });

  it("names the refused folder only in the folder-access message, with the next step", async () => {
    // Built at runtime: the secret guard rejects literal home paths.
    const folder = ["", "Volumes", "External", "tamma-data"].join("/");
    const welcome = await renderStart(
      new StartTransport([{ ok: false, code: "START.FOLDER_ACCESS", reason: "Tamma stopped right after starting: a folder was not accessible (exit code 1)", folder }]),
    );
    const reason = await within(welcome).findByTestId("welcome-start-reason");
    expect(reason).toHaveAttribute("data-code", "START.FOLDER_ACCESS");
    expect(reason).toHaveTextContent(en["startError.folderAccess.reasonFolder"].replace("{folder}", folder));
    expect(within(welcome).getByTestId("welcome-start-next")).toHaveTextContent(en["startError.folderAccess.next"]);
    // Nowhere else: not in the code, the details, the projected state or what was announced.
    expect(within(reason).getByTestId("welcome-start-code").textContent).not.toContain(folder);
    await userEvent.click(within(welcome).getByTestId("welcome-start-details"));
    expect(within(welcome).getByTestId("welcome-start-details-body").textContent).not.toContain(folder);
    expect(JSON.stringify(daemon.state)).not.toContain(folder);
    expect(screen.getByTestId("live-assertive").textContent).not.toContain(folder);
    expect(screen.getByTestId("live-polite").textContent).not.toContain(folder);
  });

  it("says one of its folders when the host can't name a configured one", async () => {
    const welcome = await renderStart(new StartTransport([{ ok: false, code: "START.FOLDER_ACCESS", reason: "exit code 1" }]));
    expect(await within(welcome).findByTestId("welcome-start-reason")).toHaveTextContent(en["startError.folderAccess.reason"]);
    expect(within(welcome).getByTestId("welcome-start-next")).toHaveTextContent(en["startError.folderAccess.next"]);
  });

  it("shows the reason in Arabic", async () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    try {
      const welcome = await renderStart(new StartTransport([{ ok: false, code: "START.TIMEOUT", reason: "timed out" }]));
      const reason = await within(welcome).findByTestId("welcome-start-reason");
      expect(reason).toHaveTextContent(ar["startError.timeout.reason"]);
      expect(within(welcome).getByTestId("welcome-start-next")).toHaveTextContent(ar["startError.timeout.next"]);
    } finally {
      i18n.setExperimental([]);
    }
  });

  it("Retry shows progress, then the new error", async () => {
    const transport = new StartTransport([
      { ok: false, code: "START.TIMEOUT", reason: "timed out" },
      { ok: false, code: "START.REFUSED", reason: "refused" },
    ]);
    const welcome = await renderStart(transport);
    const retry = await within(welcome).findByTestId("welcome-retry");
    transport.hold();
    await userEvent.click(retry);
    expect(await within(welcome).findByTestId("welcome-retry-progress")).toHaveTextContent(en["welcome.retryRunning"]);
    transport.release();
    const result = await within(welcome).findByTestId("welcome-retry-result");
    expect(result).toHaveAttribute("data-result", "failed");
    expect(result).toHaveTextContent("START.REFUSED");
    expect(within(welcome).getByTestId("welcome-start-reason")).toHaveAttribute("data-code", "START.REFUSED");
    expect(transport.connects).toBe(2);
  });

  it("Retry shows progress, then success", async () => {
    const transport = new StartTransport([{ ok: false, code: "START.TIMEOUT", reason: "timed out" }, { ok: true }]);
    const welcome = await renderStart(transport);
    transport.hold();
    await userEvent.click(await within(welcome).findByTestId("welcome-retry"));
    expect(await within(welcome).findByTestId("welcome-retry-progress")).toBeInTheDocument();
    transport.release();
    const result = await within(welcome).findByTestId("welcome-retry-result");
    expect(result).toHaveAttribute("data-result", "connected");
    expect(result).toHaveTextContent(en["welcome.retryConnected"]);
    expect(within(welcome).queryByTestId("welcome-start-reason")).toBeNull();
  });

  it("title bar Reconnect shows progress, then the new error", async () => {
    const transport = new StartTransport([
      { ok: false, code: "START.CONNECTION_LOST", reason: "closed" },
      { ok: false, code: "START.NOT_RUNNING", reason: "not running" },
    ]);
    await renderStart(transport);
    const bar = screen.getByTestId("title-bar");
    const reconnect = await within(bar).findByTestId("titlebar-reconnect");
    expect(reconnect).toHaveAccessibleName("Reconnect");
    transport.hold();
    await userEvent.click(reconnect);
    await waitFor(() => expect(within(bar).getByTestId("titlebar-reconnect")).toHaveAccessibleName("Reconnecting…"));
    expect(within(bar).getByTestId("titlebar-reconnect")).toBeDisabled();
    transport.release();
    const result = await within(bar).findByTestId("titlebar-reconnect-result");
    expect(result).toHaveAttribute("data-result", "failed");
    expect(result).toHaveTextContent("START.NOT_RUNNING");
  });
});
