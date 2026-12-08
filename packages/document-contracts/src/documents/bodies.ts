import { z } from "zod";
import {
  EvidenceRef,
  NonEmptyText,
  RelativePath,
  StableId,
  UnitScore,
  checkContiguousRanks,
  checkRefs,
  checkTaskGraph,
  checkUnique,
  violation,
} from "../common.js";

/*
 * Bodies of the 17 Typed Work Documents (EVENT-SOURCING-AND-WORKFLOWS §3).
 *
 * Each schema has two layers:
 * - Shape (types, enums, bounds, required fields): emitted to JSON Schema and
 *   enforced identically by Rust, TypeScript and SaaS consumers.
 * - Deterministic semantic checks (uniqueness, reference resolution, graph
 *   acyclicity, rank order, cross-field invariants): `superRefine` blocks with
 *   stable violation codes. They are not representable in JSON Schema and are
 *   re-implemented by the Rust registry against the same golden fixtures.
 *
 * Checks that need caller-provided reference sets (known subjects, tasks,
 * requirements, criteria) live in `external-refs.ts`.
 */

const Title = NonEmptyText(200);
const Text = NonEmptyText(8000);
const ShortText = NonEmptyText(2000);
const IdList = z.array(StableId).max(256);

/* 1. Findings ------------------------------------------------------------- */

export const FindingsBody = z
  .strictObject({
    summary: Text,
    evidence: z
      .array(z.strictObject({ id: StableId, source: EvidenceRef }))
      .max(512),
    findings: z
      .array(
        z.strictObject({
          id: StableId,
          rank: z.number().int().min(1),
          title: Title,
          detail: Text,
          score: UnitScore,
          evidenceIds: IdList.min(1),
        }),
      )
      .max(256),
  })
  .superRefine((doc, ctx) => {
    const evidenceIds = checkUnique(ctx, doc.evidence, (e) => e.id, "FINDINGS.DUPLICATE_EVIDENCE_ID", (i) => ["evidence", i, "id"]);
    checkUnique(ctx, doc.findings, (f) => f.id, "FINDINGS.DUPLICATE_FINDING_ID", (i) => ["findings", i, "id"]);
    checkContiguousRanks(ctx, doc.findings, "FINDINGS.RANK_NOT_CONTIGUOUS", "findings");
    doc.findings.forEach((f, i) => {
      checkRefs(ctx, f.evidenceIds, evidenceIds, "FINDINGS.UNRESOLVED_EVIDENCE", (j) => ["findings", i, "evidenceIds", j]);
      const prev = doc.findings[i - 1];
      if (prev && f.score > prev.score) {
        violation(ctx, "FINDINGS.RANKING_UNSTABLE", "scores must be non-increasing by rank", ["findings", i, "score"]);
      }
    });
  });

/* 2. AmbiguityAssessment ---------------------------------------------------- */

export const AmbiguityAssessmentBody = z
  .strictObject({
    score: UnitScore,
    threshold: UnitScore,
    ambiguities: z
      .array(
        z.strictObject({
          id: StableId,
          kind: z.enum(["scope", "requirement", "acceptance", "technical", "dependency", "terminology"]),
          description: ShortText,
          impact: z.enum(["low", "medium", "high"]),
        }),
      )
      .max(128),
    recommendation: z.enum(["proceed", "clarify", "escalate"]),
  })
  .superRefine((doc, ctx) => {
    checkUnique(ctx, doc.ambiguities, (a) => a.id, "AMBIGUITY.DUPLICATE_ID", (i) => ["ambiguities", i, "id"]);
    if (doc.recommendation === "proceed" && doc.score > doc.threshold) {
      violation(ctx, "AMBIGUITY.PROCEED_ABOVE_THRESHOLD", "cannot recommend proceed when score exceeds threshold", ["recommendation"]);
    }
  });

/* 3. Clarification --------------------------------------------------------- */

