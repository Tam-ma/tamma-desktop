//! Official-harness adapters (D3-2 AC2–AC6).
//!
//! TammaDesktop is a control plane over each vendor's *official* local harness: it launches the
//! user's own signed-in CLI inside the instance's isolated profile and reads its documented
//! structured output. It never extracts OAuth tokens, spoofs headers or proxies subscriptions.
//!
//! | Driver | Binary / endpoint | Turn adapter (routed by [`OfficialDriverFactory`]) |
//! |---|---|---|
//! | `claudeAgent` | `claude` | streaming dual transport in [`super::claude`] (`stream-json` or the Agent SDK bridge); this module keeps the single-shot `-p --output-format json` parser as its fallback |
//! | `codex` | `codex` | persistent `app-server` JSON-RPC in [`super::codex`] (native resume / fork / rollback, approvals, steering, rate limits), falling back to `exec --json` JSONL (parsed here) when the CLI has no app-server or `config.transport = "exec"` |
//! | `antigravity` | `antigravity-acp` | ACP stdio in [`super::acp`] with isolated profile env (file-backed credentials, no ambient Google credentials); no native rollback or fork |
//! | `acpRegistry:*` | absolute `config.binary` (required) | ACP stdio in [`super::acp`] |
//! | `opencode`, `pi`, `cursor`, `gemini` | vendor binary | peer adapters in [`super::extra_harnesses`] (OpenCode JSON / serve bridge, Pi RPC, Cursor and Gemini stream-json) |
//! | `anthropicApi`, `openaiApi`, `openrouter`, `ollama`, `lmstudio` | HTTP endpoint | streaming HTTP adapters in [`super::http_api`]; no implicit network probes |
//! | unknown drivers | — | [`HarnessDriver`]: quiet health only; turns reported `unsupported` before any effect |
//!
//! Health is a bounded `--version` probe in the isolated env: it creates no session, starts no
//! browser and never spends.

use std::io::Read;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::driver::{
    Capabilities, DriverContext, DriverFactory, ErrorKind, HealthReport, HealthStatus, Protocol,
    ProviderDriver, ProviderError, ReasonCode, TokenUsage, TurnOutcome, TurnRequest,
};
use crate::ids::{DriverFamily, DriverKind};
use crate::registry::ProviderInstance;
use crate::usage::WindowKind;

const OUTPUT_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TurnParser {
    ClaudeJson,
    CodexJsonl,
    None,
}

/// Static description of one official harness.
#[derive(Debug, Clone)]
pub struct HarnessSpec {
    pub driver: DriverKind,
    /// Default executable name (resolved on the isolated `PATH`).
    pub binary: Option<String>,
    pub protocol: Protocol,
    parser: TurnParser,
    pub health_timeout: Duration,
    pub turn_timeout: Duration,
}

impl HarnessSpec {
    pub fn for_driver(driver: &DriverKind) -> Self {
        let (binary, protocol, parser) = match driver {
            DriverKind::ClaudeAgent => (
                Some("claude"),
                Protocol::CliStructured,
                TurnParser::ClaudeJson,
            ),
            DriverKind::Codex => (
                Some("codex"),
                Protocol::CliStructured,
                TurnParser::CodexJsonl,
            ),
            DriverKind::Antigravity => (Some("antigravity-acp"), Protocol::Acp, TurnParser::None),
            DriverKind::Gemini => (Some("gemini"), Protocol::CliStructured, TurnParser::None),
            DriverKind::OpenCode => (Some("opencode"), Protocol::AppServerRpc, TurnParser::None),
            DriverKind::Cursor => (
                Some("cursor-agent"),
                Protocol::CliStructured,
                TurnParser::None,
            ),
            DriverKind::Pi => (Some("pi"), Protocol::AppServerRpc, TurnParser::None),
            DriverKind::AcpRegistry(_) => (None, Protocol::Acp, TurnParser::None),
            DriverKind::AnthropicApi
            | DriverKind::OpenAiApi
            | DriverKind::OpenRouter
            | DriverKind::Ollama
            | DriverKind::LmStudio => (None, Protocol::Http, TurnParser::None),
            DriverKind::Unknown(_) => (None, Protocol::CliStructured, TurnParser::None),
        };
        HarnessSpec {
            driver: driver.clone(),
            binary: binary.map(str::to_owned),
            protocol,
            parser,
            health_timeout: Duration::from_secs(10),
            turn_timeout: Duration::from_secs(30 * 60),
        }
    }
}

/// Process output captured under a byte budget.
#[derive(Debug)]
pub(crate) struct Captured {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

fn read_bounded(mut r: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut r).take(OUTPUT_LIMIT as u64).read_to_end(&mut buf);
        // Drain the remainder so the child never blocks on a full pipe.
        let _ = std::io::copy(&mut r, &mut std::io::sink());
        String::from_utf8_lossy(&buf).into_owned()
    })
}

/// Runs `program` from an empty environment plus `ctx.env`, bounded in time and output.
///
/// Resolves Windows `.cmd`/`.exe` shims and sets `CREATE_NO_WINDOW` on Windows.
pub(crate) fn run_bounded(
    program: &str,
    args: &[String],
    ctx: &DriverContext,
    timeout: Duration,
) -> std::io::Result<Captured> {
    let env_vec: Vec<(String, String)> = ctx
        .env
        .vars()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut cmd = crate::detect::build_command_no_window(program, args, &env_vec)?;
    cmd.env_clear()
        .envs(ctx.env.vars())
        .env(tamma_core::AGENT_SESSION_ENV, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = &ctx.cwd {
        cmd.current_dir(cwd);
    } else {
        cmd.current_dir(&ctx.profile_root);
    }
    // Seal an unattended data folder before anything runs; refuse when that fails.
    ctx.agent_pids.ensure_sealed()?;
    let mut child = cmd.spawn_retrying()?;
    let _pid_guard = ctx.agent_pids.register(child.id());
    let out = child.stdout.take().map(read_bounded);
    let err = child.stderr.take().map(read_bounded);
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            let _ = child.kill();
            break child.wait()?;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stdout = out.and_then(|h| h.join().ok()).unwrap_or_default();
    let stderr = err.and_then(|h| h.join().ok()).unwrap_or_default();
    Ok(Captured {
        success: status.success() && !timed_out,
        code: status.code(),
        stdout,
        stderr,
        timed_out,
    })
}

/// Whether lowercase vendor text `t` reports a used-up plan or a rate limit, the one rule for
/// text from a tool's output and from an HTTP error body ([`classify_http`]):
///
/// 1. A plan window or credits mean used up: a usage, daily, weekly, session or hour limit,
///    "monthly" (as a word), a per-day window, out of usage, out of or insufficient credits, a
///    credit balance or limit, "add N credits", `insufficient_quota`, or a retry wait of an
///    hour or more. A per-day window stays used up even with a retry in minutes; the error
///    carries that time as its reset.
/// 2. Otherwise a retry wait under an hour ("try again in 20s", "retry in 36.5s", "7m12s",
///    `"retryDelay": "36s"`), a per-minute or per-second window refused ([`refused_window`]),
///    a concurrency cap, or an exhausted resource (Gemini's per-minute `RESOURCE_EXHAUSTED`)
///    means rate limited.
/// 3. Otherwise "quota", "billing" or "credit" (as words) means used up.
/// 4. Otherwise a rate limit, or too many requests, means rate limited.
/// 5. Otherwise any other "… limit reached" means used up.
///
/// A word does not count inside a path, a file name, an identifier or code (`/srv/billing/`,
/// `monthly_summary.csv`, `credit_card`, `accredited`, `'billing'`; see [`names_word`]).
///
/// [`classify_http`]: crate::drivers::http_api::classify_http
pub(crate) fn limit_kind(t: &str) -> Option<ErrorKind> {
    static ADD_CREDITS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    // A wait of an hour or more is as long as the per-day windows: used up.
    const SHORT_WAIT_MS: f64 = 3_600_000.0;
    let wait = crate::limits::retry_wait_ms(t);
    let add_credits = ADD_CREDITS.get_or_init(|| {
        regex::Regex::new(r"\badd (?:\$?\d+ |more )?credits\b").expect("valid pattern")
    });
    let any = |terms: &[&str]| terms.iter().any(|term| t.contains(term));
    if any(&[
        "usage limit",
        "daily limit",
        "weekly limit",
        "session limit",
        "hour limit",
        "per day",
        "per-day",
        "perday",
        "out of usage",
        "out of extra usage",
        "out of credits",
        "insufficient credits",
        "credit balance",
        "credit limit",
        "insufficient_quota",
    ]) || add_credits.is_match(t)
        || names_word(t, "monthly")
        || wait.is_some_and(|ms| ms >= SHORT_WAIT_MS)
    {
        Some(ErrorKind::QuotaExhausted)
    } else if wait.is_some()
        || refused_window(t)
        || any(&[
            "max concurrent",
            "concurrent requests",
            "resource has been exhausted",
            "resource_exhausted",
        ])
    {
        Some(ErrorKind::RateLimited)
    } else if names_quota(t) || names_word(t, "billing") || names_word(t, "credit") {
        Some(ErrorKind::QuotaExhausted)
    } else if any(&["rate limit", "rate_limit", "too many requests"]) {
        Some(ErrorKind::RateLimited)
    } else if t.contains("limit reached") {
        Some(ErrorKind::QuotaExhausted)
    } else {
        None
    }
}

/// How far before a per-minute or per-second window its refusal word may be, in bytes.
const REFUSAL_REACH: usize = 60;

/// The words that refuse a window: a limit, exceeded, throttled, a quota, maximum, a cap that
/// was hit or reached, or "rate above". A bare "hit" or "reached" is how a speed line reads
/// ("decode hit 120 tokens per second"), so it refuses nothing.
const REFUSAL: &str = r"\b(?:limit\w*|exceeded|throttl\w*|quota\w*|maximum|(?:hit|reached) (?:the |a )?cap|cap reached|rate above)\b";

/// Whether lowercase `t` refuses a per-minute or per-second window: a window (a count or
/// requests, tokens or calls per minute or second: "3 / min", "1 request per second",
/// "requests/second", "Requests per minute"; or a quota id, `requests_per_minute`,
/// `RequestsPerMinute`) with a [`REFUSAL`] word either at most [`REFUSAL_REACH`] bytes before
/// it in the same clause ("Limit: 3 / min", "exceeded the limit of 10 requests per minute"),
/// or "exceeded", "limit reached" or "limit exceeded" right after it on the same line, with
/// only spaces between ("60 requests per minute exceeded", "5 requests/sec limit reached"). A
/// speed line has neither ("eval rate: 16.2 tokens per second", "16.2 tokens per second
/// (limit 4096 tokens)"), and "one value per sec" has no count.
fn refused_window(t: &str) -> bool {
    static WINDOW: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static BEFORE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static AFTER: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let window = WINDOW.get_or_init(|| {
        regex::Regex::new(concat!(
            r"(?:\d[\d,.]*\s*|(?:requests?|tokens|calls?)\s*)",
            r"(?:\bper (?:minute|min|second|sec)\b|/ ?(?:minute|min|second|sec)\b)",
            r"|requests_per_minute|requestsperminute",
        ))
        .expect("valid pattern")
    });
    let before = BEFORE.get_or_init(|| regex::Regex::new(REFUSAL).expect("valid pattern"));
    // After the window only a refusal of it counts, on the same line with only spaces
    // between: "limited by memory bandwidth" names what held a speed down, and a "Limit:" on
    // the next line is another line.
    let after = AFTER.get_or_init(|| {
        regex::Regex::new(r"^ *(?:limit (?:reached|exceeded)|exceeded)").expect("valid pattern")
    });
    window.find_iter(t).any(|m| {
        let head = &t[..m.start()];
        // The clause: after the last sentence end or line break.
        let clause = head
            .rfind(['\n', ';'])
            .map_or(0, |i| i + 1)
            .max(head.rfind(". ").map_or(0, |i| i + 2));
        let mut from = clause.max(m.start().saturating_sub(REFUSAL_REACH));
        while !t.is_char_boundary(from) {
            from += 1;
        }
        before.is_match(&t[from..m.start()]) || after.is_match(&t[m.end()..])
    })
}

/// Vendor limit messages and how [`limit_kind`] reads them, shared by the text and HTTP tests.
#[cfg(test)]
pub(crate) const LIMIT_CASES: &[(&str, ErrorKind)] = &[
    // A short retry time or a per-minute window: rate limited.
    ("Rate limit reached. Please try again in 6s", ErrorKind::RateLimited),
    ("API Error: Rate limit reached", ErrorKind::RateLimited),
    (
        "Quota exceeded for quota metric 'Generate Content API requests per minute' and limit 'GenerateContent request limit per minute for a region'. Please retry in 36.588s.",
        ErrorKind::RateLimited,
    ),
    ("Resource has been exhausted (e.g. check quota).", ErrorKind::RateLimited),
    ("Max concurrent requests limit reached", ErrorKind::RateLimited),
    // Requests, tokens or calls per minute or second, in text that says it is a limit: each
    // count word and each limit word on its own.
    ("Quota: 60 calls / min", ErrorKind::RateLimited),
    ("Request rate above 5 per second", ErrorKind::RateLimited),
    ("Limited to 5 calls per second", ErrorKind::RateLimited),
    ("Exceeded 60 requests per second", ErrorKind::RateLimited),
    ("Exceeded 10 requests per sec", ErrorKind::RateLimited),
    ("60 requests per minute limit exceeded", ErrorKind::RateLimited),
    ("Maximum 60 requests per minute", ErrorKind::RateLimited),
    ("You hit the cap of 60 requests per minute", ErrorKind::RateLimited),
    ("Reached a cap: 60 requests per minute", ErrorKind::RateLimited),
    ("Cap reached: 60 requests per minute", ErrorKind::RateLimited),
    ("Quota exceeded: GenerateRequestsPerMinutePerProjectPerModel", ErrorKind::RateLimited),
    ("Exceeded 40000 tokens per min", ErrorKind::RateLimited),
    ("Throttled at 100 calls per minute", ErrorKind::RateLimited),
    ("Quota exceeded: 10 requests per second", ErrorKind::RateLimited),
    (
        "Rate limit reached for default-gpt-3.5-turbo in organization org-1 on requests per min. Limit: 3 / min. Please try again in 20s. Add a payment method to your account to increase your rate limit. Visit https://platform.openai.com/account/billing to add a payment method.",
        ErrorKind::RateLimited,
    ),
    // Gemini's body with only a short `retryDelay`: a rate limit.
    (
        r#"{"error":{"code":429,"message":"You exceeded your current quota, please check your plan and billing details.","details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"36s"}]}}"#,
        ErrorKind::RateLimited,
    ),
    // A wait of a day, written in seconds or minutes: used up.
    (
        "Requests to the ChatCompletions_Create Operation under Azure OpenAI API version 2024-02-01 have exceeded token rate limit of your current OpenAI S0 pricing tier. Please retry after 86400 seconds.",
        ErrorKind::QuotaExhausted,
    ),
    (
        "Rate limit reached. Please try again in 4320 minutes.",
        ErrorKind::QuotaExhausted,
    ),
    // A per-day window with credits to add, credits that ran out, or a long wait: used up.
    (
        "Rate limit exceeded: free-models-per-day. Add 10 credits to unlock 1000 free model requests per day",
        ErrorKind::QuotaExhausted,
    ),
    (
        "Insufficient credits. Add more using https://openrouter.ai/credits",
        ErrorKind::QuotaExhausted,
    ),
    (
        "You've hit your usage limit. Upgrade to Pro or try again in 2 days 4 hours.",
        ErrorKind::QuotaExhausted,
    ),
    // Gemini's free tier per minute: "exceeded your current quota" and "billing", but a
    // per-minute quota and a retry in seconds.
    (
        "You exceeded your current quota, please check your plan and billing details. Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_free_tier_requests, limit: 15, model: gemini-2.0-flash. Please retry in 36.5s. RESOURCE_EXHAUSTED quotaId GenerateRequestsPerMinutePerProjectPerModel-FreeTier retryDelay 36s",
        ErrorKind::RateLimited,
    ),
    // OpenAI's plain-text out-of-quota message is still used up.
    (
        "You exceeded your current quota, please check your plan and billing details.",
        ErrorKind::QuotaExhausted,
    ),
    // A per-day window stays used up, with a retry in minutes as its reset.
    (
        "Rate limit reached for gpt-4o-mini in organization org-1 on requests per day (RPD): Limit 10000, Used 10000. Please try again in 7m12s.",
        ErrorKind::QuotaExhausted,
    ),
    (
        "Rate limit reached for model `llama-3.3-70b` on tokens per day (TPD): Limit 100000, Used 99990. Please try again in 12m52.8s.",
        ErrorKind::QuotaExhausted,
    ),
];

/// Errors that only mention a limit word inside a path, a file name or an identifier: none
/// of them is about an account's limits.
#[cfg(test)]
pub(crate) const NOT_LIMITS: &[&str] = &[
    "error: failed to open /srv/billing/ledger.rs: permission denied",
    "Error: ENOENT: no such file or directory, open 'reports/monthly_summary.csv'",
    "error: could not parse accreditation.toml",
    "ERROR: schema validation failed: credit_card field not allowed",
    "Invalid schema for function 'monthly_report': additionalProperties must be false",
    "Invalid value: 'accredited'. Supported values are: 'pending' and 'approved'.",
    // A quote, backtick, backslash, `:` or `=` next to the word marks code, not prose.
    "TypeError: Cannot read properties of undefined (reading 'credit')",
    "KeyError: 'billing'",
    "Invalid value: 'monthly'. Supported values are: 'daily' and 'weekly'.",
    "cannot find value `credit`",
    "`billing`",
    "billing::Invoice",
    "error[E0433]: failed to resolve: could not find `Invoice` in `crate::billing`",
    // A word after `=` is a query value; a word before `://`, before `.rs` or after `.` is a
    // scheme, a file name or a hidden name.
    "GET /items?kind=billing -> 404",
    "failed to load https://app.example/settings?tab=billing",
    "GET /items?section=credit&x=1 -> 404",
    // A refusal word in another sentence, or far before the window, refuses nothing.
    "Limit raised. Now generating 12 tokens per second",
    "Limit raised; now generating 12 tokens per second",
    "Limit raised\nnow generating 12 tokens per second",
    "Speed: 32 tokens per second\nExceeded the time budget for this run",
    "Batch limit 8 was set when this local server started, and it now generates 12 tokens per second",
    "Throughput above 30 tokens per second",
    // "unlimited" is no refusal.
    "Plan: unlimited 60 requests per minute",
    // A `/min` inside a path is no window, even in text that names a limit.
    "error: failed to open /opt/min/limits.toml",
    "credit://host/path",
    "billing.rs",
    ".billing",
    "?billing=true",
    "C:\\srv\\billing\\ledger.rs",
    "Unknown parameter: 'billing'.",
    // "per" or "/" before a longer word is not a per-minute or per-second window.
    "error: spawn /mingw64/bin/git ENOENT",
    "Error: Cannot find module '/app/node_modules/minimatch/index.js'",
    "error: failed to read value per section of the config",
    "error: no permission per secret store entry",
    "failed to parse per minimum version in lockfile",
];

/// Whether lowercase `t` holds `word` (or its plural) as a word of prose: not inside another
/// word, a path, a file name or an identifier (`_`, `/`, `\\` or `-` on either side, `.`
/// before it or before more of a name), not code (`::` or `=` on either side, or a `:/`
/// scheme after it), and not quoted as a value (the same quote or backtick on both sides). A
/// colon after the word ("credit: insufficient", a JSON "billing:\\n…") is prose.
fn names_word(t: &str, word: &str) -> bool {
    let name_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | '/' | '\\' | '-');
    t.match_indices(word).any(|(i, _)| {
        let head = &t[..i];
        let before = head.chars().next_back();
        let rest = &t[i + word.len()..];
        let rest = rest.strip_prefix('s').unwrap_or(rest);
        let mut after = rest.chars();
        let next = after.next();
        let dotted_name = next == Some('.') && after.next().is_some_and(char::is_alphanumeric);
        let code_after = ["::", ":/", "="].iter().any(|p| rest.starts_with(p));
        let quoted = before.is_some_and(|q| matches!(q, '\'' | '"' | '`') && next == Some(q));
        !before.is_some_and(|c| name_char(c) || matches!(c, '.' | '='))
            && !head.ends_with("::")
            && !next.is_some_and(name_char)
            && !dotted_name
            && !code_after
            && !quoted
    })
}

