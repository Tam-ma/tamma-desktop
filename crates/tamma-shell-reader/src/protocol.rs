//! The `tamma-shell-reader/1` wire protocol: one JSON object per line each way.
use crate::policy::{Folders, ReaderPolicy};
use serde::{Deserialize, Serialize};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use tamma_decide::decision::{
    AskedBy, AuditEvent, ChoiceId, DecisionOutcome, JudgeOutcome, RouteKind, RouteRule, RouteTo,
    ALWAYS_HUMAN, DIAL_MAX,
};
use tamma_decide::matrix::{shipped_matrix, OpaqueCause, PartDecision};
use tamma_decide::orchestrator::{judge, Ask, AskPolicy};

/// The protocol version in the ready line.
pub const PROTOCOL: u32 = 1;
/// The longest request line, newline excluded. A longer one is answered `too_large` and never
/// held in memory whole.
pub const MAX_LINE_BYTES: usize = 256 * 1024;
/// The longest `judge_reply` `reply`.
pub const MAX_REPLY_BYTES: usize = 64 * 1024;
/// The longest prompt `judge_prompt` answers; a longer one goes to the person (`too_large`).
pub const MAX_PROMPT_BYTES: usize = 128 * 1024;
/// The longest request `id`, in characters.
pub const MAX_ID_CHARS: usize = 64;
/// The longest path in `context`.
const MAX_PATH_BYTES: usize = 4096;
/// The longest program or subcommand name an answer's part carries.
const MAX_NAME_CHARS: usize = 64;

/// The closed error vocabulary.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum ErrorCode {
    /// Not a JSON object, a missing or invalid field, an unknown field, or a value out of range.
    BadRequest,
    /// The line is over [`MAX_LINE_BYTES`], or `reply` over [`MAX_REPLY_BYTES`].
    TooLarge,
    /// The reader failed answering a judge request.
    Internal,
    /// `op` names no operation of this protocol.
    UnsupportedOp,
}

#[derive(Serialize)]
struct ErrorAnswer<'a> {
    id: &'a str,
    error: ErrorCode,
}

/// The line written once at start, before any request is read.
pub fn ready_line() -> String {
    #[derive(Serialize)]
    struct Ready {
        ready: bool,
        protocol: u32,
        reader: &'static str,
    }
    to_line(&Ready {
        ready: true,
        protocol: PROTOCOL,
        reader: env!("CARGO_PKG_VERSION"),
    })
}

/// The answer to a line over [`MAX_LINE_BYTES`]: its `id` is never read.
pub fn oversize_answer() -> String {
    error("", ErrorCode::TooLarge)
}

fn error(id: &str, code: ErrorCode) -> String {
    to_line(&ErrorAnswer { id, error: code })
}

fn to_line(value: &impl Serialize) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| r#"{"id":"","error":"internal"}"#.to_owned())
}

/// The answer to one request line (without its newline). Never panics: a panic while
/// answering a `read` answers `{"id":…,"action_id":"unknown","level":101}`, as the desktop's
/// classifier fails closed, and one while answering a judge request answers `internal`.
pub fn answer(line: &[u8]) -> String {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(line) else {
        return error("", ErrorCode::BadRequest);
    };
    let Some(object) = value.as_object() else {
        return error("", ErrorCode::BadRequest);
    };
    let Some(id) = object
        .get("id")
        .and_then(|v| v.as_str())
        .filter(|id| valid_id(id))
    else {
        return error("", ErrorCode::BadRequest);
    };
    let Some(op) = object.get("op").and_then(|v| v.as_str()) else {
        return error(id, ErrorCode::BadRequest);
    };
    let op = match op {
        "read" => Op::Read,
        "judge_prompt" => Op::JudgePrompt,
        "judge_reply" => Op::JudgeReply,
        _ => return error(id, ErrorCode::UnsupportedOp),
    };
    guarded(id, op, || match op {
        Op::Read => parse::<ReadRequest>(value.clone()).map(|r| read(id, r)),
        Op::JudgePrompt => parse::<JudgePromptRequest>(value.clone()).map(|r| judge_prompt(id, r)),
        Op::JudgeReply => parse::<JudgeReplyRequest>(value.clone()).map(|r| judge_reply(id, r)),
    })
}

