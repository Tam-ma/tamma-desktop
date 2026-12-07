import { cleanup, render, waitFor } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import StatusBar from "../status/StatusBar.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  daemon.connection.native = false;
});

it("polls the host report-only, so the heartbeat never starts the service", async () => {
  const request = vi.spyOn(daemon, "request").mockResolvedValue({ connected: false } as never);
  daemon.connection.native = true;
  render(StatusBar);
  await waitFor(() => expect(request).toHaveBeenCalledWith("daemon_status", { reportOnly: true }));
  expect(request).not.toHaveBeenCalledWith("daemon_status", {});
});
