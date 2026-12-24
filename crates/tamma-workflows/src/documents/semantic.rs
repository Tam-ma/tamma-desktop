//! Deterministic semantic validators — a line-for-line port of the zod `superRefine` blocks in
//! `packages/document-contracts/src/documents/bodies.ts` (codes, pointers, `repairable` flags
//! and messages) plus the caller-supplied reference checks of `external-refs.ts`.
//!
//! These run only on shape-valid bodies, so field access may assume the declared structure.
//! No clock, filesystem, network, randomness or model is consulted.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::shape::{Pointer, Violation};
use super::DocumentTypeKey;
use crate::canonical::ecma_number;

/// Explicit reference sets supplied by the caller. A check runs only when its set is present;
/// an omitted set means "not checked", never "empty".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceSets {
    /// Review subjects as `<kind>:<id>@<revision>`.
    #[serde(default)]
    pub subjects: Option<BTreeSet<String>>,
    /// Known task IDs (TestSpec `taskId`).
    #[serde(default)]
    pub tasks: Option<BTreeSet<String>>,
    /// Known requirement IDs (AcceptanceCriteria `requirementRef`).
    #[serde(default)]
    pub requirements: Option<BTreeSet<String>>,
    /// Known acceptance criterion IDs (TestPlan `criterion` coverage).
    #[serde(default)]
    pub criteria: Option<BTreeSet<String>>,
}

struct Ctx {
    out: Vec<Violation>,
}

fn root() -> Pointer {
    Pointer::root()
}

fn p(list: &str, i: usize, field: &str) -> Pointer {
    root().key(list).idx(i).key(field)
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn a<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v.get(k)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn f(v: &Value, k: &str) -> f64 {
    v.get(k).and_then(Value::as_f64).unwrap_or_default()
}

fn has(v: &Value, k: &str) -> bool {
    v.get(k).is_some()
}

fn strs(v: &[Value]) -> Vec<&str> {
    v.iter().map(|x| x.as_str().unwrap_or_default()).collect()
}

impl Ctx {
    fn violation(&mut self, code: &str, message: impl Into<String>, at: Pointer, repairable: bool) {
        self.out
            .push(Violation::new(code, at.render(), message, repairable));
    }

    fn v(&mut self, code: &str, message: impl Into<String>, at: Pointer) {
        self.violation(code, message, at, true);
    }

    /// Flags every element whose key was already seen; returns the key set.
    fn unique<'a>(
        &mut self,
        keys: impl IntoIterator<Item = &'a str>,
        code: &str,
        at: impl Fn(usize) -> Pointer,
    ) -> HashSet<String> {
        let mut seen = HashSet::new();
        for (i, k) in keys.into_iter().enumerate() {
            if seen.contains(k) {
                self.v(code, format!("duplicate identifier '{k}'"), at(i));
            }
            seen.insert(k.to_owned());
        }
        seen
    }

    fn refs(
        &mut self,
        refs: &[&str],
        known: &HashSet<String>,
        code: &str,
        at: impl Fn(usize) -> Pointer,
    ) {
        for (i, r) in refs.iter().enumerate() {
            if !known.contains(*r) {
                self.v(code, format!("unresolved reference '{r}'"), at(i));
            }
        }
    }

    fn contiguous_ranks(&mut self, items: &[Value], code: &str, list: &str) {
        for (i, item) in items.iter().enumerate() {
            let rank = f(item, "rank");
            if rank != (i + 1) as f64 {
                self.v(
                    code,
                    format!(
                        "expected rank {} at position {i}, found {}",
                        i + 1,
                        ecma_number(rank)
                    ),
                    p(list, i, "rank"),
                );
            }
        }
    }

    fn task_graph(&mut self, tasks: &[Value], prefix: &str, list: &str) {
        let ids = self.unique(
            tasks.iter().map(|t| s(t, "id")),
            &format!("{prefix}.DUPLICATE_TASK_ID"),
            |i| p(list, i, "id"),
        );
        for (i, t) in tasks.iter().enumerate() {
            let deps = strs(a(t, "dependsOn"));
            self.refs(
                &deps,
                &ids,
                &format!("{prefix}.UNRESOLVED_DEPENDENCY"),
                |j| p(list, i, "dependsOn").idx(j),
            );
            let id = s(t, "id");
            if deps.contains(&id) {
                self.v(
                    &format!("{prefix}.SELF_DEPENDENCY"),
                    format!("task '{id}' depends on itself"),
                    p(list, i, "dependsOn"),
                );
            }
        }
        let nodes: Vec<(&str, Vec<&str>)> = tasks
            .iter()
            .map(|t| (s(t, "id"), strs(a(t, "dependsOn"))))
            .collect();
        for id in find_cycle_nodes(&nodes) {
            let index = tasks.iter().position(|t| s(t, "id") == id).unwrap_or(0);
            self.v(
                &format!("{prefix}.DEPENDENCY_CYCLE"),
                format!("dependency cycle through task '{id}'"),
                p(list, index, "dependsOn"),
            );
        }
    }
}