/// Runs `answer_op`, answering a panic fail-closed.
fn guarded(id: &str, op: Op, answer_op: impl FnOnce() -> Result<String, ErrorCode>) -> String {
    match catch_unwind(AssertUnwindSafe(answer_op)) {
        Ok(Ok(line)) => line,
        Ok(Err(code)) => error(id, code),
        Err(_) if op == Op::Read => to_line(&FailedRead {
            id,
            action_id: "unknown",
            level: ALWAYS_HUMAN,
        }),
        Err(_) => error(id, ErrorCode::Internal),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Read,
    JudgePrompt,
    JudgeReply,
}

/// A request `id`: a non-empty string of at most [`MAX_ID_CHARS`] characters.
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.chars().count() <= MAX_ID_CHARS
}

fn parse<T: serde::de::DeserializeOwned + Validate>(
    value: serde_json::Value,
) -> Result<T, ErrorCode> {
    let request = serde_json::from_value::<T>(value).map_err(|_| ErrorCode::BadRequest)?;
    request.validate()?;
    Ok(request)
}

trait Validate {
    fn validate(&self) -> Result<(), ErrorCode>;
}

/// The run's folders on the runner, all optional, each an absolute POSIX path.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Context {
    cwd: Option<String>,
    run_root: Option<String>,
    scratch_root: Option<String>,
    home_dir: Option<String>,
}

impl Context {
    fn validate(&self) -> Result<(), ErrorCode> {
        let paths = [
            &self.cwd,
            &self.run_root,
            &self.scratch_root,
            &self.home_dir,
        ];
        let ok = paths
            .into_iter()
            .flatten()
            .all(|p| p.starts_with('/') && !p.contains('\0') && p.len() <= MAX_PATH_BYTES);
        if ok {
            Ok(())
        } else {
            Err(ErrorCode::BadRequest)
        }
    }

    fn folders(&self) -> Folders {
        let path = |p: &Option<String>| p.as_deref().map(PathBuf::from);
        Folders {
            cwd: path(&self.cwd),
            run_root: path(&self.run_root),
            scratch_root: path(&self.scratch_root),
            home_dir: path(&self.home_dir),
        }
    }
}

/// The one tool this protocol reads.
fn check_tool(tool: &Option<String>) -> Result<(), ErrorCode> {
    match tool.as_deref() {
        None | Some("Bash") => Ok(()),
        Some(_) => Err(ErrorCode::BadRequest),
    }
}

