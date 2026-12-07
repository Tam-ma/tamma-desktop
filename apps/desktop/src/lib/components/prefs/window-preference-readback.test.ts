import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import PreferencesView from "./PreferencesView.svelte";

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it("leaves the background setting unavailable after a refused read and reloads it on the next visit", async () => {
  daemon.connection.native = true;
  const request = vi.spyOn(daemon, "request").mockRejectedValueOnce(new Error("Shell unavailable")).mockResolvedValue({ closeBehavior: "background" });
  render(PreferencesView, { page: "window" });
  await waitFor(() => expect(request).toHaveBeenCalledWith("shell_info", {}));
  expect(screen.getByTestId("prefs-keep-running")).toBeDisabled();
  cleanup();
  render(PreferencesView, { page: "window" });
  await waitFor(() => expect(screen.getByTestId("prefs-keep-running")).toBeChecked());
  expect(screen.getByTestId("prefs-keep-running")).toBeEnabled();
});
