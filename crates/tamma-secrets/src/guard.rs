//! Keeping secret values out of everything Tamma records.
//!
//! * [`remember`] / [`contains_known`] / [`scrub`]: the in-memory set of secret values this
//!   process currently holds or wrote. Every [`SecretValue`](crate::SecretValue) is added when it
//!   is created. The event store refuses an append whose payload contains one; tool output and
//!   logs are scrubbed as a last line of defence. Values never leave memory.
//! * [`Fingerprints`]: keyed hashes of secrets Tamma saved (to a file, a cloud secret store, the
//!   keychain), for the commit guard after a restart. They are kept only in memory and in this
//!   computer's keychain — never in events, the event store, files or logs. Matching uses a
//!   keyed rolling hash over every window of the content, confirmed with HMAC-SHA256.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::{Mutex, OnceLock};

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::Zeroizing;

/// Values at least this long are matched anywhere in text.
const ALWAYS_GUARDED_LEN: usize = 12;
/// Values this long that mix kinds of character are matched anywhere too.
const MIXED_GUARDED_LEN: usize = 8;

/// Whether a value is distinctive enough to match anywhere in text (as a substring): 12+
/// characters, or 8+ that are not all digits and mix at least two kinds of character.
///
/// Every other held value — short or simple, like an 8-digit PIN — is still guarded, but only
/// as a whole token (bounded by non-alphanumeric characters or the ends of the text), so it
/// isn't found inside an unrelated longer number or word.
pub fn is_guardable(value: &str) -> bool {
    let v = value.trim();
    if v.len() >= ALWAYS_GUARDED_LEN {
        return true;
    }
    if v.len() < MIXED_GUARDED_LEN || v.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let classes = [
        v.bytes().any(|b| b.is_ascii_lowercase()),
        v.bytes().any(|b| b.is_ascii_uppercase()),
        v.bytes().any(|b| b.is_ascii_digit()),
        v.bytes().any(|b| !b.is_ascii_alphanumeric()),
    ];
    classes.iter().filter(|c| **c).count() >= 2
}

const MAX_REMEMBERED: usize = 4096;
/// What replaces a secret value in scrubbed text.
pub const REDACTED: &str = "[secret hidden]";

/// One held value and how it is matched.
struct KnownValue {
    value: Zeroizing<String>,
    /// Matched only as a whole token (see [`is_guardable`]).
    token: bool,
}

type Known = VecDeque<KnownValue>;

fn known() -> &'static Mutex<Known> {
    static KNOWN: OnceLock<Mutex<Known>> = OnceLock::new();
    KNOWN.get_or_init(Mutex::default)
}

fn lock() -> std::sync::MutexGuard<'static, Known> {
    known().lock().unwrap_or_else(|p| p.into_inner())
}

/// Whether `bytes[start..start + len]` stands alone: no letter or digit right before or after.
fn is_token_at(bytes: &[u8], start: usize, len: usize) -> bool {
    let end = start + len;
    (start == 0 || !bytes[start - 1].is_ascii_alphanumeric())
        && (end >= bytes.len() || !bytes[end].is_ascii_alphanumeric())
}

/// Byte ranges where `needle` occurs in `text` (whole tokens only when `token`).
fn occurrences(text: &str, needle: &str, token: bool) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return Vec::new();
    }
    text.match_indices(needle)
        .map(|(i, _)| (i, needle.len()))
        .filter(|&(i, len)| !token || is_token_at(text.as_bytes(), i, len))
        .collect()
}

/// The forms a value takes in recorded text: as-is, and JSON-escaped (quotes, backslashes and
/// line breaks escaped), which is how it appears inside serialized events and JSON log lines.
fn forms(value: &str) -> Vec<String> {
    let mut out = vec![value.to_owned()];
    if let Ok(quoted) = serde_json::to_string(value) {
        let escaped = &quoted[1..quoted.len() - 1];
        if escaped != value {
            out.push(escaped.to_owned());
        }
    }
    out
}

/// Adds a held value (and its JSON-escaped form) to the in-memory guard set. Every non-empty
/// value is guarded: distinctive ones anywhere, short or simple ones as whole tokens.
pub fn remember(value: &str) {
    let value = value.trim();
    if value.is_empty() {
        return;
    }
    let token = !is_guardable(value);
    let mut k = lock();
    for form in forms(value) {
        if k.iter().any(|v| v.value.as_str() == form) {
            continue;
        }
        if k.len() >= MAX_REMEMBERED {
            k.pop_front();
        }
        k.push_back(KnownValue {
            value: Zeroizing::new(form),
            token,
        });
    }
}

/// Whether `text` contains any value in the guard set (by each value's matching rule).
pub fn contains_known(text: &str) -> bool {
    lock()
        .iter()
        .any(|v| !occurrences(text, &v.value, v.token).is_empty())
}

/// Whether any string inside `v` (decoded, so escaping cannot hide a value), or its serialized
/// form, contains a held value or a fingerprinted saved one.
pub fn json_has_secret(v: &serde_json::Value) -> bool {
    fn leaves(v: &serde_json::Value, f: &mut dyn FnMut(&str) -> bool) -> bool {
        match v {
            serde_json::Value::String(s) => f(s),
            serde_json::Value::Array(a) => a.iter().any(|x| leaves(x, f)),
            serde_json::Value::Object(m) => m.iter().any(|(k, x)| f(k) || leaves(x, f)),
            _ => false,
        }
    }
    leaves(v, &mut |s| content_has_secret(s.as_bytes()))
        || serde_json::to_string(v).is_ok_and(|t| content_has_secret(t.as_bytes()))
}

/// Replaces the given byte ranges (sorted, overlapping ones skipped) with [`REDACTED`].
fn redact_ranges(text: &str, mut ranges: Vec<(usize, usize)>) -> Option<String> {
    if ranges.is_empty() {
        return None;
    }
    ranges.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (start, len) in ranges {
        let end = start + len;
        if start < at || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            continue;
        }
        out.push_str(&text[at..start]);
        out.push_str(REDACTED);
        at = end;
    }
    out.push_str(&text[at..]);
    Some(out)
}

/// `text` with every held value, and every fingerprinted saved value, replaced by [`REDACTED`].
pub fn scrub(text: &str) -> std::borrow::Cow<'_, str> {
    let held: Vec<(usize, usize)> = lock()
        .iter()
        .flat_map(|v| occurrences(text, &v.value, v.token))
        .collect();
    let first = redact_ranges(text, held);
    let current = first.as_deref().unwrap_or(text);
    let saved = global_fingerprints()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .find(current.as_bytes());
    match (redact_ranges(current, saved), first) {
        (Some(o), _) | (None, Some(o)) => std::borrow::Cow::Owned(o),
        (None, None) => std::borrow::Cow::Borrowed(text),
    }
}

