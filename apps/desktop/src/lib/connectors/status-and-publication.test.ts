import { describe, expect, it } from "vitest";
import {
  destinationCapability, flowReduce, healthOf, INITIAL_FLOW, normalizeAccounts, normalizeDocuments,
  normalizeMerge, normalizeResources, normalizeStatus, receiptFromLawh, renderPreview, sanitizeConnectorError,
  stackResumable, type FlowAction,
} from "./model";

describe("connector account health", () => {
  const account = normalizeAccounts({ accounts: [{ kind: "github", auth_status: "ok" }] })[0]!;

  it.each([
    { sync: ["2026-01-04", "2026-01-02"], expected: Date.UTC(2026, 0, 2) },
    { sync: ["", "2026-01-02"], expected: null },
    { sync: ["2026-01-02", ""], expected: null },
  ])("uses the oldest known success only when all streams have one: $sync", ({ sync, expected }) => {
    const result = normalizeStatus({ sync: sync.map((date, i) => ({
      resource: "repo:example", ...(i === 0 ? { last_success_at: date } : { synced_at: date }),
      bootstrap_state: i === 0 ? "in_progress" : "complete",
    })), mutations: { pending: 2, invalid: "3" }, budget: { remaining: 0, limit: 12 } });
    expect(result.sync).toEqual([{ resource: "repo:example", syncedAt: expected, stale: true }]);
    expect(result.budget).toEqual({ remaining: 0, limit: 12 });
    expect(result.mutations).toEqual({ pending: 2 });
    expect(healthOf(account, result)).toBe("stale");
  });

  it.each([
    ["ok", null, "unknown"], ["unknown", null, "degraded"],
    ["ok", { probe: { ok: false } }, "degraded"],
    ["ok", { probe: { ok: false, code: "CONNECTOR.AUTH.EXPIRED" } }, "expired"],
    ["expired", {}, "expired"],
    ["ok", { mutations: { quarantined: 1 }, sync: [{ stale: true }] }, "degraded"],
    ["ok", { probe: null, sync: [{ last_error: "offline" }] }, "stale"],
    ["unknown", { probe: { ok: true } }, "degraded"],
    ["ok", { probe: { ok: true } }, "healthy"],
  ] as const)("maps %s and %j to the account badge %s", (authStatus, raw, expected) => {
    expect(healthOf({ ...account, authStatus }, raw === null ? null : normalizeStatus(raw))).toBe(expected);
  });

  it("leaves unknown accounts and unidentified resources out of destination choices", () => {
    const accounts = normalizeAccounts({ accounts: [{ kind: "unknown" }, { kind: "linear", capabilities: { operations: {
      write: { writable: false, reason: "Read-only access" },
    } } }] });
    expect(accounts.map(a => a.kind)).toEqual(["linear"]);
    expect(destinationCapability("linear", accounts)).toEqual({ available: false, reasonKey: "connectors.publish.linearReadOnly" });
    expect(normalizeResources({ resources: [{}, { id: "repo" }] })).toEqual([{ id: "repo", label: "repo", kind: "repo", description: null }]);
  });

  it("removes every occurrence of a submitted value from a diagnostic shown to the user", () => {
    expect(sanitizeConnectorError(new Error("sample was refused: sample"), " sample ")).toBe("[redacted] was refused: [redacted]");
    expect(sanitizeConnectorError(null)).toBe("Something went wrong. Please try again.");
  });
});

describe("publishing and resuming work", () => {
  it("shows the document identifier as a fallback title and includes structured fields in its preview", () => {
    const docs = normalizeDocuments({ documents: [null, { envelope: { documentId: "issue", documentType: "decision",
      inputIds: ["source", null], body: { votes: { yes: 2 } } } }] });
    expect(docs).toMatchObject([{ title: "issue", inputIds: ["source"], createdAt: null }]);
    expect(renderPreview(docs[0]!, "reading_room").map(line => line.text)).toEqual(expect.arrayContaining(["# issue", '**votes**: {"yes":2}']));
  });

  it("requires a new confirmation after backing out of a preview or retrying an error", () => {
    const selected = flowReduce(INITIAL_FLOW, { type: "select", documentId: "document" });
    const preview = flowReduce(selected, { type: "destination", destination: "linear" });
    const ready = flowReduce(preview, { type: "confirm", confirmed: true });
    const sending = flowReduce(ready, { type: "publish" });
    const error = flowReduce(sending, { type: "fail", error: "Service unavailable" });
    expect(error).toMatchObject({ step: "error", error: "Service unavailable", confirmed: false });
    for (const state of [ready, error]) {
      const back = flowReduce(state, { type: "back" });
      expect(back).toMatchObject({ step: "destination", confirmed: false, error: null, documentId: "document" });
      expect(flowReduce(back, { type: "publish" })).toBe(back);
      expect(flowReduce(back, { type: "back" })).toEqual(INITIAL_FLOW);
    }
    expect(flowReduce(sending, { type: "back" })).toBe(sending);
    expect(flowReduce(sending, { type: "reset" })).toEqual(INITIAL_FLOW);
  });

  it.each([
    { type: "destination", destination: "linear" }, { type: "confirm", confirmed: true }, { type: "publish" },
    { type: "receipt", receipt: receiptFromLawh({ page: "page", url: "http://example.invalid" }, 1) },
  ] satisfies FlowAction[])("ignores a premature $type event", action => {
    expect(flowReduce(INITIAL_FLOW, action)).toBe(INITIAL_FLOW);
  });

  it.each([
    ["paused", ["merged", "pending"], true], ["interrupted", ["merged"], false], ["merged", ["pending"], false],
  ] as const)("offers resume for %s only when a leg still needs merging", (status, legs, resumable) => {
    const outcome = normalizeMerge({ status, stack: { status, legs: legs.map(merge_state => ({ merge_state })) },
      reconciled: [1, "release"] });
    expect(outcome.reconciled).toEqual(["release"]);
    expect(outcome.status).toBe(status === "interrupted" ? "unknown" : status);
    expect(stackResumable(outcome.stack!)).toBe(resumable);
  });
});
