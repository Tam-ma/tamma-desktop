/**
 * v0.1.40 roombook n=209: a debugging step whose agent turn ended with an unknown outcome was
 * held (`DEVRUN.AGENT.RECONCILE_REQUIRED`) forever. The card said "Tamma will try again" and
 * offered only Cancel, so nothing could ever move the run on.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { devruns, normalizeRun } from "../../devruns/devruns.svelte";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import DevRunCard from "../canvas/DevRunCard.svelte";

const MESSAGE = "The agent may have changed the workspace. Inspect its state before starting new work.";

function heldRun(extra: Record<string, unknown> = {}) {
  return {
    run_id: "dbg-held",
    kind: "debug",
    project_id: "roombook",
    thread_id: "orc:roombook",
    status: "active",
    phase: "step",
    stage: "reproduce",
    waiting_for: "step",
    waiting_for_you: false,
    wait: null,
    last_error: MESSAGE,
    last_error_code: "DEVRUN.AGENT.RECONCILE_REQUIRED",
    summary: {},
    ...extra,
  };
}

function serve(sent: DaemonOp[]) {
  vi.spyOn(daemon, "request").mockImplementation((async (_c: string, args: { op: DaemonOp }) => {
    sent.push(args.op);
    if (args.op.op === "devruns_get") return { ...heldRun(), hypotheses: [], experiments: [], questions: [], documents: [], children: [] };
    if (args.op.op === "devruns_list") return { runs: [] };
    return heldRun({ last_error: null, last_error_code: null });
  }) as never);
}

afterEach(() => {
  cleanup();
  devruns.reset();
  vi.restoreAllMocks();
  i18n.setLocale("en");
});

describe("a held step (v0.1.40 roombook n=209)", () => {
  it("says Tamma is holding the step, not that it will try again", () => {
    serve([]);
    render(DevRunCard, { props: { run: normalizeRun(heldRun())! } });
    expect(screen.getByTestId("devrun-held")).toHaveTextContent(i18n.t("devruns.held.title"));
    expect(screen.queryByTestId("devrun-retrying")).toBeNull();
    expect(screen.queryByText(/will try again/)).toBeNull();
  });

  it("lets the person run the step again once they have checked the workspace", async () => {
    const sent: DaemonOp[] = [];
    serve(sent);
    render(DevRunCard, { props: { run: normalizeRun(heldRun())! } });
    await userEvent.click(screen.getByRole("button", { name: i18n.t("devruns.held.runAgain") }));
    await waitFor(() => expect(sent.some((op) => op.op === "devruns_retry")).toBe(true));
    const retry = sent.find((op) => op.op === "devruns_retry") as Extract<DaemonOp, { op: "devruns_retry" }>;
    expect(retry.run_id).toBe("dbg-held");
    expect(retry.command_id).toMatch(/[0-9a-f-]{36}/);
  });

  it("keeps the plain retrying note for an error Tamma does retry by itself", () => {
    serve([]);
    render(DevRunCard, { props: { run: normalizeRun(heldRun({ last_error: "The agent is busy.", last_error_code: "DEVRUN.AGENT.BUSY" }))! } });
    expect(screen.queryByTestId("devrun-held")).toBeNull();
    expect(screen.getByTestId("devrun-retrying")).toBeInTheDocument();
  });

  // #540: only a much weaker model was left. Tamma holds the step and says why; the person runs
  // it again once a stronger account is back.
  it("says why when only a much weaker model was left, and lets the person run it again", async () => {
    const sent: DaemonOp[] = [];
    serve(sent);
    render(DevRunCard, { props: { run: normalizeRun(heldRun({ last_error: "Only a much weaker model is left.", last_error_code: "weaker_model_only" }))! } });
    expect(screen.getByTestId("devrun-held")).toHaveTextContent(i18n.t("devruns.weaker.title"));
    expect(screen.getByTestId("devrun-held")).not.toHaveTextContent(i18n.t("devruns.held.title"));
    expect(screen.queryByTestId("devrun-retrying")).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: i18n.t("devruns.held.runAgain") }));
    await waitFor(() => expect(sent.some((op) => op.op === "devruns_retry")).toBe(true));
  });

  // #540: the prompt fits no available model's window. Tamma holds the step, says why in the
  // person's language and shows the hub's numbers; no wait makes it fit.
  it("says why when the prompt is too long for every model, with the hub's numbers", () => {
    const words = "The prompt needs about 20000 tokens but the largest available model holds 8192.";
    render(DevRunCard, { props: { run: normalizeRun(heldRun({ last_error: words, last_error_code: "context_too_small" }))! } });
    expect(screen.getByTestId("devrun-held")).toHaveTextContent(i18n.t("devruns.contextTooSmall.title"));
    expect(screen.getByTestId("devrun-held-detail")).toHaveTextContent(words);
    expect(screen.queryByTestId("devrun-retrying")).toBeNull();
  });

  it("says why for each account when none can run the step, and lets the person run it again", async () => {
    const sent: DaemonOp[] = [];
    serve(sent);
    const words = "No account can run this step.\nClaude Code work: used a tool without asking Tamma";
    render(DevRunCard, { props: { run: normalizeRun(heldRun({ last_error: words, last_error_code: "provider_turn.no_ready_provider" }))! } });
    expect(screen.getByTestId("devrun-held")).toHaveTextContent(i18n.t("devruns.noAccount.title"));
    expect(screen.getByTestId("devrun-held-detail").textContent).toBe(words);
    expect(screen.queryByTestId("devrun-retrying")).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: i18n.t("devruns.held.runAgain") }));
    await waitFor(() => expect(sent.some((op) => op.op === "devruns_retry")).toBe(true));
  });

  it.each(["en", "ar"] as const)("has the wording in %s", (locale) => {
    i18n.setLocale(locale);
    for (const key of ["devruns.held.title", "devruns.held.body", "devruns.held.runAgain", "devruns.weaker.title", "devruns.weaker.body", "devruns.noAccount.title", "devruns.noAccount.body", "chat.weakerModelOnly", "dock.error.weakerModelOnly", "devruns.contextTooSmall.title", "devruns.contextTooSmall.body", "chat.contextTooSmall", "dock.error.contextTooSmall"] as const) {
      expect(i18n.t(key)).not.toBe(key);
    }
  });
});
