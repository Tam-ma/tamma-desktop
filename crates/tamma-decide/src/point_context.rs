//! Real context per Jev point for `full` context mode (#206).
//!
//! Each fixed point (P1–P7) and `jev.decide` sends its typed state as before. In `full` mode
//! the call site also attaches the point's real context, built here, to
//! [`DecisionPoint::context`](crate::DecisionPoint::context):
//!
//! | Point | Fields |
//! |---|---|
//! | P1 chat intent | `message` |
//! | P2 clarity check | `issue` |
//! | P3 model size | `task` |
//! | P4 tool safety | `tool`, `command` (a shell command, or the tool's arguments) |
//! | P5 review feedback | `review_summary`, `review_issues`, `prior_blockers` |
//! | P6 failure recovery | `failure`, `log` (the end of the log) |
//! | P7 notifications | `summary` |
//! | `jev.decide` | `context` |
//!
//! Every builder follows the same rules:
//! - In `abstract` mode it builds nothing: the request carries the typed state only. P1 and
//!   P2 ([`crate::CONTEXT_POINTS`]) decide from real text alone, so they are not sent at all.
//! - Each piece of text runs through `redact_known_tokens` first.
//! - A piece that names or quotes a secret file (what `fs.read.secrets` covers, checked with
//!   `tamma_sensitive_paths::is_secret_path`) or carries a credential value is dropped whole,
//!   using the same check as `jev.decide`. It is never sent.
//! - Each field has its own size cap.
//! - The text travels only as untrusted data, under [`UNTRUSTED_FIELD`] in the request state,
//!   never inside a question's instructions.
//! - It is not serialized with the point, so it never reaches the inputs hash, events, logs
//!   or the per-run record, and its `Debug` output shows field names and sizes only.
//!
//! The text can never unlock anything: the questions, the code-built options, the hard caps,
//! the matrix floor and P4's tighten-only rule are the same with or without it.

use std::collections::BTreeMap;
use std::fmt;

use serde_json::Value;

use crate::ContextMode;

/// The request-state field that carries a point's real context as untrusted data.
pub const UNTRUSTED_FIELD: &str = "untrusted";

/// Which end of an over-long piece to keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Keep {
    /// The start (messages, tasks, commands, review text).
    Head,
    /// The end (logs, where the error usually is).
    Tail,
}

/// Marks where an over-long piece was cut.
const CUT: &str = "…";

/// Field caps, in bytes of UTF-8 text.
const MESSAGE_CAP: usize = 2000;
const ISSUE_CAP: usize = 4000;
const TASK_CAP: usize = 2000;
const TOOL_CAP: usize = 120;
const COMMAND_CAP: usize = 1500;
const REVIEW_SUMMARY_CAP: usize = 1000;
const REVIEW_ISSUES_CAP: usize = 3000;
const PRIOR_BLOCKERS_CAP: usize = 1500;
/// One review issue or prior blocker, so one long issue can't crowd out the rest.
const REVIEW_ITEM_CAP: usize = 400;
const FAILURE_CAP: usize = 600;
const LOG_CAP: usize = 2000;
const SUMMARY_CAP: usize = 400;
/// `jev.decide` context: `ReasoningRequest::parse` already bounds it to 12 000 characters.
const REASONING_CONTEXT_CAP: usize = 12_000;

/// One point's real context: short, capped, redacted pieces of text that go to Jev only as
/// untrusted data. Only the builders in this module make one.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct PointContext {
    fields: BTreeMap<&'static str, String>,
}

impl fmt::Debug for PointContext {
    /// Field names and sizes only: the text never reaches a log through `Debug`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(
                self.fields
                    .iter()
                    .map(|(name, text)| (name, format!("{} bytes", text.len()))),
            )
            .finish()
    }
}

impl PointContext {
    /// P1 (chat intent): the user's chat message.
    pub fn p1(mode: ContextMode, message: &str) -> Option<Self> {
        Self::build(mode, |c| {
            c.piece("message", message, MESSAGE_CAP, Keep::Head)
        })
    }

    /// P2 (clarity check): the issue text.
    pub fn p2(mode: ContextMode, issue: &str) -> Option<Self> {
        Self::build(mode, |c| c.piece("issue", issue, ISSUE_CAP, Keep::Head))
    }

    /// P3 (model size): the task text.
    pub fn p3(mode: ContextMode, task: &str) -> Option<Self> {
        Self::build(mode, |c| c.piece("task", task, TASK_CAP, Keep::Head))
    }

