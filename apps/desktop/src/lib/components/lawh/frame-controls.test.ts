import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { tick } from "svelte";
import type { BridgeRequest } from "@tamma/lawh-viewer";
import { daemon } from "../../stores/daemon.svelte";
import LawhFrame from "./LawhFrame.svelte";

const origin = "https://content.example.invalid";
function show() {
  vi.stubEnv("VITE_LAWH_CONTENT_ORIGIN", origin);
  render(LawhFrame, { title: "Release plan", contentUrl: origin + "/release/page" });
  return screen.getByTitle<HTMLIFrameElement>("Release plan");
}
async function send(frame: HTMLIFrameElement, request: BridgeRequest) {
  window.dispatchEvent(new MessageEvent("message", { source: frame.contentWindow, origin: "null",
    data: { v: 1, generation: 1, request } }));
  await tick();
}
afterEach(() => {
  cleanup();
  vi.unstubAllEnvs();
  vi.restoreAllMocks();
});

it.each([
  ["", null, "This decision has no rendered page."],
  ["", origin + "/release", "no content address"],
  [origin, "https://elsewhere.example.invalid/release", "unexpected origin"],
])("explains the unavailable page (%s, %s)", (configured, contentUrl, explanation) => {
  vi.stubEnv("VITE_LAWH_CONTENT_ORIGIN", configured ?? "");
  render(LawhFrame, { title: "Plan", contentUrl });
  expect(screen.queryByTestId("lawh-frame")).toBeNull();
  expect(screen.getByTestId("lawh-frame-unavailable")).toHaveTextContent(explanation!);
});

it.each(["image", "svg", "video"] as const)("opens %s from the page, zooms it and closes the lightbox", async kind => {
  const frame = show();
  await send(frame, { type: "outline", entries: [{ id: "intro", level: 1, title: "Overview" }] });
  expect(screen.getByRole("navigation")).toHaveTextContent("Overview");
  await send(frame, { type: "media", index: 2, kind });
  const box = screen.getByTestId("lawh-lightbox");
  const item = box.querySelector(kind === "video" ? "video" : "img");
  expect(item).toHaveAttribute("src", origin + "/release/media/2");
  await fireEvent.click(within(box).getByRole("button", { name: "Zoom in" }));
  expect(item).toHaveStyle({ transform: "scale(1.5) translate(0%, 0%)" });
  await fireEvent.click(within(box).getByRole("button", { name: "Zoom out" }));
  expect(item).toHaveStyle({ transform: "scale(1) translate(0%, 0%)" });
  await fireEvent.click(within(box).getByRole("button", { name: "Close" }));
  expect(box).toHaveAttribute("data-state", "closed");
});

it("keeps link confirmation open on a broker error and retries the displayed address", async () => {
  const frame = show();
  frame.focus();
  await fireEvent.blur(window);
  const href = "https://docs.example.invalid/guide";
  const request = vi.spyOn(daemon, "request").mockRejectedValueOnce(new Error("Browser unavailable")).mockResolvedValue(null);
  await send(frame, { type: "link", href });
  const confirmation = screen.getByTestId("lawh-link-dialog");
  const dialog = within(confirmation);
  expect(dialog.getByText(href)).toBeVisible();
  expect(request).not.toHaveBeenCalled();
  const open = dialog.getByRole("button", { name: /open/i });
  await fireEvent.click(open);
  expect(dialog.getByRole("alert")).toHaveTextContent("Browser unavailable");
  await fireEvent.click(open);
  expect(request.mock.calls).toEqual([["open_external", { url: href }], ["open_external", { url: href }]]);
  expect(confirmation).toHaveAttribute("data-state", "closed");
});
