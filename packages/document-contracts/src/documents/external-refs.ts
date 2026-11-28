import type { Violation } from "../validate.js";
import type { DocumentBody, DocumentTypeKey } from "./registry.js";

/**
 * Explicit reference sets supplied by the caller (EVENT-SOURCING §3: "validators
 * use ... explicit reference sets passed by the caller"). A check runs only when
 * its set is provided; an omitted set means "not checked", never "empty".
 */
export interface DocumentReferenceSets {
  /** Review subjects as `<kind>:<id>@<revision>`. */
  subjects?: ReadonlySet<string>;
  /** Known task IDs (TestSpec `taskId`). */
  tasks?: ReadonlySet<string>;
  /** Known requirement IDs (AcceptanceCriteria `requirementRef`). */
  requirements?: ReadonlySet<string>;
  /** Known acceptance criterion IDs (TestPlan `criterion` coverage). */
  criteria?: ReadonlySet<string>;
}

type Checker<K extends DocumentTypeKey> = (body: DocumentBody<K>, refs: DocumentReferenceSets) => Violation[];

const unresolved = (code: string, pointer: string, ref: string): Violation => ({
  code,
  pointer,
  message: `unresolved reference '${ref}'`,
  repairable: true,
});

const checkers: { [K in DocumentTypeKey]?: Checker<K> } = {
  review: (body, refs) => {
    if (!refs.subjects) return [];
    const key = `${body.subject.kind}:${body.subject.id}@${body.subject.revision}`;
    return refs.subjects.has(key) ? [] : [unresolved("REVIEW.UNRESOLVED_SUBJECT", "/subject", key)];
  },
  "test-spec": (body, refs) => {
    const tasks = refs.tasks;
    if (!tasks) return [];
    return body.cases.flatMap((c, i) =>
      tasks.has(c.taskId) ? [] : [unresolved("TEST_SPEC.UNKNOWN_TASK", `/cases/${i}/taskId`, c.taskId)],
    );
  },
  "acceptance-criteria": (body, refs) => {
    const reqs = refs.requirements;
    if (!reqs) return [];
    return body.criteria.flatMap((c, i) =>
      reqs.has(c.requirementRef)
        ? []
        : [unresolved("ACCEPTANCE.UNKNOWN_REQUIREMENT", `/criteria/${i}/requirementRef`, c.requirementRef)],
    );
  },
  "test-plan": (body, refs) => {
    const criteria = refs.criteria;
    if (!criteria) return [];
    return body.cases.flatMap((c, i) =>
      c.covers.flatMap((cov, j) =>
        cov.kind === "criterion" && !criteria.has(cov.ref)
          ? [unresolved("TEST_PLAN.UNKNOWN_CRITERION", `/cases/${i}/covers/${j}/ref`, cov.ref)]
          : [],
      ),
    );
  },
};

export function checkExternalReferences<K extends DocumentTypeKey>(
  type: K,
  body: DocumentBody<K>,
  refs: DocumentReferenceSets,
): Violation[] {
  const checker = checkers[type] as Checker<K> | undefined;
  return checker ? checker(body, refs) : [];
}
