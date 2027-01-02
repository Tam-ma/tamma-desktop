import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../../../App.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import { UPDATES_STORAGE_KEY, WAKE_CHECK_MS, updates } from "../../stores/updates.svelte";
import UpdatesPanel from "./UpdatesPanel.svelte";

const tauri = vi.hoisted(() => ({
  isTauri: vi.fn(() => true),
  invoke: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@tauri-apps/api/core")>()),
  isTauri: tauri.isTauri,
  invoke: tauri.invoke,
  Channel: class {},
}));

async function renderApp() {
  const view = render(App, { props: { transport: new DemoTransport({ replyDelayMs: 0 }) } });
  await screen.findByTestId("orc-stream");
  return view;
}

describe("automatic update notice and settings switch", () => {
  beforeEach(() => {
    localStorage.clear();
    tauri.isTauri.mockReturnValue(true);
    tauri.invoke.mockReset();
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("en");
    ui.load();
    ui.notice = null;
    ui.policyToast = null;
    ui.closeView();
    updates.stopAutoCheck();
    updates.load();
    updates.phase = "idle";
    updates.release = null;
    updates.percent = null;
  });

  afterEach(() => {
    vi.useRealTimers();
    cleanup();
    updates.stopAutoCheck();
    ui.notice = null;
    ui.policyToast = null;
    i18n.setExperimental([]);
    i18n.setLocale("en");
    Object.assign(daemon.state, initialDaemonState());
  });

  it("never replaces an existing notice and shows the update notice on the next 15-minute step after it clears", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let finishCheck!: (value: unknown) => void;
    let checks = 0;
    tauri.invoke.mockImplementation(async (command: string) => {
      if (command === "check_update") {
        checks += 1;
        return new Promise((resolve) => { finishCheck = resolve; });
      }
      return null;
    });

    await renderApp();
    ui.notice = { level: "error", message: "Existing notice" };
    finishCheck({ version: "2.0.0", notes: null, manual: false });
    await waitFor(() => expect(updates.phase).toBe("available"));

    // Existing notice stays untouched and version is not recorded as announced yet.
    expect(screen.getByTestId("notice-toast")).toHaveTextContent("Existing notice");
    expect(localStorage.getItem(UPDATES_STORAGE_KEY)).toBeNull();

    // Clearing the existing notice lets the next 15-minute step show the update notice without re-fetching.
    ui.notice = null;
    await vi.advanceTimersByTimeAsync(WAKE_CHECK_MS);
    const notice = await screen.findByTestId("notice-toast");
    expect(notice).toHaveTextContent("Tamma 2.0.0 is available.");
    expect(checks).toBe(1);
    expect(JSON.parse(localStorage.getItem(UPDATES_STORAGE_KEY) ?? "{}")).toMatchObject({
      announcedVersion: "2.0.0",
    });
  });

  it("shows one quiet dismissible notice without stealing focus and opens Settings > Updates", async () => {
    tauri.invoke.mockImplementation(async (command: string) => {
      if (command === "check_update") return { version: "2.0.0", notes: "Faster builds", manual: false };
      return null;
    });

    const externalFocus = document.createElement("button");
    externalFocus.textContent = "Keep focus here";
    document.body.append(externalFocus);
    externalFocus.focus();

    try {
      await renderApp();
      const notice = await screen.findByTestId("notice-toast");
      expect(notice).toHaveAttribute("role", "status");
      expect(notice).toHaveTextContent("Tamma 2.0.0 is available.");
      expect(screen.queryByRole("dialog")).toBeNull();
      expect(screen.queryByRole("alertdialog")).toBeNull();
      expect(externalFocus).toHaveFocus();

      const action = screen.getByTestId("notice-action");
      expect(action).toHaveTextContent("View update");
      await userEvent.click(action);

      await waitFor(() => expect(screen.queryByTestId("notice-toast")).toBeNull());
      const content = await screen.findByTestId("settings-content");
      expect(content).toHaveAttribute("data-section", "updates");
      expect(screen.getByText("Version 2.0.0 is available.")).toBeVisible();
      expect(screen.getByText("Faster builds")).toBeVisible();
      expect(screen.getByTestId("updates-download")).toBeVisible();
      expect(tauri.invoke).not.toHaveBeenCalledWith("download_update", expect.anything());
      expect(tauri.invoke).not.toHaveBeenCalledWith("install_update", expect.anything());
    } finally {
      externalFocus.remove();
    }
  });

  it("dismisses via keyboard and does not announce the same version again across a restart", async () => {
    tauri.invoke.mockImplementation(async (command: string) => {
      if (command === "check_update") return { version: "2.0.0", notes: null, manual: false };
      return null;
    });

    await renderApp();
    await screen.findByTestId("notice-toast");
    const dismiss = screen.getByTestId("notice-toast-dismiss");
    dismiss.focus();
    await userEvent.keyboard("{Enter}");
    await waitFor(() => expect(screen.queryByTestId("notice-toast")).toBeNull());

    // Simulate a restart: unmount, reset in-memory state, reload persisted storage, remount.
    cleanup();
    updates.stopAutoCheck();
    updates.phase = "idle";
    updates.release = null;
    updates.load();

    await renderApp();
    await waitFor(() => expect(tauri.invoke).toHaveBeenCalledWith("check_update"));
    await waitFor(() => expect(updates.phase).toBe("available"));
    expect(screen.queryByTestId("notice-toast")).toBeNull();
  });

  it("shows no notice and leaves Settings > Updates unchanged when offline", async () => {
    tauri.invoke.mockImplementation(async (command: string) => {
      if (command === "check_update") throw new Error("offline");
      return null;
    });

    await renderApp();
    await waitFor(() => expect(tauri.invoke).toHaveBeenCalledWith("check_update"));
    expect(screen.queryByTestId("notice-toast")).toBeNull();

    ui.showSettings("updates");
    await screen.findByTestId("updates-check");
    expect(screen.queryByText("Couldn’t check for updates.")).toBeNull();
    expect(updates.phase).toBe("idle");
  });

  it("renders the automatic updates switch on by default, toggles with keyboard, persists, and keeps manual check working", async () => {
    render(UpdatesPanel);
    const toggle = screen.getByRole("switch", { name: "Check for updates automatically" });
    expect(toggle).toHaveAttribute("aria-checked", "true");

    toggle.focus();
    await userEvent.keyboard(" ");
    expect(toggle).toHaveAttribute("aria-checked", "false");
    expect(JSON.parse(localStorage.getItem(UPDATES_STORAGE_KEY) ?? "{}")).toMatchObject({ autoCheck: false });

    // Remount keeps the saved setting.
    cleanup();
    updates.load();
    render(UpdatesPanel);
    expect(screen.getByRole("switch", { name: "Check for updates automatically" })).toHaveAttribute("aria-checked", "false");

    // Manual button still works when automatic checking is off.
    tauri.invoke.mockResolvedValueOnce({ version: "3.1.0", notes: "Manual check", manual: false });
    await userEvent.click(screen.getByTestId("updates-check"));
    expect(await screen.findByText("Version 3.1.0 is available.")).toBeVisible();
  });

  it("renders Arabic copy and RTL-safe switch and notice controls", async () => {
    i18n.setLocale("ar");
    expect(document.documentElement.dir).toBe("rtl");

    tauri.invoke.mockImplementation(async (command: string) => {
      if (command === "check_update") return { version: "2.0.0", notes: null, manual: false };
      return null;
    });

    await renderApp();
    const notice = await screen.findByTestId("notice-toast");
    expect(notice).toHaveTextContent("الإصدار 2.0.0 من تمّا متاح.");
    expect(screen.getByTestId("notice-action")).toHaveTextContent("عرض التحديث");
    expect(screen.getByTestId("notice-toast-dismiss")).toHaveAttribute("aria-label", "إغلاق");

    await userEvent.click(screen.getByTestId("notice-action"));
    const toggle = await screen.findByRole("switch", { name: "البحث عن تحديثات تلقائيًا" });
    expect(toggle).toHaveAttribute("aria-checked", "true");
    const thumb = toggle.querySelector("span");
    expect(thumb?.className).toContain("rtl:-translate-x-[18px]");
  });
});
