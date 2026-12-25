/**
 * "How the time went" on the run's completion card (`workflow.timing`): read
 * only when opened, every bucket named, waits and repairs listed with their
 * cause, each turn's account and model shown, wrong role labels flagged, and
 * numbers kept left-to-right in the Arabic view.
 */
import { cleanup, render, screen, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { apportion, bucketCells, fmtClock, fmtDuration, fmtTokenCount, parseRunTiming } from "../../usage/run-timing";
import RunTimingPanel from "../canvas/RunTimingPanel.svelte";

const zero = { agent_ms: 0, tools_ms: 0, person_ms: 0, repair_ms: 0, tamma_ms: 0, unexplained_ms: 0 };

const timing = {
  workflow_id: "wf-42",
  status: "completed",
  started_at_ms: Date.UTC(2026, 11, 6, 6, 53, 6),
  ended_at_ms: Date.UTC(2026, 11, 6, 7, 46, 59),
  wall_ms: 3_233_000,
  buckets: { agent_ms: 1_264_000, tools_ms: 0, person_ms: 1_817_000, repair_ms: 131_000, tamma_ms: 17_000, unexplained_ms: 4_000 },
  person: { tool_approvals: 13, tool_approval_ms: 1_470_000, cards: 5, card_ms: 347_000, pauses: 1, pause_ms: 40_000, replies: 1, reply_ms: 47_000 },
  tools_separable: false,
  phases: [
    {
      kind: "stage",
      id: "implement",
      title: "Implement",
      agent: "implementer",
      started_at_ms: Date.UTC(2026, 11, 6, 7, 5, 8),
      ended_at_ms: Date.UTC(2026, 11, 6, 7, 42, 5),
      wall_ms: 2_217_000,
      buckets: { ...zero, agent_ms: 724_000, person_ms: 1_484_000, tamma_ms: 9_000 },
      turns: 8,
      auto_allowed_tool_calls: 45,
      steps: [{ id: "red_review", started_at_ms: Date.UTC(2026, 11, 6, 7, 29, 24), ended_at_ms: 0, wall_ms: 18_000, buckets: { ...zero, agent_ms: 18_000 } }],
    },
    { kind: "stage", id: "merge", title: null, agent: null, actor: "tamma", started_at_ms: 0, ended_at_ms: 0, wall_ms: 1_000, buckets: { ...zero, tamma_ms: 1_000 }, turns: 0, auto_allowed_tool_calls: 0, steps: [] },
    { kind: "stage", id: "push", title: "Push changes", agent: "forge", started_at_ms: 0, ended_at_ms: 0, wall_ms: 2_000, buckets: { ...zero, tamma_ms: 2_000 }, turns: 0, auto_allowed_tool_calls: 0, steps: [] },
  ],
  delays: [
    { kind: "tool_approval", phase: "implement", step: "green", started_at_ms: 0, ms: 165_000, cause: "fs.read.secrets: action always requires human approval", answered_by: "person" },
    { kind: "repair", phase: "plan", step: null, started_at_ms: 0, ms: 37_000, cause: "PLAN.ACCEPTANCE_TEST_UNNAMED", answered_by: null },
  ],
  turns: [
    {
      index: 13, turn_id: "t13", phase: "plan", step: null, sub_thread: "Review", agent: "reviewer", role: "reviewer", work_role: "reviewer", routing_role: "reviewer_cross",
      inputs_role: "reviewer", role_flag: null, account: "claude", provider: "claude", requested_model: "sonnet", actual_model: "claude-sonnet-5-5",
      model_source: "reported", cli: { kind: "program", name: "claude", version: "2.1.337", path: "~/.local/bin/claude" },
      resumed: false, fell_back: false, fallback_reason: null, tokens: { input: 2, cache_read: 13_500, cache_write: 46_600, output: 2_400 },
      cost_usd: "0.141507", started_at_ms: 0, ms: 51_000, repair: null,
    },
    {
      index: 4, turn_id: "t4", phase: "requirements", step: "assess", sub_thread: null, agent: null, role: "planner", work_role: "architect",
      inputs_role: "product_owner", role_flag: "contradicts_inputs", account: "claude-a", provider: "claude", requested_model: "claude-opus-5-5",
      actual_model: null, model_source: "account_default", resumed: true, fell_back: true, fallback_reason: "claude-b: quota_exhausted", tokens: { input: 4, cache_read: null, cache_write: 14_300, output: 2_100 },
      cost_usd: "0.122311", started_at_ms: 0, ms: 27_000, repair: "FINDINGS.RANKING_UNSTABLE",
    },
  ],
  answers: [
    { kind: "acceptance", subject: "accept", phase: "research", answered_by: "rules", asked_at_ms: 0, wait_ms: 0 },
    { kind: "gate", subject: "merge", phase: "merge", answered_by: "orchestrator", asked_at_ms: 0, wait_ms: 4_000 },
    { kind: "card", subject: "test_command", phase: "implement", answered_by: "person", asked_at_ms: 0, wait_ms: 80_000 },
  ],
  mutations: [
    { recorded_at_ms: 0, origin: "ASK-28", occurrence: 1, point: "first", caught: true, failed_tests: 1, ms: 4_000 },
    { recorded_at_ms: 0, origin: "ASK-28", occurrence: 1, point: "inner", caught: false, failed_tests: 0, ms: 65_000 },
  ],
  notes: [
    { code: "no_tool_events", detail: "no ACT.TOOL events" },
    { code: "future_code", detail: "a note this build does not know" },
  ],
};

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  i18n.setLocale("en");
  i18n.setExperimental([]);
});

