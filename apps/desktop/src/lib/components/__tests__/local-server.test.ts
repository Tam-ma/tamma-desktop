/**
 * Local servers (`net.listen.local`) in Desktop: never asked, so no card; the Settings off switch.
 * Only the person's clicks send the ops.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import { parseLocalServer } from "../../settings/local-server";
import { daemon } from "../../stores/daemon.svelte";
import LocalServerSetting from "../settings/LocalServerSetting.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const ops = (request: { mock: { calls: unknown[][] } }) =>
  request.mock.calls.filter((c) => c[0] === "daemon_call").map((c) => (c[1] as { op: Record<string, unknown> }).op);

describe("local servers", () => {
  it("parses the setting, reading anything unexpected as off and unsupported", () => {
    expect(parseLocalServer({ enabled: true, reach: "host_loopback" })).toEqual({ enabled: true, reach: "host_loopback" });
    expect(parseLocalServer({ enabled: false, reach: "private" })).toEqual({ enabled: false, reach: "private" });
    expect(parseLocalServer({ enabled: "yes", reach: "none" })).toEqual({ enabled: false, reach: "unsupported" });
    expect(parseLocalServer(null)).toEqual({ enabled: false, reach: "unsupported" });
  });

  it("Settings turns local servers off and on", async () => {
    let enabled = true;
    const request = vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const op = (args as { op: { op: string; enabled?: boolean } }).op;
      if (op.op === "sandbox_local_server_set") enabled = op.enabled === true;
      return { enabled, reach: "host_loopback" };
    });
    render(LocalServerSetting);
    const toggle = await screen.findByTestId("local-server-toggle");
    await waitFor(() => expect(toggle).toBeChecked());
    expect(screen.getByTestId("local-server-reach")).toHaveTextContent(i18n.t("localServer.exposure"));
    await userEvent.click(toggle);
    await waitFor(() => expect(toggle).not.toBeChecked());
    await userEvent.click(toggle);
    await waitFor(() => expect(toggle).toBeChecked());
    expect(ops(request)).toEqual([
      { op: "sandbox_local_server_get" },
      { op: "sandbox_local_server_set", enabled: false },
      { op: "sandbox_local_server_set", enabled: true },
    ]);
  });

  it("Settings says what the turn's commands reach, and when the setting has no effect", async () => {
    vi.spyOn(daemon, "request").mockResolvedValue({ enabled: true, reach: "private" });
    render(LocalServerSetting);
    expect(await screen.findByTestId("local-server-toggle")).toBeChecked();
    expect(screen.getByTestId("local-server-reach")).toHaveTextContent(i18n.t("localServer.private"));
    cleanup();
    vi.spyOn(daemon, "request").mockResolvedValue({ enabled: true, reach: "none" });
    render(LocalServerSetting);
    expect(await screen.findByTestId("local-server-unsupported")).toHaveTextContent(i18n.t("localServer.unsupported"));
    expect(screen.queryByTestId("local-server-toggle")).not.toBeInTheDocument();
  });
});