export const ClarificationBody = z
  .strictObject({
    questions: z
      .array(
        z.strictObject({
          id: StableId,
          type: z.enum(["open", "choice", "confirm"]),
          prompt: ShortText,
          options: z.array(NonEmptyText(500)).max(16).optional(),
        }),
      )
      .min(1)
      .max(64),
    resolution: z
      .strictObject({
        answers: z
          .array(z.strictObject({ questionId: StableId, answer: ShortText }))
          .min(1)
          .max(64),
        clarifiedRequirement: Text,
      })
      .optional(),
  })
  .superRefine((doc, ctx) => {
    const ids = checkUnique(ctx, doc.questions, (q) => q.id, "CLARIFICATION.DUPLICATE_QUESTION_ID", (i) => ["questions", i, "id"]);
    doc.questions.forEach((q, i) => {
      if (q.type === "choice" && (q.options?.length ?? 0) < 2) {
        violation(ctx, "CLARIFICATION.CHOICE_NEEDS_OPTIONS", "choice questions need at least two options", ["questions", i, "options"]);
      }
      if (q.type !== "choice" && q.options !== undefined) {
        violation(ctx, "CLARIFICATION.OPTIONS_NOT_ALLOWED", `${q.type} questions must not declare options`, ["questions", i, "options"]);
      }
    });
    if (doc.resolution) {
      const answered = doc.resolution.answers.map((a) => a.questionId);
      checkRefs(ctx, answered, ids, "CLARIFICATION.UNRESOLVED_QUESTION", (j) => ["resolution", "answers", j, "questionId"]);
      checkUnique(ctx, doc.resolution.answers, (a) => a.questionId, "CLARIFICATION.DUPLICATE_ANSWER", (j) => ["resolution", "answers", j, "questionId"]);
    }
  });

/* 4. Decomposition --------------------------------------------------------- */

export const DecompositionBody = z
  .strictObject({
    goal: ShortText,
    tasks: z
      .array(
        z.strictObject({
          id: StableId,
          title: Title,
          description: Text,
          estimateHours: z.number().min(2).max(8),
          dependsOn: IdList,
        }),
      )
      .min(1)
      .max(128),
  })
  .superRefine((doc, ctx) => checkTaskGraph(ctx, doc.tasks, "DECOMPOSITION", "tasks"));

/* 5. Plan ------------------------------------------------------------------ */

export const PlanBody = z
  .strictObject({
    addressedComments: z.array(z.strictObject({ issueId: StableId, response: ShortText })).max(256).optional(),
    /** The test that covers each acceptance criterion of the approved requirements, named with
     *  the criterion's id (AC-1 → `ac1_…`). Desktop checks every criterion has one. */
    acceptanceTests: z
      .array(
        z.strictObject({
          /** The criterion holds before the change too (files left unchanged, a lint that
           *  passes): its test is a guard. Red does not make it fail, and it must pass at green. */
          constraint: z.literal(true).optional(),
          criterion: StableId,
          test: Title,
        }),
      )
      .max(256)
      .optional(),
    summary: Text,
    tasks: z
      .array(
        z.strictObject({
          id: StableId,
          title: Title,
          files: z.array(RelativePath).min(1).max(64),
          testIntent: ShortText,
          dependsOn: IdList,
        }),
      )
      .min(1)
      .max(128),
  })
  .superRefine((doc, ctx) => checkTaskGraph(ctx, doc.tasks, "PLAN", "tasks"));

/* 6. Design ---------------------------------------------------------------- */

export const DesignBody = z
  .strictObject({
    context: Text,
    alternatives: z
      .array(
        z.strictObject({
          id: StableId,
          title: Title,
          description: Text,
          tradeoffs: z.strictObject({
            pros: z.array(NonEmptyText(1000)).max(32),
            cons: z.array(NonEmptyText(1000)).max(32),
          }),
        }),
      )
      .min(1)
      .max(16),
    recommendation: z.strictObject({ alternativeId: StableId, rationale: Text }),
  })
  .superRefine((doc, ctx) => {
    const ids = checkUnique(ctx, doc.alternatives, (a) => a.id, "DESIGN.DUPLICATE_ALTERNATIVE_ID", (i) => ["alternatives", i, "id"]);
    doc.alternatives.forEach((a, i) => {
      if (a.tradeoffs.pros.length + a.tradeoffs.cons.length === 0) {
        violation(ctx, "DESIGN.TRADEOFFS_MISSING", "alternative must explain at least one tradeoff", ["alternatives", i, "tradeoffs"]);
      }
    });
    if (!ids.has(doc.recommendation.alternativeId)) {
      violation(ctx, "DESIGN.RECOMMENDATION_UNRESOLVED", "recommendation must name a listed alternative", ["recommendation", "alternativeId"]);
    }
  });