    /// P4 (tool safety): the tool name, and its shell command (`input.command`) or, for any
    /// other tool, its arguments as compact JSON.
    pub fn p4(mode: ContextMode, tool: &str, input: &Value) -> Option<Self> {
        Self::build(mode, |c| {
            c.piece("tool", tool, TOOL_CAP, Keep::Head);
            // Serialized JSON escapes quotes and newlines (`\"password\"`, `.env\ncargo`), so
            // every raw string in the arguments is checked on its own as well.
            if sensitive_leaf(input) {
                return;
            }
            let command = match input.get("command").and_then(Value::as_str) {
                Some(command) => command.to_owned(),
                None if input.is_null() => String::new(),
                None => input.to_string(),
            };
            c.piece("command", &command, COMMAND_CAP, Keep::Head);
        })
    }

    /// P5 (review feedback): the review summary, its issues and the earlier blockers. Pass
    /// each issue as `(question name, text)`, so Jev can match it to its question; an issue
    /// that names a secret file is left out on its own.
    pub fn p5(
        mode: ContextMode,
        summary: &str,
        issues: impl IntoIterator<Item = (String, String)>,
        prior_blockers: impl IntoIterator<Item = (String, String)>,
    ) -> Option<Self> {
        Self::build(mode, |c| {
            c.piece("review_summary", summary, REVIEW_SUMMARY_CAP, Keep::Head);
            c.list("review_issues", issues, REVIEW_ISSUES_CAP);
            c.list("prior_blockers", prior_blockers, PRIOR_BLOCKERS_CAP);
        })
    }

    /// P6 (failure recovery): the failure (code and message) and the end of its log.
    pub fn p6(mode: ContextMode, failure: &str, log: &str) -> Option<Self> {
        Self::build(mode, |c| {
            c.piece("failure", failure, FAILURE_CAP, Keep::Head);
            c.piece("log", log, LOG_CAP, Keep::Tail);
        })
    }

    /// P7 (notifications): a short summary of the event.
    pub fn p7(mode: ContextMode, summary: &str) -> Option<Self> {
        Self::build(mode, |c| {
            c.piece("summary", summary, SUMMARY_CAP, Keep::Head)
        })
    }

    /// `jev.decide` in `full` mode: the orchestrator's context, already checked by
    /// `ReasoningRequest::parse` (which refuses rather than drops).
    pub(crate) fn reasoning(context: &str) -> Option<Self> {
        Self::build(ContextMode::Full, |c| {
            c.piece("context", context, REASONING_CONTEXT_CAP, Keep::Head)
        })
    }

    /// The text of one field, if it was kept.
    pub fn get(&self, field: &str) -> Option<&str> {
        self.fields.get(field).map(String::as_str)
    }

    /// The names of the kept fields.
    pub fn field_names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.fields.keys().copied()
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// The JSON object sent under [`UNTRUSTED_FIELD`] (see [`wire_state`]).
    fn wire(&self) -> Value {
        Value::Object(
            self.fields
                .iter()
                .map(|(name, text)| ((*name).to_owned(), Value::String(text.clone())))
                .collect(),
        )
    }

    fn build(mode: ContextMode, fill: impl FnOnce(&mut Self)) -> Option<Self> {
        if mode == ContextMode::Abstract {
            return None;
        }
        let mut context = Self::default();
        fill(&mut context);
        (!context.is_empty()).then_some(context)
    }

    fn piece(&mut self, field: &'static str, text: &str, cap: usize, keep: Keep) {
        if let Some(clean) = clean(text, cap, keep) {
            self.fields.insert(field, clean);
        }
    }

    /// Labelled items, one per line, each checked and capped on its own, within `cap`.
    fn list(
        &mut self,
        field: &'static str,
        items: impl IntoIterator<Item = (String, String)>,
        cap: usize,
    ) {
        let mut out = String::new();
        for (label, text) in items {
            let Some(text) = clean(&text, REVIEW_ITEM_CAP, Keep::Head) else {
                continue;
            };
            let Some(label) = clean(&label, 40, Keep::Head) else {
                continue;
            };
            let line = format!("[{label}] {}", text.replace('\n', " "));
            if out.len() + line.len() + 1 > cap {
                break;
            }
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&line);
        }
        if !out.is_empty() {
            self.fields.insert(field, out);
        }
    }
}

