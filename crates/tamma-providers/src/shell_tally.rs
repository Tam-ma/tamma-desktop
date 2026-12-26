//! What a turn's shell commands did: how many ran, and the failures at the end of the turn
//! with each command and its error output. A turn's caller reads it to tell an agent that
//! cannot run commands at all (every command failing the same way) from a step that failed
//! (see `tamma_workflows::devruns::shell`). It stays on this computer: the result value only,
//! never an event.

use std::collections::HashMap;

use serde::Serialize;
use serde_json::Value;

/// The most failures kept from the end of a turn.
const MAX_FAILURES: usize = 16;
/// Calls started and not finished yet that are remembered (a misbehaving harness never grows
/// the map past this).
const MAX_OPEN: usize = 256;
const MAX_COMMAND_CHARS: usize = 200;
const MAX_ERROR_CHARS: usize = 1_500;

/// One failed shell command.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ShellFailure {
    pub command: String,
    pub error: String,
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// The shell commands of one turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ShellTally {
    /// Shell commands that finished.
    pub calls: u32,
    /// The failures since the last successful shell command (oldest first, bounded).
    pub trailing_failures: Vec<ShellFailure>,
    /// True only when Codex ran this turn with its closed list AND `~/.npmrc` existed.
    #[serde(default, skip_serializing_if = "is_false")]
    pub npmrc_closed: bool,
    /// The latest unresolved `npm`, `pnpm`, or Yarn 1 install failure caused by a closed
    /// `~/.npmrc`, preserved across unrelated commands until a later install succeeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub npmrc_failure: Option<ShellFailure>,
    #[serde(skip)]
    open: HashMap<String, String>,
}

fn clip(text: &str, max: usize) -> String {
    text.trim().chars().take(max).collect()
}

/// Keeps head and tail when `text` exceeds `max` characters so trailing error codes are not
/// lost behind leading warnings.
fn clip_error(text: &str, max: usize) -> String {
    let trimmed = text.trim();
    let count = trimmed.chars().count();
    if count <= max {
        return trimmed.to_owned();
    }
    let sep = "\n...\n";
    let keep = max.saturating_sub(sep.len());
    let head_len = keep / 2;
    let tail_len = keep - head_len;
    let head: String = trimmed.chars().take(head_len).collect();
    let tail: String = trimmed
        .chars()
        .skip(count.saturating_sub(tail_len))
        .collect();
    format!("{head}{sep}{tail}")
}

/// Wrappers that run the program named after them.
const WRAPPERS: &[&str] = &["sudo", "env", "time", "exec", "nohup"];

/// Package-manager install subcommands that may need credentials from `~/.npmrc`.
const NPM_INSTALL_SUBS: &[&str] = &["install", "i", "ci", "add", "update", "up", "upgrade"];
const PNPM_INSTALL_SUBS: &[&str] = &["install", "i", "add", "update", "up", "fetch"];
const YARN_INSTALL_SUBS: &[&str] = &["install", "add", "up", "upgrade"];

fn split_simple_commands(command: &str) -> Vec<&str> {
    let bytes = command.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        match quote {
            Some(q) => {
                if c == b'\\' && q == b'"' {
                    i += 1;
                } else if c == q {
                    quote = None;
                }
            }
            None => match c {
                b'\\' => i += 1,
                b'\'' | b'"' => quote = Some(c),
                b';' | b'|' | b'&' => {
                    let prev = i.checked_sub(1).map(|p| bytes[p]);
                    let next = bytes.get(i + 1).copied();
                    let redirection = (c == b'&'
                        && (matches!(prev, Some(b'>' | b'<')) || next == Some(b'>')))
                        || (c == b'|' && prev == Some(b'>'));
                    if !redirection {
                        parts.push(&command[start..i]);
                        if c != b';' && matches!(next, Some(b'&' | b'|')) {
                            i += 1;
                        }
                        start = i + 1;
                    }
                }
                _ => {}
            },
        }
        i += 1;
    }
    parts.push(&command[start.min(command.len())..]);
    parts.into_iter().filter(|p| !p.trim().is_empty()).collect()
}