describe("run timing model", () => {
  it("reads untrusted JSON field by field", () => {
    const t = parseRunTiming(timing);
    expect(t.person.toolApprovals).toBe(13);
    expect(t.phases[0]!.steps[0]!.id).toBe("red_review");
    expect(t.turns[1]!.tokens.cacheRead).toBeNull();
    expect(t.turns[1]!.resumed).toBe(true);
    const empty = parseRunTiming("nonsense");
    expect(empty.phases).toEqual([]);
    expect(empty.buckets.agentMs).toBe(0);
    expect(empty.toolsSeparable).toBe(false);
    expect(empty.answers).toEqual([]);
    expect(t.turns[1]!.actualModel).toBeNull();
    expect(t.turns[1]!.modelSource).toBe("account_default");
    expect(t.person.pauses).toBe(1);
    expect(t.person.replyMs).toBe(47_000);
  });

  it("formats lengths, clock times, shares, tokens and models plainly", () => {
    expect(fmtDuration(0)).toBe("–");
    expect(fmtDuration(400)).toBe("<1s");
    expect(fmtDuration(65_000)).toBe("1m 05s");
    expect(fmtDuration(3_849_000)).toBe("1h 04m 09s");
    expect(fmtClock(Date.UTC(2026, 11, 6, 6, 53, 6))).toBe("06:53:06");
    expect(fmtTokenCount(3_945_142)).toBe("3.9M");
    expect(fmtTokenCount(2_713)).toBe("2.7K");
    expect(fmtTokenCount(8)).toBe("8");
    expect(fmtTokenCount(null)).toBe("?");
  });

  it("rounds shown lengths and shares so they add up to the shown total", () => {
    expect(apportion([1500, 1500, 1500], 4500, 4)).toEqual([2, 1, 1]);
    expect(apportion([1, 2, 997], 1000, 100)).toEqual([0, 0, 100]);
    expect(apportion([0, 0], 0, 0)).toEqual([0, 0]);
    // 53m 49s of cells under a 53m 52s total before; now they add up.
    const b = { agentMs: 1_211_700, toolsMs: 53_700, personMs: 1_816_700, repairMs: 131_700, tammaMs: 17_700, unexplainedMs: 1_300 };
    const wall = Object.values(b).reduce((x, y) => x + y, 0);
    const cells = bucketCells(b, wall);
    const secs = Object.values(cells).reduce((sum, c) => {
      const m = /(?:(\d+)m )?(\d+)s/.exec(c.time);
      return sum + (m ? Number(m[1] ?? 0) * 60 + Number(m[2]) : 0);
    }, 0);
    expect(secs).toBe(Math.floor(wall / 1000));
    expect(Object.values(cells).reduce((sum, c) => sum + parseInt(c.share, 10), 0)).toBe(100);
    expect(bucketCells({ ...b, agentMs: 200, toolsMs: 0 }, 200).agentMs.time).toBe("<1s");
  });
});