/// Whether lowercase `t` names a quota as a word ("quota", "quotas", "insufficient_quota"), not
/// inside another word ("quotation", a `quotaincrease` link).
fn names_quota(t: &str) -> bool {
    t.match_indices("quota").any(|(i, _)| {
        let before = t[..i].chars().next_back();
        let rest = &t[i + "quota".len()..];
        let rest = rest.strip_prefix('s').unwrap_or(rest);
        !before.is_some_and(char::is_alphanumeric)
            && !rest.chars().next().is_some_and(char::is_alphanumeric)
    })
}

/// Text saying the account cannot serve the requested model (lowercase input). It must be in the
/// text that is itself the error: its first line, after nothing but error labels such as
/// `Error:`, `API Error: 404`, `unexpected status 404 Not Found:`, or a JSON body that starts
/// there and is read up to its close (a whole text that is JSON, pretty-printed or not, starts
/// there too; Codex's `, url: …` after the body is left out). Warnings printed before the error
/// (Node's `(node:N) …DeprecationWarning`, its `(Use \`node --trace-…` hint, `Warning:` lines)
/// are passed over; any other line before it makes the text a log. What counts:
/// - a vendor's own sentence or error name: Claude Code's "There's an issue with the selected
///   model" and "API model not found:"; Codex's "The 'x' model is not supported when using
///   Codex"; OpenAI's "The model `x` does not exist"; Gemini's "models/x is not found for API
///   version"; OpenCode's "Request failed: Model is unavailable" and
///   `ProviderModelNotFoundError` as an error's name; Anthropic's `not_found_error` with
///   `"message":"model: x"`;
/// - OpenAI's and Codex's `"code":"model_not_found"` / `"type":"invalid_model"` in the body (a
///   body cut short counts by the code alone);
/// - a short phrase and a model id, quoted (`unknown model 'gpt-9'`) or, in a short one-line
///   text, bare (`model not found: qwen3-coder`). An id has two letters in a row, a digit and a
///   `-`, `/` or `.`, and is not a file name;
/// - anywhere: Claude Code's plan and deployment messages, each two clauses that name its plan
///   or its admin; and a short message that is the whole text ("Model is unavailable.").
///
/// A false match moves the work to the next account and sets the model aside, so a tool's own
/// output after it ran is not the account refusing a model: "unknown model flag --foo",
/// "invalid model v2", "invalid model src/lib.rs:3:1", a panic, an assertion, a test or a source
/// line that names a model or holds the JSON code, a vendor sentence on a later line of a log,
/// or a log line (`<time> ERROR codex: unknown model 'x'` is a log, not the error itself).
pub(crate) fn mentions_model_unavailable(lc: &str) -> bool {
    use std::sync::OnceLock;
    static NAMED: OnceLock<regex::Regex> = OnceLock::new();
    static FILE: OnceLock<regex::Regex> = OnceLock::new();
    static SENTENCE: OnceLock<regex::Regex> = OnceLock::new();
    static CODE: OnceLock<regex::Regex> = OnceLock::new();
    static ANTHROPIC: OnceLock<regex::Regex> = OnceLock::new();
    // The phrase, a colon or a blank (never a line break), maybe a quote, then the word.
    let named = NAMED.get_or_init(|| {
        regex::Regex::new(
            r#"(?:model (?:is )?(?:not found|not available|unavailable)|no such model|unknown model|invalid model|not a valid model)(?::[ \t]*|[ \t]+)(['"`]?)([a-z0-9][a-z0-9._:/\-]*)"#,
        )
        .expect("constant regex compiles")
    });
    // A file name, maybe with a line and column, maybe followed by punctuation: `lib.rs:3:1.`.
    let file = FILE.get_or_init(|| {
        regex::Regex::new(r"\.[a-z][a-z0-9]{0,5}(?::[0-9]+)*[.,;:]*$")
            .expect("constant regex compiles")
    });
    // The vendors' own sentences, each from where it starts.
    let sentence = SENTENCE.get_or_init(|| {
        regex::Regex::new(concat!(
            // OpenCode.
            r"request failed: model is unavailable",
            // Claude Code (its own text, from the CLI's bundle).
            r"|there's an issue with the selected model|api model not found:",
            // Codex: "The 'x' model is not supported when using Codex with a ChatGPT account."
            r#"|(?:the [`'"][^`'"\n]+[`'"] )?model is not supported when using codex"#,
            // OpenAI's API: "The model `gpt-x` does not exist (or you do not have access to it)."
            r#"|the model [`'"][^`'"\n]+[`'"] does not exist"#,
            // Gemini: "models/gemini-x is not found for API version v1beta".
            r"|models/[a-z0-9._\-]+ is not found for api version",
            // OpenCode's error, by its name.
            r"|providermodelnotfounderror:",
        ))
        .expect("constant regex compiles")
    });
    let code = CODE.get_or_init(|| {
        regex::Regex::new(
            r#""(?:code|type)"\s*:\s*"(?:model_not_found|invalid_model)"|"name"\s*:\s*"providermodelnotfounderror""#,
        )
        .expect("constant regex compiles")
    });
    // Anthropic's API: `{"type":"not_found_error","message":"model: claude-x"}`.
    let anthropic = ANTHROPIC.get_or_init(|| {
        regex::Regex::new(r#""not_found_error".*"message"\s*:\s*"model:"#)
            .expect("constant regex compiles")
    });
    let model_id = |id: &str| {
        let letters = id
            .as_bytes()
            .windows(2)
            .any(|w| w.iter().all(u8::is_ascii_lowercase));
        letters
            && id.contains(|c: char| c.is_ascii_digit())
            && id.contains(['-', '/', '.'])
            && !file.is_match(id)
    };
    // Warnings a CLI prints before its error (Node's deprecation notices and the hint after
    // them, a `Warning:` line) are passed over. Nothing else is: a log or test line before the
    // error makes the text a log.
    let warning = |l: &str| {
        l.starts_with("(node:") || l.starts_with("(use `node --trace-") || l.starts_with("warning:")
    };
    let all = lc.trim();
    let skipped: usize = all
        .split_inclusive('\n')
        .take_while(|l| warning(l))
        .map(str::len)
        .sum();
    let trimmed = &all[skipped..];
    // The text that is itself the error: its first line. A log, a panic's message or an echoed
    // fixture after it is not.
    let first = trimmed.lines().next().unwrap_or_default();
    // Only error labels, an HTTP status and punctuation.
    let error_label = |before: &str| {
        before
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .all(|w| {
                matches!(
                    w,
                    "error"
                        | "api"
                        | "request"
                        | "failed"
                        | "unexpected"
                        | "status"
                        | "not"
                        | "found"
                        | "upstream"
                ) || w.bytes().all(|b| b.is_ascii_digit())
            })
    };
    // A JSON body right after the labels, where the first line's `{` is.
    let body_at = first.find('{').filter(|&b| error_label(&first[..b]));
    // Whether a match at `at` on the first line is in the error: after labels only, or in its
    // body (a match before the body is among the labels).
    let in_error = |at: usize| error_label(&first[..at]) || body_at.is_some();
    let short = !trimmed.contains('\n') && trimmed.len() <= 120;
    let refused = |c: &regex::Captures| {
        let quoted = !c[1].is_empty();
        let at = c.get(0).map_or(0, |m| m.start());
        model_id(&c[2]) && in_error(at) && (quoted || short)
    };
    // The body read as JSON (over several lines when the whole text is one, and up to its
    // close: Codex adds `, url: …` after it): its error's code, type, name or message.
    let body_says = || {
        let Some(Ok(body)) = body_at.and_then(|b| {
            serde_json::Deserializer::from_str(&trimmed[b..])
                .into_iter::<serde_json::Value>()
                .next()
        }) else {
            return false;
        };
        let text = |at: &str| body.pointer(at).and_then(serde_json::Value::as_str);
        ["/error/code", "/error/type"]
            .iter()
            .any(|at| matches!(text(at), Some("model_not_found" | "invalid_model")))
            || text("/name") == Some("providermodelnotfounderror")
            || text("/error/type") == Some("not_found_error")
                && text("/error/message").is_some_and(|m| m.starts_with("model:"))
            || text("/error/message").is_some_and(|m| {
                sentence.is_match(m) || named.captures_iter(m).any(|c| model_id(&c[2]))
            })
    };
    let whole = matches!(
        trimmed.trim_end_matches(['.', '!']),
        "model is unavailable" | "model not found" | "model not available on your plan"
    );
    sentence.find_iter(first).any(|m| in_error(m.start()))
        || body_at.is_some_and(|b| code.is_match(&first[b..]) || anthropic.is_match(&first[b..]))
        || body_says()
        || named.captures_iter(first).any(|c| refused(&c))
        // Claude Code: "Claude Opus is not available with the Claude Pro plan. … run /logout
        // and /login for the plan to take effect." (a model the plan lacks, not a lost login).
        || (lc.contains("is not available with the claude") && lc.contains(" plan"))
        // Claude Code: "The model x is not available on your Bedrock deployment. … ask your
        // admin to enable this model."
        || (lc.contains("is not available on your") && lc.contains("enable this model"))
        || whole
}

/// Whether a CLI's error refuses the turn for the account's own billing or sign-in, and which
/// ([`ReasonCode`]). Read from the lowercase error text only, never from a reply:
///
/// * a payment past due or declined → [`ReasonCode::BillingPastDue`] (Claude Code: "Claude
///   Code can't use your Claude subscription, usually because a payment is past due");
/// * a subscription or plan the tool can't use (expired, cancelled, inactive, a deactivated
///   workspace or organization, "can't use your … subscription") →
///   [`ReasonCode::SubscriptionUnusable`];
/// * a sign-in that expired or was revoked → [`ReasonCode::SignInExpired`];
/// * no sign-in at all → [`ReasonCode::NotSignedIn`].
///
/// A billing refusal wins over sign-in words (Claude Code's past-due text says to "renew"),
/// and both win over limit words (its link ends in `/billing`). Running out of usage is not a
/// refusal: "upgrade your subscription to increase your limits" stays a used-up plan.
pub fn account_refusal(text: &str) -> Option<ReasonCode> {
    static PAST_DUE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static UNUSABLE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static EXPIRED: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static SIGNED_OUT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let t = text.to_ascii_lowercase();
    let past_due = PAST_DUE.get_or_init(|| {
        regex::Regex::new(concat!(
            r"\bpayment (?:is |was )?(?:past[ -]due|overdue)\b",
            r"|\bpast[ -]due (?:payment|balance|invoice|account)\b",
            r"|\b(?:payment|card|payment method) (?:was |has been )?declined\b",
            r"|\bunpaid invoice\b",
        ))
        .expect("valid pattern")
    });
    let unusable = UNUSABLE.get_or_init(|| {
        regex::Regex::new(concat!(
            r"\b(?:can't|can\x{2019}t|cannot|can not|unable to) use your [\w .()-]{0,40}\b(?:subscription|plan)\b",
            r"|\b(?:subscription|membership|plan) (?:has |is |was )?(?:expired|ended|cancell?ed|inactive|not active|suspended|paused)\b",
            r"|\bno active (?:subscription|plan|membership)\b",
            r"|\b(?:does not|doesn't|doesn\x{2019}t) have an active (?:subscription|plan|membership)\b",
            r"|\b(?:account|workspace|organization|organisation) (?:has been |is |was )?(?:suspended|disabled|deactivated|banned)\b",
            r"|\bdeactivated_workspace\b|\boauth_not_allowed_for_organization\b",
            r"|\baccount is not eligible\b|\bnot eligible for (?:gemini|code assist|this (?:plan|service))\b",
            r"|\bto use codex with your chatgpt plan\b",
        ))
        .expect("valid pattern")
    });
    let expired = EXPIRED.get_or_init(|| {
        regex::Regex::new(concat!(
            r"\b(?:oauth |access |auth |refresh |id )?token (?:has |is )?(?:expired|revoked|invalid)\b",
            r"|\bexpired (?:oauth |access |auth )?token\b",
            r"|\b(?:sign-in|login|credentials?) (?:has |have )?expired\b",
            r"|\bcould not be refreshed\b|\brefresh_token_reused\b|\binvalid_grant\b",
            r"|\btoken has been invalidated\b",
            r"|\b(?:sign|log) (?:out and (?:sign|log) )?in again\b|\bre-?authenticate\b",
        ))
        .expect("valid pattern")
    });
    let signed_out = SIGNED_OUT.get_or_init(|| {
        regex::Regex::new(concat!(
            r"\bnot (?:logged|signed) in\b",
            r"|\bplease (?:run /login|log ?in|sign ?in)\b|\brun /login\b",
            r"|\bno (?:auth(?:entication)? )?credentials (?:found|configured)\b",
            r"|\binvalid api key\b|\bproviderautherror\b",
            r"|\bmissing bearer (?:or basic )?authentication\b",
            r"|\bplease set an auth method\b",
        ))
        .expect("valid pattern")
    });
    if past_due.is_match(&t) {
        Some(ReasonCode::BillingPastDue)
    } else if unusable.is_match(&t) {
        Some(ReasonCode::SubscriptionUnusable)
    } else if expired.is_match(&t) {
        Some(ReasonCode::SignInExpired)
    } else if signed_out.is_match(&t) || sign_in_required(&t) {
        Some(ReasonCode::NotSignedIn)
    } else {
        None
    }
}

/// "Authentication required", "Login required", "Sign-in required": the account is not
/// signed in. Not when the sign-in is required for one action on one thing or for one
/// resource: to push, pull, clone, fetch, publish, view, access, download or install, or for a
/// registry, a URL or a host ("authentication required to push", "Authentication required
/// for registry ..."). Those are a tool's. Required to go on, to use the CLI, or for the CLI
/// or its service ("Login required to continue", "Sign-in required for Claude") is the CLI's.
fn sign_in_required(t: &str) -> bool {
    static REQUIRED: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static ONE_THING: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let one_thing = ONE_THING.get_or_init(|| {
        regex::Regex::new(concat!(
            r"^ (?:to (?:push|pull|clone|fetch|publish|view|access|download|install)\b",
            r"|for (?:(?:the )?registry\b|https?://|[\w-]+(?:\.[\w-]+)+))",
        ))
        .expect("valid pattern")
    });
    REQUIRED
        .get_or_init(|| {
            regex::Regex::new(r"\b(?:login|sign-in|sign in|authentication) (?:is )?required\b")
                .expect("valid pattern")
        })
        .find_iter(t)
        .any(|m| !one_thing.is_match(&t[m.end()..]))
}

/// Normalizes vendor failure text at the integration boundary. Only this function looks at
/// text; routing consumes the resulting [`ErrorKind`].
pub fn classify_text(text: &str) -> ProviderError {
    // The account's own billing or sign-in refused the turn: it is set aside (or must sign in
    // again) and the next account takes the work at once. A full disk still comes first.
    if !tamma_core::disk_full::mentions_no_space(text) {
        if let Some(code) = account_refusal(text) {
            return ProviderError::refused(code, text);
        }
    }
    classify_plain(text)
}

/// Whose bare stderr is read: CLIs with error shapes of their own besides the shared ones
/// ([`cli_error_lines`]). Each is a real line the CLI printed signed out; no billing refusal
/// was ever seen in them, so billing words count only in the shared shapes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StderrCli {
    /// Every CLI with no shapes of its own (Claude Code, Codex, Gemini, OpenCode, Cursor, ...).
    #[default]
    Shared,
    /// Kimi Code, signed out (2.6.3): `error: failed to run prompt: No model configured. Run
    /// \`kimi\` and use /login to sign in, then retry; ...`.
    Kimi,
    /// Antigravity (`agy`), signed out (1.6.1): `Authentication required. Please visit the URL
    /// to log in:`, then `Error: authentication timed out.` and `error: authentication failed
    /// or timed out`.
    Antigravity,
}

impl StderrCli {
    /// The shapes for a driver's CLI: Kimi Code's registry agent, Antigravity, or the shared.
    pub fn of(kind: &DriverKind) -> Self {
        match kind {
            DriverKind::Antigravity => StderrCli::Antigravity,
            DriverKind::AcpRegistry(slug) if matches!(slug.as_str(), "kimi-code" | "kimi") => {
                StderrCli::Kimi
            }
            _ => StderrCli::Shared,
        }
    }

    /// One of this CLI's own sign-in failures, exactly as it prints it. Each is a line of the
    /// CLI's own ([`cli_error_lines`]) and reads as not signed in. Any other lowercase
    /// `error: ...` (cargo, git, gh, a publish) or "Authentication required ..." (a registry)
    /// is a tool's.
    fn signed_out(self, l: &str) -> bool {
        let l = l.trim_end();
        match self {
            StderrCli::Shared => false,
            StderrCli::Kimi => {
                l.starts_with("error: failed to run prompt: ")
                    && l.contains("use /login to sign in")
            }
            StderrCli::Antigravity => {
                l.starts_with("Authentication required. Please visit the URL to log in")
                    || matches!(
                        l,
                        "Error: authentication timed out."
                            | "Error: authentication timed out"
                            | "error: authentication failed or timed out"
                    )
            }
        }
    }
}

/// Where the lines [`cli_error_lines`] returns came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OwnLines {
    /// At least one opens with a shared error lead (`Error:`, `API Error`, ...).
    Leads,
    /// Only the CLI's own sign-in sentences ([`StderrCli::signed_out`]).
    SignInOnly,
    /// The whole stderr, a few plain sentences.
    Plain,
}

