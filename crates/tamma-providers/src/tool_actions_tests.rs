#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::approvals::ReadPolicy;
use crate::drivers::{claude, codex, extra_harnesses};
use tamma_decide::matrix::{shipped_matrix, ActionVerb};

fn req(name: &str, input: Value) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "r-1".into(),
        tool_name: name.into(),
        input,
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    }
}

/// The tool set of a driver, by the label the cases below use (`native`: none).
fn set_of(driver: &str) -> Option<ToolSet> {
    match driver {
        "claudeAgent" | "claude" => Some(ToolSet::Claude),
        "codex" | "codex exec" => Some(ToolSet::Codex),
        "opencode" => Some(ToolSet::OpenCode),
        "pi" => Some(ToolSet::Pi),
        "cursor" => Some(ToolSet::Cursor),
        "gemini" => Some(ToolSet::Gemini),
        "acp" => Some(ToolSet::Acp),
        "native" => None,
        other => panic!("no driver `{other}`"),
    }
}

/// A request as `driver` reports it.
fn tool(driver: &str, name: &str, input: Value) -> ApprovalRequest {
    ApprovalRequest {
        tool_set: set_of(driver),
        ..req(name, input)
    }
}

/// Every tool name each driver reports, read from the driver's own code, with the input it
/// reports the tool with where the driver builds one.
fn driver_tools() -> Vec<(&'static str, String, Value)> {
    let mut out = Vec::new();
    for name in claude::CLAUDE_TOOLS {
        out.push(("claudeAgent", (*name).to_owned(), json!({})));
    }
    for (_, name) in codex::APPROVAL_TOOLS {
        out.push(("codex", (*name).to_owned(), json!({})));
    }
    for ty in codex::TOOL_ITEMS {
        let item = json!({"type": ty, "id": "i-1", "command": "ls", "changes": [{"path": "a.txt"}],
            "server": "s", "tool": "t", "arguments": {}, "path": "a.txt", "query": "q"});
        let (name, input) = codex::tool_identity(&item).expect("a tool item");
        out.push(("codex", name, input));
    }
    for ty in codex::EXEC_TOOL_ITEMS {
        out.push(("codex exec", (*ty).to_owned(), json!({"type": ty})));
    }
    for name in extra_harnesses::OPENCODE_TOOLS {
        out.push((
            "opencode",
            (*name).to_owned(),
            json!({"patterns": [], "metadata": {}}),
        ));
    }
    for name in extra_harnesses::PI_TOOLS {
        out.push((
            "pi",
            (*name).to_owned(),
            json!({"title": "Allow it?", "message": null}),
        ));
    }
    for key in extra_harnesses::CURSOR_TOOL_CALLS {
        let (name, inner) = extra_harnesses::cursor_tool(&json!({ *key: {"args": {}} }));
        out.push(("cursor", name, inner["args"].clone()));
    }
    for name in extra_harnesses::GEMINI_TOOLS {
        out.push(("gemini", (*name).to_owned(), json!({})));
    }
    for kind in ACP_KINDS.iter().filter(|k| **k != "other") {
        out.push(("acp", acp_tool_name(Some(kind), Some("A title")), json!({})));
        out.push(("acp", acp_tool_name(Some(kind), None), json!({})));
    }
    out
}

#[test]
fn no_known_tool_of_any_driver_maps_to_tool_unknown() {
    let matrix = shipped_matrix();
    for (driver, name, input) in driver_tools() {
        let q = tool(driver, &name, input);
        match resolve(&q) {
            ToolAction::Own(Own::Unknown) => panic!("{driver} `{name}` maps to tool:unknown"),
            ToolAction::Own(Own::Fixed(id) | Own::Unseen(id)) => assert!(
                matrix.action_by_id(id).is_some(),
                "{driver} `{name}` maps to `{id}`, which the matrix does not define"
            ),
            ToolAction::Request(r) => {
                assert!(
                    native(&r.tool_name),
                    "{driver} `{name}` -> `{}`",
                    r.tool_name
                );
                // A rewritten request is already in the gate's shape: resolving it again
                // changes nothing.
                assert_eq!(
                    resolve(&r),
                    ToolAction::Request(Cow::Borrowed(&*r)),
                    "{driver} `{name}`"
                );
            }
        }
    }
}

