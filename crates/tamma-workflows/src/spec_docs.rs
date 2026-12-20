//! The spec flow's repository files: the accepted epic and stories, rendered as Markdown and
//! committed in the run's own managed worktree (never the person's checkout), then delivered
//! by the same governed push / pull request / merge steps as a coding run.
//!
//! Where the files go follows the project, in this order:
//! 1. `.tamma/config.json` `docs.epics` / `docs.stories` (relative folders);
//! 2. an explicit line in `AGENTS.md` or `CLAUDE.md`: `epics folder: <path>` or
//!    `stories folder: <path>` (prose that merely mentions a folder never counts);
//! 3. `doc/` when the project has one and no `docs/`;
//! 4. `docs/epics` and `docs/stories`.
//!
//! A configured or declared folder is used only when it is a plain relative path outside every
//! dot-folder (`.git`, `.github`, `.tamma`, …) with no device name
//! ([`crate::repo_files::safe_relative`]); otherwise the default applies.
//!
//! The epic is `<epics>/<epic>.md`; story `n` (1-based, in the accepted order) is
//! `<stories>/<epic>-<n>-<story>.md`. Slugs are checked by the document contract
//! (`[a-z0-9]+(-[a-z0-9]+)*`, never a device name), so a file name never leaves its folder.
//!
//! Files are written through [`crate::repo_files::write_doc_files`], all or nothing: every path is
//! checked first, and none is written unless all pass. Never through a link, never outside the
//! worktree, never over a file Tamma did not write. A re-run of the spec for the same epic
//! replaces a file only when it is still exactly what a docs step wrote (each file's SHA-256
//! is recorded in that step's output as it lands); a file someone changed or wrote by hand
//! stops the step with `DOCS.FILE_EXISTS` before anything is written.
//!
//! Each folder and file the step creates is recorded as it lands
//! (`WORKFLOW.DOCS.PATH_WRITTEN`). If the step fails, it rolls back what it wrote (files, then
//! the folders it made, and the old bytes of a file it replaced) and records one
//! `WORKFLOW.DOCS.ROLLED_BACK` naming every path, so its worktree is as it found it and a
//! retry starts clean. A failure after every file is written (the commit's secret guard, the
//! snapshot, the commit) records `WORKFLOW.SPEC_DOCS.WRITTEN` (`committed: false`) first.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{json, Value};

use crate::docs::require_document;
use crate::engine::{Step, WorkflowRow};
use crate::error::{Result, WorkflowError};
use crate::Workflows;

/// The stage that writes the files (its output is what the delivery steps push).
pub const STAGE_ID: &str = "docs";
/// The governed action: the step commits model-written (reviewed and accepted) text on the
/// run's branch, so it is a repository commit (`repo.commit`), asked at that level.
/// Emitted once the epic and story files are committed.
pub const WRITTEN_EVENT: &str = "WORKFLOW.SPEC_DOCS.WRITTEN";
pub const ACTION_KEY: &str = crate::git_commit_push::COMMIT_KEY;

/// Where the spec flow writes its files, relative to the repository root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocsLayout {
    pub epics: String,
    pub stories: String,
}

/// A folder Tamma may write documents' files into (see the module docs).
fn relative_folder(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    (trimmed.len() <= 256 && crate::repo_files::safe_relative(trimmed)).then(|| trimmed.to_owned())
}

