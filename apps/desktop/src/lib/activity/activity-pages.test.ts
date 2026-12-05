import { describe, expect, it } from "vitest";
import {
  activityActionLabel, compareActivitySeq, mergeActivityItems, normalizeActivityPage,
  normalizeActivityUpdates, normalizeReplayState, normalizeReplaySteps, requestFacetLabel,
  type ActivityCategory, type ActivityLink,
} from "./model";

const event = { id: "one", seq: 1, at: "2026-01-01", project_id: "project", title: "A change", category: "change" };
const decision = { id: "choice", action: "Edit", reason: "Requested", answered_by: "Reviewer", outcome: "Allowed" };

describe("activity pages shared by the timeline and replay", () => {
  const categories = {
    message: true, run: true, agent: true, decision: true, approval: true, change: true,
    error: true, account: true, usage: true, completion: true,
  } satisfies Record<ActivityCategory, true>;

  it.each(Object.keys(categories))("keeps %s on both live and replay rows", (category) => {
    const item = { ...event, category };
    expect(normalizeActivityUpdates({ items: [item, null] }, "8").items.map(i => i.category)).toEqual([category]);
    expect(normalizeReplaySteps({ steps: [null, item], truncated: true })).toMatchObject({
      steps: [{ category, seq: "1" }], truncated: true,
    });
  });

  it.each([
    { id: "" }, { seq: -1 }, { seq: 1.1 }, { seq: Number.MAX_SAFE_INTEGER + 1 },
    { at: null }, { project_id: "" }, { title: "x".repeat(301) }, { category: "other" },
  ])("rejects a malformed row %j without hiding its neighbor", (patch) => {
    expect(normalizeActivityPage({ items: [{ ...event, ...patch }, event] }).items.map(i => i.id)).toEqual(["one"]);
  });

  it.each(Object.keys(decision))("keeps the event when a decision is missing %s", (field) => {
    expect(normalizeReplaySteps({ steps: [{ ...event, decision: { ...decision, [field]: null } }] }).steps)
      .toMatchObject([{ decision: null, title: "A change" }]);
  });

  it("bounds decision levels and explanation parts before replay renders them", () => {
    const parts = ["valid", null, "x".repeat(121), ...Array<string>(14).fill("detail"), "last"];
    const page = normalizeActivityPage({ items: [{ ...event, decision: {
      ...decision, parts, action_level: 120, automation_level: -5, shape: "read", scope: "local", cost: "low",
    } }] });
    expect(page.items[0]?.decision).toEqual({
      id: "choice", action: "Edit", reason: "Requested", answeredBy: "Reviewer", outcome: "Allowed",
      actionLevel: 101, automationLevel: 0, choice: null, shape: "read", scope: "local", cost: "low",
      parts: ["valid", ...Array<string>(13).fill("detail")],
    });
  });

  const links = { run: true, diff: true, pr: true } satisfies Record<ActivityLink["kind"], true>;
  it.each(Object.keys(links))("preserves the %s navigation destination", (kind) => {
    const link = { kind, number: 12, url: "https://example.org/pull/12", run_id: "r1", checkpoint_id: "c1" };
    expect(normalizeActivityPage({ items: [{ ...event, link }] }).items[0]?.link)
      .toEqual({ kind, number: 12, url: link.url, runId: "r1", checkpointId: "c1" });
  });

  it("preserves the last live cursor and discards unusable facets", () => {
    expect(normalizeActivityUpdates({ next_after_seq: -1, reset: true, facets: {
      runs: [{ label: "no id" }, { id: "no label" }, { id: "ok", label: "Review" }], agents: [null],
    } }, "9007199254740993")).toEqual({
      items: [], hasMore: false, nextAfterSeq: "9007199254740993", reset: true,
      facets: { runs: [{ id: "ok", label: "Review" }], agents: [] },
    });
    expect(normalizeActivityPage({ head: "x" }).head).toBe("0");
    expect(normalizeReplayState({ run: { id: "r1" } })).toEqual({ seq: "0", run: null });
  });

  it("orders equal sequences by id and replaces an existing row when live detail arrives", () => {
    const page = normalizeActivityPage({ items: ["b", "c", "a"].map(id => ({ ...event, id })) });
    const live = normalizeActivityUpdates({ items: [{ ...event, id: "b", title: "Updated" }] }, "1");
    expect(mergeActivityItems(page.items, live.items).map(i => [i.id, i.title]))
      .toEqual([["a", "A change"], ["b", "Updated"], ["c", "A change"]]);
    expect(compareActivitySeq("0001", "1")).toBe(0);
    expect(compareActivitySeq("11", "12")).toBeLessThan(0);
  });

  it("translates legacy request labels and retains custom labels", () => {
    expect(requestFacetLabel("Run 42")).toBe("Request 42");
    expect(requestFacetLabel("Coding run")).toBe("Coding work");
    expect(requestFacetLabel("My work")).toBe("My work");
    expect(activityActionLabel("Control a run")).toBe("Manage a request");
    expect(activityActionLabel("Deploy")).toBe("Deploy");
  });
});
