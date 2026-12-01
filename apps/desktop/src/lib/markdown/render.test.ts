import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { renderMarkdown, safeExternalHref } from "./render";
import MarkdownText from "../components/primitives/MarkdownText.svelte";
import OrcRow from "../components/canvas/OrcRow.svelte";
import { daemon } from "../stores/daemon.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("safeExternalHref", () => {
  it("allows https and loopback http, rejecting unsafe schemes and embedded credentials", () => {
    expect(safeExternalHref("https://tamma.dev/docs")).toBe("https://tamma.dev/docs");
    expect(safeExternalHref("http://localhost:5173/app")).toBe("http://localhost:5173/app");
    expect(safeExternalHref("http://127.0.0.1:8080")).toBe("http://127.0.0.1:8080/");
    expect(safeExternalHref("http://example.com")).toBeNull();
    expect(safeExternalHref("javascript:alert(1)")).toBeNull();
    expect(safeExternalHref("data:text/html,<script>alert(1)</script>")).toBeNull();
    expect(safeExternalHref("file:///etc/passwd")).toBeNull();
    expect(safeExternalHref("https://user:secret@example.com")).toBeNull();
  });
});

describe("renderMarkdown", () => {
  it("renders bold, italic, inline code, fenced code blocks, lists, and safe links", () => {
    const src = [
      "I updated **pageCount** in *pagination* using `Math.ceil(total / perPage)`.",
      "",
      "- Added boundary test",
      "- Added negative `perPage` check",
      "",
      "```ts",
      "export function pageCount(total: number, perPage: number) {",
      "  return Math.ceil(total / perPage);",
      "}",
      "```",
      "",
      "See [the docs](https://tamma.dev/docs) for details.",
    ].join("\n");

    const html = renderMarkdown(src);
    const wrap = document.createElement("div");
    wrap.innerHTML = html;

    expect(wrap.querySelector("strong")?.textContent).toBe("pageCount");
    expect(wrap.querySelector("em")?.textContent).toBe("pagination");
    expect(wrap.querySelector("code")?.textContent).toBe("Math.ceil(total / perPage)");
    expect(wrap.querySelectorAll("ul > li")).toHaveLength(2);
    expect(wrap.querySelector("pre > code")?.textContent).toContain("Math.ceil(total / perPage)");
    const link = wrap.querySelector("a");
    expect(link?.getAttribute("href")).toBe("https://tamma.dev/docs");
    expect(link?.getAttribute("rel")).toBe("noopener noreferrer");
    expect(wrap.textContent).not.toContain("**pageCount**");
  });

  it("blocks XSS payloads (scripts, event handlers, dangerous tags, unsafe URI schemes)", () => {
    const payloads = [
      "<script>alert(1)</script>",
      '<img src="x" onerror="alert(1)">',
      '<svg onload="alert(1)"><script>alert(2)</script></svg>',
      '<iframe src="https://evil.example"></iframe>',
      '<a href="javascript:alert(1)" onclick="alert(2)">click me</a>',
      "[click](javascript:alert(1))",
      "[data](data:text/html,<script>alert(1)</script>)",
      "[localfile](file:///etc/passwd)",
      "[plainhttp](http://evil.example/phish)",
      '<b onmouseover="alert(1)" style="color:red">hi</b>',
      '![pixel](https://tracker.example/pixel.png)',
    ];

    for (const payload of payloads) {
      const html = renderMarkdown(payload);
      const wrap = document.createElement("div");
      wrap.innerHTML = html;

      expect(wrap.querySelector("script"), payload).toBeNull();
      expect(wrap.querySelector("img"), payload).toBeNull();
      expect(wrap.querySelector("svg"), payload).toBeNull();
      expect(wrap.querySelector("iframe"), payload).toBeNull();

      for (const el of wrap.querySelectorAll("*")) {
        for (const attr of [...el.attributes]) {
          expect(attr.name.toLowerCase().startsWith("on"), `${payload} attr ${attr.name}`).toBe(false);
          expect(attr.name.toLowerCase(), `${payload} style`).not.toBe("style");
        }
        const href = el.getAttribute("href");
        if (href !== null) {
          expect(safeExternalHref(href), `${payload} href ${href}`).not.toBeNull();
        }
      }
    }
  });
});

describe("MarkdownText and OrcRow chat replies", () => {
  it.each(["primary", "middle"])("confirms a %s click on a formatted assistant message link before opening it", async (button) => {
    const req = vi.spyOn(daemon, "request").mockResolvedValue(null as never);
    render(OrcRow, {
      props: {
        item: {
          kind: "message",
          id: "m-1",
          role: "orc",
          author: "Tamma",
          text: "Ready to update **pageCount** (`src/page.js`). Read [guide](https://tamma.dev/guide).",
          at: Date.now(),
          streaming: false,
        },
      },
    });

    const content = screen.getByTestId("markdown-content");
    expect(content.querySelector("strong")?.textContent).toBe("pageCount");
    expect(content.querySelector("code")?.textContent).toBe("src/page.js");
    expect(content.textContent).not.toContain("**");

    // Clicking the link opens the confirmation dialog instead of launching immediately.
    const link = screen.getByRole("link", { name: "guide" });
    if (button === "middle") {
      const event = new MouseEvent("auxclick", { button: 1, bubbles: true, cancelable: true });
      link.dispatchEvent(event);
      expect(event.defaultPrevented).toBe(true);
    } else {
      await userEvent.click(link);
    }
    expect(req).not.toHaveBeenCalled();
    const dialog = await screen.findByTestId("markdown-link-dialog");
    expect(dialog).toHaveTextContent("https://tamma.dev/guide");

    await userEvent.click(screen.getByRole("button", { name: "Open in browser" }));
    await waitFor(() =>
      expect(req).toHaveBeenCalledWith("open_external", {
        url: "https://tamma.dev/guide",
      }),
    );
  });

  it("cancelling external link confirmation does not call open_externally", async () => {
    const req = vi.spyOn(daemon, "request").mockResolvedValue(null as never);
    render(MarkdownText, { props: { text: "Visit [docs](https://tamma.dev/docs)." } });

    await userEvent.click(screen.getByRole("link", { name: "docs" }));
    await screen.findByTestId("markdown-link-dialog");
    await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByTestId("markdown-link-dialog")).toBeNull());
    expect(req).not.toHaveBeenCalled();
  });
});
