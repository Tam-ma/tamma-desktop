//! The spec flow's repository files: the accepted epic and stories, rendered as Markdown and
//! committed in the run's own managed worktree (never the person's checkout), then delivered
//! by the same governed push / pull request / merge steps as a coding run.
//!
//! Where the files go follows the project, in this order:
//! 1. `.tamma/config.json` `docs.epics` / `docs.stories` / `docs.design` (relative folders);
//! 2. a folder ending in `epics` / `stories` / `design` that `AGENTS.md` or `CLAUDE.md` names;
//! 3. `doc/` when the project has one and no `docs/`;
//! 4. `docs/epics`, `docs/stories` and `docs/design`.
//!
//! The same step writes the design flow's files ([`crate::design_docs`]): one writer, chosen
//! by the step's stage id, so every flow's files are committed and governed the same way.
//!
//! The epic is `<epics>/<epic>.md`; story `n` (1-based, in the accepted order) is
//! `<stories>/<epic>-<n>-<story>.md`. Slugs are checked by the document contract
//! (`[a-z0-9]+(-[a-z0-9]+)*`), so a file name never leaves its folder.

use std::path::{Component, Path};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{json, Value};

use crate::docs::require_document;
use crate::engine::{Step, WorkflowRow};
use crate::error::{Result, WorkflowError};
use crate::Workflows;

/// The stage that writes the files (its output is what the delivery steps push).
pub const STAGE_ID: &str = "docs";
/// Emitted once the epic and story files are committed.
pub const WRITTEN_EVENT: &str = "WORKFLOW.SPEC_DOCS.WRITTEN";
/// The governed action: the step commits model-written (reviewed and accepted) text on the
/// run's branch, so it is a repository commit (`repo.commit`), asked at that level.
pub const ACTION_KEY: &str = crate::git_commit_push::COMMIT_KEY;

/// Where the spec flow writes its files, relative to the repository root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocsLayout {
    pub epics: String,
    pub stories: String,
    /// The design flow's folder: `<design>/<epic>/…`.
    pub design: String,
}

/// A relative folder that stays inside the repository: plain names only (no `..`, no root).
fn relative_folder(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.len() > 256 || trimmed.contains('\\') {
        return None;
    }
    let path = Path::new(trimmed);
    path.components()
        .all(|c| matches!(c, Component::Normal(_)))
        .then(|| trimmed.to_owned())
}

/// A folder ending in `kind` (`epics`, `stories` or `design`) that a conventions file names.
fn named_folder(text: &str, kind: &str) -> Option<String> {
    static FOLDER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?:^|[\s`'(\[])((?:[A-Za-z0-9_.-]+/)*(?:epics|stories|design))/?(?:[\s`')\].,:;]|$)",
        )
        .expect("conventions folder regex compiles")
    });
    FOLDER
        .captures_iter(text)
        .filter_map(|c| c.get(1).map(|m| m.as_str()))
        .filter(|p| p.ends_with(kind))
        .find_map(relative_folder)
}

/// A file could not be written (the error names no path).
fn write_failed() -> WorkflowError {
    WorkflowError::conflict("Could not write the documents' files in the run's worktree.")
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
        design: pick("design"),
    }
}

pub(crate) fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

pub(crate) fn bullets(out: &mut String, items: &Value) {
    for item in items.as_array().into_iter().flatten() {
        if let Some(text) = item.as_str() {
            out.push_str(&format!("- {}\n", one_line(text)));
        }
    }
}

/// Model text kept to one Markdown line (a line break would start a new block).
pub(crate) fn one_line(text: &str) -> String {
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

/// What one docs step writes: its files, its commit message and the event it emits.
pub(crate) struct DocsCommit {
    pub files: Vec<(String, String)>,
    pub message: String,
    pub event: &'static str,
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
    }
}

