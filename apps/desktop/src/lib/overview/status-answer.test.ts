import { describe, expect, it } from "vitest";
import { decodeStatusAnswer, localizeSourceName, parseSourceLink, statusLinesFromAnswer } from "./status-answer";

/** `workflow.status_answer` as tammad answers it (status-answer's reconciled, sourced output). */
const RAW = {
  project_id: "proj-1",
  workflow_id: "wf-status-9",
  status: "completed",
  answered_at: "2026-12-19T10:00:00.000Z",
  question: "What's the status?",
  claims: [
    {
      bucket: "done",
      entity_key: "run:wf-plan",
      statement: "Plan for D15-26 — completed",
      waiting_on: null,
      source_id: "run:wf-plan",
      source_link: "tamma://workflow/wf-plan",
      state: "completed",
    },
    {
      bucket: "waiting",
      entity_key: "task:t-1",
      statement: "Approve plan — pending",
      waiting_on: "You",
      source_id: "task:t-1",
      source_link: "tamma://workflow/wf-card",
      state: "pending",
    },
    {
      bucket: "waiting",
      entity_key: "pr:855",
      statement: "PR #855 checks — failing",
      waiting_on: "CI",
      source_id: "issue-link:thr-1",
      source_link: "https://github.com/Tam-ma/tamma-desktop/pull/855",
      state: "failing",
    },
    {
      bucket: "next",
      entity_key: "run:wf-d15",
      statement: "D15-26 — running (Implement)",
      waiting_on: null,
      source_id: "event:42",
      source_link: "tamma://workflow/wf-d15?cursor=42",
      state: "running",
    },
    {
      bucket: "other",
      entity_key: "event-entity:x",
      statement: "Mirror — paused",
      waiting_on: null,
      source_id: "thread:m-1",
      source_link: "tamma://inbox",
      state: "paused",
    },
    // A claim without a source link is never shown.
      { bucket: "done", entity_key: "x", statement: "Unsourced", waiting_on: null, source_id: "", source_link: "", state: "done" },
  ],
  stale_items: [
    {
      entity_key: "decision:model-routing",
      stale_source_id: "pr-855-body",
      stale_link: "https://github.com/Tam-ma/tamma-desktop/pull/855",
      stale_claim: "PR body says awaiting approval",
      live_source_id: "lawh-model-routing",
      live_link: "https://lawh.tamma.dev/tamma/model-routing",
      live_state: "decided",
      suggested_action: "Update the PR body: the decision is decided.",
    },
  ],
  sources_checked: ["event store", "decision board", "workflow runs"],
  sources_unread: ["tracker issues"],
  notes: ["Searched the newest 200 events only."],
  computed_check_ok: true,
  link: "tamma://workflow/wf-status-9",
};

const t = (key: string, params?: Record<string, unknown>): string =>
  params ? `${key}(${Object.entries(params).map(([k, v]) => `${k}=${String(v)}`).join(",")})` : key;

