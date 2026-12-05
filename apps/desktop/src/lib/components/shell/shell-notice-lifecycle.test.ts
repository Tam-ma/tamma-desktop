import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { tick } from "svelte";
import App from "../../../App.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import TitleBar from "./TitleBar.svelte";

afterEach(() => { cleanup(); vi.useRealTimers(); ui.notice = null; daemon.retry = null; });

it("dismisses an actionable error without executing its action", async () => {
  render(App, { transport: new DemoTransport({ replyDelayMs: 0 }) });
  await screen.findByTestId("orc-stream");
  const run = vi.fn();
  ui.notice = { level: "error", message: "Could not select the folder", action: { label: "Choose again", run } };
  expect(await screen.findByTestId("notice-action")).toHaveTextContent("Choose again");
  await fireEvent.click(screen.getByTestId("notice-toast-dismiss"));
  expect(screen.queryByTestId("notice-toast")).toBeNull();
  expect(ui.notice).toBeNull();
  expect(run).not.toHaveBeenCalled();
});

it("keeps a newer reconnect result visible for its own four seconds", async () => {
  vi.useFakeTimers();
  daemon.state = initialDaemonState();
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  daemon.retry = { phase: "connected", at: 1, code: null };
  render(TitleBar);
  expect(screen.getByTestId("titlebar-reconnect-result")).toBeVisible();
  await vi.advanceTimersByTimeAsync(3000);
  daemon.retry = { phase: "connected", at: 2, code: null };
  await tick();
  await vi.advanceTimersByTimeAsync(1000);
  expect(screen.getByTestId("titlebar-reconnect-result")).toBeVisible();
  await vi.advanceTimersByTimeAsync(3000);
  expect(screen.queryByTestId("titlebar-reconnect-result")).toBeNull();
});