impl Workflows {
    /// A docs step (the spec flow's `docs`, the design flow's `design_docs`): writes the
    /// accepted documents' files into the run's worktree and seals them as one commit on its
    /// branch, on top of any earlier docs commit of the same run. Its output has the shape an
    /// implement stage's has (worktree, branch, base, head, tree), so push, pull request and
    /// merge deliver it.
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
        let optional = |stage: &str| -> Result<Option<Value>> {
            wf.accepted.get(stage).map(|_| body(stage)).transpose()
        };
        // Everything the files are made of is read before anything is asked or written.
        let docs: Vec<(&str, Option<Value>)> = match stage_id {
            STAGE_ID => vec![
                ("epic", Some(body("epic")?)),
                ("stories", Some(body("stories")?)),
            ],
            crate::design_docs::STAGE_ID => vec![
                ("epic", Some(body("epic")?)),
                ("stories", Some(body("stories")?)),
                ("system_design", Some(body("system_design")?)),
                ("nfr", Some(body("nfr")?)),
                ("components", Some(body("components")?)),
                (
                    crate::ux_design::STAGE_ID,
                    optional(crate::ux_design::STAGE_ID)?,
                ),
            ],
            other => {
                return Err(WorkflowError::invalid(format!(
                    "`{other}` is not a step that writes documents' files"
                )))
            }
        };
        let get = |k: &str| {
            docs.iter()
                .find(|(key, _)| *key == k)
                .and_then(|(_, v)| v.as_ref())
                .cloned()
                .unwrap_or(Value::Null)
        };
        // Writing and committing the files follows the automation dial like any commit.
        let question = if stage_id == STAGE_ID {
            "Commit the spec files?"
        } else {
            "Commit the design files?"
        };
        if let Some(step) = self.action_gate(wf, stage_id, ACTION_KEY, question)? {
            return Ok(step);
        }
        let git_err = WorkflowError::from_git;
        let rec =
            crate::engine::workflow_checkout(&ws, wf, repo, || self.start_from_origin(wf, repo))
                .map_err(git_err)?;
        let root = ws.active_path(&rec.worktree_id).map_err(git_err)?;
        let layout = layout(&root);
        let commit = if stage_id == STAGE_ID {
            spec_commit(&layout, &get("epic"), &get("stories"))
        } else {
            crate::design_docs::commit(
                &layout,
                &crate::design_docs::Accepted {
                    epic: get("epic"),
                    stories: get("stories"),
                    system: get("system_design"),
                    nfr: get("nfr"),
                    components: get("components"),
                    ux: docs
                        .iter()
                        .find(|(k, _)| *k == crate::ux_design::STAGE_ID)
                        .and_then(|(_, v)| v.clone()),
                },
            )
        };
        for (path, content) in &commit.files {
            let target = crate::ports::contained(&root, path).ok_or_else(|| {
                WorkflowError::invalid("A document's file would be written outside the repository.")
            })?;
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|_| write_failed())?;
            }
            std::fs::write(&target, content).map_err(|_| write_failed())?;
        }
        let git = ws.guarded_git(&rec).map_err(git_err)?;
        let snap = ws.snapshot_with_git(&git, &root).map_err(git_err)?;
        let checkout_head = snap
            .head
            .clone()
            .ok_or_else(|| WorkflowError::conflict("The run's worktree has no commit."))?;
        // An earlier docs step of this run (the spec before the design) committed first: this
        // commit goes on top of it, so the branch carries both.
        let earlier = earlier_docs_output(wf);
        let parent = earlier
            .and_then(|o| o["head"].as_str())
            .map_or_else(|| checkout_head.clone(), str::to_owned);
        let base_oid = earlier
            .and_then(|o| o["base_oid"].as_str())
            .map_or_else(|| checkout_head.clone(), str::to_owned);
        tamma_git::hygiene::guard(
            &tamma_git::hygiene::committed(&git, &root, Some(&parent), &snap.tree)
                .map_err(git_err)?,
            tamma_git::hygiene::Guarded::Commit,
        )
        .map_err(git_err)?;
        let head = git
            .cmd(&root)
            .repository_identity()
            .map_err(git_err)?
            .args(["commit-tree", &snap.tree, "-p", &parent, "-F", "-"])
            .stdin(commit.message.into_bytes())
            .run()
            .map_err(git_err)?
            .text();
        let output = json!({
            "worktree_id": rec.worktree_id,
            "branch": rec.branch,
            "base_branch": rec.resolved_base_ref,
            "base_oid": base_oid,
            "head": head,
            "tree": snap.tree,
            "files": commit.files.iter().map(|(p, _)| p).collect::<Vec<_>>(),
        });
        self.tx(|tx| {
            crate::engine::wf_event(
                tx,
                commit.event,
                wf,
                "running",
                json!({"stage_id": stage_id, "files": commit.files.len(), "worktree_id": rec.worktree_id}),
            )
        })?;
        Ok(Step::Done {
            capture: None,
            document_id: None,
            output: Some(output),
        })
    }
}

/// The output of the latest docs step before the current one, when it committed.
pub(crate) fn earlier_docs_output(wf: &WorkflowRow) -> Option<&Value> {
    wf.graph[..wf.stage_index.min(wf.graph.len())]
        .iter()
        .rev()
        .find_map(|s| match s {
            crate::engine::StageDef::Local {
                stage_id,
                op: crate::repo_hygiene::LocalOp::WriteDocs,
            } => wf.outputs.get(stage_id).filter(|o| o["head"].is_string()),
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::documents::{examples::valid_example, DocumentTypeKey as K};

    #[test]
    fn layout_follows_config_then_conventions_then_the_docs_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(
            layout(root),
            DocsLayout {
                epics: "docs/epics".into(),
                stories: "docs/stories".into(),
                design: "docs/design".into(),
            }
        );
        std::fs::create_dir(root.join("doc")).unwrap();
        assert_eq!(layout(root).stories, "doc/stories");
        std::fs::write(
            root.join("CLAUDE.md"),
            "Stories live in `planning/stories/`; see ../escape/epics for nothing.\n",
        )
        .unwrap();
        let l = layout(root);
        assert_eq!(l.stories, "planning/stories");
        assert_eq!(l.epics, "doc/epics", "a path with .. is never used");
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
    }

    #[test]
    fn files_name_the_epic_and_each_story_and_link_them() {
        let epic = valid_example(K::Epic);
        let stories = valid_example(K::Stories);
        let l = DocsLayout {
            epics: "docs/epics".into(),
            stories: "docs/stories".into(),
            design: "docs/design".into(),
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
