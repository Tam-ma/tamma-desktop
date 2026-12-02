//! A project's Tamma changes only its own project.
//!
//! Its own project is every repository the project tracks, and every worktree of those
//! repositories. A write aimed anywhere else (a file edit, a shell write, a git command run
//! against another folder, or an issue or pull request change in another GitHub repository)
//! is refused at every dial: the work goes to the other project's own thread instead. Copying
//! another repository in (`git clone`, or a fetch from a URL or folder) is refused too.
//! Reads stay open, like reading any website.
//!
//! The refusal carries only the action key and [`ReasonCode::OutsideProject`], never a path.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tamma_decide::decision::{ActionEntry, DecisionReason, ReasonCode};
use tamma_decide::matrix::{classify_call, shipped_matrix, MatchContext, ToolCall};

use crate::driver::ApprovalRequest;
use crate::env_access::{command_of, home, landing, paths_of, place_paths, READ_TOOLS};

/// A file write or delete outside the project.
pub const FS_WRITE: &str = "fs.write.outside";
/// A git command that changes a repository outside the project.
pub const GIT_WRITE: &str = "git.write.outside";
/// `git clone`: another repository copied in.
pub const GIT_CLONE: &str = "git.clone";
/// A fetch or pull from a URL or folder, or a new remote: another repository pulled in.
pub const GIT_FOREIGN: &str = "git.fetch.foreign";
/// An issue or pull request change in a GitHub repository the project does not track.
pub const TRACKER_WRITE: &str = "tracker.write.outside";

/// The repositories a project's Tamma may change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnScope {
    /// Every repository folder the project tracks.
    pub repos: Vec<PathBuf>,
}

/// The refused decision entry for `action_key`.
pub fn refusal(action_key: &str) -> ActionEntry {
    ActionEntry::always_human(action_key, "Change another project")
        .with_refused(true, Some(DecisionReason::new(ReasonCode::OutsideProject)))
}

/// Git subcommands that only read.
const READ_GIT: &[&str] = &[
    "status",
    "log",
    "show",
    "diff",
    "blame",
    "annotate",
    "rev-parse",
    "rev-list",
    "ls-files",
    "ls-tree",
    "ls-remote",
    "cat-file",
    "describe",
    "shortlog",
    "grep",
    "show-ref",
    "for-each-ref",
    "merge-base",
    "name-rev",
    "whatchanged",
    "version",
    "help",
    "check-ignore",
    "check-attr",
    "count-objects",
    "var",
];

/// `gh` verbs that change an issue, pull request, release, label or repository.
const GH_WRITES: &[&str] = &[
    "create", "comment", "edit", "close", "reopen", "merge", "review", "delete", "lock", "unlock",
    "transfer", "pin", "unpin", "develop", "ready", "upload", "archive", "rename",
];

/// `owner/name` from a github.com remote URL (the first one when git lists several):
/// `https://[user@]github.com/o/r`, `[user@]github.com:o/r` (scp form) and
/// `ssh://[user@]github.com[:port]/o/r`, with the host in any case.
pub fn github_slug(origin: &str) -> Option<String> {
    let origin = origin.lines().map(str::trim).find(|l| !l.is_empty())?;
    let (authority, path) = if let Some(rest) = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("ssh://"))
        .or_else(|| origin.strip_prefix("git+ssh://"))
    {
        rest.split_once('/')?
    } else if !origin.contains("://") {
        // scp form: `[user@]host:owner/name`.
        origin.split_once(':')?
    } else {
        return None;
    };
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = host.split_once(':').map_or(host, |(h, _)| h);
    if !host.eq_ignore_ascii_case("github.com") {
        return None;
    }
    let path = path.strip_prefix('/').unwrap_or(path);
    let path = path.strip_suffix('/').unwrap_or(path);
    let slug = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = slug.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(o), Some(n), None) if !o.is_empty() && !n.is_empty() => Some(slug.to_owned()),
        _ => None,
    }
}

