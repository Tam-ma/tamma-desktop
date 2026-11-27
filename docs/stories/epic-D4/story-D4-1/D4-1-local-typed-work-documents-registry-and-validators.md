# Story D4-1: Local Typed Work Documents Registry & Validators

Status: drafted

## User Story

As a **workflow and tools developer building the local autonomy runtime**,
I want all 17 `DocumentTypeKey` schemas, immutable envelopes, deterministic validators, and a fail-loud registry in Rust `tamma-core`, backed by a SQLite document store and issue-lineage queries with SaaS wire parity,
So that every local producer/consumer shares one explicit domain language and malformed or historically important work cannot be silently accepted, rewritten, or disconnected from its issue.

## Priority

P0 — The lifecycle, ADL graph, Orchestrator tools, Task View, import, and Desktop document surfaces all depend on these types and lineage. A divergent envelope or validator would become an expensive cross-repository compatibility defect.

## Scope

- Implement the closed 17-member `DocumentTypeKey` vocabulary, payload schemas, immutable envelope/state/outcome vocabulary, examples, prompt-contract rendering, and deterministic validators in `crates/tamma-core`.
- Establish versioned golden fixture and JSON/wire-parity checks against Tamma SaaS document contracts.
- Implement daemon-owned SQLite document persistence, immutable payload hashes, revision/supersedes/parent links, and indexed issue/workflow lineage in `crates/tamma-store`.
- Expose bounded document/lineage query APIs and shared contracts for CLI/Desktop/Orchestrator consumers.

Out of scope: lifecycle orchestration (D4-2), ADL producer implementations (D4-3), acceptance policy routing (D4-4/D4-5), visual lineage/diff UI (D5-3/D5-4), and arbitrary user-defined document types.

## Document contract matrix

The normative field-level JSON Schema is exported from the SaaS contract package; this table pins the local deterministic domain rules that must agree with it.

| `DocumentTypeKey` / wire key | Required domain meaning | Deterministic invariants beyond structural schema |
|---|---|---|
| `Findings` / `findings` | Evidence-backed research/context findings. | Unique IDs; every finding cites nonempty evidence/source; relevance and confidence in `[0,1]`; deterministic rank/order with no ambiguous duplicate rank. |
| `AmbiguityAssessment` / `ambiguity-assessment` | Typed ambiguity inventory and overall score. | Score in `[0,1]`; ambiguity kind/severity are closed enums; a clear result has an empty ambiguity list; every listed ambiguity has rationale and affected requirement. |
| `Clarification` / `clarification` | Questions, answers, and clarified requirement resolution. | At least one open-ended question; unique question IDs; answers reference existing questions; resolved state requires all required answers and a nonempty clarified requirement; unresolved state cannot claim resolution. |
| `Decomposition` / `decomposition` | Independently implementable issue tasks and prerequisites. | Unique IDs; no dangling/self/cyclic `dependsOn`; prerequisite order is topologically satisfiable; each task has estimate in the supported 2–8h sizing rule and explicit outcome. |
| `Plan` / `plan` | Implementation file map, task sequencing, and verification. | Task IDs/dependencies resolve; each task names affected files and testing; no dependency cycle; file actions use a closed vocabulary; referenced decomposition/task IDs exist when lineage supplies them. |
| `Design` / `design` | Considered alternatives and justified recommendation. | At least one alternative; every alternative states trade-offs; recommendation references an existing alternative; decisions/constraints are internally identifiable. |
| `Review` / `review` | Unified single/panel verdict for document or diff subjects. | Valid subject reference and reviewer provenance; each issue has severity, category, location where applicable, and concrete fix; decision is closed enum; any blocking issue makes approval unrepresentable; panel member IDs are unique. |
| `TriageDecision` / `triage-decision` | Classification and routing of an issue. | All classification fields use closed enums; reasoning is nonempty; selected route/priority belongs to the installed/configured vocabulary. |
| `Diagnosis` / `diagnosis` | Ranked failure hypotheses and proposed fix. | Hypotheses have unique IDs, evidence, confidence in `[0,1]`, and deterministic ranking; proposed fix references at least one affected file and related hypothesis. |
| `TestSpec` / `test-spec` | Task-bound executable behavioral cases. | Unique case IDs; each case binds a task ID and exactly one behavior; setup/steps/expected result are nonempty and expected results do not contradict within a case. |
| `AcceptanceCriteria` / `acceptance-criteria` | Testable issue acceptance contract. | Unique criterion IDs; each criterion maps to requirement/issue intent, has observable given/when/then or equivalent structured behavior and verification method; no unresolved placeholder criterion. |
| `BacklogOrdering` / `backlog-ordering` | Deterministic work-item priority ordering. | Unique work-item IDs; ranks form a strict total order without duplicates; every supplied item appears exactly once; hierarchy references are valid and cannot cycle. |
| `SprintPlan` / `sprint-plan` | Iteration goal, capacity, and committed work. | Valid iteration reference and nonempty goal; capacities/estimates are finite nonnegative values; committed item IDs are unique/known; capacity overcommitment requires the contract's explicit overflow rationale. |
| `TestPlan` / `test-plan` | Coverage, environments, execution and entry/exit strategy. | Unique case/suite IDs; coverage references existing acceptance criteria/test specs; environment and execution method are stated; entry/exit criteria are nonempty and no required acceptance criterion is silently uncovered. |
| `ThreatModel` / `threat-model` | Assets, trust boundaries, threats, and mitigations. | Unique asset/threat IDs; threat category/severity use closed enums; threats reference existing assets/boundaries; every threat has mitigation or explicit accepted-risk rationale; high-severity unmitigated threats cannot be marked accepted without the contract's required decision. |
| `UxSpec` / `ux-spec` | User flows, states, interaction and accessibility requirements. | Unique flow/screen IDs; transitions reference existing nodes and cannot create an unreachable primary path; loading/empty/error states are addressed where required; keyboard/accessibility requirements are explicit. |
| `Prose` / `prose` | Audience-tagged Markdown such as ADR, changelog, release notes, postmortem. | Prose kind and audience use closed vocabularies; body is nonempty valid UTF-8 Markdown; envelope and payload audience agree; no artificial task/dependency schema is imposed on prose. |

