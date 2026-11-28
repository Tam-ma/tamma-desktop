import { createHash } from "node:crypto";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import {
  DOCUMENT_TYPES,
  canonicalJson,
  contentDigest,
  findCycleNodes,
  isMonotonic,
  parseEventType,
  sha256Hex,
  toJsonPointer,
  utf8Encode,
  validateDocumentBody,
  validateDocumentEnvelope,
} from "../src/index.js";
import { FIXTURES_DIR, loadFixtures, readJson } from "./helpers.js";

describe("canonical JSON and digests", () => {
  it("sorts keys by UTF-16 code unit and strips whitespace (RFC 8785 subset)", () => {
    expect(canonicalJson({ b: 1, a: [true, null, "x"], A: { d: 1.5, c: -0 } })).toBe('{"A":{"c":0,"d":1.5},"a":[true,null,"x"],"b":1}');
    expect(canonicalJson({ "é": 1, z: 2 })).toBe('{"z":2,"é":1}');
  });

  it("pure-TS SHA-256 agrees with node:crypto", () => {
    const samples = ["", "abc", "a".repeat(55), "a".repeat(56), "a".repeat(64), "تم إصلاح", "x".repeat(100_000)];
    for (const s of samples) {
      const bytes = new TextEncoder().encode(s);
      expect(sha256Hex(bytes)).toBe(createHash("sha256").update(bytes).digest("hex"));
    }
  });

  it("portable UTF-8 encoder matches TextEncoder, including astral and lone surrogates", () => {
    for (const s of ["", "abc", "é", "تم", "€", "😀 emoji", "\ud800 lone", "tail \udc00"]) {
      expect(Array.from(utf8Encode(s)), s).toEqual(Array.from(new TextEncoder().encode(s)));
    }
  });

  it("content digests are key-order independent", () => {
    expect(contentDigest({ a: 1, b: [1, 2] })).toBe(contentDigest({ b: [1, 2], a: 1 }));
    expect(contentDigest({ a: 1 })).not.toBe(contentDigest({ a: 2 }));
  });
});

describe("document validation API", () => {
  it("validates every document fixture through validateDocumentBody", () => {
    for (const d of DOCUMENT_TYPES) {
      for (const f of [...loadFixtures(d.wire, "valid"), ...loadFixtures(d.wire, "edge")]) {
        expect(validateDocumentBody(d.wire, f.input).ok, f.file).toBe(true);
      }
      for (const f of loadFixtures(d.wire, "invalid")) {
        expect(validateDocumentBody(d.wire, f.input).ok, f.file).toBe(false);
      }
    }
  });

  it("rejects unknown document types without throwing", () => {
    const r = validateDocumentBody("roadmap" as never, {});
    expect(r).toEqual({ ok: false, violations: [expect.objectContaining({ code: "DOCUMENT.UNKNOWN_TYPE", repairable: false })] });
  });

  it("applies caller reference sets only when provided", () => {
    const review = readJson<{ input: unknown }>(join(FIXTURES_DIR, "review/valid/request-changes.json")).input;
    expect(validateDocumentBody("review", review).ok).toBe(true);
    expect(validateDocumentBody("review", review, { subjects: new Set(["document:doc-plan-42@3"]) }).ok).toBe(true);
    const stale = validateDocumentBody("review", review, { subjects: new Set(["document:doc-plan-42@4"]) });
    expect(stale.ok === false && stale.violations[0]).toMatchObject({ code: "REVIEW.UNRESOLVED_SUBJECT", pointer: "/subject" });

    const spec = readJson<{ input: unknown }>(join(FIXTURES_DIR, "test-spec/valid/two-cases.json")).input;
    const r = validateDocumentBody("test-spec", spec, { tasks: new Set(["T1"]) });
    expect(r.ok === false && r.violations).toEqual([expect.objectContaining({ code: "TEST_SPEC.UNKNOWN_TASK", pointer: "/cases/1/taskId" })]);

    const criteria = readJson<{ input: unknown }>(join(FIXTURES_DIR, "acceptance-criteria/valid/two-criteria.json")).input;
    expect(validateDocumentBody("acceptance-criteria", criteria, { requirements: new Set(["REQ-auth-1"]) }).ok).toBe(false);

    const plan = readJson<{ input: unknown }>(join(FIXTURES_DIR, "test-plan/valid/criteria-and-risks.json")).input;
    expect(validateDocumentBody("test-plan", plan, { criteria: new Set(["AC-1", "AC-2"]) }).ok).toBe(true);
    expect(validateDocumentBody("test-plan", plan, { criteria: new Set(["AC-1"]) }).ok).toBe(false);
  });

  it("envelope reference violations are reported under /body", () => {
    const env = readJson<{ input: unknown }>(join(FIXTURES_DIR, "document-envelope/valid/review-revision-3.json")).input;
    const r = validateDocumentEnvelope(env, { subjects: new Set() });
    expect(r.ok === false && r.violations[0]?.pointer).toBe("/body/subject");
    expect(validateDocumentEnvelope(env).ok).toBe(true);
  });

  it("violations are sorted by pointer then code", () => {
    const r = validateDocumentBody("decomposition", {
      goal: "x",
      tasks: [
        { id: "B", title: "b", description: "b", estimateHours: 3, dependsOn: ["A", "Z"] },
        { id: "A", title: "a", description: "a", estimateHours: 3, dependsOn: ["B"] },
      ],
    });
    expect(r.ok).toBe(false);
    if (r.ok) return;
    const keys = r.violations.map((v) => `${v.pointer} ${v.code}`);
    expect(keys).toEqual([...keys].sort());
    expect(r.violations.map((v) => v.code)).toContain("DECOMPOSITION.DEPENDENCY_CYCLE");
    expect(r.violations.map((v) => v.code)).toContain("DECOMPOSITION.UNRESOLVED_DEPENDENCY");
  });

  it("detects long cycles deterministically without recursion limits", () => {
    const n = 5000;
    const nodes = Array.from({ length: n }, (_, i) => ({ id: `t${i}`, dependsOn: [`t${(i + 1) % n}`] }));
    expect(findCycleNodes(nodes)).toEqual(["t0"]);
    expect(findCycleNodes(nodes.slice(0, n - 1).concat({ id: `t${n - 1}`, dependsOn: [] }))).toEqual([]);
  });
});

describe("event envelope helpers", () => {
  it("parses the AGGREGATE.ACTION.STATUS taxonomy", () => {
    expect(parseEventType("PROVIDER.QUOTA.RECOVERED")).toEqual({ aggregate: "PROVIDER", action: "QUOTA", status: "RECOVERED" });
    expect(parseEventType("PROVIDER.QUOTA")).toBeUndefined();
  });

  it("checks monotonic seq with gaps, using 64-bit precision", () => {
    expect(isMonotonic([{ seq: "1" }, { seq: "5" }, { seq: "9223372036854775807" }])).toBe(true);
    expect(isMonotonic([{ seq: "9007199254740993" }, { seq: "9007199254740992" }])).toBe(false);
    expect(isMonotonic([{ seq: "7" }, { seq: "7" }])).toBe(false);
  });

  it("encodes JSON Pointers per RFC 6901", () => {
    expect(toJsonPointer(["a/b", "c~d", 0])).toBe("/a~1b/c~0d/0");
    expect(toJsonPointer([])).toBe("");
  });
});