fn simple_words(command: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                word.extend(chars.by_ref().take_while(|&q| q != '\''));
            }
            '"' => {
                in_word = true;
                while let Some(q) = chars.next() {
                    match q {
                        '"' => break,
                        '\\' => word.extend(chars.next()),
                        _ => word.push(q),
                    }
                }
            }
            '\\' => {
                in_word = true;
                word.extend(chars.next());
            }
            c if c.is_whitespace() => {
                if in_word {
                    out.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        out.push(word);
    }
    out.into_iter()
        .skip_while(|w| (w.contains('=') && !w.starts_with('=')) || WRAPPERS.contains(&w.as_str()))
        .collect()
}

fn normalized_program(word: &str) -> String {
    let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
    let lower = base.to_ascii_lowercase();
    for ext in [".cmd", ".exe", ".bat"] {
        if let Some(stripped) = lower.strip_suffix(ext) {
            return stripped.to_owned();
        }
    }
    lower
}

/// Returns `(manager, is_registry_subcommand)` if `command` runs `npm`, `pnpm`, or `yarn`.
fn npm_manager_invocation(command: &str) -> Option<(String, bool)> {
    for part in split_simple_commands(command) {
        let words = simple_words(part);
        let Some(first) = words.first() else {
            continue;
        };
        let prog = normalized_program(first);
        if !matches!(prog.as_str(), "npm" | "pnpm" | "yarn") {
            continue;
        }
        let mut iter = words[1..].iter().map(String::as_str);
        let mut sub: Option<&str> = None;
        while let Some(arg) = iter.next() {
            if matches!(
                arg,
                "--prefix" | "-C" | "--dir" | "--cwd" | "--registry" | "--userconfig"
            ) {
                let _ = iter.next();
                continue;
            }
            if arg.starts_with('-') {
                continue;
            }
            sub = Some(arg);
            break;
        }
        let install_sub = match (prog.as_str(), sub) {
            ("npm", Some(s)) => NPM_INSTALL_SUBS.contains(&s),
            ("pnpm", Some(s)) => PNPM_INSTALL_SUBS.contains(&s),
            // Bare `yarn` (with or without flags) runs `yarn install`.
            ("yarn", None) => true,
            ("yarn", Some(s)) => YARN_INSTALL_SUBS.contains(&s),
            _ => false,
        };
        return Some((prog, install_sub));
    }
    None
}

/// Whether `output` shows a direct OS permission refusal while reading `.npmrc`.
fn is_direct_npmrc_permission_error(lower: &str) -> bool {
    let denied = [
        "eperm",
        "eacces",
        "operation not permitted",
        "permission denied",
        "access is denied",
    ]
    .iter()
    .any(|m| lower.contains(m));
    let names_npmrc = [
        "/.npmrc",
        "\\.npmrc",
        "'.npmrc'",
        "\".npmrc\"",
        "path .npmrc",
        "open .npmrc",
    ]
    .iter()
    .any(|m| lower.contains(m));
    denied && names_npmrc
}

