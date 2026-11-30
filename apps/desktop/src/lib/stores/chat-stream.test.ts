import { cleanup, render, screen, within } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import OrcThread from "../components/canvas/OrcThread.svelte";
import { normalizeTurnPage } from "../usage/provider-setup";
import { appendChatTurnEvents, settleCommittedTurn, streamToOrcItems } from "./chat-stream";
import { daemon } from "./daemon.svelte";
import { initialDaemonState } from "./reducer";

describe("chat streaming segments", () => {
  beforeEach(() => {
    daemon.stop();
    Object.assign(daemon.state, initialDaemonState());
    daemon.state.projects = [
      { id: "shop", name: "shop", branch: "main", currentTask: "", pendingDecisions: 0, completed: false, registered: true, scratch: false, pr: null, status: "idle", activeSubThreads: 0 },
    ];
    daemon.state.activeProjectId = "shop";
    daemon.state.threads = {
      shop: [
        { kind: "message", id: "u-1", role: "user", author: "you", text: "Fix pageCount", at: 100, streaming: false },
      ],
    };
    daemon.chatStreams = {};
    daemon.chatSessions = {};
    daemon.connection.phase = "connected";
    daemon.state.live = { state: "connected", daemon: null, reason: null };
  });

  afterEach(() => {
    cleanup();
    daemon.chatStreams = {};
    daemon.chatSessions = {};
  });

  it("keeps earlier prose and inserts a tool line between text segments within a turn", () => {
    const page1 = normalizeTurnPage({
      turn_id: "t-1",
      status: "running",
      next_after_seq: 2,
      events: [
        { seq: 1, event: { type: "text_delta", text: "Checking " } },
        { seq: 2, event: { type: "text_delta", text: "package.json." } },
      ],
    });
    let stream = appendChatTurnEvents(undefined, "t-1", page1.nextAfterSeq, page1.events, 1000);
    expect(streamToOrcItems("shop", stream)).toMatchObject([
      { kind: "message", text: "Checking package.json.", streaming: true },
    ]);

    const page2 = normalizeTurnPage({
      turn_id: "t-1",
      status: "running",
      next_after_seq: 5,
      events: [
        { seq: 3, event: { type: "tool_call_started", call_id: "c-1", name: "Read", input: { file_path: "package.json" } } },
        { seq: 4, event: { type: "tool_call_completed", call_id: "c-1", output: "{}", is_error: false } },
        { seq: 5, event: { type: "text_delta", text: "Found npm run test." } },
      ],
    });
    stream = appendChatTurnEvents(stream, "t-1", page2.nextAfterSeq, page2.events, 1100);

    const items = streamToOrcItems("shop", stream);
    expect(items).toMatchObject([
      { kind: "message", text: "Checking package.json.", streaming: false },
      { kind: "activity", label: "Read · package.json" },
      { kind: "message", text: "Found npm run test.", streaming: true },
    ]);
  });

  it("preserves earlier text across multi-step tool turns instead of clearing and rewriting", () => {
    const step1 = appendChatTurnEvents(
      undefined,
      "turn-step-1",
      2,
      [
        { seq: 1, type: "text_delta", text: "I will propose starting the run.\n" },
        { seq: 2, type: "text_delta", text: '{"tool":"workflow.start","args":{"definition_id":"adl.issue-to-pr"}}' },
      ],
      1000,
    );
    const step2 = appendChatTurnEvents(
      step1,
      "turn-step-2",
      1,
      [{ seq: 1, type: "text_delta", text: "Please click Approve and start above." }],
      1200,
    );

    const items = streamToOrcItems("shop", step2);
    expect(items).toMatchObject([
      { kind: "message", text: "I will propose starting the run.", streaming: false },
      { kind: "message", text: "Please click Approve and start above.", streaming: true },
    ]);
  });

  it("renders interleaved text, tool line, and continuation text in OrcThread without clearing", async () => {
    const stream = appendChatTurnEvents(
      undefined,
      "t-ui",
      4,
      [
        { seq: 1, type: "text_delta", text: "Inspecting the project first." },
        { seq: 2, type: "tool_call_started", callId: "c-1", toolName: "Read", toolSummary: "package.json", text: null },
        { seq: 3, type: "tool_call_completed", callId: "c-1", isError: false, text: null },
        { seq: 4, type: "text_delta", text: "Ready to run npm run test." },
      ],
      2000,
    );
    daemon.chatStreams["shop"] = stream;

    render(OrcThread);
    const list = await screen.findByTestId("orc-stream");
    const first = within(list).getByText("Inspecting the project first.");
    const tool = within(list).getByText("Read · package.json");
    const second = within(list).getByText("Ready to run npm run test.");

    expect(first.compareDocumentPosition(tool) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(tool.compareDocumentPosition(second) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("preserves pre-tool segments above the committed reply when ORC.MESSAGE.APPENDED arrives", () => {
    const stream = appendChatTurnEvents(
      undefined,
      "t-settle",
      4,
      [
        { seq: 1, type: "text_delta", text: "Checking package.json." },
        { seq: 2, type: "tool_call_started", callId: "c-1", toolName: "Read", toolSummary: "package.json", text: null },
        { seq: 3, type: "tool_call_completed", callId: "c-1", isError: false, text: null },
        { seq: 4, type: "text_delta", text: "Found npm run test." },
      ],
      3000,
    );

    const { preserve, next } = settleCommittedTurn("shop", stream, undefined, "Found npm run test.");
    expect(next).toBeUndefined();
    expect(preserve).toMatchObject([
      { kind: "message", text: "Checking package.json.", streaming: false },
      { kind: "activity", label: "Read · package.json" },
    ]);
  });
});
