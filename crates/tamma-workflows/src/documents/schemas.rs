//! Shape schemas of the 17 Typed Work Document bodies and the document envelope, transcribed
//! field-for-field from `packages/document-contracts/src/documents/bodies.ts` and
//! `registry.ts`. The golden-fixture contract test proves the transcription.

use std::sync::LazyLock;

use regex::Regex;

use super::shape::*;
use super::DocumentTypeKey;

fn re(pattern: &str) -> Regex {
    // Patterns are compile-time constants covered by unit tests.
    Regex::new(pattern).expect("constant contract regex compiles")
}

pub(crate) static STABLE_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$"));
const PATH_SEGMENT: &str = r"(?:\.|\.\.[^/\\:]+|\.[^./\\:][^/\\:]*|[^./\\:][^/\\:]*)";
static RELATIVE_PATH_RE: LazyLock<Regex> =
    LazyLock::new(|| re(&format!("^{PATH_SEGMENT}(?:/{PATH_SEGMENT})*$")));
static CRITERION_ID_RE: LazyLock<Regex> = LazyLock::new(|| re(r"^AC-[1-9][0-9]{0,3}$"));
static SHA256_RE: LazyLock<Regex> = LazyLock::new(|| re(r"^sha256:[0-9a-f]{64}$"));
/// A file-name part: lower-case words joined by single hyphens (an epic's or story's slug).
pub(crate) static SLUG_RE: LazyLock<Regex> = LazyLock::new(|| re(r"^[a-z0-9]+(?:-[a-z0-9]+)*$"));

/// Maximum Prose body length in UTF-16 code units.
pub const MAX_PROSE_BODY_CHARS: usize = 65_536;

fn stable_id() -> Shape {
    pattern(&STABLE_ID_RE)
}

fn id_list() -> Shape {
    arr(stable_id(), 0, 256)
}

fn title() -> Shape {
    text(200)
}

fn long_text() -> Shape {
    text(8000)
}

fn short_text() -> Shape {
    text(2000)
}

fn unit_score() -> Shape {
    number(Some((0.0, true)), Some((1.0, true)))
}

fn relative_path() -> Shape {
    bounded_pattern(&RELATIVE_PATH_RE, 1, 1024)
}

fn evidence_ref() -> Shape {
    obj(vec![
        req(
            "kind",
            Shape::Enum(&["file", "url", "event", "document", "commit", "issue", "log"]),
        ),
        req("ref", text(2048)),
        opt(
            "lines",
            obj(vec![
                req("start", int(Some(1), None)),
                req("end", int(Some(1), None)),
            ]),
        ),
    ])
}

fn task_graph_node(extra: Vec<Field>) -> Shape {
    let mut fields = vec![req("id", stable_id()), req("title", title())];
    fields.extend(extra);
    fields.push(req("dependsOn", id_list()));
    obj(fields)
}

fn findings() -> Shape {
    obj(vec![
        req("summary", long_text()),
        req(
            "evidence",
            arr(
                obj(vec![req("id", stable_id()), req("source", evidence_ref())]),
                0,
                512,
            ),
        ),
        req(
            "findings",
            arr(
                obj(vec![
                    req("id", stable_id()),
                    req("rank", int(Some(1), None)),
                    req("title", title()),
                    req("detail", long_text()),
                    req("score", unit_score()),
                    req("evidenceIds", arr(stable_id(), 1, 256)),
                ]),
                0,
                256,
            ),
        ),
    ])
}

fn ambiguity_assessment() -> Shape {
    obj(vec![
        req("score", unit_score()),
        req("threshold", unit_score()),
        req(
            "ambiguities",
            arr(
                obj(vec![
                    req("id", stable_id()),
                    req(
                        "kind",
                        Shape::Enum(&[
                            "scope",
                            "requirement",
                            "acceptance",
                            "technical",
                            "dependency",
                            "terminology",
                        ]),
                    ),
                    req("description", short_text()),
                    req("impact", Shape::Enum(&["low", "medium", "high"])),
                ]),
                0,
                128,
            ),
        ),
        req(
            "recommendation",
            Shape::Enum(&["proceed", "clarify", "escalate"]),
        ),
    ])
}

