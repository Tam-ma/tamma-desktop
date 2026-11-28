import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import {
  CONTRACT_SCHEMAS,
  CONTRACTS_VERSION,
  CONTRACTS_VERSION_STRING,
  DOCUMENT_TYPES,
  JSON_SCHEMA_DIALECT,
  emitJsonSchemaFile,
  schemaFileName,
  schemaId,
  toJsonSchema,
} from "../src/index.js";
import pkg from "../package.json" with { type: "json" };
import { SCHEMAS_DIR, createAjv } from "./helpers.js";

const EXPECTED_DOCUMENT_TYPES = [
  ["findings", "Findings"],
  ["ambiguity-assessment", "AmbiguityAssessment"],
  ["clarification", "Clarification"],
  ["decomposition", "Decomposition"],
  ["plan", "Plan"],
  ["design", "Design"],
  ["review", "Review"],
  ["triage-decision", "TriageDecision"],
  ["diagnosis", "Diagnosis"],
  ["test-spec", "TestSpec"],
  ["acceptance-criteria", "AcceptanceCriteria"],
  ["backlog-ordering", "BacklogOrdering"],
  ["sprint-plan", "SprintPlan"],
  ["test-plan", "TestPlan"],
  ["threat-model", "ThreatModel"],
  ["ux-spec", "UxSpec"],
  ["prose", "Prose"],
];

describe("contract registry", () => {
  it("pins exactly the 17 Typed Work Documents with stable wire keys and order", () => {
    expect(DOCUMENT_TYPES.map((d) => [d.wire, d.name])).toEqual(EXPECTED_DOCUMENT_TYPES);
  });

  it("package.json version matches CONTRACTS_VERSION", () => {
    expect(pkg.version).toBe(CONTRACTS_VERSION_STRING);
    expect(pkg.name).toBe("@tamma/document-contracts");
  });

  it("has unique contract names", () => {
    const names = CONTRACT_SCHEMAS.map((c) => c.name);
    expect(new Set(names).size).toBe(names.length);
  });

  it("covers every required non-document contract", () => {
    const names = CONTRACT_SCHEMAS.filter((c) => c.kind !== "document").map((c) => c.name);
    expect(names).toEqual([
      "document-envelope",
      "event-envelope",
      "context-handoff",
      "provider-quota-recovered",
      "server-provider-usage-limits",
      "compatible-model-tiers",
      "action-catalog",
      "autonomy-policy",
      "ipc-client-hello",
      "ipc-server-hello",
    ]);
  });
});

describe("JSON Schema emission", () => {
  it.each(CONTRACT_SCHEMAS.map((c) => [c.name, c] as const))("%s: committed file matches source (drift gate)", (name, contract) => {
    const committed = readFileSync(join(SCHEMAS_DIR, schemaFileName(name)), "utf8");
    expect(committed).toBe(emitJsonSchemaFile(contract));
  });

  it("has no orphaned schema files", () => {
    const expected = new Set(CONTRACT_SCHEMAS.map((c) => schemaFileName(c.name)));
    const files = readdirSync(SCHEMAS_DIR).filter((f) => f.endsWith(".schema.json"));
    expect(files.filter((f) => !expected.has(f))).toEqual([]);
    expect(files).toHaveLength(expected.size);
  });

  it("is deterministic across repeated emissions", () => {
    for (const contract of CONTRACT_SCHEMAS) {
      expect(emitJsonSchemaFile(contract)).toBe(emitJsonSchemaFile(contract));
    }
  });

  it("emits canonical (recursively sorted) key order", () => {
    const assertSorted = (value: unknown, path: string): void => {
      if (Array.isArray(value)) return value.forEach((v, i) => assertSorted(v, `${path}/${i}`));
      if (value && typeof value === "object") {
        const keys = Object.keys(value);
        expect(keys, path).toEqual([...keys].sort());
        for (const k of keys) assertSorted((value as Record<string, unknown>)[k], `${path}/${k}`);
      }
    };
    for (const contract of CONTRACT_SCHEMAS) assertSorted(toJsonSchema(contract), contract.name);
  });

  it.each(CONTRACT_SCHEMAS.map((c) => [c.name, c] as const))("%s: Draft 2020-12 header, versioned $id, closed root", (name, contract) => {
    const schema = toJsonSchema(contract);
    expect(schema["$schema"]).toBe(JSON_SCHEMA_DIALECT);
    expect(schema["$id"]).toBe(schemaId(name));
    expect(schema["$id"]).toContain(`:v${CONTRACTS_VERSION.major}:`);
    expect(schema["x-tamma-contract-version"]).toBe(CONTRACTS_VERSION_STRING);
    if (schema["type"] === "object") expect(schema["additionalProperties"]).toBe(false);
  });

  it("every emitted schema compiles under strict Ajv (Draft 2020-12)", () => {
    const ajv = createAjv();
    for (const contract of CONTRACT_SCHEMAS) {
      expect(() => ajv.compile(toJsonSchema(contract)), contract.name).not.toThrow();
    }
  });

  it("uses only regex constructs portable to Rust `regex` (no look-around or back-references)", () => {
    const patterns: string[] = [];
    const collect = (v: unknown): void => {
      if (Array.isArray(v)) return v.forEach(collect);
      if (v && typeof v === "object") {
        for (const [k, x] of Object.entries(v)) {
          if (k === "pattern" && typeof x === "string") patterns.push(x);
          else collect(x);
        }
      }
    };
    CONTRACT_SCHEMAS.forEach((c) => collect(toJsonSchema(c)));
    expect(patterns.length).toBeGreaterThan(0);
    for (const p of patterns) expect(p, p).not.toMatch(/\(\?[=!<]|\\[1-9]/);
  });
});