/* 7. Review ---------------------------------------------------------------- */

export const ReviewSubject = z.strictObject({
  kind: z.enum(["document", "checkpoint", "diff"]),
  id: StableId,
  revision: StableId,
});

export const ReviewBody = z
  .strictObject({
    subject: ReviewSubject,
    verdict: z.enum(["approve", "request_changes", "reject"]),
    summary: Text,
    issues: z
      .array(
        z.strictObject({
          id: StableId,
          severity: z.enum(["blocking", "major", "minor", "nit"]),
          category: z.enum([
            "correctness",
            "security",
            "safety",
            "performance",
            "maintainability",
            "style",
            "test",
            "documentation",
            "other",
          ]),
          description: Text,
          proposedAction: ShortText,
          location: EvidenceRef.optional(),
        }),
      )
      .max(256),
    acceptedVisualFindings: z
      .array(
        z.strictObject({
          findingId: StableId,
          reason: ShortText,
        }),
      )
      .max(64)
      .optional(),
  })
  .superRefine((doc, ctx) => {
    checkUnique(ctx, doc.issues, (x) => x.id, "REVIEW.DUPLICATE_ISSUE_ID", (i) => ["issues", i, "id"]);
    if (doc.verdict === "approve") {
      doc.issues.forEach((x, i) => {
        if (x.severity === "blocking") {
          violation(ctx, "REVIEW.BLOCKING_ISSUE_APPROVED", "blocking issues forbid approval", ["issues", i, "severity"], false);
        }
      });
    }
  });

/* 8. TriageDecision --------------------------------------------------------- */

export const TriageDecisionBody = z
  .strictObject({
    classification: z.strictObject({
      type: z.enum(["bug", "feature", "chore", "docs", "security", "question"]),
      priority: z.enum(["urgent", "high", "medium", "low", "none"]),
      complexity: z.enum(["trivial", "small", "medium", "large", "epic"]),
    }),
    disposition: z.enum(["accept", "defer", "reject", "duplicate", "needs_info"]),
    reasoning: Text,
    duplicateOf: StableId.optional(),
  })
  .superRefine((doc, ctx) => {
    if (doc.disposition === "duplicate" && doc.duplicateOf === undefined) {
      violation(ctx, "TRIAGE.DUPLICATE_REFERENCE_MISSING", "duplicate disposition requires duplicateOf", ["duplicateOf"]);
    }
    if (doc.disposition !== "duplicate" && doc.duplicateOf !== undefined) {
      violation(ctx, "TRIAGE.DUPLICATE_REFERENCE_UNEXPECTED", "duplicateOf is only valid for duplicate disposition", ["duplicateOf"]);
    }
  });

/* 9. Diagnosis ------------------------------------------------------------- */

export const DiagnosisBody = z
  .strictObject({
    symptom: Text,
    hypotheses: z
      .array(
        z.strictObject({
          id: StableId,
          rank: z.number().int().min(1),
          statement: Text,
          confidence: UnitScore,
          evidence: z.array(EvidenceRef).min(1).max(64),
          affectedFiles: z.array(RelativePath).max(64),
        }),
      )
      .min(1)
      .max(32),
  })
  .superRefine((doc, ctx) => {
    checkUnique(ctx, doc.hypotheses, (h) => h.id, "DIAGNOSIS.DUPLICATE_HYPOTHESIS_ID", (i) => ["hypotheses", i, "id"]);
    checkContiguousRanks(ctx, doc.hypotheses, "DIAGNOSIS.RANK_NOT_CONTIGUOUS", "hypotheses");
    doc.hypotheses.forEach((h, i) => {
      const prev = doc.hypotheses[i - 1];
      if (prev && h.confidence > prev.confidence) {
        violation(ctx, "DIAGNOSIS.RANKING_UNSTABLE", "confidence must be non-increasing by rank", ["hypotheses", i, "confidence"]);
      }
    });
  });

/* 10. TestSpec ------------------------------------------------------------- */