fn clarification() -> Shape {
    obj(vec![
        req(
            "questions",
            arr(
                obj(vec![
                    req("id", stable_id()),
                    req("type", Shape::Enum(&["open", "choice", "confirm"])),
                    req("prompt", short_text()),
                    opt("options", arr(text(500), 0, 16)),
                ]),
                1,
                64,
            ),
        ),
        opt(
            "resolution",
            obj(vec![
                req(
                    "answers",
                    arr(
                        obj(vec![
                            req("questionId", stable_id()),
                            req("answer", short_text()),
                        ]),
                        1,
                        64,
                    ),
                ),
                req("clarifiedRequirement", long_text()),
            ]),
        ),
    ])
}

fn decomposition() -> Shape {
    obj(vec![
        req("goal", short_text()),
        req(
            "tasks",
            arr(
                task_graph_node(vec![
                    req("description", long_text()),
                    req(
                        "estimateHours",
                        number(Some((2.0, true)), Some((8.0, true))),
                    ),
                ]),
                1,
                128,
            ),
        ),
    ])
}

fn plan() -> Shape {
    obj(vec![
        opt(
            "acceptanceTests",
            arr(
                obj(vec![
                    // A criterion that holds before the change as well (files left unchanged,
                    // a lint that passes): its test is a guard, not a test red makes fail.
                    opt("constraint", Shape::Lit(Lit::Bool(true))),
                    req("criterion", stable_id()),
                    req("test", title()),
                ]),
                0,
                256,
            ),
        ),
        opt(
            "addressedComments",
            arr(
                obj(vec![
                    req("issueId", stable_id()),
                    req("response", short_text()),
                ]),
                0,
                256,
            ),
        ),
        req("summary", long_text()),
        req(
            "tasks",
            arr(
                task_graph_node(vec![
                    req("files", arr(relative_path(), 1, 64)),
                    req("testIntent", short_text()),
                ]),
                1,
                128,
            ),
        ),
    ])
}

fn design() -> Shape {
    obj(vec![
        req("context", long_text()),
        req(
            "alternatives",
            arr(
                obj(vec![
                    req("id", stable_id()),
                    req("title", title()),
                    req("description", long_text()),
                    req(
                        "tradeoffs",
                        obj(vec![
                            req("pros", arr(text(1000), 0, 32)),
                            req("cons", arr(text(1000), 0, 32)),
                        ]),
                    ),
                ]),
                1,
                16,
            ),
        ),
        req(
            "recommendation",
            obj(vec![
                req("alternativeId", stable_id()),
                req("rationale", long_text()),
            ]),
        ),
    ])
}

fn slug() -> Shape {
    bounded_pattern(&SLUG_RE, 1, 64)
}

/// Desktop-only (the spec flow): one epic, written to the repository as a file.
fn epic() -> Shape {
    obj(vec![
        req("slug", slug()),
        req("title", title()),
        req("goal", short_text()),
        req("context", long_text()),
        req("inScope", arr(text(1000), 1, 64)),
        req("outOfScope", arr(text(1000), 0, 64)),
        req("successMeasures", arr(text(1000), 1, 32)),
        req("touchesUi", Shape::Bool),
    ])
}

/// Desktop-only (the spec flow): the epic's stories, each written to its own file.
fn stories() -> Shape {
    obj(vec![req(
        "stories",
        arr(
            obj(vec![
                req("id", stable_id()),
                req("slug", slug()),
                req("title", title()),
                req("asA", text(500)),
                req("iWant", text(1000)),
                req("soThat", text(1000)),
                req(
                    "acceptanceCriteria",
                    arr(
                        obj(vec![
                            req("id", pattern(&CRITERION_ID_RE)),
                            req("statement", short_text()),
                            req("observableOutcome", short_text()),
                        ]),
                        1,
                        64,
                    ),
                ),
                req("dependsOn", id_list()),
            ]),
            1,
            64,
        ),
    )])
}