/// The lines of a CLI's bare stderr that are the CLI's own error, as an allowlist of the
/// CLIs' error shapes. Stderr also carries what the CLI's tools and test runs printed ("gh: not
/// logged in", a Jest "\u{2715} shows a banner when payment is past due", a diff's `-
/// "message": ...`, Rust's `left: "..."`, a thrown `Error: ...` and its `at ...` frames): their
/// billing or sign-in words are never the account's. A line counts when, unindented, it
/// - opens with an error lead the CLIs print: `Error:`, `Error 403:`/`Error 402 ...`,
///   `ERROR:`, `API Error`, `Received an error:`, Codex's `unexpected status 401 ...`, or a
///   log line's timestamp then `ERROR`, and is not the head of a stack trace (a frame such
///   as `    at Billing.check (...)` or `    at src/x.js:3:5` next);
/// - or is one of `cli`'s own sign-in failures ([`StderrCli::signed_out`]);
/// - or is the whole stderr (up to three such lines, a Node runtime's warnings aside), each
///   a plain sentence: it starts with a capital letter and carries no test framing (`::`,
///   check or cross marks, `expect(`, `assert`).
///
/// Any other lowercase `error: ...` is no lead: cargo, git, gh and test runners print it
/// ("error: test failed, to rerun pass ..."). Signed out, codex prints `Error: Not logged
/// in`, gemini a plain "Please set an Auth method ..." and claude its refusal on stdout.
fn cli_error_lines(stderr: &str, cli: StderrCli) -> (Vec<&str>, OwnLines) {
    static LOG_ERROR: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let log_error = LOG_ERROR.get_or_init(|| {
        regex::Regex::new(r"^\[?\d{4}-\d{2}-\d{2}[T ][\d:.]+Z?\]?\s+ERROR\b")
            .expect("valid pattern")
    });
    static CODEX_STATUS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let codex_status = CODEX_STATUS
        .get_or_init(|| regex::Regex::new(r"^unexpected status \d{3}\b").expect("valid pattern"));
    // A JavaScript stack frame: `at [async |new ]<name> (` or `at <path>:<line>[:<col>]`.
    static FRAME: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let frame = FRAME.get_or_init(|| {
        regex::Regex::new(
            r"^\s+at (?:(?:async |new )?[\w$.<>\[\]]+(?: \[as [\w$]+\])? \(|\S+:\d+(?::\d+)?\)?$)",
        )
        .expect("valid pattern")
    });
    let lead = |l: &str| {
        let after_error = l.strip_prefix("Error ").unwrap_or_default();
        l.starts_with("Error:")
            || after_error.starts_with(|c: char| c.is_ascii_digit())
            || l.starts_with("ERROR:")
            || l.starts_with("API Error")
            || l.starts_with("Received an error:")
            || codex_status.is_match(l)
            || log_error.is_match(l)
    };
    let plain_sentence = |l: &str| {
        const FRAMING: &[&str] = &[
            "::", "\u{2715}", "\u{2713}", "\u{2714}", "\u{2717}", "\u{2718}", "\u{25cf}",
            "\u{203a}", "expect(", "assert",
        ];
        let lower = l.to_ascii_lowercase();
        l.starts_with(|c: char| c.is_ascii_uppercase())
            && !FRAMING.iter().any(|f| lower.contains(f))
    };
    // A Node runtime's warnings ("(node:42) DeprecationWarning: ...", "(Use `node
    // --trace-...") come before the CLI's own words: they are neither its error nor framing.
    let runtime_warning = |l: &str| l.starts_with("(node:") || l.starts_with("(Use `node ");
    let lines: Vec<&str> = stderr
        .lines()
        .filter(|l| !l.trim().is_empty() && !runtime_warning(l))
        .collect();
    let unindented = |l: &&str| !l.starts_with(char::is_whitespace);
    // A thrown error's first line ("Error: Your payment is past due" over "    at
    // Billing.check (...)"): code that ran threw it, a test's or a tool's, not the CLI's
    // refusal, which it prints as a message. So is a refusal a Node CLI throws with its
    // stack: the price of never reading a test's thrown billing error as the account's.
    let stack_head = |i: usize| lines.get(i + 1).is_some_and(|next| frame.is_match(next));
    let mut shared = false;
    let own: Vec<&str> = lines
        .iter()
        .enumerate()
        .filter(|(i, l)| {
            if !unindented(l) || stack_head(*i) {
                return false;
            }
            let is_lead = lead(l);
            shared |= is_lead;
            is_lead || cli.signed_out(l)
        })
        .map(|(_, l)| *l)
        .collect();
    if !own.is_empty() {
        let from = if shared {
            OwnLines::Leads
        } else {
            OwnLines::SignInOnly
        };
        return (own, from);
    }
    if lines.len() <= 3 && lines.iter().all(|l| unindented(l) && plain_sentence(l)) {
        return (lines, OwnLines::Plain);
    }
    (Vec::new(), OwnLines::Leads)
}

/// [`classify_text`] for a CLI's bare stderr, which also carries what its tools and test runs
/// printed. Only the CLI's own error lines ([`cli_error_lines`]) are read for the account's
/// refusal ([`account_refusal`]). A sign-in failure counts only in the CLI's own sign-in
/// words (that same pattern set): a bare "401" or "login" never signs the account out.
pub fn classify_stderr(stderr: &str) -> ProviderError {
    classify_cli_stderr(StderrCli::Shared, stderr)
}

/// [`classify_stderr`] with `cli`'s own sign-in failures ([`StderrCli`]) besides the shared
/// shapes. For Kimi Code and Antigravity a whole stderr of plain sentences sets the account
/// aside only for billing: their sign-in failures have shapes of their own, so a tool's
/// "Authentication required" never signs them out.
pub fn classify_cli_stderr(cli: StderrCli, stderr: &str) -> ProviderError {
    // Only what is never the account's plan or sign-in reads through (a rate limit, a prompt
    // too long, a full disk). Quota, usage, plan, model or sign-in words here are a test's or
    // a tool's ("Billing › renders ...").
    let plain_kinds_only = |text: &str| {
        let e = classify_plain(text);
        match e.kind {
            ErrorKind::RateLimited | ErrorKind::ContextOverflow | ErrorKind::DiskFull => {
                ProviderError {
                    message: stderr.to_owned(),
                    ..e
                }
            }
            _ => ProviderError::new(ErrorKind::Unknown, stderr),
        }
    };
    let (own, from) = cli_error_lines(stderr, cli);
    if own.is_empty() {
        return plain_kinds_only(stderr);
    }
    let signed_out = own.iter().any(|l| cli.signed_out(l));
    let own = own.join("\n");
    if !tamma_core::disk_full::mentions_no_space(&own) {
        let sign_in_words_count = cli == StderrCli::Shared || from != OwnLines::Plain;
        match account_refusal(&own) {
            Some(ReasonCode::NotSignedIn | ReasonCode::SignInExpired) if !sign_in_words_count => {}
            Some(code) => return ProviderError::refused(code, stderr),
            None => {}
        }
        if signed_out {
            return ProviderError::refused(ReasonCode::NotSignedIn, stderr);
        }
    }
    if from == OwnLines::SignInOnly {
        return plain_kinds_only(&own);
    }
    let mut e = classify_plain(&own);
    if e.kind == ErrorKind::AuthExpired {
        // Not the CLI's own sign-in words (those are refusals above): a tool's 401 or login.
        e.kind = ErrorKind::Unknown;
    }
    e.message = stderr.to_owned();
    e
}

/// A `429` or `529` as an HTTP status, in lowercase text:
/// - after a status word: `http`, `http_status`, `status`, `status code`/`status_code`/
///   `statuscode`, `status was`, `error`, `error_code`, `code`, `api`, `upstream`,
///   `returned`, `received (a)`, `got (a)`, `responded with (a)`, `with (a)` ("HTTP 429.",
///   `{"statusCode":429}`, "Error: 429: slow down", "Received a 429 error", "Server returned
///   529", "Anthropic API 429");
/// - in parentheses or brackets ("Rate limit exceeded (429)", "[429]");
/// - at the end of a failed fetch or request's line ("Failed to fetch: 429", "Failed to
///   fetch <resource> - 529", "request failed: 429");
/// - before its kind or the providers' own rate-limit words ("429 Too Many Requests", "429
///   rate limit reached", "429 Client Error", "429 status code (no body)");
/// - at the start of its line before a JSON or HTML body (`429 {"error": ...}`, `529
///   <html>`);
/// - alone on its line.
///
/// Never a number that only holds those digits (a timing "0.429s", a port, an id, a line
/// `file.rs:429:5`), a count after a status word ("Error: 429 tests passed", "status 529
/// items", "429 KB", "api: 429 requests served"), any line that only ends in `: 429`
/// ("Total: 429", "PID: 429"), a numbered listing (`429\t{`, `529 <div>`), an exit's code or
/// status ("exit code 429", "exited with status 529"), or a name ("Error: 429
/// ratelimiter.rs").
fn rate_limit_status(t: &str) -> bool {
    static AFTER_WORD: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static OTHER: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static COUNT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let after_word = AFTER_WORD.get_or_init(|| {
        regex::Regex::new(concat!(
            r#"(?:^|[^a-z0-9_])(?P<word>http[_ ]?status(?:[_ ]?code)?|http(?:/[\d.]+)?"#,
            r#"|status(?:[_ ]?code| was)?|error[_ ]?code|error|code|api|upstream|returned"#,
            r#"|responded with(?: an?)?|received(?: an?)?|got(?: an?)?|with(?: an?)?)"#,
            r#"["']?\s*[:=]?\s*["']?(?:429|529)"#,
        ))
        .expect("valid pattern")
    });
    let other = OTHER.get_or_init(|| {
        regex::Regex::new(concat!(
            r"[(\[](?:429|529)[)\]]",
            r"|(?m:^\s*(?:429|529)\s*$)",
            // A failed fetch or request with its status last: wrangler's `Failed to fetch
            // repository catalog: ${status}`, workers-utils' `Failed to fetch ${resource} -
            // ${status}`, miniflare's `request failed: ${status} ${statusText}`.
            r"|(?m:(?:failed to fetch|request failed)\b[^\n]*?(?::|\s-)\s+(?:429|529)\s*$)",
            // The Stainless SDKs' (openai-node, anthropic-sdk) `${status} ${body}`: a JSON
            // object or an HTML page.
            r#"|(?m:^[ \t]*(?:429|529) (?:\{\s*"|<(?:!doctype|html|\?xml|head|body|title|h1)\b))"#,
            r"|(?:^|[^\w.:/-])(?:429|529)\s*[:,-]?\s*",
            r"(?:too many requests|rate[ _-]?limit(?:s|ed|ing)?\b|overloaded|quota|resource_exhausted|throttl",
            r"|status code\b|client error\b|server error\b)",
        ))
        .expect("valid pattern")
    });
    // A count right after the number: "429 tests passed", "529 files changed".
    let count = COUNT.get_or_init(|| {
        regex::Regex::new(concat!(
            r"^\s+(?:tests?|files?|items?|rows?|lines?|records?|entries|bytes?|changes?",
            r"|passed|failed|skipped|passing|failing|pending|warnings?|errors|events?|issues?",
            r"|results?|users?|times?|ms|seconds?|[kmg]i?b|of|out of)\b",
        ))
        .expect("valid pattern")
    });
    // What follows the number: the end, or a separator that is not part of a name, a path
    // or a decimal ("429.", "429: slow down", but not "429.rs" or ":429:5").
    let status_tail = |after: &str| {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        match after.chars().next() {
            None => true,
            Some(c) if word(c) => false,
            Some('.' | ':') => !after[1..].starts_with(word),
            Some(_) => {
                !count.is_match(after)
                    && !after
                        .split_whitespace()
                        .next()
                        .is_some_and(|w| w.contains("ratelimit") || w.contains('.') && w.len() > 1)
            }
        }
    };
    after_word.captures_iter(t).any(|c| {
        let (Some(all), Some(word)) = (c.get(0), c.name("word")) else {
            return false;
        };
        // An exit's code or status: "exit code 429", "exited with status 529".
        let before = t[..word.start()].trim_end();
        let exit = ["exit", "exited", "exited with"]
            .iter()
            .any(|e| before.ends_with(e));
        // `api` and `upstream` also name what a count is about ("api: 429 requests served"),
        // so after them the status ends its line or its clause ("Anthropic API 429",
        // "Upstream 529: overloaded").
        let after = &t[all.end()..];
        let clause_end = || {
            let rest = after.lines().next().unwrap_or("").trim_start();
            rest.is_empty() || rest.starts_with([':', ',', '.', ';', '{'])
        };
        !exit
            && status_tail(after)
            && (!matches!(word.as_str(), "api" | "upstream") || clause_end())
    }) || other.is_match(t)
}

/// [`classify_text`] without the account refusals.
fn classify_plain(text: &str) -> ProviderError {
    let t = text.to_ascii_lowercase();
    let hit_your_limit = t.contains("hit your") && t.contains("limit") && !t.contains("rate limit");
    let plan_limit = hit_your_limit || t.contains("usage limit");
    // A full disk first: a tool that can't write says so whatever else its text mentions,
    // and another account would hit the same disk.
    // Context overflow next: "You've hit your context limit" is not a plan limit.
    let kind = if tamma_core::disk_full::mentions_no_space(text) {
        ErrorKind::DiskFull
    } else if t.contains("prompt is too long")
        || t.contains("context length")
        || t.contains("context window")
        || t.contains("context limit")
        || t.contains("maximum context")
        || t.contains("too many tokens")
    {
        ErrorKind::ContextOverflow
    } else if mentions_model_unavailable(&t) && !plan_limit {
        // An error about the model is the model's even when it carries a limit word ("retry
        // in 5s", "your credit is not affected"). Only a plan's own limit wins over it: "usage
        // limit reached. The model is not available on your plan" is the plan running out.
        ErrorKind::ModelUnavailable
    } else if let Some(kind) = limit_kind(&t) {
        kind
    } else if hit_your_limit {
        // Claude Code: "You've hit your limit · resets 5am", "You've hit your weekly limit".
        ErrorKind::QuotaExhausted
    } else if rate_limit_status(&t) || t.contains("overloaded") || t.contains("too many requests") {
        ErrorKind::RateLimited
    } else if t.contains("login")
        || t.contains("log in")
        || t.contains("authenticat")
        || t.contains("unauthorized")
        || t.contains("invalid api key")
        || t.contains("token has expired")
        || t.contains("token expired")
        || t.contains("401")
    {
        ErrorKind::AuthExpired
    } else {
        ErrorKind::Unknown
    };
    let now = crate::clock::Clock::now_ms(&crate::clock::SystemClock);
    let mut e = ProviderError::new(kind, text).with_reset_from(text, &[], now);
    if kind == ErrorKind::QuotaExhausted {
        let (id, wk) = if t.contains("weekly") {
            ("weekly", WindowKind::Weekly)
        } else if t.contains("monthly") {
            ("monthly", WindowKind::Monthly)
        } else if t.contains("5-hour") || t.contains("5 hour") || t.contains("session") {
            ("session", WindowKind::Session)
        } else {
            ("unknown", WindowKind::Other)
        };
        if id != "unknown" {
            e.window_id = Some(id.into());
        }
        e.window_kind = Some(wk);
    }
    e
}

