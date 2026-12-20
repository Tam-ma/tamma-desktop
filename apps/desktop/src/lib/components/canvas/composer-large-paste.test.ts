import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { tammaAi } from "../../brain/brain.svelte";
import {
  LARGE_PASTE_CHARS,
  LARGE_PASTE_LINES,
  MAX_PASTED_ATTACHMENTS,
  MAX_PASTED_ATTACHMENT_BYTES,
  shouldConvertPasteToFile,
} from "../../chat/pasted-attachments";
import type { StoredEvent } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import Composer from "./Composer.svelte";
import OrcRow from "./OrcRow.svelte";

function pasteEvent(text: string): ClipboardEvent {
  const ev = new Event("paste", { bubbles: true, cancelable: true }) as ClipboardEvent;
  Object.defineProperty(ev, "clipboardData", {
    value: {
      getData: (type: string) => (type === "text/plain" ? text : ""),
    },
  });
  return ev;
}

describe("Composer large-paste to file attachment", () => {
  beforeEach(() => {
    Object.assign(daemon.state, initialDaemonState());
    daemon.state.activeProjectId = "repo";
    daemon.chatSessions = {};
    ui.setDraft("repo", "");
    ui.setAttachments("repo", []);
    ui.usageCard = false;
    tammaAi.status = null;
    vi.spyOn(tammaAi, "refresh").mockResolvedValue(undefined);
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    ui.setDraft("repo", "");
    ui.setAttachments("repo", []);
    tammaAi.status = null;
  });

  it("leaves short pastes in the composer textarea untouched", () => {
    expect(shouldConvertPasteToFile("hello world")).toBe(false);
    render(Composer);
    const box = screen.getByTestId("composer-input");
    const ev = pasteEvent("short snippet\nline 2");
    box.dispatchEvent(ev);
    expect(ev.defaultPrevented).toBe(false);
    expect(screen.queryByTestId("composer-attachments")).toBeNull();
  });

  it("converts long pastes (by chars or lines) into removable, previewable file chips", async () => {
    render(Composer);
    const box = screen.getByTestId("composer-input");

    const byLines = Array.from({ length: LARGE_PASTE_LINES }, (_, i) => `log line ${i + 1}`).join("\n");
    const ev1 = pasteEvent(byLines);
    box.dispatchEvent(ev1);
    expect(ev1.defaultPrevented).toBe(true);

    const byChars = "a".repeat(LARGE_PASTE_CHARS);
    const ev2 = pasteEvent(byChars);
    box.dispatchEvent(ev2);
    expect(ev2.defaultPrevented).toBe(true);

    await waitFor(() => expect(screen.getAllByTestId("composer-attachment-chip")).toHaveLength(2));
    const chips = screen.getAllByTestId("composer-attachment-chip");
    expect(chips[0]).toHaveAttribute("data-attachment", "pasted-1.txt");
    expect(chips[1]).toHaveAttribute("data-attachment", "pasted-2.txt");

    // Toggle inline preview of pasted-1.txt
    const toggles = screen.getAllByTestId("composer-attachment-preview-toggle");
    await fireEvent.click(toggles[0]!);
    expect(screen.getByTestId("composer-attachment-preview")).toHaveTextContent("log line 1");
    expect(screen.getByTestId("composer-attachment-preview")).toHaveTextContent(`log line ${LARGE_PASTE_LINES}`);

    // Remove pasted-1.txt closes its preview and leaves pasted-2.txt
    const removes = screen.getAllByTestId("composer-attachment-remove");
    await fireEvent.click(removes[0]!);
    await waitFor(() => expect(screen.getAllByTestId("composer-attachment-chip")).toHaveLength(1));
    expect(screen.queryByTestId("composer-attachment-preview")).toBeNull();
    expect(screen.getByTestId("composer-attachment-chip")).toHaveAttribute("data-attachment", "pasted-2.txt");
  });

  it("allows sending attachment-only messages and restores staged files if send fails", async () => {
    let rejectSend: ((err: unknown) => void) | null = null;
    const sendSpy = vi.spyOn(daemon, "enqueueChat").mockImplementation(
      () => new Promise((_, reject) => { rejectSend = reject; }),
    );
    render(Composer);
    const box = screen.getByTestId("composer-input");
    const big = Array.from({ length: LARGE_PASTE_LINES + 5 }, (_, i) => `stack frame ${i + 1}`).join("\n");
    box.dispatchEvent(pasteEvent(big));

    await waitFor(() => expect(screen.getByTestId("composer-send")).not.toBeDisabled());
    await fireEvent.click(screen.getByTestId("composer-send"));

    await waitFor(() => expect(sendSpy).toHaveBeenCalledTimes(1));
    expect(sendSpy.mock.calls[0]?.[0]).toBe("");
    const sentAttachments = sendSpy.mock.calls[0]?.[3];
    expect(sentAttachments).toHaveLength(1);
    expect(sentAttachments?.[0]?.name).toBe("pasted-1.txt");
    expect(sentAttachments?.[0]?.content).toBe(big);

    // Failure restores the staged attachment chip cleanly
    rejectSend!(new Error("network down"));
    await waitFor(() => expect(screen.getAllByTestId("composer-attachment-chip")).toHaveLength(1));
    expect(screen.getByRole("alert")).toBeInTheDocument();
  });

  it("rejects oversized pastes or more than the maximum number of pasted files", async () => {
    render(Composer);
    const box = screen.getByTestId("composer-input");

    box.dispatchEvent(pasteEvent("x".repeat(MAX_PASTED_ATTACHMENT_BYTES + 10)));
    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("too large"));
    expect(screen.queryByTestId("composer-attachments")).toBeNull();

    const chunk = Array.from({ length: LARGE_PASTE_LINES }, (_, i) => `row ${i}`).join("\n");
    for (let i = 0; i < MAX_PASTED_ATTACHMENTS; i++) {
      box.dispatchEvent(pasteEvent(chunk));
    }
    await waitFor(() => expect(screen.getAllByTestId("composer-attachment-chip")).toHaveLength(MAX_PASTED_ATTACHMENTS));

    box.dispatchEvent(pasteEvent(chunk));
    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("At most 8"));
  });

  it("projects ORC.MESSAGE.SUBMITTED with attachments and renders clickable file chips in OrcRow", async () => {
    const state = initialDaemonState();
    const ev: StoredEvent = {
      seq: "10",
      event_id: "ev-att-1",
      type: "ORC.MESSAGE.SUBMITTED",
      schema_version: 1,
      recorded_at: "2026-12-11T12:00:00Z",
      correlation_id: "c-1",
      payload: {
        projectId: "repo",
        text: "Investigate this trace",
        author: "user",
        commandId: "cmd-att-1",
        attachments: [
          {
            id: "att-1",
            name: "pasted-1.txt",
            sizeBytes: 2048,
            lineCount: 42,
            preview: "Error: boom at line 1",
          },
        ],
      },
      tags: [{ key: "projectId", value: "repo" }],
    };

    applyStoredEvents(state, [ev], false, []);
    const rows = state.threads["repo"] ?? [];
    expect(rows).toHaveLength(1);
    const row = rows[0]!;
    expect(row.kind).toBe("message");
    if (row.kind !== "message") throw new Error("expected message");
    expect(row.attachments).toHaveLength(1);
    expect(row.attachments?.[0]?.name).toBe("pasted-1.txt");

    render(OrcRow, { props: { item: row } });
    const chip = screen.getByTestId("user-message-attachment-chip");
    expect(chip).toHaveTextContent("pasted-1.txt");
    expect(chip).toHaveTextContent("42 lines");
    expect(chip).toHaveTextContent("2.0 KB");
    expect(screen.queryByTestId("user-message-attachment-preview")).toBeNull();

    await fireEvent.click(chip);
    expect(screen.getByTestId("user-message-attachment-preview")).toHaveTextContent("Error: boom at line 1");
  });
});