describe("how the time went", () => {
  it("says in words that a tool was not started because of its own files or version", async () => {
    const turns = timing.turns.map((t) => ({ ...t, fell_back: true, fallback_reason: "own_tool_settings" }));
    vi.spyOn(daemon, "request").mockResolvedValue({ ...timing, turns } as never);
    render(RunTimingPanel, { props: { runId: "wf-42" } });
    await userEvent.click(screen.getByText("How the time went"));
    const row = (await screen.findByTestId("run-timing-turns")).querySelector('[data-turn="4"]')!;
    expect(row.textContent).toContain("Fell back: not started because of its own files or version");
    expect(row.textContent).not.toContain("own_tool_settings");
  });

  it("reads the run's timing only when opened and names every bucket, delay and turn", async () => {
    const req = vi.spyOn(daemon, "request").mockResolvedValue(timing as never);
    render(RunTimingPanel, { props: { runId: "wf-42" } });
    expect(req).not.toHaveBeenCalled();
    await userEvent.click(screen.getByText("How the time went"));
    expect(req).toHaveBeenCalledWith("daemon_call", { op: { op: "workflow_timing", workflow_id: "wf-42" } });

    const buckets = await screen.findByTestId("run-timing-buckets");
    expect(buckets.textContent).toContain("53m 53s");
    expect(within(buckets).getByText("Waiting on you")).toBeTruthy();
    expect(buckets.textContent).toContain("30m 17s");
    expect(buckets.textContent).toContain("13 tool approvals");
    expect(buckets.textContent).toContain("5 questions, cards and gates");
    expect(buckets.textContent).toContain("1 pauses until resumed");
    expect(within(buckets).getByTestId("run-timing-replies").textContent).toContain("1 replies in the request chat");
    expect(within(buckets).getByTestId("run-timing-replies").textContent).toContain("47s");
    expect(buckets.textContent).toContain("Counted in agent time");
    expect(buckets.querySelector('[data-bucket="unexplainedMs"]')!.textContent).toContain("4s");

    const phases = screen.getByTestId("run-timing-phases");
    expect(phases.querySelector('[data-phase="implement"]')!.textContent).toContain("implementer");
    expect(within(phases.querySelector('[data-phase="implement"]') as HTMLElement).getByTestId("run-timing-auto-allowed").textContent).toContain("45 tool calls allowed by rules");
    expect(phases.querySelector('[data-step="red_review"]')!.textContent).toContain("18s");
    expect(phases.querySelector('[data-phase="push"]')!.textContent).toContain("Tamma");
    expect(phases.querySelector('[data-phase="merge"]')!.textContent).toContain("tamma");

    const delays = screen.getByTestId("run-timing-delays");
    const approval = delays.querySelector('[data-delay="tool_approval"]')!;
    expect(approval.textContent).toContain("Tool approval");
    expect(approval.textContent).toContain("implement/green");
    expect(approval.textContent).toContain("2m 45s");
    expect(approval.textContent).toContain("You");
    expect(approval.textContent).toContain("fs.read.secrets");
    expect(delays.querySelector('[data-delay="repair"]')!.textContent).toContain("Repair round");

    const turns = screen.getByTestId("run-timing-turns");
    const review = turns.querySelector('[data-turn="13"]')!;
    expect(within(review as HTMLElement).getByTestId("run-timing-requested").textContent).toContain("sonnet");
    expect(within(review as HTMLElement).getByTestId("run-timing-actual").textContent).toContain("claude-sonnet-5-5");
    expect(review.textContent).toContain("claude · claude");
    expect(review.textContent).toContain("reviewer via reviewer_cross");
    expect(review.textContent).toContain("New");
    expect(review.textContent).toContain("$0.141507");
    const req4 = turns.querySelector('[data-turn="4"]')!;
    expect(req4.textContent).toContain("Resumed");
    // Not reported: unknown, never the requested model.
    const actual = within(req4 as HTMLElement).getByTestId("run-timing-actual");
    expect(actual.textContent!.trim()).toBe("unknown");
    expect(actual.getAttribute("title")).toBe("account_default");
    expect(within(req4 as HTMLElement).getByTestId("run-timing-requested").textContent).toContain("claude-opus-5-5");
    expect(req4.textContent).toContain("claude-b: quota_exhausted");
    expect(req4.textContent).toContain("4 / ? / 14.3K / 2.1K");
    expect(within(req4 as HTMLElement).getByTestId("run-timing-role-flag").textContent).toContain("product_owner");
    expect(turns.textContent).toContain("FINDINGS.RANKING_UNSTABLE");

    const answers = screen.getByTestId("run-timing-answers");
    expect(answers.querySelector('[data-answer="rules"]')!.textContent).toContain("Rules");
    expect(answers.querySelector('[data-answer="rules"]')!.textContent).toContain("Acceptance check");
    expect(answers.querySelector('[data-answer="orchestrator"]')!.textContent).toContain("Tamma");
    expect(answers.querySelector('[data-answer="person"]')!.textContent).toContain("You");

    // Each run with one asked exact string changed, and what it cost.
    const mutations = screen.getByTestId("run-timing-mutations");
    const caught = mutations.querySelector('[data-caught="true"]')!;
    expect(caught.textContent).toContain("ASK-28");
    expect(caught.textContent).toContain("first character");
    expect(caught.textContent).toContain("yes");
    expect(caught.textContent).toContain("4s");
    const uncaught = mutations.querySelector('[data-caught="false"]')!;
    expect(uncaught.textContent).toContain("inner character");
    expect(uncaught.textContent).toContain("no");
    expect(uncaught.textContent).toContain("1m 05s");

    const notes = screen.getByTestId("run-timing-notes");
    expect(notes.textContent).toContain("tool time is counted in agent time");
    expect(notes.textContent).toContain("a note this build does not know");
  });

  it("keeps numbers, ids and causes left-to-right in the Arabic view", async () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    vi.spyOn(daemon, "request").mockResolvedValue(timing as never);
    render(RunTimingPanel, { props: { runId: "wf-42" } });
    await userEvent.click(screen.getByText("أين ذهب الوقت"));
    const buckets = await screen.findByTestId("run-timing-buckets");
    expect(within(buckets).getByText("انتظار ردّك")).toBeTruthy();
    const person = buckets.querySelector('[data-bucket="personMs"]')!;
    expect([...person.querySelectorAll("td")].every((td) => td.getAttribute("dir") === "ltr")).toBe(true);
    const approval = screen.getByTestId("run-timing-delays").querySelector('[data-delay="tool_approval"]')!;
    const cause = [...approval.querySelectorAll("bdi")].find((el) => el.textContent?.includes("fs.read.secrets"));
    expect(cause?.getAttribute("dir")).toBe("ltr");
    const model = [...screen.getByTestId("run-timing-turns").querySelectorAll("bdi")].find((el) => el.textContent?.includes("claude-sonnet-5-5"));
    expect(model?.getAttribute("dir")).toBe("ltr");
    const unknown = screen.getByTestId("run-timing-turns").querySelector('[data-turn="4"] [data-testid="run-timing-actual"]')!;
    expect(unknown.textContent!.trim()).toBe("غير معروف");
  });

  it("shows an actual model only when it was reported, for every model source", async () => {
    const sources: [string | null, string | null, string | null][] = [
      ["reported", null, "model-real"],
      ["selected", "model-asked", null],
      ["account_default", null, null],
      ["catalog", null, null],
      ["unresolved", null, null],
      [null, null, null],
    ];
    const turns = sources.map(([source, requested, actual], i) => ({
      ...timing.turns[0],
      index: i + 1,
      turn_id: `s${i}`,
      requested_model: requested,
      actual_model: actual,
      model_source: source,
    }));
    vi.spyOn(daemon, "request").mockResolvedValue({ ...timing, turns } as never);
    render(RunTimingPanel, { props: { runId: "wf-42" } });
    await userEvent.click(screen.getByText("How the time went"));
    const table = await screen.findByTestId("run-timing-turns");
    sources.forEach(([source, requested, actual], i) => {
      const row = table.querySelector(`[data-turn="${i + 1}"]`) as HTMLElement;
      const shown = within(row).getByTestId("run-timing-actual");
      expect(shown.textContent!.trim()).toBe(actual ?? "unknown");
      expect(shown.getAttribute("title")).toBe(source);
      expect(within(row).getByTestId("run-timing-requested").textContent!.trim()).toBe(requested ?? "–");
    });
    expect(screen.getByTestId("run-timing-person-overlap").textContent).toContain("Waits can overlap");
  });

  it("names the CLI each turn ran, and unknown for a turn recorded without one", async () => {
    const parsed = parseRunTiming(timing);
    expect(parsed.turns[0]!.cli).toEqual({ kind: "program", name: "claude", version: "2.1.337", path: "~/.local/bin/claude" });
    expect(parsed.turns[1]!.cli).toBeNull();
    const turns = [
      timing.turns[0],
      { ...timing.turns[0], index: 2, turn_id: "u2", cli: { name: "codex", version: "unknown", path: null } },
      { ...timing.turns[1], index: 3 },
      { ...timing.turns[0], index: 5, turn_id: "u5", cli: { kind: "none" } },
      { ...timing.turns[0], index: 6, turn_id: "u6", cli: { kind: "bundled", name: "claude" } },
    ];
    vi.spyOn(daemon, "request").mockResolvedValue({ ...timing, turns } as never);
    render(RunTimingPanel, { props: { runId: "wf-42" } });
    await userEvent.click(screen.getByText("How the time went"));
    const table = await screen.findByTestId("run-timing-turns");
    const cli = (i: number) => within(table.querySelector(`[data-turn="${i}"]`) as HTMLElement).getByTestId("run-timing-cli");
    expect(cli(13).textContent!.trim()).toBe("claude 2.1.337");
    expect(cli(13).getAttribute("title")).toBe("~/.local/bin/claude");
    expect(cli(2).textContent!.trim()).toBe("codex unknown");
    // An older run's turn has no CLI on record.
    expect(cli(3).textContent!.trim()).toBe("unknown");
    // No CLI ran (an API account, or a local server such as Ollama or LM Studio), or the Agent SDK's own: said plainly, not as unknown,
    // in the same words `tamma timing` uses.
    expect(cli(5).textContent!.trim()).toBe("no CLI");
    expect(cli(5).querySelector(".text-warn")).toBeNull();
    expect(cli(6).textContent!.replace(/\s+/g, " ").trim()).toBe("claude (Agent SDK's own)");
  });

  it("shows the recorded owner role with Brain's raw role in parentheses when different", async () => {
    const designTurn = {
      ...timing.turns[0],
      index: 1,
      turn_id: "t-design",
      phase: "implement",
      step: "design",
      role: "architect",
      brain_role: "planner",
      work_role: null,
      routing_role: null,
      inputs_role: "architect",
      role_flag: null,
    };
    const parsed = parseRunTiming({ ...timing, turns: [designTurn] });
    expect(parsed.turns[0]!.role).toBe("architect");
    expect(parsed.turns[0]!.brainRole).toBe("planner");
    expect(parsed.turns[0]!.workRole).toBeNull();
    expect(parsed.turns[0]!.routingRole).toBeNull();
    vi.spyOn(daemon, "request").mockResolvedValue({ ...timing, turns: [designTurn] } as never);
    render(RunTimingPanel, { props: { runId: "wf-42" } });
    await userEvent.click(screen.getByText("How the time went"));
    const row = (await screen.findByTestId("run-timing-turns")).querySelector('[data-turn="1"]') as HTMLElement;
    expect(row.textContent).toContain("architect");
    expect(row.textContent).toContain("(planner)");
    expect(row.textContent).not.toContain("developer");
  });

  it("says so when the timing can't be read", async () => {
    vi.spyOn(daemon, "request").mockRejectedValue(new Error("down"));
    render(RunTimingPanel, { props: { runId: "wf-42" } });
    await userEvent.click(screen.getByText("How the time went"));
    expect((await screen.findByTestId("run-timing-failed")).textContent).toContain("couldn't be read");
  });
});
