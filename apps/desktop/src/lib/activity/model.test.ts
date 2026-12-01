import { describe, expect, it } from "vitest";
import {
  compareActivitySeq,
  mergeActivityItems,
  normalizeActivityItem,
  normalizeActivityPage,
  type ActivityItem,
} from "./model";

function raw(seq: string, extra: Record<string, unknown> = {}) {
  return {
    id: `event-${seq}`,
    seq,
    at: "2026-01-01T00:00:00Z",
    project_id: "p1",
    run_id: "r1",
    agent_id: "implementer",
    agent_label: "Developer",
    category: "change",
    title: "Changes saved",
    detail: "Open the saved diff to review this turn.",
    tamma_decided: false,
    done_stamp: false,
    ...extra,
  };
}

describe("Activity wire model", () => {
  it("copies only known metadata and never unknown secret-looking fields", () => {
    const marker = "sk_test_FAKE_ACTIVITY_MARKER_NEVER_RENDER";
    const item = normalizeActivityItem(raw("9007199254740993", {
      secret_value: marker,
      payload: { credential: marker },
      decision: { unexpected: marker },
    }));
    expect(item?.seq).toBe("9007199254740993");
    expect(item?.title).toBe("Changes saved");
    expect(JSON.stringify(item)).not.toContain(marker);
    expect(JSON.stringify(item)).not.toContain("payload");
  });

  it("normalizes pages and rejects malformed rows without dropping safe rows", () => {
    const page = normalizeActivityPage({
      items: [raw("2"), null, raw("bad", { seq: "not a sequence" }), raw("1")],
      has_more: true,
      next_before_seq: "1",
      head: "2",
      facets: { runs: [{ id: "r1", label: "Run r1" }], agents: [{ id: "implementer", label: "Developer" }] },
    });
    expect(page.items.map((item) => item.seq)).toEqual(["2", "1"]);
    expect(page.nextBeforeSeq).toBe("1");
    expect(page.facets.runs[0]?.label).toBe("Run r1");
  });

  it("merges live pages newest first without duplicates or precision loss", () => {
    const one = normalizeActivityItem(raw("1")) as ActivityItem;
    const high = normalizeActivityItem(raw("9007199254740993")) as ActivityItem;
    const higher = normalizeActivityItem(raw("9007199254740994")) as ActivityItem;
    const merged = mergeActivityItems([one, high], [higher, high]);
    expect(merged.map((item) => item.seq)).toEqual(["9007199254740994", "9007199254740993", "1"]);
    expect(compareActivitySeq(higher.seq, high.seq)).toBeGreaterThan(0);
    expect(mergeActivityItems(merged, [higher])).toEqual(merged);
  });
});
