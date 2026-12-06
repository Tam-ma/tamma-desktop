//! Act events: the record of what an agent or Tamma did, never what it saw or wrote.
//!
//! This module is the single source of truth for the `ACT.*` event family. The contract in
//! prose, with every field, is `docs/spec/ACT-EVENTS.md`; the two must change together.
//!
//! The rule: every action (a tool call of any provider's agent, or something Tamma does in a
//! run's checkout) is an event that names the act — the action id, the program, the path, the
//! commit sha — and never carries content: no command output, file contents, diffs, request or
//! response bodies, prompts, query strings or environment values. Sizes stand in for content.
//! No stored event names a network host: command lines show `[HOST]`, and a web fetch records
//! only its scheme and the class of its target (loopback, LAN, public, …).
//!
//! Every act event carries `actionId`, `level`, `decision`, `workflowId`, `threadId`, `turnId`
//! and `toolCallId` in its payload (the last is `null` for what a turn's end observes), and is
//! tagged `workflowId`, `threadId` and `turnId` (plus `projectId` when known), so a thread's own
//! acts are one tag query.

use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

/// A tool call started (any provider, any tool).
pub const TOOL_STARTED: &str = "ACT.TOOL.STARTED";
/// A tool call ended: status, duration, sizes, exit code, decision.
pub const TOOL_COMPLETED: &str = "ACT.TOOL.COMPLETED";
/// Files in the checkout changed during one tool call (or by a turn's end), read from the
/// worktree itself: catches edits made by shell commands too.
pub const FILES_CHANGED: &str = "ACT.FILES.CHANGED";
/// One new commit on a branch of the checkout.
pub const GIT_COMMITTED: &str = "ACT.GIT.COMMITTED";
pub const GIT_BRANCH_CREATED: &str = "ACT.GIT.BRANCH_CREATED";
pub const GIT_BRANCH_DELETED: &str = "ACT.GIT.BRANCH_DELETED";
pub const GIT_BRANCH_SWITCHED: &str = "ACT.GIT.BRANCH_SWITCHED";
pub const GIT_MERGED: &str = "ACT.GIT.MERGED";
pub const GIT_REBASED: &str = "ACT.GIT.REBASED";
pub const GIT_RESET: &str = "ACT.GIT.RESET";
pub const GIT_TAGGED: &str = "ACT.GIT.TAGGED";
pub const GIT_STASHED: &str = "ACT.GIT.STASHED";
pub const GIT_FETCHED: &str = "ACT.GIT.FETCHED";
pub const GIT_PULLED: &str = "ACT.GIT.PULLED";
pub const GIT_PUSHED: &str = "ACT.GIT.PUSHED";
pub const GIT_WORKTREE_ADDED: &str = "ACT.GIT.WORKTREE_ADDED";
pub const GIT_WORKTREE_REMOVED: &str = "ACT.GIT.WORKTREE_REMOVED";
/// The provider's session for a turn started (new or resumed).
pub const SESSION_STARTED: &str = "ACT.SESSION.STARTED";
/// A turn's session ended (completed, failed or cut off).
pub const SESSION_ENDED: &str = "ACT.SESSION.ENDED";
/// The MCP servers Tamma configured for a turn (names and transport only).
pub const MCP_CONFIGURED: &str = "ACT.MCP.CONFIGURED";
/// The MCP servers the provider reported and their status (connected, failed, needs sign-in).
pub const MCP_STATUS: &str = "ACT.MCP.STATUS";
/// Plugins, skills, slash commands and sub-agents the provider reported loaded for a session.
pub const PLUGINS_LOADED: &str = "ACT.PLUGINS.LOADED";
/// The OS sandbox for a turn was set up (profile and what it allows).
pub const SANDBOX_CREATED: &str = "ACT.SANDBOX.CREATED";
/// A command ran with the sandbox turned off, and the decision that allowed it.
pub const SANDBOX_BYPASSED: &str = "ACT.SANDBOX.BYPASSED";
/// The turn's sandbox was torn down.
pub const SANDBOX_REMOVED: &str = "ACT.SANDBOX.REMOVED";
/// Tamma itself started a program (its own git, a check, a dev server, a helper), outside any
/// agent's tool call. Recorded by [`crate::process::Cmd`] and the git runner.
pub const PROCESS_STARTED: &str = "ACT.PROCESS.STARTED";