/// Scrubs every string inside a JSON value in place; returns whether anything changed.
pub fn scrub_json(v: &mut serde_json::Value) -> bool {
    match v {
        serde_json::Value::String(s) => match scrub(s) {
            std::borrow::Cow::Owned(o) => {
                *s = o;
                true
            }
            std::borrow::Cow::Borrowed(_) => false,
        },
        serde_json::Value::Array(a) => a.iter_mut().fold(false, |c, x| scrub_json(x) | c),
        serde_json::Value::Object(m) => m.values_mut().fold(false, |c, x| scrub_json(x) | c),
        _ => false,
    }
}

/// Prefix of the single-use handles agents receive for a secret.
pub const REF_PREFIX: &str = "secret-ref:";

/// `text` with every single-use secret handle (`secret-ref:<32 hex>`) hidden, so a handle never
/// lands in a durable transcript another agent could read.
pub fn hide_secret_refs(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains(REF_PREFIX) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(REF_PREFIX) {
        out.push_str(&rest[..i]);
        let after = &rest[i + REF_PREFIX.len()..];
        let hex = after.bytes().take_while(u8::is_ascii_hexdigit).count();
        if hex >= 32 {
            out.push_str(REF_PREFIX);
            out.push_str("[hidden]");
            rest = &after[hex..];
        } else {
            out.push_str(REF_PREFIX);
            rest = after;
        }
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

/// [`hide_secret_refs`] over every string in a JSON value.
pub fn hide_secret_refs_json(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::String(s) => {
            if let std::borrow::Cow::Owned(o) = hide_secret_refs(s) {
                *s = o;
            }
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(hide_secret_refs_json),
        serde_json::Value::Object(m) => m.values_mut().for_each(hide_secret_refs_json),
        _ => {}
    }
}

fn written_paths() -> &'static Mutex<HashSet<String>> {
    static PATHS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    PATHS.get_or_init(Mutex::default)
}

/// Records a file Tamma wrote a secret into (its reads always ask).
pub fn remember_secret_path(path: &str) {
    let mut paths = written_paths().lock().unwrap_or_else(|p| p.into_inner());
    paths.insert(normalize_path(path));
    // Also as the file system resolves it (`/var` → `/private/var`, a linked folder).
    if let Some(real) = real_path(path) {
        paths.insert(real);
    }
}

/// An absolute path as the file system resolves it, normalized; `None` when it doesn't exist.
fn real_path(path: &str) -> Option<String> {
    let p = std::path::Path::new(path.trim());
    p.is_absolute()
        .then(|| std::fs::canonicalize(p).ok())
        .flatten()
        .map(|r| normalize_path(&r.to_string_lossy()))
}

/// A path as the guard compares it: quotes and a `\\?\` prefix removed, `\` as `/`, `.` and
/// repeated separators dropped, `..` applied where it can be, and without case where the file
/// system ignores case (Windows, macOS). `./a/b`, `a/./b`, `a\b` and `x/../a/b` are all `a/b`.
pub fn normalize_path(path: &str) -> String {
    let trimmed = path
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '`');
    let trimmed = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
    let unified = trimmed.replace('\\', "/");
    let absolute = unified.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in unified.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|p| *p != "..") => {
                parts.pop();
            }
            ".." if absolute => {}
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    let joined = if absolute {
        format!("/{joined}")
    } else {
        joined
    };
    if cfg!(any(windows, target_os = "macos")) {
        joined.to_lowercase()
    } else {
        joined
    }
}

/// Whether the normalized `candidate` names one of `written`'s files: the same path, or its
/// tail (a relative path, any leading `..` set aside). Globs match part by part, and `**`
/// spans any number of folders (none too).
fn names_written(candidate: &str, written: &str) -> bool {
    let tail: Vec<&str> = candidate
        .trim_start_matches('/')
        .split('/')
        .skip_while(|p| *p == "..")
        .collect();
    if tail.is_empty() || tail == [""] {
        return false;
    }
    let file: Vec<&str> = written.trim_start_matches('/').split('/').collect();
    if candidate.starts_with('/') {
        return parts_match(&tail, &file);
    }
    (0..file.len()).any(|start| parts_match(&tail, &file[start..]))
}

/// Whether path parts `pattern` match `file` exactly, `**` standing for zero or more parts.
/// Linear in practice: one pass that backs up only to the last `**` (no exponential
/// backtracking on `**/**/…`).
fn parts_match(pattern: &[&str], file: &[&str]) -> bool {
    let one = |p: &str, f: &str| {
        if is_glob(p) {
            glob_match(p.as_bytes(), f.as_bytes())
        } else {
            p == f
        }
    };
    let (mut p, mut f) = (0, 0);
    // The last `**` seen, and the file part it is currently assumed to stop before.
    let mut star: Option<(usize, usize)> = None;
    while f < file.len() {
        if pattern.get(p) == Some(&"**") {
            star = Some((p, f));
            p += 1;
        } else if pattern.get(p).is_some_and(|q| one(q, file[f])) {
            p += 1;
            f += 1;
        } else if let Some((sp, sf)) = star {
            // Let the last `**` take one more part and try again after it.
            star = Some((sp, sf + 1));
            p = sp + 1;
            f = sf + 1;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|q| *q == "**")
}

/// Whether `path` names (or, as a glob, can match) a file Tamma wrote a secret into.
pub fn is_written_secret(path: &str) -> bool {
    let candidate = normalize_path(path);
    // A bare wildcard (`*`, `./*`, `**`) is any file at all: left to the caller's own rules.
    if candidate
        .rsplit('/')
        .next()
        .is_none_or(|last| last.chars().all(|c| matches!(c, '*' | '?')))
    {
        return false;
    }
    let real = real_path(path);
    written_paths()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .any(|w| {
            names_written(&candidate, w) || real.as_deref().is_some_and(|r| names_written(r, w))
        })
}

/// Ordinary names a glob is also tried against: a glob that matches one of them (`*`, `.*`,
/// `*.md`) is a general listing, not aimed at secret files.
const ORDINARY_SAMPLES: &[&str] = &[
    "README.md",
    "readme.md",
    "package.json",
    "index.js",
    "main.rs",
    "main.py",
    "src",
    "lib",
    "test",
    "notes.txt",
    "Makefile",
    "Cargo.toml",
    "pyproject.toml",
    "config.yml",
    "config.yaml",
    "docker-compose.yml",
    "cache.tmp",
    ".gitignore",
    ".github",
    ".eslintrc",
    ".editorconfig",
    ".prettierrc",
    ".vscode",
    ".nvmrc",
];

/// Whether a glob is aimed at secret material: it can match a file Tamma wrote a secret into,
/// or its last part can match a secret file name (`.dev.var?`, `.env.[lp]*`, `id_rsa*`) and no
/// ordinary name (so `*`, `.*` and `src/*` are not).
pub fn glob_names_secret(glob: &str) -> bool {
    if is_written_secret(glob) {
        return true;
    }
    let normalized = normalize_path(glob);
    let last = normalized.rsplit('/').next().unwrap_or(&normalized);
    // The wildcard is in a folder (`*/.dev.vars`, `**/id_rsa`): the file is named outright.
    if !is_glob(last) {
        return is_secret_name(last);
    }
    glob_could_match_secret(last)
        && !ORDINARY_SAMPLES.iter().any(|n| {
            glob_match(last.as_bytes(), n.as_bytes())
                || glob_match(last.as_bytes(), n.to_ascii_lowercase().as_bytes())
        })
}

/// Template suffixes: `.env.example` is not a secret file (only when it is the last part).
const TEMPLATES: &[&str] = &["example", "sample", "template", "dist", "defaults"];

fn is_secret_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    if name.is_empty() {
        return false;
    }
    if matches!(
        name.as_str(),
        ".env"
            | ".dev.vars"
            | ".netrc"
            | ".npmrc"
            | ".pypirc"
            | ".git-credentials"
            | ".pgpass"
            | ".htpasswd"
            | "credentials"
            | ".boto"
            | ".s3cfg"
            | ".vault-token"
            | ".my.cnf"
            | "secrets.yml"
            | "secrets.yaml"
            | "secrets.toml"
            | "secrets.json"
    ) {
        return true;
    }
    // Leftovers of an interrupted secret write.
    if name.starts_with(".tamma-") && name.ends_with(".tmp") {
        return true;
    }
    if let Some(rest) = name.strip_prefix(".env.") {
        return !TEMPLATES.contains(&rest.rsplit('.').next().unwrap_or(rest));
    }
    if name.starts_with(".dev.vars.") {
        return true;
    }
    if name.starts_with("id_rsa") || name.starts_with("id_ed25519") || name.starts_with("id_ecdsa")
    {
        return !name.ends_with(".pub");
    }
    if name.ends_with(".json")
        && (name.contains("credentials") || name.starts_with("service-account"))
    {
        return true;
    }
    [
        ".pem",
        ".p12",
        ".pfx",
        ".pkcs12",
        ".key",
        ".keystore",
        ".jks",
        ".p8",
        ".ppk",
        ".kdbx",
        ".gpg",
        ".age",
    ]
    .iter()
    .any(|ext| name.ends_with(ext))
}

