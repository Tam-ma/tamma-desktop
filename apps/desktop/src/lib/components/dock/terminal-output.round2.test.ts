import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import TerminalPane from "./TerminalPane.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("selects the newly spawned terminal, reads all pages and restores the first terminal's own output", async () => {
  const terminals = [{ terminal_id: "one", program: "first", exit: null as { code: number } | null }];
  const request = vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    const { op } = args as { op: { op: string; terminal_id?: string; cursor?: { offset: number } } };
    if (op.op === "pty_list") return { terminals: terminals.slice() };
    if (op.op === "pty_spawn") {
      terminals.push({ terminal_id: "two", program: "second", exit: { code: 0 } });
      return {};
    }
    const id = op.terminal_id;
    const continuation = !!op.cursor;
    const data =
      id === "one" ? (continuation ? "" : "first transcript\n") : continuation ? "page two\n" : "page one\n";
    return { epoch: "epoch", next: continuation ? 20 : 10, data: btoa(data), more: id === "two" && !continuation };
  });
  render(TerminalPane);
  await screen.findByText("first transcript");
  await fireEvent.click(screen.getByTestId("terminal-new"));
  expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "pty_spawn", rows: 24, cols: 100 } });
  await screen.findByText("page two");
  expect(screen.getByRole("log")).toHaveTextContent("page one");
  expect(screen.getByTestId("terminal-tab-two")).toHaveAttribute("aria-selected", "true");
  expect(screen.getByTestId("terminal-input")).toBeDisabled();
  await fireEvent.click(screen.getByTestId("terminal-tab-one"));
  expect(screen.getByRole("log")).toHaveTextContent("first transcript");
  expect(screen.queryByText("page two")).toBeNull();
});
it.each(["refused", new Error("refused")])(
  "shows list and creation failures without a phantom tab",
  async (reason) => {
    vi.spyOn(daemon, "request").mockRejectedValue(reason);
    render(TerminalPane);
    expect(await screen.findByRole("alert")).toHaveTextContent("Terminals unavailable: refused");
    await fireEvent.click(screen.getByTestId("terminal-new"));
    expect(await screen.findByTestId("terminal-error")).toHaveTextContent("refused");
    expect(screen.queryByRole("tab")).toBeNull();
  },
);

it("keeps the latest output and reports the actual number of lines evicted at the scrollback limit", async () => {
  const transcript = Array.from({ length: 5001 }, (_, i) => "line-" + i).join("\n") + "\n";
  vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    const { op } = args as { op: { op: string; cursor?: unknown } };
    if (op.op === "pty_list") return { terminals: [{ terminal_id: "test", program: "test", exit: { code: 0 } }] };
    return { epoch: "epoch", next: transcript.length, data: op.cursor ? "" : btoa(transcript), more: false };
  });
  render(TerminalPane);
  const marker = await screen.findByText(/1 older lines dropped/);
  const log = screen.getByRole("log");
  expect(log).toContainElement(marker);
  expect(log.textContent).not.toContain("line-0");
  expect(log.textContent).toContain("line-5000");
});