export const TestSpecBody = z
  .strictObject({
    cases: z
      .array(
        z.strictObject({
          id: StableId,
          taskId: StableId,
          behavior: ShortText,
          given: ShortText.optional(),
          when: ShortText.optional(),
          expected: ShortText,
        }),
      )
      .min(1)
      .max(512),
  })
  .superRefine((doc, ctx) => {
    checkUnique(ctx, doc.cases, (c) => c.id, "TEST_SPEC.DUPLICATE_CASE_ID", (i) => ["cases", i, "id"]);
  });

/* 11. AcceptanceCriteria ---------------------------------------------------- */

export const AcceptanceCriteriaBody = z
  .strictObject({
    criteria: z
      .array(
        z.strictObject({
          id: z.string().regex(/^AC-[1-9][0-9]{0,3}$/, "criterion IDs use the stable AC-<n> form"),
          requirementRef: StableId,
          statement: ShortText,
          observableOutcome: ShortText,
        }),
      )
      .min(1)
      .max(256),
  })
  .superRefine((doc, ctx) => {
    checkUnique(ctx, doc.criteria, (c) => c.id, "ACCEPTANCE.DUPLICATE_CRITERION_ID", (i) => ["criteria", i, "id"]);
  });

/* 12. BacklogOrdering ------------------------------------------------------- */

export const BacklogOrderingBody = z
  .strictObject({
    rationale: Text,
    items: z
      .array(
        z.strictObject({
          id: StableId,
          position: z.number().int().min(1),
          prerequisites: IdList,
          note: ShortText.optional(),
        }),
      )
      .min(1)
      .max(1024),
  })
  .superRefine((doc, ctx) => {
    const ids = checkUnique(ctx, doc.items, (x) => x.id, "BACKLOG.DUPLICATE_ITEM_ID", (i) => ["items", i, "id"]);
    const positionOf = new Map(doc.items.map((x, i) => [x.id, i] as const));
    doc.items.forEach((item, i) => {
      if (item.position !== i + 1) {
        violation(ctx, "BACKLOG.POSITION_NOT_CONTIGUOUS", `expected position ${i + 1}, found ${item.position}`, ["items", i, "position"]);
      }
      checkRefs(ctx, item.prerequisites, ids, "BACKLOG.UNRESOLVED_PREREQUISITE", (j) => ["items", i, "prerequisites", j]);
      item.prerequisites.forEach((p, j) => {
        const at = positionOf.get(p);
        if (at !== undefined && at >= i) {
          violation(ctx, "BACKLOG.PREREQUISITE_AFTER_DEPENDENT", `prerequisite '${p}' must precede '${item.id}'`, ["items", i, "prerequisites", j]);
        }
      });
    });
  });

/* 13. SprintPlan ----------------------------------------------------------- */

export const SprintPlanBody = z
  .strictObject({
    sprintId: StableId,
    capacityHours: z.number().gt(0).max(10000),
    assignments: z
      .array(z.strictObject({ taskId: StableId, assignee: StableId, estimateHours: z.number().gt(0).max(1000) }))
      .max(512),
    dependencies: z.array(z.strictObject({ taskId: StableId, dependsOn: StableId })).max(1024),
    carryover: z.array(z.strictObject({ taskId: StableId, fromSprintId: StableId })).max(512),
  })
  .superRefine((doc, ctx) => {
    const assigned = checkUnique(ctx, doc.assignments, (a) => a.taskId, "SPRINT.TASK_ASSIGNED_TWICE", (i) => ["assignments", i, "taskId"]);
    const total = doc.assignments.reduce((sum, a) => sum + a.estimateHours, 0);
    if (total > doc.capacityHours) {
      violation(ctx, "SPRINT.OVER_CAPACITY", `estimates total ${total}h exceed capacity ${doc.capacityHours}h`, ["capacityHours"]);
    }
    const known = new Set([...assigned, ...doc.carryover.map((c) => c.taskId)]);
    doc.dependencies.forEach((d, i) => {
      if (!assigned.has(d.taskId)) {
        violation(ctx, "SPRINT.UNRESOLVED_DEPENDENCY", `dependency task '${d.taskId}' is not assigned`, ["dependencies", i, "taskId"]);
      }
      if (!known.has(d.dependsOn)) {
        violation(ctx, "SPRINT.UNRESOLVED_DEPENDENCY", `dependency target '${d.dependsOn}' is unknown`, ["dependencies", i, "dependsOn"]);
      }
    });
    doc.carryover.forEach((c, i) => {
      if (c.fromSprintId === doc.sprintId) {
        violation(ctx, "SPRINT.CARRYOVER_FROM_SELF", "carryover must come from a previous sprint", ["carryover", i, "fromSprintId"]);
      }
    });
  });

