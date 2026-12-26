import { cleanup, render, screen, within } from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import { normalizeBrainWaits } from "../../brain/tamma-ai";
import { devruns, normalizeRun } from "../../devruns/devruns.svelte";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import BrainWaitCard from "../canvas/BrainWaitCard.svelte";
import DevRunCard from "../canvas/DevRunCard.svelte";

/**
 * The choice that ends a run (`abort`) must never read like the card's own Cancel button. The
 * words are written out here, not read from the catalog, so a catalog change that brings back
 * "Cancel" fails.
 */
const STOP_THIS_RUN = { en: "Stop this run", ar: "إيقاف هذا التشغيل" } as const;
const TOP_CANCEL = { en: "Cancel", ar: "إلغاء" } as const;
const LOCALES = ["en", "ar"] as const;

/** Every dev-run wait the daemon builds that offers `abort`, as its card gets it. */
const DEV_WAITS = [
  { kind: "debug", stage: "gather", reason_code: "repeating", options: ["more_info", "abort"] },
  { kind: "debug", stage: "gather", reason_code: "repeating", options: ["more_info", "back_to_coding", "abort"] },
  { kind: "coding", stage: "red", reason_code: "repeating", options: ["more_info", "abort"] },
  { kind: "coding", stage: "green", reason_code: "needs_debug", options: ["retry", "abort"] },
  { kind: "coding", stage: "red", reason_code: "cannot_run_commands", options: ["retry", "abort"] },
  { kind: "coding", stage: "fix", reason_code: "missing_tool", options: ["proceed", "more_info", "abort"] },
  { kind: "coding", stage: "green", reason_code: "red_tests_edited", options: ["restore_red_tests", "approve_red_edit", "abort"] },
  { kind: "coding", stage: "self_review", reason_code: "stuck", options: ["known_issue_fix_next", "known_issue", "retry", "tech_debt_fix_next", "tech_debt", "abort"] },
] as const;

function devRun(w: (typeof DEV_WAITS)[number]) {
  return {
    run_id: `run-${w.kind}-${w.reason_code}`,
    kind: w.kind,
    project_id: "shop",
    thread_id: "orc:shop",
    status: "active",
    stage: w.stage,
    waiting_for: "human",
    waiting_for_you: true,
    wait: {
      wait_id: `wait-${w.reason_code}`,
      stage_id: w.stage,
      kind: "escalation",
      reason_code: w.reason_code,
      question: "What now?",
      options: w.options.map((id) => ({ id })),
      questions: [],
    },
    summary: {},
  };
}

/** The Tamma AI waits that offer `abort`, with the labels the server sends today. */
const BRAIN_ABORT_LABELS = ["Cancel request", "Cancel the run", "Stop the run", "Stop this work", "Stop triage", "Abort run"];

function brainWait(label: string) {
  const [wait] = normalizeBrainWaits({
    count: 1,
    pending: [
      {
        run_id: "run-brain-1",
        wait_id: "wait-checks-1",
        stage_id: "merge_local",
        kind: "escalation",
        reason_code: "done_checks_failed",
        question: "Allow one more repair round?",
        options: [
          { id: "repair", label: "Allow one more repair round" },
          { id: "deny", label: "Stop" },
          { id: "abort", label },
        ],
        expires_at_ms: 0,
      },
    ],
  });
  return wait!;
}

function serve(run: ReturnType<typeof devRun>) {
  vi.spyOn(daemon, "request").mockImplementation((async (_c: string, args: { op: { op: string } }) => {
    if (args.op.op === "devruns_get") return { ...run, hypotheses: [], experiments: [], questions: [], documents: [], children: [] };
    if (args.op.op === "devruns_list") return { runs: [] };
    return {};
  }) as never);
}

afterEach(() => {
  cleanup();
  devruns.reset();
  vi.restoreAllMocks();
  i18n.setLocale("en");
  i18n.setExperimental([]);
});

describe("the choice that ends a run", () => {
  it.each(LOCALES)("says Stop this run on every dev-run card that offers it (%s)", (locale) => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale(locale);
    for (const w of DEV_WAITS) {
      const run = devRun(w);
      serve(run);
      const { unmount } = render(DevRunCard, { props: { run: normalizeRun(run)! } });
      const abort = screen.getAllByTestId("devrun-choice").find((b) => b.dataset["choice"] === "abort");
      expect(abort, `${w.kind} ${w.reason_code}`).toBeDefined();
      expect(abort!.textContent!.trim(), `${w.kind} ${w.reason_code}`).toBe(STOP_THIS_RUN[locale]);
      unmount();
    }
  });

  it.each(LOCALES)("says Stop this run on a Tamma AI wait, whatever label the server sent (%s)", (locale) => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale(locale);
    for (const label of BRAIN_ABORT_LABELS) {
      const { unmount } = render(BrainWaitCard, { props: { wait: brainWait(label), now: 0, onRespond: vi.fn(async () => true) } });
      const card = screen.getByTestId("brain-wait-card");
      const abort = within(card)
        .getAllByTestId("brain-wait-option")
        .find((b) => b.dataset["choice"] === "abort")!;
      expect(abort.textContent!.trim(), label).toBe(STOP_THIS_RUN[locale]);
      // Every other option keeps the server's words.
      const repair = within(card)
        .getAllByTestId("brain-wait-option")
        .find((b) => b.dataset["choice"] === "repair")!;
      expect(repair.textContent!.trim()).toBe("Allow one more repair round");
      // A choice that only says "Stop" but is not `abort` keeps the server's word.
      const deny = within(card)
        .getAllByTestId("brain-wait-option")
        .find((b) => b.dataset["choice"] === "deny")!;
      expect(deny.textContent!.trim()).toBe("Stop");
      unmount();
    }
  });

  it.each(LOCALES)("leaves the card's own Cancel button as it was (%s)", (locale) => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale(locale);
    const run = devRun(DEV_WAITS[0]);
    serve(run);
    render(DevRunCard, { props: { run: normalizeRun(run)! } });
    const cancel = screen.getByTestId("devrun-cancel");
    expect(cancel.textContent!.trim()).toBe(TOP_CANCEL[locale]);
    expect(cancel.textContent!.trim()).not.toBe(STOP_THIS_RUN[locale]);
  });
});