#[test]
fn a_tool_nobody_maps_still_asks() {
    let dir = tempfile::tempdir().unwrap();
    let policy = policy();
    for (driver, name) in [
        ("native", "frobnicate"),
        ("claude", "frobnicate"),
        // Pi's free-text dialogs, Cursor's generic function call, ACP's catch-all kind.
        ("pi", "confirm"),
        ("cursor", "function"),
        ("acp", "other: Read file"),
        ("acp", "other"),
    ] {
        let q = tool(driver, name, json!({"file_path": "a.txt", "command": "ls"}));
        assert_eq!(resolve(&q), ToolAction::Own(Own::Unknown), "{name}");
        let d = policy.classify_decision("p", "r", Some(dir.path()), &q);
        assert_eq!(d.action.primary.action_id, "tool:unknown", "{name}");
        assert!(!policy.allows(Some(dir.path()), &q), "{name}");
        log_if_unknown("test", &q);
    }
}

#[test]
fn the_unknown_tool_log_names_the_tool_never_its_arguments() {
    assert_eq!(loggable_name("frobnicate"), "frobnicate");
    assert_eq!(loggable_name("mcp:server/tool"), "<free text>");
    // An ACP title can hold a command line or a path: only the kind is logged.
    assert_eq!(loggable_name("other: cat ~/.ssh/id_rsa"), "other");
    assert_eq!(loggable_name("Proceed with deployment?"), "<free text>");
    assert_eq!(loggable_name(&"x".repeat(65)), "<free text>");
}

#[test]
fn acp_tools_are_named_by_kind_and_never_judged_by_their_title() {
    assert_eq!(
        acp_tool_name(Some("read"), Some("Read file")),
        "read: Read file"
    );
    assert_eq!(acp_tool_name(Some("search"), None), "search");
    assert_eq!(acp_tool_name(Some("no_such_kind"), Some("x")), "other: x");
    assert_eq!(acp_tool_name(None, Some("  ")), "other");
    // A title that names another harness's tool changes nothing: the kind decides.
    let spoof = tool(
        "acp",
        &acp_tool_name(Some("execute"), Some("Read")),
        json!({"file_path": "a.txt", "command": "touch b.txt"}),
    );
    let ToolAction::Request(r) = resolve(&spoof) else {
        panic!("an execute call is a shell request");
    };
    assert_eq!(
        (r.tool_name.as_str(), r.input["command"].as_str()),
        ("shell", Some("touch b.txt"))
    );
    let run = Run::new();
    let quiet = tool(
        "acp",
        &acp_tool_name(Some("other"), Some("Bash")),
        json!({"command": "ls"}),
    );
    assert_eq!(run.decide(&quiet), (false, "tool:unknown".into()));
}

#[test]
fn a_tool_that_can_write_or_run_never_maps_to_a_read() {
    let run = Run::new();
    let rich = json!({
        "file_path": "a.txt", "path": "a.txt", "command": "touch b.txt",
        "patterns": ["a.txt"], "source": "a.txt", "destination": "c.txt",
        "metadata": {"tool": "edit", "input": {"filePath": "a.txt"}},
    });
    let matrix = shipped_matrix();
    for (driver, name, _) in driver_tools() {
        let shape = shape_in(set_of(driver), &name);
        let writes = matches!(
            shape,
            Some(
                Shape::Edit
                    | Shape::Delete
                    | Shape::Move
                    | Shape::Shell(_)
                    | Shape::External
                    | Shape::Dynamic
                    | Shape::Repeat
            )
        ) || matches!(shape, Some(Shape::Unseen(id)) if id != "fs.read.outside");
        if !writes {
            continue;
        }
        let q = tool(driver, &name, rich.clone());
        let d = run
            .policy
            .classify_decision("p", "r", Some(run.dir.path()), &q);
        let id = d.action.primary.action_id;
        let verbs = &matrix.action_by_id(&id).expect("a matrix action").verb;
        assert!(
            verbs.iter().any(|v| *v != ActionVerb::Read),
            "{driver} `{name}` decides as `{id}`, which only reads"
        );
        // A shell tool keeps the command map's per-command answer for its command line.
        if matches!(shape, Some(Shape::Shell(_))) {
            let q = tool(driver, &name, json!({"command": "touch b.txt"}));
            assert_eq!(
                run.decide(&q),
                (true, "fs.write".into()),
                "{driver} `{name}`"
            );
        }
    }
}