/// The folder a conventions file declares for `kind` (`epics` or `stories`) on a line of its
/// own: `epics folder: docs/product/epics` (a list marker and backticks are allowed).
fn named_folder(text: &str, kind: &str) -> Option<String> {
    static FOLDER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?im)^[ \t]*(?:[-*][ \t]+)?(epics|stories) folder:[ \t]*`?([^`\s]+)`?[ \t]*$")
            .expect("conventions folder regex compiles")
    });
    FOLDER
        .captures_iter(text)
        .filter(|c| c[1].eq_ignore_ascii_case(kind))
        .find_map(|c| relative_folder(&c[2]))
}

/// Codes of a docs step that refused to write.
pub const PATH_REFUSED: &str = "DOCS.PATH_REFUSED";
pub const FILE_EXISTS: &str = "DOCS.FILE_EXISTS";
pub const WRITE_FAILED: &str = "DOCS.WRITE_FAILED";
pub const COMMIT_FAILED: &str = "DOCS.COMMIT_FAILED";

/// A file was not written (the error names no path: it can reach events).
fn refused(why: crate::repo_files::Refused) -> WorkflowError {
    use crate::repo_files::Refused;
    match why {
        Refused::Unsafe | Refused::Outside => WorkflowError::coded(
            tamma_core::ErrorCode::Conflict,
            PATH_REFUSED,
            "A document's file would be written through a link, into a tool folder or outside the repository, so nothing was written.",
        ),
        Refused::Exists => WorkflowError::coded(
            tamma_core::ErrorCode::Conflict,
            FILE_EXISTS,
            "A file this step would write already exists and Tamma did not write it as it is now. Move or rename that file, or give the epic another name, then try again.",
        ),
        Refused::Io => WorkflowError::coded(
            tamma_core::ErrorCode::Conflict,
            WRITE_FAILED,
            "Could not write the documents' files in the run's worktree.",
        ),
    }
}

/// The step's error after its rollback: unchanged when every change was undone; otherwise it
/// keeps its code and names, in `data.kept`, the files and folders left in the worktree (ones
/// someone changed since, or that could not be restored), so the failure says what to check.
fn after_rollback(e: WorkflowError, done: &crate::repo_files::RolledBack) -> WorkflowError {
    if done.kept.is_empty() {
        return e;
    }
    let mut data = match e.data.clone() {
        Some(Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    data.entry("code").or_insert_with(|| json!(WRITE_FAILED));
    data.insert("kept".into(), json!(done.kept));
    let message = format!(
        "{} Some of the step's files were kept in the worktree, not rolled back: check them before trying again.",
        e.message
    );
    WorkflowError {
        message,
        data: Some(Value::Object(data)),
        ..e
    }
}

/// The project's layout for epic and story files (see the module docs for the order).
pub fn layout(root: &Path) -> DocsLayout {
    let config = std::fs::read_to_string(root.join(".tamma").join("config.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .unwrap_or(Value::Null);
    let configured = |kind: &str| config["docs"][kind].as_str().and_then(relative_folder);
    let conventions: Vec<String> = ["AGENTS.md", "CLAUDE.md"]
        .iter()
        .filter_map(|name| std::fs::read_to_string(root.join(name)).ok())
        .collect();
    let declared = |kind: &str| conventions.iter().find_map(|t| named_folder(t, kind));
    let base = if !root.join("docs").is_dir() && root.join("doc").is_dir() {
        "doc"
    } else {
        "docs"
    };
    let pick = |kind: &str| {
        configured(kind)
            .or_else(|| declared(kind))
            .unwrap_or_else(|| format!("{base}/{kind}"))
    };
    DocsLayout {
        epics: pick("epics"),
        stories: pick("stories"),
    }
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

fn bullets(out: &mut String, items: &Value) {
    for item in items.as_array().into_iter().flatten() {
        if let Some(text) = item.as_str() {
            out.push_str(&format!("- {}\n", one_line(text)));
        }
    }
}

/// Model text kept to one Markdown line (a line break would start a new block).
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The epic's file.
pub fn render_epic(epic: &Value, story_files: &[(String, String)]) -> String {
    let mut out = format!("# {}\n\n", one_line(str_of(epic, "title")));
    out.push_str(&format!("**Goal:** {}\n\n", one_line(str_of(epic, "goal"))));
    out.push_str(&format!(
        "## Context\n\n{}\n\n",
        str_of(epic, "context").trim()
    ));
    out.push_str("## In scope\n\n");
    bullets(&mut out, &epic["inScope"]);
    out.push_str("\n## Out of scope\n\n");
    if epic["outOfScope"].as_array().is_some_and(|a| !a.is_empty()) {
        bullets(&mut out, &epic["outOfScope"]);
    } else {
        out.push_str("- Nothing stated.\n");
    }
    out.push_str("\n## Success measures\n\n");
    bullets(&mut out, &epic["successMeasures"]);
    out.push_str(&format!(
        "\n**Touches the interface:** {}\n",
        if epic["touchesUi"] == true {
            "yes"
        } else {
            "no"
        }
    ));
    if !story_files.is_empty() {
        out.push_str("\n## Stories\n\n");
        for (title, link) in story_files {
            out.push_str(&format!("- [{}]({link})\n", one_line(title)));
        }
    }
    out
}

/// One story's file.
pub fn render_story(
    epic: &Value,
    epic_link: &str,
    story: &Value,
    ids: &[(String, String)],
) -> String {
    let mut out = format!(
        "# {}: {}\n\n",
        one_line(str_of(story, "id")),
        one_line(str_of(story, "title"))
    );
    out.push_str(&format!(
        "Epic: [{}]({epic_link})\n\n",
        one_line(str_of(epic, "title"))
    ));
    out.push_str(&format!(
        "As a {}, I want {}, so that {}.\n\n",
        one_line(str_of(story, "asA")),
        one_line(str_of(story, "iWant")),
        one_line(str_of(story, "soThat")).trim_end_matches('.')
    ));
    out.push_str("## Acceptance criteria\n\n");
    for c in story["acceptanceCriteria"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "- **{}** {}\n  - Observable: {}\n",
            one_line(str_of(c, "id")),
            one_line(str_of(c, "statement")),
            one_line(str_of(c, "observableOutcome"))
        ));
    }
    let deps: Vec<String> = story["dependsOn"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|id| match ids.iter().find(|(sid, _)| sid == id) {
            Some((_, file)) => format!("[{id}]({file})"),
            None => id.to_owned(),
        })
        .collect();
    if !deps.is_empty() {
        out.push_str(&format!("\n## Depends on\n\n- {}\n", deps.join("\n- ")));
    }
    out
}

/// How many `..` lead from folder `from` to the repository root.
fn up(from: &str) -> String {
    "../".repeat(Path::new(from).components().count())
}

/// Every file the spec flow writes, as (repository-relative path, content).
pub fn files(layout: &DocsLayout, epic: &Value, stories: &Value) -> Vec<(String, String)> {
    let slug = str_of(epic, "slug");
    let epic_path = format!("{}/{slug}.md", layout.epics);
    let list: Vec<&Value> = stories["stories"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    let story_paths: Vec<String> = list
        .iter()
        .enumerate()
        .map(|(i, s)| {
            format!(
                "{}/{slug}-{}-{}.md",
                layout.stories,
                i + 1,
                str_of(s, "slug")
            )
        })
        .collect();
    let file_name = |p: &str| p.rsplit('/').next().unwrap_or(p).to_owned();
    let same_folder = layout.epics == layout.stories;
    let story_links: Vec<(String, String)> = list
        .iter()
        .zip(&story_paths)
        .map(|(s, p)| {
            let link = if same_folder {
                file_name(p)
            } else {
                format!("{}{p}", up(&layout.epics))
            };
            (format!("{}: {}", str_of(s, "id"), str_of(s, "title")), link)
        })
        .collect();
    let epic_link = if same_folder {
        file_name(&epic_path)
    } else {
        format!("{}{epic_path}", up(&layout.stories))
    };
    let ids: Vec<(String, String)> = list
        .iter()
        .zip(&story_paths)
        .map(|(s, p)| (str_of(s, "id").to_owned(), file_name(p)))
        .collect();
    let mut out = vec![(epic_path, render_epic(epic, &story_links))];
    for (story, path) in list.iter().zip(story_paths) {
        out.push((path, render_story(epic, &epic_link, story, &ids)));
    }
    out
}

/// What one docs step writes: its files, its commit message, the event it emits and the
/// approval card it asks with.
pub(crate) struct DocsCommit {
    pub files: Vec<(String, String)>,
    pub message: String,
    pub event: &'static str,
    pub question: &'static str,
}

/// The commit trailer every docs commit carries.
pub(crate) const TRAILER: &str = "Co-authored-by: Tamma <tamma@tamma.invalid>";

/// The spec step's commit: the epic and one file per story.
fn spec_commit(layout: &DocsLayout, epic: &Value, stories: &Value) -> DocsCommit {
    let files = files(layout, epic, stories);
    let message = format!(
        "docs: spec for {}\n\nThe epic and its {} stories, as accepted.\n\n{TRAILER}\n",
        one_line(str_of(epic, "title")),
        files.len().saturating_sub(1)
    );
    DocsCommit {
        files,
        message,
        event: WRITTEN_EVENT,
        question: "Commit the spec files?",
    }
}

/// The (path, SHA-256) of every file an earlier docs step of the project wrote: the only files
/// a docs step may replace.
fn recorded_hashes(
    c: &rusqlite::Connection,
    project_id: &str,
) -> Result<BTreeSet<(String, String)>> {
    let mut stmt = c.prepare("SELECT outputs FROM workflows WHERE project_id = ?1")?;
    let rows = stmt.query_map([project_id], |r| r.get::<_, String>(0))?;
    let mut out = BTreeSet::new();
    for raw in rows {
        let outputs: Value = serde_json::from_str(&raw?).unwrap_or(Value::Null);
        for stage in outputs.as_object().into_iter().flat_map(|m| m.values()) {
            for (path, hash) in stage["hashes"].as_object().into_iter().flatten() {
                if let Some(hash) = hash.as_str() {
                    out.insert((path.clone(), hash.to_owned()));
                }
            }
        }
    }
    Ok(out)
}

impl Workflows {
    /// A docs step (the spec flow's `docs`): writes the accepted documents' files into the
    /// run's worktree and seals them as one commit on its branch. It shows the exact files
    /// before it asks, and writes nothing until the answer allows it. Its output has the shape
    /// an implement stage's has (worktree, branch, base, head, tree), so push, pull request
    /// and merge deliver it, plus each file's SHA-256 (`hashes`).
    pub(crate) fn write_docs(&self, wf: &WorkflowRow, stage_id: &str) -> Result<Step> {
        if let Some(done) = wf.outputs.get(stage_id).filter(|o| o["head"].is_string()) {
            return Ok(Step::Done {
                capture: None,
                document_id: None,
                output: Some(done.clone()),
            });
        }
        let ws = self.cfg.ports.workspace.clone().ok_or_else(|| {
            WorkflowError::conflict("Writing the documents' files needs a workspace.")
        })?;
        let repo = wf.params["repo_path"]
            .as_str()
            .map(Path::new)
            .ok_or_else(|| {
                WorkflowError::coded(
                    tamma_core::ErrorCode::InvalidParams,
                    "IMPLEMENT.REPO.MISSING",
                    "Choose a repository folder for this project.",
                )
            })?;
        let body = |stage: &str| -> Result<Value> {
            let id = wf.accepted.get(stage).ok_or_else(|| {
                WorkflowError::conflict(format!("The {stage} document was not accepted."))
            })?;
            Ok(self.read(|c| require_document(c, id))?.envelope.body)
        };
        if stage_id != STAGE_ID {
            return Err(WorkflowError::invalid(format!(
                "`{stage_id}` is not a step that writes documents' files"
            )));
        }
        let (epic, stories) = (body("epic")?, body("stories")?);
        // The run's own worktree (never the person's checkout) tells where the files go: the
        // question shows the exact paths before anything is written.
        let git_err = WorkflowError::from_git;
        let rec =
            crate::engine::workflow_checkout(&ws, wf, repo, || self.start_from_origin(wf, repo))
                .map_err(git_err)?;
        let root = ws.active_path(&rec.worktree_id).map_err(git_err)?;
        let base_branch = crate::engine::checkout_base_branch(&ws, repo, &rec).map_err(git_err)?;
        let commit = spec_commit(&layout(&root), &epic, &stories);
        let hashes: serde_json::Map<String, Value> = commit
            .files
            .iter()
            .map(|(p, c)| (p.clone(), json!(crate::repo_files::digest(c.as_bytes()))))
            .collect();
        let paths: Vec<&str> = commit.files.iter().map(|(p, _)| p.as_str()).collect();
        // Writing and committing the files follows the automation dial like any commit. The
        // answer holds for exactly these files and contents.
        let fingerprint = crate::repo_files::digest(serde_json::to_string(&hashes)?.as_bytes());
        let summary = format!(
            "Tamma will write {} on the run's own branch and commit {}:\n{}",
            if paths.len() == 1 {
                "this file"
            } else {
                "these files"
            },
            if paths.len() == 1 { "it" } else { "them" },
            paths
                .iter()
                .map(|p| format!("- {p}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        let subject = json!({
            "kind": "docs",
            "id": stage_id,
            "action_key": ACTION_KEY,
            "workflow_id": wf.workflow_id,
            "files": paths,
        });
        if let Some(step) = self.action_gate_at_revision(
            wf,
            stage_id,
            ACTION_KEY,
            commit.question,
            &summary,
            subject,
            &fingerprint,
        )? {
            return Ok(step);
        }
        let recorded = self.read(|c| recorded_hashes(c, &wf.project_id))?;
        // Every path is checked before any is written; each folder and file lands with its
        // own event and hash. A failure partway rolls the step's own changes back (a retry
        // then starts clean) and records one event naming them.
        let mut log = crate::repo_files::WriteLog::new(self, wf, stage_id);
        let written = crate::repo_files::write_doc_files(
            &root,
            &commit.files,
            |path, current| {
                recorded.contains(&(path.to_owned(), crate::repo_files::digest(current)))
            },
            &mut log,
        )
        .map_err(refused);
        if let Err(e) = written {
            let done = log.roll_back(&root, e.stable_code().unwrap_or(WRITE_FAILED));
            return Err(after_rollback(e, &done));
        }
        let paths_written = log.paths();
        let sealed = (|| -> Result<(String, String, String)> {
            let git = ws.guarded_git(&rec).map_err(git_err)?;
            let snap = ws.snapshot_with_git(&git, &root).map_err(git_err)?;
            let base = snap
                .head
                .clone()
                .ok_or_else(|| WorkflowError::conflict("The run's worktree has no commit."))?;
            // The staged-secret guard sees exactly the tree this commit records.
            tamma_git::hygiene::guard(
                &tamma_git::hygiene::committed(&git, &root, Some(&base), &snap.tree)
                    .map_err(git_err)?,
                tamma_git::hygiene::Guarded::Commit,
            )
            .map_err(git_err)?;
            let head = git
                .cmd(&root)
                .repository_identity()
                .map_err(git_err)?
                .args(["commit-tree", &snap.tree, "-p", &base, "-F", "-"])
                .stdin(commit.message.clone().into_bytes())
                .run()
                .map_err(git_err)?
                .text();
            Ok((base, head, snap.tree))
        })();
        // The files are on disk either way: the written event comes first, then (on a
        // failure) the rollback and the stage's failure.
        let committed = sealed.is_ok();
        self.tx(|tx| {
            crate::engine::wf_event(
                tx,
                commit.event,
                wf,
                "running",
                json!({
                    "stage_id": stage_id,
                    "files": commit.files.len(),
                    "paths": paths_written,
                    "committed": committed,
                    "worktree_id": rec.worktree_id,
                }),
            )
        })?;
        let (base, head, tree) = match sealed {
            Ok(done) => done,
            Err(e) => {
                let done = log.roll_back(&root, e.stable_code().unwrap_or(COMMIT_FAILED));
                return Err(after_rollback(e, &done));
            }
        };
        let output = json!({
            "worktree_id": rec.worktree_id,
            "branch": rec.branch,
            "base_branch": base_branch,
            "base_oid": base,
            "head": head,
            "tree": tree,
            "files": paths,
            "hashes": hashes,
        });
        Ok(Step::Done {
            capture: None,
            document_id: None,
            output: Some(output),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::documents::{examples::valid_example, DocumentTypeKey as K};

    #[test]
    fn files_a_step_recorded_and_never_rolled_back_are_replaced_by_the_next_try() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::WorkflowsConfig::new(
            dir.path().join("workflows"),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let wf = Workflows::open(cfg, crate::events::null_sink()).unwrap();
        let row = |id: &str, project: &str| {
            wf.tx(|tx| {
                tx.execute(
                    "INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id,
                        project_id, correlation_id, status, stage_index, generation, dry_run, params,
                        graph, accepted, outputs, created_at, updated_at)
                     VALUES (?1, 'adl.spec', 1, 'ISSUE-1', ?2, 'corr', 'running', 0, 1, 0,
                        '{}', '[]', '{}', '{}', '2026-12-04T00:00:00.000Z', '2026-12-04T00:00:00.000Z')",
                    [id, project],
                )?;
                crate::engine::load_workflow(tx, id)
            })
            .unwrap()
        };
        let (first, next) = (row("wf-1", "proj"), row("wf-2", "proj"));
        let root = dir.path().join("tree");
        std::fs::create_dir(&root).unwrap();
        let batch = vec![("docs/a.md".to_owned(), "one".to_owned())];
        // The first try writes, then stops before any rollback (the process ends).
        let mut log = crate::repo_files::WriteLog::new(&wf, &first, "docs");
        crate::repo_files::write_doc_files(&root, &batch, |_, _| false, &mut log).unwrap();
        let recorded = wf.read(|c| recorded_hashes(c, "proj")).unwrap();
        let mine = ("docs/a.md".to_owned(), crate::repo_files::digest(b"one"));
        assert!(recorded.contains(&mine), "{recorded:?}");
        assert!(wf.read(|c| recorded_hashes(c, "other")).unwrap().is_empty());
        // The next try, any run of the project, replaces it.
        let mut log = crate::repo_files::WriteLog::new(&wf, &next, "docs");
        let replace = vec![("docs/a.md".to_owned(), "two".to_owned())];
        crate::repo_files::write_doc_files(
            &root,
            &replace,
            |path, current| {
                recorded.contains(&(path.to_owned(), crate::repo_files::digest(current)))
            },
            &mut log,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("docs/a.md")).unwrap(),
            "two"
        );
    }

    #[test]
    fn a_rollback_that_kept_files_names_them_in_the_error_and_keeps_its_code() {
        let full = crate::repo_files::RolledBack {
            undone: vec!["docs/a.md".into()],
            kept: vec![],
        };
        let e = refused(crate::repo_files::Refused::Exists);
        assert_eq!(after_rollback(e.clone(), &full), e);
        let partial = crate::repo_files::RolledBack {
            undone: vec![],
            kept: vec!["docs/b.md".into(), "docs".into()],
        };
        let kept = after_rollback(e, &partial);
        assert_eq!(kept.stable_code(), Some(FILE_EXISTS));
        assert_eq!(
            kept.data.as_ref().unwrap()["kept"],
            json!(["docs/b.md", "docs"])
        );
        assert!(kept.message.contains("kept in the worktree"));
        // A failure with no code of its own still says the write failed.
        let plain = after_rollback(WorkflowError::conflict("git"), &partial);
        assert_eq!(plain.stable_code(), Some(WRITE_FAILED));
        assert_eq!(plain.data.unwrap()["kept"], json!(["docs/b.md", "docs"]));
        // A blocked secret stays a blocked secret.
        let secret = WorkflowError::conflict("blocked")
            .with_data(json!({"code": tamma_git::hygiene::BLOCKED_SECRET_CODE, "count": 1}));
        let secret = after_rollback(secret, &partial);
        assert!(secret.is_blocked_secret());
        assert_eq!(secret.data.unwrap()["count"], 1);
    }

    #[test]
    fn layout_follows_config_then_conventions_then_the_docs_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(
            layout(root),
            DocsLayout {
                epics: "docs/epics".into(),
                stories: "docs/stories".into()
            }
        );
        std::fs::create_dir(root.join("doc")).unwrap();
        assert_eq!(layout(root).stories, "doc/stories");
        // Prose that mentions a folder is not a declaration.
        std::fs::write(
            root.join("CLAUDE.md"),
            "Write good user stories. Keep epics small.\nDo not put things in .github/workflows/epics or src/stories.\n",
        )
        .unwrap();
        assert_eq!(layout(root).epics, "doc/epics");
        assert_eq!(layout(root).stories, "doc/stories");
        // Only an explicit line counts, and never one into a tool folder or out of the repo.
        std::fs::write(
            root.join("CLAUDE.md"),
            "# Conventions\n- stories folder: `planning/stories`\nepics folder: ../escape/epics\nEpics folder: .github/epics\n",
        )
        .unwrap();
        let l = layout(root);
        assert_eq!(l.stories, "planning/stories");
        assert_eq!(
            l.epics, "doc/epics",
            "a path with .. or a dot folder is never used"
        );
        std::fs::create_dir(root.join(".tamma")).unwrap();
        std::fs::write(
            root.join(".tamma/config.json"),
            r#"{"docs": {"epics": "specs/epics", "stories": "/abs/stories"}}"#,
        )
        .unwrap();
        let l = layout(root);
        assert_eq!(l.epics, "specs/epics");
        assert_eq!(
            l.stories, "planning/stories",
            "an absolute folder is never used"
        );
        std::fs::write(
            root.join(".tamma/config.json"),
            r#"{"docs": {"epics": ".github/workflows", "stories": "docs/con"}}"#,
        )
        .unwrap();
        let l = layout(root);
        assert_eq!(
            l.epics, "doc/epics",
            "a tool folder from config is never used"
        );
        assert_eq!(l.stories, "planning/stories", "nor a device name");
    }

    #[test]
    fn files_name_the_epic_and_each_story_and_link_them() {
        let epic = valid_example(K::Epic);
        let stories = valid_example(K::Stories);
        let l = DocsLayout {
            epics: "docs/epics".into(),
            stories: "docs/stories".into(),
        };
        let out = files(&l, &epic, &stories);
        let paths: Vec<&str> = out.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            [
                "docs/epics/invoice-export.md",
                "docs/stories/invoice-export-1-export-csv.md",
                "docs/stories/invoice-export-2-admins-only.md"
            ]
        );
        let epic_md = &out[0].1;
        assert!(epic_md.starts_with("# Invoice export\n"), "{epic_md}");
        assert!(epic_md.contains("- Importing invoices"), "{epic_md}");
        assert!(
            epic_md.contains(
                "[S1: Export invoices as CSV](../../docs/stories/invoice-export-1-export-csv.md)"
            ),
            "{epic_md}"
        );
        let story = &out[2].1;
        assert!(story.starts_with("# S2: Only admins export\n"), "{story}");
        assert!(story.contains("Epic: [Invoice export](../../docs/epics/invoice-export.md)"));
        assert!(story.contains("- **AC-1** A member who is not an admin cannot export."));
        assert!(
            story.contains("[S1](invoice-export-1-export-csv.md)"),
            "{story}"
        );
    }
}