/// The act event types Tamma's own acts use ([`crate::act_own`]).
pub const OWN_TYPES: &[&str] = &[PROCESS_STARTED];

/// Every act event type, for filters and the contract test.
pub const ALL_TYPES: &[&str] = &[
    TOOL_STARTED,
    TOOL_COMPLETED,
    FILES_CHANGED,
    GIT_COMMITTED,
    GIT_BRANCH_CREATED,
    GIT_BRANCH_DELETED,
    GIT_BRANCH_SWITCHED,
    GIT_MERGED,
    GIT_REBASED,
    GIT_RESET,
    GIT_TAGGED,
    GIT_STASHED,
    GIT_FETCHED,
    GIT_PULLED,
    GIT_PUSHED,
    GIT_WORKTREE_ADDED,
    GIT_WORKTREE_REMOVED,
    SESSION_STARTED,
    SESSION_ENDED,
    MCP_CONFIGURED,
    MCP_STATUS,
    PLUGINS_LOADED,
    SANDBOX_CREATED,
    SANDBOX_BYPASSED,
    SANDBOX_REMOVED,
    PROCESS_STARTED,
];

/// Tag keys every act event carries (`projectId` too, when the turn has one).
pub const TAG_WORKFLOW: &str = crate::event::tag_keys::WORKFLOW_ID;
pub const TAG_THREAD: &str = "threadId";
pub const TAG_TURN: &str = "turnId";
pub const TAG_PROJECT: &str = crate::event::tag_keys::PROJECT_ID;

/// Payload fields every act event carries.
pub const REQUIRED_FIELDS: &[&str] = &[
    "actionId",
    "level",
    "decision",
    "workflowId",
    "threadId",
    "turnId",
    "toolCallId",
];

/// Most paths listed in one event; the rest are counted in `more`.
pub const MAX_PATHS: usize = 50;
/// Most items in any other list (commits, servers, plugins); the rest are counted.
pub const MAX_ITEMS: usize = 50;
/// Longest redacted command line kept.
pub const MAX_COMMAND_CHARS: usize = 300;
/// Longest name, path, ref or subject line kept.
pub const MAX_NAME_CHARS: usize = 200;

/// Payload keys that would carry content. No act event may have one, at any depth.
pub const CONTENT_KEYS: &[&str] = &[
    "stdout",
    "stderr",
    "output",
    "body",
    "diff",
    "patch",
    "content",
    "contents",
    "text",
    "env",
    "environment",
    "input",
    "arguments",
    "result",
    "query",
    "prompt",
    "old_string",
    "new_string",
    "message",
];

/// How a governed action was allowed or stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Ran without asking anyone: Tamma's level allowed it, or the provider ran it on its own.
    Auto,
    /// A person was asked and allowed it.
    Asked,
    /// Refused by Tamma, by a person, or by a timeout.
    Denied,
    /// Not answered yet: only on `ACT.TOOL.STARTED`, when the harness reports the call before
    /// it asks Tamma. `ACT.TOOL.COMPLETED` always carries the final decision.
    Pending,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Decision::Auto => "auto",
            Decision::Asked => "asked",
            Decision::Denied => "denied",
            Decision::Pending => "pending",
        }
    }
}

/// Text clipped to `max` characters on a character boundary.
pub fn clip(text: &str, max: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn env_assignment() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"\b([A-Z_][A-Z0-9_]*)=("[^"]*"|'[^']*'|\S+)"#)
            .expect("constant env-assignment regex compiles")
    })
}

/// Network endpoints in a command line, which stored events never name: URL authorities (with
/// any credentials), `user@host` targets, IP addresses, and bare domain names that end in a
/// common top-level domain (file names such as `build.sh` or `lib.rs` don't).
fn host_patterns() -> &'static [(Regex, &'static str)] {
    static RE: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    RE.get_or_init(|| {
        [
            (r"(?i)\b([a-z][a-z0-9+.-]*)://[^\s'\x22/?#]*", "$1://[HOST]"),
            (r"(?i)\b[a-z0-9._%+-]+@[a-z0-9.-]*[a-z0-9]", "[HOST]"),
            (r"\b\d{1,3}(\.\d{1,3}){3}\b", "[HOST]"),
            (r"(?i)\[[0-9a-f]*:[0-9a-f:.]*\]", "[HOST]"),
            (
                r"(?i)\b(?:[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.)+(?:com|org|net|io|dev|ai|co|cloud|example|invalid|test|internal|local|gov|edu|info|biz|xyz|tech|site|online|me|tv|gg|uk|de|eu|us|ca|au|jp|cn|ru|fr|nl|br|ch|se|no|es|it|pl|kr)\b",
                "[HOST]",
            ),
        ]
        .into_iter()
        .map(|(re, to)| (Regex::new(re).expect("constant host regex compiles"), to))
        .collect()
    })
}