/// Whether `path` is a file that conventionally holds secrets (`.env`, `.env.local`, keys,
/// credential files …) or one Tamma wrote a secret into. Templates (`.env.example`) are not.
pub fn is_secret_file(path: &str) -> bool {
    let trimmed = path.trim_matches(|c| c == '"' || c == '\'' || c == '`');
    if is_written_secret(trimmed) {
        return true;
    }
    let name = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    if is_glob(name) {
        return glob_could_match_secret(name);
    }
    is_secret_name(name)
}

fn is_glob(s: &str) -> bool {
    s.contains(['*', '?', '['])
}

/// Names a glob is tried against: if it matches any, it could read a secret file.
const SECRET_SAMPLES: &[&str] = &[
    ".env",
    ".env.local",
    ".env.production",
    ".dev.vars",
    ".dev.vars.production",
    ".netrc",
    ".npmrc",
    ".git-credentials",
    ".pgpass",
    "id_rsa",
    "id_ed25519",
    "server.pem",
    "server.key",
    "credentials.json",
    "service-account.json",
    // One per remaining name and extension `is_secret_name` knows.
    ".pypirc",
    ".htpasswd",
    "credentials",
    ".vault-token",
    ".boto",
    ".s3cfg",
    ".my.cnf",
    "secrets.yml",
    "secrets.yaml",
    "secrets.toml",
    "secrets.json",
    "id_ecdsa",
    "server.p8",
    "server.ppk",
    "server.gpg",
    "server.age",
    "server.pkcs12",
    "server.p12",
    "server.pfx",
    "server.kdbx",
    "server.keystore",
    "server.jks",
    // Leftovers of an interrupted secret write.
    ".tamma-1.tmp",
];

fn glob_could_match_secret(glob: &str) -> bool {
    let g = glob.to_ascii_lowercase();
    SECRET_SAMPLES
        .iter()
        .any(|n| glob_match(g.as_bytes(), n.as_bytes()))
}

/// A small shell glob: `*`, `?` and `[…]` (with `!`/`^` negation and ranges). One pass that
/// backs up only to the last `*`, so no pattern can make it exponential.
fn glob_match(p: &[u8], s: &[u8]) -> bool {
    /// Whether the one-character token at the start of `p` matches `c`, and its length.
    fn token(p: &[u8], c: u8) -> (bool, usize) {
        match p[0] {
            b'?' => (true, 1),
            b'[' => {
                let Some(end) = p[1..].iter().position(|&b| b == b']').map(|e| e + 1) else {
                    return (c == b'[', 1);
                };
                let mut set = &p[1..end];
                let negate = matches!(set.first(), Some(b'!' | b'^'));
                if negate {
                    set = &set[1..];
                }
                let mut hit = false;
                let mut i = 0;
                while i < set.len() {
                    if i + 2 < set.len() && set[i + 1] == b'-' {
                        hit |= (set[i]..=set[i + 2]).contains(&c);
                        i += 3;
                    } else {
                        hit |= set[i] == c;
                        i += 1;
                    }
                }
                (hit != negate, end + 1)
            }
            b => (b == c, 1),
        }
    }
    let (mut pi, mut si) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while si < s.len() {
        if p.get(pi) == Some(&b'*') {
            star = Some((pi, si));
            pi += 1;
            continue;
        }
        if pi < p.len() {
            let (ok, len) = token(&p[pi..], s[si]);
            if ok {
                pi += len;
                si += 1;
                continue;
            }
        }
        match star {
            Some((sp, ss)) => {
                star = Some((sp, ss + 1));
                pi = sp + 1;
                si = ss + 1;
            }
            None => return false,
        }
    }
    p[pi..].iter().all(|&b| b == b'*')
}

fn secret_env_names() -> &'static Mutex<HashSet<String>> {
    static NAMES: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    NAMES.get_or_init(Mutex::default)
}

/// Records the name of a credential variable Tamma injects into a tool's environment.
pub fn remember_secret_env_name(name: &str) {
    secret_env_names()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(name.to_owned());
}

