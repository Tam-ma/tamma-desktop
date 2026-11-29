//! Workflow definition compiler: typed DAG edges, role / document / action references and the
//! ADR-D7 rule that agent turns never dispatch to a CI runner.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde_json::Value;
use tamma_workflows::documents::DocumentTypeKey;

use super::Diagnostic;

const KINDS: &[&str] = &[
    "produce",
    "review",
    "implement",
    "effect",
    "accept",
    "panel",
];

fn is_stage_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn role_resolves(catalog: &Value, role: &str) -> bool {
    catalog["roles"].get(role).is_some()
        || catalog["config"]["aliases"]
            .get(role)
            .and_then(Value::as_str)
            .is_some_and(|to| catalog["roles"].get(to).is_some())
}

/// `true` for an action that would hand an agent turn to a remote CI runner.
pub fn is_ci_agent_dispatch(action: &str) -> bool {
    action.starts_with("effect:ci.dispatch") || action.starts_with("effect:ci.agent")
}

/// Validates one workflow definition against the merged catalog.
pub fn validate_workflow(id: &str, def: &Value, catalog: &Value) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let base = format!("workflows.{id}");
    if def["id"].as_str() != Some(id) {
        out.push(Diagnostic::error(
            "CONFIG.INVALID_WORKFLOW",
            format!("{base}.id"),
            "workflow `id` must match its catalog key",
        ));
    }
    if !def["version"].as_u64().is_some_and(|v| v >= 1) {
        out.push(Diagnostic::error(
            "CONFIG.INVALID_WORKFLOW",
            format!("{base}.version"),
            "version must be a positive integer",
        ));
    }
    let Some(stages) = def["stages"]
        .as_array()
        .filter(|s| !s.is_empty() && s.len() <= 64)
    else {
        out.push(Diagnostic::error(
            "CONFIG.INVALID_WORKFLOW",
            format!("{base}.stages"),
            "a workflow needs 1-64 stages",
        ));
        return out;
    };
    let mut ids: BTreeMap<String, usize> = BTreeMap::new();
    for (i, s) in stages.iter().enumerate() {
        let p = format!("{base}.stages[{i}]");
        let Some(sid) = s["id"].as_str().filter(|x| is_stage_id(x)) else {
            out.push(Diagnostic::error(
                "CONFIG.INVALID_WORKFLOW",
                format!("{p}.id"),
                "stage ids are lowercase [a-z0-9_-]",
            ));
            continue;
        };
        if ids.insert(sid.to_owned(), i).is_some() {
            out.push(Diagnostic::error(
                "CONFIG.INVALID_WORKFLOW",
                format!("{p}.id"),
                format!("duplicate stage `{sid}`"),
            ));
        }
    }
    let mut edges: Vec<(usize, usize)> = Vec::new();
    for (i, s) in stages.iter().enumerate() {
        let p = format!("{base}.stages[{i}]");
        let kind = s["kind"].as_str().unwrap_or("");
        if !KINDS.contains(&kind) {
            out.push(Diagnostic::error(
                "CONFIG.INVALID_WORKFLOW",
                format!("{p}.kind"),
                "kind must be produce, review, implement, effect, accept or panel",
            ));
        }
        if s["runner"]
            .as_str()
            .is_some_and(|r| r.eq_ignore_ascii_case("ci"))
        {
            out.push(Diagnostic::error(
                "DELEGATION.CI_DISPATCH_FORBIDDEN",
                format!("{p}.runner"),
                "agent turns launch locally through tammad (ADR-D7); CI runners only validate pushed PRs",
            ));
        }
        if matches!(kind, "produce" | "review" | "implement" | "panel") {
            match s["role"].as_str() {
                Some(r) if role_resolves(catalog, r) => {}
                Some(r) => out.push(Diagnostic::error(
                    "CONFIG.UNRESOLVED_REFERENCE",
                    format!("{p}.role"),
                    format!("role `{r}` is not defined (and is not a legacy alias)"),
                )),
                None => out.push(Diagnostic::error(
                    "CONFIG.INVALID_WORKFLOW",
                    format!("{p}.role"),
                    "this stage needs a role",
                )),
            }
        }
        if matches!(kind, "produce" | "review" | "panel") {
            match s["document"].as_str() {
                Some(d) if DocumentTypeKey::parse(d).is_ok() => {
                    if kind != "produce" && d != "review" {
                        out.push(Diagnostic::error(
                            "CONFIG.INVALID_WORKFLOW",
                            format!("{p}.document"),
                            "review and panel stages produce a `review` document",
                        ));
                    }
                }
                Some(d) => out.push(Diagnostic::error(
                    "CONFIG.UNKNOWN_DOCUMENT_TYPE",
                    format!("{p}.document"),
                    format!("`{d}` is not one of the 17 canonical document types"),
                )),
                None => out.push(Diagnostic::error(
                    "CONFIG.INVALID_WORKFLOW",
                    format!("{p}.document"),
                    "this stage needs a document type",
                )),
            }
        }
        if matches!(kind, "effect" | "accept") {
            match s["action"].as_str() {
                Some(a) if is_ci_agent_dispatch(a) => out.push(Diagnostic::error(
                    "DELEGATION.CI_DISPATCH_FORBIDDEN",
                    format!("{p}.action"),
                    "agent turns are never dispatched to CI runners (ADR-D7)",
                )),
                Some(a) if tamma_workflows::governance::is_action_key(a) => {}
                _ => out.push(Diagnostic::error(
                    "CONFIG.INVALID_WORKFLOW",
                    format!("{p}.action"),
                    "effect and accept stages need a well-formed Action Catalog key",
                )),
            }
        }
        if kind == "implement" {
            if let Some(iso) = s["isolation"].as_str() {
                if !matches!(iso, "worktree" | "shared" | "scratch") {
                    out.push(Diagnostic::error(
                        "CONFIG.INVALID_WORKFLOW",
                        format!("{p}.isolation"),
                        "isolation must be worktree, shared or scratch",
                    ));
                }
            }
        }
        if kind == "panel" {
            let n = s["members"].as_u64().unwrap_or(2);
            if !(2..=3).contains(&n) {
                out.push(Diagnostic::error(
                    "CONFIG.INVALID_WORKFLOW",
                    format!("{p}.members"),
                    "a review panel has 2 or 3 members",
                ));
            }
        }
        if let Some(f) = s.get("fan_out") {
            if !f.as_u64().is_some_and(|n| (1..=8).contains(&n)) {
                out.push(Diagnostic::error(
                    "CONFIG.INVALID_WORKFLOW",
                    format!("{p}.fan_out"),
                    "fan_out must be 1-8",
                ));
            }
        }
        if let Some(deps) = s["depends_on"].as_array() {
            for d in deps {
                match d.as_str().and_then(|d| ids.get(d)) {
                    Some(&j) => edges.push((j, i)),
                    None => out.push(Diagnostic::error(
                        "CONFIG.INVALID_WORKFLOW",
                        format!("{p}.depends_on"),
                        format!("unknown dependency {d}"),
                    )),
                }
            }
        }
    }
    // Kahn: every stage must be reachable in a topological order.
    let n = stages.len();
    let mut indeg = vec![0usize; n];
    for &(_, to) in &edges {
        indeg[to] += 1;
    }
    let mut q: VecDeque<usize> = (0..n).filter(|&i| indeg[i] == 0).collect();
    let mut seen = BTreeSet::new();
    while let Some(i) = q.pop_front() {
        seen.insert(i);
        for &(from, to) in &edges {
            if from == i {
                indeg[to] -= 1;
                if indeg[to] == 0 {
                    q.push_back(to);
                }
            }
        }
    }
    if seen.len() != n {
        out.push(Diagnostic::error(
            "CONFIG.INVALID_WORKFLOW",
            format!("{base}.stages"),
            "stage dependencies form a cycle",
        ));
    }
    out
}
