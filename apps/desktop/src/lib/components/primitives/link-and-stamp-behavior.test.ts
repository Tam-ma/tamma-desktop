import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import * as external from "../../shell/open-external";
import MarkdownText from "./MarkdownText.svelte";
import TamStamp from "./TamStamp.svelte";

afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });
const text = "Read [guide](https://example.org/help) for details.";

it("routes only regular and middle link clicks to an embedding surface", async () => {
  const links: string[] = [];
  render(MarkdownText, { props: { text, onLinkClick: url => links.push(url) } });
  const link = screen.getByRole("link");
  await fireEvent(link, new MouseEvent("auxclick", { button: 2, bubbles: true }));
  await fireEvent.click(screen.getByTestId("markdown-content"));
  expect(links).toEqual([]);
  await fireEvent(link, new MouseEvent("auxclick", { button: 1, bubbles: true }));
  await fireEvent.click(link);
  expect(links).toEqual(["https://example.org/help", "https://example.org/help"]);
  expect(screen.queryByTestId("markdown-link-dialog")).toBeNull();
});

it.each([new Error("No browser"), "No browser"])("keeps the link available for retry when the browser refuses to open it", async reason => {
  vi.spyOn(external, "openExternal").mockRejectedValueOnce(reason).mockResolvedValueOnce(null);
  render(MarkdownText, { props: { text } });
  await fireEvent.click(screen.getByRole("link"));
  await fireEvent.click(screen.getByTestId("link-confirm-open"));
  expect(screen.getByRole("alert")).toHaveTextContent("No browser");
  await fireEvent.click(screen.getByTestId("link-confirm-open"));
  expect(screen.queryByTestId("markdown-link-dialog")).toBeNull();
});

it("dismisses the stamp tooltip on Escape and can show it again without a media-query API", async () => {
  vi.stubGlobal("matchMedia", undefined);
  render(TamStamp);
  const stamp = screen.getByTestId("tam-stamp");
  expect(stamp).toHaveAttribute("data-motion", "animate");
  await fireEvent.focus(stamp);
  await fireEvent.keyDown(stamp, { key: "Tab" });
  expect(screen.getByRole("tooltip")).toHaveTextContent("Done");
  await fireEvent.keyDown(stamp, { key: "Escape" });
  expect(screen.queryByRole("tooltip")).toBeNull();
  await fireEvent.mouseEnter(stamp);
  expect(screen.getByRole("tooltip")).toHaveTextContent("Done");
});
