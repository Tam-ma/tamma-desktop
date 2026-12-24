//! Deterministic, escaped HTML publishers for all 17 canonical Typed Work Documents.
//!
//! Every value is HTML-escaped; bundles contain no script, no timestamps and no environment
//! data, so the same document always renders byte-identical HTML. Section ids are structural
//! (`<type>-<field>` and `<type>-<field>-<itemId>`), so comments reattach across revisions.
//! Lineage (document id, type, schema version, revision, digest, checkpoint) is embedded.
//! Values pass local redaction (home-directory paths) before serialization, and the rendered
//! bundle passes the secret scanner.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::authz::Ctx;
use crate::decisions::{DecisionSpec, OptionSpec};
use crate::error::{ErrorKind, LawhError, Result};
use crate::publish::{InlineFile, PublicationSource, PublishRequest};
use crate::service::Lawh;

/// How a field renders.
#[derive(Debug, Clone, Copy)]
enum Kind {
    Text,
    Long,
    Number,
    Object,
    /// Array of strings, rendered as a bulleted list.
    List,
    /// Array of objects keyed by `id` field, with ordered columns.
    Items(&'static str, &'static [&'static str]),
}

#[derive(Debug, Clone, Copy)]
struct Sec {
    field: &'static str,
    title: &'static str,
    kind: Kind,
    required: bool,
}

const fn s(field: &'static str, title: &'static str, kind: Kind, required: bool) -> Sec {
    Sec {
        field,
        title,
        kind,
        required,
    }
}

/// The registry: wire key, display name, review surface and sections.
struct DocType {
    wire: &'static str,
    name: &'static str,
    surface: &'static str,
    sections: &'static [Sec],
}

use Kind::{Items, List, Long, Number, Object, Text};

const REGISTRY: &[DocType] = &[
    DocType {
        wire: "findings",
        name: "Findings",
        surface: "Evidence and ranked findings",
        sections: &[
            s("summary", "Summary", Text, true),
            s(
                "findings",
                "Ranked findings",
                Items("id", &["rank", "title", "detail", "score", "evidenceIds"]),
                true,
            ),
            s("evidence", "Evidence", Items("id", &["source"]), false),
        ],
    },
    DocType {
        wire: "ambiguity-assessment",
        name: "AmbiguityAssessment",
        surface: "Score, ambiguity list and clarification links",
        sections: &[
            s("score", "Ambiguity score", Number, true),
            s("threshold", "Threshold", Number, false),
            s("recommendation", "Recommendation", Text, true),
            s(
                "ambiguities",
                "Ambiguities",
                Items("id", &["kind", "description", "impact"]),
                false,
            ),
        ],
    },
    DocType {
        wire: "clarification",
        name: "Clarification",
        surface: "Question IDs, responses and resolution",
        sections: &[
            s(
                "questions",
                "Questions",
                Items("id", &["type", "prompt", "options"]),
                true,
            ),
            s("resolution", "Resolution", Object, false),
        ],
    },
    DocType {
        wire: "decomposition",
        name: "Decomposition",
        surface: "Task graph and dependency table",
        sections: &[
            s("goal", "Goal", Text, true),
            s(
                "tasks",
                "Tasks and dependencies",
                Items(
                    "id",
                    &["title", "description", "estimateHours", "dependsOn"],
                ),
                true,
            ),
        ],
    },
    DocType {
        wire: "plan",
        name: "Plan",
        surface: "File/task sequence and test intent",
        sections: &[
            s("summary", "Summary", Text, true),
            s(
                "tasks",
                "Task sequence",
                Items("id", &["title", "files", "testIntent", "dependsOn"]),
                true,
            ),
        ],
    },
    DocType {
        wire: "design",
        name: "Design",
        surface: "Alternatives, tradeoffs and selection decision",
        sections: &[
            s("context", "Context", Text, true),
            s(
                "alternatives",
                "Alternatives and tradeoffs",
                Items("id", &["title", "description", "tradeoffs"]),
                true,
            ),
            s("recommendation", "Recommendation", Object, true),
        ],
    },
    DocType {
        wire: "review",
        name: "Review",
        surface: "Revision diff, severity and disposition",
        sections: &[
            s("subject", "Subject", Object, true),
            s("verdict", "Verdict", Text, true),
            s("summary", "Summary", Text, false),
            s(
                "issues",
                "Issues by severity",
                Items(
                    "id",
                    &[
                        "severity",
                        "category",
                        "description",
                        "proposedAction",
                        "location",
                    ],
                ),
                false,
            ),
        ],
    },
    DocType {
        wire: "triage-decision",
        name: "TriageDecision",
        surface: "Classification, rationale and routing decision",
        sections: &[
            s("classification", "Classification", Object, true),
            s("disposition", "Disposition", Text, true),
            s("reasoning", "Rationale", Text, false),
        ],
    },
    DocType {
        wire: "diagnosis",
        name: "Diagnosis",
        surface: "Ranked hypotheses, evidence and affected files",
        sections: &[
            s("symptom", "Symptom", Text, true),
            s(
                "hypotheses",
                "Ranked hypotheses",
                Items(
                    "id",
                    &[
                        "rank",
                        "statement",
                        "confidence",
                        "evidence",
                        "affectedFiles",
                    ],
                ),
                true,
            ),
        ],
    },
    DocType {
        wire: "test-spec",
        name: "TestSpec",
        surface: "Cases and expected behavior by task",
        sections: &[s(
            "cases",
            "Cases",
            Items("id", &["taskId", "behavior", "given", "when", "expected"]),
            true,
        )],
    },
    DocType {
        wire: "acceptance-criteria",
        name: "AcceptanceCriteria",
        surface: "Requirement links and observable outcomes",
        sections: &[s(
            "criteria",
            "Criteria",
            Items("id", &["requirementRef", "statement", "observableOutcome"]),
            true,
        )],
    },
    DocType {
        wire: "backlog-ordering",
        name: "BacklogOrdering",
        surface: "Ranked priorities and prerequisites",
        sections: &[
            s("rationale", "Rationale", Text, false),
            s(
                "items",
                "Ranked items",
                Items("id", &["position", "prerequisites", "note"]),
                true,
            ),
        ],
    },
    DocType {
        wire: "sprint-plan",
        name: "SprintPlan",
        surface: "Capacity, assignments and carryover",
        sections: &[
            s("sprintId", "Sprint", Text, true),
            s("capacityHours", "Capacity (hours)", Number, true),
            s(
                "assignments",
                "Assignments",
                Items("taskId", &["assignee", "estimateHours"]),
                true,
            ),
            s(
                "dependencies",
                "Dependencies",
                Items("taskId", &["dependsOn"]),
                false,
            ),
            s(
                "carryover",
                "Carryover",
                Items("taskId", &["fromSprintId"]),
                false,
            ),
        ],
    },
    DocType {
        wire: "test-plan",
        name: "TestPlan",
        surface: "Risk/criterion coverage and execution evidence",
        sections: &[
            s("risks", "Risks", Items("id", &["description"]), false),
            s(
                "cases",
                "Coverage and evidence",
                Items("id", &["covers", "method", "evidence"]),
                true,
            ),
        ],
    },
    DocType {
        wire: "threat-model",
        name: "ThreatModel",
        surface: "Assets, boundaries and mitigation decisions",
        sections: &[
            s("assets", "Assets", Items("id", &["name"]), true),
            s(
                "boundaries",
                "Trust boundaries",
                Items("id", &["name"]),
                false,
            ),
            s(
                "threats",
                "Threats and mitigations",
                Items(
                    "id",
                    &[
                        "stride",
                        "description",
                        "assetRefs",
                        "boundaryRefs",
                        "mitigations",
                        "riskDecision",
                    ],
                ),
                true,
            ),
        ],
    },
    DocType {
        wire: "ux-spec",
        name: "UxSpec",
        surface: "Screen flows, states and accessible mockups",
        sections: &[
            s(
                "screens",
                "Screens and states",
                Items("id", &["name", "purpose", "states", "accessibility"]),
                true,
            ),
            s("flows", "Flows", Items("id", &["name", "steps"]), false),
        ],
    },
    DocType {
        wire: "prose",
        name: "Prose",
        surface: "Escaped long-form content with audience and lineage",
        sections: &[
            s("title", "Title", Text, false),
            s("audience", "Audience", Text, true),
            s("format", "Format", Text, false),
            s("body", "Content", Long, true),
        ],
    },
    DocType {
        wire: "work-brief",
        name: "WorkBrief",
        surface: "Combined findings, clarity check, plan, test specification and optional UX brief",
        sections: &[
            s("findings", "Findings", Object, true),
            s("ambiguity", "Clarity check", Object, true),
            s("plan", "Plan", Object, true),
            s("testSpec", "Test specification", Object, true),
            s("ux", "UX design brief", Object, false),
        ],
    },
    DocType {
        wire: "epic",
        name: "Epic",
        surface: "An epic's goal, scope and success measures",
        sections: &[
            s("title", "Title", Text, false),
            s("goal", "Goal", Text, true),
            s("context", "Context", Long, true),
            s("inScope", "In scope", List, true),
            s("outOfScope", "Out of scope", List, false),
            s("successMeasures", "Success measures", List, true),
        ],
    },
    DocType {
        wire: "stories",
        name: "Stories",
        surface: "User stories with their acceptance criteria",
        sections: &[s(
            "stories",
            "Stories",
            Items(
                "id",
                &[
                    "title",
                    "asA",
                    "iWant",
                    "soThat",
                    "acceptanceCriteria",
                    "dependsOn",
                ],
            ),
            true,
        )],
    },
    DocType {
        wire: "nfr",
        name: "Non-functional requirements",
        surface: "Measurable non-functional requirements",
        sections: &[s(
            "requirements",
            "Requirements",
            Items(
                "id",
                &[
                    "category",
                    "statement",
                    "metric",
                    "comparator",
                    "target",
                    "unit",
                    "measurement",
                    "storyIds",
                ],
            ),
            true,
        )],
    },
    DocType {
        wire: "components",
        name: "Component designs",
        surface: "Each component's responsibility, interfaces, data and dependencies",
        sections: &[s(
            "components",
            "Components",
            Items(
                "id",
                &[
                    "name",
                    "responsibility",
                    "interfaces",
                    "data",
                    "dependsOn",
                    "externalDependencies",
                    "storyIds",
                    "nfrIds",
                ],
            ),
            true,
        )],
    },
];

/// Every supported wire key (contract order).
pub fn document_types() -> Vec<&'static str> {
    REGISTRY.iter().map(|d| d.wire).collect()
}

/// A typed document handed to the publisher.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypedDocument {
    pub document_id: String,
    pub document_type: String,
    #[serde(default = "one")]
    pub schema_version: i64,
    #[serde(default = "one")]
    pub revision: i64,
    pub digest: String,
    #[serde(default)]
    pub checkpoint: String,
    #[serde(default)]
    pub title: Option<String>,
    pub body: Value,
}