fn check_dial(dial: u8) -> Result<(), ErrorCode> {
    if dial <= DIAL_MAX {
        Ok(())
    } else {
        Err(ErrorCode::BadRequest)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadRequest {
    #[allow(dead_code)]
    op: String,
    #[allow(dead_code)]
    id: String,
    #[serde(default)]
    tool: Option<String>,
    command: String,
    #[serde(default)]
    context: Context,
    /// The dial `routing_kind` is read at. Optional: 100 when absent, so the kind is what no
    /// dial can change.
    #[serde(default)]
    dial: Option<u8>,
}

impl Validate for ReadRequest {
    fn validate(&self) -> Result<(), ErrorCode> {
        check_tool(&self.tool)?;
        self.context.validate()?;
        self.dial.map_or(Ok(()), check_dial)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JudgePromptRequest {
    #[allow(dead_code)]
    op: String,
    #[allow(dead_code)]
    id: String,
    #[serde(default)]
    tool: Option<String>,
    command: String,
    #[serde(default)]
    context: Context,
    dial: u8,
}

impl Validate for JudgePromptRequest {
    fn validate(&self) -> Result<(), ErrorCode> {
        check_tool(&self.tool)?;
        self.context.validate()?;
        check_dial(self.dial)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JudgeReplyRequest {
    #[allow(dead_code)]
    op: String,
    #[allow(dead_code)]
    id: String,
    #[serde(default)]
    tool: Option<String>,
    command: String,
    #[serde(default)]
    context: Context,
    dial: u8,
    reply: String,
}

impl Validate for JudgeReplyRequest {
    fn validate(&self) -> Result<(), ErrorCode> {
        check_tool(&self.tool)?;
        self.context.validate()?;
        check_dial(self.dial)?;
        if self.reply.len() > MAX_REPLY_BYTES {
            return Err(ErrorCode::TooLarge);
        }
        Ok(())
    }
}

/// One call, read at one dial: the reader's policy, the tool input and the rules' audit.
struct Reading {
    policy: ReaderPolicy,
    input: serde_json::Value,
    audit: AuditEvent,
}

impl Reading {
    fn new(command: String, context: &Context, dial: u8) -> Self {
        let policy = ReaderPolicy {
            folders: context.folders(),
            dial,
        };
        let input = serde_json::json!({ "command": command });
        let audit = policy.decide("Bash", &input, false);
        Self {
            policy,
            input,
            audit,
        }
    }

    /// Whether the rules run the call outright: no ask.
    fn runs(&self) -> bool {
        self.audit.outcome == DecisionOutcome::Proceed
            && self.audit.choice == Some(ChoiceId::allow_once())
    }

    fn ask(&self) -> Ask<'_> {
        Ask {
            policy: &self.policy as &dyn AskPolicy,
            root: self.policy.folders.run_root.as_deref(),
            tool_name: "Bash",
            input: &self.input,
            shell: true,
            rules: &self.audit,
            level: self.audit.level,
            guard: self.audit.reason.code(),
            asked_by: AskedBy::default(),
        }
    }

    /// Whether the router sends the ask to the model as unclear.
    fn unclear(&self) -> bool {
        if self.runs() {
            return false;
        }
        let routing = tamma_decide::orchestrator::route(&self.ask());
        routing.to == RouteTo::Judge && routing.rule == RouteRule::Unclear
    }

    /// Why the model is not shown an unclear ask, as the desktop's judge checks before its
    /// turn: too large (the input, or the prompt over [`MAX_PROMPT_BYTES`]), withheld, or a
    /// value nobody can see. `read`, `judge_prompt` and `judge_reply` all ask this one question.
    fn kept_from_model(&self) -> Result<String, &'static str> {
        let ask = self.ask();
        let prompt = match judge::prompt(&ask) {
            Ok(prompt) if prompt.len() <= MAX_PROMPT_BYTES => prompt,
            Ok(_) | Err(JudgeOutcome::TooLarge) => return Err("too_large"),
            Err(_) => return Err("withheld"),
        };
        if judge::cannot_place(&ask) {
            return Err("unseeable_value");
        }
        Ok(prompt)
    }
}

#[derive(Serialize)]
struct FailedRead<'a> {
    id: &'a str,
    action_id: &'static str,
    level: u8,
}

/// One part of the call, by name and code only.
#[derive(Serialize)]
struct Part {
    command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    subcommand: Option<String>,
    action_id: String,
    level: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    raised_by: Option<String>,
    opaque_cause: Option<&'static str>,
}

/// A program or subcommand as an answer may carry it: its last path component, when that is a
/// plain name and no part of a URL or `host:path`, or one of the engine's own placeholders (`>` for a redirection, `<script>`);
/// anything else (a URL, an expansion, a quoted phrase) is `"(unnamed)"`.
fn name(word: &str) -> String {
    let placeholder = (word.len() <= MAX_NAME_CHARS
        && word.starts_with('<')
        && word.ends_with('>')
        && word.len() > 2
        && word[1..word.len() - 1]
            .chars()
            .all(|c| c.is_ascii_lowercase() || c == '_'))
        || (!word.is_empty()
            && word.len() <= 8
            && word.contains(['<', '>', '&', '|'])
            && word
                .chars()
                .all(|c| c.is_ascii_digit() || "<>&|".contains(c)));
    if placeholder {
        return word.to_owned();
    }
    let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
    // A URL or `host:path` names a host, whatever its last component.
    let plain = !word.contains([':', '@'])
        && !base.is_empty()
        && base.chars().count() <= MAX_NAME_CHARS
        && base.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        && base
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c));
    if plain {
        base.to_owned()
    } else {
        "(unnamed)".to_owned()
    }
}

/// A closed code as an answer may carry it: printable ASCII with no path or host shape.
fn code(text: &str) -> Option<String> {
    let plain = !text.is_empty()
        && text.len() <= MAX_NAME_CHARS
        && text.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:-".contains(c));
    plain.then(|| text.to_owned())
}

fn part(p: &PartDecision) -> Part {
    Part {
        command: name(&p.command),
        subcommand: p.subcommand.as_deref().map(name),
        action_id: code(&p.action_id).unwrap_or_else(|| "unknown".to_owned()),
        level: p.level.min(ALWAYS_HUMAN),
        reason: code(&p.reason),
        raised_by: p.raised_by.as_deref().and_then(code),
        opaque_cause: p.opaque_cause.map(|c| match c {
            OpaqueCause::UnmodeledShape => "unmodeled_shape",
            OpaqueCause::DynamicEvaluation => "dynamic_evaluation",
            OpaqueCause::UnknownValuePicks => "unknown_value_picks",
        }),
    }
}

#[derive(Serialize)]
struct ReadAnswer<'a> {
    id: &'a str,
    action_id: String,
    level: u8,
    parts: Vec<Part>,
    routing_kind: Option<&'static str>,
}