fn u64_at(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// A whole reply that is exactly one of Claude Code's single-line plan-limit notices
/// ("Claude AI usage limit reached|1890000000", "You've hit your weekly limit · resets …",
/// "You're out of extra usage · resets …", "5-hour limit reached ∙ resets 3pm"). Anything
/// else (a sentence that goes on, a quoted banner, "your context limit") is a reply.
pub fn is_claude_limit_notice(text: &str) -> bool {
    static NOTICE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = NOTICE.get_or_init(|| {
        const PLAN: &str =
            "(?:5-hour|five-hour|session|weekly|daily|monthly|opus|sonnet|haiku|usage|plan|extra)";
        regex::Regex::new(&format!(
            r"(?i)^\s*(?:claude ai usage limit reached(?:\|\d{{9,13}})?|(?:you(?:'|\x{{2019}})ve hit your (?:{PLAN} ){{0,2}}limit|you(?:'|\x{{2019}})re out of (?:extra )?usage|(?:{PLAN} ){{1,2}}limit reached)(?:\s*[\x{{b7}}\x{{2219}}\x{{2022}}|\x{{2013}}\x{{2014}}-]\s*resets\s[\w ,:./()+-]{{1,60}})?)\.?\s*$"
        ))
        .expect("static Claude limit pattern")
    });
    text.len() <= 200 && !text.trim().contains('\n') && re.is_match(text)
}

/// The error for a plan-limit notice. The reply text never becomes the message.
pub fn claude_limit_notice_error(text: &str) -> ProviderError {
    let mut e = classify_text(text);
    e.kind = ErrorKind::QuotaExhausted;
    e.message = "Claude reported a usage limit".into();
    e
}

/// Parses Claude Code's `--output-format json` result object.
pub fn parse_claude_result(stdout: &str) -> Result<TurnOutcome, ProviderError> {
    parse_claude_result_with_launched(stdout, None)
}

/// Parses Claude Code's `--output-format json` result object, keeping `launched_model` separate
/// from the provider-reported primary model.
pub fn parse_claude_result_with_launched(
    stdout: &str,
    launched_model: Option<&str>,
) -> Result<TurnOutcome, ProviderError> {
    let line = stdout
        .lines()
        .rev()
        .find(|l| l.trim_start().starts_with('{'))
        .ok_or_else(|| {
            ProviderError::new(ErrorKind::Unknown, "claude produced no JSON result").uncertain()
        })?;
    let v: Value = serde_json::from_str(line).map_err(|_| {
        ProviderError::new(ErrorKind::Unknown, "claude result was not valid JSON").uncertain()
    })?;
    claude_result_after_with_models(&v, false, None, launched_model)
}

/// Claude usage object (`result.usage`, also streamed in `message_delta`) → [`TokenUsage`].
pub fn claude_usage(usage: &Value) -> TokenUsage {
    TokenUsage {
        input_tokens: u64_at(usage, "input_tokens"),
        output_tokens: u64_at(usage, "output_tokens"),
        cached_input_tokens: u64_at(usage, "cache_read_input_tokens"),
        reasoning_tokens: 0,
        cache_write_input_tokens: u64_at(usage, "cache_creation_input_tokens"),
    }
}

/// Which Claude usage fields were present.
pub fn claude_usage_reported(usage: &Value) -> crate::driver::UsageReported {
    crate::driver::UsageReported::from_keys(
        usage,
        "input_tokens",
        "output_tokens",
        Some("cache_read_input_tokens"),
        Some("cache_creation_input_tokens"),
    )
}

/// Strips Claude Code's context-window bracket suffix (`claude-opus-4-6[1m]` →
/// `claude-opus-4-6`), ignores Claude's local `<synthetic>` placeholder, and validates the token.
pub fn normalize_claude_model(raw: &str) -> Option<String> {
    let base = raw.trim().split('[').next().unwrap_or_default().trim();
    if base.eq_ignore_ascii_case("<synthetic>") || base.eq_ignore_ascii_case("synthetic") {
        return None;
    }
    safe_token("model", base).ok().map(str::to_owned)
}

fn claude_model_matches_launched(candidate: &str, launched: &str) -> bool {
    let c = candidate.to_ascii_lowercase();
    let l = launched.to_ascii_lowercase();
    if c == l || c.starts_with(&format!("{l}-")) {
        return true;
    }
    matches!(l.as_str(), "opus" | "sonnet" | "haiku") && c.contains(&format!("-{l}-"))
}

/// Resolves the provider-reported primary model and any helper models (`auxModels`) from a Claude
/// `result` frame.
///
/// Precedence for the provider-reported primary model:
/// 1. Explicit top-level `result.model`
/// 2. Primary assistant / session-init model observed on the stream (`streamed_primary`)
/// 3. Unambiguous match in `modelUsage`:
///    - When `launched_model` is provided: an exact (case-insensitive) entry in `modelUsage`, or
///      a single unambiguous family/alias match (never picking the first of multiple matching
///      generations such as `opus` matching both `claude-opus-4-1` and `claude-opus-4-6`).
///    - When `modelUsage` has exactly one distinct model (and `launched_model` was not ambiguous):
///      that sole model.
///
/// Never falls back to token counts, and never copies `launched_model` into the provider-reported
/// primary model (`launched_model` is kept in its own separate field on [`TurnOutcome`]). When
/// evidence is insufficient, primary is `None` and every distinct model in `modelUsage` is
/// preserved in `aux_models` (sorted, deduped).
pub fn claude_result_models(
    v: &Value,
    streamed_primary: Option<&str>,
    launched_model: Option<&str>,
) -> (Option<String>, Vec<String>) {
    let mut usage_models: Vec<String> = v
        .get("modelUsage")
        .and_then(Value::as_object)
        .map(|m| {
            m.keys()
                .filter_map(|name| normalize_claude_model(name))
                .collect()
        })
        .unwrap_or_default();
    usage_models.sort();
    usage_models.dedup();

    let result_model = v
        .get("model")
        .and_then(Value::as_str)
        .and_then(normalize_claude_model);
    let streamed = streamed_primary.and_then(normalize_claude_model);
    let launched = launched_model.and_then(normalize_claude_model);

    let primary = result_model.or(streamed).or_else(|| {
        if let Some(l) = launched.as_deref() {
            if let Some(exact) = usage_models.iter().find(|m| m.eq_ignore_ascii_case(l)) {
                return Some(exact.clone());
            }
            let matches: Vec<&String> = usage_models
                .iter()
                .filter(|m| claude_model_matches_launched(m, l))
                .collect();
            if matches.len() == 1 {
                return Some(matches[0].clone());
            }
            if matches.len() > 1 {
                return None;
            }
        }
        (usage_models.len() == 1).then(|| usage_models[0].clone())
    });

    let mut aux: Vec<String> = usage_models
        .into_iter()
        .filter(|m| primary.as_deref() != Some(m.as_str()))
        .collect();
    aux.sort();
    aux.dedup();
    (primary, aux)
}

/// The authoritative primary model a Claude `result` says did the work: top-level `model` first,
/// falling back to `modelUsage` only when no top-level `model` was reported.
pub fn claude_result_model(v: &Value) -> Option<String> {
    claude_result_models(v, None, None).0
}

/// Maps one Claude `result` object (single-shot JSON or the final `stream-json` frame).
pub fn claude_result_from_value(v: &Value) -> Result<TurnOutcome, ProviderError> {
    claude_result_after(v, false)
}

/// [`claude_result_from_value`] for a turn that may already have seen a rejected
/// `rate_limit_event`; then the event, not the reply text, decides (see the Claude driver).
pub fn claude_result_after(v: &Value, rejected: bool) -> Result<TurnOutcome, ProviderError> {
    claude_result_after_with_models(v, rejected, None, None)
}

/// One model's entry per line of a Claude `modelUsage`-shaped map (also
/// `model_usage_since_last_result`), sorted by model.
fn claude_model_usage(map: &serde_json::Map<String, Value>) -> Vec<crate::driver::ModelTokenUsage> {
    let mut model_usage: Vec<crate::driver::ModelTokenUsage> = Vec::new();
    for (name, u) in map {
        let Some(norm) = normalize_claude_model(name) else {
            continue;
        };
        let entry_usage = TokenUsage {
            input_tokens: u64_at(u, "inputTokens"),
            output_tokens: u64_at(u, "outputTokens"),
            cached_input_tokens: u64_at(u, "cacheReadInputTokens"),
            reasoning_tokens: 0,
            cache_write_input_tokens: u64_at(u, "cacheCreationInputTokens"),
        };
        let entry_reported = crate::driver::UsageReported::from_keys(
            u,
            "inputTokens",
            "outputTokens",
            Some("cacheReadInputTokens"),
            Some("cacheCreationInputTokens"),
        );
        let entry_cost = u
            .get("costUSD")
            .and_then(Value::as_f64)
            .filter(|c| c.is_finite() && *c >= 0.0)
            .map(|c| (c * 1_000_000.0).round() as i64);
        crate::driver::merge_model_usage_with_cost(
            &mut model_usage,
            &norm,
            entry_usage,
            Some(entry_reported),
            entry_cost,
        );
    }
    model_usage.sort_by(|a, b| a.model.cmp(&b.model));
    model_usage
}

/// Builds the [`TurnOutcome`] usage/model/cost payload from a Claude `result` frame. Shared by
/// both successful results and error results (e.g. `error_max_turns`) so spend before a failure
/// is preserved via [`ProviderError::partial_outcome`].
fn claude_result_outcome(
    v: &Value,
    text: &str,
    streamed_primary: Option<&str>,
    launched_model: Option<&str>,
) -> TurnOutcome {
    let usage = v.get("usage").cloned().unwrap_or(Value::Null);
    // Preserve Claude's session total for the hub to turn into a per-turn cost.
    let cost = v
        .get("total_cost_usd")
        .and_then(Value::as_f64)
        .filter(|c| c.is_finite() && *c >= 0.0)
        .map(|c| (c * 1_000_000.0).round() as i64);
    let (model, aux_models) = claude_result_models(v, streamed_primary, launched_model);
    let launched = launched_model.and_then(normalize_claude_model);
    let model_usage = v
        .get("modelUsage")
        .and_then(Value::as_object)
        .map(claude_model_usage)
        .unwrap_or_default();
    let mut total_usage = claude_usage(&usage);
    let mut total_reported = claude_usage_reported(&usage);
    if !model_usage.is_empty() {
        let mut sum = TokenUsage::default();
        let mut sum_reported = crate::driver::UsageReported::default();
        for entry in &model_usage {
            sum.input_tokens = sum.input_tokens.saturating_add(entry.usage.input_tokens);
            sum.output_tokens = sum.output_tokens.saturating_add(entry.usage.output_tokens);
            sum.cached_input_tokens = sum
                .cached_input_tokens
                .saturating_add(entry.usage.cached_input_tokens);
            sum.cache_write_input_tokens = sum
                .cache_write_input_tokens
                .saturating_add(entry.usage.cache_write_input_tokens);
            if let Some(r) = entry.reported {
                sum_reported = sum_reported.union(r);
            }
        }
        // When top-level `usage` only covers the primary turn while `modelUsage` includes
        // subagent/helper calls, take the per-bucket max so billed helper tokens are never dropped.
        total_usage.input_tokens = total_usage.input_tokens.max(sum.input_tokens);
        total_usage.output_tokens = total_usage.output_tokens.max(sum.output_tokens);
        total_usage.cached_input_tokens =
            total_usage.cached_input_tokens.max(sum.cached_input_tokens);
        total_usage.cache_write_input_tokens = total_usage
            .cache_write_input_tokens
            .max(sum.cache_write_input_tokens);
        total_reported = total_reported.union(sum_reported);
    }
    TurnOutcome {
        output: text.to_owned(),
        native_thread_id: v
            .get("session_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        usage: total_usage,
        reported_cost_micros: cost,
        reported_cost_is_incremental: false,
        headers: Vec::new(),
        usage_id: v.get("uuid").and_then(Value::as_str).map(str::to_owned),
        model,
        launched_model: launched,
        aux_models,
        session_report: (cost.is_some() || !model_usage.is_empty()).then(|| {
            crate::driver::SessionReport {
                cost_micros: cost,
                models: model_usage.clone(),
                results: 1,
                since_last: v
                    .get("model_usage_since_last_result")
                    .and_then(Value::as_object)
                    .map(claude_model_usage),
                result_indices: v
                    .get("result_index")
                    .and_then(Value::as_u64)
                    .map(|index| (index, index)),
            }
        }),
        model_usage,
        usage_reported: Some(total_reported),
        usage_from_session_log: false,
        single_request: false,
        tool_activity: false,
    }
}

fn outcome_has_spend(o: &TurnOutcome) -> bool {
    o.usage.total() > 0 || o.reported_cost_micros.is_some() || !o.model_usage.is_empty()
}

/// [`claude_result_after`] with the streamed primary assistant/init model and the model we
/// launched with, so helper models in `modelUsage` never overwrite the primary model.
pub fn claude_result_after_with_models(
    v: &Value,
    rejected: bool,
    streamed_primary: Option<&str>,
    launched_model: Option<&str>,
) -> Result<TurnOutcome, ProviderError> {
    let text = v.get("result").and_then(Value::as_str).unwrap_or_default();
    let outcome = claude_result_outcome(v, text, streamed_primary, launched_model);
    if v.get("is_error").and_then(Value::as_bool).unwrap_or(false) {
        let detail = if text.is_empty() {
            v.get("errors")
                .and_then(Value::as_array)
                .map(|errs| {
                    errs.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("; ")
                })
                .filter(|s| !s.is_empty())
                .or_else(|| v.get("subtype").and_then(Value::as_str).map(str::to_owned))
                .unwrap_or_else(|| "claude reported an error".to_owned())
        } else {
            text.to_owned()
        };
        let mut err = classify_text(&detail);
        // Claude Code names a subscription it can't use in its error code too (HTTP 403
        // `oauth_not_allowed_for_organization`), whatever its sentence says.
        if err.code.is_none()
            && v.get("api_error_code").and_then(Value::as_str)
                == Some("oauth_not_allowed_for_organization")
        {
            err = ProviderError::refused(ReasonCode::SubscriptionUnusable, &detail);
        }
        if outcome_has_spend(&outcome) {
            err = err.with_partial_outcome(outcome);
        }
        return Err(err);
    }
    // Claude Code may send its plan-limit notice as an ordinary reply. The model wrote
    // nothing then; a reply with output tokens is the model's own text.
    let no_output = v
        .pointer("/usage/output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        == 0;
    if !rejected && no_output && is_claude_limit_notice(text) {
        let mut err = claude_limit_notice_error(text);
        if outcome_has_spend(&outcome) {
            err = err.with_partial_outcome(outcome);
        }
        return Err(err);
    }
    Ok(outcome)
}

/// Whether `line` is a standalone Codex UI leaf directive such as
/// `::browser-complete{title="Could not access browser"}`.
fn is_codex_ui_directive_line(line: &str) -> bool {
    let trimmed = line.trim();
    let Some(rest) = trimmed.strip_prefix("::") else {
        return false;
    };
    let Some((name, attrs)) = rest.split_once('{') else {
        return false;
    };
    !name.is_empty()
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        && attrs.ends_with('}')
}

/// Drops standalone Codex UI leaf directives (`::browser-complete{...}`, etc.)
/// outside fenced code blocks so they never pollute a turn's reply or break
/// downstream JSON extraction.
pub(crate) fn strip_codex_ui_directives(text: &str) -> String {
    let mut in_fence: Option<char> = None;
    let mut kept = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some(fence) = in_fence {
            if trimmed.starts_with(fence)
                && trimmed.chars().take_while(|&c| c == fence).count() >= 3
                && trimmed.trim_start_matches(fence).trim().is_empty()
            {
                in_fence = None;
            }
            kept.push(line);
            continue;
        }
        if let Some(first) = trimmed.chars().next() {
            if (first == '`' || first == '~')
                && trimmed.chars().take_while(|&c| c == first).count() >= 3
            {
                in_fence = Some(first);
                kept.push(line);
                continue;
            }
        }
        if is_codex_ui_directive_line(line) {
            continue;
        }
        kept.push(line);
    }
    kept.join("\n")
}

/// Assembles Codex `agentMessage` items into a turn's final reply: strips
/// standalone UI directive lines from every item and, when the model tagged
/// any non-empty item with `phase: "final_answer"`, returns only those
/// terminal items rather than prepending intermediate `commentary` updates.
pub(crate) fn assemble_codex_messages<'a>(
    items: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
) -> String {
    let cleaned: Vec<(String, Option<&'a str>)> = items
        .into_iter()
        .map(|(text, phase)| (strip_codex_ui_directives(text), phase))
        .filter(|(text, _)| !text.trim().is_empty())
        .collect();
    let has_final = cleaned
        .iter()
        .any(|(_, phase)| *phase == Some("final_answer"));
    cleaned
        .into_iter()
        .filter(|(_, phase)| !has_final || *phase == Some("final_answer"))
        .map(|(text, _)| text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Parses Codex `exec --json` JSONL events.
pub fn parse_codex_events(stdout: &str) -> Result<TurnOutcome, ProviderError> {
    let mut thread = None;
    let mut messages: Vec<(String, Option<String>)> = Vec::new();
    let mut usage = TokenUsage::default();
    let mut reported = crate::driver::UsageReported::default();
    let mut models = crate::driver::TurnModelTracker::default();
    let mut completed = false;
    for line in stdout.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let is_user_item = v
            .pointer("/item/type")
            .and_then(Value::as_str)
            .is_some_and(|t| {
                t.eq_ignore_ascii_case("user_message") || t.eq_ignore_ascii_case("userMessage")
            });
        if !is_user_item {
            for ptr in ["/model", "/turn/model", "/thread/model", "/item/model"] {
                if let Some(m) = v
                    .pointer(ptr)
                    .and_then(Value::as_str)
                    .and_then(|s| safe_token("model", s).ok())
                {
                    models.observe(Some(m));
                }
            }
        }
        match v.get("type").and_then(Value::as_str) {
            Some("thread.started") => {
                thread = v
                    .get("thread_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            Some("item.completed") => {
                let item = v.get("item").cloned().unwrap_or(Value::Null);
                if item.get("type").and_then(Value::as_str) == Some("agent_message") {
                    if let Some(t) = item.get("text").and_then(Value::as_str) {
                        let phase = item.get("phase").and_then(Value::as_str).map(str::to_owned);
                        messages.push((t.to_owned(), phase));
                    }
                }
            }
            Some("turn.completed") => {
                completed = true;
                let u = v.get("usage").cloned().unwrap_or(Value::Null);
                // Inclusive counts, like the OpenAI API: normalize to disjoint buckets.
                usage = TokenUsage::from_inclusive(
                    u64_at(&u, "input_tokens"),
                    u64_at(&u, "cached_input_tokens"),
                    u64_at(&u, "output_tokens"),
                    u64_at(&u, "reasoning_output_tokens"),
                    0,
                );
                reported = crate::driver::UsageReported::from_keys(
                    &u,
                    "input_tokens",
                    "output_tokens",
                    Some("cached_input_tokens"),
                    None,
                );
            }
            Some("turn.failed") => {
                let msg = v
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("turn failed");
                return Err(classify_text(msg));
            }
            Some("error") => {
                let msg = v.get("message").and_then(Value::as_str).unwrap_or("error");
                return Err(classify_text(msg));
            }
            _ => {}
        }
    }
    if !completed {
        return Err(
            ProviderError::new(ErrorKind::Unknown, "codex ended without turn.completed")
                .uncertain(),
        );
    }
    let output = assemble_codex_messages(
        messages
            .iter()
            .map(|(text, phase)| (text.as_str(), phase.as_deref())),
    );
    let (model, aux_models) = models.finish();
    Ok(TurnOutcome {
        output,
        native_thread_id: thread,
        usage,
        reported_cost_micros: None,
        reported_cost_is_incremental: false,
        headers: Vec::new(),
        usage_id: None,
        model,
        launched_model: None,
        aux_models,
        model_usage: Vec::new(),
        usage_reported: Some(reported),
        usage_from_session_log: false,
        session_report: None,
        single_request: false,
        tool_activity: false,
    })
}

/// Adapter over one official harness.
#[derive(Debug, Clone)]
pub struct HarnessDriver {
    spec: HarnessSpec,
}

impl HarnessDriver {
    pub fn new(spec: HarnessSpec) -> Self {
        HarnessDriver { spec }
    }

    /// Explicit `config.binary` (absolute path) wins over the spec default.
    pub(crate) fn program(&self, instance: &ProviderInstance) -> Option<String> {
        instance
            .config
            .get("binary")
            .and_then(Value::as_str)
            .filter(|p| PathBuf::from(p).is_absolute())
            .map(str::to_owned)
            .or_else(|| self.spec.binary.clone())
    }

    /// Harness argv for one turn. Untrusted text never reaches the option parser: option values
    /// are bound with `--opt=value`, the user prompt follows the `--` end-of-options marker, and
    /// identifiers (model, native thread) must be plain tokens that cannot start with `-`.
    fn turn_args(&self, req: &TurnRequest) -> Result<Vec<String>, ProviderError> {
        let model = safe_token("model", &req.model)?;
        // Handoff context rides in the user turn as quoted untrusted data, never as a system prompt.
        let prompt = req
            .handoff
            .as_ref()
            .map_or_else(|| req.input.clone(), |h| h.framed_prompt(&req.input));
        Ok(match self.spec.parser {
            TurnParser::ClaudeJson => {
                let mut a: Vec<String> = vec![
                    "-p".into(),
                    "--output-format=json".into(),
                    format!("--model={model}"),
                ];
                if let Some(t) = &req.native_thread_id {
                    a.push(format!("--resume={}", safe_token("native thread id", t)?));
                }
                a.extend(["--".into(), prompt]);
                a
            }
            TurnParser::CodexJsonl => {
                vec![
                    "exec".into(),
                    "--json".into(),
                    "--skip-git-repo-check".into(),
                    format!("--model={model}"),
                    "--".into(),
                    prompt,
                ]
            }
            TurnParser::None => Vec::new(),
        })
    }
}

/// Accepts an identifier only if it is a plain token (`[A-Za-z0-9][A-Za-z0-9._:/@-]*`, ≤256).
pub(crate) fn optional_model(value: &str) -> Result<Option<&str>, ProviderError> {
    (!value.is_empty())
        .then(|| safe_token("model", value))
        .transpose()
}

pub(crate) fn safe_token<'a>(what: &str, v: &'a str) -> Result<&'a str, ProviderError> {
    let mut chars = v.chars();
    let ok = v.len() <= 256
        && chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || "._:/@-".contains(c));
    if ok {
        Ok(v)
    } else {
        Err(ProviderError::unsupported(format!(
            "{what} is not a valid harness identifier"
        )))
    }
}

impl ProviderDriver for HarnessDriver {
    fn capabilities(&self, ctx: &DriverContext) -> Capabilities {
        let mut c = Capabilities::none(self.spec.protocol);
        match self.spec.parser {
            TurnParser::ClaudeJson => {
                c.structured_turns = true;
                c.native_resume = true;
                c.handoff_injection = true;
                c.cancellation = true;
            }
            TurnParser::CodexJsonl => {
                c.structured_turns = true;
                c.handoff_injection = true;
                c.cancellation = true;
                c.notes.push(
                    "native resume lands with the app-server adapter; portable context is used"
                        .into(),
                );
            }
            TurnParser::None => c.notes.push(format!(
                "structured turns for `{}` are gated behind its {:?} adapter",
                ctx.instance.driver, self.spec.protocol
            )),
        }
        if ctx.instance.driver.family() == DriverFamily::AcpRegistry
            && self.program(&ctx.instance).is_none()
        {
            c.notes.push(
                "ACP registry instances require a validated `config.binary` entrypoint".into(),
            );
        }
        c
    }

    fn health(&self, ctx: &DriverContext) -> HealthReport {
        let Some(program) = self.program(&ctx.instance) else {
            return HealthReport {
                status: HealthStatus::Unknown,
                version: None,
                detail: match self.spec.protocol {
                    Protocol::Http => {
                        "no implicit network probe; endpoint health is checked by explicit setup"
                            .into()
                    }
                    _ => "no harness entrypoint configured".into(),
                },
            };
        };
        match run_bounded(
            &program,
            &["--version".to_owned()],
            ctx,
            self.spec.health_timeout,
        ) {
            Ok(c) if c.success => HealthReport {
                status: HealthStatus::Healthy,
                version: c
                    .stdout
                    .lines()
                    .next()
                    .map(|l| tamma_core::redact::sanitize(l.trim(), 128)),
                detail: "version probe ok".into(),
            },
            Ok(c) => HealthReport {
                status: HealthStatus::Degraded,
                version: None,
                detail: if c.timed_out {
                    "version probe timed out".into()
                } else {
                    format!("version probe exited with {:?}", c.code)
                },
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HealthReport {
                status: HealthStatus::Unavailable,
                version: None,
                detail: format!("`{program}` is not installed on the isolated PATH"),
            },
            Err(e) => HealthReport {
                status: HealthStatus::Unavailable,
                version: None,
                detail: format!("could not start harness: {}", e.kind()),
            },
        }
    }

    fn run_turn(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
    ) -> Result<TurnOutcome, ProviderError> {
        // The legacy single-shot path passes no tool or turn restrictions to the harness.
        req.reject_restricted("the legacy single-shot harness driver")?;
        if self.spec.parser == TurnParser::None {
            return Err(ProviderError::unsupported(format!(
                "structured turns for `{}` are not available in this build",
                ctx.instance.driver
            )));
        }
        let program = self
            .program(&ctx.instance)
            .ok_or_else(|| ProviderError::unsupported("no harness entrypoint configured"))?;
        let args = self.turn_args(req)?;
        let captured = run_bounded(&program, &args, ctx, self.spec.turn_timeout).map_err(|e| {
            if let Some(refused) = crate::detect::refused_launch(&e) {
                refused
            } else if e.kind() == std::io::ErrorKind::NotFound {
                ProviderError::new(
                    ErrorKind::Unavailable,
                    format!("`{program}` is not installed"),
                )
            } else {
                ProviderError::new(
                    ErrorKind::Unavailable,
                    format!("could not start harness: {}", e.kind()),
                )
            }
        })?;
        if captured.timed_out {
            return Err(ProviderError::new(ErrorKind::Unavailable, "turn timed out").uncertain());
        }
        let launched = optional_model(&req.model)?;
        let parsed = match self.spec.parser {
            TurnParser::ClaudeJson => parse_claude_result_with_launched(&captured.stdout, launched),
            TurnParser::CodexJsonl => parse_codex_events(&captured.stdout).map(|mut o| {
                if o.launched_model.is_none() {
                    o.launched_model = launched.map(str::to_owned);
                }
                o
            }),
            TurnParser::None => unreachable!("checked above"),
        };
        match parsed {
            Err(e)
                if !captured.success
                    && e.kind == ErrorKind::Unknown
                    && !captured.stderr.is_empty() =>
            {
                let mut c = classify_stderr(&captured.stderr);
                c.outcome_uncertain = c.kind == ErrorKind::Unknown;
                Err(c)
            }
            other => other,
        }
    }
}

/// Default factory: official harness adapters for every known driver.
#[derive(Debug, Default)]
pub struct OfficialDriverFactory;

impl DriverFactory for OfficialDriverFactory {
    fn driver(&self, instance: &ProviderInstance) -> Arc<dyn ProviderDriver> {
        match instance.driver {
            DriverKind::ClaudeAgent => Arc::new(super::claude::ClaudeDriver::new()),
            DriverKind::Codex => Arc::new(super::codex::CodexDriver::new()),
            ref kind @ (DriverKind::Antigravity | DriverKind::AcpRegistry(_)) => {
                Arc::new(super::acp::AcpDriver::new(kind.clone()))
            }
            DriverKind::AnthropicApi => Arc::new(super::http_api::HttpApiDriver::new(
                super::http_api::HttpApi::Anthropic,
            )),
            DriverKind::OpenAiApi => Arc::new(super::http_api::HttpApiDriver::new(
                super::http_api::HttpApi::OpenAi,
            )),
            DriverKind::OpenRouter => Arc::new(super::http_api::HttpApiDriver::new(
                super::http_api::HttpApi::OpenRouter,
            )),
            DriverKind::Ollama => Arc::new(super::http_api::HttpApiDriver::new(
                super::http_api::HttpApi::Ollama,
            )),
            DriverKind::LmStudio => Arc::new(super::http_api::HttpApiDriver::new(
                super::http_api::HttpApi::LmStudio,
            )),
            DriverKind::OpenCode => Arc::new(super::extra_harnesses::ExtraHarnessDriver::new(
                super::extra_harnesses::ExtraHarness::OpenCode,
            )),
            DriverKind::Pi => Arc::new(super::extra_harnesses::ExtraHarnessDriver::new(
                super::extra_harnesses::ExtraHarness::Pi,
            )),
            DriverKind::Cursor => Arc::new(super::extra_harnesses::ExtraHarnessDriver::new(
                super::extra_harnesses::ExtraHarness::Cursor,
            )),
            DriverKind::Gemini => Arc::new(super::extra_harnesses::ExtraHarnessDriver::new(
                super::extra_harnesses::ExtraHarness::Gemini,
            )),
            ref other => Arc::new(HarnessDriver::new(HarnessSpec::for_driver(other))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_result_parsing_and_classification() {
        let ok = r#"{"type":"result","subtype":"success","is_error":false,"result":"hi","session_id":"s-1","total_cost_usd":0.0123,"usage":{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":2}}"#;
        let o = parse_claude_result(ok).unwrap();
        assert_eq!(o.output, "hi");
        assert_eq!(o.native_thread_id.as_deref(), Some("s-1"));
        assert_eq!(o.reported_cost_micros, Some(12_300));
        assert_eq!(o.usage.cached_input_tokens, 2);
        let err =
            r#"{"type":"result","is_error":true,"result":"Claude AI weekly usage limit reached"}"#;
        let e = parse_claude_result(err).unwrap_err();
        assert_eq!(e.kind, ErrorKind::QuotaExhausted);
        assert_eq!(e.window_id.as_deref(), Some("weekly"));
        assert!(
            parse_claude_result("garbage")
                .unwrap_err()
                .outcome_uncertain
        );
    }

    #[test]
    fn claude_result_prefers_authoritative_model_over_higher_token_helper_and_records_aux_models() {
        // Result names Opus, while a Sonnet helper consumed far more tokens in `modelUsage`.
        let v = serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": "plan ready",
            "model": "claude-opus-4-6[1m]",
            "usage": {"input_tokens": 200, "output_tokens": 100},
            "modelUsage": {
                "claude-opus-4-6[1m]": {"inputTokens": 200, "outputTokens": 100},
                "claude-sonnet-4-6": {"inputTokens": 40_000, "outputTokens": 8_000},
                "claude-haiku-4-5": {"inputTokens": 1_500, "outputTokens": 400}
            }
        });
        let out = claude_result_from_value(&v).unwrap();
        assert_eq!(out.model.as_deref(), Some("claude-opus-4-6"));
        assert_eq!(
            out.aux_models,
            vec![
                "claude-haiku-4-5".to_owned(),
                "claude-sonnet-4-6".to_owned()
            ]
        );

        // Without top-level `result.model`, the streamed primary assistant model wins over
        // higher-token helpers in `modelUsage`.
        let no_top_model = serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": "plan ready",
            "usage": {"input_tokens": 200, "output_tokens": 100},
            "modelUsage": {
                "claude-opus-4-6": {"inputTokens": 200, "outputTokens": 100},
                "claude-sonnet-4-6": {"inputTokens": 50_000, "outputTokens": 12_000}
            }
        });
        let out = claude_result_after_with_models(
            &no_top_model,
            false,
            Some("claude-opus-4-6"),
            Some("claude-opus-4-6"),
        )
        .unwrap();
        assert_eq!(out.model.as_deref(), Some("claude-opus-4-6"));
        assert_eq!(out.aux_models, vec!["claude-sonnet-4-6".to_owned()]);

        // Without top-level `model` or streamed assistant model, an unambiguous launched alias
        // (`opus`) matches its sole `modelUsage` entry instead of letting Sonnet win by token count,
        // while keeping `launched_model` separate from the provider-reported `model`.
        let out =
            claude_result_after_with_models(&no_top_model, false, None, Some("opus")).unwrap();
        assert_eq!(out.model.as_deref(), Some("claude-opus-4-6"));
        assert_eq!(out.launched_model.as_deref(), Some("opus"));
        assert_eq!(out.aux_models, vec!["claude-sonnet-4-6".to_owned()]);
    }

    #[test]
    fn claude_result_never_guesses_by_token_count_or_ambiguous_alias_and_separates_launched_model()
    {
        // Opus 10 output tokens + Sonnet 20,000 output tokens, with no reported or launched
        // primary: never pick Sonnet by token count; leave primary `None` and keep both in aux.
        let mixed = serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": "ok",
            "usage": {"input_tokens": 500, "output_tokens": 20_010},
            "modelUsage": {
                "claude-opus-4-6": {"inputTokens": 50, "outputTokens": 10},
                "claude-sonnet-4-6": {"inputTokens": 450, "outputTokens": 20_000}
            }
        });
        let out = claude_result_from_value(&mixed).unwrap();
        assert_eq!(out.model, None);
        assert_eq!(out.launched_model, None);
        assert_eq!(
            out.aux_models,
            vec!["claude-opus-4-6".to_owned(), "claude-sonnet-4-6".to_owned()]
        );

        // Ambiguous `opus` alias matching two Opus generations: never pick the first matching
        // generation; keep `launched_model` separate from provider-reported `model` (`None`).
        let two_opus = serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": "ok",
            "usage": {"input_tokens": 100, "output_tokens": 50},
            "modelUsage": {
                "claude-opus-4-1": {"inputTokens": 40, "outputTokens": 20},
                "claude-opus-4-6": {"inputTokens": 60, "outputTokens": 30}
            }
        });
        let out = claude_result_after_with_models(&two_opus, false, None, Some("opus")).unwrap();
        assert_eq!(out.model, None);
        assert_eq!(out.launched_model.as_deref(), Some("opus"));
        assert_eq!(
            out.aux_models,
            vec!["claude-opus-4-1".to_owned(), "claude-opus-4-6".to_owned()]
        );

        // Launched model with no provider-reported model or modelUsage: never promote
        // `launched_model` into provider-reported `model`.
        let bare = serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": "ok",
            "usage": {"input_tokens": 10, "output_tokens": 5}
        });
        let out = claude_result_after_with_models(&bare, false, None, Some("opus")).unwrap();
        assert_eq!(out.model, None);
        assert_eq!(out.launched_model.as_deref(), Some("opus"));
        assert!(out.aux_models.is_empty());
    }

    #[test]
    fn codex_jsonl_keeps_primary_model_collects_aux_models_and_handles_missing_model() {
        let mixed = [
            r#"{"type":"thread.started","thread_id":"th-1","model":"gpt-5.4"}"#,
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"ok","model":"gpt-5-mini"}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":4}}"#,
        ]
        .join("\n");
        let out = parse_codex_events(&mixed).unwrap();
        assert_eq!(out.model.as_deref(), Some("gpt-5.4"));
        assert_eq!(out.aux_models, vec!["gpt-5-mini".to_owned()]);

        let missing = [
            r#"{"type":"thread.started","thread_id":"th-2"}"#,
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"ok"}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":4}}"#,
        ]
        .join("\n");
        let out = parse_codex_events(&missing).unwrap();
        assert_eq!(out.model, None);
        assert!(out.aux_models.is_empty());
    }

    #[test]
    fn claude_result_ignores_an_empty_session_id() {
        let result = claude_result_after(
            &serde_json::json!({"session_id": "", "total_cost_usd": 0.8, "result": "done"}),
            false,
        )
        .unwrap();
        assert_eq!(result.native_thread_id, None);
        assert_eq!(result.reported_cost_micros, Some(800_000));
    }

    /// An error about the model is the model's, even when it carries a limit word; only a
    /// plan-limit message ("hit your limit", "usage limit reached") wins over it.
    #[test]
    fn a_model_error_with_a_limit_word_is_the_model_unless_the_plan_ran_out() {
        for text in [
            "API Error: 404 model not found: claude-opus-4-1 (retry in 5s)",
            "There's an issue with the selected model (claude-x). It may not exist or you may not have access to it. Your credit is not affected.",
        ] {
            assert_eq!(classify_text(text).kind, ErrorKind::ModelUnavailable, "{text}");
        }
        for text in [
            "Usage limit reached. Claude Opus is not available with the Claude Pro plan.",
            "You've hit your limit. Claude Opus is not available with the Claude Pro plan.",
        ] {
            assert_eq!(
                classify_text(text).kind,
                ErrorKind::QuotaExhausted,
                "{text}"
            );
        }
    }

    #[test]
    fn a_colon_after_the_word_still_names_a_limit() {
        for text in [
            "Not enough credit: top up to continue",
            "credit: insufficient",
            "Billing: payment required",
            "Out of credit: add funds",
            "Monthly: exceeded",
            "error:billing problem",
        ] {
            assert_eq!(
                classify_text(text).kind,
                ErrorKind::QuotaExhausted,
                "{text}"
            );
        }
    }

    #[test]
    fn a_json_message_opening_with_the_word_names_a_limit() {
        let text = r#"{"error":{"message":"Monthly usage exceeded"}}"#;
        assert_eq!(classify_text(text).kind, ErrorKind::QuotaExhausted);
    }

    #[test]
    fn a_wait_beyond_f64_is_not_a_short_one() {
        let text = format!(
            "Rate limit reached. Please try again in {} seconds.",
            "9".repeat(400)
        );
        assert_eq!(classify_text(&text).kind, ErrorKind::QuotaExhausted);
    }

    #[test]
    fn a_wait_of_an_hour_is_used_up_and_a_minute_less_is_not() {
        let retry = |wait: &str| format!("Rate limit reached. Please try again in {wait}.");
        for wait in ["3599s", "59m59s", "59 minutes"] {
            assert_eq!(
                classify_text(&retry(wait)).kind,
                ErrorKind::RateLimited,
                "{wait}"
            );
        }
        for wait in ["3600s", "60 minutes", "1h", "1h0m0s"] {
            assert_eq!(
                classify_text(&retry(wait)).kind,
                ErrorKind::QuotaExhausted,
                "{wait}"
            );
        }
        let delay = |wait: &str| format!(r#"{{"retryDelay":"{wait}"}}"#);
        assert_eq!(classify_text(&delay("3599s")).kind, ErrorKind::RateLimited);
        assert_eq!(
            classify_text(&delay("3600s")).kind,
            ErrorKind::QuotaExhausted
        );
    }

    #[test]
    fn claude_limit_notices_are_out_of_quota() {
        crate::limits::set_local_zone_name(Some("America/New_York"));
        // Yearless reset dates resolve relative to wall-clock time; keep the fixture in the future.
        let future = time::OffsetDateTime::now_utc() + time::Duration::days(3);
        let month = &future.month().to_string()[..3];
        let weekly_notice = format!(
            "You\u{2019}ve hit your weekly limit \u{b7} resets {month} {}, 4:59am",
            future.day()
        );
        for text in [
            "You've hit your limit \u{b7} resets 5am (America/New_York)",
            weekly_notice.as_str(),
            "You're out of extra usage \u{b7} resets 3pm",
            "Claude AI usage limit reached|1890000000",
            "5-hour limit reached \u{2219} resets 3pm",
        ] {
            assert_eq!(
                classify_text(text).kind,
                ErrorKind::QuotaExhausted,
                "{text}"
            );
            let v = serde_json::json!({"type": "result", "is_error": false, "result": text});
            let e = claude_result_from_value(&v).unwrap_err();
            assert_eq!(e.kind, ErrorKind::QuotaExhausted, "{text}");
            assert!(e.resets_at_ms.is_some(), "{text}");
            assert_eq!(e.message, "Claude reported a usage limit", "{text}");
        }
        assert_eq!(
            classify_text("You've hit your weekly limit")
                .window_id
                .as_deref(),
            Some("weekly")
        );
        // An ordinary reply that mentions limits is still a reply.
        let v = serde_json::json!({"type": "result", "is_error": false,
            "result": "Here is how the usage limit works: you've hit your limit when…"});
        assert!(claude_result_from_value(&v).is_ok());
        assert_eq!(
            classify_text("You've hit your rate limit").kind,
            ErrorKind::RateLimited
        );
        // OpenAI's wording: a rate limit, so the account is not marked out of usage, wherever
        // it sits in the text (Codex passes stderr lines through).
        for rate_limited in [
            "Rate limit reached for gpt-x in organization org-1 on tokens per min",
            "ERROR: Rate limit reached for gpt-x in organization org-1 on tokens per min",
            "2026-12-06T05:00:00Z ERROR codex_core: Rate limit reached for gpt-x on requests per min",
            "429 Rate limit reached for gpt-x in organization org-1",
            r#"{"error":{"message":"Rate limit reached for gpt-x in organization org-1 on tokens per min","type":"tokens","code":"rate_limit_exceeded"}}"#,
        ] {
            assert_eq!(
                classify_text(rate_limited).kind,
                ErrorKind::RateLimited,
                "{rate_limited}"
            );
        }
        for (text, kind) in LIMIT_CASES {
            assert_eq!(classify_text(text).kind, *kind, "{text}");
        }
        for text in NOT_LIMITS {
            let kind = classify_text(text).kind;
            assert!(
                !matches!(kind, ErrorKind::QuotaExhausted | ErrorKind::RateLimited),
                "{text}: {kind:?}"
            );
        }
        // A per-day window carries its retry in minutes as the reset.
        let now = crate::clock::Clock::now_ms(&crate::clock::SystemClock);
        let daily = classify_text(LIMIT_CASES[LIMIT_CASES.len() - 2].0);
        let reset = daily.resets_at_ms.expect("a reset time") - now;
        assert!((430_000..=434_000).contains(&reset), "{reset}");
        // The words still count in prose.
        for used_up in [
            "Your monthly limit is used up.",
            "Check your billing details.",
            "Not enough credit, top up to continue",
        ] {
            assert_eq!(
                classify_text(used_up).kind,
                ErrorKind::QuotaExhausted,
                "{used_up}"
            );
        }
        // Each plan term alone turns "Rate limit reached for …" into a used-up plan.
        for term in [
            "usage limit",
            "daily limit",
            "weekly limit",
            "monthly",
            "session limit",
            "hour limit",
            "credit",
            "quota",
            "out of usage",
            "out of extra usage",
        ] {
            let text = format!("Rate limit reached for gpt-x in organization org-1: {term}");
            assert_eq!(
                classify_text(&text).kind,
                ErrorKind::QuotaExhausted,
                "{text}"
            );
        }
        // "quota" counts only as a word.
        for rate_limited in [
            "Rate limit reached for gpt-x; see https://platform.example/quotaincrease",
            "Rate limit reached for gpt-x while drafting the quotation",
        ] {
            assert_eq!(
                classify_text(rate_limited).kind,
                ErrorKind::RateLimited,
                "{rate_limited}"
            );
        }
        for used_up in [
            "You exceeded your current quota",
            "insufficient_quota",
            "All quotas used",
        ] {
            assert_eq!(
                classify_text(used_up).kind,
                ErrorKind::QuotaExhausted,
                "{used_up}"
            );
        }
        assert_ne!(
            classify_text("The quotation service failed").kind,
            ErrorKind::QuotaExhausted
        );
        for used_up in [
            "Rate limit reached for gpt-x: weekly limit reached",
            "ERROR: Rate limit reached for org-1: monthly credit limit reached",
            "5-hour limit reached ∙ resets 3pm",
            "Daily limit reached. Rate limit resets at midnight",
            "Weekly limit reached (rate limit)",
            "Session limit reached - rate limited until 4pm",
            "Rate limit reached: monthly credit limit reached",
        ] {
            assert_eq!(
                classify_text(used_up).kind,
                ErrorKind::QuotaExhausted,
                "{used_up}"
            );
        }
    }

    #[test]
    fn replies_that_mention_a_limit_stay_replies() {
        let replies = [
            "You've hit your context limit because the prompt includes the lockfile. Trim it and retry.",
            "You've hit your weekly limit \u{2014} that's the notice Claude Code prints when the plan runs out.",
            "You've hit your rate limit on the GitHub API; add a token.",
            "You've hit your context limit",
            "> You've hit your weekly limit \u{b7} resets 5am",
            "You've hit your limit \u{b7} resets 5am\nThen I checked the logs.",
        ];
        for text in replies {
            assert!(!is_claude_limit_notice(text), "{text}");
            // Neither as a bare reply nor with output tokens is it a limit.
            for v in [
                serde_json::json!({"type": "result", "is_error": false, "result": text}),
                serde_json::json!({"type": "result", "is_error": false, "result": text,
                    "usage": {"output_tokens": 40}}),
            ] {
                assert_eq!(claude_result_from_value(&v).unwrap().output, text);
            }
        }
        assert_eq!(classify_text(replies[0]).kind, ErrorKind::ContextOverflow);
        // The exact notice the model wrote itself (it has output tokens) is a reply too.
        let v = serde_json::json!({"type": "result", "is_error": false,
            "result": "You've hit your weekly limit", "usage": {"output_tokens": 7}});
        assert!(claude_result_from_value(&v).is_ok());
        // A rejected rate_limit_event decides instead of the text.
        let v = serde_json::json!({"type": "result", "is_error": false,
            "result": "You've hit your weekly limit"});
        assert!(claude_result_after(&v, true).is_ok());
        assert!(claude_result_after(&v, false).is_err());
    }

    #[test]
    fn a_full_disk_is_the_typed_disk_full_kind_whatever_else_the_text_says() {
        for text in [
            "error: failed to write target/debug/deps/x.rlib: No space left on device (os error 28)",
            "npm ERR! code ENOSPC",
            "Error: ENOSPC: no space left on device, write",
            // Words of other kinds in the same text don't hide it: the disk is full.
            "rate limit: no space left on device",
            "There is not enough space on the disk. (os error 112)",
        ] {
            assert_eq!(classify_text(text).kind, ErrorKind::DiskFull, "{text}");
        }
        assert_ne!(
            classify_text("429 too many requests").kind,
            ErrorKind::DiskFull
        );
        assert_eq!(
            serde_json::to_value(ErrorKind::DiskFull).unwrap(),
            serde_json::json!("disk_full")
        );
    }

    #[test]
    fn codex_jsonl_parsing() {
        let ok = concat!(
            r#"{"type":"thread.started","thread_id":"t-9"}"#,
            "\n",
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"done"}}"#,
            "\n",
            r#"{"type":"turn.completed","usage":{"input_tokens":7,"cached_input_tokens":1,"output_tokens":3}}"#,
            "\n",
        );
        let o = parse_codex_events(ok).unwrap();
        assert_eq!(
            (o.output.as_str(), o.native_thread_id.as_deref()),
            ("done", Some("t-9"))
        );
        assert_eq!(o.usage.input_tokens, 6, "7 inclusive of 1 cached read");
        assert_eq!(o.usage.cached_input_tokens, 1);
        let failed = r#"{"type":"turn.failed","error":{"message":"You've hit your usage limit"}}"#;
        assert_eq!(
            parse_codex_events(failed).unwrap_err().kind,
            ErrorKind::QuotaExhausted
        );
        assert_eq!(
            classify_text("HTTP 429 rate limit").kind,
            ErrorKind::RateLimited
        );
        assert_eq!(
            classify_text("please run login").kind,
            ErrorKind::AuthExpired
        );
        assert_eq!(
            classify_text("prompt is too long").kind,
            ErrorKind::ContextOverflow
        );
    }

    #[test]
    fn r9_codex_error_with_a_pretty_printed_body_and_its_url_suffix_is_a_model_error() {
        let text =
            "unexpected status 404 Not Found: {\n  \"error\": {\n    \"message\": \"The model \
                    `gpt-9` does not exist or you do not have access to it.\",\n    \"type\": \
                    \"invalid_request_error\",\n    \"param\": \"model\",\n    \"code\": \
                    \"model_not_found\"\n  }\n}, url: https://api.openai.com/v1/responses, request \
                    id: req_1";
        assert_eq!(classify_text(text).kind, ErrorKind::ModelUnavailable);
    }

    #[test]
    fn r9_a_model_error_after_a_warning_line_is_still_the_error() {
        for text in [
            "(node:48211) [DEP0040] DeprecationWarning: The punycode module is deprecated.\n\
             Error: models/gemini-9 is not found for API version v1beta",
            "(node:48211) [DEP0040] DeprecationWarning: The punycode module is deprecated.\n\
             (Use `node --trace-deprecation ...` to show where the warning was created)\n\
             Error: unknown model 'gpt-9'",
            "Warning: no stdin data received in 3s, proceeding without it.\nAPI Error: 404 model \
             not found: claude-opus-4-1",
        ] {
            assert_eq!(
                classify_text(text).kind,
                ErrorKind::ModelUnavailable,
                "{text:?}"
            );
        }
        // Only warnings are passed over: a log or test line is not.
        for text in [
            "running 1 test\nError: unknown model 'gpt-9'",
            "Warning: x\nrunning 1 test\nError: unknown model 'gpt-9'",
        ] {
            assert_eq!(classify_text(text).kind, ErrorKind::Unknown, "{text:?}");
        }
    }

    #[test]
    fn a_model_the_account_cannot_use_is_its_own_kind() {
        let unavailable = [
            // Claude Code's result text for a model the account may not use.
            "There's an issue with the selected model (claude-x). It may not exist or you may \
             not have access to it. Run /model to pick a different model.",
            // Claude Code's plan and deployment messages, as its bundle spells them.
            "Claude Opus is not available with the Claude Pro plan. If you have updated your \
             subscription plan recently, run /logout and /login for the plan to take effect.",
            "The model claude-x is not available on your Bedrock deployment. Try switching to \
             claude-y, or ask your admin to enable this model.",
            "API model not found: claude-x",
            r#"API Error: 404 {"type":"error","error":{"type":"not_found_error","message":"model: claude-x"}}"#,
            "The model `gpt-x` does not exist or you do not have access to it.",
            "Error: model not found: qwen3-coder",
            "error: unknown model 'gpt-9'",
            // Quoted, the id counts in a longer text too, on its first line.
            "request failed: unknown model `gpt-9` (see the log)\nretrying",
            // Claude Code's own message, whatever the model's name.
            "API model not found: sonnet",
            // The error code in OpenAI's and Codex's JSON.
            r#"{"error":{"code":"model_not_found"}}"#,
            r#"{"error":{"type":"invalid_model","message":"x"}}"#,
            // A JSON body over several lines, by its error's code or type.
            "{\n  \"error\": {\n    \"code\": \"model_not_found\"\n  }\n}",
            "{\n  \"error\": {\n    \"type\": \"invalid_model\"\n  }\n}",
            // Codex, OpenAI without the access clause, Gemini.
            "The 'gpt-5-codex' model is not supported when using Codex with a ChatGPT account.",
            "The model `gpt-8` does not exist",
            "models/gemini-9 is not found for API version v1beta",
            // After error labels and an HTTP status.
            "API Error: 404 model not found: claude-opus-4-1",
            "ERROR: unexpected status 404 Not Found: model not found: gpt-5.1-codex",
            // OpenCode's error, by its name.
            r#"{"name":"ProviderModelNotFoundError","data":{}}"#,
            "ProviderModelNotFoundError: unknown model",
            "Upstream request failed: Model is unavailable.",
            // Short messages that are the whole text.
            "Model is unavailable",
            "model not found",
            "Model not available on your plan.",
            // The phrase, then a word shaped like a model id.
            "unknown model gpt-4o",
            "invalid model anthropic/claude-9",
            // Anthropic's error, written with spaces.
            r#"{"type": "error", "error": {"type": "not_found_error", "message": "model: claude-x"}}"#,
            // A JSON body after error labels, by its error's message; cut short, by its code.
            r#"{"error":{"code":404,"message":"models/gemini-9 is not found for API version v1beta","status":"NOT_FOUND"}}"#,
            "{\n  \"error\": {\n    \"message\": \"The model `gpt-8` does not exist\"\n  }\n}",
            r#"Error: {"error":{"message":"unknown model 'gpt-9'"}}"#,
            r#"unexpected status 404 Not Found: {"error":{"message":"The model x is gone","code":"model_not_found","#,
            // Bodies cut short, by Anthropic's error or OpenCode's name; one whose code is
            // something else, by its type.
            r#"API Error: 404 {"type":"error","error":{"type":"not_found_error","message":"model: claude-x""#,
            r#"{"name":"ProviderModelNotFoundError","data":{"#,
            // Cut short before its code, by the sentence in its message.
            r#"unexpected status 404 Not Found: {"error":{"message":"The model `gpt-8` does not exist or you do"#,
            "{\n  \"error\": {\n    \"code\": \"bad_request\",\n    \"type\": \"invalid_model\"\n  }\n}",
            // Bodies over several lines, by their name, Anthropic's error, or a message.
            "{\n  \"name\": \"ProviderModelNotFoundError\",\n  \"data\": {}\n}",
            "{\n  \"error\": {\n    \"type\": \"not_found_error\",\n    \"message\": \"model: claude-x\"\n  }\n}",
            "{\n  \"error\": {\n    \"message\": \"unknown model 'gpt-9'\"\n  }\n}",
        ];
        // A tool's own output that mentions a model is not the account refusing one.
        let unknown = [
            "error: unknown model flag --foo",
            "error: model not found in registry.json",
            "warning: model unavailable, using the default",
            "unknown model flag",
            "the model is unavailable in this sandbox until the tool restarts",
            r#"{"type":"not_found_error","message":"file: model.bin"}"#,
            "running 3 tests\nModel is unavailable\ntest result: FAILED",
            "invalid model: expected struct Foo",
            "unknown model 3",
            // A path, a file or a word with a `-` or `/` but no digit is not a model id.
            "model not found: models/foo.bin",
            "invalid model e-commerce/products.rs",
            "unknown model: user-profile",
            "invalid model src/lib.rs:3:1",
            "invalid model src/v2.rs.",
            // The phrase ends its line: the next line's word is not its model.
            "invalid model\nstep-2 done",
            // A test named after the error code, or a log line that names it.
            "test api::model_not_found ... ok",
            r#"the client maps "model_not_found" is returned to a retry"#,
            "the test checks ProviderModelNotFoundError handling",
            "the test checks ProviderModelNotFoundError: handling",
            // An echoed fixture or source line holding the code, after the first line.
            "running 1 test\n{\"error\":{\"code\":\"model_not_found\"}}",
            "fn fixture() -> Value {\n    json!({\"code\": \"model_not_found\"})\n}",
            // A panic or an assertion that names a model.
            "thread 'x' panicked at src/a.rs:3: unknown model `gpt-9`",
            "assertion failed: invalid model 'node-18'",
            // The code on the first line, but not after error labels.
            r#"thread 'x' panicked at src/a.rs:3: {"error":{"code":"model_not_found"}}"#,
            r#"assertion failed: body == {"code":"model_not_found"}"#,
            r#"test client::maps {"code":"model_not_found"} ... FAILED"#,
            r#"src/a.rs:12:    "code": "model_not_found","#,
            // A vendor's sentence after the first line, in a test log or a log.
            "running 1 test\ntest x ... FAILED\nThe model `gpt-8` does not exist: want ModelUnavailable",
            "running 1 test\nmodels/gemini-9 is not found for API version v1beta",
            "running 1 test\nAPI model not found: x",
            "log\nthere's an issue with the selected model (x)",
            "log\nthe 'x' model is not supported when using codex",
            r#"running 1 test
{"name":"ProviderModelNotFoundError"}"#,
            r#"running 1 test
{"type":"not_found_error","message":"model: claude-x"}"#,
            // Bodies over several lines whose error is about something else.
            "{\n  \"error\": {\n    \"type\": \"not_found_error\",\n    \"message\": \"file: x\"\n  }\n}",
            "{\n  \"error\": {\n    \"message\": \"unknown model flag\"\n  }\n}",
            "{\n  \"name\": \"OtherError\"\n}",
            // A label alone on the first line: the next line is not the error itself.
            "Error:\nThe model `gpt-8` does not exist",
            // A log line is a log, whatever program wrote it: not the error itself.
            "2026-01-01T00:00:00Z ERROR codex: unknown model 'gpt-9'",
            // Not OpenAI's or Gemini's sentence: no quoted model, no `models/`.
            "The model registry does not exist yet",
            "the file is not found for API version 2",
            // A version, an arch, a word with a digit: no separator, or not two letters in a row.
            "invalid model v2",
            "unknown model x86_64",
            "unknown model e2e",
            "unknown model utf8",
            "unknown model s3",
            "unknown model sm80",
            "model not found: user2",
            "unknown model v3.1.4",
            // A bare id that doesn't open a short one-line text.
            "warning: unknown model gpt-4o in the cache",
            "running 2 tests\nunknown model gpt-4o",
            "unknown model gpt-4o\nrunning 2 tests",
            "unknown model gpt-4o-mini, said the third test of the suite, which then went on to \
             print far more than any error message would",
            // The Claude Code and OpenAI sentences, without what makes them about a model.
            "Thinking is not available with the Claude Haiku model",
            "This command is not available on your system",
            "The directory /x does not exist or you do not have access to it.",
        ];
        // Every row is checked; a failure lists each wrong one.
        let wrong: Vec<String> = unavailable
            .iter()
            .map(|t| (t, ErrorKind::ModelUnavailable))
            .chain(unknown.iter().map(|t| (t, ErrorKind::Unknown)))
            .filter(|(t, want)| classify_text(t).kind != *want)
            .map(|(t, want)| format!("{t:?}: want {want:?}"))
            .collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        // A missing file that happens to be named after a model is not one.
        assert_eq!(
            classify_text("error: src/model.rs does not exist").kind,
            ErrorKind::Unknown
        );
        // A plan's limit that also mentions the model is the limit.
        assert_eq!(
            classify_text("usage limit reached. The model is not available on your plan").kind,
            ErrorKind::QuotaExhausted
        );
    }

    #[test]
    fn legacy_single_shot_path_fails_closed_on_restricted_turns() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = crate::profiles::ProfileLayout::new(tmp.path().to_path_buf()).unwrap();
        let mut reg = crate::registry::Registry::default();
        let inst = reg
            .create(
                crate::registry::InstanceSpec {
                    instance_id: "legacy".into(),
                    driver: "claude".into(),
                    ..Default::default()
                },
                1,
            )
            .unwrap()
            .clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        let env = crate::launch_env::LaunchEnv::build(&inst, &profile, &[], None);
        let ctx = DriverContext {
            instance: inst,
            env,
            profile_root: profile.root,
            cwd: None,
            mcp_servers: Vec::new(),
            agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
            sandbox_write_roots: Vec::new(),
        };
        let h = HarnessDriver::new(HarnessSpec::for_driver(&DriverKind::ClaudeAgent));
        let caps = h.capabilities(&ctx);
        assert!(!caps.enforces_tool_allowlist && !caps.enforces_max_turns);
        let mut req = TurnRequest::new("wf", "a", "m", "x");
        req.allowed_tools = Some(vec!["read".into()]);
        assert_eq!(
            h.run_turn(&ctx, &req).unwrap_err().kind,
            ErrorKind::Unsupported
        );
    }

    #[test]
    fn untrusted_turn_text_never_reaches_the_option_parser() {
        let req = |model: &str, thread: Option<&str>| TurnRequest {
            workflow_id: "wf".into(),
            attempt_id: "a".into(),
            model: model.into(),
            input: "--dangerously-skip-permissions do it".into(),
            handoff: None,
            native_thread_id: thread.map(str::to_owned),
            max_output_tokens: None,
            mcp_servers: Vec::new(),
            fork_session: false,
            allowed_tools: None,
            max_turns: None,
            options: None,
            no_native_agents: false,
            own_mcp_only: false,
        };
        for driver in [DriverKind::ClaudeAgent, DriverKind::Codex] {
            let h = HarnessDriver::new(HarnessSpec::for_driver(&driver));
            let a = h.turn_args(&req("claude-opus-5-5", Some("s-1"))).unwrap();
            let dd = a.iter().position(|x| x == "--").unwrap();
            assert_eq!(
                dd,
                a.len() - 2,
                "prompt is the only positional after `--`: {a:?}"
            );
            assert_eq!(a[dd + 1], "--dangerously-skip-permissions do it");
            assert!(a.iter().any(|x| x == "--model=claude-opus-5-5"));
            assert!(h.turn_args(&req("--yolo", None)).is_err());
            assert!(h.turn_args(&req("m x", None)).is_err());
        }
        let claude = HarnessDriver::new(HarnessSpec::for_driver(&DriverKind::ClaudeAgent));
        assert!(claude.turn_args(&req("m", Some("--continue"))).is_err());
    }
}