/* 14. TestPlan ------------------------------------------------------------- */

export const TestPlanBody = z
  .strictObject({
    risks: z.array(z.strictObject({ id: StableId, description: ShortText })).max(256),
    cases: z
      .array(
        z.strictObject({
          id: StableId,
          covers: z
            .array(z.strictObject({ kind: z.enum(["criterion", "risk"]), ref: StableId }))
            .min(1)
            .max(32),
          method: z.enum(["unit", "integration", "e2e", "manual", "property", "performance", "security"]),
          evidence: ShortText,
        }),
      )
      .min(1)
      .max(512),
  })
  .superRefine((doc, ctx) => {
    const risks = checkUnique(ctx, doc.risks, (r) => r.id, "TEST_PLAN.DUPLICATE_RISK_ID", (i) => ["risks", i, "id"]);
    checkUnique(ctx, doc.cases, (c) => c.id, "TEST_PLAN.DUPLICATE_CASE_ID", (i) => ["cases", i, "id"]);
    doc.cases.forEach((c, i) => {
      c.covers.forEach((cov, j) => {
        if (cov.kind === "risk" && !risks.has(cov.ref)) {
          violation(ctx, "TEST_PLAN.UNRESOLVED_RISK", `unresolved risk '${cov.ref}'`, ["cases", i, "covers", j, "ref"]);
        }
      });
    });
  });

/* 15. ThreatModel ---------------------------------------------------------- */

export const ThreatModelBody = z
  .strictObject({
    assets: z.array(z.strictObject({ id: StableId, name: Title })).min(1).max(256),
    boundaries: z.array(z.strictObject({ id: StableId, name: Title })).max(256),
    threats: z
      .array(
        z.strictObject({
          id: StableId,
          stride: z.enum([
            "spoofing",
            "tampering",
            "repudiation",
            "information_disclosure",
            "denial_of_service",
            "elevation_of_privilege",
          ]),
          description: Text,
          assetRefs: IdList,
          boundaryRefs: IdList,
          mitigations: z.array(z.strictObject({ id: StableId, description: ShortText })).max(32),
          riskDecision: z
            .strictObject({ decision: z.enum(["accept", "transfer", "avoid"]), rationale: ShortText })
            .optional(),
        }),
      )
      .min(1)
      .max(512),
  })
  .superRefine((doc, ctx) => {
    const assets = checkUnique(ctx, doc.assets, (a) => a.id, "THREAT_MODEL.DUPLICATE_ASSET_ID", (i) => ["assets", i, "id"]);
    const boundaries = checkUnique(ctx, doc.boundaries, (b) => b.id, "THREAT_MODEL.DUPLICATE_BOUNDARY_ID", (i) => ["boundaries", i, "id"]);
    checkUnique(ctx, doc.threats, (t) => t.id, "THREAT_MODEL.DUPLICATE_THREAT_ID", (i) => ["threats", i, "id"]);
    doc.threats.forEach((t, i) => {
      checkRefs(ctx, t.assetRefs, assets, "THREAT_MODEL.UNRESOLVED_ASSET", (j) => ["threats", i, "assetRefs", j]);
      checkRefs(ctx, t.boundaryRefs, boundaries, "THREAT_MODEL.UNRESOLVED_BOUNDARY", (j) => ["threats", i, "boundaryRefs", j]);
      if (t.assetRefs.length + t.boundaryRefs.length === 0) {
        violation(ctx, "THREAT_MODEL.THREAT_UNANCHORED", "threat must reference an asset or boundary", ["threats", i]);
      }
      if (t.mitigations.length === 0 && t.riskDecision === undefined) {
        violation(ctx, "THREAT_MODEL.UNMITIGATED", "threat needs mitigations or an explicit risk decision", ["threats", i, "mitigations"]);
      }
    });
  });

