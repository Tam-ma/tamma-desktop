//! A run's evidence folder: what Tamma measured on this computer for the run, as files its
//! agents can read and never write. It holds the test and lint output Tamma ran itself, the
//! coding and debug runs' reports and test output, and the done checks' evidence (#276/#283).
//!
//! The folder is `TAMMA_HOME/workflows/runs/<workflow id>/evidence`. Every turn of the run gets
//! it as a read root ([`tamma_providers::approvals::ReadPolicy::read_roots`]): a read there is
//! the run's own, a write there is refused, and another run's folder or the rest of Tamma's
//! data stays out of reach. The workflow store stays the source of truth: the folder is
//! rewritten from it before each turn, so an edit there changes nothing Tamma decides.
//!
//! Nothing here leaves the computer. Events and logs never name the folder or its files.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::Value;

use crate::engine::WorkflowRow;
use crate::error::Result;
use crate::Workflows;

/// Most bytes of one file.
const MAX_FILE: usize = 256 * 1024;
/// Most files in the folder.
const MAX_FILES: usize = 256;
/// The subfolder the Tamma AI executor writes as it runs; a refresh keeps it.
const LIVE: &str = "live";

const README: &str = "Tamma's own records for this run, read only. Tamma rewrites this folder from its store before each step, so editing it changes nothing.\n\nchecks/       the test and lint output Tamma ran itself, by stage\nlive/         the checks Tamma ran in a Tamma AI step\ndevruns/      the coding and debug runs: their reports and last test output\ndone-evidence.json  what the done checks measured (the run is not done until they pass)\n";

/// The run's evidence folder, or `None` for an id that is not a plain id.
pub(crate) fn dir(workflows_dir: &Path, workflow_id: &str) -> Option<PathBuf> {
    plain(workflow_id).then(|| {
        workflows_dir
            .join("runs")
            .join(workflow_id)
            .join("evidence")
    })
}

fn plain(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && !id.starts_with('-')
}

/// A file name part made of `[A-Za-z0-9_.-]` only.
fn part(s: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let out = out.trim_matches('.').to_owned();
    if out.is_empty() {
        "_".into()
    } else {
        out.chars().take(64).collect()
    }
}

fn cut(text: &str) -> String {
    if text.len() <= MAX_FILE {
        return text.to_owned();
    }
    let mut end = MAX_FILE;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…[cut]", &text[..end])
}

/// A command Tamma ran, as stored: an object with its output tail and exit code.
fn command_text(v: &Value) -> Option<String> {
    let tail = v.get("output_tail")?.as_str()?;
    if v.get("exit_code").is_none() && v.get("timed_out").is_none() {
        return None;
    }
    let code = v["exit_code"]
        .as_i64()
        .map_or_else(|| "none".to_owned(), |c| c.to_string());
    let timed_out = v["timed_out"].as_bool().unwrap_or(false);
    Some(format!(
        "exit code: {code}\ntimed out: {timed_out}\n\n{tail}"
    ))
}

/// Every command output in a stage's output, named by where it sits (`implement-lint`).
fn commands_in(name: &str, v: &Value, depth: u8, out: &mut BTreeMap<String, String>) {
    if let Some(text) = command_text(v) {
        out.insert(format!("checks/{name}.txt"), text);
    }
    if depth == 0 {
        return;
    }
    match v {
        Value::Object(m) => {
            for (k, child) in m {
                commands_in(&format!("{name}-{}", part(k)), child, depth - 1, out);
            }
        }
        Value::Array(items) => {
            for (i, child) in items.iter().enumerate().take(32) {
                commands_in(&format!("{name}-{i}"), child, depth - 1, out);
            }
        }
        _ => {}
    }
}

/// What the folder holds for a run, by path inside it.
fn files_of(conn: &Connection, wf: &WorkflowRow) -> Result<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    files.insert("README.txt".to_owned(), README.to_owned());
    for (stage, v) in &wf.outputs {
        if stage == "done_evidence" {
            continue;
        }
        commands_in(&part(stage), v, 3, &mut files);
    }
    if let Some(done) = wf.outputs.get("done_evidence").filter(|d| !d.is_null()) {
        files.insert(
            "done-evidence.json".to_owned(),
            serde_json::to_string_pretty(done)?,
        );
    }
    let mut stmt = conn.prepare(
        "SELECT run_id FROM dev_runs WHERE work_workflow_id = ?1 ORDER BY started_at_ms, run_id",
    )?;
    let runs = stmt
        .query_map([&wf.workflow_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for run in runs.iter().filter(|r| plain(r)) {
        let base = format!("devruns/{run}");
        if let Ok(data) = crate::devruns::store::data(conn, run) {
            if let Some(out) = data.facts.last_test_output.filter(|t| !t.trim().is_empty()) {
                files.insert(format!("{base}/last-test-output.txt"), out);
            }
        }
        for (i, doc) in crate::devruns::store::docs(conn, run)?.iter().enumerate() {
            files.insert(
                format!(
                    "{base}/{:02}-{}-{}.md",
                    i + 1,
                    part(&doc.stage),
                    part(&doc.kind)
                ),
                doc.body.clone(),
            );
        }
    }
    Ok(files
        .into_iter()
        .take(MAX_FILES)
        .map(|(k, v)| (k, cut(&v)))
        .collect())
}

/// Every file under `dir`, as paths relative to it (`/`-separated).
fn existing(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), String::new())];
    while let Some((at, rel)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&at) else {
            continue;
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let rel = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push((e.path(), rel)),
                Ok(_) => out.push(rel),
                Err(_) => {}
            }
        }
    }
    out
}

