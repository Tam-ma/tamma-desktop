import { z } from "zod";
import { DocumentEnvelope, DOCUMENT_TYPES } from "./documents/registry.js";
import { EventEnvelope } from "./event-envelope.js";
import { ContextHandoff, ProviderQuotaRecovered } from "./failover.js";
import { ActionCatalog, AutonomyPolicy } from "./governance.js";
import { ClientHello, ServerHello } from "./ipc.js";
import { CompatibleModelTiers, ServerProviderUsageLimits } from "./usage-limits.js";
import { CONTRACTS_VERSION_STRING, JSON_SCHEMA_DIALECT, SCHEMA_ID_PREFIX } from "./version.js";

export type ContractKind = "document" | "envelope" | "failover" | "usage" | "governance" | "ipc";

export interface ContractSchema {
  /** Stable kebab-case name; also the fixture directory and schema file stem. */
  name: string;
  title: string;
  kind: ContractKind;
  description: string;
  schema: z.ZodType;
}

/**
 * Every contract emitted to `schemas/<name>.schema.json`, in a fixed order.
 * Adding an entry is a MINOR change; removing or renaming one is MAJOR.
 */
export const CONTRACT_SCHEMAS: readonly ContractSchema[] = [
  ...DOCUMENT_TYPES.map(
    (d): ContractSchema => ({
      name: d.wire,
      title: d.name,
      kind: "document",
      description: `Body of the ${d.name} Typed Work Document (document type '${d.wire}').`,
      schema: d.body,
    }),
  ),
  {
    name: "document-envelope",
    title: "DocumentEnvelope",
    kind: "envelope",
    description: "Provenance and lineage envelope around one immutable Typed Work Document revision.",
    schema: DocumentEnvelope,
  },
  {
    name: "event-envelope",
    title: "EventEnvelope",
    kind: "envelope",
    description: "Canonical DCB event envelope: AGGREGATE.ACTION.STATUS type, monotonic seq, indexed tags, payload schema version.",
    schema: EventEnvelope,
  },
  {
    name: "context-handoff",
    title: "ContextHandoff",
    kind: "failover",
    description: "Bounded, secret-free cross-provider context transfer for quota failover, manual switch and fork.",
    schema: ContextHandoff,
  },
  {
    name: "provider-quota-recovered",
    title: "ProviderQuotaRecovered",
    kind: "failover",
    description: "Payload of PROVIDER.QUOTA.RECOVERED, driving automatic switch-back at the next safe turn boundary.",
    schema: ProviderQuotaRecovered,
  },
  {
    name: "server-provider-usage-limits",
    title: "ServerProviderUsageLimits",
    kind: "usage",
    description: "Universal 3-tier usage and limits envelope (upstream probe, passive telemetry, local plan limit).",
    schema: ServerProviderUsageLimits,
  },
  {
    name: "compatible-model-tiers",
    title: "CompatibleModelTiers",
    kind: "usage",
    description: "User-classified Compatible Model Tiers and per-task routing/switching policy.",
    schema: CompatibleModelTiers,
  },
  {
    name: "action-catalog",
    title: "ActionCatalog",
    kind: "governance",
    description: "Action Catalog descriptors: composite keys, 16 canonical groups, risk, shipped MinAutonomy.",
    schema: ActionCatalog,
  },
  {
    name: "autonomy-policy",
    title: "AutonomyPolicy",
    kind: "governance",
    description: "Autonomy Dial (70-100) policy snapshot with per-document, group and action overrides and always-escalate floors.",
    schema: AutonomyPolicy,
  },
  {
    name: "ipc-client-hello",
    title: "ClientHello",
    kind: "ipc",
    description: "daemon.hello request: protocol/contract versions, encodings and capabilities.",
    schema: ClientHello,
  },
  {
    name: "ipc-server-hello",
    title: "ServerHello",
    kind: "ipc",
    description: "daemon.hello response: negotiated versions and capabilities, or a fail-closed rejection.",
    schema: ServerHello,
  },
];

export function getContractSchema(name: string): ContractSchema | undefined {
  return CONTRACT_SCHEMAS.find((c) => c.name === name);
}

export function schemaId(name: string): string {
  return `${SCHEMA_ID_PREFIX}${name}`;
}

type Json = null | boolean | number | string | Json[] | { [key: string]: Json };

/** Recursively sorts object keys so emitted files are byte-stable. Arrays keep order. */
function sortKeys(value: Json): Json {
  if (Array.isArray(value)) return value.map(sortKeys);
  if (value !== null && typeof value === "object") {
    return Object.fromEntries(
      Object.keys(value)
        .sort()
        .map((k) => [k, sortKeys(value[k]!)]),
    );
  }
  return value;
}

/** Builds the Draft 2020-12 JSON Schema object for one contract. */
export function toJsonSchema(contract: ContractSchema): Record<string, Json> {
  const generated = z.toJSONSchema(contract.schema, {
    target: "draft-2020-12",
    unrepresentable: "throw",
    io: "input",
    reused: "inline",
    cycles: "throw",
  }) as Record<string, Json>;
  const { $schema: _ignored, ...body } = generated;
  return sortKeys({
    $schema: JSON_SCHEMA_DIALECT,
    $id: schemaId(contract.name),
    title: contract.title,
    description: contract.description,
    "x-tamma-contract-version": CONTRACTS_VERSION_STRING,
    "x-tamma-contract-kind": contract.kind,
    ...body,
  }) as Record<string, Json>;
}

/** Deterministic file contents: canonical key order, 2-space indent, trailing newline. */
export function emitJsonSchemaFile(contract: ContractSchema): string {
  return `${JSON.stringify(toJsonSchema(contract), null, 2)}\n`;
}

export function schemaFileName(name: string): string {
  return `${name}.schema.json`;
}
