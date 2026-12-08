import { describe, expect, it } from "vitest";
import { tutorialLevelsReply } from "../../test/fixtures/tutorial-matrix";
import { ar } from "../i18n/catalog.ar";
import { en } from "../i18n/catalog.en";
import {
  alwaysAsk,
  canAdvance,
  freshProgress,
  loadTutorialMatrix,
  parseTutorialMatrix,
  parseTutorialStatus,
  partition,
  plainAbout,
  presetAdds,
  presets,
  SCREENS,
  ticksToRecord,
  type TutorialMatrix,
} from "./model";

const matrix = (): TutorialMatrix => parseTutorialMatrix(tutorialLevelsReply());

describe("automation tutorial model", () => {
  it("reads the matrix through the one function, from the background service", async () => {
    const ops: unknown[] = [];
    const m = await loadTutorialMatrix({ call: async (op) => (ops.push(op), tutorialLevelsReply()) });
    expect(ops).toEqual([{ op: "governance_tutorial_levels" }]);
    expect(m.dial).toEqual({ min: 0, max: 100, default: 75, never: 101 });
    expect(m.actions.length).toBeGreaterThan(200);
    expect(() => parseTutorialMatrix({ dial: {}, actions: [] })).toThrow();
  });

  it("builds screen 5's two lists for 75 from the matrix, exactly as the spec says", () => {
    const { runs, asks } = partition(matrix(), 75);
    expect(runs.map((r) => r.id)).toEqual([
      "fs.read",
      "fs.read.toolchain",
      "fs.write",
      "git.commit",
      "test.run",
      "deps.add",
      "git.push",
      "forge.pr.create",
      "forge.pr.comment",
      "tracker.issue.comment",
      "tracker.issue.create",
      "deploy.dev",
      "tracker.issue.close",
      "deploy.qa",
    ]);
    expect(asks.map((r) => r.id)).toEqual([
      "shell.run",
      "message.send.team",
      "deploy.staging",
      "fs.read.outside",
      "git.release.publish",
      "forge.pr.review.approve",
      "forge.pr.merge.default",
      "deploy.production",
      "fs.write.outside",
    ]);
  });

  it("follows the matrix when a level changes, rather than a written-in list", () => {
    const m = matrix();
    const moved: TutorialMatrix = { ...m, actions: m.actions.map((a) => (a.id === "git.push" ? { ...a, level: 80 } : a)) };
    expect(partition(m, 75).runs.some((r) => r.id === "git.push")).toBe(true);
    expect(partition(moved, 75).asks.some((r) => r.id === "git.push")).toBe(true);
  });

  it("never runs an always-ask action, even at 100", () => {
    const { runs, asks } = partition(matrix(), 100);
    expect(runs.some((r) => r.id === "deploy.production")).toBe(false);
    expect(asks.map((r) => r.id)).toEqual(["deploy.production", "fs.write.outside"]);
    // Plain reads are level 0: only they run at dial 0.
    expect(partition(matrix(), 0).runs.map((r) => r.id)).toEqual(["fs.read"]);
  });

  it("says how many actions are locked, and names none the matrix no longer locks (#601)", () => {
    expect(en["tutorial.s6.locked"]).toMatch(/^Eight actions /);
    expect(en["tutorial.s6.locked"]).not.toMatch(/sandbox/);
    expect(ar["tutorial.s6.locked"]).toMatch(/^ثمانية إجراءات /);
    expect(ar["tutorial.s6.locked"]).not.toMatch(/البيئة المعزولة/);
  });

  it("lists the always-ask actions with the eight locked ones first, in plain words", () => {
    const m = matrix();
    const all = alwaysAsk(m);
    // Every action at the never-runs level, as the background service reports them (the
    // matrix's own test pins how many there are).
    expect(all.length).toBe(m.actions.filter((a) => a.level === m.dial.never).length);
    expect(all.length).toBeGreaterThan(8);
    // Shell the reader names as invalid or past its limits never runs without the person.
    expect(all.slice(0, 8).map((a) => a.id)).toEqual([
      "account.credentials.change",
      "fs.write.agent_permissions",
      "governance.change",
      "net.request.local.tamma",
      "net.request.tamma_token",
      "shell.invalid",
      "shell.oversize",
      "shell.run.elevated",
    ]);
    expect(all.every((a) => a.level === 101)).toBe(true);
    const banned = /tammad|daemon|orchestrat|\bbrain\b|\borc\b/i;
    expect(all.filter((a) => banned.test(plainAbout(a.about)))).toEqual([]);
    // Leaving plan mode and answering an agent's question are always the person's.
    const about = (id: string) => plainAbout(all.find((a) => a.id === id)?.about ?? "");
    expect(about("agent.mode.switch")).toBe("The agent enters or leaves plan mode, or switches to another of its modes.");
    expect(about("agent.ask.person")).toBe("The agent asks the person a question and waits for the answer.");
  });

  it("offers presets with 75 among them, each with what it adds", () => {
    const m = matrix();
    expect(presets(m)).toEqual([0, 25, 50, 75, 100]);
    expect(presetAdds(m, 0).map((r) => r.id)).toEqual(["fs.read"]);
    expect(presetAdds(m, 75).map((r) => r.id)).toContain("git.push");
    expect(presetAdds(m, 75).map((r) => r.id)).not.toContain("git.commit");
    expect(presetAdds(m, 100).map((r) => r.id)).toContain("forge.pr.merge.default");
  });

  it("opens the next screen only after that screen's own action", () => {
    const p = freshProgress();
    const blocked = SCREENS.filter((s) => !canAdvance(s.n, p)).map((s) => s.n);
    expect(blocked).toEqual([2, 4, 5, 7, 8, 12]);
    p.ticks[2] = "t";
    p.sliderMoved = true;
    p.ticks[5] = "t";
    p.practice = { push: "approved" };
    expect(canAdvance(7, p)).toBe(false);
    // Changing the same request's answer is still one request.
    p.practice = { push: "declined" };
    expect(canAdvance(7, p)).toBe(false);
    p.practice = { push: "approved", command: "approved" };
    expect(canAdvance(7, p)).toBe(false);
    p.practice = { push: "approved", command: "declined" };
    p.overrideSeen = true;
    expect(ticksToRecord(p)).toBeNull();
    p.ticks[12] = "t";
    expect(SCREENS.every((s) => canAdvance(s.n, p))).toBe(true);
    expect(ticksToRecord(p)).toEqual([
      { screen: 2, statement: "ai-mistakes/1", at: "t" },
      { screen: 5, statement: "default-75/1", at: "t" },
      { screen: 12, statement: "turn-on/1", at: "t" },
    ]);
  });

  it("treats an unreadable status as paused", () => {
    expect(parseTutorialStatus({ completed: false }).automationPaused).toBe(true);
    expect(parseTutorialStatus({ completed: true, automation_paused: false, needs_update: false }).automationPaused).toBe(false);
    expect(() => parseTutorialStatus(null)).toThrow();
  });
});
