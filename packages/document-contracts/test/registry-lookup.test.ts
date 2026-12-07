import { expect, it } from "vitest";
import { NonEmptyText } from "../src/common.js";
import { CONTRACT_SCHEMAS, getContractSchema, emitJsonSchemaFile, schemaId } from "../src/schemas.js";

it.each(CONTRACT_SCHEMAS.map(({ name }) => name))("looks up %s for emission under its own schema ID", (name) => {
  const contract = getContractSchema(name);
  expect(contract?.name).toBe(name);
  expect(JSON.parse(emitJsonSchemaFile(contract!)).$id).toBe(schemaId(name));
});

it("leaves an unregistered schema unresolved", () => {
  expect(getContractSchema("unregistered")).toBeUndefined();
});

it("validates both inclusive text length boundaries", () => {
  const schema = NonEmptyText(2);
  for (const [text, expected] of [["", false], ["a", true], ["ab", true], ["abc", false]] as const) {
    expect(schema.safeParse(text).success).toBe(expected);
  }
});