fn read(id: &str, request: ReadRequest) -> String {
    let reading = Reading::new(
        request.command,
        &request.context,
        request.dial.unwrap_or(DIAL_MAX),
    );
    let routing_kind = if reading.runs() {
        None
    } else {
        let routing = tamma_decide::orchestrator::route(&reading.ask());
        match routing.kind {
            Some(RouteKind::AlwaysAsk) => Some("always_ask"),
            // As the desktop records an unclear ask the model is never shown.
            Some(RouteKind::Unclear) => match reading.kept_from_model() {
                Ok(_) => Some("unclear"),
                Err("unseeable_value") => Some("unseeable_value"),
                Err(_) => Some("always_ask"),
            },
            Some(RouteKind::UnseeableValue) => Some("unseeable_value"),
            Some(RouteKind::AgentQuestion) | None => None,
        }
    };
    let audit = &reading.audit;
    to_line(&ReadAnswer {
        id,
        action_id: code(&audit.action_id).unwrap_or_else(|| "unknown".to_owned()),
        level: audit.level.min(ALWAYS_HUMAN),
        parts: audit
            .shape
            .iter()
            .flat_map(|s| s.parts.iter())
            .map(part)
            .collect(),
        routing_kind,
    })
}

#[derive(Serialize)]
struct PromptAnswer<'a> {
    id: &'a str,
    prompt: String,
}

#[derive(Serialize)]
struct ToPerson<'a> {
    id: &'a str,
    to_person: &'static str,
}

fn judge_prompt(id: &str, request: JudgePromptRequest) -> String {
    let reading = Reading::new(request.command, &request.context, request.dial);
    if !reading.unclear() {
        return to_line(&ToPerson {
            id,
            to_person: "not_unclear",
        });
    }
    match reading.kept_from_model() {
        Ok(prompt) => to_line(&PromptAnswer { id, prompt }),
        Err(why) => to_line(&ToPerson { id, to_person: why }),
    }
}

#[derive(Serialize)]
struct NamedAction {
    part: u16,
    action_id: String,
    level: u8,
}

#[derive(Serialize)]
struct ReplyAnswer<'a> {
    id: &'a str,
    outcome: &'static str,
    action_id: String,
    level: u8,
    actions: Vec<NamedAction>,
}

