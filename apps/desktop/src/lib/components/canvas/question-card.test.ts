import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { DaemonOp } from "../../ipc/daemon-ops";
import type { MessageItem, StoredEvent } from "../../ipc/types";
import { normalizeRun, requirements } from "../../requirements/requirements.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { projectStoredEvent } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
import OrcRow from "./OrcRow.svelte";
import RequirementsCard from "./RequirementsCard.svelte";

afterEach(() => {
  cleanup();
  requirements.reset();
  vi.restoreAllMocks();
});

function event(type: string, payload: Record<string, unknown>, id = `ev-${Math.random()}`): StoredEvent {
  return {
    event_id: id,
    seq: "1",
    type,
    schema_version: 1,
    recorded_at: "2026-12-11T12:00:00.000Z",
    correlation_id: "corr-1",
    tags: [],
    payload,
  };
}

describe("QuestionCard and chat.ask projection", () => {
  it("renders a formatted question with suggested answers + open text, and submits the chosen answer", async () => {
    const sendSpy = vi.spyOn(daemon, "sendOrc").mockResolvedValue(null);
    const msg: MessageItem = {
      kind: "message",
      id: "ask-1",
      role: "orc",
      author: "orc",
      text: "Which **export format** should be the default?\n\n- `CSV` for spreadsheets\n- `PDF` for reports",
      at: Date.parse("2026-12-11T12:00:00Z"),
      streaming: false,
      asks: true,
      askOptions: ["CSV", "PDF", "Both CSV and PDF"],
    };

    render(OrcRow, { props: { item: msg } });

    const card = screen.getByTestId("question-card");
    expect(card).toHaveAttribute("data-answered", "false");
    expect(card.querySelector("strong")?.textContent).toBe("export format");
    expect(card.querySelectorAll("li").length).toBe(2);

    const options = screen.getAllByTestId("question-card-option");
    expect(options.map((el) => el.textContent?.trim())).toEqual(["CSV", "PDF", "Both CSV and PDF"]);

    const sendBtn = screen.getByTestId("question-card-send");
    expect(sendBtn).toBeDisabled();

    // Clicking a suggested answer fills the open-text input and marks the chip selected.
    await fireEvent.click(options[1]!);
    expect(options[1]).toHaveAttribute("aria-pressed", "true");
    const input = screen.getByTestId("question-card-input") as HTMLTextAreaElement;
    expect(input.value).toBe("PDF");
    expect(sendBtn).toBeEnabled();

    // User can also refine in the open-text box before sending.
    await fireEvent.input(input, { target: { value: "PDF with summary header" } });
    await fireEvent.click(sendBtn);

    await waitFor(() => expect(sendSpy).toHaveBeenCalledTimes(1));
    expect(sendSpy.mock.calls[0]?.[0]).toBe("PDF with summary header");
  });

  it("renders structured multi-question cards with per-question suggestions and open text", async () => {
    const sendSpy = vi.spyOn(daemon, "sendOrc").mockResolvedValue(null);
    const msg: MessageItem = {
      kind: "message",
      id: "ask-multi",
      role: "orc",
      author: "orc",
      text: "1. Who can **export**?\n2. Include `archived` rows?",
      at: Date.parse("2026-12-11T12:00:00Z"),
      streaming: false,
      asks: true,
      askQuestions: [
        { id: "audience", text: "Who can **export**?", options: ["Admins only", "All members"] },
        { id: "archived", text: "Include `archived` rows?", options: ["Exclude by default", "Include all"] },
      ],
    };

    render(OrcRow, { props: { item: msg } });

    // Synthesized fallback text should not duplicate the structured list.
    expect(screen.queryByTestId("question-card-prompt")).toBeNull();
    const items = screen.getAllByTestId("question-card-item");
    expect(items).toHaveLength(2);
    expect(items[0]?.querySelector("strong")?.textContent).toBe("export");
    expect(items[1]?.querySelector("code")?.textContent).toBe("archived");

    const options = screen.getAllByTestId("question-card-option");
    await fireEvent.click(options[0]!); // Admins only

    const inputs = screen.getAllByTestId("question-card-input") as HTMLTextAreaElement[];
    await fireEvent.input(inputs[1]!, { target: { value: "Only when toggled on" } });

    await fireEvent.click(screen.getByTestId("question-card-send"));
    await waitFor(() => expect(sendSpy).toHaveBeenCalledTimes(1));
    expect(sendSpy.mock.calls[0]?.[0]).toBe("1. Admins only\n2. Only when toggled on");
  });

  it("projects asks + reply onto the same QuestionCard and hides the duplicate user bubble", () => {
    const state = initialDaemonState();
    projectStoredEvent(
      state,
      event(
        "ORC.MESSAGE.APPENDED",
        {
          projectId: "proj-1",
          text: "Which **timezone** should reports use?",
          author: "orc",
          asks: true,
          options: ["UTC", "Workspace local"],
        },
        "ev-ask",
      ),
      [],
    );
    projectStoredEvent(
      state,
      event(
        "ORC.MESSAGE.SUBMITTED",
        {
          projectId: "proj-1",
          text: "Workspace local",
          author: "user",
          commandId: "cmd-reply-1",
        },
        "ev-reply",
      ),
      [],
    );

    const thread = state.threads["proj-1"] ?? [];
    expect(thread).toHaveLength(2);
    const askRow = thread[0];
    const userRow = thread[1];
    expect(askRow?.kind).toBe("message");
    expect(userRow?.kind).toBe("message");
    if (!askRow || !userRow || askRow.kind !== "message" || userRow.kind !== "message") return;

    expect(askRow.asks).toBe(true);
    expect(askRow.askOptions).toEqual(["UTC", "Workspace local"]);
    expect(askRow.answeredText).toBe("Workspace local");
    expect(userRow.replyToAskId).toBe(askRow.id);

    // Rendering the ask card shows BOTH the formatted question and the user's answer on one card.
    render(OrcRow, { props: { item: askRow } });
    const card = screen.getByTestId("question-card");
    expect(card).toHaveAttribute("data-answered", "true");
    expect(card.textContent).toContain("timezone");
    expect(screen.getByTestId("question-card-answer")).toHaveTextContent("Workspace local");
    expect(screen.queryByTestId("question-card-input")).toBeNull();

    cleanup();

    // Rendering the paired user message row renders nothing (no duplicate bubble).
    const { container } = render(OrcRow, { props: { item: userRow } });
    expect(container.textContent?.trim()).toBe("");
  });
});

describe("RequirementsCard formatted Q&A history", () => {
  it("formats questions with Markdown and keeps answered Q&A visible on the same card", async () => {
    const row = {
      run_id: "req-qa",
      project_id: "repo",
      thread_id: "orc:repo",
      stage: "write",
      status: "active",
      waiting_for_you: false,
      wait: null,
    };
    vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const { op } = args as { op: DaemonOp };
      if (op.op === "requirements_get") {
        return {
          ...row,
          questions: [{ id: "q1", text: "Which **currency** format should rows show?", options: ["ISO code", "Symbol"] }],
          answers: [{ round: 1, answers: [{ question_id: "q1", answer: "Symbol (€50.00)" }], note: "Keep 2 decimals" }],
          document: null,
          held_messages: [],
        };
      }
      return { runs: [] };
    });

    render(RequirementsCard, { run: normalizeRun(row)! });

    const history = await screen.findByTestId("requirements-qa-history");
    expect(history.querySelector("strong")?.textContent).toBe("currency");
    expect(screen.getByTestId("requirements-qa-answer")).toHaveTextContent("Symbol (€50.00)");
    expect(screen.getByTestId("requirements-qa-note")).toHaveTextContent("Keep 2 decimals");
  });
});
