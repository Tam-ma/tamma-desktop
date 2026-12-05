import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { tick } from "svelte";
import LawhFrame from "./LawhFrame.svelte";

afterEach(() => {
  cleanup();
  vi.unstubAllEnvs();
});
it("opens the published image, resets its zoom from the keyboard and returns focus to the frame", async () => {
  const origin = "https://content.example.invalid";
  vi.stubEnv("VITE_LAWH_CONTENT_ORIGIN", origin);
  render(LawhFrame, { title: "Design", contentUrl: origin + "/docs/page" });
  const frame = screen.getByTitle<HTMLIFrameElement>("Design");
  frame.focus();
  window.dispatchEvent(
    new MessageEvent("message", {
      source: frame.contentWindow,
      origin: "null",
      data: { v: 1, generation: 1, request: { type: "media", index: 3, kind: "image" } },
    }),
  );
  await tick();
  const box = screen.getByTestId("lawh-lightbox");
  await fireEvent.click(within(box).getByRole("button", { name: "Zoom in" }));
  const media = within(box).getByRole("img");
  expect(media).toHaveStyle({ transform: "scale(1.5) translate(0%, 0%)" });
  await fireEvent.keyDown(box, { key: "q" });
  expect(media).toHaveStyle({ transform: "scale(1.5) translate(0%, 0%)" });
  await fireEvent.keyDown(box, { key: "ArrowRight" });
  expect(media).toHaveStyle({ transform: "scale(1) translate(0%, 0%)" });
  await fireEvent.keyDown(box, { key: "Escape" });
  expect(box).toHaveAttribute("data-state", "closed");
  await waitFor(() => expect(frame).toHaveFocus());
});

it("counts an unsupported message version from the displayed document and still accepts its next outline", async () => {
  const origin = "https://content.example.invalid";
  vi.stubEnv("VITE_LAWH_CONTENT_ORIGIN", origin);
  render(LawhFrame, { title: "Notes", contentUrl: origin + "/docs/notes" });
  const frame = screen.getByTitle<HTMLIFrameElement>("Notes");
  const outline = {
    generation: 1,
    request: { type: "outline", entries: [{ id: "intro", level: 1, title: "Introduction" }] },
  };
  window.dispatchEvent(
    new MessageEvent("message", { source: frame.contentWindow, origin: "null", data: { ...outline, v: 0 } }),
  );
  await tick();
  expect(screen.getByTestId("lawh-dropped")).toHaveTextContent("1");
  expect(screen.queryByRole("navigation")).toBeNull();
  window.dispatchEvent(
    new MessageEvent("message", { source: frame.contentWindow, origin: "null", data: { ...outline, v: 1 } }),
  );
  await tick();
  expect(screen.getByRole("navigation")).toHaveTextContent("Introduction");
  expect(screen.getByTestId("lawh-dropped")).toHaveTextContent("1");
});
