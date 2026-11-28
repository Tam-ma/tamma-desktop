/**
 * Emits `schemas/*.schema.json` from the zod source of truth.
 *
 *   pnpm schemas:emit    # rewrite schema files
 *   pnpm schemas:check   # exit 1 if any file is missing, stale or orphaned (CI drift gate)
 */
import { readdirSync, readFileSync, rmSync, writeFileSync, mkdirSync, existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { CONTRACT_SCHEMAS, emitJsonSchemaFile, schemaFileName } from "../src/schemas.js";

const schemasDir = join(dirname(fileURLToPath(import.meta.url)), "..", "schemas");
const check = process.argv.includes("--check");

mkdirSync(schemasDir, { recursive: true });
const expected = new Map(CONTRACT_SCHEMAS.map((c) => [schemaFileName(c.name), emitJsonSchemaFile(c)]));
const problems: string[] = [];

for (const [file, contents] of expected) {
  const path = join(schemasDir, file);
  const current = existsSync(path) ? readFileSync(path, "utf8") : undefined;
  if (current === contents) continue;
  if (check) problems.push(`${current === undefined ? "missing" : "stale"}: schemas/${file}`);
  else writeFileSync(path, contents);
}

for (const file of readdirSync(schemasDir)) {
  if (!file.endsWith(".schema.json") || expected.has(file)) continue;
  if (check) problems.push(`orphaned: schemas/${file}`);
  else rmSync(join(schemasDir, file));
}

if (problems.length > 0) {
  console.error(`JSON Schema drift detected (run \`pnpm schemas:emit\`):\n  ${problems.join("\n  ")}`);
  process.exit(1);
}
console.log(`${check ? "verified" : "emitted"} ${expected.size} schemas`);
