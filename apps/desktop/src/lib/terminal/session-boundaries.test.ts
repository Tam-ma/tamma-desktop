import { expect, it } from "vitest";
import { ScrollbackRing, normalizeOutput, normalizeGrant, normalizeTerminals, leaseState, shouldRenew } from "./session";
import type { LeaseState } from "./session";

const session = normalizeTerminals({ terminals: [null, { terminal_id: "build", cwd: "/workspace/repo", lease_holder: 1, lease_fence: 2 }] })[0]!;
const grant = normalizeGrant({ holder: 1, fence: 2, ttl_ms: 40 }, 100)!;
const states = {
  mine: [session, grant, 130],
  expired: [session, grant, 141],
  other: [{ ...session, leaseFence: 3 }, grant, 110],
  free: [{ ...session, leaseHolder: null }, null, 100],
} satisfies Record<LeaseState, Parameters<typeof leaseState>>;

it.each(Object.entries(states))("reports a %s lease from the daemon's session and grant", (state, args) => {
  const [info, local, now] = args;
  expect(leaseState(info, local, now)).toBe(state);
});

it("renews at the half-life of an accepted grant", () => {
  expect(shouldRenew(grant, 119)).toBe(false);
  expect(shouldRenew(grant, 120)).toBe(true);
  expect(shouldRenew(normalizeGrant({ holder: 1 }, 100), 1000)).toBe(false);
});

it("joins output pages before showing a line and trims complete old lines", () => {
  const ring = new ScrollbackRing(2, 100);
  for (const chunk of ["old\npro", "gress\rdone\r\n", "last\n"]) {
    ring.append(normalizeOutput({ data: btoa(chunk) }, atob).data);
  }
  expect(ring.view()).toEqual([{ id: 2, text: "done" }, { id: 3, text: "last" }]);
  expect(ring.dropped).toBe(1);
  ring.clear();
  expect(ring.view()).toEqual([]);
  expect(ring.byteSize).toBe(0);
});

// BUG: only completed lines participate in eviction.
it.fails("bounds retained partial output before the first newline", () => {
  const ring = new ScrollbackRing(10, 16);
  ring.append("x".repeat(32));
  expect(ring.view().map((line) => line.text).join("").length).toBeLessThanOrEqual(16);
});

// BUG: completed lines are charged by UTF-16 length instead of UTF-8 bytes.
it.fails("counts the encoded size of non-ASCII lines against the byte limit", () => {
  const ring = new ScrollbackRing(10, 8);
  ring.append("界界\n界\n");
  expect(ring.view().map((line) => line.text)).toEqual(["界"]);
});

// BUG: stripping control codes before joining chunks leaves visible fragments.
it.fails("renders the same text when a terminal colour sequence spans two output pages", () => {
  const ring = new ScrollbackRing();
  ring.append("\x1b[3");
  ring.append("1mfailed\x1b[0m\n");
  expect(ring.view()[0]?.text).toBe("failed");
});
