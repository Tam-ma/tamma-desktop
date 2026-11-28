import { z } from "zod";
import {
  ModelId,
  Percent,
  ProviderDriverKind,
  ProviderInstanceId,
  Sha256Digest,
  StableId,
  UtcTimestamp,
  checkUnique,
  violation,
} from "./common.js";

/*
 * Universal usage & limits (MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER §3) and
 * user-classified Compatible Model Tiers (§4).
 */

export const UsageWindowKind = z.enum(["session", "daily", "weekly", "monthly", "custom", "other"]);

/** 3-tier provenance: Tier 1 live probe, Tier 2 passive telemetry, Tier 3 local plan cap. */
export const UsageProvenance = z.enum(["upstream_probe", "passive_telemetry", "local_plan_limit"]);

export const UsageWindow = z.strictObject({
  id: StableId,
  kind: UsageWindowKind,
  provenance: UsageProvenance,
  label: z.string().min(1).max(120).optional(),
  usedPercent: Percent,
  resetsAt: UtcTimestamp.optional(),
  windowDurationMins: z.number().int().min(1).max(527040).optional(),
  scope: z
    .strictObject({
      modelIds: z.array(ModelId).min(1).max(64).optional(),
      providerIds: z.array(StableId).min(1).max(64).optional(),
    })
    .optional(),
  stale: z.boolean().optional(),
});

export const ResetCredits = z.strictObject({
  available: z.number().int().min(0),
  nextExpiresAt: UtcTimestamp.optional(),
  nextCreditId: StableId.optional(),
  options: z
    .array(
      z.strictObject({
        id: StableId,
        label: z.string().min(1).max(120),
        description: z.string().min(1).max(1000).optional(),
        count: z.number().int().min(0),
        expiresAt: UtcTimestamp.optional(),
      }),
    )
    .max(32),
});

export const ServerProviderUsageLimits = z
  .strictObject({
    checkedAt: UtcTimestamp,
    windows: z.array(UsageWindow).max(64),
    zeroSpendCap: z.boolean().optional(),
    resetCredits: ResetCredits.optional(),
    externalUsage: z
      .strictObject({
        kind: z.enum(["spend", "tokens", "requests"]),
        used: z.number().min(0),
        limit: z.number().min(0).optional(),
        unit: z.string().min(1).max(16),
      })
      .optional(),
    credentialFingerprint: Sha256Digest.optional(),
    unavailable: z
      .strictObject({
        reason: z.enum(["unsupported", "auth_required", "probe_failed", "rate_limited", "disabled"]),
        message: z.string().min(1).max(1000).optional(),
        retryAfter: UtcTimestamp.optional(),
      })
      .optional(),
  })
  .superRefine((limits, ctx) => {
    checkUnique(ctx, limits.windows, (w) => w.id, "USAGE.DUPLICATE_WINDOW_ID", (i) => ["windows", i, "id"]);
    limits.windows.forEach((w, i) => {
      if (w.kind === "custom" && w.windowDurationMins === undefined) {
        violation(ctx, "USAGE.CUSTOM_WINDOW_DURATION_MISSING", "custom windows must declare windowDurationMins", ["windows", i, "windowDurationMins"]);
      }
      if (limits.unavailable?.reason === "unsupported" && w.provenance === "upstream_probe") {
        violation(ctx, "USAGE.PROBE_WINDOW_WHILE_UNSUPPORTED", "Tier 1 windows cannot coexist with an unsupported prober", ["windows", i, "provenance"], false);
      }
    });
    if (limits.resetCredits) {
      const total = limits.resetCredits.options.reduce((sum, o) => sum + o.count, 0);
      if (limits.resetCredits.options.length > 0 && total !== limits.resetCredits.available) {
        violation(ctx, "USAGE.RESET_CREDITS_MISMATCH", "available must equal the sum of option counts", ["resetCredits", "available"]);
      }
    }
  });
export type ServerProviderUsageLimits = z.infer<typeof ServerProviderUsageLimits>;

