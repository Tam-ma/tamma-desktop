//! Local review-progress tracking for Brain catalog flows (Q-D3).
//!
//! Compares a review stage's findings against Desktop's own earlier review rounds for the same
//! `(run_id, stage_id)` using [`crate::devruns::review_loop::judge`] and reports one closed
//! outcome: `"approved"`, `"progress"`, or `"stuck"`. Finding text and local loop memory stay
//! strictly on this device; only the closed verdict crosses the wire.

use std::collections::BTreeMap;

use crate::devruns::receipt::read_review_issues;
use crate::devruns::review_loop::{judge, ReviewLoop, Verdict, DEFAULT_MAX_ROUNDS};
use crate::engine::WorkflowRow;
use crate::error::Result;
use crate::inputs;
use crate::Workflows;

const SCOPE: &str = "cloud.review_progress";
/// Maximum `(run_id, stage_id)` review-loop entries kept per workflow row.
const MAX_TRACKED_STAGES: usize = 64;

/// Closed review-progress outcome reported for a catalog review stage (Q-D3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogReviewProgress {
    Approved,
    Progress,
    Stuck,
}

impl CatalogReviewProgress {
    pub const fn as_str(self) -> &'static str {
        match self {
            CatalogReviewProgress::Approved => "approved",
            CatalogReviewProgress::Progress => "progress",
            CatalogReviewProgress::Stuck => "stuck",
        }
    }
}

/// Extracts unique major/security finding ids from a reviewer's JSON reply using the shared
/// [`read_review_issues`] parser. Returns `None` when the reply provides no structured major or
/// security finding ids (which [`judge`] treats as `NO_IDS`: first round `TryDifferent` ->
/// `progress`, consecutive round `Stuck` -> `stuck`, preventing an infinite no-finding loop).
pub fn extract_blocking_finding_ids(output: &[u8]) -> Option<Vec<String>> {
    let doc = parse_json_payload(output)?;
    let issues =
        read_review_issues(&doc["review_issues"]).or_else(|| read_review_issues(&doc["issues"]))?;
    let mut ids = Vec::new();
    for issue in issues {
        if (issue.is_blocking() || issue.is_major()) && !ids.contains(&issue.id) {
            ids.push(issue.id);
        }
    }
    (!ids.is_empty()).then_some(ids)
}

