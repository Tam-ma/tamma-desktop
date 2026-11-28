import { describe, expect, it } from "vitest";
import { CONTRACT_SCHEMAS, toJsonSchema, validateWith } from "../src/index.js";
import { createAjv, loadFixtures, type GoldenFixture } from "./helpers.js";

/*
 * Golden corpus: every contract has valid, edge and invalid fixtures. Each
 * fixture is checked by both the zod source of truth and an independent strict
 * JSON Schema validator (Ajv), standing in for Rust/SaaS consumers:
 *
 * - valid/edge: accepted by both, and round-trip unchanged (no stripping/coercion).
 * - invalid/shape: rejected by both, with the expected stable code + pointer.
 * - invalid/semantic: JSON Schema accepts the shape; the deterministic validator
 *   rejects it with the expected stable code + pointer.
 */

const ajv = createAjv();

describe.each(CONTRACT_SCHEMAS.map((c) => [c.name, c] as const))("%s", (name, contract) => {
  const validateJsonSchema = ajv.compile(toJsonSchema(contract));
  const valid = [...loadFixtures(name, "valid"), ...loadFixtures(name, "edge")];
  const invalid = loadFixtures(name, "invalid");

  it("has valid, edge and invalid fixtures", () => {
    expect(loadFixtures(name, "valid").length).toBeGreaterThan(0);
    expect(loadFixtures(name, "edge").length).toBeGreaterThan(0);
    expect(invalid.length).toBeGreaterThan(0);
    expect(invalid.some((f) => f.layer === "shape")).toBe(true);
  });

  it.each(valid.map((f) => [f.file, f] as const))("accepts %s", (_file, fixture: GoldenFixture) => {
    const result = validateWith(contract.schema, fixture.input);
    expect(result.ok ? [] : result.violations).toEqual([]);
    expect(validateJsonSchema(fixture.input), JSON.stringify(validateJsonSchema.errors)).toBe(true);
    if (result.ok) {
      // Semantic round-trip parity: parsing neither strips, adds nor coerces fields.
      expect(result.value).toEqual(fixture.input);
      expect(JSON.parse(JSON.stringify(result.value))).toEqual(fixture.input);
    }
  });

  it.each(invalid.map((f) => [f.file, f] as const))("rejects %s", (_file, fixture: GoldenFixture) => {
    expect(fixture.expect, "invalid fixtures declare an expectation").toBeDefined();
    expect(["shape", "semantic"]).toContain(fixture.layer);

    const result = validateWith(contract.schema, fixture.input);
    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.violations.map((v) => ({ code: v.code, pointer: v.pointer }))).toContainEqual(fixture.expect);

    const jsonSchemaAccepts = validateJsonSchema(fixture.input);
    if (fixture.layer === "shape") {
      expect(jsonSchemaAccepts, "shape violations must be enforceable from JSON Schema alone").toBe(false);
    } else {
      expect(jsonSchemaAccepts, `semantic fixture should be shape-valid: ${JSON.stringify(validateJsonSchema.errors)}`).toBe(true);
    }
  });

  it("orders violations deterministically", () => {
    for (const fixture of invalid) {
      const a = validateWith(contract.schema, fixture.input);
      const b = validateWith(contract.schema, structuredClone(fixture.input));
      expect(a).toEqual(b);
    }
  });
});