/// Writes `files` into `dir` and removes what else is there (but the live subfolder).
fn write_folder(dir: &Path, files: &BTreeMap<String, String>) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for rel in existing(dir) {
        if !files.contains_key(&rel) && !rel.starts_with(&format!("{LIVE}/")) {
            std::fs::remove_file(dir.join(&rel))?;
        }
    }
    for (rel, text) in files {
        let path = dir.join(rel);
        if std::fs::read(&path).ok().as_deref() == Some(text.as_bytes()) {
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, text)?;
    }
    Ok(())
}

/// The run's commits a reviewer may name to git: its base and the changes under review.
pub fn revisions(wf: &WorkflowRow, base: Option<&str>) -> Vec<String> {
    let hex = |s: &str| (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit());
    let mut out: Vec<String> = base.into_iter().map(str::to_owned).collect();
    for v in wf.outputs.values() {
        for key in ["base_oid", "head"] {
            if let Some(s) = v[key].as_str() {
                out.push(s.to_owned());
            }
        }
    }
    out.retain(|s| hex(s));
    out.sort();
    out.dedup();
    out
}

/// What a turn is told about the run's records (`None` without a folder).
pub fn note(policy: &tamma_providers::approvals::ReadPolicy) -> Option<String> {
    let dir = policy.read_roots.first()?;
    Some(format!(
        "Tamma's own records for this run are in {} (read only): the test and lint output Tamma ran itself, the coding and debug reports, and the done checks' evidence. Read them with your file-read tool, or with cat, ls, head, tail or grep. They are what Tamma measured, not what a step reported.",
        dir.display()
    ))
}

impl Workflows {
    /// The run's evidence folder, rewritten from the store now. `None` when it cannot be
    /// written (the turn then runs without it).
    pub fn refresh_evidence(&self, wf: &WorkflowRow) -> Option<PathBuf> {
        let dir = dir(&self.cfg.dir, &wf.workflow_id)?;
        let files = self.read(|c| files_of(c, wf)).ok()?;
        write_folder(&dir, &files).ok()?;
        Some(dir)
    }

    /// A run's evidence folder by its id, rewritten from the store now.
    pub fn run_evidence(&self, workflow_id: &str) -> Option<PathBuf> {
        let wf = self
            .read(|c| crate::engine::load_workflow(c, workflow_id))
            .ok()?;
        self.refresh_evidence(&wf)
    }

    /// Keeps one output Tamma measured during a Tamma AI step (`live/<name>.txt`), for the
    /// later steps of the run to read.
    pub fn keep_live_evidence(&self, wf: &WorkflowRow, name: &str, text: &str) -> Option<PathBuf> {
        let dir = dir(&self.cfg.dir, &wf.workflow_id)?;
        let path = dir.join(LIVE).join(format!("{}.txt", part(name)));
        std::fs::create_dir_all(path.parent()?).ok()?;
        std::fs::write(&path, cut(text)).ok()?;
        Some(dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_plain_ids_get_a_folder() {
        let home = Path::new("/srv/tamma/workflows");
        assert_eq!(
            dir(home, "wf-01a2_b"),
            Some(home.join("runs/wf-01a2_b/evidence"))
        );
        for bad in ["", "../x", "a/b", "-x", "a b", "wf.1"] {
            assert_eq!(dir(home, bad), None, "{bad}");
        }
    }

    #[test]
    fn command_outputs_are_found_by_shape() {
        let mut out = BTreeMap::new();
        let implement = json!({
            "exit_code": 1, "timed_out": false, "output_tail": "1 failed",
            "test": {"exit_code": 1, "timed_out": false, "output_tail": "1 failed"},
            "lint": {"exit_code": 0, "timed_out": false, "output_tail": "clean"},
            "summary": "not a command",
        });
        commands_in("implement", &implement, 3, &mut out);
        assert_eq!(
            out.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "checks/implement-lint.txt",
                "checks/implement-test.txt",
                "checks/implement.txt"
            ]
        );
        assert!(out["checks/implement-lint.txt"].starts_with("exit code: 0\n"));
        assert!(out["checks/implement-test.txt"].ends_with("\n\n1 failed"));
    }

    #[test]
    fn a_rewrite_removes_stale_files_but_keeps_live_ones() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("evidence");
        let mut files = BTreeMap::new();
        files.insert("checks/a.txt".to_owned(), "a".to_owned());
        files.insert("checks/b.txt".to_owned(), "b".to_owned());
        write_folder(&dir, &files).unwrap();
        std::fs::create_dir_all(dir.join(LIVE)).unwrap();
        std::fs::write(dir.join(LIVE).join("checks.txt"), "live").unwrap();
        // An edit there is overwritten by the next refresh.
        std::fs::write(dir.join("checks/a.txt"), "forged").unwrap();
        files.remove("checks/b.txt");
        write_folder(&dir, &files).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("checks/a.txt")).unwrap(),
            "a"
        );
        assert!(!dir.join("checks/b.txt").exists());
        assert!(dir.join(LIVE).join("checks.txt").exists());
    }
}