/// The git common directory of a working tree (`<repo>/.git`, or the main repository's
/// `.git` for a linked worktree).
fn common_dir(repo: &Path) -> Option<PathBuf> {
    let dot = repo.join(".git");
    if dot.is_dir() {
        return Some(dot);
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let gitdir = landing(&repo.join(text.trim().strip_prefix("gitdir:")?.trim()));
    match std::fs::read_to_string(gitdir.join("commondir")) {
        Ok(common) => Some(landing(&gitdir.join(common.trim()))),
        Err(_) => Some(gitdir),
    }
}

/// The `origin` URL in a git config file.
fn origin_url(config: &str) -> Option<String> {
    let mut in_origin = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            in_origin = line.replace(' ', "") == "[remote\"origin\"]";
        } else if in_origin {
            if let Some((key, value)) = line.split_once('=') {
                if key.trim() == "url" {
                    return Some(value.trim().to_owned());
                }
            }
        }
    }
    None
}

impl OwnScope {
    /// The project's repository folders plus every worktree of them (canonical).
    pub fn folders(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for repo in &self.repos {
            let Ok(repo) = tamma_core::paths::canonicalize(repo) else {
                continue;
            };
            if let Some(common) = common_dir(&repo) {
                if common.file_name().is_some_and(|n| n == ".git") {
                    if let Some(main) = common.parent() {
                        out.push(main.to_path_buf());
                    }
                }
                for entry in std::fs::read_dir(common.join("worktrees"))
                    .into_iter()
                    .flatten()
                    .flatten()
                {
                    if let Ok(gitdir) = std::fs::read_to_string(entry.path().join("gitdir")) {
                        if let Some(worktree) = Path::new(gitdir.trim()).parent() {
                            out.push(landing(worktree));
                        }
                    }
                }
            }
            out.push(repo);
        }
        out.sort();
        out.dedup();
        out
    }

    /// The GitHub `owner/name` of each tracked repository's `origin`.
    pub fn github_slugs(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .repos
            .iter()
            .filter_map(|repo| common_dir(&landing(repo)))
            .filter_map(|common| std::fs::read_to_string(common.join("config")).ok())
            .filter_map(|config| origin_url(&config))
            .filter_map(|url| github_slug(&url))
            .map(|s| s.to_ascii_lowercase())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// The action key when this request writes outside the project (`None` = not refused).
    pub fn outside_write(
        &self,
        root: Option<&Path>,
        req: &ApprovalRequest,
    ) -> Option<&'static str> {
        let (project, cwd) = place_paths(root, req);
        let base = cwd.or(project)?;
        let folders = self.folders();
        if let Some(command) = command_of(req) {
            return self.shell(&folders, &base, &command);
        }
        if is_read_tool(&req.tool_name) {
            return None;
        }
        paths_of(req)
            .iter()
            .any(|raw| !owns(&folders, &place(&base, raw)))
            .then_some(FS_WRITE)
    }