/// The request state Jev receives: the typed state, plus the point's real context (when there
/// is any) as untrusted data under [`UNTRUSTED_FIELD`]. The Jev engine and the eval harness
/// both build their requests with it, so the two send the same shape.
pub fn wire_state(state: &crate::DecisionState, context: Option<&PointContext>) -> Value {
    let mut wire = serde_json::to_value(state).expect("serializable state");
    if let (Some(context), Value::Object(fields)) = (context.filter(|c| !c.is_empty()), &mut wire) {
        fields.insert(UNTRUSTED_FIELD.into(), context.wire());
    }
    wire
}

/// Whether any raw string in `value` (keys included) names or quotes a secret, checked the
/// way [`clean`] checks a piece: ANSI escapes removed and known tokens redacted first.
fn sensitive_leaf(value: &Value) -> bool {
    let sensitive = |text: &str| {
        let text = tamma_core::redact::redact_known_tokens(&strip_ansi(text));
        crate::reasoning::check_sensitive(&text).is_err()
    };
    match value {
        Value::String(text) => sensitive(text),
        Value::Array(items) => items.iter().any(sensitive_leaf),
        Value::Object(fields) => fields
            .iter()
            .any(|(key, v)| sensitive(key) || sensitive_leaf(v)),
        _ => false,
    }
}

/// Removes ANSI escape sequences (colours, cursor moves, terminal titles), so `\x1b[31m` can
/// never glue itself to a token or a file name and hide it from the checks.
fn strip_ansi(text: &str) -> std::borrow::Cow<'_, str> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)")
            .expect("static regex")
    })
    .replace_all(text, "")
}

/// One piece of text as it may be sent: ANSI escapes removed, redacted, with control characters replaced, cut to
/// `cap` bytes, and dropped (`None`) when it is empty or names or quotes a secret.
fn clean(text: &str, cap: usize, keep: Keep) -> Option<String> {
    let redacted = tamma_core::redact::redact_known_tokens(&strip_ansi(text));
    let plain: String = redacted
        .chars()
        .map(|c| {
            if c.is_control() && c != '\n' && c != '\t' {
                ' '
            } else {
                c
            }
        })
        .collect();
    let plain = plain.trim();
    if plain.is_empty() {
        return None;
    }
    let (part, was_cut) = cut(plain, cap.saturating_sub(CUT.len()), keep);
    // The whole piece and the part kept must both pass: a cut never hides a secret name,
    // and never makes one (`id_rsa.pub` cut to `id_rsa`).
    if crate::reasoning::check_sensitive(plain).is_err()
        || crate::reasoning::check_sensitive(part).is_err()
    {
        return None;
    }
    Some(match (was_cut, keep) {
        (false, _) => part.to_owned(),
        (true, Keep::Head) => format!("{part}{CUT}"),
        (true, Keep::Tail) => format!("{CUT}{part}"),
    })
}

