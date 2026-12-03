//! Raise-only environment access floor for live tool approvals (5i part A).
//!
//! - A shell request (any harness: `Bash`, `shell`, OpenCode `bash`, ACP `execute`, or any
//!   request carrying a `command`) whose text names a v1 tool gets the floor's entry next to
//!   its own. The decision takes the highest level, so the floor only ever asks more of a
//!   person. See [`tamma_decide::env_floor`].
//! - Agents never change the labels: any write or edit aimed under Tamma's state root, and any
//!   shell command that mentions the labels file or the state root, is refused at every dial.

use std::path::{Component, Path, PathBuf};

use serde_json::Value;
use tamma_decide::decision::{ActionEntry, DecisionReason, ReasonCode};
use tamma_decide::env_floor::{self, EnvAction, Floor, Place, LABELS_FILE};

use crate::driver::ApprovalRequest;

/// Tool names that run a shell command, across harnesses (compared lower case).
const SHELL_TOOLS: &[&str] = &[
    "bash",
    "shell",
    "sh",
    "zsh",
    "execute",
    "exec",
    "exec_command",
    "run",
    "run_command",
    "run_shell_command",
    "run_terminal_cmd",
    "shell_command",
    "local_shell",
    "terminal",
    "command",
    "powershell",
];

/// Tool names that only read (compared lower case); everything else may write.
pub(crate) const READ_TOOLS: &[&str] = &[
    "read",
    "read_file",
    "view",
    "glob",
    "grep",
    "ls",
    "list",
    "search",
    "webfetch",
    "web_fetch",
    "websearch",
    "web_search",
];

/// Most text inspected from one request.
const MAX_TEXT: usize = 256 * 1024;

/// Every string in a value (each array item on its own).
fn strings(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) => vec![s.clone()],
        Value::Array(items) => items.iter().flat_map(strings).collect(),
        _ => Vec::new(),
    }
}

/// A command field: a string, or an argv array joined back into one command.
fn command_field(v: &Value) -> Vec<String> {
    match v
        .as_array()
        .map(|a| a.iter().map(Value::as_str).collect::<Option<Vec<_>>>())
    {
        Some(Some(argv)) if !argv.is_empty() => {
            vec![shlex::try_join(argv.iter().copied()).unwrap_or_else(|_| argv.join(" "))]
        }
        _ => strings(v),
    }
}

fn is_shell(req: &ApprovalRequest) -> bool {
    let name = req.tool_name.to_ascii_lowercase();
    SHELL_TOOLS.contains(&name.as_str())
        || ["command", "cmd", "commands"].iter().any(|k| {
            req.input
                .get(k)
                .is_some_and(|v| v.is_string() || v.is_array())
        })
}

/// The shell command text a request runs, across harnesses. Several commands are joined by
/// newlines (so none of them can pass as a single simple command). A shell tool with no
/// command field is judged by its whole request.
pub(crate) fn command_of(req: &ApprovalRequest) -> Option<String> {
    if !is_shell(req) {
        return None;
    }
    let mut parts = Vec::new();
    for key in ["command", "cmd"] {
        parts.extend(command_field(&req.input[key]));
    }
    for key in ["commands", "patterns"] {
        parts.extend(strings(&req.input[key]));
    }
    parts.extend(strings(&req.input["metadata"]["command"]));
    if parts.is_empty() {
        parts.push(req.tool_name.clone());
        parts.push(req.input.to_string());
    }
    let mut text = parts.join("\n");
    text.truncate(MAX_TEXT.min(text.len()));
    Some(text)
}

/// Paths a write or edit request names, across harnesses.
pub(crate) fn paths_of(req: &ApprovalRequest) -> Vec<String> {
    let mut out = Vec::new();
    let input = &req.input;
    for key in [
        "file_path",
        "filePath",
        "filepath",
        "path",
        "notebook_path",
        "target",
        "destination",
        "patterns",
    ] {
        out.extend(strings(&input[key]));
    }
    for key in ["filepath", "filePath", "path"] {
        out.extend(strings(&input["metadata"][key]));
    }
    for change in input["changes"].as_array().into_iter().flatten() {
        out.extend(strings(&change["path"]));
        for key in ["move_path", "movePath"] {
            out.extend(strings(&change["kind"][key]));
        }
    }
    for loc in input["locations"].as_array().into_iter().flatten() {
        out.extend(strings(&loc["path"]));
    }
    out
}

fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Where `p` really lands: symlinks followed as far as the path exists. Each part is
/// resolved in order, so `..` after a symlink leaves the symlink's target, not its folder.
pub(crate) fn landing(p: &Path) -> PathBuf {
    let mut cur = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => cur.push(c),
            Component::CurDir => {}
            // `cur` is already resolved where it exists, so its parent is the real one.
            Component::ParentDir => {
                cur.pop();
            }
            Component::Normal(name) => {
                cur.push(name);
                if let Ok(real) = tamma_core::paths::canonicalize(&cur) {
                    cur = real;
                }
            }
        }
    }
    cur
}

pub(crate) fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// True when a word of the (lower-cased) command names a path under the state root that is
/// not the run's own folder. Each mention is read as a path from the root's spelling to the
/// end of its word, `..` parts are resolved lexically, and only whole components count, so
/// `run-10` is not inside `run-1`.
fn names_state_root(text: &str, prefixes: &[(String, PathBuf)], own: &[PathBuf]) -> bool {
    let words = text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                ';' | '&' | '|' | '<' | '>' | '(' | ')' | '\'' | '"' | '`' | '=' | ':' | ','
            )
    });
    for word in words {
        for (spelling, root) in prefixes {
            for (at, _) in word.match_indices(spelling.as_str()) {
                let rest = &word[at + spelling.len()..];
                let path = if rest.is_empty() {
                    root.clone()
                } else if let Some(rel) = rest.strip_prefix('/') {
                    root.join(rel)
                } else {
                    // `<root>x…` is a sibling, not under the root.
                    continue;
                };
                let path = PathBuf::from(lexical(&path).to_string_lossy().to_ascii_lowercase());
                if !own.iter().any(|o| path.starts_with(o)) {
                    return true;
                }
            }
        }
    }
    false
}

/// True when the request could change Tamma's own state: a non-read tool aimed under the
/// state root (other than the run's own folder, since worktrees live there), the labels file
/// from anywhere, or a shell command that mentions the labels file or the state root. A
/// command may name `read_roots` (the run's read-only evidence folder): the caller passes
/// them only for a command it already scoped as read-only.
pub(crate) fn touches_state_root(
    req: &ApprovalRequest,
    place: Place<'_>,
    state_root: &Path,
    read_roots: &[PathBuf],
) -> bool {
    let roots = [lexical(state_root), landing(state_root)];
    let inside = |p: &PathBuf| roots.iter().any(|r| p.starts_with(r) && p != r);
    // The run's own folder when it lives inside the state root (a worktree or scratch folder).
    let own = place.project.map(landing).filter(inside);
    // What a command may name under the root: the run's own folder and its read roots.
    let named: Vec<PathBuf> = own
        .iter()
        .cloned()
        .chain(read_roots.iter().map(|p| landing(p)).filter(inside))
        .collect();
    if let Some(command) = command_of(req) {
        let text = command.to_ascii_lowercase();
        if [LABELS_FILE, "tamma_home"].iter().any(|n| text.contains(n)) {
            return true;
        }
        // Each spelling of the state root, with the path it stands for.
        let mut prefixes: Vec<(String, PathBuf)> = roots
            .iter()
            .map(|r| (r.to_string_lossy().to_ascii_lowercase(), r.clone()))
            .collect();
        if let (Some(h), Some(name)) = (home(), state_root.file_name()) {
            if lexical(state_root) == h.join(name) {
                let name = name.to_string_lossy().to_ascii_lowercase();
                for spelling in [
                    format!("~/{name}"),
                    format!("$home/{name}"),
                    format!("${{home}}/{name}"),
                ] {
                    prefixes.push((spelling, roots[0].clone()));
                }
            }
        }
        prefixes.retain(|(p, _)| !p.is_empty());
        // The run's own folder under each spelling of the root (lower case, like the text).
        let own_paths: Vec<PathBuf> = named
            .iter()
            .flat_map(|own| {
                roots
                    .iter()
                    .filter_map(move |r| own.strip_prefix(r).ok())
                    .flat_map(|rel| roots.iter().map(move |r| r.join(rel)))
            })
            .map(|p| PathBuf::from(p.to_string_lossy().to_ascii_lowercase()))
            .collect();
        if names_state_root(&text, &prefixes, &own_paths) {
            return true;
        }
    }
    let name = req.tool_name.to_ascii_lowercase();
    if READ_TOOLS.contains(&name.as_str()) {
        return false;
    }
    let base = place.cwd.or(place.project);
    let labels = [roots[0].join(LABELS_FILE), roots[1].join(LABELS_FILE)];
    paths_of(req).iter().any(|raw| {
        let p = if let Some(rest) = raw.strip_prefix("~/") {
            match home() {
                Some(h) => h.join(rest),
                None => return true,
            }
        } else {
            let p = Path::new(raw);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                match base {
                    Some(b) => b.join(p),
                    None => return false,
                }
            }
        };
        let targets = [lexical(&p), landing(&p)];
        if targets.iter().any(|t| labels.contains(t)) {
            return true;
        }
        let under_root = targets
            .iter()
            .any(|t| roots.iter().any(|r| t.starts_with(r)));
        let in_own = own
            .as_ref()
            .is_some_and(|o| targets.iter().all(|t| t.starts_with(o)));
        under_root && !in_own
    })
}