/// Whether a shell command dumps the environment or reads a credential variable Tamma injected
/// (`printenv`, bare `env`, `export -p`, `/proc/*/environ`, `$GLM_API_KEY` …).
pub fn reads_secret_env(command: &str) -> bool {
    let dumps = command
        .split(|c: char| ";|&()`\n".contains(c))
        .any(|segment| {
            let words: Vec<&str> = segment.split_whitespace().collect();
            words.iter().enumerate().any(|(i, w)| {
                let base = w.rsplit('/').next().unwrap_or(w);
                let next = words.get(i + 1).copied().unwrap_or("");
                base == "printenv"
                    || (base == "env" && env_runs_nothing(&words[i + 1..]))
                    || (base == "export" && next == "-p")
                    || (base == "declare" && next.starts_with('-') && next.contains('x'))
                    || (base == "set" && next.is_empty() && i == 0)
                    || w.contains("/environ")
            })
        });
    if dumps {
        return true;
    }
    // Interpreters reading the environment.
    const INTERPRETER: &[&str] = &[
        "os.environ",
        "os.getenv",
        "process.env",
        "Deno.env",
        "Bun.env",
        "ENV[",
        "ENV.fetch",
        "System.getenv",
        "Environment.GetEnvironmentVariable",
        "getenv(",
        "std::env::var",
        "env::vars",
        "$env:",
        "${env:",
        "Get-ChildItem env:",
        "gci env:",
        "ls env:",
    ];
    let names = secret_env_names().lock().unwrap_or_else(|p| p.into_inner());
    // Enumerating the environment, or reading one variable that Tamma injected or that is
    // named like a credential, counts; reading an ordinary one (`process.env.TMPDIR`) does not.
    let credential = |name: &str| {
        let upper = name.to_ascii_uppercase();
        // Windows matches environment names without case (`$env:glm_api_key`).
        names.iter().any(|n| n.eq_ignore_ascii_case(name))
            || [
                "KEY",
                "TOKEN",
                "SECRET",
                "PASSWORD",
                "PASSWD",
                "CREDENTIAL",
                "AUTH",
                "COOKIE",
                "SESSION",
                "PRIVATE",
            ]
            .iter()
            .any(|w| upper.contains(w))
    };
    // PowerShell's `$env:` and cmd's `%NAME%` read Windows' case-insensitive environment, and
    // PowerShell's own words (`$Env:`, `GCI Env:`) are case-insensitive too.
    let folded = command.to_ascii_lowercase();
    for p in INTERPRETER {
        let powershell = p.contains("env:");
        let (haystack, needle) = if powershell {
            (folded.as_str(), p.to_ascii_lowercase())
        } else {
            (command, (*p).to_owned())
        };
        // Lower-casing ASCII keeps every byte offset, so `command` slices line up.
        for (i, _) in haystack.match_indices(needle.as_str()) {
            let after = &command[i + needle.len()..];
            if needle == "${env:" {
                // PowerShell's braced form takes any name up to `}` (`${env:MY-TOKEN}`).
                match after.split_once('}') {
                    Some((name, _)) if !name.is_empty() && !credential(name) => continue,
                    _ => return true,
                }
            }
            match env_name_after(after) {
                Some(name) if !credential(name) => {}
                _ => return true,
            }
        }
    }
    names.iter().any(|n| {
        let lower = n.to_ascii_lowercase();
        command.contains(&format!("${n}"))
            || command.contains(&format!("${{{n}}}"))
            || folded.contains(&format!("$env:{lower}"))
            || folded.contains(&format!("${{env:{lower}}}"))
            || folded.contains(&format!("%{lower}%"))
            || command.contains(&format!("getenv(\"{n}\")"))
            || command.contains(&format!("environ[\"{n}\"]"))
            || command.contains(&format!("env.{n}"))
    })
}

/// Whether `env <args>` runs no command, and so prints the environment: only options
/// (`-u NAME`, `-0` …), `NAME=value` assignments and redirections follow it. `env -i` (an
/// empty environment) prints nothing Tamma injected. A command that itself prints the
/// environment (`env env`, `env printenv`) counts as running nothing.
fn env_runs_nothing<S: AsRef<str>>(args: &[S]) -> bool {
    let mut cleared = false;
    let mut i = 0;
    while let Some(a) = args.get(i).map(AsRef::as_ref) {
        i += 1;
        let redirect = a.trim_start_matches(|c: char| c.is_ascii_digit() || c == '&');
        if redirect.starts_with('>') || redirect.starts_with('<') {
            // `> file` names its target in the next word; `>file` does not.
            if redirect.trim_start_matches(['>', '<', '&', '|']).is_empty() {
                i += 1;
            }
            continue;
        }
        if a == "--split-string" {
            return !cleared && split_runs_nothing(None, &args[i..]);
        }
        if let Some(payload) = a.strip_prefix("--split-string=") {
            // `--split-string=` splits an empty string; the next word is not its string.
            return !cleared && split_runs_nothing(Some(payload), &args[i..]);
        }
        match a {
            "--unset" | "--chdir" => i += 1,
            "--ignore-environment" | "-" => cleared = true,
            _ if a.starts_with("--") => {}
            _ if a.starts_with('-') => {
                // A cluster of short options (`-0v`, `-iu NAME`, `-0S "…"`).
                let cluster = &a[1..];
                for (k, c) in cluster.char_indices() {
                    let after = &cluster[k + c.len_utf8()..];
                    match c {
                        'i' => cleared = true,
                        'u' | 'C' | 'P' => {
                            if after.is_empty() {
                                i += 1;
                            }
                            break;
                        }
                        'S' => {
                            let attached = (!after.is_empty()).then_some(after);
                            return !cleared && split_runs_nothing(attached, &args[i..]);
                        }
                        _ => {}
                    }
                }
            }
            _ if a.find('=').is_some_and(|n| n > 0) => {}
            _ => {
                // A command: it prints the environment only if it is `env` or `printenv`.
                let base = a.rsplit(['/', '\\']).next().unwrap_or(a);
                return !cleared
                    && match base {
                        "printenv" => true,
                        "env" => env_runs_nothing(&args[i..]),
                        _ => false,
                    };
            }
        }
    }
    !cleared
}

/// `env -S STRING`: `attached` is what follows the option in the same word (`-S'…'`,
/// `--split-string=…`; `None` when the string is the next word); `rest` the words after. The shell's quotes come off first, then `env`
/// splits the string itself (its own quotes, `\` escapes, and `#` comments), and the words
/// it makes act as more `env` arguments.
fn split_runs_nothing<S: AsRef<str>>(attached: Option<&str>, rest: &[S]) -> bool {
    let rest_raw = rest.iter().map(AsRef::as_ref).collect::<Vec<_>>().join(" ");
    let (payload, outer) = match attached {
        // An empty attached string (`--split-string=`): the words after are not part of it.
        Some("") => (String::new(), shell_words(&rest_raw, false)),
        _ => {
            // Attached text may run on into the next words (`-S'-u FOO'`): the string is the
            // first word once the shell's quotes come off. `env -S` alone splits "".
            let raw = attached.map_or(rest_raw.clone(), |t| format!("{t} {rest_raw}"));
            let mut words = shell_words(&raw, false).into_iter();
            (words.next().unwrap_or_default(), words.collect())
        }
    };
    let mut words = shell_words(&payload, true);
    words.extend(outer);
    env_runs_nothing(&words)
}

