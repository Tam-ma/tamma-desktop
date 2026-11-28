import { z } from "zod";
import { contentDigest } from "../canonical.js";
import { Sha256Digest, StableId, UtcTimestamp, violation } from "../common.js";
import {
  AcceptanceCriteriaBody,
  AmbiguityAssessmentBody,
  BacklogOrderingBody,
  ClarificationBody,
  DecompositionBody,
  DesignBody,
  DiagnosisBody,
  FindingsBody,
  PlanBody,
  ProseBody,
  ReviewBody,
  SprintPlanBody,
  TestPlanBody,
  TestSpecBody,
  ThreatModelBody,
  TriageDecisionBody,
  UxSpecBody,
} from "./bodies.js";

/**
 * The pinned registry of exactly 17 Typed Work Documents. Wire keys are
 * byte-identical to Tamma SaaS `DocumentTypeKey` (kebab-case) and to the
 * `document-type:<key>` Action Catalog namespace. Order is part of the contract
 * (it drives schema emission and the Rust registry build gate).
 */
export const DOCUMENT_TYPES = [
  { wire: "findings", name: "Findings", body: FindingsBody },
  { wire: "ambiguity-assessment", name: "AmbiguityAssessment", body: AmbiguityAssessmentBody },
  { wire: "clarification", name: "Clarification", body: ClarificationBody },
  { wire: "decomposition", name: "Decomposition", body: DecompositionBody },
  { wire: "plan", name: "Plan", body: PlanBody },
  { wire: "design", name: "Design", body: DesignBody },
  { wire: "review", name: "Review", body: ReviewBody },
  { wire: "triage-decision", name: "TriageDecision", body: TriageDecisionBody },
  { wire: "diagnosis", name: "Diagnosis", body: DiagnosisBody },
  { wire: "test-spec", name: "TestSpec", body: TestSpecBody },
  { wire: "acceptance-criteria", name: "AcceptanceCriteria", body: AcceptanceCriteriaBody },
  { wire: "backlog-ordering", name: "BacklogOrdering", body: BacklogOrderingBody },
  { wire: "sprint-plan", name: "SprintPlan", body: SprintPlanBody },
  { wire: "test-plan", name: "TestPlan", body: TestPlanBody },
  { wire: "threat-model", name: "ThreatModel", body: ThreatModelBody },
  { wire: "ux-spec", name: "UxSpec", body: UxSpecBody },
  { wire: "prose", name: "Prose", body: ProseBody },
] as const;

export type DocumentTypeEntry = (typeof DOCUMENT_TYPES)[number];
export type DocumentTypeKey = DocumentTypeEntry["wire"];
export type DocumentBody<K extends DocumentTypeKey> = z.infer<Extract<DocumentTypeEntry, { wire: K }>["body"]>;

export const DOCUMENT_TYPE_KEYS = DOCUMENT_TYPES.map((d) => d.wire) as [DocumentTypeKey, ...DocumentTypeKey[]];

export const DocumentTypeKey = z.enum(DOCUMENT_TYPE_KEYS);

export function getDocumentType(key: string): DocumentTypeEntry | undefined {
  return DOCUMENT_TYPES.find((d) => d.wire === key);
}

/** Per-type body schema version. Bumped (with a contract major bump) only on breaking body changes. */
export const DOCUMENT_BODY_SCHEMA_VERSION = 1;

const envelopeBase = {
  envelopeVersion: z.literal(1),
  documentId: StableId,
  lineageId: StableId,
  revision: z.number().int().min(1),
  parentRevision: z.number().int().min(1).optional(),
  schemaVersion: z.literal(DOCUMENT_BODY_SCHEMA_VERSION),
  workflowId: StableId,
  issueId: StableId.optional(),
  repoId: StableId.optional(),
  producer: z.strictObject({ role: StableId, action: StableId }),
  inputIds: z.array(StableId).max(256),
  contentDigest: Sha256Digest,
  createdAt: UtcTimestamp,
};

const envelopeVariants = DOCUMENT_TYPES.map((d) =>
  z.strictObject({ ...envelopeBase, documentType: z.literal(d.wire), body: d.body }),
) as unknown as [
  z.ZodObject<typeof envelopeBase & { documentType: z.ZodLiteral<DocumentTypeKey>; body: z.ZodType }>,
  ...z.ZodObject<typeof envelopeBase & { documentType: z.ZodLiteral<DocumentTypeKey>; body: z.ZodType }>[],
];

/**
 * Document envelope: provenance + lineage around an immutable body revision.
 * `contentDigest` is the SHA-256 of the RFC 8785 canonical JSON of `body`.
 */
export const DocumentEnvelope = z
  .discriminatedUnion("documentType", envelopeVariants)
  .superRefine((doc, ctx) => {
    if (doc.parentRevision !== undefined && doc.parentRevision >= doc.revision) {
      violation(ctx, "DOCUMENT.PARENT_REVISION_NOT_OLDER", "parentRevision must be lower than revision", ["parentRevision"]);
    }
    if (doc.revision > 1 && doc.parentRevision === undefined) {
      violation(ctx, "DOCUMENT.PARENT_REVISION_MISSING", "revisions after the first must name their parent", ["parentRevision"]);
    }
    if (contentDigest(doc.body) !== doc.contentDigest) {
      violation(ctx, "DOCUMENT.CONTENT_DIGEST_MISMATCH", "contentDigest does not match the canonical body", ["contentDigest"], false);
    }
  });

export type DocumentEnvelope = {
  [K in DocumentTypeKey]: Omit<z.infer<(typeof envelopeVariants)[number]>, "documentType" | "body"> & {
    documentType: K;
    body: DocumentBody<K>;
  };
}[DocumentTypeKey];