describe("status-answer output in the Overview (D15-26)", () => {
  it("decodes the reconciled, sourced answer and drops claims without a source", () => {
    const answer = decodeStatusAnswer(RAW)!;
    expect(answer.workflowId).toBe("wf-status-9");
    expect(answer.checkOk).toBe(true);
    expect(answer.claims).toHaveLength(5);
    expect(answer.claims.every((c) => c.sourceLink.length > 0)).toBe(true);
    expect(answer.stale).toHaveLength(1);
    expect(answer.sourcesChecked).toEqual(["event store", "decision board", "workflow runs"]);
    expect(answer.sourcesUnread).toEqual(["tracker issues"]);
    expect(answer.notes).toEqual(["Searched the newest 200 events only."]);
    expect(answer.answeredAt).toBe(Date.parse("2026-12-19T10:00:00.000Z"));
  });

  it("refuses anything that is not a status-answer result", () => {
    expect(decodeStatusAnswer(null)).toBeNull();
    expect(decodeStatusAnswer({})).toBeNull();
    expect(decodeStatusAnswer({ workflow_id: "wf", claims: "nope" })).toBeNull();
    // Unknown buckets file under Other, never guessed into Done.
    const odd = decodeStatusAnswer({ ...RAW, claims: [{ ...RAW.claims[0], bucket: "mystery" }] })!;
    expect(odd.claims[0]!.bucket).toBe("other");
  });

  it("parses each source link into somewhere the Overview can open", () => {
    // The run opens; Desktop has no view that lands on one event, so the cursor is not kept.
    expect(parseSourceLink("tamma://workflow/wf%2F1?cursor=42")).toEqual({ kind: "run", workflowId: "wf/1" });
    expect(parseSourceLink("tamma://workflow/wf-plan")).toEqual({ kind: "run", workflowId: "wf-plan" });
    expect(parseSourceLink("tamma://inbox")).toEqual({ kind: "inbox" });
    expect(parseSourceLink("https://github.com/o/r/pull/855")).toEqual({ kind: "url", url: "https://github.com/o/r/pull/855", prNumber: 855 });
    expect(parseSourceLink("https://lawh.tamma.dev/x")).toEqual({ kind: "url", url: "https://lawh.tamma.dev/x" });
    // Only https pages open outside the app.
    expect(parseSourceLink("http://example.com/pull/1")).toEqual({ kind: "none" });
    expect(parseSourceLink("javascript:alert(1)")).toEqual({ kind: "none" });
    expect(parseSourceLink("event:#42")).toEqual({ kind: "none" });
  });

  it("maps every claim to a status line with its own source link, and stale items to flags", () => {
    const lines = statusLinesFromAnswer(decodeStatusAnswer(RAW)!, t);
    expect(lines.done.map((l) => l.text)).toEqual(["Plan for D15-26 — completed"]);
    expect(lines.waiting.map((l) => l.text)).toEqual(["Approve plan — pending", "PR #855 checks — failing"]);
    expect(lines.next.map((l) => l.text)).toEqual(["D15-26 — running (Implement)"]);
    expect(lines.other.map((l) => l.text)).toEqual(["Mirror — paused"]);

    const [card, pr] = lines.waiting;
    expect(card!.waitingOn).toBe("overview.actor.you");
    expect(card!.source).toMatchObject({ kind: "decision", label: "overview.source.decision", id: "wf-card", link: "tamma://workflow/wf-card" });
    expect(pr!.waitingOn).toBe("CI");
    expect(pr!.source).toMatchObject({ kind: "pr", label: "overview.source.pr(number=855)", url: "https://github.com/Tam-ma/tamma-desktop/pull/855" });

    const run = lines.done[0]!;
    expect(run.source).toMatchObject({ kind: "run", label: "overview.source.run", id: "wf-plan" });
    const ev = lines.next[0]!;
    expect(ev.source).toMatchObject({ kind: "event", label: "overview.source.event(seq=42)", id: "wf-d15" });
    expect(lines.other[0]!.source).toMatchObject({ kind: "inbox", label: "overview.source.thread" });

    expect(lines.staleFlags).toHaveLength(1);
    const flag = lines.staleFlags[0]!;
    expect(flag.text).toBe("PR body says awaiting approval");
    expect(flag.staleNote).toBe("Update the PR body: the decision is decided.");
    expect(flag.source).toMatchObject({ kind: "pr", url: "https://github.com/Tam-ma/tamma-desktop/pull/855" });
    expect(flag.live).toMatchObject({ kind: "url", url: "https://lawh.tamma.dev/tamma/model-routing" });

    // Line ids are unique even when two claims share a source.
    const ids = [...lines.done, ...lines.waiting, ...lines.next, ...lines.other, ...lines.staleFlags].map((l) => l.id);
    expect(new Set(ids).size).toBe(ids.length);
  });

  it("names tammad's sources in the reader's language, and leaves a name it does not know as is", () => {
    expect(localizeSourceName("event store", t)).toBe("overview.sourceKind.eventStore");
    expect(localizeSourceName("PRs & checks", t)).toBe("overview.sourceKind.pullRequests");
    expect(localizeSourceName("linked issues & PRs (local records)", t)).toBe("overview.sourceKind.localLinks");
    expect(localizeSourceName("a new source", t)).toBe("a new source");
  });
});