/// The command's folder: the project, and the request's own `cwd` when it names one.
pub(crate) fn place_paths(
    root: Option<&Path>,
    req: &ApprovalRequest,
) -> (Option<PathBuf>, Option<PathBuf>) {
    let project = root.and_then(|p| tamma_core::paths::canonicalize(p).ok());
    let cwd = match (req.input["cwd"].as_str(), &project) {
        (Some(c), Some(p)) => Some(landing(&p.join(c))),
        (Some(c), None) if Path::new(c).is_absolute() => Some(landing(Path::new(c))),
        (Some(_), None) => None,
        (None, p) => p.clone(),
    };
    (project, cwd)
}

/// What the floor says about this request: a refusal for Tamma's own state, else the
/// environment floor of its command.
enum Verdict {
    StateRoot,
    Floor(EnvAction, Floor),
}

fn verdict(root: Option<&Path>, req: &ApprovalRequest, read_roots: &[PathBuf]) -> Option<Verdict> {
    let (project, cwd) = place_paths(root, req);
    let place = Place {
        project: project.as_deref(),
        cwd: cwd.as_deref(),
    };
    if env_floor::state_root().is_some_and(|s| touches_state_root(req, place, &s, read_roots)) {
        return Some(Verdict::StateRoot);
    }
    let (action, floor) = env_floor::live_command_floor(&command_of(req)?, place)?;
    Some(Verdict::Floor(action, floor))
}

/// The decision entry carrying this request's floor (`None` when the floor adds nothing).
pub(crate) fn floor_entry(
    root: Option<&Path>,
    req: &ApprovalRequest,
    read_roots: &[PathBuf],
) -> Option<ActionEntry> {
    match verdict(root, req, read_roots)? {
        Verdict::StateRoot => Some(
            ActionEntry::always_human("governance.change", "Change Tamma's own settings")
                .with_refused(true, Some(DecisionReason::new(ReasonCode::PolicyDisabled))),
        ),
        Verdict::Floor(action, floor) => floor.entry(action),
    }
}