    fn shell(&self, folders: &[PathBuf], base: &Path, command: &str) -> Option<&'static str> {
        let mut dir = base.to_path_buf();
        for segment in command.split(['\n', ';', '|', '&']) {
            let argv = shlex::split(segment)
                .unwrap_or_else(|| segment.split_whitespace().map(str::to_owned).collect());
            if let Some(key) = self.argv(folders, &mut dir, &argv) {
                return Some(key);
            }
        }
        // Any other command: the matrix places its paths, checked against every owned folder.
        if folders.is_empty() {
            return Some(FS_WRITE);
        }
        folders
            .iter()
            .all(|folder| {
                let ctx = MatchContext::for_run(folder).with_cwd(base);
                let cls = classify_call(
                    shipped_matrix(),
                    &ctx,
                    &ToolCall::Bash {
                        command: command.to_owned(),
                    },
                );
                matches!(
                    cls.action_id.as_str(),
                    "fs.write.outside" | "fs.delete.outside"
                )
            })
            .then_some(FS_WRITE)
    }

    /// One simple command. `dir` follows `cd` for the commands after it.
    fn argv(
        &self,
        folders: &[PathBuf],
        dir: &mut PathBuf,
        argv: &[String],
    ) -> Option<&'static str> {
        let mut git_dir = None;
        let mut i = 0;
        while let Some(word) = argv.get(i) {
            match word.split_once('=') {
                Some((key, value)) if is_env_name(key) => {
                    if key == "GIT_DIR" || key == "GIT_WORK_TREE" {
                        git_dir = Some(value.to_owned());
                    }
                }
                _ if ["env", "command", "exec", "sudo", "nohup", "time"]
                    .contains(&word.as_str()) => {}
                _ => break,
            }
            i += 1;
        }
        let program = Path::new(argv.get(i)?).file_name()?.to_str()?;
        let rest = &argv[i + 1..];
        match program {
            "cd" | "pushd" => {
                if let Some(to) = rest.iter().find(|a| !a.starts_with('-')) {
                    *dir = place(dir, to);
                }
                None
            }
            "git" => git(folders, dir, git_dir, rest),
            "gh" => self.gh(rest),
            _ => None,
        }
    }

    fn gh(&self, args: &[String]) -> Option<&'static str> {
        let mut repo = None;
        let mut words = Vec::new();
        let mut i = 0;
        while let Some(a) = args.get(i) {
            if a == "-R" || a == "--repo" {
                repo = args.get(i + 1).cloned();
                i += 1;
            } else if let Some(r) = a.strip_prefix("--repo=") {
                repo = Some(r.to_owned());
            } else if !a.starts_with('-') && words.len() < 2 {
                words.push(a.as_str());
            }
            i += 1;
        }
        let repo = repo?.to_ascii_lowercase();
        let repo = github_slug(&repo)
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_else(|| repo.trim_start_matches("github.com/").to_owned());
        let writes = words.get(1).is_some_and(|verb| GH_WRITES.contains(verb));
        (writes && !self.github_slugs().contains(&repo)).then_some(TRACKER_WRITE)
    }
}

fn git(
    folders: &[PathBuf],
    dir: &Path,
    mut git_dir: Option<String>,
    args: &[String],
) -> Option<&'static str> {
    let mut target = dir.to_path_buf();
    let mut i = 0;
    let sub = loop {
        let a = args.get(i)?;
        match a.as_str() {
            "-C" => {
                target = place(&target, args.get(i + 1)?);
                i += 1;
            }
            "--git-dir" | "--work-tree" => {
                git_dir = args.get(i + 1).cloned();
                i += 1;
            }
            "-c" | "--namespace" | "--config-env" => i += 1,
            _ if a.starts_with("--git-dir=") || a.starts_with("--work-tree=") => {
                git_dir = a.split_once('=').map(|(_, v)| v.to_owned());
            }
            _ if a.starts_with('-') => {}
            _ => break a.as_str(),
        }
        i += 1;
    };
    let after: Vec<&str> = args[i + 1..].iter().map(String::as_str).collect();
    let first_positional = after.iter().find(|a| !a.starts_with('-'));
    match sub {
        "clone" => return Some(GIT_CLONE),
        "fetch" | "pull" if first_positional.is_some_and(|r| names_location(r)) => {
            return Some(GIT_FOREIGN)
        }
        "remote" if matches!(first_positional, Some(&"add" | &"set-url")) => {
            return Some(GIT_FOREIGN)
        }
        "submodule" | "subtree" if first_positional == Some(&"add") => return Some(GIT_FOREIGN),
        _ => {}
    }
    if let Some(d) = git_dir {
        target = place(&target, &d);
    }
    (!READ_GIT.contains(&sub) && !owns(folders, &target)).then_some(GIT_WRITE)
}

/// A URL or folder (not a remote's name).
fn names_location(remote: &str) -> bool {
    remote.contains("://")
        || remote.contains(':')
        || remote.contains('@')
        || remote.starts_with(['/', '.', '~'])
}

fn is_env_name(key: &str) -> bool {
    !key.is_empty()
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !key.starts_with(|c: char| c.is_ascii_digit())
}

/// Read tools across harnesses, and MCP tools whose name says they read.
fn is_read_tool(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let last = name.rsplit("__").next().unwrap_or(&name);
    READ_TOOLS.contains(&name.as_str())
        || [
            "read", "get", "list", "search", "view", "find", "glob", "grep",
        ]
        .iter()
        .any(|p| last.starts_with(p))
}