/// Desktop-only (the design flow): measurable non-functional requirements.
fn nfr() -> Shape {
    obj(vec![req(
        "requirements",
        arr(
            obj(vec![
                req("id", stable_id()),
                req(
                    "category",
                    Shape::Enum(&[
                        "performance",
                        "reliability",
                        "availability",
                        "scalability",
                        "security",
                        "privacy",
                        "accessibility",
                        "usability",
                        "maintainability",
                        "observability",
                        "compatibility",
                        "cost",
                    ]),
                ),
                req("statement", short_text()),
                req("metric", text(500)),
                req("comparator", Shape::Enum(&["<=", "<", ">=", ">", "="])),
                req("target", number(None, None)),
                req("unit", text(50)),
                req("measurement", short_text()),
                req("storyIds", id_list()),
            ]),
            1,
            64,
        ),
    )])
}

/// Desktop-only (the design flow): one design per component, each written to its own file.
fn components() -> Shape {
    obj(vec![req(
        "components",
        arr(
            obj(vec![
                req("id", stable_id()),
                req("slug", slug()),
                req("name", title()),
                req("responsibility", long_text()),
                req(
                    "interfaces",
                    arr(
                        obj(vec![
                            req("name", text(200)),
                            req(
                                "kind",
                                Shape::Enum(&[
                                    "api", "event", "function", "ui", "cli", "file", "queue",
                                    "other",
                                ]),
                            ),
                            req("description", short_text()),
                        ]),
                        1,
                        64,
                    ),
                ),
                req(
                    "data",
                    arr(
                        obj(vec![
                            req("name", text(200)),
                            req("description", short_text()),
                        ]),
                        0,
                        64,
                    ),
                ),
                req("dependsOn", id_list()),
                req("externalDependencies", arr(text(200), 0, 64)),
                req("storyIds", id_list()),
                req("nfrIds", id_list()),
            ]),
            1,
            64,
        ),
    )])
}

