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
    written_paths()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(path.to_owned());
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
    if written_paths()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .any(|p| p == trimmed || p.ends_with(&format!("/{trimmed}")))
    {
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
];

fn glob_could_match_secret(glob: &str) -> bool {
    let g = glob.to_ascii_lowercase();
    SECRET_SAMPLES
        .iter()
        .any(|n| glob_match(g.as_bytes(), n.as_bytes()))
}

/// A small shell glob: `*`, `?` and `[…]` (with `!`/`^` negation and ranges).
fn glob_match(p: &[u8], s: &[u8]) -> bool {
    match (p.first(), s.first()) {
        (None, None) => true,
        (Some(b'*'), _) => glob_match(&p[1..], s) || (!s.is_empty() && glob_match(p, &s[1..])),
        (Some(b'?'), Some(_)) => glob_match(&p[1..], &s[1..]),
        (Some(b'['), Some(&c)) => {
            let Some(end) = p[1..].iter().position(|&b| b == b']').map(|e| e + 1) else {
                return c == b'[' && glob_match(&p[1..], &s[1..]);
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
            hit != negate && glob_match(&p[end + 1..], &s[1..])
        }
        (Some(a), Some(b)) => a == b && glob_match(&p[1..], &s[1..]),
        _ => false,
    }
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
                    || (base == "env"
                        && (next.is_empty() || (next.starts_with('-') && next != "-u")))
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
        "Get-ChildItem env:",
        "gci env:",
        "ls env:",
    ];
    let names = secret_env_names().lock().unwrap_or_else(|p| p.into_inner());
    // Enumerating the environment, or reading one variable that Tamma injected or that is
    // named like a credential, counts; reading an ordinary one (`process.env.TMPDIR`) does not.
    let credential = |name: &str| {
        let upper = name.to_ascii_uppercase();
        names.contains(name)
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
    for p in INTERPRETER {
        for (i, _) in command.match_indices(p) {
            match env_name_after(&command[i + p.len()..]) {
                Some(name) if !credential(name) => {}
                _ => return true,
            }
        }
    }
    names.iter().any(|n| {
        command.contains(&format!("${n}"))
            || command.contains(&format!("${{{n}}}"))
            || command.contains(&format!("$env:{n}"))
            || command.contains(&format!("%{n}%"))
            || command.contains(&format!("getenv(\"{n}\")"))
            || command.contains(&format!("environ[\"{n}\"]"))
            || command.contains(&format!("env.{n}"))
    })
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

/// Fingerprints a saved secret; returns the serialized set for the keychain (never a file).
pub fn add_fingerprint(value: &str) -> Option<String> {
    let mut f = global_fingerprints()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    for form in forms(value.trim()) {
        f.add(&form);
    }
    serde_json::to_string(&*f).ok()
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

/// Keyed fingerprints of saved secrets. Serialized only into this computer's keychain.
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
        ] {
            assert!(reads_secret_env(c), "{c}");
        }
        for c in [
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
}
