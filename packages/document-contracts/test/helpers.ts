import Ajv2020Module from "ajv/dist/2020.js";
import addFormatsModule from "ajv-formats";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

export const PACKAGE_ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");
export const SCHEMAS_DIR = join(PACKAGE_ROOT, "schemas");
export const FIXTURES_DIR = join(PACKAGE_ROOT, "fixtures");

export type FixtureCategory = "valid" | "edge" | "invalid";

export interface GoldenFixture {
  file: string;
  category: FixtureCategory;
  description: string;
  input: unknown;
  /** Present on invalid fixtures. `shape` failures must also be rejected by plain JSON Schema. */
  layer?: "shape" | "semantic";
  expect?: { code: string; pointer: string };
}

export function readJson<T = unknown>(path: string): T {
  return JSON.parse(readFileSync(path, "utf8")) as T;
}

export function loadFixtures(name: string, category: FixtureCategory): GoldenFixture[] {
  const dir = join(FIXTURES_DIR, name, category);
  if (!existsSync(dir)) return [];
  return readdirSync(dir)
    .filter((f) => f.endsWith(".json"))
    .sort()
    .map((f) => ({ file: `${name}/${category}/${f}`, category, ...readJson<Omit<GoldenFixture, "file" | "category">>(join(dir, f)) }));
}

// ajv ships CommonJS with `module.exports.default = <export>`; under NodeNext the
// default import is `module.exports`, so the class/plugin lives on `.default`.
const Ajv2020 = Ajv2020Module.default;
const addFormats = addFormatsModule.default;

/** Strict Draft 2020-12 validator, standing in for any non-zod consumer (Rust, SaaS). */
export function createAjv() {
  const ajv = new Ajv2020({ strict: true, allErrors: true });
  addFormats(ajv);
  ajv.addKeyword({ keyword: "x-tamma-contract-version", schemaType: "string" });
  ajv.addKeyword({ keyword: "x-tamma-contract-kind", schemaType: "string" });
  return ajv;
}