fn review() -> Shape {
    obj(vec![
        req(
            "subject",
            obj(vec![
                req("kind", Shape::Enum(&["document", "checkpoint", "diff"])),
                req("id", stable_id()),
                req("revision", stable_id()),
            ]),
        ),
        req(
            "verdict",
            Shape::Enum(&["approve", "request_changes", "reject"]),
        ),
        req("summary", long_text()),
        req(
            "issues",
            arr(
                obj(vec![
                    req("id", stable_id()),
                    req(
                        "severity",
                        Shape::Enum(&["blocking", "major", "minor", "nit"]),
                    ),
                    req(
                        "category",
                        Shape::Enum(&[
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
                    ),
                    req("description", long_text()),
                    req("proposedAction", short_text()),
                    opt("location", evidence_ref()),
                ]),
                0,
                256,
            ),
        ),
        opt(
            "acceptedVisualFindings",
            arr(
                obj(vec![
                    req("findingId", stable_id()),
                    req("reason", short_text()),
                ]),
                0,
                64,
            ),
        ),
    ])
}

fn triage_decision() -> Shape {
    obj(vec![
        req(
            "classification",
            obj(vec![
                req(
                    "type",
                    Shape::Enum(&["bug", "feature", "chore", "docs", "security", "question"]),
                ),
                req(
                    "priority",
                    Shape::Enum(&["urgent", "high", "medium", "low", "none"]),
                ),
                req(
                    "complexity",
                    Shape::Enum(&["trivial", "small", "medium", "large", "epic"]),
                ),
            ]),
        ),
        req(
            "disposition",
            Shape::Enum(&["accept", "defer", "reject", "duplicate", "needs_info"]),
        ),
        req("reasoning", long_text()),
        opt("duplicateOf", stable_id()),
    ])
}

fn diagnosis() -> Shape {
    obj(vec![
        req("symptom", long_text()),
        req(
            "hypotheses",
            arr(
                obj(vec![
                    req("id", stable_id()),
                    req("rank", int(Some(1), None)),
                    req("statement", long_text()),
                    req("confidence", unit_score()),
                    req("evidence", arr(evidence_ref(), 1, 64)),
                    req("affectedFiles", arr(relative_path(), 0, 64)),
                ]),
                1,
                32,
            ),
        ),
    ])
}

fn test_spec() -> Shape {
    obj(vec![req(
        "cases",
        arr(
            obj(vec![
                req("id", stable_id()),
                req("taskId", stable_id()),
                req("behavior", short_text()),
                opt("given", short_text()),
                opt("when", short_text()),
                req("expected", short_text()),
            ]),
            1,
            512,
        ),
    )])
}

fn acceptance_criteria() -> Shape {
    obj(vec![req(
        "criteria",
        arr(
            obj(vec![
                req("id", pattern(&CRITERION_ID_RE)),
                req("requirementRef", stable_id()),
                req("statement", short_text()),
                req("observableOutcome", short_text()),
            ]),
            1,
            256,
        ),
    )])
}

fn backlog_ordering() -> Shape {
    obj(vec![
        req("rationale", long_text()),
        req(
            "items",
            arr(
                obj(vec![
                    req("id", stable_id()),
                    req("position", int(Some(1), None)),
                    req("prerequisites", id_list()),
                    opt("note", short_text()),
                ]),
                1,
                1024,
            ),
        ),
    ])
}

fn sprint_plan() -> Shape {
    obj(vec![
        req("sprintId", stable_id()),
        req(
            "capacityHours",
            number(Some((0.0, false)), Some((10000.0, true))),
        ),
        req(
            "assignments",
            arr(
                obj(vec![
                    req("taskId", stable_id()),
                    req("assignee", stable_id()),
                    req(
                        "estimateHours",
                        number(Some((0.0, false)), Some((1000.0, true))),
                    ),
                ]),
                0,
                512,
            ),
        ),
        req(
            "dependencies",
            arr(
                obj(vec![
                    req("taskId", stable_id()),
                    req("dependsOn", stable_id()),
                ]),
                0,
                1024,
            ),
        ),
        req(
            "carryover",
            arr(
                obj(vec![
                    req("taskId", stable_id()),
                    req("fromSprintId", stable_id()),
                ]),
                0,
                512,
            ),
        ),
    ])
}

fn test_plan() -> Shape {
    obj(vec![
        req(
            "risks",
            arr(
                obj(vec![
                    req("id", stable_id()),
                    req("description", short_text()),
                ]),
                0,
                256,
            ),
        ),
        req(
            "cases",
            arr(
                obj(vec![
                    req("id", stable_id()),
                    req(
                        "covers",
                        arr(
                            obj(vec![
                                req("kind", Shape::Enum(&["criterion", "risk"])),
                                req("ref", stable_id()),
                            ]),
                            1,
                            32,
                        ),
                    ),
                    req(
                        "method",
                        Shape::Enum(&[
                            "unit",
                            "integration",
                            "e2e",
                            "manual",
                            "property",
                            "performance",
                            "security",
                        ]),
                    ),
                    req("evidence", short_text()),
                ]),
                1,
                512,
            ),
        ),
    ])
}

fn threat_model() -> Shape {
    let named = || obj(vec![req("id", stable_id()), req("name", title())]);
    obj(vec![
        req("assets", arr(named(), 1, 256)),
        req("boundaries", arr(named(), 0, 256)),
        req(
            "threats",
            arr(
                obj(vec![
                    req("id", stable_id()),
                    req(
                        "stride",
                        Shape::Enum(&[
                            "spoofing",
                            "tampering",
                            "repudiation",
                            "information_disclosure",
                            "denial_of_service",
                            "elevation_of_privilege",
                        ]),
                    ),
                    req("description", long_text()),
                    req("assetRefs", id_list()),
                    req("boundaryRefs", id_list()),
                    req(
                        "mitigations",
                        arr(
                            obj(vec![
                                req("id", stable_id()),
                                req("description", short_text()),
                            ]),
                            0,
                            32,
                        ),
                    ),
                    opt(
                        "riskDecision",
                        obj(vec![
                            req("decision", Shape::Enum(&["accept", "transfer", "avoid"])),
                            req("rationale", short_text()),
                        ]),
                    ),
                ]),
                1,
                512,
            ),
        ),
    ])
}

fn ux_spec() -> Shape {
    let state = || {
        Shape::Union(vec![
            obj(vec![req("description", short_text())]),
            obj(vec![
                req("notApplicable", Shape::Lit(Lit::Bool(true))),
                req("reason", short_text()),
            ]),
        ])
    };
    obj(vec![
        req(
            "screens",
            arr(
                obj(vec![
                    req("id", stable_id()),
                    req("name", title()),
                    req("purpose", short_text()),
                    opt("layout", short_text()),
                    opt(
                        "components",
                        arr(
                            Shape::Union(vec![
                                short_text(),
                                obj(vec![
                                    req("name", short_text()),
                                    req("new", Shape::Lit(Lit::Bool(true))),
                                    req("reason", short_text()),
                                ]),
                            ]),
                            0,
                            128,
                        ),
                    ),
                    opt("copy", short_text()),
                    req(
                        "states",
                        obj(vec![
                            req("empty", state()),
                            req("loading", state()),
                            req("error", state()),
                            opt("longContent", state()),
                            opt("rtl", state()),
                        ]),
                    ),
                    req("accessibility", short_text()),
                ]),
                1,
                256,
            ),
        ),
        req(
            "flows",
            arr(
                obj(vec![
                    req("id", stable_id()),
                    req("name", title()),
                    req(
                        "steps",
                        arr(
                            obj(vec![
                                req("screenId", stable_id()),
                                req("action", short_text()),
                            ]),
                            1,
                            64,
                        ),
                    ),
                ]),
                0,
                128,
            ),
        ),
        opt(
            "designSystem",
            obj(vec![
                req("summary", short_text()),
                req("sourceFiles", arr(relative_path(), 0, 64)),
                req(
                    "tokens",
                    arr(
                        obj(vec![req("name", short_text()), req("value", short_text())]),
                        0,
                        256,
                    ),
                ),
                req("components", arr(short_text(), 0, 256)),
            ]),
        ),
        opt(
            "accessibility",
            obj(vec![
                req("contrast", short_text()),
                req("focusOrder", short_text()),
                req("keyboard", short_text()),
            ]),
        ),
        opt(
            "responsive",
            obj(vec![req(
                "breakpoints",
                arr(
                    obj(vec![
                        req("name", title()),
                        req("range", short_text()),
                        req("layout", short_text()),
                    ]),
                    1,
                    32,
                ),
            )]),
        ),
        opt("avoid", arr(short_text(), 1, 64)),
        opt(
            "checkableItems",
            arr(
                obj(vec![
                    req("id", stable_id()),
                    req(
                        "section",
                        Shape::Enum(&[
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
                    ),
                    opt("screenId", stable_id()),
                    req("expectation", short_text()),
                ]),
                1,
                512,
            ),
        ),
    ])
}

fn prose() -> Shape {
    obj(vec![
        req(
            "audience",
            Shape::Enum(&[
                "engineering",
                "product",
                "executive",
                "user",
                "operator",
                "general",
            ]),
        ),
        req("format", Shape::Lit(Lit::Str("markdown"))),
        opt("title", title()),
        req("body", string(1, MAX_PROSE_BODY_CHARS)),
    ])
}

fn work_brief() -> Shape {
    obj(vec![
        req("findings", findings()),
        req("ambiguity", ambiguity_assessment()),
        req("plan", plan()),
        req("testSpec", test_spec()),
        opt("ux", ux_spec()),
    ])
}

/// The body schema of `key`.
pub fn body_shape(key: DocumentTypeKey) -> &'static Shape {
    static SHAPES: LazyLock<Vec<Shape>> = LazyLock::new(|| {
        DocumentTypeKey::ALL
            .iter()
            .map(|k| match k {
                DocumentTypeKey::Findings => findings(),
                DocumentTypeKey::AmbiguityAssessment => ambiguity_assessment(),
                DocumentTypeKey::Clarification => clarification(),
                DocumentTypeKey::Decomposition => decomposition(),
                DocumentTypeKey::Plan => plan(),
                DocumentTypeKey::Design => design(),
                DocumentTypeKey::Review => review(),
                DocumentTypeKey::TriageDecision => triage_decision(),
                DocumentTypeKey::Diagnosis => diagnosis(),
                DocumentTypeKey::TestSpec => test_spec(),
                DocumentTypeKey::AcceptanceCriteria => acceptance_criteria(),
                DocumentTypeKey::BacklogOrdering => backlog_ordering(),
                DocumentTypeKey::SprintPlan => sprint_plan(),
                DocumentTypeKey::TestPlan => test_plan(),
                DocumentTypeKey::ThreatModel => threat_model(),
                DocumentTypeKey::UxSpec => ux_spec(),
                DocumentTypeKey::Prose => prose(),
                DocumentTypeKey::WorkBrief => work_brief(),
                DocumentTypeKey::Epic => epic(),
                DocumentTypeKey::Stories => stories(),
                DocumentTypeKey::Nfr => nfr(),
                DocumentTypeKey::Components => components(),
            })
            .collect()
    });
    &SHAPES[key.index()]
}

/// The envelope members other than `documentType` and `body`.
pub fn envelope_fields() -> &'static [Field] {
    static FIELDS: LazyLock<Vec<Field>> = LazyLock::new(|| {
        vec![
            req("envelopeVersion", Shape::Lit(Lit::Int(1))),
            req("documentId", stable_id()),
            req("lineageId", stable_id()),
            req("revision", int(Some(1), None)),
            opt("parentRevision", int(Some(1), None)),
            req("schemaVersion", Shape::Lit(Lit::Int(1))),
            req("workflowId", stable_id()),
            opt("issueId", stable_id()),
            opt("repoId", stable_id()),
            req(
                "producer",
                obj(vec![req("role", stable_id()), req("action", stable_id())]),
            ),
            req("inputIds", id_list()),
            req("contentDigest", pattern(&SHA256_RE)),
            req("createdAt", timestamp()),
        ]
    });
    &FIELDS
}

/// True when `s` is a contract `StableId`.
pub fn is_stable_id(s: &str) -> bool {
    STABLE_ID_RE.is_match(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_compile_and_behave() {
        assert!(is_stable_id("TAM-19"));
        assert!(!is_stable_id("-x"));
        for ok in ["src/a.ts", "a/.b", "..x/y", "."] {
            assert!(RELATIVE_PATH_RE.is_match(ok), "{ok}");
        }
        for bad in ["/abs", "a//b", "..", "a/../b", "C:x", "a\\b", "a/"] {
            assert!(!RELATIVE_PATH_RE.is_match(bad), "{bad}");
        }
        assert!(CRITERION_ID_RE.is_match("AC-12"));
        assert!(!CRITERION_ID_RE.is_match("AC-0"));
    }

    #[test]
    fn work_brief_nests_the_existing_per_part_shapes() {
        let Shape::Obj(fields) = body_shape(DocumentTypeKey::WorkBrief) else {
            panic!("work_brief must be an object shape");
        };
        let names: Vec<(&str, bool)> = fields.iter().map(|f| (f.name, f.required)).collect();
        assert_eq!(
            names,
            vec![
                ("findings", true),
                ("ambiguity", true),
                ("plan", true),
                ("testSpec", true),
                ("ux", false),
            ]
        );
        let expected: &[(&str, DocumentTypeKey)] = &[
            ("findings", DocumentTypeKey::Findings),
            ("ambiguity", DocumentTypeKey::AmbiguityAssessment),
            ("plan", DocumentTypeKey::Plan),
            ("testSpec", DocumentTypeKey::TestSpec),
            ("ux", DocumentTypeKey::UxSpec),
        ];
        for (name, key) in expected {
            let field = fields
                .iter()
                .find(|f| f.name == *name)
                .unwrap_or_else(|| panic!("missing field {name}"));
            let nested = format!("{:?}", field.shape);
            let standalone = format!("{:?}", body_shape(*key));
            assert_eq!(
                nested, standalone,
                "work_brief.{name} shape diverged from {key:?}"
            );
        }
    }
}
