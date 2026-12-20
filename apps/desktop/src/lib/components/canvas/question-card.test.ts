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

  it("renders multi-question cards as a step-by-step tabbed wizard with back/next and answer revision", async () => {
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

    // Synthesized fallback text should not duplicate the wizard questions.
    expect(screen.queryByTestId("question-card-prompt")).toBeNull();
    expect(screen.getByTestId("question-card-step-counter")).toHaveTextContent("Question 1 of 2");

    // Step 1 shows ONLY question 1, with clickable step tabs and Next (not Send yet).
    const tabs = screen.getAllByTestId("question-card-step-tab");
    expect(tabs).toHaveLength(2);
    expect(tabs[0]).toHaveAttribute("aria-selected", "true");
    expect(tabs[1]).toHaveAttribute("aria-selected", "false");
    expect(screen.getAllByTestId("question-card-item")).toHaveLength(1);
    expect(screen.getByTestId("question-card-item").querySelector("strong")?.textContent).toBe("export");
    expect(screen.queryByTestId("question-card-back")).toBeNull();
    expect(screen.queryByTestId("question-card-send")).toBeNull();

    // Pick a suggested answer on step 1 and advance to step 2.
    const step1Options = screen.getAllByTestId("question-card-option");
    await fireEvent.click(step1Options[0]!); // Admins only
    expect(tabs[0]).toHaveAttribute("data-step-answered", "true");

    await fireEvent.click(screen.getByTestId("question-card-next"));
    expect(screen.getByTestId("question-card-step-counter")).toHaveTextContent("Question 2 of 2");
    expect(tabs[1]).toHaveAttribute("aria-selected", "true");
    expect(screen.getAllByTestId("question-card-item")).toHaveLength(1);
    expect(screen.getByTestId("question-card-item").querySelector("code")?.textContent).toBe("archived");
    expect(screen.getByTestId("question-card-back")).toBeEnabled();

    // Type an open-text answer on step 2.
    const step2Input = screen.getByTestId("question-card-input") as HTMLTextAreaElement;
    await fireEvent.input(step2Input, { target: { value: "Only when toggled on" } });

    // Go back to step 1, verify prior answer is preserved, and revise it.
    await fireEvent.click(screen.getByTestId("question-card-back"));
    expect(screen.getByTestId("question-card-step-counter")).toHaveTextContent("Question 1 of 2");
    expect((screen.getByTestId("question-card-input") as HTMLTextAreaElement).value).toBe("Admins only");
    await fireEvent.click(screen.getAllByTestId("question-card-option")[1]!); // All members

    // Jump back to step 2 via tab click and submit.
    await fireEvent.click(tabs[1]!);
    expect((screen.getByTestId("question-card-input") as HTMLTextAreaElement).value).toBe("Only when toggled on");
    await fireEvent.click(screen.getByTestId("question-card-send"));
    await waitFor(() => expect(sendSpy).toHaveBeenCalledTimes(1));
    expect(sendSpy.mock.calls[0]?.[0]).toBe("1. All members\n2. Only when toggled on");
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

  it("attaches user reply even when a trailing non-ask orc message appears after chat.ask and avoids fallback id collisions", async () => {
    const state = initialDaemonState();
    projectStoredEvent(
      state,
      event(
        "ORC.MESSAGE.APPENDED",
        {
          projectId: "proj-1",
          text: "1. First\n2. Second",
          author: "orc",
          asks: true,
          questions: [
            { id: "q2", text: "First question?", options: ["A"] },
            { text: "Second question without explicit id?", options: ["B"] },
          ],
        },
        "ev-ask-trailing",
      ),
      [],
    );
    // A trailing plain orc note lands after the question card before the user responds.
    projectStoredEvent(
      state,
      event(
        "ORC.MESSAGE.APPENDED",
        {
          projectId: "proj-1",
          text: "Waiting for your decision.",
          author: "orc",
          asks: false,
        },
        "ev-orc-note",
      ),
      [],
    );
    projectStoredEvent(
      state,
      event(
        "ORC.MESSAGE.SUBMITTED",
        {
          projectId: "proj-1",
          text: "1. A\n2. B",
          author: "user",
          commandId: "cmd-reply-trailing",
        },
        "ev-reply-trailing",
      ),
      [],
    );

    const thread = state.threads["proj-1"] ?? [];
    expect(thread).toHaveLength(3);
    const askRow = thread[0];
    const userRow = thread[2];
    expect(askRow?.kind).toBe("message");
    expect(userRow?.kind).toBe("message");
    if (!askRow || !userRow || askRow.kind !== "message" || userRow.kind !== "message") return;

    // Fallback id must skip `q2` (already taken) and assign `q3`.
    expect(askRow.askQuestions?.map((q) => q.id)).toEqual(["q2", "q3"]);
    // User reply still attaches to the ask card across the intervening non-ask orc row.
    expect(askRow.answeredText).toBe("1. A\n2. B");
    expect(userRow.replyToAskId).toBe(askRow.id);

    // Submitting directly from a QuestionCard passes its message.id as targetAskId and flips icons in RTL.
    const sendSpy = vi.spyOn(daemon, "sendOrc").mockResolvedValue(null);
    const openAsk: MessageItem = {
      ...askRow,
      answeredText: null,
      answeredAt: null,
    };
    render(OrcRow, { props: { item: openAsk } });
    const tabs = screen.getAllByTestId("question-card-step-tab");
    expect(tabs[0]).toHaveAttribute("tabindex", "0");
    expect(tabs[1]).toHaveAttribute("tabindex", "-1");
    await fireEvent.keyDown(tabs[0]!, { key: "ArrowRight" });
    expect(tabs[1]).toHaveAttribute("aria-selected", "true");
    await fireEvent.click(screen.getByTestId("question-card-option"));
    await fireEvent.click(screen.getByTestId("question-card-send"));
    await waitFor(() => expect(sendSpy).toHaveBeenCalledTimes(1));
    expect(sendSpy.mock.calls[0]?.[2]).toBe(openAsk.id);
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

  it("steps through multiple requirement questions one tab at a time with back/next revision", async () => {
    const row = {
      run_id: "req-wizard",
      project_id: "repo",
      thread_id: "orc:repo",
      stage: "ask",
      status: "active",
      waiting_for_you: true,
      wait: {
        wait_id: "w-1",
        kind: "question",
        options: [{ id: "answer", label: "answer" }],
        questions: [
          { id: "q1", text: "First **question**?", options: ["Alpha", "Beta"] },
          { id: "q2", text: "Second `question`?", options: ["Yes", "No"] },
        ],
      },
    };
    const ops: DaemonOp[] = [];
    vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const { op } = args as { op: DaemonOp };
      ops.push(op);
      if (op.op === "requirements_get") return { ...row, questions: row.wait.questions, answers: [], held_messages: [] };
      return { runs: [] };
    });

    render(RequirementsCard, { run: normalizeRun(row)! });

    const tabs = screen.getAllByTestId("requirements-step-tab");
    expect(tabs).toHaveLength(2);
    expect(screen.getByTestId("requirements-step-counter")).toHaveTextContent("Question 1 of 2");
    expect(screen.getAllByTestId("requirements-question")).toHaveLength(1);
    expect(screen.queryByTestId("requirements-send")).toBeNull();

    // Answer step 1 and click Next.
    await fireEvent.click(screen.getAllByTestId("requirements-suggested")[0]!); // Alpha
    await fireEvent.click(screen.getByTestId("requirements-next"));
    expect(screen.getByTestId("requirements-step-counter")).toHaveTextContent("Question 2 of 2");

    // Answer step 2, go Back to revise step 1, then return to step 2 and submit.
    await fireEvent.click(screen.getAllByTestId("requirements-suggested")[1]!); // No
    await fireEvent.click(screen.getByTestId("requirements-back"));
    await fireEvent.click(screen.getAllByTestId("requirements-suggested")[1]!); // Beta
    await fireEvent.click(tabs[1]!);
    await fireEvent.click(screen.getByTestId("requirements-send"));

    await waitFor(() =>
      expect(ops.filter((op) => op.op === "requirements_respond")).toEqual([
        expect.objectContaining({
          op: "requirements_respond",
          choice: "answer",
          answers: [
            { question_id: "q1", answer: "Beta" },
            { question_id: "q2", answer: "No" },
          ],
        }),
      ]),
    );
  });
});