/// `text` with every network endpoint replaced by `[HOST]`.
pub fn without_hosts(text: &str) -> String {
    host_patterns().iter().fold(text.to_owned(), |t, (re, to)| {
        re.replace_all(&t, *to).into_owned()
    })
}

/// A path as an act event shows it: relative to `root` when inside it, else with home folders
/// replaced by `~` and other absolute paths redacted ([`crate::redact::redact_local_paths`]).
pub fn shown_path(path: &str, root: Option<&Path>) -> String {
    let p = Path::new(path);
    if let Some(rel) = root.and_then(|r| p.strip_prefix(r).ok()) {
        let rel = rel.to_string_lossy();
        return clip(if rel.is_empty() { "." } else { &rel }, MAX_NAME_CHARS);
    }
    let homed = crate::homes::scrub_with_homes(path, &[]);
    clip(&crate::redact::redact_local_paths(&homed), MAX_NAME_CHARS)
}

/// A command line as an act event shows it: the checkout's own folder shortened to `.`,
/// credentials and environment values redacted, home folders as `~`, other absolute paths
/// redacted, clipped.
pub fn shown_command(command: &str, root: Option<&Path>) -> String {
    let mut text = command.replace(['\n', '\r'], " ; ");
    if let Some(r) = root.map(|r| r.to_string_lossy().into_owned()) {
        if !r.is_empty() {
            text = text.replace(&r, ".");
        }
    }
    let text = env_assignment().replace_all(&text, "$1=[REDACTED]");
    let text = without_hosts(&text);
    let text = crate::redact::redact(&text);
    let text = crate::homes::scrub_with_homes(&text, &[]);
    clip(&crate::redact::redact_local_paths(&text), MAX_COMMAND_CHARS)
}

/// Words that run the next word as the program.
const PREFIXES: &[&str] = &[
    "sudo", "env", "time", "nice", "nohup", "command", "exec", "builtin",
];

/// The program a command line runs first: its first word after environment assignments and
/// prefixes such as `sudo` or `env`, as a bare name.
pub fn program_of(command: &str) -> Option<String> {
    let first = command
        .split(['\n', ';', '|', '&'])
        .map(str::trim)
        .find(|s| !s.is_empty())?;
    let word = first
        .split_whitespace()
        .map(|w| w.trim_matches(['"', '\'', '(', ')']))
        .find(|w| !w.is_empty() && !env_assignment().is_match(w) && !PREFIXES.contains(w))?;
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
    (!name.is_empty()).then(|| clip(name, MAX_NAME_CHARS))
}

/// The scheme and host of a URL, parsed as a browser would (credentials, port, path, query and
/// fragment dropped). The host is for classifying the target only; act events never store it.
/// `None` when the URL doesn't parse or has no host.
pub fn url_parts(url: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(url.trim()).ok()?;
    let host = parsed.host_str().filter(|h| !h.is_empty())?;
    Some((parsed.scheme().to_owned(), host.to_ascii_lowercase()))
}

/// The first `cap` items and how many were left out.
pub fn capped<T>(mut items: Vec<T>, cap: usize) -> (Vec<T>, usize) {
    let more = items.len().saturating_sub(cap);
    items.truncate(cap);
    (items, more)
}

/// The content-carrying keys found anywhere in `payload` (empty for a valid act event).
pub fn content_keys(payload: &Value) -> Vec<String> {
    let mut found = Vec::new();
    walk(payload, &mut found);
    found
}

fn walk(v: &Value, found: &mut Vec<String>) {
    match v {
        Value::Object(map) => {
            for (k, x) in map {
                if CONTENT_KEYS.contains(&k.as_str()) {
                    found.push(k.clone());
                }
                walk(x, found);
            }
        }
        Value::Array(items) => items.iter().for_each(|x| walk(x, found)),
        _ => {}
    }
}