/// Splits `text` into words the way a shell would: whitespace separates, `'…'` is literal,
/// a bare `\` escapes any character, and inside `"…"` only before `"`, `\`, `$`, `` ` `` or
/// a newline (elsewhere it stays, as in `"hello\ world"`). With `comments`, an unquoted word starting with `#` ends it.
/// An empty quoted word (`""`) is kept.
fn shell_words(text: &str, comments: bool) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '#' if comments && !in_word => break,
            '\'' => {
                in_word = true;
                for q in chars.by_ref() {
                    if q == '\'' {
                        break;
                    }
                    word.push(q);
                }
            }
            '"' => {
                in_word = true;
                while let Some(q) = chars.next() {
                    match q {
                        '"' => break,
                        '\\' => match chars.next() {
                            Some(e @ ('"' | '\\' | '$' | '`' | '\n')) => word.push(e),
                            Some(e) => {
                                word.push('\\');
                                word.push(e);
                            }
                            None => word.push('\\'),
                        },
                        _ => word.push(q),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(e) = chars.next() {
                    word.push(e);
                }
            }
            _ => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    words
}

/// The variable name an interpreter's environment access reads (`.NAME`, `["NAME"]`,
/// `("NAME")`, `.get("NAME")`, `NAME` after `$env:`), or `None` when it reads the whole
/// environment or a name that is computed.
fn env_name_after(rest: &str) -> Option<&str> {
    fn ident(s: &str) -> Option<usize> {
        let n = s
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
            .count();
        (n > 0 && !s.as_bytes()[0].is_ascii_digit()).then_some(n)
    }
    fn quoted(s: &str) -> Option<&str> {
        let q = s.chars().next().filter(|c| matches!(c, '"' | '\'' | '`'))?;
        let body = &s[1..];
        let n = ident(body)?;
        body[n..].starts_with(q).then(|| &body[..n])
    }
    let rest = rest.trim_start_matches(' ');
    let opened = rest
        .strip_prefix(".get(")
        .or_else(|| rest.strip_prefix("::var("))
        .or_else(|| rest.strip_prefix('('))
        .or_else(|| rest.strip_prefix('['));
    match opened {
        Some(r) => quoted(r.trim_start()),
        // The prefix already opened it (`ENV[`, `getenv(`).
        None if quoted(rest).is_some() => quoted(rest),
        None => {
            // `.NAME` (not a method such as `.toObject()`), or a bare `NAME` (`$env:NAME`).
            let r = rest.strip_prefix('.').unwrap_or(rest);
            let n = ident(r)?;
            (!r[n..].starts_with('(')).then(|| &r[..n])
        }
    }
}

/// Whether a shell command mentions a secret file anywhere (reads, copies, sourcing, git
/// `<rev>:<path>` reads, or a glob that could match one).
pub fn mentions_secret_file(command: &str) -> bool {
    command
        .split(|c: char| c.is_whitespace() || "<>|;&()=$`'\",{}:".contains(c))
        .filter(|t| !t.is_empty())
        .any(is_secret_file)
}

fn global_fingerprints() -> &'static Mutex<Fingerprints> {
    static FP: OnceLock<Mutex<Fingerprints>> = OnceLock::new();
    FP.get_or_init(|| Mutex::new(Fingerprints::new()))
}

/// Replaces the process's fingerprints (loaded from the keychain at start-up).
pub fn install_fingerprints(f: Fingerprints) {
    *global_fingerprints()
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = f;
}

/// Fingerprints a saved secret; returns the keyed entries ([`Fingerprints::entries_json`]) to
/// persist. They are useless without the key, which stays in this computer's keychain.
pub fn add_fingerprint(value: &str) -> String {
    let mut f = global_fingerprints()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    for form in forms(value.trim()) {
        f.add(&form);
    }
    f.entries_json()
}

/// The process's fingerprint key ([`Fingerprints::key_json`]), for the keychain.
pub fn fingerprint_key_json() -> String {
    global_fingerprints()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .key_json()
}

/// Whether `content` contains a value Tamma holds, or one it saved (by fingerprint).
pub fn content_has_secret(content: &[u8]) -> bool {
    let text = String::from_utf8_lossy(content);
    if contains_known(&text) {
        return true;
    }
    global_fingerprints()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .matches(content)
}

const MOD: u64 = (1 << 61) - 1;

fn mulmod(a: u64, b: u64) -> u64 {
    let p = u128::from(a) * u128::from(b);
    let r = (p & u128::from(MOD)) + (p >> 61);
    let r = r as u64;
    if r >= MOD {
        r - MOD
    } else {
        r
    }
}

fn roll(base: u64, bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0u64, |h, &b| (mulmod(h, base) + u64::from(b) + 1) % MOD)
}

/// The fixed secret part of [`Fingerprints`]: the HMAC key and the rolling base (about 100
/// bytes, so it fits any credential store, including Windows' 2,560-byte limit).
#[derive(Serialize, Deserialize)]
struct FingerprintKey {
    key: String,
    base: u64,
}

/// The growing, keyed part of [`Fingerprints`], tagged with the key it was made under.
#[derive(Default, Serialize, Deserialize)]
struct FingerprintEntries {
    #[serde(default)]
    key_id: String,
    #[serde(default)]
    entries: Vec<(usize, u64, String)>,
    #[serde(default)]
    token_entries: Vec<(usize, u64, String)>,
}

/// Keyed fingerprints of saved secrets. The key lives only in this computer's keychain; the
/// entries (lengths, keyed rolling hashes and HMACs, never a value) may sit in an owner-only file.
#[derive(Clone, Serialize, Deserialize)]
pub struct Fingerprints {
    key: String,
    base: u64,
    /// `(length, rolling hash, HMAC)` per distinctive secret (matched anywhere).
    entries: Vec<(usize, u64, String)>,
    /// The same for short or simple secrets, matched only as whole tokens.
    #[serde(default)]
    token_entries: Vec<(usize, u64, String)>,
}

impl std::fmt::Debug for Fingerprints {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fingerprints")
            .field("entries", &self.entries.len())
            .finish_non_exhaustive()
    }
}

impl Default for Fingerprints {
    fn default() -> Self {
        Self::new()
    }
}

impl Fingerprints {
    /// A fresh random key and base.
    pub fn new() -> Self {
        let mut key = [0u8; 32];
        let mut base = [0u8; 8];
        // A failed random source leaves a still-keyed (if weaker) state; the guard keeps working.
        let _ = getrandom::getrandom(&mut key);
        let _ = getrandom::getrandom(&mut base);
        Self {
            key: hex::encode(key),
            base: (u64::from_le_bytes(base) % (MOD - 256)) + 256,
            entries: Vec::new(),
            token_entries: Vec::new(),
        }
    }

    fn mac(&self, bytes: &[u8]) -> String {
        let key = hex::decode(&self.key).unwrap_or_default();
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(&key)
            .unwrap_or_else(|_| <Hmac<Sha256> as Mac>::new_from_slice(&[0u8; 32]).expect("key"));
        m.update(bytes);
        hex::encode(m.finalize().into_bytes())
    }

    /// Adds a secret (no-op for an empty value or one already present). Distinctive values
    /// match anywhere; short or simple ones only as whole tokens.
    pub fn add(&mut self, value: &str) {
        let trimmed = value.trim();
        let v = trimmed.as_bytes();
        if v.is_empty() {
            return;
        }
        let entry = (v.len(), roll(self.base, v), self.mac(v));
        let list = if is_guardable(trimmed) {
            &mut self.entries
        } else {
            &mut self.token_entries
        };
        if !list.contains(&entry) {
            list.push(entry);
        }
    }