## Acceptance Criteria

1. **The registry has exactly 17 closed keys.** The enum and canonical kebab-case wire strings match the matrix, parse case-sensitively, round-trip losslessly, reject unknown keys with `DOCUMENT.TYPE.UNKNOWN`, and fail startup/tests on duplicate keys or a vocabulary member without an implementation. Count and wire pins require conscious updates.
2. **The immutable envelope is wire-compatible.** It carries UUIDv7 `id`, `type`, `schemaVersion`, optional `audience`, required `issueId` and `correlationId`, parent/supersedes lineage, role/action/workflow producer provenance, lifecycle `state`, UTC millisecond timestamps, and JSON `payload`. State transitions return new values; revision mints a new ID with `supersedesDocumentId`; missing anchors/type fail and unknown additive fields are tolerated according to schema-version policy.
3. **All 17 structural and domain validators are implemented.** Every matrix rule returns deterministic, domain-phrased violations with stable codes and safe JSON pointers/paths where useful. Validation never invokes an LLM, filesystem, network, clock, random source, or provider and produces identical ordered output for identical canonical input.
4. **SaaS wire parity is continuously proven.** For each key, versioned SaaS-exported schemas, valid/invalid payload fixtures, envelopes, and expected violation codes pass in Rust without shape renaming. Serialization property names, enum wire strings, timestamp/UUID formats, null/optional behavior, audience coherence, and forward-compatible unknown-field behavior match the declared contract. Contract version mismatch fails CI visibly.
5. **Examples and prompt contracts cannot drift.** Every type has at least one valid and one invalid example and a deterministic prompt-contract rendering derived from its schema/rules. Registry tests validate every example, require nonempty stable violation codes for invalid examples, and detect nondeterministic rendering or unregistered workflow `consumes/produces` declarations.
6. **Persistence is daemon-only and transactionally projected.** New envelopes, lifecycle-state records, payload hashes, lineage links, DCB events, and current document projections commit through `tammad` in one SQLite transaction. Payloads cannot be mutated in place; a revision creates a linked row. Large external payloads use bounded content-addressed blob references rather than oversized IPC frames or unbounded SQLite rows.
7. **Issue and revision lineage are queryable.** APIs return all documents for an `issueId`, ordered revision chains via `supersedesDocumentId`, parent/child chains, Reviews for a document/diff subject, and workflow/correlation context. Queries are deterministic, bounded/paginated, reject invalid keys/IDs, and include original imported source IDs where applicable.
8. **Lifecycle state/outcome vocabulary is closed.** Draft/Validated/Reviewed/Accepted/Rejected/Escalated legal transitions and `ReviewUndecidable`, `AmbiguityAboveThreshold`, `RoundsExhausted`, and `ValidationExhausted` match the SaaS contract. Illegal jumps and terminal exits fail with both states named; revision does not rewind an accepted envelope.
9. **No tenant or code-as-document model leaks in.** The local principal/projects replace tenant scoping without adding tenant IDs to document wire JSON; every document retains an issue/intent anchor, including scratch workflows through a daemon-issued local anchor. Source code/diffs remain Git subjects of Review rather than an eighteenth code document type.
10. **Quality and performance gates pass.** The full Rust test suite, contract-fixture CI, fuzz/property tests, and real SQLite restart/replay tests pass on all supported platforms. Representative lineage queries and validation meet agreed local latency budgets without loading an unbounded issue history into memory.

## Dependencies

- **Prerequisite:** Epic D2 SQLite WAL DCB store, migrations, blob store, event envelopes, and daemon RPC conventions.
- **Contract source:** Tamma SaaS `Tamma.Core/Documents`, Stories 39/41 document types, and versioned `@tamma/document-contracts` fixtures.
- **Feeds:** D1-3 import, D4-2 through D4-6, and D5-3/D5-4 document views/diffs.

## Estimated Effort

7–9 days

## Dev Notes

- Keep `tamma-core` pure and storage-free. SQLite repositories and query services belong in `tamma-store`/daemon application services.
- The SaaS JSON contract is normative; Rust naming style must not accidentally become wire naming. Use explicit serde names and golden serialization tests.
- A mutable SQL current-state projection is not a mutable domain envelope. Historical transitions live in DCB events, and payload/revision identity stays immutable.
- Domain violations are the repair-ring interface. Stable codes and deterministic ordering matter as much as human-readable messages.
- Prose deliberately remains prose: audience/kind validity and envelope coherence are required, but no arbitrary section template should be invented.
