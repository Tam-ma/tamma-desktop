import { cleanup, render, screen } from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ServiceInfo } from "../../ipc/types";
import { serviceStateText, uptimeText } from "../../settings/service";
import { daemon } from "../../stores/daemon.svelte";
import ServiceDetails from "../settings/ServiceDetails.svelte";

const own: ServiceInfo = {
  connected: true,
  sessionLive: true,
  launchedByApp: true,
  version: "0.1.25",
  appVersion: "0.1.25",
  matchesApp: true,
  uptimeMs: 2 * 3_600_000 + 14 * 60_000,
};

function serve(answer: ServiceInfo | Error) {
  const calls: string[] = [];
  vi.spyOn(daemon, "request").mockImplementation((async (cmd: string) => {
    calls.push(cmd);
    if (answer instanceof Error) throw answer;
    return answer;
  }) as typeof daemon.request);
  return calls;
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("service details", () => {
  it("shows this app's own service: version, state and uptime", async () => {
    const calls = serve(own);
    render(ServiceDetails);
    expect(await screen.findByTestId("service-version")).toHaveTextContent("0.1.25");
    expect(screen.getByTestId("service-state")).toHaveTextContent("running · session live");
    expect(screen.getByTestId("service-uptime")).toHaveTextContent("2 h 14 min");
    expect(screen.queryByTestId("service-mismatch")).toBeNull();
    expect(calls).toEqual(["daemon_service_info"]);
  });

  it("makes a service from another version, without a live session, visible", async () => {
    serve({ ...own, version: "0.1.21", matchesApp: false, sessionLive: false, uptimeMs: 3 * 86_400_000 + 4 * 3_600_000 });
    render(ServiceDetails);
    expect(await screen.findByTestId("service-mismatch")).toHaveTextContent("not this app's version (0.1.25)");
    expect(screen.getByTestId("service-state")).toHaveTextContent("no live session");
    expect(screen.getByTestId("service-uptime")).toHaveTextContent("3 d 4 h");
  });

  it("says when nothing answers and when the details cannot be read", async () => {
    serve({ ...own, connected: false, sessionLive: false, launchedByApp: null, version: null, matchesApp: null, uptimeMs: null });
    render(ServiceDetails);
    expect(await screen.findByTestId("service-state")).toHaveTextContent("not connected");
    expect(screen.queryByTestId("service-uptime")).toBeNull();
    cleanup();
    serve(new Error("not available"));
    render(ServiceDetails);
    expect(await screen.findByTestId("service-details-unavailable")).toBeInTheDocument();
  });

  it("asks again when Details is opened, keeping only the latest answer", async () => {
    let next: ServiceInfo = own;
    const calls: string[] = [];
    vi.spyOn(daemon, "request").mockImplementation((async (cmd: string) => {
      calls.push(cmd);
      return next;
    }) as typeof daemon.request);
    const host = document.createElement("details");
    document.body.appendChild(host);
    render(ServiceDetails, { target: host });
    expect(await screen.findByTestId("service-uptime")).toHaveTextContent("2 h 14 min");
    const before = calls.length;
    next = { ...own, uptimeMs: 3 * 3_600_000 };
    host.open = true;
    host.dispatchEvent(new Event("toggle"));
    await vi.waitFor(() => expect(screen.getByTestId("service-uptime")).toHaveTextContent("3 h"));
    expect(calls.length).toBeGreaterThan(before);
    host.remove();
  });

  it("words state and uptime plainly", () => {
    expect(uptimeText(30_000)).toBe("under a minute");
    expect(uptimeText(5 * 60_000)).toBe("5 min");
    expect(uptimeText(3_600_000)).toBe("1 h");
    expect(uptimeText(86_400_000)).toBe("1 d");
    expect(serviceStateText({ ...own, connected: false })).toBe("not connected");
    expect(serviceStateText({ ...own, launchedByApp: false, sessionLive: false })).toBe(
      "running · no live session · started from the command line",
    );
  });
});
