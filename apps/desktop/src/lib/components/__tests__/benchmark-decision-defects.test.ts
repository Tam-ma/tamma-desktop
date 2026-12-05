/**
 * Benchmark defects on decision cards.
 *
 * - v0.1.39 gridcalc n=42: after "Reply and continue" on "Plan needs your answer", the locked
 *   card highlighted "Request revision" (a choice the person never saw) and dropped the reply;
 *   the card in the thread still said "Review and decide" once it was decided.
 * - v0.1.39 gridcalc n=149: the app froze with a decision card's More actions menu open. #408
 *   (in v0.1.40) stopped every dropdown from locking page scroll; this keeps it that way.
 */
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { StoredEvent } from "../../ipc/types";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
import OrcRow from "../canvas/OrcRow.svelte";
import DecisionCard from "../lawh/DecisionCard.svelte";

afterEach(() => {
  cleanup();
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  i18n.setLocale("en");
  vi.restoreAllMocks();
});

let seq = 0;
function ev(type: string, payload: Record<string, unknown>): StoredEvent {
  seq += 1;
  return { seq: String(seq), event_id: `ev-${seq}`, type, schema_version: 1, recorded_at: "2026-12-05T03:30:00Z", correlation_id: "wf-plan", payload, tags: [] };
}

const QUESTION = "Which data-testid names should the sort controls use?";
const REPLY = "Use sort-asc and sort-desc.";

function publishPlanQuestion(): void {
  applyStoredEvents(daemon.state, [ev("LAWH.DECISION.PUBLISHED", {
    decisionId: "task-answer",
    projectId: "p1",
    workflowId: "wf-plan",
    source: "task",
    taskKind: "escalation",
    revision: 2,
    title: "Plan needs your answer",
    summary: `Stage plan asks: ${QUESTION} Answer it to run the stage again, or reject.`,
    subject: { kind: "lifecycle", evidence: { question: QUESTION } },
    options: [{ id: "request_revision", label: "Request revision" }, { id: "reject", label: "Reject" }],
  })], false, []);
}

/** The daemon's answer to `task.respond`: the task, resolved, with the person's response. */
const resolvedTask = {
  task: {
    task_id: "task-answer",
    kind: "escalation",
    state: "resolved",
    revision: 3,
    title: "Plan needs your answer",
    summary: `Stage plan asks: ${QUESTION} Answer it to run the stage again, or reject.`,
    workflow_id: "wf-plan",
    project_id: "p1",
    subject: { kind: "lifecycle", evidence: { question: QUESTION } },
    response: { decision: "request_revision", feedback: REPLY, by: "local-uid:501" },
  },
};

async function replyAndLock(): Promise<void> {
  vi.spyOn(daemon, "request").mockResolvedValue(resolvedTask);
  const { unmount } = render(DecisionCard, { props: { decision: daemon.state.decisions[0]! } });
  await fireEvent.click(screen.getByRole("button", { name: i18n.t("decision.escalation.reply") }));
  await fireEvent.input(screen.getByRole("textbox", { name: i18n.t("decision.escalation.answer") }), { target: { value: REPLY } });
  await fireEvent.click(screen.getByRole("button", { name: i18n.t("decision.escalation.send") }));
  await waitFor(() => expect(daemon.state.decisions[0]?.status).toBe("decided"));
  unmount();
}

describe("an answered plan question (v0.1.39 gridcalc n=42)", () => {
  it("keeps the person's reply on the decision", async () => {
    publishPlanQuestion();
    await replyAndLock();
    expect(daemon.state.decisions[0]?.answerNote).toBe(REPLY);
  });

  it("the locked card names the choice the person made and shows their reply", async () => {
    publishPlanQuestion();
    await replyAndLock();
    render(DecisionCard, { props: { decision: daemon.state.decisions[0]! } });
    const final = screen.getByTestId("decision-locked-option");
    expect(final).toHaveTextContent(i18n.t("decision.escalation.reply"));
    expect(final).not.toHaveTextContent("Request revision");
    expect(screen.getByTestId("decision-answer-note")).toHaveTextContent(REPLY);
  });

  it("the card in the thread stops asking for a decision once it is decided", async () => {
    publishPlanQuestion();
    const item = daemon.state.threads["p1"]?.find((row) => row.kind === "decision");
    expect(item).toBeDefined();
    render(OrcRow, { props: { item: item! } });
    expect(screen.getByTestId("orc-row-review")).toHaveTextContent(i18n.t("decision.reviewAndDecide"));
    cleanup();

    await replyAndLock();
    render(OrcRow, { props: { item: item! } });
    expect(screen.getByTestId("orc-row-review")).toHaveTextContent(i18n.t("decision.openDecided"));
    expect(screen.getByTestId("orc-row-decided")).toHaveTextContent(i18n.t("decision.escalation.reply"));
  });

  it.each(["en", "ar"] as const)("has the wording in %s", (locale) => {
    i18n.setLocale(locale);
    for (const key of ["decision.reviewAndDecide", "decision.openDecided", "decision.yourReply", "decision.decidedChoice"] as const) {
      expect(i18n.t(key, { choice: "x" })).not.toBe(key);
    }
  });
});

describe("dropdown menus never lock page scroll (v0.1.39 gridcalc n=149, fixed by #408)", () => {
  function svelteFiles(dir: string): string[] {
    return readdirSync(dir).flatMap((name) => {
      const path = join(dir, name);
      if (statSync(path).isDirectory()) return svelteFiles(path);
      return name.endsWith(".svelte") ? [path] : [];
    });
  }

  it("every DropdownMenu.Content opts out of the scroll lock", () => {
    const root = join(__dirname, "..", "..");
    const offenders: string[] = [];
    let menus = 0;
    for (const file of svelteFiles(root)) {
      const source = readFileSync(file, "utf8");
      for (const match of source.matchAll(/<DropdownMenu\.Content\b[^>]*>/g)) {
        menus += 1;
        if (!match[0].includes("preventScroll={false}")) offenders.push(file.slice(root.length));
      }
    }
    expect(menus).toBeGreaterThan(0);
    expect(offenders).toEqual([]);
  });
});