/// Whether `output` shows a package-manager registry authentication failure (401 / ENEEDAUTH).
/// Yarn 2+ (`YN0041`) is excluded because Yarn Berry does not read `~/.npmrc`.
fn is_registry_auth_error(lower: &str) -> bool {
    if lower.contains("yn0041") {
        return false;
    }
    let explicit = [
        "code e401",
        "code eneedauth",
        "unable to authenticate",
        "err_pnpm_fetch_401",
        "err_pnpm_no_auth",
        "this request requires auth credentials",
    ]
    .iter()
    .any(|m| lower.contains(m));
    if explicit {
        return true;
    }
    let mentions_401 = lower.contains("401 unauthorized")
        || lower.contains("unauthorized - 401")
        || lower.contains("401 (unauthorized)")
        || lower.contains("response code: 401");
    let pm_shaped = lower.contains("npm err!")
        || lower.contains("npm error")
        || lower.contains("err_pnpm")
        || lower.contains("request failed \"401 unauthorized\"")
        || lower.contains("request failed \\\"401 unauthorized\\\"")
        || lower.contains("401 unauthorized - get ")
        || lower.contains("401 unauthorized - put ")
        || lower.contains("unauthorized - 401")
        || lower.contains("response code: 401");
    mentions_401 && pm_shaped
}

/// Narrowly recognises a failed `npm`, `pnpm`, or Yarn 1 install command that may be caused by
/// `~/.npmrc` being closed: either a direct permission error reading `.npmrc`, or a registry
/// 401/auth error on a package-manager install command. Non-install commands (`npm view`,
/// `npm audit`, `npm whoami`, `npm test`), Yarn 2+ (`YN0041`), and ordinary failures (`E404`,
/// `ERESOLVE`, `ETIMEDOUT`, non-`.npmrc` `EACCES`) return `false`.
pub fn is_closed_npmrc_failure(command: &str, output: &str) -> bool {
    let Some((_, install_sub)) = npm_manager_invocation(command) else {
        return false;
    };
    let lower = output.to_ascii_lowercase();
    if is_direct_npmrc_permission_error(&lower) {
        return true;
    }
    install_sub && is_registry_auth_error(&lower)
}

/// The command text of a shell tool call, or `None` when the tool is not a shell tool. Only a
/// shell tool's name counts: another tool with a `command` argument (an MCP tool, say) does
/// not run the agent's shell, and its errors say nothing about it.
fn shell_command(name: &str, input: &Value) -> Option<String> {
    if !crate::env_access::SHELL_TOOLS.contains(&name.to_ascii_lowercase().as_str()) {
        return None;
    }
    let field = ["command", "cmd", "commands"]
        .iter()
        .find_map(|k| input.get(*k))
        .and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Array(items) => {
                let parts: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
                (!parts.is_empty()).then(|| parts.join(" "))
            }
            _ => None,
        });
    Some(field.unwrap_or_else(|| name.to_owned()))
}

impl ShellTally {
    /// A tool call started.
    pub fn started(&mut self, call_id: &str, name: &str, input: &Value) {
        if let Some(command) = shell_command(name, input) {
            if self.open.len() < MAX_OPEN {
                self.open
                    .insert(call_id.to_owned(), clip(&command, MAX_COMMAND_CHARS));
            }
        }
    }

