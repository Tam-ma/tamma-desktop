import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { UiStore, ui } from "../../stores/ui.svelte";
import PreferencesView from "./PreferencesView.svelte";

beforeEach(() => { daemon.connection.native = true; ui.notice = null; localStorage.clear(); ui.load(); ui.showSettings("appearance", "window"); });
afterEach(() => { cleanup(); vi.restoreAllMocks(); i18n.setExperimental([]); });

it("reads and persists the native background preference in both directions", async () => {
  let behavior = "background";
  vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
    if (cmd === "shell_info") return { closeBehavior: behavior };
    if (cmd === "set_close_behavior" && "behavior" in args) {
      behavior = args.behavior;
      return behavior;
    }
    throw new Error("Unexpected request");
  });
  render(PreferencesView, { props: { page: "window" } });
  const checkbox = screen.getByTestId("prefs-keep-running");
  await waitFor(() => expect(checkbox).toBeChecked());
  await fireEvent.click(checkbox);
  expect(behavior).toBe("quit");
  await fireEvent.click(checkbox);
  expect(behavior).toBe("background");
});

it("announces a failed native write", async () => {
  vi.spyOn(daemon, "request").mockResolvedValueOnce({ closeBehavior: "quit" }).mockRejectedValueOnce(new Error("Refused"));
  render(PreferencesView, { props: { page: "window" } });
  const checkbox = screen.getByTestId("prefs-keep-running");
  await waitFor(() => expect(checkbox).toBeEnabled());
  await fireEvent.click(checkbox);
  expect(ui.notice).toEqual({ level: "error", message: i18n.t("app.settingError") });
});

// BUG: the checkbox retains the browser's toggled value after a rejected native preference write.
it.fails("restores the saved checkbox value when the native write is refused", async () => {
  vi.spyOn(daemon, "request").mockResolvedValueOnce({ closeBehavior: "quit" }).mockRejectedValueOnce(new Error("Refused"));
  render(PreferencesView, { props: { page: "window" } });
  const checkbox = screen.getByTestId("prefs-keep-running");
  await waitFor(() => expect(checkbox).toBeEnabled());
  await fireEvent.click(checkbox);
  expect(checkbox).not.toBeChecked();
});

it.each([
  [[], "decision or diff"], [["browser"], "decision, diff or preview"],
  [["simulator"], "decision, diff or simulator"], [["browser", "simulator"], "decision, diff, preview or simulator"],
] as const)("lists only enabled side-panel triggers and saves its toggle", async (flags, expected) => {
  daemon.connection.native = false;
  i18n.setExperimental(flags);
  render(PreferencesView, { props: { page: "window" } });
  expect(screen.queryByTestId("prefs-keep-running")).toBeNull();
  expect(screen.getByTestId("prefs-panels")).toHaveTextContent(expected);
  const before = ui.autoOpen;
  await fireEvent.click(screen.getByTestId("toggle-auto-open"));
  const saved = new UiStore(localStorage);
  saved.load();
  expect(saved.autoOpen).toBe(!before);
  await fireEvent.click(screen.getByTestId("prefs-rerun-welcome"));
  expect(ui.view).toBe("welcome");
});