/** Desktop observation metadata kept outside the envelope (§3). */
export const UsageObservation = z.strictObject({
  providerInstanceId: ProviderInstanceId,
  driver: ProviderDriverKind,
  sourceId: StableId,
  credentialGeneration: z.number().int().min(0),
  lastSuccessfulCheckAt: UtcTimestamp.optional(),
  limits: ServerProviderUsageLimits,
});

/* Compatible Model Tiers ------------------------------------------------- */

export const SwitchingPolicy = z.enum(["auto_within_tier", "auto_any_in_chain", "ask_before_switch", "pin_never_switch"]);
export type SwitchingPolicy = z.infer<typeof SwitchingPolicy>;

const RoleKey = z.string().regex(/^[a-z][a-z0-9-]{0,63}$/, "role keys are kebab-case");

export const CompatibleModelTiers = z
  .strictObject({
    version: z.literal(1),
    tiers: z
      .array(
        z.strictObject({
          id: z.string().regex(/^[a-z][a-z0-9-]{0,63}$/, "tier IDs are kebab-case"),
          label: z.string().min(1).max(120),
          description: z.string().min(1).max(1000).optional(),
          models: z
            .array(z.strictObject({ modelId: ModelId, driver: ProviderDriverKind.optional() }))
            .min(1)
            .max(64),
        }),
      )
      .min(1)
      .max(64),
    routes: z
      .array(
        z.strictObject({
          taskType: RoleKey,
          tierId: StableId,
          chain: z
            .array(z.strictObject({ providerInstanceId: ProviderInstanceId, modelId: ModelId }))
            .min(1)
            .max(32),
          switching: z.strictObject({
            policy: SwitchingPolicy,
            preemptiveThresholdPercent: z.number().min(50).max(100),
            autoReturnOnRecovery: z.boolean(),
            allowDowngradeAcrossTiers: z.boolean(),
          }),
          allowRoles: z.array(RoleKey).max(32).optional(),
          denyRoles: z.array(RoleKey).max(32).optional(),
        }),
      )
      .max(128),
  })
  .superRefine((cfg, ctx) => {
    const tierIds = checkUnique(ctx, cfg.tiers, (t) => t.id, "TIERS.DUPLICATE_TIER_ID", (i) => ["tiers", i, "id"]);
    cfg.tiers.forEach((t, i) =>
      checkUnique(ctx, t.models, (m) => m.modelId, "TIERS.DUPLICATE_MODEL_IN_TIER", (j) => ["tiers", i, "models", j, "modelId"]),
    );
    checkUnique(ctx, cfg.routes, (r) => r.taskType, "TIERS.DUPLICATE_ROUTE", (i) => ["routes", i, "taskType"]);
    cfg.routes.forEach((r, i) => {
      if (!tierIds.has(r.tierId)) {
        violation(ctx, "TIERS.UNKNOWN_TIER", `route references unknown tier '${r.tierId}'`, ["routes", i, "tierId"]);
        return;
      }
      const tierModels = new Set(cfg.tiers.find((t) => t.id === r.tierId)!.models.map((m) => m.modelId));
      if (!r.switching.allowDowngradeAcrossTiers) {
        r.chain.forEach((c, j) => {
          if (!tierModels.has(c.modelId)) {
            violation(ctx, "TIERS.MODEL_OUTSIDE_TIER", `model '${c.modelId}' is not in tier '${r.tierId}'`, ["routes", i, "chain", j, "modelId"]);
          }
        });
      }
      const deny = new Set(r.denyRoles ?? []);
      (r.allowRoles ?? []).forEach((role, j) => {
        if (deny.has(role)) {
          violation(ctx, "TIERS.ROLE_ALLOWED_AND_DENIED", `role '${role}' is both allowed and denied`, ["routes", i, "allowRoles", j]);
        }
      });
    });
  });
export type CompatibleModelTiers = z.infer<typeof CompatibleModelTiers>;
