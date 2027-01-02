import { describe, it, expect, vi, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor, cleanup } from "@testing-library/svelte";
import OrcRow from "../components/canvas/OrcRow.svelte";
import { daemon } from "../stores/daemon.svelte";
import { blocksV1Cards } from "./blocks-v1-cards.svelte";
import { itemAwaitsPerson } from "./completion";

afterEach(() => {
  cleanup();
  blocksV1Cards.clear();
  vi.restoreAllMocks();
});

describe("blocks.v1 window list projection (CC8)", () => {
  it("builds blocks_v1_card items from blocks_v1_list, renders them in OrcRow, and delivers clicks to blocks_v1_answer", async () => {
    const callSpy = vi.spyOn(daemon, "call");
    const openCardPayload = {
      card_id: "app:run-list-1:who_checks:1",
      card_kind: "who_checks",
      question_id: "who_checks",
      step_id: "b1/review",
      created_at: "2026-12-31T15:00:00Z",
      work_showable: true,
      offers_tick: false,
      buttons: [],
      shown_open_points: [],
      display: {
        card_kind: "who_checks",
        question: "Who may check this work?",
        status_line: "No other AI model is connected to check this work.",
        buttons: [
          {
            id: "same_model_fresh",
            label: "Use the same model in a fresh start",
            is_yes: false,
            takes_words: "none",
          },
          {
            id: "end_the_run",
            label: "End the run",
            is_yes: false,
            takes_words: "none",
          },
        ],
      },
    };

    callSpy.mockResolvedValueOnce({
      runs: [
        {
          run_id: "run-list-1",
          local_state: "open",
          display_status: "Open",
          updated_at: "2026-12-31T15:00:01Z",
          project_id: "proj-a",
          open_card: openCardPayload,
          last_answer: { has_last_answer: false, run_ended: false, effect: "default" },
        },
        {
          run_id: "run-other-proj",
          local_state: "open",
          display_status: "Open",
          updated_at: "2026-12-31T15:00:02Z",
          project_id: "proj-b",
          open_card: { ...openCardPayload, card_id: "app:run-other-proj:who_checks:1" },
          last_answer: { has_last_answer: false, run_ended: false, effect: "default" },
        },
      ],
    });

    await blocksV1Cards.refresh();
    expect(callSpy).toHaveBeenCalledWith({ op: "blocks_v1_list" });

    // Project scoping keeps only `proj-a`'s card on `proj-a`'s thread.
    const projAItems = blocksV1Cards.inProject("proj-a");
    expect(projAItems).toHaveLength(1);
    const cardItem = projAItems[0]!;
    expect(cardItem.kind).toBe("blocks_v1_card");
    if (cardItem.kind !== "blocks_v1_card") throw new Error("expected blocks_v1_card");
    expect(cardItem.runId).toBe("run-list-1");
    expect(cardItem.card.cardId).toBe("app:run-list-1:who_checks:1");
    expect(itemAwaitsPerson(cardItem)).toBe(true);

    // Mount in OrcRow (which refreshes `blocks_v1_open_card`), click button, and verify
    // `blocks_v1_answer` receives the exact `card_id` and `button_id`.
    callSpy
      .mockResolvedValueOnce({ run_id: "run-list-1", card: openCardPayload })
      .mockResolvedValueOnce({
        status: "action_queued",
        action: "use_same_model_fresh",
        message: "Choice recorded.",
      })
      .mockResolvedValueOnce({ run_id: "run-list-1", card: null });

    render(OrcRow, { props: { item: cardItem } });

    const btn = await screen.findByTestId("blocks-v1-option-same_model_fresh");
    await fireEvent.click(btn);

    await waitFor(() => {
      expect(callSpy).toHaveBeenCalledWith({
        op: "blocks_v1_answer",
        card_id: "app:run-list-1:who_checks:1",
        button_id: "same_model_fresh",
        tick_checked: false,
      });
    });

    // After the open card clears to null, the project list drops the answered card.
    await waitFor(() => {
      expect(blocksV1Cards.inProject("proj-a")).toHaveLength(0);
    });
  });

  it("renders waiting_reason in the window when no card is open (BB2)", async () => {
    const callSpy = vi.spyOn(daemon, "call");
    callSpy.mockResolvedValueOnce({
      runs: [
        {
          run_id: "run-waiting-1",
          local_state: "open",
          display_status: "Open",
          updated_at: "2027-01-01T12:00:00Z",
          project_id: "proj-a",
          open_card: null,
          waiting_reason: "Waiting: AI account `acct-1` is signed out",
          last_answer: { has_last_answer: false, run_ended: false, effect: "default" },
        },
      ],
    });

    await blocksV1Cards.refresh();
    const items = blocksV1Cards.inProject("proj-a");
    expect(items).toHaveLength(1);
    const waitItem = items[0]!;
    expect(waitItem.kind).toBe("blocks_v1_card");
    if (waitItem.kind !== "blocks_v1_card") throw new Error("expected blocks_v1_card");
    expect(waitItem.runId).toBe("run-waiting-1");
    expect(waitItem.card.kind).toBe("waiting_for_provider");
    expect(waitItem.card.statusLine).toContain("signed out");
  });

  it("renders draft_message in the window after a run ends (BB8)", async () => {
    const callSpy = vi.spyOn(daemon, "call");
    callSpy.mockResolvedValueOnce({
      runs: [
        {
          run_id: "run-ended-draft-1",
          local_state: "ended",
          display_status: "Ended",
          updated_at: "2027-01-01T12:05:00Z",
          project_id: "proj-a",
          open_card: null,
          waiting_reason: null,
          draft_message: "First follow-up\n\nSecond follow-up",
          last_answer: { has_last_answer: false, run_ended: true, effect: "default" },
        },
      ],
    });

    await blocksV1Cards.refresh();
    const items = blocksV1Cards.inProject("proj-a");
    expect(items).toHaveLength(1);
    const draftItem = items[0]!;
    expect(draftItem.kind).toBe("blocks_v1_card");
    expect(draftItem.runId).toBe("run-ended-draft-1");
    if (draftItem.kind === "blocks_v1_card") {
      expect(draftItem.card.statusLine).toContain("First follow-up");
      expect(draftItem.card.statusLine).toContain("Second follow-up");
    }
  });

  it("renders blocks_v1_end_report from blocks_v1_list in OrcRow and dismisses via blocks_v1_report_seen", async () => {
    const callSpy = vi.spyOn(daemon, "call");
    callSpy.mockResolvedValueOnce({
      runs: [
        {
          run_id: "run-ended-report-1",
          local_state: "ended",
          display_status: "Ended",
          updated_at: "2027-01-02T12:00:00Z",
          project_id: "proj-a",
          open_card: null,
          waiting_reason: null,
          draft_message: null,
          end_report: {
            run_id: "run-ended-report-1",
            outcome: "done",
            partial_steps: ["draft"],
            missing_steps: [],
            outside_changes: [],
            who_checked: [],
            seen: false,
          },
          last_answer: { has_last_answer: false, run_ended: true, effect: "default" },
        },
      ],
    });

    await blocksV1Cards.refresh();
    const items = blocksV1Cards.inProject("proj-a");
    expect(items).toHaveLength(1);
    const reportItem = items[0]!;
    expect(reportItem.kind).toBe("blocks_v1_end_report");
    expect(reportItem.runId).toBe("run-ended-report-1");

    callSpy
      .mockResolvedValueOnce({ run_id: "run-ended-report-1", seen: true })
      .mockResolvedValueOnce({ runs: [] });

    render(OrcRow, { props: { item: reportItem } });
    const dismissBtn = await screen.findByTestId("blocks-v1-end-report-dismiss");
    await fireEvent.click(dismissBtn);

    await waitFor(() => {
      expect(callSpy).toHaveBeenCalledWith({
        op: "blocks_v1_report_seen",
        run_id: "run-ended-report-1",
      });
    });
  });
});