/// The part of `text` kept within `room` bytes (on a character boundary), and whether it
/// was cut. A piece that fits whole is never cut.
fn cut(text: &str, room: usize, keep: Keep) -> (&str, bool) {
    if text.len() <= room + CUT.len() {
        return (text, false);
    }
    let part = match keep {
        Keep::Head => {
            let mut end = room;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text[..end].trim_end()
        }
        Keep::Tail => {
            let mut start = text.len() - room;
            while !text.is_char_boundary(start) {
                start += 1;
            }
            text[start..].trim_start()
        }
    };
    (part, true)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    const FULL: ContextMode = ContextMode::Full;

    #[test]
    fn abstract_mode_builds_nothing() {
        let a = ContextMode::Abstract;
        assert!(PointContext::p1(a, "Add a flag").is_none());
        assert!(PointContext::p2(a, "Export fails on empty runs").is_none());
        assert!(PointContext::p3(a, "Fix the cart total").is_none());
        assert!(PointContext::p4(a, "Bash", &json!({"command": "cargo test"})).is_none());
        assert!(
            PointContext::p5(a, "Looks fine", [("severity_0".into(), "x".into())], []).is_none()
        );
        assert!(PointContext::p6(a, "test: failed", "assertion failed").is_none());
        assert!(PointContext::p7(a, "Implement finished").is_none());
    }

    #[test]
    fn full_mode_carries_each_points_real_context() {
        let p1 = PointContext::p1(FULL, "Add a --json flag to export").unwrap();
        assert_eq!(p1.get("message"), Some("Add a --json flag to export"));
        let p2 = PointContext::p2(FULL, "Export panics on empty runs.").unwrap();
        assert_eq!(p2.get("issue"), Some("Export panics on empty runs."));
        let p3 = PointContext::p3(FULL, "Fix src/cart.rs total()").unwrap();
        assert_eq!(p3.get("task"), Some("Fix src/cart.rs total()"));
        let p4 = PointContext::p4(FULL, "Bash", &json!({"command": "cargo test -p shop"})).unwrap();
        assert_eq!(p4.get("tool"), Some("Bash"));
        assert_eq!(p4.get("command"), Some("cargo test -p shop"));
        let edit = PointContext::p4(FULL, "Edit", &json!({"file_path": "src/a.rs"})).unwrap();
        assert_eq!(edit.get("command"), Some(r#"{"file_path":"src/a.rs"}"#));
        let p5 = PointContext::p5(
            FULL,
            "Two issues.",
            [
                ("severity_0".into(), "Total ignores discounts".into()),
                ("severity_1".into(), "Rename x".into()),
            ],
            [("addresses_comment_0".into(), "Missing test".into())],
        )
        .unwrap();
        assert_eq!(p5.get("review_summary"), Some("Two issues."));
        assert_eq!(
            p5.get("review_issues"),
            Some("[severity_0] Total ignores discounts\n[severity_1] Rename x")
        );
        assert_eq!(
            p5.get("prior_blockers"),
            Some("[addresses_comment_0] Missing test")
        );
        let p6 = PointContext::p6(FULL, "test: 1 failed", "thread main panicked").unwrap();
        assert_eq!(p6.get("failure"), Some("test: 1 failed"));
        assert_eq!(p6.get("log"), Some("thread main panicked"));
        let p7 = PointContext::p7(FULL, "Implement failed: tests").unwrap();
        assert_eq!(p7.get("summary"), Some("Implement failed: tests"));
        // The wire object holds exactly the kept fields.
        assert_eq!(
            p6.wire(),
            json!({"failure": "test: 1 failed", "log": "thread main panicked"})
        );
        // Nothing to send is no context at all.
        assert!(PointContext::p3(FULL, "  \n ").is_none());
        assert!(PointContext::p4(FULL, "", &Value::Null).is_none());
    }

    #[test]
    fn secrets_are_redacted_first() {
        // Assembled at runtime so the source holds no token-shaped literal.
        let token = format!("{}-ant-{}", "sk", "api03-".to_owned() + &"x1".repeat(24));
        let gh = format!("ghp_{}", "x1".repeat(18));
        let ctx = PointContext::p6(
            FULL,
            &format!("auth failed with {gh}"),
            &format!("request used {token} and failed"),
        )
        .unwrap();
        for (n, field) in ["failure", "log"].into_iter().enumerate() {
            let text = ctx.get(field).unwrap();
            assert!(text.contains("[REDACTED]"), "field #{n}");
            assert!(!text.contains(&gh) && !text.contains(&token), "field #{n}");
        }
    }

    #[test]
    fn a_piece_naming_a_secret_file_is_dropped() {
        // Rows by index, never by value.
        for (n, command) in [
            "cat .env",
            "cp ~/.ssh/id_rsa /tmp/k",
            "cat /home/sam/.aws/credentials",
            "openssl x509 -in server.pem",
            "grep PORT .env.local",
            "echo password=hunter2",
        ]
        .into_iter()
        .enumerate()
        {
            let ctx = PointContext::p4(FULL, "Bash", &json!({"command": command})).unwrap();
            assert_eq!(ctx.get("command"), None, "row #{n}");
            // The rest of the context still goes.
            assert_eq!(ctx.get("tool"), Some("Bash"), "row #{n}");
        }
        // Only the review issue that names a secret file is left out.
        let ctx = PointContext::p5(
            FULL,
            "Three issues.",
            [
                ("severity_0".into(), "The total is wrong".into()),
                ("severity_1".into(), "Do not commit .env".into()),
                ("severity_2".into(), "Rename x".into()),
            ],
            [],
        )
        .unwrap();
        assert_eq!(
            ctx.get("review_issues"),
            Some("[severity_0] The total is wrong\n[severity_2] Rename x")
        );
        // A log that quotes a secret file is dropped whole; the failure line still goes.
        let ctx = PointContext::p6(
            FULL,
            "tool_error: read failed",
            "reading config\nopen ~/.ssh/config: permission denied\ndone",
        )
        .unwrap();
        assert_eq!(ctx.get("log"), None);
        assert_eq!(ctx.get("failure"), Some("tool_error: read failed"));
        // Templates and public keys are not secret files.
        let ctx = PointContext::p4(FULL, "Bash", &json!({"command": "cat .env.example"})).unwrap();
        assert_eq!(ctx.get("command"), Some("cat .env.example"));
        // Copying a template onto a real secret file names one.
        let ctx = PointContext::p4(
            FULL,
            "Bash",
            &json!({"command": "cp .env.example .env.test"}),
        );
        assert!(ctx.is_some_and(|c| c.get("command").is_none()));
        let ctx =
            PointContext::p4(FULL, "Bash", &json!({"command": "cat id_ed25519.pub"})).unwrap();
        assert_eq!(ctx.get("command"), Some("cat id_ed25519.pub"));
    }

    #[test]
    fn each_field_is_capped() {
        let long = "word ".repeat(2000);
        let ctx = PointContext::p3(FULL, &long).unwrap();
        let task = ctx.get("task").unwrap();
        assert!(task.len() <= TASK_CAP && task.ends_with(CUT));
        // A log keeps its end, where the error is.
        let log = format!("{}\nerror: the last line", "noise ".repeat(1000));
        let ctx = PointContext::p6(FULL, "test failed", &log).unwrap();
        let kept = ctx.get("log").unwrap();
        assert!(kept.len() <= LOG_CAP && kept.starts_with(CUT));
        assert!(kept.ends_with("error: the last line"));
        // Multi-byte text is cut on a character boundary.
        let ctx = PointContext::p7(FULL, &"é".repeat(1000)).unwrap();
        assert!(ctx.get("summary").unwrap().len() <= SUMMARY_CAP);
        let tool = PointContext::p4(FULL, &"t".repeat(500), &Value::Null).unwrap();
        assert!(tool.get("tool").unwrap().len() <= TOOL_CAP);
        // Each review issue is capped, and the list stops at its own cap.
        let issues = (0..40).map(|i| (format!("severity_{i}"), "x ".repeat(400)));
        let ctx = PointContext::p5(FULL, "", issues, []).unwrap();
        let text = ctx.get("review_issues").unwrap();
        assert!(text.len() <= REVIEW_ISSUES_CAP);
        assert!(text
            .lines()
            .all(|l| l.len() <= REVIEW_ITEM_CAP + "[severity_00] ".len()));
        // A cut never makes a secret name out of a public one.
        let filler = "x".repeat(COMMAND_CAP - CUT.len() - " id_rsa".len());
        let ctx = PointContext::p4(
            FULL,
            "Bash",
            &json!({"command": format!("{filler} id_rsa.pub")}),
        );
        assert!(ctx.unwrap().get("command").is_none());
    }

    #[test]
    fn control_characters_never_reach_the_wire_and_debug_shows_no_text() {
        // ANSI colours and terminal titles go whole; other control characters become spaces.
        let ctx =
            PointContext::p7(FULL, "done \u{1b}[31mred\u{1b}[0m\u{1b}]0;title\u{7}\u{0}").unwrap();
        assert_eq!(ctx.get("summary"), Some("done red"));
        let shown = format!("{ctx:?}");
        assert!(shown.contains("summary") && !shown.contains("red"));
    }

    /// Wraps `text` in an ANSI colour, as terminal output does.
    fn coloured(text: &str) -> String {
        format!("build output \u{1b}[31m{text}\u{1b}[0m done")
    }

    #[test]
    fn ansi_colours_never_hide_a_token_or_a_secret_file() {
        // Assembled at runtime so the source holds no token-shaped literal.
        let gh = format!("{}_{}", "ghp", "x1".repeat(18));
        let ant = format!("{}-ant-{}", "sk", "api03-".to_owned() + &"x1".repeat(24));
        let bearer = format!("{} {}", "Bearer", "abcdefgh12345678");
        // Rows by index, never by value.
        for (n, token) in [gh.as_str(), ant.as_str(), bearer.as_str()]
            .into_iter()
            .enumerate()
        {
            let ctx = PointContext::p6(FULL, "build failed", &coloured(token));
            let log = ctx.as_ref().and_then(|c| c.get("log")).unwrap_or_default();
            assert!(!log.contains(token), "token row #{n}");
            assert!(!log.contains('\u{1b}'), "token row #{n}");
        }
        let ts = format!("{}_{}", "ts", "live_abcd1234567890");
        for (n, secret) in [ts.as_str(), ".env.local", "id_rsa", ".ssh/config"]
            .into_iter()
            .enumerate()
        {
            let ctx = PointContext::p6(FULL, "build failed", &coloured(secret)).unwrap();
            assert_eq!(ctx.get("log"), None, "secret row #{n}");
        }
    }

    #[test]
    fn json_escaped_tool_arguments_are_checked_raw() {
        // A file write whose content is JSON with a password.
        let secret = format!("{}_{}", "my_secret", "pass");
        let write = json!({"file_path": "config.json",
            "content": format!("{{\"password\": \"{secret}\"}}")});
        // An edit whose old text sources `.env` on its own line.
        let edit = json!({"file_path": "Makefile", "old_string": "source .env\ncargo run",
            "new_string": "cargo run"});
        let single = json!({"command": format!("curl -d \"{{'password': '{secret}'}}\" x")});
        let escaped =
            json!({"command": format!("curl -d \"{{\\\"password\\\": \\\"{secret}\\\"}}\" x")});
        for (n, (tool, input)) in [
            ("Write", write),
            ("Edit", edit),
            ("Bash", single),
            ("Bash", escaped),
        ]
        .into_iter()
        .enumerate()
        {
            let ctx = PointContext::p4(FULL, tool, &input).unwrap();
            assert_eq!(ctx.get("command"), None, "row #{n}");
            assert_eq!(ctx.get("tool"), Some(tool), "row #{n}");
        }
        // Ordinary arguments still go.
        let ctx = PointContext::p4(
            FULL,
            "Edit",
            &json!({"file_path": "src/a.rs",
            "old_string": "let x = 1;\nlet y = 2;"}),
        )
        .unwrap();
        assert!(ctx.get("command").unwrap().contains("src/a.rs"));
    }

    #[test]
    fn shell_operators_and_url_queries_never_hide_a_secret_file() {
        for (n, command) in [
            "cat .env&&echo ok",
            "cat id_rsa&",
            "cat server.pem&",
            "cat .env#note",
            "cat .env*",
            "curl https://example.test/get?file=.env&x=1",
        ]
        .into_iter()
        .enumerate()
        {
            let ctx = PointContext::p4(FULL, "Bash", &json!({"command": command})).unwrap();
            assert_eq!(ctx.get("command"), None, "row #{n}");
        }
        // Globs over secret folders still match; ordinary operators still pass.
        let ctx = PointContext::p4(FULL, "Bash", &json!({"command": "ls ~/.kube/*"})).unwrap();
        assert_eq!(ctx.get("command"), None);
        let ok = "cargo build && cargo test # all";
        let ctx = PointContext::p4(FULL, "Bash", &json!({"command": ok})).unwrap();
        assert_eq!(ctx.get("command"), Some(ok));
    }

    #[test]
    fn url_passwords_and_authorization_headers_are_never_sent() {
        let pw = format!("{}{}", "s3cr3t", "Pass");
        let short = format!("{}{}", "abc", "12345");
        let basic = format!("{}{}", "dXNl", "cjox");
        let apikey = format!("{}_{}", "my_secret", "99");
        for (n, command) in [
            format!("psql postgres://admin:{pw}@db.internal:5432/prod"),
            format!("redis-cli -u redis://:{pw}@10.0.0.5:6379"),
            format!("git clone https://alice:{pw}@github.com/org/repo.git"),
            format!("curl -H \"Authorization: Basic {basic}\" x"),
            format!("curl -H \"Authorization: Bearer {short}\" x"),
            format!("curl -H \"Authorization: apikey {apikey}\" x"),
        ]
        .into_iter()
        .enumerate()
        {
            let ctx = PointContext::p4(FULL, "Bash", &json!({"command": command})).unwrap();
            assert_eq!(ctx.get("command"), None, "row #{n}");
        }
        // A URL without a password, and wording about headers, still go.
        for (n, ok) in [
            "git clone https://github.com/org/repo.git",
            "ssh git@github.com",
            "the Authorization header is missing",
        ]
        .into_iter()
        .enumerate()
        {
            let ctx = PointContext::p4(FULL, "Bash", &json!({"command": ok})).unwrap();
            assert_eq!(ctx.get("command"), Some(ok), "ok row #{n}");
        }
    }
}
