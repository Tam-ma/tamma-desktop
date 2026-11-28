import { z } from "zod";
import { StableId, checkUnique, violation } from "./common.js";
import { DocumentTypeKey } from "./documents/registry.js";

/*
 * Autonomy Dial and Action Catalog governance vocabulary (D4-5; wire values
 * aligned with Tamma Epic 43 `ActionGroup` / `ActionNamespace` / `ActionRisk`).
 */

/** Daemon-published dial constants. Clients bind to these instead of hardcoding modes. */
export const AUTONOMY_DIAL = {
  min: 70,
  max: 100,
  /** Owner decision `default-autonomy-dial` = 75 (Balanced). */
  default: 75,
  /** Internal sentinel `Max + 1`: never automated, at any dial value. Not user-enterable. */
  alwaysHuman: 101,
} as const;

/** A user-settable dial value (global or per-document). */
export const AutonomyDialValue = z.number().int().min(AUTONOMY_DIAL.min).max(AUTONOMY_DIAL.max);

/** A threshold: automated iff dial >= threshold. `101` encodes AlwaysHuman. */
export const MinAutonomy = z.number().int().min(AUTONOMY_DIAL.min).max(AUTONOMY_DIAL.alwaysHuman);

export const ACTION_NAMESPACES = ["agent-action", "document-type", "tool", "effect", "automation", "platform-task"] as const;
export const ActionNamespace = z.enum(ACTION_NAMESPACES);

/** The 16 canonical groups, partitioned by kind of consequence. Persisted vocabulary. */
export const ACTION_GROUPS = [
  "planning-and-analysis",
  "authoring",
  "review-and-acceptance",
  "docs",
  "code-read",
  "code-write",
  "command-execution",
  "ci-and-test",
  "source-control-read",
  "source-control-write",
  "issue-tracking",
  "deploy-control",
  "external-comms",
  "model-invocation",
  "secrets",
  "platform-automation",
] as const;
export const ActionGroup = z.enum(ACTION_GROUPS);
export type ActionGroup = z.infer<typeof ActionGroup>;

export const ActionRisk = z.enum(["read-only", "mutating", "command", "destructive"]);

/** Composite `<namespace>:<key>` (split on the first ':'). */
export const ActionKey = z
  .string()
  .max(160)
  .regex(
    /^(agent-action|document-type|tool|effect|automation|platform-task):[a-z0-9][a-z0-9._-]{0,127}$/,
    "must be <namespace>:<key>",
  );
export type ActionKey = z.infer<typeof ActionKey>;

/** Dynamic MCP calls collapse to this coarse key, shipped AlwaysHuman (D4-5 D8). */
export const MCP_TOOL_INVOKE_KEY = "effect:mcp.tool.invoke" as const;

export function parseActionKey(key: string): { namespace: z.infer<typeof ActionNamespace>; key: string } | undefined {
  if (!ActionKey.safeParse(key).success) return undefined;
  const sep = key.indexOf(":");
  return { namespace: key.slice(0, sep) as z.infer<typeof ActionNamespace>, key: key.slice(sep + 1) };
}

export const ActionDescriptor = z.strictObject({
  key: ActionKey,
  group: ActionGroup,
  risk: ActionRisk,
  /** False for actors that cannot wait for a person (background automation): automated or denied. */
  escalatable: z.boolean(),
  shippedMinAutonomy: MinAutonomy,
  performers: z.array(StableId).min(1).max(32),
  description: z.string().min(1).max(1000),
});

export const ActionCatalog = z
  .strictObject({
    catalogVersion: z.number().int().min(1),
    descriptors: z.array(ActionDescriptor).min(ACTION_GROUPS.length).max(4096),
  })
  .superRefine((cat, ctx) => {
    checkUnique(ctx, cat.descriptors, (d) => d.key, "CATALOG.DUPLICATE_KEY", (i) => ["descriptors", i, "key"]);
    const used = new Set(cat.descriptors.map((d) => d.group));
    for (const group of ACTION_GROUPS) {
      if (!used.has(group)) violation(ctx, "CATALOG.GROUP_EMPTY", `group '${group}' has no actions`, ["descriptors"], false);
    }
    cat.descriptors.forEach((d, i) => {
      const ns = d.key.slice(0, d.key.indexOf(":"));
      if (ns === "automation" && d.escalatable) {
        violation(ctx, "CATALOG.BACKGROUND_ACTOR_ESCALATABLE", "background automation cannot wait for a person", ["descriptors", i, "escalatable"], false);
      }
      if (!d.escalatable && d.shippedMinAutonomy === AUTONOMY_DIAL.alwaysHuman) {
        violation(ctx, "CATALOG.ALWAYS_HUMAN_NOT_ESCALATABLE", "AlwaysHuman requires an escalatable action", ["descriptors", i, "shippedMinAutonomy"], false);
      }
      if (d.key === MCP_TOOL_INVOKE_KEY && d.shippedMinAutonomy !== AUTONOMY_DIAL.alwaysHuman) {
        violation(ctx, "CATALOG.MCP_NOT_ALWAYS_HUMAN", "dynamic MCP invocation must ship AlwaysHuman", ["descriptors", i, "shippedMinAutonomy"], false);
      }
      if (ns === "document-type" && !DocumentTypeKey.safeParse(d.key.slice(ns.length + 1)).success) {
        violation(ctx, "CATALOG.UNKNOWN_DOCUMENT_TYPE", "document-type keys must name one of the 17 document types", ["descriptors", i, "key"], false);
      }
    });
  });
export type ActionCatalog = z.infer<typeof ActionCatalog>;

const Assignment = { minAutonomy: MinAutonomy.optional(), enabled: z.boolean().optional() };

