import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";
import LineageView from "./LineageView.svelte";

function doc(id: string, revision: number, lineageId: string, inputs: string[] = []) {
  return {
    state: revision === 1 ? "draft" : "accepted",
    envelope: {
      documentId: id,
      documentType: "plan",
      revision,
      lineageId,
      inputIds: inputs,
      schemaVersion: 1,
      parentRevision: revision > 1 ? revision - 1 : null,
      contentDigest: "digest-" + id,
      body: { title: "Title " + id },
    },
  };
}
const old = doc("old", 1, "main");
const head = doc("head", 2, "main");
const child = doc("child", 1, "review", ["old"]);

beforeEach(() => {
  ui.lineageDocument = null;
  ui.notice = null;
  daemon.connection.phase = "connected";
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  ui.closeView();
  ui.lineageDocument = null;
});

it("follows revision links, exports the current generation heads, and opens the Reading Room", async () => {
  const copied: string[] = [];
  vi.stubGlobal(
    "navigator",
    Object.create(navigator, {
      clipboard: {
        value: {
          writeText: async (value: string) => {
            copied.push(value);
          },
        },
      },
    }),
  );
  vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    const { op } = args as { op: { document_id?: string } };
    if (!op.document_id) return { documents: [child, old, head] };
    return {
      document: op.document_id === "child" ? child : head,
      revisions: [head, old],
      children: op.document_id === "child" ? [] : [child],
      transitions: [
        { from: null, to: "draft" },
        { from: "draft", to: "accepted", at: "2026-01-01T00:00:00Z", reason: "Approved" },
      ],
    };
  });
  ui.lineageDocument = "head";
  render(LineageView);
  expect(await screen.findByTestId("lineage-digest")).toHaveTextContent("digest-head");
  expect(screen.getByTestId("lineage-revisions").querySelector("li")).toHaveTextContent("r1");
  expect(screen.queryByTestId("lineage-node-old")).toBeNull();
  await fireEvent.click(screen.getByRole("button", { name: /Plan · r1/ }));
  expect(screen.getByTestId("lineage-digest")).toHaveTextContent("digest-child");
  await fireEvent.keyDown(window, { key: "e", metaKey: true, shiftKey: true });
  expect(copied).toEqual([]);
  await fireEvent.keyDown(window, { key: "E", ctrlKey: true });
  expect(copied).toHaveLength(1);
  expect(copied[0]).toMatch(/Generation 1[\s\S]*`head`[\s\S]*Generation 2[\s\S]*`child`/);
  expect(copied[0]).toContain("inputs: `old`");
  await fireEvent.click(screen.getByTestId("lineage-open-reading-room"));
  expect(ui.view).toBe("inbox");
});

it.each([true, false])(
  "recovers list and detail errors after refreshing (Error instance %s)",
  async (structured) => {
    const failure = structured ? new Error("unavailable") : "unavailable";
    const request = vi
      .spyOn(daemon, "request")
      .mockRejectedValueOnce(failure)
      .mockImplementation(async (_cmd, args) => {
        if ((args as { op: { document_id?: string } }).op.document_id) throw failure;
        return { documents: [head] };
      });
    ui.lineageDocument = "gone";
    render(LineageView);
    expect(await screen.findByRole("alert")).toHaveTextContent("unavailable");
    await fireEvent.input(screen.getByRole("textbox"), { target: { value: "  TEST-3  " } });
    await fireEvent.click(screen.getByRole("button", { name: /load/i }));
    expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "document_lineage", issue_id: "TEST-3" } });
    await fireEvent.click(await screen.findByTestId("lineage-node-head"));
    expect(await screen.findByRole("alert")).toHaveTextContent("unavailable");
    request.mockResolvedValue({ document: head });
    await fireEvent.click(screen.getByTestId("lineage-node-head"));
    expect(await screen.findByTestId("lineage-detail")).toBeVisible();
    expect(screen.queryByRole("alert")).toBeNull();
  },
);

it("makes clipboard failure visible and leaves the selected document in place", async () => {
  vi.spyOn(daemon, "request").mockResolvedValue({ documents: [head] });
  vi.stubGlobal("navigator", Object.create(navigator, { clipboard: { value: undefined } }));
  render(LineageView);
  await screen.findByTestId("lineage-node-head");
  await fireEvent.click(screen.getByRole("button", { name: /export/i }));
  await waitFor(() => expect(ui.notice?.message).toBe("Couldn't copy to the clipboard."));
  expect(screen.getByTestId("lineage-node-head")).toBeVisible();
});

// Regression guard (fixed on main): previously changing issue clears a missing selection, but keeps the previous issue's document detail.
it("clears the old issue's detail when the selected document disappears on refresh", async () => {
  const request = vi
    .spyOn(daemon, "request")
    .mockResolvedValueOnce({ documents: [head] })
    .mockResolvedValueOnce({ document: head })
    .mockResolvedValue({ documents: [child] });
  render(LineageView);
  await fireEvent.click(await screen.findByTestId("lineage-node-head"));
  await screen.findByTestId("lineage-detail");
  await fireEvent.input(screen.getByRole("textbox"), { target: { value: "NEW-1" } });
  await fireEvent.click(screen.getByRole("button", { name: /load/i }));
  await screen.findByTestId("lineage-node-child");
  expect(request.mock.calls.length).toBeGreaterThanOrEqual(3);
  expect(screen.queryByTestId("lineage-detail")).toBeNull();
});

it("does not export before list data exists and shows loading until connected", async () => {
  daemon.connection.phase = "idle";
  const writeText = vi.fn();
  vi.stubGlobal("navigator", Object.create(navigator, { clipboard: { value: { writeText } } }));
  render(LineageView);
  expect(screen.getByRole("status")).toBeVisible();
  expect(screen.getByRole("button", { name: /export/i })).toBeDisabled();
  await fireEvent.keyDown(window, { key: "e", metaKey: true });
  expect(writeText).not.toHaveBeenCalled();
  expect(ui.notice).toBeNull();
});
