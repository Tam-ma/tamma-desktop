import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import type { MessageItem } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import OrcThread from "./OrcThread.svelte";

function message(index: number): MessageItem {
  return { kind: "message", role: "user", id: String(index), text: "Message " + index,
    at: index, author: "You", streaming: false };
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  Object.assign(daemon.state, initialDaemonState());
});

it("opens long conversations at the newest message and follows appends until the person scrolls up", async () => {
  vi.useFakeTimers();
  // jsdom has no layout: read the virtualizer's real spacer height and apply its requested offsets.
  vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(function (this: HTMLElement) {
    return parseFloat((this.firstElementChild as HTMLElement | null)?.style.height ?? "") || 0;
  });
  // Browsers clamp the offset when row measurement shrinks the spacer.
  const offsets = new WeakMap<Element, number>();
  vi.spyOn(Element.prototype, "scrollTop", "get").mockImplementation(function (this: HTMLElement) {
    return Math.min(offsets.get(this) ?? 0, Math.max(0, this.scrollHeight - this.clientHeight));
  });
  vi.spyOn(Element.prototype, "scrollTop", "set").mockImplementation(function (this: HTMLElement, value) {
    offsets.set(this, value);
  });
  vi.spyOn(Element.prototype, "scrollTo").mockImplementation(function (this: HTMLElement, opts: ScrollToOptions | number) {
    if (typeof opts === "object" && opts.top !== undefined) this.scrollTop = opts.top;
  });
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.activeProjectId = "p";
  daemon.state.threads["p"] = Array.from({ length: 80 }, (_, i) => message(i));
  render(OrcThread);
  const log = screen.getByTestId("orc-stream");
  async function settleScroll() {
    await tick();
    await vi.advanceTimersByTimeAsync(64);
    await fireEvent.scroll(log);
    await tick();
  }
  await settleScroll();
  expect(log.scrollHeight).toBeGreaterThan(log.clientHeight);
  expect(log.scrollTop).toBe(log.scrollHeight - log.clientHeight);
  expect(screen.getByText("Message 79")).toBeInTheDocument();
  daemon.state.threads["p"].push(message(80));
  await settleScroll();
  expect(log.scrollTop).toBe(log.scrollHeight - log.clientHeight);
  expect(screen.getByText("Message 80")).toBeInTheDocument();

  log.scrollTop = 0;
  await fireEvent.scroll(log);
  daemon.state.threads["p"].push(message(81));
  await settleScroll();
  expect(log.scrollTop).toBe(0);
  expect(screen.getByText("Message 0")).toBeInTheDocument();
});
