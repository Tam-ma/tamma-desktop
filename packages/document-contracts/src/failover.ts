import { z } from "zod";
import {
  ModelId,
  Percent,
  ProviderDriverKind,
  ProviderInstanceId,
  Seq,
  Sha256Digest,
  StableId,
  UtcTimestamp,
  isBefore,
  violation,
} from "./common.js";
import { SwitchingPolicy, UsageProvenance, UsageWindowKind } from "./usage-limits.js";

/*
 * Failover and switch-back payloads (MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER §4–5).
 */

/** Maximum inline handoff summary length (UTF-16 code units). Larger summaries use a blob ref. */
export const MAX_INLINE_HANDOFF_SUMMARY_CHARS = 32_768;

const RunInterval = z.strictObject({
  from: z.number().int().min(1),
  to: z.number().int().min(1),
});

export const HandoffStrategy = z.enum(["native_resume", "delta_summary", "full_context", "fresh_thread"]);

/**
 * Bounded, secret-free context carried across providers. `coveredRuns` is the
 * exact interval set of native run ordinals this handoff accounts for.
 */
export const ContextHandoff = z
  .strictObject({
    handoffVersion: z.literal(1),
    handoffId: StableId,
    transferId: StableId,
    reason: z.enum(["switch", "fork"]),
    trigger: z.enum(["quota_exhausted", "quota_threshold", "transient_errors", "quota_recovered", "manual", "policy"]),
    sourcePoint: z.strictObject({
      appThreadId: StableId,
      branchId: StableId,
      throughRunOrdinal: z.number().int().min(1),
      eventSeq: Seq,
      checkpointId: StableId,
    }),
    sourceThreads: z
      .array(z.strictObject({ providerThreadId: StableId, providerInstanceId: ProviderInstanceId }))
      .min(1)
      .max(32),
    target: z.strictObject({
      runId: StableId,
      providerThreadId: StableId.optional(),
      providerInstanceId: ProviderInstanceId,
      driver: ProviderDriverKind,
      modelId: ModelId,
    }),
    coveredRuns: z.array(RunInterval).max(256),
    checkpoint: z.strictObject({ checkpointId: StableId, digest: Sha256Digest }),
    strategy: HandoffStrategy,
    summary: z
      .discriminatedUnion("kind", [
        z.strictObject({ kind: z.literal("inline"), text: z.string().min(1).max(MAX_INLINE_HANDOFF_SUMMARY_CHARS) }),
        z.strictObject({ kind: z.literal("blob"), digest: Sha256Digest, bytes: z.number().int().min(1).max(16_777_216) }),
      ])
      .optional(),
    generator: z.discriminatedUnion("kind", [
      z.strictObject({ kind: z.literal("deterministic") }),
      z.strictObject({ kind: z.literal("model"), providerInstanceId: ProviderInstanceId, modelId: ModelId }),
    ]),
    status: z.enum(["pending", "ready", "failed", "superseded"]),
    version: z.number().int().min(1),
    createdAt: UtcTimestamp,
    updatedAt: UtcTimestamp,
  })
  .superRefine((h, ctx) => {
    h.coveredRuns.forEach((r, i) => {
      if (r.from > r.to) {
        violation(ctx, "HANDOFF.INTERVAL_INVERTED", "interval 'from' must not exceed 'to'", ["coveredRuns", i]);
      }
      const prev = h.coveredRuns[i - 1];
      if (prev && r.from <= prev.to) {
        violation(ctx, "HANDOFF.INTERVALS_OVERLAP", "intervals must be sorted and non-overlapping", ["coveredRuns", i]);
      }
      if (r.to > h.sourcePoint.throughRunOrdinal) {
        violation(ctx, "HANDOFF.COVERAGE_BEYOND_SOURCE", "coverage cannot extend past the sealed source point", ["coveredRuns", i, "to"]);
      }
    });
    const needsSummary = h.strategy === "delta_summary" || h.strategy === "full_context";
    if (needsSummary && h.summary === undefined && h.status === "ready") {
      violation(ctx, "HANDOFF.SUMMARY_MISSING", `${h.strategy} handoffs need a summary once ready`, ["summary"]);
    }
    if (h.strategy === "native_resume" && h.summary !== undefined) {
      violation(ctx, "HANDOFF.SUMMARY_UNEXPECTED", "native_resume with complete coverage carries no summary", ["summary"]);
    }
    if (h.strategy === "native_resume" && h.target.providerThreadId === undefined) {
      violation(ctx, "HANDOFF.NATIVE_THREAD_MISSING", "native_resume must name the target provider thread", ["target", "providerThreadId"]);
    }
    if (h.checkpoint.checkpointId !== h.sourcePoint.checkpointId) {
      violation(ctx, "HANDOFF.CHECKPOINT_MISMATCH", "checkpoint must be the sealed source checkpoint", ["checkpoint", "checkpointId"], false);
    }
    if (isBefore(h.updatedAt, h.createdAt)) {
      violation(ctx, "HANDOFF.TIMESTAMPS_INVERTED", "updatedAt precedes createdAt", ["updatedAt"]);
    }
  });