fn parse_json_payload(bytes: &[u8]) -> Option<serde_json::Value> {
    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(bytes) {
        if v.is_object() {
            return Some(v);
        }
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let trimmed = text.trim();
    if let Some(start) = trimmed.rfind("```json") {
        let after = &trimmed[start + "```json".len()..];
        if let Some(end) = after.find("```") {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(after[..end].trim()) {
                if v.is_object() {
                    return Some(v);
                }
            }
        }
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<serde_json::Value>(&trimmed[start..=end])
        .ok()
        .filter(serde_json::Value::is_object)
}

fn stage_key(run_id: &str, stage_id: &str) -> String {
    format!("{run_id}\0{stage_id}")
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct TrackedReviewLoop {
    #[serde(default)]
    seq: u64,
    state: ReviewLoop,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct ReviewProgressStore {
    #[serde(default)]
    next_seq: u64,
    #[serde(default)]
    entries: BTreeMap<String, TrackedReviewLoop>,
}

impl Workflows {
    /// Compares one review round of `(run_id, stage_id)` on `wf` against earlier rounds stored
    /// locally on this computer and returns `approved`, `progress`, or `stuck`.
    ///
    /// Strictly scoped by `(wf.workflow_id, run_id, stage_id)` so a separate run or stage never
    /// shares loop history. Approval resets the stage's loop state.
    #[allow(clippy::too_many_arguments)]
    pub fn judge_catalog_review_round(
        &self,
        wf: &WorkflowRow,
        run_id: &str,
        stage_id: &str,
        approved: bool,
        blocking_ids: Option<&[String]>,
        tests_green: bool,
        tests_total: Option<u32>,
        change_sha256: Option<&str>,
    ) -> Result<CatalogReviewProgress> {
        if run_id.is_empty() || stage_id.is_empty() {
            return Ok(if approved {
                CatalogReviewProgress::Approved
            } else {
                CatalogReviewProgress::Progress
            });
        }
        let key = stage_key(run_id, stage_id);
        self.tx(|tx| {
            let mut store: ReviewProgressStore = inputs::kept(tx, SCOPE, &wf.workflow_id)?
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            if approved {
                if store.entries.remove(&key).is_some() {
                    inputs::keep(tx, SCOPE, &wf.workflow_id, &serde_json::to_value(&store)?)?;
                }
                return Ok(CatalogReviewProgress::Approved);
            }
            let prev = store.entries.get(&key).map(|t| &t.state);
            let (verdict, next_loop) = judge(
                prev,
                blocking_ids,
                tests_green,
                tests_total,
                change_sha256,
                DEFAULT_MAX_ROUNDS,
            );
            store.next_seq = store.next_seq.saturating_add(1);
            let seq = store.next_seq;
            store.entries.insert(
                key.clone(),
                TrackedReviewLoop {
                    seq,
                    state: next_loop,
                },
            );
            while store.entries.len() > MAX_TRACKED_STAGES {
                let oldest = store
                    .entries
                    .iter()
                    .filter(|(k, _)| *k != &key)
                    .min_by_key(|(_, v)| v.seq)
                    .map(|(k, _)| k.clone());
                let Some(evict_key) = oldest else {
                    break;
                };
                store.entries.remove(&evict_key);
            }
            inputs::keep(tx, SCOPE, &wf.workflow_id, &serde_json::to_value(&store)?)?;
            Ok(match verdict {
                Verdict::Progress | Verdict::TryDifferent => CatalogReviewProgress::Progress,
                Verdict::Stuck | Verdict::CapReached => CatalogReviewProgress::Stuck,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WorkflowsConfig;
    use std::sync::Arc;

    fn test_world() -> (tempfile::TempDir, Workflows, WorkflowRow) {
        let dir = tempfile::tempdir().unwrap();
        let w = Workflows::open(
            WorkflowsConfig::new(
                dir.path().into(),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            ),
            Arc::new(|_| Ok(())),
        )
        .unwrap();
        let wf = WorkflowRow {
            workflow_id: "wf-review-progress".into(),
            definition_id: crate::cloud_inputs::DEFINITION.into(),
            definition_version: 1,
            issue_id: "#77".into(),
            project_id: "proj-1".into(),
            correlation_id: "corr-77".into(),
            status: "running".into(),
            stage_index: 0,
            generation: 1,
            dry_run: false,
            params: serde_json::json!({}),
            graph: Vec::new(),
            accepted: BTreeMap::new(),
            outputs: serde_json::Map::new(),
            escalation: None,
            occurrence_id: None,
            created_at: "2026-01-01T00:00:00Z".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
        };
        (dir, w, wf)
    }

    #[test]
    fn catalog_review_progress_tracks_rounds_per_run_and_stage_until_approved_or_stuck() {
        let (_dir, w, wf) = test_world();

        // Round 1: initial blocking finding -> progress.
        let r1 = w
            .judge_catalog_review_round(
                &wf,
                "run-1",
                "review",
                false,
                Some(&["null_deref".into()]),
                true,
                Some(10),
                Some("sha-1"),
            )
            .unwrap();
        assert_eq!(r1, CatalogReviewProgress::Progress);

        // Round 2: old finding resolved, new finding appears -> progress.
        let r2 = w
            .judge_catalog_review_round(
                &wf,
                "run-1",
                "review",
                false,
                Some(&["missing_guard".into()]),
                true,
                Some(11),
                Some("sha-2"),
            )
            .unwrap();
        assert_eq!(r2, CatalogReviewProgress::Progress);

        // Round 3: earlier finding comes back -> strike 1 (try different -> still progress).
        let r3 = w
            .judge_catalog_review_round(
                &wf,
                "run-1",
                "review",
                false,
                Some(&["null_deref".into()]),
                true,
                Some(11),
                Some("sha-3"),
            )
            .unwrap();
        assert_eq!(r3, CatalogReviewProgress::Progress);

        // Round 4: finding repeats again -> strike 2 -> stuck!
        let r4 = w
            .judge_catalog_review_round(
                &wf,
                "run-1",
                "review",
                false,
                Some(&["null_deref".into()]),
                true,
                Some(11),
                Some("sha-4"),
            )
            .unwrap();
        assert_eq!(r4, CatalogReviewProgress::Stuck);

        // Different run_id or stage_id starts fresh (no cross-contamination).
        let other_run = w
            .judge_catalog_review_round(
                &wf,
                "run-2",
                "review",
                false,
                Some(&["null_deref".into()]),
                true,
                Some(10),
                Some("sha-1"),
            )
            .unwrap();
        assert_eq!(other_run, CatalogReviewProgress::Progress);

        // Approval returns `approved` and resets the stage's loop history.
        let ok = w
            .judge_catalog_review_round(&wf, "run-1", "review", true, None, true, None, None)
            .unwrap();
        assert_eq!(ok, CatalogReviewProgress::Approved);
        let after_reset = w
            .judge_catalog_review_round(
                &wf,
                "run-1",
                "review",
                false,
                Some(&["null_deref".into()]),
                true,
                Some(10),
                Some("sha-5"),
            )
            .unwrap();
        assert_eq!(after_reset, CatalogReviewProgress::Progress);
    }

    #[test]
    fn extract_blocking_finding_ids_parses_structured_reviews_and_ignores_minor_only() {
        let body = br#"Review notes:
```json
{
  "verdict": "request_changes",
  "review_issues": [
    {"id": "race_cond", "severity": "critical", "category": "concurrency"},
    {"id": "typo_doc", "severity": "minor", "category": "docs"},
    {"id": "race_cond", "severity": "major", "category": "concurrency"}
  ]
}
```"#;
        assert_eq!(
            extract_blocking_finding_ids(body),
            Some(vec!["race_cond".to_owned()])
        );
        let minor_only = br#"{"verdict":"request_changes","review_issues":[{"id":"typo","severity":"minor","category":"docs"}]}"#;
        assert_eq!(extract_blocking_finding_ids(minor_only), None);
        assert_eq!(extract_blocking_finding_ids(b"plain prose only"), None);
    }

    #[test]
    fn capacity_eviction_removes_oldest_entry_and_never_self_evicts_lexicographically_first_key() {
        let (_dir, w, wf) = test_world();
        // Fill the store to `MAX_TRACKED_STAGES` with keys sorting AFTER `"000-lex-first"`.
        for idx in 0..MAX_TRACKED_STAGES {
            let run_id = format!("zzz-run-{idx:03}");
            let r = w
                .judge_catalog_review_round(
                    &wf,
                    &run_id,
                    "review",
                    false,
                    Some(&["f1".into()]),
                    true,
                    None,
                    None,
                )
                .unwrap();
            assert_eq!(r, CatalogReviewProgress::Progress);
        }
        // Now judge consecutive no-ID rounds on `"000-lex-first"`: it must preserve its own
        // history (evicting oldest `zzz-run-000`, never itself) and hit `Stuck` on round 2.
        let r1 = w
            .judge_catalog_review_round(
                &wf,
                "000-lex-first",
                "review",
                false,
                None,
                true,
                None,
                None,
            )
            .unwrap();
        assert_eq!(r1, CatalogReviewProgress::Progress);
        let r2 = w
            .judge_catalog_review_round(
                &wf,
                "000-lex-first",
                "review",
                false,
                None,
                true,
                None,
                None,
            )
            .unwrap();
        assert_eq!(r2, CatalogReviewProgress::Stuck);
    }
}