/* 16. UxSpec --------------------------------------------------------------- */

const StateSpec = z.union([
  z.strictObject({ description: ShortText }),
  z.strictObject({ notApplicable: z.literal(true), reason: ShortText }),
]);

export const UxSpecBody = z
  .strictObject({
    screens: z
      .array(
        z.strictObject({
          id: StableId,
          name: Title,
          purpose: ShortText,
          layout: ShortText.optional(),
          components: z
            .array(
              z.union([
                ShortText,
                z.strictObject({ name: ShortText, new: z.literal(true), reason: ShortText }),
              ]),
            )
            .max(128)
            .optional(),
          copy: ShortText.optional(),
          states: z.strictObject({
            empty: StateSpec,
            loading: StateSpec,
            error: StateSpec,
            longContent: StateSpec.optional(),
            rtl: StateSpec.optional(),
          }),
          accessibility: ShortText,
        }),
      )
      .min(1)
      .max(256),
    flows: z
      .array(
        z.strictObject({
          id: StableId,
          name: Title,
          steps: z.array(z.strictObject({ screenId: StableId, action: ShortText })).min(1).max(64),
        }),
      )
      .max(128),
    designSystem: z
      .strictObject({
        summary: ShortText,
        sourceFiles: z.array(RelativePath).max(64),
        tokens: z.array(z.strictObject({ name: ShortText, value: ShortText })).max(256),
        components: z.array(ShortText).max(256),
      })
      .optional(),
    accessibility: z
      .strictObject({ contrast: ShortText, focusOrder: ShortText, keyboard: ShortText })
      .optional(),
    responsive: z
      .strictObject({
        breakpoints: z
          .array(z.strictObject({ name: Title, range: ShortText, layout: ShortText }))
          .min(1)
          .max(32),
      })
      .optional(),
    avoid: z.array(ShortText).min(1).max(64).optional(),
    checkableItems: z
      .array(
        z.strictObject({
          id: StableId,
          section: z.enum([
            "design_system",
            "layout",
            "components",
            "empty",
            "loading",
            "error",
            "long_content",
            "rtl",
            "copy",
            "accessibility",
            "responsive",
            "avoid",
          ]),
          screenId: StableId.optional(),
          expectation: ShortText,
        }),
      )
      .min(1)
      .max(512)
      .optional(),
  })
  .superRefine((doc, ctx) => {
    const screens = checkUnique(ctx, doc.screens, (s) => s.id, "UX_SPEC.DUPLICATE_SCREEN_ID", (i) => ["screens", i, "id"]);
    checkUnique(ctx, doc.flows, (f) => f.id, "UX_SPEC.DUPLICATE_FLOW_ID", (i) => ["flows", i, "id"]);
    checkUnique(ctx, doc.checkableItems ?? [], (item) => item.id, "UX_SPEC.DUPLICATE_CHECK_ID", (i) => ["checkableItems", i, "id"]);
    doc.flows.forEach((f, i) =>
      checkRefs(ctx, f.steps.map((s) => s.screenId), screens, "UX_SPEC.UNKNOWN_SCREEN", (j) => ["flows", i, "steps", j, "screenId"]),
    );
    (doc.checkableItems ?? []).forEach((item, i) => {
      if (item.screenId) checkRefs(ctx, [item.screenId], screens, "UX_SPEC.UNKNOWN_SCREEN", () => ["checkableItems", i, "screenId"]);
    });
  });

/* 17. Prose ---------------------------------------------------------------- */

/** Maximum Prose body length in UTF-16 code units (64 KiB of ASCII). */
export const MAX_PROSE_BODY_CHARS = 65_536;

export const ProseBody = z
  .strictObject({
    audience: z.enum(["engineering", "product", "executive", "user", "operator", "general"]),
    format: z.literal("markdown"),
    title: Title.optional(),
    body: z.string().min(1).max(MAX_PROSE_BODY_CHARS),
  })
  .superRefine((doc, ctx) => {
    if (doc.body.trim().length === 0) {
      violation(ctx, "PROSE.BODY_BLANK", "body must contain non-whitespace content", ["body"]);
    }
  });