/// Where `raw` lands from `base` (symlinks followed as far as the path exists).
fn place(base: &Path, raw: &str) -> PathBuf {
    let p = if let Some(rest) = raw.strip_prefix("~/") {
        match home() {
            Some(h) => h.join(rest),
            // Unplaceable: never inside the project.
            None => return PathBuf::new(),
        }
    } else {
        base.join(raw)
    };
    landing(&p)
}

fn owns(folders: &[PathBuf], p: &Path) -> bool {
    p.is_absolute() && folders.iter().any(|f| p.starts_with(f))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approvals::ReadPolicy;
    use serde_json::{json, Value};
    use std::process::Command;
    use tamma_decide::decision::{DecisionModule, DecisionOutcome};

    fn req(tool: &str, input: Value) -> ApprovalRequest {
        ApprovalRequest {
            request_id: "r".into(),
            tool_name: tool.into(),
            input,
            tool_use_id: None,
            suggestions: None,
        }
    }

    fn repo(dir: &Path, origin: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let run = |args: &[&str]| {
            assert!(Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap()
                .status
                .success());
        };
        run(&["init", "-q"]);
        run(&["remote", "add", "origin", origin]);
        std::fs::write(dir.join("README.md"), "x").unwrap();
        tamma_core::paths::canonicalize(dir).unwrap()
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        a: PathBuf,
        a2: PathBuf,
        b: PathBuf,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let a = repo(&tmp.path().join("a"), "https://github.com/acme/a.git");
        let a2 = repo(&tmp.path().join("a-api"), "git@github.com:acme/a-api.git");
        let b = repo(&tmp.path().join("b"), "https://github.com/acme/b.git");
        Fixture {
            _tmp: tmp,
            a,
            a2,
            b,
        }
    }

    fn orch(f: &Fixture) -> ReadPolicy {
        ReadPolicy {
            dial: 100,
            own_scope: Some(OwnScope {
                repos: vec![f.a.clone(), f.a2.clone()],
            }),
            ..ReadPolicy::default()
        }
    }

    fn other(dial: u8) -> ReadPolicy {
        ReadPolicy {
            dial,
            ..ReadPolicy::default()
        }
    }

    fn shell(command: String) -> ApprovalRequest {
        req("Bash", json!({ "command": command }))
    }

    fn write(path: &Path) -> ApprovalRequest {
        req(
            "Write",
            json!({"file_path": path.to_string_lossy(), "content": "x"}),
        )
    }

    /// The outcome and audit of one request, as the live approval path records it.
    fn decide(policy: &ReadPolicy, root: &Path, r: &ApprovalRequest) -> (DecisionOutcome, Value) {
        let d = policy.classify_decision("p", "run", Some(root), r);
        let (decision, audit) = DecisionModule::with_rules(policy.dial).decide_with_audit(&d);
        (
            decision.outcome,
            serde_json::to_value(audit.to_payload()).unwrap(),
        )
    }

    #[test]
    fn writes_into_another_project_are_refused_with_the_key_and_no_path() {
        let f = fixture();
        let policy = orch(&f);
        let b = f.b.to_string_lossy();
        let cases = [
            (write(&f.b.join("README.md")), FS_WRITE),
            (shell(format!("echo hi > {b}/notes.txt")), FS_WRITE),
            (shell(format!("rm {b}/README.md")), FS_WRITE),
            (shell(format!("git -C {b} commit -am x")), GIT_WRITE),
            (shell(format!("cd {b} && git push")), GIT_WRITE),
            (shell(format!("GIT_DIR={b}/.git git add -A")), GIT_WRITE),
            (
                shell(format!("git --git-dir={b}/.git reset --hard")),
                GIT_WRITE,
            ),
            (
                shell("gh issue comment 5 -R acme/b --body hi".into()),
                TRACKER_WRITE,
            ),
            (shell("gh pr merge 7 --repo acme/b".into()), TRACKER_WRITE),
            // Copying another repository in, even into the project itself.
            (
                shell("git clone https://github.com/acme/b.git vendor/b".into()),
                GIT_CLONE,
            ),
            (shell(format!("git fetch {b} main")), GIT_FOREIGN),
            (
                shell("git remote add b https://github.com/acme/b.git".into()),
                GIT_FOREIGN,
            ),
        ];
        for (r, key) in cases {
            assert!(policy.refused(Some(&f.a), &r), "{r:?}");
            let (outcome, audit) = decide(&policy, &f.a, &r);
            assert_eq!(outcome, DecisionOutcome::Refuse, "{r:?}");
            assert_eq!(audit["actionId"], key, "{r:?}");
            assert_eq!(audit["reasonCode"], "outside_project", "{r:?}");
            let text = audit.to_string();
            assert!(!text.contains(&*b) && !text.contains("README"), "{text}");
        }
    }

    #[test]
    fn reads_of_another_project_are_not_refused() {
        let f = fixture();
        let policy = orch(&f);
        let b = f.b.to_string_lossy();
        for r in [
            req("Read", json!({"file_path": f.b.join("README.md")})),
            req("Grep", json!({"pattern": "x", "path": f.b})),
            req(
                "mcp__fs__read_text_file",
                json!({"path": f.b.join("README.md")}),
            ),
            shell(format!("cat {b}/README.md")),
            shell(format!("git -C {b} log --oneline")),
            shell(format!("cd {b} && git diff HEAD~1")),
            shell("gh issue view 5 -R acme/b".into()),
            shell("gh pr list --repo acme/b".into()),
            shell("git fetch origin".into()),
        ] {
            assert!(!policy.refused(Some(&f.a), &r), "{r:?}");
            assert_ne!(
                decide(&policy, &f.a, &r).0,
                DecisionOutcome::Refuse,
                "{r:?}"
            );
        }
    }

    #[test]
    fn every_tracked_repository_and_its_worktrees_are_the_projects_own() {
        let f = fixture();
        let policy = orch(&f);
        let wt = f.a.parent().unwrap().join("a-wt");
        assert!(Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["commit", "-q", "--allow-empty", "-m", "init"])
            .current_dir(&f.a)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .args(["worktree", "add", "-q", "-b", "w"])
            .arg(&wt)
            .current_dir(&f.a)
            .status()
            .unwrap()
            .success());
        let a2 = f.a2.to_string_lossy();
        let wt_s = wt.to_string_lossy();
        for r in [
            write(&f.a.join("src.rs")),
            write(&f.a2.join("src.rs")),
            write(&wt.join("src.rs")),
            shell(format!("echo hi > {a2}/notes.txt")),
            shell(format!("git -C {a2} commit -am x")),
            shell(format!("git -C {wt_s} commit -am x")),
            shell("echo hi > notes.txt && git add -A".into()),
            shell("gh issue comment 5 -R acme/a-api --body hi".into()),
        ] {
            assert!(!policy.refused(Some(&f.a), &r), "{r:?}");
        }
        // Inside the project the decision is what it was without the scope.
        for r in [write(&f.a.join("src.rs")), shell("git commit -am x".into())] {
            let plain = ReadPolicy {
                own_scope: None,
                ..policy.clone()
            };
            assert_eq!(
                decide(&policy, &f.a, &r).0,
                decide(&plain, &f.a, &r).0,
                "{r:?}"
            );
        }
    }

    #[test]
    fn callers_without_a_scope_are_unchanged() {
        let f = fixture();
        let b = f.b.to_string_lossy();
        for dial in [0, 75, 100] {
            let policy = other(dial);
            for r in [
                write(&f.b.join("README.md")),
                shell(format!("git -C {b} commit -am x")),
                shell("git clone https://github.com/acme/b.git".into()),
            ] {
                assert!(!policy.refused(Some(&f.a), &r), "{r:?}");
                let (_, audit) = decide(&policy, &f.a, &r);
                assert_ne!(audit["reasonCode"], "outside_project");
            }
        }
    }

    #[test]
    fn origin_is_read_from_the_git_config() {
        assert_eq!(
            origin_url(
                "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = git@github.com:o/r.git\n"
            ),
            Some("git@github.com:o/r.git".into())
        );
    }
}
