import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { daemon } from "../../../stores/daemon.svelte";
import { FOCUS_REFRESH_MS, onWindowFocus, resetFocusRefresh, takeFocusRefresh, TOOLS_REFRESHED_EVENT } from "./toolRefresh";

describe("toolRefresh", () => {
  beforeEach(() => {
    resetFocusRefresh();
    daemon.connection = { ...daemon.connection, phase: "connected" };
  });
  afterEach(() => vi.restoreAllMocks());

  it("reads the tools again on focus at most once a minute", () => {
    const start = 10 * FOCUS_REFRESH_MS;
    expect(takeFocusRefresh(start)).toBe(true);
    expect(takeFocusRefresh(start + 1_000)).toBe(false);
    expect(takeFocusRefresh(start + FOCUS_REFRESH_MS - 1)).toBe(false);
    expect(takeFocusRefresh(start + FOCUS_REFRESH_MS)).toBe(true);
  });

  it("asks the daemon (cached, not forced) and tells Settings to check again", async () => {
    const request = vi.spyOn(daemon, "request").mockResolvedValue({ refreshed: true });
    const seen = vi.fn();
    window.addEventListener(TOOLS_REFRESHED_EVENT, seen);
    onWindowFocus(10 * FOCUS_REFRESH_MS);
    onWindowFocus(10 * FOCUS_REFRESH_MS + 5_000);
    await vi.waitFor(() => expect(seen).toHaveBeenCalledTimes(1));
    expect(request).toHaveBeenCalledTimes(1);
    expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "provider_tools_refresh", force: false } });
    window.removeEventListener(TOOLS_REFRESHED_EVENT, seen);
  });
});