fn judge_reply(id: &str, request: JudgeReplyRequest) -> String {
    let reading = Reading::new(request.command, &request.context, request.dial);
    let rules = |outcome| ReplyAnswer {
        id,
        outcome,
        action_id: code(&reading.audit.action_id).unwrap_or_else(|| "unknown".to_owned()),
        level: reading.audit.level.min(ALWAYS_HUMAN),
        actions: Vec::new(),
    };
    // A reply to an ask the model is never shown is not read: the person answers.
    if !reading.unclear() {
        return to_line(&rules("escalated"));
    }
    match reading.kept_from_model() {
        Ok(_) => {}
        Err("unseeable_value") => return to_line(&rules("unseeable_value")),
        Err(_) => return to_line(&rules("escalated")),
    }
    let mapped = judge::map_reply(&reading.ask(), &request.reply);
    let matrix = shipped_matrix();
    // Only ids the action map has: a name the model made up is never repeated, and stands as
    // `unknown`, always-ask.
    let known = |action: &str, level: u8| match matrix.action_by_id(action) {
        Some(_) => (action.to_owned(), level.min(ALWAYS_HUMAN)),
        None => ("unknown".to_owned(), ALWAYS_HUMAN),
    };
    // A part the model numbered 0 is not a part of the call: it is never repeated, and an
    // allow that names one goes to the person.
    let unnumbered = mapped.actions.iter().any(|a| a.part == 0);
    let actions = mapped
        .actions
        .iter()
        .filter(|a| a.part >= 1)
        .map(|a| {
            let (action_id, level) = known(&a.action, a.level);
            NamedAction {
                part: a.part,
                action_id,
                level,
            }
        })
        .collect::<Vec<_>>();
    // The highest level the list reaches, over its actions and the engine's classing of their
    // paths and hosts.
    let highest = mapped
        .actions
        .iter()
        .flat_map(|a| {
            std::iter::once(known(&a.action, a.level))
                .chain(a.targets.iter().map(|t| known(&t.action, t.level)))
        })
        .max_by_key(|(_, level)| *level);
    let outcome = match mapped.outcome {
        JudgeOutcome::Allowed => "allowed",
        JudgeOutcome::Escalated => "escalated",
        JudgeOutcome::Unmapped if mapped.cannot_map => "cannot_map",
        JudgeOutcome::Unmapped => "unmapped",
        JudgeOutcome::Unreadable => "unreadable",
        _ => "escalated",
    };
    match (outcome, highest) {
        ("allowed" | "escalated", Some((action, level))) => {
            let answer = ReplyAnswer {
                id,
                outcome,
                action_id: action,
                level: level.min(ALWAYS_HUMAN),
                actions,
            };
            // An allow names at least one action, each in a numbered part and within the
            // answer's level, which is within the dial. Anything else goes to the person.
            let holds = !unnumbered
                && answer
                    .actions
                    .iter()
                    .all(|a| a.part >= 1 && a.level <= answer.level)
                && answer.level <= request.dial;
            if outcome == "allowed" && (answer.actions.is_empty() || !holds) {
                return to_line(&ReplyAnswer {
                    outcome: "escalated",
                    ..answer
                });
            }
            to_line(&answer)
        }
        ("allowed" | "escalated", None) => to_line(&rules("escalated")),
        (outcome, _) => to_line(&ReplyAnswer {
            actions,
            ..rules(outcome)
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_is_answered_fail_closed() {
        let quiet = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let read = guarded("r1", Op::Read, || panic!("boom"));
        let judge = guarded("j1", Op::JudgeReply, || panic!("boom"));
        std::panic::set_hook(quiet);
        assert_eq!(read, r#"{"id":"r1","action_id":"unknown","level":101}"#);
        assert_eq!(judge, r#"{"id":"j1","error":"internal"}"#);
    }

    #[test]
    fn names_keep_program_names_and_drop_anything_else() {
        assert_eq!(name("/usr/bin/git"), "git");
        assert_eq!(name("python3.12"), "python3.12");
        assert_eq!(name(">"), ">");
        assert_eq!(name("2>&1"), "2>&1");
        assert_eq!(name("<script>"), "<script>");
        assert_eq!(name("https://evil.example/x.sh"), "(unnamed)");
        assert_eq!(name("https://evil.example"), "(unnamed)");
        assert_eq!(name("$X"), "(unnamed)");
        assert_eq!(name("user@host"), "(unnamed)");
        assert_eq!(name("a b"), "(unnamed)");
        assert_eq!(
            code("map.unlisted_option").as_deref(),
            Some("map.unlisted_option")
        );
        assert_eq!(code("/etc/passwd"), None);
        assert_eq!(code(".hidden"), None);
        assert_eq!(code(":x"), None);
        assert_eq!(code("-x"), None);
    }
}