    /// The key and rolling base only, for the keychain. Never the entries.
    pub fn key_json(&self) -> String {
        serde_json::to_string(&FingerprintKey {
            key: self.key.clone(),
            base: self.base,
        })
        .unwrap_or_default()
    }

    /// The entries only, tagged with an id of the key they need.
    pub fn entries_json(&self) -> String {
        serde_json::to_string(&FingerprintEntries {
            key_id: self.key_id(),
            entries: self.entries.clone(),
            token_entries: self.token_entries.clone(),
        })
        .unwrap_or_default()
    }

    /// Rebuilds from the keychain's key and the file's entries. Entries made under another key
    /// (the keychain entry was reset) are dropped; `None` when the key itself is unreadable.
    /// Entries a key from an older build carried itself are kept too.
    pub fn from_parts(key_json: &str, entries_json: Option<&str>) -> Option<Self> {
        let key: FingerprintKey = serde_json::from_str(key_json).ok()?;
        if key.base < 256 || key.base >= MOD || hex::decode(&key.key).is_err() {
            return None;
        }
        let mut f = Self {
            key: key.key,
            base: key.base,
            entries: Vec::new(),
            token_entries: Vec::new(),
        };
        let legacy: FingerprintEntries = serde_json::from_str(key_json).unwrap_or_default();
        let saved: FingerprintEntries = entries_json
            .and_then(|j| serde_json::from_str(j).ok())
            .filter(|e: &FingerprintEntries| e.key_id == f.key_id())
            .unwrap_or_default();
        for (list, more) in [
            (&mut f.entries, [legacy.entries, saved.entries]),
            (
                &mut f.token_entries,
                [legacy.token_entries, saved.token_entries],
            ),
        ] {
            for e in more.into_iter().flatten() {
                if !list.contains(&e) {
                    list.push(e);
                }
            }
        }
        Some(f)
    }

    fn key_id(&self) -> String {
        self.mac(b"tamma fingerprint entries")[..16].to_owned()
    }