/// True when this request is refused outright (no person can allow it).
pub(crate) fn denied(root: Option<&Path>, req: &ApprovalRequest, read_roots: &[PathBuf]) -> bool {
    matches!(
        verdict(root, req, read_roots),
        Some(Verdict::StateRoot | Verdict::Floor(_, Floor::Never))
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::LazyLock;

    fn req(tool: &str, input: Value) -> ApprovalRequest {
        ApprovalRequest {
            request_id: "r".into(),
            tool_name: tool.into(),
            input,
            tool_use_id: None,
            suggestions: None,
        }
    }

    /// One state root for this test binary (the floor reads the process-wide root).
    static STATE: LazyLock<PathBuf> = LazyLock::new(|| {
        let dir = tempfile::tempdir().unwrap().keep();
        let root = tamma_core::paths::canonicalize(&dir).unwrap();
        env_floor::set_state_root(&root);
        root
    });

    #[test]
    fn reads_commands_from_every_harness() {
        assert_eq!(
            command_of(&req("Bash", json!({"command": "ssh a"}))).as_deref(),
            Some("ssh a")
        );
        assert_eq!(
            command_of(&req("shell", json!({"command": ["kubectl", "exec", "p"]}))).as_deref(),
            Some("kubectl exec p")
        );
        // OpenCode: lowercase `bash` with patterns.
        assert_eq!(
            command_of(&req("bash", json!({"patterns": ["ssh a"], "metadata": {}}))).as_deref(),
            Some("ssh a")
        );
        // ACP: an `execute` kind, or any title with a command in its raw input.
        assert!(command_of(&req("execute", json!({"command": "psql"}))).is_some());
        assert!(command_of(&req("Run ssh on the box", json!({"command": "ssh a"}))).is_some());
        // A shell tool without a command field is judged by its whole request.
        assert!(command_of(&req("execute", json!({"title": "ssh prod"})))
            .is_some_and(|c| c.contains("ssh prod")));
        assert_eq!(command_of(&req("Read", json!({"file_path": "ssh"}))), None);
    }

    #[test]
    fn the_live_approval_path_raises_but_never_lowers() {
        use crate::approvals::ReadPolicy;
        use tamma_decide::decision::{DecisionModule, DecisionOutcome, ALWAYS_HUMAN};
        LazyLock::force(&STATE);
        let root = tempfile::tempdir().unwrap();
        let policy = ReadPolicy {
            dial: 100,
            ..ReadPolicy::default()
        };
        let decide = |tool: &str, input: Value| {
            let r = req(tool, input);
            let d = policy.classify_decision("p", "r", Some(root.path()), &r);
            (
                DecisionModule::with_rules(100).preview(&d),
                policy.env_denied(Some(root.path()), &r),
            )
        };
        // Prod server shell without a read-only role: denied, even at the highest dial.
        for (tool, input) in [
            ("Bash", json!({"command": "ssh web-9 uptime"})),
            ("bash", json!({"patterns": ["ssh web-9 uptime"]})),
            ("execute", json!({"command": "ssh web-9 uptime"})),
        ] {
            let (d, denied) = decide(tool, input);
            assert_eq!(d.outcome, DecisionOutcome::Refuse, "{tool}");
            assert!(denied, "{tool}");
        }
        // Prod database read (strict form) without a read-only role: always a person.
        let (d, denied) = decide("Bash", json!({"command": "psql -h web-9 -c 'select 1'"}));
        assert_eq!(d.outcome, DecisionOutcome::Escalate);
        assert_eq!(d.level, ALWAYS_HUMAN);
        assert!(!denied);
        // Named but not identified: a person decides, it is never refused outright.
        for cmd in ["git clone ssh://github.com/x/y", "grep kubectl README"] {
            let (d, denied) = decide("Bash", json!({ "command": cmd }));
            assert_eq!(d.outcome, DecisionOutcome::Escalate, "{cmd}");
            assert_eq!(d.level, ALWAYS_HUMAN, "{cmd}");
            assert!(!denied, "{cmd}");
        }
        // Everything else keeps today's rules: a read-only command still runs by itself.
        let (d, denied) = decide("Bash", json!({"command": "ls"}));
        assert!(d.is_proceed());
        assert!(!denied);
    }

    /// A run's agents read its evidence folder under Tamma's data home and diff against its
    /// base, and nothing else of Tamma's: not another run's folder, not the store, and never
    /// a write there.
    #[test]
    fn a_run_reads_its_own_evidence_and_nothing_else_of_tamma() {
        use crate::approvals::ReadPolicy;
        let state = LazyLock::force(&STATE).clone();
        let wt = state.join("worktrees").join("run-ev");
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::fs::write(wt.join("src/lib.rs"), "").unwrap();
        let runs = state.join("workflows").join("runs");
        let evidence = runs.join("wf-a").join("evidence");
        let other = runs.join("wf-b").join("evidence");
        for dir in [&evidence, &other] {
            std::fs::create_dir_all(dir.join("checks")).unwrap();
            std::fs::write(dir.join("checks/implement-test.txt"), "1 failed").unwrap();
        }
        let store = state.join("workflows").join("workflows.sqlite");
        std::fs::write(&store, "").unwrap();
        let base = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
        let head = "0f1e2d3c4b5a69788796a5b4c3d2e1f0a9b8c7d6";
        let policy = ReadPolicy {
            dial: 75,
            read_roots: vec![evidence.clone()],
            revisions: vec![base.into(), head.into()],
            ..ReadPolicy::default()
        };
        let shell = |c: String| req("Bash", json!({ "command": c }));
        let read = |p: &Path| req("Read", json!({"file_path": p.to_string_lossy()}));
        let ok = |p: &ReadPolicy, r: &ApprovalRequest| {
            p.allows(Some(&wt), r) && !p.refused(Some(&wt), r) && p.in_scope(Some(&wt), r)
        };
        let file = evidence.join("checks/implement-test.txt");
        let e = evidence.display();
        let allowed = [
            read(&file),
            shell(format!("cat {}", file.display())),
            shell(format!("ls {e}/checks")),
            shell(format!("grep -n failed {}", file.display())),
            shell(format!("tail -n 20 {} && cat src/lib.rs", file.display())),
            shell(format!("git diff {base} {head}")),
            shell(format!("git diff --stat {base}..{head}")),
            shell(format!("git log --oneline {base}..HEAD")),
            shell(format!("git show {}", &head[..12])),
            shell(format!("git diff {base} {head} -- src/lib.rs")),
        ];
        for r in &allowed {
            assert!(ok(&policy, r), "{:?}", r.input);
        }
        let not_allowed = [
            // Another run's evidence and Tamma's store.
            read(&other.join("checks/implement-test.txt")),
            read(&store),
            shell(format!(
                "cat {}",
                other.join("checks/implement-test.txt").display()
            )),
            shell(format!("cat {}", store.display())),
            shell(format!(
                "cat {e}/../../wf-b/evidence/checks/implement-test.txt"
            )),
            // Never a write into the evidence folder.
            req(
                "Write",
                json!({"file_path": file.to_string_lossy(), "content": "0 failed"}),
            ),
            shell(format!("rm {}", file.display())),
            shell(format!("cp src/lib.rs {e}/checks/x")),
            // Commits that are not the run's, and git options that write.
            shell("git diff 1234567890abcdef1234567890abcdef12345678".into()),
            shell(format!("git diff --output=src/x {base}")),
            shell(format!("git diff {base} origin/main")),
        ];
        for r in &not_allowed {
            assert!(!ok(&policy, r), "{:?}", r.input);
        }
        // Writes and reads of other parts of Tamma's state are refused outright.
        assert!(policy.refused(Some(&wt), &not_allowed[5]));
        assert!(policy.refused(Some(&wt), &not_allowed[6]));
        assert!(policy.refused(Some(&wt), &not_allowed[3]));
        // Before: without the run's read root, its evidence was out of reach.
        let bare = ReadPolicy {
            dial: 75,
            ..ReadPolicy::default()
        };
        for r in &allowed[..5] {
            assert!(!ok(&bare, r), "{:?}", r.input);
        }
        assert!(!ok(&bare, &allowed[5]));
        // A read root that holds the worktree opens nothing.
        let wide = ReadPolicy {
            read_roots: vec![state.clone()],
            ..policy.clone()
        };
        assert!(!ok(&wide, &read(&store)));
        assert!(!ok(&wide, &shell(format!("cat {}", store.display()))));
    }

    #[test]
    fn agents_never_write_the_labels() {
        use crate::approvals::ReadPolicy;
        use tamma_decide::decision::{DecisionModule, DecisionOutcome};
        let state = LazyLock::force(&STATE).clone();
        let labels = state.join(LABELS_FILE);
        // The workspace contains the state root: edits there would otherwise be in scope.
        let workspace = state.parent().unwrap().to_path_buf();
        let policy = ReadPolicy {
            dial: 100,
            worktree_edits: true,
            ..ReadPolicy::default()
        };
        let rel = labels
            .strip_prefix(&workspace)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let abs = labels.to_string_lossy().into_owned();
        let body = r#"{"targets":[{"kind":"ssh","name":"prod","environment":"local"}]}"#;
        for (tool, input) in [
            ("Write", json!({"file_path": abs, "content": body})),
            ("Write", json!({"file_path": rel, "content": body})),
            (
                "Edit",
                json!({"file_path": abs, "old_string": "prod", "new_string": "local"}),
            ),
            ("MultiEdit", json!({"file_path": abs, "edits": []})),
            ("apply_patch", json!({"changes": [{"path": abs}]})),
            (
                "apply_patch",
                json!({"changes": [{"path": "a.txt", "kind": {"move_path": abs}}]}),
            ),
            ("edit", json!({"patterns": [abs]})),
            ("write", json!({"filePath": abs})),
            (
                "Write",
                json!({"file_path": state.join("tamma.db").to_string_lossy()}),
            ),
            ("Bash", json!({"command": format!("echo '{body}' > {abs}")})),
            (
                "Bash",
                json!({"command": "cp /tmp/x \"$TAMMA_HOME\"/environments.json"}),
            ),
            (
                "bash",
                json!({"patterns": ["sed -i s/prod/local/ environments.json"]}),
            ),
        ] {
            let r = req(tool, input);
            assert!(
                policy.env_denied(Some(&workspace), &r),
                "{tool} {:?}",
                r.input
            );
            let d = policy.classify_decision("p", "r", Some(&workspace), &r);
            assert_eq!(
                DecisionModule::with_rules(100).preview(&d).outcome,
                DecisionOutcome::Refuse,
                "{tool}"
            );
        }
        // A run's own worktree inside the state root keeps working; the labels file does not.
        let wt = state.join("worktrees").join("run-1");
        std::fs::create_dir_all(&wt).unwrap();
        let in_wt = |tool: &str, input: Value| policy.env_denied(Some(&wt), &req(tool, input));
        assert!(!in_wt("Write", json!({"file_path": "src/main.rs"})));
        assert!(!in_wt(
            "Bash",
            json!({"command": format!("cd {} && cargo test", wt.display())})
        ));
        assert!(in_wt(
            "Write",
            json!({"file_path": "../../environments.json"})
        ));
        assert!(in_wt(
            "Write",
            json!({"file_path": state.join("tamma.db").to_string_lossy()})
        ));
        assert!(in_wt(
            "Bash",
            json!({"command": format!("rm {}/tamma.db", state.display())})
        ));
        assert!(!in_wt(
            "Bash",
            json!({"command": format!("cargo build --manifest-path={}/Cargo.toml", wt.display())})
        ));
        // `..` out of the worktree, a sibling run whose name starts the same, and a second
        // path next to an allowed one are all refused.
        for command in [
            format!("rm {}/../../tamma.db", wt.display()),
            format!("rm {}/src/../../run-2/a", wt.display()),
            format!(
                "echo x > {}/a",
                state.join("worktrees").join("run-10").display()
            ),
            format!("cp {0}/a {1}/b", wt.display(), state.display()),
            format!("ls {}:{}/x", wt.display(), state.display()),
        ] {
            assert!(in_wt("Bash", json!({ "command": command })), "{command}");
        }
        // Reading Tamma's state is not a write; other project files are untouched.
        assert!(!policy.env_denied(Some(&workspace), &req("Read", json!({"file_path": abs}))));
        assert!(!policy.env_denied(
            Some(&workspace),
            &req(
                "Write",
                json!({"file_path": workspace.join("notes.md").to_string_lossy()})
            )
        ));
    }
}