    /// A tool call finished: a shell command's result is counted.
    pub fn completed(&mut self, call_id: &str, output: &str, is_error: bool) {
        let Some(command) = self.open.remove(call_id) else {
            return;
        };
        self.calls = self.calls.saturating_add(1);
        if is_error {
            let error = clip_error(output, MAX_ERROR_CHARS);
            if is_closed_npmrc_failure(&command, output) {
                self.npmrc_failure = Some(ShellFailure {
                    command: command.clone(),
                    error: error.clone(),
                });
            }
            self.trailing_failures.push(ShellFailure { command, error });
            if self.trailing_failures.len() > MAX_FAILURES {
                self.trailing_failures.remove(0);
            }
        } else {
            self.trailing_failures.clear();
            if npm_manager_invocation(&command).is_some_and(|(_, reg)| reg) {
                self.npmrc_failure = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn counts_shell_commands_and_keeps_the_failures_after_the_last_success() {
        let mut t = ShellTally::default();
        t.started("1", "Bash", &json!({"command": "echo hi"}));
        t.started("2", "Read", &json!({"file_path": "a"}));
        t.completed("2", "contents", false);
        t.completed("1", "Exit code 1", true);
        t.started("3", "shell", &json!({"command": ["npm", "test"]}));
        t.completed("3", "Exit code 1\n", true);
        assert_eq!(t.calls, 2);
        assert_eq!(
            t.trailing_failures,
            [
                ShellFailure {
                    command: "echo hi".into(),
                    error: "Exit code 1".into()
                },
                ShellFailure {
                    command: "npm test".into(),
                    error: "Exit code 1".into()
                },
            ]
        );
        assert_eq!(
            serde_json::to_value(&t).unwrap(),
            json!({"calls": 2, "trailing_failures": [
                {"command": "echo hi", "error": "Exit code 1"},
                {"command": "npm test", "error": "Exit code 1"}
            ]})
        );
        // A success clears the trailing failures; the count goes on.
        t.started("4", "Bash", &json!({"command": "ls"}));
        t.completed("4", "a b", false);
        assert_eq!((t.calls, t.trailing_failures.len()), (3, 0));
        // Unknown and non-shell calls are not counted.
        t.completed("nope", "x", true);
        assert_eq!(t.calls, 3);
        // A tool with a `command` argument is not a shell tool unless its name says so.
        t.started("5", "mcp__deploy__trigger", &json!({"command": "deploy"}));
        t.completed("5", "denied", true);
        t.started("6", "Task", &json!({"command": "review"}));
        t.completed("6", "error", true);
        assert_eq!((t.calls, t.trailing_failures.len()), (3, 0));
    }

    #[test]
    fn closed_npmrc_failure_is_narrowly_recognized_and_preserved_across_other_commands() {
        let cases_match = [
            (
                "npm install",
                "npm error code E401\nnpm error Unable to authenticate, your authentication token seems to be invalid.",
            ),
            (
                "cd web && npm ci",
                "npm ERR! code ENEEDAUTH\nnpm ERR! need auth This command requires you to be logged in.",
            ),
            (
                "npm install",
                "npm error Error: EPERM: operation not permitted, open '/home/dev/.npmrc'",
            ),
            (
                "pnpm install",
                "ERR_PNPM_FETCH_401 GET https://registry.example.test/pkg: Unauthorized - 401",
            ),
            (
                "yarn",
                "error An unexpected error occurred: \"https://registry.example.test/pkg: Request failed \\\"401 Unauthorized\\\"\"",
            ),
            (
                "pnpm run build",
                "Error: EACCES: permission denied, open '/home/dev/.npmrc'",
            ),
        ];
        for (cmd, err) in cases_match {
            assert!(is_closed_npmrc_failure(cmd, err), "should match: {cmd}");
        }

        // Ordinary failures, non-install commands, and Yarn 2+ (which never reads ~/.npmrc) must
        // never be misclassified.
        let cases_no_match = [
            (
                "yarn add @scope/pkg",
                "YN0041: Invalid authentication (401 Unauthorized)",
            ),
            (
                "npm view @scope/pkg",
                "npm error code E401\nnpm error Unable to authenticate",
            ),
            (
                "npm audit",
                "npm error code E401\nnpm error Unable to authenticate",
            ),
            (
                "npm whoami",
                "npm error code ENEEDAUTH\nnpm error need auth",
            ),
            (
                "npm install missing-pkg",
                "npm error code E404\nnpm error 404 Not Found - GET https://registry.npmjs.org/missing-pkg",
            ),
            (
                "npm install",
                "npm error code ERESOLVE\nnpm error ERESOLVE unable to resolve dependency tree",
            ),
            (
                "npm install",
                "npm ERR! network request failed, reason: ETIMEDOUT",
            ),
            (
                "npm install -g pnpm",
                "npm ERR! Error: EACCES: permission denied, mkdir '/usr/local/lib/node_modules/pnpm'",
            ),
            (
                "npm test",
                "FAIL test/auth.test.js\nExpected 401 Unauthorized\nnpm ERR! code E401",
            ),
            (
                "pnpm test",
                "AssertionError: received ERR_PNPM_FETCH_401 in mock output",
            ),
            (
                "cargo test",
                "Error: EPERM: operation not permitted, open '/home/dev/.npmrc'",
            ),
            (
                "curl https://registry.example.test/",
                "HTTP/1.1 401 Unauthorized",
            ),
        ];
        for (cmd, err) in cases_no_match {
            assert!(
                !is_closed_npmrc_failure(cmd, err),
                "must not match: {cmd}: {err}"
            );
        }

        // Preserved across long warnings (> 1500 chars) and later unrelated commands, then cleared
        // if a subsequent install succeeds.
        let mut tally = ShellTally::default();
        let long_err = format!(
            "{}\nnpm error code E401\nnpm error Unable to authenticate",
            "npm warn deprecated foo@1.0.0\n".repeat(80)
        );
        tally.started("1", "shell", &json!({"command": "npm install"}));
        tally.completed("1", &long_err, true);
        assert!(tally.npmrc_failure.is_some());
        assert!(tally.npmrc_failure.as_ref().unwrap().error.contains("E401"));
        tally.started("2", "shell", &json!({"command": "ls"}));
        tally.completed("2", "package.json", false);
        assert!(tally.trailing_failures.is_empty());
        assert!(tally.npmrc_failure.is_some());
        tally.started("3", "shell", &json!({"command": "npm install --offline"}));
        tally.completed("3", "added 1 package", false);
        assert!(tally.npmrc_failure.is_none());
    }

    /// Starts a tiny local HTTP stand-in registry on `127.0.0.1:0` requiring a stand-in bearer
    /// token (never a real token): returns 401 without it, 200 with it, and 404 for `/missing-*`.
    fn start_standin_registry(
        expected_token: &'static str,
        requests: usize,
    ) -> (u16, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let auth_header = format!("authorization: bearer {expected_token}");
            for _ in 0..requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let is_missing = first_line.contains("/missing-");
                let authed = req.to_ascii_lowercase().contains(&auth_header);
                let resp = if is_missing {
                    "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: 21\r\nConnection: close\r\n\r\n{\"error\":\"not found\"}"
                } else if authed {
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 27\r\nConnection: close\r\n\r\n{\"name\":\"standin\",\"ok\":true}"
                } else {
                    "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer\r\nContent-Type: application/json\r\nContent-Length: 35\r\nConnection: close\r\n\r\n{\"error\":\"authentication required\"}"
                };
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        (port, handle)
    }

    #[test]
    fn standin_registry_wants_login_and_auth_failure_is_recognized() {
        use std::io::{Read, Write};
        use std::net::TcpStream;

        const STANDIN_TOKEN: &str = "standin-test-token-not-real";
        let (port, server) = start_standin_registry(STANDIN_TOKEN, 2);

        // 1) Without the stand-in token (as when `~/.npmrc` is closed), registry returns 401.
        let mut s1 = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s1.write_all(b"GET /standin-pkg HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut resp1 = String::new();
        s1.read_to_string(&mut resp1).unwrap();
        assert!(resp1.starts_with("HTTP/1.1 401 Unauthorized"), "{resp1}");

        // 2) With the stand-in token, registry accepts the request.
        let mut s2 = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s2.write_all(
            format!(
                "GET /standin-pkg HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {STANDIN_TOKEN}\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
        let mut resp2 = String::new();
        s2.read_to_string(&mut resp2).unwrap();
        assert!(resp2.starts_with("HTTP/1.1 200 OK"), "{resp2}");
        server.join().unwrap();

        // Feed the resulting npm 401 failure into ShellTally.
        let mut tally = ShellTally::default();
        tally.started("c1", "shell", &json!({"command": "npm install"}));
        tally.completed(
            "c1",
            &format!(
                "npm error code E401\nnpm error 401 Unauthorized - GET http://127.0.0.1:{port}/standin-pkg - authentication required"
            ),
            true,
        );
        assert!(tally.npmrc_failure.is_some());
    }

    /// Real `npm` check for phase 2 against the local stand-in registry (no real token, no
    /// external network): confirms real `npm install` failure output when `~/.npmrc` is closed
    /// is recognized, while an ordinary 404 failure is not.
    #[ignore = "runs real npm against local stand-in registry; run in phase 2 with --ignored"]
    #[test]
    fn real_npm_against_local_standin_registry_is_recognized() {
        const STANDIN_TOKEN: &str = "standin-test-token-not-real";
        let (port, server) = start_standin_registry(STANDIN_TOKEN, 20);
        let tmp = tempfile::tempdir().unwrap();
        let closed_home = tmp.path().join("closed-home");
        let empty_home = tmp.path().join("empty-home");
        let ws = tmp.path().join("ws");
        let cache = tmp.path().join("cache");
        std::fs::create_dir_all(&closed_home).unwrap();
        std::fs::create_dir_all(&empty_home).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(
            closed_home.join(".npmrc"),
            format!("//127.0.0.1:{port}/:_authToken={STANDIN_TOKEN}\n"),
        )
        .unwrap();
        std::fs::write(
            ws.join(".npmrc"),
            format!("registry=http://127.0.0.1:{port}/\n"),
        )
        .unwrap();
        std::fs::write(
            ws.join("package.json"),
            r#"{"name":"standin-app","version":"1.0.0","dependencies":{"standin-pkg":"1.0.0"}}"#,
        )
        .unwrap();

        let run_npm = |home: &std::path::Path, args: &[&str]| {
            let out = std::process::Command::new("npm")
                .args(args)
                .current_dir(&ws)
                .env("HOME", home)
                .env("USERPROFILE", home)
                .env("NPM_CONFIG_CACHE", &cache)
                .output()
                .expect("npm must be installed for phase 2 test");
            let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
            combined.push('\n');
            combined.push_str(&String::from_utf8_lossy(&out.stderr));
            (out.status.success(), combined)
        };

        // 1) Without readable `~/.npmrc` token: npm fails with 401 and must be recognized.
        let (ok, output_401) = run_npm(&empty_home, &["install", "--no-audit", "--no-fund"]);
        assert!(!ok, "expected 401 failure: {output_401}");
        assert!(
            is_closed_npmrc_failure("npm install", &output_401),
            "real npm 401 output was not recognized:\n{output_401}"
        );

        // 2) On Unix, with `~/.npmrc` unreadable (0o000): npm fails and must be recognized.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let npmrc = closed_home.join(".npmrc");
            std::fs::set_permissions(&npmrc, std::fs::Permissions::from_mode(0o000)).unwrap();
            let unreadable = std::fs::read_to_string(&npmrc).is_err();
            let (ok_perm, output_perm) =
                run_npm(&closed_home, &["install", "--no-audit", "--no-fund"]);
            std::fs::set_permissions(&npmrc, std::fs::Permissions::from_mode(0o600)).unwrap();
            if unreadable {
                assert!(
                    !ok_perm,
                    "expected failure with unreadable .npmrc: {output_perm}"
                );
                assert!(
                    is_closed_npmrc_failure("npm install", &output_perm),
                    "real npm unreadable-.npmrc output was not recognized:\n{output_perm}"
                );
            }
        }

        // 3) Ordinary 404 failure must NOT be misclassified.
        let (ok_404, output_404) = run_npm(
            &empty_home,
            &["install", "missing-pkg", "--no-audit", "--no-fund"],
        );
        assert!(!ok_404, "expected 404 failure: {output_404}");
        assert!(
            !is_closed_npmrc_failure("npm install missing-pkg", &output_404),
            "ordinary 404 failure was falsely classified:\n{output_404}"
        );

        drop(server);
    }
}