#[cfg(test)]
mod r11_findings {
    use super::*;

    // F1: a colon then a JSON escape (`\n`, `\t`) after the word reads as a Windows drive.
    #[test]
    fn f1_word_colon_json_newline_is_prose() {
        for t in [
            r#"{"error":{"message":"Billing:\nadd a payment method"}}"#,
            r#"{"error":{"message":"Insufficient credit:\tadd funds"}}"#,
            r"Your credit:\\ran out",
        ] {
            assert_eq!(classify_text(t).kind, ErrorKind::QuotaExhausted, "{t}");
        }
    }

    // F2: a query value is data, like the key the PR already rejects (`?billing=true`).
    #[test]
    fn f2_word_as_a_query_value_is_not_a_limit() {
        for t in [
            "GET /items?kind=billing -> 404",
            "failed to load https://app.example/settings?tab=billing",
            "GET /items?section=credit&x=1 -> 404",
        ] {
            let k = classify_text(t).kind;
            assert!(
                !matches!(k, ErrorKind::QuotaExhausted | ErrorKind::RateLimited),
                "{t}: {k:?}"
            );
        }
    }

    // r13 (the open r12 finding): `/ ?min` has nothing before the slash, so a path or a file
    // name (`/min.js`, `/min/`, `/min'`) reads as a per-minute window: a RateLimited that the
    // hub retries and fails over on, from an error that has nothing to do with limits.
    #[test]
    fn r13_a_path_ending_in_min_is_not_a_per_minute_window() {
        let mut bad = Vec::new();
        for t in [
            "Error: Cannot find module '/app/node_modules/jquery/dist/min.js'",
            "error: failed to open /opt/min/config.json: permission denied",
            "ENOENT: no such file or directory, open '/var/lib/min'",
            "error: cannot read /usr/share/doc/minute/README",
        ] {
            let k = classify_text(t).kind;
            if matches!(k, ErrorKind::QuotaExhausted | ErrorKind::RateLimited) {
                bad.push(format!("{t}: {k:?}"));
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    // r13: "per sec" and "per min" count as a window with no number, rate word or limit word
    // anywhere in the text, so prose about a count per second or a minimum is a RateLimited.
    #[test]
    fn r13_per_sec_prose_with_no_limit_word_is_not_a_rate_limit() {
        let mut bad = Vec::new();
        for t in [
            "error: expected one value per sec, found two",
            "failed to parse 3 values per sec: unexpected token",
            "error: no entry in the table per min was found",
        ] {
            let k = classify_text(t).kind;
            if matches!(k, ErrorKind::QuotaExhausted | ErrorKind::RateLimited) {
                bad.push(format!("{t}: {k:?}"));
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }
}

#[cfg(test)]
mod r14_findings {
    use super::*;

    // r14: the r13 gate is a keyword (`tokens`, `requests`, `limit`, `rate`) anywhere in the
    // text, which is as common in prose as in limit messages. A throughput line (llama.cpp's
    // timings, printed on a local model's stderr) says "tokens per second" and is no limit.
    #[test]
    fn r14_a_tokens_per_second_speed_line_is_not_a_rate_limit() {
        let mut bad = Vec::new();
        for t in [
            "llama_print_timings: eval time = 1234 ms / 20 tokens (61.7 ms per token, 16.2 tokens per second)",
            "error: model server crashed after generating 12 tokens per second",
            "error: invalid limit: expected one value per sec",
        ] {
            let k = classify_text(t).kind;
            if matches!(k, ErrorKind::QuotaExhausted | ErrorKind::RateLimited) {
                bad.push(format!("{t}: {k:?}"));
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    // r14: `(?:^|[\s\d])/ ?min` rejects a letter before the slash, so the two commonest ways to
    // write a rate, `requests/min` and `tokens/min`, no longer count as a window, and a limit
    // message with no other limit word (Cohere's trial-key text: "limited to 20 API calls /
    // minute"; "Limit: 60 requests/min exceeded") falls through to Unknown. Before r13's
    // second commit they were RateLimited.
    #[test]
    fn r14_requests_slash_min_is_still_a_per_minute_window() {
        let mut bad = Vec::new();
        for t in [
            "Limit: 60 requests/min exceeded",
            "Exceeded 40000 tokens/min",
            "You are using a Trial key, which is limited to 20 API calls / minute.",
        ] {
            let k = classify_text(t).kind;
            if !matches!(k, ErrorKind::RateLimited) {
                bad.push(format!("{t}: {k:?}"));
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }
}

#[cfg(test)]
mod r15_findings {
    use super::*;

    fn limited(t: &str) -> bool {
        matches!(
            classify_text(t).kind,
            ErrorKind::QuotaExhausted | ErrorKind::RateLimited
        )
    }

    // r15: the gate is "a count word per minute/second" plus ONE of rate|limit*|exceeded|
    // quota|throttl* anywhere in the text. A speed line says "rate" ("eval rate", "a rate of")
    // as often as it says "tokens per second", so it still passes as a RateLimited, and the
    // account is put on cooldown for a progress line.
    #[test]
    fn r15_a_speed_line_that_says_rate_is_not_a_rate_limit() {
        let mut bad = Vec::new();
        for t in [
            "eval rate: 16.20 tokens per second",
            "Generated 512 tokens in 31.6s, a rate of 16.2 tokens per second",
            "Generation: 16.2 tokens per second (limit 4096 tokens)",
            "indexing 40000 tokens/min, rate steady",
            "Streaming at 32 tokens per second (exceeded estimate)",
        ] {
            if limited(t) {
                bad.push(format!("{t}: {:?}", classify_text(t).kind));
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    // r15: the window count words are plural only, so the same limit with a count of one (a
    // free tier's "1 request per second", "one call per minute") is Unknown, while "5 requests
    // per second" is a rate limit.
    #[test]
    fn r15_one_request_per_minute_is_a_window_like_five_requests() {
        let mut bad = Vec::new();
        for t in [
            "Limit exceeded: 1 request per minute",
            "Exceeded 1 request per second",
            "Throttled: only 1 call per second allowed",
            "Exceeded 1 request/min",
        ] {
            let k = classify_text(t).kind;
            if k != ErrorKind::RateLimited {
                bad.push(format!("{t}: {k:?}"));
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    // r15: the row the author rewrote from "Request rate above 5 per second" to "... 5 calls
    // per second" was RateLimited before r14 (a per-second phrase plus the word `rate`) and is
    // Unknown now: a limit stated as a bare count ("Limit: 3 per minute", OpenAI's "Limit: 3 /
    // min") has no count word. The rewrite moved the row to the case that passes.
    #[test]
    fn r15_the_original_request_rate_row_is_still_a_rate_limit() {
        let mut bad = Vec::new();
        for t in [
            "Request rate above 5 per second",
            "Limit: 3 per minute",
            "Limit: 3 / min",
        ] {
            let k = classify_text(t).kind;
            if k != ErrorKind::RateLimited {
                bad.push(format!("{t}: {k:?}"));
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }
}

#[cfg(test)]
mod r16_findings {
    use super::*;

    fn kinds(cases: &[&str], want: ErrorKind) -> Vec<String> {
        cases
            .iter()
            .filter_map(|t| {
                let k = classify_text(t).kind;
                (k != want).then(|| format!("{t}: {k:?}"))
            })
            .collect()
    }

    // r16: the refusal word must sit directly before the count, with only to|at|only between.
    // Real refusals put other words there: "Limit exceeded (100 requests per minute)", "the
    // limit of 5 requests per second", "exceeded the maximum number of requests per minute".
    // r14's gate (a limit word anywhere plus "requests per minute") read all of them as rate
    // limits; they are Unknown now (no "rate limit", no retry time), so the account is not
    // put on cooldown and the turn fails on the next attempt.
    #[test]
    fn r16_a_refusal_with_words_between_the_limit_word_and_the_count_is_a_rate_limit() {
        let bad = kinds(
            &[
                "Limit exceeded (100 requests per minute)",
                "You have hit the limit of 5 requests per second",
                "You have exceeded the limit of 10 requests per minute.",
                "Exceeded limit of 3 requests per minute for this key",
                "Limit exceeded: maximum 60 requests per minute",
                "You have exceeded the maximum number of requests per minute",
            ],
            ErrorKind::RateLimited,
        );
        assert!(bad.is_empty(), "{bad:#?}");
    }

    // r16: a per-minute quota is a rate limit (the author's own row "Quota exceeded: 10
    // requests per second" says so), but with "of" between the quota word and the count it is
    // a QuotaExhausted by `names_quota`, a long cooldown for a one-minute window. Gemini's own
    // text names its per-minute quota with no count ("... 'Generate Content API requests per
    // minute' and limit 'GenerateContent request limit per minute for a region'"), and with no
    // retry time in it (the CLI keeps only the first line) it is QuotaExhausted too: the row in
    // LIMIT_CASES passes only because its text ends "Please retry in 36.588s".
    #[test]
    fn r16_a_per_minute_quota_without_a_retry_time_is_a_rate_limit() {
        let bad = kinds(
            &[
                "You exceeded your current quota of 60 requests per minute",
                "Quota exceeded for quota metric 'Generate Content API requests per minute' and limit 'GenerateContent request limit per minute for a region' of service 'generativelanguage.googleapis.com' for consumer 'project_number:123'.",
                "Quota exceeded for quota metric 'Gemini 2.5 Pro Requests' and limit 'Gemini 2.5 Pro Requests per minute per user per project'",
            ],
            ErrorKind::RateLimited,
        );
        assert!(bad.is_empty(), "{bad:#?}");
    }

    // r16: a Vertex quota id names the window in snake_case. The "perminute" test is for
    // Gemini's CamelCase id (`GenerateRequestsPerMinutePerProject...`) and the per-window
    // regex needs spaces, so `..._requests_per_minute_per_project_per_base_model` is read by
    // `names_quota` alone: used up, for a minute's window.
    #[test]
    fn r16_a_snake_case_per_minute_quota_id_is_a_rate_limit() {
        let bad = kinds(
            &[
                "Quota exceeded for aiplatform.googleapis.com/generate_content_requests_per_minute_per_project_per_base_model with base model: gemini-1.5-pro. Please submit a quota increase request.",
            ],
            ErrorKind::RateLimited,
        );
        assert!(bad.is_empty(), "{bad:#?}");
    }

    // r16: the window is "per minute or second", but only `per second` is read for seconds;
    // a slash is read for minutes alone, so "10 requests/second" is Unknown while "10
    // requests per second" and "10 requests/minute" are rate limits.
    #[test]
    fn r16_a_slash_second_window_is_read_like_a_slash_minute() {
        let bad = kinds(
            &[
                "Exceeded 10 requests/second",
                "Limit: 10 requests / second",
                "Limited to 5 calls/sec",
            ],
            ErrorKind::RateLimited,
        );
        assert!(bad.is_empty(), "{bad:#?}");
    }
}

#[cfg(test)]
mod r17_findings {
    use super::*;

    fn kinds(cases: &[&str], want: Option<ErrorKind>) -> Vec<String> {
        cases
            .iter()
            .filter_map(|t| {
                let k = limit_kind(&t.to_lowercase());
                (k != want).then(|| format!("{t}: {k:?}"))
            })
            .collect()
    }

    // r17: `refused_window` only looks BEFORE the window, so a refusal that follows its window
    // is missed. "5 requests/sec limit reached" and "Requests per minute limit reached" fall
    // through to rule 5 ("... limit reached" = used up): a per-second window becomes a
    // QuotaExhausted, a long cooldown for a one-second window. "60 requests per minute
    // exceeded" is Unknown, so the account is not put on cooldown at all.
    #[test]
    fn r17_a_refusal_after_its_window_is_a_rate_limit() {
        let bad = kinds(
            &[
                "5 requests/sec limit reached",
                "Requests per minute limit reached",
                "60 requests per minute exceeded",
                "Requests per minute exceeded",
            ],
            Some(ErrorKind::RateLimited),
        );
        assert!(bad.is_empty(), "{bad:#?}");
    }

    // r17: "hit" and "reached" are refusal words, but they are also how a speed or progress
    // line reads. A failed local-model run whose log says "decode hit 120 tokens per second"
    // or "reached 50 tokens per second" is read as rate limited, and the account is put on
    // cooldown for a line that reports how fast it ran.
    #[test]
    fn r17_a_speed_line_with_hit_or_reached_is_no_limit() {
        let bad = kinds(
            &[
                "decode hit 120 tokens per second",
                "Generation reached 50 tokens per second",
                "reached 50 tokens per second",
            ],
            None,
        );
        assert!(bad.is_empty(), "{bad:#?}");
    }
}

#[cfg(test)]
mod r18_findings {
    use super::*;

    fn kinds(cases: &[&str], want: Option<ErrorKind>) -> Vec<String> {
        cases
            .iter()
            .filter_map(|t| {
                let k = limit_kind(&t.to_lowercase());
                (k != want).then(|| format!("{t}: {k:?}"))
            })
            .collect()
    }

    // r18 #1: the refusal after a window is read with `^\s*`, and `\s` includes a line break,
    // so a speed line whose NEXT line opens with "Limit" or "Exceeded" is read as refused. The
    // refusal before a window stops at a line break (NOT_LIMITS has "Limit raised\nnow
    // generating 12 tokens per second"); this is the same two lines the other way round.
    #[test]
    fn r18_a_speed_line_followed_by_a_limit_line_is_no_limit() {
        let bad = kinds(
            &[
                "Throughput: 12 tokens per second\nLimit raised to 8192",
                "Speed: 32 tokens per second\nLimit: 4096 tokens",
            ],
            None,
        );
        assert!(bad.is_empty(), "{bad:#?}");
    }

    // r18 #2: "limit\w*" and "throttl\w*" are refusal words after a window, but "limited by"
    // and "throttled by" after a speed say what held the speed down. A local model's log line
    // is read as rate limited and its account put on cooldown.
    #[test]
    fn r18_a_speed_line_limited_or_throttled_by_something_is_no_limit() {
        let bad = kinds(
            &[
                "decode 20 tokens per second limited by memory bandwidth",
                "decode 20 tokens per second throttled by thermal state",
            ],
            None,
        );
        assert!(bad.is_empty(), "{bad:#?}");
    }

    // r18 #3: `refused_window` steps `from` forward until it is a char boundary, but no test
    // puts a multi-byte character where `m.start() - REFUSAL_REACH` lands. Without the loop
    // this slices inside a character and panics; the branch is reachable and untested.
    #[test]
    fn r18_a_window_after_multibyte_text_is_read_not_a_panic() {
        // 40 two-byte characters, so the window starts at byte 83 and 83 - 60 is inside one.
        let lead = "é".repeat(40);
        assert_eq!(limit_kind(&format!("{lead} 5 requests per second")), None);
        assert_eq!(
            limit_kind(&format!("{lead} limit 5 requests per second")),
            Some(ErrorKind::RateLimited)
        );
    }
}

#[cfg(test)]
mod r19_findings {
    use super::*;

    // r19 accepted miss (shepherd's call), pinned as the PR body states it: a per-minute window
    // that names a quota with no refusal next to it is used up, through `names_quota`, so the
    // account waits for a quota reset instead of a minute.
    #[test]
    fn r19_a_per_minute_window_naming_a_quota_is_used_up() {
        for t in [
            "60 requests per minute quota",
            "60 requests per minute quota exceeded",
        ] {
            assert_eq!(limit_kind(t), Some(ErrorKind::QuotaExhausted), "{t}");
        }
    }
}

/// Benchmark of 2026-12-19: a failover landed on a Claude account whose payment was past due.
/// Its CLI refused every turn in 0.2 s, the refusal was read as an unknown error, and the work
/// sat waiting until the 15-minute timeout. A billing or sign-in refusal is the account being
/// unavailable, for every CLI Tamma drives.
#[cfg(test)]
mod r9_account_refusals {
    use super::*;

    /// Claude Code's `--output-format json` result, as the benchmark recorded it.
    const CLAUDE_PAST_DUE: &str = r#"{"type":"result","subtype":"success","is_error":true,"num_turns":1,"duration_ms":153,"api_error_status":403,"api_error_code":"oauth_not_allowed_for_organization","api_error_type":"permission_error","api_error_origin":"first_party","result":"Claude Code can't use your Claude subscription, usually because a payment is past due · Pay or renew at https://claude.ai/settings/billing (if you just paid, try again shortly), or use an Anthropic API key instead"}"#;

    #[test]
    fn r9_claude_past_due_result_sets_the_account_aside() {
        let e = parse_claude_result(CLAUDE_PAST_DUE).unwrap_err();
        assert_eq!(e.kind, ErrorKind::CannotRun, "{e:?}");
        assert_eq!(e.code, Some(ReasonCode::BillingPastDue), "{e:?}");
    }

    #[test]
    fn r9_claude_refusal_known_only_by_its_error_code_is_still_a_refusal() {
        let v: Value = serde_json::from_str(
            &CLAUDE_PAST_DUE.replace(
                "Claude Code can't use your Claude subscription, usually because a payment is past due · Pay or renew at https://claude.ai/settings/billing (if you just paid, try again shortly), or use an Anthropic API key instead",
                "Request not allowed",
            ),
        )
        .unwrap();
        let e = claude_result_after_with_models(&v, false, None, None).unwrap_err();
        assert_eq!(e.kind, ErrorKind::CannotRun, "{e:?}");
        assert_eq!(e.code, Some(ReasonCode::SubscriptionUnusable), "{e:?}");
    }

    /// Refusals as each CLI words them, and what Tamma reads them as.
    const REFUSALS: &[(&str, &str, ReasonCode)] = &[
        ("claude", "Claude Code can't use your Claude subscription, usually because a payment is past due · Pay or renew at https://claude.ai/settings/billing", ReasonCode::BillingPastDue),
        ("claude", "Your organization has been disabled.", ReasonCode::SubscriptionUnusable),
        ("claude", "Invalid API key · Please run /login", ReasonCode::NotSignedIn),
        ("claude", "Not logged in · Please run /login", ReasonCode::NotSignedIn),
        ("claude", "OAuth token has expired. Please obtain a new token or refresh your existing token.", ReasonCode::SignInExpired),
        ("codex", "Your access token could not be refreshed because your refresh token was already used. Please log out and sign in again.", ReasonCode::SignInExpired),
        ("codex", "unexpected status 402 Payment Required: {\"detail\":{\"code\":\"deactivated_workspace\"}}", ReasonCode::SubscriptionUnusable),
        ("codex", "To use Codex with your ChatGPT plan, upgrade to Plus: https://openai.com/chatgpt/pricing.", ReasonCode::SubscriptionUnusable),
        ("codex", "Your ChatGPT subscription has expired. Renew it to keep using Codex.", ReasonCode::SubscriptionUnusable),
        ("opencode", "ProviderAuthError: No credentials found for provider opencode", ReasonCode::NotSignedIn),
        ("opencode", "Your OpenCode Go subscription is inactive. Payment was declined.", ReasonCode::BillingPastDue),
        ("antigravity", "Your current account is not eligible for Gemini Code Assist.", ReasonCode::SubscriptionUnusable),
        ("antigravity", "Login required. Please sign in to continue.", ReasonCode::NotSignedIn),
        ("gemini", "Your Google One AI subscription was cancelled.", ReasonCode::SubscriptionUnusable),
        ("kimi", "Your membership has expired. Renew to continue.", ReasonCode::SubscriptionUnusable),
        ("cursor", "Your account has been suspended. Contact support.", ReasonCode::SubscriptionUnusable),
    ];

    #[test]
    fn r9_billing_and_sign_in_refusals_of_every_cli_mark_the_account_unavailable() {
        for (cli, text, code) in REFUSALS {
            let e = classify_text(text);
            assert_eq!(e.code, Some(*code), "{cli}: {text}");
            let kind = match code {
                ReasonCode::NotSignedIn | ReasonCode::SignInExpired => ErrorKind::AuthExpired,
                _ => ErrorKind::CannotRun,
            };
            assert_eq!(e.kind, kind, "{cli}: {text}");
            // Not a failure another try on the same account would fix, and the work moves on.
            assert!(!e.kind.is_transient(), "{cli}: {text}");
        }
    }

    /// Review of #897: Codex's own words for a revoked sign-in and a missing one.
    #[test]
    fn r9_codex_invalidated_and_missing_bearer_are_sign_in_refusals() {
        for (text, code) in [
            (
                "Your authentication token has been invalidated. Please try signing in again.",
                ReasonCode::SignInExpired,
            ),
            (
                "unexpected status 401 Unauthorized: Missing bearer or basic authentication in header",
                ReasonCode::NotSignedIn,
            ),
        ] {
            for e in [classify_text(text), classify_stderr(text)] {
                assert_eq!(e.code, Some(code), "{text}");
                assert_eq!(e.kind, ErrorKind::AuthExpired, "{text}");
            }
        }
    }

    /// Review of #897 (round 2): every CLI's own refusal is read on bare stderr too, with
    /// the right class.
    #[test]
    fn r9_refusals_on_stderr_keep_their_class() {
        for (text, code) in [
            (
                "This organization has been disabled.",
                ReasonCode::SubscriptionUnusable,
            ),
            (
                "Your refresh token was revoked. Please log out and sign in again.",
                ReasonCode::SignInExpired,
            ),
            (
                "Your ChatGPT subscription has expired.",
                ReasonCode::SubscriptionUnusable,
            ),
            (
                "Your Google AI subscription was cancelled.",
                ReasonCode::SubscriptionUnusable,
            ),
            (
                "Your membership has expired. Renew to continue.",
                ReasonCode::SubscriptionUnusable,
            ),
            ("Payment was declined.", ReasonCode::BillingPastDue),
            (
                "Your subscription is inactive.",
                ReasonCode::SubscriptionUnusable,
            ),
        ] {
            let e = classify_stderr(text);
            assert_eq!(e.code, Some(code), "{text}");
            assert_eq!(e.kind, ProviderError::refused(code, "").kind, "{text}");
        }
    }

    /// Review of #897 (round 2): a test run's or an HTTP client's 401 or "login" is not the
    /// account signed out; only the CLI's own sign-in words are.
    #[test]
    fn r9_tool_401s_and_login_words_on_stderr_do_not_sign_the_account_out() {
        for text in [
            "FAILED tests/test_login.py::test_x - expected 401",
            "Error: Request failed with status code 401",
            "AssertionError: assert response.status_code == 401",
            "  login page rendered in 120ms",
            "Unauthorized: GET /api/admin returned 401",
        ] {
            let e = classify_stderr(text);
            assert_eq!(e.code, None, "{text}");
            assert_ne!(e.kind, ErrorKind::AuthExpired, "{text}");
            assert_ne!(e.kind, ErrorKind::CannotRun, "{text}");
        }
    }

    /// Review of #897: a CLI's bare stderr also carries what its tools printed. Another tool's
    /// sign-in or billing words never set the account aside or sign it out.
    #[test]
    fn r9_other_tools_sign_in_and_billing_words_on_stderr_are_not_refusals() {
        let tool_lines = [
            "gh: not logged in to any GitHub hosts. Run gh auth login to authenticate.",
            "fatal: Authentication failed for 'https://github.com/acme/shop.git/'",
            "git: login failed",
            "npm ERR! code E401\nnpm ERR! Unable to authenticate, your authentication token seems to be invalid.",
            "stripe: Your card was declined. payment method declined",
            "test_checkout.py::test_overdue FAILED - AssertionError: payment is past due",
            "remote: Invalid username or token. Password authentication is not supported.",
            "docker: Error response from daemon: unauthorized: authentication required.",
            "warning: token expired for registry.npmjs.org, using anonymous access",
        ];
        for text in tool_lines {
            let e = classify_stderr(text);
            assert_eq!(e.code, None, "{text}");
            assert!(
                !matches!(e.kind, ErrorKind::CannotRun | ErrorKind::AuthExpired),
                "{text}: {e:?}"
            );
        }
        // The CLI's own refusal still counts on stderr, even among tool lines.
        let mixed = "gh: not logged in to any GitHub hosts.\nError: Claude Code can't use your Claude subscription, usually because a payment is past due";
        assert_eq!(
            classify_stderr(mixed).code,
            Some(ReasonCode::BillingPastDue)
        );
        assert_eq!(
            classify_stderr("Invalid API key · Please run /login").code,
            Some(ReasonCode::NotSignedIn)
        );
    }

    /// Review of #897 (round 3): stderr counts only in a CLI's own error shape. A test run's
    /// output (Jest, Mocha, Vitest diffs, Rust `left:`/`right:`) quoting billing or sign-in
    /// words is never the account's refusal, alone or around the CLI's own lines.
    const R10_TEST_OUTPUT: &[&str] = &[
        "  \u{2715} shows a banner when payment is past due (4 ms)",
        "  left: \"Your subscription has expired\"",
        "  right: \"Your subscription has expired\"",
        "-   \"message\": \"Your organization has been disabled\",",
        "+   \"message\": \"Your organization has been disabled\",",
        "  \u{25cf} Billing \u{203a} renders when the token has expired",
        "shows 'payment is past due' banner:",
        "  shows 'payment is past due' banner:",
        "  \u{2713} marks the account as subscription cancelled",
        "    \u{2714} marks the account as subscription cancelled",
    ];

    #[test]
    fn r10_test_runner_output_is_never_a_refusal() {
        for text in R10_TEST_OUTPUT {
            let e = classify_stderr(text);
            assert_eq!(e.code, None, "{text}");
            assert_ne!(e.kind, ErrorKind::CannotRun, "{text}");
            assert_ne!(e.kind, ErrorKind::AuthExpired, "{text}");
        }
        let all = R10_TEST_OUTPUT.join("\n");
        assert_eq!(classify_stderr(&all).code, None);
    }

    /// A thrown error's first line, over its `at ...` frames, is code that ran (a test's or a
    /// tool's), not the CLI's refusal; the same words as the CLI's own message still are.
    #[test]
    fn a_thrown_errors_stack_is_never_a_refusal() {
        let stack =
            "Error: Your payment is past due\n    at Billing.check (src/billing.js:12:11)\n    at Object.<anonymous> (src/billing.test.js:8:5)";
        for cli in [StderrCli::Shared, StderrCli::Kimi, StderrCli::Antigravity] {
            assert_eq!(classify_cli_stderr(cli, stack).code, None, "{cli:?}");
        }
        assert_eq!(
            classify_stderr("Error: Your payment is past due").code,
            Some(ReasonCode::BillingPastDue)
        );
    }

    /// Review of #904: only a real stack frame (`at <name> (`, `at <path>:<line>`) makes the
    /// line above it a thrown error; an indented sentence that starts with "at" does not.
    #[test]
    fn only_a_real_frame_makes_a_stack() {
        for frame in [
            "    at Billing.check (src/billing.js:12:11)",
            "    at Object.<anonymous> (src/billing.test.js:8:5)",
            "    at async Promise.all (index 0)",
            "    at new Client (src/client.js:3:1)",
            "    at src/billing.js:12:11",
            "    at node:internal/process/task_queues:95:5",
        ] {
            let text = format!("Error: Your payment is past due\n{frame}");
            for cli in [StderrCli::Shared, StderrCli::Kimi, StderrCli::Antigravity] {
                assert_eq!(classify_cli_stderr(cli, &text).code, None, "{frame}");
            }
        }
        let not_a_frame = "Error: Your payment is past due\n  at least one invoice is unpaid";
        assert_eq!(
            classify_stderr(not_a_frame).code,
            Some(ReasonCode::BillingPastDue)
        );
    }

    /// Review of #904, the stack rule's trade-off pinned: a refusal a Node or Bun CLI throws
    /// with its stack is read as code that ran, whichever CLI's stderr it is on.
    #[test]
    fn a_refusal_thrown_with_its_stack_is_not_read_as_one() {
        let text =
            "Error: Your subscription has expired\n    at Client.request (src/client.js:4:2)";
        for cli in [StderrCli::Shared, StderrCli::Kimi, StderrCli::Antigravity] {
            let e = classify_cli_stderr(cli, text);
            assert_eq!(e.code, None, "{cli:?}");
            assert_eq!(e.kind, ErrorKind::Unknown, "{cli:?}");
        }
    }

    /// Review of #904: lowercase `error:` is the CLI's own only in Kimi Code's and
    /// Antigravity's real sign-in sentences. Any other `error:` line (cargo, git, gh, a
    /// publish) is a tool's, whatever it says, and is never a refusal or a spent plan.
    #[test]
    fn lowercase_error_counts_only_in_kimis_and_agys_sign_in_sentences() {
        for text in [
            "error: test failed, to rerun pass -p billing --lib",
            "error: test failed: quota module",
            "error: payment is past due",
            "error: your subscription has expired",
            "error: pathspec 'subscription expired' did not match any file(s) known to git",
            "error: you are not logged in to any hosts",
            "error: authentication required to push",
            "error: failed to publish: token has expired",
            "error: Your membership has expired. Renew to continue.",
        ] {
            for cli in [StderrCli::Shared, StderrCli::Kimi, StderrCli::Antigravity] {
                let e = classify_cli_stderr(cli, text);
                assert_eq!(e.code, None, "{cli:?}: {text}");
                assert_eq!(e.kind, ErrorKind::Unknown, "{cli:?}: {text}");
            }
        }
        let kimi = "error: failed to run prompt: No model configured. Run `kimi` and use /login to sign in, then retry; or set default_model in config.toml.";
        let agy = "error: authentication failed or timed out";
        for (cli, text) in [(StderrCli::Kimi, kimi), (StderrCli::Antigravity, agy)] {
            let noisy = format!("  \u{2715} renders the banner\n{text}");
            assert_eq!(
                classify_cli_stderr(cli, &noisy).code,
                Some(ReasonCode::NotSignedIn),
                "{cli:?}"
            );
            assert_eq!(classify_stderr(&noisy).code, None, "{cli:?}");
        }
    }

    /// Review of #904: a tool's "Authentication required" (a registry's, a bare one) never
    /// signs Antigravity or Kimi Code out; only agy's own sign-in prompt does.
    #[test]
    fn a_tools_authentication_required_never_signs_kimi_or_agy_out() {
        for text in [
            "Authentication required",
            "Authentication required for registry https://registry.npmjs.org/",
        ] {
            for cli in [StderrCli::Kimi, StderrCli::Antigravity] {
                let e = classify_cli_stderr(cli, text);
                assert_eq!(e.code, None, "{cli:?}: {text}");
                assert_eq!(e.kind, ErrorKind::Unknown, "{cli:?}: {text}");
            }
        }
        assert_eq!(
            classify_cli_stderr(
                StderrCli::Antigravity,
                "Authentication required. Please visit the URL to log in:"
            )
            .code,
            Some(ReasonCode::NotSignedIn)
        );
    }

    /// Review of #897 (round 4): stderr with no line of the CLI's own is never read as the
    /// account's quota or plan: a test named for billing is not a spent plan. Rate limits,
    /// context overflow and a full disk still read through.
    #[test]
    fn r11_stderr_with_no_cli_error_line_is_never_a_spent_plan() {
        for text in [
            "  \u{25cf} Billing \u{203a} renders the quota exceeded banner",
            "error: test failed, to rerun pass `-p billing --lib`",
            "  \u{2715} shows 'You have hit your usage limit' (3 ms)",
            "  left: \"insufficient_quota\"",
        ] {
            let e = classify_stderr(text);
            assert_eq!(e.code, None, "{text}");
            assert_eq!(e.kind, ErrorKind::Unknown, "{text}");
        }
        for (text, kind) in [
            (
                "429 Too Many Requests: rate limit exceeded",
                ErrorKind::RateLimited,
            ),
            (
                "prompt is too long: 250000 tokens > 200000 maximum",
                ErrorKind::ContextOverflow,
            ),
            (
                "write failed: No space left on device (os error 28)",
                ErrorKind::DiskFull,
            ),
        ] {
            assert_eq!(classify_stderr(text).kind, kind, "{text}");
        }
    }

    /// Review of #897 (round 4): what the CLIs really print on stderr when signed out (codex
    /// 0.x and gemini, run with an empty home), also under a Node runtime's warnings.
    #[test]
    fn r11_signed_out_stderr_of_each_cli_is_a_sign_in_refusal() {
        const GEMINI: &str = "Please set an Auth method in your /home/me/.gemini/settings.json or specify one of the following environment variables before running: GEMINI_API_KEY, GOOGLE_GENAI_USE_VERTEXAI, GOOGLE_GENAI_USE_GCA";
        const NODE_WARNINGS: &str = "(node:4242) [DEP0040] DeprecationWarning: The `punycode` module is deprecated. Please use a userland alternative instead.\n(Use `node --trace-deprecation ...` to show where the warning was created)\n(node:4242) ExperimentalWarning: Fetch is an experimental feature\n(Use `node --trace-warnings ...` to show where the warning was created)";
        let codex = "warning: Untrusted project-local configuration is disabled. Run `codex exec --trust` to allow project configuration.\nReading additional input from stdin...\nError: Not logged in. Run `codex login` or set CODEX_API_KEY.";
        for text in [
            codex.to_owned(),
            GEMINI.to_owned(),
            format!("{NODE_WARNINGS}\n{GEMINI}"),
        ] {
            assert_eq!(
                classify_stderr(&text).code,
                Some(ReasonCode::NotSignedIn),
                "{text}"
            );
        }
        // Runtime warnings never make test output the CLI's own.
        let noise = format!("{NODE_WARNINGS}\n{}", R10_TEST_OUTPUT[0]);
        assert_eq!(classify_stderr(&noise).code, None);
    }

    #[test]
    fn r10_the_clis_own_error_lines_are_refusals_even_among_test_output() {
        for (line, code) in [
            (
                "Error 403: your organization has been disabled",
                ReasonCode::SubscriptionUnusable,
            ),
            ("Error 402 payment is past due", ReasonCode::BillingPastDue),
            (
                "Received an error: Not logged in \u{b7} Please run /login",
                ReasonCode::NotSignedIn,
            ),
            (
                "Error: Claude Code can't use your Claude subscription, usually because a payment is past due",
                ReasonCode::BillingPastDue,
            ),
            (
                "2026-12-19T10:00:00.000Z ERROR codex_core::client: unexpected status 401 Unauthorized: Your authentication token has been invalidated. Please try signing in again.",
                ReasonCode::SignInExpired,
            ),
        ] {
            assert_eq!(classify_stderr(line).code, Some(code), "{line}");
            let mixed = format!("{}\n{line}\n{}", R10_TEST_OUTPUT[0], R10_TEST_OUTPUT[1]);
            assert_eq!(classify_stderr(&mixed).code, Some(code), "{line}");
        }
    }

    #[test]
    fn r9_running_out_of_usage_is_never_read_as_a_refusal() {
        let out = [
            "RESOURCE_EXHAUSTED (code 429): Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 20h44m38s.",
            "OpenCode Go weekly usage limit reached. Switch to a free model, or turn on Extra Usage on the Go page in OpenCode Console to keep going.",
            "You've hit your usage limit. Upgrade to Pro or try again in 2 days 4 hours.",
            "Credit balance is too low",
        ];
        for text in out
            .iter()
            .copied()
            .chain(LIMIT_CASES.iter().map(|(t, _)| *t))
        {
            assert_eq!(account_refusal(text), None, "{text}");
        }
        for text in NOT_LIMITS {
            assert_eq!(account_refusal(text), None, "{text}");
        }
    }
}

/// Review of #904: a `429` or `529` counts as a rate limit only as a status code (next to
/// "HTTP", "status", "error" or "code", in parentheses, or before the providers' own
/// rate-limit words), never as any number that happens to hold those digits.
#[cfg(test)]
mod r12_status_codes {
    use super::*;

    /// Timings, ports, ids and line numbers: no rate limit, on any CLI's stderr or in text.
    const NOT_STATUS_CODES: &[&str] = &[
        "elapsed 0.429s\nerror: test failed",
        "Error: test timed out after 0.529s",
        "Error: connect ECONNREFUSED 127.0.0.1:4290",
        "Error: listen EADDRINUSE: address already in use :::5290",
        "Error: request 529 of 1000 failed",
        "Error: invalid request id 7f429a",
        "Error: build 4429 failed",
        "Error: assertion failed at src/billing.rs:429:5",
        "Error: expected 429 rows, got 430",
        "Error: Cannot find module './users'\n    at Object.<anonymous> (src/app.test.js:529:11)",
        // Round 3 of #911: a count or id after a colon ends its line, and a numbered listing
        // puts 429 or 529 before a brace or a tag.
        "Processed items: 429",
        "Total: 429",
        "Lines changed: 529",
        "PID: 429",
        "   429\t{",
        "429 {",
        "529 <div class=\"row\">",
        "429 { retries: 3 }",
    ];

    /// Real 429 and 529 messages from the providers and CLIs (each also in another test).
    const STATUS_CODES: &[&str] = &[
        "429 Too Many Requests: rate limit exceeded",
        "HTTP 429 rate limit",
        "Rate limit exceeded (429)",
        "[API Error: 429 Too Many Requests]",
        "API Error: 429 rate_limit_error",
        "unexpected status 429 Too Many Requests: slow down",
        "Error: 529 Overloaded",
        "API Error: 529 {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}",
        "HTTP/1.1 529",
        "{\"error\":{\"code\":429,\"message\":\"slow down\"}}",
        "Error 429, Message: slow down",
        "Request failed with status code 429",
        // Review of #911: key names, a trailing `.` or `:`, other phrasings, a bare status.
        "{\"statusCode\":429}",
        "statusCode: 429",
        "status_code=429",
        "http_status: 429",
        "error_code: 429",
        "{\"statusCode\":529}",
        "status_code=529",
        "Request failed with status code 429.",
        "API Error: 429.",
        "HTTP 429.",
        "Error: 429: slow down",
        "API Error: 529.",
        "Error: 529: overloaded, try again",
        "Server returned 429",
        "Received a 429 error",
        "got 429 from upstream",
        "StatusCode=429 (TooManyRequests)",
        "[429]",
        "Server returned 529",
        "Received a 529 error",
        "[529]",
        "429",
        "Error:\n529\n",
        // Round 2 of #911: a line-leading status before its kind or body, and more wordings.
        "429 status code (no body)",
        "529 status code (no body)",
        "429 Client Error",
        "HTTPError: 429 Client Error: Unknown for url: https://api.example.com/v1",
        "529 Server Error: Overloaded for url: https://api.example.com/v1",
        "429 {\"error\":{\"message\":\"slow down\"}}",
        "529 <html><body>Overloaded</body></html>",
        "Failed to fetch: 429",
        "response status was 429",
        "Anthropic API 429",
        "Upstream 529",
        // Round 3 of #911: the real request-failure wordings that end in the status.
        // wrangler: `Failed to fetch repository catalog: ${response.status}`.
        "Failed to fetch repository catalog: 429",
        // @modelcontextprotocol PDF server: `Failed to fetch ${url}: ${res.status}`.
        "Failed to fetch https://example.com/a.pdf: 429",
        // @cloudflare/workers-utils: `Failed to fetch ${resource} - ${response.status}`.
        "Failed to fetch /accounts/abc/workers/scripts - 529",
        // miniflare: `request failed: ${response.status} ${response.statusText}`, HTTP/2 has
        // no status text.
        "request failed: 429 ",
        // Stainless SDKs (openai-node, anthropic-sdk-typescript): `${status} ${msg}`, the raw
        // body when it is not JSON.
        "529 <!DOCTYPE html><html><body>Overloaded</body></html>",
        "429 { \"error\": \"slow down\" }",
        "Upstream 529: overloaded",
    ];

    /// Review of #911: counts, an exit code and a file named like a limiter, after a status
    /// word, are no status. "error code 429" stays one (see
    /// `numbers_that_still_read_as_a_status`).
    const COUNTS_AFTER_A_STATUS_WORD: &[&str] = &[
        "Error: 429 tests passed",
        "Error: 529 files changed",
        "status 529 items",
        "exit code 429",
        "Process exited with exit code 529",
        "Error: 429 ratelimiter.rs",
        "got 429 rows from the fixture",
        "API Error: 429.rs not found",
        "Error: assertion at src/limits.rs:429:5",
        // Round 2 of #911: more counts, and an exit with a code or status.
        "Error: 429 errors found",
        "Error: 529 events dropped",
        "got 429 passing",
        "Error: 429 KB written",
        "Process exited with code 429",
        "child exited with status 529",
        "Error: see src/limits.rs:429",
        // Round 3 of #911: `api` and `upstream` before a count or a measure.
        "api 429 ms",
        "upstream 529 bytes",
        "api: 429 requests served",
        "upstream 529 connections open",
        "API 429 calls today",
    ];

    #[test]
    fn numbers_that_hold_429_or_529_are_no_rate_limit() {
        for text in NOT_STATUS_CODES {
            assert_ne!(classify_plain(text).kind, ErrorKind::RateLimited, "{text}");
            for cli in [StderrCli::Shared, StderrCli::Kimi, StderrCli::Antigravity] {
                let e = classify_cli_stderr(cli, text);
                assert_ne!(e.kind, ErrorKind::RateLimited, "{cli:?}: {text}");
            }
        }
    }

    #[test]
    fn counts_after_a_status_word_are_no_rate_limit() {
        for text in COUNTS_AFTER_A_STATUS_WORD {
            assert_ne!(classify_plain(text).kind, ErrorKind::RateLimited, "{text}");
        }
    }

    /// The limit, pinned: a status word right before the number reads as a status, whatever
    /// follows that is not a count ("in parser" is not).
    #[test]
    fn numbers_that_still_read_as_a_status() {
        for text in [
            "error code 429 in parser",
            "Error: 429 in the parser module",
        ] {
            assert_eq!(classify_plain(text).kind, ErrorKind::RateLimited, "{text}");
        }
    }

    #[test]
    fn real_429_and_529_messages_are_still_rate_limits() {
        for text in STATUS_CODES {
            assert_eq!(classify_plain(text).kind, ErrorKind::RateLimited, "{text}");
        }
    }
}

/// Review of #904: the shared capital `Error:` shape is every CLI's, so a tool's line in it
/// reads like the CLI's own. Narrowed where no real CLI sample is lost; the rest is pinned.
#[cfg(test)]
mod r12_shared_error_lead {
    use super::*;

    /// A sign-in "required" for one action or one resource is a tool's (git push, a
    /// registry), never the account signed out. No CLI's own sign-in words take that shape.
    #[test]
    fn a_sign_in_required_for_one_thing_is_a_tools() {
        for text in [
            "Error: authentication required to push",
            "Error: Authentication required for registry https://registry.npmjs.org/",
            "Error: login required to view this repository",
            "Error: sign-in required for https://ghcr.io",
            "Error: authentication required to clone https://github.com/acme/shop.git",
            "Error: login required to access this page",
            "Error: Authentication required for registry.npmjs.org",
        ] {
            let e = classify_stderr(text);
            assert_eq!(e.code, None, "{text}");
            assert_eq!(e.kind, ErrorKind::Unknown, "{text}");
        }
        // The CLIs' own sign-in words, in the same shape, still sign the account out.
        for text in [
            "Error: Not logged in",
            "Error: Authentication required",
            "Error: authentication required. Please sign in.",
            "Error: Login required. Please sign in to continue.",
            // Review of #911: required to go on, or for the CLI or its service, is the
            // sign-in Tamma's account lacks.
            "Error: Login required to continue",
            "Error: Authentication required to use Kimi Code",
            "Error: Sign-in required for Claude",
            "Error: authentication required for this request",
        ] {
            assert_eq!(
                classify_stderr(text).code,
                Some(ReasonCode::NotSignedIn),
                "{text}"
            );
        }
    }

    /// The limit, pinned: a tool's `Error:` line that says an account's billing or sign-in
    /// words the way a CLI would ("Your subscription has expired", "Not logged in") still
    /// reads as the CLI's refusal. Its words and shape are a real CLI refusal's
    /// (`r9_refusals_on_stderr_keep_their_class`, codex's `Error: Not logged in`).
    #[test]
    fn a_tools_error_line_in_a_clis_own_words_still_reads_as_a_refusal() {
        for (text, code) in [
            (
                "Error: Your subscription has expired",
                ReasonCode::SubscriptionUnusable,
            ),
            (
                "Error: you are not logged in to any GitHub hosts",
                ReasonCode::NotSignedIn,
            ),
        ] {
            assert_eq!(classify_stderr(text).code, Some(code), "{text}");
        }
    }
}