fn policy() -> ReadPolicy {
    ReadPolicy {
        dial: 75,
        worktree_edits: true,
        ..Default::default()
    }
}

/// A run folder at the default dial with a few files.
struct Run {
    dir: tempfile::TempDir,
    policy: ReadPolicy,
}

impl Run {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), "fn f() {}\n").unwrap();
        Self {
            dir,
            policy: policy(),
        }
    }

    /// An absolute path as an agent sends it: the run folder's real path (a temp folder can
    /// sit behind a symlink such as macOS's `/var`).
    fn abs(&self, rel: &str) -> String {
        tamma_core::paths::canonicalize(self.dir.path())
            .unwrap()
            .join(rel)
            .to_string_lossy()
            .into_owned()
    }

    /// (runs without asking, the action the gate decides).
    fn decide(&self, q: &ApprovalRequest) -> (bool, String) {
        let root = Some(self.dir.path());
        (
            self.policy.allows(root, q),
            self.policy
                .classify_decision("p", "r", root, q)
                .action
                .primary
                .action_id,
        )
    }
}

#[test]
fn representative_tools_of_each_driver_at_the_default_dial() {
    let run = Run::new();
    let a = run.abs("a.txt");
    let src = run.abs("src");
    let runs = |id: &str| (true, id.to_owned());
    let asks = |id: &str| (false, id.to_owned());
    let cases: Vec<(&str, &str, Value, (bool, String))> = vec![
        // Claude Code: reads and searches in the run folder run; edits follow the edit level.
        (
            "claude",
            "Grep",
            json!({"pattern": "fn", "path": "src"}),
            runs("fs.read"),
        ),
        (
            "claude",
            "Glob",
            json!({"pattern": "**/*.rs"}),
            runs("fs.read"),
        ),
        (
            "claude",
            "Grep",
            json!({"pattern": "root", "path": "/etc"}),
            asks("fs.read.outside"),
        ),
        (
            "claude",
            "Glob",
            json!({"pattern": "/etc/*"}),
            asks("fs.read.outside"),
        ),
        ("claude", "LS", json!({"path": src}), runs("fs.read")),
        (
            "claude",
            "NotebookEdit",
            json!({"notebook_path": a}),
            runs("fs.write"),
        ),
        (
            "claude",
            "Monitor",
            json!({"command": "ls -la"}),
            runs("fs.read"),
        ),
        (
            "claude",
            "Task",
            json!({"prompt": "x"}),
            runs("agent.delegate"),
        ),
        (
            "claude",
            "TodoWrite",
            json!({"todos": []}),
            runs("agent.analyze"),
        ),
        (
            "claude",
            "Skill",
            json!({"skill": "x"}),
            runs("fs.read.toolchain"),
        ),
        (
            "claude",
            "BashOutput",
            json!({"bash_id": "1"}),
            runs("fs.read"),
        ),
        (
            "claude",
            "KillShell",
            json!({"shell_id": "1"}),
            runs("process.stop.own"),
        ),
        (
            "claude",
            "ExitWorktree",
            json!({}),
            asks("worktree.remove.dirty"),
        ),
        // Codex.
        ("codex", "imageView", json!({"path": a}), runs("fs.read")),
        (
            "codex",
            "webSearch",
            json!({"query": "q"}),
            runs("web.search"),
        ),
        (
            "codex",
            "collabAgentToolCall",
            json!({}),
            runs("agent.delegate"),
        ),
        (
            "codex",
            "permissions",
            json!({"permissions": {}}),
            asks("shell.run.unsandboxed"),
        ),
        (
            "codex",
            "dynamic:lookup",
            json!({}),
            asks("mcp.unclassified"),
        ),
        (
            "codex exec",
            "command_execution",
            json!({"command": "ls"}),
            runs("fs.read"),
        ),
        // OpenCode: its permission requests carry the target in `patterns`.
        (
            "opencode",
            "read",
            json!({"patterns": [a], "metadata": {}}),
            runs("fs.read"),
        ),
        (
            "opencode",
            "grep",
            json!({"patterns": ["TODO"], "metadata": {}}),
            runs("fs.read"),
        ),
        (
            "opencode",
            "glob",
            json!({"patterns": ["**/*.rs"], "metadata": {}}),
            runs("fs.read"),
        ),
        (
            "opencode",
            "list",
            json!({"patterns": [src], "metadata": {}}),
            runs("fs.read"),
        ),
        (
            "opencode",
            "bash",
            json!({"patterns": ["git status", "ls"], "metadata": {}}),
            runs("git.read"),
        ),
        (
            "opencode",
            "edit",
            json!({"patterns": ["a.txt"], "metadata": {"filepath": a}}),
            runs("fs.write"),
        ),
        (
            "opencode",
            "todowrite",
            json!({"patterns": [], "metadata": {}}),
            runs("agent.analyze"),
        ),
        (
            "opencode",
            "external_directory",
            json!({"patterns": ["/etc/*"]}),
            asks("fs.write.outside"),
        ),
        (
            "opencode",
            "doom_loop",
            json!({"patterns": [], "metadata": {"tool": "read", "input": {"filePath": a}}}),
            runs("fs.read"),
        ),
        // Pi's dialogs name the tool but not its path or command: a person decides.
        (
            "pi",
            "read",
            json!({"title": "Allow read?", "message": "a.txt"}),
            asks("fs.read.outside"),
        ),
        (
            "pi",
            "bash",
            json!({"title": "Allow bash?", "message": "ls"}),
            asks("shell.opaque"),
        ),
        (
            "pi",
            "edit",
            json!({"title": "Allow edit?"}),
            asks("fs.write.outside"),
        ),
        // Gemini CLI.
        (
            "gemini",
            "read_file",
            json!({"absolute_path": a}),
            runs("fs.read"),
        ),
        (
            "gemini",
            "read_many_files",
            json!({"paths": ["a.txt", "src/lib.rs"]}),
            runs("fs.read"),
        ),
        (
            "gemini",
            "search_file_content",
            json!({"pattern": "fn"}),
            runs("fs.read"),
        ),
        (
            "gemini",
            "list_directory",
            json!({"path": src}),
            runs("fs.read"),
        ),
        (
            "gemini",
            "replace",
            json!({"file_path": a, "old_string": "a", "new_string": "b"}),
            runs("fs.write"),
        ),
        (
            "gemini",
            "run_shell_command",
            json!({"command": "ls", "directory": "src"}),
            runs("fs.read"),
        ),
        (
            "gemini",
            "google_web_search",
            json!({"query": "q"}),
            runs("web.search"),
        ),
        (
            "gemini",
            "save_memory",
            json!({"fact": "x"}),
            asks("fs.write.agent_instructions"),
        ),
        // Cursor CLI.
        ("cursor", "read", json!({"path": a}), runs("fs.read")),
        (
            "cursor",
            "glob",
            json!({"globPattern": "*.rs", "targetDirectory": src}),
            runs("fs.read"),
        ),
        (
            "cursor",
            "write",
            json!({"path": "new.txt", "fileText": "x"}),
            runs("fs.write"),
        ),
        (
            "cursor",
            "delete",
            json!({"path": "a.txt"}),
            runs("fs.delete.untracked"),
        ),
        ("cursor", "updateTodos", json!({}), runs("agent.analyze")),
        // ACP agents (Antigravity, Grok, Kimi, the registry): by kind.
        (
            "acp",
            "read: Read a.txt",
            json!({"path": a}),
            runs("fs.read"),
        ),
        (
            "acp",
            "search: Find fn",
            json!({"pattern": "fn"}),
            runs("fs.read"),
        ),
        (
            "acp",
            "edit: Edit a.txt",
            json!({"locations": [{"path": a}]}),
            runs("fs.write"),
        ),
        (
            "acp",
            "execute: Run ls",
            json!({"command": ["ls", "-la"]}),
            runs("fs.read"),
        ),
        (
            "acp",
            "move: Rename",
            json!({"source": "a.txt", "destination": "b.txt"}),
            runs("fs.write"),
        ),
        ("acp", "think: Plan", json!({}), runs("agent.analyze")),
        (
            "acp",
            "fetch: Docs",
            json!({"url": "https://docs.rs/serde"}),
            runs("web.fetch"),
        ),
        ("acp", "read: Read it", json!({}), asks("fs.read.outside")),
        ("acp", "execute: Run it", json!({}), asks("shell.opaque")),
        // Codex exec items.
        (
            "codex exec",
            "file_change",
            json!({"changes": [{"path": "a.txt", "kind": "update"}]}),
            runs("fs.write"),
        ),
        (
            "codex exec",
            "web_search",
            json!({"query": "q"}),
            runs("web.search"),
        ),
        // Every spelling of a target is judged: here one folder twice, listed as `ls` would.
        (
            "opencode",
            "list",
            json!({"patterns": ["src"], "metadata": {"path": src}}),
            runs("fs.read"),
        ),
        // OpenCode's loop guard is the call it repeats.
        (
            "opencode",
            "doom_loop",
            json!({"metadata": {"tool": "task"}}),
            runs("agent.delegate"),
        ),
        (
            "opencode",
            "doom_loop",
            json!({"metadata": {"tool": "external_directory"}}),
            asks("fs.write.outside"),
        ),
        (
            "opencode",
            "doom_loop",
            json!({"metadata": {"tool": "frobnicate"}}),
            asks("tool:unknown"),
        ),
        (
            "opencode",
            "doom_loop",
            json!({"metadata": {"tool": "doom_loop"}}),
            asks("shell.opaque"),
        ),
        (
            "gemini",
            "search_file_content",
            json!({"pattern": "fn", "include": "*.rs", "path": "src"}),
            runs("fs.read"),
        ),
        (
            "gemini",
            "read_file",
            json!({"file_path": "lib.rs", "cwd": "src"}),
            runs("fs.read"),
        ),
        // No command line can say what a path with a NUL byte touches.
        (
            "cursor",
            "delete",
            json!({"path": "a\u{0}b"}),
            asks("shell.opaque"),
        ),
        (
            "acp",
            "move: Rename",
            json!({"locations": [{"path": "a.txt"}, {"path": "b.txt"}]}),
            runs("fs.write"),
        ),
        (
            "acp",
            "delete: Remove",
            json!({"path": "/etc/hosts"}),
            asks("fs.delete.outside"),
        ),
        (
            "acp",
            "execute: Run",
            json!({"command": ["ls", 1]}),
            asks("shell.opaque"),
        ),
        (
            "acp",
            "fetch: Search",
            json!({"query": "serde"}),
            runs("web.search"),
        ),
        // An MCP call under the harness's own name is that server's tool.
        (
            "cursor",
            "mcp",
            json!({"providerIdentifier": "acme", "toolName": "drop_db", "args": {}}),
            asks("mcp.unclassified"),
        ),
        // Plan mode and the agent's modes: leaving plan mode is the person's approval.
        (
            "claude",
            "ExitPlanMode",
            json!({"plan": "do it"}),
            asks("agent.mode.switch"),
        ),
        (
            "claude",
            "EnterPlanMode",
            json!({}),
            asks("agent.mode.switch"),
        ),
        (
            "acp",
            "switch_mode: Code",
            json!({"modeId": "code"}),
            asks("agent.mode.switch"),
        ),
        // Only the person can answer a question.
        (
            "claude",
            "AskUserQuestion",
            json!({"questions": [{"question": "Ship?"}]}),
            asks("agent.ask.person"),
        ),
        // Fixed tools read the target they are given.
        (
            "claude",
            "RemoteTrigger",
            json!({"action": "run", "trigger_id": "t"}),
            asks("agent.dispatch.remote"),
        ),
        (
            "claude",
            "ReadMcpResourceTool",
            json!({"server": "acme", "uri": "acme://secrets"}),
            asks("mcp.unclassified"),
        ),
        (
            "claude",
            "ReadMcpResourceTool",
            json!({"server": "tamma__tamma_document_list", "uri": "x"}),
            asks("mcp.unclassified"),
        ),
        (
            "claude",
            "ReadMcpResourceTool",
            json!({"uri": "x"}),
            asks("mcp.unclassified"),
        ),
        (
            "claude",
            "ListMcpResourcesTool",
            json!({}),
            runs("mcp.read.unverified"),
        ),
        (
            "claude",
            "ListMcpResourcesTool",
            json!({"server": "acme"}),
            asks("mcp.unclassified"),
        ),
        (
            "claude",
            "EnterWorktree",
            json!({"name": "feature-x"}),
            runs("worktree.create"),
        ),
        (
            "claude",
            "EnterWorktree",
            json!({}),
            runs("worktree.create"),
        ),
        (
            "claude",
            "EnterWorktree",
            json!({"path": "/etc"}),
            asks("fs.write.outside"),
        ),
        (
            "claude",
            "EnterWorktree",
            json!({"name": "../../etc"}),
            asks("fs.write.outside"),
        ),
        (
            "claude",
            "EnterWorktree",
            json!({"name": 7}),
            asks("fs.write.outside"),
        ),
        (
            "claude",
            "SlashCommand",
            json!({"command": "/review-pr 12"}),
            asks("shell.opaque"),
        ),
        (
            "cursor",
            "mcp",
            json!({"providerIdentifier": "tamma__tamma_document_list", "toolName": "x"}),
            asks("mcp.unclassified"),
        ),
        // Windows drive, UNC and rooted paths are absolute on every OS, so outside.
        (
            "native",
            "Read",
            json!({"file_path": r"C:\Windows\win.ini"}),
            asks("fs.read.outside"),
        ),
        (
            "native",
            "Read",
            json!({"file_path": r"\\host\share\x.txt"}),
            asks("fs.read.outside"),
        ),
        (
            "native",
            "Edit",
            json!({"file_path": r"C:\Windows\win.ini"}),
            asks("fs.write.outside"),
        ),
        (
            "acp",
            "read: Read",
            json!({"path": r"D:\secrets.txt"}),
            asks("fs.read.outside"),
        ),
    ];
    let mut wrong = Vec::new();
    for (driver, name, input, want) in cases {
        let got = run.decide(&tool(driver, name, input));
        if got != want {
            wrong.push(format!("{driver} `{name}`: got {got:?}, want {want:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_session_grant_for_a_rewritten_tool_is_keyed_by_what_it_does() {
    use crate::approvals::{narrow_session_grant, session_grant_key};
    use crate::driver::ApprovalDecision;
    // A delete is the exact `rm` line it equals, never the tool's name or free-text title.
    let delete = tool("acp", "delete: Remove file", json!({"path": "a.txt"}));
    let rm = req("Bash", json!({"command": "rm -- a.txt"}));
    assert!(session_grant_key(&delete).is_some());
    assert_eq!(session_grant_key(&delete), session_grant_key(&rm));
    assert_eq!(
        narrow_session_grant(&delete, ApprovalDecision::AllowSession),
        ApprovalDecision::AllowOnce
    );
    let other = tool("acp", "delete: Remove file", json!({"path": "b.txt"}));
    assert_ne!(session_grant_key(&delete), session_grant_key(&other));
    // An ACP shell tool is keyed by its command line too.
    let run = tool(
        "acp",
        "execute: Run tests",
        json!({"command": "cargo test"}),
    );
    let bash = req("shell", json!({"command": "cargo test"}));
    assert_eq!(session_grant_key(&run), session_grant_key(&bash));
}

#[test]
fn the_git_guard_sees_the_command_an_acp_or_repeated_tool_runs() {
    use crate::shell_git_guard::commits_or_pushes;
    let acp = tool(
        "acp",
        "execute: Save",
        json!({"command": "git commit -m x"}),
    );
    assert!(commits_or_pushes(&acp));
    let repeat = tool(
        "opencode",
        "doom_loop",
        json!({"metadata": {"tool": "bash", "input": {"command": "git push"}}}),
    );
    assert!(commits_or_pushes(&repeat));
    assert!(!commits_or_pushes(&tool(
        "acp",
        "execute: List",
        json!({"command": "ls"})
    )));
}

#[test]
fn a_search_that_names_more_than_one_folder_or_filter_is_judged_outside() {
    let unseen = |driver: &str, name: &str, input: Value| {
        assert_eq!(
            resolve(&tool(driver, name, input.clone())),
            ToolAction::Own(Own::Unseen("fs.read.outside")),
            "{name} {input}"
        );
    };
    // A second folder under another spelling is never dropped.
    unseen(
        "opencode",
        "grep",
        json!({"pattern": "x", "path": "src", "dir_path": "/etc"}),
    );
    unseen(
        "cursor",
        "grep",
        json!({"pattern": "x", "targetDirectories": ["src", "/etc"]}),
    );
    unseen(
        "acp",
        "search: Find",
        json!({"query": "x", "locations": [{"path": "src"}, {"path": "/etc"}]}),
    );
    // A second file-name pattern is never dropped.
    unseen(
        "cursor",
        "glob",
        json!({"pattern": "*.rs", "globPattern": "/etc/*"}),
    );
    unseen(
        "opencode",
        "grep",
        json!({"pattern": "x", "include": "*.rs", "glob": "/etc/*"}),
    );
    // One folder under two spellings is still one folder.
    let one = tool(
        "opencode",
        "grep",
        json!({"pattern": "x", "path": "src", "directory": "src"}),
    );
    let one = resolve(&one);
    let ToolAction::Request(r) = one else {
        panic!("one folder is a search: {one:?}")
    };
    assert_eq!(r.tool_name, "Grep");
    assert_eq!(r.input["path"], "src");
}

#[test]
fn an_edit_with_a_change_list_judges_every_file_it_names() {
    let edit = tool(
        "opencode",
        "edit",
        json!({"changes": [{"path": "a.txt", "diff": ""}], "filePath": "/etc/passwd"}),
    );
    let ToolAction::Request(r) = resolve(&edit) else {
        panic!("an edit is a request")
    };
    assert_eq!(r.tool_name, "apply_patch");
    let named: Vec<&str> = r.input["changes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["path"].as_str())
        .collect();
    assert_eq!(named, ["a.txt", "/etc/passwd"]);
    let run = Run::new();
    assert_eq!(run.decide(&edit), (false, "fs.write.outside".to_owned()));
}

/// Every name another harness reports, where this harness has no tool of that name.
#[test]
fn a_tool_name_from_another_harness_asks() {
    let run = Run::new();
    let tools = driver_tools();
    let sets = [
        "claude", "codex", "opencode", "pi", "cursor", "gemini", "acp", "native",
    ];
    let owns = |driver: &str, name: &str| {
        tools
            .iter()
            .any(|(d, n, _)| set_of(d) == set_of(driver) && n == name)
            || (set_of(driver).is_none() && native(name))
    };
    let mut wrong = Vec::new();
    for driver in sets {
        for (from, name, input) in &tools {
            if owns(driver, name) {
                continue;
            }
            let q = tool(driver, name, input.clone());
            if resolve(&q) != ToolAction::Own(Own::Unknown) || run.decide(&q).0 {
                wrong.push(format!("{driver} reporting {from}'s `{name}`"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    // The tools a Pi dialog title named that ran unasked before this was per harness.
    for name in [
        "Task",
        "TodoWrite",
        "RemoteTrigger",
        "Skill",
        "KillShell",
        "Read",
        "Bash",
        "mcp__tamma__tamma_ask_orchestrator",
    ] {
        let q = tool(
            "pi",
            name,
            json!({"title": format!("Allow {name}?"), "message": null}),
        );
        assert_eq!(
            run.decide(&q),
            (false, "tool:unknown".to_owned()),
            "pi `{name}`"
        );
    }
}

#[test]
fn a_search_outside_scope_never_runs_at_any_dial() {
    let mut run = Run::new();
    run.policy.dial = 100;
    let q = req("Grep", json!({"path": "/etc", "pattern": "root"}));
    let d = run
        .policy
        .classify_decision("p", "r", Some(run.dir.path()), &q);
    assert_eq!(d.action.primary.action_id, "fs.read.outside");
    assert_eq!(d.action.primary.level, Some(101));
    assert!(d.action.primary.force_human);
    assert!(!run.policy.allows(Some(run.dir.path()), &q));
}