/// The required fields missing from `payload` (empty for a valid act event).
pub fn missing_fields(payload: &Value) -> Vec<&'static str> {
    REQUIRED_FIELDS
        .iter()
        .copied()
        .filter(|f| payload.get(*f).is_none())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn commands_lose_secrets_env_values_and_local_paths() {
        let root = Path::new("/w/repo");
        let shown = shown_command(
            "API_TOKEN=abc123 curl -H 'Authorization: Bearer sk-live-1234567890abcdef' /w/repo/src",
            Some(root),
        );
        assert!(!shown.contains("abc123"), "{shown}");
        assert!(!shown.contains("sk-live-1234567890abcdef"), "{shown}");
        assert!(shown.contains("API_TOKEN=[REDACTED]"), "{shown}");
        assert!(shown.contains("./src"), "{shown}");
        let long = "x".repeat(1000);
        assert_eq!(
            shown_command(&long, None).chars().count(),
            MAX_COMMAND_CHARS
        );
        assert_eq!(shown_command("a\nb", None), "a ; b");
    }

    #[test]
    fn programs_skip_assignments_and_prefixes() {
        assert_eq!(
            program_of("FOO=1 sudo /usr/bin/git push").as_deref(),
            Some("git")
        );
        assert_eq!(program_of("  ; ls -la | wc").as_deref(), Some("ls"));
        assert_eq!(program_of("env"), None);
        assert_eq!(program_of(""), None);
    }

    #[test]
    fn urls_give_scheme_and_host_for_classification() {
        assert_eq!(
            url_parts("https://user:pw@Example.com:8443/a/b?token=x#f"),
            Some(("https".into(), "example.com".into()))
        );
        assert_eq!(url_parts("not a url"), None);
        assert_eq!(url_parts("file:///etc"), None);
        // Parsed as a browser would: a `/` ends the authority, so this has no valid port and is
        // dropped whole rather than split into a guessed host and a password fragment.
        assert_eq!(url_parts("https://user:pa/ss@evil.example/x"), None);
    }

    #[test]
    fn commands_name_no_host() {
        for (command, gone) in [
            (
                "curl -s https://user:pw@api.vendor-one.example/v1?k=1",
                "vendor-one",
            ),
            ("ssh deploy@build.vendor.io uptime", "vendor"),
            ("ping 10.1.2.3", "10.1.2.3"),
            ("curl http://[fe80::1]:8080/", "fe80"),
            ("dig mirror.vendor.org", "vendor"),
            ("curl https://docs.rs/serde", "docs.rs"),
            ("git push git@github.com:o/r.git", "github"),
        ] {
            let shown = shown_command(command, None);
            assert!(!shown.contains(gone), "{command} -> {shown}");
            assert!(shown.contains("[HOST]"), "{command} -> {shown}");
        }
        assert_eq!(
            shown_command("cargo build && ./build.sh lib.rs a.txt", None),
            "cargo build && ./build.sh lib.rs a.txt"
        );
    }

    #[test]
    fn paths_are_relative_inside_the_root_and_redacted_outside() {
        let root = Path::new("/w/repo");
        assert_eq!(shown_path("/w/repo/src/a.rs", Some(root)), "src/a.rs");
        assert_eq!(shown_path("/w/repo", Some(root)), ".");
        assert_eq!(shown_path("src/a.rs", Some(root)), "src/a.rs");
        let outside = shown_path("/srv/data/team/secret.txt", Some(root));
        assert!(!outside.contains("team"), "{outside}");
    }

    #[test]
    fn caps_count_what_they_leave_out() {
        assert_eq!(capped(vec![1, 2, 3], 2), (vec![1, 2], 1));
        assert_eq!(capped(vec![1], 2), (vec![1], 0));
        assert_eq!(clip("abc", 2), "a…");
    }

    #[test]
    fn content_and_required_field_checks() {
        let bad = json!({"a": [{"stdout": "x"}], "body": 1});
        let mut keys = content_keys(&bad);
        keys.sort();
        assert_eq!(keys, vec!["body", "stdout"]);
        assert!(missing_fields(&json!({})).len() == REQUIRED_FIELDS.len());
        assert_eq!(Decision::Auto.as_str(), "auto");
        assert_eq!(Decision::Asked.as_str(), "asked");
        assert_eq!(Decision::Denied.as_str(), "denied");
        assert_eq!(Decision::Pending.as_str(), "pending");
        assert_eq!(ALL_TYPES.len(), 26);
        for t in ALL_TYPES {
            assert!(crate::event::EventType::parse(t).is_ok(), "{t}");
        }
    }
}