/** Persisted autonomy policy snapshot (global dial, overrides, floors). */
export const AutonomyPolicy = z
  .strictObject({
    policyVersion: z.literal(1),
    policyGeneration: z.number().int().min(0),
    globalDial: AutonomyDialValue,
    documentOverrides: z
      .array(
        z.strictObject({
          documentType: DocumentTypeKey,
          autonomy: AutonomyDialValue.optional(),
          acceptor: z.enum(["orchestrator", "human", "either"]).optional(),
          routingGuidance: z.string().min(1).max(2000).optional(),
        }),
      )
      .max(17),
    groupAssignments: z.array(z.strictObject({ group: ActionGroup, ...Assignment })).max(16),
    actionAssignments: z.array(z.strictObject({ actionKey: ActionKey, ...Assignment })).max(4096),
    alwaysEscalate: z
      .array(
        z.strictObject({
          actionKey: ActionKey,
          source: z.enum(["shipped", "imported", "user"]),
          reason: z.string().min(1).max(1000),
        }),
      )
      .max(4096),
  })
  .superRefine((p, ctx) => {
    checkUnique(ctx, p.documentOverrides, (o) => o.documentType, "POLICY.DUPLICATE_DOCUMENT_OVERRIDE", (i) => ["documentOverrides", i, "documentType"]);
    checkUnique(ctx, p.groupAssignments, (g) => g.group, "POLICY.DUPLICATE_GROUP_ASSIGNMENT", (i) => ["groupAssignments", i, "group"]);
    checkUnique(ctx, p.actionAssignments, (a) => a.actionKey, "POLICY.DUPLICATE_ACTION_ASSIGNMENT", (i) => ["actionAssignments", i, "actionKey"]);
    checkUnique(ctx, p.alwaysEscalate, (a) => a.actionKey, "POLICY.DUPLICATE_FLOOR", (i) => ["alwaysEscalate", i, "actionKey"]);
    const emptyRow = (row: { minAutonomy?: number | undefined; enabled?: boolean | undefined }) =>
      row.minAutonomy === undefined && row.enabled === undefined;
    p.groupAssignments.forEach((g, i) => {
      if (emptyRow(g)) violation(ctx, "POLICY.EMPTY_ASSIGNMENT", "absence means inherit; omit the row instead", ["groupAssignments", i]);
    });
    p.actionAssignments.forEach((a, i) => {
      if (emptyRow(a)) violation(ctx, "POLICY.EMPTY_ASSIGNMENT", "absence means inherit; omit the row instead", ["actionAssignments", i]);
    });
    p.documentOverrides.forEach((o, i) => {
      if (o.autonomy === undefined && o.acceptor === undefined && o.routingGuidance === undefined) {
        violation(ctx, "POLICY.EMPTY_ASSIGNMENT", "absence means inherit; omit the row instead", ["documentOverrides", i]);
      }
    });
  });
export type AutonomyPolicy = z.infer<typeof AutonomyPolicy>;

export type ThresholdSource = "action-override" | "group-override" | "shipped" | "always-escalate-floor";

export interface ResolvedThreshold {
  actionKey: string;
  minAutonomy: number;
  source: ThresholdSource;
  enabled: boolean;
  /** True when `globalDial >= minAutonomy` and the action is enabled. */
  automated: boolean;
}

/**
 * Monotone threshold resolution (D4-5 AC4–5):
 * 1. Principal ladder, first present wins: action override → group override → shipped.
 * 2. Floors compose with `max()`: shipped AlwaysHuman descriptors and `alwaysEscalate`
 *    entries can never be lowered by any override.
 * 3. `enabled` composes conservatively (any explicit `false` disables).
 * Unknown actions fail closed (AlwaysHuman, disabled).
 */
export function resolveThreshold(
  catalog: ActionCatalog,
  policy: AutonomyPolicy,
  actionKey: string,
): ResolvedThreshold {
  const descriptor = catalog.descriptors.find((d) => d.key === actionKey);
  if (!descriptor) {
    return { actionKey, minAutonomy: AUTONOMY_DIAL.alwaysHuman, source: "always-escalate-floor", enabled: false, automated: false };
  }
  const actionRow = policy.actionAssignments.find((a) => a.actionKey === actionKey);
  const groupRow = policy.groupAssignments.find((g) => g.group === descriptor.group);

  let minAutonomy: number = descriptor.shippedMinAutonomy;
  let source: ThresholdSource = "shipped";
  if (actionRow?.minAutonomy !== undefined) {
    minAutonomy = actionRow.minAutonomy;
    source = "action-override";
  } else if (groupRow?.minAutonomy !== undefined) {
    minAutonomy = groupRow.minAutonomy;
    source = "group-override";
  }

  const floors: number[] = [];
  if (descriptor.shippedMinAutonomy === AUTONOMY_DIAL.alwaysHuman) floors.push(AUTONOMY_DIAL.alwaysHuman);
  if (policy.alwaysEscalate.some((f) => f.actionKey === actionKey)) floors.push(AUTONOMY_DIAL.alwaysHuman);
  const floor = Math.max(0, ...floors);
  if (floor > minAutonomy) {
    minAutonomy = floor;
    source = "always-escalate-floor";
  }
  // Background actors cannot escalate: an AlwaysHuman result means denied.
  if (!descriptor.escalatable && minAutonomy === AUTONOMY_DIAL.alwaysHuman) {
    return { actionKey, minAutonomy, source, enabled: false, automated: false };
  }

  const enabled = actionRow?.enabled !== false && groupRow?.enabled !== false;
  return { actionKey, minAutonomy, source, enabled, automated: enabled && policy.globalDial >= minAutonomy };
}