    pub fn len(&self) -> usize {
        self.entries.len() + self.token_entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether any window of `content` is a fingerprinted secret.
    pub fn matches(&self, content: &[u8]) -> bool {
        !self.find_first(content, true).is_empty()
    }

    /// Byte ranges `(start, len)` of fingerprinted secrets in `content`, in order, non-overlapping.
    pub fn find(&self, content: &[u8]) -> Vec<(usize, usize)> {
        let mut all = self.find_first(content, false);
        all.sort_unstable();
        let mut out: Vec<(usize, usize)> = Vec::new();
        for (s, l) in all {
            if out.last().is_none_or(|(ps, pl)| s >= ps + pl) {
                out.push((s, l));
            }
        }
        out
    }

    fn find_first(&self, content: &[u8], first_only: bool) -> Vec<(usize, usize)> {
        let mut found = self.scan(&self.entries, false, content, first_only);
        if first_only && !found.is_empty() {
            return found;
        }
        found.extend(self.scan(&self.token_entries, true, content, first_only));
        found
    }

    fn scan(
        &self,
        entries: &[(usize, u64, String)],
        token: bool,
        content: &[u8],
        first_only: bool,
    ) -> Vec<(usize, usize)> {
        let mut found = Vec::new();
        if entries.is_empty() {
            return found;
        }
        let mut by_len: BTreeMap<usize, HashSet<u64>> = BTreeMap::new();
        for (len, h, _) in entries {
            by_len.entry(*len).or_default().insert(*h);
        }
        let macs: HashSet<&str> = entries.iter().map(|(_, _, m)| m.as_str()).collect();
        for (&len, hashes) in &by_len {
            if content.len() < len {
                continue;
            }
            // base^(len-1), to drop the leading byte.
            let mut high = 1u64;
            for _ in 1..len {
                high = mulmod(high, self.base);
            }
            let mut h = roll(self.base, &content[..len]);
            for start in 0..=content.len() - len {
                if start > 0 {
                    let out = u64::from(content[start - 1]) + 1;
                    let inn = u64::from(content[start + len - 1]) + 1;
                    h = (h + MOD - mulmod(out, high)) % MOD;
                    h = (mulmod(h, self.base) + inn) % MOD;
                }
                if hashes.contains(&h)
                    && (!token || is_token_at(content, start, len))
                    && macs.contains(self.mac(&content[start..start + len]).as_str())
                {
                    found.push((start, len));
                    if first_only {
                        return found;
                    }
                }
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_values_are_found_and_scrubbed() {
        remember("guard-marker-aaaa-1111");
        remember("shrtpw");
        assert!(contains_known("x guard-marker-aaaa-1111 y"));
        assert!(
            contains_known("the word shrtpw here"),
            "short values are guarded as tokens"
        );
        assert!(!contains_known("shrtpwd"), "but not inside a longer word");
        assert_eq!(
            scrub("a guard-marker-aaaa-1111 b"),
            format!("a {REDACTED} b")
        );
        let mut v = serde_json::json!({"o": ["guard-marker-aaaa-1111"], "n": 1});
        assert!(scrub_json(&mut v));
        assert!(!v.to_string().contains("guard-marker"));
    }

    #[test]
    fn escaped_and_multiline_values_are_still_found() {
        let pem = "-----BEGIN KEY-----\nguard-pem-line-one\n-----END KEY-----";
        remember(pem);
        remember("quote\"and\\slash-marker");
        let ev = serde_json::json!({"payload": {"note": pem, "q": "x quote\"and\\slash-marker y"}});
        assert!(json_has_secret(&ev));
        assert!(contains_known(&serde_json::to_string(&ev).unwrap()));
        let mut v = ev.clone();
        scrub_json(&mut v);
        assert!(!serde_json::to_string(&v)
            .unwrap()
            .contains("guard-pem-line-one"));
        assert!(!serde_json::to_string(&v).unwrap().contains("slash-marker"));
    }

    #[test]
    fn fingerprints_scrub_after_a_restart() {
        // Only a fingerprint: the value itself is not held by this process.
        add_fingerprint("restart-fp-marker-1234");
        let line = "{\"out\":\"value=restart-fp-marker-1234 done\"}";
        assert!(content_has_secret(line.as_bytes()));
        assert!(json_has_secret(
            &serde_json::json!({"o": "restart-fp-marker-1234"})
        ));
        let s = scrub(line);
        assert!(!s.contains("restart-fp-marker"), "{s}");
        assert!(s.contains(REDACTED));
    }

    #[test]
    fn handles_are_hidden_from_transcripts() {
        let h = format!("{REF_PREFIX}{}", "ab".repeat(16));
        let mut v = serde_json::json!({"output": format!("got {h} ok"), "n": 1});
        hide_secret_refs_json(&mut v);
        assert_eq!(v["output"], "got secret-ref:[hidden] ok");
        assert_eq!(hide_secret_refs("secret-ref:short"), "secret-ref:short");
    }

    #[test]
    fn env_dumps_and_injected_names() {
        remember_secret_env_name("GLM_API_KEY");
        for c in [
            "printenv",
            "env",
            "env | grep KEY",
            "export -p",
            "cat /proc/self/environ",
            "echo $GLM_API_KEY",
            "echo ${GLM_API_KEY}",
            "node -e 'process.env.GLM_API_KEY'",
        ] {
            assert!(reads_secret_env(c), "{c}");
        }
        for c in [
            "python3 -c 'import os; print(os.environ)'",
            "node -e 'console.log(process.env)'",
            "ruby -e 'p ENV[\"DEPLOY_TOKEN\"]'",
            "python3 -c 'import os; print(os.environ.get(\"STRIPE_SECRET\"))'",
            "node -e 'console.log(Object.keys(process.env))'",
            "node -e 'const k=\"X\"; console.log(process.env[k])'",
            "java -cp . Main System.getenv",
            "pwsh -c 'Get-ChildItem env:'",
            // `env` with only options or assignments runs nothing and prints everything.
            "env -u FOO",
            "env -u FOO -u BAR",
            "env FOO=1",
            "env -u FOO BAR=2 > /tmp/out.txt",
            "env --unset=FOO",
            "env -0",
            // Windows names match without case.
            "pwsh -c 'echo $env:glm_api_key'",
            "pwsh -c 'echo $Env:Glm_Api_Key'",
            "pwsh -c 'echo ${env:GLM_API_KEY}'",
            "cmd /c echo %glm_api_key%",
            "pwsh -c 'echo $ENV:DEPLOY_TOKEN'",
            "pwsh -c 'GCI ENV:'",
            // `-S` words are more `env` arguments.
            "env -S \"\"",
            "env -S \"-u FOO\"",
            "env -S 'FOO=1'",
            "env -S'-u FOO'",
            "env --split-string=\"FOO=1\"",
            // A credential-named variable through PowerShell's braced form.
            "pwsh -c 'echo ${env:DEPLOY_TOKEN}'",
            "pwsh -c 'echo ${env:MY-TOKEN}'",
            "pwsh -c 'echo ${env:APP.SECRET}'",
            "pwsh -c 'echo ${env:GLM_API_KEY'",
            // `-S` inside a cluster of short options.
            "env -0S \"\"",
            "env -vS \"\"",
            "env -0S \"-u FOO\"",
            "env -vS \"FOO=1\"",
            "env -0vS''",
            // `env` splits the string with its own quotes: an assignment stays one word.
            "env -S 'FOO=\"1\"'",
            "env -S 'FOO=\"hello world\"'",
            "env -S 'FOO=hello\\ world'",
            // A comment, or a command that itself prints the environment.
            "env -S '# cargo test'",
            "env -S '#'",
            "env -S 'env'",
            "env -S 'printenv'",
            "env -S 'env -u FOO'",
            "env -S",
            // Inside "…" a backslash stays unless it escapes `"`, `\\`, `$` or a backquote.
            "env -S \"FOO=hello\\ world\"",
            // `--split-string=` splits an empty string; the next word is an assignment.
            "env --split-string= 'FOO=1 cargo'",
            "env --split-string= FOO=1",
        ] {
            assert!(reads_secret_env(c), "{c}");
        }
        for c in [
            "env -u FOO cargo test",
            "env -i PATH=/usr/bin make",
            "env -i",
            "env -S 'cargo test'",
            "env -S \"-u FOO cargo test\"",
            "env -0S 'cargo test'",
            "env -S 'FOO=\"a b\" cargo test'",
            "env -S 'cargo test # with a comment'",
            "env -S 'env cargo test'",
            "env --split-string= cargo test",
            "env -S \"FOO=a\\ b cargo test\"",
            "pwsh -c 'echo ${env:TEMP}'",
            "pwsh -c 'echo ${env:APP-HOME}'",
            "pwsh -c 'echo $env:TEMP'",
            "env FOO=1 cargo test",
            "cargo test",
            "echo $HOME",
            "node -e \"const p=process.env.TMPDIR+'/t.sock'\"",
            "python3 -c 'import os; print(os.environ[\"HOME\"])'",
            "ruby -e 'p ENV[\"PATH\"]'",
        ] {
            assert!(!reads_secret_env(c), "{c}");
        }
    }

    #[test]
    fn short_or_simple_values_are_guarded_as_whole_tokens() {
        assert!(
            !is_guardable("12345678"),
            "a bare number is matched as a token"
        );
        assert!(!is_guardable("abcdefgh"));
        assert!(is_guardable("abcd1234"));
        assert!(is_guardable("hunter2!"));
        assert!(is_guardable("allletterslong"));
        assert!(is_guardable("123456789012"));
        // An 8-digit PIN held by Tamma.
        remember("40718263");
        assert!(
            !contains_known("order 9940718263001 shipped"),
            "inside a longer number"
        );
        assert!(!contains_known("ref A40718263"), "glued to letters");
        assert!(contains_known("the pin is 40718263."), "standalone token");
        assert!(contains_known("40718263"));
        assert!(json_has_secret(&serde_json::json!({"pin": "40718263"})));
        assert!(!json_has_secret(&serde_json::json!({"n": "1140718263"})));
        // A short password inside JSON quotes.
        remember("pw7x");
        assert!(json_has_secret(&serde_json::json!({"note": "pw7x"})));
        assert!(contains_known(r#"{"password":"pw7x"}"#));
        assert!(!contains_known("spw7xy"));
        assert_eq!(
            scrub("pin 40718263 and 9940718263001"),
            format!("pin {REDACTED} and 9940718263001")
        );
    }

    #[test]
    fn short_fingerprints_match_only_whole_tokens() {
        let mut f = Fingerprints::new();
        f.add("55017729");
        let back: Fingerprints = serde_json::from_str(&serde_json::to_string(&f).unwrap()).unwrap();
        assert!(back.matches(b"PIN=55017729\n"));
        assert!(!back.matches(b"id 1155017729000"));
        // An older saved set (no token list) still loads.
        let old = r#"{"key":"00","base":300,"entries":[]}"#;
        assert!(serde_json::from_str::<Fingerprints>(old)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn secret_files() {
        for p in [
            ".env",
            "app/.env.local",
            ".env.production",
            "C:\\x\\.env",
            "id_rsa",
            "cert.pem",
            ".dev.vars",
        ] {
            assert!(is_secret_file(p), "{p}");
        }
        for p in [
            ".env.example",
            ".env.sample",
            "id_rsa.pub",
            "README.md",
            "env.rs",
            ".envrc-docs/x",
        ] {
            assert!(!is_secret_file(p), "{p}");
        }
        assert!(mentions_secret_file("cat .env"));
        assert!(mentions_secret_file("grep KEY < app/.env.local"));
        assert!(mentions_secret_file("source ./.env && npm start"));
        assert!(mentions_secret_file("export $(cat .env | xargs)"));
        assert!(!mentions_secret_file("cat .env.example"));
        for c in [
            "git show HEAD:.env",
            "git cat-file -p HEAD~1:.env.production",
            "cat .e*",
            "cat .en?",
            "cat [.]env",
            "cat ~/.git-credentials",
            "cat gcp/service-account-prod.json",
            "cat ~/.aws/credentials",
            "cat db/.pgpass",
            "cat .tamma-0a1b.tmp",
            "cat *.pem",
        ] {
            assert!(mentions_secret_file(c), "{c}");
        }
        assert!(is_secret_file(".env.example.production"));
        for f in [
            "cert.p12",
            "c.pfx",
            "release.keystore",
            "app.jks",
            ".htpasswd",
            "k.ppk",
            "vault.kdbx",
            "config/secrets.yml",
        ] {
            assert!(is_secret_file(f), "{f}");
        }
        assert!(!mentions_secret_file("cat src/*.rs"));
        assert!(!mentions_secret_file("ls *.md"));
        assert!(!mentions_secret_file("cargo test"));
        remember_secret_path("/p/config/secrets.txt");
        assert!(is_secret_file("/p/config/secrets.txt"));
        assert!(mentions_secret_file("less config/secrets.txt"));
    }

    #[test]
    fn a_written_secret_file_is_found_however_the_path_is_spelled() {
        remember_secret_path("/proj/config/deploy-creds.txt");
        for spelled in [
            "config/deploy-creds.txt",
            "./config/deploy-creds.txt",
            "config/./deploy-creds.txt",
            "config//deploy-creds.txt",
            "config/x/../deploy-creds.txt",
            "../proj/config/deploy-creds.txt",
            r"config\deploy-creds.txt",
            r".\config\deploy-creds.txt",
            r"\\?\/proj/config/deploy-creds.txt",
            "/proj/config/deploy-creds.txt",
            "config/deploy-creds.*",
            "config/deploy-creds.[t]xt",
            "config/deploy-?reds.txt",
            "*/deploy-creds.txt",
        ] {
            assert!(is_secret_file(spelled), "{spelled}");
            assert!(mentions_secret_file(&format!("cat {spelled}")), "{spelled}");
        }
        if cfg!(any(windows, target_os = "macos")) {
            assert!(is_secret_file("Config/Deploy-Creds.TXT"));
        }
        // Broad wildcards and ordinary files are not this file.
        for other in [
            "./*",
            "*",
            "config/*",
            "README.md",
            "src/main.rs",
            "config/other.txt",
        ] {
            assert!(!is_written_secret(other), "{other}");
        }
        assert!(!is_written_secret("/elsewhere/config/deploy-creds.txt"));
    }

    #[test]
    fn many_double_stars_and_wildcards_stay_fast() {
        remember_secret_path("/proj/a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/deep-creds.txt");
        let pattern = format!("{}nope.txt", "**/".repeat(40));
        let started = std::time::Instant::now();
        assert!(!is_written_secret(&pattern));
        assert!(is_written_secret(&format!(
            "{}deep-creds.txt",
            "**/".repeat(40)
        )));
        assert!(!glob_match(
            "*a".repeat(40).as_bytes(),
            "a".repeat(200)
                .as_bytes()
                .iter()
                .chain(b"b")
                .copied()
                .collect::<Vec<_>>()
                .as_slice()
        ));
        assert!(glob_match(b"*a*b*c", b"xxaxxbxxc"));
        assert!(glob_match(b"[!x]?[a-c]*", b"yzb-rest"));
        assert!(!glob_match(b"[!x]?[a-c]*", b"xzb-rest"));
        assert!(glob_match(b"[abc", b"[abc"));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "matching is linear, not exponential"
        );
        // An interrupted secret write's leftover.
        assert!(glob_names_secret(".tamma-*.tmp"));
        assert!(!glob_names_secret("*.tmp"), "a general listing");
    }

    #[test]
    fn a_glob_counts_as_a_secret_read_only_when_aimed_at_one() {
        remember_secret_path("/proj/config/deploy-creds.txt");
        for glob in [
            ".dev.var?",
            ".dev.vars*",
            ".env.[lp]*",
            "id_rsa*",
            "config/deploy-creds.*",
            // A wildcard in a folder still names the secret file outright.
            "**/id_rsa",
            "*/.dev.vars",
            "**/.dev.vars",
            "[a]pp/.dev.vars",
            "*/.vault-token",
            "*/secrets.toml",
            ".vault-tok*",
            "*.p8",
            "*.kdbx",
            ".s3cf?",
            // `**` spans no folder, or several.
            "config/**/deploy-creds.txt",
            "proj/**/deploy-creds.txt",
            "/proj/**/deploy-creds.txt",
            "/**/deploy-creds.txt",
        ] {
            assert!(glob_names_secret(glob), "{glob}");
        }
        for glob in [
            "*",
            "./*",
            ".*",
            "src/*",
            "**/*",
            "*.md",
            ".e*",
            "*.json",
            "*.yml",
            "*.toml",
            "*/README.md",
            "**/main.rs",
            "/elsewhere/**/deploy-creds.txt",
        ] {
            assert!(!glob_names_secret(glob), "{glob}");
        }
    }

    #[test]
    fn fingerprints_match_windows_without_holding_values() {
        let mut f = Fingerprints::new();
        f.add("fp-marker-value-2222");
        f.add("tiny");
        assert_eq!(f.len(), 2, "short values are fingerprinted as whole tokens");
        let json = serde_json::to_string(&f).unwrap();
        assert!(!json.contains("fp-marker"));
        let back: Fingerprints = serde_json::from_str(&json).unwrap();
        assert!(back.matches(b"+API_KEY=fp-marker-value-2222\n"));
        assert!(back.matches(b"fp-marker-value-2222"));
        assert!(!back.matches(b"fp-marker-value-2223"));
        assert!(!back.matches(b"short"));
        assert!(!format!("{back:?}").contains("fp-marker"));
    }

    #[test]
    fn the_keychain_holds_only_the_small_key_and_the_entries_need_it() {
        let mut f = Fingerprints::new();
        for i in 0..200 {
            f.add(&format!("split-fp-marker-value-{i:04}"));
        }
        let key = f.key_json();
        let entries = f.entries_json();
        assert!(
            key.len() < 160,
            "a fixed, small keychain entry: {} bytes",
            key.len()
        );
        assert!(!key.contains("entries"));
        assert!(!entries.contains("split-fp-marker"));
        assert!(!entries.contains(&f.key), "the key never goes to the file");
        let back = Fingerprints::from_parts(&key, Some(&entries)).unwrap();
        assert_eq!(back.len(), 200);
        assert!(back.matches(b"x=split-fp-marker-value-0123\n"));
        // Entries made under another key are useless and dropped.
        let other = Fingerprints::new().key_json();
        let fresh = Fingerprints::from_parts(&other, Some(&entries)).unwrap();
        assert!(fresh.is_empty());
        assert!(Fingerprints::from_parts("not json", Some(&entries)).is_none());
        // An older build kept the entries next to the key: they carry over.
        let legacy = serde_json::to_string(&f).unwrap();
        let carried = Fingerprints::from_parts(&legacy, None).unwrap();
        assert_eq!(carried.len(), 200);
    }
}