/// Iterative deterministic DFS (nodes visited in input order); reports the first node of each
/// discovered cycle once. Port of `findCycleNodes`.
pub fn find_cycle_nodes<'a>(nodes: &[(&'a str, Vec<&'a str>)]) -> Vec<&'a str> {
    let graph: HashMap<&str, &Vec<&str>> = nodes.iter().map(|(id, d)| (*id, d)).collect();
    let mut state: HashMap<&str, u8> = HashMap::new();
    let mut cycle: Vec<&str> = Vec::new();
    for (start, _) in nodes {
        if state.contains_key(start) {
            continue;
        }
        let mut stack: Vec<(&str, usize)> = vec![(start, 0)];
        state.insert(start, 1);
        while let Some(frame) = stack.last_mut() {
            let deps = graph.get(frame.0).map(|d| d.as_slice()).unwrap_or_default();
            if frame.1 >= deps.len() {
                state.insert(frame.0, 2);
                stack.pop();
                continue;
            }
            let dep = deps[frame.1];
            frame.1 += 1;
            if !graph.contains_key(dep) {
                continue;
            }
            match state.get(dep) {
                Some(1) if !cycle.contains(&dep) => cycle.push(dep),
                Some(1) => {}
                None => {
                    state.insert(dep, 1);
                    stack.push((dep, 0));
                }
                _ => {}
            }
        }
    }
    cycle
}