fn one() -> i64 {
    1
}

/// A rendered bundle.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Rendered {
    pub html: String,
    pub title: String,
    pub summary: String,
    pub sections: Vec<(String, String)>,
    pub decisions: Vec<DecisionSpec>,
}

/// HTML escaping for text and attribute contexts.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '`' => out.push_str("&#96;"),
            c if c.is_control() && c != '\n' => {}
            c => out.push(c),
        }
    }
    out
}

/// Section-id token from an arbitrary value (`[a-z0-9-]`).
fn id_token(raw: &str) -> String {
    let mut t: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while t.contains("--") {
        t = t.replace("--", "-");
    }
    let t = t.trim_matches('-').chars().take(48).collect::<String>();
    if t.is_empty() {
        "x".into()
    } else {
        t
    }
}

/// Local redaction: home-directory prefixes in any string become `~/`.
pub fn redact(v: &mut Value) {
    match v {
        Value::String(s) => {
            for prefix in [
                concat!("/Us", "ers/"),
                concat!("/ho", "me/"),
                concat!("C:\\Us", "ers\\"),
            ] {
                while let Some(pos) = s.find(prefix) {
                    let rest = &s[pos + prefix.len()..];
                    let end = rest.find(['/', '\\']).map_or(rest.len(), |e| e + 1);
                    let replaced = format!("{}~/{}", &s[..pos], &rest[end.min(rest.len())..]);
                    if replaced == *s {
                        break;
                    }
                    *s = replaced;
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(redact),
        Value::Object(o) => o.values_mut().for_each(redact),
        _ => {}
    }
}

fn inline(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => escape(s),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Array(a) => {
            if a.is_empty() {
                return "<span class=\"none\">—</span>".into();
            }
            let parts: Vec<String> = a.iter().map(inline).collect();
            if a.iter().all(|x| !x.is_object()) {
                parts.join(", ")
            } else {
                format!(
                    "<ul>{}</ul>",
                    parts
                        .iter()
                        .map(|p| format!("<li>{p}</li>"))
                        .collect::<String>()
                )
            }
        }
        Value::Object(o) => {
            let mut out = String::from("<dl class=\"kv\">");
            for (k, x) in o {
                let _ = write!(out, "<dt>{}</dt><dd>{}</dd>", escape(k), inline(x));
            }
            out.push_str("</dl>");
            out
        }
    }
}

fn humanize(field: &str) -> String {
    let mut out = String::new();
    for (i, c) in field.chars().enumerate() {
        if c.is_ascii_uppercase() && i > 0 {
            out.push(' ');
            out.push(c.to_ascii_lowercase());
        } else if i == 0 {
            out.push(c.to_ascii_uppercase());
        } else {
            out.push(c);
        }
    }
    out
}

const STYLE: &str = "body{font:16px/1.55 system-ui,sans-serif;margin:0;padding:24px;max-width:960px;color:#1b1f24;background:#fff}\
[data-lawh-mode=dark] body{color:#e6e8eb;background:#121417}\
header{border-bottom:1px solid #8884;margin-bottom:16px}h1{font-size:1.6em}h2{font-size:1.2em;margin-top:28px}\
table{border-collapse:collapse;width:100%}th,td{border:1px solid #8885;padding:6px 8px;text-align:start;vertical-align:top}\
dl.kv{display:grid;grid-template-columns:max-content 1fr;gap:2px 12px;margin:0}dl.kv dt{font-weight:600}\
.lineage{font-size:.85em;opacity:.8}.none{opacity:.6}.prose p{white-space:pre-wrap}";

/// Renders one typed document into a deterministic bundle.
pub fn render(doc: &TypedDocument) -> Result<Rendered> {
    let ty = REGISTRY
        .iter()
        .find(|d| d.wire == doc.document_type)
        .ok_or_else(|| {
            LawhError::coded_invalid("LAWH.DOCUMENT.TYPE_UNKNOWN", "unknown document type")
        })?;
    let mut obj = doc.body.as_object().cloned().ok_or_else(|| {
        LawhError::coded_invalid("LAWH.DOCUMENT.INVALID", "document body must be an object")
    })?;
    for sec in ty.sections {
        let v = obj.get(sec.field);
        let ok = match (sec.kind, v) {
            (_, None) => !sec.required,
            (Kind::Text | Kind::Long, Some(Value::String(s))) => {
                !sec.required || !s.trim().is_empty()
            }
            (Kind::Number, Some(Value::Number(_))) => true,
            (Kind::Object, Some(Value::Object(_))) => true,
            (Kind::List, Some(Value::Array(a))) => {
                a.iter().all(Value::is_string) && (!sec.required || !a.is_empty())
            }
            (Kind::Items(..), Some(Value::Array(a))) => !sec.required || !a.is_empty(),
            _ => false,
        };
        if !ok {
            return Err(LawhError::coded_invalid(
                "LAWH.DOCUMENT.INVALID",
                format!(
                    "{} field `{}` is missing or has the wrong shape",
                    ty.name, sec.field
                ),
            ));
        }
    }
    obj.values_mut().for_each(redact);
    let obj = &obj;
    let title = doc
        .title
        .clone()
        .or_else(|| obj.get("title").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| format!("{} {}", ty.name, doc.document_id));
    let summary = ty
        .sections
        .iter()
        .find_map(|s| match s.kind {
            Kind::Text => obj.get(s.field).and_then(Value::as_str).map(str::to_owned),
            _ => None,
        })
        .unwrap_or_else(|| ty.surface.to_owned());
    let mut sections = vec![("doc-header".to_owned(), title.clone())];
    let mut main = String::new();
    for sec in ty.sections {
        let Some(v) = obj.get(sec.field) else {
            continue;
        };
        let sid = format!("{}-{}", ty.wire, id_token(sec.field));
        sections.push((sid.clone(), sec.title.to_owned()));
        let _ = write!(
            main,
            "<section id=\"{sid}\" data-field=\"{}\"><h2 id=\"{sid}-h\">{}</h2>",
            escape(sec.field),
            escape(sec.title)
        );
        match sec.kind {
            Kind::Text | Kind::Number | Kind::Object => {
                let _ = write!(main, "<div class=\"value\">{}</div>", inline(v));
            }
            Kind::List => {
                main.push_str("<ul>");
                for item in v.as_array().map(Vec::as_slice).unwrap_or_default() {
                    let _ = write!(
                        main,
                        "<li>{}</li>",
                        escape(item.as_str().unwrap_or_default())
                    );
                }
                main.push_str("</ul>");
            }
            Kind::Long => {
                let text = v.as_str().unwrap_or_default();
                main.push_str("<div class=\"prose\">");
                for para in text.split("\n\n") {
                    let _ = write!(main, "<p>{}</p>", escape(para.trim_end()));
                }
                main.push_str("</div>");
            }
            Kind::Items(id_field, cols) => {
                let _ = write!(
                    main,
                    "<table><thead><tr><th scope=\"col\">{}</th>",
                    escape(&humanize(id_field))
                );
                for c in cols {
                    let _ = write!(main, "<th scope=\"col\">{}</th>", escape(&humanize(c)));
                }
                main.push_str("</tr></thead><tbody>");
                for (i, item) in v
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default()
                    .iter()
                    .enumerate()
                {
                    let key = item
                        .get(id_field)
                        .map(|x| match x {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        })
                        .unwrap_or_else(|| format!("{}", i + 1));
                    let rid = format!("{sid}-{}", id_token(&key));
                    let _ = write!(
                        main,
                        "<tr id=\"{rid}\"><th scope=\"row\">{}</th>",
                        escape(&key)
                    );
                    for c in cols {
                        let _ = write!(
                            main,
                            "<td>{}</td>",
                            item.get(*c).map(inline).unwrap_or_default()
                        );
                    }
                    main.push_str("</tr>");
                }
                main.push_str("</tbody></table>");
            }
        }
        main.push_str("</section>");
    }
    let mut decisions = Vec::new();
    if ty.wire == "design" {
        if let Some(spec) = design_decision(obj) {
            decisions.push(spec);
        }
    }
    decisions.push(DecisionSpec {
        key: "acceptance".into(),
        question: format!("Accept this {} (revision {})?", ty.name, doc.revision),
        context: ty.surface.into(),
        options: vec![
            OptionSpec {
                id: "accept".into(),
                label: "Accept".into(),
                detail: "Accept the document as written.".into(),
                cost: None,
            },
            OptionSpec {
                id: "request_revision".into(),
                label: "Request revision".into(),
                detail: "Send it back with feedback.".into(),
                cost: None,
            },
            OptionSpec {
                id: "reject".into(),
                label: "Reject".into(),
                detail: "Reject the document.".into(),
                cost: None,
            },
        ],
        threshold: None,
    });
    let lineage = [
        ("documentId", doc.document_id.clone()),
        ("documentType", ty.wire.to_owned()),
        ("schemaVersion", doc.schema_version.to_string()),
        ("revision", doc.revision.to_string()),
        ("digest", doc.digest.clone()),
        ("checkpoint", doc.checkpoint.clone()),
    ];
    let mut html = String::with_capacity(main.len() + 2048);
    html.push_str("<!doctype html>\n<html lang=\"en\" dir=\"ltr\" data-lawh-mode=\"light\" data-lawh-lang=\"en\"><head><meta charset=\"utf-8\">");
    html.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">");
    let _ = write!(html, "<title>{}</title>", escape(&title));
    for (k, v) in &lineage {
        let _ = write!(
            html,
            "<meta name=\"lawh:{}\" content=\"{}\">",
            escape(k),
            escape(v)
        );
    }
    let _ = write!(
        html,
        "<style>{STYLE}</style></head><body><main data-document-type=\"{}\">",
        ty.wire
    );
    let _ = write!(
        html,
        "<header id=\"doc-header\"><h1>{}</h1><p class=\"surface\">{}</p><dl class=\"kv lineage\">",
        escape(&title),
        escape(ty.surface)
    );
    for (k, v) in &lineage {
        let _ = write!(html, "<dt>{}</dt><dd>{}</dd>", escape(k), escape(v));
    }
    html.push_str("</dl></header>");
    html.push_str(&main);
    html.push_str("</main></body></html>\n");
    if let Some(class) = crate::scanner::scan_all(html.as_bytes()) {
        return Err(LawhError::new(
            ErrorKind::Unprocessable,
            "LAWH.CONTENT.SECRET_DETECTED",
            "document rejected: key-shaped material detected",
        )
        .with_data(json!({"ruleClass": class})));
    }
    Ok(Rendered {
        html,
        title,
        summary: summary.chars().take(500).collect(),
        sections,
        decisions,
    })
}

fn design_decision(obj: &serde_json::Map<String, Value>) -> Option<DecisionSpec> {
    let alts = obj.get("alternatives")?.as_array()?;
    let rec = obj
        .get("recommendation")
        .and_then(|r| r.get("alternativeId"))
        .and_then(Value::as_str);
    let mut options: Vec<OptionSpec> = alts
        .iter()
        .filter_map(|a| {
            let id = a.get("id")?.as_str()?;
            Some(OptionSpec {
                id: id_token(id),
                label: a
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or(id)
                    .chars()
                    .take(200)
                    .collect(),
                detail: a
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .chars()
                    .take(2000)
                    .collect(),
                cost: None,
            })
        })
        .take(12)
        .collect();
    if let Some(r) = rec.map(id_token) {
        if let Some(pos) = options.iter().position(|o| o.id == r) {
            let first = options.remove(pos);
            options.insert(0, first);
        }
    }
    if options.is_empty() {
        return None;
    }
    Some(DecisionSpec {
        key: "design-selection".into(),
        question: "Which alternative should we adopt?".into(),
        context: obj
            .get("context")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .chars()
            .take(4000)
            .collect(),
        options,
        threshold: None,
    })
}

/// `lawh.publish_document` parameters.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PublishDocument {
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub page: Option<String>,
    pub document: TypedDocument,
    #[serde(default = "local_destination")]
    pub destination: String,
    #[serde(default)]
    pub expected_base_version: Option<i64>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

fn local_destination() -> String {
    "local".into()
}

impl Lawh {
    /// Renders and publishes a typed document with its provenance.
    pub fn publish_document(&self, ctx: &Ctx, p: PublishDocument) -> Result<Value> {
        if p.destination != "local" {
            return Err(LawhError::coded_invalid("LAWH.DESTINATION.NOT_ALLOWED", "typed documents publish to the local Reading Room unless a destination is explicitly configured"));
        }
        crate::ids::check_id("document_id", &p.document.document_id.to_ascii_lowercase())?;
        let rendered = render(&p.document)?;
        let page = p.page.clone().unwrap_or_else(|| {
            format!(
                "{}-{}",
                p.document.document_type,
                id_token(&p.document.document_id)
            )
        });
        let source = PublicationSource {
            document_id: p.document.document_id.clone(),
            document_type: p.document.document_type.clone(),
            schema_version: p.document.schema_version,
            revision: p.document.revision,
            digest: p.document.digest.clone(),
            checkpoint: p.document.checkpoint.clone(),
            destination: p.destination.clone(),
        };
        let req = PublishRequest {
            project: p.project.clone(),
            page,
            title: rendered.title.clone(),
            summary: rendered.summary.clone(),
            tags: vec![p.document.document_type.clone()],
            expected_base_version: p.expected_base_version,
            files: vec![InlineFile {
                path: "index.html".into(),
                content: Some(rendered.html.clone()),
                content_base64: None,
            }],
            decisions: rendered.decisions.clone(),
            idempotency_key: p.idempotency_key.clone(),
        };
        let mut out = self.publish_with_source(ctx, req, Some(source))?;
        out["documentId"] = json!(p.document.document_id);
        out["documentType"] = json!(p.document.document_type);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_has_seventeen_unique_types() {
        let descriptor = s("evidence", "Evidence", Items("id", &["source"]), false);
        assert_eq!(descriptor.field, "evidence");
        assert_eq!(descriptor.title, "Evidence");
        assert!(matches!(descriptor.kind, Items("id", &["source"])));
        assert!(!descriptor.required);
        let types = document_types();
        assert_eq!(types.len(), 22);
        let set: std::collections::BTreeSet<_> = types.iter().collect();
        assert_eq!(set.len(), 22);
    }

    #[test]
    fn escaping_and_redaction() {
        assert_eq!(
            escape("<script>\"x\"&'`"),
            "&lt;script&gt;&quot;x&quot;&amp;&#39;&#96;"
        );
        let mut v = json!({"p": format!("{}alice/src/x.rs", concat!("/Us", "ers/"))});
        redact(&mut v);
        assert_eq!(v["p"], "~/src/x.rs");
    }
}