export type ContextHandoff = z.infer<typeof ContextHandoff>;

/**
 * Payload of `PROVIDER.QUOTA.RECOVERED`. A past `resetsAt` alone never proves
 * recovery, so `verification` names the observation that did.
 */
export const ProviderQuotaRecovered = z
  .strictObject({
    payloadVersion: z.literal(1),
    providerInstanceId: ProviderInstanceId,
    driver: ProviderDriverKind,
    windowId: StableId,
    windowKind: UsageWindowKind,
    modelScope: z.array(ModelId).min(1).max(64).optional(),
    provenance: UsageProvenance,
    verification: z.enum(["post_reset_probe", "observed_success", "plan_window_rollover"]),
    credentialGeneration: z.number().int().min(0),
    observedUsedPercent: Percent,
    previousExhaustedAt: UtcTimestamp.optional(),
    recoveredAt: UtcTimestamp,
    nextResetsAt: UtcTimestamp.optional(),
    switchBack: z.strictObject({
      eligible: z.boolean(),
      policy: SwitchingPolicy,
      autoReturnOnRecovery: z.boolean(),
      compatibleTierId: StableId.optional(),
      preservedProviderThreadId: StableId.optional(),
      boundary: z.literal("next_safe_turn"),
    }),
  })
  .superRefine((p, ctx) => {
    if (p.previousExhaustedAt !== undefined && isBefore(p.recoveredAt, p.previousExhaustedAt)) {
      violation(ctx, "QUOTA_RECOVERED.TIMESTAMPS_INVERTED", "recoveredAt precedes previousExhaustedAt", ["recoveredAt"]);
    }
    if (p.observedUsedPercent >= 100) {
      violation(ctx, "QUOTA_RECOVERED.STILL_EXHAUSTED", "a recovered window cannot be fully used", ["observedUsedPercent"], false);
    }
    if (p.verification === "plan_window_rollover" && p.provenance !== "local_plan_limit") {
      violation(ctx, "QUOTA_RECOVERED.VERIFICATION_PROVENANCE_MISMATCH", "plan_window_rollover only verifies local plan limits", ["verification"]);
    }
    if (p.verification === "post_reset_probe" && p.provenance !== "upstream_probe") {
      violation(ctx, "QUOTA_RECOVERED.VERIFICATION_PROVENANCE_MISMATCH", "post_reset_probe requires an upstream probe", ["verification"]);
    }
    if (p.switchBack.eligible && (!p.switchBack.autoReturnOnRecovery || p.switchBack.policy === "pin_never_switch")) {
      violation(ctx, "QUOTA_RECOVERED.SWITCH_BACK_NOT_PERMITTED", "switch-back is only eligible with autoReturnOnRecovery and a switching policy", ["switchBack", "eligible"]);
    }
  });
export type ProviderQuotaRecovered = z.infer<typeof ProviderQuotaRecovered>;

export const PROVIDER_QUOTA_RECOVERED_EVENT_TYPE = "PROVIDER.QUOTA.RECOVERED" as const;