/// Puts a findings list in score order when its ranks run 1, 2, 3… but a later finding scores
/// higher than an earlier one (`FINDINGS.RANKING_UNSTABLE`): the findings are sorted by score,
/// highest first (ties keep their order), and ranked again. Tamma does this itself rather than
/// asking the model to redo the document: the scores are the model's own measure, and the order
/// follows from them. Applies to a findings document and a work brief's `findings`. Any other
/// body, or a list without a number score on every finding, is returned as it was. Tabby i16t:
/// a work brief's repair for this alone took 1.5 minutes.
pub fn settle_rankings(key: DocumentTypeKey, mut body: Value) -> Value {
    use DocumentTypeKey as K;
    let list = match key {
        K::Findings => body.get_mut("findings"),
        K::WorkBrief => body.get_mut("findings").and_then(|f| f.get_mut("findings")),
        _ => None,
    };
    if let Some(Value::Array(items)) = list {
        let score = |x: &Value| x.get("score").and_then(Value::as_f64);
        let ranked = items
            .iter()
            .enumerate()
            .all(|(i, x)| x.get("rank").and_then(Value::as_f64) == Some((i + 1) as f64));
        let scored = items.iter().all(|x| score(x).is_some());
        let unstable = items.windows(2).any(|w| score(&w[1]) > score(&w[0]));
        if ranked && scored && unstable {
            items.sort_by(|a, b| {
                score(b)
                    .partial_cmp(&score(a))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            for (i, x) in items.iter_mut().enumerate() {
                x["rank"] = Value::from(i + 1);
            }
        }
    }
    body
}

/// Runs the deterministic semantic checks of `key` over a shape-valid `body`.
pub fn check_semantics(key: DocumentTypeKey, d: &Value) -> Vec<Violation> {
    let mut c = Ctx { out: Vec::new() };
    use DocumentTypeKey as K;
    match key {
        K::Findings => {
            let evidence = a(d, "evidence");
            let findings = a(d, "findings");
            let ev_ids = c.unique(
                evidence.iter().map(|e| s(e, "id")),
                "FINDINGS.DUPLICATE_EVIDENCE_ID",
                |i| p("evidence", i, "id"),
            );
            c.unique(
                findings.iter().map(|x| s(x, "id")),
                "FINDINGS.DUPLICATE_FINDING_ID",
                |i| p("findings", i, "id"),
            );
            c.contiguous_ranks(findings, "FINDINGS.RANK_NOT_CONTIGUOUS", "findings");
            for (i, x) in findings.iter().enumerate() {
                c.refs(
                    &strs(a(x, "evidenceIds")),
                    &ev_ids,
                    "FINDINGS.UNRESOLVED_EVIDENCE",
                    |j| p("findings", i, "evidenceIds").idx(j),
                );
                if i > 0 && f(x, "score") > f(&findings[i - 1], "score") {
                    c.v(
                        "FINDINGS.RANKING_UNSTABLE",
                        "scores must be non-increasing by rank",
                        p("findings", i, "score"),
                    );
                }
            }
        }
        K::AmbiguityAssessment => {
            c.unique(
                a(d, "ambiguities").iter().map(|x| s(x, "id")),
                "AMBIGUITY.DUPLICATE_ID",
                |i| p("ambiguities", i, "id"),
            );
            if s(d, "recommendation") == "proceed" && f(d, "score") > f(d, "threshold") {
                c.v(
                    "AMBIGUITY.PROCEED_ABOVE_THRESHOLD",
                    "cannot recommend proceed when score exceeds threshold",
                    root().key("recommendation"),
                );
            }
        }
        K::Clarification => {
            let questions = a(d, "questions");
            let ids = c.unique(
                questions.iter().map(|q| s(q, "id")),
                "CLARIFICATION.DUPLICATE_QUESTION_ID",
                |i| p("questions", i, "id"),
            );
            for (i, q) in questions.iter().enumerate() {
                let ty = s(q, "type");
                if ty == "choice" && a(q, "options").len() < 2 {
                    c.v(
                        "CLARIFICATION.CHOICE_NEEDS_OPTIONS",
                        "choice questions need at least two options",
                        p("questions", i, "options"),
                    );
                }
                if ty != "choice" && has(q, "options") {
                    c.v(
                        "CLARIFICATION.OPTIONS_NOT_ALLOWED",
                        format!("{ty} questions must not declare options"),
                        p("questions", i, "options"),
                    );
                }
            }
            if let Some(res) = d.get("resolution") {
                let answers = a(res, "answers");
                let answered: Vec<&str> = answers.iter().map(|x| s(x, "questionId")).collect();
                let at = |j: usize| {
                    root()
                        .key("resolution")
                        .key("answers")
                        .idx(j)
                        .key("questionId")
                };
                c.refs(&answered, &ids, "CLARIFICATION.UNRESOLVED_QUESTION", at);
                c.unique(
                    answered.iter().copied(),
                    "CLARIFICATION.DUPLICATE_ANSWER",
                    at,
                );
            }
        }
        K::Decomposition => c.task_graph(a(d, "tasks"), "DECOMPOSITION", "tasks"),
        K::Plan => c.task_graph(a(d, "tasks"), "PLAN", "tasks"),
        K::Design => {
            let alts = a(d, "alternatives");
            let ids = c.unique(
                alts.iter().map(|x| s(x, "id")),
                "DESIGN.DUPLICATE_ALTERNATIVE_ID",
                |i| p("alternatives", i, "id"),
            );
            for (i, alt) in alts.iter().enumerate() {
                let t = alt.get("tradeoffs").unwrap_or(&Value::Null);
                if a(t, "pros").len() + a(t, "cons").len() == 0 {
                    c.v(
                        "DESIGN.TRADEOFFS_MISSING",
                        "alternative must explain at least one tradeoff",
                        p("alternatives", i, "tradeoffs"),
                    );
                }
            }
            let rec = d.get("recommendation").unwrap_or(&Value::Null);
            if !ids.contains(s(rec, "alternativeId")) {
                c.v(
                    "DESIGN.RECOMMENDATION_UNRESOLVED",
                    "recommendation must name a listed alternative",
                    root().key("recommendation").key("alternativeId"),
                );
            }
        }
        K::Epic => {
            let inside: HashSet<&str> = strs(a(d, "inScope")).into_iter().collect();
            for (i, item) in strs(a(d, "outOfScope")).into_iter().enumerate() {
                if inside.contains(item) {
                    c.v(
                        "EPIC.SCOPE_OVERLAP",
                        format!("'{item}' is both in and out of scope"),
                        root().key("outOfScope").idx(i),
                    );
                }
            }
        }
        K::Stories => {
            let stories = a(d, "stories");
            let ids = c.unique(
                stories.iter().map(|x| s(x, "id")),
                "STORIES.DUPLICATE_STORY_ID",
                |i| p("stories", i, "id"),
            );
            c.unique(
                stories.iter().map(|x| s(x, "slug")),
                "STORIES.DUPLICATE_SLUG",
                |i| p("stories", i, "slug"),
            );
            for (i, story) in stories.iter().enumerate() {
                c.unique(
                    a(story, "acceptanceCriteria").iter().map(|x| s(x, "id")),
                    "STORIES.DUPLICATE_CRITERION_ID",
                    |j| p("stories", i, "acceptanceCriteria").idx(j).key("id"),
                );
                let deps = strs(a(story, "dependsOn"));
                c.refs(&deps, &ids, "STORIES.UNRESOLVED_DEPENDENCY", |j| {
                    p("stories", i, "dependsOn").idx(j)
                });
                let id = s(story, "id");
                if deps.contains(&id) {
                    c.v(
                        "STORIES.SELF_DEPENDENCY",
                        format!("story '{id}' depends on itself"),
                        p("stories", i, "dependsOn"),
                    );
                }
            }
            let nodes: Vec<(&str, Vec<&str>)> = stories
                .iter()
                .map(|x| (s(x, "id"), strs(a(x, "dependsOn"))))
                .collect();
            for id in find_cycle_nodes(&nodes) {
                let index = stories.iter().position(|x| s(x, "id") == id).unwrap_or(0);
                c.v(
                    "STORIES.DEPENDENCY_CYCLE",
                    format!("dependency cycle through story '{id}'"),
                    p("stories", index, "dependsOn"),
                );
            }
        }
        K::Nfr => {
            let reqs = a(d, "requirements");
            c.unique(reqs.iter().map(|x| s(x, "id")), "NFR.DUPLICATE_ID", |i| {
                p("requirements", i, "id")
            });
            for (i, r) in reqs.iter().enumerate() {
                let target = f(r, "target");
                if s(r, "unit").trim() == "%" && !(0.0..=100.0).contains(&target) {
                    c.v(
                        "NFR.TARGET_OUT_OF_RANGE",
                        format!(
                            "a percentage target must be 0 to 100, found {}",
                            ecma_number(target)
                        ),
                        p("requirements", i, "target"),
                    );
                }
            }
        }
        K::Components => {
            let comps = a(d, "components");
            let ids = c.unique(
                comps.iter().map(|x| s(x, "id")),
                "COMPONENTS.DUPLICATE_ID",
                |i| p("components", i, "id"),
            );
            c.unique(
                comps.iter().map(|x| s(x, "slug")),
                "COMPONENTS.DUPLICATE_SLUG",
                |i| p("components", i, "slug"),
            );
            for (i, comp) in comps.iter().enumerate() {
                c.unique(
                    a(comp, "interfaces").iter().map(|x| s(x, "name")),
                    "COMPONENTS.DUPLICATE_INTERFACE",
                    |j| p("components", i, "interfaces").idx(j).key("name"),
                );
                let deps = strs(a(comp, "dependsOn"));
                c.refs(&deps, &ids, "COMPONENTS.UNRESOLVED_DEPENDENCY", |j| {
                    p("components", i, "dependsOn").idx(j)
                });
                let id = s(comp, "id");
                if deps.contains(&id) {
                    c.v(
                        "COMPONENTS.SELF_DEPENDENCY",
                        format!("component '{id}' depends on itself"),
                        p("components", i, "dependsOn"),
                    );
                }
            }
        }
        K::Review => {
            let issues = a(d, "issues");
            c.unique(
                issues.iter().map(|x| s(x, "id")),
                "REVIEW.DUPLICATE_ISSUE_ID",
                |i| p("issues", i, "id"),
            );
            if s(d, "verdict") == "approve" {
                for (i, x) in issues.iter().enumerate() {
                    if s(x, "severity") == "blocking" {
                        c.violation(
                            "REVIEW.BLOCKING_ISSUE_APPROVED",
                            "blocking issues forbid approval",
                            p("issues", i, "severity"),
                            false,
                        );
                    }
                }
            }
        }
        K::TriageDecision => {
            let duplicate = s(d, "disposition") == "duplicate";
            if duplicate && !has(d, "duplicateOf") {
                c.v(
                    "TRIAGE.DUPLICATE_REFERENCE_MISSING",
                    "duplicate disposition requires duplicateOf",
                    root().key("duplicateOf"),
                );
            }
            if !duplicate && has(d, "duplicateOf") {
                c.v(
                    "TRIAGE.DUPLICATE_REFERENCE_UNEXPECTED",
                    "duplicateOf is only valid for duplicate disposition",
                    root().key("duplicateOf"),
                );
            }
        }
        K::Diagnosis => {
            let hyps = a(d, "hypotheses");
            c.unique(
                hyps.iter().map(|x| s(x, "id")),
                "DIAGNOSIS.DUPLICATE_HYPOTHESIS_ID",
                |i| p("hypotheses", i, "id"),
            );
            c.contiguous_ranks(hyps, "DIAGNOSIS.RANK_NOT_CONTIGUOUS", "hypotheses");
            for i in 1..hyps.len() {
                if f(&hyps[i], "confidence") > f(&hyps[i - 1], "confidence") {
                    c.v(
                        "DIAGNOSIS.RANKING_UNSTABLE",
                        "confidence must be non-increasing by rank",
                        p("hypotheses", i, "confidence"),
                    );
                }
            }
        }
        K::TestSpec => {
            c.unique(
                a(d, "cases").iter().map(|x| s(x, "id")),
                "TEST_SPEC.DUPLICATE_CASE_ID",
                |i| p("cases", i, "id"),
            );
        }
        K::AcceptanceCriteria => {
            c.unique(
                a(d, "criteria").iter().map(|x| s(x, "id")),
                "ACCEPTANCE.DUPLICATE_CRITERION_ID",
                |i| p("criteria", i, "id"),
            );
        }
        K::BacklogOrdering => {
            let items = a(d, "items");
            let ids = c.unique(
                items.iter().map(|x| s(x, "id")),
                "BACKLOG.DUPLICATE_ITEM_ID",
                |i| p("items", i, "id"),
            );
            // `new Map(items.map((x, i) => [x.id, i]))`: the last occurrence wins.
            let position_of: HashMap<&str, usize> = items
                .iter()
                .enumerate()
                .map(|(i, x)| (s(x, "id"), i))
                .collect();
            for (i, item) in items.iter().enumerate() {
                let pos = f(item, "position");
                if pos != (i + 1) as f64 {
                    c.v(
                        "BACKLOG.POSITION_NOT_CONTIGUOUS",
                        format!("expected position {}, found {}", i + 1, ecma_number(pos)),
                        p("items", i, "position"),
                    );
                }
                let prereqs = strs(a(item, "prerequisites"));
                c.refs(&prereqs, &ids, "BACKLOG.UNRESOLVED_PREREQUISITE", |j| {
                    p("items", i, "prerequisites").idx(j)
                });
                for (j, pre) in prereqs.iter().enumerate() {
                    if position_of.get(pre).is_some_and(|at| *at >= i) {
                        c.v(
                            "BACKLOG.PREREQUISITE_AFTER_DEPENDENT",
                            format!("prerequisite '{pre}' must precede '{}'", s(item, "id")),
                            p("items", i, "prerequisites").idx(j),
                        );
                    }
                }
            }
        }
        K::SprintPlan => {
            let assignments = a(d, "assignments");
            let assigned = c.unique(
                assignments.iter().map(|x| s(x, "taskId")),
                "SPRINT.TASK_ASSIGNED_TWICE",
                |i| p("assignments", i, "taskId"),
            );
            let total = assignments
                .iter()
                .fold(0.0, |sum, x| sum + f(x, "estimateHours"));
            let capacity = f(d, "capacityHours");
            if total > capacity {
                c.v(
                    "SPRINT.OVER_CAPACITY",
                    format!(
                        "estimates total {}h exceed capacity {}h",
                        ecma_number(total),
                        ecma_number(capacity)
                    ),
                    root().key("capacityHours"),
                );
            }
            let carry = a(d, "carryover");
            let mut known = assigned.clone();
            known.extend(carry.iter().map(|x| s(x, "taskId").to_owned()));
            for (i, dep) in a(d, "dependencies").iter().enumerate() {
                let task = s(dep, "taskId");
                if !assigned.contains(task) {
                    c.v(
                        "SPRINT.UNRESOLVED_DEPENDENCY",
                        format!("dependency task '{task}' is not assigned"),
                        p("dependencies", i, "taskId"),
                    );
                }
                let target = s(dep, "dependsOn");
                if !known.contains(target) {
                    c.v(
                        "SPRINT.UNRESOLVED_DEPENDENCY",
                        format!("dependency target '{target}' is unknown"),
                        p("dependencies", i, "dependsOn"),
                    );
                }
            }
            let sprint = s(d, "sprintId");
            for (i, x) in carry.iter().enumerate() {
                if s(x, "fromSprintId") == sprint {
                    c.v(
                        "SPRINT.CARRYOVER_FROM_SELF",
                        "carryover must come from a previous sprint",
                        p("carryover", i, "fromSprintId"),
                    );
                }
            }
        }
        K::TestPlan => {
            let risks = c.unique(
                a(d, "risks").iter().map(|x| s(x, "id")),
                "TEST_PLAN.DUPLICATE_RISK_ID",
                |i| p("risks", i, "id"),
            );
            let cases = a(d, "cases");
            c.unique(
                cases.iter().map(|x| s(x, "id")),
                "TEST_PLAN.DUPLICATE_CASE_ID",
                |i| p("cases", i, "id"),
            );
            for (i, case) in cases.iter().enumerate() {
                for (j, cov) in a(case, "covers").iter().enumerate() {
                    let r = s(cov, "ref");
                    if s(cov, "kind") == "risk" && !risks.contains(r) {
                        c.v(
                            "TEST_PLAN.UNRESOLVED_RISK",
                            format!("unresolved risk '{r}'"),
                            p("cases", i, "covers").idx(j).key("ref"),
                        );
                    }
                }
            }
        }
        K::ThreatModel => {
            let assets = c.unique(
                a(d, "assets").iter().map(|x| s(x, "id")),
                "THREAT_MODEL.DUPLICATE_ASSET_ID",
                |i| p("assets", i, "id"),
            );
            let boundaries = c.unique(
                a(d, "boundaries").iter().map(|x| s(x, "id")),
                "THREAT_MODEL.DUPLICATE_BOUNDARY_ID",
                |i| p("boundaries", i, "id"),
            );
            let threats = a(d, "threats");
            c.unique(
                threats.iter().map(|x| s(x, "id")),
                "THREAT_MODEL.DUPLICATE_THREAT_ID",
                |i| p("threats", i, "id"),
            );
            for (i, t) in threats.iter().enumerate() {
                let asset_refs = strs(a(t, "assetRefs"));
                let boundary_refs = strs(a(t, "boundaryRefs"));
                c.refs(&asset_refs, &assets, "THREAT_MODEL.UNRESOLVED_ASSET", |j| {
                    p("threats", i, "assetRefs").idx(j)
                });
                c.refs(
                    &boundary_refs,
                    &boundaries,
                    "THREAT_MODEL.UNRESOLVED_BOUNDARY",
                    |j| p("threats", i, "boundaryRefs").idx(j),
                );
                if asset_refs.len() + boundary_refs.len() == 0 {
                    c.v(
                        "THREAT_MODEL.THREAT_UNANCHORED",
                        "threat must reference an asset or boundary",
                        root().key("threats").idx(i),
                    );
                }
                if a(t, "mitigations").is_empty() && !has(t, "riskDecision") {
                    c.v(
                        "THREAT_MODEL.UNMITIGATED",
                        "threat needs mitigations or an explicit risk decision",
                        p("threats", i, "mitigations"),
                    );
                }
            }
        }
        K::UxSpec => {
            let screens = c.unique(
                a(d, "screens").iter().map(|x| s(x, "id")),
                "UX_SPEC.DUPLICATE_SCREEN_ID",
                |i| p("screens", i, "id"),
            );
            let flows = a(d, "flows");
            c.unique(
                flows.iter().map(|x| s(x, "id")),
                "UX_SPEC.DUPLICATE_FLOW_ID",
                |i| p("flows", i, "id"),
            );
            for (i, flow) in flows.iter().enumerate() {
                let steps: Vec<&str> = a(flow, "steps").iter().map(|x| s(x, "screenId")).collect();
                c.refs(&steps, &screens, "UX_SPEC.UNKNOWN_SCREEN", |j| {
                    p("flows", i, "steps").idx(j).key("screenId")
                });
            }
            let checks = a(d, "checkableItems");
            c.unique(
                checks.iter().map(|x| s(x, "id")),
                "UX_SPEC.DUPLICATE_CHECK_ID",
                |i| p("checkableItems", i, "id"),
            );
            for (i, check) in checks.iter().enumerate() {
                if has(check, "screenId") {
                    c.refs(
                        &[s(check, "screenId")],
                        &screens,
                        "UX_SPEC.UNKNOWN_SCREEN",
                        |_| p("checkableItems", i, "screenId"),
                    );
                }
            }
        }
        K::Prose => {
            // JavaScript `String.prototype.trim` also strips U+FEFF.
            if s(d, "body")
                .trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}')
                .is_empty()
            {
                c.v(
                    "PROSE.BODY_BLANK",
                    "body must contain non-whitespace content",
                    root().key("body"),
                );
            }
        }
        K::WorkBrief => {
            for (field, subkey) in [
                ("findings", K::Findings),
                ("ambiguity", K::AmbiguityAssessment),
                ("plan", K::Plan),
                ("testSpec", K::TestSpec),
            ] {
                if let Some(part) = d.get(field) {
                    c.out
                        .extend(prefix_violations(field, check_semantics(subkey, part)));
                }
            }
            if let Some(ux) = d.get("ux") {
                c.out
                    .extend(prefix_violations("ux", check_semantics(K::UxSpec, ux)));
            }
            if let (Some(plan), Some(test_spec)) = (d.get("plan"), d.get("testSpec")) {
                let tasks: BTreeSet<String> = a(plan, "tasks")
                    .iter()
                    .map(|t| s(t, "id").to_owned())
                    .filter(|id| !id.is_empty())
                    .collect();
                let refs = ReferenceSets {
                    tasks: Some(tasks),
                    ..ReferenceSets::default()
                };
                c.out.extend(prefix_violations(
                    "testSpec",
                    check_external(K::TestSpec, test_spec, &refs),
                ));
            }
        }
    }
    c.out
}

/// Prefixes each violation's JSON pointer with `/{prefix}`.
/// Checks a design-flow document against the accepted documents it was written from: NFRs
/// and components name only accepted stories (and NFRs), and every story and NFR is served by
/// a component. `inputs` are the run's accepted input bodies by kind; a kind that is not among
/// them is not checked (a body validated on its own).
pub fn cross_check(
    key: DocumentTypeKey,
    d: &Value,
    inputs: &[(DocumentTypeKey, &Value)],
) -> Vec<Violation> {
    use DocumentTypeKey as K;
    let ids_of = |kind: K, list: &str| -> Option<HashSet<String>> {
        inputs.iter().find(|(k, _)| *k == kind).map(|(_, body)| {
            a(body, list)
                .iter()
                .map(|x| s(x, "id").to_owned())
                .collect()
        })
    };
    let stories = ids_of(K::Stories, "stories");
    let nfrs = ids_of(K::Nfr, "requirements");
    let mut c = Ctx { out: Vec::new() };
    let (list, refs): (&str, &[(&str, &Option<HashSet<String>>, &str, &str)]) = match key {
        K::Nfr => (
            "requirements",
            &[("storyIds", &stories, "NFR.UNKNOWN_STORY", "")],
        ),
        K::Components => (
            "components",
            &[
                (
                    "storyIds",
                    &stories,
                    "COMPONENTS.UNKNOWN_STORY",
                    "COMPONENTS.STORY_UNCOVERED",
                ),
                (
                    "nfrIds",
                    &nfrs,
                    "COMPONENTS.UNKNOWN_NFR",
                    "COMPONENTS.NFR_UNCOVERED",
                ),
            ],
        ),
        _ => return Vec::new(),
    };
    let items = a(d, list);
    for (field, known, unknown, uncovered) in refs {
        let Some(known) = known else {
            continue;
        };
        let mut served = HashSet::new();
        for (i, item) in items.iter().enumerate() {
            let named = strs(a(item, field));
            c.refs(&named, known, unknown, |j| p(list, i, field).idx(j));
            served.extend(named.into_iter().map(str::to_owned));
        }
        if !uncovered.is_empty() {
            let mut missing: Vec<&String> = known.difference(&served).collect();
            missing.sort();
            for id in missing {
                c.v(
                    uncovered,
                    format!("'{id}' is served by no component"),
                    root().key(list),
                );
            }
        }
    }
    c.out
}

pub(crate) fn prefix_violations(prefix: &str, vs: Vec<Violation>) -> Vec<Violation> {
    vs.into_iter()
        .map(|mut v| {
            if v.pointer.is_empty() {
                v.pointer = format!("/{prefix}");
            } else if v.pointer.starts_with('/') {
                v.pointer = format!("/{prefix}{}", v.pointer);
            } else {
                v.pointer = format!("/{prefix}/{}", v.pointer);
            }
            v
        })
        .collect()
}

/// Caller-supplied reference checks (`external-refs.ts`).
pub fn check_external(key: DocumentTypeKey, d: &Value, refs: &ReferenceSets) -> Vec<Violation> {
    let unresolved = |code: &str, at: Pointer, r: &str| {
        Violation::new(
            code,
            at.render(),
            format!("unresolved reference '{r}'"),
            true,
        )
    };
    let mut out = Vec::new();
    match key {
        DocumentTypeKey::Review => {
            if let Some(subjects) = &refs.subjects {
                let subject = d.get("subject").unwrap_or(&Value::Null);
                let k = format!(
                    "{}:{}@{}",
                    s(subject, "kind"),
                    s(subject, "id"),
                    s(subject, "revision")
                );
                if !subjects.contains(&k) {
                    out.push(unresolved(
                        "REVIEW.UNRESOLVED_SUBJECT",
                        root().key("subject"),
                        &k,
                    ));
                }
            }
        }
        DocumentTypeKey::TestSpec => {
            if let Some(tasks) = &refs.tasks {
                for (i, case) in a(d, "cases").iter().enumerate() {
                    let t = s(case, "taskId");
                    if !tasks.contains(t) {
                        out.push(unresolved(
                            "TEST_SPEC.UNKNOWN_TASK",
                            p("cases", i, "taskId"),
                            t,
                        ));
                    }
                }
            }
        }
        DocumentTypeKey::AcceptanceCriteria => {
            if let Some(reqs) = &refs.requirements {
                for (i, crit) in a(d, "criteria").iter().enumerate() {
                    let r = s(crit, "requirementRef");
                    if !reqs.contains(r) {
                        out.push(unresolved(
                            "ACCEPTANCE.UNKNOWN_REQUIREMENT",
                            p("criteria", i, "requirementRef"),
                            r,
                        ));
                    }
                }
            }
        }
        DocumentTypeKey::TestPlan => {
            if let Some(criteria) = &refs.criteria {
                for (i, case) in a(d, "cases").iter().enumerate() {
                    for (j, cov) in a(case, "covers").iter().enumerate() {
                        let r = s(cov, "ref");
                        if s(cov, "kind") == "criterion" && !criteria.contains(r) {
                            out.push(unresolved(
                                "TEST_PLAN.UNKNOWN_CRITERION",
                                p("cases", i, "covers").idx(j).key("ref"),
                                r,
                            ));
                        }
                    }
                }
            }
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod settle_rankings_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn findings_out_of_score_order_are_sorted_and_ranked_again() {
        let body = json!({"findings": {"findings": [
            {"id": "a", "rank": 1, "score": 0.6},
            {"id": "b", "rank": 2, "score": 0.9},
            {"id": "c", "rank": 3, "score": 0.6},
        ]}});
        let settled = settle_rankings(DocumentTypeKey::WorkBrief, body);
        let ids: Vec<(&str, u64)> = settled["findings"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| (x["id"].as_str().unwrap(), x["rank"].as_u64().unwrap()))
            .collect();
        assert_eq!(ids, [("b", 1), ("a", 2), ("c", 3)]);
        assert!(
            check_semantics(DocumentTypeKey::Findings, &settled["findings"])
                .iter()
                .all(|v| v.code != "FINDINGS.RANKING_UNSTABLE")
        );
    }

    #[test]
    fn a_list_tamma_cannot_settle_is_left_as_it_was() {
        // Ranks that do not run 1, 2, 3…: the model is asked to fix them.
        let gaps = json!({"findings": [
            {"id": "a", "rank": 1, "score": 0.2},
            {"id": "b", "rank": 3, "score": 0.9},
        ]});
        assert_eq!(
            settle_rankings(DocumentTypeKey::Findings, gaps.clone()),
            gaps
        );
        // A finding with no number score.
        let unscored = json!({"findings": [
            {"id": "a", "rank": 1, "score": 0.2},
            {"id": "b", "rank": 2},
        ]});
        assert_eq!(
            settle_rankings(DocumentTypeKey::Findings, unscored.clone()),
            unscored
        );
        // Another document type.
        let plan = json!({"findings": [{"rank": 1, "score": 0.1}, {"rank": 2, "score": 0.9}]});
        assert_eq!(settle_rankings(DocumentTypeKey::Plan, plan.clone()), plan);
    }
}
